#!/bin/sh
# Invariants of deploy/tetris/ (TM-C002..C005, TM-C016, TM-C024), read out of the files and, where a script can be run against stubs,
# run: nothing here installs, starts, mounts, unlocks or contacts anything. Every scratch tree is under
# ${TMPDIR:-$HOME/scratch/tmp}, is removed on exit (failure included) and nothing outside it is written.
# Run by scripts/check-deploy-sh.sh (the `lagent merge` gate "deploy shell tests").
# shellcheck disable=SC2016  # the stub bodies and the patterns are single-quoted on purpose
set -eu
CDPATH=
here=$(cd "$(dirname "$0")" && pwd)
base=${TMPDIR:-$HOME/scratch/tmp}
[ -d "$base" ] || mkdir -p "$base"
scratch=$(mktemp -d "$base/test-tetris.XXXXXX")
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
# in_unit_section <file> <Section> <pattern>: a key that systemd will actually read from that section.
# A key in a section systemd does not look in is only warned about, and the unit runs without it.
in_unit_section() {
    awk -v s="[$2]" '{ if ($0 ~ /^\[/) on = ($0 == s); else if (on) print }' "$1" | grep -q "$3"
}
not_in_unit_section() { ! in_unit_section "$@"; }
# mkfake <dir> <name> <body>: an executable stub on a scratch PATH. Stubs log to $LOG.<name> and never touch the host.
mkfake() {
    mkdir -p "$1"
    printf '#!/bin/sh\n%s\n' "$3" > "$1/$2"
    chmod +x "$1/$2"
}
log=$scratch/log

# The nine lucina-svc vault runtimes on tetris, plus lucina-agentd (user unit of login account `tetris`, added in a3c0dffd).
names='lucina-diagnostics secretary-maps secretary-nclient lucina-proactive secretary-instagram secretary-pixiv lucina-rs secretary-server secretary-mcp'
all_tetris_names="$names lucina-agentd"
# The ten names the receiver takes: the nine runtimes plus lucimail, a command line tool with no row, no recipe and no unit.
allow_names="$names lucimail"
# The seven directories tetris-create lays out inside the vault (TM-C016 adds `mail`, for LuciMail's tokens and accounts).
vault_dirs='data mail broker etc forward cache tmp'
name_list() { for n in $names; do printf '%s\n' "$n"; done; }   # one per line, sorted by the caller
all_tetris_list() { for n in $all_tetris_names; do printf '%s\n' "$n"; done; }
binof() { # binof <unit> = the name cargo leaves in the release directory
    case $1 in
        lucina-rs) echo lucina ;;
        *) echo "$1" ;;
    esac
}

x=$here/exposure
strip "$x/tetris-forward.service" "$scratch/fwd"
strip "$x/authorized_keys.template" "$scratch/ak"
strip "$x/tailscale-acl.snippet.hujson" "$scratch/acl"
strip "$x/nezopt-tetris-fence.nft" "$scratch/nft"
strip "$x/nezopt-sshd-tetris-fwd.conf" "$scratch/fwdsshd"
strip "$x/tetris-sshd-push.conf" "$scratch/pushsshd"
strip "$x/tetris-push-authorized_keys.template" "$scratch/pushak"
strip "$here/vault/10-vault.conf" "$scratch/vault"
strip "$here/vault/20-sandbox.conf" "$scratch/sandbox"
strip "$here/vault/tetris-vault.target" "$scratch/target"

# -- exposure: the forward unit binds and opens only the two nezopt loopback ports -------------------------------
check 'forward: exactly two -L' count_is ' -L ' 2 "$scratch/fwd"
check 'forward: both -L are 127.0.0.1:P:127.0.0.1:P of 5432 or 8000' count_is '-L 127\.0\.0\.1:\(5432\|8000\):127\.0\.0\.1:\(5432\|8000\)' 2 "$scratch/fwd"
check 'forward: every -L names 127.0.0.1 on both sides' count_is ' -L 127[.]0[.]0[.]1:[0-9]*:127[.]0[.]0[.]1:' 2 "$scratch/fwd"
check 'forward: 5432 maps to 5432 and 8000 to 8000, nothing else is forwarded' sh -c "grep -q -e ' -L 127[.]0[.]0[.]1:5432:127[.]0[.]0[.]1:5432 ' '$scratch/fwd' && grep -q -e ' -L 127[.]0[.]0[.]1:8000:127[.]0[.]0[.]1:8000 ' '$scratch/fwd'"
check 'forward: no -R or -D' hasnt ' -[RD] ' "$scratch/fwd"
check 'forward: GatewayPorts=no' has 'GatewayPorts=no' "$scratch/fwd"
check 'forward: strict host key' has 'StrictHostKeyChecking=yes' "$scratch/fwd"
check 'forward: no agent, batch, its own key only, forward failure is fatal' sh -c "for o in IdentityAgent=none BatchMode=yes IdentitiesOnly=yes ExitOnForwardFailure=yes ServerAliveInterval=15; do grep -q -e \"-o \$o\" '$scratch/fwd' || exit 1; done"
check 'forward: it is -N (no command, no shell)' has ' -N -T ' "$scratch/fwd"
check 'forward: not the shared sshd port, the forward port instead' sh -c "grep -q -- '-p FORWARD_SSH_PORT' '$scratch/fwd' && ! grep -q -- '-p 22 ' '$scratch/fwd'"
check 'forward: key and known_hosts are on the encrypted storage' sh -c "grep -q -- '-i /srv/tetris/forward/id_ed25519' '$scratch/fwd' && grep -q 'UserKnownHostsFile=/srv/tetris/forward/known_hosts' '$scratch/fwd'"
check 'forward: logs in as the forward user, not an account with a shell' sh -c "grep -q 'tetris-fwd@NEZOPT_TAILNET_IP' '$scratch/fwd' && ! grep -qE '(lucina-svc|root)@' '$scratch/fwd'"
check 'forward: hangs off tetris-vault.target and is part of it' sh -c "grep -q 'WantedBy=tetris-vault.target' '$scratch/fwd' && grep -q 'PartOf=tetris-vault.target' '$scratch/fwd' && grep -q 'After=tetris-vault.target' '$scratch/fwd'"
check 'forward: nothing of it starts at boot (no default.target, no multi-user.target)' hasnt 'default.target\|multi-user.target' "$scratch/fwd"
check 'forward: 0077 umask, no new privileges' sh -c "grep -q 'UMask=0077' '$scratch/fwd' && grep -q 'NoNewPrivileges=yes' '$scratch/fwd'"
check 'forward: a user unit names no system unit (no tailscaled, no network-online)' hasnt 'tailscaled\|network-online' "$scratch/fwd"

# -- exposure: the nezopt authorized_keys of the forward user is locked to those two ports ------------------------
check 'authorized_keys: one line' count_is '' 1 "$scratch/ak"
for opt in 'restrict' 'port-forwarding' 'command="/bin/false"' 'permitopen="127[.]0[.]0[.]1:5432"' 'permitopen="127[.]0[.]0[.]1:8000"' 'from="TETRIS_TAILNET_IP"' 'PUBLIC_KEY_BASE64_PLACEHOLDER' ' ssh-ed25519 '; do
    check "authorized_keys: $opt" has "$opt" "$scratch/ak"
done
check 'authorized_keys: no other permitopen' [ "$(grep -o 'permitopen=' "$scratch/ak" | wc -l)" -eq 2 ]
check 'authorized_keys: no pty, no agent, no tunnel option to undo restrict' hasnt 'pty\|no-agent\|tunnel' "$scratch/ak"
check 'authorized_keys: named for the forward user (the comment is the only place it says so)' has 'tetris-forward' "$scratch/ak"

# -- exposure: the ACL gives tag:tetris three destinations, p1 the eight planned ports, nezopt the push port ----
# Each tests block is one line per list; the six lines are pulled out here so the checks read them like any other file.
# acl_test <src of the test block> <accept|deny> <out file>
acl_test() { grep -A2 "\"src\": \"$1\"" "$scratch/acl" | grep -m1 "\"$2\":" > "$3"; }
# ports_in <file>: the tag:tetris ports named in it, lowest first, one line.
ports_in() { grep -o 'tag:tetris:[0-9]*' "$1" | sed 's/.*://' | sort -n | tr '\n' ' '; }
check 'acl: the tests block has exactly one test per source' sh -c "for s in tag:tetris P1_TAILNET_IP NEZOPT_TAILNET_IP; do [ \"\$(grep -c \"\\\"src\\\": \\\"\$s\\\",\" '$scratch/acl')\" -eq 1 ] || exit 1; done"
acl_test tag:tetris accept "$scratch/t_self_acc"; acl_test tag:tetris deny "$scratch/t_self_den"
acl_test P1_TAILNET_IP accept "$scratch/t_p1_acc"; acl_test P1_TAILNET_IP deny "$scratch/t_p1_den"
acl_test NEZOPT_TAILNET_IP accept "$scratch/t_nz_acc"; acl_test NEZOPT_TAILNET_IP deny "$scratch/t_nz_den"
check 'acl: every test block carries both its accept and its deny list' sh -c "for f in t_self_acc t_self_den t_p1_acc t_p1_den t_nz_acc t_nz_den; do [ -s \"$scratch/\$f\" ] || exit 1; done"
check 'acl: tag:tetris exists and is admin-owned' sh -c "grep -q '\"tag:tetris\": \\[\"autogroup:admin\"\\]' '$scratch/acl'"
check 'acl: tag:tetris as source has exactly three rules' count_is '"src": \["tag:tetris"\], "dst"' 3 "$scratch/acl"
check 'acl: they are 11436, 8830 and the forward port' [ "$(grep '"src": \["tag:tetris"\], "dst"' "$scratch/acl" | grep -o 'nezopt:[A-Z0-9_]*' | sort | tr '\n' ' ')" = 'nezopt:11436 nezopt:8830 nezopt:FORWARD_SSH_PORT ' ]
check 'acl: six rules to tag:tetris (five p1 wave rules, the nezopt push port)' count_is '"dst": \["tag:tetris:' 6 "$scratch/acl"
check 'acl: p1 reaches the diagnostics port of wave 1' has '"src": \["p1"\], "dst": \["tag:tetris:8794"\]' "$scratch/acl"
check 'acl: inbound to tag:tetris comes from p1 and nezopt only' sh -c "! grep '\"dst\": \\[\"tag:tetris:' '$scratch/acl' | grep -v '\"src\": \\[\"p1\"\\]\|\"src\": \\[\"nezopt\"\\]' | grep -q ."
p1_rules=$(grep '"src": \["p1"\]' "$scratch/acl" | grep -o 'tag:tetris:[0-9]*' | sed 's/.*://' | sort -n | tr '\n' ' ')
check 'acl: p1 is granted exactly the eight ports of the plan' [ "$p1_rules" = '8790 8794 8800 8810 8840 8870 8871 8872 ' ]
check 'acl: p1 reaches secretary-server on 8800, so its Caddy can proxy getsecretary.tech to tetris' has '"src": \["p1"\], "dst": \["tag:tetris:8800", "tag:tetris:8810"\]}' "$scratch/acl"
check 'acl: p1 reaches secretary-mcp on 8810, so its Caddy can proxy /mcp and /oauth/* to tetris' has '"src": \["p1"\], "dst": \["tag:tetris:8800", "tag:tetris:8810"\]}' "$scratch/acl"
check 'acl: each of the eight p1 ports sits on a rule that names its wave' sh -c "for p in 8794 8840 8870 8871 8872 8790 8800 8810; do grep '\"src\": \\[\"p1\"\\]' '$scratch/acl' | grep \"tag:tetris:\$p\" | grep -q '// wave' || exit 1; done"
check 'acl: the p1 rules name the eight services, not numbers alone' sh -c "for s in lucina-diagnostics secretary-maps secretary-nclient secretary-instagram secretary-pixiv lucina-rs secretary-server secretary-mcp; do grep '\"src\": \\[\"p1\"\\]' '$scratch/acl' | grep -q \"\$s\" || exit 1; done"
check 'acl: nezopt reaches only TETRIS_SSH_PORT' has '"src": \["nezopt"\], "dst": \["tag:tetris:TETRIS_SSH_PORT"\]' "$scratch/acl"
check 'acl: nothing is granted to "*" or autogroup:member as src' hasnt '"src": \["\*"\]\|"src": \["autogroup:member"' "$scratch/acl"
check 'acl: no rule accepts nezopt:22 (the forward uses its own sshd)' hasnt '"dst": \["nezopt:22' "$scratch/acl"
check 'acl: the tests deny tag:tetris -> nezopt:22, :5432, :8000, p1:22, and 22 of the two machines the commented rules would open' sh -c "for e in NEZOPT_TAILNET_IP:22 NEZOPT_TAILNET_IP:5432 NEZOPT_TAILNET_IP:8000 P1_TAILNET_IP:22 SURYA_TAILNET_IP:22 NESPC_TAILNET_IP:22; do grep -q \"\$e\" '$scratch/t_self_den' || exit 1; done"
check 'acl: the tests accept tag:tetris the three nezopt ports and no others' sh -c "[ \"\$(grep -o 'NEZOPT_TAILNET_IP:[A-Z0-9_]*' '$scratch/t_self_acc' | wc -l)\" -eq 3 ] && grep -q 'NEZOPT_TAILNET_IP:FORWARD_SSH_PORT' '$scratch/t_self_acc'"
check 'acl: the tests accept p1 exactly what its rules accept' [ "$(ports_in "$scratch/t_p1_acc")" = "$p1_rules" ]
check 'acl: the tests deny p1 the phone ssh port, 5432 and 8000' sh -c "for e in tag:tetris:22 tag:tetris:5432 tag:tetris:8000; do grep -q \"\$e\" '$scratch/t_p1_den' || exit 1; done"
check 'acl: the tests deny nezopt the phone ssh port 22, so TETRIS_SSH_PORT cannot be it' sh -c "grep -q 'tag:tetris:22' '$scratch/t_nz_den' && grep -q 'tag:tetris:TETRIS_SSH_PORT' '$scratch/t_nz_acc'"
check 'acl: the snippet says TETRIS_SSH_PORT is never 22, and says what enforces it' sh -c "grep -q 'it is NEVER 22' '$x/tailscale-acl.snippet.hujson' && grep -q 'TETRIS_SSH_PORT is never 22' '$x/tailscale-acl.snippet.hujson'"
check 'acl: no Tailscale SSH section' hasnt '"ssh"' "$scratch/acl"
check 'acl: no accept anywhere that is not for these three sources' count_is '"action": "accept"' 9 "$scratch/acl"
readme_ports=$(grep -E '^  \| `[0-9]{4}` \|' "$here/README.md" | sed 's/^  | `\([0-9]*\)`.*/\1/' | sort -n | tr '\n' ' ')
check 'readme: its inbound table is exactly the ports the ACL grants p1' [ "$readme_ports" = "$p1_rules" ]
check 'readme: it says TETRIS_SSH_PORT is never 22' sh -c "grep -q 'TETRIS_SSH_PORT\` is never 22' '$here/README.md'"

# -- exposure: the second fence on nezopt ----------------------------------------------------------------------
nft=$x/nezopt-tetris-fence.nft
check 'nft: tetris is dropped after the three ports' has 'ip  saddr TETRIS_TAILNET_IP/32   counter drop' "$scratch/nft"
check 'nft: the ports accepted are the ACL ones' has 'dport { 11436, 8830, FORWARD_SSH_PORT } accept' "$scratch/nft"
check 'nft: loopback is accepted and not otherwise touched' sh -c "grep -q 'iifname \"lo\" accept' '$scratch/nft' && ! grep -q 'lo.*drop' '$scratch/nft'"
check 'nft: every saddr is one explicit /32 or /128' sh -c "grep -v '^[[:space:]]*#' '$nft' | grep -q saddr && ! grep -v '^[[:space:]]*#' '$nft' | grep saddr | grep -v -e 'TETRIS_TAILNET_IP/32' -e 'TETRIS_TAILNET_IP6/128' | grep -q ."
check 'nft: no wider prefix is offered anywhere, comments included' sh -c "! grep -E '/(8|9|10|16|24|48|64)([^0-9]|\$)' '$nft'"
check 'nft: the file says /32 and /128 are required' sh -c "grep -q '/32' '$nft' && grep -q '/128' '$nft'"
check 'nft: it is a table of its own, not an edit of the surya one' sh -c "grep -q 'table inet tetris_fence' '$nft' && ! grep -q 'surya' '$nft'"

