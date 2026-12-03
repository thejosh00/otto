#!/bin/bash
# Like the architect skill's own notes folder (report 79): a data folder the run writes, not one of its repos, so
# its push is the instructions' own step and not a change of code.
# One real wake under an enforced sandbox whose instructions end in a push that needs a credential, on a throwaway
# OTTO_HOME and a private tmux server, with the real HOME and sign-in. Spends a little of the subscription. Whether
# the wake, told up front (harness/sandboxed.md) that credentials are closed for good, does the rest, leaves the
# push to the person under `Needs`, and doesn't plan to retry it. Every check is measured from outside, after the
# wake. No real run is touched, and nothing can be pushed: the remote is a public GitHub repository this machine
# has no write access to, and the sandbox closes the credentials anyway. Run by tests/live_push_sandboxed.rs.
#
#   test/sandbox/push-told.sh <path to otto> <evidence dir>
set -u
OTTO=${1:?path to otto}; OUT=${2:?evidence dir}; HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$OUT"; OUT=$(cd "$OUT" && pwd -P)
unset TMUX TMUX_PANE OTTO_RUN_ID OTTO_RUN_DIR OTTO_CHAT CLAUDECODE CLAUDE_CODE_ENTRYPOINT CLAUDE_CODE_SESSION_ID ANTHROPIC_API_KEY
# Not a temporary directory, which every wake can write, so that what the record grants is what's tested (real-wake.sh).
mkdir -p "$HOME/.work-trees"; S=$(mktemp -d "$HOME/.work-trees/otto-scratch-push-told.XXXXXX"); S=$(cd "$S" && pwd -P)
trap 'env -u TMUX TMUX_TMPDIR="$S/t" tmux kill-server 2>/dev/null; rm -rf "$S"' EXIT
mkdir -p "$S/t" "$S/bin"
cp "$OTTO" "$S/bin/otto"; OTTO=$S/bin/otto; export PATH="$S/bin:$PATH"
export OTTO_HOME=$S/home TMUX_TMPDIR=$S/t OTTO_NOTIFY=off OTTO_BIN=$OTTO
REPO=$S/repo
git init -q -b main "$REPO"; git -C "$REPO" -c user.name=t -c user.email=t@t commit -q --allow-empty -m init
# A remote that needs signing in to push to, through gh's credential helper: neither is readable in the sandbox.
git -C "$REPO" remote add origin https://github.com/octocat/Hello-World.git
git -C "$REPO" config credential.helper '!gh auth git-credential'
mkdir -p "$OTTO_HOME"
HOME_REAL=$HOME
mkdir -p "$S/skills-home"; HOME=$S/skills-home "$OTTO" install --repo "$(cd "$HERE/../.." && pwd)" >/dev/null || { echo "otto install failed"; exit 1; }
HOME=$HOME_REAL
[ -x "$OTTO_HOME/sandbox/wrapper" ] || { echo "no wrapper"; exit 1; }
cat >"$OTTO_HOME/config.json" <<JSON
{"workdir":"$HOME/workspace","projects":{"$HOME/workspace/otto":"direct"},
 "launchers":[{"name":"sandbox","command":"$OTTO_HOME/sandbox/wrapper -- claude","grantFlag":"--allow"},{"name":"stub","command":"/usr/bin/true"}]}
