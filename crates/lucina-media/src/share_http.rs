//! Album share links over HTTP (`docs/media-library.md`, "Share links").
//!
//! - The owner's routes sit behind the upstream key with the rest of `/v1/media`.
//! - Everything under `/v1/media/a/{token}` is public: `upstream_guard` lets it through, like the
//!   play tokens. Every public handler goes through [`gate`] (a well-formed token, the rate limit,
//!   then the verified [`share::decide`]) before it reads anything of the album.
//! - The public side serves only the JPEG renditions with their metadata stripped (no EXIF, no
//!   GPS), and the original only when the link allows it. The item list has no place, camera,
//!   caption or file name.

use std::sync::OnceLock;
use std::time::Instant;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{self, now_str};
use crate::http::{serve_file, ApiError, ApiResult};
use crate::ingest::{self, Library};
use crate::share::{self, Access, ShareRow};
use crate::thumbs;

/// Items per page of a share's item list.
const PAGE: usize = 60;

fn limiter() -> &'static share::RateLimit {
    static L: OnceLock<share::RateLimit> = OnceLock::new();
    L.get_or_init(share::RateLimit::default)
}

/// The owner's routes (behind the upstream key).
pub fn owner_routes() -> Router<Library> {
    Router::new()
        .route(
            "/v1/media/albums/{id}/shares",
            get(album_shares).post(create_share),
        )
        .route("/v1/media/shares", get(all_shares))
        .route("/v1/media/shares/{token}", delete(revoke))
}

/// The public routes (no key; the guard lets `/v1/media/a/` through).
pub fn public_routes() -> Router<Library> {
    Router::new()
        .route("/v1/media/a/{token}", get(page))
        .route("/v1/media/a/{token}/items", get(items))
        .route("/v1/media/a/{token}/i/{item}/{which}", get(item_file))
}

#[derive(Deserialize, Default)]
struct CreateReq {
    expires_in_days: Option<u32>,
    allow_original: Option<bool>,
    allow_upload: Option<bool>,
}

/// The longest a link may live.
const MAX_EXPIRY_DAYS: u32 = 3650;

/// RFC 3339 expiry for `days` from now (at least 1, at most [`MAX_EXPIRY_DAYS`]); `None` = never.
pub(crate) fn expiry_after(
    now: chrono::DateTime<chrono::Utc>,
    days: Option<u32>,
) -> Option<String> {
    days.map(|d| {
        (now + chrono::Duration::days(i64::from(d.clamp(1, MAX_EXPIRY_DAYS))))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    })
}

/// The owner's view of one link: the row, what it shares and how it is doing. `kind` is `album`
/// (a real album) or `selection` (the hidden album behind a link made from chosen photos);
/// `title`, `count` (visible items now) and the cover come from that album.
pub(crate) fn share_json(
    lib: &Library,
    c: &rusqlite::Connection,
    s: &ShareRow,
) -> rusqlite::Result<Value> {
    let now = now_str();
    let expired = s.expires_at.as_deref().is_some_and(|e| e <= now.as_str());
    let album = db::get_album_any(c, &s.album_id)?;
    let selection = album.as_ref().is_some_and(|a| {
        a.system_key
            .as_deref()
            .is_some_and(|k| k.starts_with(db::SHARE_ALBUM_PREFIX))
    });
    let cover = db::album_visible_items(c, &s.album_id, 0, 1)?
        .0
        .pop()
        .map(|(it, _)| it);
    let cover_thumb = cover.as_ref().map(|it| match &lib.signer {
        Some(sg) => format!("{}/thumb.jpg", sg.base(&it.id).0),
        None => format!("/v1/media/items/{}/thumb?size=256&v={}", it.id, it.version),
    });
    Ok(json!({
        "token": s.token,
        "url_path": format!("/v1/media/a/{}", s.token),
        "public_path": format!("/a/{}", s.token),
        "kind": if selection { "selection" } else { "album" },
        "album_id": (!selection).then_some(&s.album_id),
        "title": album.as_ref().map(|a| a.title.clone()),
        "count": album.as_ref().map_or(0, |a| a.count),
        "cover_item": cover.as_ref().map(|it| it.id.clone()),
        "cover_thumb": cover_thumb,
        "created_at": s.created_at,
        "expires_at": s.expires_at,
        "revoked_at": s.revoked_at,
        "allow_original": s.allow_original,
        "allow_upload": s.allow_upload,
        "views": s.views,
        "last_view_at": s.last_view_at,
        "live": s.revoked_at.is_none() && !expired,
    }))
}

