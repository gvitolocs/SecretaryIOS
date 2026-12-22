//! Work jobs: delegated worker runs that go through `lane` ([`crate::manager::work`]).
//!
//! | Method | Path | Body / query | Returns |
//! |---|---|---|---|
//! | POST | `/work` | `{lead, change, priority?, cost?, lane \| chain, workspace, verify?, expect?, title?, name?, session?, spec}` | job (owner; MCP only a qoder run in a managed worktree, no verify, no chain) |
//! | GET | `/work` | `?lead=&direct=&old=` | `{jobs, leads, warning}` (identified caller) |
//! | GET | `/work/{id}` | | job (identified caller) |
//! | GET | `/work/{id}/logs` | `?tail=` | `{text}` (identified caller) |
//! | POST | `/work/{id}/wait` | `{timeoutSecs}` | job (final, or current when the time is up; identified caller) |
//! | POST | `/work/{id}/resume` | `{here?}` | job: a suspended run on its host again, or on nezopt with `here` (owner only) |
//!
//! `POST /work` also takes `host` and `timeoutSecs` (LA-C088): a Qoder run on another host.

use std::time::Duration;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use lucina_agents::permission_gate::Origin;
use serde::Deserialize;

use super::caller;
use super::pipeline::{allow, allow_mcp};
use super::{to_json, who, ApiError, ApiResult};
use crate::manager::{Caller, Manager, StartWork};
use crate::peer::Peer;

/// The longest one wait call holds on; `lagent work wait` asks again after it. Three hours on
/// one connection is more than the socket is for: the wait is a poll, not a stream.
const WAIT_MAX_SECS: u64 = 300;

/// What one wait call gets: the time asked for, never more than [`WAIT_MAX_SECS`].
fn wait_cap(secs: Option<u64>) -> u64 {
    secs.unwrap_or(WAIT_MAX_SECS).min(WAIT_MAX_SECS)
}

/// C1: the work reads are not the status lines they look like. `GET /work` answers the brief the
/// owner wrote for every run, `GET /work/{id}/logs` answers what a worker's session printed in his
/// repositories, and a note carries what `lane`, the gate and another machine said about the work.
/// Up to here those four answered anybody, while the same daemon refuses `start` and `resume` to a
/// caller it cannot place. So an unidentified caller — loopback TCP, a unix peer whose credentials
/// did not come through, an origin header agentd does not know — is turned away. Everyone agentd
/// can name still reads: the owner on the host and on his devices, an agent's own tools, the MCP
/// client and the service it runs for, because listing runs is what the board, the CLI and
/// [`crate::pipeline`] ask each other to do.
fn may_read(m: &Manager, peer: &Peer, headers: &HeaderMap, what: &str) -> Result<(), ApiError> {
    if who(m, peer, headers) == Caller::Unknown {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "OWNER_ONLY".into(),
            format!("only a caller agentd can identify may {what}"),
        ));
    }
    Ok(())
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

async fn list(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> ApiResult {
    may_read(&m, &peer, &headers, "read the work jobs")?;
    let lead = q.lead.filter(|l| !l.is_empty());
    to_json(
        m.work_list(lead, q.direct.unwrap_or(true), q.old.unwrap_or(false))
            .await,
    )
}

async fn show(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    may_read(&m, &peer, &headers, "read a work job")?;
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
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<LogsQuery>,
) -> ApiResult {
    may_read(&m, &peer, &headers, "read a work job's log")?;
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
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<WaitBody>>,
) -> ApiResult {
    // C1: the wait is a read, and a long one: it holds the connection and answers the job at its
    // end, so it is held to the same caller as `show`.
    may_read(&m, &peer, &headers, "wait for a work job")?;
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

    /// C1: the four reads answer for a caller agentd can name and refuse the one it cannot. A TCP
    /// peer has no credentials to place, so it is `Caller::Unknown` even when it prints the origin
    /// header it likes; a unix peer whose credentials did not come through is nobody too.
    #[tokio::test]
    async fn only_a_caller_agentd_can_name_reads_the_work_jobs() {
        use crate::manager::Options;
        use crate::store::Store;
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let mut options = Options::default();
        options.work.dir = state.join("work");
        options.work.lane = Some(std::path::PathBuf::from("/bin/false"));
        options.work.hosts_file = std::path::PathBuf::from("/nonexistent/hosts.toml");
        let m = Manager::open_with(
            Store::open(&state).unwrap(),
            Vec::new(),
            crate::lane::LaneConfig::default(),
            options,
        )
        .unwrap();
        let claims = |h: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(crate::peer::ORIGIN_HEADER, h.parse().unwrap());
            headers
        };
        // Loopback TCP: no credentials, whatever it claims in a header.
        for headers in [HeaderMap::new(), claims("local"), claims("device:phone")] {
            let e = may_read(&m, &Peer::default(), &headers, "read the work jobs")
                .expect_err("a TCP peer is not a caller agentd can name");
            assert_eq!(e.0, StatusCode::FORBIDDEN);
            assert_eq!(e.1, "OWNER_ONLY");
            assert_eq!(
                e.2,
                "only a caller agentd can identify may read the work jobs"
            );
        }
        // A unix peer whose credentials did not come through is just as unnamed.
        let blind = Peer {
            pid: None,
            unix: true,
        };
        assert!(may_read(&m, &blind, &HeaderMap::new(), "read a work job").is_err());
        // Everyone agentd can place still reads: the owner on the host, his device, the MCP
        // client and the service it runs for.
        let here = Peer {
            pid: Some(std::process::id() as i32),
            unix: true,
        };
        for (what, headers) in [
            ("read the work jobs", claims("local")),
            ("read a work job", claims("device:dev_1")),
            ("read a work job's log", claims("mcp:chatgpt")),
            ("wait for a work job", claims("service:lucina")),
        ] {
            assert!(
                may_read(&m, &here, &headers, what).is_ok(),
                "{what} for {headers:?}"
            );
        }
        // What they read is unchanged for a caller that passes: the four handlers keep asking the
        // manager, which knows nothing about the caller. An empty table lists no jobs, and a job
        // that is not there is still "not found" rather than "forbidden".
        let listed = m.work_list(None, true, false).await;
        assert!(listed.jobs.is_empty(), "{:?}", listed.jobs);
        assert!(m.work_logs("no-such-job", 10).await.is_err());
    }
}
