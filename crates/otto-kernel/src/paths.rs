//! Where otto's durable runtime data lives, independent of wherever the otto binary or
//! its source checkout happen to sit.
//!
//! `$OTTO_HOME` if set, else `~/.otto`:
//!
//! ```text
//! ~/.otto/
//!   runs/<run-id>/...          run state — unchanged internal shape
//!   runs/.locks/repo-*.json    per-repo locks — run-adjacent, as today
//!   archive/<run-id>/          a deleted run's directory, kept (`otto delete --data keep`)
//!   deleting/<run-id>-<secs>/  a deleted run on its way out (`otto delete`); empty but for a failure
//!   locks/poke.lock            the reviver's whole-pass advisory lock (not run state)
//!   logs/poke.log              the reviver's launchd stdout/stderr; rolled at 1MB, to poke.log.1 to .3
//!   logs/serve.log             the web service's launchd stdout/stderr; every line stamped
//! ```

use crate::error::OttoError;
use std::path::{Path, PathBuf};

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn expand_home(path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => home_dir().join(rest),
        Err(_) => path.to_path_buf(),
    }
}

pub fn otto_home() -> PathBuf {
    match std::env::var_os("OTTO_HOME") {
        Some(value) if !value.is_empty() => expand_home(Path::new(&value)),
        _ => home_dir().join(".otto"),
    }
}

/// The claude contract's state, `$OTTO_HOME/contract.json` (`contract`): outside runs/ and config.json.
pub fn contract_path() -> PathBuf {
    otto_home().join("contract.json")
}

pub fn runs_dir() -> PathBuf {
    otto_home().join("runs")
}

/// Where Claude Code keeps its session transcripts: `~/.claude/projects/<cwd-slug>/<session-id>.jsonl`.
///
/// This is *not* under `$OTTO_HOME` — it belongs to claude, and otto only reads it. It is here
/// because a wake's token usage is now read from the transcript rather than from a JSON result
/// document on stdout (see `wake::transcript`), so the path is part of how a wake is measured.
///
/// Overridable via `$OTTO_CLAUDE_PROJECTS_DIR`, used only by tests, so they never read or write
/// the real user's transcripts. Same shape as `skills_dir`'s override.
pub fn claude_projects_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("OTTO_CLAUDE_PROJECTS_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    home_dir().join(".claude").join("projects")
}

/// A sandboxed run's own Claude config folder, `$OTTO_HOME/sandbox/claude/<id>`: where its wakes'
/// claude keeps transcripts, shell snapshots and the rest once it starts with `CLAUDE_CONFIG_DIR`
/// set there, so nothing a wake writes lands in the person's `~/.claude`. `id` is a resolved run id.
pub fn run_claude_dir(id: &str) -> PathBuf {
    otto_home().join("sandbox/claude").join(id)
}

/// A specific run's directory. Errors (exit code 3) if it does not exist — mirrors
/// `bin/otto-state`'s `run_dir()`. Resolves `run_id` first (see `resolve_run_id`), so every
/// caller of this — `transaction`, `read_run`, `WakeLock::acquire`, `LockLiveness::probe` — takes
/// a unique prefix or a bare slug too, not just a full id.
pub fn run_dir(run_id: &str) -> Result<PathBuf, OttoError> {
    let resolved = resolve_run_id(run_id)?;
    Ok(runs_dir().join(resolved))
}

/// Every run directory under `runs/` that has a `run.json`, by name only — no parsing, unlike
/// `state::read_all_runs`. All `resolve_run_id` needs is the set of ids that exist.
pub fn all_run_ids() -> Vec<String> {
    let root = runs_dir();
    let mut ids = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.join("run.json").is_file() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    ids.push(name.to_string());
                }
            }
        }
    }
    ids.sort();
    ids
}

/// The slug half of an id shaped `YYYY-MM-DD-<slug>` (what `init_run` generates by default), or
/// the whole id if it isn't shaped that way (an explicit `--id` can be anything).
pub fn slug_of(id: &str) -> &str {
    let parts: Vec<&str> = id.splitn(4, '-').collect();
    let is_date = parts.len() == 4
        && parts[0].len() == 4
        && parts[1].len() == 2
        && parts[2].len() == 2
        && parts[..3].iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    if is_date {
        parts[3]
    } else {
        id
    }
}

