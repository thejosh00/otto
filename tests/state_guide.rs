//! tests/state_guide.rs — `otto state guide`, through the real binary: the topics, each topic's
//! text exactly as the wake harness has it, an unknown topic, and refusals that name a topic to
//! read. No run is needed to read a guide, and nothing is written. No tmux, no model.

mod support;

use std::process::Output;

const TOPICS: &[&str] = &["checking-done", "todo", "skill-files", "outputs", "messages", "changes", "check-scripts"];

fn text(name: &str) -> String {
    std::fs::read_to_string(support::repo_path(&format!("harness/wake/{name}.md"))).unwrap()
}

fn said(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[test]
fn with_no_topic_it_lists_the_seven_one_line_each() {
    let out = support::otto(&["state", "guide"]);
    assert!(out.status.success(), "{}", said(&out));
    let listing = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = listing.lines().collect();
    assert_eq!(lines.len(), 7, "{listing}");
    for (line, topic) in lines.iter().zip(TOPICS) {
        assert!(line.starts_with(&format!("{topic} — ")), "{line}");
    }
}

#[test]
fn each_topic_prints_its_module_exactly() {
    for topic in TOPICS {
        let out = support::otto(&["state", "guide", topic]);
        assert!(out.status.success(), "{topic}: {}", said(&out));
        let want = if *topic == "changes" { text("changes") + &text("changes-repo-locks") } else { text(topic) };
        assert!(String::from_utf8(out.stdout).unwrap() == want, "{topic} is not its module's text");
    }
}

#[test]
fn reading_a_guide_needs_no_run_and_writes_nothing() {
    // A home no other test in this file shares: they make runs in theirs while this one compares.
    let _ = support::own_home();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let before: Vec<_> = walk(&home);
    let out = support::otto_command()
        .env("OTTO_HOME", &home)
        .env_remove("OTTO_RUN_ID")
        .args(["state", "guide", "outputs"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(walk(&home), before);
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            out.push(e.path());
            out.extend(walk(&e.path()));
        }
    }
    out.sort();
    out
}

#[test]
fn an_unknown_topic_exits_non_zero_and_names_the_topics() {
    let out = support::otto(&["state", "guide", "gates"]);
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("\"gates\""), "{err}");
    for topic in TOPICS {
        assert!(err.contains(&format!("\n{topic} — ")), "{topic} named: {err}");
    }
    assert!(out.stdout.is_empty());
}

fn init(name: &str) {
    let out = support::otto(&["state", "init", "--name", name, "--goal", "g"]);
    assert!(out.status.success(), "state init: {}", said(&out));
}

#[test]
fn a_publish_refusal_names_the_outputs_guide() {
    init("pub");
    let out = support::otto(&["state", "publish", "pub", "--key", "k", "--title", "t"]);
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.trim_end().ends_with("\nSee: otto state guide outputs"), "{err}");
}

#[test]
fn a_set_check_refusal_names_the_check_scripts_guide_with_its_exit_code() {
    init("chk");
    let out = support::otto(&["state", "set-check", "chk", "--script", "artifacts/missing.sh"]);
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cannot read"), "the refusal still says what it said: {err}");
    assert!(err.trim_end().ends_with("\nSee: otto state guide check-scripts"), "{err}");
}

#[test]
fn a_refusal_from_a_command_without_a_topic_names_none() {
    init("plain");
    let out = support::otto(&["state", "close-gate", "plain", "--expired"]);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
    assert!(!said(&out).contains("otto state guide"), "{}", said(&out));
}

#[test]
fn no_such_run_names_no_guide() {
    let out = support::otto(&["state", "publish", "nobody", "--key", "k", "--title", "t", "--link", "https://x.example"]);
    assert_eq!(out.status.code(), Some(3), "{}", said(&out));
    assert!(!said(&out).contains("otto state guide"), "{}", said(&out));
}
