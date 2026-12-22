#!/usr/bin/env bash
# The build step of `lagent deploy lucina-agentd`: restarting agentd interrupts the agents it runs, so a
# deploy waits until none is running. Claude and Secretary Code sessions only mirror themselves into the
# list and run elsewhere, so they don't count. `lagent deploy lucina-agentd --force` goes ahead anyway.
#
# The count is read off the JSON *structure* (jq, else python3). Counting quoted fields by position
# (`awk -F'"'`) counted nothing at all as soon as one value carried a quote of its own: a session titled
# `the "quick" fix` shifts every field after it on that line, so `provider` read a piece of a title, the
# `status` test missed, and a running agent hid behind a quotation mark while the deploy restarted over
# it. Neither the count nor the list is guessed at here: what cannot be read is a refusal, because a
# silent zero is the same bug wearing a different face (P1-8).
set -euo pipefail
LAGENT=$HOME/.local/bin/lagent

if [ "${LAGENT_FORCE:-}" = 1 ]; then
  echo "LAGENT_FORCE=1: deploying without asking what runs; a restart interrupts those agents." >&2
  exit 0
fi

if ! [ -x "$LAGENT" ]; then
  echo "$LAGENT is not runnable, so nothing here says whether an agent is running." >&2
  echo "Install lagent (deploy/lucina-agentd/install.sh) or deploy with --force." >&2
  exit 1
fi
# What it says and what it complains about are kept apart: a warning written into the middle of the
# JSON would make the list unreadable, and the complaint is the thing a reader needs to see.
err=$(mktemp)
trap 'rm -f "$err"' EXIT
if ! list=$("$LAGENT" --json ls 2>"$err"); then
  echo "$LAGENT --json ls did not answer: $(tail -1 "$err")" >&2
  echo "Nothing was built: an agentd that will not say what it runs may well be running something." >&2
  exit 1
fi

# One number on stdout, the reason on stderr, a non-zero exit when the JSON is not the list of agents.
# Both parsers answer the same three ways: a number, or a refusal naming what is wrong. A shape that is
# not a list of objects is a refusal rather than a zero, because `{"status":"running"}` counted 0 in a
# first draft of this filter and would have let the deploy restart over the agent it was told about.
count_with_jq='
if type != "array" then
  error("expected a list of agents, got a " + type)
elif any(.[]; type != "object") then
  error("an agent row that is not an object")
else
  [ .[]
    | select(.status == "running")
    | select(( (.provider // "") | (startswith("claude-session") or startswith("secretary-code")) ) | not)
  ] | length
end'
count_with_python='
import json, sys
try:
    rows = json.load(sys.stdin)
except Exception as e:
    sys.exit("not JSON: %s" % e)
if not isinstance(rows, list):
    sys.exit("expected a list of agents, got a %s" % type(rows).__name__)
if not all(isinstance(r, dict) for r in rows):
    sys.exit("an agent row that is not an object")
mirrored = ("claude-session", "secretary-code")
print(sum(
    1 for r in rows
    if r.get("status") == "running"
    and not str(r.get("provider") or "").startswith(mirrored)
))'
if command -v jq >/dev/null 2>&1; then
  running=$(printf '%s' "$list" | jq -e "$count_with_jq" 2>&1) \
    || { echo "jq could not read $LAGENT --json ls: $(printf '%s\n' "$running" | tail -1)" >&2; exit 1; }
elif command -v python3 >/dev/null 2>&1; then
  running=$(printf '%s' "$list" | python3 -c "$count_with_python" 2>&1) \
    || { echo "python3 could not read $LAGENT --json ls: $(printf '%s\n' "$running" | tail -1)" >&2; exit 1; }
else
  echo "neither jq nor python3 is installed: the agent list cannot be read without guessing at it." >&2
  echo "Install jq (apt-get install jq) or deploy with --force." >&2
  exit 1
fi

case $running in
  '' | *[!0-9]*)
    echo "the agent list did not count to a number (got: $running)." >&2
    exit 1
    ;;
esac

if [ "$running" -gt 0 ]; then
  echo "$running agent(s) running; a restart of lucina-agentd would interrupt them. Deploy when they are idle (lagent ls), or with --force." >&2
  exit 1
fi
