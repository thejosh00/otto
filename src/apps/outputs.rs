//! Outputs: what a run made that a person would want to find again — a day's report, a design
//! document as it evolves, an explanation and the reply drafted for it, the tickets it filed.
//!
//! A message is a notification: it waits in the inbox until the person is done with it, and then it
//! is gone from view. That was the only home a run's work had, so last Tuesday's report lived in the
//! inbox's done pile and a design document reviewed twice was two unrelated messages. An output is
//! the work itself, kept: published with `otto state publish`, listed on the run's page under "Its
//! work", and pointed at by a message (`--output`) when the person should be told it is there.
//!
//! One model covers every shape of work, so nobody declares an agent's type:
//!
//! - an output has a **key**, which says what it is. Publishing a new key adds a thing — a daily
//!   report is a new key each day. Publishing a key again adds a **version** of the same thing — a
//!   design revised after review is `design` v2.
//! - a run may declare its **stages** (`otto state stages`), and tag each output with one — research,
//!   design, plan — for work that moves through steps.
//! - an output may carry a **draft** (text for the person to send on) and a **state** (waiting on
//!   them, done, or not needed) — one per question in a channel, each with its reply.
//! - a version over a page may carry a **summary**, and the page opens on that, with the whole a
//!   click away: a person reads the finding, and the document only when they want the rest.
//!
//! - one output, keyed `status`, is the run's **status**: where the work stands, for the person,
//!   rewritten as it moves and kept apart from the rest so the page can pin it. Every version is
//!   kept like any output's. It is a document about the whole run, so it has no link, draft, about,
//!   stage or state.
//!
//! The page picks its layout from which of those are present. A question can be **about** a version
//! (`open-gate --about design`), and the answer is kept on that version as its review.
//!
//! On disk: `outputs/index.json` is everything but the content; `outputs/<key>/v<n>.<ext>` is each
//! version's text, verbatim, and `outputs/<key>/v<n>.summary.md` its summary. Work that lives elsewhere — a ticket, a merged PR — is a version with a
//! `link` instead of a file. `artifacts/` stays the run's scratch space: an output is published from
//! there on purpose, so the page shows the work and not the workings.

use crate::clock::Timestamp;
use crate::error::OttoError;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Outputs as an app (`crate::app`). It asks for the `outputs` harness module once the run has
/// published something or set its stages; flags a wake that said something new and left the
/// status as it was; and owns a gate's `--about`, keeping the answer on that version as its review.
/// Surfaces (`otto outputs`, the web page) and `otto state publish|stages|output-state` reach the
/// rest by `crate::apps::outputs::`.
pub struct Outputs;

impl crate::app::App for Outputs {
    fn name(&self) -> &'static str {
        "outputs"
    }

    fn modules(&self, _state: &crate::state::RunState, seen: &crate::wake::select::Seen) -> Vec<&'static str> {
        let ever = seen.journal.iter().any(|v| matches!(v.get("event").and_then(serde_json::Value::as_str), Some("output-published" | "stages-set")));
        if ever { vec!["outputs"] } else { Vec::new() }
    }

    fn wake_completed(&self, _id: &str, run_dir: &Path, state: &mut crate::state::RunState, n: u32) -> Vec<String> {
        if n == 0 || state.status.is_terminal() {
            return Vec::new();
        }
        let Some(flag) = status_not_updated(run_dir, n) else { return Vec::new() };
        // Inside the run's transaction, as the kernel's own records are; a journal that can't be
        // written is the kernel's to hear about when it records `wake-complete` next.
        let _ = crate::event::record(run_dir, &flag.clone().into());
        match flag {
            OutputsEvent::StatusNotUpdated { said, .. } => vec![format!(
                "status not updated — the wake said something new ({}) and left the status as it was",
                said.join(", ")
            )],
            _ => Vec::new(),
        }
    }

    fn resolve_about(&self, run_dir: &Path, about: &str) -> Option<Result<String, OttoError>> {
        // Every `--about` is an output's: this app claims them all, so its own errors (no such
        // key, no such version) are what a person sees, word for word as before.
        Some(resolve_about(run_dir, about))
    }

    fn gate_answered(&self, run_dir: &Path, gate: &crate::state::Gate, answer: &str, at: Timestamp) {
        if let Some(about) = &gate.about {
            // Best effort: an unreadable outputs index must not stop a person answering.
            let _ = record_review(run_dir, about, &gate.id, answer, at);
        }
    }
}

