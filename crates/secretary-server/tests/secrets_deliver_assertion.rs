//! SDV-02: every forwarded `/v1/secrets/deliver` carries a delivery assertion signed with the key of
//! its own (`SECRETARY_DELIVER_ASSERTION_KEY_FILE`), for the authenticated MCP session and exactly
//! the fields forwarded. No usable key: 503 and nothing forwarded. The key never shows in a reply or a log.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use lucina_assertion::ring::signature::{Ed25519KeyPair, KeyPair};
use secretary_server::config::Config;
use secretary_server::devices::DeviceStore;
use secretary_server::{app, serve_on, AppState};
use serde_json::{json, Value};

const SEED: [u8; 32] = [0x5a; 32];

#[derive(Default)]
struct Mock {
    seen: Mutex<Vec<Value>>,
}

async fn deliver(State(m): State<Arc<Mock>>, Json(body): Json<Value>) -> Json<Value> {
    m.seen.lock().unwrap().push(body);
    Json(json!({"ok": true, "data": {"status": "done", "secret_name": "K", "target": "t1"}}))
}

struct Rig {
    mock: Arc<Mock>,
    base: String,
    token: String,
    http: reqwest::Client,
    dir: tempfile::TempDir,
}

/// `key`: the key file's bytes and mode; `None`: no file.
async fn rig(key: Option<(&[u8], u32)>) -> Rig {
    let mock = Arc::new(Mock::default());
    let lucina = Router::new()
        .route("/api/secretary/secrets/deliver", post(deliver))
        .with_state(mock.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let lucina_url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, lucina).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(lucina_url, Some("lucina-secret".into()));
    cfg.data_dir = dir.path().join("state");
    cfg.deliver_key_file = dir.path().join("deliver-assertion.key");
    if let Some((bytes, mode)) = key {
        std::fs::write(&cfg.deliver_key_file, bytes).unwrap();
        std::fs::set_permissions(&cfg.deliver_key_file, std::fs::Permissions::from_mode(mode))
            .unwrap();
    }
    let (mcp_device, token) = DeviceStore::new(&cfg.data_dir)
        .issue("Secretary MCP")
        .unwrap();
    // SD-R007: pin the route to this device's own id.
    cfg.mcp_device_id = Some(mcp_device.id);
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
        http: reqwest::Client::new(),
        dir,
    }
}

impl Rig {
    async fn deliver(&self, body: Value, scopes: Option<&str>) -> reqwest::Response {
        let mut r = self
            .http
            .post(format!("{}/v1/secrets/deliver", self.base))
            .bearer_auth(&self.token)
            .header("x-secretary-caller", "mcp:grok-bot")
            .header("x-secretary-caller-id", "tok_77")
            .json(&body);
        if let Some(s) = scopes {
            r = r.header("x-secretary-caller-scopes", s);
        }
        r.send().await.unwrap()
    }
}

fn public() -> [u8; 32] {
    Ed25519KeyPair::from_seed_unchecked(&SEED)
        .unwrap()
        .public_key()
        .as_ref()
        .try_into()
        .unwrap()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[tokio::test]
async fn the_assertion_verifies_and_equals_what_is_forwarded() {
    let r = rig(Some((&SEED, 0o600))).await;
    let args = json!({"name": "K", "target": "t1", "project": "p", "environment": "prod", "path": "/vpn",
        "caller": {"kind": "app", "capabilities": ["secrets"]}, "assertion": {"forged": true}});
    // The session holds `secrets`, so the capability is signed; the args cannot add or remove it.
    assert_eq!(
        r.deliver(args.clone(), Some("read,secrets")).await.status(),
        200
    );
    // The session does not: capabilities [], whatever the body says.
    assert_eq!(
        r.deliver(args, Some("read,chat,write,computer"))
            .await
            .status(),
        200
    );
    let seen = r.mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (body, caps) in seen.iter().zip([vec!["secrets"], vec![]]) {
        let a = lucina_assertion::verify(&public(), &body["assertion"], now()).unwrap();
        assert_eq!(
            (a.caller_name.as_str(), a.caller_id.as_str()),
            ("grok-bot", "tok_77")
        );
        assert_eq!(a.capabilities, caps);
        assert_eq!(a.name, body["name"].as_str().unwrap());
        assert_eq!(a.target, body["target"].as_str().unwrap());
        assert_eq!(a.project.as_deref(), body["project"].as_str());
        assert_eq!(a.environment.as_deref(), body["environment"].as_str());
        assert_eq!(a.path.as_deref(), body["path"].as_str());
        assert_eq!(a.exp - a.iat, 120);
        assert_eq!(body["caller"]["capabilities"], json!(caps));
        assert_eq!(body["caller"]["kind"], "mcp");
    }
    assert_ne!(seen[0]["assertion"]["nonce"], seen[1]["assertion"]["nonce"]);
}

#[tokio::test]
async fn no_usable_key_means_503_and_nothing_is_forwarded() {
    for key in [
        None,
        Some((&SEED[..], 0o644)),
        Some((&SEED[..], 0o640)),
        Some((&SEED[..16], 0o600)),
    ] {
        let r = rig(key).await;
        let resp = r
            .deliver(json!({"name": "K", "target": "t1"}), Some("secrets"))
            .await;
        assert_eq!(resp.status(), 503);
        let text = resp.text().await.unwrap();
        assert!(text.contains("secret delivery is not set up"), "{text}");
        assert!(r.mock.seen.lock().unwrap().is_empty());
    }
}

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
    type Writer = Sink;
    fn make_writer(&'a self) -> Sink {
        self.clone()
    }
}

#[tokio::test]
async fn the_key_never_appears_in_a_reply_or_a_log_line() {
    let sink = Sink::default();
    let sub = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(sink.clone())
        .finish();
    let _g = tracing::subscriber::set_default(sub);
    let mut all = String::new();
    for (key, scopes) in [
        (Some((&SEED[..], 0o600)), "secrets"),
        (Some((&SEED[..], 0o644)), "secrets"),
    ] {
        let r = rig(key).await;
        let resp = r
            .deliver(json!({"name": "K", "target": "t1"}), Some(scopes))
            .await;
        all += &resp.text().await.unwrap();
        let _ = r.dir.path();
    }
    all += &String::from_utf8_lossy(&sink.0.lock().unwrap());
    let b64 = base64::engine::general_purpose::STANDARD.encode(SEED);
    let url = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(SEED);
    let hex: String = SEED.iter().map(|b| format!("{b:02x}")).collect();
    for needle in [b64.as_str(), url.as_str(), hex.as_str(), "5a5a5a5a"] {
        assert!(!all.contains(needle), "{needle} found in: {all}");
    }
}
