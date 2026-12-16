//! The store against a mock Infisical: Universal Auth login, renewal,
//! re-login on 401, reads (v4 and v3), names without values, cache, policy
//! and audit, and the folder each request names — two configured scopes and the
//! owner/JEV grants opened and revoked at runtime (`mod multi_scope`).
//! Fake values only.

use std::time::Duration;

use lucina_secrets::infisical::Credentials;
use lucina_secrets::{redactor, SecretError, SecretRef, SecretStore, SecretsConfig};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CLIENT_ID: &str = "fake-client-id-0001";
const CLIENT_SECRET: &str = "fake-client-secret-c0ffee-0002";
const TOKEN_1: &str = "fake.access.token-one-AAAA1111";
const TOKEN_2: &str = "fake.access.token-two-BBBB2222";
const VALUE: &str = "Wm9vLXRlc3QtdmFsdWUtNDI1Ng";
const TOP_VALUE: &str = "om_topfake-7Q2xKd9Lm4";
const SERVICE_VALUE: &str = "ghs_topfake-3Fb8Nz1Qw6";

fn config(uri: &str, api: &str, ttl: u64, audit: &std::path::Path) -> SecretsConfig {
    SecretsConfig::from_toml(&format!(
        r#"
[infisical]
url = "{uri}"
api = "{api}"

[projects]
lucina = "proj-0001"

[scope]
project = "lucina"
environment = "prod"
path = "/lucina"

[cache]
ttl_secs = {ttl}

[audit]
path = "{}"

[refs]
"weather.api_key" = "secret://lucina/prod/lucina#OPEN_METEO_API_KEY"
"todoist.token" = "secret://lucina/prod/lucina#TODOIST_TOKEN"
"#,
        audit.display()
    ))
    .unwrap()
}

fn creds() -> Credentials {
    Credentials::new(CLIENT_ID.into(), CLIENT_SECRET.into())
}

async fn mount_login(s: &MockServer, token: &str, expires: u64) {
    mount_login_expect(s, token, expires, 0).await;
}

/// `expect` 0 leaves the count unchecked (wiremock reads it as none).
async fn mount_login_expect(s: &MockServer, token: &str, expires: u64, expect: u64) {
    let mut m = Mock::given(method("POST"))
        .and(path("/api/v1/auth/universal-auth/login"))
        .and(body_json(json!({"clientId": CLIENT_ID, "clientSecret": CLIENT_SECRET})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "accessToken": token, "expiresIn": expires, "accessTokenMaxTTL": 7200, "tokenType": "Bearer"
        })));
    if expect > 0 {
        m = m.expect(expect);
    }
    m.mount(s).await;
}

fn secret_body(key: &str, value: &str) -> serde_json::Value {
    json!({"secret": {
        "id": "s1", "_id": "s1", "workspace": "proj-0001", "environment": "prod", "version": 3,
        "type": "shared", "secretKey": key, "secretValue": value, "secretComment": "",
        "createdAt": "2026-10-01T08:00:00.000Z", "updatedAt": "2026-10-20T09:00:00.000Z",
        "secretValueHidden": false, "secretPath": "/lucina"
    }})
}

