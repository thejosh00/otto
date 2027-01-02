//! The witness's report on a version of a change, kept beside the change and outside its approval.
//!
//! All the evidence on a change comes from its author. The witness is a run that never saw them at
//! work: it rebuilds a version from clean and says what it found (`skills/witness`). It files that
//! here, and `otto changes show` prints it apart from the author's words.
//!
//! - **A report lives with the run that filed it**, in `witness/<run>-<n>/v<k>/`: `report.md`, and
//!   what shows it in `evidence/`. Nothing is written to the change's own run, and nothing here is
//!   read by approving, checking or landing, so a report can't change a decision.
//! - **Only the run a person named is shown** (`NAMED_FILE`, as `feedback-driver` names the driver).
//!   Any run may file; a report from one nobody named is on disk and nowhere else.
//! - **A version has one report from a run.** Filing again is refused, so what the person read stays.
//!
//! The filing run's wake can write its own run directory without coming through here, so what is
//! read back is held to the same limits as what is filed, and links are never followed.

use super::{agent_ref, find_evidence, read_index, ChangeRef, EvidenceView, LanderRef, Looked, SUMMARY_MAX_BYTES};
use crate::error::OttoError;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// In `$OTTO_HOME`: the id of the run a person named. Closed to a sandboxed wake (`sandbox`).
pub const NAMED_FILE: &str = "changes-witness";
/// In the filing run's directory.
const WITNESS_DIR: &str = "witness";
const REPORT: &str = "report.md";
const EVIDENCE: &str = "evidence";

/// A report, as it is shown.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Witnessed {
    /// The run that filed it: the one a person named.
    pub by: LanderRef,
    /// The version it examined: an earlier one than the version shown, when that has no report.
    pub version: u32,
    pub report: String,
    pub evidence: Vec<EvidenceView>,
    /// Why some of it isn't here, when it is on disk and otto won't read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// The run a person has named as the witness, if any.
pub fn named() -> Option<String> {
    let name = std::fs::read_to_string(crate::paths::otto_home().join(NAMED_FILE)).ok()?;
    Some(name.trim().to_string()).filter(|name| !name.is_empty())
}

/// A person names the witness. The run has to exist; its id is what's kept, so a rename changes nothing.
pub fn name(run: &str) -> Result<String, OttoError> {
    let id = crate::paths::resolve_run_id(run)?;
    crate::state::write_atomic(&crate::paths::otto_home().join(NAMED_FILE), &format!("{id}\n"))?;
    Ok(id)
}

