//! Phase 6 routes: schedules and heartbeats, search, the prompt index, detach, peer chats and
//! usage.
//!
//! | Method | Path | Body / query | Returns |
//! |---|---|---|---|
//! | GET | `/schedules` | | `{schedules: [schedule]}` |
//! | POST | `/schedules` | schedule input (Paseo's shape or the short one; `agentId: "self"` from an agent) | schedule (201) |
//! | GET | `/schedules/{id}` | | schedule |
//! | PATCH | `/schedules/{id}` | `{name, prompt, cadence, cron, timezone, everyMs, maxRuns, expiresAt, newAgentConfig}` | schedule |
//! | DELETE | `/schedules/{id}` | | `{scheduleId, deleted}` |
//! | GET | `/schedules/{id}/logs` | | `{runs}` (oldest first) |
//! | POST | `/schedules/{id}/{pause,resume,run-once}` | | schedule |
//! | GET | `/agents/search` | `?q=&limit=&archived=` | `{query, results}` |
//! | GET | `/agents/{id}/prompts` | | `{epoch, prompts: [{seq, timestamp, preview}]}` |
//! | POST | `/agents/{id}/detach` | | snapshot |
//! | GET | `/agents/{id}/peers` | | `{peers: [{id, shortId, title, status, provider, model, cwd}]}` |
//! | POST | `/agents/{id}/peers` | `{peerId}` | `{peers}` |
//! | DELETE | `/agents/{id}/peers/{peerId}` | | `{peers}` |
//! | POST | `/agents/{id}/relay` | `{toId, message?, includeLastReply?, linkPeers?}` | `{messageId, fromId, toId}` |
//! | GET | `/usage` | | `{providers, schedules, since}` |
//!
//! Changes to a schedule check its creator ([`Manager::may_change_schedule`]). Reading one
//! checks it too: a caller sees the schedules it made, and the owner sees every one.
//!
//! Reads of one agent (`/agents/{id}/prompts`, `/agents/{id}/peers`, `/agents/search`,
//! `/usage`) go through [`Manager::may_read`]: an agent's own data is the owner's, the owner's,
//! Lucina's own service's, and — for the rest — only what that caller started. Linking, cutting
//! and relaying between peers is the owner's (`manager/orch.rs`).

use std::collections::BTreeMap;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete as http_delete, get, post};
use axum::{Json, Router};
use lucina_agents::schedule::Schedule;
use lucina_agents::schedule::ScheduleStatus;
use lucina_agents::AgentStatus;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{to_json, who, ApiError, ApiResult};
use crate::manager::{Caller, Manager, ManagerError, ScheduleInput};
use crate::peer::Peer;

/// A schedule `caller` may see: the owner sees all, anyone else only its own
/// (`created_by`, which agentd sets from the origin, never from the body).
fn may_read_schedule(caller: &Caller, s: &Schedule) -> bool {
    caller.is_owner() || s.created_by == caller.origin()
}

/// The most results `/agents/search` ever asks for. `limit` is a client's number, and a route that
/// forwards an unbounded one is a way to make the daemon walk its whole table per request.
/// (`Manager::search` bounds it to the same range; the route says so at its own edge.)
const MAX_SEARCH_LIMIT: usize = 100;
/// What a search without a `limit` returns.
const DEFAULT_SEARCH_LIMIT: usize = 20;

/// The limit a search runs with: the default when none was asked for, never outside 1..=[`MAX_SEARCH_LIMIT`].
fn search_limit(asked: Option<usize>) -> usize {
    asked
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT)
}

pub fn routes() -> Router<Manager> {
    Router::new()
        .route("/schedules", get(list).post(create))
        .route("/schedules/{id}", get(inspect).patch(update).delete(delete))
        .route("/schedules/{id}/logs", get(logs))
        .route("/schedules/{id}/pause", post(pause))
        .route("/schedules/{id}/resume", post(resume))
        .route("/schedules/{id}/run-once", post(run_once))
        .route("/agents/search", get(search))
        .route("/agents/{id}/prompts", get(prompts))
        .route("/agents/{id}/detach", post(detach))
        .route("/agents/{id}/peers", get(list_peers).post(link_peer))
        .route("/agents/{id}/peers/{peer}", http_delete(unlink_peer))
        .route("/agents/{id}/relay", post(relay))
        .route("/usage", get(usage))
}

async fn list(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
) -> ApiResult {
    let caller = who(&m, &peer, &headers);
    let schedules: Vec<_> = m
        .schedules()
        .into_iter()
        .filter(|s| may_read_schedule(&caller, s))
        .collect();
    to_json(json!({"schedules": schedules}))
}

