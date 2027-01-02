//! The daemon's JSON API, served on the unix socket (and optional loopback TCP).
//! secretary-server will proxy it as `/v1/agents/*` (phase 7).
//!
//! | Method | Path | Body / query | Returns |
//! |---|---|---|---|
//! | GET | `/health` | | `{ok, version}` |
//! | GET | `/providers` | | provider infos, each with its breaker state and what the provider watch knows |
//! | GET | `/routing?kind=&cwd=` | | who would get the work now and why not the others ([`crate::router`]) |
//! | GET | `/providers/watch` | | everything the provider watch holds: outages, who asked, its settings |
//! | GET | `/providers/watch/log` | | the last outs and backs, newest last |
//! | POST | `/providers/{id}/watch` | | `{provider, watching}` — the caller is told when it is back |
//! | POST | `/providers/{id}/ask` | | the answer of a question asked now (owner) |
//! | POST | `/agents` | create request | snapshot |
//! | GET | `/agents` | `?archived=true` | `{agents: [snapshot]}` |
//! | GET | `/agents/items` | `?archived=true` | `{agents: [list item]}` |
//! | GET | `/agents/summary` | | `{running, queued, lane, sessions, partial, at}` (lane runs and agent sessions counted together) |
//! | GET | `/agents/{id}` | id or unique prefix | snapshot |
//! | PATCH | `/agents/{id}` | `{title}` | snapshot |
//! | POST | `/agents/{id}/send` | `{prompt, activeTurnBehavior}` | `{disposition}` |
//! | POST | `/agents/{id}/stop` | | `{agentId, stopped}` |
//! | POST | `/agents/archive` | `{targets, lead?, repo?, ended?, olderThan?, dryRun?, force?}` | shelf report (one pass) |
//! | POST | `/agents/unarchive` | `{targets, lead?, repo?, ended?, olderThan?, dryRun?}` | shelf report (one pass) |
//! | POST | `/agents/{id}/archive` | | `{agentId, archivedAt}` |
//! | POST | `/agents/{id}/unarchive` | | snapshot |
//!
//! Agent ids are UUIDs (`Uuid::new_v4`), so no agent can have the id `left`, `resume`, `archive` or `unarchive`.
//! | DELETE | `/agents/{id}` | | `{agentId, deleted}` |
//! | POST | `/agents/{id}/wait` | `?timeoutMs=` (0 = none) | wait result |
//! | GET | `/agents/{id}/timeline` | `?afterSeq=&limit=` (`&subagent=<id>`: that provider subagent's, see below) | `{epoch, rows, nextSeq}` |
//! | GET | `/agents/{id}/provider-subagents` | | `{agentId, subagents: [descriptor]}` |
//! | GET | `/agents/{id}/provider-subagents/{subId}` | id or unique prefix | descriptor |
//! | GET | `/agents/{id}/provider-subagents/{subId}/timeline` | `?afterSeq=&limit=&direction=after\|tail` | `{agentId, subagentId, provider, direction, epoch, rows, nextSeq, window, hasOlder, hasNewer, subagent}` |
//! | POST | `/agents/{id}/permissions/{requestId}` | permission response | `{agentId, requestId, behavior}` |
//! | GET | `/permissions` | `?all=true` | `{permissions: [view]}` (agent and external) |
//! | POST | `/permissions` | external request | view |
//! | GET | `/permissions/auto` | | `{enabled, updatedAt?}` (approve-all switch) |
//! | POST | `/permissions/auto` | `{enabled}` | `{enabled, approved, updatedAt?}` (local socket only) |
//! | GET | `/permissions/{id}` | `?waitMs=` (long-poll, up to 120 s) | view |
//! | POST | `/permissions/{id}` | `{behavior, message}` | view |
//! | GET | `/stream` | `Last-Event-ID` (or `?lastEventId=`) | SSE of numbered bus events, resumable |
//! | POST | `/agents/{id}/events` | `{events: [StreamEvent]}` | `{agentId, applied}` (external agents, owner device only) |
//! | POST | `/agents/{id}/commands/{commandId}/ack` | | `{agentId, commandId, acked}` (owner device only) |
//! | GET | `/commands` | | `{commands: [AgentCommand]}` waiting for the calling device |
//!
//! The stream: every event has an `id:` (see [`crate::journal`]). A client that
//! reconnects with `Last-Event-ID` gets the kept events after it, or `event:
//! stream.reset` when it fell too far behind. `agent_command` events go only to the
//! device that owns the agent; a device that connects without `Last-Event-ID` first
//! gets its waiting commands (without ids).
//!
//! Projects, workspaces, diffs, files and checkout operations: [`workspaces`].
//! Terminals, scripts and the service proxy: [`terminals`].
//! Schedules, heartbeats, search, prompts, detach and usage: [`orch`].
//! Rewind and fork (with chat-history context): [`rewind`].
//! The Homelab service catalog (project tree, health, impact, drift): [`catalog`].
//! Tasks, the merge and deploy queue, device leases and the board: [`pipeline`].
//! Installs on leased devices (the iPhone) and test-run grants: [`devices`].
//! Work jobs that run through `lane`: [`work`].
//! Identifiers of runs, changes, versions and findings: [`ids`].
//!
//! A process an agent started acts as that agent ([`Caller::Agent`]): its `create`
//! makes a subagent (depth-limited, supervised), its `send` is a queued agent message,
//! and it may stop, archive, rename or delete only its own subagents.
//!
//! Answers and external requests check the caller ([`crate::peer`]): only the owner
//! answers, never an MCP token or a process an agent started.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use lucina_agents::external::EventsBody;
use lucina_agents::stream::Resume;
use lucina_agents::worktree_guard::OWNER_OVERRIDE_LABEL;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use lucina_agents::permission_gate::{Origin, Verdict};
use lucina_agents::PermissionResponse;