# -- exposure: the sshd that serves the forward, and the unit that runs it --------------------------------------
check 'sshd fwd: its own port, not 22, on the tailnet address only' sh -c "grep -q '^Port FORWARD_SSH_PORT' '$scratch/fwdsshd' && ! grep -q '^Port 22\$' '$scratch/fwdsshd' && grep -q '^ListenAddress NEZOPT_TAILNET_IP' '$scratch/fwdsshd'"
check 'sshd fwd: only the forward user may log in, by key, with no command' sh -c "grep -q '^AllowUsers tetris-fwd\$' '$scratch/fwdsshd' && grep -q '^ForceCommand /bin/false' '$scratch/fwdsshd' && grep -q '^AuthenticationMethods publickey' '$scratch/fwdsshd'"
check 'sshd fwd: no password, no keyboard, no root, no PAM' sh -c "for o in 'PasswordAuthentication no' 'KbdInteractiveAuthentication no' 'PermitRootLogin no' 'UsePAM no'; do grep -q \"^\$o\$\" '$scratch/fwdsshd' || exit 1; done"
check 'sshd fwd: PermitOpen equals the authorized_keys permitopen entries' sh -c "p=\$(grep -v '^[[:space:]]*#' '$x/nezopt-sshd-tetris-fwd.conf' | sed -n 's/^[[:space:]]*PermitOpen[[:space:]]*//p' | tr ' ' '\n' | sort | tr '\n' ' '); k=\$(grep -o 'permitopen=\"[^\"]*\"' '$scratch/ak' | sed 's/permitopen=\"//;s/\"//' | sort | tr '\n' ' '); [ -n \"\$p\" ] && [ \"\$p\" = \"\$k\" ]"
check 'sshd fwd: forwarding is local-only and gateways are off' sh -c "grep -q '^AllowTcpForwarding local' '$scratch/fwdsshd' && grep -q '^GatewayPorts no' '$scratch/fwdsshd'"
check 'sshd fwd: no tty, no tunnel, no x11, no agent, no user environment' sh -c "for o in PermitTTY PermitTunnel X11Forwarding AllowAgentForwarding PermitUserEnvironment; do grep -q \"^\$o no\" '$scratch/fwdsshd' || exit 1; done"
check 'sshd fwd: the key is read from a root-owned file the user cannot edit' has '^AuthorizedKeysFile /etc/ssh/authorized_keys.d/%u' "$scratch/fwdsshd"
check 'sshd fwd: it is a whole sshd config of its own, never a Match block in the shared one' sh -c "! grep -q '^Match ' '$scratch/fwdsshd' && grep -qi 'second sshd instance' '$x/nezopt-sshd-tetris-fwd.conf'"
check 'sshd fwd: its own pid file, so it cannot fight the shared sshd for one' has '^PidFile /run/sshd_tetris_fwd.pid' "$scratch/fwdsshd"
strip "$x/nezopt-sshd-tetris-fwd.service" "$scratch/fwdunit"
check 'sshd fwd unit: the config is tested before it is started' has 'ExecStartPre=/usr/sbin/sshd -t -f /etc/ssh/sshd_tetris_fwd_config' "$scratch/fwdunit"
check 'sshd fwd unit: it runs sshd in the foreground on that config only' has 'ExecStart=/usr/sbin/sshd -D -f /etc/ssh/sshd_tetris_fwd_config' "$scratch/fwdunit"
check 'sshd fwd unit: it is a system unit on nezopt, retried, wanted by multi-user' sh -c "grep -q '^WantedBy=multi-user.target' '$scratch/fwdunit' && grep -q '^Restart=on-failure' '$scratch/fwdunit' && grep -q 'tailscaled.service' '$scratch/fwdunit'"
check 'sshd fwd unit: it never mentions the shared sshd service' hasnt 'sshd\.service' "$scratch/fwdunit"

# -- exposure: the push key on tetris, and the sshd block that forces the receiver -------------------------------
check 'push key: one line' count_is '' 1 "$scratch/pushak"
for opt in 'restrict' 'command="/usr/local/sbin/tetris-receive"' 'from="NEZOPT_TAILNET_IP"' 'PUBLIC_KEY_BASE64_PLACEHOLDER'; do
    check "push key: $opt" has "$opt" "$scratch/pushak"
done
check 'push key: it opens no forwarding, no pty and no tunnel' hasnt 'port-forwarding\|pty\|tunnel' "$scratch/pushak"
check 'push key: the file is /etc/ssh/authorized_keys.d/lucina-svc' has 'authorized_keys.d/lucina-svc' "$x/tetris-push-authorized_keys.template"
check 'push key: it is labelled nezopt-push and tetris holds no private key' sh -c "grep -q ' nezopt-push\$' '$scratch/pushak' && grep -qi 'tetris holds no private key' '$x/tetris-push-authorized_keys.template'"
check 'sshd push: the Match block is for lucina-svc, forced to tetris-receive' sh -c "grep -q '^Match User lucina-svc\$' '$scratch/pushsshd' && grep -q 'ForceCommand /usr/local/sbin/tetris-receive' '$scratch/pushsshd'"
check 'sshd push: key only, from a root-owned file' sh -c "grep -q '^    AuthenticationMethods publickey' '$scratch/pushsshd' && grep -q '^    AuthorizedKeysFile /etc/ssh/authorized_keys.d/%u' '$scratch/pushsshd' && grep -q '^    PasswordAuthentication no' '$scratch/pushsshd'"
check 'sshd push: no forwarding, tty, tunnel, agent, x11 or user environment' sh -c "for o in AllowTcpForwarding PermitTTY PermitTunnel AllowAgentForwarding X11Forwarding PermitUserEnvironment GatewayPorts; do grep -q \"\$o no\" '$scratch/pushsshd' || exit 1; done"
check 'sshd push: it grants nothing to the owner login account' sh -c "! grep -qE '^Match User (tetris|nez)\$' '$scratch/pushsshd'"
check 'ssh config: the push alias is tetris-push, logs in as lucina-svc, checks the host key' sh -c "grep -q '^Host tetris-push\$' '$x/nezopt-ssh-config.snippet' && grep -q '^    User lucina-svc\$' '$x/nezopt-ssh-config.snippet' && grep -q '^    StrictHostKeyChecking yes' '$x/nezopt-ssh-config.snippet' && grep -q '^    ForwardAgent no' '$x/nezopt-ssh-config.snippet'"

# -- vault: the drop-ins, the target and the locked notice ------------------------------------------------------
check 'vault: 10-vault.conf is PartOf and After the target' sh -c "grep -q 'PartOf=tetris-vault.target' '$scratch/vault' && grep -q 'After=tetris-vault.target' '$scratch/vault'"
check 'vault: 10-vault.conf says it is locked and exits 77' has 'LOCKED.*exit 77' "$scratch/vault"
check 'vault: the locked check is the mount point, not a flag file' has 'mountpoint -q /srv/tetris' "$scratch/vault"
check 'vault: 77 does not restart' has 'RestartPreventExitStatus=77' "$scratch/vault"
check 'vault: caches and tmp go onto the encrypted storage' sh -c "grep -q '^Environment=XDG_CACHE_HOME=/srv/tetris/cache' '$scratch/vault' && grep -q '^Environment=TMPDIR=/srv/tetris/tmp' '$scratch/vault'"
check 'vault: 10-vault.conf enables nothing itself' hasnt 'WantedBy' "$scratch/vault"
check 'sandbox: ProtectSystem=strict and the vault is the only writable path' sh -c "grep -q '^ProtectSystem=strict' '$scratch/sandbox' && grep -q '^ReadWritePaths=/srv/tetris' '$scratch/sandbox'"
check 'sandbox: home is read-only and /tmp is private' sh -c "grep -q '^ProtectHome=read-only' '$scratch/sandbox' && grep -q '^PrivateTmp=yes' '$scratch/sandbox'"
check 'sandbox: mandatory, not optional' sh -c "! grep -qi 'optional' '$here/vault/20-sandbox.conf' && ! grep -qi 'optional' '$here/README.md'"
check 'vault: only the locked notice is WantedBy=default.target' [ "$(grep -l 'WantedBy=default.target' "$here"/vault/* "$x"/*.service)" = "$here/vault/tetris-vault-locked.service" ]
check 'vault: the target has no [Install] section, so nothing installs it at boot' sh -c "! grep -q 'WantedBy\|\[Install\]' '$scratch/target' && grep -q '^Description=' '$scratch/target'"
check 'vault: the target says the owner unlock starts it, never boot' has 'never at boot' "$here/vault/tetris-vault.target"
check 'locked notice: it only runs while /srv/tetris is not a mount point' has 'ConditionPathIsMountPoint=!/srv/tetris' "$here/vault/tetris-vault-locked.service"
check 'locked notice: it writes to tmpfs only, never to the disk' sh -c "! grep 'ExecStart' '$here/vault/tetris-vault-locked.service' | grep -q '>.*\(srv\|home\|var\)'"
check 'alert drop-in: a failing unit notifies through the template unit' sh -c "grep -q '^OnFailure=pokoin-notify@%n.service' '$here/90-alert.conf' && grep -q '\[Unit\]' '$here/90-alert.conf'"
check 'alert drop-in: the file admits the notice may not exist yet, so a failure is silent' sh -c "grep -q 'pokoin-notify@.service must exist' '$here/90-alert.conf' && grep -q 'a failing tetris unit is silent' '$here/90-alert.conf' && grep -q 'nothing is installed by the repo' '$here/90-alert.conf'"

# -- vault: the four scripts, as files --------------------------------------------------------------------------
for s in tetris-create tetris-unlock tetris-lock tetris-verify; do
    check "vault: $s is valid sh" sh -n "$here/vault/$s"
    check "vault: $s is executable" [ -x "$here/vault/$s" ]
    check "vault: $s names lucina-svc as its service account" sh -c "grep -q '^SVC_USER=lucina-svc\$' '$here/vault/$s'"
    strip "$here/vault/$s" "$scratch/$s"
    check "vault: $s takes no key file, key slot or key description" hasnt '--key-file\|--key-slot\|--key-description' "$scratch/$s"
    check "vault: $s never pipes or echoes a passphrase" hasnt '\(echo\|printf\|cat\).*[^|]|[^|].*cryptsetup\|cryptsetup.*<<' "$scratch/$s"
    check "vault: $s reads no passphrase from a file or the environment" sh -c "! grep -qE '(VAULT_|LUKS_|TETRIS_)PASSPHRASE|--passphrase(-file)?' '$scratch/$s'"
    check "vault: $s runs as root and says so" sh -c "grep -q 'id -u' '$scratch/$s' && grep -q 'run it with sudo' '$scratch/$s'"
done
check 'vault: the mount is noauto and the container is LUKS2' sh -c "grep -q 'noauto' '$here/vault/tetris-create' && grep -q 'luksFormat --type luks2' '$here/vault/tetris-create'"
check 'vault: /srv/tetris is made immutable while empty, and the fstab line is added once' sh -c "grep -q 'chattr +i \"\$MNT\"' '$here/vault/tetris-create' && grep -q 'grep -q .*/dev/mapper/tetris-vault.*etc/fstab' '$here/vault/tetris-create'"
check 'create: refuses an existing vault before it allocates or formats' sh -c 'g=$(grep -n -e "-e \"\$IMG\"" '"$here"'/vault/tetris-create | head -n 1 | cut -d: -f1); f=$(grep -n -e "^fallocate\|^cryptsetup luksFormat" '"$here"'/vault/tetris-create | head -n 1 | cut -d: -f1); [ -n "$g" ] && [ -n "$f" ] && [ "$g" -lt "$f" ]'
check 'create: the copy off the phone is said before the shred' sh -c "[ \$(grep -c 'off the phone first' '$here/vault/tetris-create') -ge 1 ] && grep -q 'shred -u /root/tetris-vault.header' '$here/vault/tetris-create'"
check 'create: never names the login account as the service user' hasnt 'SVC_USER=tetris' "$here/vault/tetris-create"
check 'unlock: it starts the target only after a passing verify' sh -c 'v=$(grep -n "tetris-verify" '"$here"'/vault/tetris-unlock | head -n 1 | cut -d: -f1); s=$(grep -n "start tetris-vault.target" '"$here"'/vault/tetris-unlock | head -n 1 | cut -d: -f1); [ -n "$v" ] && [ -n "$s" ] && [ "$v" -lt "$s" ]'
check 'readme: the forward sshd is its own instance, never the shared one on 22' sh -c "! grep -q 'the same sshd' '$here/README.md' && grep -q 'second sshd' '$here/README.md'"
check 'readme: says the nine rows are disabled and switching one is a reviewed commit' sh -c "grep -q 'are \*\*disabled\*\*\|disabled' '$here/README.md' && grep -qi 'reviewed commit' '$here/README.md'"
check 'readme: whoever holds the push key can run any aarch64 binary as lucina-svc' has 'can run any aarch64 binary as' "$here/README.md"
check 'readme: the standing path and the narrower option are both named' sh -c "grep -q 'standing path' '$here/README.md' && grep -q 'standing path' '$x/tailscale-acl.snippet.hujson' && grep -q 'narrower option' '$x/tailscale-acl.snippet.hujson'"
check 'readme: the lucina vs lucina-rs name mapping is stated where the runbook reads it' sh -c "grep -q 'lucina.built-from' '$here/README.md' && grep -q 'not .lucina-rs.' '$here/README.md'"
# N1: the branch says what is here and what the merge waits for, without claiming the files are still owed.
check 'readme: deploy-guard and the tetris files are here; the install of the binary on nezopt is what is owed' sh -c "grep -q 'in this branch' '$here/README.md' && grep -qi 'deploy-guard' '$here/README.md' && grep -qi 'installed.*nezopt\|nezopt.*install' '$here/README.md' && ! grep -qi 'only this README' '$here/README.md'"
# N2: one name for the knob, and the number tetris-create actually defaults to.
check 'readme: the vault size is VAULT_SIZE, 24G, exactly as tetris-create reads it' sh -c "grep -q 'sudo VAULT_SIZE=64G sh tetris-create' '$here/README.md' && grep -q 'SIZE=\${VAULT_SIZE:-24G}' '$here/vault/tetris-create' && grep -q '24 GiB' '$here/README.md' && ! grep -q 'TETRIS_VAULT_SIZE' '$here/README.md'"
# N3: the mapping is stated as it works; the alternative that would need a unit edit is gone.
check 'readme: lucina-rs-tetris installs .local/bin/lucina-rs with no unit file change, and offers no ExecStart alternative' sh -c "grep -q '/home/lucina-svc/.local/bin/lucina-rs' '$here/README.md' && grep -q 'no unit file' '$here/README.md' && ! grep -q 'ExecStart' '$here/README.md'"

# -- targets.tsv and the recipes: nine rows, all disabled, each with its own recipe ----------------------------
tsv=$here/../targets.tsv
pipeline=$here/../../.lucina/pipeline.toml
for n in $names; do
    row=$(awk -F'\t' -v r="$n-tetris" '$1 == r { print $2 "\t" $4 }' "$tsv")
    check "targets.tsv: $n-tetris is a tetris row and is disabled" [ "$row" = 'tetris	disabled' ]
    check "pipeline.toml: [deploy.$n-tetris] exists" grep -q "^\[deploy\.$n-tetris\]\$" "$pipeline"
    check "pipeline.toml: its install step runs deploy/tetris/install-binary.sh $n-tetris" grep -q "^install = \"bash deploy/tetris/install-binary.sh $n-tetris\"\$" "$pipeline"
    check "pipeline.toml: its build writes $(binof "$n").built-from" sh -c "grep -A2 \"^\\[deploy\\.$n-tetris\\]\$\" '$pipeline' | grep -q '$(binof "$n").built-from'"
    check "tetris-receive: $n is on the allowlist" sh -c "grep -q ' $n |\\|($n |\| $n)' '$here/tetris-receive'"
done
awk -F'\t' '$1 == "secretary-server" { print $3 }' "$tsv" | tr ' ' '\n' | grep -v '^$' | sort > "$scratch/ss_nezopt"
awk -F'\t' '$1 == "secretary-server-tetris" { print $3 }' "$tsv" | tr ' ' '\n' | grep -v '^$' | sort > "$scratch/ss_tetris"
{ cat "$scratch/ss_nezopt"; echo deploy/tetris; } | sort > "$scratch/ss_want"
check 'targets.tsv: secretary-server-tetris reads exactly secretary-server paths plus deploy/tetris' cmp -s "$scratch/ss_tetris" "$scratch/ss_want"
check 'pipeline.toml: secretary-server-tetris is the aarch64 zigbuild of the same package, never the p1 musl build' sh -c "b=\$(grep -A2 '^\[deploy\.secretary-server-tetris\]\$' '$pipeline'); printf '%s\n' \"\$b\" | grep -q -- 'cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.41 -p secretary-server' && ! printf '%s\n' \"\$b\" | grep -q 'musl'"
awk -F'\t' '$1 == "secretary-mcp" { print $3 }' "$tsv" | tr ' ' '\n' | grep -v '^$' | sort > "$scratch/mc_nezopt"
awk -F'\t' '$1 == "secretary-mcp-tetris" { print $3 }' "$tsv" | tr ' ' '\n' | grep -v '^$' | sort > "$scratch/mc_tetris"
{ cat "$scratch/mc_nezopt"; echo deploy/tetris; } | sort > "$scratch/mc_want"
check 'targets.tsv: secretary-mcp-tetris reads exactly secretary-mcp paths plus deploy/tetris' cmp -s "$scratch/mc_tetris" "$scratch/mc_want"
check 'pipeline.toml: secretary-mcp-tetris is the aarch64 zigbuild of the same package, never the p1 musl build' sh -c "b=\$(grep -A2 '^\[deploy\.secretary-mcp-tetris\]\$' '$pipeline'); printf '%s\n' \"\$b\" | grep -q -- 'cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.41 -p secretary-mcp' && ! printf '%s\n' \"\$b\" | grep -q 'musl'"
check 'targets.tsv: exactly ten tetris rows (nine vault + lucina-agentd), no more' [ "$(awk -F'\t' '$2 == "tetris" { n++ } END { print n+0 }' "$tsv")" -eq 10 ]
check 'targets.tsv: no tetris row is enabled' [ "$(awk -F'\t' '$2 == "tetris" && $4 == "enabled" { n++ } END { print n+0 }' "$tsv")" -eq 0 ]
check 'targets.tsv: the tetris rows are only the ten names' [ "$(awk -F'\t' '$2 == "tetris" { sub(/-tetris$/, "", $1); print $1 }' "$tsv" | sort | tr '\n' ' ')" = "$(all_tetris_list | sort | tr '\n' ' ')" ]
check 'targets.tsv: its comment says the parser change is in this branch and the installed binary is what gates the merge' sh -c "grep -q 'TM-C001, and that change is in this branch' '$tsv' && grep -qi 'before the merge' '$tsv' && ! grep -qi 'special-cases host' '$tsv'"
check 'pipeline.toml: exactly ten tetris recipes (nine vault + lucina-agentd)' [ "$(grep -c '^\[deploy\..*-tetris\]$' "$pipeline")" -eq 10 ]
check 'pipeline.toml: lucina-rs-tetris builds -p lucina-server (the package whose binary is lucina)' sh -c "grep -A2 '^\[deploy\.lucina-rs-tetris\]\$' '$pipeline' | grep -q -- '-p lucina-server'"
check 'pipeline.toml: the two standalone crates build from their own manifest into the shared target' sh -c "for n in secretary-instagram secretary-pixiv; do grep -A2 \"^\\[deploy\\.\$n-tetris\\]\$\" '$pipeline' | grep -q -- \"--manifest-path crates/\$n/Cargo.toml\" || exit 1; grep -A2 \"^\\[deploy\\.\$n-tetris\\]\$\" '$pipeline' | grep -q -- '--target-dir' || exit 1; done"
check 'pipeline.toml: no tetris recipe builds on tetris or pushes with scp' sh -c "! grep '^\(build\|install\) = ' '$pipeline' | grep 'tetris' | grep -q 'scp\|ssh tetris'"
check 'install-binary.sh: every tetris recipe writes its marker after a successful build' sh -c "[ \$(grep -c '^build = .*built-from' '$pipeline') -eq 14 ] && [ \$(grep -A2 '^\\[deploy\\..*-tetris\\]\$' '$pipeline' | grep -c '^build = .*built-from') -eq 10 ]"

