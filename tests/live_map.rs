//! tests/live_map.rs — test/live-map, the map from files a model reads to the live tests for their
//! text, and `test/live.sh --list --changed`, which picks from it (plans/v3.md, 3.5).
//!
//! Not a live test: nothing here builds otto or spends a token. The map is kept honest (every
//! harness file has a line, every test it names exists), and the selection is run for real in a
//! scratch git repository holding copies of test/live.sh and test/live-map, one commit per case.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The map's lines, as (path, tests); "-" comes back as no tests.
fn map() -> Vec<(String, Vec<String>)> {
    let text = std::fs::read_to_string(repo().join("test/live-map")).expect("test/live-map");
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let mut words = l.split_whitespace().map(String::from);
            let path = words.next().unwrap();
            let tests: Vec<String> = words.collect();
            assert!(!tests.is_empty(), "test/live-map: {path} names no tests; say - for none");
            let tests = if tests == ["-"] { vec![] } else { tests };
            (path, tests)
        })
        .collect()
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn every_harness_file_has_a_line() {
    let mapped: Vec<String> = map().into_iter().map(|(p, _)| p).collect();
    let mut files = vec![];
    files_under(&repo().join("harness"), &mut files);
    assert!(files.iter().any(|f| f.ends_with("harness/wake/core.md")), "{files:?}");
    for f in files {
        let rel = f.strip_prefix(repo()).unwrap().to_string_lossy().into_owned();
        assert!(
            mapped.contains(&rel),
            "{rel} has no line in test/live-map: map it to the live tests for its text, or to - for none"
        );
    }
}

#[test]
fn every_line_names_a_file_that_exists_and_tests_that_exist() {
    for (path, tests) in map() {
        assert!(repo().join(&path).is_file(), "test/live-map names {path}, which isn't a file");
        for t in tests {
            assert!(t.starts_with("live_"), "{path}: {t} isn't a live test");
            assert!(repo().join(format!("tests/{t}.rs")).is_file(), "{path}: no tests/{t}.rs");
        }
    }
}

#[test]
fn the_routine_set_names_tests_that_exist() {
    let script = std::fs::read_to_string(repo().join("test/live.sh")).unwrap();
    let line = script.lines().find(|l| l.starts_with("routine=")).expect("routine= in test/live.sh");
    for t in line.trim_start_matches("routine=").trim_matches('"').split_whitespace() {
        assert!(repo().join(format!("tests/{t}.rs")).is_file(), "routine set: no tests/{t}.rs");
    }
}

/// A scratch repository with live.sh, live-map and every file the map names, committed.
struct Scratch {
    dir: tempfile::TempDir,
}

