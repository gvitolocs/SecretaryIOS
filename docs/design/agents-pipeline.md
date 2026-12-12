# Lucina pipeline: task → workspace → merge → deploy → device

Status (2026-11-01): pieces 1–3 built in `crates/lucina-agentd` (`src/pipeline/`, `src/manager/pipeline.rs`,
`src/api/pipeline.rs`, `src/cli/pipe.rs`); device leases, lease-checked iPhone installs and the board's API
built (pieces 4 and 5); the board page in the app, installers for the other devices and the stale question to the
owner are designed below.
The rules every session follows are in [`docs/repo-workflow.md`](../repo-workflow.md).

## Why

On 2026-11-01 SecretaryIOS had 28 worktrees, 3 of them Lucina Agents workspaces, 22 unmerged (some 10 days old and
dirty). Every Claude session merged by hand under `/tmp/lucina-merge.lock`, deployed by hand, and installed on the
iPhone by hand: two installs bypassed deploy-guard and one dropped the photo-upload extension; the Instagram work
sat unmerged on `ig-gallery-paging`, so main installs looked like a regression. Paseo (which Lucina Agents
replaced) owned the worktrees; nobody owned what came after them.

The fix is Paseo's model taken one step further: Lucina owns the whole path. A session asks for a task, works and
commits in the workspace it gets, and asks Lucina to merge and deploy. Lucina does those one at a time, with the
repo's gates, and shows every piece of work in one place. Practice elsewhere says the same: short-lived worktrees,
a coordinator that sequences merges (a merge queue), a FIFO queue for shared resources (deploys, devices).

## 1. Tasks

`lagent task start "<title>" [--repo <path>] [--branch <name>] [--session <id>] [--owner <who>]`

- Fetches `origin`, makes a worktree from `origin/<trunk>` with `wt add` (in `~/Projects/.worktrees/<Repo>/`),
  registers it as an owned workspace and records a **task**: title, repo, branch, trunk, owner, session.
- The session is `$LAGENT_SESSION`, else `$CLAUDE_CODE_HOST_SESSION_ID` (`local_…`), else `$CLAUDE_CODE_SESSION_ID`.
  The Mac wrapper `~/.local/bin/lagent` (source `deploy/lucina-agentd/lagent-mac`) forwards over SSH, maps
  `/Users/giuseppe/mnt/nezopt/…` paths and passes the session id.
- `lagent task adopt <path>` takes over a worktree made by hand (label `adopted`, start = merge base with the
  trunk). A workspace that merges without a task becomes one on its first merge.
- Any Lucina repo works: the trunk is `.lucina/pipeline.toml`'s `trunk`, else origin's HEAD, else `main`. Repos
  without a remote (LucinaOS) merge into the local trunk branch.
- **Hook**: `tools/pipeline-guard` is a Claude Code PreToolUse(Bash) hook (Mac and nezopt `~/.claude/settings.json`).
  In Lucina repos it denies `git worktree add` / `wt add` (→ `lagent task start`) and `git push … main`
  (→ `lagent merge`). `LAGENT_BYPASS=<reason>` in the command passes and is logged. In every session on both hosts it also
  denies deleting single files under a cargo target directory (`find … -delete`, `find … -exec rm`, `… | xargs rm`,
  `rm` with a glob, also inside `ssh host '…'`; HOST-12) and names the allowed forms: `rm -rf <target>/<profile>`,
  `cargo clean`, LB's by-unit sweep.
  An honoured `LAGENT_BYPASS` override also leaves a line in `~/.local/state/pipeline-guard/bypass-ledger.tsv` (a failed
  write refuses it; coordinator list and identity status, phase 1 logs only; HOST-17, LA-C044).

## 2. The merge queue

`lagent merge [<workspace id | path | branch>] [--keep] [--full] [--allow rule=reason] [--no-wait]`

- Refuses a dirty workspace (commit first). Queues the workspace's HEAD as a **job**; the same HEAD queued twice is
  the same job. One FIFO queue per repo, one job at a time in each.
