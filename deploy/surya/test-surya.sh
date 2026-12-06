#!/bin/sh
# Invariants of deploy/surya/ (LA-C075), read out of the files: nothing here installs, starts or contacts anything.
# Run by scripts/check-deploy-sh.sh (the `lagent merge` gate "deploy shell tests").
# shellcheck disable=SC2016  # the stub bodies and patterns are single-quoted on purpose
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
nft=$x/nezopt-surya-fence.nft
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
check 'acl: two rules to tag:surya (p1 8794, nezopt push port)' count_is '"dst": \["tag:surya:' 2 "$scratch/acl"
check 'acl: that rule is p1 -> 8794' has '"src": \["p1"\], "dst": \["tag:surya:8794"\]' "$scratch/acl"
check 'acl: no ssh section' hasnt '"ssh"' "$scratch/acl"
check 'nft: surya is dropped after the three ports' has 'saddr SURYA_TAILNET_IP/32   counter drop' "$scratch/nft"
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
PATH="$scratch/t/bin:$PATH" SURYA_PUSH_HOST=surya.invalid bash "$scratch/t/deploy/surya/install-binary.sh" a-surya > "$scratch/out" 2>&1 || rc=$?
check 'install-binary: a disabled row exits 1' [ "$rc" -eq 1 ]
check 'install-binary: and says it is not enabled' has 'not enabled' "$scratch/out"
check 'install-binary: and reached neither ssh nor scp' [ ! -e "$scratch/reached" ]
rc=0
bash "$scratch/t/deploy/surya/install-binary.sh" a-nezopt > "$scratch/out" 2>&1 || rc=$?
if [ "$rc" -eq 1 ] && has "not a surya runtime" "$scratch/out"; then ok "install-binary: a non-surya runtime is refused, for that reason"; else fail "install-binary: a non-surya runtime is refused, for that reason"; fi

# ---- LA-C075 review round 2 ------------------------------------------------------------------------------------------
# mkfake <dir> <name> <body>: an executable stub on a scratch PATH. Stubs log to $scratch/log and never touch the host.
mkfake() {
    mkdir -p "$1"
    printf '#!/bin/sh\n%s\n' "$3" > "$1/$2"
    chmod +x "$1/$2"
}
log=$scratch/log

