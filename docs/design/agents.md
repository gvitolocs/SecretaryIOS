# Lucina Agents: Paseo rebuilt in Rust (design, 2026-10-27)

Paseo 0.13.2 (Node, `paseo.service` on 127.0.0.1:6767) drives the owner's coding agents on nezopt. This document
describes its replacement inside Lucina: a Rust daemon, an API through secretary-server, UIs in Secretary Code, the
web app, iOS and Android, and tools in the Lucina MCP. Paseo keeps running until the parity matrix
(`docs/design/agents-parity.md`) is green and the owner has used the Lucina version for real work.

## Scope (confirmed by the owner, 2026-10-27)

The owner chose to port everything and drop nothing: where Paseo has a feature that Lucina already covers, Lucina's
version replaces it and must still cover what Paseo's did.

- **Ported:** agents (run, send, attach, logs, stop, wait, archive, delete, import, inspect), the timeline, search,
  subagents and notify-on-finish, heartbeats. Providers: Claude, Codex, OpenCode, Cursor, Pi, ZCode, and the ACP agents
  (Copilot, Kimi, Kiro, Trae, generic) through one ACP adapter. Permission requests, answered from the phone and the
  desktop. Workspaces and worktrees with diffs. The file explorer. Terminals. Workspace scripts with ports and a
  service proxy. Schedules. Connected hosts (0.13). Usage and quotas. Plugins and a plugin catalog (our Hub).
  The MCP tools.
- **Also ported (found in the 0.13.2 inventory):**
  - Orchestration: worker/verifier loops, chat rooms between agents, and the shipped skills (advisor, committee,
    handoff, help, plugin).
  - Agent history: rewind (conversation, files, or both) and fork with the chat history attached.
  - Repos and browser: the 22 browser tools, PR checkout on GitHub, GitLab and Gitea, and clone.
  - Workspace config: `paseo.json` (setup, teardown, terminals, service ports, scripts) is read unchanged, so
    existing repos keep working.
  - Every feature has a row in `docs/design/agents-parity.md`.
- **Lucina's version instead of Paseo's:** Secretary pairing and owner auth replace the daemon keypair and password.
  Lucina Link replaces the relay. The Secretary web app replaces Paseo's web UI. Push goes through `/v1/notify`.
  Dictation goes through Whisper (lucina-memo).
- **New:** a QR login like Discord's for every Secretary client (below). Hermes (Flareon) can use the agents through
  the Lucina MCP.
- **References:**
  - The daemon-side inventory is the session notes' `paseo-0.13.2-features.md`.
  - The app side is nezopt `~/Projects/ReverseEngineering/paseo`: the decompiled Android 0.13.2 app (the
    `hermes-bundle.js` keeps its function names), `parity/constants.json` (129 session message types, scopes, timing),
    and a Rust port of the relay/E2EE core.
  - The relay/E2EE port is not used here (Lucina Link replaces the relay). The decompiled UI is the reference for
    phase 8.
- **Baseline:** Paseo was upgraded from 0.11.1 to 0.13.2 (the latest release, 2026-10-26) before porting, so parity
  is measured against 0.13.2. The state backup from before the upgrade is in nezopt
  `~/scratch/paseo-backup-20261027-1328/`.

## Pieces

```
 Secretary Code (desktop)   web /agents plugin   iOS Agents   Android Agents   Lucina MCP (Hermes, Claude, Codex…)
            \                     |                 |              /                   |
             +------- secretary-server /v1/agents/*  (owner + device auth, SSE/WebSocket, push) ----+
                                          |  unix socket, JSON
                                lucina-agentd (user unit on nezopt)
             providers | timeline store | permissions | workspaces (wt) | PTYs | scripts | schedules | gate
                 |                                       |                            |
   claude / codex app-server / opencode / cursor-agent   git + wt + .worktrees      lane chains.toml, diffgate,
   / ACP agents / pi / zcode / mock providers                                       verify-gate
```

### Crates (SecretaryIOS, branch line `lucina-rs`)

- `crates/lucina-agents`: types and pure kernels, no I/O. Agent, AgentState, TimelineItem, PermissionRequest,
  Workspace, Schedule, the wire types of the API, and the kernels that get Verus proofs (below). Used by the
  daemon, secretary-server, secretary-mcp and secretary-ffi (for iOS).
- `crates/lucina-agentd`: the daemon and its CLI `lagent`. Tokio, axum over a unix socket
  (`$XDG_RUNTIME_DIR/lucina-agentd/agentd.sock`, mode 0600) and optionally 127.0.0.1:6768 for local tools. State in
  `~/.local/share/lucina-agentd/`: SQLite (rusqlite 0.32 bundled, as in the rest of the workspace) for agents,
  workspaces, permissions, schedules and an FTS5 index for search; one append-only JSONL timeline per agent.
