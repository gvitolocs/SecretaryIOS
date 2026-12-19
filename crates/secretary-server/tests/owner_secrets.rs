//! "Add secret" (`/v1/secrets*`): only the owner's devices reach it, each
//! request carries a fresh signed grant that names exactly what the owner
//! confirmed, and the value never appears in the server's logs or in a grant.

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use secretary_server::config::Config;
use secretary_server::devices::DeviceStore;
use secretary_server::service::ServiceToken;
use secretary_server::{app, serve_on, AppState};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const VALUE: &str = "sk-proj-OwnerTypedValue0123456789abcdefXYZ";
const SVC: &str = "svc_0123456789abcdef0123456789abcdef0123";

/// Everything the server logs, for the whole test binary.
fn logs() -> &'static Arc<Mutex<Vec<u8>>> {
    static L: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    L.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let w = buf.clone();
        let make = move || LogWriter(w.clone());
        let _ = tracing_subscriber::fmt()
            .with_env_filter("trace")
            .with_writer(make)
            .with_ansi(false)
            .try_init();
        buf
    })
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
struct Mock {
    /// (path, body) of each request Lucina got.
    seen: Mutex<Vec<(String, Value)>>,
    /// The answer `POST /api/secretary/secrets/run` gives (status, body).
    run: Mutex<Option<(u16, Value)>>,
}

async fn lucina(State(m): State<Arc<Mock>>, _method: Method, uri: Uri, body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    m.seen
        .lock()
        .unwrap()
        .push((uri.path().to_owned(), v.clone()));
    if uri.path() == "/api/secretary/secrets/grant" {
        let act = payload(v["grant"].as_str().unwrap())["act"].clone();
        return Json(json!({"ok": true, "data": {"act": act, "fingerprint": "abcd1234"}}))
            .into_response();
    }
    if uri.path() == "/api/secretary/secrets/run" {
        if let Some((status, reply)) = m.run.lock().unwrap().clone() {
            return (StatusCode::from_u16(status).unwrap(), Json(reply)).into_response();
        }
    }
    if uri.path() == "/api/secretary/secrets/tile" {
        return Json(json!({"ok": true, "data": {"request": v["request"], "fields": []}}))
            .into_response();
    }
    if uri.path().starts_with("/api/secretary/secrets/requests/")
        && uri.path().ends_with("/activate")
    {
        return Json(json!({"ok": true, "data": {"status": "active"}})).into_response();
    }
    Json(json!({"ok": false, "error": "not_found"})).into_response()
}

fn payload(grant: &str) -> Value {
    let p64 = grant
        .strip_prefix("g1.")
        .unwrap()
        .split('.')
        .next()
        .unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p64).unwrap()).unwrap()
}

struct H {
    base: String,
    token: String,
    device_id: String,
    mock: Arc<Mock>,
    http: reqwest::Client,
    dir: tempfile::TempDir,
}

async fn start() -> H {
    start_with(|_| {}).await
}

async fn start_with(tweak: impl FnOnce(&mut Config)) -> H {
    logs();
    let mock = Arc::new(Mock::default());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let lucina_url = format!("http://{}", l.local_addr().unwrap());
    let router = Router::new().fallback(lucina).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(lucina_url, Some("lucina-secret".into()));
    cfg.data_dir = dir.path().join("state");
    cfg.service_token = Some(ServiceToken::from_secret(SVC).unwrap());
    tweak(&mut cfg);
    let (device, token) = DeviceStore::new(&cfg.data_dir)
        .issue("Giuseppe iPhone")
        .unwrap();
    let device_id = device.id.clone();
    let state = AppState::new(&cfg).unwrap();
    let s = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", s.local_addr().unwrap());
    tokio::spawn(async move {
        serve_on(s, app(state), std::future::pending())
            .await
            .unwrap()
    });
    H {
        base,
        token,
        device_id,
        mock,
        http: reqwest::Client::new(),
        dir,
    }
}

impl H {
    fn url(&self, p: &str) -> String {
        format!("{}{p}", self.base)
    }

    async fn post(&self, auth: Option<&str>, path: &str, body: Value) -> (u16, Value) {
        let mut r = self.http.post(self.url(path)).json(&body);
        if let Some(a) = auth {
            r = r.bearer_auth(a);
        }
        let resp = r.send().await.unwrap();
        (
            resp.status().as_u16(),
            resp.json().await.unwrap_or(Value::Null),
        )
    }

