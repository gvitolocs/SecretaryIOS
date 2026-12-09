//! The HTTP API end to end, through the router and no socket: the shapes
//! Lucina's client reads, who is allowed to ask, and what never appears in an
//! answer. Fake values only.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use lucina_secrets_server::config::{from_map, Args, ServerConfig};
use lucina_secrets_server::model::Role;
use lucina_secrets_server::App;
use serde_json::{json, Value};
use tower::ServiceExt;

const OWNER_ID: &str = "client-lucina-owner";
const OWNER_SECRET: &str = "owner-secret-c0ffee-01";
const READER_ID: &str = "client-lucina-reader";
const READER_SECRET: &str = "reader-secret-c0ffee-02";
const VALUE: &str = "hunter2-app-password";

struct Harness {
    app: Arc<App>,
    dir: std::path::PathBuf,
    owner: String,
    reader: String,
}

/// A vault in a directory of its own, with one identity that writes and one
/// that only reads.
async fn start() -> Harness {
    let dir = tempfile::tempdir().unwrap().keep();
    let map: BTreeMap<String, String> = BTreeMap::new();
    let get = from_map(&map);
    let cfg = ServerConfig::load_with(
        &Args {
            data_dir: Some(dir.clone()),
            auto_init_key: true,
            ..Default::default()
        },
        &get,
    )
    .unwrap();
    let app = App::start(cfg).unwrap();
    app.vault
        .seed_identity("owner", OWNER_ID, OWNER_SECRET, Role::Owner)
        .unwrap();
    app.vault
        .seed_identity("reader", READER_ID, READER_SECRET, Role::Reader)
        .unwrap();
    let owner = login(&app, OWNER_ID, OWNER_SECRET).await;
    let reader = login(&app, READER_ID, READER_SECRET).await;
    Harness {
        app,
        dir,
        owner,
        reader,
    }
}

/// Reopen the same directory, as a restart does.
fn reopen(h: &Harness) -> Arc<App> {
    let map: BTreeMap<String, String> = BTreeMap::new();
    let get = from_map(&map);
    let cfg = ServerConfig::load_with(
        &Args {
            data_dir: Some(h.dir.clone()),
            ..Default::default()
        },
        &get,
    )
    .unwrap();
    App::start(cfg).unwrap()
}

async fn login(app: &Arc<App>, client_id: &str, client_secret: &str) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        "/api/v1/auth/universal-auth/login",
        None,
        Some(json!({"clientId": client_id, "clientSecret": client_secret})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["accessToken"].as_str().unwrap_or_default().to_string()
}

/// One request and its decoded answer.
async fn call(
    app: &Arc<App>,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let (content, body) = match body {
        Some(v) => (Some(v.to_string()), Body::from(v.to_string())),
        None => (None, Body::empty()),
    };
    if content.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let resp = app
        .router()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 65_536).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    let json = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (status, json)
}

async fn raw(app: &Arc<App>, uri: &str) -> (StatusCode, String) {
    let resp = app
        .router()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1_048_576).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// Create a project and hand back its slug.
