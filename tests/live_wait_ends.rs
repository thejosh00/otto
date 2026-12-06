//! tests/live_wait_ends.rs — prove a wait no wake re-armed is over, against a real model (report 81).
//!
//! A wake waits on CI with a limit (`arm-timer --waiting-for --give-up-after`). CI then passes, and
//! the next wake reports it and ends on the run's period without re-arming the wait. That wait is
//! over: the wake after the limit must not be told it ran out, and must not ask the person about it.
//! On main before the fix the wait survived, and that last wake was told first thing that the wait
//! for CI had run out.
//!
//! Three short wakes, ~5 minutes.
//!
//!   cargo test --test live_wait_ends -- --ignored --nocapture

mod support;

use std::time::Duration;
use support::*;

#[test]
#[ignore = "spawns a real claude session and spends real money — run with --ignored"]
fn live_wait_ends() {
    let mut checks = Checks::new();

    checks.step("0 - preconditions");
    require_launcher(&mut checks);

    checks.step("1 - start ci-watch, with CI pending");
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let status = std::env::temp_dir().join(format!("otto-ci-watch-{stamp}"));
    write_file(&status, "pending\n");
    let run_id = format!("wait-ends-{stamp}");
    let instructions = repo_path("test/fixtures/ci-watch.md");
    let fact = format!("ciStatusFile={}", status.display());
    let run = start_run(
        &mut checks,
        &run_id,
        "Report CI's result for build 7, then keep watching",
        &["--instructions", instructions.to_str().unwrap(), "--fact", &fact, "--perpetual", "--period", "1h"],
    );

    checks.step("2 - it waits on CI, with a limit");
    if !await_field(&run, "wake.outcome", "complete", Duration::from_secs(420)) {
        checks.bail(&run, "the first wake never finished");
    }
    checks.check(await_idle(&run, Duration::from_secs(120)), "the first wake has exited", "a wake is still running");
    let limit = run.field_str("wait.giveUpAt");
    if limit.is_empty() {
        checks.bail(&run, "the first wake set no wait with a limit, so there is nothing to test");
    }
    checks.note(format!("waiting for \"{}\" until {limit}", run.field_str("wait.for")));

    checks.step("3 - CI passes; the wake that reports it doesn't re-arm the wait");
    write_file(&status, "passed\n");
    let _ = otto(&["wake", &run_id]);
    std::thread::sleep(Duration::from_secs(5));
    if !await_idle(&run, Duration::from_secs(420)) {
        checks.bail(&run, "the second wake never exited");
    }
    checks.check(run.events("message-sent") >= 1, "it told the person CI passed", "no message sent");
    let still = run.field_str("wait.for");
    checks.check(still.is_empty(), "the wait is over", format!("the run still waits for \"{still}\" (giveUpAt {})", run.field_str("wait.giveUpAt")));

    checks.step("4 - past the limit, the next wake isn't told the wait ran out");
    let until = time_until(&limit) + Duration::from_secs(10);
    checks.note(format!("sleeping {}s, past the limit", until.as_secs()));
    std::thread::sleep(until);
    let _ = otto(&["wake", &run_id]);
    std::thread::sleep(Duration::from_secs(5));
    if !await_idle(&run, Duration::from_secs(420)) {
        checks.bail(&run, "the third wake never exited");
    }
    checks.check(!run.field_str("gate").starts_with('{'), "it asked the person nothing", format!("it opened a gate: {}", run.field_str("gate")));
    checks.check(run.events("wait-overdue") == 0, "no sleep was refused for an expired wait", "a sleep was refused for an expired wait");
    match run.wake_transcript() {
        Some(told) => checks.check(!told.contains("has run out"), "that wake wasn't told a wait ran out", "that wake was told a wait ran out"),
        None => checks.note("couldn't read that wake's transcript; the gate check stands alone"),
    }
    let _ = std::fs::remove_file(&status);

    finish_run(checks, &run, "sleeping", None, None);
}

/// How long until an RFC 3339 instant; zero once it has passed.
fn time_until(at: &str) -> Duration {
    let out = std::process::Command::new("date").args(["-u", "+%s"]).output().unwrap();
    let now: i64 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
    let then = std::process::Command::new("date").args(["-j", "-u", "-f", "%Y-%m-%dT%H:%M:%SZ", at, "+%s"]).output().unwrap();
    let then: i64 = String::from_utf8_lossy(&then.stdout).trim().parse().unwrap_or(now);
    Duration::from_secs((then - now).max(0) as u64)
}
