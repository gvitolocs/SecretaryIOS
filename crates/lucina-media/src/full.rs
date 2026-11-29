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
//!
//! Making one is heavy, so [`ENCODERS`] of them are made at a time however many items ask, and the
//! requests for one picture share its encoding: the second waits for the file the first wrote rather
//! than running the decoder again. Both slots belong to the job, so a client hanging up mid-decode
//! starts neither a second encode nor a second charge on the budget. Where the original cannot be
//! decoded at all, the item's own rendering goes out instead — `edited.jpg` or `preview.jpg`, uncached
//! and under a validator of its own, since it is a smaller picture than the one the route names. Such
//! a picture is remembered with a failure: neither is tried again for [`RETRY_AFTER`].

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{header, HeaderMap};
use image::DynamicImage;

use crate::config::Config;
use crate::db::Item;
use crate::ingest::Library;
use crate::thumbs;

/// Above this the cache is pruned (never the file just written).
pub const CACHE_LIMIT_BYTES: u64 = 2 << 30;
/// Whole pictures encoded at a time: one of them is seconds of CPU and a megabyte of RAM for a
/// phone's 12 MP original, and a gallery opening asks for many.
pub const ENCODERS: usize = 2;
/// A picture whose making failed is tried again after this, not on every request.
pub const RETRY_AFTER: Duration = Duration::from_secs(600);
/// A cached rendition is the original's own size, so it can be kept for a year.
const CACHED: &str = "private, max-age=31536000, immutable";
/// A rendering of it instead is somebody else's file, so a client must not keep it as the picture.
const UNCACHED: &str = "private, no-cache";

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
    /// What a client may keep it for: only the cached picture is the original's own size.
    pub cache: &'static str,
    /// Ours to throw away when it turns out not to be readable: a cached encoding, not one of the
    /// item's own files.
    pub cached: bool,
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
        cache: CACHED,
        cached: true,
    }
}