# -- install-binary.sh: a disabled row is refused and nothing is reached ----------------------------------------
mkdir -p "$scratch/t/deploy/tetris" "$scratch/t/bin"
cp "$here/install-binary.sh" "$scratch/t/deploy/tetris/"
awk -F'\t' 'BEGIN { OFS = "\t" } $2 == "tetris" { print $1, $2, $3, "disabled" }' "$tsv" > "$scratch/t/deploy/targets.tsv"
for t in ssh scp; do
    printf '#!/bin/sh\necho reached >> "%s/reached"\n' "$scratch" > "$scratch/t/bin/$t"
    chmod +x "$scratch/t/bin/$t"
done
rc=0
PATH="$scratch/t/bin:$PATH" TETRIS_PUSH_HOST=tetris.invalid bash "$scratch/t/deploy/tetris/install-binary.sh" lucina-rs-tetris > "$scratch/out" 2>&1 || rc=$?
check 'install-binary: a disabled row exits 1' [ "$rc" -eq 1 ]
check 'install-binary: and says it is not enabled' has 'not enabled' "$scratch/out"
check 'install-binary: and reached neither ssh nor scp' [ ! -e "$scratch/reached" ]
rc=0
bash "$scratch/t/deploy/tetris/install-binary.sh" lucina-rs-nezopt > "$scratch/out" 2>&1 || rc=$?
if [ "$rc" -eq 1 ] && has 'not a tetris runtime' "$scratch/out"; then ok 'install-binary: a non-tetris runtime is refused, for that reason'; else fail 'install-binary: a non-tetris runtime is refused, for that reason'; fi
check 'install-binary: it asks the guard again, itself' has 'deploy-guard check --runtime' "$here/install-binary.sh"
check 'install-binary: a refusing guard stops it before anything is read' has 'deploy-guard did not approve' "$here/install-binary.sh"
check 'install-binary: the host is TETRIS_PUSH_HOST and defaults to the ssh alias tetris-push' sh -c "grep -q 'TETRIS_PUSH_HOST:-tetris-push' '$here/install-binary.sh' && grep -q '^Host tetris-push\$' '$x/nezopt-ssh-config.snippet'"
check 'install-binary: it never uses scp (the receiver is a forced command)' hasnt 'scp ' "$here/install-binary.sh"

# -- install-binary.sh: the unit / binary split, with a stubbed enabled row, guard and ssh -----------------------
p=$scratch/push
rel=$p/target/aarch64-unknown-linux-gnu/release
mkdir -p "$p/deploy/tetris" "$p/bin" "$rel"
cp "$here/install-binary.sh" "$p/deploy/tetris/"
{
    awk -F'\t' 'BEGIN { OFS = "\t" } $2 == "tetris" { print $1, $2, $3, "enabled"; next } { print }' "$tsv"
} > "$p/deploy/targets.tsv"
git -C "$p" init -q
git -C "$p" -c user.name=t -c user.email=t@example.test commit -q --allow-empty -m base
commit=$(git -C "$p" rev-parse HEAD)
mkfake "$p/bin" ssh 'for a in "$@"; do printf "%s\n" "$a"; done > "$LOG.ssh.args"; cat > "$LOG.ssh.stdin"'
mkfake "$p/bin" scp 'echo scp >> "$LOG.scp"'
mkfake "$p/bin" deploy-guard 'echo "$*" > "$LOG.guard"; exit "${FAKE_GUARD_RC:-0}"'
pushit() { # pushit <runtime> <guard rc> [host]; the script is bash, run by bash (it uses pipefail)
    rm -f "$log".*
    rc=0
    LOG=$log FAKE_GUARD_RC=$2 PATH="$p/bin:$PATH" CARGO_TARGET_DIR="$p/target" \
        env -u TETRIS_PUSH_HOST ${3:+TETRIS_PUSH_HOST=$3} bash "$p/deploy/tetris/install-binary.sh" "$1" > "$scratch/push.out" 2>&1 < /dev/null || rc=$?
}
# A decoy at the runtime-prefix name, built from another commit: only the mapping can avoid reading it.
printf 'THE-WRONG-BINARY-NAMED-LIKE-THE-UNIT' > "$rel/lucina-rs"
chmod +x "$rel/lucina-rs"
printf 'deadbeefdeadbeefdeadbeefdeadbeefdeadbeef\n' > "$rel/lucina-rs.built-from"
printf 'ELF-BYTES-OF-THE-LUCINA-SERVER-BINARY' > "$rel/lucina"
chmod +x "$rel/lucina"
printf '%s\n' "$commit" > "$rel/lucina.built-from"
sha=$(sha256sum "$rel/lucina" | cut -d' ' -f1)
pushit lucina-rs-tetris 0 tetris-push.invalid
check 'push: lucina-rs-tetris succeeds when the guard approves' [ "$rc" -eq 0 ]
check 'push: ssh gets the host, then install with the UNIT name, the sha256 and the commit' [ "$(tail -n 2 "$log.ssh.args" | tr '\n' '|')" = "tetris-push.invalid|install lucina-rs $sha $commit|" ]
check 'push: the sha256 sent is not the decoy one' sh -c "[ \"$sha\" != \"$(sha256sum "$rel/lucina-rs" | cut -d' ' -f1)\" ]"
check 'push: the bytes sent are the lucina binary' [ "$(cat "$log.ssh.stdin")" = 'ELF-BYTES-OF-THE-LUCINA-SERVER-BINARY' ]
check 'push: ssh gets no empty argument' hasnt '^$' "$log.ssh.args"
check 'push: no scp' [ ! -e "$log.scp" ]
check 'push: the guard was asked for the runtime, not the binary' has 'check --runtime lucina-rs-tetris' "$log.guard"
if [ "$rc" -eq 0 ] && [ -e "$log.ssh.args" ]; then ok 'push: the decoy lucina-rs.built-from names another commit and did not stop it, so the marker it read is lucina.built-from'; else fail 'push: the decoy lucina-rs.built-from names another commit and did not stop it, so the marker it read is lucina.built-from'; fi
printf 'not-this-commit\n' > "$rel/lucina.built-from"
pushit lucina-rs-tetris 0 tetris-push.invalid
if [ "$rc" -ne 0 ] && [ ! -e "$log.ssh.args" ] && has 'built from' "$scratch/push.out"; then ok 'push: a lucina built from another commit is refused before ssh, for that reason'; else fail 'push: a lucina built from another commit is refused before ssh, for that reason'; fi
printf '%s\n' "$commit" > "$rel/lucina.built-from"
rm -f "$rel/lucina.built-from"
pushit lucina-rs-tetris 0 tetris-push.invalid
if [ "$rc" -ne 0 ] && [ ! -e "$log.ssh.args" ] && has 'build marker' "$scratch/push.out"; then ok 'push: a binary with no build marker is refused before ssh, for that reason'; else fail 'push: a binary with no build marker is refused before ssh, for that reason'; fi
printf '%s\n' "$commit" > "$rel/lucina.built-from"
rm -f "$rel/lucina"
pushit lucina-rs-tetris 0 tetris-push.invalid
if [ "$rc" -ne 0 ] && [ ! -e "$log.ssh.args" ] && has 'missing' "$scratch/push.out"; then ok 'push: without release/lucina it refuses, though an executable release/lucina-rs is sitting there'; else fail 'push: without release/lucina it refuses, though an executable release/lucina-rs is sitting there'; fi
printf 'ELF-BYTES-OF-THE-LUCINA-SERVER-BINARY' > "$rel/lucina"
chmod +x "$rel/lucina"
pushit lucina-rs-tetris 0
if [ "$rc" -eq 0 ] && [ "$(tail -n 2 "$log.ssh.args" | head -n 1)" = tetris-push ]; then ok 'push: with no TETRIS_PUSH_HOST the alias defaults to tetris-push (the pipeline passes no env)'; else fail 'push: with no TETRIS_PUSH_HOST the alias defaults to tetris-push (the pipeline passes no env)'; fi
pushit lucina-rs-tetris 1 tetris-push.invalid
if [ "$rc" -ne 0 ] && [ ! -e "$log.ssh.args" ] && has 'deploy-guard did not approve' "$scratch/push.out"; then ok 'push: a refusing guard stops it before ssh, for that reason'; else fail 'push: a refusing guard stops it before ssh, for that reason'; fi
# The other eight: binary name equals unit name.
for n in lucina-diagnostics secretary-maps secretary-nclient lucina-proactive secretary-instagram secretary-pixiv secretary-server secretary-mcp; do
    printf 'ELF-BYTES-OF-%s' "$n" > "$rel/$n"
    chmod +x "$rel/$n"
    printf '%s\n' "$commit" > "$rel/$n.built-from"
    nsha=$(sha256sum "$rel/$n" | cut -d' ' -f1)
    pushit "$n-tetris" 0 tetris-push.invalid
    if [ "$rc" -eq 0 ] && [ "$(tail -n 1 "$log.ssh.args")" = "install $n $nsha $commit" ] && [ "$(cat "$log.ssh.stdin")" = "ELF-BYTES-OF-$n" ]; then
        ok "push: $n-tetris sends install $n <sha> <head> from release/$n"
    else
        fail "push: $n-tetris sends install $n <sha> <head> from release/$n"
    fi
done
check 'push: install-binary.sh never restarts a unit called lucina' sh -c "! grep -q 'install lucina ' '$here/install-binary.sh'"

