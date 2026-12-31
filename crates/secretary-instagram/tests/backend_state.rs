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

/// The same refusal, answered at most `n` times and then forgotten. What one account is answered by is
/// not a matter of mounting the narrower mock afterwards: `wiremock` 0.6.5 sorts its mocks by priority
/// and, at the equal default priority, by insertion order, so the refusal mounted *first* keeps answering
/// a request another mock was mounted for later. A test that goes on to give one account a different
/// answer therefore replaces the refusal — spends it — instead of stacking an answer under it
/// (TC-C052, N6(a)).
async fn refuse_n(server: &MockServer, body: Value, n: u64) {
    Mock::given(method("GET"))
        .and(path_regex(r"/api/v1/users/[^/]+/stories"))
        .respond_with(ResponseTemplate::new(503).set_body_json(body))
        .up_to_n_times(n)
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
    svc.store.update_profile(user, |d| {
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
        // An in-range stamp (a few minutes ago): the backend's own moment is kept verbatim.
        let since = chrono::Utc::now().timestamp() - 300;
        refuse(&e.server, json!({"state": state, "since": since})).await;
        let r = stories(&e, "natgeo").await;
        assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{state}");
        assert_eq!(r.json["error"], "upstream_unavailable", "{state}");
        let b = backend(&e).await;
        assert_eq!(b["state"], state);
        assert_eq!(b["since"], since, "{state} keeps the backend's own moment");
    }
}

#[tokio::test]
async fn a_refusal_that_dates_itself_in_words_is_understood_too() {
    for (words, state) in [
        (
            "challenge required: confirm the account in the Instagram app",
            "needs_account_check",
        ),
        (
            "Instagram session expired, please sign in again",
            "session_expired",
        ),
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

/// A UTC date is as good a `since` as a number. The stamp is an age off the clock rather than a date
/// on the calendar: the clamp of finding 8 starts rewriting anything older than thirty days, so a
/// literal would pass until the day it rolls out of the window and fail from then on with no code
/// having changed (TC-C052, N3).
#[tokio::test]
async fn the_moment_it_began_may_be_a_date() {
    let e = env().await;
    let then = chrono::Utc::now().timestamp() - 1_800;
    let stamp = chrono::DateTime::from_timestamp(then, 0)
        .unwrap()
        .to_rfc3339();
    refuse(
        &e.server,
        json!({"state": "session_expired", "since": stamp}),
    )
    .await;
    stories(&e, "natgeo").await;
    assert_eq!(
        backend(&e).await,
        // `catch_up` joined this answer in the round about catching the backlog up (TC-C052, fix 5);
        // nothing is watched here, so it is none. `noticesConfigured` joined it with TC-C070, and this
        // environment has a destination: `env()` writes a token file and sets the url, which is all the
        // flag reads.
        json!({"state": "session_expired", "since": then, "catch_up": 0,
               "noticesConfigured": true}),
        "the date it sent is read back as the seconds it names: {stamp}"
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
    refuse(
        &e.server,
        json!({"state": "throttled", "since": 1_700_000_000}),
    )
    .await;
    health(&e.server, json!({"state": "throttled"})).await;
    for i in 0..12 {
        assert_eq!(
            stories(&e, &format!("u{i}")).await.status,
            StatusCode::BAD_GATEWAY
        );
    }
    assert_eq!(
        asked(&e, "/health").await,
        1,
        "one ask stands for the whole minute"
    );
    assert_eq!(
        asked(&e, "/api/v1/users/").await,
        1,
        "only the request that heard the refusal went"
    );
}

/// The same count on the two states the rule was written for. The storm above runs on `throttled`,
/// which sends the owner no notice: what he is asked to act on is a backend waiting for its holder or for
/// a sign-in, and there the rule is the same — no page reaches the backend, and one `GET /health` per
/// minute however many come in (TC-C052, N6(b)).
#[tokio::test]
async fn a_storm_while_it_waits_for_the_holder_costs_one_health_ask_and_no_api_calls() {
    for state in ["needs_account_check", "session_expired"] {
        let e = env_with(Opts {
            max_retries: 2,
            health_interval: Duration::from_secs(3_600),
            ..Default::default()
        })
        .await;
        // The refusal on the account that finds the outage, health naming the same thing for the rest,
        // and the two on paths that cannot be confused for each other.
        Mock::given(method("GET"))
            .and(path("/api/v1/users/first/stories"))
            .respond_with(
                ResponseTemplate::new(503)
                    .set_body_json(json!({"state": state, "since": 1_700_000_000})),
            )
            .mount(&e.server)
            .await;
        health(&e.server, json!({"state": state})).await;
        assert_eq!(stories(&e, "first").await.status, StatusCode::BAD_GATEWAY);
        for i in 0..12 {
            assert_eq!(
                stories(&e, &format!("u{i}")).await.status,
                StatusCode::BAD_GATEWAY,
                "{state}"
            );
        }
        assert_eq!(
            asked(&e, "/health").await,
            1,
            "{state}: one ask for the minute"
        );
        assert_eq!(
            asked(&e, "/api/v1/users/").await,
            1,
            "{state}: no page reached the backend"
        );
        assert_eq!(backend(&e).await["state"], state);
    }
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
    assert_eq!(
        asked(&e, "/api/v1/users/").await,
        1,
        "it is still not ready"
    );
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
    parked(&e, "natgeo").await;
    // One refusal, and that is the end of it: the answer mounted for `ready` below is the mock that
    // has to hold, whichever order the fake server matches them in.
    refuse_n(&e.server, json!({"state": "no_session", "since": 1}), 1).await;
    health(&e.server, json!({"state": "ok"})).await;
    // A refusal from another account puts the backend in `no_session`.
    assert_eq!(stories(&e, "hold").await.status, StatusCode::BAD_GATEWAY);
    // A parked page reads the remembered state without spending the health slot.
    assert_eq!(
        stories(&e, "natgeo").await.json["data"]["backend"]["state"],
        "no_session"
    );
    // The next request asks health once, hears `ok`, and goes.
    mount_json(&e.server, "/api/v1/users/ready/stories", page(vec![], None)).await;
    assert_eq!(stories(&e, "ready").await.status, StatusCode::OK);
    assert_eq!(asked(&e, "/api/v1/users/ready/stories").await, 1);
    assert_eq!(backend(&e).await["state"], "ok");
}

/// A backend that answers again ends the stretch on its own: the success is the news.
#[tokio::test]
async fn an_answer_sets_the_state_back_to_ok() {
    let e = env().await;
    // The refusal is what the first request meets; after that it is spent, and the answer mounted for
    // `back` is the only mock left for a stories path.
    refuse_n(
        &e.server,
        json!({"state": "session_expired", "since": 1}),
        1,
    )
    .await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(backend(&e).await["state"], "session_expired");
    mount_json(&e.server, "/api/v1/users/back/stories", page(vec![], None)).await;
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
    assert_eq!(
        asked(&e, "/api/v1/").await,
        0,
        "the mock backend was not touched"
    );
    let b = backend(&e).await;
    assert_eq!(b["state"], "ok");
    assert!(b["since"].as_i64().unwrap() > 1_700_000_000);
    // Four fields, and still no fifth: `catch_up` is the watch's backlog this route gained (TC-C052,
    // fix 5), which the banner does not read, and `noticesConfigured` is TC-C070's — a plain boolean, so
    // the answer says whether anything can reach him without naming where it would go.
    assert_eq!(b["catch_up"], 0, "nothing is watched here");
    assert_eq!(
        b["noticesConfigured"],
        json!(true),
        "a boolean, and this service has a destination: {b}"
    );
    assert_eq!(
        b.as_object().unwrap().len(),
        4,
        "state, since, catch_up and noticesConfigured, nothing else: {b}"
    );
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

    // Another account is refused in the name of its owner. An in-range stamp so the page carries it
    // verbatim (finding 8 would clamp an absurd one).
    let since = chrono::Utc::now().timestamp() - 300;
    refuse(
        &e.server,
        json!({"state": "needs_account_check", "since": since}),
    )
    .await;
    assert_eq!(stories(&e, "hold").await.status, StatusCode::BAD_GATEWAY);
    let seen = stories(&e, "natgeo").await;
    assert_eq!(seen.status, StatusCode::OK);
    assert_eq!(
        seen.json["data"]["backend"],
        json!({"state": "needs_account_check", "since": since})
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
    // The one refusal that puts the backend in `session_expired`; spent after it, so the answer mounted
    // for `back` below is what the fake server has to offer that request.
    refuse_n(
        &e.server,
        json!({"state": "session_expired", "since": 1_700_000_000}),
        1,
    )
    .await;
    assert_eq!(stories(&e, "hold").await.status, StatusCode::BAD_GATEWAY);

    let b = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(b.status, StatusCode::OK);
    assert_eq!(b.json["data"]["backend"]["state"], "session_expired");
    assert_eq!(
        b.json["data"]["posts"]["backend"]["state"], "session_expired",
        "the page inside the bundle says it too"
    );

    // It answers again: the state is well and the answers lose the field.
    mount_json(&e.server, "/api/v1/users/back/stories", page(vec![], None)).await;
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
    // It keeps refusing for the stretch — four requests: the one that finds the outage and the three
    // "nothing more is told" passes. Then it is spent, because the answer mounted for `back` at the end
    // has to be the one that holds, whatever order the fake server matches its mocks in.
    refuse_n(
        &e.server,
        json!({"state": "needs_account_check", "since": ago}),
        4,
    )
    .await;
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
    assert_eq!(
        body["dedupKey"],
        format!("instagram:backend:needs_account_check:{ago}")
    );

    // It keeps refusing: nothing more is queued, however many passes go by.
    for _ in 0..3 {
        stories(&e, "natgeo").await;
        svc.watch_tick().await;
    }
    assert_eq!(notified(&e).await.len(), 1);
    assert_eq!(svc.watch.notices().len(), 0, "and the queue is empty again");

    // When it answers again, one more: the stretch is over.
    mount_json(&e.server, "/api/v1/users/back/stories", page(vec![], None)).await;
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
    refuse(
        &e.server,
        json!({"state": "session_expired", "since": now - 60}),
    )
    .await;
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

// ---- told means delivered (TC-C070) -------------------------------------------------------------------

/// A delivery that fails does not count: the notice stays owed, is asked again with the next pass, and
/// only once it lands is the end of the stretch his too (TC-C070).
#[tokio::test]
async fn a_notice_that_cannot_be_delivered_is_tried_again() {
    let e = env_with(Opts {
        health_interval: Duration::ZERO,
        ..Default::default()
    })
    .await;
    let svc = &e.st.service;
    let ago = chrono::Utc::now().timestamp() - 700;
    // The backend refuses once — the outage is found — and secretary-server answers `500` twice. Those
    // two asks are mounted first, so they take them, and the `201` under it is what the third meets.
    refuse_n(
        &e.server,
        json!({"state": "needs_account_check", "since": ago}),
        1,
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/v1/notify"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(2)
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    // Two passes: queued once, asked twice, and still in the queue.
    svc.watch_tick().await;
    svc.watch_tick().await;
    assert_eq!(asked(&e, "/v1/notify").await, 2, "tried again, not dropped");
    assert_eq!(svc.watch.notices().len(), 1, "and still owed");
    // The answer that succeeds: it lands, and from here the queue is empty.
    mount_notify(&e).await;
    svc.watch_tick().await;
    assert_eq!(
        svc.watch.notices().len(),
        0,
        "delivered, so it stops being owed"
    );
    svc.watch_tick().await;
    svc.watch_tick().await;
    assert_eq!(
        asked(&e, "/v1/notify").await,
        3,
        "and never a second delivery"
    );
    // Only now is the end of the stretch his too.
    mount_json(&e.server, "/api/v1/users/back/stories", page(vec![], None)).await;
    assert_eq!(stories(&e, "back").await.status, StatusCode::OK);
    svc.watch_tick().await;
    let sent = notified(&e).await;
    assert_eq!(sent.len(), 4);
    let body: Value = serde_json::from_slice(&sent[3].body).unwrap();
    assert_eq!(body["body"], "Instagram is refreshing again");
}

/// With no destination the episode is not told and the notice is not dropped: it stands in the queue,
/// retried with every pass, and the backend answer says what is wrong (PLUG-13, TC-C070).
#[tokio::test]
async fn a_service_with_no_destination_keeps_the_notice_owed_and_says_so() {
    let e = env_with(Opts {
        notify: false,
        ..Default::default()
    })
    .await;
    let b = backend(&e).await;
    assert_eq!(b["noticesConfigured"], json!(false));
    let words = serde_json::to_string(&b).unwrap();
    assert!(
        !words.contains("http") && !words.contains("svc_"),
        "{words}"
    );
    let svc = &e.st.service;
    let ago = chrono::Utc::now().timestamp() - 700;
    refuse(
        &e.server,
        json!({"state": "needs_account_check", "since": ago}),
    )
    .await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    svc.watch_tick().await;
    assert_eq!(svc.watch.notices().len(), 1, "queued, not dropped");
    for _ in 0..3 {
        svc.watch_tick().await;
    }
    assert_eq!(
        svc.watch.notices().len(),
        1,
        "and still owed after every retry"
    );
    assert_eq!(asked(&e, "/v1/notify").await, 0, "with nothing sent");
    // A service that does have a destination says `true`, and still names nothing of it.
    let wired = env().await;
    mount_notify(&wired).await;
    let b = backend(&wired).await;
    assert_eq!(b["noticesConfigured"], json!(true));
    let words = serde_json::to_string(&b).unwrap();
    assert!(
        !words.contains("http") && !words.contains("svc_"),
        "{words}"
    );
}

// ---- a notice that outlived its stretch (TC-C070) -------------------------------------------------------

/// A stretch that ends with its notice still owed, because the gateway was away the whole time: he is
/// not asked to confirm an account that has been checked, and the end of a stretch he was never told
/// about is not news either. Both go unsaid, and the queue is empty afterwards (TC-C070).
#[tokio::test]
async fn a_notice_of_a_stretch_that_ended_without_a_delivery_is_not_sent_late() {
    let e = env_with(Opts {
        health_interval: Duration::ZERO,
        ..Default::default()
    })
    .await;
    let svc = &e.st.service;
    let ago = chrono::Utc::now().timestamp() - 700;
    refuse_n(
        &e.server,
        json!({"state": "needs_account_check", "since": ago}),
        1,
    )
    .await;
    // Every notice this service tries is refused, so nothing is ever delivered.
    Mock::given(method("POST"))
        .and(path("/v1/notify"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    svc.watch_tick().await;
    assert_eq!(svc.watch.notices().len(), 1, "queued, and owed");
    svc.watch_tick().await;
    assert_eq!(
        asked(&e, "/v1/notify").await,
        2,
        "tried twice, refused both"
    );
    // The stretch ends: the backend answers a page well again.
    mount_json(&e.server, "/api/v1/users/back/stories", page(vec![], None)).await;
    assert_eq!(stories(&e, "back").await.status, StatusCode::OK);
    svc.watch_tick().await;
    assert!(
        svc.watch.notices().is_empty(),
        "the notice of a stretch that is over is not kept to send later"
    );
    assert_eq!(
        asked(&e, "/v1/notify").await,
        2,
        "it was never delivered, and neither was the recovery beside it: a third ask would be one of \
         them, and every notice this service has queued was refused twice already"
    );
    // A further pass finds nothing to bring back, and a new stretch is still owed its own notice.
    svc.watch_tick().await;
    assert!(svc.watch.notices().is_empty(), "and it does not come back");
    refuse(&e.server, json!({"state": "session_expired", "since": ago})).await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    svc.watch_tick().await;
    let owed = svc.watch.notices();
    assert_eq!(owed.len(), 1, "the new stretch owes its own notice");
    assert_eq!(owed[0].text, "The Instagram sign-in expired");
    assert!(
        owed[0]
            .key
            .starts_with("instagram:backend:session_expired:"),
        "{}",
        owed[0].key
    );
}

// ---- the fixes from the review -------------------------------------------------------------------

/// A restart in the middle of an outage must not send "Instagram is refreshing again" when nothing
/// recovered: the remembered stretch was already told, and the fresh process has heard nothing yet
/// (finding 4).
#[tokio::test]
async fn a_restart_during_an_outage_does_not_claim_a_recovery() {
    let e = env().await;
    let svc = &e.st.service;
    // The stretch the previous process already told him about, as it sits in watch.json. `/v1/notify`
    // is left unmounted so the send fails and the notice stays in the queue to be looked at.
    let t = chrono::Utc::now().timestamp();
    let ago = t - 700;
    assert!(svc
        .watch
        .note_backend("needs_account_check", ago, t)
        .is_some());
    let q = svc.watch.notices();
    assert_eq!(q.len(), 1);
    assert_eq!(
        q[0].text,
        "Instagram asks you to confirm the account in the Instagram app"
    );

    // The first warmer pass of the restarted process: its backend state is the untouched `ok`, with
    // nothing heard from the backend yet. It must not read that default as the recovery it owed.
    svc.watch_tick().await;
    let q = svc.watch.notices();
    assert_eq!(
        q.len(),
        1,
        "an unheard `ok` must not queue a false recovery (finding 4)"
    );
    assert!(
        q.iter().all(|n| n.text != "Instagram is refreshing again"),
        "no recovery notice before the backend has been heard"
    );

    // Once the backend is actually heard, and it still refuses, the same stretch is not told twice.
    refuse(
        &e.server,
        json!({"state": "needs_account_check", "since": ago}),
    )
    .await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    svc.watch_tick().await;
    assert_eq!(
        svc.watch.notices().len(),
        1,
        "the stretch is not told twice across a restart"
    );
}

/// A restart inside an outage the owner was already told about, then an answer that names no state —
/// a 404 for a handle that is not an account (TC-C052, finding 2). Round 4 made "the backend answered"
/// end the fresh-process probe; round 6 keeps that, but a bare answer must not *also* end the outage as
/// a recovery. Two flags now: `seen` ("the backend named a state") is what the owner notices read, and
/// `reached` ("something came back") is what the probe stops on. So no "Instagram is refreshing again"
/// here, and when the backend next names the very stretch he was told about, it is not told a second time.
/// `/v1/notify` is left unmounted so a send fails and any notice stays in the queue to be looked at.
#[tokio::test]
async fn a_nameless_answer_after_a_restart_says_nothing_to_the_owner() {
    let e = env().await;
    let svc = &e.st.service;
    // The outage the previous process already told him about, still open (same since, `told` kept, its
    // notice settled out of the queue so only a genuinely new one could add back to it).
    let t = chrono::Utc::now().timestamp();
    let ago = t - 700;
    assert!(svc
        .watch
        .note_backend("needs_account_check", ago, t)
        .is_some());
    let key = svc.watch.notices()[0].key.clone();
    svc.watch.settle_notice(&key, t);
    assert!(svc.watch.notices().is_empty());

    // The restarted process's first contact names nothing: a handle that is not an account answers 404,
    // and the service passes that 404 through (`UpstreamError::Status(404)` -> `NotFound`). What matters
    // for finding 2 is only that the answer reached the backend, so `mark_heard` set `reached` while the
    // 404 body named no state and left `seen` clear — not that the caller sees 404 or 502.
    Mock::given(method("GET"))
        .and(path("/api/v1/users/ghost/stories"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "not found"})))
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "ghost").await.status, StatusCode::NOT_FOUND);

    // A warmer pass: contact was made, but no state was named — that is not the recovery the owner owed.
    svc.watch_tick().await;
    assert!(
        svc.watch
            .notices()
            .iter()
            .all(|n| n.text != "Instagram is refreshing again"),
        "an answer that names no state is not a recovery (finding 2)"
    );

    // When the backend next names the very stretch the owner was told about, he is not told a second time.
    refuse(
        &e.server,
        json!({"state": "needs_account_check", "since": ago}),
    )
    .await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    svc.watch_tick().await;
    assert!(
        svc.watch.notices().is_empty(),
        "the same stretch is not told twice across a restart"
    );
    assert_eq!(
        notified(&e).await.len(),
        0,
        "nothing new was pushed to the owner"
    );
}

/// The other half of a restart in an outage: what the apps are *shown*. `GET /backend` answers the
/// remembered state, and a fresh process remembers `ok` because it has heard nothing — so the banner
/// disappears and only some page's refusal brings it back. A warmer pass asks the capped health before
/// it reports anything, and then the answer is the backend's and not this process's default
/// (TC-C052, N5).
#[tokio::test]
async fn a_warmer_pass_asks_before_a_fresh_process_says_ok() {
    let e = env().await;
    let svc = &e.st.service;
    // The backend waits for its holder and says so on `/health`. No page is requested from here, and
    // the stretch is young enough that the owner is owed no notice by it.
    let since = chrono::Utc::now().timestamp() - 60;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_json(json!({"state": "needs_account_check", "since": since})),
        )
        .mount(&e.server)
        .await;
    svc.watch_tick().await;
    let b = backend(&e).await;
    assert_eq!(
        b["state"], "needs_account_check",
        "the pass earned the answer it gives (N5)"
    );
    assert_eq!(b["since"], since, "and it kept the backend's own moment");
    assert_eq!(
        asked(&e, "/api/v1/users/").await,
        0,
        "it asked health, not the backend"
    );
    assert_eq!(
        asked(&e, "/health").await,
        1,
        "and once is the whole interval's share"
    );
}

/// A whole warmer pass, once the backend has said its piece: it folds the same state in, has nothing
/// to send and drops nothing, so the file the owner's list lives in keeps its inode instead of being
/// durably rewritten every ≤30 s (TC-C052, N4 — the finding 9 fix stopped at `note_backend`).
#[tokio::test]
async fn a_quiet_warmer_pass_writes_no_watch_file() {
    use std::os::unix::fs::MetadataExt;
    let e = env().await;
    mount_notify(&e).await;
    let svc = &e.st.service;
    let p = e.dir.path().join("state").join("watch.json");
    // A stretch the owner is owed a notice for: this pass queues it, sends it and settles it, and each
    // of those is a real change to the file.
    let since = chrono::Utc::now().timestamp() - 700;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/wait/stories"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_json(json!({"state": "needs_account_check", "since": since})),
        )
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "wait").await.status, StatusCode::BAD_GATEWAY);
    svc.watch_tick().await;
    assert_eq!(notified(&e).await.len(), 1, "the notice went out");
    assert_eq!(svc.watch.notices().len(), 0, "and settled");
    let ino = std::fs::metadata(&p).unwrap().ino();
    // The passes that follow change nothing: the same state folded in, an empty queue to drop from.
    for _ in 0..3 {
        svc.watch_tick().await;
    }
    assert_eq!(
        std::fs::metadata(&p).unwrap().ino(),
        ino,
        "a pass that changes nothing writes no watch.json (N4)"
    );
}

/// A `/health` that reports its problem with a non-2xx status is honoured: the service keeps holding
/// requests instead of sending one real API call every minute at a backend that asked for a check
/// (finding 5).
#[tokio::test]
async fn a_health_that_answers_non_2xx_but_names_the_state_is_honoured() {
    let e = env_with(Opts {
        health_interval: Duration::from_millis(20),
        ..Default::default()
    })
    .await;
    refuse(
        &e.server,
        json!({"state": "needs_account_check", "since": 1}),
    )
    .await;
    // A degraded backend names its problem on `/health` with a 503, the shape the brief describes.
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(
            ResponseTemplate::new(503).set_body_json(json!({"state": "needs_account_check"})),
        )
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "a").await.status, StatusCode::BAD_GATEWAY);
    // Across several health intervals a storm of pages still costs no API call: health keeps naming
    // the problem, so the gate stays shut.
    for i in 0..4 {
        stories(&e, &format!("u{i}")).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        asked(&e, "/api/v1/users/").await,
        1,
        "only the request that found the outage went"
    );
    assert_eq!(backend(&e).await["state"], "needs_account_check");
}