async fn mount_secret(s: &MockServer, token: &str, key: &str, value: &str, expect: u64) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/secrets/{key}")))
        .and(query_param("projectId", "proj-0001"))
        .and(query_param("environment", "prod"))
        .and(query_param("secretPath", "/lucina"))
        .and(header("authorization", format!("Bearer {token}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(secret_body(key, value)))
        .expect(expect)
        .mount(s)
        .await;
}

fn r(key: &str) -> SecretRef {
    SecretRef::parse(&format!("secret://lucina/prod/lucina#{key}")).unwrap()
}

#[tokio::test]
async fn login_read_cache_and_audit() {
    let s = MockServer::start().await;
    mount_login(&s, TOKEN_1, 3600).await;
    mount_secret(&s, TOKEN_1, "OPEN_METEO_API_KEY", VALUE, 1).await;
    let dir = tempfile::tempdir().unwrap();
    let audit = dir.path().join("audit.jsonl");
    let store =
        SecretStore::with_credentials(config(&s.uri(), "v4", 600, &audit), creds()).unwrap();

    let v = store
        .resolve(&r("OPEN_METEO_API_KEY"), "weather")
        .await
        .unwrap();
    assert_eq!(v.expose_secret(), VALUE);
    assert_eq!(format!("{v:?}"), "SecretValue([redacted])");
    // second resolve: from the cache (the mock expects exactly one GET)
    let again = store
        .resolve_setting("weather.api_key", "weather")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.expose_secret(), VALUE);
    // the redactor learned it
    assert_eq!(
        redactor().redact(&format!("echo {VALUE}")),
        "echo [secret:OPEN_METEO_API_KEY]"
    );
    // the identity and the token are known too
    assert!(!redactor().redact(CLIENT_SECRET).contains(CLIENT_SECRET));
    assert!(!redactor().redact(TOKEN_1).contains(TOKEN_1));

    let entries = store.audit_entries(10, None, None);
    assert_eq!(entries.len(), 2);
    assert!(entries[0].ok && entries[0].cached);
    assert!(entries[1].ok && !entries[1].cached);
    assert_eq!(entries[1].tool, "weather");
    let file = std::fs::read_to_string(&audit).unwrap();
    assert_eq!(file.lines().count(), 2);
    for secret in [VALUE, CLIENT_SECRET, CLIENT_ID, TOKEN_1] {
        assert!(!file.contains(secret));
    }
    // no setting -> None, no call
    assert!(store
        .resolve_setting("github.token", "github")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn ttl_expiry_refetches() {
    let s = MockServer::start().await;
    mount_login(&s, TOKEN_1, 3600).await;
    mount_secret(&s, TOKEN_1, "TODOIST_TOKEN", "todoist-fake-token-abcdef", 2).await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        config(&s.uri(), "v4", 1, &dir.path().join("a.jsonl")),
        creds(),
    )
    .unwrap();
    store.resolve(&r("TODOIST_TOKEN"), "todoist").await.unwrap();
    store.resolve(&r("TODOIST_TOKEN"), "todoist").await.unwrap(); // cached
    tokio::time::sleep(Duration::from_millis(1100)).await;
    store.resolve(&r("TODOIST_TOKEN"), "todoist").await.unwrap(); // expired -> GET
    store.forget_cached();
}

#[tokio::test]
async fn relogin_on_401_and_renewal() {
    let s = MockServer::start().await;
    // the first login hands out a token that is already due for renewal (1 s)
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/universal-auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "accessToken": TOKEN_1, "expiresIn": 1, "accessTokenMaxTTL": 7200, "tokenType": "Bearer"
        })))
        .up_to_n_times(1)
        .mount(&s)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/token/renew"))
        .and(body_json(json!({"accessToken": TOKEN_1})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "accessToken": TOKEN_2, "expiresIn": 3600, "accessTokenMaxTTL": 7200, "tokenType": "Bearer"
        })))
        .expect(1)
        .mount(&s)
        .await;
    mount_secret(&s, TOKEN_1, "TODOIST_TOKEN", "todoist-fake-token-abcdef", 1).await;
    mount_secret(&s, TOKEN_2, "OPEN_METEO_API_KEY", VALUE, 1).await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        config(&s.uri(), "v4", 600, &dir.path().join("a.jsonl")),
        creds(),
    )
    .unwrap();
    store.resolve(&r("TODOIST_TOKEN"), "todoist").await.unwrap();
    // 0.8 s later the token is in its renewal window
    tokio::time::sleep(Duration::from_millis(850)).await;
    store
        .resolve(&r("OPEN_METEO_API_KEY"), "weather")
        .await
        .unwrap();

    // A server that rejects the cached token: one fresh login, then success.
    let s2 = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/universal-auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "accessToken": TOKEN_1, "expiresIn": 3600, "accessTokenMaxTTL": 7200, "tokenType": "Bearer"
        })))
        .expect(2)
        .mount(&s2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets/TODOIST_TOKEN"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(json!({"statusCode": 401, "message": "Token expired"})),
        )
        .up_to_n_times(1)
        .mount(&s2)
        .await;
    mount_secret(
        &s2,
        TOKEN_1,
        "TODOIST_TOKEN",
        "todoist-fake-token-abcdef",
        1,
    )
    .await;
    let store2 = SecretStore::with_credentials(
        config(&s2.uri(), "v4", 600, &dir.path().join("b.jsonl")),
        creds(),
    )
    .unwrap();
    store2
        .resolve(&r("TODOIST_TOKEN"), "todoist")
        .await
        .unwrap();
}

#[tokio::test]
async fn policy_refusals_make_no_call_and_are_audited() {
    let s = MockServer::start().await;
    // any request fails the test
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&s)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        config(&s.uri(), "v4", 600, &dir.path().join("a.jsonl")),
        creds(),
    )
    .unwrap();
    for (raw, want) in [
        ("secret://lucina/prod/lucina#SUDO_PASSWORD", "denied"),
        ("secret://lucina/prod/lucina#NEZ_LOGIN_PASSWORD", "denied"),
        ("secret://lucina/prod/lucina#ROOT_PW", "denied"),
        ("secret://lucina/prod/lucina#GMAIL_PASSWORD", "denied"),
        ("secret://lucina/prod/owner#GITHUB_TOKEN", "out_of_scope"),
        ("secret://lucina/dev/lucina#GITHUB_TOKEN", "out_of_scope"),
    ] {
        let err = store
            .resolve(&SecretRef::parse(raw).unwrap(), "test")
            .await
            .unwrap_err();
        assert_eq!(err.code(), want, "{raw}: {err}");
    }
    let entries = store.audit_entries(50, None, None);
    assert_eq!(entries.len(), 6);
    assert!(entries.iter().all(|e| !e.ok));
}

#[tokio::test]
async fn not_found_short_values_and_errors() {
    let s = MockServer::start().await;
    mount_login(&s, TOKEN_1, 3600).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets/MISSING_KEY"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({"statusCode": 404, "message": "Secret not found"})),
        )
        .mount(&s)
        .await;
    mount_secret(&s, TOKEN_1, "SHORT_KEY", "abc1234", 1).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets/BROKEN_KEY"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_json(json!({"message": format!("boom near {VALUE}")})),
        )
        .mount(&s)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        config(&s.uri(), "v4", 600, &dir.path().join("a.jsonl")),
        creds(),
    )
    .unwrap();
    redactor().register("OPEN_METEO_API_KEY", VALUE);
    assert!(matches!(
        store.resolve(&r("MISSING_KEY"), "t").await,
        Err(SecretError::NotFound(_))
    ));
    assert!(matches!(
        store.resolve(&r("SHORT_KEY"), "t").await,
        Err(SecretError::TooShort(..))
    ));
    let err = store.resolve(&r("BROKEN_KEY"), "t").await.unwrap_err();
    let text = err.to_string();
    assert!(text.contains("HTTP 500"), "{text}");
    assert!(!text.contains(VALUE), "{text}");
}

