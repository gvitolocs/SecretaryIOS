//! `secret_deliver`, `secret_targets` (scope `secrets`): held by nobody who was not given it by
//! name; what reaches secretary-server is the validated name and target plus the authenticated
//! caller's headers, never a caller or a value from the arguments.

mod common;

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::routing::any;
use axum::{Json, Router};
use common::*;
use serde_json::{json, Value};

/// (method, path, headers, body) of one request.
type Seen = (String, String, HeaderMap, Value);

#[derive(Clone, Default)]
struct Fake {
    seen: Arc<Mutex<Vec<Seen>>>,
    reply: Arc<Mutex<Value>>,
}

async fn handle(
    State(f): State<Fake>,
    m: Method,
    uri: Uri,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Json<Value> {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    f.seen
        .lock()
        .unwrap()
        .push((m.to_string(), uri.path().to_owned(), h, body));
    Json(f.reply.lock().unwrap().clone())
}

async fn fake(reply: Value) -> (String, Fake) {
    let f = Fake {
        reply: Arc::new(Mutex::new(reply)),
        ..Default::default()
    };
    let app = Router::new().fallback(any(handle)).with_state(f.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, f)
}

#[tokio::test]
async fn a_token_without_secrets_cannot_list_or_call_them() {
    let (url, f) = fake(json!({})).await;
    let h = start_with(|cfg, _| cfg.backend_url = url).await;
    let others = h.issue(
        "mistral",
        "read,chat,write,computer,agents,notebooks,photos",
    );
    let names = h.tool_names(&others).await;
    assert!(
        !names
            .iter()
            .any(|n| n == "secret_deliver" || n == "secret_targets"),
        "{names:?}"
    );
    for (tool, args) in [
        ("secret_deliver", json!({"name": "K", "target": "mac"})),
        ("secret_targets", json!({})),
    ] {
        let (err, text) = h.call(&others, tool, args).await;
        assert!(err && text.contains("`secrets` scope"), "{tool}: {text}");
    }
    assert!(f.seen.lock().unwrap().is_empty());
    // secret_request stays where it was.
    assert!(names.iter().any(|n| n == "secret_request"));
}

#[tokio::test]
async fn the_caller_comes_from_the_session_and_replies_are_one_sentence() {
    let (url, f) = fake(json!({"status": "done", "secret_name": "VODAFONE_SALERNO_L2TP_PSK",
        "target": "mac-vpn-vodafone-salerno", "target_label": "Vodafone Salerno L2TP", "target_kind": "vpn",
        "value": "hunter2-VALUE"}))
    .await;
    let h = start_with(|cfg, _| cfg.backend_url = url).await;
    let (id, tok) = h.issue_at("grok-bot", "secrets", 0);
    let names = h.tool_names(&tok).await;
    assert!(
        names.iter().any(|n| n == "secret_deliver") && names.iter().any(|n| n == "secret_targets"),
        "{names:?}"
    );

    let (err, text) = h
        .call(
            &tok,
            "secret_deliver",
            json!({"name": "VODAFONE_SALERNO_L2TP_PSK", "target": "mac-vpn-vodafone-salerno",
                "caller": {"kind": "app", "name": "owner", "id": "x", "capabilities": ["everything"]}}),
        )
        .await;
    assert!(!err, "{text}");
    assert_eq!(
        text,
        "Done: VODAFONE_SALERNO_L2TP_PSK is in the VPN entry \"Vodafone Salerno L2TP\" on your Mac."
    );
    assert!(!text.contains("hunter2-VALUE"));

    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let (method, path, headers, body) = &seen[0];
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("POST", "/v1/secrets/deliver")
    );
    assert_eq!(
        headers["authorization"],
        format!("Bearer {DEVICE_TOKEN}").as_str()
    );
    assert_eq!(headers["x-secretary-caller"], "mcp:grok-bot");
    assert_eq!(headers["x-secretary-caller-id"], id.as_str());
    assert_eq!(
        body,
        &json!({"name": "VODAFONE_SALERNO_L2TP_PSK", "target": "mac-vpn-vodafone-salerno"})
    );
}

#[tokio::test]
async fn value_shaped_arguments_never_reach_the_backend() {
    let (url, f) = fake(json!({"status": "done"})).await;
    let h = start_with(|cfg, _| cfg.backend_url = url).await;
    let tok = h.issue("grok-bot", "secrets");
    for args in [
        json!({"name": "hunter2 hunter2", "target": "mac"}),
        json!({"name": "KEY=abc", "target": "mac"}),
        json!({"name": "A", "target": "mac", "project": "x".repeat(200)}),
    ] {
        let (err, text) = h.call(&tok, "secret_deliver", args).await;
        assert!(
            err && text.contains("pass the secret's name, never its value"),
            "{text}"
        );
        assert!(!text.contains("hunter2"), "{text}");
    }
    assert!(f.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn refused_pending_and_targets() {
    let (url, f) = fake(json!({"status": "refused", "secret_name": "K", "target": "t1", "reason": "your Mac is locked"})).await;
    let h = start_with(|cfg, _| cfg.backend_url = url).await;
    let tok = h.issue("grok-bot", "secrets");
    let (err, text) = h
        .call(&tok, "secret_deliver", json!({"name": "K", "target": "t1"}))
        .await;
    assert!(
        !err && text == "Refused: your Mac is locked.",
        "{err} {text}"
    );

    *f.reply.lock().unwrap() =
        json!({"status": "pending_card", "secret_name": "K", "target": "t1", "card_id": "card_9"});
    let (err, text) = h
        .call(&tok, "secret_deliver", json!({"name": "K", "target": "t1"}))
        .await;
    assert!(
        !err && text.starts_with("Pending: ") && text.contains("card_9"),
        "{text}"
    );

    *f.reply.lock().unwrap() =
        json!({"targets": [{"id": "t1", "label": "Vodafone Salerno L2TP", "kind": "vpn"}]});
    let (err, text) = h.call(&tok, "secret_targets", json!({})).await;
    assert!(
        !err && text.contains("t1")
            && text.contains("Vodafone Salerno L2TP")
            && text.contains("vpn"),
        "{text}"
    );
    let seen = f.seen.lock().unwrap();
    let last = seen.last().unwrap();
    assert_eq!(
        (last.0.as_str(), last.1.as_str()),
        ("GET", "/v1/secrets/targets")
    );
    assert_eq!(last.2["x-secretary-caller"], "mcp:grok-bot");
}

#[tokio::test]
async fn the_session_scopes_travel_with_the_call_for_the_signed_capabilities() {
    let (url, f) = fake(json!({"status": "done"})).await;
    let h = start_with(|cfg, _| cfg.backend_url = url).await;
    let tok = h.issue("grok-bot", "read,secrets");
    let (err, text) = h.call(&tok, "secret_deliver", json!({"name": "K", "target": "t1"})).await;
    assert!(!err, "{text}");
    let seen = f.seen.lock().unwrap();
    let scopes = seen[0].2["x-secretary-caller-scopes"].to_str().unwrap().to_owned();
    assert_eq!(scopes, "read,secrets");
}
