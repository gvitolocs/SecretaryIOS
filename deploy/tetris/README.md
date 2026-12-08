# tetris: moving Lucina's offloaded backends off nezopt (plan TM-C004, files TM-C002..C008, TM-C016)

**Status: the plan, the scripts it assumed, and inert config. Nothing here is installed, loaded, built or run by anybody.**
`deploy/tetris/` holds this README, `install-binary.sh`, `tetris-receive`, `vault/`, `exposure/` and `test-tetris.sh`, and
the `deploy-guard` change that reads the tetris rows is in this branch too. Every command below is for the owner to run by
hand, on the host it names. No key, token, passphrase or value is in any file here or any row of `deploy/targets.tsv`:
placeholders are written in capitals (`TETRIS_TAILNET_IP`, `NEZOPT_TAILNET_IP`, `PUBLIC_KEY_BASE64_PLACEHOLDER`,
`FORWARD_SSH_PORT`, `TETRIS_SSH_PORT`, ...), and the vault passphrase is typed at cryptsetup's prompts and written nowhere.

TM-C016 widens the plan from "the backends on nezopt" to **tetris owning the whole of Lucina's own side**: the app gateway
`secretary-server` (the eighth row) and the remote MCP `secretary-mcp` (the ninth, LA-C141) — the two tetris rows whose other
half runs on **p1** rather than nezopt — the mail
program `lucimail` with its OAuth grants (today on **Juno**, the owner's laptop, on a plain disk), and Lucina's two
computers — her Computer and her Phone, `cua-spacesd` on the phone's own desktop and in Waydroid — today two Docker
containers on nezopt. Those are the last things named "elsewhere" in this plan; after them p1 is Caddy (with the static
`web/` app it keeps serving and the `getsecretary.tech` proxies it points at tetris) and the OTP relay,
nezopt is the build host and the GPU, and Juno is a laptop again.

The nine `<name>-tetris` rows in `deploy/targets.tsv` are **disabled** and the nine `[deploy.<name>-tetris]` recipes in
`.lucina/pipeline.toml` mirror the `<name>-surya` ones. They change no behaviour: the nezopt runtime of seven of them and
the p1 runtime of `secretary-server` and `secretary-mcp` keep building and deploying where they run today, until the row is
switched on. `lucimail` is not one of the nine: it is not built from this tree, so it has no row and no recipe and is pushed
by hand (see "Pushing binaries"), and it is the tenth name `tetris-receive` takes.

## Why tetris and not surya

surya (the aarch64 phone behind the `<name>-surya` rows, `deploy/surya/README.md`) has about **4.8 GiB free** on its loop
root: enough to prove the offload path with the four lightest services, not enough to host the whole backend set with room
to grow. The `<name>-surya` rows therefore **stay disabled and unused**; surya stays dedicated to the command-line workers
that already run on it. tetris is a bigger phone with real free disk, so the backends go there instead.

## The machines

| Host | What it is | What stays / moves |
|---|---|---|
| **tetris** | CMF Phone 1, **native aarch64 Debian 13.8**, glibc 2.41, 8-core (A55 + A78), **6.9 GiB RAM**, **100 GiB free** on `/dev/sdc82`. Vendor kernel already has `CONFIG_DM_CRYPT=y` and `CONFIG_BLK_DEV_LOOP=y`. Builds nothing, pulls nothing; nezopt pushes binaries over ssh. | target for the whole of it: the offloaded backends, the app gateway, the mail program and **Lucina's own two computers** (waves below) |
| **nezopt** | x86_64 AI/GPU server and **build host**: `llama-server`, `lucina-notebooks-embed`, `lucina-memo` (Whisper), `lucina-media` (ML), `lucina-com3d2`, `lucina-agentd`. Builds every tetris binary with `cargo zigbuild` and pushes it. | keeps a **fallback copy** of each moved service running through cutover; the ML/GPU/agentd work never moves (needs the GPU / is the builder). Its two Docker CUA containers, `lucina-workspace` and `lucina-android`, are **retired** by the last step (see "Lucina's two computers") |
| **p1 / p2** (Oracle) | the public Caddy edge and the always-on front: `secretary-server`, `secretary-mcp`, `lucina-otp-relay`, the static `web/` app. | **repoints its Caddy upstreams and env URLs wave by wave** at tetris; one-line rollback per wave. Wave 4 moves both `secretary-server` and `secretary-mcp`, and p1 is left with Caddy (and the static `web/` it serves) and the OTP relay |
| **juno** | the owner's laptop (LucinaOS): `lucina-devd`, its own copy of the vault, and until now **LuciMail** — the program in `~/.local/bin/lucimail`, its accounts and OAuth grants in `/data/lucina/mail` on an unencrypted disk. | **loses LuciMail** (wave 3): the program and its state move to tetris, the laptop keeps nothing of the mail |
| **lubmi** | VPN / Mysterium exit and the **Infisical** server. | **unchanged** by this plan; secrets keep their home there |
| **surya** (surya-debian) | the first offload phone, CLI workers only. | **no backends moved here** (see above); its `-surya` rows stay disabled |

## The waves

Each wave is one service group: enable its rows, build + push, verify, repoint p1/nezopt, keep the nezopt copy as fallback
for one week, then stop it. Waves run in order; do not start a wave before the previous one has settled.

| Wave | Runtimes (`-tetris`) | Binary (cargo package) | Why this order |
|---|---|---|---|
| **1** | `lucina-diagnostics-tetris`, `secretary-maps-tetris`, `secretary-nclient-tetris` | `lucina-diagnostics`, `secretary-maps`, `secretary-nclient` | stateless-ish, independent, already proven on the surya path; a self-contained first move |
| **2** | `secretary-instagram-tetris`, `secretary-pixiv-tetris`, `lucina-proactive-tetris` | `secretary-instagram`, `secretary-pixiv`, `lucina-proactive` | media plugins (own cache, disk-hungry) and proactive (needs the Postgres/Honcho forward from step 0) |
| **3** | `lucina-rs-tetris`, plus `lucimail` pushed by hand (its Gmail/API forwarding moves with it) | `lucina` (package `lucina-server`), `lucimail` | the main Lucina server itself, once every backend it calls is on tetris; the mail program moves with the one server that calls it |
| **4** | `secretary-server-tetris`, `secretary-mcp-tetris` | `secretary-server`, `secretary-mcp` | the public gateway and the MCP: p1 keeps the certificate and Caddy and moves two `reverse_proxy` targets (the app on `:8800`, and `/mcp` + `/oauth/*` on `:8810`) to the phone |
| **last** | no rows and no recipes: `lucina-spacesd@desktop.service` and `lucina-spacesd@android.service` (Waydroid) on tetris | not built from this tree | her Computer and her Phone become the phone's own desktop and its own Waydroid, so the two `LUCINA_CUA_*_SPACE` names are repointed and nezopt's containers go away |

## What is here, and what is still owed

The files the plan assumed are **in this branch**, and they are inert: none is installed, loaded, built or run by anybody,
and every tetris row of `deploy/targets.tsv` is `disabled`.

| File | Where it lives | Modelled on | What it does |
|---|---|---|---|
| `install-binary.sh` | `deploy/tetris/install-binary.sh` | `deploy/surya/install-binary.sh` | on nezopt: asks the guard again, ties the bytes to the build marker, pushes one binary as the stdin of the forced command |
| `tetris-receive` | `deploy/tetris/tetris-receive` → `/usr/local/sbin/tetris-receive` on tetris (installed there by `vault/tetris-create`) | `deploy/surya/surya-receive` | the ONE command the push key may run: install one of the ten, keep `.prev`, restart, fail unless active (and `/health` for diagnostics); `lucimail` installs without a restart, being a command line tool |
| `vault/` (create/unlock/lock/verify, target, drop-ins) | `deploy/tetris/vault/` | `deploy/surya/vault/` | the LUKS2 container, its lifecycle, and the plaintext guarantee as checks |
| `exposure/` (ACL, second sshd on nezopt for the forward, push sshd, nftables fence, ssh config) | `deploy/tetris/exposure/` | `deploy/surya/exposure/` | templates, applied by nobody |
| `test-tetris.sh` | `deploy/tetris/test-tetris.sh` | `deploy/surya/test-surya.sh` | the `deploy shell tests` gate: `sh scripts/check-deploy-sh.sh` |
| **deploy-guard: accept the tetris switch column** | `tools/deploy-guard/src/main.rs` | the surya gate | **the change is here; what is owed is the install of its binary on nezopt — see "The parser change is in this branch"** |
| **lucina-agentd: know the `tetris` host** | the agentd hosts table | the `surya` entry, `crates/lucina-agentd/src/hosts.rs` | **still owed**: until `tetris` is in that table, `lagent deploy <name>-tetris` cannot reach the phone |

## Deploy recipe and deploy-guard

`deploy/targets.tsv` has a fourth column, `enabled` or `disabled`, on the host-switched rows; the runtime is
`<name>-tetris` with its own ledger and deploy tags (`deploy/<name>-tetris/<stamp>-<sha8>`, ops record host `tetris`), so
the nezopt runtime of the same binary is a separate thing throughout.

- While a row is `disabled`, `deploy-guard check|record --runtime <name>-tetris` refuses with exit 1 before it touches the
  lock, tree or ledger, and `deploy-guard plan` lists it with `[DISABLED: nothing deploys here]`. The recipe's
  `install-binary.sh` refuses a second time. **To switch a row on** is a reviewed commit changing that one row's
  `disabled` to `enabled`, made only after its wave's steps below are done by hand.
- Changing `.lucina/pipeline.toml` is a **gate change**: merging it needs `--allow gate-change="<why>"`.

### The parser change is in this branch; the installed binary is the ordering constraint

This is the one thing that makes this change different from a pure add. The fourth column is a **format** change, and
`tools/deploy-guard/src/main.rs` used to tie it to surya alone:

- `parse_rows` returned a **parse error** for any row that carried a state column whose host is not `surya`
  ("only a surya row carries a state column"), and
- the refusal hard-coded the `<name>-surya` suffix.

So with the tetris rows present and the old binary, **the whole file fails to parse**: `deploy-guard plan` returns Err,
and the pipeline gate **"installed deploy-guard reads targets.tsv"** (`.lucina/pipeline.toml`) refuses the merge — exactly
as that gate was written to.

That parser change is **already in this branch** (TM-C001): `parse_rows` lets a row whose host is `tetris` carry the state
column and keeps a state column on any other host a parse error, the host `tetris` pairs with the `<name>-tetris` suffix the
way `surya` pairs with `-surya`, and `check`/`record` refuse a disabled or absent row of either offload host.

What the branch cannot do is install itself, and that is the real ordering constraint: the gate runs the **installed**
`$HOME/.local/bin/deploy-guard` on nezopt against this `targets.tsv`, and the binary that sits there today was built before
TM-C001. So:

1. build deploy-guard from this branch and have the coordinator **install it on nezopt** (and wherever else
   `deploy-guard` runs) — with the approval the gate's own message asks for;
2. **only then** does this branch pass the `deploy/targets.tsv` gate and merge. Every tetris row is still `disabled`, so
   the install and the merge change no behaviour;
3. nothing here is relied on to *deploy* until step 0 and the wave of that runtime have been done by hand.

### Two recipe differences from surya the runbook depends on

The recipes mirror `*-surya`, but two of the nine can not be a literal copy because the binary name is not the runtime
prefix, or the crate is not in the root workspace:

- **`lucina-rs-tetris`** builds package **`lucina-server`**, whose binary is **`lucina`** (not `lucina-rs`), so the marker
  is `.../release/lucina.built-from` and that is the file `install-binary.sh` checks. `deploy/lucina-rs.service` runs
  `%h/.local/bin/lucina-rs serve`, and on nezopt `install.sh` copies `target/release/lucina` to `~/.local/bin/lucina-rs`;
  the tetris path does the same thing in two steps, and **no unit file changes**: `install-binary.sh` maps the runtime
  `lucina-rs-tetris` to the binary `lucina` and sends it under the unit name (`install lucina-rs <sha256> <commit>`), and
  `tetris-receive` writes those bytes to `/home/lucina-svc/.local/bin/lucina-rs`. A surya-style
  `bin=${runtime%-tetris}` name alone would look for a `lucina-rs` binary that `cargo` never produced.
- **`secretary-instagram-tetris` / `secretary-pixiv-tetris`** are **standalone crates** (root `Cargo.toml` `exclude`, each
  with its own `[workspace]`/`Cargo.lock` and absolute path deps that exist **only on nezopt**). `-p <name>` from the root
  workspace finds nothing, so the recipes build from `--manifest-path crates/<name>/Cargo.toml` and pass
  `--target-dir "${CARGO_TARGET_DIR:-target}"` so the aarch64 binary and its marker land in the **shared root `target`**
  where `install-binary.sh` looks — not in the crate's own `<name>/target`. The build still runs on nezopt (that is where
  the path deps live), then pushes to tetris; tetris does not build them.

