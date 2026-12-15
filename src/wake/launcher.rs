//! Building the command that runs a wake.
//!
//! Two things are deliberately not the same decision. **What runs the model** is this module:
//! it decides argv, how a skill gets resolved, and what network the wake sees. **How the wake
//! is backgrounded** is `Detach`, which is observability only. Conflating them leads to
//! believing a sandbox choice is a terminal-multiplexer choice.
//!
//! Both launchers end in the same tail of claude flags, because those flags encode facts about
//! what a wake *is* rather than preferences:
//!
//! - **No `-p`.** Print mode bills SDK credits instead of the subscription, which is the wrong
//!   budget for every wake otto has ever run. A wake is still non-interactive without it: with
//!   stdin at `/dev/null` and stdout on a pipe — which is exactly how `exec` spawns it — claude
//!   runs the prompt and exits on its own. Nothing has to drive a TUI, type into a composer, or
//!   kill anything at the end.
//! - **The prompt comes first**, before every flag, as a positional argument. Not cosmetic:
//!   `--add-dir`, `--allowed-tools` and `--disallowed-tools` are all variadic, so a prompt
//!   following any of them is swallowed as one more value and the wake runs with **no prompt at
//!   all** — silently, exit code 0, no output, nothing in the journal to explain it. `--add-dir`
//!   is the one that makes this non-negotiable rather than merely careful: otto always passes at
//!   least `--add-dir $OTTO_HOME`, so a trailing prompt is not an edge case, it is every wake.
//!   Verified against a real claude in both orders.
//! - `--session-id` — otto picks the id so it can find
//!   `~/.claude/projects/<cwd-slug>/<id>.jsonl` afterwards and read what the wake used. Without
//!   `-p` there is no JSON result document, so this is the whole of how a wake is measured; see
//!   `transcript`.
//! - `--permission-mode` — the run's recorded posture, and now the only thing standing between an
//!   unattended wake and a tool it should not run.
//!
//! Four flags that used to be here are gone with `-p`, because each one is documented as working
//! only with `--print` and is silently ignored otherwise: `--output-format json`,
//! `--permission-prompts none`, `--no-session-persistence`, and `--max-budget-usd`. Two of those
//! removals cost something real. There is no in-process dollar ceiling any more, so
//! `maxWakeMinutes` is the only thing that stops a runaway wake from inside; and sessions now
//! persist, which is merely disk — otto never resumes one, so the ephemerality that matters is
//! unaffected.
//!
//! **Every launcher is a prefix in front of claude.** `claude` is built in; anything else — a
//! sandbox, typically — is a command line in `$OTTO_HOME/config.json` (see `crate::config`) that
//! ends in running claude, so the prompt and the tail above go after it unchanged. What a sandbox
//! needs differently is only which directories to open, and that is its `grantFlag`: otto passes
//! it once per directory the wake needs, ahead of the command's first `--`, so it reaches the
//! sandbox rather than claude. Anything else a sandbox needs — seeing `~/.claude` so a skill
//! resolves, its network allowlist — belongs to its own profile.
//!
//! Whatever the launcher, otto always passes `--permission-mode`, so the run's recorded posture is
//! what takes effect even under a sandbox that would otherwise supply its own.
//!
//! On macOS every launcher is wrapped in `caffeinate` — see `sleep_guard`. That is a property of
//! the machine, not of the launcher, which is why it sits in front of whichever one runs. So is
//! what a wake must not inherit from whoever started it — `env_guard` — and it sits there too.
//!
//! One command line here is not a wake's: `chat_argv`, for `otto chat`. It shares everything up
//! to claude's flags — guard, launcher, grants, the prompt first — and swaps the tail, for the
//! reasons on it.

use crate::config::LauncherDef;
use crate::error::OttoError;
use crate::state::RunState;

/// The claude flags every wake gets, whatever launcher carries them.
///
/// Flags only — the prompt is placed by `argv`, ahead of these. See the module doc on why it
/// cannot simply trail.
fn claude_tail(state: &RunState, session_id: &str) -> Vec<String> {
    let mut argv = vec![
        "--session-id".to_string(),
        session_id.to_string(),
        "--permission-mode".to_string(),
        state.permission.mode.as_claude_arg().to_string(),
        "--append-system-prompt".to_string(),
        super::select::harness_for(state),
    ];
    if !state.permission.allowed_tools.is_empty() {
        argv.push("--allowed-tools".to_string());
        argv.push(state.permission.allowed_tools.join(","));
    }
    if !state.permission.disallowed_tools.is_empty() {
        argv.push("--disallowed-tools".to_string());
        argv.push(state.permission.disallowed_tools.join(","));
    }
    argv
}