#[tokio::test]
async fn status_lists_names_without_values_and_preload() {
    let s = MockServer::start().await;
    mount_login(&s, TOKEN_1, 3600).await;
    let listed = |with_values: bool| {
        json!({"secrets": [
            {"id": "a", "_id": "a", "workspace": "proj-0001", "environment": "prod", "version": 3, "type": "shared",
             "secretKey": "OPEN_METEO_API_KEY", "secretValue": if with_values { VALUE } else { "<hidden-by-infisical>" },
             "secretComment": "", "createdAt": "2026-10-01T08:00:00Z", "updatedAt": "2026-10-20T09:00:00Z",
             "secretValueHidden": !with_values, "secretPath": "/lucina"},
            {"id": "b", "_id": "b", "workspace": "proj-0001", "environment": "prod", "version": 1, "type": "shared",
             "secretKey": "GITHUB_TOKEN", "secretValue": if with_values { "ghp_fakeFAKEfake0123456789abcdEFGH" } else { "<hidden-by-infisical>" },
             "secretComment": "", "createdAt": "2026-10-05T08:00:00Z", "updatedAt": "2026-10-05T08:00:00Z",
             "secretValueHidden": !with_values, "secretPath": "/lucina/github"}
        ]})
    };
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets"))
        .and(query_param("viewSecretValue", "false"))
        .and(query_param("recursive", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(listed(false)))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets"))
        .and(query_param("viewSecretValue", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(listed(true)))
        .mount(&s)
        .await;
    mount_secret(&s, TOKEN_1, "OPEN_METEO_API_KEY", VALUE, 1).await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        config(&s.uri(), "v4", 600, &dir.path().join("a.jsonl")),
        creds(),
    )
    .unwrap();
    store
        .resolve(&r("OPEN_METEO_API_KEY"), "weather")
        .await
        .unwrap();
    let st = store.status().await.unwrap();
    let text = serde_json::to_string(&st).unwrap();
    assert!(!text.contains(VALUE), "{text}");
    assert!(!text.contains("hidden-by-infisical"), "{text}");
    let weather = st.iter().find(|x| x.name == "OPEN_METEO_API_KEY").unwrap();
    assert!(weather.set);
    assert_eq!(weather.used_by, vec!["weather.api_key".to_string()]);
    assert_eq!(weather.last_used_by.as_deref(), Some("weather"));
    assert_eq!(
        weather.last_rotated.as_deref(),
        Some("2026-10-20T09:00:00Z")
    );
    let gh = st.iter().find(|x| x.name == "GITHUB_TOKEN").unwrap();
    assert_eq!(
        gh.reference,
        "secret://lucina/prod/lucina/github#GITHUB_TOKEN"
    );
    let todo = st.iter().find(|x| x.name == "TODOIST_TOKEN").unwrap();
    assert!(!todo.set, "configured but not in Infisical");

    assert_eq!(store.preload_redaction().await.unwrap(), 2);
    let out = redactor().redact("leaked ghp_fakeFAKEfake0123456789abcdEFGH here");
    assert_eq!(out, "leaked [secret:GITHUB_TOKEN] here");
}

#[tokio::test]
async fn v3_raw_endpoints() {
    let s = MockServer::start().await;
    mount_login(&s, TOKEN_1, 3600).await;
    Mock::given(method("GET"))
        .and(path("/api/v3/secrets/raw/OPEN_METEO_API_KEY"))
        .and(query_param("workspaceId", "proj-0001"))
        .and(query_param("environment", "prod"))
        .and(query_param("secretPath", "/lucina"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secret": {
            "_id": "a", "version": 2, "workspace": "proj-0001", "type": "shared", "environment": "prod",
            "secretKey": "OPEN_METEO_API_KEY", "secretValue": VALUE, "secretComment": ""
        }})))
        .expect(1)
        .mount(&s)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        config(&s.uri(), "v3", 600, &dir.path().join("a.jsonl")),
        creds(),
    )
    .unwrap();
    let v = store
        .resolve(&r("OPEN_METEO_API_KEY"), "weather")
        .await
        .unwrap();
    assert_eq!(v.expose_secret(), VALUE);
}

/// The same vault read from its root folder: `scope.path = "/"` in the config,
/// which the policy holds as `""`.
fn root_config(uri: &str, api: &str, audit: &std::path::Path) -> SecretsConfig {
    SecretsConfig::from_toml(&format!(
        r#"
[infisical]
url = "{uri}"
api = "{api}"

[projects]
lucina = "proj-0001"

[scope]
project = "lucina"
environment = "prod"
path = "/"

[audit]
path = "{}"

[refs]
"weather.api_key" = "secret://lucina/prod#WEATHER_TOP_KEY"
"push.webhook" = "secret://lucina/prod/services#PUSH_WEBHOOK_KEY"
"#,
        audit.display()
    ))
    .unwrap()
}

/// A folder Infisical cannot resolve is a 404 — an empty `secretPath` names a
/// folder called `""`, which is not the project root. Mounted last, so a
/// request that names the folder wrongly gets exactly the live answer.
async fn mount_other_folders(s: &MockServer, route: &str) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "statusCode": 404,
            "message": "Folder with path '' in environment 'prod' was not found"
        })))
        .mount(s)
        .await;
}

/// The `secretPath` of every secrets request, in the order they arrived.
async fn sent_secret_paths(s: &MockServer) -> Vec<String> {
    s.received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.url.path().contains("/secrets"))
        .map(|r| {
            r.url
                .query_pairs()
                .find(|q| q.0 == "secretPath")
                .map(|q| q.1.to_string())
                .unwrap_or_else(|| "<none>".to_owned())
        })
        .collect()
}

