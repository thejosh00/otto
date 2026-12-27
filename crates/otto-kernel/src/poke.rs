//! The poke pass: decides, for each run, whether it's due for a wake, stuck, stranded, or
//! done, and drives spawning/killing/reaping accordingly.

use crate::clock::Timestamp;
use serde::Serialize;
use crate::event::{Event, WakeCause};
use crate::exec::{Exec, RealExec};
use crate::liveness::{Liveness, LockLiveness};
use crate::state::{CheckResult, RunEntry, RunState};
use std::path::{Path, PathBuf};
use time::{Duration, OffsetDateTime};

// How long past its `nextWakeAt` a run waits before poke spawns it. Zero: poke is the only thing
// that wakes a sleeping run, so any grace is pure lateness — at 15 it made every wake of an hourly
// run start ~19 minutes late, and since the period is anchored on the wake's start, "hourly" meant
// every ~80 minutes. The spawn-to-lock gap it once covered is already handled twice: the wake lock
// refuses a second wake outright, and a spawn that has not yet taken hold backs poke off 5 minutes.
// (A v1 leftover: an in-session timer was the primary waker then, and poke had to let it go first.)
// `otto poke --grace N` still overrides it.
pub const GRACE_MINUTES: i64 = 0;
pub const MAX_STARTS: u32 = 2;
// A spawn that produces no wake leaves the run exactly as it was; this is how many retries it
// gets before poke gives up and leaves a journal line for a person.
pub const MAX_SPAWN_ATTEMPTS: u32 = 5;
pub const BACKOFF_CAP_MINUTES: i64 = 60;
// The wake's own Exec already kills its child at deadline; this covers the rarer case of
// `otto wake` itself being wedged.
pub const DEADLINE_GRACE_MINUTES: i64 = 5;
// Generous for `gh pr view`/`git fetch --dry-run`, short enough that a hung check script can't
// block a poke pass — DESIGN.md §8.
pub const CHECK_TIMEOUT_SECONDS: u64 = 10;
// What a person reads cold in `otto show`/`otto logs`, not a place for a script to accumulate.
pub const CHECK_NOTE_MAX_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Skip,
    Defer,
    Spawn,
    Kill,
    Reap,
    Recover,
    Check,
    Error,
}

fn action_str(action: Action) -> &'static str {
    match action {
        Action::Skip => "skip",
        Action::Defer => "defer",
        Action::Spawn => "spawn",
        Action::Kill => "kill",
        Action::Reap => "reap",
        Action::Recover => "recover",
        Action::Check => "check",
        Action::Error => "error",
    }
}

#[derive(Debug, Clone)]
pub struct Decision {
    pub run: String,
    pub action: Action,
    pub reason: String,
    pub attempts: u32,
    pub escalate: bool,
    /// Why, when the action is to start a wake: what its `wake-started` line says.
    pub cause: Option<WakeCause>,
}

impl Decision {
    fn base(run: &str, action: Action, reason: String) -> Self {
        Self {
            run: run.to_string(),
            action,
            reason,
            attempts: 1,
            escalate: false,
            cause: None,
        }
    }

    pub fn line(&self) -> String {
        format!("{:<6} {:<34} {}", action_str(self.action), self.run, self.reason)
    }
}

// 5, 10, 20, 40, then capped — doubling turns a storm into a trickle while still recovering
// within the hour once whatever broke is fixed.
pub fn backoff_minutes(attempts: u32) -> i64 {
    // Capped well below BACKOFF_CAP_MINUTES's own ceiling — just enough to keep `1i64 << exponent`
    // from ever overflowing on a run with an absurd attempt count.
    let exponent = attempts.saturating_sub(1).min(20);
    (5i64.saturating_mul(1i64 << exponent)).min(BACKOFF_CAP_MINUTES)
}

pub fn decide(
    entry: &RunEntry,
    now: OffsetDateTime,
    liveness: &dyn Liveness,
    grace_minutes: i64,
    max_attempts: u32,
    deadline_grace: i64,
) -> Decision {
    let run_id = entry.id().to_string();

    let state = match entry {
        RunEntry::Unreadable { .. } => {
            return Decision::base(
                &run_id,
                Action::Skip,
                "run.json is unreadable — a person needs to look".to_string(),
            );
        }
        RunEntry::Readable(state) => state,
    };

    if state.status.is_terminal() {
        // Normally there is nothing to reap: a tmux session ends when its wake exits. `Reap` is
        // for the leftovers — a session whose wake was killed in a way that left the shell up.
        return Decision::base(&run_id, Action::Reap, format!("status={}", crate::state::commands::status_str(state.status)));
    }

    if liveness.probe(&run_id).is_busy() {
        // A chat that may edit holds the lock while it is open. Its wake is due after it, and a
        // wake on record past its deadline is not the one holding anything: killing would kill
        // the chat.
        if crate::liveness::held_by_chat(&run_id) {
            return Decision::base(&run_id, Action::Skip, "a chat is open; its wake waits until it ends".to_string());
        }
        if let Some(wake) = &state.wake {
            // The wake on record has finished, so its deadline says nothing about whoever holds
            // the lock: a new wake takes it before recording itself. Killing now would kill that.
            if wake.outcome.is_some() {
                return Decision::base(&run_id, Action::Skip, "a wake is starting".to_string());
            }
            let over = now - wake.deadline_at.dt();
            // `deadline_grace` covers a wake that is still wrapping up just past its deadline;
            // beyond that it's stuck, not finishing.
            if over > Duration::minutes(deadline_grace) {
                return Decision::base(
                    &run_id,
                    Action::Kill,
                    format!("wake is {}m past its deadline", over.whole_minutes()),
                );
            }
        }
        return Decision::base(&run_id, Action::Skip, "a wake is running".to_string());
    }

    // A person paused it: nothing scheduled starts — not the period, a timer, a check, or an
    // expiring gate. Past its `until` it holds no longer, and the wake that follows clears it.
    if state.paused_at(now) {
        let until = state.paused.as_ref().and_then(|p| p.until).map(|u| format!(" until {u}")).unwrap_or_default();
        return Decision::base(&run_id, Action::Skip, format!("paused{until}"));
    }

    if let Some(gate) = &state.gate {
        // A gate is nobody else's business: a person answers it, and `otto answer` starts the
        // next wake. An expired gate falls through to the due-time path below instead.
        let expired = gate.expires_at.map(|e| now >= e.dt()).unwrap_or(false);
        if !expired {
            return Decision::base(&run_id, Action::Skip, format!("awaiting a person on gate {}", gate.id));
        }
    }

    let attempts_now = state.spawn_attempts;
    let last_at = state.last_spawned_at.map(Timestamp::dt);

    match state.next_wake_at {
        Some(due) if due.dt() > now => return Decision::base(&run_id, Action::Skip, format!("due at {due}")),
        Some(due) if now - due.dt() < Duration::minutes(grace_minutes) => {
            return Decision::base(
                &run_id,
                Action::Defer,
                format!("due {due}, inside the {grace_minutes}m grace"),
            )
        }
        // Due, and a check script stands in front of the wake (§8.1): poke runs it directly, no
        // LLM involved, and only a real change, an error, or the safety net escalates to the
        // ordinary spawn path below.
        //
        // A check that already called for a wake is not asked again: that wake is owed until one
        // starts (`RunState::check_owes_wake`). A start the pass's limit or a backoff put off would
        // otherwise go back to the script, and an error that has cleared since reads "nothing new".
        Some(due) if state.check_gates_wake() => {
            if let Some(owed) = state.check_owes_wake() {
                let check = state.check.as_ref().expect("a wake is owed only by a check");
                let asked_at = check.last_at.map(|at| at.to_string()).unwrap_or_default();
                let (said, cause) = match owed {
                    CheckResult::Error => ("errored", WakeCause::CheckError),
                    _ => ("reported a change", WakeCause::CheckChanged),
                };
                let note = check.last_note.as_deref().map(|note| format!(" (it said: {note})")).unwrap_or_default();
                return spawn_or_back_off(
                    &run_id,
                    format!(
                        "its check {said} at {asked_at}{note} and the wake that called for has not started — starting it, without asking the script again"
                    ),
                    cause,
                    attempts_now,
                    last_at,
                    now,
                    max_attempts,
                );
            }
            return Decision::base(&run_id, Action::Check, format!("due at {due}; checking first"))
        }
        Some(_) => {}
        None => {
            // n > 0 with no outcome is the shape a SIGKILL leaves: a wake began but never got to
            // record how it ended. That's a crash to recover from, not a run that's merely new.
            let started_and_died = state.wake.as_ref().map(|w| w.n > 0 && w.outcome.is_none()).unwrap_or(false);
            if started_and_died {
                let n = state.wake.as_ref().map(|w| w.n).unwrap_or(0);
                return Decision::base(
                    &run_id,
                    Action::Recover,
                    format!("wake {n} started and died without finishing"),
                );
            }
            return spawn_or_back_off(
                &run_id,
                "stranded: nothing running, no gate, no wake time".to_string(),
                // `otto answer --no-wake` leaves a run just like this, and what it left is why.
                if state.unheard_answer.is_some() { WakeCause::GateAnswered } else { WakeCause::Stranded },
                attempts_now,
                last_at,
                now,
                max_attempts,
            );
        }
    }

    spawn_or_back_off(
        &run_id,
        format!("missed its wake at {}", state.next_wake_at.expect("Some checked above")),
        due_cause(state),
        attempts_now,
        last_at,
        now,
        max_attempts,
    )
}

/// Why a due wake with no check deciding it is due, as far as `run.json` can say. `asked_for` adds
/// what only the journal knows, when poke actually starts it.
fn due_cause(state: &RunState) -> WakeCause {
    // `decide` only gets here past an open gate if that gate has expired.
    if state.gate.is_some() {
        WakeCause::GateExpired
    } else if state.incomplete_wakes > 0 || state.start_failures > 0 || state.usage_limited() {
        WakeCause::Retry
    } else if let Some(cause) = crate::wake::follows_on(state) {
        // The process that would have started it straight away ended first.
        cause
    } else if state.wake_armed_timer() {
        WakeCause::Timer
    } else {
        WakeCause::Period
    }
}

/// A wake that looks like a timer or the period may be neither: a change landing or something asked
/// mid-wake arms the same sleep, and says what for on its `timer-armed` line. Only the line that
/// armed this very sleep counts. A run with no readable journal keeps what `run.json` said.
fn asked_for(run_id: &str, state: &RunState, decided: WakeCause) -> WakeCause {
    if !matches!(decided, WakeCause::Period | WakeCause::Timer) {
        return decided;
    }
    let Some(due) = state.next_wake_at else { return decided };
    let Ok(dir) = crate::paths::run_dir(run_id) else { return decided };
    let Ok(journal) = crate::state::links::read_to_string(dir.join("journal.jsonl")) else { return decided };
    journal
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| line["event"] == "timer-armed")
        .filter(|line| line["nextWakeAt"] == due.to_string().as_str())
        .and_then(|line| serde_json::from_value(line["cause"].clone()).ok())
        .unwrap_or(decided)
}

/// Spawn, unless our own last spawn produced nothing and it's too soon to try again.
/// "Produced nothing" is judged by `spawn_attempts` vs. whether a wake has run since: `otto wake`
/// clears the counter when it starts, so a non-zero count means the last spawn never took hold.
fn spawn_or_back_off(
    run_id: &str,
    reason: String,
    cause: WakeCause,
    attempts: u32,
    last_at: Option<OffsetDateTime>,
    now: OffsetDateTime,
    max_attempts: u32,
) -> Decision {
    let spawn = Decision { cause: Some(cause), ..Decision::base(run_id, Action::Spawn, reason) };
    let Some(last_at) = last_at else {
        return spawn;
    };
    if attempts == 0 {
        // A wake ran since the last spawn, so the count was cleared: start over.
        return spawn;
    }
    if attempts > max_attempts {
        return Decision::base(run_id, Action::Defer, format!("gave up after {max_attempts} spawns"));
    }
    if attempts >= max_attempts {
        return Decision {
            attempts: attempts + 1,
            escalate: true,
            ..Decision::base(
                run_id,
                Action::Defer,
                format!("{attempts} spawns produced no wake — giving up, a person needs to look"),
            )
        };
    }
    let wait = backoff_minutes(attempts);
    if now - last_at < Duration::minutes(wait) {
        return Decision::base(
            run_id,
            Action::Defer,
            format!("backing off {wait}m after {attempts} spawn(s) that produced no wake"),
        );
    }
    // Whatever made it due, what brings this wake is that the last spawn produced none.
    Decision { attempts: attempts + 1, cause: Some(WakeCause::Retry), ..spawn }
}

/// What one run of a check script said, and what it printed.
pub struct CheckRun {
    pub result: CheckResult,
    pub note: Option<String>,
    pub code: i32,
    pub timed_out: bool,
    pub took: Took,
}

/// How long a check script ran, in milliseconds of wall-clock time: a machine that slept while the
/// script ran shows as far more than the limit, which only counts time awake.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Took {
    /// The try whose answer counts.
    pub ms: u64,
    /// The try before it, when that one was stopped at the time limit.
    pub first_try_ms: Option<u64>,
}

