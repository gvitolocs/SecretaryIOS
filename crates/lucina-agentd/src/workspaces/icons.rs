//! Project icon discovery (TC-C036, widened by TC-C037A): a fast, safe, cached lookup of a real
//! project icon.
//!
//! A project's icon is one of a curated set of well-known relative paths (`CANDIDATES`, tried in
//! priority order), else the largest image of one fixed app-icon directory (`ICONSET_DIRS`), else an
//! ICO that embeds a PNG — never a recursive walk of the project tree. Every candidate must be a
//! regular image file *inside* the project root — size-capped to `MAX_ICON_BYTES`, symlink-contained
//! and magic-byte-sniffed — so an arbitrary, oversized or non-image file is never served. An ICO is
//! served as the PNG embedded inside it (`image/png`), never as its own container bytes, so every
//! client decodes it natively. A resolved lookup (icon present or absent) is cached per canonical
//! root for `ICON_CACHE_TTL`, so listing projects does not stat the same tree over and over.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The largest icon we serve: a file bigger than this is never read.
const MAX_ICON_BYTES: u64 = 2 * 1024 * 1024;

/// How long a resolved icon lookup stays in the in-memory cache.
const ICON_CACHE_TTL: Duration = Duration::from_secs(600);

/// Once the cache reaches this many roots the oldest are dropped, so memory stays bounded.
const CACHE_MAX_ENTRIES: usize = 512;

/// What a PNG starts with: the whole reason an ICO is servable.
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The six-byte ICO header, then one sixteen-byte entry per image it announces.
const ICO_HEADER_BYTES: usize = 6;
const ICO_ENTRY_BYTES: usize = 16;

/// An ICO container is parsed only while it announces at most this many images: a corrupt count is
/// refused, so reading a header and its directory stays O(1).
const ICO_MAX_ENTRIES: usize = 32;

/// How many direct entries one app-icon directory probe reads. The probe lists a fixed directory and
/// never recurses into it or any other.
const ICONSET_MAX_ENTRIES: usize = 32;

