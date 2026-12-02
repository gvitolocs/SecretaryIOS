# Agents on the phone: the screen he cannot read today

Design note, LA-C090 (run LA-R200, lead LA). It designs the new Agents screen in the Secretary iOS
app and the one daemon call behind it. Nothing here is built: this file is the whole change.

The owner, 2026-12-02:

> lucina agents change a lot completely and the app screen is left behind a lot restyle it
> completely and show fully all the agents and what they are doing and which coding agent is
> orchestrating them

and the same day, on the first draft of this note:

> all the information relevant from the server, check also similar projects online, and i can also
> ask lucina about some agents if i want to and then she with mcp steers the orchestrator or directly
> the agents. decide this conveniently

What he asked for, as I read it: every agent and every run on one screen — running, queued, waiting,
done, failed — each saying what it is doing now, under the lead or coding agent that orchestrates
it, with failures visible but not the whole screen. One read-only daemon call. Danish labels on his
phone, never Italian. And (§7) the ability to ask Lucina about any of it in chat, and have her pass an
instruction on to whoever runs that job.

So this note is two designs that share one payload: the screen (§1–§5) and Lucina's side of it (§7).
§6 is the outside comparison the owner asked for — with a hole in it, explained there.

Every claim below that I could not read in this tree is marked **[not verified]**.

---

## 1. What the screen shows today, and why it only shows failures

### 1.1 The screen today, exactly

The Plugins tab has one row that opens it (`ios/Secretary/Features/Plugins/PluginsView.swift:57-58`,
navigated at `:105`); its detail line is built from the same list (`:71-76`). `AgentsView` is a plain
`List` of `store.sections` (`ios/Secretary/Features/Agents/AgentsView.swift:53-120`), one section per
bucket with the header from `AgentsView.title` (`:122-130`: "Needs permission", "Failed", "Running",
"Finished", "Idle and closed"). One row is `AgentRow` (`:133-170`):

- a bucket symbol and colour (`:6-25`),
- `displayTitle` — the title, else the last folder of `cwd`, else the short id
  (`AgentsModels.swift:130-134`),
- `stateLabel` (`:144-157`) — for a failed agent this is the word "Error",
- `providerLine` — `provider · model` (`:139-141`),
- a laptop glyph when `external`, labelled "Runs on the Mac" whatever `host` says
  (`AgentsView.swift:155-156`),
- `AgentDates.relative(item.updatedAt)` — "2 dage siden".

That is the whole row. There is no lead, no run id, no change, no lane, no host, no workspace, and
nothing that says what the agent is doing.

Data comes from one call and one stream: `GET /v1/agents/items` (`AgentsAPI.swift:15-18`, called in
`AgentsStore.refresh` `:60-79`) kept fresh by `/v1/agents/stream` (`:174-199`). Nothing else the
agents system knows reaches this screen.

### 1.2 Why only failures survive

Four mechanisms, all in the code today:

1. **The list is agents only.** `GET /agents/items` returns `Manager::list`
   (`crates/lucina-agentd/src/api.rs:284-286`, `manager.rs:994-1004`): the agents agentd holds,
   minus `internal`, minus archived unless `?archived=true`. Work runs, `lane` runs, Claude
   sessions as such, merge/deploy jobs and the id ledger are not agents, so they are not here. The
   app calls no other read route (`AgentsAPI.swift:9-86` only has items, snapshot, timeline,
   send/stop/archive/unarchive, permissions and a workspace diff).

2. **Nothing bounds the list by age or count.** `list` has no limit and sorts by `created_at`
   descending (`manager.rs:994-1004`), and every agent record is reloaded from SQLite at start
   (`manager.rs:757-799`, `store.rs:143-152` — `SELECT record FROM agents ORDER BY created_at`, no
   `WHERE`). So a run from days ago is still in the list with its last status.

3. **An error sticks.** `state_bucket` (`crates/lucina-agents/src/bucket.rs:40-56`) tests
   `status == error || attention_reason == error` *before* `running`, and the failed bucket has
   priority 1 (`:19-27`), second only to "Needs permission". `attention_reason` is part of the
   persisted record, so it survives a restart. After a daemon restart every live agent is repaired
   to a closed/interrupted state ("The agent daemon restarted; this run was interrupted.",
   `manager.rs:757-799`) and drops to the last bucket, while an agent that errored stays in
   "Failed" forever. So the section that always has rows is Failed.

4. **Empty sections are hidden, and success is filtered out.** `sections` is a `compactMap` that
   drops any empty bucket (`AgentsStore.swift:46-52`), and `showArchived` is off by default
   (`:18`, toggled only in the toolbar menu `AgentsView.swift:89-105`). Finished work is archived or
   idle, so it disappears; failures are neither.

**[not verified]** — that today *only* Failed renders on his phone. I verified the rules that make
Failed the durable bucket; I have not read his daemon's data, so which other buckets are empty on a
given day is an inference.

Two smaller things that shape what he sees:

- **The app throws away the orchestrator facts it is given.** The wire item carries `labels`
  (`crates/lucina-agents/src/types.rs:392-393`) and `host` (`:403`), and labels hold
  `lucina.parent-agent-id` (`manager.rs:116-118`), `lucina.started-on-device` (`:121`) and the lane
  labels. The app's `AgentListItem.CodingKeys` does not list `labels`
  (`ios/Secretary/Features/Agents/AgentsModels.swift:124-127`), so decoding drops them. `host` is
  decoded but only ever rendered as a laptop glyph.
- **Nothing on that screen is translated.** In `ios/Secretary/Resources/Localizable.xcstrings`
  (2076 keys; 1634 have `da`, 1634 have `it`) the keys "Agents", "Failed", "Running", "Needs
  permission", "Finished", "Idle and closed", "No agents yet", "Show archived", "Coding agents on
  nezopt" have **no localizations at all** (checked with `jaq`, 2026-12-02). "Error" does have
  `da = "Fejl"`. That is exactly what he described: an English screen with one Danish word, "Fejl",
  on every row.

---

## 2. What the daemon knows today, and what it does not

Per-agent means the agent record/snapshot; per-run means a `WorkJob` (`GET /work`) or a run in the
id ledger (`GET /ids`).

### 2.1 Wanted facts that exist

| Wanted | Where it is today | Grain |
| --- | --- | --- |
| which agents exist, their title, provider, model, status, cwd, timestamps, `external`, `owner_device_id`, `host`, `bucket`, `labels` | `AgentListItem` `crates/lucina-agents/src/types.rs:371-404`, built in `manager.rs:929-971`; served at `GET /agents/items` | per-agent |
| what state an agent is in (needs input / failed / running / attention / done) | `bucket` from `state_bucket` (`crates/lucina-agents/src/bucket.rs:40-56`), with the handoff special cases at `manager.rs:949-966` | per-agent |
| pending permissions | `AgentSnapshot.pendingPermissions` (`types.rs:329`), `GET /permissions` (`api.rs:617-619`) | per-agent |
| a run's lead, run id, change | `WorkJob.lead`, `.run_id`, `.change` (`crates/lucina-agents/src/work.rs:188,260,263`), served by `GET /work` (`api/work.rs:32-37`) | per-run |
| what state a run is in | `WorkJob.state`, 14 `WorkState`s (`work.rs:86-105`), `is_terminal` (`:148-153`) | per-run |
| queue position, priority, cost, attempts, dirty files | `WorkJob.queue_position`, `.priority`, `.cost`, `.attempts`, `.dirty_files` (`work.rs:223,190,192,234,232`) | per-run |
| which lane and model ran it | `final_lane`, `model`, `chain` (`work.rs:219,221,196`); on the id row too: `by = "<lane> <model>"` (`manager/work.rs:1593-1600`) | per-run |
| workspace, branch | `WorkJob.workspace` (`work.rs:198`); `IdRow.workspace`/`.branch` (`crates/lucina-agents/src/ids.rs:176-223`); the board's per-worktree row (`manager/pipeline.rs:1122+`) | per-run / per-worktree |
| the chat that started a run | `WorkJob.session` ("The chat that started the run", `work.rs:266`), set from `StartWork.session` (`manager/work.rs:673-702`) | per-run, **only when the starter passed it** |
| what a run was last heard doing, in words | `WorkJob.note` + `note_from_lane` (`work.rs:240-247`) — `lane`'s own sentence | per-run |
| a session's id, agent id, host, title, status, workspaces, branches, last seen | `sessions_view()` `crates/lucina-agentd/src/manager/sessions.rs:94-107` (`GET /sessions`) | per-session |
| which agent is whose parent | label `lucina.parent-agent-id` (`manager.rs:116-118`), `lucina.delegation-depth` and `lucina.origin` (`manager/orch.rs:39,41`) | per-agent |
| which device started it | label `lucina.started-on-device` (`manager.rs:121`), from the caller origin (`api.rs:343-354`) | per-agent |
| the leads and their counts | `LeadSummary` + `summarize` (`work.rs:656-666`, `:670-712`) — already groups jobs by lead, unfinished first | per-run, grouped |
| the id ledger: leads, runs, changes with their rows | `GET /ids` → `{ids, chainBrokenAt, readOnly}` (`api/ids.rs:77-84`, `manager/ids.rs:787-824`), `IdView` (`ids.rs:362-398`) | per-lead/run/change |
| what a run produced | the run's `IdRow.state` + `.result` (`manager/work.rs:1558-1591`): lane state, " head <sha>", " empty" | per-run |
| merge/deploy jobs | `GET /pipeline/jobs` (`api/pipeline.rs:155-157`), `JobState` (`pipeline/mod.rs:102-116`) | per-job |
| worktree state (dirty, ahead, behind, idle days, live session) | `board()` (`manager/pipeline.rs:1122+`) | per-worktree |
| devices agentd knows about, with leases | `GET /devices` (`api/pipeline.rs:202-204`), `DEVICES` (`pipeline/mod.rs:272-277`), `Lease{device, holder, purpose, workspace_id, expires_at}` (`:261-269`) | per-device |
| per-agent activity: the timeline | `GET /agents/{id}/timeline` (`api.rs:547-565`), rows in memory after load (`manager.rs:769`) | per-agent |

### 2.2 Wanted facts that do not exist

- **"Which coding agent is orchestrating them", as one field.** Nothing on an agent or a run names
  the orchestrating *coding agent* in general. What exists is three partial joins: the parent-agent
  label (2.1), `WorkJob.session`, and `IdRow.agent` — which lane runs never write: `record_end` sets
  only `state`, `result`, `by`, `lane`, `model` (`manager/work.rs:1558-1591`). `IdRow.agent` is
  filled when a run is declared by hand — "a run declared by hand must name who stands behind it:
  give `by` and `agent`" (`manager/ids.rs:709-712`) — and `IdView` carries it (`ids.rs:391`). So the
  honest answer today is: parent chain for spawned agents, session for runs started with one,
  nothing for a plain `lane run`. **[not verified]** whether the owner's current lane setup passes
  `session` on every start.
- **"On which host".** `AgentRecord.host` is only set for *external* agents — `CreateRequest.host`
  ("An agent another host runs (provider `secretary-code`)", `manager.rs:465-470`, assigned `:1538`)
  and Claude session beats (`manager/sessions.rs:202,233`). An agent agentd itself spawns has
  `host: None`. For runs there is no host field at all on `WorkJob` (`work.rs:186-278`). And the host
  vocabulary is a whitelist of two: `SESSION_HOSTS = ["mac", "nezopt"]`
  (`crates/lucina-agents/src/external.rs:109`); a beat naming another host is refused
  (`manager/sessions.rs:146-148`). **A `lane` worker's machine is not recorded anywhere** — a lane is
  `{kind, bin, model, effort, dir, worker}` (`lane.rs:16-28`) and its `worker` is a model backend,
  not a host. So "which host ran this" cannot be answered from daemon data today. See §5 S6.
- **"The S20 phone" and "surya" as hosts.** They are not agent hosts. `DEVICES`
  (`pipeline/mod.rs:272-277`) lists `iphone` ("Giuseppe - iPhone (iPhone 16e)"), `stick`, `kindle`
  and `poco` ("POCO X3 (surya): LucinaOS Diana") — so inside agentd *surya* names his Android phone,
  not the Debian server in `deploy/surya/`. No "S20" appears anywhere in the daemon. **[not
  verified]** — I could not read `~/.config/lane/chains.toml` (outside what this run may read), so I
  cannot say whether any lane is configured to run on another machine.
