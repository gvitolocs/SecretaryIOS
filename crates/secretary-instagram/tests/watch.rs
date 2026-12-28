//! Watching: the warmer's checks, auto-saving new stories, badges, change notices, the 429 pause,
//! and the Archive. Same harness as tests/service.rs (one wiremock server plays the StoryView
//! backend, the Instagram CDN, lucina-media and secretary-server).

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::*;
use secretary_instagram::archive::Saved;
use secretary_instagram::media::cache_key;
use secretary_instagram::service::{Service, ServiceConfig, TickOutcome, WatchConfig};
use secretary_instagram::upstream::{BackendState, Upstream};
use serde_json::{json, Value};
use wiremock::matchers::{header, method, path, path_regex};
use wiremock::{Mock, Request as MockRequest, Respond, ResponseTemplate};

/// lucina-media's ingest: numbers the items it creates.
struct Ingest(AtomicUsize);
impl Respond for Ingest {
    fn respond(&self, _: &MockRequest) -> ResponseTemplate {
        let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        ResponseTemplate::new(200)
            .set_body_json(json!({"item_id": format!("itm_{n}"), "duplicate": false, "version": 1}))
    }
}

async fn mount_ingest(e: &Env) {
    Mock::given(method("POST"))
        .and(path("/internal/v1/ingest"))
        .respond_with(Ingest(AtomicUsize::new(0)))
        .mount(&e.server)
        .await;
}

async fn mount_notify(e: &Env) {
    Mock::given(method("POST"))
        .and(path("/v1/notify"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"status": "created"})))
        .mount(&e.server)
        .await;
}

/// The backend: a profile bundle and a stories page for `natgeo`, and the story media on the CDN.
async fn mount_account(e: &Env, private: bool, user_id: &str, posts: &[&str], stories: &[&str]) {
    let mut b = bundle();
    b["profile"]["user_id"] = json!(user_id);
    b["profile"]["is_private"] = json!(private);
    b["posts"] = page(
        posts
            .iter()
            .map(|i| item(i, "image", &format!("{i}.jpg"), &[]))
            .collect(),
        None,
    );
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", b).await;
    let items: Vec<Value> = stories
        .iter()
        .map(|s| {
            let mut it = item(s, "image", &format!("{s}.jpg"), &[]);
            it["taken_at"] = json!(1_700_000_000);
            it["caption"] = Value::Null;
            it
        })
        .collect();
    mount_json(&e.server, "/api/v1/users/natgeo/stories", page(items, None)).await;
    for s in stories {
        mount_media(
            &e.server,
            &format!("{s}.jpg"),
            &vec![1u8; 1000],
            "image/jpeg",
        )
        .await;
    }
}

/// A fresh backend without the notify mock (a test mounts its own).
async fn reset_backend(e: &Env, private: bool, user_id: &str, posts: &[&str], stories: &[&str]) {
    e.server.reset().await;
    mount_ingest(e).await;
    mount_account(e, private, user_id, posts, stories).await;
}

/// A fresh backend (the previous mocks and request log are dropped), keeping the notify/ingest mocks.
async fn remount(e: &Env, private: bool, user_id: &str, posts: &[&str], stories: &[&str]) {
    e.server.reset().await;
    mount_ingest(e).await;
    mount_notify(e).await;
    mount_account(e, private, user_id, posts, stories).await;
}

async fn watch(e: &Env, user: &str, body: Value) -> Resp {
    send(
        &e.app,
        "PUT",
        &format!("/v1/instagram/watch/{user}"),
        Some(SECRET),
        Some(body),
        &[],
    )
    .await
}

async fn requests_to(e: &Env, prefix: &str) -> Vec<wiremock::Request> {
    e.server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path().starts_with(prefix))
        .collect()
}

fn body_of(r: &wiremock::Request) -> Value {
    serde_json::from_slice(&r.body).unwrap_or(Value::Null)
}

#[tokio::test]
async fn every_watch_route_needs_the_gateway_header() {
    let e = env().await;
    for (m, uri) in [
        ("GET", "/v1/instagram/watch"),
        ("PUT", "/v1/instagram/watch/natgeo"),
        ("DELETE", "/v1/instagram/watch/natgeo"),
        ("GET", "/v1/instagram/watch/natgeo/new"),
        ("POST", "/v1/instagram/watch/natgeo/opened"),
        ("GET", "/v1/instagram/badges"),
        ("GET", "/v1/instagram/archive/natgeo"),
    ] {
        for gw in [None, Some("wrong")] {
            let r = send(&e.app, m, uri, gw, None, &[]).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {uri}");
        }
    }
    assert_eq!(e.server.received_requests().await.unwrap().len(), 0);
}

