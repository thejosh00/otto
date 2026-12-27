//! Installing after a landing on the otto repository.
//!
//! Once the landing step has put a commit on the base branch of *the otto repository* — the
//! checkout the installed otto's skills are linked to, whose history holds the commit this binary
//! was built from — it installs that commit: a clone of it (a clone carries no hooks), its
//! `install.sh`, detached in its own session so it outlives the agent and service it restarts.
//! The result record says `pending` until a later pass (the next step, or poke) reads how it went;
//! only then is the change marked landed and its author told, with how the install went.
//!
//! One install at a time (report 99). Two at once replace the same binary, restart the same
//! services and read each other's build files, and whichever finishes last wins, older commit or
//! not. So a landing made while another is being installed is recorded `waiting`. Once the running
//! one is over, the newest of those waiting is next, and any that the installed otto has by then
//! (`otto --version`, asked of the binary install.sh puts in place) is settled without an install
//! of its own.
//!
//! Only a landing the step itself pushes is installed. A pull request the lander records as merged
//! (`otto state change landed`) installs nothing: that runs inside the lander's wake, where a model
//! would be starting the install. The otto repository lands by a push, so every landing there is
//! covered; if it ever moves to pull requests, installing after a merge is built with that work.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{clean_git, first_line, run, write_result, LandResult};
use crate::apps::changes::ChangeRef;

pub const PENDING: &str = "pending";
/// Landed while another landing was being installed: its turn comes when that is over.
pub const WAITING: &str = "waiting";
pub const INSTALLED: &str = "installed";
pub const FAILED: &str = "failed";
pub const NOT_NEEDED: &str = "not needed";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Install {
    /// `pending`, `waiting`, `installed`, `failed`, `not needed`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The detached install's process, while it is pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The build it replaces had uncommitted changes: what `otto --version` said of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_dirty: Option<String>,
    /// After a failed install: which otto is in place now, as the installed binary itself says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<String>,
    /// Whether the main checkout was fast-forwarded, kept for the author's note.
    #[serde(default)]
    pub local_base: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    /// Not the checkout the installed otto came from: nothing is installed.
    NotOtto,
    /// The installed build is clean and already has the landed commit.
    UpToDate,
    Install {
        dirty: bool,
    },
}

/// The checkout the person's last `otto install --repo` linked the skills to.
pub(super) fn linked_checkout() -> Option<PathBuf> {
    let link = std::fs::read_link(crate::install::skills_dir().join("manage-pr")).ok()?;
    link.parent()?.parent()?.canonicalize().ok()
}

/// The commit the installed otto says it was built from (`-dirty` and all): the binary install.sh
/// replaces, wherever that is, asked now. The process asking may be an older build that a finished
/// install has replaced since it started, so its own commit doesn't answer this.
pub(super) fn installed_build() -> Option<String> {
    // As install.sh resolves it.
    let bin = std::env::var_os("OTTO_BIN_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/bin")))?;
    let mut cmd = Command::new(bin.join("otto"));
    cmd.arg("--version").stdin(Stdio::null());
    let said = run(cmd).ok()?;
    let build = said.split_once('(')?.1.split_once(')')?.0.trim().to_string();
    is_build(&build).then_some(build)
}

fn is_build(build: &str) -> bool {
    let commit = build.strip_suffix("-dirty").unwrap_or(build);
    commit.len() >= 7 && commit.chars().all(|c| c.is_ascii_hexdigit())
}

/// The installed build, or this one where there is none to ask.
pub(super) fn current_build() -> String {
    installed_build().unwrap_or_else(|| env!("OTTO_BUILD_COMMIT").to_string())
}

fn is_ancestor(repo: &Path, older: &str, newer: &str) -> bool {
    let mut cmd = clean_git();
    cmd.arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", older, newer]);
    run(cmd).is_ok()
}

