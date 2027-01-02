# The journal

`~/.otto/runs/<id>/journal.jsonl` is the run's history: one JSON object per line, append-only,
each with an `event` name and a `ts` timestamp. It is the only honest account of a run a week
later. Read it with `otto logs <id>` (formatted, with `--event`, `--since`, `--decisions` and
`-f`), or `otto state tail <id>` for the raw lines.

The events below are otto's own. Wrapped instructions can also journal anything they like with
`otto state log <id> --event <name>` — `error` for each real failure, by convention, and one line
per cycle for a run that repeats — so a journal may contain names not listed here. Those lines are
the run's [activity](../concepts.md#activity).

`otto logs --decisions` keeps the turning points: `run-created`, `phase-changed`,
`status-changed`, the done-claim events, the gate events, the note events, `check-set`, `check-cleared`, `period-set`, `policy-set`,
the budget events, the wake failures, and `usage-limited`.

## The run

| Event | Fields | When |
|---|---|---|
| `run-created` | `wraps`, `ref`, `goal`, `doneCondition`, `perpetual`, `phase`, `target`, `launcher` | `otto run` created it |
| `phase-changed` | `from`, `to`, `status`, `note` | A wake entered a new phase |
| `status-changed` | `from`, `to`, `reason`, `because`, `leftOpen` | The status changed; `because` is the cause when it became `blocked`, and `leftOpen` the [todo](../concepts.md#the-todo) items still open when it became `done` |
| `done-claimed` | `wake`, `reason`, `leftOpen` | A wake said the run is done; the next wake [checks it](../concepts.md#checking-done) before it is. `reason` is what the wake said, `leftOpen` its todo items still open |
| `done-verified` | `reason`, `claimedBy` | The check found the claim holds: `reason` is what it checked, `claimedBy` the wake that claimed. A `status-changed` to `done` follows |
| `done-reopened` | `reason`, `reopens` | The check found the claim doesn't hold, and the run went back to work: `reason` is what was missing, `reopens` how many times in a row |
| `facts-recorded` | `facts` | A wake recorded facts it re-derived |
| `done-condition-set` | `doneCondition`, `previous`, `gate` | A wake wrote the done condition a person agreed at `gate`; `previous`, when there was one before |
| `renamed` | `from`, `to` | A person renamed the run (`otto rename`) |
| `renumbered` | `from` | `otto renumber` gave a run from before numbering its number; `from` is its old id |

## Wakes

| Event | Fields | When |
|---|---|---|
| `wake-started` | `wake`, `deadlineAt`, `launcher`, `session`, `cause`, `harness`, `modules` | A wake began. `harness` is the run's `policy.harness` then (`all` or `auto`) and `modules` the harness modules it was given in full; both absent on wakes from before they were recorded. `session` is the claude session it runs as, which names its transcript (`<session>.jsonl` under the run's own Claude folder, `$OTTO_HOME/sandbox/claude/<id>/projects/`, or else `~/.claude/projects/`); absent on wakes from before it was recorded. `cause` is [what started it](#why-a-wake-started); absent on wakes from before it was recorded, which `otto logs` shows as `not recorded` |
| `wake-spent` | `turns`, `spentWakes`, `spentTokens`, `inputTokens`, `outputTokens`, `cacheRead`, `cacheCreation`, `toolErrors` | What the wake used, read from its session transcript. `spentWakes` and `spentTokens` are the run's totals so far |
| `usage-unavailable` | `note` | The transcript couldn't be read (common under a sandbox); the wake still counts |
| `sandbox-refused` | `why` | [The sandbox wrapper](../guides/sandboxing.md#otto-s-own-sandbox) wouldn't start anything, or `otto wake` or `otto chat` wouldn't because the run [disagrees with its record](../guides/sandboxing.md#a-run-that-disagrees-with-its-record), and why |
| `live-tests-requested` | `n`, `commit`, `tests` | A wake asked, with `otto state live-tests`, for a commit's live tests to be run from outside the sandbox under the run's own profile; poke starts them. The request is `live-tests/<n>/request.json` in the run's directory |
| `live-tests-finished` | `n`, `state` | Those live tests ended: `ok`, `failed` or `couldnt-run`. What each test said, and why, is in `live-tests/<n>/result.json`, with their logs beside it and the token removed |
| `sandbox-observed` | `mode`, `launcher`, `previousLauncher` | A person ran [`otto sandbox observe`](../guides/sandboxing.md#moving-a-run-in-and-out): the run's record was written (or kept) with `mode` `report`, and its wakes go through `launcher` where they went through `previousLauncher`. From the next wake |
| `sandbox-enforced` | same | A person ran `otto sandbox enforce`: the same, with `mode` `enforce` |
| `sandbox-off` | `launcher`, `previousLauncher` | A person ran `otto sandbox off`: the record is gone and the run is back under `launcher`, having been under `previousLauncher` |
| `sign-in-waiting` | `until`, `expiresAt` | A sandboxed wake wasn't started yet: Claude's sign-in runs out at `expiresAt`, before the wake would end, and claude renews it only in its last minutes. The run sleeps and the wake starts at `until`. See [when the sign-in is about to run out](../guides/sandboxing.md#when-the-sign-in-is-about-to-run-out) |
| `sign-in-renewed` | `wasExpiringAt` | Before a sandboxed wake, otto had claude renew a sign-in that was about to run out (or had), and it now lasts |
| `wake-reported-error` | `exitCode`, `timedOut`, `turns` | The wake's process exited non-zero or timed out |
| `handoff-refused` | `reason` | `otto state handoff` refused a handoff — past its cap, or with otto's own words in `Where this is` or `Needs` — and the wake has to write it again |
| `wake-complete` | `status`, `progress` | The wake passed the [contract](../concepts.md#the-contract). `progress`: it changed something otto can see, or said `tick --progress` |
| `wake-incomplete` | `reason`, `consecutive` | It didn't; it will be retried after a backoff |
| `usage-limited` | `limit`, `resetsAt` | It ran into the account's usage limit (`limit` is claude's name for which, e.g. `five_hour`). Not counted as incomplete: the run sleeps until `resetsAt` |
| `wake-killed` | `reason`, `wake`, `pid`, `deadlineAt`, `outcome`, `holder`, `holderRecord`, `signalLanded`, `tmuxKilled` | Poke killed a wake past its deadline. `wake`, `pid`, `deadlineAt` and `outcome` are that wake's, as the decision saw them; `outcome` is `null` when it had none. `holder` compares the [record beside the lock](../concepts.md#where-everything-lives) with that wake: `this-wake` when both its number and pid match, `not-this-wake` when they don't (a leftover, a wake too new to have its number, or something that isn't a wake), `not-known` when there is no record. `holderRecord` is what the record said (`pid`, `wake`, `at`), whoever's it was. It says who took the lock last, not who holds it now: a wake killed outright leaves a matching record behind, so read `this-wake` with `signalLanded`. `signalLanded` and `tmuxKilled` say whether a kill actually landed. All but `reason` are absent on kills from before they were recorded, which `otto logs` shows as `not recorded` |
| `spawn-abandoned` | `reason` | Poke gave up trying to start a wake that never started (said once) |
| `start-failed` | `reason`, `consecutive` | A wake never got going — claude exited at once, having done nothing; `reason` is what it printed. Retried on a backoff for as long as it takes, never counted toward blocking the run |

## Waiting

| Event | Fields | When |
|---|---|---|
| `timer-armed` | `nextWakeAt`, `note`, `cause` | A sleep was scheduled — by a wake, the period (`note: period`), a retry backoff, or something that wants the run back soon. `cause` is what the wake it brings will say it was for, when that is more than a time coming round: `change-landed`, `note` or `asked-mid-wake` |
| `waiting` | `for`, `giveUpAt` | A wake started waiting on something, with a limit (`arm-timer --waiting-for --give-up-after`) |
| `wait-overdue` | `for`, `since`, `giveUpAt` | A wake tried to sleep again for a wait whose limit had passed; otto refused, and armed nothing |
| `tick` / `noop-tick` | `ticksWithoutProgress`, `note` | A wake said it moved the run where otto can't see (`--progress`) / said what a look found. otto counts wakes that change nothing itself, so a plain tick adds nothing to the count |
| `period-set` | `periodMinutes`, `previousMinutes`, `at`, `previousAt`, `days`, `previousDays`, `hours`, `previousHours` | A person changed the period, or the time of day, days of the week or hours of the day it wakes |
| `policy-set` | `set`, `previous` | A person changed policy keys with `otto policy`: what each was set to, and what it was (`null` for none) |
| `check-set` | `script`, `wakeAfter`, `by` | A standing check script was set, by a `person` (`otto check`) or a `wake` (`set-check`) |
| `check-cleared` | `script`, `by` | The standing check was removed, by a `person` or a `wake` |
| `check-ran` | `result`, `consecutiveNoChange`, `note`, `code`, `timedOut`, `tookMs`, `firstTryMs` | A check script reported a change or an error. An error says why: `code` is what the script exited with (124 for a timeout) and `timedOut` is there, true, when it was stopped at its time limit; `tookMs` is how long it ran by the clock (far over 10 seconds: the machine slept meanwhile); `firstTryMs` is there when a first try was stopped at the limit and the script was run once more, and is how long that one ran. A change has none of them. Written once per result: a wake it called for that could not start that pass is started on a later one without the script being asked again. "Nothing new" is never journaled — see `check` in `run.json`, and `check-history.jsonl` for every pass |

## People

| Event | Fields | When |
|---|---|---|
| `gate-opened` | `gate`, `slug`, `phase`, `expiresAt`, `about` | A wake asked a question; `about` is the output version it asks about (`design@1`), whose review the answer becomes |
| `gate-closed` | `gate`, `slug`, `askedAt`, `answeredAt`, `answer` | It was answered; `answer` is verbatim |
| `gate-expired` | same | Its expiry passed with no answer |
| `note-added` | `note`, `file`, `standing`, `from`, `about` | A note was left for the run. `from` and `about` are as on the note in [`run.json`](run-json.md#notes-from-and-about) — who it is from (`otto`, `reviewer`, `ci`, `person`) and the change, output or message it is about. Both are absent on a person's own plain note, and on every line written before otto recorded them |
| `notes-delivered` | `notes`, `wake` | A completed wake carried these one-off notes |
| `feedback-sent` | `report`, `wake` | The wake told otto's maker what got in its way; the report is number `report` in `$OTTO_HOME/feedback.jsonl` (`otto feedback`) |
| `feedback-assigned` | `report`, `wake` | The driver run filed work in the queue (`otto state assign`); the item is number `report` in `$OTTO_HOME/feedback.jsonl` |
| `notes-given-late` | `notes`, `wake`, `before` | The wake was about to ask (`gate`), claim done (`done`) or confirm a claim (`confirm`) without these notes, added while it ran: refused once, and given them |
| `note-dropped` | `note`, `standing` | A person withdrew a note |
| `notified` | `key`, `title`, `message` | Poke sent a desktop notification |
| `message-sent` | `message`, `kind`, `title`, `file` | A wake sent the person a message (`otto state message`): a `report`, a `draft` or an `update` |
| `message-done` | `message`, `reply`, `note` | The person marked it done (`otto inbox done`); a `reply` became `note` |
| `output-published` | `output`, `version`, `title`, `stage`, `file`, `link` | A wake published a version of an output (`otto state publish`) — the first when `version` is 1. Its text is at `file`, or it lives at `link` |
| `output-state` | `output`, `state`, `by`, `note` | An output was marked `waiting`, `done` or `dropped` — by the `person` ("I sent it", `otto outputs --mark`) or a `wake` (`otto state output-state`) |
| `stages-set` | `stages` | A wake declared the steps its work moves through (`otto state stages`) |
| `status-not-updated` | `wake`, `since`, `said` | Wake `wake` said something new (`said`: an output, a message, a question) and left the run's status as wake `since` published it. Flagged, not refused: the wake still completes, and the run's page says the status may be out of date until the next `otto state publish --status` |
| `change-submitted` | `change`, `version`, `title`, `sha`, `branch` | A wake handed back code committed on `branch` as a [change](../concepts.md#changes-code-handed-back) (`otto state change submit`) — its first version when `version` is 1 |
| `change-moved` | `change`, `state`, `by`, `what` | A change moved on: approved, sent back, dropped, landed, cleaned up. `by` is `person`, `author`, the lander's run id, or `otto` when a change that said approved with no [approval on record](approvals.md) went back to the person; `what` says it as the change's history on the page does |
| `change-witnessed` | `of`, `version`, `sha` | This run filed a [witness's report](../concepts.md#changes-code-handed-back) on version `version` of change `of` (`<run>/<number>`), whose commit is `sha`. Nothing is written in the change's own journal |
| `land-requested` | `change`, `run`, `n`, `head` | In the lander's journal: it asked otto to land this commit as that change (`otto state change request-land`). The request proves nothing; the landing step decides |
| `land-result` | `change`, `run`, `n`, `head`, `verdict`, `why`, `pushed`, `judgedOn` | In the lander's journal: what the landing step decided about a request, outside any wake. `verdict` is `landed`, `base moved`, `remote refused` or `refused`, with `why`; `pushed` is the commit it put on the base branch; `judgedOn` is what it went by, all from the approval on record and the remote: the change's `state`, the approved `version`, `approvedSha` and `approvedPatchId`, the `repo`, `base` and `remote` (and `remoteFrom`: the approval on record, or the repository's config for an approval from before it kept one), the `remoteBase` the remote gave it, and the requested commit's `patchId` against that. The same is kept in `$OTTO_HOME/landings/<run>/<n>.json`, and a result that isn't `landed` is said on the change as a `change-moved` by `otto` |
| `land-install` | `change`, `run`, `n`, `commit`, `state`, `why` | In the lander's journal: the install that followed a landing on the otto repository is over. `state` is `installed` or `failed`, with `why` (what `install.sh` exited with and its last line, or that it died; on `installed`, which otto has the commit when it had no install of its own because a newer one waiting with it was installed). One landing is installed at a time. Only now is the change marked landed and its author told. |
| `paused` | `until`, `reason` | A person paused the run (`otto pause`) |
| `chat-started` | `session`, `launcher`, `edits`, `chat` | A person opened a [chat](../concepts.md#chats) about the run (`otto chat`). Not a wake: it changes nothing but the folders in `edits`, present when it may edit (`otto chat-edits`); it then holds the wake lock, and the run's wakes wait until it ends. `chat` is its number: the folders' copy is `chats/<chat>/` |
| `chat-ended` | `session`, `turns`, `inputTokens`, `outputTokens`, `cacheRead`, `cacheCreation`, `notes`, `chat`, `changed` | The chat ended: what it used, read from its transcript (the token fields are absent when that couldn't be read), and `notes`, those left while it was open. For a chat that may edit, `chat` as on `chat-started` and `changed`, the files it changed; the diff is `chats/<chat>.diff` |
| `guide-read` | `topic`, `wake` | A wake read a guide topic on demand with `otto state guide <topic>` (`wake` is the run's current wake number). Written only when `OTTO_RUN_ID` names an existing run; a run on `policy.harness=auto` is given in full a module read in two or more wakes |
| `chat-undone` | `chat`, `files` | The person put back the files chat `chat` changed, as they were before it (`otto chat undo`) |
| `unpaused` | `by` | The pause ended: by a `person` (`otto resume`) or `time` |

## Budgets, locks and authorizations

| Event | Fields | When |
|---|---|---|
| `budget-warning` | `fractionSpent`, `budget` | 80% of a budget is spent (once) |
| `budget-exhausted` | `reason` | A budget ran out; the run is `blocked` |
| `lock-acquired` / `lock-released` | `repo` | A wake claimed or released a repo |
| `lock-broken` | `repo`, `previousOwner`, `reason` | A dead run's lock was broken |
| `lock-lost` | `repo`, `takenBy`, `reason` | This run's lock was broken by another |
| `authorized` | `action`, `item`, `head`, `by`, `source` | An outward action was authorized for one commit |

## Why a wake started

`cause` on `wake-started` says what brought it. A line with no `cause` is from before it was recorded.

| `cause` | What brought the wake |
|---|---|
| `period` | The run's period came round, with no check in front of it |
| `timer` | A timer the last wake armed for itself came due |
| `check-changed` | A check script in front of a due wake reported a change |
| `check-error` | A check script failed or timed out, and poke woke the run to look |
| `check-safety-net` | A check said "nothing new" `wakeAfter` times in a row, and poke woke the run anyway |
| `gate-answered` | A person answered its gate |
| `gate-expired` | Its gate's time ran out, and a wake has to record the silence |
| `note` | Something was said for it to read: a note, a reply to its message, or word about a change of its that wants more work |
| `person` | A person started it: `otto run`, `otto wake`, `otto resume`, the web page |
| `change-approved` | A person approved a change, and this is the lander being started to land it |
| `change-landed` | A change of this run's landed |
| `retry` | Again, after a wake that didn't finish, a usage limit, or a start that produced no wake |
| `asked-mid-wake` | Something was asked of the run while its last wake was running, too late for that wake |
| `stranded` | Poke found nothing running, no gate and no wake time |
| `follow-on-claim` | Straight after the wake that claimed done: this one checks the claim |
| `follow-on-reopen` | Straight after the check that sent a claim back: this one does the fix |
| `follow-on-answer` | Straight after a wake that a person's answer arrived too late for: this one is given it |
