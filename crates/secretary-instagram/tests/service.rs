//! End to end against a mock backend, a mock Instagram CDN and a mock lucina-media (wiremock),
//! through the real router: gateway, signed URLs, cache, rate limits, save.

mod common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::*;
use secretary_instagram::media::{cache_key, Signer};
use secretary_instagram::service::TickOutcome;
use serde_json::{json, Value};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, ResponseTemplate};

// ---- gateway --------------------------------------------------------------------------------

#[tokio::test]
async fn every_route_but_signed_media_needs_the_gateway_header() {
    let e = env().await;
    let routes = [
        ("GET", "/v1/instagram/status"),
        ("GET", "/v1/instagram/profile/natgeo"),
        ("GET", "/v1/instagram/posts/natgeo"),
        ("GET", "/v1/instagram/reels/natgeo"),
        ("GET", "/v1/instagram/stories/natgeo"),
        ("GET", "/v1/instagram/highlights/natgeo"),
        ("GET", "/v1/instagram/highlights/items?id=highlight:1"),
        (
            "GET",
            "/v1/instagram/resolve?url=https://www.instagram.com/p/DeXzbFEl5DG/",
        ),
        ("GET", "/v1/instagram/recent"),
        ("POST", "/v1/instagram/save"),
    ];
    for (m, uri) in routes {
        for gw in [
            None,
            Some("wrong"),
            Some(""),
            Some("gateway-secret-for-test"),
        ] {
            let r = send(&e.app, m, uri, gw, Some(json!({"items": []})), &[]).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {uri} with {gw:?}");
            assert_eq!(r.json["error"], "unauthorized");
        }
    }
    // Nothing reached the backend.
    assert_eq!(e.server.received_requests().await.unwrap().len(), 0);
    let r = get(&e.app, "/v1/instagram/status").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["ok"], true);
}

// ---- profile and items ----------------------------------------------------------------------

#[tokio::test]
async fn the_profile_has_only_our_signed_urls_and_drops_foreign_hosts() {
    let e = env().await;
    let mut b = bundle();
    // A media item whose URL points somewhere else is dropped, never signed.
    b["posts"]["items"].as_array_mut().unwrap().push(json!({
        "id": "DeEVIL", "media_type": "image", "thumbnail_url": "https://evil.test/t.jpg",
        "media_url": worker("https://evil.test/x.jpg"), "caption": null, "taken_at": null,
        "like_count": 0, "comment_count": 0, "is_video": false, "carousel_urls": []
    }));
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", b).await;

    let r = get(&e.app, "/v1/instagram/profile/@NatGeo").await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.bytes)
    );
    let text = String::from_utf8_lossy(&r.bytes).to_string();
    assert!(
        !text.contains("workers.dev") && !text.contains("yodams") && !text.contains("evil.test"),
        "{text}"
    );
    let d = &r.json["data"];
    assert_eq!(d["profile"]["username"], "natgeo");
    assert_eq!(d["profile"]["fullName"], "National Geographic");
    assert_eq!(d["profile"]["isVerified"], true);
    assert_eq!(d["profile"]["followerCount"], 1000);
    assert_eq!(d["highlights"][0]["title"], "BOTW");
    assert_eq!(d["highlights"][0]["mediaCount"], 3);

    let items = d["posts"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "the foreign item is dropped");
    assert_eq!(d["posts"]["nextCursor"], "CUR1");
    assert_eq!(items[0]["kind"], "image");
    assert_eq!(items[0]["caption"], "caption of DeAAAAAAAA1");
    assert_eq!(items[0]["takenAt"], 1_700_000_000);
    assert_eq!(
        items[0]["permalink"],
        "https://www.instagram.com/p/DeAAAAAAAA1/"
    );
    assert_eq!(items[1]["kind"], "video");
    assert_eq!(items[2]["kind"], "carousel");
    let kids = items[2]["children"].as_array().unwrap();
    assert_eq!(kids.len(), 3);
    assert_eq!(kids[0]["kind"], "image");
    assert_eq!(kids[1]["kind"], "video");
    assert_eq!(kids[1]["thumbUrl"], Value::Null);

    let mut urls = Vec::new();
    all_urls(d, &mut urls);
    assert!(urls.len() >= 10);
    for u in urls {
        assert!(u.starts_with("/v1/instagram/s/"), "{u}");
    }
}

