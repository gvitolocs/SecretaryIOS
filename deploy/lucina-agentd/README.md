# lucina-agentd deploy

`install.sh` builds and installs `lucina-agentd` and `lagent` as a user unit (see its header).

A new local model is onboarded once, on the host: [../../docs/local-models.md](../../docs/local-models.md) is
the chain from the weight on disk through the gateway (`127.0.0.1:11436/v1/models`) into `lucina-agentd`, LucinaCode and Lucina Brain.

## tetris as the coordinator

Giuseppe: lucinaagents lives on **tetris** and then works on surya, tetris or nezopt.

- Target: `lucina-agentd-tetris` in `deploy/targets.tsv` (disabled until the cutover commit).
- Recipe: `[deploy.lucina-agentd-tetris]` builds aarch64 on nezopt and runs
  `deploy/lucina-agentd/install-tetris.sh`, which installs as user `tetris` (not root, not
  `lucina-svc`).
- Unit: `deploy/lucina-agentd-tetris.service` → `~/.config/systemd/user/lucina-agentd.service`
  on tetris, with `--listen 127.0.0.1:6768` and `LUCINA_AGENTD_COORDINATOR=tetris`.
- Host table sample: `deploy/lucina-agentd/hosts-tetris.toml` (copied to
  `<state dir>/hosts.toml` only when that file is missing).

### Cutover

1. Enable the `lucina-agentd-tetris` row in a reviewed commit, after tetris can ssh to
   `surya` and `nezopt` as user `tetris`.
2. `lagent deploy lucina-agentd-tetris` (this repository change does not deploy).
3. Point clients at the tetris daemon:
   - lucina-rs **on tetris**: unix socket (unchanged).
   - lucina-rs **still on nezopt**: `LUCINA_AGENTD_URL=http://127.0.0.1:6768` after an
     ssh forward of tetris loopback `:6768`, or the same URL to a tunnel that lands on
     that loopback. Unset `LUCINA_AGENTD_URL` keeps the old socket path.
   - secretary-mcp and the iOS chat keep talking to lucina-rs `/api/secretary/agentd`;
     they pick up the new daemon when lucina-rs does.
4. When tetris is healthy, stop and disable `lucina-agentd.service` on nezopt
   (`systemctl --user disable --now lucina-agentd`) and leave nezopt as a remote worker
   in tetris's `hosts.toml`.

Until step 1 the nezopt unit stays the live runtime.

## The user slice `build.slice`

`lagent work start` launches each lane run as `systemd-run --user --scope --slice=build.slice
-p CPUQuota=400% -p MemoryMax=12G ...` (finding HOST-11: uncapped work scopes plus builds
caused a global out-of-memory on nezopt). agentd therefore needs the **user unit `build.slice`**
to be loaded in the user manager. It is not shipped in this repository: the host provisions it
at `~/.config/systemd/user/build.slice` (lead LB). As provisioned on nezopt it sets
`MemoryHigh=34G` and `CPUWeight=30`, and it is shared with bq jobs, lane attempts and
check-fast steps.

agentd asks `systemctl --user show build.slice -p LoadState --value` (5 s cap) when a start
would use a scope. Anything but `loaded`, or no answer in time, refuses the start with
`build.slice is not loaded in the user manager ...` before anything is spawned (finding
WORK-25). A "not loaded" answer is looked up again after a minute, so a slice added later is
picked up without a restart; a `loaded` answer is kept.

`LUCINA_AGENTD_WORK_SCOPE` (`auto`, `on`, `off`; default `auto`) keeps its meaning: with `off`
no scope is used and the slice is not checked.