/// `GET /backend` is polled every minute, but it was never itself a health ask; the remembered state
/// was only ever re-evaluated by page traffic. When it is not `ok`, the route asks the capped health
/// so a recovery is learned here rather than only when a store entry goes stale (finding 6).
#[tokio::test]
async fn the_backend_route_re_asks_health_so_a_recovery_is_learned_without_traffic() {
    let e = env_with(Opts {
        health_interval: Duration::from_millis(30),
        ..Default::default()
    })
    .await;
    // A refusal sets the remembered state; there is no `/health` to ask yet, so it stands.
    refuse(&e.server, json!({"state": "no_session", "since": 1})).await;
    assert_eq!(stories(&e, "natgeo").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(backend(&e).await["state"], "no_session");
    // The backend can refresh again. No page is requested from here — only the minute-poll runs — yet
    // the next `/backend` asks health and learns the recovery on its own.
    health(&e.server, json!({"state": "ok"})).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        backend(&e).await["state"],
        "ok",
        "GET /backend re-checks health (finding 6)"
    );
}

/// The `GET /backend` poll that learned nothing leaves the minute it claimed to the owner's pages:
/// with a `/health` that names no state, the page behind it still gets its one probe per interval, so
/// a recovery is heard on the next visit instead of never (TC-C052, N1).
#[tokio::test]
async fn the_minute_poll_leaves_the_health_probe_to_the_pages() {
    let e = env_with(Opts {
        health_interval: Duration::from_secs(3_600),
        ..Default::default()
    })
    .await;
    // An older backend: it refuses in words, and its `/health` names no state (there is no route).
    Mock::given(method("GET"))
        .and(path("/api/v1/users/wait/stories"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_string("challenge required: confirm the account in the Instagram app"),
        )
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "wait").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(backend(&e).await["state"], "needs_account_check");
    assert_eq!(asked(&e, "/health").await, 1, "the poll asked once");
    // The holder confirms the account in the Instagram app. Nothing but the minute-poll has run since
    // the refusal, so it is his next page that has to find it out — with the ask the poll left.
    mount_json(&e.server, "/api/v1/users/after/stories", page(vec![], None)).await;
    assert_eq!(
        stories(&e, "after").await.status,
        StatusCode::OK,
        "the page got the health probe the poll did not need (N1)"
    );
    assert_eq!(asked(&e, "/api/v1/users/after/stories").await, 1);
    assert_eq!(backend(&e).await["state"], "ok");
}