impl Scratch {
    fn new() -> Scratch {
        let dir = tempfile::tempdir().unwrap();
        let s = Scratch { dir };
        s.git(&["init", "-q", "-b", "main"]);
        s.git(&["config", "user.email", "t@example.com"]);
        s.git(&["config", "user.name", "t"]);
        for f in ["test/live.sh", "test/live-map"] {
            s.write(f, &std::fs::read_to_string(repo().join(f)).unwrap());
        }
        for (path, _) in map() {
            s.write(&path, "text\n");
        }
        s.write("workflows/land-flow.md", "flow\n");
        s.write("src/main.rs", "fn main() {}\n");
        s.commit("base");
        s
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.dir.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn git(&self, args: &[&str]) {
        let out = Command::new("git").args(args).current_dir(self.dir.path()).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn commit(&self, msg: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", msg]);
    }

    /// Change these files in one commit, then list what that commit selects.
    fn touch(&self, files: &[&str]) -> (String, bool) {
        for f in files {
            self.write(f, "changed\n");
        }
        self.commit("change");
        self.live(&["--list", "--changed=HEAD^!"])
    }

    fn live(&self, args: &[&str]) -> (String, bool) {
        let out = Command::new("sh")
            .arg("test/live.sh")
            .args(args)
            .current_dir(self.dir.path())
            .env_remove("OTTO_LIVE_HARNESS")
            .output()
            .unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        (said, out.status.success())
    }
}

fn would_run(said: &str) -> Vec<&str> {
    said.lines()
        .find_map(|l| l.strip_prefix("would run: "))
        .unwrap_or_else(|| panic!("no 'would run' line:\n{said}"))
        .split_whitespace()
        .collect()
}

fn routine() -> Vec<String> {
    let script = std::fs::read_to_string(repo().join("test/live.sh")).unwrap();
    let line = script.lines().find(|l| l.starts_with("routine=")).unwrap();
    line.trim_start_matches("routine=").trim_matches('"').split_whitespace().map(String::from).collect()
}

#[test]
fn a_changed_module_selects_its_tests() {
    let s = Scratch::new();
    let (said, ok) = s.touch(&["harness/wake/outputs.md"]);
    assert!(ok, "{said}");
    assert_eq!(would_run(&said), ["live_outputs", "live_summary_added", "live_guide_auto", "live_status"], "{said}");
    assert!(said.contains("harness/wake/outputs.md: live_outputs"), "{said}");

    let (said, ok) = s.touch(&["harness/wake/messages.md"]);
    assert!(ok, "{said}");
    assert_eq!(would_run(&said), ["live_message"], "{said}");
}

#[test]
fn a_changed_core_selects_the_cores_tests() {
    let s = Scratch::new();
    let (said, ok) = s.touch(&["harness/wake/core.md"]);
    assert!(ok, "{said}");
    let core = would_run(&said);
    for t in ["live_gate", "live_note", "live_background", "live_feedback"] {
        assert!(core.contains(&t), "{t} not selected for core.md:\n{said}");
    }
    assert!(!core.contains(&"live_outputs"), "{said}");
}

#[test]
fn a_file_a_model_reads_that_the_map_cant_place_runs_the_routine_set_and_says_so() {
    let s = Scratch::new();
    let (said, ok) = s.touch(&["workflows/land-flow.md"]);
    assert!(ok, "{said}");
    assert!(said.contains("workflows/land-flow.md: not in test/live-map, so the whole routine set"), "{said}");
    let mut picked: Vec<String> = would_run(&said).into_iter().map(String::from).collect();
    let mut all = routine();
    picked.sort();
    all.sort();
    assert_eq!(picked, all, "{said}");

    let (said, _) = s.touch(&["harness/wake/new-module.md"]);
    assert!(said.contains("harness/wake/new-module.md: not in test/live-map"), "{said}");
    assert_eq!(would_run(&said).len(), routine().len(), "{said}");
}

#[test]
fn a_change_touching_no_harness_file_selects_nothing_and_says_so() {
    let s = Scratch::new();
    let (said, ok) = s.touch(&["src/main.rs"]);
    assert!(ok, "{said}");
    assert!(said.contains("nothing selected"), "{said}");
    assert!(!said.contains("would run"), "{said}");
}

#[test]
fn a_file_mapped_to_none_says_it_has_no_live_test() {
    let s = Scratch::new();
    let (said, ok) = s.touch(&["harness/wake/skill-files.md"]);
    assert!(ok, "{said}");
    assert!(said.contains("harness/wake/skill-files.md: no live test covers it yet"), "{said}");
    assert!(said.contains("nothing selected"), "{said}");
}

#[test]
fn by_default_it_reads_the_branch_since_origin_main_uncommitted_too() {
    let s = Scratch::new();
    s.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    s.git(&["checkout", "-q", "-b", "work"]);
    s.write("harness/wake/todo.md", "committed\n");
    s.commit("todo");
    s.write("harness/wake/checking-done.md", "uncommitted\n");
    let (said, ok) = s.live(&["--list", "--changed"]);
    assert!(ok, "{said}");
    assert_eq!(would_run(&said), ["live_verify", "live_todo"], "{said}");
}

#[test]
fn listing_without_changed_is_the_routine_set_or_the_names_given() {
    let s = Scratch::new();
    let (said, ok) = s.live(&["--list"]);
    assert!(ok, "{said}");
    assert_eq!(would_run(&said), routine(), "{said}");
    let (said, _) = s.live(&["--list", "live_gate", "live_todo"]);
    assert_eq!(would_run(&said), ["live_gate", "live_todo"], "{said}");
    let (said, _) = s.touch(&["harness/wake/messages.md"]);
    assert_eq!(would_run(&said), ["live_message"], "{said}");
    let (said, _) = s.live(&["--list", "--changed=HEAD^!", "live_gate"]);
    assert_eq!(would_run(&said), ["live_message", "live_gate"], "{said}");
}
