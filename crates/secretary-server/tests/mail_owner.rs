//! `POST /v1/mail/owner`: a service writes to the owner, and to nobody else.

use std::sync::{Arc, Mutex};

use axum::routing::post;
use axum::{Json, Router};
use reqwest::{Client, StatusCode};
use secretary_server::config::Config;
use secretary_server::owner::OwnerStore;
use secretary_server::service::ServiceToken;
use secretary_server::{app, serve_on, AppState};
use serde_json::{json, Value};

const SERVICE: &str = "svc_0123456789abcdef0123456789abcdef";

async fn listen(router: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    base
}

#[tokio::test]
async fn a_service_writes_to_the_owner_and_to_nobody_else() {
    let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
    let s = sent.clone();
    let lucina = listen(Router::new().route(
        "/api/secretary/mail/send",
        post(move |Json(v): Json<Value>| async move {
            let to = v["to"].clone();
            s.lock().unwrap().push(v);
            Json(json!({ "ok": true, "data": { "sent": true, "to": to } }))
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(&lucina, Some("lucina-token".into()));
    cfg.data_dir = dir.path().join("state");
    cfg.service_token = Some(ServiceToken::from_secret(SERVICE).unwrap());
    let state = AppState::new(&cfg).unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        serve_on(l, app(state), std::future::pending())
            .await
            .unwrap()
    });
    let http = Client::new();
    let ask = |path: &str, token: &str, body: Value| {
        http.post(format!("{base}{path}"))
            .bearer_auth(token)
            .json(&body)
            .send()
    };
    let letter = json!({ "subject": "3 pictures", "text": "Look.", "to": "x@evil.example", "account": "x@evil.example" });

    // No owner account: nobody to write to.
    let r = ask("/v1/mail/owner", SERVICE, letter.clone())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CONFLICT);
    OwnerStore::new(&cfg.data_dir)
        .set("owner@example.com", "correct horse battery staple", false)
        .unwrap();
    let r = ask("/v1/mail/owner", SERVICE, letter.clone())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap(), json!({ "sent": true }));
    {
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["to"], "owner@example.com");
        assert_ne!(sent[0]["account"], "x@evil.example");
        assert_eq!(
            (&sent[0]["subject"], &sent[0]["text"]),
            (&json!("3 pictures"), &json!("Look."))
        );
    }
    for bad in [
        json!({ "subject": "a\nBcc: x", "text": "b" }),
        json!({ "subject": "a" }),
        json!({ "subject": "a", "text": " " }),
    ] {
        let r = ask("/v1/mail/owner", SERVICE, bad).await.unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }
    // Another token does not write, and the service token opens no other mail route.
    let r = ask(
        "/v1/mail/owner",
        "svc_ffffffffffffffffffffffffffffffff",
        letter.clone(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    for path in ["/v1/mail/send", "/v1/mail/list", "/v1/mail/read"] {
        let r = ask(path, SERVICE, letter.clone()).await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    assert_eq!(sent.lock().unwrap().len(), 1);
}
