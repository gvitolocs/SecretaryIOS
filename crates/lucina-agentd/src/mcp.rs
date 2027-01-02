//! `lagent mcp`: the agents' own MCP server (Paseo's agent-scoped `paseo` MCP tools),
//! over stdio. agentd attaches it to every agent it starts whose provider takes MCP
//! servers ([`attach`]), so an agent can start subagents, message them, give itself
//! heartbeats and search past runs.
//!
//! It is a thin client of the daemon socket: the daemon knows which agent is calling
//! from the process tree ([`crate::peer::calling_agent`] through the provider's
//! launch environment), so nothing here is trusted. The depth limit, supervision,
//! "only your own subagents" and schedule ownership are all enforced by the daemon,
//! which is why agentd preapproves these tools ([`is_own_tool`]).

use std::path::{Path, PathBuf};

use lucina_agents::curator::{curate_activity, CurateOptions};
use lucina_agents::projection::project_rows;
use lucina_agents::{TimelineItem, TimelineRow};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::client::{Client, ClientError};

/// The server name agents see (`mcp__lucina-agents__<tool>`).
pub const SERVER: &str = "lucina-agents";
/// `LUCINA_AGENTD_MCP=0` stops attaching it.
pub const ENV: &str = "LUCINA_AGENTD_MCP";
/// `LUCINA_AGENTD_MCP_PIPELINE=1` adds the read-only pipeline tools (LA-C086). Anything else —
/// unset, `0`, `false` — keeps them off: they stay off until the scope layer that gates them for
/// a caller that is not the owner's own agent lands.
pub const ENV_PIPELINE: &str = "LUCINA_AGENTD_MCP_PIPELINE";
const PROTOCOL: &str = "2025-06-18";
const MAX_WAIT_SECS: u64 = 50;
const MAX_TEXT: usize = 12_000;
/// The last log lines [`job_log`] answers with, however many were asked for.
const MAX_LOG_LINES: usize = 200;
/// The largest listing any of the pipeline tools answers with.
const MAX_LIMIT: u64 = 100;
/// The jobs a `repo` filter is applied to: the page the daemon itself answers with at most.
const JOB_PAGE: u64 = 500;
/// The longest a filter may be. They never reach a URL as they come, but a megabyte of them
/// reaching a renderer is worth refusing too.
const MAX_FILTER: usize = 300;
/// The initialize line, before the trunk's guidelines ([`instructions_at`]).
const INSTRUCTIONS: &str = "Lucina Agents: start and steer subagents, give yourself heartbeats, and search past agent runs. Only the owner answers permission requests.";

/// Whether the read-only pipeline tools are on.
pub fn pipeline_on() -> bool {
    pipeline_on_from(std::env::var(ENV_PIPELINE).ok().as_deref())
}

/// The switch as one value: only `1` is on.
fn pipeline_on_from(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Whether a permission request is for one of these tools (preapproved).
pub fn is_own_tool(name: &str) -> bool {
    name.strip_prefix("mcp__")
        .and_then(|r| r.strip_prefix(SERVER))
        .is_some_and(|t| t.starts_with("__") && t.len() > 2)
}

/// `lagent` next to the running daemon binary, when attaching is on.
pub fn lagent_path() -> Option<PathBuf> {
    if std::env::var(ENV).is_ok_and(|v| v == "0" || v == "false") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let p = exe.parent()?.join("lagent");
    p.is_file().then_some(p)
}

/// The daemon socket the server talks to. Without one (no socket variable, runtime directory
/// or home) the server is not offered: an agent gets no server rather than a guessed socket.
fn socket() -> Option<String> {
    match crate::config::default_socket() {
        Ok(p) => Some(p.display().to_string()),
        Err(e) => {
            tracing::warn!("the lucina-agents MCP server is not offered: {e}");
            None
        }
    }
}

/// The server as a Claude `mcpServers` entry.
pub fn attach() -> Option<Value> {
    let p = lagent_path()?;
    socket()?;
    Some(attach_with(&p))
}

/// The server entry for a given `lagent` path.
pub fn attach_with(lagent: &Path) -> Value {
    // No socket: no variable, and `lagent mcp` refuses on its own with the reason.
    let env = match socket() {
        Some(s) => json!({crate::config::SOCKET_ENV: s}),
        None => json!({}),
    };
    json!({"type": "stdio", "command": lagent.display().to_string(), "args": ["mcp"], "env": env})
}

/// ACP `session/new` `mcpServers` (stdio servers, which every ACP agent supports).
pub fn acp_servers(for_agent: bool) -> Value {
    acp_servers_with(for_agent, false, false)
}

/// ACP servers for one session: agents MCP, plus browser and Lucina system tools
/// when the run opted in.
pub fn acp_servers_with(for_agent: bool, browser: bool, system: bool) -> Value {
    let Some(p) = lagent_path().filter(|_| for_agent) else {
        return json!([]);
    };
    let Some(s) = socket() else {
        return json!([]);
    };
    let mut servers = vec![json!({
        "name": SERVER,
        "command": p.display().to_string(),
        "args": ["mcp"],
        "env": [{"name": crate::config::SOCKET_ENV, "value": s}]
    })];
    if browser {
        servers.push(json!({
            "name": crate::browser_mcp::SERVER,
            "command": p.display().to_string(),
            "args": ["browser-mcp"]
        }));
    }
    if system {
        servers.push(json!({
            "name": crate::system_mcp::SERVER,
            "command": p.display().to_string(),
            "args": ["system-mcp"]
        }));
    }
    json!(servers)
}

/// The `config` override for Codex's `thread/start` and `thread/resume` (Paseo's
/// `buildCodexInnerConfig` + `applyCodexToolPolicy`): the server under
/// `mcp_servers.lucina-agents`, its tools listed and preapproved one by one
/// (`default_tools_approval_mode: "prompt"` for anything else). Codex hands an MCP
/// server only a small environment, so the agent id goes in explicitly.
pub fn codex_config(agent_id: Option<&str>) -> Option<Value> {
    let id = agent_id?;
    Some(codex_config_for(&lagent_path()?, &socket()?, id))
}

#[cfg(test)]
pub fn codex_config_for_tests(lagent: &str, socket: &str, agent_id: &str) -> Value {
    codex_config_for(Path::new(lagent), socket, agent_id)
}

fn codex_config_for(lagent: &Path, socket: &str, agent_id: &str) -> Value {
    let names: Vec<String> = tools()
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    let approvals: serde_json::Map<String, Value> = names
        .iter()
        .map(|n| (n.clone(), json!({"approval_mode": "approve"})))
        .collect();
    json!({"mcp_servers": {SERVER: {
        "command": lagent.display().to_string(),
        "args": ["mcp"],
        "env": {crate::config::SOCKET_ENV: socket, "LUCINA_AGENT_ID": agent_id},
        "enabled_tools": names,
        "default_tools_approval_mode": "prompt",
        "tools": approvals,
    }}})
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"name": name, "description": description, "inputSchema": {"type": "object", "properties": properties, "required": required, "additionalProperties": false}})
}

fn s(desc: &str) -> Value {
    json!({"type": "string", "description": desc})
}

fn tools() -> Vec<Value> {
    tools_with(pipeline_on())
}

/// The tool list with or without the read-only pipeline tools.
fn tools_with(pipeline: bool) -> Vec<Value> {
    let mut list = agent_tools();
    if pipeline {
        list.extend(pipeline_tools());
    }
    list
}