/// A `429` that arrives during a not-ok stretch keeps its contract: the app gets `rate_limited` with a
/// `Retry-After` (and the block is set), not a bare `502` that lets the next request go straight out
/// (finding 7).
#[tokio::test]
async fn a_429_during_a_not_ok_stretch_is_still_a_rate_limit() {
    let e = env_with(Opts {
        health_interval: Duration::from_millis(20),
        ..Default::default()
    })
    .await;
    // A wordless 503 puts the backend in `unknown`; with no readable `/health`, one request per
    // interval is let through to try. Three answers: the ordinary retries of the request that finds the
    // outage, and then it is spent so the `429` mounted for `b` is the mock that answers `b`.
    Mock::given(method("GET"))
        .and(path_regex(r"/api/v1/users/[^/]+/stories"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(3)
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "a").await.status, StatusCode::BAD_GATEWAY);
    // The next request the gate lets through is answered `429` with a `Retry-After`; the wait past the
    // health interval is what re-arms the slot the request behind `a` spent.
    Mock::given(method("GET"))
        .and(path("/api/v1/users/b/stories"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "120")
                .set_body_json(json!({"message": "slow down"})),
        )
        .mount(&e.server)
        .await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    let r = stories(&e, "b").await;
    assert_eq!(
        r.status,
        StatusCode::TOO_MANY_REQUESTS,
        "the 429 is not swallowed into a 502"
    );
    assert_eq!(r.json["error"], "rate_limited");
    assert_eq!(
        r.headers
            .get("retry-after")
            .map(|v| v.to_str().unwrap().to_string()),
        Some("120".into()),
        "the block the backend asked for is passed on"
    );
}

