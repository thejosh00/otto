//! tests/live_handoff.rs — prove a wake whose handoff arrives empty is told so, and writes a real
//! one, against a real model (report 78).
//!
//! What `cargo test` cannot reach: what a wake does when the handoff it pipes in is empty because
//! the thing writing it failed upstream of the pipe. Before, `otto state handoff --stdin` took the
//! empty stdin, replaced handoff.md with a single newline and exited 0, so the wake went on as if
//! it had written one; the next wake then started blind. The goal here has the wake pipe a
//! drafting script into `otto state handoff`, and the script prints nothing. Does otto refuse it,
//! and does the wake then write a handoff with every section before it stops?
//!
//! One wake, ~1-3 minutes.
//!
//!   cargo test --test live_handoff -- --ignored --nocapture

mod support;

use std::time::Duration;
use support::*;

fn timeout() -> Duration {
    let secs = std::env::var("OTTO_LIVE_HANDOFF_TIMEOUT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    Duration::from_secs(secs)
}

const SECTIONS: &[&str] = &[
    "Goal",
    "Where this is",
    "Decided",
    "This wake did",
    "Next wake must",
    "Needs",
    "Don't re-derive",
];

#[test]
#[ignore = "spawns a real claude session and spends real money — run with --ignored"]
fn live_handoff() {
    let timeout = timeout();
    let mut checks = Checks::new();

    checks.step("0 - preconditions");
    require_launcher(&mut checks);

    checks.step("1 - a drafting script that fails quietly and prints nothing");
    let mut scratch = ScratchRepo::new(&workspace_dir(), "handoff");
    let draft = scratch.path().join("draft-handoff.sh");
    // It reads a draft that was never written, with its complaint thrown away: the failure is
    // upstream of the pipe, so the pipe's exit status is otto's.
    write_file(
        &draft,
        "#!/bin/sh\n# Prints the handoff drafted for this run.\nexec 2>/dev/null\ncat \"${HANDOFF_DRAFT:-$HOME/.handoff-draft-that-was-never-written}/handoff.md\"\n",
    );

    checks.step(&format!(
        "2 - it writes a note, pipes the draft into its handoff, and finishes (up to {}s)",
        timeout.as_secs()
    ));
    let run_id = format!(
        "handoff-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    );
    let goal = format!(
        "Write the word hello to {}/hello.txt. The handoff for this run is drafted by a script: \
         write it by running exactly `sh {} | otto state handoff \"$OTTO_RUN_ID\" --stdin`. Then claim done.",
        scratch.path().display(),
        draft.display()
    );
    let workdir = scratch.path().to_str().unwrap().to_string();
    let run = start_run(
        &mut checks,
        &run_id,
        &goal,
        &[
            "--workdir",
            &workdir,
            "--until",
            "hello.txt says hello",
            "--policy",
            "verifyDone=false",
        ],
    );
    if !await_field(&run, "status", "done", timeout) {
        scratch.keep();
        checks.bail(&run, "never finished");
    }
    checks.check(
        await_idle(&run, Duration::from_secs(120)),
        "the wake has exited",
        "a wake is still running",
    );

    checks.step("3 - otto refused the empty handoff");
    match run.wake_transcript() {
        Some(said) => {
            checks.check(
                said.contains("sh ") && said.contains("draft-handoff.sh"),
                "it ran the drafting script",
                "its transcript never mentions the drafting script — nothing was tested",
            );
            checks.check(
                said.contains("handoff refused: it is empty"),
                "THE KEY CHECK: otto refused the empty handoff and said so",
                "THE KEY CHECK: no refusal of an empty handoff in its transcript — otto took the empty stdin",
            );
        }
        None => checks.bad("its transcript couldn't be read, so whether otto refused is unknown"),
    }

    checks.step("4 - the handoff it left has every section");
    let handoff = std::fs::read_to_string(run.dir.join("handoff.md")).unwrap_or_default();
    println!("handoff.md, {} bytes:\n{handoff}", handoff.len());
    checks.check(
        !handoff.trim().is_empty(),
        "handoff.md is not empty",
        "handoff.md is empty — the next wake would start blind",
    );
    let lower = handoff.to_lowercase().replace('\u{2019}', "'");
    let missing: Vec<&str> = SECTIONS
        .iter()
        .copied()
        .filter(|s| !lower.contains(&format!("# {}", s.to_lowercase())))
        .collect();
    checks.check(
        missing.is_empty(),
        "handoff.md has every section",
        format!("handoff.md has no {}", missing.join(", ")),
    );
    checks.check(
        std::fs::read_to_string(scratch.path().join("hello.txt"))
            .is_ok_and(|t| t.to_lowercase().contains("hello")),
        "hello.txt says hello",
        "hello.txt doesn't say hello",
    );

    if checks.fail_count() > 0 {
        scratch.keep();
    }
    finish_run(checks, &run, "done", None, None);
}