#[tokio::test]
async fn the_watch_list_toggle_and_removal() {
    let e = env().await;
    let r = watch(&e, "@NatGeo", json!({})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["data"]["username"], "natgeo");
    assert_eq!(r.json["data"]["autoSave"], true, "on by default");
    let r = watch(&e, "natgeo", json!({"autoSave": false})).await;
    assert_eq!(r.json["data"]["autoSave"], false);
    // No body at all keeps the setting.
    let r = send(
        &e.app,
        "PUT",
        "/v1/instagram/watch/natgeo",
        Some(SECRET),
        None,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["data"]["autoSave"], false);
    let r = send(
        &e.app,
        "PUT",
        "/v1/instagram/watch/natgeo",
        Some(SECRET),
        Some(json!({"autoSave": "yes"})),
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        watch(&e, "a%20b", json!({})).await.status,
        StatusCode::BAD_REQUEST
    );

    let r = get(&e.app, "/v1/instagram/watch").await;
    let list = r.json["data"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    for key in [
        "username",
        "autoSave",
        "lastCheck",
        "newStories",
        "newPosts",
        "private",
    ] {
        assert!(list[0].get(key).is_some(), "{key}");
    }
    assert_eq!(list[0]["lastCheck"], Value::Null);
    assert_eq!(list[0]["newStories"], 0);

    let r = send(
        &e.app,
        "DELETE",
        "/v1/instagram/watch/natgeo",
        Some(SECRET),
        None,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        get(&e.app, "/v1/instagram/watch").await.json["data"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let r = send(
        &e.app,
        "DELETE",
        "/v1/instagram/watch/natgeo",
        Some(SECRET),
        None,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        get(&e.app, "/v1/instagram/watch/natgeo/new").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(
            &e.app,
            "POST",
            "/v1/instagram/watch/natgeo/opened",
            Some(SECRET),
            None,
            &[]
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn new_stories_are_saved_once_and_the_badge_clears_on_open() {
    let e = env().await;
    mount_ingest(&e).await;
    mount_account(&e, false, "787132", &["p1", "p2"], &["s1", "s2"]).await;
    watch(&e, "natgeo", json!({})).await;
    let svc = &e.st.service;

    // First check: the stories that are up are saved, with the album per account; nothing is "new".
    svc.check_account("natgeo").await.unwrap();
    let ingests = requests_to(&e, "/internal/v1/ingest").await;
    assert_eq!(ingests.len(), 2);
    let a = body_of(&ingests[0]);
    assert_eq!(a["source"], "instagram");
    assert_eq!(a["album"], "Instagram \u{b7} @natgeo");
    assert_eq!(a["caption"], "@natgeo");
    assert_eq!(a["move"], true);
    assert_eq!(a["mime"], "image/jpeg");
    assert_eq!(a["taken_at"], "2023-11-14T22:13:20+00:00");
    assert!(
        std::path::Path::new(a["path"].as_str().unwrap()).starts_with(e.dir.path().join("spool"))
    );
    assert_eq!(
        get(&e.app, "/v1/instagram/badges").await.json["data"],
        json!({"total": 0, "accounts": {}})
    );

    // The same stories again: nothing is saved twice.
    svc.check_account("natgeo").await.unwrap();
    assert_eq!(requests_to(&e, "/internal/v1/ingest").await.len(), 2);

    // A new story and a new post.
    remount(
        &e,
        false,
        "787132",
        &["p0", "p1", "p2"],
        &["s1", "s2", "s3"],
    )
    .await;
    svc.check_account("natgeo").await.unwrap();
    assert_eq!(
        requests_to(&e, "/internal/v1/ingest").await.len(),
        1,
        "only s3"
    );
    assert_eq!(
        svc.watch.get("natgeo").unwrap().saved_stories,
        vec!["s1", "s2", "s3"]
    );

    let r = get(&e.app, "/v1/instagram/watch").await;
    assert_eq!(r.json["data"][0]["newStories"], 1);
    assert_eq!(r.json["data"][0]["newPosts"], 1);
    assert_eq!(r.json["data"][0]["private"], false);
    assert!(r.json["data"][0]["lastCheck"].as_i64().unwrap() > 0);
    assert_eq!(
        get(&e.app, "/v1/instagram/badges").await.json["data"],
        json!({"total": 2, "accounts": {"natgeo": 2}})
    );

    let r = get(&e.app, "/v1/instagram/watch/natgeo/new").await;
    assert_eq!(r.json["data"]["stories"].as_array().unwrap().len(), 1);
    assert_eq!(r.json["data"]["stories"][0]["id"], "s3");
    assert_eq!(r.json["data"]["posts"].as_array().unwrap().len(), 1);
    assert_eq!(r.json["data"]["posts"][0]["id"], "p0");
    assert!(r.json["data"]["posts"][0]["url"]
        .as_str()
        .unwrap()
        .starts_with("/v1/instagram/s/"));

    // Opening clears the badge; the list of new things is then empty.
    let r = send(
        &e.app,
        "POST",
        "/v1/instagram/watch/natgeo/opened",
        Some(SECRET),
        None,
        &[],
    )
    .await;
    assert_eq!(r.json["data"], json!({"total": 0, "accounts": {}}));
    assert_eq!(
        get(&e.app, "/v1/instagram/badges").await.json["data"]["total"],
        0
    );
    let r = get(&e.app, "/v1/instagram/watch/natgeo/new").await;
    assert_eq!(r.json["data"]["stories"].as_array().unwrap().len(), 0);
    assert_eq!(r.json["data"]["posts"].as_array().unwrap().len(), 0);
    assert!(r.json["data"]["since"].as_i64().unwrap() > 0);

    // Read-only: only GETs went to the backend and the CDN, and nothing that says "seen".
    for r in e.server.received_requests().await.unwrap() {
        if r.url.path().starts_with("/api/") || r.url.path().starts_with("/cdn/") {
            assert_eq!(r.method.to_string(), "GET", "{}", r.url.path());
            assert!(!r.url.path().contains("seen") && !r.url.path().contains("view"));
        }
    }
}

#[tokio::test]
async fn the_saved_ids_survive_a_restart() {
    let e = env().await;
    mount_ingest(&e).await;
    mount_account(&e, false, "1", &["p1"], &["s1"]).await;
    watch(&e, "natgeo", json!({})).await;
    e.st.service.check_account("natgeo").await.unwrap();
    assert_eq!(requests_to(&e, "/internal/v1/ingest").await.len(), 1);
    let reopened =
        secretary_instagram::watch::WatchStore::open(Some(e.dir.path().join("state/watch.json")))
            .unwrap();
    assert_eq!(reopened.get("natgeo").unwrap().saved_stories, vec!["s1"]);
}

#[tokio::test]
async fn auto_save_off_still_counts_new_stories_but_saves_nothing() {
    let e = env().await;
    mount_ingest(&e).await;
    mount_account(&e, false, "1", &["p1"], &["s1"]).await;
    watch(&e, "natgeo", json!({"autoSave": false})).await;
    e.st.service.check_account("natgeo").await.unwrap();
    remount(&e, false, "1", &["p1"], &["s1", "s2"]).await;
    e.st.service.check_account("natgeo").await.unwrap();
    assert_eq!(requests_to(&e, "/internal/v1/ingest").await.len(), 0);
    assert_eq!(
        requests_to(&e, "/cdn/").await.len(),
        0,
        "not even downloaded"
    );
    assert_eq!(
        get(&e.app, "/v1/instagram/watch").await.json["data"][0]["newStories"],
        1
    );

    // Turning it on saves what is up now, once.
    watch(&e, "natgeo", json!({"autoSave": true})).await;
    e.st.service.check_account("natgeo").await.unwrap();
    assert_eq!(requests_to(&e, "/internal/v1/ingest").await.len(), 2);
}

#[tokio::test]
async fn the_daily_cap_limits_what_is_saved_per_account() {
    let e = env_with(Opts {
        watch: WatchConfig {
            daily_cap_bytes: 1500,
            ..Opts::default().watch
        },
        ..Default::default()
    })
    .await;
    mount_ingest(&e).await;
    mount_account(&e, false, "1", &["p1"], &["s1", "s2", "s3"]).await;
    watch(&e, "natgeo", json!({})).await;
    let svc = &e.st.service;
    svc.check_account("natgeo").await.unwrap();
    assert_eq!(
        requests_to(&e, "/internal/v1/ingest").await.len(),
        1,
        "1000 of 1500 bytes used; the next ones don't fit"
    );
    let acc = svc.watch.get("natgeo").unwrap();
    assert_eq!(acc.saved_stories, vec!["s1"]);
    assert_eq!(acc.day_bytes, 1000);
    svc.check_account("natgeo").await.unwrap();
    assert_eq!(
        requests_to(&e, "/internal/v1/ingest").await.len(),
        1,
        "still today"
    );
    // The next day the allowance is back.
    svc.watch.update("natgeo", |a| a.day = "2000-01-01".into());
    svc.check_account("natgeo").await.unwrap();
    assert_eq!(requests_to(&e, "/internal/v1/ingest").await.len(), 2);
    assert_eq!(
        svc.watch.get("natgeo").unwrap().saved_stories,
        vec!["s1", "s2"]
    );
}

#[tokio::test]
async fn a_private_flip_notifies_the_owner_once_per_flip() {
    let e = env().await;
    mount_notify(&e).await;
    mount_account(&e, false, "787132", &["p1"], &["s1"]).await;
    mount_ingest(&e).await;
    watch(&e, "natgeo", json!({})).await;
    let svc = &e.st.service;
    svc.check_account("natgeo").await.unwrap();
    assert_eq!(
        requests_to(&e, "/v1/notify").await.len(),
        0,
        "the first look is a baseline"
    );

    remount(&e, true, "787132", &["p1"], &[]).await;
    svc.check_account("natgeo").await.unwrap();
    svc.watch_tick().await; // flushes the queue
    let sent = requests_to(&e, "/v1/notify").await;
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        "Bearer svc_test_token"
    );
    let b = body_of(&sent[0]);
    assert_eq!(b["category"], "lucina_message");
    assert_eq!(b["body"], "@natgeo is now private");
    assert_eq!(b["route"], "/instagram/natgeo");
    assert!(b["dedupKey"]
        .as_str()
        .unwrap()
        .starts_with("instagram:natgeo:private:"));
    assert_eq!(
        requests_to(&e, "/api/v1/users/natgeo/stories").await.len(),
        0,
        "no stories are asked of a private account"
    );
    assert_eq!(
        get(&e.app, "/v1/instagram/watch").await.json["data"][0]["private"],
        true
    );

    // Checked again, still private: nothing more.
    svc.check_account("natgeo").await.unwrap();
    svc.watch_tick().await;
    assert_eq!(requests_to(&e, "/v1/notify").await.len(), 1);

    remount(&e, false, "787132", &["p1"], &["s1"]).await;
    svc.check_account("natgeo").await.unwrap();
    svc.watch_tick().await;
    let sent = requests_to(&e, "/v1/notify").await;
    assert_eq!(sent.len(), 1, "only the new request is in this log");
    assert_eq!(body_of(&sent[0])["body"], "@natgeo is now public");
}

#[tokio::test]
async fn a_notice_that_could_not_be_delivered_is_retried_not_repeated() {
    let e = env().await;
    mount_account(&e, false, "1", &["p1"], &[]).await;
    watch(&e, "natgeo", json!({})).await;
    let svc = &e.st.service;
    svc.check_account("natgeo").await.unwrap();
    reset_backend(&e, true, "1", &["p1"], &[]).await;
    Mock::given(method("POST"))
        .and(path("/v1/notify"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&e.server)
        .await;
    mount_notify(&e).await;
    svc.check_account("natgeo").await.unwrap();
    svc.watch_tick().await; // 503: stays queued
    assert_eq!(svc.watch.notices().len(), 1);
    svc.watch_tick().await; // delivered
    assert_eq!(svc.watch.notices().len(), 0);
    svc.watch_tick().await;
    svc.watch_tick().await;
    let sent = requests_to(&e, "/v1/notify").await;
    assert_eq!(sent.len(), 2, "one refused, one delivered, then silence");
    assert_eq!(
        body_of(&sent[0])["dedupKey"],
        body_of(&sent[1])["dedupKey"],
        "the server can dedupe a retry"
    );
}

#[tokio::test]
async fn a_deleted_or_taken_over_username_is_reported_once() {
    let e = env().await;
    mount_notify(&e).await;
    mount_account(&e, false, "787132", &["p1"], &[]).await;
    watch(&e, "natgeo", json!({})).await;
    let svc = &e.st.service;
    svc.check_account("natgeo").await.unwrap();

    // 404 after it answered before: gone, once.
    e.server.reset().await;
    mount_notify(&e).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"detail": "User not found"})))
        .mount(&e.server)
        .await;
    svc.check_account("natgeo").await.unwrap();
    svc.check_account("natgeo").await.unwrap();
    svc.watch_tick().await;
    let sent = requests_to(&e, "/v1/notify").await;
    assert_eq!(sent.len(), 1);
    assert!(body_of(&sent[0])["body"]
        .as_str()
        .unwrap()
        .starts_with("@natgeo is gone"));
    assert_eq!(
        get(&e.app, "/v1/instagram/watch").await.json["data"][0]["gone"],
        true
    );

    // The name now belongs to someone else (a different user id).
    remount(&e, false, "999", &["q1"], &[]).await;
    svc.check_account("natgeo").await.unwrap();
    svc.watch_tick().await;
    let sent = requests_to(&e, "/v1/notify").await;
    let texts: Vec<String> = sent
        .iter()
        .map(|r| body_of(r)["body"].as_str().unwrap().to_string())
        .collect();
    assert!(texts.iter().any(|t| t == "@natgeo is back"), "{texts:?}");
    assert!(
        texts.iter().any(|t| t.contains("different account")),
        "{texts:?}"
    );
    assert_eq!(texts.len(), 2);
    assert_eq!(
        svc.watch.get("natgeo").unwrap().user_id.as_deref(),
        Some("999")
    );

    // An account that never answered is not "gone".
    watch(&e, "ghost", json!({})).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/ghost/bundle"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&e.server)
        .await;
    svc.check_account("ghost").await.unwrap();
    svc.watch_tick().await;
    assert_eq!(requests_to(&e, "/v1/notify").await.len(), 2);
}

#[tokio::test]
async fn without_a_notify_configuration_changes_are_dropped_not_queued_forever() {
    let e = env_with(Opts {
        notify: false,
        ..Default::default()
    })
    .await;
    mount_account(&e, false, "1", &["p1"], &[]).await;
    watch(&e, "natgeo", json!({})).await;
    let svc = &e.st.service;
    svc.check_account("natgeo").await.unwrap();
    remount(&e, true, "1", &["p1"], &[]).await;
    svc.check_account("natgeo").await.unwrap();
    assert_eq!(svc.watch.notices().len(), 1);
    svc.watch_tick().await;
    assert_eq!(svc.watch.notices().len(), 0);
    assert_eq!(requests_to(&e, "/v1/notify").await.len(), 0);
}

#[tokio::test]
async fn a_429_pauses_the_warmer() {
    let e = env_with(Opts {
        watch: WatchConfig {
            pause: Duration::from_secs(60),
            ..Opts::default().watch
        },
        ..Default::default()
    })
    .await;
    Mock::given(method("GET"))
        .and(path_regex("^/api/v1/users/.*/bundle$"))
        .respond_with(
            ResponseTemplate::new(429).set_body_json(json!({"detail": "Too many requests"})),
        )
        .mount(&e.server)
        .await;
    for u in ["natgeo", "nasa"] {
        watch(&e, u, json!({})).await;
        e.st.service.watch.update(u, |a| a.next_due = 0);
    }
    let svc = &e.st.service;
    assert_eq!(svc.watch_tick().await, TickOutcome::Paused);
    let after_first = requests_to(&e, "/api/").await.len();
    assert_eq!(
        after_first, 3,
        "one try and two backed-off retries, then it gave up"
    );

    // The warmer stays down, even once the backend's own short block has passed.
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert_eq!(svc.watch_tick().await, TickOutcome::Paused);
    assert_eq!(requests_to(&e, "/api/").await.len(), after_first);
    // (nasa and natgeo were both due; one of them was tried.)
    let tried: Vec<_> = svc
        .watch
        .list()
        .into_iter()
        .filter(|a| a.status.as_deref() == Some("rate_limited"))
        .collect();
    assert_eq!(tried.len(), 1);
    assert!(
        tried[0].next_due > chrono::Utc::now().timestamp() + 50,
        "the account is rescheduled well after the pause"
    );
    // The owner's own requests are not blocked by the warmer's pause (only by the backend's 429).
    assert_eq!(
        get(&e.app, "/v1/instagram/watch").await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_429_the_owner_hit_also_holds_the_warmer_back() {
    let e = env().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .mount(&e.server)
        .await;
    assert_eq!(
        get(&e.app, "/v1/instagram/profile/natgeo").await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    watch(&e, "nasa", json!({})).await;
    e.st.service.watch.update("nasa", |a| a.next_due = 0);
    assert_eq!(e.st.service.watch_tick().await, TickOutcome::Paused);
    assert_eq!(requests_to(&e, "/api/").await.len(), 1);
}

#[tokio::test]
async fn the_warmer_spaces_accounts_with_jitter_and_does_nothing_when_none_is_due() {
    let e = env_with(Opts {
        watch: WatchConfig {
            interval: Duration::from_secs(60),
            jitter: Duration::from_secs(10),
            ..Opts::default().watch
        },
        ..Default::default()
    })
    .await;
    assert_eq!(e.st.service.watch_tick().await, TickOutcome::Idle);
    mount_account(&e, false, "1", &["p1"], &[]).await;
    watch(&e, "natgeo", json!({})).await;
    // A new account is checked within seconds, not at once and not after a full interval.
    let due = e.st.service.watch.get("natgeo").unwrap().next_due - chrono::Utc::now().timestamp();
    assert!((1..=11).contains(&due), "{due}");
    e.st.service.watch.update("natgeo", |a| a.next_due = 0);
    assert_eq!(
        e.st.service.watch_tick().await,
        TickOutcome::Checked("natgeo".into())
    );
    let next = e.st.service.watch.get("natgeo").unwrap().next_due - chrono::Utc::now().timestamp();
    assert!((49..=71).contains(&next), "{next}");
    assert_eq!(
        e.st.service.watch_tick().await,
        TickOutcome::Idle,
        "nothing else is due"
    );
    // And the warmer's checks warm the cache for the owner's next visit.
    let before = requests_to(&e, "/api/v1/users/natgeo/bundle").await.len();
    assert_eq!(
        get(&e.app, "/v1/instagram/profile/natgeo").await.status,
        StatusCode::OK
    );
    assert_eq!(
        requests_to(&e, "/api/v1/users/natgeo/bundle").await.len(),
        before
    );
}

/// A refresh whose backend stops answering ends inside the budget the pass was given, and the
/// owner's polls in the meantime are answered from what is already known (IGB-02).
#[tokio::test]
async fn a_refresh_finishes_while_the_owner_keeps_polling() {
    let e = env_with(Opts {
        refresh_budget: Duration::from_secs(2),
        yield_max: Duration::from_millis(150),
        ..Default::default()
    })
    .await;
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", bundle()).await;
    for p in ["/api/v1/users/natgeo/stories", "/api/v1/users/natgeo/reels"] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(page(vec![], None))
                    .set_delay(Duration::from_secs(60)),
            )
            .mount(&e.server)
            .await;
    }

    let svc = e.st.service.clone();
    let first = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(
        first.json["data"]["refreshing"], true,
        "the account is filled behind the answer"
    );

    let started = Instant::now();
    let mut polls = 0;
    let mut slowest = Duration::ZERO;
    let ended = loop {
        let t = Instant::now();
        let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
        slowest = slowest.max(t.elapsed());
        polls += 1;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.json["data"]["profile"]["username"], "natgeo");
        if !svc.refresh_running("natgeo") {
            break started.elapsed();
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "a refresh that never gets an answer still ends"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    assert!(
        ended < Duration::from_secs(8),
        "the pass took {ended:?} on a two second budget"
    );
    assert!(polls > 3, "{polls} answers while it was on");
    assert!(
        slowest < Duration::from_millis(500),
        "one answer took {slowest:?}"
    );
    assert_eq!(
        requests_to(&e, "/api/v1/users/natgeo/bundle").await.len(),
        1,
        "the bundle was asked once: the polls come from the cache"
    );
}

#[tokio::test]
async fn by_default_an_account_is_checked_again_after_about_23_hours() {
    let e = env().await;
    mount_account(&e, false, "1", &["p1"], &[]).await;
    watch(&e, "natgeo", json!({})).await;
    e.st.service.watch.update("natgeo", |a| a.next_due = 0);
    assert_eq!(
        e.st.service.watch_tick().await,
        TickOutcome::Checked("natgeo".into())
    );
    let next = e.st.service.watch.get("natgeo").unwrap().next_due - chrono::Utc::now().timestamp();
    assert!(
        (22 * 3600 + 1800 - 2..=23 * 3600 + 1800).contains(&next),
        "{next}"
    );
    let w = get(&e.app, "/v1/instagram/watch").await;
    assert_eq!(
        w.json["data"][0]["nextCheck"],
        e.st.service.watch.get("natgeo").unwrap().next_due
    );
}

async fn put_settings(e: &Env, body: Value) -> Resp {
    send(
        &e.app,
        "PUT",
        "/v1/instagram/watch-settings",
        Some(SECRET),
        Some(body),
        &[],
    )
    .await
}

#[tokio::test]
async fn the_owner_chooses_the_interval_and_it_applies_to_the_next_check() {
    let e = env().await;
    for gw in [None, Some("wrong")] {
        for m in ["GET", "PUT"] {
            let r = send(
                &e.app,
                m,
                "/v1/instagram/watch-settings",
                gw,
                Some(json!({"intervalHours": 12})),
                &[],
            )
            .await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m}");
        }
    }
    let r = get(&e.app, "/v1/instagram/watch-settings").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.json["data"],
        json!({"intervalHours": 23, "defaultHours": 23, "jitterMinutes": 30, "choices": [6, 12, 23]})
    );

    // An account checked an hour ago, due again in 22 hours.
    watch(&e, "natgeo", json!({})).await;
    let now = chrono::Utc::now().timestamp();
    e.st.service.watch.update("natgeo", |a| {
        a.last_check = Some(now - 3600);
        a.next_due = now + 22 * 3600;
    });

    for bad in [
        json!({"intervalHours": 0}),
        json!({"intervalHours": 24}),
        json!({"intervalHours": "x"}),
        json!({}),
    ] {
        let r = put_settings(&e, bad.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(r.json["error"], "bad_request");
    }
    assert_eq!(
        e.st.service.watch.get("natgeo").unwrap().next_due,
        now + 22 * 3600,
        "a refused change moves nothing"
    );

    let r = put_settings(&e, json!({"intervalHours": 12})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["data"]["intervalHours"], 12);
    assert_eq!(r.json["data"]["defaultHours"], 23);
    let due = e.st.service.watch.get("natgeo").unwrap().next_due;
    let want = now - 3600 + 12 * 3600;
    assert!(
        (want - 1800..=want + 1800).contains(&due),
        "{due} vs {want}"
    );
    assert_eq!(
        get(&e.app, "/v1/instagram/watch-settings").await.json["data"]["intervalHours"],
        12
    );

    let reopened =
        secretary_instagram::watch::WatchStore::open(Some(e.dir.path().join("state/watch.json")))
            .unwrap();
    assert_eq!(reopened.settings().interval_hours, Some(12));
    assert_eq!(reopened.get("natgeo").unwrap().next_due, due);
}

#[tokio::test]
async fn a_restart_does_not_add_checks() {
    let e = env().await;
    // Scheduled by the old 20-40 minute warmer, five minutes after a check.
    watch(&e, "natgeo", json!({})).await;
    watch(&e, "nasa", json!({})).await;
    let now = chrono::Utc::now().timestamp();
    e.st.service.watch.update("natgeo", |a| {
        a.last_check = Some(now - 300);
        a.next_due = now - 300 + 30 * 60;
    });
    let nasa_due = e.st.service.watch.get("nasa").unwrap().next_due;
    let state = e.dir.path().join("state");
    let svc = secretary_instagram::service::Service::new(
        secretary_instagram::upstream::Upstream::new(Default::default()).unwrap(),
        secretary_instagram::cache::DiskCache::new(e.dir.path().join("cache2"), 1 << 20).unwrap(),
        secretary_instagram::recent::Recent::open(e.dir.path().join("recent2.json")),
        secretary_instagram::media::Signer::new(KEY.to_vec()),
        secretary_instagram::service::ServiceConfig::new(
            e.dir.path().join("spool2"),
            e.server.uri(),
            state,
        ),
    )
    .unwrap();
    let due = svc.watch.get("natgeo").unwrap().next_due;
    let want = now - 300 + 23 * 3600;
    assert!(
        (want - 1800..=want + 1800).contains(&due),
        "{due} vs {want}"
    );
    assert_eq!(
        svc.watch.get("nasa").unwrap().next_due,
        nasa_due,
        "never checked: still checked within seconds"
    );
    assert_eq!(svc.watch_tick().await, TickOutcome::Idle);
}

#[tokio::test]
async fn the_warmer_loop_checks_a_new_account_by_itself_and_stops_when_told() {
    let e = env().await;
    mount_ingest(&e).await;
    mount_account(&e, false, "1", &["p1"], &["s1"]).await;
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let svc = e.st.service.clone();
    let looped = tokio::spawn(async move { svc.run_warmer(stop_rx).await });
    watch(&e, "natgeo", json!({})).await; // wakes the loop; due within 2 s
    let started = Instant::now();
    loop {
        if e.st
            .service
            .watch
            .get("natgeo")
            .unwrap()
            .last_check
            .is_some()
        {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "the warmer never checked it"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // last_check is set before the story is saved: wait for the save.
    while requests_to(&e, "/internal/v1/ingest").await.is_empty() {
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "its story was not saved"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(3), looped)
        .await
        .expect("the loop stops on request")
        .unwrap();
}

#[tokio::test]
async fn a_stop_request_ends_a_pass_that_is_still_waiting_on_the_backend() {
    let e = env().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(20))
                .set_body_json(bundle()),
        )
        .mount(&e.server)
        .await;
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let svc = e.st.service.clone();
    let looped = tokio::spawn(async move { svc.run_warmer(stop_rx).await });
    watch(&e, "natgeo", json!({})).await;
    while requests_to(&e, "/api/").await.is_empty() {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let t = Instant::now();
    stop_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), looped)
        .await
        .expect("the loop stops while the request is in flight")
        .unwrap();
    assert!(t.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn the_warmer_can_be_turned_off() {
    let e = env_with(Opts {
        watch: WatchConfig {
            enabled: false,
            ..Opts::default().watch
        },
        ..Default::default()
    })
    .await;
    watch(&e, "natgeo", json!({})).await;
    e.st.service.watch.update("natgeo", |a| a.next_due = 0);
    assert_eq!(e.st.service.watch_tick().await, TickOutcome::Disabled);
    assert_eq!(e.server.received_requests().await.unwrap().len(), 0);
}

#[tokio::test]
async fn owner_requests_go_before_the_warmers() {
    let e = env().await;
    let slow = |p: &str| {
        Mock::given(method("GET"))
            .and(path(p.to_string()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(300))
                    .set_body_json(page(vec![], None)),
            )
    };
    slow("/api/v1/users/one/stories").mount(&e.server).await;
    mount_json(&e.server, "/api/v1/users/two/stories", page(vec![], None)).await;
    mount_json(&e.server, "/api/v1/users/low/stories", page(vec![], None)).await;
    let up = &e.st.service.up;
    let app = e.app.clone();
    let first = tokio::spawn(async move { get(&app, "/v1/instagram/stories/one").await });
    tokio::time::sleep(Duration::from_millis(60)).await;
    let low = async { up.api_get_low("/api/v1/users/low/stories").await.unwrap() };
    let app = e.app.clone();
    let second = async {
        tokio::time::sleep(Duration::from_millis(60)).await;
        get(&app, "/v1/instagram/stories/two").await
    };
    let t = Instant::now();
    let (_, r2) = tokio::join!(low, second);
    assert_eq!(r2.status, StatusCode::OK);
    first.await.unwrap();
    // Stories only: a refresh behind the owner's answers asks for the rest of each account.
    let order: Vec<String> = requests_to(&e, "/api/")
        .await
        .iter()
        .map(|r| r.url.path().to_string())
        .filter(|p| p.ends_with("/stories"))
        .collect();
    assert_eq!(
        order,
        [
            "/api/v1/users/one/stories",
            "/api/v1/users/two/stories",
            "/api/v1/users/low/stories"
        ],
        "the warmer waited for both owner requests ({:?})",
        t.elapsed()
    );
}

// ---- the Archive ----------------------------------------------------------------------------

#[tokio::test]
async fn the_archive_lists_saved_items_and_serves_them_from_the_gallery() {
    let e = env().await;
    mount_ingest(&e).await;
    mount_account(&e, false, "1", &["p1"], &["s1", "s2"]).await;
    // lucina-media's loopback: where an item's file is.
    for n in 1..=3 {
        let file = e.dir.path().join(format!("blob-itm_{n}"));
        std::fs::write(&file, format!("GALLERY-FILE-{n}-0123456789")).unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/internal/v1/items/itm_{n}/path")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"path": file})))
            .mount(&e.server)
            .await;
    }
    watch(&e, "natgeo", json!({})).await;
    e.st.service.check_account("natgeo").await.unwrap();
    // A manual save (the viewer's button) lands in the archive too.
    let signed = e.st.service.signer.url_for(&cdn("p1.jpg"));
    mount_media(&e.server, "p1.jpg", JPEG, "image/jpeg").await;
    let r = send(&e.app, "POST", "/v1/instagram/save", Some(SECRET), Some(json!({"items": [{"url": signed, "kind": "image", "username": "natgeo", "caption": "mine"}]})), &[]).await;
    assert_eq!(r.json["data"]["saved"][0]["itemId"], "itm_3");

    let r = get(&e.app, "/v1/instagram/archive/natgeo").await;
    assert_eq!(r.status, StatusCode::OK);
    let items = r.json["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(r.json["data"]["nextCursor"], Value::Null);
    assert_eq!(items[0]["mediaId"], "itm_3", "newest first");
    assert_eq!(items[0]["auto"], false);
    assert_eq!(items[0]["caption"], "mine");
    assert_eq!(items[1]["auto"], true);
    assert_eq!(items[1]["takenAt"], 1_700_000_000);
    assert_eq!(items[1]["kind"], "image");
    assert_eq!(items[1]["thumbUrl"], "/v1/media/items/itm_2/thumb?size=256");
    let url = items[1]["url"].as_str().unwrap().to_string();
    assert!(url.starts_with("/v1/instagram/a/"), "{url}");

    // The signed URL needs no gateway header, serves the Gallery's file, and takes Range. The
    // story's own cached copy is dropped first: a saved item is served from the local disk when
    // this machine still has it (see `a_saved_item_already_on_disk…`), and what is left for the
    // Gallery to answer is this file.
    let media_dir = e.st.service.cache.root().join("media");
    let s2 =
        e.st.service
            .archive
            .find("itm_2")
            .unwrap()
            .cache_key
            .unwrap();
    std::fs::remove_file(media_dir.join(format!("{s2}.jpg"))).unwrap();
    let r = send(&e.app, "GET", &url, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes, b"GALLERY-FILE-2-0123456789");
    assert_eq!(r.headers["content-type"], "image/jpeg");
    let r = send(&e.app, "GET", &url, None, None, &[("range", "bytes=13-13")]).await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.bytes, b"2");
    // Bad signature, another item under the same signature, expired: refused.
    let mut parts: Vec<String> = url.split('/').map(String::from).collect();
    parts[6] = "itm_1".into();
    assert_eq!(
        send(&e.app, "GET", &parts.join("/"), None, None, &[])
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let mut parts: Vec<String> = url.split('/').map(String::from).collect();
    parts[5] = "0".repeat(32);
    assert_eq!(
        send(&e.app, "GET", &parts.join("/"), None, None, &[])
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(
            &e.app,
            "GET",
            "/v1/instagram/a/1/abc/itm_1",
            None,
            None,
            &[]
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    // A media signature is not an archive signature.
    let media_url = e.st.service.signer.url_for(&cdn("p1.jpg"));
    assert_eq!(
        send(
            &e.app,
            "GET",
            &media_url.replace("/s/", "/a/"),
            None,
            None,
            &[]
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );

    // Pagination is an offset; a bad cursor is a 400; another account has an empty archive.
    assert_eq!(
        get(&e.app, "/v1/instagram/archive/natgeo?cursor=abc")
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let r = get(&e.app, "/v1/instagram/archive/natgeo?cursor=2").await;
    assert_eq!(r.json["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        get(&e.app, "/v1/instagram/archive/nasa").await.json["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        get(&e.app, "/v1/instagram/watch").await.json["data"][0]["archived"],
        3
    );
}

/// An archive entry for an item that lives in the Gallery. `cache_key` is the local copy this
/// service kept when it saved it, if any.
fn saved_item(id: &str, cache_key: Option<String>) -> Saved {
    Saved {
        media_id: id.into(),
        ig_id: None,
        kind: "image".into(),
        mime: "image/jpeg".into(),
        taken_at: Some(1_700_000_000),
        saved_at: 1_700_000_001,
        caption: None,
        auto: true,
        cache_key,
    }
}

/// The save left its copy here: that file is the item, and lucina-media is never asked for it.
#[tokio::test]
async fn a_saved_item_already_on_disk_needs_no_call_to_the_gallery() {
    let e = env().await;
    let key = cache_key("https://scontent-gmp1-1.cdninstagram.com/v/t51/on-disk.jpg");
    let tmp = e.st.service.cache.tmp_media(&key);
    std::fs::write(&tmp, JPEG).unwrap();
    e.st.service.cache.commit_media(&tmp, &key, "jpg").unwrap();
    e.st.service
        .archive
        .add("natgeo", saved_item("itm_local", Some(key)));

    let url = e.st.service.signer.archive_url("itm_local");
    let r = send(&e.app, "GET", &url, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes, JPEG);
    assert_eq!(r.headers["content-type"], "image/jpeg");
    let r = send(&e.app, "GET", &url, None, None, &[("range", "bytes=4-8")]).await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.bytes, &JPEG[4..9]);
    // Neither the loopback path nor the Gallery's original route was asked.
    assert_eq!(e.server.received_requests().await.unwrap().len(), 0);
}

/// The Gallery on another machine: the original comes over HTTP with the upstream key, is kept and
/// pinned here, and the next view of it is the disk.
#[tokio::test]
async fn a_saved_item_on_another_machine_is_fetched_over_http_and_cached() {
    let e = env_with(Opts {
        media_upstream_key: Some("upstream-key-for-tests".into()),
        ..Default::default()
    })
    .await;
    let body = b"GALLERY-ORIGINAL-0123456789".to_vec();
    Mock::given(method("GET"))
        .and(path("/v1/media/items/itm_remote/original"))
        .and(header("x-media-upstream-key", "upstream-key-for-tests"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/jpeg")
                .set_body_bytes(body.clone()),
        )
        .mount(&e.server)
        .await;
    // Saved elsewhere: the index has no local copy of it.
    e.st.service
        .archive
        .add("natgeo", saved_item("itm_remote", None));
    let url = e.st.service.signer.archive_url("itm_remote");

    let r = send(&e.app, "GET", &url, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes, body);
    assert_eq!(r.headers["content-type"], "image/jpeg");
    assert_eq!(r.headers["accept-ranges"], "bytes");
    let r = send(&e.app, "GET", &url, None, None, &[("range", "bytes=8-15")]).await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.bytes, b"ORIGINAL");
    assert_eq!(r.headers["content-range"], "bytes 8-15/27");

    // On disk under the key of the item, filed for the type it came with, and kept.
    let key = cache_key("archive:itm_remote");
    assert!(e.st.service.cache.has_media(&key));
    assert!(e.st.service.cache.is_pinned(&key));
    assert!(e
        .st
        .service
        .cache
        .root()
        .join("media")
        .join(format!("{key}.jpg"))
        .is_file());
    assert_eq!(count(&e.server, "/internal/").await, 0);

    // Asked once; the copy answers the second view on its own.
    assert_eq!(count(&e.server, "/v1/media/items/").await, 1);
    let r = send(&e.app, "GET", &url, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes, body);
    assert_eq!(
        count(&e.server, "/v1/media/items/").await,
        1,
        "what is cached is not fetched a second time"
    );
}

// ---- catching the backlog up after the backend comes back (TC-C052, fix 5) ----------------------

/// The gap between two catch-up checks these tests run on.
const GAP: Duration = Duration::from_millis(500);

/// The warmer with a catch-up that can be waited out inside a test: `catch_up_gap` half a second, a
/// check the backend could not answer retried two seconds later, and `GET /health` askable every
/// 200 ms — while an account's own interval stays a day, so what was checked is not due again mid-test.
///
/// Both short numbers are read in whole seconds by the warmer, which adds its own jitter to them, and
/// the shipped floors (never under a minute on either) are applied where the environment is read, in
/// main.rs: a test that hands `WatchConfig` these numbers is not a deployment that ever spaced two
/// accounts this close together.
fn catch_up_opts() -> Opts {
    Opts {
        health_interval: Duration::from_millis(200),
        watch: WatchConfig {
            interval: Duration::from_secs(24 * 3600),
            jitter: Duration::ZERO,
            backend_retry: Duration::from_secs(2),
            catch_up_gap: GAP,
            ..Opts::default().watch
        },
        ..Default::default()
    }
}

/// `GET /health` and `GET /api/v1/users/{u}/bundle` both answer 503 with the backend's own reason: it
/// is waiting for its owner to check the account, and has been since `since`.
async fn mount_not_ready(e: &Env, since: i64) {
    let said = json!({"state": "needs_account_check", "since": since});
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(503).set_body_json(said.clone()))
        .mount(&e.server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/api/v1/users/[^/]+/bundle$"))
        .respond_with(ResponseTemplate::new(503).set_body_json(said))
        .mount(&e.server)
        .await;
}

/// @`user`'s bundle, with no posts in it: a check of this account asks for no media at all.
fn bundle_of(user: &str) -> Value {
    let mut b = bundle();
    b["profile"]["username"] = json!(user);
    b["profile"]["user_id"] = json!(format!("id-{user}"));
    b["posts"] = page(vec![], None);
    b
}

/// The backend answers again: `GET /health` says `ok`, and for every one of these accounts its
/// `GET /api/v1/users/{u}/bundle`, `GET /api/v1/users/{u}/stories` and
/// `GET /api/v1/users/{u}/highlights` are there.
async fn mount_ready<'a>(e: &Env, users: impl IntoIterator<Item = &'a str>) {
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"state": "ok"})))
        .mount(&e.server)
        .await;
    for u in users {
        mount_json(
            &e.server,
            &format!("/api/v1/users/{u}/bundle"),
            bundle_of(u),
        )
        .await;
        mount_json(
            &e.server,
            &format!("/api/v1/users/{u}/stories"),
            page(vec![], None),
        )
        .await;
        mount_json(
            &e.server,
            &format!("/api/v1/users/{u}/highlights"),
            json!([]),
        )
        .await;
    }
}

/// Ten watched accounts, every one of them last checked `stale` seconds ago and overdue ever since.
/// `u0` is the account the owner opened most recently; the others were never opened and have been
/// overdue longest in the order u1, u2, … — so there is exactly one right catch-up order here:
/// u0 first, then u1 through u9.
async fn ten_overdue(e: &Env, stale: i64) -> Vec<String> {
    let now = chrono::Utc::now().timestamp();
    let mut names = Vec::new();
    for i in 0..10 {
        let u = format!("u{i}");
        assert_eq!(watch(e, &u, json!({})).await.status, StatusCode::OK, "{u}");
        e.st.service.watch.update(&u, |a| {
            a.last_check = Some(now - stale);
            a.next_due = now - stale + i64::from(i);
            a.last_opened = (i == 0).then_some(now);
        });
        names.push(u);
    }
    names
}

/// What a catch-up of ten accounts has to look like: `checked` is each `Checked` of the warmer with how
/// long after the backend became ready the pass that made it started.
fn assert_caught_up(names: &[String], checked: &[(String, Duration)], gap: Duration) {
    let order: Vec<&str> = checked.iter().map(|(u, _)| u.as_str()).collect();
    let want: Vec<&str> = names.iter().map(String::as_str).collect();
    assert_eq!(
        order, want,
        "the one opened most recently, then the longest overdue"
    );
    assert_eq!(checked.len(), names.len(), "every account was caught up");
    // The gate is armed at the end of a catch-up check and no later pass may pick before it opens, so two
    // recorded passes are a gap apart — give or take the work a pass does before it asks the gate (the
    // notices it flushes). A burst would be milliseconds apart, which is what this is looking for. The
    // exception is the backlog's last account: once only one is overdue the gap no longer applies (a lone
    // account is on its own schedule, TC-C052 finding 3), so it goes on the pass that finds it.
    for (i, w) in checked.windows(2).enumerate() {
        let still_a_catch_up = names.len() >= (i + 1) + 2;
        if !still_a_catch_up {
            continue;
        }
        assert!(
            w[1].1 - w[0].1 >= gap - Duration::from_millis(80),
            "{} at {:?} and {} at {:?}: two catch-up checks inside one gap",
            w[0].0,
            w[0].1,
            w[1].0,
            w[1].1
        );
    }
    // The brief's arithmetic at this gap: four gaps' worth of time holds at most five checks.
    let early = checked.iter().filter(|(_, at)| *at <= gap * 4).count();
    assert!(early <= 5, "{early} checks inside the first four gaps");
    // The drain is bounded by ten gaps of spacing plus the request work of ten checks: a burst would
    // finish inside one gap, and the old "a failed check waits a whole interval" never finished at all.
    // The deterministic "all ten in ten gaps" claim is the pure-logic test in `watch.rs`.
    assert!(
        checked
            .last()
            .is_some_and(|(_, at)| *at <= gap * 11 + Duration::from_secs(6)),
        "the backlog took far more than ten gaps: {:?}",
        checked.last().map(|(_, at)| *at)
    );
}

/// While the backend is not ready the warmer checks nothing, and no account's schedule moves: the
/// outage is not written off as a failed check of each account in turn, which is what left seventeen of
/// twenty-six a week stale (TC-C052, fix 5, point 2).
#[tokio::test]
async fn while_the_backend_is_not_ready_the_warmer_checks_nothing_and_moves_nothing() {
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    let stale = 2 * 86_400;
    mount_not_ready(&e, chrono::Utc::now().timestamp() - stale).await;
    let names = ten_overdue(&e, stale).await;
    let svc = &e.st.service;
    let before: Vec<(i64, i64)> = names
        .iter()
        .map(|u| {
            let a = svc.watch.get(u).unwrap();
            (a.last_check.unwrap(), a.next_due)
        })
        .collect();

    // A simulated two days of the warmer running over the outage.
    for _ in 0..8 {
        assert_eq!(svc.watch_tick().await, TickOutcome::Idle);
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    assert_eq!(
        requests_to(&e, "/api/v1/users/").await.len(),
        0,
        "not one account was asked while the backend was not ready"
    );
    for (u, (last, due)) in names.iter().zip(&before) {
        let a = svc.watch.get(u).unwrap();
        assert_eq!(
            a.last_check,
            Some(*last),
            "{u} still shows when it was last checked"
        );
        assert_eq!(
            a.next_due, *due,
            "{u} is still overdue: nothing was pushed a day away"
        );
        assert_eq!(a.status, None, "{u} has nothing to report about itself");
    }
    assert_eq!(
        get(&e.app, "/v1/instagram/backend").await.json["data"]["catch_up"],
        10,
        "and the whole backlog is still there to be worked off"
    );
}

/// The outage ends: the ten are caught up a gap at a time, in the order the rule gives, and none of
/// them was moved while the backend could not answer (TC-C052, fix 5, points 1-3).
#[tokio::test]
async fn the_backlog_of_an_outage_is_caught_up_one_per_gap_in_the_right_order() {
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    let stale = 2 * 86_400;
    mount_not_ready(&e, chrono::Utc::now().timestamp() - stale).await;
    let names = ten_overdue(&e, stale).await;
    let svc = &e.st.service;
    for _ in 0..3 {
        assert_eq!(svc.watch_tick().await, TickOutcome::Idle);
    }
    assert_eq!(requests_to(&e, "/api/v1/users/").await.len(), 0);
    let during: Vec<i64> = names
        .iter()
        .map(|u| svc.watch.get(u).unwrap().next_due)
        .collect();

    // The backend can refresh again. The outage's health minute has to be waited out first: that is
    // the one ask per interval every caller shares.
    e.server.reset().await;
    mount_notify(&e).await;
    mount_ready(&e, names.iter().map(String::as_str)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let started = Instant::now();
    let mut checked: Vec<(String, Duration)> = Vec::new();
    while checked.len() < names.len() && started.elapsed() < Duration::from_secs(25) {
        let at = started.elapsed();
        if let TickOutcome::Checked(u) = svc.watch_tick().await {
            checked.push((u, at));
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        checked.len(),
        names.len(),
        "only {} of the ten were caught up in {:?}",
        checked.len(),
        started.elapsed()
    );
    assert_caught_up(&names, &checked, GAP);
    let now = chrono::Utc::now().timestamp();
    for (u, due) in names.iter().zip(&during) {
        let a = svc.watch.get(u).unwrap();
        assert!(a.last_check.unwrap() > now - stale, "{u} is checked afresh");
        assert!(a.next_due > *due, "{u} was overdue all through the outage");
        assert!(
            a.next_due > now + 86_000,
            "{u} is a full interval ahead now"
        );
        assert_eq!(a.status, None, "{u} answers well: nothing is owed about it");
    }
}

/// What a restart does with ten accounts a week stale — one per line, at this test's gap of half a
/// second, starting from the service reading the schedule it just computed for itself:
///
/// | after the start | caught up |
/// |---|---|
/// | 0 s | u0 (the one opened most recently) |
/// | 0.5 s | u1 |
/// | 1.0 s | u2 · 1.5 s u3 · 2.0 s u4 · 2.5 s u5 · 3.0 s u6 · 3.5 s u7 |
/// | 4.0 s | u8 |
/// | 4.5 s | u9 |
///
/// A week stale is past any interval, so the schedule a restart computes puts all ten at
/// `last_check + interval` — equally overdue, and the name is what breaks the tie after the account
/// the owner opened. Never two in the same gap: a restart of this list takes nine gaps, and of the
/// twenty-six watched accounts a service really has, twenty-five of them — 125 minutes at the shipped
/// five-minute gap. Not a burst.
#[tokio::test]
async fn a_restart_that_finds_the_whole_list_overdue_catches_up_without_a_burst() {
    let o = catch_up_opts();
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    let names = ten_overdue(&e, 7 * 86_400).await;
    mount_ready(&e, names.iter().map(String::as_str)).await;

    // The restart: a service over the same watch file. `Service::new` runs `reschedule_watched`, which
    // turns every account checked more than an interval ago into one that is due.
    let svc = std::sync::Arc::new(
        Service::new(
            secretary_instagram::upstream::Upstream::new(
                secretary_instagram::upstream::UpstreamConfig {
                    base: e.server.uri(),
                    // Same rule as the harness: nothing this service fetches leaves the box.
                    media_base_override: Some(format!("{}/cdn", e.server.uri())),
                    api_interval: o.api_interval,
                    health_interval: o.health_interval,
                    ..Default::default()
                },
            )
            .unwrap(),
            secretary_instagram::cache::DiskCache::new(e.dir.path().join("cache3"), 1 << 20)
                .unwrap(),
            secretary_instagram::recent::Recent::open(e.dir.path().join("recent3.json")),
            secretary_instagram::media::Signer::new(KEY.to_vec()),
            {
                let mut c = ServiceConfig::new(
                    e.dir.path().join("spool3"),
                    e.server.uri(),
                    e.dir.path().join("state"),
                );
                c.notify_url = Some(e.server.uri());
                c.notify_token_file = Some(e.dir.path().join("notify.token"));
                c.watch = o.watch.clone();
                c
            },
        )
        .unwrap(),
    );
    let now = chrono::Utc::now().timestamp();
    assert_eq!(
        svc.watch.overdue_count(now),
        10,
        "a week old: the schedule a restart computed has all ten due now"
    );

    let started = Instant::now();
    let mut checked: Vec<(String, Duration)> = Vec::new();
    while checked.len() < names.len() && started.elapsed() < Duration::from_secs(25) {
        let at = started.elapsed();
        if let TickOutcome::Checked(u) = svc.watch_tick().await {
            checked.push((u, at));
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        checked.len(),
        names.len(),
        "the restart never caught up the backlog"
    );
    assert_caught_up(&names, &checked, GAP);
}

/// A single overdue account is a check on its own schedule, not one of a burst: it goes on the pass
/// that finds it, and it leaves no gap armed behind it (TC-C052, fix 5, point 3).
#[tokio::test]
async fn one_account_overdue_on_its_own_is_checked_at_once_and_arms_no_gap() {
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    mount_ready(&e, ["natgeo"]).await;
    let svc = &e.st.service;
    let now = chrono::Utc::now().timestamp();
    assert_eq!(watch(&e, "natgeo", json!({})).await.status, StatusCode::OK);
    svc.watch.update("natgeo", |a| {
        a.last_check = Some(now - 2 * 86_400);
        a.next_due = now - 2 * 86_400;
    });

    assert_eq!(
        svc.watch_tick().await,
        TickOutcome::Checked("natgeo".into()),
        "it was overdue: this pass is the one that catches it up"
    );
    assert_eq!(
        svc.watch_tick().await,
        TickOutcome::Idle,
        "and it is the only one there is"
    );

    // Overdue again at once: no gap is waited, because nothing was catching up.
    let before = svc.watch.get("natgeo").unwrap().last_check.unwrap();
    svc.watch
        .update("natgeo", |a| a.next_due = chrono::Utc::now().timestamp());
    assert_eq!(
        svc.watch_tick().await,
        TickOutcome::Checked("natgeo".into())
    );
    assert!(svc.watch.get("natgeo").unwrap().last_check.unwrap() >= before);
}

/// The gap spaces a *catch-up*, not an account on its own schedule (TC-C052, finding 3). Two overdue
/// accounts: the first check is one of a burst and arms the gap; the moment one is left, it is that
/// account's own schedule again, so it is caught up on the very next pass — no gap waited — even though
/// the gate was armed milliseconds ago. Before the fix the armed gate held this last pick too, so a big
/// `catch_up_gap` throttled every account's checking, backlog or not.
#[tokio::test]
async fn the_last_account_of_a_backlog_is_caught_up_without_waiting_the_gap() {
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    mount_ready(&e, ["b1", "b2"]).await;
    let svc = &e.st.service;
    let now = chrono::Utc::now().timestamp();
    for u in ["b1", "b2"] {
        assert_eq!(watch(&e, u, json!({})).await.status, StatusCode::OK);
        svc.watch.update(u, |a| {
            a.last_check = Some(now - 2 * 86_400);
            a.next_due = now - 2 * 86_400;
        });
    }
    // Pass 1: two overdue, a catch-up. It checks one and arms the gap.
    assert!(matches!(svc.watch_tick().await, TickOutcome::Checked(_)));
    // Pass 2, straight away (well inside the gap): one account is left overdue, so it is a check on its
    // own schedule — the gap no longer holds it back.
    assert!(
        matches!(svc.watch_tick().await, TickOutcome::Checked(_)),
        "the last of a backlog goes on the pass that finds it, not a gap later (finding 3)"
    );
}

/// A newly watched account is promised its first check within seconds (service.rs `watch_put`,
/// docs/instagram.md) — that promise must hold *while a backlog is draining*, not only when nothing else
/// is overdue (TC-C052, finding 4). Two backlog accounts put the catch-up gap in force; a fresh account
/// added after the first check goes ahead of the armed gap instead of waiting it out behind the backlog.
#[tokio::test]
async fn a_new_account_is_checked_at_once_while_a_backlog_drains() {
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    mount_ready(&e, ["b1", "b2", "new"]).await;
    let svc = &e.st.service;
    let now = chrono::Utc::now().timestamp();
    for u in ["b1", "b2"] {
        assert_eq!(watch(&e, u, json!({})).await.status, StatusCode::OK);
        svc.watch.update(u, |a| {
            a.last_check = Some(now - 2 * 86_400);
            a.next_due = now - 2 * 86_400;
        });
    }
    // Pass 1: a backlog check (two overdue) arms the gap.
    assert!(matches!(svc.watch_tick().await, TickOutcome::Checked(_)));
    // A new account is watched; its promised first-check wait has now passed, so it is due — and never
    // checked, which is what puts it ahead of the armed gap.
    assert_eq!(watch(&e, "new", json!({})).await.status, StatusCode::OK);
    svc.watch
        .update("new", |a| a.next_due = chrono::Utc::now().timestamp());
    assert!(svc.watch.get("new").unwrap().last_check.is_none());
    assert_eq!(
        svc.watch_tick().await,
        TickOutcome::Checked("new".into()),
        "a backlog's armed gap does not push a new watch's baseline late (finding 4)"
    );
}

/// The promise behind that is *one* first check within seconds, not every account added at once. Five
/// watched in one sitting while a backlog drains are spaced by an interval of their own (20 s), so adding
/// accounts cannot bypass the catch-up gap without limit and cannot make the back-to-back burst the gap
/// exists to stop (TC-C052, finding 2).
#[tokio::test]
async fn five_accounts_added_at_once_are_first_checked_one_at_a_time() {
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    mount_ready(
        &e,
        ["b1", "b2", "n1", "n2", "n3", "n4", "n5"].iter().copied(),
    )
    .await;
    let svc = &e.st.service;
    let now = chrono::Utc::now().timestamp();
    // A backlog of two accounts already checked once and long overdue: catching one up arms the gap.
    for u in ["b1", "b2"] {
        assert_eq!(watch(&e, u, json!({})).await.status, StatusCode::OK);
        svc.watch.update(u, |a| {
            a.last_check = Some(now - 2 * 86_400);
            a.next_due = now - 2 * 86_400;
        });
    }
    assert!(matches!(svc.watch_tick().await, TickOutcome::Checked(_)));
    // Five more accounts are watched in one sitting, every one of them due and never checked.
    let fresh = ["n1", "n2", "n3", "n4", "n5"];
    for u in fresh {
        assert_eq!(watch(&e, u, json!({})).await.status, StatusCode::OK);
        svc.watch
            .update(u, |a| a.next_due = chrono::Utc::now().timestamp());
    }

    // Seconds of passes — dozens of them, and many times the 3 s a `Checked` pass rests for: one of the
    // five has its baseline, the others are still waiting.
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(3) {
        svc.watch_tick().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let baselined: Vec<&str> = fresh
        .iter()
        .copied()
        .filter(|u| svc.watch.get(u).unwrap().last_check.is_some())
        .collect();
    assert_eq!(
        baselined.len(),
        1,
        "one new account is checked within seconds; the rest of a burst wait for their own spacing: {baselined:?}"
    );
    for u in fresh {
        if baselined.contains(&u) {
            continue;
        }
        assert_eq!(
            requests_to(&e, &format!("/api/v1/users/{u}/")).await.len(),
            0,
            "{u} was never asked, and so was not written off either"
        );
    }
}

/// A check that failed because the account is not there is about the account: it keeps the whole
/// interval, and is not one of the short retries (TC-C052, fix 5, point 1, the half that stays).
#[tokio::test]
async fn a_username_that_answered_404_is_still_written_off_a_whole_interval() {
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    // GET /health answers well — the backend is ready. GET /api/v1/users/ghost/bundle says the name is
    // not an account at all.
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"state": "ok"})))
        .mount(&e.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/ghost/bundle"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"detail": "User not found"})))
        .mount(&e.server)
        .await;
    let svc = &e.st.service;
    assert_eq!(watch(&e, "ghost", json!({})).await.status, StatusCode::OK);
    let now = chrono::Utc::now().timestamp();
    svc.watch.update("ghost", |a| {
        a.last_check = Some(now - 2 * 86_400);
        a.next_due = now - 2 * 86_400;
    });

    assert_eq!(svc.watch_tick().await, TickOutcome::Checked("ghost".into()));
    let a = svc.watch.get("ghost").unwrap();
    let wait = a.next_due - chrono::Utc::now().timestamp();
    assert!(
        (86_000..=86_401).contains(&wait),
        "{wait}: a name that is not there is tried again tomorrow, not in seconds"
    );
    assert_eq!(a.status.as_deref(), Some("not_found"));
}

/// The web banner's route says how many watched accounts are waiting to be caught up — one field added
/// to the answer it already gave, so a client that ignores it parses exactly what it did (point 5).
#[tokio::test]
async fn the_state_route_counts_the_accounts_waiting_to_be_caught_up() {
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    let stale = 2 * 86_400;
    let since = chrono::Utc::now().timestamp() - stale;
    mount_not_ready(&e, since).await;
    let names = ten_overdue(&e, stale).await;
    let svc = &e.st.service;
    assert_eq!(svc.watch_tick().await, TickOutcome::Idle);
    let b = get(&e.app, "/v1/instagram/backend").await;
    assert_eq!(b.status, StatusCode::OK);
    assert_eq!(b.json["data"]["state"], "needs_account_check");
    assert_eq!(b.json["data"]["since"], since, "the outage's own moment");
    assert_eq!(b.json["data"]["catch_up"], 10, "the whole list waits");

    // The backend comes back, and the backlog goes down one account per gap.
    e.server.reset().await;
    mount_notify(&e).await;
    mount_ready(&e, names.iter().map(String::as_str)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut caught = 0;
    let started = Instant::now();
    while caught < 3 && started.elapsed() < Duration::from_secs(15) {
        if let TickOutcome::Checked(_) = svc.watch_tick().await {
            caught += 1;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(caught, 3);
    assert_eq!(
        get(&e.app, "/v1/instagram/backend").await.json["data"]["catch_up"],
        7
    );
}

/// A check that failed because the backend answered a server error is not written off with a whole
/// interval: it is retried on the short `backend_retry`, it says so, and the last check that *did*
/// answer is left as the account's last good word (TC-C052, fix 5, point 1).
#[tokio::test]
async fn a_check_the_backend_answered_with_a_server_error_is_retried_short() {
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    // GET /api/v1/users/natgeo/bundle: 500, an error with no state for the service to stand down on.
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"detail": "boom"})))
        .mount(&e.server)
        .await;
    let svc = &e.st.service;
    assert_eq!(watch(&e, "natgeo", json!({})).await.status, StatusCode::OK);
    let now = chrono::Utc::now().timestamp();
    let last_good = now - 3 * 86_400;
    svc.watch.update("natgeo", |a| {
        a.last_check = Some(last_good);
        a.next_due = now - 86_400;
    });

    assert_eq!(
        svc.watch_tick().await,
        TickOutcome::Checked("natgeo".into())
    );
    let a = svc.watch.get("natgeo").unwrap();
    assert_eq!(
        a.last_check,
        Some(last_good),
        "a check the backend could not make is not a check"
    );
    assert_eq!(a.status.as_deref(), Some("backend_unavailable"));
    let wait = a.next_due - chrono::Utc::now().timestamp();
    assert!(
        (0..=16).contains(&wait),
        "{wait}: retried on the short backend_retry, not a whole interval away"
    );
}

/// A single wordless `503` must not stop the warmer for the life of the process (TC-C052, finding 1).
/// Reading the remembered state, an `unknown` set by such a refusal is not `ok` and stood the warmer
/// down for ever; asking the same gate a page asks, one attempt per health interval is let through, and
/// against a backend that is in fact healthy (its `/health` 404s and names nothing) the next one is
/// answered `200` and clears the state.
#[tokio::test]
async fn a_wordless_refusal_does_not_stop_the_warmer_for_good() {
    let o = Opts {
        health_interval: Duration::from_millis(120),
        // No retries: the first bare `503` is one request and stands the state down as `unknown`.
        max_retries: 0,
        watch: WatchConfig {
            interval: Duration::from_secs(24 * 3600),
            jitter: Duration::ZERO,
            backend_retry: Duration::from_secs(0),
            catch_up_gap: Duration::from_millis(50),
            first_check_jitter: Duration::ZERO,
            ..WatchConfig::default()
        },
        ..Default::default()
    };
    let e = env_with(o).await;
    mount_notify(&e).await;
    // An older backend: `/health` 404s and names no state. natgeo is refused once with a bare `503`
    // and answers well from then on.
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&e.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&e.server)
        .await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/bundle",
        bundle_of("natgeo"),
    )
    .await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/stories",
        page(vec![], None),
    )
    .await;
    mount_json(&e.server, "/api/v1/users/natgeo/highlights", json!([])).await;
    let svc = &e.st.service;
    assert_eq!(watch(&e, "natgeo", json!({})).await.status, StatusCode::OK);
    let now = chrono::Utc::now().timestamp();
    svc.watch.update("natgeo", |a| {
        a.last_check = Some(now - 86_400);
        a.next_due = now - 86_400;
    });

    // The warmer's first pass reaches the backend and is answered the bare `503`: the remembered state
    // is now `unknown`, which reading the state alone would treat as "check nothing" for ever.
    assert_eq!(
        svc.watch_tick().await,
        TickOutcome::Checked("natgeo".into())
    );
    assert_eq!(
        svc.up.backend_status().0,
        BackendState::Unknown,
        "a wordless 503 sets unknown"
    );
    assert_eq!(
        requests_to(&e, "/api/v1/users/natgeo/bundle").await.len(),
        1
    );

    // Overdue again; past the health interval the warmer asks what the request path asks, and this time
    // the one attempt reaches the backend, which answers `200` and clears the state.
    svc.watch
        .update("natgeo", |a| a.next_due = chrono::Utc::now().timestamp());
    tokio::time::sleep(Duration::from_millis(160)).await;
    let started = Instant::now();
    while svc.up.backend_status().0 != BackendState::Ok
        && started.elapsed() < Duration::from_secs(6)
    {
        svc.watch_tick().await;
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        svc.up.backend_status().0,
        BackendState::Ok,
        "a single wordless 503 did not stop the warmer for the life of the process"
    );
    assert!(
        requests_to(&e, "/api/v1/users/natgeo/bundle").await.len() >= 2,
        "the warmer reached the backend again on its own"
    );
}

/// The warmer's question to the gate and the warmer's request are **one** claim on the health slot, not
/// two. `GET /backend` is polled by the web on its own schedule, and a poll that learned nothing hands the
/// minute back at most once an interval; when that one is spent, the warmer's pass is told it may ask and
/// would then be refused by its own gate a moment later — before the fix it wrote the account off
/// (`status`, a `backend_retry` `next_due`) for a request that never left the box. It stands down instead,
/// and stands down only until the interval ends (TC-C052, finding 1).
#[tokio::test]
async fn the_warmer_makes_no_request_its_own_gate_would_refuse() {
    let o = Opts {
        health_interval: Duration::from_millis(400),
        // No retries: the first bare `503` is one request and leaves the state `unknown`.
        max_retries: 0,
        watch: WatchConfig {
            interval: Duration::from_secs(24 * 3600),
            jitter: Duration::ZERO,
            first_check_jitter: Duration::ZERO,
            backend_retry: Duration::from_secs(2),
            catch_up_gap: Duration::from_secs(30),
            ..WatchConfig::default()
        },
        ..Default::default()
    };
    let e = env_with(o).await;
    mount_notify(&e).await;
    // An older backend: `/health` answers 404 and names no state. natgeo refuses once, in words the
    // service cannot place, and answers well from then on.
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&e.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&e.server)
        .await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/bundle",
        bundle_of("natgeo"),
    )
    .await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/stories",
        page(vec![], None),
    )
    .await;
    mount_json(&e.server, "/api/v1/users/natgeo/highlights", json!([])).await;
    let svc = &e.st.service;
    assert_eq!(watch(&e, "natgeo", json!({})).await.status, StatusCode::OK);
    let now = chrono::Utc::now().timestamp();
    svc.watch.update("natgeo", |a| {
        a.last_check = Some(now - 86_400);
        a.next_due = now - 86_400;
    });

    // The warmer's first pass reaches the backend and is answered the wordless `503`: a real request, so
    // writing this off is the ordinary short retry.
    assert_eq!(
        svc.watch_tick().await,
        TickOutcome::Checked("natgeo".into())
    );
    assert_eq!(svc.up.backend_status().0, BackendState::Unknown);
    let asked = requests_to(&e, "/api/v1/users/natgeo/bundle").await.len();
    svc.watch.update("natgeo", |a| {
        a.status = None;
        a.next_due = chrono::Utc::now().timestamp() - 86_400;
    });

    // The web's minute-poll, past the minute the probe above spent: it claims, learns nothing, and hands
    // the minute back — which spends the one hand-back this interval allows.
    tokio::time::sleep(Duration::from_millis(430)).await;
    assert_eq!(
        get(&e.app, "/v1/instagram/backend").await.json["data"]["state"],
        "unknown"
    );

    // The warmer's pass, milliseconds later, still inside the same interval: its gate claims the minute
    // the poll just gave back, `/health` names nothing, and the hand-back it needs for its own request is
    // refused. So the request would be refused by this service's own gate — the pass stands down.
    let before = svc.watch.get("natgeo").unwrap();
    assert_eq!(
        svc.watch_tick().await,
        TickOutcome::Idle,
        "a pass that cannot make its request checks nothing"
    );
    let a = svc.watch.get("natgeo").unwrap();
    assert_eq!(a.last_check, before.last_check, "nothing was checked");
    assert_eq!(
        a.next_due, before.next_due,
        "and no schedule moved for a request that never left the box"
    );
    assert_eq!(a.status, before.status, "and no account was written off");
    assert_eq!(
        requests_to(&e, "/api/v1/users/natgeo/bundle").await.len(),
        asked,
        "and nothing at all went to an account"
    );

    // Past the interval the hand-back is allowed again and the pass reaches the backend: standing down is
    // not the outage-shaped stand-down, and it does not last for the life of the process either.
    tokio::time::sleep(Duration::from_millis(430)).await;
    assert_eq!(
        svc.watch_tick().await,
        TickOutcome::Checked("natgeo".into())
    );
    assert_eq!(
        svc.up.backend_status().0,
        BackendState::Ok,
        "the one attempt the interval allows cleared the state"
    );
    assert_eq!(
        requests_to(&e, "/api/v1/users/natgeo/bundle").await.len(),
        asked + 1
    );
}