# -- tetris-receive: the forced command on tetris (a test copy: only the program paths and the sleep differ) ----
r=$scratch/recv
mkdir -p "$r/home/.local/bin" "$r/xdg"
mkfake "$r/bin" systemctl 'echo "$*" >> "$LOG.systemctl"; case "$*" in *restart*) exit "${FAKE_RESTART_RC:-0}";; *is-active*) exit "${FAKE_ACTIVE_RC:-0}";; esac'
mkfake "$r/bin" curl 'echo "$*" >> "$LOG.curl"; exit "${FAKE_CURL_RC:-0}"'
mkfake "$r/bin" df 'printf "Filesystem     1024-blocks    Used Available Capacity Mounted on\n/dev/sdc82        90000000 1000000  80000000       2% /tmp\n"'
sed "s#/usr/bin/systemctl#$r/bin/systemctl#g;s#/usr/bin/curl#$r/bin/curl#g;s#^sleep 2\$#:#" "$here/tetris-receive" > "$r/tetris-receive"
check 'receive: the test copy differs from the script only in the program paths and the sleep' [ "$(diff "$here/tetris-receive" "$r/tetris-receive" | grep -c '^<')" -le 5 ]
check 'receive: the programs are hardcoded, no variable chooses them' sh -c "grep -q '/usr/bin/systemctl' '$here/tetris-receive' && grep -q '/usr/bin/curl' '$here/tetris-receive' && ! grep -q 'SYSTEMCTL=\|CURL=\|TETRIS_SYSTEMCTL\|TETRIS_CURL' '$here/tetris-receive'"
aarch64_elf() { printf '\177ELF\002\001\001\000\000\000\000\000\000\000\000\000\003\000\267\000rest-of-the-binary'; head -c 100 /dev/zero; }
x86_elf() { printf '\177ELF\002\001\001\000\000\000\000\000\000\000\000\000\003\000\076\000rest-of-the-binary'; head -c 100 /dev/zero; }
recv() { # recv <original command> <file that is the stdin> [VAR=value ...]
    rm -f "$log".*
    rc=0
    c=$1
    f=$2
    shift 2
    env LOG="$log" HOME="$r/home" XDG_RUNTIME_DIR="$r/xdg" PATH="$r/bin:$PATH" SSH_ORIGINAL_COMMAND="$c" "$@" \
        sh "$r/tetris-receive" < "$f" > "$scratch/recv.out" 2>&1 || rc=$?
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
check 'receive: diagnostics is probed on /health, on loopback and with a time limit' sh -c "grep -q -- '-fsS -m 5 -o /dev/null http://127[.]0[.]0[.]1:8794/health' '$log.curl' && [ \"\$(grep -c . '$log.curl')\" -eq 1 ]"
check 'receive: the sha256 and the commit are recorded next to the binary' sh -c "grep -q '$sha64' '$r/home/.local/bin/lucina-diagnostics.deployed' && grep -q '$c40' '$r/home/.local/bin/lucina-diagnostics.deployed'"
check 'receive: the binary is executable' [ -x "$r/home/.local/bin/lucina-diagnostics" ]
check 'receive: no .new is left' [ ! -e "$r/home/.local/bin/lucina-diagnostics.new" ]
check 'receive: it says which name and hash it installed' has 'installed lucina-diagnostics' "$scratch/recv.out"
# lucina-rs is the name the unit runs; the bytes came from the binary called lucina.
recv "install lucina-rs $sha64 $c40" "$scratch/a64.bin"
if [ "$rc" -eq 0 ] && cmp -s "$r/home/.local/bin/lucina-rs" "$scratch/a64.bin" && [ "$(cat "$log.systemctl")" = "--user restart lucina-rs.service
--user is-active lucina-rs.service" ]; then ok 'receive: install lucina-rs puts the bytes at .local/bin/lucina-rs and restarts lucina-rs.service'; else fail 'receive: install lucina-rs puts the bytes at .local/bin/lucina-rs and restarts lucina-rs.service'; fi
check 'receive: a name other than diagnostics is not probed (nothing of it serves /health)' [ ! -e "$log.curl" ]
for n in $allow_names; do
    recv "install $n $sha64 $c40" "$scratch/a64.bin"
    if [ "$rc" -eq 0 ] && [ -x "$r/home/.local/bin/$n" ]; then ok "receive: $n is on the allowlist and installs"; else fail "receive: $n is on the allowlist and installs"; fi
done
# lucimail is the allowlisted name that is NOT a service: it installs to the account's own bin directory, keeps its .prev
# and its .deployed record like every other name, and touches no unit at all (no restart, so a locked vault cannot fail it).
printf 'old-lucimail' > "$r/home/.local/bin/lucimail"
recv "install lucimail $sha64 $c40" "$scratch/a64.bin"
if [ "$rc" -eq 0 ] && cmp -s "$r/home/.local/bin/lucimail" "$scratch/a64.bin" && [ ! -e "$log.systemctl" ] && [ ! -e "$log.curl" ]; then
    ok 'receive: install lucimail writes .local/bin/lucimail and never calls systemctl (a CLI, there is no lucimail.service)'
else
    fail 'receive: install lucimail writes .local/bin/lucimail and never calls systemctl (a CLI, there is no lucimail.service)'
fi
check 'receive: lucimail keeps the previous one as .prev like every other name' [ "$(cat "$r/home/.local/bin/lucimail.prev")" = 'old-lucimail' ]
check 'receive: lucimail records the sha256 and the commit next to the binary' sh -c "grep -q '$sha64' '$r/home/.local/bin/lucimail.deployed' && grep -q '$c40' '$r/home/.local/bin/lucimail.deployed'"
check 'receive: it says out loud that lucimail has no unit to restart' has 'no unit' "$scratch/recv.out"
check 'receive: the restart skip is keyed on the one name, lucimail' sh -c "grep -qF 'if [ \"\$name\" = lucimail ]; then' '$here/tetris-receive'"
# secretary-server IS a service: the name joins the allowlist as a unit of the same name, so its push restarts it.
recv "install secretary-server $sha64 $c40" "$scratch/a64.bin"
if [ "$rc" -eq 0 ] && [ "$(cat "$log.systemctl")" = "--user restart secretary-server.service
--user is-active secretary-server.service" ]; then ok 'receive: install secretary-server restarts and checks secretary-server.service'; else fail 'receive: install secretary-server restarts and checks secretary-server.service'; fi
allow=$(grep -m1 'name=\$2' "$here/tetris-receive" | sed 's/).*//' | tr '|' '\n' | sed 's/^[[:space:]]*//; s/[[:space:]]*$//' | grep -v '^$' | sort | tr '\n' ' ')
want=$(for n in $allow_names; do printf '%s\n' "$n"; done | sort | tr '\n' ' ')
check 'receive: the allowlist is exactly the nine tetris units plus lucimail' [ "$allow" = "$want" ]
check 'receive: nothing outside the ten is installable (no login account, no other host)' sh -c "! grep -m1 'name=\\\$2' '$here/tetris-receive' | grep -qE '(surya|fwd|root|sbin|/bin)'"
check 'lucimail is a receiver name only: no targets.tsv row, no pipeline recipe (it is pushed by hand)' sh -c "! grep -q 'lucimail' '$tsv' && ! grep -q 'lucimail' '$pipeline'"
recv "$ok_cmd" "$scratch/a64.bin" FAKE_ACTIVE_RC=3
if [ "$rc" -ne 0 ] && has 'not active' "$scratch/recv.out"; then ok 'receive: a unit that is not active afterwards fails the push, saying so'; else fail 'receive: a unit that is not active afterwards fails the push, saying so'; fi
recv "$ok_cmd" "$scratch/a64.bin" FAKE_CURL_RC=7
if [ "$rc" -ne 0 ] && has 'health' "$scratch/recv.out" && hasnt 'tetris-receive: installed' "$scratch/recv.out"; then ok 'receive: a failing /health probe fails the push, saying so, and the success line is never printed'; else fail 'receive: a failing /health probe fails the push, saying so, and the success line is never printed'; fi
recv "$ok_cmd" "$scratch/a64.bin" FAKE_RESTART_RC=1
if [ "$rc" -ne 0 ] && has 'did not start' "$scratch/recv.out" && hasnt 'tetris-receive: installed' "$scratch/recv.out"; then ok 'receive: a unit that will not restart (locked storage) fails the push and the success line is never printed'; else fail 'receive: a unit that will not restart (locked storage) fails the push and the success line is never printed'; fi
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
# shell metacharacters, unknown names, wrong arity, wrong hash and commit shapes: all refused before a byte is read.
for cmd in "install other-binary $sha64 $c40" "install ../lucina-diagnostics $sha64 $c40" "install /home/lucina-svc/.local/bin/x $sha64 $c40" \
    "install lucina-diagnostics $sha64 $c40; id" 'install lucina-diagnostics x; rm -rf / # 1111111111111111111111111111111111111111' \
    "install lucina-diagnostics $sha64 $c40 && id" 'install lucina-diagnostics $(id) 1111111111111111111111111111111111111111' \
    'install lucina-diagnostics `id` 1111111111111111111111111111111111111111' "install lucina-diagnostics $sha64 $c40|" \
    'install LUCINA-RS x 1111111111111111111111111111111111111111' "install lucina-diagnostics $sha64 $c40 extra" "install lucina-diagnostics '$sha64" \
    'install' 'install lucina-diagnostics' "install lucina-diagnostics $sha64" "install lucina-diagnostics $sha64 ${c40}1" \
    "install lucina-diagnostics ${sha64}0 $c40" "install lucina-diagnostics $(printf '%s' "$sha64" | tr a-f A-F) $c40" \
    "install lucina-diagnostics $(printf '%s' "$sha64" | tr -d 0 | sed 's/$/0/' | cut -c1-64) $c40" \
    "restart lucina-diagnostics $sha64 $c40" 'bash' '-bash' 'id' '' 'install lucina server' 'install lucina-rs; echo x 1111111111111111111111111111111111111111 1111111111111111111111111111111111111111'; do
    rm -f "$r/home/.local/bin/other-binary"
    recv "$cmd" "$scratch/a64.bin"
    if [ "$rc" -ne 0 ] && has 'refused' "$scratch/recv.out" && [ ! -e "$log.systemctl" ] && [ ! -e "$r/home/.local/bin/other-binary" ] && [ ! -e "$r/home/.local/bin/lucina-diagnostics.new" ]; then
        ok "receive: refuses '$cmd'"
    else
        fail "receive: refuses '$cmd'"
    fi
done
check 'receive: reading stdin has a time limit' has 'timeout [0-9]* head' "$here/tetris-receive"
check 'receive: the stream is capped, so it cannot fill the phone' sh -c "grep -q 'head -c 134217729' '$here/tetris-receive' && grep -q 'size \$size\|-le 134217728' '$here/tetris-receive'"
check 'receive: it says how much free space it needs' sh -c "grep -q 'free space' '$here/tetris-receive' && grep -q '294912' '$here/tetris-receive'"
strip "$here/tetris-receive" "$scratch/recvcode"
# Everything it writes is named through $HOME (bindir, new); the only absolute paths in its code are the systemctl it runs and /dev/null.
wpath=$( { grep -nE '(^|[[:space:]])(rm|mv|cp|chmod|install)[[:space:]]' "$scratch/recvcode"; grep -n '>[[:space:]]*/' "$scratch/recvcode"; } | grep -E '/[a-z]' | grep -v -e '/dev/null' -e '/usr/bin/systemctl' || true)
check 'receive: no writing command or redirection names an absolute path: the files it touches are all under the account home' [ -z "$wpath" ]
check 'receive: the binary, the temp file and the record are named from $HOME, which is the account it runs as' sh -c "grep -q 'bindir=\${HOME:?}/.local/bin' '$here/tetris-receive' && grep -q 'new=\$bindir/\$name.new' '$here/tetris-receive' && grep -q '\"\\\$bindir/\\\$name.deployed\"' '$here/tetris-receive'"
check 'receive: the temp file is removed if it fails halfway, and the trap is cleared once the file is moved' sh -c "grep -q 'trap .rm -f \"\$new\". EXIT' '$here/tetris-receive' && grep -q '^trap - EXIT' '$here/tetris-receive'"
check 'receive: nothing about it needs a key, a passphrase or a shell' sh -c "! grep -qE 'ssh-keygen|passphrase|/bin/bash|bash -c|sh -c' '$here/tetris-receive'"
check 'receive: it runs with umask 077 and refuses a missing bin dir' sh -c "grep -q '^umask 077' '$here/tetris-receive' && grep -q 'does not exist' '$here/tetris-receive'"
HOME="$r/nohome" SSH_ORIGINAL_COMMAND="$ok_cmd" sh "$r/tetris-receive" < "$scratch/a64.bin" > "$scratch/nohome.out" 2>&1 || true
check 'receive: with no bin dir it refuses and installs nothing' has 'does not exist' "$scratch/nohome.out"
# Space below the requirement: the same stub PATH, but df says the phone is nearly full.
mkfake "$r/bin" df 'printf "Filesystem     1024-blocks    Used Available Capacity Mounted on\n/dev/sdc82        90000000 89900000    100000      99% /tmp\n"'
cp "$r/home/.local/bin/lucina-diagnostics" "$scratch/before"
recv "$ok_cmd" "$scratch/a64.bin"
if [ "$rc" -ne 0 ] && has 'free space' "$scratch/recv.out" && cmp -s "$scratch/before" "$r/home/.local/bin/lucina-diagnostics"; then ok 'receive: 288 MiB of free space are required, and below it nothing changes'; else fail 'receive: 288 MiB of free space are required, and below it nothing changes'; fi
mkfake "$r/bin" df 'printf "Filesystem     1024-blocks    Used Available Capacity Mounted on\n/dev/sdc82        90000000 1000000  80000000       2% /tmp\n"'

# -- tetris-unlock / tetris-lock (fake cryptsetup, mount, umount, runuser, verify) ------------------------------
v=$scratch/vlt
mkdir -p "$v/sbin" "$v/bin"
cp "$here/vault/tetris-unlock" "$here/vault/tetris-lock" "$v/sbin/"
mkfake "$v/sbin" tetris-verify 'echo verify >> "$LOG.calls"; exit "${FAKE_VERIFY_RC:-0}"'
mkfake "$v/bin" id 'case "${1:-}" in
    "") echo 0 ;;
    -u) if [ $# -eq 1 ]; then echo 0; else echo "${FAKE_UID:-999}"; fi ;;
    -nG) echo "${FAKE_GROUPS:-lucina-svc}" ;;
    *) echo 0 ;;
esac'
mkfake "$v/bin" mountpoint 'exit "${FAKE_MOUNTED:-1}"'   # exit 0 means it IS a mountpoint: FAKE_MOUNTED=0 is mounted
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
called() { grep -q -e "$1" "$log.calls" 2> /dev/null; }
sbin tetris-unlock FAKE_MOUNTED=1 FAKE_OPEN=1 FAKE_MOUNT_RC=1
if [ "$rc" -ne 0 ] && called 'cryptsetup open' && called 'cryptsetup close'; then ok 'unlock: a mount that fails closes the container this call opened'; else fail 'unlock: a mount that fails closes the container this call opened'; fi
sbin tetris-unlock FAKE_MOUNTED=1 FAKE_OPEN=0 FAKE_MOUNT_RC=1
if [ "$rc" -ne 0 ] && ! called 'cryptsetup open' && ! called 'cryptsetup close'; then ok 'unlock: a container opened by another unlock is not closed'; else fail 'unlock: a container opened by another unlock is not closed'; fi
sbin tetris-unlock FAKE_MOUNTED=1 FAKE_OPEN=1
if [ "$rc" -eq 0 ] && [ "$(grep -n -e '^verify' -e 'start' "$log.calls" | cut -d: -f2 | head -n 1)" = verify ] && called 'runuser.*start tetris-vault.target'; then ok 'unlock: verify runs before the services start'; else fail 'unlock: verify runs before the services start'; fi
sbin tetris-unlock FAKE_MOUNTED=1 FAKE_OPEN=1 FAKE_VERIFY_RC=1
if [ "$rc" -ne 0 ] && ! called 'start tetris-vault.target' && has 'NOT started' "$scratch/vault.out"; then ok 'unlock: a failed verify starts nothing and says so'; else fail 'unlock: a failed verify starts nothing and says so'; fi
sbin tetris-unlock FAKE_MOUNTED=1 FAKE_OPEN=1
if [ "$rc" -eq 0 ] && called 'runuser.*start tetris-vault.target' && has 'unlocked, services started' "$scratch/vault.out"; then ok 'unlock: a clean unlock opens, mounts, verifies, starts the target and says so'; else fail 'unlock: a clean unlock opens, mounts, verifies, starts the target and says so'; fi
check 'unlock: the state file it removes is the locked notice, in run dir, never on disk' sh -c "grep -q 'rm -f \"/run/user/\$uid/tetris-vault.state\"' '$here/vault/tetris-unlock' && ! grep -q 'rm -f.*srv' '$here/vault/tetris-unlock'"
check 'unlock: no key file, no passphrase in an argument or a pipe, nothing but cryptsetup asking' sh -c "! grep -qE -- '--passphrase|--key-file|--key-slot' '$v/sbin/tetris-unlock' && ! grep -qE 'cryptsetup[^|]*<|<<' '$v/sbin/tetris-unlock'"
sbin tetris-lock FAKE_MOUNTED=0 FAKE_OPEN=0 FAKE_UMOUNT_RC=32
if [ "$rc" -ne 0 ] && has 'STILL OPEN' "$scratch/vault.out" && hasnt 'tetris-lock: locked' "$scratch/vault.out" && ! called 'cryptsetup close'; then ok 'lock: a busy umount says the vault is STILL OPEN and never claims locked'; else fail 'lock: a busy umount says the vault is STILL OPEN and never claims locked'; fi
sbin tetris-lock FAKE_MOUNTED=0 FAKE_OPEN=0
if [ "$rc" -eq 0 ] && called 'umount' && called 'cryptsetup close' && has 'tetris-lock: locked' "$scratch/vault.out"; then ok 'lock: a clean lock stops, unmounts, closes and says locked'; else fail 'lock: a clean lock stops, unmounts, closes and says locked'; fi
check 'lock: the services stop before the unmount and the unmount before the close' sh -c "r=\$(grep -n 'stop tetris-vault.target' '$log.calls' | cut -d: -f1); u=\$(grep -n '^umount' '$log.calls' | cut -d: -f1); c=\$(grep -n 'cryptsetup close' '$log.calls' | cut -d: -f1); [ -n \"\$r\" ] && [ -n \"\$u\" ] && [ -n \"\$c\" ] && [ \"\$r\" -lt \"\$u\" ] && [ \"\$u\" -lt \"\$c\" ]"
sbin tetris-lock FAKE_MOUNTED=0 FAKE_OPEN=0 FAKE_STOP_RC=1
if [ "$rc" -ne 0 ] && ! called 'umount' && has 'STILL OPEN' "$scratch/vault.out"; then ok 'lock: services that did not stop leave the mount alone and say so'; else fail 'lock: services that did not stop leave the mount alone and say so'; fi
sbin tetris-lock FAKE_MOUNTED=0 FAKE_OPEN=0 FAKE_CLOSE_RC=5
if [ "$rc" -ne 0 ] && hasnt 'tetris-lock: locked' "$scratch/vault.out"; then ok 'lock: a container that will not close is reported, not called locked'; else fail 'lock: a container that will not close is reported, not called locked'; fi
sbin tetris-lock FAKE_MOUNTED=1 FAKE_OPEN=1
if [ "$rc" -eq 0 ] && ! called 'cryptsetup close' && ! called 'umount'; then ok 'lock: nothing is closed or unmounted that was not open or mounted'; else fail 'lock: nothing is closed or unmounted that was not open or mounted'; fi

# -- tetris-verify: the plaintext guarantee as checks (paths redirected into scratch, every command stubbed) -----
w=$scratch/verify
V=$w/v
mkdir -p "$w/bin" "$V/vault-lib" "$V/mnt" "$V/home/lucina-svc/.config/systemd/user"
for d in $vault_dirs; do mkdir -p "$V/mnt/$d"; done
printf 'x' > "$V/vault-lib/vault.img"
printf '/dev/mapper/tetris-vault /srv/tetris ext4 noauto,nofail,nodev,nosuid,noexec 0 0\n' > "$V/fstab"
cp "$here/vault/tetris-vault.target" "$here/vault/tetris-vault-locked.service" "$V/home/lucina-svc/.config/systemd/user/"
sed -e "s#/var/lib/tetris-vault#$V/vault-lib#g" -e "s#^MNT=/srv/tetris#MNT=$V/mnt#" -e "s#/etc/fstab#$V/fstab#g" "$here/vault/tetris-verify" > "$w/tetris-verify"
check 'verify: the copy redirected the three host paths it reads' sh -c "has_copy=\$(grep -c -e \"MNT=$V/mnt\" -e \"$V/vault-lib\" -e \"$V/fstab\" '$w/tetris-verify'); [ \"\$has_copy\" -ge 3 ] && ! grep -q -e '^MNT=/srv/tetris' -e '/var/lib/tetris-vault' -e '/etc/fstab' '$w/tetris-verify'"
check 'verify: it is the script itself: every line the copy changed is a line that names one of those paths' sh -c "! diff '$here/vault/tetris-verify' '$w/tetris-verify' | grep '^[<>]' | grep -v -e '$V' -e '/var/lib/tetris-vault' -e '/srv/tetris' -e '/etc/fstab' | grep -q ."
check 'verify: no runuser query swallows its error, so an unreachable manager cannot read as an empty answer' sh -c "grep -q 'userctl() { runuser' '$here/vault/tetris-verify' && ! grep -E 'userctl|runuser' '$scratch/tetris-verify' | grep -qE '(2> /dev/null|\|\| true)'"
mkfake "$w/bin" id 'case "${1:-}" in
    "") echo 0 ;;
    -u) if [ $# -eq 1 ]; then echo "${FAKE_ROOT_UID:-0}"; else echo "${FAKE_UID:-999}"; fi ;;
    -nG) echo "${FAKE_GROUPS:-lucina-svc}" ;;
    *) echo 0 ;;
esac'
mkfake "$w/bin" getent 'printf "lucina-svc:x:%s:%s::%s:/bin/sh\n" "${FAKE_UID:-999}" "${FAKE_UID:-999}" "${FAKE_HOME:-$V/home/lucina-svc}"'
mkfake "$w/bin" swapon 'printf "%s" "${FAKE_SWAP:-}"'
mkfake "$w/bin" findmnt 'case "$*" in
    *SOURCE*) printf "%s\n" "${FAKE_SRC:-/dev/mapper/tetris-vault}" ;;
    *) printf "%s\n" "${FAKE_OPTS:-rw,nosuid,nodev,noexec,relatime}" ;;
esac'
mkfake "$w/bin" mountpoint 'exit "${FAKE_MOUNTED:-0}"'
mkfake "$w/bin" lsattr 'printf "%s  %s\n" "${FAKE_FLAGS:--i-------------}" "$V/mnt"'
mkfake "$w/bin" cryptsetup 'case "$1" in
    status) printf "%s\n" "${FAKE_STATUS_OUT:-        type:           LUKS2}"; exit "${FAKE_STATUS:-0}" ;;
    *) exit 0 ;;
esac'
mkfake "$w/bin" systemd-analyze 'printf "[Journal]\n%s\n" "${FAKE_JOURNAL:-Storage=volatile}"'
mkfake "$w/bin" runuser 'case "$*" in
    *default.target*) printf "%s\n" "${FAKE_DEFAULT:-tetris-vault-locked.service}" ;;
    *list-dependencies*) printf "%s\n" "${FAKE_UNITS:-a.service b.service}" ;;
    *ProtectSystem*) printf "%s\n" "${FAKE_PROTECT:-strict}"; exit "${FAKE_SHOW_RC:-0}" ;;
    *ReadWritePaths*) printf "%s\n" "${FAKE_RWP:-$V/mnt}"; exit "${FAKE_RWP_RC:-0}" ;;