async fn create(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(mut input): Json<ScheduleInput>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let caller = who(&m, &peer, &headers);
    if input.agent_id.as_deref() == Some("self") {
        input.agent_id = match &caller {
            Caller::Agent(id) => Some(id.clone()),
            _ => {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "INVALID_REQUEST".into(),
                    "`agentId: self` works only from inside an agent".into(),
                ));
            }
        };
    }
    let s = m.create_schedule(&caller, input)?;
    Ok((StatusCode::CREATED, to_json(s)?))
}

async fn inspect(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let caller = who(&m, &peer, &headers);
    let s = m.schedule(&id)?;
    if !may_read_schedule(&caller, &s) {
        return Err(ManagerError::ScheduleForbidden(format!(
            "Schedule {id} was not created by this caller, so it can't read it"
        ))
        .into());
    }
    to_json(s)
}

async fn update(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(patch): Json<Value>,
) -> ApiResult {
    to_json(m.update_schedule_with(&who(&m, &peer, &headers), &id, &patch)?)
}

async fn delete(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    m.delete_schedule(&who(&m, &peer, &headers), &id)?;
    to_json(json!({"scheduleId": id, "deleted": true}))
}

async fn logs(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let caller = who(&m, &peer, &headers);
    let s = m.schedule(&id)?;
    if !may_read_schedule(&caller, &s) {
        return Err(ManagerError::ScheduleForbidden(format!(
            "Schedule {id} was not created by this caller, so it can't read its runs"
        ))
        .into());
    }
    let mut runs = s.runs;
    runs.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    to_json(json!({"runs": runs}))
}

async fn pause(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    to_json(m.pause_schedule(&who(&m, &peer, &headers), &id)?)
}

async fn resume(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    to_json(m.resume_schedule(&who(&m, &peer, &headers), &id)?)
}

async fn run_once(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    to_json(m.run_schedule_once(&who(&m, &peer, &headers), &id).await?)
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    archived: Option<bool>,
}

async fn search(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Query(q): Query<SearchQuery>,
) -> ApiResult {
    let caller = who(&m, &peer, &headers);
    let results: Vec<_> = m
        .search(&q.q, search_limit(q.limit), q.archived.unwrap_or(true))
        .into_iter()
        .filter(|r| m.may_read(&caller, &r.agent_id).is_ok())
        .collect();
    to_json(json!({"query": q.q, "results": results}))
}

async fn prompts(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    super::may_read(&m, &peer, &headers, &id)?;
    let (epoch, prompts) = m.prompts(&id)?;
    to_json(json!({"epoch": epoch, "prompts": prompts}))
}

async fn detach(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    m.may_touch(&who(&m, &peer, &headers), &id)?;
    to_json(m.detach(&id)?)
}

/// The chats `id` is linked with (manager/orch.rs): both sides see the same link.
async fn list_peers(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    let peers = m.list_peers(&who(&m, &peer, &headers), &id)?;
    to_json(json!({"peers": peers}))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkBody {
    peer_id: Option<String>,
}

async fn link_peer(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<LinkBody>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    let peer_id = m.resolve(&required(body.peer_id, "peerId")?)?;
    let peers = m.link_peer(&who(&m, &peer, &headers), &id, &peer_id)?;
    to_json(json!({"peers": peers}))
}

async fn unlink_peer(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path((id, peer_id)): Path<(String, String)>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    let peer_id = m.resolve(&peer_id)?;
    let peers = m.unlink_peer(&who(&m, &peer, &headers), &id, &peer_id)?;
    to_json(json!({"peers": peers}))
}

/// What the owner carries from one chat to another: the message, optionally the last reply
/// with it, and whether the two go on talking on their own afterwards.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayBody {
    #[serde(alias = "toAgentId")]
    to_id: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default = "yes")]
    include_last_reply: bool,
    #[serde(default)]
    link_peers: bool,
}

fn yes() -> bool {
    true
}

/// A body field the call cannot do without.
fn required(value: Option<String>, what: &str) -> Result<String, ApiError> {
    value.filter(|v| !v.trim().is_empty()).ok_or_else(|| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST".into(),
            format!("{what} is required"),
        )
    })
}

async fn relay(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RelayBody>,
) -> ApiResult {
    let from = m.resolve(&id)?;
    let to = m.resolve(&required(body.to_id, "toId")?)?;
    let caller = who(&m, &peer, &headers);
    let message_id = m.relay_message(
        &caller,
        &from,
        &to,
        body.message.as_deref().unwrap_or_default(),
        body.include_last_reply,
        body.link_peers,
    )?;
    to_json(json!({
        "messageId": message_id,
        "fromId": from,
        "toId": to,
        "fromAgentId": from,
        "toAgentId": to,
        "linked": m.is_peer_of(&from, &to)
    }))
}

#[derive(Default)]
struct Totals {
    agents: u64,
    running: u64,
    input: f64,
    cached: f64,
    output: f64,
    cost: f64,
}