/// Does a person-typed `input` name this run by prefix? The one rule `resolve_run_id` and
/// `short_id_among` share, so that what one prints the other accepts. A number is never a prefix
/// of anything: `1` must not also mean runs 10 through 19.
fn names(id: &str, input: &str) -> bool {
    !is_number(input) && !is_number(id) && (id.starts_with(input) || slug_of(id).starts_with(input))
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// The file that remembers the highest run number ever handed out, so a number is never reused
/// after its run is removed: gate files, the journal and old notifications all carry the id, and
/// a new run answering to it would make every one of them point at the wrong thing.
fn next_id_path() -> PathBuf {
    runs_dir().join(".last-id")
}

/// Record `n` as issued, under `runs/.last-id.lock` and only if it is larger than what is there, so
/// `.last-id` never goes backwards and never reissues a number a deleted run had. A leaf lock in
/// the order documented on `state::Flock`.
fn raise_issued_run_number(n: u64) -> Result<(), OttoError> {
    let _flock = crate::state::Flock::acquire(&runs_dir().join(".last-id.lock"))?;
    if n > issued_run_number() {
        crate::state::write_atomic(&next_id_path(), &n.to_string())?;
    }
    Ok(())
}

fn issued_run_number() -> u64 {
    std::fs::read_to_string(next_id_path()).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0)
}

/// The number the next run would get, without claiming it — `otto run --dry-run`'s answer.
pub fn peek_next_run_id() -> u64 {
    let issued = issued_run_number();
    let existing = all_run_ids().iter().filter_map(|id| id.parse::<u64>().ok()).max().unwrap_or(0);
    issued.max(existing) + 1
}

/// Claim the next run number by creating its directory. `create_dir` failing on a directory
/// that exists is the lock: two runs started at once both try 7, one gets it, the other moves on
/// to 8. Returns the id and the (empty) directory, now the caller's to fill.
pub fn claim_next_run_id() -> Result<(String, PathBuf), OttoError> {
    std::fs::create_dir_all(runs_dir())?;
    let mut n = peek_next_run_id();
    for _ in 0..1000 {
        let path = runs_dir().join(n.to_string());
        match std::fs::create_dir(&path) {
            Ok(()) => {
                let _ = raise_issued_run_number(n);
                return Ok((n.to_string(), path));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e.into()),
        }
    }
    Err(OttoError::conflict(format!("could not claim a run number near {n} after 1000 tries")))
}

/// Keep a run's number from being handed out again once its directory is gone. Only needed for a
/// number `.last-id` doesn't already cover: one given before it was kept.
pub fn retire_run_number(id: &str) -> Result<(), OttoError> {
    match id.parse::<u64>() {
        Ok(n) => raise_issued_run_number(n),
        Err(_) => Ok(()),
    }
}

/// How a person can refer to one run, read from its `run.json`.
#[derive(Debug, Clone)]
pub struct RunNaming {
    pub id: String,
    /// Its `name`, or — for a run from before names, or one whose `run.json` can't be read — the
    /// slug of its id.
    pub name: String,
    /// The `<date>-<slug>` id it had before `otto renumber`, which still names it exactly.
    pub former_id: Option<String>,
}

pub fn run_naming(id: &str) -> RunNaming {
    let json = crate::state::links::read_to_string(runs_dir().join(id).join("run.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let field = |key: &str| {
        json.as_ref().and_then(|v| v.get(key)).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string)
    };
    RunNaming {
        id: id.to_string(),
        name: field("name").unwrap_or_else(|| slug_of(id).to_string()),
        former_id: field("formerId"),
    }
}

/// Every run's id with its name. One `run.json` read per run — the scale this is for is a
/// handful of runs, not thousands.
pub fn all_run_names() -> Vec<RunNaming> {
    all_run_ids().iter().map(|id| run_naming(id)).collect()
}