/// Well-known icon locations, in priority order. Only these exact relative paths are tried — never
/// a tree walk. The rule within a group is the same everywhere: the bigger and cleaner raster first,
/// the tiny favicon last, and every `.ico` after all the PNG, JPEG and WebP candidates (and after the
/// [`ICONSET_DIRS`] probe), because a container is only worth its embedded PNG.
const CANDIDATES: &[&str] = &[
    // Root: a dedicated icon or logo, then an apple-touch icon, then a favicon.
    "icon-512.png",
    "icon.png",
    "app-icon.png",
    "app_icon.png",
    "logo.png",
    "apple-touch-icon.png",
    "icon-192.png",
    "nezopt-smb-icon-64.png",
    "nezopt-smb-icon-preview.png",
    "favicon.png",
    // assets/, images/, resources/, icons/, store/ and docs/.
    "assets/icon.png",
    "assets/logo.png",
    "assets/app_icon.png",
    "assets/icon-512.png",
    "assets/pokoin-logo.png",
    "pokoin-brand/assets/logo/pokoin-logo-1024.png",
    "assets/images/icon.png",
    "assets/images/logo.png",
    "assets/logo/favicon/pokoin-favicon-180.png",
    "store/icon-512.png",
    "store/design/icon.png",
    "icons/icon-512.png",
    "images/icon.png",
    "resources/icon.png",
    "docs/logo.png",
    "assets/icon-192.png",
    "assets/apple-touch-icon.png",
    "assets/favicon.png",
    "icons/icon-256.png",
    "icons/icon-128.png",
    "assets/logo/favicon/pokoin-favicon-128.png",
    "pokoin-brand/assets/logo/pokoin-logo-128.png",
    "images/logo.png",
    "resources/logo.png",
    // Expo / react-native-router: a route icon is the app icon.
    "src/app/icon.png",
    "src/app/apple-icon.png",
    "app/icon.png",
    "app/apple-icon.png",
    // Web: a `public/` icon, then the other static layouts.
    "public/icon-512.png",
    "public/icon.png",
    "public/logo.png",
    "public/apple-touch-icon.png",
    "public/icon-192.png",
    "public/pokoin-mascot.png",
    "public/favicon.png",
    "public/home/logo.png",
    "public/favicon-48x48.png",
    "public/favicon-32x32.png",
    "app/assets/icon.png",
    "src/assets/icon.png",
    "src/assets/logo.png",
    "static/icon.png",
    "static/apple-touch-icon.png",
    "static/favicon.png",
    // A `web/` subproject, then a `ui/` one, then loose brand directories.
    "web/public/icon-512.png",
    "web/dist/icon-192.png",
    "web/public/icon-192.png",
    "web/public/apple-touch-icon.png",
    "web/static/pokoin-icon.png",
    "web/public/favicon.png",
    "web/apple-touch-icon.png",
    "ui/public/icon.png",
    "ui/public/logo.png",
    "ui/public/apple-touch-icon.png",
    "ui/src/app/apple-icon.png",
    "brand/favicon/apple-touch-icon.png",
    "home/apple-touch-icon.png",
    "brand/favicon/favicon-96x96.png",
    // Flutter: the web build's icon first, then the raw asset.
    "flutter/web/icons/Icon-512.png",
    "flutter/assets/pokoin-icon.png",
    "flutter/assets/pokoin-icon-opaque.png",
    "flutter/web/icons/Icon-192.png",
    // Desktop, extension and named subprojects.
    "packages/desktop/icons/icon.png",
    "packages/desktop/icons/dev/icon.png",
    "alvidaa/launcher/icon.png",
    "sdks/vscode/images/icon.png",
    "apps/browser/assets/blitz-logo.png",
    "crates/lucina-app-hello/src/logo.png",
    "service/web/static/pokoin-icon.png",
    "pokoin-mail-ui/public/pokoin-mascot.png",
    "pokoin-mail-ui/public/apple-touch-icon.png",
    "pokemon_card_vault/assets/pokoin-icon.png",
    "reference/flutter-kit/assets/pokoin-icon.png",
    // iOS and macOS asset catalogs: the files whose names are known exactly. The rest of a set is
    // found by the bounded [`ICONSET_DIRS`] probe, which runs after this list.
    "CardRails/Resources/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png",
    "ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-1024x1024@1x.png",
    "CardRails/Resources/Assets.xcassets/Logo.imageset/Logo.png",
    "ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-60x60@3x.png",
    "ios/Extensions/ShareShared/LucinaShareIcon.png",
    "AppIcon.iconset/icon_256x256@2x.png",
    "AppIcon.iconset/icon_256x256.png",
    "AppIcon.iconset/icon_128x128@2x.png",
    // Android launchers.
    "android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png",
    "app/src/main/res/mipmap-xxxhdpi/ic_launcher.png",
    "android/app/src/main/res/mipmap-xxhdpi/ic_launcher.png",
    "app/src/main/res/mipmap-xxhdpi/ic_launcher.png",
    // ICO fallbacks: served only for the PNG embedded in them, so they come last.
    "favicon.ico",
    "public/favicon.ico",
    "src/app/favicon.ico",
    "web/public/favicon.ico",
    "web/favicon.ico",
    "ui/src/app/favicon.ico",
    "static/favicon.ico",
    "services/lucina-desk-web/web/favicon.ico",
    "crates/lucina-desk-web/web/favicon.ico",
    "assets/brand/favicon.ico",
    "assets/logo/favicon/favicon.ico",
    "pokoin-brand/assets/logo/favicon.ico",
];

/// App-icon directories probed as a whole (one directory listing each, at most
/// [`ICONSET_MAX_ENTRIES`] entries, never recursed): a set is named the same in every project but its
/// files are not. Tried after [`CANDIDATES`] and before the `.ico` entries of that list, so a real
/// app icon beats a favicon container.
const ICONSET_DIRS: &[&str] = &[
    "AppIcon.iconset",
    "Assets.xcassets/AppIcon.appiconset",
    "Resources/Assets.xcassets/AppIcon.appiconset",
    "ios/App/Assets.xcassets/AppIcon.appiconset",
    "ios/Runner/Assets.xcassets/AppIcon.appiconset",
];

/// A resolved icon: the file to serve, the type to serve it as, and whether the image is a PNG
/// embedded *in* that file (an ICO container) rather than the file itself.
#[derive(Clone)]
struct Icon {
    path: PathBuf,
    mime: &'static str,
    embedded: bool,
}

