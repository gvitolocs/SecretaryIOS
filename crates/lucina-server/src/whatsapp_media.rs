//! Lucina's WhatsApp media: the photo, document, voice note or sticker behind a notification, read out of
//! the phone's `msgstore.db` and decrypted, so a turn on the WhatsApp path can be asked about what the
//! sender actually sent and not only about the line Android put on the notification.
//!
//! Android's notification carries nothing but an emoji prefix and the caption (`"📷 Photo"`,
//! `"🎤 Voice message (0:05)"`, `"📄 report.pdf"`), and on Waydroid's Ethernet NIC WhatsApp Business logs
//! `prefetching not network safe (status=14)`, which leaves `file_path` empty in `msgstore.db`. The
//! database still holds everything needed: `mime_type`, the 32-byte `media_key` and the `direct_path` of
//! `https://mmg.whatsapp.net`, which decrypts with the standard WhatsApp HKDF-SHA256 + AES-256-CBC scheme
//! ([`decrypt_whatsapp_media`]).
//!
//! None of this is on the webhook's fast path: [`WaydroidMediaFetcher`] is called from
//! [`crate::whatsapp::WhatsAppResponder::process_notification_with_reasoner`], off the caller's thread, and
//! every failure is an `Err` the owner alone hears about — the sender is never told, and never sees a word
//! of an error.
//!
//! A file that was decrypted is also kept on disk by [`save_media_for_agents`], so a turn that is a task or a
//! bug report hands the path straight to a Lucina Agent instead of running local vision over it first.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use cbc::cipher::{BlockDecryptMut, KeyIvInit};
use futures_util::StreamExt;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::whatsapp::{
    safe_package, safe_ssh_host, WhatsAppConfig, WhatsAppNotification, DEFAULT_OUTGOING_PACKAGE,
    DEFAULT_SSH_HOST,
};

/// The longest media file Lucina reads: 100 MiB, WhatsApp's own document limit. A 43.8 MB source zip
/// arrived on 2026-12-17 and was refused by the old 15 MB cap.
pub const MAX_MEDIA_BYTES: usize = 100 * 1024 * 1024;

/// How many files the media directory keeps. Past this the oldest saved ones are removed, so a phone that
/// sends a photo a day cannot fill the disk.
pub const MEDIA_KEEP_CAP: usize = 200;

/// One remote command is bounded: a frozen Waydroid container must never hold the background task that
/// fetches the media.
const SSH_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a CDN download may take. A 44–100 MB archive needs the minute; a dead host is still cut off
/// quickly by [`CDN_CONNECT_TIMEOUT`] instead.
const HTTP_TIMEOUT: Duration = Duration::from_secs(90);
/// How long the CDN connection itself is allowed to take: a host that never answers fails fast.
const CDN_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How far around the notification's own time the message row is looked for.
const ROW_WINDOW_MS: i64 = 90_000;
/// SQLite's WAL can land a moment after the notification fired: one more look, this much later.
const ROW_RETRY_WAIT: Duration = Duration::from_millis(700);
/// Candidate rows one query keeps, nearest first.
const ROW_LIMIT: i64 = 6;
/// The CDN every `direct_path` is downloaded from.
const CDN_HOST: &str = "https://mmg.whatsapp.net";
/// The user agent the CDN is asked as: the one WhatsApp itself uses on Android.
const CDN_USER_AGENT: &str = "WhatsApp/2.25 Android";
/// The longest name a fetched file keeps.
const NAME_MAX: usize = 120;

/// What a media notification carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Audio,
    Document,
    Video,
    Sticker,
}

/// The kind Android's notification announces, and the caption behind the marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaHint {
    pub kind: MediaKind,
    pub caption: String,
}

/// One media file, decrypted and ready for a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedMedia {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub filename: String,
    pub kind: MediaKind,
    pub caption: String,
    /// Where [`save_media_for_agents`] left the file on disk, so the path itself can be handed to a Lucina
    /// Agent. `None` when it was not saved, or saving it failed.
    pub saved_path: Option<PathBuf>,
}

/// Keep the file behind a notification on disk, so a Lucina Agent can be handed the path itself and read the
/// photo or document directly instead of a summary of it.
///
/// Written through a temp file in `media_dir` and then renamed into place, so an agent never reads a
/// half-written file. The name is the notification's own time and the sanitised file name, so two messages
/// never collide and nothing can escape `media_dir`. The oldest saved files are pruned past
/// [`MEDIA_KEEP_CAP`], best-effort: this only ever keeps the disk bounded and never fails the save.
pub async fn save_media_for_agents(
    media_dir: &Path,
    timestamp_ms: i64,
    media: &FetchedMedia,
) -> Result<PathBuf, String> {
    tokio::fs::create_dir_all(media_dir)
        .await
        .map_err(|e| format!("whatsapp: the media directory could not be opened: {e}"))?;
    let name = format!("{timestamp_ms}-{}", crate::share::sanitize(&media.filename));
    let final_path = media_dir.join(&name);
    let tmp = media_dir.join(format!(".{name}.{}.tmp", std::process::id()));
    tokio::fs::write(&tmp, &media.bytes)
        .await
        .map_err(|e| format!("whatsapp: the media file could not be written out: {e}"))?;
    if let Err(e) = tokio::fs::rename(&tmp, &final_path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(format!(
            "whatsapp: the media file could not be moved into place: {e}"
        ));
    }
    prune_oldest(media_dir).await;
    Ok(final_path)
}