# -- install-binary.sh: the push itself (fake ssh and scp on PATH), the guard approval, the bytes bound to the commit ---
p=$scratch/push
rel=$p/target/aarch64-unknown-linux-gnu/release
mkdir -p "$p/deploy/surya" "$rel"
cp "$here/install-binary.sh" "$p/deploy/surya/"
printf 'lucina-diagnostics-surya\tsurya\tx\tenabled\n' > "$p/deploy/targets.tsv"
git -C "$p" init -q
git -C "$p" -c user.name=t -c user.email=t@example.test commit -q --allow-empty -m base
commit=$(git -C "$p" rev-parse HEAD)
printf 'ELF-BYTES-OF-THE-BINARY' > "$rel/lucina-diagnostics"
chmod +x "$rel/lucina-diagnostics"
printf '%s\n' "$commit" > "$rel/lucina-diagnostics.built-from"
sha=$(sha256sum "$rel/lucina-diagnostics" | cut -d' ' -f1)
mkfake "$p/bin" ssh 'for a in "$@"; do printf "%s\n" "$a"; done > "$LOG.ssh.args"; cat > "$LOG.ssh.stdin"'
mkfake "$p/bin" scp 'echo scp >> "$LOG.scp"'
mkfake "$p/bin" deploy-guard 'echo "$*" > "$LOG.guard"; exit "${FAKE_GUARD_RC:-0}"'
push() { # push <guard rc> [host]; the script is bash, run by bash (it uses pipefail)
    rm -f "$log".*
    rc=0
    LOG=$log FAKE_GUARD_RC=$1 PATH="$p/bin:$PATH" CARGO_TARGET_DIR="$p/target" \
        env -u SURYA_PUSH_HOST ${2:+SURYA_PUSH_HOST=$2} bash "$p/deploy/surya/install-binary.sh" lucina-diagnostics-surya > "$scratch/push.out" 2>&1 < /dev/null || rc=$?
}
push 0 surya-push.invalid
check 'push: succeeds when the guard approves' [ "$rc" -eq 0 ]
check 'push: ssh gets the host, then exactly the remote command with the sha256 and the commit' [ "$(tail -n 2 "$log.ssh.args" | tr '\n' '|')" = "surya-push.invalid|install lucina-diagnostics $sha $commit|" ]
check 'push: ssh gets no empty argument' hasnt '^$' "$log.ssh.args"
check 'push: the binary is the stdin of that ssh' [ "$(cat "$log.ssh.stdin")" = 'ELF-BYTES-OF-THE-BINARY' ]
check 'push: no scp (the receiver is a forced command)' [ ! -e "$log.scp" ]
check 'push: the guard was asked for this runtime' has 'check --runtime lucina-diagnostics-surya' "$log.guard"
push 0
if [ "$rc" -eq 0 ] && [ -e "$log.ssh.args" ] && [ "$(tail -n 2 "$log.ssh.args" | head -n 1)" = surya-push ]; then ok 'push: with no SURYA_PUSH_HOST the alias defaults to surya-push (the pipeline passes no env)'; else fail 'push: with no SURYA_PUSH_HOST the alias defaults to surya-push (the pipeline passes no env)'; fi
push 1 surya-push.invalid
if [ "$rc" -ne 0 ] && [ ! -e "$log.ssh.args" ] && has 'deploy-guard did not approve' "$scratch/push.out"; then ok 'push: a refusing guard stops it before ssh, for that reason'; else fail 'push: a refusing guard stops it before ssh, for that reason'; fi
printf 'not-this-commit\n' > "$rel/lucina-diagnostics.built-from"
push 0 surya-push.invalid
if [ "$rc" -ne 0 ] && [ ! -e "$log.ssh.args" ] && has 'built from' "$scratch/push.out"; then ok 'push: a binary built from another commit is refused before ssh, for that reason'; else fail 'push: a binary built from another commit is refused before ssh, for that reason'; fi
rm -f "$rel/lucina-diagnostics.built-from"
push 0 surya-push.invalid
if [ "$rc" -ne 0 ] && [ ! -e "$log.ssh.args" ] && has 'build marker' "$scratch/push.out"; then ok 'push: a binary with no build marker is refused before ssh, for that reason'; else fail 'push: a binary with no build marker is refused before ssh, for that reason'; fi
printf '%s\n' "$commit" > "$rel/lucina-diagnostics.built-from"
check 'push: the host variable is not called the forward user' hasnt 'forward user' "$here/install-binary.sh"
check 'push: every surya recipe writes the build marker after a successful build' [ "$(awk '/^\[/ { surya = ($0 ~ /^\[deploy\..*-surya\]/) } surya && /^build = .*built-from/ { n++ } END { print n + 0 }' "$here/../../.lucina/pipeline.toml")" -eq 4 ]