    async fn get(&self, auth: Option<&str>, path: &str) -> (u16, Value) {
        let mut r = self.http.get(self.url(path));
        if let Some(a) = auth {
            r = r.bearer_auth(a);
        }
        let resp = r.send().await.unwrap();
        (
            resp.status().as_u16(),
            resp.json().await.unwrap_or(Value::Null),
        )
    }

    fn grants(&self) -> Vec<Value> {
        self.mock
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == "/api/secretary/secrets/grant")
            .map(|(_, b)| b.clone())
            .collect()
    }

    /// The bodies of each `POST /api/secretary/secrets/tile` the server forwarded.
    fn tiles(&self) -> Vec<Value> {
        self.mock
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == "/api/secretary/secrets/tile")
            .map(|(_, b)| b.clone())
            .collect()
    }

    async fn public_key(&self) -> Vec<u8> {
        let (s, v) = self.get(Some(&self.token), "/v1/secrets/status").await;
        assert_eq!(s, 200, "{v}");
        STANDARD.decode(v["grantKey"].as_str().unwrap()).unwrap()
    }
}

fn put_body() -> Value {
    json!({"name": "POKO_API_KEY", "value": VALUE, "project": "proj-poko", "environment": "prod",
           "path": "Pokobot/", "createFolder": true, "confirmed": true})
}

fn verify(pk: &[u8], grant: &str) {
    let rest = grant.strip_prefix("g1.").unwrap();
    let (p64, s64) = rest.split_once('.').unwrap();
    let mut signed = b"infisical-broker-grant-v1\n".to_vec();
    signed.extend_from_slice(&URL_SAFE_NO_PAD.decode(p64).unwrap());
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, pk)
        .verify(&signed, &URL_SAFE_NO_PAD.decode(s64).unwrap())
        .expect("grant signature verifies");
}

#[tokio::test]
async fn only_the_owners_devices_get_in() {
    let h = start().await;
    for (auth, path) in [
        (None, "/v1/secrets"),
        (Some(SVC), "/v1/secrets"),
        (Some("dev_unknown-token-0000000000000000"), "/v1/secrets"),
    ] {
        let (s, _) = h.post(auth, path, put_body()).await;
        assert_eq!(s, 401, "{auth:?}");
    }
    let (s, _) = h
        .post(
            Some(SVC),
            "/v1/secrets/projects",
            json!({"name": "X", "confirmed": true}),
        )
        .await;
    assert_eq!(s, 401);
    let (s, _) = h.get(Some(SVC), "/v1/secrets/catalog").await;
    assert_eq!(s, 401);
    let (s, _) = h
        .get(None, "/v1/secrets/names?project=p&environment=prod")
        .await;
    assert_eq!(s, 401);
    // A browser session needs the CSRF header to write.
    let resp = h
        .http
        .post(h.url("/v1/session"))
        .json(&json!({"token": h.token}))
        .send()
        .await
        .unwrap();
    let cookie = resp.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let r = h
        .http
        .post(h.url("/v1/secrets"))
        .header("cookie", &cookie)
        .json(&put_body())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
    let r = h
        .http
        .post(h.url("/v1/secrets"))
        .header("cookie", &cookie)
        .header("x-secretary-csrf", "1")
        .json(&put_body())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(
        h.grants().len(),
        1,
        "only the device request reached Lucina"
    );
}

