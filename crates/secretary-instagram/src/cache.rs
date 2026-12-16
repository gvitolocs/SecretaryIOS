//! Disk cache under the service's cache directory, with a size cap.
//!
//! - `json/<key>.json`: upstream JSON bodies with the time they were written (short TTLs).
//! - `media/<key>.<ext>`: proxied images and videos. The extension encodes the content type, so
//!   one file per media item is enough.
//!
//! - `profiles/`: the profile store (`store.rs`), never evicted and measured apart: it is small,
//!   it cannot be deleted to make room, and counting it would let it squeeze the media out.
//!
//! The cap (`INSTAGRAM_CACHE_MAX_BYTES`, default 2 GiB) covers the media and the cached JSON.
//! When a write pushes the total over the cap, the oldest files (by modification time; a cache hit
//! refreshes it) are deleted until the total is at 90 % of the cap. Pinned media (watched
//! accounts, saved items) is never deleted, so `full` says when what must stay is over the cap;
//! every path that frees bytes or unpins media asks for the walk that recomputes it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Names for the temporary files of every writer in this process, so two writers of one file can
/// never rename each other's half-written copy into place (IGB-04).
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A file's own name with a suffix unique to this process and this write.
fn temp_for(path: &Path) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = path.file_name().and_then(|s| s.to_str()).unwrap_or("tmp");
    path.with_file_name(format!("{base}.tmp.{}.{n}", std::process::id()))
}

/// A new temporary file for `path`, readable only by the owner, refusing a name that is somehow
/// already taken.
fn temp_create(path: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    let tmp = temp_for(path);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let f = o.open(&tmp)?;
    Ok((tmp, f))
}

/// The directory entry a rename made. Without this a crash can undo the rename.
fn sync_dir(dir: &Path) {
    if let Ok(f) = std::fs::File::open(dir) {
        let _ = f.sync_all();
    }
}

/// Writes a whole file so a crash leaves either the old copy or the new one: a uniquely named
/// temporary file, the bytes flushed to the disk, the rename, then the directory flushed.
/// The two flushes are what `durable` buys (about two eMMC barriers): a cache file a later miss
/// recovers does not pay them, and keeps only the atomicity of the rename.
fn write_via_tmp(path: &Path, bytes: &[u8], durable: bool) -> std::io::Result<()> {
    use std::io::Write;
    let (tmp, mut f) = temp_create(path)?;
    let mut r = f.write_all(bytes);
    if r.is_ok() && durable {
        r = f.sync_all();
    }
    drop(f);
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if durable {
        sync_dir(path.parent().unwrap_or(Path::new(".")));
    }
    Ok(())
}

/// Writes a file only the owner may read: a state file, a signing key. Whether it landed is the
/// caller's to report — a watch list that did not persist is not a small thing.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_via_tmp(path, bytes, true)
}

/// The same, for cache files: a write that did not land is only a cache miss later.
pub fn write_atomic(path: &Path, bytes: &[u8]) {
    let _ = write_via_tmp(path, bytes, false);
}

/// A state file that is there but unreadable is not an empty one: its bytes go to
/// `<file>.corrupt-<unix seconds>` where they can still be looked at, and the loss is said.
pub fn quarantine(path: &Path) {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    let kept = path.with_file_name(format!("{name}.corrupt-{}", chrono::Utc::now().timestamp()));
    match std::fs::rename(path, &kept) {
        Ok(()) => {
            tracing::error!(
                file = name,
                kept = %kept.display(),
                "instagram: an unreadable state file is kept aside"
            )
        }
        Err(e) => {
            tracing::error!(
                file = name,
                error = %e,
                "instagram: an unreadable state file could not be kept aside"
            )
        }
    }
}

