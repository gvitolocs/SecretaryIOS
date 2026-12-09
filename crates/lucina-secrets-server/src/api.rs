//! The HTTP surface: Infisical's API, so Lucina's own client needs no new
//! code to talk to this server.
//!
//! Two versions of the secret endpoints are mounted (`/api/v4/secrets` and the
//! older `/api/v3/secrets/raw`) and both accept either parameter spelling
//! (`projectId` or `workspaceId`, `secretPath` or `secret_path`), because
//! Infisical has changed those names over the years and both matter here.
//!
//! The one rule that never bends: a value leaves this server only to a caller
//! with a valid token that asked for it, and only into that one response. An
//! error names what was wrong, never what it was worth.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{FromRequest, Path, Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use zeroize::Zeroize;

use crate::auth::{login_failed, Authed, Owner};
use crate::backup::{self, BackupError};
use crate::html::Page;
use crate::model::*;
use crate::store::{self, StoreError};
use crate::App;

pub type ApiResult<T> = Result<T, ApiError>;

/// The one error shape: Infisical's `{statusCode, error, message}`.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    /// Only a 401 carries the challenge header.
    pub www_authenticate: bool,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            www_authenticate: false,
        }
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        let mut e = Self::new(StatusCode::UNAUTHORIZED, message);
        e.www_authenticate = true;
        e
    }

    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = Json(json!({
            "statusCode": self.status.as_u16(),
            "error": reason(self.status),
            "message": self.message,
        }));
        let mut resp = (self.status, body).into_response();
        if self.www_authenticate {
            resp.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        resp
    }
}

fn reason(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        let status = e.status();
        if status == 500 {
            // What is wrong (a path, an io kind) is the server's business and
            // goes to the log; the caller gets the shape, not the detail.
            tracing::error!(error = %e, "the vault could not be written");
            return ApiError::internal("the vault could not be written");
        }
        Self::new(
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
            e.to_string(),
        )
    }
}

impl From<BackupError> for ApiError {
    fn from(e: BackupError) -> Self {
        match e {
            BackupError::Config(m) => ApiError::bad(m),
            other => {
                let note = other.note();
                tracing::warn!(error = %note, "the backup vault said no");
                ApiError::new(StatusCode::BAD_GATEWAY, note)
            }
        }
    }
}

/// The router: two open probes, the login pair, and everything else behind a
/// token.
pub fn router(app: Arc<App>) -> Router {
    let v4 = Router::new()
        .route(
            "/",
            get(list_secrets_v4)
                .post(create_secret)
                .patch(patch_secret)
                .delete(delete_secret),
        )
        .route(
            "/{key}",
            get(read_secret_v4)
                .post(create_secret)
                .patch(patch_secret)
                .delete(delete_secret),
        );
    let v3 = Router::new()
        .route(
            "/",
            get(list_secrets_v3)
                .post(create_secret)
                .patch(patch_secret)
                .delete(delete_secret),
        )
        .route(
            "/{key}",
            get(read_secret_v3)
                .post(create_secret)
                .patch(patch_secret)
                .delete(delete_secret),
        );
    Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .route("/api/v1/auth/universal-auth/login", post(login))
        .route("/api/v1/auth/token/renew", post(renew))
        .route(
            "/api/v1/workspace",
            get(list_workspaces).post(create_workspace),
        )
        .route("/api/v2/workspace", post(create_workspace))
        .route(
            "/api/v1/workspace/{id}/environments",
            post(create_environment),
        )
        .route("/api/v1/folders", get(list_folders).post(create_folder))
        .route("/api/v1/lucina/sync", get(sync_status))
        .route("/api/v1/lucina/sync/flush", post(sync_flush))
        .route("/api/v1/lucina/sync/import", post(sync_import))
        .nest("/api/v4/secrets", v4)
        .nest("/api/v3/secrets/raw", v3)
        .fallback(not_found)
        .with_state(app)
}

async fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no such route")
}

// ---- what comes in --------------------------------------------------------