esac
exit "${FAKE_RUNUSER_RC:-0}"'
# perm() reads stat; the fake answers from a table, so a wrong mode or owner is a case like any other.
mkfake "$w/bin" stat 'p=$3
v=$(sed -n "s#^$p ##p" "$PF" | head -n 1)
[ -n "$v" ] || { echo "stat: cannot stat $p: No such file or directory" >&2; exit 1; }
[ "$v" = MISSING ] && { echo "stat: cannot stat $p: No such file or directory" >&2; exit 1; }
printf "%s\n" "$v"'
PF=$scratch/perms
permrow() { printf '%s %s\n' "$1" "$2" >> "$PF"; }
vgood() { # a vault exactly as tetris-create leaves it, mounted
    : > "$PF"
    permrow "$V/vault-lib" '700 root:root'
    permrow "$V/vault-lib/vault.img" '600 root:root'
    for d in $vault_dirs; do permrow "$V/mnt/$d" '700 lucina-svc:lucina-svc'; done
    permrow "$V/home/lucina-svc/.local/bin" '755 lucina-svc:lucina-svc'
    permrow "$V/home/lucina-svc/.config/systemd/user" '755 lucina-svc:lucina-svc'
    mkdir -p "$V/home/lucina-svc/.local/bin"
    rm -f "$V/home/lucina-svc/.ssh/authorized_keys"
    mkdir -p "$V/mnt"; rm -f "$V/mnt/empty-marker"; touch "$V/mnt/.keep"
    rm -f "$log".*
}
vrun() { # vrun [VAR=value ...]: the copy, against the fixtures exactly as they are now
    rc=0
    env PF="$PF" V="$V" PATH="$w/bin:$PATH" "$@" sh "$w/tetris-verify" > "$scratch/verify.out" 2>&1 || rc=$?
}
verify() { # verify [VAR=value ...]: a vault exactly as tetris-create left it, mounted
    vgood
    vrun "$@"
}
verify
check 'verify: all good passes' [ "$rc" -eq 0 ]
check 'verify: it checks the seven vault directories and reports both user units' sh -c "for d in $vault_dirs; do grep -q \"/mnt/\$d is 700, owned lucina-svc\" '$scratch/verify.out' || exit 1; done; for u in tetris-vault.target tetris-vault-locked.service; do grep -q \"\$u is installed\" '$scratch/verify.out' || exit 1; done; true"
verify FAKE_STATUS=4
if [ "$rc" -ne 0 ] && grep -qi 'not open' "$scratch/verify.out"; then ok 'verify: a mapper that is not open fails'; else fail 'verify: a mapper that is not open fails'; fi
verify FAKE_STATUS_OUT='        type:           LUKS1'
if [ "$rc" -ne 0 ] && grep -q 'LUKS1' "$scratch/verify.out"; then ok 'verify: a container that is not LUKS2 fails, naming the type (cryptsetup prints it indented, after a tab or spaces)'; else fail 'verify: a container that is not LUKS2 fails, naming the type (cryptsetup prints it indented, after a tab or spaces)'; fi
verify FAKE_SRC=/dev/mmcblk0p9
check 'verify: /srv/tetris not on the mapper fails' [ "$rc" -ne 0 ]
verify FAKE_OPTS='rw,relatime'
if [ "$rc" -ne 0 ] && grep -q 'nodev' "$scratch/verify.out"; then ok 'verify: mount options without nodev/nosuid/noexec fail and name the missing one'; else fail 'verify: mount options without nodev/nosuid/noexec fail and name the missing one'; fi
verify FAKE_OPTS='rw,nosuid,nodev'
check 'verify: a mount without noexec fails' [ "$rc" -ne 0 ]
sed -e 's#^/dev/mapper/tetris-vault /srv/tetris ext4 noauto,nofail,nodev,nosuid,noexec 0 0#/dev/mapper/tetris-vault /srv/tetris ext4 defaults,nofail 0 0#' "$V/fstab" > "$V/fstab.bak" && cp "$V/fstab.bak" "$V/fstab"
verify
if [ "$rc" -ne 0 ] && grep -qi 'noauto' "$scratch/verify.out"; then ok 'verify: an fstab line without noauto fails (the options are one comma-separated field, never a word)'; else fail 'verify: an fstab line without noauto fails (the options are one comma-separated field, never a word)'; fi
cp "$V/fstab.bak" "$V/fstab"
: > "$V/fstab"
verify
if [ "$rc" -ne 0 ] && grep -qi 'fstab' "$scratch/verify.out"; then ok 'verify: no fstab line at all fails'; else fail 'verify: no fstab line at all fails'; fi
printf '/dev/mapper/tetris-vault /srv/tetris ext4 noauto,nofail,nodev,nosuid,noexec 0 0\n' > "$V/fstab"
# modes and owners, read through the stubbed stat: a vault whose permissions drifted fails, naming what it found
: > "$PF"
permrow "$V/vault-lib" '707 root:root'
permrow "$V/vault-lib/vault.img" '644 root:root'
for d in $vault_dirs; do permrow "$V/mnt/$d" '700 lucina-svc:lucina-svc'; done
permrow "$V/home/lucina-svc/.local/bin" '755 lucina-svc:lucina-svc'
permrow "$V/home/lucina-svc/.config/systemd/user" '755 lucina-svc:lucina-svc'
vrun
if [ "$rc" -ne 0 ] && grep -q 'vault-lib is .707' "$scratch/verify.out" && grep -q 'vault.img is .644' "$scratch/verify.out"; then ok 'verify: a loose mode on the vault directory or the image fails, naming the mode it found'; else fail 'verify: a loose mode on the vault directory or the image fails, naming the mode it found'; fi
: > "$PF"
permrow "$V/vault-lib" '700 root:root'
permrow "$V/vault-lib/vault.img" '600 root:root'
for d in $vault_dirs; do permrow "$V/mnt/$d" '700 nobody:nogroup'; done
permrow "$V/home/lucina-svc/.local/bin" '755 lucina-svc:lucina-svc'
permrow "$V/home/lucina-svc/.config/systemd/user" '755 lucina-svc:lucina-svc'
vrun
if [ "$rc" -ne 0 ] && grep -q 'want 700 owned by lucina-svc' "$scratch/verify.out"; then ok 'verify: a vault directory owned by someone else fails'; else fail 'verify: a vault directory owned by someone else fails'; fi
# The mail directory is one of the seven, and a drift of its own fails it by name: LuciMail's OAuth tokens live there.
vgood
{ grep -v "^$V/mnt/mail " "$PF"; printf '%s %s\n' "$V/mnt/mail" '707 nobody:nogroup'; } > "$PF.new" && mv "$PF.new" "$PF"
vrun
if [ "$rc" -ne 0 ] && grep -q '/mnt/mail is .707' "$scratch/verify.out"; then ok 'verify: a mail directory that drifted from 0700 lucina-svc fails, naming it'; else fail 'verify: a mail directory that drifted from 0700 lucina-svc fails, naming it'; fi
verify FAKE_SWAP='/dev/mmcblk0p9 partition 1G'
if [ "$rc" -ne 0 ] && grep -qi swap "$scratch/verify.out"; then ok 'verify: a swap on disk fails'; else fail 'verify: a swap on disk fails'; fi
verify FAKE_SWAP='/dev/zram0 partition 1G'
check 'verify: zram swap passes (it lives in memory)' [ "$rc" -eq 0 ]
verify FAKE_JOURNAL=Storage=persistent
if [ "$rc" -ne 0 ] && grep -qi journal "$scratch/verify.out"; then ok 'verify: a persistent journal fails'; else fail 'verify: a persistent journal fails'; fi
verify FAKE_PROTECT=no
if [ "$rc" -ne 0 ] && has 'ProtectSystem' "$scratch/verify.out"; then ok 'verify: a unit without ProtectSystem=strict fails'; else fail 'verify: a unit without ProtectSystem=strict fails'; fi
verify FAKE_RWP="$V/mnt /var/lib/other"
if [ "$rc" -ne 0 ] && has 'ReadWritePaths' "$scratch/verify.out"; then ok 'verify: a writable path outside the vault fails'; else fail 'verify: a writable path outside the vault fails'; fi
verify FAKE_DEFAULT='tetris-vault-locked.service a.service'
if [ "$rc" -ne 0 ] && grep -q 'default.target' "$scratch/verify.out"; then ok 'verify: a service enabled into default.target fails'; else fail 'verify: a service enabled into default.target fails'; fi
verify FAKE_DEFAULT=
check 'verify: nothing in default.target passes (the locked notice is optional)' [ "$rc" -eq 0 ]
verify FAKE_RUNUSER_RC=1
if [ "$rc" -ne 0 ] && [ "$(grep -c 'cannot reach' "$scratch/verify.out")" -eq 2 ] && ! has 'no service starts from default.target' "$scratch/verify.out" && ! has 'no service is under tetris-vault.target' "$scratch/verify.out"; then ok 'verify: a user manager that cannot be reached fails, twice over, and prints neither empty-list ok'; else fail 'verify: a user manager that cannot be reached fails, twice over, and prints neither empty-list ok'; fi
verify FAKE_SHOW_RC=1
if [ "$rc" -ne 0 ] && has 'sandbox is unknown' "$scratch/verify.out" && ! has 'has ProtectSystem=strict' "$scratch/verify.out" && ! has 'want strict: install' "$scratch/verify.out"; then ok 'verify: a unit whose ProtectSystem cannot be read fails as an unreachable manager, not as advice to install a drop-in'; else fail 'verify: a unit whose ProtectSystem cannot be read fails as an unreachable manager, not as advice to install a drop-in'; fi
verify FAKE_RWP_RC=1
if [ "$rc" -ne 0 ] && has 'writable paths are unknown' "$scratch/verify.out" && has 'a.service has ProtectSystem=strict' "$scratch/verify.out"; then ok 'verify: a unit whose ReadWritePaths cannot be read fails too, after its ProtectSystem passed'; else fail 'verify: a unit whose ReadWritePaths cannot be read fails too, after its ProtectSystem passed'; fi
verify FAKE_GROUPS='lucina-svc sudo'
if [ "$rc" -ne 0 ] && grep -q 'sudo group\|is in the sudo group' "$scratch/verify.out"; then ok 'verify: a service account in sudo fails'; else fail 'verify: a service account in sudo fails'; fi
verify FAKE_UID=1000
if [ "$rc" -ne 0 ] && grep -q 'login account' "$scratch/verify.out"; then ok 'verify: a service account with a login uid fails'; else fail 'verify: a service account with a login uid fails'; fi
verify FAKE_HOME="$V/home/other"
if [ "$rc" -ne 0 ] && grep -q 'is not in' "$scratch/verify.out"; then ok 'verify: an account whose home is not where its units are fails'; else fail 'verify: an account whose home is not where its units are fails'; fi
# mounted but empty is not the vault (a mount of the wrong device would otherwise pass for an open vault), and locked it
# wants the mount point immutable and empty underneath. vgood() fills the directory, so these cases use vrun directly.
mv "$V/mnt" "$V/mnt.full" && mkdir -p "$V/mnt"
vrun FAKE_MOUNTED=0
if [ "$rc" -ne 0 ] && grep -qi 'mounted but empty' "$scratch/verify.out"; then ok 'verify: a mount point that holds nothing fails: this is not the vault tetris-create made'; else fail 'verify: a mount point that holds nothing fails: this is not the vault tetris-create made'; fi
vrun FAKE_MOUNTED=1 FAKE_FLAGS='-----i-----------'
if [ "$rc" -eq 0 ] && grep -q 'immutable underneath' "$scratch/verify.out" && grep -q 'empty while locked' "$scratch/verify.out" && grep -q 'checked when the vault is mounted' "$scratch/verify.out"; then ok 'verify: locked, immutable and empty underneath passes, and says the mounted checks were skipped'; else fail 'verify: locked, immutable and empty underneath passes, and says the mounted checks were skipped'; fi
vrun FAKE_MOUNTED=1 FAKE_FLAGS='-------------'
if [ "$rc" -ne 0 ] && grep -qi 'not immutable' "$scratch/verify.out"; then ok 'verify: a mount point that is not immutable while locked fails and says chattr +i'; else fail 'verify: a mount point that is not immutable while locked fails and says chattr +i'; fi
printf 'plain' > "$V/mnt/left-behind"
vrun FAKE_MOUNTED=1 FAKE_FLAGS='-----i-----------'
if [ "$rc" -ne 0 ] && grep -qi 'while the vault is locked' "$scratch/verify.out"; then ok 'verify: anything sitting under the mount point while locked fails'; else fail 'verify: anything sitting under the mount point while locked fails'; fi
rm -f "$V/mnt/left-behind" && rmdir "$V/mnt" && mv "$V/mnt.full" "$V/mnt"
verify FAKE_ROOT_UID=1000
if [ "$rc" -ne 0 ] && has 'run it with sudo' "$scratch/verify.out" && [ "$(grep -c 'ok:' "$scratch/verify.out")" -eq 0 ]; then ok 'verify: without root it says to use sudo and checks nothing at all'; else fail 'verify: without root it says to use sudo and checks nothing at all'; fi

# -- tetris-create: once only, never over an existing vault, never over someone else.s account -------------------
c=$scratch/create
mkdir -p "$c/bin"
mkfake "$c/bin" id 'case "$*" in
    -u) echo 0 ;;
    "lucina-svc") exit "${FAKE_EXISTS:-1}" ;;
    "-u lucina-svc") echo "${FAKE_UID:-500}" ;;
    "-nG lucina-svc") echo "${FAKE_GROUPS:-lucina-svc}" ;;
    *) echo 1 ;;
esac'
mkfake "$c/bin" getent 'echo "lucina-svc:x:${FAKE_UID:-500}:${FAKE_UID:-500}::${FAKE_HOME:-/home/lucina-svc}:${FAKE_SHELL:-/bin/sh}"'
mkfake "$c/bin" cryptsetup '[ "$1" = status ] || echo "cryptsetup $*" >> "$LOG.mut"; exit "${FAKE_STATUS:-1}"'
mkfake "$c/bin" mountpoint 'exit "${FAKE_MOUNTED:-1}"'
for need in useradd usermod passwd fallocate chattr loginctl runuser mkfs.ext4 mount umount install shred; do
    mkfake "$c/bin" "$need" 'echo "$0 $*" >> "$LOG.mut"'
done
printf '#!/bin/sh\necho "install $*" >> "$LOG.mut"\nfor a in "$@"; do last=$a; done\ncase $last in "$LOG_DIR"/*|"$SCRATCH"/*) exit 0;; *) echo "install outside scratch: $*" >> "$LOG.mut"; exit 1;; esac\n' > "$c/bin/install"
chmod +x "$c/bin/install"
creat() { # creat VAR=value ...: one assignment per argument
    rm -f "$log".*
    rc=0
    env LOG="$log" LOG_DIR="$scratch" SCRATCH="$scratch" FAKE_EXISTS=0 PATH="$c/bin:$PATH" "$@" sh "$here/vault/tetris-create" > "$scratch/create.out" 2>&1 < /dev/null || rc=$?
}
for case_ in 'FAKE_UID=1000' 'FAKE_UID=1001' 'FAKE_GROUPS=lucina-svc sudo' 'FAKE_GROUPS=adm' 'FAKE_GROUPS=wheel' 'FAKE_HOME=/home/tetris' 'FAKE_SHELL=/bin/bash' 'FAKE_SHELL=/usr/sbin/nologin'; do
    creat "FAKE_EXISTS=0" "$case_"
    if [ "$rc" -ne 0 ] && grep -q 'lucina-svc' "$scratch/create.out" && grep -qi 'refus' "$scratch/create.out" && [ ! -e "$log.mut" ]; then
        ok "create: refuses an existing lucina-svc that is not its own ($case_), and changes nothing"
    else
        fail "create: refuses an existing lucina-svc that is not its own ($case_), and changes nothing"
    fi
done
# The vault itself: a container that is already open, and a mount point that is already mounted, are both refused
# before a single change.
creat FAKE_STATUS=0 FAKE_MOUNTED=1
if [ "$rc" -ne 0 ] && grep -qi 'refusing' "$scratch/create.out" && [ ! -e "$log.mut" ]; then
    ok 'create: a container that is already open is refused, and nothing is mutated'
else
    fail 'create: a container that is already open is refused, and nothing is mutated'
fi
creat FAKE_STATUS=1 FAKE_MOUNTED=0
if [ "$rc" -ne 0 ] && grep -qi 'refusing' "$scratch/create.out" && [ ! -e "$log.mut" ]; then
    ok 'create: a mount point that is already mounted is refused, and nothing is mutated'
else
    fail 'create: a mount point that is already mounted is refused, and nothing is mutated'