use crate::journal::{Sequenced, Subscription};
use crate::manager::{
    ActiveTurnBehavior, Caller, CreateRequest, ExternalRequest, Manager, ManagerError,
    ResumeRequest, SubagentDirection, Trip,
};
use crate::peer::{self, origin, Peer};
use crate::workspaces::WsError;

mod catalog;
mod devices;
mod ids;
mod orch;
mod pipeline;
mod rewind;
mod sessions;
pub mod terminals;
mod work;
mod workspaces;

pub struct ApiError(StatusCode, String, String);

impl From<ManagerError> for ApiError {
    fn from(e: ManagerError) -> Self {
        let status = match e {
            ManagerError::NotFound(_) => StatusCode::NOT_FOUND,
            ManagerError::Ambiguous(_)
            | ManagerError::Invalid(_)
            | ManagerError::UnknownProvider(_) => StatusCode::BAD_REQUEST,
            ManagerError::Lifecycle(_) => StatusCode::CONFLICT,
            ManagerError::Provider(_) => StatusCode::BAD_GATEWAY,
            ManagerError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
            ManagerError::Forbidden(_) => StatusCode::FORBIDDEN,
            ManagerError::PermissionNotFound(_) => StatusCode::NOT_FOUND,
            ManagerError::AlreadyAnswered(_) => StatusCode::CONFLICT,
            ManagerError::Expired(_) => StatusCode::GONE,
            ManagerError::Unconfirmed(_) => StatusCode::GATEWAY_TIMEOUT,
            ManagerError::Workspace(WsError::NotFound(_)) => StatusCode::NOT_FOUND,
            ManagerError::Workspace(WsError::Invalid(_)) => StatusCode::BAD_REQUEST,
            ManagerError::Workspace(WsError::Git(_)) => StatusCode::BAD_GATEWAY,
            ManagerError::Workspace(WsError::Store(_)) => StatusCode::INTERNAL_SERVER_ERROR,
            ManagerError::Guard(_) => StatusCode::FORBIDDEN,
            ManagerError::NotOwner(_) => StatusCode::FORBIDDEN,
            ManagerError::CommandNotFound(_) => StatusCode::NOT_FOUND,
            ManagerError::CommandExpired(_) => StatusCode::GONE,
            ManagerError::DelegationDepth(_)
            | ManagerError::NotYourAgent(_)
            | ManagerError::ScheduleForbidden(_) => StatusCode::FORBIDDEN,
            ManagerError::ScheduleNotFound(_) | ManagerError::SubagentNotFound(_) => {
                StatusCode::NOT_FOUND
            }
            ManagerError::ScheduleConflict(_) => StatusCode::CONFLICT,
            ManagerError::RewindUnsupported(_) => StatusCode::UNPROCESSABLE_ENTITY,
            ManagerError::RewindTargetNotFound(_) => StatusCode::NOT_FOUND,
            ManagerError::RewindForbidden(_) => StatusCode::FORBIDDEN,
            ManagerError::ForkBoundary(_) | ManagerError::Busy(_) => StatusCode::CONFLICT,
            ManagerError::CodexNotAllowed(_) => StatusCode::FORBIDDEN,
            ManagerError::JunoToolRefused(_) => StatusCode::FORBIDDEN,
            ManagerError::WorkNotFound(_) | ManagerError::IdNotFound(_) => StatusCode::NOT_FOUND,
            ManagerError::TooManyAgents(_) => StatusCode::TOO_MANY_REQUESTS,
            ManagerError::ProviderUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
        };
        ApiError(status, e.code().to_string(), e.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(json!({"error": {"code": self.1, "message": self.2}})),
        )
            .into_response()
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

fn to_json<T: serde::Serialize>(v: T) -> ApiResult {
    serde_json::to_value(v).map(Json).map_err(|e| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "SERIALIZE".into(),
            e.to_string(),
        )
    })
}

