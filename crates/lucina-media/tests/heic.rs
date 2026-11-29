//! A HEIC original through the router: the `full` rendition, the image-element answer of
//! `original`, the item's `urls`, and the renditions made again when they are missing. The fixtures
//! are ffmpeg's `testsrc2` pattern (`tests/fixtures/heic/`), so nothing personal and the colours of
//! a real picture; these tests need `ffmpeg` and `ffprobe`.

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use lucina_media::config::Config;
use lucina_media::ingest::{self, Library};
use lucina_media::{full, http, store, thumbs};
use serde_json::{json, Value};
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";
/// What Chromium sends for an `<img>`; it names no JPEG XL.
const CHROMIUM: &str = "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8";
/// What Safari sends for one; it names the formats it decodes, HEIC among them.
const SAFARI: &str = "image/webp,image/avif,image/jxl,image/heic,image/heic-sequence,video/*;q=0.8,image/png,image/svg+xml,image/*;q=0.8,*/*;q=0.5";
/// What Chromium sends for a navigation: the standing list of the types it decodes, with the image
/// entries an `<img>` would send, and `Sec-Fetch-Dest: document` saying no picture is being loaded.
const NAVIGATING: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8";

fn setup() -> (tempfile::TempDir, Library, Router) {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = Config::for_dirs(tmp.path().join("data"), tmp.path().join("store"));
    cfg.quiet_start = 0;
    cfg.quiet_end = 0;
    cfg.upstream_key = Some(KEY.into());
    store::init_store(&cfg).unwrap();
    let lib = Library::open(cfg).unwrap();
    let app = http::router(lib.clone(), None);
    (tmp, lib, app)
}

fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/fixtures/heic/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