/// The query string both versions accept. Infisical's `type=shared|user` says
/// which owner a secret has; this vault has one kind of secret and one owner,
/// so the parameter is accepted and means nothing.
#[derive(Debug, Default, Deserialize)]
struct Scope {
    #[serde(
        default,
        alias = "workspaceId",
        alias = "workspace",
        alias = "projectId",
        alias = "project"
    )]
    project: Option<String>,
    #[serde(default)]
    environment: Option<String>,
    #[serde(
        default,
        alias = "secretPath",
        alias = "secret_path",
        alias = "path",
        alias = "parent"
    )]
    path: Option<String>,
    #[serde(default, alias = "viewSecretValue", alias = "view_secret_value")]
    view_secret_value: Option<String>,
    #[serde(default)]
    recursive: Option<String>,
}

impl Scope {
    fn wants_values(&self) -> bool {
        truthy(&self.view_secret_value)
    }

    fn recurses(&self) -> bool {
        truthy(&self.recursive)
    }
}

/// A JSON body, under every spelling Infisical has used for it. The names are
/// camelCase, as v4 and v3 both send it; each v3 snake_case spelling and the
/// older aliases ride along.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Body {
    #[serde(
        alias = "workspaceId",
        alias = "workspace",
        alias = "workspaceSlug",
        alias = "projectId",
        alias = "projectSlug",
        alias = "project"
    )]
    project: Option<String>,
    environment: Option<String>,
    #[serde(alias = "secret_path", alias = "path", alias = "parent")]
    secret_path: Option<String>,
    #[serde(alias = "secret_key", alias = "key")]
    secret_key: Option<String>,
    #[serde(alias = "secret_value", alias = "value", alias = "newValue")]
    secret_value: Option<String>,
    #[serde(alias = "new_secret_name")]
    new_secret_name: Option<String>,
    #[serde(alias = "new_secret_path")]
    new_secret_path: Option<String>,
    #[serde(default, alias = "secret_comment", alias = "comment")]
    secret_comment: Option<String>,
    #[serde(
        default,
        alias = "workspaceName",
        alias = "projectName",
        alias = "name"
    )]
    name: Option<String>,
    #[serde(default)]
    slug: Option<String>,
}

/// A json body that may be absent.
///
/// `Option<Json<T>>` only answers `None` when the request carries no content
/// type at all, so a write that announces json and sends nothing would be
/// turned away with a parser complaint. An empty body is the default body here,
/// and the handler gives the clearer refusal.
struct MaybeJson<T>(T);

impl<T, S> FromRequest<S, axum::body::Body> for MaybeJson<T>
where
    T: serde::de::DeserializeOwned + Default,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(
        request: Request<axum::body::Body>,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let bytes = Bytes::from_request(request, state)
            .await
            .map_err(|e| ApiError::bad(e.body_text()))?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(MaybeJson(T::default()));
        }
        serde_json::from_slice(&bytes).map(MaybeJson).map_err(|e| {
            ApiError::bad(format!("the body is not json this server understands: {e}"))
        })
    }
}

