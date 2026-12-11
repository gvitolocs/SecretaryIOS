//! Dynamic plugins (LT-C007), Lucina's half: the registry of local plugin
//! services and the proxy the Secretary gateway uses for their UI and API.
//!
//! Routes (under `/api/secretary`, so behind `api::bearer_ok`):
//! - `GET  /api/secretary/plugins`               `{ok, plugins:[{id,url,online,…}]}`
//! - `ANY  /api/secretary/plugins/{id}`          the service root
//! - `ANY  /api/secretary/plugins/{id}/{*rest}`  anything under it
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

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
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
/// A forwarded plugin call.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(30);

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

/// `GET /api/secretary/plugins`: every configured plugin and whether it answers
/// `GET /plugin.json`.
async fn list(reg: &[LocalPlugin]) -> Response {
    let mut plugins = Vec::with_capacity(reg.len());
    for p in reg {
        let manifest = match http()
            .get(format!("{}/plugin.json", p.base))
            .timeout(PROBE_TIMEOUT)
            .send()
            .await
            .and_then(|r| r.error_for_status())
        {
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
    // Only these two go on: nothing that says who is asking, and no cookie.
    if let Some(v) = headers.get(header::CONTENT_TYPE) {
        req = req.header(header::CONTENT_TYPE, v);
    }
    if let Some(v) = headers.get(header::ACCEPT) {
        req = req.header(header::ACCEPT, v);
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
    let Some(id) = parts.first() else {
        if *method != Method::GET {
            return Err(ApiError::method_not_allowed(&["GET"]));
        }
        return Ok(list(reg).await);
    };
    if !valid_plugin_id(id) {
        return Err(ApiError::new(404, "plugin_not_found", "no such plugin"));
    }
    let plugin = reg
        .iter()
        .find(|p| &p.id == id)
        .ok_or_else(|| ApiError::new(404, "plugin_not_found", "no such plugin"))?;
    forward(plugin, method, uri, headers, &parts[1..], body).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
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
}
