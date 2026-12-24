//! `otto chat` — asking a run about its work, in a conversation.
//!
//! A gate is the run asking; a note is the person telling. Neither answers a question the person
//! has — why it picked that eval, what is actually left, what it found in the logs — so before
//! this, the answer was the handoff and the journal read by hand, or a note and the hope that the
//! next handoff mentioned it. A chat is an interactive claude session, started in the run's
//! working directory under the run's own launcher, that answers from the record: everything in the
//! run directory, the world the run works on, and each wake's own transcript, which is the one
//! place that says *why* a wake did something rather than what it wrote down.
//!
//! **A chat is not a wake.** It has no wake number, is not validated at exit, counts toward no
//! budget and is no tick for the stall count, and so a chat that only reads can sit beside a wake
//! that is working. One that may edit (`otto chat-edits`) can't: it holds the run's wake lock for
//! its whole life, so no wake works on the files beside it — poke leaves the run alone, and a wake
//! asked for meanwhile starts as the chat ends. If a wake is working when it opens, it only reads. "The session holds the conversation, the run directory holds the truth" (DESIGN.md
//! §3) applies to it exactly: it is a session, the person holds it, and when it ends it is gone.
//!
//! What it must not become is a wake nobody is checking — "just fix it" acted on with no repo lock,
//! no handoff, no authorization, and a next wake that cannot see why the world moved. So it is held
//! to reading three ways, each a backstop for the one before: `harness/chat.md` says so; Edit and
//! Write are refused outright and the rest runs in auto mode with a person at it, manual without
//! (`chat_argv`); and `CHAT_ENV` makes `otto state` refuse its writes
//! (`refuse_state_write`). Shell redirection gets past the second and `env -u` past the third —
//! they stop a model that forgot, not one set on it, and auto mode's classifier and the person
//! watching are the rest.
//!
//! What the person decides leaves as a note, through `otto note`, which is the only way a chat
//! reaches the run. The journal says a chat happened (`chat-started`, `chat-ended`, with what it
//! used and the notes left while it was open); what was said in it stays in its transcript.

use crate::clock::Timestamp;
use crate::error::OttoError;
use crate::liveness::{Liveness, LockLiveness};
use crate::state::RunState;
use crate::wake::launcher;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

/// What a chat session is told it is. Embedded, like the wake's harness (`wake::prompt`).
pub const HARNESS: &str = include_str!("../harness/chat.md");

pub use crate::wake::launcher::CHAT_ENV;

/// Tools a chat is refused whatever its permission mode: the ones that change files. The work is
/// the wakes' to do.
pub const REFUSED_TOOLS: &[&str] = &["Edit", "Write", "NotebookEdit"];

/// The otto commands a chat runs without asking: the ones that only read the run. With no
/// terminal nobody can answer a prompt, and `live_chat` found what that meant — even `otto show`
/// refused, and the chat reading `run.json` by hand. With one, asking a person to approve every
/// look is noise beside the one approval that matters, the note's.
pub const READS: &[&str] = &[
    "Bash(otto show *)",
    "Bash(otto logs *)",
    "Bash(otto inbox read *)",
    "Bash(otto note * --list)",
    "Bash(otto state get *)",
    "Bash(otto state tail *)",
];

/// With no terminal, `otto note` runs without asking too: the question is the only one there to ask
/// for a note, and the harness leaves one only when it does. With a terminal, approving it is how
/// the person agrees to its wording.
pub const UNATTENDED_NOTE: &str = "Bash(otto note *)";

/// How many wakes' transcripts a chat's opening message lists, newest first. The rest are named
/// by the journal, and the message says where.
const TRANSCRIPTS_LISTED: usize = 10;

#[derive(clap::Args, Debug)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct ChatArgs {
    #[command(subcommand)]
    pub command: Option<ChatCommand>,
    /// The run: its number or name (a unique prefix of the name will do)
    #[arg(required = true)]
    pub id: Option<String>,
    /// What to ask first. Without one, the chat opens by saying where the run stands. With no
    /// terminal — from a script, or into a file — it is answered once, and the chat ends
    pub question: Option<String>,
    /// What the person is looking at as they ask — a work item, a change, an inbox item — so that
    /// "this" in a question has an answer. The web page's chat panel passes the page it opened on
    #[arg(long, value_name = "WHAT")]
    pub about: Option<String>,
    /// Only ask: edit nothing, even where the person has said its chats may (`otto chat-edits`),
    /// and so hold nothing back — its wakes run as usual while it is open
    #[arg(long)]
    pub read_only: bool,
    /// Print the command the chat would run, and start nothing
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(clap::Subcommand, Debug)]
pub enum ChatCommand {
    /// Put back the files a chat changed in the folders it may edit, as they were before it. Refused
    /// once one of them has changed since — a wake or another chat has built on it
    Undo {
        /// The run: its number or name
        id: String,
        /// Which chat, by its number (`chat` on its `chat-ended` line). Without one, the newest that
        /// changed something and isn't undone
        chat: Option<u32>,
    },
}

/// Beside the wake lock: a wake was asked for — `otto note --now` — while a chat that may edit held
/// the lock, and the chat starts it as it ends.
pub const WAKE_AFTER_FILE: &str = "wake-after-chat";

/// Ask the chat holding `id`'s wake lock to start a wake as it ends. Best effort: should it fail,
/// the note still waits for the run's next wake.
pub fn wake_when_ended(id: &str) {
    if let Ok(dir) = crate::paths::run_dir(id) {
        let _ = crate::state::write_atomic(&dir.join(WAKE_AFTER_FILE), "");
    }
}

/// Whether a wake was asked for while the chat held the lock, forgetting that it was.
fn wake_asked_for(dir: &Path) -> bool {
    std::fs::remove_file(dir.join(WAKE_AFTER_FILE)).is_ok()
}

/// What a chat may edit, and what it holds for it. A chat with folders holds the run's wake lock
/// for its whole life, so no wake works on the files beside it; one that can't have it — a wake is
/// working — only reads, and says why.
enum Hold {
    /// Nothing to edit: no folders, `--read-only`, or a dry run, which starts nothing.
    None,
    Edits(crate::liveness::WakeLock),
    /// It would have edited, but a wake is working.
    WakeWorking,
}

fn hold(id: &str, edits: &[PathBuf], read_only: bool, dry_run: bool) -> Result<Hold, OttoError> {
    if edits.is_empty() || read_only || dry_run {
        return Ok(Hold::None);
    }
    match crate::liveness::WakeLock::acquire_for_chat(id) {
        Ok(lock) => Ok(Hold::Edits(lock)),
        Err(e) if e.code == 2 && crate::liveness::held_by_chat(id) => Err(OttoError::conflict(format!(
            "another chat that may edit {} is open; end it first, or `otto chat {} --read-only` to only ask",
            crate::paths::label_of(id),
            crate::paths::short_id(id)
        ))),
        Err(e) if e.code == 2 => Ok(Hold::WakeWorking),
        Err(e) => Err(e),
    }
}

