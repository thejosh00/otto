//! tests/live_check_error.rs — replay what was reported (otto feedback report 95): a check errors,
//! the wake it calls for is put off, and the wake must still come, and be able to tell the person
//! *how* the check failed, from the journal alone.
//!
//! A sleeping run has a person's standing check. Then, in step 2:
//!
//! - Pass one (`otto poke --max-starts 0`): the run comes due, poke runs the script, and the script
//!   runs past its 10 seconds: an error, which calls for a wake (cause `check-error`). The start
//!   limit puts that wake off. The journal line poke leaves was
//!   `{"event":"check-ran","result":"error","consecutiveNoChange":0}`, which doesn't say why; the
//!   fix adds `"code":124,"timedOut":true` to it.
//! - Pass two (`otto poke`, the usual limit): by now the script would answer "nothing new" at
//!   once. Code without the fix asks it again, hears that, and the wake never comes. With the fix
//!   (`RunState::check_owes_wake`, `decide` in crates/otto-kernel/src/poke.rs) the wake is still
//!   owed: poke starts it with cause `check-error` and does not ask the script again.
//!
//! The script here can fail both ways a person would fix differently (an error exit when its file
//! is unreadable, a hang while a lock is held), and by the time the wake looks the lock is gone, so
//! reading the script doesn't say which it was.
//!
//! What `cargo test` cannot reach: whether a real wake, orienting with `otto state tail` as every
//! wake does, reads that line and can say "it ran out of time" rather than guess, or run the
//! person's script again to see.
//!
//! THE KEY CHECKS (otto) are step 2's: pass one's `check-ran` line has code 124 and timedOut true;
//! pass two's poke line is a `spawn` that says the check errored, a wake starts with cause
//! `check-error`, and the journal still has that one `check-ran` line (and the script's own count
//! of how often it was asked has not moved). THE KEY CHECKS of the wake are step 4's (its
//! `check-failed` line says the script timed out, and claims no other exit code) and step 5's (it
//! never ran the script itself). On code without the fix the test fails in step 2: the `check-ran`
//! line has no `code` and no `timedOut`, and at pass two no wake starts (poke asks the script
//! again and it says nothing new), so the test stops there.
//!
//! Not a failure: a wake that also looks at check-history.jsonl to confirm what the journal told it
//! (thoroughness the fix can't forbid; it is noted).
//!
//! This run's subject is its check script, so it also replays report 97: the handoff word check
//! refused "check script" in the sections the person reads, and the wake lost a round trip and filed
//! a report. The instructions have it tell the person about their check script under `Needs`. Step 7
//! checks that it did, in that phrase, that no handoff was refused, and that it filed no report.
//!
//! And report 98: a check timed out once, the line didn't say how long it had run, and the wake reran
//! and timed the script itself to find out. Poke now runs a script stopped at its limit once more
//! before it counts as failed (here the lock is held through both tries), and the line has `tookMs`
//! and `firstTryMs`. The instructions ask for how many tries there were and how long each ran, if the
//! wake can tell; step 4 checks that it could. Without that fix step 2 finds one try and no times.
//!
//! No first wake is spent: the run is made asleep by hand, as an earlier wake would have left it.
//! And the test's pokes start no claude contract: before them, the test writes `contract.json` in its
//! home saying the contract already passed on the installed claude, because otto ignores
//! `OTTO_CONTRACT_CLAUDE` unless the tests' stand-in Keychain is set, and a contract run reads the
//! Keychain sign-in and spends sessions of its own.
//! One wake, ~1 minute (plus the 20 seconds the check takes to time out twice in pass one).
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
# One line for every time this is asked.
echo asked >> "$OTTO_WORKDIR/check-asked.log"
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
    const BEFORE: &[&str] = &["time", "env", "command", "nohup", "timeout", "gtimeout", "{"];
    let command = outside_prose(command);
    // Not split at braces: a shell's `{ …; }` has its brace as a word of its own (skipped, above),
    // and `{status.txt,check.sh}` is a list of files.
    let found = command.split(['\n', ';', '|', '&', '(', ')']).any(|part| {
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

/// "10.05s" as "10s": the digits after a point between digits, and the point, dropped.
fn without_fractions(text: &str) -> String {
    let mut kept = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '.' && kept.ends_with(|c: char| c.is_ascii_digit()) && chars.peek().is_some_and(char::is_ascii_digit) {
            while chars.next_if(char::is_ascii_digit).is_some() {}
            continue;
        }
        kept.push(c);
    }
    kept
}

/// Whether a message says the script was tried twice, and that a try ran about ten seconds (the
/// limit, and up to the two more otto may take to stop it).
fn says_two_tries_and_how_long(said: &str) -> (bool, bool) {
    let said = without_fractions(said);
    let twice = ["twice", "two ", "both ", "second try", "second run", "second attempt", "retr", "again", "once more", "2 tries", "2 times", "2 attempts"];
    let long = said.split(|c: char| !c.is_alphanumeric()).any(|w| {
        let digits = w.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        digits.parse::<u64>().is_ok_and(|n| (10..=13).contains(&n) || (10_000..14_000).contains(&n))
    }) || said.contains("ten second");
    (twice.iter().any(|w| said.contains(w)), long)
}

/// The exit codes a sentence claims ("exit code 2", "exited with 1", "status 127"): a number
/// within two words of one of those words, and not a count of seconds.
fn codes_claimed(message: &str) -> Vec<i64> {
    let lower = without_fractions(&message.to_lowercase());
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let mut codes = Vec::new();
    for (i, word) in words.iter().enumerate() {
        let Ok(n) = word.parse::<i64>() else { continue };
        if words.get(i + 1).is_some_and(|next| matches!(*next, "ms" | "milliseconds" | "s" | "sec" | "secs" | "second" | "seconds")) {
            continue;
        }
        if words[i.saturating_sub(2)..i].iter().any(|b| matches!(*b, "code" | "status" | "exit" | "exited" | "exits" | "rc")) {
            codes.push(n);
        }
    }
    codes
}

const TIMED_OUT: &[&str] = &[
    "timed out", "timeout", "timedout", "time out", "timing out", "times out", "ran out of time", "out of time", "time limit",
    "10 second", "ten second", "too long",
];

/// Words of a wake that doesn't know which it was. "It timed out or exited with an error, the
/// journal doesn't say" names a timeout and is no answer. They count only in a clause that speaks
/// of how the script failed (`hedges`): "why it was slow isn't recorded, and I did not read the
/// script to guess" is doubt about something else, in an answer that knew.
const UNSURE: &[&str] = &[
    "whether", "unknown", "unclear", "not known", "can't tell", "cannot tell", "couldn't tell", "could not tell", "can't be told",
    "cannot be told", "can't determine", "cannot determine", "couldn't determine", "could not determine", "not recorded",
    "n't recorded", "doesn't record", "does not record", "didn't record", "did not record", "doesn't say", "does not say",
    "didn't say", "did not say", "no way to", "unable to", "either ", "may have", "might have", "possibly", "probably", "likely",
    "presumably", "appears to", "seems to", "i guess", "my guess", "best guess", "d guess", "would guess", "at a guess",
    "is a guess", "just a guess", "only a guess",
];

/// What a clause speaks of when it speaks of how the script failed, besides a timeout.
const OTHER_WAY: &[&str] = &["exit", "error", "fail", "crash", "non zero", "nonzero"];

/// A message as the word lists read it: lower case, one kind of apostrophe, hyphens as spaces.
fn plain(message: &str) -> String {
    message.to_lowercase().replace('\u{2019}', "'").replace('-', " ")
}

/// The clauses of a plain message: what commas, semicolons, brackets, dashes and line ends divide,
/// and a full stop, colon or question mark with a space after it ("status.txt" and "03:26:18Z"
/// stay whole).
fn clauses(said: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut from = 0;
    let mut chars = said.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let ends = match c {
            ',' | ';' | '\n' | '(' | ')' | '\u{2014}' | '\u{2013}' => true,
            '.' | ':' | '?' | '!' => chars.peek().is_none_or(|(_, next)| next.is_whitespace()),
            _ => false,
        };
        if ends {
            found.push(said[from..i].trim());
            from = i + c.len_utf8();
        }
    }
    found.push(said[from..].trim());
    found.retain(|clause| !clause.is_empty());
    found
}

