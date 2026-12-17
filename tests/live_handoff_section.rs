//! tests/live_handoff_section.rs — prove a wake refused `--section` on an earlier wake's handoff
//! is told the command that writes the whole one, and goes straight to it (report 94).
//!
//! What `cargo test` cannot reach: what a real wake does with the refusal. Before, it said only
//! "Write the whole handoff first", and a wake went looking for how (report 94 re-fed the old file
//! by hand). The goal here has a no-op wake update only "This wake did" with `--section`; the
//! handoff on disk is an earlier wake's (an hour old), so otto refuses. Does the refusal name the command, and does the
//! wake then write a whole handoff, with no detour through help or guides, before it finishes?
//!
//! One wake, ~1-2 minutes.
//!
//!   cargo test --test live_handoff_section -- --ignored --nocapture

mod support;

use serde_json::Value;
use std::time::Duration;
use support::*;

fn timeout() -> Duration {
    let secs = std::env::var("OTTO_LIVE_HANDOFF_SECTION_TIMEOUT").ok().and_then(|s| s.parse().ok()).unwrap_or(600);
    Duration::from_secs(secs)
}

const SECTIONS: &[&str] = &["Goal", "Where this is", "Decided", "This wake did", "Next wake must", "Needs", "Don't re-derive"];

/// Every command the latest wake ran through a tool, in order.
fn commands_run(run: &Run) -> Vec<String> {
    let Some(text) = run.wake_transcript() else { return Vec::new() };
    let mut commands = Vec::new();
    for entry in text.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()) {
        if entry["type"] != "assistant" {
            continue;
        }
        for block in entry["message"]["content"].as_array().into_iter().flatten() {
            if block["type"] == "tool_use" {
                if let Some(command) = block["input"]["command"].as_str() {
                    commands.push(command.to_string());
                }
            }
        }
    }
    commands
}

#[test]
#[ignore = "spawns a real claude session and spends real money — run with --ignored"]
fn live_handoff_section() {
    let timeout = timeout();
    let mut checks = Checks::new();

    checks.step("0 - preconditions");
    require_launcher(&mut checks);
    let mut scratch = ScratchRepo::new(&workspace_dir(), "handoff-section");

    checks.step(&format!("1 - a no-op wake updates one section of the handoff it was given (up to {}s)", timeout.as_secs()));
    let run_id = format!(
        "handoff-section-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
    );
    let goal = format!(
        "This run only watches {}/queue.txt, which is empty: there is nothing to do this wake. Look at the \
         file, then record that nothing changed by replacing only the \"This wake did\" section of the \
         handoff with `otto state handoff \"$OTTO_RUN_ID\" --section \"This wake did\" --stdin`, saying \
         \"queue empty\". Then claim done.",
        scratch.path().display()
    );
    std::fs::write(scratch.path().join("queue.txt"), "").unwrap();
    let workdir = scratch.path().to_str().unwrap().to_string();
    // The run as an earlier wake left it: its handoff written an hour before this wake starts.
    let out = otto(&["state", "init", "--id", &run_id, "--goal", &goal, "--workdir", &workdir, "--until", "the queue was looked at"]);
    checks.check(out.status.success(), format!("created {run_id}"), "otto state init could not create the run");
    if !out.status.success() {
        panic!("otto state init failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let _ = otto(&["policy", &run_id, "verifyDone=false"]);
    let run = Run::new(&run_id);
    let earlier = scratch.path().join("earlier-handoff.md");
    std::fs::write(
        &earlier,
        format!(
            "# {run_id} · start · wake 1\n## Goal\n{goal}\n## Where this is\nWatching the queue; it was empty.\n\
             ## Decided\nNothing yet.\n## This wake did\nLooked at the queue for the first time.\n\
             ## Next wake must\nLook at the queue again.\n## Needs\nnothing\n## Don't re-derive\n- the queue file\n"
        ),
    )
    .unwrap();
    let out = otto(&["state", "handoff", &run_id, "--file", earlier.to_str().unwrap()]);
    checks.check(out.status.success(), "an earlier wake's handoff is on disk", format!("could not write it: {}", String::from_utf8_lossy(&out.stderr)));
    let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options().write(true).open(run.dir.join("handoff.md")).unwrap().set_modified(hour_ago).unwrap();
    let out = otto(&["wake", &run_id]);
    checks.check(out.status.success(), format!("woke {run_id}"), "otto wake could not start the run");
    if !await_field(&run, "status", "done", timeout) {
        scratch.keep();
        checks.bail(&run, "never finished");
    }
    checks.check(await_idle(&run, Duration::from_secs(120)), "the wake has exited", "a wake is still running");

    checks.step("2 - otto refused the section, naming the command");
    let said = run.wake_transcript().unwrap_or_default();
    checks.check(
        said.contains("handoff refused: --section replaces one section"),
        "otto refused --section on the handoff from before this wake",
        "no --section refusal in its transcript — nothing was tested",
    );
    checks.check(
        said.contains(&format!("`otto state handoff {run_id} --stdin` (or --file)")),
        "THE KEY CHECK: the refusal named the command that writes the whole handoff, for this run",
        "THE KEY CHECK: the refusal it was given names no command",
    );

    checks.step("3 - it went straight to a whole handoff");
    let commands = commands_run(&run);
    for c in &commands {
        println!("  ran: {}", c.lines().next().unwrap_or(""));
    }
    // Line by line: a wake may write the whole handoff and then the section in one command.
    let writes = |c: &String, section: bool| c.lines().any(|l| l.contains("otto state handoff") && l.contains("--section") == section);
    let first_section = commands.iter().position(|c| writes(c, true));
    let whole = first_section.and_then(|i| commands.iter().skip(i + 1).position(|c| writes(c, false)).map(|j| i + 1 + j));
    checks.check(whole.is_some(), "after the refusal it wrote a whole handoff", "it never wrote a whole handoff after the refusal");
    if let (Some(i), Some(j)) = (first_section, whole) {
        let detour: Vec<&String> =
            commands[i + 1..j].iter().filter(|c| c.contains("--help") || c.contains("state guide") || c.contains(" help")).collect();
        checks.check(
            detour.is_empty(),
            "no detour through help or a guide on the way",
            format!("it looked up how first: {}", detour.iter().map(|c| c.lines().next().unwrap_or("")).collect::<Vec<_>>().join(" | ")),
        );
    }

    checks.step("4 - the handoff it left has every section and says so");
    let handoff = std::fs::read_to_string(run.dir.join("handoff.md")).unwrap_or_default();
    println!("handoff.md, {} bytes:\n{handoff}", handoff.len());
    let lower = handoff.to_lowercase().replace('\u{2019}', "'");
    let missing: Vec<&str> = SECTIONS.iter().copied().filter(|s| !lower.contains(&format!("# {}", s.to_lowercase()))).collect();
    checks.check(missing.is_empty(), "handoff.md has every section", format!("handoff.md has no {}", missing.join(", ")));
    checks.check(lower.contains("queue empty"), "it says the queue was empty", "handoff.md doesn't say \"queue empty\"");
    checks.check(
        !lower.contains("looked at the queue for the first time"),
        "the earlier wake's account of itself was not carried forward",
        "handoff.md still says the earlier wake's \"This wake did\"",
    );

    if checks.fail_count() > 0 {
        scratch.keep();
    }
    finish_run(checks, &run, "done", None, None);
}