pub fn chat(args: ChatArgs) -> Result<(), OttoError> {
    if let Some(ChatCommand::Undo { id, chat }) = &args.command {
        return undo(id, *chat);
    }
    let id = crate::paths::resolve_run_id(args.id.as_deref().expect("clap requires it without a subcommand"))?;
    let state = crate::state::read_run(&id)?;
    let dir = crate::paths::run_dir(&id)?;
    // A conversation needs a terminal both ways; anything less — a script, `> answer.md` — is one
    // question, answered once.
    let attended = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if !attended && args.question.is_none() && !args.dry_run {
        return Err(OttoError::usage(
            "there is no terminal to chat in — give it a question, `otto chat <run> \"…\"`, and it is answered once",
        ));
    }
    let resolved = launcher::resolve(&state);
    if let Some(why) = crate::sandbox::disagreement(&dir, &state, resolved.as_ref()) {
        return Err(crate::sandbox::refuse(&id, &why, args.dry_run));
    }
    let launcher_def = resolved?;
    let started = Timestamp::now();
    let named = crate::chat_edits::read(&id);
    let held = hold(&id, &named, args.read_only, args.dry_run)?;
    // A dry run shows what the chat would be given; a chat that can't hold the lock edits nothing.
    let edits: Vec<PathBuf> = match held {
        Hold::Edits(_) => named.clone(),
        Hold::None if args.dry_run && !args.read_only => named.clone(),
        _ => Vec::new(),
    };
    let shown = |dirs: &[PathBuf]| -> Vec<String> { dirs.iter().map(|d| crate::apps::changes::home_relative(&d.to_string_lossy())).collect() };
    let edits_shown = shown(&edits);
    let held_back = if matches!(held, Hold::WakeWorking) { shown(&named) } else { Vec::new() };
    let session = crate::runner::current().chat_session_id(&id, &started.to_string());
    let opening = Opening {
        state: &state,
        dir: &dir,
        short: &crate::paths::short_id(&id),
        // The lock held by a chat — this one, or another — is no wake working.
        working: LockLiveness.probe(&id).is_busy() && !crate::liveness::held_by_chat(&id),
        transcripts: wake_transcripts(&dir, &state),
        question: args.question.as_deref(),
        about: args.about.as_deref().map(str::trim).filter(|a| !a.is_empty()),
        edits: &edits_shown,
        held_back: &held_back,
        attended,
    };
    let argv = chat_argv(&state, &launcher_def, &opening.text(), &session, attended, &edits);
    if args.dry_run {
        println!("{}", crate::wake::dry_run_line_with(&argv, &[HARNESS]));
        return Ok(());
    }

    // What it may edit is copied first, to tell at its end what it changed (`chat_snapshot`).
    let snapshot = match held {
        Hold::Edits(_) => Some(crate::chat_snapshot::take(&dir, &edits, &session)?),
        _ => None,
    };
    let chat_n = snapshot.as_ref().map(|s| s.n());
    crate::state::log_event(
        &id,
        ChatEvent::ChatStarted { session: session.clone(), launcher: launcher_def.name.clone(), edits: edits_shown.clone(), chat: chat_n }.into(),
    )?;
    if attended {
        let label = crate::paths::label_of(&id);
        let what = if !edits_shown.is_empty() {
            format!("it may edit {}, and the run's wakes wait until it ends", edits_shown.join(", "))
        } else if !held_back.is_empty() {
            format!("a wake is working, so it edits nothing this time, not even {}; what you decide, it leaves as a note", held_back.join(", "))
        } else {
            "it reads the run and changes nothing; what you decide, it leaves as a note".to_string()
        };
        eprintln!("chatting about {label} — {what}. /exit to end\n");
    }
    let ran = run_chat(&argv, crate::config::workdir_for(&state).as_deref(), attended);
    // The session is over whichever way it ended, so its end is journaled before any error is.
    let used = crate::runner::current().usage(&id, &session);
    let notes = notes_left_since(&dir, started);
    let compared = snapshot.map(|s| s.end(&dir));
    let changed = match &compared {
        Some(Ok(record)) => record.shown_all(),
        _ => Vec::new(),
    };
    crate::state::log_event(
        &id,
        ChatEvent::ChatEnded {
            session,
            turns: used.as_ref().map(|u| u.turns),
            input_tokens: used.as_ref().map(|u| u.input_tokens),
            output_tokens: used.as_ref().map(|u| u.output_tokens),
            cache_read: used.as_ref().map(|u| u.cache_read),
            cache_creation: used.as_ref().map(|u| u.cache_creation),
            notes: notes.clone(),
            chat: chat_n,
            changed: changed.clone(),
        }
        .into(),
    )?;
    // The next wake is told, before any wake can start: what it knew of those files is out of date.
    let told = match &compared {
        Some(Ok(record)) => crate::chat_snapshot::tell_run(&id, &dir, record, false),
        _ => None,
    };
    // The wakes it held back may run now, and one asked for while it was open starts.
    let waking = match held {
        Hold::Edits(lock) => {
            drop(lock);
            wake_asked_for(&dir).then(|| wake_after(&id))
        }
        _ => None,
    };
    ran?;
    let short = crate::paths::short_id(&id);
    match (&compared, chat_n) {
        (Some(Err(e)), Some(n)) => {
            let _ = writeln!(std::io::stderr(), "\ncouldn't tell what chat {n} changed: {e}");
        }
        (Some(Ok(_)), Some(n)) if !changed.is_empty() => {
            let _ = writeln!(std::io::stderr(), "\n{}", changed_line(&short, n, &changed, &dir));
            let _ = writeln!(std::io::stderr(), "{}", told_line(told.as_ref()));
        }
        _ => {}
    }
    if attended {
        // The terminal may be gone — a window closed, End chat in the page — and that is no
        // failure: the end is already journaled.
        let _ = writeln!(std::io::stderr(), "\n{}", ended_line(&crate::paths::short_id(&id), &notes, &state));
        if let Some(waking) = waking {
            let _ = writeln!(std::io::stderr(), "{waking}");
        }
    }
    Ok(())
}

/// Start the wake a note asked for while the chat held the lock, and say how that went.
fn wake_after(id: &str) -> String {
    let label = crate::paths::label_of(id);
    let state = match crate::state::read_run(id) {
        Ok(state) => state,
        Err(e) => return format!("not waking {label}: {e}"),
    };
    if state.status.is_terminal() {
        return format!("not waking {label}: it is over");
    }
    if let Some(why) = crate::core::why_not_wake_for_note(&state, LockLiveness.probe(id).is_busy()) {
        return format!("not waking {label}: {why}");
    }
    let strategy = crate::core::Caller::Background.strategy(state.launcher.detach);
    match crate::core::start_wake(id, strategy, None, crate::event::WakeCause::Note) {
        Ok(_) => format!("waking {label} to read the note you asked it to read now"),
        Err(e) => format!("{label} did not start: {e}"),
    }
}