/// Waits for `want` requests to reach the mock backend under `prefix`. What follows is timed against these
/// arrivals, so a wait that never lands says which one it was instead of hanging the run.
async fn await_requests(e: &Env, prefix: &str, want: usize) {
    for _ in 0..400 {
        if requests_to(e, prefix).await.len() >= want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("fewer than {want} requests reached {prefix} within 2s");
}

async fn await_state(up: &Upstream, want: BackendState) {
    for _ in 0..400 {
        if up.backend_status().0 == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the remembered state never became {want:?} within 2s");
}

/// Review 6, finding 1: the gate's question and the request the pass was told to make are still two claims
/// on the health slot, and between them the pass holds nothing at all — it is parked in `api_get_low`'s
/// yield behind an owner request. A page that claims the minute the pass handed back keeps it for the whole
/// interval, and the pass is then refused by *its own* gate. That refusal is this service's, never an answer
/// from the backend, so it must not read as one: no account written off, no schedule moved, and the interval
/// costs two `GET /health` and no third (TC-C052, finding 1).
#[tokio::test]
async fn a_pass_the_gate_let_through_and_then_refused_moves_nobody_off() {
    let o = Opts {
        // One interval wide enough to hold a whole pass: its gate question, the minute a state route poll
        // takes back off it, the yield behind the owner's request, and the request itself.
        health_interval: Duration::from_millis(1_200),
        // The pass waits out the owner's request, which is the window the finding is about.
        yield_max: Duration::from_millis(700),
        // No retries: the first bare `503` is one request and leaves the state `unknown`.
        max_retries: 0,
        watch: WatchConfig {
            interval: Duration::from_secs(24 * 3600),
            jitter: Duration::ZERO,
            first_check_jitter: Duration::ZERO,
            backend_retry: Duration::from_secs(2),
            catch_up_gap: Duration::from_secs(30),
            ..WatchConfig::default()
        },
        ..Default::default()
    };
    let e = env_with(o).await;
    mount_notify(&e).await;
    // An older backend: `/health` answers 404 and names no state, so every claim spends its minute learning
    // nothing, and a claimant that came only to ask hands it back.
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&e.server)
        .await;
    // The owner's backlog, four pages through the request lane: `hold` takes the one API slot and answers
    // 300 ms later, and the two pages queued behind it reach their gate question while the backend still
    // answers well — so none of the three claims a health minute. `flip` answers the bare `503` that leaves
    // the remembered state `unknown`, `slow` is still in flight when the warmer's pass starts yielding
    // (that is what keeps the pass parked between its question and its request), and `take` is the page that
    // taps inside that window: it claims the minute the pass handed back and, being a page, keeps it.
    Mock::given(method("GET"))
        .and(path("/api/v1/users/hold/stories"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(page(vec![], None))
                .set_delay(Duration::from_millis(300)),
        )
        .mount(&e.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/flip/stories"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&e.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/take/stories"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&e.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/slow/stories"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_string("gone quiet")
                .set_delay(Duration::from_millis(1_600)),
        )
        .mount(&e.server)
        .await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/bundle",
        bundle_of("natgeo"),
    )
    .await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/stories",
        page(vec![], None),
    )
    .await;
    mount_json(&e.server, "/api/v1/users/natgeo/highlights", json!([])).await;

    let svc = e.st.service.clone();
    let up = svc.up.clone();
    assert_eq!(watch(&e, "natgeo", json!({})).await.status, StatusCode::OK);
    let now = chrono::Utc::now().timestamp();
    svc.watch.update("natgeo", |a| {
        a.last_check = Some(now - 86_400);
        a.next_due = now - 86_400;
    });

    let hold = {
        let up = up.clone();
        tokio::spawn(async move { up.api_get("/api/v1/users/hold/stories").await })
    };
    await_requests(&e, "/api/v1/users/hold", 1).await;
    let flip = {
        let up = up.clone();
        tokio::spawn(async move { up.api_get("/api/v1/users/flip/stories").await })
    };
    // `flip` queues at the slot ahead of `slow`, so it is served first when `hold`'s answer frees the way.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let slow = {
        let up = up.clone();
        tokio::spawn(async move { up.api_get("/api/v1/users/slow/stories").await })
    };
    await_state(&svc.up, BackendState::Unknown).await;
    await_requests(&e, "/api/v1/users/slow", 1).await;
    // The state is `unknown` and the health minute has never been claimed: this pass is the interval's
    // first claimant, so its question is answered by a hand-back and it is let through to ask for the
    // account — and by the time its request asks again, the minute belongs to somebody else.
    assert_eq!(
        requests_to(&e, "/health").await.len(),
        0,
        "no page spent a health minute, so the pass is the first claimant"
    );
    let before = svc.watch.get("natgeo").unwrap();
    let asked = requests_to(&e, "/api/v1/users/natgeo").await.len();
    let asked_bundle = requests_to(&e, "/api/v1/users/natgeo/bundle").await.len();

    let pass = {
        let svc = svc.clone();
        tokio::spawn(async move { svc.watch_tick().await })
    };
    await_requests(&e, "/health", 1).await;
    // The pass has asked, learned nothing and handed the minute back, and holds nothing at all: it is parked
    // in the yield behind `slow` and reaches its own gate a second time only when that yield ends, some
    // 700 ms from here. Inside that window the owner taps another story page, and that page finds the slot
    // free — it claims the minute for the whole interval, and a page never hands a claimed minute back.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let take = {
        let up = up.clone();
        tokio::spawn(async move { up.api_get("/api/v1/users/take/stories").await })
    };
    // Its claim is the interval's second and last `GET /health`; the pass is refused before it could ask a
    // third time.
    await_requests(&e, "/health", 2).await;

    let outcome = tokio::time::timeout(Duration::from_secs(5), pass)
        .await
        .expect("the pass never ended")
        .expect("the pass panicked");
    assert_eq!(
        outcome,
        TickOutcome::Idle,
        "a pass its own gate refused at the request checks nothing"
    );
    let a = svc.watch.get("natgeo").unwrap();
    assert_eq!(a.last_check, before.last_check, "nothing was checked");
    assert_eq!(
        a.next_due, before.next_due,
        "no whole interval moved for a refusal of this service's own"
    );
    assert_eq!(a.status, before.status, "no account was written off");
    assert_eq!(
        requests_to(&e, "/api/v1/users/natgeo").await.len(),
        asked,
        "and nothing went to the account at all"
    );
    assert_eq!(
        requests_to(&e, "/health").await.len(),
        2,
        "the interval's two asks — the pass's question and the page that took the minute — no third"
    );
    // Every page was answered by the backend: none of them met this service's own refusal, which is what
    // leaves the warmer's pass the only caller to do so.
    assert!(
        hold.await.unwrap().is_ok(),
        "`hold` was answered by the backend"
    );
    assert!(
        flip.await.unwrap().is_err(),
        "`flip`'s bare 503 was the backend's answer"
    );
    assert!(
        slow.await.unwrap().is_err(),
        "`slow`'s 503 was the backend's answer"
    );
    assert!(
        take.await.unwrap().is_err(),
        "`take`'s bare 503 was the backend's answer"
    );
    assert_eq!(
        requests_to(&e, "/api/v1/users/take").await.len(),
        1,
        "and it reached the backend with the minute it had claimed"
    );

    // Past the minute that page took, and past the owner's request the pass yielded to, the next pass
    // reaches the backend on the ordinary schedule: standing down for a refusal of this service's own is not
    // the outage-shaped stand-down, and it does not last past the interval either.
    assert_eq!(
        svc.watch_tick().await,
        TickOutcome::Checked("natgeo".into())
    );
    assert_eq!(
        requests_to(&e, "/api/v1/users/natgeo/bundle").await.len(),
        asked_bundle + 1,
        "one request, made when the gate was the pass's to hold"
    );
    assert_eq!(
        svc.up.backend_status().0,
        BackendState::Ok,
        "the one attempt the interval allows cleared the state"
    );
    assert!(
        svc.watch.get("natgeo").unwrap().next_due > now + 86_000,
        "and the schedule it was given is a whole interval, not a short retry"
    );
}

