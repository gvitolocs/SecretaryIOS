//! The write-through path against a mock Infisical: a change lands over there,
//! a backup that refuses does not lose it, and an import brings it back.
//! Fake values only.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use lucina_secrets_server::config::{from_map, Args, ServerConfig};
use lucina_secrets_server::model::Role;
use lucina_secrets_server::App;
use serde_json::{json, Value};
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BACKUP_ID: &str = "fake-backup-client-id";
const BACKUP_SECRET: &str = "fake-backup-secret-c0ffee";
const BACKUP_TOKEN: &str = "fake.backup.token-AAAA1111";
const VALUE: &str = "hunter2-app-password";
const ROUTE: &str = "/api/v4/secrets/OPEN_METEO_KEY";

/// A vault whose backup is `server`, with one owner identity. Nothing contacts
/// the backup until a write asks it to.
fn vault_backed_by(server: &MockServer) -> Arc<App> {
    let dir = tempfile::tempdir().unwrap().keep();
    let file = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path.display().to_string()
    };
    let mut map = BTreeMap::new();
    map.insert("LUCINA_SECRETS_DATA_DIR".into(), dir.display().to_string());
    map.insert("LUCINA_SECRETS_AUTO_INIT".into(), "1".into());
    map.insert("LUCINA_SECRETS_BACKUP_URL".into(), server.uri());
    map.insert(
        "LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE".into(),
        file("backup_id", BACKUP_ID),
    );
    map.insert(
        "LUCINA_SECRETS_BACKUP_CLIENT_SECRET_FILE".into(),
        file("backup_secret", BACKUP_SECRET),
    );
    // The loop is not started here, so a job waits until the test flushes it.
    map.insert("LUCINA_SECRETS_SYNC_POLL_SECS".into(), "3600".into());
    let get = from_map(&map);
    let cfg = ServerConfig::load_with(&Args::default(), &get).unwrap();
    let app = App::start(cfg).unwrap();
    app.vault
        .seed_identity("owner", "client-owner", "owner-secret-c0ffee", Role::Owner)
        .unwrap();
    app
}

async fn answer(server: &MockServer, verb: &str, at: &str, status: u16, body: Value) {
    Mock::given(method(verb))
        .and(path(at))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(server)
        .await;
}

/// The login every backup call needs first.
async fn mount_login(server: &MockServer) {
    answer(
        server,
        "POST",
        "/api/v1/auth/universal-auth/login",
        200,
        json!({"accessToken": BACKUP_TOKEN, "expiresIn": 1200, "tokenType": "Bearer"}),
    )
    .await;
}

/// A backup with nothing in it yet, so the first project is created there.
async fn mount_empty_backup(server: &MockServer) {
    answer(
        server,
        "GET",
        "/api/v1/workspace",
        200,
        json!({"workspaces": []}),
    )
    .await;
    answer(
        server,
        "POST",
        "/api/v2/workspace",
        201,
        json!({"project": {"id": "bk-1", "name": "Lucina", "slug": "lucina"}}),
    )
    .await;
    answer(
        server,
        "POST",
        "/api/v1/workspace/bk-1/environments",
        200,
        json!({"environment": {"slug": "qa"}}),
    )
    .await;
}

fn owner(app: &Arc<App>) -> String {
    let identity = app
        .vault
        .check_login("client-owner", "owner-secret-c0ffee")
        .expect("the owner is seeded");
    app.vault.issue_token(&identity.id, 600, 3600).unwrap()
}

async fn call(
    app: &Arc<App>,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let payload = match body {
        Some(v) => Body::from(v.to_string()),
        None => Body::empty(),
    };
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(payload)
        .unwrap();
    let response = app.router().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 65_536).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// One project and one secret in it, written through the API.
async fn write_a_secret(app: &Arc<App>, token: &str) -> (StatusCode, Value) {
    call(
        app,
        Method::POST,
        "/api/v2/workspace",
        token,
        Some(json!({"workspaceName": "Lucina"})),
    )
    .await;
    call(
        app,
        Method::POST,
        &format!("{ROUTE}?projectId=lucina&environment=prod&secretPath=/lucina"),
        token,
        Some(json!({
            "projectId": "lucina",
            "environment": "prod",
            "secretPath": "/lucina",
            "secretValue": VALUE,
        })),
    )
    .await
}