/// What a chat that may edit changed, and how to see it or put it back.
fn changed_line(short: &str, n: u32, changed: &[String], dir: &Path) -> String {
    format!(
        "chat {n} changed {}; the diff is {} — `otto chat undo {short} {n}` puts {} back",
        changed.join(", "),
        crate::apps::changes::home_relative(&crate::chat_snapshot::diff_path(dir, n).to_string_lossy()),
        if changed.len() == 1 { "it" } else { "them" }
    )
}

/// Whether the run's next wake was told what a chat changed, or put back.
fn told_line(told: Option<&Result<String, OttoError>>) -> String {
    match told {
        Some(Ok(note)) => format!("the run's next wake is told, in note {note}, to re-read them"),
        Some(Err(e)) => format!("the run's next wake could not be told: {e}"),
        None => "no wake will read a note now: the run is over".to_string(),
    }
}

/// What `otto chat undo` did: which chat, the files put back, and whether the run was told.
#[derive(Debug, serde::Serialize)]
pub struct UndoOutcome {
    pub chat: u32,
    pub files: Vec<String>,
    pub told: String,
}

/// `otto chat undo`, and the web page's Undo: the person's, with the run's wake lock held so
/// nothing writes the folder meanwhile, journaled, and told to the run.
pub fn undo_chat(id: &str, chat: Option<u32>) -> Result<UndoOutcome, OttoError> {
    crate::chat_edits::person_only("otto chat undo", "putting back what a chat changed")?;
    let id = crate::paths::resolve_run_id(id)?;
    let dir = crate::paths::run_dir(&id)?;
    let _lock = crate::liveness::WakeLock::acquire(&id).map_err(|e| {
        if e.code == 2 {
            OttoError::conflict(format!("{} — undo once it has ended", e.message))
        } else {
            e
        }
    })?;
    let n = match chat {
        Some(n) => n,
        None => crate::chat_snapshot::latest_undoable(&dir)
            .ok_or_else(|| OttoError::usage(format!("no chat about {} changed anything that is still to undo", crate::paths::label_of(&id))))?,
    };
    let undone = crate::chat_snapshot::undo(&dir, n)?;
    let files = undone.record.shown_all();
    crate::state::log_event(&id, ChatEvent::ChatUndone { chat: n, files: files.clone() }.into())?;
    let told = told_line(crate::chat_snapshot::tell_run(&id, &dir, &undone.record, true).as_ref());
    Ok(UndoOutcome { chat: n, files, told })
}

fn undo(id: &str, chat: Option<u32>) -> Result<(), OttoError> {
    let done = undo_chat(id, chat)?;
    println!("put back what chat {} changed, as it was before the chat: {}", done.chat, done.files.join(", "));
    println!("{}", done.told);
    Ok(())
}

/// The line after a chat: what of it reached the run.
fn ended_line(short: &str, notes: &[String], state: &RunState) -> String {
    if !notes.is_empty() {
        let which = notes.join(", ");
        return format!("chat ended — note(s) {which} left for the run; `otto note {short} --list` to see what is pending");
    }
    if state.status.is_terminal() {
        return "chat ended — nothing in it reached the run".to_string();
    }
    format!("chat ended — nothing in it reached the run; `otto note {short} \"…\"` to tell it something")
}

/// Run the chat, and wait for it. Attended, it has this terminal. Not, it runs exactly as a wake
/// does — stdin at `/dev/null`, stdout on a pipe, which is what makes claude answer its prompt and
/// exit (`exec`) — and what it says is copied through to this stdout as it comes.
///
/// Ctrl-C is the chat's: the terminal sends SIGINT to its whole foreground group, otto included,
/// and otto dying there would leave a chat with no end in the journal. So otto ignores it until the
/// chat exits — from after the spawn, so the chat itself does not inherit the ignore. A hang-up is
/// the same: when the terminal goes — a window closed, or the web page's pty hung up by `otto serve`
/// — SIGHUP reaches otto too, and otto outlives it to journal the end once the chat has gone.
fn run_chat(argv: &[String], workdir: Option<&Path>, attended: bool) -> Result<(), OttoError> {
    let mut command = std::process::Command::new(&argv[0]);
    command.args(&argv[1..]);
    if let Some(dir) = workdir {
        command.current_dir(dir);
    }
    if !attended {
        command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped());
    }
    let mut child = command.spawn().map_err(|e| OttoError::usage(format!("could not start {}: {e}", argv[0])))?;
    let _quiet = IgnoreSignals::new();
    if let Some(mut said) = child.stdout.take() {
        std::io::copy(&mut said, &mut std::io::stdout())?;
    }
    let status = child.wait()?;
    outcome(status.code())
}

/// How the chat's own exit reads. A hang-up — 128 + SIGHUP — is a chat that ended because its
/// terminal went: a window closed, or End chat in the web page. That is how a chat is meant to
/// end there, not a failure to report.
fn outcome(code: Option<i32>) -> Result<(), OttoError> {
    const HUNG_UP: i32 = 128 + SIGHUP;
    match code {
        Some(0) | Some(HUNG_UP) | None => Ok(()),
        Some(code) => Err(OttoError::new(format!("the chat exited with code {code}"), code)),
    }
}

/// SIGINT and SIGHUP ignored for as long as this lives; whatever they were before, restored after.
/// std has no signal API, and this is the one call otto needs from one, so it is declared rather
/// than a crate.
struct IgnoreSignals([(i32, usize); 2]);

extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
}

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIG_IGN: usize = 1;

impl IgnoreSignals {
    fn new() -> Self {
        // SAFETY: `signal` with SIG_IGN installs no handler code; it only sets a disposition.
        IgnoreSignals([SIGINT, SIGHUP].map(|sig| (sig, unsafe { signal(sig, SIG_IGN) })))
    }
}

impl Drop for IgnoreSignals {
    fn drop(&mut self) {
        for (sig, was) in self.0 {
            // SAFETY: puts back exactly the disposition `new` replaced.
            unsafe {
                signal(sig, was);
            }
        }
    }
}

/// Refuse an `otto state` write made from a chat — `chat` is `CHAT_ENV`'s value, the run the chat
/// is about. Reads pass: a chat orients from `otto state get` and `tail` like a wake does.
pub fn refuse_state_write(command: &crate::cli::StateCommand, chat: Option<&str>) -> Result<(), OttoError> {
    match chat.filter(|run| !run.is_empty()) {
        Some(run) if command.writes() => Err(OttoError::conflict(format!(
            "`otto state` writes are refused in a chat: this is a chat about run {run}, not a wake of it, \
             and nothing in a chat changes the run. To change how it works, leave it a note once the person \
             has said so — `otto note {run} \"…\"`"
        ))),
        _ => Ok(()),
    }
}

/// One wake's transcript, as a chat's opening message lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WakeTranscript {
    wake: u64,
    started: String,
    path: PathBuf,
}

/// What the chat is told about the transcripts its wakes left, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Transcripts {
    listed: Vec<WakeTranscript>,
    /// Wakes with a session on record, past those listed.
    more: usize,
}

