//! Installs on leased devices (the owner's iPhone): [`crate::devices`]. The device list,
//! leases and releases are the pipeline's (`/devices`, `/devices/{id}/lease|release`).
//!
//! | Method | Path | Body | Returns |
//! |---|---|---|---|
//! | POST | `/devices/{d}/install` | `{holder, workspaceId, commit, test, approval, dryRun, build, note, app}` | `{device, kind, commit, appex, log, deployGuard}` (takes minutes: it builds) |
//! | POST | `/devices/{d}/grants` | `{holder, workspaceId, commit, approval, app}` | `{device, grant, requireCleanTip}` (a test run the Mac starts) |
//! | GET | `/devices/{d}/grants/{id}` | | `{device, grant}`, or `DEVICE_REFUSED` when it may not be used |
//! | POST | `/devices/{d}/grants/{id}/done` | `{exit, command, dirty, appex}` | `{recorded}` |
//! | GET | `/devices/{d}/history` | `?limit=` | `{device, installed, apps, history: [event]}` |
//!
//! `app` names which app the request is for, absent or `SecretaryIOS` the device's own one; an
//! app the device does not list is refused before anything is read or run. `installed` is the
//! device's own app, `apps` the others by name.
//!
//! `install` gives back the lease it took for itself before answering, and says so in the answer
//! when it could not: `leaseStillHeld` is what is left on the device and how to give it back.
//!
//! Writes come from `lagent` on this host, an agent's process or an owner device; an
//! MCP token or an unidentified caller only reads. Reporting a test run's result
//! (`/devices/{d}/grants/{id}/done`) is narrower: only `lagent` on this host or the owner
//! device, never an agent's process. Errors: `DEVICE_NOT_FOUND` (404), `DEVICE_INVALID`
//! (400), `DEVICE_FORBIDDEN` (403), `DEVICE_REFUSED`, `DEVICE_BUSY` (409), `DEVICE_FAILED`
//! (502).

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use lucina_agents::permission_gate::Origin;
use serde::Deserialize;

use super::{to_json, ApiError, ApiResult};
use crate::devices::{DevError, GrantDone, GrantRequest, InstallRequest};
use crate::manager::Manager;
use crate::peer::{self, Peer};

pub fn routes() -> Router<Manager> {
    Router::new()
        .route("/devices/{d}/history", get(history))
        .route("/devices/{d}/install", post(install))
        .route("/devices/{d}/grants", post(grant))
        .route("/devices/{d}/grants/{id}", get(grant_check))
        .route("/devices/{d}/grants/{id}/done", post(grant_done))
}

impl From<DevError> for ApiError {
    fn from(e: DevError) -> Self {
        let status = match e {
            DevError::NotFound(_) => StatusCode::NOT_FOUND,
            DevError::Invalid(_) => StatusCode::BAD_REQUEST,
            DevError::Refused(_) | DevError::Busy(_) => StatusCode::CONFLICT,
            DevError::Failed(_) => StatusCode::BAD_GATEWAY,
        };
        ApiError(status, e.code().into(), e.to_string())
    }
}

fn writer(m: &Manager, p: &Peer, headers: &HeaderMap) -> Result<(), ApiError> {
    match peer::origin(p, headers, &m.provider_pids()) {
        Origin::Local | Origin::Agent | Origin::OwnerDevice => Ok(()),
        _ => Err(ApiError(
            StatusCode::FORBIDDEN,
            "DEVICE_FORBIDDEN".into(),
            "only the owner's lagent, an agent or an owner device installs on devices".into(),
        )),
    }
}

/// Who may report the result of a device test run. An agent asks, the owner records: a run that
/// could write its own `{exit:0}` would pass the finished-run gate with a test that never happened,
/// so [`Origin::Agent`] is not enough here even though it is enough to install (P2-6).
fn recorder(origin: Origin) -> Result<(), ApiError> {
    match origin {
        Origin::Local | Origin::OwnerDevice => Ok(()),
        Origin::Agent => Err(ApiError(
            StatusCode::FORBIDDEN,
            "DEVICE_FORBIDDEN".into(),
            "a device test run is recorded by the owner: run `lagent device done` on this host, or \
             from the owner's device. An agent that could write its own result could pass its own \
             gate"
                .into(),
        )),
        _ => Err(ApiError(
            StatusCode::FORBIDDEN,
            "DEVICE_FORBIDDEN".into(),
            "only the owner's lagent or an owner device records a device test run".into(),
        )),
    }
}

fn body<T: for<'de> Deserialize<'de>>(v: serde_json::Value) -> Result<T, ApiError> {
    serde_json::from_value(v).map_err(|e| DevError::Invalid(e.to_string()).into())
}

#[derive(Deserialize)]
struct Limit {
    limit: Option<usize>,
}

async fn history(
    State(m): State<Manager>,
    Path(d): Path<String>,
    Query(q): Query<Limit>,
) -> ApiResult {
    to_json(
        m.devices()
            .history_tail(&d, q.limit.unwrap_or(20).min(500))?,
    )
}

async fn install(
    State(m): State<Manager>,
    ConnectInfo(p): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(d): Path<String>,
    Json(b): Json<serde_json::Value>,
) -> ApiResult {
    writer(&m, &p, &headers)?;
    let req: InstallRequest = body(b)?;
    to_json(m.devices().install(&m, &d, &req).await?)
}

async fn grant(
    State(m): State<Manager>,
    ConnectInfo(p): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(d): Path<String>,
    Json(b): Json<serde_json::Value>,
) -> ApiResult {
    writer(&m, &p, &headers)?;
    let req: GrantRequest = body(b)?;
    to_json(m.devices().grant(&m, &d, &req).await?)
}

async fn grant_check(State(m): State<Manager>, Path((d, id)): Path<(String, String)>) -> ApiResult {
    to_json(m.devices().grant_check(&m, &d, &id)?)
}

async fn grant_done(
    State(m): State<Manager>,
    ConnectInfo(p): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path((d, id)): Path<(String, String)>,
    Json(b): Json<serde_json::Value>,
) -> ApiResult {
    recorder(peer::origin(&p, &headers, &m.provider_pids()))?;
    let done: GrantDone = body(b)?;
    to_json(m.devices().grant_done(&d, &id, &done)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denial(origin: Origin) -> (StatusCode, String, String) {
        match recorder(origin) {
            Ok(()) => panic!("{origin:?} may not report a device test run"),
            Err(ApiError(s, c, m)) => (s, c, m),
        }
    }

    /// Only the owner records what a device test run came to. An agent may install, may ask for a
    /// grant and may run the test on the phone — it may not write the line that says it passed,
    /// because the finished-run gate reads that record as evidence (P2-6).
    #[test]
    fn only_the_owner_reports_a_device_test_run() {
        assert!(recorder(Origin::Local).is_ok());
        assert!(recorder(Origin::OwnerDevice).is_ok());
        let (status, code, message) = denial(Origin::Agent);
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(code, "DEVICE_FORBIDDEN");
        assert!(message.contains("recorded by the owner"), "{message}");
        assert!(message.contains("could pass its own gate"), "{message}");
        for origin in [
            Origin::Policy,
            Origin::Mcp,
            Origin::Service,
            Origin::Unknown,
        ] {
            let (status, code, message) = denial(origin);
            assert_eq!(
                (status, code.as_str()),
                (StatusCode::FORBIDDEN, "DEVICE_FORBIDDEN"),
                "{origin:?}"
            );
            assert!(
                message.contains("records a device test run"),
                "{origin:?}: {message}"
            );
        }
    }
}