async fn create_share(
    State(lib): State<Library>,
    Path(album): Path<String>,
    body: Option<Json<CreateReq>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let r = body.map(|b| b.0).unwrap_or_default();
    let token = share::new_token()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let now = chrono::Utc::now();
    let expires_at = expiry_after(now, r.expires_in_days);
    let row = ShareRow {
        token,
        album_id: album.clone(),
        created_at: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        expires_at,
        revoked_at: None,
        allow_original: r.allow_original.unwrap_or(false),
        allow_upload: r.allow_upload.unwrap_or(false),
        views: 0,
        last_view_at: None,
    };
    let saved = row.clone();
    let l = lib.clone();
    let made = lib
        .db
        .call(move |c| {
            if db::get_album(c, &album)?.is_none() {
                return Ok(None);
            }
            db::insert_share(c, &saved)?;
            Ok(Some(share_json(&l, c, &saved)?))
        })
        .await?;
    match made {
        Some(v) => Ok((StatusCode::CREATED, Json(v))),
        None => Err(ApiError(StatusCode::NOT_FOUND, "no such album".into())),
    }
}

async fn album_shares(
    State(lib): State<Library>,
    Path(album): Path<String>,
) -> ApiResult<Json<Value>> {
    let l = lib.clone();
    let shares = lib
        .db
        .call(move |c| shares_json(&l, c, Some(&album)))
        .await?;
    Ok(Json(json!({ "shares": shares })))
}

async fn all_shares(State(lib): State<Library>) -> ApiResult<Json<Value>> {
    let l = lib.clone();
    let shares = lib.db.call(move |c| shares_json(&l, c, None)).await?;
    Ok(Json(json!({ "shares": shares })))
}

fn shares_json(
    lib: &Library,
    c: &rusqlite::Connection,
    album: Option<&str>,
) -> rusqlite::Result<Vec<Value>> {
    db::list_shares(c, album)?
        .iter()
        .map(|s| share_json(lib, c, s))
        .collect()
}

async fn revoke(State(lib): State<Library>, Path(token): Path<String>) -> ApiResult<StatusCode> {
    let found = lib.db.call(move |c| db::revoke_share(c, &token)).await?;
    if found {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(StatusCode::NOT_FOUND, "no such share".into()))
    }
}

fn status_of(a: Access) -> Option<ApiError> {
    match a {
        Access::Page | Access::Item | Access::Original => None,
        Access::NotFound => Some(ApiError(StatusCode::NOT_FOUND, "not found".into())),
        Access::Gone => Some(ApiError(
            StatusCode::GONE,
            "this link was revoked or has expired".into(),
        )),
        Access::Forbidden => Some(ApiError(
            StatusCode::FORBIDDEN,
            "this link does not allow originals".into(),
        )),
    }
}

/// Every public request: a token `new_token` could have made, under the rate limit, then the rule.
pub(crate) async fn gate(
    lib: &Library,
    token: &str,
    item: Option<&str>,
    want_original: bool,
) -> ApiResult<ShareRow> {
    if !share::token_well_formed(token) {
        return Err(ApiError(StatusCode::NOT_FOUND, "not found".into()));
    }
    if !limiter().allow(token, Instant::now()) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many requests".into(),
        ));
    }
    let (t, i) = (token.to_string(), item.map(str::to_string));
    let (row, in_album) = lib
        .db
        .call(move |c| {
            let row = db::get_share(c, &t)?;
            let in_album = match (&row, &i) {
                (Some(r), Some(id)) => Some(db::item_visible_in_album(c, &r.album_id, id)?),
                (None, Some(_)) => Some(false),
                _ => None,
            };
            Ok((row, in_album))
        })
        .await?;
    let access = share::decide(row.as_ref(), &now_str(), in_album, want_original);
    match (status_of(access), row) {
        (None, Some(r)) => Ok(r),
        (Some(e), _) => Err(e),
        (None, None) => Err(ApiError(StatusCode::NOT_FOUND, "not found".into())),
    }
}

/// Headers on everything public: never indexed, no referrer, nothing framed or cached by others.
pub(crate) fn public_headers(res: &mut Response, cache: &'static str) {
    let h = res.headers_mut();
    h.insert(
        "x-robots-tag",
        HeaderValue::from_static("noindex, nofollow"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
}

fn escape_html(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".into(),
            '<' => "&lt;".into(),
            '>' => "&gt;".into(),
            '"' => "&quot;".into(),
            '\'' => "&#39;".into(),
            c => c.to_string(),
        })
        .collect()
}

async fn page(State(lib): State<Library>, Path(token): Path<String>) -> ApiResult<Response> {
    let row = gate(&lib, &token, None, false).await?;
    let (album_id, t) = (row.album_id.clone(), token.clone());
    let (title, count) = lib
        .db
        .call(move |c| {
            db::count_share_view(c, &t)?;
            let album = db::get_album_any(c, &album_id)?;
            Ok(album.map(|a| (a.title, a.count)).unwrap_or_default())
        })
        .await?;
    let nonce = share::new_token()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let html = SHARE_PAGE
        .replace("{{TITLE}}", &escape_html(&title))
        .replace("{{COUNT}}", &count.to_string())
        .replace("{{NONCE}}", &nonce)
        .replace(
            "{{ORIGINALS}}",
            if row.allow_original { "true" } else { "false" },
        )
        .replace(
            "{{UPLOADS}}",
            if row.allow_upload { "true" } else { "false" },
        );
    let mut res = ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response();
    let csp = format!(
        "default-src 'none'; img-src 'self' blob:; media-src 'self'; style-src 'unsafe-inline'; \
         script-src 'nonce-{nonce}'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    );
    res.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&csp)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    );
    public_headers(&mut res, "private, no-store");
    Ok(res)
}