pub fn router(manager: Manager) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/left", get(left))
        .route("/providers", get(providers))
        .route("/providers/watch", get(provider_watch))
        .route("/providers/watch/log", get(provider_watch_log))
        .route("/providers/{id}/clear", post(clear_provider))
        .route("/providers/{id}/watch", post(watch_provider))
        .route("/providers/{id}/ask", post(ask_provider))
        .route("/capabilities", get(capabilities))
        .route("/routing", get(routing))
        .route("/agents", get(list).post(create))
        .route("/agents/items", get(items))
        .route("/agents/summary", get(summary))
        .route("/agents/resume", post(resume))
        .route("/agents/{id}", get(inspect).delete(delete).patch(rename))
        .route("/agents/{id}/events", post(post_events))
        .route("/agents/{id}/commands/{command_id}/ack", post(ack_command))
        .route("/commands", get(commands))
        .route("/agents/{id}/send", post(send))
        .route("/agents/{id}/stop", post(stop))
        .route("/agents/archive", post(archive_many))
        .route("/agents/unarchive", post(unarchive_many))
        .route("/agents/{id}/archive", post(archive))
        .route("/agents/{id}/unarchive", post(unarchive))
        .route("/agents/{id}/wait", post(wait))
        .route("/agents/{id}/timeline", get(timeline))
        .route("/agents/{id}/provider-subagents", get(provider_subagents))
        .route(
            "/agents/{id}/provider-subagents/{sub}",
            get(provider_subagent),
        )
        .route(
            "/agents/{id}/provider-subagents/{sub}/timeline",
            get(provider_subagent_timeline),
        )
        .route(
            "/agents/{id}/permissions/{request_id}",
            post(respond_permission),
        )
        .route("/permissions", get(permissions).post(request_permission))
        .route(
            "/permissions/auto",
            get(permission_auto_status).post(set_permission_auto),
        )
        .route("/permissions/{id}", get(permission).post(answer_permission))
        .route("/stream", get(stream))
        .merge(workspaces::routes())
        .merge(sessions::routes())
        .merge(terminals::routes())
        .merge(orch::routes())
        .merge(rewind::routes())
        .merge(catalog::routes())
        .merge(pipeline::routes())
        .merge(devices::routes())
        .merge(work::routes())
        .merge(ids::routes())
        // Last, so it sees every request (`Host: <label>.localhost` goes to that service).
        .layer(axum::middleware::from_fn_with_state(
            manager.clone(),
            terminals::host_proxy,
        ))
        .with_state(manager)
}

async fn health() -> Json<Value> {
    Json(json!({"ok": true, "version": env!("CARGO_PKG_VERSION")}))
}

async fn resume(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(body): Json<ResumeRequest>,
) -> ApiResult {
    let caller = who(&m, &peer, &headers);
    to_json(m.resume(&caller, body).await?)
}

async fn left(
    State(m): State<Manager>,
    Query(q): Query<crate::manager::LeftQuery>,
) -> ApiResult {
    to_json(m.left(q).await)
}

/// The breaker of one provider (`manager/breaker.rs`): open while it is tripped.
fn breaker_state(trip: Option<&Trip>) -> Value {
    let Some(t) = trip else {
        return json!({ "state": "closed" });
    };
    let mut v = json!({
        "state": "open",
        "reason": t.reason,
        "detail": t.detail,
        "since": t.since,
    });
    if let Some(u) = &t.until {
        v["until"] = json!(u);
    }
    v
}

/// `GET /providers`: a JSON array (as it has always been), each entry the provider's info, its
/// breaker state, and the availability facts `GET /capabilities` reports for it.
async fn providers(State(m): State<Manager>) -> ApiResult {
    let trips = m.tripped_providers();
    let watch = m.provider_watch();
    let cap = m.capabilities().await;
    let caps = cap["providers"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::new();
    for p in m.providers() {
        let mut v = serde_json::to_value(&p).unwrap_or_else(|_| json!({}));
        if let Some(obj) = v.as_object_mut() {
            obj.insert("breaker".into(), breaker_state(trips.get(&p.id)));
            if let Some(w) = watch.get(&p.id) {
                obj.insert("watch".into(), w.clone());
            }
            if let Some(c) = caps
                .iter()
                .find(|c| c["id"].as_str() == Some(p.id.as_str()))
            {
                for k in [
                    "availabilityStatus",
                    "executablePath",
                    "mcpSupported",
                    "activeAgents",
                    "maxConcurrent",
                ] {
                    if let Some(val) = c.get(k) {
                        obj.insert(k.into(), val.clone());
                    }
                }
            }
            if p.id == crate::providers::antigravity::ID {
                if let Ok(view) = m.antigravity_accounts_view() {
                    obj.insert(
                        "accountsSummary".into(),
                        json!({
                            "freeNow": view.summary.free_now,
                            "signedIn": view.summary.signed_in,
                            "total": view.summary.total,
                            "earliestRenewal": view.summary.earliest_renewal,
                        }),
                    );
                }
            }
        }
        out.push(v);
    }
    to_json(out)
}

/// `GET /capabilities`: what the daemon can do right now (see [`crate::capabilities`]), each provider
/// with what the provider watch knows about it (VS-C130).
async fn capabilities(State(m): State<Manager>) -> ApiResult {
    let mut cap = m.capabilities().await;
    let watch = m.provider_watch();
    if let Some(list) = cap.get_mut("providers").and_then(Value::as_array_mut) {
        for c in list.iter_mut() {
            let known = c
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| watch.get(id));
            if let Some(w) = known {
                if let Some(obj) = c.as_object_mut() {
                    obj.insert("watch".into(), w.clone());
                }
            }
        }
    }
    to_json(cap)
}