async fn json_of(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-media-upstream-key", KEY);
    let payload = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(b.body(payload).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// One upload, the way the phone does it.
async fn upload(app: &Router, name: &str, data: &[u8], meta: Value) -> Value {
    let hash = blake3::hash(data).to_hex().to_string();
    let (s, created) = json_of(
        app,
        "POST",
        "/v1/media/uploads",
        Some(json!({"filename": name, "size": data.len(), "hash": hash, "meta": meta})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{created}");
    let id = created["upload_id"].as_str().unwrap().to_string();
    let body = Request::builder()
        .method("PUT")
        .uri(format!("/v1/media/uploads/{id}?offset=0"))
        .header("x-media-upstream-key", KEY)
        .header("content-length", data.len().to_string())
        .body(Body::from(data.to_vec()))
        .unwrap();
    let res = app.clone().oneshot(body).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let (s, done) = json_of(
        app,
        "POST",
        &format!("/v1/media/uploads/{id}/finish"),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{done}");
    done
}

/// A GET with the headers of a real client, answered with its status, headers and body.
async fn get(
    app: &Router,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut b = Request::builder()
        .method("GET")
        .uri(uri)
        .header("x-media-upstream-key", KEY);
    for &(k, v) in headers {
        b = b.header(k, v);
    }
    let res = app
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

async fn wait_thumbs(lib: &Library) {
    let h = tokio::spawn(ingest::thumb_worker(lib.clone()));
    for _ in 0..600 {
        let pending: i64 = lib
            .db
            .with(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM items WHERE thumb_state = 'pending'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        if pending == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    h.abort();
}

/// The `Content-Type` a response came back with.
fn content_type(h: &HeaderMap) -> Option<&str> {
    h.get("content-type").map(|v| v.to_str().unwrap())
}

/// The picture a JPEG XL response holds.
fn jxl(bytes: &[u8]) -> image::DynamicImage {
    let dec = jpegxl_rs::decoder_builder().build().unwrap();
    let (info, samples) = dec.decode_with::<u8>(bytes).unwrap();
    let w = u32::try_from(info.width).unwrap();
    let h = u32::try_from(info.height).unwrap();
    let rgb = image::RgbImage::from_raw(w, h, samples).expect("the samples match the size");
    image::DynamicImage::ImageRgb8(rgb)
}

fn jpeg(bytes: &[u8]) -> image::DynamicImage {
    image::load_from_memory(bytes).unwrap()
}

/// The mean colour of one band of a picture.
fn mean_of(img: &image::DynamicImage, x: u32, y: u32, w: u32, h: u32) -> [u32; 3] {
    let band = img.crop_imm(x, y, w, h).to_rgb8();
    let n = u64::from(band.width()) * u64::from(band.height());
    let mut sum = [0u64; 3];
    for p in band.pixels() {
        for (s, v) in sum.iter_mut().zip(p.0) {
            *s += u64::from(v);
        }
    }
    sum.map(|s| (s / n) as u32)
}

/// The testsrc2 pattern: colour bars, so the thirds are different colours and none is black.
fn assert_a_picture_was_rendered(img: &image::DynamicImage) {
    let (w, h) = (img.width(), img.height());
    let left = mean_of(img, 0, h / 3, w / 3, 20);
    let right = mean_of(img, 2 * w / 3, h / 3, w / 3, 20);
    assert!(left.iter().any(|v| *v > 24), "a dark frame: {left:?}");
    assert!(
        left.iter()
            .zip(&right)
            .any(|(a, b)| (*a as i32 - *b as i32).abs() > 20),
        "the thirds are the same colour: {left:?} {right:?}"
    );
}

/// The HEIC with the 3x2 tile grid of an iPhone photo, ingested and thumbnailed.
async fn heic_photo(app: &Router, lib: &Library, name: &str, fixture_name: &str) -> String {
    let data = fixture(fixture_name);
    let done = upload(
        app,
        name,
        &data,
        json!({"device": "ios-9", "asset_id": "ASSET-9", "mime": "image/heic", "uti": "public.heic",
               "width": 1280, "height": 960}),
    )
    .await;
    wait_thumbs(lib).await;
    done["item_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_heic_photo_answers_with_its_whole_picture_and_keeps_its_bytes() {
    let (_tmp, lib, app) = setup();
    let heic = fixture("synth-grid.heic");
    let id = heic_photo(&app, &lib, "IMG_7934.HEIC", "synth-grid.heic").await;

    // urls.full exists; urls.original is the file with the version for the cache to key on, and
    // urls.download is the plain download of it.
    let (s, item) = json_of(&app, "GET", &format!("/v1/media/items/{id}"), None).await;
    assert_eq!(s, StatusCode::OK);
    let version = item["version"].as_i64().unwrap();
    let urls = &item["urls"];
    let full_url = urls["full"].as_str().unwrap().to_string();
    assert!(
        full_url.ends_with(&format!("/r/full?v={version}")),
        "{full_url}"
    );
    assert!(
        urls["original"]
            .as_str()
            .is_some_and(|u| u.ends_with(&format!("/original?v={version}"))),
        "the URL of a HEIF original carries its version: {urls}"
    );
    assert_eq!(
        urls["download"],
        json!(format!("/v1/media/items/{id}/original?download=1"))
    );

    // JPEG XL, at the original's full size.
    let (s, h, body) = get(&app, &full_url, &[("accept", "image/jxl,*/*")]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        h.get("content-type").map(|v| v.to_str().unwrap()),
        Some("image/jxl")
    );
    assert_eq!(h.get("vary").map(|v| v.to_str().unwrap()), Some("Accept"));
    assert_eq!(
        h.get("cache-control").map(|v| v.to_str().unwrap()),
        Some("private, max-age=31536000, immutable")
    );
    let jxl_etag = h.get("etag").cloned();
    assert_eq!(
        (jxl(&body).width(), jxl(&body).height()),
        (1280, 960),
        "the whole picture, not the preview's 1440 px"
    );

    // A browser without JPEG XL gets JPEG, and a real picture rather than a black frame.
    let (s, h, body) = get(&app, &full_url, &[("accept", CHROMIUM)]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        h.get("content-type").map(|v| v.to_str().unwrap()),
        Some("image/jpeg")
    );
    let img = jpeg(&body);
    assert_eq!((img.width(), img.height()), (1280, 960));
    assert_a_picture_was_rendered(&img);
    assert_ne!(
        h.get("etag").cloned(),
        jxl_etag.clone(),
        "the two forms have different validators"
    );

    // Made once: the file is in the cache, and the next request answers from it.
    let dir = full::cache_dir(&lib.cfg);
    let cached: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jxl"))
        .collect();
    assert_eq!(cached.len(), 1, "one cached rendition, in {dir:?}");
    let name = cached[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(name.starts_with(&format!("{id}-{version}-")), "{name}");
    let on_disk = std::fs::read(&cached[0]).unwrap();
    let (s, _, again) = get(&app, &full_url, &[("accept", "image/jxl,*/*")]).await;
    assert_eq!((s, again), (StatusCode::OK, on_disk));

    // The same picture for an <img> load of the original, named like the file it stands in for.
    let (s, h, body) = get(
        &app,
        &format!("/v1/media/items/{id}/original"),
        &[("accept", CHROMIUM), ("sec-fetch-dest", "image")],
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        h.get("content-type").map(|v| v.to_str().unwrap()),
        Some("image/jpeg")
    );
    let vary = h
        .get("vary")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(vary.contains("Sec-Fetch-Dest"), "{vary}");
    assert!(vary.contains("Accept"), "{vary}");
    assert_eq!(
        h.get("content-disposition")
            .map(|v| v.to_str().unwrap().to_string()),
        Some("inline; filename=\"IMG_7934.jpg\"; filename*=UTF-8''IMG_7934.jpg".to_string())
    );
    let img = jpeg(&body);
    assert_eq!((img.width(), img.height()), (1280, 960));
    assert_a_picture_was_rendered(&img);

    // Everything else still gets the file, byte for byte, with a Vary that keeps the two apart.
    let raw = [
        (format!("/v1/media/items/{id}/original"), vec![]),
        (
            format!("/v1/media/items/{id}/original"),
            vec![("sec-fetch-dest", "empty")],
        ),
        (
            format!("/v1/media/items/{id}/original?download=1"),
            vec![("sec-fetch-dest", "image")],
        ),
        (
            format!("/v1/media/items/{id}/original?version={version}"),
            vec![],
        ),
    ];
    for (uri, headers) in raw {
        let (s, h, body) = get(&app, &uri, &headers).await;
        assert_eq!(s, StatusCode::OK, "{uri}");
        assert_eq!(
            h.get("content-type").map(|v| v.to_str().unwrap()),
            Some("image/heic"),
            "{uri}"
        );
        assert_eq!(body, heic, "{uri} is the original file");
        let vary = h
            .get("vary")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        assert!(vary.contains("Sec-Fetch-Dest"), "{uri}: {vary}");
    }

    // The store's file is the fixture still: the bytes on the disk are the ones we uploaded, and the
    // item's hash is of those — hashing the buffer instead would only repeat the upload's own check.
    let (stored, _) = ingest::original_path(&lib, &id).unwrap().unwrap();
    let original_bytes = std::fs::read(&stored).unwrap();
    assert_eq!(original_bytes, heic, "{stored:?} is the fixture");
    assert_eq!(
        blake3::hash(&original_bytes).to_hex().to_string(),
        item["hash"].as_str().unwrap()
    );

    // Small renditions that went missing come back on request.
    let d = thumbs::dir_for(&lib.cfg, &id);
    std::fs::remove_file(d.join("g.jxl")).unwrap();
    std::fs::remove_file(d.join("s.jpg")).unwrap();
    let (s, h, body) = get(&app, &format!("/v1/media/items/{id}/r/grid"), &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        h.get("content-type").map(|v| v.to_str().unwrap()),
        Some("image/jxl")
    );
    assert_eq!((jxl(&body).width(), jxl(&body).height()), (256, 256));
    let (s, h, body) = get(&app, &format!("/v1/media/items/{id}/thumb?size=256"), &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        h.get("content-type").map(|v| v.to_str().unwrap()),
        Some("image/jpeg")
    );
    let thumb = jpeg(&body);
    assert_eq!(
        (thumb.width(), thumb.height()),
        (480, thumbs::SMALL_SHORT_SIDE),
        "the small rendition: {} px on the short side of a 1280x960 picture",
        thumbs::SMALL_SHORT_SIDE
    );
    // A regenerate is also the reason a cached full picture is dropped.
    assert!(
        !std::fs::read_dir(full::cache_dir(&lib.cfg))
            .unwrap()
            .flatten()
            .any(|e| e
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{id}-"))),
        "the full rendition of a remade photo is stale"
    );
}

/// `/original` answers what the client can show, from its headers alone: the `Sec-Fetch-Dest` of an
/// `<img>` may not survive the Mac app's `session.fetch`, and its `Accept` does.
#[tokio::test]
async fn an_image_load_of_a_heic_original_answers_with_what_the_client_reads() {
    let (_tmp, lib, app) = setup();
    let heic = fixture("synth-grid.heic");
    let id = heic_photo(&app, &lib, "IMG_7934.HEIC", "synth-grid.heic").await;
    let uri = format!("/v1/media/items/{id}/original");
    let vary_of = |h: &HeaderMap| {
        h.get("vary")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    };

    // The Chromium and Electron `<img>`: an Accept of image types it decodes, HEIC not among them.
    for headers in [
        vec![("accept", CHROMIUM), ("sec-fetch-dest", "image")],
        vec![("accept", CHROMIUM)],
        vec![("accept", "image/jxl,image/avif,image/*")],
        vec![("accept", "image/jxl,image/*")],
    ] {
        let (s, h, body) = get(&app, &uri, &headers).await;
        assert_eq!(s, StatusCode::OK, "{headers:?}");
        assert_eq!(
            content_type(&h),
            Some(if headers[0].1.contains("image/jxl") {
                "image/jxl"
            } else {
                "image/jpeg"
            }),
            "{headers:?}"
        );
        let img = if content_type(&h) == Some("image/jxl") {
            jxl(&body)
        } else {
            jpeg(&body)
        };
        assert_eq!((img.width(), img.height()), (1280, 960), "{headers:?}");
        let vary = vary_of(&h);
        assert!(
            vary.contains("Accept") && vary.contains("Sec-Fetch-Dest"),
            "{headers:?}: {vary}"
        );
    }

    // Safari asked for the picture and said it reads HEIC: its own file, and the same for an app, a
    // fetch() and a navigation, none of which names an image type. `?v=` is the version the item JSON
    // puts in the URL: a cache key, asked for nothing, and still 200.
    for (query, accept, dest) in [
        ("", SAFARI, Some("image")),
        ("", "*/*", None),
        ("", "*/*", Some("empty")),
        (
            "",
            "text/html,application/xhtml+xml,image/*",
            Some("document"),
        ),
        // The navigation Chromium really sends: its image types are in the Accept, and the
        // destination says what the request is for, which is what counts.
        ("", NAVIGATING, Some("document")),
        // A fetch() of the URL from the page: the destination is `empty`, not an image element.
        ("", CHROMIUM, Some("empty")),
        ("?v=1", "*/*", None),
        ("?v=99", SAFARI, Some("image")),
    ] {
        let mut headers = vec![("accept", accept)];
        if let Some(d) = dest {
            headers.push(("sec-fetch-dest", d));
        }
        let (s, h, body) = get(&app, &format!("{uri}{query}"), &headers).await;
        assert_eq!(s, StatusCode::OK, "{accept} {dest:?}");
        assert_eq!(content_type(&h), Some("image/heic"), "{accept} {dest:?}");
        assert_eq!(body, heic, "{accept} {dest:?} is the file byte for byte");
        let vary = vary_of(&h);
        assert!(
            vary.contains("Accept") && vary.contains("Sec-Fetch-Dest"),
            "{accept} {dest:?}: {vary}"
        );
    }
}

#[tokio::test]
async fn a_heic_without_a_tile_grid_is_rendered_too() {
    let (_tmp, lib, app) = setup();
    let id = heic_photo(&app, &lib, "IMG_0007.HEIC", "synth-small.heic").await;
    let (s, h, body) = get(
        &app,
        &format!("/v1/media/items/{id}/r/full"),
        &[("accept", CHROMIUM)],
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        h.get("content-type").map(|v| v.to_str().unwrap()),
        Some("image/jpeg")
    );
    let img = jpeg(&body);
    assert_eq!((img.width(), img.height()), (320, 240));
}

/// The whole pictures `full.rs` keeps for one item, the file and any half-written temp of it.
fn cached_full(lib: &Library, id: &str) -> Vec<std::path::PathBuf> {
    let dir = full::cache_dir(&lib.cfg);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            n.starts_with(&format!("{id}-")) || n.starts_with(&format!(".{id}-"))
        })
        .collect()
}

/// The original is gone from the store and the tiles cannot be decoded: the item's own rendering
/// answers for it, byte for byte, and not as this item's cached rendition (`full.rs`) — a smaller
/// picture than the route names, so it is neither written to the cache nor kept by the client.
#[tokio::test]
async fn a_heic_whose_file_is_gone_answers_with_its_rendering_and_not_from_the_cache() {
    let (_tmp, lib, app) = setup();
    let id = heic_photo(&app, &lib, "IMG_7934.HEIC", "synth-grid.heic").await;
    let dir = thumbs::dir_for(&lib.cfg, &id);
    let preview = dir.join("preview.jpg");
    assert!(
        preview.is_file(),
        "the stitched rendering of the tiles is there"
    );

    let (stored, _) = ingest::original_path(&lib, &id).unwrap().unwrap();
    std::fs::remove_file(&stored).unwrap();

    let (s, h, body) = get(
        &app,
        &format!("/v1/media/items/{id}/r/full"),
        &[("accept", CHROMIUM)],
    )
    .await;
    assert_eq!(
        s,
        StatusCode::OK,
        "the rendering stands in for the whole picture"
    );
    assert_eq!(content_type(&h), Some("image/jpeg"));
    assert_eq!(
        body,
        std::fs::read(&preview).unwrap(),
        "preview.jpg as it stands"
    );
    let cache = h
        .get("cache-control")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(
        !cache.contains("immutable"),
        "a stand-in is not cached for a year: {cache}"
    );
    assert_eq!(cache, "private, no-cache");
    let etag = h
        .get("etag")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(etag.contains("full-fallback"), "says what it is: {etag}");
    assert!(
        cached_full(&lib, &id).is_empty(),
        "nothing of it was written to the cache"
    );

    // Asked again, the same answer: a stand-in is not a failure to be remembered, and it does not
    // become a cached rendition.
    let (s, again_h, again) = get(
        &app,
        &format!("/v1/media/items/{id}/r/full"),
        &[("accept", CHROMIUM)],
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(again, body);
    assert_eq!(
        again_h.get("etag").map(|v| v.to_str().unwrap()),
        h.get("etag").map(|v| v.to_str().unwrap())
    );
    assert!(cached_full(&lib, &id).is_empty());

    // A client that reads JXL gets the same JPEG: only a JPEG rendering can stand in, and the
    // `Content-Type` is never a claim about a file it did not make.
    let (s, h, to_jxl) = get(
        &app,
        &format!("/v1/media/items/{id}/r/full"),
        &[("accept", "image/jxl,*/*")],
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(content_type(&h), Some("image/jpeg"));
    assert_eq!(to_jxl, body);
    assert!(cached_full(&lib, &id).is_empty());
}

/// Only the four renditions the viewers ask for are made on request. A missing poster is Drive's or a
/// video's and a missing `edited.jpg` the editor's: making the whole set for them would rewrite the
/// item — and drop the cached full picture — for a file that is not theirs to make.
#[tokio::test]
async fn a_missing_poster_or_edit_never_remakes_the_renditions() {
    let (_tmp, lib, app) = setup();
    let id = heic_photo(&app, &lib, "IMG_7934.HEIC", "synth-grid.heic").await;
    let (s, _, _) = get(
        &app,
        &format!("/v1/media/items/{id}/r/full"),
        &[("accept", "image/jxl,*/*")],
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let grid = thumbs::dir_for(&lib.cfg, &id).join("g.jxl");
    let made = std::fs::metadata(&grid).unwrap().modified().unwrap();
    let cached = cached_full(&lib, &id);
    assert_eq!(cached.len(), 1, "{cached:?}");
    let mut events = lib.events.subscribe();

    for uri in [
        format!("/v1/media/items/{id}/poster"),
        format!("/v1/media/items/{id}/r/edited"),
    ] {
        let (s, _, _) = get(&app, &uri, &[("accept", CHROMIUM)]).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uri} is not a photo's file");
    }

    assert_eq!(
        std::fs::metadata(&grid).unwrap().modified().unwrap(),
        made,
        "no rendition was remade"
    );
    assert_eq!(
        cached_full(&lib, &id),
        cached,
        "the cached picture of a photo nobody regenerated"
    );
    while let Ok(ev) = events.try_recv() {
        assert!(
            !(ev.kind == "item.updated" && ev.item_id == id),
            "the item was not rewritten"
        );
    }
}

/// Four requests for a whole picture that is not made yet: one encoding between them, one file, and
/// the same bytes to each (`full.rs`).
#[tokio::test]
async fn four_requests_for_one_whole_picture_make_one_file() {
    let (_tmp, lib, app) = setup();
    let id = heic_photo(&app, &lib, "IMG_7934.HEIC", "synth-grid.heic").await;
    let uri = format!("/v1/media/items/{id}/r/full");
    async fn ask(app: &Router, uri: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
        get(app, uri, &[("accept", "image/jxl,*/*")]).await
    }
    let (one, two, three, four) = tokio::join!(
        ask(&app, &uri),
        ask(&app, &uri),
        ask(&app, &uri),
        ask(&app, &uri)
    );
    let asked = [one, two, three, four];
    for (s, h, body) in &asked {
        assert_eq!(*s, StatusCode::OK);
        assert_eq!(content_type(h), Some("image/jxl"));
        assert_eq!(body, &asked[0].2, "every request got the same picture");
    }
    let cached = cached_full(&lib, &id);
    assert_eq!(cached.len(), 1, "one file for four requests: {cached:?}");
    assert_eq!(
        std::fs::read(&cached[0]).unwrap(),
        asked[0].2,
        "the file they were all served from"
    );
    let picture = jxl(&asked[0].2);
    assert_eq!((picture.width(), picture.height()), (1280, 960));
}

/// A HEIF this server can neither decode nor stand in for: an image load is answered with nothing
/// rather than with bytes the client cannot show. A client that names HEIC still gets the file.
#[tokio::test]
async fn a_heic_that_cannot_be_rendered_at_all_is_a_404_for_an_image_load() {
    let (_tmp, lib, app) = setup();
    // The `ftyp` box of a real HEIC and nothing decodable after it: the brand says HEIF, ffmpeg says no.
    let mut broken = fixture("synth-grid.heic");
    broken.truncate(400);
    let done = upload(
        &app,
        "IMG_8001.HEIC",
        &broken,
        json!({"mime": "image/heic", "uti": "public.heic"}),
    )
    .await;
    wait_thumbs(&lib).await;
    let id = done["item_id"].as_str().unwrap().to_string();
    let dir = thumbs::dir_for(&lib.cfg, &id);
    assert!(
        !dir.join("preview.jpg").is_file(),
        "nothing could be rendered from it"
    );

    let uri = format!("/v1/media/items/{id}/original");
    let (s, h, body) = get(
        &app,
        &uri,
        &[("accept", CHROMIUM), ("sec-fetch-dest", "image")],
    )
    .await;
    assert_eq!(
        s,
        StatusCode::NOT_FOUND,
        "an <img> is not sent the HEIC bytes"
    );
    assert_ne!(content_type(&h), Some("image/heic"));
    assert!(!body.starts_with(&broken[..12]));
    let (s, _, _) = get(
        &app,
        &format!("/v1/media/items/{id}/r/full"),
        &[("accept", CHROMIUM)],
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    for headers in [
        vec![("accept", SAFARI), ("sec-fetch-dest", "image")],
        vec![],
    ] {
        let (s, h, body) = get(&app, &uri, &headers).await;
        assert_eq!(s, StatusCode::OK, "{headers:?}");
        assert_eq!(content_type(&h), Some("image/heic"), "{headers:?}");
        assert_eq!(body, broken, "{headers:?} is the file as it is");
    }
}

/// The cached picture can go, or turn out not to be readable, between the check and the open — the
/// pruner, an owner clearing disk. The request makes it again instead of serving a 404 that wears the
/// rendition's `immutable` (`ServeFile` answers a missing file with an OK-shaped 404).
#[tokio::test]
async fn a_cached_picture_that_cannot_be_read_is_made_again() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, lib, app) = setup();
    let id = heic_photo(&app, &lib, "IMG_7934.HEIC", "synth-grid.heic").await;
    let url = format!("/v1/media/items/{id}/r/full");
    let (s, _, good) = get(&app, &url, &[("accept", CHROMIUM)]).await;
    assert_eq!(s, StatusCode::OK);
    let cached = cached_full(&lib, &id);
    assert_eq!(cached.len(), 1, "{cached:?}");

    // There and not empty, so the cache says hit — and not there for the one who opens it.
    std::fs::write(&cached[0], b"junk").unwrap();
    std::fs::set_permissions(&cached[0], std::fs::Permissions::from_mode(0o000)).unwrap();
    let (s, h, body) = get(&app, &url, &[("accept", CHROMIUM)]).await;
    let _ = std::fs::set_permissions(&cached[0], std::fs::Permissions::from_mode(0o644));
    assert_eq!(s, StatusCode::OK, "made again rather than answered empty");
    assert_eq!(
        body, good,
        "the picture, not the bytes that stood in its place"
    );
    let cache = h
        .get("cache-control")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(cache.contains("immutable"), "{cache}");
    assert_eq!(cached_full(&lib, &id), cached, "one file, the same name");
}

/// The other half of the same race: when it cannot be made good, the answer is a plain 404 with no
/// validator and no year to keep it — not the file's own headers around an empty body.
#[tokio::test]
async fn a_full_rendition_that_cannot_be_made_good_is_a_plain_404() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, lib, app) = setup();
    let id = heic_photo(&app, &lib, "IMG_7934.HEIC", "synth-grid.heic").await;
    let url = format!("/v1/media/items/{id}/r/full");
    let (s, _, _) = get(&app, &url, &[("accept", CHROMIUM)]).await;
    assert_eq!(s, StatusCode::OK);
    let dir = full::cache_dir(&lib.cfg);
    let cached = cached_full(&lib, &id);
    // Unreadable, and no way to replace it: the remake cannot even remove what is there.
    std::fs::set_permissions(&cached[0], std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let (s, h, _) = get(&app, &url, &[("accept", CHROMIUM)]).await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _ = std::fs::set_permissions(&cached[0], std::fs::Permissions::from_mode(0o644));
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(
        h.get("cache-control"),
        None,
        "an empty answer promises nothing: {h:?}"
    );
    assert_eq!(h.get("etag"), None, "an empty answer has no validator");
}

/// `?version=N` of a HEIF original is a different picture, and the rendition is of the current one:
/// an image load has nothing to show, so it is a 404 rather than raw HEIC. The bytes themselves are
/// still there for anyone who asks for the file.
#[tokio::test]
async fn an_older_heif_version_is_not_shown_as_a_picture() {
    let (_tmp, lib, app) = setup();
    let first = fixture("synth-grid.heic");
    let id = heic_photo(&app, &lib, "IMG_7934.HEIC", "synth-grid.heic").await;
    // The same asset with other bytes is an edit: a new version, the old file kept.
    let done = upload(
        &app,
        "IMG_7934.HEIC",
        &fixture("synth-small.heic"),
        json!({"device": "ios-9", "asset_id": "ASSET-9", "mime": "image/heic", "uti": "public.heic"}),
    )
    .await;
    assert_eq!(done["item_id"].as_str().unwrap(), id, "{done}");
    wait_thumbs(&lib).await;
    let (_, item) = json_of(&app, "GET", &format!("/v1/media/items/{id}"), None).await;
    assert!(
        item["version"].as_i64().unwrap_or(1) >= 2,
        "an edit is a new version: {item}"
    );

    let older = format!("/v1/media/items/{id}/original?version=1");
    let (s, h, body) = get(
        &app,
        &older,
        &[("accept", CHROMIUM), ("sec-fetch-dest", "image")],
    )
    .await;
    assert_eq!(
        s,
        StatusCode::NOT_FOUND,
        "no rendition of an older version, and not its raw HEIC either"
    );
    assert_ne!(content_type(&h), Some("image/heic"));
    assert_ne!(body, first);

    for (query, headers) in [
        ("", vec![]),
        ("", vec![("accept", SAFARI), ("sec-fetch-dest", "image")]),
        (
            "&download=1",
            vec![("accept", CHROMIUM), ("sec-fetch-dest", "image")],
        ),
    ] {
        let (s, _, body) = get(&app, &format!("{older}{query}"), &headers).await;
        assert_eq!(s, StatusCode::OK, "{query} {headers:?}");
        assert_eq!(body, first, "{query} {headers:?} is that version's file");
    }

    // The current version's image load is still answered with its rendition.
    let (s, h, body) = get(
        &app,
        &format!("/v1/media/items/{id}/original"),
        &[("accept", CHROMIUM), ("sec-fetch-dest", "image")],
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(content_type(&h), Some("image/jpeg"));
    assert_eq!(
        (jpeg(&body).width(), jpeg(&body).height()),
        (320, 240),
        "the picture the item is on now"
    );
}

#[tokio::test]
async fn a_jpeg_photo_has_no_full_rendition_and_its_original_its_own_bytes() {
    let (_tmp, lib, app) = setup();
    let img = image::RgbImage::from_pixel(96, 64, image::Rgb([20, 180, 90]));
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
    let bytes = out.into_inner();
    let done = upload(&app, "shot.jpg", &bytes, json!({"mime": "image/jpeg"})).await;
    wait_thumbs(&lib).await;
    let id = done["item_id"].as_str().unwrap().to_string();

    let (_, item) = json_of(&app, "GET", &format!("/v1/media/items/{id}"), None).await;
    assert!(item["urls"]["full"].is_null(), "{}", item["urls"]);
    assert_eq!(
        item["urls"]["original"],
        json!(format!("/v1/media/items/{id}/original")),
        "only a HEIF photo's URL carries the version: {}",
        item["urls"]
    );

    let (s, _, _) = get(
        &app,
        &format!("/v1/media/items/{id}/r/full"),
        &[("accept", CHROMIUM)],
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, h, body) = get(
        &app,
        &format!("/v1/media/items/{id}/original"),
        &[("accept", CHROMIUM), ("sec-fetch-dest", "image")],
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body, bytes, "a format the browser reads is served as it is");
    assert_eq!(
        h.get("content-type").map(|v| v.to_str().unwrap()),
        Some("image/jpeg")
    );
    assert!(h.get("vary").is_none(), "only a HEIF original negotiates");
}
