//! Pictures that people with a share link add, and the owner's approval of each one
//! (`docs/media-library.md`, "Guest pictures").
//!
//! - Off by default: a link takes pictures only while `album_shares.allow_upload` is set.
//! - The public route `POST a/{token}/uploads` takes one picture. It goes through the same
//!   [`share_http::gate`] as every public request, then its own rate limit and the caps below, before the
//!   body is read.
//! - Nothing a guest sends is kept as sent: the picture is decoded and [`clean_picture`] writes the
//!   bytes that are kept, without EXIF, GPS or anything appended.
//! - A picture waits in `guest/` with a `pending` row. It is no library item, no public route reads
//!   the row or the file, and only the owner's `share-uploads/decide` makes it one.
//! - [`worker`] tells the owner: one email and one app notice for a batch, once it has been quiet.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::db::{self, now_str};
use crate::http::{ApiError, ApiResult};
use crate::ingest::{self, Library};
use crate::lab_run::NotifyConfig;
use crate::meta::{self, ClientMeta};
use crate::share;
use crate::share_http::{gate, public_headers, share_json};
use crate::thumbs;

/// The largest picture a guest may send.
pub const MAX_BYTES: usize = 25 * 1024 * 1024;
/// The longest side and the decoder's memory: a small file must not open into gigabytes.
const MAX_SIDE: u32 = 16_384;
const MAX_ALLOC: u64 = 512 * 1024 * 1024;
/// Pictures waiting for the owner, for one link and for all of them, and the bytes of all of them.
pub const MAX_PENDING_LINK: i64 = 200;
const MAX_PENDING_ALL: i64 = 1000;
const MAX_PENDING_BYTES: i64 = 4 * 1024 * 1024 * 1024;
/// Uploads a minute one link takes.
pub const UPLOADS_PER_MINUTE: u32 = 60;
/// Uploads read and decoded at once, over all links.
const AT_ONCE: usize = 3;
const BODY_TIMEOUT: Duration = Duration::from_secs(180);
const PREVIEW_PX: u32 = 1600;
const MAX_NAME: usize = 40;
/// Ids in one decision.
const MAX_DECIDE: usize = 500;

/// A batch is told once nobody added to it for this long, or its first picture has waited [`MAX_WAIT`].
const QUIET: chrono::Duration = chrono::Duration::minutes(3);
const MAX_WAIT: chrono::Duration = chrono::Duration::minutes(15);
/// The least time between two emails about one link.
const MAIL_GAP: chrono::Duration = chrono::Duration::minutes(15);

pub const NAME_HEADER: &str = "x-guest-name";

/// The owner's routes (behind the upstream key).
pub fn owner_routes() -> Router<Library> {
    Router::new()
        .route("/v1/media/shares/{token}", patch(change_share))
        .route("/v1/media/share-uploads", get(pending))
        .route("/v1/media/share-uploads/decide", post(decide))
        .route("/v1/media/share-uploads/{id}/preview", get(preview))
}

/// The public route (no key; the guard lets `/v1/media/a/` through).
pub fn public_routes() -> Router<Library> {
    Router::new().route("/v1/media/a/{token}/uploads", post(upload))
}

pub(crate) fn migrate(c: &Connection) -> rusqlite::Result<()> {
    let has = c
        .prepare("SELECT 1 FROM pragma_table_info('album_shares') WHERE name = 'allow_upload'")?
        .exists([])?;
    if !has {
        c.execute(
            "ALTER TABLE album_shares ADD COLUMN allow_upload INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS share_uploads (
            id TEXT PRIMARY KEY,
            token TEXT NOT NULL REFERENCES album_shares(token) ON DELETE CASCADE,
            guest TEXT,
            bytes INTEGER NOT NULL,
            mime TEXT NOT NULL,
            hash TEXT NOT NULL,
            width INTEGER NOT NULL,
            height INTEGER NOT NULL,
            taken_at TEXT,
            status TEXT NOT NULL DEFAULT 'pending',
            created_at TEXT NOT NULL,
            decided_at TEXT,
            item_id TEXT,
            told_at TEXT
        );
        CREATE INDEX IF NOT EXISTS share_uploads_status ON share_uploads(status, created_at);
        CREATE INDEX IF NOT EXISTS share_uploads_token ON share_uploads(token, hash);",
    )
}

