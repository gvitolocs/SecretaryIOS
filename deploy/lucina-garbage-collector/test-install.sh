#!/bin/sh
# Tests for deploy/lucina-garbage-collector/install.sh: the runnability probe, the atomic swap and the
# `.prev` it leaves, the config that must survive a deploy, and the two unit files plus the timer.
#
# Nothing is built, installed, enabled or swept here: a fake `cargo` writes a stub binary into
# CARGO_TARGET_DIR (answering `--help` and `init-config` the way the real one does), a fake `systemctl`
# records its calls instead of talking to systemd, and HOME is a scratch tree removed on exit, failure
# included. install.sh runs from a copy inside that tree, so REPO, the unit files and the git HEAD it
# prints as the version are the fake checkout's too.
#
# Run by scripts/check-deploy-sh.sh, the "deploy shell tests" merge gate (.lucina/pipeline.toml).
# shellcheck disable=SC2016  # the stub bodies are single-quoted on purpose: they are written, not run here
set -eu
CDPATH=
here=$(cd "$(dirname "$0")" && pwd)
base=${TMPDIR:-$HOME/scratch/tmp}
mkdir -p "$base"
tmp=$(mktemp -d "$base/gc-install-test.XXXXXX")
trap 'rm -rf "$tmp"' EXIT INT TERM HUP

export HOME="$tmp"/home
export CARGO_TARGET_DIR="$tmp"/target
export fake_calls="$tmp"/calls
export fake_broken="$tmp"/broken
export fake_builds="$tmp"/builds
export fake_inits="$tmp"/inits
mkdir -p "$tmp/bin"

# The checkout install.sh works from, with a git HEAD of its own so the version it prints is this
# one's. The unit files are the real ones: an install that cannot find them is a broken deploy.
repo=$tmp/repo
mkdir -p "$repo/deploy/lucina-garbage-collector"
cp "$here/install.sh" \
   "$here/lucinagarbagecollector.service" \
   "$here/lucinagarbagecollector.timer" \
   "$repo/deploy/lucina-garbage-collector/"
git -C "$repo" init -q -b main .
git -C "$repo" config user.email t@t
git -C "$repo" config user.name t
git -C "$repo" add -A
git -C "$repo" commit -q -m 'the deployed commit'
sha=$(git -C "$repo" rev-parse --short=8 HEAD)
bin=$HOME/.local/bin
units=$HOME/.config/systemd/user
config=$HOME/.config/lucina-garbage-collector/config.toml
name=lucinagarbagecollector

# The build. Each stub answers `--help` (unless $fake_broken exists, which is the
# foreign-architecture shape) and writes the default config on `init-config`, counting the times it
# was asked. The comment line says which build it is, so a test can read what ended in ~/.local/bin.
cat >"$tmp/bin/cargo" <<'STUB'
#!/bin/sh
if [ ! -s "$fake_builds" ]; then exit 0; fi
mkdir -p "$CARGO_TARGET_DIR/release"
for n in $(tr ' ' '\n' <"$fake_builds"); do
    out=$CARGO_TARGET_DIR/release/lucinagarbagecollector
    {
        printf '#!/bin/sh\n'
        printf '# built-%s\n' "$n"
        printf 'if [ "${1:-}" = --help ]; then [ -f "$fake_broken" ] && exit 126; exit 0; fi\n'
        printf 'if [ "${1:-}" = init-config ]; then\n'
        printf '  [ -f "$fake_broken" ] && exit 126\n'
        printf '  printf "x\\n" >>"$fake_inits"\n'
        printf '  mkdir -p "$HOME/.config/lucina-garbage-collector"\n'
        printf '  printf "# stub defaults\\n" >"$config"\n'
        printf '  exit 0\n'
        printf 'fi\n'
        printf 'exit 0\n'
    } >"$out"
    chmod 755 "$out"
done
STUB

cat >"$tmp/bin/systemctl" <<'STUB'
#!/bin/sh
printf 'systemctl %s\n' "$*" >>"$fake_calls"
exit 0
STUB
chmod 755 "$tmp/bin/cargo" "$tmp/bin/systemctl"
export PATH="$tmp/bin:$PATH"
export config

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
# which build the installed file is: the marker comment the stub carries
installed_is() { grep -q "# built-$1" "$bin/lucinagarbagecollector" 2>/dev/null; }
prev_is() { grep -q "# built-$1" "$bin/lucinagarbagecollector.prev" 2>/dev/null; }
no_staged() { [ ! -e "$bin/$name.new-$sha" ]; }
inits_count() { [ "$(cat "$fake_inits" 2>/dev/null | wc -l | tr -d ' ')" = "$1" ]; }

