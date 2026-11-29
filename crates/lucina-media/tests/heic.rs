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
    for (k, v) in headers {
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
        tokio::time
            .sleep(std::time::Duration::from_millis(100))
            .await;
    }
    h.abort();
}

/// The picture a JPEG XL response holds.
fn jxl(bytes: &[u8]) -> image::DynamicImage {
    let dec = jpegxl_rs::decoder_builder().build().unwrap();
    let (info, samples) = dec.decode_with::<u8>(bytes).unwrap();
    let w = usize::try_from(info.width).unwrap();
    let rgb = image::RgbImage::from_raw(w, usize::try_from(info.height).unwrap(), samples)
        .expect("the samples match the size");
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

    // urls.full exists; urls.original and urls.download still point at the file itself.
    let (s, item) = json_of(&app, "GET", &format!("/v1/media/items/{id}"), None).await;
    assert_eq!(s, StatusCode::OK);
    let version = item["version"].as_i64().unwrap();
    let urls = &item["urls"];
    let full_url = urls["full"].as_str().unwrap().to_string();
    assert!(
        full_url.ends_with(&format!("/r/full?v={version}")),
        "{full_url}"
    );
    assert_eq!(
        urls["original"],
        json!(format!("/v1/media/items/{id}/original"))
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
        let want: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (s, h, body) = get(&app, &uri, &want).await;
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

    // The store's file is the fixture still.
    assert_eq!(
        blake3::hash(&heic).to_hex().to_string(),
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
    assert!(
        image::image_dimensions(&std::io::Cursor::new(&body))
            .unwrap()
            .0
            > 0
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
