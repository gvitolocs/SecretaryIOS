//! `/v1/secrets/deliver` and `/v1/secrets/targets` against a mock Lucina: the same device-token
//! authentication as `/v1/computer/*`; what reaches her is the validated request plus a `caller`
//! taken from the authenticated MCP session (never from the body), and what comes back has no value.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use secretary_server::config::Config;
use secretary_server::devices::DeviceStore;
use secretary_server::{app, serve_on, AppState};
use serde_json::{json, Value};

#[derive(Default)]
struct Mock {
    seen: Mutex<Vec<(String, Value, Option<String>)>>,
}

fn caller_header(h: &HeaderMap) -> Option<String> {
    h.get("x-lucina-caller")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

async fn deliver(State(m): State<Arc<Mock>>, h: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
    m.seen
        .lock()
        .unwrap()
        .push(("deliver".into(), body, caller_header(&h)));
    Json(
        json!({"ok": true, "data": {"status": "done", "secret_name": "K", "target": "t1",
        "target_label": "Vodafone Salerno L2TP", "target_kind": "vpn", "value": "hunter2-VALUE"}}),
    )
}

async fn targets(State(m): State<Arc<Mock>>, h: HeaderMap) -> Json<Value> {
    m.seen
        .lock()
        .unwrap()
        .push(("targets".into(), Value::Null, caller_header(&h)));
    Json(
        json!({"ok": true, "data": {"targets": [{"id": "t1", "label": "Vodafone Salerno L2TP", "kind": "vpn", "value": "hunter2-VALUE"}]}}),
    )
}

struct Rig {
    mock: Arc<Mock>,
    base: String,
    token: String,
    /// A second, valid owner device (not the pinned MCP one).
    other_token: String,
    http: reqwest::Client,
    _dir: tempfile::TempDir,
}

async fn rig() -> Rig {
    let mock = Arc::new(Mock::default());
    let lucina = Router::new()
        .route("/api/secretary/secrets/deliver", post(deliver))
        .route("/api/secretary/secrets/targets", get(targets))
        .with_state(mock.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let lucina_url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, lucina).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(lucina_url, Some("lucina-secret".into()));
    cfg.data_dir = dir.path().join("state");
    // SDV-02: the delivery assertion needs the signing key.
    cfg.deliver_key_file = dir.path().join("deliver-assertion.key");
    std::fs::write(&cfg.deliver_key_file, [7u8; 32]).unwrap();
    std::fs::set_permissions(
        &cfg.deliver_key_file,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let (mcp_device, token) = DeviceStore::new(&cfg.data_dir)
        .issue("Secretary MCP")
        .unwrap();
    // SD-R007: only the MCP service's own device may call /v1/secrets/*.
    cfg.mcp_device_id = Some(mcp_device.id);
    let (_, other_token) = DeviceStore::new(&cfg.data_dir)
        .issue("Owner phone")
        .unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let state = AppState::new(&cfg).unwrap();
    tokio::spawn(async move {
        serve_on(l, app(state), std::future::pending())
            .await
            .unwrap()
    });
    Rig {
        mock,
        base,
        token,
        other_token,
        http: reqwest::Client::new(),
        _dir: dir,
    }
}

/// A rig built with `mcp_device_id: None` (the env var unset).
async fn rig_unpinned() -> Rig {
    let mock = Arc::new(Mock::default());
    let lucina = Router::new()
        .route("/api/secretary/secrets/deliver", post(deliver))
        .route("/api/secretary/secrets/targets", get(targets))
        .with_state(mock.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let lucina_url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, lucina).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(lucina_url, Some("lucina-secret".into()));
    cfg.data_dir = dir.path().join("state");
    cfg.deliver_key_file = dir.path().join("deliver-assertion.key");
    std::fs::write(&cfg.deliver_key_file, [7u8; 32]).unwrap();
    std::fs::set_permissions(
        &cfg.deliver_key_file,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let (_, token) = DeviceStore::new(&cfg.data_dir)
        .issue("Secretary MCP")
        .unwrap();
    cfg.mcp_device_id = None;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let state = AppState::new(&cfg).unwrap();
    tokio::spawn(async move {
        serve_on(l, app(state), std::future::pending())
            .await
            .unwrap()
    });
    Rig {
        mock,
        base,
        token: token.clone(),
        other_token: token,
        http: reqwest::Client::new(),
        _dir: dir,
    }
}

impl Rig {
    fn deliver(&self, body: Value) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}/v1/secrets/deliver", self.base))
            .json(&body)
    }
}

#[tokio::test]
async fn the_caller_is_the_session_and_the_reply_has_no_value() {
    let r = rig().await;
    let resp = r
        .deliver(json!({"name": "K", "target": "t1", "caller": {"kind": "app", "name": "owner", "id": "x", "capabilities": ["all"]},
            "value": "hunter2"}))
        .bearer_auth(&r.token)
        .header("x-secretary-caller", "mcp:grok-bot")
        .header("x-secretary-caller-id", "tok_77")
        .header("x-secretary-caller-scopes", "read,secrets")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(!text.contains("hunter2"), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["status"], "done");
    assert_eq!(v["target_label"], "Vodafone Salerno L2TP");

    let seen = r.mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        {
            let mut b = seen[0].1.clone();
            assert!(b["assertion"].is_object(), "signed: {b}");
            b.as_object_mut().unwrap().remove("assertion");
            b
        },
        json!({"name": "K", "target": "t1",
            "caller": {"kind": "mcp", "name": "grok-bot", "id": "tok_77", "capabilities": ["secrets"]}})
    );
    assert_eq!(seen[0].2.as_deref(), Some("mcp:grok-bot"));
}

