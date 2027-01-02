//! The Homelab catalog (nezopt `~/Projects/Homelab/catalog`): what runs where, what depends
//! on it and whether it is healthy. The `catalog` CLI owns the data and the logic; these
//! routes run it and pass its JSON through, and the tree adds this daemon's agents and
//! workspaces to each project (matched by cwd against the project's checkouts and worktrees).
//!
//! | Method | Path | Query | Returns |
//! |---|---|---|---|
//! | GET | `/catalog` | | the tree: `{generated_at, hosts, drift, counts, groups: [{name, level, projects: [{id, level, paths, components, agents, workspaces}]}]}` |
//! | GET | `/catalog/status` | | what is not healthy, worst first |
//! | GET | `/catalog/components/{id}` | | one component with health, dependents, last deploy |
//! | GET | `/catalog/impact/{ids}` | comma-separated ids | `{down, broken, degraded, public_hostnames_broken}` |
//! | GET | `/catalog/health` | `?id=&live=true` | the last scan, or rescan that component's host first (`live` needs `id`) |
//! | GET | `/catalog/drift` | | `{unknown, missing, skipped_hosts, discovered}` |
//! | GET | `/catalog/graph` | | `{nodes, edges}` |
//! | GET | `/catalog/events` | `?limit=` | health flips, newest last |
//! | GET | `/providers/{id}/auth` | | one bring-your-own-subscription provider: `{provider, installed, signedIn, account, method, detail}` (`id` in `claude`, `codex`, `zcode`, `qoder`, `grokbuild`, `antigravity`) |
//! | POST | `/providers/{id}/auth/login` | | owner only: starts the provider's own login command, `{provider, method, authUrl, userCode, instructions}` |
//! | GET | `/providers/antigravity/accounts` | | owner only: the Antigravity Google accounts on this host with usage, models, running agents, holds and summary |
//! | POST | `/providers/antigravity/accounts/refresh` | | owner only: refreshes Antigravity account usage on demand (one at a time, 25 s cap, skipped during login) and returns the same view |
//! | POST | `/providers/antigravity/accounts/login` | | owner only: body `{label?, accountId?}`; starts a Google sign-in and answers `{loginId, accountId, label, authUrl, instructions}` |
//! | POST | `/providers/antigravity/accounts/login/{loginId}/complete` | | owner only: body `{code}`; finishes that sign-in with the authorization code or callback URL, `{account, activeId, accounts}` |
//! | POST | `/providers/antigravity/accounts/switch` | | owner only: body `{accountId}`; makes that account the preferred one when none is named, `{provider, installed, activeId, accounts}` |
//! | DELETE | `/providers/antigravity/accounts/{accountId}` | | owner only: removes an account and its profile directory, `{provider, installed, activeId, accounts}` |
//!
//! Errors: `CATALOG_UNAVAILABLE` (502) when the CLI is missing or fails, `CATALOG_NOT_FOUND`
//! (404) for an unknown id, `CATALOG_BUSY` (409) while another live scan runs. The two provider
//! auth routes answer `PROVIDER_AUTH_BAD_ID` (400), `PROVIDER_AUTH_UNKNOWN` (404) for a provider
//! [`crate::providers::auth`] does not know, and `OWNER_ONLY` (403). The Antigravity account routes
//! answer `ANTIGRAVITY_BAD_REQUEST` (400), `ANTIGRAVITY_NOT_FOUND` (404), `ANTIGRAVITY_UNAVAILABLE`
//! (502) when `agy` is missing or would not answer, `ANTIGRAVITY_INTERNAL` (500), and `OWNER_ONLY`
//! (403) for all five.
//!
//! The auth pair says what a provider's sign-in looks like on this host and never a credential: see
//! the redaction rule at the top of [`crate::providers::auth`]. The Antigravity accounts say which
//! Google account a run uses and never a credential either: see the redaction rule at the top of
//! [`crate::providers::antigravity`].

use std::time::Duration;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use lucina_agents::permission_gate::Origin;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{to_json, ApiError, ApiResult};
use crate::manager::Manager;
use crate::peer::{origin, Peer};
use crate::providers::antigravity;
use crate::providers::auth;