/// One secret at the top of the vault and one in a folder under it.
fn top_secrets(with_values: bool) -> serde_json::Value {
    json!({"secrets": [
        {"id": "t1", "_id": "t1", "workspace": "proj-0001", "environment": "prod", "version": 4, "type": "shared",
         "secretKey": "WEATHER_TOP_KEY", "secretValue": if with_values { TOP_VALUE } else { "<hidden-by-infisical>" },
         "secretComment": "", "createdAt": "2026-10-01T08:00:00Z", "updatedAt": "2026-11-01T08:00:00Z",
         "secretValueHidden": !with_values, "secretPath": "/"},
        {"id": "t2", "_id": "t2", "workspace": "proj-0001", "environment": "prod", "version": 1, "type": "shared",
         "secretKey": "PUSH_WEBHOOK_KEY", "secretValue": if with_values { SERVICE_VALUE } else { "<hidden-by-infisical>" },
         "secretComment": "", "createdAt": "2026-10-05T08:00:00Z", "updatedAt": "2026-10-05T08:00:00Z",
         "secretValueHidden": !with_values, "secretPath": "/services"}
    ]})
}

#[test]
fn the_root_scope_is_empty_inside_and_slash_outside() {
    let dir = tempfile::tempdir().unwrap();
    let c = root_config(
        "https://secrets.pokoin.com",
        "v4",
        &dir.path().join("a.jsonl"),
    );
    // the policy keeps the root as "" (config.rs trims the trailing slash) and
    // every folder is in it; only the request has to name it "/"
    assert_eq!(c.policy().scope.path, "");
    assert!(SecretRef::parse("secret://lucina/prod#WEATHER_TOP_KEY")
        .unwrap()
        .in_folder(&c.policy().scope.path));
    assert!(
        SecretRef::parse("secret://lucina/prod/services#PUSH_WEBHOOK_KEY")
            .unwrap()
            .in_folder(&c.policy().scope.path)
    );
}

/// The live bug: `secrets_status` with `scope.path = "/"` asked for the folder
/// `""` and got `HTTP 404: Folder with path '' in environment 'prod' was not
/// found`. Metadata, the redactor preload and a read all name the root "/".
#[tokio::test]
async fn the_root_folder_is_asked_for_as_slash_v4() {
    let s = MockServer::start().await;
    mount_login(&s, TOKEN_1, 3600).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets"))
        .and(query_param("secretPath", "/"))
        .and(query_param("viewSecretValue", "false"))
        .respond_with(ResponseTemplate::new(200).set_body_json(top_secrets(false)))
        .expect(1)
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets"))
        .and(query_param("secretPath", "/"))
        .and(query_param("viewSecretValue", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(top_secrets(true)))
        .expect(1)
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets/WEATHER_TOP_KEY"))
        .and(query_param("secretPath", "/"))
        .and(header(
            "authorization",
            format!("Bearer {TOKEN_1}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secret": {
            "id": "t1", "_id": "t1", "workspace": "proj-0001", "environment": "prod", "version": 4,
            "type": "shared", "secretKey": "WEATHER_TOP_KEY", "secretValue": TOP_VALUE,
            "secretComment": "", "createdAt": "2026-10-01T08:00:00Z",
            "updatedAt": "2026-11-01T08:00:00Z", "secretValueHidden": false, "secretPath": "/"
        }})))
        .expect(1)
        .mount(&s)
        .await;
    mount_other_folders(&s, "/api/v4/secrets").await;
    mount_other_folders(&s, "/api/v4/secrets/WEATHER_TOP_KEY").await;

    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        root_config(&s.uri(), "v4", &dir.path().join("root.jsonl")),
        creds(),
    )
    .unwrap();

    let st = store.status().await.unwrap();
    let text = serde_json::to_string(&st).unwrap();
    assert!(
        !text.contains(TOP_VALUE) && !text.contains(SERVICE_VALUE),
        "{text}"
    );
    assert!(!text.contains("hidden-by-infisical"), "{text}");
    let top = st.iter().find(|x| x.name == "WEATHER_TOP_KEY").unwrap();
    assert_eq!(top.reference, "secret://lucina/prod#WEATHER_TOP_KEY");
    assert!(top.set);
    assert_eq!(top.used_by, vec!["weather.api_key".to_string()]);
    assert_eq!(top.last_rotated.as_deref(), Some("2026-11-01T08:00:00Z"));
    // a folder under the root keeps its own name
    let svc = st.iter().find(|x| x.name == "PUSH_WEBHOOK_KEY").unwrap();
    assert_eq!(
        svc.reference,
        "secret://lucina/prod/services#PUSH_WEBHOOK_KEY"
    );
    assert_eq!(svc.used_by, vec!["push.webhook".to_string()]);

    assert_eq!(store.preload_redaction().await.unwrap(), 2);
    assert_eq!(
        redactor().redact(&format!("sent {SERVICE_VALUE} out")),
        "sent [secret:PUSH_WEBHOOK_KEY] out"
    );

    let v = store
        .resolve_setting("weather.api_key", "weather")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v.expose_secret(), TOP_VALUE);
    assert_eq!(sent_secret_paths(&s).await, vec!["/", "/", "/"]);
    s.verify().await;
}

