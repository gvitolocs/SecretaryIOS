//! Dynamic plugins (LT-C007), Lucina's half: the registry of local plugin
//! services and the proxy the Secretary gateway uses for their UI and API.
//!
//! Routes (under `/api/secretary`, so behind `api::bearer_ok`):
//! - `GET  /api/secretary/plugins`               `{ok, plugins:[{id,url,online,…}]}`
//! - `ANY  /api/secretary/plugins/{id}`          the service root
//! - `ANY  /api/secretary/plugins/{id}/{*rest}`  anything under it
//!
//! The list entry carries, beside `name`/`version`/`description`/`icon`, the
//! manifest's `capabilities` and `plays` (TC-C048) — a bounded list of short
//! lower-case words — so the gateway can see which plugin is a screen without
//! fetching each manifest itself.
//!
//! A plugin is a plain HTTP service on this machine. Only loopback is ever
//! talked to: `http://127.0.0.1:PORT`, `http://localhost:PORT` or
//! `http://[::1]:PORT`, from the built-in `lucina-trading` entry plus the
//! optional `~/.config/lucina-rs/plugins.toml` (`LUCINA_PLUGINS_CONFIG` says
//! where):
//!
//! ```toml
//! [plugins]
//! lucina-trading = "http://127.0.0.1:18768"
//! my-local-app   = "http://localhost:3000"
//! ```
//!
//! An entry with a bad id or a non-loopback URL is dropped at load, with a
//! warning; the file is re-read on every request so an edit needs no restart.
//! Nothing here follows a redirect either: a plugin that answers
//! `302 http://evil/` is handed to the caller as is, never fetched by this server.
//!
//! Cookies and authorizations go neither way. A plugin gets `content-type` and
//! `accept` and nothing about the session; the caller gets the plugin's status,
//! body and content type.
//!
//! A plugin that must tell a call from Lucina's owner-gated route apart from any
//! other process on the machine reads `X-Lucina-Plugin-Token`. Its value is the
//! trimmed contents of `~/.config/lucina-rs/plugin-tokens/<id>`
//! (`LUCINA_PLUGIN_TOKENS_DIR` says where), read fresh per request. The file must be
//! regular, owner-only (no group or other bits), owned by the running user and
//! 32..4096 bytes; one that fails a check is ignored with a single warning naming the
//! rule, never the token. No file is no header. A caller's own `X-Lucina-Plugin-Token`
//! is never forwarded — only the file's token reaches the plugin.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::ApiError;

/// The plugin service this registry always knows; the port
/// [`crate::bridges`] runs her trading self on.
pub const TRADING_ID: &str = "lucina-trading";
pub const TRADING_URL: &str = "http://127.0.0.1:18768";
/// `LUCINA_PLUGINS_CONFIG` else `~/.config/lucina-rs/plugins.toml`.
const CONFIG_ENV: &str = "LUCINA_PLUGINS_CONFIG";
const CONFIG_FILE: &str = ".config/lucina-rs/plugins.toml";
/// A request body forwarded to a plugin.
pub const MAX_BODY: usize = 2 * 1024 * 1024;
/// `GET {plugin}/plugin.json` of the list route.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// The `capabilities` / `plays` a manifest may name: a short list of short words.
const MAX_WORDS: usize = 16;
const MAX_WORD: usize = 32;
/// A forwarded plugin call.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(30);
/// `LUCINA_PLUGIN_TOKENS_DIR` else `~/.config/lucina-rs/plugin-tokens`.
const TOKENS_DIR_ENV: &str = "LUCINA_PLUGIN_TOKENS_DIR";
const TOKENS_DIR_FILE: &str = ".config/lucina-rs/plugin-tokens";
/// The header that tells a local plugin the call came through Lucina's owner-gated route.
const PLUGIN_TOKEN_HEADER: &str = "x-lucina-plugin-token";
/// A token file is at least and at most this many bytes.
const MIN_TOKEN_BYTES: u64 = 32;
const MAX_TOKEN_BYTES: u64 = 4096;

fn http() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(concat!("lucina-server/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_millis(1500))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("http client")
    })
}

/// One configured plugin service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPlugin {
    pub id: String,
    /// Normalized origin, no path and no trailing slash: `http://127.0.0.1:18768`.
    pub base: String,
}

/// A plugin id: `[a-z0-9][a-z0-9-]{0,63}`, so it is always one safe path segment.
pub fn valid_plugin_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        _ => return false,
    }
    id.len() <= 64 && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The host as it was written, before the URL parser had its say: a parser turns
/// `http://2130706433/` into `http://127.0.0.1/`, and only the second spelling is
/// an address somebody configured on purpose.
fn typed_host(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let after = lower.split_once("://").map_or("", |(_, rest)| rest);
    let host = after.split(['/', '?', '#']).next().unwrap_or("");
    let host = match host.split_once('@').map(|(_, h)| h) {
        Some(h) => h,
        None => host,
    };
    let bare = match host.find(']') {
        // An IPv6 literal keeps its brackets until the port.
        Some(i) if host.starts_with('[') => &host[..=i],
        _ => host.split(':').next().unwrap_or(host),
    };
    bare.trim_matches(['[', ']']).to_owned()
}