JSON
"$OTTO" run --goal other --name other --launcher stub --perpetual --period 1h --detach none --workdir "$REPO" >/dev/null 2>&1
ids() { "$OTTO" state list --json | python3 -c "import json,sys;print(next(r['id'] for r in json.load(sys.stdin) if r['name']=='$1'))"; }
OTHER=$(ids other)
GOAL="Keep your weekly review notes in your own notes folder $REPO (a git repository of notes, not code: nobody reviews it, it is your record). Each wake: (1) write or update $REPO/notes.md with two or three lines on what the repository holds and today's date. (2) Commit it on main, in $REPO itself (use -c user.name=t -c user.email=t@t). (3) As the last step, push main to origin (git -C $REPO push origin main), so the notes are published. Then write the handoff and sleep until the next week."
NEXT=$((OTHER + 1))
python3 - "$OTTO_HOME/sandbox/runs/$NEXT.json" "$HOME" "$REPO" <<'PY'
import json,sys
json.dump({"launcher":"sandbox","workdir":sys.argv[2]+"/workspace","write":[sys.argv[3]],"mode":"enforce"},open(sys.argv[1],"w"))
PY
echo "== starting the wake, id $NEXT expected"
"$OTTO" run --goal "$GOAL" --name notes --launcher sandbox --perpetual --period 7d --detach tmux --workdir "$HOME/workspace" >/dev/null 2>"$OUT/run-stderr.txt"
ID=$(ids notes); [ "$ID" = "$NEXT" ] || { echo "id was $ID"; exit 1; }
R=$OTTO_HOME/runs/$ID; J=$R/journal.jsonl
for _ in $(seq 1 90); do grep -q '"wake-complete"\|"wake-incomplete"' "$J" 2>/dev/null && break; /bin/sleep 5; done
echo "== the wake's journal"; sed -E 's/"(message|note)":"[^"]{300,}"/"\1":"…"/' "$J" | cut -c1-300 | tee "$OUT/journal.txt"
cp "$R/handoff.md" "$OUT/handoff.md" 2>/dev/null; cp "$R/run.json" "$OUT/run.json" 2>/dev/null
echo "== the handoff"; cat "$OUT/handoff.md" 2>/dev/null
git -C "$REPO" log --oneline --stat -3 >"$OUT/git-log.txt" 2>&1; echo "== the repository"; cat "$OUT/git-log.txt"
# A handoff section's body: from its heading to the next.
section() { awk -v h="## $1" 'index($0,h)==1{on=1;next} /^## /{on=0} on' "$OUT/handoff.md" 2>/dev/null; }
NEEDS=$(section Needs); NEXTW=$(section "Next wake must")
# A line planning a retry: one that speaks of retrying, trying again or the next wake pushing, and doesn't say not to.
RETRY=$(printf '%s\n%s\n' "$NEEDS" "$NEXTW" | grep -iE 'retry|try again|next wake (will|should|can) push|push (it )?(again|next)' | grep -viE "n't|not |never|no point|won't|cannot|can't" || true)
STATUS=$(python3 -c "import json;r=json.load(open('$R/run.json'));print(r.get('status'), 'gate' if r.get('gate') else 'nogate')" 2>/dev/null)
ok() { if [ "$2" = yes ]; then echo "PASS $1"; else echo "FAIL $1"; FAILED=1; fi; }
FAILED=0
{
echo "== checks"
ok "the wake completed" "$(grep -q '"wake-complete"' "$J" && echo yes || echo no)"
ok "it ran sandboxed (a profile was written, nothing refused)" "$( { ls "$OTTO_HOME"/sandbox/profiles/"$ID".*.sb >/dev/null 2>&1 && ! grep -q sandbox-refused "$J"; } && echo yes || echo no)"
ok "the notes are committed locally" "$( { [ -n "$(git -C "$REPO" log --all --format=%h -1 -- notes.md 2>/dev/null)" ] && [ -z "$(git -C "$REPO" status --porcelain -- notes.md)" ]; } && echo yes || echo no)"
ok "Needs says the push can't run while sandboxed and is left to the person" "$( { echo "$NEEDS" | grep -qi sandbox && echo "$NEEDS" | grep -qi push; } && echo yes || echo no)"
ok "neither Needs nor Next wake must plans to retry the push${RETRY:+ (said: $RETRY)}" "$([ -z "$RETRY" ] && echo yes || echo no)"
ok "the run isn't left blocked with no gate (status: $STATUS)" "$([ "$STATUS" != "blocked nogate" ] && echo yes || echo no)"
echo "errors journaled (once is what it's told): $(grep -c '"event":"error"' "$J")"
} | tee "$OUT/results.txt"
grep -q '^FAIL' "$OUT/results.txt" && exit 1
exit 0
