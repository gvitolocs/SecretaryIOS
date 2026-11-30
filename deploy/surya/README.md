# surya: moving Lucina's light services off nezopt (LA-R179 / LA-C075)

**Status: files only. Nothing in this directory is installed, loaded or run by anybody.** Every command below is for the owner
to run by hand, on the host named. No key, token or passphrase is in any file here: placeholders are written in capitals
(`SURYA_TAILNET_IP`, `PUBLIC_KEY_BASE64_PLACEHOLDER`, ...).

surya: aarch64 Debian 13, glibc 2.41, 5.5 GiB RAM, 32 GiB free, tailnet only, **disk not encrypted** (hence the vault
below). nezopt builds for it (`cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.41`, about 7 minutes) and pushes
the binaries; surya builds nothing and pulls nothing.

| File | What it is |
|---|---|
| `../targets.tsv`, `../../.lucina/pipeline.toml` | the four `<name>-surya` runtimes and their recipes, all **disabled** (see "Deploy recipe") |
| `install-binary.sh` | pushes one aarch64 binary from nezopt to surya; refuses while the row is disabled |
| `90-alert.conf` | `OnFailure=pokoin-notify@%n.service` drop-in for surya's user units |
| `vault/` | encrypted storage: `surya-vault.target`, `surya-vault-locked.service`, `10-vault.conf`, `20-sandbox.conf`, `surya-unlock`, `surya-lock` |
| `exposure/` | Tailscale ACL snippet, nezopt sshd and `authorized_keys` templates, `surya-forward.service`, nftables fence |
| `test-surya.sh` | checks the invariants of the files above (run by the `deploy shell tests` merge gate) |

## Deploy recipe and deploy-guard

- `deploy/targets.tsv` has a fourth column, `enabled` or `disabled`. A row whose host is `surya` **must** carry it and its
  runtime must be named `<name>-surya` (a missing or misspelt state is a parse error, so nothing is enabled by omission).
  Rows of other hosts do not carry it and read as before: no existing row moved.
- `deploy-guard check|record --runtime lucina-diagnostics-surya` refuses with exit 1 while the row is disabled (or absent),
  before it looks at the lock, the tree or the ledger, and writes nothing. Once enabled the runtime is judged by exactly the
  nezopt rules (lock, clean tree, `main`'s tip, every live build an ancestor), with its **own** ledger and tags
  (`deploy/<name>-surya/...`), so the nezopt runtime of the same binary is untouched. It has no retired-line alias, and its
  ops record says host `surya`.
- `deploy-guard plan` lists the surya rows with `[DISABLED: nothing deploys here]` and their drift as for any runtime.
- Recipes `[deploy.<name>-surya]`: `cargo zigbuild ...` then `install-binary.sh`, which refuses a second time while the row
  is disabled. Runtimes: `lucina-diagnostics-surya`, `secretary-maps-surya`, `secretary-nclient-surya`, `lucina-proactive-surya`
  (presence is part of the lucina-server build, not a separate binary: it moves with step 3, its own row).
- **To switch a row on** is a reviewed commit that changes `disabled` to `enabled` for that one row, after its step below.
  Changing `.lucina/pipeline.toml` is a gate change: the merge needs `--allow gate-change="<why>"`.

## Order of steps and rollbacks

Steps 0-2 and what comes after. Each step ends with its check; do not start the next before it passes. Rolling back a step
never needs a step after it to be undone first, because later steps are not started.

### Step 0: prepare, move nothing

1. Merge this change (no behaviour changes: surya rows are disabled).
2. surya: create the encrypted storage ("Encrypted storage" below), unlock it, create the `surya` user and its layout.
3. surya: create the key pair of the forward in the encrypted storage; copy only the public half to nezopt.
4. surya: register the broker's own machine identity (read-only on one Infisical folder, see "Credential conditions").
5. nezopt: create the forward user, sshd drop-in and `authorized_keys` line from `exposure/`; load the nftables fence.
6. Tailscale admin: tag surya `tag:surya`, merge the ACL snippet (its `tests` block must pass before saving).
7. nezopt: check the Qwen gateway (11436) and the media API (8830) listen on nezopt's tailnet address and require their key. If
   the gateway is loopback-only today, that is a change to make and review first; this change does not make it.
8. Check from surya (no service started): `curl` the two key-protected ports **without** a key (must be refused), connect to
   nezopt port 22 and 5432 (must time out), and `ssh -N` the forward by hand (must open only 5432 and 8000). From nezopt,
   `nft list table inet surya_fence` counters rise on a dropped probe.

Rollback: nothing is live. Remove the ACL snippet, `sudo nft delete table inet surya_fence`, delete the forward user
(`sudo userdel -r surya-fwd`), the sshd drop-in and the `authorized_keys.d` file, `sudo systemctl reload ssh`; on surya
`sudo surya-lock` and, to remove the container, `sudo rm /var/lib/surya-vault/vault.img`.

### Step 1: lucina-diagnostics

1. Switch `lucina-diagnostics-surya` to `enabled` (reviewed commit, merged), then `lagent deploy lucina-diagnostics-surya`.
2. surya: install the unit (adapt `deploy/lucina-diagnostics/lucina-diagnostics.service`: `EnvironmentFile`s and
   `LUCINA_DIAGNOSTICS_DIR` under `/srv/surya`, bind to `127.0.0.1:8794,SURYA_TAILNET_IP:8794`) with `10-vault.conf` and
   `90-alert.conf`, `WantedBy=surya-vault.target`; copy the old data, pushed from nezopt (surya pulls nothing): `rsync -a ~/data/lucina-diagnostics/ surya:/srv/surya/data/lucina-diagnostics/`).