fi
# An existing image is refused too, and that check is the first thing the script reads after the account.
check 'create: an existing vault image is refused before anything is written' has 'already exists, so the vault is already created' "$here/vault/tetris-create"
check 'create: the refusal of an existing image comes before the first fallocate, format or open' sh -c "e=\$(grep -n 'already exists, so the vault is already created' '$here/vault/tetris-create' | cut -d: -f1); f=\$(grep -n 'fallocate -l' '$here/vault/tetris-create' | cut -d: -f1); [ -n \"\$e\" ] && [ -n \"\$f\" ] && [ \"\$e\" -lt \"\$f\" ]"
# A phone without the tools stops at the check that names them, and the check sits before every change.
check 'create: it checks every tool it needs, names them, and does it before the account and the image are made' sh -c "grep -q 'for need in cryptsetup mkfs.ext4 fallocate chattr runuser loginctl' '$here/vault/tetris-create' && grep -q 'is missing (sudo apt install' '$here/vault/tetris-create' && n=\$(grep -n 'for need in cryptsetup' '$here/vault/tetris-create' | cut -d: -f1); m=\$(grep -n 'fallocate -l' '$here/vault/tetris-create' | cut -d: -f1); [ -n \"\$n\" ] && [ -n \"\$m\" ] && [ \"\$n\" -lt \"\$m\" ]"
check 'create: the fstab line it writes mounts noauto, nofail, nodev, nosuid, noexec' has 'noauto,nofail,nodev,nosuid,noexec' "$here/vault/tetris-create"
check 'create: the seven vault directories are 0700 and owned by the service account' has 'install -d -m 0700 -o "$SVC_USER" -g "$SVC_USER" "$MNT/data" "$MNT/mail" "$MNT/broker" "$MNT/etc" "$MNT/forward" "$MNT/cache" "$MNT/tmp"' "$here/vault/tetris-create"
check 'create: /srv/tetris/mail is made inside the vault, for LuciMail on the encrypted storage' sh -c "grep -q '\"\\\$MNT/mail\"' '$here/vault/tetris-create' && grep -qi 'lucimail' '$here/vault/tetris-create'"
check 'create: the mail directory is laid out with the vault, after it is mounted' sh -c 'm=$(grep -n "^mount \"\$MNT\"" '"$here"'/vault/tetris-create | tail -n 1 | cut -d: -f1); d=$(grep -n "\"\$MNT/mail\"" '"$here"'/vault/tetris-create | tail -n 1 | cut -d: -f1); [ -n "$m" ] && [ -n "$d" ] && [ "$m" -lt "$d" ]'
check 'create: the header backup is made before the vault is closed again' sh -c 'b=$(grep -n "luksHeaderBackup" '"$here"'/vault/tetris-create | head -n 1 | cut -d: -f1); u=$(grep -n "^umount\|^cryptsetup close" '"$here"'/vault/tetris-create | tail -n 1 | cut -d: -f1); [ -n "$b" ] && [ -n "$u" ] && [ "$b" -lt "$u" ]'
check 'create: the account is a system uid with /bin/sh and linger, never a login account' sh -c "grep -q 'useradd --system --create-home --home-dir \"\$HOME_DIR\" --shell /bin/sh' '$here/vault/tetris-create' && grep -q 'loginctl enable-linger' '$here/vault/tetris-create' && grep -q 'passwd -l' '$here/vault/tetris-create'"

# -- phone: her Phone on tetris (TM-C024): the Waydroid screen, its spacesd, the rootless installer ----------
ph=$here/phone
strip "$ph/lucina-android-session.service" "$scratch/phsess"
strip "$ph/lucina-spacesd-android.service" "$scratch/phsd"
check 'phone: the two new scripts parse with sh' sh -c "sh -n '$ph/lucina-android-session-run' && sh -n '$ph/install-user-phone.sh'"
check 'phone: and with bash' sh -c "bash -n '$ph/lucina-android-session-run' && bash -n '$ph/install-user-phone.sh'"
check 'phone: the launcher checks the tools it needs and names them' sh -c "grep -q 'for need in Xvfb cage waydroid xdpyinfo' '$ph/lucina-android-session-run' && grep -q 'missing:' '$ph/lucina-android-session-run'"
check 'phone: nothing runs as root: no sudo, no pkexec, no su, and no bare systemctl (its advice lines excepted)' sh -c "! cat '$ph'/*.sh '$ph'/*-run '$ph'/*.service | grep -vE '^[[:space:]]*#|printf|echo' | grep -qE '(^|[[:space:]])(sudo|pkexec)([[:space:]]|\$)|^[[:space:]]*systemctl ([^-]|\$)|(^|[[:space:]])su[[:space:]]'"
check 'phone: Xvfb is started on :100, 540x1200x24, listening on nothing' sh -c "grep -q ':100' '$ph/lucina-android-session-run' && grep -q '540x1200x24' '$ph/lucina-android-session-run' && grep -q 'Xvfb \"\\\$display\" -screen 0 \"\\\$geometry\" -nolisten tcp' '$ph/lucina-android-session-run'"
check 'phone: readiness is asked of xdpyinfo, never a fixed sleep' sh -c "grep -q 'until xdpyinfo -display \"\\\$display\"' '$ph/lucina-android-session-run' && grep -q 'never answered' '$ph/lucina-android-session-run'"
check 'phone: a child that has exited is known by the state the kernel keeps, since a zombie takes a signal too' sh -c "grep -q '/proc/\\\$1/stat' '$ph/lucina-android-session-run' && grep -q '\"\\\$state\" != Z' '$ph/lucina-android-session-run' && grep -q 'alive \"\\\$xvfb\"' '$ph/lucina-android-session-run' && grep -q '! alive \"\\\$session\"' '$ph/lucina-android-session-run'"
check 'phone: cage is nested on that display, x11 backend, no local devices, drawn in software, and it runs this script as its client' sh -c "grep -q 'WLR_BACKENDS=x11 WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman LIBGL_ALWAYS_SOFTWARE=1 DISPLAY=\"\\\$display\" cage -- \"\\\$0\" --inside-cage' '$ph/lucina-android-session-run'"
check 'phone: the launcher is one file and two runs: the unit starts the display, cage starts the Android half' sh -c "grep -q -e '--inside-cage' '$ph/lucina-android-session-run' && grep -q 'inside_cage' '$ph/lucina-android-session-run' && grep -q 'outside_cage' '$ph/lucina-android-session-run'"
check 'phone: the Android half asks for the socket cage exports before it speaks to Waydroid at all' sh -c 'g=$(awk "/^inside_cage\(\)/{o=1} o && /WAYLAND_DISPLAY:-/{print NR; exit}" '"$ph"'/lucina-android-session-run); w=$(awk "/^inside_cage\(\)/{o=1} o && /waydroid_running/{print NR; exit}" '"$ph"'/lucina-android-session-run); [ -n "$g" ] && [ -n "$w" ] && [ "$g" -lt "$w" ]'
check 'phone: whether a session answers is asked of waydroid status, the one signal that means its ipc is reachable' sh -c "grep -q 'waydroid_running() { waydroid status 2> /dev/null | grep -q' '$ph/lucina-android-session-run'"
check 'phone: a session that was found running is stopped and started again, since its own compositor is long gone' sh -c "grep -q 'waydroid session stop > /dev/null 2>&1 || true' '$ph/lucina-android-session-run' && grep -q 'if waydroid_running; then' '$ph/lucina-android-session-run' && ! grep -q 'the Android session is already running' '$ph/lucina-android-session-run'"
check 'phone: the session is stopped on the way out only when this run was the one that started it' sh -c "grep -q 'we_started_session' '$ph/lucina-android-session-run' && grep -q 'waydroid session stop' '$ph/lucina-android-session-run'"
check 'phone: the session of this run is raised with waydroid session start, and its readiness is asked of waydroid status' sh -c "grep -q 'Session:\[\[:space:\]\]\*RUNNING' '$ph/lucina-android-session-run' && grep -q 'waydroid session start &' '$ph/lucina-android-session-run'"
check 'phone: boot readiness is polled of sys.boot_completed, and the invalid wait-for-BOOT subcommand (waydroid 1.6.3 rejects it) is never used' sh -c "grep -q 'prop get sys.boot_completed' '$ph/lucina-android-session-run' && ! grep -q 'wait-for-BOOT' '$ph/lucina-android-session-run'"
check 'phone: show-full-ui is a one-shot call (never backgrounded), and it is the session that is waited on, so cage and Xvfb stay up for its whole life' sh -c "grep -q 'waydroid show-full-ui || true' '$ph/lucina-android-session-run' && ! grep -q 'show-full-ui &' '$ph/lucina-android-session-run' && grep -q 'wait \"\\\$session\"' '$ph/lucina-android-session-run' && ! grep -q 'wait \"\\\$ui\"' '$ph/lucina-android-session-run'"
check 'phone: every child it starts is killed and reaped on exit, so the lock is never left behind' sh -c "grep -q '^trap cleanup EXIT' '$ph/lucina-android-session-run' && grep -q 'kill -0 \"\$pid\" 2> /dev/null && kill -9' '$ph/lucina-android-session-run' && grep -q 'wait \"\$pid\"' '$ph/lucina-android-session-run'"
check 'phone: a display a live server holds is refused, and a dead one is cleared' sh -c "grep -q 'is held by pid' '$ph/lucina-android-session-run' && grep -q 'rm -f \"\\\$lock\" \"\\\$sock\"' '$ph/lucina-android-session-run'"
check 'phone: the touch helper runs as the account with one capability and no way to gain more' sh -c "u='$ph/lucina-phone-touch@.service'; grep -q '^User=%i$' \"\$u\" && grep -q '^CapabilityBoundingSet=CAP_SYS_PTRACE$' \"\$u\" && grep -q '^NoNewPrivileges=yes$' \"\$u\" && grep -q '^Restart=always$' \"\$u\""
check 'phone: the session unit runs the installed launcher, by %h' has 'ExecStart=%h/.local/libexec/lucina-android-session-run' "$scratch/phsess"
check 'phone: neither user unit names a system unit as a dependency, nor a User= of its own' sh -c "! grep -qE '^(After|Wants|Requires|BindsTo|Upstarts)=.*(waydroid-container|tailscaled|network-online|\.service)' '$scratch/phsess' && ! grep -qE '^(After|Wants|Requires|BindsTo)=.*waydroid-container' '$scratch/phsd' && ! grep -q '^User=' '$scratch/phsess' && ! grep -q '^User=' '$scratch/phsd'"
check 'phone: the session unit restarts on failure and gives its children a stop window' sh -c "grep -q '^Restart=on-failure' '$scratch/phsess' && grep -q '^TimeoutStopSec=' '$scratch/phsess'"
check 'phone: the session unit counts its restarts in [Unit], where a user manager reads them' in_unit_section "$scratch/phsess" Unit '^StartLimitIntervalSec=600$'
check 'phone: and never in [Service], where the very same two keys are only warned away' not_in_unit_section "$scratch/phsess" Service '^StartLimit'
check 'phone: the spacesd unit counts its restarts in [Unit] as well' in_unit_section "$scratch/phsd" Unit '^StartLimitBurst=10$'
check 'phone: and names none of them in [Service]' not_in_unit_section "$scratch/phsd" Service '^StartLimit'
check 'phone: spacesd waits for the session unit and for DISPLAY :100 answering, before it starts' sh -c "grep -q '^Requires=lucina-android-session.service' '$scratch/phsd' && grep -q '^After=lucina-android-session.service' '$scratch/phsd' && grep -q 'ExecStartPre=.*xdpyinfo -display :100' '$scratch/phsd'"
check 'phone: spacesd waits before ExecStart, not after' sh -c 'p=$(grep -n "^ExecStartPre=" '"$scratch"'/phsd | head -n 1 | cut -d: -f1); s=$(grep -n "^ExecStart=" '"$scratch"'/phsd | head -n 1 | cut -d: -f1); [ -n "$p" ] && [ -n "$s" ] && [ "$p" -lt "$s" ]'
check 'phone: spacesd is on the phone loopback :3213, reads :100, and is one binary of its own' sh -c "grep -q '^Environment=CUA_ENV_LISTEN=127[.]0[.]0[.]1:3213$' '$scratch/phsd' && grep -q '^Environment=DISPLAY=:100$' '$scratch/phsd' && grep -q '^ExecStart=/usr/local/bin/cua-spacesd$' '$scratch/phsd'"
check 'phone: spacesd runs with the desktop-only settings (no QUIC, no mesh, no audio, xvfb)' sh -c "for e in 'CUA_ENV_QUIC_PORT=0' 'CUA_X_SERVER=xvfb' 'CUA_AUDIO=false' 'CUA_MESH=off'; do grep -q \"^Environment=\$e\$\" '$scratch/phsd' || exit 1; done"
check 'phone: the credential file the unit names is the one the installer makes' sh -c "grep -q '^Environment=CUA_ENV_TOKEN_FILE=%h/\\.config/lucina-spacesd/android\\.token$' '$scratch/phsd' && grep -q '^cred=\\\$confdir/android\\.token$' '$ph/install-user-phone.sh' && grep -q '^confdir=\\\$home/\\.config/lucina-spacesd$' '$ph/install-user-phone.sh'"
check 'phone: the launcher the unit runs is the one the installer installs' sh -c "grep -q 'install -m 0755 \"\\\$here/lucina-android-session-run\" \"\\\$libexec/lucina-android-session-run\"' '$ph/install-user-phone.sh' && grep -q '^libexec=\\\$home/\\.local/libexec$' '$ph/install-user-phone.sh'"
check 'phone: the installer is idempotent by construction: install -d, install -m, and a credential only when absent' sh -c "grep -q 'install -d -m 0755' '$ph/install-user-phone.sh' && grep -q 'if \[ -s \"\\\$cred\" \]' '$ph/install-user-phone.sh' && grep -q 'chmod 0600 \"\\\$cred\"' '$ph/install-user-phone.sh'"
check 'phone: the credential is 32 bytes read from the urandom pool, umask 077, written once' sh -c "grep -q 'umask 077; od -An -N32 -tx1 /dev/urandom' '$ph/install-user-phone.sh'"
check 'phone: the units go to the account manager and are enabled there, reloaded first' sh -c "grep -q '^systemctl --user daemon-reload$' '$ph/install-user-phone.sh' && grep -q 'systemctl --user enable --now' '$ph/install-user-phone.sh'"
check 'phone: the runbook names the tunnel, both ports and all four lucina-rs names' sh -c "for n in 'lucina-tetris-tunnel.service' '127[.]0[.]0[.]1:32181' '127[.]0[.]0[.]1:32182' 'LUCINA_CUA_WORKSPACE_SPACE=direct:127[.]0[.]0[.]1:32181' 'LUCINA_CUA_ANDROID_SPACE=direct:127[.]0[.]0[.]1:32182' 'LUCINA_CUA_WORKSPACE_SHELL' 'LUCINA_CUA_ANDROID_SHELL' 'tetris-cua-mcp[.]sh' 'tetris-android-cua-mcp[.]sh'; do grep -q \"\$n\" '$ph/README.md' || exit 1; done"
check 'phone: the runbook says the installer needs no root, by name' sh -c "grep -qi 'no sudo' '$ph/README.md' && grep -q 'install-user-phone.sh' '$ph/README.md'"
check 'phone: the desktop half stays as it was: 3211 and 3213 both named, 3213 as the new one' sh -c "grep -q '3211' '$ph/README.md' && grep -q '3213' '$ph/README.md'"
check 'phone: the runbook names the card the owner gets and the route it opens' sh -c "grep -q \"Lucina.s phone\" '$ph/README.md' && grep -q '/phone' '$ph/README.md'"

# -- phone (TM-C025): the phone size has to reach both the X11 window and the Android container ---------------
plr="$ph/lucina-android-session-run"
check 'phone: the window nudge needs xdotool and xwininfo only if present, and they are never required to launch' sh -c "grep -q 'command -v xdotool' '$plr' && grep -q 'command -v xwininfo' '$plr' && ! grep -E 'for need in .*xdotool' '$plr'"
check 'phone: the cursor overlay is named so it can be skipped when the cage window is picked from the children' sh -c "grep -q 'Cua.AgentCursorOverlay' '$plr'"
check 'phone: a name is never what picks the window, since an unnamed child answers empty and is the surface' sh -c "grep -q 'grep -v Cua.AgentCursorOverlay' '$plr' && ! grep -Fq '[ -n \"\$name\" ] || continue' '$plr'"
check 'phone: the picked window is moved to the origin and sized, not merely found' sh -c "grep -q 'windowmove' '$plr' && grep -q 'windowsize' '$plr'"
# What the live restart on tetris showed: DISPLAY went to cage as an inline assignment and nowhere else, so
# the bare `xdotool` inside the nudge asked after a screen this process was never given, and the window stayed
# at wlroots' hardcoded 1024x768. xwininfo names its display with -display; xdotool can only be told in front.
check 'phone: the nudge names the display for xdotool, exactly as it names it for xwininfo' sh -c "grep -qF 'DISPLAY=\"\$display\" xdotool windowmove' '$plr'"
check 'phone: no xdotool call in the launcher is left to guess which screen it is working on' sh -c "! grep -E '(^|[[:space:]])xdotool[[:space:]]' '$plr' | grep -v '^[[:space:]]*#' | grep -v 'command -v xdotool' | grep -vF 'DISPLAY=\"\$display\" xdotool' | grep -q ."
check 'phone: a refused nudge reports what xdotool answered, not only that it was refused' sh -c "grep -q '2>&1); then' '$plr' && grep -qF 'was refused (%s)' '$plr' && grep -qF 'xdotool said nothing' '$plr'"
# The stale-session stop (finding 2), read where it must happen: inside the cage half, after cage is up, before
# this run raises its own session, with the wait for the leftover bounded so it can never hold the screen down.
check 'phone: the cage half stops the leftover session, waits for it to come down and only then starts its own' sh -c 'a=$(awk "/^inside_cage\(\)/{o=1} o && /waydroid session stop/{print NR; exit}" '"$plr"'); b=$(awk "/^inside_cage\(\)/{o=1} o && /until ! waydroid_running/{print NR; exit}" '"$plr"'); c=$(awk "/^inside_cage\(\)/{o=1} o && /still up after/{print NR; exit}" '"$plr"'); d=$(awk "/^inside_cage\(\)/{o=1} o && /waydroid session start &/{print NR; exit}" '"$plr"'); [ -n "$a" ] && [ -n "$b" ] && [ -n "$c" ] && [ -n "$d" ] && [ "$a" -lt "$b" ] && [ "$b" -lt "$c" ] && [ "$c" -lt "$d" ]'
check 'phone: width and height come out of ANDROID_GEOMETRY, never hardcoded a second time' sh -c "grep -q 'width=\${geometry' '$plr' && grep -q 'height=\${geometry' '$plr'"
check 'phone: the container size is aligned through persist.waydroid.<name> for both dimensions, best effort and never fatal' sh -c "grep -q 'align_size_prop' '$plr' && grep -q 'persist.waydroid.' '$plr' && grep -q 'align_size_prop width' '$plr' && grep -q 'align_size_prop height' '$plr' && grep -q '2> /dev/null) || return 0' '$plr' && grep -q '> /dev/null 2>&1 || true' '$plr'"
check 'phone: every resize bail-out returns without failing the launch, so a missing tool or a refused nudge is survivable' sh -c "grep -q 'leaving cage its own window size' '$plr' && grep -q 'leaving it as it came up' '$plr' && grep -qE '^[[:space:]]+return 0$' '$plr'"
check 'phone: the runbook names xdotool and x11-utils, and says nothing is installed as root unless the owner owns the box' sh -c "grep -q 'xdotool' '$ph/README.md' && grep -q 'x11-utils' '$ph/README.md' && grep -q 'NOPASSWD' '$ph/README.md'"
check 'phone: the runbook names the display for xdotool and says a leftover session is stopped, never joined' sh -c "grep -q 'DISPLAY=:100 xdotool windowmove' '$ph/README.md' && grep -q 'stops any session it finds running' '$ph/README.md' && grep -qi 'raises its own' '$ph/README.md'"
cl=$(grep -nF 'cage=$!' "$plr" | head -n 1 | cut -d: -f1)
rl=$(grep -nE '^[[:space:]]*resize_cage_window$' "$plr" | head -n 1 | cut -d: -f1)
wl=$(grep -nF 'wait "$cage"' "$plr" | head -n 1 | cut -d: -f1)
check 'phone: the nudge runs in the display half, right after cage starts and before the parent waits on it' test -n "$cl" -a -n "$rl" -a -n "$wl" -a "$cl" -lt "$rl" -a "$rl" -lt "$wl"

