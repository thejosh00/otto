//! The claude contract (plan v3, 5.3) through the binary: `otto contract run` against stand-in
//! claudes, and poke starting it once on a new version. No real claude, no Keychain.

mod support;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

const STAND_IN: &str = r#"#!/bin/sh
BAD=__BAD__
if [ "$1" = "--version" ]; then echo "9.9.9 (Claude Code)"; exit 0; fi
prompt=""; session=""; adddir=""
case "$1" in -*) ;; *) prompt="$1"; shift ;; esac
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) session="$2"; shift 2 ;;
    --model) shift 2 ;;
    --add-dir) adddir=1; shift
      while [ $# -gt 0 ]; do case "$1" in -*) break ;; *) [ "$BAD" = b ] && prompt="$1"; shift ;; esac; done ;;
    *) shift ;;
  esac
done
if [ -n "$CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR" ]; then
  tok=$(cat <&3)
  if [ "$tok" != tok ] && [ "$BAD" != d ]; then echo "Invalid API key"; exit 1; fi
fi
[ -z "$prompt" ] && exit 0
word=$(printf '%s' "$prompt" | sed -n 's/.*\(CONTRACT-[A-Z]\).*/\1/p')
dir="$OTTO_CLAUDE_PROJECTS_DIR/-x"
[ "$BAD" = c ] && dir="$OTTO_CLAUDE_PROJECTS_DIR/../elsewhere/-x"
mkdir -p "$dir"
printf '{"type":"user","message":{"role":"user","content":"%s"}}\n' "$prompt" > "$dir/$session.jsonl"
printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}],"usage":{"input_tokens":10,"output_tokens":2,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}\n' "$word" >> "$dir/$session.jsonl"
echo "$word"
"#;