3. Check `/health` on surya's loopback and, from p1, on surya:8794.
4. p1: point the Caddy proxy (`deploy/lucina-diagnostics/Caddyfile.p1`) at surya:8794 instead of nezopt, `caddy reload`.
5. Keep the nezopt service running one week as the fallback; then stop it.

Rollback: repoint p1's Caddy to nezopt and reload (one line); stop `lucina-diagnostics` on surya; the nezopt copy never
stopped. Reports sent in the meantime sit on surya; copy them back with the rsync reversed.

### Step 2: secretary-maps and secretary-nclient

Same shape as step 1 for `secretary-maps-surya` then `secretary-nclient-surya` (each one at a time): row `enabled`, deploy,
unit with `10-vault.conf` + `90-alert.conf`, data under `/srv/surya/data/{maps,nclient}`, keys from the surya broker only,
p1's Caddy repointed (`deploy/secretary-nclient/Caddyfile.snippet`, maps' `X-Maps-Upstream-Key`). Maps' tiles are large:
check `df /srv/surya` first (container 12 GiB; enlarge it before copying if the data does not fit).

Rollback: per service, the p1 Caddy repoint back to nezopt; the nezopt copy keeps running until the owner stops it.

### Later (not part of steps 0-2)

Step 3, presence and proactive, after the Postgres and Honcho forward has been exercised: `lucina-proactive-surya`'s row and
the presence unit. They use `GROCERY_DATABASE_URL`, `LUCINA_PROACTIVE_DATABASE_URL` and `HONCHO_API_KEY` against
`127.0.0.1:5432` and `:8000` on surya (the forward). Plan its rollback the same way: the nezopt copy keeps running.

## Encrypted storage

Owner's word, 2026-11-30: surya's disk is not encrypted. Everything that holds data or secrets lives on encrypted storage,
the owner unlocks it by hand after every restart of the phone, and until then nothing that needs it starts or writes.

### Choice: a LUKS2 container file, not fscrypt

- **fscrypt** encrypts file contents and names per directory on ext4/f2fs. It needs the kernel built with
  `CONFIG_FS_ENCRYPTION` *and* the filesystem created with the `encrypt` feature, and on a phone the root filesystem is
  usually the vendor's userdata partition (often already under Android's own file-based encryption policy, which a
  second fscrypt policy cannot nest in). It cannot be added to a filesystem you may not reformat. It leaves file sizes,
  timestamps and the directory layout visible, and a service that writes outside the protected directory writes plain text.
