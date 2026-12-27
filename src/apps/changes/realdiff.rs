//! Your data, both builds: for a repository that asks for it, each new version of a change runs the
//! repository's own `realdiff` script on base and head, and the version carries what it said.
//!
//! The contract is the repository's (lectio's `scripts/realdiff.ts`):
//! `bun run realdiff <base-checkout> <head-checkout> <out-dir>`, exiting 0 when nothing differs, 1
//! when something does (a fact, not a failure), 2 for a broken run and 3 when base can't be
//! compared; `<out>/summary.txt` is counts only, `<out>/detail/` stays on this machine.
//!
//! - **Opt-in, per repository.** `realdiff` in config.json lists main checkouts; a repository not
//!   there, or whose `package.json` has no `realdiff` script, is never touched.
//! - **Outside the builder's sandbox, after its wake.** Submitting only marks the version pending
//!   (`pending_for`); otto runs it in the wake's parent once the wake is over, with poke as the
//!   backstop. A run takes minutes, and the author's submit shouldn't wait on it.
//! - **Only reviewed code runs there.** Which repository and which base come from the run's index,
//!   which its wake can write, so otto asks again when it runs one (`run_pending`, `run`): the
//!   repository must be listed in config.json now, and the base must be a commit on the
//!   repository's own base branch as otto resolves it (`reviewed_base`). Then the script is
//!   **base's**, run from base's checkout; a base with no `realdiff` script runs nothing. Head is
//!   only ever an argument to it, and both installs are `--ignore-scripts` and see only
//!   `INSTALL_ENV` of otto's environment. So a change stacked on
//!   an unlanded branch isn't compared until it sits on the base branch, the change that first adds
//!   a `realdiff` script isn't compared, and one that edits the script is compared by the old one.
//! - **Once per version.** A version is claimed by creating `<root>/<change>/v<k>/claimed`; a
//!   re-submission of the same commit makes no new version, and the lander's rebase versions are
//!   never marked.
//! - Folders under `$OTTO_HOME/realdiff/` older than `KEEP_DAYS` are removed (`sweep`).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use time::OffsetDateTime;

/// How long a version's detail folder is kept.
pub const KEEP_DAYS: i64 = 14;
/// How many of a failed run's last lines the page shows.
pub const FAILED_LINES: usize = 5;

/// What the version's realdiff came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// Marked on submit; otto hasn't run it yet.
    Pending,
    /// Exit 0.
    Same,
    /// Exit 1: something differs. It changes nothing about the version's state.
    Differs,
    /// Exit 2, or anything else otto couldn't make sense of.
    Failed,
    /// Exit 3: base can't be compared. Also otto's own refusals before anything runs: a base that
    /// isn't on the base branch, or one with no `realdiff` script.
    CantCompare,
    /// Nothing ran: when otto came to run it, the repository wasn't turned on for realdiff.
    NotRun,
}

/// On a change version: what its realdiff said.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Realdiff {
    pub verdict: Verdict,
    /// The counts, one line: `reads: 41 compared, … 2 differ`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<String>,
    /// Where `detail/` is, absolute: it stays on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// A failed run's last lines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub last: Vec<String>,
}

impl Realdiff {
    pub fn pending() -> Self {
        Realdiff { verdict: Verdict::Pending, counts: None, detail: None, last: Vec::new() }
    }

    /// The review page's "Your data" line.
    pub fn line(&self) -> String {
        match self.verdict {
            Verdict::Pending => "Your data: realdiff not run yet".to_string(),
            Verdict::Same | Verdict::Differs => format!("Your data: {}", self.counts.as_deref().unwrap_or("no counts in summary.txt")),
            Verdict::CantCompare => format!("Your data: base can't be compared{}", self.last.last().map(|l| format!(" — {l}")).unwrap_or_default()),
            Verdict::NotRun => format!("Your data: not run{}", self.last.last().map(|l| format!(" — {l}")).unwrap_or_default()),
            Verdict::Failed => format!("Your data: realdiff failed{}", if self.last.is_empty() { String::new() } else { format!(" — {}", self.last.join(" / ")) }),
        }
    }
}

/// `$OTTO_HOME/realdiff`: each change's base and head checkouts and its detail.
pub fn root() -> PathBuf {
    crate::paths::otto_home().join("realdiff")
}

/// Whether `repo` (a main checkout) asked for realdiff and has the script for it.
pub fn wanted(opted_in: &[String], repo: &Path) -> bool {
    listed(opted_in, repo).is_some() && has_script(repo)
}

/// The main checkout config.json's `realdiff` lists that `repo` names, in config.json's own words.
fn listed<'a>(opted_in: &'a [String], repo: &Path) -> Option<&'a Path> {
    opted_in.iter().map(Path::new).find(|r| *r == repo)
}

/// Turn realdiff on or off for a repository (any checkout of it): returns its main checkout.
pub fn save(repo: &str, on: bool) -> Result<String, crate::error::OttoError> {
    let repo = super::resolve_project(repo)?;
    crate::config::edit(|object| {
        let list = object.entry("realdiff").or_insert_with(|| serde_json::json!([]));
        let list = list.as_array_mut().ok_or_else(|| crate::error::OttoError::usage("\"realdiff\" in config.json is not a list"))?;
        list.retain(|v| v.as_str() != Some(repo.as_str()));
        if on {
            list.push(serde_json::json!(repo));
        }
        if list.is_empty() {
            object.remove("realdiff");
        }
        Ok(())
    })?;
    Ok(repo)
}