pub fn routes() -> Router<Manager> {
    Router::new()
        .route("/catalog", get(tree))
        .route("/catalog/status", get(status))
        .route("/catalog/components/{id}", get(component))
        .route("/catalog/impact/{ids}", get(impact))
        .route("/catalog/health", get(health))
        .route("/catalog/drift", get(drift))
        .route("/catalog/graph", get(graph))
        .route("/catalog/events", get(events))
        .route("/providers/{id}/auth", get(provider_auth))
        .route("/providers/{id}/auth/login", post(provider_auth_login))
        .route("/providers/antigravity/accounts", get(antigravity_accounts))
        .route(
            "/providers/antigravity/accounts/refresh",
            post(antigravity_accounts_refresh),
        )
        .route(
            "/providers/antigravity/accounts/login",
            post(antigravity_accounts_login),
        )
        .route(
            "/providers/antigravity/accounts/login/{login_id}/complete",
            post(antigravity_accounts_login_complete),
        )
        .route(
            "/providers/antigravity/accounts/switch",
            post(antigravity_accounts_switch),
        )
        .route(
            "/providers/antigravity/accounts/{account_id}",
            delete(antigravity_accounts_remove),
        )
}

/// `LUCINA_CATALOG_BIN`, else `~/.local/bin/catalog`.
fn bin() -> String {
    std::env::var("LUCINA_CATALOG_BIN").unwrap_or_else(|_| {
        format!(
            "{}/.local/bin/catalog",
            std::env::var("HOME").unwrap_or_default()
        )
    })
}

/// One live rescan at a time (it SSHes to a host).
static LIVE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b))
}

async fn run(args: &[&str], timeout: Duration) -> ApiResult {
    let unavailable =
        |m: String| ApiError(StatusCode::BAD_GATEWAY, "CATALOG_UNAVAILABLE".into(), m);
    let mut cmd = tokio::process::Command::new(bin());
    cmd.arg("--json").args(args).kill_on_drop(true);
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| unavailable(format!("catalog {} timed out", args.join(" "))))?
        .map_err(|e| unavailable(format!("catalog: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or("failed")
            .trim()
            .to_owned();
        if msg.contains("no component") {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "CATALOG_NOT_FOUND".into(),
                msg,
            ));
        }
        return Err(unavailable(msg));
    }
    serde_json::from_slice(&out.stdout)
        .map(Json)
        .map_err(|e| unavailable(format!("catalog output: {e}")))
}

const QUICK: Duration = Duration::from_secs(20);

fn under(cwd: &str, path: &str) -> bool {
    cwd == path
        || cwd
            .strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The project whose checkout (or worktree) holds `cwd`; the longest path wins.
fn project_of<'a>(cwd: &str, paths: &'a [(String, String)]) -> Option<&'a str> {
    paths
        .iter()
        .filter(|(p, _)| under(cwd, p))
        .max_by_key(|(p, _)| p.len())
        .map(|(_, id)| id.as_str())
}

async fn tree(State(m): State<Manager>) -> ApiResult {
    let Json(mut t) = run(&["tree"], QUICK).await?;
    let mut paths: Vec<(String, String)> = Vec::new();
    for g in t["groups"].as_array().into_iter().flatten() {
        for p in g["projects"].as_array().into_iter().flatten() {
            let id = p["id"].as_str().unwrap_or_default().to_owned();
            for path in p["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str())
            {
                paths.push((path.to_owned(), id.clone()));
            }
        }
    }
    let mut agents: std::collections::HashMap<String, Vec<Value>> = Default::default();
    for a in m.list(false) {
        if let Some(pid) = project_of(&a.cwd, &paths) {
            agents.entry(pid.to_owned()).or_default().push(json!({
                "id": a.id, "shortId": a.short_id, "title": a.title, "provider": a.provider,
                "status": a.status, "cwd": a.cwd, "updatedAt": a.updated_at,
                "requiresAttention": a.requires_attention,
            }));
        }
    }
    let mut workspaces: std::collections::HashMap<String, Vec<Value>> = Default::default();
    for w in m.workspaces().list(false) {
        if w.archived_at.is_some() {
            continue;
        }
        if let Some(pid) = project_of(&w.cwd, &paths) {
            workspaces.entry(pid.to_owned()).or_default().push(json!({
                "workspaceId": w.workspace_id, "name": w.name(), "branch": w.branch, "cwd": w.cwd,
            }));
        }
    }
    for g in t["groups"].as_array_mut().into_iter().flatten() {
        for p in g["projects"].as_array_mut().into_iter().flatten() {
            let id = p["id"].as_str().unwrap_or_default().to_owned();
            p["agents"] = json!(agents.remove(&id).unwrap_or_default());
            p["workspaces"] = json!(workspaces.remove(&id).unwrap_or_default());
        }
    }
    Ok(Json(t))
}

async fn status() -> ApiResult {
    run(&["status"], QUICK).await
}

async fn component(Path(id): Path<String>) -> ApiResult {
    if !valid_id(&id) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "CATALOG_BAD_ID".into(),
            format!("bad id `{id}`"),
        ));
    }
    run(&["get", &id], QUICK).await
}