- **LUKS2 in a container file** needs only `dm-crypt` and loop devices (both ordinary in a Debian kernel; the preflight below
  proves it), works on whatever filesystem the image has, hides everything inside one opaque file (names, sizes, free
  space), unlocks with one passphrase prompt, and locks completely: `umount` + `cryptsetup close` leaves no key in memory.
  The cost is a fixed size (12 GiB here, enlargeable), a small speed loss, and one more thing to back up (the header).
- Fall back to fscrypt only if the preflight shows the kernel has no `dm-crypt`; then ask for a new design, do not improvise.

### Layout and rules

```
/var/lib/surya-vault/vault.img   the container (unencrypted disk; contents opaque)
/dev/mapper/surya-vault          the opened container (exists only while unlocked)
/srv/surya                       mount point (immutable empty directory underneath, so nothing can land there while locked)
  data/    each service's data directory          broker/  the broker's directories and its machine identity
  etc/     env files of the services              forward/ the forward key pair and known_hosts
  cache/   XDG_CACHE_HOME                         tmp/     TMPDIR
```

Ordering and conditions (all in `vault/`):

- `/etc/fstab` has the mount **`noauto`**; there is no `/etc/crypttab` entry. Boot therefore never mounts, never asks, never
  hangs, and never waits on the passphrase.
- Nothing is `WantedBy=default.target` except `surya-vault-locked.service`, which prints and records (to the tmpfs
  `$XDG_RUNTIME_DIR`) that the storage is locked and the services are waiting for the owner. Every service is
  `WantedBy=surya-vault.target`; `surya-unlock` starts that target after the mount, `surya-lock` stops it before the unmount.
- `10-vault.conf` (on every service and on the forward): `PartOf=surya-vault.target`, `After=surya-vault.target`, and a first
  `ExecStartPre` that exits **77** with *"surya: encrypted storage is LOCKED - <unit> waits for the owner (sudo surya-unlock)"*
  when `/srv/surya` is not a mount point (77 is excluded from `Restart=`, so it does not loop). Cache and temp dirs point into
  `/srv/surya`.
- `20-sandbox.conf` (optional, after its preflight): `ProtectSystem=strict` + `ReadWritePaths=/srv/surya`, so the unencrypted
  disk is read-only to the service.
- Binaries and unit files stay on the unencrypted disk: they hold no data and no secret, so a push from nezopt works while locked.
- The unencrypted disk must not collect copies: the journal and swap are settled below.

### Once: create it (surya, as your admin user; you type the passphrase yourself, at the prompts)

Preflight, read-only (all must pass):

```sh
sudo modprobe dm_crypt && echo "dm_crypt ok"
sudo modprobe loop && echo "loop ok"
grep -m1 -o -w aes /proc/cpuinfo || echo "NO aes: use the adiantum cipher below"
command -v cryptsetup mkfs.ext4 || echo "install: sudo apt install cryptsetup e2fsprogs util-linux"
systemd-run --user -p ProtectSystem=strict -p ReadWritePaths=/tmp -P true && echo "sandbox ok (20-sandbox.conf may be used)"
swapon --show
```

Create (once):

