//! `otto wake <id>` — run one wake, then validate what it left behind.
//!
//! A wake is one process. It orients from the run directory, does a stretch of work, reaches a
//! stopping point and exits. Nothing survives it but the run directory, which is what makes
//! "the run directory holds the truth" structurally true rather than a rule someone has to
//! remember.
//!
//! This module is the parent of that process, and the ordering of its work is the point:
//!
//! 1. Take the wake lock, so a second wake cannot start on top of this one.
//! 2. Refuse to launch at all when launching would be pointless — the run is over, its budget
//!    is spent, or its launcher could never resolve what it wraps.
//! 3. Record the wake (number, start, deadline) **before** spawning, so a crash in the next
//!    instant still leaves evidence that a wake happened.
//! 4. Spawn, and capture stdout and stderr separately — stdout is the wake's own narration and
//!    the launcher may be writing progress to stderr, and only the first is worth keeping.
//! 5. Account for what it used, from the session transcript it left behind (`transcript`).
//! 6. **Validate the contract, whatever happened to the child** (`contract`).
//! 7. Record the outcome, and on failure arm a backoff so poke retries rather than hammering.
//!
//! Step 6 is why validation lives in the parent. A wake that crashed, was killed at its
//! deadline, or simply stopped talking cannot report on itself; the process that outlives it
//! can. That is the difference between v1's silent stranded run and a retry.

pub mod contract;
pub mod launcher;
pub mod prompt;
pub mod select;
pub mod transcript;

use crate::clock::Timestamp;
use crate::error::OttoError;
use crate::event::Event;
use crate::exec::{Exec, Output, RealExec};
use crate::liveness::{Liveness, LockLiveness, WakeLock};
use crate::state::{transaction, RunState, Status, Wake, WakeOutcome};
use serde_json::Value;
use std::time::Duration;

#[derive(clap::Args, Debug, Clone)]
pub struct WakeArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// A person's answer to the open gate, handed to the wake verbatim
    #[arg(long)]
    pub answer: Option<String>,
    /// Print the run's harness policy and the modules the wake would be given, then the command that would run, and change nothing
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Run this wake in your terminal instead of backgrounding it
    #[arg(long, conflicts_with = "detach")]
    pub watch: bool,
    /// How to background this wake, overriding the run's own setting for this wake only
    #[arg(long, value_enum)]
    pub detach: Option<crate::state::Detach>,
    /// Run the wake in *this* process, whatever the run prefers.
    ///
    /// Internal, and the reason `otto wake` can default to backgrounding itself at all:
    /// `spawner::start` runs `otto wake <id>` as its child, and that child is already inside the
    /// tmux session or detached process that was just created for it. Without this it would
    /// read the run's `detach` preference, conclude it should background itself, and spawn another
    /// container — forever. Deliberately not spelled `--detach none`: that is a person choosing
    /// where a wake runs, while this is the harness telling a child it is already in place.
    #[arg(long, hide = true)]
    pub foreground: bool,
    /// What started this wake, for its `wake-started` line. Internal, like `--foreground`: whoever
    /// starts a wake says why, and this is how that reaches the child that records it. `otto wake`
    /// without it is a person asking.
    #[arg(long, hide = true, value_enum)]
    pub cause: Option<crate::event::WakeCause>,
}

/// What a wake used, and whether that could be found out at all.
///
/// This used to be parsed from a JSON result document on stdout. Without `-p` there is no such
/// document — see `launcher` for why `-p` had to go and `transcript` for what replaced it. So
/// `usage` is `None` whenever the transcript could not be read, which is an ordinary outcome
/// rather than a failure: a wake that was killed at its deadline may have written nothing, and
/// a sandbox may not be able to see `~/.claude` at all.
#[derive(Debug, Default, Clone)]
pub struct WakeResult {
    pub usage: Option<transcript::Usage>,
    /// Set when the wake ended on the account's usage limit — see `record_usage_limited`.
    pub limit: Option<transcript::UsageLimit>,
}

impl WakeResult {
    /// Zeroes when there was no transcript, so a caller does not have to branch just to journal.
    fn tokens(&self) -> transcript::Usage {
        self.usage.clone().unwrap_or_default()
    }
}

/// Hours since the run was created, for the wall-clock budget dimension. `created_at` is a
/// `Timestamp`, validated when `run.json` was deserialized — so unlike the `String` it used to
/// be, there is no parse failure left to silently read as `0.0` and disable the hours budget.
pub(crate) fn elapsed_hours(state: &RunState) -> f64 {
    (crate::clock::now() - state.created_at.dt()).as_seconds_f64() / 3600.0
}

/// Which budget dimension is spent, if any. Checked before launching, because a wake that
/// cannot afford to finish is worse than one that never starts.
///
/// Dollars are deliberately not a dimension here. Nothing can measure them without `-p`, so
/// `budget.usd` is refused at create time (`state::commands`) and never read: checking a number
/// that can only ever be zero would be a ceiling that silently never fires.
fn budget_exceeded(state: &RunState) -> Option<String> {
    let budget = &state.budget;
    if budget.wakes > 0 && budget.spent_wakes >= budget.wakes {
        return Some(format!("wake budget spent: {} of {}", budget.spent_wakes, budget.wakes));
    }
    let hours = elapsed_hours(state);
    if budget.hours > 0 && hours >= budget.hours as f64 {
        return Some(format!("time budget spent: {:.1}h of {}h", hours, budget.hours));
    }
    if budget.tokens > 0 && budget.spent_tokens >= budget.tokens {
        return Some(format!(
            "token budget spent: {} of {}",
            crate::core::humanise(budget.spent_tokens),
            crate::core::humanise(budget.tokens)
        ));
    }
    None
}

/// The command a wake — or a chat — would run, for a person to read. The harness is printed as a
/// length rather than inline: it is several KB and would bury the part a human is actually checking.
pub fn dry_run_line(argv: &[String]) -> String {
    let shown: Vec<String> = argv
        .iter()
        .map(|a| {
            if prompt::is_harness(a) || a == crate::chat::HARNESS {
                format!("<harness: {} bytes>", a.len())
            } else {
                a.clone()
            }
        })
        .collect();
    shown.join(" ")
}

/// What `otto run --dry-run` prints: the first wake's command line, for a run that does not
/// exist yet. Same argv builder as the real thing, so what it shows is what would run.
pub fn first_wake_dry_run_line(state: &crate::state::RunState, run_dir: &std::path::Path) -> Result<String, OttoError> {
    let launcher = launcher::resolve(state)?;
    let prompt = prompt::for_wake(&state.id, run_dir, state);
    let session = transcript::session_id(&state.id, 1, &Timestamp::now().to_string());
    Ok(dry_run_line(&launcher::argv(state, &launcher, &prompt, &session)))
}

pub fn wake(args: WakeArgs) -> Result<(), OttoError> {
    let mut exec = RealExec;
    run_wake(&args, &mut exec)
}

/// A wake, and then — when it claimed done, or was the check that sent a claim back — the wake
/// that follows from that, straight away and in the same place, rather than up to five minutes
/// later when poke notices. Poke is still the backstop: the next wake is due now either way, so if
/// this process dies in between, the next pass starts it.
///
/// Bounded twice over: a claim alternates checker and doer, and `maxDoneReopens` caps how often a
/// check can send it back; `MAX_FOLLOW_ONS` caps the chain should that ever be set to 0 (no limit).
pub fn run_wake(args: &WakeArgs, exec: &mut dyn Exec) -> Result<(), OttoError> {
    run_wake_with(crate::apps::APPS, args, exec)
}

/// `run_wake`, with the apps told of a completed wake given rather than the registry's.
pub fn run_wake_with(apps: &[&dyn crate::app::App], args: &WakeArgs, exec: &mut dyn Exec) -> Result<(), OttoError> {
    const MAX_FOLLOW_ONS: u32 = 6;
    run_one_wake(apps, args, exec)?;
    if args.dry_run {
        return Ok(());
    }
    for _ in 0..MAX_FOLLOW_ONS {
        // Its own cause, not the one that started the first wake: that is what brought that wake,
        // and this one is here because of how that wake ended.
        let Some(cause) = follows_on(&crate::state::read_run(&args.id)?) else {
            break;
        };
        let next = WakeArgs { answer: None, cause: Some(cause), ..args.clone() };
        // Someone else started the next wake first — the person whose answer brought it, most
        // likely, handing it over themselves. That wake is the follow-on; there is nothing to add.
        if LockLiveness.probe(&args.id).is_busy() {
            break;
        }
        match run_one_wake(apps, &next, exec) {
            // Lost the same race between the probe and the lock.
            Err(e) if e.code == 2 && LockLiveness.probe(&args.id).is_busy() => break,
            other => other?,
        }
    }
    Ok(())
}

/// Whether the wake that just finished leaves one that should start now: it completed, and either
/// claimed done (a check is next), was a check that reopened the run (the fix is next), or a person
/// answered its gate while it was still running (a wake given the answer is next — it never saw
/// it). Not when anything else holds the run — a gate, a pause, a block. Which of them it is, is that
/// wake's cause, and poke's too when this process died before starting it.
pub(crate) fn follows_on(state: &RunState) -> Option<crate::event::WakeCause> {
    use crate::event::WakeCause;
    let wake = state.wake.as_ref()?;
    if wake.outcome != Some(WakeOutcome::Complete) || state.gate.is_some() || state.is_paused() {
        return None;
    }
    if state.status != Status::Sleeping {
        return None;
    }
    if state.done_claim.as_ref().is_some_and(|c| c.by_wake == wake.n) {
        return Some(WakeCause::FollowOnClaim);
    }
    if state.last_verdict.as_ref().is_some_and(|v| !v.confirmed && v.wake == wake.n) {
        return Some(WakeCause::FollowOnReopen);
    }
    state.unheard_answer.as_ref().is_some_and(|a| a.given_to_wake != Some(wake.n)).then_some(WakeCause::FollowOnAnswer)
}

/// One wake, with the spawner injected so the whole path is testable without spending money.
fn run_one_wake(apps: &[&dyn crate::app::App], args: &WakeArgs, exec: &mut dyn Exec) -> Result<(), OttoError> {
    let run_path = crate::paths::run_dir(&args.id)?;
    // Hold the wake lock for the whole wake, taken before the state is read: this is what
    // liveness observes, and a second `otto wake` (poke, the web's wake button) refuses rather
    // than racing — so the prompt, its notes and its answer are built from a state no other wake
    // is also delivering. A dry run spawns nothing and so takes no lock.
    let mut wake_lock = if args.dry_run { None } else { Some(WakeLock::acquire(&args.id)?) };
    let state = crate::state::read_run(&args.id)?;

    // A late wake firing into a closed run is normal, and doing nothing is correct.
    if state.status.is_terminal() {
        println!("{} is {:?} — nothing to do", args.id, state.status);
        return Ok(());
    }
    let resolved = launcher::resolve(&state);
    if let Some(why) = crate::sandbox::disagreement(&run_path, &state, resolved.as_ref()) {
        return Err(crate::sandbox::refuse(&args.id, &why, args.dry_run));
    }
    // It agrees now, and a person is here to start it: the question about that is over.
    let state = if !args.dry_run && state.blocked.as_ref().is_some_and(|b| b.sandbox) {
        crate::sandbox::lift_refusal(&args.id, &state)?;
        crate::state::read_run(&args.id)?
    } else {
        state
    };
    let launcher = resolved?;
    if let Some(why) = budget_exceeded(&state) {
        return block_on_budget(&args.id, &why);
    }

    // A sandboxed wake is handed claude's sign-in and can't renew it: see that it lasts first. Only for a
    // launcher that goes through the wrapper; any other run's Keychain is never looked at.
    if !args.dry_run && crate::sandbox::through_wrapper(&launcher) {
        let ends = Timestamp::in_minutes(state.policy.max_wake_minutes as i64);
        if crate::sandbox::keep_signed_in(&args.id, ends, exec)? == crate::sandbox::Start::Later {
            return Ok(());
        }
    }

    let base = prompt::for_wake(&args.id, &run_path, &state);
    // A person's answer no wake has completed with yet is given to this one, whoever started it:
    // the answerer handing it over (`args.answer`, the same words) or a follow-on, poke or `otto
    // wake` with nothing in hand. Not to a check of a done claim — its job is the claim, cold — so
    // it waits for the wake after. Read from the same `state` as the prompt, like the notes below.
    let unheard = state
        .unheard_answer
        .clone()
        .filter(|u| state.done_claim.is_none() && args.answer.as_deref().is_none_or(|a| a.trim_end() == u.answer));
    let answer = args.answer.as_deref().or(unheard.as_ref().map(|u| u.answer.as_str()));
    let mut prompt = match answer {
        Some(answer) => prompt::answer_prompt(&base, answer, state.gate.is_some()),
        None => base,
    };
    if let Some(wait) = state.wait.as_ref().filter(|w| w.is_overdue()) {
        prompt = prompt::with_overdue_wait(&prompt, wait);
    }
    // Credentials are closed for good under an enforced profile: told up front, so a step needing one
    // (a push, `gh`) is left to the person rather than retried every wake. Before the notes, which stay last.
    if crate::sandbox::enforced(&args.id) {
        prompt = prompt::with_sandboxed(&prompt);
    }
    // Read from the same `state` the prompt is built from, so the notes marked as given below are
    // exactly the ones this wake was told — never one added a moment later.
    let notes = crate::notes::for_wake(&run_path, &state);
    if let Some(given) = &notes {
        prompt = prompt::with_notes(&prompt, &given.block);
    }

    // Ahead of the argv, because the session id is part of the command
    // line: it is what makes the wake's usage findable afterwards, so `--dry-run` has to be able
    // to show it. Capturing `started_at` early is harmless and if anything safer — the handoff
    // freshness check compares against it, and an earlier mark is the more permissive one.
    let deadline_minutes = state.policy.max_wake_minutes;
    let started_at = std::time::SystemTime::now();
    let started = Timestamp::now();
    let deadline = Timestamp::in_minutes(deadline_minutes as i64);
    let wake_number = state.wake.as_ref().map(|w| w.n).unwrap_or(0) + 1;
    let session = transcript::session_id(&args.id, wake_number, &started.to_string());

    let argv = launcher::argv(&state, &launcher, &prompt, &session);

    let modules = select::modules_for(&state);
    let module_list: Vec<String> = modules.iter().map(|m| m.to_string()).collect();
    if args.dry_run {
        println!("{}", select::dry_run_line(state.policy.harness, &modules));
        println!("{}", dry_run_line(&argv));
        return Ok(());
    }

    if let Some(lock) = &mut wake_lock {
        lock.record_wake(wake_number);
    }

    // Recorded before the spawn, so a crash in the next instant still leaves evidence.
    let id = args.id.clone();
    let launcher_name = launcher.name.clone();
    transaction(&id, |path, state| {
        state.wake = Some(Wake {
            n: wake_number,
            started_at: started,
            deadline_at: deadline,
            launcher: launcher_name.clone(),
            pid: Some(std::process::id()),
            // Written before the spawn so the transcript is findable even if this wake never
            // comes back to record what it used.
            session: Some(session.clone()),
            outcome: None,
        });
        if state.status == Status::Sleeping {
            // The timer fired; the run is working again until it says otherwise.
            state.status = Status::Running;
            state.next_wake_at = None;
        }
        // Getting this far *is* the proof a spawn took hold, so clear poke's attempt counter.
        // Without this, poke's backoff reads every spawn as having failed and defers a run whose
        // wakes are starting perfectly well — which is what happened the first time a real wake
        // was killed and poke then refused to restart it for five minutes.
        state.spawn_attempts = 0;
        if let Some(given) = &notes {
            crate::notes::mark_given(state, &given.ids, wake_number);
        }
        // Only if it is still the answer the prompt carried: one given a moment ago is not in it.
        if let (Some(given), Some(current)) = (&unheard, state.unheard_answer.as_mut()) {
            if current.is(given) {
                current.given_to_wake = Some(wake_number);
            }
        }
        // A check a wake armed belonged to the sleep that just ended; left in place it would stand
        // in front of the next period sleep too, still asking at the old wake's gap. A person's
        // check belongs to the run, and a wake is a real look at the world, so the safety net's
        // count of "nothing new" results starts again from here.
        if state.check.as_ref().is_some_and(|c| !c.pinned) {
            state.check = None;
        }
        if let Some(check) = state.check.as_mut() {
            check.consecutive_no_change = 0;
        }
        // A pause whose time has come is over; one still holding stays — a person started this
        // wake by hand, and the pause still holds back the scheduled ones after it.
        if state.paused.is_some() && !state.is_paused() {
            state.paused = None;
            crate::event::record(path, &Event::Unpaused { by: "time".to_string() })?;
        }
        crate::event::record(
            path,
            &Event::WakeStarted {
                wake: wake_number,
                deadline_at: deadline,
                launcher: launcher_name.clone(),
                session: Some(session.clone()),
                cause: args.cause,
                harness: Some(state.policy.harness.as_str().to_string()),
                modules: Some(module_list.clone()),
            },
        )
    })?;

    let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let workdir = crate::config::workdir_for(&state);
    let output = exec.exec_in(&argv_refs, workdir.as_deref(), Duration::from_secs(deadline_minutes * 60));
    // The child has exited, so its transcript is finished being written.
    let result = WakeResult {
        usage: transcript::usage_for(&args.id, &session),
        // A limit ends claude with a non-zero exit, so a clean one never needs the second read.
        limit: if output.code != 0 { transcript::limit_for(&args.id, &session) } else { None },
    };

    let finished = finish_wake(apps, &id, &run_path, started_at, &output, &result);
    // The lander asked for something to be landed: otto does it here, outside the wake, with no
    // model. What goes wrong in it is its own, and never makes a wake that completed a failed one.
    crate::landing::after_wake(&id);
    finished
}