fn err(code: StatusCode, msg: &str) -> ApiError {
    ApiError(code, msg.into())
}

fn file_of(lib: &Library, id: &str) -> PathBuf {
    lib.cfg.guest_dir().join(id)
}

fn preview_of(lib: &Library, id: &str) -> PathBuf {
    lib.cfg.guest_dir().join(format!("{id}.jpg"))
}

fn drop_files(lib: &Library, id: &str) {
    let _ = std::fs::remove_file(file_of(lib, id));
    let _ = std::fs::remove_file(preview_of(lib, id));
}

/// The name a guest gave: percent-decoded, letters, digits, spaces, `-` and `'` only (it goes into an
/// email, where anything like an address would become a link), at most [`MAX_NAME`] characters.
pub fn clean_name(raw: Option<&str>) -> Option<String> {
    let bytes = raw?.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], bytes.get(i + 1), bytes.get(i + 2)) {
            (b'%', Some(a), Some(b)) => {
                out.push(hex(*a)? << 4 | hex(*b)?);
                i += 3;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    let kept: String = String::from_utf8(out)
        .ok()?
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\''))
        .collect();
    let name: String = kept
        .split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_NAME)
        .collect();
    let name = name.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// A guest's picture as it is kept.
pub struct Clean {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub ext: &'static str,
    pub width: u32,
    pub height: u32,
    pub preview: Vec<u8>,
}

fn jpeg(img: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(&img.to_rgb8())
        .ok()?;
    Some(out)
}

/// Decode a JPEG, PNG or WebP and write the bytes to keep. An upright JPEG keeps its picture data and
/// loses its metadata; everything else is encoded again (PNG when it has transparency or was a PNG).
/// `None` when it is not one of those pictures, is too large, or does not decode.
pub fn clean_picture(src: &[u8]) -> Option<Clean> {
    let mut reader = ImageReader::new(Cursor::new(src))
        .with_guessed_format()
        .ok()?;
    let format = reader.format()?;
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
    ) {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok()?;
    let upright = orientation == image::metadata::Orientation::NoTransforms;
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    let stripped = (format == ImageFormat::Jpeg && upright)
        .then(|| share::strip_jpeg_metadata(src))
        .flatten();
    let as_png =
        format == ImageFormat::Png || (format == ImageFormat::WebP && img.color().has_alpha());
    let (bytes, mime, ext) = if let Some(b) = stripped {
        (b, "image/jpeg", "jpg")
    } else if as_png {
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).ok()?;
        (out.into_inner(), "image/png", "png")
    } else {
        (jpeg(&img, 95)?, "image/jpeg", "jpg")
    };
    Some(Clean {
        bytes,
        mime,
        ext,
        width: img.width(),
        height: img.height(),
        preview: jpeg(&thumbs::resize_long(&img, PREVIEW_PX), 82)?,
    })
}

fn upload_limiter() -> &'static share::RateLimit {
    static L: OnceLock<share::RateLimit> = OnceLock::new();
    L.get_or_init(|| share::RateLimit::new(UPLOADS_PER_MINUTE))
}

fn at_once() -> &'static Semaphore {
    static S: OnceLock<Semaphore> = OnceLock::new();
    S.get_or_init(|| Semaphore::new(AT_ONCE))
}

