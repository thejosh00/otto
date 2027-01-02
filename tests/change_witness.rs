//! tests/change_witness.rs — a witness's report on a change, through the real binary: who may file
//! one and name whose are shown, how it reads beside the author's words, and that it decides nothing.
//! No tmux, no model.

mod support;

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FINDING: &str = "The retry limit can be removed and every test still passes.";

struct Scratch {
    _dir: tempfile::TempDir,
    root: PathBuf,
    author: String,
    witness: String,
    other: String,
}

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(repo).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn said(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

impl Scratch {
    /// An author with one change in review, a lander, and two runs that could be the witness.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("shown")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(&repo, &["checkout", "-q", "-b", "fix"]);
        std::fs::write(root.join("summary.md"), "The author says it retries.\n").unwrap();
        std::fs::write(root.join("report.md"), format!("{FINDING}\n\nNot checked: screens.\n")).unwrap();
        std::fs::write(root.join("shown/faults.txt"), "1 fault survived\n").unwrap();
        let mut s = Scratch { _dir: dir, root, author: String::new(), witness: String::new(), other: String::new() };
        s.ok(&["config", "project", repo.to_str().unwrap(), "--process", "direct"]);
        s.author = s.run("author");
        s.witness = s.run("witness");
        s.other = s.run("other");
        let lander = s.run("lander");
        s.ok(&["config", "lander", &lander]);
        s.submit("one");
        s
    }

    fn otto_as(&self, env: &[(&str, &str)], args: &[&str]) -> Output {
        support::otto_command()
            .args(args)
            .current_dir(&self.root)
            .env("OTTO_HOME", self.root.join("home"))
            .env_remove("OTTO_RUN_ID")
            .env_remove("OTTO_RUN_DIR")
            .env_remove("OTTO_CHAT")
            .envs(env.iter().copied())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.otto_as(&[], args);
        assert!(out.status.success(), "otto {args:?}: {}", said(&out));
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn refused(&self, args: &[&str], code: i32) -> String {
        let out = self.otto_as(&[], args);
        assert_eq!(out.status.code(), Some(code), "otto {args:?}: {}", said(&out));
        String::from_utf8_lossy(&out.stderr).to_string()
    }

    fn run(&self, name: &str) -> String {
        let repo = self.root.join("repo");
        let repo = repo.to_str().unwrap();
        self.ok(&["state", "init", "--name", name, "--perpetual", "--period", "1h", "--goal", "g", "--repo", repo, "--workdir", repo]);
        let list: Value = serde_json::from_str(&self.ok(&["state", "list", "--json"])).unwrap();
        list.as_array().unwrap().iter().find(|r| r["name"] == name).unwrap()["id"].as_str().unwrap().to_string()
    }

    /// The change's next version.
    fn submit(&self, what: &str) {
        let repo = self.root.join("repo");
        git(&repo, &["checkout", "-q", "fix"]);
        std::fs::write(repo.join("f"), what).unwrap();
        git(&repo, &["add", "f"]);
        git(&repo, &["commit", "-q", "-m", what]);
        git(&repo, &["checkout", "-q", "main"]);
        let summary = self.root.join("summary.md");
        self.ok(&[
            "state", "change", "submit", &self.author, "--repo", repo.to_str().unwrap(), "--branch", "fix", "--base", "main", "--title", "Retry", "--summary-file",
            summary.to_str().unwrap(), "--no-evidence", "the author has none",
        ]);
    }

    fn change(&self, version: u32) -> String {
        format!("{}/1@v{version}", self.author)
    }

    fn file<'a>(&self, run: &'a str, on: &'a str) -> Vec<&'a str> {
        vec!["state", "change", "witness", run, on, "--file", "report.md", "--evidence", "shown"]
    }

    fn show(&self, more: &[&str]) -> String {
        let change = format!("{}/1", self.author);
        let mut args = vec!["changes", "show", &change];
        args.extend_from_slice(more);
        self.ok(&args)
    }

    fn run_dir(&self, id: &str) -> PathBuf {
        self.root.join("home/runs").join(id)
    }

    /// Every file under `dir` and what it holds.
    fn on_disk(&self, dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut dirs = vec![dir.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    dirs.push(p);
                } else {
                    out.insert(p.clone(), std::fs::read(&p).unwrap());
                }
            }
        }
        out
    }
}