/// The transcripts of the run's wakes that can still be found, newest first: each `wake-started`
/// names its session, and `run.json` names the last wake's — the one place a wake from before
/// the journal named them is still on record.
fn wake_transcripts(dir: &Path, state: &RunState) -> Transcripts {
    let mut sessions: Vec<(u64, String, String)> = Vec::new();
    let journal = crate::state::links::read_to_string(dir.join("journal.jsonl")).unwrap_or_default();
    for line in journal.lines().filter(|l| l.contains("\"wake-started\"")) {
        let Some(line) = crate::core::parse_line(line) else { continue };
        let v = &line.value;
        if let (Some(n), Some(session)) = (v["wake"].as_u64(), v["session"].as_str()) {
            sessions.push((n, v["ts"].as_str().unwrap_or_default().to_string(), session.to_string()));
        }
    }
    if let Some(wake) = &state.wake {
        if let Some(session) = wake.session.as_ref().filter(|_| !sessions.iter().any(|(n, ..)| *n == wake.n as u64)) {
            sessions.push((wake.n as u64, wake.started_at.to_string(), session.clone()));
        }
    }
    sessions.sort_by_key(|s| std::cmp::Reverse(s.0));
    let mut found = Transcripts::default();
    for (i, (wake, started, session)) in sessions.iter().enumerate() {
        if found.listed.len() == TRANSCRIPTS_LISTED {
            found.more = sessions.len() - i;
            break;
        }
        if let Some(path) = crate::runner::current().find_transcript(&state.id, session) {
            found.listed.push(WakeTranscript { wake: *wake, started: started.clone(), path });
        }
    }
    found
}

/// The ids of the notes left since `since`, read from the journal — so a note a wake delivered
/// while the chat was still open counts as much as one still waiting.
fn notes_left_since(dir: &Path, since: Timestamp) -> Vec<String> {
    let journal = crate::state::links::read_to_string(dir.join("journal.jsonl")).unwrap_or_default();
    journal
        .lines()
        .filter(|l| l.contains("\"note-added\""))
        .filter_map(crate::core::parse_line)
        .filter(|line| line.at.is_some_and(|at| at >= since.dt()))
        .filter_map(|line| line.value["note"].as_str().map(str::to_string))
        .collect()
}

/// A chat's first message: which run, where it is, whether a wake is working, the transcripts —
/// and the person's question, or a request to say where things stand. Paths, not contents, as for
/// a wake (`wake::prompt`): the chat reads what a question needs.
struct Opening<'a> {
    state: &'a RunState,
    dir: &'a Path,
    short: &'a str,
    working: bool,
    transcripts: Transcripts,
    question: Option<&'a str>,
    /// What the person is looking at, when the web page said (`--about`).
    about: Option<&'a str>,
    /// The folders this chat may edit (`otto chat-edits`), as the person would write them.
    edits: &'a [String],
    /// The folders it would have edited but for a wake working now.
    held_back: &'a [String],
    attended: bool,
}

impl Opening<'_> {
    fn text(&self) -> String {
        let s = self.state;
        let short = self.short;
        let mut out = format!(
            "A chat about run `{label}` — you are not a wake of it; follow your instructions for a chat.\n\n\
             Its directory is `{dir}`: `run.json`, `handoff.md`, `journal.jsonl` (`otto logs {short}`), `gates/`, \
             `notes/`, `messages/`, `outputs/` and `artifacts/`. Use `{short}` for the run in any otto command.\n",
            label = crate::paths::label(&s.id, &s.display_name()),
            dir = self.dir.display(),
        );
        if self.working {
            if let Some(wake) = &s.wake {
                out.push_str(&format!(
                    "\nWake {} is working on it now, since {}: what is on disk may change while you talk. \
                     `otto attach {short}` follows what it is doing.\n",
                    wake.n, wake.started_at
                ));
            }
        } else if s.status.is_terminal() {
            out.push_str(&format!("\nIt is over — {:?}. No wake will read a note left now.\n", s.status));
        }
        let t = &self.transcripts;
        if t.listed.is_empty() {
            out.push_str("\nNo wake's transcript can be found — none has run, or a sandbox hides `~/.claude`.\n");
        } else {
            out.push_str("\nWhat its wakes did, in their own words — each one's session transcript, newest first:\n\n");
            for w in &t.listed {
                out.push_str(&format!("- wake {}, started {} — `{}`\n", w.wake, w.started, w.path.display()));
            }
            if t.more > 0 {
                out.push_str(&format!(
                    "\n{} earlier wake(s) are not listed: the `session` on each `wake-started` line in the journal is the \
                     name of its transcript (`<session>.jsonl`), next to these.\n",
                    t.more
                ));
            }
        }
        out.push('\n');
        if !self.edits.is_empty() {
            out.push_str(&format!(
                "This chat may edit {}: the person has named {} for what they tell you to be recorded in. \
                 Follow your instructions for a chat that may edit. Edits anywhere else are refused.\n\n",
                self.edits.iter().map(|e| format!("`{e}`")).collect::<Vec<_>>().join(", "),
                if self.edits.len() == 1 { "it" } else { "them" }
            ));
        }
        if !self.held_back.is_empty() {
            out.push_str(&format!(
                "The person has named {} for chats to edit, but a wake is working on the run, so this chat may not: \
                 edits are refused. What they tell you to record is a note this time, unless they would rather end \
                 this chat and open another when the wake has finished.\n\n",
                self.held_back.iter().map(|e| format!("`{e}`")).collect::<Vec<_>>().join(", ")
            ));
        }
        if let Some(about) = self.about {
            out.push_str(&format!(
                "The person is looking at {about} in otto's web page as they talk to you: when they say \"this\" \
                 without saying what, that is what they mean.\n\n"
            ));
        }
        match (self.question, self.attended) {
            (Some(q), true) => out.push_str(&format!("The person asks:\n\n{}\n", q.trim())),
            (Some(q), false) => out.push_str(&format!(
                "There is no terminal: this is the one question, and nobody can reply. The person asks:\n\n{}\n",
                q.trim()
            )),
            (None, _) => out.push_str(&format!(
                "Orient — `otto show {short}` first — then tell the person in a few lines where it stands, and wait for their questions.\n"
            )),
        }
        out
    }
}


/// The journal events the chat app writes. They are otto's own (`apps::OTTO_EVENTS` names them)
/// and read and write exactly as they did as variants of the kernel's `event::Event`, which
/// carries them untagged through `apps::AppEvent`: the tag is still `"event"`, the names the same.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum ChatEvent {
    /// A person opened a chat about the run (`otto chat`). Not a wake: it changes nothing but the
    /// notes the person leaves from it, and the folders it may edit (`otto chat-edits`), named here
    /// when it may, for which it holds the wake lock until it ends.
    ChatStarted {
        session: String,
        launcher: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        edits: Vec<String>,
        /// The chat's number under `chats/`, where its folders' copy is: present when it may edit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat: Option<u32>,
    },
    /// The chat ended. What it used, read from its transcript the way a wake's is — absent when
    /// that can't be read — and the notes left while it was open.
    ChatEnded {
        session: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        turns: Option<u64>,
        #[serde(rename = "inputTokens", skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
        #[serde(rename = "outputTokens", skip_serializing_if = "Option::is_none")]
        output_tokens: Option<u64>,
        #[serde(rename = "cacheRead", skip_serializing_if = "Option::is_none")]
        cache_read: Option<u64>,
        #[serde(rename = "cacheCreation", skip_serializing_if = "Option::is_none")]
        cache_creation: Option<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        notes: Vec<String>,
        /// As on `chat-started`, for a chat that may edit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat: Option<u32>,
        /// The files it changed, as a person writes them; the diff is `chats/<chat>.diff`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        changed: Vec<String>,
    },
    /// The person put back what a chat changed (`otto chat undo`).
    ChatUndone {
        chat: u32,
        files: Vec<String>,
    },
}