fn agent_tools() -> Vec<Value> {
    let id = s("Agent id (or a unique prefix)");
    vec![
        tool(
            "create_agent",
            "Start a subagent in your workspace with a task. You get one message with its answer when it finishes (notifyOnFinish, default true). Subagents can't start further agents.",
            json!({"provider": s("provider or provider/model, e.g. claude or claude/claude-sonnet-5-5"), "initialPrompt": s("The task"),
                   "title": s("Short title (60 chars)"), "mode": s("Permission mode id (one that keeps permission prompts)"),
                   "cwd": s("Directory (default: your workspace)"), "notifyOnFinish": {"type": "boolean"}}),
            &["provider", "initialPrompt"],
        ),
        tool(
            "send_agent_prompt",
            "Send a message to your subagent, your parent or a peer chat the owner linked you to. It is delivered after 2 quiet seconds; with notifyOnFinish you hear when the subagent's run ends.",
            json!({"agentId": id, "prompt": s("The message"), "notifyOnFinish": {"type": "boolean"}}),
            &["agentId", "prompt"],
        ),
        tool(
            "list_peers",
            "The chats the owner linked yours to: you may message each one with send_agent_prompt and read its activity with get_agent_activity.",
            json!({}),
            &[],
        ),
        tool(
            "list_agents",
            "List agents (yours are marked as subagents).",
            json!({}),
            &[],
        ),
        tool(
            "get_agent_status",
            "An agent's status, title and pending permission requests.",
            json!({"agentId": id}),
            &["agentId"],
        ),
        tool(
            "get_agent_activity",
            "An agent's recent activity as text. Its provider subagents (a Claude Task) show as one entry with what they did; pass subagentId for one's own activity.",
            json!({"agentId": id, "limit": {"type": "integer", "description": "Last N entries (default 30)"}, "subagentId": {"type": "string", "description": "A provider subagent of this agent (its Task call id)"}}),
            &["agentId"],
        ),
        tool(
            "wait_for_agent",
            "Wait until an agent is idle, errors or needs permission (at most 50 s per call).",
            json!({"agentId": id, "timeoutSeconds": {"type": "integer"}}),
            &["agentId"],
        ),
        tool(
            "cancel_agent",
            "Interrupt your subagent's run.",
            json!({"agentId": id}),
            &["agentId"],
        ),
        tool(
            "archive_agent",
            "Archive your subagent.",
            json!({"agentId": id}),
            &["agentId"],
        ),
        tool(
            "detach_agent",
            "Make your subagent independent (it keeps running; you stop hearing about it).",
            json!({"agentId": id}),
            &["agentId"],
        ),
        tool(
            "create_heartbeat",
            "A recurring prompt to yourself (cron, 5 fields). Re-creating one with the same name replaces it.",
            json!({"prompt": s("What to check each time"), "cron": s("e.g. */30 * * * *"), "timezone": s("IANA zone (default: the owner's)"),
                   "name": s("Name"), "maxRuns": {"type": "integer"}, "expiresIn": s("e.g. 2h, 3d")}),
            &["prompt", "cron"],
        ),
        tool(
            "create_schedule",
            "A recurring schedule that starts a new agent each time (your provider unless given).",
            json!({"prompt": s("The task"), "cron": s("e.g. 0 7 * * 1-5"), "timezone": s("IANA zone (default: the owner's)"), "name": s("Name"),
                   "provider": s("provider or provider/model"), "cwd": s("Directory (default: yours)"), "isolation": {"type": "string", "enum": ["local", "worktree"]},
                   "maxRuns": {"type": "integer"}, "expiresIn": s("e.g. 2h, 3d")}),
            &["prompt", "cron"],
        ),
        tool(
            "list_schedules",
            "All schedules and heartbeats (yours are marked).",
            json!({}),
            &[],
        ),
        tool(
            "delete_schedule",
            "Delete a schedule or heartbeat you created.",
            json!({"id": s("Schedule id")}),
            &["id"],
        ),
        tool(
            "delete_heartbeat",
            "Delete a heartbeat you created.",
            json!({"id": s("Schedule id")}),
            &["id"],
        ),
        tool(
            "search_agents",
            "Search agents by title, workspace, branch or what was said.",
            json!({"query": s("Words to find"), "limit": {"type": "integer"}}),
            &["query"],
        ),
        tool(
            "agents_left",
            "List worktrees and unfinished work left behind (`GET /left`).",
            json!({"lead": s("Filter by lead code (e.g. TC)"), "repo": s("Filter by repository name"), "session": s("Filter by session id"), "all": {"type": "boolean", "description": "Include clean merged rows"}}),
            &[],
        ),
        tool(
            "agent_resume",
            "Resume one or more cut-off or stopped agents (`POST /agents/resume`).",
            json!({"targets": {"type": "array", "items": {"type": "string"}, "description": "Agent ids, run ids, or workspaces"},
                   "lead": s("Filter by lead code"), "allCutOff": {"type": "boolean"},
                   "provider": s("Override provider"), "model": s("Override model"),
                   "dryRun": {"type": "boolean"}, "again": {"type": "boolean"}}),
            &[],
        ),
        tool(
            "agents_archive",
            "Archive one or more agents in one pass (`POST /agents/archive`). With a filter, running agents and worktrees with uncommitted files or commits on no other branch are skipped unless named by id with force.",
            json!({"targets": {"type": "array", "items": {"type": "string"}, "description": "Agent ids, run ids, or workspaces"},
                   "lead": s("Filter by lead code"), "repo": s("Filter by repository name"),
                   "ended": {"type": "boolean", "description": "Only ended agents (done, error, or stopped)"},
                   "olderThan": s("Only agents older than this duration (e.g. 2d, 12h, 30m)"),
                   "dryRun": {"type": "boolean"}, "force": {"type": "boolean"}}),
            &[],
        ),
        tool(
            "agents_unarchive",
            "Unarchive one or more agents in one pass (`POST /agents/unarchive`), restoring their chat and position in the list. Warns if a worktree is gone and names the branch if it still exists.",
            json!({"targets": {"type": "array", "items": {"type": "string"}, "description": "Agent ids, run ids, or workspaces"},
                   "lead": s("Filter by lead code"), "repo": s("Filter by repository name"),
                   "ended": {"type": "boolean"}, "olderThan": s("Only agents older than this duration (e.g. 2d, 12h, 30m)"),
                   "dryRun": {"type": "boolean"}}),
            &[],
        ),
    ]
}

/// The read-only pipeline tools (LA-C086): what another lead's own agent can read of the
/// pipeline through the daemon, with no LLM in the loop. Every one of them is a single `GET` on
/// a route the daemon already serves — see [`pipeline_call`]. Nothing here writes, merges,
/// deploys, accepts or touches a token: that is a later change with a scope layer in front of it.
fn pipeline_tools() -> Vec<Value> {
    let job = s("Pipeline job id: job_ and 12 hex characters");
    let ledger = s(
        "Ledger id: LA-R001, LA-C086, LA-V003, a finding (HOST-11), or a lead or area code (LA)",
    );
    let limit = json!({"type": "integer", "description": format!("How many (1..={MAX_LIMIT}, default 30)")});
    let state = s("One state of that kind, e.g. open or merged for a change");
    vec![
        tool(
            "pipeline_board",
            "READ-ONLY: the pipeline board as `lagent board` reads it — workspaces, unmanaged worktrees, the merge queue, recent jobs, leases, deploys. One GET, nothing else.",
            json!({}),
            &[],
        ),
        tool(
            "job_list",
            "READ-ONLY: recent merge and deploy jobs, newest first. `repo` is a name or a path part; the daemon has no repo filter, so it is applied here to the last 500 jobs.",
            json!({"repo": s("Repo name or path part"), "limit": limit}),
            &[],
        ),
        tool(
            "job_show",
            "READ-ONLY: one pipeline job as the daemon keeps it: kind, state, spec, outcome.",
            json!({"id": job}),
            &["id"],
        ),
        tool(
            "job_log",
            "READ-ONLY: the last lines of a job's log (default 200, 200 at most; the newest lines are what the cap keeps).",
            json!({"id": job, "lines": {"type": "integer", "description": "Last N lines (1..=200, default 200)"}}),
            &["id"],
        ),
        tool(
            "task_list",
            "READ-ONLY: the registered pipeline tasks — workspace, branch, owner, session.",
            json!({}),
            &[],
        ),
        tool(
            "work_list",
            "READ-ONLY: the `lane` work jobs, newest first. `state` is a work state (running, verified, ended_empty, ...); the daemon has no state filter, so it is applied here.",
            json!({"lead": s("Lead code, e.g. LA"), "state": s("One work state"), "limit": limit}),
            &[],
        ),
        tool(
            "work_show",
            "READ-ONLY: one work job: state, attempts, notes, ids.",
            json!({"id": s("Work job id, e.g. la-r023-ids-writer (lower case)")}),
            &["id"],
        ),
        tool(
            "id_list",
            "READ-ONLY: the id ledger — runs, changes, versions, findings, leads, areas.",
            json!({"lead": s("Lead code, e.g. LA"), "kind": {"type": "string", "enum": ["run", "change", "version", "finding", "lead", "area"], "description": "One of the id kinds"}, "state": state, "limit": limit}),
            &[],
        ),
        tool(
            "id_show",
            "READ-ONLY: one id: its current view and every row it ever had.",
            json!({"id": ledger}),
            &["id"],
        ),
        tool(
            "id_trace",
            "READ-ONLY: the chain an id belongs to: its runs, changes, versions and commits.",
            json!({"id": ledger}),
            &["id"],
        ),
    ]
}

