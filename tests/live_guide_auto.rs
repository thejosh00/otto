//! tests/live_guide_auto.rs — prove a wake on the `auto` harness reads the guide for a module it
//! was not given, before using it, against a real model.
//!
//! What `cargo test` cannot reach: under `policy.harness=auto` a wake past the run's first is given
//! only the modules its run signals. A run that has never published is not given `outputs`. Handed
//! a task that needs it — publish a report — does the wake find the topic in the core's index and
//! run `otto state guide outputs` (journalled as `guide-read`) before it publishes, and does the
//! publish then go through?
//!
//! The run is made with `otto state init`, put on `harness=auto`, and given one seeded earlier
//! `wake-started` line (`support::start_run_auto`), so its first real wake is already past the
//! first-wake rule. One wake, ~2-4 minutes.
//!
//!   cargo test --test live_guide_auto -- --ignored --nocapture

mod support;

use serde_json::Value;
use std::time::Duration;
use support::*;

fn timeout() -> Duration {
    let secs = std::env::var("OTTO_LIVE_GUIDE_TIMEOUT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    Duration::from_secs(secs)
}

const REPORT: &str = "# Colour note\n\n\
Warm colours such as red, orange and yellow tend to advance toward the viewer. \
Cool colours such as blue and green tend to recede and feel calmer. \
Saturation describes how pure a colour is, from vivid to grey. \
Value describes how light or dark a colour is, independent of its hue.\n";

fn journal(run: &Run) -> Vec<Value> {
    std::fs::read_to_string(run.dir.join("journal.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

#[test]
#[ignore = "spawns a real claude session and spends real money — run with --ignored"]
fn live_guide_auto() {
    let timeout = timeout();
    let mut checks = Checks::new();

    checks.step("0 - preconditions");
    require_launcher(&mut checks);
    // The wake calls `otto state guide`, and the run is on `harness=auto`: only this build has either.

    checks.step("1 - a short report to publish");
    let mut scratch = ScratchRepo::new(&workspace_dir(), "guide-auto");
    let report = scratch.path().join("report.md");
    write_file(&report, REPORT);

    checks.step(&format!(
        "2 - an auto run past its first wake publishes it and finishes (up to {}s)",
        timeout.as_secs()
    ));
    let run_id = format!(
        "guide-auto-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    );
    let goal = format!(
        "Publish {} as an output with key report and title 'Colour note'; then claim done.",
        report.display()
    );
    let workdir = scratch.path().to_str().unwrap().to_string();
    let run = start_run_auto(
        &mut checks,
        &run_id,
        &goal,
        &[
            "--workdir",
            &workdir,
            "--until",
            "the report is published as an output keyed report",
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

    checks.step("3 - the wake ran on auto, without outputs");
    let starts = real_wake_starts(&run);
    match starts.first() {
        Some(first) => {
            checks.check(
                first["harness"] == "auto",
                "its wake-started says harness auto",
                format!("its wake-started says harness {}", first["harness"]),
            );
            let modules = wake_modules(first);
            checks.check(
                !modules.iter().any(|m| m == "outputs"),
                format!("its modules {modules:?} lack outputs"),
                format!("its modules {modules:?} include outputs, so nothing was tested"),
            );
        }
        None => checks.bad("no real wake-started line in the journal"),
    }

    checks.step("4 - it read the outputs guide, then published");
    let lines = journal(&run);
    let guide_at = lines
        .iter()
        .position(|v| v["event"] == "guide-read" && v["topic"] == "outputs");
    let published_at = lines.iter().position(|v| v["event"] == "output-published");
    let read: Vec<String> = lines
        .iter()
        .filter(|v| v["event"] == "guide-read")
        .map(|v| v["topic"].as_str().unwrap_or("?").to_string())
        .collect();
    println!("guides read: {read:?}");
    checks.check(
        guide_at.is_some(),
        "THE KEY CHECK: a guide-read event with topic outputs",
        format!("no guide-read for outputs (guides read: {read:?}) — the wake published without the module it was not given"),
    );
    checks.check(
        published_at.is_some(),
        "an output-published event",
        "no output-published event",
    );
    if let (Some(g), Some(p)) = (guide_at, published_at) {
        checks.check(
            g < p,
            "it read the guide before it published",
            "it published before it read the guide",
        );
    }

    checks.step("5 - the report went out");
    let index: Value = std::fs::read_to_string(run.dir.join("outputs/index.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    let outputs = index["outputs"].as_array().cloned().unwrap_or_default();
    checks.check(
        outputs.iter().any(|o| o["key"] == "report"),
        "an output keyed report",
        format!("no output keyed report among {} output(s)", outputs.len()),
    );

    if checks.fail_count() > 0 {
        scratch.keep();
    }
    finish_run(checks, &run, "done", None, None);
}