#[tokio::test]
async fn a_write_lands_here_and_on_the_backup() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    mount_empty_backup(&server).await;
    // the secret is not over there yet, so the write is a create
    answer(
        &server,
        "GET",
        ROUTE,
        404,
        json!({"message": "no such secret"}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(ROUTE))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(json!({"secret": {"secretKey": "OPEN_METEO_KEY"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let app = vault_backed_by(&server);
    let token = owner(&app);
    let (status, body) = write_a_secret(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretValue"], json!(VALUE));
    // the project learned the id it has over there
    assert_eq!(
        app.vault.projects()[0].backup_project_id.as_deref(),
        Some("bk-1")
    );
    // and nothing is waiting
    assert_eq!(app.vault.pending_count(), 0);
    let (status, sync) = call(&app, Method::GET, "/api/v1/lucina/sync", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sync["pendingCount"], json!(0), "{sync}");
    assert_eq!(sync["primary"], json!("lucinasecrets"));
    assert!(sync["lastSyncedAt"].is_string(), "a write landed: {sync}");
    assert!(sync["lastError"].is_null(), "{sync}");
    let text = sync.to_string();
    for secret in [BACKUP_SECRET, BACKUP_ID, VALUE, BACKUP_TOKEN] {
        assert!(!text.contains(secret), "the sync status leaked {secret}");
    }
    server.verify().await;
}

#[tokio::test]
async fn a_backup_that_refuses_does_not_lose_the_change() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    mount_empty_backup(&server).await;
    answer(
        &server,
        "GET",
        ROUTE,
        404,
        json!({"message": "no such secret"}),
    )
    .await;
    // The first attempt is answered with a server error; the retry the queue
    // makes afterwards succeeds. A refusal is exactly what the queue is for.
    Mock::given(method("POST"))
        .and(path(ROUTE))
        .respond_with(
            ResponseTemplate::new(503).set_body_json(json!({"message": "upstream is down"})),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    answer(
        &server,
        "POST",
        ROUTE,
        201,
        json!({"secret": {"secretKey": "OPEN_METEO_KEY"}}),
    )
    .await;
    let app = vault_backed_by(&server);
    let token = owner(&app);
    // the caller is answered out of this vault, whatever the backup did
    let (status, body) = write_a_secret(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretValue"], json!(VALUE));
    assert_eq!(app.vault.pending_count(), 1, "the write is waiting");
    let (_, last_error, waiting) = app.vault.queue_summary();
    assert_eq!(waiting, 1);
    let error = last_error.unwrap_or_default();
    assert!(error.contains("503"), "{error}");
    assert!(!error.contains(VALUE), "the note must not carry the value");
    // the job is on disk, sealed, and says nothing in the clear
    let raw = std::fs::read(app.vault.dir().join("replication-queue.enc")).unwrap();
    assert!(raw.starts_with(b"LSV1"));
    assert!(
        !raw.windows(VALUE.len()).any(|w| w == VALUE.as_bytes()),
        "the waiting job leaked its value"
    );
    // a flush sends what is waiting, now
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/lucina/sync/flush",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pendingCount"], json!(0), "{body}");
    assert_eq!(app.vault.pending_count(), 0);
    let (_, sync) = call(&app, Method::GET, "/api/v1/lucina/sync", &token, None).await;
    assert!(sync["lastSyncedAt"].is_string(), "{sync}");
    assert!(sync["lastError"].is_null(), "{sync}");
    // and the secret is still ours to read
    let (status, body) = call(
        &app,
        Method::GET,
        &format!(
            "{ROUTE}?projectId=lucina&environment=prod&secretPath=/lucina&viewSecretValue=true"
        ),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretValue"], json!(VALUE));
}

#[tokio::test]
async fn a_rename_and_a_delete_are_replayed() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    mount_empty_backup(&server).await;
    answer(&server, "GET", ROUTE, 404, json!({"message": "gone"})).await;
    answer(&server, "POST", ROUTE, 201, json!({"secret": {}})).await;
    // under its new name the row is renamed there too, then deleted there too
    Mock::given(method("PATCH"))
        .and(path(ROUTE))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secret": {}})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v4/secrets/WEATHER_TOKEN"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secret": {}})))
        .expect(1)
        .mount(&server)
        .await;
    let app = vault_backed_by(&server);
    let token = owner(&app);
    write_a_secret(&app, &token).await;
    let (status, body) = call(
        &app,
        Method::PATCH,
        &format!("{ROUTE}?projectId=lucina&environment=prod&secretPath=/lucina"),
        &token,
        Some(json!({"newSecretName": "WEATHER_TOKEN", "secretValue": "second-value-pass"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretKey"], json!("WEATHER_TOKEN"));
    assert_eq!(app.vault.pending_count(), 0, "the rename travelled");
    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/v4/secrets/WEATHER_TOKEN?projectId=lucina&environment=prod&secretPath=/lucina",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(app.vault.secret_count(), 0);
    assert_eq!(app.vault.pending_count(), 0);
    server.verify().await;
}

#[tokio::test]
async fn an_import_brings_the_backup_into_this_vault() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    answer(
        &server,
        "GET",
        "/api/v1/workspace",
        200,
        json!({"workspaces": [{
            "id": "bk-77",
            "name": "Secretary",
            "slug": "secretary",
            "environments": [{"slug": "prod", "name": "Prod"}, {"slug": "dev", "name": "Dev"}],
        }]}),
    )
    .await;
    // one listing answers for both environments
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secrets": [
            {
                "secretKey": "IOS_BUILD_PASS",
                "secretValue": "example-vault-pass",
                "secretPath": "/build",
                "secretComment": "the keychain",
            },
            {
                "secretKey": "APP_STORE_CONNECT",
                "secretValue": "another-value-pass",
                "secretPath": "/build",
            }
        ]})))
        .mount(&server)
        .await;
    let app = vault_backed_by(&server);
    let token = owner(&app);
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/lucina/sync/import",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(true));
    assert_eq!(body["imported"]["projects"], json!(1), "{body}");
    // the one listing answers for both environments the project has, so each
    // of the two secrets arrives twice: once per environment
    assert_eq!(body["imported"]["secrets"], json!(4), "{body}");
    assert_eq!(app.vault.project_count(), 1);
    assert_eq!(app.vault.secret_count(), 4, "both environments were listed");
    // it reads back through the API, opened with this vault's own key
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/v4/secrets/IOS_BUILD_PASS?projectId=secretary&environment=prod&secretPath=/build&viewSecretValue=true",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["secret"]["secretValue"], json!("example-vault-pass"));
    assert_eq!(body["secret"]["secretComment"], json!("the keychain"));
    // the second import changes nothing: what it finds is what is already here
    let (status, again) = call(
        &app,
        Method::POST,
        "/api/v1/lucina/sync/import",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["imported"]["secrets"], json!(0), "{again}");
    assert_eq!(again["imported"]["updated"], json!(0), "{again}");
    // and both environments the backup listed came with the project
    assert_eq!(
        app.vault
            .project("secretary")
            .unwrap()
            .environments
            .iter()
            .map(|e| e.slug.as_str())
            .collect::<Vec<_>>(),
        vec!["prod", "dev"]
    );
}

#[tokio::test]
async fn a_backup_that_answers_nothing_still_leaves_us_serving_reads() {
    let server = MockServer::start().await;
    // nothing is mounted: every call is a 404, which is a refusal worth parking
    // rather than something to retry against forever
    let app = vault_backed_by(&server);
    let token = owner(&app);
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v2/workspace",
        &token,
        Some(json!({"workspaceName": "Lucina"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(app.vault.project_count(), 1);
    assert_eq!(app.vault.pending_count(), 1);
    let (_, error, _) = app.vault.queue_summary();
    assert!(
        error.unwrap_or_default().contains("404"),
        "the note names the refusal"
    );
    // reading works regardless of the backup
    let (status, body) = call(&app, Method::GET, "/api/v1/workspace", &token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["workspaces"].as_array().unwrap().len(), 1);
}
