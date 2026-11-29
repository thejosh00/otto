//! tests/chat_guard.rs — a chat that may edit, through the real binary, as claude would see it
//! (plans/threads-agents.md, step 10).
//!
//! A stand-in for claude records the arguments `otto chat` started it with. The test then does
//! what claude does with them before an edit: runs the PreToolUse hook command it was handed in
//! `--settings`, through the shell, with the tool call on stdin and the chat's environment. So what
//! is checked is the whole path — the record `otto chat-edits` wrote, the argv `otto chat` built
//! from it, and `otto chat-guard`'s answer — not the guard's judgement alone, which the unit tests
//! in `src/chat_edits.rs` cover case by case.

mod support;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const OTTO: &str = support::OTTO;

struct Scratch {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for d in ["home", "repo/thread/.git", "elsewhere", "projects"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("repo/thread/log.md"), "- met Priya\n").unwrap();
        // claude, as a chat starts it: each argument on a line of its own (none here holds a
        // newline but the opening message, which is last), and the chat's run, then done.
        let stub = root.join("stub");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\0' \"$a\"; done > '{}'\nprintf '%s' \"$OTTO_CHAT\" > '{}'\necho answered\n",
                root.join("argv").display(),
                root.join("chat-env").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        std::fs::write(
            root.join("home/config.json"),
            serde_json::json!({"launchers": [{"name": "claude", "command": stub.display().to_string()}]}).to_string(),
        )
        .unwrap();
        Scratch { _dir: dir, root }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = support::otto_command();
        command
            .args(args)
            .current_dir(self.root.join("repo"))
            .env("OTTO_HOME", self.root.join("home"))
            .env("OTTO_CLAUDE_PROJECTS_DIR", self.root.join("projects"))
            .env("OTTO_BIN", OTTO)
            .env_remove("TMUX")
            .env_remove("OTTO_RUN_ID")
            .env_remove("OTTO_RUN_DIR")
            .env_remove("OTTO_CHAT")
            .stdin(Stdio::null());
        command
    }

    fn run(&self) -> String {
        let workdir = self.root.join("repo/thread");
        let out = self
            .command(&["state", "init", "--goal", "g", "--name", "thread", "--perpetual", "--detach", "none", "--workdir", workdir.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let list = self.command(&["state", "list", "--json"]).output().unwrap();
        let list: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
        list[0]["id"].as_str().unwrap().to_string()
    }

    /// What `otto chat` started claude with.
    fn argv(&self) -> Vec<String> {
        let raw = std::fs::read(self.root.join("argv")).unwrap();
        raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect()
    }

    /// One chat, with no terminal, as a script asks one question.
    fn chat(&self, id: &str) -> Vec<String> {
        let _ = std::fs::remove_file(self.root.join("argv"));
        let out = self.command(&["chat", id, "Priya says option B"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        self.argv()
    }
}

/// The value after `flag` in `argv`, every time it comes.
fn values<'a>(argv: &'a [String], flag: &str) -> Vec<&'a str> {
    argv.windows(2).filter(|w| w[0] == flag).map(|w| w[1].as_str()).collect()
}

/// What claude would do before an edit: run the hook it was given, through the shell, with the tool
/// call on stdin, in the chat's environment. Its exit code, and what it said on each stream.
fn edit_through_hook(s: &Scratch, hook: &str, chat: &str, tool: &str, file: &Path) -> (i32, String, String) {
    let call = serde_json::json!({
        "tool_name": tool,
        "tool_input": { "file_path": file },
        "cwd": s.root.join("repo/thread"),
        "hook_event_name": "PreToolUse",
    });
    let mut child = Command::new("/bin/sh")
        .args(["-c", hook])
        .env("OTTO_HOME", s.root.join("home"))
        .env("OTTO_CHAT", chat)
        .env_remove("OTTO_RUN_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(call.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// The hook command in a chat's `--settings`, when it has one.
fn hook_of(argv: &[String]) -> Option<String> {
    let settings: serde_json::Value = serde_json::from_str(values(argv, "--settings").first()?).ok()?;
    let entry = &settings["hooks"]["PreToolUse"][0];
    assert!(entry["matcher"].as_str().unwrap().contains("Write"), "{settings}");
    entry["hooks"][0]["command"].as_str().map(str::to_string)
}

#[test]
fn a_chat_with_a_folder_edits_there_through_the_guard_and_nowhere_else() {
    let s = Scratch::new();
    let id = s.run();
    let folder = s.root.join("repo/thread");

    // Before a folder is named: no hook, and editing is refused outright.
    let argv = s.chat(&id);
    assert!(hook_of(&argv).is_none(), "{argv:?}");
    let refused = values(&argv, "--disallowed-tools").join(" ");
    assert!(refused.contains("Edit") && refused.contains("Write"), "{argv:?}");
    assert_eq!(std::fs::read_to_string(s.root.join("chat-env")).unwrap(), id, "the chat's run is in its environment");

    // Named: the folder is added, Edit and Write are no longer refused, and every edit asks the hook.
    let set = s.command(&["chat-edits", &id, folder.to_str().unwrap()]).output().unwrap();
    assert!(set.status.success(), "{}", String::from_utf8_lossy(&set.stderr));
    let argv = s.chat(&id);
    assert!(values(&argv, "--add-dir").contains(&folder.to_str().unwrap()), "{argv:?}");
    let refused = values(&argv, "--disallowed-tools").join(" ");
    assert!(!refused.split([' ', ',']).any(|t| t == "Edit" || t == "Write"), "{argv:?}");
    let hook = hook_of(&argv).expect("a chat that may edit has the guard");

    // Inside: allowed, so claude doesn't ask.
    let (code, said, _) = edit_through_hook(&s, &hook, &id, "Write", &folder.join("decisions.md"));
    assert_eq!(code, 0, "{said}");
    let said: serde_json::Value = serde_json::from_str(said.trim()).unwrap();
    assert_eq!(said["hookSpecificOutput"]["permissionDecision"], "allow", "{said}");
    let (code, ..) = edit_through_hook(&s, &hook, &id, "Edit", &folder.join("log.md"));
    assert_eq!(code, 0);

    // Outside, `..` out of it, and its `.git`: refused, exit 2, with why on stderr for the model.
    for (file, why) in [
        (s.root.join("elsewhere/notes.md"), "elsewhere"),
        (folder.join("../elsewhere/x.md"), ".."),
        (folder.join(".git/config"), ".git"),
    ] {
        let (code, said, err) = edit_through_hook(&s, &hook, &id, "Write", &file);
        assert_eq!(code, 2, "{why}: {said} {err}");
        assert!(said.trim().is_empty(), "{why}: nothing allowed: {said}");
        assert!(!err.trim().is_empty(), "{why}: says why");
    }
    let (code, _, err) = edit_through_hook(&s, &hook, &id, "Write", &s.root.join("elsewhere/notes.md"));
    assert_eq!(code, 2);
    assert!(err.contains("may edit only inside"), "{err}");

    // The hook answers for the chat's own run only: another run's chat, with no folder, gets nothing.
    let (code, ..) = edit_through_hook(&s, &hook, "no-such-run", "Write", &folder.join("decisions.md"));
    assert_eq!(code, 2, "a run with no folder may edit nothing");

    // And a chat asked to only read is back to refusing edits, with no hook.
    let _ = std::fs::remove_file(s.root.join("argv"));
    let out = s.command(&["chat", &id, "--read-only", "what's new?"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let argv = s.argv();
    assert!(hook_of(&argv).is_none(), "{argv:?}");
    let refused = values(&argv, "--disallowed-tools").join(" ");
    assert!(refused.contains("Edit") && refused.contains("Write"), "{argv:?}");

    // Cleared: as before it was named.
    let clear = s.command(&["chat-edits", &id, "--clear"]).output().unwrap();
    assert!(clear.status.success());
    assert!(hook_of(&s.chat(&id)).is_none());
}