pub const OUTPUTS_DIR: &str = "outputs";
pub const INDEX_FILE: &str = "outputs/index.json";
/// A title is a line in a list.
pub const TITLE_MAX_CHARS: usize = 120;
/// A key names a folder, and is typed back: `2026-10-16-refund-policy-qa`, `design`.
pub const KEY_MAX_CHARS: usize = 80;
/// A version is a document a person reads, not a data dump.
pub const FILE_MAX_BYTES: usize = 512 * 1024;
/// A draft is a reply someone will paste.
pub const DRAFT_MAX_BYTES: usize = 8 * 1024;
/// A page, in words. A document longer than this comes with a summary, and a summary is no longer.
pub const PAGE_WORDS: u32 = 500;
pub const ABOUT_MAX_CHARS: usize = 400;
pub const STAGES_MAX: usize = 12;
pub const STAGE_MAX_CHARS: usize = 40;
/// The key of the run's status (`otto state publish --status`).
pub const STATUS_KEY: &str = "status";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Index {
    /// The steps the work moves through, in order, when it declared them (`otto state stages`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<String>,
    /// In the order first published.
    #[serde(default)]
    pub outputs: Vec<Output>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Output {
    pub key: String,
    /// The latest version's title.
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// What it responds to — a thread, a ticket — usually a link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<OutputState>,
    /// Why it is in that state, in a few words: "Sam answered it in the thread".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_note: Option<String>,
    /// `person` or `wake`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_at: Option<Timestamp>,
    pub versions: Vec<Version>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub n: u32,
    pub at: Timestamp,
    /// The wake that published it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<u32>,
    /// Its text, relative to the run directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Or where it lives, for work kept elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Text for the person to send on, verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<u32>,
    /// Its summary, relative to the run directory: what a person reads first, for a document over a
    /// page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// What the person answered to a question about this version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviews: Vec<Review>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub at: Timestamp,
    pub gate: String,
    pub answer: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
#[clap(rename_all = "kebab-case")]
pub enum OutputState {
    /// It waits on the person: a draft to send, something to act on
    Waiting,
    /// The person has dealt with it — sent the draft, acted on it
    Done,
    /// Not needed any more — someone else answered, it was overtaken
    Dropped,
}

impl OutputState {
    pub fn as_str(self) -> &'static str {
        match self {
            OutputState::Waiting => "waiting",
            OutputState::Done => "done",
            OutputState::Dropped => "dropped",
        }
    }
}

impl Output {
    pub fn latest(&self) -> &Version {
        self.versions.last().expect("an output has at least one version")
    }

    pub fn version(&self, n: u32) -> Option<&Version> {
        self.versions.iter().find(|v| v.n == n)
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

/// For views: an unreadable index shows as no outputs rather than failing the whole page.
pub fn index_or_empty(run_dir: &Path) -> Index {
    read_index(run_dir).unwrap_or_default()
}

fn write_index(run_dir: &Path, index: &Index) -> Result<(), OttoError> {
    std::fs::create_dir_all(run_dir.join(OUTPUTS_DIR))?;
    crate::state::write_atomic(&run_dir.join(INDEX_FILE), &(serde_json::to_string_pretty(index)? + "\n"))
}

/// A key as stored: lower case, `[a-z0-9._-]`, starting with a letter or digit. Upper case is
/// folded rather than refused, so `PROJ-4412` works and can't collide with `proj-4412` on a
/// case-insensitive disk.
pub fn normalise_key(key: &str) -> Result<String, OttoError> {
    let key = key.trim().to_lowercase();
    let ok = !key.is_empty()
        && key.chars().count() <= KEY_MAX_CHARS
        && key.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !key.contains("..");
    if ok {
        Ok(key)
    } else {
        Err(OttoError::usage(format!(
            "--key {key:?}: say what it is in letters, digits, '-', '_' or '.', starting with a letter or digit, \
             at most {KEY_MAX_CHARS} characters — `design`, `2026-10-16-refund-policy-qa`"
        )))
    }
}

fn check_title(title: &str) -> Result<String, OttoError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(OttoError::usage("an output needs a title — what it is, in a few words, for a list"));
    }
    if title.contains('\n') {
        return Err(OttoError::usage("an output's title is one line"));
    }
    if title.chars().count() > TITLE_MAX_CHARS {
        return Err(OttoError::usage(format!(
            "an output's title is at most {TITLE_MAX_CHARS} characters (this one is {})",
            title.chars().count()
        )));
    }
    Ok(title.to_string())
}

fn check_link(link: &str) -> Result<String, OttoError> {
    let link = link.trim();
    if (link.starts_with("https://") || link.starts_with("http://")) && !link.contains(char::is_whitespace) {
        Ok(link.to_string())
    } else {
        Err(OttoError::usage(format!("--link {link:?}: an http(s) address")))
    }
}

/// `stage` as the run declared it, matched without regard to case.
fn find_stage(index: &Index, stage: &str) -> Result<String, OttoError> {
    if index.stages.is_empty() {
        return Err(OttoError::usage(
            "--stage: this run has declared no stages — `otto state stages <id> <first> <second> …` first",
        ));
    }
    index.stages.iter().find(|s| s.eq_ignore_ascii_case(stage.trim())).cloned().ok_or_else(|| {
        OttoError::usage(format!("--stage {stage:?} is not one of this run's stages: {}", index.stages.join(", ")))
    })
}

pub(crate) fn words(text: &str) -> u32 {
    text.split_whitespace().count().min(u32::MAX as usize) as u32
}

/// A summary is at most a page, and shorter than the `of` words it summarises.
pub(crate) fn check_summary(summary: &str, of: u32) -> Result<(), OttoError> {
    let n = words(summary);
    if n > PAGE_WORDS {
        return Err(OttoError::usage(format!("a summary is at most a page, {PAGE_WORDS} words (this one is {n})")));
    }
    if n >= of {
        return Err(OttoError::usage(format!("a summary is shorter than what it summarises (this one is {n} words, the file {of})")));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Publishing
// ---------------------------------------------------------------------------

/// What a wake hands `publish`, already read from wherever the CLI found it.
#[derive(Default)]
pub struct Publish<'a> {
    pub key: &'a str,
    pub title: &'a str,
    /// The text of this version, and the extension to keep it under (`md`, `txt`, `csv`).
    pub text: Option<(&'a str, &'a str)>,
    pub link: Option<&'a str>,
    pub stage: Option<&'a str>,
    pub about: Option<&'a str>,
    pub draft: Option<&'a str>,
    /// A summary of the text, for a document over a page.
    pub summary: Option<&'a str>,
    pub state: Option<OutputState>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Published {
    pub key: String,
    pub version: u32,
    /// Where the text went, relative to the run directory, when there is text.
    pub file: Option<String>,
    /// Nothing differed from the latest version, so no new version was made.
    pub unchanged: bool,
    /// How long the text is, when there is text.
    pub words: Option<u32>,
    /// Where its summary is, when it has one.
    pub summary: Option<String>,
    /// The text was unchanged and the summary was not: it is kept on the latest version.
    pub summary_added: bool,
    /// That summary took the place of one the version already had, rather than being its first.
    pub summary_replaced: bool,
}

/// Publish a version of `key`: a new output when the key is new, its next version otherwise. A
/// version identical to the latest — same text, link and draft — is not a new version: a wake
/// that republishes what it already published changes nothing, except to give it a summary.
pub fn publish(run_id: &str, p: &Publish) -> Result<Published, OttoError> {
    let key = normalise_key(p.key)?;
    let title = check_title(p.title)?;
    let link = p.link.map(check_link).transpose()?;
    let text = match p.text {
        Some((text, ext)) => {
            let text = text.trim_end();
            if text.trim().is_empty() {
                return Err(OttoError::usage("the file is empty — an output is something a person reads"));
            }
            if text.len() > FILE_MAX_BYTES {
                return Err(OttoError::usage(format!(
                    "an output is at most {FILE_MAX_BYTES} bytes (this one is {}) — publish the part a person reads",
                    text.len()
                )));
            }
            let ext = ext.trim_start_matches('.').to_lowercase();
            let ext = if !ext.is_empty() && ext.len() <= 8 && ext.chars().all(|c| c.is_ascii_alphanumeric()) { ext } else { "md".into() };
            Some((text.to_string(), ext))
        }
        None => None,
    };
    if key == STATUS_KEY {
        check_status(p)?;
    }
    if text.is_some() == link.is_some() {
        return Err(OttoError::usage("give the output either a file (--file, --stdin) or a --link, not both and not neither"));
    }
    let draft = p.draft.map(str::trim_end).filter(|d| !d.trim().is_empty()).map(str::to_string);
    if draft.as_ref().is_some_and(|d| d.len() > DRAFT_MAX_BYTES) {
        return Err(OttoError::usage(format!("a draft is at most {DRAFT_MAX_BYTES} bytes")));
    }
    let about = p.about.map(str::trim).filter(|a| !a.is_empty()).map(str::to_string);
    if about.as_ref().is_some_and(|a| a.chars().count() > ABOUT_MAX_CHARS || a.contains('\n')) {
        return Err(OttoError::usage(format!("--about is one line of at most {ABOUT_MAX_CHARS} characters — a link, or what it answers")));
    }
    let text_words = text.as_ref().map(|(t, _)| words(t));
    let summary = match (p.summary.map(str::trim).filter(|s| !s.is_empty()), text_words) {
        (None, _) => None,
        (Some(_), None) => return Err(OttoError::usage("a summary is of a file — work kept at a --link has none")),
        (Some(s), Some(of)) => {
            check_summary(s, of)?;
            Some(s.to_string())
        }
    };

    crate::state::transaction(run_id, |path, state| {
        let mut index = read_index(path)?;
        let stage = p.stage.map(|s| find_stage(&index, s)).transpose()?;
        let at = Timestamp::now();
        let wake = state.wake.as_ref().filter(|w| w.outcome.is_none()).map(|w| w.n);
        let existing = index.outputs.iter().position(|o| o.key == key);

        if let Some(i) = existing {
            let latest = index.outputs[i].latest().clone();
            let same_text = match (&text, &latest.file) {
                (Some((t, _)), Some(file)) => crate::state::links::read_to_string(path.join(file)).is_ok_and(|old| old.trim_end() == t),
                (None, None) => true,
                _ => false,
            };
            let unchanged = same_text && latest.link == link && latest.draft == draft;
            if unchanged {
                // Only the bookkeeping moves: a new title, stage or state needs no new version, and
                // nor does a summary — it is of the text, and the text is the same.
                let summary_added = match &summary {
                    Some(s) => {
                        let same = latest.summary.as_ref().is_some_and(|f| crate::state::links::read_to_string(path.join(f)).is_ok_and(|old| old.trim_end() == s));
                        if !same {
                            write_summary(path, &key, latest.n, s)?;
                        }
                        !same
                    }
                    None => false,
                };
                let summary_replaced = summary_added && latest.summary.is_some();
                let output = &mut index.outputs[i];
                if summary_added {
                    output.versions.last_mut().expect("an output has at least one version").summary = Some(summary_file(&key, latest.n));
                }
                output.title = title.clone();
                if stage.is_some() {
                    output.stage = stage.clone();
                }
                if about.is_some() {
                    output.about = about.clone();
                }
                if let Some(s) = p.state {
                    set_state_on(output, s, None, "wake", at);
                }
                write_index(path, &index)?;
                let summary = index.outputs[i].latest().summary.clone();
                return Ok(Published { key, version: latest.n, file: latest.file, unchanged: true, words: latest.words, summary, summary_added, summary_replaced });
            }
        }

        let n = existing.map(|i| index.outputs[i].latest().n + 1).unwrap_or(1);
        let file = match &text {
            Some((t, ext)) => {
                let rel = format!("{OUTPUTS_DIR}/{key}/v{n}.{ext}");
                std::fs::create_dir_all(path.join(OUTPUTS_DIR).join(&key))?;
                crate::state::write_atomic(&path.join(&rel), &format!("{t}\n"))?;
                Some(rel)
            }
            None => None,
        };
        let summary = match &summary {
            Some(s) => Some(write_summary(path, &key, n, s)?),
            None => None,
        };
        let version = Version {
            n,
            at,
            wake,
            file: file.clone(),
            link: link.clone(),
            draft: draft.clone(),
            words: text_words,
            summary: summary.clone(),
            reviews: Vec::new(),
        };
        let output = match existing {
            Some(i) => {
                let output = &mut index.outputs[i];
                output.title = title.clone();
                output.versions.push(version);
                output
            }
            None => {
                index.outputs.push(Output {
                    key: key.clone(),
                    title: title.clone(),
                    stage: None,
                    about: None,
                    state: None,
                    state_note: None,
                    state_by: None,
                    state_at: None,
                    versions: vec![version],
                });
                index.outputs.last_mut().expect("just pushed")
            }
        };
        if stage.is_some() {
            output.stage = stage.clone();
        }
        if about.is_some() {
            output.about = about;
        }
        // A new draft waits on the person unless the wake says otherwise.
        match p.state {
            Some(s) => set_state_on(output, s, None, "wake", at),
            None if draft.is_some() => set_state_on(output, OutputState::Waiting, None, "wake", at),
            None => {}
        }
        write_index(path, &index)?;
        crate::event::record(
            path,
            &OutputsEvent::OutputPublished { output: key.clone(), version: n, title, stage, file: file.clone(), link }.into(),
        )?;
        Ok(Published { key, version: n, file, unchanged: false, words: text_words, summary, summary_added: false, summary_replaced: false })
    })
}

/// What wake `n` said that is new — another output, a message, a question — when it left the run's
/// status as it was. `None` when the run has no status, the wake republished it, or it said nothing
/// new: a cheap tick never makes a status stale.
pub fn status_not_updated(run_dir: &Path, n: u32) -> Option<OutputsEvent> {
    let index = index_or_empty(run_dir);
    let since = index.outputs.iter().find(|o| o.key == STATUS_KEY)?.latest().wake;
    let journal = read_journal(run_dir);
    let start = journal.iter().rposition(|l| l["event"] == "wake-started" && l["wake"].as_u64() == Some(u64::from(n)))?;
    let mut said = Vec::new();
    for line in &journal[start + 1..] {
        let what = match line["event"].as_str() {
            Some("output-published") if line["output"] == STATUS_KEY => return None,
            Some("output-published") => "an output",
            Some("message-sent") => "a message",
            Some("gate-opened") => "a question",
            _ => continue,
        };
        if !said.contains(&what) {
            said.push(what);
        }
    }
    (!said.is_empty()).then(|| OutputsEvent::StatusNotUpdated { wake: n, since, said: said.into_iter().map(str::to_string).collect() })
}

fn read_journal(run_dir: &Path) -> Vec<serde_json::Value> {
    crate::state::links::read_to_string(run_dir.join("journal.jsonl"))
        .map(|text| text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
        .unwrap_or_default()
}

/// A status says where the whole run stands, in a document the person reads.
fn check_status(p: &Publish) -> Result<(), OttoError> {
    let given: Vec<&str> = [
        ("--link", p.link.is_some()),
        ("--draft", p.draft.is_some()),
        ("--about", p.about.is_some()),
        ("--stage", p.stage.is_some()),
        ("--state", p.state.is_some()),
    ]
    .into_iter()
    .filter_map(|(flag, given)| given.then_some(flag))
    .collect();
    if given.is_empty() {
        Ok(())
    } else {
        Err(OttoError::usage(format!(
            "the status is a document about the whole run, from --file or --stdin: it takes no {}",
            given.join(", ")
        )))
    }
}

fn summary_file(key: &str, n: u32) -> String {
    format!("{OUTPUTS_DIR}/{key}/v{n}.summary.md")
}

/// Keep `text` as the summary of `key`'s version `n`, and say where, relative to the run directory.
fn write_summary(run_dir: &Path, key: &str, n: u32, text: &str) -> Result<String, OttoError> {
    let rel = summary_file(key, n);
    std::fs::create_dir_all(run_dir.join(OUTPUTS_DIR).join(key))?;
    crate::state::write_atomic(&run_dir.join(&rel), &format!("{text}\n"))?;
    Ok(rel)
}

fn set_state_on(output: &mut Output, state: OutputState, note: Option<String>, by: &str, at: Timestamp) {
    output.state = Some(state);
    output.state_note = note;
    output.state_by = Some(by.to_string());
    output.state_at = Some(at);
}

/// Declare the steps the run's work moves through, in order. Every output already tagged with a
/// stage must keep a stage that exists.
pub fn set_stages(run_id: &str, stages: &[String]) -> Result<Vec<String>, OttoError> {
    let stages: Vec<String> = stages.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if stages.is_empty() {
        return Err(OttoError::usage("name at least one stage, in order: research design plan"));
    }
    if stages.len() > STAGES_MAX {
        return Err(OttoError::usage(format!("at most {STAGES_MAX} stages")));
    }
    for (i, s) in stages.iter().enumerate() {
        if s.chars().count() > STAGE_MAX_CHARS || s.contains('\n') {
            return Err(OttoError::usage(format!("a stage is a few words, at most {STAGE_MAX_CHARS} characters: {s:?}")));
        }
        if stages[..i].iter().any(|t| t.eq_ignore_ascii_case(s)) {
            return Err(OttoError::usage(format!("stage {s:?} is named twice")));
        }
    }
    crate::state::transaction(run_id, |path, _state| {
        let mut index = read_index(path)?;
        if let Some(orphan) = index
            .outputs
            .iter()
            .find(|o| o.stage.as_ref().is_some_and(|st| !stages.iter().any(|s| s.eq_ignore_ascii_case(st))))
        {
            return Err(OttoError::conflict(format!(
                "output {} is in stage {:?}, which the new list drops — keep it, or republish that output in another stage first",
                orphan.key,
                orphan.stage.as_deref().unwrap_or("")
            )));
        }
        // Outputs keep the stage's spelling as now declared.
        for output in &mut index.outputs {
            if let Some(st) = output.stage.as_mut() {
                if let Some(s) = stages.iter().find(|s| s.eq_ignore_ascii_case(st)) {
                    *st = s.clone();
                }
            }
        }
        index.stages = stages.clone();
        write_index(path, &index)?;
        crate::event::record(path, &OutputsEvent::StagesSet { stages: stages.clone() }.into())?;
        Ok(stages.clone())
    })
}

/// Mark an output waiting, done or not needed — by the person ("I sent it") or by a wake (someone
/// else answered the question its draft was for).
pub fn set_state(run_id: &str, key: &str, state: OutputState, note: Option<&str>, by: &str) -> Result<Output, OttoError> {
    let key = normalise_key(key)?;
    if key == STATUS_KEY {
        return Err(OttoError::usage("the status waits on nobody: it has no state — what waits on the person goes in its own output"));
    }
    let note = note.map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
    crate::state::transaction(run_id, |path, run| {
        let mut index = read_index(path)?;
        let output = index
            .outputs
            .iter_mut()
            .find(|o| o.key == key)
            .ok_or_else(|| OttoError::not_found(format!("{} has no output {key}", run.label())))?;
        set_state_on(output, state, note.clone(), by, Timestamp::now());
        let out = output.clone();
        write_index(path, &index)?;
        crate::event::record(path, &OutputsEvent::OutputState { output: key.clone(), state, by: by.to_string(), note }.into())?;
        Ok(out)
    })
}

// ---------------------------------------------------------------------------
// Questions about a version, and notes about one
// ---------------------------------------------------------------------------

/// `design` or `design@2` → `design@2`, checked against what exists: a question is about the
/// version that was current when it was asked, even after a later one lands.
pub fn resolve_about(run_dir: &Path, about: &str) -> Result<String, OttoError> {
    let (key, n) = match about.trim().split_once('@') {
        Some((key, n)) => (key, Some(n.trim_start_matches('v').parse::<u32>().map_err(|_| OttoError::usage(format!("--about {about:?}: key@version, like design@2")))?)),
        None => (about.trim(), None),
    };
    let key = normalise_key(key)?;
    let index = read_index(run_dir)?;
    let output = index
        .outputs
        .iter()
        .find(|o| o.key == key)
        .ok_or_else(|| OttoError::usage(format!("--about {key}: no output has that key — publish it first")))?;
    let n = match n {
        Some(n) => output.version(n).map(|v| v.n).ok_or_else(|| OttoError::usage(format!("--about: {key} has no version {n}")))?,
        None => output.latest().n,
    };
    Ok(format!("{key}@{n}"))
}

fn split_about(about: &str) -> Option<(&str, u32)> {
    let (key, n) = about.split_once('@')?;
    Some((key, n.parse().ok()?))
}

/// Keep the person's answer on the version the question was about. Called with the run's lock
/// held, from closing the gate; a missing output is no reason to fail the answer, so it is skipped.
pub fn record_review(run_dir: &Path, about: &str, gate: &str, answer: &str, at: Timestamp) -> Result<(), OttoError> {
    let Some((key, n)) = split_about(about) else { return Ok(()) };
    let mut index = read_index(run_dir)?;
    let Some(version) = index.outputs.iter_mut().find(|o| o.key == key).and_then(|o| o.versions.iter_mut().find(|v| v.n == n)) else {
        return Ok(());
    };
    version.reviews.push(Review { at, gate: gate.to_string(), answer: answer.to_string() });
    write_index(run_dir, &index)
}

/// The opening line a note about an output had before plan v3 2.6 put it in the note's `about`.
/// New notes don't write it; readers still tell an older note by it.
pub const NOTE_ABOUT_PREFIX: &str = "About output ";

/// A note's text when it is about `key@n`: the person's words.
#[cfg(test)]
pub fn note_text(run_dir: &Path, about: &str, text: &str) -> Result<String, OttoError> {
    note_text_about(run_dir, about, text).map(|(text, _)| text)
}

/// `note_text`, and the `about` for the note's `run.json` entry: `{kind: output, ref: key, version: n}`.
pub fn note_text_about(run_dir: &Path, about: &str, text: &str) -> Result<(String, crate::state::NoteAbout), OttoError> {
    let about = resolve_about(run_dir, about)?;
    let (key, n) = split_about(&about).expect("resolve_about returns key@n");
    let title = read_index(run_dir)?.outputs.into_iter().find(|o| o.key == key).map(|o| o.title).unwrap_or_default();
    let title = Some(title).filter(|t| !t.trim().is_empty());
    let what = crate::state::NoteAbout { kind: crate::state::NoteAboutKind::Output, reference: key.to_string(), version: Some(n), event: None, title };
    // Which output, its version and title are the note's `about`, rendered as its header: the text is
    // the person's words alone (plan v3, 2.6).
    Ok((text.trim().to_string(), what))
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// One output, as a list shows it: everything but the text.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputLine {
    #[serde(flatten)]
    pub output: Output,
    pub first_at: Timestamp,
    pub latest_at: Timestamp,
    /// The open question is about one of its versions.
    pub asking: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageView {
    pub name: String,
    /// `done`, `current`, `stopped` (where a stopped or failed run stopped) or `later`.
    pub status: &'static str,
    pub outputs: usize,
}

/// A run's work as its page shows it.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputsView {
    pub stages: Vec<StageView>,
    /// The run's status, when it has published one; never in `outputs`.
    pub status: Option<OutputLine>,
    /// A wake since the status's latest version said something new and left it as it was. Never
    /// for a run that has ended: its status is the last word.
    pub status_stale: bool,
    /// Newest change first.
    pub outputs: Vec<OutputLine>,
}

/// The run's outputs, newest change first, and where its stages stand: the current stage is the
/// one the open question is about, else the one the latest output was published in.
pub fn view(run_dir: &Path, state: &crate::state::RunState) -> OutputsView {
    let index = index_or_empty(run_dir);
    let asking_key = state.gate.as_ref().and_then(|g| g.about.as_deref()).and_then(split_about).map(|(k, _)| k.to_string());
    let mut outputs: Vec<(usize, OutputLine)> = index
        .outputs
        .iter()
        .filter(|o| !o.versions.is_empty())
        .map(|o| OutputLine {
            first_at: o.versions[0].at,
            latest_at: o.latest().at,
            asking: asking_key.as_deref() == Some(o.key.as_str()),
            output: o.clone(),
        })
        .enumerate()
        .collect();
    // Newest change first; within one second, the one published later.
    outputs.sort_by(|(i, a), (j, b)| b.latest_at.cmp(&a.latest_at).then(j.cmp(i)));
    let (status, outputs): (Vec<OutputLine>, Vec<OutputLine>) =
        outputs.into_iter().map(|(_, o)| o).partition(|o| o.output.key == STATUS_KEY);
    let status = status.into_iter().next();
    let status_stale = !state.status.is_terminal()
        && status.as_ref().is_some_and(|s| {
            let since = s.output.latest().wake.unwrap_or(0);
            read_journal(run_dir).iter().any(|l| {
                l["event"] == "status-not-updated" && l["wake"].as_u64().is_some_and(|w| w > u64::from(since))
            })
        });
    let current_stage = asking_key
        .as_deref()
        .and_then(|k| outputs.iter().find(|o| o.output.key == k))
        .and_then(|o| o.output.stage.clone())
        .or_else(|| outputs.iter().find_map(|o| o.output.stage.clone()));
    let current = current_stage.and_then(|s| index.stages.iter().position(|t| *t == s)).unwrap_or(0);
    // A finished run's stage is done, not "now"; a stopped or failed one's is where it stopped.
    let ended = state.status.is_terminal().then_some(if state.status == crate::state::Status::Done { "done" } else { "stopped" });
    let stages = index
        .stages
        .iter()
        .enumerate()
        .map(|(i, name)| StageView {
            name: name.clone(),
            status: match i.cmp(&current) {
                std::cmp::Ordering::Less => "done",
                std::cmp::Ordering::Equal if ended.is_some() => ended.unwrap_or("done"),
                std::cmp::Ordering::Equal => "current",
                std::cmp::Ordering::Greater => "later",
            },
            outputs: outputs.iter().filter(|o| o.output.stage.as_deref() == Some(name)).count(),
        })
        .collect();
    OutputsView { stages, status, status_stale, outputs }
}

/// One version of one output, with its text.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionView {
    pub output: Output,
    pub version: Version,
    /// `None` for a link, or a file gone missing.
    pub text: Option<String>,
    /// Its summary, when it has one.
    pub summary: Option<String>,
}

/// `key`'s version `n`, or its latest.
pub fn read(run_id: &str, key: &str, n: Option<u32>) -> Result<VersionView, OttoError> {
    let state = crate::state::read_run(run_id)?;
    let dir = crate::paths::run_dir(&state.id)?;
    let key = normalise_key(key)?;
    let output = read_index(&dir)?
        .outputs
        .into_iter()
        .find(|o| o.key == key)
        .ok_or_else(|| OttoError::not_found(format!("{} has no output {key}", state.label())))?;
    let version = match n {
        Some(n) => output.version(n).cloned().ok_or_else(|| OttoError::not_found(format!("{key} has no version {n}")))?,
        None => output.latest().clone(),
    };
    let text = version.file.as_ref().and_then(|f| crate::state::links::read_to_string(dir.join(f)).ok());
    let summary = version.summary.as_ref().and_then(|f| crate::state::links::read_to_string(dir.join(f)).ok());
    Ok(VersionView { output, version, text, summary })
}

/// What a message points at, as the inbox shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputRef {
    pub key: String,
    pub version: u32,
    pub title: String,
    pub at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<OutputState>,
    pub versions: u32,
}

pub fn reference(run_dir: &Path, about: &str) -> Option<OutputRef> {
    let (key, n) = split_about(about)?;
    let output = read_index(run_dir).ok()?.outputs.into_iter().find(|o| o.key == key)?;
    let version = output.version(n)?.clone();
    Some(OutputRef {
        key: output.key.clone(),
        version: n,
        title: output.title.clone(),
        at: version.at,
        words: version.words,
        link: version.link,
        draft: version.draft,
        state: output.state,
        versions: output.latest().n,
    })
}


/// The journal events the outputs app writes. They are otto's own (`apps::OTTO_EVENTS` names them)
/// and read and write exactly as they did as variants of the kernel's `event::Event`, which
/// carries them untagged through `apps::AppEvent`: the tag is still `"event"`, the names the same.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum OutputsEvent {
    /// A wake published a version of an output (`otto state publish`): its first, when `version`
    /// is 1. See `outputs`.
    OutputPublished {
        output: String,
        version: u32,
        title: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
        /// Where its text is, relative to the run directory — or `link`, for work kept elsewhere.
        #[serde(skip_serializing_if = "Option::is_none")]
        file: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        link: Option<String>,
    },
    /// An output was marked waiting, done or dropped — by the `person` ("I sent it") or a `wake`.
    OutputState {
        output: String,
        state: crate::apps::outputs::OutputState,
        by: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A wake declared the steps its work moves through (`otto state stages`).
    StagesSet {
        stages: Vec<String>,
    },
    /// Wake `wake` said something new — what `said` names — and left the run's status as it was,
    /// published by wake `since` (`outputs::status_not_updated`). Flagged, not refused.
    StatusNotUpdated {
        wake: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<u32>,
        said: Vec<String>,
    },
}

impl OutputsEvent {
    /// Every event name this enum writes; a test in `doc_examples` keeps it in step.
    pub const NAMES: &[&str] = &["output-published", "output-state", "stages-set", "status-not-updated"];
}

// `otto state publish, stages, output-state`: the wake's side of this app, moved out of the kernel's `state::commands`.

#[derive(clap::Args, Debug)]
pub struct PublishArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// What it is, for good: a new key is a new output (a report a day: `2026-10-16-refund-policy-qa`);
    /// the same key again is the next version of it (`design`)
    #[arg(long, required_unless_present = "status")]
    pub key: Option<String>,
    /// It is the run's status: where the work stands, for the person, pinned to the run's page. The
    /// same as `--key status`; every publish is its next version
    #[arg(long, conflicts_with_all = ["key", "link", "stage", "about", "draft", "draft_file", "state"])]
    pub status: bool,
    /// What it is in a few words, for a list: "refund-policy-qa: a stale index, not the model"
    #[arg(long, required = true)]
    pub title: String,
    /// The text of this version — a path, or one relative to the run directory (artifacts/design.md)
    #[arg(long, value_name = "PATH")]
    pub file: Option<String>,
    /// Read the text from stdin
    #[arg(long)]
    pub stdin: bool,
    /// Or where the work lives, for work kept elsewhere: a ticket, a PR, a page
    #[arg(long, value_name = "URL")]
    pub link: Option<String>,
    /// Which of the run's declared stages it belongs to (`otto state stages`)
    #[arg(long)]
    pub stage: Option<String>,
    /// What it responds to, usually a link: the thread a question was asked in, the ticket
    #[arg(long)]
    pub about: Option<String>,
    /// Text for the person to send on, verbatim — a reply to the question it is about
    #[arg(long, conflicts_with = "draft_file")]
    pub draft: Option<String>,
    /// Read the draft from this file
    #[arg(long = "draft-file", value_name = "PATH")]
    pub draft_file: Option<String>,
    /// A summary of the file, for a document over a page (500 words): the page opens on it, with
    /// the whole a click away. The same file again with a summary adds it to that version
    #[arg(long = "summary-file", value_name = "PATH")]
    pub summary_file: Option<String>,
    /// Whether it waits on the person; an output with a draft waits until they deal with it
    #[arg(long, value_enum)]
    pub state: Option<OutputState>,
}

/// A wake keeps something it made where the person can find it again: the run's page lists it
/// under "Its work", every version of it.
pub fn publish_command(args: PublishArgs) -> Result<(), crate::error::OttoError> {
    let id = crate::paths::resolve_run_id(&args.id)?;
    // A wake runs in its working directory, and its artifacts are in the run directory: either is
    // where a relative path can mean.
    let read_text = |file: &str| -> Result<String, crate::error::OttoError> {
        let given = std::path::Path::new(file);
        let run_dir = crate::paths::run_dir(&id)?;
        let found = if given.is_file() { given.to_path_buf() } else { run_dir.join(given) };
        // Shown to the person, so a link is followed, and only to somewhere the run already has.
        let linked = found.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink())
            || crate::state::links::link_in_run_dir(&found).is_some();
        if linked && !crate::state::links::in_reach(&run_dir, &crate::state::read_state(&run_dir)?, &found) {
            return Err(crate::error::OttoError::usage(format!(
                "cannot publish {file}: it is a link that leads outside the run directory, the run's workdir and the \
                 repos it may write — copy the file in instead"
            )));
        }
        let bytes = std::fs::read(&found).map_err(|e| crate::error::OttoError::usage(format!("cannot read {file}: {e}")))?;
        String::from_utf8(bytes)
            .map_err(|_| crate::error::OttoError::usage(format!("{file} is not text — publish text a person reads, or --link to where the file lives")))
    };
    let text = match (&args.file, args.stdin) {
        (Some(_), true) => return Err(crate::error::OttoError::usage("give --file or --stdin, not both")),
        (Some(file), false) => {
            let ext = std::path::Path::new(file).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
            Some((read_text(file)?, ext))
        }
        (None, true) => {
            let mut buf = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
            Some((buf, "md".to_string()))
        }
        (None, false) => None,
    };
    let draft = match (&args.draft, &args.draft_file) {
        (Some(text), _) => Some(text.clone()),
        (None, Some(path)) => {
            Some(std::fs::read_to_string(path).map_err(|e| crate::error::OttoError::usage(format!("cannot read {path}: {e}")))?)
        }
        (None, None) => None,
    };
    let summary = args.summary_file.as_deref().map(read_text).transpose()?;
    let out = publish(
        &id,
        &Publish {
            key: if args.status { STATUS_KEY } else { args.key.as_deref().unwrap_or_default() },
            title: &args.title,
            text: text.as_ref().map(|(t, e)| (t.as_str(), e.as_str())),
            link: args.link.as_deref(),
            stage: args.stage.as_deref(),
            about: args.about.as_deref(),
            draft: draft.as_deref(),
            summary: summary.as_deref(),
            state: args.state,
        },
    )?;
    if out.summary_added {
        let what = if out.summary_replaced { "summary replaced with this one" } else { "summary added" };
        println!("{}@{}: {what} — the text is the same, so no new version", out.key, out.version);
    } else if out.unchanged {
        println!("{}@{} unchanged — the same as its latest version, so no new one", out.key, out.version);
    } else {
        println!("{}@{}", out.key, out.version);
    }
    match (out.words, &out.summary) {
        (Some(words), None) if words > PAGE_WORDS => println!(
            "It is {words} words, over a page, and has no summary: write one a person can read in a minute, and publish \
             the same file again with --summary-file. The page opens on the summary."
        ),
        _ => {}
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct StagesArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The steps the work moves through, in order: Research Design Plan
    #[arg(required = true, num_args = 1..)]
    pub stages: Vec<String>,
}

/// Declare the stages a run's work moves through; its page shows them as a track.
pub fn stages(args: StagesArgs) -> Result<(), crate::error::OttoError> {
    let id = crate::paths::resolve_run_id(&args.id)?;
    let stages = set_stages(&id, &args.stages)?;
    println!("{}", stages.join(" → "));
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct OutputStateArgs {
    /// The run: its number or name (a unique prefix of the name will do)
    pub id: String,
    /// The output's key
    pub key: String,
    /// waiting, done, or dropped (not needed any more)
    #[arg(value_enum)]
    pub state: OutputState,
    /// Why, in a few words: "Sam answered it in the thread"
    #[arg(long)]
    pub note: Option<String>,
}

/// A wake says an output no longer waits on the person — someone else answered the question its
/// draft was for — or waits again.
pub fn output_state(args: OutputStateArgs) -> Result<(), crate::error::OttoError> {
    let id = crate::paths::resolve_run_id(&args.id)?;
    let out = set_state(&id, &args.key, args.state, args.note.as_deref(), "wake")?;
    println!("{} {}", out.key, args.state.as_str());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::test_support::TempHome;
    use crate::state::commands::test_init;

    fn doc<'a>(key: &'a str, title: &'a str, text: &'a str) -> Publish<'a> {
        Publish { key, title, text: Some((text, "md")), ..Default::default() }
    }

    fn journal(id: &str) -> String {
        std::fs::read_to_string(crate::paths::run_dir(id).unwrap().join("journal.jsonl")).unwrap()
    }

    #[test]
    fn a_new_key_is_a_new_output_and_the_same_key_a_new_version() {
        let _h = TempHome::new();
        test_init("o-ver", "a goal").unwrap();
        let first = publish("o-ver", &doc("2026-10-16-refund-policy-qa", "refund-policy-qa: a stale index", "It isn't the model.")).unwrap();
        assert_eq!((first.version, first.unchanged), (1, false));
        assert_eq!(first.file.as_deref(), Some("outputs/2026-10-16-refund-policy-qa/v1.md"));
        publish("o-ver", &doc("2026-10-15-tool-call-json", "tool-call-json: the grader", "The grader is wrong.")).unwrap();

        let dir = crate::paths::run_dir("o-ver").unwrap();
        assert_eq!(read_index(&dir).unwrap().outputs.len(), 2, "a key a day is a series");

        let again = publish("o-ver", &doc("2026-10-16-refund-policy-qa", "refund-policy-qa: a stale index", "It isn't the model.")).unwrap();
        assert!(again.unchanged, "the same text again is not a new version");
        let v2 = publish("o-ver", &doc("2026-10-16-refund-policy-qa", "refund-policy-qa: a stale index, fixed", "It isn't the model.\n\nFixed now.")).unwrap();
        assert_eq!(v2.version, 2);
        let out = read("o-ver", "2026-10-16-REFUND-policy-qa", None).unwrap();
        assert_eq!(out.output.title, "refund-policy-qa: a stale index, fixed", "the latest title, and the key is case-blind");
        assert_eq!(out.text.as_deref(), Some("It isn't the model.\n\nFixed now.\n"));
        assert_eq!(read("o-ver", "2026-10-16-refund-policy-qa", Some(1)).unwrap().text.as_deref(), Some("It isn't the model.\n"));
        let j = journal("o-ver");
        assert_eq!(j.matches("\"output-published\"").count(), 3, "the unchanged publish is not journaled: {j}");
    }

    #[test]
    fn bad_outputs_are_refused_whole() {
        let _h = TempHome::new();
        test_init("o-bad", "a goal").unwrap();
        for key in ["", "../x", "-lead", "has space", &"k".repeat(KEY_MAX_CHARS + 1)] {
            assert!(publish("o-bad", &doc(key, "t", "x")).is_err(), "{key:?}");
        }
        assert!(publish("o-bad", &doc("k", "", "x")).is_err());
        assert!(publish("o-bad", &doc("k", "a\nb", "x")).is_err());
        assert!(publish("o-bad", &doc("k", "t", "  \n")).is_err());
        assert!(publish("o-bad", &Publish { key: "k", title: "t", ..Default::default() }).is_err(), "neither file nor link");
        let both = Publish { link: Some("https://x"), ..doc("k", "t", "x") };
        assert!(publish("o-bad", &both).is_err());
        let not_a_link = Publish { key: "k", title: "t", link: Some("PROJ-1"), ..Default::default() };
        assert!(publish("o-bad", &not_a_link).is_err());
        let stage = Publish { stage: Some("design"), ..doc("k", "t", "x") };
        assert!(publish("o-bad", &stage).unwrap_err().to_string().contains("otto state stages"), "no stages declared");
        assert!(read_index(&crate::paths::run_dir("o-bad").unwrap()).unwrap().outputs.is_empty(), "nothing half-made");
    }

    #[test]
    fn a_document_over_a_page_carries_its_summary() {
        let _h = TempHome::new();
        test_init("o-sum", "a goal").unwrap();
        let long = "The tiers hold. ".repeat(200);
        let with = |summary| Publish { summary: Some(summary), ..doc("design", "Design: tiers", &long) };
        let first = publish("o-sum", &with("Three tiers, set per key.")).unwrap();
        assert_eq!((first.words, first.summary.as_deref()), (Some(600), Some("outputs/design/v1.summary.md")));
        assert_eq!(read("o-sum", "design", None).unwrap().summary.as_deref(), Some("Three tiers, set per key.\n"));

        let again = publish("o-sum", &with("Three tiers, set per key, and why.")).unwrap();
        assert!(again.unchanged && again.summary_added, "a better summary of the same text is not a new version");
        assert!(again.summary_replaced, "and the reply says it took the place of the one before");
        assert_eq!(read("o-sum", "design", Some(1)).unwrap().summary.as_deref(), Some("Three tiers, set per key, and why.\n"));
        assert!(!publish("o-sum", &with("Three tiers, set per key, and why.")).unwrap().summary_added, "the same summary again changes nothing");
        assert!(publish("o-sum", &doc("design", "Design: tiers", &long)).unwrap().summary.is_some(), "republished without one, it keeps it");

        let v2 = publish("o-sum", &doc("design", "Design: tiers", &format!("{long}And a fourth."))).unwrap();
        assert_eq!((v2.version, v2.summary), (2, None), "a new version's summary is its own: v1's would be stale");
        assert!(read("o-sum", "design", None).unwrap().summary.is_none());

        let linked = Publish { key: "proj-1", title: "t", link: Some("https://x.example/1"), summary: Some("s"), ..Default::default() };
        assert!(publish("o-sum", &linked).unwrap_err().to_string().contains("--link"));
        let longer = Publish { summary: Some("A summary longer than this."), ..doc("short", "t", "Short.") };
        assert!(publish("o-sum", &longer).unwrap_err().to_string().contains("shorter than"));
        let a_page = "word ".repeat(PAGE_WORDS as usize + 1);
        assert!(publish("o-sum", &with(&a_page)).unwrap_err().to_string().contains("at most a page"));
        assert_eq!(read_index(&crate::paths::run_dir("o-sum").unwrap()).unwrap().outputs.len(), 1, "nothing half-made");
    }

    #[test]
    fn stages_tag_outputs_and_say_where_the_work_is() {
        let _h = TempHome::new();
        test_init("o-stage", "a goal").unwrap();
        set_stages("o-stage", &["Research".into(), "Design".into(), "Plan".into()]).unwrap();
        assert!(set_stages("o-stage", &["a".into(), "A".into()]).is_err(), "named twice");
        publish("o-stage", &Publish { stage: Some("research"), ..doc("research", "What it touches", "Three places.") }).unwrap();
        let wrong = Publish { stage: Some("deploy"), ..doc("x", "t", "x") };
        assert!(publish("o-stage", &wrong).unwrap_err().to_string().contains("Research, Design, Plan"));
        publish("o-stage", &Publish { stage: Some("Design"), ..doc("design", "Design: tiers", "v1") }).unwrap();

        let dir = crate::paths::run_dir("o-stage").unwrap();
        let state = crate::state::read_run("o-stage").unwrap();
        let v = view(&dir, &state);
        let statuses: Vec<(&str, &str)> = v.stages.iter().map(|s| (s.name.as_str(), s.status)).collect();
        assert_eq!(statuses, vec![("Research", "done"), ("Design", "current"), ("Plan", "later")]);
        assert_eq!(v.outputs[0].output.stage.as_deref(), Some("Design"), "stored as declared");
        assert!(set_stages("o-stage", &["Design".into()]).is_err(), "research still has an output");
        for (status, said) in [(crate::state::Status::Stopped, "stopped"), (crate::state::Status::Done, "done")] {
            crate::state::transaction("o-stage", |_, st| {
                st.status = status;
                Ok(())
            })
            .unwrap();
            let v = view(&dir, &crate::state::read_run("o-stage").unwrap());
            assert_eq!(v.stages[1].status, said, "a {status:?} run's stage is not \"now\"");
        }
        assert!(journal("o-stage").contains("\"stages-set\""));
    }

    #[test]
    fn a_question_about_a_version_keeps_its_answer_there() {
        crate::apps::register_for_tests();
        let _h = TempHome::new();
        test_init("o-rev", "a goal").unwrap();
        publish("o-rev", &doc("design", "Design", "v1 text")).unwrap();
        let dir = crate::paths::run_dir("o-rev").unwrap();
        assert_eq!(resolve_about(&dir, "design").unwrap(), "design@1");
        assert!(resolve_about(&dir, "design@3").is_err());
        assert!(resolve_about(&dir, "nope").is_err());
        crate::state::ops::open_gate_about("o-rev", "design-review", "Is the design right?", None, Some("design")).unwrap();
        let state = crate::state::read_run("o-rev").unwrap();
        assert_eq!(state.gate.as_ref().unwrap().about.as_deref(), Some("design@1"));
        assert!(view(&dir, &state).outputs[0].asking);

        crate::state::ops::close_gate("o-rev", Some("Needs changes: no new table"), crate::state::Status::Running).unwrap();
        publish("o-rev", &doc("design", "Design", "v2 text")).unwrap();
        let index = read_index(&dir).unwrap();
        let design = &index.outputs[0];
        assert_eq!(design.versions[0].reviews[0].answer, "Needs changes: no new table", "on v1, where it was asked");
        assert!(design.versions[1].reviews.is_empty());
        assert!(journal("o-rev").contains("\"about\":\"design@1\""), "the question says what it was about");
    }

    #[test]
    fn a_draft_waits_until_someone_deals_with_it() {
        let _h = TempHome::new();
        test_init("o-draft", "a goal").unwrap();
        let p = Publish {
            about: Some("https://slack.example/archives/C1/p1729071120"),
            draft: Some("Hi Priya — the bot read an archived doc."),
            ..doc("thread-1729071120", "Priya asked why refunds say 14 days", "An archived policy is still indexed.")
        };
        publish("o-draft", &p).unwrap();
        let out = read("o-draft", "thread-1729071120", None).unwrap();
        assert_eq!(out.output.state, Some(OutputState::Waiting));
        assert_eq!(out.version.draft.as_deref(), Some("Hi Priya — the bot read an archived doc."));

        let done = set_state("o-draft", "thread-1729071120", OutputState::Done, None, "person").unwrap();
        assert_eq!((done.state, done.state_by.as_deref()), (Some(OutputState::Done), Some("person")));
        assert!(set_state("o-draft", "nope", OutputState::Done, None, "person").is_err());
        assert!(journal("o-draft").contains(r#""event":"output-state","output":"thread-1729071120","state":"done","by":"person""#));
    }

    #[test]
    fn work_kept_elsewhere_is_a_link() {
        let _h = TempHome::new();
        test_init("o-link", "a goal").unwrap();
        let p = Publish { key: "PROJ-4412", title: "Add rate_tier to key_metadata", link: Some("https://jira.example/browse/PROJ-4412"), ..Default::default() };
        let out = publish("o-link", &p).unwrap();
        assert_eq!((out.key.as_str(), out.file), ("proj-4412", None));
        let dir = crate::paths::run_dir("o-link").unwrap();
        let r = reference(&dir, "proj-4412@1").unwrap();
        assert_eq!(r.link.as_deref(), Some("https://jira.example/browse/PROJ-4412"));
        let note = note_text(&dir, "proj-4412", "  wrong component  ").unwrap();
        assert_eq!(note, "wrong component", "plan v3 2.6: which output is the note's about, not its text");
        let (_, about) = note_text_about(&dir, "proj-4412", "x").unwrap();
        assert_eq!((about.reference.as_str(), about.version, about.title.as_deref()), ("proj-4412", Some(1), Some("Add rate_tier to key_metadata")));
    }

    #[test]
    fn the_status_is_one_output_kept_apart_from_the_work() {
        let _h = TempHome::new();
        test_init("o-status", "a goal").unwrap();
        publish("o-status", &doc("2026-11-30-report", "today: no regression", "Nothing moved.")).unwrap();
        assert_eq!(publish("o-status", &doc(STATUS_KEY, "GT2 waits on PR #179", "Where it stands.")).unwrap().version, 1);
        assert_eq!(publish("o-status", &doc("Status", "GT2 fixed", "Where it stands now.")).unwrap().version, 2, "a status is the same key every time");

        let dir = crate::paths::run_dir("o-status").unwrap();
        let state = crate::state::read_state(&dir).unwrap();
        let view = view(&dir, &state);
        let status = view.status.expect("the status");
        assert_eq!((status.output.title.as_str(), status.output.versions.len()), ("GT2 fixed", 2));
        assert_eq!(view.outputs.iter().map(|o| o.output.key.as_str()).collect::<Vec<_>>(), vec!["2026-11-30-report"], "and not in the work");

        for p in [
            Publish { link: Some("https://x.example/1"), text: None, ..doc(STATUS_KEY, "t", "x") },
            Publish { draft: Some("Hi"), ..doc(STATUS_KEY, "t", "x") },
            Publish { about: Some("https://x.example/1"), ..doc(STATUS_KEY, "t", "x") },
            Publish { state: Some(OutputState::Waiting), ..doc(STATUS_KEY, "t", "x") },
        ] {
            let err = publish("o-status", &p).unwrap_err().to_string();
            assert!(err.contains("document about the whole run"), "{err}");
        }
        assert!(set_state("o-status", STATUS_KEY, OutputState::Done, None, "person").is_err(), "the status has no state");
        assert_eq!(read_index(&dir).unwrap().outputs[1].versions.len(), 2, "nothing refused was kept");
    }

    /// The outputs app asks for its module once the run published something or set its stages.
    #[test]
    fn the_app_asks_for_outputs_once_something_was_published_or_staged() {
        use crate::app::App;
        let state = crate::state::test_run_state("o-app");
        let modules = |journal: &[serde_json::Value]| Outputs.modules(&state, &crate::wake::select::Seen { journal, todo: false });
        let woke = serde_json::json!({"event": "wake-started", "wake": 1});
        assert_eq!(modules(&[woke.clone(), serde_json::json!({"event": "output-published", "output": "design"})]), ["outputs"]);
        assert_eq!(modules(&[woke.clone(), serde_json::json!({"event": "stages-set"})]), ["outputs"]);
        assert!(modules(&[woke, serde_json::json!({"event": "message-sent"})]).is_empty());
    }

    /// A wake that said something new and left the status is flagged by the app: the line the
    /// kernel prints comes back, and the flag is in the journal.
    #[test]
    fn the_app_flags_a_status_a_wake_left_behind() {
        use crate::app::App;
        let _h = TempHome::new();
        test_init("o-left", "a goal").unwrap();
        publish("o-left", &doc(STATUS_KEY, "t", "Where it stands.")).unwrap();
        let dir = crate::paths::run_dir("o-left").unwrap();
        let mut file = std::fs::OpenOptions::new().append(true).open(dir.join("journal.jsonl")).unwrap();
        std::io::Write::write_all(&mut file, b"{\"event\":\"wake-started\",\"wake\":2}\n").unwrap();
        let mut state = crate::state::read_state(&dir).unwrap();
        assert!(Outputs.wake_completed("o-left", &dir, &mut state, 2).is_empty(), "a wake that said nothing new");
        assert!(!journal("o-left").contains("status-not-updated"));

        publish("o-left", &doc("2026-11-30-report", "t", "No regression.")).unwrap();
        assert!(Outputs.wake_completed("o-left", &dir, &mut state, 0).is_empty(), "wake 0 is never flagged");
        assert_eq!(
            Outputs.wake_completed("o-left", &dir, &mut state, 2),
            ["status not updated — the wake said something new (an output) and left the status as it was"]
        );
        assert!(journal("o-left").contains("\"event\":\"status-not-updated\""));
    }

    /// A gate's `--about` goes through the app: it resolves every one (its own errors, word for
    /// word), and an answer to a gate about a version is kept on it.
    #[test]
    fn the_app_resolves_about_and_keeps_the_answer() {
        use crate::app::App;
        let _h = TempHome::new();
        test_init("o-hook", "a goal").unwrap();
        publish("o-hook", &doc("design", "Design", "v1 text")).unwrap();
        let dir = crate::paths::run_dir("o-hook").unwrap();
        assert_eq!(Outputs.resolve_about(&dir, "design").unwrap().unwrap(), "design@1");
        let err = Outputs.resolve_about(&dir, "nope").unwrap().unwrap_err().to_string();
        assert!(err.contains("no output has that key — publish it first"), "{err}");
        let mut gate = crate::state::Gate {
            id: "001".into(),
            slug: "s".into(),
            file: "f".into(),
            asked_at: Timestamp::now(),
            answered_at: None,
            expires_at: None,
            about: None,
        };
        Outputs.gate_answered(&dir, &gate, "ignored", Timestamp::now());
        assert!(read_index(&dir).unwrap().outputs[0].versions[0].reviews.is_empty(), "a gate about nothing");
        gate.about = Some("design@1".into());
        Outputs.gate_answered(&dir, &gate, "Looks right", Timestamp::now());
        assert_eq!(read_index(&dir).unwrap().outputs[0].versions[0].reviews[0].answer, "Looks right");
    }
}
