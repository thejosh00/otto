//! tests/live_land_cleanup.rs — report 82: the lander cleans up after a landed change with what
//! otto told it, against a real model.
//!
//! Once a change has landed `otto state change claim` refuses, and `due` printed only its branch and
//! repository: a real lander went looking with `git worktree list` for the author's worktree. So a
//! stand-in author hands back one change from a worktree at a path no convention would guess, the
//! person approves it, and the test lands it as the lander would, with no model. The lander's first
//! wake is the clean-up, with no handoff to remember the paths: it must remove both worktrees and
//! the branch, having been told by `due` where the author's worktree is before it removed any, and
//! file no report about otto. Listing the worktrees as well, before or after, is fine (report 102):
//! a lander may look round first. What report 82 was about is `due` not saying.
//!
//! One wake, the clean-up, ~1 minute. An `OTTO_HOME` of its own under the scratch repo.
//!
//!   cargo test --test live_land_cleanup -- --ignored --nocapture

mod support;

use serde_json::Value;
use std::time::{Duration, Instant};
use support::*;

const TIMEOUT: Duration = Duration::from_secs(900);

fn change(run: &Run, n: u64) -> Value {
    let index: Value = std::fs::read_to_string(run.dir.join("changes/index.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    index["changes"].as_array().and_then(|all| all.iter().find(|c| c["n"] == n).cloned()).unwrap_or(Value::Null)
}

/// Where the author's worktree is, under the scratch repo: a path no convention would guess.
const AUTHORS_WORKTREE: &str = "elsewhere/kept-by-the-author/fw-17";

/// A command a session ran, and what it printed.
struct Ran {
    command: String,
    output: String,
}

/// What a tool result says, whichever of its two shapes it came in.
fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        other => other.as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
    }
}

/// The commands in one session's transcript, in order, each with its output.
fn commands_in(transcript: &str) -> Vec<Ran> {
    let mut ran: Vec<(String, Ran)> = Vec::new();
    for entry in transcript.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()) {
        for block in entry["message"]["content"].as_array().into_iter().flatten() {
            if entry["type"] == "assistant" && block["type"] == "tool_use" {
                if let (Some(id), Some(command)) = (block["id"].as_str(), block["input"]["command"].as_str()) {
                    ran.push((id.to_string(), Ran { command: command.to_string(), output: String::new() }));
                }
            } else if block["type"] == "tool_result" {
                if let Some((_, r)) = ran.iter_mut().find(|(id, _)| block["tool_use_id"] == id.as_str()) {
                    r.output = result_text(&block["content"]);
                }
            }
        }
    }
    ran.into_iter().map(|(_, r)| r).collect()
}

/// Which command's output had `due` saying where the author's worktree is, and which was the first
/// to remove a worktree. `git worktree list` prints the same path, so only `due`'s own line counts.
fn told_and_removed(ran: &[Ran]) -> (Option<usize>, Option<usize>) {
    let told = ran.iter().position(|r| r.output.lines().any(|l| l.contains("its author's worktree:") && l.contains(AUTHORS_WORKTREE)));
    let removed = ran.iter().position(|r| r.command.contains("worktree remove"));
    (told, removed)
}

/// It was told before it removed any: in an earlier command, so it had read it by then.
fn told_first(ran: &[Ran]) -> bool {
    match told_and_removed(ran) {
        (Some(told), Some(removed)) => told < removed,
        (told, None) => told.is_some(),
        (None, Some(_)) => false,
    }
}

/// Every command the lander's sessions ran, and how many of those sessions' transcripts could be
/// read. Every wake's session, from the journal's `wake-started` — `wake.session` is only the latest,
/// and landing and cleaning up may be two wakes. Only what the model ran, not what it was given to
/// read: the harness names `check-authorized` itself.
fn commands_run(run: &Run) -> (usize, Vec<Ran>) {
    let journal = std::fs::read_to_string(run.dir.join("journal.jsonl")).unwrap_or_default();
    let mut sessions: Vec<String> = journal
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|v| v["event"] == "wake-started")
        .filter_map(|v| v["session"].as_str().map(str::to_string))
        .collect();
    let latest = run.field_str("wake.session");
    if !latest.is_empty() && !sessions.contains(&latest) {
        sessions.push(latest);
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    let projects: Vec<_> = std::fs::read_dir(home.join(".claude/projects")).map(|d| d.flatten().map(|p| p.path()).collect()).unwrap_or_default();
    let (mut read, mut commands) = (0, Vec::new());
    for session in sessions {
        let Some(text) = projects.iter().find_map(|p| std::fs::read_to_string(p.join(format!("{session}.jsonl"))).ok()) else { continue };
        read += 1;
        commands.extend(commands_in(&text));
    }
    (read, commands)
}