/// Whether one more picture may wait for the owner, on this link and in all.
fn room(c: &Connection, token: &str) -> rusqlite::Result<bool> {
    let (link, all, bytes): (i64, i64, i64) = c.query_row(
        "SELECT COALESCE(SUM(token = ?1), 0), COUNT(*), COALESCE(SUM(bytes), 0) \
         FROM share_uploads WHERE status IN ('pending', 'approving')",
        [token],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(link < MAX_PENDING_LINK && all < MAX_PENDING_ALL && bytes < MAX_PENDING_BYTES)
}

/// `POST a/{token}/uploads`: the body is one picture, `x-guest-name` the sender's name
/// (percent-encoded, optional). Answers 202 once it waits for the owner.
async fn upload(
    State(lib): State<Library>,
    Path(token): Path<String>,
    req: Request,
) -> ApiResult<Response> {
    let row = gate(&lib, &token, None, false).await?;
    if !row.allow_upload {
        return Err(err(
            StatusCode::FORBIDDEN,
            "this link does not take pictures",
        ));
    }
    if !upload_limiter().allow(&token, Instant::now()) {
        return Err(err(
            StatusCode::TOO_MANY_REQUESTS,
            "too many pictures at once, wait a minute",
        ));
    }
    let too_large = || {
        err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the picture is larger than 25 MB",
        )
    };
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|n| n > MAX_BYTES) {
        return Err(too_large());
    }
    let full = || {
        err(
            StatusCode::INSUFFICIENT_STORAGE,
            "too many pictures are waiting already",
        )
    };
    let t = token.clone();
    if !lib.db.call(move |c| room(c, &t)).await? {
        return Err(full());
    }
    let guest = clean_name(req.headers().get(NAME_HEADER).and_then(|v| v.to_str().ok()));
    let _one = at_once()
        .acquire()
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let body = tokio::time::timeout(
        BODY_TIMEOUT,
        axum::body::to_bytes(req.into_body(), MAX_BYTES),
    )
    .await
    .map_err(|_| err(StatusCode::REQUEST_TIMEOUT, "the upload took too long"))?
    .map_err(|_| too_large())?;
    let l = lib.clone();
    let kept =
        tokio::task::spawn_blocking(move || keep(&l, &token, guest.as_deref(), &body)).await??;
    let mut res = match kept {
        Kept::Waiting => {
            (StatusCode::ACCEPTED, Json(json!({ "status": "waiting" }))).into_response()
        }
        Kept::NotAPicture => {
            return Err(err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "only JPEG, PNG and WebP pictures",
            ))
        }
        Kept::Full => return Err(full()),
        Kept::Gone => {
            return Err(err(
                StatusCode::GONE,
                "this link was revoked or has expired",
            ))
        }
    };
    public_headers(&mut res, "private, no-store");
    Ok(res)
}

enum Kept {
    Waiting,
    NotAPicture,
    Full,
    Gone,
}

/// Clean the picture, write it to the waiting area and add its row. A picture this link already has
/// waiting or approved is not kept twice.
fn keep(lib: &Library, token: &str, guest: Option<&str>, body: &[u8]) -> anyhow::Result<Kept> {
    let Some(pic) = clean_picture(body) else {
        return Ok(Kept::NotAPicture);
    };
    let id = db::new_id("gst");
    std::fs::create_dir_all(lib.cfg.guest_dir())?;
    let file = file_of(lib, &id);
    let out = (|| {
        std::fs::write(&file, &pic.bytes)?;
        std::fs::write(preview_of(lib, &id), &pic.preview)?;
        // Only the date survives of the metadata, so the picture sorts where it belongs.
        let taken_at = taken_at(lib, body);
        let hash = blake3::hash(&pic.bytes).to_hex().to_string();
        let now = now_str();
        let kept = lib.db.with(|c| {
            let tx = c.transaction()?;
            // The link may have been turned off, or closed for pictures, while the body came in.
            let open = db::get_share(&tx, token)?.is_some_and(|s| {
                s.allow_upload && share::decide(Some(&s), &now, None, false) == share::Access::Page
            });
            if !open {
                return Ok(Kept::Gone);
            }
            let known = tx
                .prepare("SELECT 1 FROM share_uploads WHERE token = ?1 AND hash = ?2 AND status != 'rejected'")?
                .exists(params![token, hash])?;
            if known {
                return Ok(Kept::Waiting);
            }
            if !room(&tx, token)? {
                return Ok(Kept::Full);
            }
            tx.execute(
                "INSERT INTO share_uploads (id, token, guest, bytes, mime, hash, width, height, taken_at, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    id,
                    token,
                    guest,
                    pic.bytes.len() as i64,
                    pic.mime,
                    hash,
                    pic.width,
                    pic.height,
                    taken_at,
                    now
                ],
            )?;
            tx.commit()?;
            Ok(Kept::Waiting)
        })?;
        anyhow::Ok(kept)
    })();
    // Not kept (or already known): no file stays behind without its row.
    let row = lib.db.with(|c| {
        c.prepare("SELECT 1 FROM share_uploads WHERE id = ?1")?
            .exists([&id])
    })?;
    if !row {
        drop_files(lib, &id);
    }
    out
}