/// Account, validate, record. Runs on every path out of a spawn, including a kill.
fn finish_wake(
    apps: &[&dyn crate::app::App],
    id: &str,
    run_path: &std::path::Path,
    started_at: std::time::SystemTime,
    output: &Output,
    result: &WakeResult,
) -> Result<(), OttoError> {
    // Usage is recorded before validation, because it was used either way.
    let used = result.tokens();
    let exit_code = output.code;
    let timed_out = output.timed_out;
    let usage_found = result.usage.is_some();
    transaction(id, |path, state| {
        state.budget.spent_wakes += 1;
        // The same total `otto usage` shows, so a budget and the report never disagree.
        state.budget.spent_tokens += used.input_tokens + used.output_tokens + used.cache_read + used.cache_creation;
        crate::event::record(
            path,
            &Event::WakeSpent {
                turns: used.turns,
                spent_wakes: state.budget.spent_wakes,
                spent_tokens: state.budget.spent_tokens,
                input_tokens: used.input_tokens,
                output_tokens: used.output_tokens,
                cache_read: used.cache_read,
                cache_creation: used.cache_creation,
                tool_errors: used.tool_errors,
            },
        )?;
        if !usage_found {
            // Not a failure: the wake is validated against its contract either way. But blind
            // accounting has to be visible, or a run of zero-token wakes reads as a run that did
            // nothing. Expected under a sandbox that cannot see `~/.claude`.
            crate::event::record(
                path,
                &Event::UsageUnavailable {
                    note: "no readable session transcript; tokens unknown for this wake".to_string(),
                },
            )?;
        }
        if exit_code != 0 {
            // The wake's own process failed. That is not the same as failing the contract — a
            // wake can exit non-zero and still stop somewhere resumable — so it gets its own line.
            // Without a result document the exit code is the only thing the child says about
            // itself, which is why `timedOut` rides along: 124 is otherwise just a number.
            crate::event::record(path, &Event::WakeReportedError { exit_code, timed_out, turns: used.turns })?;
        }
        // Warn once as a budget nears its limit, so the first sign is not the run stopping dead.
        // `budget_exceeded` handles the ceiling itself, before the next wake launches.
        if let Some(fraction) = state.budget.worst_fraction(elapsed_hours(state)) {
            // A run warned before the marker moved out of `facts` still carries it there; adopt
            // it rather than warn a second time.
            if state.budget_warned_at.is_none() {
                if let Some(Value::String(at)) = state.facts.remove("budgetWarnedAt") {
                    state.budget_warned_at = Some(Timestamp::parse(&at).unwrap_or_else(|_| Timestamp::now()));
                }
            }
            if (0.8..1.0).contains(&fraction) && state.budget_warned_at.is_none() {
                state.budget_warned_at = Some(Timestamp::now());
                crate::event::record(
                    path,
                    &Event::BudgetWarning {
                        fraction_spent: (fraction * 100.0).round() / 100.0,
                        budget: state.budget.clone(),
                    },
                )?;
            }
        }
        Ok(())
    })?;

    // A wake that finished cleanly and left nothing pending sleeps for the run's period. Only a
    // clean exit that rewrote the handoff: a crash, a kill mid-work, or a wake that did nothing
    // at all is exactly the stranded run the contract exists to catch, and it gets the backoff,
    // not a full period. A wake that armed its own timer (the start of this wake cleared the last
    // one) or opened a gate has already said what comes next.
    //
    // A wait lasts only while wakes keep re-arming it (`arm-timer --waiting-for`, same words). A
    // wake that ends on the period has not, so whatever the run waited on is over — just as an
    // `arm-timer` without `--waiting-for` ends it. Left in place, it would come back hours later
    // as an expired wait for something long since done (report 81).
    if output.code == 0 && !output.timed_out {
        transaction(id, |path, state| {
            let cap = state.policy.handoff_max_bytes as usize;
            if state.status == Status::Running
                && state.gate.is_none()
                && state.next_wake_at.is_none()
                && contract::handoff_is_fresh(path, started_at, cap).is_ok()
            {
                let next = state.period_wake_at();
                state.status = Status::Sleeping;
                state.next_wake_at = Some(next);
                state.wait = None;
                crate::event::record(
                    path,
                    &Event::TimerArmed { next_wake_at: next, note: Some("period".to_string()), cause: None },
                )?;
            }
            Ok(())
        })?;
    }

    // Re-read: the wake wrote to run.json while it ran, and that is what gets validated.
    let state = crate::state::read_run(id)?;
    let mut outcome = contract::validate(run_path, &state, started_at);

    // A timed-out or crashed child usually fails the contract anyway, but say which it was —
    // "killed at its deadline" and "ended without a gate" want different fixes.
    if let contract::Outcome::Incomplete(why) = &outcome {
        let detail = if output.timed_out {
            format!("killed at its deadline; {why}")
        } else if output.code != 0 {
            format!("exited {}; {why}", output.code)
        } else {
            why.clone()
        };
        outcome = contract::Outcome::Incomplete(detail);
    }

    match &outcome {
        contract::Outcome::Complete => {
            // Taken outside the lock: it runs git in the run's repos.
            let mark = crate::progress::mark_with(apps, run_path, &state);
            let mut stalled = None;
            let mut status_left = None;
            transaction(id, |path, state| {
                if let Some(wake) = state.wake.as_mut() {
                    wake.outcome = Some(WakeOutcome::Complete);
                }
                state.incomplete_wakes = 0;
                state.clear_start_failures();
                let n = state.wake.as_ref().map(|w| w.n).unwrap_or(0);
                // Only a wake that met the contract delivers its notes; a crashed one leaves them
                // for the next wake to be given again.
                if n > 0 {
                    crate::notes::deliver(path, state, n)?;
                    hear_answer(path, state, n)?;
                }
                // Asked for while this wake ran. Only a sleep is overridden: a gate it opened, a
                // block or a pause has its own way back, and that wake reads the world anyway.
                if let Some(look) = state.wake_again.take() {
                    if state.status == Status::Sleeping && state.gate.is_none() && !state.is_paused() {
                        state.wake_due_now(path, look)?;
                    }
                }
                let progress = crate::progress::account(state, mark.clone(), n);
                if crate::progress::stalled(state) {
                    stalled = Some(state.ticks_without_progress);
                    let from = crate::state::commands::status_str(state.status).to_string();
                    let reason = format!("{} wakes in a row changed nothing", state.ticks_without_progress);
                    state.block(crate::state::BlockedCause::Stall, Some(reason.clone()));
                    crate::event::record(
                        path,
                        &Event::StatusChanged {
                            from,
                            to: "blocked".into(),
                            reason: Some(reason),
                            because: Some(crate::state::BlockedCause::Stall.label().into()),
                            left_open: Vec::new(),
                        },
                    )?;
                }
                if n > 0 && !state.status.is_terminal() {
                    if let Some(flag) = crate::apps::outputs::status_not_updated(path, n) {
                        crate::event::record(path, &flag.clone().into())?;
                        if let crate::apps::outputs::OutputsEvent::StatusNotUpdated { said, .. } = flag {
                            status_left = Some(said.join(", "));
                        }
                    }
                }
                crate::event::record(
                    path,
                    &Event::WakeComplete { status: crate::state::commands::status_str(state.status).to_string(), progress },
                )?;
                for app in apps {
                    app.wake_completed(id, path, state, n);
                }
                Ok(())
            })?;
            if let Some(wakes) = stalled {
                open_stall_gate(id, run_path, wakes)?;
            }
            // Tokens rather than dollars: there is no per-wake dollar figure to report without
            // `-p`, and an estimate dressed up as a measurement is worse than neither.
            println!(
                "wake complete — {} ({} turns, {} in / {} out tokens{})",
                describe_stop(&state),
                used.turns,
                used.input_tokens,
                used.output_tokens,
                if usage_found { "" } else { " — usage unavailable" },
            );
            if let Some(said) = status_left {
                println!("  status not updated — the wake said something new ({said}) and left the status as it was");
            }
            Ok(())
        }
        contract::Outcome::Incomplete(why) => {
            // Keep what the wake said, but only when it failed. A wake's narration is otherwise
            // discarded on purpose — the journal is the audit trail, and a transcript per wake
            // would bury it. But a wake that did not finish is precisely the case where the
            // narration is the only clue, and there is no session left to scroll back through.
            let dump = run_path.join(format!("wake-{}-output.txt", state.wake.as_ref().map(|w| w.n).unwrap_or(0)));
            let body = format!(
                "wake failed the contract: {why}\n\nexit code: {}{}\n\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
                output.code,
                if output.timed_out { " (killed at its deadline)" } else { "" },
                output.stdout.trim(),
                output.stderr.trim(),
            );
            let _ = crate::state::write_atomic(&dump, &body);
            match &result.limit {
                Some(limit) => {
                    let next = record_usage_limited(id, limit)?;
                    println!("wake stopped by the usage limit — sleeping until {next}\n  what it said: {}", dump.display());
                }
                None if couldnt_start(output, result, started_at.elapsed().unwrap_or_default())
                    && contract::handoff_is_fresh(run_path, started_at, 0).is_err() =>
                {
                    let next = record_start_failure(id, &claude_said(output).unwrap_or_else(|| why.clone()))?;
                    println!("the wake never got going — retrying at {next}\n  what it said: {}", dump.display());
                }
                None => {
                    record_incomplete(id, why)?;
                    println!("wake incomplete — {why}\n  what it said: {}", dump.display());
                }
            }
            Ok(())
        }
    }
}

/// Wake `n` completed. An answer it was given has been heard, and no wake is given it again. One it
/// was not given landed while it ran: the next wake is due now, not a period on, and is given it.
/// `run_wake` starts that wake straight away (`follows_on`); this is for when nothing does — the
/// process ends first — so poke's next pass starts it rather than the period's end.
fn hear_answer(path: &std::path::Path, state: &mut RunState, n: u32) -> Result<(), OttoError> {
    let Some(unheard) = &state.unheard_answer else { return Ok(()) };
    if unheard.given_to_wake == Some(n) {
        state.unheard_answer = None;
        return Ok(());
    }
    if state.status == Status::Sleeping && state.gate.is_none() && !state.is_paused() {
        let now = Timestamp::now();
        state.next_wake_at = Some(now);
        crate::event::record(
            path,
            &Event::TimerArmed { next_wake_at: now, note: Some(format!("gate {} answered mid-wake", unheard.gate)), cause: None },
        )?;
    }
    Ok(())
}

/// Record a wake the account's usage limit stopped, and sleep the run until the limit resets.
///
/// Not `record_incomplete`. Every wake until the reset fails the same way, a few seconds in, so
/// the backoff's retries were five quick failures that blocked a run which only had to wait —
/// observed on a live `dev-flow` run, blocked at 22:23 by a limit that lifted at 23:40. So the wake
/// is not counted toward `maxIncompleteWakes`, and the run sleeps to a minute past the reset (for
/// clock skew). With no reset time in the transcript, or one already gone, it sleeps an hour or five
/// minutes and the next wake finds out. `limitedUntil` marks the sleep, so a check script does not
/// stand in front of the resume — the wake was likely stopped mid-work — and the list says why.
pub fn record_usage_limited(id: &str, limit: &transcript::UsageLimit) -> Result<Timestamp, OttoError> {
    let next = match limit.resets_at {
        Some(at) if !at.is_past() => Timestamp::at(at.dt() + time::Duration::minutes(1)),
        Some(_) => Timestamp::in_minutes(5),
        None => Timestamp::in_minutes(60),
    };
    transaction(id, |path, state| {
        if let Some(wake) = state.wake.as_mut() {
            wake.outcome = Some(WakeOutcome::Incomplete);
        }
        state.status = Status::Sleeping;
        state.next_wake_at = Some(next);
        state.limited_until = Some(next);
        crate::event::record(path, &Event::UsageLimited { limit: limit.kind.clone(), resets_at: limit.resets_at })?;
        crate::event::record(path, &Event::TimerArmed { next_wake_at: next, note: Some("usage limit".to_string()), cause: None })
    })?;
    Ok(next)
}

/// How long a wake with no readable transcript may have run and still count as never having got
/// going. A real wake spends longer than this just orienting.
const COULDNT_START_SECONDS: u64 = 30;

/// Whether a failed wake never got going at all: claude exited non-zero having produced nothing —
/// no output tokens, or, with no transcript to read, within seconds. (The caller also requires that
/// it never rewrote the handoff: a wake that did that got going, whatever else happened.) Seen as
/// five wakes in a row of two live runs, one turn and zero tokens each, every one printing "Failed
/// to authenticate: OAuth session expired and could not be refreshed": the runs were fine, the
/// login was not, and blocking each run on a gate asked its owner a question about their account
/// dressed up as a question about the work. They sat blocked for five days.
pub fn couldnt_start(output: &Output, result: &WakeResult, ran: Duration) -> bool {
    if output.code == 0 || output.timed_out {
        return false;
    }
    match &result.usage {
        Some(usage) => usage.output_tokens == 0,
        None => ran < Duration::from_secs(COULDNT_START_SECONDS),
    }
}

/// The first thing claude printed, when it printed anything — for a wake that couldn't start, that
/// is the whole story ("Failed to authenticate: …").
fn claude_said(output: &Output) -> Option<String> {
    [output.stdout.as_str(), output.stderr.as_str()]
        .iter()
        .flat_map(|text| text.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| crate::exec::truncate(line, 200))
}

