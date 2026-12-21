#!/bin/sh
# Tests for deploy/lucina-agentd/install.sh: the staging of the two binaries, the swap, and the
# automatic rollback when the restarted daemon does not answer (P1-8).
#
# Nothing is built, installed or restarted here: a fake `cargo` writes stub binaries into
# CARGO_TARGET_DIR, a fake `systemctl` records its calls, the stub `lagent` answers according to
# $fake_healthy, and HOME is a scratch tree removed on exit, failure included. install.sh runs from a
# copy inside that tree, so REPO, the unit file and deploy/lucina-maint are the fake checkout's too.
#
# Run by scripts/check-deploy-sh.sh, the "deploy shell tests" merge gate (.lucina/pipeline.toml).
# shellcheck disable=SC2016  # the stub bodies are single-quoted on purpose: they are written, not run here
set -eu
CDPATH=
here=$(cd "$(dirname "$0")" && pwd)
base=${TMPDIR:-$HOME/scratch/tmp}
mkdir -p "$base"
tmp=$(mktemp -d "$base/agentd-install-test.XXXXXX")
trap 'rm -rf "$tmp"' EXIT INT TERM HUP

export HOME=$tmp/home
export CARGO_TARGET_DIR=$tmp/target
export fake_calls=$tmp/calls
export fake_healthy=$tmp/healthy
export fake_broken=$tmp/broken
export fake_restart_fails=$tmp/restart-fails
export fake_builds=$tmp/builds
export LAGENT_INSTALL_WAIT=1
mkdir -p "$tmp/bin"

# The checkout install.sh works from, with a git HEAD of its own so the sha it prints is this one's.
repo=$tmp/repo
mkdir -p "$repo/deploy/lucina-agentd"
cp "$here/install.sh" "$repo/deploy/lucina-agentd/install.sh"
printf '#!/bin/sh\n# the maintenance marker command: answers 0 and says nothing\n' >"$repo/deploy/lucina-maint"
printf '[Unit]\nDescription=fake agentd\n' >"$repo/deploy/lucina-agentd.service"
chmod 755 "$repo/deploy/lucina-maint"
git -C "$repo" init -q -b main .
git -C "$repo" config user.email t@t
git -C "$repo" config user.name t
git -C "$repo" add -A
git -C "$repo" commit -q -m 'the deployed commit'
sha=$(git -C "$repo" rev-parse --short=8 HEAD)
bin=$HOME/.local/bin
state=${XDG_DATA_HOME:-$HOME/.local/share}/lucina-agentd

# The build: makes whichever binaries $fake_builds names. Each stub answers `--help` (unless
# $fake_broken exists, which is the foreign-architecture shape) and answers `lagent providers` only
# while $fake_healthy exists. The comment line says which build it is, so a test can read what ended
# up in ~/.local/bin.
cat >"$tmp/bin/cargo" <<'STUB'
#!/bin/sh
mkdir -p "$CARGO_TARGET_DIR/release"
for name in $(tr ' ' '\n' <"$fake_builds"); do
    out=$CARGO_TARGET_DIR/release/$name
    {
        printf '#!/bin/sh\n'
        printf '# built-%s\n' "$name"
        printf 'if [ "${1:-}" = --help ]; then [ -f "$fake_broken" ] && exit 126; exit 0; fi\n'
        printf '[ -f "$fake_healthy" ] || exit 1\n'
        printf 'printf "[]\\n"\n'
    } >"$out"
    chmod 755 "$out"
done
STUB

cat >"$tmp/bin/systemctl" <<'STUB'
#!/bin/sh
printf 'systemctl %s\n' "$*" >>"$fake_calls"
# Only `restart` is made to fail: install.sh must get past the daemon-reload to reach the swap, which
# is the point of the case that asks what happens when the restart itself is refused.
case " $* " in
    *" restart "*) [ -f "$fake_restart_fails" ] && exit 1 ;;
esac
exit 0
STUB
chmod 755 "$tmp/bin/cargo" "$tmp/bin/systemctl"
export PATH="$tmp/bin:$PATH"

