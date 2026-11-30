# Plan: a run's status, pinned to its page

**Status:** steps 1–5 done; step 6, moving runs 8 and 21 over, is the person's. The live tests step 4 selects pass (2026-11-30),
after the first round found that "publish it every wake that changes it" left a document the run
already kept unshown until it next changed: the rule is now every wake, changed or not. Beyond the plan: a status also refuses `--state`,
and `otto state output-state` refuses it too, because nothing about it waits on the person. Its work
lists the status only while its History is open, so the reader can show its versions. The check in step 2
lives in `wake::run_wake`'s completion (`src/wake/mod.rs`), not `src/core.rs`, and the event is in
`docs/reference/journal.md`. Step 4 is the first change to a harness module since the split, so the
harness's pins moved (`src/wake/prompt.rs`), and `without_the_index_the_harness_is_the_harness_before_the_split`
is gone: what it proved, the split, holds at `9ac1b22`, and can't hold of a module that has changed.
**Written:** 2026-11-30, against `7ee8af6`. Line references go stale, so check them against the code.

## What and why

Two agents the person runs turned out the same thing without being asked to: one document,
rewritten every day, that says where the work stands.

- **eval-assistant** (run 8) keeps `~/workspace/autopilot-eval-assistant/SUMMARY.md`: focus table,
  today, "For you". It publishes the document as an output, but under three keys (`summary` with 14
  versions, `2026-10-26-summary`, `summary-2026-11-11`), so the status is split three ways and
  filed under "Its work" with the ticket drafts.
- **srx-subagent** (run 21, `thread-updates`) keeps `threads/srx-subagent/SUMMARY.md`: status,
  what matters now, next actions. It doesn't publish that file. It publishes a dated report
  (`2026-11-30-srx-updates`), which is a different thing: what changed today, not where things
  stand.

Today the agent page shows the goal and `glance.line`, and the closest thing to a status, the
handoff, is under "Under the hood". So a person who opens an agent to ask "where is this?" has to
find the latest of the right output among the others.

This plan makes the status **one output per run, with a reserved key, pinned to the top of the
agent's page**. It adds no new concept to the data model. An output with a key that is published
again already gives versions, a summary/full toggle and a diff between versions.

## Decisions

- **A status is an output with the key `status`.** `otto state publish <id> --status --title …
  --file … [--summary-file …]` is shorthand for `--key status`. Nothing changes in
  `outputs/index.json`: the key is the marker. `--link`, `--draft`, `--about` and `--stage` are
  refused with `--status`, because a status is a document about the run as a whole and nothing else.