/// Record a wake that never got going, and try again later — for as long as it takes. Not counted
/// toward `maxIncompleteWakes`: nothing about the run is wrong, so nothing about it should block.
/// Poke tells the person after a few in a row (`notify`), and the list says so; the backoff caps at
/// an hour, so a run comes back within the hour of whatever broke being fixed.
pub fn record_start_failure(id: &str, why: &str) -> Result<Timestamp, OttoError> {
    let mut next = Timestamp::now();
    transaction(id, |path, state| {
        if let Some(wake) = state.wake.as_mut() {
            wake.outcome = Some(WakeOutcome::Incomplete);
        }
        state.start_failures += 1;
        state.start_failure = Some(why.to_string());
        let consecutive = state.start_failures;
        crate::event::record(path, &Event::StartFailed { reason: why.to_string(), consecutive })?;
        next = Timestamp::in_minutes(crate::poke::backoff_minutes(consecutive));
        // With a question open the run waits on the person, as it did before this wake.
        if state.gate.is_some() {
            if state.status != Status::Blocked {
                state.status = Status::AwaitingHuman;
            }
            return Ok(());
        }
        state.status = Status::Sleeping;
        state.next_wake_at = Some(next);
        crate::event::record(
            path,
            &Event::TimerArmed { next_wake_at: next, note: Some("couldn't start; retrying".to_string()), cause: None },
        )
    })?;
    Ok(next)
}

/// Record a wake that did not finish, and arrange for another attempt.
///
/// Shared with `poke`, which reaches the same conclusion by a different route: it kills a wake
/// that has outlived its deadline, and a killed wake cannot record its own failure. Both paths
/// must leave the run in a state something will come back to, or the failure to finish becomes a
/// failure to ever run again.
pub fn record_incomplete(id: &str, why: &str) -> Result<(), OttoError> {
    record_incomplete_unless_ended(id, None, why).map(|_| ())
}

/// `record_incomplete`, for poke's finding that wake `n` died: unless, by the time the run's own
/// lock is held, wake `n` is no longer the unfinished one on record. Poke reads every run before it
/// decides about any, and a pass can spend seconds on others' check scripts first: a wake that
/// recorded its own end in that gap is finished, not dead (report 84). Says whether it recorded.
pub fn record_incomplete_of(id: &str, n: u32, why: &str) -> Result<bool, OttoError> {
    record_incomplete_unless_ended(id, Some(n), why)
}

fn record_incomplete_unless_ended(id: &str, only: Option<u32>, why: &str) -> Result<bool, OttoError> {
    let state = crate::state::read_run(id)?;
    let limit = state.policy.max_incomplete_wakes;
    let mut consecutive = 0u32;
    let mut gave_up = false;
    let why_owned = why.to_string();
    let mut recorded = false;
    transaction(id, |path, state| {
        if let Some(n) = only {
            let still_unfinished = state.wake.as_ref().map(|w| w.n == n && w.outcome.is_none()).unwrap_or(false);
            if !still_unfinished {
                return Ok(());
            }
        }
        recorded = true;
        if let Some(wake) = state.wake.as_mut() {
            wake.outcome = Some(WakeOutcome::Incomplete);
        }
        state.incomplete_wakes += 1;
        // This one got going, so whatever kept wakes from starting is over.
        state.clear_start_failures();
        consecutive = state.incomplete_wakes;
        crate::event::record(path, &Event::WakeIncomplete { reason: why_owned.clone(), consecutive })?;
        if limit > 0 && consecutive >= limit {
            // Retrying forever is the expensive failure. Hand it to a person, in a state a
            // person can actually act on.
            gave_up = true;
            state.block(crate::state::BlockedCause::WakeFailures, Some(why_owned.clone()));
        } else {
            // Back off rather than hammer: whatever broke may need a moment.
            let minutes = crate::poke::backoff_minutes(consecutive);
            let next = Timestamp::in_minutes(minutes);
            state.status = Status::Sleeping;
            state.next_wake_at = Some(next);
            crate::event::record(
                path,
                &Event::TimerArmed { next_wake_at: next, note: Some("wake-incomplete backoff".to_string()), cause: None },
            )?;
        }
        Ok(())
    })?;
    if gave_up {
        open_stuck_gate(id, &why_owned, consecutive)?;
    }
    Ok(recorded)
}


fn describe_stop(state: &RunState) -> String {
    match state.status {
        Status::AwaitingHuman => match &state.gate {
            Some(gate) => format!("waiting on gate {} ({})", gate.id, gate.slug),
            None => "awaiting a human".to_string(),
        },
        Status::Sleeping => match &state.next_wake_at {
            Some(at) => format!("sleeping until {at}"),
            None => "sleeping until ?".to_string(),
        },
        other => format!("{other:?}").to_lowercase(),
    }
}

/// `blocked` on its own would strand the run, so a gate goes with it — the contract this
/// module enforces applies to otto's own writes too.
fn open_stuck_gate(id: &str, why: &str, consecutive: u32) -> Result<(), OttoError> {
    let short = crate::paths::short_id(id);
    let question = format!(
        "# I keep stopping before I finish\n\n\
         I started work {consecutive} times in a row and each time stopped without leaving things where \
         I could pick them up again, so I've stopped trying until you say.\n\n\
         The last time: {}\n\n\
         That usually means my instructions ask for something I can't do on my own — most often waiting \
         for a reply in the session, which nobody is there to give — or the work is stuck on something \
         outside me. What each attempt said is in its log (`otto logs {short}`).\n\n\
         ## Options\n\n\
         - **Retry** — try again; right once the cause is fixed.\n\
         - **Stop** — retire this run.\n\n\
         Nothing happens until you answer.",
        plain_failure(why)
    );
    crate::state::ops::open_gate(id, "keeps-stopping", &question, None)?;
    Ok(())
}

/// The stall guard, enforced by otto rather than left to a wake to notice: `wakes` in a row met the
/// contract and changed nothing it can see (`progress`). Nothing failed, so the question is only
/// whether to keep looking.
fn open_stall_gate(id: &str, run_dir: &std::path::Path, wakes: u32) -> Result<(), OttoError> {
    let handoff = crate::state::links::read_to_string(run_dir.join(crate::state::commands::HANDOFF_FILE)).unwrap_or_default();
    let stands = crate::core::where_this_is(&handoff)
        .map(|said| format!("\n\nWhere it stands, as I last put it: {said}"))
        .unwrap_or_default();
    let question = format!(
        "# Nothing has changed in a while\n\n\
         I've looked {wakes} times in a row and found nothing to do: no commits, nothing published or \
         sent, nothing ticked off or recorded. Nothing has failed — what I'm waiting on may just be \
         slow — but each look costs, so I've stopped until you say.{stands}\n\n\
         ## Options\n\n\
         - **Keep going** — carry on as before; I'll ask again if another {wakes} go by the same way.\n\
         - **Stop** — retire this run.\n\n\
         Nothing happens until you answer."
    );
    crate::state::ops::open_gate(id, "nothing-changing", &question, None)?;
    Ok(())
}

/// A contract failure (`contract::stopping_state_is_legal`, `handoff_is_fresh`), said for a person.
/// The original rides along in brackets, because it is what the logs will show.
fn plain_failure(why: &str) -> String {
    let said = if why.contains("killed at its deadline") {
        "it ran past its time limit and was stopped"
    } else if why.contains("nothing would ever bring this run back") || why.contains("nextWakeAt is unset") {
        "it stopped without asking anything or saying when to come back"
    } else if why.contains("was not written") || why.contains("was not rewritten") || why.contains("is empty") {
        "it stopped without writing down where it got to"
    } else if why.contains("over the") && why.contains("cap") {
        "its notes for next time grew past their size limit"
    } else if why.contains("no gate open") {
        "it said it was waiting on you without asking a question"
    } else if why.contains("without a verdict") {
        "it was checking whether the work was finished, and stopped without saying"
    } else {
        "it stopped part-way"
    };
    format!("{said} ({why}).")
}