#[tokio::test]
async fn a_put_carries_a_signed_single_use_grant_for_exactly_that_secret() {
    let h = start().await;
    let pk = h.public_key().await;
    let (s, v) = h.post(Some(&h.token), "/v1/secrets", put_body()).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["fingerprint"], "abcd1234");
    let (s, _) = h.post(Some(&h.token), "/v1/secrets", put_body()).await;
    assert_eq!(s, 200);
    let sent = h.grants();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[0]["value"], VALUE,
        "the value goes to Lucina beside the grant"
    );
    let g = sent[0]["grant"].as_str().unwrap();
    verify(&pk, g);
    let p = payload(g);
    assert_eq!(p["act"], "put_secret");
    assert_eq!(p["aud"], "infisical-brokerd");
    assert_eq!(p["project"], "proj-poko");
    assert_eq!(p["environment"], "prod");
    assert_eq!(p["path"], "/Pokobot");
    assert_eq!(p["key"], "POKO_API_KEY");
    assert_eq!(p["overwrite"], false);
    assert_eq!(p["create_folder"], true);
    assert_eq!(p["sub"], format!("device:{}", h.device_id));
    let sha: String = Sha256::digest(VALUE.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(p["value_sha256"], sha);
    assert!(p["exp"].as_u64().unwrap() - p["iat"].as_u64().unwrap() <= 120);
    assert!(!g.contains(VALUE) && !p.to_string().contains(VALUE));
    // A fresh id per request.
    assert_ne!(p["jti"], payload(sent[1]["grant"].as_str().unwrap())["jti"]);

    // Catalog, names and projects get their own grants.
    assert_eq!(h.get(Some(&h.token), "/v1/secrets/catalog").await.0, 200);
    assert_eq!(
        h.get(
            Some(&h.token),
            "/v1/secrets/names?project=proj-poko&environment=prod&path=/Pokobot"
        )
        .await
        .0,
        200
    );
    let (s, _) = h
        .post(
            Some(&h.token),
            "/v1/secrets/projects",
            json!({"name": "Poko Shorts", "confirmed": true}),
        )
        .await;
    assert_eq!(s, 200);
    let sent = h.grants();
    let acts: Vec<Value> = sent[2..]
        .iter()
        .map(|b| payload(b["grant"].as_str().unwrap()))
        .collect();
    assert_eq!(acts[0]["act"], "catalog");
    assert!(acts[0].get("project").is_none());
    assert_eq!(acts[1]["path"], "/Pokobot");
    assert_eq!(acts[2]["act"], "create_project");
    assert_eq!(acts[2]["project_name"], "Poko Shorts");
    for b in &sent[2..] {
        assert!(b.get("value").is_none());
        verify(&pk, b["grant"].as_str().unwrap());
    }

    // The key file is private.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(h.dir.path().join("state/secret-grant.key"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn bad_requests_are_refused_before_anything_is_signed() {
    let h = start().await;
    let cases = [
        json!({"name": "K", "value": VALUE, "project": "p", "environment": "prod"}), // not confirmed
        json!({"name": "has space", "value": VALUE, "project": "p", "environment": "prod", "confirmed": true}),
        json!({"name": "K", "value": VALUE, "project": "p", "environment": "prod", "path": "/a/../b", "confirmed": true}),
        json!({"name": "K", "value": VALUE, "held": "held-12345678", "project": "p", "environment": "prod", "confirmed": true}),
        json!({"name": "K", "value": 12345, "project": "p", "environment": "prod", "confirmed": true}),
        json!({"name": "K", "value": "", "project": "p", "environment": "prod", "confirmed": true}),
        json!({"name": "K", "value": VALUE, "project": "p/x", "environment": "prod", "confirmed": true}),
    ];
    for c in cases {
        let (s, v) = h.post(Some(&h.token), "/v1/secrets", c.clone()).await;
        assert_eq!(s, 400, "{c}");
        assert!(
            !v.to_string().contains(VALUE),
            "errors never echo the value: {v}"
        );
    }
    let (s, _) = h
        .post(
            Some(&h.token),
            "/v1/secrets/projects",
            json!({"name": " padded", "confirmed": true}),
        )
        .await;
    assert_eq!(s, 400);
    assert!(h.grants().is_empty());
    // A held value (masked by Lucina) is named by id instead.
    let (s, _) = h
        .post(Some(&h.token), "/v1/secrets", json!({"name": "K", "held": "held-12345678", "project": "p", "environment": "prod", "confirmed": true}))
        .await;
    assert_eq!(s, 200);
    let b = &h.grants()[0];
    assert_eq!(b["held"], "held-12345678");
    assert_eq!(
        payload(b["grant"].as_str().unwrap())["held"],
        "held-12345678"
    );
    assert!(payload(b["grant"].as_str().unwrap())
        .get("value_sha256")
        .is_none());
}

