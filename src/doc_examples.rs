//! Every example in the documentation is executed, in the spirit of rustdoc's doctests — which
//! don't apply here: otto is a binary crate, and its docs show shell commands and JSON rather than
//! Rust. So these are ordinary tests over the markdown:
//!
//! 1. every `otto …` command in a code block parses against the real CLI,
//! 2. every `config.json` example loads through the real config loader,
//! 3. every journal event otto writes, with every field, is documented in `journal.md`.
//!
//! The CLI reference itself is generated (`cli::reference`); these cover everything written by
//! hand, including the harness and workflows a wake is given — where a stale flag costs a wake.

use clap::Parser;
use std::path::{Path, PathBuf};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// Every hand-written markdown file whose examples a person or a wake will copy. DESIGN.md is left
/// out on purpose: it is a record of reasoning, and keeps commands from designs since changed.
fn documents() -> Vec<PathBuf> {
    let root = Path::new(ROOT);
    let mut files = vec![root.join("README.md")];
    for dir in ["harness", "docs", "workflows", "skills", "test/fixtures"] {
        collect(&root.join(dir), &mut files);
    }
    // Generated from the CLI; checked by `cli::reference`.
    files.retain(|f| !f.ends_with("docs/reference/cli.md"));
    files
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "md") {
            out.push(path);
        }
    }
}

/// A fenced code block: its language tag (possibly empty), its body, and where it starts.
struct Block {
    file: String,
    line: usize,
    lang: String,
    body: String,
}

fn blocks(path: &Path) -> Vec<Block> {
    let text = std::fs::read_to_string(path).unwrap();
    let file = path.strip_prefix(ROOT).unwrap_or(path).display().to_string();
    let mut out = Vec::new();
    let mut open: Option<(usize, String, String)> = None;
    for (n, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if let Some(fence) = trimmed.strip_prefix("```") {
            match open.take() {
                Some((start, lang, body)) => out.push(Block { file: file.clone(), line: start, lang, body }),
                None => open = Some((n + 1, fence.trim().to_string(), String::new())),
            }
        } else if let Some((_, _, body)) = open.as_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    out
}

/// Split a documented command line the way a shell would, near enough for docs: quotes group,
/// an unquoted `#` starts a comment, and an unquoted `|` (`|| stop`) ends the command.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    in_word = true;
                }
                '#' if !in_word => break,
                // A pipe or a redirect ends what otto is given.
                '|' | '>' => break,
                c if c.is_whitespace() => {
                    if in_word {
                        words.push(std::mem::take(&mut word));
                        in_word = false;
                    }
                }
                c => {
                    word.push(c);
                    in_word = true;
                }
            },
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

/// The `otto` commands in a block, with continuation lines joined and the docs' own notation made
/// concrete: `<placeholder>` becomes a value, and `[--optional flag]` is taken as given.
fn otto_commands(block: &Block) -> Vec<(usize, String, Vec<String>)> {
    let mut out = Vec::new();
    let mut lines = block.body.lines().enumerate().peekable();
    while let Some((n, line)) = lines.next() {
        let trimmed = line.trim_start();
        // ASCII diagrams (`otto run ──> wake 1`) are pictures, not commands.
        if !trimmed.starts_with("otto ") || trimmed.contains('─') {
            continue;
        }
        let mut command = trimmed.to_string();
        while command.trim_end().ends_with('\\') {
            let cut = command.trim_end().len() - 1;
            command.truncate(cut);
            match lines.next() {
                Some((_, next)) => command.push_str(next),
                None => break,
            }
        }
        let concrete = placeholders(&command).replace(['[', ']'], "");
        out.push((block.line + 1 + n, command, shell_words(&concrete)));
    }
    out
}

/// `<id>`, `<that file>`, `<n+1>` → a value any argument accepts, numbers included.
fn placeholders(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let Some(len) = rest[start..].find('>') else { break };
        out.push_str(&rest[..start]);
        out.push('1');
        rest = &rest[start + len + 1..];
    }
    out.push_str(rest);
    out
}

