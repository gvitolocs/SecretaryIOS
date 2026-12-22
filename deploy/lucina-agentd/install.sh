#!/usr/bin/env bash
# Install lucina-agentd and lagent on nezopt from this checkout (user unit, no root):
#   deploy/lucina-agentd/install.sh        (what `lagent deploy lucina-agentd` runs, after deploy-guard check)
# - builds both binaries (cargo is incremental; an old binary must never be installed by mistake);
# - stages BOTH and checks that each one runs before either is put in place: a build that produced
#   agentd and not lagent used to leave the host with a new daemon and the old client, which is a
#   daemon whose own CLI no longer speaks its API (P1-8);
# - keeps the running ones as ~/.local/bin/<name>.bak-<UTC stamp>-pre-<sha8>;
# - installs deploy/lucina-agentd.service and reloads, so the keys incident:lucina-rs-earlyoom:20261117
#   decided on reach the host instead of staying in git: without this the unit kept the Restart= and
#   OOMScoreAdjust it was hand-copied with, however many times this script ran (JD-R016 finding 2).
#   The drop-ins in lucina-agentd.service.d are the host's and stay as they are (Honcho MCP, the
#   infisical-broker ExecStart, the journal name); they keep overriding whatever they set, the way a
#   drop-in does.
# - restarts lucina-agentd and waits for it to answer `lagent providers`;
# - and if it does not answer, or anything else after the swap fails, BOTH binaries go back and the
#   unit is restarted again. A deploy that ends with a daemon that does not answer used to leave the
#   host down with a line of shell telling the owner what to type; that is the same script's job
#   (P1-8). `$STATE/installed-sha` is how it can say which commit it went back to.
# A pipeline job that runs this keeps going while agentd restarts: jobs are their own systemd units.
set -euo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
TARGET=${CARGO_TARGET_DIR:-$REPO/target}
BIN=$HOME/.local/bin
UNITS=$HOME/.config/systemd/user
STATE=${XDG_DATA_HOME:-$HOME/.local/share}/lucina-agentd
SHA=$(git -C "$REPO" rev-parse --short=8 HEAD)
STAMP=$(date -u +%Y%m%dT%H%M%SZ)
MARK=$STATE/installed-sha
NAMES="lucina-agentd lagent"

# How long the daemon gets to answer after a restart: it reloads its store and its provider list.
WAIT=${LAGENT_INSTALL_WAIT:-30}

(cd "$REPO" && cargo build --release -p lucina-agentd --bins)

# Stage first, swap second: see the header. The staged names carry this build's sha, so two deploys
# of two different commits cannot write the same temp name. Every way out before the swap takes the
# staged files with it: a `*.new-<sha>` left in ~/.local/bin is harmless to the running host but is
# exactly the file a later deploy or a reader could mistake for what is installed.
abort_stage() {
  for name in $NAMES; do
    rm -f "$BIN/$name.new-$SHA"
  done
  echo "install.sh: $1; nothing was installed." >&2
  exit 1
}
mkdir -p "$BIN"
for name in $NAMES; do
  src=$TARGET/release/$name
  if ! [ -x "$src" ]; then
    abort_stage "$src is missing or not executable after the build"
  fi
  # `--help` is clap's own, and answers before the program reads any config: it proves the file is a
  # binary this host can run, which is the one thing a copy from a foreign target directory is not.
  if ! "$src" --help >/dev/null 2>&1; then
    abort_stage "$src does not run on this host"
  fi
  install -m 0755 "$src" "$BIN/$name.new-$SHA"
done

# The unit before the binaries: a checkout whose deploy file is missing or unreadable fails here,
# with the host untouched.
mkdir -p "$UNITS"
install -m 0644 "$REPO/deploy/lucina-agentd.service" "$UNITS/"
if ! systemctl --user daemon-reload; then
  abort_stage "systemctl --user daemon-reload failed"
fi

# From here on the host has changed, and every way out goes through roll_back.
prev=$(cat "$MARK" 2>/dev/null || echo)
for name in $NAMES; do
  if [ -f "$BIN/$name" ]; then
    cp -p "$BIN/$name" "$BIN/$name.bak-$STAMP-pre-$SHA"
  fi
  mv -f "$BIN/$name.new-$SHA" "$BIN/$name"
done
echo "installed lucina-agentd + lagent at $SHA (was: ${prev:-unknown}; previous kept as *.bak-$STAMP-pre-$SHA)"

roll_back() {
  echo "install.sh: $1; putting $NAMES back." >&2
  for name in $NAMES; do
    bak=$BIN/$name.bak-$STAMP-pre-$SHA
    if [ -f "$bak" ]; then
      cp -p "$bak" "$BIN/$name"
    else
      # Nothing to go back to: this host had no such binary before this deploy, so the new one stays.
      echo "install.sh: no backup of $name ($bak): $BIN/$name stays at $SHA" >&2
    fi
  done
  systemctl --user restart lucina-agentd.service || true
  if answers "$WAIT"; then
    echo "rolled back to ${prev:-$SHA}" >&2
  else
    # The old build does not answer either: it is not this swap that left the host down.
    echo "rolled back to ${prev:-$SHA}, and it does not answer either: journalctl --user -u lucina-agentd.service" >&2
  fi
  exit 1
}

answers() {
  local _
  for _ in $(seq 1 "$1"); do
    if "$BIN/lagent" --json providers >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  return 1
}

# `restart` does not fight the unit's Restart=always: systemd queues no start for a stop it was asked
# for, and a restart job is that suppressed stop plus one start. No maintenance marker wanted: the
# watchdog only reads a marker while the unit is inactive, and a restart leaves it active.
if ! systemctl --user restart lucina-agentd.service; then
  roll_back "systemctl --user restart lucina-agentd.service failed"
fi
# A deploy overrules an earlier stop on purpose (deploy/lucina-maint wrote that marker, and the unit
# is up now); leaving it would excuse the next unexpected exit until it expired. Cleared through the
# command itself, the way lucina-rs/install.sh does it, because that is what resolves the marker path
# from XDG_STATE_HOME: the hand-worked `rm -f` this replaces always looked under $HOME, so on a host
# that sets that variable it removed a file the watchdog never reads and left the real excuse in place
# (JD-R016 finding 5). This script installs its own copy of lucina-maint, so an agentd deploy never
# depends on the other service having been installed; it is the same file from the same checkout.
if ! install -m 0755 "$REPO/deploy/lucina-maint" "$BIN/lucina-maint"; then
  roll_back "cannot install $REPO/deploy/lucina-maint"
fi
if ! "$BIN/lucina-maint" start lucina-agentd >/dev/null; then
  roll_back "lucina-maint start lucina-agentd failed (its unit, or the maintenance marker)"
fi

if ! answers "$WAIT"; then
  roll_back "lucina-agentd did not answer \`lagent providers\` within $WAIT s"
fi

mkdir -p "$STATE"
printf '%s\n' "$SHA" > "$MARK"
systemctl --user --no-pager --lines=0 status lucina-agentd.service | head -3
echo "lucina-agentd + lagent $SHA answers; $MARK says $SHA"