#[tokio::test]
async fn the_value_never_reaches_the_logs() {
    let h = start().await;
    let (s, _) = h.post(Some(&h.token), "/v1/secrets", put_body()).await;
    assert_eq!(s, 200);
    let _ = h
        .post(
            Some(&h.token),
            "/v1/secrets",
            json!({"name": "bad name", "value": VALUE, "confirmed": true}),
        )
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let text = String::from_utf8_lossy(&logs().lock().unwrap()).into_owned();
    assert!(text.contains("owner grant minted"), "logging is captured");
    assert!(!text.contains(VALUE), "value in the logs");
    assert!(!text.contains("g1."), "grant in the logs");
}

/// A generated test key (never a real one).
fn test_p8() -> String {
    use p256::pkcs8::{EncodePrivateKey, LineEnding};
    p256::ecdsa::SigningKey::from_slice(&[7u8; 32])
        .unwrap()
        .to_pkcs8_pem(LineEnding::LF)
        .unwrap()
        .to_string()
}

fn apns_body(value: &str) -> Value {
    json!({"name": "APNS_AUTH_KEY_ab12cd34ef", "value": value, "project": "proj-lucina",
           "environment": "prod", "confirmed": true})
}

#[tokio::test]
async fn an_apns_key_from_add_secret_turns_push_on() {
    let h = start_with(|cfg| {
        cfg.notify.push.apns =
            secretary_server::notify::apns::ApnsConfig::from_lookup(&|k: &str| {
                (k == "SECRETARY_APNS_TEAM_ID").then(|| "TEAM123456".to_owned())
            })
            .unwrap();
    })
    .await;
    let keys = h.dir.path().join("state/apns");

    // Not a key: refused before anything is signed or forwarded.
    let (s, v) = h
        .post(Some(&h.token), "/v1/secrets", apns_body(VALUE))
        .await;
    assert_eq!(s, 400, "{v}");
    assert_eq!(v["error"]["message"], "value: not an APNs auth key (.p8)");
    assert!(!v.to_string().contains(VALUE));
    assert!(h.grants().is_empty());
    assert!(!keys.join("AuthKey_AB12CD34EF.p8").exists());

    // Pasted with CRLF: installed (canonical, 0600) and forwarded as typed.
    let pasted = test_p8().replace('\n', "\r\n");
    let (s, v) = h
        .post(Some(&h.token), "/v1/secrets", apns_body(&pasted))
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["apnsInstalled"], true);
    assert_eq!(v["fingerprint"], "abcd1234");
    let file = keys.join("AuthKey_AB12CD34EF.p8");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), test_p8());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let sent = h.grants();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["value"], pasted);

    // Push reports APNs on, with no restart.
    let (s, v) = h.get(Some(&h.token), "/v1/notifications/settings").await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["apns"]["enabled"], true);
    assert_eq!(v["apns"]["environment"], "sandbox");

    // A held value never reaches this server: forwarded, nothing installed.
    let (s, v) = h
        .post(
            Some(&h.token),
            "/v1/secrets",
            json!({"name": "APNS_AUTH_KEY_ZZ12CD34EF", "held": "held-12345678",
              "project": "proj-lucina", "environment": "prod", "confirmed": true}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert!(v.get("apnsInstalled").is_none());
    assert!(!keys.join("AuthKey_ZZ12CD34EF.p8").exists());

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let text = String::from_utf8_lossy(&logs().lock().unwrap()).into_owned();
    assert!(text.contains("APNs key installed from Add secret"));
    let body_line = test_p8().lines().nth(1).unwrap().to_owned();
    assert!(!text.contains(&body_line), "key in the logs");
}

#[tokio::test]
async fn an_apns_key_needs_the_team_id() {
    let h = start().await;
    let (s, v) = h
        .post(Some(&h.token), "/v1/secrets", apns_body(&test_p8()))
        .await;
    assert_eq!(s, 400, "{v}");
    assert_eq!(
        v["error"]["message"],
        "this server has no SECRETARY_APNS_TEAM_ID; APNs keys cannot be installed"
    );
    assert!(h.grants().is_empty());
    // Other names are untouched by the hook.
    let (s, _) = h
        .post(
            Some(&h.token),
            "/v1/secrets",
            json!({"name": "MY_APNS_AUTH_KEY_AB12CD34EF", "value": VALUE,
              "project": "p", "environment": "prod", "confirmed": true}),
        )
        .await;
    assert_eq!(s, 200);
}

#[tokio::test]
async fn the_queue_routes_are_device_only_and_a_save_names_its_request() {
    let h = start().await;
    let dismiss = "/v1/secrets/requests/sr-1/dismiss";
    for auth in [None, Some(SVC)] {
        assert_eq!(h.get(auth, "/v1/secrets/requests").await.0, 401, "{auth:?}");
        assert_eq!(h.post(auth, dismiss, json!({})).await.0, 401, "{auth:?}");
    }
    let token = Some(h.token.as_str());
    // A device reaches Lucina through them (the mock answers not_found for anything but a grant).
    h.get(token, "/v1/secrets/requests").await;
    h.post(token, dismiss, json!({})).await;
    let seen: Vec<String> = h
        .mock
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|(p, _)| p.clone())
        .collect();
    assert!(
        seen.contains(&"/api/secretary/secrets/requests".to_owned()),
        "{seen:?}"
    );
    assert!(
        seen.contains(&"/api/secretary/secrets/requests/sr-1/dismiss".to_owned()),
        "{seen:?}"
    );
    // A bad id doesn't reach Lucina.
    let n = seen.len();
    assert_eq!(
        h.post(token, "/v1/secrets/requests/a%20b/dismiss", json!({}))
            .await
            .0,
        400
    );
    assert_eq!(h.mock.seen.lock().unwrap().len(), n);

    let mut body = put_body();
    body["request"] = json!("sr-abc123");
    let (s, v) = h.post(token, "/v1/secrets", body).await;
    assert_eq!(s, 200, "{v}");
    let grants = h.grants();
    let last = grants.last().unwrap();
    assert_eq!(last["request"], "sr-abc123");
    assert_eq!(last["value"], VALUE);
    // The grant itself never names the request or holds the value.
    let p = payload(last["grant"].as_str().unwrap());
    assert!(
        p.get("request").is_none() && p.get("value").is_none(),
        "{p}"
    );
    // A malformed id is not passed on; the save still works (the names close the request).
    let mut body = put_body();
    body["request"] = json!("../evil");
    let (s, v) = h.post(token, "/v1/secrets", body).await;
    assert_eq!(s, 200, "{v}");
    assert!(h.grants().last().unwrap().get("request").is_none());
}