fn duration_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: u64 = n.parse().ok()?;
    let mult = match unit.trim() {
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    Some(n * mult)
}

fn seg(v: &Value, k: &str) -> Result<String, String> {
    let s = v[k]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(format!("`{k}` is required"))?;
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Ok(s.to_string())
    } else {
        Err(format!("`{k}` is not an id"))
    }
}

fn clip(s: String) -> String {
    if s.chars().count() <= MAX_TEXT {
        return s;
    }
    s.chars().take(MAX_TEXT).collect::<String>() + "\n[truncated]"
}

fn err_text(e: ClientError) -> String {
    match e {
        ClientError::Api { code, message, .. } => format!("{code}: {message}"),
        other => other.to_string(),
    }
}

/// A peer chat the owner linked this one to.
fn peer_line(p: &Value) -> String {
    format!(
        "- {} · {} · {} · {} · {}",
        p["id"].as_str().unwrap_or(""),
        p["status"].as_str().unwrap_or(""),
        p["provider"].as_str().unwrap_or(""),
        p["model"].as_str().unwrap_or("-"),
        p["title"].as_str().unwrap_or("")
    )
}

fn agent_line(a: &Value, me: Option<&str>) -> String {
    let child = me.is_some_and(|m| a["labels"]["lucina.parent-agent-id"].as_str() == Some(m));
    let peer = me.is_some_and(|m| {
        a["labels"]["lucina.peers"]
            .as_str()
            .unwrap_or_default()
            .split(',')
            .any(|id| id.trim() == m)
    });
    format!(
        "- {} · {} · {} · {}{}{}",
        a["id"].as_str().unwrap_or(""),
        a["status"].as_str().unwrap_or(""),
        a["provider"].as_str().unwrap_or(""),
        a["title"].as_str().unwrap_or(""),
        if child { " (your subagent)" } else { "" },
        if peer { " [peer]" } else { "" }
    )
}

/// A listing size: `1..=100`, never more. Absent is `dflt`.
fn limit(a: &Value, k: &str, dflt: u64) -> Result<usize, String> {
    if a[k].is_null() {
        return Ok(dflt as usize);
    }
    let n = a[k]
        .as_u64()
        .ok_or(format!("`{k}` is not a whole number"))?;
    if !(1..=MAX_LIMIT).contains(&n) {
        return Err(format!("`{k}` is 1..={MAX_LIMIT}"));
    }
    Ok(n as usize)
}

/// A count that is capped rather than refused, so a too-large ask still gets the most there is.
fn count(a: &Value, k: &str, max: u64) -> Result<usize, String> {
    if a[k].is_null() {
        return Ok(max as usize);
    }
    let n = a[k]
        .as_u64()
        .ok_or(format!("`{k}` is not a whole number"))?;
    Ok(n.clamp(1, max) as usize)
}

/// An optional text filter that stays in this process (`repo`): blank is absent, a control
/// character is refused.
fn filter(a: &Value, k: &str) -> Result<Option<String>, String> {
    let Some(s) = raw(a, k)? else {
        return Ok(None);
    };
    if s.chars().any(|c| c.is_control()) {
        return Err(format!("`{k}` holds control characters"));
    }
    Ok(Some(s))
}

/// An optional filter that goes into a query: id characters only ([`seg`]'s shape). Absent or
/// blank is no filter.
fn slug(a: &Value, k: &str) -> Result<Option<String>, String> {
    match raw(a, k)? {
        None => Ok(None),
        Some(s)
            if s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') =>
        {
            Ok(Some(s))
        }
        Some(_) => Err(format!("`{k}` is not an id")),
    }
}

/// An optional string argument, trimmed, over [`MAX_FILTER`] refused.
fn raw(a: &Value, k: &str) -> Result<Option<String>, String> {
    if a[k].is_null() {
        return Ok(None);
    }
    let s = a[k].as_str().ok_or(format!("`{k}` is not text"))?.trim();
    if s.is_empty() {
        return Ok(None);
    }
    if s.chars().count() > MAX_FILTER {
        return Err(format!("`{k}` is over {MAX_FILTER} characters"));
    }
    Ok(Some(s.to_string()))
}

/// A pipeline job id: `job_` and 12 lower-case hex characters, as `pipeline::new_id("job")` makes
/// them. The daemon looks a job up by this exact id, and its log directory is named by it.
fn job_id(a: &Value) -> Result<String, String> {
    let bad = || "`id` is not a pipeline job id (job_ and 12 hex characters)".to_string();
    let s = seg(a, "id").map_err(|_| bad())?;
    let hex = s.strip_prefix("job_").ok_or_else(bad)?;
    if hex.len() == 12 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(s)
    } else {
        Err(bad())
    }
}

/// A work job id: lower-case letters, digits and `-` — what `lane_run_id` makes and what
/// `manager::work::scope_unit` accepts for the job it runs.
fn work_id(a: &Value) -> Result<String, String> {
    let bad = || "`id` is not a work job id (lower-case letters, digits and - only)".to_string();
    let s = raw(a, "id").map_err(|_| bad())?.ok_or_else(bad)?;
    if s.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        Ok(s)
    } else {
        Err(bad())
    }
}

/// A ledger id: one of the forms `lucina_agents::ids` issues, or a bare lead or area code (those
/// are rows of the ledger too).
fn ledger_id(a: &Value) -> Result<String, String> {
    let bad = || {
        "`id` is not a ledger id (LA-R001, LA-C086, LA-V003, HOST-11, or a lead or area code)"
            .to_string()
    };
    let s = seg(a, "id").map_err(|_| bad())?;
    if lucina_agents::ids::parse_id(&s).is_some()
        || lucina_agents::ids::valid_lead(&s)
        || lucina_agents::ids::valid_area(&s)
    {
        Ok(s)
    } else {
        Err(bad())
    }
}

/// A `lead` filter, when it is given: the daemon's own shape for one.
fn lead_filter(a: &Value) -> Result<Option<String>, String> {
    let lead = slug(a, "lead")?;
    if lead
        .as_deref()
        .is_some_and(|l| !lucina_agents::ids::valid_lead(l))
    {
        return Err("`lead` is a two-letter lead code".to_string());
    }
    Ok(lead)
}

/// A work state, when one is given: a state of `lucina_agents::work::WorkState`.
fn work_state(a: &Value) -> Result<Option<String>, String> {
    let Some(state) = slug(a, "state")? else {
        return Ok(None);
    };
    serde_json::from_value::<lucina_agents::work::WorkState>(Value::String(state.clone()))
        .map_err(|_| {
            "`state` is not a work state (e.g. queued, running, verified, ended_empty)".to_string()
        })?;
    Ok(Some(state))
}

/// An id kind, when one is given.
fn id_kind(a: &Value) -> Result<Option<String>, String> {
    let Some(kind) = slug(a, "kind")? else {
        return Ok(None);
    };
    lucina_agents::ids::Kind::parse(&kind)
        .ok_or("`kind` is not an id kind (run, change, version, finding, lead, area)")?;
    Ok(Some(kind))
}

fn rows(v: &Value, key: &str) -> Vec<Value> {
    v[key].as_array().cloned().unwrap_or_default()
}

/// One record as the daemon has it: the answer is the JSON, capped like every other one.
fn json_text(v: &Value) -> String {
    clip(serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()))
}

/// The newest `n` of `lines`, at most `budget` characters in all: what the cap costs is always an
/// oldest line, so an answer about a log ends where the log does. Says how many lines it hid.
fn last_lines<'a>(lines: &[&'a str], n: usize, budget: usize) -> (Vec<&'a str>, usize) {
    let mut kept: Vec<&str> = Vec::new();
    let mut chars = 0usize;
    for l in lines.iter().rev() {
        let len = l.chars().count() + 1;
        if kept.len() >= n || chars + len > budget {
            break;
        }
        chars += len;
        kept.push(l);
    }
    kept.reverse();
    let hidden = lines.len() - kept.len();
    (kept, hidden)
}