/// The date the camera wrote, if any.
fn taken_at(lib: &Library, body: &[u8]) -> Option<String> {
    let tmp = lib.cfg.guest_dir().join(db::new_id("exif"));
    std::fs::write(&tmp, body).ok()?;
    let mime = image::guess_format(body).ok()?.to_mime_type();
    let x = meta::extract(
        &tmp,
        mime,
        &ClientMeta::default(),
        lib.cfg.tz,
        &lib.cfg.ffprobe,
    );
    let _ = std::fs::remove_file(&tmp);
    x.taken_at
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

#[derive(Deserialize)]
struct ChangeReq {
    allow_upload: bool,
}

/// `PATCH shares/{token} {allow_upload}`: let people with the link add pictures, or stop it. What is
/// already waiting stays for the owner to decide.
async fn change_share(
    State(lib): State<Library>,
    Path(token): Path<String>,
    Json(r): Json<ChangeReq>,
) -> ApiResult<Json<Value>> {
    let l = lib.clone();
    lib.db
        .call(move |c| {
            c.execute(
                "UPDATE album_shares SET allow_upload = ?2 WHERE token = ?1",
                params![token, r.allow_upload as i64],
            )?;
            db::get_share(c, &token)?
                .map(|s| share_json(&l, c, &s))
                .transpose()
        })
        .await?
        .map(Json)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such share"))
}

/// `GET share-uploads`: every picture that waits for the owner, oldest first.
async fn pending(State(lib): State<Library>) -> ApiResult<Json<Value>> {
    let list = lib
        .db
        .call(|c| {
            let mut st = c.prepare(
                "SELECT u.id, u.token, u.guest, u.bytes, u.width, u.height, u.taken_at, u.created_at, a.title, \
                        a.id, COALESCE(a.system_key, '') \
                 FROM share_uploads u JOIN album_shares s ON s.token = u.token JOIN albums a ON a.id = s.album_id \
                 WHERE u.status = 'pending' ORDER BY u.created_at, u.id",
            )?;
            let rows = st.query_map([], |r| {
                let id: String = r.get(0)?;
                let hidden = r.get::<_, String>(10)?.starts_with(db::SHARE_ALBUM_PREFIX);
                Ok(json!({
                    "preview": format!("/v1/media/share-uploads/{id}/preview"),
                    "id": id,
                    "token": r.get::<_, String>(1)?,
                    "guest": r.get::<_, Option<String>>(2)?,
                    "bytes": r.get::<_, i64>(3)?,
                    "width": r.get::<_, i64>(4)?,
                    "height": r.get::<_, i64>(5)?,
                    "taken_at": r.get::<_, Option<String>>(6)?,
                    "created_at": r.get::<_, String>(7)?,
                    "title": r.get::<_, String>(8)?,
                    "album_id": (!hidden).then_some(r.get::<_, String>(9)?),
                }))
            })?;
            rows.collect::<rusqlite::Result<Vec<Value>>>()
        })
        .await?;
    Ok(Json(json!({ "uploads": list })))
}

async fn preview(State(lib): State<Library>, Path(id): Path<String>) -> ApiResult<Response> {
    let i = id.clone();
    let known = lib
        .db
        .call(move |c| {
            c.prepare("SELECT 1 FROM share_uploads WHERE id = ?1 AND status = 'pending'")?
                .exists([&i])
        })
        .await?;
    let missing = || err(StatusCode::NOT_FOUND, "not found");
    if !known {
        return Err(missing());
    }
    let bytes = tokio::fs::read(preview_of(&lib, &id))
        .await
        .map_err(|_| missing())?;
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    Ok((h, bytes).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DecideReq {
    approve: Vec<String>,
    reject: Vec<String>,
}

/// `POST share-uploads/decide {approve: [id], reject: [id]}`: an approved picture becomes a library
/// item in the link's album, a rejected one is deleted. An id that no longer waits is in `failed`.
async fn decide(State(lib): State<Library>, Json(r): Json<DecideReq>) -> ApiResult<Json<Value>> {
    let n = r.approve.len() + r.reject.len();
    if n == 0 || n > MAX_DECIDE {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "approve and reject must name 1 to 500 pictures",
        ));
    }
    if r.approve.iter().any(|id| r.reject.contains(id)) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "a picture is in both approve and reject",
        ));
    }
    let l = lib.clone();
    let out = tokio::task::spawn_blocking(move || {
        let (mut approved, mut rejected, mut failed) = (Vec::new(), Vec::new(), Vec::new());
        for id in &r.reject {
            match reject_one(&l, id) {
                Ok(true) => rejected.push(json!(id)),
                Ok(false) => failed.push(json!({ "id": id, "error": "not_waiting" })),
                Err(e) => {
                    tracing::warn!(upload = %id, error = %e, "guest picture: reject failed");
                    failed.push(json!({ "id": id, "error": "failed" }));
                }
            }
        }
        for id in &r.approve {
            match approve_one(&l, id) {
                Ok(Some(item)) => approved.push(json!({ "id": id, "item_id": item })),
                Ok(None) => failed.push(json!({ "id": id, "error": "not_waiting" })),
                Err(e) => {
                    tracing::warn!(upload = %id, error = %e, "guest picture: approve failed");
                    failed.push(json!({ "id": id, "error": "failed" }));
                }
            }
        }
        json!({ "approved": approved, "rejected": rejected, "failed": failed })
    })
    .await?;
    Ok(Json(out))
}