/// How a check that errored ended, in words: "exit 124, timed out twice".
pub fn how_it_ended(run: &CheckRun) -> String {
    let after = match (run.timed_out, run.took.first_try_ms) {
        (true, Some(_)) => ", timed out twice",
        (true, None) => ", timed out",
        (false, Some(_)) => ", after a first try timed out",
        (false, None) => "",
    };
    format!("exit {}{after}", run.code)
}

/// What a check script's environment passes through from whoever runs it, when set: the user's
/// own basics, which launchd gives a job just as a terminal does. `SSH_AUTH_SOCK` is what lets a
/// `git fetch` over ssh work. Everything else the caller has is dropped.
const CHECK_ENV_PASSED: &[&str] = &["HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "SSH_AUTH_SOCK"];

/// Everything a check script's environment holds: the user's basics from `CHECK_ENV_PASSED`,
/// launchd's `PATH`, `OTTO_HOME`, `OTTO_RUN_ID`, `OTTO_WORKDIR` when the run has one, and
/// `OTTO_REPO` when the run has a `repo` fact. Nothing else, so a script sees the same whether
/// poke runs it under launchd or `otto check` runs it from a terminal.
pub fn check_env(run_id: &str, state: &RunState) -> Vec<(&'static str, String)> {
    let mut env: Vec<(&'static str, String)> = CHECK_ENV_PASSED
        .iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (*key, value)))
        .collect();
    env.push(("PATH", crate::paths::path_env()));
    env.push(("OTTO_HOME", crate::paths::otto_home().display().to_string()));
    env.push(("OTTO_RUN_ID", run_id.to_string()));
    if let Some(workdir) = crate::config::workdir_for(state) {
        env.push(("OTTO_WORKDIR", workdir.display().to_string()));
    }
    if let Some(repo) = state.facts.get("repo").and_then(serde_json::Value::as_str) {
        env.push(("OTTO_REPO", repo.to_string()));
    }
    env
}

/// Run a check script the way poke does — same environment, same timeout, same reading of the
/// exit code — without deciding anything. Shared with `otto check`, which runs a new script once
/// on the spot so a broken one shows now rather than when the run is next due.
///
/// The environment is exactly `check_env`, whoever runs it: started from launchd it would get
/// launchd's, from a terminal (`otto check`, a hand-run `otto poke`) the person's whole shell, and
/// a script that passes the one can fail the other. `env -i` rather than a cleared `Command` so
/// the `Exec` seam stays one argv and an environment to add.
///
/// With a `profile` (the run has a sandbox record, `sandbox::for_check`), the script is started by
/// `sandbox-exec` under it. `env` stays outside, so the working directory is entered from outside as
/// a wake's is, and the timeout covers the sandbox starting too.
///
/// A script stopped at its time limit is run once more, straight away, and the second answer is the
/// one that counts: a moment when the machine was asleep or busy shouldn't cost a wake. Only a
/// timeout is; an exit code is an answer. A second timeout is an error like any other.
pub fn execute_check(
    run_id: &str,
    state: &RunState,
    script: &str,
    profile: Option<&Path>,
    exec: &mut dyn Exec,
) -> CheckRun {
    let assignments: Vec<String> =
        check_env(run_id, state).into_iter().map(|(key, value)| format!("{key}={value}")).collect();
    let mut argv = vec!["/usr/bin/env", "-i"];
    // In the workdir, as the wakes are: the script is a copy in the run directory, so a script
    // that finds its files from its own path finds the run directory instead.
    let workdir = crate::config::workdir_for(state).filter(|dir| dir.is_dir());
    if let Some(dir) = workdir.as_ref().and_then(|dir| dir.to_str()) {
        argv.extend(["-C", dir]);
    }
    argv.extend(assignments.iter().map(String::as_str));
    let profile = profile.map(|path| path.display().to_string());
    if let Some(profile) = &profile {
        argv.extend([SANDBOX_EXEC, "-f", profile]);
    }
    argv.push(script);

    // Isolated: a script killed at its timeout takes whatever it started down with it, so a
    // hung `curl` under it can't stall this pass — and every other run's — behind it.
    let mut one_try = || {
        let (awake, clock) = (std::time::Instant::now(), std::time::SystemTime::now());
        let output = exec.exec_isolated(&argv, None, std::time::Duration::from_secs(CHECK_TIMEOUT_SECONDS));
        // `Instant` stops while the machine sleeps; the wall clock can be set back. The longer is right.
        let took = awake.elapsed().max(clock.elapsed().unwrap_or_default());
        (output, u64::try_from(took.as_millis()).unwrap_or(u64::MAX))
    };
    let (mut output, mut ms) = one_try();
    let mut first_try_ms = None;
    if output.timed_out {
        first_try_ms = Some(ms);
        (output, ms) = one_try();
    }
    let took = Took { ms, first_try_ms };
    let note = crate::exec::truncate(output.stdout.trim(), CHECK_NOTE_MAX_CHARS);
    let mut note = (!note.is_empty()).then_some(note);
    // A sandbox that wouldn't start (65: the profile didn't compile; 71: from inside another one) is an
    // error like any other code that isn't 0 or 1, so it wakes the run. Say which it was.
    if profile.is_some() && !output.timed_out && !matches!(output.code, 0 | 1) {
        if let Some(line) = output.stderr.lines().find(|line| line.starts_with("sandbox-exec:")) {
            let said = format!("its check couldn't start under its sandbox: {}", line.trim());
            note = Some(crate::exec::truncate(&said, CHECK_NOTE_MAX_CHARS));
        }
    }

    let result = if output.timed_out {
        CheckResult::Error
    } else {
        match output.code {
            0 => CheckResult::NoChange,
            1 => CheckResult::Changed,
            _ => CheckResult::Error,
        }
    };
    CheckRun { result, note, code: output.code, timed_out: output.timed_out, took }
}

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Why a check script was not run at all.
#[derive(Debug)]
pub enum CheckStop {
    /// The script couldn't be found, or is a link.
    Script(String),
    /// The run has a sandbox record and `run.json` disagrees with it, or its profile couldn't be had.
    Sandbox(String),
}

/// Everything settled before a check script runs, the same for poke and `otto check`: where the
/// script is, that it is no link, and the profile it runs under if the run has a sandbox record.
pub fn prepare_check(run_id: &str, state: &RunState) -> Result<(String, Option<PathBuf>), CheckStop> {
    let Some(check) = &state.check else {
        return Err(CheckStop::Script(format!("{run_id} has no check script")));
    };
    let dir = crate::paths::run_dir(run_id).map_err(|e| CheckStop::Script(format!("cannot resolve check script: {e}")))?;
    let script = dir.join(&check.script);
    crate::state::links::refuse_links(&script).map_err(|e| CheckStop::Script(format!("not running its check script: {e}")))?;
    let Some(script) = script.to_str() else {
        return Err(CheckStop::Script("check script path is not valid UTF-8".to_string()));
    };
    match crate::sandbox::for_check(&dir, state) {
        crate::sandbox::ForCheck::NoRecord => Ok((script.to_string(), None)),
        crate::sandbox::ForCheck::Under(profile) => Ok((script.to_string(), Some(profile))),
        crate::sandbox::ForCheck::Refused(why) => Err(CheckStop::Sandbox(why)),
    }
}

/// Runs a run's check script (§8.1) in front of its due wake and turns the result into an
/// ordinary decision: no change resolves to `Skip` — silent by default, same as `Reap` when
/// there's nothing to reap — and the run sleeps again. Anything else (a real change, a script that
/// exits with something other than 0/1, or a timeout) falls into exactly the `spawn_or_back_off`
/// path a due wake without a check takes: fail open to a real wake rather than trust a script
/// that might be wrong. So does the safety net — `wakeAfter` no-change results in a row wake the
/// run anyway, which is what catches a script that is wrong without failing.
///
/// A change or an error is asked for once. If the wake it called for doesn't start this pass (the
/// start limit, a backoff, a launcher that failed), `decide` starts it on a later pass from what
/// was recorded here and never comes back to the script first (`RunState::check_owes_wake`).
fn run_check(
    entry: &RunEntry,
    decision: Decision,
    now: OffsetDateTime,
    exec: &mut dyn Exec,
    dry_run: bool,
    max_attempts: u32,
) -> Decision {
    let RunEntry::Readable(state) = entry else {
        unreachable!("decide() never returns Check for an unreadable run")
    };
    let run_id = decision.run.clone();
    let Some(check) = &state.check else {
        unreachable!("decide() never returns Check when state.check is None")
    };

    if dry_run {
        return Decision {
            reason: format!("[dry-run] would run check script {}", check.script),
            ..decision
        };
    }

    let (script, profile) = match prepare_check(&run_id, state) {
        Ok(ready) => ready,
        Err(CheckStop::Script(why)) => return Decision::base(&run_id, Action::Error, why),
        // Not run at all, and never with no sandbox. A wake is started as for a check that errored:
        // `otto wake` compares the same record, refuses, and leaves the run blocked with what differed.
        Err(CheckStop::Sandbox(why)) => {
            return spawn_or_back_off(
                &run_id,
                format!("not running its check, which its sandbox record stands in front of: {why}; starting a wake, which is refused if they disagree"),
                WakeCause::CheckError,
                state.spawn_attempts,
                state.last_spawned_at.map(Timestamp::dt),
                now,
                max_attempts,
            );
        }
    };

    let run = execute_check(&run_id, state, &script, profile.as_deref(), exec);
    let ended = how_it_ended(&run);
    let CheckRun { result, note, code, timed_out, took } = run;
    let streak = check.consecutive_no_change + 1;
    let safety_net = result == CheckResult::NoChange && check.wake_after > 0 && streak >= check.wake_after;
    // Evidence, so it comes first and nothing depends on it: a poke dying next still leaves what
    // the script said, and a write that fails changes nothing below. One time for both, so the
    // history's latest and `check.lastAt` agree.
    let at = Timestamp::now();
    let record = crate::check_history::Record { at, code, timed_out, took_ms: took.ms, first_try_ms: took.first_try_ms, result, note: note.as_deref() };
    if let Err(e) = crate::check_history::add(&run_id, &record) {
        eprintln!("otto poke: {run_id}: could not add to its check history: {e}");
    }
    let _ = crate::state::commands::record_check(&run_id, result, note, code, timed_out, took, !safety_net, at);

    match result {
        CheckResult::NoChange if safety_net => spawn_or_back_off(
            &run_id,
            format!("check found nothing {streak} times in a row — waking anyway, in case the check is wrong"),
            WakeCause::CheckSafetyNet,
            state.spawn_attempts,
            state.last_spawned_at.map(Timestamp::dt),
            now,
            max_attempts,
        ),
        CheckResult::NoChange => Decision::base(&run_id, Action::Skip, "checked — no change; sleeping again".to_string()),
        CheckResult::Changed => spawn_or_back_off(
            &run_id,
            "check script reported a change".to_string(),
            WakeCause::CheckChanged,
            state.spawn_attempts,
            state.last_spawned_at.map(Timestamp::dt),
            now,
            max_attempts,
        ),
        CheckResult::Error => spawn_or_back_off(
            &run_id,
            format!("check script errored ({ended}) — spawning a wake to look"),
            WakeCause::CheckError,
            state.spawn_attempts,
            state.last_spawned_at.map(Timestamp::dt),
            now,
            max_attempts,
        ),
    }
}

/// A killed wake cannot run its own validator, so poke records the failure on its behalf.
/// `spawner::kill` takes the process group, not just the wrapper — otherwise the model
/// underneath would be left running.
fn kill_wake(state: &RunState, run_id: &str, reason: &str, exec: &mut dyn Exec) -> Decision {
    let wake = state.wake.as_ref();
    let holder_record = crate::liveness::read_holder(run_id);
    let landed = crate::spawner::kill(state, run_id, exec);
    let _ = crate::state::log_event(
        run_id,
        Event::WakeKilled {
            reason: reason.to_string(),
            wake: wake.map(|w| w.n),
            pid: wake.and_then(|w| w.pid),
            deadline_at: wake.map(|w| w.deadline_at),
            outcome: wake.and_then(|w| w.outcome),
            holder: Some(crate::event::KillHolder::of(wake, holder_record.as_ref())),
            holder_record,
            signal_landed: Some(landed.killed_process),
            tmux_killed: Some(landed.killed_session),
        },
    );
    match crate::wake::record_incomplete(run_id, &format!("killed by poke: {reason}")) {
        Ok(()) => Decision::base(run_id, Action::Kill, format!("killed — {reason}")),
        Err(e) => Decision::base(run_id, Action::Error, format!("killed but could not record it: {e}")),
    }
}