/// Reads a state file into `T`. `T::default()` when the file simply is not there — a clean first
/// start, not damage — and `Err` when it is there but is not the JSON it should be: the bytes are
/// kept aside first, and the caller refuses to run rather than replace the owner's state with
/// nothing (IGB-04).
pub fn read_state<T: DeserializeOwned + Default>(path: &Path, what: &str) -> std::io::Result<T> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e),
    };
    match serde_json::from_slice(&bytes) {
        Ok(v) => Ok(v),
        Err(e) => {
            tracing::error!(
                what,
                error = %e,
                file = %path.display(),
                "instagram: this state file cannot be read, and the service will not start on an empty one"
            );
            quarantine(path);
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unreadable state file",
            ))
        }
    }
}

/// A download's half-written file: gone when the guard goes, unless the finished file was moved
/// into its place first. A request the caller gave up on used to leave its `.part` behind (IGB-06).
pub struct PartGuard {
    pub path: PathBuf,
    kept: bool,
}

impl PartGuard {
    pub fn new(path: PathBuf) -> PartGuard {
        PartGuard { path, kept: false }
    }

    /// The file is where it belongs now: nothing left to clean up.
    pub fn disarm(&mut self) {
        self.kept = true;
    }
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        if !self.kept {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// `(extension, content type)` of every media type the service stores.
pub const MEDIA_TYPES: &[(&str, &str)] = &[
    ("jpg", "image/jpeg"),
    ("png", "image/png"),
    ("webp", "image/webp"),
    ("gif", "image/gif"),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
];

pub fn ext_for_ctype(ctype: &str) -> Option<&'static str> {
    let c = ctype
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    MEDIA_TYPES.iter().find(|(_, t)| *t == c).map(|(e, _)| *e)
}

pub fn ctype_for_ext(ext: &str) -> Option<&'static str> {
    MEDIA_TYPES.iter().find(|(e, _)| *e == ext).map(|(_, t)| *t)
}

pub struct DiskCache {
    root: PathBuf,
    max_bytes: u64,
    approx_used: AtomicU64,
    evict_lock: Mutex<()>,
    tmp_counter: AtomicU64,
    /// Media keys eviction must leave alone.
    pinned: Mutex<HashSet<String>>,
    /// Pinned files alone are over the cap: nothing more can be evicted.
    full: AtomicBool,
    /// A disk walk is owed: a write went over the cap, or what must stay became smaller. The
    /// mirror loop answers it on the blocking pool, never on a worker thread (IGB-09).
    needs_evict: AtomicBool,
}

#[derive(Serialize, Deserialize)]
struct Stamped<T> {
    at: i64,
    value: T,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn safe_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64, SystemTime)>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let Ok(md) = e.metadata() else { continue };
        if md.is_dir() {
            walk(&p, out);
        } else {
            out.push((p, md.len(), md.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
        }
    }
}

impl DiskCache {
    pub fn new(root: impl Into<PathBuf>, max_bytes: u64) -> std::io::Result<DiskCache> {
        let root = root.into();
        std::fs::create_dir_all(root.join("json"))?;
        std::fs::create_dir_all(root.join("media"))?;
        let c = DiskCache {
            root,
            max_bytes,
            approx_used: AtomicU64::new(0),
            evict_lock: Mutex::new(()),
            tmp_counter: AtomicU64::new(0),
            pinned: Mutex::new(HashSet::new()),
            full: AtomicBool::new(false),
            needs_evict: AtomicBool::new(false),
        };
        c.sweep_partials();
        c.approx_used.store(c.budget_bytes(), Ordering::Relaxed);
        c.evict_if_needed();
        Ok(c)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Replace the set of media keys eviction must leave alone. What was only kept because an
    /// account was watched can go now, so the walk that finds out is asked for (IGB-08).
    pub fn set_pinned(&self, keys: HashSet<String>) {
        *self.pinned.lock().unwrap_or_else(|e| e.into_inner()) = keys;
        self.needs_evict.store(true, Ordering::Relaxed);
    }

    /// One more media key eviction must leave alone.
    pub fn pin(&self, key: &str) {
        self.pinned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string());
    }