/// Remove the oldest files of `media_dir` down to [`MEDIA_KEEP_CAP`]. Best-effort: a directory that cannot
/// be read or a file that cannot be removed is left alone, and the save that called this still stands.
async fn prune_oldest(media_dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(media_dir).await else {
        return;
    };
    let mut by_mtime: Vec<(SystemTime, PathBuf)> = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let mtime = tokio::fs::metadata(&path)
            .await
            .ok()
            .and_then(|m| m.modified().ok());
        if let Some(mtime) = mtime {
            by_mtime.push((mtime, path));
        }
    }
    if by_mtime.len() <= MEDIA_KEEP_CAP {
        return;
    }
    by_mtime.sort_by_key(|(mtime, _)| *mtime);
    for (_, path) in by_mtime.iter().take(by_mtime.len() - MEDIA_KEEP_CAP) {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// Where a media notification's file comes from. `None` means no row matched, which is not an error: the
/// turn simply goes on without the file.
#[async_trait::async_trait]
pub trait WhatsAppMediaFetcher: Send + Sync {
    async fn fetch(
        &self,
        n: &WhatsAppNotification,
        hint: &MediaHint,
    ) -> Result<Option<FetchedMedia>, String>;
}

// ------------------------------------------------------------------ what the notification announces

/// The emoji Android prefixes a media notification with, per kind.
fn markers(kind: MediaKind) -> &'static [char] {
    match kind {
        MediaKind::Image => &['📷', '🖼'],
        MediaKind::Audio => &['🎤', '🎵', '🎧'],
        MediaKind::Document => &['📄', '📎'],
        MediaKind::Video => &['🎥', '🎬'],
        MediaKind::Sticker => &['💟'],
    }
}

/// The kinds, in the order the marker is looked for.
const KINDS: &[MediaKind] = &[
    MediaKind::Image,
    MediaKind::Audio,
    MediaKind::Document,
    MediaKind::Video,
    MediaKind::Sticker,
];

/// Android posts one of these as the whole body when the sender wrote nothing of her own.
const GENERIC_BODIES: &[&str] = &[
    "photo", "image", "picture", "foto", "sticker", "audio", "document", "video",
];

static VOICE_BODY: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)^voice message(\s*\([^)]*\))?$").unwrap());
static AUDIO_BODY: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)^audio(\s*\([^)]*\))?$").unwrap());
static VIDEO_BODY: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)^video(\s*\([^)]*\))?$").unwrap());

/// The Unicode directional isolates and marks Android's WhatsApp wraps a document's file name in
/// (`"📄 Sent a file: \u{2068}report.zip\u{2069}"`): formatting only, and never part of a name or a caption.
fn strip_isolates(s: &str) -> String {
    const ISOLATES: &[char] = &[
        '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{200e}', '\u{200f}',
    ];
    s.chars().filter(|c| !ISOLATES.contains(c)).collect()
}

/// The media a notification's body announces, or `None` for an ordinary text message. The leading marker is
/// stripped, and a body that is only WhatsApp's own word for the kind of file becomes an empty caption
/// rather than a caption of "Photo".
pub fn detect_media_hint(text: &str) -> Option<MediaHint> {
    let trimmed = text.trim_start();
    let first = trimmed.chars().next()?;
    let kind = *KINDS.iter().find(|k| markers(**k).contains(&first))?;
    let mut rest = &trimmed[first.len_utf8()..];
    // `🖼️` arrives with or without the variation selector, depending on the font.
    if let Some(after) = rest.strip_prefix('\u{fe0f}') {
        rest = after;
    }
    let rest = strip_isolates(rest.trim_start()).trim().to_owned();
    let caption = if is_generic_body(&rest) {
        String::new()
    } else {
        rest
    };
    Some(MediaHint { kind, caption })
}

/// Whether the body is only WhatsApp's own word for the kind of file it is attaching.
fn is_generic_body(rest: &str) -> bool {
    let body = rest.trim().to_lowercase();
    let body = body.as_str();
    GENERIC_BODIES.contains(&body)
        || VOICE_BODY.is_match(body)
        || AUDIO_BODY.is_match(body)
        || VIDEO_BODY.is_match(body)
}

// ------------------------------------------------------------------ the WhatsApp media scheme

/// The HKDF info of each kind, as the WhatsApp protocol names it. A sticker is encrypted as an image.
fn key_info(kind: MediaKind) -> &'static [u8] {
    match kind {
        MediaKind::Image | MediaKind::Sticker => b"WhatsApp Image Keys",
        MediaKind::Audio => b"WhatsApp Audio Keys",
        MediaKind::Document => b"WhatsApp Document Keys",
        MediaKind::Video => b"WhatsApp Video Keys",
    }
}

/// WhatsApp's HKDF-SHA256 over a row's 32-byte media key: a zero salt, then the IV, the cipher key and the
/// MAC key.
fn derive_keys(media_key: &[u8; 32], kind: MediaKind) -> ([u8; 16], [u8; 32], [u8; 32]) {
    let salt = [0u8; 32];
    let mut okm = [0u8; 112];
    Hkdf::<Sha256>::new(Some(&salt), media_key)
        .expand(key_info(kind), &mut okm)
        .expect("112 bytes always come out of a 32-byte key");
    (
        okm[0..16].try_into().expect("16 bytes"),
        okm[16..48].try_into().expect("32 bytes"),
        okm[48..80].try_into().expect("32 bytes"),
    )
}

