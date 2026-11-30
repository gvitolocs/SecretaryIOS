#!/usr/bin/env bash
# Push one aarch64 binary, built on nezopt, to surya (LA-C075). Used by `lagent deploy <runtime>-surya`, which runs
# deploy-guard check first; this script asks the guard again, itself, so it cannot push a build the guard has not approved.
# Not run by anybody yet: every surya row in deploy/targets.tsv is disabled.
#   deploy/surya/install-binary.sh lucina-diagnostics-surya
# The binary goes over ssh as the stdin of ONE forced command on surya (deploy/surya/surya-receive: install the named
# binary, keep the previous one, restart the named unit). The key for it lives on nezopt; surya holds no key to nezopt.
# SURYA_PUSH_HOST is an ssh_config alias on nezopt (HostName, Port, User surya, IdentityFile, IdentitiesOnly: README.md,
# "Pushing binaries"), never a host name written here.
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
host=${SURYA_PUSH_HOST:?set SURYA_PUSH_HOST to the ssh_config alias of surya (its push key and port)}
src=$TARGET/aarch64-unknown-linux-gnu/release/$bin
[ -x "$src" ] || { echo "install-binary.sh: $src missing: run the recipe's build first" >&2; exit 1; }
# A fresh approval for this commit, here, inside whatever lock the caller holds: a dirty tree, a commit that is not
# main's tip, or a live build that is not an ancestor all stop the push.
if ! deploy-guard check --runtime "$runtime" --repo "$REPO"; then
  echo "install-binary.sh: deploy-guard did not approve $runtime: nothing is pushed" >&2
  exit 1
fi
# The unit waits for the encrypted storage (README.md, "Encrypted storage"); the binary lives on the unencrypted disk and
# holds no data, so it can be pushed while the storage is locked (try-restart leaves a unit that is not
# running alone; the new binary runs at the next unlock).
# shellcheck disable=SC2029  # the name is expanded here on purpose; the receiver allows only four names
ssh "$host" "install $bin" < "$src"