    /// Whether eviction is leaving this media key alone.
    pub fn is_pinned(&self, key: &str) -> bool {
        self.pinned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
    }

    /// Whether the last eviction could not get under the cap (too much is pinned).
    pub fn is_full(&self) -> bool {
        self.full.load(Ordering::Relaxed)
    }

    /// A walk of the cache is owed; the mirror loop takes it from here.
    pub fn request_evict(&self) {
        self.needs_evict.store(true, Ordering::Relaxed);
    }

    /// Whether a walk is owed, taking the request.
    pub fn take_evict(&self) -> bool {
        self.needs_evict.swap(false, Ordering::Relaxed)
    }

    /// Exact size of everything under the root, the profile store included.
    pub fn total_bytes(&self) -> u64 {
        let mut files = Vec::new();
        walk(&self.root, &mut files);
        files.iter().map(|(_, n, _)| *n).sum()
    }

    /// What counts against the cap: the media and the cached JSON. The store is never evictable,
    /// so counting it would only squeeze media out of the cache (IGB-09).
    pub fn budget_bytes(&self) -> u64 {
        let mut files = Vec::new();
        walk(&self.root.join("media"), &mut files);
        walk(&self.root.join("json"), &mut files);
        files.iter().map(|(_, n, _)| *n).sum()
    }