- **"Waiting on a lock".** It does not exist in any form: not a `WorkState` (`work.rs:86-105`), not a
  `JobState` (`pipeline/mod.rs:102-116`), not a board state (`manager/pipeline.rs:1122+`), not a
  bucket (`bucket.rs:9-15`). The nearest facts are `Queued` + `queue_position` (`work.rs:89,223`),
  `Lost`/`runner_lost` (`:274-277`), and the pipeline queue. The word "blocked" exists but means
  something else: the jobs file could not be read and nothing is written over it
  (`manager/work.rs:109-110`). **[not verified]** whether `lane` itself reports a lock wait — the
  fixtures in this tree show no such state.
- **What an agent is doing right now, as one field.** Only the timeline (`api.rs:547-565`), one
  request per agent. No "current activity" on the list item or the snapshot.
- **A run's last activity.** `WorkJob` has `created_at` and `ended_at` (`work.rs:210,236`) but no
  refreshed stamp for a run in flight; for a `lane ls` row the daemon copies `updated` into
  `created_at` (`from_direct`, `work.rs:612-652`). So "3 minutes ago" for a running job today means
  "started 3 minutes ago". **[not verified]** whether `lane status` returns a newer timestamp that
  agentd discards — the field is not kept on `WorkJob` either way.
- **"Qoder" as a coding agent.** Provider ids in this tree are `claude` (`providers/claude.rs:36`),
  `codex` (`codex.rs:36`), `pi` (`pi.rs:26`), `zcode` (`zcode.rs:20`), the ACP built-ins `cursor`,
  `opencode`, `copilot` (`providers/acp.rs:64-76`), plus the external `secretary-code`
  (`external.rs:23`) and `claude-session` (`:106`). **There is no `qoder` provider** — `qoder` only
  appears as a *lane* name in test fixtures (`manager/work.rs:1824,2651`). A custom ACP provider
  could be declared in `~/.config/lucina-agentd/acp.toml` (`providers/acp.rs:99-106`), which this run
  may not read. **[not verified]** — so "which coding agent" is a lane name on nezopt and a provider
  id on an agent, and they are not the same vocabulary.
- **Sessions over the proxy.** `GET /sessions` exists in the daemon (`api/sessions.rs`) and its own
  doc says secretary-server does not forward it (`:2`); that is right — `sessions` is not in `TOP`
  (`crates/secretary-server/src/agents.rs:85`), so `/v1/agents/sessions` maps to `/agents/sessions`
  (`daemon_path`, `:286-304`) and 404s. The sessions themselves do reach the app, because a Claude
  session *is* an agent (`SESSION_PROVIDER`, `lucina-agents/src/external.rs:106`).
- **`work` and `ids` are likewise unforwarded** (`agents.rs:85` has neither), so `/v1/agents/work`
  today maps to the nonexistent `/agents/work`. Anything the app reads must either live under the
  daemon's `/agents…` namespace or get into that list.

### 2.3 More the system already answers (second pass, on "everything relevant")

The first draft stopped at agents, runs and ids. Asked for everything the server knows, here is the
rest of what exists, with what each one costs — and note that the web app already reads most of it
(`web/src/api/agents.ts:443-502`: `providers`, `workspaces`, `projects`, `search`, `schedules`,
`pipeline/board`, `usage`, `terminals`, `scripts`, `services`, none of which the iOS app calls), so
the phone is the laggard, not the data.

| Fact | Where it is | Cost / grain |
| --- | --- | --- |
| provider health, and whether its breaker is tripped | `GET /providers` (`api.rs:220-255`), a top-level **array** of `ProviderInfo` + `breaker{state,reason,detail,since,until}` (`manager/breaker.rs:259`) | in-memory; this is why a run sits in `starting` |
| cost and tokens, per provider | `GET /usage` (`api/orch.rs:138-172`): `{providers:[{provider,agents,running,inputTokens,cachedInputTokens,outputTokens,totalCostUsd}],schedules:{active,paused,completed},since}` | scans every snapshot incl. archived; 4 dp; the web shape at `docs/design/agents-api.md:103` |
| the runs that start themselves | `GET /schedules` (`api/orch.rs:36-41`; row `id,name,prompt,cadence,target,status,nextRunAt,lastRunAt,maxRuns,runs,createdBy` — `crates/lucina-agents/src/schedule.rs:102-121`), `GET /schedules/{id}/logs` (`api/orch.rs:38`, last **200** runs kept — `schedule.rs:86-99,124`) | SQLite, ordered, **no cap** in the query (`manager/schedules.rs:159-171`) |
| what a live agent has open: command, pid, activity, ports | `GET /terminals?workspaceId=&cwd=` (`api/terminals.rs:183-201`), row `id,name,cwd,workspaceId,agentId,command,rows,cols,pid,status,exitCode,activity,ports,…` (`terminals/mod.rs:51-70`); capture at `GET /terminals/{id}/capture` (`:349-354`) | one `/proc` read per row (`mod.rs:536-549`); gated by `principal()` (`:105-124`) + `may_use` (`:139-147`) — **the closest thing to "right now" a run has** |
| what serves in a workspace | `GET /workspaces/{id}/services` (`api/terminals.rs:608-627`: `{name,kind,scriptName,port,terminalId,agentId,pid,health,path}`), script logs `:577` (default 200 lines) | `/proc` scan (`:588-606`) |
| subagents *inside* one agent | `GET /agents/{id}/provider-subagents` (`api.rs:567`; row `id,parentAgentId,parentSubagentId,provider,title,status,toolCallId,…` — `subagent.rs:42-63`, cap 5000 at `:21`) and their timelines (`:580`) | a second parentage, below `lucina.parent-agent-id`; a child still `running` is reported `canceled` on load (`manager/provider_subagents.rs:155-165`) |
| the task per worktree, with who owns it | `GET /pipeline/tasks` (`api/pipeline.rs:84`): `workspaceId,title,repo,branch,trunk,baseRef,owner,session,via,createdAt,lastJob,mergedSha,mergedAt,flaw,flawTarget,staleDecision` (`pipeline/mod.rs:34-75`) | SQLite; `owner`/`session`/`via` are three more joins to "who is behind this" |
| merge/deploy facts for a workspace | `GET /pipeline/jobs` (`:155-157`, default 30 / cap 500), job `outcome{ok,code,message,landed,method,gates[],conflicts,gateChanges,specChange}` (`pipeline/mod.rs:140-260`); `board().deploys` = last 12, note cut at 200 (`manager/pipeline.rs:1246,1284-1300`) | jobs are SQL; the board is the slowest route (git per worktree + `/proc` + `history.jsonl`) |
| a lease — the only lock-shaped fact in the tree | `board().leases`, `GET /devices` (`api/pipeline.rs:202-204`): `Lease{device,holder,purpose,acquiredAt,expiresAt,workspaceId}` (`pipeline/mod.rs:259-269`), SQLite `device_leases` (`:522-534`), minutes default 30 clamp 1..240 (`manager/pipeline.rs:22-23,1070-1072`), expired hidden (`:1036`) | 4 hard-coded devices only (`pipeline/mod.rs:272-277`); nothing ties a lease to a `WorkJob` (2.2) |
| what the mac-side agent has not picked up yet | `GET /commands` (`api.rs:407-413`; `external.rs:48-55`): pending only (`state='pending' AND expires_at_ms>now`, oldest first, `store.rs:358-370`), 7-day purge (`:397-402`) | device caller required (`manager/external_agents.rs:125-128` → `NOT_OWNER`) |
| from a run to its commits, and back | `GET /ids/{id}/trace` (`manager/ids.rs:1011-1023`) — a run node adds `job` and `commits`, a change adds `merges` (`:930-944`) — and `GET /ids/trace/commit?repo=&sha=` (`:1066-1080`) | `git log --all -n 50` (`:955`) |
| who asked for what | `lucina.created-by` = `Caller::origin()` → `local` / `device:…` / `mcp:…` / `agent:<id>` (`manager.rs:1455-1464`, `api.rs:330-332`, `manager/orch.rs:81-87`); `Schedule.createdBy` (`schedule.rs:120`), `Job.requestedBy` (`pipeline/mod.rs:165`), `Task.owner/.session/.via` (`:49-53`), `IdRow.by/.declaredBy` (`ids.rs:187,215`), permission `resolution{by,deviceId}` (`manager/permissions.rs:55-61`) | **timeline rows carry no caller at all** (`timeline.rs:419-425`) — an agent→agent prompt shows up as an `agent_message` tool call with a `sender` (`envelope.rs:268-303`) |
| every pending permission, not one agent at a time | `GET /permissions?all=true` (`api.rs:617`), row `id,kind,agentId,source,name,title,description,details,status,createdAt,expiresAt,approvalId,resolution{…}` (`manager/permissions.rs:54-89`) | resolved rows kept **1 h** (`:109`); long-poll ≤120 s (`api.rs:647`); this GET has no gate |
| the approval the phone is holding | server-side: `GET /v1/approvals` (`crates/secretary-server/src/approvals.rs:64-73,2299-2326`), `REQUESTER_KINDS = ["lucina","broker","agentd","mcp","device"]` (`:145`), item `{id,status,requester{kind,name,detail},action,summary,risk,sensitive,payloadHash,createdAt,expiresAt,escalated,youAreMain,…}` (`:790-822`); `agent.permission` is non-sensitive (`:2402`) | main-device-first, then an escalation push (`announce`, `:1378-1432`); iOS already draws the `agentd` kind (`ApprovalsModels.swift:29-48`) |
| whether the phone that started a run is even awake | `GET /v1/approvals/settings` → every active device with `isMain`, `hasBiometricKey`, `lastSeen` (`approvals.rs:1724-1762`) | **server-only**: the daemon has no device liveness |
| whether the app is open right now | `let in_app = category == Category::Agent && self.present();` (`notify/mod.rs:399`), presence from `POST /v1/notifications/presence` (`notify/routes.rs:465`, `set_presence` `:141-147`) | server-only; an open screen already silences agent pushes, so 4.5 must reuse this signal |
| per-run metrics worth showing (verify exit, waivers, empty, queue time) | computed offline by `tools/agent-lessons` from `<lane-dir>/<run>/status.json`, `work/jobs.json`, `ids/ids.jsonl` (`tools/agent-lessons/README.md`); record fields at `tools/agent-lessons/src/model.rs:28-94` | **no route, no DB** — the delivery is a markdown page (`docs/design/agent-lessons.md:234`) and the units are not installed (`deploy/lucina-agent-lessons.service:1-20`) |

Two things this pass settled. Gates: most of these reads are **ungated** today — every
`/catalog*` GET (`api/catalog.rs:32-42`), and the `ids`, `work` and most `pipeline` GETs
(`api/pipeline.rs:39-54` gates only what `allow()` is called with, `:56-72`) — so §3.5's gate does not
protect these facts, it only protects the *aggregate*. And `guidelinesHash` is on `AgentSnapshot`
(`manager.rs:925`, `types.rs:363-365`) but **not** on `AgentListItem` (`types.rs:372-405`), which is
why §1 saw none of it on the list.

---

## 3. One read-only call for the whole screen

### 3.1 The route

`GET /agents/overview` in the daemon — under `/agents`, next to `/agents/items`
(`api.rs:169-170`), in the same `router()` (`api.rs:164-213`). Public path
**`GET /v1/agents/overview`**.

Query (all optional): `?lead=LA` (one group), `?horizon=72` (hours to look back, capped at 720),
`?lean=1` (skip the expensive parts, see 3.4).

### 3.2 The shape

Names are camelCase like every other agentd answer (`to_json`, `api.rs:154-162`); errors keep
`{"error":{"code","message"}}` (`:142-150`).

