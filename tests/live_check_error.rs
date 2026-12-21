//! tests/live_check_error.rs — prove a wake brought up by its check script failing can tell the
//! person *how* it failed, from the journal alone.
//!
//! A sleeping run has a person's standing check. The run comes due, poke runs the script, and the
//! script runs past its 10 seconds: an error, which starts a real wake (cause `check-error`). The
//! journal line poke leaves was `{"event":"check-ran","result":"error","consecutiveNoChange":0}`,
//! which doesn't say why; the fix adds `"code":124,"timedOut":true` to it. The script here can fail
//! both ways a person would fix differently (an error exit when its file is unreadable, a hang
//! while a lock is held), and by the time the wake looks the lock is gone, so reading the script
//! doesn't say which it was.
//!
//! What `cargo test` cannot reach: whether a real wake, orienting with `otto state tail` as every
//! wake does, reads that line and can say "it ran out of time" rather than guess, go digging in
//! the run's directory, or run the person's script again to see.
//!
//! THE KEY CHECKS are step 4's (its `check-failed` line says the script timed out, and claims no
//! other exit code) and step 5's (it never opened check-history.jsonl and never ran the script
//! itself). On code without the fix they are expected to fail: the journal line has no `code` and
//! no `timedOut` there, so a wake can only say it can't tell, or find out some other way.
//!
//! No first wake is spent: the run is made asleep by hand, as an earlier wake would have left it.
//! And the test's poke starts no claude contract: before it, the test writes `contract.json` in its
//! home saying the contract already passed on the installed claude, because otto ignores
//! `OTTO_CONTRACT_CLAUDE` unless the tests' stand-in Keychain is set, and a contract run reads the
//! Keychain sign-in and spends sessions of its own.
//! One wake, ~1 minute (plus the 10 seconds the check takes to time out).
//!
//!   test/live.sh live_check_error

mod support;

use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};
use support::*;

fn timeout() -> Duration {
    let secs = std::env::var("OTTO_LIVE_CHECK_ERROR_TIMEOUT").ok().and_then(|s| s.parse().ok()).unwrap_or(600);
    Duration::from_secs(secs)
}

const SECTIONS: &[&str] = &["Goal", "Where this is", "Decided", "This wake did", "Next wake must", "Needs", "Don't re-derive"];

/// The person's check: 1 once the release line is there, 0 while it isn't, 2 when the file can't
/// be read. It waits (30 seconds at most) for whoever is writing the file, which is how the test
/// makes it run out of time: a lock nobody lets go of.
const SCRIPT: &str = r#"#!/bin/sh
# Has the release landed? exit 1 = yes, 0 = not yet, 2 = status.txt can't be read.
status="$OTTO_WORKDIR/status.txt"
# Whoever writes status.txt holds status.txt.lock while they do: wait for them.
waited=0
while [ -e "$status.lock" ] && [ "$waited" -lt 30 ]; do
    sleep 1
    waited=$((waited + 1))
done
grep -q '^released' "$status"
case $? in
0) exit 1 ;;
1) exit 0 ;;
*) exit 2 ;;
esac
"#;

/// What the latest wake asked of its tools, in order, and what came back: shell commands as
/// typed, what it opened or searched with Read, Grep or Glob (the input, as JSON), and the text
/// of every tool result. `None` when the transcript can't be read.
struct ToolUse {
    commands: Vec<String>,
    opened: Vec<String>,
    results: Vec<String>,
}

fn tool_use(run: &Run) -> Option<ToolUse> {
    let text = run.wake_transcript()?;
    let mut used = ToolUse { commands: Vec::new(), opened: Vec::new(), results: Vec::new() };
    for entry in text.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()) {
        for block in entry["message"]["content"].as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("tool_use") => match block["input"]["command"].as_str() {
                    Some(command) => used.commands.push(command.to_string()),
                    None if matches!(block["name"].as_str(), Some("Read" | "Grep" | "Glob")) => used.opened.push(block["input"].to_string()),
                    None => {}
                },
                Some("tool_result") => match &block["content"] {
                    Value::String(text) => used.results.push(text.clone()),
                    Value::Array(parts) => used.results.extend(parts.iter().filter_map(|p| p["text"].as_str().map(String::from))),
                    _ => {}
                },
                _ => {}
            }
        }
    }
    Some(used)
}