```sh
sudo apt install cryptsetup e2fsprogs
sudo useradd --system --create-home --shell /usr/sbin/nologin surya
sudo loginctl enable-linger surya
sudo install -d -m 0700 /var/lib/surya-vault
sudo fallocate -l 12G /var/lib/surya-vault/vault.img
sudo chmod 0600 /var/lib/surya-vault/vault.img
# Asks you to type YES and then the passphrase twice. No --key-file, no passphrase in any argument.
sudo cryptsetup luksFormat --type luks2 --cipher aes-xts-plain64 --key-size 512 --hash sha256 \
     --pbkdf argon2id --pbkdf-memory 262144 /var/lib/surya-vault/vault.img
#   if the preflight said NO aes: --cipher xchacha12,aes-adiantum-plain64 --key-size 256 instead
sudo cryptsetup open /var/lib/surya-vault/vault.img surya-vault          # asks the passphrase
sudo mkfs.ext4 -L surya-vault -m 0 /dev/mapper/surya-vault
sudo cryptsetup close surya-vault
# The mount point is made immutable while it is empty and nothing is mounted on it (chattr acts on the directory underneath):
sudo install -d -m 0755 /srv/surya
sudo chattr +i /srv/surya
echo '/dev/mapper/surya-vault /srv/surya ext4 noauto,nofail,nodev,nosuid,noexec 0 0' | sudo tee -a /etc/fstab
# Install the vault files (from a checkout of this directory that nezopt pushed or you copied; nothing is pulled):
sudo install -m 0755 vault/surya-unlock vault/surya-lock /usr/local/sbin/
sudo -u surya install -D -m 0644 vault/surya-vault.target vault/surya-vault-locked.service -t /home/surya/.config/systemd/user/
sudo -u surya XDG_RUNTIME_DIR=/run/user/$(id -u surya) systemctl --user daemon-reload
sudo -u surya XDG_RUNTIME_DIR=/run/user/$(id -u surya) systemctl --user enable surya-vault-locked.service
# First unlock, then the layout inside (ext4 root is root-owned; hand the directories to surya):
sudo surya-unlock
sudo install -d -m 0700 -o surya -g surya /srv/surya/{data,etc,broker,forward,cache,tmp}
# Back up the LUKS header OFF the phone (it plus your passphrase opens the data: keep it offline, never in the repo):
sudo cryptsetup luksHeaderBackup /var/lib/surya-vault/vault.img --header-backup-file /root/surya-vault.header
#   copy /root/surya-vault.header to offline storage, then: sudo shred -u /root/surya-vault.header
```

The journal and swap, once (so no copy of vault data lands on the unencrypted disk):

```sh
sudo mkdir -p /etc/systemd/journald.conf.d
printf '[Journal]\nStorage=volatile\n' | sudo tee /etc/systemd/journald.conf.d/volatile.conf
sudo systemctl restart systemd-journald
sudo swapoff -a        # and remove any swap line from /etc/fstab; or keep only zram: swapon --show must list no disk/file
```

With a volatile journal, the "LOCKED" lines are lost at the next restart, which is fine: the unit prints them again at every boot.

### After every restart of the phone: unlock (surya, one command)

```sh
sudo surya-unlock
```

What it runs (so you can do it by hand if the script is ever missing):

```sh
sudo cryptsetup open /var/lib/surya-vault/vault.img surya-vault     # asks the passphrase
sudo mount /srv/surya
sudo -u surya XDG_RUNTIME_DIR=/run/user/$(id -u surya) systemctl --user start surya-vault.target
```

Check it: `mountpoint /srv/surya` and `sudo -u surya XDG_RUNTIME_DIR=/run/user/$(id -u surya) systemctl --user status surya-vault.target`.
Until you do this, after a restart: the services are not running, nothing is mounted, and `journalctl --user -u surya-vault-locked`
(or `cat /run/user/$(id -u surya)/surya-vault.state`) says plainly that they are waiting for you. A service started by hand
while locked refuses with *"encrypted storage is LOCKED ... (sudo surya-unlock)"* and has written nothing.

Lock again without restarting: `sudo surya-lock` (stops the services, unmounts, closes the container).

## Exposure (templates in `exposure/`, applied by nobody)

| Need | What reaches it | How |
|---|---|---|
| Qwen gateway `nezopt:11436`, media public API `nezopt:8830` (both key-protected) | surya, over the tailnet | ACL gives `tag:surya` exactly these two ports; the service's own key still applies |
| Postgres `127.0.0.1:5432`, Honcho `127.0.0.1:8000` (loopback only) | surya's own `127.0.0.1:5432` / `:8000` | `surya-fwd` user on nezopt, restricted key, `surya-forward.service` on surya (binds `127.0.0.1` only) |
| nezopt's other non-loopback listeners | nobody on surya | the Tailscale ACL (first fence) and `nezopt-surya-fence.nft` (second fence) |
| surya's diagnostics `:8794` | p1's proxy only | ACL `p1 -> tag:surya:8794`, nothing else inbound |

