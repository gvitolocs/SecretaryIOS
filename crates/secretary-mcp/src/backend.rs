//! Client for secretary-server's `/v1` API (docs/server-api.md).
//!
//! Every call uses the MCP service's own device token
//! (`SECRETARY_MCP_BACKEND_TOKEN_FILE`), except `GET /v1/insights/summary`
//! (the service token) and the owner password check of the OAuth login
//! (`POST /v1/session`, no token). Bodies and secrets are never logged.

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE, COOKIE, RETRY_AFTER, SET_COOKIE};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};

/// Chat is an LLM turn: secretary-server waits up to 120 s.
pub const CHAT_TIMEOUT: Duration = Duration::from_secs(125);
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// Lucina's own diagnostic on a refusal, kept in one box so [`BackendError`]
/// stays small enough to return by value (LS-C020).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackendDiag {
    /// Lucina's own diagnostic code, as secretary-server passes it (`diagCode`),
    /// e.g. `BROWSER_UNAVAILABLE`.
    pub diag_code: Option<String>,
    /// What the call had to carry, in Lucina's words (`expected`).
    pub expected: Option<String>,
    /// What to do next, in Lucina's words (`hint`).
    pub hint: Option<String>,
    /// The Lucinet tab the refusal happened on, as Lucina's one-line summary
    /// (`Lucinet tab #3 "GitHub" (https://…) [4 tabs open]`).
    pub lucinet_tab: Option<String>,
}

/// A failed backend call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendError {
    /// HTTP status from secretary-server; 0 when no response arrived.
    pub status: u16,
    /// secretary-server's `error.code` (or the engine `code`), or one of
    /// `backend_unreachable`, `backend_timeout`, `backend_not_configured`,
    /// `backend_bad_response`.
    pub code: String,
    pub message: String,
    /// `Retry-After` seconds on a 429.
    pub retry_after: Option<u64>,
    /// Lucina's diagnostic when she sent one, `None` when she sent none (LS-C020).
    pub diag: Option<Box<BackendDiag>>,
}

impl BackendError {
    fn local(code: &str, message: impl Into<String>) -> Self {
        Self {
            status: 0,
            code: code.into(),
            message: message.into(),
            retry_after: None,
            diag: None,
        }
    }

    /// Lucina's own diagnostic code (`diagCode`), when she sent one.
    pub fn diag_code(&self) -> Option<&str> {
        self.diag.as_ref().and_then(|d| d.diag_code.as_deref())
    }

    /// What the call had to carry, in Lucina's words.
    pub fn expected(&self) -> Option<&str> {
        self.diag.as_ref().and_then(|d| d.expected.as_deref())
    }

    /// What to do next, in Lucina's words.
    pub fn hint(&self) -> Option<&str> {
        self.diag.as_ref().and_then(|d| d.hint.as_deref())
    }

    /// The Lucinet tab the refusal happened on, as Lucina states it.
    pub fn lucinet_tab(&self) -> Option<&str> {
        self.diag.as_ref().and_then(|d| d.lucinet_tab.as_deref())
    }

    /// v2 shopping missing on this deployment (route or Lucina side), as
    /// opposed to a real `list_not_found` / `item_not_found`.
    pub fn is_v2_unavailable(&self) -> bool {
        self.status == 502
            || self.status == 404
                && !matches!(self.code.as_str(), "list_not_found" | "item_not_found")
    }
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.status == 0 {
            write!(f, "{}: {}", self.code, self.message)
        } else {
            write!(f, "{} (HTTP {}): {}", self.code, self.status, self.message)
        }
    }
}

pub type BResult<T> = Result<T, BackendError>;

/// Which credential a call carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cred {
    Device,
    Service,
    /// `SECRETARY_MCP_AGENTS_TOKEN_FILE`, for `/v1/agents/*` only.
    Agents,
    None,
}

/// A QR sign-in request opened on secretary-server (`POST /v1/session/qr`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrRequest {
    pub code: String,
    pub short_code: String,
    pub poll_token: String,
    pub expires_in: u64,
}