#[test]
fn a_report_shows_as_the_witnesss_and_apart_from_the_authors_words() {
    let s = Scratch::new();
    s.ok(&["changes", "witness", "witness"]);
    let filed = s.ok(&s.file(&s.witness, &s.change(1)));
    assert!(filed.contains("filed on") && filed.contains("@v1"), "{filed}");
    let kept = s.run_dir(&s.witness).join("witness").join(format!("{}-1", s.author)).join("v1");
    assert!(kept.join("report.md").is_file() && kept.join("evidence/faults.txt").is_file(), "kept with the run that filed it");

    let shown = s.show(&[]);
    let (before, rest) = shown.split_once("─── from the witness").unwrap_or_else(|| panic!("no witness section: {shown}"));
    let (section, after) = rest.split_once("─── end of the witness's report ───").unwrap_or_else(|| panic!("the section doesn't end: {shown}"));
    assert!(section.lines().next().unwrap().contains("not the author"), "{section}");
    assert!(section.contains(FINDING) && section.contains("faults.txt"), "{section}");
    assert!(before.contains("The author says it retries.") && before.contains("the author has none"), "{before}");
    assert!(!section.contains("The author says") && !before.contains(FINDING) && !after.contains(FINDING), "{shown}");

    let json: Value = serde_json::from_str(&s.show(&["--json"])).unwrap();
    assert_eq!((json["witness"]["version"].as_u64(), json["witness"]["by"]["id"].as_str()), (Some(1), Some(s.witness.as_str())));
    assert_eq!(json["witness"]["evidence"][0]["text"], "1 fault survived\n");
    assert_eq!(json["evidence"].as_array().map(Vec::len), Some(0), "the author's evidence is still only the author's");
}

#[test]
fn a_report_from_a_run_nobody_named_does_not_show() {
    let s = Scratch::new();
    s.ok(&s.file(&s.other, &s.change(1)));
    let hidden = |when: &str| {
        let shown = s.show(&[]);
        assert!(!shown.contains(FINDING) && !shown.contains("from the witness"), "{when}: {shown}");
        assert!(serde_json::from_str::<Value>(&s.show(&["--json"])).unwrap().get("witness").is_none(), "{when}");
    };
    hidden("nobody named");
    s.ok(&["changes", "witness", "witness"]);
    hidden("another run named");
    s.ok(&["changes", "witness", "other"]);
    assert!(s.show(&[]).contains(FINDING), "the same report shows once its run is named");
    s.ok(&["changes", "witness", "--clear"]);
    hidden("cleared");
}

#[test]
fn filing_changes_nothing_and_approving_afterwards_holds() {
    let s = Scratch::new();
    s.ok(&["changes", "witness", "witness"]);
    let author = s.run_dir(&s.author);
    let (before, state) = (s.on_disk(&author), s.ok(&["changes", "--json"]));
    assert!(before.contains_key(&author.join("changes/index.json")));
    s.ok(&s.file(&s.witness, &s.change(1)));
    assert!(s.on_disk(&author) == before, "the author's run is byte for byte as it was, index.json included");
    let moves = |text: &str| {
        let v: Value = serde_json::from_str(text).unwrap();
        (v["changes"][0]["state"].clone(), v["changes"][0]["move"].clone(), v["yours"].clone())
    };
    assert_eq!(moves(&state), (Value::from("review"), Value::from("you"), Value::from(1)));
    assert_eq!(moves(&s.ok(&["changes", "--json"])), moves(&state));

    s.ok(&["changes", "approve", &s.change(1), "--no-wake"]);
    let record = s.root.join("home/approvals").join(&s.author).join("1.json");
    let approved = (std::fs::read(&record).unwrap(), s.on_disk(&author));
    let due = s.ok(&["changes", "--due"]);
    assert_eq!(serde_json::from_str::<Value>(&due).unwrap().as_array().map(Vec::len), Some(1), "{due}");

    // And a report that comes after the approval leaves it alone too.
    s.ok(&s.file(&s.other, &s.change(1)));
    assert!((std::fs::read(&record).unwrap(), s.on_disk(&author)) == approved);
    assert_eq!(s.ok(&["changes", "--due"]), due);
}

