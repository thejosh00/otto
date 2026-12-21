//! tests/contract_off.rs — a test's `otto poke` never starts the claude contract.
//!
//! In a fresh home poke has no record for the installed claude, so it reads `claude --version` from
//! `PATH` and starts `otto contract run --background` on it: live sessions on the real claude, and
//! check d reads the person's Keychain sign-in. `tests/support` turns that off (`OTTO_CONTRACT=off`)
//! for everything a test runs, so here poke runs with a recording `claude` first on `PATH`, through
//! support and nothing else, and must not call it at all.
//!
//! Safe when it fails: a contract run that does start asks the stand-in for its version before it
//! does anything else, and the stand-in kills it there, before any check and before any token is read.

mod support;

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

/// Records each call's arguments and never reads fd 3. Poke's own version read is answered. Any other
/// call can only come from a contract run that poke started, so the stand-in finds it among its
/// parents (otto executes `claude` itself, so it is the first) and kills it.
const STAND_IN: &str = r#"#!/bin/sh
calls='__CALLS__'
before=$(grep -c '^call:' "$calls" 2>/dev/null)
echo "call: $*" >> "$calls"
pid=$PPID
for level in 1 2 3; do
  command=$(ps -o command= -p "$pid" 2>/dev/null)
  case "$command" in
    *" contract run --background") kill -9 "$pid"; echo "stopped: $command" >> "$calls"; exit 1 ;;
  esac
  pid=$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ')
  [ -n "$pid" ] && [ "$pid" -gt 1 ] || break
done
if [ "${before:-0}" -eq 0 ] && [ "$1" = "--version" ]; then echo "9.9.9 (Claude Code)"; exit 0; fi
echo "COULD NOT STOP IT" >> "$calls"
exit 1
"#;

#[test]
fn a_tests_poke_never_starts_the_claude_contract() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().canonicalize().unwrap();
    let calls = root.join("calls");
    let fake = root.join("bin/claude");
    std::fs::create_dir_all(fake.parent().unwrap()).unwrap();
    std::fs::write(&fake, STAND_IN.replace("__CALLS__", &calls.display().to_string())).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", fake.parent().unwrap().display(), std::env::var("PATH").unwrap_or_default());

    // A stand-in for the model too, so nothing here can reach the real one.
    let home = support::own_home();
    assert!(home.starts_with(std::env::temp_dir().canonicalize().unwrap()), "not a scratch home: {}", home.display());
    let config = home.join("config.json");
    let mut settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    settings["launchers"] = serde_json::json!([{"name": "claude", "command": "/usr/bin/true"}]);
    std::fs::write(&config, settings.to_string()).unwrap();
    assert!(!home.join("contract.json").exists(), "a fresh home has no contract record");

    // Through support and nothing else. The same from a wake as from a terminal: a contract run is
    // refused from a wake by these three, so with them a poke that starts one would pass unseen.
    let out = support::otto_command()
        .args(["poke", "--verbose", "--grace", "0"])
        .env("PATH", &path)
        .env_remove("OTTO_RUN_ID")
        .env_remove("OTTO_STATE")
        .env_remove("OTTO_CHAT")
        .output()
        .unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));

    // If it was called, a contract run may be on its way: keep the stand-in where it is (were it
    // gone, the run would find the real claude next on PATH) and wait for the stand-in to stop it.
    if calls.exists() {
        let kept = scratch.keep();
        let deadline = Instant::now() + Duration::from_secs(20);
        let log = loop {
            let log = std::fs::read_to_string(&calls).unwrap_or_default();
            if log.contains("stopped: ") || log.contains("COULD NOT STOP IT") || Instant::now() >= deadline {
                break log;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        panic!(
            "a test's poke ran the claude on PATH for the claude contract (stand-in kept in {}):\n{log}\npoke said:\n{said}\ncontract.json: {}",
            kept.display(),
            std::fs::read_to_string(home.join("contract.json")).unwrap_or_else(|_| "(none)".to_string())
        );
    }
    assert!(out.status.success(), "otto poke: {said}");
    assert!(!said.lines().any(|l| l.contains("contract:") || l.contains("claude contract")), "poke said something about the contract: {said}");
    assert!(!home.join("contract.json").exists(), "poke wrote contract.json: {}", std::fs::read_to_string(home.join("contract.json")).unwrap_or_default());
}