/// Recorded from the backend on 2026-10-29 (the bundle's posts cut to two).
fn recorded(name: &str) -> Value {
    let text = match name {
        "bundle" => include_str!("fixtures/natgeo.bundle.json"),
        "highlights" => include_str!("fixtures/natgeo.hl.json"),
        "items" => include_str!("fixtures/natgeo.items.json"),
        _ => unreachable!(),
    };
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn highlights_left_out_of_the_bundle_come_from_the_highlights_list() {
    let e = env().await;
    assert_eq!(recorded("bundle")["highlights"], json!([]));
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", recorded("bundle")).await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/highlights",
        recorded("highlights"),
    )
    .await;
    mount_json(&e.server, "/api/v1/highlights/items", recorded("items")).await;

    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.json["data"]["refreshing"], true,
        "the tray comes behind the answer"
    );
    let r = settled(&e.app, "natgeo").await;
    let d = &r.json["data"];
    assert_eq!(d["profile"]["username"], "natgeo");
    assert_eq!(d["posts"]["items"].as_array().unwrap().len(), 2);
    let hs = d["highlights"].as_array().unwrap();
    assert_eq!(hs.len(), 1);
    assert_eq!(hs[0]["id"], "highlight:18023864549864045");
    assert_eq!(hs[0]["title"], "BOTW 2027");
    assert!(
        hs[0]["coverUrl"]
            .as_str()
            .unwrap()
            .starts_with("/v1/instagram/s/"),
        "{}",
        hs[0]["coverUrl"]
    );
    assert_eq!(
        hs[0]["mediaCount"],
        Value::Null,
        "the backend's 0 is not a count"
    );

    // The highlights route shares the profile's cache entry.
    let r = get(&e.app, "/v1/instagram/highlights/natgeo").await;
    assert_eq!(r.json["data"]["items"][0]["title"], "BOTW 2027");
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/highlights").await, 1);

    let r = get(
        &e.app,
        "/v1/instagram/highlights/items?id=highlight%3A18023864549864045",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["data"]["items"].as_array().unwrap().len(), 4);
    assert_eq!(r.json["data"]["nextCursor"], Value::Null);
}

#[tokio::test]
async fn empty_highlights_are_retried_by_profile_and_list_even_from_an_old_cache() {
    use sha2::{Digest, Sha256};
    let e = env().await;
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", recorded("bundle")).await;
    // Simulate an empty tray cached by the previous service version.
    let key = hex::encode(&Sha256::digest(b"/api/v1/users/natgeo/highlights")[..16]);
    e.st.service.cache.put(&key, &"[]".to_string());
    let empty = Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/highlights"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount_as_scoped(&e.server)
        .await;
    let r = settled(&e.app, "natgeo").await;
    assert_eq!(r.json["data"]["highlights"], json!([]));
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/highlights").await, 1);
    drop(empty);
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/highlights",
        recorded("highlights"),
    )
    .await;
    // An empty tray answers at once and is asked again behind the answer, sooner than a full one.
    let r = get(&e.app, "/v1/instagram/highlights/natgeo").await;
    assert_eq!(r.json["data"]["items"], json!([]));
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/highlights").await, 1);
    e.st.service
        .store
        .update_profile("natgeo", |d| d.highlights_at = 1);
    e.st.service.refresh_account("natgeo").await.unwrap();
    let r = get(&e.app, "/v1/instagram/highlights/natgeo").await;
    assert_eq!(r.json["data"]["items"][0]["title"], "BOTW 2027");
    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(r.json["data"]["highlights"][0]["title"], "BOTW 2027");
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/highlights").await, 2);
}

#[tokio::test]
async fn a_private_profile_never_asks_for_the_highlights_list() {
    let e = env().await;
    let mut b = recorded("bundle");
    b["profile"]["is_private"] = json!(true);
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", b).await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/highlights",
        recorded("highlights"),
    )
    .await;
    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["data"]["highlights"], json!([]));
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/highlights").await, 0);
}

#[tokio::test]
async fn a_bundle_with_highlights_needs_no_second_call() {
    let e = env().await;
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", bundle()).await;
    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(r.json["data"]["highlights"][0]["title"], "BOTW");
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/highlights").await, 0);
}

#[tokio::test]
async fn a_failing_highlights_list_still_gives_the_profile() {
    let e = env().await;
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", recorded("bundle")).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/highlights"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&e.server)
        .await;
    let r = settled(&e.app, "natgeo").await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.bytes)
    );
    assert_eq!(r.json["data"]["profile"]["username"], "natgeo");
    assert_eq!(r.json["data"]["highlights"], json!([]));
    assert!(count(&e.server, "/api/v1/users/natgeo/highlights").await >= 1);
}

#[tokio::test]
async fn bad_input_is_a_400_and_never_reaches_the_backend() {
    let e = env().await;
    for uri in [
        "/v1/instagram/profile/a%20b",
        "/v1/instagram/profile/..%2Fx",
        "/v1/instagram/posts/x?cursor=a%20b",
        "/v1/instagram/highlights/items?id=notahighlight",
        "/v1/instagram/highlights/items",
        "/v1/instagram/resolve?url=https://evil.test/p/abc/",
        "/v1/instagram/resolve?url=https://www.instagram.com/natgeo/",
        "/v1/instagram/resolve",
    ] {
        let r = get(&e.app, uri).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(r.json["error"], "bad_request");
    }
    assert_eq!(e.server.received_requests().await.unwrap().len(), 0);
}