fn truthy(value: &Option<String>) -> bool {
    matches!(
        value.as_deref().map(|v| v.trim().to_lowercase()),
        Some(v) if v == "true" || v == "1" || v == "yes"
    )
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginBody {
    client_id: String,
    client_secret: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenewBody {
    access_token: String,
}

/// What the client crate reads back, field for field.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    /// Infisical spells the TTL in capitals, and the client looks for it.
    #[serde(rename = "accessTokenMaxTTL")]
    access_token_max_ttl: u64,
    token_type: &'static str,
}

// ---- what goes out --------------------------------------------------------

fn workspace_json(p: &Project) -> Value {
    json!({
        "id": p.id,
        "_id": p.id,
        "name": p.name,
        "slug": p.slug,
        "environments": p.environments,
        "createdAt": p.created_at,
    })
}

fn folder_json(f: &Folder) -> Value {
    json!({
        "id": f.id,
        "_id": f.id,
        "name": f.path.rsplit('/').next().unwrap_or("").to_string(),
        "path": f.path,
        "environment": f.environment,
        "parentId": Value::Null,
    })
}

/// One secret. `value` is `None` for a listing nobody asked to read.
fn secret_json(s: &Secret, value: Option<String>) -> Value {
    let mut out = json!({
        "id": s.id,
        "_id": s.id,
        "workspace": s.project_id,
        "projectId": s.project_id,
        "environment": s.environment,
        "secretPath": s.path,
        "secretKey": s.key,
        "secretComment": s.comment,
        "version": s.version,
        "type": "shared",
        "createdAt": s.created_at,
        "updatedAt": s.updated_at,
    });
    match value {
        Some(v) => {
            out["secretValue"] = json!(v);
            out["secretValueHidden"] = json!(false);
        }
        None => out["secretValueHidden"] = json!(true),
    }
    out
}

/// The `backup` block of `/health`, the status page and the sync endpoint.
fn sync_json(app: &App) -> Value {
    let (last_synced_at, last_error, pending) = app.vault.queue_summary();
    json!({
        "configured": app.backup.is_some(),
        "url": app.backup.as_ref().map(|b| b.url().to_string()),
        "api": app.cfg.backup.as_ref().map(|b| b.api.as_str()),
        "lastSyncedAt": last_synced_at,
        "pendingCount": pending,
        "lastError": last_error,
    })
}

// ---- the open pair --------------------------------------------------------

async fn health(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "lucinasecrets",
        "version": env!("CARGO_PKG_VERSION"),
        "projects": app.vault.project_count(),
        "secrets": app.vault.secret_count(),
        "uptimeSeconds": (store::now_ms().saturating_sub(app.started_at_ms)) / 1000,
        "backup": sync_json(&app),
    }))
}

async fn index(State(app): State<Arc<App>>) -> Response {
    let (last_synced_at, last_error, pending) = app.vault.queue_summary();
    let page = Page {
        service: "lucinasecrets".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        projects: app.vault.projects(),
        secrets: app.vault.secret_count(),
        identities: app.vault.identity_count(),
        backup_configured: app.backup.is_some(),
        backup_url: app.backup.as_ref().map(|b| b.url().to_string()),
        last_synced_at,
        pending,
        last_error,
        uptime_secs: (store::now_ms().saturating_sub(app.started_at_ms)) / 1000,
    };
    Html(page.render()).into_response()
}

async fn login(
    State(app): State<Arc<App>>,
    Json(mut body): Json<LoginBody>,
) -> ApiResult<Json<TokenResponse>> {
    // Asked and answered before anything else: a wrong credential is worth no
    // more work than a right one.
    let identity = app.vault.check_login(&body.client_id, &body.client_secret);
    body.client_secret.zeroize();
    let Some(identity) = identity else {
        tracing::warn!(clientId = %body.client_id, "a login was refused");
        return Err(login_failed());
    };
    let access_token = app
        .vault
        .issue_token(
            &identity.id,
            app.cfg.token_ttl_secs,
            app.cfg.token_max_ttl_secs,
        )
        .map_err(ApiError::from)?;
    tracing::info!(identity = %identity.name, role = identity.role.as_str(), "signed in");
    Ok(Json(TokenResponse {
        access_token,
        expires_in: app.cfg.token_ttl_secs,
        access_token_max_ttl: app.cfg.token_max_ttl_secs,
        token_type: "Bearer",
    }))
}

/// Renewal takes the token in the body rather than the header: that is how
/// Infisical does it, and the client follows suit.
async fn renew(
    State(app): State<Arc<App>>,
    Json(mut body): Json<RenewBody>,
) -> ApiResult<Json<TokenResponse>> {
    let (access_token, identity, ttl) = app
        .vault
        .renew_token(&body.access_token, app.cfg.token_ttl_secs)
        .map_err(|e| ApiError::unauthorized(e.to_string()))?;
    body.access_token.zeroize();
    tracing::info!(identity = %identity.name, "token renewed");
    Ok(Json(TokenResponse {
        access_token,
        expires_in: ttl,
        access_token_max_ttl: app.cfg.token_max_ttl_secs,
        token_type: "Bearer",
    }))
}

/// Who did it, for the log line. An identity name is not a secret.
fn actor(caller: &Authed) -> &str {
    &caller.identity.name
}

