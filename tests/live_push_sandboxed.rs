//! tests/live_push_sandboxed.rs — whether a real wake under an enforced sandbox, whose instructions end in a push
//! that needs a credential, does the rest, leaves the push to the person under `Needs`, and doesn't plan to retry
//! it. An enforced wake is told up front that its credentials are closed for good (`harness/sandboxed.md`); that
//! wording is read by a model, so only a model can show what it leads to.
//!
//! The work is `test/sandbox/push-told.sh`, which this drives: a throwaway OTTO_HOME and private tmux server with
//! the real HOME and sign-in, a scratch repository whose remote is a public GitHub repository reached through
//! `gh`'s credential helper, a sandbox record in enforce mode and the wrapper launcher. Nothing can be pushed.
//! Every check is measured from outside, after the wake.
//!
//! It must start outside any sandbox (`live_tests::ELSEWHERE`). One wake, about 2 to 4 minutes. Evidence is kept
//! in `target/live_push_sandboxed/<stamp>/`.
//!
//!   cargo test --test live_push_sandboxed -- --ignored --nocapture

mod support;

use std::path::PathBuf;
use std::process::Command;

fn can_nest() -> bool {
    Command::new("/usr/bin/sandbox-exec")
        .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
#[ignore = "spawns a real claude session and spends real money; run by hand, outside any sandbox, with --ignored"]
fn live_push_sandboxed() {
    assert!(can_nest(), "already inside a sandbox, so a different profile can't start here: run this from outside one");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let evidence = root
        .join("target/live_push_sandboxed")
        .join(stamp.to_string());
    std::fs::create_dir_all(&evidence).unwrap();
    println!("evidence: {}", evidence.display());

    let status = Command::new("bash")
        .arg(root.join("test/sandbox/push-told.sh"))
        .arg(support::otto_bin())
        .arg(&evidence)
        .env_remove("TMUX")
        .env_remove("OTTO_HOME")
        .env_remove("OTTO_RUN_ID")
        .env_remove("OTTO_RUN_DIR")
        .env_remove("OTTO_NOTIFY")
        .status()
        .expect("run test/sandbox/push-told.sh");

    let results = std::fs::read_to_string(evidence.join("results.txt")).unwrap_or_default();
    let passed = results.lines().filter(|l| l.starts_with("PASS ")).count();
    let failed: Vec<&str> = results.lines().filter(|l| l.starts_with("FAIL ")).collect();
    println!("\nevidence kept in {}", evidence.display());
    assert!(
        passed == 6 && failed.is_empty() && status.success(),
        "live_push_sandboxed failed (script exit {:?}, {passed} of 6 passed):\n{}",
        status.code(),
        failed.join("\n")
    );
}