/// The same with the v3 endpoints (`workspaceId`, `/api/v3/secrets/raw`).
#[tokio::test]
async fn the_root_folder_is_asked_for_as_slash_v3() {
    let s = MockServer::start().await;
    mount_login(&s, TOKEN_1, 3600).await;
    Mock::given(method("GET"))
        .and(path("/api/v3/secrets/raw"))
        .and(query_param("workspaceId", "proj-0001"))
        .and(query_param("secretPath", "/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(top_secrets(true)))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/secrets/raw/PUSH_WEBHOOK_KEY"))
        .and(query_param("workspaceId", "proj-0001"))
        .and(query_param("secretPath", "/services"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secret": {
            "_id": "t2", "version": 1, "workspace": "proj-0001", "type": "shared", "environment": "prod",
            "secretKey": "PUSH_WEBHOOK_KEY", "secretValue": SERVICE_VALUE, "secretComment": "",
            "updatedAt": "2026-10-05T08:00:00Z"
        }})))
        .expect(1)
        .mount(&s)
        .await;
    mount_other_folders(&s, "/api/v3/secrets/raw").await;
    mount_other_folders(&s, "/api/v3/secrets/raw/PUSH_WEBHOOK_KEY").await;

    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        root_config(&s.uri(), "v3", &dir.path().join("root3.jsonl")),
        creds(),
    )
    .unwrap();
    let st = store.status().await.unwrap();
    // v3 listings carry the values: they are parsed and wiped, never shown
    let text = serde_json::to_string(&st).unwrap();
    assert!(
        !text.contains(TOP_VALUE) && !text.contains(SERVICE_VALUE),
        "{text}"
    );
    assert_eq!(st.iter().filter(|x| x.set).count(), 2);
    assert_eq!(store.preload_redaction().await.unwrap(), 2);
    let v = store
        .resolve_setting("push.webhook", "push")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v.expose_secret(), SERVICE_VALUE);
    assert_eq!(sent_secret_paths(&s).await, vec!["/", "/", "/services"]);
    s.verify().await;
}

/// Named folders are untouched: the root fix must not send `/` for `/lucina`
/// (that would ask for a folder the machine identity may not hold, and hide
/// what Lucina is reading).
#[tokio::test]
async fn a_named_folder_is_asked_for_by_name() {
    let s = MockServer::start().await;
    mount_login(&s, TOKEN_1, 3600).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets"))
        .and(query_param("secretPath", "/lucina"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secrets": [
            {"id": "n1", "_id": "n1", "workspace": "proj-0001", "environment": "prod", "version": 3, "type": "shared",
             "secretKey": "OPEN_METEO_API_KEY", "secretValue": "<hidden-by-infisical>",
             "secretComment": "", "createdAt": "2026-10-01T08:00:00Z", "updatedAt": "2026-10-20T09:00:00Z",
             "secretValueHidden": true, "secretPath": "/lucina"}
        ]})))
        .expect(1)
        .mount(&s)
        .await;
    mount_other_folders(&s, "/api/v4/secrets").await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        config(&s.uri(), "v4", 600, &dir.path().join("named.jsonl")),
        creds(),
    )
    .unwrap();
    let st = store.status().await.unwrap();
    let weather = st.iter().find(|x| x.name == "OPEN_METEO_API_KEY").unwrap();
    assert_eq!(
        weather.reference,
        "secret://lucina/prod/lucina#OPEN_METEO_API_KEY"
    );
    assert!(weather.set);
    assert_eq!(sent_secret_paths(&s).await, vec!["/lucina"]);
    s.verify().await;
}

/// A root scope is the config's choice, not a licence to drop the gates: the
/// hard list, the deny terms and the project/environment check still refuse
/// without a call, and another environment is still out of scope.
#[tokio::test]
async fn the_root_scope_keeps_every_gate() {
    let s = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&s)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        root_config(&s.uri(), "v4", &dir.path().join("gates.jsonl")),
        creds(),
    )
    .unwrap();
    for (raw, want) in [
        ("secret://lucina/prod#SUDO_PASSWORD", "denied"),
        ("secret://lucina/prod#NEZ_PASSWORD", "denied"),
        ("secret://lucina/prod/login#SSH_ACCESS_KEY", "denied"),
        ("secret://lucina/prod/services#PUSH_PINCODE", "denied"),
        ("secret://lucina/dev#WEATHER_TOP_KEY", "out_of_scope"),
        ("secret://pokoin/prod#WEATHER_TOP_KEY", "out_of_scope"),
    ] {
        let err = store
            .resolve(&SecretRef::parse(raw).unwrap(), "test")
            .await
            .unwrap_err();
        assert_eq!(err.code(), want, "{raw}: {err}");
    }
    assert_eq!(store.audit_entries(50, None, None).len(), 6);
}

/// A folder that is not there stays a refusal: normalization must not turn an
/// unknown named folder into the root and make the call succeed on `/`.
#[tokio::test]
async fn an_unknown_named_folder_is_still_a_refusal() {
    let s = MockServer::start().await;
    mount_login(&s, TOKEN_1, 3600).await;
    // only the root answers; the configured folder does not exist
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets"))
        .and(query_param("secretPath", "/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(top_secrets(false)))
        .expect(0)
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "statusCode": 404,
            "message": "Folder with path '/not-a-folder' in environment 'prod' was not found"
        })))
        .expect(1)
        .mount(&s)
        .await;
    let cfg = format!(
        r#"
[infisical]
url = "{uri}"
api = "v4"

[projects]
lucina = "proj-0001"

[scope]
project = "lucina"
environment = "prod"
path = "/not-a-folder"
"#,
        uri = s.uri()
    );
    let store =
        SecretStore::with_credentials(SecretsConfig::from_toml(&cfg).unwrap(), creds()).unwrap();
    let err = store.status().await.unwrap_err();
    assert_eq!(err.code(), "http", "{err}");
    assert!(err.to_string().contains("404"), "{err}");
    assert_eq!(sent_secret_paths(&s).await, vec!["/not-a-folder"]);
    s.verify().await;
}

