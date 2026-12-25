//! TC-C052: the service reads what the backend says about itself when it refuses (503), stands down
//! while it waits for someone else, says so in the page answers and on its own route, and tells the
//! owner once. One wiremock server plays the backend (and secretary-server for the notices).

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use common::*;
use secretary_instagram::store::FeedKind;
use serde_json::{json, Value};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Every `/api/v1/users/{u}/stories` refuses with this JSON: the backend's own words.
async fn refuse(server: &MockServer, body: Value) {
    Mock::given(method("GET"))
        .and(path_regex(r"/api/v1/users/[^/]+/stories"))
        .respond_with(ResponseTemplate::new(503).set_body_json(body))
        .mount(server)
        .await;
}

/// The same in plain text: an older backend that names no state.
async fn refuse_in_words(server: &MockServer, words: &str) {
    Mock::given(method("GET"))
        .and(path_regex(r"/api/v1/users/[^/]+/stories"))
        .respond_with(ResponseTemplate::new(503).set_body_string(words))
        .mount(server)
        .await;
}

async fn health(server: &MockServer, body: Value) {
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn asked(e: &Env, prefix: &str) -> usize {
    count(&e.server, prefix).await
}

/// `GET /v1/instagram/backend`: what the service knows the backend to be.
async fn backend(e: &Env) -> Value {
    let r = get(&e.app, "/v1/instagram/backend").await;
    assert_eq!(r.status, StatusCode::OK);
    r.json["data"].clone()
}

async fn stories(e: &Env, user: &str) -> Resp {
    get(&e.app, &format!("/v1/instagram/stories/{user}")).await
}

/// An account the pages answer from the store, with nothing waiting to be refreshed behind them: a
/// read costs no backend call, so the state is only ever what the test makes it.
async fn parked(e: &Env, user: &str) {
    let now = chrono::Utc::now().timestamp();
    let svc = &e.st.service;
    svc.store
        .update_profile(user, |d| {
            d.fetched_at = now;
            d.highlights_at = now;
            d.gone = true;
        });
    for kind in [FeedKind::Stories, FeedKind::Posts, FeedKind::Reels] {
        svc.store.update_feed(kind, user, |f| f.fetched_at = now);
    }
}

async fn notified(e: &Env) -> Vec<wiremock::Request> {
    e.server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == "/v1/notify")
        .collect()
}

async fn mount_notify(e: &Env) {
    Mock::given(method("POST"))
        .and(path("/v1/notify"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"status": "created"})))
        .mount(&e.server)
        .await;
}

// ---- the state the backend reports ----------------------------------------------------------------

#[tokio::test]
async fn a_refusal_names_the_state_and_the_minute_it_began() {
    for state in [
        "needs_account_check",
        "session_expired",
        "throttled",
        "no_session",
        "unknown",
    ] {
        let e = env().await;
        refuse(&e.server, json!({"state": state, "since": 1_700_000_000})).await;
        let r = stories(&e, "natgeo").await;
        assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{state}");
        assert_eq!(r.json["error"], "upstream_unavailable", "{state}");
        let b = backend(&e).await;
        assert_eq!(b["state"], state);
        assert_eq!(b["since"], 1_700_000_000, "{state} keeps the backend's own moment");
    }
}

#[tokio::test]
async fn a_refusal_that_dates_itself_in_words_is_understood_too() {
    for (words, state) in [
        (
            "challenge required: confirm the account in the Instagram app",
            "needs_account_check",
        ),
        ("Instagram session expired, please sign in again", "session_expired"),
        ("upstream unavailable for now", "unknown"),
    ] {
        let e = env().await;
        refuse_in_words(&e.server, words).await;
        assert_eq!(
            stories(&e, "natgeo").await.status,
            StatusCode::BAD_GATEWAY,
            "{words}"
        );
        let b = backend(&e).await;
        assert_eq!(b["state"], state, "{words}");
        assert!(b["since"].as_i64().unwrap() > 1_700_000_000, "{state}");
    }
}

/// A UTC date is as good a `since` as a number.
#[tokio::test]
async fn the_moment_it_began_may_be_a_date() {
    let e = env().await;
    refuse(
        &e.server,
        json!({"state": "session_expired", "since": "2026-12-20T09:00:00Z"}),
    )
    .await;
    stories(&e, "natgeo").await;
    assert_eq!(
        backend(&e).await,
        json!({"state": "session_expired", "since": 1_766_236_800})
    );
}