/// Strict loopback `http` origin, or the error saying what is wrong. Only the
/// three spellings of this machine, each as an address or the name
/// `localhost`: no host is ever resolved, so no name can point somewhere else.
pub fn loopback_base(raw: &str) -> Result<String, ApiError> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| bad_url("not a valid URL"))?;
    if url.scheme() != "http" {
        return Err(bad_url("must be http:// on this machine"));
    }
    let host = url.host_str().ok_or_else(|| bad_url("no host"))?;
    if typed_host(raw) != host.trim_matches(['[', ']']).to_ascii_lowercase() {
        return Err(bad_url(
            "write the address as 127.0.0.1, localhost or [::1]",
        ));
    }
    let norm = if host.eq_ignore_ascii_case("localhost") {
        "localhost".to_owned()
    } else if let Ok(v4) = host.parse::<Ipv4Addr>() {
        if !v4.is_loopback() {
            return Err(bad_url("only 127.0.0.1, localhost or [::1] is allowed"));
        }
        v4.to_string()
    } else if let Ok(v6) = host.trim_matches(['[', ']']).parse::<Ipv6Addr>() {
        if !v6.is_loopback() {
            return Err(bad_url("only 127.0.0.1, localhost or [::1] is allowed"));
        }
        format!("[{v6}]")
    } else {
        return Err(bad_url("only 127.0.0.1, localhost or [::1] is allowed"));
    };
    let port = url
        .port_or_known_default()
        .filter(|p| *p != 0)
        .ok_or_else(|| bad_url("needs a port"))?;
    Ok(format!("http://{norm}:{port}"))
}

fn bad_url(why: &str) -> ApiError {
    ApiError::bad_request(format!("plugin url: {why}"))
}

#[derive(Deserialize)]
struct PluginsFile {
    #[serde(default)]
    plugins: BTreeMap<String, String>,
}

/// The registry from the environment and a config file's contents (pure, for
/// tests). A bad entry is dropped, never fatal: one typo in the file must not
/// take the plugin routes down.
pub fn registry_from(trading_url: Option<&str>, config: Option<&str>) -> Vec<LocalPlugin> {
    let mut out = BTreeMap::new();
    push(&mut out, TRADING_ID, trading_url.unwrap_or(TRADING_URL));
    if let Some(text) = config {
        match toml::from_str::<PluginsFile>(text) {
            Ok(file) => {
                for (id, url) in file.plugins {
                    push(&mut out, &id, &url);
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "plugins.toml unreadable; the built-ins only")
            }
        }
    }
    out.into_values().collect()
}

fn push(out: &mut BTreeMap<String, LocalPlugin>, id: &str, url: &str) {
    if !valid_plugin_id(id) {
        tracing::warn!(id, "plugins.toml: bad plugin id, skipped");
        return;
    }
    match loopback_base(url) {
        Ok(base) => {
            out.insert(
                id.to_owned(),
                LocalPlugin {
                    id: id.to_owned(),
                    base,
                },
            );
        }
        Err(e) => {
            tracing::warn!(id, error = %e.message, "plugins.toml: upstream refused, skipped")
        }
    }
}

fn config_text() -> Option<String> {
    let path = std::env::var(CONFIG_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(CONFIG_FILE)))?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "plugins.toml unreadable");
            None
        }
    }
}

/// The live registry.
pub fn load() -> Vec<LocalPlugin> {
    registry_from(
        std::env::var("LUCINA_TRADING_URL").ok().as_deref(),
        config_text().as_deref(),
    )
}

/// Where token files live: `LUCINA_PLUGIN_TOKENS_DIR`, else
/// `~/.config/lucina-rs/plugin-tokens`. `None` when neither can be resolved, so no
/// token is ever read.
fn tokens_dir() -> Option<PathBuf> {
    std::env::var(TOKENS_DIR_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(TOKENS_DIR_FILE)))
}

/// One plugin's token from `dir`, read fresh (no caching, like `plugins.toml`). `None`
/// when there is no file or the file fails a check. A file that fails is warned about
/// once, by the rule it broke, and its contents are never logged: a regular file, no
/// group or other bits, owned by the running user, 32..4096 bytes.
fn token_in(dir: &Path, id: &str) -> Option<String> {
    let path = dir.join(id);
    // `symlink_metadata` so a link is seen as the link it is, never as its target.
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return None; // no file, or a path we cannot stat: the unchanged no-token case
    };
    let bad = if !meta.is_file() {
        Some("not_a_file")
    } else if meta.mode() & 0o077 != 0 {
        Some("mode")
    } else {
        // SAFETY: geteuid has no preconditions.
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            Some("owner")
        } else if meta.size() < MIN_TOKEN_BYTES || meta.size() > MAX_TOKEN_BYTES {
            Some("size")
        } else {
            None
        }
    };
    if let Some(rule) = bad {
        tracing::warn!(id, rule, "plugin token file ignored");
        return None;
    }
    let trimmed = std::fs::read_to_string(&path).ok()?.trim().to_owned();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// The header value that says this call came through Lucina, for one plugin: the