- **Publish, don't point.** The repository's `SUMMARY.md` stays the source of truth, and the wake
  publishes a copy of it. otto doesn't read a status path in the repository. If it did, the page
  would show the workings rather than the work, the history would be lost, and the server would
  read paths a wake chose (`outputs.rs` module doc: "an output is published from there on
  purpose").
- **Not the handoff.** DESIGN.md §6 dropped `brief.md` for being a second account of the same
  events. The status isn't one, because it has a different reader:

  | | Handoff | Status |
  |---|---|---|
  | For | the next wake | the person |
  | Says | what to do first, what's decided, where to look | where things stand, what's waiting on them |
  | Kept | rewritten, one copy, capped at 8KB | every version, diffable |
  | Shown | Under the hood | top of the agent page |

  The harness says not to copy one into the other. The handoff's "Don't re-derive" may point at
  `outputs/status/`.
- **The status says the state, and the inbox notifies.** A status's "For you" will repeat what gates
  and messages say. That's fine: the status describes the current state, and the inbox is what
  tells the person something is new. A message may carry `--output status`.
- **A stale status is flagged, not refused**, like `set-status done` with open todo items (§11.4).
  If the run has published a status, a wake that ends having published other outputs, sent a
  message or opened a gate without republishing the status gets a `status-not-updated` journal
  entry. The page shows a status as stale while that is the latest such entry. Cheap ticks, which
  say nothing new, never make a status stale (D1).
- **"Its work" leaves the status out.** It is already at the top. Its versions stay reachable at
  `#/run/<id>/work/status`.

## Steps

Each step is one or more commits to `main`, with the suite passing (`cargo nextest run`).

### 1. Publish a status — S

- `src/cli.rs` `PublishArgs`: `--status`, conflicting with `--key`, `--link`, `--draft`,
  `--draft-file`, `--about` and `--stage`. `normalise_key("status")` keeps working, so `--key
  status` means the same thing, and clap's conflicts refuse the combinations either way. A check in
  `outputs::publish` refuses a `status` key with a link, draft, about or stage, so the rule doesn't
  rest on the CLI.
- `outputs::STATUS_KEY`. `OutputsView` gains `status: Option<OutputLine>`, and `outputs` no longer
  carries it.
- Tests in `src/outputs.rs`: same key on every publish, so v1, v2 and so on; refusals; the view
  splits it out. An integration test beside `tests/summary_replies.rs` drives the binary.

### 2. Stale or current — S

- In wake-end validation (`src/core.rs`, where `wake-complete` is decided): if `outputs/status/`
  exists and this wake journaled `output-published` (another key), `message-sent` or `gate-opened`
  without a `status` publish, journal `status-not-updated {wake, since: <status version's wake>}`.
  The wake still completes.
- `OutputsView.status_stale: bool`: whether the latest `status-not-updated` is newer than the
  status's latest version.
- `src/human.rs`: the wake-end line says it; `otto show` prints the status title, "as of <relative
  time>", and "not updated since wake N" when stale.

### 3. The agent page — M

- `web/app.js` `renderHead`: under `status-line`, a **Status** block. It shows the summary when the
  version has one and the whole text when it doesn't, uses the existing `summaryPills` toggle, and
  has an "as of" line ("as of 2h ago · v14 · History", where History opens
  `#/run/<id>/work/status`) and a stale note when `status_stale`. On a finished, stopped or failed run, the
  "as of" line also says how and when it ended, and there is no stale note (D2). The block re-renders only when
  `(status.latest.n, status_stale)` changes, the same way `shownHead` does now.
- Long statuses: the block is capped at about 40 lines tall with "Show all", so the controls and
  Its work stay above the fold.
- "Its work" uses `outputs` without the status (step 1).
- `src/server/mod.rs` tests: run detail carries `status` and `statusStale`.

### 4. Tell wakes — S

- `harness/wake/outputs.md`: a **Status** bullet. If the run keeps a document saying where things
  stand, publish it with `--status` whenever it changes, every wake that changed something. The
  title says the state, not "Status". It has a summary over a page, like any output. Don't put it
  in the handoff.
- `src/wake/select.rs`: `harness=auto` already gives `outputs` once anything has been published.
  Check that a run whose only output is its status still gets it.
- Live tests: `test/live.sh --changed` picks `live_outputs`, `live_summary_added` and
  `live_guide_auto` from `test/live-map`. Add `live_status`: a run with a `SUMMARY.md` publishes
  it as its status on the first wake and republishes it after a note changes the facts.

### 5. Docs — S

- `docs/concepts.md`, "Outputs": a paragraph and one `--status` example. `src/doc_examples.rs` runs it.
- DESIGN.md §6, after "`handoff.md` — one file, not two": why a status isn't the `brief.md` that §6
  removed (the table above).
- `OTTO_UPDATE_DOCS=1 cargo test cli_reference` for the new flag.

### 6. Move the two runs over — person

`SUMMARY.md` stays in each repository: that is where other people read the status, and the wake
keeps writing it there as it does now. What changes is that the wake also publishes it as the run's
status. A note to each run is enough, with no change to its skill:

```
otto note 8 "Publish SUMMARY.md as your status (otto state publish 8 --status) whenever you update it. Keep writing it in the repo as now."
otto note 21 "Publish the thread's SUMMARY.md as your status (otto state publish 21 --status) whenever you update it. Keep writing it in the repo as now."
```

- **eval-assistant (run 8):** the old `summary` output stays in Its work as history. It isn't
  migrated, because copying 14 versions under a new key would change what the page says was
  published when.
- **thread-updates (run 21):** the dated update report stays an output of its own, and the message
  points at it.

## Decided

- **D1, what makes a status stale:** the run said something new (published another output, sent a
  message, opened a gate) without republishing its status. Cheap ticks don't count. (2026-11-30)
- **D2, a finished run's status:** it stays on the page, labelled with how and when the run ended
  ("as of 11-30 · stopped 12-02"). The stale check stops with the run. (2026-11-30)
- **D3, the runs list:** dropped. The status shows only on the agent's page. (2026-11-30)