#[derive(Deserialize)]
struct RoutingQuery {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    cwd: String,
}

/// `GET /routing` (`lagent route`): the agents for a kind of work, best first, each with its reason.
async fn routing(State(m): State<Manager>, Query(q): Query<RoutingQuery>) -> ApiResult {
    let kind = crate::router::Kind::parse(&q.kind).ok_or_else(|| {
        ManagerError::Invalid(format!(
            "unknown kind of work \"{}\" ({})",
            q.kind,
            crate::router::Kind::NAMES
        ))
    })?;
    to_json(m.routing_view(kind, &q.cwd))
}

/// `GET /providers/watch` (`lagent providers watch` with no provider): everything the watch holds.
async fn provider_watch(State(m): State<Manager>) -> ApiResult {
    to_json(m.watch_snapshot())
}

/// `GET /providers/watch/log` (`lagent providers log`): the last outs and backs with their times.
async fn provider_watch_log(State(m): State<Manager>) -> ApiResult {
    to_json(Value::Array(m.watch_log()))
}

/// `POST /providers/{id}/watch` (`lagent providers watch <p>`): the caller wants the notice when it
/// is back, in its own session.
async fn watch_provider(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let agent = match who(&m, &peer, &headers) {
        Caller::Agent(me) => Some(me),
        _ => None,
    };
    to_json(m.add_provider_watcher(&id, agent.as_deref()))
}