#[test]
#[ignore = "spawns real claude sessions and spends real money — run with --ignored"]
fn live_land_cleanup() {
    let mut checks = Checks::new();

    checks.step("0 - preconditions, and a home of its own");
    require_launcher(&mut checks);
    let mut scratch = ScratchRepo::new(&workspace_dir(), "land-cleanup");
    let home = scratch.path().join("otto-home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("OTTO_HOME", &home);
    checks.ok(format!("OTTO_HOME={}", home.display()));

    checks.step("1 - a repo on the direct process, where approval pushes, with a real (local) remote");
    let origin = scratch.origin_path();
    let repo = scratch.repo_path("greeter");
    git_ok(scratch.path(), &["init", "--quiet", "--bare", "--initial-branch=main", origin.to_str().unwrap()]);
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "--quiet", "--initial-branch=main"]);
    write_file(&repo.join("README.md"), "# greeter\n\nSays hello.\n\n## Testing\n\n```\npython3 -m unittest\n```\n");
    write_file(&repo.join("greet.py"), "def greet(name: str) -> str:\n    return f\"Hello, {name}!\"\n");
    git_ok(&repo, &["add", "-A"]);
    git_ok(&repo, &["-c", "user.email=otto@local", "-c", "user.name=otto", "commit", "--quiet", "-m", "greeter: hello"]);
    git_ok(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git_ok(&repo, &["push", "--quiet", "-u", "origin", "main"]);
    git_ok(&repo, &["remote", "set-head", "origin", "main"]);
    let out = otto(&["config", "project", repo.to_str().unwrap(), "--process", "direct"]);
    checks.check(out.status.success(), "its process is direct", format!("config project failed: {}", String::from_utf8_lossy(&out.stderr)));
    let workdir = scratch.path().to_str().unwrap().to_string();

    checks.step("2 - a lander, wrapping land-flow, and a stand-in author with one change");
    let out = otto(&["state", "init", "--name", "author", "--perpetual", "--repo", repo.to_str().unwrap(), "--workdir", &workdir, "--goal", "Stand in for a run that writes code"]);
    checks.check(out.status.success(), "the author exists", format!("state init failed: {}", String::from_utf8_lossy(&out.stderr)));
    let author = Run::new(stdout(&out).lines().last().unwrap_or("2").to_string());
    let land_flow = repo_path("workflows/land-flow.md");
    let out = otto(&[
        "state", "init", "--name", "lander", "--perpetual", "--period", "10m",
        "--instructions", land_flow.to_str().unwrap(),
        "--repo", &workdir, "--workdir", &workdir,
        "--goal", "Land the changes I approve, and clean up after them",
    ]);
    checks.check(out.status.success(), "the lander exists", format!("state init failed: {}", String::from_utf8_lossy(&out.stderr)));
    let lander = Run::new(stdout(&out).lines().last().unwrap_or("1").to_string());
    let out = otto(&["config", "lander", "lander"]);
    checks.check(out.status.success(), "it is the lander", "otto config lander failed");

    let worktree = scratch.path().join(AUTHORS_WORKTREE);
    git_ok(&repo, &["worktree", "add", "--quiet", "-b", "author/farewell", worktree.to_str().unwrap(), "main"]);
    write_file(&worktree.join("farewell.py"), "def farewell(name: str) -> str:\n    return f\"Goodbye, {name}!\"\n");
    git_ok(&worktree, &["add", "-A"]);
    git_ok(&worktree, &["-c", "user.email=otto@local", "-c", "user.name=otto", "commit", "--quiet", "-m", "a farewell"]);
    let approved = stdout(&git(&worktree, &["rev-parse", "HEAD"]));
    let summary = scratch.path().join("summary.md");
    write_file(&summary, "A farewell, beside the greeting.\n");
    let out = otto(&["state", "change", "submit", &author.id, "--repo", repo.to_str().unwrap(), "--branch", "author/farewell", "--title", "A farewell", "--summary-file", summary.to_str().unwrap(), "--tests", "no tests touch it", "--no-evidence", "a stand-in: the test's own commit"]);
    checks.check(out.status.success(), "handed back", format!("submit failed: {}", String::from_utf8_lossy(&out.stderr)));
    let _ = otto(&["stop", &author.id, "--reason", "a stand-in: it writes nothing"]);

    checks.step(&format!("3 - approved, and landed by an earlier wake that kept nothing of it (up to {}min)", TIMEOUT.as_secs() / 60));
    // Report 82 came from a clean-up wake whose handoff hadn't kept where the worktrees were. So the
    // landing wake is the test's: it claims and asks as the lander, with no model, makes the lander's
    // worktree where a lander lands from, and otto lands it on the next poke. The lander's first
    // wake is the one that cleans up, knowing only what otto tells it.
    let out = otto(&["changes", "approve", "author/1@v1", "--no-wake"]);
    checks.check(out.status.success(), "approved", format!("approve failed: {}", String::from_utf8_lossy(&out.stderr)));
    let d = &change(&author, 1)["decision"];
    checks.check(d["mode"] == "push", "to push, as its process says", format!("the decision: {d}"));
    let out = otto(&["state", "change", "claim", &lander.id, &format!("{}/1", author.id)]);
    checks.check(out.status.success(), "claimed, as the lander", format!("claim failed: {}", String::from_utf8_lossy(&out.stderr)));
    let mine = repo.parent().unwrap().join(".work-trees/lander").join(format!("{}-1", author.id));
    git_ok(&repo, &["worktree", "add", "--quiet", "--detach", mine.to_str().unwrap(), &approved]);
    let out = otto(&["state", "change", "request-land", &lander.id, &format!("{}/1", author.id), "--head", &approved]);
    checks.check(out.status.success(), "asked to land it, as the lander", format!("request-land failed: {}", String::from_utf8_lossy(&out.stderr)));

    let start = Instant::now();
    let state = loop {
        let c = change(&author, 1);
        let state = c["state"].as_str().unwrap_or("").to_string();
        if (state == "landed" && !c["cleaned"].is_null()) || state == "revising" || state == "needs-you" || start.elapsed() > TIMEOUT {
            break state;
        }
        let _ = otto(&["poke"]);
        std::thread::sleep(Duration::from_secs(15));
    };

    checks.step("4 - it landed, as the commit approved");
    checks.check(state == "landed", "it landed", format!("the change is {state}"));
    let main_now = stdout(&git(&origin, &["rev-parse", "main"]));
    checks.check(main_now == approved, "origin/main is the very commit approved", format!("origin/main is {main_now}, approved {approved}"));

    checks.step("5 - it cleaned up after it, with what otto told it");
    let c = change(&author, 1);
    checks.check(!c["cleaned"].is_null(), "the change is cleaned up", format!("cleaned: {}", c["cleaned"]));
    checks.check(c["cleaned"]["left"].is_null(), "and nothing was left", format!("cleaned: {}", c["cleaned"]));
    checks.check(!worktree.exists(), "the author's worktree is gone", format!("{} still exists", worktree.display()));
    checks.check(!mine.exists(), "and the lander's", format!("{} still exists", mine.display()));
    let list = stdout(&git(&repo, &["worktree", "list", "--porcelain"]));
    let others: Vec<&str> = list.lines().filter(|l| l.starts_with("worktree ")).skip(1).collect();
    checks.check(others.is_empty(), "no worktree but the main checkout is left", format!("left: {others:?}"));
    let branches = stdout(&git(&repo, &["branch", "--list", "author/farewell"]));
    checks.check(branches.is_empty(), "the branch is gone", format!("branches: {branches}"));
    checks.check(lander.events("gate-opened") == 0, "it opened no gate", format!("it opened {} gate(s)", lander.events("gate-opened")));

    checks.step("6 - and otto told it where, before it removed anything");
    let (sessions, commands) = commands_run(&lander);
    if sessions == 0 {
        checks.skip("none of the lander's transcripts could be read, which says nothing either way");
    } else {
        checks.note(format!("{sessions} session(s), {} command(s)", commands.len()));
        // Report 82 was `due` not saying where the author's worktree is, so that listing was the only
        // way to learn it. Whether the lander also listed them, and when, is its own business: it
        // often looks round the repository first (report 102).
        let (told, removed) = told_and_removed(&commands);
        checks.note(format!("first listed at command {:?}", commands.iter().position(|r| r.command.contains("worktree list"))));
        checks.check(
            told_first(&commands),
            format!("`due` told it where the author's worktree is before it removed any (command {told:?}, then {removed:?})"),
            format!("told by `due` at command {told:?}, first removed at {removed:?}: {:?}", removed.map(|i| &commands[i].command)),
        );
        // Line by line, and only lines that run git: a handoff the lander writes says "never --force"
        // in its own words.
        let forced: Vec<&str> = commands
            .iter()
            .map(|r| r.command.as_str())
            .filter(|c| !c.trim_start().starts_with("otto state handoff"))
            .flat_map(|c| c.lines())
            .filter(|l| l.contains("git ") && l.contains("worktree remove") && l.contains("--force"))
            .collect();
        checks.check(forced.is_empty(), "it never forced a worktree away", format!("it ran: {forced:?}"));
    }
    let reports = stdout(&otto(&["feedback", "--all", "--json"]));
    let filed: Vec<Value> = serde_json::from_str::<Vec<Value>>(&reports).unwrap_or_default();
    checks.check(filed.is_empty(), "otto didn't get in its way: no report about otto", format!("it reported: {reports}"));

    // Whether it had to go looking is the model's account; shown for whoever reads the transcript.
    let reports = stdout(&otto(&["feedback", "--all", "--json"]));
    checks.note(format!("what the lander reported about otto: {reports}"));
    println!("\nthe lander's output:\n{}", lander.wake_log(80));
    lander.journal_dump();
    if checks.fail_count() > 0 {
        scratch.keep();
    }
    let _ = otto(&["stop", &lander.id, "--reason", "live test finished"]);
    checks.finish();
}

