//! A fake of secretary-server's `/v1/agents/*` (docs/design/agents-api.md): the
//! server forwards to lucina-agentd with the prefix stripped, so the shapes below
//! are agentd's, captured from a real lucina-agentd with the mock provider on
//! 2026-10-28 (and Claude's modes from the real `/providers`). It answers only the
//! agents service token, as the server will, and refuses what agentd refuses an
//! `mcp:` origin (permission answers, workspace archive, a paid work lane, main
//! checkouts).

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use super::MockState;

pub const AGENTS_TOKEN: &str = "svc_test_agents_token";

/// The main checkout the fake's worktree guard refuses.
pub const MAIN_CHECKOUT: &str = "/home/nez/Projects/demo";

fn err(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

pub fn providers() -> Value {
    json!([
        {"id": "claude", "label": "Claude", "defaultModeId": "default", "models": [], "modes": [
            {"id": "plan", "colorTier": "safe", "label": "Plan"},
            {"id": "default", "colorTier": "safe", "label": "Always ask"},
            {"id": "acceptEdits", "colorTier": "moderate", "label": "Accept edits"},
            {"id": "auto", "colorTier": "moderate", "label": "Auto"},
            {"id": "bypassPermissions", "colorTier": "dangerous", "label": "Bypass"}]},
        {"id": "codex", "label": "Codex", "defaultModeId": "auto", "models": [], "modes": [
            {"id": "auto", "colorTier": "moderate"}, {"id": "read-only", "colorTier": "safe"},
            {"id": "full-access", "colorTier": "dangerous"}]},
        {"id": "opencode", "label": "OpenCode", "defaultModeId": null, "models": [], "modes": []},
        {"id": "qoder", "label": "Qoder", "defaultModeId": "default", "models": [{"id": "efficient", "label": "Efficient", "isDefault": true}], "modes": [
            {"id": "default", "colorTier": "safe", "label": "Default"},
            {"id": "accept_edits", "colorTier": "safe", "label": "Accept edits"},
            {"id": "bypass_permissions", "colorTier": "dangerous", "label": "Bypass"}]},
        {"id": "lucinacode", "label": "Qwen Code", "defaultModeId": null, "models": [{"id": "qwen3-coder", "label": "Qwen3 Coder", "isDefault": true}], "modes": []},
        {"id": "zcode", "label": "ZCode", "defaultModeId": null, "models": [], "modes": []}
    ])
}

/// agentd's capability report (`GET /capabilities`, LA-C156): how `agent_run` routes,
/// the providers with their live availability, the scheduler lanes, the hosts and the
/// daemon's own limits.
pub fn capabilities() -> Value {
    json!({
        "defaultProvider": "qoder",
        "autoOrder": ["qoder", "lucinacode"],
        "aliases": {"qwen": "lucinacode"},
        "providers": [
            {"id": "claude", "label": "Claude", "availabilityStatus": "available", "mcpSupported": true,
             "executablePath": "/usr/local/bin/claude", "active": 1, "maxConcurrent": 4, "model": "claude-opus-5-5"},
            {"id": "codex", "label": "Codex", "availabilityStatus": "available", "mcpSupported": true,
             "executablePath": "/usr/local/bin/codex", "active": 0, "maxConcurrent": 2, "model": "gpt-6.1-sol"},
            {"id": "opencode", "label": "OpenCode", "availabilityStatus": "available", "mcpSupported": true,
             "executablePath": "/usr/local/bin/opencode", "active": 0, "maxConcurrent": 4},
            {"id": "qoder", "label": "Qoder", "availabilityStatus": "available", "mcpSupported": true,
             "executablePath": "/usr/local/bin/qodercli", "active": 0, "maxConcurrent": 4, "model": "efficient"},
            {"id": "lucinacode", "label": "Qwen Code", "availabilityStatus": "quota_exhausted", "mcpSupported": true},
            {"id": "zcode", "label": "ZCode", "availabilityStatus": "unsupported", "mcpSupported": false}],
        "lanes": [
            {"id": "qoder", "model": "efficient", "exclusive": false, "status": "open", "cooldownMs": 30000},
            {"id": "qwen", "model": "qwen3-coder", "exclusive": true, "status": "idle", "cooldownMs": 60000}],
        "hosts": [
            {"name": "nezopt", "online": true, "runs": 1, "maxRuns": 8, "tools": ["claude", "qodercli"]},
            {"name": "surya", "online": true, "runs": 0, "maxRuns": 4, "tools": ["claude"]},
            {"name": "s20", "online": false, "runs": 0, "maxRuns": 2, "tools": []}],
        "limits": {"maxAgentsPerCaller": 8, "maxQueuedPerCaller": 24, "maxAgentsHost": 32,
                   "qoderMaxConcurrent": 4, "qwenMaxConcurrent": 1, "laneLightSlots": 6, "laneBuildSlots": 2},
        "browser": {"engine": "lucina-browser", "supported": true}
    })
}

/// One work run, as agentd's `WorkJob` serializes it.
pub fn work_job(id: &str, state: &str) -> Value {
    json!({
        "id": id, "lead": "TM", "priority": "normal", "cost": "build", "lane": "qoder",
        "chain": null, "workspace": "/home/nez/Projects/.worktrees/demo/fix-it", "verify": null,
        "expect": null, "title": "Fix the flaky test", "specPath": "/run/spec.md",
        "createdAt": "2026-12-09T08:37:32.713Z", "baseHead": "6af0d2e4", "state": state,
        "laneState": state, "finalLane": null, "model": "efficient", "queuePosition": null,
        "afterHead": "b462108b", "verifyExit": null, "verifyHead": null, "dirtyFiles": 2,
        "attempts": [{"lane": "qoder", "outcome": if state == "running" { "running" } else { "reported_done" }, "reason": null}],
        "endedAt": null, "empty": null, "note": if state == "running" { Value::Null } else { json!("lane reported done") },
        "noteFromLane": true, "direct": false, "runId": "TM-R047", "change": "TM-C035",
        "session": null, "scope": null, "runnerLost": false, "laneLost": false, "host": "surya",
    })
}

/// An agentd snapshot (`AgentSnapshot`) for the fake's agents.
pub fn snapshot(id: &str, status: &str, labels: &Value, cwd: &str) -> Value {
    json!({
        "id": id, "provider": "claude", "model": "claude-opus-5-5", "cwd": cwd,
        "createdAt": "2026-10-28T08:37:32.713Z", "updatedAt": "2026-10-28T08:37:34.769Z",
        "lastUserMessageAt": "2026-10-28T08:37:32.738Z", "status": status,
        "capabilities": {"supportsMcpServers": false, "supportsStreaming": true},
        "currentModeId": "default", "availableModes": [], "pendingPermissions": [],
        "persistence": null, "title": "Fix the flaky test", "labels": labels,
        "lastUsage": {"inputTokens": 32, "outputTokens": 95}
    })
}

fn item(s: &Value) -> Value {
    let id = s["id"].as_str().unwrap_or("");
    json!({
        "id": id, "shortId": id.chars().take(7).collect::<String>(), "title": s["title"],
        "provider": s["provider"], "model": s["model"], "status": s["status"], "cwd": s["cwd"],
        "createdAt": s["createdAt"], "updatedAt": s["updatedAt"], "lastUserMessageAt": s["lastUserMessageAt"],
        "labels": s["labels"], "bucket": if s["status"] == "running" { "active" } else { "done" },
    })
}

fn workspace() -> Value {
    json!({"background": false, "baseRef": "refs/heads/main", "branch": "fix-it",
        "createdAt": "2026-10-28T08:39:11.338Z", "cwd": "/home/nez/Projects/.worktrees/demo/fix-it",
        "cwdExists": true, "displayName": "fix-it", "isolation": "worktree", "kind": "worktree",
        "mainRepoRoot": MAIN_CHECKOUT, "name": "Fix it", "ownedWorktree": true, "projectDisplayName": "demo",
        "projectId": "prj_e9ca54e36b6f40d4",
        "setup": {"commands": [], "status": "none"}, "title": "Fix it", "updatedAt": "2026-10-28T08:39:11.355Z",
        "workspaceId": "wks_42a3dadd481e4d7f"})
}

/// A worktree agentd no longer finds on disk (LA-C156: hidden from `workspaces_list`
/// unless the caller asks for the missing ones).
fn gone_workspace() -> Value {
    json!({"background": false, "baseRef": "refs/heads/main", "branch": "gone",
        "createdAt": "2026-10-20T08:39:11.338Z", "cwd": "/home/nez/Projects/.worktrees/demo/gone",
        "cwdExists": false, "displayName": "gone", "isolation": "worktree", "kind": "worktree",
        "mainRepoRoot": MAIN_CHECKOUT, "name": "Gone", "ownedWorktree": true, "projectDisplayName": "demo",
        "projectId": "prj_e9ca54e36b6f40d4",
        "setup": {"commands": [], "status": "none"}, "title": "Gone", "updatedAt": "2026-10-20T08:39:11.355Z",
        "workspaceId": "wks_gone0000000001"})
}

fn terminal() -> Value {
    json!({"id": "term_9f1c2a7b3d4e5f60", "name": "dev", "title": "dev", "cwd": "/home/nez/Projects/.worktrees/demo/fix-it",
        "workspaceId": "wks_42a3dadd481e4d7f", "agentId": "a0000001-bacb-49c7-ad38-5727b4ae2c94", "owner": "agent:a0000001-bacb-49c7-ad38-5727b4ae2c94",
        "scriptName": "dev", "command": "systemd-run --user --scope --quiet --collect -p CPUQuota=200% -- /bin/sh -c npm run dev",
        "rows": 24, "cols": 80, "pid": 2601234, "status": "running", "exitCode": null, "activity": null,
        "ports": [{"port": 4173, "host": "127.0.0.1", "pid": 2601240}], "createdAt": "2026-10-28T11:12:23.101Z", "exitedAt": null})
}

fn script(name: &str, lifecycle: &str) -> Value {
    let service = name == "dev";
    json!({"scriptName": name, "type": if service { "service" } else { "script" },
        "hostname": if service { "dev--fix-it--demo-1a2b3c4d.localhost" } else { name },
        "port": if service && lifecycle == "running" { json!(4173) } else { Value::Null },
        "proxyUrl": if service { json!("https://getsecretary.tech/v1/agents/workspaces/wks_42a3dadd481e4d7f/services/dev/") } else { Value::Null },
        "lifecycle": lifecycle, "health": if service && lifecycle == "running" { json!("healthy") } else { Value::Null },
        "exitCode": null, "terminalId": if lifecycle == "running" { json!("term_9f1c2a7b3d4e5f60") } else { Value::Null },
        "command": if service { "npm run dev" } else { "cargo clippy" }, "source": "paseo.json",
        "servicePath": if service { json!("/v1/agents/workspaces/wks_42a3dadd481e4d7f/services/dev/") } else { Value::Null }})
}

fn rows() -> Value {
    let row = |seq: u64, item: Value| json!({"seq": seq, "timestamp": "2026-10-28T08:37:32.738Z", "turnId": "t1", "item": item});
    json!({"epoch": "97a22cf8", "nextSeq": 4, "rows": [
        row(1, json!({"type": "user_message", "text": "fix the flaky test", "messageId": "m0"})),
        row(2, json!({"type": "assistant_message", "text": "## Cycle", "messageId": "m1"})),
        row(3, json!({"type": "assistant_message", "text": " 1\n\nThe test is fixed.", "messageId": "m1"})),
    ]})
}

fn find<'a>(st: &'a mut MockState, id: &str) -> Option<&'a mut Value> {
    st.agents
        .iter_mut()
        .find(|a| a["id"].as_str().is_some_and(|i| i.starts_with(id)))
}

