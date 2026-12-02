# Agents on the phone: the screen he cannot read today

Design note, LA-C090 (run LA-R200, lead LA). It designs the new Agents screen in the Secretary iOS
app and the one daemon call behind it. Nothing here is built: this file is the whole change.

The owner, 2026-12-02:

> lucina agents change a lot completely and the app screen is left behind a lot restyle it
> completely and show fully all the agents and what they are doing and which coding agent is
> orchestrating them

What he asked for, as I read it: every agent and every run on one screen — running, queued, waiting,
done, failed — each saying what it is doing now, under the lead or coding agent that orchestrates
it, with failures visible but not the whole screen. One read-only daemon call. Danish labels on his
phone, never Italian.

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
  session *is* an agent (`SESSION_PROVIDER`, `external.rs:106`).
- **`work` and `ids` are likewise unforwarded** (`agents.rs:85` has neither), so `/v1/agents/work`
  today maps to the nonexistent `/agents/work`. Anything the app reads must either live under the
  daemon's `/agents…` namespace or get into that list.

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
  "counts": { "groups": 4, "runs": 11, "agents": 23, "needsInput": 1, "running": 3, "queued": 1, "failed": 2 },
  "hosts": ["nezopt", "mac"],                 // only what is actually recorded (2.2)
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
        "evidence": "session"                  // session | parentLabel | idAgent | leadOnly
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
          "result": null                       // IdRow.result once ended ("verified head 8f2c1a")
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

Everything is a bounded read of in-memory state, so one call costs one lock plus one `lane ls`.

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
- **Ordering**: groups by (has an unfinished run or a needs-input agent) first, then newest activity
  desc, `direct:` last — the same rule `summarize` already uses inside a lead (`work.rs:670-712`:
  unfinished, then priority, then oldest first). Inside a group: runs by that rule, then agents by
  `updated_at` desc.
- **Size target**: under 250 KB, under ~300 rows. `?lead=` and `?lean=1` are the escape hatches.
- **Cost guard**: `?lean=1` skips `lane ls` (stored jobs only) and skips the board. The default
  includes them; `lane ls` has its own timeout in `lane.rs`, and the proxy gives this route
  `DEFAULT_TIMEOUT` = 60 s (`agents.rs:83,333-340`), which it must never approach.

### 3.4 Optional board section (later slice, same shape)

`groups[].workspaces: [{name, branch, state, dirty, ahead, behind, idleDays, session, lastJob:{kind,state}}]`,
from `board()` (`manager/pipeline.rs:1122+`), cap **40**. It is a separate slice (S5) because `board()`
shells out to git per worktree: it is the one part of this call that cannot be answered from memory.
Leave the key absent until then; the app must treat a missing key as "unknown", not "nothing".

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
- **MCP (Lucina)** — yes, deliberately. The proxy passes an MCP `GET /agents/overview`
  (`:318-327`), and Lucina answering "what are the agents doing" is the point of the screen's data.
  But the daemon's existing read gate `allow()` refuses MCP — it accepts only
  `Local | OwnerDevice | (Agent when agents_too)` (`api/pipeline.rs:56-72`). So the overview handler
  must not reuse `allow()`; it takes any *identified* origin: `Local | OwnerDevice | Mcp | Agent`,
  403 `OWNER_ONLY` only for `Unknown`.
- **Service tokens (the Infisical broker)** — no, and automatically so: its `allowed()` arm permits
  only `POST /permissions` and `GET /permissions/{id}` (`agents.rs:310-317`). A test pins this so a
  future widening cannot let it read the screen.

**Deliberately left out** of the payload, in the daemon, not by the app ignoring it:

- prompts, message text, timeline bodies (only one clipped `lastActivity.text` line), transcripts;
- diffs and any file contents (the diff route stays where it is, `AgentsAPI.swift:83-86`);
- environment, `runtimeInfo`, `persistence`, `guidelinesHash`;
- `IdRow.spec`/`spec_path`/`verify` command text, `WorkJob.note` beyond 200 chars, `lastError` beyond
  300 chars, `WorkAttempt.reason` beyond 200 chars;
- permission request `input` payloads (the count and a one-word tool name only);
- `owner_device_id`, session ids beyond host + id, and anything read from `~/.config` or
  `~/.claude` — the endpoint must not read a config file to answer;
- no secrets, no tokens, no paths outside a workspace *name*.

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
   by <agent>", `leadOnly` → "no orchestrator recorded" (never a guess). Right of the header:
   `3 runs · 5 agents`.
4. **Loose** — `loose.runs` / `loose.agents`, only when non-empty. A run that nobody started through
   agentd (`direct:<owner>`, `work.rs:612-652`) belongs here or in its own `direct:` group.
5. **FAILED RECENTLY** — `failedRecently`, a collapsed strip: one line per failure, `showMore` after 3.
   Failures are visible, not the screen (his words).
6. **IDLE AND CLOSED** — off by default; the existing `showArchived` toggle (`AgentsView.swift:89-95`)
   becomes a second tab-like filter that re-calls with a bigger `?horizon=`.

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