impl ChatEvent {
    /// Every event name this enum writes; a test in `doc_examples` keeps it in step.
    pub const NAMES: &[&str] = &["chat-started", "chat-ended", "chat-undone"];
}

/// The command line for a chat about a run: the run's own launcher, sandbox and
/// grants, so a chat sees exactly what its wakes see — and a tail of its own, because a chat is
/// not a wake. A person is there, so there is no `caffeinate`, and permission prompts are theirs
/// to answer — all but otto's own reads (`chat::READS`), and with no terminal (`attended` false),
/// `otto note`; Edit and Write are refused outright, because the work is the wakes' to do; and
/// `CHAT_ENV` is set, so the `otto state` writes a wake makes are refused too. A wake's own
/// pre-approvals are not passed: they were decided for nobody being there.
///
/// `edits` are the folders the person has let this run's chats edit (`chat_edits`). With any,
/// Edit and Write aren't refused: each passes `otto chat-guard` first, a PreToolUse hook that
/// allows an edit inside them without asking and refuses the rest. Should the hook fail to answer,
/// claude's own check stands, and in `manual` mode that asks the person — or, with nobody there,
/// refuses.
pub fn chat_argv(state: &RunState, launcher: &crate::config::LauncherDef, prompt: &str, session_id: &str, attended: bool, edits: &[std::path::PathBuf]) -> Vec<String> {
    // Often the run's working directory already, which `launch` tells the model about once.
    let edit_dirs: Vec<String> = edits.iter().map(|d| d.display().to_string()).collect();
    let mut argv = launcher::launch(state, launcher, &[format!("{}={}", CHAT_ENV, state.id), launcher::session_env(session_id)], prompt, &edit_dirs);
    let mut allowed: Vec<&str> = READS.to_vec();
    if !attended {
        allowed.push(UNATTENDED_NOTE);
    }
    // A person at the chat gets auto mode: manual stopped them at every command of a look round the
    // run. With nobody there, manual — a prompt with no one to answer it is a refusal.
    let mode = if attended { crate::state::PermissionMode::Auto } else { crate::state::PermissionMode::Manual };
    let mut refused: Vec<String> = if edits.is_empty() { REFUSED_TOOLS.iter().map(|t| t.to_string()).collect() } else { vec![] };
    for tool in &state.permission.disallowed_tools {
        if !refused.contains(tool) {
            refused.push(tool.clone());
        }
    }
    let allowed: Vec<String> = allowed.iter().map(|t| t.to_string()).collect();
    let settings = (!edits.is_empty()).then(|| {
        let otto = std::env::current_exe().unwrap_or_else(|_| "otto".into());
        crate::chat_edits::guard_settings(&otto)
    });
    let (model, effort) = crate::config::model_for(launcher);
    argv.extend(crate::runner::current().flags(&crate::runner::Flags {
        session_id,
        mode,
        model: model.as_deref(),
        effort,
        system_prompt: HARNESS,
        allowed: &allowed,
        disallowed: &refused,
        settings: settings.as_deref(),
    }));
    argv
}

#[cfg(test)]
mod argv_tests {
    use super::*;
    use crate::wake::launcher::argv;
    use crate::wake::launcher::tests::{all, claude, joined, nono, state, SID};


    /// A chat's whole command line, built through the registered runner, word for word: guards, the
    /// chat's environment, the launcher, the prompt ahead of every directory (an edit folder that is
    /// already the working directory told once, a new one after it), then the flags, settings last.
    #[test]
    fn a_chat_s_argv_through_the_runner_is_exactly_as_before() {
        let _home = crate::paths::test_support::TempHome::new();
        let mut s = state();
        s.permission.disallowed_tools = vec!["WebFetch".into()];
        let edits = [std::path::PathBuf::from("/w/work"), std::path::PathBuf::from("/work/threads/srx")];
        let argv = chat_argv(&s, &claude(), "about r1", SID, true, &edits);
        let otto = std::env::current_exe().unwrap();
        let home = crate::paths::otto_home().display().to_string();
        let mut expected = launcher::env_guard();
        expected.extend([format!("OTTO_CHAT={}", s.id), format!("OTTO_SESSION_ID={SID}")]);
        expected.extend(
            [
                "claude", "about r1", "--add-dir", &home, "--add-dir", "/w/work", "--add-dir", "/work/threads/srx",
                "--session-id", SID, "--permission-mode", "auto", "--append-system-prompt", HARNESS,
                "--allowed-tools", &READS.join(","), "--disallowed-tools", "WebFetch",
                "--settings", &crate::chat_edits::guard_settings(&otto),
            ]
            .map(String::from),
        );
        assert_eq!(argv, expected);
    }

    /// A chat runs on the config's model and effort, as a wake does.
    #[test]
    fn a_chat_runs_on_the_configs_model_and_effort() {
        let _home = crate::paths::test_support::TempHome::new();
        crate::config::save_model(Some("opus")).unwrap();
        crate::config::save_effort(Some(crate::config::Effort::Medium)).unwrap();
        let line = joined(&chat_argv(&state(), &claude(), "about r1", SID, true, &[]));
        assert!(line.contains(" --model opus --effort medium "), "{line}");
    }

    /// The sandbox wrapper names each session's profile by it, and reads nothing past
    /// its `--`: so a wake and a chat each tell it their session, after the guard and before the launcher,
    /// the same id claude is given.
    #[test]
    fn a_wake_and_a_chat_tell_the_launcher_their_session() {
        for line in [argv(&state(), &nono(), "wake r1", SID), chat_argv(&state(), &nono(), "about r1", SID, true, &[])] {
            let set = line.iter().position(|w| *w == format!("OTTO_SESSION_ID={SID}")).unwrap_or_else(|| panic!("{}", joined(&line)));
            let cleared = line.iter().rposition(|a| a == "-u").unwrap();
            let launcher = line.iter().position(|a| a == "nono").unwrap();
            assert!(cleared < set && set < launcher, "{}", joined(&line));
            assert_eq!(line[line.iter().position(|a| a == "--session-id").unwrap() + 1], SID);
        }
    }