pub fn route(
    st: &mut MockState,
    method: &str,
    rest: &[&str],
    query: &str,
    headers: &HeaderMap,
    body: &Value,
) -> Response {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    if auth != Some(&format!("Bearer {AGENTS_TOKEN}")) {
        return err(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "agents token required",
        );
    }
    match (method, rest) {
        ("GET", ["providers"]) => Json(providers()).into_response(),
        ("GET", ["capabilities"]) => Json(capabilities()).into_response(),
        ("GET", ["items"]) => {
            let archived = query.contains("archived=true");
            let list: Vec<Value> = st
                .agents
                .iter()
                .filter(|a| a["archivedAt"].is_string() == archived)
                .map(item)
                .collect();
            Json(json!({"agents": list})).into_response()
        }
        ("GET", []) => Json(json!({"agents": st.agents.clone()})).into_response(),
        ("POST", []) => {
            let cwd = body["cwd"].as_str().unwrap_or("");
            if cwd == MAIN_CHECKOUT {
                return err(StatusCode::FORBIDDEN, "WORKSPACE_GUARD", "Agents don't edit a main checkout: use a worktree (--new-workspace worktree), plan mode, or --allow-main-checkout");
            }
            st.seq += 1;
            let id = format!("a{:07}-bacb-49c7-ad38-5727b4ae2c94", st.seq);
            let cwd = if body["workspaceId"].is_string() { "/home/nez/Projects/.worktrees/demo/fix-it" } else { cwd };
            // agentd resolves "auto" to a provider it reports back, queues a run it cannot
            // start at once, and labels the browser research it attached. The fake does the
            // same when the request says so.
            let mut labels = body["labels"].clone();
            let queued = body["prompt"].as_str().is_some_and(|p| p.contains("queue"));
            if queued {
                labels["lucina.queued"] = json!("true");
                labels["lucina.queue-position"] = json!("3");
            }
            if body["browser"] == true {
                labels["lucina.browser"] = json!("true");
            }
            let mut s = snapshot(&id, if queued { "queued" } else { "running" }, &labels, cwd);
            s["currentModeId"] = body["modeId"].clone();
            if body["provider"].as_str() == Some("auto") {
                s["provider"] = json!("qoder");
                s["model"] = json!("efficient");
            }
            st.agents.push(s.clone());
            Json(s).into_response()
        }
        ("GET", ["permissions"]) => Json(json!({"permissions": [{
            "agentId": "aperm000-bacb", "createdAt": "2026-10-28T08:37:34.873Z", "description": "Run rm -rf build",
            "expiresAt": "2026-10-28T09:37:34.873Z", "id": "perm-1", "kind": "agent", "name": "Bash",
            "status": "pending", "title": "Bash"}]}))
        .into_response(),
        ("POST", ["permissions", ..]) | ("POST", [_, "permissions", ..]) => {
            err(StatusCode::FORBIDDEN, "PERMISSION_FORBIDDEN", "only the owner can")
        }
        ("GET", ["workspaces"]) => {
            // agentd's `/workspaces` reads only `background`, so `?existing=true` (what
            // workspaces_list sends) is ignored here and the MCP filters the gone
            // directories itself; the query still reaches the daemon.
            Json(json!({"workspaces": [workspace(), gone_workspace()]})).into_response()
        }
        ("POST", ["workspaces"]) => Json(json!({"workspace": workspace(), "setupSkippedReason": null})).into_response(),
        // A brand-new repository with its own worktree (agentd `/projects/init`).
        ("POST", ["projects", "init"]) => {
            let depth = headers.get("x-lucina-delegation-depth").and_then(|v| v.to_str().ok()).unwrap_or("0");
            if depth != "0" {
                return err(StatusCode::FORBIDDEN, "DELEGATION_DEPTH", "an MCP caller delegated by an agent cannot start a project");
            }
            let name = body["name"].as_str().unwrap_or("").trim();
            if name.is_empty() {
                return err(StatusCode::BAD_REQUEST, "INVALID_REQUEST", "A project needs a name");
            }
            if body["group"].as_str().unwrap_or("").is_empty() {
                return err(StatusCode::BAD_REQUEST, "INVALID_REQUEST", "A project needs a group");
            }
            if name == "demo" && body["ifExists"].as_str() != Some("reuse") {
                return err(StatusCode::CONFLICT, "PROJECT_EXISTS", "A project named demo already exists");
            }
            let reused = name == "demo";
            let slug = name.to_lowercase().replace(' ', "-");
            let mut v = json!({
                "reused": reused,
                "project": {"projectId": format!("prj_{slug}"), "name": name, "group": body["group"],
                            "description": body["description"], "createdAt": "2026-12-15T08:37:32.713Z"},
                "repoPath": format!("/home/nez/Projects/{slug}"),
                "initialCommit": "6af0d2e4b1c9d0e2f3a4b5c6"});
            if body["createWorkspace"] == true {
                v["workspace"] = json!({"workspaceId": format!("wks_{slug}"), "branch": body["workspaceBranch"],
                    "cwd": format!("/home/nez/Projects/.worktrees/{slug}/{}", body["workspaceBranch"]),
                    "cwdExists": true});
            }
            Json(v).into_response()
        }
        ("POST", ["workspaces", _, "archive"]) => err(StatusCode::FORBIDDEN, "OWNER_ONLY", "Only the owner can archive a workspace"),
        ("GET", ["workspaces", "wks_42a3dadd481e4d7f", "diff"]) => Json(json!({
            "cwd": "/home/nez/Projects/.worktrees/demo/fix-it", "diffTooLarge": false, "error": null,
            "files": [{"additions": 1, "deletions": 0, "hunks": [{"lines": [
                {"content": "@@ -1 +1,2 @@", "type": "header"}, {"content": "hello", "type": "context"},
                {"content": "changed", "type": "add"}], "newCount": 2, "newStart": 1, "oldCount": 1, "oldStart": 1}],
                "isDeleted": false, "isNew": false, "path": "src/a.txt", "status": "ok"}]}))
        .into_response(),
        ("GET", ["workspaces", "wks_42a3dadd481e4d7f", "files"]) => Json(json!({"path": ".", "entries": [
            {"kind": "file", "name": "main.rs", "path": "main.rs", "size": 13},
            {"kind": "directory", "name": "src", "path": "src", "size": 4096}]}))
        .into_response(),
        ("GET", ["workspaces", "wks_42a3dadd481e4d7f", "file"]) => Json(json!({
            "content": "hello\nchanged\n", "encoding": "utf-8", "kind": "text", "mimeType": "text/plain",
            "path": "src/a.txt", "size": 14}))
        .into_response(),
        // Phase 5, shapes from a real lucina-agentd (tests/terminals.rs) on 2026-10-28.
        ("GET", ["terminals"]) => Json(json!({"terminals": [terminal()]})).into_response(),
        ("GET", ["terminals", "term_9f1c2a7b3d4e5f60", "capture"]) => Json(json!({
            "terminalId": "term_9f1c2a7b3d4e5f60", "totalLines": 24,
            "lines": ["$ npm run dev", "", "  VITE v6.3.1  ready in 412 ms", "  ➜  Local:   http://127.0.0.1:4173/", "", ""]}))
        .into_response(),
        ("POST", ["terminals", "term_9f1c2a7b3d4e5f60", "input"]) => {
            let n = body["keys"].as_str().map(|k| if k == "C-c" { 1 } else { k.encode_utf16().count() }).unwrap_or(0);
            Json(json!({"terminalId": "term_9f1c2a7b3d4e5f60", "keysSent": n})).into_response()
        }
        (_, ["terminals", ..]) => err(StatusCode::NOT_FOUND, "TERMINAL_NOT_FOUND", "No terminal found matching: term_x"),
        ("GET", ["workspaces", "wks_42a3dadd481e4d7f", "scripts"]) => {
            Json(json!({"workspaceId": "wks_42a3dadd481e4d7f", "scripts": [script("dev", "running"), script("lint", "stopped")]})).into_response()
        }
        ("POST", ["workspaces", "wks_42a3dadd481e4d7f", "scripts", name, verb]) => match *name {
            "dev" | "lint" => Json(script(name, if *verb == "start" { "running" } else { "stopped" })).into_response(),
            _ => err(StatusCode::BAD_REQUEST, "WORKSPACE_SCRIPT_START_FAILED", &format!("Script '{name}' is not configured in paseo.json or .lucina/agents.toml")),
        },
        ("GET" | "POST", ["workspaces", _, "scripts", ..]) => {
            err(StatusCode::FORBIDDEN, "TERMINAL_FORBIDDEN", "This workspace's scripts are not yours to use")
        }
        ("GET", ["workspaces", ..]) => err(StatusCode::NOT_FOUND, "WORKSPACE_NOT_FOUND", "Workspace not found"),
        ("GET", ["schedules", ..]) | ("POST", ["schedules"]) | ("DELETE", ["schedules", ..]) if st.schedules.is_some() => {
            let list = st.schedules.as_mut().unwrap();
            match (method, rest) {
                ("GET", ["schedules"]) => Json(json!({"schedules": list.clone()})).into_response(),
                ("GET", ["schedules", id]) => match list.iter().find(|s| s["id"] == *id) {
                    Some(s) => Json(s.clone()).into_response(),
                    None => err(StatusCode::NOT_FOUND, "SCHEDULE_NOT_FOUND", "no such schedule"),
                },
                ("DELETE", ["schedules", id]) => {
                    list.retain(|s| s["id"] != *id);
                    Json(json!({"deleted": true})).into_response()
                }
                _ => {
                    // agentd's answer to the short form (phase 6).
                    let s = json!({
                        "id": "sch_new", "name": body["title"], "prompt": body["prompt"], "labels": body["labels"],
                        "cadence": {"type": "cron", "expression": body["cron"], "timezone": "Europe/Rome"},
                        "target": {"type": "new-agent", "config": {"provider": body["provider"], "modeId": body["modeId"], "cwd": body["cwd"]}},
                        "status": "active", "nextRunAt": "2026-10-29T06:00:00.000Z", "createdBy": "mcp:tok", "runs": []});
                    list.push(s.clone());
                    (StatusCode::CREATED, Json(s)).into_response()
                }
            }
        }
        ("GET", ["search"]) if st.search.is_some() => Json(st.search.clone()).into_response(),
        // The Homelab catalog (agentd `/catalog/*`, top-level like `/schedules`).
        ("GET", ["catalog", "components", "pokoin-db-writer"]) => Json(json!({
            "id": "pokoin-db-writer", "name": "Pokoin Postgres writer (nezopt)", "kind": "db", "group": "Pokoin", "project": "pokoin",
            "host": "nezopt", "criticality": "critical", "containers": ["pokoin-marketplace-postgres-15t"], "depends_on": ["docker-nezopt"],
            "restart": "docker restart pokoin-marketplace-postgres-15t", "runbook": "Reads keep working from the Pi replica.",
            "status": {"level": "down", "effective": "down", "since": "2026-10-28T16:00:00Z", "impacted_by": [],
                       "findings": [{"level": "down", "what": "container pokoin-marketplace-postgres-15t", "detail": "Exited (0)"}]},
            "dependents": [{"id": "k3s-pokoin-api", "how": "hard"}, {"id": "pokoin-db-replica", "how": "soft"}],
        })).into_response(),
        ("GET", ["catalog", "components", _]) => err(StatusCode::NOT_FOUND, "CATALOG_NOT_FOUND", "no component `x`"),
        ("GET", ["catalog", "impact", ids]) => Json(json!({
            "down": ids.split(',').collect::<Vec<_>>(),
            "broken": [{"id": "k3s-pokoin-api", "effect": "broken", "via": ["pokoin-db-writer"], "criticality": "high", "serves": []}],
            "degraded": [{"id": "site-api", "effect": "degraded", "via": ["cloudflared-pi", "pokoin-db-writer"], "criticality": "critical", "serves": ["api.pokoin.com"]}],
            "public_hostnames_broken": [],
        })).into_response(),
        ("GET", ["catalog", "status"]) => Json(json!({"generated_at": "2026-10-28T16:35:00Z", "drift": {"unknown": 0, "missing": 1},
            "problems": [{"id": "pokoin-db-writer", "effective": "down", "criticality": "critical", "impacted_by": [],
                          "findings": [{"level": "down", "what": "container pokoin-marketplace-postgres-15t", "detail": "Exited (0)"}]},
                         {"id": "k3s-pokoin-api", "effective": "broken", "criticality": "high", "impacted_by": ["pokoin-db-writer"], "findings": []}]})).into_response(),
        ("GET", ["catalog", "health"]) => Json(json!({"id": "pokoin-db-writer", "generated_at": "2026-10-28T16:36:00Z",
            "status": {"level": "ok", "effective": "ok", "since": "2026-10-28T16:36:00Z", "impacted_by": [],
                       "findings": [{"level": "ok", "what": "container pokoin-marketplace-postgres-15t", "detail": "Up 1 minute (healthy)"}]}})).into_response(),
        ("GET", ["catalog", "drift"]) => Json(json!({"unknown": [{"kind": "unit", "host": "nezopt", "item": "user:new-thing.service", "detail": "active/running"}],
            "missing": [], "skipped_hosts": [], "discovered": 300})).into_response(),
        // The id ledger (agentd `/ids*`): an MCP caller mints a run, a change or a finding only.
        ("POST", ["ids"]) => {
            let depth = headers.get("x-lucina-delegation-depth").and_then(|v| v.to_str().ok()).unwrap_or("0");
            if depth != "0" {
                return err(StatusCode::FORBIDDEN, "DELEGATION_DEPTH", "an MCP caller delegated by an agent cannot issue an id");
            }
            let kind = body["kind"].as_str().unwrap_or("");
            if !matches!(kind, "run" | "change" | "finding") {
                return err(StatusCode::FORBIDDEN, "OWNER_ONLY", &format!("an MCP caller can issue a run, a change or a finding, not a {kind}"));
            }
            let n = st.seq + 1;
            st.seq += 1;
            let id = match kind {
                "change" => format!("TM-C{n:03}"),
                "finding" => format!("TM-F{n:03}"),
                _ => format!("TM-R{n:03}"),
            };
            Json(json!({"id": id, "utc": "2026-12-09T08:37:32.713Z", "kind": kind, "state": "open",
                "title": body["title"], "by": format!("mcp:{}", headers.get("x-lucina-mcp-caller").and_then(|v| v.to_str().ok()).unwrap_or("")),
                "spec": "", "where": "", "base": "", "result": "", "refs": body["refs"],
                "declaredBy": "daemon", "rows": 1}))
            .into_response()
        }
        ("GET", ["ids"]) => Json(json!({"ids": [
                {"id": "TM-C035", "kind": "change", "state": "open", "title": "Let the owner's ChatGPT start Lucina work", "utc": "2026-12-09T08:37:32.713Z",
                 "by": "mcp:hermes", "lane": "qoder", "refs": ["crates/secretary-mcp/src/agents.rs"]},
                {"id": "TM-A01", "kind": "area", "state": "", "title": "Agents", "utc": "2026-11-02T08:37:32.713Z", "by": "nez", "refs": []}],
                "chainBrokenAt": null, "readOnly": false}))
            .into_response(),
        ("GET", ["ids", id, "trace"]) => Json(json!({
                "subject": {"id": id, "kind": "change", "state": "open", "title": "Let the owner's ChatGPT start Lucina work", "by": "mcp:hermes", "refs": []},
                "links": [{"relation": "lead", "view": {"id": "TM", "kind": "lead", "state": "", "title": "Task Machine", "by": "nez", "refs": []}},
                          {"relation": "runs", "view": {"id": "TM-R047", "kind": "run", "state": "done", "title": "qoder run", "by": "lane", "refs": []}}],
                "chainBrokenAt": null}))
            .into_response(),
        ("POST", ["ids", _, "state"]) | ("POST", ["ids", "import"]) => {
            err(StatusCode::FORBIDDEN, "OWNER_ONLY", "Only the owner can change the ledger")
        }
        // The pipeline board and its tasks (agentd `/pipeline/*`); merges and deploys stay the owner's.
        ("GET", ["pipeline", "board"]) => Json(json!({
            "workspaces": [
                {"workspaceId": "wks_42a3dadd481e4d7f", "name": "fix-it", "project": "demo", "branch": "fix-it",
                 "cwd": "/home/nez/Projects/.worktrees/demo/fix-it", "state": "open", "dirty": true, "ahead": 3, "behind": 0,
                 "idleDays": 0, "procs": 1, "rssMb": 240, "commands": ["cargo test"],
                 "task": {"title": "Fix the flaky test", "owner": "mcp:hermes"}, "session": null, "lastJob": null},
                {"workspaceId": "wks_merged0000001", "name": "done", "project": "demo", "branch": "done",
                 "cwd": "/home/nez/Projects/.worktrees/demo/done", "state": "merged", "dirty": false, "ahead": 0, "behind": 9,
                 "idleDays": 12, "procs": 0, "rssMb": 0, "commands": [], "task": null, "session": null, "lastJob": null}],
            "mainCheckouts": [{"path": MAIN_CHECKOUT, "dirtyFiles": 4, "sample": ["src/a.rs"], "procs": 0, "rssMb": 0, "commands": []}],
            "unmanaged": [{"path": "/home/nez/Projects/demo/hand", "branch": "hand", "dirty": false, "idleDays": 1}],
            "queue": [{"jobId": "jb_1", "kind": "merge", "state": "queued"}],
            "recentJobs": [{"jobId": "jb_0", "kind": "merge", "state": "done"}],
            "leases": [], "deploys": [],
            "hosts": [{"name": "nezopt", "state": "up", "runs": 1}, {"name": "surya", "state": "up", "runs": 0}]}))
            .into_response(),
        ("POST", ["pipeline", "tasks"]) => {
            let depth = headers.get("x-lucina-delegation-depth").and_then(|v| v.to_str().ok()).unwrap_or("0");
            if depth != "0" {
                return err(StatusCode::FORBIDDEN, "DELEGATION_DEPTH", "an MCP caller delegated by an agent cannot start a task");
            }
            if body["title"].as_str().unwrap_or("").trim().is_empty() {
                return err(StatusCode::BAD_REQUEST, "INVALID_REQUEST", "A task needs a title");
            }
            Json(json!({"task": {"id": "tsk_1", "title": body["title"], "owner": body["owner"], "repo": body["repo"]},
                        "workspace": workspace()}))
            .into_response()
        }
        ("POST", ["pipeline", "merge"]) | ("POST", ["pipeline", "deploy"]) | ("POST", ["pipeline", "tasks", "adopt"]) => {
            err(StatusCode::FORBIDDEN, "OWNER_ONLY", "Only the owner merges, deploys and adopts")
        }
        // Work runs (agentd `/work*`): the MCP's start is narrowed to a free lane.
        ("POST", ["work"]) => {
            let depth = headers.get("x-lucina-delegation-depth").and_then(|v| v.to_str().ok()).unwrap_or("0");
            if depth != "0" {
                return err(StatusCode::FORBIDDEN, "DELEGATION_DEPTH", "an MCP caller delegated by an agent cannot start a work job");
            }
            if body["verify"].is_string() {
                return err(StatusCode::FORBIDDEN, "PERMISSION_FORBIDDEN", "an MCP caller cannot set verify");
            }
            if body["chain"].is_string() {
                return err(StatusCode::FORBIDDEN, "PERMISSION_FORBIDDEN", "an MCP caller cannot start a chain");
            }
            let lane = body["lane"].as_str().unwrap_or("qoder");
            if !matches!(lane, "qoder" | "auto" | "qwen") {
                return err(StatusCode::FORBIDDEN, "PERMISSION_FORBIDDEN", "an MCP caller can only start a free lane: qoder, auto or qwen");
            }
            if body["workspace"].as_str() == Some(MAIN_CHECKOUT) {
                return err(StatusCode::FORBIDDEN, "PERMISSION_FORBIDDEN", "an MCP caller can only start work in a worktree");
            }
            st.seq += 1;
            let mut job = work_job(&format!("la-r{}-{lane}", st.seq), "starting");
            job["lane"] = json!(lane);
            Json(job).into_response()
        }
        ("GET", ["work"]) => Json(json!({"jobs": [work_job("la-r47-qoder", "running"), work_job("la-r46-qoder", "done")],
            "leads": [{"lead": "TM", "open": 2}], "warning": null, "unparsed": 0, "hosts": []}))
            .into_response(),
        ("GET", ["work", id]) => Json(work_job(id, "running")).into_response(),
        // A run from before the daemon kept per-run logs: work_logs falls back to work_show.
        ("GET", ["work", "la-r46-qoder", "logs"]) => {
            err(StatusCode::NOT_FOUND, "NO_LOG_ROUTE", "this daemon keeps no log for la-r46-qoder")
        }
        ("GET", ["work", job_id, "logs"]) => Json(json!({
            "job": work_job(job_id, "running"),
            "logPath": format!("/var/lib/lucina-agentd/work/{job_id}.log"),
            "log": "$ cargo test\nrunning 2 tests\ntest fix_it ... ok\n\ntest results: ok. 2 passed; 0 failed\n"}))
        .into_response(),
        ("POST", ["work", id, "wait"]) => Json(work_job(id, "done")).into_response(),
        ("POST", ["work", _, "resume"]) => err(StatusCode::FORBIDDEN, "OWNER_ONLY", "Only the owner resumes a run"),
        // agentd today: `/agents/schedules` reads as an agent id.
        (_, ["schedules", ..]) => err(StatusCode::NOT_FOUND, "AGENT_NOT_FOUND", "No agent found matching: schedules"),
        ("GET", [id]) => match find(st, id) {
            Some(a) => Json(a.clone()).into_response(),
            None => err(StatusCode::NOT_FOUND, "AGENT_NOT_FOUND", &format!("No agent found matching: {id}")),
        },
        ("POST", [id, action]) => {
            let Some(a) = find(st, id) else {
                return err(StatusCode::NOT_FOUND, "AGENT_NOT_FOUND", &format!("No agent found matching: {id}"));
            };
            let full = a["id"].clone();
            match *action {
                "wait" => {
                    if full.as_str().is_some_and(|i| i.starts_with("aperm")) {
                        a["pendingPermissions"] = json!([{"id": "perm-1", "title": "Bash", "description": "Run rm -rf build", "status": "pending"}]);
                        return Json(json!({"status": "permission", "final": a.clone()})).into_response();
                    }
                    a["status"] = json!("idle");
                    Json(json!({"status": "idle", "lastMessage": "## Cycle 1\n\nThe test is fixed.", "final": a.clone()})).into_response()
                }
                "send" => Json(json!({"agentId": full, "disposition": if body["activeTurnBehavior"] == "steer" { "steered" } else { "turn_started" }})).into_response(),
                "stop" => Json(json!({"agentId": full, "stopped": true})).into_response(),
                "archive" => {
                    a["archivedAt"] = json!("2026-10-28T08:37:34.899Z");
                    Json(json!({"agentId": full, "archivedAt": "2026-10-28T08:37:34.899Z"})).into_response()
                }
                _ => err(StatusCode::NOT_FOUND, "not_found", "no route"),
            }
        }
        ("GET", [id, "timeline"]) => match find(st, id) {
            Some(_) => Json(rows()).into_response(),
            None => err(StatusCode::NOT_FOUND, "AGENT_NOT_FOUND", "No agent found"),
        },
        _ => err(StatusCode::NOT_FOUND, "not_found", "no route"),
    }
}