/// Where a QR sign-in request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrPoll {
    Pending,
    Approved,
    Denied,
    Expired,
}

/// Result of the owner password check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerCheck {
    Ok,
    Invalid,
    /// Locked out or rate limited; retry after this many seconds.
    Locked(u64),
}

#[derive(Clone)]
pub struct Backend {
    http: reqwest::Client,
    base: String,
    device_token: Option<String>,
    service_token: Option<String>,
    agents_token: Option<String>,
}

impl Backend {
    pub fn new(base: &str, device_token: Option<String>, service_token: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("secretary-mcp/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            device_token,
            service_token,
            agents_token: None,
        }
    }

    /// The service token `/v1/agents/*` calls carry (`crate::agents`).
    pub fn with_agents_token(mut self, token: Option<String>) -> Self {
        self.agents_token = token;
        self
    }

    pub fn has_agents_token(&self) -> bool {
        self.agents_token.is_some()
    }

    pub fn has_device_token(&self) -> bool {
        self.device_token.is_some()
    }

    pub fn has_service_token(&self) -> bool {
        self.service_token.is_some()
    }

    #[allow(clippy::too_many_arguments)]
    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        cred: Cred,
        timeout: Duration,
        extra: HeaderMap,
    ) -> BResult<(StatusCode, HeaderMap, Value)> {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .timeout(timeout)
            .headers(extra);
        if !query.is_empty() {
            req = req.query(query);
        }
        let token = match cred {
            Cred::Device => Some(self.device_token.as_deref().ok_or_else(|| {
                BackendError::local(
                    "backend_not_configured",
                    "SECRETARY_MCP_BACKEND_TOKEN_FILE is not set",
                )
            })?),
            Cred::Service => Some(self.service_token.as_deref().ok_or_else(|| {
                BackendError::local(
                    "backend_not_configured",
                    "SECRETARY_MCP_SERVICE_TOKEN_FILE is not set",
                )
            })?),
            Cred::Agents => Some(self.agents_token.as_deref().ok_or_else(|| {
                BackendError::local(
                    "agents_not_configured",
                    "SECRETARY_MCP_AGENTS_TOKEN_FILE is not set",
                )
            })?),
            Cred::None => None,
        };
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                BackendError::local("backend_timeout", "secretary-server did not answer in time")
            } else {
                BackendError::local("backend_unreachable", e.without_url().to_string())
            }
        })?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.bytes().await.map_err(|e| {
            if e.is_timeout() {
                BackendError::local("backend_timeout", "secretary-server did not answer in time")
            } else {
                BackendError::local("backend_unreachable", e.without_url().to_string())
            }
        })?;
        let value: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        if status.is_success() {
            return Ok((status, headers, value));
        }
        let mut err = error_from(status, &value);
        err.retry_after = headers
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok());
        Err(err)
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> BResult<Value> {
        self.send(
            method,
            path,
            query,
            body,
            Cred::Device,
            DEFAULT_TIMEOUT,
            HeaderMap::new(),
        )
        .await
        .map(|(_, _, v)| v)
    }

    /// Library reads accept either the configured device or Lucina service token.
    pub async fn library_get(&self, path: &str, query: &[(&str, String)]) -> BResult<Value> {
        self.send(
            Method::GET,
            path,
            query,
            None,
            if self.has_device_token() {
                Cred::Device
            } else {
                Cred::Service
            },
            DEFAULT_TIMEOUT,
            HeaderMap::new(),
        )
        .await
        .map(|(_, _, v)| v)
    }

    /// Generate an extractive brief; the caller's MCP write scope is checked first.
    pub async fn library_brief(&self, id: &str) -> BResult<Value> {
        self.send(
            Method::POST,
            &format!("/v1/library/books/{}/brief", seg(id)),
            &[],
            Some(&json!({})),
            if self.has_device_token() {
                Cred::Device
            } else {
                Cred::Service
            },
            DEFAULT_TIMEOUT,
            HeaderMap::new(),
        )
        .await
        .map(|(_, _, v)| v)
    }

    /// A `/v1/agents/*` call with the agents service token (never the device
    /// token), its own deadline and the caller headers (`crate::agents`).
    pub(crate) async fn send_agents(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        timeout: Duration,
        extra: HeaderMap,
    ) -> BResult<Value> {
        self.send(method, path, query, body, Cred::Agents, timeout, extra)
            .await
            .map(|(_, _, v)| v)
    }

    /// A device-token call with its own deadline and headers (`crate::computer`).
    pub(crate) async fn send_device(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
        extra: HeaderMap,
    ) -> BResult<Value> {
        self.send(method, path, &[], body, Cred::Device, timeout, extra)
            .await
            .map(|(_, _, v)| v)
    }

    /// A device-token call with a query and headers (`crate::ops`).
    pub(crate) async fn send_device_query(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        extra: HeaderMap,
    ) -> BResult<Value> {
        self.send(
            method,
            path,
            query,
            body,
            Cred::Device,
            DEFAULT_TIMEOUT,
            extra,
        )
        .await
        .map(|(_, _, v)| v)
    }

    /// A device-token GET whose answer is not JSON (the AU campus map PNG):
    /// its content type and body. Failures are classified like JSON calls.
    pub(crate) async fn get_device_bytes(
        &self,
        path: &str,
        query: &[(&str, String)],
        extra: HeaderMap,
    ) -> BResult<(String, Vec<u8>)> {
        let token = self.device_token.as_deref().ok_or_else(|| {
            BackendError::local(
                "backend_not_configured",
                "SECRETARY_MCP_BACKEND_TOKEN_FILE is not set",
            )
        })?;
        let transport = |e: reqwest::Error| {
            if e.is_timeout() {
                BackendError::local("backend_timeout", "secretary-server did not answer in time")
            } else {
                BackendError::local("backend_unreachable", e.without_url().to_string())
            }
        };
        let resp = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .timeout(DEFAULT_TIMEOUT)
            .headers(extra)
            .bearer_auth(token)
            .send()
            .await
            .map_err(transport)?;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let retry_after = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok());
        let bytes = resp.bytes().await.map_err(transport)?;
        if status.is_success() {
            return Ok((content_type, bytes.to_vec()));
        }
        let mut err = error_from(
            status,
            &serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        );
        err.retry_after = retry_after;
        Err(err)
    }

    pub async fn get(&self, path: &str, query: &[(&str, String)]) -> BResult<Value> {
        self.call(Method::GET, path, query, None).await
    }

    /// A `/v1/media` route behind Caddy, with the device token. `(bytes, content type)`.
    pub(crate) async fn media(
        &self,
        origin: &str,
        path: &str,
        query: &[(&str, String)],
        max_bytes: usize,
    ) -> BResult<(Vec<u8>, String)> {
        let token = self
            .device_token
            .as_deref()
            .ok_or_else(|| BackendError::local("backend_not_configured", "no device token"))?;
        let transport = |e: reqwest::Error| {
            if e.is_timeout() {
                BackendError::local(
                    "backend_timeout",
                    "the media library did not answer in time",
                )
            } else {
                BackendError::local("backend_unreachable", e.without_url().to_string())
            }
        };
        let resp = self
            .http
            .get(format!("{origin}{path}"))
            .query(query)
            .timeout(DEFAULT_TIMEOUT)
            .bearer_auth(token)
            .send()
            .await
            .map_err(transport)?;
        let status = resp.status();
        if !status.is_success() {
            return Err(BackendError {
                status: status.as_u16(),
                code: "media_error".into(),
                message: format!("the media library answered HTTP {}", status.as_u16()),
                retry_after: None,
                diag: None,
            });
        }
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let bytes = resp.bytes().await.map_err(transport)?;
        if bytes.len() > max_bytes {
            return Err(BackendError::local(
                "backend_bad_response",
                "the picture is too large",
            ));
        }
        Ok((bytes.to_vec(), content_type))
    }

    /// Decision creation has a 60 s server deadline, plus transport headroom.
    pub async fn create_decision(&self, body: &Value) -> BResult<Value> {
        self.send_device(
            Method::POST,
            "/v1/decisions",
            Some(body),
            Duration::from_secs(65),
            HeaderMap::new(),
        )
        .await
    }

    pub async fn post(&self, path: &str, body: &Value) -> BResult<Value> {
        self.call(Method::POST, path, &[], Some(body)).await
    }

    pub async fn patch(&self, path: &str, body: &Value) -> BResult<Value> {
        self.call(Method::PATCH, path, &[], Some(body)).await
    }

    pub async fn delete(&self, path: &str) -> BResult<Value> {
        self.call(Method::DELETE, path, &[], None).await
    }

    /// `POST /v1/chat` as the web channel.
    // The turn enters as channel `web`. Lucina recognises the `mcp-<caller>`
    // session id and `[via Lucina MCP, from …]` prefix, tagging both timeline
    // items with meta.via = "mcp" and meta.caller; clients label them by caller.
    pub async fn chat(&self, body: &Value) -> BResult<Value> {
        let mut h = HeaderMap::new();
        h.insert("x-secretary-client", HeaderValue::from_static("web"));
        self.send(
            Method::POST,
            "/v1/chat",
            &[],
            Some(body),
            Cred::Device,
            CHAT_TIMEOUT,
            h,
        )
        .await
        .map(|(_, _, v)| v)
    }

    /// `GET /v1/insights/summary` with the service token.
    pub async fn insights(&self, timezone: &str, workouts: u32) -> BResult<Value> {
        let q = [
            ("timezone", timezone.to_owned()),
            ("workouts", workouts.to_string()),
        ];
        self.send(
            Method::GET,
            "/v1/insights/summary",
            &q,
            None,
            Cred::Service,
            DEFAULT_TIMEOUT,
            HeaderMap::new(),
        )
        .await
        .map(|(_, _, v)| v)
    }

    /// `GET /v1/health` (no auth).
    pub async fn health(&self) -> BResult<Value> {
        self.send(
            Method::GET,
            "/v1/health",
            &[],
            None,
            Cred::None,
            Duration::from_secs(5),
            HeaderMap::new(),
        )
        .await
        .map(|(_, _, v)| v)
    }

    /// `GET /v1/session` with the device token: is it still accepted?
    pub async fn token_accepted(&self) -> BResult<bool> {
        let v = self
            .send(
                Method::GET,
                "/v1/session",
                &[],
                None,
                Cred::Device,
                Duration::from_secs(5),
                HeaderMap::new(),
            )
            .await?
            .2;
        Ok(v.get("authenticated")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    /// Opens a QR sign-in request on secretary-server for the browser at
    /// `client_ip` (sent as `X-Forwarded-For`, so the server's per-IP limit and
    /// the approving app's "where from" screen see the real client).
    pub async fn qr_create(&self, client_ip: &str, user_agent: &str) -> BResult<QrRequest> {
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(client_ip) {
            h.insert("x-forwarded-for", v);
        }
        if let Ok(v) = HeaderValue::from_str(user_agent) {
            h.insert(reqwest::header::USER_AGENT, v);
        }
        let (_, _, v) = self
            .send(
                Method::POST,
                "/v1/session/qr",
                &[],
                None,
                Cred::None,
                DEFAULT_TIMEOUT,
                h,
            )
            .await?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        match (s("code"), s("shortCode"), s("pollToken")) {
            (Some(code), Some(short_code), Some(poll_token)) => Ok(QrRequest {
                code,
                short_code,
                poll_token,
                expires_in: v.get("expiresIn").and_then(Value::as_u64).unwrap_or(120),
            }),
            _ => Err(BackendError::local(
                "backend_bad_response",
                "QR sign-in answer without codes",
            )),
        }
    }

    /// The SVG of the QR code of a live request's approve link.
    pub async fn qr_image(&self, code: &str, client_ip: &str) -> BResult<String> {
        let resp = self
            .http
            .get(format!("{}/v1/session/qr/image", self.base))
            .query(&[("c", code)])
            .header("x-forwarded-for", client_ip)
            .timeout(DEFAULT_TIMEOUT)
            .send()
            .await
            .map_err(|e| BackendError::local("backend_unreachable", e.without_url().to_string()))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| BackendError::local("backend_unreachable", e.without_url().to_string()))?;
        if !status.is_success()
            || !body.trim_start().starts_with("<?xml") && !body.trim_start().starts_with("<svg")
        {
            return Err(BackendError {
                status: status.as_u16(),
                code: "qr_image".into(),
                message: "no QR image".into(),
                retry_after: None,
                diag: None,
            });
        }
        Ok(body)
    }

    /// Polls a QR request with its poll token. An approval is consumed by the
    /// server (single use) and answers with a browser session cookie that this
    /// service never keeps: it is ended at once, like in [`Self::check_owner`].
    pub async fn qr_poll(&self, poll_token: &str, client_ip: &str) -> BResult<QrPoll> {
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(client_ip) {
            h.insert("x-forwarded-for", v);
        }
        let (_, headers, v) = self
            .send(
                Method::GET,
                "/v1/session/qr/poll",
                &[("t", poll_token.to_owned())],
                None,
                Cred::None,
                DEFAULT_TIMEOUT,
                h.clone(),
            )
            .await?;
        match v.get("status").and_then(Value::as_str) {
            Some("pending") => Ok(QrPoll::Pending),
            Some("denied") => Ok(QrPoll::Denied),
            Some("approved") => {
                if let Some(cookie) = session_cookie(&headers) {
                    let mut del = h;
                    if let Ok(c) = HeaderValue::from_str(&cookie) {
                        del.insert(COOKIE, c);
                    }
                    del.insert("x-secretary-csrf", HeaderValue::from_static("1"));
                    del.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                    if let Err(e) = self
                        .send(
                            Method::DELETE,
                            "/v1/session",
                            &[],
                            None,
                            Cred::None,
                            DEFAULT_TIMEOUT,
                            del,
                        )
                        .await
                    {
                        tracing::warn!(code = %e.code, "could not end the QR login check session");
                    }
                }
                Ok(QrPoll::Approved)
            }
            _ => Ok(QrPoll::Expired),
        }
    }

    /// Check the owner's email + password with secretary-server's own login
    /// (`POST /v1/session`): its Argon2 store, lockout and per-IP limit stay
    /// the single source of truth. The browser session it creates is ended
    /// at once (`DELETE /v1/session`). `client_ip` goes in
    /// `X-Forwarded-For` so the server's per-IP limit sees the real client
    /// (secretary-server runs with `SECRETARY_TRUST_PROXY=1`).
    pub async fn check_owner(
        &self,
        email: &str,
        password: &str,
        client_ip: &str,
    ) -> BResult<OwnerCheck> {
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(client_ip) {
            h.insert("x-forwarded-for", v);
        }
        let body = json!({"email": email, "password": password});
        match self
            .send(
                Method::POST,
                "/v1/session",
                &[],
                Some(&body),
                Cred::None,
                DEFAULT_TIMEOUT,
                h.clone(),
            )
            .await
        {
            Ok((_, headers, _)) => {
                if let Some(cookie) = session_cookie(&headers) {
                    let mut del = h;
                    if let Ok(v) = HeaderValue::from_str(&cookie) {
                        del.insert(COOKIE, v);
                    }
                    del.insert("x-secretary-csrf", HeaderValue::from_static("1"));
                    del.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                    if let Err(e) = self
                        .send(
                            Method::DELETE,
                            "/v1/session",
                            &[],
                            None,
                            Cred::None,
                            DEFAULT_TIMEOUT,
                            del,
                        )
                        .await
                    {
                        tracing::warn!(code = %e.code, "could not end the login check session");
                    }
                }
                Ok(OwnerCheck::Ok)
            }
            Err(e) if e.status == 401 || e.status == 400 => Ok(OwnerCheck::Invalid),
            Err(e) if e.status == 429 => Ok(OwnerCheck::Locked(e.retry_after.unwrap_or(60))),
            Err(e) => Err(e),
        }
    }
}

