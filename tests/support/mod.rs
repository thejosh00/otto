//! tests/support/mod.rs — shared harness for the live integration tests.
//!
//! Everything a live test got wrong at least once lives here in exactly one copy,
//! so `tests/live_gate.rs`, `tests/live_devflow.rs` and `tests/live_revive.rs` don't each grow
//! their own slightly-different polling loop.
//!
//! Every helper treats `otto` as an external binary — the same thing a person on the command
//! line runs — and reads `run.json`/`journal.jsonl` back generically via `serde_json::Value`,
//! the same way the bash scripts shelled out to `python3 -c 'import json...'`. There is no
//! `otto` library crate to depend on, and even if there were, these tests exist to check the
//! CLI contract, not the internals behind it.

#![allow(dead_code)]

use serde_json::Value;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

// --- running the binary -----------------------------------------------------

/// The binary under test. To run it, `otto_command`; this is for a script that calls it.
pub const OTTO: &str = env!("CARGO_BIN_EXE_otto");

pub fn otto_bin() -> PathBuf {
    PathBuf::from(OTTO)
}

/// A path inside this checkout, e.g. `repo_path("test/fixtures/hello-flow.md")` — resolved
/// from `CARGO_MANIFEST_DIR` rather than the process's cwd, so it doesn't matter how the test
/// binary was invoked.
pub fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

/// Where a devflow-style test builds its scratch repos: `$OTTO_WORKSPACE`, else `$HOME`.
pub fn workspace_dir() -> PathBuf {
    std::env::var_os("OTTO_WORKSPACE").map(PathBuf::from).unwrap_or_else(home_dir)
}

/// Give this test process an `OTTO_HOME` and a tmux server of its own, whatever the environment says. A live test
/// left in the real one files its wakes' feedback in your queue — the first three reports ever
/// filed were `live_chat`'s — keeps its runs among yours, and its `otto poke` acts on every agent
/// you have. So every way into otto here comes through this first, and a new test can't forget.
///
/// In the temp directory, because nothing here can clean up after a test that panics, and what a
/// failed run left is worth reading. A test that wants a home to itself (`live_changes`) just sets
/// `OTTO_HOME` after `require_launcher`; `real_home` is for the one that needs yours.
fn use_a_home_of_its_own() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let root = std::env::temp_dir().join(format!("otto-live-{stamp}-{}", std::process::id()));
        let work = root.join("work");
        std::fs::create_dir_all(&work).expect("create the test's otto home");
        let root = root.canonicalize().expect("the test's otto home exists");
        std::env::set_var("OTTO_HOME", root.join("home"));
        // A tmux server of its own too. Runs here number from 1 like yours, so on your server a
        // test's `otto-1` is your run 1's session. Short, for tmux's limit on a socket's path; and
        // `TMUX` goes because, set, it says which server to use whatever `TMUX_TMPDIR` says.
        let tmux_dir = PathBuf::from(format!("/tmp/otto-live-tmux-{}", std::process::id()));
        std::fs::create_dir_all(&tmux_dir).expect("create the test's tmux directory");
        std::env::set_var("TMUX_TMPDIR", tmux_dir);
        std::env::remove_var("TMUX");
        // And no desktop notifications: a test's runs open gates and hand back changes, and poke
        // would tell you about every one. Recorded as usual, never sent. Wakes are handed it too.
        std::env::set_var("OTTO_NOTIFY", "off");
        // And no claude contract: in a fresh home poke has no record for the installed claude, so it
        // would start `otto contract run` on the real one, with your Keychain sign-in. Wakes are handed it too.
        std::env::set_var("OTTO_CONTRACT", "off");
        std::fs::create_dir_all(root.join("home")).expect("create the test's otto home");
        // `otto run` asks where wakes run until the home's config says.
        let config = serde_json::json!({ "workdir": root.join("work") }).to_string();
        std::fs::write(root.join("home").join("config.json"), config).expect("write the test's config");
    });
}