/// A name a person can type: the slug of `text`, which must not be a bare number (it would be
/// read as a run id). Refuses rather than rewriting, so the name a person gave is the name they
/// get, or they hear why not.
pub fn valid_name(text: &str) -> Result<String, OttoError> {
    let name = crate::clock::slugify(text, "");
    if name.is_empty() {
        return Err(OttoError::usage(format!("{text:?} is not a usable name — use letters, digits and hyphens")));
    }
    if is_number(&name) {
        return Err(OttoError::usage(format!("a name can't be just a number ({name}) — numbers are run ids")));
    }
    Ok(name)
}

/// The id of the run already called `name`, other than `except`.
pub fn run_named(name: &str, except: Option<&str>) -> Option<String> {
    all_run_names().into_iter().find(|r| r.name == name && Some(r.id.as_str()) != except).map(|r| r.id)
}

/// `base`, or `base-2`, `base-3`… — the first no run is called yet.
pub fn unique_name(base: &str) -> String {
    let taken: Vec<String> = all_run_names().into_iter().map(|r| r.name).collect();
    let mut name = base.to_string();
    let mut n = 2;
    while taken.contains(&name) {
        name = format!("{base}-{n}");
        n += 1;
    }
    name
}

/// A name from free text: its first three words, slugged — enough to tell runs apart without
/// becoming the sentence-long ids that numbering replaced. `None` if nothing usable is left.
pub fn name_from(text: &str) -> Option<String> {
    let words = crate::clock::slugify(text, "").split('-').take(3).collect::<Vec<_>>().join("-");
    valid_name(&words).ok()
}

/// `label` for a run on disk, reading its name.
pub fn label_of(id: &str) -> String {
    label(id, &run_naming(id).name)
}

/// How a run reads to a person: `#7 legenda`. For a run whose id is not a number (one from
/// before numbering, or an explicit `--id`), the id itself stands in for the number.
pub fn label(id: &str, name: &str) -> String {
    if is_number(id) {
        format!("#{id} {name}")
    } else if slug_of(id) == name {
        id.to_string()
    } else {
        format!("{id} {name}")
    }
}

/// The shortest thing a person can type for `id` that `resolve_run_id` will bring back to it,
/// given `all_ids` (every run that exists): the shortest unique prefix of the slug, extended to
/// the end of its word so it reads as a name rather than a letter — `verify`, not `v`. Two runs
/// whose slugs share a first word get `verify-a` and `verify-b`. Falls back to the full id when
/// nothing shorter is unique.
///
/// Only as durable as the set of runs: right for a command printed to a terminal to be pasted
/// back now, wrong for anything written to disk, where a run created tomorrow could make it
/// ambiguous. Gate files and the journal always carry the full id.
pub fn short_id_among(id: &str, all_ids: &[String]) -> String {
    // A number is already as short and as unambiguous as anything could be.
    if is_number(id) {
        return id.to_string();
    }
    let slug = slug_of(id);
    let ends = slug.char_indices().map(|(i, _)| i).skip(1).chain(std::iter::once(slug.len()));
    for end in ends {
        let candidate = &slug[..end];
        let mut matching = all_ids.iter().filter(|other| names(other, candidate));
        if let (Some(only), None) = (matching.next(), matching.next()) {
            if only != id {
                continue;
            }
            let word_end = slug[end..].find('-').map(|i| end + i).unwrap_or(slug.len());
            return slug[..word_end].to_string();
        }
    }
    id.to_string()
}

/// `short_id_among` against the runs that exist right now. One directory scan; a caller printing
/// many ids at once (`otto ls`) should read `all_run_ids` once and use `short_id_among`.
pub fn short_id(id: &str) -> String {
    short_id_among(id, &all_run_ids())
}

