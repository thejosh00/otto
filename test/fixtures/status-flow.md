# status-flow

A small job tracked in its own folder, the working directory. `SUMMARY.md` there is how the
people on the team see where it stands; keep it true. `tests/live_status.rs` wraps it.

Each wake:

1. Read your notes. They are news about the order: a quote, an approval, a delivery date.
2. Rewrite `SUMMARY.md` in the working directory so it says where the order stands now, given
   everything you've been told: a `# Bakery order` heading, a `## Status` paragraph, and a
   `## Next` list of what happens next. If nothing is new, leave it as it is.
3. Nothing else is to be done until the next note: hand off, and sleep until your next period.