/// The same, with a `Retry-After` short enough for the retry loop to sit out: during a stretch the
/// service is standing down, the request the gate let out is still one call. Retrying it here would be
/// three real requests a minute at a backend that said "waiting for my holder", and the owner would
/// wait out each `Retry-After` inside his own request (TC-C052, N2).
#[tokio::test]
async fn a_429_inside_the_retry_cap_while_it_waits_is_one_request() {
    let e = env_with(Opts {
        max_retries: 2,
        health_interval: Duration::from_millis(20),
        ..Default::default()
    })
    .await;
    // A refusal on its own path puts the backend in a state the owner has to deal with.
    Mock::given(method("GET"))
        .and(path("/api/v1/users/wait/stories"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_json(json!({"state": "needs_account_check", "since": 1})),
        )
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "wait").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(asked(&e, "/api/v1/users/wait/stories").await, 1);
    // The next request the gate lets through meets a `429` whose wait (1 s) is inside the 5 s cap of
    // this config, so the retry loop would happily sit it out.
    Mock::given(method("GET"))
        .and(path("/api/v1/users/late/stories"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "1")
                .set_body_json(json!({"message": "slow down"})),
        )
        .mount(&e.server)
        .await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    let r = stories(&e, "late").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.json["error"], "rate_limited");
    assert_eq!(
        r.json["retryAfter"], 1,
        "the contract of a 429 stands (finding 7)"
    );
    assert_eq!(
        asked(&e, "/api/v1/users/late/stories").await,
        1,
        "one attempt at a standing-down backend, not the whole budget (N2)"
    );
    assert_eq!(
        backend(&e).await["state"],
        "needs_account_check",
        "a rate limit is not the backend saying what is wrong with it"
    );
}