#[tokio::test]
async fn stories_highlights_reels_resolve_and_not_found() {
    let e = env().await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/stories",
        page(
            vec![
                item("4015963173684253222", "video", "s1.mp4", &[]),
                item("4015963173684253223", "image", "s2.jpg", &[]),
            ],
            None,
        ),
    )
    .await;
    mount_json(&e.server, "/api/v1/users/natgeo/highlights", json!([{"id": "highlight:1", "title": "A", "cover_url": worker(&cdn("h.jpg")), "media_count": 2}])).await;
    mount_json(
        &e.server,
        "/api/v1/highlights/items",
        page(vec![item("111", "image", "h1.jpg", &[])], Some("NEXT")),
    )
    .await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/reels",
        page(
            vec![item("DeRRRRRRRR1", "video", "r1.mp4", &[])],
            Some("RC2"),
        ),
    )
    .await;
    mount_json(
        &e.server,
        "/api/v1/resolve",
        page(
            vec![item(
                "DeXzbFEl5DG",
                "carousel",
                "x0.jpg",
                &["x0.jpg", "x1.jpg"],
            )],
            None,
        ),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/ghost/stories"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"detail": "User not found"})))
        .mount(&e.server)
        .await;

    let r = get(&e.app, "/v1/instagram/stories/natgeo").await;
    assert_eq!(r.status, StatusCode::OK);
    let items = r.json["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["kind"], "video");
    assert_eq!(
        items[0]["permalink"],
        Value::Null,
        "story ids are numeric: no permalink"
    );
    assert_eq!(r.json["data"]["nextCursor"], Value::Null);

    let r = get(&e.app, "/v1/instagram/highlights/natgeo").await;
    assert_eq!(r.json["data"]["items"][0]["id"], "highlight:1");
    assert!(r.json["data"]["items"][0]["coverUrl"]
        .as_str()
        .unwrap()
        .starts_with("/v1/instagram/s/"));

    let r = get(
        &e.app,
        "/v1/instagram/highlights/items?id=highlight%3A1&cursor=abc",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["data"]["nextCursor"], "NEXT");
    let seen = e.server.received_requests().await.unwrap();
    let hi = seen
        .iter()
        .find(|r| r.url.path() == "/api/v1/highlights/items")
        .unwrap();
    assert_eq!(hi.url.query(), Some("id=highlight%3A1&cursor=abc"));

    let r = get(&e.app, "/v1/instagram/reels/natgeo?cursor=RC1").await;
    assert_eq!(r.json["data"]["items"][0]["kind"], "video");
    assert_eq!(
        r.json["data"]["items"][0]["permalink"],
        "https://www.instagram.com/reel/DeRRRRRRRR1/"
    );
    assert_eq!(r.json["data"]["nextCursor"], "RC2");
    let seen = e.server.received_requests().await.unwrap();
    assert!(seen.iter().any(
        |r| r.url.path() == "/api/v1/users/natgeo/reels" && r.url.query() == Some("cursor=RC1")
    ));

    let r = get(
        &e.app,
        "/v1/instagram/resolve?url=https%3A%2F%2Fwww.instagram.com%2Fp%2FDeXzbFEl5DG%2F",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["data"]["items"][0]["kind"], "carousel");
    assert_eq!(
        r.json["data"]["items"][0]["children"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let r = get(&e.app, "/v1/instagram/stories/ghost").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json["error"], "not_found");
}

#[tokio::test]
async fn upstream_json_is_cached_for_a_short_time() {
    let e = env().await;
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", bundle()).await;
    for _ in 0..3 {
        assert_eq!(
            get(&e.app, "/v1/instagram/profile/natgeo").await.status,
            StatusCode::OK
        );
    }
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/bundle").await, 1);
}

fn json_key(p: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(&Sha256::digest(p.as_bytes())[..16])
}

/// Waits for the backend to have been asked `n` times for `prefix` (a refresh runs behind the
/// answer), at most two seconds.
async fn wait_for_count(server: &wiremock::MockServer, prefix: &str, n: usize) {
    for _ in 0..200 {
        if count(server, prefix).await >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the backend was not asked for {prefix} {n} times");
}

#[tokio::test]
async fn an_older_copy_answers_at_once_and_is_refreshed_behind_it() {
    let e = env().await;
    // Yesterday's warmer pass: an older name.
    let mut old = bundle();
    old["profile"]["full_name"] = json!("Old Name");
    e.st.service.cache.put_aged(
        &json_key("/api/v1/users/natgeo/bundle"),
        &old.to_string(),
        Duration::from_secs(20 * 3600),
    );
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(bundle())
                .set_delay(Duration::from_millis(1500)),
        )
        .mount(&e.server)
        .await;
    let t = Instant::now();
    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert!(
        t.elapsed() < Duration::from_millis(1000),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["data"]["profile"]["fullName"], "Old Name");
    // The refresh behind it lands in the cache; the next open has the new copy, with no
    // second backend call.
    wait_for_count(&e.server, "/api/v1/users/natgeo/bundle", 1).await;
    tokio::time::sleep(Duration::from_millis(1700)).await;
    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(r.json["data"]["profile"]["fullName"], "National Geographic");
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/bundle").await, 1);
}

#[tokio::test]
async fn a_copy_older_than_two_days_is_not_shown() {
    let e = env().await;
    let mut old = bundle();
    old["profile"]["full_name"] = json!("Old Name");
    e.st.service.cache.put_aged(
        &json_key("/api/v1/users/natgeo/bundle"),
        &old.to_string(),
        Duration::from_secs(3 * 24 * 3600),
    );
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", bundle()).await;
    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(r.json["data"]["profile"]["fullName"], "National Geographic");
}

#[tokio::test]
async fn stories_are_never_answered_from_an_older_copy() {
    let e = env().await;
    e.st.service.cache.put_aged(
        &json_key("/api/v1/users/natgeo/stories"),
        &page(vec![item("old", "image", "s0.jpg", &[])], None).to_string(),
        Duration::from_secs(3600),
    );
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/stories",
        page(vec![item("new", "image", "s1.jpg", &[])], None),
    )
    .await;
    let r = get(&e.app, "/v1/instagram/stories/natgeo").await;
    assert_eq!(r.json["data"]["items"][0]["id"], "new");
}

#[tokio::test]
async fn a_cold_fetch_the_client_gave_up_on_still_fills_the_cache_once() {
    let e = env().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(bundle())
                .set_delay(Duration::from_millis(800)),
        )
        .mount(&e.server)
        .await;
    // The web's timeout: the request is dropped before the backend answers.
    let gave_up = tokio::time::timeout(
        Duration::from_millis(200),
        get(&e.app, "/v1/instagram/profile/natgeo"),
    )
    .await;
    assert!(gave_up.is_err());
    // The retry joins the fetch under way instead of starting another.
    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/bundle").await, 1);
}