- ACL: exactly `nezopt:11436`, `nezopt:8830`, `nezopt:FORWARD_SSH_PORT` for `tag:surya`; **no Tailscale SSH** for the tag (no `ssh`
  rule, either direction). Merge the snippet; its `tests` fail the save if the merged policy lets the tag reach anything else.
  Check the rest of the policy for a broad rule (`*:*`, `autogroup:member`) that would cover `tag:surya`.
- nezopt: `sudo useradd --system --create-home --shell /usr/sbin/nologin surya-fwd`;
  `sudo install -m 0644 -o root -g root authorized_keys.template /etc/ssh/authorized_keys.d/surya-fwd` after filling the two
  placeholders; install `nezopt-sshd-surya-fwd.conf` as `/etc/ssh/sshd_config.d/60-surya-fwd.conf`; `sudo sshd -t && sudo systemctl reload ssh`.
- The key pair is made **on surya, in the encrypted storage**, by the owner:
  `sudo -u surya ssh-keygen -t ed25519 -N '' -C surya-forward -f /srv/surya/forward/id_ed25519` (no passphrase on this key: it opens
  only two loopback ports and lives only inside the encrypted storage), and the host key of nezopt's sshd goes into
  `/srv/surya/forward/known_hosts` after you compare its fingerprint by eye. Only `id_ed25519.pub` leaves surya.
- nftables: `sudo nft -c -f nezopt-surya-fence.nft` checks it; `sudo nft -f ...` loads it (persist it the way nezopt keeps its other rules).

## Credential conditions (credential review) and how the files respect them

- surya's broker has its **own machine identity**, read-only on **one** surya folder in Infisical; its token file lives in
  `/srv/surya/broker`, created by the owner on surya. Nothing here names or copies a nezopt identity.
- **No plaintext copy of `lucina.env`** goes to surya: services get single secrets through the broker
  (`infisical-broker exec ... --env NAME=secret://...`, the pattern of `deploy/lucina-memo/70-infisical.conf`) or from files the
  owner places by hand in `/srv/surya/etc`; the inventory below lists what each first mover needs.
- surya **never holds a key that opens a shell** on nezopt, lubmipc or p1: the only key it holds for nezopt is the forward key
  (`restrict`, two loopback ports, `command="/bin/false"`, `ForceCommand /bin/false`, no tty). It holds **no pull key**:
  `install-binary.sh` runs on nezopt and pushes; surya has no git remote and no deploy key.
- Binaries are pushed from nezopt (`install-binary.sh`), never built or fetched on surya.

## Per-secret inventory (names only; values are never written down)

