//! LT-C007: dynamic plugins for the apps. A mock Lucina plays the local plugin
//! registry (`/api/secretary/plugins*`); the requests go through the real
//! `secretary-server` stack — device auth, the owner gate, the store in the data
//! dir, the sandbox of a UI answer and both halves of the API relay.
//!
//! What has to hold: only the owner's own apps get in; a plugin page comes back
//! sandboxed, bridged and without anybody's cookies; a `lucina` plugin's UI and
//! API reach Lucina with the *server's* token and never the caller's; and an
//! outside source is HTTPS to a public address or nothing at all.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use secretary_server::config::Config;
use secretary_server::devices::DeviceStore;
use secretary_server::plugins::SANDBOX_CSP;
use secretary_server::{app, serve_on, AppState};
use serde_json::{json, Value};

const LUCINA_TOKEN: &str = "lucina-server-secret";
const TRADING_HTML: &str =
    "<!doctype html><html><head><title>Trading</title></head><body><p>p</p></body></html>";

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
    // TC-C048: a screen's play path. The item picks which of the contract's answers
    // come back, so one screen can stand in for 200, 400, 404, 409 and 415.
    if path.ends_with("/api/play") {
        let sent: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let item = sent
            .get("item")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let (code, resp) = match item.as_str() {
            "want400" => (
                400u16,
                json!({"ok": false, "error": "bad_request", "message": "plugin says no"}),
            ),
            "want404" => (404, json!({"ok": false, "error": "not_found", "message": "no item"})),
            "want409" => (409, json!({"ok": false, "error": "busy", "message": "busy"})),
            "want415" => (
                415,
                json!({"ok": false, "error": "unsupported", "message": "cannot play"}),
            ),
            _ => (200, json!({"ok": true, "state": "playing", "item": item})),
        };
        return (
            StatusCode::from_u16(code).unwrap(),
            Json(resp),
        )
            .into_response();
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

/// `with_lucina` false is a server that cannot reach Lucina at all.
async fn harness(with_lucina: bool) -> H {
    let mock = Arc::new(Lucina::default());
    let lucina_url = if with_lucina {
        spawn_plain(Router::new().fallback(lucina).with_state(mock.clone())).await
    } else {
        "http://127.0.0.1:1".to_owned()
    };
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(lucina_url, Some(LUCINA_TOKEN.into()));
    cfg.data_dir = dir.path().join("state");
    let store = DeviceStore::new(&cfg.data_dir);
    let (_, token) = store.issue("test iPhone").unwrap();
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
        token,
        data_dir: cfg.data_dir.clone(),
        http: reqwest::Client::new(),
        lucina: mock,
        _dir: dir,
    }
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
    assert!(!ids.contains(&"off1"), "a disabled plugin is not a screen: {ids:?}");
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
    assert_eq!(get("tv2")["online"], json!(false), "installed but not online");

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
    assert_eq!(trading["name"], "Trading", "nothing else in the record changed");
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
    assert_eq!(keys, ["item", "kind", "scope"], "only the fields it was sent");

    // The optional fields ride along when present.
    let (status, _) = h
        .play(
            "lucina-trading",
            json!({"kind": "photo", "item": "p9", "scope": "gallery", "album": "Trip", "positionMs": 4200}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let sent = h.last_play_body();
    let mut keys: Vec<&str> = sent.as_object().unwrap().keys().map(String::as_str).collect();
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
        .play("phototv", json!({"kind": "video", "item": "mid", "scope": "films"}))
        .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{ans}");
    assert_eq!(ans["error"], "unsupported");
    assert_eq!(h.play_calls(), 0, "a kind it does not play never reaches it");

    let (status, _) = h
        .play("phototv", json!({"kind": "photo", "item": "mid", "scope": "gallery"}))
        .await;
    assert_eq!(status, StatusCode::OK, "a kind it does play relays");
    assert_eq!(h.play_calls(), 1);
}

#[tokio::test]
async fn screens_play_refuses_an_id_that_is_not_a_screen() {
    let h = harness(true).await;
    h.install(json!({"lucinaId": "lucina-trading"})).await;
    h.seed(&[
        rec("lucina-trading", "lucina", true, &["play-media"], &["video", "photo"]),
        rec("plain", "lucina", true, &["cast"], &["video"]),
    ]);
    for id in ["nope", "plain"] {
        let (status, ans) = h
            .play(id, json!({"kind": "video", "item": "a", "scope": "films"}))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}: {ans}");
        assert_eq!(ans["error"], "not_found", "{id}");
    }
    assert_eq!(h.play_calls(), 0);
}

#[tokio::test]
async fn screens_play_502_when_the_screen_does_not_answer() {
    let h = harness(false).await; // no Lucina: the relay cannot reach the plugin
    h.seed(&[rec("tv", "lucina", true, &["play-media"], &["video"])]);
    let (status, ans) = h
        .play("tv", json!({"kind": "video", "item": "a", "scope": "films"}))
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
        assert_eq!(body["error"]["code"], "owner_only", "{path}");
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