#[test]
fn a_wake_cannot_name_a_witness_or_clear_one() {
    let s = Scratch::new();
    let named = s.root.join("home/changes-witness");
    for marked in ["OTTO_RUN_ID", "OTTO_CHAT"] {
        let env = [(marked, s.witness.as_str())];
        for args in [&["changes", "witness", "witness"][..], &["changes", "witness", "--clear"]] {
            let refused = s.otto_as(&env, args);
            assert_eq!(refused.status.code(), Some(1), "{marked} {args:?}");
            assert!(said(&refused).contains("a person's to say"), "{}", said(&refused));
        }
        assert!(!named.exists());
        let seen = s.otto_as(&env, &["changes", "witness"]);
        assert!(seen.status.success() && said(&seen).contains("no run is the witness"), "{}", said(&seen));
    }
    s.ok(&["changes", "witness", "witness"]);
    assert_eq!(std::fs::read_to_string(&named).unwrap().trim(), s.witness);
    let cleared = s.otto_as(&[("OTTO_RUN_ID", &s.witness)], &["changes", "witness", "--clear"]);
    assert_eq!(cleared.status.code(), Some(1));
    assert_eq!(std::fs::read_to_string(&named).unwrap().trim(), s.witness);
}

#[test]
fn a_change_or_version_that_does_not_exist_is_refused() {
    let s = Scratch::new();
    let (no_change, no_version, unsaid) = (format!("{}/9@v1", s.author), s.change(7), format!("{}/1", s.author));
    assert!(s.refused(&s.file(&s.witness, &no_change), 3).contains("no change 9"));
    assert!(s.refused(&s.file(&s.witness, &no_version), 3).contains("no version 7"));
    assert!(s.refused(&s.file(&s.witness, &unsaid), 1).contains("which version"));
    assert!(!s.run_dir(&s.witness).join("witness").exists(), "nothing was written");
}

/// A wake files under its own run only, and a second report doesn't replace what may have been read.
#[test]
fn a_report_is_filed_once_and_only_by_its_own_run() {
    let s = Scratch::new();
    let on = s.change(1);
    let posing = s.otto_as(&[("OTTO_RUN_ID", &s.other)], &s.file(&s.witness, &on));
    assert_eq!(posing.status.code(), Some(2), "{}", said(&posing));
    assert!(!s.run_dir(&s.witness).join("witness").exists());
    let own = s.otto_as(&[("OTTO_RUN_ID", &s.witness)], &s.file(&s.witness, &on));
    assert!(own.status.success(), "{}", said(&own));
    let kept = s.on_disk(&s.run_dir(&s.witness).join("witness"));
    std::fs::write(s.root.join("report.md"), "All good after all.\n").unwrap();
    s.refused(&s.file(&s.witness, &on), 2);
    assert!(s.on_disk(&s.run_dir(&s.witness).join("witness")) == kept);
}

#[test]
fn a_later_version_shows_the_last_report_and_says_which_version_it_was_on() {
    let s = Scratch::new();
    s.ok(&["changes", "witness", "witness"]);
    s.ok(&s.file(&s.witness, &s.change(1)));
    assert!(!s.show(&[]).contains("an earlier version"));
    s.submit("two");
    let shown = s.show(&[]);
    assert!(shown.contains("on v1, an earlier version than this one") && shown.contains(FINDING), "{shown}");
    std::fs::write(s.root.join("report.md"), "Nothing found on the second.\n").unwrap();
    s.ok(&s.file(&s.witness, &s.change(2)));
    let shown = s.show(&[]);
    assert!(shown.contains("Nothing found on the second.") && !shown.contains(FINDING) && !shown.contains("an earlier version"), "{shown}");
    assert!(s.show(&["--version", "1"]).contains(FINDING), "the first is still there on its own version");
}

/// The named witness's wake can write its run directory itself: a link there isn't followed out.
#[test]
fn a_link_in_the_witnesss_files_is_not_followed() {
    let s = Scratch::new();
    s.ok(&["changes", "witness", "witness"]);
    s.ok(&s.file(&s.witness, &s.change(1)));
    let v1 = s.run_dir(&s.witness).join("witness").join(format!("{}-1", s.author)).join("v1");
    std::fs::write(s.root.join("private.txt"), "a secret\n").unwrap();
    std::os::unix::fs::symlink(s.root.join("private.txt"), v1.join("evidence/more.txt")).unwrap();
    let shown = s.show(&[]);
    assert!(shown.contains(FINDING) && shown.contains("not all of it can be shown"), "{shown}");
    assert!(!s.show(&["--json"]).contains("a secret"));
    std::fs::remove_file(v1.join("report.md")).unwrap();
    std::os::unix::fs::symlink(s.root.join("private.txt"), v1.join("report.md")).unwrap();
    let shown = s.show(&[]);
    assert!(shown.contains("not all of it can be shown") && !shown.contains("a secret"), "{shown}");
}
