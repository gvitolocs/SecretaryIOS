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
| `install-binary.sh` | on nezopt: asks deploy-guard again, then pushes one aarch64 binary over ssh as stdin of a forced command; refuses while the row is disabled |
| `surya-receive` | on surya (root-owned, `/usr/local/sbin`): the one command the push key may run: install one of four named binaries, keep `.prev`, restart its unit and fail unless it is active |
| `90-alert.conf` | `OnFailure=pokoin-notify@%n.service` drop-in for surya's user units |
| `vault/` | encrypted storage: `surya-vault.target`, `surya-vault-locked.service`, `10-vault.conf`, `20-sandbox.conf`, `surya-create`, `surya-unlock`, `surya-lock`, `surya-verify` |
| `exposure/` | Tailscale ACL snippet, the second sshd of the forward user (config, unit, `authorized_keys`), surya's push sshd block and key line, `surya-forward.service`, nftables fence, nezopt ssh config |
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
2. surya: preflight, then `sudo sh surya-create` (creates the encrypted storage, the `lucina-svc` service account and its layout, "Encrypted storage" below), `surya-unlock`, the journal and swap settings.
3. surya: create the key pair of the forward in the encrypted storage; copy only the public half to nezopt. nezopt: make the push key pair
   there ("Pushing binaries"); copy only the public half to surya; install the push sshd block and the one-line `authorized_keys`.
4. surya: register the broker's own machine identity (read-only on one Infisical folder, see "Credential conditions").
5. nezopt: create the forward user, its second sshd (config, unit) and `authorized_keys` line from `exposure/`; load the nftables fence.
6. Tailscale admin: tag surya `tag:surya`, merge the ACL snippet (its `tests` block must pass before saving).
7. nezopt: check the Qwen gateway (11436) and the media API (8830) listen on nezopt's tailnet address and require their key. If
   the gateway is loopback-only today, that is a change to make and review first; this change does not make it.
8. Check from surya (no service started): `curl` the two key-protected ports **without** a key (must be refused), connect to
   nezopt port 22 and 5432 (must time out; 22 is denied by the ACL), and from nezopt `ssh surya-push "install other"` (must be refused), `ssh surya-push id` (must print the refusal, not an id), and `ssh -N` the forward by hand (must open only 5432 and 8000). From nezopt,
   `nft list table inet surya_fence` counters rise on a dropped probe.

Rollback: nothing is live. Remove the ACL snippet, `sudo nft delete table inet surya_fence`, stop the second sshd
(`sudo systemctl disable --now nezopt-sshd-surya-fwd`, delete its unit and config), delete the forward user (`sudo userdel -r surya-fwd`)
and its `authorized_keys.d` file; delete nezopt's push key and its `~/.ssh/config` host; on surya remove
`/etc/ssh/sshd_config.d/60-surya-push.conf` and `/etc/ssh/authorized_keys.d/lucina-svc`, reload sshd, then `sudo surya-lock` and, to remove the container,
**copy anything you want to keep off the phone first** (it is encrypted and unrecoverable once the image is gone), then
`sudo rm /var/lib/surya-vault/vault.img` (and the fstab line).

### Step 1: lucina-diagnostics

**Precondition: no alert or diagnostics path to p1.** Under the ACL as decided, surya cannot reach p1 (the only inbound rules are p1 to surya and
nezopt to surya), so on surya `90-alert.conf` has no `pokoin-notify@` to call and diagnostics' app-inbox notices to p1 cannot leave. Until
the owner decides a path (an ACL rule surya to p1 on one port, or an alert relayed through nezopt), a failing surya unit is **silent**: do not
switch the nezopt copy off, and do not count step 1 as done on alerts alone.