/// Decrypt one WhatsApp media file: the 10-byte MAC over the IV and the ciphertext first, then AES-256-CBC
/// with the derived key, then the PKCS#7 padding the ciphertext carries.
pub fn decrypt_whatsapp_media(
    enc: &[u8],
    media_key: &[u8; 32],
    kind: MediaKind,
) -> Result<Vec<u8>, String> {
    if enc.len() < 16 + 10 {
        return Err("a WhatsApp media file holds at least one block and its MAC".into());
    }
    if enc.len() > MAX_MEDIA_BYTES {
        return Err("the WhatsApp media file is larger than the cap".into());
    }
    let (iv, cipher_key, mac_key) = derive_keys(media_key, kind);
    let split = enc.len().saturating_sub(10);
    let (ciphertext, mac) = (&enc[..split], &enc[split..]);
    let mut computed = Hmac::<Sha256>::new_from_slice(&mac_key)
        .map_err(|_| "the derived WhatsApp media MAC key was rejected")?;
    computed.update(&iv);
    computed.update(ciphertext);
    let expected = computed.finalize().into_bytes();
    // Constant time: the first ten bytes of the HMAC, folded without an early exit.
    let diff = expected[..10]
        .iter()
        .zip(mac)
        .fold(0u8, |acc, (a, b)| acc | (*a ^ *b));
    if diff != 0 {
        return Err("WhatsApp media MAC mismatch".into());
    }
    if !ciphertext.len().is_multiple_of(16) {
        return Err("the WhatsApp media ciphertext is not a whole number of blocks".into());
    }
    let mut buf = ciphertext.to_vec();
    let mut decryptor = cbc::Decryptor::<aes::Aes256>::new_from_slices(&cipher_key, &iv)
        .map_err(|_| "the derived WhatsApp media key was rejected")?;
    for chunk in buf.as_chunks_mut::<16>().0 {
        decryptor.decrypt_block_mut(chunk.as_mut_slice().into());
    }
    unpad(buf)
}

/// Strip the PKCS#7 padding of a decrypted, block-aligned buffer, refusing anything that is not padding.
fn unpad(mut buf: Vec<u8>) -> Result<Vec<u8>, String> {
    let Some(last) = buf.last().copied() else {
        return Err("the WhatsApp media ciphertext decrypted to nothing".into());
    };
    let pad = last as usize;
    if pad == 0 || pad > 16 || pad > buf.len() {
        return Err("the WhatsApp media padding was not PKCS#7".into());
    }
    let tail = buf.len().saturating_sub(pad);
    if !buf[tail..].iter().all(|b| *b as usize == pad) {
        return Err("the WhatsApp media padding was not PKCS#7".into());
    }
    buf.truncate(tail);
    Ok(buf)
}

// ------------------------------------------------------------------ the msgstore rows

/// One `msgstore.db` row, every text field already hex-decoded, so a caption holding a newline, a pipe or
/// an emoji is a caption and never a broken row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsgstoreRow {
    pub row_id: i64,
    pub timestamp: i64,
    pub message_type: i64,
    pub mime: String,
    pub file_path: String,
    pub media_key: Vec<u8>,
    pub direct_path: String,
    pub media_name: String,
    pub text_data: String,
}

/// The rows around one notification: the six nearest messages that carry media, however the notification's
/// own time relates to the row's. Every text field comes back `hex(...)`, so nothing inside a caption can
/// end the field or the row. The SQL holds no single quotes at all: `sudo waydroid shell --` strips the
/// ones inside a quoted argument before sqlite3 ever sees them.
pub fn msgstore_query(ts_min: i64, ts_max: i64, ts: i64) -> String {
    format!(
        "SELECT m._id, m.timestamp, m.message_type, \
hex(mm.mime_type), \
hex(mm.file_path), \
hex(mm.media_key), \
hex(mm.direct_path), \
hex(mm.media_name), \
hex(m.text_data) \
FROM message m \
JOIN message_media mm ON mm.message_row_id = m._id \
WHERE m.from_me = 0 \
AND m.timestamp BETWEEN {ts_min} AND {ts_max} \
AND (length(mm.file_path) > 0 OR (length(mm.direct_path) > 0 AND length(mm.media_key) = 32)) \
ORDER BY abs(m.timestamp - {ts}) ASC, m._id DESC \
LIMIT {ROW_LIMIT};"
    )
}

/// Parse sqlite3's output of [`msgstore_query`]: one row per line, nine `hex(...)` fields.
pub fn parse_msgstore_rows(stdout: &str) -> Vec<MsgstoreRow> {
    stdout.lines().filter_map(parse_msgstore_row).collect()
}

fn parse_msgstore_row(line: &str) -> Option<MsgstoreRow> {
    let fields: Vec<&str> = line.split('|').collect();
    if fields.len() != 9 {
        return None;
    }
    let number = |s: &str| s.trim().parse::<i64>().ok();
    Some(MsgstoreRow {
        row_id: number(fields[0])?,
        timestamp: number(fields[1])?,
        message_type: number(fields[2])?,
        mime: unhex(fields[3])?,
        file_path: unhex(fields[4])?,
        media_key: unhex_bytes(fields[5])?,
        direct_path: unhex(fields[6])?,
        media_name: unhex(fields[7])?,
        text_data: unhex(fields[8])?,
    })
}

/// A `hex(...)` field as text. `hex(NULL)` is NULL, which sqlite3 prints as nothing: an empty field.
fn unhex(field: &str) -> Option<String> {
    Some(String::from_utf8_lossy(&unhex_bytes(field)?).into_owned())
}

/// A `hex(...)` field as bytes.
fn unhex_bytes(field: &str) -> Option<Vec<u8>> {
    let field = field.trim();
    if !field.len().is_multiple_of(2) {
        return None;
    }
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(field.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = char::from(pair[0]).to_digit(16)?;
        let lo = char::from(pair[1]).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

/// The row that is this notification's file: the one whose text is the caption, else the one whose kind the
/// row matches, else the nearest.
pub fn select_best_row<'a>(rows: &'a [MsgstoreRow], hint: &MediaHint) -> Option<&'a MsgstoreRow> {
    let caption = hint.caption.trim();
    if !caption.is_empty() {
        if let Some(row) = rows
            .iter()
            .find(|r| r.text_data.trim() == caption && row_kind(r) == Some(hint.kind))
        {
            return Some(row);
        }
        if let Some(row) = rows.iter().find(|r| r.text_data.trim() == caption) {
            return Some(row);
        }
    }
    rows.iter()
        .find(|r| row_kind(r) == Some(hint.kind))
        .or_else(|| rows.first())
}