    /// A chat runs where the run's wakes run — the same launcher, sandbox and grants — with the
    /// prompt still ahead of every variadic flag, and nothing of print mode.
    #[test]
    fn a_chat_goes_under_the_runs_launcher_with_the_prompt_first() {
        for launcher in all() {
            let mut s = state();
            s.launcher.repos = vec!["/w/a".into()];
            let argv = chat_argv(&s, &launcher, "about r1", SID, true, &[]);
            let name = &launcher.name;
            let prompt = argv.iter().position(|a| a == "about r1").expect("the prompt must be there");
            for variadic in ["--add-dir", "--allowed-tools", "--disallowed-tools"] {
                let idx = argv.iter().position(|a| a == variadic).unwrap_or_else(|| panic!("{name}: {variadic}"));
                assert!(prompt < idx, "{name}: {variadic} would swallow a prompt that follows it");
            }
            assert!(!argv.iter().any(|a| a == "-p" || a == "--print"), "{name}: a chat must not print");
            let words = launcher.command_words();
            let at = argv.iter().position(|a| a == &words[0]).expect("the launcher is there");
            assert_eq!(&argv[at..at + words.len().min(2)], &words[..words.len().min(2)], "{name}");
            if launcher.grant_flag.is_some() {
                assert!(joined(&argv).contains("/w/a"), "{name}: the repo is granted to a chat as to a wake");
            }
        }
    }

    /// Someone is at the keyboard: no `caffeinate`, otto's own reads pre-approved and no tool a wake
    /// was pre-approved for. Edit and Write are refused whatever the mode, on top of
    /// anything the run refuses.
    #[test]
    fn a_chat_asks_first_and_can_not_edit() {
        let mut s = state();
        s.permission.allowed_tools = vec!["Bash".into()];
        s.permission.disallowed_tools = vec!["WebFetch".into(), "Write".into()];
        let argv = chat_argv(&s, &claude(), "about r1", SID, true, &[]);
        assert_ne!(argv[0], "caffeinate", "a person is there; nothing needs keeping awake");
        let line = joined(&argv);
        assert!(line.contains("--disallowed-tools Edit,Write,NotebookEdit,WebFetch"), "{line}");
        let idx = argv.iter().position(|a| a == "--allowed-tools").unwrap();
        assert_eq!(argv[idx + 1], READS.join(","), "only otto's reads, not a wake's pre-approvals");
        assert!(!argv[idx + 1].contains("otto note *)"), "with a terminal, leaving a note is the person's to approve");
        assert!(line.contains(&format!("--session-id {SID}")), "what a chat used is read back by session id");
        let idx = argv.iter().position(|a| a == "--append-system-prompt").unwrap();
        assert_eq!(argv[idx + 1], HARNESS, "a chat is told it is a chat, not a wake");
    }

    /// A run whose chats may edit a folder: Edit and Write aren't refused, each passes the guard
    /// hook first, the folder is one claude is told about, and the rest stays as it was — otto's
    /// reads only, and whatever the run itself refuses.
    #[test]
    fn a_chat_with_folders_edits_through_the_guard() {
        let mut s = state();
        s.permission.disallowed_tools = vec!["WebFetch".into()];
        let folder = std::path::PathBuf::from("/work/threads/srx");
        let argv = chat_argv(&s, &claude(), "about r1", SID, true, std::slice::from_ref(&folder));
        let line = joined(&argv);
        assert!(line.contains("--disallowed-tools WebFetch"), "the run's own refusals stand: {line}");
        assert!(!line.contains("Edit,Write"), "{line}");
        assert!(line.contains("--add-dir /work/threads/srx"), "{line}");
        let idx = argv.iter().position(|a| a == "--settings").expect("the guard is passed");
        let settings: serde_json::Value = serde_json::from_str(&argv[idx + 1]).unwrap();
        assert!(settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap().ends_with("' chat-guard"));
        let prompt = argv.iter().position(|a| a == "about r1").unwrap();
        let add_dir = argv.iter().rposition(|a| a == "--add-dir").unwrap();
        assert!(prompt < add_dir, "the prompt stays before every --add-dir");
        // Without folders, nothing of it.
        let plain = chat_argv(&s, &claude(), "about r1", SID, true, &[]);
        assert!(!plain.iter().any(|a| a == "--settings"));
        assert!(joined(&plain).contains("--disallowed-tools Edit,Write,NotebookEdit,WebFetch"));
    }

    /// With no terminal nobody can approve a note, so the chat may leave one — the harness says only
    /// when the question asks.
    #[test]
    fn a_chat_with_no_terminal_may_leave_a_note_unasked() {
        let argv = chat_argv(&state(), &claude(), "about r1", SID, false, &[]);
        let idx = argv.iter().position(|a| a == "--allowed-tools").unwrap();
        assert!(argv[idx + 1].ends_with(",Bash(otto note *)"), "{}", argv[idx + 1]);
    }

    /// A person at the chat — the web page's panel, a terminal — gets auto mode, so a look round the
    /// run doesn't stop for approval at every command; one question answered with no terminal stays
    /// manual, so what isn't pre-approved is refused.
    #[test]
    fn a_chat_with_a_person_at_it_opens_in_auto_mode() {
        let attended = joined(&chat_argv(&state(), &claude(), "about r1", SID, true, &[]));
        assert!(attended.contains("--permission-mode auto"), "{attended}");
        let folder = std::path::PathBuf::from("/work/threads/srx");
        let editing = joined(&chat_argv(&state(), &claude(), "about r1", SID, true, std::slice::from_ref(&folder)));
        assert!(editing.contains("--permission-mode auto"), "{editing}");
        let unattended = joined(&chat_argv(&state(), &claude(), "about r1", SID, false, &[]));
        assert!(unattended.contains("--permission-mode manual"), "{unattended}");
    }

    /// `OTTO_CHAT` is set after the guard has cleared it — so a chat has it, whatever started it —
    /// and before the launcher, so it reaches claude and every `otto state` claude runs.
    #[test]
    fn a_chat_is_marked_after_the_guard_and_before_the_launcher() {
        let chat = chat_argv(&state(), &nono(), "about r1", SID, true, &[]);
        let set = chat.iter().position(|a| a == "OTTO_CHAT=r1").expect("the chat is marked with its run");
        let cleared = chat.iter().rposition(|a| a == "-u").unwrap();
        let launcher = chat.iter().position(|a| a == "nono").unwrap();
        assert!(cleared < set && set < launcher, "{}", joined(&chat));
        assert!(!argv(&state(), &nono(), "wake r1", SID).iter().any(|a| a.starts_with("OTTO_CHAT=")), "a wake is never marked");
    }