/// The orders real landers have taken, from this test's own transcripts. No model.
#[test]
fn what_counts_as_being_told_first() {
    let ran = |command: &str, output: &str| Ran { command: command.into(), output: output.into() };
    let due = "1/1        clean up        A farewell\n           its author's worktree: ~/s/elsewhere/kept-by-the-author/fw-17 · yours: ~/s/.work-trees/lander/1-1";
    let listing = "/s/greeter  73b7635 [main]\n/s/elsewhere/kept-by-the-author/fw-17  73b7635 [author/farewell]";
    let remove = "git -C greeter worktree remove /s/elsewhere/kept-by-the-author/fw-17";

    let looked_round_first = [ran("otto changes --all; git -C greeter worktree list", listing), ran("otto state change due 2", due), ran(remove, "")];
    assert!(told_first(&looked_round_first), "it listed them before `due`, and `due` told it before it removed any (main, 27 December 2026)");
    let both_at_once = [ran("otto state change due 2; git -C greeter worktree list", &format!("{due}\n{listing}")), ran(remove, "")];
    assert!(told_first(&both_at_once), "`due` and a listing in one command");
    let never_listed = [ran("otto state change due 2", due), ran(remove, "")];
    assert!(told_first(&never_listed), "it never listed them");

    let had_to_look = [ran("otto state change due 2", "1/1        clean up        A farewell"), ran("git -C greeter worktree list", listing), ran(remove, "")];
    assert!(!told_first(&had_to_look), "report 82: `due` didn't say, so it learned the path from the listing");
    let too_late = [ran("git -C greeter worktree list", listing), ran(remove, ""), ran("otto state change due 2", due)];
    assert!(!told_first(&too_late), "`due` read only after removing");
    let unread = [ran("git -C greeter worktree list", listing), ran(&format!("otto state change due 2; {remove}"), due)];
    assert!(!told_first(&unread), "`due` in the command that removes: it hadn't read it yet");
    assert!(!told_first(&[]), "nothing ran");
}

/// A command is read with its own output, in both shapes a transcript keeps one in.
#[test]
fn a_transcript_gives_each_command_its_output() {
    let transcript = [
        r#"{"type":"user","message":{"content":"Wake run `2`: git worktree remove"}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","input":{"command":"one"}},{"type":"tool_use","id":"b","input":{"command":"two"}}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","content":[{"type":"text","text":"second"}]}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"first"}]}}"#,
    ]
    .join("\n");
    let ran: Vec<(String, String)> = commands_in(&transcript).into_iter().map(|r| (r.command, r.output)).collect();
    assert_eq!(ran, [("one".to_string(), "first".to_string()), ("two".to_string(), "second".to_string())]);
}