# fresh <build number>: a HOME holding an install of that build, its config, its units and no calls.
fresh() {
    rm -rf "$HOME" "$CARGO_TARGET_DIR"
    mkdir -p "$bin" "$units" "$(dirname "$config")"
    printf '#!/bin/sh\n# built-%s\nexit 0\n' "${1:-1}" >"$bin/$name"
    chmod 755 "$bin/$name"
    printf '# stub defaults\n' >"$config"
    : >"$fake_calls"
    : >"$fake_inits"
    rm -f "$fake_broken"
    printf '2\n' >"$fake_builds"
}
# empty: a host that has never had the collector on it.
wipe() {
    rm -rf "$HOME" "$CARGO_TARGET_DIR"
    : >"$fake_calls"
    : >"$fake_inits"
    rm -f "$fake_broken"
    printf '1\n' >"$fake_builds"
}
run_install() {
    rc=0
    log=$(bash "$repo/deploy/lucina-garbage-collector/install.sh" 2>&1) || rc=$?
}

printf 'install.sh: probing, swapping and enabling lucinagarbagecollector\n'

# 1. A host that has never had it: everything the deploy is supposed to leave behind.
wipe
run_install
check 'a first install exits 0' test "$rc" = 0
check '... and installs the built binary' installed_is 1
check '... with no previous build to keep' test ! -e "$bin/$name.prev"
check '... and nothing staged' no_staged
check '... writes the config through init-config' test -f "$config"
check '... exactly once' inits_count 1
check '... installs the service' test -f "$units/$name.service"
check '... and the timer' test -f "$units/$name.timer"
check '... with the unit files unchanged from the checkout' cmp -s "$units/$name.timer" "$here/lucinagarbagecollector.timer"
check '... reloading systemd once' calls_is 'daemon-reload'
check '... and enabling plus starting the timer' calls_is 'enable --now lucinagarbagecollector.timer'
check '... saying which commit went in' said "^installed $bin/$name at $sha"

# 2. A second deploy: the running build moves aside, it is not overwritten. The timer can fire while
# ~/.local/bin is being rewritten, so a host needs the file it can put back.
fresh 1
run_install
check 'a reinstall exits 0' test "$rc" = 0
check '... and installs the new build' installed_is 2
check '... keeping the one that ran as .prev' prev_is 1
check '... with nothing staged' no_staged
check '... saying so' said 'the previous build is kept'

# 3. The config is where the owner's protected paths live: a deploy that reset it would silently
# widen the sweep, so an existing file must not be touched, nor even opened by init-config.
fresh 1
printf '# hand edited: protected_paths = ["/home/nez/secrets"]\n' >"$config"
run_install
check 'an install over an edited config exits 0' test "$rc" = 0
check '... and leaves the edit alone' test "$(cat "$config")" = '# hand edited: protected_paths = ["/home/nez/secrets"]'
check '... never calling init-config' inits_count 0
check '... still putting the new build in place' installed_is 2

# 4. A binary this host cannot run: refused on the `--help` probe, before anything is changed. Half a
# deploy here means a 03:30 sweep that dies on exec format error and says nothing about it.
fresh 1
touch "$fake_broken"
run_install
check 'a binary that does not run is not installed' test "$rc" != 0
check '... and the reason is said' said 'does not run on this host'
check '... with the old build still in place' installed_is 1
check '... and nothing staged' no_staged
check '... no service file installed' test ! -e "$units/$name.service"
check '... and no timer file installed' test ! -e "$units/$name.timer"
check '... and no daemon-reload' not_calls_is 'daemon-reload'
check '... and no timer enabled' not_calls_is 'enable --now lucinagarbagecollector.timer'
check '... with the config untouched' test "$(cat "$config")" = '# stub defaults'

# 5. A build that produced no binary: same refusal, earlier.
fresh 1
: >"$fake_builds"
run_install
check 'a build with no binary fails' test "$rc" != 0
check '... and says which file is missing' said 'is missing or not executable'
check '... leaving the old build installed' installed_is 1
check '... and nothing staged' no_staged
check '... and no systemd call of any kind' test "$(wc -l <"$fake_calls" | tr -d ' ')" = 0

if [ -n "$fails" ]; then
    printf 'install.sh: FAILED%b\n' "$fails" >&2
    exit 1
fi
printf 'install.sh: every case passed\n'
