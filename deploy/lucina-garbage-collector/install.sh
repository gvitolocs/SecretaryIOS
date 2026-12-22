#!/usr/bin/env bash
# Install the Lucina disk & artifact garbage collector on this host from this checkout (user unit, no
# root):
#   deploy/lucina-garbage-collector/install.sh
#
# - builds the binary (`cargo` is incremental, and an old binary must never be installed by mistake);
# - checks the built file actually runs on this host before it replaces anything: clap answers `--help`
#   before it reads a config or opens /proc, so it proves the binary is this machine's architecture;
# - installs it atomically to ~/.local/bin/lucinagarbagecollector and keeps the one it replaced as
#   ~/.local/bin/lucinagarbagecollector.prev, so a bad build is one `mv` away from being undone;
# - writes ~/.config/lucina-garbage-collector/config.toml only when it is missing: the config is where
#   the owner's protected paths live, and a deploy that reset it would silently widen the sweep;
# - installs the service and the timer to ~/.config/systemd/user/, reloads, and enables the timer.
#
# Nothing is deleted by this script, and nothing is swept yet either: `systemctl --user enable --now
# <timer>` starts the timer's schedule, not the service, so the first sweep lands on the next 03:30
# window (Persistent= only catches up a night this host has already missed once, never a brand-new
# timer). To see the plan without waiting, run `lucinagarbagecollector scan`.
set -euo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
TARGET=${CARGO_TARGET_DIR:-$REPO/target}
BIN=$HOME/.local/bin
UNITS=$HOME/.config/systemd/user
NAME=lucinagarbagecollector
CONFIG=$HOME/.config/lucina-garbage-collector/config.toml
SHA=$(git -C "$REPO" rev-parse --short=8 HEAD 2>/dev/null || echo nogit)
# Staged on the destination filesystem so the swap below is a rename, not a copy: a partial copy
# landing at the real name is a binary the timer would then run.
STAGED=$BIN/$NAME.new-$SHA
trap 'rm -f "$STAGED"' EXIT

(cd "$REPO" && cargo build --release -p lucina-garbage-collector --bins)

src=$TARGET/release/$NAME
if ! [ -x "$src" ]; then
  echo "install.sh: $src is missing or not executable after the build." >&2
  exit 1
fi
if ! "$src" --help >/dev/null 2>&1; then
  echo "install.sh: $src does not run on this host (wrong architecture?)." >&2
  exit 1
fi

mkdir -p "$BIN"
install -m 0755 "$src" "$STAGED"
kept=''
if [ -f "$BIN/$NAME" ]; then
  cp -p "$BIN/$NAME" "$BIN/$NAME.prev"
  kept=' (the previous build is kept as '"$NAME"'.prev)'
fi
mv -f "$STAGED" "$BIN/$NAME"
echo "installed $BIN/$NAME at $SHA$kept"

# The config only when absent: see the header. init-config writes the defaults for this $HOME and
# round-trips them through the parser, so a file the sweep cannot read is never installed.
if [ -f "$CONFIG" ]; then
  echo "$CONFIG already exists: left alone."
else
  "$BIN/$NAME" init-config
fi

mkdir -p "$UNITS"
install -m 0644 "$REPO/deploy/lucina-garbage-collector/$NAME.service" "$UNITS/"
install -m 0644 "$REPO/deploy/lucina-garbage-collector/$NAME.timer" "$UNITS/"
systemctl --user daemon-reload
systemctl --user enable --now "$NAME.timer"
echo "enabled $NAME.timer: $(systemctl --user is-enabled "$NAME.timer" 2>/dev/null || echo unknown)"
echo "next runs: run 'lucinagarbagecollector status' for the last one, or start it now with" \
  "  systemctl --user start $NAME.service"