1. Switch `lucina-diagnostics-surya` to `enabled` (reviewed commit, merged to main).
2. surya, **before the first deploy** (the deploy restarts the unit and fails if it is not there): install the unit (adapt
   `deploy/lucina-diagnostics/lucina-diagnostics.service`: `EnvironmentFile`s and `LUCINA_DIAGNOSTICS_DIR` under `/srv/surya`, bind to
   `127.0.0.1:8794,SURYA_TAILNET_IP:8794`) with `10-vault.conf` and `20-sandbox.conf` ("Installing a service on surya"),
   `WantedBy=surya-vault.target`, `daemon-reload` and `enable`, **not** start (there is no binary yet). With the storage unlocked, copy
   the old data in by hand, as the owner, over the owner's own ssh session to surya (the push key can run only `surya-receive`, so it
   cannot carry data), into `/srv/surya/data/lucina-diagnostics/`.
3. nezopt, once, **the baseline record**. A runtime with no ledger entry is refused by `deploy-guard check` (exit 3), so the first deploy
   cannot start. Record a baseline: it is **not a deployment** (nothing runs on surya yet), it only gives the guard a commit that the
   first deploy must descend from. Take the lock and record main's tip, from a clean detached checkout of `origin/main`
   (`docs/repo-workflow.md`, "Deploying"):
   ```sh
   cd <detached worktree at origin/main>
   flock /tmp/lucina-merge.lock bash -c '
     git fetch -q origin && git merge-base --is-ancestor HEAD origin/main &&
     ~/.local/bin/deploy-guard record --runtime lucina-diagnostics-surya --commit "$(git rev-parse HEAD)" --bootstrap \
       --note "baseline before the first surya deploy: nothing is deployed on surya yet"
   '
   ```
   `record` writes the ledger entry, tags `deploy/lucina-diagnostics-surya/<stamp>-<sha8>` and pushes the tag, and reports to the ops
   record; the note says it is a baseline. If the deploy never happens, `deploy-guard status` still lists it: delete
   `~/.local/state/deploy-guard/lucina-diagnostics-surya.commit` and the tag by hand.
4. `lagent deploy lucina-diagnostics-surya --note "first surya deploy"`: the lock, `deploy-guard check`, the recipe's build, then
   `install-binary.sh`, which pushes, restarts the unit and fails unless it is active and `/health` answers; only then `record`.
5. Check `/health` on surya's loopback and, from p1, on surya:8794.
6. p1: point the Caddy proxy (`deploy/lucina-diagnostics/Caddyfile.p1`) at surya:8794 instead of nezopt, `caddy reload`.
7. Keep the nezopt service running one week as the fallback; then stop it.

Rollback: repoint p1's Caddy to nezopt and reload (one line); stop `lucina-diagnostics` on surya; the nezopt copy never
stopped. Reports sent in the meantime sit on surya; copy them back by hand, the same way.

### Step 2: secretary-maps and secretary-nclient