/// What the row itself says the file is: its `message_type` first, then its `mime_type`.
pub fn row_kind(row: &MsgstoreRow) -> Option<MediaKind> {
    match row.message_type {
        1 => Some(MediaKind::Image),
        2 => Some(MediaKind::Audio),
        3 => Some(MediaKind::Video),
        9 => Some(MediaKind::Document),
        20 => Some(MediaKind::Sticker),
        _ => kind_from_mime(&row.mime),
    }
}

fn kind_from_mime(mime: &str) -> Option<MediaKind> {
    let mime = mime.trim().to_ascii_lowercase();
    if mime.starts_with("image/") {
        Some(MediaKind::Image)
    } else if mime.starts_with("audio/") {
        Some(MediaKind::Audio)
    } else if mime.starts_with("video/") {
        Some(MediaKind::Video)
    } else if mime.starts_with("application/") || mime.starts_with("text/") {
        Some(MediaKind::Document)
    } else {
        None
    }
}

/// The mime to hand a turn when the row carries none.
fn mime_for_kind(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Image => "image/jpeg",
        MediaKind::Audio => "audio/ogg",
        MediaKind::Document => "application/octet-stream",
        MediaKind::Video => "video/mp4",
        MediaKind::Sticker => "image/webp",
    }
}

/// The extension a name gets from its mime.
fn ext_for_mime(mime: &str) -> &'static str {
    let lower = mime.trim().to_ascii_lowercase();
    let subtype = lower
        .split('/')
        .nth(1)
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    match subtype {
        "jpeg" | "jpg" => "jpg",
        "png" => "png",
        "webp" => "webp",
        "ogg" | "opus" => "ogg",
        "mpeg" | "mp3" => "mp3",
        "pdf" => "pdf",
        "mp4" => "mp4",
        _ => "bin",
    }
}

/// The name the file keeps: the row's own when it has one, else one named after the row.
fn filename_for(row: &MsgstoreRow, mime: &str) -> String {
    let name = row.media_name.trim();
    if name.is_empty() {
        return format!("whatsapp-{}.{}", row.row_id, ext_for_mime(mime));
    }
    // A name that is really a path keeps only its last part, so nothing escapes the work directory.
    let bare = name.rsplit(['/', '\\']).next().unwrap_or(name);
    bare.chars().take(NAME_MAX).collect()
}

// ------------------------------------------------------------------ the remote commands

/// One argument for a POSIX shell: wrapped in single quotes, with every embedded quote closed, escaped and
/// reopened, so no character inside can end the argument.
fn sh_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str(r"'\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Where WhatsApp keeps its message database inside the Waydroid container.
fn msgstore_db(package: &str) -> String {
    format!("/data/data/{package}/databases/msgstore.db")
}

/// The shared-storage folder WhatsApp keeps its media in.
fn media_root(package: &str) -> &'static str {
    if package == DEFAULT_OUTGOING_PACKAGE {
        "WhatsApp Business"
    } else {
        "WhatsApp"
    }
}

fn cmd_msgstore(db: &str, sql: &str) -> String {
    format!(
        "sudo waydroid shell -- sqlite3 {} {}",
        sh_quote(db),
        sh_quote(sql)
    )
}

fn cmd_media_size(abs: &str) -> String {
    format!("sudo waydroid shell -- stat -c %s {}", sh_quote(abs))
}

fn cmd_media_read(abs: &str) -> String {
    format!("sudo waydroid shell -- base64 {}", sh_quote(abs))
}

/// A relative path under the media folder: never absolute, never a `..`, and only the characters a photo,
/// a document or a voice note file name holds.
pub fn is_safe_rel_path(p: &str) -> bool {
    !p.is_empty()
        && !p.starts_with('/')
        && !p.contains("..")
        && p.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | ' ' | '-' | '_'))
}

/// A `direct_path`: an absolute path on the CDN, with nothing a URL could not hold.
fn is_safe_direct_path(p: &str) -> bool {
    p.starts_with('/') && p.len() <= 512 && !p.chars().any(|c| c.is_whitespace() || c.is_control())
}

// ------------------------------------------------------------------ the fetcher

/// Reads a media notification's file off the phone that sent it: the file already in shared storage when
/// WhatsApp managed to prefetch it, and otherwise the encrypted bytes off WhatsApp's own CDN, decrypted
/// with [`decrypt_whatsapp_media`].
pub struct WaydroidMediaFetcher {
    ssh_host: String,
    package: String,
    http: reqwest::Client,
}

impl WaydroidMediaFetcher {
    /// `None` unless both the host and the package are safe to put in a command line.
    pub fn new(ssh_host: &str, package: &str) -> Option<Self> {
        (safe_ssh_host(ssh_host) && safe_package(package)).then(|| Self {
            ssh_host: ssh_host.to_owned(),
            package: package.to_owned(),
            http: Self::client(),
        })
    }

    pub fn from_config(cfg: &WhatsAppConfig) -> Self {
        Self::new(&cfg.waydroid_ssh_host, &cfg.outgoing_package).unwrap_or_else(|| Self {
            ssh_host: DEFAULT_SSH_HOST.to_owned(),
            package: DEFAULT_OUTGOING_PACKAGE.to_owned(),
            http: Self::client(),
        })
    }

