//! The engine's own writer surface, in plain values — no `clap`, no CLI conventions.
//!
//! `state::commands` is `otto state`'s CLI surface: it resolves `--question`/`--question-file`/
//! `--stdin` down to a string, `--expires-at`/`--expires-in` down to a `Timestamp`, and calls
//! here. Before this module existed, an internal caller that already had the string in hand had
//! no way to say so — `wake::open_stuck_gate` and `wake::block_on_budget` built a full
//! `OpenGateArgs` (seven fields) and, because the CLI layer only reads a question from stdin, a
//! file, or an inline flag, first wrote their in-memory question out to
//! `artifacts/gate-*.md` purely so they would have a file path to hand back in. That file served
//! no purpose once it existed — the gate's own file under `gates/` already carries the question
//! verbatim — so this module removes it by giving those callers a function that takes the
//! string directly.
//!
//! The CLI structs are a client of this, not the other way around: `otto state` is one caller
//! among several, not the shape the engine itself is written in.

use super::{transaction, write_atomic, Gate, Status, UnheardAnswer};
use crate::clock::Timestamp;
use crate::error::OttoError;
use crate::event::Event;

/// The next gate id to use: one past the highest existing id, scanning filenames whose
/// name starts with **3 or more** ASCII digits followed by `-`. Fixed-width (exactly 3)
/// would silently wrap at id 1000 and overwrite an already-answered gate — the bug this
/// scan is written to avoid.
fn next_gate_number(gates_dir: &std::path::Path) -> Result<u64, OttoError> {
    let mut max = 0u64;
    if gates_dir.is_dir() {
        for entry in std::fs::read_dir(gates_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some((digits, _rest)) = name.split_once('-') {
                if digits.len() >= 3 && digits.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(n) = digits.parse::<u64>() {
                        max = max.max(n);
                    }
                }
            }
        }
    }
    Ok(max + 1)
}

/// Open a gate with `question` verbatim, gated on nothing already being open. Returns the gate
/// file's path, for a caller that wants to say where it lives — the CLI prints it; an internal
/// caller usually just needs the write to have happened.
pub fn open_gate(id: &str, slug: &str, question: &str, expires_at: Option<Timestamp>) -> Result<String, OttoError> {
    open_gate_about(id, slug, question, expires_at, None)
}

/// `open_gate`, for a question about an output: `about` is its key, or `key@version`, and the
/// answer is kept on that version as the person's review of it (by the outputs app).
pub fn open_gate_about(
    id: &str,
    slug: &str,
    question: &str,
    expires_at: Option<Timestamp>,
    about: Option<&str>,
) -> Result<String, OttoError> {
    open(id, slug, question, expires_at, about, false)
}

/// `open_gate_about` for a question a wake asks (`otto state open-gate`), refused while a person's
/// answer is waiting that this wake was never given — one that landed while it ran. Asking then
/// is asking the person again over an answer they have already given, and the new answer would
/// stand in for the old one (`unheardAnswer` holds one), which no wake would then hear. The wake
/// that was given it may ask as normal. otto's own questions — a stall, the budget — go through
/// `open_gate`: they are about the run, not the work, and refusing them would strand it.
pub fn open_gate_by_wake(
    id: &str,
    slug: &str,
    question: &str,
    expires_at: Option<Timestamp>,
    about: Option<&str>,
) -> Result<String, OttoError> {
    open(id, slug, question, expires_at, about, true)
}

/// The refusal a wake reads when it asks with an answer waiting that it never heard. Its words
/// are the instruction: stop, and leave the answer to the wake that is given it.
fn refuse_over_unheard(state: &super::RunState) -> Result<(), OttoError> {
    let Some(unheard) = &state.unheard_answer else { return Ok(()) };
    let live = state.wake.as_ref().map(|w| w.n);
    if unheard.given_to_wake.is_some() && unheard.given_to_wake == live {
        return Ok(());
    }
    Err(OttoError::conflict(format!(
        "a person answered gate {} ({}) while this wake was running — don't act on it or ask again: \
         stop as you planned. The next wake starts straight away and is given the answer.",
        unheard.gate, unheard.slug
    )))
}