/// A url nothing can answer on: loopback, so the config accepts it, and no
/// service listens on port 1, so the connect fails at once.
fn dead_url() -> String {
    "http://127.0.0.1:1".to_string()
}

fn multi_config(
    uris: &[String],
    api: &str,
    timeout: u64,
    audit: &std::path::Path,
) -> SecretsConfig {
    let list = uris
        .iter()
        .map(|u| format!("\"{u}\""))
        .collect::<Vec<_>>()
        .join(", ");
    SecretsConfig::from_toml(&format!(
        r#"
[infisical]
urls = [{list}]
api = "{api}"
timeout_secs = {timeout}

[projects]
lucina = "proj-0001"

[scope]
project = "lucina"
environment = "prod"
path = "/lucina"

[audit]
path = "{}"

[refs]
"weather.api_key" = "secret://lucina/prod/lucina#OPEN_METEO_API_KEY"
"#,
        audit.display()
    ))
    .unwrap()
}

/// One server is down: the read goes to the next one, which the client has to
/// log in to on its own.
#[tokio::test]
async fn an_unreachable_url_fails_over_to_the_next_one() {
    let live = MockServer::start().await;
    mount_login(&live, TOKEN_1, 3600).await;
    mount_secret(&live, TOKEN_1, "OPEN_METEO_API_KEY", VALUE, 1).await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        multi_config(
            &[dead_url(), live.uri()],
            "v4",
            10,
            &dir.path().join("a.jsonl"),
        ),
        creds(),
    )
    .unwrap();
    let v = store
        .resolve(&r("OPEN_METEO_API_KEY"), "weather")
        .await
        .unwrap();
    assert_eq!(v.expose_secret(), VALUE);
    live.verify().await;
}

#[tokio::test]
async fn failover_works_with_the_primary_last() {
    let live = MockServer::start().await;
    mount_login(&live, TOKEN_2, 3600).await;
    mount_secret(&live, TOKEN_2, "OPEN_METEO_API_KEY", VALUE, 1).await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        multi_config(
            &[dead_url(), live.uri(), dead_url()],
            "v4",
            10,
            &dir.path().join("b.jsonl"),
        ),
        creds(),
    )
    .unwrap();
    assert_eq!(
        store
            .resolve(&r("OPEN_METEO_API_KEY"), "weather")
            .await
            .unwrap()
            .expose_secret(),
        VALUE
    );
}

/// Nothing answers: one Network error naming the last failure, no hang.
#[tokio::test]
async fn every_url_dead_is_a_network_error() {
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        multi_config(
            &[dead_url(), dead_url()],
            "v4",
            10,
            &dir.path().join("c.jsonl"),
        ),
        creds(),
    )
    .unwrap();
    let err = store
        .resolve(&r("OPEN_METEO_API_KEY"), "weather")
        .await
        .unwrap_err();
    assert_eq!(err.code(), "network", "{err}");
}

/// A refusal is the answer, not a reason to ask a second server.
#[tokio::test]
async fn a_refusal_does_not_move_to_the_next_url() {
    let live = MockServer::start().await;
    mount_login(&live, TOKEN_1, 3600).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/secrets/MISSING_KEY"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({"statusCode": 404, "message": "Secret not found"})),
        )
        .expect(1)
        .mount(&live)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let store = SecretStore::with_credentials(
        multi_config(
            &[live.uri(), dead_url()],
            "v4",
            10,
            &dir.path().join("d.jsonl"),
        ),
        creds(),
    )
    .unwrap();
    assert!(matches!(
        store.resolve(&r("MISSING_KEY"), "weather").await,
        Err(SecretError::NotFound(_))
    ));
}

/// A token belongs to the server that minted it: a primary that stops
/// answering is left behind, and the backup logs in for itself.
#[tokio::test]
async fn each_url_keeps_its_own_token() {
    let hung = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"accessToken": TOKEN_1}))
                .set_delay(Duration::from_millis(1500)),
        )
        .expect(1)
        .mount(&hung)
        .await;
    let backup = MockServer::start().await;
    mount_login_expect(&backup, TOKEN_2, 3600, 1).await;
    mount_secret(&backup, TOKEN_2, "OPEN_METEO_API_KEY", VALUE, 1).await;
    let dir = tempfile::tempdir().unwrap();
    // timeout_secs clamps to one second, so the hung primary is given up on
    let store = SecretStore::with_credentials(
        multi_config(
            &[hung.uri(), backup.uri()],
            "v4",
            0,
            &dir.path().join("e.jsonl"),
        ),
        creds(),
    )
    .unwrap();
    assert_eq!(
        store
            .resolve(&r("OPEN_METEO_API_KEY"), "weather")
            .await
            .unwrap()
            .expose_secret(),
        VALUE
    );
}

#[test]
fn credentials_from_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lucina-infisical-client-id"),
        "file-client-id-123\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("lucina-infisical-client-secret"),
        "file-client-secret-456\n",
    )
    .unwrap();
    let c = Credentials::from_dir(
        dir.path(),
        "lucina-infisical-client-id",
        "lucina-infisical-client-secret",
    )
    .unwrap();
    assert_eq!(format!("{c:?}"), "Credentials([redacted])");
    assert!(!redactor()
        .redact("x file-client-secret-456 y")
        .contains("file-client-secret-456"));
    assert!(Credentials::from_dir(dir.path(), "nope", "lucina-infisical-client-secret").is_err());
}

