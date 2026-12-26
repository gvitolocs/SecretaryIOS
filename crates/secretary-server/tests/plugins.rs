//! LT-C007: dynamic plugins for the apps. A mock Lucina plays the local plugin
//! registry (`/api/secretary/plugins*`); the requests go through the real
//! `secretary-server` stack — device auth, the owner gate, the store in the data
//! dir, the sandbox of a UI answer and both halves of the API relay.
//!
//! What has to hold: only the owner's own apps get in; a plugin page comes back
//! sandboxed, bridged and without anybody's cookies; a `lucina` plugin's UI and
//! API reach Lucina with the *server's* token and never the caller's; and an
//! outside source is HTTPS to a public address or nothing at all.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use secretary_server::config::Config;
use secretary_server::devices::DeviceStore;
use secretary_server::plugins::{API_CSP, SANDBOX_CSP};
use secretary_server::{app, serve_on, AppState};
use serde_json::{json, Value};

const LUCINA_TOKEN: &str = "lucina-server-secret";
const TRADING_HTML: &str =
    "<!doctype html><html><head><title>Trading</title></head><body><p>p</p></body></html>";

/// Everything this binary logged at `info` and above. The play routes' one log line is the
/// only place a caller's own bytes could be written into a log message, so TC-C048 review
/// F1 is asserted against the real line rather than only against the function that builds it.
fn logs() -> &'static Arc<Mutex<Vec<u8>>> {
    static L: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    L.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let w = buf.clone();
        let make = move || LogWriter(w.clone());
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::level_filters::LevelFilter::INFO)
            .with_writer(make)
            .with_ansi(false)
            .try_init();
        buf
    })
}

fn log_text() -> String {
    String::from_utf8_lossy(&logs().lock().unwrap()).into_owned()
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl Write for LogWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Lucina {
    /// `("METHOD path?query", authorization, body)` for every call it took.
    seen: Mutex<Vec<(String, String, String)>>,
}

fn manifest() -> Value {
    json!({
        "id": "lucina-trading",
        "name": "Trading",
        "version": "0.3.1",
        "description": "Watch a position",
        "icon": "icon.png",
        "ui": "/ui/",
        "api": "/api",
        "capabilities": ["play-media"],
        "plays": ["video", "photo"],
    })
}

/// A second plugin, whose manifest overstates itself: the values TC-C048 has to bound at
/// install rather than store, and more words than a list may hold.
fn odd_manifest() -> Value {
    let mut caps: Vec<Value> = vec![
        json!("play-media"),
        json!("Play Media"),
        json!(5),
        json!("o".repeat(40)),
        json!("ok_x"),
        json!("cast"),
        json!(true),
        json!({"a": 1}),
    ];
    for i in 0..24 {
        caps.push(json!(format!("w{i}")));
    }
    json!({
        "id": "lucina-odd",
        "name": "Odd",
        "version": "1",
        "capabilities": caps,
        "plays": "video",
    })
}

impl Lucina {
    fn calls(&self) -> Vec<(String, String, String)> {
        self.seen.lock().unwrap().clone()
    }
}

/// Lucina's side: the plugin registry, one plugin's page and its API echo.
async fn lucina(
    State(l): State<Arc<Lucina>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    l.seen.lock().unwrap().push((
        format!(
            "{method} {}",
            uri.path_and_query().map(|p| p.as_str()).unwrap_or_default()
        ),
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned(),
        String::from_utf8_lossy(&body).into_owned(),
    ));
    assert!(
        !headers.contains_key("cookie") && !headers.contains_key("x-secretary-csrf"),
        "a plugin call carried the caller's own credentials on to Lucina"
    );
    if path == "/api/secretary/plugins" {
        return Json(json!({"ok": true, "plugins": [{
            "id": "lucina-trading",
            "url": "http://127.0.0.1:18768",
            "online": true,
            "name": manifest()["name"],
            "version": manifest()["version"],
            "description": manifest()["description"],
            "icon": manifest()["icon"],
            "capabilities": manifest()["capabilities"],
            "plays": manifest()["plays"],
        }]}))
        .into_response();
    }
    if path.ends_with("/plugin.json") {
        if path.contains("/lucina-odd/") {
            return Json(odd_manifest()).into_response();
        }
        return Json(manifest()).into_response();
    }
    if path.contains("/ui/") {
        let mut resp = (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            TRADING_HTML,
        )
            .into_response();
        // A cookie of its own, which must not come back out through Secretary.
        resp.headers_mut().insert(
            HeaderName::from_static("set-cookie"),
            "from-lucina=1; Path=/".parse().unwrap(),
        );
        return resp;
    }
    // TC-C048: a screen's play path. The item picks which of the contract's answers come back, so
    // one screen can stand in for 200, 400, 404, 409 and 415. Since review 4 N1 it also stands in for
    // what else can answer at that address: the layer *behind* a `lucina` screen, which has its own
    // codes and statuses, and the ordinary shapes of any HTTP server — a page, no body, a redirect.
    if path.ends_with("/api/play") {
        let sent: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let item = sent
            .get("item")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let (code, answer) = match item.as_str() {
            "want400" => (
                400u16,
                Some(json!({"ok": false, "error": "bad_request", "message": "plugin says no"})),
            ),
            "want404" => (
                404,
                Some(json!({"ok": false, "error": "not_found", "message": "no item"})),
            ),
            "want409" => (
                409,
                Some(json!({"ok": false, "error": "busy", "message": "busy"})),
            ),
            "want415" => (
                415,
                Some(json!({"ok": false, "error": "unsupported", "message": "cannot play"})),
            ),
            // Verbatim what `lucina-server` answers for a plugin whose service is not running
            // (`lucina-server/src/plugins.rs:334-341`), and for one that is not in its registry
            // (`:539-545`) — the reviewer's common input, and the code this route's own relay uses.
            "want-down" => (
                503,
                Some(
                    json!({"ok": false, "error": "plugin_unavailable", "message": "the plugin service is not answering"}),
                ),
            ),
            "want-absent" => (
                404,
                Some(
                    json!({"ok": false, "error": "plugin_not_found", "message": "no such plugin"}),
                ),
            ),
            // A body that is the contract's shape and not the contract's row: the code of a 409 at a
            // 404, and a `200` that never says what state it is in.
            "want-mismatch" => (
                404,
                Some(json!({"ok": false, "error": "busy", "message": "a 404 wearing a 409 code"})),
            ),
            "want-nostate" => (200, Some(json!({"ok": true, "item": item}))),
            "want-redirect" => (
                302,
                Some(json!({"ok": true, "state": "playing", "item": item})),
            ),
            // The bodies that are not the contract's JSON, at the statuses they come with.
            "want-empty" => (200, None),
            "want-page" => (502, None),
            "want-newline" => (502, None),
            "want-huge" => (503, None),
            "want-giant" => (503, None),
            _ => (
                200,
                Some(json!({"ok": true, "state": "playing", "item": item})),
            ),
        };
        let mut out = match answer {
            Some(v) => (StatusCode::from_u16(code).unwrap(), Json(v)).into_response(),
            // Not JSON at all, or a body with a line break in it, or one past any play answer: what
            // whatever stands at that address may send instead.
            None => {
                let (ctype, text) = match item.as_str() {
                    "want-empty" => ("application/json", Vec::new()),
                    "want-newline" => (
                        "application/json",
                        b"{\"ok\": false, \"error\": \"plugin_unavailable\", \"message\": \"the service is down\nINFO secretary_server: FORGED-SCREEN-ENTRY\"}".to_vec(),
                    ),
                    "want-huge" => (
                        "application/json",
                        format!(
                            "{{\"ok\": false, \"error\": \"plugin_unavailable\", \"message\": \"{}\"}}",
                            "A".repeat(3000)
                        )
                        .into_bytes(),
                    ),
                    // Past the bound this route reads an answer to: not one body is ever held.
                    "want-giant" => (
                        "application/json",
                        format!(
                            "{{\"ok\": false, \"error\": \"plugin_unavailable\", \"message\": \"{}\"}}",
                            "B".repeat(20 * 1024)
                        )
                        .into_bytes(),
                    ),
                    _ => (
                        "text/html; charset=utf-8",
                        b"<!doctype html><html><head><title>Bad Gateway</title></head><body>502</body></html>".to_vec(),
                    ),
                };
                (
                    StatusCode::from_u16(code).unwrap(),
                    [(header::CONTENT_TYPE, ctype)],
                    text,
                )
                    .into_response()
            }
        };
        // A cookie of the screen's own, which must not ride along on this route either.
        out.headers_mut().insert(
            HeaderName::from_static("set-cookie"),
            "from-screen=1; Path=/".parse().unwrap(),
        );
        return out;
    }
    if path.contains("/api/") {
        let sent: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        return Json(json!({"echo": path, "sent": sent})).into_response();
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({"ok": false, "error": "not_found"})),
    )
        .into_response()
}