/// Moves a row from one status to another; false when it was not in the first one. Two decisions at
/// once cannot both pass.
fn claim(lib: &Library, id: &str, from: &str, to: &str) -> anyhow::Result<bool> {
    Ok(lib.db.with(|c| {
        c.execute(
            "UPDATE share_uploads SET status = ?3, decided_at = ?4 WHERE id = ?1 AND status = ?2",
            params![id, from, to, now_str()],
        )
    })? > 0)
}

fn reject_one(lib: &Library, id: &str) -> anyhow::Result<bool> {
    if !claim(lib, id, "pending", "rejected")? {
        return Ok(false);
    }
    drop_files(lib, id);
    Ok(true)
}

fn approve_one(lib: &Library, id: &str) -> anyhow::Result<Option<String>> {
    if !claim(lib, id, "pending", "approving")? {
        return Ok(None);
    }
    match add_to_library(lib, id) {
        Ok(item) => {
            drop_files(lib, id);
            Ok(Some(item))
        }
        Err(e) => {
            claim(lib, id, "approving", "pending")?;
            Err(e)
        }
    }
}

fn add_to_library(lib: &Library, id: &str) -> anyhow::Result<String> {
    let (album, guest, mime, taken_at, created_at, width, height) = lib.db.with(|c| {
        c.query_row(
            "SELECT s.album_id, u.guest, u.mime, u.taken_at, u.created_at, u.width, u.height FROM share_uploads u \
             JOIN album_shares s ON s.token = u.token WHERE u.id = ?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            },
        )
    })?;
    let ext = if mime == "image/png" { "png" } else { "jpg" };
    let client = ClientMeta {
        filename: Some(format!("shared-{}.{ext}", id.trim_start_matches("gst_"))),
        mime: Some(mime),
        width: Some(width),
        height: Some(height),
        taken_at: taken_at.or(Some(created_at)),
        source: Some("web-share-guest".into()),
        caption: guest.map(|g| format!("From {g}")),
        ..Default::default()
    };
    // The library consumes its own copy, so a failure leaves the waiting file as it was.
    let tmp = lib.cfg.uploads_dir().join(db::new_id("ing"));
    std::fs::copy(file_of(lib, id), &tmp)?;
    let res = ingest::ingest_file(lib, &tmp, None, &client, None);
    let _ = std::fs::remove_file(&tmp);
    let item = res?.item_id;
    lib.db.with(|c| {
        let tx = c.transaction()?;
        db::add_to_album(&tx, &album, &item)?;
        tx.execute(
            "UPDATE share_uploads SET status = 'approved', item_id = ?2, decided_at = ?3 WHERE id = ?1",
            params![id, item, now_str()],
        )?;
        db::reindex(&tx, &item)?;
        tx.commit()
    })?;
    lib.emit("item.updated", &item);
    Ok(item)
}