/// More than one folder, and folders opened at runtime.
mod multi_scope {
    use super::*;
    use lucina_secrets::policy::{GrantSource, Scope, ScopeGrant};

    const POKO_VALUE: &str = "pko_fake-7Qm2Ld8Rf4";
    const VESTA_VALUE: &str = "vst_fake-2Kd9Hs5Tn8";

    /// A ref of a project and folder, always in `prod`.
    fn at(project: &str, folder: &str, key: &str) -> SecretRef {
        SecretRef::parse(&format!("secret://{project}/prod{folder}#{key}")).unwrap()
    }

    fn scope_in(project: &str, path: &str) -> Scope {
        Scope {
            project: project.into(),
            environment: "prod".into(),
            path: path.into(),
        }
    }

    fn two_scopes(uri: &str, audit: &std::path::Path) -> SecretsConfig {
        SecretsConfig::from_toml(&format!(
            r#"
[infisical]
url = "{uri}"
api = "v4"

[projects]
lucina = "proj-0001"
pokoin = "proj-0002"

[scope]
project = "lucina"
environment = "prod"
path = "/lucina"

[[scopes]]
project = "pokoin"
environment = "prod"
path = "/app"

[audit]
path = "{}"

[refs]
"weather.api_key" = "secret://lucina/prod/lucina#OPEN_METEO_API_KEY"
"poko.token" = "secret://pokoin/prod/app#POKO_TOKEN"
"#,
            audit.display()
        ))
        .unwrap()
    }

    /// One configured folder; `pokoin` has an id here but no scope of its own.
    fn one_scope(uri: &str, audit: &std::path::Path) -> SecretsConfig {
        SecretsConfig::from_toml(&format!(
            r#"
[infisical]
url = "{uri}"
api = "v4"

[projects]
lucina = "proj-0001"
pokoin = "proj-0002"

[scope]
project = "lucina"
environment = "prod"
path = "/lucina"

[audit]
path = "{}"

[refs]
"weather.api_key" = "secret://lucina/prod/lucina#OPEN_METEO_API_KEY"
"#,
            audit.display()
        ))
        .unwrap()
    }

    fn one_secret(project: &str, folder: &str, key: &str, value: &str) -> serde_json::Value {
        json!({"secret": {
            "id": "s1", "_id": "s1", "workspace": project, "environment": "prod", "version": 3,
            "type": "shared", "secretKey": key, "secretValue": value, "secretComment": "",
            "createdAt": "2026-10-01T08:00:00.000Z", "updatedAt": "2026-10-20T09:00:00.000Z",
            "secretValueHidden": false, "secretPath": folder
        }})
    }

    fn one_listed(project: &str, folder: &str, key: &str, value: &str) -> serde_json::Value {
        json!({"secrets": [one_secret(project, folder, key, value)["secret"].clone()]})
    }