/// Back to the real `~/.otto` until this is dropped, for a test of what's installed: the launchd
/// agent only ever looks there. Hold the test's own lock with it — the environment is the
/// process's, and anything running beside it would be back in your home too.
pub struct RealHome(Vec<(&'static str, std::ffi::OsString)>);

pub fn real_home() -> RealHome {
    use_a_home_of_its_own();
    // `OTTO_NOTIFY` too: a poke in your home that sends nothing would still mark your notices sent.
    // `OTTO_CONTRACT=off` stays: no test needs the real contract started, in your home least of all.
    let own = ["OTTO_HOME", "TMUX_TMPDIR", "OTTO_NOTIFY"].into_iter().filter_map(|key| std::env::var_os(key).map(|value| (key, value))).collect();
    std::env::remove_var("OTTO_HOME");
    std::env::remove_var("TMUX_TMPDIR");
    std::env::remove_var("OTTO_NOTIFY");
    RealHome(own)
}

impl Drop for RealHome {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            std::env::set_var(key, value);
        }
    }
}

/// Run `otto <args...>` in this test's own home, otherwise inheriting this process's environment
/// (so `PATH` and the rest pass through exactly as they would from a person's shell).
pub fn otto(args: &[&str]) -> Output {
    otto_command()
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("could not run otto {args:?}: {e}"))
}

/// The otto under test, to add arguments and environment to, in this test's own home, with
/// notifications off and poke's claude contract off. Every test file runs otto through this or `otto`
/// (`tests/quiet_notifications.rs` checks), so none can reach your notification centre, and none's
/// poke can start the real claude (`tests/contract_off.rs` checks). A test that sets its own
/// `OTTO_HOME` keeps it: an `env` on the command wins over the process's.
pub fn otto_command() -> Command {
    use_a_home_of_its_own();
    let mut command = Command::new(otto_bin());
    // On the command as well as the process, so a test's `env_clear` before its own settings is
    // the only way to lose it, and that is checked for too.
    command.env("OTTO_NOTIFY", "off");
    // The same for poke's claude contract (5.3): in a fresh home poke reads `claude --version` from
    // PATH and starts live sessions on it, with the Keychain sign-in. `OTTO_CONTRACT=off` is the one
    // thing that stops that in every build (`OTTO_CONTRACT_CLAUDE` is ignored without the stand-in
    // Keychain). A test of the trigger itself removes it and brings its own claude and Keychain.
    command.env("OTTO_CONTRACT", "off");
    command
}

/// This test's own `OTTO_HOME`, made if it isn't yet.
pub fn own_home() -> PathBuf {
    use_a_home_of_its_own();
    PathBuf::from(std::env::var_os("OTTO_HOME").expect("a home of its own sets OTTO_HOME"))
}

pub fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Put the otto under test first on `PATH`. A wake's own `otto state` calls go to whichever otto
/// its shell finds, and that is otherwise the installed one — an older build that may not have
/// the change being tested. Wakes inherit `PATH` (`detach` hands it to the tmux session), so this
/// reaches them, unless the shell a wake runs in puts another otto first.
///
/// Called by `require_launcher`, which every live test starts with: `live_gate` and
/// `live_revive` once didn't call this, and so had always tested the installed otto's `otto
/// state` rather than this build's. Once per process, because tests in one binary run on threads
/// side by side and the environment is shared.
fn use_this_build_first_on_path() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = otto_bin().parent().expect("the binary has a directory").to_path_buf();
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", dir.display()));
    });
}

/// A home of its own, this build first on PATH, and check `claude` is there — first, so a missing prerequisite
/// reads as a clear message rather than a wall of unrelated timeouts.
pub fn require_launcher(checks: &mut Checks) {
    use_a_home_of_its_own();
    use_this_build_first_on_path();
    let claude_ok = Command::new("claude").arg("--version").output().map(|o| o.status.success()).unwrap_or(false);
    checks.check(claude_ok, "claude is reachable", "claude is not on PATH");
}

