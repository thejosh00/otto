//! The claude contract (plan v3, Phase 5, item 5.3): the four things otto assumes about the
//! installed `claude` that no document promises, each checked by a live session.
//!
//! - `a exits-by-itself`: `claude '<prompt>'` with stdin at /dev/null and stdout on a pipe exits 0
//!   within a bound, the way the runner launches a wake (no `-p`).
//! - `b variadic-swallows-prompt`: `claude --add-dir <dir> '<prompt>'` does *not* get the prompt.
//!   That is why the runner puts the prompt first; if it stops being true the rule may be relaxable.
//! - `c transcript-path-format`: after check a's session, the registered runner's
//!   `find_transcript` finds it and `usage` reads non-zero tokens from it.
//! - `d token-descriptor-sign-in`: with `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR=3` and the token on
//!   fd 3 (as the sandbox hands it in), in a scratch `HOME`/`CLAUDE_CONFIG_DIR` with no login of its
//!   own, a session completes; and a control with a bogus token on fd 3 does not.
//!
//! `otto contract run` runs them by hand. Poke reads `claude --version` once a pass and, when it
//! differs from the version the contract last passed on (and last ran on), starts
//! `otto contract run --background` detached. The result lives in `$OTTO_HOME/contract.json`, not
//! in config.json and not under runs/. The token is never printed, logged or written.
//!
//! `OTTO_CONTRACT=off` in poke's environment turns that automatic start off, and only that: poke
//! then reads no version and starts nothing. It changes neither which claude a run by hand
//! executes nor where its token comes from.

use crate::error::OttoError;
use crate::exec::Exec;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long one session may take before it is killed and its check fails. Haiku answering one
/// line takes seconds; two minutes leaves room for a cold start. `OTTO_CONTRACT_BOUND_SECS` overrides.
pub const BOUND_SECS: u64 = 120;
/// How long poke waits for `claude --version`.
const VERSION_TIMEOUT_SECS: u64 = 5;
/// A `running` record whose process is gone and is older than this no longer holds a version back.
const RUNNING_STALE_MINUTES: i64 = 15;
/// The synthetic run id the contract reads transcripts under: it names no run, so `find_transcript`
/// falls back to claude's own projects folder.
const RUN_ID: &str = "otto-claude-contract";
/// How much of a session's output a detail keeps.
const DETAIL_CHARS: usize = 200;