    /// Half-written downloads left by a crash.
    fn sweep_partials(&self) {
        let mut files = Vec::new();
        walk(&self.root.join("media"), &mut files);
        for (p, _, _) in files {
            if p.extension().is_some_and(|e| e == "part") {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    /// Deletes the files of `sub` carrying `ext` that are older than `older`. Returns how many went.
    fn remove_older(&self, sub: &str, ext: &str, older: Duration) -> usize {
        let cut = SystemTime::now()
            .checked_sub(older)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let mut files = Vec::new();
        walk(&self.root.join(sub), &mut files);
        let mut gone = 0;
        for (p, _, m) in files {
            if p.extension().is_some_and(|e| e == ext)
                && m <= cut
                && std::fs::remove_file(&p).is_ok()
            {
                gone += 1;
            }
        }
        gone
    }

    /// The periodic tidy-up, for the mirror loop's blocking thread: downloads abandoned by a
    /// killed or cancelled request, cached JSON no answer would use any more, then the cap. That
    /// last step is what recomputes `full`, so freeing bytes anywhere unfreezes the downloads.
    pub fn sweep(&self, parts_older: Duration, json_older: Duration) -> usize {
        let gone = self.remove_older("media", "part", parts_older)
            + self.remove_older("json", "json", json_older);
        self.evict_if_needed();
        gone
    }

    // ---- JSON ----

    fn json_path(&self, key: &str) -> Option<PathBuf> {
        safe_key(key).then(|| self.root.join("json").join(format!("{key}.json")))
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str, ttl: Duration) -> Option<T> {
        let bytes = std::fs::read(self.json_path(key)?).ok()?;
        let s: Stamped<T> = serde_json::from_slice(&bytes).ok()?;
        (now() - s.at <= ttl.as_secs() as i64).then_some(s.value)
    }

    pub fn put<T: Serialize>(&self, key: &str, value: &T) {
        self.put_aged(key, value, Duration::ZERO);
    }

    /// `put`, stamped `age` ago (tests: an entry written by an earlier visit or warmer pass).
    pub fn put_aged<T: Serialize>(&self, key: &str, value: &T, age: Duration) {
        let Some(path) = self.json_path(key) else {
            return;
        };
        let at = now() - age.as_secs() as i64;
        if let Ok(bytes) = serde_json::to_vec(&Stamped { at, value }) {
            write_atomic(&path, &bytes);
            self.account(bytes.len() as u64);
        }
    }

    // ---- media ----

    /// Whether a media file is on disk (its age stays).
    pub fn has_media(&self, key: &str) -> bool {
        safe_key(key)
            && MEDIA_TYPES.iter().any(|(ext, _)| {
                self.root
                    .join("media")
                    .join(format!("{key}.{ext}"))
                    .is_file()
            })
    }

    /// Path of a cached media file, refreshing its age. `None` when it isn't cached.
    pub fn find_media(&self, key: &str) -> Option<(PathBuf, &'static str)> {
        if !safe_key(key) {
            return None;
        }
        for (ext, ctype) in MEDIA_TYPES {
            let p = self.root.join("media").join(format!("{key}.{ext}"));
            if p.is_file() {
                touch(&p);
                return Some((p, ctype));
            }
        }
        None
    }

    /// A fresh temporary file path for a download of `key` (not counted until committed).
    pub fn tmp_media(&self, key: &str) -> PathBuf {
        let n = self.tmp_counter.fetch_add(1, Ordering::Relaxed);
        self.root
            .join("media")
            .join(format!("{key}.{}.{n}.part", std::process::id()))
    }

    /// Move a finished download into place and enforce the cap.
    pub fn commit_media(&self, tmp: &Path, key: &str, ext: &str) -> std::io::Result<PathBuf> {
        let dest = self.root.join("media").join(format!("{key}.{ext}"));
        let len = std::fs::metadata(tmp)?.len();
        std::fs::rename(tmp, &dest)?;
        self.account(len);
        Ok(dest)
    }

    fn account(&self, added: u64) {
        let used = self.approx_used.fetch_add(added, Ordering::Relaxed) + added;
        if used > self.max_bytes {
            // The cap holds before the next file lands, so this one walk stays here; the sweeps
            // that nothing waits on go to the blocking pool.
            self.needs_evict.store(true, Ordering::Relaxed);
            self.evict_if_needed();
        }
    }

    /// Delete the oldest files of the budget until the total is at 90 % of the cap. Returns how
    /// many went. Only the media and the cached JSON are walked: the store cannot be evicted, and
    /// counting it would say `full` while there is room for media.
    pub fn evict_if_needed(&self) -> usize {
        let _g = self.evict_lock.lock().unwrap_or_else(|e| e.into_inner());
        // This walk is the walk that was owed, so the mirror is not asked for it again.
        self.needs_evict.store(false, Ordering::Relaxed);
        let mut files = Vec::new();
        walk(&self.root.join("media"), &mut files);
        walk(&self.root.join("json"), &mut files);
        let mut total: u64 = files.iter().map(|(_, n, _)| *n).sum();
        if total <= self.max_bytes {
            self.full.store(false, Ordering::Relaxed);
            self.approx_used.store(total, Ordering::Relaxed);
            return 0;
        }
        let target = self.max_bytes / 10 * 9;
        let pinned = self
            .pinned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        files.sort_by_key(|(_, _, m)| *m);
        let mut removed = 0;
        for (p, n, _) in files {
            if total <= target {
                break;
            }
            // Never delete a download that is still being written, or a file that must stay.
            if p.extension().is_some_and(|e| e == "part")
                || p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| pinned.contains(s))
            {
                continue;
            }
            if std::fs::remove_file(&p).is_ok() {
                total = total.saturating_sub(n);
                removed += 1;
            }
        }
        let full = total > self.max_bytes;
        if full && !self.full.load(Ordering::Relaxed) {
            tracing::warn!(
                total,
                cap = self.max_bytes,
                "instagram cache: what must stay is over the cap; downloads pause"
            );
        }
        self.full.store(full, Ordering::Relaxed);
        self.approx_used.store(total, Ordering::Relaxed);
        removed
    }
}

fn touch(p: &Path) {
    if let Ok(f) = std::fs::OpenOptions::new().append(true).open(p) {
        let _ = f.set_modified(SystemTime::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_media(c: &DiskCache, key: &str, n: usize) {
        let tmp = c.tmp_media(key);
        std::fs::write(&tmp, vec![1u8; n]).unwrap();
        c.commit_media(&tmp, key, "jpg").unwrap();
    }

    #[test]
    fn evicts_oldest_first_when_over_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let c = DiskCache::new(dir.path(), 3_000).unwrap();
        put_media(&c, "a", 1_000);
        std::thread::sleep(Duration::from_millis(20));
        put_media(&c, "b", 1_000);
        std::thread::sleep(Duration::from_millis(20));
        put_media(&c, "c", 1_000);
        assert!(
            c.find_media("a").is_some(),
            "exactly at the cap: nothing evicted"
        );
        std::thread::sleep(Duration::from_millis(20));
        put_media(&c, "d", 1_000); // 4000 > 3000: evict down to 2700 -> drops the two oldest
        assert!(c.total_bytes() <= 3_000);
        assert!(c.find_media("d").is_some());
        assert!(c.find_media("b").is_none());
    }

    #[test]
    fn a_hit_refreshes_the_age() {
        let dir = tempfile::tempdir().unwrap();
        let c = DiskCache::new(dir.path(), 2_500).unwrap();
        put_media(&c, "old", 1_000);
        std::thread::sleep(Duration::from_millis(30));
        put_media(&c, "mid", 1_000);
        std::thread::sleep(Duration::from_millis(30));
        assert!(c.find_media("old").is_some()); // touch: now the newest
        std::thread::sleep(Duration::from_millis(30));
        put_media(&c, "new", 1_000);
        assert!(c.find_media("old").is_some());
        assert!(c.find_media("mid").is_none());
    }

    #[test]
    fn pinned_media_and_the_profile_store_are_never_evicted() {
        let dir = tempfile::tempdir().unwrap();
        let c = DiskCache::new(dir.path(), 3_000).unwrap();
        std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
        std::fs::write(dir.path().join("profiles/doc.json"), vec![b'x'; 200]).unwrap();
        c.set_pinned(HashSet::from(["keep".to_string()]));
        put_media(&c, "keep", 1_000);
        std::thread::sleep(Duration::from_millis(20));
        put_media(&c, "b", 1_000);
        std::thread::sleep(Duration::from_millis(20));
        put_media(&c, "c", 1_000);
        std::thread::sleep(Duration::from_millis(20));
        put_media(&c, "d", 1_000);
        assert!(c.has_media("keep"), "the oldest file, but pinned");
        assert!(!c.has_media("b"));
        assert!(dir.path().join("profiles/doc.json").exists());
        assert!(!c.is_full());
        // Only pinned files left and still over the cap: said, and nothing is deleted.
        let all = ["keep", "d", "e", "f"];
        c.set_pinned(all.iter().map(|k| k.to_string()).collect());
        put_media(&c, "e", 1_000);
        put_media(&c, "f", 1_000);
        assert!(all.iter().all(|k| c.has_media(k)));
        assert!(c.is_full());
    }

    #[test]
    fn json_entries_expire() {
        let dir = tempfile::tempdir().unwrap();
        let c = DiskCache::new(dir.path(), 1 << 20).unwrap();
        c.put("k", &"v".to_string());
        assert_eq!(
            c.get::<String>("k", Duration::from_secs(60)),
            Some("v".into())
        );
        assert_eq!(c.get::<String>("nope", Duration::from_secs(60)), None);
        assert_eq!(c.get::<String>("../x", Duration::from_secs(60)), None);
    }

    #[test]
    fn startup_removes_partials_and_trims_to_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        {
            let c = DiskCache::new(dir.path(), 10_000).unwrap();
            put_media(&c, "x", 4_000);
            put_media(&c, "y", 4_000);
            let part = dir.path().join("media/zzz.1.0.part");
            std::fs::write(&part, b"half").unwrap();
        }
        let c = DiskCache::new(dir.path(), 5_000).unwrap();
        assert!(!dir.path().join("media/zzz.1.0.part").exists());
        assert!(c.total_bytes() <= 5_000);
    }

    /// Two writers of one file, and the name each writes through: one name for both is one
    /// clobbered file, and the loser's rename would put the winner's bytes where the loser's were.
    #[test]
    fn one_writer_gets_one_temporary_name() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        let a = temp_for(&p);
        let b = temp_for(&p);
        assert_ne!(a, b, "the same name twice is the same file twice");
        let mine = format!("watch.json.tmp.{}.", std::process::id());
        assert!(a.file_name().unwrap().to_str().unwrap().starts_with(&mine));
        // Both writers land, and nothing of theirs is left to be found again.
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let p = p.clone();
                std::thread::spawn(move || {
                    let bytes = vec![b'0' + i; 4_000];
                    write_private_atomic(&p, &bytes).unwrap();
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(bytes.len(), 4_000, "a whole file, not a mix of two");
        assert!(
            bytes.iter().all(|b| *b == bytes[0]),
            "one writer's bytes, not a splice"
        );
        let left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["watch.json".to_string()]);
    }

    fn age(path: &Path, d: Duration) {
        let mut opts = std::fs::OpenOptions::new();
        let f = opts.append(true).open(path).unwrap();
        f.set_modified(SystemTime::now() - d).unwrap();
    }

    /// The cap is about the media. A store that outgrew it would say "full" forever and stop every
    /// download for files eviction is never allowed to delete (IGB-09), and cached JSON nobody
    /// will answer from again has no business sitting there (IGB-08).
    #[test]
    fn expired_json_is_swept_and_the_store_does_not_consume_the_media_budget() {
        let dir = tempfile::tempdir().unwrap();
        let c = DiskCache::new(dir.path(), 5_000).unwrap();
        std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
        let doc = dir.path().join("profiles/doc.json");
        std::fs::write(&doc, vec![b'x'; 4_000]).unwrap();
        let day = Duration::from_secs(24 * 3600);
        c.put_aged(&"old".to_string(), &"{}".to_string(), 3 * day);
        age(&dir.path().join("json/old.json"), 3 * day);
        c.put("fresh", &"{}".to_string());
        put_media(&c, "m", 1_000);
        assert!(
            c.budget_bytes() < 2_000,
            "the store is not part of the media's budget"
        );
        assert!(c.total_bytes() > 5_000, "but it is still on the disk");
        assert!(!c.is_full(), "the store alone fills nothing");
        assert_eq!(c.sweep(Duration::from_secs(600), day), 1);
        assert!(!dir.path().join("json/old.json").exists());
        assert!(dir.path().join("json/fresh.json").exists());
        assert!(doc.exists(), "the store is nobody to evict");
        assert!(c.has_media("m"));
        assert!(!c.take_evict(), "the sweep settled what it found");
    }

    /// `full` stops the warmer, so it has to go when there is room again — not only the next time
    /// something is written (IGB-08).
    #[test]
    fn full_flag_clears_after_space_is_freed() {
        let dir = tempfile::tempdir().unwrap();
        let c = DiskCache::new(dir.path(), 2_000).unwrap();
        let all: HashSet<String> = ["a", "b", "c"].iter().map(|k| k.to_string()).collect();
        c.set_pinned(all);
        for k in ["a", "b", "c"] {
            put_media(&c, k, 1_000);
        }
        assert!(c.is_full(), "3000 of pinned files under a 2000 cap");
        // The account was unwatched: what was kept for it can go.
        c.set_pinned(HashSet::from(["a".to_string()]));
        assert!(c.take_evict(), "unpinning asks for the walk");
        assert!(c.is_full(), "only the walk clears it");
        c.sweep(Duration::from_secs(600), Duration::from_secs(3600));
        assert!(!c.is_full());
        assert!(c.budget_bytes() <= 2_000);
        assert!(c.has_media("a"), "what must still stay, stays");
    }
}