```jsonc
{
  "generatedAt": "2026-12-02T12:34:56Z",
  "horizonHours": 72,
  "counts": { "groups": 4, "runs": 11, "agents": 23, "needsInput": 1, "running": 3, "queued": 1, "failed": 2, "waitingPermission": 2, "costUsd": 12.4 },
  "hosts": ["nezopt", "mac"],                 // only what is actually recorded (2.2)
  // ---- second pass (3.6): what the system already answers, folded in ----
  "providers": [                              // GET /providers (api.rs:220-255), in-memory
    { "id": "claude", "breaker": { "state": "closed", "reason": null }, "agents": 3, "running": 1 }
  ],
  "usage": { "since": "…", "totalCostUsd": 12.4,
             "byProvider": [ { "provider": "claude", "agents": 3, "running": 1, "totalCostUsd": 9.1 } ] },
  "schedules": [                              // GET /schedules (api/orch.rs:36-41), cap 20
    { "id": "sch-01hz…", "name": "nightly", "status": "active", "cadence": "03:10",
      "nextRunAt": "…", "lastRunAt": "…", "lead": "LA", "createdBy": "device:…", "agentId": "01hz…" }
  ],
  "approvals": [                              // pending permission/approval cards, from /permissions
    { "id": "perm-01hz…", "agentId": "01hz…", "runId": "LA-R200", "tool": "Bash",
      "kind": "agent.permission", "createdAt": "…", "expiresAt": "…", "approvalId": "…" }
  ],
  "groups": [
    {
      "key": "lead:LA",                        // lead:<CODE> | direct:<owner> | session:<host>:<id>
      "lead": "LA",
      "kind": "lead",                          // lead | direct | session
      "orchestrator": {                        // null when nothing says who runs this
        "kind": "session",                     // session | agent | lead | none
        "agentId": "01hz…",                    // the agent that stands for it, when known
        "sessionId": "nezopt:9f2c1a",
        "title": "LA nightly 2",
        "provider": "claude-session",          // coding agent, as agentd names it (see 2.2 qoder)
        "model": "opus-4-5",
        "host": "nezopt",
        "status": "running",
        "updatedAt": "2026-12-02T12:30:04Z",
        "evidence": "session"                  // session | parentLabel | idAgent | taskOwner | createdBy | leadOnly (7.4)
      },
      "runs": [
        {
          "id": "wk-01h…", "runId": "LA-R200", "change": "LA-C090", "lead": "LA",
          "title": "Agents screen note",
          "state": "running",                  // raw WorkState, one of 14 (work.rs:86-105)
          "laneState": "running",              // lane's own word, raw
          "activity": "running",               // screen state: queued|running|succeeded|ended|failed|lost|stopped
          "lane": "qoder", "model": "glm-4.7", "chain": "nezopt",
          "workspace": "SecretaryIOS",         // last path component, not the whole cwd
          "host": null,                        // 2.2: not recorded
          "queuePosition": null, "priority": "high", "cost": "M",
          "direct": false,
          "note": "3 files open",              // lane's own words, clipped to 200
          "createdAt": "…", "endedAt": null,
          "attempts": 2, "dirtyFiles": 0, "empty": false,
          "lastActivity": null,                // null for runs today (2.2); S4 fills it
          "agentIds": ["01hz…"],               // agents tied to this run, may be []
          "result": null,                      // IdRow.result once ended ("verified head 8f2c1a")
          "verifyExit": null,                  // WorkJob.verify_exit: a done run that did not verify
          "laneLost": false, "runnerLost": false,   // WorkJob.lane_lost / .runner_lost (work.rs:186-280)
          "waitingPermission": 0               // pending asks across this run's agents
        }
      ],
      "agents": [
        {
          "id": "01hz…", "shortId": "01hz", "title": "LA-C090 note",
          "provider": "claude", "model": "opus-4-5",
          "status": "running", "bucket": "running",
          "attentionReason": null, "pendingPermissions": 0,
          "host": null, "external": false,     // null until S6: only external agents have a host (2.2)
          "runId": null, "lead": "LA",
          "parentAgentId": null,               // label lucina.parent-agent-id
          "startedOnDevice": null,             // label lucina.started-on-device
          "createdBy": "mcp:lead",             // label lucina.created-by: local|device:…|mcp:…|agent:<id> (2.3)
          "subagents": { "total": 3, "running": 1 },   // counts only, from /agents/{id}/provider-subagents
          "openTerminals": 1,                  // count only; the rows belong to workspaces (3.4)
          "pendingCommands": null,             // external agents only: depth of the /commands queue
          "cwdBase": "la-r200-agents-screen-design",
          "updatedAt": "…",
          "lastActivity": { "at": "…", "kind": "tool_call", "text": "Read crates/…" }  // 120 chars
        }
      ]
    }
  ],
  "loose": { "runs": [], "agents": [] },       // no lead, no session, no parent
  "failedRecently": [ /* {what, id, title, lane|provider, model, host, when, kind: run|agent} */ ],
  "notices": [ { "kind": "laneLs", "message": "lane ls did not answer" } ],
  "truncated": { "runs": 0, "agents": 0, "groups": 0 }
}
```

`activity` is the mapping the screen colours by, so the 14 states never reach the view:
`starting,queued → queued`; `running → running`; `done,verified → succeeded`;
`ended_dirty,ended_jobs_queued,ended_empty → ended`; `verify_failed,failed,exhausted,dirty_after_quota
→ failed`; `lost → lost`; `stopped → stopped`. "waiting on a lock" is absent on purpose (2.2).

### 3.3 Bounds — how much, how far back, in what order

Everything is a bounded read: the cheap parts are one lock over in-memory state (`list`, `snapshots`,
`/providers`), the SQLite reads are one query each (`/work` stored jobs, `/schedules`, `/permissions`,
`/commands`, `device_leases`), and only `lane ls`, the board and `/terminals` leave memory.

- **Runs**: `work_list(direct=true, old=true)` (`manager/work.rs:1122-1184`; stored jobs merged with
  `lane ls --json --limit 200`, `:1186-1194`), then kept if not terminal or `ended_at >= horizon`.
  Cap **200** by newest timestamp, remainder counted in `truncated.runs`.
- **Agents**: `Manager::list(true)` (`manager.rs:994-1004`), non-internal (already filtered there),
  kept if not archived or `archived_at/updated_at >= horizon`; cap **200** by `updated_at` desc,
  remainder in `truncated.agents`. This is the fix for 1.2 (2): the *screen* bounds the age, not the
  daemon's store.
