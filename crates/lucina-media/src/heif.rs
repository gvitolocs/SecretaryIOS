//! HEIC/HEIF photos that arrive without the phone's JPEG rendering (the background upload
//! extension sends the original only). nezopt's libheif has no HEVC plugin, and ffmpeg 8 decodes an
//! iPhone HEIC's tiles but does not join them, so the tiles are decoded one by one here and
//! stitched into `preview.jpg`, the same file the app's own uploads bring along.
//!
//! [`render_full`] is the one decode path: the whole picture, uncapped and oriented. `preview.jpg`
//! is it scaled to [`RENDER_PX`], and the `full` rendition (`full.rs`) is it as it is.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use image::{DynamicImage, RgbImage};
use serde_json::Value;

use crate::config::Config;

/// Long side of the rendering; the largest rendition made from it is 1600 px.
pub const RENDER_PX: u32 = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tile {
    pub stream: usize,
    pub x: u32,
    pub y: u32,
}

/// The picture of a HEIF tile grid: its size and where each tile stream goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grid {
    pub width: u32,
    pub height: u32,
    pub tiles: Vec<Tile>,
}

/// The first "Tile Grid" stream group of `ffprobe -of json -show_stream_groups`.
pub fn grid_from_probe(probe: &Value) -> Option<Grid> {
    let group = probe
        .get("stream_groups")?
        .as_array()?
        .iter()
        .find(|g| g.get("type").and_then(Value::as_str) == Some("Tile Grid"))?;
    let comp = group.get("components")?.as_array()?.first()?;
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
    let width = u32::try_from(num(comp, "width")?).ok()?;
    let height = u32::try_from(num(comp, "height")?).ok()?;
    let tiles: Vec<Tile> = comp
        .get("subcomponents")?
        .as_array()?
        .iter()
        .map(|t| {
            Some(Tile {
                stream: usize::try_from(num(t, "stream_index")?).ok()?,
                x: u32::try_from(num(t, "tile_horizontal_offset")?).ok()?,
                y: u32::try_from(num(t, "tile_vertical_offset")?).ok()?,
            })
        })
        .collect::<Option<_>>()?;
    (width > 0 && height > 0 && !tiles.is_empty()).then_some(Grid {
        width,
        height,
        tiles,
    })
}

/// An ISO-BMFF file whose brands say a HEIF still image (the name is not trusted): an HEVC-family
/// major brand, or the generic `mif1`/`msf1` with no AVIF among its compatible brands. AVIF shares
/// the container and is not a HEIC: every viewer reads it, so it needs no rendition here ([`is_avif`]).
pub fn is_heif(path: &Path) -> bool {
    with_brands(path, |major, compat| {
        if matches!(
            major,
            b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx"
        ) {
            return true;
        }
        matches!(major, b"mif1" | b"msf1") && !compat.iter().any(|b| avif_brand(b))
    })
}

/// An AVIF file: `ffmpeg` renders it as it renders a HEIC, but no client needs a rendition of it.
pub fn is_avif(path: &Path) -> bool {
    with_brands(path, |major, compat| {
        matches!(major, b"avif" | b"avis") || compat.iter().any(|b| avif_brand(b))
    })
}

fn avif_brand(brand: &[u8]) -> bool {
    brand == b"avif" || brand == b"avis"
}

/// The `ftyp` box's major brand and its compatible brands, four bytes each: the box is small and at
/// the file's start, so the first 64 bytes hold it. `false` for anything else, including a file that
/// cannot be read.
fn with_brands(path: &Path, f: impl FnOnce(&[u8], &[&[u8]]) -> bool) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 64];
    let Ok(n) = file.read(&mut head) else {
        return false;
    };
    if n < 12 || &head[4..8] != b"ftyp" {
        return false;
    }
    // The declared box length says where the brands stop; a file cut short of it is read as it is.
    let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let end = n.clamp(12, size.max(12));
    let compat: Vec<&[u8]> = head[12..end]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| &b[..])
        .collect();
    f(&head[8..12], &compat)
}

/// Where a HEIF's tiles are decoded: beside the renditions they make. The service runs without a
/// `TMPDIR` and nezopt's `/tmp` is RAM, so never `std::env::temp_dir()`.
pub fn tiles_dir(cfg: &Config) -> PathBuf {
    cfg.data_dir.join("heif-tiles")
}

/// The whole picture of a HEIF file, at its own resolution and EXIF orientation: the path every
/// rendering takes, so a HEIC is decoded once and the same way wherever it is shown.
/// Blocking: runs ffprobe and ffmpeg.
pub fn render_full(cfg: &Config, src: &Path) -> anyhow::Result<DynamicImage> {
    let work = tiles_dir(cfg).join(format!("{}", uuid::Uuid::new_v4().simple()));
    render_tiles(cfg, src, &work)
}

