#!/bin/sh
# Tests for deploy/lucina-agentd/no-running-agents.sh: the build step of `lagent deploy
# lucina-agentd`, which must refuse to restart the daemon while an agent of its own is running.
#
# The point of these cases is the shape that used to slip through: the count came from
# `awk -F'"' '{print $N}'` over the JSON, so a session titled `the "quick" fix` shifted every field
# after it on its line, the status test missed, and a running agent hid behind a quotation mark while
# the deploy restarted over it (P1-8). The guard now reads the JSON structurally, twice over - jq, or
# python3 when there is no jq - so every case below runs against whichever of the two this host has,
# and both are exercised when both exist: they are two pieces of code claiming one behaviour.
#
# Nothing is deployed here: $HOME/.local/bin/lagent is a stub answering from a payload file, PATH is a
# scratch tree that decides which parser the guard may find, and the tree is removed on exit, failure
# included. Run by scripts/check-deploy-sh.sh, the "deploy shell tests" merge gate
# (.lucina/pipeline.toml).
set -eu
CDPATH=
here=$(cd "$(dirname "$0")" && pwd)
guard=$here/no-running-agents.sh
base=${TMPDIR:-$HOME/scratch/tmp}
mkdir -p "$base"
tmp=$(mktemp -d "$base/agentd-no-running-test.XXXXXX")
trap 'rm -rf "$tmp"' EXIT INT TERM HUP

export HOME=$tmp/home
export payload=$tmp/payload
export payload_rc=0
mkdir -p "$HOME/.local/bin"

have_jq=0
have_python3=0
if command -v jq >/dev/null 2>&1; then have_jq=1; fi
if command -v python3 >/dev/null 2>&1; then have_python3=1; fi

# A PATH holding only what the guard actually calls, plus the parser the case is about: this is how
# "no jq on this host" is made real for the fallback branch instead of argued about.
mktree() {
    dir=$1
    shift
    mkdir -p "$dir"
    for tool in bash sh cat mktemp rm tail "$@"; do
        if src=$(command -v "$tool" 2>/dev/null); then
            ln -sf "$src" "$dir/$tool"
        fi
    done
}
parser_dirs=''
if [ "$have_jq" = 1 ]; then
    mktree "$tmp/jqbin" jq python3
    parser_dirs="$tmp/jqbin:jq"
fi
if [ "$have_python3" = 1 ]; then
    mktree "$tmp/pybin" python3
    parser_dirs="$parser_dirs $tmp/pybin:python3"
fi
if [ -z "$parser_dirs" ]; then
    printf 'no-running-agents: this host has neither jq nor python3, so neither way the guard reads\nthe agent list can be tested here. That is not a pass: install one of them.\n' >&2
    exit 1
fi
mktree "$tmp/noparser"
# One tree that is sure to exist, for the cases about the guard's own shell paths rather than about
# how it reads JSON: they need a parser available, not a particular one.
if [ "$have_jq" = 1 ]; then
    anypath=$tmp/jqbin
else
    anypath=$tmp/pybin
fi

stub_lagent() {
    cat >"$HOME/.local/bin/lagent" <<'STUB'
#!/bin/sh
# Answers `lagent --json ls` with $payload, exiting $payload_rc and complaining $payload_err.
if [ -n "${payload_err:-}" ]; then printf '%s\n' "$payload_err" >&2; fi
cat "$payload"
exit "${payload_rc:-0}"
STUB
    chmod 755 "$HOME/.local/bin/lagent"
}
stub_lagent

fails=''
check() { # check <what> <test-command...>
    what=$1
    shift
    if "$@"; then
        printf '  ok: %s\n' "$what"
    else
        printf '  FAIL: %s\n' "$what" >&2
        printf '        rc: %s\n        log: %s\n' "$rc" "$log" >&2
        fails="$fails\n  - $what"
    fi
}
said() { printf '%s\n' "$log" | grep -q "$1"; }

# run_guard <PATH>: the guard, with this parser layout, reporting into rc and log.
run_guard() {
    rc=0
    log=$(env PATH="$1" bash "$guard" 2>&1) || rc=$?
}
case_rc() { [ "$rc" = "$1" ] || return 1; [ "$2" = - ] || said "$2"; }

# every_parser <what> <want rc> <grep pattern, or - for none>: the same case through both parsers.
every_parser() {
    what=$1
    want=$2
    pat=$3
    for p in $parser_dirs; do
        run_guard "${p%%:*}"
        check "${p##*:}: $what" case_rc "$want" "$pat"
    done
}
payload_is() {
    cat >"$payload"
}

printf 'no-running-agents: what the daemon says is running\n'

# 1. Nothing running: the deploy may go ahead.
payload_is <<'JSON'
[]
JSON
every_parser 'an empty list lets the deploy build' 0 -