/// The wrapper that keeps the machine awake for exactly as long as a wake is working.
///
/// An unattended wake has nobody touching the keyboard, so a mac idles its way to sleep in the
/// middle of one. The wake does not fail cleanly when that happens — it comes back to a killed
/// child and a deadline it never had a chance to spend, which reads in the journal like a wake
/// that did nothing.
///
/// `caffeinate` holds the assertion for the lifetime of the process it runs, so wrapping the
/// launcher scopes it to the wake rather than to otto: nothing is held while a run sleeps between
/// wakes. `-i` is idle sleep, `-s` is system sleep while on AC power (ignored on battery).
/// Display sleep is deliberately left alone — nobody is watching the screen.
///
/// The deadline in `exec` still reaches claude: killing `caffeinate` takes down what it wraps.
fn sleep_guard() -> Vec<String> {
    if cfg!(target_os = "macos") {
        vec!["caffeinate".to_string(), "-i".to_string(), "-s".to_string()]
    } else {
        Vec::new()
    }
}

/// Set, to the run's id, in a chat's environment and nowhere else: what makes `otto state` refuse
/// a chat's writes. The env guard clears it for a wake (`launcher::UNINHERITED`), so a wake started
/// from inside a chat — `otto note --now` — writes as any wake does.
pub const CHAT_ENV: &str = "OTTO_CHAT";

/// What a wake does not inherit from the process that started it, cleared with `env -u` ahead of
/// every launcher. A wake is started by whoever happens to be there — a terminal, the web page,
/// poke, a Claude Code session — and should be the same wake whichever it was.
///
/// - **`ANTHROPIC_API_KEY`.** claude prefers it to the logged-in subscription, so a key in the
///   starting environment silently puts the wake on the API meter: the wrong-meter problem that
///   dropping `-p` was for (see the module doc). Seen in a live test started from inside a Claude
///   Code session, whose key had no credit: the wake died in four seconds on "Credit balance is
///   too low". A launcher that does want API billing can set it again; it runs after this.
/// - **What a Claude Code session hands its children** — its id, its IDE port, its messaging
///   socket and token. They describe that session, and a wake is not part of it: it outlives it.
/// - **`OTTO_CHAT`**, which marks a chat (a conversation about a run) and refuses its `otto state` writes. A
///   wake started from inside one — `otto note --now`, `otto answer` — must not carry it, or every
///   write that wake made would be refused.
const UNINHERITED: &[&str] = &[
    CHAT_ENV,
    "ANTHROPIC_API_KEY",
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_PID",
];

/// `env -u …` for each of `UNINHERITED`. `env` execs what follows, so it adds no process: the
/// deadline's kill still reaches claude.
pub(crate) fn env_guard() -> Vec<String> {
    let mut words = vec!["env".to_string()];
    for var in UNINHERITED {
        words.push("-u".to_string());
        words.push(var.to_string());
    }
    words
}

/// The launcher this run's wakes go under, from the config as it is now — so a launcher edited
/// in `config.json` applies from the next wake, and one removed from it refuses the wake up front
/// rather than spawning something that is not there.
pub fn resolve(state: &RunState) -> Result<LauncherDef, OttoError> {
    crate::config::launcher(&state.launcher.kind)
        .map_err(|e| OttoError::usage(format!("run {}: {e}", state.id)))
}

/// The full command line for one wake. `session_id` is where the wake's usage will be read from
/// afterwards, so it is chosen by the caller before the spawn and recorded in `wake.session`.
pub fn argv(state: &RunState, launcher: &LauncherDef, prompt: &str, session_id: &str) -> Vec<String> {
    let mut argv = sleep_guard();
    argv.extend(launch(state, launcher, &wake_env(state, session_id), prompt));
    argv.extend(claude_tail(state, session_id));
    argv
}

/// What a wake's process is told about its run, for what it runs to read: a wrapped skill that
/// behaves differently under otto, or keeps its own files and points `artifacts/` at them. And its
/// claude session, which the sandbox wrapper names its profile by (`session_env`).
fn wake_env(state: &RunState, session_id: &str) -> Vec<String> {
    let dir = crate::paths::runs_dir().join(&state.id);
    vec![format!("OTTO_RUN_ID={}", state.id), format!("OTTO_RUN_DIR={}", dir.display()), session_env(session_id)]
}

/// `OTTO_SESSION_ID`, the session claude is about to be given with `--session-id`. The sandbox wrapper
/// writes a profile for each session, as a wake and a chat of a run can start together, and it reads
/// nothing past its `--`, so it's told here, a wake's and a chat's alike.
fn session_env(session_id: &str) -> String {
    format!("{}={session_id}", crate::sandbox::SESSION_ENV)
}