/// One sweep. Overdue by an hour or by three days makes no difference: each run gets at most
/// one wake, which then does exactly one reconcile — there is no backlog to replay.
#[allow(clippy::too_many_arguments)]
pub fn pass_once(
    runs: &[RunEntry],
    now: OffsetDateTime,
    liveness: &dyn Liveness,
    exec: &mut dyn Exec,
    max_starts: u32,
    grace_minutes: i64,
    dry_run: bool,
    max_attempts: u32,
    deadline_grace: i64,
) -> Vec<Decision> {
    let mut decisions = Vec::new();
    let mut started = 0u32;
    for entry in runs {
        let mut decision = decide(entry, now, liveness, grace_minutes, max_attempts, deadline_grace);
        let run_id = decision.run.clone();

        // Resolves to `Skip` (no change), or to `Spawn`/`Defer` exactly as a missed `nextWakeAt`
        // would — the existing match below handles those the same way either way arrived.
        if let Action::Check = decision.action {
            decision = run_check(entry, decision, now, exec, dry_run, max_attempts);
        }

        if decision.escalate && !dry_run {
            // Say it once, in the run's own history, and write the marker that keeps a
            // five-minute poller from repeating it every pass.
            let _ = crate::state::log_event(&run_id, Event::SpawnAbandoned { reason: decision.reason.clone() });
            let _ = crate::state::commands::record_spawn(&run_id, decision.attempts, false);
        }

        match decision.action {
            Action::Reap => {
                // Silent unless there was actually something to remove, so a directory full of
                // finished runs does not print a line each every five minutes.
                let session = crate::detach::session_name(&run_id);
                if dry_run {
                    decision.action = Action::Skip;
                } else if crate::detach::session_exists(exec, &session) {
                    crate::detach::kill_session(exec, &session);
                    decision.reason = format!("{}, reaped leftover session {session}", decision.reason);
                } else {
                    decision.action = Action::Skip;
                }
            }
            Action::Kill => {
                if dry_run {
                    decision.reason = format!("[dry-run] {}", decision.reason);
                } else {
                    // `Kill` is only ever decided for a run whose state we could read — see `decide`.
                    let RunEntry::Readable(state) = entry else {
                        unreachable!("decide() never returns Kill for an unreadable run")
                    };
                    decision = kill_wake(state, &run_id, &decision.reason.clone(), exec);
                }
            }
            Action::Recover => {
                if dry_run {
                    decision.reason = format!("[dry-run] {}", decision.reason);
                } else {
                    // `Recover` is only ever decided for a run whose state we could read — see `decide`.
                    let RunEntry::Readable(state) = entry else {
                        unreachable!("decide() never returns Recover for an unreadable run")
                    };
                    let n = state.wake.as_ref().map(|w| w.n).unwrap_or(0);
                    match crate::wake::record_incomplete_of(&run_id, n, &decision.reason.clone()) {
                        Ok(true) => {}
                        // It recorded its own end after this pass read it: nothing died.
                        Ok(false) => {
                            decision.action = Action::Skip;
                            decision.reason = format!("wake {n} finished while this pass looked at other runs");
                        }
                        Err(e) => {
                            decision = Decision {
                                action: Action::Error,
                                reason: format!("could not record the failed wake: {e}"),
                                ..decision
                            };
                        }
                    }
                }
                // No spawn this pass: `record_incomplete` armed the retry itself, so the next
                // pass will find a due wake time and honour the backoff.
            }
            Action::Spawn => {
                if started >= max_starts {
                    decision = Decision {
                        action: Action::Defer,
                        reason: format!("start limit {max_starts} reached this pass"),
                        ..decision
                    };
                } else if dry_run {
                    decision.reason = format!("[dry-run] {}", decision.reason);
                    started += 1;
                } else {
                    // Record the attempt *before* spawning, so a spawn that fails to produce a
                    // wake still counts against the backoff. Otherwise, a broken launcher would be
                    // retried every five minutes forever.
                    let _ = crate::state::commands::record_spawn(&run_id, decision.attempts, true);
                    // `Spawn` is only ever decided for a run whose state we could read — see `decide`.
                    let RunEntry::Readable(state) = entry else {
                        unreachable!("decide() never returns Spawn for an unreadable run")
                    };
                    let strategy = crate::spawner::Strategy::for_poke(state.launcher.detach);
                    let cause = asked_for(&run_id, state, decision.cause.expect("every spawn decided says why"));
                    match crate::spawner::start(&run_id, strategy, None, cause, exec) {
                        Ok(handle) => {
                            decision.reason =
                                format!("{} → {}", decision.reason, handle.description.unwrap_or_default())
                        }
                        Err(e) => {
                            decision = Decision {
                                action: Action::Error,
                                reason: format!("could not start a wake: {e}"),
                                ..decision
                            }
                        }
                    }
                    started += 1;
                }
            }
            _ => {}
        }
        decisions.push(decision);
    }
    decisions
}

#[derive(clap::Args, Debug)]
pub struct PokeArgs {
    /// Decide, print what it would do, and change nothing — no wake, no check script, no kill
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Say what it decided for every run, not only the ones where it did something
    #[arg(long)]
    pub verbose: bool,
    /// Start at most this many wakes in one pass; the rest wait for the next pass
    #[arg(long = "max-starts", default_value_t = MAX_STARTS)]
    pub max_starts: u32,
    /// Minutes past a run's wake time before poke starts it. 0: as soon as it is due
    #[arg(long, default_value_t = GRACE_MINUTES, value_name = "MINUTES")]
    pub grace: i64,
    /// Spawn attempts that produce no wake before poke gives up on a run and says so once
    #[arg(long = "max-attempts", default_value_t = MAX_SPAWN_ATTEMPTS)]
    pub max_attempts: u32,
    /// Minutes past a wake's deadline before poke kills it as stuck rather than finishing
    #[arg(long = "deadline-grace", default_value_t = DEADLINE_GRACE_MINUTES, value_name = "MINUTES")]
    pub deadline_grace: i64,
}

/// What one poke pass said, and the exit code it ends with (0 fine, 1 a decision errored, 2 poke
/// itself could not run).
#[derive(Debug, Clone, Default, Serialize)]
pub struct PokeReport {
    pub lines: Vec<String>,
    pub errors: Vec<String>,
    pub code: i32,
}

impl Default for PokeArgs {
    fn default() -> Self {
        PokeArgs {
            dry_run: false,
            verbose: false,
            max_starts: MAX_STARTS,
            grace: GRACE_MINUTES,
            max_attempts: MAX_SPAWN_ATTEMPTS,
            deadline_grace: DEADLINE_GRACE_MINUTES,
        }
    }
}

/// Every app's `poke_pass`, as lines of poke's report.
fn app_passes(apps: &[&dyn crate::app::App]) -> Vec<String> {
    apps.iter().flat_map(|app| app.poke_pass()).map(|line| format!("otto poke: {line}")).collect()
}

/// One pass: start the wakes that are due and clean up after the ones that are over. Shared by
/// `otto poke` (launchd, or by hand) and the web page's "poke now".
pub fn poke_pass(args: &PokeArgs) -> PokeReport {
    let mut report = PokeReport::default();
    // Each app's work before the pass (the changes app makes the system agents here, because poke
    // is the one thing sure to run), before the runs directory is checked or the lock taken.
    if !args.dry_run {
        for app in crate::app::registered() {
            match app.before_poke() {
                Ok(lines) => report.lines.extend(lines.into_iter().map(|line| format!("otto poke: {line}"))),
                Err(e) => report.errors.push(format!("otto poke: {e}")),
            }
        }
    }
    let runs_dir = crate::paths::runs_dir();
    if !runs_dir.is_dir() {
        report.lines.push("otto poke: no runs directory — nothing to do".to_string());
        return report;
    }

    let lock_path = match crate::paths::poke_lock_path() {
        Ok(p) => p,
        Err(e) => {
            report.errors.push(format!("otto poke: cannot create the poke lock directory: {e}"));
            report.code = 2;
            return report;
        }
    };
    let lock_file = match std::fs::OpenOptions::new().create(true).append(true).open(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            report.errors.push(format!("otto poke: cannot open {}: {e}", lock_path.display()));
            report.code = 2;
            return report;
        }
    };
    // Poke is typically invoked on a timer; the lock keeps overlapping invocations from double-
    // spawning the same stranded run instead of one just waiting its turn.
    if fs4::fs_std::FileExt::try_lock_exclusive(&lock_file).is_err() {
        report.lines.push("otto poke: another pass is still running — skipping this one".to_string());
        return report;
    }

    // The reviver's own log, looked after by the reviver alone. Whether a gap is worth saying comes
    // first, before this pass has said anything to compare with.
    let keeps_log = !args.dry_run && crate::logs::poke_writes_its_log();
    if keeps_log {
        report.lines.extend(gap_lines(&mut RealExec, crate::clock::Timestamp::now(), crate::notify::off()));
    }

    // Each app's part of the pass (the changes app's backstop for the landing step, then live tests
    // started or settled, last). Before
    // the runs are read, so a run it wakes is seen by this pass.
    if !args.dry_run {
        report.lines.extend(app_passes(crate::app::registered()));
    }
    let runs = crate::state::read_all_runs().unwrap_or_default();
    let mut exec = RealExec;
    let decisions = pass_once(
        &runs,
        crate::clock::now(),
        &LockLiveness,
        &mut exec,
        args.max_starts,
        args.grace,
        args.dry_run,
        args.max_attempts,
        args.deadline_grace,
    );
    // Read again: this pass may itself have just blocked a run (a kill, a recovered crash), and
    // that is worth saying now rather than five minutes from now. Still under the poke lock, so
    // two overlapping passes cannot both send the same notice.
    let runs = crate::state::read_all_runs().unwrap_or_default();
    let mut notices = crate::notify::pass(&runs, crate::clock::now(), &mut exec, args.dry_run);
    // Once a pass: a version read, and the claude contract started detached when that version
    // hasn't been checked yet. Nothing slow here; the run writes `contract.json` itself.
    notices.extend(crate::contract::poke_check(&mut exec, args.dry_run, &mut crate::contract::spawn_background));
    // Last thing under the lock and just before this pass's lines are printed, so that they are the
    // first in the new file and `otto agent status` has them from the start.
    if keeps_log {
        crate::logs::rotate_poke_log();
    }
    let _ = fs4::fs_std::FileExt::unlock(&lock_file);

    let stamp = crate::clock::format_iso(crate::clock::now());
    let shown: Vec<&Decision> = decisions.iter().filter(|d| args.verbose || d.action != Action::Skip).collect();
    for decision in &shown {
        report.lines.push(format!("{stamp} {}", decision.line()));
    }
    for line in &notices {
        report.lines.push(format!("{stamp} {line}"));
    }
    if shown.is_empty() && notices.is_empty() {
        report.lines.push(format!("{stamp} nothing due ({} run(s) checked)", decisions.len()));
    }
    if decisions.iter().any(|d| d.action == Action::Error) {
        report.code = 1;
    }
    report
}

/// What a pass that keeps poke's log says first: the gap line when this pass came long after the
/// last one, and the one notification about it (plan 5.4). Nothing when there was no gap or no
/// earlier pass. Called only by a pass that keeps the log, so never on a dry run.
pub fn gap_lines(exec: &mut dyn Exec, now: Timestamp, off: bool) -> Vec<String> {
    match crate::logs::gap(now) {
        Some(gap) => vec![gap.line(), crate::notify::gap(exec, &gap, off)],
        None => Vec::new(),
    }
}

/// The `otto poke` entrypoint. Returns the exit code directly (0/1/2) rather than routing
/// through `OttoError` — there's no single "otto: <message>" to print, because the decisions
/// themselves are the output.
pub fn poke_run(args: PokeArgs) -> i32 {
    let report = poke_pass(&args);
    for line in &report.lines {
        println!("{line}");
    }
    for line in &report.errors {
        eprintln!("{line}");
    }
    report.code
}

#[cfg(any(test, feature = "test-support"))]
// The otto binary's kernel_with_apps_tests reach these helpers; outside this crate's own tests the
// tests themselves are compiled out, which leaves some imports and helpers unused.
#[cfg_attr(not(test), allow(unused_imports, dead_code))]
pub mod tests {
    use super::*;
    use crate::exec::fake::FakeExec;
    use crate::exec::Output;
    use crate::liveness::fake::FakeLiveness;
    use crate::state::{test_run_state, Check, Gate, Status, Wake, WakeOutcome};
    use time::macros::datetime;

    fn now() -> OffsetDateTime {
        datetime!(2026-09-12 12:00:00 UTC)
    }

    /// A registered app's pass says its lines in poke's report; with no apps, nothing is said.
    #[test]
    fn an_app_s_poke_pass_is_reported() {
        assert!(app_passes(&[]).is_empty());
        assert_eq!(app_passes(&[&crate::app::tests::Stub]), ["otto poke: the stub's pass"]);
    }

    /// poke's log in a scratch home, with a pass stamped `minutes_ago` before now (none: no log).
    fn log_with_pass(minutes_ago: Option<i64>) -> std::path::PathBuf {
        let log = crate::paths::poke_log_path().unwrap();
        if let Some(m) = minutes_ago {
            let at = Timestamp::at(crate::clock::now() - Duration::minutes(m));
            std::fs::write(&log, format!("{at} nothing due (1 run(s) checked)\notto poke: unstamped\n")).unwrap();
        }
        log
    }

    fn sends(exec: &FakeExec) -> usize {
        exec.calls.borrow().len()
    }

