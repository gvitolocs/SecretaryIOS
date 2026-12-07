# tetris: moving Lucina's offloaded backends off nezopt (plan TM-C004, files TM-C002..C008)

**Status: the plan, the scripts it assumed, and inert config. Nothing here is installed, loaded, built or run by anybody.**
`deploy/tetris/` holds this README, `install-binary.sh`, `tetris-receive`, `vault/`, `exposure/` and `test-tetris.sh`, and
the `deploy-guard` change that reads the tetris rows is in this branch too. Every command below is for the owner to run by
hand, on the host it names. No key, token, passphrase or value is in any file here or any row of `deploy/targets.tsv`:
placeholders are written in capitals (`TETRIS_TAILNET_IP`, `NEZOPT_TAILNET_IP`, `PUBLIC_KEY_BASE64_PLACEHOLDER`,
`FORWARD_SSH_PORT`, `TETRIS_SSH_PORT`, ...), and the vault passphrase is typed at cryptsetup's prompts and written nowhere.

The seven `<name>-tetris` rows in `deploy/targets.tsv` are **disabled** and the seven `[deploy.<name>-tetris]` recipes in
`.lucina/pipeline.toml` mirror the `<name>-surya` ones. They change no behaviour: the nezopt runtime of every one of these
binaries keeps building and deploying on nezopt until its row is switched on.

## Why tetris and not surya

surya (the aarch64 phone behind the `<name>-surya` rows, `deploy/surya/README.md`) has about **4.8 GiB free** on its loop
root: enough to prove the offload path with the four lightest services, not enough to host the whole backend set with room
to grow. The `<name>-surya` rows therefore **stay disabled and unused**; surya stays dedicated to the command-line workers
that already run on it. tetris is a bigger phone with real free disk, so the backends go there instead.

## The machines

| Host | What it is | What stays / moves |
|---|---|---|
| **tetris** | CMF Phone 1, **native aarch64 Debian 13.8**, glibc 2.41, 8-core (A55 + A78), **6.9 GiB RAM**, **100 GiB free** on `/dev/sdc82`. Vendor kernel already has `CONFIG_DM_CRYPT=y` and `CONFIG_BLK_DEV_LOOP=y`. Builds nothing, pulls nothing; nezopt pushes binaries over ssh. | target for the offloaded backends (waves below) |
| **nezopt** | x86_64 AI/GPU server and **build host**: `llama-server`, `lucina-notebooks-embed`, `lucina-memo` (Whisper), `lucina-media` (ML), `lucina-com3d2`, `lucina-agentd`. Builds every tetris binary with `cargo zigbuild` and pushes it. | keeps a **fallback copy** of each moved service running through cutover; the ML/GPU/agentd work never moves (needs the GPU / is the builder) |
| **p1 / p2** (Oracle) | the public Caddy edge and the always-on front: `secretary-server`, `secretary-mcp`, `lucina-otp-relay`. | **repoints its Caddy upstreams and env URLs wave by wave** at tetris; one-line rollback per wave. Nothing is built or served from the backends here |
| **lubmi** | VPN / Mysterium exit and the **Infisical** server. | **unchanged** by this plan; secrets keep their home there |
| **surya** (surya-debian) | the first offload phone, CLI workers only. | **no backends moved here** (see above); its `-surya` rows stay disabled |

## The waves

Each wave is one service group: enable its rows, build + push, verify, repoint p1/nezopt, keep the nezopt copy as fallback
for one week, then stop it. Waves run in order; do not start a wave before the previous one has settled.

| Wave | Runtimes (`-tetris`) | Binary (cargo package) | Why this order |
|---|---|---|---|
| **1** | `lucina-diagnostics-tetris`, `secretary-maps-tetris`, `secretary-nclient-tetris` | `lucina-diagnostics`, `secretary-maps`, `secretary-nclient` | stateless-ish, independent, already proven on the surya path; a self-contained first move |
| **2** | `secretary-instagram-tetris`, `secretary-pixiv-tetris`, `lucina-proactive-tetris` | `secretary-instagram`, `secretary-pixiv`, `lucina-proactive` | media plugins (own cache, disk-hungry) and proactive (needs the Postgres/Honcho forward from step 0) |
| **3** | `lucina-rs-tetris` (+ LuciMail Gmail/API forwarding) | `lucina` (package `lucina-server`) | the main Lucina server itself, last, once every backend it calls is already on tetris and reachable |

## What is here, and what is still owed

The files the plan assumed are **in this branch**, and they are inert: none is installed, loaded, built or run by anybody,
and every tetris row of `deploy/targets.tsv` is `disabled`.

| File | Where it lives | Modelled on | What it does |
|---|---|---|---|
| `install-binary.sh` | `deploy/tetris/install-binary.sh` | `deploy/surya/install-binary.sh` | on nezopt: asks the guard again, ties the bytes to the build marker, pushes one binary as the stdin of the forced command |
| `tetris-receive` | `deploy/tetris/tetris-receive` → `/usr/local/sbin/tetris-receive` on tetris (installed there by `vault/tetris-create`) | `deploy/surya/surya-receive` | the ONE command the push key may run: install one of the seven, keep `.prev`, restart, fail unless active (and `/health` for diagnostics) |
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