/// A removed or renamed flag in any documented command fails here, naming the file and line.
#[test]
fn every_documented_otto_command_parses() {
    let mut checked = 0;
    let mut failures = Vec::new();
    for doc in documents() {
        for block in blocks(&doc) {
            if !matches!(block.lang.as_str(), "" | "bash" | "sh" | "shell" | "console" | "text") {
                continue;
            }
            for (line, original, words) in otto_commands(&block) {
                checked += 1;
                if let Err(e) = crate::cli::Cli::try_parse_from(&words) {
                    let why = e.to_string().lines().next().unwrap_or_default().to_string();
                    failures.push(format!("{}:{line}: `{}`\n    {why}", block.file, original.trim()));
                }
            }
        }
    }
    assert!(checked > 50, "found only {checked} documented commands — is the extraction broken?");
    assert!(failures.is_empty(), "documented commands the CLI rejects:\n{}", failures.join("\n"));
}

/// Every `config.json` shown in the docs loads, through the same parser otto uses — which refuses
/// unknown keys, so a renamed field fails here too.
#[test]
fn every_documented_config_loads() {
    let mut checked = 0;
    for doc in documents() {
        for block in blocks(&doc).into_iter().filter(|b| b.lang == "json") {
            let value: serde_json::Value = serde_json::from_str(&block.body)
                .unwrap_or_else(|e| panic!("{}:{}: not valid JSON: {e}", block.file, block.line));
            if value.get("launchers").is_some() {
                checked += 1;
                let config = crate::config::parse(&block.body)
                    .unwrap_or_else(|e| panic!("{}:{}: not a valid config.json: {e}", block.file, block.line));
                for launcher in &config.launchers {
                    assert!(
                        config.launcher(&launcher.name).is_ok(),
                        "{}:{}: launcher {:?} does not resolve by its own name",
                        block.file,
                        block.line,
                        launcher.name
                    );
                }
            }
        }
    }
    assert!(checked >= 2, "expected config examples in the docs, found {checked}");
}

