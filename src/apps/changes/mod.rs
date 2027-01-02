//! Changes: code a run wrote, handed back to be landed.
//!
//! Before this, every run that wrote code invented its own way of giving it back — a branch and a
//! message naming the script to ship it with, a worktree and "merge it from the main checkout", a
//! gate with the diff pasted into an output — and each left the last mile to the person. A change
//! is that hand-back made one thing. A wake commits on a branch and submits it (`otto state change
//! submit`); the person decides on one page (`otto changes`, the web's Changes); and a run of its
//! own, the **lander**, lands what was approved and cleans up after it: it rebases and tests, and asks
//! otto to push (`crate::apps::changes::landing`), which no run does to a base branch itself.
//!
//! - **A change doesn't stop its run.** Submitting is not a gate: the run goes on with its next
//!   piece of work, and whatever happens to the change reaches it as a note about it (`about change 3@v2 (landed)`, in the note's header).
//! - **What is approved is a snapshot.** The patch is kept as it was submitted, so the page shows
//!   exactly what will land, and an approval names the version, its commit and its `git patch-id`.
//!   Just before it pushes, the lander checks the commit against that (`check`): the same commit,
//!   or a clean rebase of the same patch onto a base that moved. Anything else goes back to the
//!   person to look at again.
//! - **Every change says whose move it is** — the person's, its author's, the lander's, or no one's
//!   once it is over (`Move`). Many changes stay easy to follow that way: what waits on you is one
//!   list, and nothing else asks for your attention.
//!
//! On disk, with the run that wrote it: `changes/index.json` is everything but the text;
//! `changes/<n>-<key>/v<k>.patch` is each version's patch and `v<k>.summary.md` what its author
//! said about it, both verbatim, with the whole of it in `v<k>.md` when that is over a page and the
//! summary is what the page opens on; `v<k>.evidence/` is a copy of what its author showed it works
//! with — screenshots and transcripts — taken when it was submitted (`Evidence`). A witness's report
//! on a version isn't here: it is with the run that filed it (`witness`).

pub mod agents;
pub mod approvals;
pub mod cleanup;
pub mod command;
pub mod decide;
pub mod human;
pub mod landing;
pub mod projects;
pub mod realdiff;
pub mod witness;

use crate::clock::Timestamp;
use crate::error::OttoError;
use crate::event::WakeCause;
use crate::state::{NoteAbout, NoteAboutKind, NoteFrom, RunState};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The changes app: what it gives the kernel (`crate::app::App`).
pub struct Changes;

impl crate::app::App for Changes {
    fn after_wake(&self, run_id: &str) {
        // The lander asked for something to be landed: otto does it here, outside the wake.
        landing::after_wake(run_id);
        // A version that asked for realdiff: here too, outside the wake and its sandbox.
        realdiff::after_wake(run_id);
    }
    fn before_poke(&self) -> Result<Vec<String>, String> {
        // The system agents are made on poke because poke is the one thing sure to run.
        agents::ensure().map_err(|e| format!("couldn't check on the system agents: {e}"))
    }
    fn at_done(&self, run_id: &str) -> Result<(), OttoError> {
        warn_open_at_done(run_id)
    }
    fn name(&self) -> &'static str {
        "changes"
    }

    /// `changes` when the run has repos, or ever submitted a change or took a repo lock.
    fn modules(&self, state: &RunState, seen: &crate::wake::select::Seen) -> Vec<&'static str> {
        let ever = seen.journal.iter().any(|v| matches!(v.get("event").and_then(serde_json::Value::as_str), Some("change-submitted" | "lock-acquired")));
        if !state.launcher.repos.is_empty() || ever { vec!["changes"] } else { Vec::new() }
    }

    fn notices(&self, run_dir: &Path, _state: &RunState) -> Vec<crate::notify::Notice> {
        notices_of(run_dir)
    }

    /// The backstop for the landing step: the lander asked for something to be landed and the
    /// wake's parent never got to it (it was killed).
    fn poke_pass(&self) -> Vec<String> {
        let mut lines = landing::backstop();
        // And for realdiff: a version whose wake's parent died before running it.
        lines.extend(realdiff::backstop(&crate::liveness::LockLiveness, &realdiff::start_detached));
        lines
    }

    fn grants(&self, state: &RunState) -> Vec<String> {
        agents::grants(state)
    }
}

/// A notice for each change of the run waiting on the person's review, one per version: a change
/// sent back and handed back again is new to review. Kept apart from `due`, which reads only
/// `run.json`: changes are in their own index.
pub fn notices_of(run_dir: &std::path::Path) -> Vec<crate::notify::Notice> {
    let now = crate::clock::now();
    let mut notices = Vec::new();
    for c in index_or_empty(run_dir).changes {
        let title = crate::exec::truncate(&c.title, crate::notify::DETAIL_MAX_CHARS);
        if c.whose_move() == Move::You {
            let (what, message) = if c.replies.iter().any(|r| r.state == ReplyState::Draft) {
                ("reply", format!("A reply to post: {title}"))
            } else {
                match c.state {
                    ChangeState::ReadyToMerge => ("merge", format!("Ready to merge: {title}")),
                    ChangeState::NeedsYou => ("ask", format!("Asks you about {title}")),
                    _ => ("review", format!("Code to review: {title}")),
                }
            };
            notices.push(crate::notify::Notice { key: format!("{}{}@v{}:{what}", crate::notify::CHANGE_KEY, c.n, c.latest().k), message: format!("{message}. otto changes") });
        }
        if let Some(why) = stuck(&c, now) {
            notices.push(crate::notify::Notice { key: format!("{}{}:stuck:{}", crate::notify::CHANGE_KEY, c.n, c.state_at), message: format!("Stuck: {title} — {why}. otto changes") });
        }
    }
    notices
}

pub const CHANGES_DIR: &str = "changes";
pub const INDEX_FILE: &str = "changes/index.json";
/// A change's title is a line in a list.
pub const TITLE_MAX_CHARS: usize = 120;
/// What the author says about a version: what and why, then the risk. A page, not a history.
pub const SUMMARY_MAX_BYTES: usize = 16 * 1024;
/// The longest description GitHub takes on a pull request, in characters.
pub const PR_BODY_MAX_CHARS: usize = 65536;
/// A patch past this is kept as its stat only; the page says how to read it in the repo.
pub const PATCH_MAX_BYTES: usize = 1024 * 1024;
/// Changed lines past which a change is flagged large: one concern a change reviews quickly.
pub const LARGE_LINES: u32 = 400;
/// What the tests said, in a line or two.
pub const TESTS_MAX_CHARS: usize = 300;
/// Evidence is what a person looks at in a few minutes: a handful of screenshots and transcripts.
pub const EVIDENCE_MAX_FILES: usize = 40;
pub const EVIDENCE_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
pub const EVIDENCE_MAX_BYTES: u64 = 50 * 1024 * 1024;
/// How much of a text file of evidence the change shows inline; past that, it is a link.
const EVIDENCE_SHOW_MAX_BYTES: usize = 64 * 1024;
/// What evidence may be: pictures a browser shows, and text. Nothing a browser would run.
const EVIDENCE_IMAGE: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];
const EVIDENCE_TEXT: &[&str] = &["txt", "log", "md", "json"];
/// What a person or the lander says about a change when they move it on: it goes to the author in
/// a note, with room left for the lines around it.
pub const SAY_MAX_BYTES: usize = 3072;
/// A finished change stays in "done this week" for this long.
pub const DONE_SHOWN_DAYS: i64 = 7;
/// The opening a note about a change had before plan v3 2.6 put it in the note's `about`. New notes
/// don't write it; readers still tell an older note by it, for good (2.3).
pub const NOTE_ABOUT_PREFIX: &str = "About change ";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeState {
    /// Submitted, waiting for the person to decide.
    Review,
    /// Someone asked for changes; its author is making them.
    Revising,
    /// The person approved it, and it waits for the lander.
    Approved,
    /// The lander has it in hand.
    Landing,
    /// It is on its base branch.
    Landed,
    /// Not wanted: the person dropped it, or its author withdrew it.
    Dropped,
    /// Its pull request is open, waiting on reviewers and CI.
    PrOpen,
    /// Its pull request is approved and passing, and merging it is the person's to say.
    ReadyToMerge,
    /// Its author asked the person something about it, and waits for the answer.
    NeedsYou,
    /// Its pull request was merged.
    Merged,
    /// Its pull request was closed without merging.
    Closed,
}

impl ChangeState {
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeState::Review => "review",
            ChangeState::Revising => "revising",
            ChangeState::Approved => "approved",
            ChangeState::Landing => "landing",
            ChangeState::Landed => "landed",
            ChangeState::Dropped => "dropped",
            ChangeState::PrOpen => "pr-open",
            ChangeState::ReadyToMerge => "ready-to-merge",
            ChangeState::NeedsYou => "needs-you",
            ChangeState::Merged => "merged",
            ChangeState::Closed => "closed",
        }
    }

    /// Landed, merged, dropped or closed: nothing more happens to the change itself, only
    /// cleaning up after it.
    pub fn is_over(self) -> bool {
        matches!(self, ChangeState::Landed | ChangeState::Dropped | ChangeState::Merged | ChangeState::Closed)
    }
}

/// Whose move it is. The person's is the only list they have to act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Move {
    You,
    Author,
    Lander,
    /// Its pull request needs looking after: CI failing.
    Babysitter,
    /// Its pull request waits on someone reviewing it.
    Reviewers,
    /// Its pull request waits on CI.
    Ci,
    Nobody,
}

pub use crate::config::LandMode;
pub use projects::{delete_process, resolve_project, save_project};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Index {
    /// In the order submitted.
    #[serde(default)]
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    /// Its number within the run: `3/2` is the run's second change.
    pub n: u32,
    /// What the run calls it; the same key again is its next version. The branch, by default.
    pub key: String,
    /// The latest version's title.
    pub title: String,
    /// The repository's main checkout, absolute.
    pub repo: String,
    /// The branch it lands on.
    pub base: String,
    pub branch: String,
    /// Where its author works on it, when it has a worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    pub state: ChangeState,
    /// When it entered its state: how long the move has been whoever's it is.
    pub state_at: Timestamp,
    pub versions: Vec<ChangeVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<Landed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleaned: Option<Cleaned>,
    /// Its pull request, once the lander has opened one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<Pr>,
    /// Replies to reviewers its author drafted; posting one is the person's to say.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<Reply>,
    /// What its author asked the person about it, and their answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<Ask>,
    /// Everything that happened to it, oldest first, whoever did it.
    #[serde(default)]
    pub timeline: Vec<Moment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeVersion {
    pub k: u32,
    pub sha: String,
    /// Where it branched from its base: what the patch is against.
    pub base_sha: String,
    /// `git patch-id --stable` of the whole patch: the same after a clean rebase.
    pub patch_id: String,
    pub at: Timestamp,
    /// `author`; `lander` for a rebase the lander made; `babysitter` for a fix it made on the pull
    /// request without the person (`fix`).
    pub by: String,
    /// The babysitter's word for why its fix is within what the person allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<u32>,
    /// The patch, relative to the run directory; `None` when it was too big to keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    pub patch_bytes: u64,
    pub commits: u32,
    pub stat: Stat,
    /// What its author said about it, relative to the run directory: what a person reads first.
    pub summary: String,
    /// The whole of what its author said, when `summary` is a summary of it: relative to the run
    /// directory. Changes from before this have none, nor does one whose summary says it all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// How long `file` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<u32>,
    /// What its pull request says, relative to the run directory: for a reviewer who sees only the
    /// repository, so none of how otto got there. Without one, its pull request says `file` or `summary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_file: Option<String>,
    /// What the tests said, in the author's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<String>,
    /// What its author showed it works with: copies, so what the person saw stays with the version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    /// Why its author has none to show, in their words. Versions from before this have neither, and
    /// neither does a babysitter's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_evidence: Option<String>,
    /// What the repository's `realdiff` said about this version, for a repository that asked for it
    /// (`realdiff`): pending from its submit until otto runs it after the wake. Only an author's
    /// version is ever marked; the lander's and the babysitter's never are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realdiff: Option<realdiff::Realdiff>,
}

/// One file of evidence: a screenshot, a transcript, tests failing before and passing after.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Evidence {
    /// Its name as the author gave it: relative to the folder it came from (`screenshots/home-after.png`).
    pub name: String,
    /// The copy, relative to the run directory.
    pub path: String,
    pub bytes: u64,
    pub kind: EvidenceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceKind {
    Image,
    Text,
}

impl Evidence {
    /// What to say it is when it's served.
    pub fn content_type(&self) -> &'static str {
        match self.name.rsplit('.').next().map(str::to_ascii_lowercase).as_deref() {
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            Some("json") => "application/json; charset=utf-8",
            _ => "text/plain; charset=utf-8",
        }
    }
}

/// A file of evidence found, not yet copied.
#[derive(Debug, Clone)]
pub struct Found {
    pub name: String,
    pub from: PathBuf,
    pub bytes: u64,
    pub kind: EvidenceKind,
}

fn evidence_kind(name: &str) -> Option<EvidenceKind> {
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    if EVIDENCE_IMAGE.contains(&ext.as_str()) {
        Some(EvidenceKind::Image)
    } else if EVIDENCE_TEXT.contains(&ext.as_str()) {
        Some(EvidenceKind::Text)
    } else {
        None
    }
}

/// Find the evidence the author named: each a file, or a folder of them (dotfiles skipped). Checked
/// here, before anything is written: links are refused (evidence is copied, and a link could copy
/// what was never meant to leave), and so are kinds a browser would run, and too much of it.
pub fn find_evidence(given: &[PathBuf]) -> Result<Vec<Found>, OttoError> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<Found>) -> Result<(), OttoError> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| OttoError::usage(format!("--evidence {}: {e}", dir.display())))?
            .filter_map(Result::ok)
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let p = e.path();
            let meta = std::fs::symlink_metadata(&p)?;
            if meta.is_dir() {
                walk(root, &p, out)?;
            } else {
                let name = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
                out.push(one(&p, &meta, name)?);
            }
        }
        Ok(())
    }
    fn one(p: &Path, meta: &std::fs::Metadata, name: String) -> Result<Found, OttoError> {
        if meta.file_type().is_symlink() {
            return Err(OttoError::usage(format!("--evidence {}: a link — copy the file itself in", p.display())));
        }
        if !meta.is_file() {
            return Err(OttoError::usage(format!("--evidence {}: not a file", p.display())));
        }
        let kind = evidence_kind(&name).ok_or_else(|| {
            OttoError::usage(format!(
                "--evidence {}: evidence is pictures ({}) or text ({})",
                p.display(),
                EVIDENCE_IMAGE.join(", "),
                EVIDENCE_TEXT.join(", ")
            ))
        })?;
        if meta.len() > EVIDENCE_MAX_FILE_BYTES {
            return Err(OttoError::usage(format!("--evidence {}: over {} MB — a screenshot or a transcript, not a recording", p.display(), EVIDENCE_MAX_FILE_BYTES / (1024 * 1024))));
        }
        Ok(Found { name, from: p.to_path_buf(), bytes: meta.len(), kind })
    }
    let mut found = Vec::new();
    for g in given {
        let meta = std::fs::symlink_metadata(g).map_err(|_| OttoError::usage(format!("--evidence {}: no such file or folder", g.display())))?;
        if meta.is_dir() {
            walk(g, g, &mut found)?;
        } else {
            let name = g.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            found.push(one(g, &meta, name)?);
        }
    }
    if !given.is_empty() && found.is_empty() {
        return Err(OttoError::usage("--evidence: nothing in it — the screenshots or transcripts weren't written where you said"));
    }
    let mut names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
    names.sort_unstable();
    if let Some(w) = names.windows(2).find(|w| w[0] == w[1]) {
        return Err(OttoError::usage(format!("--evidence: two files are called {} — name them apart, or give their folder", w[0])));
    }
    if found.len() > EVIDENCE_MAX_FILES {
        return Err(OttoError::usage(format!("--evidence: {} files, and a person looks at no more than {EVIDENCE_MAX_FILES} — keep what proves the change", found.len())));
    }
    let total: u64 = found.iter().map(|f| f.bytes).sum();
    if total > EVIDENCE_MAX_BYTES {
        return Err(OttoError::usage(format!("--evidence: {} MB in all, over {} MB", total / (1024 * 1024), EVIDENCE_MAX_BYTES / (1024 * 1024))));
    }
    Ok(found)
}

/// Copy what was found in beside the version it is for.
fn keep_evidence(run_dir: &Path, dir: &str, k: u32, found: &[Found]) -> Result<Vec<Evidence>, OttoError> {
    let mut kept = Vec::with_capacity(found.len());
    for f in found {
        let rel = format!("{dir}/v{k}.evidence/{}", f.name);
        let to = run_dir.join(&rel);
        if let Some(parent) = to.parent() {
            crate::state::links::refuse_links(parent)?;
            std::fs::create_dir_all(parent)?;
        }
        crate::state::links::refuse_links(&to)?;
        std::fs::copy(&f.from, &to).map_err(|e| OttoError::new(format!("could not keep {}: {e}", f.from.display()), 4))?;
        kept.push(Evidence { name: f.name.clone(), path: rel, bytes: f.bytes, kind: f.kind });
    }
    Ok(kept)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stat {
    pub files: Vec<FileStat>,
    pub add: u32,
    pub del: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStat {
    pub path: String,
    /// `None` for a binary file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub del: Option<u32>,
}

/// The person's approval, bound to the version it was given for.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    pub mode: LandMode,
    /// The version that lands. As a pull request, each new version its author submits is pushed
    /// to it without asking again: the pull request is where it is reviewed.
    pub version: u32,
    pub sha: String,
    pub patch_id: String,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// As a pull request: merge it once it is approved and passing, without asking again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merge_when_ready: bool,
    /// The person said to merge its pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_asked: Option<Timestamp>,
    /// The process its repository followed when it was approved (`crate::config::Process`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// That process's words on how a change lands, as they were then: changing the process later
    /// doesn't change how an approved change lands. None when the person chose the other way of
    /// landing this one, because those words are about the way they didn't choose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land: Option<String>,
    /// The person chose how this one lands, rather than its process.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overridden: bool,
    /// As a pull request: what the babysitter may change on it without the person, in their words
    /// (`crate::config::Process::allow_changes`). From its process when approved; the person can
    /// change it after (`allow`). `None` is nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_changes: Option<String>,
}

/// How the person said a change lands, instead of as its process says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct How {
    pub mode: LandMode,
    pub merge_when_ready: bool,
}

/// A change's pull request, as the lander last saw it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pr {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
    pub opened_at: Timestamp,
    /// The commit its branch has, as the lander last pushed it.
    pub head: String,
    /// GitHub merges it itself once it is approved and passing (`gh pr merge --auto`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_merge: bool,
    /// `pending`, `passing` or `failing`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<String>,
    /// `approved`, `changes-requested`, `waiting`, or `none` when nobody has to review it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    /// `clean`, `behind` or `conflicting`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mergeable: Option<String>,
    /// The pull request's `updatedAt` when the lander last looked: anything newer is news.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReplyState {
    /// Drafted by its author; waits on the person.
    Draft,
    /// The person said to post it; waits on the lander.
    Post,
    Posted,
}

/// A reply to a reviewer's comment on a change's pull request.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    /// The comment it answers: its id, or its link.
    pub comment: String,
    pub text: String,
    pub at: Timestamp,
    pub state: ReplyState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posted_at: Option<Timestamp>,
}

/// What a change's author asked the person, without stopping its run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ask {
    /// The babysitter, by run id, when it asked rather than the change's author: the answer goes to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<Timestamp>,
    /// Where the change stood when its author asked, kept only until it next moves for another
    /// reason. `Review`, on an answered question, is what lets the same commit again put it back in
    /// review: the answer changed nothing, and nobody has asked for anything since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_in: Option<ChangeState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Landed {
    /// The commit now on the base branch.
    pub sha: String,
    pub at: Timestamp,
    /// Whether the main checkout's own base branch has it too, or only the remote does.
    pub local_base: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cleaned {
    pub at: Timestamp,
    /// What was left behind on purpose, and why: a worktree with uncommitted work in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<String>,
}

/// One thing that happened to a change.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Moment {
    pub at: Timestamp,
    /// `author`, `you` or `lander`.
    pub by: String,
    pub what: String,
}

impl Change {
    pub fn latest(&self) -> &ChangeVersion {
        self.versions.last().expect("a change has at least one version")
    }

    pub fn version(&self, k: u32) -> Option<&ChangeVersion> {
        self.versions.iter().find(|v| v.k == k)
    }

    /// Whose move it is. Over and cleaned up, no one's; over and not yet, the lander's. A reply
    /// drafted for a reviewer makes an open pull request the person's move too.
    pub fn whose_move(&self) -> Move {
        if self.state.is_over() {
            return if self.cleaned.is_none() { Move::Lander } else { Move::Nobody };
        }
        let replies = |s: ReplyState| self.replies.iter().any(|r| r.state == s);
        if replies(ReplyState::Draft) {
            return Move::You;
        }
        match self.state {
            ChangeState::Review | ChangeState::NeedsYou => Move::You,
            ChangeState::Revising => Move::Author,
            ChangeState::Approved | ChangeState::Landing => Move::Lander,
            _ if replies(ReplyState::Post) || self.decision.as_ref().is_some_and(|d| d.merge_asked.is_some()) => Move::Lander,
            ChangeState::ReadyToMerge => Move::You,
            _ => match self.pr.as_ref().and_then(|p| p.ci.as_deref()) {
                Some("pending") => Move::Ci,
                Some("failing") => Move::Babysitter,
                _ => Move::Reviewers,
            },
        }
    }

    fn dir(&self) -> String {
        format!("{CHANGES_DIR}/{}-{}", self.n, self.key)
    }

    fn moment(&mut self, by: &str, what: impl Into<String>) {
        self.timeline.push(Moment { at: Timestamp::now(), by: by.to_string(), what: what.into() });
    }

    fn enter(&mut self, state: ChangeState) {
        self.state = state;
        self.state_at = Timestamp::now();
        // Whatever moved it, where it stood when its author asked is no longer where it came from.
        // Asking and answering put it back themselves.
        if let Some(ask) = self.ask.as_mut() {
            ask.asked_in = None;
        }
    }

    /// The latest ask that sent it back to its author was the person's, not a reviewer's or the lander's.
    fn sent_back_by_person(&self) -> bool {
        self.timeline.iter().rev().find_map(|m| match m.by.as_str() {
            "you" if m.what.starts_with("asked for changes: ") => Some(true),
            "reviewer" => Some(false),
            "lander" if m.what.starts_with("couldn't land it: ") => Some(false),
            _ => None,
        }) == Some(true)
    }

    /// Its author's question was answered, it was in review when they asked, and nothing has moved
    /// it since: the same commit again is them saying it stands as it is.
    fn stands_after_answer(&self) -> bool {
        self.state == ChangeState::Revising
            && self.ask.as_ref().is_some_and(|a| a.by.is_none() && a.answer.is_some() && a.asked_in == Some(ChangeState::Review))
    }
}

// ---------------------------------------------------------------------------
// The index
// ---------------------------------------------------------------------------

pub fn read_index(run_dir: &Path) -> Result<Index, OttoError> {
    match crate::state::links::read_to_string(run_dir.join(INDEX_FILE)) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| OttoError::conflict(format!("{INDEX_FILE} is not valid: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Index::default()),
        Err(e) => Err(e.into()),
    }
}

/// For views: an unreadable index shows as no changes rather than failing the whole page.
pub fn index_or_empty(run_dir: &Path) -> Index {
    read_index(run_dir).unwrap_or_default()
}

fn write_index(run_dir: &Path, index: &Index) -> Result<(), OttoError> {
    std::fs::create_dir_all(run_dir.join(CHANGES_DIR))?;
    crate::state::write_atomic(&run_dir.join(INDEX_FILE), &(serde_json::to_string_pretty(index)? + "\n"))
}

/// `3/2`, or `otto-feedback/2`: a run (anything `resolve_run_id` takes) and a change's number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRef {
    pub run: String,
    pub n: u32,
}

impl ChangeRef {
    pub fn parse(text: &str) -> Result<Self, OttoError> {
        let text = text.trim();
        let (run, n) = text.rsplit_once('/').ok_or_else(|| {
            OttoError::usage(format!("{text:?}: a change is <run>/<number>, like 3/2 or otto-feedback/2 — `otto changes` lists them"))
        })?;
        let n = n.trim_start_matches('#').parse::<u32>().map_err(|_| OttoError::usage(format!("{text:?}: the part after / is the change's number")))?;
        Ok(ChangeRef { run: crate::paths::resolve_run_id(run)?, n })
    }

    /// How a person types it back: the run's short id, then the number.
    pub fn display(&self) -> String {
        format!("{}/{}", crate::paths::short_id(&self.run), self.n)
    }
}

/// Run `f` on change `r` with its run locked, and write the index back if it succeeds.
fn with_change<T>(r: &ChangeRef, f: impl FnOnce(&Path, &mut RunState, &mut Change) -> Result<T, OttoError>) -> Result<T, OttoError> {
    crate::state::transaction(&r.run, |path, state| {
        let mut index = read_index(path)?;
        let change = index
            .changes
            .iter_mut()
            .find(|c| c.n == r.n)
            .ok_or_else(|| OttoError::not_found(format!("{} has no change {}", state.label(), r.n)))?;
        let out = f(path, state, change)?;
        write_index(path, &index)?;
        Ok(out)
    })
}

// ---------------------------------------------------------------------------
// git
// ---------------------------------------------------------------------------

fn git_raw(dir: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
    git_run(dir, args, input, None)
}

/// With `index`, git works on that index file rather than the repository's own.
fn git_run(dir: &Path, args: &[&str], input: Option<&[u8]>, index: Option<&Path>) -> Result<Vec<u8>, String> {
    use std::io::Write as _;
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    // A person's git config can page, colour or run an external diff; none of that belongs in a
    // patch someone reviews.
    cmd.env("GIT_PAGER", "cat").env("GIT_EXTERNAL_DIFF", "").env("GIT_TERMINAL_PROMPT", "0");
    cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    cmd.stdin(if input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() });
    let mut child = cmd.spawn().map_err(|e| format!("cannot run git: {e}"))?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().expect("stdin is piped");
        // patch-id reads all of it before it writes, so writing first can't deadlock.
        stdin.write_all(input).map_err(|e| format!("cannot write to git: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("git failed: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if said.is_empty() { format!("git {} failed", args.join(" ")) } else { said })
    }
}

/// Trimmed at the end only: `status --porcelain` starts a line with a space that means something.
pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_raw(dir, args, None).map(|out| String::from_utf8_lossy(&out).trim_end().to_string())
}

fn ok(dir: &Path, args: &[&str]) -> bool {
    git(dir, args).is_ok()
}

/// The repository's main checkout, from it or from any of its worktrees.
pub fn main_repo(repo: &Path) -> Result<PathBuf, OttoError> {
    // Relative to `repo` when git says it relative (`--path-format=absolute` is git 2.31; macOS has older).
    let common = git(repo, &["rev-parse", "--git-common-dir"])
        .map_err(|e| OttoError::usage(format!("--repo {}: not a git repository ({e})", repo.display())))?;
    let common = repo.join(common);
    let common = common.canonicalize().unwrap_or(common);
    let top = if common.file_name().is_some_and(|n| n == ".git") { common.parent().map(Path::to_path_buf).unwrap_or(common) } else { common };
    Ok(top.canonicalize().unwrap_or(top))
}

/// The branch a change lands on when its author didn't say: the remote's default, else `main`,
/// else `master`.
pub fn default_base(repo: &Path) -> Option<String> {
    if let Ok(head) = git(repo, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        if let Some(b) = head.strip_prefix("origin/") {
            return Some(b.to_string());
        }
    }
    ["main", "master"].into_iter().find(|b| ok(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{b}")])).map(str::to_string)
}

/// Where the base branch is, as far as this checkout knows: the remote's copy when there is a
/// remote, which is what landing means; else the local branch, for a repo with no remote.
///
/// The remote's copy is a tracking ref, and it lags: otto's landing pushes to the remote's URL from
/// a repository of its own, which moves the remote and not this ref. So when the local branch
/// holds everything the tracking ref does and more, the local branch is where the base is. When
/// they have diverged, or the tracking ref is ahead, it is the tracking ref as before.
pub fn base_ref(repo: &Path, base: &str) -> String {
    let (remote, local) = (format!("refs/remotes/origin/{base}"), format!("refs/heads/{base}"));
    if !ok(repo, &["rev-parse", "--verify", "--quiet", &remote]) {
        return base.to_string();
    }
    let ahead = ok(repo, &["rev-parse", "--verify", "--quiet", &local])
        && rev(repo, &local).ok() != rev(repo, &remote).ok()
        && ok(repo, &["merge-base", "--is-ancestor", &remote, &local]);
    if ahead { local } else { format!("origin/{base}") }
}

pub(crate) fn rev(repo: &Path, what: &str) -> Result<String, OttoError> {
    git(repo, &["rev-parse", "--verify", "--quiet", &format!("{what}^{{commit}}")]).map_err(|_| OttoError::usage(format!("{what}: no such commit in {}", repo.display())))
}

/// The worktree a branch is checked out in, when it is.
pub fn worktree_of(repo: &Path, branch: &str) -> Option<String> {
    let list = git(repo, &["worktree", "list", "--porcelain"]).ok()?;
    let want = format!("branch refs/heads/{branch}");
    let mut path = None;
    for line in list.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(p.to_string());
        } else if line == want {
            return path;
        }
    }
    None
}

fn branch_exists(repo: &Path, branch: &str) -> bool {
    ok(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")])
}

/// What a version is: its patch against where it branched, the patch's id, and its stat.
struct Snapshot {
    base_sha: String,
    patch: Vec<u8>,
    patch_id: String,
    stat: Stat,
    commits: u32,
}

fn snapshot(repo: &Path, base_ref: &str, sha: &str) -> Result<Snapshot, OttoError> {
    let base_sha = git(repo, &["merge-base", base_ref, sha])
        .map_err(|_| OttoError::usage(format!("{sha} has nothing in common with {base_ref} — is it a branch of this repository?")))?;
    let commits: u32 = git(repo, &["rev-list", "--count", &format!("{base_sha}..{sha}")]).ok().and_then(|n| n.parse().ok()).unwrap_or(0);
    if commits == 0 {
        return Err(OttoError::usage(format!("nothing to review: {sha} has no commits that {base_ref} doesn't — commit the work first")));
    }
    let diff_args = ["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--find-renames", base_sha.as_str(), sha];
    let patch = git_raw(repo, &diff_args, None).map_err(OttoError::usage)?;
    if patch.iter().all(u8::is_ascii_whitespace) {
        return Err(OttoError::usage(format!("nothing to review: the commits on it change nothing against {base_ref}")));
    }
    let numstat = git(repo, &["diff", "--numstat", "--find-renames", base_sha.as_str(), sha]).map_err(OttoError::usage)?;
    Ok(Snapshot { patch_id: patch_id_of(repo, &patch)?, stat: parse_numstat(&numstat), base_sha, patch, commits })
}

fn patch_id_of(repo: &Path, patch: &[u8]) -> Result<String, OttoError> {
    let out = git_raw(repo, &["patch-id", "--stable"], Some(patch)).map_err(OttoError::usage)?;
    let text = String::from_utf8_lossy(&out);
    text.split_whitespace().next().map(str::to_string).ok_or_else(|| OttoError::usage("git patch-id said nothing about the patch"))
}

/// The patch id of `head` against where it meets `base_ref` — what `check` compares.
fn patch_id_against(repo: &Path, base_ref: &str, head: &str) -> Result<String, OttoError> {
    let mb = git(repo, &["merge-base", base_ref, head]).map_err(|_| OttoError::usage(format!("{head} has nothing in common with {base_ref}")))?;
    let patch = git_raw(repo, &["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--find-renames", mb.as_str(), head], None).map_err(OttoError::usage)?;
    patch_id_of(repo, &patch)
}

fn parse_numstat(text: &str) -> Stat {
    let mut stat = Stat::default();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(add), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let add = add.parse::<u32>().ok();
        let del = del.parse::<u32>().ok();
        stat.add += add.unwrap_or(0);
        stat.del += del.unwrap_or(0);
        stat.files.push(FileStat { path: path.to_string(), add, del });
    }
    stat
}

/// Tracked files with changes nobody committed — what a person would review is not what is there.
fn uncommitted(worktree: &Path) -> Vec<String> {
    git(worktree, &["status", "--porcelain", "--untracked-files=no"])
        .map(|s| s.lines().map(|l| l.get(3..).unwrap_or(l).to_string()).collect())
        .unwrap_or_default()
}

pub(crate) fn short_sha(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// `/Users/x/workspace/otto` → `~/workspace/otto`, for a person reading it.
pub fn home_relative(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path.starts_with(&home) => format!("~{}", &path[home.len()..]),
        _ => path.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Submitting
// ---------------------------------------------------------------------------

/// What a wake hands `submit`, already read from wherever the CLI found it.
#[derive(Default)]
pub struct Submit<'a> {
    pub repo: &'a str,
    pub branch: &'a str,
    pub base: Option<&'a str>,
    pub key: Option<&'a str>,
    pub title: &'a str,
    pub summary: &'a str,
    /// The whole of what the author has to say, when `summary` is a summary of it.
    pub file: Option<&'a str>,
    /// What its pull request says, for a reviewer who sees only the repository.
    pub pr: Option<&'a str>,
    pub tests: Option<&'a str>,
    /// What shows it works, found and checked (`find_evidence`).
    pub evidence: Vec<Found>,
    /// Why there is nothing to show, when there isn't.
    pub no_evidence: Option<&'a str>,
    /// Why the same commit stands as it is, after it was sent back: it goes back to the person's review.
    pub stands: Option<&'a str>,
    /// Commit everything in the branch's worktree with this message first, for an author whose own
    /// `git commit` its permission check refuses.
    pub commit: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Submitted {
    pub n: u32,
    pub key: String,
    pub version: u32,
    /// The same commit as its latest version, so nothing new.
    pub unchanged: bool,
    pub lines: u32,
    pub files: usize,
    pub large: bool,
    pub worktree: Option<String>,
    /// The patch was over `PATCH_MAX_BYTES` and only its stat was kept.
    pub too_big: bool,
    /// What it was before this version, when it was something.
    pub was: Option<ChangeState>,
    /// Files of evidence the version carries now.
    pub evidence: usize,
    /// The same commit again, with evidence, when its version already had some: kept as it was.
    pub evidence_ignored: bool,
    /// The same commit again, and a whole write-up or a better summary of it joined the version.
    pub summary_added: bool,
    /// Which of those it was: the whole write-up joined a version that had none.
    pub file_added: bool,
    /// Which of those it was: this summary took the place of the one the version had.
    pub summary_replaced: bool,
    /// The same commit again, with a different whole write-up: kept as it was.
    pub file_ignored: bool,
    /// The same commit again, with a different summary and no write-up to go with it: kept as it was.
    pub summary_ignored: bool,
    /// The same commit again, and what its pull request says joined the version.
    pub pr_added: bool,
    /// The same commit again, with a different pull request description: kept as it was.
    pub pr_ignored: bool,
    /// The same commit again after the person answered what its author asked while it was in
    /// review, or with `--stands`: nothing needed changing, so it is back with them to approve.
    pub back_in_review: bool,
    /// The same commit again, and the change is still with its author, sent back.
    pub with_author: bool,
}

fn check_title(title: &str) -> Result<String, OttoError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(OttoError::usage("a change needs a title: what it does, in a few words, for a list"));
    }
    if title.contains('\n') || title.chars().count() > TITLE_MAX_CHARS {
        return Err(OttoError::usage(format!("a change's title is one line of at most {TITLE_MAX_CHARS} characters")));
    }
    Ok(title.to_string())
}