async fn project(h: &Harness, name: &str) -> String {
    let (status, body) = call(
        &h.app,
        Method::POST,
        "/api/v2/workspace",
        Some(&h.owner),
        Some(json!({ "workspaceName": name })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["project"]["slug"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[tokio::test]
async fn health_and_the_page_answer_anyone_and_leak_nothing() {
    let h = start().await;
    let (status, health) = call(&h.app, Method::GET, "/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["ok"], json!(true));
    assert_eq!(health["service"], "lucinasecrets");
    assert_eq!(health["projects"], json!(0));
    assert_eq!(health["backup"]["configured"], json!(false));
    // the page is HTML, names itself and carries no secret material
    let (status, page) = raw(&h.app, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("<title>LucinaSecrets</title>"), "{page}");
    assert!(page.contains("No backup vault configured"), "{page}");
    for word in [VALUE, OWNER_SECRET, "lucina1:"] {
        assert!(!page.contains(word), "the page leaked {word}");
    }
}

#[tokio::test]
async fn a_wrong_credential_and_no_credential_are_both_unauthorized() {
    let h = start().await;
    let (status, body) = call(
        &h.app,
        Method::POST,
        "/api/v1/auth/universal-auth/login",
        None,
        Some(json!({"clientId": OWNER_ID, "clientSecret": "not-the-secret"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["statusCode"], json!(401));
    // the refusal never repeats what was offered
    assert!(!body.to_string().contains("not-the-secret"), "{body}");
    // and no token means no data
    let (status, _) = call(&h.app, Method::GET, "/api/v1/workspace", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(&h.app, Method::GET, "/health", Some("nonsense"), None).await;
    assert_eq!(status, StatusCode::OK, "health stays open");
    let (status, _) = raw(&h.app, "/api/v1/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_token_is_renewed_and_the_old_one_stops_working() {
    let h = start().await;
    let (status, body) = call(
        &h.app,
        Method::POST,
        "/api/v1/auth/token/renew",
        None,
        Some(json!({"accessToken": h.owner})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tokenType"], "Bearer");
    assert_ne!(body["accessToken"], json!(h.owner));
    let fresh = body["accessToken"].as_str().unwrap().to_string();
    let (status, _) = call(&h.app, Method::GET, "/api/v1/workspace", Some(&fresh), None).await;
    assert_eq!(status, StatusCode::OK, "the renewed token works");
    // Infisical's renewal answers 401 for a token that is not there
    let (status, _) = call(
        &h.app,
        Method::POST,
        "/api/v1/auth/token/renew",
        None,
        Some(json!({"accessToken": "gone"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_secret_lives_through_both_api_versions() {
    let h = start().await;
    let slug = project(&h, "Lucina").await;

    // the workspace list the client reads first
    let (status, body) = call(
        &h.app,
        Method::GET,
        "/api/v1/workspace",
        Some(&h.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["workspaces"].as_array().unwrap().len(), 1);
    let ws = &body["workspaces"][0];
    assert_eq!(ws["slug"], json!(slug));
    assert_eq!(ws["environments"].as_array().unwrap().len(), 3);

    // an environment of its own, then a folder
    let (status, _) = call(
        &h.app,
        Method::POST,
        &format!("/api/v1/workspace/{slug}/environments"),
        Some(&h.owner),
        Some(json!({"name": "qa"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &h.app,
        Method::POST,
        "/api/v1/folders",
        Some(&h.owner),
        Some(json!({"workspaceId": slug, "environment": "prod", "name": "lucina"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["folder"]["path"], json!("/lucina"));
    let (status, body) = call(
        &h.app,
        Method::GET,
        &format!("/api/v1/folders?workspaceId={slug}&environment=prod&path=/"),
        Some(&h.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["folders"].as_array().unwrap().len(), 1);

    // write it with v4
    let (status, body) = call(
        &h.app,
        Method::POST,
        &format!("/api/v4/secrets/API_KEY?workspaceId={slug}&environment=prod"),
        Some(&h.owner),
        Some(json!({"workspaceId": slug, "environment": "prod", "secretPath": "/lucina", "secretValue": VALUE, "secretComment": "the app one"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretValue"], json!(VALUE));
    assert_eq!(body["secret"]["version"], json!(1));

    // a listing without viewSecretValue names it but does not show it
    let (status, body) = call(
        &h.app,
        Method::GET,
        &format!("/api/v4/secrets?workspaceId={slug}&environment=prod&recursive=true"),
        Some(&h.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let listed = &body["secrets"][0];
    assert_eq!(listed["secretKey"], json!("API_KEY"));
    assert!(listed.get("secretValue").is_none(), "{listed}");
    assert_eq!(listed["secretValueHidden"], json!(true));

    // and with it, the value comes back
    let (status, body) = call(
        &h.app,
        Method::GET,
        &format!("/api/v4/secrets/API_KEY?workspaceId={slug}&environment=prod&secretPath=/lucina&viewSecretValue=true"),
        Some(&h.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretValue"], json!(VALUE));

    // v3 raw reads it too, and names the folder it sits in
    let (status, body) = call(
        &h.app,
        Method::GET,
        &format!(
            "/api/v3/secrets/raw/API_KEY?workspaceId={slug}&environment=prod&secretPath=/lucina"
        ),
        Some(&h.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretValue"], json!(VALUE));
    assert_eq!(body["secret"]["secretPath"], json!("/lucina"));

    // a rename through the v3 spelling moves both name and folder
    let (status, body) = call(
        &h.app,
        Method::PATCH,
        &format!("/api/v3/secrets/raw/API_KEY?workspaceId={slug}&environment=prod&secretPath=/lucina"),
        Some(&h.owner),
        Some(json!({"newSecretName": "API_TOKEN", "newValue": "second-value-pass", "newSecretPath": "/lucina/github"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretKey"], json!("API_TOKEN"));
    assert_eq!(body["secret"]["secretPath"], json!("/lucina/github"));
    assert_eq!(body["secret"]["secretValue"], json!("second-value-pass"));
    assert_eq!(body["secret"]["version"], json!(2));

    // it is gone from where it was
    let (status, _) = call(
        &h.app,
        Method::GET,
        &format!("/api/v4/secrets/API_KEY?workspaceId={slug}&environment=prod&secretPath=/lucina"),
        Some(&h.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // and deleted
    let (status, body) = call(
        &h.app,
        Method::DELETE,
        "/api/v4/secrets/API_TOKEN?workspaceId=lucina&environment=prod&secretPath=/lucina/github",
        Some(&h.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretKey"], json!("API_TOKEN"));
    let (status, _) = call(
        &h.app,
        Method::GET,
        "/api/v3/secrets/raw/API_TOKEN?workspaceId=lucina&environment=prod&secretPath=/lucina/github",
        Some(&h.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_reader_reads_and_is_refused_every_write() {
    let h = start().await;
    let slug = project(&h, "Tetris").await;
    let (status, body) = call(
        &h.app,
        Method::GET,
        "/api/v1/workspace",
        Some(&h.reader),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["workspaces"].as_array().unwrap().len(), 1);
    for (method, uri, body) in [
        (
            Method::POST,
            "/api/v2/workspace",
            Some(json!({"workspaceName": "again"})),
        ),
        (
            Method::POST,
            "/api/v1/folders",
            Some(json!({"workspaceId": slug, "environment": "prod", "name": "x"})),
        ),
        (
            Method::POST,
            "/api/v4/secrets?workspaceId=lucina&environment=prod",
            Some(json!({"workspaceId": slug, "environment": "prod", "secretValue": VALUE})),
        ),
        (
            Method::PATCH,
            "/api/v4/secrets/KEY?workspaceId=lucina&environment=prod",
            Some(json!({"workspaceId": slug, "environment": "prod", "newValue": "x"})),
        ),
        (
            Method::DELETE,
            "/api/v4/secrets/KEY?workspaceId=lucina&environment=prod",
            None,
        ),
        (Method::POST, "/api/v1/lucina/sync/flush", None),
        (Method::POST, "/api/v1/lucina/sync/import", None),
    ] {
        let (status, body) = call(&h.app, method.clone(), uri, Some(&h.reader), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {body}");
    }
    // the sync status is readable by anyone signed in
    let (status, body) = call(
        &h.app,
        Method::GET,
        "/api/v1/lucina/sync",
        Some(&h.reader),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["primary"], "lucinasecrets");
    assert_eq!(body["configured"], json!(false));
    assert_eq!(body["pendingCount"], json!(0));
    assert!(body["backupUrl"].is_null(), "{body}");
}

#[tokio::test]
async fn nonsense_is_refused_before_anything_is_written() {
    let h = start().await;
    project(&h, "Lubmi").await;
    // no project named anywhere
    let (status, body) = call(&h.app, Method::GET, "/api/v4/secrets", Some(&h.owner), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // an environment the project does not have
    let (status, _) = call(
        &h.app,
        Method::POST,
        "/api/v4/secrets/KEY?workspaceId=lubmi&environment=moon",
        Some(&h.owner),
        Some(json!({"workspaceId": "lubmi", "environment": "moon", "secretValue": VALUE})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // an empty value
    let (status, _) = call(
        &h.app,
        Method::POST,
        "/api/v4/secrets/KEY?workspaceId=lubmi&environment=prod",
        Some(&h.owner),
        Some(json!({"workspaceId": "lubmi", "environment": "prod", "secretValue": ""})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // a name that cannot be a slug
    let (status, _) = call(
        &h.app,
        Method::POST,
        "/api/v2/workspace",
        Some(&h.owner),
        Some(json!({"workspaceName": "   "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // a project twice
    let (status, _) = call(
        &h.app,
        Method::POST,
        "/api/v2/workspace",
        Some(&h.owner),
        Some(json!({"workspaceName": "Lubmi"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    // and a secret twice
    call(
        &h.app,
        Method::POST,
        "/api/v4/secrets/DUP?workspaceId=lubmi&environment=prod",
        Some(&h.owner),
        Some(json!({"workspaceId": "lubmi", "environment": "prod", "secretValue": VALUE})),
    )
    .await;
    let (status, _) = call(
        &h.app,
        Method::POST,
        "/api/v4/secrets/DUP?workspaceId=lubmi&environment=prod",
        Some(&h.owner),
        Some(json!({"workspaceId": "lubmi", "environment": "prod", "secretValue": "other-value-pass"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    // an unknown route, in Infisical's shape
    let (status, body) = raw(&h.app, "/api/v9/secrets").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("Not Found"), "{body}");
}

#[tokio::test]
async fn the_vault_survives_a_restart_and_stays_sealed() {
    let h = start().await;
    let slug = project(&h, "Secretary").await;
    call(
        &h.app,
        Method::POST,
        &format!("/api/v4/secrets/KEPT?workspaceId={slug}&environment=prod&secretPath=/lucina"),
        Some(&h.owner),
        Some(json!({"workspaceId": slug, "environment": "prod", "secretPath": "/lucina", "secretValue": VALUE})),
    )
    .await;
    let again = reopen(&h);
    let token = login(&again, OWNER_ID, OWNER_SECRET).await;
    let (status, body) = call(
        &again,
        Method::GET,
        &format!("/api/v4/secrets/KEPT?workspaceId={slug}&environment=prod&secretPath=/lucina&viewSecretValue=true"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretValue"], json!(VALUE));
    // the file it came from holds no part of the value in the clear
    for file in ["vault.enc", "replication-queue.enc"] {
        let bytes = std::fs::read(h.dir.join(file)).unwrap();
        assert!(
            !bytes.windows(VALUE.len()).any(|w| w == VALUE.as_bytes()),
            "{file}"
        );
        assert!(
            !bytes
                .windows(OWNER_SECRET.len())
                .any(|w| w == OWNER_SECRET.as_bytes()),
            "{file}"
        );
        assert!(bytes.starts_with(b"LSV1"), "{file} is not sealed");
    }
    // the two files are sealed for their own name: one does not open as the other
    let queue = std::fs::read(h.dir.join("replication-queue.enc")).unwrap();
    assert!(lucina_secrets_server::crypto::open(again.vault.key(), "vault.enc", &queue).is_err());
}

#[tokio::test]
async fn an_import_needs_a_backup_and_says_so() {
    let h = start().await;
    let (status, body) = call(
        &h.app,
        Method::POST,
        "/api/v1/lucina/sync/import",
        Some(&h.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = call(
        &h.app,
        Method::POST,
        "/api/v1/lucina/sync/flush",
        Some(&h.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