/// `canonical_root -> (resolved_at, icon_or_none)`.
type Cache = HashMap<PathBuf, (Instant, Option<Icon>)>;

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The size of a file we may serve: regular, not empty, no larger than [`MAX_ICON_BYTES`]. The
/// metadata follows symlinks, so a link is measured by what it points at.
fn servable_size(path: &Path) -> Option<u64> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_ICON_BYTES {
        return None;
    }
    Some(meta.len())
}

/// A servable file, open for a bounded look.
fn open_bounded(path: &Path) -> Option<(std::fs::File, u64)> {
    let len = servable_size(path)?;
    Some((std::fs::File::open(path).ok()?, len))
}

/// The content type of `path` from its magic bytes, or `None` if it is not a PNG, JPEG or WebP
/// image. Only the first 12 bytes are read, so an SVG, a script or any other file is refused.
fn sniff(path: &Path) -> Option<&'static str> {
    let (mut file, _) = open_bounded(path)?;
    let mut buf = [0u8; 12];
    let n = file.read(&mut buf).ok()?;
    let head = &buf[..n];
    // PNG: \x89PNG\r\n\x1a\n
    if head.starts_with(PNG_MAGIC) {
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

/// The image entries of the ICO container whose first `head` bytes are given, for a file `total`
/// bytes long: `(offset, len)` of every entry whose declared range fits in the file. The container
/// header is checked, and an entry that lies past the end — or claims nothing — is dropped, so a
/// malformed ICO yields no candidate rather than an out-of-bounds read.
fn ico_entries(head: &[u8], total: usize) -> Vec<(usize, usize)> {
    // Two reserved zero bytes, then type 1 (icon) little-endian.
    if head.get(..ICO_HEADER_BYTES - 2) != Some(&[0, 0, 1, 0][..]) {
        return Vec::new();
    }
    let count = match head.get(4..ICO_HEADER_BYTES) {
        Some(b) => usize::from(u16::from_le_bytes([b[0], b[1]])),
        None => return Vec::new(),
    };
    if count == 0 || count > ICO_MAX_ENTRIES {
        return Vec::new();
    }
    let mut entries = Vec::new();
    for i in 0..count {
        let at = ICO_HEADER_BYTES + i * ICO_ENTRY_BYTES;
        // Bytes 8..12 of an entry are the image size, 12..16 its offset in the file.
        let Some(dir) = head.get(at + 8..at + 16) else {
            continue;
        };
        let Ok(len) = usize::try_from(u32::from_le_bytes([dir[0], dir[1], dir[2], dir[3]])) else {
            continue;
        };
        let Ok(offset) = usize::try_from(u32::from_le_bytes([dir[4], dir[5], dir[6], dir[7]]))
        else {
            continue;
        };
        let Some(end) = offset.checked_add(len) else {
            continue;
        };
        if len == 0 || end > total {
            continue;
        }
        entries.push((offset, len));
    }
    entries
}

/// The PNGs embedded in the ICO container `bytes`: the slice of every entry that points at PNG data.
fn embedded_pngs(bytes: &[u8]) -> Vec<&[u8]> {
    ico_entries(bytes, bytes.len())
        .into_iter()
        .filter_map(|(offset, len)| {
            let slice = bytes.get(offset..offset + len)?;
            slice.starts_with(PNG_MAGIC).then_some(slice)
        })
        .collect()
}

/// Whether the ICO container `path` embeds a PNG, by its header and directory alone: at most the
/// first few hundred bytes and one signature read per entry are taken, largest entry first, so the
/// usual all-PNG icon costs a single 8-byte read. An ICO holding only raw BMP, or one whose entries
/// lie outside the file, is refused: its bytes are never served as an image.
fn sniff_ico(path: &Path) -> Option<&'static str> {
    let (mut file, len) = open_bounded(path)?;
    let total = usize::try_from(len).ok()?;
    // Header plus directory, and no further into the file than it actually reaches.
    let dir = total
        .saturating_sub(ICO_HEADER_BYTES)
        .min(ICO_MAX_ENTRIES * ICO_ENTRY_BYTES);
    let mut head = vec![0u8; ICO_HEADER_BYTES + dir];
    file.read_exact(&mut head).ok()?;
    let mut entries = ico_entries(&head, total);
    // The largest image first: that is the one worth serving, and usually the only PNG.
    entries.sort_by_key(|(_, len)| std::cmp::Reverse(*len));
    let mut magic = [0u8; 8];
    for (offset, _) in entries {
        if file.seek(SeekFrom::Start(offset as u64)).is_err() {
            continue;
        }
        let Ok(n) = file.read(&mut magic) else {
            continue;
        };
        if magic[..n].starts_with(PNG_MAGIC) {
            return Some("image/png");
        }
    }
    None
}