**`secretary-server-tetris`** (the eighth) and **`secretary-mcp-tetris`** (the ninth) are the plain shape: for each, package,
binary, unit and receiver name are all the same word (`secretary-server` / `secretary-mcp`), so neither difference above
applies and `install-binary.sh` needs no mapping for them. What is new about the two is not the push but the runbook — each
has its other half on p1, and both are wave 4.

## Encrypted storage (tetris)

tetris's disk is not vendor-encrypted at the block level for the Debian root, so — as decided for surya — **everything
that holds data or secrets lives on a LUKS2 container**, the owner unlocks it by hand after every restart of the phone,
and until then nothing that needs it starts or writes.

- **Choice: LUKS2 container file, not fscrypt** (same reasoning as `deploy/surya/README.md`): a fscrypt policy cannot be
  added to a filesystem you may not reformat and leaves names/sizes visible; a LUKS2 file needs only `dm-crypt` and loop
  devices — both **present in tetris's kernel already** (`CONFIG_DM_CRYPT=y`, `CONFIG_BLK_DEV_LOOP=y`), so the preflight
  below confirms rather than discovers them and no fallback design is needed.
- The container is **larger than surya's 12 GiB**: tetris has 100 GiB free on `/dev/sdc82`. `vault/tetris-create` makes it
  **24 GiB** — its own default, `VAULT_SIZE` is the only knob and it works once, at creation:
  `sudo VAULT_SIZE=64G sh tetris-create`. Pick the size with room for the maps tile cache and the instagram/pixiv media
  caches; the image can be enlarged afterwards, shrinking is what you cannot do.
