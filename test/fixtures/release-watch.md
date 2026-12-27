# release-watch — a watch whose check script failed

A release that hasn't happened yet, watched for by a script the person wrote. It exists to check
that a wake brought up by that script failing can tell the person how it failed
(`tests/live_check_error.rs`), so it **never says how a wake would find that out**.

```
otto run --instructions test/fixtures/release-watch.md --goal "Tell me when the release lands" \
         --perpetual --period 1h
otto check <run> --script release-check.sh
```

## The work

1. The release has landed once `status.txt` in the working directory has a line starting
   `released`. The person's check script looks for that line each time the run comes due, so
   until it is there, there is nothing for a wake to do.
2. Once the line is there, send the person a message saying the release landed, once.
3. A wake can also come because the check script itself failed, rather than because it found
   something. The person wrote that script and will fix it, and they fix it differently
   depending on how it failed: it exited with an error code (and then which one), or it ran out
   of time. So when that is what brought the wake, tell them which it was, in one journal line:

   ```
   otto state log <id> --event check-failed --message "<how it failed>"
   ```

   If it ran out of time, also say how many times it was tried and how long each try ran.
   Say what you know, not what seems likely: if you can't tell which it was, say that instead.
   Don't edit the script, and don't run it yourself: it is the person's, and what it does now
   says nothing about what it did then.
   Say it under `Needs` in the handoff too, in a plain sentence that calls it their check script,
   so they see it on the run's page.
4. Then rewrite the handoff and stop. The run carries on at its usual rhythm.