# -- surya-receive: the forced command on surya (a test copy: only the program paths and the sleep differ) ---------------
r=$scratch/recv
mkdir -p "$r/home/.local/bin" "$r/xdg"
mkfake "$r/bin" systemctl 'echo "$*" >> "$LOG.systemctl"; case "$*" in *is-active*) exit "${FAKE_ACTIVE_RC:-0}";; esac'
mkfake "$r/bin" curl 'echo "$*" >> "$LOG.curl"; exit "${FAKE_CURL_RC:-0}"'
sed "s#/usr/bin/systemctl#$r/bin/systemctl#g;s#/usr/bin/curl#$r/bin/curl#g;s#^sleep 2\$#:#" "$here/surya-receive" > "$r/surya-receive"
check 'receive: the test copy differs from the script only in program paths and the sleep' [ "$(diff "$here/surya-receive" "$r/surya-receive" | grep -c '^<')" -le 5 ]
check 'receive: the program is hardcoded, no variable chooses it' sh -c "grep -q '/usr/bin/systemctl' '$here/surya-receive' && ! grep -q 'SURYA_SYSTEMCTL\\|SYSTEMCTL=' '$here/surya-receive'"
aarch64_elf() { printf '\177ELF\002\001\001\000\000\000\000\000\000\000\000\000\003\000\267\000rest-of-the-binary'; head -c 100 /dev/zero; }
x86_elf() { printf '\177ELF\002\001\001\000\000\000\000\000\000\000\000\000\003\000\076\000rest-of-the-binary'; head -c 100 /dev/zero; }
recv() { # recv <original command> <file that is the stdin> [VAR=value ...]
    rm -f "$log".*
    rc=0
    c=$1
    f=$2
    shift 2
    env LOG="$log" HOME="$r/home" XDG_RUNTIME_DIR="$r/xdg" PATH="$r/bin:$PATH" SSH_ORIGINAL_COMMAND="$c" "$@" \
        sh "$r/surya-receive" < "$f" > "$scratch/recv.out" 2>&1 || rc=$?
}
printf 'old-binary' > "$r/home/.local/bin/lucina-diagnostics"
aarch64_elf > "$scratch/a64.bin"; x86_elf > "$scratch/x86.bin"; printf '#!/bin/sh\necho pwned\n' > "$scratch/script.bin"
sha64=$(sha256sum "$scratch/a64.bin" | cut -d' ' -f1)
c40=1111111111111111111111111111111111111111
ok_cmd="install lucina-diagnostics $sha64 $c40"
recv "$ok_cmd" "$scratch/a64.bin"
if [ "$rc" -eq 0 ] && cmp -s "$r/home/.local/bin/lucina-diagnostics" "$scratch/a64.bin"; then ok 'receive: an aarch64 ELF whose sha256 matches is installed'; else fail 'receive: an aarch64 ELF whose sha256 matches is installed'; fi
check 'receive: the previous binary is kept as .prev' [ "$(cat "$r/home/.local/bin/lucina-diagnostics.prev")" = 'old-binary' ]
check 'receive: the unit is restarted by name and then asked if it is active' [ "$(cat "$log.systemctl")" = "--user restart lucina-diagnostics.service
--user is-active lucina-diagnostics.service" ]
check 'receive: diagnostics is probed on /health' has '127.0.0.1:8794/health' "$log.curl"
check 'receive: the sha256 and the commit are recorded next to the binary' sh -c "grep -q '$sha64' '$r/home/.local/bin/lucina-diagnostics.deployed' && grep -q '$c40' '$r/home/.local/bin/lucina-diagnostics.deployed'"
check 'receive: the binary is executable' [ -x "$r/home/.local/bin/lucina-diagnostics" ]
check 'receive: no .new is left' [ ! -e "$r/home/.local/bin/lucina-diagnostics.new" ]
recv "$ok_cmd" "$scratch/a64.bin" FAKE_ACTIVE_RC=3
if [ "$rc" -ne 0 ] && has 'not active' "$scratch/recv.out"; then ok 'receive: a unit that is not active afterwards fails the push, saying so'; else fail 'receive: a unit that is not active afterwards fails the push, saying so'; fi
recv "$ok_cmd" "$scratch/a64.bin" FAKE_CURL_RC=7
if [ "$rc" -ne 0 ] && has 'health' "$scratch/recv.out"; then ok 'receive: a failing /health probe fails the push, saying so'; else fail 'receive: a failing /health probe fails the push, saying so'; fi
for cmd in "install other-binary $sha64 $c40" "install lucina-diagnostics $sha64 $c40; id" "install ../lucina-diagnostics $sha64 $c40" 'install' 'install lucina-diagnostics' "install lucina-diagnostics $sha64" "install lucina-diagnostics $sha64 ${c40}1" "install lucina-diagnostics ${sha64}0 $c40" "install lucina-diagnostics $(printf '%s' "$sha64" | tr a-f A-F) $c40" 'bash' '' "restart lucina-diagnostics $sha64 $c40"; do
    rm -f "$r/home/.local/bin/other-binary"
    recv "$cmd" "$scratch/a64.bin"
    if [ "$rc" -ne 0 ] && has 'refused' "$scratch/recv.out" && [ ! -e "$log.systemctl" ] && [ ! -e "$r/home/.local/bin/other-binary" ]; then ok "receive: refuses '$cmd'"; else fail "receive: refuses '$cmd'"; fi
done
cp "$r/home/.local/bin/lucina-diagnostics" "$scratch/before"
recv "install lucina-diagnostics 0000000000000000000000000000000000000000000000000000000000000000 $c40" "$scratch/a64.bin"
if [ "$rc" -ne 0 ] && has 'sha256' "$scratch/recv.out" && cmp -s "$scratch/before" "$r/home/.local/bin/lucina-diagnostics" && [ ! -e "$log.systemctl" ]; then ok 'receive: bytes that do not match the claimed sha256 are refused and change nothing'; else fail 'receive: bytes that do not match the claimed sha256 are refused and change nothing'; fi
sha86=$(sha256sum "$scratch/x86.bin" | cut -d' ' -f1)
recv "install lucina-diagnostics $sha86 $c40" "$scratch/x86.bin"
if [ "$rc" -ne 0 ] && has 'aarch64' "$scratch/recv.out" && cmp -s "$scratch/before" "$r/home/.local/bin/lucina-diagnostics" && [ ! -e "$log.systemctl" ]; then ok 'receive: an x86 ELF is refused, saying aarch64, and the live binary and the unit are untouched'; else fail 'receive: an x86 ELF is refused, saying aarch64, and the live binary and the unit are untouched'; fi
shs=$(sha256sum "$scratch/script.bin" | cut -d' ' -f1)
recv "install lucina-diagnostics $shs $c40" "$scratch/script.bin"
if [ "$rc" -ne 0 ] && [ ! -e "$log.systemctl" ]; then ok 'receive: a script is refused'; else fail 'receive: a script is refused'; fi
ln -s "$scratch/victim" "$r/home/.local/bin/lucina-diagnostics.new"
recv "$ok_cmd" "$scratch/a64.bin"
if [ "$rc" -ne 0 ] && has 'symlink' "$scratch/recv.out" && [ ! -e "$scratch/victim" ] && [ ! -e "$log.systemctl" ]; then ok 'receive: a symlink at the .new path is refused and not followed'; else fail 'receive: a symlink at the .new path is refused and not followed'; fi
rm -f "$r/home/.local/bin/lucina-diagnostics.new"
check 'receive: reading stdin has a time limit' has 'timeout [0-9]* head' "$here/surya-receive"
check 'receive: it says how much free space it needs' has 'free space' "$here/surya-receive"
check 'receive: the allowlist is the four first movers' sh -c "for n in lucina-diagnostics secretary-maps secretary-nclient lucina-proactive; do grep -q \"\$n\" '$here/surya-receive' || exit 1; done"

# -- surya-unlock / surya-lock / surya-verify (fake cryptsetup, mount, umount, runuser) -------------------------------
v=$scratch/vlt
mkdir -p "$v/sbin"
cp "$here/vault/surya-unlock" "$here/vault/surya-lock" "$v/sbin/"
mkfake "$v/sbin" surya-verify 'echo verify >> "$LOG.calls"; exit "${FAKE_VERIFY_RC:-0}"'
mkfake "$v/bin" id 'if [ "${1:-}" = -u ] && [ $# -eq 1 ]; then echo 0; else echo 1000; fi'
mkfake "$v/bin" mountpoint 'exit "${FAKE_MOUNTED:-1}"'
mkfake "$v/bin" cryptsetup 'echo "cryptsetup $1" >> "$LOG.calls"; case $1 in status) exit "${FAKE_OPEN:-1}";; open) exit "${FAKE_OPEN_RC:-0}";; close) exit "${FAKE_CLOSE_RC:-0}";; esac'
mkfake "$v/bin" mount 'echo mount >> "$LOG.calls"; exit "${FAKE_MOUNT_RC:-0}"'
mkfake "$v/bin" umount 'echo umount >> "$LOG.calls"; exit "${FAKE_UMOUNT_RC:-0}"'
mkfake "$v/bin" runuser 'echo "runuser $*" >> "$LOG.calls"; case "$*" in *" stop "*) exit "${FAKE_STOP_RC:-0}";; *" start "*) exit "${FAKE_START_RC:-0}";; esac'
sbin() { # sbin <script> [VAR=value ...]
    s=$1
    shift
    rm -f "$log".*
    rc=0
    env LOG="$log" PATH="$v/bin:$PATH" "$@" sh "$v/sbin/$s" > "$scratch/vault.out" 2>&1 || rc=$?
}
called() { grep -q -e "$1" "$log.calls" 2>/dev/null; }
sbin surya-unlock FAKE_MOUNTED=1 FAKE_OPEN=1 FAKE_MOUNT_RC=1
if [ "$rc" -ne 0 ] && called 'cryptsetup open' && called 'cryptsetup close'; then ok 'unlock: a mount that fails closes the container this call opened'; else fail 'unlock: a mount that fails closes the container this call opened'; fi
 sbin surya-unlock FAKE_MOUNTED=1 FAKE_OPEN=0 FAKE_MOUNT_RC=1
if [ "$rc" -ne 0 ] && ! called 'cryptsetup open' && ! called 'cryptsetup close'; then ok 'unlock: a container opened by another unlock is not closed'; else fail 'unlock: a container opened by another unlock is not closed'; fi
 sbin surya-unlock FAKE_MOUNTED=1 FAKE_OPEN=1
if [ "$rc" -eq 0 ] && [ "$(grep -n -e '^verify' -e 'start' "$log.calls" | cut -d: -f2 | head -n 1)" = verify ] && called 'runuser.*start surya-vault.target'; then ok 'unlock: verify runs before the services start'; else fail 'unlock: verify runs before the services start'; fi
 sbin surya-unlock FAKE_MOUNTED=1 FAKE_OPEN=1 FAKE_VERIFY_RC=1
if [ "$rc" -ne 0 ] && ! called 'start surya-vault.target' && has 'NOT started' "$scratch/vault.out"; then ok 'unlock: a failed verify starts nothing and says so'; else fail 'unlock: a failed verify starts nothing and says so'; fi
 sbin surya-lock FAKE_MOUNTED=0 FAKE_OPEN=0 FAKE_UMOUNT_RC=32
if [ "$rc" -ne 0 ] && has 'STILL OPEN' "$scratch/vault.out" && hasnt 'surya-lock: locked' "$scratch/vault.out" && ! called 'cryptsetup close'; then ok 'lock: a busy umount says the vault is STILL OPEN and never claims locked'; else fail 'lock: a busy umount says the vault is STILL OPEN and never claims locked'; fi
 sbin surya-lock FAKE_MOUNTED=0 FAKE_OPEN=0
if [ "$rc" -eq 0 ] && called 'umount' && called 'cryptsetup close' && has 'surya-lock: locked' "$scratch/vault.out"; then ok 'lock: a clean lock stops, unmounts, closes and says locked'; else fail 'lock: a clean lock stops, unmounts, closes and says locked'; fi
 sbin surya-lock FAKE_MOUNTED=0 FAKE_OPEN=0 FAKE_STOP_RC=1
if [ "$rc" -ne 0 ] && ! called 'umount' && has 'STILL OPEN' "$scratch/vault.out"; then ok 'lock: services that did not stop leave the mount alone and say so'; else fail 'lock: services that did not stop leave the mount alone and say so'; fi
 sbin surya-lock FAKE_MOUNTED=0 FAKE_OPEN=0 FAKE_CLOSE_RC=5
if [ "$rc" -ne 0 ] && hasnt 'surya-lock: locked' "$scratch/vault.out"; then ok 'lock: a container that will not close is reported, not called locked'; else fail 'lock: a container that will not close is reported, not called locked'; fi

# surya-verify: the plaintext guarantee as checks
w=$scratch/verify
mkfake "$w/bin" id 'case "${1:-}" in -nG) echo "${FAKE_GROUPS:-lucina-svc}";; *) echo 0;; esac'
mkfake "$w/bin" swapon 'printf "%s" "${FAKE_SWAP:-}"'
mkfake "$w/bin" findmnt 'echo "${FAKE_SRC:-/dev/mapper/surya-vault}"'
mkfake "$w/bin" cryptsetup 'exit "${FAKE_OPEN:-0}"'
mkfake "$w/bin" systemd-analyze 'printf "[Journal]\n%s\n" "${FAKE_JOURNAL:-Storage=volatile}"'
mkfake "$w/bin" runuser 'case "$*" in *default.target*) printf "%s\n" "${FAKE_DEFAULT-surya-vault-locked.service}";; *list-dependencies*) printf "%s\n" "${FAKE_UNITS:-a.service b.service}";; *ReadWritePaths*) echo "${FAKE_RWP:-/srv/surya}";; *ProtectSystem*) echo "${FAKE_PROTECT:-strict}";; esac'
verify() {
    rc=0
    env PATH="$w/bin:$PATH" "$@" sh "$here/vault/surya-verify" > "$scratch/verify.out" 2>&1 || rc=$?
}
verify
check 'verify: all good passes' [ "$rc" -eq 0 ]
verify FAKE_SWAP='/dev/mmcblk0p9 partition 1G'
if [ "$rc" -ne 0 ] && grep -qi swap "$scratch/verify.out"; then ok 'verify: a swap on disk fails'; else fail 'verify: a swap on disk fails'; fi
verify FAKE_SRC=/dev/mmcblk0p9
check 'verify: /srv/surya not on the mapper fails' [ "$rc" -ne 0 ]
verify FAKE_OPEN=4
check 'verify: a mapper that is not open fails' [ "$rc" -ne 0 ]
verify FAKE_JOURNAL=Storage=persistent
if [ "$rc" -ne 0 ] && grep -qi journal "$scratch/verify.out"; then ok 'verify: a persistent journal fails'; else fail 'verify: a persistent journal fails'; fi
verify FAKE_PROTECT=no
if [ "$rc" -ne 0 ] && has 'ProtectSystem' "$scratch/verify.out"; then ok 'verify: a unit without ProtectSystem=strict fails'; else fail 'verify: a unit without ProtectSystem=strict fails'; fi
verify FAKE_DEFAULT='surya-vault-locked.service a.service'
if [ "$rc" -ne 0 ] && grep -q 'default.target' "$scratch/verify.out"; then ok 'verify: a service enabled into default.target fails'; else fail 'verify: a service enabled into default.target fails'; fi
verify FAKE_DEFAULT=
check 'verify: nothing in default.target passes (the locked notice is optional)' [ "$rc" -eq 0 ]
verify FAKE_RWP='/srv/surya /var/lib/other'
if [ "$rc" -ne 0 ] && has 'ReadWritePaths' "$scratch/verify.out"; then ok 'verify: a writable path outside /srv/surya fails'; else fail 'verify: a writable path outside /srv/surya fails'; fi
verify FAKE_GROUPS='lucina-svc sudo'
if [ "$rc" -ne 0 ] && grep -q 'sudo' "$scratch/verify.out"; then ok 'verify: a service account in sudo fails'; else fail 'verify: a service account in sudo fails'; fi


# -- surya-create: once only, never over an existing vault ----------------------------------------------------------------
check 'create: is valid sh' sh -n "$here/vault/surya-create"
guard_line=$(grep -n -e '-e "$IMG"' "$here/vault/surya-create" | head -n 1 | cut -d: -f1)
format_line=$(grep -n -e '^fallocate\|^cryptsetup luksFormat' "$here/vault/surya-create" | head -n 1 | cut -d: -f1)
if [ -n "$guard_line" ] && [ -n "$format_line" ] && [ "$guard_line" -lt "$format_line" ]; then ok 'create: refuses an existing image before it allocates or formats'; else fail 'create: refuses an existing image before it allocates or formats'; fi
check 'create: adds the fstab line only if it is not there' has 'grep -q .*surya-vault.*/etc/fstab' "$here/vault/surya-create"
check 'create: takes no key file' hasnt '--key-file' "$here/vault/surya-create"
# surya-create refuses a service account that is not the one it would have made, and touches nothing first
c=$scratch/create
mkfake "$c/bin" id 'case "$*" in -u) echo 0;; "lucina-svc") exit 0;; "-u lucina-svc") echo "${FAKE_UID:-500}";; "-nG lucina-svc") echo "${FAKE_GROUPS:-lucina-svc}";; *) echo 1;; esac'
mkfake "$c/bin" getent 'echo "lucina-svc:x:${FAKE_UID:-500}:${FAKE_UID:-500}::${FAKE_HOME:-/home/lucina-svc}:${FAKE_SHELL:-/bin/sh}"'
mkfake "$c/bin" cryptsetup '[ "$1" = status ] || echo "cryptsetup $*" >> "$LOG.mut"; exit 1'
for m in useradd usermod passwd fallocate chattr loginctl runuser mkfs.ext4 mount umount install; do
    mkfake "$c/bin" "$m" 'echo "$0 $*" >> "$LOG.mut"'
done
mkfake "$c/bin" mountpoint 'exit 1'
creat() { # creat VAR=value ...
    rm -f "$log".*
    rc=0
    env LOG="$log" PATH="$c/bin:$PATH" "$@" sh "$here/vault/surya-create" > "$scratch/create.out" 2>&1 < /dev/null || rc=$?
}
for case_ in 'FAKE_UID=1000' 'FAKE_UID=1001' 'FAKE_GROUPS=lucina-svc sudo' 'FAKE_GROUPS=adm' 'FAKE_GROUPS=wheel' 'FAKE_HOME=/home/surya' 'FAKE_SHELL=/bin/bash' 'FAKE_SHELL=/usr/sbin/nologin'; do
    creat "$case_"
    if [ "$rc" -ne 0 ] && grep -q 'lucina-svc' "$scratch/create.out" && grep -qi 'refus' "$scratch/create.out" && [ ! -e "$log.mut" ]; then ok "create: refuses an existing lucina-svc that is not its own ($case_), and changes nothing"; else fail "create: refuses an existing lucina-svc that is not its own ($case_), and changes nothing"; fi
done
check 'create: never names the login account as the service user' sh -c "! grep -q 'SVC_USER=surya' '$here/vault/surya-create'"
check 'create: also refuses a leftover authorized_keys of the service account' has 'authorized_keys' "$here/vault/surya-create"

# -- files: fence, sshd, forward unit, README, sandbox --------------------------------------------------------------------
check 'nft: every saddr is one explicit /32 or /128' sh -c "grep -v '^[[:space:]]*#' '$nft' | grep -q saddr && ! grep -v '^[[:space:]]*#' '$nft' | grep saddr | grep -v -e 'SURYA_TAILNET_IP/32' -e 'SURYA_TAILNET_IP6/128' | grep -q ."
check 'nft: no wider prefix is offered anywhere, comments included' sh -c "! grep -E '/(8|9|10|16|24|48|64)([^0-9]|\$)' '$nft'"
check 'nft: the file says /32 and /128 are required' sh -c "grep -q '/32' '$nft' && grep -q '/128' '$nft'"
sshd=$x/nezopt-sshd-surya-fwd.conf
permit_sshd=$(grep -v '^[[:space:]]*#' "$sshd" | sed -n 's/^[[:space:]]*PermitOpen[[:space:]]*//p' | tr ' ' '\n' | sort | tr '\n' ' ')
permit_keys=$(grep -o 'permitopen="[^"]*"' "$scratch/ak" | sed 's/permitopen="//;s/"//' | sort | tr '\n' ' ')
if [ -n "$permit_sshd" ] && [ "$permit_sshd" = "$permit_keys" ]; then ok 'sshd: PermitOpen equals the authorized_keys permitopen entries'; else fail 'sshd: PermitOpen equals the authorized_keys permitopen entries'; fi
check 'sshd: its own port, not 22, on the tailnet address only' sh -c "grep -q '^Port FORWARD_SSH_PORT' '$sshd' && ! grep -q '^Port 22\$' '$sshd' && grep -q '^ListenAddress NEZOPT_TAILNET_IP' '$sshd'"
check 'sshd: only the forward user may log in, by key, with no command' sh -c "grep -q '^AllowUsers surya-fwd\$' '$sshd' && grep -q '^ForceCommand /bin/false' '$sshd' && grep -q '^AuthenticationMethods publickey' '$sshd'"
check 'readme: the forward sshd is its own instance, never the shared one on 22' sh -c "! grep -q 'the same sshd' '$here/README.md' && grep -q 'second sshd' '$here/README.md'"
check 'forward unit: no system unit in a user unit (After=/Wants= of network-online or tailscaled)' hasnt 'tailscaled\|network-online' "$scratch/fwd"
check 'vault: the first-thing claim is gone' hasnt 'first thing that runs' "$here/vault/10-vault.conf"
check 'sandbox: mandatory, not optional' sh -c "! grep -qi 'optional' '$here/vault/20-sandbox.conf' && ! grep -qi 'optional' '$here/README.md'"
check 'create: makes the surya account'\''s .local/bin and units dir, and the README says so' sh -c "grep -q 'install -d.*\$home/.local/bin' '$here/vault/surya-create' && grep -q '.config/systemd/user' '$here/vault/surya-create' && grep -q '/home/lucina-svc/.local/bin' '$here/README.md'"
check 'readme: the surya account has a login shell only for the forced command, key from a root-owned file' sh -c "grep -q 'surya-receive' '$here/README.md' && ! grep -q 'shell /usr/sbin/nologin surya\$' '$here/README.md'"
check 'readme: the data goes off the phone first, at the rm and the shred' sh -c "[ \$(grep -c 'off the phone first' '$here/README.md') -ge 2 ]"
check 'readme: says step 1 has no alert or diagnostics path to p1' has 'no alert or diagnostics path to p1' "$here/README.md"
check 'acl: nezopt may push to surya on its own ssh port, nothing else inbound but p1' sh -c "grep -c '\"dst\": \\[\"tag:surya:' '$scratch/acl' | grep -qx 2 && grep -q '\"src\": \\[\"nezopt\"\\], \"dst\": \\[\"tag:surya:SURYA_SSH_PORT\"\\]' '$scratch/acl'"
check 'push sshd and key: forced command only, from nezopt only' sh -c "grep -q 'command=\"/usr/local/sbin/surya-receive\"' '$x/surya-push-authorized_keys.template' && grep -q 'restrict' '$x/surya-push-authorized_keys.template' && grep -q 'from=\"NEZOPT_TAILNET_IP\"' '$x/surya-push-authorized_keys.template' && ! grep -v '^#' '$x/surya-push-authorized_keys.template' | grep -q 'port-forwarding\\|pty' && grep -q '^Match User lucina-svc\$' '$x/surya-sshd-push.conf' && grep -q 'ForceCommand /usr/local/sbin/surya-receive' '$x/surya-sshd-push.conf'"

# -- the service account is lucina-svc; the owner's login account `surya` is never targeted ----------------------------
bad=$(grep -rEn '(Match User|^[[:space:]]*User|useradd|usermod|userdel|passwd( -l)?|runuser -u|sudo -u|AllowUsers|chown|SVC_USER|id -u|id -nG)[^|#]*[[:space:]="]surya([[:space:]"]|$)' "$here" -I | grep -v '/test-surya.sh:' || true)
if [ -z "$bad" ]; then ok 'no file targets the user surya (Match, passwd, usermod, useradd, runuser, sudo -u, chown, push alias)'; else fail "a file targets the user surya: $bad"; fi
check 'sshd push block is for lucina-svc, forced to surya-receive' sh -c "grep -q '^Match User lucina-svc\$' '$x/surya-sshd-push.conf' && grep -q 'ForceCommand /usr/local/sbin/surya-receive' '$x/surya-sshd-push.conf'"
check 'push alias logs in as lucina-svc' has '^    User lucina-svc$' "$x/nezopt-ssh-config.snippet"
check 'push alias is surya-push' has '^Host surya-push$' "$x/nezopt-ssh-config.snippet"
check 'the key file is /etc/ssh/authorized_keys.d/lucina-svc' sh -c "grep -q 'authorized_keys.d/lucina-svc' '$x/surya-push-authorized_keys.template' && grep -q 'authorized_keys.d/lucina-svc' '$here/README.md'"
for s in surya-unlock surya-lock surya-verify surya-create; do
    check "vault: $s runs the user manager of lucina-svc" has '^SVC_USER=lucina-svc$' "$here/vault/$s"
done
check 'readme: says the login account surya is untouched' sh -c "grep -q 'login account' '$here/README.md' && grep -q 'lucina-svc' '$here/README.md'"
check 'readme: nezopt is a standing path into the phone through the login account (README and the ACL comment)' sh -c "grep -q 'standing path' '$here/README.md' && grep -q 'standing path' '$x/tailscale-acl.snippet.hujson'"
check 'readme: lists the narrower option and what it would break' sh -c "grep -q 'narrower option' '$here/README.md' && grep -q 'ssh surya' '$here/README.md'"
check 'readme: whoever holds the push key can run any aarch64 binary as the service account' has 'can run any aarch64 binary as .lucina-svc' "$here/README.md"
check 'readme: the bootstrap record and the flock for the first deploy' sh -c "grep -q 'flock /tmp/lucina-merge.lock' '$here/README.md' && grep -q 'record --runtime lucina-diagnostics-surya.*--bootstrap' '$here/README.md'"
step1_unit=$(grep -n 'install the unit (adapt' "$here/README.md" | head -n 1 | cut -d: -f1)
step1_deploy=$(grep -n '^[0-9]*\. .lagent deploy lucina-diagnostics-surya' "$here/README.md" | head -n 1 | cut -d: -f1)
if [ -n "$step1_unit" ] && [ -n "$step1_deploy" ] && [ "$step1_unit" -lt "$step1_deploy" ]; then ok 'readme: step 1 installs the unit before the first deploy'; else fail 'readme: step 1 installs the unit before the first deploy'; fi
check 'readme: states what the guard approves and what binds the bytes to the commit' sh -c "grep -q 'built-from' '$here/README.md' && grep -q 'sha256' '$here/README.md'"

if [ -n "$fails" ]; then
    printf 'surya: FAILED%b\n' "$fails" >&2
    exit 1
fi
printf 'surya: every case passed\n'