/// Resolve a person-typed id to the real one, in order: the run number (`7` or `#7`) or any exact
/// id; the run's exact name; a unique prefix of a name; and, for runs from before numbering, a
/// unique prefix of the old `<date>-<slug>` id or of its slug. A number only ever matches
/// exactly — `1` never means run 12.
pub fn resolve_run_id(input: &str) -> Result<String, OttoError> {
    let input = input.strip_prefix('#').filter(|rest| is_number(rest)).unwrap_or(input);
    // An id is one directory name. Anything that could step out of `runs/` names no run — which
    // matters most for the web server, where the id arrives in a URL.
    if input.is_empty() || input.contains('/') || input.contains('\\') || input.starts_with('.') {
        return Err(OttoError::not_found(format!("no such run: {input}")));
    }
    // Exact match is the common case — every internal caller (poke, a wake resuming itself)
    // already has the canonical id — so it costs nothing: no directory scan at all.
    if runs_dir().join(input).is_dir() {
        return Ok(input.to_string());
    }
    let not_found = || OttoError::not_found(format!("no such run: {input} (looked in {})", runs_dir().display()));
    if is_number(input) {
        return Err(not_found());
    }
    let runs = all_run_names();
    let exact = |r: &&RunNaming| r.name == input || r.former_id.as_deref() == Some(input);
    if let Some(run) = runs.iter().find(exact) {
        return Ok(run.id.clone());
    }
    let candidates: Vec<&RunNaming> = runs
        .iter()
        .filter(|r| r.name.starts_with(input) || names(&r.id, input) || r.former_id.as_deref().is_some_and(|f| names(f, input)))
        .collect();
    match candidates.as_slice() {
        [] => Err(not_found()),
        [run] => Ok(run.id.clone()),
        several => {
            let labels: Vec<String> = several.iter().map(|r| label(&r.id, &r.name)).collect();
            Err(OttoError::usage(format!(
                "\"{input}\" matches {} runs: {} — use more of the name, or the number",
                labels.len(),
                labels.join(", ")
            )))
        }
    }
}