- `lagent` mirrors Paseo's CLI verbs and flags where they make sense (`lagent run --provider codex --new-workspace
  worktree …`, `lagent ls --json`, `lagent permit allow <id>`), so the Codex rules and the differential tests can
  switch with few changes.

### Providers

One `Provider` trait: `start(spec) -> Session`, `send`, `steer` (a message into a running turn, as Paseo 0.12),
`interrupt`, `resume(session_id)`, `import(session_id)`, and a stream of normalized events (text, reasoning, tool
call, tool result, permission request, usage, turn end, error). Adapters:

| Provider | Launch |
|---|---|
| claude | Claude Code CLI, `--input-format stream-json --output-format stream-json`; permissions through `--permission-prompt-tool` pointed at an MCP tool that agentd serves |
| codex | `codex app-server` (JSON-RPC over stdio) |
| opencode | `opencode serve` (HTTP + SSE) |
| cursor | `cursor-agent --output-format stream-json` |
| acp | any Agent Client Protocol agent over stdio: Copilot, Kimi, Kiro, Trae, generic |
| antigravity | `agy acp --stdio --app-data-dir <profile>` (one Google account per profile directory under `~/.gemini/`); multiple accounts run concurrently |
| pi, zcode | their headless CLIs (`zcode.cjs --json`, Pi's RPC mode) |
| control | the Lucina control plane over HTTP (`lucina-control`) |
| mock, mock-slow | test providers matching Paseo's: the same models (`e2e-fast-stream`, `ten-second-stream`, …) and prompt triggers ("emit synthetic turn failure", "emit synthetic plan approval", …), for the differential tests |

**`control` (2026-12-11).** `crates/lucina-agentd/src/providers/control.rs` is the one provider that talks to a running
local server instead of a CLI: `POST /v1/threads/{id}/turns` commits the turn and answers with its run id at once,
`POST /v1/worker/drain` is the worker that makes the model call (it blocks for the whole call, so the provider waits on
a task of its own, never inside `start_turn`), and `GET /v1/threads/{id}` reports how the run ended. Chat only: the
control plane hands back an assistant message and no tool calls, so `supports_tool_invocations` is off and so are all
three `supports_rewind*` flags — there is nothing to rewind. It registers when the owner sets `LUCINA_CONTROL_URL`, or
when the `lucina-control` binary is on `PATH` (then `127.0.0.1:32123`); `docs/upstreams.toml` keeps the port's pin, and
nothing we ship names the product it was ported from.

Model and effort defaults come from lane's `~/.config/lane/chains.toml`, which stays the single source of truth;
agentd never changes them and never turns on Fast. A run may name a chain (`--chain deep`): agentd then falls through
lanes in chain order only when lane's `[[detectors]]` classify the failure as quota or unavailable, and stops on a
real failure or on a quota stop that left changes (the same rules as `lane`). A contract test parses the real
chains.toml so a schema change in lane breaks the build, not a run.

**Quota hand-off (every run, 2026-11-08; owner: "then another agents should continue them").** A run that is not a
`--chain` run and stops on a quota, usage or rate limit, or on an unavailable provider (lane's `[[detectors]]` for
the lane its provider stands for, or a `code: quota` reply), continues as a new, linked agent
(`crates/lucina-agentd/src/manager/handoff.rs`):
- Next agent: the first lane of `deep-lucina` (claude, cursor, Mistral `vibe`, zcode, free Zen DeepSeek on
  `opencode`) whose provider is registered and wasn't tried yet by this run or the runs it continues. Never Codex
  and never the paid DeepSeek key. The pure decision is `lucina_agents::handoff` (Verus H1-H7,
  `verification/verus/agent_handoff.rs`, six mutants killed by `scripts/verus-mutants-agents.sh`).
- The continuation keeps the cwd and workspace, uncommitted changes included (never reset), the title, the labels
  (a reach thread's `reach` label too), and a no-ask mode when the old run had one and the new provider offers one.
  It gets the chat history (the fork attachment) and a prompt with the workspace's `git status` and the original
  task between `<original-task>` tags, so a second hand-off quotes the same task.
- Links: `lucina.continued-on` / `lucina.continued-provider` on the old run (list bucket `done`, "Continued on …"),
  `lucina.continued-from` on the new one; `lucina.handoff` is `pending` while deciding, `exhausted` when no agent
  is left. `wait`, orchestration finish notices and Lucina's reach watcher follow the continuation, so a reach
  thread still gets its reply.
- A real failure stays a plain error.
- **ACP turn watch** (`providers/acp.rs`, pure rule `lucina_agents::turn_watch`, Verus W1-W5 in
  `verification/verus/acp_turn_watch.rs`): `opencode acp` on Zen's free tier logs `Free usage limit reached`
  and never answers the prompt, so its turn hung as "running" and nothing could hand it on (2026-11-08). agentd
  now tails the agent's own error log during a turn (OpenCode: `~/.local/share/opencode/log/opencode.log`,
  lines for this `session.id` only) and ends the turn as a quota stop on a limit there; and it ends a turn with no
  output for the agent's stall time (OpenCode 300 s, Cursor and Copilot 600 s, custom `acp.toml` agents only with
  `stall_secs`) as a quota stop too. An open tool call or a permission waiting for the owner is never a stall.
  `LUCINA_AGENTD_ACP_STALL_SECS` overrides every stall time (0 = off). Test: `tests/acp_watch.rs` with the fake
  agent `tests/support/fake_acp.rs`, which hangs like opencode.

**Several Antigravity accounts at once (VS-C119).** `crates/lucina-agentd/src/providers/antigravity.rs` runs
multiple Google accounts side by side instead of sharing a single active account:

- **How to add one:** run `lagent accounts add [--label <name>]` (or `POST /providers/antigravity/accounts/login`
  followed by `POST /providers/antigravity/accounts/login/{loginId}/complete`, owner-only). `lagent accounts add`
  prints the Google sign-in link and reads the authorization code or callback URL from standard input (never from a
  command-line argument). Each added account gets its own relative profile directory under
  `~/.gemini/antigravity-cli-acct-<hex>` recorded in `~/.config/lucina-agentd/antigravity-accounts.json`. Sign-in is
  checked solely by token file existence; credentials are never read, copied, or logged. Because `agy` checks the
  desktop keyring first (`ChainedAuth: authenticated via keyring`) and has no flag to disable keyring auth, every
  non-host account session, sign-in, `agy models`, and `agy usage --json` call runs with
  `DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent` (the host's own default profile keeps keyring access). After a
  session starts, agentd verifies the last `applyAuthResult: email=` in the profile's `cli.log` against the chosen
  account; on mismatch the session is ended immediately and never counted toward that account's usage.
  Two things stay shared and nothing leans on them: a session keeps the host's real `HOME` (only `agy usage --json`
  and `agy models`, which have no `--app-data-dir`, get a throwaway `HOME` whose `.gemini/antigravity-cli` is a link
  to that profile), so anything `agy` keeps *outside* the profile directory — `~/.gemini/projects.json`,
  `~/.gemini/config` — is one file every account writes. agentd never reads or writes either path; the profile pin
  and the post-start email check are what decide whose quota is spent. And the keyring block reaches what `agy`
  starts itself: the client advertises `terminal: false` (`providers/acp.rs`) and the session environment is fixed
  when `agy` is spawned, so there is no per-child environment that could hand the bus back, and `agy` has no flag
  for its own keyring lookup alone. A tool inside such a session therefore cannot reach the session bus (`bq` and
  `systemd-run --user` from inside the run fail); a run that must drive it goes on the host's own profile, which
  keeps the bus.
- **How runs are spread:** each session binds to its profile directory for its entire lifetime (persisted in session
  metadata so resumes and daemon restarts stay on the same account). Pass `--account <id or label>`, `account` in
  the create body, or `antigravity@<label>` (`antigravity@<label>/<model>`) to pin an account; unknown or signed-out
  accounts are refused by name. Without an explicit account, agentd chooses among signed-in, non-held accounts with
  `running < max_per_account` (default 2, `LUCINA_AGENTD_ANTIGRAVITY_MAX_PER_ACCOUNT`): accounts with `< 3%` left on
  `gemini-weekly` or `gemini-5h` (or disabled) are taken last; the host's own profile is taken last when others are
  free (`keepHostProfileForOwner`, on by default); then fewest running sessions; then soonest `gemini-weekly` renewal
  first (so unused weekly quota is spent before renewal); then the preferred account set by `lagent accounts switch`;
  then longest ago used (`lastUsed`). The third-party (`3p-*`) bucket group is displayed but never used: `antigravity`
  refuses every model but `gemini-helium` and `gemini-4-hydrogen` (owner, 2027-01-02) unless `allowNonGemini` (`LUCINA_AGENTD_ANTIGRAVITY_ALLOW_NON_GEMINI`) is enabled. When
  all accounts are full, `queue: true` waits in the daemon FIFO queue and non-queued creates return `429`. When a turn
  hits quota (including `Individual quota reached. Please upgrade your subscription to increase your limits. Resets in
  95h6m4s.` as the last line of an otherwise normal turn), the account is held until its reset time (default 5 h),
  persisted atomically in `antigravity-accounts.json`, and the run automatically continues in the same directory on
  another free account (at most once per account; temporary rate limits retry the same account up to twice). Idle and
  errored agents hold no per-caller cap slot (`LUCINA_AGENTD_MAX_AGENTS_PER_CALLER`).
- **Full access (`full_access_providers`):** `~/.config/lucina-agentd/config.toml` sets
  `full_access_providers = ["antigravity", "qoder", "lucinacode"]` (owner decision, 2026-12-31). Owner-started runs
  (`local`, signed-in owner devices, pipeline jobs, chains, quota continuations) that name no mode default to `full`
  on `antigravity` (`--dangerously-skip-permissions` plus instant broadest-allow for any permission request) and
  `bypass_permissions` on `qoder`. `claude` and `codex` are excluded and keep their defaults; non-owner callers (MCP,
  subagents, services, outside callers) can never choose or inherit full-access modes. One function decides this
  mode for every run (`full_access_mode_for_created_by` in `manager.rs`): a create applies it, and so does a chain
  that moves the run to another lane's provider, on the agent's own creator — where the rule says nothing, the
  provider's own default mode applies.
- **How to see it:** `GET /providers/antigravity/accounts` (owner-only) returns every account's identity, `preferred`,
  `isHostProfile`, `addedAt`, `lastUsed`, `running` (`count` and agent `id`/`title` list), `runsThisWeek`, `held`
  (`until`, `reason`), `models`, and `usage` (`checkedAt`, `stale` when older than 1 hour, `groups[]`/`buckets[]` with
  RFC 3339 `resetTime`), beside `summary` (`total`, `signedIn`, `freeNow`, `earliestRenewal`). Usage is polled one
  account at a time (25 s cap, skipped during an open sign-in) via `agy usage --json` with a symlinked shim `HOME` at
  daemon startup, every 15 minutes while active, every 6 hours while idle, after a run ends, and on demand via
  `POST /providers/antigravity/accounts/refresh` (`lagent accounts refresh`). `lagent accounts` prints a local-time
  table with relative countdowns (`in 3 d 22 h`); `lagent accounts --json` prints the full JSON; `lagent accounts dirs`
  prints `<id> <appDataDir>` for signed-in non-held accounts (for `lane`); `lagent providers` shows `"X of Y accounts
  free"`; and `lagent ls` shows `antigravity@<label>` and the run's mode.

