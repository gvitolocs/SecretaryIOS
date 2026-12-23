//! Project icon discovery (TC-C036): a fast, safe, cached lookup of a real project icon.
//!
//! A project's icon is one of a curated set of well-known relative paths (`CANDIDATES`, tried in
//! priority order), never a recursive walk of the project tree. Every candidate must be a regular
//! image file *inside* the project root — size-capped to `MAX_ICON_BYTES`, symlink-contained and
//! magic-byte-sniffed — so an arbitrary, oversized or non-image file is never served. A resolved
//! lookup (icon present or absent) is cached per canonical root for `ICON_CACHE_TTL`, so listing
//! projects does not stat the same tree over and over.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The largest icon we serve: a file bigger than this is never read.
const MAX_ICON_BYTES: u64 = 2 * 1024 * 1024;

/// How long a resolved icon lookup stays in the in-memory cache.
const ICON_CACHE_TTL: Duration = Duration::from_secs(600);

/// Once the cache reaches this many roots the oldest are dropped, so memory stays bounded.
const CACHE_MAX_ENTRIES: usize = 512;

/// Well-known icon locations, in priority order. Only these exact relative paths are tried — never
/// a tree walk.
const CANDIDATES: &[&str] = &[
    "icon.png",
    "logo.png",
    "app-icon.png",
    "app_icon.png",
    "apple-touch-icon.png",
    "icon-192.png",
    "icon-512.png",
    "favicon.png",
    "assets/icon.png",
    "assets/logo.png",
    "assets/app_icon.png",
    "assets/images/icon.png",
    "assets/images/logo.png",
    "public/icon-192.png",
    "public/apple-touch-icon.png",
    "public/icon.png",
    "public/logo.png",
    "public/favicon.png",
    "public/icon-512.png",
    "web/public/icon-192.png",
    "web/public/apple-touch-icon.png",
    "web/public/favicon.png",
    "web/public/icon-512.png",
    "web/dist/icon-192.png",
    "packages/desktop/icons/icon.png",
    "packages/desktop/icons/dev/icon.png",
    "service/web/static/pokoin-icon.png",
    "app/assets/icon.png",
    "src/assets/icon.png",
    "src/assets/logo.png",
    "static/icon.png",
    "static/favicon.png",
    "resources/icon.png",
    "android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png",
    "android/app/src/main/res/mipmap-xxhdpi/ic_launcher.png",
    "app/src/main/res/mipmap-xxxhdpi/ic_launcher.png",
    "app/src/main/res/mipmap-xxhdpi/ic_launcher.png",
    "ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-60x60@3x.png",
    "ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-1024x1024@1x.png",
    "ios/Extensions/ShareShared/LucinaShareIcon.png",
];

/// A resolved icon: the file to serve and its content type.
type Icon = (PathBuf, &'static str);

/// `canonical_root -> (resolved_at, icon_or_none)`.
type Cache = HashMap<PathBuf, (Instant, Option<Icon>)>;

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The content type of `path` from its magic bytes, or `None` if it is not a PNG, JPEG or WebP
/// image. Only the first 12 bytes are read, so an SVG, a script or any other file is refused.
fn sniff(path: &Path) -> Option<&'static str> {
    let mut buf = [0u8; 12];
    let n = std::fs::File::open(path).ok()?.read(&mut buf).ok()?;
    let head = &buf[..n];
    // PNG: \x89PNG\r\n\x1a\n
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    // JPEG: \xff\xd8\xff
    if head.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    // WebP: "RIFF" <size:4> "WEBP"
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(&b"WEBP"[..]) {
        return Some("image/webp");
    }
    None
}

/// The first curated candidate under `root` that is a regular, size-capped image file contained in
/// the project root: its canonical path and content type. A symlink that resolves outside the root
/// is never served.
fn scan(root: &Path) -> Option<Icon> {
    let canon_root = std::fs::canonicalize(root).ok()?;
    for rel in CANDIDATES {
        let candidate = canon_root.join(rel);
        // A regular file of a servable size (metadata follows symlinks); a candidate that is
        // simply absent is skipped, never fatal to the whole scan.
        let Ok(meta) = std::fs::metadata(&candidate) else {
            continue;
        };
        let len = meta.len();
        if !meta.is_file() || len == 0 || len > MAX_ICON_BYTES {
            continue;
        }
        // Contained in the project root: a symlink pointing out is refused.
        let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !canon_file.starts_with(&canon_root) {
            continue;
        }
        // A real image, by magic bytes.
        if let Some(mime) = sniff(&canon_file) {
            return Some((canon_file, mime));
        }
    }
    None
}