fn check_say(text: Option<&str>, what: &str) -> Result<Option<String>, OttoError> {
    let text = text.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    if text.as_ref().is_some_and(|t| t.len() > SAY_MAX_BYTES) {
        return Err(OttoError::usage(format!("{what} is at most {SAY_MAX_BYTES} bytes — point at a file for more")));
    }
    Ok(text)
}

/// Submit a version of a change: a new change when the key is new, its next version otherwise.
/// The same commit again is not a new version.
pub fn submit(run_id: &str, s: &Submit) -> Result<Submitted, OttoError> {
    let title = check_title(s.title)?;
    let summary = s.summary.trim();
    if summary.is_empty() {
        return Err(OttoError::usage("a change needs a summary for the person reviewing it: what it does and why, then what could go wrong"));
    }
    if summary.len() > SUMMARY_MAX_BYTES {
        return Err(OttoError::usage(format!("a change's summary is at most {SUMMARY_MAX_BYTES} bytes — what and why, not a history")));
    }
    let file = s.file.map(str::trim_end);
    if let Some(text) = file {
        if text.len() > crate::apps::outputs::FILE_MAX_BYTES {
            return Err(OttoError::usage(format!("--file is at most {} bytes — a document a person reads", crate::apps::outputs::FILE_MAX_BYTES)));
        }
        crate::apps::outputs::check_summary(summary, crate::apps::outputs::words(text))?;
    }
    let pr = s.pr.map(str::trim).filter(|t| !t.is_empty());
    if s.pr.is_some() && pr.is_none() {
        return Err(OttoError::usage("--pr-file is empty: it is what its pull request says, for a reviewer who sees only the repository"));
    }
    if pr.is_some_and(|t| t.chars().count() > PR_BODY_MAX_CHARS) {
        return Err(OttoError::usage(format!("--pr-file is at most {PR_BODY_MAX_CHARS} characters — GitHub refuses a longer pull request description")));
    }
    let tests = s.tests.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    if tests.as_ref().is_some_and(|t| t.chars().count() > TESTS_MAX_CHARS) {
        return Err(OttoError::usage(format!("--tests is what the tests said, in at most {TESTS_MAX_CHARS} characters")));
    }
    let no_evidence = check_say(s.no_evidence, "--no-evidence")?;
    if s.no_evidence.is_some() && no_evidence.is_none() {
        return Err(OttoError::usage("--no-evidence needs its reason: why there is nothing to show, in words the person reads on the change"));
    }
    if s.no_evidence.is_some() && !s.evidence.is_empty() {
        return Err(OttoError::usage("--evidence or --no-evidence, not both: either there is something to show, or a reason there isn't"));
    }
    let stands = check_say(s.stands, "--stands")?;
    if s.stands.is_some() && stands.is_none() {
        return Err(OttoError::usage("--stands needs its reason: why the same commit stands as it is, in words the person reads on the change"));
    }
    let repo = main_repo(Path::new(s.repo))?;
    let branch = s.branch.trim().trim_start_matches("refs/heads/").to_string();
    if !branch_exists(&repo, &branch) {
        return Err(OttoError::usage(format!("--branch {branch}: no such branch in {} — commit on a branch of its own, then submit that", repo.display())));
    }
    let base = match s.base.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => b.to_string(),
        None => default_base(&repo).ok_or_else(|| OttoError::usage(format!("{}: can't tell its base branch — say it with --base", repo.display())))?,
    };
    if base == branch {
        return Err(OttoError::usage(format!("--branch {branch} is the base branch itself — a change is a branch of its own, to land on {base}")));
    }
    let worktree = worktree_of(&repo, &branch);
    if let Some(message) = s.commit {
        let message = message.trim();
        if message.is_empty() {
            return Err(OttoError::usage("--commit needs its message: what the commit does, as its first line says it"));
        }
        let Some(wt) = &worktree else {
            return Err(OttoError::usage(format!(
                "--commit: {branch} isn't checked out in a worktree, so there is nothing of it to commit"
            )));
        };
        let wt = Path::new(wt);
        if !git(wt, &["status", "--porcelain"]).unwrap_or_default().is_empty() {
            git(wt, &["add", "--all"])
                .and_then(|_| git(wt, &["commit", "--quiet", "-m", message]))
                .map_err(|e| OttoError::usage(format!("--commit: git couldn't commit {}: {e}", wt.display())))?;
        }
    }
    let sha = rev(&repo, &format!("refs/heads/{branch}"))?;
    if let Some(wt) = &worktree {
        let dirty = uncommitted(Path::new(wt));
        if !dirty.is_empty() {
            let shown: Vec<&str> = dirty.iter().take(5).map(String::as_str).collect();
            return Err(OttoError::usage(format!(
                "{wt} has changes nobody committed ({}{}) — what the person would review isn't what's there. Commit them (or \
                 submit with --commit \"<message>\" and otto commits them), or discard them, and submit again",
                shown.join(", "),
                if dirty.len() > 5 { ", …" } else { "" }
            )));
        }
    }
    let key = match s.key {
        Some(k) => crate::apps::outputs::normalise_key(k)?,
        None => crate::clock::slugify(&branch, "change"),
    };
    let snap = snapshot(&repo, &base_ref(&repo, &base), &sha)?;
    let repo_text = repo.display().to_string();

    crate::state::transaction(run_id, |path, state| {
        let mut index = read_index(path)?;
        let wake = state.wake.as_ref().filter(|w| w.outcome.is_none()).map(|w| w.n);
        let existing = index.changes.iter().position(|c| c.key == key);
        if let Some(i) = existing {
            let c = &index.changes[i];
            if c.repo != repo_text {
                return Err(OttoError::conflict(format!(
                    "change {} ({key}) is in {}, not {repo_text} — a branch of the same name in another repository is \
                     another change: submit it with its own --key",
                    c.n, c.repo
                )));
            }
            match c.state {
                ChangeState::Landed | ChangeState::Dropped => {
                    return Err(OttoError::conflict(format!(
                        "change {} ({key}) is {} — new work is a new change: a new branch, or another --key",
                        c.n,
                        c.state.as_str()
                    )))
                }
                ChangeState::Landing => {
                    return Err(OttoError::conflict(format!(
                        "change {} ({key}) is being landed right now — what lands is the version the person approved. Wait \
                         for the note saying it landed (or came back), then submit what is new as another change",
                        c.n
                    )))
                }
                ChangeState::NeedsYou => {
                    return Err(OttoError::conflict(format!(
                        "change {} ({key}) waits on the person's answer to what you asked about it; it reaches you as a note. \
                         Submit the next version once you have it",
                        c.n
                    )))
                }
                _ => {}
            }
            let latest = c.latest();
            if c.pr.is_some() && latest.by == "babysitter" && latest.sha != sha && !ok(&repo, &["merge-base", "--is-ancestor", &latest.sha, &sha]) {
                return Err(OttoError::conflict(format!(
                    "the babysitter changed change {} on its pull request at {} (v{}), and {branch} doesn't have that — it would \
                     undo it. Bring the branch to it first (`git merge --ff-only {}` in its worktree), then submit again",
                    c.n,
                    short_sha(&latest.sha),
                    latest.k,
                    latest.sha
                )));
            }
            if latest.sha == sha && latest.base_sha == snap.base_sha {
                if stands.is_some() {
                    refuse_unless(run_id, c, &[ChangeState::Revising], "handed back as it stands")?;
                    if c.pr.is_some() && !c.sent_back_by_person() {
                        return Err(OttoError::conflict(format!(
                            "change {} has a pull request open, and its reviewers sent it back: what it says goes to them, not back to \
                             the person's review. A reviewer's ask the code already meets is a reply — `otto state change reply`",
                            c.n
                        )));
                    }
                }
                // The same commit is not a new version — but evidence its author forgot can join it,
                // while it has none. Evidence the person may already have looked at stays as it was.
                let fill = !s.evidence.is_empty() && latest.evidence.is_empty();
                let ignored = !s.evidence.is_empty() && !fill;
                // So can the whole of what it says, or a better summary of that. Its whole write-up,
                // once there, stays as it was too.
                let kept = latest.file.as_ref().and_then(|f| crate::state::links::read_to_string(path.join(f)).ok());
                let file_ignored = file.is_some_and(|t| kept.as_ref().is_some_and(|old| old.trim_end() != t));
                let new_file = if kept.is_none() { file } else { None };
                let same_summary = crate::state::links::read_to_string(path.join(&latest.summary)).is_ok_and(|old| old.trim_end() == summary);
                let new_summary = file.is_some() && !file_ignored && !same_summary;
                let summary_ignored = file.is_none() && !same_summary;
                let kept_pr = latest.pr_file.as_ref().and_then(|f| crate::state::links::read_to_string(path.join(f)).ok());
                let pr_ignored = pr.is_some_and(|t| kept_pr.as_ref().is_some_and(|old| old.trim() != t));
                let new_pr = if kept_pr.is_none() { pr } else { None };
                let c = &mut index.changes[i];
                c.title = title.clone();
                c.worktree = worktree.clone().or(c.worktree.take());
                if fill {
                    let dir = c.dir();
                    let k = c.latest().k;
                    let kept = keep_evidence(path, &dir, k, &s.evidence)?;
                    c.moment("author", format!("v{k}: added {} file{} of evidence", kept.len(), if kept.len() == 1 { "" } else { "s" }));
                    let v = c.versions.last_mut().expect("has a latest");
                    v.evidence = kept;
                    // There is some now, so its word for why there wasn't no longer holds.
                    v.no_evidence = None;
                }
                if new_file.is_some() || new_summary {
                    let dir = c.dir();
                    let k = c.latest().k;
                    let v = c.versions.last_mut().expect("has a latest");
                    if let Some(text) = new_file {
                        let (rel, words) = write_whole(path, &dir, k, text)?;
                        v.file = Some(rel);
                        v.words = Some(words);
                    }
                    if new_summary {
                        v.summary = write_said(path, &dir, k, summary)?;
                    }
                    c.moment("author", format!("v{k}: {}", if new_file.is_some() { "added the whole of what it says, with a summary" } else { "a better summary" }));
                }
                if let Some(text) = new_pr {
                    let dir = c.dir();
                    let k = c.latest().k;
                    let rel = write_pr(path, &dir, k, text)?;
                    c.versions.last_mut().expect("has a latest").pr_file = Some(rel);
                    c.moment("author", format!("v{k}: added what its pull request says"));
                }
                // Answered, and nothing to change: back where the person can approve it. Only from an
                // answer to a question asked in review; a change the person or the lander sent back
                // is not brought back by the same commit.
                let back = c.stands_after_answer() || stands.is_some();
                if back {
                    c.enter(ChangeState::Review);
                    let what = match &stands {
                        Some(why) => format!("v{}: stands as it is — {why}", c.latest().k),
                        None => format!("v{}: stands as it is after your answer — yours to review", c.latest().k),
                    };
                    c.moment("author", &what);
                    moved(path, c, "author", &what)?;
                }
                let mut out = submitted(c, true, None);
                out.back_in_review = back;
                out.with_author = c.state == ChangeState::Revising;
                out.evidence_ignored = ignored;
                out.file_ignored = file_ignored;
                out.summary_ignored = summary_ignored;
                out.summary_added = new_file.is_some() || new_summary;
                out.file_added = new_file.is_some();
                out.summary_replaced = new_summary;
                out.pr_added = new_pr.is_some();
                out.pr_ignored = pr_ignored;
                write_index(path, &index)?;
                return Ok(out);
            }
        }
        // Anything from here on is a new version for the person to read. Nothing is written yet.
        // The same commit measured against a base that moved is a new version to read, and not a new
        // commit: what showed it works still does, so it comes along when nothing new is given.
        let same_commit = existing.is_some_and(|i| index.changes[i].latest().sha == sha);
        if stands.is_some() {
            return Err(OttoError::usage(if same_commit {
                "--stands is for the same commit against the same base. The base branch has moved since this was submitted, so \
                 the same commit is a new version to read: submit it without --stands, and its evidence comes along"
            } else {
                "--stands is for the same commit, handed back as it is. A new commit is a new version: say what changed in its \
                 summary, and submit it without --stands"
            }));
        }
        let carried: Option<(Vec<Evidence>, Option<String>)> = existing
            .map(|i| index.changes[i].latest())
            .filter(|v| v.sha == sha && s.evidence.is_empty() && no_evidence.is_none() && (!v.evidence.is_empty() || v.no_evidence.is_some()))
            .map(|v| (v.evidence.clone(), v.no_evidence.clone()));
        let no_evidence = no_evidence.or_else(|| carried.as_ref().and_then(|(_, why)| why.clone()));
        if s.evidence.is_empty() && carried.is_none() && no_evidence.is_none() {
            return Err(OttoError::usage(
                "a new commit needs what shows it works, or why nothing does. Submit again with one of:\n  \
                 --evidence <path>      a screenshot, a transcript, tests failing before and passing after: a file or a folder\n  \
                 --no-evidence \"<why>\"  why there is nothing to show, in words the person reads on the change",
            ));
        }
        // Refused rather than advised: once there is a version, a person can approve it, and then it can't be added to.
        let said = crate::apps::outputs::words(summary);
        if file.is_none() && said > crate::apps::outputs::PAGE_WORDS {
            return Err(OttoError::usage(format!(
                "this says {said} words, over a page ({}), so a new commit needs a summary of it. Write one a person can read in a \
                 minute, and submit again with:\n  \
                 --file <what you gave as --summary-file>  the whole of it, a click away\n  \
                 --summary-file <the short one>            what the page opens on",
                crate::apps::outputs::PAGE_WORDS
            )));
        }
        let (n, k) = match existing {
            Some(i) => (index.changes[i].n, index.changes[i].latest().k + 1),
            None => (index.changes.iter().map(|c| c.n).max().unwrap_or(0) + 1, 1),
        };
        let dir = format!("{CHANGES_DIR}/{n}-{key}");
        std::fs::create_dir_all(path.join(&dir))?;
        let too_big = snap.patch.len() > PATCH_MAX_BYTES;
        let patch = if too_big {
            None
        } else {
            let rel = format!("{dir}/v{k}.patch");
            crate::state::write_atomic(&path.join(&rel), &String::from_utf8_lossy(&snap.patch))?;
            Some(rel)
        };
        let summary_rel = write_said(path, &dir, k, summary)?;
        let whole = file.map(|text| write_whole(path, &dir, k, text)).transpose()?;
        let pr_file = pr.map(|text| write_pr(path, &dir, k, text)).transpose()?;
        let mut evidence = keep_evidence(path, &dir, k, &s.evidence)?;
        if let Some((earlier, _)) = &carried {
            let found: Vec<Found> = earlier.iter().map(|e| Found { from: path.join(&e.path), name: e.name.clone(), bytes: e.bytes, kind: e.kind }).collect();
            evidence = keep_evidence(path, &dir, k, &found)?;
        }
        let version = ChangeVersion {
            k,
            sha: sha.clone(),
            base_sha: snap.base_sha.clone(),
            patch_id: snap.patch_id.clone(),
            at: Timestamp::now(),
            by: "author".into(),
            wake,
            patch,
            patch_bytes: snap.patch.len() as u64,
            commits: snap.commits,
            stat: snap.stat.clone(),
            summary: summary_rel,
            words: whole.as_ref().map(|(_, words)| *words),
            file: whole.map(|(rel, _)| rel),
            pr_file,
            tests: tests.clone(),
            why: None,
            evidence,
            no_evidence,
            realdiff: realdiff::wanted(&crate::config::load().map(|c| c.realdiff).unwrap_or_default(), &repo).then(realdiff::Realdiff::pending),
        };
        let lines = version.stat.add + version.stat.del;
        let (c, was) = match existing {
            Some(i) => {
                let c = &mut index.changes[i];
                let was = c.state;
                c.title = title.clone();
                c.base = base.clone();
                c.worktree = worktree.clone().or(c.worktree.take());
                c.versions.push(version);
                let what = format!("v{k}: {} commit{}, +{} −{}", snap.commits, if snap.commits == 1 { "" } else { "s" }, snap.stat.add, snap.stat.del);
                // With a pull request open and the person allowing changes to it without them
                // (`allow_changes`), the next version goes to it. Otherwise an approval was for the
                // version it named, and this one is new: back to the person.
                match (c.pr.is_some(), c.decision.as_mut()) {
                    (true, Some(d)) if d.allow_changes.is_some() => {
                        d.version = k;
                        d.sha = sha.clone();
                        d.patch_id = snap.patch_id.clone();
                        c.enter(ChangeState::Approved);
                        c.moment("author", format!("{what} — for its pull request"));
                    }
                    (true, Some(_)) => {
                        c.decision = None;
                        c.enter(ChangeState::Review);
                        c.moment("author", format!("{what} — the person allows no change to its pull request without them: yours to approve again"));
                    }
                    _ => {
                        c.decision = None;
                        c.enter(ChangeState::Review);
                        c.moment("author", what);
                    }
                }
                (c, Some(was))
            }
            None => {
                let mut c = Change {
                    n,
                    key: key.clone(),
                    title: title.clone(),
                    repo: repo_text.clone(),
                    base: base.clone(),
                    branch: branch.clone(),
                    worktree: worktree.clone(),
                    state: ChangeState::Review,
                    state_at: Timestamp::now(),
                    versions: vec![version],
                    decision: None,
                    landed: None,
                    cleaned: None,
                    pr: None,
                    replies: Vec::new(),
                    ask: None,
                    timeline: Vec::new(),
                };
                c.moment("author", format!("submitted: {} commit{}, +{} −{} in {} file{}", snap.commits, if snap.commits == 1 { "" } else { "s" }, snap.stat.add, snap.stat.del, snap.stat.files.len(), if snap.stat.files.len() == 1 { "" } else { "s" }));
                index.changes.push(c);
                (index.changes.last_mut().expect("just pushed"), None)
            }
        };
        let mut out = submitted(c, false, was);
        out.too_big = too_big;
        out.lines = lines;
        write_index(path, &index)?;
        crate::event::record(path, &ChangesEvent::ChangeSubmitted { change: n, version: k, title: title.clone(), sha: sha.clone(), branch: branch.clone() }.into())?;
        Ok(out)
    })
}

fn submitted(c: &Change, unchanged: bool, was: Option<ChangeState>) -> Submitted {
    let v = c.latest();
    let lines = v.stat.add + v.stat.del;
    Submitted {
        n: c.n,
        key: c.key.clone(),
        version: v.k,
        unchanged,
        lines,
        files: v.stat.files.len(),
        large: lines > LARGE_LINES,
        worktree: c.worktree.clone(),
        too_big: v.patch.is_none(),
        was,
        evidence: v.evidence.len(),
        evidence_ignored: false,
        summary_added: false,
        file_added: false,
        summary_replaced: false,
        file_ignored: false,
        summary_ignored: false,
        pr_added: false,
        pr_ignored: false,
        back_in_review: false,
        with_author: false,
    }
}

/// Keep what its author said of version `k`, and say where, relative to the run directory.
fn write_said(run_dir: &Path, dir: &str, k: u32, summary: &str) -> Result<String, OttoError> {
    let rel = format!("{dir}/v{k}.summary.md");
    crate::state::write_atomic(&run_dir.join(&rel), &format!("{summary}\n"))?;
    Ok(rel)
}

/// Keep what version `k`'s pull request says, and say where, relative to the run directory.
fn write_pr(run_dir: &Path, dir: &str, k: u32, text: &str) -> Result<String, OttoError> {
    let rel = format!("{dir}/v{k}.pr.md");
    crate::state::write_atomic(&run_dir.join(&rel), &format!("{text}\n"))?;
    Ok(rel)
}

/// Keep the whole of what its author said of version `k`; where it is, and how long.
fn write_whole(run_dir: &Path, dir: &str, k: u32, text: &str) -> Result<(String, u32), OttoError> {
    let rel = format!("{dir}/v{k}.md");
    crate::state::write_atomic(&run_dir.join(&rel), &format!("{text}\n"))?;
    Ok((rel, crate::apps::outputs::words(text)))
}

/// Its author no longer wants it — overtaken, or the wrong approach. The lander cleans up after it.
pub fn withdraw(r: &ChangeRef, reason: &str) -> Result<Change, OttoError> {
    let reason = check_say(Some(reason), "--reason")?.ok_or_else(|| OttoError::usage("say why, with --reason"))?;
    with_change(r, |path, _state, c| {
        refuse_unless(&r.run, c, &[ChangeState::Review, ChangeState::Revising, ChangeState::Approved, ChangeState::PrOpen, ChangeState::ReadyToMerge], "withdrawn")?;
        c.decision = None;
        c.enter(ChangeState::Dropped);
        c.moment("author", format!("withdrew it: {reason}"));
        settle_if_nothing_to_clean(c);
        moved(path, c, "author", &format!("withdrew it: {reason}"))?;
        Ok(c.clone())
    })
}

/// `run` is the run the change is of: what otto is doing with a landing is kept under it.
fn refuse_unless(run: &str, c: &Change, allowed: &[ChangeState], doing: &str) -> Result<(), OttoError> {
    refuse_named(&format!("change {}", c.n), run, c, allowed, doing)
}

/// `refuse_unless`, calling the change what the caller knows it by.
fn refuse_named(name: &str, run: &str, c: &Change, allowed: &[ChangeState], doing: &str) -> Result<(), OttoError> {
    if allowed.contains(&c.state) {
        return Ok(());
    }
    let why = match c.state {
        // The step landed it and the install isn't over: the lander has nothing in hand (`due`).
        ChangeState::Landing if crate::apps::changes::landing::installing(run, c.n) => "it landed, and otto is installing it".to_string(),
        ChangeState::Landing => "the lander is landing it right now".to_string(),
        ChangeState::Landed => format!("it landed{}", c.landed.as_ref().map(|l| format!(" at {}", short_sha(&l.sha))).unwrap_or_default()),
        ChangeState::Dropped => "it was dropped".to_string(),
        ChangeState::Review => "it is waiting for review".to_string(),
        ChangeState::Revising => "its author is revising it".to_string(),
        ChangeState::Approved => "it is approved and waiting for the lander".to_string(),
        ChangeState::PrOpen => "its pull request is open".to_string(),
        ChangeState::ReadyToMerge => "its pull request is ready to merge".to_string(),
        ChangeState::NeedsYou => "its author asked the person something about it".to_string(),
        ChangeState::Merged => "its pull request was merged".to_string(),
        ChangeState::Closed => "its pull request was closed".to_string(),
    };
    Err(OttoError::conflict(format!("{name} can't be {doing}: {why}")))
}

fn moved(path: &Path, c: &Change, by: &str, what: &str) -> Result<(), OttoError> {
    crate::event::record(path, &ChangesEvent::ChangeMoved { change: c.n, state: c.state, by: by.to_string(), what: what.to_string() }.into())
}

/// Dropped with no worktree and no branch left: nothing for the lander to do.
fn settle_if_nothing_to_clean(c: &mut Change) {
    let repo = Path::new(&c.repo);
    let worktree = worktree_of(repo, &c.branch).is_some() || c.worktree.as_ref().is_some_and(|w| Path::new(w).exists());
    if !worktree && !branch_exists(repo, &c.branch) {
        c.cleaned = Some(Cleaned { at: Timestamp::now(), left: None });
    }
}

/// What a note about a change says. Which change, its version and its title are in the note's
/// `about`, which the wake's prompt renders as the note's header, so the text no longer opens with
/// them (plan v3, 2.6). Notes written before that still do: `NOTE_ABOUT_PREFIX` is how readers tell.
fn note_text(body: &str) -> String {
    body.trim().to_string()
}

/// Who a note about this change is from, and what it says happened to it.
fn note_origin(c: &Change, from: NoteFrom, event: &str) -> crate::notes::Origin {
    crate::notes::Origin {
        from: Some(from),
        about: Some(NoteAbout { kind: NoteAboutKind::Change, reference: c.n.to_string(), version: Some(c.latest().k), event: Some(event.to_string()), title: Some(c.title.clone()) }),
    }
}

/// Who `relay` is passing on. The babysitter names the source in free text — `--who CI`, or
/// `--who "a reviewer (<login>)"` (workflows/babysit-flow.md) — and the lander's "someone else
/// pushed" is a person on the pull request too. So: CI when `who` says CI, a reviewer otherwise —
/// a person's words on the pull request are the safer reading of anything not plainly CI.
fn relay_source(who: &str) -> (NoteFrom, &'static str) {
    let first = who.trim().split(|ch: char| !ch.is_ascii_alphanumeric()).next().unwrap_or("");
    if first.eq_ignore_ascii_case("ci") { (NoteFrom::Ci, "ci-said") } else { (NoteFrom::Reviewer, "reviewer-said") }
}

/// Tell the author, when its run can still hear it. A finished run can't, and that's said on the
/// change instead of failing what the person or the lander did.
///
/// `from` and `event` go on the note in `run.json` (`about: {kind: change, ref: n, version: k,
/// event}`); the text is the same either way. The events are a small fixed vocabulary, documented
/// in docs/reference/run-json.md.
fn tell_author(path: &Path, state: &mut RunState, c: &mut Change, from: NoteFrom, event: &str, body: &str) -> Result<Option<String>, OttoError> {
    if state.status.is_terminal() {
        c.moment("otto", format!("its run is {}, so nobody was told", crate::state::commands::status_str(state.status)));
        return Ok(None);
    }
    let origin = note_origin(c, from, event);
    let note = crate::notes::add_in(path, state, &note_text(body), false, origin)?;
    Ok(Some(note.id))
}

// ---------------------------------------------------------------------------
// The person
// ---------------------------------------------------------------------------

/// What a person's decision did.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decided {
    pub reference: String,
    pub title: String,
    pub state: ChangeState,
    /// The note the author was left, when one was.
    pub note: Option<String>,
    /// How it lands, for an approval: `to land on main`, `as a pull request onto main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub how: Option<String>,
    /// The run told, when it isn't the change's author: the babysitter, for what it asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<String>,
}

/// A change and the version of it the person looked at, to approve: `<run>/<number>@v<k>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Looked {
    pub r: ChangeRef,
    /// `None` when they didn't say: refused, naming the latest, so nothing is approved unseen.
    pub version: Option<u32>,
}

impl Looked {
    pub fn parse(text: &str) -> Result<Self, OttoError> {
        let text = text.trim();
        let (change, version) = match text.rsplit_once('@') {
            Some((change, v)) => {
                let k = v.trim().trim_start_matches(['v', 'V']).parse::<u32>().map_err(|_| {
                    OttoError::usage(format!("{text:?}: the part after @ is the version you looked at, like @v2"))
                })?;
                (change, Some(k))
            }
            None => (text, None),
        };
        Ok(Looked { r: ChangeRef::parse(change)?, version })
    }
}

/// How approving one change would land it, once every rule for approving it has passed.
struct Approval {
    chosen: How,
    process: crate::config::Process,
    updates_its_pr: bool,
    overridden: bool,
}

/// Every rule for approving this change: a refusal here is why it can't be approved. Writes nothing.
fn check_approval(c: &Change, looked: &Looked, how: Option<How>, config: &crate::config::Config) -> Result<Approval, OttoError> {
    let r = &looked.r;
    refuse_named(&r.display(), &r.run, c, &[ChangeState::Review], "approved")?;
    let latest = c.latest().k;
    match looked.version {
        None => {
            return Err(OttoError::usage(format!(
                "say which version of {} you approve: its latest is v{latest} — `otto changes approve {}@v{latest}`",
                r.display(),
                r.display()
            )))
        }
        Some(k) if k == latest => {}
        Some(k) if k < latest => {
            return Err(OttoError::conflict(format!(
                "v{latest} of {} arrived since you looked at v{k} — look at it (`otto changes show {}`), then approve {}@v{latest}",
                r.display(),
                r.display(),
                r.display()
            )))
        }
        Some(k) => return Err(OttoError::usage(format!("{} has no v{k}: its latest is v{latest}", r.display()))),
    }
    let process = config.process_for(&c.repo);
    // A change with a pull request stays on it, whatever its process says: the lander can
    // only update it, and the code would otherwise be on the base with the pull request open.
    let chosen = match (&c.pr, how) {
        (Some(_), Some(How { mode: LandMode::Push, .. })) => {
            return Err(OttoError::usage(format!(
                "{} is on its pull request, so approving updates that: merge it there, or drop it and start again to push it",
                r.display()
            )))
        }
        (Some(pr), _) => How { mode: LandMode::Pr, merge_when_ready: pr.auto_merge },
        (None, Some(how)) => how,
        (None, None) => How { mode: process.mode, merge_when_ready: process.merge_when_ready },
    };
    if chosen.mode == LandMode::Pr && git(Path::new(&c.repo), &["remote"]).unwrap_or_default().trim().is_empty() {
        return Err(OttoError::usage(format!(
            "{} has no remote to open a pull request on — land it with --push, or have the repository push straight to \
             its base: `otto config project {} --process {}`",
            home_relative(&c.repo),
            home_relative(&c.repo),
            crate::config::DIRECT_PROCESS
        )));
    }
    let updates_its_pr = c.pr.is_some();
    let overridden = !updates_its_pr && (chosen.mode != process.mode || chosen.merge_when_ready != process.merge_when_ready);
    Ok(Approval { chosen, process, updates_its_pr, overridden })
}

/// A change as it is on disk, without taking its run's lock: writes are atomic, so it is whole.
fn read_change(r: &ChangeRef) -> Result<Change, OttoError> {
    let state = crate::state::read_run(&r.run)?;
    let dir = crate::paths::run_dir(&r.run)?;
    read_index(&dir)?.changes.into_iter().find(|c| c.n == r.n).ok_or_else(|| OttoError::not_found(format!("{} has no change {}", state.label(), r.n)))
}

/// Approve the version of each change the person looked at, to land as its repository's process
/// says — or as `how` says, when the person chose. All or nothing: every named change is checked
/// before any is written, so one refusal leaves them all waiting for review and says so. A
/// compare-and-swap too: a version that isn't its latest any more is refused, and each change is
/// checked again under its run's lock as it is written, because the first look holds no lock. If
/// that or saving fails partway, the error names what is already approved, since that stands and
/// the lander will land it.
/// Refused whole when there is no lander to land them.
pub fn approve(refs: &[Looked], how: Option<How>, note: Option<&str>) -> Result<Vec<Decided>, OttoError> {
    if how.is_some_and(|h| h.merge_when_ready && h.mode != LandMode::Pr) {
        return Err(OttoError::usage("merging when ready is for a pull request: approve it with --pr"));
    }
    let config = crate::config::load()?;
    if config.lander.is_none() {
        return Err(OttoError::usage(
            "no lander is set up, so nothing would land an approved change — otto makes one on its next pass (`otto poke`), and \
             you start it with `otto resume lander`; or land it yourself: `otto changes show <change>` has the commands",
        ));
    }
    let note = check_say(note, "--note")?;
    for (i, looked) in refs.iter().enumerate() {
        let checked = if refs[..i].iter().any(|earlier| earlier.r == looked.r) {
            Err(OttoError::usage(format!("{} is named twice", looked.r.display())))
        } else {
            read_change(&looked.r).and_then(|c| check_approval(&c, looked, how, &config).map(|_| ()))
        };
        checked.map_err(|e| OttoError::new(format!("{}. Nothing new is approved", e.message), e.code))?;
    }
    let mut out = Vec::new();
    for looked in refs {
        let r = &looked.r;
        let decided = with_change(r, |path, _state, c| {
            let Approval { chosen, process, updates_its_pr, overridden } = check_approval(c, looked, how, &config)?;
            let v = c.latest().clone();
            let decision = Decision {
                mode: chosen.mode,
                version: v.k,
                sha: v.sha.clone(),
                patch_id: v.patch_id.clone(),
                at: Timestamp::now(),
                note: note.clone(),
                merge_when_ready: chosen.merge_when_ready,
                merge_asked: None,
                process: Some(process.name.clone()),
                land: if chosen.mode == process.mode { process.land.clone() } else { None },
                overridden,
                allow_changes: if chosen.mode == LandMode::Pr { process.allow_changes.clone() } else { None },
            };
            // The record first, the index second: a record that can't be written leaves the change
            // in review, and a crash between the two leaves a record nothing lands from.
            crate::apps::changes::approvals::write(&crate::apps::changes::approvals::Record {
                run: r.run.clone(),
                n: c.n,
                version: decision.version,
                sha: decision.sha.clone(),
                patch_id: decision.patch_id.clone(),
                repo: c.repo.clone(),
                base: c.base.clone(),
                branch: c.branch.clone(),
                mode: decision.mode,
                process: decision.process.clone(),
                land: decision.land.clone(),
                overridden: decision.overridden,
                merge_when_ready: decision.merge_when_ready,
                allow_changes: decision.allow_changes.clone(),
                note: decision.note.clone(),
                at: decision.at,
                remote: origin_url(&c.repo),
                merge_asked: None,
                answered: None,
            })
            .map_err(|e| OttoError::new(format!("{} is {}", r.display(), e.message), e.code))?;
            c.decision = Some(decision);
            c.enter(ChangeState::Approved);
            let how = match (chosen.mode, chosen.merge_when_ready) {
                _ if updates_its_pr => "to update its pull request".to_string(),
                (LandMode::Push, _) => format!("to land on {}", c.base),
                (LandMode::Pr, false) => format!("as a pull request onto {}", c.base),
                (LandMode::Pr, true) => format!("as a pull request onto {}, merged once it is approved and passing", c.base),
            };
            let by = match (updates_its_pr, overridden) {
                (true, _) => String::new(),
                (_, true) => format!(" rather than as {} says", process.name),
                _ => format!(", as {} says", process.name),
            };
            let what = format!("approved v{} {how}{by}{}", v.k, note.as_ref().map(|n| format!(": {n}")).unwrap_or_default());
            c.moment("you", &what);
            moved(path, c, "person", &what)?;
            Ok(Decided { reference: r.display(), title: c.title.clone(), state: c.state, note: None, how: Some(how), wake: None })
        });
        match decided {
            Ok(decided) => out.push(decided),
            Err(e) => return Err(stopped_partway(refs, e)),
        }
    }
    Ok(out)
}

