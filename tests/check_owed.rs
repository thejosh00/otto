//! tests/check_owed.rs — a wake a check called for is owed until it starts, through the real binary:
//! two due runs whose check scripts fail the first time they are asked and say "nothing new" after,
//! and a real `otto poke --max-starts 1`, which can start only one of the two wakes that calls for.
//! The next pass starts the other, for the reason the check gave, without asking its script again.
//! Every run is `--detach none`, so nothing needs tmux, and a stub stands in for the model.

mod support;

use serde_json::Value;
use std::path::PathBuf;
use std::process::Output;
use std::time::{Duration, Instant};

struct Scratch {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let stub = root.join("stub");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nprintf '# h\\n## Goal\\ng\\n## Where this is\\nHere.\\n## Decided\\nn\\n## This wake did\\nn\\n## Next wake must\\nn\\n## Needs\\nnothing\\n## Don'\"'\"'t re-derive\\nn\\n' | '{}' state handoff \"$OTTO_RUN_ID\" --stdin >/dev/null\n",
                support::OTTO,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // Named `claude` too, so nothing here can ever reach the real one.
        std::fs::write(
            home.join("config.json"),
            serde_json::json!({"launchers": [{"name": "claude", "command": stub.display().to_string()}]}).to_string(),
        )
        .unwrap();
        // A stand-in for claude's Keychain item, as tests/contract.rs has: only with one is
        // `OTTO_CONTRACT_CLAUDE` honoured, and without that a real `otto poke` reads the real
        // claude's version and starts `otto contract run` on it.
        std::fs::write(root.join("keychain.json"), r#"{"claudeAiOauth":{"accessToken":"tok","expiresAt":4102444800000}}"#).unwrap();
        Scratch { _dir: dir, root }
    }

    fn otto(&self, args: &[&str]) -> Output {
        support::otto_command()
            .args(args)
            .current_dir(&self.root)
            .env("OTTO_HOME", self.root.join("home"))
            .env("TMUX_TMPDIR", &self.root)
            .env("OTTO_BIN", support::OTTO)
            .env("OTTO_CONTRACT_CLAUDE", "/nonexistent/otto-test-claude")
            .env("OTTO_TEST_KEYCHAIN_JSON_FILE", self.root.join("keychain.json"))
            .env_remove("TMUX")
            .env_remove("OTTO_RUN_ID")
            .env_remove("OTTO_RUN_DIR")
            .env_remove("OTTO_CHAT")
            .output()
            .unwrap_or_else(|e| panic!("could not run otto {args:?}: {e}"))
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.otto(args);
        assert!(output.status.success(), "otto {args:?}: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    /// A sleeping run whose first wake is over, with a standing check that sources `says-<name>`.
    /// That file says "exit 0" while the check is set (setting one tries it on the spot). Returns
    /// the run's id.
    fn run_with_check(&self, name: &str) -> String {
        let root = self.root.to_str().unwrap();
        self.ok(&["run", "--goal", "g", "--name", name, "--perpetual", "--period", "1h", "--detach", "none", "--workdir", root]);
        let list: Value = serde_json::from_str(&self.ok(&["state", "list", "--json"])).unwrap();
        let id = list.as_array().unwrap().iter().find(|r| r["name"] == name).unwrap()["id"].as_str().unwrap().to_string();

        std::fs::write(self.root.join(format!("says-{name}")), "exit 0\n").unwrap();
        let script = self.root.join(format!("check-{name}.sh"));
        std::fs::write(&script, format!("#!/bin/sh\n. '{root}/says-{name}'\n")).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        self.ok(&["check", &id, "--script", script.to_str().unwrap()]);
        id
    }

    /// From here on the run's script counts each time it is run, in `count-<name>`: the first time
    /// it fails with exit 2, and every time after it says "nothing new".
    fn fails_once_then_sees_nothing(&self, name: &str) {
        let count = self.root.join(format!("count-{name}"));
        let count = count.to_str().unwrap();
        std::fs::write(
            self.root.join(format!("says-{name}")),
            format!(
                "n=$(cat '{count}' 2>/dev/null || echo 0)\nn=$((n + 1))\necho \"$n\" > '{count}'\nif [ \"$n\" -eq 1 ]; then echo 'the forge did not answer'; exit 2; fi\nexit 0\n"
            ),
        )
        .unwrap();
    }

    /// How many times the run's script has been run since it started counting.
    fn times_asked(&self, name: &str) -> u32 {
        std::fs::read_to_string(self.root.join(format!("count-{name}"))).map(|n| n.trim().parse().unwrap()).unwrap_or(0)
    }

    fn run_dir(&self, id: &str) -> PathBuf {
        self.root.join("home/runs").join(id)
    }

    fn state(&self, id: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.run_dir(id).join("run.json")).unwrap()).unwrap()
    }