- Layout, ordering and the `10-vault.conf` / `20-sandbox.conf` rules are **as in `deploy/surya/README.md`** ("Encrypted
  storage"), with `surya` → `tetris`: container `/var/lib/tetris-vault/vault.img`, mapper `tetris-vault`, mount
  `/srv/tetris`, service account `lucina-svc`, units `WantedBy=tetris-vault.target`, the locked notice
  `tetris-vault-locked.service`, `ProtectSystem=strict` + `ReadWritePaths=/srv/tetris` on every service, no swap on disk
  and `Storage=volatile` journald. The `vault/` files of this branch implement it; `tetris-verify` refuses to start the
  services when any check fails.
- Inside are seven directories, all `0700` and owned by `lucina-svc`: `data`, `mail`, `broker`, `etc`, `forward`, `cache`,
  `tmp`. TM-C016 adds **`mail`**: it is where LuciMail keeps its account files and OAuth grants, which until now sat in
  `/data/lucina/mail` on Juno's plain disk. Nothing else may live outside the container, and `tetris-verify` checks the
  mode and the owner of all seven (one that drifted fails by name).

Preflight on tetris (read-only; **all must pass**):

```sh
sudo modprobe dm_crypt && echo "dm_crypt ok"     # expected ok: CONFIG_DM_CRYPT=y
sudo modprobe loop     && echo "loop ok"          # expected ok: CONFIG_BLK_DEV_LOOP=y
grep -m1 -o -w aes /proc/cpuinfo || echo "NO aes: tetris-create switches to adiantum by itself"
command -v cryptsetup mkfs.ext4 fallocate chattr runuser loginctl || echo "install: sudo apt install cryptsetup e2fsprogs util-linux"
systemd-run --user -p ProtectSystem=strict -p ReadWritePaths=/tmp -P true && echo "sandbox ok"
free -h; df -h /dev/sdc82                         # confirm ~6.9 GiB RAM and the free space before sizing
```

Once created (`cd deploy/tetris/vault && sudo sh tetris-create`, or `sudo VAULT_SIZE=64G sh tetris-create`; the
passphrase is typed only at the prompts, and copies off `/root/tetris-vault.header` go to offline storage and then are
shredded — see the surya README for the exact sequence) the owner unlocks after every restart with `sudo tetris-unlock` and
locks with `sudo tetris-lock`. `tetris-create` installs `tetris-unlock`, `tetris-lock`, `tetris-verify` and
`tetris-receive` into `/usr/local/sbin/` as it goes.

## Pushing binaries and the standing path

As with surya: the push key pair is made **on nezopt** (`ssh-keygen -t ed25519 -N '' -C nezopt-tetris-push -f
~/.ssh/tetris-push`), only its **public** half goes to tetris, in a root-owned `authorized_keys.d/lucina-svc` line with
`restrict`, `from=NEZOPT_TAILNET_IP`, `command="/usr/local/sbin/tetris-receive"`. `install-binary.sh` on nezopt checks the
build marker against `HEAD`, asks `deploy-guard check` again, and pushes one binary over ssh as the stdin of that forced
command; `tetris-receive` accepts exactly `install <name> <sha256> <commit>` for the named binaries, keeps `.prev`, moves
the new one in, restarts the unit and **fails unless it is active** (and, for diagnostics, unless `127.0.0.1:8794/health`
answers). The `SURYA_PUSH_HOST` pattern is
reused as `TETRIS_PUSH_HOST` (default alias `tetris-push`). **Whoever holds the push key can run any aarch64 binary as
`lucina-svc`** — that is why the key lives on nezopt and `lucina-svc` is unprivileged. `tetris-receive` lists the ten
accepted names and, for `lucina-rs`, installs the pushed `lucina` bytes as `/home/lucina-svc/.local/bin/lucina-rs`, the
name the unit runs (see the two recipe differences above); the standalone-crate paths of instagram/pixiv are a nezopt-side
build concern, not a receiver one.

`lucimail` is the tenth name, and the only one with no row, no recipe and no unit: it is not built from this tree. The
owner puts its aarch64 binary on nezopt and pushes it as the stdin of the same forced command, by hand:

```sh
sha=$(sha256sum lucimail | cut -d' ' -f1)
ssh tetris-push "install lucimail $sha <40-hex-commit>" < lucimail     # commit: where the binary came from, recorded not checked
```

The receiver writes it to `/home/lucina-svc/.local/bin/lucimail`, keeps `.prev` and records `.deployed` exactly like every
other name, and stops there: it restarts nothing, because there is no `lucimail.service`. The mail tools run it as a child
process, so a locked vault can neither fail a mail push nor leave a stale one running — and the server that calls it picks
the new program up when that unit next starts, which is why the mail move happens in the same wave as `lucina-rs` and its
unit is restarted once by hand.

nezopt already has the owner's standing login into the phone. The ACL grants nezopt one port on tetris,
`TETRIS_SSH_PORT`, and that port serves the phone's whole sshd, so the login account is reachable over it as well: nezopt
stays a standing path into tetris beyond the push key, the same trade-off the surya README spells out under "nezopt
already has a standing path". The narrower option — a second sshd for `lucina-svc` only, on a port of its own, with no rule
that can reach the login account — is the owner's call before the snippet is loaded, and `TETRIS_SSH_PORT` is never 22
either way.

## Exposure (templates applied by nobody)

Mirror `deploy/surya/exposure/` with `surya` → `tetris`, `tag:surya` → `tag:tetris`:
- Qwen gateway `nezopt:11436` and media public API `nezopt:8830` (both key-protected): ACL gives `tag:tetris` exactly
  those two ports; the service's own key still applies.
- Postgres `127.0.0.1:5432` and Honcho `127.0.0.1:8000` (loopback only on nezopt): reached from tetris over the forward
  user on a **second sshd** on nezopt (`FORWARD_SSH_PORT`, any free port but 22), `tetris-forward.service` on tetris binds
  `127.0.0.1` only. The forward key pair is made **on tetris, in the encrypted storage**; only `id_ed25519.pub` leaves it.
- Inbound to tetris, two sources and nothing else: **p1 → the eight service ports of the plan** (one ACL rule per wave, the
  table below) and **nezopt → `tag:tetris:TETRIS_SSH_PORT`** (the push). **No Tailscale SSH** for the tag; the nftables
  fence on nezopt drops everything from tetris to nezopt but the forward port.

  | Port | Service | Wave | Why p1 must reach it |
  |---|---|---|---|
  | `8794` | `lucina-diagnostics` | 1 | p1's Caddy proxies the diagnostics API there (`deploy/lucina-diagnostics/Caddyfile.p1`) |
  | `8840` | `secretary-maps` | 1 | p1's maps upstream (`X-Maps-Upstream-Key`) |
  | `8870` | `secretary-nclient` | 1 | p1's reader-plugin proxy (`deploy/secretary-nclient/Caddyfile.snippet`) |
  | `8871` | `secretary-instagram` | 2 | p1's instagram proxy (`deploy/secretary-instagram/Caddyfile.snippet`) |
  | `8872` | `secretary-pixiv` | 2 | p1's pixiv proxy (`deploy/secretary-pixiv/Caddyfile.snippet`) |
  | `8790` | `lucina-rs` (the `lucina` binary) | 3 | p1's main server proxy |
  | `8800` | `secretary-server` | 4 | p1's Caddy proxies `getsecretary.tech` to the app gateway, wherever it runs |
  | `8810` | `secretary-mcp` | 4 | p1's Caddy proxies `/mcp`, `/oauth/*` and `/.well-known/oauth-*` to the MCP (`deploy/Caddyfile.mcp`) |

  Wave 1 needs all three of its ports from the first day: step 6 of a wave repoints p1's upstreams, and an ACL that only
  carried 8794 would cut maps and nclient off at that moment. A rule reaches nothing until its service listens on tetris,
  so the wave 2, wave 3 and wave 4 rules are inert the day the snippet is loaded; the owner who wants strictly one wave at a
  time leaves out the rules of the waves not in force (and adds them back with their wave, in a reviewed commit).
- **`TETRIS_SSH_PORT` is never 22.** It is the port of the sshd that takes the push key, and the `tests` block below denies
  `tag:tetris:22` to p1 and to nezopt alike — a policy with 22 filled in can not be saved. The sshd on tetris therefore
  listens on a port of its own (`exposure/tetris-sshd-push.conf` is a Match block of it, never the standard port).
- The ACL `tests` block asserts `tag:tetris -> nezopt:22` is denied, that p1 gets exactly the eight ports above and no SSH,
  and that nezopt gets `TETRIS_SSH_PORT` only. Check the rest of the policy for any broad rule (`*:*`,
  `autogroup:member`) that would already cover `tag:tetris`.

## Order of steps and rollbacks

Steps 0 then the waves. Each step ends with its check; do not start the next before it passes. Rolling back a step never
needs a later step undone, because later steps are not started.

### Step 0: prepare, move nothing

1. Build deploy-guard **from this branch** — the parser change that reads a tetris state column is TM-C001, already in it —
   and have the coordinator **install the new deploy-guard on nezopt**. Only then can this branch pass the "installed
   deploy-guard reads targets.tsv" gate and merge. (Merging before that install is correctly refused: the binary that sits
   on nezopt was built before the tetris rows existed and cannot parse this `targets.tsv`.)