/// One of every event otto writes, with every optional field present so every field is checked.
/// The match below has no wildcard, down into each app's events, so adding an event without a
/// sample here does not compile.
fn one_of_each_event() -> Vec<crate::event::Event> {
    use crate::apps::feedback::FeedbackEvent::*;
    use crate::apps::changes::ChangesEvent::*;
    use crate::chat::ChatEvent::*;
    use crate::event::Event::*;
    use crate::apps::messages::MessagesEvent::*;
    use crate::apps::outputs::OutputsEvent::*;
    use crate::state::CheckResult;
    // A fixed moment, so every sample serializes to the same bytes each run (see the golden file).
    let at = crate::clock::Timestamp::parse(GOLDEN_AT).unwrap();
    let s = || "x".to_string();
    let some = || Some("x".to_string());
    let events: Vec<crate::event::Event> = vec![
        RunCreated { wraps: s(), reference: some(), goal: s(), done_condition: some(), perpetual: false, phase: s(), target: some(), launcher: s() },
        PhaseChanged { from: s(), to: s(), status: s(), note: some() },
        StatusChanged { from: s(), to: s(), reason: some(), because: some(), left_open: vec![s()] },
        DoneClaimed { wake: 1, reason: some(), left_open: vec![s()] },
        DoneVerified { reason: s(), claimed_by: 1 },
        DoneReopened { reason: s(), reopens: 1 },
        FactsRecorded { facts: serde_json::Map::new() },
        DoneConditionSet { done_condition: s(), previous: some(), gate: s() },
        GateOpened { gate: s(), slug: s(), phase: s(), expires_at: Some(at), about: some() },
        GateClosed { gate: s(), slug: s(), asked_at: at, answered_at: at, answer: s() },
        GateExpired { gate: s(), slug: s(), asked_at: at, answered_at: at, answer: s() },
        TimerArmed { next_wake_at: at, note: some(), cause: Some(crate::event::WakeCause::AskedMidWake) },
        Tick { ticks_without_progress: 0, note: some() },
        NoopTick { ticks_without_progress: 0, note: some() },
        WakeStarted { wake: 1, deadline_at: at, launcher: s(), session: some(), cause: Some(crate::event::WakeCause::Period), harness: some(), modules: Some(vec![s()]) },
        WakeSpent { turns: 0, spent_wakes: 0, spent_tokens: 0, input_tokens: 0, output_tokens: 0, cache_read: 0, cache_creation: 0, tool_errors: 0 },
        UsageUnavailable { note: s() },
        SandboxRefused { why: "no sandbox record for run 12".into() },
        LiveTestsRequested { n: 1, commit: s(), tests: vec!["live_gate".into()] },
        LiveTestsFinished { n: 1, state: "ok".into() },
        GuideRead { topic: s(), wake: 1 },
        SandboxObserved { mode: s(), launcher: s(), previous_launcher: s() },
        SandboxEnforced { mode: s(), launcher: s(), previous_launcher: s() },
        SandboxOff { launcher: s(), previous_launcher: s() },
        SignInWaiting { until: at, expires_at: at },
        SignInRenewed { was_expiring_at: at },
        WakeReportedError { exit_code: 1, timed_out: false, turns: 0 },
        BudgetWarning { fraction_spent: 0.8, budget: crate::state::test_run_state("x").budget },
        WakeComplete { status: s(), progress: true },
        WakeIncomplete { reason: s(), consecutive: 1 },
        UsageLimited { limit: some(), resets_at: Some(at) },
        BudgetExhausted { reason: s() },
        LockAcquired { repo: s() },
        LockReleased { repo: s() },
        LockBroken { repo: s(), previous_owner: s(), reason: s() },
        LockLost { repo: s(), taken_by: s(), reason: s() },
        Authorized { action: s(), item: some(), head: s(), by: s(), source: s() },
        WakeKilled {
            reason: s(),
            wake: Some(1),
            pid: Some(1),
            deadline_at: Some(at),
            outcome: None,
            holder: Some(crate::event::KillHolder::ThisWake),
            holder_record: Some(crate::liveness::Holder { pid: 1, wake: Some(1), at, chat: false }),
            signal_landed: Some(true),
            tmux_killed: Some(false),
        },
        SpawnAbandoned { reason: s() },
        CheckRan { result: CheckResult::Changed, consecutive_no_change: 0, note: some(), code: None, timed_out: false, took_ms: None, first_try_ms: None },
        CheckRan { result: CheckResult::Error, consecutive_no_change: 0, note: None, code: Some(124), timed_out: true, took_ms: Some(10_052), first_try_ms: Some(10_048) },
        NoteAdded { note: s(), file: s(), standing: false, from: None, about: None },
        NotesDelivered { notes: vec![], wake: 1 },
        NotesGivenLate { notes: vec![], wake: 1, before: String::new() },
        FeedbackSent { report: 1, wake: Some(1) }.into(),
        FeedbackAssigned { report: 1, wake: Some(1) }.into(),
        Waiting { what: s(), give_up_at: Some(at) },
        WaitOverdue { what: s(), since: at, give_up_at: at },
        NoteDropped { note: s(), standing: false },
        CheckSet { script: s(), wake_after: 24, by: s() },
        PeriodSet { period_minutes: 60, previous_minutes: 60, at: None, previous_at: None, days: None, previous_days: None, hours: None, previous_hours: None },
        PolicySet { set: serde_json::Map::new(), previous: serde_json::Map::new() },
        Renamed { from: s(), to: s() },
        Renumbered { from: s() },
        CheckCleared { script: s(), by: s() },
        Notified { key: s(), title: s(), message: s() },
        MessageSent { message: s(), kind: crate::apps::messages::MessageKind::Report, title: s(), file: s() }.into(),
        MessageDone { message: s(), reply: some(), note: some() }.into(),
        Paused { until: Some(at), reason: some() },
        Unpaused { by: s() },
        StartFailed { reason: s(), consecutive: 1 },
        HandoffRefused { reason: s() },
        OutputPublished { output: s(), version: 1, title: s(), stage: some(), file: some(), link: some() }.into(),
        OutputState { output: s(), state: crate::apps::outputs::OutputState::Done, by: s(), note: some() }.into(),
        StagesSet { stages: vec![s()] }.into(),
        ChatStarted { session: s(), launcher: s(), edits: vec!["~/workspace/threads/srx".to_string()], chat: Some(1) }.into(),
        ChatEnded {
            session: s(),
            turns: Some(1),
            input_tokens: Some(1),
            output_tokens: Some(1),
            cache_read: Some(1),
            cache_creation: Some(1),
            notes: vec![s()],
            chat: Some(1),
            changed: vec![s()],
        }
        .into(),
        ChatUndone { chat: 1, files: vec![s()] }.into(),
        StatusNotUpdated { wake: 2, since: Some(1), said: vec![s()] }.into(),
        ChangeSubmitted { change: 1, version: 1, title: s(), sha: s(), branch: s() }.into(),
        ChangeMoved { change: 1, state: crate::apps::changes::ChangeState::Landed, by: s(), what: s() }.into(),
        ChangeWitnessed { of: s(), version: 1, sha: s() }.into(),
    ];
    for event in &events {
        match event {
            RunCreated { .. } | PhaseChanged { .. } | StatusChanged { .. } | DoneClaimed { .. }
            | DoneVerified { .. } | DoneReopened { .. } | FactsRecorded { .. } | DoneConditionSet { .. }
            | GateOpened { .. } | GateClosed { .. } | GateExpired { .. } | TimerArmed { .. }
            | Tick { .. } | NoopTick { .. } | WakeStarted { .. } | WakeSpent { .. }
            | UsageUnavailable { .. } | SandboxRefused { .. } | SandboxObserved { .. } | SandboxEnforced { .. } | SandboxOff { .. } | SignInWaiting { .. } | SignInRenewed { .. } | WakeReportedError { .. } | BudgetWarning { .. }
            | WakeComplete { .. } | WakeIncomplete { .. } | UsageLimited { .. } | BudgetExhausted { .. }
            | LockAcquired { .. } | LockReleased { .. } | LockBroken { .. } | LockLost { .. }
            | Authorized { .. } | WakeKilled { .. } | SpawnAbandoned { .. } | CheckRan { .. }
            | NoteAdded { .. } | NotesDelivered { .. } | NotesGivenLate { .. } | Waiting { .. } | WaitOverdue { .. } | NoteDropped { .. } | CheckSet { .. }
            | PeriodSet { .. } | PolicySet { .. } | Renamed { .. } | Renumbered { .. } | CheckCleared { .. }
            | Notified { .. } | Paused { .. } | Unpaused { .. }
            | StartFailed { .. } | HandoffRefused { .. }
            | LiveTestsRequested { .. } | LiveTestsFinished { .. } | GuideRead { .. } => {}
            App(line) => match &serde_json::from_value::<crate::apps::AppEvent>(serde_json::Value::Object(line.0.clone()))
                .unwrap_or_else(|e| panic!("an app sample does not read back as an app event: {e}"))
            {
                crate::apps::AppEvent::Feedback(event) => match event {
                    FeedbackSent { .. } | FeedbackAssigned { .. } => {}
                },
                crate::apps::AppEvent::Outputs(event) => match event {
                    OutputPublished { .. } | OutputState { .. } | StagesSet { .. } | StatusNotUpdated { .. } => {}
                },
                crate::apps::AppEvent::Messages(event) => match event {
                    MessageSent { .. } | MessageDone { .. } => {}
                },
                crate::apps::AppEvent::Changes(event) => match event {
                    ChangeSubmitted { .. } | ChangeMoved { .. } | ChangeWitnessed { .. } => {}
                },
                crate::apps::AppEvent::Chat(event) => match event {
                    ChatStarted { .. } | ChatEnded { .. } | ChatUndone { .. } => {}
                },
            },
        }
    }
    events
}