/// A file that may be served out of the project root: its canonical path and size, after the
/// [`MAX_ICON_BYTES`] cap. A symlink resolving outside `canon_root` is refused.
fn contained_file(path: &Path, canon_root: &Path) -> Option<(PathBuf, u64)> {
    let len = servable_size(path)?;
    let canon = std::fs::canonicalize(path).ok()?;
    if !canon.starts_with(canon_root) {
        return None;
    }
    Some((canon, len))
}

/// A servable raster image inside the project root: canonical path, content type and size.
fn contained_image(path: &Path, canon_root: &Path) -> Option<(PathBuf, &'static str, u64)> {
    let (canon, len) = contained_file(path, canon_root)?;
    let mime = sniff(&canon)?;
    Some((canon, mime, len))
}

/// The first curated PNG, JPEG or WebP candidate under `canon_root`.
fn scan_raster(canon_root: &Path) -> Option<Icon> {
    for rel in CANDIDATES {
        if rel.ends_with(".ico") {
            continue;
        }
        // A candidate that is simply absent is skipped, never fatal to the whole scan.
        if let Some((path, mime, _)) = contained_image(&canon_root.join(rel), canon_root) {
            return Some(Icon {
                path,
                mime,
                embedded: false,
            });
        }
    }
    None
}

/// The largest raster image in any fixed app-icon directory under `canon_root`: one listing per
/// directory, at most [`ICONSET_MAX_ENTRIES`] entries, and no recursion past them. A set whose names
/// are not the curated ones is still found, and its biggest image is the one worth showing.
fn scan_iconsets(canon_root: &Path) -> Option<Icon> {
    let mut best: Option<(u64, Icon)> = None;
    for rel in ICONSET_DIRS {
        let dir = canon_root.join(rel);
        // A set that is not there, or that is a symlink out of the project, is skipped.
        let Ok(canon_dir) = std::fs::canonicalize(&dir) else {
            continue;
        };
        if !canon_dir.starts_with(canon_root) || !canon_dir.is_dir() {
            continue;
        }
        let Ok(read) = std::fs::read_dir(&canon_dir) else {
            continue;
        };
        for entry in read.take(ICONSET_MAX_ENTRIES) {
            let Ok(entry) = entry else { continue };
            let Some((path, mime, len)) = contained_image(&entry.path(), canon_root) else {
                continue;
            };
            let bigger = match &best {
                Some((best_len, _)) => len > *best_len,
                None => true,
            };
            if bigger {
                best = Some((
                    len,
                    Icon {
                        path,
                        mime,
                        embedded: false,
                    },
                ));
            }
        }
    }
    best.map(|(_, icon)| icon)
}

/// The first curated ICO candidate under `canon_root` that embeds a PNG, recorded as that embedded
/// PNG so it is served as `image/png`.
fn scan_ico(canon_root: &Path) -> Option<Icon> {
    for rel in CANDIDATES {
        if !rel.ends_with(".ico") {
            continue;
        }
        let candidate = canon_root.join(rel);
        let Some((canon, _)) = contained_file(&candidate, canon_root) else {
            continue;
        };
        if let Some(mime) = sniff_ico(&canon) {
            return Some(Icon {
                path: canon,
                mime,
                embedded: true,
            });
        }
    }
    None
}