// ---- projects and folders -------------------------------------------------

async fn list_workspaces(State(app): State<Arc<App>>, _caller: Authed) -> Json<Value> {
    Json(json!({
        "workspaces": app.vault.projects().iter().map(workspace_json).collect::<Vec<_>>(),
    }))
}

async fn create_workspace(
    State(app): State<Arc<App>>,
    Owner(caller): Owner,
    Json(body): Json<Body>,
) -> ApiResult<Json<Value>> {
    let Some(name) = body.name.clone().filter(|n| !n.trim().is_empty()) else {
        return Err(ApiError::bad("workspaceName is required"));
    };
    let (project, job) = app
        .vault
        .create_project(&name, body.slug.as_deref())
        .map_err(ApiError::from)?;
    tracing::info!(project = %project.slug, by = %actor(&caller), "project created");
    replicate(&app, job).await;
    Ok(Json(json!({ "project": workspace_json(&project) })))
}

async fn create_environment(
    State(app): State<Arc<App>>,
    Owner(caller): Owner,
    Path(id): Path<String>,
    Json(body): Json<Body>,
) -> ApiResult<Json<Value>> {
    let Some(name) = body.name.clone().or(body.slug.clone()) else {
        return Err(ApiError::bad("name is required"));
    };
    let slug = body.slug.clone().unwrap_or_else(|| name.to_lowercase());
    let (env, job) = app
        .vault
        .add_environment(&id, &slug, Some(&name))
        .map_err(ApiError::from)?;
    tracing::info!(project = %id, environment = %env.slug, by = %actor(&caller), "environment added");
    replicate(&app, job).await;
    Ok(Json(json!({ "environment": env })))
}

async fn list_folders(
    State(app): State<Arc<App>>,
    _caller: Authed,
    Query(scope): Query<Scope>,
) -> ApiResult<Json<Value>> {
    let (project, environment, path) = resolve(&app, &scope, &Body::default())?;
    let folders = app.vault.folders(&project, &environment, &path);
    Ok(Json(json!({
        "folders": folders.iter().map(folder_json).collect::<Vec<_>>(),
    })))
}

async fn create_folder(
    State(app): State<Arc<App>>,
    Owner(caller): Owner,
    Json(body): Json<Body>,
) -> ApiResult<Json<Value>> {
    let (project, environment, path) = resolve(&app, &Scope::default(), &body)?;
    // Either a whole path or a name under a parent, as both clients send it.
    let wanted = match body
        .name
        .clone()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
    {
        Some(name) if name != "/" => {
            let parent = if path == "/" { String::new() } else { path };
            format!("{parent}/{name}")
        }
        _ => path,
    };
    let (folder, job) = app
        .vault
        .create_folder(&project, &environment, &wanted)
        .map_err(ApiError::from)?;
    tracing::info!(project = %project, folder = %folder.path, by = %actor(&caller), "folder created");
    replicate(&app, job).await;
    Ok(Json(json!({ "folder": folder_json(&folder) })))
}

/// One project, environment and folder, from whichever of the query and the
/// body the caller used.
fn resolve(app: &App, q: &Scope, b: &Body) -> ApiResult<(String, String, String)> {
    let raw_project = b
        .project
        .as_deref()
        .or(q.project.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("projectId is required"))?
        .to_string();
    let project = app
        .vault
        .project(&raw_project)
        .ok_or_else(|| ApiError::not_found(format!("no project \"{raw_project}\"")))?;
    let environment = b
        .environment
        .as_deref()
        .or(q.environment.as_deref())
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "prod".to_string());
    if !project.environments.iter().any(|e| e.slug == environment) {
        return Err(ApiError::bad(format!(
            "the project has no environment \"{environment}\""
        )));
    }
    let path = normalize_path(
        b.secret_path
            .as_deref()
            .or(q.path.as_deref())
            .unwrap_or("/"),
    );
    Ok((project.id, environment, path))
}