/// Whether landing `sha` in `repo` is a landing on the otto repository that the installed build
/// (`build`: what `otto --version` names, `-dirty` and all) should be replaced after.
pub(super) fn decide(repo: &Path, linked: Option<&Path>, build: &str, sha: &str) -> Decision {
    let Ok(real) = repo.canonicalize() else {
        return Decision::NotOtto;
    };
    if linked != Some(real.as_path()) {
        return Decision::NotOtto;
    }
    let (commit, dirty) = match build.strip_suffix("-dirty") {
        Some(c) => (c, true),
        None => (build, false),
    };
    if !is_build(build) {
        return Decision::NotOtto;
    }
    let mut contains = clean_git();
    contains
        .arg("-C")
        .arg(&real)
        .args(["for-each-ref", "--count=1", "--contains", commit]);
    if !matches!(run(contains), Ok(out) if !out.trim().is_empty()) {
        return Decision::NotOtto;
    }
    if !dirty && is_ancestor(&real, sha, commit) {
        return Decision::UpToDate;
    }
    Decision::Install { dirty }
}

fn work_dir(result: &LandResult) -> PathBuf {
    super::dir()
        .join(&result.run)
        .join(format!("{}.install", result.n))
}

const SCRIPT: &str = r#"cd "$1" || exit 1
./install.sh --skills-repo "$2" >"$3/log" 2>&1
code=$?
echo "$code" >"$3/status.tmp" && mv "$3/status.tmp" "$3/status"
"#;

/// Its turn comes later: another landing is being installed.
pub(super) fn wait(local_base: bool) -> Install {
    Install {
        state: WAITING.to_string(),
        why: None,
        pid: None,
        replaced_dirty: None,
        left: None,
        local_base,
    }
}

/// Clone the landed commit and start its `install.sh`, detached. What comes back is `pending`
/// with the process, or `failed` with why it never started.
pub(super) fn start(
    result: &LandResult,
    repo: &Path,
    sha: &str,
    dirty: bool,
    local_base: bool,
) -> Install {
    let mut install = Install {
        state: FAILED.to_string(),
        why: None,
        pid: None,
        replaced_dirty: dirty.then(current_build),
        left: None,
        local_base,
    };
    let work = work_dir(result);
    let _ = std::fs::remove_dir_all(&work);
    let clone = work.join("otto");
    let started = (|| -> Result<u32, String> {
        std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
        let mut cmd = clean_git();
        cmd.args(["clone", "-q", "--no-checkout"])
            .arg(repo)
            .arg(&clone);
        run(cmd)
            .map_err(|e| format!("the landed commit couldn't be cloned: {}", first_line(&e)))?;
        let mut cmd = clean_git();
        cmd.arg("-C")
            .arg(&clone)
            .args(["checkout", "-q", "--detach", sha]);
        run(cmd).map_err(|e| {
            format!(
                "the landed commit couldn't be checked out: {}",
                first_line(&e)
            )
        })?;
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", SCRIPT, "otto-install"])
            .arg(&clone)
            .arg(repo)
            .arg(&work)
            .env_remove("CARGO_TARGET_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Its own session: restarting the agent or the service that started it doesn't take it down.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        cmd.spawn()
            .map(|child| child.id())
            .map_err(|e| format!("install.sh couldn't be started: {e}"))
    })();
    match started {
        Ok(pid) => {
            install.state = PENDING.to_string();
            install.pid = Some(pid);
        }
        Err(why) => install.why = Some(why),
    }
    install
}

fn alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 sends nothing; it only asks whether the process is there.
    let there = unsafe { libc::kill(pid, 0) } == 0;
    there || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Every landing whose install is in this state.
fn in_state(state: &str) -> Vec<LandResult> {
    let mut out = Vec::new();
    for run_dir in std::fs::read_dir(super::dir()).into_iter().flatten().flatten() {
        for file in std::fs::read_dir(run_dir.path()).into_iter().flatten().flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let result = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| serde_json::from_str::<LandResult>(&t).ok());
            out.extend(result.filter(|r| r.install.as_ref().is_some_and(|i| i.state == state)));
        }
    }
    out
}

/// Whether an install is under way, so the next has to wait. The caller holds the landing lock.
pub(super) fn under_way() -> bool {
    !in_state(PENDING).is_empty()
}

/// Whether this landing's install has said how it went, and only the record of it is to come.
pub(super) fn is_over(result: &LandResult) -> bool {
    work_dir(result).join("status").exists()
}

