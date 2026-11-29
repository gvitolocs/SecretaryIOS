//! The `full` rendition: a HEIF photo's whole picture at its own resolution, for the viewers that
//! cannot decode HEIC.
//!
//! Chromium has no HEVC/HEIF decoder, so an `<img>` pointed at a `.HEIC` original shows a broken
//! image; the web viewer needs more than the 1440 px `preview` rendition as soon as the screen is
//! Retina. `GET items/{id}/r/full` answers with the decoded original — JPEG XL when the request's
//! `Accept` names it, JPEG quality 90 otherwise — and `GET items/{id}/original` answers with the
//! very same file when the request is a picture that cannot be shown from the file ([`needs_rendition`],
//! see `http.rs`). Nothing here serves the HEIC bytes: an app that wants the file asks `/original`
//! without either header, or `?download=1`.
//!
//! The picture is made on its first request and kept in `<data_dir>/full-cache/`, not in `thumbs/`:
//! a whole 12 MP rendering is far bigger than a thumbnail and nezopt's root disk is nearly full.
//! The name carries the item's version and its hash, so a new original can never read an old file;
//! `thumbs::generate` clears an item's files, which covers the other way a rendition goes stale (an
//! edit remaking the display files at the same version). Above [`CACHE_LIMIT_BYTES`] the files go,
//! least-recently-served first.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use axum::http::{header, HeaderMap};
use image::DynamicImage;

use crate::config::Config;
use crate::db::Item;
use crate::ingest::Library;
use crate::thumbs;

/// Above this the cache is pruned (never the file just written).
pub const CACHE_LIMIT_BYTES: u64 = 2 << 30;

/// The full renditions live apart from the thumbnails: they are whole pictures.
pub fn cache_dir(cfg: &Config) -> PathBuf {
    cfg.data_dir.join("full-cache")
}

/// One answer of `r/full` (or of an image load of `original`): the file and what it is called.
pub struct Rendition {
    pub path: PathBuf,
    pub mime: &'static str,
    /// The ETag's file part, `full.jxl` or `full.jpg`: two encodings, two validators.
    pub etag_file: &'static str,
    /// The extension the original's name takes in `Content-Disposition`.
    pub ext: &'static str,
}

/// JPEG XL only for a client that says it reads it; the rest get JPEG.
fn wants_jxl(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("image/jxl"))
}

fn form(jxl: bool, path: PathBuf) -> Rendition {
    Rendition {
        path,
        mime: if jxl { "image/jxl" } else { "image/jpeg" },
        etag_file: if jxl { "full.jxl" } else { "full.jpg" },
        ext: if jxl { "jxl" } else { "jpg" },
    }
}

/// One entry of an `Accept`, without its parameters: `image/webp` of `image/webp;q=0.8`.
fn accept_type(entry: &str) -> &str {
    entry.split(';').next().unwrap_or("").trim()
}

fn accept_types(accept: &str) -> impl Iterator<Item = String> + '_ {
    accept
        .split(',')
        .map(|e| accept_type(e).to_ascii_lowercase())
}

/// A client that says it reads a HEIC: Safari names one in its `Accept`, and is happy with the
/// file itself. A q-value says how much it likes the type, not whether it knows it.
fn takes_heic(accept: &str) -> bool {
    accept_types(accept).any(|t| t == "image/heic" || t == "image/heif")
}

/// An `Accept` naming a real image type — `image/avif`, not the general `image/*` or `*/*`: the
/// request is asking for a picture to show.
fn names_image_type(accept: &str) -> bool {
    accept_types(accept).any(|t| t.starts_with("image/") && !t.ends_with("/*"))
}

/// Whether `/original` answers this request with the rendition instead of the file: something is
/// loading a picture here, and it cannot decode HEIC. `Sec-Fetch-Dest: image` is the sure word of an
/// `<img>`, but the Mac app re-issues its requests through `session.fetch` and may not carry it, so
/// a concrete image type in `Accept` says the same. An app (`*/*`), a `fetch()` and a navigation name
/// none of either.
pub fn needs_rendition(headers: &HeaderMap) -> bool {
    let dest = headers
        .get("sec-fetch-dest")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|d| d.eq_ignore_ascii_case("image"));
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    (dest || names_image_type(accept)) && !takes_heic(accept)
}

/// A photo whose original is a HEIF file: by its type, or by the name it came with when the type
/// came generic.
pub fn is_heif_item(item: &Item) -> bool {
    heif_named(&item.mime, &item.title)
}

fn heif_named(mime: &str, title: &str) -> bool {
    if matches!(mime, "image/heic" | "image/heif") {
        return true;
    }
    let title = title.to_ascii_lowercase();
    title.ends_with(".heic") || title.ends_with(".heif")
}

/// `<id>-<version>-<hash prefix 16>.<ext>`; the caller has checked the id.
fn cache_path(cfg: &Config, item: &Item, jxl: bool) -> PathBuf {
    let hash: String = item.hash.chars().take(16).collect();
    let ext = if jxl { "jxl" } else { "jpg" };
    cache_dir(cfg).join(format!("{}-{}-{hash}.{ext}", item.id, item.version))
}