/// Send a committed change to the backup, and queue it if it will not go.
/// The local write is already durable, so a backup refusal never fails the
/// caller's request.
async fn replicate(app: &App, job: Mutation) {
    let Some(client) = app.backup.as_ref() else {
        return;
    };
    match client.apply(&app.vault, &job).await {
        Ok(()) => {
            let _ = app.vault.note_replicated();
        }
        Err(e) => {
            let note = e.note();
            tracing::warn!(kind = ?job.kind, error = %note, "the backup is behind; the change is queued");
            let _ = app.vault.enqueue(job, &note);
        }
    }
}

// ---- secrets --------------------------------------------------------------

async fn list_secrets_v4(
    State(app): State<Arc<App>>,
    caller: Authed,
    Query(scope): Query<Scope>,
) -> ApiResult<Json<Value>> {
    let values = scope.wants_values();
    let recursive = scope.recurses();
    list_secrets(app, scope, values, recursive, caller).await
}

async fn list_secrets_v3(
    State(app): State<Arc<App>>,
    caller: Authed,
    Query(scope): Query<Scope>,
) -> ApiResult<Json<Value>> {
    // The raw endpoints answer with the values: that is what "raw" means.
    let recursive = scope.recurses();
    list_secrets(app, scope, true, recursive, caller).await
}

async fn list_secrets(
    app: Arc<App>,
    scope: Scope,
    with_values: bool,
    recursive: bool,
    caller: Authed,
) -> ApiResult<Json<Value>> {
    let (project, environment, path) = resolve(&app, &scope, &Body::default())?;
    let secrets = app
        .vault
        .list_secrets(&project, &environment, Some(&path), recursive);
    let mut out = Vec::with_capacity(secrets.len());
    for s in &secrets {
        let value = with_values.then(|| open(&app, s)).transpose()?;
        out.push(secret_json(s, value));
    }
    tracing::debug!(project = %project, environment = %environment, count = out.len(), values = with_values, by = %actor(&caller), "secrets listed");
    Ok(Json(json!({ "secrets": out })))
}

async fn read_secret_v4(
    State(app): State<Arc<App>>,
    caller: Authed,
    Path(key): Path<String>,
    Query(scope): Query<Scope>,
) -> ApiResult<Json<Value>> {
    let values = scope.wants_values();
    read_secret(app, scope, key, values, caller).await
}

async fn read_secret_v3(
    State(app): State<Arc<App>>,
    caller: Authed,
    Path(key): Path<String>,
    Query(scope): Query<Scope>,
) -> ApiResult<Json<Value>> {
    read_secret(app, scope, key, true, caller).await
}

async fn read_secret(
    app: Arc<App>,
    scope: Scope,
    key: String,
    with_values: bool,
    caller: Authed,
) -> ApiResult<Json<Value>> {
    let (project, environment, path) = resolve(&app, &scope, &Body::default())?;
    let secret = app
        .vault
        .secret(&project, &environment, &path, &key)
        .ok_or_else(|| not_found_secret(&key))?;
    if with_values {
        // Reading a value is worth its own line: who, where, when. Never what.
        tracing::info!(secret = %key, environment = %environment, by = %actor(&caller), "a secret value was read");
    }
    let value = with_values.then(|| open(&app, &secret)).transpose()?;
    Ok(Json(json!({ "secret": secret_json(&secret, value) })))
}

fn not_found_secret(key: &str) -> ApiError {
    ApiError::not_found(format!("no secret \"{key}\" was found here"))
}

/// Open one value, for a caller who is allowed to see it.
fn open(app: &App, s: &Secret) -> ApiResult<String> {
    app.vault.open_value(s).map_err(|e| {
        tracing::error!(secret = %s.key, error = %e, "a value could not be opened");
        ApiError::internal(format!("the secret \"{}\" could not be opened", s.key))
    })
}

