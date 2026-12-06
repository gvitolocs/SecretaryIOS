#!/usr/bin/env bash
# Push one aarch64 binary, built on nezopt, to tetris (CMF Phone 1, native Debian 13). `lagent deploy <runtime>-tetris` runs it, and
# runs deploy-guard check first; this script asks the guard again, itself, so it cannot push a build the guard has not approved.
# Nothing is pushed yet: every tetris row in deploy/targets.tsv is disabled, and a row is switched to enabled only by a reviewed commit.
#   deploy/tetris/install-binary.sh lucina-diagnostics-tetris
# What is approved and what is sent are tied together twice: the recipe's build step writes <binary>.built-from (the commit
# it was built from) only after a successful build, and this script refuses a binary whose marker is not HEAD; then it sends
# the sha256 of the bytes and that commit with the binary, and tetris-receive refuses bytes that do not hash to it and records
# both next to the installed binary. The guard approves a commit; the marker and the hash tie the bytes to it.
# The binary goes over ssh as the stdin of ONE forced command on tetris (deploy/tetris/tetris-receive: install the named
# binary, keep the previous one, restart the named unit, check it runs). The key for it lives on nezopt.
# TETRIS_PUSH_HOST is an ssh_config alias on nezopt (exposure/nezopt-ssh-config.snippet); the pipeline passes a step no
# environment, so it defaults to the alias that snippet creates.
set -euo pipefail
runtime=${1:?runtime, e.g. lucina-diagnostics-tetris}
case $runtime in *-tetris) ;; *) echo "install-binary.sh: $runtime is not a tetris runtime" >&2; exit 1 ;; esac
unit=${runtime%-tetris}
# The unit to restart and the name on the receiver's allowlist are the runtime's prefix. The binary on disk is not always
# that: the lucina-rs-tetris recipe builds -p lucina-server, whose binary (and build marker) are named `lucina`.
case $unit in
    lucina-rs) bin=lucina ;;
    *) bin=$unit ;;
esac
REPO=$(cd "$(dirname "$0")/../.." && pwd)
TARGET=${CARGO_TARGET_DIR:-$REPO/target}
row=$(awk -F'\t' -v r="$runtime" '$1 == r { print $4 }' "$REPO/deploy/targets.tsv")
if [ "$row" != enabled ]; then
  echo "install-binary.sh: $runtime is '${row:-missing}' in deploy/targets.tsv, not enabled: nothing is pushed" >&2
  exit 1
fi
# A fresh approval for this commit, here, inside whatever lock the caller holds, before anything of the build is read:
# a dirty tree, a commit that is not main's tip, a runtime the switch has not enabled or a live build that is not an
# ancestor all stop the push.
if ! deploy-guard check --runtime "$runtime" --repo "$REPO"; then
  echo "install-binary.sh: deploy-guard did not approve $runtime: nothing is pushed" >&2
  exit 1
fi
host=${TETRIS_PUSH_HOST:-tetris-push}
src=$TARGET/aarch64-unknown-linux-gnu/release/$bin
[ -x "$src" ] || { echo "install-binary.sh: $src missing: run the recipe's build first" >&2; exit 1; }
[ -f "$src.built-from" ] || { echo "install-binary.sh: $src.built-from missing: no build marker, so nothing says which commit this binary is: run the recipe's build" >&2; exit 1; }
head=$(git -C "$REPO" rev-parse HEAD)
built=$(cat "$src.built-from")
if [ "$built" != "$head" ]; then
  echo "install-binary.sh: $bin was built from $built but this tree is $head: rebuild before pushing" >&2
  exit 1
fi
sha=$(sha256sum "$src" | cut -d' ' -f1)
# The unit waits for the encrypted storage; while it is locked the receiver cannot restart the unit and fails the push,
# which is the truth: nothing is running on the new binary, so nothing is recorded.
# shellcheck disable=SC2029  # the names are expanded here on purpose; the receiver allows only seven names
ssh "$host" "install $unit $sha $head" < "$src"