/// The whole HEIF picture, from the cache or made now on the blocking pool. `None` when there is
/// nothing to show: no original and no rendering of it, or a picture no decoder reads.
pub async fn rendition(
    lib: &Library,
    item: &Item,
    original: &Path,
    headers: &HeaderMap,
) -> Option<Rendition> {
    let jxl = wants_jxl(headers);
    let dst = cache_path(&lib.cfg, item, jxl);
    if usable(&dst) {
        touch(&dst);
        return Some(form(jxl, dst));
    }
    let cfg = lib.cfg.clone();
    let src = original.to_path_buf();
    let thumbs = thumbs::dir_for(&cfg, &item.id);
    let out = dst.clone();
    let made = tokio::task::spawn_blocking(move || make(&cfg, &src, &thumbs, &out, jxl)).await;
    match made {
        Ok(Ok(())) => Some(form(jxl, dst)),
        Ok(Err(e)) => {
            tracing::warn!(item = %item.id, error = %e, "the full rendition could not be made");
            None
        }
        Err(e) => {
            tracing::warn!(item = %item.id, error = %e, "the full rendition job died");
            None
        }
    }
}

fn usable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// The picture, encoded and in place. Blocking: the decode runs ffprobe and ffmpeg.
fn make(cfg: &Config, src: &Path, thumb_dir: &Path, dst: &Path, jxl: bool) -> anyhow::Result<()> {
    let img = match crate::heif::render_full(cfg, src) {
        Ok(img) => img,
        // No original, or one this ffmpeg cannot read: the rendering we were given is the picture.
        Err(e) => {
            let source = thumbs::display_source(thumb_dir, src).ok_or(e)?;
            thumbs::load_oriented(&source)?
        }
    };
    let bytes = if jxl {
        encode_display_jxl(&img)?
    } else {
        encode_jpeg(&img, 90)?
    };
    write_cached(dst, &bytes)?;
    crate::archive_jxl::prune_cache(&cache_dir(cfg), dst, CACHE_LIMIT_BYTES);
    Ok(())
}

/// Temp file in the same directory, then the rename: two requests making the same picture at the
/// same time both succeed, and the file is never seen half written.
fn write_cached(dst: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let dir = dst
        .parent()
        .ok_or_else(|| anyhow::anyhow!("the cache path has no directory"))?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}.{:?}.part",
        dst.file_name().and_then(|n| n.to_str()).unwrap_or("obj"),
        std::process::id(),
        std::thread::current().id()
    ));
    if let Err(e) = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, dst)) {
        let _ = std::fs::remove_file(&tmp);
        // The other writer got there first: its bytes are the same picture.
        if !usable(dst) {
            return Err(e.into());
        }
    }
    Ok(())
}

/// Every cached rendition of one item: gone when its renditions are made again (`thumbs::generate`),
/// so an edit at the same version leaves no stale full picture.
pub fn purge_item(cfg: &Config, item_id: &str) {
    let Ok(rd) = std::fs::read_dir(cache_dir(cfg)) else {
        return;
    };
    let stem = format!("{item_id}-");
    for entry in rd.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&stem) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// JPEG XL at the display distance: the picture a viewer shows, not the archive copy (which is
/// byte-exact and slower to make).
fn encode_display_jxl(img: &DynamicImage) -> anyhow::Result<Vec<u8>> {
    let rgb = img.to_rgb8();
    let mut enc = jpegxl_rs::encoder_builder()
        .quality(crate::archive_jxl::DISPLAY_DISTANCE)
        .speed(crate::archive_jxl::ARCHIVE_EFFORT)
        .build()
        .map_err(|e| anyhow::anyhow!("jxl encoder: {e}"))?;
    enc.encode::<u8>(rgb.as_raw(), rgb.width(), rgb.height())
        .map_err(|e| anyhow::anyhow!("jxl encode: {e}"))
}

fn encode_jpeg(img: &DynamicImage, quality: u8) -> anyhow::Result<Vec<u8>> {
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality)
        .encode_image(&img.to_rgb8())?;
    Ok(buf)
}

/// The original's name wearing the rendition's extension: `IMG_7934.HEIC` as `IMG_7934.jpg`.
pub fn display_name(name: &str, ext: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => format!("{}.{}", &name[..i], ext),
        _ => format!("{name}.{ext}"),
    }
}