async fn create_secret(
    State(app): State<Arc<App>>,
    caller: Owner,
    path: Option<Path<String>>,
    Query(scope): Query<Scope>,
    MaybeJson(body): MaybeJson<Body>,
) -> ApiResult<Json<Value>> {
    let name = named(path.as_deref(), &body)?;
    let (project, environment, path) = resolve(&app, &scope, &body)?;
    let mut value = body.secret_value.clone().unwrap_or_default();
    if value.is_empty() {
        value.zeroize();
        return Err(ApiError::bad("secretValue is required"));
    }
    if app
        .vault
        .secret(&project, &environment, &path, &name)
        .is_some()
    {
        value.zeroize();
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("a secret \"{name}\" is already here"),
        ));
    }
    let (secret, job) = app
        .vault
        .put_secret(
            &project,
            &environment,
            &path,
            &name,
            &value,
            body.secret_comment.as_deref(),
        )
        .map_err(|e| written(e, &name))?;
    value.zeroize();
    tracing::info!(secret = %name, environment = %environment, by = %actor(&caller), "secret written");
    replicate(&app, job).await;
    let shown = open(&app, &secret)?;
    Ok(Json(json!({ "secret": secret_json(&secret, Some(shown)) })))
}

/// The secret name: in the url for the `{key}` routes, in the body for the
/// caller that posts to the collection.
fn named(path: Option<&String>, body: &Body) -> ApiResult<String> {
    path.map(String::as_str)
        .or(body.secret_key.as_deref())
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .ok_or_else(|| ApiError::bad("the secret name is in neither the url nor the body"))
}

/// A `StoreError` on a write names what was wrong; a crypto failure names
/// nothing but the trouble.
fn written(e: StoreError, key: &str) -> ApiError {
    match e {
        StoreError::Crypto(c) => {
            tracing::error!(secret = %key, error = %c, "the vault could not be written");
            ApiError::internal("the vault could not be written")
        }
        other => ApiError::from(other),
    }
}

async fn patch_secret(
    State(app): State<Arc<App>>,
    caller: Owner,
    path: Option<Path<String>>,
    Query(scope): Query<Scope>,
    MaybeJson(mut body): MaybeJson<Body>,
) -> ApiResult<Json<Value>> {
    // The name is in the url, or in the body for a caller that posts it there.
    let key = named(path.as_deref(), &body)?;
    let (project, environment, from) = resolve(&app, &scope, &body)?;
    let mut value = body.secret_value.take().unwrap_or_default();
    let new_value = (!value.is_empty()).then_some(value.as_str());
    let (secret, job) = app
        .vault
        .patch_secret(
            &project,
            &environment,
            &from,
            &key,
            body.new_secret_name.as_deref(),
            body.new_secret_path.as_deref(),
            new_value,
            body.secret_comment.as_deref(),
        )
        .map_err(|e| written(e, &key))?;
    value.zeroize();
    tracing::info!(secret = %key, into = %secret.key, by = %actor(&caller), "secret updated");
    replicate(&app, job).await;
    let shown = open(&app, &secret)?;
    Ok(Json(json!({ "secret": secret_json(&secret, Some(shown)) })))
}

async fn delete_secret(
    State(app): State<Arc<App>>,
    caller: Owner,
    path: Option<Path<String>>,
    Query(scope): Query<Scope>,
    MaybeJson(body): MaybeJson<Body>,
) -> ApiResult<Json<Value>> {
    let key = named(path.as_deref(), &body)?;
    let (project, environment, folder) = resolve(&app, &scope, &body)?;
    let (secret, job) = app
        .vault
        .delete_secret(&project, &environment, &folder, &key)
        .map_err(|e| written(e, &key))?;
    tracing::info!(secret = %key, environment = %environment, by = %actor(&caller), "secret deleted");
    replicate(&app, job).await;
    // The name and its history come back; the value it held does not.
    Ok(Json(json!({ "secret": secret_json(&secret, None) })))
}

// ---- the sync pair --------------------------------------------------------

async fn sync_status(State(app): State<Arc<App>>, _caller: Authed) -> Json<Value> {
    let backup = sync_json(&app);
    // The six keys the app reads are at the top level; the nested copy is the
    // same answer with the api version, for a human at a terminal.
    Json(json!({
        "primary": "lucinasecrets",
        "backupUrl": backup["url"],
        "configured": backup["configured"],
        "lastSyncedAt": backup["lastSyncedAt"],
        "pendingCount": backup["pendingCount"],
        "lastError": backup["lastError"],
        "projects": app.vault.project_count(),
        "secrets": app.vault.secret_count(),
        "backup": backup,
    }))
}

