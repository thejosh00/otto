//! The model runner (plan v3, Phase 5, item 5.2): how otto tells the model what a wake or a chat
//! is, and how it reads back what one used.
//!
//! The same shape as `platform`: a trait plus a registration, because the wake machinery that
//! asks for it is kernel code. The binary registers `Claude` on the first lines of `main`; tests
//! register it through `tests::register_for_tests` (which `TempHome` calls), and the kernel's own
//! unit tests get it without asking. Nothing runs without one: `current()` panics when nothing was
//! registered.
//!
//! The runner is not the launcher. A launcher (`config::LauncherDef`) says what command to run —
//! claude itself, or a sandbox that ends in running claude — and which flag grants it a
//! directory. The runner says what goes after that command: the prompt, the directories, the flags.
//!
//! `Claude` is the only implementation, and the only place outside tests that names claude's flags
//! and where its sessions are written (`wake::transcript` is its reading half).

use crate::config::Effort;
use crate::state::PermissionMode;
use crate::wake::transcript::{self, Activity, Usage, UsageLimit};
use std::path::{Path, PathBuf};

/// What one session is told, a wake's and a chat's alike.
pub struct Flags<'a> {
    /// The session id, from `session_id` or `chat_session_id`: what it is read back by.
    pub session_id: &'a str,
    pub mode: PermissionMode,
    /// The model and effort to run at. `None` leaves each to the model program's own default.
    pub model: Option<&'a str>,
    pub effort: Option<Effort>,
    /// Appended to the model's system prompt: the harness.
    pub system_prompt: &'a str,
    /// Tools it may use without asking, and tools it may not use. Either may be empty.
    pub allowed: &'a [String],
    pub disallowed: &'a [String],
    /// A settings document (JSON), when the session needs one.
    pub settings: Option<&'a str>,
}

pub trait Runner: Send + Sync {
    /// What follows the launcher's command: the prompt and the directories the model is told
    /// about, in the order the model needs them.
    fn prompt_and_dirs(&self, prompt: &str, dirs: &[String]) -> Vec<String>;

    /// The flags that follow `prompt_and_dirs` for one session.
    fn flags(&self, flags: &Flags) -> Vec<String>;

    /// The session id for wake `wake_n` of a run started at `started_iso`.
    fn session_id(&self, run_id: &str, wake_n: u32, started_iso: &str) -> String;

    /// The session id for a chat about a run, started at `started_iso`.
    fn chat_session_id(&self, run_id: &str, started_iso: &str) -> String;

    /// Where a session of the run's left its record, if it can be found.
    fn find_transcript(&self, run_id: &str, session_id: &str) -> Option<PathBuf>;

    /// What a session used, or `None` when there is nothing readable.
    fn usage(&self, run_id: &str, session_id: &str) -> Option<Usage>;

    /// The usage limit a session ended on, or `None`.
    fn limit(&self, run_id: &str, session_id: &str) -> Option<UsageLimit>;

    /// What the session at `path` (from `find_transcript`) has said and done so far.
    fn activity(&self, path: &Path) -> std::io::Result<Vec<Activity>>;
}

/// claude (Claude Code), run as a positional prompt plus flags.
///
/// Its flags encode facts about what a wake *is* rather than preferences:
///
/// - **No `-p`.** Print mode bills SDK credits instead of the subscription, which is the wrong
///   budget for every wake otto has ever run. A wake is still non-interactive without it: with
///   stdin at `/dev/null` and stdout on a pipe — which is exactly how `exec` spawns it — claude
///   runs the prompt and exits on its own. Nothing has to drive a TUI, type into a composer, or
///   kill anything at the end.
/// - **The prompt comes first**, before every flag, as a positional argument. Not cosmetic:
///   `--add-dir`, `--allowed-tools` and `--disallowed-tools` are all variadic, so a prompt
///   following any of them is swallowed as one more value and the wake runs with **no prompt at
///   all** — silently, exit code 0, no output, nothing in the journal to explain it. `--add-dir`
///   is the one that makes this non-negotiable rather than merely careful: otto always passes at
///   least `--add-dir $OTTO_HOME`, so a trailing prompt is not an edge case, it is every wake.
///   Verified against a real claude in both orders.
/// - `--session-id` — otto picks the id so it can find
///   `~/.claude/projects/<cwd-slug>/<id>.jsonl` afterwards and read what the wake used. Without
///   `-p` there is no JSON result document, so this is the whole of how a wake is measured; see
///   `wake::transcript`.
/// - `--permission-mode` — the run's recorded posture, and now the only thing standing between an
///   unattended wake and a tool it should not run. Passed whatever the launcher, so the run's
///   posture is what takes effect even under a sandbox that would otherwise supply its own.
/// - `--model` and `--effort` — from `config.json`, when set there. Without them claude uses the
///   person's own defaults, which change whenever they pick another in a session of theirs.
///
/// Four flags that used to be here are gone with `-p`, because each one is documented as working
/// only with `--print` and is silently ignored otherwise: `--output-format json`,
/// `--permission-prompts none`, `--no-session-persistence`, and `--max-budget-usd`. Two of those
/// removals cost something real. There is no in-process dollar ceiling any more, so
/// `maxWakeMinutes` is the only thing that stops a runaway wake from inside; and sessions now
/// persist, which is merely disk — otto never resumes one, so the ephemerality that matters is
/// unaffected.
pub struct Claude;

