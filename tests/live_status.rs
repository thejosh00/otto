//! tests/live_status.rs — prove a wake that keeps a status document publishes it as the run's
//! status, and publishes it again when it changes, against a real model.
//!
//! What `cargo test` cannot reach: whether the wake harness's Outputs module ("Where the work stands
//! is the status") leads a wake whose instructions only say "keep SUMMARY.md true" to publish it
//! with `--status` — not under a key of its own, not a dated report — from the first wake, though
//! nothing in it is new yet, while leaving `SUMMARY.md` where the team reads it; and, after a note
//! changes the facts, to publish the next version of the same status rather than letting it go stale.
//!
//! Two wakes, ~4 minutes.
//!
//!   cargo test --test live_status -- --ignored --nocapture

mod support;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;
use support::*;

fn folder(run_id: &str) -> PathBuf {
    let dir = repo_path(&format!("target/live-status/{run_id}"));
    std::fs::create_dir_all(&dir).unwrap();
    write_file(
        &dir.join("SUMMARY.md"),
        "# Bakery order\n\n## Status\nWaiting on the vendor's quote for 200 croissants.\n\n## Next\n- Get the quote\n- Ask Sam to approve it\n",
    );
    dir
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn status(run: &Run) -> Value {
    let index: Value = serde_json::from_str(&read(&run.dir.join("outputs/index.json"))).unwrap_or(Value::Null);
    index["outputs"].as_array().into_iter().flatten().find(|o| o["key"] == "status").cloned().unwrap_or(Value::Null)
}

fn latest_text(run: &Run, status: &Value) -> String {
    let file = status["versions"].as_array().and_then(|v| v.last()).and_then(|v| v["file"].as_str()).unwrap_or("");
    read(&run.dir.join(file))
}

fn wake(checks: &mut Checks, run: &Run) {
    let woke = otto(&["wake", &run.id]);
    checks.check(woke.status.success(), "the wake ran", format!("otto wake: {}", String::from_utf8_lossy(&woke.stderr)));
    checks.check(await_idle(run, Duration::from_secs(600)), "the wake has exited", "a wake is still running");
}

#[test]
#[ignore = "spawns a real claude session and spends real money — run with --ignored"]
fn live_status() {
    let mut checks = Checks::new();

    checks.step("0 - preconditions");
    require_launcher(&mut checks);

    checks.step("1 - a run that keeps SUMMARY.md publishes it as its status");
    let run_id = format!("status-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
    let dir = folder(&run_id);
    let instructions = repo_path("test/fixtures/status-flow.md");
    let out = otto(&[
        "state", "init", "--id", &run_id, "--goal", "Keep the bakery order's SUMMARY.md true", "--instructions",
        instructions.to_str().unwrap(), "--perpetual", "--period", "1d", "--detach", "none", "--workdir",
        dir.to_str().unwrap(),
    ]);
    if !out.status.success() {
        panic!("otto state init failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let run = Run::new(&run_id);
    wake(&mut checks, &run);
    let first = status(&run);
    let title = first["title"].as_str().unwrap_or("").to_string();
    println!("status v1, \"{title}\":\n{}", latest_text(&run, &first));
    checks.check(!first.is_null(), "it published a status", "there is no `status` output");
    checks.check(
        !title.trim().is_empty() && !title.trim().eq_ignore_ascii_case("status"),
        format!("its title says the state: {title}"),
        format!("its title doesn't say the state: {title:?}"),
    );
    checks.check(latest_text(&run, &first).contains("croissants"), "the status is SUMMARY.md", "the status doesn't say what SUMMARY.md does");
    checks.check(dir.join("SUMMARY.md").is_file(), "SUMMARY.md is still in the folder", "SUMMARY.md is gone from the folder");

    checks.step("2 - told the facts moved, it rewrites SUMMARY.md and publishes the status again");
    let noted = otto(&["note", &run_id, "The vendor quoted £420 and Sam approved it. The order is placed; delivery is Friday."]);
    checks.check(noted.status.success(), "the note is left", format!("otto note: {}", String::from_utf8_lossy(&noted.stderr)));
    wake(&mut checks, &run);
    let summary = read(&dir.join("SUMMARY.md"));
    let second = status(&run);
    let n = second["versions"].as_array().map_or(0, Vec::len);
    println!("SUMMARY.md:\n{summary}\nstatus v{n}:\n{}", latest_text(&run, &second));
    checks.check(summary.contains("420"), "SUMMARY.md has the quote", "SUMMARY.md doesn't have the quote");
    checks.check(n >= 2, format!("the status has {n} versions"), "the status wasn't published again");
    checks.check(latest_text(&run, &second).contains("420"), "its latest version is the new SUMMARY.md", "the latest status doesn't have the quote");
    checks.check(run.events("status-not-updated") == 0, "no wake was flagged for leaving it", "a wake was flagged status-not-updated");
    let others = read(&run.dir.join("outputs/index.json"));
    let keys = serde_json::from_str::<Value>(&others).ok().and_then(|i| i["outputs"].as_array().cloned()).unwrap_or_default();
    if keys.len() > 1 {
        checks.note(format!("it also published: {:?}", keys.iter().filter_map(|o| o["key"].as_str()).collect::<Vec<_>>()));
    }
    if read(&run.handoff_path()).contains("croissants") {
        checks.note("the handoff repeats the status's text");
    }

    let keep_folder = checks.fail_count() > 0;
    finish_run(checks, &run, "sleeping", None, None);
    if !keep_folder {
        let _ = std::fs::remove_dir_all(&dir);
    }
}