/// A `503` whose state field says `ok` is a backend that is well but refused this once: nothing is
/// remembered, and the ordinary policy of retrying a 5xx stands.
#[tokio::test]
async fn a_refusal_that_says_it_is_well_leaves_the_state_well() {
    let e = env_with(Opts {
        max_retries: 2,
        ..Default::default()
    })
    .await;
    refuse(&e.server, json!({"state": "ok", "since": 1_700_000_000})).await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(asked(&e, "/api/v1/users/").await, 3, "retried like any 5xx");
    let b = backend(&e).await;
    assert_eq!(b["state"], "ok");
    assert_ne!(b["since"], 1_700_000_000);
}

/// The refusal that is heard first keeps the ordinary retries, so a plain outage is still retried
/// (tests/service.rs's `upstream_5xx_is_retried_then_a_502`).
#[tokio::test]
async fn the_first_refusal_still_uses_the_usual_retries() {
    let e = env_with(Opts {
        max_retries: 2,
        ..Default::default()
    })
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/stories"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(asked(&e, "/api/v1/users/natgeo/stories").await, 3);
    assert_eq!(backend(&e).await["state"], "unknown");
}

// ---- standing down while it waits -----------------------------------------------------------------

/// Pages are answered from the store while the backend waits for someone else: a storm of them
/// costs one `GET /health` and no API call beyond the one that heard the refusal.
#[tokio::test]
async fn a_storm_of_pages_costs_one_health_ask_and_no_api_calls() {
    let e = env_with(Opts {
        max_retries: 2,
        health_interval: Duration::from_secs(3_600),
        ..Default::default()
    })
    .await;
    refuse(&e.server, json!({"state": "throttled", "since": 1_700_000_000})).await;
    health(&e.server, json!({"state": "throttled"})).await;
    for i in 0..12 {
        assert_eq!(
            stories(&e, &format!("u{i}")).await.status,
            StatusCode::BAD_GATEWAY
        );
    }
    assert_eq!(asked(&e, "/health").await, 1, "one ask stands for the whole minute");
    assert_eq!(
        asked(&e, "/api/v1/users/").await,
        1,
        "only the request that heard the refusal went"
    );
}

/// The cap is a rate, not a one-shot: the next interval asks again.
#[tokio::test]
async fn the_next_health_ask_comes_with_the_next_interval() {
    let e = env_with(Opts {
        health_interval: Duration::from_millis(30),
        ..Default::default()
    })
    .await;
    refuse(&e.server, json!({"state": "throttled", "since": 1})).await;
    health(&e.server, json!({"state": "throttled"})).await;
    stories(&e, "u0").await;
    stories(&e, "u1").await;
    assert_eq!(asked(&e, "/health").await, 1);
    tokio::time::sleep(Duration::from_millis(60)).await;
    stories(&e, "u2").await;
    assert_eq!(asked(&e, "/health").await, 2);
    assert_eq!(asked(&e, "/api/v1/users/").await, 1, "it is still not ready");
}

/// An older backend, which has no `/health` at all: a request is let through to try, but it spends
/// one attempt, not the whole retry budget, and the rest of the storm is held.
#[tokio::test]
async fn a_storm_on_an_old_backend_is_one_attempt_not_three() {
    let e = env_with(Opts {
        max_retries: 2,
        health_interval: Duration::from_secs(3_600),
        ..Default::default()
    })
    .await;
    refuse_in_words(&e.server, "busy").await;
    for i in 0..12 {
        stories(&e, &format!("u{i}")).await;
    }
    // 3 attempts for the request that found the outage, 1 for the one that got past the health ask,
    // none for the ten held behind it.
    assert_eq!(asked(&e, "/api/v1/users/").await, 4);
    assert_eq!(asked(&e, "/health").await, 1);
}