impl Runner for Claude {
    fn prompt_and_dirs(&self, prompt: &str, dirs: &[String]) -> Vec<String> {
        // The prompt goes before every flag, `--add-dir` included — see above. This is the case
        // that made the rule non-negotiable: `--add-dir` is variadic and otto always passes at
        // least one, so `claude --add-dir <home> <prompt>` fed the prompt to `--add-dir` as a
        // second directory and ran a wake with no prompt at all.
        let mut argv = vec![prompt.to_string()];
        for dir in dirs {
            argv.push("--add-dir".to_string());
            argv.push(dir.clone());
        }
        argv
    }

    fn flags(&self, flags: &Flags) -> Vec<String> {
        let mut argv = vec![
            "--session-id".to_string(),
            flags.session_id.to_string(),
            "--permission-mode".to_string(),
            flags.mode.as_claude_arg().to_string(),
            "--append-system-prompt".to_string(),
            flags.system_prompt.to_string(),
        ];
        if let Some(model) = flags.model {
            argv.push("--model".to_string());
            argv.push(model.to_string());
        }
        if let Some(effort) = flags.effort {
            argv.push("--effort".to_string());
            argv.push(effort.as_str().to_string());
        }
        if !flags.allowed.is_empty() {
            argv.push("--allowed-tools".to_string());
            argv.push(flags.allowed.join(","));
        }
        if !flags.disallowed.is_empty() {
            argv.push("--disallowed-tools".to_string());
            argv.push(flags.disallowed.join(","));
        }
        if let Some(settings) = flags.settings {
            argv.push("--settings".to_string());
            argv.push(settings.to_string());
        }
        argv
    }

    fn session_id(&self, run_id: &str, wake_n: u32, started_iso: &str) -> String {
        transcript::session_id(run_id, wake_n, started_iso)
    }

    fn chat_session_id(&self, run_id: &str, started_iso: &str) -> String {
        transcript::chat_session_id(run_id, started_iso)
    }

    fn find_transcript(&self, run_id: &str, session_id: &str) -> Option<PathBuf> {
        transcript::find_transcript(run_id, session_id)
    }

    fn usage(&self, run_id: &str, session_id: &str) -> Option<Usage> {
        transcript::usage_for(run_id, session_id)
    }

    fn limit(&self, run_id: &str, session_id: &str) -> Option<UsageLimit> {
        transcript::limit_for(run_id, session_id)
    }

    fn activity(&self, path: &Path) -> std::io::Result<Vec<Activity>> {
        transcript::activity(path)
    }
}

static RUNNER: std::sync::OnceLock<&'static dyn Runner> = std::sync::OnceLock::new();

/// Registers the runner. The first registration wins; later ones are ignored.
pub fn register(runner: Box<dyn Runner>) {
    let _ = RUNNER.get_or_init(|| Box::leak(runner));
}

/// The registered runner. Panics if none was registered: the binary registers one first thing in
/// `main`, and tests through `tests::register_for_tests` (which `TempHome` calls). The kernel's own
/// unit tests get `Claude` without asking.
pub fn current() -> &'static dyn Runner {
    #[cfg(test)]
    tests::register_for_tests();
    match RUNNER.get() {
        Some(runner) => *runner,
        None => panic!("otto: no runner registered (call otto_kernel::runner::register first)"),
    }
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code))]
pub mod tests {
    use super::*;

