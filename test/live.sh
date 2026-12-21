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
#   test/live.sh live_handoff          # a wake whose piped handoff arrives empty is refused and writes a real one, ~2 minutes
#   test/live.sh live_handoff_section  # a wake refused --section on an earlier handoff is told the command, ~2 minutes
#   test/live.sh live_check_error      # a wake brought up by its check script timing out tells the person how it failed, ~1 minute
#   OTTO_LIVE_HARNESS=auto test/live.sh live_gate live_note   # these on harness=auto, past their first wake
#   test/live.sh --changed             # what this branch touched (since origin/main, uncommitted too)
#   test/live.sh --changed=d46e0d3^!   # what one commit touched (any git diff range)
#   test/live.sh --list --changed      # print what would run and why; builds and spends nothing
#
# --changed picks by test/live-map: each file a model reads (harness/, workflows/, skills/) maps to the
# live tests for its text. A changed one the map can't place runs the whole routine set, and says so; one
# mapped to "-" has no live test yet, and says so; a change touching none of them selects nothing. Names
# given alongside --changed are run too. The full routine set still runs before a release.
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

routine="live_tmux live_gate live_todo live_message live_note live_chat live_chat_edits live_feedback live_feedback_pair live_feedback_done live_assign live_driver_blocked live_background live_wait live_wait_ends live_outputs live_verify live_changes live_land_tests live_land_override live_land_approval live_land_no_record live_land_install live_land_cleanup live_change_answer live_change_summary live_long_summary live_summary_added live_revive live_sandbox_refused live_check_sandboxed live_push_sandboxed live_guide live_handoff live_handoff_section live_check_error"

list=0 changed= names=
for a in "$@"; do
    case $a in
    --list) list=1 ;;
    --changed) changed=. ;;
    --changed=*) changed=${a#--changed=} ;;
    -*) echo "unknown option: $a (test/live.sh [--list] [--changed[=<range>]] [live_test...])" >&2; exit 2 ;;
    *) names="$names $a" ;;
    esac
done

if [ -n "$changed" ]; then
    if [ "$changed" = . ]; then
        base=$(git merge-base origin/main HEAD) || { echo "--changed: no merge base with origin/main; give a range, --changed=<range>" >&2; exit 2; }
        what="since origin/main ($(git rev-parse --short "$base")), uncommitted included"
        files=$(git diff --name-only "$base" && git ls-files --others --exclude-standard) || exit 2
    else
        what="in $changed"
        files=$(git diff --name-only "$changed") || { echo "--changed: git diff couldn't read $changed" >&2; exit 2; }
    fi
    picked= whole=
    for f in $(printf '%s\n' "$files" | sort -u); do
        case $f in harness/* | workflows/* | skills/*) ;; *) continue ;; esac
        mapped=$(awk -v f="$f" '$1 == f { $1 = ""; print; found = 1 } END { exit !found }' test/live-map) || {
            echo "$f: not in test/live-map, so the whole routine set"
            whole=1
            continue
        }
        set -- $mapped
        if [ "$*" = - ]; then
            echo "$f: no live test covers it yet (test/live-map says -); name a related one"
        else
            echo "$f: $*"
            picked="$picked $*"
        fi
    done
    [ -n "$whole" ] && picked="$picked $routine"
    tests=$(echo $picked $names | tr ' ' '\n' | awk 'NF && !seen[$0]++' | tr '\n' ' ')
    if [ -z "$tests" ]; then
        echo "nothing selected: no live test maps to a file changed $what"
        exit 0
    fi
else
    tests=${names:-$routine}
fi
tests=$(echo $tests)

if [ $list = 1 ]; then
    echo "would run: $tests"
    exit 0
fi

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