/// Per-repo lock namespace. Created on demand.
pub fn repo_locks_dir() -> Result<PathBuf, OttoError> {
    let path = runs_dir().join(".locks");
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

/// otto's own non-run-state directory for cross-pass coordination (the reviver's advisory
/// lock) and logs. Created on demand.
fn otto_locks_dir() -> Result<PathBuf, OttoError> {
    let path = otto_home().join("locks");
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

pub fn poke_lock_path() -> Result<PathBuf, OttoError> {
    Ok(otto_locks_dir()?.join("poke.lock"))
}

/// Where `otto delete` moves a run's directory before removing it: out of `runs/` in one rename,
/// so nothing that lists or resolves runs ever sees one half gone. Created on demand.
pub fn deleting_dir() -> Result<PathBuf, OttoError> {
    let path = otto_home().join("deleting");
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

/// Where a deleted run's directory goes when its data is kept: out of `runs/`, so nothing lists,
/// resolves or wakes it, until `otto cleanup` removes it. Created on demand.
pub fn archive_dir() -> Result<PathBuf, OttoError> {
    let path = otto_home().join("archive");
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

/// A free place in `archive/` for `id`: `archive/<id>`, or `<id>-2`, `<id>-3`… when a run that
/// had the same id was kept before. A number is never reused, but an id given by hand can be.
pub fn archive_path(id: &str) -> Result<PathBuf, OttoError> {
    let dir = archive_dir()?;
    let mut path = dir.join(id);
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{id}-{n}"));
        n += 1;
    }
    Ok(path)
}

/// `path` as a person names it under `$OTTO_HOME` — `archive/7` — or whole, if it isn't under it.
pub fn under_home(path: &Path) -> String {
    path.strip_prefix(otto_home()).unwrap_or(path).display().to_string()
}

fn logs_dir() -> Result<PathBuf, OttoError> {
    let path = otto_home().join("logs");
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

pub fn poke_log_path() -> Result<PathBuf, OttoError> {
    Ok(logs_dir()?.join("poke.log"))
}

/// Where the launchd web service (`otto service start`) writes `otto serve`'s output.
pub fn serve_log_path() -> Result<PathBuf, OttoError> {
    Ok(logs_dir()?.join("serve.log"))
}

/// The real, canonical path to the binary currently executing — what `otto start` embeds
/// in the generated launchd plist so it invokes the actual installed binary regardless of
/// how it was launched.
pub fn current_exe() -> Result<PathBuf, OttoError> {
    let exe = std::env::current_exe()
        .map_err(|e| OttoError::usage(format!("cannot find the running otto binary: {e}")))?;
    exe.canonicalize()
        .map_err(|e| OttoError::usage(format!("cannot resolve {}: {e}", exe.display())))
}

/// `$OTTO_HOME/serve`: a `<pid>.port` for each `otto serve` while it runs, written once it listens.
pub fn serve_ports_dir() -> std::path::PathBuf {
    otto_home().join("serve")
}

/// The `PATH` every launchd job of otto's runs under — and so poke, and every check script poke
/// runs, whoever started the pass.
pub fn path_env() -> String {
    let local_bin = home_dir().join(".local").join("bin");
    format!("/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:{}", local_bin.display())
}

pub const DEFAULT_PORT: u16 = 7878;

/// `~/.claude/skills`, overridable via `$OTTO_CLAUDE_SKILLS_DIR` — used only by tests, so
/// they never touch the real user's skill directory.
pub fn skills_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("OTTO_CLAUDE_SKILLS_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    home_dir().join(".claude").join("skills")
}

/// Every file a skill invoked by name could be, in the order claude finds them: the user's own
/// skills, then the working directory's, then a command of that name in either. Empty for a
/// plugin's skill (`plugin:skill`), which lives wherever its plugin was installed — not otto's to
/// look for, so not otto's to refuse.
pub fn skill_places(name: &str, workdir: Option<&Path>) -> Vec<PathBuf> {
    if name.contains(':') {
        return Vec::new();
    }
    let user_skills = skills_dir();
    let user = user_skills.parent().map(Path::to_path_buf).unwrap_or_else(|| user_skills.clone());
    let project = workdir.map(|w| w.join(".claude"));
    let mut places = vec![user_skills.join(name).join("SKILL.md")];
    places.extend(project.iter().map(|p| p.join("skills").join(name).join("SKILL.md")));
    places.extend(std::iter::once(&user).chain(project.iter()).map(|c| c.join("commands").join(format!("{name}.md"))));
    places
}

/// The label of `otto serve`'s launchd job (`otto service`), whose plist says the port it is on.
pub const SERVE_SERVICE_LABEL: &str = "com.joshuahill.otto-serve";

/// `~/Library/LaunchAgents/<label>.plist`: where launchd's job `label` is installed.
pub fn launch_agent_plist(label: &str) -> PathBuf {
    home_dir().join("Library").join("LaunchAgents").join(format!("{label}.plist"))
}

/// The port the installed service was told to listen on, read back from its own plist —
/// `--port` is the only argument that follows a `<string>--port</string>`.
pub fn service_port(plist: &str) -> Option<u16> {
    let after = plist.split("<string>--port</string>").nth(1)?;
    let value = after.split("<string>").nth(1)?.split("</string>").next()?;
    value.trim().parse().ok()
}

/// The ports otto's web page is on or would be on, which a sandbox closes: the default, the
/// installed service's own if that's another, and every `otto serve` running now.
pub fn web_ports() -> Vec<u16> {
    let mut ports = vec![DEFAULT_PORT];
    let installed = std::fs::read_to_string(launch_agent_plist(SERVE_SERVICE_LABEL)).ok().and_then(|plist| service_port(&plist));
    ports.extend(installed);
    ports.extend(running_serve_ports(&serve_ports_dir()));
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// The ports recorded there by a serve still alive. A file whose process is gone is removed.
fn running_serve_ports(dir: &std::path::Path) -> Vec<u16> {
    let mut ports = Vec::new();
    for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
        let pid = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".port")).and_then(|p| p.parse::<u32>().ok());
        let Some(pid) = pid else { continue };
        if !crate::liveness::pid_alive(pid) {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        ports.extend(std::fs::read_to_string(&path).ok().and_then(|t| t.trim().parse::<u16>().ok()));
    }
    ports
}

/// Test-only helpers for pointing `OTTO_HOME` at a scratch directory. Centralized here
/// (rather than duplicated per test module) so every test across the crate that touches
/// this process-global env var serializes on the *same* mutex — `cargo test` runs on
/// multiple threads by default, and two tests racing on `OTTO_HOME` through separate
/// mutexes would still corrupt each other.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use std::ffi::OsString;
    use std::sync::{Mutex, MutexGuard};

    pub static ENV_MUTEX: Mutex<()> = Mutex::new(());

    pub fn lock_env() -> MutexGuard<'static, ()> {
        ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Points `OTTO_HOME` (and `OTTO_CLAUDE_SKILLS_DIR` / `OTTO_CLAUDE_PROJECTS_DIR`, the
    /// test-only overrides for `~/.claude/skills` and `~/.claude/projects`) at a fresh temp
    /// directory for the life of the guard, restoring whatever they were before on drop. Every
    /// test that exercises real filesystem side effects should hold one of these — the
    /// alternative is silently mutating the real user's home directory, which is exactly the
    /// mistake this guards against.
    pub struct TempHome {
        dir: tempfile::TempDir,
        _lock: MutexGuard<'static, ()>,
        previous_home: Option<OsString>,
        previous_skills_dir: Option<OsString>,
        previous_projects_dir: Option<OsString>,
    }

    impl TempHome {
        pub fn new() -> Self {
            let lock = lock_env();
            // A test with a home of its own reaches the platform through the fake, never the mac.
            crate::platform::tests::register_for_tests();
            crate::runner::tests::register_for_tests();
            let dir = tempfile::TempDir::new().expect("tempdir");
            let previous_home = std::env::var_os("OTTO_HOME");
            let previous_skills_dir = std::env::var_os("OTTO_CLAUDE_SKILLS_DIR");
            let previous_projects_dir = std::env::var_os("OTTO_CLAUDE_PROJECTS_DIR");
            std::env::set_var("OTTO_HOME", dir.path());
            std::env::set_var("OTTO_CLAUDE_SKILLS_DIR", dir.path().join(".claude").join("skills"));
            std::env::set_var("OTTO_CLAUDE_PROJECTS_DIR", dir.path().join(".claude").join("projects"));
            Self { dir, _lock: lock, previous_home, previous_skills_dir, previous_projects_dir }
        }

        pub fn path(&self) -> &std::path::Path {
            self.dir.path()
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            match &self.previous_home {
                Some(v) => std::env::set_var("OTTO_HOME", v),
                None => std::env::remove_var("OTTO_HOME"),
            }
            match &self.previous_skills_dir {
                Some(v) => std::env::set_var("OTTO_CLAUDE_SKILLS_DIR", v),
                None => std::env::remove_var("OTTO_CLAUDE_SKILLS_DIR"),
            }
            match &self.previous_projects_dir {
                Some(v) => std::env::set_var("OTTO_CLAUDE_PROJECTS_DIR", v),
                None => std::env::remove_var("OTTO_CLAUDE_PROJECTS_DIR"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::lock_env;
    use super::*;

    /// R40: a serve that died without removing its port file doesn't keep that port closed forever,
    /// and its file goes; a live one's port is closed.
    #[test]
    fn a_port_file_whose_serve_is_dead_is_ignored_and_pruned() {
        let _h = test_support::TempHome::new();
        let dir = crate::paths::otto_home().join("serve");
        std::fs::create_dir_all(&dir).unwrap();
        let mut gone = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        gone.wait().unwrap();
        let dead = dir.join(format!("{}.port", gone.id()));
        std::fs::write(&dead, "45001").unwrap();
        std::fs::write(dir.join(format!("{}.port", std::process::id())), "45002\n").unwrap();
        let ports = web_ports();
        assert!(!ports.contains(&45001), "{ports:?}");
        assert!(ports.contains(&45002) && ports.contains(&DEFAULT_PORT), "{ports:?}");
        assert!(!dead.exists(), "the dead serve's file is pruned");
    }

    #[test]
    fn last_id_never_goes_backwards() {
        let _home = test_support::TempHome::new();
        std::fs::create_dir_all(runs_dir()).unwrap();
        retire_run_number("12").unwrap();
        retire_run_number("5").unwrap();
        assert_eq!(issued_run_number(), 12);
        // A claim below what was issued (its directory gone) is never handed out again.
        let (id, _) = claim_next_run_id().unwrap();
        assert_eq!(id, "13");
        retire_run_number("7").unwrap();
        assert_eq!(issued_run_number(), 13);
    }

    #[test]
    fn concurrent_claims_leave_last_id_at_the_highest() {
        let _home = test_support::TempHome::new();
        let handles: Vec<_> = (0..8).map(|_| std::thread::spawn(|| claim_next_run_id().unwrap().0)).collect();
        let mut ids: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap().parse().unwrap()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 8, "every claim got its own number");
        assert_eq!(issued_run_number(), *ids.last().unwrap());
    }

    struct EnvGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let lock = lock_env();
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous, _lock: lock }
        }

        fn unset(key: &'static str) -> Self {
            let lock = lock_env();
            let previous = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, previous, _lock: lock }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn otto_home_defaults_under_home() {
        let _guard = EnvGuard::unset("OTTO_HOME");
        let expected = home_dir().join(".otto");
        assert_eq!(otto_home(), expected);
    }

    #[test]
    fn otto_home_respects_override() {
        let _guard = EnvGuard::set("OTTO_HOME", "/tmp/otto-test-home");
        assert_eq!(otto_home(), PathBuf::from("/tmp/otto-test-home"));
    }

    #[test]
    fn otto_home_expands_tilde_override() {
        let _guard = EnvGuard::set("OTTO_HOME", "~/otto-test-home");
        assert_eq!(otto_home(), home_dir().join("otto-test-home"));
    }

    fn stub_run(id: &str) {
        let dir = runs_dir().join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("run.json"), "{}").unwrap();
    }

    #[test]
    fn resolve_run_id_matches_exact() {
        let _h = test_support::TempHome::new();
        stub_run("2026-09-11-verify-1789130664");
        assert_eq!(resolve_run_id("2026-09-11-verify-1789130664").unwrap(), "2026-09-11-verify-1789130664");
    }

    #[test]
    fn resolve_run_id_matches_a_unique_prefix() {
        let _h = test_support::TempHome::new();
        stub_run("2026-09-11-verify-1789130664");
        stub_run("2026-09-10-improve");
        assert_eq!(resolve_run_id("2026-09-11").unwrap(), "2026-09-11-verify-1789130664");
        assert_eq!(resolve_run_id("2026-09-10").unwrap(), "2026-09-10-improve");
    }

    #[test]
    fn resolve_run_id_matches_the_bare_slug() {
        let _h = test_support::TempHome::new();
        stub_run("2026-09-11-verify-1789130664");
        assert_eq!(resolve_run_id("verify-1789130664").unwrap(), "2026-09-11-verify-1789130664");
    }

    /// The case this exists for: the date tells a person nothing to type, but a prefix of the
    /// memorable slug does.
    #[test]
    fn resolve_run_id_matches_a_prefix_of_the_slug() {
        let _h = test_support::TempHome::new();
        stub_run("2026-09-11-verify-1789130664");
        assert_eq!(resolve_run_id("verify").unwrap(), "2026-09-11-verify-1789130664");
    }

    #[test]
    fn resolve_run_id_is_ambiguous_when_several_match_and_names_them() {
        let _h = test_support::TempHome::new();
        stub_run("2026-09-11-verify-a");
        stub_run("2026-09-11-verify-b");
        let err = resolve_run_id("2026-09-11").expect_err("must be ambiguous");
        assert_eq!(err.code, 1);
        assert!(err.to_string().contains("2026-09-11-verify-a"));
        assert!(err.to_string().contains("2026-09-11-verify-b"));
    }

    #[test]
    fn resolve_run_id_not_found_when_nothing_matches() {
        let _h = test_support::TempHome::new();
        stub_run("2026-09-11-verify-a");
        let err = resolve_run_id("no-such-thing").expect_err("must refuse");
        assert_eq!(err.code, 3);
        assert!(err.to_string().contains("no such run"));
    }

    /// What `otto ls` prints in its SHORT column, and every printed command uses in place of
    /// the id: one word of the slug when that is enough, more when runs share it.
    #[test]
    fn short_id_is_the_first_unique_word_of_the_slug() {
        let ids: Vec<String> = vec![
            "2026-09-11-verify-1789130664".into(),
            "2026-09-13-once-an-hour-check-for-tasks-to-complete".into(),
            "2026-09-11-upgrade-a".into(),
            "2026-09-12-upgrade-b".into(),
            "h-answer".into(),
        ];
        assert_eq!(short_id_among(&ids[0], &ids), "verify");
        assert_eq!(short_id_among(&ids[1], &ids), "once");
        assert_eq!(short_id_among(&ids[2], &ids), "upgrade-a");
        assert_eq!(short_id_among(&ids[3], &ids), "upgrade-b");
        // An explicit --id with no date is its own slug.
        assert_eq!(short_id_among(&ids[4], &ids), "h");
        // An id not in the set can't be shortened, so it is itself.
        assert_eq!(short_id_among("2026-09-14-elsewhere", &ids), "2026-09-14-elsewhere");
    }

    /// The property that matters: whatever is printed must resolve back to the run it was
    /// printed for, under the same rule and the same set of runs.
    #[test]
    fn short_id_round_trips_through_resolve_run_id() {
        let _h = test_support::TempHome::new();
        for id in ["2026-09-11-verify-1789130664", "2026-09-11-upgrade-a", "2026-09-12-upgrade-b", "2026-09-12-u"] {
            stub_run(id);
        }
        let ids = all_run_ids();
        for id in &ids {
            let short = short_id_among(id, &ids);
            assert_eq!(&resolve_run_id(&short).unwrap(), id, "{short} must resolve to {id}");
        }
        // The slug `u` is a prefix of `upgrade-…`, so nothing shorter than the id itself is unique.
        assert_eq!(short_id_among("2026-09-12-u", &ids), "2026-09-12-u");
    }

    fn stub_named(id: &str, name: &str, former: Option<&str>) {
        let dir = runs_dir().join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let json = serde_json::json!({"name": name, "formerId": former});
        std::fs::write(dir.join("run.json"), json.to_string()).unwrap();
    }

    /// A number means exactly that run: `1` is never a prefix of 12, and `#1` reads the same.
    #[test]
    fn a_number_only_ever_matches_exactly() {
        let _h = test_support::TempHome::new();
        stub_named("1", "legenda", None);
        stub_named("12", "tasks", None);
        assert_eq!(resolve_run_id("1").unwrap(), "1");
        assert_eq!(resolve_run_id("#12").unwrap(), "12");
        assert_eq!(resolve_run_id("2").unwrap_err().code, 3, "2 is not a prefix of 12");
        assert_eq!(short_id_among("12", &all_run_ids()), "12");
    }

    /// A name resolves exactly, by a unique prefix, or — for a renumbered run — by its old id.
    /// An exact name wins over being a prefix of another one.
    #[test]
    fn a_name_or_a_former_id_resolves() {
        let _h = test_support::TempHome::new();
        stub_named("1", "deploy", Some("2026-09-13-once-an-hour-check"));
        stub_named("2", "deploy-watch", None);
        assert_eq!(resolve_run_id("deploy").unwrap(), "1");
        assert_eq!(resolve_run_id("deploy-w").unwrap(), "2");
        assert_eq!(resolve_run_id("2026-09-13-once-an-hour-check").unwrap(), "1");
        assert_eq!(resolve_run_id("once").unwrap(), "1", "the old slug's prefix still works");
        let err = resolve_run_id("dep").expect_err("ambiguous");
        assert!(err.to_string().contains("#1 deploy") && err.to_string().contains("#2 deploy-watch"), "{err}");
    }

    #[test]
    fn run_dir_resolves_a_prefix_too() {
        let _h = test_support::TempHome::new();
        stub_run("2026-09-11-verify-1789130664");
        let dir = run_dir("verify").unwrap();
        assert_eq!(dir, runs_dir().join("2026-09-11-verify-1789130664"));
    }
}