    /// Bring the run's sleep to its end, as the period would.
    fn make_due(&self, id: &str) {
        let path = self.run_dir(id).join("run.json");
        let mut state = self.state(id);
        assert_eq!(state["status"], "sleeping", "{state:#}");
        state["nextWakeAt"] = "2020-01-01T00:00:00Z".into();
        std::fs::write(path, serde_json::to_string_pretty(&state).unwrap()).unwrap();
    }

    fn journal(&self, id: &str) -> Vec<Value> {
        std::fs::read_to_string(self.run_dir(id).join("journal.jsonl")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    fn of(&self, id: &str, event: &str) -> Vec<Value> {
        self.journal(id).into_iter().filter(|l| l["event"] == event).collect()
    }

    fn history(&self, id: &str) -> Vec<Value> {
        std::fs::read_to_string(self.run_dir(id).join("check-history.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
            .collect()
    }

    /// Wait for a wake started in another process to have finished, and the run to be asleep.
    fn wait_for(&self, id: &str, wakes: usize) {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let finished = self.journal(id).iter().filter(|l| l["event"] == "wake-complete" || l["event"] == "wake-incomplete").count();
            if finished >= wakes && self.state(id)["status"] == "sleeping" {
                return;
            }
            assert!(Instant::now() < until, "{id} never got to {wakes} wakes: {:#?}", self.journal(id));
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// What poke said about one run in a pass.
fn line_for<'a>(said: &'a str, id: &str) -> &'a str {
    said.lines().find(|l| l.contains(&format!(" {id} "))).unwrap_or_else(|| panic!("poke said nothing about {id}: {said}"))
}

#[test]
fn a_wake_the_start_limit_put_off_is_started_next_pass_for_the_check_s_reason_without_asking_again() {
    let s = Scratch::new();
    let runs = [("first", s.run_with_check("first")), ("second", s.run_with_check("second"))];
    for (name, _) in &runs {
        s.fails_once_then_sees_nothing(name);
    }
    // Times are kept to the second, and a wake is owed only when none has started since the check
    // spoke: the check must not land in the second these runs' first wakes started in.
    std::thread::sleep(Duration::from_millis(1100));
    for (_, id) in &runs {
        s.make_due(id);
    }

    // Pass one: both scripts fail, both call for a wake, and the limit lets one start.
    let said = s.ok(&["poke", "--verbose", "--max-starts", "1"]);
    let started: Vec<_> = runs.iter().filter(|(_, id)| line_for(&said, id).contains(" spawn ")).collect();
    let put_off: Vec<_> = runs.iter().filter(|(_, id)| line_for(&said, id).contains(" defer ")).collect();
    assert_eq!((started.len(), put_off.len()), (1, 1), "one started, one put off: {said}");
    let (started_id, (name, id)) = (&started[0].1, put_off[0]);
    assert!(line_for(&said, id).contains("start limit 1 reached this pass"), "{said}");
    s.wait_for(started_id, 2);
    assert_eq!(s.of(started_id, "wake-started").last().unwrap()["cause"], "check-error");

    assert_eq!(s.times_asked(name), 1, "the put-off run's script was asked once on pass one");
    assert_eq!(s.of(id, "wake-started").len(), 1, "only its first wake so far: {:#?}", s.journal(id));
    let ran = s.of(id, "check-ran");
    assert_eq!(ran.len(), 1, "{ran:#?}");
    assert_eq!((&ran[0]["result"], &ran[0]["code"]), (&Value::from("error"), &Value::from(2)), "the line says why: {}", ran[0]);
    assert!(ran[0].get("timedOut").is_none(), "it did not time out: {}", ran[0]);

    // Pass two: the script would now say "nothing new". It is not asked: the wake is still owed.
    let said = s.ok(&["poke", "--verbose", "--max-starts", "1"]);
    let line = line_for(&said, id);
    assert!(line.contains(" spawn "), "the owed wake starts: {said}");
    assert!(line.contains("its check errored at ") && line.contains("without asking the script again"), "{line}");
    s.wait_for(id, 2);

    assert_eq!(s.times_asked(name), 1, "the script was run a second time");
    let wakes = s.of(id, "wake-started");
    assert_eq!(wakes.len(), 2, "{wakes:#?}");
    assert_eq!(wakes[1]["cause"], "check-error", "started for the reason the check gave: {}", wakes[1]);
    assert_eq!(s.of(id, "check-ran").len(), 1, "check-ran is not journaled again: {:#?}", s.journal(id));
    assert_eq!(s.history(id).len(), 1, "one record, for the one time it was asked: {:#?}", s.history(id));

    // Neither pass found a claude to read a version from, so no contract run was started.
    assert!(!s.root.join("home/contract.json").exists(), "a pass here started the claude contract");
}