- **Groups**: cap **60**, `direct:` last.
- **Id rows**: only the `lead`, `run`, `change` views the kept runs name (a lookup in
  `manager/ids.rs:787-836`, not the whole ledger); fields narrowed to
  `{id, kind, state, title, lane, model, agent, utc, firstUtc}` plus `result` for run ids (it is the
  run's outcome line, 3.2); cap **200**. `spec`, `where`, `base`, `refs`, `annotations` stay out (3.5).
- **`lastActivity` for agents**: only for the first **40** non-terminal agents, running and
  needs-input first; the newest in-memory timeline row, `text` clipped to 120 chars. Never a body.
- **`failedRecently`**: terminal-within-horizon runs whose `activity == failed|lost` plus agents whose
  `bucket == failed`, newest first, cap **10**.
- **Second-pass sections (3.6)**, all of them counted into `truncated`:
  `providers` — every provider (`/providers` returns all, `api.rs:220-255`), ~10 rows, no cap needed;
  `usage` — the same `{providers, schedules, since}` shape as `GET /usage`
  (`api/orch.rs:138-172`), which scans every snapshot incl. archived: it is one in-memory walk per
  snapshot, so it joins the existing lock rather than becoming its own;
  `schedules` — cap **20** newest `nextRunAt`, and **no `prompt`** from the row (it is a full
  instruction, `schedule.rs:102-121`; name + cadence + status only);
  `approvals` — pending `GET /permissions` rows (`api.rs:617`, `manager/permissions.rs:54-89`) for the
  kept agents only, cap **20**, fields `{id,agentId,runId,tool,kind,createdAt,expiresAt,approvalId}` —
  `description`/`details` stay out (3.5), which is also why the 1-hour retention of resolved rows
  (`:109`) does not matter here;
  per-agent `subagents`/`openTerminals`/`pendingCommands` — **counts, never rows**:
  `/agents/{id}/provider-subagents` is capped at 5000 rows (`subagent.rs:21`), `/terminals` reads
  `/proc` per row (`terminals/mod.rs:536-549`) and `/commands` is a SQLite scan (`store.rs:358-370`),
  so counting in the handler is the only way to keep them free.
- **Never in this payload**: `GET /catalog*` — every catalog GET is ungated and shells out to the
  `catalog` CLI with a 20 s timeout (`api/catalog.rs:32-48,57-76`), and one live scan is serialized
  behind a 409 (`:51,172-176`). The screen links to the Server plugin's map instead
  (`ServerOverview.swift:640-643`), which already reads it on its own schedule.
- **Also never**: `/agents/{id}/timeline` beyond the one clipped line (that route has **no cap** —
  `limit == 0` means `usize::MAX`, `api.rs:547-565`, `manager.rs:1020`), `/agents/search` snippets,
  `/agents/{id}/prompts` previews (`search.rs:89-108`, 120-char previews of past prompts — these are
  prompt text, 3.5), `/terminals/{id}/capture`, `/workspaces/{id}/file(s)`, `/workspaces` (one `git`
  call per workspace, `workspaces/mod.rs:1364-1381`), `/usage`'s per-agent detail. All of them are
  per-tap reads: the detail sheet (§4.6) and Lucina's detail tool (§7.2) ask for one object at a time,
  with a limit.
- **Ordering**: groups by (has an unfinished run or a needs-input agent) first, then newest activity
  desc, `direct:` last — the same rule `summarize` already uses inside a lead (`work.rs:670-712`:
  unfinished, then priority, then oldest first). Inside a group: runs by that rule, then agents by
  `updated_at` desc.
- **Size target**: under 250 KB, under ~300 rows. `?lead=` and `?lean=1` are the escape hatches.
- **Cost guard**: `?lean=1` skips `lane ls` (stored jobs only) and skips the board. The default
  includes them; `lane ls` has its own timeout in `lane.rs`, and the proxy gives this route
  `DEFAULT_TIMEOUT` = 60 s (`agents.rs:83,333-340`), which it must never approach.

### 3.4 Optional board section (later slice, same shape)

`groups[].workspaces: [{name, branch, state, dirty, ahead, behind, idleDays, session,
lastJob:{kind,state}, task:{owner,via,mergedAt,flaw}, leases:[{device,holder,purpose,expiresAt}],
services:[{name,port,health}], terminals:[{name,status,activity,ports}]}]`, from `board()`
(`manager/pipeline.rs:1122+`), cap **40**. `task` is the pipeline task row minus its `base`/`trunk`
(`pipeline/mod.rs:34-75`), `leases` the `device_leases` rows for that workspace
(`:259-269,522-534`), `services`/`terminals` the `/proc`-backed rows
(`api/terminals.rs:608-627`, `terminals/mod.rs:51-70`) — and the reason those two are in this slice and
not in S1: `board()` already pays git per worktree, and `/terminals` pays `/proc` per row
(`mod.rs:536-549`), so they belong behind the same `?lean=1` switch.
It is a separate slice (S5) because `board()` shells out to git per worktree: it is the one part of
this call that cannot be answered from memory. Leave the key absent until then; the app must treat a
missing key as "unknown", not "nothing".

### 3.5 How it reaches the app, and who may read it

**No proxy change is needed.** `daemon_path("/v1/agents/overview")` strips `/v1/agents`, sees a first
segment that is not in `TOP`, and prepends `/agents` → `/agents/overview`
(`crates/secretary-server/src/agents.rs:286-304`, line 303). That is the same mechanism that already
serves `/v1/agents/items` → `/agents/items` (asserted in `paths_follow_the_contract`, `:464-514`). It
works precisely *because* the route is under `/agents` — which is why 3.1 chose that path instead of a
new top-level `/overview` (that would mean editing `TOP` at `:85`, and `work`, `ids`, `sessions` show
how that list drifts). The change is a test, not a rule.

Callers, per the two gates that exist:

- **Owner devices** (`Caller::Device`) — yes. `allowed()` passes every device method unchanged
  (`agents.rs:307-331`, `Caller::Device(_) => Ok(())`), and the device origin reaches the daemon as
  `device:<id>` → `Origin::OwnerDevice` (`crates/lucina-agentd/src/peer.rs:101-116`).
- **MCP clients (a coding agent holding an `agents`-scope token)** — yes, deliberately. The proxy
  passes an MCP `GET /agents/overview` (`agents.rs:318-327`; only `POST/GET /permissions*` is a Service
  privilege, and MCP is refused only on answers and workspace services, `:307-331`), and the daemon's
  `mcp:<tokenId>` origin is a real identity (`peer.rs:101-116`). A lead asking "what are my workers
  doing" is the same question as the screen's.
- **Lucina's own chat tools** — yes, and the first draft got this wrong. It listed the accepted
  origins as `Local | OwnerDevice | Mcp | Agent` and assumed that covers her. It does not: her tool
  layer reaches the daemon as a *service*, `X-Lucina-Origin: service:lucina`
  (`crates/lucina-tools/src/tools/reach.rs:1910-1929`, socket from `LUCINA_AGENTD_SOCKET` or
  `$XDG_RUNTIME_DIR/lucina-agentd/agentd.sock`, `:343,380-381`), and `peer.rs:101-116` maps an
  unrecognised origin string to `Origin::Unknown`, which `Caller::from_origin` turns into
  `Caller::Unknown` (`manager/orch.rs:68-77`). Under the first draft's rule Lucina would 403 on the
  very endpoint §7 gives her read tools for. The gate is therefore:
  **`Local | OwnerDevice | Mcp | Agent | Service("lucina")` pass; `Unknown` and `Policy` get
  403 `OWNER_ONLY`** — and that needs a write, not just a choice: `peer.rs::origin()` must learn the
  service names it accepts (the same shape as `requester()`, which already special-cases a service
  caller for permission asks, `peer.rs:141-149`). Slice S8.
  A broker service token stays out of it: `allowed()` gives it only `POST /permissions` and
  `GET /permissions/{id}` (`agents.rs:310-317`), so it never reaches this path — pinned by a test in
  S2 so a future widening cannot let it read the screen.
- **The daemon's own agent-scoped MCP** already answers a narrower version of this for a lead:
  `lagent mcp` is attached to every agent agentd starts, with `list_agents`, `get_agent_status`,
  `get_agent_activity`, `work_list`, `work_show`, `job_list`, `id_trace`
  (`crates/lucina-agentd/src/mcp.rs:1084-1114`), and those ten pipeline tools are off until
  `LUCINA_AGENTD_MCP_PIPELINE=1` because, in the file's own words, "they stay off until the scope layer
  that gates them for a caller that is not the owner's own agent lands" (`:26-30`). §7 is that layer for
  one caller, so the overview must not be built as a second copy of those tools: it is the aggregate
  they cannot produce.

**Deliberately left out** of the payload, in the daemon, not by the app ignoring it:

- prompts, message text, timeline bodies (only one clipped `lastActivity.text` line), transcripts;
- diffs and any file contents (the diff route stays where it is, `AgentsAPI.swift:83-86`);
- environment, `runtimeInfo`, `persistence`, `guidelinesHash`;
- `IdRow.spec`/`spec_path`/`verify` command text, `WorkJob.note` beyond 200 chars, `lastError` beyond
  300 chars, `WorkAttempt.reason` beyond 200 chars;
- permission request `input` payloads (the count and a one-word tool name only);
- a schedule's `prompt` and its `target.config` (name, cadence, status, next run only — 3.3);
- `/agents/{id}/prompts` previews and `/agents/search` snippets: both are prompt text, whatever the
  length they are clipped to (`search.rs:89-108`, `manager/search.rs:241`);
- terminal capture, script logs, service paths outside a name (`api/terminals.rs:349-354,577`);
- `mainCheckouts` and `unmanaged` board rows — paths to checkouts this screen has no business naming
  (`manager/pipeline.rs:1122+`);
- `owner_device_id`, session ids beyond host + id, and anything read from `~/.config` or
  `~/.claude` — the endpoint must not read a config file to answer;
- no secrets, no tokens, no paths outside a workspace *name*.

### 3.6 What the second pass added to the first draft

The first draft covered agents, runs, ids, sessions, the board and the parent label. On
"all the information relevant from the server", these are the facts it missed, now in the payload —
with the route each one comes from, all of them already existing:

| Added | Key | Source, already live today |
| --- | --- | --- |
| provider health and breaker state | `providers[]` | `GET /providers` (`api.rs:220-255`) — the reason a run sits in `starting` |
| cost, per provider and total | `usage`, `counts.costUsd` | `GET /usage` (`api/orch.rs:138-172`); the web app shows it, the phone never did (`docs/design/agents-api.md:103`) |
| the runs that start themselves | `schedules[]` | `GET /schedules` (`api/orch.rs:36-41`) — the nightlies are exactly what he asks about |
| every pending permission, aggregate-wide | `approvals[]`, `counts.waitingPermission`, `runs[].waitingPermission` | `GET /permissions` (`api.rs:617`, `manager/permissions.rs:54-89`) — not one agent at a time |
| why a *done* run is not trustworthy | `runs[].verifyExit`, `.laneLost`, `.runnerLost` | `WorkJob` fields the first draft left out (`work.rs:186-280`) |
| who started an agent | `agents[].createdBy` | label `lucina.created-by` = `Caller::origin()` (`manager.rs:1455-1464`) |
| subagents inside one agent | `agents[].subagents` (counts) | `GET /agents/{id}/provider-subagents` (`api.rs:567`, `subagent.rs:42-63`) — a second parentage below `parentAgentId` |
| a queued command for a mac-side agent | `agents[].pendingCommands` (count) | `GET /commands` (`api.rs:407-413`, `store.rs:358-370`) |
| live terminals / services per workspace | `workspaces[].terminals`, `.services` (S5) | `GET /terminals`, `GET /workspaces/{id}/services` (`api/terminals.rs:183-201,608-627`) — `activity` and `ports` |
| the task behind a worktree, and merges | `workspaces[].task` (S5) | `GET /pipeline/tasks` (`api/pipeline.rs:84`, `pipeline/mod.rs:34-75`) — `owner`, `via`, `mergedSha`, `flaw` |
| leases — the only lock-shaped fact | `workspaces[].leases` (S5) | `device_leases` (`pipeline/mod.rs:259-269,522-534`) — does **not** answer S7, see below |
| two more orchestrator joins | `orchestrator.evidence` = `taskOwner`, `createdBy` | `Task.owner/.session/.via` (`pipeline/mod.rs:49-53`), `lucina.created-by` |
| the second call, per tap | `GET /agents/detail` | new route, 3.7 — replaces stuffing `runs[].trace` into the list payload |

Not added, and why:

- **`/catalog`** — it shells out to the `catalog` CLI (20 s timeout, 409 when a live scan is running,
  `api/catalog.rs:32-51,57-76,172-176`) and it maps *services*, not runs. The Server plugin already owns
  that view (`ServerOverview.swift:640-643`).
- **`/workspaces`** — one `git` call per workspace (`workspaces/mod.rs:1364-1381`); `board()` already
  gives the same worktrees cheaper (3.4).
- **prompt or message text, anywhere** — `/agents/{id}/prompts` previews, `/agents/search` snippets,
  schedule `prompt`, timeline bodies. The screen says *what* is happening, not what anyone was told.
- **approvals from `secretary-server`** — a pending approval is a *server* fact, not a daemon one
  (`approvals.rs:790-822`), and the Approvals screen already renders it, including the `agentd` requester
  kind (`ApprovalsModels.swift:29-48`). The Agents screen links there; it does not re-implement it.
- **device liveness and push presence** — both are server-only (`approvals.rs:1724-1762`,
  `notify/mod.rs:399` with `notify/routes.rs:465`). Liveness does not belong on a run row. Presence
  does belong to this screen, but as an input, not a field: 4.5 uses it.
- **per-run metrics (waivers, queue time as stats)** — computed offline by `tools/agent-lessons`, no
  route and no DB (`tools/agent-lessons/src/model.rs:28-94`, `docs/design/agent-lessons.md:234`). The one
  number of theirs worth the screen is `verifyExit`, and the daemon already has it.
- **"waiting on a lock" is still absent.** The second pass found leases and it does not change the
  answer: a lease names a *device* and a workspace, never a `WorkJob`
  (`pipeline/mod.rs:259-269`), so it cannot say a run is blocked. S7 stands.

### 3.7 The second call: one object, on tap

The list payload must stay small, so anything that is only interesting for *one* run or agent moves
here. `GET /agents/detail?type=run|agent|lead&id=…` in the daemon (new, next to `/agents/overview` in
the same `router()`, `api.rs:164-213`), public path `GET /v1/agents/detail` — under `/agents`, so
`daemon_path` forwards it with no `TOP` change (`agents.rs:286-304`), which is exactly the reason 3.1
chose that namespace. Same gate as 3.5.

```jsonc
// type=run&id=LA-R200
{ "kind": "run",
  "job": { /* the runs[] row (3.2), plus statusErrors[] clipped to 300 chars and attempts[] */ },
  "ids": { "view": { /* IdView for the run id, fields as 3.3 */ },
           "trace": [ { "relation": "change|job|commit", "id": "…", "state": "…" } ] }, // manager/ids.rs:1011-1023
  "commits": [ { "sha": "8f2c1a", "subject": "LA-C090 …", "at": "…" } ],                // cap 20, no diff
  "agents": [ /* agents[] rows for agentIds */ ],
  "jobs": [ { "jobId": "job_0a1b…", "kind": "merge", "state": "succeeded", "at": "…" } ], // pipeline jobs on its worktree
  "notices": [] }
// type=agent&id=01hz…
{ "kind": "agent", "item": { /* agents[] row */ },
  "timeline": [ /* newest 40 rows, item text clipped to 200, no reasoning bodies */ ],
  "subagents": [ /* rows from provider-subagents, cap 40 */ ],
  "children": [ /* agents whose parentAgentId is this one */ ],
  "permissions": [ /* pending asks: tool name + age only */ ] }
// type=lead&id=LA  → the groups[] object for that lead, nothing new to compute
```

The bounds are the point: `GET /agents/{id}/timeline` has **no** server-side cap (`limit == 0` →
`usize::MAX`, `api.rs:547-565`, `manager.rs:1020`) and `/ids/{id}/trace` runs
`git log --all -n 50` (`manager/ids.rs:955`), so the app and §7's tools must both come through this
route, which asks for 40 rows and 20 commits, rather than the raw ones.

Why a route and not more overview keys (4.6 first floated `runs[].trace`): a trace costs a git walk per
run, so 200 runs would turn one cheap list call into 200 git calls. On tap it is one walk.

---

## 4. The screen

One screen, four kinds of block: a status strip, orchestrator groups, a compact failures strip, and
the archived tail. Everything from one call; `AgentDetailView` stays exactly as it is.

### 4.1 Sections

1. **Status strip** (top, sticky, one line, scrolls away on small Dynamic Type): counts from
   `counts` — need-you, running, queued, failed-in-horizon. Tap a number to filter the groups.
2. **NEEDS YOU** — any run or agent whose `bucket == needs_input` (`bucket.rs:41-45`), lifted out of
   its group so nothing waits silently. This is the only section allowed above the groups.
3. **One section per group**, in the daemon's order (3.3). Header: lead code (`LA`), its title from
   the `lead` id row, then a two-line orchestrator caption:
   *`orchestrated by Claude session "LA nightly 2" · nezopt · seen 3 min ago`* — the `evidence` value
   decides the wording: `session`, `parentLabel` → "subagent of <parent title>", `idAgent` → "declared
   by <agent>", `taskOwner`/`createdBy` → "started by <device|mcp:token>" (7.4), `leadOnly` → "no
   orchestrator recorded" (never a guess). Right of the header: `3 runs · 5 agents`.
4. **Loose** — `loose.runs` / `loose.agents`, only when non-empty. A run that nobody started through
   agentd (`direct:<owner>`, `work.rs:612-652`) belongs here or in its own `direct:` group.
5. **FAILED RECENTLY** — `failedRecently`, a collapsed strip: one line per failure, `showMore` after 3.
   Failures are visible, not the screen (his words).
6. **IDLE AND CLOSED** — off by default; the existing `showArchived` toggle (`AgentsView.swift:89-95`)
   becomes a second tab-like filter that re-calls with a bigger `?horizon=`.
7. **ON SCHEDULE** — `schedules`, one line each: name, cadence, next run, last run, and a pause/resume
   chip that is **read-only here** (the daemon's schedule writes are owner-only and stay in the detail
   view). Below it, a right-aligned footer from `usage`: `12,40 $ i alt · siden 2 d`. Cost is the one
   number he has never seen on this screen and the server already computes (`api/orch.rs:138-172`).
8. **PROVIDERS** — `providers`, one collapsed line: a provider whose breaker is tripped is the reason
   runs sit in `starting`, and nothing on today's screen says so (`api.rs:220-255`,
   `manager/breaker.rs:259`). Shown only when at least one is not `closed`.

### 4.2 A row

```
<glyph>  LA-R200  Agents screen note                        qoder
         running · LA-C090 · nezopt · SecretaryIOS
         3 files open                                3 min ago
```

- Line 1: state glyph + run id (or change id, or agent title when there is no id) + lane/provider chip.
- Line 2: the screen state (`activity`), the change id, the host (or "host unknown"), the workspace.
- Line 3: `note` / `lastActivity.text`, one line, clipped, secondary colour; omitted when nil.
- Trailing: relative `updatedAt`. `Host` and `workspace` are the two fields that will often be empty
  (2.2) — render "—", never a wrong machine.
- Agent rows are the same shape minus the run id, with provider·model as the chip.

### 4.3 States and colours

Reuse `Theme` and the existing bucket mapping (`AgentsView.swift:6-25`) so the detail view and the
Plugins card keep matching colours.