/// Approving stopped after the checks passed, so some may have been written. What the error says
/// is read back from disk, not from what the loop finished: a run's state can fail to save after
/// its change was.
fn stopped_partway(refs: &[Looked], e: OttoError) -> OttoError {
    let approved: Vec<String> =
        refs.iter().filter(|l| read_change(&l.r).is_ok_and(|c| c.state == ChangeState::Approved)).map(|l| l.r.display()).collect();
    if approved.is_empty() {
        return e;
    }
    OttoError::new(format!("{}. Stopped partway: {} approved, and the lander lands that at its next wake; the rest were not", e.message, approved.join(", ")), e.code)
}

/// Ask its author for changes. The author is told, in the person's words.
pub fn revise(r: &ChangeRef, text: &str) -> Result<Decided, OttoError> {
    let text = check_say(Some(text), "what to change")?.ok_or_else(|| OttoError::usage("say what to change"))?;
    with_change(r, |path, state, c| {
        refuse_unless(&r.run, c, &[ChangeState::Review, ChangeState::Approved, ChangeState::PrOpen, ChangeState::ReadyToMerge], "sent back")?;
        // With its pull request open the approval stands: the next version goes to the pull request.
        if c.pr.is_none() {
            crate::apps::changes::approvals::remove(&r.run, c.n)?;
            c.decision = None;
        }
        c.enter(ChangeState::Revising);
        c.moment("you", format!("asked for changes: {text}"));
        let note = tell_author(path, state, c, NoteFrom::Person, "asked-changes", &format!(
            "The person asked for changes:\n\n{text}\n\nWork in the same worktree, commit, and submit it again with the same key — \
             `otto state change submit` — so it comes back to them as the next version."
        ))?;
        moved(path, c, "person", &format!("asked for changes: {text}"))?;
        Ok(Decided { reference: r.display(), title: c.title.clone(), state: c.state, note, how: None, wake: None })
    })
}

/// Not wanted. The author is told; the lander cleans up its worktree and branch.
pub fn drop_change(r: &ChangeRef, text: Option<&str>) -> Result<Decided, OttoError> {
    let text = check_say(text, "why")?;
    with_change(r, |path, state, c| {
        refuse_unless(&r.run, c, &[ChangeState::Review, ChangeState::Revising, ChangeState::Approved, ChangeState::NeedsYou, ChangeState::PrOpen, ChangeState::ReadyToMerge], "dropped")?;
        crate::apps::changes::approvals::remove(&r.run, c.n)?;
        c.decision = None;
        c.enter(ChangeState::Dropped);
        let what = match &text {
            Some(t) => format!("dropped it: {t}"),
            None => "dropped it".to_string(),
        };
        c.moment("you", &what);
        settle_if_nothing_to_clean(c);
        let body = match &text {
            Some(t) => format!("The person dropped it, saying:\n\n{t}\n\nIt won't land. The lander removes its worktree and branch{}.", if c.pr.is_some() { ", and closes its pull request" } else { "" }),
            None => format!("The person dropped it. It won't land. The lander removes its worktree and branch{}.", if c.pr.is_some() { ", and closes its pull request" } else { "" }),
        };
        let note = tell_author(path, state, c, NoteFrom::Person, "dropped", &body)?;
        moved(path, c, "person", &what)?;
        Ok(Decided { reference: r.display(), title: c.title.clone(), state: c.state, note, how: None, wake: None })
    })
}

// ---------------------------------------------------------------------------
// The lander
// ---------------------------------------------------------------------------

/// The lander, checked: only the run named in `config.json` lands changes.
pub fn require_lander(lander: &str) -> Result<String, OttoError> {
    let id = crate::paths::resolve_run_id(lander)?;
    match crate::config::lander()? {
        Some(l) if l == id => Ok(id),
        Some(l) => Err(OttoError::conflict(format!(
            "{} isn't the lander — {} is (`otto config lander`). Only the lander lands changes",
            crate::paths::short_id(&id),
            crate::paths::short_id(&l)
        ))),
        None => Err(OttoError::conflict("no lander is set up (`otto config lander <run>`), so nothing may land changes")),
    }
}

/// The babysitter, checked: the system agent that looks after pull requests (`crate::apps::changes::agents`).
pub fn require_babysitter(babysitter: &str) -> Result<String, OttoError> {
    let id = crate::paths::resolve_run_id(babysitter)?;
    let state = crate::state::read_run(&id)?;
    if state.role.as_deref() != Some(crate::apps::changes::agents::BABYSITTER.role) {
        return Err(OttoError::conflict(format!(
            "{} isn't the babysitter — only the babysitter, one of otto's system agents, looks after pull requests",
            crate::paths::short_id(&id)
        )));
    }
    Ok(id)
}

/// The lander or the babysitter, and which: both see a pull request merged or closed.
fn require_lander_or_babysitter(run: &str) -> Result<(String, &'static str), OttoError> {
    match require_lander(run) {
        Ok(id) => Ok((id, "lander")),
        Err(not_lander) => require_babysitter(run).map(|id| (id, "babysitter")).map_err(|_| not_lander),
    }
}

/// One change waiting on the lander, with what it needs to do it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Due {
    pub reference: String,
    pub run: String,
    pub run_name: String,
    pub n: u32,
    pub title: String,
    pub state: ChangeState,
    /// `land`, `finish landing` (claimed and not done: a wake that didn't finish), or `clean up`.
    pub todo: String,
    /// `land again`: what the landing step (`crate::apps::changes::landing`) said about the last commit asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landing: Option<String>,
    pub repo: String,
    /// The remote it lands on, as it was when the person approved: what the lander fetches from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    pub base: String,
    pub branch: String,
    /// Where its author works on it, when it has a worktree: what the lander removes once it is over.
    pub worktree: Option<String>,
    /// Where the lander lands it from: a worktree of its own, at the same path every wake, so the
    /// wake that cleans up after it removes it without having to look for it.
    pub lander_worktree: String,
    /// The approved version's commit and patch id — what lands.
    pub sha: Option<String>,
    pub patch_id: Option<String>,
    pub mode: Option<LandMode>,
    /// As a pull request: merge it once it is approved and passing (`gh pr merge --auto`).
    pub merge_when_ready: bool,
    /// The process it was approved under, and its words on how a change lands there: the lander
    /// follows them before anything the repository's docs say.
    pub process: Option<String>,
    pub land: Option<String>,
    /// The person chose how this one lands (`mode`, `merge_when_ready`), rather than its process.
    pub overridden: bool,
    /// As a pull request: what the babysitter may change on it without the person.
    pub allow_changes: Option<String>,
    pub approved_at: Option<Timestamp>,
    /// What its author said about it, absolute: the commit message comes from here.
    pub summary: String,
    /// The file to describe its pull request with, absolute: the whole of what its author said when
    /// that fits, and otherwise its summary.
    pub pr_body: String,
    pub landed_sha: Option<String>,
    /// Its pull request, when it has one.
    pub pr: Option<Pr>,
    /// Replies the person said to post, for `post replies`.
    pub replies: Vec<Reply>,
    /// What `gh` said when asked about its pull request, for `look at its pull request`.
    pub news: Option<String>,
    /// The run that wrote it: its directory — `handoff.md`, `artifacts/` — for what it knew, and
    /// whether it can still hear a note.
    pub author_dir: String,
    pub author_alive: bool,
}

/// What its pull request says: what its author wrote for it, when they did. Otherwise a reviewer
/// there has no other way to read the whole of what they told the person, so the whole of it, unless
/// GitHub would refuse that. Its latest version's, not counting the babysitter's: what a fix says is
/// what the fix did, not what the change is.
fn pr_body(dir: &Path, c: &Change) -> PathBuf {
    let v = c.versions.iter().rev().find(|v| v.by != "babysitter").unwrap_or_else(|| c.latest());
    let fits = |f: &&String| crate::state::links::read_to_string(dir.join(f)).is_ok_and(|text| text.chars().count() <= PR_BODY_MAX_CHARS);
    dir.join(v.pr_file.as_ref().filter(fits).or(v.file.as_ref().filter(fits)).unwrap_or(&v.summary))
}

/// The person's approval of a change as its index has it now, from the record kept outside its run
/// (`crate::apps::changes::approvals`), and the commit and patch that approval covers.
pub struct OnRecord {
    pub record: crate::apps::changes::approvals::Record,
    pub version: u32,
    pub sha: String,
    pub patch_id: String,
    /// A later version than the one approved, on its pull request, which the record says may change
    /// without the person.
    pub later: bool,
}

/// What a change that says approved, with no approval on record, is told and shown.
pub const APPROVE_AGAIN: &str = "approved before approvals were kept outside the run: approve it again";

/// The approval on record for `c`, if it is for what the index says is the change's latest version.
/// The index gives only the latest version's number (and, where the record allows later versions on
/// its pull request, that version's commit): what was approved, where and how it lands are the
/// record's. A record written for another run, or another version, counts for nothing.
pub fn on_record(run: &RunState, c: &Change) -> Option<OnRecord> {
    let record = record_of(run, c)?;
    let latest = c.latest();
    if record.version == latest.k && record.sha == latest.sha {
        let (version, sha, patch_id) = (record.version, record.sha.clone(), record.patch_id.clone());
        return Some(OnRecord { record, version, sha, patch_id, later: false });
    }
    if c.pr.is_some() && record.mode == LandMode::Pr && record.allow_changes.is_some() && latest.k > record.version {
        return Some(OnRecord { record, version: latest.k, sha: latest.sha.clone(), patch_id: latest.patch_id.clone(), later: true });
    }
    // The person answered what the babysitter asked: the one version after the one they answered about.
    if c.pr.is_some() && record.mode == LandMode::Pr && record.answered.as_ref().is_some_and(|a| a.version.checked_add(1) == Some(latest.k)) {
        return Some(OnRecord { record, version: latest.k, sha: latest.sha.clone(), patch_id: latest.patch_id.clone(), later: true });
    }
    None
}

/// The record kept for `c`, if it was written for this run and this change, whatever version it is for.
fn record_of(run: &RunState, c: &Change) -> Option<crate::apps::changes::approvals::Record> {
    let record = crate::apps::changes::approvals::read(&run.id, c.n)?;
    (record.n == c.n && (record.run == run.id || run.former_id.as_deref() == Some(record.run.as_str()))).then_some(record)
}

/// What a change is told and shown when its index says approved and its record doesn't cover its
/// latest version: no record at all, or one for an earlier version that allows nothing later.
fn not_covered(run: &RunState, c: &Change) -> String {
    match record_of(run, c) {
        Some(record) if record.version != c.latest().k => {
            format!("the approval on record is for v{}, and allows no later version without the person: v{} is theirs to approve", record.version, c.latest().k)
        }
        Some(_) => "the approval on record isn't for this commit: approve it again".to_string(),
        None => APPROVE_AGAIN.to_string(),
    }
}

fn no_approval(r: &ChangeRef) -> OttoError {
    OttoError::conflict(format!(
        "DO NOT ACT: no approval on record for change {} — what its run's index says about it counts for nothing. The person \
         approves it again (`otto changes approve {}`)",
        r.display(),
        r.display()
    ))
}

/// A change whose index says approved, or being landed, with no approval on record for it: back to
/// the person. Nothing is made up for it; they approve it again.
fn back_to_the_person(run: &str, n: u32) -> Result<Change, OttoError> {
    with_change(&ChangeRef { run: run.to_string(), n }, |path, state, c| {
        if matches!(c.state, ChangeState::Approved | ChangeState::Landing) && on_record(state, c).is_none() {
            let why = not_covered(state, c);
            c.decision = None;
            c.enter(ChangeState::Review);
            c.moment("otto", &why);
            moved(path, c, "otto", &why)?;
        }
        Ok(c.clone())
    })
}

fn due_of(author: &RunState, dir: &Path, c: &Change) -> Option<Due> {
    let (run, name) = (author.id.as_str(), author.display_name());
    let a = on_record(author, c);
    // Approved, the index says: without the person's record of it, nothing for the lander.
    if matches!(c.state, ChangeState::Approved | ChangeState::Landing) && a.is_none() {
        return None;
    }
    let d = a.as_ref().map(|a| &a.record);
    let pr_mode = d.is_some_and(|d| d.mode == LandMode::Pr);
    // The landing step looked at what the lander last asked for and didn't land it: round again, with why.
    let again = (c.state == ChangeState::Landing)
        .then(|| crate::apps::changes::landing::read_result(run, c.n))
        .flatten()
        .filter(|l| l.is_final() && l.verdict != crate::apps::changes::landing::LANDED)
        .map(|l| format!("{} — asked for {}", l.line(), short_sha(&l.head)));
    let todo = match c.state {
        ChangeState::Approved if c.pr.is_some() => "update its pull request",
        ChangeState::Approved if pr_mode => "open its pull request",
        ChangeState::Approved => "land",
        ChangeState::Landing if again.is_some() => "land again",
        ChangeState::Landing => "finish landing",
        _ if c.state.is_over() && c.cleaned.is_none() => "clean up",
        _ if c.state.is_over() => return None,
        _ if c.replies.iter().any(|r| r.state == ReplyState::Post) => "post replies",
        ChangeState::PrOpen | ChangeState::ReadyToMerge if d.is_some_and(|d| d.merge_asked.is_some()) => "merge its pull request",
        _ => return None,
    };
    Some(Due {
        reference: format!("{}/{}", crate::paths::short_id(run), c.n),
        run: run.to_string(),
        run_name: name.to_string(),
        n: c.n,
        title: c.title.clone(),
        state: c.state,
        todo: todo.to_string(),
        landing: again,
        // Where it lands is what the person approved, not what the index says now.
        repo: d.map(|d| d.repo.clone()).unwrap_or_else(|| c.repo.clone()),
        remote: d.and_then(|d| d.remote.clone()),
        base: d.map(|d| d.base.clone()).unwrap_or_else(|| c.base.clone()),
        branch: d.map(|d| d.branch.clone()).unwrap_or_else(|| c.branch.clone()),
        worktree: c.worktree.clone(),
        lander_worktree: lander_worktree(&d.map(|d| d.repo.clone()).unwrap_or_else(|| c.repo.clone()), run, c.n),
        sha: a.as_ref().map(|a| a.sha.clone()),
        patch_id: a.as_ref().map(|a| a.patch_id.clone()),
        mode: d.map(|d| d.mode),
        merge_when_ready: d.is_some_and(|d| d.merge_when_ready),
        process: d.and_then(|d| d.process.clone()),
        land: d.and_then(|d| d.land.clone()),
        overridden: d.is_some_and(|d| d.overridden),
        allow_changes: d.and_then(|d| d.allow_changes.clone()),
        approved_at: d.map(|d| d.at),
        summary: dir.join(&c.latest().summary).display().to_string(),
        pr_body: pr_body(dir, c).display().to_string(),
        landed_sha: c.landed.as_ref().map(|l| l.sha.clone()),
        pr: c.pr.clone(),
        replies: c.replies.iter().filter(|r| r.state == ReplyState::Post).cloned().collect(),
        news: None,
        author_dir: dir.display().to_string(),
        author_alive: !author.status.is_terminal(),
    })
}

/// The lander's own worktree for a change: beside the repository, under `.work-trees/lander/`,
/// named for the run and the change so that it is the same path on every wake.
pub fn lander_worktree(repo: &str, run: &str, n: u32) -> String {
    let repo = Path::new(repo);
    let parent = repo.parent().unwrap_or(repo);
    parent.join(".work-trees/lander").join(format!("{}-{n}", crate::paths::slug_of(run))).display().to_string()
}

/// A pull request that has moved since the lander last looked, as `gh` says: its `updatedAt` is not
/// the one on record. `gh` failing is news too, so a lander that can't see is woken to say so.
fn pr_news(c: &Change) -> Option<String> {
    let pr = c.pr.as_ref()?;
    if c.state.is_over() {
        return None;
    }
    let out = std::process::Command::new("gh")
        .args(["pr", "view", &pr.url, "--json", "updatedAt", "--jq", ".updatedAt"])
        .current_dir(&c.repo)
        .stdin(std::process::Stdio::null())
        .output();
    match out {
        Ok(out) if out.status.success() => {
            let updated = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (pr.seen.as_deref() != Some(updated.as_str())).then(|| format!("updated {updated}"))
        }
        Ok(out) => Some(format!("gh couldn't say: {}", String::from_utf8_lossy(&out.stderr).trim())),
        Err(e) => Some(format!("gh couldn't run: {e}")),
    }
}

/// Every open pull request that has moved since the babysitter last looked — what its check script
/// asks, since otto can't see a pull request move without asking `gh`.
pub fn watch() -> Result<Vec<Due>, OttoError> {
    let mut out = Vec::new();
    for entry in crate::state::read_all_runs()? {
        let crate::state::RunEntry::Readable(state) = entry else { continue };
        let Ok(dir) = crate::paths::run_dir(&state.id) else { continue };
        for c in index_or_empty(&dir).changes {
            let Some(news) = pr_news(&c) else { continue };
            let d = c.decision.as_ref();
            out.push(Due {
                reference: format!("{}/{}", crate::paths::short_id(&state.id), c.n),
                run: state.id.clone(),
                run_name: state.display_name(),
                n: c.n,
                title: c.title.clone(),
                state: c.state,
                todo: "look at its pull request".to_string(),
                landing: None,
                repo: c.repo.clone(),
                remote: None,
                base: c.base.clone(),
                branch: c.branch.clone(),
                worktree: c.worktree.clone(),
                lander_worktree: lander_worktree(&c.repo, &state.id, c.n),
                sha: d.map(|d| d.sha.clone()),
                patch_id: d.map(|d| d.patch_id.clone()),
                mode: d.map(|d| d.mode),
                merge_when_ready: d.is_some_and(|d| d.merge_when_ready),
                process: d.and_then(|d| d.process.clone()),
                land: d.and_then(|d| d.land.clone()),
                overridden: d.is_some_and(|d| d.overridden),
                allow_changes: d.and_then(|d| d.allow_changes.clone()),
                approved_at: d.map(|d| d.at),
                summary: dir.join(&c.latest().summary).display().to_string(),
                pr_body: pr_body(&dir, &c).display().to_string(),
                landed_sha: None,
                pr: c.pr.clone(),
                replies: Vec::new(),
                news: Some(news),
                author_dir: dir.display().to_string(),
                author_alive: !state.status.is_terminal(),
            });
        }
    }
    Ok(out)
}

/// Everything waiting on the lander, across every run: what it had in hand first, then what was
/// approved, oldest approval first, then what needs cleaning up after.
pub fn due() -> Result<Vec<Due>, OttoError> {
    let mut out = Vec::new();
    for entry in crate::state::read_all_runs()? {
        let crate::state::RunEntry::Readable(state) = entry else { continue };
        let Ok(dir) = crate::paths::run_dir(&state.id) else { continue };
        for c in index_or_empty(&dir).changes {
            // Approved by a binary that kept no record, or by something that isn't the person: it
            // goes back to them, here, where the lander would have picked it up.
            if matches!(c.state, ChangeState::Approved | ChangeState::Landing) && on_record(&state, &c).is_none() {
                let _ = back_to_the_person(&state.id, c.n);
                continue;
            }
            // Landed by the step, and otto is installing it: nothing for the lander until that is over.
            if c.state == ChangeState::Landing && crate::apps::changes::landing::installing(&state.id, c.n) {
                continue;
            }
            if let Some(d) = due_of(&state, &dir, &c) {
                out.push(d);
            }
        }
    }
    // A pull request is `gh`'s work, which a sandboxed lander doesn't have: such a change isn't
    // handed to it, and says so where the person reads it.
    if lander_has_no_gh() {
        out.retain(|d| {
            if !needs_gh(d) {
                return true;
            }
            let _ = not_handed(&ChangeRef { run: d.run.clone(), n: d.n });
            false
        });
    }
    let rank = |d: &Due| match d.todo.as_str() {
        "finish landing" | "land again" => 0,
        "land" | "open its pull request" | "update its pull request" => 1,
        "merge its pull request" | "post replies" => 2,
        _ => 3,
    };
    out.sort_by(|a, b| rank(a).cmp(&rank(b)).then(a.approved_at.cmp(&b.approved_at)));
    Ok(out)
}

/// Changes the landing step put on their base branch and otto is still installing: not in `due`,
/// because there is nothing for the lander to do about them, and said beside it so that isn't a puzzle.
pub fn installing() -> Result<Vec<Installing>, OttoError> {
    let mut out = Vec::new();
    for entry in crate::state::read_all_runs()? {
        let crate::state::RunEntry::Readable(state) = entry else { continue };
        let Ok(dir) = crate::paths::run_dir(&state.id) else { continue };
        for c in index_or_empty(&dir).changes {
            if c.state != ChangeState::Landing || on_record(&state, &c).is_none() {
                continue;
            }
            if let Some(stage) = crate::apps::changes::landing::install_stage(&state.id, c.n) {
                out.push(Installing { reference: format!("{}/{}", crate::paths::short_id(&state.id), c.n), title: c.title.clone(), stage });
            }
        }
    }
    Ok(out)
}

/// A change in `installing`, and where its install has got to.
pub struct Installing {
    pub reference: String,
    pub title: String,
    pub stage: crate::apps::changes::landing::InstallStage,
}

impl Installing {
    /// What `due` says of it.
    pub fn said(&self) -> &'static str {
        use crate::apps::changes::landing::InstallStage;
        match self.stage {
            InstallStage::Running => "it landed, and otto is installing it. Nothing for you to do about it yet: you are woken to clean up once the install is over",
            InstallStage::Waiting => {
                "it landed, and waits for otto to finish installing another landing: one at a time. Nothing for you to do about it yet: \
                 you are woken to clean up once it is installed"
            }
            InstallStage::Finished => {
                "it landed, and its install has finished: otto records how it went on its next pass. Nothing for you to do about it yet: \
                 you are woken to clean up then"
            }
        }
    }
}

/// What the change says, once, when it waits for a lander that can do a pull request.
pub const NEEDS_GH: &str = "needs a lander with `gh`: it is approved as a pull request, and the lander runs in a sandbox, where there is no `gh` and \
                            nothing to push with. Approve it with `--push` to land it on its base instead, or name a lander that isn't sandboxed (`otto config lander`)";

/// Whether the lander is a run with a sandbox record: it can ask otto to land a commit, and can't
/// open, push to or merge a pull request.
fn lander_has_no_gh() -> bool {
    crate::config::lander().ok().flatten().is_some_and(|l| crate::sandbox::has_record(&l))
}

/// Whether doing what is due takes `gh` or a push to a pull request's branch.
fn needs_gh(d: &Due) -> bool {
    match d.todo.as_str() {
        "open its pull request" | "update its pull request" | "merge its pull request" | "post replies" => true,
        "land" | "finish landing" | "land again" => d.mode == Some(LandMode::Pr),
        _ => false,
    }
}

/// Changes due that the lander is not handed because they need `gh` and it is sandboxed.
pub fn due_needing_gh() -> Result<Vec<Due>, OttoError> {
    if !lander_has_no_gh() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in crate::state::read_all_runs()? {
        let crate::state::RunEntry::Readable(state) = entry else { continue };
        let Ok(dir) = crate::paths::run_dir(&state.id) else { continue };
        out.extend(index_or_empty(&dir).changes.iter().filter_map(|c| due_of(&state, &dir, c)).filter(needs_gh));
    }
    Ok(out)
}

/// Said on the change, once, so the person sees why nothing is happening to it.
fn not_handed(r: &ChangeRef) -> Result<(), OttoError> {
    with_change(r, |path, _, c| {
        if c.timeline.last().is_some_and(|m| m.what == NEEDS_GH) {
            return Ok(());
        }
        c.moment("otto", NEEDS_GH);
        moved(path, c, "otto", NEEDS_GH)
    })
}

/// The lander takes an approved change in hand. Taking one already in hand again is fine: a wake
/// that didn't finish landing it is picked up by the next.
pub fn claim(lander: &str, r: &ChangeRef) -> Result<Due, OttoError> {
    let lander = require_lander(lander)?;
    let run = crate::paths::resolve_run_id(&r.run)?;
    if due_needing_gh()?.iter().any(|d| d.run == run && d.n == r.n) {
        not_handed(r)?;
        return Err(OttoError::conflict(format!("change {} {NEEDS_GH}. It is not yours to land: leave it, and go on to the next", r.display())));
    }
    with_change(r, |path, state, c| {
        refuse_unless(&r.run, c, &[ChangeState::Approved, ChangeState::Landing], "landed")?;
        if on_record(state, c).is_none() {
            return Err(no_approval(r));
        }
        let fresh = c.state == ChangeState::Approved;
        if fresh {
            c.enter(ChangeState::Landing);
            c.moment("lander", "started landing it");
            moved(path, c, &lander, "started landing it")?;
        }
        let mut due = due_of(state, path, c).expect("landing is due");
        if fresh {
            due.todo = "land".to_string();
        }
        Ok(due)
    })
}

/// Whether `head` is what the person approved: the approved commit itself, or one with the same
/// patch against where it meets the base now — a clean rebase. Anything else is refused (exit 2):
/// record it with `rebased` so the person looks again, or `bounce` it to its author.
///
/// What was approved is read from the record kept outside the run (`crate::apps::changes::approvals`), which no
/// wake can write. The run's index gives only where the change is — being landed, or on its pull
/// request — and its latest version's number: its `decision`, repository and base are not looked at.
pub fn check(lander: &str, r: &ChangeRef, head: &str) -> Result<String, OttoError> {
    let lander_id = require_lander(lander)?;
    let state = crate::state::read_run(&r.run)?;
    let dir = crate::paths::run_dir(&r.run)?;
    let c = read_index(&dir)?.changes.into_iter().find(|c| c.n == r.n).ok_or_else(|| OttoError::not_found(format!("{} has no change {}", state.label(), r.n)))?;
    let a = on_record(&state, &c).ok_or_else(|| no_approval(r))?;
    let d = &a.record;
    let repo = Path::new(&d.repo);
    let base = base_ref(repo, &d.base);
    let sha = rev(repo, head)?;
    // A commit with no patch of its own against the base — the base itself, say — matches nothing.
    // Or against a commit the lander has already asked otto to land in this wake: the second change
    // on one base is rebased onto the first one's requested head, which the base doesn't have yet.
    // This is the lander's own check before it asks; the landing step judges against the remote.
    let same_patch = || {
        patch_id_against(repo, &base, &sha).is_ok_and(|id| id == a.patch_id)
            || crate::apps::changes::landing::requested_heads(&lander_id, r).iter().any(|h| {
                h != &sha && ok(repo, &["merge-base", "--is-ancestor", h, &sha]) && patch_id_against(repo, h, &sha).is_ok_and(|id| id == a.patch_id)
            })
    };
    // Merging its pull request: what merges must be what the pull request had when the person said
    // to merge it, not a commit someone else added since. Where the record allows later versions
    // without the person, what the lander pushed for the latest one.
    if let (true, Some(asked)) = (matches!(c.state, ChangeState::PrOpen | ChangeState::ReadyToMerge), d.merge_asked.as_ref()) {
        let pr = c.pr.as_ref().ok_or_else(|| OttoError::conflict(format!("DO NOT ACT: change {} has no pull request on record", r.display())))?;
        let pushed = if a.later { pr.head.as_str() } else { asked.head.as_str() };
        if sha == pushed || same_patch() {
            return Ok(format!("ok: {} is what was pushed to its pull request — merge it", short_sha(&sha)));
        }
        return Err(OttoError::conflict(format!(
            "DO NOT ACT: its pull request's head {} isn't what the lander pushed ({}) — someone else pushed to it. Look at what \
             they added; it goes back to its author with `otto state change relay`, not into main",
            short_sha(&sha),
            short_sha(pushed)
        )));
    }
    if c.state != ChangeState::Landing {
        return Err(OttoError::conflict(format!("DO NOT ACT: change {} is {}, not being landed — claim it first", r.display(), c.state.as_str())));
    }
    if sha == a.sha {
        return Ok(format!("ok: {} is v{}, as approved", short_sha(&sha), a.version));
    }
    if same_patch() {
        return Ok(format!("ok: {} is v{} rebased onto {} with the same patch — a clean rebase of what was approved", short_sha(&sha), a.version, base));
    }
    Err(OttoError::conflict(format!(
        "DO NOT ACT: {} is not what was approved — v{} was {}, and this one's patch differs (the code around it changed, or \
         the commits did). Record it with `otto state change rebased {} {} --head {}` so the person looks again, or bounce it \
         to its author",
        short_sha(&sha),
        a.version,
        short_sha(&a.sha),
        crate::paths::short_id(lander),
        r.display(),
        short_sha(&sha)
    )))
}

/// The lander says it landed. For a change that lands by a push to its base branch that is not
/// the lander's to say: the landing step (`crate::apps::changes::landing`) pushes it and marks it landed, so this
/// is refused, naming `request-land`. Only a change whose record says pull request gets past that,
/// and then otto looks for itself: the base must contain the commit.
pub fn landed(lander: &str, r: &ChangeRef, sha: &str, note: Option<&str>) -> Result<Change, OttoError> {
    let lander = require_lander(lander)?;
    let note = check_say(note, "--note")?;
    with_change(r, |path, state, c| {
        refuse_unless(&r.run, c, &[ChangeState::Landing], "marked landed")?;
        if !on_record(state, c).is_some_and(|a| a.record.mode == LandMode::Pr) {
            return Err(OttoError::conflict(format!(
                "change {} isn't marked landed by the lander: otto lands it and records that itself. Ask for it with                  `otto state change request-land {} {} --head <the commit that lands>`, stop work on it, and `otto state change due`                  says how it went at the next wake",
                r.display(),
                crate::paths::short_id(&lander),
                r.display()
            )));
        }
        let repo = Path::new(&c.repo);
        let sha = rev(repo, sha)?;
        // On its base branch: the remote's, or the main checkout's own.
        let base = base_ref(repo, &c.base);
        let local_base = ok(repo, &["merge-base", "--is-ancestor", &sha, &format!("refs/heads/{}", c.base)]);
        if !local_base && !ok(repo, &["merge-base", "--is-ancestor", &sha, &base]) {
            return Err(OttoError::conflict(format!(
                "{base} doesn't contain {} — it hasn't landed yet, or this checkout hasn't heard (`git -C {} fetch`)",
                short_sha(&sha),
                c.repo
            )));
        }
        mark_landed(path, state, c, &lander, &sha, local_base, note)?;
        Ok(c.clone())
    })
}

/// What landing does to the change once its commit is known to be on the base branch: marked
/// landed, its author told and woken. `landed` (the lander said so, otto looked) and the landing
/// step (`crate::apps::changes::landing`, which pushed it) both end here.
fn mark_landed(path: &Path, state: &mut RunState, c: &mut Change, lander: &str, sha: &str, local_base: bool, note: Option<String>) -> Result<(), OttoError> {
    let (sha, lander) = (sha.to_string(), lander.to_string());
    c.landed = Some(Landed { sha: sha.clone(), at: Timestamp::now(), local_base, note: note.clone() });
    c.enter(ChangeState::Landed);
    let what = format!("landed on {} at {}{}", c.base, short_sha(&sha), note.as_ref().map(|n| format!(" — {n}")).unwrap_or_default());
    c.moment("lander", &what);
    let checkout = if local_base {
        String::new()
    } else {
        format!("\n\nThe main checkout's own {} doesn't have it yet; anything you run from there runs the old code until it is updated.", c.base)
    };
    let body = format!(
        "It landed on {} at {}.{}{checkout}\n\nDo whatever comes after it landing — what your instructions say follows — and nothing \
         more to the change itself.",
        c.base,
        short_sha(&sha),
        note.as_ref().map(|n| format!(" The lander says: {n}")).unwrap_or_default()
    );
    tell_author(path, state, c, NoteFrom::Otto, "landed", &body)?;
    wake_soon(path, state, WakeCause::ChangeLanded)?;
    moved(path, c, &lander, &what)?;
    Ok(())
}

/// The landing step pushed `sha` to the change's base branch itself (`crate::apps::changes::landing`): the change
/// is marked landed without asking this checkout's refs, which a wake can write.
pub(crate) fn landed_by_step(lander: &str, r: &ChangeRef, sha: &str, local_base: bool, note: Option<&str>) -> Result<Change, OttoError> {
    with_change(r, |path, state, c| {
        refuse_unless(&r.run, c, &[ChangeState::Landing], "marked landed")?;
        mark_landed(path, state, c, lander, sha, local_base, note.map(str::to_string))?;
        Ok(c.clone())
    })
}

/// The landing step says what it decided about a change, on the change, without moving it.
pub(crate) fn step_said(r: &ChangeRef, what: &str) -> Result<(), OttoError> {
    with_change(r, |path, _, c| {
        c.moment("otto", what);
        moved(path, c, "otto", what)
    })
}

/// The change as its index has it, its run, and the approval on record for it.
pub(crate) fn for_step(r: &ChangeRef) -> Result<(Change, Option<OnRecord>), OttoError> {
    let state = crate::state::read_run(&r.run)?;
    let dir = crate::paths::run_dir(&r.run)?;
    let c = read_index(&dir)?.changes.into_iter().find(|c| c.n == r.n).ok_or_else(|| OttoError::not_found(format!("{} has no change {}", state.label(), r.n)))?;
    let a = on_record(&state, &c);
    Ok((c, a))
}

/// Wake the lander now, when it is asleep: the landing step has a result for it.
pub(crate) fn wake_lander(lander: &str) -> Result<(), OttoError> {
    crate::state::transaction(lander, |path, state| wake_soon(path, state, WakeCause::ChangeLanded))
}

/// Where the repository's `origin` is, as its own config says when the person approves.
fn origin_url(repo: &str) -> Option<String> {
    git(Path::new(repo), &["config", "--get", "remote.origin.url"]).ok().map(|u| u.trim().to_string()).filter(|u| !u.is_empty())
}