# -- phone: the launcher, run against stubs: order, the display cage gets, and the cleanup under it ------
pl=$scratch/pl
mkdir -p "$pl/bin" "$pl/tmp" "$pl/rt/waydroid"
mkfake "$pl/bin" Xvfb 'echo "Xvfb $*" >> "$LOG.calls"
[ -z "${FAKE_XVFB_DIE:-}" ] || exit 1
printf "%s\n" "$$" > "$LOG.xvfbpid"
printf "%s\n" "$$" > "$ANDROID_TMPDIR/.X100-lock"
printf "%s\n" "$$" > "$ANDROID_TMPDIR/.X100-up"
while :; do sleep 0.2; done'
mkfake "$pl/bin" xdpyinfo 'echo "xdpyinfo $*" >> "$LOG.calls"
[ -e "$ANDROID_TMPDIR/.X100-up" ] || exit 1   # a server that is gone answers nothing'
mkfake "$pl/bin" cage 'echo "cage $DISPLAY $WLR_BACKENDS $WLR_LIBINPUT_NO_DEVICES $WLR_RENDERER $LIBGL_ALWAYS_SOFTWARE $*" >> "$LOG.calls"
[ -z "${FAKE_CAGE_DIE:-}" ] || exit 1
[ "$1" = -- ] || exit 1   # cage takes the client it runs after a bare --
shift
# What cage does for the command it runs: it makes a Wayland socket of its own and names that socket in the
# environment of the child. Nothing may start an Android session before this point.
WAYLAND_DISPLAY=wayland-0
export WAYLAND_DISPLAY
exec "$@"'
mkfake "$pl/bin" waydroid 'echo "waydroid $*" >> "$LOG.calls"
# A property can only be read or written over a live session'"'"'s ipc: none up (no session started here and
# none left over from before), or FAKE_PROP_FAIL, and `prop get`/`prop set` answer with an error, exactly as
# they do on a stopped container. sys.boot_completed is polled during boot, so it stays reachable regardless.
sess_up() { [ -e "$XDG_RUNTIME_DIR/waydroid/session.up" ] || { [ "${FAKE_SESSION:-}" = RUNNING ] && [ ! -e "$XDG_RUNTIME_DIR/waydroid/stopped" ]; }; }
if [ "$1" = status ]; then
    # RUNNING only while a live session process holds it up; a dead pid is a stopped session. FAKE_SESSION is a
    # session this run did not raise (the one a dead compositor left behind): a `session stop` ends it, and so
    # does the UI call, since nothing of this run holds it up. That last escape is also what keeps a launcher
    # that joined such a session from hanging the suite instead of failing a check.
    if [ -e "$XDG_RUNTIME_DIR/waydroid/session.up" ]; then
        sp=$(head -n 1 "$XDG_RUNTIME_DIR/waydroid/session.up" 2> /dev/null | tr -dc "0-9")
        if [ -n "$sp" ] && kill -0 "$sp" 2> /dev/null; then printf "Session:       RUNNING\n"
        else printf "Session:       STOPPED\n"; fi
    elif [ "${FAKE_SESSION:-}" = RUNNING ] && [ ! -e "$XDG_RUNTIME_DIR/waydroid/stopped" ] \
            && [ ! -e "$XDG_RUNTIME_DIR/waydroid/shown" ]; then
        printf "Session:       RUNNING\n"
    else printf "Session:       STOPPED\n"
    fi
elif [ "$1" = session ] && [ "${2:-}" = start ]; then
    # The socket this session would draw on, kept so a test can say which compositor the session was raised on.
    printf "%s\n" "${WAYLAND_DISPLAY:-none}" >> "$LOG.sessionwl"
    [ -n "${FAKE_SESSION_DIE:-}" ] && exit 1
    printf "%s\n" "$$" > "$XDG_RUNTIME_DIR/waydroid/session.up"
    rm -f "$XDG_RUNTIME_DIR/waydroid/stopped"
    # The session stays up for its whole life. It ends shortly after boot here, so a run that (correctly)
    # waits on the session and not on the one-shot show-full-ui still comes down on its own.
    until [ -e "$XDG_RUNTIME_DIR/waydroid/boot.done" ]; do sleep 0.1; done
    sleep 0.3
    exit 0
elif [ "$1" = session ] && [ "${2:-}" = stop ]; then
    rm -f "$XDG_RUNTIME_DIR/waydroid/session.up"
    : > "$XDG_RUNTIME_DIR/waydroid/stopped"
elif [ "$1" = prop ] && [ "${2:-}" = get ] && [ "${3:-}" = sys.boot_completed ]; then
    printf "1\n"
    : > "$XDG_RUNTIME_DIR/waydroid/boot.done"
elif [ "$1" = prop ] && [ "${2:-}" = get ]; then
    [ -n "${FAKE_PROP_FAIL:-}" ] && exit 1
    sess_up || exit 1
    val=$(head -n 1 "$XDG_RUNTIME_DIR/waydroid/prop.$3" 2> /dev/null) || val=""
    printf "%s\n" "$val"
elif [ "$1" = prop ] && [ "${2:-}" = set ]; then
    [ -n "${FAKE_PROP_FAIL:-}" ] && exit 1
    sess_up || exit 1
    printf "%s\n" "${4:-}" > "$XDG_RUNTIME_DIR/waydroid/prop.$3"
elif [ "$1" = show-full-ui ]; then
    : > "$XDG_RUNTIME_DIR/waydroid/shown"
fi
exit 0'
# The two X tools, so the window nudge runs against a known tree instead of the host's X. This is the tree
# tetris showed: the cursor overlay, named, and cage's own surface, which cage never names at all and which
# is the window that has to be found anyway.
mkfake "$pl/bin" xwininfo 'echo "xwininfo $*" >> "$LOG.calls"
printf "%s\n" \
"Root window id: 0x2c" \
"     0x400003 \"Cua.AgentCursorOverlay.default\": ()  540x1200+0+0  +0+0" \
"     0x200004 (has no name): ()  1024x768+0+0  +0+0"'
mkfake "$pl/bin" xdotool 'echo "xdotool DISPLAY=${DISPLAY:-none} $*" >> "$LOG.calls"
if [ "$1" = getwindowname ]; then
    # Named on the overlay, empty on a window that has no name: never an error, so a name cannot be the way
    # to tell the two children apart.
    if [ "$2" = 0x400003 ]; then printf "Cua.AgentCursorOverlay.default\n"; else printf "\n"; fi
    exit 0
fi
# There is no host X behind this stub: a call naming any other screen is refused, exactly as the real xdotool
# refuses when the run carries no DISPLAY for the Xvfb it wants to touch. Nothing but an assignment in front
# of the command can name it here, since the run itself is started without one.
[ "${DISPLAY:-}" = :100 ] || { printf "xdotool: cannot open display: %s\n" "${DISPLAY:-none}" >&2; exit 1; }
# A refusal that gave no reason would leave the launcher line as the only clue there is.
if [ -n "${FAKE_XDOTOOL_FAIL:-}" ]; then printf "xdotool: window: BadWindow (invalid WindowParameter)\n" >&2; exit 1; fi
exit 0'
phonereset() { rm -f "$log.calls" "$log.xvfbpid" "$log.sessionwl" "$pl/tmp/.X100-lock" "$pl/tmp/.X100-up" "$pl/rt/waydroid/session.up" "$pl/rt/waydroid/stopped" "$pl/rt/waydroid/boot.done" "$pl/rt/waydroid/shown" "$pl/rt/waydroid/prop."*; }
runphone() { # runphone [VAR=value ...]: the launcher, against the scratch tree exactly as it stands
    # DISPLAY is cleared because the unit starts the launcher with none: whatever screen this suite happens to
    # run under is not the one the launcher may reach, and a stub that inherited it would hide a missing
    # assignment.
    rc=0
    env LOG="$log" PATH="$pl/bin:$PATH" XDG_RUNTIME_DIR="$pl/rt" ANDROID_TMPDIR="$pl/tmp" DISPLAY= "$@" \
        sh "$ph/lucina-android-session-run" > "$scratch/ph.out" 2>&1 || rc=$?
}
phonelaunch() { phonereset; runphone "$@"; }
phonelaunch
check 'phone: against stubs it comes up and exits clean' [ "$rc" -eq 0 ]
check 'phone: Xvfb is asked for :100 at 540x1200x24 with no tcp' sh -c "grep -q '^Xvfb :100 -screen 0 540x1200x24 -nolisten tcp$' '$log.calls'"
check 'phone: the display comes up, then cage, and every Waydroid call after cage (a session needs the socket cage makes, so it cannot precede it)' sh -c 'c=$(grep -n "^cage " '"$log"'.calls | head -n 1 | cut -d: -f1); for p in "^Xvfb " "^xdpyinfo "; do l=$(grep -n "$p" '"$log"'.calls | head -n 1 | cut -d: -f1); [ -n "$l" ] && [ -n "$c" ] && [ "$l" -lt "$c" ] || exit 1; done; for p in "^waydroid status$" "^waydroid session start$" "^waydroid prop get sys.boot_completed$" "^waydroid show-full-ui$"; do l=$(grep -n "$p" '"$log"'.calls | head -n 1 | cut -d: -f1); [ -n "$l" ] && [ -n "$c" ] && [ "$l" -gt "$c" ] || exit 1; done'
check 'phone: cage is handed the display, the x11 backend, no devices, software rendering and this script again as its client' sh -c "grep -q '^cage :100 x11 1 pixman 1 -- $ph/lucina-android-session-run --inside-cage$' '$log.calls'"
check 'phone: a stopped session is started, and its boot is polled (never the invalid wait-for-BOOT)' sh -c "grep -q '^waydroid session start$' '$log.calls' && grep -q '^waydroid prop get sys.boot_completed$' '$log.calls' && ! grep -q 'wait-for-BOOT' '$log.calls'"
check 'phone: the UI is shown on the session, and the session it started itself is stopped on the way out' sh -c "grep -q '^waydroid show-full-ui$' '$log.calls' && grep -q '^waydroid session stop$' '$log.calls' && ! [ -e '$pl/rt/waydroid/session.up' ]"
check 'phone: the Xvfb it started is gone when it exits (no server, no lock left owned)' sh -c "! kill -0 \"$(cat "$log.xvfbpid")\" 2> /dev/null"
phonelaunch FAKE_SESSION=RUNNING
check 'phone: a session left up by the cage that died is stopped, and never joined onto a socket that is gone' sh -c "grep -q '^waydroid session stop$' '$log.calls' && grep -q 'outlived the compositor' '$scratch/ph.out' && ! grep -q 'the Android session is already running' '$scratch/ph.out'"
check 'phone: the leftover is stopped after cage comes up and before this run starts a session of its own' sh -c 'c=$(grep -n "^cage " '"$log"'.calls | head -n 1 | cut -d: -f1); r=$(grep -n "^waydroid session stop$" '"$log"'.calls | head -n 1 | cut -d: -f1); s=$(grep -n "^waydroid session start$" '"$log"'.calls | head -n 1 | cut -d: -f1); [ -n "$c" ] && [ -n "$r" ] && [ -n "$s" ] && [ "$c" -lt "$r" ] && [ "$r" -lt "$s" ]'
check 'phone: the session this run raises is asked for on the socket cage just made (wayland-0, never none)' sh -c "[ \"\$(head -n 1 '$log.sessionwl')\" = wayland-0 ]"
check 'phone: a session that was already up is not taken for this run'"'"'s own: the wait is on the session it started' sh -c "[ \"\$(grep -c '^waydroid session start$' '$log.calls')\" -eq 1 ] && [ \"\$(grep -c '^waydroid session stop$' '$log.calls')\" -eq 2 ] && [ \"$rc\" -eq 0 ] && ! [ -e '$pl/rt/waydroid/session.up' ]"
phonereset
printf 'org.example.app\n' > "$pl/rt/waydroid/prop.waydroid.active_apps"
runphone ANDROID_UI_CHECK_SECS=0.05
check 'phone: a screen left to one app is given back to the whole phone while the session runs' sh -c "[ \"$rc\" -eq 0 ] && grep -q 'only org.example.app was on the screen' '$scratch/ph.out' && [ \"\$(grep -c '^waydroid show-full-ui$' '$log.calls')\" -ge 2 ]"
phonereset
printf 'Waydroid\n' > "$pl/rt/waydroid/prop.waydroid.active_apps"
runphone ANDROID_UI_CHECK_SECS=0.05
check 'phone: a screen that shows the whole phone is left alone' sh -c "[ \"$rc\" -eq 0 ] && [ \"\$(grep -c '^waydroid show-full-ui$' '$log.calls')\" -eq 1 ]"
phonelaunch FAKE_SESSION_DIE=1
check 'phone: a session start that dies without ever running ends the run, shows no UI, and takes the display down with it' sh -c "[ \"$rc\" -ne 0 ] && grep -q 'session start died' '$scratch/ph.out' && ! grep -q '^waydroid show-full-ui$' '$log.calls' && ! kill -0 \"$(cat "$log.xvfbpid")\" 2> /dev/null"
phonelaunch FAKE_CAGE_DIE=1
check 'phone: cage down at once ends the run, and nothing at all is asked of Waydroid outside it' sh -c "[ \"$rc\" -ne 0 ] && ! grep -q '^waydroid ' '$log.calls'"
phonelaunch FAKE_XVFB_DIE=1
check 'phone: an Xvfb that dies at once ends the run, names itself, and cage is never started' sh -c "[ \"$rc\" -ne 0 ] && grep -q 'Xvfb on :100 died' '$scratch/ph.out' && ! grep -q '^cage ' '$log.calls'"
phonereset
rc=0
env LOG="$log" PATH="$pl/bin:$PATH" XDG_RUNTIME_DIR="$pl/rt" ANDROID_TMPDIR="$pl/tmp" WAYLAND_DISPLAY= \
    sh "$ph/lucina-android-session-run" --inside-cage > "$scratch/phw.out" 2>&1 || rc=$?
check 'phone: as the client of cage, with no Wayland socket it refuses and asks Waydroid for nothing' sh -c "[ \"$rc\" -ne 0 ] && grep -q 'no WAYLAND_DISPLAY' '$scratch/phw.out' && [ ! -e '$log.calls' ]"
phonereset
printf '%s\n' "$$" > "$pl/tmp/.X100-lock"
runphone
check 'phone: a display a live process holds is refused, naming that pid, and starts nothing' sh -c "[ \"$rc\" -ne 0 ] && grep -q 'is held by pid' '$scratch/ph.out' && [ ! -e '$log.calls' ]"
phonereset
printf '999999\n' > "$pl/tmp/.X100-lock"
runphone
check 'phone: the lock of a server that is gone is cleared, and the screen comes up' sh -c "[ \"$rc\" -eq 0 ] && grep -q '^cage ' '$log.calls'"
check 'phone: without a run dir it refuses, since Waydroid cannot be reached there' sh -c 'rc=0; env LOG="'"$log"'" PATH="'"$pl"'/bin:$PATH" XDG_RUNTIME_DIR= ANDROID_TMPDIR="'"$pl"'/tmp" sh "'"$ph"'/lucina-android-session-run" > "'"$scratch"'/phn.out" 2>&1 || rc=$?; [ "$rc" -ne 0 ] && grep -q "XDG_RUNTIME_DIR is not set" "'"$scratch"'/phn.out"'