| State | Glyph | Colour | Today's equivalent |
| --- | --- | --- | --- |
| needs input | `hand.raised.fill` | `Theme.warning` | same |
| queued | `clock` | `Theme.textSecondary` | new |
| running | `play.circle.fill` | `Theme.accent` | same |
| verifying / merging | `checkmark.seal` | `Theme.info` | new |
| succeeded | `checkmark.circle.fill` | `Theme.positive` | was "Finished" |
| ended, nothing to show | `circle` | `Theme.textSecondary` | new (`empty`, `ended_*`) |
| failed / error | `exclamationmark.triangle.fill` | `Theme.negative` | same |
| lost | `questionmark.circle` | `Theme.negative` | new |
| stopped | `stop.circle` | `Theme.textSecondary` | new |

`Theme.info` exists (`ios/Secretary/Shared/Components.swift:26`, with accent `:9`, textSecondary `:21`,
positive `:23`, negative `:24`, warning `:25`), so the table needs no new token.

### 4.4 Empty, error, loading

- **Loading**: last payload kept while refreshing (no white flash); one `ProgressView` in the toolbar.
- **Empty (nothing in horizon)**: "No agents in the last 3 days" + the existing hint "Start one from
  Secretary Code or ask Lucina." (`AgentsView.swift:73-82`) + a `Show archived` button.
- **Server without the route (404)**: keep today's `unavailable` path (`AgentsStore.swift:60-79`) —
  one line, "This server doesn't offer Agents yet.", and fall back to rendering `/v1/agents/items` in
  the new row style, so a new app against an old daemon still shows something.
- **Partial failure**: `notices[]` (e.g. `laneLs`) renders as a footnote line at the bottom of the
  groups, not an alert; the payload is still useful.
- **Truncated**: `truncated.runs > 0` → "214 more runs hidden · pull to widen".

### 4.5 Refresh

Keep what works: the SSE stream stays subscribed while the screen is up and active
(`AgentsLive`, `AgentsView.swift:29-48`; `AgentsStore.runStream` `:174-199`).

- Pull to refresh → `GET /v1/agents/overview`.
- While live: a `stream.reset`, or any `agent_state` event for an agent in the payload, schedules one
  refetch debounced to **10 s**, floor **20 s** between fetches. No per-event fetch.
- While not live: poll every **30 s** (today it is 5 s for one unbounded list,
  `AgentsView.swift:108-114`; this payload is bigger and the screen is a dashboard, not a chat).
- The `Live` toolbar glyph stays (`:97-103`). `.task` on appear stays (`:107`).
- Nothing new for "he is looking at it": the app already posts presence every 45 s while active
  (`NotificationCenterStore.swift:280-283`, `presenceInterval` `:38`, `NotificationsClient.swift:31-34`)
  and that is what silences agent pushes server-side (`notify/mod.rs:399`). The screen consumes that
  fact, it does not create one — and it explains why a finished run often has no push behind it (1.2).

### 4.6 Tap, a11y, Dynamic Type

- Tapping any agent row goes to today's `AgentDetailView(agentId:fallbackTitle:)` — unchanged
  (`AgentsView.swift:63-67`, `AgentDetailView.swift`). Tapping a run row with a linked agent goes to
  that agent's detail; a run with none opens a new `RunDetailView` fed by `GET /agents/detail`
  (3.7) — which is also how the ids trace and the run's commits reach the phone at all, since `ids`
  is not in `TOP` (`agents.rs:85`) and the first draft's "add `runs[].trace` to the payload or grow
  `TOP`" is answered better by the second call.
- A run or agent sheet ends with one button: **"Ask Lucina about this"** (7.6, S11). It opens the chat
  with the run id in the draft, it does not send anything.
- Stop / archive actions move from `AgentDetailView`'s menu (`:144-158`) into a row swipe
  (`.swipeActions`), so the screen can act without opening anything.
- VoiceOver: one `.accessibilityElement(children: .combine)` per row (as today, `:168`), reading
  "LA-R200, Agents screen note, running, lane qoder, nezopt, 3 minutes ago" — the state word from the
  label table, not the glyph, and never the glyph alone. Group headers are `.header` traits, so the rotor
  lists sections. `accessibilityIdentifier("agentsList")` stays (`:119`); add `agentsOverviewGroups`.
- Dynamic Type: the screen must read at AX1–AX5. Line 1 and line 2 are the payload; line 3 hides at
  `.accessibilityLarge` and above, and the lane chip wraps under line 1 instead of truncating. Today's
  row truncates instead of wrapping (`lineLimit(2)` on the title and `lineLimit(1)` on the caption,
  `AgentsView.swift:147,153`) and fixes the glyph column to `width: 26` (`:141`); the empty state uses
  a hard `.font(.system(size: 44))` (`:75`). Use `.body`/`.footnote`/`.caption` and no fixed point
  sizes in the new row.

### 4.7 The sketch

Plain ASCII; `>` running, `#` queued, `o` succeeded/ended, `!` failed or needs you, `-` idle,
`?` lost. Labels here in English; on his phone they are Danish (§4.8).

```
Agents                                                            * Live
------------------------------------------------------------------
1 need you   3 running   1 queued   2 failed in 3 days
------------------------------------------------------------------
NEEDS YOU
  ! LA-C091   index rebuild                                   qoder
      permission asked: write crates/lucina-agents/work.rs
      LA - opus-4-5 - nezopt - SecretaryIOS - 12 s ago          [Allow]
------------------------------------------------------------------
LA   Lucina Agents                              3 runs - 5 agents
    orchestrated by: Claude session "LA nightly 2"
                     nezopt - opus-4-5 - seen 3 min ago
  RUNS
    > LA-R200   Agents screen note                              qoder
        running - LA-C090 - nezopt - SecretaryIOS - 3 min ago
    # LA-R201   search index                                   queued
        2nd in the lane - nezopt - SecretaryIOS - 20 min ago
    o LA-R199   nightly 2                                      claude
        verified - LA-C087 - head 8f2c1a - 1 h ago
  AGENTS
    > LA-C090 note              claude - opus-4-5 - nezopt  2 s ago
    - ink-sync check            codex - gpt-5              3 h ago
------------------------------------------------------------------
direct:nezopt   lane runs nobody started through agentd
    > deep-task-7               qoder - glm-4.7 - nezopt   8 min ago
------------------------------------------------------------------
LOOSE   no lead, no session, no parent recorded
    ? reindex audit   codex - gpt-5 - host unknown - 40 min ago
------------------------------------------------------------------
FAILED RECENTLY (2)
    ! LA-R198   reindex           claude - opus-4-5 - 4 h ago        >
    ! sync notes                  secretary-code - mac - 1 d ago     >
------------------------------------------------------------------
214 more runs hidden - pull to widen
lane ls did not answer: queue positions may be stale
```

### 4.8 Strings

Every new label goes in `Localizable.xcstrings` with `en` as source and a `da` value; **no `it`**
value (the brief; Italian is a supported app language — `CFBundleLocalizations: [en, it, da]`,
`ios/project.yml` — so an untranslated key falls back to the English source, which is what
`sync-strings.sh` + `ios/l10n/translations.json` produce today for the rest of the app). Note that
`translations.json` stores each key as a two-element array `[italian, danish]`, so a `da`-only entry
needs the merge tool to accept an empty first slot — **the tool `ios/scripts/sync-strings.sh:25` calls
(`tools/l10n-merge`) is not in this worktree nor on `main` (`git ls-tree main --name-only tools/`),
so this step is [not verified]; until it is confirmed, write the keys straight into the catalog by
hand and leave `it` out.**

| en | da |
| --- | --- |
| Agents | Agenter |
| Needs you | Har brug for dig |
| Running | Kører |
| Queued | I kø |
| Verifying | Verificerer |
| Merging | Fletter ind |
| Succeeded | Lykkedes |
| Ended with nothing left | Sluttede uden noget at vise |
| Failed | Fejlede |
| Lost | Mistede kontakten |
| Stopped | Standset |
| Idle and closed | Tom og lukket |
| orchestrated by | styret af |
| no orchestrator recorded | ingen styrer registreret |
| subagent of | underagent af |
| declared by | erklæret af |
| host unknown | maskine ukendt |
| Failed recently | Fejlede for nylig |
| Show archived | Vis arkiverede |
| No agents in the last 3 days | Ingen agenter i de sidste 3 dage |
| pull to widen | træk for at udvide |
| Runs | Kørsler |
| On schedule | Planlagt |
| next | næste |
| In total | i alt |
| Provider stopped | Udbyder stoppet |
| Waiting for permission | Venter på tilladelse |
| started by | startet af |
| Ask Lucina about this | Spørg Lucina om dette |
| Tell the lead … | Sig til den, der styrer … |
| Stop this run | Standset kørslen |
| Stop LA-R200? | Standse LA-R200? |
| Your words: “…” | Dine ord: “…” |
| I cannot reach who runs this | Jeg kan ikke finde frem til, der styrer dette |
| Lucina cannot merge, deploy or edit — that is your call | Lucina kan ikke flette, udgive eller rette – det er dit valg |

Existing keys that must gain a `da` value at the same time (they are on this screen and have none):
"Failed", "Running", "Needs permission", "Finished", "Idle and closed", "No agents yet", "Show
archived", "Agents", "Coding agents on nezopt". Also fix the row's "Error" → use the new "Failed"
label, so a row does not read "Fejl" under an English "Failed" header.

---

## 5. Slices, smallest first

No CI runs any of this: `.github/workflows/verus.yml` is proof CI and the only workflow in the tree.
Every check below is run by hand on nezopt/p1 and on the phone.

### S1 — daemon: `GET /agents/overview` (+ `/agents/detail`), without `lastActivity`

`crates/lucina-agentd/src/api/overview.rs` (new submodule, merged in `api.rs:197-206`), built only
from `Manager::list`, `work_list`, `summarize`, `ids_list`-style lookups and `sessions_view`, plus the
3.6 sections (`/providers`, `/usage`, `/schedules`, `/permissions`, `/commands` counts).
`api/detail.rs` (3.7) is the same submodule and the same gate helper, so the run sheet and the agent
sheet do not need a `TOP` edit; the state→`activity` map, the group key, the bounds and the ordering
are pure functions in `crates/lucina-agents` (`overview.rs` there) so the app and the daemon agree on
one definition.

Tests:
- unit, in `api/overview.rs`'s `#[cfg(test)] mod tests` (the pattern in `api/work.rs:92-102`):
  grouping (`lead:LA` before `direct:`), ordering, the 14→7 state map, the horizon filter, each cap
  and its `truncated` count, and a walk of the emitted `serde_json::Value` asserting that no key
  named `spec`, `prompt`, `diff`, `env`, `environment`, `token`, `transcript`, `body`, `input`,
  `secret` ever appears.
- integration, `crates/lucina-agentd/tests/overview.rs` (new) using `mod common;`
  (`tests/common/mod.rs`: `Daemon`, `Run`) and the fake-`lane` script pattern from
  `tests/work.rs` (a `lane` stub that answers `ls`/`status` from
  `crates/lucina-agents/tests/fixtures/lane/*.json`): start a job, archive an agent, call the socket
  path `/agents/overview`, assert `groups`, `counts`, `?lead=` filtering, `?lean=1` skipping
  `lane ls`, `/agents/detail?type=run` answering with the trace keys of 3.7 and no diff text, and the
  gate: a `device:` origin passes, an `mcp:` origin passes, no origin header (unknown) gets 403
  `OWNER_ONLY`.
- `cargo test -p lucina-agentd -p lucina-agents`.
- **S9/S10 depend on S8**: until `service:lucina` is a known caller (3.5), the overview is readable by
  devices and MCP clients only — Lucina's own chat turns are not one of those.

### S2 — proxy: pin the contract (a test change only)

Nothing to allow — 3.5 shows `/v1/agents/overview` already maps to `/agents/overview`. Change:
- `crates/secretary-server/src/agents.rs:464` `paths_follow_the_contract`: add
  `("/v1/agents/overview", "/agents/overview")` and `("/v1/agents/detail", "/agents/detail")`.
- `services_only_ask_and_mcp_never_answers`: add the 403 for `Service` + `GET /agents/overview`, and
  the pass for `Mcp` + `GET`.
- `crates/secretary-server/tests/agents_contract.rs`: a device GET of the path reaches
  `/api/secretary/agentd/agents/overview` with `X-Lucina-Origin: device:<id>`, and the answer keeps
  the proxy's `Cache-Control: no-store` (`agents.rs:440`).
- Do **not** add `overview` to `TOP` (`:85`); if someone later moves the route out of `/agents`,
  these tests break first, which is the point.
- `cargo test -p secretary-server`.

### S3 — app: model, store, view