/// While health says the backend is not ready, nothing is sent to it at all.
#[tokio::test]
async fn a_request_is_held_while_health_says_the_backend_is_not_ready() {
    let e = env_with(Opts {
        max_retries: 2,
        health_interval: Duration::from_secs(3_600),
        ..Default::default()
    })
    .await;
    refuse(&e.server, json!({"state": "no_session", "since": 1})).await;
    health(&e.server, json!({"state": "no_session"})).await;
    assert_eq!(stories(&e, "a").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(stories(&e, "b").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(asked(&e, "/api/v1/users/").await, 1, "b never reached it");
    assert_eq!(asked(&e, "/health").await, 1);
    assert_eq!(backend(&e).await["state"], "no_session");
}

/// And it goes again the moment health says ready.
#[tokio::test]
async fn requests_resume_when_health_says_the_backend_is_ready() {
    let e = env_with(Opts {
        max_retries: 2,
        health_interval: Duration::from_secs(3_600),
        ..Default::default()
    })
    .await;
    refuse(&e.server, json!({"state": "no_session", "since": 1})).await;
    health(&e.server, json!({"state": "ok"})).await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(backend(&e).await["state"], "no_session");
    mount_json(
        &e.server,
        "/api/v1/users/ready/stories",
        page(vec![], None),
    )
    .await;
    assert_eq!(stories(&e, "ready").await.status, StatusCode::OK);
    assert_eq!(asked(&e, "/api/v1/users/ready/stories").await, 1);
    assert_eq!(backend(&e).await["state"], "ok");
}

/// A backend that answers again ends the stretch on its own: the success is the news.
#[tokio::test]
async fn an_answer_sets_the_state_back_to_ok() {
    let e = env().await;
    refuse(&e.server, json!({"state": "session_expired", "since": 1})).await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(backend(&e).await["state"], "session_expired");
    mount_json(
        &e.server,
        "/api/v1/users/back/stories",
        page(vec![], None),
    )
    .await;
    assert_eq!(stories(&e, "back").await.status, StatusCode::OK);
    assert_eq!(backend(&e).await["state"], "ok");
    assert!(backend(&e).await["since"].as_i64().unwrap() > 1_700_000_000);
}

// ---- what the apps are told ----------------------------------------------------------------------

#[tokio::test]
async fn the_state_route_is_for_the_owner_only() {
    let e = env().await;
    for gw in [None, Some("wrong"), Some("")] {
        let r = send(&e.app, "GET", "/v1/instagram/backend", gw, None, &[]).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{gw:?}");
        assert_eq!(r.json["error"], "unauthorized");
    }
    assert_eq!(asked(&e, "/api/v1/").await, 0, "the mock backend was not touched");
    let b = backend(&e).await;
    assert_eq!(b["state"], "ok");
    assert!(b["since"].as_i64().unwrap() > 1_700_000_000);
    assert_eq!(b.as_object().unwrap().len(), 2, "state and since, nothing else: {b}");
}

#[tokio::test]
async fn a_page_answer_carries_the_state_only_while_it_is_not_ok() {
    let e = env().await;
    parked(&e, "natgeo").await;
    let well = stories(&e, "natgeo").await;
    assert_eq!(well.status, StatusCode::OK);
    assert_eq!(
        well.json["data"]["backend"],
        Value::Null,
        "a well backend's answer is what it always was"
    );

    // Another account is refused in the name of its owner.
    refuse(&e.server, json!({"state": "needs_account_check", "since": 1_700_000_000})).await;
    assert_eq!(stories(&e, "hold").await.status, StatusCode::BAD_GATEWAY);
    let seen = stories(&e, "natgeo").await;
    assert_eq!(seen.status, StatusCode::OK);
    assert_eq!(
        seen.json["data"]["backend"],
        json!({"state": "needs_account_check", "since": 1_700_000_000})
    );
    // The other keys of the answer are where they were.
    assert_eq!(seen.json["data"]["items"], json!([]));
    assert_eq!(seen.json["data"]["nextCursor"], Value::Null);
    // Badges keep their shape: only the answers that wait grew a field.
    assert_eq!(
        get(&e.app, "/v1/instagram/badges").await.json["data"],
        json!({"total": 0, "accounts": {}})
    );
}

#[tokio::test]
async fn the_profile_answer_carries_it_too_and_the_field_goes_with_the_state() {
    let e = env().await;
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", bundle()).await;
    // Once the refresh behind the first answer is over, nothing else is running that could clear
    // the state under the test.
    settled(&e.app, "natgeo").await;
    parked(&e, "natgeo").await;
    refuse(&e.server, json!({"state": "session_expired", "since": 1_700_000_000})).await;
    assert_eq!(stories(&e, "hold").await.status, StatusCode::BAD_GATEWAY);

    let b = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(b.status, StatusCode::OK);
    assert_eq!(b.json["data"]["backend"]["state"], "session_expired");
    assert_eq!(
        b.json["data"]["posts"]["backend"]["state"],
        "session_expired",
        "the page inside the bundle says it too"
    );

    // It answers again: the state is well and the answers lose the field.
    mount_json(
        &e.server,
        "/api/v1/users/back/stories",
        page(vec![], None),
    )
    .await;
    assert_eq!(stories(&e, "back").await.status, StatusCode::OK);
    assert_eq!(backend(&e).await["state"], "ok");
    assert_eq!(
        stories(&e, "natgeo").await.json["data"]["backend"],
        Value::Null
    );
}

// ---- telling the owner once ----------------------------------------------------------------------

#[tokio::test]
async fn the_owner_hears_once_after_ten_minutes_and_once_more_when_it_ends() {
    // The health ask is not what this test is about: let every request through to the mock backend.
    let e = env_with(Opts {
        health_interval: Duration::ZERO,
        ..Default::default()
    })
    .await;
    mount_notify(&e).await;
    let ago = chrono::Utc::now().timestamp() - 660;
    refuse(&e.server, json!({"state": "needs_account_check", "since": ago})).await;
    let svc = &e.st.service;
    // Nothing has been heard yet, so there is nothing to tell.
    svc.watch_tick().await;
    assert_eq!(svc.watch.notices().len(), 0);
    assert_eq!(notified(&e).await.len(), 0);

    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    svc.watch_tick().await;
    let sent = notified(&e).await;
    assert_eq!(sent.len(), 1, "one notice for the stretch");
    let body: Value = serde_json::from_slice(&sent[0].body).unwrap();
    assert_eq!(
        body["body"],
        "Instagram asks you to confirm the account in the Instagram app"
    );
    assert_eq!(body["route"], "/instagram");
    assert_eq!(body["dedupKey"], format!("instagram:backend:needs_account_check:{ago}"));

    // It keeps refusing: nothing more is queued, however many passes go by.
    for _ in 0..3 {
        stories(&e, "natgeo").await;
        svc.watch_tick().await;
    }
    assert_eq!(notified(&e).await.len(), 1);
    assert_eq!(svc.watch.notices().len(), 0, "and the queue is empty again");

    // When it answers again, one more: the stretch is over.
    mount_json(
        &e.server,
        "/api/v1/users/back/stories",
        page(vec![], None),
    )
    .await;
    assert_eq!(stories(&e, "back").await.status, StatusCode::OK);
    svc.watch_tick().await;
    let sent = notified(&e).await;
    assert_eq!(sent.len(), 2);
    let body: Value = serde_json::from_slice(&sent[1].body).unwrap();
    assert_eq!(body["body"], "Instagram is refreshing again");
    svc.watch_tick().await;
    svc.watch_tick().await;
    assert_eq!(notified(&e).await.len(), 2, "and no repeat");
}

/// A refusal that clears in a minute is not the owner's business.
#[tokio::test]
async fn a_refusal_that_passes_quickly_says_nothing_to_the_owner() {
    let e = env().await;
    mount_notify(&e).await;
    let now = chrono::Utc::now().timestamp();
    refuse(&e.server, json!({"state": "session_expired", "since": now - 60})).await;
    let svc = &e.st.service;
    stories(&e, "natgeo").await;
    svc.watch_tick().await;
    assert_eq!(notified(&e).await.len(), 0, "a minute is not ten");
    assert_eq!(svc.watch.notices().len(), 0, "it is not even queued");
}

/// The states that are not the owner's doing are in the answers, not in his notifications.
#[tokio::test]
async fn a_throttled_backend_sends_the_owner_nothing() {
    let ago = chrono::Utc::now().timestamp() - 4 * 3_600;
    for state in ["throttled", "no_session", "unknown"] {
        let e = env().await;
        mount_notify(&e).await;
        refuse(&e.server, json!({"state": state, "since": ago})).await;
        stories(&e, "natgeo").await;
        let svc = &e.st.service;
        svc.watch_tick().await;
        svc.watch_tick().await;
        assert_eq!(notified(&e).await.len(), 0, "{state}");
        assert_eq!(svc.watch.notices().len(), 0, "{state}");
    }
}