    /// Registers `Claude` unless a runner is already registered. Idempotent. The real one, not a
    /// fake: it only builds argv and reads files, and tests point those files at their own home.
    pub fn register_for_tests() {
        RUNNER.get_or_init(|| &Claude);
    }

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// A wake's whole command line, built through the registered runner, is word for word what
    /// otto has always run: guards, the run's environment, the launcher, then the prompt ahead of
    /// every directory and flag.
    #[test]
    fn a_wake_s_argv_through_the_runner_is_exactly_as_before() {
        let _home = crate::paths::test_support::TempHome::new();
        let mut state = crate::wake::launcher::tests::state();
        state.permission.allowed_tools = vec!["Bash".into(), "Read".into()];
        state.permission.disallowed_tools = vec!["WebFetch".into()];
        let sid = current().session_id("r1", 1, "2026-11-07T00:00:00Z");
        assert_eq!(sid, transcript::session_id("r1", 1, "2026-11-07T00:00:00Z"));
        let launcher = crate::wake::launcher::tests::claude();
        let argv = crate::wake::launcher::argv(&state, &launcher, "wake r1", &sid);

        let home = crate::paths::otto_home().display().to_string();
        let mut expected = crate::platform::current().sleep_guard();
        expected.extend(crate::wake::launcher::env_guard());
        expected.extend([
            "OTTO_RUN_ID=r1".to_string(),
            format!("OTTO_RUN_DIR={}", crate::paths::runs_dir().join("r1").display()),
            format!("OTTO_SESSION_ID={sid}"),
        ]);
        expected.extend(strings(&["claude", "wake r1", "--add-dir", &home, "--add-dir", "/w/work"]));
        expected.extend(strings(&[
            "--session-id",
            &sid,
            "--permission-mode",
            state.permission.mode.as_claude_arg(),
            "--append-system-prompt",
            &crate::wake::select::harness_for(&state),
            "--allowed-tools",
            "Bash,Read",
            "--disallowed-tools",
            "WebFetch",
        ]));
        assert_eq!(argv, expected);
    }

    /// A chat's flags: the same names in the same order as a wake's, then its settings last; and
    /// what goes after the launcher puts the prompt first.
    #[test]
    fn a_chat_s_flags_through_the_runner_are_exactly_as_before() {
        let runner = current();
        let sid = runner.chat_session_id("r1", "2026-11-07T00:00:00Z");
        assert_eq!(sid, transcript::chat_session_id("r1", "2026-11-07T00:00:00Z"));
        assert_eq!(
            runner.prompt_and_dirs("about r1", &strings(&["/h", "/w/work"])),
            strings(&["about r1", "--add-dir", "/h", "--add-dir", "/w/work"])
        );
        let allowed = strings(&["Read", "Grep"]);
        let disallowed = strings(&["Edit", "Write"]);
        let flags = Flags {
            session_id: &sid,
            mode: PermissionMode::Auto,
            model: None,
            effort: None,
            system_prompt: "you are a chat",
            allowed: &allowed,
            disallowed: &disallowed,
            settings: Some("{}"),
        };
        assert_eq!(
            runner.flags(&flags),
            strings(&[
                "--session-id",
                &sid,
                "--permission-mode",
                PermissionMode::Auto.as_claude_arg(),
                "--append-system-prompt",
                "you are a chat",
                "--allowed-tools",
                "Read,Grep",
                "--disallowed-tools",
                "Edit,Write",
                "--settings",
                "{}",
            ])
        );
        // Nothing allowed, refused or set: no flag for it.
        let bare = Flags { allowed: &[], disallowed: &[], settings: None, ..flags };
        assert_eq!(runner.flags(&bare).len(), 6);
    }

    /// Usage and a usage limit, read from a session's transcript through the registered runner.
    #[test]
    fn usage_and_a_limit_are_read_through_the_runner() {
        let _home = crate::paths::test_support::TempHome::new();
        let id = "22222222-2222-4222-8222-222222222222";
        let dir = crate::paths::claude_projects_dir().join("-Users-me-w-otto");
        std::fs::create_dir_all(&dir).unwrap();
        let assistant = |input: u64, output: u64| {
            serde_json::json!({"type": "assistant", "message": {"usage": {
                "input_tokens": input, "output_tokens": output,
                "cache_read_input_tokens": 7, "cache_creation_input_tokens": 3,
            }}})
            .to_string()
        };
        let limit = serde_json::json!({
            "type": "assistant",
            "isApiErrorMessage": true,
            "apiError": "usage_limit_reached",
            "apiErrorParams": {"rate_limit_info": {"resetsAt": 1_790_000_000i64, "rateLimitType": "five_hour"}},
        })
        .to_string();
        let path = dir.join(format!("{id}.jsonl"));
        std::fs::write(&path, format!("{}\n{}\n{}\n", assistant(100, 10), assistant(200, 20), limit)).unwrap();

        let runner = current();
        assert_eq!(runner.find_transcript("r1", id), Some(path));
        let usage = runner.usage("r1", id).expect("the transcript is there");
        assert_eq!(
            usage,
            Usage { turns: 3, input_tokens: 300, output_tokens: 30, cache_read: 14, cache_creation: 6, tool_errors: 0 }
        );
        let found = runner.limit("r1", id).expect("the session hit the limit");
        assert_eq!(found.kind.as_deref(), Some("five_hour"));
        assert_eq!(found.resets_at.map(|t| t.to_string()), Some("2026-09-21T14:13:20Z".to_string()));
        assert!(runner.usage("r1", "33333333-3333-4333-8333-333333333333").is_none());
        assert!(runner.limit("r1", "33333333-3333-4333-8333-333333333333").is_none());
    }
}