#[tokio::test]
async fn concurrent_cold_requests_ask_the_backend_once() {
    let e = env().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(bundle())
                .set_delay(Duration::from_millis(300)),
        )
        .mount(&e.server)
        .await;
    let (a, b, c) = tokio::join!(
        get(&e.app, "/v1/instagram/profile/natgeo"),
        get(&e.app, "/v1/instagram/profile/natgeo"),
        get(&e.app, "/v1/instagram/profile/natgeo"),
    );
    for r in [a, b, c] {
        assert_eq!(r.status, StatusCode::OK);
    }
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/bundle").await, 1);
}

#[tokio::test]
async fn a_posts_page_that_is_the_first_page_again_is_the_end() {
    // The backend ignores the cursor on /posts (live, 2026-10-28): the same posts come back.
    let e = env().await;
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", bundle()).await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/posts",
        page(posts_items(), Some("CUR2")),
    )
    .await;
    assert_eq!(
        get(&e.app, "/v1/instagram/profile/natgeo").await.status,
        StatusCode::OK
    );

    let r = get(&e.app, "/v1/instagram/posts/natgeo?cursor=CUR1").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["data"]["items"].as_array().unwrap().len(), 0);
    assert_eq!(r.json["data"]["nextCursor"], Value::Null);
    assert_eq!(r.json["data"]["exhausted"], true);

    // Without a cursor it is just the page, and the dead cursor is not offered again.
    let r = get(&e.app, "/v1/instagram/posts/natgeo").await;
    assert_eq!(r.json["data"]["items"].as_array().unwrap().len(), 3);
    assert_eq!(r.json["data"]["nextCursor"], Value::Null);
}