struct Scratch {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("home/runs")).unwrap();
        std::fs::create_dir_all(root.join("projects")).unwrap();
        std::fs::write(root.join("keychain.json"), r#"{"claudeAiOauth":{"accessToken":"tok","expiresAt":4102444800000}}"#).unwrap();
        Scratch { _dir: dir, root }
    }

    fn stand_in(&self, bad: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = self.root.join(format!("claude-{bad}"));
        std::fs::write(&path, STAND_IN.replace("__BAD__", bad)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn otto(&self, claude: &Path, keychain: &Path, args: &[&str]) -> Output {
        self.command(claude, keychain, args).output().unwrap()
    }

    /// Poke's trigger is what these test, so support's `OTTO_CONTRACT=off` goes: the claude is a
    /// stand-in and so is the Keychain.
    fn command(&self, claude: &Path, keychain: &Path, args: &[&str]) -> std::process::Command {
        let mut command = support::otto_command();
        command
            .args(args)
            .env_remove("OTTO_CONTRACT")
            .env("OTTO_HOME", self.root.join("home"))
            .env("OTTO_CONTRACT_CLAUDE", claude)
            .env("OTTO_CLAUDE_PROJECTS_DIR", self.root.join("projects"))
            .env("OTTO_TEST_KEYCHAIN_JSON_FILE", keychain)
            .env("OTTO_CONTRACT_BOUND_SECS", "5")
            .env("TMUX_TMPDIR", &self.root)
            .env_remove("TMUX")
            .env_remove("OTTO_RUN_ID")
            .env_remove("OTTO_RUN_DIR")
            .env_remove("OTTO_STATE")
            .env_remove("OTTO_CHAT");
        command
    }

    fn keychain(&self) -> PathBuf {
        self.root.join("keychain.json")
    }

    fn state(&self) -> serde_json::Value {
        std::fs::read(self.root.join("home/contract.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
}

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[test]
fn a_contract_run_by_hand_names_each_check() {
    let s = Scratch::new();
    let good = s.otto(&s.stand_in("none"), &s.keychain(), &["contract", "run"]);
    let said = text(&good);
    assert!(good.status.success(), "{said}");
    for name in ["a exits-by-itself: pass", "b variadic-swallows-prompt: pass", "c transcript-path-format: pass", "d token-descriptor-sign-in: pass"] {
        assert!(said.contains(name), "{said}");
    }
    assert!(said.contains("verdict: claude 9.9.9 (Claude Code) keeps otto's contract"), "{said}");
    assert_eq!(s.state()["passedOn"], "9.9.9 (Claude Code)");

    let bad = s.otto(&s.stand_in("b"), &s.keychain(), &["contract", "run"]);
    assert_eq!(bad.status.code(), Some(1), "{}", text(&bad));
    assert!(text(&bad).contains("b variadic-swallows-prompt: fail — claude read a prompt after --add-dir"), "{}", text(&bad));
}

#[test]
fn no_token_leaves_d_not_run_and_the_run_not_a_pass() {
    let s = Scratch::new();
    let out = s.otto(&s.stand_in("none"), &s.root.join("no-such-keychain.json"), &["contract", "run"]);
    let said = text(&out);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("d token-descriptor-sign-in: not run — not run: couldn't read the stand-in Keychain item"), "{said}");
    // R52: a check that couldn't run is no verdict: nothing is recorded for the version, so poke retries it.
    assert!(said.contains("couldn't run the claude contract check (d token-descriptor-sign-in: couldn't read the stand-in Keychain item"), "{said}");
    assert!(s.state()["last"].is_null(), "{}", s.state());
}

/// R52: from a wake (`OTTO_RUN_ID`, `OTTO_STATE`) or a chat (`OTTO_CHAT`), `otto contract run` exits 2, says why
/// and what to do instead, and runs nothing: no claude, no token, no `contract.json`.
#[test]
fn contract_run_is_refused_from_a_wake_or_a_chat() {
    use std::os::unix::fs::PermissionsExt;
    let s = Scratch::new();
    let marker = s.root.join("claude-ran");
    let claude = s.root.join("claude-marks");
    std::fs::write(&claude, format!("#!/bin/sh\ntouch {}\necho '9.9.9 (Claude Code)'\n", marker.display())).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    for variable in ["OTTO_RUN_ID", "OTTO_CHAT", "OTTO_STATE"] {
        for args in [vec!["contract", "run"], vec!["contract", "run", "--claude", claude.to_str().unwrap()], vec!["contract", "run", "--background"]] {
            let out = support::otto_command()
                .args(&args)
                .env("OTTO_HOME", s.root.join("home"))
                .env("OTTO_CONTRACT_CLAUDE", &claude)
                .env("OTTO_TEST_KEYCHAIN_JSON_FILE", s.keychain())
                .env("OTTO_NOTIFY", "off")
                .env("OTTO_CLAUDE_PROJECTS_DIR", s.root.join("projects"))
                .env("TMUX_TMPDIR", &s.root)
                .env_remove("OTTO_RUN_ID")
                .env_remove("OTTO_STATE")
                .env_remove("OTTO_CHAT")
                .env(variable, "11")
                .output()
                .unwrap();
            let said = text(&out);
            assert_eq!(out.status.code(), Some(2), "{variable} otto {args:?}: {said}");
            assert!(said.contains("is the person's to run") && said.contains("refused from a wake or a chat"), "{said}");
            assert!(said.contains("Run it yourself from a terminal outside otto"), "says what to do instead: {said}");
            assert!(!marker.exists(), "{variable} otto {args:?}: the claude was run");
            assert!(!s.root.join("home/contract.json").exists(), "nothing was recorded");
        }
    }
}

fn wait_for_last(s: &Scratch) -> serde_json::Value {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        let state = s.state();
        if !state["last"].is_null() && state["running"].is_null() {
            return state;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("the background contract run never finished: {}", s.state());
}

#[test]
fn poke_starts_it_once_on_a_new_version_and_ls_names_a_failure_until_a_pass() {
    let s = Scratch::new();
    std::fs::write(s.root.join("home/contract.json"), r#"{"passedOn":"9.9.8 (Claude Code)","last":null,"running":null}"#).unwrap();
    let broken = s.stand_in("c");

    let dry = s.otto(&broken, &s.keychain(), &["poke", "--dry-run"]);
    assert!(text(&dry).contains("[dry-run] would run the claude contract for 9.9.9 (Claude Code) (last passed on 9.9.8 (Claude Code))"), "{}", text(&dry));
    assert!(s.state()["running"].is_null(), "a dry run records nothing");

    let first = s.otto(&broken, &s.keychain(), &["poke"]);
    assert!(text(&first).contains("contract: started the claude contract for 9.9.9 (Claude Code)"), "{}", text(&first));
    let second = s.otto(&broken, &s.keychain(), &["poke"]);
    assert!(!text(&second).contains("contract:"), "a second pass starts nothing: {}", text(&second));

    let state = wait_for_last(&s);
    assert_eq!(state["last"]["result"], "fail", "{state}");
    let third = s.otto(&broken, &s.keychain(), &["poke"]);
    assert!(!text(&third).contains("contract:"), "a failed version isn't rerun: {}", text(&third));

    let ls = s.otto(&broken, &s.keychain(), &["ls"]);
    assert!(
        text(&ls).contains("claude 9.9.9 (Claude Code) breaks otto's contract: c transcript-path-format failed (otto contract status)"),
        "{}",
        text(&ls)
    );
    let status = s.otto(&broken, &s.keychain(), &["contract", "status"]);
    assert!(text(&status).contains("c transcript-path-format: fail"), "{}", text(&status));

    // A pass clears it.
    let good = s.stand_in("none");
    assert!(s.otto(&good, &s.keychain(), &["contract", "run"]).status.success());
    let ls = s.otto(&good, &s.keychain(), &["ls"]);
    assert!(!text(&ls).contains("breaks otto's contract"), "{}", text(&ls));
}

/// `OTTO_CONTRACT=off` switches off poke's start of the check and nothing else: the same home and the
/// same claude that a poke without it starts the check on, a poke with it leaves alone (no version
/// read, nothing recorded, nothing said), `otto contract status` says so, and `otto contract run` by
/// hand still runs.
#[test]
fn contract_off_stops_pokes_start_and_nothing_else() {
    use std::os::unix::fs::PermissionsExt;
    let s = Scratch::new();
    let before = r#"{"passedOn":"9.9.8 (Claude Code)","last":null,"running":null}"#;
    std::fs::write(s.root.join("home/contract.json"), before).unwrap();
    let asked = s.root.join("version-asked");
    let claude = s.root.join("claude-asked");
    std::fs::write(&claude, format!("#!/bin/sh\necho \"$@\" >> '{}'\nexec '{}' \"$@\"\n", asked.display(), s.stand_in("none").display())).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let off = |args: &[&str]| s.command(&claude, &s.keychain(), args).env("OTTO_CONTRACT", " OFF ").output().unwrap();

    for args in [vec!["poke", "--dry-run", "--verbose"], vec!["poke", "--verbose"]] {
        let out = off(&args);
        assert!(out.status.success(), "{}", text(&out));
        assert!(!text(&out).contains("contract"), "otto {args:?} said something about it: {}", text(&out));
    }
    assert!(!asked.exists(), "the claude was run: {}", std::fs::read_to_string(&asked).unwrap_or_default());
    assert_eq!(std::fs::read_to_string(s.root.join("home/contract.json")).unwrap(), before, "contract.json was written");

    let status = off(&["contract", "status"]);
    assert!(text(&status).trim_end().ends_with("OTTO_CONTRACT=off here: a poke with it set starts no check and reads no claude version (otto contract run still runs it)"), "{}", text(&status));
    let plain = s.otto(&claude, &s.keychain(), &["contract", "status"]);
    assert!(!text(&plain).contains("OTTO_CONTRACT"), "{}", text(&plain));

    // Without it, the same poke would start the check: the switch is what held it back.
    let dry = s.otto(&claude, &s.keychain(), &["poke", "--dry-run"]);
    assert!(text(&dry).contains("[dry-run] would run the claude contract for 9.9.9 (Claude Code)"), "{}", text(&dry));

    // By hand it still runs, on the same claude and the same token.
    let run = off(&["contract", "run"]);
    assert!(run.status.success(), "{}", text(&run));
    assert!(text(&run).contains(&format!("claude 9.9.9 (Claude Code) ({})", claude.display())), "{}", text(&run));
    assert!(text(&run).contains("d token-descriptor-sign-in: pass"), "{}", text(&run));
    assert_eq!(s.state()["passedOn"], "9.9.9 (Claude Code)");
}