fn open(
    id: &str,
    slug: &str,
    question: &str,
    expires_at: Option<Timestamp>,
    about: Option<&str>,
    by_wake: bool,
) -> Result<String, OttoError> {
    if question.trim().is_empty() {
        return Err(OttoError::usage("a gate question must not be empty — it has to be answerable cold"));
    }
    let mut gate_file_path = String::new();
    transaction(id, |path, state| {
        if let Some(existing) = &state.gate {
            return Err(OttoError::conflict(format!("gate {} is already open — close it first", existing.id)));
        }
        if by_wake {
            refuse_over_unheard(state)?;
        }
        let about = about.map(|a| resolve_about(path, a)).transpose()?;
        let gates_dir = path.join("gates");
        std::fs::create_dir_all(&gates_dir)?;
        let used = next_gate_number(&gates_dir)?;
        let gate_id = format!("{used:03}");
        let slug = crate::clock::slugify(slug, "gate");
        let gate_file = gates_dir.join(format!("{gate_id}-{slug}.md"));
        let asked = Timestamp::now();
        let deadline = match &expires_at {
            Some(e) => format!("- expires: {e} — unanswered after this is recorded as no answer\n"),
            None => String::new(),
        };
        write_atomic(
            &gate_file,
            &format!(
                "# Gate {gate_id} — {slug}\n\n- run: `{}`\n- phase: `{}`\n- asked: {asked}\n{deadline}\n## Question\n\n{}\n\n## Answer\n\n_unanswered_\n",
                state.id,
                state.phase,
                question.trim_end(),
            ),
        )?;
        state.gate = Some(Gate {
            id: gate_id.clone(),
            slug: slug.clone(),
            file: format!("gates/{gate_id}-{slug}.md"),
            asked_at: asked,
            answered_at: None,
            expires_at,
            about: about.clone(),
        });
        // A run that is already `blocked` stays blocked: the gate is how a person unblocks
        // it, and flattening that to `awaiting_human` would lose the distinction between
        // "stopped because it could not proceed" and "reached a normal decision point".
        // Both are legal stopping states (DESIGN.md §5.2) precisely because they differ.
        if state.status != Status::Blocked {
            state.status = Status::AwaitingHuman;
        }
        if let Some(e) = expires_at {
            // The status stays awaiting_human — a person may still answer, and a late
            // answer wins — but a wake comes at the deadline to deal with the silence.
            state.next_wake_at = Some(e);
        }
        gate_file_path = gate_file.display().to_string();
        crate::event::record(path, &Event::GateOpened { gate: gate_id, slug, phase: state.phase.clone(), expires_at, about })
    })?;
    Ok(gate_file_path)
}

/// Close the open gate. `answer: None` means expired — nobody answered, and the gate must carry
/// its own `expiresAt` or this refuses: silence only has a meaning where an expiry said what it
/// was in advance.
///
/// This is also how a wake records an answer it was handed, so it leaves nothing unheard: a person
/// answering goes through `answer_gate`.
pub fn close_gate(id: &str, answer: Option<&str>, status: Status) -> Result<(), OttoError> {
    close(id, answer, status, false)
}

/// A person answering the open gate: `close_gate`, and the answer kept as unheard
/// (`UnheardAnswer`) until a wake given it completes. In the same transaction as the close, so
/// there is never a closed gate whose answer no wake will be told, nor the reverse.
pub fn answer_gate(id: &str, answer: &str, status: Status) -> Result<(), OttoError> {
    close(id, Some(answer), status, true)
}