/// Lucina refusing a run because the folder is out of scope is an answer about
/// the secret, not about the server's token: it stays 403 `out_of_scope` and
/// never becomes 502 `lucina_error` ("Lucina rejected the server's credentials").
#[tokio::test]
async fn a_run_out_of_scope_stays_403_out_of_scope() {
    let named = "secret out of scope: secret://pokoin/prod#POKO_TOKEN";
    for (reply, want) in [
        (
            json!({"ok": false, "error": "out_of_scope", "message": named}),
            named,
        ),
        (
            json!({"ok": false, "error": "out_of_scope"}),
            "secret out of scope",
        ),
    ] {
        let h = start().await;
        *h.mock.run.lock().unwrap() = Some((403, reply));
        let (s, v) = h
            .post(
                Some(&h.token),
                "/v1/secrets/run",
                json!({"name": "POKO_TOKEN"}),
            )
            .await;
        assert_eq!(s, 403, "{v}");
        assert_eq!(v["error"]["code"], "out_of_scope", "{v}");
        let message = v["error"]["message"].as_str().unwrap();
        assert!(message.contains("secret out of scope"), "{message}");
        assert!(
            !message.contains("rejected the server's credentials"),
            "{message}"
        );
        assert_eq!(message, want);
    }
}

fn tile_body() -> Value {
    json!({"request": "sr-0123456789ab", "project": "lucinaos", "environment": "prod", "path": "/mail",
    "overwrite": false, "createFolder": true, "confirmed": true,
    "fields": [
        {"name": "LUCINAMAIL_USER", "value": "me@example.com"},
        {"name": "LUCINAMAIL_PASSWORD", "value": VALUE},
    ]})
}

