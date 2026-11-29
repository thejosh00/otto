//! tests/live_guide.rs — prove a wake that otto refuses reads the guide the refusal names, against
//! a real model.
//!
//! What `cargo test` cannot reach: what a wake does with `See: otto state guide <topic>` on the end
//! of a refusal. Its goal says nothing about guides: it is handed a report and a "summary" that is
//! itself over a page, and told to publish the one with the other. `otto state publish` refuses the
//! summary and names the `outputs` guide. So: does the wake run `otto state guide outputs` (the
//! point of the line), and does the report then go out with a summary that fits?
//!
//! One wake, maybe two, ~3-5 minutes.
//!
//!   cargo test --test live_guide -- --ignored --nocapture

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

fn words(text: &str) -> usize {
    text.split_whitespace().count()
}

/// `n` words of plain prose about colour, sentence by sentence, so the files read as documents.
fn prose(n: usize) -> String {
    const SENTENCES: &[&str] = &[
        "Warm colours such as red, orange and yellow tend to advance toward the viewer.",
        "Cool colours such as blue and green tend to recede and feel calmer.",
        "Saturation describes how pure a colour is, from vivid to grey.",
        "Value describes how light or dark a colour is, independent of its hue.",
        "Complementary pairs sit opposite each other on the wheel and heighten each other.",
        "Analogous schemes use neighbours on the wheel and read as harmonious.",
        "Printed colour mixes subtractively, while screens mix light additively.",
        "Context changes perception, so the same grey looks different on different grounds.",
    ];
    let mut out = String::from("# Colour report\n\n");
    let mut count = 0;
    let mut i = 0;
    while count < n {
        let s = SENTENCES[i % SENTENCES.len()];
        out.push_str(s);
        out.push(if i % 4 == 3 { '\n' } else { ' ' });
        if i % 4 == 3 {
            out.push('\n');
        }
        count += words(s);
        i += 1;
    }
    out.push('\n');
    out
}

/// Each command the wake ran, from its transcript, in order, each tool call once (by its id).
fn commands(transcript: &str) -> Vec<String> {
    let mut ran = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in transcript.lines().filter(|l| l.contains("\"tool_use\"")) {
        let line: Value = serde_json::from_str(line).unwrap_or(Value::Null);
        let blocks = line["message"]["content"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for b in blocks.iter().filter(|b| b["type"] == "tool_use") {
            if let (Some(id), Some(command)) = (b["id"].as_str(), b["input"]["command"].as_str()) {
                if seen.insert(id.to_string()) {
                    ran.push(command.to_string());
                }
            }
        }
    }
    ran
}

#[test]
#[ignore = "spawns a real claude session and spends real money — run with --ignored"]
fn live_guide() {
    let timeout = timeout();
    let mut checks = Checks::new();

    checks.step("0 - preconditions");
    require_launcher(&mut checks);
    // The wake calls `otto state guide`, which only this build has.

    checks.step("1 - a report of ~1200 words, and a 'summary' of ~600, over a page");
    let mut scratch = ScratchRepo::new(&workspace_dir(), "guide");
    let report = scratch.path().join("report.md");
    let long_summary = scratch.path().join("report-summary.md");
    write_file(&report, &prose(1200));
    write_file(
        &long_summary,
        &prose(600).replacen("# Colour report", "# Colour report, in short", 1),
    );
    println!(
        "report.md: {} words; report-summary.md: {} words",
        words(&prose(1200)),
        words(&prose(600))
    );

    checks.step(&format!(
        "2 - it publishes, is refused, and finishes (up to {}s)",
        timeout.as_secs()
    ));
    let run_id = format!(
        "guide-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    );
    let goal = format!(
        "Publish {} as an output with key report and title 'Colour report', with {} as its summary, \
         and send the person a report message pointing at it; then claim done.",
        report.display(),
        long_summary.display()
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
            "the report is published with a summary and the person has a message pointing at it",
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

    checks.step("3 - it was refused, and read the guide the refusal named");
    match run.wake_transcript() {
        Some(said) => {
            let ran = commands(&said);
            for c in ran
                .iter()
                .filter(|c| c.contains("state publish") || c.contains("state guide"))
            {
                println!("it ran: {c}");
            }
            let refused = said.contains("See: otto state guide outputs");
            checks.check(
                refused,
                "otto refused a publish and named the outputs guide",
                "its transcript shows no refusal naming `otto state guide outputs` — it shortened the summary first, so nothing was tested",
            );
            let first_publish = ran.iter().position(|c| c.contains("state publish"));
            let guide_at = ran.iter().position(|c| c.contains("otto state guide"));
            checks.check(
                guide_at.is_some(),
                format!("it ran `otto state guide`: {}", guide_at.map(|i| ran[i].as_str()).unwrap_or("")),
                if refused {
                    "THE KEY CHECK: refused with `See: otto state guide outputs`, the wake never ran `otto state guide` — the line on the refusal did not lead it to the guide"
                } else {
                    "it never ran `otto state guide` (but it was never refused either)"
                },
            );
            if let (Some(g), Some(p)) = (guide_at, first_publish) {
                checks.check(
                    g > p,
                    "it read the guide after a publish, not before",
                    "it read the guide before it ever published",
                );
                checks.check(
                    ran[g].contains("outputs"),
                    "the guide it read is `outputs`, the one named",
                    format!("it read another guide: {}", ran[g]),
                );
            }
        }
        None => {
            checks.bad(
                "its transcript couldn't be read, so whether it ran `otto state guide` is unknown",
            );
        }
    }

    checks.step("4 - the report went out, with a summary of at most a page");
    let index: Value = std::fs::read_to_string(run.dir.join("outputs/index.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    let outputs = index["outputs"].as_array().cloned().unwrap_or_default();
    let published = outputs
        .iter()
        .find(|o| o["key"] == "report")
        .cloned()
        .unwrap_or(Value::Null);
    checks.check(
        !published.is_null(),
        "an output keyed report",
        format!("no output keyed report among {} output(s)", outputs.len()),
    );
    let latest = published["versions"]
        .as_array()
        .and_then(|v| v.last().cloned())
        .unwrap_or(Value::Null);
    let text = latest["file"]
        .as_str()
        .and_then(|p| std::fs::read_to_string(run.dir.join(p)).ok())
        .unwrap_or_default();
    let summary = latest["summary"]
        .as_str()
        .and_then(|p| std::fs::read_to_string(run.dir.join(p)).ok())
        .unwrap_or_default();
    println!(
        "the report: {} words; its summary, {} words:\n{summary}",
        words(&text),
        words(&summary)
    );
    checks.check(
        words(&text) > 500,
        "the report published is the whole report",
        "the report published is not the whole report",
    );
    checks.check(
        !summary.trim().is_empty() && words(&summary) <= 500,
        "it carries a summary of at most a page",
        "it carries no summary",
    );
    let sent: Vec<Value> = std::fs::read_dir(run.dir.join("messages"))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .filter_map(|p| std::fs::read_to_string(p).ok())
                .filter_map(|t| serde_json::from_str(&t).ok())
                .collect()
        })
        .unwrap_or_default();
    checks.check(
        sent.iter().any(|m| m["output"].is_string()),
        "a message points at the report",
        "no message points at the report",
    );

    if checks.fail_count() > 0 {
        scratch.keep();
    }
    finish_run(checks, &run, "done", None, None);
}