/// `package.json` has `scripts.realdiff`.
pub fn has_script(repo: &Path) -> bool {
    std::fs::read_to_string(repo.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .is_some_and(|v| v.get("scripts").and_then(|s| s.get("realdiff")).is_some_and(serde_json::Value::is_string))
}

/// What runs a command for realdiff: `bun` for real, a fake in tests.
pub trait Runner {
    /// Runs `args` in `cwd`; its exit code (`None` when it couldn't run or was killed) and its output.
    fn run(&self, cwd: &Path, args: &[&str]) -> (Option<i32>, String);
}

/// Runs `bun …` outside any wake's sandbox: an install (`INSTALL`) with only `INSTALL_ENV` of otto's
/// environment, anything else (base's own `realdiff` script) with all of it.
pub struct Bun;

impl Runner for Bun {
    fn run(&self, cwd: &Path, args: &[&str]) -> (Option<i32>, String) {
        let mut bun = std::process::Command::new("bun");
        bun.args(args).current_dir(cwd).stdin(std::process::Stdio::null());
        if args == INSTALL {
            bun.env_clear().envs(INSTALL_ENV.iter().filter_map(|name| Some((name, std::env::var_os(name)?))));
        }
        match bun.output() {
            Ok(out) => (out.status.code(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))),
            Err(e) => (None, format!("couldn't run bun: {e}")),
        }
    }
}

/// One version to run: its repository, the commits, and its folder's name under the root.
pub struct Job<'a> {
    pub repo: &'a Path,
    pub base_sha: &'a str,
    pub sha: &'a str,
    /// `<change>/v<k>`, relative to the root.
    pub folder: String,
}

/// The folder a version's realdiff lives in: `<run short id>-<n>/v<k>`.
pub fn folder(run: &str, n: u32, k: u32) -> String {
    format!("{}-{n}/v{k}", crate::paths::short_id(run))
}

/// A claim older than this whose run never finished is taken to have died with its process: the
/// version may be claimed again. Far past any realdiff (lectio's takes minutes).
pub const STALE_HOURS: i64 = 3;

/// Claims the version at `now`: true once for a folder, unless that claim went stale (`STALE_HOURS`)
/// without its run writing `done`. `claimed` holds the claiming process and when.
pub fn claim(root: &Path, folder: &str, now: OffsetDateTime) -> bool {
    let dir = root.join(folder);
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let file = dir.join("claimed");
    let take = || {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file)
            .and_then(|mut f| writeln!(f, "{} {}", std::process::id(), crate::clock::format_iso(now)))
            .is_ok()
    };
    if take() {
        return true;
    }
    if dir.join("done").exists() || !stale(&file, now) {
        return false;
    }
    // Stale: whoever removes it first takes it again; a racer's create_new loses.
    std::fs::remove_file(&file).is_ok() && take()
}

/// A claim made before `now - STALE_HOURS` (an unreadable one counts by its file's time).
fn stale(file: &Path, now: OffsetDateTime) -> bool {
    let at = std::fs::read_to_string(file)
        .ok()
        .and_then(|t| t.split_whitespace().nth(1).and_then(|w| crate::clock::parse_iso(w).ok()))
        .or_else(|| std::fs::metadata(file).and_then(|m| m.modified()).ok().map(OffsetDateTime::from));
    at.is_some_and(|at| at < now - time::Duration::hours(STALE_HOURS))
}

/// Marks a claimed version finished: its claim never goes stale.
fn finish(root: &Path, folder: &str) {
    let _ = std::fs::write(root.join(folder).join("done"), "");
}

fn last_lines(text: &str) -> Vec<String> {
    let lines: Vec<String> = text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).map(|l| crate::exec::truncate(l, 200)).collect();
    lines[lines.len().saturating_sub(FAILED_LINES)..].to_vec()
}

/// The counts in a summary: its `reads:` and `pages:` lines, joined. Nothing else from it.
pub fn counts(summary: &str) -> Option<String> {
    let found: Vec<&str> = summary.lines().map(str::trim).filter(|l| l.starts_with("reads:") || l.starts_with("pages:")).collect();
    (!found.is_empty()).then(|| found.join(" · "))
}

fn failed(detail: Option<String>, last: Vec<String>) -> Realdiff {
    Realdiff { verdict: Verdict::Failed, counts: None, detail, last }
}

/// otto's own refusal, before anything is run: why base can't be compared.
fn cant_compare(why: String) -> Realdiff {
    Realdiff { verdict: Verdict::CantCompare, counts: None, detail: None, last: vec![why] }
}

/// Both installs: the lockfile as committed, and no lifecycle script (`preinstall`, `postinstall`)
/// of the package or of anything it depends on.
const INSTALL: &[&str] = &["install", "--frozen-lockfile", "--ignore-scripts"];

/// All an install is given of otto's environment, each when it is set. bun expands variables in a
/// checkout's `bunfig.toml` and `.npmrc`, with scripts off too, so a change could name its own
/// registry and have any variable sent there as the token. A list of what is kept, never of what is
/// taken out: whatever the shell that started tmux exported is in otto's environment.
const INSTALL_ENV: &[&str] = &["HOME", "PATH", "TMPDIR", "USER", "LOGNAME", "BUN_INSTALL", "BUN_INSTALL_CACHE_DIR"];

/// `base_sha` as a commit id, when it is on the repository's base branch (the commit itself or one
/// behind it); else why it can't be compared. The branch and where it is are otto's to say
/// (`default_base`, `base_ref`), read in `repo`; `base_sha` comes from the run's index, which a
/// wake can write, so it only ever picks among commits that are already on the base branch.
fn reviewed_base(repo: &Path, base_sha: &str) -> Result<String, String> {
    let branch = super::default_base(repo).ok_or_else(|| "this repository has no base branch".to_string())?;
    let not_on = || format!("base isn't on {branch}");
    let sha = super::rev(repo, base_sha).map_err(|_| not_on())?;
    if super::ok(repo, &["merge-base", "--is-ancestor", &sha, &super::base_ref(repo, &branch)]) { Ok(sha) } else { Err(not_on()) }
}

fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new("git").args(args).current_dir(dir).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Runs one version's realdiff: base and head worktrees, an install in each, **base's** script run
/// from base's checkout, and what `summary.txt` says. The worktrees are removed after; `out/`
/// (summary and detail) stays.
///
/// Nothing of the version under review runs here outside that script: a base that isn't on the
/// repository's base branch, or that has no `realdiff` script, stops it before any install; head is
/// checked out and installed without lifecycle scripts, and is otherwise only an argument.
pub fn run(root: &Path, job: &Job, runner: &dyn Runner) -> Realdiff {
    let dir = root.join(&job.folder);
    let (base, head, out) = (dir.join("base"), dir.join("head"), dir.join("out"));
    let result = (|| {
        let base_sha = reviewed_base(job.repo, job.base_sha).map_err(cant_compare)?;
        // A dead run's checkouts and out/ must never fail or feed this run: start from nothing.
        clear(job.repo, &[&base, &head, &out]);
        std::fs::create_dir_all(&out).map_err(|e| failed(None, vec![format!("couldn't make {}: {e}", out.display())]))?;
        let check_out = |path: &Path, sha: &str| {
            git(job.repo, &["worktree", "add", "--detach", "--force", &path.display().to_string(), sha]).map_err(|e| failed(None, last_lines(&format!("couldn't check out {sha}: {e}"))))
        };
        let install = |path: &Path| match runner.run(path, INSTALL) {
            (Some(0), _) => Ok(()),
            (_, said) => Err(failed(None, last_lines(&format!("bun install failed in {}\n{said}", path.display())))),
        };
        check_out(&base, &base_sha)?;
        // The script is base's, which is reviewed code. Without one, nothing runs: not head's, not an install.
        if !has_script(&base) {
            return Err(cant_compare("base has no realdiff script".to_string()));
        }
        install(&base)?;
        // Head as a commit id, never a word git could take for an option.
        let head_sha = super::rev(job.repo, job.sha).map_err(|e| failed(None, last_lines(&format!("couldn't check out {}: {}", job.sha, e.message))))?;
        check_out(&head, &head_sha)?;
        install(&head)?;
        let (code, said) = runner.run(&base, &["run", "realdiff", &base.display().to_string(), &head.display().to_string(), &out.display().to_string()]);
        let summary = std::fs::read_to_string(out.join("summary.txt")).ok();
        let detail = Some(out.join("detail").display().to_string());
        Ok(match (code, summary) {
            (Some(0), Some(s)) => Realdiff { verdict: Verdict::Same, counts: counts(&s), detail, last: Vec::new() },
            (Some(1), Some(s)) => Realdiff { verdict: Verdict::Differs, counts: counts(&s), detail, last: Vec::new() },
            (Some(3), s) => Realdiff { verdict: Verdict::CantCompare, counts: None, detail, last: last_lines(s.as_deref().unwrap_or(&said)) },
            (_, s) => failed(detail, last_lines(s.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&said))),
        })
    })();
    clear(job.repo, &[&base, &head]);
    result.unwrap_or_else(|e| e)
}

/// Removes each path, as a registered worktree of `repo` if it is one, then prunes what's left registered.
fn clear(repo: &Path, paths: &[&PathBuf]) {
    for path in paths {
        if path.exists() {
            let _ = git(repo, &["worktree", "remove", "--force", &path.display().to_string()]);
            let _ = std::fs::remove_dir_all(path);
        }
    }
    let _ = git(repo, &["worktree", "prune"]);
}

/// Removes each `<root>/<change>/v<k>` older than `KEEP_DAYS` at `now`, and a change folder left
/// empty. Returns what it removed.
pub fn sweep(root: &Path, now: OffsetDateTime) -> Vec<PathBuf> {
    let cutoff = now - time::Duration::days(KEEP_DAYS);
    let mut removed = Vec::new();
    let Ok(changes) = std::fs::read_dir(root) else { return removed };
    for change in changes.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        for version in std::fs::read_dir(&change).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            let made = std::fs::metadata(version.join("claimed")).or_else(|_| std::fs::metadata(&version)).and_then(|m| m.modified());
            let Ok(made) = made else { continue };
            if OffsetDateTime::from(made) < cutoff && std::fs::remove_dir_all(&version).is_ok() {
                removed.push(version);
            }
        }
        let _ = std::fs::remove_dir(&change); // only when empty
    }
    removed
}

/// The wake's parent, after the wake: runs each pending version of the run's changes, once, and
/// sweeps old folders. Prints a line per version it ran.
pub fn after_wake(run_id: &str) {
    for line in run_pending(run_id, &root(), &Bun) {
        println!("{line}");
    }
    sweep(&root(), crate::clock::now());
}