/// The lander couldn't land it — a conflict, tests red after a rebase — and it goes back to its
/// author, with why.
pub fn bounce(lander: &str, r: &ChangeRef, reason: &str) -> Result<Change, OttoError> {
    let lander = require_lander(lander)?;
    let reason = check_say(Some(reason), "--reason")?.ok_or_else(|| OttoError::usage("say why, with --reason"))?;
    with_change(r, |path, state, c| {
        refuse_unless(&r.run, c, &[ChangeState::Approved, ChangeState::Landing], "sent back")?;
        c.decision = None;
        c.enter(ChangeState::Revising);
        c.moment("lander", format!("couldn't land it: {reason}"));
        let body = format!(
            "The lander couldn't land it:\n\n{reason}\n\nFix that in the same worktree — rebase onto {} if it says so — commit, and \
             submit it again with the same key. It goes back to the person as the next version.",
            c.base
        );
        tell_author(path, state, c, NoteFrom::Otto, "bounced", &body)?;
        wake_soon(path, state, WakeCause::Note)?;
        moved(path, c, &lander, &format!("couldn't land it: {reason}"))?;
        Ok(c.clone())
    })
}

/// The lander rebased it onto a base that moved, and the patch changed — the code around it did —
/// so it goes back to the person as a new version, the lander's.
pub fn rebased(lander: &str, r: &ChangeRef, head: &str) -> Result<Change, OttoError> {
    let lander = require_lander(lander)?;
    with_change(r, |path, state, c| {
        refuse_unless(&r.run, c, &[ChangeState::Landing], "rebased")?;
        let repo = PathBuf::from(&c.repo);
        let sha = rev(&repo, head)?;
        let snap = snapshot(&repo, &base_ref(&repo, &c.base), &sha)?;
        let k = c.latest().k + 1;
        let dir = c.dir();
        std::fs::create_dir_all(path.join(&dir))?;
        let patch = if snap.patch.len() > PATCH_MAX_BYTES {
            None
        } else {
            let rel = format!("{dir}/v{k}.patch");
            crate::state::write_atomic(&path.join(&rel), &String::from_utf8_lossy(&snap.patch))?;
            Some(rel)
        };
        let summary = c.latest().summary.clone();
        let (file, words, pr_file) = (c.latest().file.clone(), c.latest().words, c.latest().pr_file.clone());
        let tests = c.latest().tests.clone();
        // The same work on a newer base: what showed it working is still the author's word for it.
        let evidence = c.latest().evidence.clone();
        let no_evidence = c.latest().no_evidence.clone();
        c.versions.push(ChangeVersion {
            k,
            sha: sha.clone(),
            base_sha: snap.base_sha,
            patch_id: snap.patch_id,
            at: Timestamp::now(),
            by: "lander".into(),
            wake: None,
            patch,
            patch_bytes: snap.patch.len() as u64,
            commits: snap.commits,
            stat: snap.stat,
            summary,
            file,
            words,
            pr_file,
            tests,
            why: None,
            evidence,
            no_evidence,
            realdiff: None,
        });
        c.decision = None;
        c.enter(ChangeState::Review);
        let what = format!("rebased it onto {} as v{k} ({}); the code around it changed, so it needs another look", c.base, short_sha(&sha));
        c.moment("lander", &what);
        let body = format!(
            "The lander rebased it onto {} as v{k}, at {}, and it is back with the person: the code around it changed. Nothing for you \
             to do unless they ask for changes — if they do, start from {}, not your branch.",
            c.base,
            short_sha(&sha),
            short_sha(&sha)
        );
        tell_author(path, state, c, NoteFrom::Otto, "rebased", &body)?;
        moved(path, c, &lander, &what)?;
        Ok(c.clone())
    })
}

/// The lander cleaned up after it. otto looks for itself: no worktree on its branch, and no branch,
/// unless what was left is said.
pub fn cleaned(lander: &str, r: &ChangeRef, left: Option<&str>) -> Result<Change, OttoError> {
    let lander = require_lander(lander)?;
    let left = check_say(left, "--left")?;
    with_change(r, |path, _state, c| {
        if !c.state.is_over() {
            return Err(OttoError::conflict(format!("change {} is {}: there is nothing to clean up after yet", r.display(), c.state.as_str())));
        }
        if left.is_none() {
            let repo = Path::new(&c.repo);
            if let Some(wt) = worktree_of(repo, &c.branch) {
                return Err(OttoError::conflict(format!("{wt} is still a worktree on {} — remove it, or say what was left and why with --left", c.branch)));
            }
            if branch_exists(repo, &c.branch) {
                return Err(OttoError::conflict(format!("branch {} is still there — delete it, or say why it stays with --left", c.branch)));
            }
        }
        c.cleaned = Some(Cleaned { at: Timestamp::now(), left: left.clone() });
        let what = match &left {
            Some(l) => format!("cleaned up, leaving {l}"),
            None => "removed its worktree and branch".to_string(),
        };
        c.moment("lander", &what);
        moved(path, c, &lander, &what)?;
        Ok(c.clone())
    })
}

// ---------------------------------------------------------------------------
// Pull requests
// ---------------------------------------------------------------------------

fn pr_number(url: &str) -> Option<u32> {
    url.trim_end_matches('/').rsplit('/').next()?.parse().ok()
}

/// The lander pushed it to its pull request: opened it (`url`), or pushed the next version to it.
/// Its author hears the first time, so it knows reviewers' asks will come.
pub fn pr_pushed(lander: &str, r: &ChangeRef, head: &str, url: Option<&str>, auto_merge: bool) -> Result<Change, OttoError> {
    let lander = require_lander(lander)?;
    with_change(r, |path, state, c| {
        refuse_unless(&r.run, c, &[ChangeState::Landing], "pushed to a pull request")?;
        if c.decision.as_ref().is_none_or(|d| d.mode != LandMode::Pr) {
            return Err(OttoError::conflict(format!("change {} was approved to land on {}, not as a pull request", r.display(), c.base)));
        }
        let head = rev(Path::new(&c.repo), head)?;
        // A push a pre-push hook refused is easy to miss in piped output; the remote is what reviewers see.
        let branch = format!("refs/heads/{}", c.branch);
        let on_remote = git(Path::new(&c.repo), &["ls-remote", "origin", &branch])
            .map_err(|e| OttoError::conflict(format!("couldn't ask origin where {} is ({e}); try again once it answers", c.branch)))?;
        let again = "look at what the push said, push again, then run this again";
        match on_remote.split_whitespace().next() {
            Some(sha) if sha == head => {}
            Some(sha) => return Err(OttoError::conflict(format!("origin's {} is at {}, not {}: the push didn't reach it — {again}", c.branch, short_sha(sha), short_sha(&head)))),
            None => return Err(OttoError::conflict(format!("origin has no branch {}: the push didn't reach it — {again}", c.branch))),
        }
        let k = c.latest().k;
        let what = match (&mut c.pr, url) {
            (Some(pr), _) => {
                pr.head = head.clone();
                pr.ci = Some("pending".into());
                format!("pushed v{k} to its pull request ({})", short_sha(&head))
            }
            (None, Some(url)) => {
                let url = url.trim().to_string();
                if !url.starts_with("http") {
                    return Err(OttoError::usage(format!("--url {url:?}: the pull request's address")));
                }
                c.pr = Some(Pr {
                    number: pr_number(&url),
                    url: url.clone(),
                    opened_at: Timestamp::now(),
                    head: head.clone(),
                    auto_merge,
                    ci: Some("pending".into()),
                    review: None,
                    mergeable: None,
                    seen: None,
                    seen_at: None,
                });
                format!("opened its pull request: {url}{}", if auto_merge { ", to merge once approved and passing" } else { "" })
            }
            (None, None) => return Err(OttoError::usage("it has no pull request yet: say where it is, with --url")),
        };
        c.enter(ChangeState::PrOpen);
        c.moment("lander", &what);
        if url.is_some() {
            let body = format!(
                "Its pull request is open: {}. What reviewers ask, and CI failing, comes to you as notes like this one: \
                 change the code in the same worktree and submit it again with the same key, and the lander pushes it to \
                 the pull request. A reply to a reviewer is `otto state change reply`; the person posts it.",
                c.pr.as_ref().map(|p| p.url.as_str()).unwrap_or("")
            );
            tell_author(path, state, c, NoteFrom::Otto, "pr-opened", &body)?;
        }
        moved(path, c, &lander, &what)?;
        Ok(c.clone())
    })
}

/// What the lander saw on its pull request: CI, review, whether it merges cleanly, and GitHub's
/// `updatedAt`, so the same news isn't news twice. Approved and passing, with nothing to merge it
/// itself, it is the person's to merge.
pub struct Seen<'a> {
    pub updated: &'a str,
    pub ci: Option<&'a str>,
    pub review: Option<&'a str>,
    pub mergeable: Option<&'a str>,
    pub what: Option<&'a str>,
}

pub fn pr_seen(babysitter: &str, r: &ChangeRef, seen: &Seen) -> Result<Change, OttoError> {
    let babysitter = require_babysitter(babysitter)?;
    let what = check_say(seen.what, "--what")?;
    let one_of = |value: Option<&str>, allowed: &[&str], flag: &str| -> Result<Option<String>, OttoError> {
        match value.map(str::trim) {
            None => Ok(None),
            Some(v) if allowed.contains(&v) => Ok(Some(v.to_string())),
            Some(v) => Err(OttoError::usage(format!("{flag} {v:?}: one of {}", allowed.join(", ")))),
        }
    };
    let ci = one_of(seen.ci, &["pending", "passing", "failing"], "--ci")?;
    let review = one_of(seen.review, &["approved", "changes-requested", "waiting", "none"], "--review")?;
    let mergeable = one_of(seen.mergeable, &["clean", "behind", "conflicting"], "--mergeable")?;
    with_change(r, |path, _state, c| {
        if c.state.is_over() || c.pr.is_none() {
            return Err(OttoError::conflict(format!("change {} has no open pull request", r.display())));
        }
        let pr = c.pr.as_mut().expect("checked");
        pr.seen = Some(seen.updated.trim().to_string());
        pr.seen_at = Some(Timestamp::now());
        if ci.is_some() {
            pr.ci = ci.clone();
        }
        if review.is_some() {
            pr.review = review.clone();
        }
        if mergeable.is_some() {
            pr.mergeable = mergeable.clone();
        }
        let ready = pr.ci.as_deref() == Some("passing")
            && matches!(pr.review.as_deref(), Some("approved" | "none"))
            && pr.mergeable.as_deref() != Some("conflicting")
            && !pr.auto_merge;
        match c.state {
            ChangeState::PrOpen if ready => {
                c.enter(ChangeState::ReadyToMerge);
                c.moment("reviewer", "approved and passing — ready for you to merge");
            }
            ChangeState::ReadyToMerge if !ready => c.enter(ChangeState::PrOpen),
            _ => {}
        }
        if let Some(what) = &what {
            c.moment("reviewer", what);
            moved(path, c, &babysitter, what)?;
        }
        Ok(c.clone())
    })
}

/// What the babysitter may change on a change's pull request without the person: their words, or
/// (`None`, or `none`) nothing. Its process said, when it was approved; this is the person changing it.
pub fn allow(r: &ChangeRef, words: Option<&str>) -> Result<Decided, OttoError> {
    let words = crate::config::allowed_changes(check_say(words, "what may change")?);
    with_change(r, |path, _state, c| {
        if c.state.is_over() || c.decision.as_ref().is_none_or(|d| d.mode != LandMode::Pr) {
            return Err(OttoError::conflict(format!(
                "change {} isn't approved as a pull request: what may change without you is for one",
                r.display()
            )));
        }
        crate::apps::changes::approvals::update(&r.run, c.n, |record| record.allow_changes = words.clone())?;
        c.decision.as_mut().expect("checked").allow_changes = words.clone();
        let what = match &words {
            Some(w) => format!("let the babysitter change it without asking: {w}"),
            None => "let the babysitter change nothing without asking".to_string(),
        };
        c.moment("you", &what);
        moved(path, c, "person", &what)?;
        Ok(Decided { reference: r.display(), title: c.title.clone(), state: c.state, note: None, how: None, wake: None })
    })
}

/// What the babysitter's fix is.
pub struct Fix<'a> {
    /// The commit, on top of what its pull request has.
    pub head: &'a str,
    /// What it changed and why, for the person reading the change.
    pub summary: &'a str,
    pub tests: Option<&'a str>,
    /// Why this is within what the person allowed: the words it went by, or their answer.
    pub why: &'a str,
}

/// The babysitter changed the code on a change's pull request itself, as the person allowed — its
/// process's `allowChanges`, or their answer to what it asked. It goes to the pull request without
/// asking again, like its author's next version: the lander pushes it. otto doesn't judge the size of
/// it; the words do, and the person takes the risk of how they read.
pub fn fix(babysitter: &str, r: &ChangeRef, f: &Fix) -> Result<Change, OttoError> {
    let babysitter = require_babysitter(babysitter)?;
    let summary = f.summary.trim();
    if summary.is_empty() || summary.len() > SUMMARY_MAX_BYTES {
        return Err(OttoError::usage(format!("--summary-file: what it changed and why, 1 to {SUMMARY_MAX_BYTES} bytes")));
    }
    let why = check_say(Some(f.why), "--why")?.ok_or_else(|| OttoError::usage("--why: why this is within what the person allowed"))?;
    let tests = f.tests.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    with_change(r, |path, state, c| {
        refuse_unless(&r.run, c, &[ChangeState::PrOpen, ChangeState::ReadyToMerge, ChangeState::Revising], "fixed")?;
        let Some(d) = c.decision.as_ref().filter(|_| c.pr.is_some()) else {
            return Err(OttoError::conflict(format!("change {} has no pull request: its author changes it", r.display())));
        };
        // What the person allows is what their approval on record says, not the index: its words,
        // or their answer to what this babysitter asked about the version the pull request has.
        let record = record_of(state, c);
        let answered = record.as_ref().and_then(|d| d.answered.as_ref()).is_some_and(|a| a.by == babysitter && a.version == c.latest().k);
        let allowed = on_record(state, c).and_then(|a| a.record.allow_changes);
        let _ = d;
        if allowed.is_none() && !answered {
            return Err(OttoError::conflict(format!(
                "the person allows no change to {} without them — relay it to its author, or, its author finished, ask them (`otto state \
                 change ask --by`)",
                r.display()
            )));
        }
        let repo = PathBuf::from(&c.repo);
        let sha = rev(&repo, f.head)?;
        let latest = c.latest().clone();
        if !ok(&repo, &["merge-base", "--is-ancestor", &latest.sha, &sha]) {
            return Err(OttoError::usage(format!("{} isn't on top of v{} ({}), which its pull request has: start from that", short_sha(&sha), latest.k, short_sha(&latest.sha))));
        }
        if sha == latest.sha {
            return Err(OttoError::usage("that is the pull request's commit already: commit the fix on top of it"));
        }
        let snap = snapshot(&repo, &base_ref(&repo, &c.base), &sha)?;
        let k = latest.k + 1;
        let dir = c.dir();
        std::fs::create_dir_all(path.join(&dir))?;
        let patch = if snap.patch.len() > PATCH_MAX_BYTES {
            None
        } else {
            let rel = format!("{dir}/v{k}.patch");
            crate::state::write_atomic(&path.join(&rel), &String::from_utf8_lossy(&snap.patch))?;
            Some(rel)
        };
        let summary_rel = write_said(path, &dir, k, summary)?;
        c.versions.push(ChangeVersion {
            k,
            sha: sha.clone(),
            base_sha: snap.base_sha,
            patch_id: snap.patch_id.clone(),
            at: Timestamp::now(),
            by: "babysitter".into(),
            wake: None,
            patch,
            patch_bytes: snap.patch.len() as u64,
            commits: snap.commits,
            stat: snap.stat,
            summary: summary_rel,
            file: None,
            words: None,
            pr_file: None,
            tests,
            why: Some(why.clone()),
            evidence: Vec::new(),
            no_evidence: None,
            realdiff: None,
        });
        let d = c.decision.as_mut().expect("checked");
        d.version = k;
        d.sha = sha.clone();
        d.patch_id = snap.patch_id;
        c.enter(ChangeState::Approved);
        let what = format!("v{k}: changed it on its pull request without asking ({}): {why}", allowed.as_deref().map(|a| format!("allowed: {a}")).unwrap_or_else(|| "as you answered".to_string()));
        c.moment("babysitter", &what);
        let worktree = c.worktree.clone().unwrap_or_else(|| c.repo.clone());
        let body = format!(
            "The babysitter changed it on its pull request as v{k}, at {}, without the person — {why}. What it did:\n\n{}\n\nBefore \
             you change it again, bring your branch to that commit: `git -C {worktree} merge --ff-only {sha}`. A version without it is refused.",
            short_sha(&sha),
            first_line(summary)
        );
        tell_author(path, state, c, NoteFrom::Otto, "fixed", &body)?;
        moved(path, c, &babysitter, &what)?;
        Ok(c.clone())
    })
}

/// Hand what a reviewer, or CI, asked of its pull request to the change's author, in their words.
/// The author changes the code and submits again; the lander pushes that to the pull request.
///
/// While its next version waits on the person or the lander, the author is told and the change
/// stays where it is: what was said is about the version on the pull request, and pulling the
/// next one back would undo the person's review.
pub fn relay(by: &str, r: &ChangeRef, who: &str, text: &str) -> Result<Change, OttoError> {
    // The lander too: a push to its pull request refused because someone else pushed is its author's to sort out.
    let (babysitter, _) = require_lander_or_babysitter(by)?;
    let who = who.trim();
    let text = check_say(Some(text), "--text")?.ok_or_else(|| OttoError::usage("--text: what they asked"))?;
    with_change(r, |path, state, c| {
        let waiting = [ChangeState::Review, ChangeState::Approved];
        refuse_unless(&r.run, c, &[&waiting[..], &[ChangeState::PrOpen, ChangeState::ReadyToMerge, ChangeState::Revising, ChangeState::Landing]].concat(), "sent back")?;
        if c.pr.is_none() {
            return Err(OttoError::conflict(format!("change {} has no pull request: send it back with `bounce`", r.display())));
        }
        let next = match c.state {
            ChangeState::Review => Some(format!("v{} is waiting for the person's review", c.latest().k)),
            ChangeState::Approved => Some(format!("v{} is approved and waiting for the lander", c.decision.as_ref().map_or(c.latest().k, |d| d.version))),
            _ => None,
        };
        if next.is_none() {
            c.enter(ChangeState::Revising);
        }
        c.moment("reviewer", format!("{who}: {}", first_line(&text)));
        let (from, event) = relay_source(who);
        let url = c.pr.as_ref().map(|p| p.url.clone()).unwrap_or_default();
        let then = match &next {
            Some(next) => format!(
                "That is about the version on the pull request; {next}. If that version already does what it asks, there is \
                 nothing to change. If not, make it in the same worktree, commit, and submit again with the same key: it goes \
                 back to the person's review. "
            ),
            None => "If it asks for a change, make it in the same worktree, commit, and submit again with the same key — the lander \
                     pushes it to the pull request. "
                .to_string(),
        };
        let body = format!(
            "On its pull request ({url}), {who} said:\n\n{text}\n\n{then}If it asks a question, draft the answer with `otto state \
             change reply`. If it needs the person's judgement, `otto state change ask`."
        );
        tell_author(path, state, c, from, event, &body)?;
        wake_soon(path, state, WakeCause::Note)?;
        moved(path, c, &babysitter, &format!("{who}: {}", first_line(&text)))?;
        Ok(c.clone())
    })
}

/// Whether one of the change's versions is on `base`: its head an ancestor of it, or a commit on it
/// since the version's merge-base with the same `git patch-id --stable` (a rebase or a one-commit
/// squash). Newest version first; a version the person already saw merged may be an older one.
fn work_on_base(repo: &Path, base: &str, c: &Change) -> bool {
    c.versions.iter().rev().any(|v| {
        if ok(repo, &["merge-base", "--is-ancestor", &v.sha, base]) {
            return true;
        }
        let range = format!("{}..{base}", v.base_sha);
        let Ok(log) = git_raw(repo, &["log", "-p", "--no-merges", "--no-color", "--no-ext-diff", "--no-textconv", "--find-renames", &range], None) else {
            return false;
        };
        let Ok(ids) = git_raw(repo, &["patch-id", "--stable"], Some(&log)) else { return false };
        String::from_utf8_lossy(&ids).lines().any(|l| l.split_whitespace().next() == Some(v.patch_id.as_str()))
    })
}

fn first_line(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if line.chars().count() > 160 { format!("{}…", line.chars().take(159).collect::<String>()) } else { line.to_string() }
}

/// Its pull request was merged: `sha` is on the base branch, which otto checks as for `landed`.
/// The author is told, and woken to do what follows. Its author may say so too, when nobody else
/// has: otto checks the commit just the same, and that its own work is on base (`work_on_base`).
pub fn merged(by: &str, r: &ChangeRef, sha: &str) -> Result<Change, OttoError> {
    let (by, role) = match require_lander_or_babysitter(by) {
        Ok(found) => found,
        Err(_) if crate::paths::resolve_run_id(by)? == r.run => (r.run.clone(), "author"),
        Err(not_either) => return Err(not_either),
    };
    with_change(r, |path, state, c| {
        // In review or approved, its next version is waiting while the one already on the pull request merged.
        let waiting = [ChangeState::Review, ChangeState::Approved];
        refuse_unless(&r.run, c, &[&waiting[..], &[ChangeState::PrOpen, ChangeState::ReadyToMerge, ChangeState::Revising, ChangeState::NeedsYou]].concat(), "marked merged")?;
        let was_waiting = waiting.contains(&c.state).then(|| c.latest().k);
        if (was_waiting.is_some() || role == "author") && c.pr.is_none() {
            return Err(OttoError::conflict(format!("change {} has no pull request to have merged", r.display())));
        }
        let was_asking = c.state == ChangeState::NeedsYou;
        let repo = Path::new(&c.repo);
        let sha = rev(repo, sha)?;
        let base = base_ref(repo, &c.base);
        if !ok(repo, &["merge-base", "--is-ancestor", &sha, &base]) {
            return Err(OttoError::conflict(format!("{base} doesn't contain {} — fetch first (`git -C {} fetch`)", short_sha(&sha), c.repo)));
        }
        // Its author's word alone isn't enough: its own work must be on base, as it is or squashed
        // to one commit. The lander and the babysitter may record a multi-commit squash.
        if role == "author" && !work_on_base(repo, &base, c) {
            return Err(OttoError::conflict(format!(
                "change {}'s own work isn't on {base}: neither v{}'s head {} nor a commit with its patch is there. \
                 An author may mark merged only what merged its own commits (fast-forward, rebase or a one-commit squash); \
                 for any other merge, the lander or the babysitter records it (`otto state change merged` from their run)",
                r.display(),
                c.latest().k,
                short_sha(&c.latest().sha)
            )));
        }
        let local_base = ok(repo, &["merge-base", "--is-ancestor", &sha, &format!("refs/heads/{}", c.base)]);
        c.landed = Some(Landed { sha: sha.clone(), at: Timestamp::now(), local_base, note: None });
        c.replies.retain(|r| r.state == ReplyState::Posted);
        c.enter(ChangeState::Merged);
        let mut what = format!("its pull request was merged into {} at {}", c.base, short_sha(&sha));
        if was_asking {
            let who = if c.ask.as_ref().is_some_and(|a| a.by.is_some()) { "the babysitter" } else { "its author" };
            what.push_str(&format!("; what {who} asked about it no longer needs an answer"));
        }
        if let Some(k) = was_waiting {
            what.push_str(&format!("; v{k}, waiting to go to it, won't"));
        }
        c.moment(role, &what);
        if role != "author" {
            let checkout = if local_base { String::new() } else { format!(" The main checkout's own {} doesn't have it yet.", c.base) };
            let body = format!("{what}.{checkout}\n\nDo whatever comes after it landing — what your instructions say follows — and nothing more to the change itself.");
            tell_author(path, state, c, NoteFrom::Otto, "merged", &body)?;
            wake_soon(path, state, WakeCause::ChangeLanded)?;
        }
        moved(path, c, &by, &what)?;
        Ok(c.clone())
    })
}

/// Its pull request was closed without merging — by a reviewer, or by the lander for a change the
/// person dropped.
pub fn closed(by: &str, r: &ChangeRef, reason: &str) -> Result<Change, OttoError> {
    let (by, role) = require_lander_or_babysitter(by)?;
    let reason = check_say(Some(reason), "--reason")?.ok_or_else(|| OttoError::usage("say why, with --reason"))?;
    with_change(r, |path, state, c| {
        if c.pr.is_none() || c.state.is_over() && c.state != ChangeState::Dropped {
            return Err(OttoError::conflict(format!("change {} has no open pull request", r.display())));
        }
        let was_dropped = c.state == ChangeState::Dropped;
        if !was_dropped {
            c.enter(ChangeState::Closed);
        }
        c.replies.retain(|r| r.state == ReplyState::Posted);
        let what = format!("its pull request was closed: {reason}");
        c.moment(role, &what);
        if !was_dropped {
            tell_author(path, state, c, NoteFrom::Otto, "closed", &format!("{what}\n\nIt won't land. The lander removes its worktree and branch."))?;
        }
        moved(path, c, &by, &what)?;
        Ok(c.clone())
    })
}

/// The lander posted a reply the person said to post.
pub fn posted(lander: &str, r: &ChangeRef, comment: &str) -> Result<Change, OttoError> {
    let lander = require_lander(lander)?;
    with_change(r, |path, _state, c| {
        let reply = c
            .replies
            .iter_mut()
            .find(|x| x.comment == comment.trim() && x.state == ReplyState::Post)
            .ok_or_else(|| OttoError::conflict(format!("change {} has no reply to post to {comment}", r.display())))?;
        reply.state = ReplyState::Posted;
        reply.posted_at = Some(Timestamp::now());
        let what = format!("posted the reply to {}", comment.trim());
        c.moment("lander", &what);
        moved(path, c, &lander, &what)?;
        Ok(c.clone())
    })
}

/// The person says to merge its pull request, now that it is approved and passing.
pub fn merge(r: &ChangeRef) -> Result<Decided, OttoError> {
    with_change(r, |path, _state, c| {
        refuse_unless(&r.run, c, &[ChangeState::ReadyToMerge, ChangeState::PrOpen], "merged")?;
        let d = c.decision.as_mut().ok_or_else(|| OttoError::conflict(format!("change {} has no approval on record", r.display())))?;
        let at = Timestamp::now();
        if let Some(head) = c.pr.as_ref().map(|pr| pr.head.clone()) {
            crate::apps::changes::approvals::update(&r.run, c.n, |record| record.merge_asked = Some(crate::apps::changes::approvals::MergeAsked { at, head }))?;
        }
        d.merge_asked = Some(at);
        c.moment("you", "said to merge its pull request");
        moved(path, c, "person", "said to merge its pull request")?;
        Ok(Decided { reference: r.display(), title: c.title.clone(), state: c.state, note: None, how: None, wake: None })
    })
}

/// The person says to post replies its author drafted: the one to `comment`, or all of them.
pub fn post(r: &ChangeRef, comment: Option<&str>) -> Result<Decided, OttoError> {
    with_change(r, |path, _state, c| {
        let mut n = 0;
        for reply in c.replies.iter_mut().filter(|x| x.state == ReplyState::Draft && comment.is_none_or(|w| x.comment == w.trim())) {
            reply.state = ReplyState::Post;
            n += 1;
        }
        if n == 0 {
            return Err(OttoError::conflict(format!("change {} has no drafted reply{}", r.display(), comment.map(|w| format!(" to {w}")).unwrap_or_default())));
        }
        let what = format!("said to post {n} repl{}", if n == 1 { "y" } else { "ies" });
        c.moment("you", &what);
        moved(path, c, "person", &what)?;
        Ok(Decided { reference: r.display(), title: c.title.clone(), state: c.state, note: None, how: None, wake: None })
    })
}

/// The person says not to post replies its author drafted — the one to `comment`, or all of them —
/// including one they said to post that the lander hasn't yet. Its author is told, so it doesn't
/// draft the same reply again.
pub fn discard(r: &ChangeRef, comment: Option<&str>, text: Option<&str>) -> Result<Decided, OttoError> {
    let text = check_say(text, "why")?;
    with_change(r, |path, state, c| {
        let unposted = |x: &Reply| x.state != ReplyState::Posted && comment.is_none_or(|w| x.comment == w.trim());
        let to: Vec<String> = c.replies.iter().filter(|x| unposted(x)).map(|x| x.comment.clone()).collect();
        if to.is_empty() {
            return Err(OttoError::conflict(format!("change {} has no reply waiting to be posted{}", r.display(), comment.map(|w| format!(" to {w}")).unwrap_or_default())));
        }
        c.replies.retain(|x| !unposted(x));
        let what = format!("said not to post the repl{} to {}", if to.len() == 1 { "y" } else { "ies" }, to.join(", "));
        c.moment("you", &what);
        let body = match &text {
            Some(t) => format!("The person {what}, saying:\n\n{t}\n\nNothing is posted to them."),
            None => format!("The person {what}. Nothing is posted to them."),
        };
        let note = tell_author(path, state, c, NoteFrom::Person, "reply-discarded", &body)?;
        moved(path, c, "person", &what)?;
        Ok(Decided { reference: r.display(), title: c.title.clone(), state: c.state, note, how: None, wake: None })
    })
}

/// The person answers what its author asked about it. The author hears it in their words.
pub fn answer(r: &ChangeRef, text: &str) -> Result<Decided, OttoError> {
    let text = check_say(Some(text), "the answer")?.ok_or_else(|| OttoError::usage("say the answer"))?;
    let mut origin: Option<crate::notes::Origin> = None;
    with_change(r, |path, state, c| {
        refuse_unless(&r.run, c, &[ChangeState::NeedsYou], "answered")?;
        let ask = c.ask.as_mut().expect("needs-you has its question");
        let answer = match ask.options.iter().find(|o| o.eq_ignore_ascii_case(text.trim())) {
            Some(o) => o.clone(),
            None => text.clone(),
        };
        // The babysitter's question: the answer goes on the approval's record first, where a wake
        // can't write it, and the index second. Not written there, not answered.
        if let Some(by) = ask.by.clone() {
            let (at, version) = (Timestamp::now(), c.versions.last().map_or(0, |v| v.k));
            crate::apps::changes::approvals::update(&r.run, c.n, |record| record.answered = Some(crate::apps::changes::approvals::Answered { at, version, by })).map_err(|e| {
                let why = e.message.strip_prefix("not approved: ").unwrap_or(&e.message);
                OttoError::new(format!("not answered: answering is the person's, and the answer goes on the approval's record — {why}"), e.code)
            })?;
        }
        let ask = c.ask.as_mut().expect("needs-you has its question");
        ask.answer = Some(answer.clone());
        ask.answered_at = Some(Timestamp::now());
        let question = crate::gate::title(&ask.question, 120);
        let babysitter = ask.by.clone();
        let said = format!("You asked: {question}\n\nThe person answered:\n\n{answer}");
        c.moment("you", format!("answered: {}", first_line(&answer)));
        moved(path, c, "person", &format!("answered: {}", first_line(&answer)))?;
        let Some(babysitter) = babysitter else {
            let asked_in = c.ask.as_ref().and_then(|a| a.asked_in);
            c.enter(ChangeState::Revising);
            c.ask.as_mut().expect("needs-you has its question").asked_in = asked_in;
            // What the author does next depends on whether the answer changes anything, and only
            // from review does the same commit bring it back.
            let next = if asked_in == Some(ChangeState::Review) {
                "The change is with you until you submit it again. If the answer means something should change: commit it in the \
                 same worktree and submit it again with the same key, and it goes back to them as the next version. If nothing \
                 needs to change: submit the same commit again, exactly as it is — no new commit — and it goes back to their review."
            } else {
                "The change is with you. If the answer means something should change: commit it in the same worktree and submit \
                 it again with the same key, and it goes back to them as the next version."
            };
            let said = format!("{said}\n\n{next}");
            let note = tell_author(path, state, c, NoteFrom::Person, "answered", &said)?;
            return Ok(Decided { reference: r.display(), title: c.title.clone(), state: c.state, note, how: None, wake: None });
        };
        // Back on its pull request, the babysitter's to act on.
        c.enter(ChangeState::PrOpen);
        origin = Some(note_origin(c, NoteFrom::Person, "answered"));
        Ok(Decided { reference: r.display(), title: c.title.clone(), state: c.state, note: Some(note_text(&said)), how: None, wake: Some(babysitter) })
    })
    .and_then(|mut d| {
        // Its note is left once the change is written, outside its run's lock.
        if let Some(babysitter) = &d.wake {
            let text = d.note.take().unwrap_or_default();
            // The person's answer, passed to the babysitter: their words, so `from` is the person.
            d.note = Some(crate::notes::add_from(babysitter, &format!("{text}\n\nThe change is {}.", d.reference), false, origin.take().unwrap_or_default())?.id);
        }
        Ok(d)
    })
}

/// Its author drafts a reply to a reviewer's comment, for the person to post.
pub fn reply_draft(r: &ChangeRef, comment: &str, text: &str) -> Result<Change, OttoError> {
    let comment = comment.trim().to_string();
    if comment.is_empty() {
        return Err(OttoError::usage("--comment: the comment it answers, its id or its link"));
    }
    let text = check_say(Some(text), "the reply")?.ok_or_else(|| OttoError::usage("the reply is empty"))?;
    with_change(r, |path, _state, c| {
        if c.pr.is_none() || c.state.is_over() {
            return Err(OttoError::conflict(format!("change {} has no open pull request to reply on", r.display())));
        }
        c.replies.retain(|x| !(x.comment == comment && x.state == ReplyState::Draft));
        c.replies.push(Reply { comment: comment.clone(), text: text.clone(), at: Timestamp::now(), state: ReplyState::Draft, posted_at: None });
        // Answering what was relayed with words rather than code: once the reply is posted, it is
        // with its reviewers again, not its author.
        if c.state == ChangeState::Revising {
            c.enter(ChangeState::PrOpen);
        }
        let what = format!("drafted a reply to {comment}");
        c.moment("author", &what);
        moved(path, c, "author", &what)?;
        Ok(c.clone())
    })
}