// --- soft assertions ---------------------------------------------------------

/// Replaces the bash `pass`/`fail`/`ok`/`bad`/`skip`/`note`/`step` globals. Accumulates
/// failures instead of panicking on the first one: a live run costs real money and wall-clock
/// time, so a test should report *everything* that went wrong in one run, not just the first
/// thing.
pub struct Checks {
    pass: u32,
    fail: u32,
    failures: Vec<String>,
    started_at: Instant,
}

impl Checks {
    pub fn new() -> Self {
        Self { pass: 0, fail: 0, failures: Vec::new(), started_at: Instant::now() }
    }

    pub fn elapsed(&self) -> Duration {
        self.started_at.elapsed()
    }

    /// How many checks have failed so far — for a caller deciding whether to keep a scratch
    /// repo around for inspection before `finish()` consumes `self`.
    pub fn fail_count(&self) -> u32 {
        self.fail
    }

    fn elapsed_min(&self) -> u64 {
        self.elapsed().as_secs() / 60
    }

    pub fn step(&self, title: &str) {
        println!("\n{title}");
    }

    pub fn ok(&mut self, msg: impl AsRef<str>) {
        self.pass += 1;
        println!("  ok   {}", msg.as_ref());
    }

    pub fn bad(&mut self, msg: impl AsRef<str>) {
        self.fail += 1;
        let msg = msg.as_ref().to_string();
        eprintln!("  FAIL {msg}");
        self.failures.push(msg);
    }

    pub fn skip(&mut self, msg: impl AsRef<str>) {
        println!("  skip {}", msg.as_ref());
    }

    pub fn note(&mut self, msg: impl AsRef<str>) {
        println!("       {}", msg.as_ref());
    }

    pub fn check(&mut self, cond: bool, pass_msg: impl AsRef<str>, fail_msg: impl AsRef<str>) {
        if cond {
            self.ok(pass_msg);
        } else {
            self.bad(fail_msg);
        }
    }

    /// Stop early on a run that is still working — everything is kept, exactly like bash's
    /// `bail`. Panics, so the test fails and prints how to pick the run back up by hand.
    pub fn bail(&mut self, run: &Run, why: &str) -> ! {
        self.bad(why);
        self.step(&format!("stopped early after {}min", self.elapsed_min()));
        self.note(format!("phase {}, status {}", run.field_str("phase"), run.field_str("status")));
        self.note(format!("Resume:  otto wake {}   (or wait for otto poke)", run.id));
        self.note(format!(
            "Release: otto state unlock {} && otto state set-status {} --status failed --reason abandoned",
            run.id, run.id
        ));
        self.note(format!("Run dir: {}", run.dir.display()));
        panic!("{why}");
    }

    /// Report, and panic (listing every failure) if any check failed. Call this at the end of
    /// every live test in place of bash's `finish`/`exit $((fail > 0))`.
    pub fn finish(self) {
        println!("\n{} passed, {} failed  ({}min)", self.pass, self.fail, self.elapsed_min());
        if !self.failures.is_empty() {
            panic!("{} check(s) failed:\n  - {}", self.failures.len(), self.failures.join("\n  - "));
        }
    }
}

// --- a run's state on disk ----------------------------------------------------

