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
    /// Exit 3: base can't be compared.
    CantCompare,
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
    opted_in.iter().any(|r| Path::new(r) == repo) && has_script(repo)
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

/// Runs `bun …` with the environment otto has (outside any wake's sandbox).
pub struct Bun;

impl Runner for Bun {
    fn run(&self, cwd: &Path, args: &[&str]) -> (Option<i32>, String) {
        match std::process::Command::new("bun").args(args).current_dir(cwd).stdin(std::process::Stdio::null()).output() {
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

/// Claims the version: true once, ever, for a folder.
pub fn claim(root: &Path, folder: &str) -> bool {
    let dir = root.join(folder);
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join("claimed")).is_ok()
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

fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new("git").args(args).current_dir(dir).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Runs one version's realdiff: base and head worktrees, an install in each, the script, and what
/// `summary.txt` says. The worktrees are removed after; `out/` (summary and detail) stays.
pub fn run(root: &Path, job: &Job, runner: &dyn Runner) -> Realdiff {
    let dir = root.join(&job.folder);
    let (base, head, out) = (dir.join("base"), dir.join("head"), dir.join("out"));
    let result = (|| {
        std::fs::create_dir_all(&out).map_err(|e| failed(None, vec![format!("couldn't make {}: {e}", out.display())]))?;
        for (path, sha) in [(&base, job.base_sha), (&head, job.sha)] {
            let p = path.display().to_string();
            git(job.repo, &["worktree", "add", "--detach", "--force", &p, sha]).map_err(|e| failed(None, last_lines(&format!("couldn't check out {sha}: {e}"))))?;
            let (code, said) = runner.run(path, &["install", "--frozen-lockfile"]);
            if code != Some(0) {
                return Err(failed(None, last_lines(&format!("bun install failed in {p}\n{said}"))));
            }
        }
        let (code, said) = runner.run(&head, &["run", "realdiff", &base.display().to_string(), &head.display().to_string(), &out.display().to_string()]);
        let summary = std::fs::read_to_string(out.join("summary.txt")).ok();
        let detail = Some(out.join("detail").display().to_string());
        Ok(match (code, summary) {
            (Some(0), Some(s)) => Realdiff { verdict: Verdict::Same, counts: counts(&s), detail, last: Vec::new() },
            (Some(1), Some(s)) => Realdiff { verdict: Verdict::Differs, counts: counts(&s), detail, last: Vec::new() },
            (Some(3), s) => Realdiff { verdict: Verdict::CantCompare, counts: None, detail, last: last_lines(s.as_deref().unwrap_or(&said)) },
            (_, s) => failed(detail, last_lines(s.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&said))),
        })
    })();
    for path in [&base, &head] {
        if path.exists() {
            let _ = git(job.repo, &["worktree", "remove", "--force", &path.display().to_string()]);
        }
    }
    let _ = git(job.repo, &["worktree", "prune"]);
    result.unwrap_or_else(|e| e)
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
        assert!(claim(tmp.path(), "r-1/v1"));
        assert!(!claim(tmp.path(), "r-1/v1"), "never twice");
        assert!(claim(tmp.path(), "r-1/v2"));
    }

    #[test]
    fn folders_older_than_14_days_are_removed() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(claim(tmp.path(), "r-1/v1"));
        let now = OffsetDateTime::now_utc();
        assert!(sweep(tmp.path(), now + time::Duration::days(13)).is_empty(), "13 days on, kept");
        assert_eq!(sweep(tmp.path(), now + time::Duration::days(15)).len(), 1, "15 days on, gone");
        assert!(!tmp.path().join("r-1").exists(), "and its empty change folder");
    }
}