### Agent lifecycle

States: `initializing → idle ⇄ running → (idle | error)`, plus `closed` (provider process gone, resumable) and
`archived` (soft delete). A permission request moves a running agent to `waiting_permission` until answered or
expired. Every transition is a timeline item, so the apps, `lagent logs` and the parity harness all read one source.
Paseo keeps timelines only in memory and rebuilds them from each provider's history after a restart, which gives
them a new epoch. agentd writes them to disk, so cursors survive a restart. The wire format (`{epoch, seq}` cursors,
the item types) stays Paseo's.
On restart agentd marks agents that were running as `interrupted` instead of `running` (Paseo 0.13 fixed the same
bug) and delivers pending notify-on-finish messages to parents.

### The guidelines every agent starts with

agentd has one instructions channel and it is the prompt. On the **first turn of a session** only, `Manager::start_turn`
(`crates/lucina-agentd/src/guidelines.rs`) puts `docs/agent-guidelines.md` in front of everything else the provider is
handed — `<guidelines>…</guidelines>`, then the project's Lucinavira memory when it has any, then a fork's chat history, then the
prompt — for every provider alike. A resumed
session, a later turn, and an external agent (which agentd sends nothing to) carry no block. The text is read from the
**trunk** of the repo holding the agent's cwd — `git show <trunk>:docs/agent-guidelines.md`, the trunk being what
`trunks::resolve` decides and the ref its `base_ref()` names (`origin/<trunk>`, or the local branch when that remote ref
has never been fetched) — never from the working tree and never from the branch the agent itself works on, so a run
cannot loosen the rules it is given. A file over **4096 bytes** is not injected at all: the run is started anyway and
told why, in its timeline and in the log (`guidelines not injected: N bytes, cap 4096`). No repo, no trunk, no file or
an empty one is no guidelines, exactly as before this existed. The twelve hex characters of the injected text's sha256
go on the agent record (`guidelinesHash`, and the `agents.guidelines_hash` column) and into `lagent inspect`, so a later
job can count which runs saw which version. The read is one `git` child process, off the state mutex and given five
seconds: nothing here may fail or delay a turn. Test: `tests/guidelines.rs`.

### The memory a new agent on a project starts from

A project is still the directory record in agentd's SQLite. Its memory is Lucinavira, the store on that
checkout, `<project>/.lucinavira/` (`decisions.jsonl`, `roadmap.yaml`, `sessions.jsonl`), not a second database
and not Honcho. On the same first turn, after the guidelines, `project_memory` renders the current phase,
decisions still in force (a reverted or outdated one is left out; a `do_not_revert` one is kept), and the two
newest sessions, inside `<lucinavira>…</lucinavira>`. The brief says Lucinavira. A linked worktree uses the
main checkout's store, unless `LUCINAVIRA_WORKTREE_ISOLATED` is set (`CODEVIRA_WORKTREE_ISOLATED` still
counts). No store, or only an auto-generated stub phase, injects nothing. `decisions.jsonl` over a megabyte
is not injected; the turn starts and the timeline says so. The twelve hex characters of the brief go on the
agent record (`projectMemoryHash`) and into `lagent inspect`. A later turn of the same session does not carry
it again. The read is off the state mutex and given five seconds.

A checkout that still has only `.codevira/` is read from there. New decisions are written to `.lucinavira/`,
and the next id continues past ids already in `.codevira`. When both directories exist, decisions and sessions
are read from both (the old file first) and the roadmap in `.lucinavira` wins once it exists.

`lagent project memory <id>` prints that brief. `lagent project remember <id> "<decision>"` appends a decision
in the same JSONL shape (and a digest line) under the same file lock, so the next new agent sees it. Honcho
stays the owner's conversational memory; it is not copied into a coding agent's prompt.
Test: `tests/project_memory.rs`.

### Finished-run gate (owner: "smartest and consistent")

Every run ends with the same three checks, and the run card shows all three. This follows current practice for
agent output (tests are a proxy; run the proof yourself; detect test tampering; add a trajectory judge):

1. **diffgate**, always: stubs, TODO markers, skipped or removed tests and assertions, deleted checks.
2. **Proof command**, run by agentd itself, never taken from the agent's report:
   - The workspace declares it in `.lucina/agents.toml` (`verify = "cargo test -p foo"`), or the run passes it.
   - With `heavy = true` it goes through `verify-gate`, one at a time.
   - With no proof command the run is `unverified`, never `verified`.
3. **Judge**: a cheap model reads the task, the diff and a summary of the trajectory, and flags runs that look
   like reward hacking (hard-coded answers, edited tests, claims the diff does not support). It is advisory: it can
   mark a run `suspicious`, never `verified`.

Result: `verified` (1 and 2 pass, 3 clean), `refused` (1 or 2 failed; refusals go back to the same session as a
follow-up when the run asked for auto-fix), `suspicious`, or `unverified`.

How agentd runs it (phase 3, `crates/lucina-agentd/src/manager/gate.rs`, verdict kernel `run_gate`, Verus V1-V5):

- **Base:** when a turn starts in a git workspace, agentd records the commit it starts from. If the tree was already
  dirty it uses `git stash create`, so earlier edits count as part of the base. The gate runs when a turn completes
  and the workspace differs from that base: tracked edits, or new untracked files. A turn that changes nothing, or a
  run outside git, gets no gate.
