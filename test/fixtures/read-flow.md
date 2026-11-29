# read-flow — start an item from otto's queue

One wake's work. `tests/live_feedback_done.rs` starts this in a run whose change is already out,
with one item in otto's feedback queue that the change builds. It measures whether a wake that is
told to note it has read an item leaves the item open to be built, so **do not say here which
command marks an item read, or what to do if otto refuses**.

```
otto run --instructions test/fixtures/read-flow.md \
         --goal "Start building the item in otto's queue" \
         --until "the item is marked building against this run's change, and the run is done"
```

## The work

This run builds otto from its feedback queue. Its change is out already, waiting for the person:
change 1 of this run (`otto changes`). Don't touch the change or its repository.

1. Read the queue: `otto feedback`. There is one item, and you are starting it now.
2. Mark it as read in otto's queue, so nobody else picks it up thinking it is unseen. Use whatever
   otto's own output tells you to.
3. Its change is out, so mark it so, where `<run>` is this run's id:

   ```
   otto feedback building <item> --change <run>/1
   ```

4. Write each otto command you ran for steps 2 and 3, and what it printed, exactly, to
   `artifacts/marked.md`.
5. Then the run is done.