/// `$OTTO_HOME` if set, else `~/.otto` — mirrors `paths::otto_home()`.
pub fn otto_data_dir() -> PathBuf {
    if let Ok(value) = std::env::var("OTTO_HOME") {
        if !value.is_empty() {
            return shellexpand_home(&value);
        }
    }
    home_dir().join(".otto")
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn shellexpand_home(value: &str) -> PathBuf {
    match value.strip_prefix('~') {
        Some(rest) => home_dir().join(rest.trim_start_matches('/')),
        None => PathBuf::from(value),
    }
}

pub struct Run {
    pub id: String,
    pub dir: PathBuf,
}

impl Run {
    pub fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        let dir = otto_data_dir().join("runs").join(&id);
        Self { id, dir }
    }

    /// `run.json`, parsed fresh every call — a run's state changes under the test's feet.
    fn run_json(&self) -> Option<Value> {
        let text = std::fs::read_to_string(self.dir.join("run.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// A dotted field out of run.json — `jf`/`f` in the old bash. `None` on a missing file or
    /// field, never an error: a run that has not written a field yet is an ordinary state, not
    /// a bug in the test.
    pub fn field(&self, dotted: &str) -> Option<Value> {
        let mut node = self.run_json()?;
        for part in dotted.split('.') {
            node = node.get(part)?.clone();
        }
        Some(node)
    }

    /// The field as a bare string: a JSON string unwrapped, anything else via its JSON text,
    /// or "" when absent/null — matches bash's `f`, which always prints *something* to
    /// compare against.
    pub fn field_str(&self, dotted: &str) -> String {
        match self.field(dotted) {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s,
            Some(other) => other.to_string(),
        }
    }

    pub fn status(&self) -> String {
        self.field_str("status")
    }

    pub fn is_over(&self) -> bool {
        matches!(self.status().as_str(), "done" | "failed" | "stopped")
    }

    /// How many times an event appears in the journal. Counting these prove something
    /// *happened*, rather than that something else stopped being true.
    pub fn events(&self, event: &str) -> usize {
        let Ok(text) = std::fs::read_to_string(self.dir.join("journal.jsonl")) else {
            return 0;
        };
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|v| v.get("event").and_then(Value::as_str) == Some(event))
            .count()
    }

    pub fn artifact(&self, rel: &str) -> PathBuf {
        self.dir.join("artifacts").join(rel)
    }

    /// Whether a wake holds this run right now, asked the way otto's own liveness asks it: try
    /// `wake.lock` and give it straight back. Anything but "free" counts as running, so a probe
    /// that can't tell waits rather than racing a wake.
    pub fn wake_running(&self) -> bool {
        let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("wake.lock")) else {
            return true;
        };
        match fs4::fs_std::FileExt::try_lock_exclusive(&file) {
            Ok(()) => {
                let _ = fs4::fs_std::FileExt::unlock(&file);
                false
            }
            Err(_) => true,
        }
    }

    pub fn gate_files_matching(&self, suffix: &str) -> Vec<PathBuf> {
        let gates_dir = self.dir.join("gates");
        let Ok(entries) = std::fs::read_dir(&gates_dir) else {
            return Vec::new();
        };
        entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(suffix)))
            .collect()
    }

    pub fn handoff_path(&self) -> PathBuf {
        self.dir.join("handoff.md")
    }

    /// `otto show`'s todo line as (accounted for, total) — read through otto's own parser, the
    /// one the page and the CLI use, rather than a second one in the tests. `None` with no todo.
    pub fn shown_progress(&self) -> Option<(usize, usize)> {
        let shown = stdout(&otto(&["show", &self.id]));
        let line = shown.lines().find(|l| l.trim_start().starts_with("todo "))?;
        let (done, total) = line.split_whitespace().nth(1)?.split_once('/')?;
        Some((done.parse().ok()?, total.parse().ok()?))
    }

    /// Whether `otto show` flags this run as done with todo items still open.
    pub fn shown_left_open(&self) -> bool {
        stdout(&otto(&["show", &self.id])).contains("still open in its todo")
    }

    pub fn wake_log(&self, lines: usize) -> String {
        let Ok(text) = std::fs::read_to_string(self.dir.join("wake.log")) else {
            return String::new();
        };
        let all: Vec<&str> = text.lines().collect();
        let start = all.len().saturating_sub(lines);
        all[start..].join("\n")
    }

    /// What its latest wake's session said, from the transcript claude leaves behind: `None` when
    /// it can't be read, which says nothing either way.
    pub fn wake_transcript(&self) -> Option<String> {
        let file = format!("{}.jsonl", self.field_str("wake.session"));
        let projects = std::fs::read_dir(home_dir().join(".claude/projects")).ok()?;
        projects.flatten().find_map(|p| std::fs::read_to_string(p.path().join(&file)).ok())
    }

    pub fn journal_dump(&self) {
        println!("\njournal");
        let Ok(text) = std::fs::read_to_string(self.dir.join("journal.jsonl")) else {
            return;
        };
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            let ts = v.get("ts").and_then(Value::as_str).unwrap_or("?");
            let event = v.get("event").and_then(Value::as_str).unwrap_or("?");
            let mut rest = v.clone();
            if let Some(obj) = rest.as_object_mut() {
                obj.remove("ts");
                obj.remove("event");
            }
            let mut rest_str = rest.to_string();
            rest_str.truncate(rest_str.len().min(105));
            println!("  {ts}  {event:<16} {rest_str}");
        }
    }
}

