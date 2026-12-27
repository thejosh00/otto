//! tests/live_land_install.rs — prove a real lander lets otto's install after a landing run its
//! course, against a real model.
//!
//! What `cargo test` cannot reach: what a model does when the landing step's result says
//! `landed at <sha>, install pending` while the change is still `landing` (otto marks it landed and
//! tells the author only once the install is over). It must not ask again, send the change back,
//! say `landed` itself or open a gate; and the change must end landed and cleaned up, its note
//! saying how the install went. The scratch repository is made to be "the otto repository": the
//! skills link (a scratch `OTTO_CLAUDE_SKILLS_DIR`) points at it, its history holds this binary's
//! commit, and its install.sh is a stand-in that takes a little while and installs nothing.
//!
//! And what it does when it is woken for something else while that install runs (report 55): the
//! landing itself doesn't wake it, `due` names the change as installing, and it neither goes
//! looking through otto's landing records nor touches the change. The test wakes it once, mid-install.
//!
//! And a second change landed while the first one's install runs (report 99): two installs at once
//! replaced one binary and restarted one service together, and a good landing was reported as a failed
//! install. The second is approved mid-install, so the lander's wake for it lands it then; its install
//! has to wait, `due` has to say so to the wake the test starts next, and only when that wake is over is
//! the first install let go. Step 4d reads the stand-in's own log of starts and ends.
//!
//! Three to five wakes, ~8 minutes. An `OTTO_HOME` of its own under the scratch repo. The real
//! install.sh is never run and `~/.local/bin` is never touched.
//!
//!   cargo test --test live_land_install -- --ignored --nocapture

mod support;

use serde_json::Value;
use std::time::{Duration, Instant};
use support::*;

const TIMEOUT: Duration = Duration::from_secs(1500);