fn close(id: &str, answer: Option<&str>, status: Status, by_person: bool) -> Result<(), OttoError> {
    transaction(id, |path, state| {
        let gate = state.gate.clone().ok_or_else(|| OttoError::conflict("no gate is open"))?;
        let expired = answer.is_none();
        let answer_text = match answer {
            Some(text) => text.to_string(),
            None => {
                let deadline = gate.expires_at.ok_or_else(|| {
                    OttoError::conflict(format!(
                        "gate {} has no expiry — it waits for a person, however long that takes. Answer it, or abandon the run.",
                        gate.id
                    ))
                })?;
                format!("(no answer by {deadline}; recorded as unanswered by otto)")
            }
        };
        let answered = Timestamp::now();
        let gate_file = path.join(&gate.file);
        let body = crate::state::links::read_to_string(&gate_file)
            .map_err(|e| OttoError::conflict(format!("gate file {} is unreadable: {e}", gate.file)))?;
        let body = body.replacen("## Answer\n\n_unanswered_\n", "## Answer\n", 1);
        write_atomic(
            &gate_file,
            &format!("{}\n\n### {answered} (verbatim)\n\n{}\n", body.trim_end(), answer_text.trim_end()),
        )?;
        // The person has spoken: whatever the run was waiting on starts afresh from here.
        state.wait = None;
        state.gate = None;
        state.status = status;
        state.next_wake_at = None;
        let answer_text = answer_text.trim_end().to_string();
        if by_person && !expired {
            state.unheard_answer = Some(UnheardAnswer {
                gate: gate.id.clone(),
                slug: gate.slug.clone(),
                answer: answer_text.clone(),
                answered_at: answered,
                given_to_wake: None,
            });
        }
        if gate.about.is_some() && !expired {
            // Best effort: the answer is in the gate file and the journal whatever happens here, and
            // nothing an app keeps must stop a person answering.
            gate_answered(path, &gate, &answer_text, answered);
        }
        crate::event::record(
            path,
            &if expired {
                Event::GateExpired { gate: gate.id, slug: gate.slug, asked_at: gate.asked_at, answered_at: answered, answer: answer_text }
            } else {
                Event::GateClosed { gate: gate.id, slug: gate.slug, asked_at: gate.asked_at, answered_at: answered, answer: answer_text }
            },
        )
    })
}

/// What a gate's `--about` names, as kept on the gate: the first app that claims it resolves it.
fn resolve_about(run_dir: &std::path::Path, about: &str) -> Result<String, OttoError> {
    resolve_about_with(crate::app::registered(), run_dir, about)
}

/// `resolve_about`, with the apps asked given rather than the registry's.
fn resolve_about_with(apps: &[&dyn crate::app::App], run_dir: &std::path::Path, about: &str) -> Result<String, OttoError> {
    apps.iter()
        .find_map(|app| app.resolve_about(run_dir, about))
        .unwrap_or_else(|| Err(OttoError::usage(format!("--about {about}: nothing in this run has that name"))))
}

/// Tell every app that a gate about something was answered.
fn gate_answered(run_dir: &std::path::Path, gate: &Gate, answer: &str, at: Timestamp) {
    gate_answered_with(crate::app::registered(), run_dir, gate, answer, at)
}