/// Whether there was one to clear.
pub fn clear() -> Result<bool, OttoError> {
    match std::fs::remove_file(crate::paths::otto_home().join(NAMED_FILE)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Where a run keeps its reports on one change.
fn dir_of(run_dir: &Path, r: &ChangeRef) -> PathBuf {
    run_dir.join(WITNESS_DIR).join(format!("{}-{}", r.run, r.n))
}

/// File a report on a version of a change under `run`, which wrote it. `caller` is the run whose wake
/// is asking, when one is: a wake files only as itself. Returns the version and the report's path.
pub fn file(run: &str, caller: Option<&str>, on: &Looked, report: &str, evidence: &[PathBuf]) -> Result<(u32, PathBuf), OttoError> {
    let id = crate::paths::resolve_run_id(run)?;
    if let Some(caller) = caller.map(|c| crate::paths::resolve_run_id(c).unwrap_or_else(|_| c.to_string())) {
        if caller != id {
            return Err(OttoError::conflict(format!(
                "a report is kept with the run that wrote it, and this is {}, not {}",
                crate::paths::label_of(&caller),
                crate::paths::label_of(&id)
            )));
        }
    }
    let r = &on.r;
    let k = on.version.ok_or_else(|| OttoError::usage(format!("say which version of {} you examined, like {}@v1", r.display(), r.display())))?;
    let change = read_index(&crate::paths::run_dir(&r.run)?)?
        .changes
        .into_iter()
        .find(|c| c.n == r.n)
        .ok_or_else(|| OttoError::not_found(format!("{} has no change {}", crate::paths::label_of(&r.run), r.n)))?;
    let sha = change.version(k).ok_or_else(|| OttoError::not_found(format!("change {} has no version {k}", r.display())))?.sha.clone();
    if report.trim().is_empty() {
        return Err(OttoError::usage("the report is empty: with nothing found, say so and list what was run"));
    }
    if report.len() > SUMMARY_MAX_BYTES {
        return Err(OttoError::usage(format!(
            "a report is at most {SUMMARY_MAX_BYTES} bytes (this one is {}) — a page, findings first; transcripts go in --evidence",
            report.len()
        )));
    }
    let found = find_evidence(evidence)?;
    crate::state::transaction(&id, |run_dir, _state| {
        let of_change = dir_of(run_dir, r);
        let to = of_change.join(format!("v{k}"));
        crate::state::links::refuse_links(&to)?;
        if to.exists() {
            return Err(OttoError::conflict(format!(
                "{}@v{k} already has this run's report, which the person may have read: it stays as it is",
                r.display()
            )));
        }
        // Put together beside where it goes and moved there whole, so half a report is never shown.
        let partial = of_change.join(format!(".v{k}.partial"));
        crate::state::links::refuse_links(&partial)?;
        if partial.exists() {
            std::fs::remove_dir_all(&partial)?;
        }
        std::fs::create_dir_all(&partial)?;
        for f in &found {
            let copy = partial.join(EVIDENCE).join(&f.name);
            if let Some(parent) = copy.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&f.from, &copy).map_err(|e| OttoError::new(format!("could not keep {}: {e}", f.from.display()), 4))?;
        }
        crate::state::write_atomic(&partial.join(REPORT), report)?;
        std::fs::rename(&partial, &to)?;
        crate::event::record(run_dir, &super::ChangesEvent::ChangeWitnessed { of: r.display(), version: k, sha: sha.clone() }.into())?;
        Ok((k, to.join(REPORT)))
    })
}

/// The named witness's report to show with version `k`: the one on it, else on the latest version
/// before it that has one. `None` when nobody is named or there is no report.
pub fn report_on(r: &ChangeRef, k: u32) -> Option<Witnessed> {
    let by = named()?;
    let of_change = dir_of(&crate::paths::run_dir(&by).ok()?, r);
    (1..=k).rev().find_map(|version| {
        let dir = of_change.join(format!("v{version}"));
        let (report, mut problem) = match read_report(&dir.join(REPORT)) {
            Ok(text) => (text?, None),
            Err(e) => (String::new(), Some(e.message)),
        };
        let evidence = match read_evidence(&dir.join(EVIDENCE)) {
            Ok(evidence) => evidence,
            Err(e) => {
                problem.get_or_insert(e.message);
                Vec::new()
            }
        };
        Some(Witnessed { by: agent_ref(by.clone())?, version, report, evidence, problem })
    })
}

/// `None` when there is none.
fn read_report(path: &Path) -> Result<Option<String>, OttoError> {
    crate::state::links::refuse_links(path)?;
    let bytes = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.len(),
        Err(_) => return Ok(None),
    };
    if bytes > SUMMARY_MAX_BYTES as u64 {
        return Err(OttoError::conflict(format!("{}: {bytes} bytes, over the {SUMMARY_MAX_BYTES} a report may have", path.display())));
    }
    Ok(Some(crate::state::links::read_to_string(path)?))
}

/// What is there, found by the same rules as when it was filed.
fn read_evidence(dir: &Path) -> Result<Vec<EvidenceView>, OttoError> {
    crate::state::links::refuse_links(dir)?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    Ok(find_evidence(&[dir.to_path_buf()])?.into_iter().map(|f| EvidenceView::of(f.name, f.kind, f.bytes, &f.from)).collect())
}