/// Every install still `pending`: finished if it has said how it went, failed if it died without
/// saying, left alone while it runs. Then, with none running, the next of those `waiting`. The
/// caller holds the landing lock.
pub(super) fn finish_pending(lander: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for mut result in in_state(PENDING) {
        let Some(mut install) = result.install.clone() else {
            continue;
        };
        let work = work_dir(&result);
        let status = || std::fs::read_to_string(work.join("status")).ok();
        let code = match status() {
            Some(code) => Some(code),
            None if install.pid.is_some_and(alive) => continue,
            // It may have finished between the two looks.
            None => status(),
        };
        match code.as_deref().map(str::trim) {
            Some("0") => install.state = INSTALLED.to_string(),
            Some(code) => {
                let log = std::fs::read_to_string(work.join("log")).unwrap_or_default();
                let last = log
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("");
                install.state = FAILED.to_string();
                install.why = Some(format!("install.sh exited {code}: {}", last.trim()));
            }
            None => {
                install.state = FAILED.to_string();
                install.why = Some("the install died before it finished".to_string());
            }
        }
        install.pid = None;
        result.install = Some(install);
        lines.push(settle(lander, result));
    }
    lines.extend(start_next(lander));
    // The change is landed now, and cleaning up after it is the lander's: the wake it wasn't given
    // when the landing was made.
    if !lines.is_empty() {
        let _ = crate::apps::changes::wake_lander(lander);
    }
    lines
}

/// With no install under way: settle each waiting landing the installed otto already has, and start
/// the newest of the rest. The others wait for that one, and are settled by it when it goes well;
/// when it fails without replacing the binary, the next newest gets its turn.
///
/// Each is looked at once a pass at most, and one is recorded as under way before it is started: a
/// record that can't be written (a full disk) must neither keep this going round with the landing
/// lock held nor leave an install running that nothing knows of.
fn start_next(lander: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for _ in 0..in_state(WAITING).len() {
        if under_way() {
            break;
        }
        let Some(mut result) = newest(in_state(WAITING)) else { break };
        let Some(mut install) = result.install.clone() else { break };
        let sha = landed_sha(&result);
        let repo = PathBuf::from(result.judged_on.repo.clone().unwrap_or_default());
        let build = current_build();
        match decide(&repo, linked_checkout().as_deref(), &build, &sha) {
            Decision::Install { dirty } => {
                let local_base = install.local_base;
                install.state = PENDING.to_string();
                result.install = Some(install);
                if write_result(&result).is_err() {
                    break;
                }
                install = start(&result, &repo, &sha, dirty, local_base);
            }
            Decision::UpToDate => {
                install.state = INSTALLED.to_string();
                install.why = Some(format!("the installed otto is {build}, which has this commit"));
            }
            Decision::NotOtto => {
                install.state = NOT_NEEDED.to_string();
                install.why = Some("this is no longer the checkout otto is installed from".to_string());
            }
        }
        let started = install.state == PENDING;
        result.install = Some(install);
        if started {
            let _ = write_result(&result);
        } else {
            lines.push(settle(lander, result));
        }
    }
    lines
}

fn landed_sha(result: &LandResult) -> String {
    result.pushed.clone().unwrap_or_else(|| result.head.clone())
}

/// The one whose commit has the others': they landed on one branch, one after another.
fn newest(results: Vec<LandResult>) -> Option<LandResult> {
    results.into_iter().reduce(|best, r| {
        let repo = PathBuf::from(r.judged_on.repo.clone().unwrap_or_default());
        if is_ancestor(&repo, &landed_sha(&best), &landed_sha(&r)) {
            r
        } else {
            best
        }
    })
}

/// Which otto a failed install left in place. install.sh replaces the binary partway through, so
/// its exit code alone doesn't say.
fn left_in_place(result: &LandResult) -> String {
    let repo = PathBuf::from(result.judged_on.repo.clone().unwrap_or_default());
    match installed_build() {
        None => "which otto is installed now couldn't be read".to_string(),
        Some(build) => {
            let commit = build.strip_suffix("-dirty").unwrap_or(&build);
            if is_ancestor(&repo, &landed_sha(result), commit) {
                format!("the installed otto is {build}, which has this commit, but what install.sh does after replacing it may not be done")
            } else {
                format!("the installed otto is still {build}, without this commit")
            }
        }
    }
}