/// Its author asks the person something about it, written like a gate's question — answerable
/// cold, options under `## Options` — without stopping its run. Or (`by`) the babysitter asks, for a
/// pull request whose author has finished, and the answer goes to it instead.
pub fn ask_as(by: Option<&str>, r: &ChangeRef, question: &str) -> Result<Change, OttoError> {
    let by = by.map(require_babysitter).transpose()?;
    let question = question.trim();
    if question.is_empty() || question.len() > crate::notes::NOTE_MAX_BYTES {
        return Err(OttoError::usage(format!("a question about a change is 1 to {} bytes", crate::notes::NOTE_MAX_BYTES)));
    }
    let options = crate::gate::parse_options(question);
    let default = crate::gate::parse_default(question, &options);
    with_change(r, |path, _state, c| {
        if c.state.is_over() || c.state == ChangeState::Landing {
            return Err(OttoError::conflict(format!("change {} is {}: there is nothing to decide about it", r.display(), c.state.as_str())));
        }
        // Asked again before the answer: where it stood is where it stood the first time.
        let asked_in = if c.state == ChangeState::NeedsYou { c.ask.as_ref().and_then(|a| a.asked_in) } else { Some(c.state) };
        c.ask = Some(Ask { by: by.clone(), question: question.to_string(), options: options.clone(), default: default.clone(), at: Timestamp::now(), answer: None, answered_at: None, asked_in: None });
        c.enter(ChangeState::NeedsYou);
        c.ask.as_mut().expect("just asked").asked_in = asked_in;
        let what = format!("asked: {}", crate::gate::title(question, 120));
        let who = if by.is_some() { "babysitter" } else { "author" };
        c.moment(who, &what);
        moved(path, c, by.as_deref().unwrap_or(who), &what)?;
        Ok(c.clone())
    })
}

/// Bring a sleeping run back at the next poke, the way a timer its own wake armed would: a check
/// script doesn't stand in front of it, since what it is woken for is a note, not the world. Journalled
/// with why, which is how poke knows what to call the wake it starts.
fn wake_soon(path: &std::path::Path, state: &mut RunState, cause: WakeCause) -> Result<(), OttoError> {
    if state.status != crate::state::Status::Sleeping {
        return Ok(());
    }
    let now = Timestamp::now();
    state.next_wake_at = Some(now);
    state.armed_wake_at = Some(now);
    if state.check.as_ref().is_some_and(|c| !c.pinned) {
        state.check = None;
    }
    crate::event::record(path, &crate::event::Event::TimerArmed { next_wake_at: now, note: Some(cause.label()), cause: Some(cause) })
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// One change, as a list shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    pub reference: String,
    pub run: String,
    pub short: String,
    pub name: String,
    pub n: u32,
    pub key: String,
    pub title: String,
    pub repo: String,
    pub base: String,
    pub branch: String,
    pub state: ChangeState,
    #[serde(rename = "move")]
    pub whose: Move,
    pub since: Timestamp,
    pub submitted_at: Timestamp,
    pub version: u32,
    pub add: u32,
    pub del: u32,
    pub files: usize,
    pub large: bool,
    /// Other open changes to the same repository that touch a file this one does.
    pub overlaps: Vec<String>,
    pub tests: Option<String>,
    pub last: Option<Moment>,
    pub landed_sha: Option<String>,
    /// The step landed it and otto is still installing it: `landing`, with nothing in the lander's hands.
    pub installing: bool,
    /// Its run is over, so nobody can revise it.
    pub author_gone: bool,
    /// Its pull request, when it has one.
    pub pr: Option<Pr>,
    /// What its author asked the person, when it waits on their answer.
    pub asking: Option<String>,
    /// Replies to reviewers drafted for the person to post.
    pub replies: usize,
    /// Why it looks stuck, when it does: its move has sat too long, or it keeps coming back.
    pub stuck: Option<String>,
    /// The process it follows: the one it was approved under, else its repository's now.
    pub process: String,
    /// How it lands, or would if approved now as its process says.
    pub mode: LandMode,
}

/// How long a change may sit with an agent, and with reviewers, before it reads as stuck.
pub const STUCK_AGENT_HOURS: i64 = 6;
pub const STUCK_REVIEW_DAYS: i64 = 3;
/// Times the lander or CI may send it back before that reads as stuck too.
pub const STUCK_BOUNCES: usize = 3;