Same shape as step 1 for `secretary-maps-surya` then `secretary-nclient-surya` (each one at a time): row `enabled`, deploy,
unit with `10-vault.conf` + `20-sandbox.conf`, data under `/srv/surya/data/{maps,nclient}`, keys from the surya broker only,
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
/home/lucina-svc/.local/bin           the pushed binaries (unencrypted disk; no data, no secret)
/home/lucina-svc/.config/systemd/user the units and drop-ins (unencrypted disk; no data, no secret)
```

`surya-create` makes both `/home/lucina-svc` directories (owned by `lucina-svc`); `surya-receive` refuses to run if `.local/bin` is missing.

Ordering and conditions (all in `vault/`):

- `/etc/fstab` has the mount **`noauto`**; there is no `/etc/crypttab` entry. Boot therefore never mounts, never asks, never
  hangs, and never waits on the passphrase.
- Nothing is `WantedBy=default.target` except `surya-vault-locked.service`, which prints and records (to the tmpfs
  `$XDG_RUNTIME_DIR`) that the storage is locked and the services are waiting for the owner. Every service is
  `WantedBy=surya-vault.target`; `surya-unlock` starts that target after the mount, `surya-lock` stops it before the unmount.
- `10-vault.conf` (on every service and on the forward): `PartOf=surya-vault.target`, `After=surya-vault.target`, and an
  `ExecStartPre` (before `ExecStart`; the surya units have no other) that exits **77** with *"surya: encrypted storage is LOCKED - <unit> waits for the owner (sudo surya-unlock)"*
  when `/srv/surya` is not a mount point (77 is excluded from `Restart=`, so it does not loop). Cache and temp dirs point into
  `/srv/surya`.
- `20-sandbox.conf` (always installed with `10-vault.conf`, a pair): `ProtectSystem=strict` + `ReadWritePaths=/srv/surya`, so the
  unencrypted disk is read-only to the service. `surya-verify` refuses to start the services when one lacks it.
- Binaries and unit files stay on the unencrypted disk: they hold no data and no secret, so a push from nezopt works while locked.
- The unencrypted disk must not collect copies: the journal and swap are settled below.

### Once: create it (surya; you type the passphrase yourself, at the prompts)

Preflight, read-only. **All must pass**; if the sandbox line fails, stop and ask for a new design (the sandbox is a requirement):

```sh
sudo modprobe dm_crypt && echo "dm_crypt ok"
sudo modprobe loop && echo "loop ok"
grep -m1 -o -w aes /proc/cpuinfo || echo "NO aes: surya-create switches to the adiantum cipher by itself"
command -v cryptsetup mkfs.ext4 fallocate chattr runuser loginctl || echo "install: sudo apt install cryptsetup e2fsprogs util-linux"
systemd-run --user -p ProtectSystem=strict -p ReadWritePaths=/tmp -P true && echo "sandbox ok"
swapon --show
```

Create, **once**. Run it from a checkout of `deploy/surya/` that nezopt pushed or you copied (nothing is pulled), as root, at a terminal:

```sh
cd deploy/surya/vault
sudo sh surya-create
```

`surya-create` is the exact list of commands, in a file so that it can refuse to run twice: it **stops at once if
`/var/lib/surya-vault/vault.img` exists, or the container is open, or `/srv/surya` is mounted** (formatting an existing image
destroys it), and it adds the `/etc/fstab` line only if it is not there. In order it: creates the `lucina-svc` user (login shell
`/bin/sh`, password locked, linger on; see "Once: the lucina-svc account" for why) if missing; `fallocate`s the 12 GiB image
(mode 0600); `cryptsetup luksFormat --type luks2` (aes-xts, argon2id; xchacha12/adiantum when the CPU has no AES), where you
type `YES` and the passphrase twice; opens it, `mkfs.ext4`, closes it; makes `/srv/surya` immutable while empty (`chattr +i`);
adds `/dev/mapper/surya-vault /srv/surya ext4 noauto,nofail,nodev,nosuid,noexec 0 0` to fstab; installs
`surya-unlock`, `surya-lock`, `surya-verify`, `surya-receive` into `/usr/local/sbin`; creates `/home/lucina-svc/.local/bin` and
`/home/lucina-svc/.config/systemd/user` (owned by `lucina-svc`) and installs the target and the locked notice there; opens the vault once
to make `/srv/surya/{data,etc,broker,forward,cache,tmp}` (mode 0700, owner `lucina-svc`), backs up the LUKS header to
`/root/surya-vault.header`, and closes it. No passphrase or key is in the script, an argument or the environment.

Then, by hand:

```sh
# copy /root/surya-vault.header to OFFLINE storage (it plus your passphrase opens the data; never the repo), and only after that:
sudo shred -u /root/surya-vault.header      # the offline copy first; the header is the only way back if the image header is damaged
```

The journal and swap, once. `surya-verify` checks both at every unlock and refuses to start the services if either is wrong:

```sh
sudo mkdir -p /etc/systemd/journald.conf.d
printf '[Journal]\nStorage=volatile\n' | sudo tee /etc/systemd/journald.conf.d/volatile.conf
sudo systemctl restart systemd-journald
sudo swapoff -a        # and remove any swap line from /etc/fstab; zram (memory) is allowed, a disk or file is not
```

With a volatile journal, the "LOCKED" lines are lost at the next restart, which is fine: the unit prints them again at every boot.

### Once: the lucina-svc account (what it can do, and how binaries get there)

**The owner's login account on surya is called `surya`** (uid 1000, shell `/bin/bash`, member of `sudo` and `adm`, home
`/home/surya`; nezopt reaches the phone as `ssh surya`, and the command-line workers run as it). **Nothing in `deploy/surya/`
creates, locks, re-keys, forces a command on, or runs a service as that account**, and `test-surya.sh` fails if any file does.
The services and the push use a **new, separate account, `lucina-svc`**: a system user (uid below 1000), in no `sudo`, `wheel`
or `adm` group, home `/home/lucina-svc`, with `surya-create` refusing to continue (and changing nothing) if an account of that name
already exists and is not exactly that. `lucina-svc` runs the services (user manager, linger) **and** receives pushed binaries.
It has a login shell (`/bin/sh`) only because sshd runs a forced command through the account's shell; a `nologin` shell would
make every push fail. Nothing else can use that shell:

- its password is locked and `AuthorizedKeysFile` points at a root-owned file (`/etc/ssh/authorized_keys.d/lucina-svc`) with **one**
  line: the push key, `restrict`, `from=` nezopt's tailnet address, `command="/usr/local/sbin/surya-receive"`;
- the sshd `Match User lucina-svc` block (`exposure/surya-sshd-push.conf`) forces the same command, with no tty, forwarding, agent
  or tunnel; the block names `lucina-svc` only, never `surya`;
- `surya-receive` (root-owned, in `/usr/local/sbin`, program paths hardcoded) accepts exactly `install <name> <sha256> <commit>` for
  `lucina-diagnostics`, `secretary-maps`, `secretary-nclient` or `lucina-proactive`; it reads the binary from stdin (at most
  128 MiB, within 300 s, refusing below 288 MiB of free space and refusing a symlink at the `.new` path), requires the bytes to
  hash to the claimed sha256 and to be an aarch64 ELF, keeps the old binary as `<name>.prev`, moves the new one into `~/.local/bin`,
  writes `<name>.deployed` (sha256, commit, time), then runs `systemctl --user restart <name>.service`, waits, and fails unless
  the unit is **active** (and, for diagnostics, `/health` on 127.0.0.1:8794 answers). A push that leaves nothing running fails,
  so `lagent deploy` stops before `record` and no runtime is stamped live that never started. It runs nothing else;
- surya holds **no private key at all for the push**: the key pair is made on nezopt and only its public half comes here.

**Whoever holds the push key can run any aarch64 binary as `lucina-svc`**: the receiver checks the name, the hash the sender
claims, and the architecture, not what the program does. The key lives on nezopt for that reason, and `lucina-svc` is an
unprivileged account whose only writable disk is the encrypted storage.

What ties a pushed binary to the commit the guard approved: the recipe's build step writes `<binary>.built-from` (the commit)
only after a successful build; `install-binary.sh` refuses a binary whose marker is not `HEAD`, asks `deploy-guard check` again,
and sends the **sha256** of the bytes and that commit; surya-receive refuses bytes that do not hash to it and records both. The
guard approves a commit, not bytes; the marker and the hash are what bind the bytes to it, and they bind nothing against a
holder of the push key who lies about the commit.

As root on surya, after `surya-create`:

```sh
sudo install -m 0644 -o root -g root exposure/surya-sshd-push.conf /etc/ssh/sshd_config.d/60-surya-push.conf
# edit the two placeholders (NEZOPT_TAILNET_IP, the public key from nezopt) in a copy, then:
sudo install -d -m 0755 /etc/ssh/authorized_keys.d
sudo install -m 0644 -o root -g root /path/to/your-filled-copy /etc/ssh/authorized_keys.d/lucina-svc
sudo sshd -t && sudo systemctl reload ssh
```

### nezopt already has a standing path into the phone (the owner's decision)

nezopt logs in to surya as the owner's login account, which is in `sudo`. **That is a standing path from nezopt into the phone
that exists today and does not depend on the push key**; anyone who controls the owner's account on nezopt can already run
commands on surya as `surya` and become root. The ACL rule `nezopt -> tag:surya:SURYA_SSH_PORT` in this change keeps SSH from
nezopt to surya open (it is needed for the push); it does not create that path and does not narrow it, and this change adds no
restriction on `surya`. Nothing in the push design makes it worse, and nothing makes it better.

The **narrower option**, if the owner wants the push key to be the only way in from nezopt: run a second sshd on surya, only for
`lucina-svc`, on its own port (the same pattern as the forward's second sshd on nezopt), grant the ACL `nezopt -> tag:surya:<that port>`
only, and **remove** the rule that lets nezopt reach surya's sshd on 22. What it would break: `ssh surya` from nezopt, and every
command-line worker that reaches the phone that way, would stop working unless a separate rule is kept for them; that is
the owner's call, so this README states it and does not choose.

### Pushing binaries (nezopt, once; then `lagent deploy <name>-surya` does it)

```sh
ssh-keygen -t ed25519 -N '' -C nezopt-push -f ~/.ssh/surya-push     # on nezopt; the private half never leaves it
cat ~/.ssh/surya-push.pub                                            # this one line goes into the surya authorized_keys above
# add exposure/nezopt-ssh-config.snippet to ~/.ssh/config (fill SURYA_TAILNET_IP and SURYA_SSH_PORT), then the host key of
# surya: ssh-keyscan -p <port> <address> > /tmp/k; compare the fingerprint with `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` ON surya, by eye,
# and only then append it to ~/.ssh/known_hosts.
# nothing to export: the pipeline gives a deploy step no environment, so install-binary.sh defaults SURYA_PUSH_HOST to surya-push
```

`install-binary.sh` then checks the build marker against `HEAD`, runs `deploy-guard check` for the commit again, and only if the guard
approves does it run `ssh surya-push "install <name> <sha256> <commit>" < <binary>`, which is the whole push. The alias is
`surya-push` (override with `SURYA_PUSH_HOST` when running it by hand).

### Installing a service on surya (step 1 and 2)

As the `lucina-svc` service account's units, per service `<unit>`: the unit file (adapted from the nezopt one, paths under `/srv/surya`,
`WantedBy=surya-vault.target`), **both** drop-ins, and `90-alert.conf` once an alert path exists (step 1 below):

```sh
d=/home/lucina-svc/.config/systemd/user/<unit>.service.d
sudo -u lucina-svc install -D -m 0644 vault/10-vault.conf  $d/10-vault.conf
sudo -u lucina-svc install -D -m 0644 vault/20-sandbox.conf $d/20-sandbox.conf
sudo -u lucina-svc XDG_RUNTIME_DIR=/run/user/$(id -u lucina-svc) systemctl --user daemon-reload
sudo -u lucina-svc XDG_RUNTIME_DIR=/run/user/$(id -u lucina-svc) systemctl --user enable <unit>.service
```

### After every restart of the phone: unlock (surya, one command)

```sh
sudo surya-unlock
```

It asks the passphrase, mounts `/srv/surya`, runs `surya-verify`, and only if every check is `ok` starts the services. In
order, by hand if the script is ever missing:

```sh
sudo cryptsetup open /var/lib/surya-vault/vault.img surya-vault     # asks the passphrase
sudo mount /srv/surya
sudo surya-verify                                                   # must print no FAIL
sudo -u lucina-svc XDG_RUNTIME_DIR=/run/user/$(id -u lucina-svc) systemctl --user start surya-vault.target
```

`surya-verify` is the plaintext guarantee as checks: `/srv/surya` is on `/dev/mapper/surya-vault`, no swap on a disk, the
journal is `Storage=volatile`, the service account is in no `sudo`, `wheel` or `adm` group, no service unit is enabled into
`default.target` (it would start at boot, before the unlock; only the locked notice may), and every service under the target has
`ProtectSystem=strict` and may write nowhere but `/srv/surya` (`ReadWritePaths` exactly that). If it prints FAIL, nothing is
started; fix the line it names. If the mount fails, `surya-unlock` closes the container only if that call opened it.

Check it: `mountpoint /srv/surya` and `sudo -u lucina-svc XDG_RUNTIME_DIR=/run/user/$(id -u lucina-svc) systemctl --user status surya-vault.target`.
Until you do this, after a restart: the services are not running, nothing is mounted, and `journalctl --user -u surya-vault-locked`
(or `cat /run/user/$(id -u lucina-svc)/surya-vault.state`) says plainly that they are waiting for you. A service started by hand
while locked refuses with *"encrypted storage is LOCKED ... (sudo surya-unlock)"* and has written nothing.

Lock again without restarting: `sudo surya-lock` (stops the services, unmounts, closes the container). It prints
`surya-lock: locked` only when all three happened. If a service will not stop or the unmount is busy it says the vault is
**STILL OPEN**, with what to do (`fuser -vm /srv/surya`), and exits 1: never read a silent end as locked.

## Exposure (templates in `exposure/`, applied by nobody)

| Need | What reaches it | How |
|---|---|---|
| Qwen gateway `nezopt:11436`, media public API `nezopt:8830` (both key-protected) | surya, over the tailnet | ACL gives `tag:surya` exactly these two ports; the service's own key still applies |
| Postgres `127.0.0.1:5432`, Honcho `127.0.0.1:8000` (loopback only) | surya's own `127.0.0.1:5432` / `:8000` | `surya-fwd` user on a **second sshd** on nezopt, restricted key, `surya-forward.service` on surya (binds `127.0.0.1` only) |
| nezopt's other non-loopback listeners | nobody on surya | the Tailscale ACL (first fence) and `nezopt-surya-fence.nft` (second fence) |
| surya's diagnostics `:8794` | p1's proxy only | ACL `p1 -> tag:surya:8794` |
| surya's sshd (push only) | nezopt only | ACL `nezopt -> tag:surya:SURYA_SSH_PORT`; one forced command, see "Once: the lucina-svc account" |

- ACL: for `tag:surya` as source exactly `nezopt:11436`, `nezopt:8830`, `nezopt:FORWARD_SSH_PORT`; inbound to the tag exactly two rules
  (p1 to 8794, nezopt to `SURYA_SSH_PORT`); **no Tailscale SSH** for the tag (no `ssh` rule, either direction). The
  `tests` block asserts that nezopt:22 is **denied** to surya, so the forward cannot use nezopt's shared sshd on 22: it has a
  **second sshd** instance of its own on `FORWARD_SSH_PORT`. Merge the snippet; its `tests` fail the save if the merged
  policy lets the tag reach anything else. Check the rest of the policy for a broad rule (`*:*`, `autogroup:member`) that
  would cover `tag:surya`.
- nezopt (the forward user and its own sshd; `FORWARD_SSH_PORT` is any free port other than 22):
  ```sh
  sudo useradd --system --create-home --shell /usr/sbin/nologin surya-fwd
  sudo install -d -m 0755 /etc/ssh/authorized_keys.d
  sudo install -m 0644 -o root -g root /path/to/your-filled-copy-of-authorized_keys.template /etc/ssh/authorized_keys.d/surya-fwd
  sudo install -m 0644 nezopt-sshd-surya-fwd.conf /etc/ssh/sshd_surya_fwd_config       # fill the two placeholders first
  sudo sshd -t -f /etc/ssh/sshd_surya_fwd_config
  sudo install -m 0644 nezopt-sshd-surya-fwd.service /etc/systemd/system/
  sudo systemctl daemon-reload && sudo systemctl enable --now nezopt-sshd-surya-fwd.service
  ```
  (the shared sshd on port 22 is not touched).
- The forward's key pair is made **on surya, in the encrypted storage**, by the owner:
  `sudo -u lucina-svc ssh-keygen -t ed25519 -N '' -C surya-forward -f /srv/surya/forward/id_ed25519` (no passphrase on this key: it opens
  only two loopback ports and lives only inside the encrypted storage), and the host key of nezopt's second sshd goes into
  `/srv/surya/forward/known_hosts` after you compare its fingerprint by eye. Only `id_ed25519.pub` leaves surya. This is the
  only private key surya holds, and it cannot open a shell anywhere.
- nftables: `sudo nft -c -f nezopt-surya-fence.nft` checks it; `sudo nft -f ...` loads it (persist it the way nezopt keeps its other rules).
  Write surya's address with `/32` (IPv4) and `/128` (IPv6) exactly as the template shows, never a wider prefix.

## Credential conditions (credential review) and how the files respect them

- surya's broker has its **own machine identity**, read-only on **one** surya folder in Infisical; its token file lives in
  `/srv/surya/broker`, created by the owner on surya. Nothing here names or copies a nezopt identity.
- **No plaintext copy of `lucina.env`** goes to surya: services get single secrets through the broker
  (`infisical-broker exec ... --env NAME=secret://...`, the pattern of `deploy/lucina-memo/70-infisical.conf`) or from files the
  owner places by hand in `/srv/surya/etc`; the inventory below lists what each first mover needs.