    /// Plan 5.4: a long gap is one notification saying how long and since when; the gap line is
    /// stamped with this pass's time, so the next pass, reading it as the last, sends nothing.
    #[test]
    fn a_long_gap_sends_one_notification_and_the_next_pass_none() {
        let _h = crate::paths::test_support::TempHome::new();
        let log = log_with_pass(Some(9 * 60 + 12));
        let mut exec = FakeExec::new();
        let lines = gap_lines(&mut exec, Timestamp::now(), false);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains(" 9h12m since the last pass, at "), "{lines:?}");
        assert!(lines[1].contains("notify poke") && lines[1].contains("poke was down 9h12m, since ") && lines[1].ends_with("Runs that were due wake now."), "{lines:?}");
        assert!(Timestamp::parse(lines[1].split_whitespace().next().unwrap()).is_ok(), "stamped: {}", lines[1]);
        assert_eq!(sends(&exec), 1);
        let argv = exec.last_call().join(" ");
        assert!(argv.contains("otto · poke") && argv.contains("poke was down 9h12m"), "{argv}");

        // What poke prints goes to its log; the pass after it finds no gap.
        let mut text = std::fs::read_to_string(&log).unwrap();
        text.push_str(&(lines.join("\n") + "\n"));
        std::fs::write(&log, text).unwrap();
        assert!(gap_lines(&mut exec, Timestamp::now(), false).is_empty());
        assert_eq!(sends(&exec), 1);
    }

    #[test]
    fn a_short_gap_or_no_earlier_pass_sends_nothing() {
        let _h = crate::paths::test_support::TempHome::new();
        let mut exec = FakeExec::new();
        log_with_pass(None);
        assert!(gap_lines(&mut exec, Timestamp::now(), false).is_empty(), "no log");
        std::fs::write(crate::paths::poke_log_path().unwrap(), "").unwrap();
        assert!(gap_lines(&mut exec, Timestamp::now(), false).is_empty(), "an empty log");
        log_with_pass(Some(29));
        assert!(gap_lines(&mut exec, Timestamp::now(), false).is_empty(), "29 minutes");
        assert_eq!(sends(&exec), 0);
    }

    /// The same threshold as the gap line: from 30 minutes, the line and the notice come together.
    #[test]
    fn the_notice_comes_with_the_gap_line_and_only_with_it() {
        let _h = crate::paths::test_support::TempHome::new();
        log_with_pass(Some(30));
        let mut exec = FakeExec::new();
        let lines = gap_lines(&mut exec, Timestamp::now(), false);
        assert!(lines[0].contains(" 30m since the last pass") && lines[1].contains("poke was down 30m"), "{lines:?}");
        assert_eq!(sends(&exec), 1);
    }

    #[test]
    fn switched_off_sends_nothing_and_says_so() {
        let _h = crate::paths::test_support::TempHome::new();
        log_with_pass(Some(180));
        let mut exec = FakeExec::new();
        let lines = gap_lines(&mut exec, Timestamp::now(), true);
        assert!(lines[1].contains("[not sent: OTTO_NOTIFY=off] poke was down 3h0m, since "), "{lines:?}");
        assert_eq!(sends(&exec), 0);
    }

    /// A send that fails is a line in the report, and the gap is still closed by the stamped lines.
    #[test]
    fn a_failed_send_is_a_line_and_is_not_tried_again() {
        let _h = crate::paths::test_support::TempHome::new();
        let log = log_with_pass(Some(120));
        let mut exec = FakeExec::new();
        exec.queue(Output { code: 1, stderr: "osascript: no".to_string(), ..Default::default() });
        let lines = gap_lines(&mut exec, Timestamp::now(), false);
        assert!(lines[1].contains("could not send (osascript: no): poke was down 2h0m"), "{lines:?}");
        let mut text = std::fs::read_to_string(&log).unwrap();
        text.push_str(&(lines.join("\n") + "\n"));
        std::fs::write(&log, text).unwrap();
        assert!(gap_lines(&mut exec, Timestamp::now(), false).is_empty());
        assert_eq!(sends(&exec), 1);
    }

    fn at(dt: OffsetDateTime) -> Timestamp {
        Timestamp::at(dt)
    }

    fn base_state(id: &str) -> RunState {
        let mut state = test_run_state(id);
        state.status = Status::Sleeping;
        state
    }

    fn idle() -> FakeLiveness {
        FakeLiveness::new()
    }

    fn decide_with(state: &RunState, liveness: &dyn Liveness) -> Decision {
        decide(&RunEntry::Readable(state.clone()), now(), liveness, GRACE_MINUTES, MAX_SPAWN_ATTEMPTS, DEADLINE_GRACE_MINUTES)
    }

    fn wake_with(n: u32, deadline: Timestamp, pid: u32) -> Wake {
        Wake { n, started_at: deadline, deadline_at: deadline, launcher: "claude".into(), pid: Some(pid), session: None, outcome: None }
    }

    pub fn a_check(wake_after: u32) -> Check {
        Check {
            script: "artifacts/check.sh".to_string(),
            retry_seconds: None,
            wake_after,
            consecutive_no_change: 0,
            last_result: None,
            last_at: None,
            last_note: None,
            no_change_total: 0,
            pinned: true,
            set_by_wake: false,
        }
    }

    /// A sleeping run whose wake came due a minute ago (by this module's fixed `now()`), with a
    /// check standing in front of it.
    fn due_with_check(id: &str, check: Check) -> RunState {
        let mut state = base_state(id);
        state.next_wake_at = Some(at(now() - Duration::minutes(1)));
        state.check = Some(check);
        state
    }

    /// `record_check` reads and writes the *real* `run.json` on disk (same as `record_spawn`),
    /// so a test that wants to see its effect needs a run whose disk state already has the
    /// check armed — a `RunEntry` built only in memory, as `base_state` gives every other test
    /// here, would let `record_check` see `check: None` on disk and no-op. This persists it,
    /// then hands back the same `RunEntry` poke would get from `read_all_runs()`.
    pub fn init_with_check(id: &str, check: Check) -> RunEntry {
        crate::state::commands::test_init(id, "a goal").unwrap();
        crate::state::transaction(id, |_path, state| {
            state.status = Status::Sleeping;
            state.next_wake_at = Some(at(now() - Duration::minutes(1)));
            state.check = Some(check.clone());
            Ok(())
        })
        .unwrap();
        RunEntry::Readable(crate::state::read_run(id).unwrap())
    }

    fn pass(entry: RunEntry, exec: &mut FakeExec) -> Vec<Decision> {
        pass_once(&[entry], now(), &idle(), exec, MAX_STARTS, GRACE_MINUTES, false, MAX_SPAWN_ATTEMPTS, DEADLINE_GRACE_MINUTES)
    }

    // --- the cases that need no inference at all ---

    #[test]
    fn an_unreadable_run_is_left_for_a_person() {
        let entry = RunEntry::Unreadable { id: "r".to_string() };
        let decision = decide(&entry, now(), &idle(), GRACE_MINUTES, MAX_SPAWN_ATTEMPTS, DEADLINE_GRACE_MINUTES);
        assert_eq!(decision.action, Action::Skip);
    }

    #[test]
    fn a_terminal_run_is_reaped_never_spawned() {
        for status in [Status::Done, Status::Failed, Status::Stopped] {
            let mut state = base_state("r");
            state.status = status;
            // Even with a wake time long past — a retired run must never be restarted.
            state.next_wake_at = Some(at(now() - Duration::hours(30)));
            assert_eq!(decide_with(&state, &idle()).action, Action::Reap, "{status:?}");
        }
    }

    /// A pause holds back everything scheduled: a due wake, a check in front of one, an expiring
    /// gate. Past its `until` it holds nothing.
    #[test]
    fn a_paused_run_is_left_alone_until_its_pause_runs_out() {
        let mut state = due_with_check("r", a_check(24));
        state.paused = Some(crate::state::Pause { at: at(now() - Duration::hours(1)), until: None, reason: None });
        let decision = decide_with(&state, &idle());
        assert_eq!((decision.action, decision.reason.as_str()), (Action::Skip, "paused"));

        state.check = None;
        state.paused.as_mut().unwrap().until = Some(at(now() + Duration::hours(2)));
        assert_eq!(decide_with(&state, &idle()).action, Action::Skip);

        state.paused.as_mut().unwrap().until = Some(at(now() - Duration::minutes(1)));
        assert_eq!(decide_with(&state, &idle()).action, Action::Spawn, "its time is up: the missed wake comes now");
    }

    /// A wake still running when its run was paused is not killed for it — but one past its
    /// deadline still is.
    #[test]
    fn a_pause_does_not_spare_a_stuck_wake() {
        let mut state = base_state("r");
        state.paused = Some(crate::state::Pause { at: at(now()), until: None, reason: None });
        state.wake = Some(wake_with(3, at(now() - Duration::hours(1)), 4242));
        let busy = FakeLiveness::with_running(&["r"]);
        assert_eq!(decide_with(&state, &busy).action, Action::Kill);
    }

    #[test]
    fn a_future_wake_is_left_alone() {
        let mut state = base_state("r");
        state.next_wake_at = Some(at(now() + Duration::minutes(30)));
        assert_eq!(decide_with(&state, &idle()).action, Action::Skip);
    }

    // --- liveness ---

    #[test]
    fn a_running_wake_is_left_to_work() {
        let mut state = base_state("r");
        state.next_wake_at = Some(at(now() - Duration::hours(2)));
        let decision = decide_with(&state, &FakeLiveness::with_running(&["r"]));
        assert_eq!(decision.action, Action::Skip);
        assert!(decision.reason.contains("a wake is running"));
    }

    #[test]
    fn liveness_we_cannot_determine_is_treated_as_busy() {
        let mut state = base_state("r");
        state.next_wake_at = Some(at(now() - Duration::hours(2)));
        let mut liveness = FakeLiveness::new();
        liveness.set_unknown("r");
        assert_eq!(decide_with(&state, &liveness).action, Action::Skip);
    }

    #[test]
    fn a_wake_past_its_deadline_is_killed() {
        let mut state = base_state("r");
        state.wake = Some(wake_with(3, at(now() - Duration::minutes(30)), 4242));
        let decision = decide_with(&state, &FakeLiveness::with_running(&["r"]));
        assert_eq!(decision.action, Action::Kill);
        assert!(decision.reason.contains("past its deadline"));
    }

    /// The lock is held but the wake on record has finished, so the holder is a new wake that
    /// hasn't recorded itself yet, whatever the old wake's deadline says. Killing it would kill a
    /// healthy wake.
    #[test]
    fn a_finished_wake_past_its_deadline_is_not_killed() {
        let mut state = base_state("r");
        let mut wake = wake_with(44, at(now() - Duration::minutes(1170)), 4242);
        for outcome in [WakeOutcome::Complete, WakeOutcome::Incomplete] {
            wake.outcome = Some(outcome);
            state.wake = Some(wake.clone());
            let decision = decide_with(&state, &FakeLiveness::with_running(&["r"]));
            assert_eq!((decision.action, decision.reason.as_str()), (Action::Skip, "a wake is starting"), "{outcome:?}");
        }
    }

    /// A wake finishing up must not be killed out from under itself.
    #[test]
    fn a_wake_just_past_its_deadline_is_inside_the_grace() {
        let mut state = base_state("r");
        state.wake = Some(wake_with(3, at(now() - Duration::minutes(2)), 4242));
        assert_eq!(decide_with(&state, &FakeLiveness::with_running(&["r"])).action, Action::Skip);
    }

    // --- gates ---

    fn gate(id: &str, slug: &str, expires_at: Option<Timestamp>) -> Gate {
        Gate {
            id: id.to_string(),
            slug: slug.to_string(),
            file: format!("gates/{id}-{slug}.md"),
            asked_at: Timestamp::now(),
            answered_at: None,
            expires_at,
            about: None,
        }
    }

    #[test]
    fn an_open_gate_belongs_to_a_person() {
        let mut state = base_state("r");
        state.status = Status::AwaitingHuman;
        state.gate = Some(gate("001", "plan-review", None));
        let decision = decide_with(&state, &idle());
        assert_eq!(decision.action, Action::Skip);
        assert!(decision.reason.contains("gate 001"));
    }

    /// An expired gate is the one case where a gate needs a wake rather than a person: something
    /// has to record the silence and carry on.
    #[test]
    fn an_expired_gate_gets_a_wake() {
        let mut state = base_state("r");
        state.status = Status::AwaitingHuman;
        state.gate = Some(gate("001", "proposal", Some(at(now() - Duration::hours(1)))));
        state.next_wake_at = Some(at(now() - Duration::hours(1)));
        assert_eq!(decide_with(&state, &idle()).action, Action::Spawn);
    }

    #[test]
    fn a_gate_still_within_its_expiry_waits() {
        let mut state = base_state("r");
        state.status = Status::AwaitingHuman;
        state.gate = Some(gate("001", "proposal", Some(at(now() + Duration::hours(4)))));
        state.next_wake_at = Some(at(now() + Duration::hours(4)));
        assert_eq!(decide_with(&state, &idle()).action, Action::Skip);
    }

    // --- the stranded run ---

    #[test]
    fn a_run_with_nothing_at_all_pending_is_stranded_and_spawned() {
        let state = base_state("r");
        let decision = decide_with(&state, &idle());
        assert_eq!(decision.action, Action::Spawn);
        assert!(decision.reason.contains("stranded"));
    }

    // --- grace and backoff, inherited ---

    #[test]
    fn a_just_missed_wake_is_spawned_on_the_next_pass() {
        let mut state = base_state("r");
        state.next_wake_at = Some(at(now() - Duration::minutes(1)));
        let decision = decide_with(&state, &idle());
        assert_eq!(decision.action, Action::Spawn, "{}", decision.reason);
    }

    #[test]
    fn an_explicit_grace_still_defers_inside_it() {
        let mut state = base_state("r");
        state.next_wake_at = Some(at(now() - Duration::minutes(5)));
        let entry = RunEntry::Readable(state);
        let decision = decide(&entry, now(), &idle(), 15, MAX_SPAWN_ATTEMPTS, DEADLINE_GRACE_MINUTES);
        assert_eq!(decision.action, Action::Defer);
        assert!(decision.reason.contains("grace"));
    }

    #[test]
    fn a_missed_wake_past_the_grace_is_spawned_as_attempt_one() {
        let mut state = base_state("r");
        state.next_wake_at = Some(at(now() - Duration::hours(2)));
        let decision = decide_with(&state, &idle());
        assert_eq!(decision.action, Action::Spawn);
        assert_eq!(decision.attempts, 1);
    }

    #[test]
    fn a_recent_failed_spawn_backs_off_then_retries_once_elapsed() {
        let mut state = base_state("r");
        state.next_wake_at = Some(at(now() - Duration::hours(2)));
        state.spawn_attempts = 1;
        state.last_spawned_at = Some(at(now() - Duration::minutes(2)));
        assert_eq!(decide_with(&state, &idle()).action, Action::Defer);

        state.spawn_attempts = 1;
        state.last_spawned_at = Some(at(now() - Duration::minutes(20)));
        let decision = decide_with(&state, &idle());
        assert_eq!(decision.action, Action::Spawn);
        assert_eq!(decision.attempts, 2);
    }

    #[test]
    fn a_cleared_attempt_count_means_the_last_spawn_worked() {
        let mut state = base_state("r");
        state.next_wake_at = Some(at(now() - Duration::hours(2)));
        state.spawn_attempts = 0;
        state.last_spawned_at = Some(at(now() - Duration::minutes(1)));
        let decision = decide_with(&state, &idle());
        assert_eq!(decision.action, Action::Spawn);
        assert_eq!(decision.attempts, 1);
    }

    #[test]
    fn repeated_failed_spawns_escalate_once_then_give_up_quietly() {
        let mut state = base_state("r");
        state.next_wake_at = Some(at(now() - Duration::hours(9)));
        state.spawn_attempts = MAX_SPAWN_ATTEMPTS;
        state.last_spawned_at = Some(at(now() - Duration::hours(5)));
        let decision = decide_with(&state, &idle());
        assert_eq!(decision.action, Action::Defer);
        assert!(decision.escalate);

        state.spawn_attempts = MAX_SPAWN_ATTEMPTS + 1;
        let decision = decide_with(&state, &idle());
        assert_eq!(decision.action, Action::Defer);
        assert!(!decision.escalate, "it must complain only once");
    }

    #[test]
    fn the_backoff_schedule_doubles_then_caps() {
        assert_eq!(backoff_minutes(1), 5);
        assert_eq!(backoff_minutes(2), 10);
        assert_eq!(backoff_minutes(3), 20);
        assert_eq!(backoff_minutes(4), 40);
        assert_eq!(backoff_minutes(5), BACKOFF_CAP_MINUTES);
        assert_eq!(backoff_minutes(50), BACKOFF_CAP_MINUTES);
    }

    // --- opt-in check scripts (§8) ---

    #[test]
    fn a_due_wake_with_a_check_is_checked_first() {
        let decision = decide_with(&due_with_check("r", a_check(24)), &idle());
        assert_eq!(decision.action, Action::Check);
    }

    /// There is no separate cadence: nothing runs the check before the wake is due.
    #[test]
    fn a_check_waits_for_the_wake_to_come_due() {
        let mut state = due_with_check("r", a_check(24));
        state.next_wake_at = Some(at(now() + Duration::minutes(10)));
        assert_eq!(decide_with(&state, &idle()).action, Action::Skip);
    }

    /// A person's check knows nothing about why a wake armed its own timer ("CI in ten minutes"),
    /// so that wake goes ahead without it.
    #[test]
    fn a_person_s_check_does_not_stand_in_front_of_a_timer_a_wake_armed() {
        let mut state = due_with_check("r", a_check(24));
        state.armed_wake_at = state.next_wake_at;
        assert_eq!(decide_with(&state, &idle()).action, Action::Spawn);
    }

    /// A wake that did not finish is retried whatever the check says — the work is half done.
    #[test]
    fn a_check_never_stands_in_front_of_a_failed_wake_s_retry() {
        let mut state = due_with_check("r", a_check(24));
        state.incomplete_wakes = 1;
        assert_eq!(decide_with(&state, &idle()).action, Action::Spawn);
    }

    /// Nor in front of the wake after a usage limit: that wake was most likely stopped mid-work.
    #[test]
    fn a_check_never_stands_in_front_of_the_wake_after_a_usage_limit() {
        let mut state = due_with_check("r", a_check(24));
        state.limited_until = state.next_wake_at;
        assert_eq!(decide_with(&state, &idle()).action, Action::Spawn);
    }

    /// A wake's own check was armed for exactly that sleep, so it does stand in front of it.
    #[test]
    fn a_wake_s_own_check_stands_in_front_of_the_timer_it_came_with() {
        let mut check = a_check(24);
        check.pinned = false;
        let mut state = due_with_check("r", check);
        state.armed_wake_at = state.next_wake_at;
        assert_eq!(decide_with(&state, &idle()).action, Action::Check);
    }

    #[test]
    fn a_check_script_reporting_no_change_sleeps_the_run_again() {
        let _h = crate::paths::test_support::TempHome::new();
        let entry = init_with_check("p-check-none", a_check(24));
        let mut exec = FakeExec::new();
        exec.queue(Output { code: 0, stdout: "nothing new".to_string(), ..Default::default() });
        let decisions = pass(entry, &mut exec);
        assert_eq!(decisions[0].action, Action::Skip, "nothing to reap is not worth a line, same as `Reap`");
        let after = crate::state::read_run("p-check-none").unwrap();
        // Put off by a period from the real wall clock, as `arm_timer` does — so from now, not
        // from this test's fixed `now()`.
        assert!(after.next_wake_at.unwrap().dt() > crate::clock::now() + Duration::minutes(59));
        let check = after.check.expect("check must survive a no-change result");
        assert_eq!(check.consecutive_no_change, 1);
        assert_eq!(check.last_result, Some(CheckResult::NoChange));
        assert_eq!(check.no_change_total, 1, "each no-change result is a wake not spent");
        assert_eq!(check.last_note.as_deref(), Some("nothing new"), "what it saw is kept for `otto show`");
        assert!(check.last_at.is_some());
        let journal = std::fs::read_to_string(crate::paths::run_dir("p-check-none").unwrap().join("journal.jsonl")).unwrap();
        assert!(!journal.contains("check-ran"), "a no-change result must not spam the journal");
    }

    #[test]
    fn a_check_script_that_is_a_link_is_not_run() {
        let _h = crate::paths::test_support::TempHome::new();
        let entry = init_with_check("p-check-link", a_check(24));
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("theirs.sh"), "#!/bin/sh\nexit 1\n").unwrap();
        let dir = crate::paths::run_dir("p-check-link").unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("theirs.sh"), dir.join("artifacts/check.sh")).unwrap();
        let mut exec = FakeExec::new();
        let decisions = pass(entry, &mut exec);
        assert_eq!(decisions[0].action, Action::Error, "{:?}", decisions[0]);
        assert!(decisions[0].reason.contains("a link was found in the run directory"), "{}", decisions[0].reason);
        assert!(exec.calls.borrow().is_empty(), "nothing ran: {:?}", exec.calls.borrow());
    }

    /// With a profile the script is started by `sandbox-exec` under it, `env` outside; without one the
    /// command is what it always was.
    #[test]
    fn a_check_with_a_profile_runs_under_sandbox_exec_and_one_without_as_before() {
        let _h = crate::paths::test_support::TempHome::new();
        let RunEntry::Readable(state) = init_with_check("p-check-argv", a_check(24)) else { unreachable!() };
        let mut exec = FakeExec::new();
        exec.queue(Output::default());
        execute_check("p-check-argv", &state, "/run/check.sh", Some(Path::new("/p/r.check.sb")), &mut exec);
        let argv = exec.last_call();
        assert_eq!(argv[..2], ["/usr/bin/env", "-i"]);
        assert_eq!(argv[argv.len() - 4..], ["/usr/bin/sandbox-exec", "-f", "/p/r.check.sb", "/run/check.sh"], "{argv:?}");
        assert!(!argv.iter().any(|a| a.to_lowercase().contains("claude")), "nothing of claude's: {argv:?}");
        assert_eq!(exec.timeouts.borrow()[0], std::time::Duration::from_secs(CHECK_TIMEOUT_SECONDS), "the sandbox starts inside the same limit");

        exec.queue(Output::default());
        execute_check("p-check-argv", &state, "/run/check.sh", None, &mut exec);
        let plain = exec.last_call();
        assert!(!plain.iter().any(|a| a.contains("sandbox-exec")), "{plain:?}");
        let mut without: Vec<String> = argv.clone();
        without.drain(argv.len() - 4..argv.len() - 1);
        assert_eq!(plain, without, "the sandbox adds itself and changes nothing else");
    }

    /// `sandbox-exec` refusing to start (71 from inside another sandbox, 65 for a profile that won't
    /// compile) is an error, which wakes the run, and the note says it was the sandbox.
    #[test]
    fn a_sandbox_that_refuses_to_start_is_an_error_and_says_so() {
        let _h = crate::paths::test_support::TempHome::new();
        let RunEntry::Readable(state) = init_with_check("p-check-71", a_check(24)) else { unreachable!() };
        for code in [65, 71] {
            let mut exec = FakeExec::new();
            exec.queue(Output { code, stderr: "sandbox-exec: sandbox_apply: Operation not permitted\n".to_string(), ..Default::default() });
            let run = execute_check("p-check-71", &state, "/run/check.sh", Some(Path::new("/p/r.check.sb")), &mut exec);
            assert_eq!(run.result, CheckResult::Error, "exit {code} is never nothing new");
            let note = run.note.unwrap();
            assert!(note.contains("couldn't start under its sandbox") && note.contains("Operation not permitted"), "{note}");
        }
    }

    /// A record that can't be read is not the absence of one: the script isn't run, with a sandbox or
    /// without, and a wake is started as for a check that errored.
    #[test]
    fn a_run_whose_record_can_not_be_used_has_no_check_run_and_a_wake_started() {
        let _h = crate::paths::test_support::TempHome::new();
        let entry = init_with_check("p-check-badrec", a_check(24));
        let records = crate::sandbox::dir().join("runs");
        std::fs::create_dir_all(&records).unwrap();
        std::fs::write(records.join("p-check-badrec.json"), "{ not json").unwrap();
        let mut exec = FakeExec::new();
        exec.queue(Output { code: 1, ..Default::default() }); // has-session: no, for the spawn itself
        let decisions = pass(entry, &mut exec);
        assert_eq!(decisions[0].action, Action::Spawn, "{:?}", decisions[0]);
        assert!(decisions[0].reason.contains("not running its check"), "{}", decisions[0].reason);
        let calls = exec.calls.borrow();
        assert!(!calls.iter().any(|argv| argv.iter().any(|a| a.ends_with("check.sh"))), "the script ran: {calls:?}");
        let after = crate::state::read_run("p-check-badrec").unwrap();
        assert_eq!(after.check.unwrap().last_result, None, "no script ran, so there is no result");
    }

    #[test]
    fn a_check_script_reporting_a_change_falls_through_to_spawn() {
        let _h = crate::paths::test_support::TempHome::new();
        let entry = init_with_check("p-check-changed", a_check(24));
        let mut exec = FakeExec::new();
        exec.queue(Output { code: 1, ..Default::default() });
        exec.queue(Output { code: 1, ..Default::default() }); // has-session: no, for the spawn itself
        let decisions = pass(entry, &mut exec);
        assert_eq!(decisions[0].action, Action::Spawn);
        let after = crate::state::read_run("p-check-changed").unwrap();
        assert_eq!(after.check.unwrap().last_result, Some(CheckResult::Changed));
        assert_eq!(after.spawn_attempts, 1, "the check-triggered spawn goes through the same bookkeeping");
        let journal = std::fs::read_to_string(crate::paths::run_dir("p-check-changed").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("check-ran"), "a real change must be journaled");
    }

    #[test]
    fn a_check_script_error_also_spawns_rather_than_staying_silent() {
        let _h = crate::paths::test_support::TempHome::new();
        let entry = init_with_check("p-check-error", a_check(24));
        let mut exec = FakeExec::new();
        exec.queue(Output { code: 17, ..Default::default() });
        exec.queue(Output { code: 1, ..Default::default() });
        let decisions = pass(entry, &mut exec);
        assert_eq!(decisions[0].action, Action::Spawn, "fail open to a real wake, never fail closed into silence");
        let after = crate::state::read_run("p-check-error").unwrap();
        assert_eq!(after.check.unwrap().last_result, Some(CheckResult::Error));
    }

    // --- a check stopped at its time limit is tried once more (report 98) ---

    fn timed_out() -> Output {
        Output { code: 124, timed_out: true, ..Default::default() }
    }

    fn check_ran_line(id: &str) -> Option<serde_json::Value> {
        let journal = std::fs::read_to_string(crate::paths::run_dir(id).unwrap().join("journal.jsonl")).unwrap();
        journal.lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok()).find(|line| line["event"] == "check-ran")
    }

    #[test]
    fn a_check_that_times_out_once_and_then_answers_starts_no_wake() {
        let _h = crate::paths::test_support::TempHome::new();
        let entry = init_with_check("p-retry-quiet", a_check(24));
        let mut exec = FakeExec::new();
        exec.queue(timed_out());
        exec.queue(Output { code: 0, stdout: "nothing to build".to_string(), ..Default::default() });
        let decisions = pass(entry, &mut exec);
        assert_eq!(decisions[0].action, Action::Skip, "{decisions:?}");
        assert_eq!(exec.calls.borrow().len(), 2, "one more try, and no wake");
        assert_eq!(check_ran_line("p-retry-quiet"), None, "nothing new is never journaled");
        let after = crate::state::read_run("p-retry-quiet").unwrap().check.unwrap();
        assert_eq!((after.last_result, after.consecutive_no_change), (Some(CheckResult::NoChange), 1));
        assert_eq!(after.last_note.as_deref(), Some("nothing to build"));
        let history = std::fs::read_to_string(crate::paths::run_dir("p-retry-quiet").unwrap().join(crate::check_history::FILE)).unwrap();
        assert_eq!(history.lines().count(), 1, "one line a pass, however many tries: {history}");
        assert!(history.contains("\"firstTryMs\":"), "the first try is kept: {history}");
    }

    #[test]
    fn a_check_that_times_out_twice_wakes_the_run_and_the_journal_says_how_long_each_ran() {
        let _h = crate::paths::test_support::TempHome::new();
        let entry = init_with_check("p-retry-hung", a_check(24));
        let mut exec = FakeExec::new();
        exec.queue(timed_out());
        exec.queue(timed_out());
        exec.queue(Output { code: 1, ..Default::default() });
        let decisions = pass(entry, &mut exec);
        assert_eq!((decisions[0].action, decisions[0].cause), (Action::Spawn, Some(WakeCause::CheckError)), "{decisions:?}");
        assert!(decisions[0].reason.contains("(exit 124, timed out twice)"), "{}", decisions[0].reason);
        let asked = exec.calls.borrow().iter().filter(|argv| argv.iter().any(|a| a.ends_with("check.sh"))).count();
        assert_eq!(asked, 2, "tried once more, not until it answers");
        let line = check_ran_line("p-retry-hung").expect("an error is journaled");
        assert!(line["tookMs"].is_u64() && line["firstTryMs"].is_u64(), "{line}");
    }

    #[test]
    fn a_second_try_that_finds_a_change_or_fails_another_way_is_what_counts() {
        let _h = crate::paths::test_support::TempHome::new();
        for (id, code, cause) in [("p-retry-changed", 1, WakeCause::CheckChanged), ("p-retry-broke", 3, WakeCause::CheckError)] {
            let mut exec = FakeExec::new();
            exec.queue(timed_out());
            exec.queue(Output { code, ..Default::default() });
            exec.queue(Output { code: 1, ..Default::default() });
            let decisions = pass(init_with_check(id, a_check(24)), &mut exec);
            assert_eq!((decisions[0].action, decisions[0].cause), (Action::Spawn, Some(cause)), "{decisions:?}");
        }
        let line = check_ran_line("p-retry-broke").unwrap();
        assert_eq!((&line["code"], &line["timedOut"]), (&serde_json::json!(3), &serde_json::Value::Null), "{line}");
        assert!(line["firstTryMs"].is_u64(), "{line}");
    }

    /// An exit code is an answer, wrong or not: only a timeout is tried again.
    #[test]
    fn a_check_that_exits_is_never_tried_again() {
        let _h = crate::paths::test_support::TempHome::new();
        let state = base_state("p-retry-never");
        for code in [0, 1, 2, 17] {
            let mut exec = FakeExec::new();
            exec.queue(Output { code, ..Default::default() });
            let run = execute_check("p-retry-never", &state, "/run/check.sh", None, &mut exec);
            assert_eq!((run.code, run.took.first_try_ms, exec.calls.borrow().len()), (code, None, 1));
        }
    }

    // --- a wake a check called for is owed until one starts ---

    /// Answers by what it was asked, not in order, so three runs can be checked and started in one
    /// pass: a check script gets `code` (or the timeout), tmux's `has-session` says no, and
    /// everything else succeeds.
    struct Answering {
        code: i32,
        timed_out: bool,
        calls: Vec<Vec<String>>,
    }

    impl Answering {
        fn checks(code: i32, timed_out: bool) -> Self {
            Self { code, timed_out, calls: Vec::new() }
        }

        /// How many times `run`'s check script was executed.
        fn asked(&self, run: &str) -> usize {
            let its = format!("OTTO_RUN_ID={run}");
            self.calls.iter().filter(|argv| argv.iter().any(|a| a.ends_with("check.sh")) && argv.contains(&its)).count()
        }

        /// What the wake started for `run` was told is why, if one was started.
        fn started_because(&self, run: &str) -> Option<String> {
            let call = self.calls.iter().find(|c| c.contains(&"new-session".to_string()) && c.contains(&run.to_string()))?;
            let flag = call.iter().position(|a| a == "--cause")?;
            call.get(flag + 1).cloned()
        }
    }

    impl Exec for Answering {
        fn exec(
            &mut self,
            argv: &[&str],
            _env: Option<&std::collections::HashMap<String, String>>,
            _timeout: std::time::Duration,
        ) -> Output {
            self.calls.push(argv.iter().map(|a| a.to_string()).collect());
            if argv.iter().any(|a| a.ends_with("check.sh")) {
                return Output { code: self.code, timed_out: self.timed_out, ..Default::default() };
            }
            if argv.contains(&"has-session") {
                return Output { code: 1, ..Default::default() };
            }
            Output::default()
        }
    }

    /// Three due runs with checks and a start limit of two. Every script says `first` on pass one,
    /// so the third run's wake is put off by the limit; on pass two every script would say "nothing
    /// new". Hands back pass two's decision for the third run and what pass two executed.
    fn the_third_of_three_after_the_start_limit(prefix: &str, first: (i32, bool)) -> (String, Decision, Answering) {
        let ids: Vec<String> = (1..=3).map(|n| format!("{prefix}-{n}")).collect();
        let runs: Vec<RunEntry> = ids.iter().map(|id| init_with_check(id, a_check(24))).collect();
        let mut exec = Answering::checks(first.0, first.1);
        let one = pass_once(&runs, now(), &idle(), &mut exec, 2, GRACE_MINUTES, false, MAX_SPAWN_ATTEMPTS, DEADLINE_GRACE_MINUTES);
        assert_eq!(
            one.iter().map(|d| d.action).collect::<Vec<_>>(),
            vec![Action::Spawn, Action::Spawn, Action::Defer],
            "pass one starts two and puts the third off: {one:?}"
        );
        assert!(one[2].reason.contains("start limit 2"), "{}", one[2].reason);
        // A timeout is tried once more before it counts (report 98).
        let tries = if first.1 { 2 } else { 1 };
        assert_eq!(exec.asked(&ids[2]), tries, "the third run's script was asked on pass one");

        let runs: Vec<RunEntry> = ids.iter().map(|id| RunEntry::Readable(crate::state::read_run(id).unwrap())).collect();
        let mut exec = Answering::checks(0, false);
        let mut two = pass_once(&runs, now(), &idle(), &mut exec, 2, GRACE_MINUTES, false, MAX_SPAWN_ATTEMPTS, DEADLINE_GRACE_MINUTES);
        (ids[2].clone(), two.remove(2), exec)
    }

    fn check_ran_lines(id: &str) -> usize {
        let journal = std::fs::read_to_string(crate::paths::run_dir(id).unwrap().join("journal.jsonl")).unwrap();
        journal.lines().filter(|line| line.contains("\"check-ran\"")).count()
    }

    /// Report 95: a check timed out, the wake that called for was put off by the pass's start
    /// limit, and the next pass asked the script again — which by then said "nothing new", so the
    /// run slept a day on an error nobody looked at.
    #[test]
    fn a_wake_a_check_error_called_for_is_started_next_pass_without_asking_the_script_again() {
        let _h = crate::paths::test_support::TempHome::new();
        let (id, decision, exec) = the_third_of_three_after_the_start_limit("o-err", (124, true));
        assert_eq!(decision.action, Action::Spawn, "{decision:?}");
        assert_eq!(decision.cause, Some(WakeCause::CheckError), "{decision:?}");
        assert!(decision.reason.contains("its check errored at ") && decision.reason.contains("without asking the script again"), "{}", decision.reason);
        assert_eq!(exec.asked(&id), 0, "the script was run again: {:?}", exec.calls);
        assert_eq!(exec.started_because(&id).as_deref(), Some("check-error"), "{:?}", exec.calls);
        assert_eq!(check_ran_lines(&id), 1, "check-ran is journaled once, by the pass that asked");
        let after = crate::state::read_run(&id).unwrap().check.unwrap();
        assert_eq!(after.last_result, Some(CheckResult::Error), "what the check said still stands");
    }

    /// The same for a change: asking again could find the script no longer sees it.
    #[test]
    fn a_wake_a_check_change_called_for_is_started_next_pass_without_asking_the_script_again() {
        let _h = crate::paths::test_support::TempHome::new();
        let (id, decision, exec) = the_third_of_three_after_the_start_limit("o-chg", (1, false));
        assert_eq!(decision.action, Action::Spawn, "{decision:?}");
        assert_eq!(decision.cause, Some(WakeCause::CheckChanged), "{decision:?}");
        assert!(decision.reason.contains("its check reported a change at "), "{}", decision.reason);
        assert_eq!(exec.asked(&id), 0, "the script was run again: {:?}", exec.calls);
        assert_eq!(exec.started_because(&id).as_deref(), Some("check-changed"), "{:?}", exec.calls);
        assert_eq!(check_ran_lines(&id), 1, "check-ran is journaled once, by the pass that asked");
    }

    /// Owed until a wake starts, not forever: once one has started after the check spoke, the next
    /// due wake asks the script again. A wake from before it spoke settles nothing.
    #[test]
    fn a_wake_started_since_the_check_spoke_means_the_check_is_asked_again() {
        let mut check = a_check(24);
        check.last_result = Some(CheckResult::Error);
        check.last_at = Some(at(now() - Duration::hours(2)));
        check.last_note = Some("no answer from the forge".to_string());
        let mut state = due_with_check("r", check);

        let owed = decide_with(&state, &idle());
        assert_eq!((owed.action, owed.cause), (Action::Spawn, Some(WakeCause::CheckError)), "{owed:?}");
        assert!(owed.reason.contains("(it said: no answer from the forge)"), "{}", owed.reason);

        let finished = |started: OffsetDateTime| Wake { outcome: Some(WakeOutcome::Complete), ..wake_with(1, at(started), 1) };
        state.wake = Some(finished(now() - Duration::hours(3)));
        assert_eq!(decide_with(&state, &idle()).action, Action::Spawn, "a wake from before the check spoke is not the one it called for");

        state.wake = Some(finished(now() - Duration::hours(1)));
        let asked = decide_with(&state, &idle());
        assert_eq!(asked.action, Action::Check, "{asked:?}");
    }

    /// A check put in place since has said nothing yet, so nothing is owed on the old one's word;
    /// nor on a check whose last word was "nothing new".
    #[test]
    fn a_check_replaced_since_is_asked_not_owed() {
        let mut check = a_check(24);
        check.last_result = Some(CheckResult::Changed);
        check.last_at = Some(at(now() - Duration::hours(2)));
        let mut state = due_with_check("r", check.clone());
        let owed = decide_with(&state, &idle());
        assert_eq!((owed.action, owed.cause), (Action::Spawn, Some(WakeCause::CheckChanged)), "{owed:?}");

        state.check = Some(a_check(24));
        assert_eq!(state.check_owes_wake(), None);
        assert_eq!(decide_with(&state, &idle()).action, Action::Check);

        check.last_result = Some(CheckResult::NoChange);
        state.check = Some(check);
        assert_eq!(state.check_owes_wake(), None);
        assert_eq!(decide_with(&state, &idle()).action, Action::Check);
    }

    /// The safety net: a script that is wrong without failing would otherwise keep a run asleep
    /// forever. After `wakeAfter` no-change results in a row, the run wakes anyway.
    #[test]
    fn the_safety_net_wakes_the_run_after_enough_no_change_results_in_a_row() {
        let _h = crate::paths::test_support::TempHome::new();
        let mut check = a_check(3);
        check.consecutive_no_change = 2;
        let entry = init_with_check("p-check-net", check);
        let due = crate::state::read_run("p-check-net").unwrap().next_wake_at;
        let mut exec = FakeExec::new();
        exec.queue(Output { code: 0, ..Default::default() });
        exec.queue(Output { code: 1, ..Default::default() });
        let decisions = pass(entry, &mut exec);
        assert_eq!(decisions[0].action, Action::Spawn);
        assert!(decisions[0].reason.contains("3 times in a row"), "{}", decisions[0].reason);
        let after = crate::state::read_run("p-check-net").unwrap();
        assert_eq!(after.next_wake_at, due, "the wake stays due rather than being put off again");
        assert_eq!(after.check.unwrap().no_change_total, 1);
    }

    #[test]
    fn a_safety_net_of_zero_never_fires() {
        let _h = crate::paths::test_support::TempHome::new();
        let mut check = a_check(0);
        check.consecutive_no_change = 500;
        let entry = init_with_check("p-check-off", check);
        let mut exec = FakeExec::new();
        exec.queue(Output { code: 0, ..Default::default() });
        assert_eq!(pass(entry, &mut exec)[0].action, Action::Skip);
    }

    #[test]
    fn a_dry_run_check_never_executes_the_script() {
        let state = due_with_check("r", a_check(24));
        let mut exec = FakeExec::new();
        let decisions = pass_once(
            &[RunEntry::Readable(state)],
            now(),
            &idle(),
            &mut exec,
            MAX_STARTS,
            GRACE_MINUTES,
            true,
            MAX_SPAWN_ATTEMPTS,
            DEADLINE_GRACE_MINUTES,
        );
        assert_eq!(decisions[0].action, Action::Check);
        assert!(decisions[0].reason.starts_with("[dry-run]"));
        assert!(exec.calls.borrow().is_empty(), "a dry run must not shell out, same as every other action");
    }

    // --- why it started (`wake-started`'s `cause`) ---

    /// A run on disk that `shape` left as poke will find it. One pass through to the spawned argv,
    /// and what that argv tells the child to record.
    fn cause_of_the_spawn(id: &str, results: &[i32], at: OffsetDateTime, shape: impl Fn(&mut RunState, &std::path::Path)) -> String {
        crate::state::commands::test_init(id, "a goal").unwrap();
        crate::state::transaction(id, |path, state| {
            state.status = Status::Sleeping;
            state.next_wake_at = Some(Timestamp::at(now() - Duration::minutes(1)));
            shape(state, path);
            Ok(())
        })
        .unwrap();
        let entry = RunEntry::Readable(crate::state::read_run(id).unwrap());
        let mut exec = FakeExec::new();
        for code in results {
            exec.queue(Output { code: *code, ..Default::default() }); // the check script
        }
        exec.queue(Output { code: 1, ..Default::default() }); // has-session: no
        let decisions =
            pass_once(&[entry], at, &idle(), &mut exec, MAX_STARTS, GRACE_MINUTES, false, MAX_SPAWN_ATTEMPTS, DEADLINE_GRACE_MINUTES);
        assert_eq!(decisions[0].action, Action::Spawn, "{id}: {}", decisions[0].reason);
        let calls = exec.calls.borrow();
        let call = calls.iter().find(|c| c.contains(&"new-session".to_string())).expect("a session is made");
        let flag = call.iter().position(|a| a == "--cause").expect("the child is told why");
        call[flag + 1].clone()
    }

    #[test]
    fn a_wake_that_just_came_due_is_the_period_and_one_it_armed_is_its_timer() {
        let _h = crate::paths::test_support::TempHome::new();
        assert_eq!(cause_of_the_spawn("c-period", &[], now(), |_, _| {}), "period");
        assert_eq!(cause_of_the_spawn("c-timer", &[], now(), |s, _| s.armed_wake_at = s.next_wake_at), "timer");
    }

    #[test]
    fn a_check_in_front_of_the_wake_is_what_started_it() {
        let _h = crate::paths::test_support::TempHome::new();
        assert_eq!(cause_of_the_spawn("c-changed", &[1], now(), |s, _| s.check = Some(a_check(24))), "check-changed");
        assert_eq!(cause_of_the_spawn("c-error", &[17], now(), |s, _| s.check = Some(a_check(24))), "check-error");
        let two_already = |s: &mut RunState, _: &std::path::Path| {
            let mut check = a_check(3);
            check.consecutive_no_change = 2;
            s.check = Some(check);
        };
        assert_eq!(cause_of_the_spawn("c-net", &[0], now(), two_already), "check-safety-net");
    }

    #[test]
    fn an_earlier_start_that_produced_no_wake_makes_this_a_retry_whatever_made_it_due() {
        let _h = crate::paths::test_support::TempHome::new();
        let failed_start = |s: &mut RunState| {
            s.spawn_attempts = 1;
            s.last_spawned_at = Some(Timestamp::at(now() - Duration::minutes(20)));
        };
        assert_eq!(cause_of_the_spawn("c-respawn", &[], now(), |s, _| failed_start(s)), "retry");
        let checked = |s: &mut RunState, _: &std::path::Path| {
            failed_start(s);
            s.check = Some(a_check(24));
        };
        assert_eq!(cause_of_the_spawn("c-rechecked", &[1], now(), checked), "retry");
    }

    #[test]
    fn a_wake_that_did_not_finish_is_retried_and_says_so() {
        let _h = crate::paths::test_support::TempHome::new();
        assert_eq!(cause_of_the_spawn("c-incomplete", &[], now(), |s, _| s.incomplete_wakes = 1), "retry");
        assert_eq!(cause_of_the_spawn("c-limited", &[], now(), |s, _| s.limited_until = s.next_wake_at), "retry");
    }

    #[test]
    fn a_gate_that_ran_out_and_a_run_left_with_nothing_are_named() {
        let _h = crate::paths::test_support::TempHome::new();
        let expired = |s: &mut RunState, _: &std::path::Path| {
            s.status = Status::AwaitingHuman;
            s.gate = Some(gate("001", "proposal", Some(at(now() - Duration::hours(1)))));
        };
        assert_eq!(cause_of_the_spawn("c-expired", &[], now(), expired), "gate-expired");
        assert_eq!(cause_of_the_spawn("c-stranded", &[], now(), |s, _| s.next_wake_at = None), "stranded");
    }

    fn answer_not_heard() -> crate::state::UnheardAnswer {
        crate::state::UnheardAnswer {
            gate: "001".into(),
            slug: "q".into(),
            answer: "yes".into(),
            answered_at: at(now()),
            given_to_wake: None,
        }
    }

    /// `otto answer --no-wake` leaves no wake time, and the answer is what the wake is for.
    #[test]
    fn an_answer_left_without_a_wake_is_why_poke_starts_one() {
        let _h = crate::paths::test_support::TempHome::new();
        let left = |s: &mut RunState, _: &std::path::Path| {
            s.next_wake_at = None;
            s.unheard_answer = Some(answer_not_heard());
        };
        assert_eq!(cause_of_the_spawn("c-no-wake", &[], now(), left), "gate-answered");
    }

    /// The process that should have started the follow-on ended first, so poke does. It is the same
    /// wake for the same reason.
    #[test]
    fn poke_starting_a_follow_on_calls_it_one() {
        let _h = crate::paths::test_support::TempHome::new();
        let finished = |s: &mut RunState, _: &std::path::Path| {
            let mut wake = wake_with(3, at(now()), 4242);
            wake.outcome = Some(WakeOutcome::Complete);
            s.wake = Some(wake);
            s.unheard_answer = Some(answer_not_heard());
        };
        assert_eq!(cause_of_the_spawn("c-follow", &[], now(), finished), "follow-on-answer");
    }

    /// Asked mid-wake arms the same sleep a period or a timer would, so only its journal line tells
    /// it apart. `at` is the real clock's: that sleep is due at the real now.
    #[test]
    fn what_was_asked_mid_wake_is_read_from_the_line_that_armed_the_sleep() {
        let _h = crate::paths::test_support::TempHome::new();
        let later = crate::clock::now() + Duration::seconds(5);
        let asked = |look| {
            move |s: &mut RunState, path: &std::path::Path| s.wake_due_now(path, look).unwrap()
        };
        assert_eq!(cause_of_the_spawn("c-asked", &[], later, asked(crate::state::Look::Regardless)), "asked-mid-wake");
        assert_eq!(cause_of_the_spawn("c-asked2", &[], later, asked(crate::state::Look::IfItsCheckAgrees)), "asked-mid-wake");
    }

    /// The journal's word is only for the sleep it armed: a later sleep is whatever it is.
    #[test]
    fn a_cause_on_an_earlier_sleep_says_nothing_about_this_one() {
        let _h = crate::paths::test_support::TempHome::new();
        let armed_again = |s: &mut RunState, path: &std::path::Path| {
            s.wake_due_now(path, crate::state::Look::Regardless).unwrap();
            let due = at(now() - Duration::minutes(1));
            s.next_wake_at = Some(due);
            s.armed_wake_at = None;
            crate::event::record(path, &Event::TimerArmed { next_wake_at: due, note: Some("period".into()), cause: None }).unwrap();
        };
        assert_eq!(cause_of_the_spawn("c-stale", &[], now(), armed_again), "period");
        // Nor does a line about some other time, should the sleep have moved without one.
        let moved = |s: &mut RunState, path: &std::path::Path| {
            s.wake_due_now(path, crate::state::Look::Regardless).unwrap();
            s.next_wake_at = Some(at(now() - Duration::minutes(1)));
            s.armed_wake_at = None;
        };
        assert_eq!(cause_of_the_spawn("c-moved", &[], now(), moved), "period");
    }

    // --- the pass ---

    #[test]
    fn a_pass_starts_no_more_than_its_limit() {
        let _h = crate::paths::test_support::TempHome::new();
        let mut runs = Vec::new();
        for n in 0..4 {
            let id = format!("p{n}");
            crate::state::commands::test_init(&id, "a goal").unwrap();
            let mut state = base_state(&id);
            state.next_wake_at = Some(at(now() - Duration::hours(2)));
            runs.push(RunEntry::Readable(state));
        }
        let mut exec = FakeExec::new();
        let decisions = pass_once(
            &runs,
            now(),
            &idle(),
            &mut exec,
            2,
            GRACE_MINUTES,
            true,
            MAX_SPAWN_ATTEMPTS,
            DEADLINE_GRACE_MINUTES,
        );
        let spawned = decisions.iter().filter(|d| d.action == Action::Spawn).count();
        let deferred = decisions.iter().filter(|d| d.action == Action::Defer).count();
        assert_eq!(spawned, 2, "two per pass");
        assert_eq!(deferred, 2, "the rest wait for the next one");
    }

    #[test]
    fn a_dry_run_changes_nothing() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("p-dry", "a goal").unwrap();
        let mut state = base_state("p-dry");
        state.next_wake_at = Some(at(now() - Duration::hours(2)));
        let before = std::fs::read_to_string(crate::paths::run_dir("p-dry").unwrap().join("run.json")).unwrap();
        let mut exec = FakeExec::new();
        let decisions = pass_once(
            &[RunEntry::Readable(state)],
            now(),
            &idle(),
            &mut exec,
            MAX_STARTS,
            GRACE_MINUTES,
            true,
            MAX_SPAWN_ATTEMPTS,
            DEADLINE_GRACE_MINUTES,
        );
        assert!(decisions[0].reason.starts_with("[dry-run]"));
        assert!(exec.calls.borrow().is_empty(), "a dry run must not shell out");
        let after = std::fs::read_to_string(crate::paths::run_dir("p-dry").unwrap().join("run.json")).unwrap();
        assert_eq!(before, after);
    }

    /// The attempt has to be recorded before the spawn, or a launcher that always fails would be
    /// retried every five minutes forever.
    #[test]
    fn a_spawn_records_its_attempt_before_trying() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("p-att", "a goal").unwrap();
        let mut state = base_state("p-att");
        state.next_wake_at = Some(at(now() - Duration::hours(2)));
        let mut exec = FakeExec::new();
        // has-session says "no", then new-session succeeds.
        exec.queue(crate::exec::Output { code: 1, ..Default::default() });
        pass_once(
            &[RunEntry::Readable(state)],
            now(),
            &idle(),
            &mut exec,
            MAX_STARTS,
            GRACE_MINUTES,
            false,
            MAX_SPAWN_ATTEMPTS,
            DEADLINE_GRACE_MINUTES,
        );
        let after = crate::state::read_run("p-att").unwrap();
        assert_eq!(after.spawn_attempts, 1);
        assert!(after.last_spawned_at.is_some());
        // And it must NOT be in `facts`, which the wake rewrites freely.
        assert!(!after.facts.contains_key("spawnAttempts"), "control state must be out of the wake's reach");
    }

    /// A chat that may edit holds the lock while it is open. A wake on record past its deadline is
    /// then not what holds it, and poke must neither kill nor start anything: the chat is the
    /// person's, and the wake that is due runs after it.
    #[test]
    fn a_lock_a_chat_holds_is_waited_for_never_killed() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("p-chat", "a goal").unwrap();
        let dir = crate::paths::run_dir("p-chat").unwrap();
        let record = crate::liveness::Holder { chat: true, ..holder(4242, None) };
        std::fs::write(dir.join(crate::liveness::HOLDER_FILE), serde_json::to_string(&record).unwrap()).unwrap();
        let mut state = base_state("p-chat");
        state.status = Status::Running;
        state.wake = Some(wake_with(1, at(now() - Duration::hours(1)), 999999));
        let mut exec = FakeExec::new();
        let decisions = pass_once(
            &[RunEntry::Readable(state)],
            now(),
            &FakeLiveness::with_running(&["p-chat"]),
            &mut exec,
            MAX_STARTS,
            GRACE_MINUTES,
            false,
            MAX_SPAWN_ATTEMPTS,
            DEADLINE_GRACE_MINUTES,
        );
        assert_eq!(decisions[0].action, Action::Skip);
        assert!(decisions[0].reason.contains("chat is open"), "{}", decisions[0].reason);
        assert!(exec.calls.borrow().is_empty(), "nothing signalled");
    }

    /// A killed wake cannot record its own failure, so poke does it — and must leave the run
    /// somewhere something will come back to.
    #[test]
    fn killing_a_wake_records_it_as_incomplete_and_arms_a_retry() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("p-kill", "a goal").unwrap();
        let mut state = base_state("p-kill");
        state.status = Status::Running;
        state.wake = Some(wake_with(1, at(now() - Duration::hours(1)), 999999));
        let mut exec = FakeExec::new();
        let decisions = pass_once(
            &[RunEntry::Readable(state)],
            now(),
            &FakeLiveness::with_running(&["p-kill"]),
            &mut exec,
            MAX_STARTS,
            GRACE_MINUTES,
            false,
            MAX_SPAWN_ATTEMPTS,
            DEADLINE_GRACE_MINUTES,
        );
        assert_eq!(decisions[0].action, Action::Kill);
        let after = crate::state::read_run("p-kill").unwrap();
        assert_eq!(after.incomplete_wakes, 1);
        assert_eq!(after.status, crate::state::Status::Sleeping);
        assert!(after.next_wake_at.is_some(), "a killed wake must still leave a way back");
        let journal = std::fs::read_to_string(crate::paths::run_dir("p-kill").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("wake-killed"));
        // It must have tried to kill the process group, not just the wrapper.
        let calls: Vec<String> = exec.calls.borrow().iter().map(|c| c.join(" ")).collect();
        assert!(calls.iter().any(|c| c.contains("kill -TERM -999999")), "got {calls:?}");
    }

    /// Kill wake 5 (pid 4242) through `kill_wake`, with `exec`'s answers and `record` beside the
    /// lock, and return its `wake-killed` line.
    fn killed_line(id: &str, record: Option<crate::liveness::Holder>, exec: &mut FakeExec) -> serde_json::Value {
        let _ = crate::state::commands::test_init(id, "a goal");
        let dir = crate::paths::run_dir(id).unwrap();
        if let Some(record) = &record {
            std::fs::write(dir.join(crate::liveness::HOLDER_FILE), serde_json::to_string(record).unwrap()).unwrap();
        }
        let mut state = base_state(id);
        state.status = Status::Running;
        state.wake = Some(wake_with(5, at(now() - Duration::hours(1)), 4242));
        kill_wake(&state, id, "wake is 60m past its deadline", exec);
        std::fs::read_to_string(dir.join("journal.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .find(|l| l["event"] == "wake-killed")
            .expect("a wake-killed line")
    }

    fn fails() -> crate::exec::Output {
        crate::exec::Output { code: 1, ..Default::default() }
    }

    fn holder(pid: u32, wake: Option<u32>) -> crate::liveness::Holder {
        crate::liveness::Holder { pid, wake, at: at(now() - Duration::hours(2)), chat: false }
    }

    #[test]
    fn a_kill_says_what_it_acted_on_and_that_a_signal_landed() {
        let _h = crate::paths::test_support::TempHome::new();
        let mut exec = FakeExec::new();
        exec.queue(Default::default()).queue(fails()); // the signal lands; no tmux session
        let line = killed_line("p-ev", Some(holder(4242, Some(5))), &mut exec);
        assert_eq!(line["wake"], 5);
        assert_eq!(line["pid"], 4242);
        assert_eq!(line["deadlineAt"], at(now() - Duration::hours(1)).to_string());
        assert_eq!(line["outcome"], serde_json::Value::Null);
        assert!(line.as_object().unwrap().contains_key("outcome"), "no outcome is said, not left out: {line}");
        assert_eq!(line["holder"], "this-wake");
        assert_eq!(line["holderRecord"]["pid"], 4242);
        assert_eq!(line["holderRecord"]["wake"], 5);
        assert_eq!(line["signalLanded"], true);
        assert_eq!(line["tmuxKilled"], false);
    }

    #[test]
    fn a_signal_that_fails_is_recorded_as_not_landing() {
        let _h = crate::paths::test_support::TempHome::new();
        let mut exec = FakeExec::new();
        exec.queue(fails()).queue(fails()); // no such process group; no tmux session
        let line = killed_line("p-miss", Some(holder(4242, Some(5))), &mut exec);
        assert_eq!(line["signalLanded"], false);
        assert_eq!(line["tmuxKilled"], false);
    }

    #[test]
    fn a_tmux_kill_is_recorded_only_if_it_landed() {
        let _h = crate::paths::test_support::TempHome::new();
        let mut exec = FakeExec::new();
        exec.queue(fails()).queue(Default::default()).queue(Default::default()); // session there, killed
        let line = killed_line("p-tmux", None, &mut exec);
        assert_eq!(line["signalLanded"], false);
        assert_eq!(line["tmuxKilled"], true);

        let mut exec = FakeExec::new();
        exec.queue(fails()).queue(Default::default()).queue(fails()); // session there, kill refused
        let line = killed_line("p-tmux-refused", None, &mut exec);
        assert_eq!(line["tmuxKilled"], false);
    }

    /// Nothing beside the lock: an honest "not known", with no record dressed up as one.
    #[test]
    fn no_holder_record_says_not_known() {
        let _h = crate::paths::test_support::TempHome::new();
        let line = killed_line("p-none", None, &mut FakeExec::new());
        assert_eq!(line["holder"], "not-known");
        assert!(line.get("holderRecord").is_none(), "{line}");
    }

    /// The Sep 28 question. A record is this wake's only if both its number and its pid are: a
    /// leftover, a wake too new to have its number, and a number whose pid disagrees are not.
    #[test]
    fn a_record_left_by_anything_else_is_not_reported_as_this_wake_s_holder() {
        let _h = crate::paths::test_support::TempHome::new();
        for (id, record) in [
            ("p-leftover", holder(1111, Some(4))),
            ("p-same-pid", holder(4242, Some(4))),
            ("p-unnumbered", holder(1111, None)),
            ("p-other-pid", holder(1111, Some(5))),
        ] {
            let line = killed_line(id, Some(record.clone()), &mut FakeExec::new());
            assert_eq!(line["holder"], "not-this-wake", "{id}: {line}");
            assert_eq!(line["holderRecord"]["pid"], record.pid, "what was found is still shown: {line}");
            assert_eq!(line["pid"], 4242, "and can be set beside the wake it acted on: {line}");
        }
    }

    /// Without this, a wake that reliably crashes after starting would be respawned every
    /// five minutes forever: starting clears poke's attempt counter, so the backoff never bit.
    #[test]
    fn a_wake_that_started_and_died_is_recorded_rather_than_instantly_respawned() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("p-crash", "a goal").unwrap();
        let mut state = base_state("p-crash");
        state.status = Status::Running;
        // A wake began (n=1) and never recorded an outcome — the shape a SIGKILL leaves.
        state.wake = Some(wake_with(1, at(now() + Duration::hours(1)), 4242));
        let on_disk = state.wake.clone();
        crate::state::transaction("p-crash", |_, s| {
            s.wake = on_disk.clone();
            Ok(())
        })
        .unwrap();
        let decision = decide_with(&state, &idle());
        assert_eq!(decision.action, Action::Recover);

        let mut exec = FakeExec::new();
        pass_once(
            &[RunEntry::Readable(state)],
            now(),
            &idle(),
            &mut exec,
            MAX_STARTS,
            GRACE_MINUTES,
            false,
            MAX_SPAWN_ATTEMPTS,
            DEADLINE_GRACE_MINUTES,
        );
        let after = crate::state::read_run("p-crash").unwrap();
        assert_eq!(after.incomplete_wakes, 1, "the crash must count against the retry budget");
        assert_eq!(after.status, Status::Sleeping);
        assert!(after.next_wake_at.is_some(), "the retry is armed, not taken immediately");
        assert!(exec.calls.borrow().is_empty(), "nothing is spawned on the pass that records it");
    }

    /// Report 84: poke reads every run before it decides about any, and can spend seconds on other
    /// runs' check scripts first. A wake that recorded its own end in that gap looks, in the copy
    /// poke read, like one that died: it is finished, and recording it as a crash cost a retry wake.
    #[test]
    fn a_wake_that_finished_after_the_pass_read_it_is_not_recorded_as_dead() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("p-late", "a goal").unwrap();
        let mut stale = base_state("p-late");
        stale.status = Status::Running;
        stale.wake = Some(wake_with(1, at(now() + Duration::hours(1)), 4242));
        assert_eq!(decide_with(&stale, &idle()).action, Action::Recover, "the copy poke read looks dead");

        // Meanwhile the wake finished: it recorded its outcome and armed its sleep.
        let mut finished = stale.wake.clone().unwrap();
        finished.outcome = Some(crate::state::WakeOutcome::Complete);
        let due = Timestamp::at(now() + Duration::minutes(15));
        crate::state::transaction("p-late", |_, s| {
            s.wake = Some(finished.clone());
            s.status = Status::Sleeping;
            s.next_wake_at = Some(due);
            Ok(())
        })
        .unwrap();

        let mut exec = FakeExec::new();
        let decisions = pass_once(
            &[RunEntry::Readable(stale)],
            now(),
            &idle(),
            &mut exec,
            MAX_STARTS,
            GRACE_MINUTES,
            false,
            MAX_SPAWN_ATTEMPTS,
            DEADLINE_GRACE_MINUTES,
        );
        assert_eq!(decisions[0].action, Action::Skip, "{}", decisions[0].reason);
        let after = crate::state::read_run("p-late").unwrap();
        assert_eq!(after.incomplete_wakes, 0, "a finished wake is not counted as a crash");
        assert_eq!(after.next_wake_at, Some(due), "its own sleep stands, not a crash backoff");
        let journal = std::fs::read_to_string(crate::paths::run_dir("p-late").unwrap().join("journal.jsonl")).unwrap_or_default();
        assert!(!journal.contains("wake-incomplete"), "{journal}");
        assert!(exec.calls.borrow().is_empty());
    }

    /// A run that has simply never been woken is not a crash, and must start straight away.
    #[test]
    fn a_run_that_never_had_a_wake_is_spawned_not_recovered() {
        let state = base_state("p-fresh");
        let decision = decide_with(&state, &idle());
        assert_eq!(decision.action, Action::Spawn);
        assert!(decision.reason.contains("stranded"));
    }

    #[test]
    fn a_terminal_run_with_no_session_prints_nothing() {
        let _h = crate::paths::test_support::TempHome::new();
        let mut state = base_state("p-done");
        state.status = Status::Done;
        let mut exec = FakeExec::new();
        exec.queue(crate::exec::Output { code: 1, ..Default::default() }); // has-session: no
        let decisions = pass_once(
            &[RunEntry::Readable(state)],
            now(),
            &idle(),
            &mut exec,
            MAX_STARTS,
            GRACE_MINUTES,
            false,
            MAX_SPAWN_ATTEMPTS,
            DEADLINE_GRACE_MINUTES,
        );
        assert_eq!(decisions[0].action, Action::Skip, "nothing to reap is not worth a line");
    }

    #[test]
    fn a_check_script_sees_the_same_environment_whoever_runs_it() {
        // The test process stands in for a person's terminal: cargo gives it variables launchd
        // never would. `otto check` used to pass them straight through to the script.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some(), "cargo sets this for every test");
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("check.sh");
        // Written to a file: what it prints is cut to 200 characters, and a PATH alone is near that.
        let seen_file = dir.path().join("env.txt");
        std::fs::write(&script, format!("#!/bin/sh\n/usr/bin/env > '{0}'\necho \"CWD=$(pwd -P)\" >> '{0}'\nexit 0\n", seen_file.display())).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let mut state = base_state("7");
        state.facts.insert("repo".to_string(), serde_json::json!("/work/acme"));
        let work = tempfile::tempdir().unwrap();
        let workdir = work.path().canonicalize().unwrap().display().to_string();
        state.launcher.workdir = Some(workdir.clone());

        let run = execute_check("7", &state, script.to_str().unwrap(), None, &mut RealExec);

        assert_eq!(run.code, 0);
        let seen = std::fs::read_to_string(&seen_file).unwrap();
        let seen: std::collections::HashMap<&str, &str> =
            seen.lines().filter_map(|line| line.split_once('=')).collect();
        assert!(!seen.contains_key("CARGO_MANIFEST_DIR"), "the caller's environment leaked in: {seen:?}");
        assert_eq!(seen.get("PATH").copied(), Some(crate::paths::path_env().as_str()), "launchd's PATH, always");
        assert_eq!(seen.get("OTTO_RUN_ID").copied(), Some("7"));
        assert_eq!(seen.get("OTTO_REPO").copied(), Some("/work/acme"));
        assert_eq!(seen.get("OTTO_WORKDIR").copied(), Some(workdir.as_str()));
        assert_eq!(seen.get("CWD").copied(), Some(workdir.as_str()), "it runs in the workdir, as the wakes do");
        // Present, not compared: other tests point OTTO_HOME and HOME elsewhere while this one runs.
        assert!(seen.contains_key("OTTO_HOME") && seen.contains_key("HOME"), "{seen:?}");
    }
}