/// Tile folders older than an hour are the work of a run that died before its cleanup: nothing of
/// theirs is wanted now. How many went.
pub fn prune_leftover_tiles(cfg: &Config) -> usize {
    prune_tiles_older(&tiles_dir(cfg), std::time::Duration::from_secs(3600))
}

fn prune_tiles_older(dir: &Path, older: std::time::Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut gone = 0;
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|when| now.duration_since(when).is_ok_and(|age| age > older))
            .unwrap_or(false);
        // A folder being decoded right now is young, and one that cannot be read stays: no guessing.
        if stale && std::fs::remove_dir_all(entry.path()).is_ok() {
            gone += 1;
        }
    }
    gone
}

/// [`render_full`] with the tiles decoded into `work`, which is made and removed here.
fn render_tiles(cfg: &Config, src: &Path, work: &Path) -> anyhow::Result<DynamicImage> {
    let probe = stream_groups(cfg, src)?;
    std::fs::create_dir_all(work)?;
    let res = render_in(cfg, src, work, grid_from_probe(&probe));
    let _ = std::fs::remove_dir_all(work);
    let mut img = res?;
    if let Some(o) =
        exif_orientation(src).and_then(|o| image::metadata::Orientation::from_exif(o as u8))
    {
        img.apply_orientation(o);
    }
    Ok(img)
}