async fn spawn_plain(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

struct H {
    base: String,
    token: String,
    data_dir: PathBuf,
    http: reqwest::Client,
    lucina: Arc<Lucina>,
    /// The harness holds the directory: the plugin store lives in it.
    _dir: tempfile::TempDir,
}

/// The gateway under test: a real `secretary-server` stack whose Lucina is `lucina_url` and
/// whose service token is `token` (`None` is a server where `SECRETARY_LUCINA_TOKEN_FILE`
/// was never set), with `tweak` applied to the config before the app is built.
async fn harness_at(
    mock: Arc<Lucina>,
    lucina_url: String,
    token: Option<String>,
    tweak: impl FnOnce(&mut Config),
) -> H {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(lucina_url, token);
    cfg.data_dir = dir.path().join("state");
    tweak(&mut cfg);
    let store = DeviceStore::new(&cfg.data_dir);
    let (_, device_token) = store.issue("test iPhone").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = AppState::new(&cfg).unwrap();
    tokio::spawn(async move {
        serve_on(listener, app(state), std::future::pending())
            .await
            .unwrap()
    });
    H {
        base,
        token: device_token,
        data_dir: cfg.data_dir.clone(),
        http: reqwest::Client::new(),
        lucina: mock,
        _dir: dir,
    }
}

/// `with_lucina` false is a server that cannot reach Lucina at all.
async fn harness(with_lucina: bool) -> H {
    let mock = Arc::new(Lucina::default());
    let lucina_url = if with_lucina {
        spawn_plain(Router::new().fallback(lucina).with_state(mock.clone())).await
    } else {
        "http://127.0.0.1:1".to_owned()
    };
    harness_at(mock, lucina_url, Some(LUCINA_TOKEN.into()), |_| {}).await
}

/// A server with no service token: a Lucina-hosted plugin is refused at the configuration,
/// which is a different thing from a screen that does not answer.
async fn harness_without_token() -> H {
    harness_at(
        Arc::new(Lucina::default()),
        "http://127.0.0.1:1".to_owned(),
        None,
        |_| {},
    )
    .await
}

/// A server whose device bucket holds `per_minute` requests, to reach the rate limit of
/// `auth::authorize` these routes sit behind.
async fn harness_with_limit(per_minute: u32) -> H {
    let mock = Arc::new(Lucina::default());
    let url = spawn_plain(Router::new().fallback(lucina).with_state(mock.clone())).await;
    harness_at(mock, url, Some(LUCINA_TOKEN.into()), |c| {
        c.rate_limit_per_minute = per_minute
    })
    .await
}

impl H {
    fn devices(&self) -> DeviceStore {
        DeviceStore::new(&self.data_dir)
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    async fn json(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = self.req(method, path);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.unwrap();
        (resp.status(), resp.json().await.unwrap_or(Value::Null))
    }

    /// A call whose answer is a page: the text and the headers it came with.
    async fn page(&self, path: &str) -> (StatusCode, String, HeaderMap) {
        let resp = self.req(reqwest::Method::GET, path).send().await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        (status, resp.text().await.unwrap_or_default(), headers)
    }

    async fn install(&self, body: Value) -> (StatusCode, Value) {
        self.json(reqwest::Method::POST, "/v1/plugins/install", Some(body))
            .await
    }

    async fn install_bundle(&self, id: &str, html: &str) -> StatusCode {
        self.install(json!({"bundle": {"id": id, "name": "Demo", "version": "1", "html": html}}))
            .await
            .0
    }

    async fn installed(&self) -> Vec<Value> {
        self.json(reqwest::Method::GET, "/v1/plugins", None).await.1["plugins"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// Replace `plugins.json` with these records: the way to stand in for a plugin
    /// installed before TC-C048, or one the mock has no manifest for. 0600, as the
    /// store writes it.
    fn seed(&self, records: &[Value]) {
        use std::os::unix::fs::PermissionsExt;
        let path = self.data_dir.join("plugins.json");
        std::fs::write(&path, serde_json::to_vec(records).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn read_plugins(&self) -> Vec<Value> {
        let path = self.data_dir.join("plugins.json");
        std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| serde_json::Value::Array(vec![]))
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    async fn screens(&self) -> Vec<Value> {
        self.json(reqwest::Method::GET, "/v1/screens", None).await.1["screens"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    async fn play(&self, id: &str, body: Value) -> (StatusCode, Value) {
        self.json(
            reqwest::Method::POST,
            &format!("/v1/screens/{id}/play"),
            Some(body),
        )
        .await
    }

    /// How many play calls actually reached the fake plugin.
    fn play_calls(&self) -> usize {
        self.lucina
            .calls()
            .iter()
            .filter(|(path, _, _)| path.ends_with("/api/play"))
            .count()
    }

    /// The body of the last play call the fake plugin saw.
    fn last_play_body(&self) -> Value {
        self.lucina
            .calls()
            .iter()
            .rev()
            .find(|(path, _, _)| path.ends_with("/api/play"))
            .map(|(_, _, body)| serde_json::from_str(body).unwrap_or(Value::Null))
            .unwrap_or(Value::Null)
    }

    /// The request line of every play call the fake plugin took, in order: which screen was
    /// asked, and how often.
    fn play_paths(&self) -> Vec<String> {
        self.lucina
            .calls()
            .iter()
            .filter(|(path, _, _)| path.ends_with("/api/play"))
            .map(|(path, _, _)| path.clone())
            .collect()
    }

    /// A browser session for this harness's device, as `/v1/session` hands the cookie out.
    async fn session_cookie(&self) -> String {
        let resp = self
            .http
            .post(format!("{}/v1/session", self.base))
            .json(&json!({"token": self.token}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "a device token makes a session"
        );
        resp.headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }

    fn csp(headers: &HeaderMap) -> Option<String> {
        headers
            .get("content-security-policy")
            .map(|v| v.to_str().unwrap().to_owned())
    }
}

#[tokio::test]
async fn a_bundle_lives_installs_serves_and_goes_away() {
    let h = harness(false).await;
    let html =
        "<!doctype html><html><head><title>D</title></head><body><script>fetch('api/preview')</script></body></html>";
    let (status, body) = h
        .install(json!({"bundle": {"id": "demo", "name": "Demo", "version": "1", "html": html}}))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"]["sourceKind"], "bundle");
    assert_eq!(body["plugin"]["hasInlineUi"], true);

    let (status, page, headers) = h.page("/v1/plugins/demo/ui").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        H::csp(&headers),
        Some(SANDBOX_CSP.to_owned()),
        "the sandbox of a plugin page"
    );
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .map(|v| v.to_str().unwrap()),
        Some("no-store"),
        "a plugin page is never cached"
    );
    assert!(
        headers.get(HeaderName::from_static("set-cookie")).is_none(),
        "no cookie of anybody's in a plugin answer"
    );
    assert!(page.contains("__secretaryPluginFetch"), "the bridge is in");
    assert!(page.contains("var API_BASE=\"/v1/plugins/demo/api/\";"));
    assert!(
        page.contains("<title>D</title>"),
        "the page itself is intact"
    );
    assert!(page.ends_with("</html>"));
    assert!(
        page.find("<script>").unwrap() < page.find("</head>").unwrap(),
        "the bridge runs before the page's own script"
    );

    // Listed, with everything but the page itself.
    let list = h.installed().await;
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0]["id"], "demo");
    assert!(list[0].get("html").is_none(), "the list carries no page");

    // A bundle is one file: no sub-paths and no API of its own.
    assert_eq!(
        h.page("/v1/plugins/demo/ui/extra.js").await.0,
        StatusCode::NOT_FOUND
    );
    let (status, body) = h
        .json(reqwest::Method::GET, "/v1/plugins/demo/api/x", None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "plugin_api_missing");

    let (status, _) = h
        .json(reqwest::Method::DELETE, "/v1/plugins/demo", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        h.page("/v1/plugins/demo/ui").await.0,
        StatusCode::NOT_FOUND,
        "uninstalled is gone, not parked"
    );
    assert!(h.installed().await.is_empty());
}

#[tokio::test]
async fn a_local_plugin_is_proxied_both_ways() {
    let h = harness(true).await;
    let (status, body) = h.install(json!({"lucinaId": "lucina-trading"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"]["sourceKind"], "lucina");
    assert_eq!(body["plugin"]["sourceUrl"], "lucina://lucina-trading");
    assert_eq!(body["plugin"]["name"], "Trading");
    assert_eq!(
        body["plugin"]["hasInlineUi"], false,
        "a local plugin's page stays on Lucina's disk"
    );

    // What Lucina offers, and that this one is installed.
    let (_, list) = h.json(reqwest::Method::GET, "/v1/plugins", None).await;
    let catalog = list["catalog"].as_array().cloned().unwrap_or_default();
    assert_eq!(catalog.len(), 1, "{list}");
    assert_eq!(catalog[0]["id"], "lucina-trading");
    assert_eq!(catalog[0]["installed"], true);
    assert_eq!(catalog[0]["online"], true);
    assert_eq!(catalog[0]["sourceKind"], "lucina");

    // Its page, fetched from Lucina, bridged, sandboxed, and without Lucina's cookie.
    let (status, page, headers) = h.page("/v1/plugins/lucina-trading/ui/index.html").await;
    assert_eq!(status, StatusCode::OK);
    // The bridge went in before `</head>`, so the page is checked in pieces.
    assert!(page.contains("<title>Trading</title>"), "{page}");
    assert!(page.contains("<body><p>p</p></body>"), "{page}");
    assert!(page.contains("var API_BASE=\"/v1/plugins/lucina-trading/api/\";"));
    assert_eq!(H::csp(&headers), Some(SANDBOX_CSP.to_owned()));
    assert!(
        headers.get(HeaderName::from_static("set-cookie")).is_none(),
        "Lucina's cookie was dropped"
    );

    // Its API: the same method, path, query, body and type, with the server's own
    // credentials and not the caller's.
    let (status, echo) = h
        .json(
            reqwest::Method::POST,
            "/v1/plugins/lucina-trading/api/trade/preview?dry=1",
            Some(json!({"share": 10})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{echo}");
    assert_eq!(
        echo["echo"],
        "/api/secretary/plugins/lucina-trading/api/trade/preview"
    );
    assert_eq!(echo["sent"]["share"], 10);
    let calls = h.lucina.calls();
    assert!(
        calls.iter().any(|(path, _, body)| path
            == "POST /api/secretary/plugins/lucina-trading/api/trade/preview?dry=1"
            && body.contains("\"share\":10")),
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .all(|(_, auth, _)| auth == &format!("Bearer {LUCINA_TOKEN}")),
        "every plugin call carries the server's token, never the caller's: {calls:?}"
    );
}

#[tokio::test]
async fn only_the_owner_apps_manage_plugins() {
    let h = harness(true).await;
    let resp = h
        .http
        .get(format!("{}/v1/plugins", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "no device");

    // A device that is not the owner's own: one of the agent's probes.
    let store = h.devices();
    let (dev, token) = store.issue("probe").unwrap();
    store.set_test(&dev.id, true).unwrap();
    let resp = h
        .http
        .get(format!("{}/v1/plugins", h.base))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "owner_only");
    let resp = h
        .http
        .post(format!("{}/v1/plugins/install", h.base))
        .bearer_auth(&token)
        .json(&json!({"lucinaId": "lucina-trading"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        h.page("/v1/plugins/lucina-trading/ui").await.0,
        StatusCode::NOT_FOUND,
        "a device that cannot install cannot use it either"
    );
    assert!(h.installed().await.is_empty(), "nothing was installed");

    // A service token is not a device at all.
    let resp = h
        .http
        .get(format!("{}/v1/plugins", h.base))
        .bearer_auth("svc_not_a_device_token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_outside_source_is_https_to_a_public_host() {
    let h = harness(false).await;
    for url in [
        "http://127.0.0.1:8080/plugin.json",
        "https://127.0.0.1/plugin.json",
        "https://localhost/plugin.json",
        "https://192.168.1.12/plugin.json",
        "https://10.0.0.5/plugin.json",
        "https://169.254.169.254/latest/meta-data",
        "https://[::1]/plugin.json",
        "https://example.local/plugin.json",
        "ftp://example.com/plugin.json",
        "not a url",
    ] {
        let (status, body) = h.install(json!({"sourceUrl": url})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{url}: {body}");
        assert_eq!(body["error"]["code"], "bad_request", "{url}");
    }
    assert!(
        h.installed().await.is_empty(),
        "a refused install stores nothing"
    );
}

#[tokio::test]
async fn ids_and_paths_are_one_safe_segment() {
    let h = harness(false).await;
    let long = "a".repeat(65);
    for bad in [
        "../bad",
        "a/b",
        "Bad",
        "a b",
        "",
        "-x",
        "a_b",
        long.as_str(),
    ] {
        let (status, body) = h
            .install(
                json!({"bundle": {"id": bad, "name": "N", "version": "1", "html": "<p>x</p>"}}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}: {body}");
    }
    // Two sources, or none, is the same kind of mistake; so is a thin bundle.
    assert_eq!(h.install(json!({})).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        h.install(json!({"lucinaId": "a", "sourceUrl": "lucina://b"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        h.install(json!({"bundle": {"id": "x", "name": "N"}}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert!(h.installed().await.is_empty());

    // Nothing installed: a 404, not a proxy to nowhere.
    assert_eq!(
        h.page("/v1/plugins/nothing/ui").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.json(reqwest::Method::GET, "/v1/plugins/nothing/api/x", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.json(reqwest::Method::DELETE, "/v1/plugins/nothing", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    // A path that walks out of the plugin's own prefix reaches nothing.
    assert_eq!(
        h.install_bundle("demo", "<head></head>").await,
        StatusCode::OK
    );
    assert_eq!(
        h.page("/v1/plugins/demo/ui/%2e%2e%2fsecret").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.json(reqwest::Method::GET, "/v1/plugins/demo/api/%2e%2e/x", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    // A page that is too big to hold is refused, not truncated.
    let big = "x".repeat(2 * 1024 * 1024);
    assert_eq!(
        h.install(json!({"bundle": {"id": "big", "name": "N", "version": "1", "html": big}}))
            .await
            .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert!(h.installed().await.iter().all(|p| p["id"] == "demo"));
}

#[tokio::test]
async fn without_lucina_the_local_plugins_still_work() {
    let h = harness(false).await;
    // The registry is not reachable: an empty catalog, not an error, and a local
    // install fails with 503 instead of half-writing an entry.
    let (status, list) = h.json(reqwest::Method::GET, "/v1/plugins", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["catalog"].as_array().unwrap().len(), 0);
    let (status, body) = h.install(json!({"lucinaId": "lucina-trading"})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "plugin_unavailable");
    assert!(h.installed().await.is_empty());
    // A bundle is unaffected: it needs no network at all.
    assert_eq!(h.install_bundle("demo", "<p>hi</p>").await, StatusCode::OK);
    assert!(h.page("/v1/plugins/demo/ui").await.1.contains("<p>hi</p>"));
}

/// A1 and A2, over the real stack: a step out of the plugin's own prefix — written
/// plainly, encoded once or encoded twice — is a 404, and Lucina is never asked. A
/// nested path of its own still goes through, with its query.
#[tokio::test]
async fn a_plugin_path_never_leaves_its_own_prefix() {
    let h = harness(true).await;
    let (status, body) = h.install(json!({"lucinaId": "lucina-trading"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Whatever the install took of its own; a refusal may not add to this.
    let asked = h.lucina.calls().len();

    // A plainly written `.`, `..`, `\` or `#` is resolved away by the client before it
    // ever reaches the wire, so what has to be refused here is the encoded form of it:
    // one encoding that the router turns down, and one more that reaches the relay.
    for rest in [
        "%2e%2e",
        "%252e%252e",
        "%2e%2e/secret",
        "a/%2e%2e/%2e%2e/b",
        "%252e%252e/x",
        "%2e%252e/x",
        "%2e%2f",
        "..%2f",
        "%252f",
        "a%252fb",
        "%5c",
        "a%5cb",
        "%255c",
        "%23",
        "x%23y",
        "%2523",
        "%252e",
    ] {
        let (api, _) = h
            .json(
                reqwest::Method::GET,
                &format!("/v1/plugins/lucina-trading/api/{rest}"),
                None,
            )
            .await;
        assert_eq!(api, StatusCode::NOT_FOUND, "api/{rest}");
        let (ui, _, _) = h
            .page(&format!("/v1/plugins/lucina-trading/ui/{rest}"))
            .await;
        assert_eq!(ui, StatusCode::NOT_FOUND, "ui/{rest}");
    }
    assert_eq!(
        h.lucina.calls().len(),
        asked,
        "a refused path fetched nothing: {:?}",
        &h.lucina.calls()[asked..]
    );

    // A nested path inside the plugin is the ordinary case.
    let (status, echo) = h
        .json(
            reqwest::Method::POST,
            "/v1/plugins/lucina-trading/api/trade/open/preview?dry=1",
            Some(json!({"share": 2})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{echo}");
    assert_eq!(
        echo["echo"],
        "/api/secretary/plugins/lucina-trading/api/trade/open/preview"
    );
    assert!(
        h.lucina.calls().iter().any(|(path, _, _)| path
            == "POST /api/secretary/plugins/lucina-trading/api/trade/open/preview?dry=1"),
        "{:?}",
        h.lucina.calls()
    );
}

/// B5, B6 and B7: nothing a plugin answers is a document on this origin. The relay's
/// answer carries its own sandboxed policy and `nosniff` — JSON, error or refusal —
/// and a page carries `nosniff` beside [`SANDBOX_CSP`].
#[tokio::test]
async fn a_plugin_answer_cannot_run_on_the_gateways_origin() {
    let h = harness(true).await;
    let (status, body) = h.install(json!({"lucinaId": "lucina-trading"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        h.install_bundle("demo", "<head></head>").await,
        StatusCode::OK
    );

    async fn api(h: &H, path: &str) -> (StatusCode, HeaderMap) {
        let resp = h.req(reqwest::Method::GET, path).send().await.unwrap();
        (resp.status(), resp.headers().clone())
    }

    // The plugin's own JSON.
    let (status, headers) = api(&h, "/v1/plugins/lucina-trading/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-security-policy").unwrap(),
        "sandbox; default-src 'none'; frame-ancestors 'none'",
        "the relay's answer is inert"
    );
    assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap()),
        Some("application/json"),
        "and still says what it is"
    );
    assert!(headers.get(HeaderName::from_static("set-cookie")).is_none());

    // A refusal of ours, on the same route.
    for path in [
        "/v1/plugins/lucina-trading/api/%252e%252e/x",
        "/v1/plugins/nothing/api/x",
        "/v1/plugins/demo/api/x",
    ] {
        let (_, headers) = api(&h, path).await;
        assert_eq!(
            headers.get("content-security-policy").unwrap(),
            "sandbox; default-src 'none'; frame-ancestors 'none'",
            "{path}"
        );
        assert_eq!(
            headers.get("x-content-type-options").unwrap(),
            "nosniff",
            "{path}"
        );
    }

    // A page: the sandbox, no sniffing, and a form that has nowhere to go.
    for path in [
        "/v1/plugins/demo/ui",
        "/v1/plugins/lucina-trading/ui/index.html",
    ] {
        let (_, _, headers) = h.page(path).await;
        assert_eq!(H::csp(&headers), Some(SANDBOX_CSP.to_owned()), "{path}");
        assert!(SANDBOX_CSP.contains("form-action 'none'"), "{path}");
        assert_eq!(
            headers.get("x-content-type-options").unwrap(),
            "nosniff",
            "{path}"
        );
    }
}

// -- TC-C048: Play on TV, the gateway's half ------------------------------------

fn rec(id: &str, kind: &str, enabled: bool, caps: &[&str], plays: &[&str]) -> Value {
    json!({
        "id": id,
        "name": id,
        "version": "1",
        "sourceKind": kind,
        "capabilities": caps,
        "plays": plays,
        "enabled": enabled,
        "installedAt": "2020-01-01T00:00:00Z",
    })
}

fn ids_of(screens: &[Value]) -> Vec<&str> {
    screens.iter().map(|s| s["id"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn screens_install_keeps_capabilities_and_plays() {
    let h = harness(true).await;
    let (status, body) = h.install(json!({"lucinaId": "lucina-trading"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"]["capabilities"], json!(["play-media"]));
    assert_eq!(body["plugin"]["plays"], json!(["video", "photo"]));
    // The manifest's oversized or odd values never get here, so nothing to drop.
    assert_eq!(
        h.read_plugins()
            .into_iter()
            .find(|r| r["id"] == "lucina-trading")
            .unwrap()["capabilities"],
        json!(["play-media"])
    );
}

#[tokio::test]
async fn screens_list_filters_and_learns_from_the_catalogue_once() {
    let h = harness(true).await;
    h.seed(&[
        // A record from before TC-C048: no capabilities at all, to be learned.
        json!({"id":"lucina-trading","name":"Trading","version":"1","sourceKind":"lucina","sourceUrl":"lucina://lucina-trading","enabled":true,"installedAt":"2020-01-01T00:00:00Z"}),
        rec("tv2", "lucina", true, &["play-media"], &["video", "photo"]),
        rec("web1", "manifest_url", true, &["play-media"], &["photo"]),
        rec("off1", "lucina", false, &["play-media"], &["video"]),
        rec("nocap", "lucina", true, &[], &[]),
    ]);
    let before = h.lucina.calls().len();
    let screens = h.screens().await;
    let ids = ids_of(&screens);
    assert!(ids.contains(&"lucina-trading"), "learned its caps: {ids:?}");
    assert!(ids.contains(&"tv2") && ids.contains(&"web1"), "{ids:?}");
    assert!(
        !ids.contains(&"off1"),
        "a disabled plugin is not a screen: {ids:?}"
    );
    assert!(
        !ids.contains(&"nocap"),
        "no capabilities and the catalogue is silent: {ids:?}"
    );

    let get = |id: &str| {
        screens
            .iter()
            .find(|s| s["id"] == json!(id))
            .cloned()
            .unwrap()
    };
    // online comes from the catalogue for a Lucina screen, present for a held one.
    assert_eq!(get("lucina-trading")["online"], json!(true));
    assert_eq!(get("lucina-trading")["plays"], json!(["video", "photo"]));
    assert_eq!(get("web1")["online"], json!(true));
    assert_eq!(
        get("tv2")["online"],
        json!(false),
        "installed but not online"
    );

    // Exactly one catalogue request for the whole list, never one per screen.
    let calls = h.lucina.calls();
    let catalog = calls[before..]
        .iter()
        .filter(|(p, _, _)| p == "GET /api/secretary/plugins")
        .count();
    assert_eq!(catalog, 1, "no extra request per screen");

    // The stale record is written back once, and nothing else about it changes.
    let trading = h
        .read_plugins()
        .into_iter()
        .find(|r| r["id"] == "lucina-trading")
        .unwrap();
    assert_eq!(trading["capabilities"], json!(["play-media"]));
    assert_eq!(trading["plays"], json!(["video", "photo"]));
    assert_eq!(
        trading["name"], "Trading",
        "nothing else in the record changed"
    );
    assert_eq!(
        h.read_plugins()
            .into_iter()
            .find(|r| r["id"] == "web1")
            .unwrap()["plays"],
        json!(["photo"]),
        "the others are left alone"
    );

    // A second listing changes nothing on disk: it was learned once.
    let snap = std::fs::read(h.data_dir.join("plugins.json")).unwrap();
    let screens2 = h.screens().await;
    assert_eq!(ids_of(&screens2), ids, "the screen is still there");
    assert_eq!(
        std::fs::read(h.data_dir.join("plugins.json")).unwrap(),
        snap,
        "not rewritten"
    );
}

#[tokio::test]
async fn screens_play_relays_exactly_the_contract_fields() {
    let h = harness(true).await;
    let (status, body) = h.install(json!({"lucinaId": "lucina-trading"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(h.play_calls(), 0);

    let (status, ans) = h
        .play(
            "lucina-trading",
            json!({"kind": "video", "item": "mid-1", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ans}");
    assert_eq!(ans["ok"], json!(true));
    assert_eq!(ans["state"], "playing");
    assert_eq!(ans["item"], "mid-1");
    assert_eq!(h.play_calls(), 1);
    let sent = h.last_play_body();
    let mut keys: Vec<&str> = sent
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        ["item", "kind", "scope"],
        "only the fields it was sent"
    );

    // The optional fields ride along when present.
    let (status, _) = h
        .play(
            "lucina-trading",
            json!({"kind": "photo", "item": "p9", "scope": "gallery", "album": "Trip", "positionMs": 4200}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let sent = h.last_play_body();
    let mut keys: Vec<&str> = sent
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    assert_eq!(keys, ["album", "item", "kind", "positionMs", "scope"]);
    assert_eq!(sent["positionMs"], 4200);
    assert_eq!(sent["kind"], "photo");
}

#[tokio::test]
async fn screens_play_passes_the_plugins_answers_through() {
    let h = harness(true).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    for (item, want) in [
        ("want400", 400u16),
        ("want404", 404),
        ("want409", 409),
        ("want415", 415),
    ] {
        let (status, ans) = h
            .play(
                "lucina-trading",
                json!({"kind": "video", "item": item, "scope": "films"}),
            )
            .await;
        assert_eq!(status.as_u16(), want, "{item}: {ans}");
        assert_eq!(ans["ok"], json!(false), "{item}");
    }
    assert_eq!(h.play_calls(), 4, "each one was relayed");
}

/// N1: an `Ok` off the relay means only *an HTTP answer came back*, and whatever stands at the address
/// the record holds answers there too — Lucina's own layer for a `lucina` screen, in its own codes and
/// statuses, or any HTTP server, in no JSON at all. The play route passes on an answer only when it
/// *is* one of the contract's rows; everything else is the contract's `502 screen_unreachable` with
/// the contract's sentence, so an app written to the contract never meets a code it was not promised.
/// The reviewer's input is `want-down`, which the layer behind a screen answers verbatim today.
#[tokio::test]
async fn only_a_contract_answer_passes_the_play_relay() {
    // The subscriber goes in before the requests, so the lines they write are the ones read.
    logs();
    let h = harness(true).await;
    // A screen of the record's own words, with no catalogue entry: nothing here is learned or refused
    // before the relay, and every one of these requests reaches the address.
    h.seed(&[rec(
        "behind",
        "lucina",
        true,
        &["play-media"],
        &["video", "photo"],
    )]);
    for item in [
        "want-down",
        "want-absent",
        "want-mismatch",
        "want-nostate",
        "want-redirect",
        "want-page",
        "want-empty",
        "want-newline",
        "want-huge",
        "want-giant",
    ] {
        let (status, ans) = h
            .play(
                "behind",
                json!({"kind": "video", "item": item, "scope": "films"}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{item}: {ans}");
        assert_play_refusal(
            &ans,
            "screen_unreachable",
            &format!("{item}: not one of the contract's answers"),
        );
        assert_eq!(
            ans["message"], "the screen is not answering",
            "{item}: not the contract's sentence: {ans}"
        );
        assert_names_no_internal_reason(
            &ans,
            &format!("{item}: an answer that is not the screen's was passed on"),
        );
    }
    assert_eq!(h.play_calls(), 10, "the address was asked every time");

    // N3, the answer side: the app has one fixed sentence, so the reason for each of these has to be
    // where the owner reads it — one line per press carrying the status and the words that came back,
    // bounded, and never a line the answer itself wrote. `want-newline` is an answer with a whole
    // forged gateway entry in it, and `want-huge` three thousand characters of message.
    let lines = unreachable_lines("behind");
    assert_eq!(lines.len(), 10, "one reason per refusal above: {lines:?}");
    for line in &lines {
        assert_eq!(line.lines().count(), 1, "more than one line: {line}");
        assert!(line.contains("screen=behind"), "{line}");
        assert!(
            line.contains("site=answer") || line.contains("site=big"),
            "which failure this was is not said: {line}"
        );
        assert!(line.contains("status "), "{line}");
    }
    let joined = lines.join("\n");
    assert!(
        joined.contains("status 503") && joined.contains("plugin_unavailable"),
        "the layer behind the screen is not named: {joined}"
    );
    assert!(
        joined.contains("status 404") && joined.contains("plugin_not_found"),
        "the absent plugin is not named: {joined}"
    );
    assert!(
        joined.contains("status 302"),
        "the redirect is not named: {joined}"
    );
    assert!(
        joined.contains("status 200"),
        "the answer with no state is not named: {joined}"
    );
    assert!(
        joined.contains("site=big"),
        "the answer past any play answer is not named: {joined}"
    );
    assert!(
        !joined.contains(&"A".repeat(201)),
        "a whole message was written out"
    );
    assert!(
        !joined.contains("text/html") && !joined.contains("from-screen"),
        "a header of the answer reached the log: {joined}"
    );
    assert!(
        !log_text().contains("\nINFO secretary_server: FORGED-SCREEN-ENTRY"),
        "an answer wrote an entry of the gateway's own log"
    );

    // And a row of the contract still passes, with its status and its words.
    let (status, ans) = h
        .play(
            "behind",
            json!({"kind": "video", "item": "want404", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{ans}");
    assert_eq!(ans["error"], "not_found", "the screen's own 404: {ans}");
    assert_eq!(ans["message"], "no item", "{ans}");
    let (status, ans) = h
        .play(
            "behind",
            json!({"kind": "photo", "item": "mid-1", "scope": "gallery"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ans}");
    assert_eq!(ans["state"], "playing", "{ans}");
    assert_eq!(h.play_calls(), 12, "and no answer above was asked twice");
}

#[tokio::test]
async fn screens_play_refuses_a_bad_body_before_relay() {
    let h = harness(true).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    let long = "i".repeat(600);
    let bad = vec![
        json!({"kind": "audio", "item": "a", "scope": "films"}),
        json!({"kind": "video", "item": "a", "scope": "music"}),
        json!({"kind": "video", "scope": "films"}),
        json!({"item": "a", "scope": "films"}),
        json!({"kind": "video", "item": "a"}),
        json!({"kind": "video", "item": "a", "scope": "films", "extra": 1}),
        json!({"kind": "video", "item": 5, "scope": "films"}),
        json!({"kind": "video", "item": "a", "scope": null}),
        json!({"kind": "video", "item": "a", "scope": "films", "positionMs": 1.5}),
        json!({"kind": "video", "item": "a", "scope": "films", "positionMs": -1}),
        json!({"kind": "video", "item": "   ", "scope": "films"}),
        json!({"kind": "video", "item": long, "scope": "films"}),
    ];
    for b in &bad {
        let (status, _) = h.play("lucina-trading", b.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{b}");
    }
    assert_eq!(h.play_calls(), 0, "not one body got through to the plugin");
}

#[tokio::test]
async fn screens_play_refuses_a_kind_it_does_not_play() {
    let h = harness(true).await;
    h.seed(&[rec("phototv", "lucina", true, &["play-media"], &["photo"])]);
    let (status, ans) = h
        .play(
            "phototv",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{ans}");
    assert_eq!(ans["error"], "unsupported");
    assert_eq!(
        h.play_calls(),
        0,
        "a kind it does not play never reaches it"
    );

    let (status, _) = h
        .play(
            "phototv",
            json!({"kind": "photo", "item": "mid", "scope": "gallery"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "a kind it does play relays");
    assert_eq!(h.play_calls(), 1);
}

#[tokio::test]
async fn screens_play_refuses_an_id_that_is_not_a_screen() {
    let h = harness(true).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    h.seed(&[
        rec(
            "lucina-trading",
            "lucina",
            true,
            &["play-media"],
            &["video", "photo"],
        ),
        rec("plain", "lucina", true, &["cast"], &["video"]),
    ]);
    for id in ["nope", "plain"] {
        let (status, ans) = h
            .play(id, json!({"kind": "video", "item": "a", "scope": "films"}))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}: {ans}");
        assert_eq!(ans["error"], "not_a_screen", "{id}");
    }
    assert_eq!(h.play_calls(), 0);
}

/// N1: the two `404`s of `POST /v1/screens/{id}/play` mean different things, and the body says
/// which. An id that is not an installed, enabled screen is `not_a_screen`; the screen's own
/// "that item is not here" passes through as `not_found`; a path that is no route at all keeps
/// what this server answers for any unknown path. A client that read the status alone would
/// report a dead screen as a missing film, or a missing film as an unset-up TV.
#[tokio::test]
async fn a_play_404_names_the_screen_it_misses_not_the_item() {
    let h = harness(true).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    h.seed(&[
        rec(
            "lucina-trading",
            "lucina",
            true,
            &["play-media"],
            &["video", "photo"],
        ),
        rec("plain", "lucina", true, &["cast"], &["video"]),
        rec("off1", "lucina", false, &["play-media"], &["video"]),
    ]);
    let body = json!({"kind": "video", "item": "want404", "scope": "films"});

    // The film is gone from the library, on a screen that is there: the screen's own answer.
    let (status, ans) = h.play("lucina-trading", body.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{ans}");
    assert_eq!(ans["error"], "not_found", "passed through: {ans}");
    assert_eq!(ans["message"], "no item", "{ans}");
    assert_eq!(h.play_calls(), 1, "the screen was asked");

    // This id is no screen: never installed, installed but not a screen, installed but switched
    // off, and a segment that is not a plugin id at all.
    for id in ["nope", "plain", "off1", "tv%20two"] {
        let (status, ans) = h.play(id, body.clone()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}: {ans}");
        assert_eq!(ans["error"], "not_a_screen", "{id}: {ans}");
        assert_eq!(ans["ok"], json!(false), "{id}: {ans}");
        let message = ans["message"].as_str().unwrap_or_default();
        assert!(!message.is_empty(), "{id}: {ans}");
        assert_ne!(message, "no item", "{id}: not the screen's answer: {ans}");
    }
    assert_eq!(h.play_calls(), 1, "no refusal above was relayed");

    // A path that is no route at all keeps this server's unknown-route answer: these two routes
    // invent no meaning of their own for a path they do not own, and do not claim it is a screen.
    for path in ["/v1/screens/nope/nope", "/v1/no-such-route-at-all"] {
        let (status, ans) = h
            .json(reqwest::Method::POST, path, Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {ans}");
        assert_eq!(ans["error"]["code"], "not_found", "{path}: {ans}");
        assert_eq!(ans["error"]["message"], "no such route", "{path}: {ans}");
        assert!(
            ans.get("ok").is_none(),
            "{path}: a screens-route answer reached a path that is neither route: {ans}"
        );
    }
    assert_eq!(h.play_calls(), 1, "no path above was relayed to a screen");
}

#[tokio::test]
async fn screens_play_502_when_the_screen_does_not_answer() {
    let h = harness(false).await; // no Lucina: the relay cannot reach the plugin
    h.seed(&[rec("tv", "lucina", true, &["play-media"], &["video"])]);
    let (status, ans) = h
        .play(
            "tv",
            json!({"kind": "video", "item": "a", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{ans}");
    assert_eq!(ans["ok"], json!(false));
    assert_eq!(ans["error"], "screen_unreachable");
}

#[tokio::test]
async fn only_the_owner_apps_touch_screens() {
    let h = harness(true).await;
    let play_body = json!({"kind": "video", "item": "a", "scope": "films"});

    // No device at all.
    let r = h
        .http
        .get(format!("{}/v1/screens", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = h
        .http
        .post(format!("{}/v1/screens/lucina-trading/play", h.base))
        .json(&play_body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // A test device: a real one, but not the owner's own.
    let store = h.devices();
    let (dev, token) = store.issue("probe").unwrap();
    store.set_test(&dev.id, true).unwrap();
    for (method, path) in [
        (reqwest::Method::GET, "/v1/screens".to_owned()),
        (
            reqwest::Method::POST,
            "/v1/screens/lucina-trading/play".to_owned(),
        ),
    ] {
        let mut req = h.http.request(method.clone(), format!("{}{path}", h.base));
        req = req.bearer_auth(&token);
        if method == reqwest::Method::POST {
            req = req.json(&play_body);
        }
        let r = req.send().await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{path}");
        let body: Value = r.json().await.unwrap();
        // F2: this 403 is made *inside* these two handlers, so it leaves in their own flat shape —
        // `error` a string, `ok` there — like every other refusal of the screens routes. The gate's
        // own refusals (401, 403 csrf, 429), made before a handler runs, stay nested everywhere.
        let mut keys: Vec<&str> = body
            .as_object()
            .unwrap_or_else(|| panic!("{path}: a body that is not an object: {body}"))
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["error", "message", "ok"], "{path}: {body}");
        assert_eq!(body["ok"], json!(false), "{path}: {body}");
        assert_eq!(body["error"], json!("owner_only"), "{path}: {body}");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|m| !m.trim().is_empty()),
            "{path}: {body}"
        );
    }

    // A service token is not a device.
    for (method, path) in [
        (reqwest::Method::GET, "/v1/screens".to_owned()),
        (
            reqwest::Method::POST,
            "/v1/screens/lucina-trading/play".to_owned(),
        ),
    ] {
        let mut req = h
            .http
            .request(method.clone(), format!("{}{path}", h.base))
            .bearer_auth("svc_not_a_device_token");
        if method == reqwest::Method::POST {
            req = req.json(&play_body);
        }
        assert_eq!(req.send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }
}

/// F1: a path segment is percent-decoded before a handler sees it, so the id a play request
/// names is checked against the shape of a plugin id before anything else is done with it.
/// A forged log line, a terminal escape, an encoded slash and a segment past any id's length
/// are refused as the id they are — and never written into the gateway's log.
#[tokio::test]
async fn screens_play_never_writes_the_callers_id_into_the_log() {
    // The subscriber goes in before the requests, so the lines they write are the ones read.
    logs();
    let h = harness(true).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    let forged = [
        // A newline and the shape of a real gateway entry.
        "tv%0A2026-12-26T09%3A00%3A00.000000Z%20%20INFO%20secretary_server%3AOWNER%20SHELL%20OPENED%20MARKER",
        // A terminal escape, an encoded slash walking to another id, and no id at all.
        "tv%1b%5b2J%0AMARKER",
        "a%2F..%2Fadmin%0AMARKER",
        "-not-an-id%0AMARKER",
        &format!("{}MARKER", "t".repeat(1000)),
    ];
    for seg in forged {
        // The body would be refused on its own; the id decides first.
        let (status, ans) = h
            .json(
                reqwest::Method::POST,
                &format!("/v1/screens/{seg}/play"),
                Some(json!({"kind": "audio", "item": "", "scope": "music"})),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{seg}: {ans}");
        assert_eq!(ans["error"], "not_a_screen", "{seg}");
        // And a perfectly good body is refused for the same reason.
        let (status, ans) = h
            .play(
                seg,
                json!({"kind": "video", "item": "mid", "scope": "films"}),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{seg}: {ans}");
    }
    assert_eq!(h.play_calls(), 0, "nothing was relayed");
    let log = log_text();
    // The refusals are in the log, and named as nothing: an id that is not a plugin id has no
    // name to write down.
    assert!(
        log.contains("screens: play screen=- kind=- status=404"),
        "the refusal was never logged: {log}"
    );
    assert!(
        !log.contains("MARKER"),
        "the caller's segment reached the log"
    );
    assert!(
        !log.contains("OWNER SHELL OPENED"),
        "a forged entry was logged"
    );
    // The id is not echoed into the answer either.
    assert!(
        !log.contains(&"t".repeat(200)),
        "an unbounded line was logged"
    );
}

/// F2/F3: what the list advertises for a screen and what a play request accepts are the same
/// words, read from the same record. A Lucina screen's words are the ones its record held plus the
/// ones the catalogue names and it lacked — F3 teaches a word, it never drops one — and a screen
/// with nothing to learn is listed by exactly what it holds, the gate refusing a kind the list does
/// not name.
#[tokio::test]
async fn a_listed_screen_offers_only_what_the_play_gate_accepts() {
    let h = harness(true).await;
    // A v1 record: one kind of its own. The mock's catalogue names two, and one of them is new.
    h.seed(&[rec("lucina-trading", "lucina", true, &[], &["photo"])]);
    let screens = h.screens().await;
    let tv = screens
        .iter()
        .find(|s| s["id"] == json!("lucina-trading"))
        .expect("the catalogue taught it that it is a screen");
    assert_eq!(
        tv["plays"],
        json!(["photo", "video"]),
        "the list is the record: held word first, learned word after"
    );
    assert_eq!(tv["online"], json!(true));
    let stored = h
        .read_plugins()
        .into_iter()
        .find(|r| r["id"] == "lucina-trading")
        .unwrap();
    assert_eq!(stored["capabilities"], json!(["play-media"]));
    assert_eq!(stored["plays"], json!(["photo", "video"]), "{stored}");
    // The gate agrees with the list, both ways: each kind it advertised is accepted ...
    for kind in ["photo", "video"] {
        let (status, ans) = h
            .play(
                "lucina-trading",
                json!({"kind": kind, "item": "mid", "scope": "gallery"}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {ans}");
    }
    assert_eq!(h.play_calls(), 2, "an advertised kind was not relayed");
    // ... a second listing says the same thing from the record alone, and writes nothing more.
    let before = h.read_plugins();
    assert_eq!(h.screens().await[0]["plays"], json!(["photo", "video"]));
    assert_eq!(before, h.read_plugins(), "no write without a lesson");

    // And the other half, with a screen that has no catalogue entry to learn from: the list shows
    // one kind, so the other is refused here and never reaches the screen.
    h.seed(&[rec("tv", "manifest_url", true, &["play-media"], &["photo"])]);
    let tv = h
        .screens()
        .await
        .into_iter()
        .find(|s| s["id"] == json!("tv"))
        .expect("an installed enabled screen");
    assert_eq!(tv["plays"], json!(["photo"]), "{tv}");
    let (status, ans) = h
        .play(
            "tv",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{ans}");
    assert_eq!(
        h.play_calls(),
        2,
        "a kind the list does not name was relayed"
    );
}

/// F3, the reviewer's steps 1–4: a plugin installed before it could play anything, updated on
/// Lucina so its manifest now declares `play-media`, becomes a screen on the next listing — no
/// re-install. The record holds words of its own (`cast`, `photo`), so an empty field is not what
/// triggers the lesson: the catalogue naming a word the record lacks is.
#[tokio::test]
async fn an_updated_plugin_learns_the_screen_word_without_a_reinstall() {
    let h = harness(true).await;
    h.seed(&[rec("lucina-trading", "lucina", true, &["cast"], &["photo"])]);

    // Before the listing: not a screen, and the play route says so without asking the plugin.
    let (status, ans) = h
        .play(
            "lucina-trading",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{ans}");
    assert_eq!(ans["error"], "not_a_screen", "{ans}");

    // One listing teaches it the word, keeps the words it held, and the TV is in the list.
    let screens = h.screens().await;
    assert_eq!(ids_of(&screens), ["lucina-trading"], "{screens:?}");
    assert_eq!(
        screens[0]["plays"],
        json!(["photo", "video"]),
        "the kinds it held, then the kinds it learned"
    );
    let stored = h.read_plugins()[0].clone();
    assert_eq!(
        stored["capabilities"],
        json!(["cast", "play-media"]),
        "{stored}"
    );
    assert_eq!(stored["plays"], json!(["photo", "video"]), "{stored}");
    assert_eq!(stored["enabled"], json!(true), "{stored}");

    // The play that was refused now relays, and the next listing changes nothing.
    let (status, ans) = h
        .play(
            "lucina-trading",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ans}");
    assert_eq!(h.play_calls(), 1, "{ans}");
    let before = h.read_plugins();
    h.screens().await;
    assert_eq!(before, h.read_plugins(), "learned once, not rewritten");
}

/// F3: a plugin with no API to relay to is not a screen that is offline. The 502 of the
/// contract is only for a screen that does not answer; anything else the relay refuses keeps
/// the status and wording `/v1/plugins/{id}/api/…` gives for the same failure — in this
/// route's own body shape (N2), not the gateway's nested one.
#[tokio::test]
async fn screens_play_keeps_the_relays_own_answer_for_other_failures() {
    let h = harness(true).await;
    // A record that declares itself a screen and has nowhere to relay to.
    for kind in ["bundle", "manifest_url"] {
        h.seed(&[rec("tv", kind, true, &["play-media"], &["video"])]);
        let (status, ans) = h
            .play(
                "tv",
                json!({"kind": "video", "item": "mid", "scope": "films"}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}: {ans}");
        assert_eq!(ans["error"], "plugin_api_missing", "{kind}: {ans}");
        assert_eq!(h.play_calls(), 0);
    }
}

/// N2: what a client written to the contract parses. Every refusal of the two screens routes is
/// `{"ok": false, "error": "<string>", "message": "<string>"}` — the relay's and the store's own
/// failures included — so `body.error` is never an object and `body.ok` is never missing. The
/// first input is the reviewer's: a `manifest_url` screen that declares `play-media` and a kind
/// but has no `apiBase`, listed online and then played, and beside it the one whose `apiBase`
/// cannot carry the `play` path at all (F1).
#[tokio::test]
async fn every_refusal_of_the_screens_routes_has_the_contract_shape() {
    fn assert_flat(ans: &Value, code: &str, what: &str) {
        let obj = ans
            .as_object()
            .unwrap_or_else(|| panic!("{what}: a body that is not an object: {ans}"));
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["error", "message", "ok"],
            "{what}: not the contract's three fields: {ans}"
        );
        assert_eq!(
            obj["ok"],
            json!(false),
            "{what}: a refusal without ok: {ans}"
        );
        assert_eq!(
            obj["error"].as_str(),
            Some(code),
            "{what}: error is not the code {code} (and so may be an object): {ans}"
        );
        assert!(
            obj["message"]
                .as_str()
                .is_some_and(|m| !m.trim().is_empty()),
            "{what}: no message: {ans}"
        );
    }

    let h = harness(true).await;
    // Two online screens that play video: one with nothing to relay to, and one whose stored
    // apiBase cannot carry the `play` path at all — F1's plugin-side input, where nothing of the
    // request ever leaves this server.
    let mut odd = rec("odd", "manifest_url", true, &["play-media"], &["video"]);
    odd["apiBase"] = json!("https://203.0.113.7/tv%20api/");
    h.seed(&[
        rec("tv", "manifest_url", true, &["play-media"], &["video"]),
        odd,
    ]);
    let screens = h.screens().await;
    assert_eq!(screens.len(), 2, "{screens:?}");
    for id in ["tv", "odd"] {
        let listed = screens
            .iter()
            .find(|s| s["id"] == json!(id))
            .unwrap_or_else(|| panic!("{id} is a screen this list does not show: {screens:?}"));
        assert_eq!(listed["online"], json!(true), "{id}");
        assert_eq!(listed["plays"], json!(["video"]), "{id}");
    }
    let (status, ans) = h
        .play(
            "tv",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{ans}");
    assert_flat(&ans, "plugin_api_missing", "a screen with no API");
    // F1: a request the gateway could not carry is the contract's screen that did not answer, in
    // the contract's shape — never the `404 not_found` that means "the screen cannot find the item".
    let (status, ans) = h
        .play(
            "odd",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{ans}");
    assert_flat(
        &ans,
        "screen_unreachable",
        "a screen this server cannot reach",
    );
    assert_names_no_internal_reason(&ans, "nothing of this request left the server");

    // The refusals this handler makes of its own.
    let h = harness(true).await;
    h.seed(&[
        rec("tv", "lucina", true, &["play-media"], &["video"]),
        rec("plain", "lucina", true, &["cast"], &["video"]),
    ]);
    let (status, ans) = h
        .play(
            "tv",
            json!({"kind": "photo", "item": "mid", "scope": "gallery"}),
        )
        .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{ans}");
    assert_flat(&ans, "unsupported", "a kind this screen does not play");
    let (status, ans) = h
        .play(
            "plain",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{ans}");
    assert_flat(&ans, "not_a_screen", "a plugin that plays no media");
    let (status, ans) = h
        .play("tv", json!({"kind": "video", "scope": "films"}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{ans}");
    assert_flat(&ans, "bad_request", "a body that does not fit the table");
    // A screen that does not answer, and one that answers 404 about its item: the two 404s
    // and the 502, all three in the one shape.
    let h = harness(false).await;
    h.seed(&[rec("tv", "lucina", true, &["play-media"], &["video"])]);
    let (status, ans) = h
        .play(
            "tv",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{ans}");
    assert_flat(&ans, "screen_unreachable", "a screen that does not answer");

    // A store that cannot be read is refused the same way on both routes, and nothing is relayed.
    let h = harness(true).await;
    h.seed(&[rec("tv", "lucina", true, &["play-media"], &["video"])]);
    let path = h.data_dir.join("plugins.json");
    let mut twice = h.read_plugins();
    twice.push(twice[0].clone());
    std::fs::write(&path, serde_json::to_vec(&twice).unwrap()).unwrap();
    let (status, body) = h.json(reqwest::Method::GET, "/v1/screens", None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_flat(&body, "internal", "an unreadable store, listed");
    let (status, ans) = h
        .play(
            "tv",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{ans}");
    assert_flat(&ans, "internal", "an unreadable store, played");
    assert_eq!(h.play_calls(), 0, "not one refusal above was relayed");
}

/// A refusal of `POST /v1/screens/{id}/play` that this server made: the contract's three flat
/// fields, with `error` the code the apps switch on.
fn assert_play_refusal(ans: &Value, code: &str, what: &str) {
    let obj = ans
        .as_object()
        .unwrap_or_else(|| panic!("{what}: a body that is not an object: {ans}"));
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["error", "message", "ok"],
        "{what}: not the contract's three fields: {ans}"
    );
    assert_eq!(obj["ok"], json!(false), "{what}: {ans}");
    assert_eq!(obj["error"].as_str(), Some(code), "{what}: {ans}");
    assert!(
        obj["message"]
            .as_str()
            .is_some_and(|m| !m.trim().is_empty()),
        "{what}: no message: {ans}"
    );
}

/// The words of a refusal that names no reason from inside this server: a screen that was never
/// asked gets the contract's sentence, not a phrase the apps could only guess at.
fn assert_names_no_internal_reason(ans: &Value, what: &str) {
    let message = ans["message"].as_str().unwrap_or_default();
    for internal in [
        "no such route",
        "apiBase",
        "apiPrefix",
        "plugins.json",
        "127.0.0.1",
        "203.0.113.7",
        "%20",
        "TOKEN_FILE",
    ] {
        assert!(
            !message.contains(internal),
            "{what}: an internal reason was passed on: {message}"
        );
    }
}

/// F1, the reviewer's plugin side: a `manifest_url` screen whose stored apiBase cannot carry the
/// fixed `play` path (a segment that needs a percent-escape, or a stored `apiPrefix` with a space
/// in it) fails at the address, before one byte is sent. That is not the screen answering
/// `404 not_found` — which the contract defines as *"the screen cannot find the item"*, and which an
/// app would then report for every film in the library, forever. It is a screen that did not answer.
#[tokio::test]
async fn a_play_to_an_address_that_cannot_carry_the_play_path_is_screen_unreachable() {
    let h = harness(true).await;
    let mut odd = rec("odd", "manifest_url", true, &["play-media"], &["video"]);
    odd["apiBase"] = json!("https://203.0.113.7/tv%20api/");
    let mut prefix = rec("prefixed", "lucina", true, &["play-media"], &["video"]);
    prefix["apiPrefix"] = json!("/tv api");
    h.seed(&[odd, prefix]);
    for id in ["odd", "prefixed"] {
        let (status, ans) = h
            .play(
                id,
                json!({"kind": "video", "item": "mid", "scope": "films"}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{id}: {ans}");
        assert_play_refusal(&ans, "screen_unreachable", "{id}'s address carries no play");
        assert_names_no_internal_reason(&ans, "{id}: the screen was never asked");
    }
    assert_eq!(h.play_calls(), 0, "the screen was never asked");
}

/// F1, the operator side of the reviewer's input, which turns out to be unreachable: a
/// `SECRETARY_LUCINA_URL` that is no URL — `lucina.home.arpa:18788`, typed without a scheme — is
/// refused when the server is built, so it never answers an app at all. The reachable form of the
/// same failure, a stored `apiPrefix` that cannot carry `play`, is tested in
/// [`a_play_to_an_address_that_cannot_carry_the_play_path_is_screen_unreachable`].
#[tokio::test]
async fn a_lucina_base_that_is_no_url_is_refused_before_it_can_answer() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(
        "lucina.home.arpa:18788".to_owned(),
        Some(LUCINA_TOKEN.to_owned()),
    );
    cfg.data_dir = dir.path().join("state");
    let err = AppState::new(&cfg)
        .err()
        .expect("a lucina url that is no url booted anyway");
    assert!(
        err.to_string().contains("lucina url"),
        "refused for something else: {err}"
    );
}

/// F1: the apiBase guard turning a stored address down is the same failure one step later — the
/// screen is never reached — and its code (`bad_request`, which the contract gives to a screen for
/// a body that does not fit the table) does not leave this route. The reason stays in the log.
/// The screen is named `guardtv` so the log assertions below read only this test's lines: the
/// capture is one buffer for the whole binary.
#[tokio::test]
async fn a_play_to_a_screen_at_an_address_the_guard_turns_down_is_screen_unreachable() {
    // The subscriber goes in before the requests, so the lines they write are the ones read.
    logs();
    let h = harness(true).await;
    let mut priv_base = rec("guardtv", "manifest_url", true, &["play-media"], &["video"]);
    priv_base["apiBase"] = json!("https://127.0.0.1/api/");
    h.seed(&[priv_base]);
    let (status, ans) = h
        .play(
            "guardtv",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{ans}");
    assert_play_refusal(&ans, "screen_unreachable", "an apiBase behind the guard");
    assert_names_no_internal_reason(&ans, "the guard turned the address down");
    assert_eq!(h.play_calls(), 0);

    // N3: and the reason went somewhere the owner can actually read. The app holds the contract's
    // sentence and nothing else, so a line below `info` is no answer at all — the deployed server
    // emits `info` and above (`cli.rs`'s default filter is `secretary_server=info`), and so does
    // this capture. One line for this press, naming the screen, which failure it was, and the words
    // the relay used.
    let lines = unreachable_lines("guardtv");
    assert_eq!(
        lines.len(),
        1,
        "no reason for this press was logged where the owner reads: {lines:?}"
    );
    let line = &lines[0];
    assert!(line.contains("site=guard"), "{line}");
    assert!(line.contains("bad_request"), "{line}");
    assert!(line.contains("apiBase"), "{line}");
    assert_eq!(line.lines().count(), 1, "not one line: {line}");
}

/// N3: behind every `502 screen_unreachable` of the play route there is a reason, and it is written
/// where the owner actually reads it. The app gets one fixed sentence, so a cause logged below
/// `info` is no cause at all: the deployed server emits `info` and above (`cli.rs`'s default filter
/// is `secretary_server=info`), and so is this capture. One line per press, naming the screen, which
/// of the relay's failures it was, and the code and words the relay used. The answer side of the rule
/// is asserted in `only_a_contract_answer_passes_the_play_relay`, and the guard's in
/// `a_play_to_a_screen_at_an_address_the_guard_turns_down_is_screen_unreachable`.
#[tokio::test]
async fn a_screen_unreachable_names_its_reason_in_the_log() {
    logs();
    let h = harness(true).await;
    // A stored `apiPrefix` that cannot carry the fixed `play` path: the request never left this
    // server, which is one of the three failures the relay answers with before it sends. The app gets
    // the contract's sentence, so the line has to say which failure it was and in whose words.
    let mut prefix = rec("pathtv", "lucina", true, &["play-media"], &["video"]);
    prefix["apiPrefix"] = json!("/tv api");
    h.seed(&[prefix]);
    let (status, ans) = h
        .play(
            "pathtv",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{ans}");
    assert_play_refusal(
        &ans,
        "screen_unreachable",
        "an apiPrefix that cannot carry play",
    );
    assert_names_no_internal_reason(&ans, "a path this server could not build");
    let lines = unreachable_lines("pathtv");
    assert_eq!(
        lines.len(),
        1,
        "no reason for this press was logged where the owner reads: {lines:?}"
    );
    let line = lines.first().map(String::as_str).unwrap_or_default();
    assert!(line.contains("screen=pathtv"), "{line}");
    assert!(line.contains("site=path"), "{line}");
    assert!(line.contains("not_found"), "{line}");
    assert_eq!(line.lines().count(), 1, "not one line: {line}");
}

/// The reason lines behind the play route's `502 screen_unreachable`s, for the screen named in
/// them: what came back or what failed, which the app never sees. The capture emits `info` and
/// above, which is what the deployed server emits (`cli.rs` defaults to `secretary_server=info`),
/// so a line written below that is not in here — and that is the whole point of N3.
fn unreachable_lines(screen: &str) -> Vec<String> {
    log_text()
        .lines()
        .filter(|l| l.contains(&format!("screens: play screen={screen}")) && l.contains(" reason="))
        .map(str::to_owned)
        .collect()
}

/// F1, the other half of the rule: a failure that is this server's own — a stored apiBase it cannot
/// even parse — is answered with the gateway's own code of the closed list, at 500, and never with
/// one of the screen's.
#[tokio::test]
async fn a_play_with_an_unparsable_api_base_is_the_gateways_own_failure() {
    let h = harness(true).await;
    let mut broken = rec("tv", "manifest_url", true, &["play-media"], &["video"]);
    broken["apiBase"] = json!("not a url");
    h.seed(&[broken]);
    let (status, ans) = h
        .play(
            "tv",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{ans}");
    assert_play_refusal(&ans, "internal", "an apiBase that is not a URL");
    assert_eq!(h.play_calls(), 0);
}

/// F3, the other half: the configuration refusing is not the screen refusing, and the
/// contract's 502 carries words of its own rather than whatever the relay's internals said.
/// N2: those answers are the contract's flat body, so `error` is a string here too.
#[tokio::test]
async fn screens_play_502_is_only_for_a_screen_that_does_not_answer() {
    // No service token on this server: the plugin cannot be reached at the configuration.
    let h = harness_without_token().await;
    h.seed(&[rec("tv", "lucina", true, &["play-media"], &["video"])]);
    let (status, ans) = h
        .play(
            "tv",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{ans}");
    assert_eq!(ans["error"], "lucina_not_configured", "{ans}");
    assert_eq!(ans["ok"], json!(false), "{ans}");

    // A token, and a Lucina that is not there: this one is the contract's unreachable screen.
    let h = harness(false).await;
    h.seed(&[rec("tv", "lucina", true, &["play-media"], &["video"])]);
    let (status, ans) = h
        .play(
            "tv",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{ans}");
    assert_eq!(ans["ok"], json!(false));
    assert_eq!(ans["error"], "screen_unreachable");
    let message = ans["message"].as_str().unwrap_or_default();
    assert!(!message.is_empty(), "{ans}");
    for internal in ["TOKEN_FILE", "plugins.json", "apiBase", "store"] {
        assert!(
            !message.contains(internal),
            "an internal reason was passed on: {message}"
        );
    }
}

/// F4: the write-back a stale record owes is not the listing's problem — the answer is still a
/// list of screens, logged once and retried by the next one. N3 says what that list may hold in
/// the meantime: the words of the records, and nothing the catalogue could have taught.
#[tokio::test]
async fn screens_list_answers_when_the_store_cannot_be_written() {
    let h = harness(true).await;
    h.seed(&[json!({"id":"lucina-trading","name":"Trading","version":"1","sourceKind":"lucina","sourceUrl":"lucina://lucina-trading","enabled":true,"installedAt":"2020-01-01T00:00:00Z"})]);
    // The store's temp file cannot be created: a directory stands in its place.
    let blocked = h.data_dir.join(".plugins.json.tmp");
    std::fs::create_dir(&blocked).unwrap();
    let (status, body) = h.json(reqwest::Method::GET, "/v1/screens", None).await;
    std::fs::remove_dir(&blocked).unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "a failed write is not a failed list: {body}"
    );
    assert_eq!(
        body["ok"],
        json!(true),
        "the answer is still a list of screens: {body}"
    );
    let screens = body["screens"].as_array().cloned().unwrap_or_default();
    // Nothing was written, so the record is as it was seeded ...
    assert_eq!(
        h.read_plugins()[0].get("capabilities"),
        None,
        "the failed write changed nothing"
    );
    // ... and the record is what the list is built from: a screen it does not know yet is not
    // advertised as one, because the play route would refuse it.
    assert!(
        !ids_of(&screens).contains(&"lucina-trading"),
        "the catalogue's words reached the list although the store kept none: {body}"
    );
    // ... and the next listing, with the store writable again, writes it and lists it.
    let screens = h.screens().await;
    assert!(
        ids_of(&screens).contains(&"lucina-trading"),
        "retried, not lost: {screens:?}"
    );
    assert_eq!(
        h.read_plugins()[0]["capabilities"],
        json!(["play-media"]),
        "retried, not lost"
    );
    assert_eq!(
        screens[0]["plays"],
        json!(["video", "photo"]),
        "{screens:?}"
    );
}

/// N3: the listing and the play gate take their words from the same records in the same request,
/// so a store that cannot be written cannot make `GET /v1/screens` advertise what
/// `POST /v1/screens/{id}/play` then refuses. The reviewer's sequence, with their fixture: a
/// pre-TC-C048 `lucina-trading` record, a catalogue that names `play-media` and two kinds, and the
/// data dir unable to hold the write.
#[tokio::test]
async fn an_unwritable_store_lists_no_screen_the_play_route_refuses() {
    let stale = json!({"id":"lucina-trading","name":"Trading","version":"1","sourceKind":"lucina","sourceUrl":"lucina://lucina-trading","enabled":true,"installedAt":"2020-01-01T00:00:00Z"});
    let h = harness(true).await;
    h.seed(std::slice::from_ref(&stale));
    let blocked = h.data_dir.join(".plugins.json.tmp");
    std::fs::create_dir(&blocked).unwrap();

    // Twice, because the app retries what it cannot make work: no listing ever shows a screen
    // that the same server refuses to play.
    for round in 1..=2 {
        let body = h.json(reqwest::Method::GET, "/v1/screens", None).await.1;
        let screens = body["screens"].as_array().cloned().unwrap_or_default();
        // Every listed screen is a screen this very server accepts, kind for kind.
        for screen in &screens {
            let id = screen["id"].as_str().unwrap_or_default();
            for kind in screen["plays"]
                .as_array()
                .map(|k| k.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_default()
            {
                let (status, ans) = h
                    .play(id, json!({"kind": kind, "item": "mid", "scope": "films"}))
                    .await;
                assert_ne!(
                    ans["error"],
                    "not_a_screen",
                    "round {round}: {id} was listed and then refused as no screen: {ans} / {screens:?}"
                );
                assert_ne!(
                    ans["error"],
                    "unsupported",
                    "round {round}: {id} was listed as playing {kind} and then refused it: {ans} / {screens:?}"
                );
                assert_ne!(
                    status,
                    StatusCode::NOT_FOUND,
                    "round {round}: {id} listed, refused 404: {ans}"
                );
            }
        }
        // And this record in particular: the catalogue calls it a screen, the store cannot be
        // told, so it is listed as no screen at all — which is what the gate says.
        assert!(
            !ids_of(&screens).contains(&"lucina-trading"),
            "round {round}: advertised from the catalogue while the record holds nothing: {screens:?}"
        );
        let (status, ans) = h
            .play(
                "lucina-trading",
                json!({"kind": "video", "item": "mid", "scope": "films"}),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{ans}");
        assert_eq!(ans["error"], "not_a_screen", "{ans}");
        assert_eq!(h.play_calls(), 0, "round {round}: a refusal was relayed");
    }

    // Once the store can be written, the same two routes agree the other way: the screen appears
    // and plays.
    std::fs::remove_dir(&blocked).unwrap();
    let screens = h.screens().await;
    assert!(ids_of(&screens).contains(&"lucina-trading"), "{screens:?}");
    let (status, ans) = h
        .play(
            "lucina-trading",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ans}");
    assert_eq!(h.play_calls(), 1, "{ans}");
}

/// N4: a record that knows it is a screen but not what it plays learns its kinds from the
/// catalogue the same way an empty record learns both — otherwise the next version of the
/// manifest sits unread and the screen refuses every kind until it is re-installed. The
/// reviewer's steps 1–4, with their record: capabilities held, kinds none, the mock's catalogue
/// naming `video` and `photo`.
#[tokio::test]
async fn a_screen_that_knows_no_kinds_learns_them_from_the_catalogue() {
    let h = harness(true).await;
    h.seed(&[rec("lucina-trading", "lucina", true, &["play-media"], &[])]);

    // The state the finding is about: an online screen that refuses every kind.
    let (status, ans) = h
        .play(
            "lucina-trading",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{ans}");
    assert_eq!(ans["error"], "unsupported", "{ans}");
    assert_eq!(h.play_calls(), 0, "a refusal was relayed");

    // One listing is enough: the catalogue's kinds are written to the empty field, the
    // capabilities the record holds are left alone, and the list shows what the store now says.
    let screens = h.screens().await;
    assert_eq!(ids_of(&screens), ["lucina-trading"], "{screens:?}");
    assert_eq!(
        screens[0]["plays"],
        json!(["video", "photo"]),
        "the empty field was filled, not skipped"
    );
    let stored = h.read_plugins()[0].clone();
    assert_eq!(stored["plays"], json!(["video", "photo"]), "{stored}");
    assert_eq!(stored["capabilities"], json!(["play-media"]), "{stored}");

    // The gate agrees with the list on the same call: what it took to be refused now plays.
    let (status, ans) = h
        .play(
            "lucina-trading",
            json!({"kind": "video", "item": "mid", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ans}");
    assert_eq!(h.play_calls(), 1, "{ans}");

    // And it is learned once: a record that holds both lists is not rewritten on the next call.
    let before = h.read_plugins();
    let screens = h.screens().await;
    assert_eq!(
        screens[0]["plays"],
        json!(["video", "photo"]),
        "{screens:?}"
    );
    assert_eq!(before, h.read_plugins(), "no write without a lesson");
}

/// F5: the 16 KiB a play request may be, asserted on the route rather than only in the unit
/// test of the parser.
#[tokio::test]
async fn screens_play_refuses_a_body_past_the_cap() {
    let h = harness(true).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    for size in [17 * 1024, 20 * 1024, 64 * 1024] {
        let (status, ans) = h
            .play(
                "lucina-trading",
                json!({"kind": "video", "item": "i".repeat(size), "scope": "films"}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{size} bytes: {ans}");
        assert_eq!(ans["error"], "bad_request", "{size} bytes: {ans}");
    }
    assert_eq!(h.play_calls(), 0, "not one oversized body was relayed");
}

/// F5: which plugin the relay reaches. Two screens are installed and the second is played:
/// the call goes to that plugin's own play path and the other is never asked.
#[tokio::test]
async fn screens_play_relays_to_the_screen_it_names() {
    let h = harness(true).await;
    h.seed(&[
        rec("tvone", "lucina", true, &["play-media"], &["video"]),
        rec(
            "tvtwo",
            "lucina",
            true,
            &["play-media"],
            &["video", "photo"],
        ),
    ]);
    let (status, ans) = h
        .play(
            "tvtwo",
            json!({"kind": "photo", "item": "mid-2", "scope": "gallery", "album": "Trip"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ans}");
    let paths = h.play_paths();
    assert_eq!(
        paths,
        vec!["POST /api/secretary/plugins/tvtwo/api/play".to_owned()],
        "only the played screen's own prefix was called"
    );
    assert_eq!(h.last_play_body()["item"], "mid-2");
    // Playing the other screen addresses the other plugin.
    let (status, _) = h
        .play(
            "tvone",
            json!({"kind": "video", "item": "f1", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        h.play_paths().last().unwrap(),
        "POST /api/secretary/plugins/tvone/api/play"
    );
}

/// F5: a play answer is the relay's, so it is inert and carries nobody's cookie — the
/// plugin's own and the gateway's alike.
#[tokio::test]
async fn a_play_answer_is_inert_and_carries_no_cookie() {
    let h = harness(true).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    for (path, want) in [
        ("/v1/screens/lucina-trading/play", StatusCode::OK),
        ("/v1/screens/nosuch/play", StatusCode::NOT_FOUND),
    ] {
        let resp = h
            .req(reqwest::Method::POST, path)
            .json(&json!({"kind": "video", "item": "mid", "scope": "films"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), want, "{path}");
        let hd = resp.headers();
        assert_eq!(
            hd.get(header::CONTENT_SECURITY_POLICY)
                .map(|v| v.to_str().unwrap()),
            Some(API_CSP),
            "{path}: the answer cannot be a document on this origin"
        );
        assert_eq!(
            hd.get(header::X_CONTENT_TYPE_OPTIONS)
                .map(|v| v.to_str().unwrap()),
            Some("nosniff"),
            "{path}"
        );
        assert!(
            hd.get(header::SET_COOKIE).is_none(),
            "{path}: no cookie rode along"
        );
    }
    // The plugin's own answer keeps its type and is not cacheable.
    let resp = h
        .req(reqwest::Method::POST, "/v1/screens/lucina-trading/play")
        .json(&json!({"kind": "video", "item": "mid", "scope": "films"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap()),
        Some("application/json")
    );
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .map(|v| v.to_str().unwrap()),
        Some("no-store")
    );
}

/// F5: the odd manifest values through the route that stores them, not only through the pure
/// builder. More words than a list may hold, words that are not words, and a non-array.
#[tokio::test]
async fn an_overstated_manifest_is_bounded_on_the_install_route() {
    let h = harness(true).await;
    let (status, body) = h.install(json!({"lucinaId": "lucina-odd"})).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a manifest is never refused for overstating: {body}"
    );
    let caps = body["plugin"]["capabilities"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(caps.len(), 16, "MAX_WORDS, and no more: {caps:?}");
    assert_eq!(caps[0], json!("play-media"), "in the manifest's own order");
    assert_eq!(
        caps[1],
        json!("cast"),
        "the odd values in between were dropped"
    );
    assert_eq!(caps[2], json!("w0"));
    assert_eq!(caps[15], json!("w13"));
    assert_eq!(
        body["plugin"]["plays"],
        json!([]),
        "a non-array is no list at all"
    );
    assert_eq!(
        h.read_plugins()
            .into_iter()
            .find(|r| r["id"] == "lucina-odd")
            .unwrap()["capabilities"],
        json!(caps),
        "the same bounded list on disk"
    );
    // It is a screen that plays nothing: listed, and every kind is refused here.
    let screens = h.screens().await;
    let odd = screens
        .iter()
        .find(|s| s["id"] == json!("lucina-odd"))
        .expect("play-media makes it a screen");
    assert_eq!(odd["plays"], json!([]));
    for kind in ["video", "photo"] {
        let (status, ans) = h
            .play(
                "lucina-odd",
                json!({"kind": kind, "item": "mid", "scope": "films"}),
            )
            .await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{kind}: {ans}");
    }
    assert_eq!(h.play_calls(), 0);
}

/// F5: a control character in a play field is refused here rather than relayed as two lines.
#[tokio::test]
async fn screens_play_refuses_a_control_character_in_a_field() {
    let h = harness(true).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    for b in [
        json!({"kind": "video", "item": "mid\n1", "scope": "films"}),
        json!({"kind": "video", "item": "mid", "scope": "films", "album": "Trip\t2"}),
        json!({"kind": "photo", "item": "mid\u{7}", "scope": "gallery"}),
    ] {
        let (status, ans) = h.play("lucina-trading", b.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{b}: {ans}");
        assert_eq!(ans["error"], "bad_request", "{b}: {ans}");
    }
    assert_eq!(h.play_calls(), 0, "nothing odd was relayed");
    // An ordinary space inside the id is not odd, and reaches the screen as it was given.
    let (status, _) = h
        .play(
            "lucina-trading",
            json!({"kind": "video", "item": "mid 1", "scope": "films"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h.last_play_body()["item"], "mid 1");
}

/// F5: the write behind a browser session needs the CSRF header and shares the device's
/// rate-limit bucket, exactly as the plugin routes it sits beside do.
#[tokio::test]
async fn screens_routes_over_a_session_need_csrf_and_share_the_limit() {
    let h = harness(true).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    let cookie = h.session_cookie().await;
    let body = json!({"kind": "video", "item": "mid", "scope": "films"});

    // A read goes on the cookie alone.
    let r = h
        .http
        .get(format!("{}/v1/screens", h.base))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // The write without the header is refused before the handler runs, so the screen is
    // never asked and the store is never touched.
    let r = h
        .http
        .post(format!("{}/v1/screens/lucina-trading/play", h.base))
        .header("cookie", &cookie)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let refused: Value = r.json().await.unwrap();
    assert_eq!(refused["error"]["code"], "csrf", "{refused}");
    assert_eq!(h.play_calls(), 0, "refused before anything was relayed");
    // A wrong value is as good as none.
    let r = h
        .http
        .post(format!("{}/v1/screens/lucina-trading/play", h.base))
        .header("cookie", &cookie)
        .header("x-secretary-csrf", "0")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_eq!(h.play_calls(), 0);

    // With it, the same write goes through.
    let r = h
        .http
        .post(format!("{}/v1/screens/lucina-trading/play", h.base))
        .header("cookie", &cookie)
        .header("x-secretary-csrf", "1")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(h.play_calls(), 1);
}

/// F5: the rate limit of `auth::authorize` covers both new routes.
#[tokio::test]
async fn screens_routes_are_rate_limited_per_device() {
    let h = harness_with_limit(6).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    let cookie = h.session_cookie().await;
    let body = json!({"kind": "video", "item": "mid", "scope": "films"});
    let mut statuses = Vec::new();
    for _ in 0..12 {
        let r = h
            .http
            .post(format!("{}/v1/screens/lucina-trading/play", h.base))
            .header("cookie", &cookie)
            .header("x-secretary-csrf", "1")
            .json(&body)
            .send()
            .await
            .unwrap();
        statuses.push(r.status());
    }
    for &s in &statuses {
        assert!(
            matches!(s, StatusCode::OK | StatusCode::TOO_MANY_REQUESTS),
            "an answer the limit did not give: {s}"
        );
    }
    let limited = statuses
        .iter()
        .filter(|s| **s == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert!(
        limited > 0,
        "the device's bucket never filled: {statuses:?}"
    );
    assert_eq!(
        statuses.iter().filter(|s| **s == StatusCode::OK).count(),
        h.play_calls(),
        "every request the limit let through was relayed once, and no other was"
    );
}