/// A rendering of the picture rather than its whole: the editor's derivative or `preview.jpg`, served
/// from where it is. It is a smaller picture than the rendition, so it is not written into the cache
/// under the rendition's name and no client is asked to keep it: its validator says what it is.
fn fallback(path: PathBuf) -> Rendition {
    Rendition {
        path,
        mime: "image/jpeg",
        etag_file: "full-fallback.jpg",
        ext: "jpg",
        cache: UNCACHED,
        cached: false,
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
/// loading a picture here, and it cannot decode HEIC.
///
/// A `Sec-Fetch-Dest` says what the request is for and outranks the `Accept`, which for a browser is
/// its standing list of decodable types rather than a wish: only `image` — an `<img>` — wants a
/// picture. A `document`, an `empty` fetch() and a download keep the file. When the header is absent
/// (the Mac app re-issues through `session.fetch`, which may drop it) the `Accept` is the only word,
/// and a concrete image type without `image/heic`/`image/heif` means the same thing an `image`
/// destination does.
pub fn needs_rendition(headers: &HeaderMap) -> bool {
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if takes_heic(accept) {
        return false;
    }
    match headers.get("sec-fetch-dest").and_then(|v| v.to_str().ok()) {
        Some(dest) => dest.eq_ignore_ascii_case("image"),
        None => names_image_type(accept),
    }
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

/// What one encoding is asked for: the item, its version and the format, so a new original or a
/// different client is a different question.
pub fn encode_key(item_id: &str, version: i64, jxl: bool) -> String {
    format!(
        "full-{item_id}-{version}-{}",
        if jxl { "jxl" } else { "jpg" }
    )
}

/// The slot of one encoding, made when first asked for: requests for the same picture wait behind it
/// and find the file the first one wrote, instead of each running the decoder.
///
/// The map holds a `Weak`, so an entry lives exactly as long as a request holds the slot and cannot
/// grow with the items the service has ever rendered.
fn flight(lib: &Library, key: &str) -> Arc<tokio::sync::Semaphore> {
    let fresh = Arc::new(tokio::sync::Semaphore::new(1));
    let Ok(mut map) = lib.full_flight.lock() else {
        // The map cannot be shared, so this request encodes on a slot of its own.
        return fresh;
    };
    map.retain(|_, slot| slot.strong_count() > 0);
    if let Some(held) = map.get(key).and_then(|w| w.upgrade()) {
        return held;
    }
    map.insert(key.to_string(), Arc::downgrade(&fresh));
    fresh
}

/// Whether a job for `key` failed so recently that asking again should not run it.
pub fn failed_recently(lib: &Library, key: &str) -> bool {
    lib.failed_recently.lock().is_ok_and(|set| {
        set.get(key)
            .is_some_and(|when| when.elapsed() < RETRY_AFTER)
    })
}

/// Notes a failure, and forgets the ones the ten minutes have passed on.
pub fn note_failure(lib: &Library, key: &str) {
    if let Ok(mut set) = lib.failed_recently.lock() {
        set.retain(|_, when| when.elapsed() < RETRY_AFTER);
        set.insert(key.to_string(), Instant::now());
    }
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
    let key = encode_key(&item.id, item.version, jxl);
    if is_cached(&dst).await {
        return Some(form(jxl, dst));
    }
    // Remembered as one that cannot be made here: its rendering still answers, without the decoder
    // running again for it on every request.
    if failed_recently(lib, &key) {
        return stand_in(lib, &item.id).await;
    }
    let slot = flight(lib, &key);
    let permit = slot.clone().acquire_owned().await.ok()?;
    let encoder = lib.full_encodes.clone().acquire_owned().await.ok()?;
    let cfg = lib.cfg.clone();
    let src = original.to_path_buf();
    let thumbs = thumbs::dir_for(&cfg, &item.id);
    let out = dst.clone();
    let made = tokio::task::spawn_blocking(move || {
        // Both slots belong to the job: a client hanging up while it runs neither frees the picture
        // for a second encode nor spends the service's budget twice. Waiting for the slots can mean
        // another request made this very file, so the cache is looked at again here.
        let _permit = permit;
        let _encoder = encoder;
        if usable(&out) {
            touch(&out);
            return Ok(Made::Cached);
        }
        make(&cfg, &src, &thumbs, &out, jxl)
    })
    .await;
    match made {
        Ok(Ok(Made::Cached)) => Some(form(jxl, dst)),
        Ok(Ok(Made::Rendered(path))) => {
            // The original stands no better chance of decoding on the next request: remembered as a
            // failure, though it is answered from the item's own rendering meanwhile.
            note_failure(lib, &key);
            Some(fallback(path))
        }
        Ok(Err(e)) => {
            note_failure(lib, &key);
            tracing::warn!(item = %item.id, error = %e, "the full rendition could not be made");
            None
        }
        Err(e) => {
            note_failure(lib, &key);
            tracing::warn!(item = %item.id, error = %e, "the full rendition job died");
            None
        }
    }
}

/// The cached file, checked and moved to the end of the queue off the runtime.
async fn is_cached(path: &Path) -> bool {
    let path = path.to_path_buf();
    let want = move || -> bool {
        if !usable(&path) {
            return false;
        }
        touch(&path);
        true
    };
    tokio::task::spawn_blocking(want).await.unwrap_or(false)
}

/// The item's own rendering, for a picture this server cannot decode: `None` when there is none.
async fn stand_in(lib: &Library, item_id: &str) -> Option<Rendition> {
    let dir = thumbs::dir_for(&lib.cfg, item_id);
    tokio::task::spawn_blocking(move || fallback_source(&dir).map(fallback))
        .await
        .unwrap_or(None)
}

fn usable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// What making the picture came to.
enum Made {
    /// The rendition, in place in the cache.
    Cached,
    /// Only a rendering of the picture was to be had: served from where it is, and not cached.
    Rendered(PathBuf),
}

/// The picture, encoded and in place. Blocking: the decode runs ffprobe and ffmpeg.
fn make(cfg: &Config, src: &Path, thumb_dir: &Path, dst: &Path, jxl: bool) -> anyhow::Result<Made> {
    let img = match crate::heif::render_full(cfg, src) {
        Ok(img) => img,
        // No original, or one this ffmpeg cannot read: the rendering we were given is the picture,
        // and it is a smaller one, so it goes out as it stands rather than as this item's rendition.
        Err(e) => {
            return match fallback_source(thumb_dir) {
                Some(path) => Ok(Made::Rendered(path)),
                None => Err(e),
            }
        }
    };
    let bytes = if jxl {
        encode_display_jxl(&img)?
    } else {
        encode_jpeg(&img, 90)?
    };
    write_cached(dst, &bytes)?;
    crate::archive_jxl::prune_cache(&cache_dir(cfg), dst, CACHE_LIMIT_BYTES);
    Ok(Made::Cached)
}

/// The JPEG to answer with when the original cannot be decoded here: the editor's derivative, or the
/// rendering the phone sent (which `heif.rs` stitches when the upload came without one).
fn fallback_source(thumb_dir: &Path) -> Option<PathBuf> {
    let edited = thumb_dir.join(thumbs::EDITED_FILE);
    if edited.is_file() {
        return Some(edited);
    }
    let preview = thumb_dir.join("preview.jpg");
    preview.is_file().then_some(preview)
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
    /// Where the request says what it is for, that is what counts: its `Accept` is a browser's
    /// standing list of types it can decode, not a wish about this particular URL.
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
        // What Chromium sends when the address bar or a page itself is asked for: the same image
        // list as an `<img>`, and it is still not a picture being loaded.
        const NAVIGATION: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8";
        assert!(ask(Some("image"), CHROMIUM));
        // The Mac app: the same Accept, but its session.fetch may drop the destination.
        assert!(ask(None, CHROMIUM));
        assert!(ask(None, "image/jxl,image/avif,image/*"));
        assert!(!ask(Some("image"), SAFARI), "Safari reads the HEIC itself");
        assert!(!ask(Some("image"), "text/html,image/heif;q=0.9,*/*"));
        // Naming only the sequence type is not naming `image/heic`: the rule is the two names.
        assert!(ask(Some("image"), "image/heic-sequence,image/*"));
        assert!(
            !ask(Some("empty"), "image/jxl,image/avif,image/*"),
            "a fetch() says where the bytes go, and it is not an <img>"
        );
        assert!(!ask(Some("empty"), "*/*"), "an app and a fetch()");
        assert!(!ask(None, "*/*"));
        assert!(
            !ask(Some("document"), NAVIGATION),
            "a navigation, whatever its Accept names"
        );
        assert!(
            !ask(Some("document"), "text/html,application/xhtml+xml"),
            "a navigation"
        );
        assert!(
            !ask(Some("empty"), CHROMIUM),
            "the destination outranks the standing image list"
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

    fn library() -> (tempfile::TempDir, Library) {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = Config::for_dirs(tmp.path().join("data"), tmp.path().join("store"));
        cfg.quiet_start = 0;
        cfg.quiet_end = 0;
        crate::store::init_store(&cfg).unwrap();
        (tmp, Library::open(cfg).unwrap())
    }

    /// Requests for one picture share its slot, so the second finds the file the first wrote instead
    /// of running the decoder again; another format or version is another question.
    #[tokio::test]
    async fn one_picture_is_made_by_one_request_at_a_time() {
        let (_tmp, lib) = library();
        let a = flight(&lib, "itm_a-1-jxl");
        let same = flight(&lib, "itm_a-1-jxl");
        let other = flight(&lib, "itm_a-1-jpg");
        assert!(Arc::ptr_eq(&a, &same), "the same question, the same slot");
        assert!(!Arc::ptr_eq(&a, &other), "the other format waits apart");
        let held = a.clone().try_acquire_owned().unwrap();
        assert!(
            same.clone().try_acquire_owned().is_err(),
            "taken while the picture is made"
        );
        drop(held);
        assert!(
            same.clone().try_acquire_owned().is_ok(),
            "free once it is done"
        );
    }

    /// A picture nobody is waiting for any more leaves no entry: the map holds the encoding's slot
    /// weakly, so it does not grow with every item and version the service has ever rendered.
    #[test]
    fn a_finished_flight_leaves_nothing_behind() {
        let (_tmp, lib) = library();
        let map = || lib.full_flight.lock().unwrap().len();
        let a = flight(&lib, "itm_a-1-jxl");
        let _same = flight(&lib, "itm_a-1-jxl");
        let _b = flight(&lib, "itm_b-2-jpg");
        assert_eq!(map(), 2);
        drop(a);
        drop(_same);
        drop(_b);
        let _next = flight(&lib, "itm_c-1-jpg");
        assert_eq!(map(), 1, "only the flight that is held survives");
    }

    /// The item's own rendering is what stands in for a picture that cannot be decoded, and it is
    /// found there without the decoder: the fallback is remembered as a failure.
    #[tokio::test]
    async fn a_standing_in_rendering_is_found_without_decoding() {
        let (_tmp, lib) = library();
        let dir = thumbs::dir_for(&lib.cfg, "itm_a");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("preview.jpg"), b"jpeg").unwrap();
        let r = stand_in(&lib, "itm_a")
            .await
            .expect("the item's rendering answers");
        assert_eq!(r.mime, "image/jpeg");
        assert!(!r.cached, "not this item's cached rendition");
        assert_eq!(r.cache, UNCACHED);
        assert!(stand_in(&lib, "itm_b").await.is_none());
        let key = encode_key("itm_a", 1, false);
        note_failure(&lib, &key);
        assert!(
            failed_recently(&lib, &key),
            "so the next request does not run ffmpeg again"
        );
    }

    /// Two whole pictures are encoded at a time, however many items ask for one.
    #[tokio::test]
    async fn two_encodes_at_a_time_whatever_asks() {
        let (_tmp, lib) = library();
        let first = lib.full_encodes.clone().acquire_owned().await.unwrap();
        let second = lib.full_encodes.clone().acquire_owned().await.unwrap();
        assert_eq!(
            lib.full_encodes.available_permits(),
            0,
            "the service's whole budget is out"
        );
        drop(first);
        assert!(lib.full_encodes.clone().try_acquire_owned().is_ok());
        drop(second);
    }

    /// A decode that failed is not tried again for ten minutes, and only for that question.
    #[test]
    fn a_failure_is_not_retried_at_once() {
        let (_tmp, lib) = library();
        let jxl = encode_key("itm_a", 3, true);
        assert_eq!(jxl, "full-itm_a-3-jxl");
        assert!(!failed_recently(&lib, &jxl));
        note_failure(&lib, &jxl);
        assert!(failed_recently(&lib, &jxl));
        assert!(
            !failed_recently(&lib, &encode_key("itm_a", 3, false)),
            "the JPEG of the same picture was never attempted"
        );
        assert!(
            !failed_recently(&lib, &encode_key("itm_a", 4, true)),
            "a new version is a new question"
        );
        assert!(!failed_recently(&lib, &encode_key("itm_b", 3, true)));
        let aged = encode_key("itm_c", 1, true);
        note_failure(&lib, &aged);
        if let Ok(mut set) = lib.failed_recently.lock() {
            set.insert(aged.clone(), Instant::now() - RETRY_AFTER);
        }
        assert!(
            !failed_recently(&lib, &aged),
            "after the wait the picture is attempted again"
        );
    }

    /// A rendering of the picture is not the whole of it: it goes out uncached, under its own
    /// validator, and only the two JPEGs the item has are candidates.
    #[test]
    fn a_rendering_is_served_as_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert!(fallback_source(dir).is_none(), "nothing here to serve");
        std::fs::write(dir.join("preview.jpg"), b"p").unwrap();
        assert_eq!(fallback_source(dir), Some(dir.join("preview.jpg")));
        std::fs::write(dir.join(thumbs::EDITED_FILE), b"e").unwrap();
        assert_eq!(
            fallback_source(dir),
            Some(dir.join(thumbs::EDITED_FILE)),
            "an edited photo is shown as its edit"
        );
        let r = fallback(dir.join("preview.jpg"));
        assert_eq!(r.mime, "image/jpeg");
        assert_eq!(r.etag_file, "full-fallback.jpg");
        assert_eq!(r.ext, "jpg");
        assert_eq!(r.cache, "private, no-cache");
        assert!(
            !r.cache.contains("immutable"),
            "no client is asked to keep a rendering for a year: {}",
            r.cache
        );
        assert_eq!(form(true, PathBuf::from("x")).cache, CACHED);
    }
}