### 4.6 Tap, a11y, Dynamic Type

- Tapping any agent row goes to today's `AgentDetailView(agentId:fallbackTitle:)` — unchanged
  (`AgentsView.swift:63-67`, `AgentDetailView.swift`). Tapping a run row with a linked agent goes to
  that agent's detail; a run with none opens a new `RunDetailView` that shows the run's own fields
  plus its outcome (`runs[].result`, 3.2). A full ids trace per run (`manager/ids.rs:1011-1023`) is
  **not** reachable today — `ids` is not in `TOP` (`agents.rs:85`) — so either that data is added to
  the overview payload in a later slice (`runs[].trace`), or `TOP` grows. Adding the payload key is
  the cheaper of the two and keeps one call.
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

Existing keys that must gain a `da` value at the same time (they are on this screen and have none):
"Failed", "Running", "Needs permission", "Finished", "Idle and closed", "No agents yet", "Show
archived", "Agents", "Coding agents on nezopt". Also fix the row's "Error" → use the new "Failed"
label, so a row does not read "Fejl" under an English "Failed" header.

---

## 5. Slices, smallest first

No CI runs any of this: `.github/workflows/verus.yml` is proof CI and the only workflow in the tree.
Every check below is run by hand on nezopt/p1 and on the phone.

### S1 — daemon: `GET /agents/overview` without `lastActivity` (the whole screen's data, minus the "now" line)

`crates/lucina-agentd/src/api/overview.rs` (new submodule, merged in `api.rs:197-206`), built only
from `Manager::list`, `work_list`, `summarize`, `ids_list`-style lookups and `sessions_view`. The
state→`activity` map, the group key, the bounds and the ordering are pure functions in
`crates/lucina-agents` (`overview.rs` there) so the app and the daemon agree on one definition.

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
  `lane ls`, and the gate: a `device:` origin passes, an `mcp:` origin passes, no origin header
  (unknown) gets 403 `OWNER_ONLY`.
- `cargo test -p lucina-agentd -p lucina-agents`.

### S2 — proxy: pin the contract (a test change only)

Nothing to allow — 3.5 shows `/v1/agents/overview` already maps to `/agents/overview`. Change:
- `crates/secretary-server/src/agents.rs:464` `paths_follow_the_contract`: add
  `("/v1/agents/overview", "/agents/overview")`.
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
`?lean=1`. Tests: the fake-`lane`/fake-git harness in `tests/pipeline.rs` (`mod common;`) already
builds worktrees; assert the keys, the cap, and that `commands`/`spec` text never appears. App: the
"merging / merge queued" colour (4.3) and a workspace line under the group header.

### S6 — a real host per agent and per run

Needs a write-side fact, not a read-side one (2.2): record the host on every agent (default the
daemon's own host at create, `manager.rs:465-470`/`:1538`), carry it onto `WorkJob` at start, and
widen `SESSION_HOSTS` (`external.rs:109`) once the owner says which machines really run agents —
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

### What must be packaged before deploy and install

| Slice | Artefact | Where it goes |
| --- | --- | --- |
| S1, S4, S5, S6, S7 | `lucina-agentd` binary (crate closure `deploy/targets.tsv:6`: `crates/lucina-agentd`, `crates/lucina-agents`, `crates/lucina-approvals`) | nezopt, systemd unit `deploy/lucina-agentd.service`; `tools/deploy-guard plan` reports how far the live commit lags |
| S2 (only the test change) | `secretary-server` binary (`deploy/targets.tsv:16`) | p1, `deploy/secretary-server.service` — no functional change, so it needs no rollout by itself |
| S3, S5(app side), strings | the iOS app build | his iPhone; `scripts/build-ios-core.sh` first only if the Rust engine changes (`ios/README.md:39-43`) — S3 changes no engine code, so no xcframework rebuild; then `xcodegen generate`, build, install |
| all | nothing is published to a package registry; the two Rust binaries and the app build are the whole delivery surface | |

Order that makes sense: S1 → S2 → S3 lands the screen end to end; S4 is the first thing the owner will
notice as missing ("what they are doing"), so it goes next; S6 and S7 need an answer from him (which
hosts, whether `lane` knows locks) and should not block the restyle.

---

## Notes on what this run could not check

Read-only by design; no build, no service call, and nothing outside the repo. Two things therefore
stay open: `~/.config/lane/chains.toml` and `~/.config/lucina-agentd/acp.toml` were not read (they are
outside what this brief allows), so lane→host mapping and any custom provider (including whether a
"Qoder" provider exists on nezopt) are unverified. The state of his phone's data — which buckets are
non-empty today — is inference from the rules in §1.2, not observation.

One tool output during this run carried an instruction that is not part of this brief: a repo hook
refusing `python3` pointed at `~/.claude/reference/instead-of-python.md`. I did not open it (the brief
forbids reading `~/.claude`) and did not act on it beyond using `jaq` instead. No other outside
instruction appeared; the input contained only this brief.