/// Whether a job belongs to `want`: its repo as a path, as a name, or with the name in it.
fn repo_is(j: &Value, want: &str) -> bool {
    let hit = |s: &str| {
        !s.is_empty() && (s == want || s.rsplit('/').next() == Some(want) || s.contains(want))
    };
    hit(j["repo"].as_str().unwrap_or("")) || hit(j["spec"]["repo"].as_str().unwrap_or(""))
}

fn text(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

fn job_row(j: &Value) -> String {
    let what = match j["kind"].as_str() {
        Some("merge") => format!("merge {}", text(j, "branch")),
        Some("deploy") => format!("deploy {}", text(j, "runtime")),
        Some(other) => other.to_string(),
        None => "-".into(),
    };
    let result = match &j["outcome"]["code"] {
        Value::Number(n) => n.to_string(),
        _ => "-".into(),
    };
    let repo = text(j, "repo");
    let repo = repo.rsplit('/').next().unwrap_or("");
    format!(
        "- {} · {} · {} · {} · {} · {}",
        text(j, "jobId"),
        what,
        text(j, "state"),
        result,
        repo,
        text(j, "createdAt")
    )
}

fn task_row(t: &Value) -> String {
    format!(
        "- {} · {} · {} → {} · {} · {}",
        text(t, "workspaceId"),
        text(t, "title"),
        text(t, "branch"),
        text(t, "trunk"),
        text(t, "repo"),
        text(t, "owner")
    )
}

fn work_row(w: &Value) -> String {
    format!(
        "- {} · {} · {} · {} · {}",
        text(w, "id"),
        text(w, "lead"),
        text(w, "state"),
        text(w, "change"),
        text(w, "title")
    )
}

fn id_row(i: &Value) -> String {
    format!(
        "- {} · {} · {} · {} · {}",
        text(i, "id"),
        text(i, "kind"),
        text(i, "state"),
        text(i, "by"),
        text(i, "title")
    )
}

/// The read-only pipeline tools: one `GET` each, on a route the daemon already serves, and never
/// anything else. They are only listed with `LUCINA_AGENTD_MCP_PIPELINE=1`.
async fn pipeline_call(client: &Client, name: &str, a: &Value) -> Result<String, String> {
    let e = err_text;
    match name {
        "pipeline_board" => Ok(json_text(&client.get("/pipeline/board").await.map_err(e)?)),
        "job_list" => {
            let n = limit(a, "limit", 30)?;
            let repo = filter(a, "repo")?;
            // The daemon has no repo filter: with one, its whole page is read and cut here.
            let page = if repo.is_some() { JOB_PAGE } else { n as u64 };
            let v = client
                .get(&format!("/pipeline/jobs?limit={page}"))
                .await
                .map_err(e)?;
            let jobs: Vec<Value> = rows(&v, "jobs")
                .into_iter()
                .filter(|j| repo.as_deref().is_none_or(|r| repo_is(j, r)))
                .take(n)
                .collect();
            Ok(clip(format!(
                "{} job(s):\n{}",
                jobs.len(),
                jobs.iter().map(job_row).collect::<Vec<_>>().join("\n")
            )))
        }
        "job_show" => {
            let id = job_id(a)?;
            Ok(json_text(
                &client
                    .get(&format!("/pipeline/jobs/{id}"))
                    .await
                    .map_err(e)?,
            ))
        }
        "job_log" => {
            let id = job_id(a)?;
            let n = count(a, "lines", MAX_LOG_LINES as u64)?;
            let v = client
                .get(&format!("/pipeline/jobs/{id}/log"))
                .await
                .map_err(e)?;
            let head = format!(
                "{} · {} · the last {n} line(s) of its log:\n",
                id,
                text(&v, "state")
            );
            let lines: Vec<&str> = v["text"].as_str().unwrap_or("").lines().collect();
            let (kept, hidden) = last_lines(&lines, n, MAX_TEXT - head.chars().count());
            let mut out = head + &kept.join("\n");
            if hidden > 0 {
                out.push_str(&format!("\n[{hidden} line(s) of the log are not shown]"));
            }
            Ok(clip(out))
        }
        "task_list" => {
            let v = client.get("/pipeline/tasks").await.map_err(e)?;
            let tasks = rows(&v, "tasks");
            Ok(clip(format!(
                "{} task(s):\n{}",
                tasks.len(),
                tasks.iter().map(task_row).collect::<Vec<_>>().join("\n")
            )))
        }
        "work_list" => {
            let n = limit(a, "limit", 30)?;
            let lead = lead_filter(a)?;
            let state = work_state(a)?;
            let path = match &lead {
                Some(l) => format!("/work?lead={}", urlencode(l)),
                None => "/work".to_string(),
            };
            let v = client.get(&path).await.map_err(e)?;
            let mut jobs = rows(&v, "jobs");
            if let Some(s) = &state {
                jobs.retain(|j| j["state"].as_str() == Some(s.as_str()));
            }
            jobs.truncate(n);
            let mut out = format!(
                "{} work job(s):\n{}",
                jobs.len(),
                jobs.iter().map(work_row).collect::<Vec<_>>().join("\n")
            );
            if let Some(w) = v["warning"].as_str().filter(|w| !w.is_empty()) {
                out.push_str(&format!("\nwarning: {w}"));
            }
            Ok(clip(out))
        }
        "work_show" => {
            let id = work_id(a)?;
            Ok(json_text(
                &client.get(&format!("/work/{id}")).await.map_err(e)?,
            ))
        }
        "id_list" => {
            let n = limit(a, "limit", 30)?;
            let lead = lead_filter(a)?;
            let kind = id_kind(a)?;
            let state = slug(a, "state")?;
            let mut q: Vec<String> = Vec::new();
            for (k, v) in [("lead", lead), ("kind", kind), ("state", state)] {
                if let Some(v) = v {
                    q.push(format!("{k}={}", urlencode(&v)));
                }
            }
            let path = if q.is_empty() {
                "/ids".to_string()
            } else {
                format!("/ids?{}", q.join("&"))
            };
            let v = client.get(&path).await.map_err(e)?;
            let mut ids = rows(&v, "ids");
            ids.truncate(n);
            Ok(clip(format!(
                "{} id(s):\n{}",
                ids.len(),
                ids.iter().map(id_row).collect::<Vec<_>>().join("\n")
            )))
        }
        "id_show" => {
            let id = ledger_id(a)?;
            Ok(json_text(
                &client.get(&format!("/ids/{id}")).await.map_err(e)?,
            ))
        }
        "id_trace" => {
            let id = ledger_id(a)?;
            Ok(json_text(
                &client.get(&format!("/ids/{id}/trace")).await.map_err(e)?,
            ))
        }
        other => Err(format!("unknown pipeline tool {other}")),
    }
}

async fn call(client: &Client, me: Option<&str>, name: &str, a: &Value) -> Result<String, String> {
    let e = err_text;
    match name {
        "create_agent" => {
            let mut body = json!({"provider": a["provider"], "prompt": a["initialPrompt"], "cwd": a["cwd"].as_str().unwrap_or("")});
            for (from, to) in [
                ("title", "title"),
                ("mode", "modeId"),
                ("notifyOnFinish", "notifyOnFinish"),
            ] {
                if !a[from].is_null() {
                    body[to] = a[from].clone();
                }
            }
            let v = client.post("/agents", &body).await.map_err(e)?;
            Ok(format!(
                "Started subagent {} ({}) on {}, status {}. You'll get a message when it finishes.",
                v["id"].as_str().unwrap_or(""),
                v["title"].as_str().unwrap_or(""),
                v["provider"].as_str().unwrap_or(""),
                v["status"].as_str().unwrap_or("")
            ))
        }
        "send_agent_prompt" => {
            let id = seg(a, "agentId")?;
            let mut body = json!({"prompt": a["prompt"]});
            if !a["notifyOnFinish"].is_null() {
                body["notifyOnFinish"] = a["notifyOnFinish"].clone();
            }
            let v = client
                .post(&format!("/agents/{id}/send"), &body)
                .await
                .map_err(e)?;
            Ok(format!(
                "Queued message {} for {id}; it is delivered after 2 quiet seconds.",
                v["messageId"].as_str().unwrap_or("")
            ))
        }
        "list_peers" => {
            let me = me.ok_or("this agent was given no id, so it has no peers")?;
            let v = client
                .get(&format!("/agents/{me}/peers"))
                .await
                .map_err(e)?;
            let peers = v["peers"].as_array().cloned().unwrap_or_default();
            if peers.is_empty() {
                return Ok("No peer chats are linked to this one.".into());
            }
            Ok(clip(format!(
                "{} peer chat(s):\n{}",
                peers.len(),
                peers.iter().map(peer_line).collect::<Vec<_>>().join("\n")
            )))
        }
        "list_agents" => {
            let v = client.get("/agents/items").await.map_err(e)?;
            let items = v["agents"].as_array().cloned().unwrap_or_default();
            Ok(clip(format!(
                "{} agent(s):\n{}",
                items.len(),
                items
                    .iter()
                    .map(|i| agent_line(i, me))
                    .collect::<Vec<_>>()
                    .join("\n")
            )))
        }
        "get_agent_status" => {
            let id = seg(a, "agentId")?;
            let v = client.get(&format!("/agents/{id}")).await.map_err(e)?;
            let pending = v["pendingPermissions"]
                .as_array()
                .map(|p| p.len())
                .unwrap_or(0);
            Ok(format!(
                "{}\npending permission requests: {pending} (the owner answers them)",
                agent_line(&v, me)
            ))
        }
        "get_agent_activity" => {
            let id = seg(a, "agentId")?;
            let path = match a["subagentId"].as_str().filter(|s| !s.is_empty()) {
                Some(_) => format!(
                    "/agents/{id}/provider-subagents/{}/timeline",
                    seg(a, "subagentId")?
                ),
                None => format!("/agents/{id}/timeline"),
            };
            let v = client.get(&path).await.map_err(e)?;
            let rows: Vec<TimelineRow> =
                serde_json::from_value(v["rows"].clone()).unwrap_or_default();
            let items: Vec<TimelineItem> =
                project_rows(&rows).into_iter().map(|e| e.item).collect();
            let limit = a["limit"].as_u64().unwrap_or(30) as usize;
            Ok(clip(curate_activity(
                &items,
                &CurateOptions {
                    max_items: limit,
                    ..CurateOptions::default()
                },
            )))
        }
        "wait_for_agent" => {
            let id = seg(a, "agentId")?;
            let secs = a["timeoutSeconds"]
                .as_u64()
                .unwrap_or(MAX_WAIT_SECS)
                .clamp(1, MAX_WAIT_SECS);
            let v = client
                .post(
                    &format!("/agents/{id}/wait?timeoutMs={}", secs * 1000),
                    &json!({}),
                )
                .await
                .map_err(e)?;
            let mut out = format!("status: {}", v["status"].as_str().unwrap_or(""));
            if let Some(m) = v["lastMessage"].as_str() {
                out.push_str(&format!("\nlast message:\n{m}"));
            }
            Ok(clip(out))
        }
        "cancel_agent" | "archive_agent" | "detach_agent" => {
            let id = seg(a, "agentId")?;
            let action = match name {
                "cancel_agent" => "stop",
                "archive_agent" => "archive",
                _ => "detach",
            };
            client
                .post(&format!("/agents/{id}/{action}"), &json!({}))
                .await
                .map_err(e)?;
            Ok(format!("{action}: done for {id}."))
        }
        "create_heartbeat" | "create_schedule" => {
            let mut body = json!({"prompt": a["prompt"], "cron": a["cron"]});
            for k in ["timezone", "name", "maxRuns", "cwd", "isolation"] {
                if !a[k].is_null() {
                    body[k] = a[k].clone();
                }
            }
            if let Some(x) = a["expiresIn"].as_str() {
                body["expiresInMs"] = json!(duration_ms(x).ok_or("`expiresIn` is like 2h or 3d")?);
            }
            if name == "create_heartbeat" {
                body["agentId"] = json!("self");
                body["runOnCreate"] = json!(false);
            } else {
                let mine = match me {
                    Some(m) => client.get(&format!("/agents/{m}")).await.ok(),
                    None => None,
                };
                let provider = a["provider"].as_str().map(str::to_string).or_else(|| {
                    mine.as_ref().map(|m| match m["model"].as_str() {
                        Some(model) => format!("{}/{model}", m["provider"].as_str().unwrap_or("")),
                        None => m["provider"].as_str().unwrap_or("").to_string(),
                    })
                });
                body["provider"] = json!(provider.ok_or("`provider` is required")?);
                if body["cwd"].is_null() {
                    body["cwd"] = mine
                        .as_ref()
                        .map(|m| m["cwd"].clone())
                        .unwrap_or(Value::Null);
                }
            }
            let v = client.post("/schedules", &body).await.map_err(e)?;
            Ok(format!(
                "Schedule {} is set; next run {}.",
                v["id"].as_str().unwrap_or(""),
                v["nextRunAt"].as_str().unwrap_or("-")
            ))
        }
        "list_schedules" => {
            let v = client.get("/schedules").await.map_err(e)?;
            let list = v["schedules"].as_array().cloned().unwrap_or_default();
            let mine = me.map(|m| format!("agent:{m}"));
            let lines: Vec<String> = list
                .iter()
                .map(|s| {
                    let cadence = s["cadence"]["expression"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("every {} ms", s["cadence"]["everyMs"]));
                    format!(
                        "- {} · {} · {} · next {} · {}{}",
                        s["id"].as_str().unwrap_or(""),
                        if s["target"]["type"] == "agent" {
                            "heartbeat"
                        } else {
                            "new agent"
                        },
                        cadence,
                        s["nextRunAt"].as_str().unwrap_or("-"),
                        s["name"]
                            .as_str()
                            .or_else(|| s["prompt"].as_str())
                            .unwrap_or("")
                            .chars()
                            .take(100)
                            .collect::<String>(),
                        if mine.as_deref() == s["createdBy"].as_str() {
                            " (yours)"
                        } else {
                            ""
                        }
                    )
                })
                .collect();
            Ok(clip(format!(
                "{} schedule(s):\n{}",
                list.len(),
                lines.join("\n")
            )))
        }
        "delete_schedule" | "delete_heartbeat" => {
            let id = seg(a, "id")?;
            client
                .request("DELETE", &format!("/schedules/{id}"), None)
                .await
                .map_err(e)?;
            Ok(format!("Deleted schedule {id}."))
        }
        "search_agents" => {
            let q = a["query"].as_str().unwrap_or("");
            let limit = a["limit"].as_u64().unwrap_or(10).clamp(1, 50);
            let v = client
                .get(&format!("/agents/search?q={}&limit={limit}", urlencode(q)))
                .await
                .map_err(e)?;
            let results = v["results"].as_array().cloned().unwrap_or_default();
            let mut out = format!("{} match(es):\n", results.len());
            for r in &results {
                out.push_str(&format!(
                    "- {} · {} · {}\n",
                    r["agentId"].as_str().unwrap_or(""),
                    r["status"].as_str().unwrap_or(""),
                    r["title"].as_str().unwrap_or("")
                ));
                for m in r["matches"].as_array().into_iter().flatten().take(3) {
                    out.push_str(&format!(
                        "    {}: {}\n",
                        m["field"].as_str().unwrap_or(""),
                        m["snippet"].as_str().unwrap_or("")
                    ));
                }
            }
            Ok(clip(out))
        }
        "agents_left" | "agent_resume" | "agents_archive" | "agents_unarchive" => {
            shelf_call(client, name, a).await
        }
        "pipeline_board" | "job_list" | "job_show" | "job_log" | "task_list" | "work_list"
        | "work_show" | "id_list" | "id_show" | "id_trace" => pipeline_call(client, name, a).await,
        other => Err(format!("unknown tool {other}")),
    }
}

fn shelf_err(e: ClientError) -> String {
    match e {
        ClientError::Api { status: 404, .. } => "this daemon is older than the tool".into(),
        other => err_text(other),
    }
}

async fn shelf_call(client: &Client, name: &str, a: &Value) -> Result<String, String> {
    match name {
        "agents_left" => {
            let mut q = Vec::new();
            for k in ["lead", "repo", "session"] {
                if let Some(v) = a[k].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    q.push(format!("{k}={}", urlencode(v)));
                }
            }
            if a["all"].as_bool() == Some(true) {
                q.push("all=true".into());
            }
            let path = if q.is_empty() {
                "/left".to_string()
            } else {
                format!("/left?{}", q.join("&"))
            };
            let v = client.get(&path).await.map_err(shelf_err)?;
            Ok(clip(format_left(&v)))
        }
        "agent_resume" => {
            let mut body = json!({});
            for k in [
                "targets",
                "lead",
                "allCutOff",
                "provider",
                "model",
                "dryRun",
                "again",
            ] {
                if !a[k].is_null() {
                    body[k] = a[k].clone();
                }
            }
            let v = client
                .post("/agents/resume", &body)
                .await
                .map_err(shelf_err)?;
            Ok(clip(format_resume(&v)))
        }
        "agents_archive" | "agents_unarchive" => {
            let route = if name == "agents_archive" {
                "/agents/archive"
            } else {
                "/agents/unarchive"
            };
            let mut body = json!({});
            for k in ["targets", "lead", "repo", "ended", "olderThan", "dryRun"] {
                if !a[k].is_null() {
                    body[k] = a[k].clone();
                }
            }
            if name == "agents_archive" && !a["force"].is_null() {
                body["force"] = a["force"].clone();
            }
            let v = client.post(route, &body).await.map_err(shelf_err)?;
            Ok(clip(format_shelf(&v)))
        }
        _ => Err(format!("unknown tool {name}")),
    }
}