/// The backend's `since` is not trusted without a range check: a stamp ahead of `now` would postpone
/// the notice for ever, and `0` prints "56 years ago" in the web. It is clamped into the window
/// before it enters the state (finding 8).
#[tokio::test]
async fn an_absurd_since_is_clamped_into_the_window() {
    let now = chrono::Utc::now().timestamp();
    // A clock ahead of ours: the stamp would postpone the notice for ever and print a future date.
    let e = env().await;
    refuse(
        &e.server,
        json!({"state": "session_expired", "since": now + 999_999}),
    )
    .await;
    stories(&e, "natgeo").await;
    let b = backend(&e).await;
    assert!(
        b["since"].as_i64().unwrap() <= chrono::Utc::now().timestamp(),
        "a future stamp is held to now: {b}"
    );

    // A stamp of 0 (the epoch): the web prints nonsense and the notice clock is absurd.
    let e2 = env().await;
    refuse(&e2.server, json!({"state": "session_expired", "since": 0})).await;
    stories(&e2, "natgeo").await;
    let b2 = backend(&e2).await;
    let since = b2["since"].as_i64().unwrap();
    assert!(
        since > 1_700_000_000,
        "0 is clamped up off the epoch floor: {b2}"
    );
    assert!(since <= chrono::Utc::now().timestamp());
}