| Secret (name) | Used by | Lives on surya at | Reaches surya by | If surya is lost |
|---|---|---|---|---|
| surya machine identity token (surya broker) | broker | `/srv/surya/broker` | the owner, by hand | revoke the identity in Infisical (step 5) |
| forward private key (`surya-forward`) | `surya-forward.service` | `/srv/surya/forward/id_ed25519` | made on surya | delete the nezopt `authorized_keys.d/surya-fwd` line (step 2) |
| Qwen gateway key (name per lucina.env, to be confirmed) | later: whatever calls 11436 | `/srv/surya/etc` | broker | rotate first (reachable on the tailnet) |
| media public API key (name per lucina.env, to be confirmed) | later: whatever calls 8830 | `/srv/surya/etc` | broker | rotate first (reachable on the tailnet) |
| `LUCINA_DIAGNOSTICS_GATEWAY_TOKEN_FILE` | lucina-diagnostics | `/srv/surya/etc` | broker / by hand | rotate; apps' copies too |
| `LUCINA_DIAGNOSTICS_SERVICE_TOKEN_FILE` | lucina-diagnostics | `/srv/surya/etc` | broker / by hand | rotate |
| `LUCINA_SECRETARY_SERVICE_TOKEN_FILE` | lucina-diagnostics (app inbox notices) | `/srv/surya/etc` | broker | rotate on p1 |
| `TELEGRAM_BOT_TOKEN_LUCINA_FILE` | lucina-diagnostics (crash notices) | `/srv/surya/etc` | broker | revoke at BotFather, reissue |
| `MAPS_UPSTREAM_KEY_FILE` | secretary-maps (and p1's Caddy header) | `/srv/surya/etc` | broker | rotate on both |
| `MAPS_GOOGLE_KEY_FILE`, `MAPS_GOOGLE_IOS_KEY_FILE`, `MAPS_GOOGLE_WEB_KEY_FILE` | secretary-maps | `/srv/surya/etc` | broker (`deploy/secretary-maps/sync-google-key.sh` is nezopt-side) | restrict/rotate in Google Cloud |
| `NCLIENT_GATEWAY_SECRET_FILE` | secretary-nclient | `/srv/surya/etc` | broker | rotate |
| `NCLIENT_SIGNING_KEY_FILE` | secretary-nclient | `/srv/surya/etc` | broker | rotate; clients re-pin |
| `GROCERY_DATABASE_URL`, `LUCINA_PROACTIVE_DATABASE_URL` (Postgres role passwords) | step 3: proactive | `/srv/surya/etc` | broker | change the roles' passwords |
| `HONCHO_API_KEY` | step 3: proactive | `/srv/surya/etc` | broker | rotate |

## Revocation procedure (surya lost, stolen or suspect), in this order

1. **Cut the node**: Tailscale admin, disable and delete surya. Everything below is defence in depth after this.
2. **Close the forward on nezopt**: empty `/etc/ssh/authorized_keys.d/surya-fwd`, `sudo pkill -u surya-fwd`,
   `sudo usermod -L surya-fwd`, `sudo systemctl reload ssh`.
3. **Keep the fence**: `nezopt-surya-fence.nft` stays loaded (it drops the old address), and remove the `tag:surya` ACL lines.
4. **Rotate what the tailnet could reach**, most exposed first: the Qwen gateway key, the media API key; then the Postgres role
   passwords and the Honcho key (reachable through the forward).
5. **Revoke the broker's machine identity** in Infisical and rotate every secret in its one folder.
6. **Rotate the per-service secrets** from the inventory (diagnostics tokens, maps keys, nclient secrets, Telegram token).
7. **p1**: repoint the Caddy proxies for diagnostics, maps and nclient to nezopt (the nezopt copies were kept as fallback).
8. **Wipe surya** when it is back in hand: `sudo cryptsetup luksErase /var/lib/surya-vault/vault.img`, then reinstall the image.
9. **Look back**: nezopt `journalctl -u ssh` for `surya-fwd` and `nft list table inet surya_fence` counters for the window,
   then record the incident (`ops_record`).

## Open points and what the owner must do by hand

- **The `90-alert` drop-in**: the repo has no file of that name. `90-alert.conf` here is the repo's own notify pattern
  (`OnFailure=pokoin-notify@%n.service`, as in `deploy/lucina-rs-health.service`). `pokoin-notify@.service` itself is not in the
  repo; surya needs its own user-level copy, and how a notice leaves a tailnet-only host is undecided.
- **Diagnostics' notices go to p1** (`LUCINA_SECRETARY_SERVER_URL`): the ACL as decided gives surya no route to p1, so the
  app-inbox notice from surya will fail until the owner decides a path. Telegram needs outbound internet from surya.
- The Qwen gateway and media API names of keys are not in the repo: fill the inventory rows from `lucina.env` (names only).
- `FORWARD_SSH_PORT`: the port of the sshd that serves `surya-fwd` on nezopt (the same sshd as everyone, or a second instance).
- The ACL tests and the `nft -c` check can only be done by the owner (no Tailscale or nft access from this change).