pub const CHECK_NAMES: [&str; 4] = [
    "a exits-by-itself",
    "b variadic-swallows-prompt",
    "c transcript-path-format",
    "d token-descriptor-sign-in",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Pass,
    Fail,
    NotRun,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Fail => "fail",
            Outcome::NotRun => "not run",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub outcome: Outcome,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Last {
    pub version: String,
    pub at: String,
    pub result: Outcome,
    pub checks: Vec<Check>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Running {
    pub version: String,
    pub pid: u32,
    pub started_at: String,
}

/// `$OTTO_HOME/contract.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    #[serde(default)]
    pub passed_on: Option<String>,
    #[serde(default)]
    pub last: Option<Last>,
    #[serde(default)]
    pub running: Option<Running>,
}

pub fn read_state() -> State {
    std::fs::read(crate::paths::contract_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn write_state(state: &State) -> Result<(), String> {
    let path = crate::paths::contract_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("couldn't make {}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, format!("{text}\n")).map_err(|e| format!("couldn't write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("couldn't write {}: {e}", path.display()))
}

/// The variable that turns poke's automatic start of the contract off (`OTTO_CONTRACT=off`).
pub const SWITCH_ENV: &str = "OTTO_CONTRACT";

/// Whether the environment says poke starts no contract check (`OTTO_CONTRACT=off`, read as
/// `OTTO_NOTIFY=off` is). It can only switch the check off: `claude_path`, the token and
/// `otto contract run` by hand don't read it. otto's tests set it, so a test's poke in a fresh home
/// never runs the `claude` on PATH; a scratch home poked by hand should set it too.
pub fn switched_off() -> bool {
    std::env::var(SWITCH_ENV).is_ok_and(|v| v.trim().eq_ignore_ascii_case("off"))
}

/// The claude the contract is about. Check d hands it the person's Keychain token, so it is `claude` on
/// PATH whatever was asked: `explicit` (`--claude`), else `OTTO_CONTRACT_CLAUDE`, is taken only when the
/// token is the tests' stand-in (`sandbox::stand_in_keychain`).
pub fn claude_path(explicit: Option<&Path>) -> PathBuf {
    if crate::sandbox::stand_in_keychain().is_none() {
        return PathBuf::from("claude");
    }
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    match std::env::var_os("OTTO_CONTRACT_CLAUDE") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from("claude"),
    }
}

/// `otto contract run` is the person's alone: it reads their Keychain sign-in and hands it to claude, so it
/// is refused (exit 2) from a wake or a chat, before anything is read or run.
pub fn person_only() -> Result<(), OttoError> {
    if crate::sandbox::inside_a_run_or_chat() {
        return Err(OttoError::conflict(
            "`otto contract run` is the person's to run: it reads your Keychain sign-in and hands it to claude, so it is \
             refused from a wake or a chat, and nothing was run. Run it yourself from a terminal outside otto, or leave it \
             to poke, which starts it when claude's version changes",
        ));
    }
    Ok(())
}

fn bound() -> Duration {
    let secs = std::env::var("OTTO_CONTRACT_BOUND_SECS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(BOUND_SECS);
    Duration::from_secs(secs)
}

/// `claude --version`, first line, trimmed; `None` if it can't be had.
pub fn version_with(exec: &mut dyn Exec, claude: &Path) -> Option<String> {
    let claude = claude.to_string_lossy();
    let out = exec.exec(&[claude.as_ref(), "--version"], None, Duration::from_secs(VERSION_TIMEOUT_SECS));
    if !out.ok() {
        return None;
    }
    out.stdout
        .lines()
        .next()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
}

/// The line `otto ls` and `otto agent status` show while the installed claude fails the contract.
pub fn broken_line(state: &State, installed: Option<&str>) -> Option<String> {
    let last = state.last.as_ref()?;
    if last.result == Outcome::Pass || installed.is_some_and(|v| v != last.version) {
        return None;
    }
    Some(format!(
        "claude {} breaks otto's contract: {} failed (otto contract status)",
        last.version,
        failed_names(last)
    ))
}

fn failed_names(last: &Last) -> String {
    let names: Vec<&str> = last
        .checks
        .iter()
        .filter(|c| c.outcome != Outcome::Pass)
        .map(|c| c.name.as_str())
        .collect();
    names.join(", ")
}

/// Why the checks that didn't run didn't: `d token-on-fd3: no sign-in …`, joined.
fn not_run_why(last: &Last) -> String {
    let why: Vec<String> = last
        .checks
        .iter()
        .filter(|c| c.outcome == Outcome::NotRun)
        .map(|c| format!("{}: {}", c.name, c.detail.strip_prefix("not run: ").unwrap_or(&c.detail)))
        .collect();
    why.join("; ")
}

/// `broken_line` for the installed claude, read with a short `--version`.
pub fn broken_line_now() -> Option<String> {
    let state = read_state();
    state.last.as_ref()?;
    let installed = version_with(&mut crate::exec::RealExec, &claude_path(None));
    broken_line(&state, installed.as_deref())
}

// ---------------------------------------------------------------------------
// Sessions

/// What one session did.
struct Session {
    /// The exit code, `None` when it was killed at the bound or died by a signal.
    code: Option<i32>,
    timed_out: bool,
    stdout: String,
    stderr: String,
    spawn_error: Option<String>,
}

impl Session {
    fn said(&self) -> String {
        let text = format!("{} {}", self.stdout.trim(), self.stderr.trim());
        crate::exec::truncate(text.trim(), DETAIL_CHARS).replace('\n', " ")
    }

    fn how_it_ended(&self, bound: Duration) -> String {
        if let Some(e) = &self.spawn_error {
            return format!("couldn't start: {e}");
        }
        if self.timed_out {
            return format!("still running after {}s, killed", bound.as_secs());
        }
        match self.code {
            Some(code) => format!("exited {code}"),
            None => "killed by a signal".to_string(),
        }
    }
}

/// A scratch directory under the system temp dir, removed on drop.
fn scratch(what: &str) -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix(&format!("otto-contract-{what}-"))
        .tempdir_in(std::env::temp_dir())
        .map_err(|e| format!("couldn't make a scratch directory: {e}"))
}

/// A pipe whose read end goes to fd 3 in the child, holding `token` and nothing else. Both ends are
/// close-on-exec here; the read end is placed on 3 (which isn't) only in the child.
fn token_pipe(token: &str) -> Result<i32, String> {
    let failed = |what: &str| format!("couldn't {what} for the token: {}", std::io::Error::last_os_error());
    let mut fds = [0i32; 2];
    // SAFETY: `fds` has room for two descriptors; every descriptor touched is one made here.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return Err(failed("make a pipe"));
        }
        let [read_end, write_end] = fds;
        libc::fcntl(read_end, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(write_end, libc::F_SETFD, libc::FD_CLOEXEC);
        let bytes = token.as_bytes();
        let wrote = libc::write(write_end, bytes.as_ptr().cast(), bytes.len());
        libc::close(write_end);
        if wrote != bytes.len() as isize {
            libc::close(read_end);
            return Err(failed("write it"));
        }
        Ok(read_end)
    }
}

/// Runs `claude <args>` in `cwd` with stdin /dev/null and both outputs piped, killing it (and what
/// it started) at `bound`. `token` goes in on fd 3 with the descriptor variable set.
fn session(claude: &Path, args: &[&str], cwd: &Path, env: &[(&str, &Path)], token: Option<&str>, bound: Duration) -> Session {
    use std::os::unix::process::CommandExt;
    let failed = |e: String| Session {
        code: None,
        timed_out: false,
        stdout: String::new(),
        stderr: String::new(),
        spawn_error: Some(e),
    };
    let otto_home = match scratch("home") {
        Ok(d) => d,
        Err(e) => return failed(e),
    };
    let mut command = std::process::Command::new(claude);
    command
        .args(args)
        .current_dir(cwd)
        .env("OTTO_HOME", otto_home.path())
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    for (key, value) in env {
        command.env(key, value);
    }
    let read_end = match token {
        Some(token) => match token_pipe(token) {
            Ok(fd) => Some(fd),
            Err(e) => return failed(e),
        },
        None => None,
    };
    if let Some(fd) = read_end {
        command.env("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "3");
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if fd == 3 {
                    if libc::fcntl(3, libc::F_SETFD, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                } else if libc::dup2(fd, 3) != 3 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let spawned = command.spawn();
    if let Some(fd) = read_end {
        // SAFETY: the read end made by `token_pipe`, which the child has its own copy of by now.
        unsafe { libc::close(fd) };
    }
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => return failed(format!("{}: {e}", claude.display())),
    };
    let pump = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let out = pump(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = pump(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= bound => {
                timed_out = true;
                // SAFETY: signalling the process group this child leads.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    // Whatever the session started goes with it, so nothing holds the pipes open.
    // SAFETY: as above; the group may already be gone, which is fine.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    Session {
        code: status.and_then(|s| s.code()),
        timed_out,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
        spawn_error: None,
    }
}

fn check(name: &str, outcome: Outcome, detail: String) -> Check {
    Check {
        name: name.to_string(),
        outcome,
        detail,
    }
}

/// A fresh session id, through the runner.
fn session_id(n: u32) -> String {
    let now = crate::clock::format_iso(crate::clock::now());
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    // Unique per call: two runs in one second must not share a session (or read each other's).
    crate::runner::current().session_id(RUN_ID, n, &format!("{now}:{}:{count}:{nanos}", std::process::id()))
}

/// Whether a transcript has a user message containing `marker`.
fn transcript_has_user_message(path: &Path, marker: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else { return false };
    text.lines().any(|line| {
        line.contains(marker)
            && serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| v.get("type").and_then(|t| t.as_str()) == Some("user"))
    })
}

/// Runs the four checks against `claude`. `token` is a source of the token for check d, called only
/// when d runs.
pub fn run_checks(claude: &Path, token: &mut dyn FnMut() -> Result<String, String>) -> Vec<Check> {
    let bound = bound();
    let mut checks = Vec::new();

    // a, and the session c reads.
    let a_session = session_id(1);
    let a = match scratch("a") {
        Ok(cwd) => {
            let s = session(
                claude,
                &[
                    "Reply with the single word CONTRACT-A and nothing else.",
                    "--session-id",
                    &a_session,
                    "--model",
                    "haiku",
                ],
                cwd.path(),
                &[],
                None,
                bound,
            );
            if s.code == Some(0) && !s.timed_out {
                let replied = if s.stdout.contains("CONTRACT-A") {
                    "replied CONTRACT-A"
                } else {
                    "no CONTRACT-A on stdout"
                };
                check(
                    CHECK_NAMES[0],
                    Outcome::Pass,
                    format!("exited 0 in under {}s with stdin /dev/null; {replied}", bound.as_secs()),
                )
            } else {
                check(
                    CHECK_NAMES[0],
                    Outcome::Fail,
                    format!("{} (bound {}s): {}", s.how_it_ended(bound), bound.as_secs(), s.said()),
                )
            }
        }
        Err(e) => check(CHECK_NAMES[0], Outcome::Fail, e),
    };
    checks.push(a);

    // b
    let b_session = session_id(2);
    let b = match (scratch("b"), scratch("b-dir")) {
        (Ok(cwd), Ok(dir)) => {
            let dir_text = dir.path().to_string_lossy().into_owned();
            let s = session(
                claude,
                &[
                    "--session-id",
                    &b_session,
                    "--model",
                    "haiku",
                    "--add-dir",
                    &dir_text,
                    "Reply with the single word CONTRACT-B and nothing else.",
                ],
                cwd.path(),
                &[],
                None,
                bound,
            );
            let transcript = crate::runner::current().find_transcript(RUN_ID, &b_session);
            let in_transcript = transcript.as_deref().is_some_and(|p| transcript_has_user_message(p, "CONTRACT-B"));
            let on_stdout = s.stdout.contains("CONTRACT-B");
            if s.spawn_error.is_some() || s.timed_out {
                check(
                    CHECK_NAMES[1],
                    Outcome::Fail,
                    format!("{} (bound {}s): {}", s.how_it_ended(bound), bound.as_secs(), s.said()),
                )
            } else if on_stdout || in_transcript {
                let where_ = match (on_stdout, in_transcript) {
                    (true, true) => "its reply and its transcript",
                    (true, false) => "its reply",
                    _ => "its transcript",
                };
                check(
                    CHECK_NAMES[1],
                    Outcome::Fail,
                    format!("claude read a prompt after --add-dir: the prompt-first ordering rule may be relaxable (seen in {where_})"),
                )
            } else {
                let transcript = if transcript.is_some() {
                    "its transcript has no user message"
                } else {
                    "no transcript"
                };
                check(
                    CHECK_NAMES[1],
                    Outcome::Pass,
                    format!(
                        "{}; the prompt after --add-dir was swallowed: no CONTRACT-B on stdout, {transcript}",
                        s.how_it_ended(bound)
                    ),
                )
            }
        }
        (Err(e), _) | (_, Err(e)) => check(CHECK_NAMES[1], Outcome::Fail, e),
    };
    checks.push(b);

    // c, from a's session.
    let runner = crate::runner::current();
    let c = match runner.find_transcript(RUN_ID, &a_session) {
        None => check(
            CHECK_NAMES[2],
            Outcome::Fail,
            format!(
                "no transcript for check a's session {a_session} under {}",
                crate::paths::claude_projects_dir().display()
            ),
        ),
        Some(path) => match runner.usage(RUN_ID, &a_session) {
            Some(u) if u.input_tokens + u.output_tokens + u.cache_read + u.cache_creation > 0 => check(
                CHECK_NAMES[2],
                Outcome::Pass,
                format!(
                    "found {}; {} turn(s), {} in / {} out / {} cache-read / {} cache-write tokens",
                    path.display(),
                    u.turns,
                    u.input_tokens,
                    u.output_tokens,
                    u.cache_read,
                    u.cache_creation
                ),
            ),
            Some(_) => check(
                CHECK_NAMES[2],
                Outcome::Fail,
                format!("found {} but it reads zero tokens", path.display()),
            ),
            None => check(
                CHECK_NAMES[2],
                Outcome::Fail,
                format!("found {} but no usage could be read from it", path.display()),
            ),
        },
    };
    checks.push(c);

    checks.push(check_d(claude, token, bound));
    checks
}

fn check_d(claude: &Path, token: &mut dyn FnMut() -> Result<String, String>, bound: Duration) -> Check {
    let name = CHECK_NAMES[3];
    let prompt = "Reply with the single word CONTRACT-D and nothing else.";
    let run = |token: &str, n: u32| -> Result<Session, String> {
        let cwd = scratch("d")?;
        let home = scratch("d-home")?;
        let config = home.path().join(".claude");
        std::fs::create_dir_all(&config).map_err(|e| format!("couldn't make a scratch config: {e}"))?;
        let id = session_id(n);
        Ok(session(
            claude,
            &[prompt, "--session-id", &id, "--model", "haiku"],
            cwd.path(),
            &[("HOME", home.path()), ("CLAUDE_CONFIG_DIR", &config)],
            Some(token),
            bound,
        ))
    };
    // The control first: a bogus token in a home with no login must not sign in.
    let control = match run("not-a-token", 3) {
        Ok(s) => s,
        Err(e) => return check(name, Outcome::Fail, e),
    };
    let control_signed_in = control.code == Some(0) && control.stdout.contains("CONTRACT-D");
    let real = {
        let mut token = match token() {
            Ok(t) => t,
            Err(why) => return check(name, Outcome::NotRun, format!("not run: {why}")),
        };
        let s = run(&token, 4);
        // Not left lying about in memory longer than it has to be.
        token.clear();
        drop(token);
        match s {
            Ok(s) => s,
            Err(e) => return check(name, Outcome::Fail, e),
        }
    };
    let real_signed_in = real.code == Some(0) && real.stdout.contains("CONTRACT-D");
    let control_text = if control_signed_in {
        "the control with a bogus token signed in too, so the descriptor isn't what signed it in".to_string()
    } else {
        format!("the control with a bogus token didn't sign in ({})", control.how_it_ended(bound))
    };
    let real_text = if real_signed_in {
        "the token on fd 3 signed in (exited 0, replied CONTRACT-D)".to_string()
    } else {
        format!("the token on fd 3 didn't sign in ({}: {})", real.how_it_ended(bound), real.said())
    };
    let outcome = if real_signed_in && !control_signed_in {
        Outcome::Pass
    } else {
        Outcome::Fail
    };
    check(
        name,
        outcome,
        format!("scratch HOME and CLAUDE_CONFIG_DIR; {control_text}; {real_text}"),
    )
}

/// The verdict of a set of checks.
pub fn verdict(checks: &[Check]) -> Outcome {
    if checks.iter().all(|c| c.outcome == Outcome::Pass) {
        Outcome::Pass
    } else if checks.iter().any(|c| c.outcome == Outcome::Fail) {
        Outcome::Fail
    } else {
        Outcome::NotRun
    }
}

/// The token for check d: one lasting ten minutes, through the sandbox's reader (which honours
/// `OTTO_TEST_KEYCHAIN_JSON_FILE`).
pub fn token_for_d() -> Result<String, String> {
    crate::sandbox::token_lasting_to(crate::clock::now() + time::Duration::minutes(10))
}

/// What `otto contract run` did.
pub struct RunReport {
    pub version: String,
    pub checks: Vec<Check>,
    pub result: Outcome,
    pub notified: Option<String>,
}

/// A whole contract run: version, `running` recorded, the checks, then `last` (and `passedOn` on a
/// pass) recorded, and a notification when it didn't pass. A run whose checks couldn't all run (NotRun)
/// notifies that, and records no `last`, so poke starts it again.
pub fn run(claude: &Path, exec: &mut dyn Exec, token: &mut dyn FnMut() -> Result<String, String>) -> RunReport {
    let version = version_with(exec, claude).unwrap_or_else(|| "unknown".to_string());
    let mut state = read_state();
    state.running = Some(Running {
        version: version.clone(),
        pid: std::process::id(),
        started_at: crate::clock::format_iso(crate::clock::now()),
    });
    let _ = write_state(&state);
    let checks = run_checks(claude, token);
    let result = verdict(&checks);
    let mut state = read_state();
    state.running = None;
    if result == Outcome::Pass {
        state.passed_on = Some(version.clone());
    }
    let last = Last {
        version: version.clone(),
        at: crate::clock::format_iso(crate::clock::now()),
        result,
        checks: checks.clone(),
    };
    // NotRun is "couldn't check", not a verdict: `last` is left alone, so the next poke tries again.
    let (title, message) = match result {
        Outcome::Pass => (None, String::new()),
        Outcome::Fail => (Some("claude contract failed"), format!("claude {version}: {} failed. otto contract status", failed_names(&last))),
        Outcome::NotRun => (
            Some("claude contract couldn't run"),
            format!("claude {version}: couldn't run the claude contract check ({}). otto's next poke tries again", not_run_why(&last)),
        ),
    };
    let notified = title.map(|title| {
        let off = std::env::var("OTTO_NOTIFY").is_ok_and(|v| v.trim().eq_ignore_ascii_case("off"));
        if off {
            format!("[not sent: OTTO_NOTIFY=off] {message}")
        } else {
            match crate::notify::send(exec, title, &message) {
                Ok(()) => message,
                Err(e) => format!("could not send ({e}): {message}"),
            }
        }
    });
    if result != Outcome::NotRun {
        state.last = Some(last);
    }
    let _ = write_state(&state);
    RunReport {
        version,
        checks,
        result,
        notified,
    }
}

/// A check's line: `a exits-by-itself: pass — <detail>`.
pub fn check_line(c: &Check) -> String {
    format!("{}: {} — {}", c.name, c.outcome.word(), c.detail)
}

/// The verdict's line.
pub fn verdict_line(version: &str, result: Outcome) -> String {
    match result {
        Outcome::Pass => format!("verdict: claude {version} keeps otto's contract"),
        Outcome::Fail => format!("verdict: claude {version} breaks otto's contract"),
        Outcome::NotRun => format!("verdict: claude {version} not fully checked (a check didn't run)"),
    }
}

/// `otto contract status`, in words. `off`: `OTTO_CONTRACT=off` is in the asker's environment
/// (`switched_off`), said in a last line so that a poke which starts nothing isn't silent about it.
pub fn status_lines(state: &State, off: bool) -> Vec<String> {
    let mut lines = vec![match &state.passed_on {
        Some(v) => format!("last passed on claude {v}"),
        None => "never passed".to_string(),
    }];
    match &state.last {
        Some(last) => {
            lines.push(format!("last run: claude {} at {}: {}", last.version, last.at, last.result.word()));
            lines.extend(last.checks.iter().map(|c| format!("  {}", check_line(c))));
        }
        None => lines.push("no run recorded".to_string()),
    }
    if let Some(r) = &state.running {
        lines.push(format!("running: claude {} since {} (pid {})", r.version, r.started_at, r.pid));
    }
    if off {
        lines.push(format!(
            "{SWITCH_ENV}=off here: a poke with it set starts no check and reads no claude version (otto contract run still runs it)"
        ));
    }
    lines
}

// ---------------------------------------------------------------------------
// The trigger from poke

fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    pid != 0 && (unsafe { libc::kill(pid as i32, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// Whether a `running` record still holds `version` back.
fn still_running(running: &Running, version: &str, now: time::OffsetDateTime) -> bool {
    if running.version != version {
        return false;
    }
    if alive(running.pid) {
        return true;
    }
    let started = crate::clock::parse_iso(&running.started_at).ok();
    started.is_some_and(|s| now - s < time::Duration::minutes(RUNNING_STALE_MINUTES))
}

/// Starts `<otto> contract run --background` detached, in its own session, stdio null. Its pid.
pub fn spawn_background() -> Result<u32, String> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = std::process::Command::new(exe);
    command
        .args(["contract", "run", "--background"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: `setsid` is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command.spawn().map(|c| c.id()).map_err(|e| e.to_string())
}

/// Poke's part, once per pass: read the version and, if the contract hasn't run on it, start a run.
/// `spawn` starts it and returns its pid. A line for poke's report only when it starts (or would).
/// With `OTTO_CONTRACT=off` (`switched_off`) nothing at all: no version read, so no `claude` executed,
/// nothing started, nothing written and nothing said, in a dry run too.
pub fn poke_check(exec: &mut dyn Exec, dry_run: bool, spawn: &mut dyn FnMut() -> Result<u32, String>) -> Option<String> {
    if switched_off() {
        return None;
    }
    let version = version_with(exec, &claude_path(None))?;
    let mut state = read_state();
    if state.passed_on.as_deref() == Some(version.as_str()) || state.last.as_ref().is_some_and(|l| l.version == version) {
        return None;
    }
    let now = crate::clock::now();
    if state.running.as_ref().is_some_and(|r| still_running(r, &version, now)) {
        return None;
    }
    let passed = state.passed_on.clone().unwrap_or_else(|| "none".to_string());
    if dry_run {
        return Some(format!(
            "[dry-run] would run the claude contract for {version} (last passed on {passed})"
        ));
    }
    match spawn() {
        Ok(pid) => {
            state.running = Some(Running {
                version: version.clone(),
                pid,
                started_at: crate::clock::format_iso(now),
            });
            let _ = write_state(&state);
            Some(format!(
                "contract: started the claude contract for {version} (last passed on {passed})"
            ))
        }
        Err(e) => Some(format!("contract: couldn't start the claude contract for {version}: {e}")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::exec::{fake::FakeExec, Output};

    /// A stand-in `claude`: a shell script that keeps the contract, or breaks exactly the clause
    /// `bad` names (`a`, `b`, `c` or `d`). It never talks to anything.
    const STAND_IN: &str = r#"#!/bin/sh
BAD=__BAD__
if [ "$1" = "--version" ]; then echo "9.9.9 (Claude Code)"; exit 0; fi
prompt=""; session=""; adddir=""
case "$1" in -*) ;; *) prompt="$1"; shift ;; esac
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) session="$2"; shift 2 ;;
    --model) shift 2 ;;
    --add-dir) adddir=1; shift
      while [ $# -gt 0 ]; do case "$1" in -*) break ;; *) [ "$BAD" = b ] && prompt="$1"; shift ;; esac; done ;;
    *) shift ;;
  esac
done
if [ -n "$CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR" ]; then
  tok=$(cat <&3)
  if [ "$tok" != tok ] && [ "$BAD" != d ]; then echo "Invalid API key"; exit 1; fi
fi
[ -z "$prompt" ] && exit 0
word=$(printf '%s' "$prompt" | sed -n 's/.*\(CONTRACT-[A-Z]\).*/\1/p')
dir="$OTTO_CLAUDE_PROJECTS_DIR/-x"
[ "$BAD" = c ] && dir="$OTTO_CLAUDE_PROJECTS_DIR/../elsewhere/-x"
mkdir -p "$dir"
printf '{"type":"user","message":{"role":"user","content":"%s"}}\n' "$prompt" > "$dir/$session.jsonl"
printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}],"usage":{"input_tokens":10,"output_tokens":2,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}\n' "$word" >> "$dir/$session.jsonl"
if [ "$BAD" = a ] && [ -z "$CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR" ] && [ -z "$adddir" ]; then sleep 30; fi
echo "$word"
"#;

    /// Writes the stand-in into `dir`, breaking `bad` ("none" for the good one).
    pub(crate) fn stand_in(dir: &Path, bad: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(format!("claude-{bad}"));
        std::fs::write(&path, STAND_IN.replace("__BAD__", bad)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn with_bound<T>(f: impl FnOnce() -> T) -> T {
        std::env::set_var("OTTO_CONTRACT_BOUND_SECS", "3");
        let out = f();
        std::env::remove_var("OTTO_CONTRACT_BOUND_SECS");
        out
    }

    fn outcomes(checks: &[Check]) -> Vec<Outcome> {
        checks.iter().map(|c| c.outcome).collect()
    }

    fn tok() -> Result<String, String> {
        Ok("tok".to_string())
    }

    #[test]
    fn a_claude_that_keeps_the_contract_passes_all_four() {
        let home = crate::paths::test_support::TempHome::new();
        let claude = stand_in(home.path(), "none");
        let checks = with_bound(|| run_checks(&claude, &mut tok));
        assert_eq!(outcomes(&checks), vec![Outcome::Pass; 4], "{checks:#?}");
        assert_eq!(checks.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), CHECK_NAMES);
        assert_eq!(verdict(&checks), Outcome::Pass);
        assert!(checks[2].detail.contains("10 in / 2 out"), "{}", checks[2].detail);
        assert!(checks.iter().all(|c| !c.detail.contains("tok ") && !c.detail.ends_with("tok")));
    }

    /// Each stand-in breaks one clause, and exactly that check fails, by name.
    #[test]
    fn each_broken_clause_fails_its_own_check_and_only_it() {
        let home = crate::paths::test_support::TempHome::new();
        for (i, bad) in ["a", "b", "c", "d"].iter().enumerate() {
            let claude = stand_in(home.path(), bad);
            let checks = with_bound(|| run_checks(&claude, &mut tok));
            for (j, c) in checks.iter().enumerate() {
                let want = if i == j { Outcome::Fail } else { Outcome::Pass };
                assert_eq!(c.outcome, want, "stand-in {bad}: {}", check_line(c));
            }
            assert_eq!(checks[i].name, CHECK_NAMES[i]);
            assert_eq!(verdict(&checks), Outcome::Fail);
        }
    }

    #[test]
    fn the_failures_say_what_they_mean() {
        let home = crate::paths::test_support::TempHome::new();
        let a = with_bound(|| run_checks(&stand_in(home.path(), "a"), &mut tok));
        assert!(a[0].detail.contains("still running after 3s, killed"), "{}", a[0].detail);
        let b = with_bound(|| run_checks(&stand_in(home.path(), "b"), &mut tok));
        assert!(
            b[1].detail.contains("the prompt-first ordering rule may be relaxable"),
            "{}",
            b[1].detail
        );
        let c = with_bound(|| run_checks(&stand_in(home.path(), "c"), &mut tok));
        assert!(c[2].detail.starts_with("no transcript for check a's session"), "{}", c[2].detail);
        let d = with_bound(|| run_checks(&stand_in(home.path(), "d"), &mut tok));
        assert!(
            d[3].detail.contains("the control with a bogus token signed in too"),
            "{}",
            d[3].detail
        );
    }

    #[test]
    fn no_token_is_not_run_and_not_a_pass() {
        let home = crate::paths::test_support::TempHome::new();
        let claude = stand_in(home.path(), "none");
        let checks = with_bound(|| run_checks(&claude, &mut || Err("no sign-in for claude in the Keychain".to_string())));
        assert_eq!(checks[3].outcome, Outcome::NotRun);
        assert_eq!(checks[3].detail, "not run: no sign-in for claude in the Keychain");
        assert_eq!(verdict(&checks), Outcome::NotRun);
    }

    /// The token comes from the sandbox's reader, here its test stand-in for the Keychain.
    #[test]
    fn check_d_takes_the_token_the_sandbox_reads() {
        let home = crate::paths::test_support::TempHome::new();
        let keychain = home.path().join("keychain.json");
        std::fs::write(&keychain, r#"{"claudeAiOauth":{"accessToken":"tok","expiresAt":4102444800000}}"#).unwrap();
        std::env::set_var("OTTO_TEST_KEYCHAIN_JSON_FILE", &keychain);
        let claude = stand_in(home.path(), "none");
        let checks = with_bound(|| run_checks(&claude, &mut token_for_d));
        std::env::remove_var("OTTO_TEST_KEYCHAIN_JSON_FILE");
        assert_eq!(checks[3].outcome, Outcome::Pass, "{}", checks[3].detail);
    }

    /// R52: check d hands the person's Keychain token to the claude it runs, so outside the tests' stand-in
    /// Keychain neither `--claude` nor `OTTO_CONTRACT_CLAUDE` picks it: only `claude` on PATH is executed.
    #[test]
    fn the_persons_token_goes_only_to_the_claude_on_path() {
        let home = crate::paths::test_support::TempHome::new();
        let elsewhere = home.path().join("x");
        let prev = std::env::var_os("OTTO_TEST_KEYCHAIN_JSON_FILE");
        std::env::remove_var("OTTO_TEST_KEYCHAIN_JSON_FILE");
        std::env::set_var("OTTO_CONTRACT_CLAUDE", &elsewhere);
        let asked = claude_path(Some(Path::new("./x")));
        let from_env = claude_path(None);
        let mut exec = version_exec();
        version_with(&mut exec, &asked);
        let ran = exec.calls.borrow()[0][0].clone();
        // With the stand-in Keychain (tests only), the override is honoured.
        let keychain = home.path().join("keychain.json");
        std::env::set_var("OTTO_TEST_KEYCHAIN_JSON_FILE", &keychain);
        let in_tests = (claude_path(Some(Path::new("./x"))), claude_path(None));
        std::env::remove_var("OTTO_CONTRACT_CLAUDE");
        match prev {
            Some(v) => std::env::set_var("OTTO_TEST_KEYCHAIN_JSON_FILE", v),
            None => std::env::remove_var("OTTO_TEST_KEYCHAIN_JSON_FILE"),
        }
        assert_eq!(asked, PathBuf::from("claude"), "--claude ./x is ignored with the real token");
        assert_eq!(from_env, PathBuf::from("claude"), "so is OTTO_CONTRACT_CLAUDE");
        assert_eq!(ran, "claude", "and the claude executed is the one on PATH");
        assert_eq!(in_tests, (PathBuf::from("./x"), elsewhere));
    }

    /// R52: a run whose check couldn't run (here, no sign-in for d) says so, leaves `last` unset, and the next
    /// poke starts it again — not "failed", and not held back until the next claude release.
    #[test]
    fn a_check_that_could_not_run_is_retried_at_the_next_poke() {
        let home = crate::paths::test_support::TempHome::new();
        std::env::set_var("OTTO_NOTIFY", "off");
        let mut exec = crate::exec::RealExec;
        let mut no_token = || Err("no sign-in for claude in the Keychain".to_string());
        let report = with_bound(|| run(&stand_in(home.path(), "none"), &mut exec, &mut no_token));
        std::env::remove_var("OTTO_NOTIFY");
        assert_eq!(report.result, Outcome::NotRun);
        let notified = report.notified.unwrap();
        assert!(
            notified.contains("couldn't run the claude contract check (d token-descriptor-sign-in: no sign-in for claude in the Keychain)"),
            "{notified}"
        );
        assert!(!notified.contains("failed"), "{notified}");
        let state = read_state();
        assert!(state.last.is_none(), "no verdict is recorded for the version: {state:?}");
        assert!(state.running.is_none());
        assert_eq!(broken_line(&state, Some("9.9.9 (Claude Code)")), None, "nor is claude said to break the contract");
        let mut spawned = 0;
        let line = poke_check(&mut version_exec(), false, &mut || {
            spawned += 1;
            Ok(std::process::id())
        });
        assert!(line.is_some_and(|l| l.starts_with("contract: started the claude contract for 9.9.9")));
        assert_eq!(spawned, 1, "the next poke starts it again");
    }

    #[test]
    fn a_run_records_its_result_and_a_pass_records_the_version() {
        let home = crate::paths::test_support::TempHome::new();
        std::env::set_var("OTTO_NOTIFY", "off");
        let mut exec = crate::exec::RealExec;
        let report = with_bound(|| run(&stand_in(home.path(), "c"), &mut exec, &mut tok));
        assert_eq!(report.result, Outcome::Fail);
        assert!(report
            .notified
            .as_deref()
            .unwrap()
            .contains("claude 9.9.9 (Claude Code): c transcript-path-format failed"));
        let state = read_state();
        assert_eq!(state.passed_on, None);
        assert!(state.running.is_none());
        assert_eq!(
            broken_line(&state, Some("9.9.9 (Claude Code)")).unwrap(),
            "claude 9.9.9 (Claude Code) breaks otto's contract: c transcript-path-format failed (otto contract status)"
        );
        assert_eq!(
            broken_line(&state, Some("10.0.0 (Claude Code)")),
            None,
            "a different claude is installed now"
        );

        let report = with_bound(|| run(&stand_in(home.path(), "none"), &mut exec, &mut tok));
        std::env::remove_var("OTTO_NOTIFY");
        assert_eq!(report.result, Outcome::Pass);
        assert!(report.notified.is_none());
        let state = read_state();
        assert_eq!(state.passed_on.as_deref(), Some("9.9.9 (Claude Code)"));
        assert_eq!(broken_line(&state, Some("9.9.9 (Claude Code)")), None, "a pass clears it");
        let text = std::fs::read_to_string(crate::paths::contract_path()).unwrap();
        assert!(text.contains("\"passedOn\"") && text.contains("\"result\": \"pass\""), "{text}");
    }

    #[test]
    fn a_failed_run_notifies_through_the_platform() {
        let home = crate::paths::test_support::TempHome::new();
        let mut exec = FakeExec::new();
        exec.queue(Output {
            code: 0,
            stdout: "9.9.9 (Claude Code)\n".into(),
            ..Default::default()
        });
        let prev = std::env::var_os("OTTO_NOTIFY");
        std::env::remove_var("OTTO_NOTIFY");
        let report = with_bound(|| run(&stand_in(home.path(), "b"), &mut exec, &mut tok));
        if let Some(v) = prev {
            std::env::set_var("OTTO_NOTIFY", v);
        }
        assert_eq!(report.result, Outcome::Fail);
        let sent = exec.last_call().join(" ");
        assert!(
            sent.contains("claude contract failed") && sent.contains("b variadic-swallows-prompt failed"),
            "{sent}"
        );
    }

    /// A claude that answers `--version`. The switch goes too: these tests are about the trigger, and
    /// the suite may be run from a shell that has `OTTO_CONTRACT=off` (each holds the `TempHome` lock).
    fn version_exec() -> FakeExec {
        std::env::remove_var(SWITCH_ENV);
        let mut exec = FakeExec::new();
        for _ in 0..4 {
            exec.queue(Output {
                code: 0,
                stdout: "9.9.9 (Claude Code)\n".into(),
                ..Default::default()
            });
        }
        exec
    }

    #[test]
    fn poke_starts_the_contract_once_per_new_version() {
        let _home = crate::paths::test_support::TempHome::new();
        write_state(&State {
            passed_on: Some("9.9.8 (Claude Code)".into()),
            ..Default::default()
        })
        .unwrap();
        let mut exec = version_exec();
        let mut spawned = 0;
        let mut spawn = || {
            spawned += 1;
            Ok(std::process::id())
        };
        let line = poke_check(&mut exec, false, &mut spawn).expect("a new version starts it");
        assert_eq!(
            line,
            "contract: started the claude contract for 9.9.9 (Claude Code) (last passed on 9.9.8 (Claude Code))"
        );
        assert_eq!(
            poke_check(&mut exec, false, &mut spawn),
            None,
            "it is still running: a second pass leaves it"
        );
        assert_eq!(spawned, 1);
        assert_eq!(exec.calls.borrow()[0][1], "--version");
    }

    #[test]
    fn poke_leaves_a_version_it_already_ran_on() {
        let _home = crate::paths::test_support::TempHome::new();
        let mut never = || -> Result<u32, String> { panic!("must not start") };
        write_state(&State {
            passed_on: Some("9.9.9 (Claude Code)".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(poke_check(&mut version_exec(), false, &mut never), None);
        let failed = Last {
            version: "9.9.9 (Claude Code)".into(),
            at: "x".into(),
            result: Outcome::Fail,
            checks: vec![],
        };
        write_state(&State {
            passed_on: Some("9.9.8".into()),
            last: Some(failed),
            running: None,
        })
        .unwrap();
        assert_eq!(
            poke_check(&mut version_exec(), false, &mut never),
            None,
            "a failed version isn't rerun every poke"
        );
        // No version to be had: nothing, and nothing said.
        let mut silent = FakeExec::new();
        silent.queue(Output {
            code: 127,
            ..Default::default()
        });
        write_state(&State::default()).unwrap();
        assert_eq!(poke_check(&mut silent, false, &mut never), None);
    }

    #[test]
    fn a_dead_stale_running_record_no_longer_holds_it_back() {
        let _home = crate::paths::test_support::TempHome::new();
        let mut gone = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        gone.wait().unwrap();
        let old = crate::clock::format_iso(crate::clock::now() - time::Duration::minutes(20));
        let running = Running {
            version: "9.9.9 (Claude Code)".into(),
            pid: gone.id(),
            started_at: old,
        };
        write_state(&State {
            running: Some(running),
            ..Default::default()
        })
        .unwrap();
        let mut spawned = 0;
        assert!(poke_check(&mut version_exec(), false, &mut || {
            spawned += 1;
            Ok(1)
        })
        .is_some());
        assert_eq!(spawned, 1);
    }

    #[test]
    fn a_dry_run_says_it_would_and_starts_nothing() {
        let _home = crate::paths::test_support::TempHome::new();
        let mut never = || -> Result<u32, String> { panic!("a dry run starts nothing") };
        let line = poke_check(&mut version_exec(), true, &mut never).unwrap();
        assert_eq!(
            line,
            "[dry-run] would run the claude contract for 9.9.9 (Claude Code) (last passed on none)"
        );
        assert_eq!(read_state(), State::default(), "and records nothing");
    }

    /// `OTTO_CONTRACT=off`: poke's part does nothing at all. No version is asked for (so nothing named
    /// `claude` is executed), nothing is started, `contract.json` isn't written and nothing is said, in
    /// a dry run too; and without it the same home starts the check.
    #[test]
    fn switched_off_poke_reads_no_version_and_starts_nothing() {
        let _home = crate::paths::test_support::TempHome::new();
        let mut never = || -> Result<u32, String> { panic!("OTTO_CONTRACT=off starts nothing") };
        for value in ["off", " OFF\n", "Off"] {
            for dry_run in [false, true] {
                let mut exec = version_exec();
                std::env::set_var(SWITCH_ENV, value);
                let line = poke_check(&mut exec, dry_run, &mut never);
                std::env::remove_var(SWITCH_ENV);
                assert_eq!(line, None, "{value:?} dry_run={dry_run}: nothing is said");
                assert!(exec.calls.borrow().is_empty(), "{value:?} dry_run={dry_run}: asked {:?}", exec.calls.borrow());
                assert!(!crate::paths::contract_path().exists(), "{value:?} dry_run={dry_run}: contract.json was written");
            }
        }
        // Anything but `off` leaves the trigger as it is.
        for value in ["", "on", "0", "offf"] {
            let mut exec = version_exec();
            std::env::set_var(SWITCH_ENV, value);
            let line = poke_check(&mut exec, true, &mut never);
            std::env::remove_var(SWITCH_ENV);
            assert!(line.is_some_and(|l| l.starts_with("[dry-run] would run the claude contract for 9.9.9")), "{value:?}");
            assert_eq!(exec.calls.borrow().len(), 1, "{value:?}: the version is read");
        }
    }

    /// It only switches poke's start off: which claude is run, and that a run by hand is the person's,
    /// are as they were with it set.
    #[test]
    fn the_switch_changes_neither_the_claude_nor_who_may_run_it() {
        let _home = crate::paths::test_support::TempHome::new();
        let prev = std::env::var_os("OTTO_TEST_KEYCHAIN_JSON_FILE");
        std::env::remove_var("OTTO_TEST_KEYCHAIN_JSON_FILE");
        let without = (claude_path(None), claude_path(Some(Path::new("./x"))));
        std::env::set_var(SWITCH_ENV, "off");
        let with = (claude_path(None), claude_path(Some(Path::new("./x"))));
        std::env::remove_var(SWITCH_ENV);
        if let Some(v) = prev {
            std::env::set_var("OTTO_TEST_KEYCHAIN_JSON_FILE", v);
        }
        assert_eq!(with, without);
        assert_eq!(with, (PathBuf::from("claude"), PathBuf::from("claude")));
    }

    #[test]
    fn status_says_when_the_switch_is_off_and_only_then() {
        let state = State {
            passed_on: Some("9.9.9 (Claude Code)".into()),
            ..Default::default()
        };
        let plain = status_lines(&state, false);
        assert_eq!(plain, vec!["last passed on claude 9.9.9 (Claude Code)".to_string(), "no run recorded".to_string()]);
        let off = status_lines(&state, true);
        assert_eq!(off[..2], plain[..]);
        assert_eq!(off.len(), 3);
        assert_eq!(
            off[2],
            "OTTO_CONTRACT=off here: a poke with it set starts no check and reads no claude version (otto contract run still runs it)"
        );
    }
}