fn block_on_budget(id: &str, why: &str) -> Result<(), OttoError> {
    let already_gated = crate::state::read_run(id)?.gate.is_some();
    transaction(id, |path, state| {
        state.block(crate::state::BlockedCause::Budget, Some(why.to_string()));
        crate::event::record(path, &Event::BudgetExhausted { reason: why.to_string() })
    })?;
    if !already_gated {
        let question = format!(
            "Run `{id}` has stopped because its {why}.\n\nNothing is wrong with the work; it has \
             reached a ceiling set when the run was created.\n\n## Options\n\n\
             - **Raise the budget** — `otto state get {id} --field budget` shows the current one.\n\
             - **Stop the run** — `otto stop {id}`.\n\nDefault: stop. No further wakes will run."
        );
        crate::state::ops::open_gate(id, "budget", &question, None)?;
    }
    Err(OttoError::conflict(format!("{id}: {why}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::fake::FakeExec;
    use crate::paths::test_support::TempHome;
    use crate::state::commands::{test_init, HANDOFF_FILE};
    use crate::state::read_run;
    use serde_json::json;

    /// Stand in for the session transcript claude leaves behind, written *during* the spawn.
    ///
    /// The session id is read back out of `run.json` rather than hardcoded, because that is the
    /// real mechanism: otto records the id before spawning and finds the transcript by it
    /// afterwards. A test that invented its own id would exercise neither half.
    fn leave_transcript(id: &str, turns: u64, input: u64, output: u64, tool_errors: u64) {
        let state = read_run(id).unwrap();
        let session = state
            .wake
            .as_ref()
            .and_then(|w| w.session.clone())
            .expect("the session id is recorded before the spawn");
        let dir = crate::paths::claude_projects_dir().join("-w-test");
        std::fs::create_dir_all(&dir).unwrap();
        let mut lines: Vec<String> = (0..turns)
            .map(|_| {
                json!({"type": "assistant", "message": {"usage": {
                    "input_tokens": input, "output_tokens": output,
                    "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
                }}})
                .to_string()
            })
            .collect();
        for _ in 0..tool_errors {
            lines.push(
                json!({"type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "t", "is_error": true, "content": "denied"}
                ]}})
                .to_string(),
            );
        }
        std::fs::write(dir.join(format!("{session}.jsonl")), lines.join("\n")).unwrap();
    }

    /// Stand in for what a well-behaved wake does to the run directory: leave a legal stopping
    /// state and a fresh handoff. Wired through `FakeExec::on_exec` so it happens *during* the
    /// spawn, as it would for real — the executor clears a fired timer at wake start, so a
    /// test that wrote this beforehand would have it overwritten and misread the result.
    fn behave_well(id: &str) {
        let path = crate::paths::run_dir(id).unwrap();
        std::fs::write(path.join(HANDOFF_FILE), "# handoff\n## Next wake must\nCarry on.\n").unwrap();
        transaction(id, |_p, state| {
            state.status = Status::Sleeping;
            state.next_wake_at = Some(Timestamp::in_minutes(30));
            Ok(())
        })
        .unwrap();
    }

    fn args(id: &str) -> WakeArgs {
        WakeArgs {
            id: id.to_string(),
            answer: None,
            dry_run: false,
            watch: false,
            detach: None,
            foreground: true,
            cause: None,
        }
    }

    #[test]
    fn a_well_behaved_wake_is_complete_and_records_what_it_used() {
        let _h = TempHome::new();
        test_init("w-ok", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| {
            behave_well("w-ok");
            leave_transcript("w-ok", 7, 100, 10, 0);
        });
        run_wake(&args("w-ok"), &mut exec).unwrap();

        let state = read_run("w-ok").unwrap();
        assert_eq!(state.wake.as_ref().unwrap().outcome, Some(WakeOutcome::Complete));
        assert_eq!(state.wake.as_ref().unwrap().n, 1);
        assert_eq!(state.budget.spent_wakes, 1);
        assert_eq!(state.incomplete_wakes, 0);
        // What replaced `total_cost_usd`: real tokens, read back from the transcript by the
        // session id otto chose. Dollars are gone on purpose — see `Budget`.
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-ok").unwrap().join("journal.jsonl")).unwrap();
        let spent = journal
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|l| l.get("event").and_then(Value::as_str) == Some("wake-spent"))
            .expect("a wake must journal what it used");
        assert_eq!(spent["turns"], 7);
        assert_eq!(spent["inputTokens"], 700);
        assert_eq!(spent["outputTokens"], 70);
        assert!(spent.get("costUsd").is_none(), "a cost otto cannot measure must not be reported");
        assert!(!journal.contains("usage-unavailable"), "the transcript was right there");
        assert_eq!(state.budget.spent_usd, 0.0, "dollars are never accumulated");
    }

    /// The kernel completes a wake with no apps registered at all; a registered app is told once,
    /// inside the wake's transaction.
    #[test]
    fn a_wake_completes_with_no_apps_and_an_app_hears_of_it() {
        let _h = TempHome::new();
        for (id, apps) in [("w-noapps", &[][..]), ("w-stub", &[&crate::app::tests::Stub as &dyn crate::app::App][..])] {
            test_init(id, "a goal").unwrap();
            let mut exec = FakeExec::new();
            let who = id.to_string();
            exec.on_exec(move || {
                behave_well(&who);
                leave_transcript(&who, 1, 10, 1, 0);
            });
            run_wake_with(apps, &args(id), &mut exec).unwrap();
            let state = read_run(id).unwrap();
            assert_eq!(state.wake.as_ref().unwrap().outcome, Some(WakeOutcome::Complete), "{id}");
            assert_eq!(state.facts.contains_key("stub-saw-completion"), !apps.is_empty(), "{id}");
        }
    }

    /// A failed wake's narration is the only clue to why, and there is no session left to read.
    #[test]
    fn a_failed_wake_keeps_what_it_said() {
        let _h = TempHome::new();
        test_init("w-dump", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.queue(Output {
            code: 1,
            stdout: "I could not find the repo".into(),
            stderr: "boom".into(),
            timed_out: false,
        });
        run_wake(&args("w-dump"), &mut exec).unwrap();
        let dump = std::fs::read_to_string(crate::paths::run_dir("w-dump").unwrap().join("wake-1-output.txt"))
            .expect("a failed wake must leave its output behind");
        assert!(dump.contains("I could not find the repo"));
        assert!(dump.contains("boom"));
        assert!(dump.contains("failed the contract"));
    }

    /// ...and a wake that succeeded leaves none, so the run directory does not fill with output
    /// dumps nobody will read. (Distinct from the *session* transcript, which is claude's and
    /// lives under `~/.claude/projects` — see `transcript`.)
    #[test]
    fn a_successful_wake_keeps_no_output_dump() {
        let _h = TempHome::new();
        test_init("w-quiet", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-quiet"));
        run_wake(&args("w-quiet"), &mut exec).unwrap();
        assert!(!crate::paths::run_dir("w-quiet").unwrap().join("wake-1-output.txt").exists());
    }

    /// The stranded run v1 could not detect. Here it is a retry.
    #[test]
    fn a_wake_that_leaves_the_run_running_is_incomplete_and_backs_off() {
        let _h = TempHome::new();
        test_init("w-strand", "a goal").unwrap();
        age_handoff("w-strand");
        let mut exec = FakeExec::new();
        exec.on_exec(|| leave_transcript("w-strand", 3, 50, 5, 0));
        run_wake(&args("w-strand"), &mut exec).unwrap();

        let state = read_run("w-strand").unwrap();
        assert_eq!(state.incomplete_wakes, 1);
        assert_eq!(state.wake.as_ref().unwrap().outcome, Some(WakeOutcome::Incomplete));
        assert_eq!(state.status, Status::Sleeping, "a failed wake must still be revivable");
        assert!(state.next_wake_at.is_some(), "backoff must arm a retry");
        // It still consumed a wake and real tokens, and both must be recorded.
        assert_eq!(state.budget.spent_wakes, 1);
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-strand").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("\"inputTokens\":150"), "usage is accounted even when the contract fails");
    }

    /// What claude leaves when the account's usage limit stops a wake: one assistant turn of real
    /// work, then the refusal, with the reset as epoch seconds.
    fn leave_limit_transcript(id: &str, resets_at: Timestamp) {
        let state = read_run(id).unwrap();
        let session = state.wake.as_ref().and_then(|w| w.session.clone()).expect("session recorded before the spawn");
        let dir = crate::paths::claude_projects_dir().join("-w-test");
        std::fs::create_dir_all(&dir).unwrap();
        let lines = [
            json!({"type": "assistant", "message": {"usage": {"input_tokens": 10, "output_tokens": 500}}}).to_string(),
            json!({
                "type": "assistant", "isApiErrorMessage": true, "error": "rate_limit", "apiError": "usage_limit_reached",
                "apiErrorParams": {"rate_limit_info": {"resetsAt": resets_at.dt().unix_timestamp(), "rateLimitType": "five_hour"}},
                "message": {"content": [{"type": "text", "text": "You've hit your session limit · resets 6:40pm"}]},
            })
            .to_string(),
        ];
        std::fs::write(dir.join(format!("{session}.jsonl")), lines.join("\n")).unwrap();
    }

    fn limited_exit() -> Output {
        Output { code: 1, stdout: "You've hit your session limit · resets 6:40pm".into(), stderr: String::new(), timed_out: false }
    }

    /// The live `dev-flow` run that hit the five-hour limit spent its five retries in an hour and was
    /// blocked eighty minutes before the limit lifted. A limit is waited out, not retried.
    #[test]
    fn a_wake_stopped_by_the_usage_limit_sleeps_until_it_resets_and_is_not_counted() {
        let _h = TempHome::new();
        test_init("w-limit", "a goal").unwrap();
        age_handoff("w-limit");
        let resets_at = Timestamp::in_minutes(90);
        let mut exec = FakeExec::new();
        exec.queue(limited_exit());
        exec.on_exec(move || leave_limit_transcript("w-limit", resets_at));
        run_wake(&args("w-limit"), &mut exec).unwrap();

        let state = read_run("w-limit").unwrap();
        assert_eq!(state.incomplete_wakes, 0, "the limit is not the run's failure");
        assert_eq!(state.wake.as_ref().unwrap().outcome, Some(WakeOutcome::Incomplete), "but the wake did not finish");
        assert_eq!(state.status, Status::Sleeping);
        assert_eq!(state.next_wake_at.unwrap().dt(), resets_at.dt() + time::Duration::minutes(1), "a minute past the reset");
        assert!(state.usage_limited());
        assert_eq!(crate::core::blocking(&state, false), "usage limit");
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-limit").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains(r#""event":"usage-limited","limit":"five_hour""#), "got: {journal}");
        assert!(!journal.contains("wake-incomplete"));
        assert!(journal.contains(r#""outputTokens":500"#), "the work it did before the limit is still accounted");
    }

    #[test]
    fn hitting_the_limit_over_and_over_never_blocks_the_run() {
        let _h = TempHome::new();
        test_init("w-limits", "a goal").unwrap();
        age_handoff("w-limits");
        for _ in 0..6 {
            let mut exec = FakeExec::new();
            exec.queue(limited_exit());
            exec.on_exec(|| leave_limit_transcript("w-limits", Timestamp::in_minutes(30)));
            run_wake(&args("w-limits"), &mut exec).unwrap();
        }
        let state = read_run("w-limits").unwrap();
        assert_eq!(state.status, Status::Sleeping, "six limited wakes, still waiting rather than blocked");
        assert_eq!(state.incomplete_wakes, 0);
        assert!(state.gate.is_none());
    }

    /// A reset already behind it means the limit has lifted, or is about to: look again soon.
    #[test]
    fn a_reset_already_past_is_retried_in_minutes() {
        let _h = TempHome::new();
        test_init("w-lifted", "a goal").unwrap();
        age_handoff("w-lifted");
        let mut exec = FakeExec::new();
        exec.queue(limited_exit());
        exec.on_exec(|| leave_limit_transcript("w-lifted", Timestamp::in_minutes(-2)));
        run_wake(&args("w-lifted"), &mut exec).unwrap();
        let state = read_run("w-lifted").unwrap();
        assert!((4..=5).contains(&minutes_until(state.next_wake_at.unwrap())));
        assert_eq!(state.incomplete_wakes, 0);
    }

    /// An ordinary failure is still an ordinary failure: a non-zero exit with no limit in the
    /// transcript takes the backoff and counts.
    #[test]
    fn a_failed_wake_without_a_limit_still_counts() {
        let _h = TempHome::new();
        test_init("w-plain", "a goal").unwrap();
        age_handoff("w-plain");
        let mut exec = FakeExec::new();
        exec.queue(Output { code: 1, stdout: "boom".into(), stderr: String::new(), timed_out: false });
        exec.on_exec(|| leave_transcript("w-plain", 1, 10, 5, 0));
        run_wake(&args("w-plain"), &mut exec).unwrap();
        let state = read_run("w-plain").unwrap();
        assert_eq!(state.incomplete_wakes, 1);
        assert!(!state.usage_limited());
    }

    /// `init` writes a handoff moments before a test's wake starts, which the freshness
    /// tolerance would count as this wake's. Backdate it so a wake that writes nothing is seen
    /// to have written nothing.
    fn age_handoff(id: &str) {
        let path = crate::paths::run_dir(id).unwrap().join(HANDOFF_FILE);
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
    }

    fn write_handoff_only(id: &str) {
        let path = crate::paths::run_dir(id).unwrap();
        std::fs::write(path.join(HANDOFF_FILE), "# handoff\n## Next wake must\nCarry on.\n").unwrap();
    }

    fn minutes_until(at: Timestamp) -> i64 {
        (at.dt() - crate::clock::now()).whole_minutes()
    }

    /// What two live runs' wakes did five times in a row each while the login had lapsed: one turn,
    /// no tokens, exit 1, and one line on stdout.
    fn couldnt_authenticate(id: &'static str, exec: &mut FakeExec) {
        exec.queue(Output {
            code: 1,
            stdout: "Failed to authenticate: OAuth session expired and could not be refreshed\n".into(),
            stderr: String::new(),
            timed_out: false,
        });
        exec.on_exec(move || leave_transcript(id, 1, 0, 0, 0));
    }

    #[test]
    fn a_wake_that_never_got_going_retries_without_ever_blocking() {
        let _h = TempHome::new();
        test_init("w-auth", "a goal").unwrap();
        age_handoff("w-auth");
        for n in 1..=7u32 {
            let mut exec = FakeExec::new();
            couldnt_authenticate("w-auth", &mut exec);
            run_wake(&args("w-auth"), &mut exec).unwrap();
            let state = read_run("w-auth").unwrap();
            assert_eq!(state.start_failures, n);
            assert_eq!(state.incomplete_wakes, 0, "nothing about the run failed");
            assert_eq!(state.status, Status::Sleeping, "never blocked, never a question: attempt {n}");
            assert!(state.gate.is_none());
            assert!(minutes_until(state.next_wake_at.unwrap()) <= crate::poke::backoff_minutes(n));
        }
        let state = read_run("w-auth").unwrap();
        assert_eq!(
            state.start_failure.as_deref(),
            Some("Failed to authenticate: OAuth session expired and could not be refreshed"),
            "what claude said is what tells a person what to fix"
        );
        assert!(!state.check_gates_wake(), "the retry is a real wake, not a check's opinion");
        let glance = crate::story::glance(&state, false, None, None, None);
        assert!(glance.line.contains("Log in again"), "{}", glance.line);
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-auth").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains(r#""event":"start-failed""#));
        assert!(!journal.contains("wake-incomplete"));

        // The login is fixed: the next wake gets going, and the streak is over.
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-auth"));
        run_wake(&args("w-auth"), &mut exec).unwrap();
        let state = read_run("w-auth").unwrap();
        assert_eq!((state.start_failures, state.start_failure.as_deref()), (0, None));
    }

    /// A wake that wrote its handoff got going, whatever else happened to it.
    #[test]
    fn a_wake_that_wrote_its_handoff_and_then_crashed_is_a_failure_not_a_non_start() {
        let _h = TempHome::new();
        test_init("w-wrote", "a goal").unwrap();
        age_handoff("w-wrote");
        let mut exec = FakeExec::new();
        exec.queue(Output { code: 1, stdout: "Failed to authenticate".into(), stderr: String::new(), timed_out: false });
        exec.on_exec(|| {
            write_handoff_only("w-wrote");
            leave_transcript("w-wrote", 1, 0, 0, 0);
        });
        run_wake(&args("w-wrote"), &mut exec).unwrap();
        let state = read_run("w-wrote").unwrap();
        assert_eq!((state.incomplete_wakes, state.start_failures), (1, 0));
    }

    /// A pause whose time has passed is cleared by the next wake; one still holding stays, since a
    /// wake a person starts by hand does not lift it.
    #[test]
    fn a_wake_clears_a_pause_that_has_run_out_and_keeps_one_that_has_not() {
        let _h = TempHome::new();
        test_init("w-pause", "a goal").unwrap();
        crate::core::pause_run("w-pause", Some(Timestamp::in_minutes(60)), None).unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-pause"));
        run_wake(&args("w-pause"), &mut exec).unwrap();
        assert!(read_run("w-pause").unwrap().is_paused(), "a wake by hand leaves the pause in place");

        transaction("w-pause", |_p, s| {
            s.paused.as_mut().unwrap().until = Some(Timestamp::in_minutes(-1));
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-pause"));
        run_wake(&args("w-pause"), &mut exec).unwrap();
        assert!(read_run("w-pause").unwrap().paused.is_none());
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-pause").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains(r#""event":"unpaused","by":"time""#), "got: {journal}");
    }

    /// The period: a wake that did its work and said nothing about when to come back sleeps
    /// for the run's own period, measured from when it started.
    #[test]
    fn a_clean_wake_that_arms_nothing_sleeps_for_the_period() {
        let _h = TempHome::new();
        test_init("w-period", "a goal").unwrap();
        transaction("w-period", |_p, state| {
            state.policy.period_minutes = 90;
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| write_handoff_only("w-period"));
        run_wake(&args("w-period"), &mut exec).unwrap();

        let state = read_run("w-period").unwrap();
        assert_eq!(state.wake.as_ref().unwrap().outcome, Some(WakeOutcome::Complete));
        assert_eq!(state.status, Status::Sleeping);
        let expected = state.wake.as_ref().unwrap().started_at.dt() + time::Duration::minutes(90);
        assert_eq!(state.next_wake_at.unwrap().dt(), expected, "anchored on the wake's start");
    }

    /// Report 81: a wait one wake armed, and the next wake slept on the period without re-arming,
    /// is over. It must not come back as an expired wait after its limit — while a wake that does
    /// re-arm it keeps it, start and limit unchanged.
    #[test]
    fn a_wake_that_sleeps_on_the_period_ends_a_wait_it_did_not_rearm() {
        let _h = TempHome::new();
        test_init("w-wait", "a goal").unwrap();
        let since = Timestamp::in_minutes(-30);
        let wait = crate::state::Wait { what: "full suite at ac72145".into(), since, give_up_at: Some(Timestamp::in_minutes(150)) };
        transaction("w-wait", |_p, state| {
            state.wait = Some(wait.clone());
            Ok(())
        })
        .unwrap();

        // Re-armed with the same words: kept as it was.
        let mut exec = FakeExec::new();
        exec.on_exec(|| {
            write_handoff_only("w-wait");
            crate::state::commands::arm_timer(crate::state::commands::ArmTimerArgs {
                id: "w-wait".into(),
                at: None,
                seconds: Some(600),
                status: Status::Sleeping,
                note: None,
                check_script: None,
                waiting_for: Some("full suite at ac72145".into()),
                give_up_after: None,
            })
            .unwrap();
        });
        run_wake(&args("w-wait"), &mut exec).unwrap();
        let state = read_run("w-wait").unwrap();
        assert_eq!(state.wait.as_ref().map(|w| (w.since, w.give_up_at)), Some((wait.since, wait.give_up_at)), "re-armed, kept");

        // Slept on the period without re-arming it: over.
        let mut exec = FakeExec::new();
        exec.on_exec(|| write_handoff_only("w-wait"));
        run_wake(&args("w-wait"), &mut exec).unwrap();
        let state = read_run("w-wait").unwrap();
        assert_eq!(state.status, Status::Sleeping);
        assert!(state.wait.is_none(), "a wake that didn't re-arm the wait ended it; still have {:?}", state.wait);
    }

    /// `arm-timer --in` is a one-off override: the wake's own choice stands for this sleep.
    #[test]
    fn a_wake_that_armed_its_own_timer_keeps_it() {
        let _h = TempHome::new();
        test_init("w-override", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-override"));
        run_wake(&args("w-override"), &mut exec).unwrap();

        let state = read_run("w-override").unwrap();
        let minutes = minutes_until(state.next_wake_at.unwrap());
        assert!((28..=30).contains(&minutes), "the wake asked for 30m, not the 60m period; got {minutes}m");
    }

    /// A crash is not a clean finish: it takes the short backoff, never a whole period, and it
    /// still counts as incomplete.
    #[test]
    fn a_crashed_wake_backs_off_instead_of_sleeping_for_the_period() {
        let _h = TempHome::new();
        test_init("w-crash", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| write_handoff_only("w-crash"));
        exec.queue(Output { code: 1, stdout: String::new(), stderr: "boom".into(), timed_out: false });
        run_wake(&args("w-crash"), &mut exec).unwrap();

        let state = read_run("w-crash").unwrap();
        assert_eq!(state.incomplete_wakes, 1);
        let minutes = minutes_until(state.next_wake_at.unwrap());
        assert!(minutes <= crate::poke::backoff_minutes(1), "got {minutes}m");
    }

    /// A gate takes precedence over the period; the period resumes after it is answered.
    #[test]
    fn a_wake_that_opens_a_gate_does_not_also_sleep() {
        let _h = TempHome::new();
        test_init("w-gated", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| {
            write_handoff_only("w-gated");
            crate::state::ops::open_gate("w-gated", "approve", "Ship it?", None).unwrap();
        });
        run_wake(&args("w-gated"), &mut exec).unwrap();

        let state = read_run("w-gated").unwrap();
        assert_eq!(state.status, Status::AwaitingHuman);
        assert!(state.next_wake_at.is_none(), "a gate waits on a person, not a clock");
    }

    /// The signal poke's backoff depends on. A wake starting is the only proof its spawn worked,
    /// so it clears the counter; otherwise poke defers a healthy run for five minutes after every
    /// crash, which is precisely what it must not do.
    #[test]
    fn starting_a_wake_clears_pokes_spawn_attempt_counter() {
        let _h = TempHome::new();
        test_init("w-attempts", "a goal").unwrap();
        crate::state::commands::record_spawn("w-attempts", 3, true).unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-attempts"));
        run_wake(&args("w-attempts"), &mut exec).unwrap();
        assert_eq!(read_run("w-attempts").unwrap().spawn_attempts, 0);
    }

    #[test]
    fn a_killed_wake_says_it_was_killed() {
        let _h = TempHome::new();
        test_init("w-killed", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.queue(Output {
            code: 124,
            stdout: String::new(),
            stderr: "…".into(),
            timed_out: true,
        });
        run_wake(&args("w-killed"), &mut exec).unwrap();
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-killed").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("wake-incomplete"));
        assert!(journal.contains("killed at its deadline"), "got: {journal}");
    }

    #[test]
    fn repeated_failures_stop_retrying_and_open_a_gate() {
        let _h = TempHome::new();
        test_init("w-stuck", "a goal").unwrap();
        age_handoff("w-stuck");
        transaction("w-stuck", |_p, state| {
            state.policy.max_incomplete_wakes = 2;
            Ok(())
        })
        .unwrap();
        for _ in 0..2 {
            let mut exec = FakeExec::new();
            // Clear the sleep the previous failure armed, so the next wake is a fresh attempt.
            transaction("w-stuck", |_p, state| {
                state.status = Status::Running;
                state.next_wake_at = None;
                Ok(())
            })
            .unwrap();
            run_wake(&args("w-stuck"), &mut exec).unwrap();
        }
        let state = read_run("w-stuck").unwrap();
        assert_eq!(state.status, Status::Blocked);
        assert!(state.gate.is_some(), "blocked without a gate would strand the run");
        assert_eq!(state.gate.as_ref().unwrap().slug, "keeps-stopping");
        let blocked = state.blocked.as_ref().expect("a blocked run says why");
        assert_eq!(blocked.cause, crate::state::BlockedCause::WakeFailures);
        assert!(blocked.detail.as_deref().unwrap_or("").contains("nothing would ever bring this run back"));
    }

    #[test]
    fn a_terminal_run_is_left_alone() {
        let _h = TempHome::new();
        test_init("w-done", "a goal").unwrap();
        transaction("w-done", |_p, state| {
            state.status = Status::Done;
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        run_wake(&args("w-done"), &mut exec).unwrap();
        assert!(exec.calls.borrow().is_empty(), "a finished run must not spawn anything");
    }

    #[test]
    fn a_spent_budget_blocks_with_a_gate_instead_of_launching() {
        let _h = TempHome::new();
        test_init("w-broke", "a goal").unwrap();
        transaction("w-broke", |_p, state| {
            state.budget.wakes = 2;
            state.budget.spent_wakes = 2;
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        let err = run_wake(&args("w-broke"), &mut exec).expect_err("must refuse");
        assert_eq!(err.code, 2);
        assert!(exec.calls.borrow().is_empty(), "nothing may be spawned once the budget is gone");
        let state = read_run("w-broke").unwrap();
        assert_eq!(state.status, Status::Blocked);
        assert!(state.gate.is_some());
        let blocked = state.blocked.as_ref().expect("a blocked run says why");
        assert_eq!(blocked.cause, crate::state::BlockedCause::Budget);
        assert_eq!(blocked.detail.as_deref(), Some("wake budget spent: 2 of 2"));
    }

    /// A record for this run that agrees with what `test_init` gave it, so that a test can disagree on purpose.
    fn place_record(id: &str) {
        let dir = crate::sandbox::dir().join("runs");
        std::fs::create_dir_all(&dir).unwrap();
        let state = read_run(id).unwrap();
        let record = json!({"launcher": state.launcher.kind, "workdir": crate::config::workdir_for(&state), "write": state.launcher.repos});
        std::fs::write(dir.join(format!("{id}.json")), record.to_string()).unwrap();
    }

    fn sandbox_refusals(id: &str) -> usize {
        let journal = std::fs::read_to_string(crate::paths::run_dir(id).unwrap().join("journal.jsonl")).unwrap();
        journal.matches("sandbox-refused").count()
    }

    /// A run widening its own next wake: nothing spawns, the journal says what differed, and it waits on a
    /// person where poke leaves it alone, rather than failing to start over and over.
    #[test]
    fn a_run_that_disagrees_with_its_record_is_refused_and_says_why() {
        let _h = TempHome::new();
        test_init("w-sbx", "a goal").unwrap();
        place_record("w-sbx");
        transaction("w-sbx", |_p, state| {
            state.launcher.repos.push("~/.ssh".into());
            state.spawn_attempts = 3;
            Ok(())
        })
        .unwrap();

        let mut exec = FakeExec::new();
        let err = run_wake(&WakeArgs { dry_run: true, ..args("w-sbx") }, &mut exec).expect_err("a dry run says so too");
        assert_eq!(err.code, 2);
        assert_eq!(sandbox_refusals("w-sbx"), 0, "a dry run records nothing");
        assert!(read_run("w-sbx").unwrap().gate.is_none());

        let err = run_wake(&args("w-sbx"), &mut exec).expect_err("must refuse");
        assert_eq!(err.code, 2);
        assert!(err.message.contains(".ssh"), "{}", err.message);
        assert!(exec.calls.borrow().is_empty(), "nothing may start");
        assert_eq!(sandbox_refusals("w-sbx"), 1);
        let state = read_run("w-sbx").unwrap();
        assert_eq!(state.status, Status::Blocked);
        assert_eq!(state.spawn_attempts, 0, "not a crash to retry");
        assert!(state.wake.is_none(), "no wake was started, or counted");
        assert_eq!(state.gate.as_ref().map(|g| g.slug.as_str()), Some("sandbox-record"));
        let blocked = state.blocked.as_ref().unwrap();
        assert!(blocked.sandbox && blocked.detail.as_deref().is_some_and(|d| d.contains(".ssh")));
        // What an older binary reads: a cause it knows.
        let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(crate::paths::run_dir("w-sbx").unwrap().join("run.json")).unwrap()).unwrap();
        assert_eq!(on_disk["blocked"]["cause"], "instructions");

        // Trying again changes nothing but the journal, and asks only once.
        run_wake(&args("w-sbx"), &mut exec).expect_err("must refuse");
        assert_eq!(sandbox_refusals("w-sbx"), 2);
        assert!(exec.calls.borrow().is_empty());
    }

    /// Fixed by hand, and started by hand: no question left over for that wake to ask again.
    #[test]
    fn a_refused_run_that_agrees_again_goes_back_to_how_it_ran() {
        let _h = TempHome::new();
        test_init("w-back", "a goal").unwrap();
        place_record("w-back");
        transaction("w-back", |_p, state| {
            state.launcher.repos.push("~/.ssh".into());
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        run_wake(&args("w-back"), &mut exec).expect_err("must refuse");
        transaction("w-back", |_p, state| {
            state.launcher.repos.pop();
            Ok(())
        })
        .unwrap();
        // The status is what the wake is told, so see what it was as the child starts.
        let mut exec = FakeExec::new();
        exec.on_exec(|| {
            let state = read_run("w-back").unwrap();
            assert_eq!(state.status, Status::Running);
            assert!(state.gate.is_none() && state.blocked.is_none());
        });
        let _ = run_wake(&args("w-back"), &mut exec);
        assert_eq!(exec.calls.borrow().len(), 1, "it starts");
    }

    /// With a question of someone else's open, the wake that's refused leaves it as it was.
    #[test]
    fn a_refusal_leaves_a_question_already_open_alone() {
        let _h = TempHome::new();
        test_init("w-asked", "a goal").unwrap();
        place_record("w-asked");
        crate::state::ops::open_gate("w-asked", "theirs", "Which?", None).unwrap();
        transaction("w-asked", |_p, state| {
            state.launcher.kind = "gone".into();
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        run_wake(&args("w-asked"), &mut exec).expect_err("must refuse");
        assert_eq!(read_run("w-asked").unwrap().gate.unwrap().slug, "theirs");
        assert!(exec.calls.borrow().is_empty());
    }

    /// Without a record, none of it applies: the launcher's own refusal, and no trail, as before.
    #[test]
    fn a_run_with_no_record_is_refused_only_as_it_always_was() {
        let _h = TempHome::new();
        test_init("w-none", "a goal").unwrap();
        transaction("w-none", |_p, state| {
            state.launcher.kind = "gone".into();
            Ok(())
        })
        .unwrap();
        let err = run_wake(&args("w-none"), &mut FakeExec::new()).expect_err("no such launcher");
        assert!(err.message.contains("no launcher"), "{}", err.message);
        assert_eq!(sandbox_refusals("w-none"), 0);
        assert_ne!(read_run("w-none").unwrap().status, Status::Blocked);
    }

    /// Tokens add up across wakes, as `otto usage` totals them, and a spent token budget stops the
    /// next wake before it launches, the way a spent wake budget does.
    #[test]
    fn a_token_budget_counts_what_wakes_used_and_stops_the_run_when_spent() {
        let _h = TempHome::new();
        test_init("w-tokens", "a goal").unwrap();
        transaction("w-tokens", |_p, state| {
            state.budget.tokens = 2_500;
            Ok(())
        })
        .unwrap();
        for _ in 0..2 {
            let mut exec = FakeExec::new();
            exec.on_exec(|| {
                leave_transcript("w-tokens", 1, 400, 800, 0);
                behave_well("w-tokens");
            });
            run_wake(&args("w-tokens"), &mut exec).unwrap();
        }
        let state = read_run("w-tokens").unwrap();
        assert_eq!(state.budget.spent_tokens, 2_400, "input and output, twice");
        assert!(state.budget.worst_fraction(0.0).is_some_and(|f| f > 0.9));

        transaction("w-tokens", |_p, state| {
            state.budget.spent_tokens = 2_600;
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        let err = run_wake(&args("w-tokens"), &mut exec).expect_err("must refuse");
        assert_eq!(err.code, 2);
        assert!(exec.calls.borrow().is_empty(), "nothing may be spawned once the budget is gone");
        let state = read_run("w-tokens").unwrap();
        assert_eq!(state.status, Status::Blocked);
        assert_eq!(state.blocked.as_ref().and_then(|b| b.detail.as_deref()), Some("token budget spent: 2600 of 2500"));
    }

    /// What the run was waiting on is the first thing the next wake would check, and sleep on
    /// again; once its limit has passed, that wake is told before anything else.
    #[test]
    fn a_wait_that_has_run_out_is_the_first_thing_the_next_wake_hears() {
        let _h = TempHome::new();
        test_init("w-wait", "a goal").unwrap();
        transaction("w-wait", |_p, state| {
            state.wait = Some(crate::state::Wait {
                what: "CI on 3f2a1c0".into(),
                since: Timestamp::in_minutes(-180),
                give_up_at: Some(Timestamp::in_minutes(-60)),
            });
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-wait"));
        run_wake(&args("w-wait"), &mut exec).unwrap();
        let call = exec.last_call().join(" ");
        assert!(call.contains("Before anything else: the wait for \"CI on 3f2a1c0\" has run out"), "{call}");
    }

    fn budget_warnings(id: &str) -> usize {
        let journal = std::fs::read_to_string(crate::paths::run_dir(id).unwrap().join("journal.jsonl")).unwrap();
        journal.matches("\"event\":\"budget-warning\"").count()
    }

    #[test]
    fn the_budget_warning_survives_a_wake_that_rewrites_its_facts() {
        let _h = TempHome::new();
        test_init("w-warn", "a goal").unwrap();
        transaction("w-warn", |_p, state| {
            state.budget.wakes = 10;
            state.budget.spent_wakes = 7;
            Ok(())
        })
        .unwrap();

        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-warn"));
        run_wake(&args("w-warn"), &mut exec).unwrap();
        assert_eq!(budget_warnings("w-warn"), 1, "8 of 10 is past 80%");
        assert!(read_run("w-warn").unwrap().budget_warned_at.is_some());

        // A wake that replaces its facts wholesale must not earn the run a second warning.
        let mut exec = FakeExec::new();
        exec.on_exec(|| {
            behave_well("w-warn");
            transaction("w-warn", |_p, state| {
                state.facts = serde_json::Map::new();
                Ok(())
            })
            .unwrap();
        });
        run_wake(&args("w-warn"), &mut exec).unwrap();
        assert_eq!(budget_warnings("w-warn"), 1);
    }

    #[test]
    fn a_run_warned_under_the_old_facts_key_is_not_warned_again() {
        let _h = TempHome::new();
        test_init("w-legacy", "a goal").unwrap();
        transaction("w-legacy", |_p, state| {
            state.budget.wakes = 10;
            state.budget.spent_wakes = 8;
            state.facts.insert("budgetWarnedAt".to_string(), Value::String("2026-09-01T00:00:00Z".to_string()));
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-legacy"));
        run_wake(&args("w-legacy"), &mut exec).unwrap();
        assert_eq!(budget_warnings("w-legacy"), 0);
        let state = read_run("w-legacy").unwrap();
        assert_eq!(state.budget_warned_at.unwrap().to_string(), "2026-09-01T00:00:00Z");
        assert!(state.facts.get("budgetWarnedAt").is_none(), "the old key is moved, not copied");
    }

    #[test]
    fn a_second_wake_refuses_while_one_is_running() {
        let _h = TempHome::new();
        test_init("w-solo", "a goal").unwrap();
        let _held = WakeLock::acquire("w-solo").unwrap();
        let mut exec = FakeExec::new();
        let err = run_wake(&args("w-solo"), &mut exec).expect_err("must refuse");
        assert_eq!(err.code, 2);
        assert!(exec.calls.borrow().is_empty());
    }

    /// While the model runs, the record beside the lock names this wake as `run.json` does.
    #[test]
    fn a_running_wake_s_holder_record_matches_its_wake() {
        let _h = TempHome::new();
        test_init("w-holder", "a goal").unwrap();
        let mut exec = FakeExec::new();
        let seen = std::rc::Rc::new(std::cell::RefCell::new(None));
        let saw = seen.clone();
        exec.on_exec(move || {
            let wake = read_run("w-holder").unwrap().wake.unwrap();
            *saw.borrow_mut() = Some((crate::liveness::read_holder("w-holder"), wake.pid, wake.n));
            behave_well("w-holder");
        });
        run_wake(&args("w-holder"), &mut exec).unwrap();
        let (holder, pid, n) = seen.borrow_mut().take().expect("the model ran");
        let holder = holder.expect("a record beside the lock");
        assert_eq!(Some(holder.pid), pid);
        assert_eq!(holder.wake, Some(n));
    }

    #[test]
    fn a_dry_run_leaves_no_holder_record() {
        let _h = TempHome::new();
        test_init("w-dry", "a goal").unwrap();
        let mut dry = args("w-dry");
        dry.dry_run = true;
        run_wake(&dry, &mut FakeExec::new()).unwrap();
        assert_eq!(crate::liveness::read_holder("w-dry"), None);
    }

    #[test]
    fn the_wake_lock_is_taken_before_the_state_is_read() {
        let _h = TempHome::new();
        test_init("w-first", "a goal").unwrap();
        let _held = WakeLock::acquire("w-first").unwrap();
        // With run.json unreadable, reading the state first would fail as not-found (3); taking the
        // lock first refuses as a conflict (2) without ever looking.
        std::fs::remove_file(crate::paths::run_dir("w-first").unwrap().join("run.json")).unwrap();
        let mut exec = FakeExec::new();
        let err = run_wake(&args("w-first"), &mut exec).expect_err("must refuse");
        assert_eq!(err.code, 2, "{err}");
        assert!(exec.calls.borrow().is_empty());
    }

    #[test]
    fn the_timer_that_fired_is_cleared_so_the_run_is_not_double_woken() {
        let _h = TempHome::new();
        test_init("w-timer", "a goal").unwrap();
        let stale = Timestamp::parse("2020-01-01T00:00:00Z").unwrap();
        transaction("w-timer", |_p, state| {
            state.status = Status::Sleeping;
            state.next_wake_at = Some(stale);
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-timer"));
        run_wake(&args("w-timer"), &mut exec).unwrap();
        // behave_well armed a fresh future wake; the stale one must not have survived.
        let state = read_run("w-timer").unwrap();
        assert_ne!(state.next_wake_at, Some(stale));
    }

    /// What is left of the old `permission-denied` line. The result document used to name the tool
    /// a blocked wake wanted; nothing in a transcript says "denied" in a stable form, so otto
    /// counts failed tool calls instead and does not guess at the reason. A wake failing every
    /// tool call still has to be visible from the journal alone.
    #[test]
    fn failed_tool_calls_are_counted_so_a_blocked_posture_is_still_visible() {
        let _h = TempHome::new();
        test_init("w-denied", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| {
            behave_well("w-denied");
            leave_transcript("w-denied", 2, 10, 1, 3);
        });
        run_wake(&args("w-denied"), &mut exec).unwrap();
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-denied").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("\"toolErrors\":3"), "three failed tool calls must show up");
    }

    /// A wake whose transcript cannot be read at all. Expected under a sandbox that
    /// cannot see `~/.claude` — so blind accounting must be an ordinary outcome that still counts
    /// the wake, still validates the contract, and says out loud that the tokens are unknown.
    /// Accounting is never allowed to be what fails a wake.
    #[test]
    fn a_wake_with_no_readable_transcript_still_accounts_and_validates() {
        let _h = TempHome::new();
        test_init("w-blind", "a goal").unwrap();
        let mut exec = FakeExec::new();
        // It got going — it rewrote the handoff — so this is a failed wake, not one that never started.
        exec.on_exec(|| write_handoff_only("w-blind"));
        exec.queue(Output {
            code: 1,
            stdout: "some narration".into(),
            stderr: "boom".into(),
            timed_out: false,
        });
        run_wake(&args("w-blind"), &mut exec).unwrap();
        let state = read_run("w-blind").unwrap();
        assert_eq!(state.budget.spent_wakes, 1, "a wake that ran counts even if it said nothing useful");
        assert_eq!(state.incomplete_wakes, 1);
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-blind").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("usage-unavailable"), "blind accounting must not be silent");
        assert!(journal.contains("wake-reported-error"), "a non-zero exit is the only thing the child said");
    }

    /// The session id has to be on the command line *and* in the run directory, or the transcript
    /// written by one cannot be found by the other.
    #[test]
    fn the_session_id_is_both_passed_to_claude_and_recorded() {
        let _h = TempHome::new();
        test_init("w-session", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-session"));
        run_wake(&args("w-session"), &mut exec).unwrap();

        let recorded = read_run("w-session").unwrap().wake.as_ref().unwrap().session.clone().unwrap();
        let argv = exec.last_call();
        let idx = argv.iter().position(|a| a == "--session-id").expect("claude must be told the id");
        assert_eq!(argv[idx + 1], recorded, "the id claude used is the id otto reads back");
        assert!(!argv.iter().any(|a| a == "-p"), "print mode bills the wrong budget");
    }

    #[test]
    fn dry_run_spawns_nothing_and_writes_nothing() {
        let _h = TempHome::new();
        test_init("w-dry", "a goal").unwrap();
        let before = std::fs::read_to_string(crate::paths::run_dir("w-dry").unwrap().join("run.json")).unwrap();
        let mut exec = FakeExec::new();
        run_wake(
            &WakeArgs {
                id: "w-dry".into(),
                answer: None,
                dry_run: true,
                watch: false,
                detach: None,
                foreground: true,
                cause: None,
            },
            &mut exec,
        )
        .unwrap();
        assert!(exec.calls.borrow().is_empty());
        let after = std::fs::read_to_string(crate::paths::run_dir("w-dry").unwrap().join("run.json")).unwrap();
        assert_eq!(before, after, "a dry run must not touch state");
    }

    #[test]
    fn an_answer_reaches_the_wake_verbatim() {
        let _h = TempHome::new();
        test_init("w-answer", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-answer"));
        run_wake(
            &WakeArgs {
                id: "w-answer".into(),
                answer: Some("Approve, but rename the flag first.".into()),
                dry_run: false,
                watch: false,
                detach: None,
                foreground: true,
                cause: None,
            },
            &mut exec,
        )
        .unwrap();
        let call = exec.last_call().join(" ");
        assert!(call.contains("Approve, but rename the flag first."));
    }

    /// The person answering, as `otto answer` does: the gate's own pending view, then the record.
    fn answer_gate(id: &str, answer: &str) {
        let pending = crate::core::pending_gate(Some(id)).unwrap();
        crate::core::record_answer(&pending, answer).unwrap();
    }

    #[test]
    fn an_answer_that_lands_mid_wake_brings_a_wake_given_it_straight_away() {
        let _h = TempHome::new();
        test_init("w-mid", "a goal").unwrap();
        let (mut exec, wakes) = script("w-mid", |n| {
            if n == 1 {
                // The wake asks, and the person answers before it has exited.
                crate::state::ops::open_gate("w-mid", "ship", "Ship it?", None).unwrap();
                answer_gate("w-mid", "Ship it, but tag it first.");
            } else {
                behave_well("w-mid");
            }
        });
        run_wake(&args("w-mid"), &mut exec).unwrap();

        assert_eq!(wakes.get(), 2, "the follow-on runs now, not a period later");
        let calls = exec.calls.borrow();
        assert!(!calls[0].join(" ").contains("Ship it, but tag it first."));
        let second = calls[1].join(" ");
        assert!(second.contains("Ship it, but tag it first."), "the follow-on is given the answer verbatim");
        assert!(second.contains("already recorded"), "and told there is no gate left to close");
        assert!(read_run("w-mid").unwrap().unheard_answer.is_none(), "heard by the wake that carried it");
        // Due now, so poke would have started it had this process ended first.
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-mid").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("gate 001 answered mid-wake"));
    }

    #[test]
    fn something_asked_of_a_run_mid_wake_makes_it_due_when_that_wake_completes() {
        let _h = TempHome::new();
        test_init("w-asked", "a goal").unwrap();
        let (mut exec, wakes) = script("w-asked", |_| {
            // Starting another here would be a real wake, so the lock must already say no.
            assert!(LockLiveness.probe("w-asked").is_busy());
            let (woke, not_woken) = crate::core::wake_to_act("w-asked", crate::state::Look::IfItsCheckAgrees, crate::event::WakeCause::ChangeApproved);
            assert!(woke.is_none());
            assert!(not_woken.unwrap().contains("when that one finishes"), "and the person is told so");
        });
        run_wake(&args("w-asked"), &mut exec).unwrap();

        assert_eq!(wakes.get(), 1, "poke starts it, so its check can say there is nothing to do");
        let state = read_run("w-asked").unwrap();
        assert_eq!(state.status, Status::Sleeping);
        assert!(state.next_wake_at.unwrap().is_past(), "due now, not a period on");
        assert!(!state.wake_armed_timer(), "the check still stands in front of it");
        assert!(state.wake_again.is_none(), "asked once, and that is it answered");
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-asked").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("asked for mid-wake"));
    }

    #[test]
    fn a_note_left_for_a_run_mid_wake_comes_past_its_check() {
        let _h = TempHome::new();
        test_init("w-told", "a goal").unwrap();
        let (mut exec, _) = script("w-told", |_| {
            assert!(LockLiveness.probe("w-told").is_busy());
            crate::core::wake_to_act("w-told", crate::state::Look::Regardless, crate::event::WakeCause::Note);
        });
        run_wake(&args("w-told"), &mut exec).unwrap();

        let state = read_run("w-told").unwrap();
        assert!(state.next_wake_at.unwrap().is_past());
        assert!(state.wake_armed_timer(), "a check can't know about a note, so it doesn't get a say");
    }

    #[test]
    fn asking_after_the_wake_completed_but_before_it_let_go_still_counts() {
        let _h = TempHome::new();
        test_init("w-late", "a goal").unwrap();
        transaction("w-late", |_p, state| {
            state.status = Status::Sleeping;
            state.next_wake_at = Some(Timestamp::in_minutes(60));
            Ok(())
        })
        .unwrap();
        crate::state::ask_again("w-late", crate::state::Look::IfItsCheckAgrees).unwrap();

        let state = read_run("w-late").unwrap();
        assert!(state.next_wake_at.unwrap().is_past());
        assert!(state.wake_again.is_none(), "nothing is left for a completion that already happened");
    }

    #[test]
    fn a_wake_nobody_asked_anything_of_sleeps_its_period() {
        let _h = TempHome::new();
        test_init("w-unasked", "a goal").unwrap();
        let (mut exec, _) = script("w-unasked", |_| {});
        run_wake(&args("w-unasked"), &mut exec).unwrap();
        assert!(!read_run("w-unasked").unwrap().next_wake_at.unwrap().is_past());
    }

    /// A status a wake left behind after saying something new is flagged, not refused; a tick
    /// that said nothing, or a wake that republished it, leaves it current.
    #[test]
    fn a_wake_that_says_something_new_and_leaves_the_status_is_flagged() {
        let _h = TempHome::new();
        test_init("w-status", "a goal").unwrap();
        let publish = |key: &'static str, text: &'static str| {
            let p = crate::apps::outputs::Publish { key, title: "t", text: Some((text, "md")), ..Default::default() };
            crate::apps::outputs::publish("w-status", &p).unwrap();
        };
        let (mut exec, _) = script("w-status", move |n| match n {
            1 => publish(crate::apps::outputs::STATUS_KEY, "Where it stands."),
            3 => publish("2026-11-30-report", "No regression."),
            4 => {
                publish("2026-12-01-report", "Still none.");
                publish(crate::apps::outputs::STATUS_KEY, "Where it stands now.");
            }
            _ => {}
        });
        let stale = || {
            let dir = crate::paths::run_dir("w-status").unwrap();
            crate::apps::outputs::view(&dir, &read_run("w-status").unwrap()).status_stale
        };
        let flags = || {
            std::fs::read_to_string(crate::paths::run_dir("w-status").unwrap().join("journal.jsonl"))
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .filter(|l| l["event"] == "status-not-updated")
                .collect::<Vec<_>>()
        };

        run_wake(&args("w-status"), &mut exec).unwrap();
        run_wake(&args("w-status"), &mut exec).unwrap();
        assert!(flags().is_empty() && !stale(), "a tick that said nothing leaves it current");

        run_wake(&args("w-status"), &mut exec).unwrap();
        assert_eq!(read_run("w-status").unwrap().wake.unwrap().outcome, Some(WakeOutcome::Complete), "flagged, not refused");
        let flagged = flags();
        assert_eq!(flagged.len(), 1);
        assert_eq!((flagged[0]["wake"].as_u64(), flagged[0]["since"].as_u64()), (Some(3), Some(1)));
        assert_eq!(flagged[0]["said"], serde_json::json!(["an output"]));
        assert!(stale());

        run_wake(&args("w-status"), &mut exec).unwrap();
        assert_eq!(flags().len(), 1, "republished with the report, so nothing new to flag");
        assert!(!stale());
    }

    #[test]
    fn being_asked_mid_wake_does_not_override_a_gate_it_opened() {
        let _h = TempHome::new();
        test_init("w-gated", "a goal").unwrap();
        let (mut exec, _) = script("w-gated", |_| {
            crate::state::ops::open_gate("w-gated", "ship", "Ship it?", None).unwrap();
            crate::state::ask_again("w-gated", crate::state::Look::Regardless).unwrap();
        });
        run_wake(&args("w-gated"), &mut exec).unwrap();

        let state = read_run("w-gated").unwrap();
        assert!(state.gate.is_some());
        assert!(state.next_wake_at.is_none(), "the person's answer brings it back");
        assert!(state.wake_again.is_none());
    }

    #[test]
    fn an_answer_recorded_with_no_wake_is_given_to_the_next_wake_and_only_that_one() {
        let _h = TempHome::new();
        test_init("w-later", "a goal").unwrap();
        crate::state::ops::open_gate("w-later", "ship", "Ship it?", None).unwrap();
        // `otto answer --no-wake`: recorded, and nothing started.
        answer_gate("w-later", "Hold off until Monday.");

        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-later"));
        run_wake(&args("w-later"), &mut exec).unwrap();
        assert!(exec.last_call().join(" ").contains("Hold off until Monday."));
        assert!(read_run("w-later").unwrap().unheard_answer.is_none());

        run_wake(&args("w-later"), &mut exec).unwrap();
        assert!(!exec.last_call().join(" ").contains("Hold off until Monday."), "heard once is enough");
    }

    #[test]
    fn an_answer_a_wake_crashed_on_is_given_again_to_the_retry() {
        let _h = TempHome::new();
        test_init("w-retry", "a goal").unwrap();
        crate::state::ops::open_gate("w-retry", "ship", "Ship it?", None).unwrap();
        answer_gate("w-retry", "Ship it.");

        let mut exec = FakeExec::new();
        // Exits non-zero having written nothing: incomplete.
        exec.queue(Output { code: 1, ..Default::default() });
        run_wake(&args("w-retry"), &mut exec).unwrap();
        assert!(exec.last_call().join(" ").contains("Ship it."));
        let unheard = read_run("w-retry").unwrap().unheard_answer.expect("a crash is not hearing it");
        assert_eq!(unheard.given_to_wake, Some(1));

        exec.on_exec(|| behave_well("w-retry"));
        run_wake(&args("w-retry"), &mut exec).unwrap();
        assert!(exec.last_call().join(" ").contains("Ship it."), "the retry is given it again");
        assert!(read_run("w-retry").unwrap().unheard_answer.is_none());
    }

    /// `otto state open-gate`, as a wake runs it.
    fn ask(id: &str, slug: &str) -> Result<(), OttoError> {
        crate::state::commands::open_gate(crate::state::commands::OpenGateArgs {
            id: id.to_string(),
            slug: slug.to_string(),
            question: Some(format!("{slug}?")),
            question_file: None,
            stdin: false,
            expires_at: None,
            expires_in: None,
            about: None,
        })
    }

    #[test]
    fn a_wake_asking_again_over_an_answer_it_never_heard_is_refused_and_told_to_stop() {
        let _h = TempHome::new();
        test_init("w-again", "a goal").unwrap();
        let (mut exec, wakes) = script("w-again", |n| {
            if n == 1 {
                ask("w-again", "ship").unwrap();
                answer_gate("w-again", "Ship it.");
                // Not noticing, the wake asks something else before it stops.
                let err = ask("w-again", "docs").expect_err("asking over an unheard answer is refused");
                assert_eq!(err.code, 2);
                assert!(err.message.contains("answered gate 001 (ship)"), "{}", err.message);
                assert!(err.message.contains("don't act on it or ask again"));
            } else {
                behave_well("w-again");
            }
        });
        run_wake(&args("w-again"), &mut exec).unwrap();
        assert_eq!(wakes.get(), 2);
        assert!(exec.last_call().join(" ").contains("Ship it."), "the next wake is the one given it");
    }

    #[test]
    fn a_wake_given_the_answer_may_ask_again_and_a_newer_answer_outlives_it() {
        let _h = TempHome::new();
        test_init("w-next-q", "a goal").unwrap();
        ask("w-next-q", "ship").unwrap();
        answer_gate("w-next-q", "Ship it.");
        let (mut exec, wakes) = script("w-next-q", |n| {
            if n == 1 {
                // Given the answer, it acts on it and has a new question — which is allowed.
                ask("w-next-q", "announce").expect("the wake given the answer asks as normal");
                // And that one is answered before it exits.
                answer_gate("w-next-q", "Announce it on Monday.");
            } else {
                behave_well("w-next-q");
            }
        });
        run_wake(&args("w-next-q"), &mut exec).unwrap();

        assert_eq!(wakes.get(), 2, "wake 1 completing did not count as hearing the newer answer");
        let calls = exec.calls.borrow();
        assert!(calls[0].join(" ").contains("Ship it."));
        let second = calls[1].join(" ");
        assert!(second.contains("Announce it on Monday."));
        assert!(!second.contains("Ship it."), "the first answer was heard by wake 1");
    }

    #[test]
    fn an_answer_the_answerer_handed_over_is_not_given_again() {
        let _h = TempHome::new();
        test_init("w-handed", "a goal").unwrap();
        crate::state::ops::open_gate("w-handed", "ship", "Ship it?", None).unwrap();
        answer_gate("w-handed", "Ship it.");

        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-handed"));
        // What `otto answer` starts, with the answer in hand — read from a file, trailing newline.
        run_wake(&WakeArgs { answer: Some("Ship it.\n".into()), ..args("w-handed") }, &mut exec).unwrap();
        assert_eq!(exec.calls.borrow().len(), 1, "no follow-on: this wake was given it");
        assert!(read_run("w-handed").unwrap().unheard_answer.is_none());

        run_wake(&args("w-handed"), &mut exec).unwrap();
        assert!(!exec.last_call().join(" ").contains("Ship it."));
    }

    /// A scripted run of wakes: the `n`th spawn writes a handoff and then does `step(n)`. Comes with
    /// a count of the wakes that ran.
    fn script(id: &'static str, step: impl Fn(u32) + 'static) -> (FakeExec, std::rc::Rc<std::cell::Cell<u32>>) {
        let count = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let seen = count.clone();
        let mut exec = FakeExec::new();
        exec.on_exec(move || {
            seen.set(seen.get() + 1);
            let path = crate::paths::run_dir(id).unwrap();
            std::fs::write(path.join(HANDOFF_FILE), "# handoff\n## Next wake must\nCarry on.\n").unwrap();
            step(seen.get());
        });
        (exec, count)
    }

    /// The causes on this run's `wake-started` lines, in order. `None` for a line with none.
    fn causes(id: &str) -> Vec<Option<String>> {
        std::fs::read_to_string(crate::paths::run_dir(id).unwrap().join("journal.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line["event"] == "wake-started")
            .map(|line| line["cause"].as_str().map(str::to_string))
            .collect()
    }

    /// The child's half of poke's argv: the flag as the command line parses it, through to the line.
    #[test]
    fn the_cause_on_the_command_line_is_the_one_on_the_journal_line() {
        use clap::Parser;
        #[derive(Parser)]
        struct Line {
            #[command(flatten)]
            wake: WakeArgs,
        }
        let _h = TempHome::new();
        test_init("w-cause", "a goal").unwrap();
        let (mut exec, _) = script("w-cause", |_| {});
        let parsed = Line::parse_from(["wake", "w-cause", "--foreground", "--cause", "check-changed"]);
        run_wake(&parsed.wake, &mut exec).unwrap();
        assert_eq!(causes("w-cause"), [Some("check-changed".to_string())]);
    }

    /// What each wake was given goes on its `wake-started` line, for `all` too; a dry run writes nothing.
    #[test]
    fn wake_started_records_the_harness_policy_and_its_modules() {
        let _h = TempHome::new();
        test_init("w-harn", "a goal").unwrap();
        let (mut exec, _) = script("w-harn", |_| {});
        let journal_len = || journal_of("w-harn").len();
        let before = journal_len();
        run_wake(&WakeArgs { dry_run: true, ..args("w-harn") }, &mut exec).unwrap();
        assert_eq!(journal_len(), before, "a dry run writes nothing");
        run_wake(&args("w-harn"), &mut exec).unwrap();
        crate::core::set_policy("w-harn", &["harness=auto".into()]).unwrap();
        crate::state::transaction("w-harn", |_, state| {
            state.status = Status::Sleeping;
            Ok(())
        })
        .unwrap();
        run_wake(&args("w-harn"), &mut exec).unwrap();
        let started: Vec<Value> = journal_of("w-harn")
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|l| l["event"] == "wake-started")
            .collect();
        assert_eq!(started.len(), 2);
        assert_eq!(started[0]["harness"], "all");
        assert_eq!(started[0]["modules"].as_array().unwrap().len(), crate::wake::select::all_modules().len());
        assert_eq!(started[1]["harness"], "auto");
        assert_eq!(started[1]["modules"], serde_json::json!([]), "a second wake that used nothing gets the core");
    }

    /// Nothing is guessed when nobody said.
    #[test]
    fn a_wake_nobody_gave_a_cause_records_none() {
        let _h = TempHome::new();
        test_init("w-none", "a goal").unwrap();
        let (mut exec, _) = script("w-none", |_| {});
        run_wake(&args("w-none"), &mut exec).unwrap();
        assert_eq!(causes("w-none"), [None]);
    }

    /// The first wake keeps what started it; each one after says why it followed.
    #[test]
    fn a_follow_on_says_it_is_one_rather_than_repeating_the_first_wake_s_cause() {
        let _h = TempHome::new();
        test_init("w-chain", "a goal").unwrap();
        let (mut exec, _) = script("w-chain", |n| match n {
            1 => claim_done("w-chain"),
            2 => {
                crate::state::commands::verify(crate::state::commands::VerifyArgs {
                    id: "w-chain".into(),
                    confirm: false,
                    reopen: true,
                    reason: "the report is missing".into(),
                })
                .unwrap();
            }
            _ => {}
        });
        run_wake(&WakeArgs { cause: Some(crate::event::WakeCause::Period), ..args("w-chain") }, &mut exec).unwrap();
        let said: Vec<_> = causes("w-chain").into_iter().map(Option::unwrap).collect();
        assert_eq!(said, ["period", "follow-on-claim", "follow-on-reopen"]);
    }

    #[test]
    fn an_answer_too_late_for_its_wake_brings_a_follow_on_called_that() {
        let _h = TempHome::new();
        test_init("w-late-answer", "a goal").unwrap();
        let (mut exec, _) = script("w-late-answer", |n| {
            if n == 1 {
                crate::state::ops::open_gate("w-late-answer", "ship", "Ship it?", None).unwrap();
                answer_gate("w-late-answer", "Ship it.");
            } else {
                behave_well("w-late-answer");
            }
        });
        run_wake(&WakeArgs { cause: Some(crate::event::WakeCause::Person), ..args("w-late-answer") }, &mut exec).unwrap();
        let said: Vec<_> = causes("w-late-answer").into_iter().map(Option::unwrap).collect();
        assert_eq!(said, ["person", "follow-on-answer"]);
    }

    fn claim_done(id: &str) {
        crate::state::commands::set_status(crate::state::commands::SetStatusArgs {
            id: id.into(),
            status: Status::Done,
            reason: Some("all of it".into()),
            because: None,
        })
        .unwrap();
    }

    fn verdict(id: &str, confirm: bool, reason: &str) {
        crate::state::commands::verify(crate::state::commands::VerifyArgs {
            id: id.into(),
            confirm,
            reopen: !confirm,
            reason: reason.into(),
        })
        .unwrap();
    }

    /// A claim is checked by the next wake straight away, in the same place — not up to five
    /// minutes later when poke notices — and that wake is told it is the checker.
    #[test]
    fn a_done_claim_is_checked_by_the_next_wake_straight_away() {
        let _h = TempHome::new();
        test_init("w-claim", "a goal").unwrap();
        let (mut exec, count) = script("w-claim", |n| match n {
            1 => claim_done("w-claim"),
            _ => verdict("w-claim", true, "checked the file is there"),
        });
        run_wake(&args("w-claim"), &mut exec).unwrap();

        assert_eq!(count.get(), 2, "the claim, then its check");
        let state = read_run("w-claim").unwrap();
        assert_eq!(state.status, Status::Done);
        assert_eq!(state.wake.unwrap().n, 2);
        let calls = exec.calls.borrow();
        assert!(!calls[0].join(" ").contains("to check a claim"));
        assert!(calls[1].join(" ").contains("to check a claim"), "the checker is told what it is");
    }

    /// Reopened, the fix comes next — told what was missing — and its claim is checked again.
    #[test]
    fn a_reopened_claim_goes_back_to_work_and_is_checked_again() {
        let _h = TempHome::new();
        test_init("w-again", "a goal").unwrap();
        let (mut exec, count) = script("w-again", |n| match n {
            1 | 3 => claim_done("w-again"),
            2 => verdict("w-again", false, "the worktree is still there"),
            _ => verdict("w-again", true, "it's gone now"),
        });
        run_wake(&args("w-again"), &mut exec).unwrap();

        assert_eq!(count.get(), 4);
        assert_eq!(read_run("w-again").unwrap().status, Status::Done);
        let calls = exec.calls.borrow();
        assert!(calls[2].join(" ").contains("the worktree is still there"), "the fix is told what was missing");
    }

    /// A note a person leaves while a wake works was never in its prompt. Its done is refused once,
    /// with the note, so the wake doing the work reads it — not the checker, which does no work
    /// and would deliver it unread.
    #[test]
    fn a_note_left_mid_wake_reaches_it_before_its_done() {
        let _h = TempHome::new();
        test_init("w-late", "a goal").unwrap();
        let refused = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let said = refused.clone();
        let (mut exec, count) = script("w-late", move |n| match n {
            1 => {
                crate::notes::add("w-late", "Use the staging db, not prod.", false).unwrap();
                let done = crate::state::commands::SetStatusArgs {
                    id: "w-late".into(),
                    status: Status::Done,
                    reason: Some("all of it".into()),
                    because: None,
                };
                *said.borrow_mut() = crate::state::commands::set_status(done).unwrap_err().message;
                claim_done("w-late");
            }
            _ => verdict("w-late", true, "checked"),
        });
        run_wake(&args("w-late"), &mut exec).unwrap();

        assert!(refused.borrow().contains("Use the staging db, not prod."), "{}", refused.borrow());
        assert_eq!(count.get(), 2);
        assert_eq!(read_run("w-late").unwrap().status, Status::Done);
        assert!(!exec.calls.borrow()[1].join(" ").contains("staging db"), "delivered by the wake that read it");
        let journal = std::fs::read_to_string(crate::paths::run_dir("w-late").unwrap().join("journal.jsonl")).unwrap();
        assert!(journal.contains("\"event\":\"notes-delivered\",\"notes\":[\"001\"],\"wake\":1"), "{journal}");
    }

    /// A checker that ends without a verdict has not done its one job: incomplete, and nothing more
    /// is started on top of it.
    #[test]
    fn a_checker_that_never_decides_is_an_incomplete_wake() {
        let _h = TempHome::new();
        test_init("w-undecided", "a goal").unwrap();
        let (mut exec, count) = script("w-undecided", |n| {
            if n == 1 {
                claim_done("w-undecided");
            }
        });
        run_wake(&args("w-undecided"), &mut exec).unwrap();

        assert_eq!(count.get(), 2);
        let state = read_run("w-undecided").unwrap();
        assert_eq!(state.incomplete_wakes, 1);
        assert!(state.done_claim.is_some(), "the claim still waits, for the retry");
        assert_eq!(state.wake.unwrap().outcome, Some(WakeOutcome::Incomplete));
    }

    /// With checking off there is nothing to follow on: one wake, and the run is done.
    #[test]
    fn with_checking_off_a_done_wake_is_the_last() {
        let _h = TempHome::new();
        test_init("w-trust", "a goal").unwrap();
        transaction("w-trust", |_p, state| {
            state.policy.verify_done = false;
            Ok(())
        })
        .unwrap();
        let (mut exec, count) = script("w-trust", |_| claim_done("w-trust"));
        run_wake(&args("w-trust"), &mut exec).unwrap();
        assert_eq!(count.get(), 1);
        assert_eq!(read_run("w-trust").unwrap().status, Status::Done);
    }

    #[test]
    fn a_one_off_note_is_given_until_a_wake_that_carried_it_completes() {
        let _h = TempHome::new();
        test_init("w-note", "a goal").unwrap();
        crate::notes::add("w-note", "Skip the e2e suite, it's broken on main.", false).unwrap();
        crate::notes::add("w-note", "Never touch legacy/.", true).unwrap();

        // A wake that crashes carried the notes but did not complete, so nothing is delivered.
        let mut exec = FakeExec::new();
        exec.queue(Output { code: 1, stdout: String::new(), stderr: "boom".into(), timed_out: false });
        run_wake(&args("w-note"), &mut exec).unwrap();
        let call = exec.last_call().join(" ");
        assert!(call.contains("Skip the e2e suite, it's broken on main."), "the note reaches the prompt verbatim");
        assert!(call.contains("Never touch legacy/."));
        let state = read_run("w-note").unwrap();
        assert_eq!(state.notes.len(), 2, "a failed wake must not swallow a note");
        assert_eq!(state.notes[0].given_to_wake, Some(1));

        // The next wake is given it again, completes, and so delivers it. The standing one stays.
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-note"));
        run_wake(&args("w-note"), &mut exec).unwrap();
        assert!(exec.last_call().join(" ").contains("Skip the e2e suite"));
        let left: Vec<String> = read_run("w-note").unwrap().notes.iter().map(|n| n.id.clone()).collect();
        assert_eq!(left, vec!["002"]);

        // And the wake after that carries only the standing note.
        transaction("w-note", |_p, s| {
            s.next_wake_at = None;
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-note"));
        run_wake(&args("w-note"), &mut exec).unwrap();
        let call = exec.last_call().join(" ");
        assert!(!call.contains("Skip the e2e suite") && call.contains("Never touch legacy/."));
    }

    /// Wakes that meet the contract and change nothing otto can see are counted by otto — a plain
    /// tick doesn't save one — and at the limit the run stops and asks, rather than leaving it to a
    /// wake to notice. The first wake has nothing to compare with.
    #[test]
    fn wakes_that_change_nothing_stop_the_run_and_ask() {
        let _h = TempHome::new();
        test_init("w-stall", "a goal").unwrap();
        transaction("w-stall", |_p, s| {
            s.policy.max_ticks_without_progress = 3;
            Ok(())
        })
        .unwrap();
        for _ in 0..4 {
            let mut exec = FakeExec::new();
            exec.on_exec(|| {
                let look = crate::state::commands::TickArgs { id: "w-stall".into(), progress: false, note: Some("queue empty".into()) };
                crate::state::commands::tick(look).unwrap();
                behave_well("w-stall");
            });
            run_wake(&args("w-stall"), &mut exec).unwrap();
        }
        let state = read_run("w-stall").unwrap();
        assert_eq!(state.status, Status::Blocked);
        assert!(matches!(state.blocked.as_ref().map(|b| b.cause), Some(crate::state::BlockedCause::Stall)));
        let gate = state.gate.expect("otto asks");
        assert_eq!(gate.slug, "nothing-changing");
        let dir = crate::paths::run_dir("w-stall").unwrap();
        let question = std::fs::read_to_string(dir.join(&gate.file)).unwrap();
        assert!(question.contains("3 times in a row"), "{question}");
        let journal = std::fs::read_to_string(dir.join("journal.jsonl")).unwrap();
        assert_eq!(journal.matches("\"progress\":false").count(), 3, "{journal}");
    }

    /// Work otto can see keeps the run going, and so does a wake's word for work it can't.
    #[test]
    fn work_or_a_wake_s_word_for_it_keeps_the_run_going() {
        let _h = TempHome::new();
        test_init("w-busy", "a goal").unwrap();
        transaction("w-busy", |_p, s| {
            s.policy.max_ticks_without_progress = 2;
            Ok(())
        })
        .unwrap();
        for n in 1..=6u32 {
            let mut exec = FakeExec::new();
            exec.on_exec(move || {
                if n % 3 == 0 {
                    let dir = crate::paths::run_dir("w-busy").unwrap();
                    std::fs::create_dir_all(dir.join("artifacts")).unwrap();
                    std::fs::write(dir.join("artifacts/seen.md"), format!("look {n}\n")).unwrap();
                } else {
                    let said = crate::state::commands::TickArgs { id: "w-busy".into(), progress: true, note: Some("replied on the PR".into()) };
                    crate::state::commands::tick(said).unwrap();
                }
                behave_well("w-busy");
            });
            run_wake(&args("w-busy"), &mut exec).unwrap();
        }
        let state = read_run("w-busy").unwrap();
        assert_eq!((state.status, state.ticks_without_progress), (Status::Sleeping, 0));
        assert!(state.gate.is_none());
    }

    /// The safety net counts "nothing new" results since the run was last actually looked at, so
    /// a real wake starts the count again.
    #[test]
    fn a_wake_restarts_the_safety_net_s_count() {
        let _h = TempHome::new();
        test_init("w-check", "a goal").unwrap();
        crate::core::set_check("w-check", "#!/bin/sh\nexit 0\n", 24).unwrap();
        for _ in 0..3 {
            crate::state::commands::record_check("w-check", crate::state::CheckResult::NoChange, None, true, crate::clock::Timestamp::now()).unwrap();
        }
        assert_eq!(read_run("w-check").unwrap().check.unwrap().consecutive_no_change, 3);
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-check"));
        run_wake(&args("w-check"), &mut exec).unwrap();
        let check = read_run("w-check").unwrap().check.unwrap();
        assert_eq!(check.consecutive_no_change, 0);
        assert_eq!(check.no_change_total, 3, "the total is history, not a count to reset");
    }

    /// Every wake starts in the run's working directory, whoever started it — the reviver runs
    /// from `$OTTO_HOME`, and without this its wakes would start there instead.
    #[test]
    fn a_wake_runs_in_the_run_s_workdir() {
        let h = TempHome::new();
        test_init("w-dir", "a goal").unwrap();
        crate::state::transaction("w-dir", |_, s| {
            s.launcher.workdir = Some(h.path().display().to_string());
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-dir"));
        run_wake(&args("w-dir"), &mut exec).unwrap();
        assert_eq!(exec.cwds.borrow().as_slice(), [Some(h.path().to_path_buf())]);
    }

    /// A standing check the run set itself stays with the run, like a person's.
    #[test]
    fn a_wake_keeps_a_standing_check_the_run_set() {
        let _h = TempHome::new();
        test_init("w-standing", "a goal").unwrap();
        let script = crate::paths::run_dir("w-standing").unwrap().join("artifacts/pr.sh");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        crate::state::commands::set_check(crate::state::commands::SetCheckArgs {
            id: "w-standing".into(),
            script: Some("artifacts/pr.sh".into()),
            wake_after: 24,
            off: false,
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-standing"));
        run_wake(&args("w-standing"), &mut exec).unwrap();
        assert!(read_run("w-standing").unwrap().check.is_some());
    }

    /// A wake's own check was for the sleep that just ended, so the wake it let through ends it.
    #[test]
    fn a_wake_ends_the_check_the_last_wake_armed() {
        let _h = TempHome::new();
        test_init("w-own", "a goal").unwrap();
        crate::state::commands::arm_timer(crate::state::commands::ArmTimerArgs {
            id: "w-own".into(),
            at: None,
            seconds: Some(600),
            status: Status::Sleeping,
            note: None,
            check_script: Some("artifacts/ci.sh".into()),
            waiting_for: None,
            give_up_after: None,
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-own"));
        run_wake(&args("w-own"), &mut exec).unwrap();
        assert!(read_run("w-own").unwrap().check.is_none());
    }

    #[test]
    fn a_wake_with_no_notes_gets_no_notes_section() {
        let _h = TempHome::new();
        test_init("w-quiet", "a goal").unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-quiet"));
        run_wake(&args("w-quiet"), &mut exec).unwrap();
        assert!(!exec.last_call().join(" ").contains("left notes"));
    }

    #[test]
    fn the_deadline_is_what_bounds_the_spawn() {
        let _h = TempHome::new();
        test_init("w-deadline", "a goal").unwrap();
        transaction("w-deadline", |_p, state| {
            state.policy.max_wake_minutes = 3;
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.on_exec(|| behave_well("w-deadline"));
        run_wake(&args("w-deadline"), &mut exec).unwrap();
        assert_eq!(exec.timeouts.borrow()[0], Duration::from_secs(180));
        let state = read_run("w-deadline").unwrap();
        assert!(state.wake.as_ref().unwrap().deadline_at > state.wake.as_ref().unwrap().started_at);
    }

    /// A run whose wakes go through the sandbox wrapper: a launcher naming it, and a record that agrees.
    fn sandboxed(id: &str) {
        test_init(id, "a goal").unwrap();
        let wrapper = crate::sandbox::dir().join(crate::sandbox::WRAPPER);
        let config = json!({"launchers": [{"name": "sandbox", "command": format!("{} -- claude", wrapper.display()), "grantFlag": "--allow"}]});
        std::fs::write(crate::config::config_path(), config.to_string()).unwrap();
        transaction(id, |_p, state| {
            state.launcher.kind = "sandbox".into();
            Ok(())
        })
        .unwrap();
        place_record(id);
    }

    /// What `security` prints for a sign-in running out in `minutes`, as a fake `Exec` hands it back.
    fn keychain_says(expires_in_minutes: i64, refresh_in_days: i64) -> Output {
        let ms = |at: time::OffsetDateTime| at.unix_timestamp_nanos() / 1_000_000;
        let now = crate::clock::now();
        let item = json!({"claudeAiOauth": {
            "accessToken": "SECRET-access", "refreshToken": "SECRET-refresh",
            "expiresAt": ms(now + time::Duration::minutes(expires_in_minutes)) as i64,
            "refreshTokenExpiresAt": ms(now + time::Duration::days(refresh_in_days)) as i64,
        }});
        Output { code: 0, stdout: item.to_string(), stderr: String::new(), timed_out: false }
    }

    fn is_keychain_read(call: &[String]) -> bool {
        call.first().is_some_and(|c| c == "/usr/bin/security")
    }

    fn journal_of(id: &str) -> String {
        std::fs::read_to_string(crate::paths::run_dir(id).unwrap().join("journal.jsonl")).unwrap()
    }

    /// The sign-in would run out mid-wake and claude won't renew it yet: no wake, and the run sleeps until
    /// four minutes before it runs out, where poke brings it, past a standing check, and not as a crash.
    #[test]
    fn a_sandboxed_wake_waits_for_a_sign_in_that_would_run_out_under_it() {
        let _h = TempHome::new();
        sandboxed("w-wait");
        crate::state::ops::open_gate("w-wait", "theirs", "Which?", None).unwrap();
        crate::state::ops::answer_gate("w-wait", "the left one", Status::Sleeping).unwrap();
        transaction("w-wait", |_p, state| {
            state.spawn_attempts = 2;
            state.check = Some(crate::state::Check { pinned: true, ..serde_json::from_value(json!({"script": "artifacts/check.sh"})).unwrap() });
            Ok(())
        })
        .unwrap();
        let wakes_before = read_run("w-wait").unwrap().wake.map(|w| w.n);

        let mut exec = FakeExec::new();
        exec.queue(keychain_says(30, 20));
        run_wake(&args("w-wait"), &mut exec).expect("waiting is not a failure");

        let calls = exec.calls.borrow();
        assert_eq!(calls.len(), 1, "only the Keychain was read: {calls:?}");
        assert!(is_keychain_read(&calls[0]));
        let state = read_run("w-wait").unwrap();
        assert_eq!(state.wake.as_ref().map(|w| w.n), wakes_before, "no wake was recorded");
        assert_eq!(state.status, Status::Sleeping);
        let minutes = minutes_until(state.next_wake_at.expect("it is brought back"));
        assert!((25..=26).contains(&minutes), "four minutes before it runs out, got {minutes}");
        assert_eq!(state.spawn_attempts, 0, "not a spawn that failed");
        assert_eq!((state.incomplete_wakes, state.start_failures), (0, 0), "not a crash");
        assert!(state.check.is_some() && !state.check_gates_wake(), "the standing check doesn't stand in front of this wake");
        assert!(state.unheard_answer.as_ref().is_some_and(|a| a.given_to_wake.is_none()), "the answer is still to be given");
        let journal = journal_of("w-wait");
        assert!(journal.contains("\"event\":\"sign-in-waiting\"") && !journal.contains("wake-started"), "{journal}");
        assert!(!journal.contains("SECRET"));
        // Poke, before then, leaves it asleep.
        let entry = crate::state::RunEntry::Readable(state.clone());
        let poke = |at: time::OffsetDateTime| crate::poke::decide(&entry, at, &LockLiveness, 2, 5, 5).reason;
        assert!(poke(crate::clock::now()).contains("due at"), "{}", poke(crate::clock::now()));
        // And then starts it as a wake that came due, not as one that died, and not behind the check.
        let then = poke(state.next_wake_at.unwrap().dt() + time::Duration::minutes(10));
        assert!(then.contains("missed its wake"), "{then}");
    }

    /// Inside the last four minutes: claude is asked one small thing outside the sandbox, which renews the
    /// sign-in, and then the wake starts as usual.
    #[test]
    fn a_sandboxed_wake_has_claude_renew_a_sign_in_about_to_run_out_and_then_starts() {
        let _h = TempHome::new();
        sandboxed("w-renew");
        let mut exec = FakeExec::new();
        // The Keychain before, the renewing call, the Keychain after; then the wake itself.
        exec.queue(keychain_says(3, 20)).queue(Output::default()).queue(keychain_says(480, 20));
        let _ = run_wake(&args("w-renew"), &mut exec);

        let calls = exec.calls.borrow();
        assert_eq!(calls.len(), 4, "{calls:?}");
        assert!(is_keychain_read(&calls[0]) && is_keychain_read(&calls[2]));
        let renew = &calls[1];
        let at = renew.iter().position(|w| w == "claude").expect("claude itself");
        assert_eq!(renew[at..], ["claude", "-p", "Reply with the single word ok", "--model", "haiku", "--tools", "", "--no-session-persistence"]);
        assert!(renew[..at].iter().all(|w| !w.contains("wrapper")), "outside the sandbox: {renew:?}");
        assert!(renew[..at].windows(2).any(|w| w == ["-u", "ANTHROPIC_API_KEY"]), "on the sign-in, not a key");
        assert_eq!(exec.timeouts.borrow()[1], Duration::from_secs(120));
        assert!(calls[3].iter().any(|w| w.ends_with("sandbox/wrapper")), "then the wake, under the wrapper: {:?}", calls[3]);
        let journal = journal_of("w-renew");
        let (renewed, started) = (journal.find("sign-in-renewed").expect("it says so"), journal.find("wake-started").expect("the wake started"));
        assert!(renewed < started);
        assert!(!journal.contains("SECRET"));
    }

    /// The renewing call changed nothing: no wake, and a question for the person saying what to do. Once they
    /// have, `otto wake` starts it with no question left over.
    #[test]
    fn a_sign_in_that_could_not_be_renewed_blocks_the_run_and_says_what_to_do() {
        let _h = TempHome::new();
        sandboxed("w-stuck");
        transaction("w-stuck", |_p, state| {
            state.spawn_attempts = 2;
            Ok(())
        })
        .unwrap();
        let mut exec = FakeExec::new();
        exec.queue(keychain_says(-10, 20)).queue(Output { code: 1, ..Output::default() }).queue(keychain_says(-10, 20));
        let err = run_wake(&args("w-stuck"), &mut exec).expect_err("nothing starts");
        assert!(err.message.contains("couldn't be renewed") && err.message.contains("claude auth login"), "{}", err.message);
        assert_eq!(exec.calls.borrow().len(), 3, "no wake: {:?}", exec.calls.borrow());

        let state = read_run("w-stuck").unwrap();
        assert_eq!(state.status, Status::Blocked);
        assert!(state.wake.is_none(), "no wake was recorded");
        assert_eq!(state.spawn_attempts, 0, "not a crash to retry");
        let gate = state.gate.as_ref().expect("a question");
        assert_eq!(gate.slug, "claude-sign-in");
        let question = std::fs::read_to_string(crate::paths::run_dir("w-stuck").unwrap().join(&gate.file)).unwrap();
        assert!(question.contains("ran out at") && question.contains("couldn't be renewed"), "{question}");
        assert!(question.contains("`claude auth login`") && question.contains("otto wake"), "{question}");
        assert!(!question.contains("SECRET") && !journal_of("w-stuck").contains("SECRET"));

        // A sign-in that has ended says that instead, without asking claude anything.
        sandboxed("w-ended");
        let mut ended = FakeExec::new();
        ended.queue(keychain_says(-10, -1));
        let err = run_wake(&args("w-ended"), &mut ended).expect_err("nothing starts");
        assert!(err.message.contains("has ended"), "{}", err.message);
        assert_eq!(ended.calls.borrow().len(), 1);
        let mut none = FakeExec::new();
        none.queue(Output { code: 44, ..Output::default() });
        sandboxed("w-none-in");
        let err = run_wake(&args("w-none-in"), &mut none).expect_err("nothing starts");
        assert!(err.message.contains("has ended"), "{}", err.message);

        // Signed in again, and started by hand.
        let mut exec = FakeExec::new();
        exec.queue(keychain_says(480, 20));
        exec.on_exec(|| {
            let state = read_run("w-stuck").unwrap();
            if state.wake.is_some() {
                assert_eq!(state.status, Status::Running);
                assert!(state.gate.is_none() && state.blocked.is_none());
            }
        });
        let _ = run_wake(&args("w-stuck"), &mut exec);
        assert_eq!(exec.calls.borrow().len(), 2, "the Keychain, then the wake");
        assert!(read_run("w-stuck").unwrap().wake.is_some());
    }

    /// A run that isn't under the wrapper is handed no token, and its wake never looks in the Keychain: not
    /// with a record beside it, and not on a dry run of a sandboxed one.
    #[test]
    fn only_a_sandboxed_wake_looks_at_the_sign_in() {
        let _h = TempHome::new();
        test_init("w-plain", "a goal").unwrap();
        place_record("w-plain");
        let mut exec = FakeExec::new();
        let _ = run_wake(&args("w-plain"), &mut exec);
        assert_eq!(exec.calls.borrow().len(), 1, "the wake and nothing else");
        assert!(!exec.calls.borrow().iter().any(|c| is_keychain_read(c) || c.iter().any(|w| w == "haiku")));

        sandboxed("w-dry");
        let mut exec = FakeExec::new();
        run_wake(&WakeArgs { dry_run: true, ..args("w-dry") }, &mut exec).unwrap();
        assert!(exec.calls.borrow().is_empty());
        // Sandboxed, and a sign-in that lasts: one look, and the wake.
        let mut exec = FakeExec::new();
        exec.queue(keychain_says(480, 20));
        let _ = run_wake(&args("w-dry"), &mut exec);
        assert_eq!(exec.calls.borrow().len(), 2);
        assert!(is_keychain_read(&exec.calls.borrow()[0]) && !journal_of("w-dry").contains("sign-in-"));
    }
}