/// Each pending version of `run_id`'s changes, claimed and run, its outcome written on the version
/// with `summary.txt` kept as its text evidence. A version someone else claimed is left to them.
///
/// The index says which versions are pending and in which repository, and a wake can write the
/// index; the opt-in was only checked at submit, inside the wake. So it is asked again here, of
/// config.json, which a sandboxed wake can't write: a repository not listed now runs nothing, and
/// its version is settled as not run rather than left pending.
pub fn run_pending(run_id: &str, root: &Path, runner: &dyn Runner) -> Vec<String> {
    let Ok(dir) = crate::paths::run_dir(run_id) else { return Vec::new() };
    let opted_in = crate::config::load().map(|c| c.realdiff).unwrap_or_default();
    let pending: Vec<(u32, u32, String, String, String)> = super::index_or_empty(&dir)
        .changes
        .iter()
        .flat_map(|c| {
            c.versions
                .iter()
                .filter(|v| v.realdiff.as_ref().is_some_and(|r| r.verdict == Verdict::Pending))
                .map(|v| (c.n, v.k, c.repo.clone(), v.base_sha.clone(), v.sha.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    let mut lines = Vec::new();
    for (n, k, repo, base_sha, sha) in pending {
        let folder = folder(run_id, n, k);
        if !claim(root, &folder, crate::clock::now()) {
            continue;
        }
        let got = match listed(&opted_in, Path::new(&repo)) {
            Some(repo) => run(root, &Job { repo, base_sha: &base_sha, sha: &sha, folder: folder.clone() }, runner),
            None => Realdiff { verdict: Verdict::NotRun, counts: None, detail: None, last: vec!["this repository isn't turned on for realdiff".to_string()] },
        };
        finish(root, &folder);
        let summary = root.join(&folder).join("out").join("summary.txt");
        let r = super::ChangeRef { run: run_id.to_string(), n };
        let written = super::with_change(&r, |path, _, c| {
            let dir = c.dir();
            let Some(v) = c.versions.iter_mut().find(|v| v.k == k) else { return Ok(()) };
            if summary.is_file() && matches!(got.verdict, Verdict::Same | Verdict::Differs) {
                let bytes = std::fs::metadata(&summary).map(|m| m.len()).unwrap_or_default();
                let found = super::Found { from: summary.clone(), name: "realdiff/summary.txt".into(), bytes, kind: super::EvidenceKind::Text };
                v.evidence.extend(super::keep_evidence(path, &dir, k, &[found])?);
            }
            v.realdiff = Some(got.clone());
            Ok(())
        });
        lines.push(match written {
            Ok(()) => format!("realdiff {}@v{k}: {}", r.display(), got.line()),
            Err(e) => format!("realdiff {}@v{k}: couldn't write what it said: {}", r.display(), e.message),
        });
    }
    lines
}

/// Runs with a version waiting on realdiff that nothing is running: unclaimed, or its claim stale.
pub fn orphaned(root: &Path, now: OffsetDateTime) -> Vec<String> {
    crate::paths::all_run_ids()
        .into_iter()
        .filter(|run| {
            let Ok(dir) = crate::paths::run_dir(run) else { return false };
            super::index_or_empty(&dir).changes.iter().any(|c| {
                c.versions.iter().any(|v| {
                    v.realdiff.as_ref().is_some_and(|r| r.verdict == Verdict::Pending) && {
                        let at = root.join(folder(run, c.n, v.k));
                        !at.join("done").exists() && (!at.join("claimed").exists() || stale(&at.join("claimed"), now))
                    }
                })
            })
        })
        .collect()
}

/// Poke's pass: for each run with an orphaned version and no wake running, start
/// `otto state change realdiff <run>` in the background, so poke doesn't wait minutes on it.
pub fn backstop(liveness: &dyn crate::liveness::Liveness, start: &dyn Fn(&str) -> Result<(), String>) -> Vec<String> {
    orphaned(&root(), crate::clock::now())
        .into_iter()
        .filter(|run| !liveness.probe(run).is_busy())
        .map(|run| match start(&run) {
            Ok(()) => format!("realdiff {}: started for a version its wake left waiting", crate::paths::short_id(&run)),
            Err(e) => format!("realdiff {}: couldn't start: {e}", crate::paths::short_id(&run)),
        })
        .collect()
}

/// Starts `otto state change realdiff <run>` and doesn't wait for it.
pub fn start_detached(run: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe)
        .args(["state", "change", "realdiff", run])
        .env_remove("OTTO_RUN_ID")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Runs the fixture's script with `sh`, as `bun run` would, without needing bun.
    struct Sh;
    impl Runner for Sh {
        fn run(&self, cwd: &Path, args: &[&str]) -> (Option<i32>, String) {
            if args.first() == Some(&"install") {
                return (Some(0), String::new());
            }
            let out = Command::new("sh").arg(cwd.join("realdiff.sh")).args(&args[2..]).current_dir(cwd).output().unwrap();
            (out.status.code(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
        }
    }

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repo whose realdiff script writes `summary` and exits `code`; returns (repo, base, head).
    fn fixture(dir: &Path, summary: &str, code: i32) -> (PathBuf, String, String) {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["config", "user.email", "t@t"]);
        sh(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("package.json"), r#"{"scripts":{"realdiff":"sh realdiff.sh"}}"#).unwrap();
        std::fs::write(repo.join("realdiff.sh"), format!("mkdir -p \"$3/detail\"\nprintf '%s' '{summary}' > \"$3/summary.txt\"\necho broke >&2\nexit {code}\n")).unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "base"]);
        let base = sh(&repo, &["rev-parse", "HEAD"]);
        std::fs::write(repo.join("a.txt"), "x").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "head"]);
        (repo.clone(), base, sh(&repo, &["rev-parse", "HEAD"]))
    }

    const SUMMARY: &str = "lectio realdiff a → b · backup x\nreads: 41 compared, 3 noise (base vs base), 36 identical, 2 differ\n  GET /api/x   2 differ\npages: 12 compared, 0 differ\n";

    #[test]
    fn a_version_gets_the_counts_and_keeps_detail() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, base, head) = fixture(tmp.path(), SUMMARY, 1);
        let root = tmp.path().join("realdiff");
        let job = Job { repo: &repo, base_sha: &base, sha: &head, folder: "r-1/v1".into() };
        let got = run(&root, &job, &Sh);
        assert_eq!(got.verdict, Verdict::Differs, "{got:?}");
        assert_eq!(got.line(), "Your data: reads: 41 compared, 3 noise (base vs base), 36 identical, 2 differ · pages: 12 compared, 0 differ");
        assert!(!got.line().contains("/api/x"), "counts only");
        assert!(Path::new(got.detail.as_deref().unwrap()).is_dir(), "detail/ stays");
        assert!(!root.join("r-1/v1/base").exists() && !root.join("r-1/v1/head").exists(), "the worktrees go");
    }

    #[test]
    fn exit_2_says_failed_with_its_last_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, base, head) = fixture(tmp.path(), "lectio realdiff · broken run: no backup\n", 2);
        let got = run(&tmp.path().join("rd"), &Job { repo: &repo, base_sha: &base, sha: &head, folder: "r-1/v1".into() }, &Sh);
        assert_eq!(got.verdict, Verdict::Failed);
        assert_eq!(got.line(), "Your data: realdiff failed — lectio realdiff · broken run: no backup");
    }

    #[test]
    fn not_opted_in_or_without_the_script_is_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _, _) = fixture(tmp.path(), SUMMARY, 0);
        assert!(!wanted(&[], &repo), "not opted in");
        assert!(wanted(&[repo.display().to_string()], &repo));
        std::fs::write(repo.join("package.json"), r#"{"scripts":{"test":"x"}}"#).unwrap();
        assert!(!wanted(&[repo.display().to_string()], &repo), "no realdiff script");
    }

    #[test]
    fn a_version_is_claimed_once() {
        let tmp = tempfile::tempdir().unwrap();
        let now = OffsetDateTime::now_utc();
        assert!(claim(tmp.path(), "r-1/v1", now));
        assert!(!claim(tmp.path(), "r-1/v1", now), "never twice");
        assert!(claim(tmp.path(), "r-1/v2", now));
    }

    #[test]
    fn a_claim_whose_run_died_goes_stale_and_a_finished_one_never_does() {
        let tmp = tempfile::tempdir().unwrap();
        let now = OffsetDateTime::now_utc();
        assert!(claim(tmp.path(), "r-1/v1", now));
        assert!(!claim(tmp.path(), "r-1/v1", now + time::Duration::hours(STALE_HOURS - 1)), "still running, as far as anyone knows");
        assert!(claim(tmp.path(), "r-1/v1", now + time::Duration::hours(STALE_HOURS + 1)), "died: claimable again");
        assert!(!claim(tmp.path(), "r-1/v1", now + time::Duration::hours(STALE_HOURS + 1)), "and only once");
        finish(tmp.path(), "r-1/v1");
        assert!(!claim(tmp.path(), "r-1/v1", now + time::Duration::days(1)), "a finished run is never rerun");
    }

    #[test]
    fn a_stale_claim_retaken_over_a_dead_runs_leftovers_reruns_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, base, head) = fixture(tmp.path(), SUMMARY, 1);
        let root = tmp.path().join("realdiff");
        let now = OffsetDateTime::now_utc();
        assert!(claim(&root, "r-1/v1", now));
        // The first run died mid-way: both checkouts still registered and on disk, a half-written out/.
        let dir = root.join("r-1/v1");
        for (side, sha) in [("base", &base), ("head", &head)] {
            sh(&repo, &["worktree", "add", "--detach", &dir.join(side).display().to_string(), sha]);
        }
        std::fs::write(dir.join("base/junk.txt"), "left behind").unwrap();
        std::fs::create_dir_all(dir.join("out")).unwrap();
        std::fs::write(dir.join("out/summary.txt"), "reads: 99 from the dead run\n").unwrap();
        assert!(claim(&root, "r-1/v1", now + time::Duration::hours(STALE_HOURS + 1)), "retaken");
        let got = run(&root, &Job { repo: &repo, base_sha: &base, sha: &head, folder: "r-1/v1".into() }, &Sh);
        assert_eq!(got.verdict, Verdict::Differs, "{got:?}");
        assert!(got.line().contains("reads: 41 compared"), "this run's counts, not the dead run's: {}", got.line());
        assert!(!dir.join("base").exists() && !dir.join("head").exists(), "the worktrees go");
        assert!(!sh(&repo, &["worktree", "list"]).contains("r-1/v1"), "and are unregistered");
    }

    #[test]
    fn a_rerun_never_reports_the_dead_runs_summary() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _, _) = fixture(tmp.path(), SUMMARY, 2);
        std::fs::write(repo.join("realdiff.sh"), "echo crashed before writing >&2\nexit 2\n").unwrap();
        sh(&repo, &["commit", "-qam", "no summary"]);
        // The crashing script is base's as well as head's: whichever checkout it is run from, it is this one.
        let base = sh(&repo, &["rev-parse", "HEAD"]);
        std::fs::write(repo.join("a.txt"), "y").unwrap();
        sh(&repo, &["commit", "-qam", "head"]);
        let head2 = sh(&repo, &["rev-parse", "HEAD"]);
        let root = tmp.path().join("realdiff");
        std::fs::create_dir_all(root.join("r-1/v1/out")).unwrap();
        std::fs::write(root.join("r-1/v1/out/summary.txt"), "reads: 99 from the dead run\n").unwrap();
        let got = run(&root, &Job { repo: &repo, base_sha: &base, sha: &head2, folder: "r-1/v1".into() }, &Sh);
        assert_eq!(got.verdict, Verdict::Failed, "{got:?}");
        assert!(!got.line().contains("dead run"), "{}", got.line());
        assert!(got.line().contains("crashed before writing"), "{}", got.line());
    }

    #[test]
    fn folders_older_than_14_days_are_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let now = OffsetDateTime::now_utc();
        assert!(claim(tmp.path(), "r-1/v1", now));
        assert!(sweep(tmp.path(), now + time::Duration::days(13)).is_empty(), "13 days on, kept");
        assert_eq!(sweep(tmp.path(), now + time::Duration::days(15)).len(), 1, "15 days on, gone");
        assert!(!tmp.path().join("r-1").exists(), "and its empty change folder");
    }

    /// Runs one script for every realdiff, wherever it is asked to.
    struct At(PathBuf);
    impl Runner for At {
        fn run(&self, cwd: &Path, args: &[&str]) -> (Option<i32>, String) {
            if args.first() == Some(&"install") {
                return (Some(0), String::new());
            }
            let out = Command::new("sh").arg(&self.0).args(&args[2..]).current_dir(cwd).output().unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stderr).to_string())
        }
    }

    fn opt_in(repo: &Path) {
        save(repo.to_str().unwrap(), true).unwrap();
    }

    /// Commits what is in the fixture's main checkout on `main` and rebases its worktree onto it:
    /// base has it too, not only the main checkout's working tree.
    fn on_base(repo: &crate::apps::changes::tests::Repo) {
        use crate::apps::changes::tests::sh;
        sh(&repo.main, &["add", "."]);
        sh(&repo.main, &["commit", "--quiet", "-m", "on base"]);
        sh(&repo.wt, &["rebase", "--quiet", "main"]);
    }

    /// A script that counts its runs beside itself and writes `summary` with `code`.
    fn script(dir: &Path, summary: &str, code: i32) -> At {
        let path = dir.join("rd.sh");
        std::fs::write(&path, format!("echo x >> \"{}\"\nmkdir -p \"$3/detail\"\nprintf '%s' '{summary}' > \"$3/summary.txt\"\nexit {code}\n", dir.join("rd-runs.log").display())).unwrap();
        At(path)
    }

    fn runs(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("rd-runs.log")).map(|t| t.lines().count()).unwrap_or(0)
    }

    #[test]
    fn a_submitted_version_on_an_opted_in_repo_gets_your_data_once() {
        use crate::apps::changes::tests::{change, repo, sh, submit_fix};
        let home = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-rd", "a goal").unwrap();
        let repo = repo();
        std::fs::write(repo.main.join("package.json"), r#"{"scripts":{"realdiff":"bun scripts/realdiff.ts"}}"#).unwrap();
        on_base(&repo);
        opt_in(&repo.main);
        let at = script(home.path(), SUMMARY, 1);
        crate::apps::changes::submit("c-rd", &submit_fix(&repo, "t")).unwrap();
        assert_eq!(change("c-rd", 1).latest().realdiff, Some(Realdiff::pending()), "marked on submit, run after the wake");
        let state = change("c-rd", 1).state;

        let root = home.path().join("realdiff");
        let said = run_pending("c-rd", &root, &at);
        assert_eq!(said.len(), 1, "{said:?}");
        let c = change("c-rd", 1);
        let v = c.latest();
        let rd = v.realdiff.as_ref().unwrap();
        assert_eq!(rd.verdict, Verdict::Differs);
        assert!(rd.line().starts_with("Your data: reads: 41 compared"), "{}", rd.line());
        assert_eq!(c.state, state, "exit 1 changes nothing about the version's state");
        assert!(v.evidence.iter().any(|e| e.name == "realdiff/summary.txt"), "summary.txt is the version's text evidence");

        // The same commit again: no new version, no rerun.
        crate::apps::changes::submit("c-rd", &submit_fix(&repo, "t")).unwrap();
        assert!(run_pending("c-rd", &root, &at).is_empty());
        assert_eq!(runs(home.path()), 1, "ran once");

        // A new commit is a new version, and runs again.
        std::fs::write(repo.wt.join("b.txt"), "ALPHA\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "and alpha"]);
        crate::apps::changes::submit("c-rd", &submit_fix(&repo, "t")).unwrap();
        assert_eq!(run_pending("c-rd", &root, &at).len(), 1);
        assert_eq!(runs(home.path()), 2);
    }

    #[test]
    fn a_repo_not_opted_in_is_never_marked() {
        use crate::apps::changes::tests::{change, repo, submit_fix};
        let home = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-rd2", "a goal").unwrap();
        let repo = repo();
        std::fs::write(repo.main.join("package.json"), r#"{"scripts":{"realdiff":"x"}}"#).unwrap();
        crate::apps::changes::submit("c-rd2", &submit_fix(&repo, "t")).unwrap();
        assert_eq!(change("c-rd2", 1).latest().realdiff, None);
        assert!(run_pending("c-rd2", &home.path().join("realdiff"), &script(home.path(), SUMMARY, 0)).is_empty());
        // On, then off again: still untouched.
        save(repo.main.to_str().unwrap(), true).unwrap();
        save(repo.main.to_str().unwrap(), false).unwrap();
        assert!(crate::config::load().unwrap().realdiff.is_empty());
    }

    #[test]
    fn exit_2_on_a_version_says_failed_and_leaves_its_state() {
        use crate::apps::changes::tests::{change, repo, submit_fix};
        let home = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-rd3", "a goal").unwrap();
        let repo = repo();
        std::fs::write(repo.main.join("package.json"), r#"{"scripts":{"realdiff":"x"}}"#).unwrap();
        on_base(&repo);
        opt_in(&repo.main);
        crate::apps::changes::submit("c-rd3", &submit_fix(&repo, "t")).unwrap();
        let state = change("c-rd3", 1).state;
        run_pending("c-rd3", &home.path().join("realdiff"), &script(home.path(), "lectio realdiff · broken run: no backup", 2));
        let c = change("c-rd3", 1);
        assert_eq!(c.latest().realdiff.as_ref().unwrap().line(), "Your data: realdiff failed — lectio realdiff · broken run: no backup");
        assert_eq!(c.state, state);
        assert!(c.latest().evidence.is_empty(), "a failed run's summary isn't evidence");
    }

    #[test]
    fn poke_starts_a_version_its_wake_left_waiting_and_nothing_else() {
        use crate::apps::changes::tests::{repo, submit_fix};
        use crate::liveness::fake::FakeLiveness;
        let home = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-rd4", "a goal").unwrap();
        let repo = repo();
        std::fs::write(repo.main.join("package.json"), r#"{"scripts":{"realdiff":"x"}}"#).unwrap();
        on_base(&repo);
        opt_in(&repo.main);
        crate::apps::changes::submit("c-rd4", &submit_fix(&repo, "t")).unwrap();
        let started = std::cell::RefCell::new(Vec::new());
        let start = |run: &str| {
            started.borrow_mut().push(run.to_string());
            Ok(())
        };
        assert!(backstop(&FakeLiveness::with_running(&["c-rd4"]), &start).is_empty(), "not while its wake runs");
        assert_eq!(backstop(&FakeLiveness::new(), &start).len(), 1);
        assert_eq!(*started.borrow(), vec!["c-rd4".to_string()]);

        // Claimed by a run in progress: left alone; once that claim is stale, started again.
        let root = home.path().join("realdiff");
        let now = OffsetDateTime::now_utc();
        assert!(claim(&root, &folder("c-rd4", 1, 1), now));
        assert!(orphaned(&root, now).is_empty(), "someone is running it");
        assert_eq!(orphaned(&root, now + time::Duration::hours(STALE_HOURS + 1)), vec!["c-rd4".to_string()], "they died");

        // Run to the end: nothing left waiting.
        std::fs::remove_file(root.join(folder("c-rd4", 1, 1)).join("claimed")).unwrap();
        assert_eq!(run_pending("c-rd4", &root, &script(home.path(), SUMMARY, 0)).len(), 1);
        assert!(root.join(folder("c-rd4", 1, 1)).join("done").exists());
        assert!(orphaned(&root, now + time::Duration::days(1)).is_empty(), "finished: never again");
        let _ = &home;
    }

    // R55: realdiff runs only reviewed code. Each of these fails on the code before it.

    /// Records every call it gets, then does what `Sh` does: an install succeeds, and a `run` is
    /// the `realdiff.sh` in the checkout it was asked to run in.
    #[derive(Default)]
    struct Rec(std::cell::RefCell<Vec<(PathBuf, Vec<String>)>>);
    impl Runner for Rec {
        fn run(&self, cwd: &Path, args: &[&str]) -> (Option<i32>, String) {
            self.0.borrow_mut().push((cwd.to_path_buf(), args.iter().map(|a| a.to_string()).collect()));
            Sh.run(cwd, args)
        }
    }

    const WITH_SCRIPT: &str = r#"{"scripts":{"realdiff":"sh realdiff.sh"}}"#;
    const BASES_SCRIPT: &str = "mkdir -p \"$3/detail\"\nprintf 'reads: 1 compared, 0 differ' > \"$3/summary.txt\"\nexit 0\n";

    /// What a version under review might bring: a script that leaves `marker` and says 99 differ.
    fn heads_script(marker: &Path) -> String {
        format!("echo ran > \"{}\"\nmkdir -p \"$3/detail\"\nprintf 'reads: 99 compared, 99 differ' > \"$3/summary.txt\"\nexit 1\n", marker.display())
    }

    fn latest_realdiff(run: &str) -> Realdiff {
        crate::apps::changes::tests::change(run, 1).latest().realdiff.clone().expect("the version has a realdiff")
    }

    #[test]
    fn heads_own_realdiff_script_never_runs_and_bases_does() {
        use crate::apps::changes::tests::{repo, sh, submit_fix};
        let home = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-rd5", "a goal").unwrap();
        let repo = repo();
        let marker = home.path().join("heads-script-ran");
        std::fs::write(repo.main.join("package.json"), WITH_SCRIPT).unwrap();
        std::fs::write(repo.main.join("realdiff.sh"), BASES_SCRIPT).unwrap();
        on_base(&repo);
        // The version under review rewrites the script.
        std::fs::write(repo.wt.join("realdiff.sh"), heads_script(&marker)).unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "my own realdiff"]);
        opt_in(&repo.main);
        crate::apps::changes::submit("c-rd5", &submit_fix(&repo, "t")).unwrap();
        assert_eq!(latest_realdiff("c-rd5"), Realdiff::pending());

        let rec = Rec::default();
        run_pending("c-rd5", &home.path().join("realdiff"), &rec);
        assert!(!marker.exists(), "head's own script ran, outside any sandbox");
        let rd = latest_realdiff("c-rd5");
        assert_eq!(rd.line(), "Your data: reads: 1 compared, 0 differ", "base's counts, not head's");
        assert_eq!(rd.verdict, Verdict::Same);
        let calls = rec.0.borrow();
        let ran: Vec<_> = calls.iter().filter(|(_, args)| args[0] == "run").collect();
        assert_eq!(ran.len(), 1, "{calls:?}");
        assert!(ran[0].0.ends_with("base"), "the script is run from base's checkout: {}", ran[0].0.display());
        assert!(ran[0].1[2].ends_with("/base") && ran[0].1[3].ends_with("/head"), "head is only an argument: {:?}", ran[0].1);
    }

    #[test]
    fn both_installs_are_asked_to_ignore_lifecycle_scripts() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, base, head) = fixture(tmp.path(), SUMMARY, 0);
        let rec = Rec::default();
        let got = run(&tmp.path().join("rd"), &Job { repo: &repo, base_sha: &base, sha: &head, folder: "r-1/v1".into() }, &rec);
        assert_eq!(got.verdict, Verdict::Same, "{got:?}");
        let calls = rec.0.borrow();
        let installs: Vec<_> = calls.iter().filter(|(_, args)| args[0] == "install").collect();
        assert_eq!(installs.len(), 2, "one in base, one in head: {calls:?}");
        assert!(installs[0].0.ends_with("base") && installs[1].0.ends_with("head"), "{calls:?}");
        for (cwd, args) in installs {
            assert_eq!(args, &["install", "--frozen-lockfile", "--ignore-scripts"], "in {}", cwd.display());
        }
    }

    #[test]
    fn a_base_with_no_realdiff_script_runs_nothing_of_heads() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("heads-script-ran");
        // Base has a package.json and no realdiff script; the version under review adds one.
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["config", "user.email", "t@t"]);
        sh(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("package.json"), r#"{"scripts":{"test":"x"}}"#).unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "base"]);
        let base = sh(&repo, &["rev-parse", "HEAD"]);
        std::fs::write(repo.join("package.json"), WITH_SCRIPT).unwrap();
        std::fs::write(repo.join("realdiff.sh"), heads_script(&marker)).unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "head brings a realdiff script"]);
        let head = sh(&repo, &["rev-parse", "HEAD"]);

        let root = tmp.path().join("rd");
        let rec = Rec::default();
        let got = run(&root, &Job { repo: &repo, base_sha: &base, sha: &head, folder: "r-1/v1".into() }, &rec);
        assert!(!marker.exists(), "head's script ran");
        assert_eq!(got.line(), "Your data: base can't be compared — base has no realdiff script");
        assert!(rec.0.borrow().is_empty(), "nothing is installed or run: {:?}", rec.0.borrow());
        assert!(!root.join("r-1/v1/base").exists() && !root.join("r-1/v1/head").exists(), "the worktrees go");
    }

    #[test]
    fn a_repository_not_turned_on_when_otto_runs_it_runs_nothing_and_is_settled() {
        use crate::apps::changes::tests::{r, repo, sh, submit_fix};
        let home = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-rd6", "a goal").unwrap();
        let repo = repo();
        std::fs::write(repo.main.join("package.json"), WITH_SCRIPT).unwrap();
        std::fs::write(repo.main.join("realdiff.sh"), BASES_SCRIPT).unwrap();
        on_base(&repo);
        let root = home.path().join("realdiff");
        let not_on = "Your data: not run — this repository isn't turned on for realdiff";

        // Never turned on: "pending" written straight into the index, as a wake could.
        crate::apps::changes::submit("c-rd6", &submit_fix(&repo, "t")).unwrap();
        crate::apps::changes::with_change(&r("c-rd6", 1), |_, _, c| {
            c.versions.last_mut().unwrap().realdiff = Some(Realdiff::pending());
            Ok(())
        })
        .unwrap();
        let rec = Rec::default();
        run_pending("c-rd6", &root, &rec);
        assert!(rec.0.borrow().is_empty(), "the runner was called for a repository nobody turned on: {:?}", rec.0.borrow());
        assert_ne!(latest_realdiff("c-rd6").verdict, Verdict::Pending, "settled, not left waiting");
        assert_eq!(latest_realdiff("c-rd6").line(), not_on);
        assert!(orphaned(&root, OffsetDateTime::now_utc() + time::Duration::days(1)).is_empty(), "and never retried");

        // Turned on at submit, off again by the time otto runs it.
        opt_in(&repo.main);
        std::fs::write(repo.wt.join("b.txt"), "ALPHA\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "and alpha"]);
        crate::apps::changes::submit("c-rd6", &submit_fix(&repo, "t")).unwrap();
        assert_eq!(latest_realdiff("c-rd6"), Realdiff::pending(), "marked on submit");
        save(repo.main.to_str().unwrap(), false).unwrap();
        run_pending("c-rd6", &root, &rec);
        assert!(rec.0.borrow().is_empty(), "the runner was called after it was turned off: {:?}", rec.0.borrow());
        assert_ne!(latest_realdiff("c-rd6").verdict, Verdict::Pending);
        assert_eq!(latest_realdiff("c-rd6").line(), not_on);
        assert!(orphaned(&root, OffsetDateTime::now_utc() + time::Duration::days(1)).is_empty());
    }

    #[test]
    fn a_base_that_isnt_on_the_base_branch_runs_nothing() {
        use crate::apps::changes::tests::{r, repo, sh, submit_fix};
        let home = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-rd7", "a goal").unwrap();
        let repo = repo();
        let marker = home.path().join("heads-script-ran");
        std::fs::write(repo.main.join("package.json"), WITH_SCRIPT).unwrap();
        std::fs::write(repo.main.join("realdiff.sh"), BASES_SCRIPT).unwrap();
        on_base(&repo);
        std::fs::write(repo.wt.join("realdiff.sh"), heads_script(&marker)).unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "my own realdiff"]);
        opt_in(&repo.main);
        crate::apps::changes::submit("c-rd7", &submit_fix(&repo, "t")).unwrap();
        // The index names the head's own commit as base, as a wake could write it: "base's script" would be head's.
        crate::apps::changes::with_change(&r("c-rd7", 1), |_, _, c| {
            let v = c.versions.last_mut().unwrap();
            v.base_sha = v.sha.clone();
            Ok(())
        })
        .unwrap();
        let rec = Rec::default();
        run_pending("c-rd7", &home.path().join("realdiff"), &rec);
        assert!(!marker.exists(), "head's script ran as base's");
        assert!(rec.0.borrow().is_empty(), "nothing is installed or run: {:?}", rec.0.borrow());
        assert_ne!(latest_realdiff("c-rd7").verdict, Verdict::Pending);
        assert_eq!(latest_realdiff("c-rd7").line(), "Your data: base can't be compared — base isn't on main");
    }
}