/// A `503` that names `ok` contradicts itself: while the backend refuses it must not clear a not-ok
/// stretch — only a real 2xx answer ends one (finding 10).
#[tokio::test]
async fn a_refusal_that_names_ok_does_not_clear_a_waiting_state() {
    let e = env_with(Opts {
        health_interval: Duration::from_millis(20),
        ..Default::default()
    })
    .await;
    // It names a real problem — on `a`'s own path, with the contradictory refusal of `b` mounted beside
    // it from here rather than over the top of it. Two mocks that both match one request would leave
    // the outcome to the fake server's order of preference, and the test would hold for the wrong
    // reason either way (N6(a)).
    Mock::given(method("GET"))
        .and(path("/api/v1/users/a/stories"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_json(json!({"state": "needs_account_check", "since": 1})),
        )
        .mount(&e.server)
        .await;
    let now = chrono::Utc::now().timestamp();
    Mock::given(method("GET"))
        .and(path("/api/v1/users/b/stories"))
        .respond_with(
            ResponseTemplate::new(503).set_body_json(json!({"state": "ok", "since": now})),
        )
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "a").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(backend(&e).await["state"], "needs_account_check");
    // `/health` is unreadable (no such route), so the gate lets one request per interval through to
    // try. The next one is that contradictory `503` claiming `ok`.
    tokio::time::sleep(Duration::from_millis(40)).await;
    let r = stories(&e, "b").await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        backend(&e).await["state"],
        "needs_account_check",
        "a refusal that names ok does not end the stretch"
    );
}