/// Put back what a crash left half approved, and delete files that no waiting row names (an album
/// deleted with its links, a crash between the file and its row).
pub fn tidy(lib: &Library) -> anyhow::Result<usize> {
    let waiting: std::collections::HashSet<String> = lib.db.with(|c| {
        let mut st =
            c.prepare("SELECT id FROM share_uploads WHERE status IN ('pending', 'approving')")?;
        let rows = st.query_map([], |r| r.get(0))?;
        rows.collect()
    })?;
    let Ok(dir) = std::fs::read_dir(lib.cfg.guest_dir()) else {
        return Ok(0);
    };
    let mut gone = 0;
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|a| a > Duration::from_secs(3600));
        if old && !waiting.contains(name.trim_end_matches(".jpg")) {
            gone += std::fs::remove_file(e.path()).is_ok() as usize;
        }
    }
    Ok(gone)
}

/// New pictures on one link, to tell the owner about.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    pub token: String,
    pub title: String,
    pub guests: Vec<String>,
    pub ids: Vec<String>,
}

/// The batches that are due at `now`: pictures that wait and were not told, once their link has been
/// quiet for [`QUIET`] or the first has waited [`MAX_WAIT`], and no email about that link is younger
/// than [`MAIL_GAP`].
pub fn due(c: &Connection, now: DateTime<Utc>) -> rusqlite::Result<Vec<Batch>> {
    struct Seen {
        batch: Batch,
        first: String,
        last: String,
    }
    let mut by: BTreeMap<String, Seen> = BTreeMap::new();
    let mut st = c.prepare(
        "SELECT u.id, u.token, u.guest, u.created_at, a.title FROM share_uploads u \
         JOIN album_shares s ON s.token = u.token JOIN albums a ON a.id = s.album_id \
         WHERE u.status = 'pending' AND u.told_at IS NULL ORDER BY u.created_at, u.id",
    )?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (id, token, at): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(3)?);
        let guest: Option<String> = r.get(2)?;
        let title: String = r.get(4)?;
        let s = by.entry(token.clone()).or_insert_with(|| Seen {
            batch: Batch {
                token,
                title,
                guests: Vec::new(),
                ids: Vec::new(),
            },
            first: at.clone(),
            last: at.clone(),
        });
        s.last = at;
        s.batch.ids.push(id);
        if let Some(g) = guest.filter(|g| !s.batch.guests.contains(g)) {
            s.batch.guests.push(g);
        }
    }
    let before =
        |d: chrono::Duration| (now - d).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut out = Vec::new();
    for (token, s) in by {
        let told: Option<String> = c
            .query_row(
                "SELECT MAX(told_at) FROM share_uploads WHERE token = ?1",
                [&token],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if (s.last <= before(QUIET) || s.first <= before(MAX_WAIT))
            && told.is_none_or(|t| t <= before(MAIL_GAP))
        {
            out.push(s.batch);
        }
    }
    Ok(out)
}