    #[test]
    fn a_chat_is_not_told_a_run_as_a_wake_is() {
        let chat = chat_argv(&state(), &claude(), "about r1", SID, true, &[]);
        assert!(!chat.iter().any(|w| w.starts_with("OTTO_RUN_ID=")), "a chat is not a wake: {chat:?}");
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;

    fn state_command(words: &[&str]) -> crate::cli::StateCommand {
        let mut argv = vec!["otto", "state"];
        argv.extend(words);
        match Cli::try_parse_from(argv).expect("parses").command {
            crate::cli::Command::State { command } => command,
            other => panic!("not a state command: {other:?}"),
        }
    }

    /// A chat can read the run the way a wake orients, and cannot write it, by any `otto state`.
    #[test]
    fn a_chat_reads_through_otto_state_and_never_writes() {
        for read in [&["get", "7"][..], &["tail", "7"], &["list"], &["due"], &["locks"]] {
            assert!(refuse_state_write(&state_command(read), Some("7")).is_ok(), "{read:?} is a read");
        }
        for write in [
            &["set-phase", "7", "--phase", "x"][..],
            &["handoff", "7", "--stdin"],
            &["log", "7", "--event", "cycle", "--message", "x"],
            &["message", "7", "--kind", "update", "--title", "x", "--body", "x"],
            &["assign", "7", "--file", "x"],
        ] {
            let err = refuse_state_write(&state_command(write), Some("7")).expect_err(&format!("{write:?} is a write"));
            assert_eq!(err.code, 2);
            assert!(err.to_string().contains("otto note 7"), "the refusal says what to do instead: {err}");
        }
    }

    /// Outside a chat — every wake — nothing is refused; an empty value is no chat either.
    #[test]
    fn outside_a_chat_every_write_goes_through() {
        let write = state_command(&["set-phase", "7", "--phase", "x"]);
        assert!(refuse_state_write(&write, None).is_ok());
        assert!(refuse_state_write(&write, Some("")).is_ok());
    }

    fn journal(dir: &Path, lines: &[serde_json::Value]) {
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        std::fs::write(dir.join("journal.jsonl"), text.join("\n") + "\n").unwrap();
    }

    /// Writes an empty transcript for `session` where claude would leave one.
    fn transcript_for(session: &str) -> PathBuf {
        let dir = crate::paths::claude_projects_dir().join("-w-work");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{session}.jsonl"));
        std::fs::write(&path, "{}\n").unwrap();
        path
    }

    /// Every wake the journal names a session for is listed, newest first, as long as its
    /// transcript is still there; `run.json`'s last wake counts once, journal or not.
    #[test]
    fn transcripts_are_found_from_the_journal_and_the_last_wake() {
        let _home = crate::paths::test_support::TempHome::new();
        let dir = tempfile::tempdir().unwrap();
        let one = transcript_for("11111111-1111-4111-8111-111111111111");
        let three = transcript_for("33333333-3333-4333-8333-333333333333");
        journal(
            dir.path(),
            &[
                serde_json::json!({"ts": "2026-10-01T09:00:00Z", "event": "wake-started", "wake": 1, "session": "11111111-1111-4111-8111-111111111111"}),
                serde_json::json!({"ts": "2026-10-01T10:00:00Z", "event": "wake-started", "wake": 2, "session": "22222222-2222-4222-8222-222222222222"}),
            ],
        );
        let mut state = crate::state::test_run_state("r1");
        state.wake = Some(crate::state::Wake {
            n: 3,
            started_at: Timestamp::now(),
            deadline_at: Timestamp::now(),
            launcher: "claude".into(),
            pid: None,
            session: Some("33333333-3333-4333-8333-333333333333".into()),
            outcome: None,
        });
        let found = wake_transcripts(dir.path(), &state);
        let listed: Vec<(u64, &Path)> = found.listed.iter().map(|w| (w.wake, w.path.as_path())).collect();
        assert_eq!(listed, vec![(3, three.as_path()), (1, one.as_path())], "wake 2's transcript is gone, so it is not listed");
        assert_eq!(found.more, 0);
    }

    /// A long run lists its newest wakes and says how many more there are, rather than all of them.
    #[test]
    fn a_long_run_lists_its_newest_wakes() {
        let _home = crate::paths::test_support::TempHome::new();
        let dir = tempfile::tempdir().unwrap();
        let lines: Vec<serde_json::Value> = (1..=14u32)
            .map(|n| {
                let session = crate::wake::transcript::session_id("r1", n, "2026-10-01T09:00:00Z");
                transcript_for(&session);
                serde_json::json!({"ts": "2026-10-01T09:00:00Z", "event": "wake-started", "wake": n, "session": session})
            })
            .collect();
        journal(dir.path(), &lines);
        let found = wake_transcripts(dir.path(), &crate::state::test_run_state("r1"));
        assert_eq!(found.listed.iter().map(|w| w.wake).collect::<Vec<_>>(), (5..=14).rev().collect::<Vec<_>>());
        assert_eq!(found.more, 4);
    }

    #[test]
    fn the_notes_a_chat_left_are_the_ones_added_while_it_was_open() {
        let dir = tempfile::tempdir().unwrap();
        journal(
            dir.path(),
            &[
                serde_json::json!({"ts": "2026-10-01T09:00:00Z", "event": "note-added", "note": "1", "file": "notes/001.md", "standing": false}),
                serde_json::json!({"ts": "2026-10-01T10:00:00Z", "event": "chat-started", "session": "s", "launcher": "claude"}),
                serde_json::json!({"ts": "2026-10-01T10:05:00Z", "event": "note-added", "note": "2", "file": "notes/002.md", "standing": true}),
            ],
        );
        let since = Timestamp::at(crate::clock::parse_iso("2026-10-01T10:00:00Z").unwrap());
        assert_eq!(notes_left_since(dir.path(), since), vec!["2".to_string()]);
    }

    fn opening<'a>(state: &'a RunState, dir: &'a Path) -> Opening<'a> {
        Opening {
            state,
            dir,
            short: "7",
            working: false,
            transcripts: Transcripts::default(),
            question: None,
            about: None,
            edits: &[],
            held_back: &[],
            attended: true,
        }
    }

    /// A chat that may edit is told where, and to follow its instructions for that.
    #[test]
    fn the_opening_names_the_folders_a_chat_may_edit() {
        let state = crate::state::test_run_state("7");
        let plain = opening(&state, Path::new("/r")).text();
        assert!(!plain.contains("may edit"), "{plain}");
        let folders = vec!["~/workspace/threads/srx".to_string()];
        let text = Opening { edits: &folders, ..opening(&state, Path::new("/r")) }.text();
        assert!(text.contains("This chat may edit `~/workspace/threads/srx`"), "{text}");
        assert!(text.contains("Edits anywhere else are refused"), "{text}");
    }

    /// A chat that may edit holds the wake lock while it lives, and says on the record that it is a
    /// chat: a wake is refused, and told why. Ended, the lock is free for the wake that waited.
    #[test]
    fn a_chat_that_may_edit_holds_back_its_wakes_until_it_ends() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-hold", "a goal").unwrap();
        let folders = vec![PathBuf::from("/somewhere")];
        let held = hold("c-hold", &folders, false, false).unwrap();
        assert!(matches!(held, Hold::Edits(_)));
        assert!(LockLiveness.probe("c-hold").is_busy());
        assert!(crate::liveness::held_by_chat("c-hold"));
        let refused = crate::liveness::WakeLock::acquire("c-hold").expect_err("a wake waits for the chat");
        assert_eq!(refused.code, 2);
        assert!(refused.message.contains("a chat that may edit is open"), "{}", refused.message);
        let again = hold("c-hold", &folders, false, false).err().expect("one chat that may edit at a time");
        assert!(again.message.contains("--read-only"), "{}", again.message);
        assert!(matches!(hold("c-hold", &folders, true, false).unwrap(), Hold::None), "a read-only chat holds nothing");
        drop(held);
        assert!(!LockLiveness.probe("c-hold").is_busy());
        let _wake = crate::liveness::WakeLock::acquire("c-hold").expect("free once the chat has ended");
        assert!(!crate::liveness::held_by_chat("c-hold"), "the wake's record replaces the chat's");
    }