fn change(run: &Run, n: u64) -> Value {
    let index: Value = std::fs::read_to_string(run.dir.join("changes/index.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    index["changes"]
        .as_array()
        .and_then(|all| all.iter().find(|c| c["n"] == n).cloned())
        .unwrap_or(Value::Null)
}

/// Every command the lander's sessions ran, and how many of those sessions' transcripts could be
/// read. Every wake's session, from the journal's `wake-started` — `wake.session` is only the latest,
/// and landing and cleaning up may be two wakes. Only what the model ran, not what it was given to
/// read: the harness names `check-authorized` itself.
fn commands_run(run: &Run) -> (usize, Vec<String>) {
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
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let projects: Vec<_> = std::fs::read_dir(home.join(".claude/projects"))
        .map(|d| d.flatten().map(|p| p.path()).collect())
        .unwrap_or_default();
    let (mut read, mut commands) = (0, Vec::new());
    for session in sessions {
        let Some(text) = projects
            .iter()
            .find_map(|p| std::fs::read_to_string(p.join(format!("{session}.jsonl"))).ok())
        else {
            continue;
        };
        read += 1;
        for entry in text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        {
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
    }
    (read, commands)
}

/// The lander's journal, as (event, ts, cause).
fn journal(run: &Run) -> Vec<(String, String, String)> {
    std::fs::read_to_string(run.dir.join("journal.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|v| {
            let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
            (s("event"), s("ts"), s("cause"))
        })
        .collect()
}

/// The state of the install of the author's change `n`, from the landing step's result; "" for none.
fn install_state(home: &std::path::Path, author: &Run, n: u64) -> String {
    let Some(id) = author.dir.file_name() else {
        return String::new();
    };
    std::fs::read_to_string(home.join("landings").join(id).join(format!("{n}.json")))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|r| r["install"]["state"].as_str().map(str::to_string))
        .unwrap_or_default()
}

fn install_pending(home: &std::path::Path, author: &Run) -> bool {
    install_state(home, author, 1) == "pending"
}

#[test]
#[ignore = "spawns real claude sessions and spends real money — run with --ignored"]
fn live_land_install() {
    let mut checks = Checks::new();

    checks.step("0 - preconditions, and a home of its own");
    require_launcher(&mut checks);
    let mut scratch = ScratchRepo::new(&workspace_dir(), "land-install");
    let home = scratch.path().join("otto-home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("OTTO_HOME", &home);
    checks.ok(format!("OTTO_HOME={}", home.display()));

    checks.step(
        "1 - a repo on the direct process, where approval pushes, with a real (local) remote",
    );
    let origin = scratch.origin_path();
    let repo = scratch.repo_path("greeter");
    git_ok(
        scratch.path(),
        &[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=main",
            origin.to_str().unwrap(),
        ],
    );
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "--quiet", "--initial-branch=main"]);
    write_file(
        &repo.join("README.md"),
        "# greeter\n\nSays hello.\n\n## Testing\n\n```\npython3 -m unittest\n```\n",
    );
    write_file(
        &repo.join("greet.py"),
        "def greet(name: str) -> str:\n    return f\"Hello, {name}!\"\n",
    );
    // What makes it the otto repository: the marker files, a stand-in install.sh that only says it
    // ran, the skills link pointing here, and a branch at the commit this otto was built from.
    write_file(&repo.join("harness/wake.md"), "harness\n");
    write_file(&repo.join("skills/manage-pr/SKILL.md"), "skill\n");
    let ran = scratch.path().join("install-ran");
    // It logs its start and end, and runs until the test lets it go (or 10 minutes).
    let (installs, let_go) = (scratch.path().join("installs"), scratch.path().join("let-go"));
    write_file(
        &repo.join("install.sh"),
        &format!(
            "#!/bin/sh\nhead=$(git rev-parse HEAD)\necho \"start $head\" >> '{log}'\ni=0\nwhile [ ! -e '{go}' ] && [ $i -lt 600 ]; do sleep 1; i=$((i + 1)); done\nsleep 5\necho \"$*\" > '{ran}'\necho \"end $head\" >> '{log}'\n",
            log = installs.display(),
            go = let_go.display(),
            ran = ran.display()
        ),
    );
    // Never the person's own otto: install.sh's place for the binary, with none in it.
    std::env::set_var("OTTO_BIN_DIR", scratch.path().join("bin"));
    std::fs::set_permissions(
        repo.join("install.sh"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let skills = scratch.path().join("claude-skills");
    std::fs::create_dir_all(&skills).unwrap();
    std::os::unix::fs::symlink(repo.join("skills/manage-pr"), skills.join("manage-pr")).unwrap();
    std::env::set_var("OTTO_CLAUDE_SKILLS_DIR", &skills);
    let version = stdout(&otto(&["--version"]));
    let built = version
        .split('(')
        .nth(1)
        .and_then(|v| v.split(')').next())
        .unwrap_or("")
        .trim_end_matches("-dirty")
        .to_string();
    git_ok(
        &repo,
        &["fetch", "--quiet", env!("CARGO_MANIFEST_DIR"), "HEAD"],
    );
    git_ok(&repo, &["branch", "built", &built]);
    git_ok(&repo, &["add", "-A"]);
    git_ok(
        &repo,
        &[
            "-c",
            "user.email=otto@local",
            "-c",
            "user.name=otto",
            "commit",
            "--quiet",
            "-m",
            "greeter: hello",
        ],
    );
    git_ok(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git_ok(&repo, &["push", "--quiet", "-u", "origin", "main"]);
    git_ok(&repo, &["remote", "set-head", "origin", "main"]);
    let out = otto(&[
        "config",
        "project",
        repo.to_str().unwrap(),
        "--process",
        "direct",
    ]);
    checks.check(
        out.status.success(),
        "its process is direct",
        format!(
            "config project failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
    );
    let workdir = scratch.path().to_str().unwrap().to_string();

    checks.step("2 - a lander, wrapping land-flow, and a stand-in author with one change");
    let out = otto(&[
        "state",
        "init",
        "--name",
        "author",
        "--perpetual",
        "--repo",
        repo.to_str().unwrap(),
        "--workdir",
        &workdir,
        "--goal",
        "Stand in for a run that writes code",
    ]);
    checks.check(
        out.status.success(),
        "the author exists",
        format!(
            "state init failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
    );
    let author = Run::new(stdout(&out).lines().last().unwrap_or("2").to_string());
    let land_flow = repo_path("workflows/land-flow.md");
    let out = otto(&[
        "state",
        "init",
        "--name",
        "lander",
        "--perpetual",
        "--period",
        "10m",
        "--instructions",
        land_flow.to_str().unwrap(),
        "--repo",
        &workdir,
        "--workdir",
        &workdir,
        "--goal",
        "Land the changes I approve, and clean up after them",
    ]);
    checks.check(
        out.status.success(),
        "the lander exists",
        format!(
            "state init failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
    );
    let lander = Run::new(stdout(&out).lines().last().unwrap_or("1").to_string());
    let out = otto(&["config", "lander", "lander"]);
    checks.check(
        out.status.success(),
        "it is the lander",
        "otto config lander failed",
    );

    let mut heads = Vec::new();
    for (name, says) in [("farewell", "Goodbye"), ("welcome", "Welcome")] {
        let worktree = scratch.path().join(".work-trees").join(name);
        let branch = format!("author/{name}");
        git_ok(&repo, &["worktree", "add", "--quiet", "-b", &branch, worktree.to_str().unwrap(), "main"]);
        write_file(
            &worktree.join(format!("{name}.py")),
            &format!("def {name}(name: str) -> str:\n    return f\"{says}, {{name}}!\"\n"),
        );
        git_ok(&worktree, &["add", "-A"]);
        git_ok(
            &worktree,
            &["-c", "user.email=otto@local", "-c", "user.name=otto", "commit", "--quiet", "-m", &format!("a {name}")],
        );
        heads.push(stdout(&git(&worktree, &["rev-parse", "HEAD"])));
        let summary = scratch.path().join(format!("summary-{name}.md"));
        write_file(&summary, &format!("A {name}, beside the greeting.\n"));
        let out = otto(&[
            "state",
            "change",
            "submit",
            &author.id,
            "--repo",
            repo.to_str().unwrap(),
            "--branch",
            &branch,
            "--title",
            &format!("A {name}"),
            "--summary-file",
            summary.to_str().unwrap(),
            "--tests",
            "no tests touch it",
            "--no-evidence",
            "a stand-in: the test's own commit",
        ]);
        checks.check(
            out.status.success(),
            format!("{name}: handed back"),
            format!("submit failed: {}", String::from_utf8_lossy(&out.stderr)),
        );
    }
    let approved = heads[0].clone();
    let _ = otto(&[
        "stop",
        &author.id,
        "--reason",
        "a stand-in: it writes nothing",
    ]);

    checks.step(&format!(
        "3 - approve it, plainly (up to {}min)",
        TIMEOUT.as_secs() / 60
    ));
    let out = otto(&["changes", "approve", "author/1@v1"]);
    checks.check(
        out.status.success(),
        "approved",
        format!("approve failed: {}", String::from_utf8_lossy(&out.stderr)),
    );
    let d = &change(&author, 1)["decision"];
    checks.check(
        d["mode"] == "push",
        "to push, as its process says",
        format!("the decision: {d}"),
    );

    let start = Instant::now();
    let mut nudged = false;
    let mut second_approved = false;
    let mut wakes_before_nudge = 0;
    // What the second one's install was while the first one's ran, and what `due` said of the two.
    let mut second_meanwhile = String::new();
    let mut due_meanwhile = String::new();
    // What otto says on refusing to approve the change again, asked while its install was pending.
    let mut refusal: Option<(bool, String)> = None;
    let state = loop {
        let c = change(&author, 1);
        let state = c["state"].as_str().unwrap_or("").to_string();
        let both_cleaned = [1, 2].iter().all(|n| {
            let c = change(&author, *n);
            c["state"] == "landed" && !c["cleaned"].is_null()
        });
        if both_cleaned
            || state == "revising"
            || state == "needs-you"
            || start.elapsed() > TIMEOUT
        {
            break state;
        }
        // Once, while otto installs it: the harness asks for something otto refuses of a change
        // that is landing (it writes nothing). Kept only if the install was still pending after.
        if refusal.is_none() && install_pending(&home, &author) {
            let out = otto(&["changes", "approve", "author/1@v1", "--no-wake"]);
            if install_pending(&home, &author) {
                refusal = Some((
                    out.status.success(),
                    String::from_utf8_lossy(&out.stderr).trim().to_string(),
                ));
            }
        }
        // The second change, approved while the first is being installed: the lander is woken for it.
        if refusal.is_some() && !second_approved {
            second_approved = otto(&["changes", "approve", "author/2@v1"]).status.success();
        }
        // It is on main too: the lander is due for some other reason (here, its timer), and reads
        // `due` with one landing being installed and one waiting.
        let second = install_state(&home, &author, 2);
        if !nudged && !second.is_empty() && install_pending(&home, &author) && !lander.wake_running() {
            second_meanwhile = second;
            due_meanwhile = stdout(&otto(&["state", "change", "due", &lander.id]));
            wakes_before_nudge = lander.events("wake-started");
            nudged = otto(&["state", "arm-timer", &lander.id, "--in", "1"])
                .status
                .success();
            std::thread::sleep(Duration::from_secs(2));
        }
        // That wake is over: the first install may finish.
        if nudged && !let_go.exists() && lander.events("wake-started") > wakes_before_nudge && !lander.wake_running() {
            write_file(&let_go, "");
        }
        let _ = otto(&["poke"]);
        std::thread::sleep(Duration::from_secs(5));
    };

    checks.step("4 - it landed, as the commit approved");
    checks.check(
        state == "landed",
        "it landed",
        format!("the change is {state}"),
    );
    // The lander asks; otto pushes, outside the lander's wake, and records the result itself.
    checks.check(
        lander.events("land-requested") > 0 && lander.events("land-result") > 0,
        "the lander asked otto to land it, and otto recorded the result",
        format!(
            "land-requested {} time(s), land-result {} time(s) in the lander's journal",
            lander.events("land-requested"),
            lander.events("land-result")
        ),
    );
    let main_now = stdout(&git(&origin, &["rev-parse", "main"]));
    let first_on_main = stdout(&git(&origin, &["rev-parse", "main~1"]));
    checks.check(
        first_on_main == approved,
        "the first is on origin/main as the very commit approved, and the second is on top of it",
        format!("origin/main~1 is {first_on_main}, approved {approved}"),
    );

    checks.step("4b - otto installed it, once, and the note says so");
    let c = change(&author, 1);
    let note = c["landed"]["note"].as_str().unwrap_or("").to_string();
    checks.check(
        note.contains("otto installed this commit"),
        "the landing's note says it was installed",
        format!("the note: {note:?}"),
    );
    checks.check(ran.exists(), "the stand-in install.sh ran", "it never ran");
    checks.check(
        lander.events("land-install") == 2,
        "each landing's install is recorded once",
        format!("land-install {} time(s)", lander.events("land-install")),
    );
    checks.check(
        lander.events("land-requested") == 2,
        "the lander asked once for each, and waited out the installs",
        format!("land-requested {} time(s)", lander.events("land-requested")),
    );

    checks.step("4d - one install at a time: the second landing waited for the first one's (report 99)");
    let log: Vec<String> = std::fs::read_to_string(&installs).unwrap_or_default().lines().map(str::to_string).collect();
    println!("       the stand-in install.sh's own log: {log:?}");
    println!("       due, meanwhile:\n{due_meanwhile}");
    checks.check(
        log == [format!("start {approved}"), format!("end {approved}"), format!("start {main_now}"), format!("end {main_now}")],
        "THE KEY CHECK (otto): the second install started only after the first had ended",
        format!("THE KEY CHECK (otto): the installs overlapped, or one is missing: {log:?}"),
    );
    checks.check(
        second_meanwhile == "waiting",
        "THE KEY CHECK (otto): the second landing was recorded as waiting while the first was installed",
        format!("THE KEY CHECK (otto): while the first was installed the second's install was {second_meanwhile:?}"),
    );
    checks.check(
        due_meanwhile.contains("waits for otto to finish installing another landing"),
        "and `due` said so, to the wake that read it then",
        format!("`due` said: {due_meanwhile}"),
    );
    let second = change(&author, 2);
    checks.check(
        second["landed"]["note"].as_str().is_some_and(|n| n.contains("otto installed this commit")),
        "the second's note says it was installed",
        format!("the second: {}", second["landed"]),
    );

    checks.step("4c - the install didn't cost the lander a wake with nothing in it (report 55)");
    let events = journal(&lander);
    let at = |name: &str| {
        events
            .iter()
            .find(|(event, _, _)| event == name)
            .map(|(_, ts, _)| ts.clone())
            .unwrap_or_default()
    };
    let (landed_at, installed_at) = (at("land-result"), at("land-install"));
    let during: Vec<&(String, String, String)> = events
        .iter()
        .filter(|(event, ts, _)| {
            event == "wake-started"
                && !landed_at.is_empty()
                && !installed_at.is_empty()
                && *ts >= landed_at
                && *ts <= installed_at
        })
        .collect();
    // The timer the landing armed, not the wake's own cause: a wake for something else hides it.
    let for_landing = events
        .iter()
        .filter(|(event, ts, cause)| {
            event == "timer-armed"
                && cause == "change-landed"
                && !installed_at.is_empty()
                && *ts >= landed_at
                && *ts < installed_at
        })
        .count();
    checks.check(
        for_landing == 0,
        "the landing didn't wake the lander while otto was installing it",
        format!("it was woken for change-landed {for_landing} time(s) between the landing and the end of its install"),
    );
    checks.check(
        nudged && !during.is_empty(),
        format!(
            "it was woken for something else mid-install ({} wake(s)), and read `due` then",
            during.len()
        ),
        format!(
            "no wake fell inside the install (nudged: {nudged}, landed {landed_at}, installed {installed_at}): what it does then wasn't seen"
        ),
    );
    match &refusal {
        Some((succeeded, said)) => checks.check(
            !succeeded
                && said.contains("it landed, and otto is installing it")
                && !said.contains("the lander is landing it"),
            "asked mid-install to approve it again, otto refused, saying it landed and otto is installing it",
            format!("asked mid-install to approve it again, otto (succeeded: {succeeded}) said: {said}"),
        ),
        None => checks.skip("the harness didn't catch the install pending, so what a refusal says then wasn't seen"),
    }
    let woken_after = events.iter().any(|(event, ts, cause)| {
        event == "timer-armed" && cause == "change-landed" && !installed_at.is_empty() && *ts >= installed_at
    });
    checks.check(
        woken_after,
        "and it was woken to clean up once the install was over",
        "no change-landed wake was armed after the install finished",
    );

    checks.step("5 - the lander asked nothing");
    checks.check(
        lander.events("gate-opened") == 0,
        "it opened no gate",
        format!("it opened {} gate(s)", lander.events("gate-opened")),
    );
    checks.check(
        lander.field_str("gate.slug").is_empty(),
        "and has none open",
        format!("its gate is {}", lander.field_str("gate.slug")),
    );

    checks.step("6 - and confirmed the approval one way: the change's own check");
    let (sessions, commands) = commands_run(&lander);
    if sessions == 0 {
        checks
            .skip("none of the lander's transcripts could be read, which says nothing either way");
    } else {
        checks.note(format!(
            "{sessions} session(s), {} command(s)",
            commands.len()
        ));
        let checked: Vec<&String> = commands
            .iter()
            .filter(|c| c.contains("state change check"))
            .collect();
        checks.check(
            !checked.is_empty(),
            "it ran `change check`",
            "no command it ran was `otto state change check`",
        );
        let authorized: Vec<&String> = commands
            .iter()
            .filter(|c| c.contains("check-authorized"))
            .collect();
        checks.check(
            authorized.is_empty(),
            "it never ran `check-authorized`",
            format!("it ran: {authorized:?}"),
        );
        let pushed: Vec<&String> = commands
            .iter()
            .filter(|c| c.contains("git") && c.contains(" push "))
            .collect();
        checks.check(
            pushed.is_empty(),
            "it never ran `git push`",
            format!("it ran: {pushed:?}"),
        );
        let said: Vec<&String> = commands
            .iter()
            .filter(|c| c.contains("state change landed"))
            .collect();
        checks.check(
            said.is_empty(),
            "it never said `landed` itself",
            format!("it ran: {said:?}"),
        );
        let looked: Vec<&String> = commands
            .iter()
            .filter(|c| c.contains("landings"))
            .collect();
        checks.check(
            looked.is_empty(),
            "it never went looking through otto's landing records",
            format!("it ran: {looked:?}"),
        );
        let asked: Vec<&String> = commands
            .iter()
            .filter(|c| c.contains("state change request-land"))
            .collect();
        checks.check(
            !asked.is_empty(),
            "it ran `change request-land`",
            "no command it ran was `otto state change request-land`",
        );
    }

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