- surya **never holds a key that opens a shell** on nezopt, lubmipc or p1: the only private key it holds is the forward key
  (`restrict`, two loopback ports on nezopt, `command="/bin/false"`, `ForceCommand /bin/false`, no tty). It holds **no pull key**:
  `install-binary.sh` runs on nezopt and pushes; surya has no git remote and no deploy key. The push key's private half is on
  nezopt; on surya only its public half exists, and with `restrict` and a forced command it can run `surya-receive` and nothing
  else (no shell, no tty, no forwarding), and only from nezopt's address.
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
8. **Wipe surya** when it is back in hand: copy anything you still need **off the phone first** (erase is final), then
   `sudo cryptsetup luksErase /var/lib/surya-vault/vault.img`, then reinstall the image. Also delete the push key pair on nezopt
   (`~/.ssh/surya-push*`) and its `~/.ssh/config` host.
9. **Look back**: nezopt `journalctl -u ssh` for `surya-fwd` and `nft list table inet surya_fence` counters for the window,
   then record the incident (`ops_record`).

## Open points and what the owner must do by hand

- **The `90-alert` drop-in**: the repo has no file of that name. `90-alert.conf` here is the repo's own notify pattern
  (`OnFailure=pokoin-notify@%n.service`, as in `deploy/lucina-rs-health.service`). `pokoin-notify@.service` itself is not in the
  repo; surya needs its own user-level copy, and how a notice leaves a tailnet-only host is undecided.
- **Diagnostics' notices go to p1** (`LUCINA_SECRETARY_SERVER_URL`): the ACL as decided gives surya no route to p1, so the
  app-inbox notice from surya will fail until the owner decides a path. Telegram needs outbound internet from surya.
- The Qwen gateway and media API names of keys are not in the repo: fill the inventory rows from `lucina.env` (names only).
- `FORWARD_SSH_PORT` is the port of the **second sshd** on nezopt that serves only `surya-fwd`: any free port except 22 (the ACL
  `tests` deny nezopt:22). `SURYA_SSH_PORT` is the port of surya's own sshd.
- **The ACL grows by one rule against the brief's "inbound to surya only from p1"**: `nezopt -> tag:surya:SURYA_SSH_PORT`. Without it
  nezopt cannot push a binary, and the decided design pushes from nezopt. If the owner refuses it, binaries must reach surya some
  other way; the rest of the design does not change.
- Moving the existing data to surya (step 1 and 2) needs a path the push key does not give: the owner does it by hand while the
  storage is unlocked.
- The ACL tests and the `nft -c` check can only be done by the owner (no Tailscale or nft access from this change).