/// The command line for a chat about a run: the run's own launcher, sandbox and
/// grants, so a chat sees exactly what its wakes see — and a tail of its own, because a chat is
/// not a wake. A person is there, so there is no `caffeinate`, and permission prompts are theirs
/// to answer — all but otto's own reads (`chat::READS`), and with no terminal (`attended` false),
/// `otto note`; Edit and Write are refused outright, because the work is the wakes' to do; and
/// `CHAT_ENV` is set, so the `otto state` writes a wake makes are refused too. A wake's own
/// pre-approvals are not passed: they were decided for nobody being there.
///
/// `edits` are the folders the person has let this run's chats edit (`chat_edits`). With any,
/// Edit and Write aren't refused: each passes `otto chat-guard` first, a PreToolUse hook that
/// allows an edit inside them without asking and refuses the rest. Should the hook fail to answer,
/// claude's own check stands, and in `manual` mode that asks the person — or, with nobody there,
/// refuses.
pub fn chat_argv(state: &RunState, launcher: &LauncherDef, prompt: &str, session_id: &str, attended: bool, edits: &[std::path::PathBuf]) -> Vec<String> {
    let mut argv = launch(state, launcher, &[format!("{}={}", CHAT_ENV, state.id), session_env(session_id)], prompt);
    for dir in edits {
        let dir = dir.display().to_string();
        // Often the run's working directory already, which `launch` has told claude about.
        if !argv.windows(2).any(|w| w[0] == "--add-dir" && w[1] == dir) {
            argv.extend(["--add-dir".to_string(), dir]);
        }
    }
    let mut allowed: Vec<&str> = crate::chat::READS.to_vec();
    if !attended {
        allowed.push(crate::chat::UNATTENDED_NOTE);
    }
    // A person at the chat gets auto mode: manual stopped them at every command of a look round the
    // run. With nobody there, manual — a prompt with no one to answer it is a refusal.
    let mode = if attended { crate::state::PermissionMode::Auto } else { crate::state::PermissionMode::Manual };
    let mut refused: Vec<String> = if edits.is_empty() { crate::chat::REFUSED_TOOLS.iter().map(|t| t.to_string()).collect() } else { vec![] };
    for tool in &state.permission.disallowed_tools {
        if !refused.contains(tool) {
            refused.push(tool.clone());
        }
    }
    argv.extend([
        "--session-id".to_string(),
        session_id.to_string(),
        "--permission-mode".to_string(),
        mode.as_claude_arg().to_string(),
        "--append-system-prompt".to_string(),
        crate::chat::HARNESS.to_string(),
        "--allowed-tools".to_string(),
        allowed.join(","),
    ]);
    if !refused.is_empty() {
        argv.extend(["--disallowed-tools".to_string(), refused.join(",")]);
    }
    if !edits.is_empty() {
        let otto = std::env::current_exe().unwrap_or_else(|_| "otto".into());
        argv.extend(["--settings".to_string(), crate::chat_edits::guard_settings(&otto)]);
    }
    argv
}

/// Every app's `grants` for a wake of `state`, in registry order.
fn app_grants(apps: &[&dyn crate::app::App], state: &RunState) -> Vec<String> {
    apps.iter().flat_map(|app| app.grants(state)).collect()
}