/// Why `c` looks stuck at `now`, in a few words, or `None`.
pub fn stuck(c: &Change, now: time::OffsetDateTime) -> Option<String> {
    let waited = now - c.state_at.dt();
    let bounces = c.timeline.iter().filter(|m| m.by == "lander" && m.what.starts_with("couldn't land it")).count();
    match c.whose_move() {
        Move::Nobody | Move::You => None,
        _ if bounces >= STUCK_BOUNCES && !c.state.is_over() => Some(format!("sent back {bounces} times")),
        Move::Author | Move::Lander | Move::Babysitter if waited > time::Duration::hours(STUCK_AGENT_HOURS) => Some(format!(
            "{} hasn't moved it in {}h",
            match c.whose_move() {
                Move::Author => "its agent",
                Move::Babysitter => "the babysitter",
                _ => "the lander",
            },
            waited.whole_hours()
        )),
        Move::Reviewers | Move::Ci if waited > time::Duration::days(STUCK_REVIEW_DAYS) => Some(format!(
            "waiting on {} for {} days",
            if c.whose_move() == Move::Ci { "CI" } else { "reviewers" },
            waited.whole_days()
        )),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangesView {
    /// How many wait on the person.
    pub yours: usize,
    /// Open first — the person's move, then the agents', longest waiting first — then finished, newest first.
    pub changes: Vec<Line>,
    /// The lander, when one is set up.
    pub lander: Option<LanderRef>,
    /// The babysitter, once otto has made it.
    pub babysitter: Option<LanderRef>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanderRef {
    pub id: String,
    pub short: String,
    pub name: String,
    /// It exists, and isn't stopped or done.
    pub alive: bool,
    /// otto made it, and nobody has started it yet (`crate::apps::changes::agents`).
    pub not_started: bool,
}

pub fn lander_ref() -> Option<LanderRef> {
    agent_ref(crate::config::lander().ok().flatten()?)
}

/// The babysitter: the run with its role.
pub fn babysitter_ref() -> Option<LanderRef> {
    let runs = crate::state::read_all_runs().ok()?;
    let id = runs.into_iter().find_map(|e| match e {
        crate::state::RunEntry::Readable(s) if s.role.as_deref() == Some(crate::apps::changes::agents::BABYSITTER.role) && !s.status.is_terminal() => Some(s.id),
        _ => None,
    })?;
    agent_ref(id)
}

fn agent_ref(id: String) -> Option<LanderRef> {
    let state = crate::state::read_run(&id).ok();
    Some(LanderRef {
        short: crate::paths::short_id(&id),
        name: state.as_ref().map(|s| s.display_name()).unwrap_or_else(|| id.clone()),
        not_started: state.as_ref().is_some_and(crate::apps::changes::agents::not_started),
        alive: state.is_some_and(|s| !s.status.is_terminal()),
        id,
    })
}

fn line(run: &RunState, short: &str, c: &Change, config: &crate::config::Config) -> Line {
    let v = c.latest();
    let (process, mode) = match &c.decision {
        Some(d) => (d.process.clone().unwrap_or_else(|| crate::config::STANDARD_PROCESS.to_string()), d.mode),
        None => {
            let p = config.process_for(&c.repo);
            (p.name, p.mode)
        }
    };
    let lines = v.stat.add + v.stat.del;
    Line {
        reference: format!("{short}/{}", c.n),
        run: run.id.clone(),
        short: short.to_string(),
        name: run.display_name(),
        n: c.n,
        key: c.key.clone(),
        title: c.title.clone(),
        repo: home_relative(&c.repo),
        base: c.base.clone(),
        branch: c.branch.clone(),
        state: c.state,
        // Approved, its index says, with no approval on record: nothing lands it. It waits on the person.
        whose: if matches!(c.state, ChangeState::Approved | ChangeState::Landing) && on_record(run, c).is_none() { Move::You } else { c.whose_move() },
        since: c.state_at,
        submitted_at: c.versions.first().map(|v| v.at).unwrap_or(c.state_at),
        version: v.k,
        add: v.stat.add,
        del: v.stat.del,
        files: v.stat.files.len(),
        large: lines > LARGE_LINES,
        overlaps: Vec::new(),
        tests: v.tests.clone(),
        last: c.timeline.last().cloned(),
        landed_sha: c.landed.as_ref().map(|l| l.sha.clone()),
        installing: c.state == ChangeState::Landing && crate::apps::changes::landing::installing(&run.id, c.n),
        author_gone: run.status.is_terminal(),
        pr: c.pr.clone(),
        asking: (c.state == ChangeState::NeedsYou).then(|| c.ask.as_ref().map(|a| crate::gate::title(&a.question, 120))).flatten(),
        replies: c.replies.iter().filter(|r| r.state == ReplyState::Draft).count(),
        stuck: stuck(c, crate::clock::now()),
        process,
        mode,
    }
}

/// Every change across every run: open ones, and those finished in the last week (all, with `all`).
pub fn list(all: bool) -> Result<ChangesView, OttoError> {
    let ids = crate::paths::all_run_ids();
    let cutoff = crate::clock::now() - time::Duration::days(DONE_SHOWN_DAYS);
    let config = crate::config::load().unwrap_or_default();
    let mut rows: Vec<(Line, Vec<String>)> = Vec::new();
    for entry in crate::state::read_all_runs()? {
        let crate::state::RunEntry::Readable(state) = entry else { continue };
        let Ok(dir) = crate::paths::run_dir(&state.id) else { continue };
        let short = crate::paths::short_id_among(&state.id, &ids);
        for c in index_or_empty(&dir).changes {
            if c.whose_move() == Move::Nobody && !all && c.state_at.dt() < cutoff {
                continue;
            }
            let files = c.latest().stat.files.iter().map(|f| f.path.clone()).collect();
            rows.push((line(&state, &short, &c, &config), files));
        }
    }
    // Two open changes to one repository that touch one file: whichever lands second may not apply.
    for i in 0..rows.len() {
        if rows[i].0.state.is_over() {
            continue;
        }
        let overlaps: Vec<String> = (0..rows.len())
            .filter(|&j| j != i && !rows[j].0.state.is_over() && rows[j].0.repo == rows[i].0.repo && rows[j].1.iter().any(|f| rows[i].1.contains(f)))
            .map(|j| rows[j].0.reference.clone())
            .collect();
        rows[i].0.overlaps = overlaps;
    }
    let mut changes: Vec<Line> = rows.into_iter().map(|(l, _)| l).collect();
    let rank = |l: &Line| match l.whose {
        Move::You => 0,
        Move::Author | Move::Lander | Move::Babysitter | Move::Reviewers | Move::Ci => 1,
        Move::Nobody => 2,
    };
    changes.sort_by(|a, b| {
        rank(a).cmp(&rank(b)).then_with(|| if rank(a) == 2 { b.since.cmp(&a.since) } else { a.since.cmp(&b.since) })
    });
    Ok(ChangesView { yours: changes.iter().filter(|l| l.whose == Move::You).count(), changes, lander: lander_ref(), babysitter: babysitter_ref() })
}

/// How many changes wait on the person, for a count in the top bar.
pub fn yours() -> usize {
    let mut n = 0;
    let Ok(runs) = crate::state::read_all_runs() else { return 0 };
    for entry in runs {
        let crate::state::RunEntry::Readable(state) = entry else { continue };
        let Ok(dir) = crate::paths::run_dir(&state.id) else { continue };
        n += index_or_empty(&dir).changes.iter().filter(|c| c.whose_move() == Move::You).count();
    }
    n
}

/// Every repository with a change not yet cleaned up after: where the system agents work.
pub fn repos_in_play() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Ok(runs) = crate::state::read_all_runs() else { return out };
    for entry in runs {
        let crate::state::RunEntry::Readable(state) = entry else { continue };
        let Ok(dir) = crate::paths::run_dir(&state.id) else { continue };
        for c in index_or_empty(&dir).changes {
            if !(c.state.is_over() && c.cleaned.is_some()) && !out.contains(&c.repo) {
                out.push(c.repo);
            }
        }
    }
    out.sort();
    out
}

/// A run's own changes, newest first, for its page.
pub fn of_run(state: &RunState) -> Vec<Line> {
    let Ok(dir) = crate::paths::run_dir(&state.id) else { return Vec::new() };
    let short = crate::paths::short_id(&state.id);
    let config = crate::config::load().unwrap_or_default();
    let mut out: Vec<Line> = index_or_empty(&dir).changes.iter().map(|c| line(state, &short, c, &config)).collect();
    out.reverse();
    out
}

/// At a done claim, say on stderr which of the run's changes are still under way: each is unfinished
/// work, and whoever checks the claim will say so.
pub fn warn_open_at_done(id: &str) -> Result<(), OttoError> {
    let open = open_of(&crate::paths::run_dir(id)?);
    if !open.is_empty() {
        let items: Vec<String> = open.iter().map(|item| format!("  - {item}")).collect();
        eprintln!(
            "otto: done, with {} change(s) this run handed back still under way:\n{}\n\
             A change that hasn't landed or been dropped is unfinished work, and whoever checks this claim will say so. \
             Wait for it — its note wakes you — or withdraw it (`otto state change withdraw`) and say why.",
            open.len(),
            items.join("\n")
        );
    }
    Ok(())
}

/// A run's changes that are still under way — for a done claim, where each is unfinished work.
pub fn open_of(run_dir: &Path) -> Vec<String> {
    index_or_empty(run_dir)
        .changes
        .iter()
        .filter(|c| !c.state.is_over())
        .map(|c| format!("change {} \"{}\" is {}", c.n, c.title, c.state.as_str()))
        .collect()
}

/// One change in full: a version of it, its patch and what its author said.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Detail {
    pub line: Line,
    pub change: Change,
    pub version: ChangeVersion,
    /// `None` when it was too big to keep.
    pub patch: Option<String>,
    pub summary: String,
    /// The whole of what its author said, when `summary` is a summary of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub lander: Option<LanderRef>,
    /// The process its repository follows now: what approving it does.
    pub process: crate::config::Process,
    /// To look at it, or land it by hand, from a terminal.
    pub commands: Vec<String>,
    /// The version's evidence, with each text file's words when small enough to show.
    pub evidence: Vec<EvidenceView>,
    /// What the run a person named as the witness found. Nothing is decided from it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub witness: Option<witness::Witnessed>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceView {
    pub name: String,
    pub kind: EvidenceKind,
    pub bytes: u64,
    /// Where it is on disk, for a terminal.
    pub file: String,
    /// A text file's words, when it is small enough to show inline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl EvidenceView {
    fn of(name: String, kind: EvidenceKind, bytes: u64, file: &Path) -> Self {
        let text = (kind == EvidenceKind::Text && bytes as usize <= EVIDENCE_SHOW_MAX_BYTES)
            .then(|| crate::state::links::read_to_string(file).ok())
            .flatten();
        EvidenceView { name, kind, bytes, file: file.display().to_string(), text }
    }
}

/// One file of a version's evidence, to serve: found by the name the version lists, never by a path
/// the asker makes up.
pub fn evidence_file(r: &ChangeRef, k: u32, name: &str) -> Result<(Evidence, Vec<u8>), OttoError> {
    let state = crate::state::read_run(&r.run)?;
    let dir = crate::paths::run_dir(&state.id)?;
    let change = read_index(&dir)?.changes.into_iter().find(|c| c.n == r.n).ok_or_else(|| OttoError::not_found(format!("{} has no change {}", state.label(), r.n)))?;
    let v = change.version(k).ok_or_else(|| OttoError::not_found(format!("change {} has no version {k}", r.display())))?;
    let e = v.evidence.iter().find(|e| e.name == name).cloned().ok_or_else(|| OttoError::not_found(format!("v{k} of change {} has no evidence called {name}", r.display())))?;
    let bytes = crate::state::links::read(dir.join(&e.path)).map_err(|err| OttoError::not_found(format!("{name}: {err}")))?;
    Ok((e, bytes))
}

pub fn read(r: &ChangeRef, version: Option<u32>) -> Result<Detail, OttoError> {
    let state = crate::state::read_run(&r.run)?;
    let dir = crate::paths::run_dir(&state.id)?;
    let ids = crate::paths::all_run_ids();
    let short = crate::paths::short_id_among(&state.id, &ids);
    let change = read_index(&dir)?.changes.into_iter().find(|c| c.n == r.n).ok_or_else(|| OttoError::not_found(format!("{} has no change {}", state.label(), r.n)))?;
    let v = match version {
        Some(k) => change.version(k).cloned().ok_or_else(|| OttoError::not_found(format!("change {} has no version {k}", r.display())))?,
        None => change.latest().clone(),
    };
    let patch = v.patch.as_ref().and_then(|p| crate::state::links::read_to_string(dir.join(p)).ok());
    let summary = crate::state::links::read_to_string(dir.join(&v.summary)).unwrap_or_default();
    let text = v.file.as_ref().and_then(|f| crate::state::links::read_to_string(dir.join(f)).ok());
    let evidence = v
        .evidence
        .iter()
        .map(|e| EvidenceView::of(e.name.clone(), e.kind, e.bytes, &dir.join(&e.path)))
        .collect();
    let repo = home_relative(&change.repo);
    let mut commands = vec![format!("git -C {repo} diff {}...{}", short_sha(&v.base_sha), short_sha(&v.sha))];
    if !change.state.is_over() {
        commands.push(format!("git -C {repo} push origin {}:{}", short_sha(&v.sha), change.base));
    }
    let config = crate::config::load().unwrap_or_default();
    let process = config.process_for(&change.repo);
    let mut line = line(&state, &short, &change, &config);
    if let Ok(all) = list(true) {
        if let Some(l) = all.changes.into_iter().find(|l| l.run == state.id && l.n == r.n) {
            line.overlaps = l.overlaps;
        }
    }
    let witness = witness::report_on(&ChangeRef { run: state.id.clone(), n: r.n }, v.k);
    Ok(Detail { line, change, version: v, patch, summary, text, lander: lander_ref(), process, commands, evidence, witness })
}

/// What changed from one version of a change to a later one.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Delta {
    pub since: u32,
    pub version: u32,
    /// Empty when the two say the same. `None` when it can't be said: `unavailable` says why.
    pub patch: Option<String>,
    /// They sit on different commits of the base, and what the base did is left out.
    pub rebased: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

pub fn delta(r: &ChangeRef, version: Option<u32>, since: u32) -> Result<Delta, OttoError> {
    let state = crate::state::read_run(&r.run)?;
    let dir = crate::paths::run_dir(&state.id)?;
    let c = read_index(&dir)?.changes.into_iter().find(|c| c.n == r.n).ok_or_else(|| OttoError::not_found(format!("{} has no change {}", state.label(), r.n)))?;
    let to = match version {
        Some(k) => c.version(k).ok_or_else(|| OttoError::not_found(format!("change {} has no version {k}", r.display())))?,
        None => c.latest(),
    };
    let from = c.version(since).ok_or_else(|| OttoError::not_found(format!("change {} has no version {since}", r.display())))?;
    if since >= to.k {
        return Err(OttoError::usage(format!("v{since} isn't before v{}: say an earlier version to compare it with", to.k)));
    }
    let rebased = from.base_sha != to.base_sha;
    let (patch, unavailable) = match delta_patch(Path::new(&c.repo), from, to) {
        Ok(patch) if patch.len() > PATCH_MAX_BYTES => (None, Some(format!("What changed since v{since} is too big to show here."))),
        Ok(patch) => (Some(String::from_utf8_lossy(&patch).into_owned()), None),
        Err(why) => (None, Some(why)),
    };
    Ok(Delta { since, version: to.k, patch, rebased, unavailable })
}

/// The diff from `from` to `to`, without what their base did in between: on different commits of
/// the base, `from`'s patch is first replayed onto `to`'s, in an index of its own so the repository
/// and its checkouts aren't touched. `git merge-tree --write-tree` would do this, but is
/// git 2.38, and macOS has older.
fn delta_patch(repo: &Path, from: &ChangeVersion, to: &ChangeVersion) -> Result<Vec<u8>, String> {
    for v in [from, to] {
        for sha in [&v.sha, &v.base_sha] {
            if !ok(repo, &["cat-file", "-e", &format!("{sha}^{{commit}}")]) {
                return Err(format!("v{}'s commit {} is no longer in the repository, so it can't be compared.", v.k, short_sha(sha)));
            }
        }
    }
    let start = if from.base_sha == to.base_sha {
        from.sha.clone()
    } else {
        let old = git_raw(repo, &["diff", "--binary", "--no-color", "--no-ext-diff", "--no-textconv", "--full-index", from.base_sha.as_str(), from.sha.as_str()], None)?;
        let tmp = tempfile::tempdir().map_err(|e| format!("cannot make a temporary index: {e}"))?;
        let index = tmp.path().join("index");
        let replayed = (|| {
            git_run(repo, &["read-tree", to.base_sha.as_str()], None, Some(&index))?;
            git_run(repo, &["apply", "--cached", "--binary", "--whitespace=nowarn"], Some(&old), Some(&index))?;
            git_run(repo, &["write-tree"], None, Some(&index))
        })();
        let tree = replayed.map_err(|_| {
            format!("v{} moved onto newer code that touches the same lines as v{}, so what its author changed can't be told from what the base did.", to.k, from.k)
        })?;
        String::from_utf8_lossy(&tree).trim().to_string()
    };
    git_raw(repo, &["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--find-renames", start.as_str(), to.sha.as_str()], None)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::paths::test_support::TempHome;
    use crate::state::commands::test_init;

    pub(crate) fn sh(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repository with a remote, `main` pushed, and a worktree on branch `fix` one commit ahead.
    pub(crate) struct Repo {
        _tmp: tempfile::TempDir,
        pub(crate) main: PathBuf,
        origin: PathBuf,
        pub(crate) wt: PathBuf,
    }

    pub(crate) fn repo() -> Repo {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin.git");
        let main = tmp.path().join("app");
        let wt = tmp.path().join("wt");
        sh(tmp.path(), &["init", "--quiet", "--bare", "--initial-branch=main", origin.to_str().unwrap()]);
        sh(tmp.path(), &["clone", "--quiet", origin.to_str().unwrap(), main.to_str().unwrap()]);
        std::fs::write(main.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(main.join("b.txt"), "alpha\n").unwrap();
        sh(&main, &["add", "."]);
        sh(&main, &["commit", "--quiet", "-m", "start"]);
        sh(&main, &["push", "--quiet", "origin", "main"]);
        sh(&main, &["remote", "set-head", "origin", "main"]);
        sh(&main, &["worktree", "add", "--quiet", "-b", "fix", wt.to_str().unwrap()]);
        std::fs::write(wt.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        sh(&wt, &["commit", "--quiet", "-am", "shout two"]);
        let main = main.canonicalize().unwrap();
        let wt = wt.canonicalize().unwrap();
        Repo { _tmp: tmp, main, origin, wt }
    }

    /// What the lander does before `pr_pushed`: the commit, on the remote's copy of its branch.
    pub(crate) fn push_to_pr(r: &Repo, sha: &str) {
        sh(&r.main, &["push", "--quiet", "--force", "origin", &format!("{sha}:refs/heads/fix")]);
    }

    pub(crate) fn submit_fix<'a>(r: &'a Repo, title: &'a str) -> Submit<'a> {
        Submit { repo: r.main.to_str().unwrap(), branch: "fix", title, summary: "Shouts the second line.", tests: Some("1 passed"), no_evidence: Some("a test of the plumbing"), ..Default::default() }
    }

    pub(crate) fn change(run: &str, n: u32) -> Change {
        read_index(&crate::paths::run_dir(run).unwrap()).unwrap().changes.into_iter().find(|c| c.n == n).unwrap()
    }

    pub(crate) fn r(run: &str, n: u32) -> ChangeRef {
        ChangeRef { run: run.into(), n }
    }

    /// As the person who looked at its latest version: what approving it names.
    pub(crate) fn seen(r: ChangeRef) -> Looked {
        let k = change(&r.run, r.n).latest().k;
        Looked { r, version: Some(k) }
    }

    pub(crate) fn set_lander(id: &str) {
        crate::config::save_lander(Some(id)).unwrap();
    }

    /// The run's latest note, its text, and its `run.json` entry as written.
    fn last_note(run: &str) -> (String, serde_json::Value) {
        let state = crate::state::read_run(run).unwrap();
        let note = state.notes.last().expect("a note was left").clone();
        let text = crate::notes::read_text(&crate::paths::run_dir(run).unwrap(), &note);
        (text, serde_json::to_value(&note).unwrap())
    }

    fn about_change(n: u32, version: u32, event: &str, title: &str) -> serde_json::Value {
        serde_json::json!({ "kind": "change", "ref": n.to_string(), "version": version, "event": event, "title": title })
    }

    /// Plan v3, 2.2: who said it, by the source `relay` is handed.
    #[test]
    fn a_relay_is_from_ci_when_ci_said_it_and_from_a_reviewer_otherwise() {
        assert_eq!(relay_source("CI"), (NoteFrom::Ci, "ci-said"));
        assert_eq!(relay_source("ci (build, test)"), (NoteFrom::Ci, "ci-said"));
        assert_eq!(relay_source("CI: lint failed"), (NoteFrom::Ci, "ci-said"));
        assert_eq!(relay_source("a reviewer (sam)"), (NoteFrom::Reviewer, "reviewer-said"));
        assert_eq!(relay_source("someone else"), (NoteFrom::Reviewer, "reviewer-said"));
        assert_eq!(relay_source("circleci-bot"), (NoteFrom::Reviewer, "reviewer-said"), "only the word CI, not a prefix of a name");
    }

    fn set_babysitter(id: &str) {
        crate::state::transaction(id, |_p, s| {
            s.role = Some("babysitter".into());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_submit_keeps_the_patch_and_the_same_commit_again_is_nothing_new() {
        let _h = TempHome::new();
        test_init("c-sub", "a goal").unwrap();
        let repo = repo();
        let out = submit("c-sub", &submit_fix(&repo, "Shout the second line")).unwrap();
        assert_eq!((out.n, out.version, out.unchanged, out.files, out.lines), (1, 1, false, 1, 2));
        assert_eq!(out.worktree.as_deref(), Some(repo.wt.to_str().unwrap()), "its worktree is found from its branch");
        let c = change("c-sub", 1);
        assert_eq!((c.state, c.whose_move(), c.base.as_str(), c.key.as_str()), (ChangeState::Review, Move::You, "main", "fix"));
        let patch = std::fs::read_to_string(crate::paths::run_dir("c-sub").unwrap().join(c.latest().patch.as_ref().unwrap())).unwrap();
        assert!(patch.contains("-two\n+TWO"), "{patch}");

        let again = submit("c-sub", &submit_fix(&repo, "Shout the second line")).unwrap();
        assert!(again.unchanged && again.version == 1, "the same commit is not a new version");
        std::fs::write(repo.wt.join("b.txt"), "ALPHA\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "and alpha"]);
        let v2 = submit("c-sub", &submit_fix(&repo, "Shout two lines")).unwrap();
        assert_eq!((v2.n, v2.version, v2.files), (1, 2, 2), "the same branch is the next version of the same change");
        let j = std::fs::read_to_string(crate::paths::run_dir("c-sub").unwrap().join("journal.jsonl")).unwrap();
        assert_eq!(j.matches("\"change-submitted\"").count(), 2, "{j}");
    }

    #[test]
    fn the_same_branch_in_another_repository_is_not_the_next_version() {
        let _h = TempHome::new();
        test_init("c-two", "a goal").unwrap();
        let (one, two) = (repo(), repo());
        submit("c-two", &submit_fix(&one, "Shout in one")).unwrap();

        let e = submit("c-two", &submit_fix(&two, "Shout in two")).unwrap_err();
        assert!(e.to_string().contains("--key"), "{e}");
        let c = change("c-two", 1);
        assert_eq!((c.versions.len(), c.title.as_str(), c.repo.as_str()), (1, "Shout in one", one.main.to_str().unwrap()));

        let out = submit("c-two", &Submit { key: Some("fix-two"), ..submit_fix(&two, "Shout in two") }).unwrap();
        assert_eq!((out.n, out.version), (2, 1));
        assert_eq!(change("c-two", 2).repo, two.main.to_str().unwrap());
    }

    /// A folder of evidence as a builder writes it: a screenshot, a transcript, and noise to skip.
    fn evidence_dir() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("screenshots")).unwrap();
        std::fs::write(tmp.path().join("screenshots/home-after.png"), b"\x89PNG\r\n\x1a\nnot really").unwrap();
        std::fs::write(tmp.path().join("red-green.txt"), "base: 1 failed\nbranch: 1 passed\n").unwrap();
        std::fs::write(tmp.path().join(".DS_Store"), "x").unwrap();
        tmp
    }

    #[test]
    fn a_version_keeps_a_copy_of_its_evidence_and_the_page_can_show_it() {
        let _h = TempHome::new();
        test_init("c-ev", "a goal").unwrap();
        let repo = repo();
        let ev = evidence_dir();
        let found = find_evidence(&[ev.path().to_path_buf()]).unwrap();
        let out = submit("c-ev", &Submit { evidence: found, no_evidence: None, ..submit_fix(&repo, "t") }).unwrap();
        assert_eq!(out.evidence, 2, "dotfiles are skipped");

        let v1 = change("c-ev", 1).latest().evidence.clone();
        let names: Vec<_> = v1.iter().map(|e| (e.name.as_str(), e.kind)).collect();
        assert_eq!(names, [("red-green.txt", EvidenceKind::Text), ("screenshots/home-after.png", EvidenceKind::Image)]);
        assert!(v1.iter().all(|e| e.path.starts_with("changes/1-fix/v1.evidence/")), "{v1:?}");

        // A copy: what the builder writes next doesn't change what the person was shown.
        std::fs::write(ev.path().join("red-green.txt"), "rewritten\n").unwrap();
        let d = read(&r("c-ev", 1), None).unwrap();
        let text = d.evidence.iter().find(|e| e.name == "red-green.txt").unwrap();
        assert_eq!(text.text.as_deref(), Some("base: 1 failed\nbranch: 1 passed\n"));
        assert!(d.evidence.iter().find(|e| e.kind == EvidenceKind::Image).unwrap().text.is_none(), "a picture isn't inlined");

        let (e, bytes) = evidence_file(&r("c-ev", 1), 1, "screenshots/home-after.png").unwrap();
        assert_eq!((e.content_type(), &bytes[..4]), ("image/png", &b"\x89PNG"[..]));
        assert!(evidence_file(&r("c-ev", 1), 1, "../index.json").is_err(), "only names the version lists");
        assert!(evidence_file(&r("c-ev", 1), 2, "red-green.txt").is_err());
    }

    #[test]
    fn a_different_summary_alone_for_the_same_commit_stays_as_it_was_and_says_so() {
        let _h = TempHome::new();
        test_init("c-kept", "a goal").unwrap();
        let repo = repo();
        submit("c-kept", &submit_fix(&repo, "t")).unwrap();

        let same = submit("c-kept", &submit_fix(&repo, "t")).unwrap();
        assert!(same.unchanged && !same.summary_ignored);

        let other = submit("c-kept", &Submit { summary: "Corrected.", ..submit_fix(&repo, "t") }).unwrap();
        assert!(other.unchanged && other.summary_ignored && !other.summary_added);
        assert_eq!(read(&r("c-kept", 1), None).unwrap().summary, "Shouts the second line.\n");
    }

    #[test]
    fn evidence_is_one_versions_and_the_same_commit_may_only_fill_a_gap() {
        let _h = TempHome::new();
        test_init("c-ev2", "a goal").unwrap();
        let repo = repo();
        let ev = evidence_dir();
        submit("c-ev2", &submit_fix(&repo, "t")).unwrap();
        assert!(change("c-ev2", 1).latest().evidence.is_empty());

        // Forgotten, then given with the same commit: it joins v1.
        let found = find_evidence(&[ev.path().join("red-green.txt")]).unwrap();
        let again = submit("c-ev2", &Submit { evidence: found, no_evidence: None, ..submit_fix(&repo, "t") }).unwrap();
        assert!(again.unchanged && !again.evidence_ignored && again.evidence == 1);
        assert_eq!(change("c-ev2", 1).latest().evidence[0].name, "red-green.txt");

        // Once there, the same commit can't swap it for something else.
        let found = find_evidence(&[ev.path().to_path_buf()]).unwrap();
        let swap = submit("c-ev2", &Submit { evidence: found, no_evidence: None, ..submit_fix(&repo, "t") }).unwrap();
        assert!(swap.unchanged && swap.evidence_ignored);
        assert_eq!(change("c-ev2", 1).latest().evidence.len(), 1);

        // A new version brings its own, or none; v1's stays with v1.
        std::fs::write(repo.wt.join("b.txt"), "ALPHA\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "and alpha"]);
        submit("c-ev2", &submit_fix(&repo, "t")).unwrap();
        let c = change("c-ev2", 1);
        assert!(c.latest().evidence.is_empty(), "v2 showed nothing");
        assert_eq!(c.version(1).unwrap().evidence.len(), 1);
    }

    #[test]
    fn a_new_commit_over_a_page_with_no_summary_is_refused_and_leaves_nothing() {
        let _h = TempHome::new();
        test_init("c-long", "a goal").unwrap();
        let repo = repo();
        let a_page = "word ".repeat(crate::apps::outputs::PAGE_WORDS as usize);
        let over = "word ".repeat(crate::apps::outputs::PAGE_WORDS as usize + 1);
        let alone = |summary| Submit { summary, ..submit_fix(&repo, "t") };

        // Over a page and alone: refused, saying the way through, with no version for anyone to approve.
        let e = submit("c-long", &alone(&over)).unwrap_err();
        assert!(e.message.contains("--file") && e.message.contains("--summary-file") && e.message.contains("501 words"), "{}", e.message);
        let dir = crate::paths::run_dir("c-long").unwrap();
        assert!(read_index(&dir).unwrap().changes.is_empty(), "a refusal leaves no change behind");

        // A page exactly fits, and the same words as --file with a summary are the way through.
        assert_eq!(submit("c-long", &alone(&a_page)).unwrap().version, 1);
        std::fs::write(repo.wt.join("b.txt"), "two\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "two"]);

        // The next version is held to it too, and the one before it is left as it was.
        assert!(submit("c-long", &alone(&over)).unwrap_err().message.contains("--file"));
        assert_eq!(change("c-long", 1).latest().k, 1);
        let through = submit("c-long", &Submit { summary: "Shouts it.", file: Some(&over), ..submit_fix(&repo, "t") }).unwrap();
        assert_eq!(through.version, 2);

        // The same commit is no new version, so nothing waits on this: it says it kept what was there.
        let same = submit("c-long", &alone(&over)).unwrap();
        assert!(same.unchanged && same.summary_ignored && same.version == 2);
    }

    #[test]
    fn a_write_up_over_a_page_carries_its_summary() {
        let _h = TempHome::new();
        test_init("c-sum", "a goal").unwrap();
        let repo = repo();
        let long = "word ".repeat(600);
        let with = |summary| Submit { summary, file: Some(&long), ..submit_fix(&repo, "t") };

        // Submitted with only what it says, then the same commit with the whole: not a new version.
        submit("c-sum", &submit_fix(&repo, "t")).unwrap();
        let added = submit("c-sum", &with("Shouts it, and why.")).unwrap();
        assert!(added.unchanged && added.summary_added && added.version == 1);
        assert!(added.file_added && added.summary_replaced, "the reply says which it was");
        let d = read(&r("c-sum", 1), None).unwrap();
        assert_eq!(d.summary, "Shouts it, and why.\n");
        assert_eq!(d.text.as_deref().map(|t| t.split_whitespace().count()), Some(600));
        assert_eq!(d.version.words, Some(600));

        // A better summary of the same text replaces it; the same one again is nothing new.
        let better = submit("c-sum", &with("Shouts it, and why not.")).unwrap();
        assert!(better.summary_added && better.summary_replaced && !better.file_added);
        assert_eq!(read(&r("c-sum", 1), None).unwrap().summary, "Shouts it, and why not.\n");
        assert!(!submit("c-sum", &with("Shouts it, and why not.")).unwrap().summary_added);

        // The write-up the person may have read stays; so does everything, when none is given.
        let other = "other ".repeat(600);
        let swap = submit("c-sum", &Submit { summary: "Something else.", file: Some(&other), ..submit_fix(&repo, "t") }).unwrap();
        assert!(swap.unchanged && swap.file_ignored && !swap.summary_added);
        let d = read(&r("c-sum", 1), None).unwrap();
        assert!(d.text.unwrap().starts_with("word") && d.summary.starts_with("Shouts it, and why not"));
        submit("c-sum", &submit_fix(&repo, "t")).unwrap();
        assert_eq!(read(&r("c-sum", 1), None).unwrap().summary, "Shouts it, and why not.\n");

        // A new version says its own: v1's would be stale, and v1 keeps what it had.
        std::fs::write(repo.wt.join("b.txt"), "ALPHA\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "and alpha"]);
        let v2 = submit("c-sum", &submit_fix(&repo, "t")).unwrap();
        assert_eq!(v2.version, 2);
        assert!(read(&r("c-sum", 1), None).unwrap().text.is_none());
        assert!(read(&r("c-sum", 1), Some(1)).unwrap().text.is_some());

        // The same rules as an output's.
        let short = Submit { summary: "Longer than what it is a summary of.", file: Some("Short."), ..submit_fix(&repo, "t") };
        assert!(submit("c-sum", &short).unwrap_err().message.contains("shorter"));
        let a_page = "word ".repeat(crate::apps::outputs::PAGE_WORDS as usize + 1);
        let longer = "word ".repeat(2000);
        let over = Submit { summary: &a_page, file: Some(&longer), ..submit_fix(&repo, "t") };
        assert!(submit("c-sum", &over).unwrap_err().message.contains("at most a page"));
        let huge = "word ".repeat(crate::apps::outputs::FILE_MAX_BYTES / 5 + 1);
        assert!(submit("c-sum", &Submit { summary: "s", file: Some(&huge), ..submit_fix(&repo, "t") }).unwrap_err().message.contains("--file"));
    }

    #[test]
    fn a_pull_request_says_the_whole_of_it_when_that_fits() {
        let _h = TempHome::new();
        test_init("c-body", "a goal").unwrap();
        test_init("c-bodyl", "land changes").unwrap();
        set_lander("c-bodyl");
        let repo = repo();
        let body = || due().unwrap()[0].pr_body.clone();
        let approve_it = || approve(&[seen(r("c-body", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let next = |line: &str| {
            std::fs::write(repo.wt.join("b.txt"), format!("{line}\n")).unwrap();
            sh(&repo.wt, &["commit", "--quiet", "-am", line]);
        };

        // Only a summary: that is what it says.
        submit("c-body", &submit_fix(&repo, "t")).unwrap();
        approve_it();
        assert!(body().ends_with("v1.summary.md"), "{}", body());

        // The whole of it, right up to what GitHub takes, as it is sent: its last newline too, and
        // counted in characters, not bytes.
        next("two");
        let fits = format!("a {}", "é".repeat(PR_BODY_MAX_CHARS - 3));
        submit("c-body", &Submit { summary: "s", file: Some(&fits), ..submit_fix(&repo, "t") }).unwrap();
        approve_it();
        assert!(body().ends_with("v2.md"), "{}", body());

        // One past it: back to the summary.
        next("three");
        let over = format!("a {}", "b".repeat(PR_BODY_MAX_CHARS - 2));
        submit("c-body", &Submit { summary: "s", file: Some(&over), ..submit_fix(&repo, "t") }).unwrap();
        approve_it();
        assert!(body().ends_with("v3.summary.md"), "{}", body());
    }

    #[test]
    fn a_pull_request_says_what_its_author_wrote_for_it() {
        let _h = TempHome::new();
        test_init("c-prf", "a goal").unwrap();
        test_init("c-prfl", "land changes").unwrap();
        set_lander("c-prfl");
        let repo = repo();
        let body = || due().unwrap()[0].pr_body.clone();
        let long = "word ".repeat(600);
        let with = |pr| Submit { summary: "s", file: Some(&long), pr, ..submit_fix(&repo, "t") };

        // Over GitHub's limit, or empty, it is refused before there is a version to approve.
        let huge = "a".repeat(PR_BODY_MAX_CHARS + 1);
        assert!(submit("c-prf", &with(Some(&huge))).unwrap_err().message.contains("--pr-file"));
        assert!(submit("c-prf", &with(Some("  \n"))).unwrap_err().message.contains("--pr-file"));

        // Forgotten, it joins the same commit; once there, a different one is kept out.
        assert!(!submit("c-prf", &with(None)).unwrap().pr_added);
        let added = submit("c-prf", &with(Some("What it is now."))).unwrap();
        assert!(added.unchanged && added.pr_added && added.version == 1);
        let other = submit("c-prf", &with(Some("Something else."))).unwrap();
        assert!(other.pr_ignored && !other.pr_added);

        // It wins over the write-up the person read, which would fit too.
        approve(&[seen(r("c-prf", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        assert!(body().ends_with("v1.pr.md"), "{}", body());
        assert_eq!(std::fs::read_to_string(body()).unwrap(), "What it is now.\n");
    }

    /// A model writes it, so this pins what it is told: the pull request is read by someone who never
    /// saw the run.
    #[test]
    fn an_author_writes_its_pull_request_for_a_reviewer_who_sees_only_the_repository() {
        let flow = include_str!("../../../workflows/dev-flow.md");
        assert!(flow.contains("--pr-file artifacts/pr.md"), "it submits one");
        assert!(flow.contains("no version numbers"), "with none of how otto got there");
        assert!(flow.contains("written\nwhole"), "rewritten for each version, not added to");
    }

    #[test]
    fn a_rebase_by_the_lander_keeps_the_write_up_and_a_later_summary_is_its_own() {
        let _h = TempHome::new();
        test_init("c-sumr", "a goal").unwrap();
        test_init("c-sumrl", "land changes").unwrap();
        set_lander("c-sumrl");
        let repo = repo();
        let long = "word ".repeat(600);
        submit("c-sumr", &Submit { summary: "First.", file: Some(&long), pr: Some("For its reviewers."), ..submit_fix(&repo, "t") }).unwrap();
        approve(&[seen(r("c-sumr", 1))], None, None).unwrap();
        claim("c-sumrl", &r("c-sumr", 1)).unwrap();
        let head = sh(&repo.wt, &["rev-parse", "HEAD"]);
        let c = rebased("c-sumrl", &r("c-sumr", 1), &head).unwrap();
        assert_eq!(c.latest().k, 2);
        assert_eq!((&c.latest().file, c.latest().words), (&c.version(1).unwrap().file, Some(600)));
        assert_eq!(c.latest().pr_file, c.version(1).unwrap().pr_file);

        // The rebase shares v1's files; a better summary of v2 goes in a file of its own.
        submit("c-sumr", &Submit { summary: "Second.", file: Some(&long), ..submit_fix(&repo, "t") }).unwrap();
        assert_eq!(read(&r("c-sumr", 1), Some(2)).unwrap().summary, "Second.\n");
        assert_eq!(read(&r("c-sumr", 1), Some(1)).unwrap().summary, "First.\n");
    }

    #[test]
    fn a_version_from_before_the_reason_still_reads_and_writes_as_it_was() {
        let old = serde_json::json!({
            "k": 1, "sha": "abc", "baseSha": "def", "patchId": "p", "at": Timestamp::now(), "by": "author",
            "patchBytes": 0, "commits": 1, "stat": {"add": 1, "del": 0, "files": []}, "summary": "changes/1-fix/v1.summary.md",
        });
        let v: ChangeVersion = serde_json::from_value(old).unwrap();
        assert_eq!(v.no_evidence, None);
        assert!(v.evidence.is_empty());
        assert!(serde_json::to_value(&v).unwrap().get("noEvidence").is_none(), "the page goes by its absence: the old sentence stays");
    }

    #[test]
    fn evidence_joining_the_same_commit_replaces_its_reason() {
        let _h = TempHome::new();
        test_init("c-evw", "a goal").unwrap();
        let repo = repo();
        let ev = evidence_dir();
        submit("c-evw", &Submit { no_evidence: Some("the screenshot isn't taken yet"), ..submit_fix(&repo, "t") }).unwrap();
        assert_eq!(change("c-evw", 1).latest().no_evidence.as_deref(), Some("the screenshot isn't taken yet"));
        submit("c-evw", &Submit { evidence: find_evidence(&[ev.path().to_path_buf()]).unwrap(), no_evidence: None, ..submit_fix(&repo, "t") }).unwrap();
        let c = change("c-evw", 1);
        assert_eq!((c.latest().k, c.latest().evidence.len(), c.latest().no_evidence.as_deref()), (1, 2, None));
    }

    #[test]
    fn a_rebase_by_the_lander_needs_no_flag_and_keeps_the_reason() {
        let _h = TempHome::new();
        test_init("c-rw", "a goal").unwrap();
        test_init("c-rwl", "land changes").unwrap();
        set_lander("c-rwl");
        let repo = repo();
        submit("c-rw", &Submit { no_evidence: Some("plan only, no code"), ..submit_fix(&repo, "t") }).unwrap();
        approve(&[seen(r("c-rw", 1))], None, None).unwrap();
        claim("c-rwl", &r("c-rw", 1)).unwrap();
        let head = sh(&repo.wt, &["rev-parse", "HEAD"]);
        let c = rebased("c-rwl", &r("c-rw", 1), &head).unwrap();
        assert_eq!((c.latest().k, c.latest().by.as_str(), c.latest().no_evidence.as_deref()), (2, "lander", Some("plan only, no code")));
    }

    #[test]
    fn a_fix_by_the_babysitter_needs_no_flag_and_has_no_reason_of_its_own() {
        let _h = TempHome::new();
        test_init("c-bw", "a goal").unwrap();
        test_init("c-bwl", "land changes").unwrap();
        test_init("c-bwb", "look after pull requests").unwrap();
        set_lander("c-bwl");
        set_babysitter("c-bwb");
        let repo = repo();
        submit("c-bw", &Submit { no_evidence: Some("plan only, no code"), ..submit_fix(&repo, "t") }).unwrap();
        approve(&[seen(r("c-bw", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let v1 = claim("c-bwl", &r("c-bw", 1)).unwrap().sha.unwrap();
        push_to_pr(&repo, &v1);
        pr_pushed("c-bwl", &r("c-bw", 1), &v1, Some("https://github.com/o/app/pull/7"), false).unwrap();
        let own = repo.main.parent().unwrap().join("babysitter");
        sh(&repo.main, &["worktree", "add", "--quiet", "--detach", own.to_str().unwrap(), &v1]);
        std::fs::write(own.join("b.txt"), "alpha!\n").unwrap();
        sh(&own, &["commit", "--quiet", "-am", "bang"]);
        let fixed = sh(&own, &["rev-parse", "HEAD"]);
        allow(&r("c-bw", 1), Some("typos")).unwrap();
        let f = Fix { head: &fixed, summary: "Adds the bang.", tests: None, why: "a typo" };
        let c = fix("c-bwb", &r("c-bw", 1), &f).unwrap();
        assert_eq!((c.latest().k, c.latest().by.as_str(), c.latest().no_evidence.as_deref()), (2, "babysitter", None));
    }

    #[test]
    fn a_rebase_by_the_lander_carries_the_evidence_forward() {
        let _h = TempHome::new();
        test_init("c-evr", "a goal").unwrap();
        test_init("c-evrl", "land changes").unwrap();
        set_lander("c-evrl");
        let repo = repo();
        let ev = evidence_dir();
        submit("c-evr", &Submit { evidence: find_evidence(&[ev.path().to_path_buf()]).unwrap(), no_evidence: None, ..submit_fix(&repo, "t") }).unwrap();
        approve(&[seen(r("c-evr", 1))], None, None).unwrap();
        claim("c-evrl", &r("c-evr", 1)).unwrap();
        let head = sh(&repo.wt, &["rev-parse", "HEAD"]);
        let c = rebased("c-evrl", &r("c-evr", 1), &head).unwrap();
        assert_eq!((c.latest().k, c.latest().evidence.len()), (2, 2));
        assert_eq!(c.latest().evidence, c.version(1).unwrap().evidence, "the same files, not copies of copies");
    }

    #[test]
    fn evidence_a_person_should_not_be_handed_is_refused() {
        let ev = evidence_dir();
        let p = ev.path();
        std::fs::write(p.join("page.html"), "<script>1</script>").unwrap();
        assert!(find_evidence(&[p.join("page.html")]).unwrap_err().message.contains("pictures"));
        std::fs::write(p.join("x.svg"), "<svg/>").unwrap();
        assert!(find_evidence(&[p.join("x.svg")]).is_err(), "an svg can carry script");
        std::os::unix::fs::symlink("/etc/hosts", p.join("hosts.txt")).unwrap();
        assert!(find_evidence(&[p.join("hosts.txt")]).unwrap_err().message.contains("link"));
        std::fs::remove_file(p.join("hosts.txt")).unwrap();
        std::fs::remove_file(p.join("page.html")).unwrap();
        std::fs::remove_file(p.join("x.svg")).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", p.join("screenshots/inside.txt")).unwrap();
        assert!(find_evidence(&[p.to_path_buf()]).unwrap_err().message.contains("link"), "a link inside a folder too");
        std::fs::remove_file(p.join("screenshots/inside.txt")).unwrap();

        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("red-green.txt"), "x").unwrap();
        assert!(find_evidence(&[p.to_path_buf(), other.path().to_path_buf()]).unwrap_err().message.contains("two files"));
        let empty = tempfile::tempdir().unwrap();
        assert!(find_evidence(&[empty.path().to_path_buf()]).unwrap_err().message.contains("nothing in it"));
        assert!(find_evidence(&[p.join("missing.png")]).unwrap_err().message.contains("no such"));
        let big = tempfile::tempdir().unwrap();
        std::fs::File::create(big.path().join("huge.log")).unwrap().set_len(EVIDENCE_MAX_FILE_BYTES + 1).unwrap();
        assert!(find_evidence(&[big.path().to_path_buf()]).unwrap_err().message.contains("MB"));
        assert!(find_evidence(&[]).unwrap().is_empty(), "none is fine");
    }

    #[test]
    fn a_change_from_before_evidence_still_reads() {
        let v: ChangeVersion = serde_json::from_value(serde_json::json!({
            "k": 1, "sha": "a", "baseSha": "b", "patchId": "c", "at": "2026-10-01T00:00:00Z", "by": "author",
            "patchBytes": 0, "commits": 1, "stat": {"files": [], "add": 0, "del": 0}, "summary": "s.md"
        }))
        .unwrap();
        assert!(v.evidence.is_empty());
        assert!(!serde_json::to_string(&v).unwrap().contains("evidence"), "and writes the same as before");
    }

    /// Report 16: a wake whose permission check refused its own `git commit` had no way to hand the work back.
    #[test]
    fn submit_commits_the_worktree_when_asked() {
        let _h = TempHome::new();
        test_init("c-commit", "a goal").unwrap();
        let repo = repo();
        sh(&repo.wt, &["config", "user.name", "t"]);
        sh(&repo.wt, &["config", "user.email", "t@t"]);
        std::fs::write(repo.wt.join("a.txt"), "ONE\nTWO\nthree\n").unwrap();
        std::fs::write(repo.wt.join("c.txt"), "new\n").unwrap();
        let before = sh(&repo.wt, &["rev-parse", "HEAD"]);

        let blank = Submit { commit: Some("  "), ..submit_fix(&repo, "t") };
        assert!(submit("c-commit", &blank).unwrap_err().message.contains("--commit needs its message"));
        assert_eq!(sh(&repo.wt, &["rev-parse", "HEAD"]), before);

        let out = submit("c-commit", &Submit { commit: Some("shout one too"), ..submit_fix(&repo, "t") }).unwrap();
        assert_eq!(out.version, 1);
        assert_eq!(sh(&repo.wt, &["status", "--porcelain"]), "");
        assert_eq!(sh(&repo.wt, &["log", "-1", "--format=%s"]), "shout one too");
        assert_eq!(sh(&repo.wt, &["rev-parse", "HEAD~1"]), before);
        assert_eq!(sh(&repo.wt, &["show", "--name-only", "--format=", "HEAD"]), "a.txt\nc.txt");
        assert_eq!(change("c-commit", out.n).latest().sha, sh(&repo.wt, &["rev-parse", "HEAD"]));

        let again = submit("c-commit", &Submit { commit: Some("nothing"), ..submit_fix(&repo, "t") }).unwrap();
        assert!(again.unchanged, "nothing left to commit submits the branch as it is");
        assert_eq!(sh(&repo.wt, &["log", "-1", "--format=%s"]), "shout one too");

        sh(&repo.main, &["branch", "--quiet", "loose"]);
        let loose = Submit { branch: "loose", commit: Some("m"), ..submit_fix(&repo, "t") };
        assert!(submit("c-commit", &loose).unwrap_err().message.contains("isn't checked out in a worktree"));
    }

    #[test]
    fn what_a_person_could_not_review_is_refused() {
        let _h = TempHome::new();
        test_init("c-bad", "a goal").unwrap();
        let repo = repo();
        std::fs::write(repo.wt.join("a.txt"), "uncommitted\n").unwrap();
        let err = submit("c-bad", &submit_fix(&repo, "t")).unwrap_err();
        assert!(err.message.contains("nobody committed") && err.message.contains("a.txt"), "{}", err.message);
        sh(&repo.wt, &["checkout", "--quiet", "--", "a.txt"]);

        let none = Submit { branch: "main", ..submit_fix(&repo, "t") };
        assert!(submit("c-bad", &none).unwrap_err().message.contains("base branch itself"));
        sh(&repo.main, &["branch", "--quiet", "empty"]);
        let empty = Submit { branch: "empty", ..submit_fix(&repo, "t") };
        assert!(submit("c-bad", &empty).unwrap_err().message.contains("no commits"), "a branch with nothing on it");
        let missing = Submit { branch: "nope", ..submit_fix(&repo, "t") };
        assert!(submit("c-bad", &missing).unwrap_err().message.contains("no such branch"));
        assert!(submit("c-bad", &Submit { summary: "  ", ..submit_fix(&repo, "t") }).is_err(), "a summary is required");
        assert!(submit("c-bad", &Submit { title: "", ..submit_fix(&repo, "t") }).is_err());
        assert!(read_index(&crate::paths::run_dir("c-bad").unwrap()).unwrap().changes.is_empty());
    }

    #[test]
    fn a_change_to_approve_names_the_version_looked_at() {
        let _h = TempHome::new();
        test_init("c-lk", "a goal").unwrap();
        assert_eq!(Looked::parse("c-lk/2@v3").unwrap(), Looked { r: r("c-lk", 2), version: Some(3) });
        assert_eq!(Looked::parse(" c-lk/2@3 ").unwrap().version, Some(3));
        assert_eq!(Looked::parse("c-lk/2").unwrap().version, None);
        assert!(Looked::parse("c-lk/2@latest").unwrap_err().message.contains("@v2"));
    }

    /// Approve is a compare-and-swap on the version the person saw: one that arrived since is refused
    /// (exit 2), not approved unseen, and nothing is decided.
    #[test]
    fn approving_a_version_that_is_no_longer_the_latest_is_refused() {
        let _h = TempHome::new();
        test_init("c-cas", "a goal").unwrap();
        test_init("c-casl", "land changes").unwrap();
        set_lander("c-casl");
        let repo = repo();
        submit("c-cas", &submit_fix(&repo, "t")).unwrap();
        let looked_at_v1 = Looked { r: r("c-cas", 1), version: Some(1) };
        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
        assert_eq!(submit("c-cas", &submit_fix(&repo, "t")).unwrap().version, 2);

        let err = approve(&[looked_at_v1], None, None).unwrap_err();
        assert_eq!(err.code, 2, "stale is a conflict, exit 2: {}", err.message);
        assert!(err.message.contains("v2") && err.message.contains("since you looked at v1"), "{}", err.message);
        let c = change("c-cas", 1);
        assert_eq!((c.state, c.decision.is_none()), (ChangeState::Review, true), "the decision stays unset");

        let err = approve(&[Looked { r: r("c-cas", 1), version: None }], None, None).unwrap_err();
        assert_eq!(err.code, 1);
        assert!(err.message.contains("its latest is v2") && err.message.contains("c-cas/1@v2"), "{}", err.message);
        assert!(approve(&[Looked { r: r("c-cas", 1), version: Some(5) }], None, None).unwrap_err().message.contains("no v5"));
        assert!(change("c-cas", 1).decision.is_none());

        approve(&[Looked { r: r("c-cas", 1), version: Some(2) }], None, None).unwrap();
        let c = change("c-cas", 1);
        let d = c.decision.as_ref().unwrap();
        assert_eq!((c.state, d.version, d.sha.as_str()), (ChangeState::Approved, 2, c.latest().sha.as_str()));
    }

    #[test]
    fn approving_needs_a_lander_and_binds_to_the_version() {
        let _h = TempHome::new();
        test_init("c-app", "a goal").unwrap();
        test_init("c-lander", "land changes").unwrap();
        let repo = repo();
        submit("c-app", &submit_fix(&repo, "t")).unwrap();
        let err = approve(&[seen(r("c-app", 1))], None, None).unwrap_err();
        assert!(err.message.contains("no lander"), "{}", err.message);
        set_lander("c-lander");
        let out = approve(&[seen(r("c-app", 1))], None, Some("ship it")).unwrap();
        assert_eq!(out[0].state, ChangeState::Approved);
        let c = change("c-app", 1);
        let d = c.decision.as_ref().unwrap();
        assert_eq!((d.version, d.sha.as_str()), (1, c.latest().sha.as_str()));
        assert_eq!(c.whose_move(), Move::Lander);
        assert!(approve(&[seen(r("c-app", 1))], None, None).is_err(), "only a change waiting for review is approved");
        assert_eq!(due().unwrap().len(), 1);
    }

    /// The approval is kept outside the run too (`crate::apps::changes::approvals`), holding what was approved.
    #[test]
    fn approving_writes_a_record_outside_the_run_and_taking_it_back_removes_it() {
        let _h = TempHome::new();
        test_init("c-rec", "a goal").unwrap();
        test_init("c-recl", "land changes").unwrap();
        set_lander("c-recl");
        let repo = repo();
        submit("c-rec", &submit_fix(&repo, "t")).unwrap();
        assert!(crate::apps::changes::approvals::read("c-rec", 1).is_none(), "nothing on record before the person approves");

        approve(&[seen(r("c-rec", 1))], None, Some("ship it")).unwrap();
        let c = change("c-rec", 1);
        let v = c.latest();
        let record = crate::apps::changes::approvals::read("c-rec", 1).expect("approving leaves a record");
        assert_eq!((record.run.as_str(), record.n, record.version), ("c-rec", 1, 1));
        assert_eq!((record.sha.as_str(), record.patch_id.as_str()), (v.sha.as_str(), v.patch_id.as_str()));
        assert_eq!((record.repo.as_str(), record.base.as_str(), record.branch.as_str()), (c.repo.as_str(), c.base.as_str(), c.branch.as_str()));
        let d = c.decision.as_ref().unwrap();
        assert_eq!((record.mode, record.note.as_deref(), record.overridden, record.process.as_ref()), (d.mode, Some("ship it"), false, d.process.as_ref()));
        assert!(crate::paths::otto_home().join("approvals/c-rec/1.json").is_file(), "under approvals/, not in the run");

        // Asking for changes takes the approval back, and the record with it.
        revise(&r("c-rec", 1), "louder").unwrap();
        assert!(crate::apps::changes::approvals::read("c-rec", 1).is_none(), "revise removes the record");
        // Plan v3, 2.2: the person's words, about version 1, asking for changes. Since 2.6 the text no
        // longer opens with which change: the note's `about` says it, title and all.
        let (text, json) = last_note("c-rec");
        assert!(text.starts_with("The person asked for changes") && text.contains("louder"), "{text}");
        assert_eq!((&json["from"], &json["about"]), (&serde_json::json!("person"), &about_change(1, 1, "asked-changes", "t")));

        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
        assert_eq!(submit("c-rec", &submit_fix(&repo, "t")).unwrap().version, 2);
        approve(&[Looked { r: r("c-rec", 1), version: Some(2) }], None, None).unwrap();
        let record = crate::apps::changes::approvals::read("c-rec", 1).unwrap();
        assert_eq!((record.version, record.sha.as_str()), (2, change("c-rec", 1).latest().sha.as_str()), "a later approval replaces it");

        drop_change(&r("c-rec", 1), None).unwrap();
        assert!(crate::apps::changes::approvals::read("c-rec", 1).is_none(), "drop removes the record");
    }

    /// Several at once: a refusal leaves no record for any of them, as it leaves none approved.
    #[test]
    fn a_refused_batch_leaves_no_record() {
        let _h = TempHome::new();
        test_init("c-bat", "a goal").unwrap();
        test_init("c-batl", "land changes").unwrap();
        set_lander("c-batl");
        let repo = repo();
        submit("c-bat", &submit_fix(&repo, "t")).unwrap();

        // The second names a version the change doesn't have: the first, which is fine, isn't approved either.
        let err = approve(&[seen(r("c-bat", 1)), Looked { r: r("c-bat", 1), version: Some(1) }], None, None).unwrap_err();
        assert!(err.message.contains("named twice") && err.message.contains("Nothing new is approved"), "{}", err.message);
        let err = approve(&[seen(r("c-bat", 1)), Looked { r: r("c-bat", 9), version: Some(1) }], None, None).unwrap_err();
        assert!(err.message.contains("Nothing new is approved"), "{}", err.message);
        assert_eq!(change("c-bat", 1).state, ChangeState::Review);
        assert!(crate::apps::changes::approvals::read("c-bat", 1).is_none(), "no record for a refused batch");
        assert!(!crate::paths::otto_home().join("approvals/c-bat").exists());

        approve(&[seen(r("c-bat", 1))], None, None).unwrap();
        assert!(crate::apps::changes::approvals::read("c-bat", 1).is_some());
    }

    /// The record comes first: when it can't be written the change isn't approved, and the error says why.
    #[test]
    fn approving_fails_when_the_record_cannot_be_written() {
        use std::os::unix::fs::PermissionsExt;
        let _h = TempHome::new();
        test_init("c-ro", "a goal").unwrap();
        test_init("c-rol", "land changes").unwrap();
        set_lander("c-rol");
        let repo = repo();
        submit("c-ro", &submit_fix(&repo, "t")).unwrap();
        let approvals = crate::paths::otto_home().join("approvals");

        // A plain file where the directory goes.
        std::fs::write(&approvals, "in the way").unwrap();
        let err = approve(&[seen(r("c-ro", 1))], None, None).unwrap_err();
        assert!(err.message.contains("c-ro/1 is not approved") && err.message.contains("couldn't be written"), "{}", err.message);
        assert!(!err.message.contains("Stopped partway"), "{}", err.message);
        let c = change("c-ro", 1);
        assert_eq!((c.state, c.decision.is_none()), (ChangeState::Review, true), "still in review, nothing decided");
        std::fs::remove_file(&approvals).unwrap();

        // A directory that can't be written, which is what a sandbox makes of it.
        std::fs::create_dir(&approvals).unwrap();
        std::fs::set_permissions(&approvals, std::fs::Permissions::from_mode(0o555)).unwrap();
        let err = approve(&[seen(r("c-ro", 1))], None, None).unwrap_err();
        std::fs::set_permissions(&approvals, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.message.contains("approving is the person's") && err.message.contains("sandbox"), "{}", err.message);
        let c = change("c-ro", 1);
        assert_eq!((c.state, c.decision.is_none()), (ChangeState::Review, true), "still in review, nothing decided");
        assert!(crate::apps::changes::approvals::read("c-ro", 1).is_none());

        approve(&[seen(r("c-ro", 1))], None, None).unwrap();
        assert_eq!(change("c-ro", 1).state, ChangeState::Approved);
    }

    #[test]
    fn approving_follows_the_repositorys_process_and_keeps_it() {
        let _h = TempHome::new();
        test_init("c-proc", "a goal").unwrap();
        test_init("c-procl", "land changes").unwrap();
        set_lander("c-procl");
        let repo = repo();
        submit("c-proc", &submit_fix(&repo, "one")).unwrap();
        assert_eq!(read(&r("c-proc", 1), None).unwrap().process.name, "standard", "a repository not given one follows standard");

        crate::config::save_process(crate::config::Process {
            name: "reviewed".into(),
            mode: LandMode::Pr,
            merge_when_ready: true,
            start: None,
            land: Some("squash-merge it".into()),
            allow_changes: Some("typos and test fixes".into()),
        })
        .unwrap();
        // Any checkout of it names the repository: here, its worktree.
        crate::apps::changes::save_project(repo.wt.to_str().unwrap(), Some("reviewed")).unwrap();
        let l = &list(false).unwrap().changes[0];
        assert_eq!((l.process.as_str(), l.mode), ("reviewed", LandMode::Pr));

        let out = approve(&[seen(r("c-proc", 1))], None, None).unwrap();
        assert!(out[0].how.as_deref().unwrap().contains("pull request"));
        let d = change("c-proc", 1).decision.unwrap();
        assert_eq!((d.mode, d.merge_when_ready, d.process.as_deref(), d.land.as_deref(), d.overridden), (LandMode::Pr, true, Some("reviewed"), Some("squash-merge it"), false));
        let due = &due().unwrap()[0];
        assert_eq!((due.todo.as_str(), due.merge_when_ready, due.land.as_deref()), ("open its pull request", true, Some("squash-merge it")));

        // Changing the process later doesn't change what was approved under it.
        crate::apps::changes::save_project(repo.main.to_str().unwrap(), Some("standard")).unwrap();
        assert!(crate::config::load().unwrap().projects.is_empty(), "standard is no assignment at all");
        assert_eq!(change("c-proc", 1).decision.unwrap().mode, LandMode::Pr);
        assert_eq!(list(false).unwrap().changes[0].process, "reviewed");
    }

    #[test]
    fn the_person_can_land_one_change_another_way_than_its_process() {
        let _h = TempHome::new();
        test_init("c-ovr", "a goal").unwrap();
        test_init("c-ovrl", "land changes").unwrap();
        set_lander("c-ovrl");
        let repo = repo();
        submit("c-ovr", &submit_fix(&repo, "one")).unwrap();
        approve(&[seen(r("c-ovr", 1))], Some(How { mode: LandMode::Push, merge_when_ready: false }), None).unwrap();
        let c = change("c-ovr", 1);
        let d = c.decision.as_ref().unwrap();
        assert_eq!((d.mode, d.process.as_deref(), d.overridden), (LandMode::Push, Some("standard"), true));
        assert!(c.timeline.last().unwrap().what.contains("rather than as standard says"), "{}", c.timeline.last().unwrap().what);
    }

    #[test]
    fn a_process_s_words_on_landing_go_when_the_person_chooses_the_other_way() {
        let _h = TempHome::new();
        test_init("c-wds", "a goal").unwrap();
        test_init("c-wdsl", "land changes").unwrap();
        set_lander("c-wdsl");
        let repo = repo();
        submit("c-wds", &submit_fix(&repo, "one")).unwrap();
        approve(&[seen(r("c-wds", 1))], Some(How { mode: LandMode::Push, merge_when_ready: false }), None).unwrap();

        // What the lander reads: pushed, by the person's choice, with nothing about a pull request.
        let all = due().unwrap();
        let d = all.iter().find(|d| d.run == "c-wds").unwrap();
        assert_eq!((d.mode, d.land.as_deref(), d.overridden, d.process.as_deref()), (Some(LandMode::Push), None, true, Some("standard")));
    }

    #[test]
    fn a_process_s_words_on_landing_stay_when_it_lands_that_way() {
        let _h = TempHome::new();
        test_init("c-kp", "a goal").unwrap();
        test_init("c-kq", "a goal").unwrap();
        test_init("c-kpl", "land changes").unwrap();
        set_lander("c-kpl");
        let (one, two) = (repo(), repo());
        submit("c-kp", &submit_fix(&one, "one")).unwrap();
        submit("c-kq", &submit_fix(&two, "two")).unwrap();
        // As its process says.
        approve(&[seen(r("c-kp", 1))], None, None).unwrap();
        // Still a pull request, just merged when ready: how it is merged is still the process's to say.
        approve(&[seen(r("c-kq", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: true }), None).unwrap();

        let all = due().unwrap();
        let of = |run| all.iter().find(|d| d.run == run).unwrap();
        assert!(of("c-kp").land.as_deref().is_some_and(|l| l.starts_with("A pull request")) && !of("c-kp").overridden);
        assert!(of("c-kq").land.as_deref().is_some_and(|l| l.starts_with("A pull request")) && of("c-kq").overridden);
    }

    #[test]
    fn a_push_that_never_reached_the_remote_is_not_recorded_as_pushed() {
        let _h = TempHome::new();
        test_init("c-rh", "a goal").unwrap();
        test_init("c-rhl", "land changes").unwrap();
        set_lander("c-rhl");
        let repo = repo();
        submit("c-rh", &submit_fix(&repo, "Shout")).unwrap();
        approve(&[seen(r("c-rh", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let v1 = claim("c-rhl", &r("c-rh", 1)).unwrap().sha.unwrap();
        let url = Some("https://github.com/o/app/pull/7");
        let err = pr_pushed("c-rhl", &r("c-rh", 1), &v1, url, false).unwrap_err();
        assert!(err.message.contains("origin has no branch fix"), "{}", err.message);
        let start = sh(&repo.main, &["rev-parse", "main"]);
        push_to_pr(&repo, &start);
        let err = pr_pushed("c-rhl", &r("c-rh", 1), &v1, url, false).unwrap_err();
        assert!(err.message.contains(&format!("origin's fix is at {}", short_sha(&start))), "{}", err.message);
        assert_eq!(change("c-rh", 1).state, ChangeState::Landing, "nothing recorded");
        push_to_pr(&repo, &v1);
        assert_eq!(pr_pushed("c-rhl", &r("c-rh", 1), &v1, url, false).unwrap().state, ChangeState::PrOpen);
    }

    #[test]
    fn a_pull_request_needs_a_remote_to_open_it_on() {
        let _h = TempHome::new();
        test_init("c-nor", "a goal").unwrap();
        test_init("c-norl", "land changes").unwrap();
        set_lander("c-norl");
        let repo = repo();
        submit("c-nor", &submit_fix(&repo, "one")).unwrap();
        sh(&repo.main, &["remote", "remove", "origin"]);
        let err = approve(&[seen(r("c-nor", 1))], None, None).unwrap_err();
        assert!(err.message.contains("no remote") && err.message.contains("--process direct"), "{}", err.message);
        crate::apps::changes::save_project(repo.main.to_str().unwrap(), Some("direct")).unwrap();
        approve(&[seen(r("c-nor", 1))], None, None).unwrap();
        assert_eq!(change("c-nor", 1).decision.unwrap().mode, LandMode::Push);
    }

    #[test]
    fn only_the_lander_lands_and_it_lands_what_was_approved() {
        let _h = TempHome::new();
        test_init("c-land", "a goal").unwrap();
        test_init("c-l", "land changes").unwrap();
        test_init("c-other", "not the lander").unwrap();
        let repo = repo();
        submit("c-land", &submit_fix(&repo, "t")).unwrap();
        set_lander("c-l");
        approve(&[seen(r("c-land", 1))], Some(How { mode: LandMode::Push, merge_when_ready: false }), None).unwrap();
        assert!(claim("c-other", &r("c-land", 1)).unwrap_err().message.contains("isn't the lander"));
        let d = claim("c-l", &r("c-land", 1)).unwrap();
        assert_eq!(d.todo, "land");
        let sha = d.sha.unwrap();
        assert!(check("c-l", &r("c-land", 1), &sha).unwrap().contains("as approved"));

        // main moves on elsewhere; a clean rebase keeps the patch, and passes.
        std::fs::write(repo.main.join("b.txt"), "alpha\nbeta\n").unwrap();
        sh(&repo.main, &["commit", "--quiet", "-am", "elsewhere"]);
        sh(&repo.main, &["push", "--quiet", "origin", "main"]);
        sh(&repo.wt, &["fetch", "--quiet", "origin"]);
        sh(&repo.wt, &["rebase", "--quiet", "origin/main"]);
        let rebased_sha = sh(&repo.wt, &["rev-parse", "HEAD"]);
        assert_ne!(rebased_sha, sha);
        assert!(check("c-l", &r("c-land", 1), &rebased_sha).unwrap().contains("clean rebase"));

        // A commit that changes the patch is not what was approved.
        std::fs::write(repo.wt.join("a.txt"), "one\nTWO\nTHREE\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "more"]);
        let other = sh(&repo.wt, &["rev-parse", "HEAD"]);
        let err = check("c-l", &r("c-land", 1), &other).unwrap_err();
        assert_eq!(err.code, 2, "a conflict: exit 2");
        assert!(err.message.starts_with("DO NOT ACT"), "{}", err.message);

        // Not landed until the base has it.
        // The lander doesn't say it landed, even once the base has it: the landing step does.
        sh(&repo.wt, &["push", "--quiet", "origin", &format!("{rebased_sha}:main")]);
        assert!(landed("c-l", &r("c-land", 1), &rebased_sha, None).unwrap_err().message.contains("request-land"));
        let c = landed_by_step("c-l", &r("c-land", 1), &rebased_sha, false, None).unwrap();
        assert_eq!((c.state, c.whose_move()), (ChangeState::Landed, Move::Lander), "landed, with cleaning up still to do");
        assert!(!c.landed.as_ref().unwrap().local_base, "the main checkout's main is behind");
        let state = crate::state::read_run("c-land").unwrap();
        let note = state.notes.last().expect("the author is told");
        let text = crate::notes::read_text(&crate::paths::run_dir("c-land").unwrap(), note);
        assert!(!text.starts_with(NOTE_ABOUT_PREFIX) && text.contains("landed on main"), "plan v3 2.6: no prefix: {text}");
        // Plan v3, 2.2: otto reporting what the lander did.
        let json = serde_json::to_value(note).unwrap();
        assert_eq!((&json["from"], &json["about"]), (&serde_json::json!("otto"), &about_change(1, 1, "landed", "t")));
        let block = crate::notes::for_wake(&crate::paths::run_dir("c-land").unwrap(), &state).unwrap().block;
        assert!(block.contains(", from otto, about change 1@v1 (landed), \"t\" ---\n") && !block.contains(NOTE_ABOUT_PREFIX), "{block}");

        // Cleaning up is checked, not taken on the lander's word.
        assert!(cleaned("c-l", &r("c-land", 1), None).unwrap_err().message.contains("still a worktree"));
        sh(&repo.main, &["worktree", "remove", repo.wt.to_str().unwrap()]);
        assert!(cleaned("c-l", &r("c-land", 1), None).unwrap_err().message.contains("still there"));
        sh(&repo.main, &["branch", "--quiet", "-D", "fix"]);
        let c = cleaned("c-l", &r("c-land", 1), None).unwrap();
        assert_eq!(c.whose_move(), Move::Nobody);
        assert!(due().unwrap().is_empty());
        let _ = &repo.origin;
    }

    /// A lander with a sandbox record has no `gh`: a change approved as a pull request is not in what
    /// is due to it, can't be claimed by it, and says why where the person reads it.
    #[test]
    fn a_sandboxed_lander_is_not_handed_a_pull_request() {
        let _h = TempHome::new();
        test_init("c-gh", "a goal").unwrap();
        test_init("c-l", "land changes").unwrap();
        let repo = repo();
        submit("c-gh", &submit_fix(&repo, "t")).unwrap();
        set_lander("c-l");
        approve(&[seen(r("c-gh", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        assert_eq!(due().unwrap().iter().map(|d| d.todo.as_str()).collect::<Vec<_>>(), ["open its pull request"]);
        assert!(due_needing_gh().unwrap().is_empty());

        let record = crate::sandbox::dir().join("runs").join("c-l.json");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, "{}").unwrap();
        assert!(due().unwrap().is_empty(), "not handed to it");
        assert_eq!(due_needing_gh().unwrap().len(), 1, "and said beside what is due");
        let err = claim("c-l", &r("c-gh", 1)).unwrap_err();
        assert!(err.message.contains("needs a lander with `gh`"), "{}", err.message);
        due().unwrap();
        let c = read_index(&crate::paths::run_dir("c-gh").unwrap()).unwrap().changes.remove(0);
        assert_eq!(c.state, ChangeState::Approved, "still approved, not in hand");
        assert_eq!(c.timeline.iter().filter(|m| m.what == NEEDS_GH).count(), 1, "the change says so, once: {:?}", c.timeline);

        // With a lander that isn't sandboxed again, it is due as before.
        std::fs::remove_file(&record).unwrap();
        assert!(due_needing_gh().unwrap().is_empty());
        assert_eq!(due().unwrap().len(), 1);
    }

    /// Write a run's index as a wake could: by hand, with no command of the person's.
    fn by_hand(run: &str, n: u32, f: impl FnOnce(&mut Change)) {
        let dir = crate::paths::run_dir(run).unwrap();
        let mut index = read_index(&dir).unwrap();
        f(index.changes.iter_mut().find(|c| c.n == n).unwrap());
        write_index(&dir, &index).unwrap();
    }

    /// An approval as an index would hold it, of its author's choosing.
    fn made_up(c: &Change) -> Decision {
        let v = c.latest();
        Decision {
            mode: LandMode::Push,
            version: v.k,
            sha: v.sha.clone(),
            patch_id: v.patch_id.clone(),
            at: Timestamp::now(),
            note: Some("looks good".into()),
            merge_when_ready: false,
            merge_asked: None,
            process: None,
            land: None,
            overridden: false,
            allow_changes: Some("anything".into()),
        }
    }

    /// Plan 1.4: an index that says approved, with no approval on record, is not approved — the
    /// check refuses it, the lander is not given it, and the list says it waits on the person.
    #[test]
    fn an_index_written_by_hand_to_say_approved_is_not_approved() {
        let _h = TempHome::new();
        test_init("c-forge", "a goal").unwrap();
        test_init("c-fl", "land changes").unwrap();
        set_lander("c-fl");
        let repo = repo();
        submit("c-forge", &submit_fix(&repo, "t")).unwrap();
        let sha = change("c-forge", 1).latest().sha.clone();
        for state in [ChangeState::Approved, ChangeState::Landing] {
            by_hand("c-forge", 1, |c| {
                c.decision = Some(made_up(c));
                c.state = state;
            });
            let err = check("c-fl", &r("c-forge", 1), &sha).unwrap_err();
            assert_eq!(err.code, 2, "a refusal: exit 2");
            assert!(err.message.starts_with("DO NOT ACT: no approval on record"), "{}", err.message);
            assert!(err.message.contains("The person approves it again"), "{}", err.message);
            let err = claim("c-fl", &r("c-forge", 1)).unwrap_err();
            assert!(err.message.starts_with("DO NOT ACT: no approval on record"), "{}", err.message);
            let view = list(false).unwrap();
            assert_eq!(view.changes[0].whose, Move::You, "waiting on the person, not about to land");
            assert!(due().unwrap().is_empty(), "the lander is not given it");
        }
        // A record for another run, copied in, counts for nothing either.
        test_init("c-forge2", "another").unwrap();
        let repo2 = super::tests::repo();
        submit("c-forge2", &submit_fix(&repo2, "t")).unwrap();
        approve(&[seen(r("c-forge2", 1))], None, None).unwrap();
        let other = crate::apps::changes::approvals::path("c-forge2", 1).unwrap();
        let mine = crate::apps::changes::approvals::path("c-forge", 1).unwrap();
        std::fs::create_dir_all(mine.parent().unwrap()).unwrap();
        std::fs::copy(&other, &mine).unwrap();
        by_hand("c-forge", 1, |c| {
            c.decision = Some(made_up(c));
            c.state = ChangeState::Landing;
        });
        assert!(check("c-fl", &r("c-forge", 1), &sha).unwrap_err().message.starts_with("DO NOT ACT: no approval on record"));
    }

    /// An approval from before approvals were kept outside the run has no record. Nothing is made
    /// up for it: where the lander would have picked it up, it goes back to the person.
    #[test]
    fn an_approval_with_no_record_goes_back_to_the_person() {
        let _h = TempHome::new();
        test_init("c-old", "a goal").unwrap();
        test_init("c-ol", "land changes").unwrap();
        set_lander("c-ol");
        let repo = repo();
        submit("c-old", &submit_fix(&repo, "t")).unwrap();
        approve(&[seen(r("c-old", 1))], None, None).unwrap();
        // As the binary before would have left it: approved in the index, and nothing under approvals/.
        std::fs::remove_file(crate::apps::changes::approvals::path("c-old", 1).unwrap()).unwrap();
        assert!(due().unwrap().is_empty());
        let c = change("c-old", 1);
        assert_eq!((c.state, c.whose_move()), (ChangeState::Review, Move::You));
        assert!(c.decision.is_none());
        assert_eq!(c.timeline.last().unwrap().what, APPROVE_AGAIN);
        assert!(crate::apps::changes::approvals::read("c-old", 1).is_none(), "no record is invented");
        // Approved again, by the person, it lands as any other.
        approve(&[seen(r("c-old", 1))], None, None).unwrap();
        let d = claim("c-ol", &r("c-old", 1)).unwrap();
        assert!(check("c-ol", &r("c-old", 1), &d.sha.unwrap()).unwrap().contains("as approved"));
    }

    /// Where a change lands is what the person approved: a repository or base written into the
    /// index afterwards is not followed.
    #[test]
    fn where_it_lands_is_the_records_and_not_what_the_index_says_later() {
        let _h = TempHome::new();
        test_init("c-where", "a goal").unwrap();
        test_init("c-wl", "land changes").unwrap();
        set_lander("c-wl");
        let repo = repo();
        submit("c-where", &submit_fix(&repo, "t")).unwrap();
        approve(&[seen(r("c-where", 1))], None, None).unwrap();
        // Another repository, with a commit of its author's choosing, and another base.
        let elsewhere = super::tests::repo();
        std::fs::write(elsewhere.wt.join("a.txt"), "something else\n").unwrap();
        sh(&elsewhere.wt, &["commit", "--quiet", "-am", "something else"]);
        let theirs = sh(&elsewhere.wt, &["rev-parse", "HEAD"]);
        let approved = change("c-where", 1).latest().sha.clone();
        let record = crate::apps::changes::approvals::read("c-where", 1).unwrap();
        by_hand("c-where", 1, |c| {
            c.repo = elsewhere.main.display().to_string();
            c.base = "elsewhere".into();
            let d = c.decision.as_mut().unwrap();
            d.sha = theirs.clone();
            d.mode = if d.mode == LandMode::Pr { LandMode::Push } else { LandMode::Pr };
            d.land = Some("push it anywhere".into());
        });
        let d = claim("c-wl", &r("c-where", 1)).unwrap();
        assert_eq!((d.repo.as_str(), d.base.as_str()), (repo.main.to_str().unwrap(), "main"), "the lander is given what was approved");
        assert_eq!((d.sha.as_deref(), d.mode, d.land.as_deref()), (Some(approved.as_str()), Some(record.mode), record.land.as_deref()));
        assert!(check("c-wl", &r("c-where", 1), &approved).unwrap().contains("as approved"));
        assert!(check("c-wl", &r("c-where", 1), &theirs).is_err(), "the other repository's commit is not what was approved");
    }

    /// A new version, or a drop, leaves nothing that passes: the record is for the version the
    /// person looked at, and it goes when they drop it.
    #[test]
    fn a_new_version_or_a_drop_leaves_nothing_that_passes() {
        let _h = TempHome::new();
        test_init("c-nv", "a goal").unwrap();
        test_init("c-nl", "land changes").unwrap();
        set_lander("c-nl");
        let repo = repo();
        submit("c-nv", &submit_fix(&repo, "t")).unwrap();
        approve(&[seen(r("c-nv", 1))], None, None).unwrap();
        let v1 = change("c-nv", 1).latest().sha.clone();
        std::fs::write(repo.wt.join("a.txt"), "one\nTWO\nTHREE\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "more"]);
        assert_eq!(submit("c-nv", &submit_fix(&repo, "t")).unwrap().version, 2);
        let v2 = change("c-nv", 1).latest().sha.clone();
        // Its author says the new version is approved and being landed.
        by_hand("c-nv", 1, |c| {
            c.decision = Some(made_up(c));
            c.state = ChangeState::Landing;
        });
        for head in [&v1, &v2] {
            let err = check("c-nl", &r("c-nv", 1), head).unwrap_err();
            assert!(err.message.starts_with("DO NOT ACT: no approval on record"), "{}", err.message);
        }
        assert!(due().unwrap().is_empty());
        assert_eq!(change("c-nv", 1).state, ChangeState::Review, "back to the person");

        // Approved as v2 by the person, then dropped by them: nothing passes after.
        approve(&[Looked { r: r("c-nv", 1), version: Some(2) }], None, None).unwrap();
        drop_change(&r("c-nv", 1), None).unwrap();
        by_hand("c-nv", 1, |c| {
            c.decision = Some(made_up(c));
            c.state = ChangeState::Landing;
        });
        let err = check("c-nl", &r("c-nv", 1), &v2).unwrap_err();
        assert!(err.message.starts_with("DO NOT ACT: no approval on record"), "{}", err.message);
    }

    #[test]
    fn revising_and_dropping_tell_the_author_and_a_new_version_comes_back_to_review() {
        let _h = TempHome::new();
        test_init("c-rev", "a goal").unwrap();
        test_init("c-lr", "land changes").unwrap();
        set_lander("c-lr");
        let repo = repo();
        submit("c-rev", &submit_fix(&repo, "t")).unwrap();
        approve(&[seen(r("c-rev", 1))], None, None).unwrap();
        let out = revise(&r("c-rev", 1), "call it louder").unwrap();
        assert_eq!(out.state, ChangeState::Revising);
        let c = change("c-rev", 1);
        assert!(c.decision.is_none(), "an approval is withdrawn by asking for changes");
        let dir = crate::paths::run_dir("c-rev").unwrap();
        let state = crate::state::read_run("c-rev").unwrap();
        assert!(crate::notes::read_text(&dir, state.notes.last().unwrap()).contains("call it louder"));

        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
        let v2 = submit("c-rev", &submit_fix(&repo, "t")).unwrap();
        assert_eq!((v2.version, v2.was), (2, Some(ChangeState::Revising)));
        assert_eq!(change("c-rev", 1).whose_move(), Move::You);

        let dropped = drop_change(&r("c-rev", 1), Some("not needed")).unwrap();
        assert_eq!(dropped.state, ChangeState::Dropped);
        let c = change("c-rev", 1);
        assert!(c.cleaned.is_none(), "its worktree and branch are still there, so the lander has cleaning up to do");
        assert_eq!(due().unwrap()[0].todo, "clean up");
        assert!(submit("c-rev", &submit_fix(&repo, "t")).unwrap_err().message.contains("new change"), "a dropped change takes no versions");
    }

    #[test]
    fn a_lander_that_cannot_land_sends_it_back_or_shows_the_person_again() {
        let _h = TempHome::new();
        test_init("c-b", "a goal").unwrap();
        test_init("c-bl", "land changes").unwrap();
        set_lander("c-bl");
        let repo = repo();
        submit("c-b", &submit_fix(&repo, "t")).unwrap();
        approve(&[seen(r("c-b", 1))], None, None).unwrap();
        claim("c-bl", &r("c-b", 1)).unwrap();
        let c = bounce("c-bl", &r("c-b", 1), "a.txt conflicts with main").unwrap();
        assert_eq!((c.state, c.whose_move()), (ChangeState::Revising, Move::Author));

        assert!(submit("c-b", &submit_fix(&repo, "t")).unwrap().unchanged, "the same commit again is still nothing new");
        std::fs::write(repo.wt.join("a.txt"), "one\nTwo\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "again"]);
        submit("c-b", &submit_fix(&repo, "t")).unwrap();
        approve(&[seen(r("c-b", 1))], None, None).unwrap();
        claim("c-bl", &r("c-b", 1)).unwrap();
        let head = sh(&repo.wt, &["rev-parse", "HEAD"]);
        let c = rebased("c-bl", &r("c-b", 1), &head).unwrap();
        assert_eq!((c.state, c.latest().k, c.latest().by.as_str()), (ChangeState::Review, 3, "lander"));
    }

    #[test]
    fn a_change_waiting_for_review_is_a_notice_once_a_version() {
        let _h = TempHome::new();
        test_init("c-n", "a goal").unwrap();
        test_init("c-nl", "land changes").unwrap();
        set_lander("c-nl");
        let repo = repo();
        submit("c-n", &submit_fix(&repo, "Shout")).unwrap();
        let dir = crate::paths::run_dir("c-n").unwrap();
        let keys = |d: &Path| notices_of(d).into_iter().map(|n| n.key).collect::<Vec<_>>();
        assert_eq!(keys(&dir), vec!["change:1@v1:review"]);
        revise(&r("c-n", 1), "louder").unwrap();
        assert!(keys(&dir).is_empty(), "its author's move, not the person's");
        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
        submit("c-n", &submit_fix(&repo, "Shout")).unwrap();
        assert_eq!(keys(&dir), vec!["change:1@v2:review"], "the next version is new to review");
    }

    fn note_texts(run: &str) -> Vec<String> {
        let dir = crate::paths::run_dir(run).unwrap();
        crate::state::read_run(run).unwrap().notes.iter().map(|n| crate::notes::read_text(&dir, n)).collect()
    }

    #[test]
    fn a_pull_request_is_kept_moving_and_what_reviewers_ask_goes_to_its_author() {
        let _h = TempHome::new();
        test_init("c-pr", "a goal").unwrap();
        test_init("c-prl", "land changes").unwrap();
        test_init("c-prb", "look after pull requests").unwrap();
        set_lander("c-prl");
        set_babysitter("c-prb");
        let repo = repo();
        submit("c-pr", &submit_fix(&repo, "Shout")).unwrap();
        assert!(approve(&[seen(r("c-pr", 1))], Some(How { mode: LandMode::Push, merge_when_ready: true }), None).is_err(), "merging when ready is for a pull request");
        approve(&[seen(r("c-pr", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        assert_eq!(due().unwrap()[0].todo, "open its pull request");
        let d = claim("c-prl", &r("c-pr", 1)).unwrap();
        let v1 = d.sha.unwrap();
        check("c-prl", &r("c-pr", 1), &v1).unwrap();
        push_to_pr(&repo, &v1);
        assert!(pr_pushed("c-prl", &r("c-pr", 1), &v1, None, false).unwrap_err().message.contains("--url"));
        let c = pr_pushed("c-prl", &r("c-pr", 1), &v1, Some("https://github.com/o/app/pull/41"), false).unwrap();
        assert_eq!((c.state, c.whose_move(), c.pr.as_ref().unwrap().number), (ChangeState::PrOpen, Move::Ci, Some(41)));
        assert!(note_texts("c-pr").last().unwrap().contains("pull/41"), "its author hears the pull request is open");

        let seen = |ci, review, what| Seen { updated: "2026-10-21T12:00:00Z", ci: Some(ci), review: Some(review), mergeable: Some("clean"), what };
        assert!(pr_seen("c-prl", &r("c-pr", 1), &seen("passing", "waiting", None)).unwrap_err().message.contains("isn't the babysitter"));
        let c = pr_seen("c-prb", &r("c-pr", 1), &seen("passing", "waiting", None)).unwrap();
        assert_eq!(c.whose_move(), Move::Reviewers);
        let c = pr_seen("c-prb", &r("c-pr", 1), &seen("failing", "waiting", None)).unwrap();
        assert_eq!(c.whose_move(), Move::Babysitter, "CI failing is the babysitter's to look into");
        let c = relay("c-prb", &r("c-pr", 1), "a reviewer (sam)", "call it louder, please").unwrap();
        assert_eq!((c.state, c.whose_move()), (ChangeState::Revising, Move::Author));
        assert!(c.decision.is_some(), "the approval to open it as a pull request stands");
        assert!(note_texts("c-pr").last().unwrap().contains("call it louder"));
        // Plan v3, 2.2: the reviewer's words, not the person's. Since 2.6 with no "About change" opener.
        let (text, json) = last_note("c-pr");
        assert!(text.starts_with("On its pull request (") && text.contains("a reviewer (sam) said:\n\ncall it louder, please"), "{text}");
        assert_eq!((&json["from"], &json["about"]), (&serde_json::json!("reviewer"), &about_change(1, 1, "reviewer-said", "Shout")));
        // What the wake reads names the change and its title in the header, and says it once.
        let state = crate::state::read_run("c-pr").unwrap();
        let block = crate::notes::for_wake(&crate::paths::run_dir("c-pr").unwrap(), &state).unwrap().block;
        assert!(block.contains("about change 1@v1 (reviewer-said), \"Shout\" — their words"), "{block}");
        assert!(!block.contains(NOTE_ABOUT_PREFIX), "{block}");

        // The next version goes back to the person (nothing is allowed without them), and once they
        // approve it, to the pull request.
        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
        submit("c-pr", &submit_fix(&repo, "Shout")).unwrap();
        let c = change("c-pr", 1);
        assert_eq!((c.state, c.decision.is_none()), (ChangeState::Review, true));
        approve(&[Looked { r: r("c-pr", 1), version: Some(2) }], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let c = change("c-pr", 1);
        assert_eq!((c.state, c.decision.as_ref().unwrap().version), (ChangeState::Approved, 2));
        assert_eq!(due().unwrap()[0].todo, "update its pull request");
        claim("c-prl", &r("c-pr", 1)).unwrap();
        let v2 = sh(&repo.wt, &["rev-parse", "HEAD"]);
        check("c-prl", &r("c-pr", 1), &v2).unwrap();
        assert!(check("c-prl", &r("c-pr", 1), &v1).is_err(), "the old version is not what goes to it now");
        push_to_pr(&repo, &v2);
        pr_pushed("c-prl", &r("c-pr", 1), &v2, None, false).unwrap();

        // A reply its author drafts waits on the person, then on the lander.
        let c = reply_draft(&r("c-pr", 1), "c-77", "Done in the latest push.").unwrap();
        assert_eq!(c.whose_move(), Move::You);
        post(&r("c-pr", 1), None).unwrap();
        assert_eq!(due().unwrap()[0].todo, "post replies");
        posted("c-prl", &r("c-pr", 1), "c-77").unwrap();

        // An ask answered with words alone, not code: once posted, it is with its reviewers again.
        relay("c-prb", &r("c-pr", 1), "a reviewer (sam)", "why three tries?").unwrap();
        let c = reply_draft(&r("c-pr", 1), "c-78", "It matches the sync client.").unwrap();
        assert_eq!((c.state, c.whose_move()), (ChangeState::PrOpen, Move::You));
        post(&r("c-pr", 1), Some("c-78")).unwrap();
        let c = posted("c-prl", &r("c-pr", 1), "c-78").unwrap();
        assert!(matches!(c.whose_move(), Move::Reviewers | Move::Ci), "not its author's — it has answered: {:?}", c.whose_move());

        // A reply the person won't post goes, drafted or already said to post; its author hears.
        reply_draft(&r("c-pr", 1), "c-79", "Because I said so.").unwrap();
        reply_draft(&r("c-pr", 1), "c-80", "Fixed.").unwrap();
        post(&r("c-pr", 1), Some("c-80")).unwrap();
        discard(&r("c-pr", 1), Some("c-79"), Some("too curt")).unwrap();
        discard(&r("c-pr", 1), Some("c-80"), None).unwrap();
        let c = change("c-pr", 1);
        assert_eq!(c.replies.iter().map(|x| (x.comment.as_str(), x.state)).collect::<Vec<_>>(), [("c-77", ReplyState::Posted), ("c-78", ReplyState::Posted)]);
        assert!(matches!(c.whose_move(), Move::Reviewers | Move::Ci), "nothing waits on the person or the lander: {:?}", c.whose_move());
        assert!(due().unwrap().is_empty(), "nothing left for the lander to post");
        let texts = note_texts("c-pr");
        assert_eq!(texts[texts.len() - 2], "The person said not to post the reply to c-79, saying:\n\ntoo curt\n\nNothing is posted to them.\n");
        assert_eq!(texts[texts.len() - 1], "The person said not to post the reply to c-80. Nothing is posted to them.\n");
        assert_eq!(last_note("c-pr").1["about"], about_change(1, 2, "reply-discarded", "Shout"));
        assert!(discard(&r("c-pr", 1), Some("c-77"), None).unwrap_err().message.contains("no reply waiting to be posted to c-77"), "a posted reply is past taking back");

        // Approved and passing, it is the person's to merge; what merges is what was pushed.
        let c = pr_seen("c-prb", &r("c-pr", 1), &seen("passing", "approved", Some("Sam approved"))).unwrap();
        assert_eq!((c.state, c.whose_move()), (ChangeState::ReadyToMerge, Move::You));
        merge(&r("c-pr", 1)).unwrap();
        assert_eq!(due().unwrap()[0].todo, "merge its pull request");
        check("c-prl", &r("c-pr", 1), &v2).unwrap();
        assert!(check("c-prl", &r("c-pr", 1), &repo_head(&repo)).unwrap_err().message.contains("someone else pushed"));
        assert!(merged("c-prl", &r("c-pr", 1), &v2).unwrap_err().message.contains("fetch first"));
        sh(&repo.wt, &["push", "--quiet", "origin", &format!("{v2}:main")]);
        let c = merged("c-prl", &r("c-pr", 1), &v2).unwrap();
        assert_eq!((c.state, c.whose_move()), (ChangeState::Merged, Move::Lander));
        assert!(note_texts("c-pr").last().unwrap().contains("merged"));
    }

    /// A change approved as a pull request and opened, for what its author submits next.
    fn opened_as_a_pull_request(run: &str, lander: &str, repo: &Repo) {
        submit(run, &submit_fix(repo, "Shout")).unwrap();
        approve(&[seen(r(run, 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let v1 = claim(lander, &r(run, 1)).unwrap().sha.unwrap();
        push_to_pr(&repo, &v1);
        pr_pushed(lander, &r(run, 1), &v1, Some("https://github.com/o/app/pull/9"), false).unwrap();
        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
    }

    #[test]
    fn a_pull_requests_next_version_goes_back_to_the_person_unless_they_allow_changes() {
        let _h = TempHome::new();
        test_init("c-rs", "a goal").unwrap();
        test_init("c-rsl", "land changes").unwrap();
        set_lander("c-rsl");
        let repo = repo();
        opened_as_a_pull_request("c-rs", "c-rsl", &repo);
        assert_eq!(change("c-rs", 1).decision.unwrap().allow_changes, None, "standard allows nothing");
        submit("c-rs", &submit_fix(&repo, "Shout")).unwrap();
        let c = change("c-rs", 1);
        assert_eq!((c.state, c.decision.is_none(), c.whose_move()), (ChangeState::Review, true, Move::You), "nothing allowed: the person looks again");
        assert!(c.pr.is_some(), "its pull request is still its own");
        assert!(due().unwrap().is_empty(), "nothing for the lander until the person approves v2");
        approve(&[Looked { r: r("c-rs", 1), version: Some(2) }], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let c = change("c-rs", 1);
        assert_eq!((c.state, c.decision.as_ref().unwrap().version), (ChangeState::Approved, 2));
        assert_eq!(due().unwrap()[0].todo, "update its pull request");
    }

    #[test]
    fn a_delta_says_what_its_author_changed_and_not_what_the_base_did() {
        let _h = TempHome::new();
        test_init("c-dl", "a goal").unwrap();
        let repo = repo();
        let at = r("c-dl", 1);
        let next = |file: &str, text: &str, msg: &str| {
            std::fs::write(repo.wt.join(file), text).unwrap();
            sh(&repo.wt, &["commit", "--quiet", "-am", msg]);
            submit("c-dl", &submit_fix(&repo, "Shout")).unwrap();
        };
        let move_base = |file: &str, text: &str| {
            std::fs::write(repo.main.join(file), text).unwrap();
            sh(&repo.main, &["commit", "--quiet", "-am", "the base moves"]);
            sh(&repo.main, &["push", "--quiet", "origin", "main"]);
            sh(&repo.wt, &["fetch", "--quiet", "origin"]);
            sh(&repo.wt, &["rebase", "--quiet", "origin/main"]);
        };
        submit("c-dl", &submit_fix(&repo, "Shout")).unwrap();
        assert!(delta(&at, None, 1).unwrap_err().message.contains("isn't before"), "v1 has nothing before it");
        assert!(delta(&at, None, 9).is_err(), "no such version");

        // On the same base: what its author changed, and only that.
        next("a.txt", "one\nTWO!\nthree\n", "louder");
        let d = delta(&at, None, 1).unwrap();
        let patch = d.patch.unwrap();
        assert!(!d.rebased && patch.contains("-TWO\n+TWO!\n"), "{patch}");

        // Only rebased, the base having changed another file: nothing of its author's.
        move_base("b.txt", "alpha from the base\n");
        submit("c-dl", &submit_fix(&repo, "Shout")).unwrap();
        let d = delta(&at, None, 2).unwrap();
        assert!(d.rebased);
        assert_eq!(d.patch.as_deref(), Some(""), "{d:?}");

        // Rebased and changed: its author's change, none of the base's.
        move_base("b.txt", "alpha from the base again\n");
        next("a.txt", "one\nTWO!!\nthree\n", "louder still");
        let d = delta(&at, None, 2).unwrap();
        let patch = d.patch.unwrap();
        assert!(d.rebased && patch.contains("+TWO!!"), "{patch}");
        assert!(!patch.contains("b.txt"), "what the base did isn't its author's: {patch}");
        assert_eq!(delta(&at, Some(2), 1).unwrap().version, 2, "any version with one before it");

        // The base moved over the same lines: said, rather than shown wrong.
        std::fs::write(repo.main.join("a.txt"), "one\ntwo from the base\nthree\n").unwrap();
        sh(&repo.main, &["commit", "--quiet", "-am", "the base moves over it"]);
        sh(&repo.main, &["push", "--quiet", "origin", "main"]);
        sh(&repo.wt, &["fetch", "--quiet", "origin"]);
        sh(&repo.wt, &["reset", "--quiet", "--hard", "origin/main"]);
        next("a.txt", "one\nTWO from the base\nthree\n", "louder over the base");
        let d = delta(&at, None, 4).unwrap();
        assert!(d.patch.is_none() && d.unavailable.as_deref().unwrap().contains("same lines"), "{d:?}");
        assert_eq!(sh(&repo.main, &["status", "--porcelain"]), "", "nothing of this touches a checkout");
    }

    #[test]
    fn a_change_on_a_pull_request_stays_on_it_whatever_its_process_says() {
        let _h = TempHome::new();
        test_init("c-st", "a goal").unwrap();
        test_init("c-stl", "land changes").unwrap();
        set_lander("c-stl");
        let repo = repo();
        opened_as_a_pull_request("c-st", "c-stl", &repo);
        crate::apps::changes::save_project(repo.wt.to_str().unwrap(), Some(crate::config::DIRECT_PROCESS)).unwrap();
        submit("c-st", &submit_fix(&repo, "Shout")).unwrap();

        let v2 = || Looked { r: r("c-st", 1), version: Some(2) };
        let refused = approve(&[v2()], Some(How { mode: LandMode::Push, merge_when_ready: false }), None).unwrap_err();
        assert!(refused.message.contains("on its pull request"), "{}", refused.message);
        assert_eq!(change("c-st", 1).state, ChangeState::Review, "refused: nothing changed");

        // Its process pushes, and it still goes to its pull request, as the lander will be told.
        approve(&[v2()], None, None).unwrap();
        let c = change("c-st", 1);
        let d = c.decision.as_ref().unwrap();
        assert_eq!((d.mode, d.overridden), (LandMode::Pr, false));
        assert!(c.timeline.last().unwrap().what.contains("approved v2 to update its pull request"), "{}", c.timeline.last().unwrap().what);
        assert_eq!(due().unwrap()[0].todo, "update its pull request");
        claim("c-stl", &r("c-st", 1)).unwrap();
        let head = sh(&repo.wt, &["rev-parse", "HEAD"]);
        push_to_pr(&repo, &head);
        pr_pushed("c-stl", &r("c-st", 1), &head, None, false).unwrap();
        assert_eq!(change("c-st", 1).state, ChangeState::PrOpen);
    }

    #[test]
    fn a_pull_requests_next_version_keeps_its_approval_when_the_person_allows_changes() {
        let _h = TempHome::new();
        test_init("c-ra", "a goal").unwrap();
        test_init("c-ral", "land changes").unwrap();
        set_lander("c-ral");
        let repo = repo();
        opened_as_a_pull_request("c-ra", "c-ral", &repo);
        allow(&r("c-ra", 1), Some("typos and test fixes")).unwrap();
        submit("c-ra", &submit_fix(&repo, "Shout")).unwrap();
        let c = change("c-ra", 1);
        let d = c.decision.as_ref().unwrap();
        assert_eq!((c.state, d.version, d.sha.as_str()), (ChangeState::Approved, 2, c.latest().sha.as_str()));
        assert_eq!(d.allow_changes.as_deref(), Some("typos and test fixes"));
        assert_eq!(due().unwrap()[0].todo, "update its pull request");
    }

    #[test]
    fn the_babysitter_changes_a_pull_request_only_as_the_person_allows() {
        let _h = TempHome::new();
        test_init("c-fx", "a goal").unwrap();
        test_init("c-fxl", "land changes").unwrap();
        test_init("c-fxb", "look after pull requests").unwrap();
        set_lander("c-fxl");
        set_babysitter("c-fxb");
        let repo = repo();
        submit("c-fx", &submit_fix(&repo, "Shout")).unwrap();
        approve(&[seen(r("c-fx", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        assert_eq!(change("c-fx", 1).decision.unwrap().allow_changes, None, "standard allows nothing");
        let v1 = claim("c-fxl", &r("c-fx", 1)).unwrap().sha.unwrap();
        push_to_pr(&repo, &v1);
        pr_pushed("c-fxl", &r("c-fx", 1), &v1, Some("https://github.com/o/app/pull/7"), false).unwrap();

        // The babysitter's fix, in a worktree of its own on top of what the pull request has.
        let own = repo.main.parent().unwrap().join("babysitter");
        sh(&repo.main, &["worktree", "add", "--quiet", "--detach", own.to_str().unwrap(), &v1]);
        std::fs::write(own.join("b.txt"), "alpha!\n").unwrap();
        sh(&own, &["commit", "--quiet", "-am", "bang"]);
        let fixed = sh(&own, &["rev-parse", "HEAD"]);
        let f = Fix { head: &fixed, summary: "Adds the bang sam asked for.", tests: Some("1 passed"), why: "a one-character fix is a typo" };
        assert!(fix("c-fxl", &r("c-fx", 1), &f).unwrap_err().message.contains("isn't the babysitter"));
        assert!(fix("c-fxb", &r("c-fx", 1), &f).unwrap_err().message.contains("allows no change"), "nothing allowed, nothing fixed");
        assert!(allow(&r("c-fx", 1), Some("typos")).is_ok());
        let c = fix("c-fxb", &r("c-fx", 1), &f).unwrap();
        assert_eq!((c.state, c.latest().k, c.latest().by.as_str()), (ChangeState::Approved, 2, "babysitter"));
        assert_eq!(c.decision.as_ref().unwrap().sha, fixed, "what goes to the pull request is the fix");
        assert_eq!(due().unwrap()[0].todo, "update its pull request");
        assert!(due().unwrap()[0].pr_body.ends_with("v1.summary.md"), "what a fix says doesn't replace what the change is");
        assert!(note_texts("c-fx").last().unwrap().contains(&format!("merge --ff-only {fixed}")), "its author is told how to keep it");
        claim("c-fxl", &r("c-fx", 1)).unwrap();
        push_to_pr(&repo, &fixed);
        pr_pushed("c-fxl", &r("c-fx", 1), &fixed, None, false).unwrap();

        // Its author's next version keeps the fix, or is refused.
        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
        assert!(submit("c-fx", &submit_fix(&repo, "Shout")).unwrap_err().message.contains("would"), "a version without the fix undoes it");
        sh(&repo.wt, &["reset", "--quiet", "--hard", &fixed]);
        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
        assert_eq!(submit("c-fx", &submit_fix(&repo, "Shout")).unwrap().version, 3);
        let v3 = sh(&repo.wt, &["rev-parse", "HEAD"]);
        claim("c-fxl", &r("c-fx", 1)).unwrap();
        push_to_pr(&repo, &v3);
        pr_pushed("c-fxl", &r("c-fx", 1), &v3, None, false).unwrap();

        // Its author finished, and nothing is allowed: the babysitter asks the person, and hears back.
        allow(&r("c-fx", 1), Some("none")).unwrap();
        crate::state::transaction("c-fx", |_p, s| {
            s.status = crate::state::Status::Stopped;
            Ok(())
        })
        .unwrap();
        let c = ask_as(Some("c-fxb"), &r("c-fx", 1), "Sam wants the greeting in French.\n\n## Options\n- **Do it**\n- **Leave it**\n").unwrap();
        assert_eq!((c.state, c.ask.as_ref().unwrap().by.as_deref()), (ChangeState::NeedsYou, Some("c-fxb")));
        let d = answer(&r("c-fx", 1), "do it").unwrap();
        assert_eq!((d.state, d.wake.as_deref()), (ChangeState::PrOpen, Some("c-fxb")));
        assert!(note_texts("c-fxb").last().unwrap().contains("Do it"), "the answer goes to the babysitter");
        sh(&own, &["checkout", "--quiet", "--detach", &v3]);
        std::fs::write(own.join("b.txt"), "alpha, en français!\n").unwrap();
        sh(&own, &["commit", "--quiet", "-am", "french"]);
        let french = sh(&own, &["rev-parse", "HEAD"]);
        let f = Fix { head: &french, summary: "In French, as Sam asked.", tests: None, why: "the person said do it" };
        assert_eq!(fix("c-fxb", &r("c-fx", 1), &f).unwrap().latest().k, 4, "the person's answer allows it");
    }

    /// The babysitter's fix after the person answered it is covered by their answer on the approval's
    /// record, for that one version. An index written to say they answered covers nothing.
    #[test]
    fn an_answered_ask_on_record_covers_the_babysitters_fix_and_an_index_saying_so_does_not() {
        let _h = TempHome::new();
        test_init("c-an", "a goal").unwrap();
        test_init("c-anl", "land changes").unwrap();
        test_init("c-anb", "look after pull requests").unwrap();
        set_lander("c-anl");
        set_babysitter("c-anb");
        let repo = repo();
        submit("c-an", &submit_fix(&repo, "Shout")).unwrap();
        approve(&[seen(r("c-an", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let v1 = claim("c-anl", &r("c-an", 1)).unwrap().sha.unwrap();
        push_to_pr(&repo, &v1);
        pr_pushed("c-anl", &r("c-an", 1), &v1, Some("https://github.com/o/app/pull/7"), false).unwrap();
        crate::state::transaction("c-an", |_p, s| {
            s.status = crate::state::Status::Stopped;
            Ok(())
        })
        .unwrap();
        let own = repo.main.parent().unwrap().join("babysitter");
        sh(&repo.main, &["worktree", "add", "--quiet", "--detach", own.to_str().unwrap(), &v1]);
        std::fs::write(own.join("b.txt"), "alpha!\n").unwrap();
        sh(&own, &["commit", "--quiet", "-am", "bang"]);
        let fixed = sh(&own, &["rev-parse", "HEAD"]);
        let f = Fix { head: &fixed, summary: "Adds the bang sam asked for.", tests: None, why: "the person said do it" };

        // Asked, and the index written by hand to say the person answered: nothing on the record.
        ask_as(Some("c-anb"), &r("c-an", 1), "Sam wants a bang.\n\n## Options\n- **Do it**\n- **Leave it**\n").unwrap();
        let asked = change("c-an", 1);
        by_hand("c-an", 1, |c| {
            let ask = c.ask.as_mut().unwrap();
            ask.answer = Some("Do it".into());
            ask.answered_at = Some(Timestamp::now());
            c.state = ChangeState::PrOpen;
        });
        assert!(crate::apps::changes::approvals::read("c-an", 1).unwrap().answered.is_none());
        assert!(fix("c-anb", &r("c-an", 1), &f).unwrap_err().message.contains("allows no change"), "an answer the index made up allows no fix");
        // The fix written in by hand as v2, and after it a v3: neither is covered.
        let forge = |k: u32| {
            by_hand("c-an", 1, |c| {
                let mut v = c.latest().clone();
                v.k = k;
                v.sha = fixed.clone();
                v.by = "babysitter".into();
                c.versions.push(v);
                let d = c.decision.as_mut().unwrap();
                d.version = k;
                d.sha = fixed.clone();
                c.state = ChangeState::Landing;
            });
        };
        forge(2);
        assert!(check("c-anl", &r("c-an", 1), &fixed).unwrap_err().message.starts_with("DO NOT ACT: no approval on record"));
        forge(3);
        assert!(check("c-anl", &r("c-an", 1), &fixed).unwrap_err().message.starts_with("DO NOT ACT: no approval on record"));

        // As it was when asked, and the person answers: on the record, and the fix is covered.
        by_hand("c-an", 1, |c| *c = asked.clone());
        answer(&r("c-an", 1), "do it").unwrap();
        let on = crate::apps::changes::approvals::read("c-an", 1).unwrap().answered.expect("the answer is on the record");
        assert_eq!((on.version, on.by.as_str()), (1, "c-anb"));
        assert_eq!(fix("c-anb", &r("c-an", 1), &f).unwrap().latest().k, 2, "the person's answer allows it");
        claim("c-anl", &r("c-an", 1)).unwrap();
        assert!(check("c-anl", &r("c-an", 1), &fixed).unwrap().starts_with("ok:"), "the fix is what the answer covers");

        // One version, not every later one: a v3 is the person's, and is told so truthfully.
        forge(3);
        assert!(check("c-anl", &r("c-an", 1), &fixed).unwrap_err().message.starts_with("DO NOT ACT: no approval on record"));
        assert!(fix("c-anb", &r("c-an", 1), &f).is_err(), "the answer allowed one fix");
        assert!(due().unwrap().is_empty());
        let c = change("c-an", 1);
        assert_eq!(c.state, ChangeState::Review);
        let said = &c.timeline.last().unwrap().what;
        assert!(said.contains("the approval on record is for v1") && said.contains("v3") && !said.contains("before approvals were kept"), "{said}");
        // A new approval replaces the record, and the answer with it.
        approve(&[seen(r("c-an", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        assert!(crate::apps::changes::approvals::read("c-an", 1).unwrap().answered.is_none(), "the allowance doesn't outlive the approval");
    }

    /// A commit that isn't on the change's branch: main's own.
    fn repo_head(repo: &Repo) -> String {
        sh(&repo.main, &["rev-parse", "main"])
    }

    #[test]
    fn an_author_can_ask_the_person_without_stopping_and_hears_the_answer() {
        let _h = TempHome::new();
        test_init("c-ask", "a goal").unwrap();
        let repo = repo();
        submit("c-ask", &submit_fix(&repo, "Shout")).unwrap();
        let c = ask_as(None, &r("c-ask", 1), "Sam wants the flag renamed, which breaks two callers.\n\n## Options\n- **Rename** *(default)* — and fix both callers\n- **Keep** — reply why\n").unwrap();
        assert_eq!((c.state, c.whose_move()), (ChangeState::NeedsYou, Move::You));
        assert_eq!(c.ask.as_ref().unwrap().options, vec!["Rename", "Keep"]);
        assert!(submit("c-ask", &submit_fix(&repo, "Shout")).unwrap_err().message.contains("answer"));
        let out = answer(&r("c-ask", 1), "keep").unwrap();
        assert_eq!(out.state, ChangeState::Revising);
        assert!(note_texts("c-ask").last().unwrap().contains("The person answered:\n\nKeep"), "an option is matched, case aside");
        let stale = Change { state_at: Timestamp::at(crate::clock::now() - time::Duration::hours(9)), ..change("c-ask", 1) };
        assert_eq!(stuck(&stale, crate::clock::now()).as_deref(), Some("its agent hasn't moved it in 9h"));
    }

    /// Report 54: asked while in review and answered "leave it", the same commit again is its author
    /// saying it stands, and that puts it back where the person can approve it. Nothing else that
    /// leaves a change with its author is undone by the same commit again.
    #[test]
    fn an_answer_that_changes_nothing_lets_the_same_commit_back_into_review() {
        let _h = TempHome::new();
        test_init("c-same", "a goal").unwrap();
        test_init("c-samel", "land changes").unwrap();
        set_lander("c-samel");
        let repo = repo();
        let question = "Should the flag be renamed too?\n\n## Options\n- **Rename**\n- **Leave it** *(default)*\n";
        submit("c-same", &submit_fix(&repo, "Shout")).unwrap();
        ask_as(None, &r("c-same", 1), question).unwrap();
        assert_eq!(answer(&r("c-same", 1), "leave it").unwrap().state, ChangeState::Revising);
        assert!(note_texts("c-same").last().unwrap().contains("submit the same commit again"), "the author is told what to do when nothing changes");
        assert!(approve(&[seen(r("c-same", 1))], None, None).is_err(), "not approvable while it is with its author");

        let again = submit("c-same", &submit_fix(&repo, "Shout")).unwrap();
        assert!(again.unchanged && again.version == 1 && again.back_in_review, "the same commit, still v1, and back with the person");
        let c = change("c-same", 1);
        assert_eq!((c.state, c.whose_move()), (ChangeState::Review, Move::You));
        assert!(c.decision.is_none(), "back in review is not approved");
        assert!(!submit("c-same", &submit_fix(&repo, "Shout")).unwrap().back_in_review, "only once");
        approve(&[seen(r("c-same", 1))], None, None).unwrap();

        // Sent back by the lander after that: the answered question is old news, and the same commit
        // again does not bring it back.
        claim("c-samel", &r("c-same", 1)).unwrap();
        bounce("c-samel", &r("c-same", 1), "a.txt conflicts with main").unwrap();
        let again = submit("c-same", &submit_fix(&repo, "Shout")).unwrap();
        assert!(again.unchanged && !again.back_in_review);
        assert_eq!(change("c-same", 1).state, ChangeState::Revising);
    }

    #[test]
    fn the_same_commit_again_does_not_undo_being_asked_for_changes() {
        let _h = TempHome::new();
        test_init("c-nope", "a goal").unwrap();
        let repo = repo();
        let question = "Rename it?\n\n## Options\n- **Rename**\n- **Leave it** *(default)*\n";
        // Asked for changes, then a question about them answered: still the person's request to meet.
        submit("c-nope", &submit_fix(&repo, "Shout")).unwrap();
        revise(&r("c-nope", 1), "call it louder").unwrap();
        ask_as(None, &r("c-nope", 1), question).unwrap();
        answer(&r("c-nope", 1), "leave it").unwrap();
        let again = submit("c-nope", &submit_fix(&repo, "Shout")).unwrap();
        assert!(again.unchanged && !again.back_in_review);
        assert_eq!(change("c-nope", 1).state, ChangeState::Revising, "asked while revising, it stays revising");

        // Asked in review and answered, then asked for changes: the request is what stands.
        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
        submit("c-nope", &submit_fix(&repo, "Shout")).unwrap();
        ask_as(None, &r("c-nope", 1), question).unwrap();
        answer(&r("c-nope", 1), "leave it").unwrap();
        submit("c-nope", &submit_fix(&repo, "Shout")).unwrap();
        revise(&r("c-nope", 1), "no, rename it").unwrap();
        let again = submit("c-nope", &submit_fix(&repo, "Shout")).unwrap();
        assert!(again.unchanged && !again.back_in_review);
        assert_eq!(change("c-nope", 1).state, ChangeState::Revising);
    }

    /// A merge on the forge is a fact, not a decision: a question still open about the change
    /// doesn't stop it being recorded, and once merged there is nothing left to answer.
    #[test]
    fn a_pull_request_merged_while_its_question_is_open_is_recorded_merged() {
        let _h = TempHome::new();
        test_init("c-mq", "a goal").unwrap();
        test_init("c-mql", "land changes").unwrap();
        test_init("c-mqb", "look after pull requests").unwrap();
        set_lander("c-mql");
        set_babysitter("c-mqb");
        let repo = repo();
        submit("c-mq", &submit_fix(&repo, "Shout")).unwrap();
        approve(&[seen(r("c-mq", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let v1 = claim("c-mql", &r("c-mq", 1)).unwrap().sha.unwrap();
        push_to_pr(&repo, &v1);
        pr_pushed("c-mql", &r("c-mq", 1), &v1, Some("https://github.com/o/app/pull/11"), false).unwrap();
        ask_as(None, &r("c-mq", 1), "Sam wants the flag renamed.\n\n## Options\n- **Rename**\n- **Keep**\n").unwrap();
        sh(&repo.wt, &["push", "--quiet", "origin", &format!("{v1}:main")]);
        let c = merged("c-mqb", &r("c-mq", 1), &v1).unwrap();
        assert_eq!((c.state, c.whose_move()), (ChangeState::Merged, Move::Lander));
        assert!(c.timeline.last().unwrap().what.ends_with("what its author asked about it no longer needs an answer"), "{:?}", c.timeline.last());
        assert!(answer(&r("c-mq", 1), "keep").unwrap_err().message.contains("merged"));
    }

    /// Report 4 of otto-feedback: the person merged the pull request on the forge while its author
    /// was revising it, and nobody else recorded it. Its author may say so, and otto checks the
    /// commit is on the base branch as for anyone; a run that isn't its author still can't.
    #[test]
    fn its_author_records_its_pull_request_merged() {
        let _h = TempHome::new();
        test_init("c-am", "a goal").unwrap();
        test_init("c-amo", "another goal").unwrap();
        test_init("c-aml", "land changes").unwrap();
        set_lander("c-aml");
        let repo = repo();
        submit("c-am", &submit_fix(&repo, "Shout")).unwrap();
        approve(&[seen(r("c-am", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let v1 = claim("c-aml", &r("c-am", 1)).unwrap().sha.unwrap();
        push_to_pr(&repo, &v1);
        pr_pushed("c-aml", &r("c-am", 1), &v1, Some("https://github.com/o/app/pull/31"), false).unwrap();
        relay("c-aml", &r("c-am", 1), "a reviewer (sam)", "call it louder, please").unwrap();
        assert_eq!(change("c-am", 1).state, ChangeState::Revising);

        let err = merged("c-am", &r("c-am", 1), &v1).unwrap_err().message;
        assert!(err.contains("doesn't contain"), "{err}");
        sh(&repo.wt, &["push", "--quiet", "origin", &format!("{v1}:main")]);
        assert!(merged("c-amo", &r("c-am", 1), &v1).is_err(), "only its author, the lander or the babysitter");
        let c = merged("c-am", &r("c-am", 1), &v1).unwrap();
        assert_eq!((c.state, c.whose_move()), (ChangeState::Merged, Move::Lander));
        assert_eq!(c.timeline.last().unwrap().by, "author");

        let other = super::tests::repo();
        submit("c-amo", &submit_fix(&other, "Shout")).unwrap();
        let err = merged("c-amo", &r("c-amo", 1), &repo_head(&other)).unwrap_err().message;
        assert!(err.contains("no pull request"), "{err}");
    }

    /// R50: a change on an open pull request, its lander `<run>l`. Returns the repo and the
    /// version's commit, which isn't on main yet.
    fn on_open_pr(run: &str) -> (Repo, String) {
        test_init(run, "a goal").unwrap();
        test_init(&format!("{run}l"), "land changes").unwrap();
        set_lander(&format!("{run}l"));
        let repo = repo();
        submit(run, &submit_fix(&repo, "Shout")).unwrap();
        approve(&[seen(r(run, 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let v1 = claim(&format!("{run}l"), &r(run, 1)).unwrap().sha.unwrap();
        push_to_pr(&repo, &v1);
        pr_pushed(&format!("{run}l"), &r(run, 1), &v1, Some("https://github.com/o/app/pull/50"), false).unwrap();
        (repo, v1)
    }

    /// R50: a run can't mark its own change merged at base HEAD when its work isn't there; that
    /// would make it over and have its branch deleted, unlanded.
    #[test]
    fn its_author_cant_mark_merged_when_its_work_isnt_on_base() {
        let _h = TempHome::new();
        let (repo, _v1) = on_open_pr("c-r50a");
        std::fs::write(repo.main.join("b.txt"), "beta\n").unwrap();
        sh(&repo.main, &["commit", "--quiet", "-am", "something else"]);
        sh(&repo.main, &["push", "--quiet", "origin", "main"]);
        let err = merged("c-r50a", &r("c-r50a", 1), &repo_head(&repo)).unwrap_err();
        assert_eq!(err.code, 2, "a refusal: exit 2: {}", err.message);
        assert!(err.message.contains("own work isn't on") && err.message.contains("lander or the babysitter"), "{}", err.message);
        assert_eq!(change("c-r50a", 1).state, ChangeState::PrOpen, "nothing changed");
        // The lander may still record it, at the commit it gave.
        let c = merged("c-r50al", &r("c-r50a", 1), &repo_head(&repo)).unwrap();
        assert_eq!((c.state, c.landed.unwrap().sha), (ChangeState::Merged, repo_head(&repo)));
    }

    /// R50: merged by fast-forward, its head is on base: its author may say so.
    #[test]
    fn its_author_marks_merged_after_a_fast_forward() {
        let _h = TempHome::new();
        let (repo, v1) = on_open_pr("c-r50b");
        sh(&repo.main, &["push", "--quiet", "origin", &format!("{v1}:main")]);
        let c = merged("c-r50b", &r("c-r50b", 1), &v1).unwrap();
        assert_eq!((c.state, c.timeline.last().unwrap().by.as_str()), (ChangeState::Merged, "author"));
    }

    /// R50: squashed to one commit, a different sha with the same patch-id: its author may say so.
    #[test]
    fn its_author_marks_merged_after_a_one_commit_squash() {
        let _h = TempHome::new();
        let (repo, v1) = on_open_pr("c-r50c");
        std::fs::write(repo.main.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        sh(&repo.main, &["commit", "--quiet", "-am", "Shout (#50)"]);
        sh(&repo.main, &["push", "--quiet", "origin", "main"]);
        let squash = repo_head(&repo);
        assert_ne!(squash, v1);
        let c = merged("c-r50c", &r("c-r50c", 1), &squash).unwrap();
        assert_eq!((c.state, c.landed.unwrap().sha), (ChangeState::Merged, squash));
    }

    /// Report 14 of otto-feedback: the person merged the pull request on the forge while its
    /// author's next version waited for their review, or for the lander once approved. The merge is
    /// still recorded, at the commit that merged; a change with no pull request still can't be.
    #[test]
    fn a_pull_request_merged_while_its_next_version_waits_is_recorded_merged() {
        let _h = TempHome::new();
        for run in ["c-mr1", "c-mr2", "c-mr3"] {
            test_init(run, "a goal").unwrap();
        }
        test_init("c-mrl", "land changes").unwrap();
        test_init("c-mrb", "look after pull requests").unwrap();
        set_lander("c-mrl");
        set_babysitter("c-mrb");
        let pr = Some(How { mode: LandMode::Pr, merge_when_ready: false });
        let open = |run: &str| {
            let repo = repo();
            submit(run, &submit_fix(&repo, "Shout")).unwrap();
            approve(&[seen(r(run, 1))], pr, None).unwrap();
            let v1 = claim("c-mrl", &r(run, 1)).unwrap().sha.unwrap();
            push_to_pr(&repo, &v1);
            pr_pushed("c-mrl", &r(run, 1), &v1, Some("https://github.com/o/app/pull/21"), false).unwrap();
            relay("c-mrb", &r(run, 1), "a reviewer (sam)", "call it louder, please").unwrap();
            std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
            sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
            submit(run, &submit_fix(&repo, "Shout")).unwrap();
            sh(&repo.wt, &["push", "--quiet", "origin", &format!("{v1}:main")]);
            (repo, v1)
        };

        let (_repo, v1) = open("c-mr1");
        assert_eq!(change("c-mr1", 1).state, ChangeState::Review);
        let c = merged("c-mrb", &r("c-mr1", 1), &v1).unwrap();
        assert_eq!((c.state, c.whose_move(), c.landed.as_ref().unwrap().sha.as_str()), (ChangeState::Merged, Move::Lander, v1.as_str()));
        assert!(approve(&[seen(r("c-mr1", 1))], pr, None).is_err(), "nothing left to approve");

        let (_repo, v1) = open("c-mr2");
        approve(&[seen(r("c-mr2", 1))], pr, None).unwrap();
        assert_eq!(change("c-mr2", 1).state, ChangeState::Approved);
        assert_eq!(merged("c-mrb", &r("c-mr2", 1), &v1).unwrap().state, ChangeState::Merged);

        let repo = repo();
        submit("c-mr3", &submit_fix(&repo, "Shout")).unwrap();
        let err = merged("c-mrb", &r("c-mr3", 1), &repo_head(&repo)).unwrap_err().message;
        assert!(err.contains("no pull request"), "{err}");
    }

    /// Report 8 of otto-feedback: a reviewer commented on the pull request while its author's next
    /// version waited for the person's review, and relay refused. What they said reaches the author,
    /// and the version stays where it was: waiting on the person, or approved and waiting on the lander.
    #[test]
    fn what_a_reviewer_says_while_the_next_version_waits_reaches_its_author() {
        let _h = TempHome::new();
        for run in ["c-rw1", "c-rw2"] {
            test_init(run, "a goal").unwrap();
        }
        test_init("c-rwl", "land changes").unwrap();
        test_init("c-rwb", "look after pull requests").unwrap();
        set_lander("c-rwl");
        set_babysitter("c-rwb");
        let pr = Some(How { mode: LandMode::Pr, merge_when_ready: false });
        let open = |run: &str| {
            let repo = repo();
            submit(run, &submit_fix(&repo, "Shout")).unwrap();
            approve(&[seen(r(run, 1))], pr, None).unwrap();
            let v1 = claim("c-rwl", &r(run, 1)).unwrap().sha.unwrap();
            push_to_pr(&repo, &v1);
            pr_pushed("c-rwl", &r(run, 1), &v1, Some("https://github.com/o/app/pull/31"), false).unwrap();
            relay("c-rwb", &r(run, 1), "a reviewer (sam)", "call it louder, please").unwrap();
            std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
            sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
            submit(run, &submit_fix(&repo, "Shout")).unwrap();
            repo
        };

        let _repo = open("c-rw1");
        let c = relay("c-rwb", &r("c-rw1", 1), "a bot (lint)", "a.txt: trailing punctuation").unwrap();
        assert_eq!((c.state, c.whose_move()), (ChangeState::Review, Move::You), "still the person's to review");
        let (text, json) = last_note("c-rw1");
        assert!(text.contains("a bot (lint) said:\n\na.txt: trailing punctuation"), "{text}");
        assert!(text.contains("v2 is waiting for the person's review"), "{text}");
        assert_eq!(json["about"]["event"], serde_json::json!("reviewer-said"));

        let _repo = open("c-rw2");
        approve(&[seen(r("c-rw2", 1))], pr, None).unwrap();
        let c = relay("c-rwb", &r("c-rw2", 1), "CI", "lint failed on a.txt").unwrap();
        assert_eq!((c.state, c.decision.as_ref().unwrap().version), (ChangeState::Approved, 2), "the approval stands");
        assert!(last_note("c-rw2").0.contains("v2 is approved and waiting for the lander"), "{}", last_note("c-rw2").0);
    }

    /// Report 7 of otto-feedback: asked for changes the code turned out not to need, its author had
    /// no way to hand the same commit back. `--stands` does, saying why, and only for that.
    #[test]
    fn the_same_commit_stands_back_in_review_when_its_author_says_why() {
        let _h = TempHome::new();
        test_init("c-st", "a goal").unwrap();
        let repo = repo();
        let stands = |why| Submit { stands: Some(why), ..submit_fix(&repo, "Shout") };
        submit("c-st", &submit_fix(&repo, "Shout")).unwrap();
        assert!(submit("c-st", &stands("nothing to change")).unwrap_err().message.contains("waiting for review"), "only once sent back");

        revise(&r("c-st", 1), "validate it more").unwrap();
        assert!(submit("c-st", &stands("  ")).unwrap_err().message.contains("why"), "a reason, not a blank");
        let again = submit("c-st", &stands("the validation passed as it is; the fix belonged in 17/1")).unwrap();
        assert!(again.unchanged && again.version == 1 && again.back_in_review);
        let c = change("c-st", 1);
        assert_eq!((c.state, c.whose_move()), (ChangeState::Review, Move::You));
        assert_eq!(c.timeline.last().unwrap().what, "v1: stands as it is — the validation passed as it is; the fix belonged in 17/1");

        std::fs::write(repo.wt.join("a.txt"), "one\nTWO!\nthree\n").unwrap();
        sh(&repo.wt, &["commit", "--quiet", "-am", "louder"]);
        assert!(submit("c-st", &stands("why")).unwrap_err().message.contains("same commit"), "a new commit is a new version, not one that stands");
        assert_eq!(change("c-st", 1).versions.len(), 1, "and nothing was written");
    }

    /// Report 12 of otto-feedback: the person asked for changes on a change with its pull request
    /// open, and none were needed. `--stands` was refused for the open pull request, as if a
    /// reviewer had asked, and there was no reviewer's comment to reply to.
    #[test]
    fn the_same_commit_stands_on_an_open_pull_request_when_the_person_asked() {
        let _h = TempHome::new();
        test_init("c-sp", "a goal").unwrap();
        test_init("c-spl", "land changes").unwrap();
        test_init("c-spb", "look after pull requests").unwrap();
        set_lander("c-spl");
        set_babysitter("c-spb");
        let repo = repo();
        let stands = |why| Submit { stands: Some(why), ..submit_fix(&repo, "Shout") };
        submit("c-sp", &submit_fix(&repo, "Shout")).unwrap();
        approve(&[seen(r("c-sp", 1))], Some(How { mode: LandMode::Pr, merge_when_ready: false }), None).unwrap();
        let v1 = claim("c-spl", &r("c-sp", 1)).unwrap().sha.unwrap();
        check("c-spl", &r("c-sp", 1), &v1).unwrap();
        push_to_pr(&repo, &v1);
        pr_pushed("c-spl", &r("c-sp", 1), &v1, Some("https://github.com/o/app/pull/42"), false).unwrap();

        revise(&r("c-sp", 1), "split the docs into a change of their own").unwrap();
        let again = submit("c-sp", &stands("the docs went to 1/2; this part is right as it is")).unwrap();
        assert!(again.unchanged && again.version == 1 && again.back_in_review);
        let c = change("c-sp", 1);
        assert_eq!((c.state, c.whose_move()), (ChangeState::Review, Move::You));
        assert_eq!(c.timeline.last().unwrap().what, "v1: stands as it is — the docs went to 1/2; this part is right as it is");

        approve(&[seen(r("c-sp", 1))], None, None).unwrap();
        claim("c-spl", &r("c-sp", 1)).unwrap();
        pr_pushed("c-spl", &r("c-sp", 1), &v1, None, false).unwrap();
        relay("c-spb", &r("c-sp", 1), "a reviewer (sam)", "call it louder, please").unwrap();
        let refused = submit("c-sp", &stands("it is loud enough")).unwrap_err().message;
        assert!(refused.contains("`otto state change reply`"), "a reviewer's ask is still answered on the pull request: {refused}");
    }

    #[test]
    fn the_list_puts_your_move_first_and_says_what_overlaps() {
        let _h = TempHome::new();
        test_init("c-l1", "a goal").unwrap();
        test_init("c-l2", "another goal").unwrap();
        let repo = repo();
        submit("c-l1", &submit_fix(&repo, "first")).unwrap();
        sh(&repo.main, &["worktree", "add", "--quiet", "-b", "fix2", repo.main.parent().unwrap().join("wt2").to_str().unwrap()]);
        let wt2 = repo.main.parent().unwrap().join("wt2");
        std::fs::write(wt2.join("a.txt"), "ONE\ntwo\nthree\n").unwrap();
        sh(&wt2, &["commit", "--quiet", "-am", "shout one"]);
        submit("c-l2", &Submit { branch: "fix2", ..submit_fix(&repo, "second") }).unwrap();
        let view = list(false).unwrap();
        assert_eq!(view.yours, 2);
        assert_eq!(view.changes.len(), 2);
        assert!(view.changes.iter().all(|l| l.overlaps.len() == 1), "both touch a.txt: {:?}", view.changes.iter().map(|l| &l.overlaps).collect::<Vec<_>>());
        assert_eq!(yours(), 2);
        let detail = read(&ChangeRef::parse("c-l1/1").unwrap(), None).unwrap();
        assert!(detail.patch.unwrap().contains("+TWO") && detail.summary.contains("Shouts"));
    }
}

/// The journal events the changes app writes. They are otto's own (`apps::OTTO_EVENTS` names them)
/// and read and write exactly as they did as variants of the kernel's `event::Event`, which
/// carries them untagged through `apps::AppEvent`: the tag is still `"event"`, the names the same.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum ChangesEvent {
    /// A wake submitted a version of a change — code on a branch, to be reviewed and landed (`changes`).
    ChangeSubmitted {
        change: u32,
        version: u32,
        title: String,
        sha: String,
        branch: String,
    },
    /// A change moved on: approved, sent back, dropped, landed, cleaned up. `by` is `person`,
    /// `author`, or the lander's run id; `what` says it in words, as the change's timeline does.
    ChangeMoved {
        change: u32,
        state: crate::apps::changes::ChangeState,
        by: String,
        what: String,
    },
    /// This run filed a witness's report on a version of a change, usually another run's (`witness`).
    ChangeWitnessed {
        /// `<run>/<number>`.
        of: String,
        version: u32,
        sha: String,
    },
}

impl ChangesEvent {
    /// Every event name this enum writes; a test in `doc_examples` keeps it in step.
    pub const NAMES: &[&str] = &["change-submitted", "change-moved", "change-witnessed"];
}