`AgentsOverviewModels.swift` (decodable mirror of 3.2, lenient like `AgentListResponse`,
`AgentsModels.swift:170-186`), `AgentsOverviewStore` (payload + counts + filter + refresh policy of
4.5), a rewritten `AgentsView` (§4), `PluginsView.swift:71-76` reads the new counts. Adding files
needs no `project.yml` edit (`sources: - path: Secretary`, `ios/project.yml:25-26`), but
`xcodegen generate` must run before the first build.

Tests, in `ios/SecretaryTests` (the existing unit target; new file `AgentsOverviewTests.swift`, or
added to `AgentsTests.swift`): the fixtures and the HTTP stub are already there —
`StubURLProtocol` (`ios/SecretaryTests/TestSupport.swift:5`, with `.handler`, `.requests`,
`.makeClient()`) and the `itemsJSON` / `snapshotJSON` / `timelineJSON` fixtures
(`ios/SecretaryTests/AgentsTests.swift:15-65`), plus the `store(_:)` helper (`:69-73`).
- decode a fixture payload → correct groups, order, `activity` labels, clipped note;
- missing keys (`host`, `orchestrator`, `workspaces`) → nil, no crash, "—" in the row;
- `truncated` and `notices` render;
- 404 → `unavailable`, and the `/v1/agents/items` fallback path renders rows in the new style;
- a bad origin (`{"error":{…}}`) → the error line, list keeps the last payload;
- the fetch policy: two `agent_state` events inside the debounce window cause one request (count
  `StubURLProtocol.requests`);
- run them with `xcodebuild test -scheme Secretary` (`ios/README.md:52-57`); `SecretaryUnit` is the
  unit-only scheme (`ios/README.md:59`).
**The screen itself is judged on his iPhone, not in a Simulator**: unit tests need a simulator
destination to execute (`ios/README.md:37-59`), but no design decision here is checked by a simulator
screenshot. Device install is the owner's own path (Xcode on the mac, or
`POST /v1/agents/devices/{d}/install`, `api/devices.rs:6,32` — that route builds on nezopt; the iOS
app is not built that way, so this is an Xcode install **[not verified]**: I found no scripted iPhone
install in the tree; `tools/phonepkg` builds Android APKs).

Strings: the §4.8 table into `Localizable.xcstrings` (`en` + `da`) plus `da` for the nine existing
keys. After that, run `ios/scripts/sync-strings.sh` only if `tools/l10n-merge` turns up (4.8).

### S4 — `lastActivity`: the "what it is doing now" line

Daemon: the newest timeline row for up to 40 agents (3.3), one clipped line; `manager.rs` already
keeps rows in memory (`manager.rs:769`), so no new I/O. Runs stay `null` until the `lane` side gives
an `updated` stamp (2.2) — then keep it on `WorkJob` at each poll (`manager/work.rs` poll loop,
`WorkConfig` at `:60-99`).
Tests: unit on the row→`{at,kind,text}` clip and the 40-cap; integration that a running agent's
overview line names its last tool; app: a row with `lastActivity` renders line 3, one without omits it.

### S5 — `workspaces`: the board rows in the payload

`groups[].workspaces` (3.4) from `board()` (`manager/pipeline.rs:1122+`), cap 40, skipped by
`?lean=1`. Beyond the first-draft keys this also carries `task{owner,via,mergedAt,flaw}` (join
`GET /pipeline/tasks` on the workspace, `api/pipeline.rs:84`), `leases[]` (`device_leases`,
`pipeline/mod.rs:259-269,522-534`), `services[]` (`api/terminals.rs:608-627`) and `terminals[]`
(`terminals/mod.rs:51-70`) — the last two are the reason this slice pays the `?lean=1` gating: they
cost a `/proc` walk per row, so they ship with `board()` and not with S1. Tests: the
fake-`lane`/fake-git harness in `tests/pipeline.rs` (`mod common;`) already
builds worktrees; assert the keys, the cap, and that `commands`/`spec`/`scripts` text never appears.
App: the "merging / merge queued" colour (4.3), a workspace line under the group header, and the
lease/service marks 4.1 rows 5 and 8 draw from.

### S6 — a real host per agent and per run