async fn sync_flush(State(app): State<Arc<App>>, caller: Owner) -> ApiResult<Json<Value>> {
    let Some(client) = app.backup.as_ref() else {
        return Err(ApiError::bad("no backup vault is configured"));
    };
    let waiting = client.flush(&app.vault).await?;
    let (last_synced_at, last_error, pending) = app.vault.queue_summary();
    tracing::info!(by = %actor(&caller), pending, "the sync queue was flushed");
    Ok(Json(json!({
        "ok": pending == 0,
        "pendingCount": pending,
        "attemptedNow": waiting,
        "lastSyncedAt": last_synced_at,
        "lastError": last_error,
    })))
}

/// Pull everything down from the backup. Local changes the backup never got
/// stay in the queue: an import never drops a write.
async fn sync_import(State(app): State<Arc<App>>, caller: Owner) -> ApiResult<Json<Value>> {
    let Some(client) = app.backup.as_ref() else {
        return Err(ApiError::bad("no backup vault is configured"));
    };
    let counts = client.import_into(&app.vault).await?;
    tracing::info!(by = %actor(&caller), secrets = counts.secrets, "imported from the backup");
    Ok(Json(json!({
        "ok": true,
        "imported": counts,
        "pendingCount": app.vault.pending_count(),
    })))
}

