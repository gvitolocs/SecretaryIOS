#!/bin/sh
# Invariants of deploy/surya/ (LA-C075), read out of the files: nothing here installs, starts or contacts anything.
# Run by scripts/check-deploy-sh.sh (the `lagent merge` gate "deploy shell tests").
set -eu
CDPATH=
here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d "${TMPDIR:-/tmp}/test-surya.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
fails=''
ok() { printf '  ok: %s\n' "$1"; }
fail() {
    printf '  FAIL: %s\n' "$1" >&2
    fails="$fails\n  - $1"
}
check() { # check <what> <command...>
    what=$1
    shift
    if "$@"; then ok "$what"; else fail "$what"; fi
}
# strip <file> <out>: the file without comment lines.
strip() { grep -v '^[[:space:]]*\(#\|//\)' "$1" > "$2"; }
has() { grep -q -e "$1" "$2"; }
hasnt() { ! grep -q -e "$1" "$2"; }
count_is() { [ "$(grep -c -e "$1" "$3")" -eq "$2" ]; }

x=$here/exposure
strip "$x/surya-forward.service" "$scratch/fwd"
strip "$x/authorized_keys.template" "$scratch/ak"
strip "$x/tailscale-acl.snippet.hujson" "$scratch/acl"
strip "$x/nezopt-surya-fence.nft" "$scratch/nft"
strip "$here/vault/10-vault.conf" "$scratch/vault"

# The forward binds only surya's loopback and forwards only the two loopback ports.
check 'forward: exactly two -L' count_is ' -L ' 2 "$scratch/fwd"
check 'forward: both -L are 127.0.0.1:P:127.0.0.1:P of 5432 or 8000' count_is '-L 127\.0\.0\.1:\(5432\|8000\):127\.0\.0\.1:\(5432\|8000\)' 2 "$scratch/fwd"
check 'forward: no -R or -D' hasnt ' -[RD] ' "$scratch/fwd"
check 'forward: GatewayPorts=no' has 'GatewayPorts=no' "$scratch/fwd"
check 'forward: strict host key' has 'StrictHostKeyChecking=yes' "$scratch/fwd"
check 'forward: no agent' has 'IdentityAgent=none' "$scratch/fwd"
# The authorized_keys line is restricted to the two ports and runs nothing.
check 'authorized_keys: one line' count_is '' 1 "$scratch/ak"
for opt in 'restrict' 'port-forwarding' 'command="\/bin\/false"' 'permitopen="127\.0\.0\.1:5432"' 'permitopen="127\.0\.0\.1:8000"' 'from="SURYA_TAILNET_IP"' 'PLACEHOLDER'; do
    check "authorized_keys: $opt" has "$opt" "$scratch/ak"
done
check 'authorized_keys: no other permitopen' [ "$(grep -o 'permitopen=' "$scratch/ak" | wc -l)" -eq 2 ]
# The ACL gives tag:surya three destinations, p1 one inbound, and no Tailscale SSH.
check 'acl: tag:surya as source has exactly three rules' count_is '"src": \["tag:surya"\], "dst"' 3 "$scratch/acl"
check 'acl: they are 11436, 8830 and the forward port' [ "$(grep '"src": \["tag:surya"\], "dst"' "$scratch/acl" | grep -o 'nezopt:[A-Z0-9_]*' | sort | tr '\n' ' ')" = 'nezopt:11436 nezopt:8830 nezopt:FORWARD_SSH_PORT ' ]
check 'acl: one rule to tag:surya, from p1, port 8794' count_is '"dst": \["tag:surya:' 1 "$scratch/acl"
check 'acl: that rule is p1 -> 8794' has '"src": \["p1"\], "dst": \["tag:surya:8794"\]' "$scratch/acl"
check 'acl: no ssh section' hasnt '"ssh"' "$scratch/acl"
check 'nft: surya is dropped after the three ports' has 'saddr SURYA_TAILNET_IP  counter drop' "$scratch/nft"
check 'nft: the ports accepted are the ACL ones' has 'dport { 11436, 8830, FORWARD_SSH_PORT } accept' "$scratch/nft"
# The vault: nothing starts at boot but the locked notice; services say they wait; no passphrase anywhere.
check 'vault: only the locked notice is WantedBy=default.target' [ "$(grep -l 'WantedBy=default.target' "$here"/vault/* "$x"/*.service)" = "$here/vault/surya-vault-locked.service" ]
check 'vault: the forward hangs off surya-vault.target' has 'WantedBy=surya-vault.target' "$scratch/fwd"
check 'vault: 10-vault.conf is PartOf the target' has 'PartOf=surya-vault.target' "$scratch/vault"
check 'vault: 10-vault.conf says it is locked and exits 77' has 'LOCKED.*exit 77' "$scratch/vault"
check 'vault: 77 does not restart' has 'RestartPreventExitStatus=77' "$scratch/vault"
check 'vault: the mount is noauto' has 'noauto' "$here/README.md"
for s in surya-unlock surya-lock; do
    check "vault: $s is valid sh" sh -n "$here/vault/$s"
    strip "$here/vault/$s" "$scratch/$s"
    check "vault: $s takes no key file or key slot" hasnt '--key-file\|--key-slot\|--key-description' "$scratch/$s"
    check "vault: $s never pipes a passphrase" hasnt '\(echo\|printf\|cat\).*[^|]|[^|].*cryptsetup\|cryptsetup.*<<' "$scratch/$s"
done
# No private key or real-looking public key blob in any file here.
check 'no private key material' hasnt 'BEGIN [A-Z ]*PRIVATE KEY' "$here/README.md"
check 'no long base64 key blob' sh -c "! grep -rIlE 'ssh-(ed25519|rsa) AAAA[A-Za-z0-9+/]{20,}' '$here'"
# install-binary.sh refuses a disabled row and pushes nothing (no ssh or scp is ever reached).
mkdir -p "$scratch/t/deploy/surya" "$scratch/t/bin"
cp "$here/install-binary.sh" "$scratch/t/deploy/surya/"
printf 'a-surya\tsurya\tx\tdisabled\n' > "$scratch/t/deploy/targets.tsv"
for t in ssh scp; do
    printf '#!/bin/sh\necho reached >> "%s/reached"\n' "$scratch" > "$scratch/t/bin/$t"
    chmod +x "$scratch/t/bin/$t"
done
rc=0
PATH="$scratch/t/bin:$PATH" SURYA_PUSH_HOST=surya.invalid sh "$scratch/t/deploy/surya/install-binary.sh" a-surya > "$scratch/out" 2>&1 || rc=$?
check 'install-binary: a disabled row exits 1' [ "$rc" -eq 1 ]
check 'install-binary: and says it is not enabled' has 'not enabled' "$scratch/out"
check 'install-binary: and reached neither ssh nor scp' [ ! -e "$scratch/reached" ]
rc=0
sh "$scratch/t/deploy/surya/install-binary.sh" a-nezopt > "$scratch/out" 2>&1 || rc=$?
check 'install-binary: a non-surya runtime is refused' [ "$rc" -eq 1 ]

if [ -n "$fails" ]; then
    printf 'surya: FAILED%b\n' "$fails" >&2
    exit 1
fi
printf 'surya: every case passed\n'