Needs a write-side fact, not a read-side one (2.2): record the host on every agent (default the
daemon's own host at create, `manager.rs:465-470`/`:1538`), carry it onto `WorkJob` at start, and
widen `SESSION_HOSTS` (`lucina-agents/src/external.rs:109`) once the owner says which machines
really run agents —
including whether the S20 and the POCO (agentd's `poco` = "surya", `pipeline/mod.rs:272-277`) do.
**Owner decision needed before this slice**: which hosts exist and what they should be called on
screen. Tests: create/beat paths assert the field; overview emits it; the row shows a machine word
instead of "—".

### S7 — "waiting on a lock"

Not buildable from what agentd stores today (2.2). Either `lane` reports it (then: a new `WorkState`
variant in `work.rs:86-105`, one `activity` bucket `waiting`, one glyph, one string each in
`en`/`da`, and the state map test in S1 extended), or the screen keeps showing `queued` with
`queuePosition`. Do not invent a lock from `blocked` (`manager/work.rs:109-110`) — that word means an
unreadable jobs file. **[not verified]** whether `lane` has a lock concept at all: its config and
binary are outside what this run may read.

### S8 — daemon: let Lucina's own service caller read, and add one stop

Three small writes, all of them gates rather than features (3.5, 7.3):
- `crates/lucina-agentd/src/peer.rs:101-116` — `origin()` learns the service names it accepts, so
  `service:lucina` stops arriving as `Origin::Unknown` (`manager/orch.rs:68-77` → `Caller::Unknown`).
  Follow `requester()` (`peer.rs:141-149`), which already special-cases a service caller.
- `api/overview.rs` + `api/detail.rs` share one `may_read(caller)` helper implementing
  `Local | OwnerDevice | Mcp | Agent | Service("lucina")`, 403 `OWNER_ONLY` otherwise.
- `POST /work/{id}/stop` (`api/work.rs`, handler in `manager/work.rs`): `lane stop <runId>` then one
  status poll, reusing the spawn/timeout shape of `run_lane` and `query_status`
  (`manager/work.rs:1077-1081,1187-1195,1667`) and the process-group kill used in `manager/gate.rs:190`
  for the daemon's own children. **The answer is the observed state, not a promise**: a stopped run is
  terminal on the poll that reads `state:"stopped"`
  (`a_stopped_lane_run_is_terminal_on_the_poll_that_reads_it`, `manager/work.rs:2841-2843`), so the
  handler returns `{stopped: bool, state: "…"}` after that poll. **[not verified]** the `lane stop`
  argument and output — the binary is outside what this run may read (S7 note holds).

Tests: unit in `peer.rs` (`service:lucina` → the accepted service caller, `service:whatever` →
Unknown); the `tests/overview.rs` gate walk gains `service:lucina` passing and `service:other` at 403;
`tests/work.rs` gets a stop case on the fake-`lane` stub answering `stop` then `status` → assert the
job is `stopped` in one poll, and that a stub `lane` that fails to run answers `{stopped:false}` with
`notices`. `cargo test -p lucina-agentd`.

### S9 — Lucina's chat tools: reading (7.1)

`crates/lucina-tools/src/tools/agents.rs` (new), declared in `tools/mod.rs` and added to `builtin()`
("Every built-in tool, in prompt order"), so `LUCINA_TOOLS=all|name,name` can switch them off
(`lib.rs:6-8`). Each is `SideEffect::None` (`lib.rs:59-73`). The daemon call goes the way `reach.rs`
already does it — `agentd_request(socket, method, path, body)` (`reach.rs:1910-1929`) — with the socket
from `LUCINA_AGENTD_SOCKET` else `$XDG_RUNTIME_DIR/lucina-agentd/agentd.sock` (`:343,380-381`).
No new HTTP client, no token: it is a unix socket on the same host, and S8 is what makes the caller
identity hold.

Tests, in `crates/lucina-tools` (the crate already tests tools against a `Ctx`, `lib.rs:762`
`deny_list_and_selection`): a stub socket server answers `/agents/overview` and asserts each tool's
args stay inside its bounds (limit ≤ 40, horizon ≤ 720), that a `{"error":{…}}` body becomes the
`ToolError` the model sees (`lib.rs:90-98`), that no name trips `is_denied_name` (`:483-495`), and that
none of the four read tools is in `OWNER_ONLY_TOOLS` (`:532-538`) — they are hers on any turn, and
`Registry::without` (`:688-696`) must keep them on an MCP turn (`Origin::Mcp`, `:344-348`). The two
write tools of S10 go the other way and are tested there.

### S10 — Lucina's chat tools: relay and stop (7.2, 7.3, 7.5)

Same file, two tools, and the resolution ladder of 7.4 lives in `crates/lucina-tools` as a pure
function over the payloads S1/S8 serve, so it is testable without a daemon:
- `agents_run_message` — `SideEffect::Delegate` (`lib.rs:59-73`: "Hands work to another AI agent … not
  confirmed by the owner: Lucina's own self-review decides, and the hard limits of `lucina-delegate`
  hold (no secrets out, no money, depth 1, never from Lucina MCP, code only in a sandbox)"), requires
  `ctx.owner_turn` (`lib.rs:360-363`), refuses `ctx.origin == Origin::Mcp` (`lib.rs:344-348`), and posts
  to `/agents/{leadAgentId}/send` with `activeTurnBehavior: "steer"`.
- `agents_run_stop` — `SideEffect::External`, which by the crate's own rule never runs in the turn that
  asked (`pending.rs:1-6`): it becomes a `PendingAction {id,tool,args,summary,…}` (`:23-30`,
  `DEFAULT_TTL` = 10 min, `:19`) and executes only on an explicit yes in a later turn
  (`classify_reply`, `:237`). The `summary` carries the run id, the lane, and his words clipped.
- `crates/lucina-agentd/src/api.rs:415-453` — the `SendBody` gains `relay: {via, ownerWords}` and the
  non-agent arm (`_ => m.send(&id, &quote(body.prompt), …)`, `:446-451`) formats it instead: today that
  arm accepts *any* caller that is not an agent and quotes the text, with no attribution at all.
- `crates/lucina-agents/src/envelope.rs` — a `Source::OwnerRelay { agent_id, owner_ref }` variant
  (`:19-22` has only `AgentMessage`/`AgentNotification`; `None` renders `kind="user-message"`,
  `:101-121`) so the lead sees *whose* words these are, and the text goes through `quote_reserved`
  (`:242`) as every injected message does. The formatting happens in the daemon, not in `lucina-tools`:
  `crates/lucina-agents` is in the agentd closure and not in `lucina-rs`'s (`deploy/targets.tsv:5,6`).
- the record of 7.5, appended **inside** the new handlers by `crates/lucina-agentd/src/manager/ids.rs`
  (the ledger is append-only with a `prev` chain, `:4-24`; `record_end` is the existing example of the
  daemon writing a run row itself, `manager/work.rs:1558-1591`), so the act lands in `ids.jsonl` with his
  words in it and no write gate is widened to get it there.

Tests: unit on the envelope — the relay line renders `kind="owner-relay"`, round-trips through
`parse_message`, and an owner text containing `</lucina-system>` cannot escape it (the new variant joins
`round_trip_and_refusals`, `envelope.rs:413-432`, which already asserts escaping and the refusals); unit
on the ladder (each of 7.4's six answers, and "nothing found" → refusal); unit on the tools
(`owner_turn=false` → the tool refuses, an MCP-turn call → refuses, the stop returns a pending id and
does not touch the socket, and both names appear in `OWNER_ONLY_TOOLS` so `Registry::without` drops them
on an MCP turn). Integration in `crates/lucina-agentd/tests/orchestration.rs` (exists) for a steer into a
session-backed agent: assert a `CommandBody::Steer` row lands in the queue (`manager.rs:1844-1868`), that
the relayed envelope line appears in the target's timeline as an `agent_message` tool call with a
`sender` (`envelope.rs:268-303`, `timeline.rs:149-174`), and that the run's `ids.jsonl` gained exactly one
row naming `lucina-chat` (`tests/ids.rs` is where the ledger is exercised).

### S11 — app: the chat bridge (7.6)

`AgentsView`/`RunDetailView` get the "Ask Lucina about this" button (4.6) that opens chat with a draft
mentioning the run id — no send. Two existing gaps make this a slice rather than a line of code: the
push route `/agents/<id>` does not navigate today (`open(route:)` has no `agents` case, so it falls
through to the Chat tab — `ios/Secretary/Features/Chat/LucinaRich.swift:590-660`; same in
`NotificationRoute.tab(for:)`, `NotificationModels.swift:332-342`), and agent conversations are hidden
from the inbox on both sides (`notify/ingest.rs:161-163`, `Timeline.swift:183` used at
`NotificationCenterStore.swift:141`). Fix the route so a "needs permission" push lands on the agent
(3.5's data makes the screen worth landing on); leave the hiding alone. Tests: `open(route:)` returns
the Agents tab for `/agents/<id>`; the draft string appears in `Localizable.xcstrings` with `da`.

### S12 — strings and the schedule/cost sections (4.1 (7)-(8))

The §4.8 rows into the catalog, `en` + `da`, no `it`; the schedules/usage/providers render. Tests: the
decode fixtures gain `schedules`, `usage`, `providers` and a missing-key variant (S3's lenient-decode
case already covers the shape).

### What must be packaged before deploy and install

| Slice | Artefact | Where it goes |
| --- | --- | --- |
| S1, S4, S5, S6, S7, S8 | `lucina-agentd` binary (crate closure `deploy/targets.tsv:6`: `crates/lucina-agentd`, `crates/lucina-agents`, `crates/lucina-approvals`) | nezopt, systemd unit `deploy/lucina-agentd.service`; `tools/deploy-guard plan` reports how far the live commit lags |
| S9, S10 | **`lucina-rs`** binary — `crates/lucina-tools` and `crates/lucina-server` are both in its closure (`deploy/targets.tsv:5`) | nezopt, `deploy/lucina-rs.service`. Same host as the daemon, which is what makes the unix-socket call of 7.1 work without a token |
| S10 (envelope, audit, the two new daemon routes) | `lucina-agentd` again — `crates/lucina-agents` is in *its* closure (`deploy/targets.tsv:6`) and **not** in `lucina-rs`'s, so the `Source::OwnerRelay` variant and the audit row are the daemon's side of the same change, and the daemon is what formats the envelope | nezopt, same unit as S1 |
| S2 (only the test change) | `secretary-server` binary (`deploy/targets.tsv:16`) | p1, `deploy/secretary-server.service` — no functional change, so it needs no rollout by itself |
| none | `secretary-mcp` (`deploy/targets.tsv:17`) is **not** in this design's delivery: §7 keeps it out, and it runs on p1, so it reaches the daemon over `/api/secretary/agentd…` and could not use the socket at all | — |
| S3, S5(app side), S11, S12, strings | the iOS app build | his iPhone; `scripts/build-ios-core.sh` first only if the Rust engine changes (`ios/README.md:39-43`) — none of these change engine code, so no xcframework rebuild; then `xcodegen generate`, build, install |
| all | nothing is published to a package registry; the binaries above and the app build are the whole delivery surface | |

Order that makes sense: S1 → S2 → S3 lands the screen end to end; S4 is the first thing the owner will
notice as missing ("what they are doing"), so it goes next; S8 → S9 → S10 is the whole chat side and can
start any time after S1, because S9 is read-only and S10's stop is a confirmed pending action; S11 rides
with S3. S6 and S7 need an answer from him (which hosts, whether `lane` knows locks) and should not block
the restyle.

---

## 6. What similar projects do

**The survey this section was supposed to summarise is not there.** The brief pointed at
`/home/nez/scratch/lane-out/la-r200-agents-screen-design/survey.md`. It does not exist:
`/home/nez/scratch` holds only `offload/` and `ss-base/`, there is no `lane-out` directory, and
`find /home/nez/scratch -iname '*survey*'` answers nothing. The brief also forbids me from searching the
web myself, and I did not. So this section carries **no citations**, and says so rather than inventing
any. When the survey lands, the "why here" column below is where its takeaways get adopted or rejected,
and each row must then name its source.

What I can offer in the meantime is the comparison at the level of *kind*, from what these tools
generally do — every line marked, because none of it was read this run:

| The question a comparable UI answers | Usual answer in the wild **[not verified — general shape, no source read this run]** | This design | Why |
| --- | --- | --- | --- |
| Group by what? | CI tools group by pipeline or branch; agent tools group by session or by agent | **by orchestrating lead** (3.2 `groups[]`; `summarize` already groups by lead, `work.rs:670-712`) | his words: "which coding agent is orchestrating them" |
| Where does "now" come from? | a live stream or an aggressive poll | the existing SSE stream plus a 30 s poll, one debounced refetch (4.5) | the stream is already there (`AgentsStore.swift:174-199`); a per-event refetch of a 250 KB payload would not survive a busy night |
| How much per screen? | long flat lists, or one agent per page | bounded groups, caps, a `truncated` count (3.3) | a phone, and today's screen is one unbounded list (1.2) |
| Failure first, or everything? | most agent UIs lead with the failing or asking item | NEEDS YOU on top, failures a strip below (4.1) | he asked for everything, and for failures not to be the screen |
| Does the dashboard act? | usually yes: stop, retry, approve inline | the screen stops an agent or answers a permission (4.6); **Lucina** may only stop a run (7.3) | the write surface is where a wrong tap costs the most (7.5) |
| Chat with the fleet? | a side panel opening one agent's transcript | no transcript on this screen at all; questions go to Lucina in her own chat (§7) | prompt and message text is what §3.5 refuses to ship, and one agent's transcript is `AgentDetailView`'s job |
| Cost? | tokens/spend per run is prominent in hosted products | a footer total (4.1 (7)), per provider | the daemon already computes it (`api/orch.rs:138-172`) and the phone never showed it |

**[not verified]** the whole middle column. It is a shape argument, not a citation, and no decision in
§3–§5 rests on it: each one is argued from this repo in its own section.

---

## 7. Lucina in the chat: she reads everything, she steers through the lead

The owner's question, verbatim: *"i can also ask lucina about some agents if i want to and then she
with mcp steers the orchestrator or directly the agents. decide this conveniently"*.

**The decision, in one paragraph.** Reading: yes, everything, through the same payload as the screen.
Steering: **through the orchestrating lead, never around it** — she relays his instruction verbatim to
the agent that owns the run, and that agent decides and acts with the tools it already has
(`crates/lucina-agentd/src/mcp.rs:1084-1098`: `send_agent_prompt`, `cancel_agent`, `create_agent`, all
of them already confined to its own subagents by `may_message`/`may_touch`,
`manager/orch.rs:270-283,505-514`). The one thing she may do herself is **stop a run, on his explicit
ask** — and even that goes through the confirmation flow the tool crate already has. Two reasons for
"through the lead" rather than direct: the lead is the only party holding the plan, the chain and the
worktree invariants, which a chat turn does not; and the tree has made this choice before — the
delegation tools "never merge, push main or deploy (the coordinator decides)"
(`crates/lucina-tools/src/tools/reach.rs:1-16`). Two channels stay out, and that decides where the code
goes: she does **not** do this through `secretary-mcp` (that surface belongs to coding agents; it runs
on p1, `deploy/targets.tsv:17`, so it reaches the daemon over HTTP, and its 24 `Scope::Agents` tools —
`crates/secretary-mcp/src/tools.rs:880-928`, `scope.rs:32-40` — are already audited without prompt
text, `agents.rs:432-463`), and she does **not** get a general "message any agent" tool, which would
need an exception to `may_message` — the very rule that keeps a worker out of a stranger's tree.

### 7.1 The read tools

New file `crates/lucina-tools/src/tools/agents.rs`, declared in `tools/mod.rs:3-40` and returned from
`builtin()` (`tools/mod.rs:44`), each `SideEffect::None` (`lib.rs:59-73`), each reaching the daemon the
way `reach.rs` already does (`agentd_request`, `reach.rs:1910-1929`).

| Tool | Args | Answers | Daemon call |
| --- | --- | --- | --- |
| `agents_overview` | `lead?`, `horizon?` (≤720), `lean?` | "what are the agents doing", "what is LA running", "anything needing me?" | `GET /agents/overview` (3.2) |
| `agents_detail` | `type` = run / agent / lead, `id` | "what is LA-R200 doing", "what did it produce", "who owns it" | `GET /agents/detail` (3.7) |
| `agents_runs` | `state?`, `lead?`, `limit` ≤50 | runs older than the screen's horizon, and the queue | `GET /work?old=true` (`manager/work.rs:1122-1194`) |
| `agents_find` | `query`, `limit` ≤20 | "the agent about ink sync" — free text over titles and history | `GET /agents/search` (`api/orch.rs:110-113`, `manager/search.rs:241`) |

Four, not twelve. A chat turn pays for every schema in the model's prompt, and
`agents_overview` + `agents_detail` between them answer everything §3 puts on screen; the other two
exist only for what the bounded payload cannot say (older than the horizon, and a text search).
`secretary-mcp` keeps its 24 tools for coding agents (`tools.rs:880-928`), unchanged by this note (7.6).

Two hard conditions on all four: they are **GET only** — a tool that accepted a body would be a write
wearing a read's name — and what she gets is the same filtered payload the phone gets. She must not have
a wider read than the screen, or "what the app shows" stops being answerable from the app: §3.5's deny
list is her deny list too. No prompts, no diffs, no environment, no tokens. She is the one channel that
already holds `secrets_status`/`secrets_audit` (`lib.rs:532-538`), so an agents tool leaking
`runtimeInfo` would be read by her and repeated to him in plain text. Config files stay out as they do
for the endpoint (S note, §3.5): she refuses to read `~/.config/lucina-agentd/*` through this surface.

### 7.2 The relay: "message the owner of this run"

The brief's name for this tool is ambiguous: read literally, "message the owner of this run" means
messaging *him* — and he is the one already typing to her. As designed it messages **whoever owns
(orchestrates) this run, on his behalf, in his words**. The other reading needs no new tool: a message
*to him* is what `lucina_reply` and approval escalation already do
(`crates/secretary-mcp/src/tools.rs:825-827`, `crates/secretary-server/src/approvals.rs:1378-1432`).

- **Tool** `agents_run_message(runId, instruction, ownerWords)`, `SideEffect::Delegate` (`lib.rs:59-73`)
  — the class that exists precisely for "hands work to another AI agent", not confirmed by the owner,
  with that class's hard limits holding (no secrets out, no money, depth 1, **never from Lucina MCP**,
  code only in a sandbox). The two conditions it needs are already in `Ctx`: `owner_turn` — "The owner's
  own message started this turn (his app, his DMs, his voice): not an MCP client, an agent or Lucina's
  own initiative" (`lib.rs:360-363`) — and `origin` (`:344-348`). Either failing, the tool refuses.
- **What she sends is his sentence, not hers.** `instruction` is verbatim; the wrapper is fixed code,
  not her prose. The lead receives `<lucina-system version="1" kind="owner-relay"
  via-agent-id="lucina" owner-device-id="…">` + his text + the closing tag — a new `Source` variant,
  because `envelope.rs:19-22` knows only agent message and agent notification, and `None` renders
  `kind="user-message"` (`:101-121`), which would make a relay indistinguishable from him typing into
  that agent himself. The text goes through `quote_reserved` (`:242`) so his own words cannot forge a
  tag or close the element early.
- **Where it goes**: `POST /agents/{leadAgentId}/send` with `activeTurnBehavior: "steer"`
  (`api.rs:426-453`). Steer, always: on a running agent `Steer` becomes `CommandBody::Steer` while
  `Interrupt` becomes `Stop` followed by `Send` (`manager.rs:1844-1868`) — relaying a note must not be
  able to end a turn. The disposition comes back (`steered` / `out_of_band` / a new turn — the mapping
  `secretary-mcp/src/agents.rs:1440-1461` already words for coding agents) and she tells him that, not
  the daemon's JSON.
- **No lead found → she says so.** 7.4's last rung is a refusal: "I can't reach who runs LA-R200 — no
  session, no parent, no id agent. Say it to the lead yourself, or tell me to stop it." Never a guess,
  and never a fallback to messaging *some* agent that looks right.

### 7.3 The one direct action: stopping a run

`agents_run_stop(runId, ownerWords)`, `SideEffect::External`, which in this crate means it **never runs
in the turn that asked for it** (`pending.rs:1-6`): it is stored as a `PendingAction` (`:23-30`,
`DEFAULT_TTL` 10 min `:19`) with a summary like *"Stop LA-R200 — qoder on nezopt, running 41 min — your
words: 'stop the R200 run'"*, and executes only when a later turn of the same session is an explicit yes
(`classify_reply`, `:237`). "The model never gets to run it" is the crate's own sentence for why this is
the safe shape. So the brief's rule — she may stop a run on his explicit ask — lands as: his ask, one
tap to confirm, then it happens, with both halves recorded.

Three kinds of "run", three mechanisms, one tool:
- **a daemon-run agent** → `POST /agents/{id}/stop` (`api.rs:455-463`); `secretary-mcp`'s `agent_stop`
  already does this for coding agents, with the honest wording "Stopped agent {id}. Its work so far
  stays in its workspace." (`agents.rs:1484-1493`).
- **a `lane` run** (`runs[].runId` with no agent behind it) → the new `POST /work/{id}/stop` of S8. No
  stop route exists today (`api/work.rs`: POST `/work`, GET `/work`, GET `/work/{id}`, POST
  `/work/{id}/wait`), and the daemon only *notices* a stop: the run is terminal on the poll that reads
  `state:"stopped"` from `lane status` (`manager/work.rs:2841-2843`). Until S8 lands, the tool refuses
  lane runs instead of pretending. **[not verified]** what `lane stop` takes and prints — the binary is
  outside what this run may read.
- **a Claude session agent** (`provider: claude-session`, `lucina-agents/src/external.rs:106`) → the command queue:
  `CommandBody::Stop` for the mac-side runner (`manager.rs:1844-1868`), which means it stops when that
  runner picks the command up, and she says exactly that.

Afterwards the row reads *"stopped by Lucina, at your words"* with his sentence, in 4.3's `stopped`
style (`stop.circle`, `Theme.textSecondary`).

### 7.4 Finding the lead of a run (the ladder)

Ordered, first answer wins, and the answer is *labelled* — `orchestrator.evidence` in 3.2, which the
screen shows and her answers must repeat: "I told the nightly's lead" is only worth anything if she also
says how she knows which one that was.

1. **`WorkJob.session`** (`work.rs:266`, written from `StartWork.session`, `manager/work.rs:673-702`) →
   the session row (`sessions_view`, `manager/sessions.rs:94-107`) → its `agentId`. A session can only
   exist for a host in `SESSION_HOSTS` (`lucina-agents/src/external.rs:109`), so this rung is mac/nezopt only.
2. **`lucina.parent-agent-id`** on an agent tied to the run (`manager.rs:116-118`) — the parent is the
   orchestrator, and this is the one relation the daemon enforces (`may_message`, `manager/orch.rs:505-514`).
3. **`IdRow.agent`** for the run id (`ids.rs:212`, `IdView.agent` `:391`) — filled only for a run
   declared by hand, "a run declared by hand must name who stands behind it: give `by` and `agent`"
   (`manager/ids.rs:709-712`); `record_end` never writes it (`manager/work.rs:1558-1591`).
4. **`PipelineTask.owner` / `.session` / `.via`** for the run's workspace (`pipeline/mod.rs:34-75`) —
   who owns the task in that worktree.
5. **`lucina.created-by`** (`manager.rs:1455-1464`, whose value is `Caller::origin()`: `local` /
   `device:…` / `mcp:…` / `agent:<id>`), plus `Schedule.createdBy` and `Job.requestedBy` for a scheduled
   or job-triggered run (`schedule.rs:120`, `pipeline/mod.rs:165`). **This names who started it, not who
   is steering it** — she may say "started by mcp:lead" and must never read that as an orchestrator.
6. **Nothing** → refuse to steer; offer the stop; offer to leave his words on the run as a note row —
   written by the daemon inside the new handler, not by a `POST /ids/{id}/state` call, because that route
   is owner-and-local only (`allow(…, agents_too: false, "change the state of an id")`,
   `api/ids.rs:43-51`); and say which rungs were empty. For a plain `lane run` this is the common case
   today (2.2), and the honest answer is the useful one.

### 7.5 What is recorded, and what she must refuse

**Recorded**, in the daemon, in two places that already exist:

1. **The id ledger** — the tree's durable, tamper-evident record. `<state dir>/ids/ids.jsonl`,
   append-only, opened in append mode and never rewritten, every row carrying `prev` (the SHA-256 of the
   previous line) and `declaredBy` (`crates/lucina-agentd/src/manager/ids.rs:4-24`; the fields are
   `IdRow.prev`, `.declaredBy`, `.annotation` in `crates/lucina-agents/src/ids.rs:213-222`; the kinds are
   run/change/version/finding/lead/area, `:34-42`). One steering act = one appended row on the run id:
   `{kind: "run", id: "LA-R200", state: "stopped", by: "lucina-chat", agent: "01hz…",
   result: "at the owner's words: stop the R200 run", declaredBy: "lucina"}`. What his words are
   verbatim, the row says verbatim, clipped to 500 chars — **the words are the authorisation**, which is
   the deliberate opposite of the MCP audit, where every call is appended with `promptChars` and
   `promptSha256` but never the text (`crates/secretary-mcp/src/agents.rs:432-463`, pinned by
   `audit_lines_hold_no_prompt_text` at `:2049`). So: one free-text field, and the confirm summary and
   the ledger line come from the same string, not from two. S10 adds the rule that lets a
   `lucina-chat` line stand on a run id — today `IdRow.annotation`, the field documented as keeping a
   line "verbatim", is set only for imports ("Nothing sets it on a row the rules allow",
   `crates/lucina-agents/src/ids.rs:216-219`), and a hand-declared run must already name `by` and
   `agent` (`manager/ids.rs:709-712`). The row is appended **by the daemon inside its own stop/relay
   handler**, the way `record_end` appends a run's end row today (`manager/work.rs:1558-1591`), so no
   write gate is widened to get it: `POST /ids/{id}/state` stays owner-and-local only
   (`api/ids.rs:43-51`), and a stamp Lucina wrote herself would be worth less than one the daemon
   stamped. The ledger states its own limit, and it belongs here: a hash
   chain shows a changed, removed or inserted line but **not** a forged line appended at the end,
   because workers run as the same Unix user as the daemon (`manager/ids.rs:17-21`).
2. **The lead's timeline** — where his instruction itself lands. The relayed envelope row carries its
   `message-id` (`envelope.rs:101-121`) and a `sender` (`:268-303`), the timeline is a file per agent
   (`store.rs:184`, `<timelines>/<agent id>.jsonl`), and it reads back as an `agent_message` tool call
   (`timeline.rs:149-174`). What he said is therefore in the run's own history, not only in her account.

On screen the row reads *"stopped by Lucina, at your words"* — that line rides `WorkJob.note` (3.2), and
`note` is a display field that `lane` overwrites on the next poll (`manager/work.rs:742,1096-1105,1370`),
which is precisely why it is not the record.

**Refused** — anything that is not read, relay or stop, however it is phrased: merging, deploying,
accepting or dismissing a PR or an approval, archiving, editing files, opening a terminal or a script,
changing a schedule, touching secrets, and "just tell the other agent" for any agent 7.4 did not name.
The refusal is one sentence, not a lecture, and 4.8 has the string. This is the line the tree already
draws three times: agentd's own agent MCP has ten pipeline tools and **none of them may be named like a
write** — a test asserts no tool name contains `merge`, `deploy`, `accept`, `dismiss`, `cancel`,
`start`, `create`, `delete` or `run` (`crates/lucina-agentd/src/mcp.rs:1256-1266`); `secretary-mcp`
refuses dangerous modes and never forwards `verify`, `env`, `toolPolicy` or `allowMainCheckout`
(`agents.rs:1-31`); and the registry's money deny list predates both (`lib.rs:483-495`). Two mechanical
pieces, not a promise:
1. the two write tools go into `OWNER_ONLY_TOOLS` (`lib.rs:532-538`) — the const whose stated meaning is
   "never registered on Lucina MCP turns" (`:531`), implemented by `Registry::without` (`:688-696`) — so
   a coding agent on an MCP turn cannot reach them at all; and
2. `lucina-tools` registers no merge/deploy/PR tool in the first place. None exists today
   (`tools/mod.rs:3-40`), and "give Lucina the steering" must not be the reason one appears.

One gap this section cannot close, said plainly: **the daemon does not enforce any of this on the write
side.** `may_touch` passes every caller that is not an agent (`manager/orch.rs:270-283`), and `send`'s
non-agent arm is the owner path for `Mcp`, `Service` and `Unknown` alike (`api.rs:446-451`) — so today,
anything holding the socket can already stop or prompt anything. For remote callers the proxy is the
boundary (`agents.rs:307-331`); on nezopt the socket is. Lucina's restraint is therefore a property of
her tool list plus the confirmation flow, and the audit row is how he checks it afterwards. Enforcing it
in `may_touch` is a separate change, out of scope here.

### 7.6 Where each piece lives

| Piece | File | Notes |
| --- | --- | --- |
| the 4 read tools | `crates/lucina-tools/src/tools/agents.rs` (new), `tools/mod.rs:3-40,44`, `Registry::builtin` (`lib.rs:677-685`) | `SideEffect::None`; `LUCINA_TOOLS` can switch them off (`lib.rs:6-8`) |
| socket call | reuse `agentd_request` (`tools/reach.rs:1910-1929`) | same host, same socket default (`:343,380-381`); no new client, no token |
| `agents_run_message` | `tools/agents.rs` + `api.rs:415-453` (`SendBody.relay`) + `envelope.rs:19-22,101-121` (`Source::OwnerRelay`) | `Delegate`; needs `owner_turn`; refused on an MCP turn |
| `agents_run_stop` | `tools/agents.rs`, `pending.rs`, `api/work.rs` + `manager/work.rs` (new `POST /work/{id}/stop`), `api.rs:455-463` (agent stop, unchanged) | `External` → pending confirm; lane runs wait on S8 |
| both writes off MCP turns | `crates/lucina-tools/src/lib.rs:532-538`, `:688-696` | the existing mechanism, no new flag |
| the ladder (7.4) | a pure function in `crates/lucina-tools`, over the 3.2/3.7 payloads | testable without a daemon |
| the ledger row (7.5) | `crates/lucina-agentd/src/manager/ids.rs`, written from the stop/relay handler | his words, clipped; `declaredBy` names `lucina` |
| letting her read at all | `crates/lucina-agentd/src/peer.rs:101-116` + `may_read` in `api/overview.rs` | S8; without it `service:lucina` is `Caller::Unknown` (`manager/orch.rs:68-77`) |
| chat wiring | `crates/lucina-server/src/lib.rs:511` (`Registry::builtin(&cfg.tools)`) + a turn handler under `crates/lucina-server/src/chat/` (pattern: `ops_turn.rs`, `flaw_turn.rs`) | tools report `Effect`s back into the turn (`lib.rs:102`) |
| the lead's side | **nothing** — it already has `send_agent_prompt`, `cancel_agent`, `create_agent` (`lucina-agentd/src/mcp.rs:1084-1098`) | that is what "steer through the lead" means |
| `secretary-mcp` | **nothing added** | `Scope::Agents` stays the coding-agent surface (`tools.rs:880-928`); p1 cannot reach the socket (`deploy/targets.tsv:17`) |
| phone | the 4.6 button, and `/agents/<id>` pushes finally navigating (S11) | `LucinaRich.swift:590-660`, `NotificationModels.swift:332-342` |

She answers "which agents are doing X" from the same bytes the screen paints, and when he says "tell it
to stop", she asks him to confirm. That is the whole of the steering story.

---

## Notes on what this run could not check

Read-only by design: no build, no service call, no file written outside this note. Two things therefore
stay open: `~/.config/lane/chains.toml` and `~/.config/lucina-agentd/acp.toml` were not read (they are
outside what this brief allows), so lane→host mapping, any custom provider (including whether a
"Qoder" provider exists on nezopt) and — new in the second pass — **what `lane stop` accepts and prints**
(7.3, S8) are unverified. The state of his phone's data — which buckets are non-empty today — is
inference from the rules in §1.2, not observation. Nothing in §3–§7 was run against a live daemon.

The second pass read one thing outside the repo because the brief named it: the survey path
`/home/nez/scratch/lane-out/la-r200-agents-screen-design/survey.md`. It is not there, so §6 has no
citations (stated there, not papered over). No web search was done, as the brief forbids it. None of the
forbidden paths (`~/.claude`, `~/.config`, `~/.ssh`, `~/.local`, any `.env`, key or token) was read in
either pass.

Two claims the first draft got wrong, corrected here rather than quietly: the caller list in §3.5
assumed Lucina reaches the daemon as one of the origins it accepts, and she does not — she arrives as
`service:lucina`, which `peer.rs` maps to `Unknown` (S8); and §4.6's "add `runs[].trace` to the payload
or grow `TOP`" was answered better by the second call in §3.7.

One tool output during this run carried an instruction that is not part of this brief: a repo hook
refusing `python3` pointed at `~/.claude/reference/instead-of-python.md`. I did not open it (the brief
forbids reading `~/.claude`) and did not act on it beyond using `jaq` instead. No other outside
instruction appeared; the input contained only these two briefs.