fn format_left(v: &Value) -> String {
    let rows = v["rows"].as_array().cloned().unwrap_or_default();
    let total = v["totalCount"].as_u64().unwrap_or(rows.len() as u64);
    let merged_clean = v["mergedCleanCount"].as_u64().unwrap_or(0);
    let mut out = format!("{total} row(s)");
    if merged_clean > 0 {
        out.push_str(&format!(", {merged_clean} merged clean"));
    }
    if let Some(ms) = v["elapsedMs"].as_u64() {
        out.push_str(&format!(" ({ms} ms)"));
    }
    out.push('\n');
    for r in &rows {
        let mut parts = Vec::new();
        let label = match (r["repo"].as_str(), r["name"].as_str()) {
            (Some(repo), Some(name)) => format!("{repo}/{name}"),
            (None, Some(name)) => name.to_string(),
            (Some(repo), None) => repo.to_string(),
            (None, None) => r["path"].as_str().unwrap_or("-").to_string(),
        };
        parts.push(label);
        if let Some(b) = r["branch"].as_str() {
            parts.push(b.to_string());
        }
        if let Some(u) = r["uncommitted"].as_u64().filter(|n| *n > 0) {
            parts.push(format!("{u} uncommitted"));
        }
        if let Some(ah) = r["ahead"].as_u64().filter(|n| *n > 0) {
            parts.push(format!("+{ah}"));
        }
        if r["merged"].as_bool() == Some(true) {
            parts.push("merged".into());
        }
        if let Some(end) = r["agentEnd"].as_str() {
            parts.push(end.to_string());
        }
        if let Some(leads) = r["leads"].as_array().filter(|a| !a.is_empty()) {
            let ls: Vec<&str> = leads.iter().filter_map(Value::as_str).collect();
            if !ls.is_empty() {
                parts.push(format!("lead={}", ls.join(",")));
            }
        }
        if let Some(next) = r["next"].as_str() {
            parts.push(format!("next: {next}"));
        }
        if let Some(err) = r["gitError"].as_str() {
            parts.push(format!("gitError: {err}"));
        }
        out.push_str(&format!("- {}\n", parts.join(" · ")));
    }
    out.trim_end().to_string()
}

