//! tests/status.rs — a run's status through the real binary: `otto state publish --status` is the
//! `status` output every time, refuses what a status can't carry, and `otto outputs` shows it ahead
//! of the work, and `otto show` with it. No tmux, no model.

mod support;

use std::path::PathBuf;
use std::process::Output;

struct Scratch {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        let s = Scratch { _dir: dir, root };
        let out = s.otto(&["state", "init", "--name", "eval", "--perpetual", "--period", "1d", "--goal", "g"]);
        assert!(out.status.success(), "state init: {}", said(&out));
        s
    }

    fn otto(&self, args: &[&str]) -> Output {
        support::otto_command()
            .args(args)
            .current_dir(&self.root)
            .env("OTTO_HOME", self.root.join("home"))
            .env_remove("OTTO_RUN_ID")
            .env_remove("OTTO_RUN_DIR")
            .output()
            .unwrap()
    }

    fn write(&self, name: &str, text: &str) -> String {
        let path = self.root.join(name);
        std::fs::write(&path, text).unwrap();
        path.display().to_string()
    }
}

fn said(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[test]
fn the_status_is_published_again_and_again_and_shown_first() {
    let s = Scratch::new();
    let summary = s.write("SUMMARY.md", "# eval\n\nGT2 waits on testbed PR #179.\n");
    let out = s.otto(&["state", "publish", "eval", "--status", "--title", "GT2 waits on PR #179", "--file", &summary]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(said(&out).trim(), "status@1");

    let report = s.write("report.md", "No regression today.\n");
    let out = s.otto(&["state", "publish", "eval", "--key", "2026-11-30-report", "--title", "No regression", "--file", &report]);
    assert!(out.status.success(), "{}", said(&out));

    s.write("SUMMARY.md", "# eval\n\nGT2 passes since PR #179 merged.\n");
    let out = s.otto(&["state", "publish", "eval", "--status", "--title", "GT2 passes", "--file", &summary]);
    assert_eq!(said(&out).trim(), "status@2", "the same output, its next version");

    let listed = said(&s.otto(&["outputs", "eval"]));
    let first = listed.lines().next().unwrap_or_default();
    assert!(first.starts_with("status  GT2 passes  (") && first.ends_with(", v2)"), "the status heads the list: {listed}");
    assert_eq!(listed.matches("GT2 passes").count(), 1, "and isn't listed again with the work: {listed}");
    assert!(listed.contains("2026-11-30-report"), "{listed}");

    let shown = said(&s.otto(&["show", "eval"]));
    let line = shown.lines().find(|l| l.trim_start().starts_with("status ")).unwrap_or_default();
    assert!(line.contains("GT2 passes — as of") && line.contains("`otto outputs") && !line.contains("not updated"), "{shown}");
}

#[test]
fn a_status_takes_no_key_link_draft_about_stage_or_state() {
    let s = Scratch::new();
    let summary = s.write("SUMMARY.md", "Where it stands.\n");
    for extra in [
        &["--key", "summary"][..],
        &["--link", "https://x.example/1"],
        &["--draft", "Hi"],
        &["--about", "https://x.example/1"],
        &["--stage", "Design"],
        &["--state", "waiting"],
    ] {
        let mut args = vec!["state", "publish", "eval", "--status", "--title", "t", "--file", &summary];
        args.extend_from_slice(extra);
        let out = s.otto(&args);
        assert!(!out.status.success(), "{extra:?} was taken: {}", said(&out));
    }
    let out = s.otto(&["state", "publish", "eval", "--title", "t", "--file", &summary]);
    assert!(!out.status.success(), "neither --key nor --status: {}", said(&out));

    let out = s.otto(&["state", "publish", "eval", "--key", "status", "--title", "t", "--file", &summary, "--draft", "Hi"]);
    assert!(said(&out).contains("document about the whole run"), "--key status is the status too: {}", said(&out));
}