async fn impact(Path(ids): Path<String>) -> ApiResult {
    let ids: Vec<&str> = ids
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if ids.is_empty() || ids.len() > 20 || !ids.iter().all(|i| valid_id(i)) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "CATALOG_BAD_ID".into(),
            "1-20 comma-separated component ids".into(),
        ));
    }
    let mut args = vec!["impact"];
    args.extend(ids);
    run(&args, QUICK).await
}

#[derive(Deserialize, Default)]
struct HealthQuery {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    live: bool,
}

async fn health(Query(q): Query<HealthQuery>) -> ApiResult {
    let mut args = vec!["health"];
    if let Some(id) = q.id.as_deref() {
        if !valid_id(id) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "CATALOG_BAD_ID".into(),
                format!("bad id `{id}`"),
            ));
        }
        args.push(id);
    }
    if !q.live {
        return run(&args, QUICK).await;
    }
    if q.id.is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "CATALOG_BAD_ID".into(),
            "live needs an id (one host is rescanned)".into(),
        ));
    }
    let Ok(_guard) = LIVE.try_lock() else {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "CATALOG_BUSY".into(),
            "a live scan is already running".into(),
        ));
    };
    args.push("--live");
    run(&args, Duration::from_secs(150)).await
}

async fn drift() -> ApiResult {
    run(&["drift"], QUICK).await
}

async fn graph() -> ApiResult {
    run(&["graph"], QUICK).await
}

#[derive(Deserialize, Default)]
struct EventsQuery {
    #[serde(default)]
    limit: Option<u32>,
}

async fn events(Query(q): Query<EventsQuery>) -> ApiResult {
    let limit = q.limit.unwrap_or(50).clamp(1, 500).to_string();
    run(&["events", "--limit", &limit], QUICK).await
}

/// A provider id this auth layer does not speak for: 404, with the ids that do answer.
fn auth_unknown(id: &str) -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "PROVIDER_AUTH_UNKNOWN".into(),
        format!(
            "no provider auth for `{id}`; this daemon reports {}",
            auth::provider_ids().join(", ")
        ),
    )
}

fn auth_bad_id(id: &str) -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        "PROVIDER_AUTH_BAD_ID".into(),
        format!("bad provider id `{id}`"),
    )
}

fn owner_only(m: &Manager, peer: &Peer, headers: &HeaderMap, what: &str) -> Result<(), ApiError> {
    match origin(peer, headers, &m.provider_pids()) {
        Origin::Local | Origin::OwnerDevice => Ok(()),
        _ => Err(ApiError(
            StatusCode::FORBIDDEN,
            "OWNER_ONLY".into(),
            format!("Only the owner can {what}"),
        )),
    }
}

/// What one BYOS provider looks like on this host. Read-only, and free of credentials by the rule
/// at the top of [`crate::providers::auth`], so any caller may ask.
async fn provider_auth(Path(id): Path<String>) -> ApiResult {
    if !valid_id(&id) {
        return Err(auth_bad_id(&id));
    }
    let status = auth::check_auth(&id).ok_or_else(|| auth_unknown(&id))?;
    to_json(status)
}

/// Starts the provider's own login command and answers with the link and code it printed. The
/// process is the owner's, so this is owner-only: an MCP token or a process an agent started cannot
/// have a sign-in begun under the owner's accounts.
async fn provider_auth_login(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "start a provider sign-in")?;
    if !valid_id(&id) {
        return Err(auth_bad_id(&id));
    }
    if !auth::provider_ids().contains(&id.as_str()) {
        return Err(auth_unknown(&id));
    }
    let start = auth::start_login(&id)
        .await
        .ok_or_else(|| auth_unknown(&id))?;
    to_json(start)
}

/// An Antigravity account request that was refused: which status it is, from the kind of refusal.
fn account_error(e: antigravity::AccountError) -> ApiError {
    let (status, code) = match &e {
        antigravity::AccountError::BadRequest(_) => (
            StatusCode::BAD_REQUEST,
            "ANTIGRAVITY_BAD_REQUEST".to_string(),
        ),
        antigravity::AccountError::NotFound(_) => {
            (StatusCode::NOT_FOUND, "ANTIGRAVITY_NOT_FOUND".to_string())
        }
        antigravity::AccountError::Unavailable(_) => (
            StatusCode::BAD_GATEWAY,
            "ANTIGRAVITY_UNAVAILABLE".to_string(),
        ),
        antigravity::AccountError::Internal(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "ANTIGRAVITY_INTERNAL".to_string(),
        ),
    };
    ApiError(status, code, e.to_string())
}