/// Start the retry loop, if there is a backup to retry against.
pub fn spawn_sync_worker(app: Arc<App>) -> Option<tokio::task::JoinHandle<()>> {
    backup::spawn(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(text: &str) -> Body {
        serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
    }

    #[test]
    fn a_body_takes_either_version_s_spelling() {
        let v4 = body(
            r#"{"projectId":"p1","environment":"prod","secretPath":"/lucina","secretValue":"example-vault-pass","type":"shared","secretComment":"note"}"#,
        );
        assert_eq!(v4.project.as_deref(), Some("p1"));
        assert_eq!(v4.secret_path.as_deref(), Some("/lucina"));
        assert_eq!(v4.secret_value.as_deref(), Some("example-vault-pass"));
        assert_eq!(v4.secret_comment.as_deref(), Some("note"));

        let v3 = body(
            r#"{"workspaceId":"p1","secret_path":"/lucina","value":"another-value-pass","comment":"note2"}"#,
        );
        assert_eq!(v3.project.as_deref(), Some("p1"));
        assert_eq!(v3.secret_path.as_deref(), Some("/lucina"));
        assert_eq!(v3.secret_value.as_deref(), Some("another-value-pass"));
        assert_eq!(v3.secret_comment.as_deref(), Some("note2"));

        // an Infisical rename, and a patch that only moves it
        let renamed = body(
            r#"{"newSecretName":"NEW","newSecretPath":"/other","newValue":"third-value-pass"}"#,
        );
        assert_eq!(renamed.new_secret_name.as_deref(), Some("NEW"));
        assert_eq!(renamed.new_secret_path.as_deref(), Some("/other"));
        assert_eq!(renamed.secret_value.as_deref(), Some("third-value-pass"));
        assert_eq!(
            body(r#"{"name":"Lucina","slug":"lucina"}"#).name.as_deref(),
            Some("Lucina")
        );
        assert_eq!(
            body(r#"{"workspaceName":"Tetris"}"#).name.as_deref(),
            Some("Tetris")
        );
        assert!(Body::default().project.is_none());
        // an unknown field is never an error: newer clients send more
        assert!(serde_json::from_str::<Body>(r#"{"secretValue":"x","somethingNew":1}"#).is_ok());
    }

    #[test]
    fn truth_is_spelled_several_ways() {
        for yes in ["true", "True", " true ", "1", "yes"] {
            assert!(truthy(&Some(yes.into())), "{yes}");
        }
        for no in ["false", "0", "", "no", "banana"] {
            assert!(!truthy(&Some(no.into())), "{no}");
        }
        assert!(!truthy(&None));
    }

    #[test]
    fn a_secret_without_a_value_says_so_instead_of_lying() {
        let s = Secret {
            id: "s1".into(),
            project_id: "p1".into(),
            environment: "prod".into(),
            path: "/lucina".into(),
            key: "API_KEY".into(),
            value: "lucina1:opaque".into(),
            comment: "kept quiet".into(),
            version: 3,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-02T00:00:00.000Z".into(),
        };
        let hidden = secret_json(&s, None);
        assert!(hidden.get("secretValue").is_none(), "{hidden}");
        assert_eq!(hidden["secretValueHidden"], json!(true));
        assert_eq!(hidden["secretKey"], "API_KEY");
        assert_eq!(hidden["version"], 3);
        assert_eq!(hidden["secretPath"], "/lucina");
        assert_eq!(hidden["environment"], "prod");
        let shown = secret_json(&s, Some("hunter2-app-password".into()));
        assert_eq!(shown["secretValue"], "hunter2-app-password");
        assert_eq!(shown["secretValueHidden"], json!(false));
        // the sealed string never travels, either way
        assert!(!hidden.to_string().contains("opaque"), "{hidden}");
        assert!(!shown.to_string().contains("lucina1:"), "{shown}");
    }

    #[test]
    fn a_project_is_printed_as_a_workspace() {
        let p = Project {
            id: "p1".into(),
            name: "Lucina".into(),
            slug: "lucina".into(),
            environments: default_environments(),
            backup_project_id: Some("bk1".into()),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        };
        let out = workspace_json(&p);
        assert_eq!(out["id"], "p1");
        assert_eq!(out["slug"], "lucina");
        assert_eq!(out["environments"].as_array().unwrap().len(), 3);
        assert_eq!(out["environments"][0]["slug"], "dev");
        // the id it has over there stays on this side
        assert!(!out.to_string().contains("bk1"), "{out}");
    }

    #[test]
    fn a_folder_is_printed_by_name() {
        assert_eq!(
            folder_json(&Folder {
                id: "f1".into(),
                project_id: "p1".into(),
                environment: "prod".into(),
                path: "/lucina/github".into(),
            })["name"],
            "github"
        );
        let root = folder_json(&Folder {
            id: "f0".into(),
            project_id: "p1".into(),
            environment: "prod".into(),
            path: "/lucina".into(),
        });
        assert_eq!(root["name"], "lucina");
        assert_eq!(root["path"], "/lucina");
    }

    #[test]
    fn a_store_error_becomes_the_status_it_asked_for() {
        let cases = [
            (StoreError::NotFound("secret X".into()), 404),
            (StoreError::Exists("project y".into()), 409),
            (StoreError::Bad("no name".into()), 400),
            (StoreError::Crypto(crate::crypto::CryptoError::Corrupt), 500),
            (StoreError::Json, 500),
        ];
        for (err, want) in cases {
            let api = ApiError::from(err);
            assert_eq!(api.status.as_u16(), want, "{want}");
        }
        // a 500 says what is wrong in general, never a path or a value
        let five = ApiError::from(StoreError::Crypto(crate::crypto::CryptoError::Io(
            "/var/empty/private/vault.enc: permission denied".into(),
        )));
        assert_eq!(five.message, "the vault could not be written");
    }

    #[tokio::test]
    async fn an_error_answer_is_infisical_s_shape() {
        let e = ApiError::unauthorized("the access token is not valid or has expired");
        assert!(e.www_authenticate);
        let resp = e.into_response();
        assert_eq!(resp.status(), 401);
        assert_eq!(resp.headers()[header::WWW_AUTHENTICATE], "Bearer");
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["statusCode"], 401);
        assert_eq!(json["error"], "Unauthorized");
        assert_eq!(
            json["message"],
            "the access token is not valid or has expired"
        );

        let plain = ApiError::new(StatusCode::IM_A_TEAPOT, "odd").into_response();
        let bytes = axum::body::to_bytes(plain.into_body(), 4096).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"], "Error");
        assert!(reason(StatusCode::NOT_FOUND) == "Not Found");
    }
}
