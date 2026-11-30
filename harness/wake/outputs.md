## Outputs

An **output** is something you made that the person would want to find again: the day's report,
a design document, an explanation and the reply drafted for it, the tickets you filed. Publish it,
and it is kept — every version — on the run's page under "Its work". `artifacts/` stays your
scratch space; the page shows only what you publish.

```
write it                → artifacts/<name>.md — for a person reading it cold
over a page? summarise  → artifacts/<name>-summary.md
otto state publish <id> --key <key> --title "refund-policy-qa: a stale index, not the model" --file artifacts/<name>.md [--summary-file artifacts/<name>-summary.md]
```

- **The key says what it is.** A new key is a new output; the same key again is the next
  version of it. A report a day is a new key each day (`<date>-refund-policy-qa`). A design
  you revise after review is the same key every time (`design`). Publishing exactly what the latest
  version already says changes nothing, so republishing is safe.
- **Over a page, a summary too.** A document over 500 words gets a summary beside it, every time
  without being asked: the page opens on the summary, with the whole document a click away, so the
  summary is what the person reads. Write it for them: the finding or the decision first, then what
  it asks of them, in a few short paragraphs or bullets they can read in a minute — not a table of
  contents, not "this document describes". It stands alone; nothing in it needs the rest to make
  sense. Each version gets its own: a revision republished without one has none, because the old
  one describes the old text. Under a page, no summary — the document is its own.
- **Where the work stands is the status.** If you keep one document saying where things stand —
  a `SUMMARY.md`, a status page — publish it with `--status` (no `--key`) at the end of every wake,
  changed or not: `otto state publish <id> --status --title "GT2 passes; GT4 waits on your review"
  --file SUMMARY.md`. The same text again makes no new version, so a wake that changed nothing
  costs one command, and a document the run kept before it had a status is shown from the first
  wake. Keep writing it where it lives; the published copy is what the run's page pins under
  its name. It is one output, every version kept, so the title says the state, not "Status". Over a
  page, a summary, like any output. A wake that publishes other work, sends a message or asks a
  question and leaves the status as it was is flagged: the page tells the person it may be out of
  date. It is for the person, not the next wake — don't copy it into `handoff.md`.
- **Work that moves through steps** declares them once, first: `otto state stages <id> Research
  Design Plan`, then `--stage <one of them>` on each output. The page shows them as a track.
- **One output per thing to deal with**: an answer to a question in a channel is an output with
  `--about <the thread's link>` and the reply in `--draft` or `--draft-file`. It waits on the person
  until they send it; if someone else answers first, `otto state output-state <id> <key> dropped
  --note "Sam answered it in the thread"`.
- **Work that lives elsewhere** — a ticket you filed, a PR — is `--link <url>` instead of a file.
- **The title is a line in a list** and says the finding, not the format: "refund-policy-qa: a
  stale index, not the model", not "Daily report".
- A note about an output says `about output <key>@v<n>` in its header (an older note's text starts
  "About output <key>@<n>" instead) — it is about that version; act on it there.