/// The project's icon: the first curated candidate, else the largest image of a fixed app-icon
/// directory, else an ICO that embeds a PNG. Every step stats a fixed list of paths under `root`, so
/// the work is bounded and never a tree walk, and a symlink that resolves outside the root is never
/// served.
fn scan(root: &Path) -> Option<Icon> {
    let canon_root = std::fs::canonicalize(root).ok()?;
    scan_raster(&canon_root)
        .or_else(|| scan_iconsets(&canon_root))
        .or_else(|| scan_ico(&canon_root))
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
/// servable icon. The file is re-checked against `MAX_ICON_BYTES` before it is read, and an ICO is
/// read as the PNG embedded in it, never as its container.
pub fn read_icon(root: &Path) -> Option<(&'static str, Vec<u8>)> {
    let icon = resolve(root)?;
    let (file, len) = open_bounded(&icon.path)?;
    let mut bytes = Vec::with_capacity(len as usize);
    // `take` bounds the read even if the file grew after the check above.
    file.take(MAX_ICON_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_ICON_BYTES {
        return None;
    }
    if icon.embedded {
        let png = embedded_pngs(&bytes)
            .into_iter()
            .max_by_key(|png| png.len())?;
        return Some(("image/png", png.to_vec()));
    }
    Some((icon.mime, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal PNG: the 8-byte signature followed by `pad` zero bytes.
    fn png(pad: usize) -> Vec<u8> {
        let mut v = PNG_MAGIC.to_vec();
        v.resize(8 + pad, 0);
        v
    }

    /// A minimal JPEG: the SOI marker followed by `pad` zero bytes.
    fn jpeg(pad: usize) -> Vec<u8> {
        let mut v = vec![0xff, 0xd8, 0xff];
        v.resize(3 + pad, 0);
        v
    }

    /// A minimal WebP: `RIFF` <size> `WEBP` followed by `pad` zero bytes.
    fn webp(pad: usize) -> Vec<u8> {
        let mut v = b"RIFF\0\0\0\0WEBP".to_vec();
        v.resize(12 + pad, 0);
        v
    }

    /// An ICO container announcing `images` as its directory: header, one 16-byte entry each, then
    /// the image data, so the offsets are the ones the entries claim.
    fn ico(images: &[&[u8]]) -> Vec<u8> {
        let mut v = vec![0u8, 0, 1, 0];
        v.extend_from_slice(&(images.len() as u16).to_le_bytes());
        let mut offset = ICO_HEADER_BYTES + ICO_ENTRY_BYTES * images.len();
        for image in images {
            v.extend_from_slice(&[0u8; 8]);
            v.extend_from_slice(&(image.len() as u32).to_le_bytes());
            v.extend_from_slice(&(offset as u32).to_le_bytes());
            offset += image.len();
        }
        for image in images {
            v.extend_from_slice(image);
        }
        v
    }

    /// A classic BMP-only icon image: a BITMAPINFOHEADER, no PNG signature.
    fn bmp() -> Vec<u8> {
        let mut v = 40u32.to_le_bytes().to_vec();
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&32u32.to_le_bytes());
        v.resize(48, 0);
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
    fn finds_a_jpeg_and_a_webp() {
        // The magic bytes decide, never the file name: `icon.png` holding a JPEG is an icon, as
        // `sniff` refuses nothing real and accepts nothing fake.
        let d = tempfile::tempdir().unwrap();
        let shot = jpeg(8);
        std::fs::write(d.path().join("icon.png"), &shot).unwrap();
        let (mime, got) = read_icon(d.path()).expect("a jpeg behind a png name");
        assert_eq!(mime, "image/jpeg");
        assert_eq!(got, shot);

        let e = tempfile::tempdir().unwrap();
        std::fs::create_dir(e.path().join("assets")).unwrap();
        let flat = webp(8);
        std::fs::write(e.path().join("assets/logo.png"), &flat).unwrap();
        let (mime, got) = read_icon(e.path()).expect("a webp behind a png name");
        assert_eq!(mime, "image/webp");
        assert_eq!(got, flat);
    }

    #[test]
    fn prefers_the_larger_raster_candidate() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("favicon.png"), png(4)).unwrap();
        std::fs::write(d.path().join("icon-512.png"), png(40)).unwrap();
        let (_, got) = read_icon(d.path()).expect("an icon");
        assert_eq!(
            got,
            png(40),
            "a 512px icon is a better project icon than a favicon"
        );
    }

    #[test]
    fn serves_the_png_embedded_in_an_ico() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("public")).unwrap();
        let small = png(8);
        let big = png(24);
        // The directory is written smallest first: the answer must still be the largest PNG.
        std::fs::write(d.path().join("public/favicon.ico"), ico(&[&small, &big])).unwrap();
        assert!(
            has_icon(d.path()),
            "an ico that embeds a png is a servable icon"
        );
        let (mime, got) = read_icon(d.path()).expect("read the embedded png");
        assert_eq!(
            mime, "image/png",
            "the container is served as the png inside it"
        );
        assert_eq!(got, big, "the largest embedded png, verbatim");
    }

    #[test]
    fn refuses_an_ico_that_embeds_no_png() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("favicon.ico"), ico(&[&bmp()])).unwrap();
        assert!(
            !has_icon(d.path()),
            "a bmp-only ico would be served as non-png bytes, so it is refused"
        );
        assert!(read_icon(d.path()).is_none());
    }

    #[test]
    fn refuses_a_malformed_ico() {
        // One entry that claims 1 KiB a megabyte into a 22-byte file.
        let d = tempfile::tempdir().unwrap();
        let mut past_end = vec![0u8, 0, 1, 0, 1, 0];
        past_end.extend_from_slice(&[0u8; 8]);
        past_end.extend_from_slice(&1024u32.to_le_bytes());
        past_end.extend_from_slice(&1_000_000u32.to_le_bytes());
        std::fs::write(d.path().join("favicon.ico"), &past_end).unwrap();
        assert!(!has_icon(d.path()), "an out-of-bounds entry is not an icon");

        // A header that is not an ICO at all, and one that announces no image.
        let e = tempfile::tempdir().unwrap();
        std::fs::write(e.path().join("favicon.ico"), [0u8; 16]).unwrap();
        assert!(!has_icon(e.path()), "zeros are not an ico");
        let f = tempfile::tempdir().unwrap();
        std::fs::write(f.path().join("favicon.ico"), ico(&[])).unwrap();
        assert!(!has_icon(f.path()), "an empty directory is not an ico");
    }

    #[test]
    fn probes_an_appiconset_for_its_largest_png() {
        let d = tempfile::tempdir().unwrap();
        let set = d.path().join("ios/App/Assets.xcassets/AppIcon.appiconset");
        std::fs::create_dir_all(&set).unwrap();
        std::fs::write(set.join("Contents.json"), b"{}").unwrap();
        std::fs::write(set.join("icon_128x128.png"), png(8)).unwrap();
        let best = png(64);
        std::fs::write(set.join("icon_512x512@2x.png"), &best).unwrap();
        // A link out of the root, larger than anything in the set: never served.
        let outside = tempfile::tempdir().unwrap();
        let leak = outside.path().join("icon_1024x1024.png");
        std::fs::write(&leak, png(4096)).unwrap();
        std::os::unix::fs::symlink(&leak, set.join("icon_1024x1024.png")).unwrap();

        let (mime, got) = read_icon(d.path()).expect("the app icon set is an icon");
        assert_eq!(mime, "image/png");
        assert_eq!(
            got, best,
            "the largest image contained in the set is served"
        );
    }

    #[test]
    fn an_appiconset_beats_an_ico_favicon() {
        let d = tempfile::tempdir().unwrap();
        let set = d.path().join("AppIcon.iconset");
        std::fs::create_dir_all(&set).unwrap();
        let raster = png(32);
        std::fs::write(set.join("icon_256x256.png"), &raster).unwrap();
        let embedded = png(4);
        std::fs::write(d.path().join("favicon.ico"), ico(&[&embedded])).unwrap();
        let (mime, got) = read_icon(d.path()).expect("a raster icon beats the container");
        assert_eq!(mime, "image/png");
        assert_eq!(
            got, raster,
            "the bounded directory probe runs before the ico fallback"
        );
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
        std::fs::create_dir(root.path().join("AppIcon.iconset")).unwrap();
        std::os::unix::fs::symlink(&target, root.path().join("assets/icon.png")).unwrap();
        std::os::unix::fs::symlink(
            &target,
            root.path().join("AppIcon.iconset/icon_256x256.png"),
        )
        .unwrap();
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

    #[test]
    fn evict_drops_the_oldest_roots_at_the_cap() {
        let mut map: Cache = HashMap::new();
        let start = Instant::now();
        // A full cache plus one more root, each one millisecond newer than the last.
        for i in 0..=CACHE_MAX_ENTRIES {
            map.insert(
                PathBuf::from(format!("root-{i:04}")),
                (start + Duration::from_millis(i as u64), None),
            );
        }
        assert!(
            map.len() >= CACHE_MAX_ENTRIES,
            "evict is called once the cache reaches its cap"
        );
        evict(&mut map);
        assert_eq!(map.len(), CACHE_MAX_ENTRIES / 2, "half the cache is kept");
        assert!(
            !map.contains_key(&PathBuf::from("root-0000")),
            "the oldest root is dropped"
        );
        assert!(
            map.contains_key(&PathBuf::from(format!("root-{CACHE_MAX_ENTRIES:04}"))),
            "the newest root survives"
        );
    }
}