/// trimmed token from its file, when there is one we may send. The token itself is
/// never logged or echoed here.
fn token_header(dir: Option<&Path>, id: &str) -> Option<HeaderValue> {
    let token = dir.and_then(|d| token_in(d, id))?;
    HeaderValue::from_str(&token).ok()
}

/// The path after `/api/secretary/plugins/{id}`: the decoded segments of the
/// request, put back on the wire as one safe path.
fn upstream_path(segments: &[String]) -> String {
    segments
        .iter()
        .map(|s| {
            s.bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                        (b as char).to_string()
                    }
                    _ => format!("%{b:02X}"),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// A segment the caller is allowed to put under a plugin's own directory: a name,
/// not a step and not a separator. `api.rs` hands these over decoded, so `%2e%2e`
/// is `..` by the time it gets here — and encoding it again would put a directory
/// step back on the wire. A segment outside this is a 404, before anything is fetched.
fn tail_is_safe(segments: &[String]) -> bool {
    segments.iter().enumerate().all(|(i, seg)| {
        seg != "."
            && seg != ".."
            && !seg.contains('/')
            && !seg.contains('\\')
            && (i + 1 == segments.len() || !seg.is_empty())
    })
}

fn unavailable(e: &reqwest::Error) -> ApiError {
    tracing::warn!(timeout = e.is_timeout(), "plugin upstream unreachable");
    ApiError::new(
        503,
        "plugin_unavailable",
        "the plugin service is not answering",
    )
}

/// A capability or play word: lower-case letters, digits and a dash, at most
/// [`MAX_WORD`] of them. Anything else is not a word.
fn is_word(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_WORD
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A manifest's `capabilities` or `plays`, read to a bounded, deduped list of words:
/// a non-array is no list, an element that is not a word is dropped, and any word
/// past [`MAX_WORDS`] is dropped. Lucina hands these through to the gateway unchanged
/// in shape from what the plugin declared, only bounded.
fn word_list(v: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = v.and_then(Value::as_array) {
        for item in arr {
            if out.len() >= MAX_WORDS {
                break;
            }
            if let Some(s) = item.as_str() {
                let s = s.trim();
                if is_word(s) && !out.iter().any(|w| w == s) {
                    out.push(s.to_owned());
                }
            }
        }
    }
    out
}

/// `GET /api/secretary/plugins`: every configured plugin and whether it answers
/// `GET /plugin.json`. The probe carries the plugin's token when it has one.
async fn list(reg: &[LocalPlugin], dir: Option<&Path>) -> Response {
    let mut plugins = Vec::with_capacity(reg.len());
    for p in reg {
        let mut probe = http()
            .get(format!("{}/plugin.json", p.base))
            .timeout(PROBE_TIMEOUT);
        if let Some(v) = token_header(dir, &p.id) {
            probe = probe.header(HeaderName::from_static(PLUGIN_TOKEN_HEADER), v);
        }
        let manifest = match probe.send().await.and_then(|r| r.error_for_status()) {
            Ok(r) => r.json::<Value>().await.ok().filter(Value::is_object),
            Err(_) => None,
        };
        let mut entry = json!({
            "id": p.id,
            "url": p.base,
            "online": manifest.is_some(),
        });
        if let Some(m) = manifest {
            for key in ["name", "version", "description", "icon"] {
                if let Some(v) = m.get(key) {
                    entry[key] = v.clone();
                }
            }
            // TC-C048: a plugin that can play media declares it here, and the gateway
            // reads it from this entry — bounded, and only when the manifest names it.
            for key in ["capabilities", "plays"] {
                if m.get(key).is_some() {
                    entry[key] = json!(word_list(m.get(key)));
                }
            }
        }
        plugins.push(entry);
    }
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        json!({"ok": true, "plugins": plugins}).to_string(),
    )
        .into_response()
}

async fn forward(
    plugin: &LocalPlugin,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    segments: &[String],
    body: Body,
    dir: Option<&Path>,
) -> Result<Response, ApiError> {
    if !tail_is_safe(segments) {
        return Err(ApiError::new(
            404,
            "plugin_path_unsafe",
            "the plugin has no such path",
        ));
    }
    // The tail as the caller wrote it, trailing slash and all: a static server
    // answers `/ui/` and `/ui` as two different things.
    let mut path = upstream_path(segments);
    if !path.is_empty() && uri.path().ends_with('/') && !path.ends_with('/') {
        path.push('/');
    }
    let mut url = if path.is_empty() {
        plugin.base.clone()
    } else {
        format!("{}/{}", plugin.base, path)
    };
    if let Some(q) = uri.query().filter(|q| !q.is_empty()) {
        url.push('?');
        url.push_str(q);
    }
    let sends_body = !matches!(*method, Method::GET | Method::HEAD);
    let bytes = if sends_body {
        axum::body::to_bytes(body, MAX_BODY).await.map_err(|_| {
            ApiError::new(
                413,
                "payload_too_large",
                format!("Body exceeds {MAX_BODY} bytes"),
            )
        })?
    } else {
        axum::body::Bytes::new()
    };
    let mut req = http()
        .request(method.clone(), &url)
        .timeout(FORWARD_TIMEOUT);
    // Only these two of the caller's go on: nothing that says who is asking, and no
    // cookie. A caller's own `x-lucina-plugin-token` is not among them, so the one
    // below is always the file's, never one the caller supplied.
    if let Some(v) = headers.get(header::CONTENT_TYPE) {
        req = req.header(header::CONTENT_TYPE, v);
    }
    if let Some(v) = headers.get(header::ACCEPT) {
        req = req.header(header::ACCEPT, v);
    }
    // The token that says this came through Lucina's owner-gated route, read from the
    // plugin's own file per request. It is never logged, echoed or put in an error.
    if let Some(v) = token_header(dir, &plugin.id) {
        req = req.header(HeaderName::from_static(PLUGIN_TOKEN_HEADER), v);
    }
    if sends_body {
        req = req.body(bytes);
    }
    let up = req.send().await.map_err(|e| unavailable(&e))?;
    let status = StatusCode::from_u16(up.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let ctype = up
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let body = up.bytes().await.map_err(|e| unavailable(&e))?;
    // The plugin's status, body and type, and nothing else: no cookie and no
    // header that says anything about who is asking. The type is the plugin's, so
    // it goes with an order not to read the body as anything else.
    let mut resp = (status, Body::from(body.to_vec())).into_response();
    if let Ok(v) = HeaderValue::from_str(&ctype) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(resp)
}

/// `/api/secretary/plugins…`; `parts` is the decoded path after `plugins`.
pub async fn route(
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    parts: &[String],
    body: Body,
) -> Result<Response, ApiError> {
    route_with(&load(), method, uri, headers, parts, body).await
}

async fn route_with(
    reg: &[LocalPlugin],
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    parts: &[String],
    body: Body,
) -> Result<Response, ApiError> {
    let tokens = tokens_dir();
    let dir = tokens.as_deref();
    let Some(id) = parts.first() else {
        if *method != Method::GET {
            return Err(ApiError::method_not_allowed(&["GET"]));
        }
        return Ok(list(reg, dir).await);
    };
    if !valid_plugin_id(id) {
        return Err(ApiError::new(404, "plugin_not_found", "no such plugin"));
    }
    let plugin = reg
        .iter()
        .find(|p| &p.id == id)
        .ok_or_else(|| ApiError::new(404, "plugin_not_found", "no such plugin"))?;
    forward(plugin, method, uri, headers, &parts[1..], body, dir).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A plugin service on this machine: answers a path with the canned text
    /// mapped to it (`HTTP/…` writes the whole response) and records every raw
    /// request it saw.
    struct Mock {
        base: String,
        seen: Arc<Mutex<Vec<String>>>,
    }

    async fn free_port() -> String {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        format!("http://{addr}")
    }

    impl Mock {
        async fn spawn(routes: &[(&str, &str)]) -> Mock {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let table: Vec<(String, String)> = routes
                .iter()
                .map(|(p, b)| (p.to_string(), b.to_string()))
                .collect();
            let log = seen.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((sock, _)) = listener.accept().await else {
                        return;
                    };
                    let table = table.clone();
                    let log = log.clone();
                    tokio::spawn(async move {
                        let mut sock = sock;
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 8192];
                        let head_end = loop {
                            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break i + 4;
                            }
                            match sock.read(&mut chunk).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                            }
                        };
                        let head = String::from_utf8_lossy(&buf[..head_end - 4]).into_owned();
                        let want = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        while buf.len() < head_end + want {
                            match sock.read(&mut chunk).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                            }
                        }
                        let path = head
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/")
                            .split('?')
                            .next()
                            .unwrap_or("/")
                            .to_owned();
                        log.lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&buf).into_owned());
                        let canned = table
                            .iter()
                            .find(|(p, _)| *p == path)
                            .map(|(_, b)| b.clone())
                            .unwrap_or_else(|| r#"{"ok":false,"error":"not_found"}"#.into());
                        let resp = if canned.starts_with("HTTP/") {
                            canned
                        } else {
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nset-cookie: sid=leak\r\nconnection: close\r\n\r\n{canned}",
                                canned.len()
                            )
                        };
                        let _ = sock.write_all(resp.as_bytes()).await;
                        let _ = sock.shutdown().await;
                    });
                }
            });
            Mock { base, seen }
        }

        fn plugin(&self, id: &str) -> LocalPlugin {
            LocalPlugin {
                id: id.into(),
                base: self.base.clone(),
            }
        }

        fn last(&self) -> String {
            self.seen
                .lock()
                .unwrap()
                .last()
                .cloned()
                .unwrap_or_default()
        }
    }

    async fn call(reg: &[LocalPlugin], method: Method, path: &str, body: Body) -> Response {
        call_with(reg, method, path, HeaderMap::new(), body).await
    }

    async fn call_with(
        reg: &[LocalPlugin],
        method: Method,
        path: &str,
        headers: HeaderMap,
        body: Body,
    ) -> Response {
        let uri: Uri = path.parse().unwrap();
        let parts: Vec<String> = uri
            .path()
            .trim_start_matches("/api/secretary/plugins")
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        route_with(reg, &method, &uri, &headers, &parts, body)
            .await
            .unwrap_or_else(|e| e.into_response())
    }

    async fn read(resp: Response) -> (u16, String) {
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[test]
    fn ids_are_path_safe() {
        for ok in ["a", "lucina-trading", "x9", "a-b-c", &"a".repeat(64)] {
            assert!(valid_plugin_id(ok), "{ok}");
        }
        for bad in [
            "",
            "-a",
            "A",
            "a_b",
            "a.b",
            "a/b",
            "../bad",
            "a b",
            "%41",
            &"a".repeat(65),
            "ünïcode",
        ] {
            assert!(!valid_plugin_id(bad), "{bad}");
        }
    }

    #[test]
    fn only_loopback_is_an_upstream() {
        for ok in [
            "http://127.0.0.1:18768",
            "http://localhost:3000/",
            "http://[::1]:8080/ui/",
            "http://127.0.0.1",
        ] {
            assert!(loopback_base(ok).is_ok(), "{ok}");
        }
        assert_eq!(
            loopback_base("http://127.0.0.1:18768/x").unwrap(),
            "http://127.0.0.1:18768"
        );
        assert_eq!(
            loopback_base("HTTP://LOCALHOST:1/").unwrap(),
            "http://localhost:1"
        );
        for bad in [
            "https://127.0.0.1:18768",
            "http://8.8.8.8/",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.5:8080",
            "http://[::ffff:8.8.8.8]/",
            "http://[::1.evil]/",
            "http://evil.example/",
            "http://127.0.0.1.evil.example/",
            "http://localhost.evil.example/",
            "http://2130706433/",
            "file:///etc/passwd",
            "not a url",
            "",
        ] {
            let e = loopback_base(bad);
            assert!(e.is_err(), "{bad} -> {e:?}");
            assert_eq!(e.unwrap_err().status, StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[test]
    fn registry_keeps_the_built_in_and_drops_bad_entries() {
        let reg = registry_from(
            None,
            Some(
                "[plugins]\nlucina-trading = \"http://127.0.0.1:19000\"\ngood = \"http://localhost:3001\"\nbad-host = \"http://example.com\"\nBad-Id = \"http://127.0.0.1:3002\"\n",
            ),
        );
        let ids: Vec<&str> = reg.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            ["good", "lucina-trading"],
            "the file wins over the built-in"
        );
        assert_eq!(reg[1].base, "http://127.0.0.1:19000");
        let reg = registry_from(Some("http://127.0.0.1:1234"), None);
        assert_eq!(reg.len(), 1);
        assert_eq!(reg[0].base, "http://127.0.0.1:1234");
        // Garbage in the file is not an outage.
        assert_eq!(registry_from(None, Some("]]] not toml")).len(), 1);
        assert_eq!(registry_from(None, None).len(), 1);
    }

    #[tokio::test]
    async fn the_list_route_probes_the_manifest() {
        let svc =
            Mock::spawn(&[("/plugin.json", r#"{"id":"p1","name":"P","version":"1.0"}"#)]).await;
        let reg = vec![
            svc.plugin("p1"),
            LocalPlugin {
                id: "down".into(),
                base: free_port().await,
            },
        ];
        let (status, body) =
            read(call(&reg, Method::GET, "/api/secretary/plugins", Body::empty()).await).await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["ok"], json!(true));
        assert_eq!(v["plugins"][0]["id"], "p1");
        assert_eq!(v["plugins"][0]["online"], json!(true));
        assert_eq!(v["plugins"][0]["version"], "1.0");
        assert_eq!(v["plugins"][1]["online"], json!(false));
        assert_eq!(
            svc.last().lines().next().unwrap(),
            "GET /plugin.json HTTP/1.1"
        );
    }

    #[tokio::test]
    async fn the_list_passes_capabilities_and_plays_through() {
        // TC-C048: a screen's manifest declares what it can do; the catalogue hands
        // it through bounded to the words only, so a bogus entry cannot ride along.
        let manifest = json!({
            "id": "p1", "name": "P", "version": "1",
            "capabilities": ["play-media", "Bad Cap", "UPPER", "ok_x", "play-media", "c", "c"],
            "plays": ["video", "photo", true, "VIDEO", "video"],
        })
        .to_string();
        let svc = Mock::spawn(&[("/plugin.json", manifest.as_str())]).await;
        let reg = vec![svc.plugin("p1")];
        let (status, body) =
            read(call(&reg, Method::GET, "/api/secretary/plugins", Body::empty()).await).await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["plugins"][0]["capabilities"], json!(["play-media", "c"]));
        assert_eq!(v["plugins"][0]["plays"], json!(["video", "photo"]));
        assert_eq!(v["plugins"][0]["online"], json!(true));
    }

    #[tokio::test]
    async fn a_manifest_without_capabilities_names_none() {
        // A plain plugin's entry simply carries no capability fields.
        let svc = Mock::spawn(&[("/plugin.json", r#"{"id":"p1","name":"P","version":"1"}"#)]).await;
        let reg = vec![svc.plugin("p1")];
        let (_, body) =
            read(call(&reg, Method::GET, "/api/secretary/plugins", Body::empty()).await).await;
        let v: Value = serde_json::from_str(&body).unwrap();
        assert!(v["plugins"][0].get("capabilities").is_none());
        assert!(v["plugins"][0].get("plays").is_none());
    }

    #[tokio::test]
    async fn a_manifest_that_overstates_itself_is_bounded_not_refused() {
        // TC-C048 review F5: the bounds themselves. More words than a list may hold, a word
        // longer than a word may be, and a `capabilities` that is not an array at all. The
        // entry the gateway reads is shorter, and the probe is never an error.
        let mut caps: Vec<Value> = (0..MAX_WORDS + 8).map(|i| json!(format!("c{i}"))).collect();
        caps.push(json!("x".repeat(MAX_WORD + 1)));
        caps.push(json!("c0"));
        let manifest = json!({
            "id": "p1", "name": "P", "version": "1",
            "capabilities": caps,
            "plays": "video",
        })
        .to_string();
        let svc = Mock::spawn(&[("/plugin.json", manifest.as_str())]).await;
        let reg = vec![svc.plugin("p1")];
        let (status, body) =
            read(call(&reg, Method::GET, "/api/secretary/plugins", Body::empty()).await).await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            v["plugins"][0]["online"],
            json!(true),
            "the manifest was read"
        );
        let words = v["plugins"][0]["capabilities"].as_array().unwrap();
        assert_eq!(words.len(), MAX_WORDS, "truncated to the bound: {words:?}");
        assert_eq!(
            words[0],
            json!("c0"),
            "in the manifest's order, dups dropped"
        );
        assert!(
            words.iter().all(|w| w.as_str().unwrap().len() <= MAX_WORD),
            "{words:?}"
        );
        assert_eq!(
            v["plugins"][0]["plays"],
            json!([]),
            "a non-array is no list at all"
        );
    }

    #[tokio::test]
    async fn ui_and_api_calls_reach_the_plugin() {
        let svc = Mock::spawn(&[
            ("/ui/", "<html><head></head><body>hi</body></html>"),
            ("/api/trade/preview", r#"{"preview":"ok"}"#),
        ])
        .await;
        let reg = vec![svc.plugin("p1")];

        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("sid=secret"));
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer nope"),
        );
        let (status, body) = read(
            call_with(
                &reg,
                Method::GET,
                "/api/secretary/plugins/p1/ui/",
                h,
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(
            (status, body.as_str()),
            (200, "<html><head></head><body>hi</body></html>")
        );
        let seen = svc.last().to_ascii_lowercase();
        assert!(
            svc.last().starts_with("GET /ui/ HTTP/1.1"),
            "{}",
            svc.last()
        );
        assert!(
            !seen.contains("cookie"),
            "no cookies upstream: {}",
            svc.last()
        );
        assert!(!seen.contains("authorization"), "{}", svc.last());

        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let (status, body) = read(
            call_with(
                &reg,
                Method::POST,
                "/api/secretary/plugins/p1/api/trade/preview?dry=1",
                h,
                Body::from(r#"{"ticker":"ORSTED"}"#),
            )
            .await,
        )
        .await;
        assert_eq!((status, body.as_str()), (200, r#"{"preview":"ok"}"#));
        let seen = svc.last();
        assert!(
            seen.starts_with("POST /api/trade/preview?dry=1 HTTP/1.1"),
            "{seen}"
        );
        assert!(seen.contains("content-type: application/json"), "{seen}");
        assert!(seen.ends_with(r#"{"ticker":"ORSTED"}"#), "{seen}");
    }

    #[tokio::test]
    async fn answers_come_back_without_credentials() {
        let svc = Mock::spawn(&[(
            "/",
            "HTTP/1.1 302 Found\r\nlocation: http://evil.example/\r\nset-cookie: plugin=1\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        )])
        .await;
        let reg = vec![svc.plugin("p1")];
        let resp = call(
            &reg,
            Method::GET,
            "/api/secretary/plugins/p1/",
            Body::empty(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FOUND, "passed, not followed");
        assert!(!resp.headers().contains_key(header::SET_COOKIE));
        assert!(!resp.headers().contains_key(header::AUTHORIZATION));
    }

    #[tokio::test]
    async fn unknown_plugin_is_404_and_a_dead_one_is_503() {
        let reg = vec![LocalPlugin {
            id: "down".into(),
            base: free_port().await,
        }];
        let (status, body) = read(
            call(
                &reg,
                Method::GET,
                "/api/secretary/plugins/nope/ui/",
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(status, 404);
        assert!(body.contains("plugin_not_found"), "{body}");

        for bad in ["../bad", "a%2Fb", "Bad"] {
            let (status, _) = read(
                call(
                    &reg,
                    Method::GET,
                    &format!("/api/secretary/plugins/{bad}/ui/"),
                    Body::empty(),
                )
                .await,
            )
            .await;
            assert_eq!(status, 404, "{bad}");
        }

        let (status, body) = read(
            call(
                &reg,
                Method::GET,
                "/api/secretary/plugins/down/",
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(status, 503);
        assert!(body.contains("plugin_unavailable"), "{body}");
    }

    #[tokio::test]
    async fn a_non_loopback_entry_never_proxies() {
        let reg = registry_from(None, Some("[plugins]\nevil = \"http://169.254.169.254\"\n"));
        assert_eq!(reg.len(), 1, "refused at load: {reg:?}");
        assert_eq!(reg[0].id, TRADING_ID);
        let (status, _) = read(
            call(
                &reg,
                Method::GET,
                "/api/secretary/plugins/evil/latest/meta-data",
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(status, 404);
    }

    #[tokio::test]
    async fn a_big_body_is_refused_not_forwarded() {
        let svc = Mock::spawn(&[]).await;
        let reg = vec![svc.plugin("p1")];
        let body = Body::from(vec![b'x'; MAX_BODY + 1]);
        let (status, _) = read(
            call_with(
                &reg,
                Method::POST,
                "/api/secretary/plugins/p1/api/upload",
                HeaderMap::new(),
                body,
            )
            .await,
        )
        .await;
        assert_eq!(status, 413);
        assert!(svc.last().is_empty(), "nothing reached the plugin");
    }

    #[test]
    fn the_forwarded_tail_carries_no_step_and_no_separator() {
        let segs = |v: &[&str]| -> Vec<String> { v.iter().map(|s| s.to_string()).collect() };
        assert!(tail_is_safe(&segs(&[])));
        assert!(tail_is_safe(&segs(&["ui", "index.html"])));
        assert!(!tail_is_safe(&segs(&["api", "trade/preview", "1"])));
        for bad in [".", "..", "a/b", "a\\b", "..\\", "./"] {
            assert!(!tail_is_safe(&segs(&["ui", bad])), "{bad:?} is not a name");
        }
        // An empty segment in the middle is a step the caller did not write; at the
        // end it is the directory itself, which the plugin answers.
        assert!(!tail_is_safe(&segs(&["ui", "", "index.html"])));
        assert!(tail_is_safe(&segs(&["ui", ""])));
        // A percent is one segment's spelling, not a separator.
        assert!(tail_is_safe(&segs(&["ui", "%2e%2e", "plugin.json"])));
    }

    #[tokio::test]
    async fn a_path_that_walks_out_of_the_plugin_is_not_forwarded() {
        let svc = Mock::spawn(&[("/ui/deep/page.html", "<p>page</p>")]).await;
        let reg = vec![svc.plugin("p1")];

        // `api.rs` hands the tail over decoded, so this is what `%2e%2e` and its
        // kin look like by the time the path is built.
        for tail in [
            "ui/../plugin.json",
            "ui/%2e%2e/../../plugin.json",
            "api/../api/status",
            "api/./x",
            "api/a\\b",
            "ui/deep/../../plugin.json",
        ] {
            let (status, _) = read(
                call(
                    &reg,
                    Method::GET,
                    &format!("/api/secretary/plugins/p1/{tail}"),
                    Body::empty(),
                )
                .await,
            )
            .await;
            assert_eq!(status, 404, "{tail}");
        }
        assert!(
            svc.last().is_empty(),
            "a refused tail asked the plugin nothing"
        );

        // A segment that only *looks* encoded is one name: it goes up as a segment
        // of its own and never becomes a step out of the plugin's directory.
        let (status, _) = read(
            call(
                &reg,
                Method::GET,
                "/api/secretary/plugins/p1/ui/%2e%2e/plugin.json",
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(status, 200);
        assert!(
            svc.last()
                .starts_with("GET /ui/%252e%252e/plugin.json HTTP/1.1"),
            "{}",
            svc.last()
        );

        // A nested path of the plugin's own is the ordinary case, and its answer
        // says what it is instead of letting the browser guess.
        let resp = call(
            &reg,
            Method::GET,
            "/api/secretary/plugins/p1/ui/deep/page.html",
            Body::empty(),
        )
        .await;
        let headers = resp.headers().clone();
        let (status, body) = read(resp).await;
        assert_eq!((status, body.as_str()), (200, "<p>page</p>"));
        assert_eq!(
            headers
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .map(|v| v.to_str().unwrap()),
            Some("nosniff")
        );
        assert_eq!(
            headers
                .get(header::CACHE_CONTROL)
                .map(|v| v.to_str().unwrap()),
            Some("no-store")
        );
    }

    /// A token well inside 32..4096 bytes, all of it a valid header value.
    const TEST_TOKEN: &str = "lucina_plugin_token_0123456789_abcdefghijklmnopqrstuvwx";

    /// One plugin's token file in `dir`: `token` bytes, owned by us, with `mode`.
    fn write_token(dir: &Path, id: &str, token: &str, mode: u32) {
        let path = dir.join(id);
        std::fs::write(&path, token).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// One `GET /ui/` through `forward` for plugin `id`, with the token dir `dir`.
    async fn forward_token(
        svc: &Mock,
        id: &str,
        dir: Option<&Path>,
        headers: HeaderMap,
    ) -> Response {
        let plugin = svc.plugin(id);
        let uri: Uri = format!("/api/secretary/plugins/{id}/ui/").parse().unwrap();
        let segs = [String::from("ui")];
        forward(
            &plugin,
            &Method::GET,
            &uri,
            &headers,
            &segs,
            Body::empty(),
            dir,
        )
        .await
        .expect("the plugin answers")
    }

    #[tokio::test]
    async fn a_good_token_file_is_sent_on_the_call() {
        let dir = TempDir::new().unwrap();
        write_token(dir.path(), "p1", TEST_TOKEN, 0o600);
        let svc = Mock::spawn(&[("/ui/", "<p>ok</p>")]).await;
        let (status, body) =
            read(forward_token(&svc, "p1", Some(dir.path()), HeaderMap::new()).await).await;
        assert_eq!((status, body.as_str()), (200, "<p>ok</p>"));
        let seen = svc.last().to_ascii_lowercase();
        assert!(seen.contains("x-lucina-plugin-token:"), "no header: {seen}");
        assert!(
            seen.contains(TEST_TOKEN),
            "the file's token should be on the call: {seen}"
        );
    }

    #[tokio::test]
    async fn no_token_file_sends_no_header() {
        let dir = TempDir::new().unwrap(); // empty: no file for p1, the unchanged case
        let svc = Mock::spawn(&[("/ui/", "<p>ok</p>")]).await;
        let _ = read(forward_token(&svc, "p1", Some(dir.path()), HeaderMap::new()).await).await;
        let seen = svc.last().to_ascii_lowercase();
        assert!(
            !seen.contains("x-lucina-plugin-token"),
            "no file, no header: {seen}"
        );
    }

    #[tokio::test]
    async fn a_token_file_that_fails_a_check_is_ignored() {
        let dir = TempDir::new().unwrap();
        write_token(dir.path(), "p_mode", TEST_TOKEN, 0o644); // group and other may read
        let real = dir.path().join("real");
        write_token(dir.path(), "real", TEST_TOKEN, 0o600);
        std::os::unix::fs::symlink(&real, dir.path().join("p_link")).unwrap(); // a link, not a file
        write_token(dir.path(), "p_short", "too-short", 0o600); // under 32 bytes
        std::fs::create_dir(dir.path().join("p_dir")).unwrap(); // a directory, not a file

        let svc = Mock::spawn(&[("/ui/", "<p>ok</p>")]).await;
        for id in ["p_mode", "p_link", "p_short", "p_dir"] {
            let _ = read(forward_token(&svc, id, Some(dir.path()), HeaderMap::new()).await).await;
            let seen = svc.last().to_ascii_lowercase();
            assert!(
                !seen.contains("x-lucina-plugin-token"),
                "{id} fails a check, so it is ignored: {seen}"
            );
        }
    }

    #[tokio::test]
    async fn a_caller_supplied_token_header_is_never_forwarded() {
        let dir = TempDir::new().unwrap();
        write_token(dir.path(), "p1", TEST_TOKEN, 0o600);
        let svc = Mock::spawn(&[("/ui/", "<p>ok</p>")]).await;
        let mut h = HeaderMap::new();
        h.insert(
            HeaderName::from_static("x-lucina-plugin-token"),
            HeaderValue::from_static("caller-supplied-evil-token-value"),
        );
        let _ = read(forward_token(&svc, "p1", Some(dir.path()), h).await).await;
        let seen = svc.last().to_ascii_lowercase();
        assert!(
            seen.contains(TEST_TOKEN),
            "the file's token is sent: {seen}"
        );
        assert!(
            !seen.contains("caller-supplied-evil-token-value"),
            "the caller's own token must not reach the plugin: {seen}"
        );
    }

    #[tokio::test]
    async fn the_list_probe_carries_the_token() {
        let dir = TempDir::new().unwrap();
        write_token(dir.path(), "p1", TEST_TOKEN, 0o600);
        let svc = Mock::spawn(&[("/plugin.json", r#"{"id":"p1","name":"P"}"#)]).await;
        let reg = vec![svc.plugin("p1")];
        let (status, body) = read(list(&reg, Some(dir.path())).await).await;
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["plugins"][0]["online"], json!(true));
        let raw = svc.last();
        assert!(raw.starts_with("GET /plugin.json HTTP/1.1"), "{raw}");
        let seen = raw.to_ascii_lowercase();
        assert!(seen.contains("x-lucina-plugin-token:"), "{raw}");
        assert!(
            seen.contains(TEST_TOKEN),
            "the probe should carry it: {raw}"
        );
    }
}