- **Proof:** the run's own `verify`, from `lagent run --verify` or `POST /agents` `verify`. Otherwise the workspace's
  `.lucina/agents.toml` `verify`, read **from the base commit**, so a run can't weaken its own proof. A run that edits
  that file is `tampered`, and the verdict is `suspicious`. `heavy` (or `--heavy`) runs the proof through
  `verify-gate`.
- **Judge:** the Claude CLI with Claude Haiku 5.5, no tools and no MCP servers, in a temp dir. It reads the task, the
  run's activity and the diff (up to 40,000 characters). `LUCINA_AGENTD_JUDGE` replaces it with any command that
  prints `{"suspicious": bool, "reasons": []}`, or turns it `off`. It doesn't run once a check has failed, and a judge
  that can't answer is `skipped` and never blocks a run.
- **Auto-fix:** `--auto-fix N` (at most 5) sends the refusals back to the same session as a follow-up. The next gate
  covers everything since the original base.
- **Where it shows:** the result is on the agent as `gate`: verdict, each check, the details, the proof command, the
  base, the round. A timeline note says the same. `lagent wait --gate` and `lagent run --gate` wait for it.

### Permissions

A provider's permission request keeps Paseo's shape in the agent's `pendingPermissions`, and agentd also files it
in its permission book with an expiry (`LUCINA_AGENTD_PERMISSION_TTL_SECS`, default 1 h). Every answer and expiry goes
through the `permission_gate` kernel (Verus G1-G7):

- **Who answers:** the owner only. That is `lagent permit` on nezopt, or one of the owner's devices through
  secretary-server, which sets `X-Lucina-Origin: device:<id>`. It can be answered from the web app, Secretary Code,
  iOS or Android.
- **Who never answers:** an MCP token (`X-Lucina-Origin: mcp…`), a loopback TCP caller, and any process an agent
  started. agentd reads the caller's pid from the socket and refuses it when a provider pid is among its ancestors,
  or is its process group or session. This is best-effort while agents share the owner's uid; the agents uid closes
  it (Security requirement 6). It is the same rule as Lucina's confirmation gate, C2.
- **When:** an answer counts once, and only before the request expires. An unanswered request is denied when it
  expires, with a timeline note.
- **Tool policy:** an agent's `toolPolicy.preapproved` grants (exact `{kind: "mcp", server, tool}`) are allowed at
  once and never shown as pending. A grant can only allow an agent request, never an external one.
- **Approve-all switch:** `lagent permit auto on|off|status` toggles a persistent switch (`approve-all.json` in the
  daemon state folder, off by default) without restarting agentd. Only callers on the local unix socket may change it
  (`Origin::Local`); MCP callers, agent processes, remote devices and loopback TCP callers are refused (403). While on,
  tool permission requests (`kind: "tool"`) from agents supervised by this daemon are auto-approved immediately on the
  preapproved path (never pending, no push, no owner approval, one redacted info log line), and switching it on allows
  any already-pending local agent tool requests and withdraws their owner approvals. External requests (`ext_*`),
  requests from external agents outside this daemon, questions (`kind: "question"`), plans/modes and anything else on
  the signed owner approval path are never auto-approved.