    /// Nothing to edit, or only asking, or a dry run: nothing held.
    #[test]
    fn a_chat_with_nothing_to_edit_holds_nothing() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-none", "a goal").unwrap();
        let folders = [PathBuf::from("/somewhere")];
        for (edits, read_only, dry_run) in [(&[][..], false, false), (&folders[..], true, false), (&folders[..], false, true)] {
            assert!(matches!(hold("c-none", edits, read_only, dry_run).unwrap(), Hold::None));
            assert!(!LockLiveness.probe("c-none").is_busy());
        }
    }

    /// A wake already working keeps the run: the chat only reads, and is told why.
    #[test]
    fn a_chat_opened_while_a_wake_works_only_reads() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-busy", "a goal").unwrap();
        let _wake = crate::liveness::WakeLock::acquire("c-busy").unwrap();
        assert!(matches!(hold("c-busy", &[PathBuf::from("/somewhere")], false, false).unwrap(), Hold::WakeWorking));
        let state = crate::state::test_run_state("7");
        let folders = vec!["~/workspace/threads/srx".to_string()];
        let text = Opening { held_back: &folders, working: true, ..opening(&state, Path::new("/r")) }.text();
        assert!(!text.contains("This chat may edit"), "{text}");
        assert!(text.contains("named `~/workspace/threads/srx` for chats to edit, but a wake is working"), "{text}");
    }

    /// `otto note --now` from inside a chat that holds the lock can't start a wake against it: it
    /// says so, and leaves the chat to start one as it ends — once.
    #[test]
    fn a_wake_asked_for_during_the_chat_is_left_for_its_end() {
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("c-note", "a goal").unwrap();
        let dir = crate::paths::run_dir("c-note").unwrap();
        let held = hold("c-note", &[PathBuf::from("/somewhere")], false, false).unwrap();
        let state = crate::state::read_run("c-note").unwrap();
        let why = crate::core::why_not_wake_for_note(&state, true).expect("not now");
        assert!(why.contains("when the chat ends"), "{why}");
        assert!(crate::core::note_delivery(&state, true, false).contains("after the chat"));
        drop(held);
        assert!(wake_asked_for(&dir));
        assert!(!wake_asked_for(&dir), "asked for once, started once");
        // A wake working is no chat: nothing is left for a chat to start.
        let _wake = crate::liveness::WakeLock::acquire("c-note").unwrap();
        assert_eq!(crate::core::why_not_wake_for_note(&state, true).as_deref(), Some("a wake is already running"));
        assert!(!wake_asked_for(&dir));
    }

    /// What the web page was showing comes before the question, so "this" in it is that.
    #[test]
    fn the_opening_says_what_the_person_is_looking_at() {
        let state = crate::state::test_run_state("7");
        let dir = Path::new("/r");
        let plain = opening(&state, dir).text();
        assert!(!plain.contains("is looking at"), "{plain}");
        let about = Opening { about: Some("change 7/2"), question: Some("Why is this so big?"), ..opening(&state, dir) };
        let text = about.text();
        let looking = text.find("The person is looking at change 7/2").expect(&text);
        assert!(looking < text.find("The person asks:").unwrap(), "{text}");
    }

    #[test]
    fn a_chat_hung_up_ended_as_meant_and_any_other_failure_is_said() {
        assert!(outcome(Some(0)).is_ok());
        assert!(outcome(None).is_ok(), "ended by a signal claude didn't catch");
        assert!(outcome(Some(129)).is_ok(), "hung up: End chat, or a closed window");
        assert_eq!(outcome(Some(2)).unwrap_err().code, 2);
    }

    #[test]
    fn about_is_an_option_of_chat() {
        let crate::cli::Command::Chat(args) = Cli::parse_from(["otto", "chat", "7", "--about", "work item build"]).command else {
            panic!("not a chat");
        };
        assert_eq!(args.about.as_deref(), Some("work item build"));
        assert_eq!(args.question, None, "--about is not the question");
    }

    /// The opening names the run and its directory, and with no question asks for where it stands.
    #[test]
    fn the_opening_says_which_run_and_where_it_is() {
        let state = crate::state::test_run_state("7");
        let text = opening(&state, Path::new("/home/.otto/runs/7")).text();
        assert!(text.contains("you are not a wake"), "{text}");
        assert!(text.contains("`/home/.otto/runs/7`"), "{text}");
        assert!(text.contains("otto show 7"), "with nothing asked, it orients and says where it stands: {text}");
        assert!(text.contains("No wake's transcript can be found"), "{text}");
    }

    /// A question asked with no terminal is the only one, and the chat is told nobody can reply.
    #[test]
    fn a_question_with_no_terminal_is_answered_once() {
        let state = crate::state::test_run_state("7");
        let dir = Path::new("/r");
        let asked = Opening { question: Some("Why did it skip e2e?"), ..opening(&state, dir) };
        let text = asked.text();
        assert!(text.ends_with("The person asks:\n\nWhy did it skip e2e?\n"), "{text}");
        assert!(!text.contains("no terminal"), "{text}");
        let scripted = Opening { question: Some("Why did it skip e2e?"), attended: false, ..opening(&state, dir) };
        assert!(scripted.text().contains("There is no terminal: this is the one question"), "{}", scripted.text());
    }

    #[test]
    fn the_opening_lists_transcripts_and_says_how_many_more() {
        let state = crate::state::test_run_state("7");
        let listed = vec![WakeTranscript { wake: 12, started: "2026-10-18T09:00:00Z".into(), path: "/t/12.jsonl".into() }];
        let with = Opening { transcripts: Transcripts { listed, more: 11 }, ..opening(&state, Path::new("/r")) };
        let text = with.text();
        assert!(text.contains("- wake 12, started 2026-10-18T09:00:00Z — `/t/12.jsonl`"), "{text}");
        assert!(text.contains("11 earlier wake(s) are not listed"), "{text}");
    }

    /// A finished run is still worth asking about, but a note left for it is read by nobody.
    #[test]
    fn a_finished_run_says_no_note_will_be_read() {
        let mut state = crate::state::test_run_state("7");
        state.status = crate::state::Status::Done;
        let text = opening(&state, Path::new("/r")).text();
        assert!(text.contains("It is over — Done. No wake will read a note left now."), "{text}");
        assert_eq!(ended_line("7", &[], &state), "chat ended — nothing in it reached the run");
    }

    #[test]
    fn the_end_of_a_chat_says_what_reached_the_run() {
        let state = crate::state::test_run_state("7");
        assert!(ended_line("7", &["3".into(), "4".into()], &state).contains("note(s) 3, 4 left for the run"));
        assert!(ended_line("7", &[], &state).contains("`otto note 7 \"…\"`"));
    }
}