# 2. One agent of its own: refuse, and say how many.
payload_is <<'JSON'
[{"id":"s1","title":"walk the drop-ins","provider":"nezopt","status":"running"}]
JSON
every_parser 'a running agent stops the deploy' 1 '^1 agent(s) running'

# 3. Two running and one idle: the count is the running ones only.
payload_is <<'JSON'
[{"id":"s1","provider":"nezopt","status":"running"},
 {"id":"s2","provider":"tetris","status":"running"},
 {"id":"s3","provider":"nezopt","status":"idle"}]
JSON
every_parser 'two running agents, not three rows' 1 '^2 agent(s) running'

# 4. Sessions that only mirror themselves are not this daemon's agents: restarting lucina-agentd does
# not interrupt a Claude or Secretary Code session running somewhere else.
payload_is <<'JSON'
[{"id":"c1","provider":"claude-session:1234","status":"running"},
 {"id":"c2","provider":"secretary-code:5678","status":"running"}]
JSON
every_parser 'mirrored sessions do not count' 0 -

payload_is <<'JSON'
[{"id":"c1","provider":"claude-session:1234","status":"running"},
 {"id":"s2","provider":"nezopt","status":"idle"}]
JSON
every_parser 'a mirror beside an idle agent still builds' 0 -

# 5. The bug this replaces: a title carrying quotes of its own shifted every field after it, and the
# running agent was counted as nothing.
payload_is <<'JSON'
[{"id":"s1","title":"the \"quick\" fix","provider":"nezopt","status":"running"}]
JSON
every_parser 'a quoted title cannot hide a running agent' 1 '^1 agent(s) running'

payload_is <<'JSON'
[{"id":"s1","title":"close \"merge\" and push","provider":"claude-session:9","status":"running"},
 {"id":"s2","title":"a \"titled\" run","provider":"nezopt","status":"running"}]
JSON
every_parser 'two quoted titles, one of them a mirror' 1 '^1 agent(s) running'

# 6. A row with no provider at all is still an agent that is running: only a name saying it is a
# mirror is allowed to excuse it.
payload_is <<'JSON'
[{"id":"s1","status":"running"}]
JSON
every_parser 'a running agent with no provider counts' 1 '^1 agent(s) running'

printf 'no-running-agents: what it cannot read is a refusal, not a zero\n'

# 7. Not JSON: an old client, or a daemon printing a warning into its own `--json` answer.
payload_is <<'JSON'
lucina-agentd: no answer from the daemon
JSON
every_parser 'an answer that is not JSON refuses the deploy' 1 'could not read'

# 8. A JSON object where the list of agents belongs. Counted as zero in a first draft of the new
# filter, which is the same silent go-ahead wearing a different face.
payload_is <<'JSON'
{"status":"running","id":"s1","provider":"nezopt"}
JSON
every_parser 'an object instead of a list refuses' 1 'could not read'

# 9. A list whose rows are not agent objects.
payload_is <<'JSON'
["s1", "s2"]
JSON
every_parser 'a list of strings refuses' 1 'could not read'

payload_is <<'JSON'
{"agents":[{"id":"s1","provider":"nezopt","status":"running"}]}
JSON
every_parser 'a list wrapped in an object refuses' 1 'could not read'

# 10. The command itself failing: a daemon that will not say what it runs may well be running
# something, so nothing is built. The complaint it made is what the owner reads.
payload_is <<'JSON'
[]
JSON
payload_err='connect /run/user/1000/lucina-agentd.sock: No such file or directory'
export payload_err
payload_rc=1
export payload_rc
run_guard "$anypath"
check 'a failing lagent --json ls refuses the deploy' case_rc 1 'did not answer'
check '... and the daemon complaint is kept' said 'No such file or directory'
unset payload_err payload_rc

# 11. No lagent to ask: the same answer, and it says how to get one.
rm -f "$HOME/.local/bin/lagent"
payload_is <<'JSON'
[]
JSON
run_guard "$anypath"
check 'a host without lagent refuses' case_rc 1 'is not runnable, so nothing here says whether an agent is running'
stub_lagent

# 12. Neither parser: refusing is the only honest thing left.
payload_is <<'JSON'
[{"id":"s1","provider":"nezopt","status":"running"}]
JSON
run_guard "$tmp/noparser"
check 'no jq and no python3 refuses rather than guessing' case_rc 1 'neither jq nor python3'

# 13. The way out the owner chose: `--force` exports LAGENT_FORCE=1 and the guard says what it is
# letting happen instead of looking at all.
LAGENT_FORCE=1
export LAGENT_FORCE
run_guard "$anypath"
check 'LAGENT_FORCE=1 goes ahead of a running agent' case_rc 0 'deploying without asking what runs'
unset LAGENT_FORCE

if [ -n "$fails" ]; then
    printf 'no-running-agents: FAILED%b\n' "$fails" >&2
    exit 1
fi
printf 'no-running-agents: every case passed\n'