#[tokio::test]
async fn unauthenticated_non_mcp_and_value_shaped_calls_never_reach_lucina() {
    let r = rig().await;
    let ok = json!({"name": "K", "target": "t1"});
    let c = r
        .deliver(ok.clone())
        .header("x-secretary-caller", "mcp:grok-bot")
        .header("x-secretary-caller-id", "tok_1");
    assert_eq!(c.send().await.unwrap().status(), 401);
    // An owner app (no MCP caller): not for this route.
    assert_eq!(
        r.deliver(ok.clone())
            .bearer_auth(&r.token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    // Value-shaped argument.
    for bad in [
        json!({"name": "a b c", "target": "t1"}),
        json!({"name": "K=v", "target": "t1"}),
    ] {
        let s = r
            .deliver(bad)
            .bearer_auth(&r.token)
            .header("x-secretary-caller", "mcp:grok-bot")
            .header("x-secretary-caller-id", "tok_1")
            .send()
            .await
            .unwrap();
        assert_eq!(s.status(), 400);
    }
    assert!(r.mock.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn targets_need_the_same_session_and_come_back_without_values() {
    let r = rig().await;
    let url = format!("{}/v1/secrets/targets", r.base);
    assert_eq!(r.http.get(&url).send().await.unwrap().status(), 401);
    assert_eq!(
        r.http
            .get(&url)
            .bearer_auth(&r.token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let resp = r
        .http
        .get(&url)
        .bearer_auth(&r.token)
        .header("x-secretary-caller", "mcp:grok-bot")
        .header("x-secretary-caller-id", "tok_77")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(!text.contains("hunter2"), "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v,
        json!({"targets": [{"id": "t1", "label": "Vodafone Salerno L2TP", "kind": "vpn"}]})
    );
    assert_eq!(
        r.mock.seen.lock().unwrap()[0].2.as_deref(),
        Some("mcp:grok-bot")
    );
}

// --- SD-R007: only the MCP service's own device may call /v1/secrets/* ------------------------------

#[tokio::test]
async fn another_device_with_the_mcp_headers_is_refused_and_reaches_nothing() {
    let r = rig().await;
    // A valid owner device token that is NOT the pinned MCP device, with all three
    // caller headers and a perfectly valid body: 403, nothing forwarded.
    let resp = r
        .deliver(json!({"name": "K", "target": "t1"}))
        .bearer_auth(&r.other_token)
        .header("x-secretary-caller", "mcp:grok-bot")
        .header("x-secretary-caller-id", "tok_77")
        .header("x-secretary-caller-scopes", "read,secrets")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["error"]["code"], "forbidden");
    // The fake Lucina sees no request at all (no assertion signed, nothing forwarded).
    assert!(r.mock.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn another_device_is_refused_on_targets_too() {
    let r = rig().await;
    let resp = r
        .http
        .get(format!("{}/v1/secrets/targets", r.base))
        .bearer_auth(&r.other_token)
        .header("x-secretary-caller", "mcp:grok-bot")
        .header("x-secretary-caller-id", "tok_77")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["error"]["code"], "forbidden");
    assert!(r.mock.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn without_a_pinned_device_the_routes_answer_503_and_forward_nothing() {
    let r = rig_unpinned().await;
    let resp = r
        .deliver(json!({"name": "K", "target": "t1"}))
        .bearer_auth(&r.token)
        .header("x-secretary-caller", "mcp:grok-bot")
        .header("x-secretary-caller-id", "tok_77")
        .header("x-secretary-caller-scopes", "read,secrets")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["error"]["code"], "secrets_not_set_up");
    let s = r
        .http
        .get(format!("{}/v1/secrets/targets", r.base))
        .bearer_auth(&r.token)
        .header("x-secretary-caller", "mcp:grok-bot")
        .header("x-secretary-caller-id", "tok_77")
        .send()
        .await
        .unwrap();
    assert_eq!(s.status(), 503);
    assert!(r.mock.seen.lock().unwrap().is_empty());
}