    /// One folder's value, asked for by its own project and path.
    async fn mount_in(
        s: &MockServer,
        token: &str,
        project: &str,
        folder: &str,
        key: &str,
        value: &str,
        expect: u64,
    ) {
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/secrets/{key}")))
            .and(query_param("projectId", project))
            .and(query_param("environment", "prod"))
            .and(query_param("secretPath", folder))
            .and(header("authorization", format!("Bearer {token}").as_str()))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(one_secret(project, folder, key, value)),
            )
            .expect(expect)
            .mount(s)
            .await;
    }

    /// The same folder for `status` (names) and `preload` (values).
    async fn mount_folder(s: &MockServer, project: &str, folder: &str, key: &str, value: &str) {
        let body = one_listed(project, folder, key, value);
        for show in ["false", "true"] {
            Mock::given(method("GET"))
                .and(path("/api/v4/secrets"))
                .and(query_param("projectId", project))
                .and(query_param("secretPath", folder))
                .and(query_param("viewSecretValue", show))
                .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
                .mount(s)
                .await;
        }
    }

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[tokio::test]
    async fn two_configured_scopes_read_their_own_projects() {
        let s = MockServer::start().await;
        mount_login(&s, TOKEN_1, 3600).await;
        mount_in(
            &s,
            TOKEN_1,
            "proj-0001",
            "/lucina",
            "OPEN_METEO_API_KEY",
            VALUE,
            1,
        )
        .await;
        mount_in(
            &s,
            TOKEN_1,
            "proj-0002",
            "/app",
            "POKO_TOKEN",
            POKO_VALUE,
            1,
        )
        .await;
        mount_folder(&s, "proj-0001", "/lucina", "OPEN_METEO_API_KEY", VALUE).await;
        mount_folder(&s, "proj-0002", "/app", "POKO_TOKEN", POKO_VALUE).await;
        // A project no scope names must never be reached.
        Mock::given(method("GET"))
            .and(path("/api/v4/secrets/STRANGER_KEY"))
            .respond_with(ResponseTemplate::new(200).set_body_json(one_secret(
                "proj-0003",
                "/ops",
                "STRANGER_KEY",
                VESTA_VALUE,
            )))
            .expect(0)
            .mount(&s)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let store = SecretStore::with_credentials(
            two_scopes(&s.uri(), &dir.path().join("a.jsonl")),
            creds(),
        )
        .unwrap();
        assert_eq!(store.scopes().len(), 2);
        assert!(store.grants().is_empty());
        assert_eq!(
            store.config().scope_summary(),
            "lucina/prod/lucina, pokoin/prod/app"
        );

        assert_eq!(
            store
                .resolve(&at("lucina", "/lucina", "OPEN_METEO_API_KEY"), "weather")
                .await
                .unwrap()
                .expose_secret(),
            VALUE
        );
        assert_eq!(
            store
                .resolve_setting("poko.token", "poko")
                .await
                .unwrap()
                .unwrap()
                .expose_secret(),
            POKO_VALUE
        );
        let err = store
            .resolve(&at("vesta", "/ops", "STRANGER_KEY"), "ops")
            .await
            .unwrap_err();
        assert_eq!(err.code(), "out_of_scope");

        let st = store.status().await.unwrap();
        let text = serde_json::to_string(&st).unwrap();
        assert!(
            !text.contains(VALUE) && !text.contains(POKO_VALUE),
            "{text}"
        );
        for name in ["OPEN_METEO_API_KEY", "POKO_TOKEN"] {
            let line = st
                .iter()
                .find(|x| x.name == name)
                .unwrap_or_else(|| panic!("{name} missing: {text}"));
            assert!(line.set, "{name}");
        }
        assert_eq!(
            st.iter().find(|x| x.name == "POKO_TOKEN").unwrap().used_by,
            vec!["poko.token".to_string()]
        );
        assert_eq!(st.len(), 2, "{text}");

        assert_eq!(store.preload_redaction().await.unwrap(), 2);
        assert_eq!(
            redactor().redact(&format!("sent {POKO_VALUE} out")),
            "sent [secret:POKO_TOKEN] out"
        );
    }

    #[tokio::test]
    async fn a_runtime_grant_opens_a_folder_and_revoking_closes_it() {
        let s = MockServer::start().await;
        mount_login(&s, TOKEN_1, 3600).await;
        // Once after the grant, once more after the revoke dropped the cache.
        mount_in(
            &s,
            TOKEN_1,
            "proj-0002",
            "/app",
            "POKO_TOKEN",
            POKO_VALUE,
            2,
        )
        .await;
        mount_in(
            &s,
            TOKEN_1,
            "proj-0003",
            "/ops",
            "VESTA_TOKEN",
            VESTA_VALUE,
            1,
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let store = SecretStore::with_credentials(
            one_scope(&s.uri(), &dir.path().join("g.jsonl")),
            creds(),
        )
        .unwrap();
        let app = at("pokoin", "/app", "POKO_TOKEN");
        assert_eq!(store.scopes().len(), 1);
        assert!(store.grants().is_empty());
        assert_eq!(
            store.resolve(&app, "poko").await.unwrap_err().code(),
            "out_of_scope"
        );

        // A grant needs its approval, an absolute folder and a known project.
        for grant in [
            ScopeGrant::new(scope_in("pokoin", "/app"), GrantSource::Owner, "   ", None),
            ScopeGrant::new(scope_in("pokoin", "app"), GrantSource::Owner, "g-1", None),
            ScopeGrant::new(scope_in("nada", "/x"), GrantSource::Jev, "g-2", None),
        ] {
            assert!(store.grant_scope(grant).is_err());
        }
        assert!(store
            .grant_project_scope(
                ScopeGrant::new(scope_in("nada", "/x"), GrantSource::Jev, "g-3", None),
                "   "
            )
            .is_err());
        assert!(store.grants().is_empty());

        // The owner's yes opens one folder of a project the config already names.
        store
            .grant_scope(ScopeGrant::new(
                scope_in("pokoin", "/app"),
                GrantSource::Owner,
                "owner-1",
                None,
            ))
            .unwrap();
        assert_eq!(store.grants().len(), 1);
        assert_eq!(
            store.resolve(&app, "poko").await.unwrap().expose_secret(),
            POKO_VALUE
        );

        // Revoking closes it, even with the value cached, and forgets it.
        assert!(store.revoke_grant("owner-1"));
        assert_eq!(
            store.resolve(&app, "poko").await.unwrap_err().code(),
            "out_of_scope"
        );
        assert!(!store.revoke_grant("owner-1"));

        // The same approval opens it again, so Infisical is asked a second time.
        store
            .grant_scope(ScopeGrant::new(
                scope_in("pokoin", "/app"),
                GrantSource::Owner,
                "owner-1",
                Some(now() + 600),
            ))
            .unwrap();
        assert_eq!(
            store.resolve(&app, "poko").await.unwrap().expose_secret(),
            POKO_VALUE
        );

        // A project nothing named yet comes with its Infisical id.
        store
            .grant_project_scope(
                ScopeGrant::new(scope_in("vesta", "/ops"), GrantSource::Jev, "jev-1", None),
                "proj-0003",
            )
            .unwrap();
        assert_eq!(
            store
                .resolve(&at("vesta", "/ops", "VESTA_TOKEN"), "ops")
                .await
                .unwrap()
                .expose_secret(),
            VESTA_VALUE
        );
        // An expired grant is no grant: the folder stays closed.
        store
            .grant_project_scope(
                ScopeGrant::new(
                    scope_in("vesta", "/gone"),
                    GrantSource::Jev,
                    "jev-2",
                    Some(now()),
                ),
                "proj-0003",
            )
            .unwrap();
        assert_eq!(
            store
                .resolve(&at("vesta", "/gone", "GONE_KEY"), "ops")
                .await
                .unwrap_err()
                .code(),
            "out_of_scope"
        );
    }
}