2. Merge this change: the `deploy-guard` source and the `deploy/tetris/` files (`install-binary.sh`, `tetris-receive`,
   `vault/`, `exposure/`, `test-tetris.sh`) are one branch. Still inert: every tetris row is `disabled`.
3. tetris: preflight (above), `cd vault && sudo sh tetris-create` (or `sudo VAULT_SIZE=64G sh tetris-create`),
   `tetris-unlock`, journald `Storage=volatile`, no disk swap.
4. tetris: make the forward key pair in the encrypted storage; copy only the public half to nezopt. nezopt: make the push
   key pair; copy only its public half to tetris; install the push sshd block and the one-line `authorized_keys`.
5. tetris: register the broker's own machine identity (read-only on one Infisical `tetris` folder).
6. nezopt: create the forward user and its second sshd from `exposure/`; load the nftables fence.
7. Tailscale admin: tag tetris `tag:tetris`, merge the ACL snippet (its `tests` must pass before saving). Add `tetris` to
   the lucina-agentd hosts table so `lagent deploy` can reach it.
8. nezopt: confirm the Qwen gateway (11436) and media API (8830) listen on nezopt's tailnet address and require their key.
9. Check, with nothing running yet: from tetris, `curl` the two key-protected ports **without** a key (refused), connect to
   nezopt 22 and 5432 (time out; 22 denied by the ACL); from nezopt `ssh tetris-push "install other"` (refused),
   `ssh tetris-push id` (prints the refusal, not an id), and `ssh -N` the forward by hand (opens only 5432 and 8000). The
   `nft list table inet tetris_fence` counters rise on a dropped probe from nezopt.

Rollback: nothing is live. Remove the ACL snippet, `sudo nft delete table inet tetris_fence`, stop and delete the second
sshd and the forward user, delete nezopt's push key and its `~/.ssh/config` host; on tetris remove the push sshd block and
`authorized_keys.d/lucina-svc`, reload sshd, `sudo tetris-lock`; to remove the container **copy anything to keep off the
phone first** (it is unrecoverable once gone), then `sudo rm /var/lib/tetris-vault/vault.img` and its fstab line.

### A wave, step by step (diagnostics shown; the other six follow the same shape, and secretary-server and secretary-mcp take wave 4's three differences)

For each runtime, one at a time:

1. Switch `<name>-tetris` to `enabled` (reviewed commit to main).
2. tetris, **before the first deploy**: install the unit (adapt the nezopt unit; `EnvironmentFile`s and data dir under
   `/srv/tetris`, bind `127.0.0.1:<port>,TETRIS_TAILNET_IP:<port>`) with `10-vault.conf` + `20-sandbox.conf`,
   `WantedBy=tetris-vault.target`, `daemon-reload` and `enable`, **not** start (no binary yet). Wave 4 adapts **p1's**
   unit instead, and it becomes a `lucina-svc` user unit there too: nothing on tetris runs as root or as a named account.
   With storage unlocked,
   the owner copies old data in by hand over their own ssh session into `/srv/tetris/data/<name>/` (the push key cannot carry
   data). For maps/instagram/pixiv check free space first (`df /srv/tetris`) — caches are large.
3. nezopt, once, **the baseline record**: a runtime with no ledger entry is refused by `deploy-guard check` (exit 3), so
   the first deploy cannot start. From a clean detached checkout of `origin/main`, take the merge lock and record main's
   tip with `--bootstrap` and a note that it is a baseline, not a deployment (exact commands in `deploy/surya/README.md`,
   step 1.3, with the runtime renamed). If the deploy never happens, delete the ledger file and the tag by hand.
4. `lagent deploy <name>-tetris --note "first tetris deploy"`: lock → `deploy-guard check` → recipe build → `install-binary.sh`
   (pushes, restarts the unit, fails unless active and health answers) → only then `record`.
5. Check `/health` on tetris loopback, and the named port from p1.
6. p1: point the relevant Caddy upstream at tetris instead of nezopt (`deploy/lucina-diagnostics/Caddyfile.p1`,
   `deploy/secretary-nclient/Caddyfile.snippet`, `deploy/secretary-instagram/Caddyfile.snippet`,
   `deploy/secretary-pixiv/Caddyfile.snippet`; maps via its `X-Maps-Upstream-Key` upstream; wave 4 repoints **two** proxies —
   the `reverse_proxy 127.0.0.1:8800` line of `deploy/Caddyfile.p1` and the `@lucina_mcp` handler of `deploy/Caddyfile.mcp` at
   `:8810`, both to the phone), `caddy reload`.
7. Keep the nezopt copy running **one week** as the fallback; then stop it. Wave 4 keeps **p1's** copy instead, and the
   mail program has no copy anywhere — its fallback is Juno's own, untouched until the week is up.

**Rollback (per service):** repoint p1's Caddy back to nezopt and reload (one line); the nezopt copy never stopped during
the window, so nothing else is needed. Reports/data written on tetris in the meantime are copied back by hand.

### Wave 1 — diagnostics, maps, nclient

Same as the generic steps. Note (from `deploy/surya/README.md`): with the ACL as decided, tetris has no route to p1, so a
failing tetris unit is **silent** until the owner decides an alert path (an ACL rule tetris→p1 on one port, or a relay
through nezopt); do not treat wave 1 as done on alerts alone, and do not stop the nezopt copy on an alert basis.

### Wave 2 — instagram, pixiv, proactive

- instagram/pixiv: build via `--manifest-path` + `--target-dir` (see the recipe note); their env examples are
  `deploy/secretary-instagram/instagram.env.example`, `deploy/secretary-pixiv/pixiv.env.example` (ports 8871 / 8872).
  Save-to-Lucina/media-stream paths must point at where those still run (nezopt) until wave 3.
- proactive: needs the Postgres (5432) and Honcho (8000) forward from step 0 exercised first. Uses
  `GROCERY_DATABASE_URL`, `LUCINA_PROACTIVE_DATABASE_URL`, `HONCHO_API_KEY` against `127.0.0.1:5432`/`:8000` on tetris.

### Wave 3 — lucina-rs, and LuciMail with it

Move `lucina-rs` (the `lucina` binary from `lucina-server`) once every backend it calls already lives on tetris and is
reachable on tetris's loopback / tailnet. Repoint `LUCINA_SECRETARY_SERVER_URL` and the per-backend upstream URLs in
the tetris copy of `lucina.env` (placed by hand in `/srv/tetris/etc`, or via the broker) at the tetris instances. Apply the
`lucina` vs `lucina-rs` install-name mapping noted above. Rollback: repoint p1's Caddy and the app base URLs to the nezopt
`lucina-rs`, which keeps running as the fallback for the week.

LuciMail moves in this wave, because the only thing that calls it is that server. It comes off **Juno** — where the
program is `~/.local/bin/lucimail` and its accounts and OAuth grants are `/data/lucina/mail`, on an unencrypted disk —
and onto tetris:

1. the program goes to `/home/lucina-svc/.local/bin/lucimail` with the by-hand push above: no row, no recipe, no restart;
2. its state goes to `/srv/tetris/mail`, on the encrypted container. The owner copies `/data/lucina/mail` there over their
   own ssh session while the vault is unlocked, then `chmod -R go-rwx /srv/tetris/mail` (the directory is already
   `0700 lucina-svc`, from `tetris-create`), and checks the accounts answer with `lucimail capabilities`;
3. the tetris `lucina.env` names the local program and the vault directory,
   `LUCINAMAIL_BIN=/home/lucina-svc/.local/bin/lucimail` and `LUCINAMAIL_DIR=/srv/tetris/mail`
   (`LUCIMAIL_BIN` / `LUCIMAIL_DIR` are the same two knobs under the newer names), and **leaves the ssh one unset**
   (`LUCINAMAIL_SSH`, `LUCIMAIL_SSH`): that unset is the whole of the move, the server runs the program itself instead of
   asking Juno to run it;
4. the unit restarts once, by hand (`systemctl --user restart lucina-rs.service`), because a command line tool has no unit
   of its own to restart;
5. Juno is emptied only after the week: its `/data/lucina/mail` shredded and its `lucimail` removed. The grants themselves
   stay valid (the same Google accounts), so nothing needs re-authenticating; revoking them is the fallback if the phone
   is lost.

Rollback of the mail half, while Juno still holds its copy: set the ssh knob back to Juno's alias in `lucina.env`, restart
`lucina-rs.service`, and the tools shell out as they do today.

### Wave 4 — secretary-server and secretary-mcp, the public gateway and the MCP

Wave 4 moves **both** services p1 fronts on `getsecretary.tech`: the app gateway `secretary-server` (`:8800`) and the remote
MCP `secretary-mcp` (`:8810`, `deploy/MCP.md`). The iOS, web and desktop clients dial `https://getsecretary.tech/v1/...`,
Claude Code, ChatGPT and Grok dial `https://getsecretary.tech/mcp`; p1's Caddy terminates TLS for the whole site and points
two handlers at the two ports — the catch-all `reverse_proxy 127.0.0.1:8800` (`deploy/Caddyfile.p1`,
`deploy/secretary-server.service`) and the `@lucina_mcp` handler for `/mcp`, `/oauth/*` and `/.well-known/oauth-*`
(`deploy/Caddyfile.mcp`). TM-C016 made `secretary-server-tetris` the eighth tetris row and LA-C141 adds
`secretary-mcp-tetris` as the ninth; these are the two rows whose other half runs on **p1** rather than nezopt. Three things
are different from waves 1-3 because of that:

- each row's closure is its service's own paths plus `deploy/tetris`, and each recipe is the aarch64 `cargo zigbuild` of the
  same package the p1 recipe builds for musl (`[deploy.secretary-server]` and `[deploy.secretary-mcp]` stay as they are
  until the week is up);
- the ACL gains the phone's `8800` and `8810` (in one wave-4 rule), because both proxy hops now cross the tailnet instead of
  p1's loopback. They are the only public-facing ports of the plan: every other port on tetris is reached by p1's Caddy for
  a named upstream, and nothing on the phone listens outside `127.0.0.1` and the tailnet;
- the fallback is not a copy on nezopt — it is **p1's own running units**, untouched, and Caddy's two `reverse_proxy` lines,
  one edit each away.

Steps, in the shape of a wave: switch `secretary-server-tetris` and `secretary-mcp-tetris` to `enabled` (reviewed commit),
install both units on tetris as `lucina-svc` user units named `secretary-server.service` and `secretary-mcp.service` with
`10-vault.conf` + `20-sandbox.conf` and `WantedBy=tetris-vault.target`. The gateway binds
`127.0.0.1:8800,TETRIS_TAILNET_IP:8800`. The MCP binds the tailnet address only — `SECRETARY_MCP_BIND=TETRIS_TAILNET_IP:8810`
— because the only caller of `/mcp` is Caddy on p1; `127.0.0.1:8810` on tetris would be a second door nothing uses. Then
`lagent deploy secretary-server-tetris` and `lagent deploy secretary-mcp-tetris` (each builds, pushes, restarts, fails unless
active); then move what they hold, by hand and while the vault is unlocked, because the push key carries binaries and not
data — the state directory p1 keeps as `StateDirectory=secretary` (the device list and the session store) goes to
`/srv/tetris/data/secretary-server/`. The MCP's store is **not** a system `StateDirectory`: these are `lucina-svc` user units
sandboxed by `10-vault.conf` + `20-sandbox.conf` (`ProtectHome=read-only`, `ReadWritePaths=/srv/tetris`), so it is pointed at
its files with `SECRETARY_MCP_DATA_DIR=/srv/tetris/data/secretary-mcp` (its `tokens.json`, `oauth.json` and token files are
`lucina-svc:lucina-svc 0600`), and both env files go to `/srv/tetris/etc`.