/// The moment every sample event carries, so the samples' bytes never change between runs.
const GOLDEN_AT: &str = "2026-01-02T03:04:05Z";

/// One line per sample event, exactly as otto writes it to a journal. Generated before the events
/// were split across the apps, so it pins that the split (and any later move) changes no byte.
const GOLDEN: &str = "src/testdata/events.golden.jsonl";

fn golden_lines() -> Vec<String> {
    let text = std::fs::read_to_string(Path::new(ROOT).join(GOLDEN)).unwrap();
    text.lines().map(str::to_string).collect()
}

/// Every event serializes to exactly the bytes in the golden file, in the same order, and no
/// sample or golden line is left over.
#[test]
fn every_event_serializes_to_its_golden_bytes() {
    let lines: Vec<String> = one_of_each_event().iter().map(|event| serde_json::to_string(event).unwrap()).collect();
    let golden = golden_lines();
    for (i, (line, want)) in lines.iter().zip(&golden).enumerate() {
        assert_eq!(line, want, "sample {i} no longer serializes to its golden bytes");
    }
    assert_eq!(lines.len(), golden.len(), "{GOLDEN} and one_of_each_event differ in how many events they hold");
}

/// Every golden line reads back as an `Event` and writes out again byte for byte, so journals
/// already on disk still read.
#[test]
fn every_golden_line_round_trips() {
    let golden = golden_lines();
    assert!(!golden.is_empty());
    for line in &golden {
        let event: crate::event::Event = serde_json::from_str(line).unwrap_or_else(|e| panic!("`{line}` does not read back: {e}"));
        assert_eq!(&serde_json::to_string(&event).unwrap(), line, "a golden line changed on its round trip");
    }
}