/// `sec_session=<v>` from a `Set-Cookie`, ready for a `Cookie` header.
fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers.get_all(SET_COOKIE).iter().find_map(|v| {
        let s = v.to_str().ok()?;
        let pair = s.split(';').next()?.trim();
        pair.starts_with("sec_session=").then(|| pair.to_owned())
    })
}

/// One diagnostic field of a refusal, from the `error` object or beside it:
/// secretary-server puts Lucina's inside `error`, an engine's at the top level.
fn diag_field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get("error")
        .and_then(|e| e.get(key))
        .or_else(|| v.get(key))
}

fn diag_text(v: &Value, key: &str) -> Option<String> {
    diag_field(v, key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The Lucinet tab a refusal happened on, as Lucina states it:
/// `Lucinet tab #3 "GitHub" (https://…) [4 tabs open]`.
fn diag_tab(v: &Value) -> Option<String> {
    let t = diag_field(v, "lucinet_tab")?;
    let s = match t {
        Value::String(s) => s.as_str(),
        other => other.get("summary").and_then(Value::as_str)?,
    };
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

fn error_from(status: StatusCode, v: &Value) -> BackendError {
    // secretary-server: {"error": {"code", "message"}}; engines: {ok:false, code, error}.
    let (code, message) = match v.get("error") {
        Some(Value::Object(o)) => (
            o.get("code").and_then(Value::as_str).map(str::to_owned),
            o.get("message").and_then(Value::as_str).map(str::to_owned),
        ),
        Some(Value::String(msg)) => (
            v.get("code").and_then(Value::as_str).map(str::to_owned),
            Some(msg.clone()),
        ),
        _ => (None, None),
    };
    // Lucina's own AI-first diagnostic, when she sent one (LS-C020): her code
    // (`diagCode`), what she expected and her hint, and the tab the refusal
    // happened on. The model gets her wording instead of a bare HTTP status.
    let diag = BackendDiag {
        diag_code: diag_text(v, "diagCode"),
        expected: diag_text(v, "expected"),
        hint: diag_text(v, "hint"),
        lucinet_tab: diag_tab(v),
    };
    let sent = diag.diag_code.is_some()
        || diag.expected.is_some()
        || diag.hint.is_some()
        || diag.lucinet_tab.is_some();
    BackendError {
        status: status.as_u16(),
        code: code.unwrap_or_else(|| format!("http_{}", status.as_u16())),
        message: message.unwrap_or_else(|| status.canonical_reason().unwrap_or("error").to_owned()),
        retry_after: None,
        diag: sent.then(|| Box::new(diag)),
    }
}

/// Percent-encode one path segment (ids are validated first; this is a
/// second line of defence).
pub fn seg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_shapes() {
        let e = error_from(
            StatusCode::NOT_FOUND,
            &json!({"error": {"code": "list_not_found", "message": "no list"}}),
        );
        assert_eq!((e.status, e.code.as_str()), (404, "list_not_found"));
        assert!(!e.is_v2_unavailable());
        let e = error_from(
            StatusCode::NOT_FOUND,
            &json!({"error": {"code": "not_found"}}),
        );
        assert!(e.is_v2_unavailable());
        let e = error_from(StatusCode::BAD_GATEWAY, &Value::Null);
        assert_eq!(e.code, "http_502");
        assert!(e.is_v2_unavailable());
        let e = error_from(
            StatusCode::CONFLICT,
            &json!({"ok": false, "code": "conflict", "error": "State changed."}),
        );
        assert_eq!(
            (e.code.as_str(), e.message.as_str()),
            ("conflict", "State changed.")
        );
    }

    #[test]
    fn segments_and_cookies() {
        assert_eq!(seg("tl_01:a.b"), "tl_01:a.b");
        assert_eq!(seg("a/b c"), "a%2Fb%20c");
        let mut h = HeaderMap::new();
        h.append(SET_COOKIE, HeaderValue::from_static("other=1; Path=/"));
        h.append(
            SET_COOKIE,
            HeaderValue::from_static("sec_session=abc; HttpOnly; Secure; SameSite=Strict"),
        );
        assert_eq!(session_cookie(&h).as_deref(), Some("sec_session=abc"));
    }
}