/// What the author's note says of the install, after what it says of the main checkout.
pub(super) fn note(result: &LandResult) -> Option<String> {
    let install = result.install.as_ref()?;
    let checkout = (!install.local_base)
        .then(|| result.checkout.clone())
        .flatten();
    let said = match install.state.as_str() {
        INSTALLED => Some(match (&install.why, &install.replaced_dirty) {
            (Some(why), _) => why.clone(),
            (None, Some(was)) => format!(
                "otto installed this commit, replacing a build with uncommitted changes ({was})"
            ),
            (None, None) => "otto installed this commit".to_string(),
        }),
        FAILED => Some(format!(
            "installing this commit failed ({}): the landing stands, and {}",
            install.why.as_deref().unwrap_or("no reason recorded"),
            install.left.as_deref().unwrap_or("which otto is installed now wasn't checked")
        )),
        _ => None,
    };
    let parts: Vec<String> = checkout.into_iter().chain(said).collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// The install is over, one way or the other: keep the result, mark the change landed, tell its
/// author how the install went, and tell the person when it failed.
pub(super) fn settle(lander: &str, mut result: LandResult) -> String {
    if result.install.as_ref().is_some_and(|i| i.state == FAILED) {
        let left = left_in_place(&result);
        if let Some(install) = result.install.as_mut() {
            install.left = Some(left);
        }
    }
    let _ = write_result(&result);
    let _ = std::fs::remove_dir_all(work_dir(&result).join("otto"));
    let r = ChangeRef {
        run: result.run.clone(),
        n: result.n,
    };
    let sha = landed_sha(&result);
    let install = result.install.clone().expect("settled with an install");
    if let Ok(lander_dir) = crate::paths::run_dir(lander) {
        let _ = crate::state::journal(
            &lander_dir,
            "land-install",
            json!({"change": r.display(), "run": result.run, "n": result.n, "commit": sha, "state": install.state, "why": install.why}),
        );
    }
    if let Err(e) = crate::apps::changes::landed_by_step(
        lander,
        &r,
        &sha,
        install.local_base,
        note(&result).as_deref(),
    ) {
        eprintln!(
            "otto: {} landed at {} and couldn't be marked landed: {}",
            r.display(),
            crate::apps::changes::short_sha(&sha),
            e.message
        );
    }
    let short = crate::apps::changes::short_sha(&sha);
    if install.state == FAILED {
        let why = install.why.as_deref().unwrap_or("no reason recorded");
        let body = format!(
            "{} landed at {short}, and installing it failed: {why}.\n\nThe landing stands, and {}. The install's output is in {}. To install it yourself, run ./install.sh in the otto checkout.",
            r.display(),
            install.left.as_deref().unwrap_or("which otto is installed now wasn't checked"),
            work_dir(&result).join("log").display()
        );
        let _ = crate::apps::messages::send(
            lander,
            &crate::apps::messages::Outgoing {
                kind: crate::apps::messages::MessageKind::Update,
                title: "Installing otto after a landing failed",
                body: &body,
                draft: None,
                attachments: &[],
                output: None,
            },
        );
        format!("landing {}: installing {short} failed: {why}", r.display())
    } else if let Some(why) = &install.why {
        format!("landing {}: {short}: {why}", r.display())
    } else {
        format!("landing {}: installed {short}", r.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Never backwards: a clean build that already has the landed commit is left; a `-dirty` one
    /// is replaced; a build ahead of nothing is replaced; another checkout is not otto's.
    #[test]
    fn the_installed_build_is_only_replaced_by_something_newer_or_when_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let one = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "two"]);
        let two = git(&repo, &["rev-parse", "HEAD"]);
        let linked = Some(repo.as_path());
        assert_eq!(decide(&repo, linked, &two[..7], &one), Decision::UpToDate);
        assert_eq!(decide(&repo, linked, &two[..7], &two), Decision::UpToDate);
        assert_eq!(
            decide(&repo, linked, &format!("{}-dirty", &two[..7]), &one),
            Decision::Install { dirty: true }
        );
        assert_eq!(
            decide(&repo, linked, &one[..7], &two),
            Decision::Install { dirty: false }
        );
        assert_eq!(decide(&repo, None, &one[..7], &two), Decision::NotOtto);
        assert_eq!(
            decide(&repo, Some(Path::new("/elsewhere")), &one[..7], &two),
            Decision::NotOtto
        );
        assert_eq!(
            decide(&repo, linked, "commit unknown", &two),
            Decision::NotOtto
        );
        assert_eq!(decide(&repo, linked, "1234567", &two), Decision::NotOtto);
    }
}