/// Where the owner decides, in the app (it needs the owner's login).
const ROUTE: &str = "/gallery/shared";

/// Subject, notice and letter for one batch.
pub fn letter(b: &Batch, link_base: &str) -> (String, String, String) {
    let n = b.ids.len();
    let pictures = if n == 1 {
        "1 picture".to_string()
    } else {
        format!("{n} pictures")
    };
    let who = match b.guests.as_slice() {
        [] => "Someone with the link".to_string(),
        [a] => a.clone(),
        [a, c] => format!("{a} and {c}"),
        [a, rest @ ..] => format!("{a} and {} others", rest.len()),
    };
    let title: String = b
        .title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(80)
        .collect();
    let subject = format!("{pictures} to approve for “{title}”");
    let notice =
        format!("{who} added {pictures} to “{title}”. Approve them to show them in the album.");
    let text = format!(
        "{who} added {pictures} to your shared album “{title}”.\n\n\
         Nobody else can see them until you approve them:\n{link_base}{ROUTE}\n\nLucina"
    );
    (subject, notice, text)
}

/// Send the owner the email and the app notice through the gateway (`POST /v1/mail/owner`, which
/// writes only to the owner's own address, and `POST /v1/notify`). The email is what counts: without
/// it the batch is tried again.
pub async fn tell(cfg: &NotifyConfig, b: &Batch) -> Result<(), String> {
    let (Some(base), Some(file)) = (&cfg.secretary_url, &cfg.service_token_file) else {
        return Err("LUCINA_SECRETARY_SERVER_URL or its token file is not set".into());
    };
    let token = std::fs::read_to_string(file).map_err(|e| format!("service token: {e}"))?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let (subject, notice, text) = letter(b, &cfg.link_base);
    let send = |path: &'static str, body: Value| {
        let req = http
            .post(format!("{base}{path}"))
            .bearer_auth(token.trim())
            .json(&body);
        async move {
            match req.send().await {
                Ok(r) if r.status().is_success() => Ok(()),
                Ok(r) => Err(format!("{path}: HTTP {}", r.status())),
                Err(e) => Err(format!("{path}: {e}")),
            }
        }
    };
    let app = json!({
        "category": "lucina_message",
        "title": subject.chars().take(120).collect::<String>(),
        "body": notice,
        "route": ROUTE,
        "channel": "gallery",
        "dedupKey": format!("share-upload:{}", b.ids.last().map_or("", String::as_str)),
    });
    if let Err(e) = send("/v1/notify", app).await {
        tracing::warn!(error = %e, "guest pictures: app notice failed");
    }
    send(
        "/v1/mail/owner",
        json!({ "subject": subject, "text": text }),
    )
    .await
}

/// Tell the owner about everything that is due; the batches told.
pub async fn tell_due(
    lib: &Library,
    cfg: &NotifyConfig,
    now: DateTime<Utc>,
) -> anyhow::Result<usize> {
    let batches = lib.db.call(move |c| due(c, now)).await?;
    let mut told = 0;
    for b in batches {
        if let Err(e) = tell(cfg, &b).await {
            tracing::warn!(error = %e, pictures = b.ids.len(), "guest pictures: email failed, will try again");
            continue;
        }
        told += 1;
        let at = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        lib.db
            .call(move |c| {
                let tx = c.transaction()?;
                for id in &b.ids {
                    tx.execute(
                        "UPDATE share_uploads SET told_at = ?2 WHERE id = ?1",
                        params![id, at],
                    )?;
                }
                tx.commit()
            })
            .await?;
    }
    Ok(told)
}