- agentd writes `job.json` under `~/.local/share/lucina-agentd/pipeline/jobs/<id>/` and starts
  `flock <repo lock> lagent pipeline-exec <dir>` as a transient systemd user unit (`lagent-job-<id>`), so a job
  survives agentd restarts, including agentd's own deploy (restarting or stopping the job's own unit is another matter: each gate
  step's scope is bound to it with `BindsTo=`, so a `systemctl --user restart lagent-job-<id>`, or a stop, ends the step's scope, and with it the
  `bq` that holds the slot, which frees the slot; the build the gate started runs in bq's own sibling scope, which the
  binding does not cover, and runs on until it ends). The lock is `/tmp/lucina-merge.lock` for every repo:
  the one deploy-guard checks and sessions took by hand for all Lucina repos, so jobs and hand deploys never overlap.
- The executor, in the repo's **landing worktree** (`~/Projects/.worktrees/<Repo>/.landing`, detached; the session's
  worktree is never touched):
  1. fetch; if the commit is already on the trunk: `NOTHING_TO_MERGE`;
  2. merge the commit into the trunk with a merge commit (`Merge <branch>: <title>`, `--no-ff`; never a rebase: the
     owner's rule, for every session since 2026-11-07); if that conflicts
     too: `CONFLICT` with the files, and the session merges `origin/main` into its branch and tries again;
  3. the gates, from `.lucina/pipeline.toml` **on the trunk** (a branch can't loosen its own gates):
     `cargo test -p` for each touched workspace crate, `cargo check --workspace`, `cargo test --manifest-path` for each
     touched standalone crate (not in `[merge] skip`), declared `[[gate]]`s whose `paths` match, then
     `diffgate --range <trunk>..<candidate>` with the job's `--allow` waivers. Shared `CARGO_TARGET_DIR`
     `<build root>/landing/<Repo>-landing`, so builds stay warm. The build root (LA-C089) is
     `<passwd home>/mnt/mybook/cargo-target` on the mybook disk (home from the user database, never `$HOME`);
     a merge or deploy whose target lies under it checks that `<root>/.lucina-build-root` is a regular file
     (written once by hand at install) at the start, again before every step (warm-up, gate, deploy build, install,
     health), and, for a gate that waits for a bq slot, again in its wrapper after the grant: missing, a link or a directory
     (or the root, or a folder under it, being a link) fails the job with `BUILD_ROOT_NOT_MOUNTED` ("the build root's volume
     is not mounted: …"), creating nothing, skipping the sweep, never falling back to `/`. A job that already did its work (a
     merge pushed, a deploy installed and recorded) keeps its outcome, logs the line and adds it to its message; a failed one
     keeps `landed` and its own failure text after the line. The root is checked once more after the job's work, before the
     sweep. A deploy's `health` and `deploy-guard record` do not use the target and are not guarded. agentd writes the
     root into the job (`build_root`) and logs it at start; the executor also guards any target under
     `<passwd home>/mnt/mybook` on its own, and fails closed when it cannot read its passwd home and a build root is in play.
     Only a host with the
     directory `<passwd home>/mnt/mybook` has the build root (nezopt, mounted or not); elsewhere (surya) the target root stays
     `~/.cache/cargo-target` and no marker is asked for.
     Install (by hand, on nezopt): with the disk unmounted, `chmod 0555 <passwd home>/mnt/mybook`, so the empty mount point
     cannot be written while nothing is mounted. The marker checks cannot close the window inside one long step (a gate or an
     install that is already running when the disk goes away); the read-only mount point does.
     Rollback: set `LUCINA_AGENTD_TARGET_ROOT` back (`~/.cache/cargo-target`) and restart agentd; the old folders there were kept;
  4. push the result to the trunk (a fast-forward). If the trunk moved meanwhile, start over (three attempts).
- After a merge agentd moves the workspace's branch to the merged commit (`reset --keep`, only if the workspace is
  clean and still at the queued commit) and archives it: worktree and branch removed. `--keep` keeps it, starting
  from the merged commit. Gitignored outputs go with an archived worktree: copy artifacts out first.
- The CLI follows the job's log until it ends and exits non-zero with the job's code (`GATE_FAILED`, `CONFLICT`,
  …). `lagent job ls|show|logs [-f]|wait|cancel <id>`. Ctrl-C stops following, not the job.

Every merge and deploy executor sweeps its shared `Spec.target_dir` before exiting, on success
and failure, while still holding the job's merge lock. The three-hour age rule applies only to
churn: `incremental/` entries, `examples/` files, extensionless executables in `deps/` (and their
`.d` files), plus workspace members' `deps/` outputs and `build/` directories. Package names come
from the job checkout's Cargo workspace metadata; unavailable names make other `deps/` and
`build/` artifacts stable, with that fallback logged. Stable third-party dependencies survive
regardless of age. Above 60 GiB, cleanup evicts oldest churn first, then stable artifacts by
`max(mtime, atime)` (relatime access times are used only for ordering). Everything modified in
the last 30 minutes stays protected. Target-triple profiles are included; fingerprints and
profile-level binaries stay. Disk use counts allocated blocks once per inode without following
symlinks, and the resolved target must be strictly inside the configured target root. One log
line records bytes before/after, churn and stable removal counts, elapsed seconds and any failure
or remaining excess; cleanup never changes the job result. Cargo rebuilds missing workspace
outputs while reusing stable dependencies.

## 3. Deploys

`lagent deploy <runtime> [--note <text>] [--force] [--no-wait]`

- Its `CARGO_TARGET_DIR` is `<target root>/<Repo>-deploy`, beside `<Repo>-landing`: on a host with the build root that
  is `<build root>/landing/<Repo>-deploy`, under the same marker guard. `health` and `deploy-guard record` do not use the
  target and are not guarded; after the job the root is checked once more, and a deploy the disk outlived keeps
  `DEPLOYED` with the not-mounted line in its message and no sweep.
- A job like a merge (same queue, same lock). In `~/Projects/.worktrees/<Repo>/.deploy` at the trunk's tip:
  `deploy-guard plan` (up to date: `NOTHING_TO_DEPLOY` unless `--force`), the recipe's `build`,
  `deploy-guard check` (refused: `REFUSED`; it already refuses anything but main's tip and anything that drops a
  live commit), `install`, `health`, then `deploy-guard record --note "<note> (lagent deploy <job>)"`: ledger,
  `deploy/<runtime>/*` tag and the ops record.
- Recipes are `[deploy.<runtime>]` in `.lucina/pipeline.toml`: `lucina-agentd`, `lucina-rs`, `lucina-media`, `lucina-memo`, `secretary-server`,
  `secretary-mcp` and `web` (p1 scripts in `deploy/p1/`). A runtime without one gets `NO_RECIPE` and is deployed by hand
  (iOS goes through `lagent device install`). Adding one is a change to that file.
- `lucina-agentd` waits for its agents: while one runs, its recipe stops with `BUILD_FAILED` before anything changes,
  since a restart would interrupt it (`--force` goes ahead). Jobs themselves survive the restart.
- A failed install, health check or record pushes a notification to the owner.

## 4. Devices

Built: leases in agentd. `lagent device ls`, `lagent device lease <device> [--purpose] [--minutes N]`,
`lagent device release <device> [--force --reason]`; `GET /devices`, `POST /devices/{id}/lease|release`.
Devices: `iphone`, `stick` (Samsung laptop USB stick), `kindle`, `poco`. A lease is exclusive (another holder gets
409 with who holds it and until when), renewed by leasing again, at most 240 minutes; forcing someone else's lease
needs a reason and is logged.

Built for the iPhone (rules `lucina_agents::device`, daemon `src/devices.rs`, routes `src/api/devices.rs`, CLI
`src/cli/device.rs`, test `tests/devices.rs`):
- `lagent device install iphone [--commit] [--test --approval dc-…] [--app CardRailsIOS] [--dry-run [--build]]`, `lagent device grant
  iphone --commit <sha> [--approval] [--app]`, `lagent device history iphone`; `POST /devices/{d}/install|grants`,
  `GET /devices/{d}/grants/{id}`, `POST /devices/{d}/grants/{id}/done`, `GET /devices/{d}/history`. `GET /devices`
  also shows what agentd last installed.
- **A main install** is `origin/main`'s tip containing the live build:
  1. `deploy-guard check --runtime ios` from agentd's own clean checkout (`<state>/devices/iphone-ledger`);
  2. a lease for the install when nobody holds the phone (another holder's lease refuses it);
  3. a one-use grant, then the Mac executor `ios-install executor` over SSH (`mac-home`, then `mac-via-cursor`). It
     builds in the owner's GUI session (a launchd job: codesign can't reach the keychain over SSH) and shows the
     grant back before building and inside `/tmp/iphone16e.lock`;
  4. `deploy-guard record --runtime ios`.
- **A test build** of a branch needs the caller's lease and the owner's own go (`decided_by: owner`, ≤ 24 h, naming the
  sha8, session or workspace). It is recorded in `<state>/devices/history.jsonl`, never in the deploy ledger.
- **A phone test run** (`xcodebuild test` replaces the app with its test host) takes a grant (the lease, plus an
  approval unless the commit is the tip). On the Mac, `ios-install exec --grant <id> -- xcodebuild test …` checks it,
  runs under the device lock and reports back.
- **An app the device lists besides its own** (`--app CardRailsIOS`, its repository in the device's config) goes on the
  phone as a test build or a test run only: never a main install, always the caller's lease and the owner's own go
  naming that app *and* the sha8 — an approval for one app never opens the other, and an app counts only as a whole word
  (`SecretaryIOSLite` is nobody's go). Its commits resolve in its own repository and its checkout is
  `<state>/devices/iphone-CardRailsIOS-ledger`, so deploy-guard's check, record and tags never see it. History rows, the
  executor log and `lagent device history` name the app; `GET /devices/{d}/history` keeps the device's own app in
  `installed` and the others in `apps`. On the Mac, `ios-install` reads the app from the grant and refuses a `--app`
  that differs from it. To roll agentd back to a version without `app`: such a version takes an open CardRailsIOS grant
  for a SecretaryIOS one, so let the open grants end (they live one hour) or release the lease before putting it back.
- pipeline-guard denies raw iPhone installs (devicectl, ios-deploy, ideviceinstaller, pymobiledevice3,
  `xcodebuild test|install` on the phone, also inside a script the command runs) and points here.

Designed:
- `lagent device install` for the stick and the Kindle (the LucinaOS image tools) and `poco` (the POCO flasher).
- Owner tests run through the coordinator session (LucinaWORKparent): it holds the lease while the owner tests.

## 5. The board

Built: `GET /pipeline/board` and `lagent board`: every worktree workspace with its state (`open`, `merge_queued`,
`merging`, `merged`, `stale` = unmerged and idle over 3 days), changes ahead, dirtiness, idle days and session;
worktrees nobody registered (`unmanaged`); the queue; recent jobs; leases; recent deploys (deploy-guard's
history). secretary-server proxies `/v1/agents/*` to agentd, so the app reads `/v1/agents/pipeline/board` and
`/v1/agents/devices`.

Built: the web app's Pipeline section at `/agents/pipeline` (`web/src/components/agents/PipelinePage.tsx`, also in
Secretary Code, which bundles the web app): running jobs, workspaces grouped by state with repo, branch, changes,
session and `lagent top`'s load, leases, recent jobs and deploys. It is read-only. The board takes agentd up to about
11 s on a busy nezopt, so the page reads it every 30 s while visible and never twice at once.

Designed:
- **App**: the same section in the native iOS app, a job's log on tap, and for the owner cancelling a job or
  releasing a lease.
- **Stale work**: once a day agentd asks `lucina_decide` about each stale workspace ("keep or archive
  `<branch>`: +N commits, idle D days, dirty?"), options keep / archive / merge, impact low for clean ones, medium
  for dirty ones (owner-only: dirty work is never thrown away without his answer). The decision id is kept on the
  task so it is asked once; "archive" archives (a dirty worktree is kept on disk and listed), "merge" queues it.
- **Hand-made worktrees**: clean ones whose commits are all on main are archived; clean unmerged ones are adopted;
  dirty ones wait for the owner's answer through `lucina_decide`.

## What the first real day changed (2026-11-01)

- **The sweep leaves used worktrees alone.** Most work runs in Claude sessions agentd can't see, so it goes by what the
  checkout shows: no sweep during a rebase, merge, cherry-pick, revert or bisect, on a detached HEAD, with
  uncommitted changes, with a process whose cwd is inside, or within 30 minutes of git last touching it
  (`LUCINA_AGENTD_SWEEP_IDLE_SECS`). The branch itself must be merged, not HEAD.
- **One queue and one lock per repo** (it was one for all until a 24-minute kernel merge held up an urgent iPhone fix):
  SecretaryIOS merges and all deploys hold `/tmp/lucina-merge.lock` (deploy-guard checks it), others
  `/tmp/lucina-merge-<repo>.lock`. A hand deploy inside SecretaryIOS's lock still stalls that repo's queue. `lagent job next
  <id>` moves a queued job up its repo's queue.
- **Fast gates, cheapest first**: diffgate, `cargo check`, then whatever else the repo declares. A merge took 1.5 to 8.5
  minutes in `cargo test` (24 once), so `cargo = "check"` trusts the session's own test run; the gate catches what the
  rebase broke at compile time, not behaviour. `lagent merge --full` tests, `cargo = "touched"` restores it per repo.
- **Local trunks** fast-forward where they are checked out; uncommitted files that don't overlap stay, and an overlap is
  `TRUNK_CHECKOUT_BLOCKED` naming the files. `lagent board` lists main checkouts with uncommitted files or running
  processes. git can't say who wrote a file; the processes named there are the lead.
- **Flaky tests**: a failed `cargo test` gate (`--full`, or `cargo = "touched"`) runs once more; a pass is reported as flaky, not hidden.
- **Resources**: `lagent top` and the board's RUNNING column show processes and memory per workspace.
- **Moves**: `lagent project move <prj> --path <new> [--name <n>]` after a checkout moved on disk (move it, and
  `<worktrees>/<old>` to `<worktrees>/<new>`, then `git worktree repair`). Workspaces follow; one whose new directory
  doesn't exist keeps its path and is reported. Running agents keep their cwd, so leave a symlink at the old path.
- **Sessions**: `lagent task adopt <path>` also takes a task back after a session lost its link. A session that calls
  `ssh nezopt lagent …` first shows as `nez@nez_opt`, until its hook reports the workspace (section 6).

Not built yet: the daily stale question.

## 6. Claude sessions

Most work runs in Claude desktop chats on the Mac, which agentd doesn't start, so the Agents page looked empty while a
dozen sessions were working (owner, 2026-11-01). A Claude session that works in a workspace now shows as an agent:
provider `claude-session`, `external: true`, `host` `mac` or `nezopt`, the session id and branch in its `labels`. It is
in `lagent ls`, `/v1/agents`, Lucina's `lucina_agents` list, and the board's SESSION column. `lagent session ls` lists
them with all their branches. Sessions in no workspace leave no trace.

- **Reporting**: `pipeline-guard session-hook` (`tools/pipeline-guard/src/session.rs`) runs on SessionStart,
  UserPromptSubmit, PostToolUse, Stop and SessionEnd, and calls `lagent session beat` (over SSH from the Mac, one
  ControlMaster connection, with PostToolUse throttled to one beat per 15 s). Failures are silent, logged in
  `~/.local/state/lagent-session/hook.log`, and never stop the session. An agent agentd runs itself
  (`LUCINA_AGENT_ID`) skips the hook.
- **Which workspace**: the session's tasks (`lagent task start|adopt` with its id); its cwd in a worktree; a file it
  edited or a commit it made there; a `lagent task` answer over a bare `ssh nezopt` (and the task, which named
  `user@host`, becomes the session's). Reading a worktree doesn't link it: the coordinator reads everybody's.
- **Status**: prompt and tool beats mean `running`, Stop means `idle`, SessionEnd means `closed`. Between turns the
  Stop hook keeps polling (every 30 s, after 2 h every 2 min, gives up after 24 h). Silence for 30 min
  (`LUCINA_AGENTD_SESSION_TTL_SECS`) ends the session; the next beat brings the same agent back, unarchiving it if
  need be. An ended session is archived after a day. After an agentd restart it shows `closed` until its next beat.
  An interrupted turn fires no Stop, so it shows `running` until the next beat or the silence limit. A session pausing
  pushes nothing, unlike a finished run.
- **Timeline**: the user's prompts, the messages delivered, and each turn's last message. No tool calls.
- **Not supervised**: `lagent stop` (and `POST /agents/{id}/stop`) is refused with 403 saying so; `archive` and `delete`
  are refused until the session ended; rewind is refused like every external agent's. `lagent ls --supervised` leaves
  sessions out, which is what the `lucina-agentd` deploy recipe counts: agentd's restart doesn't touch them.
- **Sweep**: a live session's workspaces count as busy, whatever its status, until it ends. A merge still archives
  them (the session asked for it, or someone did by hand): the session just loses the link.
- **Who reports**: `/sessions*` answers `lagent` on the host only (Origin::Local), and secretary-server doesn't forward
  it. A session's commands sit in the queue under owner `session:<id>`, which no device id can equal.

### Lucina reaching a session

**Decision (2026-11-01): the existing command queue, read by the hook; the answer comes back on a reach thread.**
`lucina_agents send` (or the app's send box, or `lagent send`) posts `/agents/{id}/send`, which queues a `send` command.

1. A working session gets it as context on its next tool result or prompt (`additionalContext`). A subagent's hook
   only reports, because the message would land in the subagent.
2. An idle session is woken: the Stop hook is `asyncRewake`, and exit code 2 starts a turn with the message.
3. The hook acknowledges after delivering, so a lost answer means a second delivery, never none. Unread messages
   expire after 24 h and wait through agentd restarts.
4. Lucina's message is a reach thread: its envelope tells the session to answer with `lucina_reply` (or `lucina-rs reach
   reply`), which returns it to the owner's conversation like any reply. Lucina doesn't watch for a run's end, since
   nothing ends, and an unanswered thread stays open in `lucina_inbox --to agents`.

Why not the mailbox (`lucina_inbox`) alone: a session would have to poll it, and it addresses "Claude", not one
session. Why not Claude Code's own session messaging: its socket and token are private to the desktop app.

Limits: `claude -p` runs don't wait for messages at their end; a session whose app quit its process hears at its next
prompt, if that comes within 24 h.

### Installing the hook

`cargo build --release --manifest-path tools/pipeline-guard/Cargo.toml` on the Mac and on nezopt, copy to
`~/.local/bin/pipeline-guard`, and in `~/.claude/settings.json` on both (Mac path shown; `/home/nez` on nezopt):

```json
{"hooks": {
  "SessionStart": [{"hooks": [{"type": "command", "command": "/Users/giuseppe/.local/bin/pipeline-guard session-hook", "timeout": 15}]}],
  "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "/Users/giuseppe/.local/bin/pipeline-guard session-hook", "timeout": 15}]}],
  "PostToolUse": [{"hooks": [{"type": "command", "command": "/Users/giuseppe/.local/bin/pipeline-guard session-hook", "timeout": 15}]}],
  "Stop": [{"hooks": [{"type": "command", "command": "/Users/giuseppe/.local/bin/pipeline-guard session-hook", "asyncRewake": true, "timeout": 90000}]}],
  "SessionEnd": [{"hooks": [{"type": "command", "command": "/Users/giuseppe/.local/bin/pipeline-guard session-hook", "timeout": 15}]}]
}}
```

## 7. Work on other hosts (LA-C088)

The owner (2026-12-02): Lucina Agents may run Qoder work on the Samsung S20 when it is online on Tailscale; surya
uses the same mechanism. Built: the host table, `lagent work start --host`, the remote flow, `suspended` and
`lagent work resume`, and the hosts on the board.

**The host table.** `<state dir>/hosts.toml` (or `$LUCINA_AGENTD_HOSTS`), read once at start. No file means no remote
hosts, and agentd behaves exactly as before. A file it cannot read is logged and counts as no hosts. One table per host:

```toml
[hosts.s20]
ssh = "s20"                                        # the ssh alias nezopt connects out with
probe = "100.89.7.91:8022"                         # TCP connect, 2 s
shell = "proot-distro login debian -- bash -lc"    # the command goes after it, quoted; empty for surya
work_root = "~/lucina-work"                        # absolute or ~/..., no ..
max_runs = 2                                       # default 2
cargo_jobs = 1                                     # CARGO_BUILD_JOBS on the host, default 1
timeout_secs = 3600                                # the run's timeout when the start gives none; 1 to 21600

verify_runner = ["..."]                            # top level: the fenced command a remote run's verify runs under
verify_timeout_secs = 3600                         # top level: that verify's limit, 1 to 21600 (timeout -k 10)
```

Both real entries are in `crates/lucina-agentd/tests/fixtures/hosts/hosts.toml`.

**Placement.** Opt-in per run. `lagent work start --host s20` (the `host` field of `POST /work`) takes only `--lane
qoder`, and others are refused plainly, as is a `--timeout` outside 1 to 21600 seconds (six hours). agentd probes the
host (TCP, 2 s) and counts the runs that hold a place there: the unfinished ones and the suspended ones, whose Qoder
may still be running (a run underway when agentd restarted is one of them). A host that is down, or already at
`max_runs`, does not get the run: it starts on nezopt through `lane` as before, and the note says so (`s20 offline:
ran on nezopt`, `s20 busy (2 of 2 runs): ran on nezopt`). Before its first run a host is asked, outside the
lock, whether it has `timeout` (with `-k`), `sha256sum` and `wc`; one that lacks any does not get the run either (`s20
lacks sha256sum: ran on nezopt`). Nothing is queued on a host or waited for. There is no
automatic placement.

**The flow.** The run's ids row says `where=<host>` (a run on nezopt keeps its workspace there), and the job keeps
`host` and `branch`: the branch the worktree had at the start, pinned. It is the only branch sent, read and landed on.
1. The exact bytes Qoder will get on stdin (the shared guidelines first, exactly as agentd gives its own agents, then
   the spec) are written to the run's own directory on nezopt and scanned: `gitleaks dir --no-banner --redact
   --exit-code 1`. Then `git bundle create` of `refs/heads/<pinned branch>`, and gitleaks (`$LUCINA_AGENTD_GITLEAKS`,
   default `~/.local/bin/gitleaks`) scans a bare clone of the bundle: `gitleaks git …`. Both scans come before anything
   is sent. A finding, a scanner error, or no scanner at all: nothing is sent and the run is `failed` with the reason.
2. `ssh -a -x -o BatchMode=yes -o ConnectTimeout=5 -o ServerAliveInterval=15 -o ServerAliveCountMax=4 -o
   ForwardAgent=no -o ForwardX11=no -o ClearAllForwardings=yes -o PermitLocalCommand=no -o ControlMaster=no -o
   ControlPath=none -o StrictHostKeyChecking=yes -o SendEnv=-* -o Tunnel=no <alias> <line>`, with the bundle on stdin
   and no `SSH_AUTH_SOCK` in its environment: the host clones the branch into `<work_root>/<id>/ws`. nezopt always
   connects out. The host gets no key, no agent, no variable, no tunnel and no forwarding, and never pulls. Its host
   key must already be in nezopt's `known_hosts`. The line runs under the host's shell prefix, or under `sh -c` when
   the prefix is empty, so a login shell that is not POSIX never reads it.
3. In that clone, with the scanned bytes on stdin: `CARGO_BUILD_JOBS=<cargo_jobs> nice -n 10 timeout -k 30 <s> qodercli
   -p -m <model> …`. This is the lane wrapper's own call. GNU `timeout` signals its whole process group, so Qoder and
   everything it started get TERM at the timeout and KILL 30 s later. The model is the qoder lane's, and `auto-free`
   means `efficient`. The host keeps the exit code (non-zero when `qoder.json` says `"is_error": true`) in
   `<id>/exit`, and its pid while it runs.
4. The pinned branch's commits after the base come back in two calls. The host writes a bundle of them to
   `<id>/back.bundle` and prints its size and sha256. A second call streams the file after a `LUCINA-BEGIN` line, and
   nezopt takes exactly that many bytes after the line and checks the sum. A login profile that prints to stdout (the
   S20's `bash -lc`) cannot get into the bundle. The stream may print only the announced size, the opening line and
   1 MiB more, and its files go on every path. A bundle over 2 GiB is refused, and so is any other ssh output over
   16 MiB (a host that floods a call fails the run). The bundle is fetched into the nezopt worktree with `--no-tags`
   and every object checked (`transfer.fsckObjects`, `fetch.fsckObjects`). It is fast-forwarded onto the pinned branch
   only when the worktree has that branch checked out, and the run's `afterHead` is then the fetched sha. Otherwise
   (another branch checked out, or no fast-forward) the commits stay at `refs/lucina/remote/<id>`, the run is `failed`
   with that note, and it has no `afterHead`.
5. The end is decided like lane's: `failed` (Qoder's code, or commits that did not land on the pinned branch),
   `ended_dirty` (files left uncommitted, or a clone that left the pinned branch), `ended_empty`, or `done`. A verify
   runs only for commits that landed, on nezopt and never on the host, under `verify_runner`. A start with `--verify`
   and no runner is refused. After a clean landing the remote directory is removed. In every other end it stays, and
   the note names it: a dirty clone, one that left the branch, and commits that were kept at their own ref or could
   not be fetched.

Diffgate, review and `lagent merge` stay on nezopt, on the fetched commits. Git hooks that run there are nezopt's own:
the worktree's `core.hooksPath` (or `.git/hooks`) on nezopt, never anything that came in the bundle, which carries
commits and no hooks.

**Loss.** An ssh call that breaks, or a host that stops answering (ServerAlive), makes the run `suspended`. So does a
panic in the task that carries the run (its place in the launching set is let go of either way), and so does a run
that is underway when agentd restarts. This is a new state: it is not failed, `lagent work wait` exits 11, and no end
row is written. The job keeps `remoteDir`. `lagent work resume ID` (`POST /work/{id}/resume`) takes the run up with
one compare-and-set that requires `suspended` and the resume count the caller read (`resumes`): two resumes at once
start it once, a resume never acts on a run another took up in between ("the run changed meanwhile; try again"), and
a resume that loses gives back only its own place in the launching set. The placement lock is held only
around the count and that compare-and-set, never across a slow ssh call, so a resume never holds up a `start --host`.
A plain resume needs the host in the table, online, and with room. It asks the run directory what it holds: a
finished run is collected, one that never ran is run again in the same clone (its spec scanned again), a clone that
never arrived is sent again, and a Qoder that is still running leaves the run suspended. `--here` asks the host first,
with no lock held, and is refused while the host says its Qoder is still running, unless `--force`. Otherwise it
fetches whatever was committed if the host answers, then reruns the brief on nezopt through `lane` from that head, with
a `started` row whose `where` is the workspace again. `--here` does not need the host: one that is offline, or no
longer in the host table, is not asked, and the run goes on as "lost and unreachable". Its remote directory is then
orphaned on the host: nothing on nezopt points at it any more but the job's `remoteDir`, and removing it is the
owner's. After any `--here` the remote directory stays on the host.

**The board.** `GET /work` (and so `lagent work ls` and the WORK part of `lagent board`) and `GET /pipeline/board`
carry `hosts`: each configured host, the last probe (online or offline, and when), and the runs it holds against
`max_runs`. The poller probes each host once a minute.

**What nothing secret going there means.** Only two things leave nezopt, each scanned before anything goes: the
bundle of the pinned branch, and the exact spec bytes. No environment, no key, no agent, no forwarding, no lane home.
The host's own Qoder sign-in is the host's. No fence runs on the host. The owner accepted that, as on surya. Risks the
owner accepted: the host's own Qoder login and data stay on the host; a phone can be lost or taken, and with it the
branch's history up to the run (scanned, but a scanner only finds what its rules know); a worker on the host can do
anything the host's user can; a dropped ssh does not stop a remote Qoder, which runs on to its timeout (resume finds
its end).

Left for a second slice: incremental bundles (each run sends the branch's whole history, and gitleaks scans all of
it); a stop for a remote run; resume refusing a reused pid; scanning the bundle that comes back; automatic placement;
other lanes than Qoder on hosts.

## Files

| What | Where |
|---|---|
| Types, store tables (`pipeline_tasks`, `pipeline_jobs`, `device_leases`), config | `crates/lucina-agentd/src/pipeline/mod.rs` |
| `.lucina/pipeline.toml` and gate selection | `crates/lucina-agentd/src/pipeline/repo.rs` |
| The executor (`lagent pipeline-exec`) | `crates/lucina-agentd/src/pipeline/exec.rs` |
| Queue worker, tasks, after-merge, leases, board | `crates/lucina-agentd/src/manager/pipeline.rs` |
| HTTP routes | `crates/lucina-agentd/src/api/pipeline.rs`, `api/sessions.rs` |
| Claude sessions: rules, manager, CLI, test, hook | `crates/lucina-agents/src/external.rs`, `crates/lucina-agentd/src/manager/sessions.rs`, `cli/session.rs`, `tests/sessions.rs`, `tools/pipeline-guard/src/session.rs` |
| CLI | `crates/lucina-agentd/src/cli/pipe.rs` |
| End-to-end test (adopt → queue → executor → archive; leases) | `crates/lucina-agentd/tests/pipeline.rs` |
| Hook | `tools/pipeline-guard` |
| Work on other hosts: the table, the probe, the shell lines | `crates/lucina-agentd/src/hosts.rs` |
| The remote flow, suspend and resume | `crates/lucina-agentd/src/manager/work/remote.rs` |
| End-to-end test (stand-in ssh, gitleaks, qodercli) | `crates/lucina-agentd/tests/remote_hosts.rs` |
| Recipes and gates of this repo | `.lucina/pipeline.toml` |