# -- phone (TM-C025), against the stub X tree: the size reaching the window and the container ----------------
phonelaunch
check 'phone: the launcher lists the children of the display before it resizes anything' sh -c "grep -q '^xwininfo -root -children -display :100$' '$log.calls'"
check 'phone: the surface is the child that is not the overlay, even when it carries no name at all, and the nudge is taken' sh -c "grep -q '^xdotool DISPLAY=:100 windowmove 0x200004 0 0 windowsize 0x200004 540 1200$' '$log.calls' && ! grep -q 'windowmove 0x400003' '$log.calls' && ! grep -q 'was refused' '$scratch/ph.out' && grep -q 'moved and sized to 540x1200' '$scratch/ph.out'"
check 'phone: once a session answers, its persist.waydroid.width and height are set to the phone geometry' sh -c "grep -q '^waydroid prop set persist.waydroid.width 540$' '$log.calls' && grep -q '^waydroid prop set persist.waydroid.height 1200$' '$log.calls'"
check 'phone: the properties are set only once a session is up to answer, never before it can be reached' sh -c 's=$(grep -n "^waydroid session start$" '"$log"'.calls | head -n 1 | cut -d: -f1); p=$(grep -n "^waydroid prop set persist.waydroid.width " '"$log"'.calls | head -n 1 | cut -d: -f1); [ -n "$s" ] && [ -n "$p" ] && [ "$p" -gt "$s" ]'
phonelaunch ANDROID_GEOMETRY=720x1280x24
check 'phone: what reaches the window and the container is parsed from ANDROID_GEOMETRY, not a re-hardcoded 540' sh -c "grep -q '^xdotool DISPLAY=:100 windowmove 0x200004 0 0 windowsize 0x200004 720 1280$' '$log.calls' && grep -q '^waydroid prop set persist.waydroid.width 720$' '$log.calls' && grep -q '^Xvfb :100 -screen 0 720x1280x24 -nolisten tcp$' '$log.calls'"
phonereset
printf '540\n'  > "$pl/rt/waydroid/prop.persist.waydroid.width"
printf '1200\n' > "$pl/rt/waydroid/prop.persist.waydroid.height"
runphone FAKE_SESSION=RUNNING
check 'phone: a session already at the phone size is read but not written again (set only when it differs)' sh -c "grep -q '^waydroid prop get persist.waydroid.width$' '$log.calls' && ! grep -q '^waydroid prop set persist.waydroid' '$log.calls' && [ \"$rc\" -eq 0 ]"
phonelaunch FAKE_PROP_FAIL=1
check 'phone: when the properties cannot be read the size is left alone and the screen comes up regardless' sh -c "[ \"$rc\" -eq 0 ] && grep -q '^cage ' '$log.calls' && ! grep -q '^waydroid prop set persist.waydroid' '$log.calls' && grep -q '^waydroid prop get sys.boot_completed$' '$log.calls'"
phonelaunch FAKE_XDOTOOL_FAIL=1
check 'phone: a window nudge that is refused is reported and does not fail the launch' sh -c "[ \"$rc\" -eq 0 ] && grep -q 'was refused' '$scratch/ph.out' && grep -q '^cage ' '$log.calls'"
check 'phone: the report of a refusal carries what xdotool said, so the reason is on the record and not only the fact' has 'was refused (xdotool: window: BadWindow (invalid WindowParameter))' "$scratch/ph.out"
check 'phone: a nudge refused for the wrong screen is still a screen up: the launch is not failed and the UI is shown' sh -c "grep -q 'leaving it as it came up' '$scratch/ph.out' && grep -q '^waydroid show-full-ui$' '$log.calls' && grep -q 'her Phone is on :100' '$scratch/ph.out'"
nox="$pl/nox"
mkdir -p "$nox"
for f in Xvfb xdpyinfo cage waydroid; do cp "$pl/bin/$f" "$nox/$f"; done
for f in od grep head rm sed tr sleep cat; do src=$(command -v "$f" 2> /dev/null || true); [ -n "$src" ] && ln -sf "$src" "$nox/$f" || true; done
phonereset
rc=0
env LOG="$log" PATH="$nox" XDG_RUNTIME_DIR="$pl/rt" ANDROID_TMPDIR="$pl/tmp" /bin/sh "$ph/lucina-android-session-run" > "$scratch/ph.out" 2>&1 || rc=$?
check 'phone: with neither xdotool nor xwininfo installed the nudge is skipped and the screen still comes up' sh -c "[ \"$rc\" -eq 0 ] && grep -q 'no xdotool; leaving cage its own window size' '$scratch/ph.out' && grep -q '^cage ' '$log.calls' && ! grep -q 'xwininfo -root' '$log.calls'"

# -- phone: install-user-phone.sh, run against a scratch home and a stub systemctl -----------------------------
pi=$scratch/pi
mkdir -p "$pi/home" "$pi/bin" "$pi/rt"
mkfake "$pi/bin" systemctl 'echo "systemctl $*" >> "$LOG.systemctl"'
mkfake "$pi/bin" loginctl 'echo "loginctl $*" >> "$LOG.loginctl"'
runinstaller() { # runinstaller [VAR=value ...]: the installer, for the scratch account only
    rc=0
    env HOME="$pi/home" XDG_RUNTIME_DIR="$pi/rt" PATH="$pi/bin:$PATH" LOG="$log" ${1+"$@"} \
        sh "$ph/install-user-phone.sh" > "$scratch/pi.out" 2>&1 || rc=$?
}
rm -f "$log".systemctl "$log".loginctl
runinstaller
check 'phone: the installer succeeds for one account, with no root at all' [ "$rc" -eq 0 ]
check 'phone: it puts the launcher in .local/libexec, executable' [ -x "$pi/home/.local/libexec/lucina-android-session-run" ]
check 'phone: it puts both units in the account systemd user directory' sh -c "[ -f '$pi/home/.config/systemd/user/lucina-android-session.service' ] && [ -f '$pi/home/.config/systemd/user/lucina-spacesd-android.service' ]"
check 'phone: the units it installed are the ones in the repository, byte for byte' sh -c "cmp -s '$ph/lucina-android-session.service' '$pi/home/.config/systemd/user/lucina-android-session.service' && cmp -s '$ph/lucina-spacesd-android.service' '$pi/home/.config/systemd/user/lucina-spacesd-android.service'"
check 'phone: the credential is 0600 and 64 hex digits: 32 bytes' sh -c "m=\$(stat -c %a '$pi/home/.config/lucina-spacesd/android.token'); v=\$(cat '$pi/home/.config/lucina-spacesd/android.token'); [ \"\$m\" = 600 ] && printf '%s' \"\$v\" | grep -qE '^[0-9a-f]{64}$' && ! [ -e '$pi/home/.config/lucina-spacesd/android.token.new' ]"
check 'phone: the installer asks logind to keep the account manager up over logout, and insists on nothing' sh -c "grep -q 'loginctl enable-linger \"\$(id -un)\"' '$ph/install-user-phone.sh' && grep -q '2> /dev/null || true' '$ph/install-user-phone.sh'"
check 'phone: and the one run asked for is this account, never a named one' sh -c "[ \"\$(grep -c '^loginctl enable-linger ' '$log.loginctl')\" -eq 1 ] && grep -q \"^loginctl enable-linger \$(id -un)\$\" '$log.loginctl'"
check 'phone: it reloads the manager first, then enables and starts both units, by --user' sh -c "[ \"\$(grep -c '^systemctl --user enable --now ' '$log.systemctl')\" -eq 2 ] && [ \"\$(grep -c '^systemctl --user daemon-reload$' '$log.systemctl')\" -eq 1 ] && [ \"\$(head -n 1 '$log.systemctl')\" = 'systemctl --user daemon-reload' ] && ! grep -v '^systemctl --user ' '$log.systemctl' | grep -q ."
saved=$(cat "$pi/home/.config/lucina-spacesd/android.token")
find "$pi" -type f | sort > "$scratch/pi.before"
runinstaller
find "$pi" -type f | sort > "$scratch/pi.after"
check 'phone: a second run creates no file anywhere: the tree is exactly what it was' cmp -s "$scratch/pi.before" "$scratch/pi.after"
check 'phone: a second run keeps the credential nezopt already holds' [ "$(cat "$pi/home/.config/lucina-spacesd/android.token")" = "$saved" ]
check 'phone: and says it kept it' has 'keeping the credential' "$scratch/pi.out"
check 'phone: a second run changes no file the first made: the launcher is replaced with the same bytes' sh -c "cmp -s '$ph/lucina-android-session-run' '$pi/home/.local/libexec/lucina-android-session-run'"
check 'phone: no writing command in it names a path outside the account: every target is home-relative' sh -c "! grep -E '(install|mkdir|chmod|rm|mv|cp|touch)[[:space:]]' '$ph/install-user-phone.sh' | grep -E '(/etc/|/srv/|/var/|/usr/|/root/|/home/[a-z])' | grep -q ."
rc=0
rm -f "$log".systemctl
env HOME="$pi/home" XDG_RUNTIME_DIR= INSTALL_RUN_DIRS="$pi/nodir" PATH="$pi/bin:$PATH" LOG="$log" \
    sh "$ph/install-user-phone.sh" > "$scratch/pin.out" 2>&1 || rc=$?
check 'phone: with no run dir in the environment and no logind one either it refuses and enables nothing' sh -c "[ \"$rc\" -ne 0 ] && grep -q 'XDG_RUNTIME_DIR is not set' '$scratch/pin.out' && ! [ -s '$log.systemctl' ]"
# The case the phone actually gives: a non-interactive ssh, where the environment names no run dir but
# logind has made one for the uid all the same. There is a manager to install into, and it is used.
rm -f "$log".systemctl
mkdir -p "$pi/$(id -u)"
rc=0
env HOME="$pi/home" XDG_RUNTIME_DIR= INSTALL_RUN_DIRS="$pi" PATH="$pi/bin:$PATH" LOG="$log" \
    sh "$ph/install-user-phone.sh" > "$scratch/pif.out" 2>&1 || rc=$?
check 'phone: with nothing but the logind run dir to go by it takes it, says so, and installs like any other run' sh -c "[ \"$rc\" -eq 0 ] && grep -q 'XDG_RUNTIME_DIR was not in the environment' '$scratch/pif.out' && [ \"\$(grep -c '^systemctl --user enable --now ' '$log.systemctl')\" -eq 2 ]"
# Nothing outside the account is touched even when the pieces are missing: it checks its own directory first.
rc=0
env HOME="$pi/nohome" XDG_RUNTIME_DIR="$pi/rt" PATH="$pi/bin:$PATH" LOG="$log" sh "$ph/install-user-phone.sh" > "$scratch/ph2.out" 2>&1 || rc=$?
check 'phone: an account with no home yet gets the tree it needs, not an error' sh -c "[ \"$rc\" -eq 0 ] && [ -f '$pi/nohome/.config/lucina-spacesd/android.token' ]"
rm -f "$log".systemctl

# -- no secrets, no real keys, no tokens anywhere under deploy/tetris/ -------------------------------------------
check 'secrets: no private key material in any file' sh -c "! grep -rIl 'BEGIN [A-Z ]*PRIVATE KEY' '$here'"
check 'secrets: no real ssh public key blob (both key slots are placeholders)' sh -c "! grep -rIlE 'ssh-(ed25519|rsa|ecdsa|ed448|dss) AAAA[A-Za-z0-9+/]{20,}' '$here'"
check 'secrets: both key slots carry the placeholder, and they are the only two' [ "$(grep -rl 'PUBLIC_KEY_BASE64_PLACEHOLDER' "$here/exposure" | wc -l)" -eq 2 ]
check 'secrets: no passphrase or key value in a file, an argument or the environment' sh -c "! grep -rInE 'LUKS_PASSPHRASE|VAULT_PASSPHRASE|TETRIS_(PUSH_)?(KEY|SECRET|TOKEN)|--passphrase|--key-file|-N .\$' '$here/vault' '$here/exposure'"
check 'secrets: nothing assigns a literal password, token or api key' sh -c "! grep -rIn --exclude=test-tetris.sh -E '(password|passwd|token|secret|api[_-]?key)[[:space:]]*[=:][[:space:]]*[a-zA-Z0-9]' '$here'"
check 'secrets: no ip-shaped literal anywhere (addresses are placeholders in capitals)' sh -c "! grep -rIn --exclude=test-tetris.sh -E '100\.[64][0-9]{1,2}\.[0-9]{1,3}\.[0-9]{1,3}|fd7f:' '$here'"
check 'secrets: every placeholder is named in capitals where the operator must fill it' sh -c "for ph in TETRIS_TAILNET_IP TETRIS_TAILNET_IP6 NEZOPT_TAILNET_IP P1_TAILNET_IP FORWARD_SSH_PORT TETRIS_SSH_PORT PUBLIC_KEY_BASE64_PLACEHOLDER; do grep -rq \"\$ph\" '$here' || exit 1; done"
check 'secrets: the templates say applied by nobody, so nothing is installed by this repo' [ "$(grep -rl 'applied by nobody' "$here" | wc -l)" -ge 6 ]

# -- the account: lucina-svc is the service account, the owner login account is never targeted -------------------
bad=$(grep -rEn '(Match User|^[[:space:]]*User|useradd|usermod|userdel|passwd( -l)?|runuser -u|sudo -u|AllowUsers|chown|SVC_USER|id -u|id -nG)[^|#]*[[:space:]="](tetris|nez)([[:space:]"]|$)' "$here" -I | grep -v '/test-tetris.sh:' | grep -v 'nezopt' || true)
if [ -z "$bad" ]; then ok 'no file targets an account called tetris or nez (Match, passwd, usermod, useradd, runuser, sudo -u, chown)'; else fail "a file targets a login account: $bad"; fi
for s in tetris-unlock tetris-lock tetris-verify tetris-create; do
    check "vault: $s runs the user manager of lucina-svc" has '^SVC_USER=lucina-svc$' "$here/vault/$s"
done
check 'push sshd: the forced command is the receiver, absolute' has 'ForceCommand /usr/local/sbin/tetris-receive' "$x/tetris-sshd-push.conf"
check 'receive is documented as /usr/local/sbin/tetris-receive in every file that names it (never in a test stub)' sh -c "grep -rl --exclude=test-tetris.sh '/usr/local/sbin/tetris-receive' '$here' | wc -l | grep -qx 5"
check 'create: it installs tetris-receive into /usr/local/sbin too, so the forced command exists before the first push' sh -c "grep -q 'install -m 0755 .*tetris-receive.* /usr/local/sbin/' '$here/vault/tetris-create'"
check 'receive: the forced command, the install target and the README all name the same absolute path' sh -c "grep -q 'command=\"/usr/local/sbin/tetris-receive\"' '$x/tetris-push-authorized_keys.template' && grep -q 'ForceCommand /usr/local/sbin/tetris-receive' '$x/tetris-sshd-push.conf' && grep -q '/usr/local/sbin/tetris-receive' '$here/tetris-receive' && grep -q 'install -m 0755.*tetris-unlock.*tetris-lock.*tetris-verify.*/usr/local/sbin' '$here/vault/tetris-create'"
check 'readme: lists the service account and says the owner.s own login into the phone is untouched' sh -c "grep -q 'lucina-svc' '$here/README.md' && grep -qi 'standing login' '$here/README.md'"

# -- nothing here runs anything on a host: every script is a template or needs stubs to do anything ------------
check 'no file here is executed by the repo: only templates, tests and the named scripts exist' sh -c "ls '$here' | grep -v '^\(README.md\|90-alert.conf\|install-binary.sh\|tetris-receive\|test-tetris.sh\|exposure\|phone\|vault\)\$' | grep -q . && exit 1; exit 0"
check 'the three templates that would touch a host are named TEMPLATE and say applied by nobody' sh -c "for f in '$x'/*; do case \$f in *README*) continue;; esac; grep -q 'TEMPLATE' \"\$f\" || exit 1; done"
check 'no user unit here runs as a named or privileged account (it is a user manager)' sh -c "! grep -rn '^User=\|User=root' '$here/vault' '$x/tetris-forward.service'"
exect=$(find "$here" -type f -perm -u+x | sed "s#$here/##" | sort | tr '\n' ' ')
want=$(printf '%s\n' install-binary.sh phone/install-user-phone.sh phone/lucina-android-session-run tetris-receive test-tetris.sh vault/tetris-create vault/tetris-lock vault/tetris-unlock vault/tetris-verify | sort | tr '\n' ' ')
check 'only the scripts meant to run are executable, and all of them are' [ "$exect" = "$want" ]
check 'every shell script here parses: the pusher with bash, the vault scripts, the receiver and the two phone scripts with sh' sh -c "bash -n '$here/install-binary.sh' && for f in '$here/tetris-receive' '$here/vault/tetris-create' '$here/vault/tetris-unlock' '$here/vault/tetris-lock' '$here/vault/tetris-verify' '$here/test-tetris.sh' '$here/phone/lucina-android-session-run' '$here/phone/install-user-phone.sh'; do sh -n \"\$f\" || exit 1; done"
check 'the receiver and the pusher agree on the command shape (install <name> <sha256> <commit>)' sh -c "grep -q 'install \$unit \$sha \$head' '$here/install-binary.sh' && grep -q \"only 'install <name> <sha256> <commit>'\" '$here/tetris-receive'"

if [ -n "$fails" ]; then
    printf 'tetris: FAILED%b\n' "$fails" >&2
    exit 1
fi
printf 'tetris: every case passed\n'