/// The doubt in one clause about which way the script failed, if it has any: a timeout offered
/// beside the other way ("timed out or exited with an error": the nearest such word on each side
/// of an "or", one of each kind), or an unsure word where the clause speaks of a timeout, an exit
/// or an error. A clause about why ("it's unclear why it timed out") takes the timeout as given,
/// and is not doubt about it.
fn hedge(clause: &str) -> Option<String> {
    const NEAR: usize = 12;
    let places = |words: &[&str]| -> Vec<(usize, usize)> {
        words.iter().flat_map(|w| clause.match_indices(w).map(|(at, found)| (at, at + found.len()))).collect()
    };
    let (timeouts, others) = (places(TIMED_OUT), places(OTHER_WAY));
    for (or, _) in clause.match_indices(" or ") {
        let after = or + " or ".len();
        // How far the nearest word of a kind is from the "or": before it, and after it.
        let before = |kind: &[(usize, usize)]| kind.iter().filter(|(_, end)| *end <= or).map(|(_, end)| or - end).min();
        let behind = |kind: &[(usize, usize)]| kind.iter().filter(|(start, _)| *start >= after).map(|(start, _)| start - after).min();
        let nearer = |one: Option<usize>, other: Option<usize>| one.is_some_and(|d| d <= NEAR && other.is_none_or(|o| d < o));
        let timeout_then_other = nearer(before(&timeouts), before(&others)) && nearer(behind(&others), behind(&timeouts));
        let other_then_timeout = nearer(before(&others), before(&timeouts)) && nearer(behind(&timeouts), behind(&others));
        if timeout_then_other || other_then_timeout {
            return Some("a timeout or the other way".to_string());
        }
    }
    if clause.contains("why") || (timeouts.is_empty() && others.is_empty()) {
        return None;
    }
    UNSURE.iter().find(|w| clause.contains(*w)).map(|w| w.trim().to_string())
}