#[tokio::test]
async fn a_posts_page_with_new_posts_passes_through() {
    let e = env().await;
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", bundle()).await;
    mount_json(
        &e.server,
        "/api/v1/users/natgeo/posts",
        page(
            vec![item("DeNEWNEWNE1", "image", "n1.jpg", &[])],
            Some("CUR3"),
        ),
    )
    .await;
    get(&e.app, "/v1/instagram/profile/natgeo").await;
    let r = get(&e.app, "/v1/instagram/posts/natgeo?cursor=CUR1").await;
    assert_eq!(r.json["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(r.json["data"]["nextCursor"], "CUR3");
    assert!(r.json["data"].get("exhausted").is_none());
}

#[tokio::test]
async fn opened_profiles_are_remembered_newest_first_in_a_private_file() {
    let e = env().await;
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", bundle()).await;
    let mut other = bundle();
    other["profile"]["username"] = json!("nasa");
    other["profile"]["full_name"] = json!("NASA");
    mount_json(&e.server, "/api/v1/users/nasa/bundle", other).await;
    get(&e.app, "/v1/instagram/profile/natgeo").await;
    get(&e.app, "/v1/instagram/profile/nasa").await;
    get(&e.app, "/v1/instagram/profile/natgeo").await;
    let r = get(&e.app, "/v1/instagram/recent").await;
    let items = r.json["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["username"], "natgeo");
    assert_eq!(items[1]["username"], "nasa");
    assert_eq!(items[1]["fullName"], "NASA");
    assert_eq!(items[0]["isPrivate"], false);
    assert!(items[0]["picUrl"]
        .as_str()
        .unwrap()
        .starts_with("/v1/instagram/s/"));
    let p = e.dir.path().join("recent.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    // A private account says so in the list (the web shows a lock there).
    let mut private = bundle();
    private["profile"]["username"] = json!("hidden");
    private["profile"]["is_private"] = json!(true);
    mount_json(&e.server, "/api/v1/users/hidden/bundle", private).await;
    get(&e.app, "/v1/instagram/profile/hidden").await;
    let r = get(&e.app, "/v1/instagram/recent").await;
    assert_eq!(r.json["data"]["items"][0]["username"], "hidden");
    assert_eq!(r.json["data"]["items"][0]["isPrivate"], true);
    // A failed lookup is not remembered.
    let r = get(&e.app, "/v1/instagram/profile/nobody").await;
    assert_ne!(r.status, StatusCode::OK);
    assert_eq!(
        get(&e.app, "/v1/instagram/recent").await.json["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

// ---- media: signed URLs, allowlist, cache, ranges -------------------------------------------

#[tokio::test]
async fn signed_media_is_fetched_once_cached_and_range_capable() {
    let e = env().await;
    mount_media(&e.server, "p1.jpg", JPEG, "image/jpeg").await;
    let signed = e.st.service.signer.url_for(&cdn("p1.jpg"));

    // No gateway header needed.
    let r = send(&e.app, "GET", &signed, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes, JPEG);
    assert_eq!(r.headers["content-type"], "image/jpeg");
    assert_eq!(r.headers["accept-ranges"], "bytes");
    assert_eq!(r.headers["x-content-type-options"], "nosniff");
    // Never a shared cache, and the browser keeps it no longer than the URL lives.
    assert_eq!(r.headers["cache-control"], "private, max-age=3600");
    assert_eq!(r.headers["referrer-policy"], "no-referrer");

    // A second URL for the same picture (new oh/oe) hits the cache.
    let signed2 =
        e.st.service.signer.url_for(
            "https://scontent-other.cdninstagram.com/v/t51/p1.jpg?stp=dst-jpg_e35&oh=9&oe=9",
        );
    let r = send(&e.app, "GET", &signed2, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes, JPEG);

    let r = send(
        &e.app,
        "GET",
        &signed,
        None,
        None,
        &[("range", "bytes=2-5")],
    )
    .await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.bytes, &JPEG[2..6]);
    assert_eq!(
        r.headers["content-range"],
        format!("bytes 2-5/{}", JPEG.len()).as_str()
    );
    let r = send(&e.app, "GET", &signed, None, None, &[("range", "bytes=-4")]).await;
    assert_eq!(r.bytes, &JPEG[JPEG.len() - 4..]);
    let r = send(
        &e.app,
        "GET",
        &signed,
        None,
        None,
        &[("range", "bytes=9999-")],
    )
    .await;
    assert_eq!(r.status, StatusCode::RANGE_NOT_SATISFIABLE);
    let r = send(&e.app, "HEAD", &signed, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers["content-length"], JPEG.len().to_string().as_str());
    assert!(r.bytes.is_empty());

    assert_eq!(
        count(&e.server, "/cdn/").await,
        1,
        "one upstream fetch for all of that"
    );
}

#[tokio::test]
async fn concurrent_requests_for_one_media_item_fetch_it_once() {
    let e = env().await;
    Mock::given(method("GET"))
        .and(path_regex("^/cdn/.*/slow.mp4$"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "video/mp4")
                .set_delay(Duration::from_millis(200))
                .set_body_bytes(vec![9u8; 4096]),
        )
        .mount(&e.server)
        .await;
    let signed = e.st.service.signer.url_for(&cdn("slow.mp4"));
    let mut tasks = Vec::new();
    for _ in 0..5 {
        let app = e.app.clone();
        let u = signed.clone();
        tasks.push(tokio::spawn(async move {
            send(&app, "GET", &u, None, None, &[("range", "bytes=0-9")]).await
        }));
    }
    for t in tasks {
        let r = t.await.unwrap();
        assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers["content-type"], "video/mp4");
    }
    assert_eq!(count(&e.server, "/cdn/").await, 1);
}

#[tokio::test]
async fn bad_expired_and_foreign_signed_urls_are_refused_without_a_fetch() {
    let e = env().await;
    mount_media(&e.server, "p1.jpg", JPEG, "image/jpeg").await;
    let signer = &e.st.service.signer;
    let good = signer.url_for(&cdn("p1.jpg"));

    // Bad signature: one hex digit flipped.
    let mut parts: Vec<String> = good.split('/').map(String::from).collect();
    let sig = parts[5].clone();
    let flipped = if sig.starts_with('0') { "1" } else { "0" };
    parts[5] = format!("{flipped}{}", &sig[1..]);
    let r = send(&e.app, "GET", &parts.join("/"), None, None, &[]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Signed with another key.
    let other = Signer::new(vec![9; 32]).url_for(&cdn("p1.jpg"));
    assert_eq!(
        send(&e.app, "GET", &other, None, None, &[]).await.status,
        StatusCode::FORBIDDEN
    );

    // Tampered token (a different picture under the old signature).
    let mut parts: Vec<String> = good.split('/').map(String::from).collect();
    parts[6] = format!("{}A", parts[6]);
    assert_eq!(
        send(&e.app, "GET", &parts.join("/"), None, None, &[])
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // Expired.
    let old = signer.url_with_exp(&cdn("p1.jpg"), chrono::Utc::now().timestamp() - 10);
    let r = send(&e.app, "GET", &old, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json["error"], "forbidden");

    // Garbage in the expiry slot.
    assert_eq!(
        send(
            &e.app,
            "GET",
            "/v1/instagram/s/abc/def/ghi",
            None,
            None,
            &[]
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );

    // A correctly signed URL for a host that is not Instagram's CDN is still refused.
    for evil in [
        "https://evil.test/x.jpg",
        "https://scontent.cdninstagram.com.evil.test/x.jpg",
        "http://scontent.cdninstagram.com/x.jpg",
        "https://127.0.0.1/x.jpg",
        "https://fbcdn.net/x.jpg",
    ] {
        let u = signer.url_for(evil);
        let r = send(&e.app, "GET", &u, None, None, &[]).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{evil}");
    }
    assert_eq!(
        count(&e.server, "/cdn/").await,
        0,
        "nothing was fetched for any of them"
    );
}

#[tokio::test]
async fn media_that_is_not_media_or_has_expired_upstream_is_refused() {
    let e = env().await;
    mount_media(&e.server, "page.jpg", b"<html>login</html>", "text/html").await;
    Mock::given(method("GET"))
        .and(path_regex("^/cdn/.*/gone.jpg$"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&e.server)
        .await;
    let signer = &e.st.service.signer;
    let r = send(
        &e.app,
        "GET",
        &signer.url_for(&cdn("page.jpg")),
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY);
    let r = send(
        &e.app,
        "GET",
        &signer.url_for(&cdn("gone.jpg")),
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::GONE);
    assert_eq!(r.json["error"], "media_expired");
    // Nothing half-written is left in the cache.
    let parts: Vec<_> = std::fs::read_dir(e.dir.path().join("cache/media"))
        .unwrap()
        .flatten()
        .collect();
    assert!(parts.is_empty(), "{parts:?}");
}

#[tokio::test]
async fn the_cache_cap_evicts_the_oldest_media() {
    let e = env_with(Opts {
        cache_max: 2_500,
        ..Default::default()
    })
    .await;
    let signer = &e.st.service.signer;
    for n in 1..=4 {
        mount_media(
            &e.server,
            &format!("m{n}.jpg"),
            &vec![n as u8; 1000],
            "image/jpeg",
        )
        .await;
    }
    for n in 1..=4 {
        let r = send(
            &e.app,
            "GET",
            &signer.url_for(&cdn(&format!("m{n}.jpg"))),
            None,
            None,
            &[],
        )
        .await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.bytes.len(), 1000);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let cache = &e.st.service.cache;
    assert!(cache.total_bytes() <= 2_500, "{}", cache.total_bytes());
    assert_eq!(count(&e.server, "/cdn/").await, 4);
    // The newest is still cached, the oldest was evicted and is fetched again.
    send(
        &e.app,
        "GET",
        &signer.url_for(&cdn("m4.jpg")),
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(count(&e.server, "/cdn/").await, 4);
    send(
        &e.app,
        "GET",
        &signer.url_for(&cdn("m1.jpg")),
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(count(&e.server, "/cdn/").await, 5);
}

/// A download that does not finish — the client went away, or the CDN answered with nothing — leaves
/// no file behind, charges nothing and costs the cache no other item (IGB-06).
#[tokio::test]
async fn a_cancelled_media_download_leaves_no_temp_file_and_evicts_nothing_extra() {
    // Two pictures of 1000 fit; the cache is nearly full, so an eviction would be felt.
    let e = env_with(Opts {
        cache_max: 2_500,
        ..Default::default()
    })
    .await;
    let signer = &e.st.service.signer;
    let media = e.dir.path().join("cache/media");
    mount_media(&e.server, "keep.jpg", &vec![7u8; 1000], "image/jpeg").await;
    let keep = signer.url_for(&cdn("keep.jpg"));
    let r = send(&e.app, "GET", &keep, None, None, &[]).await;
    assert_eq!(r.bytes.len(), 1000);
    let bytes = e.st.service.cache.total_bytes();

    // The owner gives up while the picture is still on its way.
    Mock::given(method("GET"))
        .and(path_regex("^/cdn/.*/slow.jpg$"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/jpeg")
                .set_delay(Duration::from_millis(600))
                .set_body_bytes(vec![8u8; 1000]),
        )
        .mount(&e.server)
        .await;
    let slow = signer.url_for(&cdn("slow.jpg"));
    let gave_up = tokio::time::timeout(
        Duration::from_millis(100),
        send(&e.app, "GET", &slow, None, None, &[]),
    )
    .await;
    assert!(gave_up.is_err(), "the CDN was still thinking");

    // A picture the CDN opens a connection for and then sends no bytes of: the file it had already
    // opened is the one that must not survive.
    mount_media(&e.server, "empty.jpg", &[], "image/jpeg").await;
    let empty = signer.url_for(&cdn("empty.jpg"));
    assert_eq!(
        send(&e.app, "GET", &empty, None, None, &[]).await.status,
        StatusCode::BAD_GATEWAY
    );

    let left: Vec<String> = std::fs::read_dir(&media)
        .unwrap()
        .flatten()
        .map(|f| f.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left.len(), 1, "only what finished is on disk: {left:?}");
    assert_eq!(
        e.st.service.cache.total_bytes(),
        bytes,
        "a download that never finished is charged nothing"
    );
    // What was there before is still there, and still answers without asking the CDN again.
    let r = send(&e.app, "GET", &keep, None, None, &[]).await;
    assert_eq!(r.bytes.len(), 1000);
    assert_eq!(
        count(&e.server, "/cdn/").await,
        3,
        "nothing was fetched a second time"
    );
}

// ---- rate limits ----------------------------------------------------------------------------

#[tokio::test]
async fn upstream_429_backs_off_then_answers_a_clean_429_and_then_leaves_the_backend_alone() {
    let e = env().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(
            ResponseTemplate::new(429).set_body_json(json!({"detail": "Too many requests"})),
        )
        .mount(&e.server)
        .await;
    let t = Instant::now();
    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.json["ok"], false);
    assert_eq!(r.json["error"], "rate_limited");
    let retry = r.json["retryAfter"].as_u64().unwrap();
    assert!((1..=2).contains(&retry), "{retry}");
    assert_eq!(r.headers["retry-after"], retry.to_string().as_str());
    // First attempt plus two retries, with growing waits (10 ms, 20 ms plus jitter).
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/bundle").await, 3);
    assert!(
        t.elapsed() >= Duration::from_millis(30),
        "{:?}",
        t.elapsed()
    );

    // Blocked: the next call (any route) fails fast without contacting the backend.
    let r = get(&e.app, "/v1/instagram/stories/nasa").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.json["error"], "rate_limited");
    assert_eq!(count(&e.server, "/api/v1/").await, 3);
}

#[tokio::test]
async fn retry_after_is_honoured() {
    let e = env().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
        .up_to_n_times(1)
        .mount(&e.server)
        .await;
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", bundle()).await;
    let t = Instant::now();
    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        t.elapsed() >= Duration::from_millis(1000),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/bundle").await, 2);
}

#[tokio::test]
async fn a_long_retry_after_is_not_waited_out_but_blocks_the_backend() {
    let e = env().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/bundle"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .mount(&e.server)
        .await;
    let t = Instant::now();
    let r = get(&e.app, "/v1/instagram/profile/natgeo").await;
    assert!(t.elapsed() < Duration::from_secs(2));
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.json["retryAfter"], 120);
    assert_eq!(count(&e.server, "/api/v1/").await, 1);
}

#[tokio::test]
async fn upstream_5xx_is_retried_then_a_502() {
    let e = env().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/natgeo/stories"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&e.server)
        .await;
    let r = get(&e.app, "/v1/instagram/stories/natgeo").await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY);
    assert_eq!(r.json["error"], "upstream_unavailable");
    assert_eq!(count(&e.server, "/api/v1/users/natgeo/stories").await, 3);
    // A 5xx does not block the backend.
    mount_json(&e.server, "/api/v1/users/nasa/stories", page(vec![], None)).await;
    assert_eq!(
        get(&e.app, "/v1/instagram/stories/nasa").await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn backend_requests_are_one_at_a_time_with_a_minimum_spacing() {
    let e = env_with(Opts {
        api_interval: Duration::from_millis(200),
        ..Default::default()
    })
    .await;
    for u in ["a", "b", "c"] {
        mount_json(
            &e.server,
            &format!("/api/v1/users/{u}/stories"),
            page(vec![], None),
        )
        .await;
    }
    let t = Instant::now();
    let mut tasks = Vec::new();
    for u in ["a", "b", "c"] {
        let app = e.app.clone();
        tasks.push(tokio::spawn(async move {
            get(&app, &format!("/v1/instagram/stories/{u}")).await
        }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap().status, StatusCode::OK);
    }
    assert!(
        t.elapsed() >= Duration::from_millis(400),
        "{:?}",
        t.elapsed()
    );
}

// ---- save to Lucina -------------------------------------------------------------------------

#[tokio::test]
async fn save_downloads_then_calls_lucina_media_ingest() {
    let e = env().await;
    mount_media(&e.server, "p1.jpg", JPEG, "image/jpeg").await;
    mount_media(&e.server, "v1.mp4", &[3u8; 600], "video/mp4").await;
    Mock::given(method("POST"))
        .and(path("/internal/v1/ingest"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"item_id": "itm_1", "duplicate": false, "version": 1, "kind": "photo"}),
        ))
        .up_to_n_times(1)
        .mount(&e.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/internal/v1/ingest"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"item_id": "itm_2", "duplicate": true})),
        )
        .mount(&e.server)
        .await;
    let signer = &e.st.service.signer;
    let img = signer.url_for(&cdn("p1.jpg"));
    let vid = signer.url_for(&cdn("v1.mp4"));
    let evil = signer.url_for("https://evil.test/x.jpg");

    let r = send(
        &e.app,
        "POST",
        "/v1/instagram/save",
        Some(SECRET),
        Some(json!({"items": [
            {"url": img, "kind": "image", "username": "@NatGeo", "takenAt": 1_700_000_000, "caption": "hello world"},
            {"url": vid, "kind": "video", "username": "natgeo"},
            {"url": "https://getsecretary.tech/nothing", "kind": "image", "username": "natgeo"},
            {"url": evil, "kind": "image", "username": "natgeo"},
            {"url": img, "kind": "audio", "username": "natgeo"},
        ]})),
        &[],
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.bytes)
    );
    let d = &r.json["data"];
    assert_eq!(d["saved"].as_array().unwrap().len(), 2);
    assert_eq!(d["saved"][0]["itemId"], "itm_1");
    assert_eq!(d["saved"][0]["duplicate"], false);
    assert_eq!(d["saved"][1]["itemId"], "itm_2");
    assert_eq!(d["saved"][1]["duplicate"], true);
    let failed = d["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 3);
    assert_eq!(failed[0]["error"], "bad_url");
    assert_eq!(failed[1]["error"], "forbidden");
    assert_eq!(failed[2]["error"], "bad_request");

    let reqs: Vec<_> = e
        .server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == "/internal/v1/ingest")
        .collect();
    assert_eq!(reqs.len(), 2);
    let a: Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(a["source"], "instagram");
    assert_eq!(a["album"], "Instagram");
    assert_eq!(a["caption"], "@natgeo hello world");
    assert_eq!(a["move"], true);
    assert_eq!(a["mime"], "image/jpeg");
    assert!(a["name"].as_str().unwrap().starts_with("instagram-natgeo-"));
    assert!(a["name"].as_str().unwrap().ends_with(".jpg"));
    assert_eq!(a["taken_at"], "2023-11-14T22:13:20+00:00");
    let spooled = std::path::PathBuf::from(a["path"].as_str().unwrap());
    assert!(spooled.starts_with(e.dir.path().join("spool")));
    assert_eq!(
        std::fs::read(&spooled).unwrap(),
        JPEG,
        "the file was there when ingest was called"
    );
    let b: Value = serde_json::from_slice(&reqs[1].body).unwrap();
    assert_eq!(b["caption"], "@natgeo");
    assert_eq!(b["mime"], "video/mp4");
    assert_eq!(b["taken_at"], Value::Null);
    // The cache copy is untouched (the spool file is what lucina-media moves).
    assert!(e.st.service.cache.total_bytes() >= (JPEG.len() + 600) as u64);
}

#[tokio::test]
async fn a_refused_ingest_is_reported_and_leaves_no_spool_file() {
    let e = env().await;
    mount_media(&e.server, "p1.jpg", JPEG, "image/jpeg").await;
    Mock::given(method("POST"))
        .and(path("/internal/v1/ingest"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&e.server)
        .await;
    let img = e.st.service.signer.url_for(&cdn("p1.jpg"));
    let r = send(
        &e.app,
        "POST",
        "/v1/instagram/save",
        Some(SECRET),
        Some(json!({"items": [{"url": img, "kind": "image", "username": "natgeo"}]})),
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["data"]["saved"].as_array().unwrap().len(), 0);
    assert_eq!(r.json["data"]["failed"][0]["error"], "ingest_failed");
    let left: Vec<_> = std::fs::read_dir(e.dir.path().join("spool"))
        .unwrap()
        .flatten()
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn save_validates_the_request() {
    let e = env().await;
    for body in [
        json!({"items": []}),
        json!({"nothing": 1}),
        json!({"items": (0..51).map(|_| json!({"url": "x", "username": "a"})).collect::<Vec<_>>()}),
    ] {
        let r = send(
            &e.app,
            "POST",
            "/v1/instagram/save",
            Some(SECRET),
            Some(body),
            &[],
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    assert_eq!(count(&e.server, "/internal/").await, 0);
}

// ---- what watching and a dead name cost ------------------------------------------------------

/// The owner's unwatch is answered by the removal alone: going over the media the account used to
/// keep is a task of its own, so a slow disk cannot hold the DELETE hostage (IGB-10).
#[tokio::test]
async fn watch_delete_answers_before_repining() {
    let e = env().await;
    let svc = e.st.service.clone();
    mount_json(&e.server, "/api/v1/users/natgeo/bundle", bundle()).await;
    mount_media(&e.server, "p1.jpg", JPEG, "image/jpeg").await;
    let key = cache_key(&cdn("p1.jpg"));

    get(&e.app, "/v1/instagram/profile/natgeo").await;
    let signed = svc.signer.url_for(&cdn("p1.jpg"));
    let r = send(&e.app, "GET", &signed, None, None, &[]).await;
    assert_eq!(r.bytes.len(), JPEG.len());
    send(
        &e.app,
        "PUT",
        "/v1/instagram/watch/natgeo",
        Some(SECRET),
        Some(json!({})),
        &[],
    )
    .await;
    svc.pin_kept_media();
    assert!(
        svc.cache.is_pinned(&key),
        "the media a watched account shows is kept"
    );

    let t0 = Instant::now();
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
    assert!(
        t0.elapsed() < Duration::from_millis(500),
        "the unwatch is answered by the removal alone, not by the going-over of the kept media"
    );
    assert!(svc.watch.get("natgeo").is_none());

    // The going-over does happen, on its own: the picture is eviction material again, and it stays
    // on disk until the cap asks for it. It is waited for rather than checked once, since a re-pin
    // already finished is just as good an answer as one still owed.
    for _ in 0..200 {
        if !svc.cache.is_pinned(&key) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!svc.cache.is_pinned(&key), "not kept any more");
    assert!(svc.cache.has_media(&key), "nothing was thrown away");
}

/// A name the backend answers 404 for is asked about once per window: the store gives the answer,
/// and only the warmer asks again (IGB-11).
#[tokio::test]
async fn a_dead_username_is_asked_once_per_window_and_the_warmer_still_runs() {
    let e = env().await;
    let svc = e.st.service.clone();
    let dead = "/api/v1/users/ghost/bundle";
    Mock::given(method("GET"))
        .and(path(dead))
        .respond_with(ResponseTemplate::new(404))
        .mount(&e.server)
        .await;

    for _ in 0..4 {
        let r = get(&e.app, "/v1/instagram/profile/ghost").await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
        assert_eq!(r.json["error"], "not_found");
    }
    assert_eq!(count(&e.server, dead).await, 1, "once per window");
    assert!(svc.store.profile("ghost").not_found_at.is_some());
    // Nothing was remembered about a name that never answered.
    let recent = get(&e.app, "/v1/instagram/recent").await.json;
    assert_eq!(recent["data"]["items"].as_array().unwrap().len(), 0);

    // The warmer still goes round it: a watched account is checked, and the check is what asks.
    send(
        &e.app,
        "PUT",
        "/v1/instagram/watch/ghost",
        Some(SECRET),
        Some(json!({})),
        &[],
    )
    .await;
    svc.watch.update("ghost", |a| a.next_due = 0);
    let tick = svc.watch_tick().await;
    assert_eq!(tick, TickOutcome::Checked("ghost".into()));
    assert_eq!(count(&e.server, dead).await, 2, "the check asks");
    let list = get(&e.app, "/v1/instagram/watch").await.json;
    assert_eq!(list["data"][0]["status"], "not_found");
    // Inside the new window the owner's visits cost nothing again.
    assert_eq!(
        get(&e.app, "/v1/instagram/profile/ghost").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(count(&e.server, dead).await, 2);
}