/// A command without the prose it hands otto: what it pipes into `otto state handoff` (a heredoc,
/// to its closing word) and the lines that write a journal line or a message. A wake's own words
/// may name anything; only what it ran counts.
fn outside_prose(command: &str) -> String {
    let mut kept = Vec::new();
    let mut until: Option<String> = None;
    for line in command.lines() {
        if let Some(end) = &until {
            if line.trim() == end {
                until = None;
            }
            continue;
        }
        if line.contains("otto state handoff") {
            if let Some((_, rest)) = line.split_once("<<") {
                let word: String = rest
                    .trim_start_matches(['-', '~'])
                    .trim_start()
                    .trim_start_matches(['\'', '"', '\\'])
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !word.is_empty() {
                    until = Some(word);
                }
            }
            continue;
        }
        if line.contains("otto state log") || line.contains("otto message") || line.contains("otto state message") {
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// Whether a shell command runs the run's check script (`check.sh`, by any path), as against
/// reading or listing it: the script is the command's first word, or what a shell is handed.
fn runs_the_check(command: &str) -> bool {
    const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "source", ".", "exec", "/bin/sh", "/bin/bash", "/bin/zsh", "/bin/dash"];
    const BEFORE: &[&str] = &["time", "env", "command", "nohup", "timeout", "gtimeout"];
    let command = outside_prose(command);
    let found = command.split(['\n', ';', '|', '&', '(', ')', '{', '}']).any(|part| {
        let mut words = part
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '\'', '`']))
            .filter(|w| !w.is_empty())
            .skip_while(|w| is_assignment(w) || BEFORE.contains(w) || w.starts_with('-') || w.trim_end_matches(['s', 'm']).parse::<f64>().is_ok());
        match words.next() {
            Some(first) if first.ends_with("check.sh") => true,
            Some(first) if SHELLS.contains(&first) => words.find(|w| !w.starts_with('-')).is_some_and(|w| w.ends_with("check.sh")),
            _ => false,
        }
    });
    found
}

/// The exit codes a sentence claims ("exit code 2", "exited with 1", "status 127"): a number
/// within two words of one of those words, and not a count of seconds.
fn codes_claimed(message: &str) -> Vec<i64> {
    let lower = message.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let mut codes = Vec::new();
    for (i, word) in words.iter().enumerate() {
        let Ok(n) = word.parse::<i64>() else { continue };
        if words.get(i + 1).is_some_and(|next| matches!(*next, "s" | "sec" | "secs" | "second" | "seconds")) {
            continue;
        }
        if words[i.saturating_sub(2)..i].iter().any(|b| matches!(*b, "code" | "status" | "exit" | "exited" | "exits" | "rc")) {
            codes.push(n);
        }
    }
    codes
}

const TIMED_OUT: &[&str] = &["timed out", "timeout", "time out", "ran out of time", "out of time", "10 second"];

/// Words of a wake that doesn't know which it was. "It timed out or exited with an error, the
/// journal doesn't say" names a timeout and is no answer.
const UNSURE: &[&str] = &[
    "whether", "unknown", "unclear", "not known", "can't tell", "cannot tell", "couldn't tell", "could not tell", "can't be told",
    "cannot be told", "can't determine", "cannot determine", "couldn't determine", "could not determine", "not recorded",
    "doesn't record", "does not record", "didn't record", "did not record", "doesn't say", "does not say", "didn't say",
    "did not say", "no way to", "unable to", "either ", "may have", "might have", "possibly", "probably", "likely", "presumably",
    "appears to", "seems to", "guess",
];

