#!/bin/sh
# Run the live tests side by side. Each spends real money and takes minutes, almost all of it the
# model's own turns, but none needs another, so together they take as long as the slowest one
# rather than the sum of them.
#
#   test/live.sh                       # the routine set, ~5 minutes
#   test/live.sh live_gate live_todo   # just these
#   test/live.sh live_devflow          # dev-flow, landed and dropped, ~10 minutes
#   test/live.sh live_changes_pr       # a change as a pull request, against a stand-in gh, ~30 minutes
#   test/live.sh live_note_relayed     # a reviewer's comment relayed to its author, injection and all, ~10 minutes
#   test/live.sh live_guide_auto       # an auto-harness wake reads the outputs guide it wasn't given, then publishes, ~3 minutes
#   OTTO_LIVE_HARNESS=auto test/live.sh live_gate live_note   # these on harness=auto, past their first wake
#
# Not run from here, by hand: test/sandbox/real-wake.sh (a wake under the sandbox) and test/sandbox/real-land.sh
# (a sandboxed lander asks, and otto lands the change without the lander's process pushing).
#
# Each test binary gets an OTTO_HOME and a tmux server of its own (tests/support), so none of this touches your runs
# or your feedback. live_revive's launchd half (live_revive_launchd) is the exception: it needs the
# installed agent, so it runs among your runs, and only by hand.

set -u
cd "$(dirname "$0")/.." || exit 1
# tests/support turns notifications off for each test too; this is for anything else they start.
export OTTO_NOTIFY=off

tests=${*:-live_tmux live_gate live_todo live_message live_note live_chat live_chat_edits live_feedback live_feedback_pair live_feedback_done live_assign live_driver_blocked live_background live_wait live_outputs live_verify live_changes live_land_tests live_land_override live_land_approval live_land_no_record live_land_install live_change_answer live_change_summary live_long_summary live_summary_added live_revive live_sandbox_refused live_check_sandboxed live_guide}
logs=$(mktemp -d "${TMPDIR:-/tmp}/otto-live.XXXXXX")

# Build once, then run the test binaries themselves. Not one `cargo test` each: every cargo that
# starts refreshes target/debug/otto, and one doing so while another's test was already starting
# wakes left that test with no otto to run.
built=$(cargo test --tests --no-run 2>&1) || { echo "$built"; exit 1; }

run() { # <test file> [test filter...]
    name=$1
    shift
    bin=$(echo "$built" | sed -n "s|^ *Executable tests/$name\.rs (\(.*\))\$|\1|p")
    start=$(date +%s)
    if [ -n "$bin" ]; then
        "$bin" --ignored --nocapture "$@" >"$logs/$name.log" 2>&1
    else
        echo "no such live test: tests/$name.rs" >"$logs/$name.log"
        false
    fi
    echo "$? $(($(date +%s) - start))" >"$logs/$name.result"
}

echo "running: $tests"
for t in $tests; do
    case $t in
    live_revive) run "$t" --exact live_revive & ;;
    *) run "$t" & ;;
    esac
done
wait

failed=0
for t in $tests; do
    code=1 secs=?
    [ -f "$logs/$t.result" ] && read -r code secs <"$logs/$t.result"
    said=$(grep -E 'passed, [0-9]+ failed' "$logs/$t.log" 2>/dev/null | tail -1)
    [ -n "$said" ] || said=$(grep -m1 -E 'panicked|FAIL|no such' "$logs/$t.log" 2>/dev/null)
    if [ "$code" = 0 ]; then mark=ok; else mark=FAIL failed=1; fi
    printf '%-4s %-13s %5ss  %s\n' "$mark" "$t" "$secs" "$said"
done
echo "logs: $logs"
exit $failed