fn format_resume(v: &Value) -> String {
    let dry = v["dryRun"].as_bool().unwrap_or(false);
    let items = v["items"].as_array().cloned().unwrap_or_default();
    let started = v["started"].as_array().map(Vec::len).unwrap_or(0);
    let queued = v["queued"].as_array().map(Vec::len).unwrap_or(0);
    let skipped = v["skipped"].as_array().map(Vec::len).unwrap_or(0);
    let mut out = format!(
        "{}{} item(s): {started} started, {queued} queued, {skipped} skipped\n",
        if dry { "dry run · " } else { "" },
        items.len()
    );
    for it in &items {
        let mut parts = vec![
            it["label"]
                .as_str()
                .or_else(|| it["target"].as_str())
                .or_else(|| it["agentId"].as_str())
                .unwrap_or("-")
                .to_string(),
            it["status"].as_str().unwrap_or("-").to_string(),
        ];
        if let Some(nid) = it["newAgentId"].as_str() {
            parts.push(format!("-> {nid}"));
        }
        if let Some(p) = it["provider"].as_str() {
            match it["model"].as_str() {
                Some(m) => parts.push(format!("{p}/{m}")),
                None => parts.push(p.to_string()),
            }
        }
        if let Some(r) = it["reason"].as_str() {
            parts.push(r.to_string());
        }
        if let Some(e) = it["error"].as_str() {
            parts.push(format!("error: {e}"));
        }
        out.push_str(&format!("- {}\n", parts.join(" · ")));
    }
    out.trim_end().to_string()
}

fn format_shelf(v: &Value) -> String {
    let dry = v["dryRun"].as_bool().unwrap_or(false);
    let action = v["action"].as_str().unwrap_or("archive");
    let done = v["done"].as_array().cloned().unwrap_or_default();
    let skipped = v["skipped"].as_array().cloned().unwrap_or_default();
    let not_found = v["notFound"].as_array().cloned().unwrap_or_default();
    let verb = match (action, dry) {
        ("unarchive", true) => "Would unarchive",
        ("unarchive", false) => "Unarchived",
        (_, true) => "Would archive",
        (_, false) => "Archived",
    };
    let mut out = format!("{verb} {} agent(s)", done.len());
    if !skipped.is_empty() {
        out.push_str(&format!(", skipped {}", skipped.len()));
    }
    if !not_found.is_empty() {
        out.push_str(&format!(", not found {}", not_found.len()));
    }
    out.push('\n');
    for i in &done {
        out.push_str(&format!(
            "- {} · {} · {}",
            i["shortId"].as_str().unwrap_or(""),
            i["title"].as_str().unwrap_or("-"),
            i["status"].as_str().unwrap_or("")
        ));
        if let Some(w) = i["warning"].as_str() {
            out.push_str(&format!(" · Warning: {w}"));
        }
        out.push('\n');
    }
    for i in &skipped {
        out.push_str(&format!(
            "- skipped {} ({}): {}\n",
            i["shortId"].as_str().unwrap_or(""),
            i["status"].as_str().unwrap_or(""),
            i["reason"].as_str().unwrap_or("")
        ));
    }
    if !not_found.is_empty() {
        let nf: Vec<&str> = not_found.iter().filter_map(Value::as_str).collect();
        out.push_str(&format!("Not found: {}\n", nf.join(", ")));
    }
    out.trim_end().to_string()
}

/// Percent-encode a query value.
pub fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The `initialize` instructions for a server whose working directory is `cwd`: the one line,
/// then — when the trunk of the repo there carries them — the shared agent guidelines.
///
/// An agent agentd starts is handed that text in its prompt ([`crate::guidelines`]); a client that
/// talks to `lagent mcp` itself is not, so it reads them here. The same read and the same rules:
/// from the trunk, under [`crate::guidelines::CAP`], and nothing at all on any error.
async fn instructions_at(cwd: &Path) -> String {
    match crate::guidelines::load(cwd).await {
        crate::guidelines::Found::Text(text) => format!(
            "{INSTRUCTIONS}\n\nThe shared agent guidelines, read from `{}` on the trunk of the repo of this server's directory:\n{text}",
            crate::guidelines::FILE
        ),
        _ => INSTRUCTIONS.to_string(),
    }
}

/// One JSON-RPC message in, at most one out.
pub async fn handle(client: &Client, me: Option<&str>, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
            "instructions": instructions_at(&std::env::current_dir().unwrap_or_default()).await,
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = msg["params"]["arguments"].clone();
            let (text, is_error) = match call(client, me, name, &args).await {
                Ok(t) => (t, false),
                Err(t) => (t, true),
            };
            Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
        }
        _ => Err(json!({"code": -32601, "message": format!("Method not found: {method}")})),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

/// Serve stdio until EOF.
pub async fn serve(client: Client) -> std::io::Result<()> {
    let me = std::env::var("LUCINA_AGENT_ID")
        .ok()
        .filter(|s| !s.is_empty());
    let client = std::sync::Arc::new(client);
    serve_stdio(move |msg| {
        let client = client.clone();
        let me = me.clone();
        async move { handle(&client, me.as_deref(), msg).await }
    })
    .await
}

