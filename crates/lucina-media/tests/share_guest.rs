//! Pictures added through a share link, end to end through the router: only an open link takes them,
//! nobody but the owner sees them before the approval, and the owner is told once per batch.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use http_body_util::BodyExt;
use lucina_media::config::Config;
use lucina_media::ingest::{self, Library};
use lucina_media::lab_run::NotifyConfig;
use lucina_media::meta::ClientMeta;
use lucina_media::{http, share_guest, store};
use serde_json::{json, Value};
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";

struct Rig {
    tmp: tempfile::TempDir,
    lib: Library,
    app: Router,
    album: String,
}

fn picture(shade: u8) -> Vec<u8> {
    let img = image::RgbImage::from_fn(64, 48, |x, y| {
        image::Rgb([shade, (x * 3) as u8, (y * 4) as u8])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

/// A JPEG whose EXIF block names a GPS position.
fn picture_with_place(shade: u8) -> Vec<u8> {
    let plain = picture(shade);
    let payload = b"Exif\0\0GPSLatitude 55.676 GPSLongitude 12.568";
    let mut out = plain[..2].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&plain[2..]);
    out
}

fn rig() -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = Config::for_dirs(tmp.path().join("data"), tmp.path().join("store"));
    cfg.quiet_start = 0;
    cfg.quiet_end = 0;
    cfg.upstream_key = Some(KEY.into());
    store::init_store(&cfg).unwrap();
    let lib = Library::open(cfg).unwrap();
    let app = http::router(lib.clone(), None);
    let src = tmp.path().join("a.jpg");
    std::fs::write(&src, picture(1)).unwrap();
    let client = ClientMeta {
        filename: Some("a.jpg".into()),
        album: Some("Trip".into()),
        ..Default::default()
    };
    ingest::ingest_file(&lib, &src, None, &client, None).unwrap();
    let album = lib
        .db
        .with(|c| {
            c.query_row("SELECT id FROM albums WHERE title = 'Trip'", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    Rig {
        tmp,
        lib,
        app,
        album,
    }
}

impl Rig {
    async fn raw(&self, req: Request<Body>) -> (StatusCode, Vec<u8>) {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let s = res.status();
        (
            s,
            res.into_body().collect().await.unwrap().to_bytes().to_vec(),
        )
    }

    async fn owner(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let b = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-media-upstream-key", KEY)
            .header("content-type", "application/json");
        let body = body.map_or(Body::empty(), |v| Body::from(v.to_string()));
        let (s, b) = self.raw(b.body(body).unwrap()).await;
        (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    async fn public(&self, uri: &str) -> (StatusCode, Vec<u8>) {
        self.raw(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
    }

    async fn link(&self, allow_upload: bool) -> String {
        let (s, v) = self
            .owner(
                "POST",
                &format!("/v1/media/albums/{}/shares", self.album),
                Some(json!({ "allow_upload": allow_upload, "allow_original": true })),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(v["allow_upload"], allow_upload);
        v["token"].as_str().unwrap().to_string()
    }

    async fn send(&self, token: &str, name: &str, bytes: Vec<u8>) -> StatusCode {
        self.raw(
            Request::builder()
                .method("POST")
                .uri(format!("/v1/media/a/{token}/uploads"))
                .header("x-guest-name", name)
                .body(Body::from(bytes))
                .unwrap(),
        )
        .await
        .0
    }

    async fn waiting(&self) -> Vec<Value> {
        let (s, v) = self.owner("GET", "/v1/media/share-uploads", None).await;
        assert_eq!(s, StatusCode::OK);
        v["uploads"].as_array().unwrap().clone()
    }

    async fn total(&self, token: &str) -> i64 {
        let (s, b) = self.public(&format!("/v1/media/a/{token}/items")).await;
        assert_eq!(s, StatusCode::OK);
        serde_json::from_slice::<Value>(&b).unwrap()["total"]
            .as_i64()
            .unwrap()
    }

    fn guest_files(&self) -> usize {
        std::fs::read_dir(self.tmp.path().join("data/guest")).map_or(0, |d| d.count())
    }
}

#[tokio::test]
async fn a_link_takes_pictures_only_while_it_is_open_for_them() {
    let r = rig();
    let token = r.link(false).await;
    assert_eq!(r.send(&token, "", picture(2)).await, StatusCode::FORBIDDEN);
    let (_, page) = r.public(&format!("/v1/media/a/{token}")).await;
    assert!(String::from_utf8(page)
        .unwrap()
        .contains("data-uploads=\"false\""));
    let uri = format!("/v1/media/shares/{token}");
    let (s, v) = r
        .owner("PATCH", &uri, Some(json!({ "allow_upload": true })))
        .await;
    assert_eq!((s, &v["allow_upload"]), (StatusCode::OK, &json!(true)));
    let (_, page) = r.public(&format!("/v1/media/a/{token}")).await;
    let page = String::from_utf8(page).unwrap();
    assert!(
        page.contains("data-uploads=\"true\"") && !page.contains("{{"),
        "every placeholder is filled"
    );
    assert_eq!(r.send(&token, "", picture(2)).await, StatusCode::ACCEPTED);
    r.owner("PATCH", &uri, Some(json!({ "allow_upload": false })))
        .await;
    assert_eq!(r.send(&token, "", picture(3)).await, StatusCode::FORBIDDEN);
    r.owner("PATCH", &uri, Some(json!({ "allow_upload": true })))
        .await;
    r.owner("DELETE", &uri, None).await;
    assert_eq!(r.send(&token, "", picture(3)).await, StatusCode::GONE);
    assert_eq!(
        r.waiting().await.len(),
        1,
        "what waited stays for the owner"
    );
    assert_eq!(
        r.send("AAAAAAAAAAAAAAAAAAAAAA", "", picture(3)).await,
        StatusCode::NOT_FOUND
    );
    let (s, _) = r
        .owner(
            "PATCH",
            "/v1/media/shares/AAAAAAAAAAAAAAAAAAAAAA",
            Some(json!({ "allow_upload": true })),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_picture_is_seen_by_the_owner_alone_until_the_approval() {
    let r = rig();
    let token = r.link(true).await;
    assert_eq!(
        r.send(&token, "Anna%20B", picture_with_place(7)).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        r.send(&token, "Anna%20B", picture_with_place(7)).await,
        StatusCode::ACCEPTED
    );
    let list = r.waiting().await;
    assert_eq!(list.len(), 1, "the same picture waits once");
    let up = &list[0];
    assert_eq!(
        (&up["guest"], &up["title"]),
        (&json!("Anna B"), &json!("Trip"))
    );
    let (id, preview) = (up["id"].as_str().unwrap(), up["preview"].as_str().unwrap());

    // Nobody else: not in the album, not in the library, and every owner route needs the key.
    assert_eq!(r.total(&token).await, 1);
    let (_, items) = r.owner("GET", "/v1/media/items", None).await;
    assert!(!items.to_string().contains(id));
    for uri in [preview, "/v1/media/share-uploads"] {
        assert_eq!(r.public(uri).await.0, StatusCode::UNAUTHORIZED, "{uri}");
    }
    for which in ["thumb", "large", "original"] {
        let (s, _) = r
            .public(&format!("/v1/media/a/{token}/i/{id}/{which}"))
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
    let decide = Request::builder()
        .method("POST")
        .uri("/v1/media/share-uploads/decide")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "approve": [id] }).to_string()))
        .unwrap();
    assert_eq!(r.raw(decide).await.0, StatusCode::UNAUTHORIZED);

    let (s, out) = r
        .owner(
            "POST",
            "/v1/media/share-uploads/decide",
            Some(json!({ "approve": [id] })),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let item = out["approved"][0]["item_id"].as_str().unwrap().to_string();
    assert_eq!(r.total(&token).await, 2);
    assert!(r.waiting().await.is_empty());
    assert_eq!(r.guest_files(), 0);
    let (_, page) = r.public(&format!("/v1/media/a/{token}/items")).await;
    let page: Value = serde_json::from_slice(&page).unwrap();
    let shown = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == item.as_str())
        .unwrap();
    assert_eq!(
        (&shown["width"], &shown["height"]),
        (&json!(64), &json!(48))
    );
    // This link allows originals: the kept file carries no place.
    let (s, file) = r
        .public(&format!("/v1/media/a/{token}/i/{item}/original"))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(!file.windows(4).any(|w| w == b"Exif") && !file.windows(3).any(|w| w == b"GPS"));
    // Deciding twice changes nothing.
    let (_, out) = r
        .owner(
            "POST",
            "/v1/media/share-uploads/decide",
            Some(json!({ "reject": [id] })),
        )
        .await;
    assert_eq!(out["failed"][0]["error"], "not_waiting");
    assert_eq!(r.total(&token).await, 2);
}

#[tokio::test]
async fn a_rejected_picture_is_deleted() {
    let r = rig();
    let token = r.link(true).await;
    r.send(&token, "", picture(9)).await;
    assert_eq!(r.guest_files(), 2);
    let id = r.waiting().await[0]["id"].clone();
    let (_, out) = r
        .owner(
            "POST",
            "/v1/media/share-uploads/decide",
            Some(json!({ "reject": [id] })),
        )
        .await;
    assert_eq!(out["rejected"][0], id);
    assert_eq!((r.total(&token).await, r.guest_files()), (1, 0));
    assert!(r.waiting().await.is_empty());
}

#[tokio::test]
async fn files_that_are_no_picture_or_too_many_are_refused() {
    let r = rig();
    let token = r.link(true).await;
    for bad in [
        &b""[..],
        b"#!/bin/sh\nrm -rf /",
        b"<svg xmlns='http://www.w3.org/2000/svg'/>",
    ] {
        assert_eq!(
            r.send(&token, "", bad.to_vec()).await,
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
    }
    let big = vec![0u8; share_guest::MAX_BYTES + 1];
    assert_eq!(r.send(&token, "", big).await, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(r.guest_files(), 0);
    r.lib
        .db
        .with(|c| {
            c.execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2) \
                 INSERT INTO share_uploads (id, token, bytes, mime, hash, width, height, created_at) \
                 SELECT 'x' || i, ?1, 1, 'image/jpeg', 'h' || i, 1, 1, '2027-01-01T00:00:00.000Z' FROM n",
                rusqlite::params![token, share_guest::MAX_PENDING_LINK],
            )
        })
        .unwrap();
    assert_eq!(
        r.send(&token, "", picture(4)).await,
        StatusCode::INSUFFICIENT_STORAGE
    );
}

#[tokio::test]
async fn uploads_have_their_own_rate_limit() {
    let r = rig();
    let token = r.link(true).await;
    let mut last = StatusCode::OK;
    for _ in 0..=share_guest::UPLOADS_PER_MINUTE {
        last = r.send(&token, "", b"x".to_vec()).await;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.total(&token).await, 1, "looking still works");
}

type Calls = Arc<Mutex<Vec<(String, Value, String)>>>;

/// A gateway that records what it is sent; the mail route answers `mail`.
async fn gateway(mail: Arc<Mutex<StatusCode>>) -> (String, Calls) {
    let calls: Calls = Arc::default();
    let note = |path: &'static str, answer: Arc<Mutex<StatusCode>>| {
        let calls = calls.clone();
        post(move |h: HeaderMap, Json(v): Json<Value>| async move {
            let auth = h["authorization"].to_str().unwrap().to_string();
            calls.lock().unwrap().push((path.into(), v, auth));
            *answer.lock().unwrap()
        })
    };
    let app = Router::new()
        .route("/v1/mail/owner", note("mail", mail))
        .route(
            "/v1/notify",
            note("notify", Arc::new(Mutex::new(StatusCode::CREATED))),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (base, calls)
}

#[tokio::test]
async fn the_owner_gets_one_email_for_a_batch() {
    let r = rig();
    let token = r.link(true).await;
    for (name, shade) in [("Anna", 20), ("Anna", 21), ("", 22)] {
        assert_eq!(
            r.send(&token, name, picture(shade)).await,
            StatusCode::ACCEPTED
        );
    }
    let file = r.tmp.path().join("token");
    std::fs::write(&file, "svc_test\n").unwrap();
    let mail = Arc::new(Mutex::new(StatusCode::BAD_GATEWAY));
    let (base, calls) = gateway(mail.clone()).await;
    let cfg = NotifyConfig {
        secretary_url: Some(base),
        service_token_file: Some(file),
        link_base: "https://example.test".into(),
        ..NotifyConfig::default()
    };
    let now = chrono::Utc::now();
    let min = chrono::Duration::minutes;
    let mails = || {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.0 == "mail")
            .count()
    };

    assert_eq!(
        share_guest::tell_due(&r.lib, &cfg, now).await.unwrap(),
        0,
        "still arriving"
    );
    assert_eq!(mails(), 0);
    // A failed email is tried again, and counts only once it went out.
    assert_eq!(
        share_guest::tell_due(&r.lib, &cfg, now + min(4))
            .await
            .unwrap(),
        0
    );
    *mail.lock().unwrap() = StatusCode::OK;
    assert_eq!(
        share_guest::tell_due(&r.lib, &cfg, now + min(5))
            .await
            .unwrap(),
        1
    );
    assert_eq!(mails(), 2);
    assert_eq!(
        share_guest::tell_due(&r.lib, &cfg, now + min(60))
            .await
            .unwrap(),
        0
    );
    let (_, letter, auth) = calls
        .lock()
        .unwrap()
        .iter()
        .rfind(|c| c.0 == "mail")
        .unwrap()
        .clone();
    assert_eq!(auth, "Bearer svc_test");
    assert_eq!(letter["subject"], "3 pictures to approve for “Trip”");
    let text = letter["text"].as_str().unwrap();
    assert!(
        text.contains("Anna added 3 pictures")
            && text.contains("https://example.test/gallery/shared")
    );
    assert!(
        letter.get("to").is_none(),
        "the gateway knows the owner's address, this service does not"
    );

    // The next batch waits until the last email is a quarter of an hour old.
    r.send(&token, "", picture(23)).await;
    assert_eq!(
        share_guest::tell_due(&r.lib, &cfg, now + min(10))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        share_guest::tell_due(&r.lib, &cfg, now + min(21))
            .await
            .unwrap(),
        1
    );
    // Decided before the email: nothing to tell.
    r.send(&token, "", picture(24)).await;
    let ids: Vec<Value> = r.waiting().await.iter().map(|u| u["id"].clone()).collect();
    r.owner(
        "POST",
        "/v1/media/share-uploads/decide",
        Some(json!({ "reject": ids })),
    )
    .await;
    assert_eq!(
        share_guest::tell_due(&r.lib, &cfg, now + min(90))
            .await
            .unwrap(),
        0
    );
}