/// The service's loop. After a failed email it waits longer, up to half an hour.
pub async fn worker(lib: Library, cfg: NotifyConfig) {
    let back = lib
        .db
        .call(|c| {
            c.execute(
                "UPDATE share_uploads SET status = 'pending' WHERE status = 'approving'",
                [],
            )
        })
        .await;
    if let Err(e) = back {
        tracing::warn!(error = %e, "guest pictures: start failed");
    }
    let mut wait = 30u64;
    let mut tidied: Option<Instant> = None;
    loop {
        if tidied.is_none_or(|t| t.elapsed() > Duration::from_secs(6 * 3600)) {
            tidied = Some(Instant::now());
            let l = lib.clone();
            let _ = tokio::task::spawn_blocking(move || tidy(&l)).await;
        }
        let now = Utc::now();
        let waiting = lib
            .db
            .call(move |c| due(c, now))
            .await
            .map_or(0, |b| b.len());
        let told = if waiting > 0 {
            tell_due(&lib, &cfg, now).await.unwrap_or(0)
        } else {
            0
        };
        wait = if told < waiting {
            (wait * 2).min(1800)
        } else {
            30
        };
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_plain_words() {
        assert_eq!(clean_name(None), None);
        assert_eq!(clean_name(Some("")), None);
        assert_eq!(
            clean_name(Some("S%C3%B8ren%20%20M")).as_deref(),
            Some("Søren M")
        );
        assert_eq!(
            clean_name(Some("http%3A%2F%2Fevil.example%0A<b>")).as_deref(),
            Some("httpevilexample b")
        );
        assert_eq!(clean_name(Some("%zz")), None);
        assert_eq!(clean_name(Some("%FF")), None);
        assert_eq!(clean_name(Some(&"x".repeat(200))).unwrap().len(), MAX_NAME);
        assert_eq!(clean_name(Some("100%")).as_deref(), Some("100"));
    }

    #[test]
    fn only_pictures_are_taken_and_their_metadata_goes() {
        assert!(clean_picture(b"<svg onload=alert(1)>").is_none());
        assert!(clean_picture(b"GIF89a\x01\0\x01\0\0\0\0;").is_none());
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            40,
            20,
            image::Rgb([9, 120, 80]),
        ));
        let plain = jpeg(&img, 90).unwrap();
        // EXIF: orientation 6 (a quarter turn), and bytes after the end.
        let tiff = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        let mut turned = plain[..2].to_vec();
        turned.extend_from_slice(&[0xFF, 0xE1]);
        turned.extend_from_slice(&((tiff.len() + 2) as u16).to_be_bytes());
        turned.extend_from_slice(tiff);
        turned.extend_from_slice(&plain[2..]);
        turned.extend_from_slice(b"PK appended archive");
        let out = clean_picture(&turned).unwrap();
        assert_eq!((out.width, out.height), (20, 40), "stored upright");
        for bytes in [&out.bytes, &out.preview] {
            assert!(!bytes.windows(4).any(|w| w == b"Exif"));
            assert!(!bytes.windows(8).any(|w| w == b"appended"));
        }
        assert!(
            clean_picture(&plain[..plain.len() / 2]).is_none(),
            "a cut picture is refused"
        );
    }

    #[test]
    fn the_letter_says_who_how_many_and_where() {
        let mut b = Batch {
            token: "t".into(),
            title: "Trip\nBcc: x".into(),
            guests: vec!["Anna".into()],
            ids: vec!["a".into()],
        };
        let (subject, _, text) = letter(&b, "https://example.test");
        assert_eq!(subject, "1 picture to approve for “Trip Bcc: x”");
        assert!(text.starts_with("Anna added 1 picture to"));
        assert!(text.contains("https://example.test/gallery/shared"));
        b.ids.push("b".into());
        b.guests = vec!["A".into(), "B".into(), "C".into()];
        assert!(letter(&b, "")
            .1
            .starts_with("A and 2 others added 2 pictures"));
        b.guests.clear();
        assert!(letter(&b, "").1.starts_with("Someone with the link added"));
    }
}