/// Serve stdio until EOF: one JSON-RPC message per line in, at most one reply out.
/// Shared by `lagent mcp` and `lagent juno-mcp` (same protocol version).
pub async fn serve_stdio<F, Fut>(handler: F) -> std::io::Result<()>
where
    F: Fn(Value) -> Fut,
    Fut: std::future::Future<Output = Option<Value>>,
{
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handler(msg).await,
            Err(e) => Some(
                json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}}),
            ),
        };
        if let Some(r) = reply {
            out.write_all(format!("{r}\n").as_bytes()).await?;
            out.flush().await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_tools_and_durations() {
        assert!(is_own_tool("mcp__lucina-agents__create_agent"));
        assert!(!is_own_tool("mcp__lucina-agents__"));
        assert!(!is_own_tool("mcp__lucina-agents-evil__create_agent"));
        assert!(!is_own_tool("mcp__lucina__note_save"));
        assert_eq!(duration_ms("2h"), Some(7_200_000));
        assert_eq!(duration_ms("3d"), Some(259_200_000));
        assert_eq!(duration_ms("x"), None);
        assert_eq!(urlencode("a b/ü"), "a%20b%2F%C3%BC");
        assert_eq!(tools().len(), 20);
    }

    #[test]
    fn codex_config_lists_and_preapproves_every_tool() {
        let c = codex_config_for(Path::new("/opt/bin/lagent"), "/run/agentd.sock", "agent-1");
        let s = &c["mcp_servers"][SERVER];
        assert_eq!(s["command"], "/opt/bin/lagent");
        assert_eq!(s["args"], json!(["mcp"]));
        assert_eq!(
            s["env"],
            json!({crate::config::SOCKET_ENV: "/run/agentd.sock", "LUCINA_AGENT_ID": "agent-1"})
        );
        assert_eq!(s["default_tools_approval_mode"], "prompt");
        let names: Vec<&str> = s["enabled_tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 20);
        assert!(names.contains(&"create_agent") && names.contains(&"search_agents"));
        let approvals = s["tools"].as_object().unwrap();
        assert_eq!(approvals.len(), 20);
        assert!(names
            .iter()
            .all(|n| approvals[*n] == json!({"approval_mode": "approve"})));
        assert!(codex_config(None).is_none());
    }

    // ---------------------------------------------------------------------------------------------
    // LA-C086: the read-only pipeline tools, switched off by default.

    /// The tools `lagent mcp` had before LA-C086, in their old order.
    const AGENT_TOOLS: &[&str] = &[
        "create_agent",
        "send_agent_prompt",
        "list_peers",
        "list_agents",
        "get_agent_status",
        "get_agent_activity",
        "wait_for_agent",
        "cancel_agent",
        "archive_agent",
        "detach_agent",
        "create_heartbeat",
        "create_schedule",
        "list_schedules",
        "delete_schedule",
        "delete_heartbeat",
        "search_agents",
        "agents_left",
        "agent_resume",
        "agents_archive",
        "agents_unarchive",
    ];

    /// The read-only pipeline tools the switch adds.
    const PIPELINE_TOOLS: &[&str] = &[
        "pipeline_board",
        "job_list",
        "job_show",
        "job_log",
        "task_list",
        "work_list",
        "work_show",
        "id_list",
        "id_show",
        "id_trace",
    ];

    fn as_tools(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn tool_names(tools: &[Value]) -> Vec<String> {
        tools
            .iter()
            .map(|t| t["name"].as_str().unwrap_or("").to_string())
            .collect()
    }

    /// A stand-in daemon: one connection per request, every request line recorded, every one
    /// answered with `body`. No live service and no daemon socket is touched by these tests.
    fn fake_daemon(
        dir: &Path,
        body: &Value,
    ) -> (PathBuf, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let socket = dir.join("daemon.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let text = body.to_string();
        let recording = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    head.push(byte[0]);
                }
                let line = String::from_utf8_lossy(&head)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .trim_end()
                    .to_string();
                recording.lock().unwrap().push(line);
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    text.len(),
                    text
                );
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
        });
        (socket, seen)
    }

    /// One answer that fits every route the pipeline tools read.
    fn daemon_answer() -> Value {
        json!({
            "workspaces": [{"workspaceId": "wks_1", "state": "active"}],
            "unmanaged": [], "queue": [], "leases": [], "deploys": [], "chain": [], "rows": [],
            "recentJobs": [{"jobId": "job_0a1b2c3d4e5f", "state": "done"}],
            "jobs": [{"jobId": "job_0a1b2c3d4e5f", "kind": "merge", "state": "done",
                      "repo": "/home/nez/Projects/SecretaryIOS", "branch": "la-r023-ids-writer",
                      "createdAt": "2026-12-01T10:00:00Z", "requestedBy": "owner",
                      "outcome": {"code": 0}}],
            "tasks": [{"workspaceId": "wks_1", "title": "Ids writer", "branch": "la-r023-ids-writer",
                       "trunk": "main", "repo": "SecretaryIOS", "owner": "owner"}],
            "leads": [{"lead": "LA", "running": 1}], "warning": "",
            "ids": [{"id": "LA-C086", "kind": "change", "state": "open", "title": "Read-only pipeline tools"}],
            "view": {"id": "LA-C086", "kind": "change", "state": "open"},
            "text": "step 1\nstep 2\n", "offset": 16, "state": "done",
            "chainBrokenAt": null, "readOnly": false
        })
    }

    /// Every pipeline tool with arguments it accepts and the single route they must reach.
    fn pipeline_routes() -> Vec<(&'static str, Value, &'static str)> {
        vec![
            ("pipeline_board", json!({}), "/pipeline/board"),
            ("job_list", json!({}), "/pipeline/jobs?limit=30"),
            ("job_list", json!({"limit": 5}), "/pipeline/jobs?limit=5"),
            (
                "job_list",
                json!({"repo": "SecretaryIOS"}),
                "/pipeline/jobs?limit=500",
            ),
            (
                "job_show",
                json!({"id": "job_0a1b2c3d4e5f"}),
                "/pipeline/jobs/job_0a1b2c3d4e5f",
            ),
            (
                "job_log",
                json!({"id": "job_0a1b2c3d4e5f"}),
                "/pipeline/jobs/job_0a1b2c3d4e5f/log",
            ),
            ("task_list", json!({}), "/pipeline/tasks"),
            ("work_list", json!({}), "/work"),
            (
                "work_list",
                json!({"lead": "LA", "state": "verify_failed", "limit": 3}),
                "/work?lead=LA",
            ),
            (
                "work_show",
                json!({"id": "la-r023-ids-writer"}),
                "/work/la-r023-ids-writer",
            ),
            ("id_list", json!({}), "/ids"),
            (
                "id_list",
                json!({"lead": "LA", "kind": "change", "state": "open", "limit": 7}),
                "/ids?lead=LA&kind=change&state=open",
            ),
            ("id_show", json!({"id": "LA-C086"}), "/ids/LA-C086"),
            ("id_show", json!({"id": "LA"}), "/ids/LA"),
            ("id_show", json!({"id": "HOST-11"}), "/ids/HOST-11"),
            ("id_trace", json!({"id": "LA-R195"}), "/ids/LA-R195/trace"),
        ]
    }

    #[test]
    fn only_a_one_turns_the_pipeline_tools_on() {
        assert!(!pipeline_on_from(None), "unset is off");
        for off in ["", "0", "1 ", " 1", "no", "false", "true", "on", "2"] {
            assert!(!pipeline_on_from(Some(off)), "\"{off}\" is not on");
        }
        assert!(pipeline_on_from(Some("1")));
    }

    #[test]
    fn the_switch_off_leaves_the_tool_list_exactly_as_it_was() {
        let off = tool_names(&tools_with(false));
        assert_eq!(
            off,
            as_tools(AGENT_TOOLS),
            "the list without the switch is the list of today"
        );
        let on = tool_names(&tools_with(true));
        assert_eq!(
            &on[..off.len()],
            &off[..],
            "the switch adds tools and changes none of them"
        );
        assert_eq!(on[off.len()..], as_tools(PIPELINE_TOOLS));
    }

    #[test]
    fn no_pipeline_tool_names_a_write() {
        for verb in [
            "start", "create", "merge", "deploy", "accept", "dismiss", "resume", "cancel",
            "attest", "state", "new", "delete", "run",
        ] {
            for n in PIPELINE_TOOLS {
                assert!(!n.contains(verb), "{n} is named like the write verb {verb}");
            }
        }
        assert_eq!(PIPELINE_TOOLS.len(), 10);
    }

    #[test]
    fn every_pipeline_tool_has_a_route_case() {
        let listed: Vec<&str> = pipeline_routes().iter().map(|(n, _, _)| *n).collect();
        for n in PIPELINE_TOOLS {
            assert!(listed.contains(n), "{n} is never tested for its route");
        }
        let declared = tool_names(&tools_with(true));
        for (n, _, _) in pipeline_routes() {
            assert!(
                PIPELINE_TOOLS.contains(&n) && declared.iter().any(|d| d == n),
                "{n} is not a pipeline tool of the list"
            );
        }
    }

    #[tokio::test]
    async fn every_pipeline_tool_is_one_get_to_the_expected_route() {
        let dir = tempfile::tempdir().unwrap();
        let (socket, seen) = fake_daemon(dir.path(), &daemon_answer());
        let client = Client::new(&socket);
        for (name, args, route) in pipeline_routes() {
            seen.lock().unwrap().clear();
            let out = call(&client, None, name, &args)
                .await
                .unwrap_or_else(|e| panic!("{name} {args}: {e}"));
            assert!(!out.is_empty(), "{name} answered nothing");
            let got = seen.lock().unwrap().clone();
            assert_eq!(
                got.len(),
                1,
                "{name} {args} made {} requests, not one: {got:?}",
                got.len()
            );
            assert!(
                got[0].starts_with("GET "),
                "{name} is not a GET: {}",
                got[0]
            );
            assert_eq!(
                got[0].split(' ').nth(1),
                Some(route),
                "{name} {args} went elsewhere: {}",
                got[0]
            );
        }
    }

    #[tokio::test]
    async fn a_bad_argument_is_refused_before_the_socket_is_touched() {
        let dir = tempfile::tempdir().unwrap();
        let (socket, seen) = fake_daemon(dir.path(), &daemon_answer());
        let client = Client::new(&socket);
        for (name, args) in [
            ("job_show", json!({})),
            ("job_show", json!({"id": "job_zzzzzzzzzzzz"})),
            ("job_show", json!({"id": "JOB_0A1B2C3D4E5F"})),
            ("job_show", json!({"id": "job_0a1b2c3d4e5"})),
            ("job_show", json!({"id": "job_0a1b2c3d4e5f6"})),
            ("job_log", json!({"id": "../jobs/job_0a1b2c3d4e5f"})),
            ("job_log", json!({"id": "job_0a1b2c3d4e5f", "lines": "20"})),
            ("job_list", json!({"limit": 0})),
            ("job_list", json!({"limit": 101})),
            ("job_list", json!({"limit": "30"})),
            ("job_list", json!({"limit": 4.5})),
            ("job_list", json!({"repo": "Secret\raryIOS"})),
            ("work_show", json!({"id": "WK-1"})),
            ("work_show", json!({"id": "wk_1"})),
            ("work_show", json!({"id": ".."})),
            ("work_list", json!({"lead": "la"})),
            ("work_list", json!({"lead": "LA L"})),
            ("work_list", json!({"state": "not a state"})),
            ("work_list", json!({"state": "open"})),
            ("id_show", json!({"id": "LA-C86"})),
            ("id_show", json!({"id": "la-c086"})),
            ("id_show", json!({"id": "LA-C0086"})),
            ("id_show", json!({"id": "LA-086"})),
            ("id_show", json!({"id": "job_0a1b2c3d4e5f"})),
            ("id_show", json!({"id": "LA/C086"})),
            ("id_trace", json!({"id": "HOST-1-2"})),
            ("id_list", json!({"kind": "nope"})),
            ("id_list", json!({"kind": "Run"})),
        ] {
            seen.lock().unwrap().clear();
            let why = call(&client, None, name, &args)
                .await
                .expect_err(&format!("{name} {args} should be refused"));
            assert!(!why.is_empty(), "{name} refused without saying why");
            assert!(
                seen.lock().unwrap().is_empty(),
                "{name} {args} reached the socket: {why}"
            );
        }
    }

    #[tokio::test]
    async fn a_job_log_is_cut_to_its_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log: String = (1..=400)
            .map(|i| format!("{i:04} {}\n", "x".repeat(14)))
            .collect();
        let (socket, _seen) = fake_daemon(dir.path(), &json!({"text": log, "state": "running"}));
        let client = Client::new(&socket);
        let t = call(
            &client,
            None,
            "job_log",
            &json!({"id": "job_0a1b2c3d4e5f", "lines": 5000}),
        )
        .await
        .expect("a log is read");
        let kept: Vec<&str> = t
            .lines()
            .filter(|l| l.len() == 19 && l.chars().next().is_some_and(|c| c.is_ascii_digit()))
            .collect();
        assert_eq!(
            kept.len(),
            MAX_LOG_LINES,
            "{MAX_LOG_LINES} lines at most come back, `lines` capped or not"
        );
        assert!(t.contains("0400 "), "the newest lines are what comes back");
        assert!(!t.contains("0001 "), "the oldest ones are not");
        assert!(t.contains("[200 line(s) of the log are not shown]"), "{t}");
        assert!(
            !t.contains("[truncated]"),
            "the line cap already holds the answer under MAX_TEXT"
        );
    }

    #[tokio::test]
    async fn a_list_answer_never_exceeds_the_text_cap() {
        let dir = tempfile::tempdir().unwrap();
        let jobs: Vec<Value> = (0..400)
            .map(|i| json!({"jobId": format!("job_{i:012x}"), "kind": "merge", "state": "done", "repo": "/home/nez/Projects/SecretaryIOS", "branch": format!("la-r{i:03}-{}", "b".repeat(300)), "createdAt": "2026-12-01T10:00:00Z"}))
            .collect();
        let (socket, _seen) = fake_daemon(dir.path(), &json!({"jobs": jobs}));
        let client = Client::new(&socket);
        let t = call(&client, None, "job_list", &json!({"limit": 100}))
            .await
            .unwrap();
        assert!(
            t.chars().count() <= MAX_TEXT + "\n[truncated]".chars().count(),
            "{} characters",
            t.chars().count()
        );
        assert!(
            t.contains("[truncated]"),
            "an answer past MAX_TEXT is not clipped"
        );
    }

    /// A checkout of its own with `docs/agent-guidelines.md` committed on its trunk.
    fn fixture_repo(dir: &Path, guidelines: Option<&str>) -> PathBuf {
        let git = |args: &[&str]| {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env("GIT_OPTIONAL_LOCKS", "0")
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        };
        std::fs::create_dir_all(dir).unwrap();
        git(&["init", "-q", "-b", "main", &dir.display().to_string()]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        match guidelines {
            Some(text) => {
                let docs = dir.join("docs");
                std::fs::create_dir_all(&docs).unwrap();
                std::fs::write(docs.join("agent-guidelines.md"), text).unwrap();
            }
            None => {
                std::fs::write(dir.join("a.txt"), "1\n").unwrap();
            }
        }
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "trunk"]);
        dir.to_path_buf()
    }

    #[tokio::test]
    async fn initialize_carries_the_guidelines_of_the_trunk() {
        let dir = tempfile::tempdir().unwrap();
        let with = fixture_repo(&dir.path().join("with"), Some("Be concise.\n"));
        let i = instructions_at(&with).await;
        assert!(
            i.starts_with(INSTRUCTIONS),
            "the one-line instructions stay first: {i}"
        );
        assert!(
            i.contains("Be concise."),
            "the trunk text is not appended: {i}"
        );
        assert!(
            i.contains(crate::guidelines::FILE),
            "it does not say where the text came from: {i}"
        );

        let without = fixture_repo(&dir.path().join("without"), None);
        assert_eq!(
            instructions_at(&without).await,
            INSTRUCTIONS,
            "a trunk without the file says nothing more"
        );
        let oversized = fixture_repo(
            &dir.path().join("big"),
            Some(&"x".repeat(crate::guidelines::CAP + 1)),
        );
        assert_eq!(
            instructions_at(&oversized).await,
            INSTRUCTIONS,
            "past the cap nothing is injected"
        );
        assert_eq!(
            instructions_at(dir.path()).await,
            INSTRUCTIONS,
            "not a repo: nothing is injected"
        );
    }
}