/// Token use of the agents' last turns, by provider, and the schedules by status. Only
/// over the agents the caller may read: an agent's spend is part of what it did.
async fn usage(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
) -> ApiResult {
    let caller = who(&m, &peer, &headers);
    let mut by: BTreeMap<String, Totals> = BTreeMap::new();
    let mut since: Option<String> = None;
    for a in m.snapshots(true) {
        if m.may_read(&caller, &a.id).is_err() {
            continue;
        }
        let t = by.entry(a.provider.clone()).or_default();
        t.agents += 1;
        if matches!(a.status, AgentStatus::Running | AgentStatus::Initializing) {
            t.running += 1;
        }
        if let Some(u) = &a.last_usage {
            let f =
                |n: &Option<serde_json::Number>| n.as_ref().and_then(|n| n.as_f64()).unwrap_or(0.0);
            t.input += f(&u.input_tokens);
            t.cached += f(&u.cached_input_tokens);
            t.output += f(&u.output_tokens);
            t.cost += f(&u.total_cost_usd);
        }
        if since.as_ref().is_none_or(|s| a.created_at < *s) {
            since = Some(a.created_at.clone());
        }
    }
    let providers: Vec<Value> = by
        .into_iter()
        .map(|(p, t)| {
            json!({"provider": p, "agents": t.agents, "running": t.running, "inputTokens": t.input, "cachedInputTokens": t.cached,
                   "outputTokens": t.output, "totalCostUsd": (t.cost * 10_000.0).round() / 10_000.0})
        })
        .collect();
    let schedules: Vec<_> = m
        .schedules()
        .into_iter()
        .filter(|s| may_read_schedule(&caller, s))
        .collect();
    let count = |st: ScheduleStatus| schedules.iter().filter(|s| s.status == st).count();
    to_json(json!({
        "providers": providers,
        "schedules": {"active": count(ScheduleStatus::Active), "paused": count(ScheduleStatus::Paused), "completed": count(ScheduleStatus::Completed)},
        "since": since,
    }))
}

#[cfg(test)]
mod tests {
    use lucina_agents::schedule::{Cadence, NewAgentConfig, Target};

    use super::*;

    fn made_by(created_by: &str) -> Schedule {
        Schedule {
            id: "sc-1".into(),
            name: None,
            prompt: "check CI".into(),
            cadence: Cadence::Every { every_ms: 60_000 },
            target: Target::NewAgent {
                config: NewAgentConfig::default(),
            },
            status: ScheduleStatus::Active,
            created_at: "2026-12-21T00:00:00Z".into(),
            updated_at: "2026-12-21T00:00:00Z".into(),
            next_run_at: None,
            last_run_at: None,
            paused_at: None,
            expires_at: None,
            max_runs: None,
            runs: Vec::new(),
            labels: BTreeMap::new(),
            created_by: created_by.into(),
        }
    }

    #[test]
    fn a_schedule_is_read_by_the_owner_or_by_the_origin_that_made_it() {
        let token = made_by("mcp:tok_a");
        assert!(
            may_read_schedule(&Caller::Owner("local".into()), &token),
            "the owner sees every schedule"
        );
        assert!(may_read_schedule(&Caller::Mcp("mcp:tok_a".into()), &token));
        for other in [
            Caller::Mcp("mcp:tok_b".into()),
            Caller::Agent("ag-1".into()),
            Caller::Service,
            Caller::Unknown,
        ] {
            assert!(
                !may_read_schedule(&other, &token),
                "{other:?} reads a schedule it did not make"
            );
        }
        // The owner's own schedule is nobody else's, and an agent sees only what it made.
        let home = made_by("local");
        assert!(may_read_schedule(&Caller::Owner("device-1".into()), &home));
        assert!(!may_read_schedule(&Caller::Unknown, &home));
        assert!(!may_read_schedule(&Caller::Agent("ag-1".into()), &home));
        let child = made_by("agent:ag-1");
        assert!(may_read_schedule(&Caller::Agent("ag-1".into()), &child));
        assert!(!may_read_schedule(&Caller::Agent("ag-2".into()), &child));
    }

    #[test]
    fn a_search_limit_is_agentd_s_and_not_the_caller_s() {
        assert_eq!(search_limit(None), DEFAULT_SEARCH_LIMIT);
        assert_eq!(
            search_limit(Some(5)),
            5,
            "asking for less is the caller's own"
        );
        assert_eq!(search_limit(Some(0)), 1, "never the whole table");
        assert_eq!(search_limit(Some(100)), 100);
        assert_eq!(search_limit(Some(101)), MAX_SEARCH_LIMIT);
        assert_eq!(search_limit(Some(usize::MAX)), MAX_SEARCH_LIMIT);
    }
}