/// `POST /providers/{id}/ask` (`lagent providers ask <p>`): ask the provider now, on the same
/// cheapest question the watch uses.
async fn ask_provider(
    State(m): State<Manager>,
    ConnectInfo(_peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    if !who(&m, &_peer, &headers).is_owner() {
        return Err(
            ManagerError::Forbidden("Only the owner asks a provider directly".into()).into(),
        );
    }
    to_json(m.ask_provider_now(&id).await)
}

/// `POST /providers/{id}/clear` (`lagent providers clear <provider>`): the owner lets agents start
/// for a provider whose breaker tripped (see `manager/breaker.rs`).
async fn clear_provider(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    if !who(&m, &peer, &headers).is_owner() {
        return Err(
            ManagerError::Forbidden("Only the owner clears a provider's breaker".into()).into(),
        );
    }
    let cleared = m.clear_provider(&id);
    to_json(json!({"provider": id, "cleared": cleared}))
}

#[derive(Deserialize, Default)]
struct ListQuery {
    #[serde(default)]
    archived: bool,
}

async fn list(State(m): State<Manager>, Query(q): Query<ListQuery>) -> ApiResult {
    to_json(json!({"agents": m.snapshots(q.archived)}))
}

async fn items(State(m): State<Manager>, Query(q): Query<ListQuery>) -> ApiResult {
    let modes = m.agent_modes(q.archived);
    let agents: Vec<Value> = m
        .list(q.archived)
        .into_iter()
        .map(|item| {
            let mode = modes.get(&item.id).cloned();
            let mut v = serde_json::to_value(item).unwrap_or_else(|_| json!({}));
            if let (Some(mode_id), Some(obj)) = (mode, v.as_object_mut()) {
                obj.insert("modeId".into(), json!(mode_id));
            }
            v
        })
        .collect();
    to_json(json!({"agents": agents}))
}

/// What runs now, counted once: `lane` runs and agent sessions together.
async fn summary(State(m): State<Manager>) -> ApiResult {
    to_json(m.counts().await)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    #[serde(flatten)]
    req: CreateRequest,
    /// The calling agent hears when the child's run ends (default: yes for an agent).
    #[serde(default)]
    notify_on_finish: Option<bool>,
}

/// An owner's text that looks like an agent envelope is quoted as the owner's
/// (Paseo `prepareAgentMessage`), so nobody can pose as an agent or a schedule.
pub(super) fn quote(text: String) -> String {
    lucina_agents::envelope::quote_reserved(&text, &uuid::Uuid::new_v4().to_string())
}

/// Whose word a create may take about its directory. `allow_main_checkout` is honoured for the owner
/// alone, and the label recording it is written from what survived that test rather than from the body:
/// a caller can neither keep an override it was not given nor claim one it was, and the run's record
/// then says what this route allowed — which is exactly what a quota hand-off reads before it lets a
/// continuation edit there (`manager/handoff.rs`).
fn owner_override(origin: &Origin, req: &mut CreateRequest) {
    if req.allow_main_checkout && !matches!(origin, Origin::Local | Origin::OwnerDevice) {
        req.allow_main_checkout = false;
    }
    req.labels.remove(OWNER_OVERRIDE_LABEL);
    if req.allow_main_checkout {
        req.labels.insert(OWNER_OVERRIDE_LABEL.into(), "1".into());
    }
}

async fn create(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(body): Json<CreateBody>,
) -> ApiResult {
    let CreateBody {
        mut req,
        notify_on_finish,
    } = body;
    // Only the owner may run an agent in a main checkout (worktree guard), and only agentd may say
    // that they did.
    let origin = caller(&m, &peer, &headers);
    owner_override(&origin, &mut req);
    // An external agent belongs to the device registering it, never to a body field.
    req.owner_device_id = peer::device(origin, &headers);
    // Set here from the origin, never from a body field: only such a run alerts him when it finishes.
    req.labels.remove(crate::manager::STARTED_ON_DEVICE_LABEL);
    if origin == Origin::OwnerDevice {
        req.labels.insert(
            crate::manager::STARTED_ON_DEVICE_LABEL.into(),
            "true".into(),
        );
    }
    req.prompt = req.prompt.map(quote);
    let caller = who(&m, &peer, &headers);
    // The create caps count by this identity; never from the body.
    req.created_by = Some(caller.origin());
    let notify = m.prepare_create(&caller, &mut req)? && notify_on_finish.unwrap_or(true);
    let prompted = req.prompt.as_deref().is_some_and(|p| !p.trim().is_empty());
    let snap = m.create(req).await?;
    if let (Caller::Agent(parent), true) = (&caller, notify) {
        m.subscribe_finish(parent, &snap.id, prompted);
    }
    to_json(snap)
}

/// Who is calling, with the agent behind an agent's process.
pub(super) fn who(m: &Manager, peer: &Peer, headers: &HeaderMap) -> Caller {
    let origin = caller(m, peer, headers);
    let header = headers
        .get(peer::ORIGIN_HEADER)
        .and_then(|v| v.to_str().ok());
    let agent = if origin == Origin::Agent {
        m.calling_agent(peer.pid)
    } else {
        None
    };
    Caller::from_origin(origin, header, agent)
}

async fn inspect(State(m): State<Manager>, Path(id): Path<String>) -> ApiResult {
    let id = m.resolve(&id)?;
    to_json(m.snapshot(&id)?)
}

/// The longest timeline one request returns: `limit` is the client's, but a client that
/// asks for everything must not get the whole history of a long-lived agent at once.
const MAX_TIMELINE_LIMIT: usize = 2000;

/// The `limit` a timeline query means: `0` (all) and anything above the cap become the cap.
fn timeline_limit(limit: usize) -> usize {
    if limit == 0 || limit > MAX_TIMELINE_LIMIT {
        MAX_TIMELINE_LIMIT
    } else {
        limit
    }
}

/// A read of one agent's private data: its timeline, prompts, permission requests and
/// provider subagents, and waiting on it. What a run was told and what it answered is the
/// owner's; an agent reads itself and its children; an MCP token the runs it started; a
/// caller agentd cannot place nothing.
fn may_read(m: &Manager, peer: &Peer, headers: &HeaderMap, id: &str) -> Result<(), ApiError> {
    Ok(m.may_read(&who(m, peer, headers), id)?)
}

#[derive(Deserialize)]
struct RenameBody {
    title: String,
}

async fn rename(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RenameBody>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    m.may_touch(&who(&m, &peer, &headers), &id)?;
    to_json(m.rename(&id, &body.title)?)
}

fn device_of(m: &Manager, peer: &Peer, headers: &HeaderMap) -> Option<String> {
    peer::device(caller(m, peer, headers), headers)
}

async fn post_events(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<EventsBody>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    let applied = m
        .post_events(&id, device_of(&m, &peer, &headers).as_deref(), body.events)
        .await?;
    to_json(json!({"agentId": id, "applied": applied}))
}

async fn ack_command(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path((id, command_id)): Path<(String, String)>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    m.ack_command(&id, &command_id, device_of(&m, &peer, &headers).as_deref())?;
    to_json(json!({"agentId": id, "commandId": command_id, "acked": true}))
}

async fn commands(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
) -> ApiResult {
    to_json(json!({"commands": m.pending_commands(device_of(&m, &peer, &headers).as_deref())?}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendBody {
    prompt: String,
    #[serde(default)]
    active_turn_behavior: ActiveTurnBehavior,
    /// From an agent: hear when the recipient's run ends (default: yes for a subagent).
    #[serde(default)]
    notify_on_finish: Option<bool>,
}

async fn send(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SendBody>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    match who(&m, &peer, &headers) {
        Caller::Agent(from) => {
            if body.prompt.trim().is_empty() {
                return Err(ManagerError::Invalid("A prompt is required".into()).into());
            }
            m.may_message(&from, &id)?;
            let notify = body.notify_on_finish.unwrap_or(true) && m.is_child_of(&id, &from);
            let message_id = m.send_from_agent(&from, &id, &body.prompt, notify)?;
            to_json(
                json!({"agentId": id, "disposition": crate::manager::Disposition::Queued, "deliveryStatus": "queued", "messageId": message_id}),
            )
        }
        _ => {
            let disposition = m
                .send(&id, &quote(body.prompt), body.active_turn_behavior)
                .await?;
            to_json(json!({"agentId": id, "disposition": disposition}))
        }
    }
}

async fn stop(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    m.may_touch(&who(&m, &peer, &headers), &id)?;
    let stopped = m.stop(&id).await?;
    to_json(json!({"agentId": id, "stopped": stopped}))
}

async fn archive_many(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(body): Json<crate::manager::ShelfRequest>,
) -> ApiResult {
    let caller = who(&m, &peer, &headers);
    to_json(m.archive_many(&caller, body).await?)
}

async fn unarchive_many(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(body): Json<crate::manager::ShelfRequest>,
) -> ApiResult {
    let caller = who(&m, &peer, &headers);
    to_json(m.unarchive_many(&caller, body).await?)
}

async fn archive(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    m.may_touch(&who(&m, &peer, &headers), &id)?;
    let archived_at = m.archive(&id).await?;
    to_json(json!({"agentId": id, "archivedAt": archived_at}))
}

async fn unarchive(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    m.may_touch(&who(&m, &peer, &headers), &id)?;
    to_json(m.unarchive(&id)?)
}

async fn delete(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    m.may_touch(&who(&m, &peer, &headers), &id)?;
    m.delete(&id).await?;
    to_json(json!({"agentId": id, "deleted": true}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WaitQuery {
    #[serde(default)]
    timeout_ms: u64,
    /// Also wait for the finished-run gate.
    #[serde(default)]
    gate: bool,
}

/// A `wait` may not block a daemon worker forever: `timeoutMs` is clamped to this, and a
/// missing or `0` one is this too (never an unbounded wait).
const MAX_WAIT_MS: u64 = 300_000;

async fn wait(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<WaitQuery>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    may_read(&m, &peer, &headers, &id)?;
    let ms = if q.timeout_ms == 0 {
        MAX_WAIT_MS
    } else {
        q.timeout_ms.min(MAX_WAIT_MS)
    };
    let timeout = Duration::from_millis(ms);
    to_json(m.wait(&id, Some(timeout), q.gate).await?)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TimelineQuery {
    #[serde(default)]
    after_seq: u64,
    #[serde(default)]
    limit: usize,
    /// A provider subagent of the agent (id or unique prefix): its timeline, as
    /// `/provider-subagents/{subId}/timeline` returns it.
    #[serde(default)]
    subagent: Option<String>,
    #[serde(default)]
    direction: Option<String>,
}

fn direction(q: &TimelineQuery) -> Result<SubagentDirection, ManagerError> {
    match q.direction.as_deref() {
        None | Some("after") => Ok(SubagentDirection::After),
        Some("tail") => Ok(SubagentDirection::Tail),
        Some(other) => Err(ManagerError::Invalid(format!(
            "Unknown timeline direction: {other} (after or tail)"
        ))),
    }
}

async fn timeline(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<TimelineQuery>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    may_read(&m, &peer, &headers, &id)?;
    let limit = timeline_limit(q.limit);
    if let Some(sub) = &q.subagent {
        return to_json(m.provider_subagent_timeline(
            &id,
            sub,
            direction(&q)?,
            q.after_seq,
            limit,
        )?);
    }
    let (epoch, rows) = m.timeline(&id, q.after_seq, limit)?;
    let next_seq = rows.last().map(|r| r.seq).unwrap_or(q.after_seq);
    to_json(json!({"epoch": epoch, "rows": rows, "nextSeq": next_seq}))
}

async fn provider_subagents(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    may_read(&m, &peer, &headers, &id)?;
    to_json(json!({"agentId": id, "subagents": m.provider_subagents(&id)?}))
}

async fn provider_subagent(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path((id, sub)): Path<(String, String)>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    may_read(&m, &peer, &headers, &id)?;
    to_json(m.provider_subagent(&id, &sub)?)
}

async fn provider_subagent_timeline(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path((id, sub)): Path<(String, String)>,
    Query(q): Query<TimelineQuery>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    may_read(&m, &peer, &headers, &id)?;
    to_json(m.provider_subagent_timeline(
        &id,
        &sub,
        direction(&q)?,
        q.after_seq,
        timeline_limit(q.limit),
    )?)
}

pub(super) fn caller(m: &Manager, peer: &Peer, headers: &HeaderMap) -> Origin {
    origin(peer, headers, &m.provider_pids())
}

async fn respond_permission(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path((id, request_id)): Path<(String, String)>,
    Json(response): Json<PermissionResponse>,
) -> ApiResult {
    let id = m.resolve(&id)?;
    let who = caller(&m, &peer, &headers);
    let behavior = match response {
        PermissionResponse::Allow { .. } => "allow",
        PermissionResponse::Deny { .. } => "deny",
    };
    m.respond_permission(&id, &request_id, response, who)
        .await?;
    to_json(json!({"agentId": id, "requestId": request_id, "behavior": behavior}))
}

#[derive(Deserialize, Default)]
struct PermissionsQuery {
    #[serde(default)]
    all: bool,
}

async fn permissions(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Query(q): Query<PermissionsQuery>,
) -> ApiResult {
    let caller = who(&m, &peer, &headers);
    let views: Vec<_> = m
        .permissions(q.all)
        .into_iter()
        .filter(|v| match &v.agent_id {
            // A pending request of nobody's agent: the owner's and the service's view only.
            None => matches!(caller, Caller::Owner(_) | Caller::Service),
            Some(a) => m.may_read(&caller, a).is_ok(),
        })
        .collect();
    to_json(json!({"permissions": views}))
}

async fn request_permission(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(req): Json<ExternalRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let who = peer::requester(&peer, &headers, &m.provider_pids());
    let view = m.request_external(req, who)?;
    Ok((StatusCode::CREATED, to_json(view)?))
}

#[derive(Deserialize)]
struct ApproveAllBody {
    enabled: bool,
}

async fn permission_auto_status(State(m): State<Manager>) -> ApiResult {
    to_json(m.approve_all_status())
}

async fn set_permission_auto(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(body): Json<ApproveAllBody>,
) -> ApiResult {
    let who = caller(&m, &peer, &headers);
    let (state, approved) = m.set_approve_all(body.enabled, who).await?;
    let mut out = json!({
        "enabled": state.enabled,
        "approved": approved,
    });
    if let Some(updated_at) = state.updated_at {
        out["updatedAt"] = json!(updated_at);
    }
    to_json(out)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PermissionQuery {
    #[serde(default)]
    wait_ms: u64,
}

async fn permission(
    State(m): State<Manager>,
    Path(id): Path<String>,
    Query(q): Query<PermissionQuery>,
) -> ApiResult {
    if q.wait_ms == 0 {
        return to_json(m.permission(&id)?);
    }
    let timeout = Duration::from_millis(q.wait_ms.min(120_000));
    to_json(m.wait_permission(&id, timeout).await?)
}

#[derive(Deserialize)]
struct AnswerBody {
    behavior: Verdict,
    #[serde(default)]
    message: Option<String>,
}

async fn answer_permission(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<AnswerBody>,
) -> ApiResult {
    let who = caller(&m, &peer, &headers);
    to_json(m.answer_external(&id, body.behavior, body.message, who)?)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct StreamQuery {
    #[serde(default)]
    last_event_id: Option<String>,
}

const LAST_EVENT_ID: &str = "last-event-id";
const RESET_DATA: &str = r#"{"type":"stream.reset"}"#;

fn numbered(e: &Sequenced) -> SseEvent {
    SseEvent::default().id(e.id.to_string()).data(&e.data)
}

fn reset(id: u64) -> SseEvent {
    SseEvent::default()
        .event("stream.reset")
        .id(id.to_string())
        .data(RESET_DATA)
}

type Frames = mpsc::Sender<Result<SseEvent, Infallible>>;

async fn stream(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> Response {
    let device = device_of(&m, &peer, &headers);
    let last = headers
        .get(LAST_EVENT_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or(q.last_event_id);
    let sub = m.journal().subscribe(last.as_deref());
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(pump(m, sub, device, tx));
    Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// Feed one stream: the reset or replay, then live events in id order. A subscriber
/// that lags behind the bus catches up from the journal (or gets a reset).
async fn pump(m: Manager, sub: Subscription, device: Option<String>, tx: Frames) {
    let Subscription {
        resume,
        replay,
        last,
        mut live,
    } = sub;
    let visible = |e: &Sequenced| e.event.visible_to(device.as_deref());
    match resume {
        Resume::Reset => {
            if tx.send(Ok(reset(last))).await.is_err() {
                return;
            }
        }
        Resume::Live => {
            for c in m.pending_commands(device.as_deref()).unwrap_or_default() {
                let mut v = serde_json::to_value(&c).unwrap_or_default();
                v["type"] = json!("agent_command");
                if tx
                    .send(Ok(SseEvent::default().data(v.to_string())))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
        Resume::After(_) => {}
    }
    for e in replay.iter().filter(|e| visible(e)) {
        if tx.send(Ok(numbered(e))).await.is_err() {
            return;
        }
    }
    let mut sent = last;
    let mut closing = m.closing();
    loop {
        let next = tokio::select! {
            r = live.recv() => r,
            _ = tx.closed() => return,
            _ = closing.wait_for(|c| *c) => return,
        };
        let batch = match next {
            Ok(e) => vec![e],
            Err(RecvError::Lagged(_)) => match m.journal().since(sent) {
                Some(missed) => missed,
                None => {
                    sent = m.journal().last_id();
                    if tx.send(Ok(reset(sent))).await.is_err() {
                        return;
                    }
                    continue;
                }
            },
            Err(RecvError::Closed) => return,
        };
        for e in batch {
            if e.id <= sent {
                continue;
            }
            sent = e.id;
            if visible(&e) && tx.send(Ok(numbered(&e))).await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_breaker_state_is_closed_or_open_with_its_reason_since_and_reset_time() {
        assert_eq!(breaker_state(None), json!({"state": "closed"}));
        let auth = Trip {
            reason: "authentication".into(),
            detail: "Failed to authenticate".into(),
            since: "2026-11-19T10:00:00Z".into(),
            until: None,
        };
        let v = breaker_state(Some(&auth));
        assert_eq!(v["state"], "open");
        assert_eq!(v["reason"], "authentication");
        assert_eq!(v["detail"], "Failed to authenticate");
        assert_eq!(v["since"], "2026-11-19T10:00:00Z");
        assert!(v.get("until").is_none(), "{v}");
        let quota = Trip {
            reason: "quota".into(),
            until: Some("2026-11-19T11:00:00Z".into()),
            ..auth
        };
        assert_eq!(breaker_state(Some(&quota))["until"], "2026-11-19T11:00:00Z");
    }

    #[test]
    fn only_the_owner_leaves_a_directory_approval_behind() {
        let asked = || CreateRequest {
            allow_main_checkout: true,
            ..Default::default()
        };
        // The owner's word stands, and the record says so.
        for from in [Origin::Local, Origin::OwnerDevice] {
            let mut req = asked();
            owner_override(&from, &mut req);
            assert!(req.allow_main_checkout, "{from:?}");
            assert_eq!(
                req.labels.get(OWNER_OVERRIDE_LABEL),
                Some(&"1".to_string()),
                "{from:?}"
            );
        }
        // Everyone else is refused, whatever they put in the body — and nothing is written down that
        // a later hand-off could read as the owner having agreed.
        for from in [
            Origin::Agent,
            Origin::Mcp,
            Origin::Service,
            Origin::Policy,
            Origin::Unknown,
        ] {
            let mut req = asked();
            owner_override(&from, &mut req);
            assert!(!req.allow_main_checkout, "{from:?}");
            assert!(!req.labels.contains_key(OWNER_OVERRIDE_LABEL), "{from:?}");
        }
        // The label itself is agentd's: a caller that brings one has it removed, and one that asks for
        // nothing gets nothing written.
        let mut forged = CreateRequest {
            labels: [(OWNER_OVERRIDE_LABEL.to_string(), "1".to_string())].into(),
            ..Default::default()
        };
        owner_override(&Origin::Agent, &mut forged);
        assert!(!forged.allow_main_checkout);
        assert!(!forged.labels.contains_key(OWNER_OVERRIDE_LABEL));
        let mut plain = CreateRequest::default();
        owner_override(&Origin::Local, &mut plain);
        assert!(!plain.allow_main_checkout);
        assert!(!plain.labels.contains_key(OWNER_OVERRIDE_LABEL));
    }

    /// A timeline request names how much of the run it wants; the daemon decides how much it gets,
    /// including the `0` that used to mean "everything in memory".
    #[test]
    fn a_timeline_page_is_the_daemon_s_size() {
        assert_eq!(timeline_limit(0), MAX_TIMELINE_LIMIT, "`0` is not \"all\"");
        assert_eq!(timeline_limit(1), 1);
        assert_eq!(timeline_limit(50), 50);
        assert_eq!(timeline_limit(MAX_TIMELINE_LIMIT), MAX_TIMELINE_LIMIT);
        assert_eq!(timeline_limit(MAX_TIMELINE_LIMIT + 1), MAX_TIMELINE_LIMIT);
        assert_eq!(timeline_limit(usize::MAX), MAX_TIMELINE_LIMIT);
    }
}