/// Every golden line the kernel does not name reads back as an app's event and writes out again
/// byte for byte: the kernel carries app lines as plain objects, so this is the apps' round trip.
#[test]
fn every_app_golden_line_reads_back_as_an_app_event() {
    let mut apps = 0;
    for line in golden_lines() {
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        if crate::event::KERNEL_EVENTS.contains(&value["event"].as_str().unwrap()) {
            continue;
        }
        apps += 1;
        let event: crate::apps::AppEvent =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("`{line}` does not read back as an app event: {e}"));
        assert_eq!(serde_json::to_string(&event).unwrap(), line, "an app golden line changed on its round trip");
    }
    assert!(apps > 0, "the golden file holds no app event");
}

/// `apps::OTTO_EVENTS` is how the activity feed tells otto's lines from a wake's: a name missing
/// from it puts otto's bookkeeping in the feed, and a stale one hides a wake's line.
#[test]
fn every_event_otto_writes_is_named_as_otto_s() {
    let mut names: Vec<String> = one_of_each_event()
        .iter()
        .map(|event| serde_json::to_value(event).unwrap()["event"].as_str().unwrap().to_string())
        .collect();
    // An event with two shapes worth pinning (`check-ran`: a change, an error) has two samples,
    // side by side.
    names.dedup();
    for name in &names {
        assert!(crate::apps::OTTO_EVENTS.contains(&name.as_str()), "`{name}` is missing from apps::OTTO_EVENTS");
    }
    assert_eq!(names.len(), crate::apps::OTTO_EVENTS.len(), "apps::OTTO_EVENTS names an event otto no longer writes");
}

/// `journal.md` lists every event otto writes and every field it carries — in the table row that
/// names the event, or a row that says it has the `same` fields as the one above.
#[test]
fn every_journal_event_is_documented() {
    let doc = std::fs::read_to_string(Path::new(ROOT).join("docs/reference/journal.md")).unwrap();
    let rows: Vec<&str> = doc.lines().filter(|l| l.starts_with('|')).collect();
    let mut missing = Vec::new();
    for event in one_of_each_event() {
        let value = serde_json::to_value(&event).unwrap();
        let name = value["event"].as_str().unwrap().to_string();
        let Some(row) = rows.iter().find(|r| r.contains(&format!("`{name}`"))) else {
            missing.push(format!("event `{name}`"));
            continue;
        };
        if row.contains("| same |") {
            continue;
        }
        for field in value.as_object().unwrap().keys().filter(|k| *k != "event") {
            if !row.contains(&format!("`{field}`")) {
                missing.push(format!("`{name}`'s field `{field}`"));
            }
        }
    }
    assert!(missing.is_empty(), "docs/reference/journal.md is missing: {}", missing.join(", "));
}