The recipes mirror `*-surya`, but two of the seven can not be a literal copy because the binary name is not the runtime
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
`lucina-svc`** — that is why the key lives on nezopt and `lucina-svc` is unprivileged. `tetris-receive` lists the seven
accepted names and, for `lucina-rs`, installs the pushed `lucina` bytes as `/home/lucina-svc/.local/bin/lucina-rs`, the
name the unit runs (see the two recipe differences above); the standalone-crate paths of instagram/pixiv are a nezopt-side
build concern, not a receiver one.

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
- Inbound to tetris, two sources and nothing else: **p1 → the six service ports of the plan** (one ACL rule per wave, the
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

  Wave 1 needs all three of its ports from the first day: step 6 of a wave repoints p1's upstreams, and an ACL that only
  carried 8794 would cut maps and nclient off at that moment. A rule reaches nothing until its service listens on tetris,
  so the wave 2 and wave 3 rules are inert the day the snippet is loaded; the owner who wants strictly one wave at a
  time leaves out the rules of the waves not in force (and adds them back with their wave, in a reviewed commit).
- **`TETRIS_SSH_PORT` is never 22.** It is the port of the sshd that takes the push key, and the `tests` block below denies
  `tag:tetris:22` to p1 and to nezopt alike — a policy with 22 filled in can not be saved. The sshd on tetris therefore
  listens on a port of its own (`exposure/tetris-sshd-push.conf` is a Match block of it, never the standard port).
- The ACL `tests` block asserts `tag:tetris -> nezopt:22` is denied, that p1 gets exactly the six ports above and no SSH,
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

### A wave, step by step (diagnostics shown; maps/nclient/instagram/pixiv/proactive follow the same shape)

For each runtime, one at a time:

1. Switch `<name>-tetris` to `enabled` (reviewed commit to main).
2. tetris, **before the first deploy**: install the unit (adapt the nezopt unit; `EnvironmentFile`s and data dir under
   `/srv/tetris`, bind `127.0.0.1:<port>,TETRIS_TAILNET_IP:<port>`) with `10-vault.conf` + `20-sandbox.conf`,
   `WantedBy=tetris-vault.target`, `daemon-reload` and `enable`, **not** start (no binary yet). With storage unlocked, the
   owner copies old data in by hand over their own ssh session into `/srv/tetris/data/<name>/` (the push key cannot carry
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
   `deploy/secretary-pixiv/Caddyfile.snippet`; maps via its `X-Maps-Upstream-Key` upstream), `caddy reload`.
7. Keep the nezopt copy running **one week** as the fallback; then stop it.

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

### Wave 3 — lucina-rs and LuciMail forwarding

Move `lucina-rs` (the `lucina` binary from `lucina-server`) **last**, once every backend it calls already lives on tetris
and is reachable on tetris's loopback / tailnet. Repoint `LUCINA_SECRETARY_SERVER_URL` and the per-backend upstream URLs in
the tetris copy of `lucina.env` (placed by hand in `/srv/tetris/etc`, or via the broker) at the tetris instances. Apply the
`lucina` vs `lucina-rs` install-name mapping noted above. LuciMail Gmail/API forwarding moves with it (the same
forward/vault pattern). Rollback: repoint p1's Caddy and the app base URLs to the nezopt `lucina-rs`, which keeps running
as the fallback for the week.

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
| luciMail Gmail/API forwarding credentials (names per `lucina.env`) | wave 3 | `/srv/tetris/etc` | broker | revoke the OAuth grants |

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
   Telegram token, Gmail/API forwarding grants).
7. **p1**: repoint the Caddy proxies for every moved service back to nezopt (the nezopt copies were kept as fallback).
8. **Wipe tetris** when back in hand: copy anything still needed **off the phone first** (erase is final), then
   `sudo cryptsetup luksErase /var/lib/tetris-vault/vault.img`, then reinstall. Also delete the push key pair on nezopt
   (`~/.ssh/tetris-push*`) and its `~/.ssh/config` host.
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
- **Ports**: reuse the nezopt service ports — `8794` lucina-diagnostics, `8840` secretary-maps, `8870` secretary-nclient,
  `8871` secretary-instagram, `8872` secretary-pixiv, `8790` lucina-rs — bound to `127.0.0.1,TETRIS_TAILNET_IP`; the exact
  alert/diagnostics path to p1 is undecided (same open item as surya step 1). The ACL grants p1 exactly these six.
- `FORWARD_SSH_PORT` (second sshd on nezopt, not 22) and `TETRIS_SSH_PORT` (tetris's own sshd, **never 22**) are chosen by
  the owner.
- **The ACL grows one rule against "inbound only from p1"**: `nezopt -> tag:tetris:TETRIS_SSH_PORT`, without which nezopt
  cannot push. If the owner refuses it, binaries must reach tetris another way; the rest of the plan is unchanged.
- Moving existing data to tetris needs a path the push key does not give: the owner does it by hand while storage is unlocked.
- The ACL `tests` and the `nft -c` check can only be run by the owner (no Tailscale or nft access from this change).