// ---- the fixes from review 3 ---------------------------------------------------------------------

/// `GET /backend` is polled on the web's schedule — on every mount as well as every minute — so it must
/// not be the client's poll rate that decides how often the service asks the backend's `GET /health`.
/// Handing the health minute back is capped at once per interval: whatever the rate, a `/health` that
/// names nothing costs at most two asks per interval (TC-C052, finding 1).
#[tokio::test]
async fn polling_the_backend_route_does_not_outpace_the_health_interval() {
    let e = env_with(Opts {
        health_interval: Duration::from_secs(3_600),
        ..Default::default()
    })
    .await;
    // An older backend: a page refuses in words, which stands the remembered state down, and its
    // `/health` answers 404 and names no state — so a poll that takes the minute learns nothing and
    // hands it back. Each answer is named by its own path, not by the order the mocks were mounted.
    Mock::given(method("GET"))
        .and(path("/api/v1/users/wait/stories"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_string("challenge required: confirm the account in the Instagram app"),
        )
        .mount(&e.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&e.server)
        .await;
    assert_eq!(stories(&e, "wait").await.status, StatusCode::BAD_GATEWAY);
    assert_eq!(backend(&e).await["state"], "needs_account_check");
    assert_eq!(
        asked(&e, "/health").await,
        1,
        "the first poll asked once and handed the minute back"
    );

    // Two more polls in a row, with no page between them: the first took the handed-back minute and
    // kept it (it asked and learned nothing), so a third finds no minute left and asks nothing. The
    // whole stretch of polls costs at most the two asks one interval allows.
    backend(&e).await;
    backend(&e).await;
    assert!(
        asked(&e, "/health").await <= 2,
        "three polls in a row never outrun the health interval"
    );

    // A storm of polls inside the same interval cannot push it past that either.
    for _ in 0..50 {
        backend(&e).await;
    }
    assert!(
        asked(&e, "/health").await <= 2,
        "however fast a client polls the state route, `GET /health` stays capped at twice an interval"
    );
    assert_eq!(
        asked(&e, "/api/v1/users/").await,
        1,
        "no page reached the backend beyond the first"
    );
}

/// The fresh-process health probe (N5) runs while nothing has been heard from the backend. Any answer
/// counts as having heard it, so the probe stops at the first request that reaches the backend — even an
/// answer that names no state, which is the shape a `/health` that 404s leaves the process in (TC-C052,
/// finding 2). A page the backend simply answers, not one that ends a stretch, is the first contact.
#[tokio::test]
async fn the_fresh_process_probe_stops_at_the_first_answer_that_names_no_state() {
    let e = env_with(Opts {
        health_interval: Duration::from_millis(20),
        ..Default::default()
    })
    .await;
    let svc = &e.st.service;
    // The backend has no readable `/health`: it 404s and names no state, so the probe earns no answer
    // and the remembered state stays the process's default `ok`.
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&e.server)
        .await;
    svc.watch_tick().await;
    assert_eq!(
        asked(&e, "/health").await,
        1,
        "a process that has heard nothing probes once"
    );
    assert_eq!(
        backend(&e).await["state"],
        "ok",
        "a health that names nothing sets no state"
    );

    // The backend answers a page with a plain 404: no state named, nothing stored — but it is contact.
    // (A page that answered 200 would already have marked the backend heard through `set_state`, so it
    // is an answer that names no state which shows the probe stopping at contact alone.)
    Mock::given(method("GET"))
        .and(path("/api/v1/users/seen/stories"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&e.server)
        .await;
    stories(&e, "seen").await;
    assert_eq!(
        asked(&e, "/api/v1/users/seen/stories").await,
        1,
        "the page reached the backend"
    );

    // Several passes over the intervals that follow: the probe has stopped, so no further health
    // question, even though no state was ever named.
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(40)).await;
        svc.watch_tick().await;
    }
    assert_eq!(
        asked(&e, "/health").await,
        1,
        "the first answer was contact: the probe stops even when no state was named (finding 2)"
    );
    assert_eq!(
        asked(&e, "/api/v1/users/").await,
        1,
        "no page reached the backend beyond that one"
    );
}