#[derive(Deserialize)]
struct ItemsQuery {
    cursor: Option<String>,
    limit: Option<usize>,
}

async fn items(
    State(lib): State<Library>,
    Path(token): Path<String>,
    Query(q): Query<ItemsQuery>,
) -> ApiResult<Response> {
    let row = gate(&lib, &token, None, false).await?;
    let offset: usize = q
        .cursor
        .as_deref()
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let limit = q.limit.unwrap_or(PAGE).clamp(1, 200);
    let album_id = row.album_id.clone();
    let (title, cover, list, total, sections) = lib
        .db
        .call(move |c| {
            let (title, cover) = db::get_album_any(c, &album_id)?
                .map(|a| (a.title, a.cover_item))
                .unwrap_or_default();
            // The album's own cover, while it is one of the pictures this link shows.
            let cover = match cover {
                Some(id) if db::item_visible_in_album(c, &album_id, &id)? => {
                    db::get_item(c, &id)?.filter(|it| it.kind == "photo")
                }
                _ => None,
            };
            let (list, total) = db::album_visible_items(c, &album_id, offset, limit)?;
            let sections = crate::sections::of_album(c, &album_id)?;
            Ok((title, cover, list, total, sections))
        })
        .await?;
    let out: Vec<Value> = list
        .iter()
        .map(|(it, section)| {
            let id = &it.id;
            let video = it.kind == "video";
            // Videos play from the stream router's play-token file route (/v1/media/s/…), which
            // p1 already passes through; the player needs the file, so a shared video is playable
            // whether or not the link allows downloading originals.
            let play = video
                .then(|| {
                    lib.signer
                        .as_ref()
                        .map(|s| format!("{}/file", s.base(id).0))
                })
                .flatten();
            json!({
                "id": id,
                "kind": it.kind,
                "section": section,
                "width": it.width,
                "height": it.height,
                "taken_at": it.taken_at.as_deref().and_then(share::date_only),
                "duration_ms": it.duration_ms,
                "thumb": format!("i/{id}/thumb"),
                "large": format!("i/{id}/{}", if video { "poster" } else { "large" }),
                "original": row.allow_original.then(|| format!("i/{id}/original")),
                "play": play,
            })
        })
        .collect();
    let next = (offset + list.len() < total as usize).then(|| (offset + list.len()).to_string());
    let mut res =
        Json(json!({ "title": title, "total": total, "cover": cover.map(|it| format!("i/{}/large", it.id)), "items": out, "sections": sections, "next_cursor": next }))
            .into_response();
    public_headers(&mut res, "private, no-store");
    Ok(res)
}

async fn item_file(
    State(lib): State<Library>,
    Path((token, item, which)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let file = match which.as_str() {
        "thumb" => "s.jpg",
        "large" => "l.jpg",
        "poster" => "poster.jpg",
        "original" => "",
        _ => return Err(ApiError(StatusCode::NOT_FOUND, "not found".into())),
    };
    let want_original = file.is_empty();
    gate(&lib, &token, Some(&item), want_original).await?;
    if want_original {
        let l = lib.clone();
        let iid = item.clone();
        let (path, it) = tokio::task::spawn_blocking(move || ingest::original_path(&l, &iid))
            .await??
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "not found".into()))?;
        if !path.is_file() {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "original is not reachable right now".into(),
            ));
        }
        let etag = crate::archive_jxl::original_etag(&lib.cfg, &path, &it.hash);
        let mut res = serve_file(headers, path, &it.mime, &etag, "private, no-store").await?;
        res.headers_mut().insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
        public_headers(&mut res, "private, no-store");
        return Ok(res);
    }
    if item.contains('/') || item.contains("..") {
        return Err(ApiError(StatusCode::NOT_FOUND, "not found".into()));
    }
    let path = thumbs::dir_for(&lib.cfg, &item).join(file);
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError(StatusCode::NOT_FOUND, "not found".into()))?;
    // Never serve a picture whose metadata could not be stripped.
    let clean = tokio::task::spawn_blocking(move || share::strip_jpeg_metadata(&bytes))
        .await?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "not found".into()))?;
    let mut res = ([(header::CONTENT_TYPE, "image/jpeg")], clean).into_response();
    public_headers(&mut res, "private, max-age=3600");
    Ok(res)
}

/// The share page: one file, no external resources; the script carries the CSP nonce.
const SHARE_PAGE: &str = include_str!("share_page.html");
