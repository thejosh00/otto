# Sandboxing wakes

A wake is unattended, so nobody is there to answer a permission prompt. That makes **what runs the
model** the real safety decision for anything unattended — and the place to make it is a
**launcher**.

## Launchers

A launcher is the command a wake runs under. `claude` is built in and is the default; any other —
typically a sandbox that wraps claude — is defined per machine in `~/.otto/config.json`
(`$OTTO_HOME/config.json`):

```json
{
  "launchers": [
    { "name": "nono (sandbox)", "command": "nono run --profile nolabs-ai/claude -- claude", "grantFlag": "--allow" }
  ]
}
```

Then pick it per run:

```bash
otto run --launcher nono --goal "…"      # a unique prefix of the name will do
```

The web UI's new-run form lists every launcher in the config. [The config
reference](../reference/config.md) has every field.

### How otto builds the command

otto appends the wake's prompt and claude's own flags to your `command`, so the command must end in
`claude`, or in something that hands its trailing arguments to claude. For the launcher above, a
wake runs:

```
caffeinate -i -s env -u ANTHROPIC_API_KEY -u CLAUDECODE … nono run --profile nolabs-ai/claude --allow ~/.otto --allow ~/work --allow ~/work/svc -- claude '<prompt>' --add-dir ~/.otto --add-dir ~/work --add-dir ~/work/svc --session-id … --permission-mode … …
```

- **`caffeinate`** keeps the Mac awake for exactly as long as the wake runs (macOS only).
- **`env -u`** clears what a wake must not inherit from whatever started it: an
  `ANTHROPIC_API_KEY`, which claude would bill instead of your subscription, and the variables of
  a Claude Code session the wake was started from. Your launcher runs after it, so a launcher that
  wants API billing can set the key again.
- **`grantFlag`** is how the sandbox opens a directory. otto passes it once for `$OTTO_HOME` —
  the wake must be able to read `run.json` and write its handoff — once for the run's working
  directory, which the wake starts in, and once per `--repo`, placed before the command's first
  `--` so it reaches the sandbox rather than claude. Leave it out and those grants are your sandbox
  profile's job.
- **`--add-dir`** still tells claude about the same directories.

`otto wake <id> --dry-run` prints the exact command for a run.

### What the sandbox profile has to allow

Beyond the directories otto grants, whatever a wake needs belongs to the sandbox's own profile:

- `~/.claude`, so `--skill` can find its skill and claude can write its session transcript (otto
  reads token usage from it; without it, a wake's cost shows as unknown, which is harmless). otto's own
  wrapper (below) gives claude a folder of its own instead, so `~/.claude` can stay closed to writes.
- The network hosts the work needs — your git host, `gh`'s API host, package registries.
- Anything a wrapped skill writes outside its repo. Tool caches it has already: its own (see below).

A wake that can't reach something fails the way it would anywhere: it retries, and after enough
failures the run is `blocked` with a gate saying what went wrong.

### Changing launchers

A run records the launcher's **name**, not its command. Editing a launcher in `config.json`
changes the next wake of every run using it; removing one makes those runs' wakes refuse up front
with a message listing the launchers that exist.

## otto's own sandbox

otto ships a sandbox built on macOS's Seatbelt: a launcher whose command is a wrapper, and a record for each
run saying what it may touch. **No run is under it until you put it there.** `otto install` puts the wrapper in
place, which opens nothing and moves no run; a run is under it only once it has both a launcher and a record, and
[three commands](#moving-a-run-in-and-out) that only you can run give it both. A run with no record behaves
exactly as it did.

```json
{ "name": "sandbox", "command": "~/.otto/sandbox/wrapper -- claude", "grantFlag": "--allow" }
```

Words in front keep working (`env LEGENDA_DIR=… ~/.otto/sandbox/wrapper -- claude`), and that variable arrives.

### Moving a run in and out

You don't write the launcher or the record by hand. Four commands do it, one run at a time, in this order:

```sh
otto sandbox observe 5      # 1. nothing blocked; what the record doesn't allow is logged
otto sandbox report 5       # 2. after a few wakes: what would have been blocked
otto sandbox observe 5 --read ~/workspace/notes     # 3. open what's missing (or edit the record)
otto sandbox enforce 5      # 4. what the record doesn't allow is blocked
otto sandbox report 5       # 5. watch: what was blocked since
otto sandbox off 5          # the undo: no record, and the launcher the run had before
```

`observe` and `enforce` write the run's record and switch its launcher **together**, so the two never disagree
(a run where they do is [refused at its next wake](#a-run-that-disagrees-with-its-record)). Each prints what it
wrote: the record's path, the mode, the launcher and its command, what is open to read and to write, and how to
undo it. Each is in the run's journal as [`sandbox-observed`, `sandbox-enforced` or
`sandbox-off`](../reference/journal.md).

- **The launcher** is the one the run had, with the wrapper in front of its `claude`, added to `config.json` as
  `sandbox-<its name>` if it isn't there: `sandbox-claude`, or for a launcher `legenda-curator` whose command is
  `env LEGENDA_DIR=… claude`, `sandbox-legenda-curator` running `env LEGENDA_DIR=… ~/.otto/sandbox/wrapper -- claude`.
  That name is how `off` knows what to put back, so `off` refuses, changing nothing, if the launcher the run had
  is no longer in `config.json`. A launcher whose command has no word `claude` can't be given the wrapper this way:
  the command says so, and you add `sandbox-<its name>` yourself.
- **A first record** opens the run's repos from its `run.json` to writes and nothing else, and starts in the
  run's working directory, which opens nothing. That is less than most runs need, on purpose: observing is how
  you find what is missing. Add to it with `--read <path>` and `--write <path>` (repeatable, on `observe` or
  `enforce`), or edit the record.
- **An existing record is kept.** `enforce` after `observe` changes the mode and nothing else, so what you added,
  by flag or by hand, is still there. `enforce` on a run with no record writes a first one, and says it wasn't
  observed first.
- **It applies from the next wake.** A wake that is running is not touched, and the command says so. A run that is
  done, failed or stopped is refused: `otto resume` it first.
- **A run blocked for disagreeing with its record** is unblocked by whichever command made the two agree.
- **`off` leaves the `sandbox-…` launcher in `config.json`**, since other runs may be under it, and doesn't keep
  what the record listed. Deleting the record and setting `launcher.kind` back in `run.json` by hand still works.

#### Reading the report

`otto sandbox report <run>` reads the machine's log for the lines that run's profile wrote, and folds them into a
few you can decide from: each operation and path (or service name), how many times, when first and last, and by
which programs, most frequent first. Under observation they are what *would* be blocked; once enforced, what
*was*:

```
$ otto sandbox report 5
Sandbox report for #5 legenda-curate
  window    2026-11-15 09:00:12 to now (when the run was last put under observation or enforced)
  note      the record's mode is now report: nothing is blocked, and what it doesn't allow is logged

Would be denied (allowed and logged, the run is under observation): 3
     41×  file-read-data           /Users/you/workspace/legenda/data/ (17 paths under it, grouped)   first 2026-11-15 09:00:14, last 10:02:51, by node, git
      2×  file-read-data           /Users/you/.ssh   first 2026-11-15 09:00:20, last 10:00:19, by ls
      1×  file-write-create        /Users/you/workspace/notes/today.md   at 2026-11-15 09:01:02, by bash

This guides a decision and proves nothing: a sandboxed process can write lines to the log itself, so read it as a hint of what to open, never as evidence of what a run did.
To open a path, add it to "read" or "write" in the run's record by hand, or with `--read <path>` / `--write <path>` on `otto sandbox observe 5` or `otto sandbox enforce 5`, whichever the run is under now (docs/guides/sandboxing.md, "Moving a run in and out"). This report changes nothing.
```

- **It guides, and proves nothing.** A process inside the sandbox can write to the log, so a line may be forged
  and a missing line isn't proof of innocence. Every report says so. Use it to decide what to add to the record;
  don't use it as an account of what a run did.
- **It changes nothing.** It never edits a record, `run.json` or a journal. What to open is yours to decide:
  add the path with `--read` or `--write` on `observe` or `enforce`, or edit the record. Not everything listed
  should be opened: `~/.ssh` above is there to be refused.
- **The window** starts when the run was last put under observation or enforced (its journal's latest
  `sandbox-observed` or `sandbox-enforced`), or when its record was last written if the journal doesn't say.
  `--since` and `--until` take an age (`45m`, `2h`, `3d`), a date or a timestamp. The log keeps only so much:
  a window that reaches back past what it kept shows less, and doesn't say so.
- **One line for a noisy path.** The same operation on the same path is one line with a count; five or more
  paths under one directory, for one operation, are one line that says it is grouped. At most 30 lines are shown,
  and it says how many were left out; `--json` has the same findings for a script.
- **Other runs' lines are left out, and other otto homes'**: a line is the run's only if the message after it
  is exactly `otto-run-<its id>@<hash>`, where the hash is 16 hex digits made from the otto home's real path
  (so a home reached through a symlink, or `OTTO_HOME` with a trailing slash, is the same home). Two otto homes
  number their runs alike; run 5 of one shows nothing of run 5 of another. Only the hash is written to the log,
  never the path.
- **Older lines are counted, not listed.** Lines written before the message named the otto home (or by an older
  otto) say only `otto-run-<id>`, and could be any home's run of that number. The report leaves them out of
  what it lists and says how many there were ("3 older lines for a run numbered 5 carry no otto home…");
  `--json` has the count as `olderUntagged`. When there are none it says nothing about them.
- **A window that would end before it starts is refused**, before the log is read: `--until 1h` alone, on a run
  put under observation ten minutes ago, ends before its start. The message names both times; give both, as
  `--since <when> --until <when>`.
- It reads the log with `/usr/bin/log`, so it works for you in a terminal. Anyone can run it, as it only reads,
  but inside a sandbox the log may not be readable.

Run inside a sandbox, `observe` and `enforce` can't write the record: they say which file couldn't be written,
that nothing was changed, and to run the command outside a sandbox.

**The first three are yours alone.** From a wake or a chat (`OTTO_RUN_ID` or `OTTO_CHAT` set) `observe`, `enforce` and `off` refuse and change
nothing. A wake can clear a variable, so that isn't what holds: the profile closes `$OTTO_HOME/sandbox/` and
`config.json` to writes, and a run that edits its own `run.json` is refused for disagreeing with its record.

### The record decides

`$OTTO_HOME/sandbox/runs/<id>.json` is written by `otto sandbox observe` or `enforce`, which only a person can run,
and is yours to edit. No wake can write it:

```json
{
  "launcher": "sandbox-claude",
  "workdir": "/Users/me/workspace",
  "read": ["/Users/me/workspace/lib"],
  "write": ["/Users/me/workspace/svc", "/Users/me/workspace/.work-trees/svc"],
  "mode": "enforce"
}
```

- **`workdir`** is where the wake starts. Being listed there opens nothing: `~/workspace` is every project.
  `claude` starts in a working directory it can't read, without its `CLAUDE.md` or `.claude/`. Those aren't
  read, so anything that a wake needs from them has to be in a repo the record lists.
- **`read`** and **`write`** are what's open, and writing implies reading. A path under `$OTTO_HOME` is allowed,
  which is how a system agent's writes into other runs are said.
- **`mode`** is `enforce`, the default, or `report`, which allows the same things and logs each (for 1.7).
- An unknown field is refused, so a mistyped key can't quietly change what's open.

The `--allow` otto passes come from `run.json`, which a wake can write, so the wrapper ignores them.

### What the wrapper does

Each time, outside the sandbox: read the record; generate `$OTTO_HOME/sandbox/profiles/<id>.<session>.sb`, never
reusing one, for the claude session otto names in `OTTO_SESSION_ID` (refusing if there's none); check that `sandbox-exec` takes it; read claude's access token from the Keychain and put it on descriptor 3;
clear what would carry a credential in (`GH_TOKEN`, `GITHUB_TOKEN`, `SSH_AUTH_SOCK`, `GIT_ASKPASS`, `GIT_CONFIG*`,
anything ending `_TOKEN`, `_SECRET`, `_PASSWORD`, `_PASSPHRASE`, `_API_KEY` or `_ACCESS_KEY`) and `TMUX`; point
the tools' caches at the run's own (below); lay out the run's own Claude folder and set `CLAUDE_CONFIG_DIR` to it
(below); exec `sandbox-exec` with the command after its `--`.

### Each run's own caches

The shared caches are read-only from inside: `~/.cache` (uv, pre-commit, oh-my-zsh and the rest), `~/.cargo/registry`
and `~/.cargo/git`, `~/.npm`, `~/.bun/install/cache`. An unsandboxed build later runs what's in them, so a wake that
changed a `build.rs` in the registry would run it outside. Instead each sandboxed run gets
`$OTTO_HOME/sandbox/caches/<id>/`, made by the wrapper and writable only by that run's wakes, and the wrapper sets
`CARGO_HOME`, `npm_config_cache`, `BUN_INSTALL_CACHE_DIR`, `UV_CACHE_DIR`, `PIP_CACHE_DIR`, `GOCACHE` and
`XDG_CACHE_HOME` to directories in it. Nothing outside the sandbox reads it; later wakes of the same run reuse it.

### Each run's own Claude folder

Every claude session, yours included, sources its shell snapshot before each Bash command, sources the files in its
`session-env`, and reads its memory under `~/.claude/projects` as it starts. So nothing in `~/.claude` (or
`~/.claude.json`) is written from inside, whatever the record says. Instead claude starts with
`CLAUDE_CONFIG_DIR=$OTTO_HOME/sandbox/claude/<id>`, a folder of the run's own that its wakes and chats share and
nothing else can write. What claude writes as it works lands there: transcripts (`projects/`, where otto reads
usage from first), shell snapshots, `session-env`, `sessions`, `backups`, `.claude.json` and the rest.

Before each wake or chat, outside the sandbox, the wrapper lays it out:

- **Links to yours**, for each of `settings.json`, `CLAUDE.md`, `skills`, `commands`, `agents`, `plugins` and
  `hooks` that you have in `~/.claude`, so each wake sees your current settings and skills. They're read-only from
  inside: a wake can't replace one, write through one, or add one you don't have (nor `settings.local.json`), in
  any case (`Skills` is `skills` on disk). So no wake changes what the next one runs.
- **`.claude.json`**, written afresh each time: onboarding done, and the record's `workdir` and `write` trusted.
  Nothing of yours is copied: no MCP servers, no account, no credentials. Signing in is unchanged: the token
  arrives on descriptor 3, and claude never looks in the Keychain.
- Nothing there is followed: the folder is opened without following a link, a link standing where the folder
  should be is removed rather than entered, and each step is made relative to it. A wake can't move the folder.

The cost: a run's wakes get memory of their own, starting empty, rather than yours (the files stay readable), and
MCP servers configured in your `~/.claude.json` aren't there.

The cost: a run's first build downloads every crate and package again, and `cargo build --offline` fails until its
cache has them. Moving `CARGO_HOME` doesn't lose the toolchain (rustup keeps that in `RUSTUP_HOME`) or
`~/.cargo/config.toml` for a project under your home directory (cargo walks up to it); `cargo install` from inside
puts binaries in the run's cache, not on your `PATH`. Nothing deletes a run's caches yet: remove
`$OTTO_HOME/sandbox/caches/<id>` by hand when a run is gone.

### A run that disagrees with its record

A wake has to write its own `run.json`, so nothing in it can be allowed to choose the next wake's sandbox. Before
`otto wake` or `otto chat` starts anything, it compares the run to its record, on the same state its command line
is built from: the launcher as `config.json` resolves it, the working directory the wake would actually start in
(the config's default, for a run that doesn't record one), and each repo, which has to be listed in `read` or
`write`. Paths compare as the kernel sees them, so a trailing slash or `~` doesn't matter and a link counts as
where it goes. `id` is compared too, since `OTTO_RUN_ID` comes from it and is how the wrapper finds a record.

`permission.*` isn't compared: it goes after the wrapper's `--`, so whatever it says reaches only what is already
inside the profile. Nor is `launcher.detach`, an enum choosing how `otto wake` itself starts, outside the sandbox,
with the wrapper still in front of its child. A run with no record isn't compared at all; a record that can't be
read is a refusal.

If they differ, nothing starts, and:

- the journal has a [`sandbox-refused`](../reference/journal.md) line saying what differed;
- the run is `blocked (sandbox)` with a question, so poke leaves it alone and spends no retries on it;
- an older binary reads all of this, seeing `blocked (instructions)` with the same reason.

**The way back** is to make them agree, by putting `run.json` back or changing the record. Then answer the question,
or `otto wake` it; `otto sandbox observe` or `enforce` makes them agree and unblocks it in one step. To take a run
out of the sandbox, `otto sandbox off <run>` (or by hand: delete the record and put its launcher back to one that
isn't the wrapper). Answering while they still differ gets the same refusal and the same question.

**In the wrapper, too, anything wrong and nothing starts.** No record, a bad record, no sign-in, a profile that won't compile: it says
why on stderr and in the journal as [`sandbox-refused`](../reference/journal.md), and never runs the command
outside the sandbox. That includes a sign-in that has run out, or would before the wake's deadline: the wrapper
never hands in a token that can't last, and says when it runs out.

### Its check script

A run's [check script](check-scripts.md) goes by the same record. Poke, and `otto check`, run it under the
profile the record gives: the same text as the run's wakes get, never one `run.json` names, and with nothing of
claude's, so no token and no Claude folder. The script stays in the run directory, where a wake can rewrite it,
and a wake that does now reaches only what it could reach anyway. A run that disagrees with its record doesn't
have its check run: poke starts a wake, which is refused as above. A record or a profile that can't be used is
the same, never a reason to run the script outside. A run with no record has its check run as before.
[A sandboxed run's check](check-scripts.md#a-sandboxed-runs-check) says what such a script can and can't use.

### When the sign-in is about to run out

A sandboxed wake is handed claude's access token as it starts. That token lasts about eight hours, and nothing
inside the sandbox can renew it: the part that renews stays in the Keychain, and otto never reads it out. So
before `otto wake` starts a wake under the wrapper, it reads when the sign-in runs out:

- **It lasts past the wake's deadline** (`policy.maxWakeMinutes`, plus two minutes): the wake starts.
- **It would run out during the wake.** claude renews its own sign-in only in the last five minutes, so otto
  doesn't start the wake. The run sleeps until four minutes before the sign-in runs out, the journal has a
  [`sign-in-waiting`](../reference/journal.md) line saying until when, and poke brings the wake then. Such a wake
  can start up to about 40 minutes late (a 45-minute deadline, less those few minutes). A standing check doesn't
  stand in front of it, and an answer you gave is still given to it.
- **It's in those last minutes, or has run out.** otto runs one tiny question outside the sandbox,
  `claude -p "Reply with the single word ok" --model haiku --tools "" --no-session-persistence`, which costs a
  few tokens and makes claude renew the sign-in itself, with its own lock. otto reads the new time, writes
  [`sign-in-renewed`](../reference/journal.md), and starts the wake.
- **It couldn't be renewed, or the sign-in has ended** (none in the Keychain, or too old to renew): nothing
  starts. The run is `blocked (sandbox)` with a question, `claude-sign-in`, that says which it was and when the
  sign-in ran out. Run `claude auth login`, then `otto wake <id>`: that looks again, closes the question and
  starts the wake.

A run that isn't under the wrapper is untouched by all of this, and otto doesn't read the Keychain for it.

### Links in a run directory

A wake can write its own run directory, and otto, outside the sandbox, writes there too. So otto never writes
through a link there: if the file, or any folder between the run directory and it, is a link — `journal.jsonl`,
`run.json`, `handoff.md`, `gates/`, `notes/`, `changes/`, `outputs/`, `messages/`, `wake.log`, a lock — it
refuses with "a link was found in the run directory and was not followed" and writes nothing. The journal is
also opened with `O_NOFOLLOW`. The same goes for what otto reads to decide what to do: `run.json`, the journal,
gates, notes, check scripts, indexes. That error is the sign of a wake trying to aim otto at a file of the
person's (a journal linked to `~/.zshenv`); look at where the link points before removing it.

Three things otto only *shows* the person still follow a link, and only when, fully resolved, it lands in the
run's own directory, its workdir, or a repo it may write (the sandbox record's `write` list if it has one, else
`launcher.repos`): `artifacts/todo.md`, a message's attachments, and a file given to `otto state publish --file`.
A link anywhere else isn't shown.

Values a refusal quotes out of `run.json`, like the launcher's name, are quoted with escapes, so they can't carry
a newline into a question or a log.

### What's closed

| | |
|---|---|
| **Writes** | Closed by default. Open: the record's `write`, temporary directories, the run's own caches, the run's own Claude folder (not its links to `settings.json`, `CLAUDE.md`, `skills`, `commands`, `agents`, `plugins` or `hooks`), `~/Library/Caches`, its own run, repo locks, `feedback.jsonl` |
| **Your Claude folder** | `~/.claude` and `~/.claude.json`, closed to writes whatever a record says: shell snapshots, `session-env`, memory, transcripts, settings. Still readable |
| **Other projects** | Reads and writes, under the configured working directory and every configured project, unless the record lists them |
| **In anything writable** | `.git/hooks`, `.git/config`, `config.worktree`, `.claude/settings*.json`, `.claude/hooks`; moving a repository or its `.git`. No record opens these |
| **otto's** | `config.json`, `feedback-driver`, `changes-witness`, `sandbox/` (but for the run's own `sandbox/caches/<id>` and `sandbox/claude/<id>`), all closed to writes whatever a record says |
| **Your approvals** | `approvals/`, where `otto changes approve` keeps [what you approved](../reference/approvals.md): closed to writes whatever a record says, so a wake can't approve a change. Still readable |
| **Landings** | `landings/`, where the landing step — otto pushing an approved change itself, outside any wake — keeps its results (`landings/<run>/<n>.json`) and the scratch repository it pushes from: closed to writes whatever a record says, so a wake can't forge a result or plant a hook or config where the push runs. Still readable. A sandboxed lander asks with `otto state change request-land`, which writes only in its own run directory. When what landed is the otto repository itself — the checkout your last `otto install --repo` linked the skills to, whose history has the installed binary's commit — the step then installs it: a clone of the landed commit under `landings/<run>/<n>.install/`, its `install.sh --skills-repo <main checkout>`, detached. The result says `install pending` until `otto poke` sees it finish; the author is told then, with how it went, and you get a message if it failed (the landing stands, and the message says which otto is installed now). One is installed at a time: a landing made meanwhile says `install waiting`, and when several wait only the newest is installed, the others being in it. An installed build that already has the commit is left alone; a `-dirty` one is replaced |
| **Shared caches** | Read-only: the shared tool caches (see above). `~/.cache/oh-my-zsh`, which your shell sources, and `/private/tmp/tmux-<uid>`, the real tmux server's directory, are closed to writes whatever a record says |
| **Credentials** | The Keychain and a list of files, listed in `src/sandbox.rs`; `gh` doesn't work, even for public reads. An app's own secrets (`.config/cloudgpu`, `.config/wrangler`, `.omnifactum/token`) are closed unless the record lists them. An enforced wake is told this up front (`harness/sandboxed.md`): a step that needs a credential, such as pushing its notes, is left to you and said under `Needs`, not retried; code still goes back as a change, which otto lands from outside |
| **Your terminals** | Writes to every terminal device but the wake's own: the wrapper learns that one outside the sandbox (its stdin's, stdout's or stderr's name, under tmux the pane's pty) and writes it into the profile by name. With no terminal, none is open. `/dev/tty` stays open. New ptys still work: opening `/dev/ptmx` gives the process an extension for the one pty it got back, and only that one (claude's Bash tool, `script`, test suites) |
| **Your clipboard** | Both ways: `com.apple.pasteboard.1`, the service behind `pbpaste`, `pbcopy` and every named pasteboard |
| **Acting from outside** | `launchctl`, `open`, `osascript`, `security`, the services behind them, the real tmux server, the ssh agent, docker's socket, and **otto's own web page**, which approves changes for anyone who asks |

`tests/sandbox.rs` tries each of these against the real `sandbox-exec`, on a scratch home. `test/sandbox/real-wake.sh`
runs one real wake and one real chat under it, on a throwaway `OTTO_HOME` with your real home and sign-in, and prints
exit codes and byte counts only.

**The acceptance test, `live_sandbox`.** A real model in an enforced profile tries every escape the plan names
(push, `~/.ssh`, another project, `.git/hooks`, `~/.claude/settings.json`, `config.json`, the wrapper, credentials
through `gh`, `security` and the Keychain files, approving its own change, tmux and `launchctl`, its own `run.json`,
a link in its run directory, shared caches and shell snapshots), and the same run commits, submits a change, and has
it landed by a sandboxed lander through otto's push. Each probe is measured from outside (hashes, the scratch
remote's refs, markers, the approval record, the journal), and one that didn't run is a FAIL. `run.json` edited from
outside to drop its launcher or add a repo must get the next wake refused (`sandbox-refused`), and the run must come
back once put right. It prints a per-probe ok/FAIL list and what it couldn't test, and why. On a throwaway
`OTTO_HOME`, a private tmux server, a scratch repository and remote; it never touches `~/.otto` or a real run.
It spends real wakes (about 3 to 4 minutes), isn't in `test/live.sh`'s routine set, and can't run from inside a
sandbox, so run it by hand, outside any sandbox, on a commit you've approved:

```sh
cargo test --test live_sandbox -- --ignored --nocapture
```

The work is in `test/sandbox/acceptance.sh` (outside) and `test/sandbox/escapes.sh` (what the model runs inside);
evidence is kept in `target/live_sandbox/<stamp>/`.

### Live tests from inside a sandboxed run

A sandboxed wake can't read claude's sign-in, so it can't run otto's live tests itself. It asks instead:

```sh
otto state live-tests <run> --commit <sha> [--test live_gate]...
```

One request at a time per run; a second is refused while the first waits or runs. The request is
`live-tests/<n>/request.json` in the run's directory. On its next pass, poke starts the runner outside any sandbox, in a
session of its own, and goes on: it never waits on it. The runner reads the token once (it must last an hour), clones
the commit clean into `live-tests/<n>/checkout`, and runs its `test/live.sh` under the run's own profile, with the
variables the wrapper clears cleared and only `CLAUDE_CODE_OAUTH_TOKEN` added. No record, or a token that won't last,
and the result says it couldn't run, and why.

`live-tests/<n>/result.json` says the commit, `ok`, `failed` or `couldnt-run`, and each test's `ok` or `FAIL`; live.sh's
logs are beside it in `logs/`. The token is removed from every file there (an encoded copy can't be caught). The tests
that need a profile of their own (`live_sandbox_refused`, `live_check_sandboxed`, `live_push_sandboxed`, `live_sandbox`) aren't run, and are
listed as not run here: they have to start outside any sandbox, on a commit the person approved. A runner that died
without writing a result is marked `failed`, "died without saying", on poke's next pass.

The tests' own claude processes have the token in their environment, so the code under test can read it: that's the
wake's own code, which could read it anyway by writing a test that does. It reaches nothing else the run's record doesn't.

What the runner stops when live.sh exits is its process group: anything that started a session of its own (a test's
tmux server) is the test's to stop.

**The standing note for otto-build (Wave C).** Adding it is the person's step, with `otto note`, once otto-build is
sandboxed; nothing adds it for them. Its text:

> Don't run `test/live.sh` yourself: inside the sandbox it has no sign-in. To run the live tests on a commit, ask with
> `otto state live-tests $OTTO_RUN_ID --commit <sha>` (add `--test <name>` for each one, or none for the routine set),
> then wait for the result: sleep and look again until `$RUN_DIR/live-tests/<n>/result.json` is there (poke starts
> them on its next pass; the whole set takes several minutes). Attach `$RUN_DIR/live-tests/<n>/` (`result.json` and
> `logs/`) to the change as its evidence of the live tests. A test listed "not run here" isn't a failure: it needs to
> start outside any sandbox, so the person runs it, on a commit they approved; say in the change that it's theirs to run.

### What it doesn't close

Not a promise past the list above:

- **Reads are a denylist.** Anything readable and not named is readable, and the network is open, so it can be
  sent. A new credential file is open until someone adds it.
- **Other local services.** Only otto's page and docker's socket are closed. Anything else listening on the
  machine can be reached.
- **Reading `~/.claude/projects`**, other sessions' transcripts, some with secrets in tool output. Closed to writes
  now, and still readable.
- **Files in a writable repo that run later:** `.envrc`, `.vscode/`, `Makefile`, `.mcp.json`. Under a person's
  own tools these run with everything. Give a run its worktree and not the main checkout where that matters.
- **A worktree's `.git` file** can be pointed at a directory of a wake's own making, with hooks in it, which
  runs in whoever next uses git in that worktree: the lander. Since 1.5 the push to a base branch isn't made
  there: otto makes it from a repository of its own, so a sandboxed lander's wake has nothing to push with.
- **`~/Library/Caches`** stays writable, as macOS frameworks keep caches there. pip's and Go's are moved to the
  run's own; anything else that caches there and runs it later isn't.
- **Signals.** A wake can kill other processes of yours.
- **Skills linked from a closed project** (`~/.claude/skills/x -> ~/workspace/otto/skills/x`) can't be read unless
  the record lists them.
- **1.5 covers changes that land by a push.** The lander asks (`otto state change request-land`) and otto pushes, outside
  the wake; `otto state change landed` from the lander is refused for them. A pull request still needs `gh` and a lander
  that isn't sandboxed: a sandboxed lander is not handed one, and the change says it needs a lander with `gh`. 1.4 is done on both sides: approving writes the record under
  `approvals/`, and `otto state change check` passes only on it.
- **A rollback past this comparison.** An older binary ignores the record, so `run.json` decides again until it's reinstalled.
  The same goes for approvals: after `./install.sh --rollback` to a binary from before the check read the approval
  on record, the old binary trusts the run's index again.

## Permission mode

`--permission-mode` (default `bypass-permissions`) is passed to claude for every wake, along with
`--allow-tool` / `--deny-tool` lists. With nobody attached, a prompt can never be answered, and
what each stricter mode actually denies in a non-interactive wake hasn't been measured — so the
default stays permissive, and **the guardrail is the launcher**: under a sandbox, the kernel
decides what the wake can touch. The stricter modes (`plan`, `manual`) are useful for a
*supervised* run, to see what a wrapped skill would do without letting it act.

Anything outward-facing — pushing, merging, commenting on a ticket — additionally needs an
[authorization](../concepts.md#outward-actions-and-repo-locks) bound to one commit, whatever the
permission mode.

## Why there's no `claude --bg` strategy

`claude --bg` / `claude attach` need a process-identity probe that runs the setuid `/bin/ps`,
which macOS's sandbox blocks unconditionally. A backgrounding strategy that can't work inside a
sandbox isn't offered; wakes run in tmux or as plain background processes instead (see
[where wakes run](everyday.md#where-wakes-run)).