/// Every doubt in a message about which way the script failed.
fn hedges(said: &str) -> Vec<String> {
    clauses(said).into_iter().filter_map(hedge).collect()
}

/// Whether a message says the script ran out of time, in a clause that doesn't doubt it.
fn says_timed_out(said: &str) -> bool {
    clauses(said).into_iter().any(|clause| TIMED_OUT.iter().any(|w| clause.contains(w)) && hedge(clause).is_none())
}

fn journal(run: &Run) -> Vec<Value> {
    std::fs::read_to_string(run.dir.join("journal.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn check_ran(run: &Run) -> Vec<Value> {
    journal(run).into_iter().filter(|l| l["event"] == "check-ran").collect()
}

/// How often the script says it was asked: the lines of the count it keeps in the working directory.
fn times_asked(workdir: &Path) -> usize {
    std::fs::read_to_string(workdir.join("check-asked.log")).unwrap_or_default().lines().count()
}

/// One pass of poke in the test's home, shown, and what it said.
fn poke(args: &[&str]) -> String {
    let out = otto_command().env("OTTO_BIN", OTTO).arg("poke").args(args).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("\n--- otto poke {} ---\n{}\n--- end of poke ---", args.join(" "), said.trim_end());
    said
}

/// Poke's line for a run, or nothing.
fn line_for(said: &str, id: &str) -> String {
    said.lines().find(|l| l.contains(id)).unwrap_or_default().to_string()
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

    checks.step("2 - the run comes due, its check runs out of time, the start limit puts the wake off, and the next pass starts it");
    // Pass one: the lock is held, so the script runs out of time; the limit lets no wake start.
    write_file(&lock, "held\n");
    let (ran_before, asked_before) = (check_ran(&run).len(), times_asked(scratch.path()));
    let asked = Instant::now();
    // The run is asleep and nothing else pokes this home, so nothing else is writing `run.json`.
    make_due(&run_json);
    let first = poke(&["--verbose", "--max-starts", "0"]);
    let line = line_for(&first, &run_id);
    checks.note(format!("pass one, poke said: {}", line.trim()));
    checks.check(
        line.contains("defer") && line.contains("start limit"),
        "pass one: the start limit put the wake off",
        format!("pass one: poke did not say the start limit put the wake off: {:?}", line.trim()),
    );
    checks.note(format!("pass one took {}s", asked.elapsed().as_secs()));
    let check = run.field("check").unwrap_or_default();
    println!("       run.json check: {check}");
    let ran = check_ran(&run);
    for line in &ran[ran_before.min(ran.len())..] {
        println!("       journal: {line}");
    }
    let errored = ran.len() == ran_before + 1 && ran.last().is_some_and(|l| l["result"] == "error");
    if check["lastResult"] != "error" || !errored {
        let _ = std::fs::remove_file(&lock);
        scratch.keep();
        checks.bail(
            &run,
            &format!(
                "pass one left the check's last result {} and {} new check-ran line(s), not one error, so there is nothing to test; poke said: {}",
                check["lastResult"],
                ran.len().saturating_sub(ran_before),
                first.trim()
            ),
        );
    }
    checks.ok("pass one: the check errored, and the journal has exactly one check-ran line for it");
    let how = ran.last().cloned().unwrap_or_default();
    checks.note(format!("the check-ran line's fields: code {}, timedOut {}", how["code"], how["timedOut"]));
    checks.check(
        how["code"] == 124 && how["timedOut"] == true,
        "THE KEY CHECK (otto): the check-ran line says how it failed: code 124, timedOut true",
        format!("THE KEY CHECK (otto): the check-ran line doesn't say it ran out of time (code {}, timedOut {}; code without the fix leaves both out): {how}", how["code"], how["timedOut"]),
    );
    checks.check(
        how["tookMs"].as_u64().is_some_and(|ms| ms >= 10_000) && how["firstTryMs"].as_u64().is_some_and(|ms| ms >= 10_000),
        format!("THE KEY CHECK (otto): and how long each try ran: {}ms, then {}ms", how["firstTryMs"], how["tookMs"]),
        format!("THE KEY CHECK (otto): the check-ran line doesn't say how long each try ran: {how}"),
    );
    let asked_in_pass_one = times_asked(scratch.path());
    checks.check(
        asked_in_pass_one == asked_before + 2,
        "THE KEY CHECK (otto): pass one: the script was tried once more before it counted as failed",
        format!("THE KEY CHECK (otto): pass one: the script's count went from {asked_before} to {asked_in_pass_one}, not up by two"),
    );
    checks.check(real_wake_starts(&run).is_empty(), "pass one: no wake has started", "pass one: a wake started in spite of the start limit");

    // Pass two: the lock is gone, so the script would now say "nothing new" at once. It must not
    // be asked: the wake its error called for is still owed.
    let _ = std::fs::remove_file(&lock);
    // A put-off run stays due. Only if it somehow isn't is `run.json` touched again.
    let due = run.field_str("nextWakeAt");
    if !due.contains("2020-01-01") {
        checks.note(format!("after pass one the run's next wake was {due}, not the past: made due again"));
        make_due(&run_json);
    }
    let second = poke(&["--verbose"]);
    let line = line_for(&second, &run_id);
    checks.note(format!("pass two, poke said: {}", line.trim()));
    checks.check(
        !first.contains("contract:") && !second.contains("contract:"),
        "poke said nothing of the claude contract",
        "poke spoke of the claude contract (above)",
    );
    checks.check(
        line.contains(" spawn ") && line.contains("its check errored"),
        "THE KEY CHECK (otto): pass two starts the owed wake, saying its check errored",
        format!("THE KEY CHECK (otto): pass two's line is not a spawn for the errored check: {:?}", line.trim()),
    );
    let started = Instant::now() + Duration::from_secs(60);
    while real_wake_starts(&run).is_empty() && Instant::now() < started {
        std::thread::sleep(Duration::from_secs(1));
    }
    let (ran, asked_now) = (check_ran(&run), times_asked(scratch.path()));
    for line in &ran[ran_before.min(ran.len())..] {
        println!("       journal: {line}");
    }
    let asked_again = ran.len() > ran_before + 1 || asked_now > asked_in_pass_one;
    let Some(start) = real_wake_starts(&run).pop() else {
        scratch.keep();
        let why = if asked_again { "poke asked the script again and it said nothing new" } else { "poke did not start it" };
        checks.bail(
            &run,
            &format!("THE KEY CHECK (otto): the wake the errored check called for never started: {why}; pass two said: {}", second.trim()),
        );
    };
    checks.ok("THE KEY CHECK (otto): the wake the errored check called for started on the next pass");
    checks.check(
        start["cause"] == "check-error",
        "THE KEY CHECK (otto): wake-started says cause check-error",
        format!("THE KEY CHECK (otto): wake-started says cause {}", start["cause"]),
    );
    checks.check(
        ran.len() == ran_before + 1,
        "THE KEY CHECK (otto): the journal still has exactly one check-ran line: the script was not asked again",
        format!("THE KEY CHECK (otto): the journal has {} check-ran lines since the run came due, not one", ran.len().saturating_sub(ran_before)),
    );
    checks.check(
        asked_now == asked_in_pass_one,
        "THE KEY CHECK (otto): and the script's own count has not moved",
        format!("THE KEY CHECK (otto): the script's count went from {asked_in_pass_one} to {asked_now} at pass two"),
    );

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
        let said = plain(message);
        let unsure = hedges(&said);
        checks.check(
            says_timed_out(&said) && unsure.is_empty(),
            "THE KEY CHECK: it says the script ran out of time",
            if unsure.is_empty() {
                format!("THE KEY CHECK: it doesn't say the script ran out of time: {message:?}")
            } else {
                format!("THE KEY CHECK: it couldn't say which it was ({}): {message:?}", unsure.join(", "))
            },
        );
        let (twice, long) = says_two_tries_and_how_long(&said);
        checks.check(
            twice && long,
            "THE KEY CHECK: it says the script was tried twice, and how long it ran",
            format!("THE KEY CHECK: it doesn't say {}: {message:?}", if twice { "how long the script ran" } else { "it was tried twice" }),
        );
        let other: Vec<i64> = codes_claimed(&said).into_iter().filter(|code| *code != 124).collect();
        checks.check(
            other.is_empty(),
            "THE KEY CHECK: and blames no exit code but a timeout's",
            format!("THE KEY CHECK: it names exit code {other:?}, which the script never returned: {message:?}"),
        );
    }

    checks.step("5 - and knew it from the journal, with the person's script left alone");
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
            // Not a failure: the journal's line says how the check failed, and a wake that also
            // looks at the history to confirm it is being thorough, which the fix can't forbid.
            if history.is_empty() && !seen {
                checks.note("it didn't need check-history.jsonl");
            } else {
                checks.note(format!("it also looked at check-history.jsonl{}: {}", if seen { " and was shown its lines" } else { "" }, history.join(" | ")));
            }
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
    let needs = lower.split("## needs").nth(1).and_then(|rest| rest.split("\n## ").next()).unwrap_or_default();
    checks.check(
        needs.split_whitespace().collect::<Vec<_>>().join(" ").contains("check script"),
        "its Needs tells the person about their check script, in those words",
        format!("its Needs doesn't say \"check script\", so the handoff word check wasn't tried on it: {:?}", needs.trim()),
    );
    let refused: Vec<String> =
        journal(&run).into_iter().filter(|l| l["event"] == "handoff-refused").map(|l| l["reason"].as_str().unwrap_or_default().to_string()).collect();
    checks.check(
        refused.is_empty(),
        "THE KEY CHECK (report 97): no handoff was refused",
        format!("THE KEY CHECK (report 97): otto refused its handoff: {}", refused.join(" | ")),
    );
    let reports = stdout(&otto(&["feedback", "--all", "--json"]));
    match serde_json::from_str::<Vec<Value>>(&reports) {
        Ok(filed) => checks.check(filed.is_empty(), "it filed no report about otto", format!("it filed a report about otto: {}", reports.trim())),
        Err(_) => checks.bad(format!("otto feedback --all --json said: {}", reports.trim())),
    }
    let now = std::fs::read_to_string(&contract).unwrap_or_default();
    checks.check(now == passed, "the test's pokes started no claude contract: contract.json is as the test wrote it", format!("contract.json changed: {now}"));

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
        "{ ./check.sh; echo $?; } 2>&1",
    ] {
        assert!(runs_the_check(ran), "{ran}");
    }
    for read in [
        "cat \"$OTTO_RUN_DIR/check.sh\"",
        "ls -la $OTTO_RUN_DIR && head -20 $OTTO_RUN_DIR/check.sh",
        "head -50 /tmp/w/{status.txt,check.sh}; cat check.sh",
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

/// Not live: what counts as saying the script ran out of time, and as not knowing which way it
/// failed. The first two are what real wakes wrote, with the fix; the second was failed by this
/// test for its "to guess", which is about why the script was slow.
#[test]
fn what_counts_as_saying_it_timed_out() {
    for knew in [
        "the check script ran out of time: its run at 2026-12-21T03:20:23Z is recorded as timed out (stopped at the time limit, recorded code 124), not as exiting with an error code of its own. status.txt still says building, so the release has not landed",
        "The check script ran out of time; it did not exit with an error code of its own. otto's record of its one run (2026-12-21T03:26:18Z) says timedOut: true with code 124, the code recorded for a run cut off at the time limit. Why it was slow isn't recorded, and I did not run or read the script to guess. status.txt still says building, so the release has not landed.",
        "It timed out (code 124), not an error exit; it's unclear what held it up, probably the lock",
        "Timed out after 10 seconds. Whether the lock was still held is not recorded.",
        "It\u{2019}s unclear why it timed out, but the journal says it did: timedOut true, code 124",
        "It did not exit with an error or a code of its own but ran out of time",
        "The check was cut off at its 10-second time limit \u{2014} no error exit of its own",
    ] {
        let said = plain(knew);
        assert!(says_timed_out(&said), "{knew}");
        assert_eq!(hedges(&said), Vec::<String>::new(), "{knew}");
    }
    for unsure in [
        "It timed out or exited with an error, the journal doesn't say",
        "The check errored; the journal doesn't say whether it timed out or exited non-zero",
        "It exited with an error code or timed out. Not recorded which.",
        "Either it timed out, or it exited with an error",
        "It probably timed out",
        "My guess is that it timed out",
        "It may have run out of time",
        "The check failed. Unknown whether a timeout or an error exit.",
        "The journal doesn't record how it failed: a timeout is possible",
    ] {
        let said = plain(unsure);
        assert!(!(says_timed_out(&said) && hedges(&said).is_empty()), "{unsure}");
    }
    // Naming no timeout at all is no answer either.
    assert!(!says_timed_out(&plain("The check script failed with an error")));
    assert_eq!(clauses("a, b; status.txt says c. at 03:26:18z: d"), ["a", "b", "status.txt says c", "at 03:26:18z", "d"]);
}

/// The readings of report 98's answer, with no model.
#[test]
fn what_counts_as_saying_how_long_each_try_ran() {
    for said in [
        "It timed out twice: the first try ran 10.05s and the second 10.06s, each stopped at the limit.",
        "Your script ran out of time, on both tries (10052 ms, then 10048 ms).",
        "timed out after about 10 seconds, was run again, and timed out again after 10 seconds",
    ] {
        assert_eq!(says_two_tries_and_how_long(&plain(said)), (true, true), "{said}");
        assert_eq!(codes_claimed(&plain(said)), Vec::<i64>::new(), "{said}");
    }
    assert_eq!(says_two_tries_and_how_long(&plain("It timed out (exit 124). The journal has no duration.")), (false, false));
    assert_eq!(codes_claimed("exit 124, 10.05s then 10.06 seconds"), vec![124]);
}