    /// The CDN is asked as WhatsApp itself, and never follows a redirect off `mmg.whatsapp.net`.
    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CDN_CONNECT_TIMEOUT)
            .timeout(HTTP_TIMEOUT)
            .user_agent(CDN_USER_AGENT)
            .build()
            .expect("a client that follows no redirect builds")
    }

    /// One bounded `ssh` command, the child killed when the timeout fires, so a frozen container can never
    /// hold this task.
    async fn run(&self, what: &str, remote: &str) -> Result<String, String> {
        let child = tokio::process::Command::new("ssh")
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                self.ssh_host.as_str(),
                remote,
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("ssh {}: {e}", self.ssh_host))?;
        let out = match tokio::time::timeout(SSH_TIMEOUT, child.wait_with_output()).await {
            Ok(r) => r.map_err(|e| format!("ssh {}: {e}", self.ssh_host))?,
            Err(_) => {
                return Err(format!(
                    "whatsapp: {what} timed out on {host} after {secs}s",
                    host = self.ssh_host,
                    secs = SSH_TIMEOUT.as_secs()
                ));
            }
        };
        if !out.status.success() {
            return Err(format!(
                "whatsapp: {what} failed on {host} ({status}): {err}",
                host = self.ssh_host,
                status = out.status,
                err = String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    async fn query(&self, sql: &str) -> Result<Vec<MsgstoreRow>, String> {
        let out = self
            .run(
                "msgstore query",
                &cmd_msgstore(&msgstore_db(&self.package), sql),
            )
            .await?;
        Ok(parse_msgstore_rows(&out))
    }

    /// Path A: the file already on the phone. Read over `base64` so no byte of it is ever shell text, and
    /// only after its size is known to be sane.
    async fn read_local(&self, row: &MsgstoreRow) -> Option<Vec<u8>> {
        if !is_safe_rel_path(&row.file_path) {
            return None;
        }
        let abs = format!(
            "/sdcard/Android/media/{package}/{root}/{}",
            row.file_path,
            package = self.package,
            root = media_root(&self.package)
        );
        let size = self.run("media size", &cmd_media_size(&abs)).await.ok()?;
        let bytes = size.trim().parse::<u64>().ok()?;
        if bytes == 0 || bytes > MAX_MEDIA_BYTES as u64 {
            tracing::debug!(bytes, "whatsapp: the local media file is not readable");
            return None;
        }
        let out = self.run("media read", &cmd_media_read(&abs)).await.ok()?;
        // `base64` may wrap its output; only the alphabet itself is signal here.
        let clean: String = out.chars().filter(|c| !c.is_whitespace()).collect();
        let decoded = STANDARD.decode(clean.as_bytes()).ok()?;
        if decoded.is_empty() || decoded.len() > MAX_MEDIA_BYTES {
            return None;
        }
        Some(decoded)
    }

    /// Path B: the encrypted bytes off WhatsApp's own CDN, capped at [`MAX_MEDIA_BYTES`].
    async fn read_cdn(&self, row: &MsgstoreRow) -> Result<Vec<u8>, String> {
        if !is_safe_direct_path(&row.direct_path) {
            return Err("the msgstore row carries no usable media path".into());
        }
        let url = format!("{CDN_HOST}{}", row.direct_path);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("whatsapp: the media download failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "whatsapp: the media CDN answered {}",
                resp.status()
            ));
        }
        if resp
            .content_length()
            .is_some_and(|n| n > MAX_MEDIA_BYTES as u64)
        {
            return Err("whatsapp: the media file is larger than the cap".into());
        }
        let mut bytes = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("whatsapp: the media download failed: {e}"))?;
            if bytes.len() + chunk.len() > MAX_MEDIA_BYTES {
                return Err("whatsapp: the media file is larger than the cap".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.is_empty() {
            return Err("whatsapp: the media CDN answered nothing".into());
        }
        Ok(bytes)
    }
}

#[async_trait::async_trait]
impl WhatsAppMediaFetcher for WaydroidMediaFetcher {
    async fn fetch(
        &self,
        n: &WhatsAppNotification,
        hint: &MediaHint,
    ) -> Result<Option<FetchedMedia>, String> {
        let ts = n.timestamp_ms;
        let sql = msgstore_query(
            ts.saturating_sub(ROW_WINDOW_MS),
            ts.saturating_add(ROW_WINDOW_MS),
            ts,
        );
        let mut rows = self.query(&sql).await?;
        if rows.is_empty() {
            // The notification and the database commit are not simultaneous: one more look.
            tokio::time::sleep(ROW_RETRY_WAIT).await;
            rows = self.query(&sql).await?;
        }
        let Some(row) = select_best_row(&rows, hint).cloned() else {
            return Ok(None);
        };
        let kind = row_kind(&row).unwrap_or(hint.kind);
        let mime = if row.mime.trim().is_empty() {
            mime_for_kind(kind).to_owned()
        } else {
            row.mime.trim().to_owned()
        };
        let bytes = match self.read_local(&row).await {
            Some(bytes) => bytes,
            None => {
                let enc = self.read_cdn(&row).await?;
                if row.media_key.len() != 32 {
                    return Err("the msgstore row holds no 32-byte media key".into());
                }
                let mut key = [0u8; 32];
                key.copy_from_slice(&row.media_key);
                decrypt_whatsapp_media(&enc, &key, kind)?
            }
        };
        if bytes.is_empty() {
            return Err("the WhatsApp media file came back empty".into());
        }
        let filename = filename_for(&row, &mime);
        Ok(Some(FetchedMedia {
            bytes,
            mime,
            filename,
            kind,
            caption: hint.caption.clone(),
            saved_path: None,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cbc::cipher::BlockEncryptMut;

    fn key(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    /// WhatsApp's own scheme, run backwards: HKDF, AES-256-CBC with PKCS#7 padding, then the 10-byte MAC.
    fn seal(plain: &[u8], media_key: &[u8; 32], kind: MediaKind) -> Vec<u8> {
        let (iv, cipher_key, mac_key) = derive_keys(media_key, kind);
        let pad = 16 - plain.len() % 16;
        let mut buf = plain.to_vec();
        buf.extend(std::iter::repeat_n(pad as u8, pad));
        let mut encryptor = cbc::Encryptor::<aes::Aes256>::new_from_slices(&cipher_key, &iv)
            .expect("the derived key is a valid AES-256 key");
        for chunk in buf.as_chunks_mut::<16>().0 {
            encryptor.encrypt_block_mut(chunk.as_mut_slice().into());
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(&mac_key).expect("the derived key is valid");
        mac.update(&iv);
        mac.update(&buf);
        let mut out = buf;
        out.extend_from_slice(&mac.finalize().into_bytes()[..10]);
        out
    }

    fn hint(kind: MediaKind, caption: &str) -> MediaHint {
        MediaHint {
            kind,
            caption: caption.to_owned(),
        }
    }

    fn media(bytes: &[u8], filename: &str) -> FetchedMedia {
        FetchedMedia {
            bytes: bytes.to_vec(),
            mime: "image/jpeg".into(),
            filename: filename.to_owned(),
            kind: MediaKind::Image,
            caption: String::new(),
            saved_path: None,
        }
    }

    fn row(row_id: i64, timestamp: i64, message_type: i64, mime: &str, text: &str) -> MsgstoreRow {
        MsgstoreRow {
            row_id,
            timestamp,
            message_type,
            mime: mime.to_owned(),
            file_path: String::new(),
            media_key: vec![7; 32],
            direct_path: "/v/t62.12345-1".to_owned(),
            media_name: String::new(),
            text_data: text.to_owned(),
        }
    }

    fn hex_of(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02X}")).collect()
    }

    #[test]
    fn a_notification_that_announces_media_is_read_as_one() {
        let cases = [
            (
                "📷 This is a bad layout completely redo it, modern",
                MediaKind::Image,
                "This is a bad layout completely redo it, modern",
            ),
            ("🖼️ screenshot", MediaKind::Image, "screenshot"),
            (
                "🖼 photo of the whiteboard",
                MediaKind::Image,
                "photo of the whiteboard",
            ),
            ("🎤 Voice message (0:12)", MediaKind::Audio, ""),
            ("🎤 Voice message", MediaKind::Audio, ""),
            ("🎵 Voice message (0:05)", MediaKind::Audio, ""),
            ("🎧 audio (1:02)", MediaKind::Audio, ""),
            ("📄 report.pdf", MediaKind::Document, "report.pdf"),
            ("📎 invoice.pdf", MediaKind::Document, "invoice.pdf"),
            ("🎥 video (0:20)", MediaKind::Video, ""),
            ("🎬 the new layout", MediaKind::Video, "the new layout"),
            ("💟 sticker", MediaKind::Sticker, ""),
            ("  📷 indented", MediaKind::Image, "indented"),
            ("📷 Photo", MediaKind::Image, ""),
            ("📷Photo", MediaKind::Image, ""),
            ("📷 image", MediaKind::Image, ""),
            ("📄 Document", MediaKind::Document, ""),
        ];
        for (text, kind, caption) in cases {
            let h = detect_media_hint(text).unwrap_or_else(|| panic!("no hint for {text:?}"));
            assert_eq!(h.kind, kind, "kind of {text:?}");
            assert_eq!(h.caption, caption, "caption of {text:?}");
        }
    }

    /// 2026-12-17: a 43.8 MB source zip arrived over WhatsApp and the old 15 MB cap refused it, so Lucina
    /// told Giuseppe the archive could not be opened at all.
    #[test]
    fn the_cap_is_whatsapps_own_document_limit() {
        assert_eq!(MAX_MEDIA_BYTES, 100 * 1024 * 1024);
        // The file that was refused fits now, and one past the cap is still refused.
        let cap = std::hint::black_box(MAX_MEDIA_BYTES);
        assert!(44 * 1024 * 1024 <= cap);
        assert!(cap < 101 * 1024 * 1024);
    }

    /// Android wraps a document's file name in directional isolates, so the caption must arrive clean or the
    /// name never matches the msgstore row.
    #[test]
    fn a_file_name_in_directional_isolates_comes_out_clean() {
        let h = detect_media_hint("📄 Sent a file: \u{2068}pokoin-mobile-source-1.4.4.zip\u{2069}")
            .expect("a document hint");
        assert_eq!(h.kind, MediaKind::Document);
        assert_eq!(h.caption, "Sent a file: pokoin-mobile-source-1.4.4.zip");
        // Every isolate and mark is dropped, wherever it sits.
        assert_eq!(strip_isolates("\u{2066}a\u{2067}b\u{2068}"), "ab");
        assert_eq!(strip_isolates("c\u{2069}\u{200e}d\u{200f}e"), "cde");
        assert_eq!(strip_isolates("plain"), "plain");
    }

    #[test]
    fn an_ordinary_message_announces_nothing() {
        for text in [
            "",
            "   ",
            "hey, are you around?",
            "the photo of the dog is on the desk",
            "camera roll is full",
            "👍",
            "Thanks!",
        ] {
            assert!(detect_media_hint(text).is_none(), "a hint for {text:?}");
        }
    }

    #[test]
    fn a_media_file_round_trips_through_the_whatsapp_scheme() {
        for kind in [
            MediaKind::Image,
            MediaKind::Audio,
            MediaKind::Document,
            MediaKind::Video,
            MediaKind::Sticker,
        ] {
            for len in [0usize, 1, 15, 16, 17, 1000, 145656] {
                let plain: Vec<u8> = std::iter::repeat_n(b'x', len)
                    .enumerate()
                    .map(|(i, b)| b.wrapping_mul(i as u8))
                    .collect();
                let enc = seal(&plain, &key(3), kind);
                assert_eq!(
                    decrypt_whatsapp_media(&enc, &key(3), kind).unwrap(),
                    plain,
                    "{kind:?} at {len} bytes"
                );
            }
        }
    }

    #[test]
    fn a_sticker_decrypts_under_the_image_keys() {
        let plain = b"a sticker, really".to_vec();
        let enc = seal(&plain, &key(9), MediaKind::Sticker);
        assert_eq!(
            decrypt_whatsapp_media(&enc, &key(9), MediaKind::Image).unwrap(),
            plain
        );
        assert_eq!(
            decrypt_whatsapp_media(&enc, &key(9), MediaKind::Audio),
            Err("WhatsApp media MAC mismatch".into())
        );
    }

    #[test]
    fn a_tampered_or_misplaced_file_is_refused() {
        let plain = b"the login button is cut off in this layout".to_vec();
        let enc = seal(&plain, &key(3), MediaKind::Image);

        let mut flipped_mac = enc.clone();
        if let Some(last) = flipped_mac.last_mut() {
            *last ^= 1;
        }
        assert_eq!(
            decrypt_whatsapp_media(&flipped_mac, &key(3), MediaKind::Image),
            Err("WhatsApp media MAC mismatch".into())
        );

        let mut flipped_body = enc.clone();
        flipped_body[0] ^= 1;
        assert_eq!(
            decrypt_whatsapp_media(&flipped_body, &key(3), MediaKind::Image),
            Err("WhatsApp media MAC mismatch".into())
        );

        assert_eq!(
            decrypt_whatsapp_media(
                &enc[..enc.len().saturating_sub(11)],
                &key(3),
                MediaKind::Image
            ),
            Err("WhatsApp media MAC mismatch".into())
        );
        assert!(decrypt_whatsapp_media(&enc[..10], &key(3), MediaKind::Image).is_err());
        assert_eq!(
            decrypt_whatsapp_media(&enc, &key(4), MediaKind::Image),
            Err("WhatsApp media MAC mismatch".into())
        );
        assert_eq!(
            decrypt_whatsapp_media(&enc, &key(3), MediaKind::Document),
            Err("WhatsApp media MAC mismatch".into())
        );
    }

    #[test]
    fn a_ciphertext_that_is_not_whole_blocks_is_refused() {
        // A MAC over a buffer whose length is not a multiple of the block size.
        let (iv, _, mac_key) = derive_keys(&key(3), MediaKind::Image);
        let mut buf = vec![0u8; 16 + 5];
        let mut mac = Hmac::<Sha256>::new_from_slice(&mac_key).unwrap();
        mac.update(&iv);
        mac.update(&buf);
        buf.extend_from_slice(&mac.finalize().into_bytes()[..10]);
        assert_eq!(
            decrypt_whatsapp_media(&buf, &key(3), MediaKind::Image),
            Err("the WhatsApp media ciphertext is not a whole number of blocks".into())
        );
    }

    #[test]
    fn a_bad_padding_is_refused() {
        // Padding that is not PKCS#7: the last byte says 3, the byte before it is not 3.
        let (iv, cipher_key, mac_key) = derive_keys(&key(3), MediaKind::Image);
        let mut buf = vec![0x41; 16];
        buf[15] = 3;
        buf[14] = 7;
        let mut encryptor = cbc::Encryptor::<aes::Aes256>::new_from_slices(&cipher_key, &iv)
            .expect("the derived key is valid");
        for chunk in buf.as_chunks_mut::<16>().0 {
            encryptor.encrypt_block_mut(chunk.as_mut_slice().into());
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(&mac_key).unwrap();
        mac.update(&iv);
        mac.update(&buf);
        let mut enc = buf;
        enc.extend_from_slice(&mac.finalize().into_bytes()[..10]);
        let err = decrypt_whatsapp_media(&enc, &key(3), MediaKind::Image).unwrap_err();
        assert!(err.contains("PKCS#7"), "{err}");
    }

    #[test]
    fn msgstore_query_never_holds_a_single_quote() {
        // `sudo waydroid shell --` strips `''` inside the SQL before sqlite3 sees it, so no quote may
        // ever creep back into it.
        assert!(!msgstore_query(1, 2, 1).contains('\''));
    }

    #[test]
    fn rows_are_read_out_of_sqlite_even_with_awkward_text() {
        let caption = "📷 line one\nline | two, ünicode";
        let stdout = format!(
            "62|1761148200000|1|{}|{}|{}|{}|{}|{}\n",
            hex_of(b"image/jpeg"),
            hex_of(b"Media/WhatsApp Business Images/IMG-2026.jpg"),
            hex_of(&[9; 32]),
            hex_of(b"/v/t62.abc"),
            hex_of(b""),
            hex_of(caption.as_bytes()),
        );
        let rows = parse_msgstore_rows(&stdout);
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(r.row_id, 62);
        assert_eq!(r.timestamp, 1_761_148_200_000);
        assert_eq!(r.message_type, 1);
        assert_eq!(r.mime, "image/jpeg");
        assert_eq!(r.file_path, "Media/WhatsApp Business Images/IMG-2026.jpg");
        assert_eq!(r.media_key, vec![9; 32]);
        assert_eq!(r.direct_path, "/v/t62.abc");
        assert_eq!(r.text_data, caption);
        // A short or broken line is no row at all.
        assert!(parse_msgstore_rows("62|1|1").is_empty());
        assert!(parse_msgstore_rows("").is_empty());
        assert!(parse_msgstore_rows("not|hex|at|all").is_empty());
    }

    #[test]
    fn the_caption_picks_the_row_and_the_kind_is_the_fallback() {
        let rows = vec![
            row(1, 1000, 9, "application/pdf", "invoice.pdf"),
            row(2, 5000, 1, "image/jpeg", "something else"),
        ];
        let h = hint(MediaKind::Image, "something else");
        assert_eq!(select_best_row(&rows, &h).unwrap().row_id, 2);
        // No caption: the kind decides.
        let h = hint(MediaKind::Image, "");
        assert_eq!(select_best_row(&rows, &h).unwrap().row_id, 2);
        // A kind no row matches: the nearest row, which is the first one.
        let h = hint(MediaKind::Audio, "");
        assert_eq!(select_best_row(&rows, &h).unwrap().row_id, 1);
        assert!(select_best_row(&[], &h).is_none());
        // A mime with no message_type still says what the file is.
        let mime_only = MsgstoreRow {
            message_type: 0,
            mime: "audio/ogg; codecs=opus".to_owned(),
            ..row(3, 1, 0, "", "")
        };
        assert_eq!(row_kind(&mime_only), Some(MediaKind::Audio));
    }

    #[test]
    fn a_path_that_leaves_the_media_folder_is_refused() {
        assert!(!is_safe_rel_path("../etc/passwd"));
        assert!(!is_safe_rel_path("/sdcard/Android/media/x"));
        assert!(!is_safe_rel_path(""));
        assert!(!is_safe_rel_path("Media/../../etc/shadow"));
        assert!(!is_safe_rel_path("Media/$(whoami).jpg"));
        assert!(is_safe_rel_path("Media/WhatsApp Business Images/IMG.jpg"));
        assert!(is_safe_rel_path(
            "WhatsApp Documents/2026-11/WA_20261216_WA0001.jpg"
        ));
        assert!(is_safe_rel_path("WhatsApp Documents/2026-11/report-1.pdf"));
        assert!(!is_safe_direct_path("v/t62.abc"));
        assert!(!is_safe_direct_path("/v/t62 abc"));
        assert!(is_safe_direct_path("/v/t62.12345-1?abc=1"));
    }

    #[test]
    fn a_remote_argument_cannot_be_ended_by_its_own_content() {
        assert_eq!(sh_quote("plain"), "'plain'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_quote(""), "''");
        let sql = msgstore_query(1, 2, 3);
        let cmd = cmd_msgstore("/data/data/com.whatsapp.w4b/databases/msgstore.db", &sql);
        assert!(cmd.starts_with("sudo waydroid shell -- sqlite3 '"));
        assert!(cmd.ends_with("LIMIT 6;'"));
        assert!(cmd.contains("BETWEEN 1 AND 2"));
        assert!(cmd.contains("ORDER BY abs(m.timestamp - 3)"));
        // Every quote inside the SQL is escaped, so each one costs three and the argument ends only at the
        // very end: the two around the database path, then the two around the SQL and three per embedded one.
        assert_eq!(cmd.matches('\'').count(), 4 + 3 * sql.matches('\'').count());
    }

    #[test]
    fn the_file_keeps_its_own_name_or_one_after_the_row() {
        let mut r = row(62, 1, 1, "image/jpeg", "");
        assert_eq!(filename_for(&r, "image/jpeg"), "whatsapp-62.jpg");
        r.media_name = "Photo 2026-11-03 at 10.15.44.jpg".to_owned();
        assert_eq!(
            filename_for(&r, "image/jpeg"),
            "Photo 2026-11-03 at 10.15.44.jpg"
        );
        r.media_name = "../../etc/passwd".to_owned();
        assert_eq!(filename_for(&r, "image/jpeg"), "passwd");
        assert_eq!(ext_for_mime("audio/ogg; codecs=opus"), "ogg");
        assert_eq!(ext_for_mime("application/pdf"), "pdf");
        assert_eq!(ext_for_mime("application/octet-stream"), "bin");
        assert_eq!(mime_for_kind(MediaKind::Audio), "audio/ogg");
    }

    // ---- the file kept on disk for a Lucina Agent

    #[tokio::test]
    async fn the_file_is_kept_on_disk_for_a_lucina_agent_to_read() {
        let dir = tempfile::tempdir().unwrap();
        let media_dir = dir.path().join("whatsapp-media");
        let m = media(b"\xff\xd8 a photo of the layout", "IMG-2026-11-03.jpg");
        let saved = save_media_for_agents(&media_dir, 1_700_000_000_000, &m)
            .await
            .unwrap();
        assert_eq!(
            saved,
            media_dir.join("1700000000000-IMG-2026-11-03.jpg"),
            "the notification's own time names the file"
        );
        assert_eq!(tokio::fs::read(&saved).await.unwrap(), m.bytes);
        // Nothing of the write is left behind: no temp file next to the one an agent reads.
        let mut kept = tokio::fs::read_dir(&media_dir).await.unwrap();
        let mut names = Vec::new();
        while let Ok(Some(e)) = kept.next_entry().await {
            names.push(e.file_name().to_string_lossy().into_owned());
        }
        assert_eq!(names, vec!["1700000000000-IMG-2026-11-03.jpg".to_string()]);
    }

    #[tokio::test]
    async fn a_name_that_could_leave_the_directory_never_does() {
        let dir = tempfile::tempdir().unwrap();
        let media_dir = dir.path().join("media");
        for name in ["../../etc/passwd", "/etc/shadow", "..", "a/b/c.jpg", ""] {
            let m = media(b"bytes", name);
            let saved = save_media_for_agents(&media_dir, 1, &m).await.unwrap();
            assert_eq!(
                saved.parent(),
                Some(media_dir.as_path()),
                "{name:?} escaped"
            );
            assert!(saved.exists());
        }
        // The directory itself is created when it is not there yet.
        assert!(media_dir.is_dir());
    }

    #[tokio::test]
    async fn the_media_directory_stays_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let media_dir = dir.path().join("media");
        // Every file is given a known age, oldest first, as soon as it is saved: which one the next prune
        // removes is then a fact about this test rather than about the resolution of the clock.
        let born = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let total = MEDIA_KEEP_CAP + 5;
        for i in 0..=total as i64 {
            let m = media(b"bytes", "photo.jpg");
            let saved = save_media_for_agents(&media_dir, i, &m).await.unwrap();
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&saved)
                .unwrap();
            f.set_modified(born + std::time::Duration::from_secs(i as u64))
                .unwrap();
        }
        let mut entries = tokio::fs::read_dir(&media_dir).await.unwrap();
        let mut names = Vec::new();
        while let Ok(Some(e)) = entries.next_entry().await {
            names.push(e.file_name().to_string_lossy().into_owned());
        }
        assert_eq!(
            names.len(),
            MEDIA_KEEP_CAP,
            "the directory is pruned down to its cap, not merely bounded by it"
        );
        // The oldest went first and the one just saved stayed.
        let oldest = "0-photo.jpg".to_string();
        assert!(!names.contains(&oldest), "the oldest is the one removed");
        let newest = format!("{total}-photo.jpg");
        assert!(names.contains(&newest), "the newest stays: {names:?}");
    }
}
