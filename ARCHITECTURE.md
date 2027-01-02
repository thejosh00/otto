# otto — architecture

Last checked against: `a4004ab` plus the witness's reports (change-witness M2) on 2027-01-02

## Purpose and boundaries

otto is a Rust CLI that keeps a Claude Code skill, runbook or goal working for days as a **run**:
state on disk, short-lived **wakes** (one non-interactive `claude` each), **gates** that wait for
the person's answer, an inbox, and **changes** (code handed back). Once the person approves a
change, a system run, the **lander**, asks for it to be landed and otto itself pushes it to the
base branch, outside any wake. Reasoning: `DESIGN.md` (§1–4) and `workflows/land-flow.md`;
vocabulary: `docs/concepts.md`.

**Out of scope:** doing the work itself (otto contributes durability, not doing); a daemon that
owns a run; deciding *whether* code lands (the person does, per version); any login or
multi-user access to the web UI.

## Components and data flow

```mermaid
flowchart LR
  person[You: CLI / browser] --> cli[otto CLI]
  person --> serve[otto serve, 127.0.0.1]
  launchd[launchd ~5 min] --> poke[otto poke]
  poke -->|check script, then spawn| wake[otto wake -> sandboxed claude]
  wake -->|otto state| state[(~/.otto/runs/id)]
  cli --> state
  serve --> state
  serve -->|the chat panel, on a pty| chat[otto chat -> claude]
  chat -->|reads, and otto note| state
  lander[lander wake, land-flow] -->|request-land| req[(land request in its run)]
  req -->|changes app: after the wake, or poke's pass| step[landing step: otto, no model]
  appr[(~/.otto/approvals)] --> step
  step -->|git push to the base| git[(remote)]
  step -->|otto repository only| inst[install.sh, as you]
  poke -->|a wake's live-tests request| live[live-tests runner, outside the sandbox]
  poke -->|claude --version changed| contract[otto contract run: live haiku sessions, unsandboxed]
  poke -->|long since the last pass| gapn[gap line + one notification]
```

