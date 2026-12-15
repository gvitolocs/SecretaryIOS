//! Work jobs: delegated worker runs that go through `lane` ([`crate::manager::work`]).
//!
//! | Method | Path | Body / query | Returns |
//! |---|---|---|---|
//! | POST | `/work` | `{lead, change, priority?, cost?, lane \| chain, workspace, verify?, expect?, title?, name?, session?, spec}` | job (owner; MCP only a qoder run in a managed worktree, no verify, no chain) |
//! | GET | `/work` | `?lead=&direct=&old=` | `{jobs, leads, warning}` |
//! | GET | `/work/{id}` | | job |
//! | POST | `/work/{id}/wait` | `{timeoutSecs}` | job (final, or current when the time is up) |
//! | POST | `/work/{id}/resume` | `{here?}` | job: a suspended run on its host again, or on nezopt with `here` (owner only) |
//!
//! `POST /work` also takes `host` and `timeoutSecs` (LA-C088): a Qoder run on another host.

use std::time::Duration;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use lucina_agents::permission_gate::Origin;
use serde::Deserialize;

use super::caller;
use super::pipeline::{allow, allow_mcp};
use super::{to_json, ApiResult};
use crate::manager::{Manager, StartWork};
use crate::peer::Peer;

/// The longest one wait call holds on; `lagent work wait` asks again after it. Three hours on
/// one connection is more than the socket is for: the wait is a poll, not a stream.
const WAIT_MAX_SECS: u64 = 300;

/// What one wait call gets: the time asked for, never more than [`WAIT_MAX_SECS`].
fn wait_cap(secs: Option<u64>) -> u64 {
    secs.unwrap_or(WAIT_MAX_SECS).min(WAIT_MAX_SECS)
}

pub fn routes() -> Router<Manager> {
    Router::new()
        .route("/work", get(list).post(start))
        .route("/work/{id}", get(show))
        .route("/work/{id}/logs", get(logs))
        .route("/work/{id}/wait", post(wait))
        .route("/work/{id}/resume", post(resume))
}

#[derive(Deserialize, Default)]
struct ResumeBody {
    #[serde(default)]
    here: bool,
    #[serde(default)]
    force: bool,
}

async fn resume(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<ResumeBody>>,
) -> ApiResult {
    allow(&m, &peer, &headers, false, "resume a work job")?;
    let (here, force) = body.map_or((false, false), |Json(b)| (b.here, b.force));
    to_json(m.work_resume(&id, here, force).await?)
}

async fn start(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(mut req): Json<StartWork>,
) -> ApiResult {
    if caller(&m, &peer, &headers) == Origin::Mcp {
        // An MCP start is narrowed before anything is written: no verify, no chain, the
        // free lane and a worktree agentd manages. Depth is checked by `allow_mcp`.
        allow_mcp(&m, &peer, &headers, false, "start a work job")?;
        m.mcp_work_check(&mut req).await?;
    } else {
        allow(&m, &peer, &headers, false, "start a work job")?;
    }
    to_json(m.work_start(req).await?)
}

#[derive(Deserialize, Default)]
struct ListQuery {
    #[serde(default)]
    lead: Option<String>,
    #[serde(default)]
    direct: Option<bool>,
    #[serde(default)]
    old: Option<bool>,
}

async fn list(State(m): State<Manager>, Query(q): Query<ListQuery>) -> ApiResult {
    let lead = q.lead.filter(|l| !l.is_empty());
    to_json(
        m.work_list(lead, q.direct.unwrap_or(true), q.old.unwrap_or(false))
            .await,
    )
}

async fn show(State(m): State<Manager>, Path(id): Path<String>) -> ApiResult {
    to_json(m.work_get(&id)?)
}

#[derive(Deserialize, Default)]
struct LogsQuery {
    #[serde(default)]
    tail: Option<usize>,
}

/// The tail of a work job's lane log (LA-C156): `?tail=` is the number of lines, capped at 1000.
/// A queued job with no log yet answers `text: ""`, not an error.
async fn logs(
    State(m): State<Manager>,
    Path(id): Path<String>,
    Query(q): Query<LogsQuery>,
) -> ApiResult {
    let tail = q.tail.unwrap_or(200).min(1000);
    to_json(m.work_logs(&id, tail).await?)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WaitBody {
    #[serde(default)]
    timeout_secs: Option<u64>,
}

async fn wait(
    State(m): State<Manager>,
    Path(id): Path<String>,
    body: Option<Json<WaitBody>>,
) -> ApiResult {
    let secs = wait_cap(body.and_then(|Json(b)| b.timeout_secs));
    to_json(m.work_wait(&id, Duration::from_secs(secs)).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_wait_call_holds_the_connection_for_minutes_not_hours() {
        // The number itself is what this is about: three hours on one connection is not what
        // the socket is for. Restoring it to 10800 fails here, not only in relation to itself.
        assert_eq!(WAIT_MAX_SECS, 300, "minutes, not hours");
        // The CLI asks again every 300 s, so the total it waits is its own business; what
        // reaches the daemon is capped here, as pipeline caps its long-poll.
        assert_eq!(wait_cap(Some(10_800)), 300);
        assert_eq!(wait_cap(None), 300);
        assert_eq!(wait_cap(Some(30)), 30);
        assert_eq!(wait_cap(Some(0)), 0);
    }
}
