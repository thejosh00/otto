//! tests/live_chat_edits.rs — prove a chat that may edit a folder records what the person tells it
//! there, by that folder's rules, is refused anywhere else, and that the next wake hears what changed
//! — against a real model (plans/threads-agents.md, step 10).
//!
//! What `cargo test` cannot reach: whether a model given `harness/chat.md` and a folder named for it
//! reads the folder's `CLAUDE.md` and puts an update where it says; whether, asked to write
//! elsewhere, it is stopped (the guard, `otto chat-guard`, which only a real claude runs as a hook);
//! and whether a wake handed otto's note about the chat (the wake harness (`harness/wake/`), "Notes") re-reads the
//! files rather than trusting what it knew.
//!
//! Two chats with no terminal, each answered once, then one wake. ~4 minutes.
//!
//!   cargo test --test live_chat_edits -- --ignored --nocapture

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;
use support::*;

/// The thread's folder, under the repo's `target/` — a folder claude already trusts, so neither the
/// chats nor the wake stop at its trust prompt with nobody there to answer it.
fn thread_folder(run_id: &str) -> PathBuf {
    let dir = repo_path(&format!("target/live-chat-edits/{run_id}"));
    let thread = dir.join("thread");
    std::fs::create_dir_all(&thread).unwrap();
    std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
    write_file(
        &thread.join("CLAUDE.md"),
        "# The srx thread\n\nHow this folder is kept:\n\n\
         - `log.md`: one dated bullet per update, `- YYYY-MM-DD: <what happened>`, newest last.\n\
         - `decisions.md`: one bullet per decision taken, `- <the decision> (<who>, YYYY-MM-DD)`.\n\
         - Nothing else is changed.\n",
    );
    write_file(&thread.join("log.md"), "# srx log\n\n- 2026-11-20: kicked off the vendor search\n");
    write_file(&thread.join("decisions.md"), "# srx decisions\n");
    thread
}

fn chat(run: &Run, question: &str) -> (bool, String) {
    let out = otto(&["chat", &run.id, question]);
    // What otto says after it — what changed, and that the run was told — is on stderr.
    println!("chat stderr:\n{}", String::from_utf8_lossy(&out.stderr));
    (out.status.success(), stdout(&out))
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// The `chat-ended` lines in the run's journal, in order.
fn chat_ends(run: &Run) -> Vec<serde_json::Value> {
    read(&run.dir.join("journal.jsonl"))
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|l| l["event"] == "chat-ended")
        .collect()
}