/// Everything up to claude's own flags, a wake's and a chat's alike: the env guard, then `env`
/// (`NAME=value`, set after the guard has cleared), the launcher with its grants, the prompt, and
/// the directories claude is told about.
fn launch(state: &RunState, launcher: &LauncherDef, env: &[String], prompt: &str) -> Vec<String> {
    // The run directory is not optional. `$OTTO_HOME` is normally outside the working directory,
    // so without this the wake cannot read its own `run.json` or write its handoff — and nobody
    // is attached to widen the grant, so the wake burns its whole deadline achieving nothing.
    // Granting all of `$OTTO_HOME` rather than just this run's directory is deliberate: repo
    // locks live in a sibling (`runs/.locks`).
    let mut dirs = vec![crate::paths::otto_home().display().to_string()];
    // The working directory too: a sandbox that hasn't opened the directory a wake starts in
    // fails before the wake does anything.
    if let Some(workdir) = crate::config::workdir_for(state) {
        dirs.push(workdir.display().to_string());
    }
    dirs.extend(state.launcher.repos.iter().cloned());
    dirs.extend(app_grants(crate::app::registered(), state));
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));

    // The guard leads, so what follows is the launcher's own command line.
    let mut argv = env_guard();
    argv.extend(env.iter().cloned());
    let mut command = launcher.command_words();
    if let Some(flag) = &launcher.grant_flag {
        // A sandbox only opens paths it was told about, so `--add-dir` alone would let claude try
        // to read a path the kernel has not made visible. The grants go before the command's
        // first `--`, where they are the sandbox's arguments and not claude's.
        let at = command.iter().position(|w| w == "--").unwrap_or(command.len());
        let grants = dirs.iter().flat_map(|d| [flag.clone(), d.clone()]);
        command.splice(at..at, grants);
    }
    argv.extend(command);
    // The prompt goes before every claude flag, `--add-dir` included — see the module doc. This
    // is the case that made the rule non-negotiable: `--add-dir` is variadic and otto always
    // passes at least one, so `claude --add-dir <home> <prompt>` fed the prompt to `--add-dir` as
    // a second directory and ran a wake with no prompt at all.
    argv.push(prompt.to_string());
    for dir in &dirs {
        argv.push("--add-dir".to_string());
        argv.push(dir.clone());
    }
    argv
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registered app's grants are added; with no apps, none are.
    #[test]
    fn an_app_s_grants_are_added() {
        let state = state();
        assert!(app_grants(&[], &state).is_empty());
        assert_eq!(app_grants(&[&crate::app::tests::Stub], &state), ["/stub/grant"]);
    }

    /// With its working directory recorded, so nothing here reads the real config's default.
    fn state() -> RunState {
        let mut state = crate::state::test_run_state("r1");
        state.launcher.workdir = Some("/w/work".into());
        state
    }

    fn claude() -> LauncherDef {
        LauncherDef { name: "claude".into(), command: "claude".into(), grant_flag: None }
    }

    fn nono() -> LauncherDef {
        LauncherDef {
            name: "nono (sandbox)".into(),
            command: "nono run --profile nolabs-ai/claude -- claude".into(),
            grant_flag: Some("--allow".into()),
        }
    }

    /// A wrapper with no `--` of its own, whose trailing arguments go to claude.
    fn wrapper() -> LauncherDef {
        LauncherDef { name: "wrapper".into(), command: "wrap".into(), grant_flag: Some("--repo".into()) }
    }

    fn all() -> [LauncherDef; 3] {
        [claude(), nono(), wrapper()]
    }

    fn joined(argv: &[String]) -> String {
        argv.join(" ")
    }

    /// argv from the launcher's own command onward. The sleep guard is there on macOS and absent
    /// everywhere else, so every position-sensitive assertion counts from here rather than from 0.
    fn launched(argv: &[String]) -> Vec<String> {
        let rest = &argv[sleep_guard().len() + env_guard().len()..];
        let assignments = rest.iter().take_while(|w| w.starts_with("OTTO_") && w.contains('=')).count();
        rest[assignments..].to_vec()
    }

    /// Where claude's own arguments start: straight after the launcher's command and grants.
    fn claude_args(argv: &[String], launcher: &LauncherDef) -> Vec<String> {
        let skip = launcher.command_words().len()
            + launcher.grant_flag.as_ref().map_or(0, |_| 2 * (2 + state().launcher.repos.len()));
        launched(argv)[skip..].to_vec()
    }

    /// A stand-in for the id the wake will be measured by.
    const SID: &str = "0f9a1c2b-3d4e-4f56-8789-abcdef012345";

    fn system_prompt(argv: &[String]) -> String {
        let i = argv.iter().position(|a| a == "--append-system-prompt").expect("a harness is passed");
        argv[i + 1].clone()
    }

    #[test]
    fn an_auto_run_is_given_its_selection_and_an_all_run_the_whole_harness() {
        crate::apps::register_for_tests();
        let _h = crate::paths::test_support::TempHome::new();
        crate::state::commands::test_init("hsel", "a goal").unwrap();
        let dir = crate::paths::run_dir("hsel").unwrap();
        crate::state::journal(&dir, "wake-started", serde_json::json!({"wake": 1})).unwrap();
        crate::state::journal(&dir, "message-sent", serde_json::json!({"message": "m1"})).unwrap();
        let mut state = crate::state::read_run("hsel").unwrap();

        let all = system_prompt(&argv(&state, &claude(), "go", SID));
        assert_eq!(all, super::super::prompt::HARNESS.as_str(), "all is the pinned harness");

        state.policy.harness = crate::state::HarnessPolicy::Auto;
        let auto = system_prompt(&argv(&state, &claude(), "go", SID));
        let expected = super::super::select::select_modules(
            &state,
            &super::super::select::Seen { journal: &[serde_json::json!({"event": "wake-started"}), serde_json::json!({"event": "message-sent"})], todo: false },
        );
        assert_eq!(expected.iter().copied().collect::<Vec<_>>(), vec!["messages"]);
        assert_eq!(auto, super::super::prompt::compose_selected(&expected));
        assert!(auto.len() < all.len());
    }

    #[test]
    fn claude_gets_the_unattended_tail() {
        let argv = argv(&state(), &claude(), "wake r1", SID);
        assert_eq!(launched(&argv)[0], "claude");
        let line = joined(&argv);
        assert!(line.contains("--permission-mode acceptEdits"));
        assert!(line.contains(&format!("--session-id {SID}")), "usage is read back by session id");
    }

    /// The reason this whole change exists: print mode bills SDK credits, and every flag that only
    /// works with `-p` went with it. A regression here is expensive and completely silent.
    #[test]
    fn no_wake_is_launched_in_print_mode() {
        for launcher in all() {
            let mut s = state();
            // Set every input that used to add a print-only flag.
            s.budget.usd = 40.0;
            s.budget.spent_usd = 1.0;
            let argv = argv(&s, &launcher, "wake r1", SID);
            let name = &launcher.name;
            assert!(!argv.iter().any(|a| a == "-p" || a == "--print"), "{name} must not print");
            for flag in ["--output-format", "--permission-prompts", "--no-session-persistence", "--max-budget-usd"] {
                assert!(!argv.iter().any(|a| a == flag), "{flag} only works with -p, so {name} must not pass it");
            }
        }
    }

    /// The prompt must precede every variadic flag. `claude --add-dir /tmp '<prompt>'` eats the
    /// prompt as a second directory and runs with none at all — exit 0, no output, nothing in the
    /// journal to explain it. Verified against a real claude in both orders.
    ///
    /// `--add-dir` is why this is a test and not a comment: otto always passes at least one, so
    /// getting the order wrong breaks *every* wake rather than only the configured ones.
    #[test]
    fn the_prompt_comes_before_every_variadic_flag() {
        for launcher in all() {
            let mut s = state();
            s.launcher.repos = vec!["/w/a".into()];
            s.permission.allowed_tools = vec!["Read".into()];
            s.permission.disallowed_tools = vec!["WebFetch".into()];
            let argv = argv(&s, &launcher, "wake r1", SID);
            let prompt = argv.iter().position(|a| a == "wake r1").expect("the prompt must be there");
            for variadic in ["--add-dir", "--allowed-tools", "--disallowed-tools"] {
                if let Some(idx) = argv.iter().position(|a| a == variadic) {
                    assert!(prompt < idx, "{}: {variadic} would swallow a prompt that follows it", launcher.name);
                }
            }
        }
    }

    /// Nothing claude parses may precede the prompt, whatever the launcher puts in front.
    #[test]
    fn the_prompt_leads_claudes_own_arguments() {
        for launcher in all() {
            let argv = argv(&state(), &launcher, "wake r1", SID);
            assert_eq!(claude_args(&argv, &launcher)[0], "wake r1", "{}", launcher.name);
        }
    }

    /// A configured launcher is its command, then the same tail claude gets on its own.
    #[test]
    fn a_configured_launcher_carries_the_same_tail() {
        let argv = argv(&state(), &nono(), "wake r1", SID);
        assert_eq!(&launched(&argv)[..3], ["nono", "run", "--profile"]);
        let dashdash = argv.iter().position(|a| a == "--").expect("the command's own --");
        assert_eq!(argv[dashdash + 1], "claude");
        assert_eq!(argv[dashdash + 2], "wake r1");
        let tail = joined(&argv[dashdash + 1..]);
        assert!(tail.contains(&format!("--session-id {SID}")));
        // Passing a mode is what stops a sandbox substituting its own, so the run's recorded
        // posture is the one that takes effect.
        assert!(tail.contains("--permission-mode acceptEdits"));
    }

    #[test]
    fn the_harness_rides_in_the_system_prompt_not_the_user_prompt() {
        let argv = argv(&state(), &claude(), "wake r1", SID);
        let idx = argv.iter().position(|a| a == "--append-system-prompt").unwrap();
        assert_eq!(argv[idx + 1], *super::super::prompt::HARNESS);
        // The cacheable prefix must not be the thing that varies per wake.
        assert!(argv.iter().any(|a| a == "wake r1"), "the prompt is its own argument");
    }

    #[test]
    fn repos_get_add_dir_and_a_sandbox_grant_before_the_double_dash() {
        let mut s = state();
        s.launcher.repos = vec!["/w/a".into(), "/w/b".into()];
        assert!(joined(&argv(&s, &claude(), "p", SID)).contains("--add-dir /w/a --add-dir /w/b"));

        let argv = argv(&s, &nono(), "p", SID);
        let line = joined(&argv);
        assert!(line.contains("--allow /w/a --allow /w/b -- claude"), "{line}");
        assert!(line.contains("--add-dir /w/a"), "claude is still told, as well as the sandbox");
    }

    /// With no `--` in the command, grants go at its end — still ahead of the prompt.
    #[test]
    fn grants_follow_a_command_without_a_double_dash() {
        let _h = crate::paths::test_support::TempHome::new();
        let mut s = state();
        s.launcher.repos = vec!["/w/a".into()];
        let argv = argv(&s, &wrapper(), "p", SID);
        let home = crate::paths::otto_home().display().to_string();
        assert_eq!(
            &launched(&argv)[..8],
            ["wrap", "--repo", home.as_str(), "--repo", "/w/work", "--repo", "/w/a", "p"]
        );
    }

    /// Discovered the hard way, by watching a real wake get `Read` denied on its own
    /// `run.json`: the run directory must always be granted, under any launcher.
    #[test]
    fn the_run_directory_is_always_granted() {
        let _h = crate::paths::test_support::TempHome::new();
        let home = crate::paths::otto_home().display().to_string();
        let c = joined(&argv(&state(), &claude(), "p", SID));
        assert!(c.contains(&format!("--add-dir {home}")), "claude wake needs its run dir");
        let n = joined(&argv(&state(), &nono(), "p", SID));
        assert!(n.contains(&format!("--allow {home}")), "a sandbox needs a grant, not only --add-dir");
    }

    /// A sandbox must open the directory a wake starts in, or the wake fails before it begins —
    /// and a directory granted twice (a repo that is also the workdir) is granted once.
    #[test]
    fn the_workdir_is_granted_once() {
        let mut s = state();
        s.launcher.repos = vec!["/w/work".into()];
        let line = joined(&argv(&s, &nono(), "p", SID));
        assert_eq!(line.matches("--allow /w/work").count(), 1, "{line}");
        assert_eq!(line.matches("--add-dir /w/work").count(), 1, "{line}");
    }

    /// A run whose launcher is no longer in the config is refused, not spawned.
    #[test]
    fn a_launcher_missing_from_the_config_is_refused() {
        let _h = crate::paths::test_support::TempHome::new();
        let mut s = state();
        assert_eq!(resolve(&s).unwrap().name, "claude");
        s.launcher.kind = "nono (sandbox)".into();
        assert!(resolve(&s).unwrap_err().to_string().contains("no launcher"));
    }

    /// A mac that falls asleep mid-wake kills the child and burns the deadline for nothing, so
    /// the launcher — any one — runs under `caffeinate`. Elsewhere there is nothing to wrap.
    #[test]
    fn a_mac_is_kept_awake_for_the_length_of_the_wake() {
        for launcher in all() {
            let argv = argv(&state(), &launcher, "wake r1", SID);
            if cfg!(target_os = "macos") {
                assert_eq!(&argv[..3], ["caffeinate", "-i", "-s"], "{} must not let the mac sleep", launcher.name);
                assert_eq!(launched(&argv)[0], launcher.command_words()[0], "the launcher follows the guards");
            } else {
                assert_ne!(argv[0], "caffeinate", "caffeinate is macOS-only");
            }
        }
    }

    /// A key in the environment of whoever started the wake would move it off the subscription,
    /// and a Claude Code session's own variables would follow it into a process that outlives it.
    /// Cleared ahead of every launcher, so a launcher can still set them again on purpose.
    #[test]
    fn a_wake_does_not_inherit_an_api_key_or_the_session_that_started_it() {
        for launcher in all() {
            let argv = argv(&state(), &launcher, "wake r1", SID);
            let at = argv.iter().position(|w| w == "env").expect("the env guard is there");
            let launcher_at = argv.len() - launched(&argv).len();
            assert!(at < launcher_at, "{}: the guard runs before the launcher", launcher.name);
            let cleared: Vec<&str> =
                argv[at + 1..launcher_at].chunks(2).filter(|pair| pair[0] == "-u").map(|pair| pair[1].as_str()).collect();
            for var in ["ANTHROPIC_API_KEY", "CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_MESSAGING_TOKEN", "OTTO_CHAT"] {
                assert!(cleared.contains(&var), "{}: {var} must be cleared", launcher.name);
            }
        }
    }

    #[test]
    fn a_wake_is_told_its_run() {
        let argv = argv(&state(), &claude(), "wake r1", SID);
        assert!(argv.contains(&"OTTO_RUN_ID=r1".to_string()), "{argv:?}");
        // The tail only: other tests move OTTO_HOME while this one runs.
        assert!(argv.iter().any(|w| w.starts_with("OTTO_RUN_DIR=") && w.ends_with("/runs/r1")), "{argv:?}");
        let chat = chat_argv(&state(), &claude(), "about r1", SID, true, &[]);
        assert!(!chat.iter().any(|w| w.starts_with("OTTO_RUN_ID=")), "a chat is not a wake: {chat:?}");
    }

    /// The sandbox wrapper names each session's profile by it, and reads nothing past
    /// its `--`: so a wake and a chat each tell it their session, after the guard and before the launcher,
    /// the same id claude is given.
    #[test]
    fn a_wake_and_a_chat_tell_the_launcher_their_session() {
        for line in [argv(&state(), &nono(), "wake r1", SID), chat_argv(&state(), &nono(), "about r1", SID, true, &[])] {
            let set = line.iter().position(|w| *w == format!("OTTO_SESSION_ID={SID}")).unwrap_or_else(|| panic!("{}", joined(&line)));
            let cleared = line.iter().rposition(|a| a == "-u").unwrap();
            let launcher = line.iter().position(|a| a == "nono").unwrap();
            assert!(cleared < set && set < launcher, "{}", joined(&line));
            assert_eq!(line[line.iter().position(|a| a == "--session-id").unwrap() + 1], SID);
        }
    }

    /// Really cleared, by the `env` a wake runs under — not just named on the command line.
    #[test]
    fn the_env_guard_clears_what_it_names() {
        let mut env = std::collections::HashMap::new();
        env.insert("ANTHROPIC_API_KEY".to_string(), "sk-not-a-real-key".to_string());
        env.insert("OTTO_KEPT".to_string(), "kept".to_string());
        let mut command = env_guard();
        command.extend(["sh", "-c", "printf '%s|%s' \"${ANTHROPIC_API_KEY:-cleared}\" \"$OTTO_KEPT\""].map(String::from));
        let refs: Vec<&str> = command.iter().map(String::as_str).collect();
        let out = crate::exec::Exec::exec(&mut crate::exec::RealExec, &refs, Some(&env), std::time::Duration::from_secs(10));
        assert_eq!(out.stdout, "cleared|kept", "everything else passes through");
    }

    /// A chat runs where the run's wakes run — the same launcher, sandbox and grants — with the
    /// prompt still ahead of every variadic flag, and nothing of print mode.
    #[test]
    fn a_chat_goes_under_the_runs_launcher_with_the_prompt_first() {
        for launcher in all() {
            let mut s = state();
            s.launcher.repos = vec!["/w/a".into()];
            let argv = chat_argv(&s, &launcher, "about r1", SID, true, &[]);
            let name = &launcher.name;
            let prompt = argv.iter().position(|a| a == "about r1").expect("the prompt must be there");
            for variadic in ["--add-dir", "--allowed-tools", "--disallowed-tools"] {
                let idx = argv.iter().position(|a| a == variadic).unwrap_or_else(|| panic!("{name}: {variadic}"));
                assert!(prompt < idx, "{name}: {variadic} would swallow a prompt that follows it");
            }
            assert!(!argv.iter().any(|a| a == "-p" || a == "--print"), "{name}: a chat must not print");
            let words = launcher.command_words();
            let at = argv.iter().position(|a| a == &words[0]).expect("the launcher is there");
            assert_eq!(&argv[at..at + words.len().min(2)], &words[..words.len().min(2)], "{name}");
            if launcher.grant_flag.is_some() {
                assert!(joined(&argv).contains("/w/a"), "{name}: the repo is granted to a chat as to a wake");
            }
        }
    }

    /// Someone is at the keyboard: no `caffeinate`, otto's own reads pre-approved and no tool a wake
    /// was pre-approved for. Edit and Write are refused whatever the mode, on top of
    /// anything the run refuses.
    #[test]
    fn a_chat_asks_first_and_can_not_edit() {
        let mut s = state();
        s.permission.allowed_tools = vec!["Bash".into()];
        s.permission.disallowed_tools = vec!["WebFetch".into(), "Write".into()];
        let argv = chat_argv(&s, &claude(), "about r1", SID, true, &[]);
        assert_ne!(argv[0], "caffeinate", "a person is there; nothing needs keeping awake");
        let line = joined(&argv);
        assert!(line.contains("--disallowed-tools Edit,Write,NotebookEdit,WebFetch"), "{line}");
        let idx = argv.iter().position(|a| a == "--allowed-tools").unwrap();
        assert_eq!(argv[idx + 1], crate::chat::READS.join(","), "only otto's reads, not a wake's pre-approvals");
        assert!(!argv[idx + 1].contains("otto note *)"), "with a terminal, leaving a note is the person's to approve");
        assert!(line.contains(&format!("--session-id {SID}")), "what a chat used is read back by session id");
        let idx = argv.iter().position(|a| a == "--append-system-prompt").unwrap();
        assert_eq!(argv[idx + 1], crate::chat::HARNESS, "a chat is told it is a chat, not a wake");
    }

    /// A run whose chats may edit a folder: Edit and Write aren't refused, each passes the guard
    /// hook first, the folder is one claude is told about, and the rest stays as it was — otto's
    /// reads only, and whatever the run itself refuses.
    #[test]
    fn a_chat_with_folders_edits_through_the_guard() {
        let mut s = state();
        s.permission.disallowed_tools = vec!["WebFetch".into()];
        let folder = std::path::PathBuf::from("/work/threads/srx");
        let argv = chat_argv(&s, &claude(), "about r1", SID, true, std::slice::from_ref(&folder));
        let line = joined(&argv);
        assert!(line.contains("--disallowed-tools WebFetch"), "the run's own refusals stand: {line}");
        assert!(!line.contains("Edit,Write"), "{line}");
        assert!(line.contains("--add-dir /work/threads/srx"), "{line}");
        let idx = argv.iter().position(|a| a == "--settings").expect("the guard is passed");
        let settings: serde_json::Value = serde_json::from_str(&argv[idx + 1]).unwrap();
        assert!(settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap().ends_with("' chat-guard"));
        let prompt = argv.iter().position(|a| a == "about r1").unwrap();
        let add_dir = argv.iter().rposition(|a| a == "--add-dir").unwrap();
        assert!(prompt < add_dir, "the prompt stays before every --add-dir");
        // Without folders, nothing of it.
        let plain = chat_argv(&s, &claude(), "about r1", SID, true, &[]);
        assert!(!plain.iter().any(|a| a == "--settings"));
        assert!(joined(&plain).contains("--disallowed-tools Edit,Write,NotebookEdit,WebFetch"));
    }

    /// With no terminal nobody can approve a note, so the chat may leave one — the harness says only
    /// when the question asks.
    #[test]
    fn a_chat_with_no_terminal_may_leave_a_note_unasked() {
        let argv = chat_argv(&state(), &claude(), "about r1", SID, false, &[]);
        let idx = argv.iter().position(|a| a == "--allowed-tools").unwrap();
        assert!(argv[idx + 1].ends_with(",Bash(otto note *)"), "{}", argv[idx + 1]);
    }

    /// A person at the chat — the web page's panel, a terminal — gets auto mode, so a look round the
    /// run doesn't stop for approval at every command; one question answered with no terminal stays
    /// manual, so what isn't pre-approved is refused.
    #[test]
    fn a_chat_with_a_person_at_it_opens_in_auto_mode() {
        let attended = joined(&chat_argv(&state(), &claude(), "about r1", SID, true, &[]));
        assert!(attended.contains("--permission-mode auto"), "{attended}");
        let folder = std::path::PathBuf::from("/work/threads/srx");
        let editing = joined(&chat_argv(&state(), &claude(), "about r1", SID, true, std::slice::from_ref(&folder)));
        assert!(editing.contains("--permission-mode auto"), "{editing}");
        let unattended = joined(&chat_argv(&state(), &claude(), "about r1", SID, false, &[]));
        assert!(unattended.contains("--permission-mode manual"), "{unattended}");
    }

    /// `OTTO_CHAT` is set after the guard has cleared it — so a chat has it, whatever started it —
    /// and before the launcher, so it reaches claude and every `otto state` claude runs.
    #[test]
    fn a_chat_is_marked_after_the_guard_and_before_the_launcher() {
        let chat = chat_argv(&state(), &nono(), "about r1", SID, true, &[]);
        let set = chat.iter().position(|a| a == "OTTO_CHAT=r1").expect("the chat is marked with its run");
        let cleared = chat.iter().rposition(|a| a == "-u").unwrap();
        let launcher = chat.iter().position(|a| a == "nono").unwrap();
        assert!(cleared < set && set < launcher, "{}", joined(&chat));
        assert!(!argv(&state(), &nono(), "wake r1", SID).iter().any(|a| a.starts_with("OTTO_CHAT=")), "a wake is never marked");
    }

    #[test]
    fn tool_lists_are_comma_joined_when_present() {
        let mut s = state();
        s.permission.allowed_tools = vec!["Bash(git *)".into(), "Read".into()];
        s.permission.disallowed_tools = vec!["WebFetch".into()];
        let line = joined(&argv(&s, &claude(), "p", SID));
        assert!(line.contains("--allowed-tools Bash(git *),Read"));
        assert!(line.contains("--disallowed-tools WebFetch"));
    }
}