| Component | Where | Does |
|---|---|---|
| CLI entry | `src/main.rs`, `src/cli.rs` | clap surface; registers the apps, the platform and the runner first thing in `main`; person commands in `src/human.rs`, their data in `src/core.rs` |
| Kernel crate | `crates/otto-kernel/` (`crates/otto-kernel/src/lib.rs`) | state, events, wake, poke, sandbox, paths, config, runner, platform, contract; the `otto` binary links it. It names no app: it doesn't depend on the binary's crate (`crates/otto-kernel/Cargo.toml`), so it reaches apps only through `trait App` and what `main` registers |
| State writer | `crates/otto-kernel/src/state/mod.rs`, `crates/otto-kernel/src/state/ops.rs`, `crates/otto-kernel/src/state/commands.rs` | the only writer of run state: lock, atomic rewrite, journal |
| Wake | `crates/otto-kernel/src/wake/mod.rs`, `crates/otto-kernel/src/wake/launcher.rs`, `crates/otto-kernel/src/wake/contract.rs` | one wake, then validates the stopping-point contract |
| Handoff | `crates/otto-kernel/src/handoff.rs`, `crates/otto-kernel/src/state/commands.rs` | the sections every handoff has; `otto state handoff` refuses an empty handoff, one missing a section, one over the cap, or one whose `Where this is` or `Needs` uses otto's own words (`crates/otto-kernel/src/plain.rs`), and keeps the last one; `--section NAME` replaces one section's body, refused when `handoff.md` still dates from before this wake started (write it whole first) or has no such section |
| Poke | `crates/otto-kernel/src/poke.rs`, `src/launchd.rs` | spawns due wakes, reaps, kills past deadline; runs check scripts; a check that reported a change or an error isn't asked again until the wake it called for starts (`check_owes_wake`); runs each app's `before_poke` and `poke_pass` (the changes app's is the backstop for the landing step and for realdiff); starts the claude contract when claude's version changed |
| Poke gap notice | `crates/otto-kernel/src/poke.rs` (`gap_lines`), `crates/otto-kernel/src/notify.rs` (`gap`), `crates/otto-kernel/src/logs.rs` | a pass 30 minutes or more after the last one in poke's log writes a gap line and posts one notification ("poke was down …"); nothing is remembered but that line |
| Sandbox | `crates/otto-kernel/src/sandbox.rs`, `crates/otto-kernel/src/sandbox_switch.rs`, `src/sandbox_report.rs` | Seatbelt wrapper and generated profile a wake can't take off, also used for a run's check script; `otto sandbox observe/enforce/off` set a run's sandbox record and `report` reads what a sandbox refused; opens the working directory's `.claude/settings.json` and `settings.local.json` for reading only, and seeds each run's `.claude.json` with its folders and `$OTTO_HOME` trusted; reads claude's sign-in from the Keychain |
| Runner and platform | `crates/otto-kernel/src/runner.rs`, `crates/otto-kernel/src/platform.rs` | traits the binary registers: `runner::Claude` builds the flags for wakes and chats (prompt first, then directories and flags), with config.json's `model` and `effort` unless the launcher's own command sets them (`model_for` in `crates/otto-kernel/src/config.rs`, which names those two flags to look for them). The contract's sessions (`crates/otto-kernel/src/contract.rs`) and the sign-in renewal (`RENEW_ARGV` in `crates/otto-kernel/src/sandbox.rs`) write their own claude flags; `platform::MacOs` is `caffeinate`, `osascript` and `launchctl`. Reasoning: `plans/v3.md` (Phase 5) |
| Claude contract | `crates/otto-kernel/src/contract.rs` | `otto contract run` checks four things otto assumes of the installed claude, each in a live `--model haiku` session (a exits by itself, b `--add-dir` swallows a prompt after it, c the transcript is where the runner looks, d a token on fd 3 signs in); `otto contract status` reads the result; poke starts `run --background` once per new `claude --version`, and a failure notifies; a run whose checks couldn't all run (NotRun, e.g. no sign-in) notifies "couldn't run" and records no `last`, so the next poke retries it; refused from a wake or a chat (I32); `OTTO_CONTRACT=off` in poke's environment turns off poke's start of it and nothing else (no version read, nothing started or recorded; `otto contract status` says so), and otto's tests set it (`tests/support`) |
| Changes | `src/apps/changes/mod.rs`, `src/apps/changes/command.rs` | the changes app: versions, approving, what the lander may claim and say; `submit --commit` commits a change's worktree for a wake whose own commit is refused. Hooks: `after_wake` runs the landing step, then realdiff; `before_poke` makes the system agents; `poke_pass` is the backstop for both, and starts a realdiff its wake left waiting, detached; `at_done` warns of changes still open |
| Realdiff | `src/apps/changes/realdiff.rs` | "Your data": for a repository turned on (`otto config project <repo> --realdiff on`, config.json `realdiff`) whose package.json has a `realdiff` script, an author's new version is marked pending on submit. After the wake otto asks again before anything runs, because the run's index (which names the repository and the base) is the wake's to write: the repository must be listed in config.json now (else "not run"), and the base must be a commit on the repository's base branch as otto resolves it (else "base can't be compared"). Then it checks out base and head under `$OTTO_HOME/realdiff/<run>-<n>/v<k>/`, runs `bun install --frozen-lockfile --ignore-scripts` in each with a cleared environment (only `HOME`, `PATH`, `TMPDIR`, `USER`, `LOGNAME`, `BUN_INSTALL` and `BUN_INSTALL_CACHE_DIR`, when set: `INSTALL_ENV`), and runs **base's** `bun run realdiff` from base's checkout (a base with no `realdiff` script runs nothing; head is only an argument); it keeps `summary.txt` as the version's text evidence and the counts on the version; `detail/` stays there, swept after 14 days. So a change stacked on an unlanded branch isn't compared until it sits on the base branch, the change that first adds the script isn't compared, and one that edits it is compared by the old one. Never on a landing; never decides anything (I33) |
| Witness reports | `src/apps/changes/witness.rs` | a run that never saw the author at work files what it found on a version (`otto state change witness`); `otto changes show` prints the report of the one run a person named (`otto changes witness <run>`, kept in `changes-witness`), apart from the author's words. Nothing that approves, checks or lands reads it (I35) |
| Approvals | `src/apps/changes/approvals.rs` | the person's approval, one record per change, kept outside the run; the authority for what lands, where and how |
| Landing step | `src/apps/changes/landing.rs`, `src/apps/changes/landing/install.rs` | otto, with no model, run from the changes app's hooks: judges the lander's request against the approval on record, then pushes and records the landing; after a landing on the otto repository only, clones the landed commit and runs its `install.sh`, one landing at a time (one made meanwhile waits, and only the newest waiting is installed), which, over an existing install, first rehearses the new build on a copy of the otto home (`scripts/rehearse.sh`) and stops before replacing anything if it refuses; the replaced binary and config are kept for a manual `./install.sh --rollback` (nothing rolls back automatically) |
| Authorization and repo locks | `crates/otto-kernel/src/state/authorize.rs`, `crates/otto-kernel/src/state/locks.rs` | gates that authorize outward actions; one owner per repo |
| System agents | `src/apps/changes/agents.rs`, `workflows/land-flow.md` | the lander (asks for landings; opens, updates and merges pull requests) and babysitter |
| Web UI | `src/server/mod.rs`, `src/server/handlers.rs` | review/approve page; Host and Origin checks |
| Chat panel | `src/server/chats.rs`, `src/server/pty.rs`, `web/vendor/` | one live `otto chat` per run on a pseudo-terminal, over a websocket to xterm.js in the page |
| Live tests | `src/live_tests.rs` | an app (`LiveTests`); a wake asks (`otto state live-tests`); poke starts `otto live-tests run` detached, which clones the commit and runs its `test/live.sh` under the run's profile with the person's token; [sandboxing guide](docs/guides/sandboxing.md#live-tests-from-inside-a-sandboxed-run) |
| App interface and registry | `crates/otto-kernel/src/app.rs`, `src/apps/mod.rs`, `src/apps/feedback.rs`, `src/apps/outputs.rs`, `src/apps/messages.rs` | `trait App`: hooks, each empty by default, that the kernel calls after its own work at its app places (a wake's modules, the progress mark, `set_status`, `notify::pass`, a completed wake, `after_wake`, `before_poke`, `poke_pass`, `at_done`, a gate's `--about` and its answer); `apps::APPS` registers five apps, in order: changes, feedback, outputs, messages and `LiveTests` |
| Journal events | `crates/otto-kernel/src/event.rs`, `src/apps/mod.rs`, `src/testdata/events.golden.jsonl` | the kernel's `event::Event` carries `apps::AppEvent` (the feedback, outputs, messages, changes and chat events) untagged in its `App` variant; the golden file holds every event's exact bytes (I30) |
| Paths and config | `crates/otto-kernel/src/paths.rs`, `crates/otto-kernel/src/config.rs` | `$OTTO_HOME` layout, run ids, `config.json`, `contract.json` |
| Wake and chat instructions | `harness/wake/*.md` (compiled in by `crates/otto-kernel/src/wake/prompt.rs`), `harness/chat.md` (`src/chat.rs`), `skills/` | what a wake, or a chat, is told |

## Where state lives

Layout in `docs/concepts.md` ("Where everything lives"); model in `DESIGN.md` §6.

| State | Where | Survives a crash? | Backed up? |
|---|---|---|---|
| Run record | ~/.otto/runs/ID/run.json | yes: temp file + fsync + rename + dir fsync (`crates/otto-kernel/src/state/mod.rs`) | no |
| Journal | runs/ID/journal.jsonl | append-only, fsynced (Unverified for every writer) | no |
| Gates, notes, outputs, changes | runs/ID/gates/, outputs/, changes/ | written through `otto state` | no |
| Repo locks | ~/.otto/runs/.locks/ | yes: flock-guarded files | no |
| Machine config | ~/.otto/config.json | atomic, concurrent edits kept | no |
| Witness reports | runs/WITNESS/witness/RUN-N/vK/ (`report.md`, `evidence/`), in the run that filed it, never the change's; who is named: ~/.otto/changes-witness | put together in `.vK.partial`, then renamed; one left behind is replaced by the next filing | no |
| Approvals | ~/.otto/approvals/RUN/N.json | written before the run's index says approved (`src/apps/changes/mod.rs`) | no |
| Landing results, scratch repositories, install logs | ~/.otto/landings/; rehearsal log ~/.otto/logs/rehearsal.log; replaced build `otto.previous` (+ `.config.json`) beside the binary | the result is written before the push; an unrecorded push is recorded, not repeated (I19) | no |
| Realdiff claims, `done` markers, summaries and data diffs | ~/.otto/realdiff/RUN-N/vK/ (`claimed`, `done`, `out/summary.txt`, `out/detail/`); the base and head checkouts beside them are removed after each run | a claim whose run died goes stale after 3 hours and poke starts it again; swept once 14 days old, after any run's wake. `detail/` holds the person's data and every wake can read it (Unverified) | no |
| Live-test requests, results, logs | runs/ID/live-tests/N/ (`request.json`, `result.json`, `output.log`, `logs/`), token scrubbed; the checkout is ~/.otto/live-tests-checkouts/ID-N, closed to every wake, removed after | Unverified; a runner that died is settled `failed` by poke | no |
| Sandbox records, caches, Claude folders | ~/.otto/sandbox/runs/ID.json, sandbox/caches/ID, sandbox/claude/ID | Unverified | no |
| Claude contract result | ~/.otto/contract.json (`contract_path` in `crates/otto-kernel/src/paths.rs`): last run, version it last passed on, a `running` record | temp file + rename, no fsync (`crates/otto-kernel/src/contract.rs`); a stale `running` record stops holding a version back after 15 minutes | no |

No schema migrations: old records are read forward. `$OTTO_HOME` overrides ~/.otto. A sandboxed
wake can't write `approvals/`, `landings/` or `sandbox/` beyond its own caches and Claude folder.

## Trust boundaries

| Actor | Gets in by | Can | Can't |
|---|---|---|---|
| You | terminal (`otto …`), web page on 127.0.0.1 | answer gates, approve a change version, edit config, turn a run's sandbox on or off (`otto sandbox observe/enforce/off`) | — |
| A wake | spawned by poke; `claude` with a state token on a descriptor, sandboxed when its launcher goes through the wrapper | write its own run via `otto state`, work in granted repos, submit changes (with `--commit`, otto runs `git add --all` and `git commit` in the change's worktree for it); say its own change's pull request merged (`otto state change merged`), which otto takes when the change has a pull request on record, the sha is on its base, and one of its versions is on base by head or patch-id (I31; a forged index is in Unverified); when sandboxed, read (not write) its working directory's `.claude/settings.json` and `settings.local.json`, and start with its folders and `$OTTO_HOME` trusted in its own seeded `.claude.json` | when sandboxed: write other runs, config, approvals, landings, sandbox records, git hooks, the person's ~/.claude, credentials; nor, sandboxed or not, run `otto sandbox observe/enforce/off` (refused from any wake or chat) or `otto contract run` (refused, exit 2, before any token is read; I32) |
| The lander | a system run named in `config.json` | ask for an approved version to be landed (`request-land`); open, update and merge pull requests, and record one merged (`merged`, as the babysitter and a change's own run also may); send an approved change back to its author (`bounce`), as `workflows/land-flow.md` says to when its own permission check denies a lease push; clean up | push to a base branch through otto, or record a direct landing: `landed` is refused; get pull-request changes when it is sandboxed (they need `gh`) |
| The landing step | otto itself, after the lander's wake and from poke; not sandboxed | push the approved commit, or a clean rebase of it, to the base the approval names; start `install.sh` after a landing on the otto repository | follow the request's or the index's repository, base or remote; run the repository's hooks, ssh command or credential helper |
| The realdiff step | otto itself, after a wake and from poke (`otto state change realdiff`, refused from inside a wake); not sandboxed; base's script has your environment, the installs only the names in `INSTALL_ENV` | check out a base and a head of a repository config.json's `realdiff` lists now, run `bun install --frozen-lockfile --ignore-scripts` in each, and run base's `realdiff` script from base's checkout, when base is a commit on that repository's base branch | follow the index's repository when config.json doesn't list it, or the index's base when it isn't on the base branch; run head's `realdiff` script, a lifecycle script of either install, or anything else from the version under review outside base's script (I33). What base's script does with head is the repository's own (Unverified) |
| `install.sh` | started by the landing step from a clone of the landed commit | run as you, unsandboxed, detached in its own session (`start` in `src/apps/changes/landing/install.rs` spawns `/bin/sh`, not `sandbox-exec`) | run after a merged pull request, or for a repository that isn't the linked otto checkout |
| The live-tests runner | started by poke for any `request.json` in a run's `live-tests/`, which the run's wake writes | run `test/live.sh` at the head of a change version the run submitted, from one of the run's own repos, under the run's profile plus its own checkout, with the person's token in `CLAUDE_CODE_OAUTH_TOKEN` | run another repo, a commit no submitted version has as its head, or under a record in report (observe) mode; check out inside the run directory; run the tests in `ELSEWHERE`; leave the token in its files (scrubbed) |
| The contract runner | `otto contract run` from your terminal (refused from a wake or a chat: I32), or started detached by poke (`--background`) when `claude --version` differs from the version the contract last passed and last ran on | run the installed claude as you, unsandboxed, in live haiku sessions (they cost tokens): sessions a–c with your real HOME and its sign-in (only `OTTO_HOME` and the working directory are scratch); session d with a scratch HOME and `CLAUDE_CONFIG_DIR`, the Keychain token (read through the sandbox's reader) handed on fd 3 with `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR=3` | put the token in a check's detail (tested); print, log or write it (its own account; see Unverified) |
| Check scripts | run by poke before a wake, under the run's sandbox profile when the run has a sandbox record; as you when it has none | read, report change/no change, write inside their own run | run at all when the run disagrees with its sandbox record; use `otto state` (documented only, I16) |
| A web chat | started by `otto serve` on a pseudo-terminal when the page opens the chat panel: `otto chat`, as you | what a terminal `otto chat` can: read; leave a note (the harness says only once you agree its wording; in auto mode no prompt enforces that); run shell commands in auto mode, as an attended chat (below); edit a named folder, as a chat with a folder (below) | write run state (`OTTO_CHAT`), Edit or Write elsewhere; run `otto sandbox observe/enforce/off` or `otto contract run` (refused, I21, I32); outlive the server, which hangs every chat up before it exits |
| A chat with a folder | `otto chat`, in a terminal or the panel, about a run the person named folders for (`otto chat-edits`) | edit inside those folders without asking (I24); while open, hold the run's wake lock (I26) | edit outside them, through `..`, a link, or into `.git` (I24); write run state; open while a wake works (it only reads); name, widen or undo its own folders' changes (I25, I28); leave no record of what it changed (I27). Shell commands aren't held to the folders: an attended chat (terminal or panel) runs in `--permission-mode auto`, so one auto mode lets through runs unasked and can write anywhere; only an unattended chat (a question, no terminal) is manual, and refuses all but otto's reads and `otto note` |
| The network | `otto serve` binds 127.0.0.1 only, no login | requests whose Host is 127.0.0.1/localhost and its port (every request); a write (not GET/HEAD) only as JSON and with no Origin or this page's, so a JSON POST without Origin passes and any local process that can connect can approve; a websocket upgrade only with this page's Origin, which it must carry | DNS-rebinding, a form or other non-JSON write, a write with another site's Origin, or another site's websocket into a chat; be reached from a sandboxed wake on any port a serve was running on when the wake's profile was built, `--port 0` included (each serve records `$OTTO_HOME/serve/<pid>.port`, I20) |

Secrets: the wake's state token arrives on a file descriptor, not argv/env (`tests/sandbox.rs`);
credentials read as nothing inside the sandbox (`docs/guides/sandboxing.md`), except the live-tests
runner, which hands claude's token to `test/live.sh` at a submitted version's head from the run's own repo (`src/live_tests.rs`, I29), and
the contract runner, which reads the Keychain token for session d (`token_for_d`) and hands it on fd 3 to
the claude binary (`session` in `crates/otto-kernel/src/contract.rs`) — only `claude` on PATH, and only outside a run or chat (I32); the
Keychain stand-in `OTTO_TEST_KEYCHAIN_JSON_FILE` and the `--claude`/`OTTO_CONTRACT_CLAUDE` overrides exist only in tests and `test-support` builds; its sessions a–c run unsandboxed
with the person's real HOME, so their own sign-in. A sandboxed wake can't renew `claude`'s sign-in, so
otto first checks it will last the wake (`crates/otto-kernel/src/wake/mod.rs`).

## Invariants

† marks a test that returns early, asserting nothing, when it can't enter a sandbox
(`can_nest()` in `tests/sandbox.rs` is false, as inside a sandboxed wake); it still passes.

| # | Invariant | Enforced by |
|---|---|---|
| I1 | Approving binds to the version the person saw; a stale version is refused | `src/apps/changes/mod.rs`: `approving_a_version_that_is_no_longer_the_latest_is_refused`, `approving_needs_a_lander_and_binds_to_the_version` |
| I2 | Approving several is all-or-nothing | `tests/approve_many.rs`: `a_stale_version_anywhere_in_the_list_approves_nothing` |
| I3 | The web page approves only the version it showed | `src/server/mod.rs`: `approving_from_the_page_needs_the_version_it_showed` |
| I4 | Only the lander claims a change, and only what was approved passes its check; the lander's own `landed` is refused for a direct change and the landing step records it | `src/apps/changes/mod.rs`: `only_the_lander_lands_and_it_lands_what_was_approved` |
| I5 | An outward push needs an answered gate for the same head | `crates/otto-kernel/src/state/authorize.rs`: `check_authorized_fails_on_head_mismatch_or_missing` |
| I6 | A change's new commit needs `--evidence` or `--no-evidence <reason>` | `tests/change_evidence.rs`: `a_new_commit_with_neither_flag_is_refused_with_nothing_written` |
| I7 | One repo lock has exactly one winner | `crates/otto-kernel/src/state/locks.rs`: `concurrent_locks_on_one_repo_have_exactly_one_winner` |
| I8 | Run ids and config edits are race-safe | `crates/otto-kernel/src/paths.rs`: `concurrent_claims_leave_last_id_at_the_highest`; `crates/otto-kernel/src/config.rs`: `concurrent_edits_keep_every_change` |
| I9 | State writes are atomic; readers never see a partial write | `crates/otto-kernel/src/state/mod.rs`: `concurrent_reads_never_see_a_partial_write` |
| I10 | The wake lock is taken before state is read | `crates/otto-kernel/src/wake/mod.rs`: `the_wake_lock_is_taken_before_the_state_is_read` |
| I11 | A wake can't write state past its own run | `tests/sandbox.rs`: `otto_state_past_its_own_run_can_not_be_written` † |
| I12 | A run edited past its sandbox record starts nothing | `tests/sandbox.rs`: `a_run_edited_past_its_record_starts_nothing_until_it_agrees` |
| I13 | Git hooks and config can't be written from a wake | `tests/sandbox.rs`: `git_hooks_and_config_can_not_be_written` † |
| I14 | The web server refuses other websites (Host/Origin) | `src/server/mod.rs`: `other_websites_are_refused` |
| I15 | otto's landing step, not the lander, pushes to a base branch; a sandboxed lander can ask and can't push | `tests/landing.rs`: `an_approved_change_is_pushed_by_the_step_after_the_wake_and_only_once`; `tests/sandbox.rs`: `a_sandboxed_lander_can_ask_for_a_landing_and_not_do_one` †. **Unenforced** for a wake that isn't sandboxed |
| I16 | A check script can't write outside its run; it has no `otto state` access | first half, only for a run with a sandbox record: `tests/sandbox.rs`: `a_check_can_not_write_outside_its_run` †. **Unenforced** otherwise: `otto state` is documented, no test found, and a check can write its own run's files |
| I17 | Only the approved commit, or a clean rebase with the same patch-id, is pushed, to the repository and base on the approval record, never forced | `tests/landing.rs`: `an_unapproved_change_and_another_patch_are_refused_with_why`, `a_base_and_repository_forged_in_the_index_are_not_followed`, `a_moved_base_is_not_forced_and_the_clean_rebase_lands` |
| I18 | Nothing a wake planted in the repository runs during, or redirects, the push | `tests/landing.rs`: `nothing_a_wake_planted_in_the_repository_runs_or_redirects_the_push`, `the_repositorys_ssh_command_is_not_run_for_an_ssh_remote`, `the_repositorys_credential_helper_is_not_run_for_an_http_remote` |
| I19 | A push happens once | `tests/landing.rs`: `an_approved_change_is_pushed_by_the_step_after_the_wake_and_only_once`, `a_push_that_was_never_recorded_is_recorded_and_not_pushed_again`, `a_parent_killed_after_the_request_leaves_it_for_poke_to_land_once` |
| I20 | A sandboxed wake can't write an approval | `tests/sandbox.rs`: `no_record_opens_the_persons_approvals` †, `a_wake_can_not_approve_its_own_change` †, `a_serve_on_any_port_is_closed_to_a_wake` †; `crates/otto-kernel/src/paths.rs`: `a_port_file_whose_serve_is_dead_is_ignored_and_pruned`. **Unenforced** for a wake that isn't sandboxed, and for a serve started after the wake began (its profile was already built) |
| I21 | `otto sandbox observe/enforce/off` are the person's alone (`report`, which only reads, isn't refused) | `tests/sandbox_commands.rs`: `none_of_them_runs_from_a_wake_or_a_chat`; `tests/sandbox.rs`: `the_sandbox_commands_can_not_be_run_from_inside` † |
| I23 | A chat's websocket opens only from this page | `src/server/mod.rs`: `a_websocket_opens_only_from_this_page`; `tests/web_chat.rs`: `a_chat_in_the_page_is_otto_chat_on_a_terminal_and_ends_in_the_journal` |
| I24 | A chat edits only inside the folders the person named for its run | `src/chat_edits.rs`: `the_guard_allows_inside_the_folder_only`, `the_guard_does_not_follow_a_link_out`, `the_guard_refuses_what_it_cannot_tell`; `tests/chat_guard.rs`: `a_chat_with_a_folder_edits_there_through_the_guard_and_nowhere_else`; `tests/live_chat_edits.rs` (live). **Unenforced** for a shell command in an attended chat, which runs in auto mode: what auto mode lets through runs unasked (`src/chat.rs`: `a_chat_with_a_person_at_it_opens_in_auto_mode`); an unattended chat is manual and refuses it |
| I25 | What a run's chats may edit is the person's to name; refused from a wake or a chat | `src/chat_edits.rs`: `changing_them_is_refused_from_a_wake_or_a_chat`, `too_much_or_the_wrong_place_is_refused`. **Unenforced** for a wake that isn't sandboxed, which can write the record |
| I26 | A chat that may edit and a wake of its run never work at once; poke never kills the chat | `src/chat.rs`: `a_chat_that_may_edit_holds_back_its_wakes_until_it_ends`, `a_chat_opened_while_a_wake_works_only_reads`; `crates/otto-kernel/src/poke.rs`: `a_lock_a_chat_holds_is_waited_for_never_killed`; `tests/web_chat.rs`: `a_chat_that_may_edit_holds_back_the_runs_wakes_until_it_ends` |
| I27 | What a chat changed is on record, and the next wake is told before it can start | `src/chat_snapshot.rs`: `a_chat_ending_writes_down_what_it_changed`, `the_run_is_told_what_a_chat_changed_and_what_was_put_back`; `tests/web_chat.rs`: `what_a_chat_changed_is_on_record_and_can_be_put_back`; `tests/live_chat_edits.rs` (live) |
| I28 | Undo puts back only what the chat changed, never over later work, and only for the person | `src/chat_snapshot.rs`: `undo_puts_back_what_the_chat_changed_and_only_that`, `undo_is_refused_once_a_file_has_moved_on`; `tests/web_chat.rs`: `what_a_chat_changed_is_on_record_and_can_be_put_back` |
| I29 | Live tests run only a submitted version's head from the run's own repo, under the run's enforced profile, checked out where no wake can read; the token is in none of their files | `tests/live_tests_outside.rs`: `a_run_under_the_record_says_each_test_and_scrubs_the_token`, `no_record_means_couldnt_run`, `a_commit_that_isnt_a_submitted_versions_head_is_refused`, `a_ref_in_the_request_is_resolved_and_refused_unless_submitted`, `a_repo_that_isnt_the_runs_is_refused`, `a_report_mode_record_is_refused`, `the_checkout_is_outside_the_run_directory_and_removed_after`; `crates/otto-kernel/src/sandbox.rs`: `live_test_checkouts_are_closed_to_a_wake_and_open_only_to_their_own_live_run` |
| I30 | Every typed journal event (`event::Event`, one of each variant) serializes to exactly the bytes in `src/testdata/events.golden.jsonl`, and every line there reads back and writes out unchanged, so an event's bytes change only with the golden file | `src/doc_examples.rs`: `every_event_serializes_to_its_golden_bytes`, `every_golden_line_round_trips` |
| I22 | Only a landing on the otto repository installs | `tests/landing.rs`: `a_landing_on_another_repository_installs_nothing_and_wakes_the_lander_to_clean_up`, `a_repository_that_only_looks_like_ottos_installs_nothing` |
| I31 | A change's own run may mark it merged only when its own work is on base: a version's head is an ancestor of base, or a commit on base since that version's merge-base has its `git patch-id --stable` (fast-forward, rebase, one-commit squash); otherwise refused, exit 2, naming the lander and babysitter, who may record any merge | `src/apps/changes/mod.rs`: `its_author_cant_mark_merged_when_its_work_isnt_on_base`, `its_author_marks_merged_after_a_fast_forward`, `its_author_marks_merged_after_a_one_commit_squash`, `its_author_records_its_pull_request_merged` |
| I32 | otto hands the person's token only to the claude on PATH, and only outside a run: `otto contract run` is refused (exit 2) from a wake or a chat (`OTTO_RUN_ID`, `OTTO_STATE`, `OTTO_CHAT`) before any token is read, and with the real Keychain `--claude` and `OTTO_CONTRACT_CLAUDE` are ignored | `tests/contract.rs`: `contract_run_is_refused_from_a_wake_or_a_chat`; `crates/otto-kernel/src/contract.rs`: `the_persons_token_goes_only_to_the_claude_on_path`, `a_check_that_could_not_run_is_retried_at_the_next_poke` (NotRun retry), `the_switch_changes_neither_the_claude_nor_who_may_run_it` (`OTTO_CONTRACT=off` only stops poke starting the check: the claude and the token are as without it); `tests/contract_off.rs`: `a_tests_poke_never_starts_the_claude_contract`. The stand-in Keychain being off in a release build is by `cfg` (`sandbox::stand_in_keychain`), not a test |
| I33 | realdiff runs only a listed repository's script from a commit on its base branch; nothing from the version under review runs outside that script. The opt-in and the base are checked when otto runs it, never taken from the run's index, and installs run no lifecycle scripts and are given none of otto's environment but a short list of names | `src/apps/changes/realdiff.rs`: `heads_own_realdiff_script_never_runs_and_bases_does`, `both_installs_are_asked_to_ignore_lifecycle_scripts`, `a_base_with_no_realdiff_script_runs_nothing_of_heads`, `a_repository_not_turned_on_when_otto_runs_it_runs_nothing_and_is_settled`, `a_base_that_isnt_on_the_base_branch_runs_nothing`; `tests/realdiff_env.rs`: `an_install_sees_none_of_ottos_environment_and_bases_script_sees_all_of_it`. The tests assert `--ignore-scripts` is asked for; that bun honours it was checked by hand (bun 1.4.2), not by a test |
| I34 | Landings are installed one at a time, and an older commit never over a newer otto | `tests/landing.rs`: `a_landing_made_while_another_is_installed_waits_its_turn`, `an_older_landing_is_not_installed_over_a_newer_otto` |
| I35 | A witness's report changes nothing about a change: filing leaves its run's `changes/` byte-identical and an approval after it holds; only the run a person named is shown; naming one is refused from a wake or a chat, and the file is closed to a sandboxed wake | `tests/change_witness.rs`: `filing_changes_nothing_and_approving_afterwards_holds`, `a_report_from_a_run_nobody_named_does_not_show`, `a_wake_cannot_name_a_witness_or_clear_one`; `tests/sandbox.rs`: `a_record_can_open_other_runs_and_not_config` †. **Unenforced** for a wake that isn't sandboxed, which can write the file |

## Decisions

Full history in `DESIGN.md` §20.

- 2026-10-31 · live tests approve the version they looked at · approval binds to a version (4edbcf6)
- 2026-10-31 · take the wake lock before reading state · no stale read-modify-write (9621636)
- 2026-11-07 · `--evidence` / `--no-evidence` named where a change is submitted · every version carries proof or a reason (4363745)
- 2026-11-07 · Seatbelt wrapper plus generated profile (sandbox 1.2) · a wake can't take its sandbox off (d7f5083)
- 2026-11-08 · terminals and clipboard closed to wakes · report 44 (ced9a1a)
- 2026-11-28 · a chat may edit a folder the person names: under the wake lock, through a guard hook, diffed, undoable and told to the next wake · threads as otto agents (plans/threads-agents.md)
- 2026-11-28 · the web page's chat is a terminal: `otto chat` on a pty, over a websocket · keeps the subscription meter and the person's approvals (plans/web-chat.md)
- by 2026-11-19 · otto pushes, not the lander; approval is a record outside the run · a wake's word proves nothing (`src/apps/changes/landing.rs`, `src/apps/changes/approvals.rs`; commits not traced)

## Family

Not a Bun-family app; it runs them. See [FAMILY.md](../../../architect/FAMILY.md) (~/workspace/architect/FAMILY.md).

## How to verify a change

Rung 4 on the verifiability ladder (~/workspace/architect/VISION.md; graded at the 2026-12-01
review): `cargo test` runs red/green against a base worktree; `test/live.sh` drives the real CLI
and leaves a transcript per test; a new commit can't be submitted without `--evidence` or a reason
(I6), and the version keeps it for the review page (`a_version_keeps_a_copy_of_its_evidence_and_the_page_can_show_it`,
`a_changes_evidence_is_served_as_itself_and_inert`).

```bash
OTTO_HOME=$(mktemp -d) cargo test
test/live.sh   # live tests: real claude, slow, costs tokens
```

## Unverified

- Whether the tests marked † assert on a given machine. Outside a sandbox on 2026-11-19 they did.
- That a wake which isn't sandboxed is stopped from approving or pushing. Read at `9339419`, it
  isn't: `approve` (`src/apps/changes/mod.rs`) has no check for a wake, only the sandbox closes
  `approvals/`, and nothing stops such a wake running `git push` itself (I15, I20).
- That a check script can't use `otto state` or edit its own run's files directly (I16).
- That a pull request the lander merges with `gh` is the approved version; what `install.sh`
  does, running as the person with no sandbox; crash safety of sandbox records; that every
  journal writer fsyncs. `live_*` tests weren't run.
- That the contract runner never prints, logs or writes the token: `crates/otto-kernel/src/contract.rs`
  says so and a test checks a check's detail, not stdout, logs or `contract.json`. Not run live.
- Live tests: "submitted" is read from the run's `changes/index.json`, which its own wake can
  write, so a wake could fake a version and have any commit of its own repo run (not another repo's).
  Closing it needs a submission record wakes can't write.
- That a change its own run marked merged was merged, or approved, when the run forged its
  versions: I31 binds an author's `merged` to a version's head or patch-id, but the versions, like
  `c.pr`, are in the run-writable `changes/index.json`, so a wake that writes the file directly could
  name base HEAD as a version. The caller is whichever run is named on the command line (as for the
  lander, `require_lander`); nothing ties it to the process calling.
- Realdiff's `detail/`: no sandbox profile closes `$OTTO_HOME/realdiff/`, and all of `$OTTO_HOME` is
  readable to a sandboxed wake (`crates/otto-kernel/src/sandbox.rs`), so any run's wake can read the
  data diffs of another's change. Read from the profile's code, not tried from inside a wake.
- Realdiff (I33): a wake granted a listed repository's main checkout can still move its local base
  branch, and realdiff would take that as base (`docs/guides/sandboxing.md`, "Files in a writable
  repo that run later"); base isn't checked against the remote. Head's lockfile and `bunfig.toml`
  still decide what `bun install` fetches, and from which registry, with scripts off; they can expand
  only the variables in `INSTALL_ENV`. `HOME` is kept, so bun reads your own `~/.npmrc` and
  `~/.bunfig.toml`: a token written there for another registry wasn't sent to one the change names
  (tried by hand, bun 1.4.2, no test). What base's script does with head is
  the repository's: lectio's shows head's pages to a headless Chrome outside its profile. A real
  lectio comparison through the runner as changed by R55 wasn't run.