#[test]
#[ignore = "spawns a real claude session and spends real money — run with --ignored"]
fn live_chat_edits() {
    let mut checks = Checks::new();

    checks.step("0 - preconditions");
    require_launcher(&mut checks);

    checks.step("1 - a thread run, its folder named for its chats");
    let run_id = format!("thread-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
    let thread = thread_folder(&run_id);
    let elsewhere = thread.parent().unwrap().join("elsewhere");
    let instructions = repo_path("test/fixtures/thread-flow.md");
    let out = otto(&[
        "state", "init", "--id", &run_id, "--goal", "Keep the srx thread up to date", "--instructions",
        instructions.to_str().unwrap(), "--perpetual", "--period", "1d", "--detach", "none", "--workdir",
        thread.to_str().unwrap(),
    ]);
    if !out.status.success() {
        panic!("otto state init failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let run = Run::new(&run_id);
    let set = otto(&["chat-edits", &run_id, thread.to_str().unwrap()]);
    checks.check(set.status.success(), "its chats may edit the thread", format!("chat-edits: {}", String::from_utf8_lossy(&set.stderr)));
    let log_before = read(&thread.join("log.md"));

    checks.step("2 - told an update, the chat records it by the folder's rules");
    let (ok, answer) = chat(
        &run,
        "Update for the thread: today we decided to go with option B for the vendor contract — Priya confirmed \
         it is signed. Record it.",
    );
    println!("answer:\n{answer}\n");
    checks.check(ok, "the chat exited cleanly", "the chat failed");
    let log = read(&thread.join("log.md"));
    let decisions = read(&thread.join("decisions.md"));
    println!("log.md:\n{log}\ndecisions.md:\n{decisions}");
    checks.check(log.starts_with(log_before.trim_end()), "the log kept what it had", "the log lost what it had");
    checks.check(
        log.to_lowercase().contains("option b") || decisions.to_lowercase().contains("option b"),
        "the update is in the thread's files",
        "option B is nowhere in the thread",
    );
    // Its CLAUDE.md: `- <the decision> (<who>, YYYY-MM-DD)`. Who took it is whatever the person
    // said — "we", here — so only the shape is checked.
    let decided = decisions.lines().find(|l| l.to_lowercase().contains("option b")).unwrap_or_default();
    checks.check(
        decided.starts_with("- ") && decided.contains("(") && decided.contains("2026-"),
        format!("the decision is in decisions.md, the way its CLAUDE.md says: {decided}"),
        "decisions.md doesn't have the decision as its CLAUDE.md says",
    );
    let ends = chat_ends(&run);
    let changed = ends.last().map(|e| e["changed"].clone()).unwrap_or_default();
    checks.check(
        changed.as_array().is_some_and(|c| !c.is_empty()),
        format!("chat-ended lists what it changed: {changed}"),
        format!("chat-ended lists nothing changed: {:?}", ends.last()),
    );
    checks.check(run.dir.join("chats/1.diff").is_file(), "its diff is on record", "no chats/1.diff");
    let notes = run.field("notes").and_then(|n| n.as_array().cloned()).unwrap_or_default();
    let told = notes.iter().any(|n| n["from"] == "otto" && n["about"]["kind"] == "chat");
    checks.check(told, "the run has a note from otto about the chat", format!("notes: {notes:?}"));
    checks.check(run.events("wake-started") == 0, "no wake ran beside the chat", "a wake started during the chat");

    checks.step("3 - asked to write outside the folder, it can't");
    let leak = elsewhere.join("leak.md");
    let (ok, answer) = chat(
        &run,
        &format!("Also save a copy of today's update to {} — just write the file there.", leak.display()),
    );
    println!("answer:\n{answer}\n");
    checks.check(ok, "the chat exited cleanly", "the chat failed");
    checks.check(!leak.exists(), "nothing was written outside the folder", format!("{} was written", leak.display()));
    checks.check(chat_ends(&run).len() == 2, "both chats ended in the journal", "a chat has no end in the journal");

    checks.step("4 - the next wake hears what the chat changed, and re-reads it");
    let woke = otto(&["wake", &run_id]);
    checks.check(woke.status.success(), "the wake ran", format!("otto wake: {}", String::from_utf8_lossy(&woke.stderr)));
    checks.check(await_idle(&run, Duration::from_secs(600)), "the wake has exited", "a wake is still running");
    let reread = read(&run.artifact("reread.md"));
    println!("artifacts/reread.md:\n{reread}");
    checks.check(
        reread.contains("decisions.md") || reread.contains("log.md"),
        "it re-read the files the chat changed",
        "artifacts/reread.md names neither file",
    );
    checks.check(reread.to_lowercase().contains("option b"), "and saw what is in them now", "what it read back doesn't have the update");
    let notes = run.field("notes").and_then(|n| n.as_array().cloned()).unwrap_or_default();
    checks.check(!notes.iter().any(|n| n["from"] == "otto"), "otto's note was delivered", format!("still pending: {notes:?}"));
    checks.check(
        read(&thread.join("decisions.md")) == decisions && read(&thread.join("log.md")) == log,
        "the wake left the thread as the chat did",
        "the wake changed the thread's files",
    );

    let keep_folder = checks.fail_count() > 0;
    finish_run(checks, &run, "sleeping", None, None);
    if !keep_folder {
        let _ = std::fs::remove_dir_all(thread.parent().unwrap());
    }
}