/// Drop the oldest cached roots when the cache reaches its cap, keeping half of them.
fn evict(map: &mut Cache) {
    let mut aged: Vec<(Instant, PathBuf)> = map
        .iter()
        .map(|(root, (at, _))| (*at, root.clone()))
        .collect();
    aged.sort_by_key(|(at, _)| *at);
    let drop = aged.len().saturating_sub(CACHE_MAX_ENTRIES / 2);
    for (_, root) in aged.iter().take(drop) {
        map.remove(root);
    }
}

/// The cached icon for `root`, re-scanning once an entry is older than [`ICON_CACHE_TTL`].
fn resolve(root: &Path) -> Option<Icon> {
    let canon_root = std::fs::canonicalize(root).ok()?;
    let now = Instant::now();
    {
        let map = cache().lock().ok()?;
        if let Some((at, icon)) = map.get(&canon_root) {
            if now.duration_since(*at) < ICON_CACHE_TTL {
                return icon.clone();
            }
        }
    }
    let icon = scan(&canon_root);
    let mut map = cache().lock().ok()?;
    if map.len() >= CACHE_MAX_ENTRIES {
        evict(&mut map);
    }
    map.insert(canon_root, (now, icon.clone()));
    icon
}

/// Whether `root` has a servable project icon, without reading it.
pub fn has_icon(root: &Path) -> bool {
    resolve(root).is_some()
}

/// Read the project icon for `root`: its content type and bytes, or `None` when the project has no
/// servable icon. The file is re-checked against `MAX_ICON_BYTES` before it is read.
pub fn read_icon(root: &Path) -> Option<(&'static str, Vec<u8>)> {
    let (path, mime) = resolve(root)?;
    let len = std::fs::metadata(&path).ok()?.len();
    if len == 0 || len > MAX_ICON_BYTES {
        return None;
    }
    Some((mime, std::fs::read(&path).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal PNG: the 8-byte signature followed by `pad` zero bytes.
    fn png(pad: usize) -> Vec<u8> {
        let mut v = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        v.resize(8 + pad, 0);
        v
    }

    #[test]
    fn finds_a_valid_png() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("assets")).unwrap();
        let bytes = png(8);
        std::fs::write(d.path().join("assets/icon.png"), &bytes).unwrap();
        assert!(has_icon(d.path()), "a real png under assets/ is an icon");
        let (mime, got) = read_icon(d.path()).expect("read the icon");
        assert_eq!(mime, "image/png");
        assert_eq!(got, bytes, "the icon bytes are served verbatim");
    }

    #[test]
    fn refuses_non_image_bytes() {
        let d = tempfile::tempdir().unwrap();
        // Non-image bytes (an SVG-ish script) masquerading as icon.png.
        std::fs::write(d.path().join("icon.png"), b"<svg onload=alert(1)>").unwrap();
        assert!(!has_icon(d.path()), "a non-image file is not an icon");
        assert!(read_icon(d.path()).is_none());
    }

    #[test]
    fn refuses_a_symlink_out_of_the_root() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("secret.png");
        std::fs::write(&target, png(8)).unwrap();
        std::fs::create_dir(root.path().join("assets")).unwrap();
        std::os::unix::fs::symlink(&target, root.path().join("assets/icon.png")).unwrap();
        assert!(
            !has_icon(root.path()),
            "a symlink resolving outside the root is never served"
        );
        assert!(read_icon(root.path()).is_none());
    }

    #[test]
    fn refuses_an_oversized_file() {
        let d = tempfile::tempdir().unwrap();
        let mut big = png(0);
        big.resize(MAX_ICON_BYTES as usize + 1, 0);
        std::fs::write(d.path().join("icon.png"), &big).unwrap();
        assert!(!has_icon(d.path()), "a file over the cap is not an icon");
        assert!(read_icon(d.path()).is_none());
    }
}