fn stream_groups(cfg: &Config, src: &Path) -> anyhow::Result<Value> {
    let out = Command::new(&cfg.ffprobe)
        .args([
            "-threads",
            "1",
            "-v",
            "error",
            "-of",
            "json",
            "-show_stream_groups",
        ])
        .arg(src)
        .stdin(Stdio::null())
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "ffprobe failed: {}",
        stderr_tail(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// The last 2 KiB of a tool's stderr, where its reason is. `-v error` keeps it short, but a tool that
/// cannot even start says its whole complaint here, and a message of `Result::unwrap` is the only
/// trace of it: the bytes are bounded so a talkative failure cannot fill a log.
fn stderr_tail(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let mut start = text.len().saturating_sub(2048);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let tail = text[start..].trim();
    if tail.is_empty() {
        "<no stderr>".to_string()
    } else {
        tail.to_string()
    }
}

/// Write a JPEG rendering of `src` (oriented, at most [`RENDER_PX`] long) to `dst`.
/// Blocking: runs ffprobe and ffmpeg.
pub fn render_preview(cfg: &Config, src: &Path, dst: &Path) -> anyhow::Result<()> {
    // Its tiles beside the file they make, as they always were for this rendering.
    let work = dst.with_extension(format!("tiles-{}", uuid::Uuid::new_v4().simple()));
    let mut img = render_tiles(cfg, src, &work)?;
    if img.width().max(img.height()) > RENDER_PX {
        img = img.resize(RENDER_PX, RENDER_PX, image::imageops::FilterType::Triangle);
    }
    let tmp = dst.with_extension("part.jpg");
    let mut buf = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90)
        .encode_image(&img.to_rgb8())?;
    drop(buf);
    std::fs::rename(&tmp, dst)?;
    Ok(())
}

fn render_in(
    cfg: &Config,
    src: &Path,
    work: &Path,
    grid: Option<Grid>,
) -> anyhow::Result<DynamicImage> {
    let tile_path = |i: usize| -> PathBuf { work.join(format!("{i}.png")) };
    let streams: Vec<String> = match &grid {
        Some(g) => g.tiles.iter().map(|t| format!("0:{}", t.stream)).collect(),
        None => vec!["0:v:0".to_string()],
    };
    for (i, stream) in streams.iter().enumerate() {
        decode_tile(cfg, src, &tile_path(i), stream)?;
    }
    let Some(g) = grid else {
        return Ok(image::open(tile_path(0))?);
    };
    let mut canvas = RgbImage::new(g.width, g.height);
    for (i, t) in g.tiles.iter().enumerate() {
        let tile = image::open(tile_path(i))?.to_rgb8();
        // Edge tiles reach past the picture (5760 coded for 5712 shown): `replace` clips them.
        image::imageops::replace(&mut canvas, &tile, i64::from(t.x), i64::from(t.y));
    }
    Ok(DynamicImage::ImageRgb8(canvas))
}

/// One tile of a grid, as its own ffmpeg. Every output of a call brings its own filter graph and a
/// graph takes a thread per CPU, so the six tiles of the test grid peak at 81 tasks in one call and
/// 16 one at a time — and a decode that wants more than a `TasksMax=` scope leaves is no picture at
/// all. The tiles are the same bytes either way; what it costs is a process start per tile.
fn decode_tile(cfg: &Config, src: &Path, dst: &Path, stream: &str) -> anyhow::Result<()> {
    let mut cmd = Command::new(&cfg.ffmpeg);
    // One thread for the decoder and one for the conversion, both on the input: given their head
    // ffmpeg and swscale take one per CPU, which a 512 px tile has no use for.
    cmd.args([
        "-nostdin",
        "-threads",
        "1",
        "-filter_threads",
        "1",
        "-v",
        "error",
        "-y",
        "-i",
    ])
    .arg(src)
    .args([
        "-map",
        stream,
        "-frames:v",
        "1",
        "-update",
        "1",
        "-pix_fmt",
        "rgb24",
    ])
    .arg(dst);
    let out = cmd.stdin(Stdio::null()).output()?;
    anyhow::ensure!(
        out.status.success(),
        "ffmpeg could not decode the HEIF: {}",
        stderr_tail(&out.stderr)
    );
    Ok(())
}

/// The EXIF orientation (1 to 8) the camera stored: the tiles are the sensor's layout.
fn exif_orientation(path: &Path) -> Option<u16> {
    let exif = nom_exif::read_exif(path).ok()?;
    exif.get(nom_exif::ExifTag::Orientation)?.as_u16()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_an_iphone_tile_grid() {
        // `ffprobe -show_stream_groups` of a 12 MP iPhone 16e HEIC, trimmed to two tiles.
        let probe = json!({"stream_groups": [{
            "index": 0, "type": "Tile Grid", "nb_streams": 2,
            "components": [{
                "nb_tiles": 2, "coded_width": 5760, "coded_height": 4480,
                "width": 5712, "height": 4284,
                "subcomponents": [
                    {"stream_index": 0, "tile_horizontal_offset": 0, "tile_vertical_offset": 0},
                    {"stream_index": 1, "tile_horizontal_offset": 640, "tile_vertical_offset": 0}
                ]
            }]
        }]});
        assert_eq!(
            grid_from_probe(&probe),
            Some(Grid {
                width: 5712,
                height: 4284,
                tiles: vec![
                    Tile {
                        stream: 0,
                        x: 0,
                        y: 0
                    },
                    Tile {
                        stream: 1,
                        x: 640,
                        y: 0
                    }
                ],
            })
        );
    }

    #[test]
    fn no_grid_means_a_single_image() {
        assert_eq!(grid_from_probe(&json!({"stream_groups": []})), None);
        assert_eq!(grid_from_probe(&json!({})), None);
        let other = json!({"stream_groups": [{"type": "Tile Grid", "components": [{"width": 0, "height": 10, "subcomponents": []}]}]});
        assert_eq!(grid_from_probe(&other), None);
    }

    /// The grid fixture of the integration tests, decoded here so the tile stitching is covered too.
    #[test]
    fn render_full_is_the_whole_picture_and_preview_the_same_one_capped() {
        let src =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/heic/synth-grid.heic");
        let tmp = tempfile::tempdir().unwrap();
        let cfg = Config::for_dirs(tmp.path().join("data"), tmp.path().join("store"));
        let img = render_full(&cfg, &src).unwrap();
        assert_eq!((img.width(), img.height()), (1280, 960));
        // The testsrc2 pattern: colour bars, so a black or flat frame fails here.
        let (w, h) = (img.width(), img.height());
        let left = mean_of(&img, 0, h / 2, w / 3, 40);
        let right = mean_of(&img, 2 * w / 3, h / 2, w / 3, 40);
        assert!(
            left.iter()
                .zip(&right)
                .any(|(a, b)| (*a as i32 - *b as i32).abs() > 20),
            "the left and the right third are the same colour: {left:?} {right:?}"
        );
        let dst = tmp.path().join("preview.jpg");
        render_preview(&cfg, &src, &dst).unwrap();
        assert_eq!(image::image_dimensions(&dst).unwrap(), (1280, 960));
    }

    fn mean_of(img: &DynamicImage, x: u32, y: u32, w: u32, h: u32) -> [u32; 3] {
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

    /// `LUCINA_HEIF_SAMPLE=<an iPhone .heic> cargo test -p lucina-media heif -- --ignored`
    #[test]
    #[ignore]
    fn renders_a_real_iphone_heic() {
        let src = PathBuf::from(std::env::var("LUCINA_HEIF_SAMPLE").expect("LUCINA_HEIF_SAMPLE"));
        let tmp = tempfile::tempdir().unwrap();
        let cfg = Config::for_dirs(tmp.path().join("data"), tmp.path().join("store"));
        let dst = tmp.path().join("preview.jpg");
        render_preview(&cfg, &src, &dst).unwrap();
        let img = image::open(&dst).unwrap();
        eprintln!("rendered {}x{}", img.width(), img.height());
        assert_eq!(img.width().max(img.height()), RENDER_PX);
        if let Ok(out) = std::env::var("LUCINA_HEIF_OUT") {
            std::fs::copy(&dst, out).unwrap();
        }
    }

    #[test]
    fn heif_is_told_by_its_brand() {
        let tmp = tempfile::tempdir().unwrap();
        let heic = tmp.path().join("a.bin");
        std::fs::write(&heic, b"\0\0\0\x18ftypheic\0\0\0\0").unwrap();
        assert!(is_heif(&heic));
        let mp4 = tmp.path().join("b.heic");
        std::fs::write(&mp4, b"\0\0\0\x18ftypisom\0\0\0\0").unwrap();
        assert!(!is_heif(&mp4));
        assert!(!is_heif(&tmp.path().join("missing")));
    }

    /// An AVIF shares the container and the brand list: only the HEVC brands are a HEIC.
    #[test]
    fn an_avif_is_not_a_heic() {
        let tmp = tempfile::tempdir().unwrap();
        // A hand-made `ftyp` box: the declared length, the major brand, the compatible ones.
        let ftyp = |name: &str, major: &[u8; 4], compat: &[&[u8; 4]]| {
            let path = tmp.path().join(name);
            let size = (12 + 4 * compat.len()) as u32;
            let mut bytes = size.to_be_bytes().to_vec();
            bytes.extend_from_slice(b"ftyp");
            bytes.extend_from_slice(major);
            for b in compat {
                bytes.extend_from_slice(*b);
            }
            std::fs::write(&path, bytes).unwrap();
            path
        };
        // The generic brand with AVIF among the compatibles: what a converter writes.
        let avif = ftyp("a.bin", b"mif1", &[b"avif", b"mif1"]);
        assert!(!is_heif(&avif), "AVIF is not a HEIC");
        assert!(is_avif(&avif));
        let stills = ftyp("b.bin", b"avis", &[b"avif"]);
        assert!(!is_heif(&stills));
        assert!(is_avif(&stills));
        // The HEVC brands, as a major brand and among the compatibles of a generic one.
        assert!(is_heif(&ftyp("c.bin", b"heic", &[b"mif1"])));
        assert!(is_heif(&ftyp("d.bin", b"mif1", &[b"heic", b"mif1"])));
        assert!(is_heif(&ftyp("e.bin", b"msf1", &[b"hevx"])));
        assert!(!is_avif(&ftyp("f.bin", b"heic", &[b"mif1"])));
        // A box cut short of its declared length is read as far as the file goes.
        let cut = tmp.path().join("g.bin");
        std::fs::write(&cut, b"\0\0\0\x20ftypmif1avif").unwrap();
        assert!(!is_heif(&cut));
        let cut = tmp.path().join("h.bin");
        std::fs::write(&cut, b"\0\0\0\x18ftypmif1").unwrap();
        assert!(is_heif(&cut), "the major brand alone decides");
    }

    /// A run that died mid-decode leaves its tile folders behind: an hour on they are nobody's work,
    /// while one being decoded now is left alone.
    #[test]
    fn old_tile_folders_are_swept_at_start() {
        use std::time::Duration;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = Config::for_dirs(tmp.path().join("data"), tmp.path().join("store"));
        let tiles = tiles_dir(&cfg);
        let young = tiles.join("young");
        let old = tiles.join("old");
        std::fs::create_dir_all(young.join("inner")).unwrap();
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("0.png"), b"tile").unwrap();
        assert_eq!(
            prune_tiles_older(&tiles, Duration::from_secs(3600)),
            0,
            "nothing has aged yet"
        );
        set_age(&old, Duration::from_secs(7200));
        assert_eq!(prune_tiles_older(&tiles, Duration::from_secs(3600)), 1);
        assert!(!old.exists(), "the leftovers of a dead run go");
        assert!(young.join("inner").is_dir(), "a decode in progress stays");
        assert_eq!(
            prune_tiles_older(&tiles.join("absent"), Duration::from_secs(1)),
            0,
            "no tiles at all is not an error"
        );
    }

    /// The modification time of a directory: `File::set_modified` is a file's only.
    fn set_age(path: &Path, age: std::time::Duration) {
        use std::os::unix::ffi::OsStrExt;
        let then = std::time::SystemTime::now() - age;
        let sec = then
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as libc::time_t;
        let tv = [libc::timespec {
            tv_sec: sec,
            tv_nsec: 0,
        }; 2];
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), tv.as_ptr(), 0) };
    }

    /// The fixtures the integration tests upload are HEIF by their brands.
    #[test]
    fn the_fixtures_are_heif() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/heic");
        for name in ["synth-grid.heic", "synth-small.heic"] {
            let path = dir.join(name);
            assert!(is_heif(&path), "{name} is not a HEIF by its brands");
            assert!(!is_avif(&path), "{name} reads as AVIF");
        }
    }
}