fails=''
check() { # check <what> <test-command...>
    what=$1
    shift
    if "$@"; then
        printf '  ok: %s\n' "$what"
    else
        printf '  FAIL: %s\n' "$what" >&2
        printf '        rc: %s\n        calls: %s\n        log: %s\n' \
            "$rc" "$(tr '\n' ';' <"$fake_calls")" "$log" >&2
        fails="$fails\n  - $what"
    fi
}
said() { printf '%s\n' "$log" | grep -q "$1"; }
not_said() { ! said "$1"; }
calls_is() { grep -q "^systemctl --user $1\$" "$fake_calls"; }
not_calls_is() { ! calls_is "$1"; }
call_count() {
    n=$(grep -c "^systemctl --user $1\$" "$fake_calls" || true)
    [ "$n" = "$2" ]
}
# which build the installed file is: the marker comment the stub carries
installed_is() { grep -q "# built-$2" "$bin/$1" 2>/dev/null; }
backup_kept() { ls "$bin/$1.bak-"*"-pre-$sha" >/dev/null 2>&1; }
no_staged() {
    [ ! -e "$bin/lucina-agentd.new-$sha" ] && [ ! -e "$bin/lagent.new-$sha" ]
}

# fresh <binaries built>: a HOME holding an older install of both, no health, no calls.
fresh() {
    rm -rf "$HOME" "$CARGO_TARGET_DIR"
    mkdir -p "$bin"
    for name in lucina-agentd lagent; do
        printf '#!/bin/sh\n# built-old\nexit 0\n' >"$bin/$name"
        chmod 755 "$bin/$name"
    done
    printf '%s\n' "${1:-lucina-agentd lagent}" >"$fake_builds"
    : >"$fake_calls"
    rm -f "$fake_healthy" "$fake_broken" "$fake_restart_fails"
}
run_install() {
    rc=0
    log=$(bash "$repo/deploy/lucina-agentd/install.sh" 2>&1) || rc=$?
}

printf 'install.sh: staging, swapping and rolling back lucina-agentd + lagent\n'

# 1. A build that answers: both binaries in place, and the state dir says which commit runs.
fresh
touch "$fake_healthy"
run_install
check 'a healthy install exits 0' test "$rc" = 0
check '... and installs the new agentd' installed_is lucina-agentd lucina-agentd
check '... and the new lagent' installed_is lagent lagent
check '... with no staged file left behind' no_staged
check '... and the previous pair kept as a backup' backup_kept lagent
check '... restarting the unit once' call_count 'restart lucina-agentd.service' 1
check '... recording the commit it put in place' test "$(cat "$state/installed-sha")" = "$sha"
check '... and saying it installed' said "^installed lucina-agentd + lagent at $sha"
check '... never mentioning a rollback' not_said 'rolled back'

# 2. A build with one binary missing: the host is not left with a new daemon and the old client,
# which is a daemon whose own CLI no longer speaks its API.
fresh 'lucina-agentd'
touch "$fake_healthy"
run_install
check 'a build without lagent fails' test "$rc" != 0
check '... and says which file is missing' said 'is missing or not executable'
check '... and installs neither binary' installed_is lucina-agentd old
check '... lagent neither' installed_is lagent old
check '... leaving nothing staged' no_staged
check '... and never restarting' not_calls_is 'restart lucina-agentd.service'

# 3. A binary this host cannot run: refused on the `--help` probe, before anything is swapped.
fresh
touch "$fake_healthy"
touch "$fake_broken"
run_install
check 'a binary that does not run is not installed' test "$rc" != 0
check '... and the reason is said' said 'does not run on this host'
check '... with the old pair still in place' installed_is lagent old
check '... and nothing staged' no_staged
check '... and no restart' not_calls_is 'restart lucina-agentd.service'

# 4. The daemon does not answer: both binaries go back on their own, and the script names the commit
# it went back to. $state/installed-sha is what turns that from a guess into a sha.
fresh
mkdir -p "$state"
printf 'abcdef12\n' >"$state/installed-sha"
run_install
check 'an install whose daemon stays silent fails' test "$rc" != 0
check '... and says it did not answer' said 'did not answer'
check '... but puts the old agentd back' installed_is lucina-agentd old
check '... and the old lagent too' installed_is lagent old
check '... restarting the unit for the rollback as well' call_count 'restart lucina-agentd.service' 2
check '... naming the commit it rolled back to' said "^rolled back to abcdef12\$"
check '... and the rollback answers, so nothing worse is said' not_said 'does not answer either'
check '... with no staged file left' no_staged
check '... and the recorded commit unchanged' test "$(cat "$state/installed-sha")" = abcdef12

# 5. A restart systemd refuses: the same way out, not a host left half-changed.
fresh
touch "$fake_healthy"
touch "$fake_restart_fails"
run_install
check 'a refused restart rolls back' test "$rc" != 0
check '... and says which command failed' said 'systemctl --user restart lucina-agentd.service failed'
check '... with the old binaries in place' installed_is lagent old
check '... and the new commit never recorded' test ! -e "$state/installed-sha"

if [ -n "$fails" ]; then
    printf 'install.sh: FAILED%b\n' "$fails" >&2
    exit 1
fi
printf 'install.sh: every case passed\n'