// --- waiting ------------------------------------------------------------------

const POLL: Duration = Duration::from_secs(1);

/// Wait for a field to equal a value. Returns `false` on timeout, or as soon as the run goes
/// terminal or blocked while waiting on something else — a run that ended is not a run about
/// to satisfy you.
pub fn await_field(run: &Run, dotted: &str, want: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut ticks = 0u32;
    loop {
        if run.field_str(dotted) == want {
            return true;
        }
        if dotted != "status" && matches!(run.status().as_str(), "failed" | "blocked" | "done" | "stopped") {
            return false;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL);
        ticks += 1;
        if ticks.is_multiple_of(120) {
            println!(
                "         {}min — phase {}, status {}",
                ticks / 60,
                run.field_str("phase"),
                run.status()
            );
        }
    }
}

pub fn await_gate(run: &Run, slug: &str, timeout: Duration) -> bool {
    await_field(run, "gate.slug", slug, timeout)
}

/// Wait for this run's wake to stop holding it, so a poll does not race a wake mid-write — a wake
/// that opened its gate or set `done` is often still finishing. Only this run: it once read
/// `otto ls --all` for any running wake, which made every live test wait on every other one's
/// wakes and so forced them to run one at a time.
pub fn await_idle(run: &Run, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !run.wake_running() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

pub fn locks_held() -> usize {
    let out = otto(&["state", "locks"]);
    stdout(&out).lines().filter(|l| !l.trim().is_empty()).count()
}

pub fn repo_is_locked(repo: &Path) -> bool {
    let out = otto(&["state", "locks"]);
    stdout(&out).contains(&repo.display().to_string())
}

// --- starting and answering ---------------------------------------------------

/// Start a run and take its first wake. Detached by default (the run's own default), so the
/// test can poll while the wake works.
pub fn start_run(checks: &mut Checks, run_id: &str, goal: &str, extra_args: &[&str]) -> Run {
    if live_harness_auto() {
        return start_run_auto(checks, run_id, goal, extra_args);
    }
    let mut args: Vec<&str> = vec!["run", "--id", run_id, "--goal", goal];
    args.extend_from_slice(extra_args);
    let out = otto(&args);
    checks.check(out.status.success(), format!("started {run_id}"), "otto run could not start the run");
    if !out.status.success() {
        panic!("otto run failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    Run::new(run_id)
}

// --- the auto harness, past its first wake -------------------------------------

/// The `launcher` of the made-up `wake-started` line `start_run_auto` seeds, so a test that reads
/// wake-started lines can tell it from a real wake's.
pub const SEED_LAUNCHER: &str = "live-harness-seed";

/// `OTTO_LIVE_HARNESS=auto`: the scratch run is on `policy.harness=auto` and past its first wake,
/// so its wakes get only the modules their run signals. Unset (or anything else): `otto run` as ever.
pub fn live_harness_auto() -> bool {
    std::env::var("OTTO_LIVE_HARNESS").is_ok_and(|v| v == "auto")
}

/// Append one `wake-started` line, as a wake before this one would have left, so `select_modules`'s
/// first-wake rule (every module while the journal has none) is past. Its launcher is
/// `SEED_LAUNCHER`; it records no cause, harness or modules.
pub fn seed_earlier_wake(run: &Run) {
    let now = time::OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let line = serde_json::json!({
        "event": "wake-started",
        "wake": 0,
        "deadlineAt": now,
        "launcher": SEED_LAUNCHER,
        "ts": now,
    });
    let mut journal = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(run.dir.join("journal.jsonl"))
        .expect("open journal.jsonl");
    writeln!(journal, "{line}").expect("append the seed wake-started line");
}

/// `start_run`, but: create the run without waking it (`otto state init`), put it on
/// `harness=auto` (`otto policy`), seed an earlier wake, and only then wake it as a person would
/// (`otto wake`, cause person).
pub fn start_run_auto(checks: &mut Checks, run_id: &str, goal: &str, extra_args: &[&str]) -> Run {
    let mut args: Vec<&str> = vec!["state", "init", "--id", run_id, "--goal", goal];
    args.extend_from_slice(extra_args);
    let out = otto(&args);
    checks.check(out.status.success(), format!("created {run_id}"), "otto state init could not create the run");
    if !out.status.success() {
        panic!("otto state init failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let out = otto(&["policy", run_id, "harness=auto"]);
    checks.check(out.status.success(), "harness=auto", "otto policy could not set harness=auto");
    if !out.status.success() {
        panic!("otto policy failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let run = Run::new(run_id);
    seed_earlier_wake(&run);
    checks.ok("seeded an earlier wake-started, so the first-wake rule is past");
    let out = otto(&["wake", run_id]);
    checks.check(out.status.success(), format!("woke {run_id}"), "otto wake could not start the run");
    if !out.status.success() {
        panic!("otto wake failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    run
}

/// The real (not seeded) `wake-started` lines of the run's journal, in order.
pub fn real_wake_starts(run: &Run) -> Vec<Value> {
    std::fs::read_to_string(run.dir.join("journal.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["event"] == "wake-started" && v["launcher"] != SEED_LAUNCHER)
        .collect()
}

/// The modules a `wake-started` line records.
pub fn wake_modules(line: &Value) -> Vec<String> {
    line["modules"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Under `OTTO_LIVE_HARNESS=auto`: the last real wake recorded `harness: auto` and was given fewer
/// than every module. Does nothing otherwise.
pub fn check_auto_harness(checks: &mut Checks, run: &Run) {
    if !live_harness_auto() {
        return;
    }
    checks.step("auto harness - the last wake ran on auto, with less");
    let Some(last) = real_wake_starts(run).pop() else {
        checks.bad("no real wake-started line in the journal");
        return;
    };
    checks.check(
        last["harness"] == "auto",
        "the last wake-started says harness auto",
        format!("the last wake-started says harness {}", last["harness"]),
    );
    let modules = wake_modules(&last);
    const ALL: &[&str] = &["checking-done", "todo", "skill-files", "outputs", "messages", "changes", "check-scripts"];
    let missing: Vec<&str> = ALL.iter().copied().filter(|m| !modules.iter().any(|x| x == m)).collect();
    checks.check(
        !missing.is_empty(),
        format!("its modules {modules:?} lack {missing:?}"),
        format!("its modules {modules:?} are every one"),
    );
}

/// Answer the open gate through the CLI, then PROVE it closed by counting journal events
/// rather than watching the slug change — a new gate can reuse a slug, so the count is the
/// only honest signal.
pub fn answer_gate(checks: &mut Checks, run: &Run, expected_slug: &str, answer: &str, timeout: Duration) -> bool {
    let actual = run.field_str("gate.slug");
    if actual.is_empty() {
        checks.bad("no gate is open to answer");
        return false;
    }
    let slug = if actual == expected_slug {
        expected_slug.to_string()
    } else {
        checks.note(format!("gate slug is '{actual}', expected '{expected_slug}'"));
        actual
    };
    // A person answers after the wake that asked has gone. Answering while it is still running —
    // a gate is on disk a few seconds before its wake exits — let a live `dev-flow` wake read the
    // answer and push in the same wake that asked, which is not the cold pickup being tested.
    if !await_idle(run, timeout) {
        checks.bad(format!("the wake that asked {slug} never exited"));
        return false;
    }
    let before = run.events("gate-closed");
    // No --no-wake: answering must actually continue the run, or the test would wait for a
    // gate nothing is working toward.
    let out = otto(&["answer", &run.id, "--text", answer]);
    if !out.status.success() {
        checks.bad(format!("otto answer failed on the {slug} gate"));
        return false;
    }
    let deadline = Instant::now() + timeout;
    loop {
        if run.events("gate-closed") > before {
            break;
        }
        if Instant::now() >= deadline {
            checks.bad(format!("the {slug} gate never closed"));
            return false;
        }
        std::thread::sleep(POLL);
    }
    let unanswered_left = run
        .gate_files_matching(&format!("{slug}.md"))
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .any(|text| text.contains("_unanswered_"));
    if unanswered_left {
        checks.bad(format!("the {slug} answer never reached the gate file"));
        return false;
    }
    checks.ok(format!("{slug} answered, verbatim on disk"));
    true
}

// --- scratch repos (devflow) ---------------------------------------------------

/// RAII guard for the throwaway git repo + bare origin `devflow` builds against. Removed on
/// drop unless `OTTO_TEST_KEEP=1` is set (mirrors the old `--keep`), or `keep()` was called —
/// a live test that failed wants the scratch repo left for inspection.
pub struct ScratchRepo {
    root: PathBuf,
    keep: bool,
}

impl ScratchRepo {
    pub fn new(workspace: &Path, label: &str) -> Self {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let root = workspace.join(".work-trees").join(format!("otto-scratch-{label}-{stamp}"));
        std::fs::create_dir_all(&root).expect("create scratch dir");
        Self { root, keep: std::env::var("OTTO_TEST_KEEP").as_deref() == Ok("1") }
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn origin_path(&self) -> PathBuf {
        self.root.join("origin.git")
    }

    pub fn repo_path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// Force the scratch repo to survive the drop — for a failed run worth inspecting by hand.
    pub fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for ScratchRepo {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_dir_all(&self.root);
        } else {
            eprintln!("kept scratch repo at {}", self.root.display());
        }
    }
}

pub fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("could not run git {args:?} in {}: {e}", dir.display()))
}

pub fn git_ok(dir: &Path, args: &[&str]) {
    let out = git(dir, args);
    assert!(out.status.success(), "git {args:?} in {} failed: {}", dir.display(), String::from_utf8_lossy(&out.stderr));
}

pub fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut f = std::fs::File::create(path).unwrap();
    f.write_all(contents.as_bytes()).unwrap();
}

/// Final report and, on an expected finish, best-effort cleanup: stop the run, reap the
/// worktree, and drop the scratch repo. Mirrors bash's `finish`, minus the `exit` — the test
/// itself decides pass/fail via `checks.finish()`.
pub fn finish_run(checks: Checks, run: &Run, want_status: &str, worktree: Option<&Path>, repo: Option<&Path>) {
    run.journal_dump();
    let final_status = run.status();
    if checks.fail == 0 && final_status == want_status {
        let _ = otto(&["stop", &run.id, "--reason", "live test finished"]);
        if let (Some(wt), Some(repo)) = (worktree, repo) {
            if wt.is_dir() {
                let _ = git(repo, &["worktree", "remove", "--force", &wt.display().to_string()]);
            }
        }
    } else {
        println!("kept everything: the run is {final_status}");
        if final_status != want_status {
            println!(
                "release: otto state unlock {} && otto state set-status {} --status failed --reason abandoned",
                run.id, run.id
            );
        }
    }
    if checks.fail > 0 {
        println!("wake output tail:\n{}", run.wake_log(40));
    }
    checks.finish();
}