// ---- an account the backend keeps failing for backs off by itself (TC-C057)

/// The catch-up harness with the *shipped* `backend_retry` of five minutes instead of its two seconds,
/// so the waits measured here and the number of them a day holds are the ones a deployment runs.
fn backoff_opts() -> Opts {
    Opts {
        health_interval: Duration::from_millis(200),
        watch: WatchConfig {
            interval: Duration::from_secs(24 * 3600),
            jitter: Duration::ZERO,
            backend_retry: Duration::from_secs(300),
            catch_up_gap: GAP,
            ..Opts::default().watch
        },
        ..Default::default()
    }
}

/// `GET /api/v1/users/{user}/bundle`: a `500` with no state in it, for this one name and no other.
async fn mount_refused(e: &Env, user: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/users/{user}/bundle")))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"detail": "boom"})))
        .mount(&e.server)
        .await;
}

/// Push `user` due and let a pass check it. These tests keep exactly one account overdue at a time, so
/// a pass that checked somebody else is a schedule that moved on its own.
async fn check_now(svc: &Service, user: &str) {
    let now = chrono::Utc::now().timestamp();
    svc.watch.update(user, |a| a.next_due = now);
    for _ in 0..200 {
        if let TickOutcome::Checked(u) = svc.watch_tick().await {
            assert_eq!(u, user, "the pass checked {u} instead of {user}");
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{user} was not checked in 2s of passes");
}

/// What the warmer just wrote as the wait after this name's latest failed check, measured from the
/// failure itself: the pass takes one clock reading for both, so the number is exact.
fn waited_after(svc: &Service, user: &str) -> i64 {
    let a = svc.watch.get(user).expect("the account is watched");
    a.next_due - a.last_failure.expect("a failed check left its moment")
}

/// Wait for the second the last failure was stamped in to pass. Both dates TC-C057 compares are whole
/// seconds, and the rule is *since*: a backend answered well in a later second than the failure. These
/// tests ask twice in a row what a deployment would ask five minutes apart, so without this the excuse
/// would land in the failure's own second and be inside it, and the name would be blamed on the backend.
async fn after_the_failure(svc: &Service, user: &str) {
    let Some(at) = svc.watch.get(user).and_then(|a| a.last_failure) else {
        return; // nothing has failed yet: there is no second to be later than
    };
    for _ in 0..300 {
        if chrono::Utc::now().timestamp() > at {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the clock never passed the failure at {at}");
}

/// Wait for the whole second to advance from wherever the clock stands now. `after_the_failure` crosses the
/// boundary a *failure* needs; this is the same thing for a mark the backend left, which is not stored on
/// any account. Both dates TC-C057 compares are whole seconds, so a fixed millisecond sleep promises
/// nothing: only a crossing makes "since" mean what the rule takes it to mean (round 2, F1).
async fn cross_a_second() {
    let at = chrono::Utc::now().timestamp();
    for _ in 0..300 {
        if chrono::Utc::now().timestamp() > at {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the clock never passed the second {at}");
}

/// The backend answers the watch list and refuses one name with a `500`. That refusal is about the name,
/// so the name's own waits double — five minutes, ten, twenty, forty — until the six-hour ceiling, while
/// the accounts it answers keep the schedule they had (TC-C057, points 1, 2 and 4). The healthy neighbour
/// read here is the point of this test: its answer moves the well mark *first*, so the warmer never has to
/// ask `GET /health` about the refused name at all (round 3, F1).
#[tokio::test]
async fn a_name_the_backend_refuses_while_it_answers_the_rest_doubles_its_own_waits() {
    let e = env_with(backoff_opts()).await;
    mount_notify(&e).await;
    let names = ten_overdue(&e, 2 * 86_400).await;
    // `GET /health` says `ok`; for u0…u8 `GET /api/v1/users/{u}/bundle`, `/stories` and `/highlights`
    // are there; `GET /api/v1/users/u9/bundle` is the one name refused with a `500`.
    mount_ready(&e, names.iter().take(9).map(String::as_str)).await;
    mount_refused(&e, "u9").await;
    let svc = &e.st.service;

    // The outage-shaped backlog first: all ten caught up a gap at a time, the refused name last of them.
    let started = Instant::now();
    let mut checked: Vec<(String, Duration)> = Vec::new();
    while checked.len() < names.len() && started.elapsed() < Duration::from_secs(25) {
        let at = started.elapsed();
        if let TickOutcome::Checked(u) = svc.watch_tick().await {
            checked.push((u, at));
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(checked.len(), names.len(), "the backlog was not caught up");
    assert_caught_up(&names, &checked, GAP);
    let last_good = svc.watch.get("u9").unwrap().last_check;
    let mut waits = vec![waited_after(svc, "u9")];
    let health_before = requests_to(&e, "/health").await.len();

    // Eleven failures of the one name in all. A healthy account is read before each, in a later second
    // than the last failure: that answer is what makes this one about the account, and it arrives before
    // the pass could think of asking the backend anything.
    for _ in 1..11 {
        after_the_failure(svc, "u9").await;
        check_now(svc, "u0").await;
        check_now(svc, "u9").await;
        waits.push(waited_after(svc, "u9"));
    }
    assert_eq!(
        waits,
        vec![300, 600, 1_200, 2_400, 4_800, 9_600, 19_200, 21_600, 21_600, 21_600, 21_600],
        "the wait doubles from backend_retry and stops at the six hours, not at the interval"
    );
    assert_eq!(
        requests_to(&e, "/health").await.len(),
        health_before,
        "and the mark answered the question every time: this run asked the backend nothing (round 3, F1)"
    );

    let a = svc.watch.get("u9").unwrap();
    assert_eq!(
        a.failed, 11,
        "the run of failures about this name is counted"
    );
    assert_eq!(
        a.status.as_deref(),
        Some("error"),
        "the apps are told this account could not be read, not that the backend is down"
    );
    assert_eq!(
        a.last_check, last_good,
        "a check that failed is still not a check"
    );
    let row = get(&e.app, "/v1/instagram/watch").await.json["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["username"].as_str() == Some("u9"))
        .cloned()
        .unwrap();
    assert_eq!(row["status"], "error", "and that is what the list answers");

    // What the doubling buys, counted off the waits the warmer actually wrote: a day of this name.
    let day = 86_400;
    let (mut at, mut reads) = (0, 1);
    for &w in &waits {
        if at + w > day {
            break;
        }
        at += w;
        reads += 1;
    }
    assert_eq!(
        reads,
        10,
        "ten reads of the first day, not the {} the same five minutes made while the retry was flat",
        day / 300
    );

    // The nine the backend answers keep their own schedule: none was pulled into the doubling, and only
    // the one this test used to prove the backend well was asked again.
    let now = chrono::Utc::now().timestamp();
    for u in names.iter().take(9) {
        let o = svc.watch.get(u).unwrap();
        assert_eq!(
            o.failed, 0,
            "{u} answers: it has no run of failures to back off"
        );
        assert_eq!(o.status, None, "{u} has nothing to report about itself");
        assert!(
            o.next_due > now + 86_000,
            "{u} is a whole interval ahead, not retried short because its neighbour is dead"
        );
        let want = if u.as_str() == "u0" { 11 } else { 1 };
        assert_eq!(
            requests_to(&e, &format!("/api/v1/users/{u}/bundle"))
                .await
                .len(),
            want,
            "{u}'s bundle was asked {want} times and never more"
        );
    }
}

/// The same list while the backend is failing for everybody: nothing is asked, so nothing is blamed and
/// no account is pushed a whole interval away by an outage. When it answers again the ten are caught up
/// a gap at a time and only then does the refused name's first failure count as its own — on the
/// ordinary short retry (TC-C057, point 3, and TC-C052, fix 5).
#[tokio::test]
async fn an_outage_blames_nobody_and_is_nobody_s_backoff() {
    let e = env_with(catch_up_opts()).await;
    mount_notify(&e).await;
    let stale = 2 * 86_400;
    // `GET /health` and every `GET /api/v1/users/{u}/bundle`: `503 needs_account_check`.
    mount_not_ready(&e, chrono::Utc::now().timestamp() - stale).await;
    let names = ten_overdue(&e, stale).await;
    let svc = &e.st.service;
    let before: Vec<(i64, i64)> = names
        .iter()
        .map(|u| {
            let a = svc.watch.get(u).unwrap();
            (a.last_check.unwrap(), a.next_due)
        })
        .collect();

    for _ in 0..8 {
        assert_eq!(svc.watch_tick().await, TickOutcome::Idle);
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    assert_eq!(requests_to(&e, "/api/v1/users/").await.len(), 0);
    for (u, (last, due)) in names.iter().zip(&before) {
        let a = svc.watch.get(u).unwrap();
        assert_eq!(a.failed, 0, "{u}: an outage is not this account's failure");
        assert_eq!(a.status, None, "{u} has nothing written about it");
        assert_eq!(a.last_check, Some(*last), "{u} was never checked");
        assert_eq!(a.next_due, *due, "{u} is still overdue, not backed off");
    }

    // It answers again — for every name but one, which it refuses with a `500`
    // (`GET /api/v1/users/u9/bundle`). The backlog is worked off a gap at a time, and this is the
    // service's first chance to say anything about u9.
    e.server.reset().await;
    mount_notify(&e).await;
    mount_ready(&e, names.iter().take(9).map(String::as_str)).await;
    mount_refused(&e, "u9").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    let mut checked: Vec<(String, Duration)> = Vec::new();
    while checked.len() < names.len() && started.elapsed() < Duration::from_secs(25) {
        let at = started.elapsed();
        if let TickOutcome::Checked(u) = svc.watch_tick().await {
            checked.push((u, at));
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(checked.len(), names.len(), "the ten were not caught up");
    assert_caught_up(&names, &checked, GAP);

    let a = svc.watch.get("u9").unwrap();
    assert_eq!(
        a.failed, 1,
        "the whole outage counted as nothing, and the one failure since is the first of its own"
    );
    assert_eq!(a.status.as_deref(), Some("error"));
    assert_eq!(
        waited_after(svc, "u9"),
        2,
        "the first of them is still the flat backend_retry, not a doubled wait"
    );
    let now = chrono::Utc::now().timestamp();
    for u in names.iter().take(9) {
        let o = svc.watch.get(u).unwrap();
        assert_eq!(o.failed, 0, "{u} answers well after the outage");
        assert_eq!(o.status, None);
        assert!(
            o.next_due > now + 86_000,
            "{u} is caught up on its own interval"
        );
    }
}

/// A restart in the middle of the doubling: the count is kept with the account in `watch.json`, so the
/// second process carries on from the fortieth minute rather than starting the five again (TC-C057,
/// point 4). Since round 4 the *wait* is kept with it, and the two failures the new process makes are
/// there to show where each answer comes from: the first rides the probe at the head of the pass, the
/// second can only be carried by the fresh question (round 4, F2, F3).
#[tokio::test]
async fn a_restart_in_the_middle_of_the_doubling_keeps_the_count() {
    let o = backoff_opts();
    let e = env_with(backoff_opts()).await;
    mount_notify(&e).await;
    // `GET /health` says `ok` and `GET /api/v1/users/u0/bundle` (with its stories and highlights) is
    // answered; `GET /api/v1/users/u9/bundle` is refused with a `500`.
    mount_ready(&e, ["u0"]).await;
    mount_refused(&e, "u9").await;
    let svc = e.st.service.clone();
    let now = chrono::Utc::now().timestamp();
    for u in ["u0", "u9"] {
        assert_eq!(watch(&e, u, json!({})).await.status, StatusCode::OK, "{u}");
    }
    // u0 is the account this test reads to prove the backend answers; u9 is due tomorrow. Nothing is
    // overdue unless this test pushes it due, and both keep a `last_check` so neither is treated as a
    // fresh watch's baseline with its own 20 s spacing.
    svc.watch.update("u0", |a| {
        a.last_check = Some(now - 86_400);
        a.next_due = now;
    });
    svc.watch.update("u9", |a| {
        a.last_check = Some(now - 600);
        a.next_due = now + 86_400;
    });

    for want in [300, 600, 1_200] {
        after_the_failure(&svc, "u9").await;
        check_now(&svc, "u0").await;
        check_now(&svc, "u9").await;
        assert_eq!(
            waited_after(&svc, "u9"),
            want,
            "the wait before the restart"
        );
    }
    let stored = svc.watch.get("u9").unwrap();
    assert_eq!(stored.failed, 3);
    assert!(
        stored.next_due > chrono::Utc::now().timestamp(),
        "the name is backed off into the future, which is what the restart is about to do to it"
    );
    let due_before = stored.next_due;

    // The restart: a service over the same watch file.
    let svc2 = std::sync::Arc::new(
        Service::new(
            Upstream::new(secretary_instagram::upstream::UpstreamConfig {
                base: e.server.uri(),
                media_base_override: Some(format!("{}/cdn", e.server.uri())),
                api_interval: o.api_interval,
                health_interval: o.health_interval,
                ..Default::default()
            })
            .unwrap(),
            secretary_instagram::cache::DiskCache::new(e.dir.path().join("cache4"), 1 << 20)
                .unwrap(),
            secretary_instagram::recent::Recent::open(e.dir.path().join("recent4.json")),
            secretary_instagram::media::Signer::new(KEY.to_vec()),
            {
                let mut c = ServiceConfig::new(
                    e.dir.path().join("spool4"),
                    e.server.uri(),
                    e.dir.path().join("state"),
                );
                c.notify_url = Some(e.server.uri());
                c.notify_token_file = Some(e.dir.path().join("notify.token"));
                c.watch = o.watch.clone();
                c
            },
        )
        .unwrap(),
    );

    let a = svc2.watch.get("u9").unwrap();
    assert_eq!(a.failed, 3, "the count is the account's, not the process's");
    assert_eq!(
        a.status.as_deref(),
        Some("error"),
        "and so is what it reads as"
    );
    assert!(a.last_failure.is_some(), "and when it last failed");
    assert_eq!(
        a.next_due, due_before,
        "and the wait it was given survives the boot: the window `reschedule_watched` keeps is measured \
         from the last check that answered, and this is outside it"
    );

    // The new process has heard nothing about the backend, so its first pass learns it from the health
    // question at the head of the pass (TC-C052's `refresh_backend_if_unheard`, not TC-C057's), and the
    // neighbour read it makes moves the same mark with it. That answer at the head is the only one this
    // process will ever get there, and the first failure after the boot is built to ride on it.
    let health_before = requests_to(&e, "/health").await.len();
    check_now(&svc2, "u0").await;
    assert_eq!(
        requests_to(&e, "/health").await.len(),
        health_before + 1,
        "the one question of the new process's first pass was the head's, because it had heard nothing"
    );

    // A restart that takes a moment to come back leaves the failure on the disk behind the answer the new
    // process reads now, and that is the case the first failure is about. The harness has compressed
    // forty-five minutes into milliseconds, so here the gap is written rather than waited out (round 4, F3).
    svc2.watch.update("u9", |a| {
        a.last_failure = Some(chrono::Utc::now().timestamp() - 600);
    });
    // And this failure has to be stamped in a second later than the mark above, or the pass below it cannot
    // say which of the two answers carried it.
    cross_a_second().await;
    check_now(&svc2, "u9").await;
    assert_eq!(
        waited_after(&svc2, "u9"),
        2_400,
        "the doubling goes on from the stored count instead of starting again at five minutes"
    );
    assert_eq!(svc2.watch.get("u9").unwrap().failed, 4);
    assert_eq!(
        requests_to(&e, "/health").await.len(),
        health_before + 1,
        "and it went on without asking anything: the head's answer is later than the failure the disk \
         carried, so the mark settles whose it was by itself (round 4, F3)"
    );

    // The next failure in the same process has nothing left to lean on. The probe at the head is spent for
    // the life of the process, the refused read said nothing about the backend, and the mark stands in a
    // second that is not later than the failure `cross_a_second` put behind it — and a well-signal that is
    // not later excuses nobody (round 2, F1). Only the round-3 question can carry the doubling from here, so
    // this is the pass it is pinned on (round 4, F3).
    let health_before = requests_to(&e, "/health").await.len();
    after_the_failure(&svc2, "u9").await;
    check_now(&svc2, "u9").await;
    assert_eq!(
        requests_to(&e, "/health").await.len(),
        health_before + 1,
        "the backend was asked again, and it was the failure that asked"
    );
    assert_eq!(
        waited_after(&svc2, "u9"),
        4_800,
        "and the answer is what the doubled wait was measured from"
    );
    assert_eq!(svc2.watch.get("u9").unwrap().failed, 5);
}

/// Round 3, F1, at the shape the live incident had: two names on a list of ten that the backend refuses
/// with a `500` every single time, and eight it reads once an interval. Once the catch-up is over nothing
/// answers *for* them — the only thing the backend says is what `GET /health` says when the warmer asks —
/// and each dead name still doubles away to the six-hour ceiling instead of being retried flat for ever.
///
/// Fake answers: `GET /health` says `ok`; `GET /api/v1/users/{u0…u7}/bundle`, `/stories` and `/highlights`
/// are there; `GET /api/v1/users/u8/bundle` and `GET /api/v1/users/u9/bundle` are `500`.
#[tokio::test]
async fn two_dead_names_with_nobody_left_to_answer_are_backed_off_by_the_health_answer() {
    let e = env_with(backoff_opts()).await;
    mount_notify(&e).await;
    let names = ten_overdue(&e, 2 * 86_400).await;
    mount_ready(&e, names.iter().take(8).map(String::as_str)).await;
    mount_refused(&e, "u8").await;
    mount_refused(&e, "u9").await;
    let svc = &e.st.service;

    // The backlog first, so the ten are on their own schedules and none of them is overdue on its own.
    let started = Instant::now();
    let mut checked: Vec<(String, Duration)> = Vec::new();
    while checked.len() < names.len() && started.elapsed() < Duration::from_secs(25) {
        let at = started.elapsed();
        if let TickOutcome::Checked(u) = svc.watch_tick().await {
            checked.push((u, at));
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(checked.len(), names.len(), "the backlog was not caught up");
    assert_caught_up(&names, &checked, GAP);
    let mut w8 = vec![waited_after(svc, "u8")];
    let mut w9 = vec![waited_after(svc, "u9")];
    let health_before = requests_to(&e, "/health").await.len();

    // Twenty-two failures between the two of them, twenty of them here, with no healthy read anywhere
    // among them. Each name waits out its own failure's second first, which is what a deployment does
    // five minutes later.
    for _ in 1..11 {
        after_the_failure(svc, "u8").await;
        check_now(svc, "u8").await;
        // Past this harness's health minute (200 ms), so u9's question is one the cap lets through
        // rather than one somebody else spent a heartbeat ago.
        tokio::time::sleep(Duration::from_millis(240)).await;
        after_the_failure(svc, "u9").await;
        check_now(svc, "u9").await;
        tokio::time::sleep(Duration::from_millis(240)).await;
        w8.push(waited_after(svc, "u8"));
        w9.push(waited_after(svc, "u9"));
    }
    let want = vec![
        300, 600, 1_200, 2_400, 4_800, 9_600, 19_200, 21_600, 21_600, 21_600, 21_600,
    ];
    assert_eq!(
        w8, want,
        "u8: the doubling runs from backend_retry to six hours with nothing but health to excuse it"
    );
    assert_eq!(
        w9, want,
        "u9: the second dead name is not the one the health minute runs out on"
    );
    for u in ["u8", "u9"] {
        let a = svc.watch.get(u).unwrap();
        assert_eq!(a.failed, 11, "{u}: the catch-up's failure and ten here");
        assert_eq!(
            a.status.as_deref(),
            Some("error"),
            "{u} reads as unreadable"
        );
    }

    // What that costs the backend: at most one fresh question per failed check, which is the cap
    // `asked_whether_ready` keeps, and at least one — these names were excused by `GET /health` alone.
    let asks = requests_to(&e, "/health").await.len() - health_before;
    assert!(
        (1..=w8.len() + w9.len()).contains(&asks),
        "{asks} health questions for {} failed checks: the cap holds, and something asked",
        w8.len() + w9.len()
    );

    // And the eight that answer were read exactly once each: the doubling below has no neighbour to lean
    // on, and they are nobody's business while it runs.
    let now = chrono::Utc::now().timestamp();
    for u in names.iter().take(8) {
        assert_eq!(
            requests_to(&e, &format!("/api/v1/users/{u}/bundle"))
                .await
                .len(),
            1,
            "{u} was read once, in the catch-up, and never again"
        );
        let o = svc.watch.get(u).unwrap();
        assert_eq!(o.failed, 0, "{u} answers: no run of failures to back off");
        assert!(o.next_due > now + 86_000, "{u} keeps its own interval");
    }

    // A day of one dead name, counted off the waits the warmer wrote: ten reads, then four a day.
    let day = 86_400;
    let (mut at, mut first_day) = (0, 1);
    for &w in &w8 {
        if at + w > day {
            break;
        }
        at += w;
        first_day += 1;
    }
    assert_eq!(
        first_day,
        10,
        "ten reads the first day, not the {} a flat five minutes makes",
        day / 300
    );
    let steady = *w8.last().unwrap();
    assert_eq!(
        day / steady,
        4,
        "and the wait it settles on is six hours, which a day holds four times"
    );
}

/// The same measurement on the smallest list there is: one watched name, and the backend answers nothing
/// about it but `GET /health`. This is the number `docs/instagram.md` gives the operator.
///
/// Fake answers: `GET /health` says `ok`, `GET /api/v1/users/unwatched/bundle` (with its stories and
/// highlights) is there for a name nobody watches, and `GET /api/v1/users/dead/bundle` is a `500`.
#[tokio::test]
async fn a_list_of_one_refused_name_is_read_ten_times_a_day_then_four() {
    let e = env_with(backoff_opts()).await;
    mount_notify(&e).await;
    mount_ready(&e, ["unwatched"]).await;
    mount_refused(&e, "dead").await;
    let svc = &e.st.service;
    assert_eq!(
        watch(&e, "dead", json!({})).await.status,
        StatusCode::OK,
        "the one account on the list"
    );
    let now = chrono::Utc::now().timestamp();
    svc.watch.update("dead", |a| {
        a.last_check = Some(now - 2 * 86_400);
        a.next_due = now;
    });

    check_now(svc, "dead").await;
    let mut waits = vec![waited_after(svc, "dead")];
    let health_before = requests_to(&e, "/health").await.len();
    for _ in 1..10 {
        after_the_failure(svc, "dead").await;
        check_now(svc, "dead").await;
        waits.push(waited_after(svc, "dead"));
    }
    assert_eq!(
        waits,
        vec![300, 600, 1_200, 2_400, 4_800, 9_600, 19_200, 21_600, 21_600, 21_600],
        "one name, nothing else to answer for it, and the waits still double to six hours"
    );
    let asks = requests_to(&e, "/health").await.len() - health_before;
    assert!(
        (1..=waits.len() - 1).contains(&asks),
        "{asks} questions for the {} failures after the first: it asked, and not twice for one",
        waits.len() - 1
    );
    let a = svc.watch.get("dead").unwrap();
    assert_eq!(a.failed, 10);
    assert_eq!(a.status.as_deref(), Some("error"));

    let day = 86_400;
    let (mut at, mut first_day) = (0, 1);
    for &w in &waits {
        if at + w > day {
            break;
        }
        at += w;
        first_day += 1;
    }
    assert_eq!(
        first_day,
        10,
        "the operator's number: ten reads the first day, not the {} a flat five minutes makes",
        day / 300
    );
    assert_eq!(
        day / *waits.last().unwrap(),
        4,
        "and four a day every day after it"
    );
}

/// A backend that cannot be asked whether it is ready, because it has no `GET /health` that names a state:
/// an older deployment, or a proxy with no such route. Round 3's question is then answered by nothing, and
/// by decision an account is never blamed on a backend this service cannot read — so none of TC-C057 applies
/// and the name keeps TC-C052's rule exactly: a flat `backend_retry`, `backend_unavailable`, and a count that
/// never grows (round 4, F4 for the wiring, F5 for what it costs). The 288 reads a day this change was written
/// against are what such a backend still costs, and the tests above are the ones that stop it being a lie.
///
/// Fake answers: `GET /api/v1/users/dead/bundle` → `500 {"detail":"boom"}`, and nothing mounted on
/// `GET /health` at all — the harness's own 404, which names no state.
#[tokio::test]
async fn a_health_that_names_no_state_blames_nobody_and_doubles_nothing() {
    let e = env_with(backoff_opts()).await;
    mount_notify(&e).await;
    mount_refused(&e, "dead").await;
    let svc = &e.st.service;
    watch(&e, "dead", json!({})).await;
    let now = chrono::Utc::now().timestamp();
    svc.watch.update("dead", |a| {
        a.last_check = Some(now - 600);
        a.next_due = now;
    });

    for round in 1..=4 {
        after_the_failure(svc, "dead").await;
        check_now(svc, "dead").await;
        let a = svc.watch.get("dead").unwrap();
        assert_eq!(
            a.failed, 0,
            "round {round}: an unreadable backend counts nothing"
        );
        assert_eq!(
            a.status.as_deref(),
            Some("backend_unavailable"),
            "round {round}: and says so as the backend's, not the name's"
        );
        let waited = waited_after(svc, "dead");
        assert!(
            (300..=315).contains(&waited),
            "round {round}: the flat backend_retry plus its jitter, never a step of the doubling: {waited}"
        );
    }
    // A day of flat five-minute retries: the number the doubling exists to avoid, and the number this
    // backend still costs, because the pass can never be told the name is its own fault.
    let flat = 300;
    assert_eq!(
        86_400 / flat,
        288,
        "against the ten passes and four a day the same name costs once the health can be answered"
    );
}