/// The Google accounts on this host with usage, models, running agents, holds, and summary.
/// Owner only: it exposes the owner's Google email list, so a non-owner agent or MCP caller must
/// not read it.
async fn antigravity_accounts(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "list Antigravity accounts")?;
    to_json(m.antigravity_accounts_view().map_err(account_error)?)
}

/// Refreshes Antigravity account usage on demand (one account at a time, 25 s max, skipped while
/// a sign-in is open) and answers with the updated accounts view. Owner only.
async fn antigravity_accounts_refresh(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "refresh Antigravity account usage")?;
    to_json(
        m.refresh_antigravity_accounts()
            .await
            .map_err(account_error)?,
    )
}

/// Starts a Google sign-in for one Antigravity account and answers with the link to open. Owner
/// only: an MCP token or a process an agent started cannot have a sign-in begun under the owner's
/// Google accounts.
async fn antigravity_accounts_login(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(req): Json<antigravity::StartAccountLoginRequest>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "start an Antigravity sign-in")?;
    to_json(
        antigravity::start_account_login(req)
            .await
            .map_err(account_error)?,
    )
}

/// The authorization code or callback URL the owner pasted back.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompleteAccountLogin {
    code: String,
}

/// Finishes a sign-in the owner started, with what the Google sign-in landed on. Owner only, for the
/// reason [`antigravity_accounts_login`] is.
async fn antigravity_accounts_login_complete(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(login_id): Path<String>,
    Json(body): Json<CompleteAccountLogin>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "finish an Antigravity sign-in")?;
    to_json(
        antigravity::complete_account_login(&login_id, &body.code)
            .await
            .map_err(account_error)?,
    )
}

/// The account a run gets from the next session on. Owner only: it decides whose Google account an
/// agent runs as.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SwitchAccount {
    account_id: String,
}

async fn antigravity_accounts_switch(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(body): Json<SwitchAccount>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "switch the Antigravity account")?;
    to_json(antigravity::switch_account(&body.account_id).map_err(account_error)?)
}

/// One account and its profile directory under `~/.gemini/`, gone. Owner only: it removes something
/// of the owner's, and never the host's own profile.
async fn antigravity_accounts_remove(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(account_id): Path<String>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "remove an Antigravity account")?;
    to_json(antigravity::remove_account(&account_id).map_err(account_error)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cwd_goes_to_the_most_specific_project() {
        let paths = vec![
            (
                "/home/nez/Projects/Lucina/SecretaryIOS".to_string(),
                "lucina".to_string(),
            ),
            (
                "/home/nez/Projects/.worktrees/SecretaryIOS/catalog-map".to_string(),
                "lucina".to_string(),
            ),
            (
                "/home/nez/Projects/AI/3dLora".to_string(),
                "3dlora".to_string(),
            ),
            (
                "/home/nez/Projects/AI/3dLora/ComfyUI".to_string(),
                "comfy".to_string(),
            ),
        ];
        assert_eq!(
            project_of(
                "/home/nez/Projects/.worktrees/SecretaryIOS/catalog-map/crates",
                &paths
            ),
            Some("lucina")
        );
        assert_eq!(
            project_of("/home/nez/Projects/Lucina/SecretaryIOS", &paths),
            Some("lucina")
        );
        assert_eq!(
            project_of("/home/nez/Projects/Lucina/SecretaryIOS-old", &paths),
            None,
            "a sibling with the same prefix is not inside"
        );
        assert_eq!(
            project_of("/home/nez/Projects/AI/3dLora/ComfyUI/x", &paths),
            Some("comfy")
        );
    }

    #[test]
    fn ids_are_checked() {
        assert!(valid_id("pokoin-db-writer"));
        assert!(valid_id("codevira@cardvault"));
        assert!(!valid_id("../etc"));
        assert!(!valid_id("a b"));
        assert!(!valid_id(""));
    }

    /// Both auth routes answer 404 for an id `auth` does not speak for, so the two lists have to
    /// agree: every reported provider is a valid id and answers, and an ACP agent does not.
    #[test]
    fn the_auth_routes_answer_for_exactly_the_byos_providers() {
        for id in auth::provider_ids() {
            assert!(valid_id(id), "{id} could never be looked up");
            assert!(
                auth::check_auth(id).is_some(),
                "{id} would be a 404 on its own route"
            );
        }
        assert!(
            auth::check_auth("cursor").is_none(),
            "an ACP agent has no BYOS sign-in to report"
        );
    }
}