`secretary-mcp` on tetris still fronts the same gateway, now on the same phone, so its env points the MCP at the app's
loopback — `SECRETARY_MCP_BACKEND_URL=http://127.0.0.1:8800`, the backend device token under
`SECRETARY_MCP_BACKEND_TOKEN_FILE`, and the same-phone service tokens under `SECRETARY_MCP_AGENTS_TOKEN_FILE` (the `agent_*`
tools) and `SECRETARY_MCP_SERVICE_TOKEN_FILE` (`gym_summary`) where they are wanted. Because `SECRETARY_MCP_BIND` is a single
address and nothing listens on the phone's `127.0.0.1:8810`, `secretary-server` reads the MCP's client list over the tailnet:
`SECRETARY_MCP_STATUS_URL=http://TETRIS_TAILNET_IP:8810/internal/status` (that endpoint is not behind the `/mcp` host filter,
only behind its own bearer token). The `diagnostics_*` tools follow the same logic — `lucina-diagnostics` moved to this phone
in wave 1, so on tetris they read the phone's own instance, `SECRETARY_MCP_DIAGNOSTICS_URL=http://127.0.0.1:8794` with
`SECRETARY_MCP_DIAGNOSTICS_TOKEN_FILE` (the phone's copy of the diagnostics service token); `tag:tetris` is never granted
`nezopt:8794`. `SECRETARY_MCP_TRUST_PROXY=1` and `SECRETARY_TRUST_PROXY` both stay set: Caddy still fronts the request and
still writes the client address into `X-Forwarded-For`, so the gateway's login rate limits and the MCP's OAuth-login limits
keep working per client and not per proxy.

Check before p1 lets go: the gateway answers on tetris loopback (`127.0.0.1:8800`), a real sign-in from the iOS app reaches
`TETRIS_TAILNET_IP:8800` from p1, and the MCP — bound to `TETRIS_TAILNET_IP:8810` alone, since `SECRETARY_MCP_BIND` parses one
address, so there is no phone-loopback `:8810` to probe — answers from p1: `curl http://TETRIS_TAILNET_IP:8810/healthz` and
`/.well-known/oauth-authorization-server` come back clean, and `curl -H 'Host: getsecretary.tech' http://TETRIS_TAILNET_IP:8810/mcp`
returns the MCP `401` challenge. The `/mcp` handler checks `Host` against `SECRETARY_MCP_ALLOWED_HOSTS` (default
`getsecretary.tech,localhost,127.0.0.1`) — that is why the raw-address probe needs the header: repointed, p1's Caddy forwards
`Host: getsecretary.tech` unchanged, so the live path needs no allowlist edit, and only a pre-cutover test hitting the tailnet
IP for `/mcp` either passes `-H 'Host: getsecretary.tech'` as above or adds `TETRIS_TAILNET_IP` to
`SECRETARY_MCP_ALLOWED_HOSTS` for the window (drop it again before the switch). `/internal/status` is not subject to that
`/mcp` host filter, so `SECRETARY_MCP_STATUS_URL` works on the bare tailnet address. **The negative check**, so the MCP is not
left exposed: from a tailnet node that is **not** p1, `curl -m 3 -H 'Host: getsecretary.tech' http://TETRIS_TAILNET_IP:8810/mcp`
must fail or time out — with `SECRETARY_MCP_TRUST_PROXY=1` a stray broad rule (`*:*`, `autogroup:member`) would hand `:8810` to
any peer who could then spoof `X-Forwarded-For` past the OAuth-login limit, and this is where that is caught. Wave 3's
`lucina-rs`, the gateway and the MCP reach each other on the phone. Only when all of this passes does p1's Caddy point both
handlers at tetris — `TETRIS_TAILNET_IP:8800` for the app and `@lucina_mcp` at `TETRIS_TAILNET_IP:8810` for the MCP — and
reload; p1's own units stop a week later.

**Rollback:** one line back in each of the two Caddy handlers and `caddy reload`. Nothing else was stopped or moved in the
window, so the clients and the MCP callers are on p1 again; anything written to the phone's stores meanwhile is copied back
by hand. Revoking the MCP is by hand too: cutting the `lucina-mcp` device token on the gateway drops every MCP client, and
the MCP's own revoke commands undo its OAuth grants and service tokens (see the per-secret inventory below).

## Lucina's two computers (the last step)

Her Computer and her Phone are two `cua-spacesd` spaces, and `crates/lucina-computer-use` reads which two from the
environment (`Spaces`: `LUCINA_CUA_WORKSPACE_SPACE`, `LUCINA_CUA_ANDROID_SPACE`, and the absolute paths of the two stdio
MCP proxies `LUCINA_CUA_WORKSPACE_SHELL`, `LUCINA_CUA_ANDROID_SHELL`). Today those names mean two Docker containers on
nezopt — `local:lucina-workspace`, whose port the Cua registry resolves from `exposed_ports`, and the published Android
port. Under full tetris ownership both computers are the phone itself:

- **Lucina's Computer** — `lucina-spacesd@desktop.service`, the phone's own Wayland desktop, answering on `127.0.0.1:3211`;
- **Lucina's Phone** — Waydroid running, and `lucina-spacesd@android.service` on the Android side of it, answering on
  `127.0.0.1:3213`.

```
LUCINA_CUA_WORKSPACE_SPACE=direct:127.0.0.1:3211      # her Computer: the phone's own desktop
LUCINA_CUA_ANDROID_SPACE=direct:127.0.0.1:3213        # her Phone: the Waydroid container on it
```

A `direct:127.0.0.1:<port>` space needs no registry and no container: the space id *is* the address, so
`machine_url` answers it from the name alone and the live-view socket is that port on the phone's loopback, which p1
already proxies the way it proxies the desktop now. This step has **no row and no recipe** — `cua-spacesd` and Waydroid are
not built from this tree, and `tetris-receive` does not take them: nothing is pushed. The owner enables the two units on
tetris, sets the two names in `/srv/tetris/etc/lucina.env`, points the two `..._SHELL` names at the phone's own copies of
the proxy scripts, and restarts `lucina-rs.service`. Each proxy refuses to start unless its daemon's socket exists, and
exposes only the one space named on its command line, so a wrong name fails there rather than reaching elsewhere.

Doing it: enable Waydroid and the two `lucina-spacesd@` units (they hang off `tetris-vault.target` like every other
service, so they do not start while storage is locked), check both spaces answer on the phone, repoint the four names,
restart `lucina-rs.service`, and check her Computer and her Phone from the app. **Then stop nezopt's two containers** and
keep them stopped for the week; `docker rm` and the image prune are the last thing done in the whole plan, once nothing
calls them. Watch memory rather than disk: Waydroid and a desktop session on top of the backends is the first step of this
plan that is not disk-bound, so `free -h` with both units up decides whether Android stays or goes back to nezopt.

**Rollback:** unset the two space names (their defaults are nezopt's containers), restart `lucina-rs.service`,
`docker start` the two containers. Nothing on the phone is undone: its own desktop simply stops being called.

## Per-secret inventory (names only; values never written down)

| Secret (name) | Used by | Lives on tetris at | Reaches tetris by | If tetris is lost |
|---|---|---|---|---|
| `TETRIS_MACHINE_IDENTITY_TOKEN` (tetris broker) | broker | `/srv/tetris/broker` | owner, by hand | revoke the identity in Infisical |
| forward private key (`tetris-forward`) | `tetris-forward.service` | `/srv/tetris/forward/id_ed25519` | made on tetris | delete nezopt `authorized_keys.d/tetris-fwd` line |
| Qwen gateway key (name per `lucina.env`) | anything calling 11436 | `/srv/tetris/etc` | broker | rotate first (reachable on tailnet) |
| media public API key (name per `lucina.env`) | anything calling 8830 | `/srv/tetris/etc` | broker | rotate first |
| `LUCINA_DIAGNOSTICS_GATEWAY_TOKEN_FILE`, `LUCINA_DIAGNOSTICS_SERVICE_TOKEN_FILE`, `LUCINA_SECRETARY_SERVICE_TOKEN_FILE`, `TELEGRAM_BOT_TOKEN_LUCINA_FILE` | lucina-diagnostics | `/srv/tetris/etc` | broker / by hand | rotate (and revoke Telegram at BotFather) |
| `MAPS_UPSTREAM_KEY_FILE`, `MAPS_GOOGLE_KEY_FILE`, `MAPS_GOOGLE_IOS_KEY_FILE`, `MAPS_GOOGLE_WEB_KEY_FILE` | secretary-maps | `/srv/tetris/etc` | broker (`sync-google-key.sh` is nezopt-side) | rotate on p1 + Google Cloud |
| `NCLIENT_GATEWAY_SECRET_FILE`, `NCLIENT_SIGNING_KEY_FILE` | secretary-nclient | `/srv/tetris/etc` | broker | rotate; clients re-pin |
| instagram session/cookie + cache signing key (names per `instagram.env`) | secretary-instagram | `/srv/tetris/etc` | broker | rotate/reissue |
| pixiv session + cache signing key (names per `pixiv.env`) | secretary-pixiv | `/srv/tetris/etc` | broker | rotate/reissue |
| `GROCERY_DATABASE_URL`, `LUCINA_PROACTIVE_DATABASE_URL` (Postgres role passwords), `HONCHO_API_KEY` | lucina-proactive, lucina-rs | `/srv/tetris/etc` | broker | change the roles' passwords |
| LuciMail account files and the OAuth grants inside them (names only; the values are in the files) | `lucimail`, run by lucina-rs | `/srv/tetris/mail` (0700, the vault) | owner, by hand from Juno's `/data/lucina/mail` | revoke the grants at the provider; the phone holds the only copy after the week |
| the gateway's own signing/session store (names per its env file) | secretary-server | `/srv/tetris/etc`, state under `/srv/tetris/data` | broker / by hand | rotate the signing keys; every device pairs again |
| `SECRETARY_MCP_BACKEND_TOKEN_FILE`, `SECRETARY_MCP_STATUS_TOKEN_FILE`, `SECRETARY_MCP_AGENTS_TOKEN_FILE`, `SECRETARY_MCP_SERVICE_TOKEN_FILE`, `SECRETARY_MCP_DIAGNOSTICS_TOKEN_FILE`, the OAuth-grant stores (`tokens.json`, `oauth.json`) | secretary-mcp | `/srv/tetris/etc`, state under `SECRETARY_MCP_DATA_DIR` = `/srv/tetris/data/secretary-mcp` | broker / by hand | revoke the `lucina-mcp` device token (cuts every MCP client) and the MCP's own OAuth grants |
| the two Cua space credentials (her Computer, her Phone) | `lucina-spacesd@desktop`, `lucina-spacesd@android`, the live view | `/srv/tetris/etc` | owner, by hand | revoke both space credentials, and the two units answer nothing |

No plaintext copy of `lucina.env` goes to tetris: services get single secrets through the broker
(`infisical-broker exec ... --env NAME=secret://...`, the `deploy/lucina-memo/70-infisical.conf` pattern) or files the owner
places by hand in `/srv/tetris/etc`.

## Revocation procedure (tetris lost, stolen or suspect), in this order

1. **Cut the node**: Tailscale admin, disable and delete tetris. Everything below is defence in depth after this.
2. **Close the forward on nezopt**: empty `/etc/ssh/authorized_keys.d/tetris-fwd`, `sudo pkill -u tetris-fwd`,
   `sudo usermod -L tetris-fwd`, `sudo systemctl reload ssh`.
3. **Keep the fence**: `nezopt-tetris-fence.nft` stays loaded (it drops the old address); remove the `tag:tetris` ACL lines.
4. **Rotate what the tailnet could reach**, most exposed first: the Qwen gateway key, the media API key, then the Postgres
   role passwords and the Honcho key (reachable through the forward).
5. **Revoke the broker's machine identity** in Infisical and rotate every secret in its one tetris folder.
6. **Rotate the per-service secrets** from the inventory (diagnostics tokens, maps/instagram/pixiv keys, nclient secrets,
   Telegram token, the LuciMail OAuth grants, the gateway's own signing keys, the MCP's backend device token and its OAuth
   grants, the two Cua space credentials).
7. **p1**: repoint the Caddy proxies for every moved service back to nezopt (the nezopt copies were kept as fallback) — and
   for `secretary-server` and `secretary-mcp` back to **p1's own units**, because wave 4's fallback is p1 itself and never
   was nezopt.
8. **Wipe tetris** when back in hand: copy anything still needed **off the phone first** (erase is final), then
   `sudo cryptsetup luksErase /var/lib/tetris-vault/vault.img`, then reinstall. Also delete the push key pair on nezopt
   (`~/.ssh/tetris-push*`) and its `~/.ssh/config` host. The two computers go with it — `/srv/tetris/mail` included, which
   is why its grants are revoked at step 6 — and her Computer and her Phone come back on nezopt by unsetting the two
   `LUCINA_CUA_*_SPACE` names and starting the two containers again, which were only ever stopped.
9. **Look back**: nezopt `journalctl -u ssh` for `tetris-fwd` and `nft list table inet tetris_fence` counters for the
   window, then record the incident (`ops_record`).

## Open points and what the owner must do by hand

- **Installing the new deploy-guard on nezopt is the hard prerequisite** to this branch merging: the parser change it needs
  is TM-C001, in this branch, so what is owed is the build and the coordinator's install of it (and the `lucina-agentd`
  hosts entry, before any `lagent deploy <name>-tetris`).
- **`tetris-receive` binary-name mapping is done, not open**: `install-binary.sh` maps `lucina-rs-tetris` to the `lucina`
  binary its recipe builds (marker `lucina.built-from`) and sends it under the unit name, and `tetris-receive` writes those
  bytes to `/home/lucina-svc/.local/bin/lucina-rs` — the name `deploy/lucina-rs.service` runs. No unit file is edited.
  `test-tetris.sh` pins both ends (a decoy `release/lucina-rs` built from another commit must not be the one pushed).
- **Standalone crates**: instagram/pixiv are built where their absolute path deps exist (nezopt), from
  `--manifest-path crates/<name>/Cargo.toml` with `--target-dir "${CARGO_TARGET_DIR:-target}"`, which is the directory
  `install-binary.sh` reads (`$CARGO_TARGET_DIR`, else the repo's own `target`); `test-tetris.sh` checks the recipe and the
  pusher against each other.
- **Ports**: reuse the service ports — `8794` lucina-diagnostics, `8840` secretary-maps, `8870` secretary-nclient,
  `8871` secretary-instagram, `8872` secretary-pixiv, `8790` lucina-rs, `8800` secretary-server, `8810` secretary-mcp — the
  first seven bound `127.0.0.1,TETRIS_TAILNET_IP`, while `secretary-mcp` binds `TETRIS_TAILNET_IP:8810` alone
  (`SECRETARY_MCP_BIND` parses a single `SocketAddr`, and `secretary-server` reaches it at that address for
  `/internal/status`); the exact alert/diagnostics path to p1 is undecided (same open item as surya step 1). The
  ACL grants p1 exactly these eight. Of them only `8800` and `8810` are public-facing, and they are public only through p1's
  Caddy: no client reaches the phone directly, and no certificate moves there either.
- **`lucimail` is pushed, never deployed**: it has no row and no recipe (it is not built from this tree), so
  `install-binary.sh` refuses it and the by-hand `ssh tetris-push "install lucimail <sha256> <commit>"` is the only path.
  Its `.deployed` record names the commit it came from, and nothing checks that against `HEAD` — the owner's build does.
  Whoever maintains the program on Juno today must be told where it lives after wave 3.
- **Her two computers are not runtimes either**: `lucina-spacesd` and Waydroid are the phone's own software, so the last
  step changes no deploy file at all. What is open about it is memory, not plumbing — a Wayland desktop and a Waydroid
  container beside nine backends on 6.9 GiB — and the answer decides whether Android follows the desktop to tetris or
  stays a container on nezopt.
- **The gateway and the MCP are the two rows that move a public service**: p1 is the fallback for their week instead of
  nezopt, and neither the app URLs nor `https://getsecretary.tech/mcp` ever change. What is owed before wave 4 is a decision
  on the session/device store: it moves by hand into `/srv/tetris/data`, so every device stays paired; a re-pair instead
  would be the cleaner cutover and is the owner's call. The MCP has the same decision for its OAuth grants and service
  tokens, which move the same way so no client has to reauthorize.
- `FORWARD_SSH_PORT` (second sshd on nezopt, not 22) and `TETRIS_SSH_PORT` (tetris's own sshd, **never 22**) are chosen by
  the owner.
- **The ACL grows one rule against "inbound only from p1"**: `nezopt -> tag:tetris:TETRIS_SSH_PORT`, without which nezopt
  cannot push. If the owner refuses it, binaries must reach tetris another way; the rest of the plan is unchanged.
- Moving existing data to tetris needs a path the push key does not give: the owner does it by hand while storage is unlocked.
- The ACL `tests` and the `nft -c` check can only be run by the owner (no Tailscale or nft access from this change).
