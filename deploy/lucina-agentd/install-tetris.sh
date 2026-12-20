#!/usr/bin/env bash
# Install lucina-agentd and lagent on tetris as the login user `tetris` (no root).
#   deploy/lucina-agentd/install-tetris.sh
#     (what `lagent deploy lucina-agentd-tetris` runs, after deploy-guard check)
#
# Builds aarch64 on the machine that runs this script (nezopt, with cargo zigbuild),
# then copies the two binaries and the user unit over ssh to tetris and restarts
# the user unit. The account is TETRIS_USER (default tetris), the ssh alias is
# TETRIS_HOST (default tetris). Nothing here runs as root.
set -euo pipefail
runtime=lucina-agentd-tetris
REPO=$(cd "$(dirname "$0")/../.." && pwd)
TARGET=${CARGO_TARGET_DIR:-$REPO/target}
row=$(awk -F'\t' -v r="$runtime" '$1 == r { print $4 }' "$REPO/deploy/targets.tsv")
if [ "$row" != enabled ]; then
  echo "install-tetris.sh: $runtime is '${row:-missing}' in deploy/targets.tsv, not enabled: nothing is installed" >&2
  exit 1
fi
if ! deploy-guard check --runtime "$runtime" --repo "$REPO"; then
  echo "install-tetris.sh: deploy-guard did not approve $runtime: nothing is installed" >&2
  exit 1
fi

host=${TETRIS_HOST:-tetris}
user=${TETRIS_USER:-tetris}
TRIPLE=aarch64-unknown-linux-gnu
REL=$TARGET/$TRIPLE/release
SHA=$(git -C "$REPO" rev-parse --short=8 HEAD)
STAMP=$(date -u +%Y%m%dT%H%M%SZ)

need() { [ -x "$1" ] || { echo "install-tetris.sh: $1 missing: run the recipe's build first" >&2; exit 1; }; }
need "$REL/lucina-agentd"
need "$REL/lagent"

# The remote account must be the login user, never root.
remote_user=$(ssh -o BatchMode=yes -o ConnectTimeout=5 "$user@$host" 'id -un')
if [ "$remote_user" != "$user" ]; then
  echo "install-tetris.sh: $user@$host is '$remote_user', not $user" >&2
  exit 1
fi
if [ "$remote_user" = root ]; then
  echo "install-tetris.sh: refusing to install lucina-agentd as root" >&2
  exit 1
fi

ssh -o BatchMode=yes "$user@$host" 'mkdir -p "$HOME/.local/bin" "$HOME/.config/systemd/user" "$HOME/.local/share/lucina-agentd"'

for name in lucina-agentd lagent; do
  ssh -o BatchMode=yes "$user@$host" "if [ -f \"\$HOME/.local/bin/$name\" ]; then cp -p \"\$HOME/.local/bin/$name\" \"\$HOME/.local/bin/$name.bak-$STAMP-pre-$SHA\"; fi"
  scp -q -o BatchMode=yes "$REL/$name" "$user@$host:.local/bin/$name.new"
  ssh -o BatchMode=yes "$user@$host" "chmod 0755 \"\$HOME/.local/bin/$name.new\" && mv -f \"\$HOME/.local/bin/$name.new\" \"\$HOME/.local/bin/$name\""
done

scp -q -o BatchMode=yes "$REPO/deploy/lucina-agentd-tetris.service" "$user@$host:.config/systemd/user/lucina-agentd.service"
# Sample hosts table: written only when the account has none, so a live table is never overwritten.
ssh -o BatchMode=yes "$user@$host" 'test -f "$HOME/.local/share/lucina-agentd/hosts.toml"' \
  || scp -q -o BatchMode=yes "$REPO/deploy/lucina-agentd/hosts-tetris.toml" "$user@$host:.local/share/lucina-agentd/hosts.toml"

ssh -o BatchMode=yes "$user@$host" 'systemctl --user daemon-reload && systemctl --user enable --now lucina-agentd.service && systemctl --user restart lucina-agentd.service'

for _ in $(seq 1 30); do
  if ssh -o BatchMode=yes "$user@$host" '"$HOME/.local/bin/lagent" --json providers' >/dev/null 2>&1; then
    echo "installed lucina-agentd + lagent on $user@$host at $SHA"
    exit 0
  fi
  sleep 1
done
echo "lucina-agentd on $user@$host did not answer within 30 s" >&2
exit 1
