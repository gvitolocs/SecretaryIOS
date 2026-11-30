#!/usr/bin/env bash
# Push one aarch64 binary, built on nezopt, to surya (LA-C075). Used by `lagent deploy <runtime>-surya` after
# deploy-guard check. Not run by anybody yet: every surya row in deploy/targets.tsv is disabled.
#   deploy/surya/install-binary.sh lucina-diagnostics-surya
# The push goes FROM nezopt over SSH to the forward user's port on surya; surya never holds a key to nezopt.
# SURYA_PUSH_HOST is an ssh_config alias on nezopt (HostName, Port and IdentityFile live there, not here).
set -euo pipefail
runtime=${1:?runtime, e.g. lucina-diagnostics-surya}
case $runtime in *-surya) ;; *) echo "install-binary.sh: $runtime is not a surya runtime" >&2; exit 1 ;; esac
bin=${runtime%-surya}
REPO=$(cd "$(dirname "$0")/../.." && pwd)
TARGET=${CARGO_TARGET_DIR:-$REPO/target}
row=$(awk -F'\t' -v r="$runtime" '$1 == r { print $4 }' "$REPO/deploy/targets.tsv")
if [ "$row" != enabled ]; then
  echo "install-binary.sh: $runtime is '${row:-missing}' in deploy/targets.tsv, not enabled: nothing is pushed" >&2
  exit 1
fi
src=$TARGET/aarch64-unknown-linux-gnu/release/$bin
[ -x "$src" ] || { echo "install-binary.sh: $src missing: run the recipe's build first" >&2; exit 1; }
host=${SURYA_PUSH_HOST:?set SURYA_PUSH_HOST to the ssh_config alias of the surya forward user}
# The unit waits for the encrypted storage (deploy/surya/README.md, "Encrypted storage"); the binary itself lives on the
# unencrypted disk and holds no data, so it can be pushed while the storage is locked.
scp -q "$src" "$host:.local/bin/$bin.new"
# shellcheck disable=SC2029  # the names are expanded here on purpose
ssh "" "set -e; cd .local/bin; [ ! -f $bin ] || cp -p $bin $bin.prev; chmod 0755 $bin.new; mv -f $bin.new $bin; systemctl --user try-restart $bin.service"