/// `gate_answered`, with the apps told given rather than the registry's.
fn gate_answered_with(apps: &[&dyn crate::app::App], run_dir: &std::path::Path, gate: &Gate, answer: &str, at: Timestamp) {
    for app in apps {
        app.gate_answered(run_dir, gate, answer, at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::test_support::TempHome;
    use crate::state::commands::test_init;
    use crate::state::read_run;

    #[test]
    fn a_question_already_in_memory_needs_no_file_round_trip() {
        let _home = TempHome::new();
        test_init("ops-a", "a goal").unwrap();
        let gate_file = open_gate("ops-a", "stuck", "are you stuck?", None).unwrap();
        assert!(std::path::Path::new(&gate_file).exists());
        let body = std::fs::read_to_string(&gate_file).unwrap();
        assert!(body.contains("are you stuck?"));
    }

    #[test]
    fn closing_with_an_answer_records_it_verbatim() {
        let _home = TempHome::new();
        test_init("ops-b", "a goal").unwrap();
        open_gate("ops-b", "review", "well?", None).unwrap();
        close_gate("ops-b", Some("approve"), Status::Running).unwrap();
        let state = read_run("ops-b").unwrap();
        assert!(state.gate.is_none());
        assert_eq!(state.status, Status::Running);
    }

    #[test]
    fn a_person_answering_leaves_the_answer_for_the_next_wake() {
        let _home = TempHome::new();
        test_init("ops-d", "a goal").unwrap();
        open_gate("ops-d", "review", "well?", None).unwrap();
        answer_gate("ops-d", "approve, after lunch", Status::Running).unwrap();
        let state = read_run("ops-d").unwrap();
        assert!(state.gate.is_none());
        let unheard = state.unheard_answer.expect("no wake has been given it yet");
        assert_eq!(unheard.answer, "approve, after lunch");
        assert_eq!(unheard.gate, "001");
        assert_eq!(unheard.given_to_wake, None);
    }

    #[test]
    fn a_wake_closing_the_gate_itself_leaves_no_answer_unheard() {
        let _home = TempHome::new();
        test_init("ops-e", "a goal").unwrap();
        open_gate("ops-e", "review", "well?", None).unwrap();
        // `otto state close-gate`: the wake recording the answer it was handed has heard it.
        close_gate("ops-e", Some("approve"), Status::Running).unwrap();
        assert!(read_run("ops-e").unwrap().unheard_answer.is_none());
    }

    #[test]
    fn asking_over_an_answer_no_wake_was_given_is_refused_but_otto_s_own_questions_are_not() {
        let _home = TempHome::new();
        test_init("ops-f", "a goal").unwrap();
        open_gate("ops-f", "review", "well?", None).unwrap();
        answer_gate("ops-f", "approve", Status::Running).unwrap();
        // No wake has been given it, so none may ask over it — by hand either.
        let err = open_gate_by_wake("ops-f", "more", "and?", None, None).expect_err("refused");
        assert_eq!(err.code, 2);
        assert!(read_run("ops-f").unwrap().gate.is_none());
        // A stall or a spent budget still stops the run with its question.
        open_gate("ops-f", "budget", "raise it?", None).unwrap();
    }

    #[test]
    fn closing_expired_with_no_deadline_is_refused() {
        let _home = TempHome::new();
        test_init("ops-c", "a goal").unwrap();
        open_gate("ops-c", "review", "well?", None).unwrap();
        let err = close_gate("ops-c", None, Status::Running).expect_err("must refuse");
        assert!(err.to_string().contains("no expiry"));
    }

    /// With no apps, nothing claims an `--about` and the answer goes nowhere; an app that claims
    /// it resolves it and hears the answer.
    #[test]
    fn about_goes_through_the_apps() {
        let dir = tempfile::tempdir().unwrap();
        let none: &[&dyn crate::app::App] = &[];
        let stub: &[&dyn crate::app::App] = &[&crate::app::tests::Stub];
        assert!(resolve_about_with(none, dir.path(), "stub:x").is_err());
        assert_eq!(resolve_about_with(stub, dir.path(), "stub:x").unwrap(), "stub:x@stub");
        assert!(resolve_about_with(stub, dir.path(), "other").is_err());
        let gate = Gate { id: "001".into(), slug: "s".into(), file: "f".into(), asked_at: Timestamp::now(), answered_at: None, expires_at: None, about: Some("stub:x@stub".into()) };
        gate_answered_with(none, dir.path(), &gate, "yes", Timestamp::now());
        assert!(!dir.path().join("stub-answer").exists());
        gate_answered_with(stub, dir.path(), &gate, "yes", Timestamp::now());
        assert_eq!(std::fs::read_to_string(dir.path().join("stub-answer")).unwrap(), "yes");
    }
}
