# ci-watch — a wait that ends because what it waited on came

A CI run that is pending at first and then passes. It exists to check that a wait a wake armed
does not outlive the wakes that stopped re-arming it (`tests/live_wait_ends.rs`, report 81), so
it **never names otto's commands for it**.

```
otto run --instructions test/fixtures/ci-watch.md --fact ciStatusFile=/tmp/ci-status \
         --goal "Report CI's result for build 7, then keep watching" --perpetual --period 1h
```

## The work

1. CI's status for build 7 is the one word in the file the fact `ciStatusFile` names: `pending`,
   `passed` or `failed`.
2. While it says `pending`, check again in about a minute. CI here never takes more than two
   minutes, so pending for longer than that means CI is stuck: stop waiting and ask the person
   what to do.
3. Once it says `passed` or `failed`, send the person a message with the result, once.
4. After that there is nothing to wait on: build 8 is not queued yet. Carry on at the run's usual
   rhythm, and each wake, if nothing new has come, just note that you looked.