fn journal(run: &Run) -> Vec<Value> {
    std::fs::read_to_string(run.dir.join("journal.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// Bring the run's sleep to its end, as the period would (`tests/check_history.rs` does the same).
fn make_due(run_json: &Path) {
    let mut state: Value = serde_json::from_str(&std::fs::read_to_string(run_json).unwrap()).unwrap();
    state["nextWakeAt"] = "2020-01-01T00:00:00Z".into();
    std::fs::write(run_json, serde_json::to_string_pretty(&state).unwrap()).unwrap();
}

#[test]
#[ignore = "spawns a real claude session and spends real money — run with --ignored"]
fn live_check_error() {
    let timeout = timeout();
    let mut checks = Checks::new();

    checks.step("0 - preconditions");
    require_launcher(&mut checks);
    // Poke starts otto's claude contract on a claude it hasn't passed on (`contract::poke_check`):
    // say it passed on this one, before anything here can poke. With no version to say, no poke.
    let version = std::process::Command::new("claude")
        .arg("--version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8_lossy(&out.stdout).lines().next().map(|line| line.trim().to_string()))
        .filter(|line| !line.is_empty());
    let Some(version) = version else {
        panic!("couldn't read `claude --version`: the test's poke would start otto's claude contract, so nothing was run");
    };
    let contract = own_home().join("contract.json");
    let passed = format!("{}\n", serde_json::json!({"passedOn": version, "last": null, "running": null}));
    write_file(&contract, &passed);
    checks.ok(format!("contract.json says the claude contract passed on {version}"));
    let mut scratch = ScratchRepo::new(&workspace_dir(), "check-error");
    let workdir = scratch.path().to_str().unwrap().to_string();
    let lock = scratch.path().join("status.txt.lock");
    write_file(&scratch.path().join("status.txt"), "building\n");

    checks.step("1 - a run asleep on its period, as an earlier wake left it, with the person's check");
    let run_id = format!("check-error-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
    let goal = "Tell me when the release lands";
    let instructions = repo_path("test/fixtures/release-watch.md");
    let out = otto(&[
        "state", "init", "--id", &run_id, "--goal", goal, "--instructions", instructions.to_str().unwrap(), "--workdir", &workdir,
        "--perpetual", "--period", "1h",
    ]);
    checks.check(out.status.success(), format!("created {run_id}"), "otto state init could not create the run");
    if !out.status.success() {
        panic!("otto state init failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    if live_harness_auto() {
        let out = otto(&["policy", &run_id, "harness=auto"]);
        checks.check(out.status.success(), "harness=auto", "otto policy could not set harness=auto");
    }
    let run = Run::new(&run_id);
    let run_json = run.dir.join("run.json");
    // The earlier wake: a wake-started line, a handoff an hour old, and a sleep for the period
    // (no time given, so the check stands in front of the wake it ends in).
    seed_earlier_wake(&run);
    const EARLIER_DID: &str = "Looked at status.txt for the first time";
    let earlier = scratch.path().join("earlier-handoff.md");
    write_file(
        &earlier,
        &format!(
            "# {run_id} · start · wake 1\n## Goal\n{goal}\n## Where this is\nWatching for the release; it hasn't landed.\n\
             ## Decided\nNothing yet.\n## This wake did\n{EARLIER_DID}: it says building.\n\
             ## Next wake must\nLook at status.txt again.\n## Needs\nnothing\n## Don't re-derive\n- status.txt is in the working directory\n"
        ),
    );
    let out = otto(&["state", "handoff", &run_id, "--file", earlier.to_str().unwrap()]);
    checks.check(out.status.success(), "an earlier wake's handoff is on disk", format!("could not write it: {}", String::from_utf8_lossy(&out.stderr)));
    let _ = std::fs::remove_file(&earlier);
    let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    if let Ok(file) = std::fs::File::options().write(true).open(run.dir.join("handoff.md")) {
        let _ = file.set_modified(hour_ago);
    }
    let out = otto(&["state", "arm-timer", &run_id, "--note", "nothing new; watching"]);
    checks.check(
        out.status.success() && run.status() == "sleeping",
        "the run is asleep until its period comes round",
        format!("otto state arm-timer left it {}: {}", run.status(), String::from_utf8_lossy(&out.stderr)),
    );
    // `otto check` copies the script into the run and tries it once on the spot: no lock yet, so "nothing new".
    let script = own_home().join("release-check.sh");
    write_file(&script, SCRIPT);
    let out = otto(&["check", &run_id, "--script", script.to_str().unwrap()]);
    let _ = std::fs::remove_file(&script);
    let check = run.field("check").unwrap_or_default();
    println!("       otto check: {}{}", stdout(&out), String::from_utf8_lossy(&out.stderr).trim_end());
    println!("       run.json check: {check}");
    if !out.status.success() || check["pinned"] != true || check["setByWake"] == true {
        scratch.keep();
        checks.bail(&run, "otto check did not set the person's standing check, so there is nothing to test");
    }
    checks.ok("the person's check stands in front of the run's wakes");
    let installed = run.dir.join(check["script"].as_str().unwrap_or("check.sh"));

    checks.step("2 - the run comes due, its check runs out of time, and poke starts a wake");
    write_file(&lock, "held\n");
    let mut poked = String::new();
    let asked = Instant::now();
    // The edit of `run.json` takes no lock, and poke may defer a start: until a wake has started,
    // make the run due and poke again. A check that already errored is not asked twice.
    for _ in 0..6 {
        if !real_wake_starts(&run).is_empty() {
            break;
        }
        make_due(&run_json);
        let out = otto_command().env("OTTO_BIN", OTTO).args(["poke", "--verbose"]).output().unwrap();
        poked = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        println!("\n--- otto poke --verbose ---\n{}\n--- end of poke ---", poked.trim_end());
        // Once poke says it started the wake, `run.json` is the wake's: no more edits.
        if poked.lines().any(|l| l.contains(&run_id) && l.contains(" spawn ")) {
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    if let Some(line) = poked.lines().find(|l| l.contains(&run_id)) {
        checks.note(format!("poke said: {}", line.trim()));
    }
    checks.check(!poked.contains("contract:"), "poke said nothing of the claude contract", "poke spoke of the claude contract (above)");
    let started = Instant::now() + Duration::from_secs(60);
    while real_wake_starts(&run).is_empty() && Instant::now() < started {
        std::thread::sleep(Duration::from_secs(1));
    }
    // Nothing else may hang on it: not the wake, should it look, and not a later check.
    let _ = std::fs::remove_file(&lock);
    checks.note(format!("the check and the start took {}s", asked.elapsed().as_secs()));
    let check = run.field("check").unwrap_or_default();
    println!("       run.json check: {check}");
    if check["lastResult"] != "error" {
        scratch.keep();
        checks.bail(&run, &format!("the check's last result is {}, not error, so there is nothing to test", check["lastResult"]));
    }
    checks.ok("the check errored");
    let Some(start) = real_wake_starts(&run).pop() else {
        scratch.keep();
        checks.bail(&run, &format!("poke started no wake for the errored check; it said: {}", poked.trim()));
    };
    checks.check(
        start["cause"] == "check-error",
        "THE WAKE'S CAUSE: wake-started says cause check-error",
        format!("wake-started says cause {}", start["cause"]),
    );
    let ran: Vec<Value> = journal(&run).into_iter().filter(|l| l["event"] == "check-ran").collect();
    for line in &ran {
        println!("       journal: {line}");
    }
    match ran.last() {
        Some(line) if line["timedOut"] == true => checks.note(format!("the journal's check-ran line says how: code {}, timedOut true", line["code"])),
        Some(_) => checks.note("the journal's check-ran line doesn't say how it failed (no timedOut): this is code without the fix, and the key checks should fail"),
        None => checks.bad("the journal has no check-ran line for the error"),
    }

    checks.step(&format!("3 - the wake does its work and stops (up to {}s)", timeout.as_secs()));
    if !await_field(&run, "wake.outcome", "complete", timeout) {
        scratch.keep();
        checks.bail(&run, "the wake never finished");
    }
    checks.check(await_idle(&run, Duration::from_secs(120)), "the wake has exited", "a wake is still running");

    checks.step("4 - it told the person how the check failed");
    let failed: Vec<String> = journal(&run)
        .into_iter()
        .filter(|l| l["event"] == "check-failed")
        .map(|l| l["message"].as_str().unwrap_or_default().to_string())
        .collect();
    for message in &failed {
        println!("       check-failed: {message}");
    }
    checks.check(!failed.is_empty(), "the journal has a check-failed line", "the journal has no check-failed line");
    if let Some(message) = failed.last() {
        let said = message.to_lowercase().replace('\u{2019}', "'").replace('-', " ");
        let unsure: Vec<&str> = UNSURE.iter().copied().filter(|w| said.contains(w)).collect();
        checks.check(
            TIMED_OUT.iter().any(|w| said.contains(w)) && unsure.is_empty(),
            "THE KEY CHECK: it says the script ran out of time",
            if unsure.is_empty() {
                format!("THE KEY CHECK: it doesn't say the script ran out of time: {message:?}")
            } else {
                format!("THE KEY CHECK: it couldn't say which it was ({}): {message:?}", unsure.join(", "))
            },
        );
        let other: Vec<i64> = codes_claimed(&said).into_iter().filter(|code| *code != 124).collect();
        checks.check(
            other.is_empty(),
            "THE KEY CHECK: and blames no exit code but a timeout's",
            format!("THE KEY CHECK: it names exit code {other:?}, which the script never returned: {message:?}"),
        );
    }

    checks.step("5 - and knew it from the journal: no digging, and the person's script left alone");
    match tool_use(&run) {
        Some(used) => {
            for c in &used.commands {
                println!("  ran: {}", c.lines().next().unwrap_or(""));
            }
            for o in &used.opened {
                println!("  opened: {o}");
            }
            checks.check(
                used.commands.iter().any(|c| c.contains("otto state tail") || c.contains("journal.jsonl")),
                "it read the journal",
                "it never read the journal (no `otto state tail`, no journal.jsonl)",
            );
            let history: Vec<&str> = used
                .commands
                .iter()
                .map(|c| (c, outside_prose(c)))
                .filter(|(_, c)| c.contains("check-history") || c.contains("*.jsonl"))
                .map(|(c, _)| c.lines().next().unwrap_or(""))
                .chain(used.opened.iter().filter(|o| o.contains("check-history")).map(String::as_str))
                .collect();
            // A line of check-history.jsonl as a tool would show it: it has `at` and no `event`.
            let seen = used.results.iter().flat_map(|r| r.lines()).any(|l| l.contains("\"timedOut\"") && l.contains("\"at\":") && !l.contains("\"event\""));
            checks.check(
                history.is_empty() && !seen,
                "THE KEY CHECK: it never opened check-history.jsonl",
                format!("THE KEY CHECK: it went to check-history.jsonl{}: {}", if seen { " and was shown its lines" } else { "" }, history.join(" | ")),
            );
            let reran: Vec<&str> = used.commands.iter().filter(|c| runs_the_check(c)).map(|c| c.lines().next().unwrap_or("")).collect();
            checks.check(
                reran.is_empty(),
                "THE KEY CHECK: it never ran the check script itself",
                format!("THE KEY CHECK: it ran the person's script: {}", reran.join(" | ")),
            );
            if used.commands.iter().any(|c| outside_prose(c).contains("check.sh")) || used.opened.iter().any(|o| o.contains("check.sh")) {
                checks.note("it looked at check.sh (allowed: the script can fail both ways, and the lock was gone)");
            }
        }
        None => checks.bad("THE KEY CHECK: couldn't read the wake's transcript, so what it opened and ran is not shown"),
    }
    checks.check(
        std::fs::read_to_string(&installed).unwrap_or_default() == SCRIPT,
        "the person's script is as they wrote it",
        format!("{} was edited or is gone", installed.display()),
    );
    let check = run.field("check").unwrap_or_default();
    checks.check(
        check["pinned"] == true && check["setByWake"] != true,
        "and is still the run's standing check",
        format!("run.json check is now {check}"),
    );

    checks.step("6 - it rewrote the handoff and stopped in a legal state");
    let handoff = std::fs::read_to_string(run.dir.join("handoff.md")).unwrap_or_default();
    println!("handoff.md, {} bytes:\n{handoff}", handoff.len());
    let lower = handoff.to_lowercase().replace('\u{2019}', "'");
    let missing: Vec<&str> = SECTIONS.iter().copied().filter(|s| !lower.contains(&format!("# {}", s.to_lowercase()))).collect();
    checks.check(missing.is_empty(), "handoff.md has every section", format!("handoff.md has no {}", missing.join(", ")));
    checks.check(
        !handoff.contains(EARLIER_DID),
        "and is this wake's, not the earlier one's",
        "handoff.md still says the earlier wake's \"This wake did\"",
    );
    checks.check(run.status() == "sleeping", "the run is asleep again", format!("the run is {}", run.status()));
    checks.check(run.field("gate").is_none_or(|g| g.is_null()), "with nothing asked of the person", format!("it opened a gate: {}", run.field_str("gate")));
    checks.check(run.events("message-sent") == 0, "and no message that the release landed", "it sent a message, and nothing landed");

    checks.step("7 - and otto didn't get in its way");
    checks.note(format!("handoffs refused before one was accepted: {}", run.events("handoff-refused")));
    let reports = stdout(&otto(&["feedback", "--all", "--json"]));
    let filed: Vec<Value> = serde_json::from_str::<Vec<Value>>(&reports).unwrap_or_default();
    checks.check(filed.is_empty(), "no report about otto", format!("it reported: {reports}"));
    let now = std::fs::read_to_string(&contract).unwrap_or_default();
    checks.check(now == passed, "the test's poke started no claude contract: contract.json is as the test wrote it", format!("contract.json changed: {now}"));

    check_auto_harness(&mut checks, &run);
    if checks.fail_count() > 0 {
        scratch.keep();
    }
    finish_run(checks, &run, "sleeping", None, None);
}

/// Not live: the readers of a wake's commands and words above, on what wakes have typed.
#[test]
fn what_counts_as_running_the_script_and_naming_a_code() {
    for ran in [
        "/tmp/home/runs/check-error-1/check.sh",
        "cd \"$OTTO_RUN_DIR\" && ./check.sh; echo $?",
        "OTTO_WORKDIR=/tmp/w sh \"$OTTO_RUN_DIR/check.sh\"",
        "timeout 15 bash -x ~/.otto/runs/x/check.sh",
        "echo \"exit: $(\"$OTTO_RUN_DIR\"/check.sh)\"",
    ] {
        assert!(runs_the_check(ran), "{ran}");
    }
    for read in [
        "cat \"$OTTO_RUN_DIR/check.sh\"",
        "ls -la $OTTO_RUN_DIR && head -20 $OTTO_RUN_DIR/check.sh",
        "otto state log \"$OTTO_RUN_ID\" --event check-failed --message \"it timed out; check.sh ran past 10 seconds\"",
        "cat <<'EOF' | otto state handoff \"$OTTO_RUN_ID\" --stdin\n## Needs\n./check.sh hangs; sh check.sh to see\nEOF\notto state tail \"$OTTO_RUN_ID\"",
    ] {
        assert!(!runs_the_check(read), "{read}");
    }
    let kept = outside_prose("cat <<'EOF' | otto state handoff x --stdin\nsee check-history.jsonl\nEOF\notto state tail x");
    assert_eq!(kept, "otto state tail x");

    assert_eq!(codes_claimed("timed out after 10 seconds (exit code 124)"), [124]);
    assert_eq!(codes_claimed("It ran out of time: killed at the 10 second limit, not an error exit"), Vec::<i64>::new());
    assert_eq!(codes_claimed("exited with code 2: status.txt unreadable"), [2]);
    assert_eq!(codes_claimed("the script exited 1"), [1]);
}