/// Serving a file moves it to the end of the queue, so eviction drops what was served longest ago
/// rather than what was written longest ago.
fn touch(path: &Path) {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    // No times: both become the current one.
    unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), std::ptr::null(), 0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn write_at(dir: &Path, name: &str, len: usize, age: Duration) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, vec![7u8; len]).unwrap();
        let then = SystemTime::now() - age;
        let tv = libc::timespec {
            tv_sec: then
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs() as libc::time_t,
            tv_nsec: 0,
        };
        let both = [tv, tv];
        let c = CString::new(path.as_os_str().as_bytes()).unwrap();
        unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), both.as_ptr(), 0) };
        path
    }

    /// The pruner this cache shares with the archive's: oldest first, down to three quarters of the
    /// limit, never the file that was just written.
    #[test]
    fn prune_takes_the_oldest_and_keeps_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let old = write_at(dir, "a.jpg", 600, Duration::from_secs(300));
        let middle = write_at(dir, "b.jpg", 100, Duration::from_secs(200));
        let part = write_at(dir, "c.jpg.part", 100, Duration::from_secs(10));
        let keep = write_at(dir, "keep.jpg", 600, Duration::from_secs(1));
        crate::archive_jxl::prune_cache(dir, &keep, 1000);
        assert!(keep.is_file(), "the file just written is never taken");
        assert!(part.is_file(), "a half-written file is not cache");
        assert!(!old.is_file(), "the oldest served file goes first");
        assert!(middle.is_file(), "three quarters of the limit is enough");
    }

    #[test]
    fn one_item_only_loses_its_own_files() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = Config::for_dirs(tmp.path().join("data"), tmp.path().join("store"));
        let dir = cache_dir(&cfg);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("itm_a-1-ffff.jpg"), b"x").unwrap();
        std::fs::write(dir.join("itm_a-2-ffff.jxl"), b"x").unwrap();
        std::fs::write(dir.join("itm_ab-1-ffff.jpg"), b"y").unwrap();
        purge_item(&cfg, "itm_a");
        assert!(!dir.join("itm_a-1-ffff.jpg").exists());
        assert!(!dir.join("itm_a-2-ffff.jxl").exists());
        assert!(dir.join("itm_ab-1-ffff.jpg").is_file());
    }

    #[test]
    fn the_answer_follows_the_request() {
        let mut h = HeaderMap::new();
        assert!(!wants_jxl(&h), "no Accept means JPEG");
        // Chromium's list: everything it decodes, and HEIC is not in it.
        h.insert(
            header::ACCEPT,
            "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8"
                .parse()
                .unwrap(),
        );
        assert!(!wants_jxl(&h));
        h.insert(header::ACCEPT, "image/jxl,*/*".parse().unwrap());
        assert!(wants_jxl(&h));
        let r = form(true, PathBuf::from("x"));
        assert_eq!(
            (r.mime, r.etag_file, r.ext),
            ("image/jxl", "full.jxl", "jxl")
        );
        assert_eq!(display_name("IMG_7934.HEIC", "jpg"), "IMG_7934.jpg");
        assert_eq!(display_name("IMG_7934", "jxl"), "IMG_7934.jxl");
    }

    /// A browser loading a picture it cannot decode gets the rendition; every other client the file.
    #[test]
    fn the_original_negotiates_by_what_the_client_says_it_reads() {
        let ask = |dest: Option<&str>, accept: &str| {
            let mut h = HeaderMap::new();
            if let Some(d) = dest {
                h.insert("sec-fetch-dest", d.parse().unwrap());
            }
            h.insert(header::ACCEPT, accept.parse().unwrap());
            needs_rendition(&h)
        };
        const CHROMIUM: &str = "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8";
        const SAFARI: &str = "image/webp,image/avif,image/jxl,image/heic,image/heic-sequence,video/*;q=0.8,image/png,image/svg+xml,image/*;q=0.8,*/*;q=0.5";
        assert!(ask(Some("image"), CHROMIUM));
        // The Mac app: the same Accept, but its session.fetch may drop the destination.
        assert!(ask(None, CHROMIUM));
        assert!(ask(Some("empty"), "image/jxl,image/avif,image/*"));
        assert!(!ask(Some("image"), SAFARI), "Safari reads the HEIC itself");
        assert!(!ask(Some("image"), "text/html,image/heif;q=0.9,*/*"));
        // Naming only the sequence type is not naming `image/heic`: the rule is the two names.
        assert!(ask(Some("image"), "image/heic-sequence,image/*"));
        assert!(!ask(Some("empty"), "*/*"), "an app and a fetch()");
        assert!(!ask(None, "*/*"));
        assert!(
            !ask(Some("document"), "text/html,application/xhtml+xml"),
            "a navigation"
        );
        assert!(!ask(None, ""), "a request that says nothing");
        assert!(ask(Some("image"), ""), "the destination alone");
    }

    #[test]
    fn a_heif_photo_is_known_by_its_type_or_its_name() {
        assert!(heif_named("image/heic", "IMG_1.bin"));
        assert!(heif_named("image/heif", "IMG_1"));
        assert!(heif_named("application/octet-stream", "IMG_1.HEIC"));
        assert!(heif_named("", "img_2.heif"));
        assert!(!heif_named("image/jpeg", "IMG_1.JPG"));
        assert!(!heif_named("image/jpeg", "the-heic-one.jpg"));
    }
}