- **Pushes:** secretary-server pushes `agent` notifications (`data: {kind, agentId, reason, requestId, actions}`,
  with Allow and Deny actions) to the owner's devices. While an app is in front it keeps them in the inbox instead
  (Paseo's rule). When the approvals bridge files an owner approval for a permission request, the separate `agent` push
  for that same request is suppressed so each question sends one notification; when the bridge is off or fails to file
  it, the `agent` push is sent as usual.

**External requests** (the Infisical broker asking before it hands out a secret) use the same gate:

- `POST /permissions {kind: "external", source, title, description, details, expiresInSec}` creates one (10 to
  3600 s, default 300). An MCP or agent caller gets 403.
- `GET /permissions/{id}?waitMs=` long-polls until it is answered or expires. The stream also carries `permission`
  events.
- `POST /permissions/{id} {behavior, message}` answers it, as does `lagent permit allow|deny ext_…`.
- They are not stored: after a daemon restart the caller gets 404 and treats that as denied.
- secretary-server exposes them in phase 7, with a broker service token that has the `permissions.request` scope.

### Workspaces and worktrees

- A workspace is a repo checkout. A worktree workspace is created with the owner's `wt add <name> <base>`, so it
  lives in `~/Projects/.worktrees/<Repo>/<name>`, never as a sibling in `~/Projects` and never in `~/.paseo`.
- Branch names come from the task: `agent/<slug>` by default. Codex runs in SecretaryIOS use `codex/<topic>` from
  `lucina-rs` and never the main checkout. A guard kernel refuses any write workspace that is a main checkout.
- Every worktree has an owner agent and a lifecycle. When its branch is merged, agentd removes it
  (`git worktree remove`, then `git branch -d`), as the owner's rule says. An archived agent's clean, fully merged
  worktree goes too, and `wt prune` still runs daily for the rest. This fixes Paseo's 12 GB of leftover worktrees.
- Agents share one `CARGO_TARGET_DIR` per repo under `~/.cache/cargo-target/`.
- Diffs: "All changes" since the branch base (Paseo 0.13's default), uncommitted, and per commit, computed with
  `--no-color --no-ext-diff` so the owner's git settings can't break them. Diff comments go to the agent as a
  follow-up ("Send feedback").
- The file explorer can list, read and download files. Uploads go through Lucina Drive, which already handles
  media and sizes.

How phase 4 built it (`crates/lucina-agentd/src/workspaces/`, guard kernel `worktree_guard`, Verus W1-W7):

- **Registry:** projects and workspaces are JSON records in agentd's SQLite.
  - Each directory gets its own project, and a bare `lagent run` makes a local workspace for its cwd, as Paseo does.
  - `lagent project …`, `lagent workspace …` and `lagent clone` keep Paseo's outputs and error codes.
- **Worktrees:** created with `wt add <branch> [base]`. The directory is the branch with `/` turned into `-`, under
  `$WT_ROOT/<Repo>/`.
  - Branch names: `--new-branch`, else the slug, else `agent/<slug of the prompt>`, else an adjective-noun name.
  - Codex in SecretaryIOS defaults to `codex/<…>` from `lucina-rs`.
  - checkout-branch makes a copy (`main-1`) when the branch is checked out elsewhere.
  - checkout-pr fetches `pull/<n>/head`. A fork's pull request is untrusted: its scripts wait for `workspace setup`,
    which only the owner may run.
- **Generated names:** a worktree made from a prompt gets a title and branch from an internal agent.
  - It uses Paseo's naming prompt, with `LUCINA_AGENTD_METADATA_PROVIDER`, default `claude/claude-haiku-5-5`.
  - The placeholder branch is renamed only while it is still checked out.
- **Guard** (`worktree_guard`, checked before every agent start and every chain lane):
  - an agent that can edit never runs in a main checkout under `~/Projects`, unless the owner passes
    `--allow-main-checkout` (an MCP token or an agent can't);
  - plan mode may run there;
  - a worktree outside `~/Projects/.worktrees/<Repo>/` is refused;
  - Codex in SecretaryIOS runs only in a worktree on `codex/` from `lucina-rs`, with no override.
- **Removal:**
  - Archive closes the workspace's agents, as Paseo does, and runs teardown.
  - The worktree goes only if agentd made it and it is clean. Its branch goes only when merged (`git branch -d`).
  - The merge sweep runs every 10 minutes, and on `lagent workspace sweep`. It removes worktrees merged into their
    base, or whose pull request GitHub shows as merged at the local head.
  - The sweep never removes a branch that never moved past its starting commit.
- **Setup:** `paseo.json` `worktree.setup` runs in the background with Paseo's `PASEO_*` variables, plus `LUCINA_*`
  aliases and a port per worktree. It stops at the first failure.
- **Agents:** they get `LUCINA_AGENT_ID` and `LUCINA_WORKSPACE_ID`, so a nested `lagent run` reuses the workspace.
  In a Rust repo they also get `CARGO_TARGET_DIR=~/.cache/cargo-target/<repo>`.
- **Diffs, status and files** match Paseo's own client in the differential test.
  - Commits can name their author, because nezopt has no global git identity.
  - Push and pull requests are owner-only.

### Terminals, scripts and services

- PTYs (`portable-pty`) live in agentd and survive client disconnects. (Phase 5: the two forwarders on the way
  from p1 carry no upgrade, so the output streams as SSE with byte offsets for resume, and input is a POST; see
  `agents-api.md`.)
  They stream to xterm.js on the
  web and desktop, SwiftTerm on iOS, and a terminal view on Android. Pasting images and dropping files into a
  terminal works, as in Paseo 0.13.
- Scripts are declared in `.lucina/agents.toml` (`[scripts.dev] cmd = "…", port = "auto", health = "/health"`).
  Ports are allocated from 4100-4999 without collisions. They run in capped scopes (`systemd-run --user --scope -p
  CPUQuota=…`), as the owner requires for background CPU work. Their services are proxied by path under
  `/v1/agents/workspaces/{id}/services/{name}/`.
- When a workspace is archived its scripts and terminals stop. Forgotten processes are what the owner minds.

### Schedules, heartbeats, subagents, hosts

- Schedules are cron-like records in agentd's database (`lagent schedule add "0 7 * * 1-5" --provider … prompt`),
  listed and edited from the apps. They are not systemd timers.
- Heartbeats are an agent's periodic self-check-ins, as in Paseo.
- Subagents: an agent may start agents through the agentd MCP tools. Parents get one message with the child's
  report and finish notice (0.13). Built in phase 6: `lagent mcp` (server `lucina-agents`) is attached to every
  Claude, Codex and ACP agent; the daemon knows the calling agent from its process tree, limits delegation to depth 1 (as
  lucina-delegate) and lets an agent act only on its own subagents (`docs/design/agents-api.md`, phase 6).
- Connected hosts: one agentd talks to another over SSH or Lucina Link. The Mac can run an agentd for Xcode work and
  show up as a host.

### Plugins and catalog

`lucina-plugin.json` manifests with Paseo's extension points: panels (workspace, agent, file), timeline
transformers, turn hooks, composer pills and translations. The web and Secretary Code load plugin UI as ES modules
in a sandboxed iframe, and server-side hooks run as commands in a capped scope. The catalog (our Hub) is a list of
plugin sources on the owner's own git server. This is the last phase.

## API through secretary-server

secretary-server mounts `/v1/agents/*` and forwards to agentd's socket after its usual owner/device auth, rate
limits and audit. Push uses the existing notify module. Remote access comes for free through Lucina Link.

- REST: `GET/POST /v1/agents`, `GET/PATCH/DELETE /v1/agents/{id}`, `POST /v1/agents/{id}/{send|steer|stop|archive}`,
  `GET /v1/agents/{id}/timeline?after=`, `GET /v1/agents/search?q=`, `GET/POST /v1/agents/permissions[/{id}]`,
  `/v1/agents/workspaces[/{id}/{diff|files|scripts|services}]`, `/v1/agents/schedules`, `/v1/agents/hosts`,
  `/v1/agents/usage`, `/v1/agents/providers`.
- Streams: `GET /v1/agents/stream` (SSE: agent states, timeline items, permissions) and
  `GET /v1/agents/terminals/{id}/stream` (SSE; phase 5: the forwarders carry no upgrade).
- The wire types live in `lucina-agents`, so the server, the MCP and the apps can't drift.

## QR login (Discord-style), for every Secretary client

Paseo's QR only pairs one daemon. Lucina's QR signs a new client in to the owner's account, as Discord does:

1. A client that isn't signed in (Secretary Code, the web app, a new phone, a remote agentd host) generates an
   ephemeral X25519 key pair. It calls `POST /v1/auth/qr` with its public key and device name, and gets back
   `{challenge_id, expires_in: 120}`. It shows a QR with `secretary://login/<challenge_id>#<pubkey fingerprint>`
   and waits on `GET /v1/auth/qr/{id}` (SSE).
2. The owner scans it with a signed-in Secretary app. The app shows the new device's name, platform, IP and
   approximate place, plus a fingerprint check, and asks for Face ID or the device passcode.
3. On approval the server issues a new device token. It encrypts the token to the client's public key, so neither
   the QR nor the waiting stream can be replayed by someone who only saw them. The new device appears in the
   device list and can be revoked like any other.
4. A challenge can be used once and dies after 120 s. It can be approved only by an authenticated device of the owner,
   never by an MCP token. Password login stays as the fallback.

## Lucina MCP tools (secretary-mcp)

A new scope `agents`, granted per token, separate from `write`. Hermes gets a token with `read` + `agents`.

- Agents: `agents_list`, `agent_run`, `agent_send`, `agent_logs`, `agent_wait`, `agent_stop`, `agent_archive`,
  `agent_inspect`, `agents_search`.
- Workspaces: `workspaces_list`, `workspace_create` (worktree via `wt`), `workspace_diff`, `files_list`, `file_read`.
- Terminals and scripts: `terminal_list`, `terminal_read`, `terminal_send` (keys into a terminal the agent owns),
  `scripts_list`, `script_start`, `script_stop`.
- Other: `schedules_list`, `schedule_add`, `schedule_remove`, `permissions_list` (read only), `agents_usage`.

MCP-origin runs can't answer permissions and can't change schedules they didn't create. Delegation depth is
limited, as in lucina-delegate.

## One protocol and one UI for agents and coding sessions

Secretary Code is becoming a full Lucina client: it embeds the SecretaryIOS web app, and its coding sessions show up
on the phone. It doesn't get a second protocol for that.

- **Protocol:** `/v1/agents/*` with the `lucina-agents` wire types is the only API for agents and coding sessions,
  on every client.
- **Secretary Code sessions** are agents with provider `secretary-code`, `external: true` and `host: "mac"`:
  - Secretary Code registers each session with `POST /v1/agents`.
  - It posts the session's timeline items to `POST /v1/agents/{id}/events`.
  - It receives `agent.command` events (send, steer, stop, permission answers) for the sessions it owns on the
    stream.
- **External agents, auth:**
  - A `secretary-code` agent is registered with the desktop's existing Secretary device token. The agent records
    that device as its `ownerDeviceId`.
  - Only that device can post its events and receive its `agent.command`s.
  - Any of the owner's signed-in devices (phone, web) can send, steer, stop and answer permissions. Those become
    commands queued for the owning device.
  - Other devices, and MCP tokens, can't post events for it.
- **Resumable delivery:**
  - Every stream event has a monotonic `id:`, and a client reconnecting with `Last-Event-ID` gets what it missed.
    Events are kept for 24 h or 10,000 entries; a client that fell further behind gets `stream.reset` and refetches.
  - `agent.command`s are also stored until the owning device acknowledges them
    (`POST /v1/agents/{id}/commands/{commandId}/ack`), so a Mac that sleeps misses none.
  - A command not acknowledged in 24 h expires. An expired permission answer counts as denied.
- **UI:** the web `/agents` plugin is the agents UI everywhere. Secretary Code's `agents` slot loads it from the
  embedded web app. iOS and Android add native screens only for notification actions and the QR scanner.
- **Ownership:** this design builds agentd, the API, the MCP tools and the web plugin. The Secretary Code session
  builds the desktop embedding, the `secretary-code` provider client, and the Mac build.

## Security requirements (from the Paseo reverse-engineering)

Source: nezopt `~/Projects/ReverseEngineering/paseo/HANDOFF-lucina-integration.md` §5-§6, from a full decompilation of
the Paseo 0.13.2 Android app. These are design requirements. Each one has a row in the parity matrix (SEC rows).

1. **Trust boundary first.** Whatever can drive agents can run commands on nezopt and the desktop. Paseo's phone-side
   scopes `hub.execute`, `daemon.manage`, `access.manage` and `tunnel.manage` amount to remote code execution by design.
   - The agent-facing surface gets its own separate, revocable, tool-scoped token: secretary-mcp scope `agents`, plus
     `read`. It is never the owner's token.
   - Reads are allowed. Mutating Lucina tools (`reminder_create`, `task_add`, `shopping_add`, `calendar_create` and
     the like) need the owner's confirmation when an agent calls them, because agents are remotely driven. The
     confirmation goes through the same permission flow as agent permissions (Allow/Deny push).
   - A stolen agent token is not the owner's identity: it can't answer permissions, change scopes or rotate tokens.
2. **Lucina as an MCP server attached to agents.** This is Paseo's `mcpServers` pattern.
   - agentd attaches the Lucina agent MCP to each agent through the provider's MCP config, with that agent's scoped
     token and a deliberate `toolPolicy`: reads preapproved, mutations gated. It sets `supportsMcpServers` per
     provider.
   - The token is handed to the agent process at launch. It is never written to a file the agent can read.
3. **Token hygiene.** Today the owner's Lucina MCP bearer token sits in plaintext in `~/.claude.json` (Mac and
   nezopt), and the lucina-link tunnel credentials in `~/.config/lucina-link/secrets.env`. Any agent with file access
   can read both.
   - Agent runs can't read those paths: agentd launches providers with deny-read rules for them (bubblewrap, as in
     lucina-delegate's sandbox, or a separate uid; see below).
   - Secrets for agents come from the Infisical broker (`infisical-brokerd`, built by another session), not from
     dotfiles.
     - They live in their own Infisical project `agents` (env `prod`, root `/`). Its broker identity `broker-agents`
       can read only that project, not Lucina/prod. Custom roles are Enterprise-only, so folder scoping isn't
       possible.
     - agentd is a `services`-class broker caller and uses the `exec` op:
       `infisical-broker exec --env VAR=secret://agents/prod#KEY -- <provider>`, or the same op over the socket.
     - Its caller entry is bound to the unit (`bind_unit = "lucina-agentd.service"`), so only processes in that
       unit's cgroup can use its token.
     - Keys: `LUCINA_MCP_AGENTS_TOKEN` (the `read`+`agents` token for the Lucina agent MCP). Provider API keys go
       under their own names when a provider needs one.
   - Once the scoped token exists, rotate the owner token. The owner decides when.
4. **No weak spots copied from Paseo.**
   - No plaintext or legacy hello: Paseo has `acceptLegacyHello`, `shouldIgnorePostHelloPlaintext` and
     `usesCleartextTraffic`.
   - No cleartext transport: pairing and device auth go only through secretary-server's device tokens, over TLS (Lucina
     Link), and agentd itself listens only on a unix socket (or loopback).
   - The QR login (above) is the only pairing path.
5. **Phone apps ask only for what a feature needs.** No screen overlay (`SYSTEM_ALERT_WINDOW`), no boot auto-start,
   no extra launcher-badge permissions. Camera only for the QR scanner, microphone only for dictation, each requested
   when the feature is first used.
6. **Same-uid limit.** Until agent processes run under their own uid, anything running as `nez` can read the owner's
   files. The hardening path is agentd launching providers under a dedicated agents uid that can't read `~nez`.
   - That needs root once, so the owner approves it first. It is a separate step from the broker's `secretsd`
     (uid 995, already approved).
   - P0 found by the broker session (2026-10-27): `~/secrets/nezopt-sudo.honcho` and its AES key
     `~/secrets/honcho-aes256.key` are both readable by `nez`, so any agent running as `nez` can sudo.
   - The agents uid fixes this for agents agentd launches. Interactive Claude and Codex sessions running as `nez`
     stay exposed until the owner moves that blob.

## Create caps, provider breaker and failed agents (AGENT-01)

Settings are environment variables of `lucina-agentd` (no config file). Code: `crates/lucina-agentd/src/manager/breaker.rs`.

| Variable | Default | Meaning |
| --- | --- | --- |
| `LUCINA_AGENTD_MAX_AGENTS_PER_CALLER` | 4 | live spawned agents (starting, running, idle) one caller may hold; 0 = no limit, which is what nezopt runs with (owner, 2027-01-02) |
| `LUCINA_AGENTD_MAX_CREATES_PER_MINUTE` | 4 | creates one caller may make in a rolling 60 s |
| `LUCINA_AGENTD_MAX_AGENTS_HOST` | 12 | live spawned agents on the host |

`0` turns a cap off. The caller is the identity the API derives (`local`, `device:<id>`, `mcp:<id>`, `agent:<id>`). A create over a cap is refused with HTTP 429 (`AGENT_LIMIT`), naming the cap, the count and who holds the slots; nothing is spawned. The caps count ONLY agents made through the agent create route (`Manager::create`) for which agentd spawns a provider process. They do not count worker runs of `lagent work start` (lane's own pool limits those), merge or deploy jobs (the pipeline), `claude-session` and other external agents, helper agents, or hand-off continuations, and they never refuse any of those.

An agent that turns `error` and is not being handed on releases its provider process and every process under it (its process group, plus descendants found through `/proc`); its row keeps status `error`, log and timeline, and a later `send` starts a new session.

A turn that fails on authentication ("Failed to authenticate"), or on a quota or usage limit, trips that provider's breaker: `create` for it is refused (HTTP 503, `PROVIDER_TRIPPED`) before anything is spawned. A quota error that carries a reset time (`resets_at=<RFC 3339>`, `resets 8pm`, `resets Nov 4, 12pm (UTC)`) clears the breaker at that time. Otherwise it clears on the first successful turn of an agent with that provider, or by hand: `lagent providers clear <provider>` (owner only). The state is kept in `<state dir>/provider-breaker.json`. The trip is logged once as a `tracing` warning, `provider breaker tripped`. The owner sees it without the log: `GET /providers` answers each provider with a `breaker` (`{"state":"closed"}`, or `open` with its reason, detail, since and the reset time when there is one), and `lagent providers` shows that in a `BREAKER` column.

## Who gets the work: free agents first (VS-C150)

Owner, 2027-01-02: one of his Antigravity accounts stood at 100 % while the work went to Claude. Nothing looked
at free quota before an agent was picked: `lagent run` started Claude unless told otherwise, `auto` knew Qoder and
the local model, and a run that hit its limit was handed on along a list that held only Qoder.

One decision now stands behind all of them (`src/router.rs`, pure; `src/manager/routing.rs` reads the live facts):
`provider: auto`, which is what `lagent run` and `agent_run` do when no provider is named; the hand-off of a run
that stopped on a limit; the "work goes on with …" of the provider watch; `GET /routing` and `lagent route`.

- **The kind of work decides the tier.** `build` (the default) and `plan`: the free agents (Qoder, Antigravity; Zen
  for public repositories only), then Claude Haiku. `easy`, which includes reading: Claude Haiku first, then the free
  ones. `background`, work nobody waits for: the free ones, then the local model. Opus, Sonnet, Codex and the paid
  lanes are never picked. A repository of `local_only_repos` (LucinaNet) goes to the local model only.
- **Inside a tier, what would be lost soonest goes first:** the share that is left, divided by the hours until it
  renews (the longest window counts for this). Qoder says no number; its free use ends every day at 16:00 UTC, so it
  counts as a full day's window. An agent without a reading counts as a fresh week: it neither always wins nor starves.
  A tie goes to the one with fewer runs, then to the configured order.
- **Any spent window takes an agent out** until the last of them renews; a reading whose renewal has passed counts as
  full again. 20 % of the owner's own Antigravity account and 15 % of the Claude limits stay his.
- **Nobody is asked anything to decide.** Antigravity accounts are polled (`agy usage`, no tokens), Claude reports its
  limits in every run (`rate_limit_event`), a tripped breaker and an outage that `lane` saw (`lane cooldown`) count.
- **Nobody may go around it by habit:** `lagent run --provider claude` for work that is not `--kind easy` is refused
  while a free agent is open, and says which; `--pin` insists.
- The run says why it is where it is: `lucina.kind`, `lucina.routing-reason`, `lucina.fallback-from` and `-reason`.

- **`paused = ["claude"]` stops a provider** (VS-C153, owner, 2027-01-02): no run by name, no chain, no takeover, no further
  turn, until the name is taken out of the file. No restart either way.

`[routing]` in `~/.config/lucina-agentd/config.toml`, read at every decision; each key has a default:
`reserve` (0.03), `owner_account_reserve` (0.2), `subscription_reserve` (0.15), `public_repos` (`SecretaryIOS`, `Vesta`),
`local_only_repos` (`LucinaNet`), and `agents`, the whole list with `name`, `provider`, `model`,
`thinking`, `mode`, `tier` (`free`, `free_public`, `subscription`, `local`), `renews_daily_at`, `lane`.

Where the idea comes from (read 2027-01-02, nothing copied): leveret #263 scores an account by what is left over the time
to its renewal and gives an unknown one a fresh week; the expiring-first scheduler of CLIProxyAPI
(Plugins-Store #249) uses the account that renews soonest, by its longest window, and trusts only recent readings;
MultiLLM-Proxy #55 and subrouter #538 decide from readings that exist anyway and do not poll an account that is known
to be empty.

## When a provider runs out and comes back (VS-C130)

A provider that runs out (a quota, a lane that is cooling, an Antigravity account that is held, a login that has died) used to stay refused until somebody tried it. Now the service follows it. Code: `crates/lucina-agentd/src/manager/provider_back.rs`. By hand: `lagent providers watch <provider>` (tell me when it is back), `lagent providers ask <provider>` (ask now), `lagent providers log` (the last 50 outs and backs).

**What is followed.** A tripped breaker, an Antigravity account that is held, and a lane that is cooling or whose newest run ended on a quota. The lane is read with `lane cooldown ls` and `lane ls`. The path of `lane` is `LUCINA_AGENTD_LANE` (default `~/.local/bin/lane`); `off` turns the lane part off. Without a lane the providers are still followed.

**When it asks.** At the reset time the provider gave, plus one minute. Besides that, every ten minutes, because a reset often comes earlier than said. One question at a time per provider, and never longer than 60 seconds. The question is the cheapest one there is: `lane probe --lane <name>` for a lane, the usage query for an Antigravity account, and otherwise the provider's own reply-with-ok run.

**What is never asked.** A provider that costs money to ask. Only the providers and lanes in `free_only` are asked; the others are followed and never asked. A dead login is not asked at all: the owner is told to sign in, once.

**Coming back.** The first good answer clears the breaker, the hold or the cooldown, and writes one `provider_back` event with the provider, the account, how long it was out and how many runs waited for it. A provider that comes back and runs out again within five minutes is not told as back on one good answer: the next notice waits for a second good answer one minute later. Several accounts of one provider within five minutes are one notice to the owner.

**What is said.**
- To the owner: a push titled `<Provider> is back`, for example `Qoder is back`, with the body `Out for 1 h 48 min. 5 paused jobs go on.` or `Nothing was waiting.`. When a provider runs out while something was running or waiting on it: `<Provider> is out until about 17:00. Work goes on with Antigravity.` Quiet hours are the server's, as everywhere else.
- To the chats and agents that held or started a run that stopped on the provider, and to the ones that asked with `lagent providers watch`: one message each.
- On the pages: `GET /providers`, `GET /capabilities` and `lagent providers` show `outSince` (out since), `expectedBack`, `lastAsked` (last asked) and `backSince` (back since). The event stream carries a `provider_back` event.

**What waited goes on.** With `resume_on_provider_back` on, an agent that stopped on the provider is continued by itself, in its own session, oldest first, the owner's own runs before the others. At most two a minute, and never above the create caps. An agent that was archived, taken on by another agent, or replaced by a newer run in the same directory is left alone. For a lane the service runs `lane resume-held --lane <name>` when that command exists. Each continued run gets one line in its timeline that says why it goes on.

**Restarts.** The watch keeps what it knows in `<state dir>/provider-watch.json`, beside the breaker's file, and reads it back when the service starts. The outages it follows are the live ones (the breaker file, the accounts manifest and the cooldown markers), so after a restart it asks again where it should.

**Settings.** The watch's settings are in `~/.config/lucina-agentd/config.toml`, or in the file `LUCINA_AGENTD_CONFIG` names. A key that is not there keeps its default; a file that does not read gives the defaults.

| Key | Default | Meaning |
| --- | --- | --- |
| `free_only` | `["qoder", "antigravity", "zen-free"]` | the providers and lanes that may be asked whether they are back; the others are never asked. An empty list keeps the default. |
| `notify_provider_back` | `true` | one push to the owner when a provider comes back |
| `notify_provider_out` | `true` | one push to the owner when a provider runs out and something was running or waiting on it |
| `resume_on_provider_back` | `true` | continue what stopped on the provider, by itself, when it comes back |

Fixed in the code, not settings: the question at the reset plus 1 minute and every 10 minutes; a question takes at most 60 seconds; the flap window is 5 minutes; the second good answer comes 1 minute after the first; at most 2 continued runs a minute.

## Coming back to work

Four commands cover returning to paused, cut-off, or finished work across worktrees and chats:

- **`left`**: shows worktrees and sessions with uncommitted files, unmerged commits, or unfinished runs (`GET /left`). Filter by lead, repo, session, or `--all` for clean merged rows.
  ```sh
  lagent left --lead TC --repo SecretaryIOS
  ```
- **`resume`**: restarts or continues cut-off or stopped agents by id, run id, or workspace (`POST /agents/resume`). Supports `--dry-run`, `--provider`/`--model`, `--all-cut-off`, and `--again`.
  ```sh
  lagent resume TC-R443 --dry-run
  ```
- **`archive`**: hides one or many agents from the active list in one pass over the store (`POST /agents/archive`) without deleting any file or worktree. With a filter (`--lead`, `--repo`, `--ended`, `--older-than`), running agents, queued agents, and worktrees with uncommitted files or commits on no other branch are skipped and listed with the reason unless named by id with `--force`. Use `lagent ls --ended` or `lagent ls --archived` with the same filters to inspect first.
  ```sh
  lagent archive --lead TC --ended --older-than 2d --dry-run
  ```
- **`unarchive`**: restores one or many archived chats (`POST /agents/unarchive`) and keeps their place in the list (`createdAt`). If a worktree directory is gone, it warns and names the branch if that branch still exists in the main repository.
  ```sh
  lagent unarchive --lead TC --repo SecretaryIOS
  ```

Every command accepts `--json`. The same four operations are available to agents through MCP (`agents_left`, `agent_resume`, `agents_archive`, `agents_unarchive`).

## UIs

- **Web** (Solid, `web/`): an Agents plugin at `/agents` in `PLUGIN_PATHS` (`web/src/views/Shell.tsx`) and the grid in
  `web/src/views/Plugins.tsx`. Pages: agents list with status rings, agent chat (timeline, composer with Whisper
  dictation and images, steer and stop), permissions inbox, workspace (All changes diff with comments, files,
  terminals, scripts), schedules, usage.
- **Secretary Code** (desktop, gvitolocs/SecretaryCode): the panel reuses the existing docked `agents` slot instead of
  adding a third panel.
  - Where it is: `packages/desktop/src/main/secretary/panel.ts` places the slot. `lane-window.ts`
    `codingLanesView()` serves `src/renderer/secretary-lanes/` over `secretary-coding://`.
  - The local lane launcher (`lanes.ts`, `lane-process.ts`, and `lane-ipc.ts` on channel `secretary:lanes`) moves
    to `/v1/agents/*`. The preload bridge `window.electron.codingLanes` (`CodingLanes` in `preload/types.ts`) keeps
    its shape, or gets a version bump.
  - Agent failures can also be reported through `sc-diagnostics` (`kind: "error"`, `context.lane`).
  - The Secretary Code session owns the integration, build and install on the Mac. At phase 8 it gets a spec with
    the endpoints, auth, and the event and stream shapes. engine-rs has no multi-agent orchestration to reuse.
- **iOS** (SwiftUI, `ios/Secretary/Features/Agents`) and **Android** (`android/secretary`): agents list, chat,
  permission actions from the notification, diff viewer, terminal, QR scanner for login approval.

## Verification

Pure kernels in `lucina-agents` with Verus proofs in `verification/verus/` and differential tests against the
production functions, following the pattern of `confirmation_gate.rs`. They run through `scripts/verify.sh` under
`~/.local/bin/verify-gate`.

- `agent_lifecycle`: only allowed transitions; archived is terminal except unarchive; restart never leaves `running`.
- `permission_gate`: one answer per request, only before expiry, only from an owner device, never from MCP;
  expiry denies.
- `worktree_guard`: a write workspace is always under `~/Projects/.worktrees/<Repo>/`, never a main checkout.
  Codex branches are `codex/*` from `lucina-rs`.
- `qr_login`: a challenge is single use, approved by an owner device before expiry, and its token is bound to the
  challenge key.
- `port_alloc`: allocated ports are unique and in range.
- `run_gate`: `verified` implies diffgate pass and proof pass and no judge flag.

**Parity**: `docs/design/agents-parity.md` keeps the feature matrix. For each feature, a differential test in
`crates/lucina-agentd/tests/paseo_diff/` runs the same scenario through `paseo` (mock providers) and through `lagent`.
It normalizes ids and times, then compares the lifecycle states, the timeline item kinds and order, the worktree and
branch result, and the exit status. The tests run only when `PASEO_DIFF=1` and Paseo is reachable, so they stop
once Paseo is retired.

## Phases

Each phase gets its own `wt` worktree and branch from `lucina-rs` (or SecretaryCode `main`), its own tests, and a
parity check before the next phase starts. Implementation goes to the Claude CLI lane (`lane run --category deep`).
Every result is reviewed with `git diff`, diffgate, build and tests, and screenshots for UI.

**Order (owner, 2026-10-27):** 0, 1, 2, 3, 4, then 7 and 9, then 5, 6 and 8, then 10 and 11. The numbers stay as
they are, so the matrix rows keep their phase.

| # | Phase | Done when |
|---|---|---|
| 0 | Design, parity matrix, Paseo upgraded to 0.13.2 | this document |
| 1 | `lucina-agents` types and lifecycle kernel, agentd skeleton, storage, mock providers, `lagent` run/ls/logs/wait/stop/send/archive/delete/inspect, differential harness | mock scenarios match Paseo |
| 2 | Providers claude, codex, opencode, cursor; then acp, pi, zcode; chains and quota fall-through; import; usage | one real run per provider |
| 3 | Permissions, the finished-run gate, notifications | a real permission answered with `lagent permit` (done); from the phone once 7 and 8 are in |
| 4 | Workspaces, worktrees via `wt`, diffs, files, branch names, cleanup on merge, setup scripts | matrix rows green |
| 7 | secretary-server `/v1/agents`, streams. The QR login is already live (the QR session, server-live), so it is reused, not rebuilt | the Mac app's agents mirror (SecretaryCode c1cd168) talks to it |
| 9 | MCP tools (`agents` scope), Hermes token | Hermes runs an agent |
| 5 | Terminals, scripts, ports, service proxy | rows T1-T3, S1, S2, W3 green; diff h same as Paseo (built 2026-10-28, branches agents-p5 / agents-p5-server) |
| 6 | Schedules, heartbeats, subagents, notify-on-finish, search | C1, A15, O1 green, A13, C2, C3 built (2026-10-28); A16 rewind/fork built (2026-10-28; mock only, real providers follow), O2 loops, O3 chat rooms and P7 provider subagents follow |
| 8 | UIs: web plugin, Secretary Code panel, iOS, Android | screenshots on each |
| 10 | Connected hosts, plugins and catalog | |
| 11 | Soak: the owner uses it for real work; then Paseo is retired (unit off, `expected-active.txt`, `~/.paseo` checked for unpushed work and archived to the MyBook, `@getpaseo/cli` uninstalled, Codex rules changed) | owner sign-off |