#[tokio::test]
async fn a_tile_mints_one_signed_grant_per_field_and_forwards_the_batch() {
    let h = start().await;
    let pk = h.public_key().await;
    let (s, v) = h
        .post(Some(&h.token), "/v1/secrets/tile", tile_body())
        .await;
    assert_eq!(s, 200, "{v}");
    let forwarded = h.tiles();
    assert_eq!(forwarded.len(), 1, "the batch reaches Lucina once");
    let body = &forwarded[0];
    assert_eq!(body["request"], "sr-0123456789ab");
    assert_eq!(body["createFolder"], true);
    let fields = body["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0]["name"], "LUCINAMAIL_USER");
    assert_eq!(fields[0]["value"], "me@example.com");
    assert_eq!(fields[1]["value"], VALUE);

    for (i, value) in ["me@example.com", VALUE].into_iter().enumerate() {
        let grant = fields[i]["grant"].as_str().unwrap();
        verify(&pk, grant);
        let p = payload(grant);
        assert_eq!(p["act"], "put_secret");
        assert_eq!(p["key"], fields[i]["name"]);
        assert_eq!(p["project"], "lucinaos");
        assert_eq!(p["path"], "/mail");
        let sha: String = Sha256::digest(value.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            p["value_sha256"], sha,
            "each grant signs its own field's value"
        );
    }
    let g0 = payload(fields[0]["grant"].as_str().unwrap());
    let g1 = payload(fields[1]["grant"].as_str().unwrap());
    assert_ne!(g0["jti"], g1["jti"], "a fresh id per field");

    // A held field names its id, not a sha256.
    let h = start().await;
    let (s, v) = h
        .post(
            Some(&h.token),
            "/v1/secrets/tile",
            json!({"request": "sr-0123456789ab", "project": "p", "environment": "prod",
                   "confirmed": true, "fields": [{"name": "A", "held": "held-12345678"}]}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    let fields = h.tiles()[0]["fields"].as_array().unwrap().clone();
    assert_eq!(fields[0]["held"], "held-12345678");
    let p = payload(fields[0]["grant"].as_str().unwrap());
    assert_eq!(p["held"], "held-12345678");
    assert!(p.get("value_sha256").is_none());
}

#[tokio::test]
async fn a_tile_is_refused_before_anything_is_signed() {
    let h = start().await;
    let cases = [
        json!({"request":"sr-0123456789ab","project":"p","environment":"prod","fields":[{"name":"A","value":VALUE}]}),
        json!({"request":"sr-0123456789ab","project":"p","environment":"prod","confirmed":true,"fields":[]}),
        json!({"request":"sr-0123456789ab","project":"p","environment":"prod","confirmed":true}),
        json!({"request":"","project":"p","environment":"prod","confirmed":true,"fields":[{"name":"A","value":VALUE}]}),
        json!({"request":"sr-0123456789ab","project":"p","environment":"prod","confirmed":true,"fields":[{"name":"has space","value":VALUE}]}),
        json!({"request":"sr-0123456789ab","project":"p","environment":"prod","confirmed":true,"fields":[{"name":"A"}]}),
        json!({"request":"sr-0123456789ab","project":"p","environment":"prod","confirmed":true,"fields":[{"name":"A","value":VALUE,"held":"held-12345678"}]}),
        json!({"request":"sr-0123456789ab","project":"p","environment":"prod","confirmed":true,
               "fields": (0..9).map(|i| json!({"name": format!("K{i}"), "value": VALUE})).collect::<Vec<_>>()}),
    ];
    for c in cases {
        let (s, v) = h.post(Some(&h.token), "/v1/secrets/tile", c.clone()).await;
        assert_eq!(s, 400, "{c}");
        assert!(
            !v.to_string().contains(VALUE),
            "errors never echo the value: {v}"
        );
    }
    assert!(h.tiles().is_empty(), "nothing is forwarded");
}

#[tokio::test]
async fn a_queued_card_can_be_brought_to_the_front() {
    let h = start().await;
    let activate = "/v1/secrets/requests/sr-1/activate";
    for auth in [None, Some(SVC)] {
        assert_eq!(h.post(auth, activate, json!({})).await.0, 401, "{auth:?}");
    }
    h.post(Some(h.token.as_str()), activate, json!({})).await;
    let seen: Vec<String> = h
        .mock
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|(p, _)| p.clone())
        .collect();
    assert!(
        seen.contains(&"/api/secretary/secrets/requests/sr-1/activate".to_owned()),
        "{seen:?}"
    );
    // A bad id doesn't reach Lucina.
    let n = seen.len();
    assert_eq!(
        h.post(
            Some(h.token.as_str()),
            "/v1/secrets/requests/a%20b/activate",
            json!({})
        )
        .await
        .0,
        400
    );
    assert_eq!(h.mock.seen.lock().unwrap().len(), n);
}
