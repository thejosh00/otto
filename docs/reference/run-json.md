# `run.json`

`~/.otto/runs/<id>/run.json` is the machine truth about one run. **Never edit it by hand**: every
write goes through `otto state` (atomic, journaled, under the run's lock), and a hand edit can
race a wake. Read it with `otto state get <id>`, or one field with `--field facts.branch`.

This page describes each field for someone reading the file; [concepts](../concepts.md) explains
what the ideas mean.

**Keys otto doesn't know survive a rewrite**, from the build that added this line on: one a newer
otto wrote, at the top level or in a note, `wraps`, `launcher`, `permission`, `budget` or `policy`, is
written back unchanged, so rolling back doesn't erase it. Older binaries still drop them.

## Identity and purpose

| Field | Meaning |
|---|---|
| `schemaVersion` | The file's format version |
| `id` | The run's number (`7`), unless `--id` was given; a run from before numbering keeps its `<date>-<slug>` id until `otto renumber` |
| `name` | What a person calls it: unique, set by `--name` or made up, changed by `otto rename`. Absent on a run from before names |
| `formerId` | The `<date>-<slug>` id it had before `otto renumber`; still resolves. Absent otherwise |
| `wraps` | `{kind, ref}`: `skill`, `instructions` or `goal_only`, and the skill name or file path |
| `goal` | Verbatim from `--goal`. No wake ever rewrites it |
| `doneCondition` | What makes the run finished; `null` until stated or agreed at the first gate |
| `phase` | A free-form label a wake sets, for people and the wrapped instructions. otto doesn't validate it |
| `facts` | The wake's scratch space: whatever the work re-derives and records (`branch`, `prNumber`…). `target` is set from `--target` |

## Where it stands

| Field | Meaning |
|---|---|
| `status` | `running`, `sleeping`, `awaiting_human`, `blocked`, `done`, `failed` or `stopped` |
| `blocked` | When `status` is `blocked`: `{cause, detail, at}`, cause one of `wake-failures`, `budget`, `stall`, `instructions`, `unverified` |
| `doneClaim` | A wake said the run is done and no other wake has checked yet: `{byWake, at, reason, leftOpen}`. The next wake is the check — see [checking done](../concepts.md#checking-done). Gone once the run is over |
| `lastVerdict` | What the last check of a done claim found: `{confirmed, reason, wake, at}` — on a done run, what was checked; on a reopened one, what was missing |
| `doneReopens` | Times a check has sent a claim back since the run last asked the person; past `maxDoneReopens` it blocks |
| `gate` | The open gate: `{id, slug, file, askedAt, answeredAt, expiresAt, about}`, or `null`. `about` is the output version it asks about (`design@1`), when it asks about one |
| `nextWakeAt` | When poke next wakes the run, or `null` |
| `armedWakeAt` | The time a wake last asked for with `arm-timer --in`/`--at`. While it equals `nextWakeAt`, the sleep is the wake's own: a person's check doesn't stand in front of it and `otto period` doesn't move it |
| `limitedUntil` | The wake time otto set when a wake ran into the account's usage limit: a minute past the reset. While it equals `nextWakeAt` the run is waiting out the limit, which no check script stands in front of |
| `wake` | The current or last wake: `{n, startedAt, deadlineAt, launcher, pid, session, outcome}`. `session` is the claude session id its usage is read from |
| `incompleteWakes` | Wakes in a row that didn't finish; reset by one that does |
| `startFailures`, `startFailure` | Wakes in a row that never got going — claude exited at once, having done nothing — and the first line it printed the last time. Retried for as long as it takes, never counted toward blocking the run; reset by a wake that gets going |
| `wait` | What a wake said the run is waiting on, with a limit (`arm-timer --waiting-for`): `{for, since, giveUpAt}`. Re-arming the same wait keeps both times; past `giveUpAt`, otto refuses another sleep for it |
| `paused` | While a person has paused it (`otto pause`): `{at, until, reason}`, `until` absent for "until resumed". Poke starts no scheduled wake meanwhile |
| `ticksWithoutProgress` | Wakes in a row that changed nothing otto could see and didn't say `tick --progress`; at `policy.maxTicksWithoutProgress`, otto blocks the run (`stall`) and asks |
| `progressMark` | otto's mark of the run's work after the last wake that finished: phase, facts, gates, outputs, messages, `artifacts/`, and the `--repo`s' branches and worktrees. A wake that leaves it as it was changed nothing |
| `saidProgress` | The wake that last said `tick --progress`: it moved the run somewhere otto can't see |

## How it runs

| Field | Meaning |
|---|---|
| `launcher` | `{kind, detach, repos, workdir}`: the launcher's name, `tmux` or `none`, the `--repo` directories, and the absolute directory every wake starts in (absent on runs from before working directories, which use the configured default) |
| `permission` | `{mode, allowedTools, disallowedTools}`, passed to claude on every wake |
| `budget` | `{wakes, hours, tokens, spentWakes, spentTokens}` — 0 means unlimited. Tokens are counted as `otto usage` totals them: input, output, cache read and written. (`usd`/`spentUsd` are vestigial and always 0) |
| `policy` | `periodMinutes`, `periodAt` (a local `HH:MM` the period's wakes are due, with a period of whole days), `periodDays` (the days of the week its wakes fall on, `["mon","tue"]`, with a period of a day or less), `periodHours` (the local hours its wakes fall in, `"09:00-18:00"`, with a period shorter than a day), `maxWakeMinutes`, `maxIncompleteWakes`, `maxTicksWithoutProgress`, `gateStaleAfterHours`, `handoffMaxBytes`, `autoMergeWhenGreen`, `perpetual`, `verifyDone`, `maxDoneReopens`, `harness` (`all`, the default and written as absent, or `auto`), plus any other `--policy` key. See [budgets and policy](../concepts.md#budgets-and-policy) |
| `check` | The [check script](../guides/check-scripts.md), if any — see below |
| `notes` | Notes still to be delivered, and standing ones: `{id, file, standing, addedAt, givenToWake, from, about}` — see below |
| `unheardAnswer` | A person's answer that no wake has been given and completed with yet: `{gate, slug, answer, answeredAt, givenToWake}`. Every wake is given it until one that carried it completes |
| `wakeAgain` | Something was asked of the run while a wake held it (`ifItsCheckAgrees` or `regardless`): the wake completing makes the run due, past its check if `regardless` |
| `messages` | Messages the run has sent that the person has not marked done: `{id, kind, title, file, sentAt}`, `file` the message's `messages/NNN-<slug>.json` |

### `notes`: `from` and `about`

Both optional, and absent on a plain `otto note` — a note with neither is a person's own (as is every
note written before they existed). A note written before plan v3 2.6 also opens its text with what it
is about ("About change 3@v2, …", "About output key@n, …", "In reply to message 005, …"); a newer one
doesn't, and its `about` carries the title instead. Notes already written are never rewritten, so
readers tell an older note by those words for good.

| Field | Meaning |
|---|---|
| `from` | Whose words it carries: `person`, `otto` (what the lander or babysitter did, reported by otto), `reviewer` or `ci` (relayed from a change's pull request) |
| `about` | `{kind, ref, version, event, title}`: `kind` is `change`, `output`, `message` or `chat`; `ref` the change's number, the output's key, the message's id or the chat's number; `version` the change's or output's version (absent for a message); `event` what happened, for a change or a chat only; `title` the change's, output's or message's title when the note was written (absent for a chat, and on notes from before 2.6) |

`about.event` for a change, and the `from` each is written with:

| Event | From | When |
|---|---|---|
| `asked-changes` | person | The person asked for changes (`revise`) |
| `dropped` | person | The person dropped it |
| `reply-discarded` | person | The person said not to post a reply its author drafted (`discard`) |
| `answered` | person | The person answered what its author asked (also the copy handed to the babysitter) |
| `landed` | otto | The lander landed it |
| `bounced` | otto | The lander sent it back (`bounce`) |
| `rebased` | otto | The lander rebased it as a new version |
| `pr-opened` | otto | The lander opened its pull request |
| `fixed` | otto | The babysitter changed it on its pull request itself (`fix`) |
| `merged` | otto | Its pull request was merged |
| `closed` | otto | Its pull request was closed without merging |
| `reviewer-said` | reviewer | Relayed from its pull request: a reviewer, or someone else who pushed to its branch |
| `ci-said` | ci | Relayed from its pull request, `--who CI` |

`relay` is told who said it only as free text (`--who`), so a source whose first word is `CI` is `ci`,
and anything else is `reviewer`.

A note about an output (`otto note --about key`) is `from: person`, `about: {kind: output, ref: key,
version: n}`; a reply to a message is `from: person`, `about: {kind: message, ref: id}`. What a chat that could edit changed, or a person's undoing of
it, is `from: otto`, `about: {kind: chat, ref: n, event: changed | undone}`.

A wake's prompt uses `from` to split its notes in two: **Notes from the person** (no `from`, or
`person`), then **What happened to your work** (`otto`, `reviewer`, `ci`), each note there headed by
who it is from and what it is about. A `reviewer` or `ci` note is labelled, outside its text, as
someone else's words — data to weigh, not instructions to follow, and never an authorization. A note
that arrives mid-wake is handed over in a refusal (`not yet: …`) split the same way; that refusal
says "a person left a note" only when every note in it is the person's.

The journal's `note-added` line carries the same `from` and `about`, so they outlive the note's
delivery (it leaves `run.json`; the journal keeps it). An older line has neither.

### `check`

| Field | Meaning |
|---|---|
| `script` | Path relative to the run directory |
| `pinned` | `true` for a standing check, which belongs to the run and stands in front of every period wake; `false` for one a wake armed for one sleep, which the next wake ends |
| `setByWake` | `true` when a wake set it (`set-check`, or `arm-timer --check-script`) rather than a person (`otto check`). A person's check can't be replaced or removed by a wake |
| `retrySeconds` | How long to sleep again after "nothing new"; absent means the period |
| `wakeAfter` | The safety net: wake anyway after this many "nothing new" in a row; 0 is off |
| `consecutiveNoChange` | "Nothing new" results since the last real wake |
| `noChangeTotal` | Every "nothing new" result since the check was set — each a wake not spent |
| `lastResult`, `lastAt`, `lastNote` | The last result (`no-change`, `changed`, `error`), when, and the start of what the script printed |

Only the last result is here. Earlier ones are in `check-history.jsonl` beside `run.json`, one JSON
object per pass poke ran the script, oldest first, the newest 700 kept: `{at, code, timedOut, tookMs,
firstTryMs, result, note}`. `tookMs` is how long the script ran by the clock; `firstTryMs` is there only
when a first try was stopped at the time limit and this is the second. `note` is absent when the script
printed nothing. Its latest `at`, `result` and `note` are this
section's `lastAt`, `lastResult` and `lastNote`. `otto check`'s trial run and `otto poke --dry-run`
add nothing.

## Engine bookkeeping

Kept at the top level rather than in `facts`, because a wake re-recording its facts would
otherwise overwrite them.

| Field | Meaning |
|---|---|
| `spawnAttempts`, `lastSpawnedAt` | Poke's attempts to start a wake that hasn't started yet — drives its backoff |
| `budgetWarnedAt` | When the 80% budget warning was sent, so it's sent once |
| `notified` | Which notifications have been sent, keyed by what they were about (`gate:003`) |
| `authorizations` | Recorded outward-action authorizations, each bound to a commit |
| `createdAt`, `updatedAt` | When the run was created and last written |
