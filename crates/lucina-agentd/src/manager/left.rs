//! `GET /left` and `lagent left`: one fast view of every unfinished worktree and registered
//! workspace, with its git state, its newest agent (how it ended in one word), and the exact
//! command that goes on with it.
//!
//! Speed & freshness:
//! - Filtering (`--repo`, `--mine`, `--lead`) runs before asking git, so git is never spawned
//!   for rows that do not match.
//! - Answers wait at most [`ANSWER_BUDGET`] (1.5 s) unless `wait=true` (`--wait`). Anything
//!   not read in time returns its last known reading with `readAgeSecs` (or `reading` if never
//!   read), while its git read continues in the background (at most one read per worktree at a
//!   time).
//! - Last known readings are persisted atomically to `<state dir>/left-cache.json` at most
//!   once in [`SAVE_EVERY`] (10 s); an unreadable or corrupt file becomes an empty cache.
//! - A background refresher runs after daemon start and at most every [`BG_REFRESH_EVERY`]
//!   (5 min) while `GET /left` was used within the last day, with at most [`BG_CONCURRENT_GIT`]
//!   (4) low-priority (`nice 19`, `ionice -c 3`) git processes, ordering recently used agent
//!   worktrees first and worktrees taking over 1 s last.
//! - Non-git and broken `.git` directories are omitted without `--all` and counted in the
//!   last line (`noGitCount`, `brokenCount`); `--all` lists them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::stream::{self, StreamExt};
use lucina_agents::ids::{parse_id, Kind};
use lucina_agents::workspace::WorkspaceRecord;
use lucina_agents::AgentStatus;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::{mpsc, Notify, Semaphore};

use super::handoff::{CONTINUED_ON_LABEL, HANDOFF_LABEL};
use super::resume::{classify_last_turn_parts, LastTurnOutcome};
use super::Manager;
use crate::trunks;

/// Most foreground git subprocesses allowed in flight at once.
pub const MAX_CONCURRENT_GIT: usize = 16;
/// Most background refresh git subprocesses allowed in flight at once.
pub const BG_CONCURRENT_GIT: usize = 4;
/// Hard timeout for every git subprocess.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(3);
/// Maximum time `GET /left` waits before returning cached readings (unless `wait=true`).
pub const ANSWER_BUDGET: Duration = Duration::from_millis(1500);
/// Minimum interval between writes of the persistent cache file.
pub const SAVE_EVERY: Duration = Duration::from_secs(10);
/// Background refresh cadence when `GET /left` was used recently.
pub const BG_REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);
/// How long after the last `GET /left` call background refreshes keep running.
pub const BG_ACTIVE_WINDOW_SECS: i64 = 24 * 3600;
/// Worktrees whose last git read took longer than this run last in refreshes.
pub const SLOW_MS: u64 = 1000;
/// Filename inside the daemon state directory.
pub const CACHE_FILE: &str = "left-cache.json";
/// Disk cache format version (v2 stores only the head commit's `Lead:` trailer(s)).
const CACHE_VERSION: u32 = 2;
/// Error label shown when a worktree's git cannot be read or times out.
pub const GIT_NO_ANSWER: &str = "git: no answer";
/// Maximum distinct `Lead:` trailer values stored per worktree.
const MAX_LEADS: usize = 8;

/// Query parameters for `GET /left`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LeftQuery {
    /// Keep only worktrees matching this lead code (from run id, branch/dir prefix, or cached `Lead:` trailer).
    pub lead: Option<String>,
    /// Keep only worktrees in this repository (case-insensitive).
    pub repo: Option<String>,
    /// Keep only worktrees belonging to this session (`--mine`).
    pub session: Option<String>,
    /// Include merged and clean worktrees, directories without `.git`, and broken `.git` dirs.
    pub all: Option<bool>,
    /// Wait for every matching worktree to finish reading instead of returning after 1.5 s.
    pub wait: Option<bool>,
}

/// How a worktree's newest agent stands or ended, in one word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentEnd {
    Running,
    Quota,
    Refused,
    Error,
    Stopped,
    Done,
    None,
}

impl AgentEnd {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentEnd::Running => "running",
            AgentEnd::Quota => "quota",
            AgentEnd::Refused => "refused",
            AgentEnd::Error => "error",
            AgentEnd::Stopped => "stopped",
            AgentEnd::Done => "done",
            AgentEnd::None => "none",
        }
    }

    /// True for states where an agent stopped before finishing its task.
    pub fn is_cut_off(self) -> bool {
        matches!(
            self,
            AgentEnd::Quota | AgentEnd::Refused | AgentEnd::Error | AgentEnd::Stopped
        )
    }
}

/// Summary of the newest agent associated with a worktree/workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeftAgent {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub provider: String,
    pub end: AgentEnd,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// One row of `lagent left` / `GET /left`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeftRow {
    pub repo: String,
    pub name: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_age_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_age: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncommitted: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trunk: Option<String>,
    pub merged: bool,
    /// Age in seconds of the reading when served from the last known cache entry instead of a fresh read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_age_secs: Option<u64>,
    /// True when this worktree is still being read in the background (either never read yet or stale).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reading: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_error: Option<String>,
    pub leads: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<LeftAgent>,
    pub agent_end: AgentEnd,
    pub next: String,
    /// Ordering bucket: 0 cut off + dirty, 1 cut off, 2 finished not merged, 3 rest, 4 merged & clean.
    pub rank: u8,
}

/// Response of `GET /left`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeftReport {
    pub rows: Vec<LeftRow>,
    pub merged_clean_count: usize,
    pub no_git_count: usize,
    pub broken_count: usize,
    pub total_count: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub elapsed_ms: u64,
}

/// Serializable file timestamp (seconds + nanos since UNIX_EPOCH).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct StampTime {
    secs: i64,
    nanos: u32,
}

impl StampTime {
    fn from_system(t: SystemTime) -> Option<Self> {
        match t.duration_since(UNIX_EPOCH) {
            Ok(d) => Some(StampTime {
                secs: d.as_secs() as i64,
                nanos: d.subsec_nanos(),
            }),
            Err(e) => {
                let d = e.duration();
                Some(StampTime {
                    secs: -(d.as_secs() as i64),
                    nanos: d.subsec_nanos(),
                })
            }
        }
    }
}

/// Lightweight fingerprint for a git metadata file (mtime + size + optional short text).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileStamp {
    mtime: Option<StampTime>,
    len: Option<u64>,
    text: Option<String>,
}

/// The full cache key for everything derived from HEAD/refs/commits of one worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WorktreeStamp {
    head: FileStamp,
    index: FileStamp,
    branch_ref: FileStamp,
    packed_refs: FileStamp,
    trunk_ref: FileStamp,
    base_ref: Option<String>,
}

/// Cached commit/branch facts AND last known full reading for one worktree.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedGit {
    stamp: WorktreeStamp,
    branch: Option<String>,
    head_short: Option<String>,
    head_ts: Option<i64>,
    ahead: Option<usize>,
    trunk_ref: Option<String>,
    trailer_leads: Vec<String>,
    #[serde(default)]
    uncommitted: Option<usize>,
    #[serde(default)]
    read_at_unix: Option<i64>,
    #[serde(default)]
    last_duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedTrunk {
    config_mtime: Option<StampTime>,
    origin_head: FileStamp,
    packed_refs: FileStamp,
    main_head: FileStamp,
    base_ref: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiskCache {
    version: u32,
    #[serde(default)]
    entries: HashMap<String, CachedGit>,
    #[serde(default)]
    trunks: HashMap<String, CachedTrunk>,
    #[serde(default)]
    last_used_unix: Option<i64>,
}

/// Number of tail timeline rows read for an unloaded agent when determining its last turn outcome.
const OUTCOME_TAIL_ROWS: usize = 32;

struct CacheState {
    entries: HashMap<PathBuf, CachedGit>,
    trunks: HashMap<PathBuf, CachedTrunk>,
    canon_cache: HashMap<PathBuf, PathBuf>,
    outcome_cache: HashMap<String, (AgentStatus, u64, AgentEnd)>,
    last_used_unix: Option<i64>,
    dirty: bool,
    last_saved: Option<Instant>,
}

/// Persistent in-memory + throttled atomic disk cache kept on the daemon's `Inner`.
#[derive(Clone)]
pub(super) struct Cache {
    file: Option<PathBuf>,
    state: Arc<Mutex<CacheState>>,
    in_flight: Arc<Mutex<HashSet<PathBuf>>>,
    read_done: Arc<Notify>,
    fg_sem: Arc<Semaphore>,
    trunk_sem: Arc<Semaphore>,
    bg_sem: Arc<Semaphore>,
}

impl Default for Cache {
    fn default() -> Self {
        Cache::open(None)
    }
}

/// Guard that releases a worktree's in-flight lock and notifies `--wait` callers on drop.
struct ReadGuard {
    cache: Cache,
    path: PathBuf,
}

impl Drop for ReadGuard {
    fn drop(&mut self) {
        self.cache
            .in_flight
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.path);
        self.cache.read_done.notify_waiters();
    }
}

impl Cache {
    /// Load `<file>` if present and valid; any missing/corrupt/unreadable file starts empty.
    pub(super) fn open(file: Option<PathBuf>) -> Self {
        let mut state = CacheState {
            entries: HashMap::new(),
            trunks: HashMap::new(),
            canon_cache: HashMap::new(),
            outcome_cache: HashMap::new(),
            last_used_unix: None,
            dirty: false,
            last_saved: None,
        };
        if let Some(ref p) = file {
            if let Ok(bytes) = std::fs::read(p) {
                match serde_json::from_slice::<DiskCache>(&bytes) {
                    Ok(disk) if disk.version == CACHE_VERSION => {
                        state.entries = disk
                            .entries
                            .into_iter()
                            .map(|(k, v)| (PathBuf::from(k), v))
                            .collect();
                        state.trunks = disk
                            .trunks
                            .into_iter()
                            .map(|(k, v)| (PathBuf::from(k), v))
                            .collect();
                        state.last_used_unix = disk.last_used_unix;
                    }
                    Ok(disk) => {
                        tracing::warn!(
                            path = %p.display(),
                            version = disk.version,
                            "left cache version mismatch; starting empty"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            path = %p.display(),
                            error = %e,
                            "left cache unreadable; starting empty"
                        );
                    }
                }
            }
        }
        Cache {
            file,
            state: Arc::new(Mutex::new(state)),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            read_done: Arc::new(Notify::new()),
            fg_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_GIT)),
            trunk_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_GIT)),
            bg_sem: Arc::new(Semaphore::new(BG_CONCURRENT_GIT)),
        }
    }

    fn canon_cached(&self, path: &Path) -> PathBuf {
        {
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(c) = st.canon_cache.get(path) {
                return c.clone();
            }
        }
        let canon = canon_or_raw(path);
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.canon_cache.len() > 8192 {
            st.canon_cache.clear();
        }
        st.canon_cache.insert(path.to_path_buf(), canon.clone());
        canon
    }

    fn get_cached_outcome(
        &self,
        id: &str,
        status: AgentStatus,
        durable_seq: u64,
    ) -> Option<AgentEnd> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let &(s, seq, end) = st.outcome_cache.get(id)?;
        (s == status && seq == durable_seq).then_some(end)
    }

    fn put_cached_outcome(&self, id: String, status: AgentStatus, durable_seq: u64, end: AgentEnd) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.outcome_cache.len() > 8192 {
            st.outcome_cache.clear();
        }
        st.outcome_cache.insert(id, (status, durable_seq, end));
    }

    fn mark_used(&self, now_unix: i64) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.last_used_unix != Some(now_unix) {
            st.last_used_unix = Some(now_unix);
            st.dirty = true;
        }
    }

    fn used_within(&self, now_unix: i64, window_secs: i64) -> bool {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.last_used_unix
            .is_some_and(|ts| now_unix.saturating_sub(ts) <= window_secs)
    }

    fn get_any_entry(&self, path: &Path) -> Option<CachedGit> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.entries.get(path).cloned()
    }

    fn get_matching_entry(&self, path: &Path, stamp: &WorktreeStamp) -> Option<CachedGit> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let entry = st.entries.get(path)?;
        if &entry.stamp == stamp {
            Some(entry.clone())
        } else {
            None
        }
    }

    fn put_entry(&self, path: PathBuf, entry: CachedGit) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.entries.insert(path, entry);
        st.dirty = true;
    }

    fn retain_entries(&self, alive: &HashSet<PathBuf>) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.entries.len();
        st.entries.retain(|k, _| alive.contains(k));
        if st.entries.len() != before {
            st.dirty = true;
        }
    }

    fn get_trunk(
        &self,
        common_dir: &Path,
        cfg_m: Option<StampTime>,
        origin_head: &FileStamp,
        packed: &FileStamp,
        main_head: &FileStamp,
    ) -> Option<String> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let entry = st.trunks.get(common_dir)?;
        if entry.config_mtime == cfg_m
            && &entry.origin_head == origin_head
            && &entry.packed_refs == packed
            && &entry.main_head == main_head
        {
            Some(entry.base_ref.clone())
        } else {
            None
        }
    }

    fn put_trunk(&self, common_dir: PathBuf, entry: CachedTrunk) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.trunks.insert(common_dir, entry);
        st.dirty = true;
    }

    /// Try to claim the single in-flight reading slot for `path`.
    fn try_begin_read(&self, path: &Path) -> Option<ReadGuard> {
        let mut set = self.in_flight.lock().unwrap_or_else(|p| p.into_inner());
        if set.insert(path.to_path_buf()) {
            Some(ReadGuard {
                cache: self.clone(),
                path: path.to_path_buf(),
            })
        } else {
            None
        }
    }

    fn is_in_flight(&self, path: &Path) -> bool {
        self.in_flight
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(path)
    }

    /// Atomically persist the cache file if dirty and at least [`SAVE_EVERY`] passed (or `force`).
    fn maybe_save(&self, force: bool) -> bool {
        let Some(ref file) = self.file else {
            return false;
        };
        let payload = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if !st.dirty {
                return false;
            }
            if !force && st.last_saved.is_some_and(|t| t.elapsed() < SAVE_EVERY) {
                return false;
            }
            let disk = DiskCache {
                version: CACHE_VERSION,
                entries: st
                    .entries
                    .iter()
                    .map(|(k, v)| (k.display().to_string(), v.clone()))
                    .collect(),
                trunks: st
                    .trunks
                    .iter()
                    .map(|(k, v)| (k.display().to_string(), v.clone()))
                    .collect(),
                last_used_unix: st.last_used_unix,
            };
            let Ok(bytes) = serde_json::to_vec(&disk) else {
                return false;
            };
            st.dirty = false;
            st.last_saved = Some(Instant::now());
            bytes
        };
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = file.with_extension(format!("json.tmp.{}", std::process::id()));
        if std::fs::write(&tmp, &payload).is_ok() && std::fs::rename(&tmp, file).is_ok() {
            true
        } else {
            let _ = std::fs::remove_file(&tmp);
            // Put dirty back so the next save retries.
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.dirty = true;
            false
        }
    }
}

/// Resolved `.git` directory and common dir for a worktree (zero subprocesses).
#[derive(Debug, Clone)]
struct GitDirs {
    git_dir: PathBuf,
    common_dir: PathBuf,
}

#[derive(Debug, Clone)]
enum DirKind {
    Ok(GitDirs),
    /// Directory has no `.git` entry at all.
    NoGit,
    /// Directory has a `.git` entry that is unreadable, malformed, or points to a missing gitdir.
    Broken,
}

fn classify_git_dirs(worktree: &Path) -> DirKind {
    if !worktree.is_dir() {
        return DirKind::Broken;
    }
    let dot_git = worktree.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
        return DirKind::NoGit;
    };
    let git_dir = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let Ok(content) = std::fs::read_to_string(&dot_git) else {
            return DirKind::Broken;
        };
        let Some(first) = content.lines().next().map(str::trim) else {
            return DirKind::Broken;
        };
        let Some(raw) = first.strip_prefix("gitdir:").map(str::trim) else {
            return DirKind::Broken;
        };
        if raw.is_empty() {
            return DirKind::Broken;
        }
        let p = Path::new(raw);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            worktree.join(p)
        }
    } else {
        return DirKind::Broken;
    };
    if !git_dir.is_dir() {
        return DirKind::Broken;
    }
    let common_file = git_dir.join("commondir");
    let common_dir = if common_file.is_file() {
        let Ok(raw) = std::fs::read_to_string(&common_file) else {
            return DirKind::Broken;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            git_dir.clone()
        } else {
            let p = Path::new(trimmed);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                git_dir.join(p)
            }
        }
    } else {
        git_dir.clone()
    };
    if !common_dir.is_dir() {
        return DirKind::Broken;
    }
    DirKind::Ok(GitDirs {
        git_dir,
        common_dir,
    })
}

fn stat_file(path: &Path, read_text: bool) -> FileStamp {
    let Ok(meta) = std::fs::metadata(path) else {
        return FileStamp {
            mtime: None,
            len: None,
            text: None,
        };
    };
    let text = if read_text && meta.len() <= 512 {
        std::fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_string())
    } else {
        None
    };
    FileStamp {
        mtime: meta.modified().ok().and_then(StampTime::from_system),
        len: Some(meta.len()),
        text,
    }
}

fn parse_head_branch(head_text: Option<&str>) -> Option<String> {
    let t = head_text?.trim();
    let b = t.strip_prefix("ref: refs/heads/")?.trim();
    (!b.is_empty()).then(|| b.to_string())
}

fn fast_branch_from_dirs(dirs: &GitDirs) -> Option<String> {
    let text = std::fs::read_to_string(dirs.git_dir.join("HEAD")).ok()?;
    parse_head_branch(Some(&text))
}

fn ref_path_for(common_dir: &Path, ref_name: &str) -> PathBuf {
    if ref_name.starts_with("refs/") {
        common_dir.join(ref_name)
    } else if let Some(rest) = ref_name.strip_prefix("origin/") {
        common_dir.join("refs/remotes/origin").join(rest)
    } else {
        common_dir.join("refs/heads").join(ref_name)
    }
}

fn full_ref_name(short: &str) -> String {
    if short.starts_with("refs/") {
        short.to_string()
    } else if let Some(rest) = short.strip_prefix("origin/") {
        format!("refs/remotes/origin/{rest}")
    } else {
        format!("refs/heads/{short}")
    }
}

/// Check whether `short_ref` exists either as a loose ref file or inside `packed-refs`.
fn ref_exists_in_common(common_dir: &Path, short_ref: &str) -> bool {
    if ref_path_for(common_dir, short_ref).is_file() {
        return true;
    }
    let full = full_ref_name(short_ref);
    let Ok(packed) = std::fs::read_to_string(common_dir.join("packed-refs")) else {
        return false;
    };
    packed.lines().any(|line| {
        if line.starts_with('#') || line.starts_with('^') {
            return false;
        }
        line.split_whitespace().nth(1) == Some(full.as_str())
    })
}

fn repo_root_from_common(common_dir: &Path) -> PathBuf {
    let canon = std::fs::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf());
    if canon.file_name().is_some_and(|n| n == ".git") {
        canon.parent().map(Path::to_path_buf).unwrap_or(canon)
    } else {
        canon
    }
}

/// Resolve the trunk base ref for a repo's common dir, caching across worktrees and restarts.
///
/// When `trunks::resolve` returns a ref that does not exist (no `origin/main` and no
/// `origin/HEAD`, e.g. `LucinaEngine`), fall back inside `left.rs` to the upstream of the
/// checked-out branch of the main checkout (or `origin/<branch>` / `<branch>` if no upstream
/// tracking config is set).
async fn resolve_trunk_cached(
    cache: &Cache,
    common_dir: &Path,
    low_priority: bool,
) -> Option<String> {
    let cfg_m = std::fs::metadata(common_dir.join("config"))
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(StampTime::from_system);
    let origin_head = stat_file(&common_dir.join("refs/remotes/origin/HEAD"), true);
    let packed = stat_file(&common_dir.join("packed-refs"), false);
    let main_head = stat_file(&common_dir.join("HEAD"), true);
    if let Some(cached) = cache.get_trunk(common_dir, cfg_m, &origin_head, &packed, &main_head) {
        return Some(cached);
    }
    let root = repo_root_from_common(common_dir);
    let root_for_resolve = root.clone();
    let resolved = tokio::time::timeout(
        GIT_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            trunks::resolve(&root_for_resolve).map(|t| t.base_ref())
        }),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .flatten();

    let mut chosen = resolved.filter(|r| ref_exists_in_common(common_dir, r));

    // Fallback when there is no origin/main and no origin/HEAD (e.g. LucinaEngine):
    // use the upstream of the main checkout's checked-out branch.
    if chosen.is_none() {
        let main_branch = parse_head_branch(main_head.text.as_deref());
        if let Some(ref br) = main_branch {
            let upstream_arg = format!("{br}@{{upstream}}");
            if let Some(up) = run_git(
                &root,
                &[
                    "rev-parse",
                    "--abbrev-ref",
                    "--symbolic-full-name",
                    &upstream_arg,
                ],
                low_priority,
            )
            .await
            {
                let up = up.trim();
                if !up.is_empty() {
                    chosen = Some(up.to_string());
                }
            }
            if chosen.is_none() {
                let origin_br = format!("origin/{br}");
                if ref_exists_in_common(common_dir, &origin_br) {
                    chosen = Some(origin_br);
                } else if ref_exists_in_common(common_dir, br) {
                    chosen = Some(br.clone());
                }
            }
        }
    }

    if chosen.is_none() {
        if let Some(t) = origin_head
            .text
            .as_deref()
            .and_then(|s| s.strip_prefix("ref: refs/remotes/"))
        {
            chosen = Some(t.trim().to_string());
        } else {
            for candidate in ["origin/main", "origin/master", "main", "master"] {
                if ref_exists_in_common(common_dir, candidate) {
                    chosen = Some(candidate.to_string());
                    break;
                }
            }
        }
    }

    if let Some(ref base_ref) = chosen {
        cache.put_trunk(
            common_dir.to_path_buf(),
            CachedTrunk {
                config_mtime: cfg_m,
                origin_head,
                packed_refs: packed,
                main_head,
                base_ref: base_ref.clone(),
            },
        );
    }
    chosen
}

fn build_stamp(dirs: &GitDirs, base_ref: Option<&str>) -> (WorktreeStamp, Option<String>) {
    let head = stat_file(&dirs.git_dir.join("HEAD"), true);
    let index = stat_file(&dirs.git_dir.join("index"), false);
    let branch = parse_head_branch(head.text.as_deref());
    let branch_ref = match &branch {
        Some(b) => stat_file(&dirs.common_dir.join("refs/heads").join(b), true),
        None => FileStamp {
            mtime: None,
            len: None,
            text: None,
        },
    };
    let packed_refs = stat_file(&dirs.common_dir.join("packed-refs"), false);
    let trunk_ref = match base_ref {
        Some(b) => stat_file(&ref_path_for(&dirs.common_dir, b), true),
        None => FileStamp {
            mtime: None,
            len: None,
            text: None,
        },
    };
    (
        WorktreeStamp {
            head,
            index,
            branch_ref,
            packed_refs,
            trunk_ref,
            base_ref: base_ref.map(str::to_string),
        },
        branch,
    )
}

fn low_prio_tools() -> (bool, bool) {
    static TOOLS: OnceLock<(bool, bool)> = OnceLock::new();
    *TOOLS.get_or_init(|| {
        let has_nice = Path::new("/usr/bin/nice").is_file();
        let has_ionice = Path::new("/usr/bin/ionice").is_file();
        (has_nice, has_ionice)
    })
}

/// Run a single git command bounded by [`GIT_TIMEOUT`], returning stdout on exit 0.
/// When `low_priority` is true, run under `nice -n 19` and `ionice -c 3` when installed.
async fn run_git(dir: &Path, args: &[&str], low_priority: bool) -> Option<String> {
    let mut cmd = if low_priority {
        let (has_nice, has_ionice) = low_prio_tools();
        if has_nice {
            let mut c = Command::new("/usr/bin/nice");
            c.args(["-n", "19"]);
            if has_ionice {
                c.args(["/usr/bin/ionice", "-c", "3"]);
            }
            c.arg("git");
            c
        } else if has_ionice {
            let mut c = Command::new("/usr/bin/ionice");
            c.args(["-c", "3", "git"]);
            c
        } else {
            Command::new("git")
        }
    } else {
        Command::new("git")
    };
    cmd.arg("-C")
        .arg(dir)
        .args(["-c", "core.quotePath=false", "-c", "color.ui=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(GIT_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        None
    }
}

/// Extract the first run id (`XX-R123`) in an agent title, normalized to uppercase.
pub fn extract_run_id(title: &str) -> Option<String> {
    for tok in title.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        if tok.is_empty() {
            continue;
        }
        let upper = tok.to_ascii_uppercase();
        if let Some(parsed) = parse_id(&upper) {
            if parsed.kind == Kind::Run {
                return Some(upper);
            }
        }
    }
    None
}

/// Extract the two-letter lead prefix from a branch or directory name like `tc-agent-left` or `la/fix`.
pub fn extract_branch_lead(name: &str) -> Option<String> {
    let b = name.as_bytes();
    if b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1].is_ascii_alphabetic()
        && (b[2] == b'-' || b[2] == b'/')
    {
        Some(name[..2].to_ascii_uppercase())
    } else {
        None
    }
}

/// Extract `Lead:` trailer values from one commit body.
fn parse_commit_leads(body: &str) -> Vec<String> {
    let mut leads = Vec::new();
    for line in body.lines() {
        if let Some(val) = line.strip_prefix("Lead:") {
            let clean: String = val
                .chars()
                .filter(|c| !c.is_ascii_control())
                .collect::<String>()
                .trim()
                .to_ascii_uppercase();
            if !clean.is_empty() && !leads.contains(&clean) && leads.len() < MAX_LEADS {
                leads.push(clean);
            }
        }
    }
    leads
}

/// Parse commit count and distinct `Lead:` trailer values from all commits in
/// `git log --format=%H%x00%B%x1e`.
#[cfg(test)]
fn parse_ahead_and_leads(output: &str) -> (usize, Vec<String>) {
    let mut count = 0usize;
    let mut leads = Vec::new();
    for rec in output.split('\x1e') {
        let trimmed = rec.trim_matches(['\n', '\r']);
        if trimmed.is_empty() {
            continue;
        }
        let Some((hash, body)) = trimmed.split_once('\0') else {
            continue;
        };
        if hash.trim().is_empty() {
            continue;
        }
        count += 1;
        if leads.len() < MAX_LEADS {
            for clean in parse_commit_leads(body) {
                if !leads.contains(&clean) && leads.len() < MAX_LEADS {
                    leads.push(clean);
                }
            }
        }
    }
    (count, leads)
}

/// Parse commit count from `git log --format=%H%x00%B%x1e`, reading `Lead:` trailers
/// ONLY from the first (head) commit. Trailers further back do not count.
fn parse_ahead_and_head_leads(output: &str) -> (usize, Vec<String>) {
    let mut count = 0usize;
    let mut head_leads = Vec::new();
    for rec in output.split('\x1e') {
        let trimmed = rec.trim_matches(['\n', '\r']);
        if trimmed.is_empty() {
            continue;
        }
        let Some((hash, body)) = trimmed.split_once('\0') else {
            continue;
        };
        if hash.trim().is_empty() {
            continue;
        }
        if count == 0 {
            head_leads = parse_commit_leads(body);
        }
        count += 1;
    }
    (count, head_leads)
}

fn agent_end_of_outcome(outcome: &LastTurnOutcome) -> AgentEnd {
    match outcome {
        LastTurnOutcome::Running => AgentEnd::Running,
        LastTurnOutcome::Completed => AgentEnd::Done,
        LastTurnOutcome::Quota(_) => AgentEnd::Quota,
        LastTurnOutcome::Refused(_) => AgentEnd::Refused,
        LastTurnOutcome::Error(_) => AgentEnd::Error,
        LastTurnOutcome::Stopped(_) => AgentEnd::Stopped,
    }
}

/// Classify an agent's status and failure text into one of the seven words:
/// `running`, `quota`, `refused`, `error`, `stopped`, `done`, `none`.
#[cfg(test)]
pub fn classify_agent_end(status: AgentStatus, failure_text: &str) -> AgentEnd {
    match status {
        AgentStatus::Running | AgentStatus::Initializing => AgentEnd::Running,
        AgentStatus::Idle => AgentEnd::Done,
        AgentStatus::Closed => AgentEnd::Stopped,
        AgentStatus::Error => {
            let t = failure_text.to_lowercase();
            // Check refused (403, billing, sign-in) before quota so "billing" lands in refused.
            if [
                "403",
                "forbidden",
                "billing",
                "payment required",
                "402",
                "sign-in",
                "sign in",
                "please sign",
                "logged out",
                "login",
                "log in",
                "failed to authenticate",
                "authentication",
                "unauthoriz",
                "401",
                "credential",
                "api key",
                "permission_error",
            ]
            .iter()
            .any(|k| t.contains(k))
            {
                return AgentEnd::Refused;
            }
            if [
                "quota",
                "rate limit",
                "rate-limit",
                "rate_limit",
                "usage limit",
                "usage_limit",
                "weekly limit",
                "daily limit",
                "monthly limit",
                "hit your limit",
                "too many requests",
                "429",
                "code: quota",
                "insufficient_quota",
                "insufficient credits",
                "out of credits",
                "credits",
                "exhausted",
            ]
            .iter()
            .any(|k| t.contains(k))
            {
                return AgentEnd::Quota;
            }
            if [
                "interrupted",
                "daemon restarted",
                "cancelled",
                "canceled",
                "aborted",
            ]
            .iter()
            .any(|k| t.contains(k))
            {
                return AgentEnd::Stopped;
            }
            AgentEnd::Error
        }
    }
}

/// Format an age in seconds as a compact label (`45s`, `12m`, `3h`, `2d`).
pub fn format_age(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// Compute the ordering bucket and exact `next` command for a row.
pub fn rank_and_next(
    agent_end: AgentEnd,
    agent_id: Option<&str>,
    target: &str,
    uncommitted: Option<usize>,
    ahead: Option<usize>,
    git_error: Option<&str>,
) -> (u8, String, bool) {
    let dirty = uncommitted.unwrap_or(0) > 0;
    let has_ahead = ahead.unwrap_or(0) > 0;
    let merged = ahead == Some(0);
    let merged_and_clean = merged
        && uncommitted == Some(0)
        && git_error.is_none()
        && !agent_end.is_cut_off()
        && agent_end != AgentEnd::Running;

    if agent_end.is_cut_off() {
        let next = match agent_id {
            Some(id) => format!("lagent resume {id}"),
            None => format!("review: lagent workspace diff {target}"),
        };
        let rank = if dirty { 0 } else { 1 };
        return (rank, next, false);
    }

    if merged_and_clean {
        return (4, "nothing: merged".to_string(), true);
    }

    if agent_end == AgentEnd::Done {
        let next = if dirty || git_error.is_some() || !has_ahead {
            format!("review: lagent workspace diff {target}")
        } else {
            format!("lagent merge {target}")
        };
        return (2, next, false);
    }

    if agent_end == AgentEnd::Running {
        let next = match agent_id {
            Some(id) => format!("lagent wait {id}"),
            None => format!("review: lagent workspace diff {target}"),
        };
        return (3, next, false);
    }

    let next = format!("review: lagent workspace diff {target}");
    (3, next, false)
}

#[derive(Clone)]
struct AgentSnap {
    id: String,
    workspace_id: Option<String>,
    raw_cwd: String,
    canon_cwd: PathBuf,
    title: Option<String>,
    provider: String,
    status: AgentStatus,
    last_error: Option<String>,
    has_uncontinued_handoff: bool,
    durable_seq: u64,
    needs_tail: bool,
    end: AgentEnd,
    created_at: String,
    last_activity_at: String,
    updated_at: String,
    session_ids: Vec<String>,
}

#[derive(Clone)]
struct Candidate {
    repo: String,
    name: String,
    path: PathBuf,
    canon_path: PathBuf,
    workspace: Option<WorkspaceRecord>,
}

fn canon_or_raw(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn count_porcelain_lines(out: &str) -> usize {
    out.lines().filter(|l| !l.trim().is_empty()).count()
}

/// Snapshot of git facts for one worktree after checking cache & running git.
struct GitResult {
    branch: Option<String>,
    head_short: Option<String>,
    head_ts: Option<i64>,
    uncommitted: Option<usize>,
    ahead: Option<usize>,
    trunk_ref: Option<String>,
    trailer_leads: Vec<String>,
    read_age_secs: Option<u64>,
    reading: bool,
    git_error: Option<String>,
    cache_hit: bool,
}

impl GitResult {
    fn no_answer(branch: Option<String>) -> Self {
        GitResult {
            branch,
            head_short: None,
            head_ts: None,
            uncommitted: None,
            ahead: None,
            trunk_ref: None,
            trailer_leads: Vec::new(),
            read_age_secs: None,
            reading: false,
            git_error: Some(GIT_NO_ANSWER.to_string()),
            cache_hit: false,
        }
    }

    fn from_stale_cache(cached: CachedGit, now_unix: i64, branch_fallback: Option<String>) -> Self {
        let read_age_secs = cached
            .read_at_unix
            .map(|ts| now_unix.saturating_sub(ts).max(0) as u64);
        GitResult {
            branch: cached.branch.or(branch_fallback),
            head_short: cached.head_short,
            head_ts: cached.head_ts,
            uncommitted: cached.uncommitted,
            ahead: cached.ahead,
            trunk_ref: cached.trunk_ref,
            trailer_leads: cached.trailer_leads,
            read_age_secs,
            reading: true,
            git_error: None,
            cache_hit: true,
        }
    }

    fn reading_new(branch: Option<String>) -> Self {
        GitResult {
            branch,
            head_short: None,
            head_ts: None,
            uncommitted: None,
            ahead: None,
            trunk_ref: None,
            trailer_leads: Vec::new(),
            read_age_secs: None,
            reading: true,
            git_error: None,
            cache_hit: false,
        }
    }
}

async fn read_worktree_live(
    cache: &Cache,
    path: &Path,
    dirs: GitDirs,
    explicit_base: Option<&str>,
    pre_resolved_trunk: Option<&str>,
    low_priority: bool,
) -> GitResult {
    let started = Instant::now();
    let now_unix = chrono::Utc::now().timestamp();
    let base_ref = match explicit_base {
        Some(b) if !b.trim().is_empty() => Some(b.trim().to_string()),
        _ => match pre_resolved_trunk {
            Some(t) => Some(t.to_string()),
            None => resolve_trunk_cached(cache, &dirs.common_dir, low_priority).await,
        },
    };
    let (stamp, branch) = build_stamp(&dirs, base_ref.as_deref());

    // Uncommitted files are always asked on a live read.
    let Some(status_out) = run_git(
        path,
        &["status", "--porcelain", "--untracked-files=normal"],
        low_priority,
    )
    .await
    else {
        return GitResult::no_answer(branch);
    };
    let uncommitted = count_porcelain_lines(&status_out);

    if let Some(mut hit) = cache.get_matching_entry(path, &stamp) {
        let dur_ms = started.elapsed().as_millis() as u64;
        hit.uncommitted = Some(uncommitted);
        hit.read_at_unix = Some(now_unix);
        hit.last_duration_ms = dur_ms;
        cache.put_entry(path.to_path_buf(), hit.clone());
        return GitResult {
            branch: hit.branch,
            head_short: hit.head_short,
            head_ts: hit.head_ts,
            uncommitted: Some(uncommitted),
            ahead: hit.ahead,
            trunk_ref: hit.trunk_ref,
            trailer_leads: hit.trailer_leads,
            read_age_secs: None,
            reading: false,
            git_error: None,
            cache_hit: true,
        };
    }

    // Cache miss: ask HEAD short hash + commit timestamp, and ahead + Lead: trailers.
    let Some(head_out) = run_git(
        path,
        &["log", "-1", "--format=%h%x09%ct", "HEAD"],
        low_priority,
    )
    .await
    else {
        return GitResult::no_answer(branch);
    };
    let mut parts = head_out.trim().split('\t');
    let head_short = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
    let head_ts = parts.next().and_then(|s| s.parse::<i64>().ok());

    let (ahead, trailer_leads) = if let Some(base) = base_ref.as_deref() {
        let range = format!("{base}..HEAD");
        match run_git(
            path,
            &["log", "--format=%H%x00%B%x1e", &range],
            low_priority,
        )
        .await
        {
            Some(out) => {
                let (c, l) = parse_ahead_and_head_leads(&out);
                (Some(c), l)
            }
            None => (None, Vec::new()),
        }
    } else {
        (None, Vec::new())
    };

    let dur_ms = started.elapsed().as_millis() as u64;
    let cached = CachedGit {
        stamp,
        branch: branch.clone(),
        head_short: head_short.clone(),
        head_ts,
        ahead,
        trunk_ref: base_ref.clone(),
        trailer_leads: trailer_leads.clone(),
        uncommitted: Some(uncommitted),
        read_at_unix: Some(now_unix),
        last_duration_ms: dur_ms,
    };
    cache.put_entry(path.to_path_buf(), cached);

    GitResult {
        branch,
        head_short,
        head_ts,
        uncommitted: Some(uncommitted),
        ahead,
        trunk_ref: base_ref,
        trailer_leads,
        read_age_secs: None,
        reading: false,
        git_error: None,
        cache_hit: false,
    }
}

#[cfg(test)]
async fn inspect_worktree(
    cache: &Cache,
    path: &Path,
    explicit_base: Option<&str>,
    pre_resolved_trunk: Option<&str>,
) -> GitResult {
    match classify_git_dirs(path) {
        DirKind::Ok(dirs) => {
            read_worktree_live(cache, path, dirs, explicit_base, pre_resolved_trunk, false).await
        }
        DirKind::NoGit | DirKind::Broken => GitResult::no_answer(None),
    }
}

fn discover_candidates_fast(
    wt_root: &Path,
    workspaces: Vec<WorkspaceRecord>,
    project_name: impl Fn(&WorkspaceRecord) -> String,
    cache: &Cache,
    cancel: Option<&AtomicBool>,
    progress: Option<&Mutex<Vec<Candidate>>>,
) -> Vec<Candidate> {
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut by_canon: HashMap<PathBuf, usize> = HashMap::new();
    let canon_wt_root = cache.canon_cached(wt_root);

    if let Ok(repos) = std::fs::read_dir(wt_root) {
        let mut repo_dirs: Vec<(String, PathBuf, bool)> = repos
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    return None;
                }
                let p = e.path();
                match e.file_type() {
                    Ok(ft) if ft.is_dir() => Some((name, p, false)),
                    Ok(ft) if ft.is_symlink() => p.is_dir().then_some((name, p, true)),
                    _ => None,
                }
            })
            .collect();
        repo_dirs.sort_by(|a, b| a.0.cmp(&b.0));

        for (repo, repo_path, repo_is_link) in repo_dirs {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                break;
            }
            let Ok(entries) = std::fs::read_dir(&repo_path) else {
                continue;
            };
            let mut wt_dirs: Vec<(String, PathBuf, bool)> = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with('.') {
                        return None;
                    }
                    let p = e.path();
                    match e.file_type() {
                        Ok(ft) if ft.is_dir() => Some((name, p, false)),
                        Ok(ft) if ft.is_symlink() => p.is_dir().then_some((name, p, true)),
                        _ => None,
                    }
                })
                .collect();
            wt_dirs.sort_by(|a, b| a.0.cmp(&b.0));

            for (name, path, wt_is_link) in wt_dirs {
                let canon_path = if !repo_is_link && !wt_is_link {
                    canon_wt_root.join(&repo).join(&name)
                } else {
                    cache.canon_cached(&path)
                };
                let idx = candidates.len();
                by_canon.insert(canon_path.clone(), idx);
                candidates.push(Candidate {
                    repo: repo.clone(),
                    name,
                    path,
                    canon_path,
                    workspace: None,
                });
            }
            if let Some(out) = progress {
                *out.lock().unwrap_or_else(|p| p.into_inner()) = candidates.clone();
            }
        }
    }

    for w in workspaces {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        let path = PathBuf::from(&w.cwd);
        let canon_path = cache.canon_cached(&path);
        if let Some(&idx) = by_canon.get(&canon_path) {
            candidates[idx].workspace = Some(w);
        } else {
            let repo = {
                let p = project_name(&w);
                if !p.is_empty() {
                    p
                } else {
                    w.main_repo_root
                        .as_deref()
                        .and_then(|r| Path::new(r).file_name())
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "?".to_string())
                }
            };
            let name = w.name().to_string();
            let idx = candidates.len();
            by_canon.insert(canon_path.clone(), idx);
            candidates.push(Candidate {
                repo,
                name,
                path,
                canon_path,
                workspace: Some(w),
            });
        }
    }

    candidates
}

/// Resolve the lead of a worktree in strict precedence order:
/// 1. run id of its newest agent,
/// 2. two letters before the first dash/slash of its directory name,
/// 3. two letters before the first dash/slash of its branch name,
/// 4. `Lead:` trailer(s) of its head commit (trailers further back do not count).
fn collect_leads(
    run_id: Option<&str>,
    branch: Option<&str>,
    dir_name: Option<&str>,
    trailer_leads: &[String],
) -> Vec<String> {
    if let Some(r) = run_id {
        if let Some(p) = parse_id(r) {
            let u = p.prefix.to_ascii_uppercase();
            if !u.is_empty() {
                return vec![u];
            }
        }
    }
    if let Some(d) = dir_name {
        if let Some(l) = extract_branch_lead(d) {
            return vec![l];
        }
    }
    if let Some(b) = branch {
        if let Some(l) = extract_branch_lead(b) {
            return vec![l];
        }
    }
    let mut leads = Vec::new();
    for t in trailer_leads {
        let u = t.to_ascii_uppercase();
        if !u.is_empty() && !leads.contains(&u) {
            leads.push(u);
        }
    }
    leads
}

struct Prepared {
    c: Candidate,
    kind: DirKind,
    agent: Option<AgentSnap>,
    fast_branch: Option<String>,
    cached: Option<CachedGit>,
    explicit_base: Option<String>,
}

type ClassifiedDir = Option<(DirKind, Option<String>)>;

/// Classify a slice of candidates (gitdir + fast HEAD branch), using bounded threads when large.
fn classify_candidates(
    candidates: &[Candidate],
    cancel: Option<&AtomicBool>,
    classify_fn: &(dyn Fn(&Path) -> (DirKind, Option<String>) + Sync),
) -> Vec<ClassifiedDir> {
    let n = candidates.len();
    if n == 0 {
        return Vec::new();
    }
    if n <= 64 {
        return candidates
            .iter()
            .map(|c| {
                if cancel.is_some_and(|f| f.load(Ordering::Relaxed)) {
                    None
                } else {
                    Some(classify_fn(&c.path))
                }
            })
            .collect();
    }
    let workers = 4.min(n);
    let chunk_size = n.div_ceil(workers);
    let mut results: Vec<Vec<ClassifiedDir>> = Vec::with_capacity(workers);
    std::thread::scope(|s| {
        let handles: Vec<_> = candidates
            .chunks(chunk_size)
            .map(|chunk| {
                s.spawn(move || {
                    chunk
                        .iter()
                        .map(|c| {
                            if cancel.is_some_and(|f| f.load(Ordering::Relaxed)) {
                                None
                            } else {
                                Some(classify_fn(&c.path))
                            }
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for h in handles {
            results.push(h.join().unwrap_or_default());
        }
    });
    results.into_iter().flatten().collect()
}

impl Manager {
    /// Snapshot non-internal agents without holding the mutex across filesystem I/O.
    /// Canonical paths are resolved outside the lock (reusing candidate paths first).
    fn left_agent_snaps(&self, raw_to_canon: &HashMap<PathBuf, PathBuf>) -> Vec<AgentSnap> {
        let mut snaps: Vec<AgentSnap> = {
            let map = self.lock();
            map.values()
                .filter(|a| !a.record.internal)
                .map(|a| {
                    let has_uncontinued_handoff = a.record.labels.contains_key(HANDOFF_LABEL)
                        && !a.record.labels.contains_key(CONTINUED_ON_LABEL);
                    let status = a.k.status;
                    let needs_tail = !a.rows_loaded
                        && matches!(status, AgentStatus::Closed | AgentStatus::Idle)
                        && a.record
                            .last_error
                            .as_deref()
                            .is_none_or(|s| s.trim().is_empty())
                        && !has_uncontinued_handoff;
                    let end = if needs_tail {
                        AgentEnd::Done
                    } else {
                        agent_end_of_outcome(&classify_last_turn_parts(
                            status,
                            &a.record.provider,
                            a.record.last_error.as_deref(),
                            has_uncontinued_handoff,
                            &a.rows,
                        ))
                    };
                    let mut session_ids = vec![a.record.id.clone()];
                    if let Some(s) = a.record.labels.get("lucina.session") {
                        session_ids.push(s.clone());
                    }
                    if let Some(s) = a.record.labels.get("lucina.created-by") {
                        session_ids.push(s.clone());
                    }
                    if let Some(p) = &a.record.persistence {
                        session_ids.push(p.session_id.clone());
                    }
                    let last_activity_at = a
                        .record
                        .last_activity_at
                        .clone()
                        .unwrap_or_else(|| a.record.created_at.clone());
                    AgentSnap {
                        id: a.record.id.clone(),
                        workspace_id: a.record.workspace_id.clone(),
                        raw_cwd: a.record.cwd.clone(),
                        canon_cwd: PathBuf::new(),
                        title: a.record.title.clone(),
                        provider: a.record.provider.clone(),
                        status,
                        last_error: a.record.last_error.clone(),
                        has_uncontinued_handoff,
                        durable_seq: a.durable_seq,
                        needs_tail,
                        end,
                        created_at: a.record.created_at.clone(),
                        last_activity_at,
                        updated_at: a.record.updated_at.clone(),
                        session_ids,
                    }
                })
                .collect()
        };
        let cache = &self.inner.left_cache;
        for a in &mut snaps {
            let p = Path::new(&a.raw_cwd);
            a.canon_cwd = raw_to_canon
                .get(p)
                .cloned()
                .unwrap_or_else(|| cache.canon_cached(p));
        }
        snaps
    }

    /// Background refresh: runs right after daemon start and at most every [`BG_REFRESH_EVERY`]
    /// while `GET /left` was used within the last day, with at most [`BG_CONCURRENT_GIT`]
    /// low-priority git processes.
    pub fn spawn_left_refresher(&self) {
        let manager = self.clone();
        tokio::spawn(async move {
            // Let daemon startup and socket binding settle first.
            tokio::time::sleep(Duration::from_secs(1)).await;
            manager.left_refresh_all().await;
            let mut last_refresh = Instant::now();
            let mut tick = tokio::time::interval(SAVE_EVERY);
            tick.tick().await;
            loop {
                tick.tick().await;
                manager.inner.left_cache.maybe_save(false);
                let now_unix = chrono::Utc::now().timestamp();
                if last_refresh.elapsed() >= BG_REFRESH_EVERY
                    && manager
                        .inner
                        .left_cache
                        .used_within(now_unix, BG_ACTIVE_WINDOW_SECS)
                {
                    manager.left_refresh_all().await;
                    last_refresh = Instant::now();
                }
            }
        });
    }

    /// Low-priority background refresh pass across all valid git worktrees.
    pub async fn left_refresh_all(&self) {
        let wt_root = self.inner.workspaces.config().wt_root.clone();
        let workspaces = self.inner.workspaces.list(true);
        let ws_reg = &self.inner.workspaces;
        let cache = &self.inner.left_cache;
        let candidates = discover_candidates_fast(
            &wt_root,
            workspaces,
            |w| ws_reg.project_name(w),
            cache,
            None,
            None,
        );
        let raw_to_canon: HashMap<PathBuf, PathBuf> = candidates
            .iter()
            .map(|c| (c.path.clone(), c.canon_path.clone()))
            .collect();
        let agents = self.left_agent_snaps(&raw_to_canon);
        let mut by_ws: HashMap<&str, Vec<&AgentSnap>> = HashMap::new();
        let mut by_cwd: HashMap<&Path, Vec<&AgentSnap>> = HashMap::new();
        for a in &agents {
            if let Some(wid) = a.workspace_id.as_deref() {
                by_ws.entry(wid).or_default().push(a);
            }
            by_cwd.entry(a.canon_cwd.as_path()).or_default().push(a);
        }

        let mut work: Vec<(bool, String, PathBuf, GitDirs, Option<String>)> = Vec::new();
        let mut unique_commons: HashSet<PathBuf> = HashSet::new();
        let mut alive: HashSet<PathBuf> = HashSet::new();
        for c in candidates {
            alive.insert(c.path.clone());
            let DirKind::Ok(dirs) = classify_git_dirs(&c.path) else {
                continue;
            };
            unique_commons.insert(dirs.common_dir.clone());
            let cached = cache.get_any_entry(&c.path);
            let slow = cached
                .as_ref()
                .is_some_and(|e| e.last_duration_ms > SLOW_MS);
            let mut best_updated = String::new();
            let iter_ws = c
                .workspace
                .as_ref()
                .and_then(|w| by_ws.get(w.workspace_id.as_str()))
                .into_iter()
                .flat_map(|v| v.iter().copied());
            let iter_cwd = by_cwd
                .get(c.canon_path.as_path())
                .into_iter()
                .flat_map(|v| v.iter().copied());
            for a in iter_ws.chain(iter_cwd) {
                if a.updated_at > best_updated {
                    best_updated = a.updated_at.clone();
                }
            }
            let explicit_base = c.workspace.and_then(|w| w.base_ref);
            work.push((slow, best_updated, c.path, dirs, explicit_base));
        }
        cache.retain_entries(&alive);

        // Fast worktrees first, most recently worked in by an agent first; slow (>1s) last.
        work.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let resolved_trunks: HashMap<PathBuf, Option<String>> = stream::iter(unique_commons)
            .map(|common| {
                let cache = cache.clone();
                async move {
                    let Ok(_permit) = cache.bg_sem.acquire().await else {
                        return (common, None);
                    };
                    let t = resolve_trunk_cached(&cache, &common, true).await;
                    (common, t)
                }
            })
            .buffer_unordered(BG_CONCURRENT_GIT)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect();

        stream::iter(work)
            .for_each_concurrent(BG_CONCURRENT_GIT, |(_, _, path, dirs, explicit_base)| {
                let cache = cache.clone();
                let pre_trunk = resolved_trunks.get(&dirs.common_dir).cloned().flatten();
                async move {
                    let Some(_guard) = cache.try_begin_read(&path) else {
                        return;
                    };
                    let Ok(_permit) = cache.bg_sem.acquire().await else {
                        return;
                    };
                    let _ = read_worktree_live(
                        &cache,
                        &path,
                        dirs,
                        explicit_base.as_deref(),
                        pre_trunk.as_deref(),
                        true,
                    )
                    .await;
                    cache.maybe_save(false);
                }
            })
            .await;

        cache.maybe_save(true);
    }

    /// One list of unfinished worktrees and registered workspaces (`GET /left`).
    pub async fn left(&self, q: LeftQuery) -> LeftReport {
        let start = Instant::now();
        let now_unix = chrono::Utc::now().timestamp();
        let cache = self.inner.left_cache.clone();
        cache.mark_used(now_unix);

        let repo_filter = q
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let lead_filter = q
            .lead
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase());
        let session_filter = q
            .session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let include_all = q.all.unwrap_or(false);
        let wait_all = q.wait.unwrap_or(false);
        let deadline = (!wait_all).then(|| start + ANSWER_BUDGET);

        let wt_root = self.inner.workspaces.config().wt_root.clone();
        let workspaces = self.inner.workspaces.list(true);
        let ws_reg = self.inner.workspaces.clone();

        // 1. Walk directories off the async runtime, bounded by `deadline` when not `--wait`.
        let walk_t0 = Instant::now();
        let walk_cancel = Arc::new(AtomicBool::new(false));
        let discovered_so_far: Arc<Mutex<Vec<Candidate>>> = Arc::new(Mutex::new(Vec::new()));
        let walk_handle = {
            let wt_root = wt_root.clone();
            let cache = cache.clone();
            let cancel = walk_cancel.clone();
            let out = discovered_so_far.clone();
            tokio::task::spawn_blocking(move || {
                let cands = discover_candidates_fast(
                    &wt_root,
                    workspaces,
                    |w| ws_reg.project_name(w),
                    &cache,
                    Some(&cancel),
                    Some(&out),
                );
                *out.lock().unwrap_or_else(|p| p.into_inner()) = cands;
            })
        };
        let walk_timed_out = match deadline {
            Some(dl) => match tokio::time::timeout_at(dl.into(), walk_handle).await {
                Ok(_) => false,
                Err(_) => {
                    walk_cancel.store(true, Ordering::Relaxed);
                    true
                }
            },
            None => {
                let _ = walk_handle.await;
                false
            }
        };
        let candidates = discovered_so_far
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let walk_ms = walk_t0.elapsed().as_millis() as u64;

        // 2. Snapshot agents outside the lock for canonical paths, reusing candidate paths.
        let agents_t0 = Instant::now();
        let raw_to_canon: HashMap<PathBuf, PathBuf> = candidates
            .iter()
            .map(|c| (c.path.clone(), c.canon_path.clone()))
            .collect();
        let agents = self.left_agent_snaps(&raw_to_canon);
        let mut by_ws: HashMap<&str, Vec<&AgentSnap>> = HashMap::new();
        let mut by_cwd: HashMap<&Path, Vec<&AgentSnap>> = HashMap::new();
        for a in &agents {
            if let Some(wid) = a.workspace_id.as_deref() {
                by_ws.entry(wid).or_default().push(a);
            }
            by_cwd.entry(a.canon_cwd.as_path()).or_default().push(a);
        }

        let tasks = self.pipeline().tasks();
        let live_sessions = self.live_sessions_by_workspace();
        let task_sessions: HashMap<&str, &str> = tasks
            .iter()
            .filter_map(|t| t.session.as_deref().map(|s| (t.workspace_id.as_str(), s)))
            .collect();
        let agents_ms = agents_t0.elapsed().as_millis() as u64;

        // Where several agents worked in one worktree the newest decides, regardless of archive state.
        let match_agent = |c: &Candidate| -> Option<&AgentSnap> {
            let mut best: Option<&AgentSnap> = None;
            let iter_ws = c
                .workspace
                .as_ref()
                .and_then(|w| by_ws.get(w.workspace_id.as_str()))
                .into_iter()
                .flat_map(|v| v.iter().copied());
            let iter_cwd = by_cwd
                .get(c.canon_path.as_path())
                .into_iter()
                .flat_map(|v| v.iter().copied());
            for a in iter_ws.chain(iter_cwd) {
                let replace = match best {
                    None => true,
                    Some(b) => {
                        (
                            a.last_activity_at.as_str(),
                            a.created_at.as_str(),
                            a.id.as_str(),
                        ) > (
                            b.last_activity_at.as_str(),
                            b.created_at.as_str(),
                            b.id.as_str(),
                        )
                    }
                };
                if replace {
                    best = Some(a);
                }
            }
            best
        };

        // 3. Pre-filter by --repo and --mine BEFORE classifying .git dirs on disk.
        let mut prefiltered: Vec<(Candidate, Option<AgentSnap>)> = Vec::new();
        for c in candidates {
            if let Some(rf) = &repo_filter {
                if c.repo.to_ascii_lowercase() != *rf {
                    continue;
                }
            }
            let agent = match_agent(&c).cloned();
            if let Some(sf) = &session_filter {
                let wid = c.workspace.as_ref().map(|w| w.workspace_id.as_str());
                let matched = wid.is_some_and(|w| {
                    task_sessions.get(w) == Some(&sf.as_str())
                        || live_sessions.get(w).map(String::as_str) == Some(sf.as_str())
                }) || agent
                    .as_ref()
                    .is_some_and(|a| a.session_ids.iter().any(|s| s == sf));
                if !matched {
                    continue;
                }
            }
            prefiltered.push((c, agent));
        }

        // 4. Classify .git dirs & fast HEAD branch off the async runtime (parallel when large).
        let classify_t0 = Instant::now();
        let classify_cancel = Arc::new(AtomicBool::new(false));
        let pre_cands: Vec<Candidate> = prefiltered.iter().map(|(c, _)| c.clone()).collect();
        let classified: Vec<Option<(DirKind, Option<String>)>> = if walk_timed_out {
            vec![None; pre_cands.len()]
        } else {
            let cancel = classify_cancel.clone();
            let handle = tokio::task::spawn_blocking(move || {
                classify_candidates(&pre_cands, Some(&cancel), &|path| {
                    let kind = classify_git_dirs(path);
                    let fast_branch = match &kind {
                        DirKind::Ok(dirs) => fast_branch_from_dirs(dirs),
                        DirKind::NoGit | DirKind::Broken => None,
                    };
                    (kind, fast_branch)
                })
            });
            match deadline {
                Some(dl) if Instant::now() < dl => {
                    match tokio::time::timeout_at(dl.into(), handle).await {
                        Ok(Ok(v)) => v,
                        _ => {
                            classify_cancel.store(true, Ordering::Relaxed);
                            vec![None; prefiltered.len()]
                        }
                    }
                }
                Some(_) => {
                    classify_cancel.store(true, Ordering::Relaxed);
                    vec![None; prefiltered.len()]
                }
                None => handle.await.unwrap_or_default(),
            }
        };
        let classify_ms = classify_t0.elapsed().as_millis() as u64;

        let mut no_git_count = 0usize;
        let mut broken_count = 0usize;
        let mut prepared: Vec<Prepared> = Vec::new();
        let mut unclassified_paths: HashSet<PathBuf> = HashSet::new();
        let mut unique_commons: HashSet<PathBuf> = HashSet::new();

        for ((c, agent), cls) in prefiltered.into_iter().zip(classified) {
            let (kind, fast_branch, timed_out_cls) = match cls {
                Some((k, b)) => (k, b, false),
                None => {
                    unclassified_paths.insert(c.path.clone());
                    (DirKind::NoGit, None, true)
                }
            };
            let cached = (!timed_out_cls && matches!(kind, DirKind::Ok(_)) || timed_out_cls)
                .then(|| cache.get_any_entry(&c.path))
                .flatten();

            if let Some(lf) = &lead_filter {
                let run_id = agent
                    .as_ref()
                    .and_then(|a| a.title.as_deref())
                    .and_then(extract_run_id);
                let branch = fast_branch
                    .as_deref()
                    .or_else(|| c.workspace.as_ref().and_then(|w| w.branch.as_deref()))
                    .or_else(|| cached.as_ref().and_then(|e| e.branch.as_deref()));
                let trailers = cached
                    .as_ref()
                    .map(|e| e.trailer_leads.as_slice())
                    .unwrap_or(&[]);
                let leads = collect_leads(run_id.as_deref(), branch, Some(&c.name), trailers);
                if !leads.iter().any(|l| l == lf) {
                    continue;
                }
            }

            if !timed_out_cls {
                match &kind {
                    DirKind::NoGit if !include_all => {
                        no_git_count += 1;
                        continue;
                    }
                    DirKind::Broken if !include_all => {
                        broken_count += 1;
                        continue;
                    }
                    DirKind::Ok(dirs) => {
                        unique_commons.insert(dirs.common_dir.clone());
                    }
                    _ => {}
                }
            }

            let explicit_base = c.workspace.as_ref().and_then(|w| w.base_ref.clone());
            prepared.push(Prepared {
                c,
                kind,
                agent,
                fast_branch,
                cached,
                explicit_base,
            });
        }

        // 5. Resolve last-turn outcome from store tails ONLY for winning agents of matched rows.
        let store_t0 = Instant::now();
        let mut tail_todo: Vec<(usize, AgentSnap)> = Vec::new();
        for (idx, p) in prepared.iter_mut().enumerate() {
            let Some(ref mut a) = p.agent else {
                continue;
            };
            if !a.needs_tail {
                continue;
            }
            if let Some(cached_end) = cache.get_cached_outcome(&a.id, a.status, a.durable_seq) {
                a.end = cached_end;
                a.needs_tail = false;
            } else {
                tail_todo.push((idx, a.clone()));
            }
        }
        if !tail_todo.is_empty() {
            let store = self.inner.store.clone();
            let cache_c = cache.clone();
            let handle = tokio::task::spawn_blocking(move || {
                let mut resolved: Vec<(usize, AgentEnd)> = Vec::with_capacity(tail_todo.len());
                for (idx, a) in tail_todo {
                    let rows = store
                        .load_rows_tail(&a.id, OUTCOME_TAIL_ROWS)
                        .unwrap_or_default();
                    let outcome = classify_last_turn_parts(
                        a.status,
                        &a.provider,
                        a.last_error.as_deref(),
                        a.has_uncontinued_handoff,
                        &rows,
                    );
                    let end = agent_end_of_outcome(&outcome);
                    cache_c.put_cached_outcome(a.id, a.status, a.durable_seq, end);
                    resolved.push((idx, end));
                }
                resolved
            });
            let resolved = match deadline {
                Some(dl) if Instant::now() < dl => tokio::time::timeout_at(dl.into(), handle)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default(),
                Some(_) => Vec::new(),
                None => handle.await.unwrap_or_default(),
            };
            for (idx, end) in resolved {
                if let Some(ref mut a) = prepared[idx].agent {
                    a.end = end;
                    a.needs_tail = false;
                }
            }
        }
        let store_ms = store_t0.elapsed().as_millis() as u64;

        // Order reading priority: fast (<=1s) first, then most recently worked on by an agent.
        prepared.sort_by(|a, b| {
            let slow_a = a
                .cached
                .as_ref()
                .is_some_and(|e| e.last_duration_ms > SLOW_MS);
            let slow_b = b
                .cached
                .as_ref()
                .is_some_and(|e| e.last_duration_ms > SLOW_MS);
            let upd_a = a.agent.as_ref().map_or("", |ag| ag.updated_at.as_str());
            let upd_b = b.agent.as_ref().map_or("", |ag| ag.updated_at.as_str());
            slow_a
                .cmp(&slow_b)
                .then_with(|| upd_b.cmp(upd_a))
                .then_with(|| a.c.repo.cmp(&b.c.repo))
                .then_with(|| a.c.name.cmp(&b.c.name))
        });

        // 6. Resolve trunks for matching repos on their own semaphore (never blocked behind git reads).
        let trunks_t0 = Instant::now();
        let mut resolved_trunks: HashMap<PathBuf, Option<String>> = HashMap::new();
        if !unique_commons.is_empty() && deadline.is_none_or(|dl| Instant::now() < dl) {
            let (tx, mut rx) = mpsc::unbounded_channel::<(PathBuf, Option<String>)>();
            let mut pending = 0usize;
            for common in unique_commons {
                let cache = cache.clone();
                let tx = tx.clone();
                pending += 1;
                tokio::spawn(async move {
                    let Ok(_permit) = cache.trunk_sem.acquire().await else {
                        return;
                    };
                    let t = resolve_trunk_cached(&cache, &common, false).await;
                    let _ = tx.send((common, t));
                });
            }
            drop(tx);
            while pending > 0 {
                let next = match deadline {
                    Some(dl) => match tokio::time::timeout_at(dl.into(), rx.recv()).await {
                        Ok(v) => v,
                        Err(_) => break,
                    },
                    None => rx.recv().await,
                };
                match next {
                    Some((common, t)) => {
                        resolved_trunks.insert(common, t);
                        pending -= 1;
                    }
                    None => break,
                }
            }
        }
        let trunks_ms = trunks_t0.elapsed().as_millis() as u64;

        // 7. Bounded foreground git fan-out: spawn at most MAX_CONCURRENT_GIT (16) tasks
        //    instead of hundreds at once. When `deadline` fires, only the unstarted remainder
        //    is handed to a single low-priority background drain task (BG_CONCURRENT_GIT = 4),
        //    so subsequent filtered calls never starve behind ghost in-flight entries.
        let git_t0 = Instant::now();
        let mut fresh_results: HashMap<PathBuf, GitResult> = HashMap::new();
        let mut waiting_inflight: Vec<PathBuf> = Vec::new();
        let mut work_queue: VecDeque<(PathBuf, GitDirs, Option<String>, Option<String>)> =
            VecDeque::new();
        for p in &prepared {
            let DirKind::Ok(ref dirs) = p.kind else {
                continue;
            };
            if unclassified_paths.contains(&p.c.path) {
                continue;
            }
            if cache.is_in_flight(&p.c.path) {
                waiting_inflight.push(p.c.path.clone());
                continue;
            }
            let pre_trunk = resolved_trunks.get(&dirs.common_dir).cloned().flatten();
            work_queue.push_back((
                p.c.path.clone(),
                dirs.clone(),
                p.explicit_base.clone(),
                pre_trunk,
            ));
        }

        let fg_active = Arc::new(AtomicBool::new(true));
        let queue_arc = Arc::new(Mutex::new(work_queue));
        let (tx, mut rx) = mpsc::unbounded_channel::<(PathBuf, GitResult)>();
        let worker_count =
            MAX_CONCURRENT_GIT.min(queue_arc.lock().unwrap_or_else(|p| p.into_inner()).len());
        for _ in 0..worker_count {
            let cache = cache.clone();
            let q = queue_arc.clone();
            let tx = tx.clone();
            let fg_active = fg_active.clone();
            tokio::spawn(async move {
                while fg_active.load(Ordering::Relaxed) {
                    let item = q.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
                    let Some((path, dirs, explicit_base, pre_trunk)) = item else {
                        break;
                    };
                    let Some(_guard) = cache.try_begin_read(&path) else {
                        continue;
                    };
                    let Ok(_permit) = cache.fg_sem.acquire().await else {
                        break;
                    };
                    let res = read_worktree_live(
                        &cache,
                        &path,
                        dirs,
                        explicit_base.as_deref(),
                        pre_trunk.as_deref(),
                        false,
                    )
                    .await;
                    cache.maybe_save(false);
                    let _ = tx.send((path, res));
                }
            });
        }
        drop(tx);

        loop {
            let next = match deadline {
                Some(dl) if Instant::now() < dl => {
                    match tokio::time::timeout_at(dl.into(), rx.recv()).await {
                        Ok(v) => v,
                        Err(_) => break,
                    }
                }
                Some(_) => break,
                None => rx.recv().await,
            };
            match next {
                Some((path, res)) => {
                    fresh_results.insert(path, res);
                }
                None => break,
            }
        }
        fg_active.store(false, Ordering::Relaxed);

        // Hand any unstarted leftover worktrees to a single low-priority background drain.
        let leftover: Vec<(PathBuf, GitDirs, Option<String>, Option<String>)> = queue_arc
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain(..)
            .collect();
        if !leftover.is_empty() && !wait_all {
            let cache_bg = cache.clone();
            tokio::spawn(async move {
                stream::iter(leftover)
                    .for_each_concurrent(
                        BG_CONCURRENT_GIT,
                        |(path, dirs, explicit_base, pre_trunk)| {
                            let cache = cache_bg.clone();
                            async move {
                                let Some(_guard) = cache.try_begin_read(&path) else {
                                    return;
                                };
                                let Ok(_bg) = cache.bg_sem.acquire().await else {
                                    return;
                                };
                                let _ = read_worktree_live(
                                    &cache,
                                    &path,
                                    dirs,
                                    explicit_base.as_deref(),
                                    pre_trunk.as_deref(),
                                    true,
                                )
                                .await;
                                cache.maybe_save(false);
                            }
                        },
                    )
                    .await;
            });
        }

        // Under --wait, also wait for reads that were already in flight before this call.
        if wait_all && !waiting_inflight.is_empty() {
            while waiting_inflight.iter().any(|p| cache.is_in_flight(p)) {
                let notified = cache.read_done.notified();
                if !waiting_inflight.iter().any(|p| cache.is_in_flight(p)) {
                    break;
                }
                notified.await;
            }
        }
        let git_ms = git_t0.elapsed().as_millis() as u64;

        let mut cache_hits = 0usize;
        let mut cache_misses = 0usize;
        let mut merged_clean_count = 0usize;
        let mut total_count = 0usize;
        let mut rows: Vec<LeftRow> = Vec::new();
        let after_unix = chrono::Utc::now().timestamp();

        for p in prepared {
            let git = if unclassified_paths.contains(&p.c.path) {
                match cache.get_any_entry(&p.c.path).or(p.cached) {
                    Some(cached) => {
                        GitResult::from_stale_cache(cached, after_unix, p.fast_branch.clone())
                    }
                    None => GitResult::reading_new(p.fast_branch.clone()),
                }
            } else {
                match &p.kind {
                    DirKind::NoGit | DirKind::Broken => GitResult::no_answer(None),
                    DirKind::Ok(_) => {
                        if let Some(res) = fresh_results.remove(&p.c.path) {
                            res
                        } else if wait_all {
                            match cache.get_any_entry(&p.c.path) {
                                Some(c) => {
                                    let mut r = GitResult::from_stale_cache(
                                        c,
                                        after_unix,
                                        p.fast_branch.clone(),
                                    );
                                    r.read_age_secs = None;
                                    r.reading = false;
                                    r
                                }
                                None => GitResult::no_answer(p.fast_branch.clone()),
                            }
                        } else if let Some(cached) = cache.get_any_entry(&p.c.path).or(p.cached) {
                            GitResult::from_stale_cache(cached, after_unix, p.fast_branch.clone())
                        } else {
                            GitResult::reading_new(p.fast_branch.clone())
                        }
                    }
                }
            };

            if git.cache_hit {
                cache_hits += 1;
            } else {
                cache_misses += 1;
            }

            let run_id = p
                .agent
                .as_ref()
                .and_then(|a| a.title.as_deref())
                .and_then(extract_run_id);
            let branch = git
                .branch
                .clone()
                .or_else(|| p.c.workspace.as_ref().and_then(|w| w.branch.clone()));
            let leads = collect_leads(
                run_id.as_deref(),
                branch.as_deref(),
                Some(&p.c.name),
                &git.trailer_leads,
            );

            total_count += 1;

            let agent_end = p.agent.as_ref().map_or(AgentEnd::None, |a| a.end);
            let agent_id = p.agent.as_ref().map(|a| a.id.as_str());
            let workspace_id = p.c.workspace.as_ref().map(|w| w.workspace_id.clone());
            let target = workspace_id
                .as_deref()
                .unwrap_or_else(|| p.c.path.to_str().unwrap_or(""));

            let (rank, next, is_merged_clean) = rank_and_next(
                agent_end,
                agent_id,
                target,
                git.uncommitted,
                git.ahead,
                git.git_error.as_deref(),
            );

            // Never hide a worktree that has not finished reading yet.
            if is_merged_clean && !git.reading && !include_all {
                merged_clean_count += 1;
                continue;
            }

            let head_age_secs = git
                .head_ts
                .map(|ts| after_unix.saturating_sub(ts).max(0) as u64);
            let head_age = head_age_secs.map(format_age);
            let merged = git.ahead == Some(0);

            let agent = p.agent.map(|a| {
                let session = workspace_id
                    .as_deref()
                    .and_then(|wid| {
                        live_sessions
                            .get(wid)
                            .cloned()
                            .or_else(|| task_sessions.get(wid).map(|s| (*s).to_string()))
                    })
                    .or_else(|| a.session_ids.get(1).cloned());
                LeftAgent {
                    id: a.id,
                    title: a.title,
                    run_id,
                    provider: a.provider,
                    end: a.end,
                    session,
                }
            });

            rows.push(LeftRow {
                repo: p.c.repo,
                name: p.c.name,
                path: p.c.path.display().to_string(),
                workspace_id,
                branch,
                head: git.head_short,
                head_age_secs,
                head_age,
                uncommitted: git.uncommitted,
                ahead: git.ahead,
                trunk: git.trunk_ref,
                merged,
                read_age_secs: git.read_age_secs,
                reading: git.reading,
                git_error: git.git_error,
                leads,
                agent,
                agent_end,
                next,
                rank,
            });
        }

        // Order: cut off with uncommitted work first, then cut off, then finished and not merged,
        // then the rest (and merged & clean last when --all).
        rows.sort_by(|a, b| {
            (
                a.rank,
                a.head_age_secs.unwrap_or(u64::MAX),
                a.repo.as_str(),
                a.name.as_str(),
            )
                .cmp(&(
                    b.rank,
                    b.head_age_secs.unwrap_or(u64::MAX),
                    b.repo.as_str(),
                    b.name.as_str(),
                ))
        });

        let elapsed_ms = start.elapsed().as_millis() as u64;
        tracing::debug!(
            walk_ms,
            agents_ms,
            classify_ms,
            store_ms,
            trunks_ms,
            git_ms,
            elapsed_ms,
            total_count,
            cache_hits,
            cache_misses,
            walk_timed_out,
            "lagent left timing"
        );

        LeftReport {
            rows,
            merged_clean_count,
            no_git_count,
            broken_count,
            total_count,
            cache_hits,
            cache_misses,
            elapsed_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = StdCommand::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn write(dir: &Path, rel: &str, text: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn extract_run_id_and_branch_lead() {
        assert_eq!(
            extract_run_id("TC-R441 lagent left"),
            Some("TC-R441".into())
        );
        assert_eq!(extract_run_id("fix (la-r007): bug"), Some("LA-R007".into()));
        assert_eq!(extract_run_id("no run id here"), None);
        assert_eq!(extract_run_id("ABC-R123"), None);
        assert_eq!(extract_run_id("TC-C104 change not run"), None);

        assert_eq!(extract_branch_lead("tc-agent-left"), Some("TC".into()));
        assert_eq!(extract_branch_lead("la/fix-bug"), Some("LA".into()));
        assert_eq!(extract_branch_lead("main"), None);
        assert_eq!(extract_branch_lead("feat/something"), None);
    }

    #[test]
    fn classify_agent_end_maps_all_seven_states() {
        assert_eq!(
            classify_agent_end(AgentStatus::Running, ""),
            AgentEnd::Running
        );
        assert_eq!(
            classify_agent_end(AgentStatus::Initializing, ""),
            AgentEnd::Running
        );
        assert_eq!(classify_agent_end(AgentStatus::Idle, ""), AgentEnd::Done);
        assert_eq!(
            classify_agent_end(AgentStatus::Closed, ""),
            AgentEnd::Stopped
        );
        assert_eq!(
            classify_agent_end(AgentStatus::Error, "429 rate limit exceeded"),
            AgentEnd::Quota
        );
        assert_eq!(
            classify_agent_end(AgentStatus::Error, "quota exhausted for today"),
            AgentEnd::Quota
        );
        assert_eq!(
            classify_agent_end(AgentStatus::Error, "HTTP 403 Forbidden"),
            AgentEnd::Refused
        );
        assert_eq!(
            classify_agent_end(AgentStatus::Error, "billing issue: payment required"),
            AgentEnd::Refused
        );
        assert_eq!(
            classify_agent_end(AgentStatus::Error, "please sign in again"),
            AgentEnd::Refused
        );
        assert_eq!(
            classify_agent_end(
                AgentStatus::Error,
                "The agent daemon restarted; this run was interrupted."
            ),
            AgentEnd::Stopped
        );
        assert_eq!(
            classify_agent_end(AgentStatus::Error, "process exited with code 1"),
            AgentEnd::Error
        );
    }

    #[test]
    fn parse_ahead_and_leads_reads_count_and_trailers() {
        let raw = "aaa\0first\n\nLead: TC\nChange: TC-C104\n\nCo-Authored-By: x\n\x1e\
                   bbb\0\n\x1e\
                   ccc\0third\n\nLead: la\nLead: TC\n\x1e";
        let (count, leads) = parse_ahead_and_leads(raw);
        assert_eq!(count, 3);
        assert_eq!(leads, vec!["TC", "LA"]);
        assert_eq!(parse_ahead_and_leads(""), (0, Vec::<String>::new()));
    }

    #[test]
    fn rank_order_and_next_commands() {
        let (r_cut_dirty, n_cut_dirty, h0) = rank_and_next(
            AgentEnd::Quota,
            Some("ag_1"),
            "wks_1",
            Some(2),
            Some(1),
            None,
        );
        let (r_cut_clean, n_cut_clean, h1) = rank_and_next(
            AgentEnd::Refused,
            Some("ag_2"),
            "wks_2",
            Some(0),
            Some(1),
            None,
        );
        let (r_done_clean, n_done_clean, h2) = rank_and_next(
            AgentEnd::Done,
            Some("ag_3"),
            "wks_3",
            Some(0),
            Some(2),
            None,
        );
        let (r_done_dirty, n_done_dirty, h3) = rank_and_next(
            AgentEnd::Done,
            Some("ag_4"),
            "wks_4",
            Some(1),
            Some(2),
            None,
        );
        let (r_rest, n_rest, h4) =
            rank_and_next(AgentEnd::None, None, "wks_5", Some(1), Some(0), None);
        let (r_merged, n_merged, h5) = rank_and_next(
            AgentEnd::Done,
            Some("ag_6"),
            "wks_6",
            Some(0),
            Some(0),
            None,
        );

        assert!(r_cut_dirty < r_cut_clean);
        assert!(r_cut_clean < r_done_clean);
        assert_eq!(r_done_clean, r_done_dirty);
        assert!(r_done_clean < r_rest);
        assert!(r_rest < r_merged);

        assert_eq!(n_cut_dirty, "lagent resume ag_1");
        assert_eq!(n_cut_clean, "lagent resume ag_2");
        assert_eq!(n_done_clean, "lagent merge wks_3");
        assert_eq!(n_done_dirty, "review: lagent workspace diff wks_4");
        assert_eq!(n_rest, "review: lagent workspace diff wks_5");
        assert_eq!(n_merged, "nothing: merged");
        assert!(!h0 && !h1 && !h2 && !h3 && !h4 && h5);
    }

    #[tokio::test]
    async fn cache_notices_new_commit_and_new_uncommitted_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("Demo");
        let wt = root.join("wt-demo");
        git_ok(
            &root,
            &["init", "-q", "-b", "main", &repo.display().to_string()],
        );
        git_ok(&repo, &["config", "user.email", "t@t"]);
        git_ok(&repo, &["config", "user.name", "t"]);
        write(&repo, "a.txt", "1\n");
        git_ok(&repo, &["add", "-A"]);
        git_ok(&repo, &["commit", "-q", "-m", "init"]);
        git_ok(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "tc-one",
                &wt.display().to_string(),
                "main",
            ],
        );

        let cache = Cache::default();
        let r1 = inspect_worktree(&cache, &wt, Some("main"), None).await;
        assert!(!r1.cache_hit);
        assert_eq!(r1.ahead, Some(0));
        assert_eq!(r1.uncommitted, Some(0));
        assert!(r1.git_error.is_none());

        let r2 = inspect_worktree(&cache, &wt, Some("main"), None).await;
        assert!(r2.cache_hit);
        assert_eq!(r2.ahead, Some(0));
        assert_eq!(r2.uncommitted, Some(0));
        assert_eq!(r2.head_short, r1.head_short);

        write(&wt, "dirty.txt", "hello\n");
        let r3 = inspect_worktree(&cache, &wt, Some("main"), None).await;
        assert!(r3.cache_hit);
        assert_eq!(r3.uncommitted, Some(1));
        assert_eq!(r3.ahead, Some(0));

        git_ok(&wt, &["add", "-A"]);
        git_ok(
            &wt,
            &["commit", "-q", "-m", "work\n\nLead: TC\nChange: TC-C104"],
        );
        let r4 = inspect_worktree(&cache, &wt, Some("main"), None).await;
        assert!(!r4.cache_hit);
        assert_eq!(r4.ahead, Some(1));
        assert_eq!(r4.uncommitted, Some(0));
        assert_ne!(r4.head_short, r1.head_short);
        assert_eq!(r4.trailer_leads, vec!["TC"]);

        let r5 = inspect_worktree(&cache, &wt, Some("main"), None).await;
        assert!(r5.cache_hit);
        assert_eq!(r5.ahead, Some(1));
        assert_eq!(r5.head_short, r4.head_short);
        assert_eq!(r5.trailer_leads, vec!["TC"]);
    }

    #[tokio::test]
    async fn broken_worktree_reports_git_no_answer() {
        let tmp = tempfile::tempdir().unwrap();
        let broken = tmp.path().join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join(".git"), "gitdir: /nonexistent/path/to/gitdir\n").unwrap();

        let cache = Cache::default();
        assert!(matches!(classify_git_dirs(&broken), DirKind::Broken));
        let r = inspect_worktree(&cache, &broken, None, None).await;
        assert_eq!(r.git_error.as_deref(), Some(GIT_NO_ANSWER));
        assert!(r.uncommitted.is_none());
        assert!(r.ahead.is_none());
    }

    #[test]
    fn no_git_directory_classified_separately() {
        let tmp = tempfile::tempdir().unwrap();
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(matches!(classify_git_dirs(&plain), DirKind::NoGit));
    }

    #[test]
    fn cache_file_persists_throttles_and_recovers_from_corruption() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("left-cache.json");
        let entry_path = tmp.path().join("x");

        // Corrupt file becomes an empty cache.
        std::fs::write(&file, "{ not valid json").unwrap();
        let c1 = Cache::open(Some(file.clone()));
        assert!(c1.get_any_entry(&entry_path).is_none());

        // Write one entry and save (first save always runs).
        let stamp = WorktreeStamp {
            head: FileStamp {
                mtime: None,
                len: Some(10),
                text: Some("ref: refs/heads/tc-a".into()),
            },
            index: FileStamp {
                mtime: None,
                len: None,
                text: None,
            },
            branch_ref: FileStamp {
                mtime: None,
                len: None,
                text: None,
            },
            packed_refs: FileStamp {
                mtime: None,
                len: None,
                text: None,
            },
            trunk_ref: FileStamp {
                mtime: None,
                len: None,
                text: None,
            },
            base_ref: Some("origin/main".into()),
        };
        c1.put_entry(
            entry_path.clone(),
            CachedGit {
                stamp,
                branch: Some("tc-a".into()),
                head_short: Some("abc1234".into()),
                head_ts: Some(1700000000),
                ahead: Some(2),
                trunk_ref: Some("origin/main".into()),
                trailer_leads: vec!["TC".into()],
                uncommitted: Some(3),
                read_at_unix: Some(1700000010),
                last_duration_ms: 42,
            },
        );
        assert!(c1.maybe_save(false));
        assert!(file.is_file());

        // Immediate second save without force is throttled by SAVE_EVERY (10 s).
        c1.mark_used(1700000020);
        assert!(!c1.maybe_save(false));
        assert!(c1.maybe_save(true));

        // Reopen simulates daemon restart: entry and last_used survived.
        let c2 = Cache::open(Some(file));
        let loaded = c2.get_any_entry(&entry_path).unwrap();
        assert_eq!(loaded.head_short.as_deref(), Some("abc1234"));
        assert_eq!(loaded.uncommitted, Some(3));
        assert_eq!(loaded.trailer_leads, vec!["TC"]);
        assert!(c2.used_within(1700000030, 60));
    }

    #[test]
    fn in_flight_guard_allows_only_one_read_per_worktree() {
        let cache = Cache::default();
        let p = PathBuf::from("/work-trees/one");
        let q = PathBuf::from("/work-trees/two");
        let g1 = cache.try_begin_read(&p);
        assert!(g1.is_some());
        assert!(cache.is_in_flight(&p));
        // Second claim on the same worktree is refused while first guard lives.
        assert!(cache.try_begin_read(&p).is_none());
        // Different worktree can still start concurrently.
        let g2 = cache.try_begin_read(&q);
        assert!(g2.is_some());
        // Dropping guard frees the slot.
        drop(g1);
        assert!(!cache.is_in_flight(&p));
        assert!(cache.try_begin_read(&p).is_some());
    }

    #[tokio::test]
    async fn trunk_fallback_uses_main_checkout_branch_upstream() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let origin = root.join("Eng.git");
        let repo = root.join("Eng");
        let wt = root.join("wt-eng");
        git_ok(
            &root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "lucina",
                &origin.display().to_string(),
            ],
        );
        git_ok(
            &root,
            &[
                "clone",
                "-q",
                &origin.display().to_string(),
                &repo.display().to_string(),
            ],
        );
        git_ok(&repo, &["config", "user.email", "t@t"]);
        git_ok(&repo, &["config", "user.name", "t"]);
        write(&repo, "a.txt", "1\n");
        git_ok(&repo, &["add", "-A"]);
        git_ok(&repo, &["commit", "-q", "-m", "init"]);
        git_ok(&repo, &["push", "-q", "-u", "origin", "lucina"]);
        // Remove origin/HEAD so there is neither origin/main nor origin/HEAD.
        let _ = std::fs::remove_file(repo.join(".git/refs/remotes/origin/HEAD"));
        git_ok(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "dx-test",
                &wt.display().to_string(),
                "lucina",
            ],
        );
        write(&wt, "b.txt", "2\n");
        git_ok(&wt, &["add", "-A"]);
        git_ok(&wt, &["commit", "-q", "-m", "work"]);

        let cache = Cache::default();
        let dirs = match classify_git_dirs(&wt) {
            DirKind::Ok(d) => d,
            other => panic!("expected Ok, got {other:?}"),
        };
        let trunk = resolve_trunk_cached(&cache, &dirs.common_dir, false).await;
        assert_eq!(trunk.as_deref(), Some("origin/lucina"));

        let r = inspect_worktree(&cache, &wt, None, trunk.as_deref()).await;
        assert_eq!(r.ahead, Some(1));
        assert_eq!(r.trunk_ref.as_deref(), Some("origin/lucina"));
    }

    #[test]
    fn parse_ahead_and_head_leads_ignores_older_commit_trailers() {
        let two_with_head = "bbb\0head commit\n\nLead: VS\n\x1e\
                             aaa\0older commit\n\nLead: TC\n\x1e";
        assert_eq!(
            parse_ahead_and_head_leads(two_with_head),
            (2, vec!["VS".to_string()])
        );
        let head_without_trailer = "bbb\0head commit without trailer\n\x1e\
                                    aaa\0older commit\n\nLead: TC\n\x1e";
        assert_eq!(
            parse_ahead_and_head_leads(head_without_trailer),
            (2, Vec::<String>::new())
        );
    }

    #[test]
    fn collect_leads_follows_strict_precedence() {
        let tc = vec!["TC".to_string()];
        // 1. Run id wins over dir, branch, and head trailer.
        assert_eq!(
            collect_leads(Some("VS-R100"), Some("pf-branch"), Some("la-dir"), &tc),
            vec!["VS"]
        );
        // 2. Dir prefix wins over branch prefix and head trailer.
        assert_eq!(
            collect_leads(None, Some("pf-branch"), Some("la-dir"), &tc),
            vec!["LA"]
        );
        // 3. Branch prefix wins over head trailer.
        assert_eq!(
            collect_leads(None, Some("pf-branch"), Some("feature-dir"), &tc),
            vec!["PF"]
        );
        // 4. Head trailer used only when none of the above exist.
        assert_eq!(
            collect_leads(None, Some("feature-branch"), Some("feature-dir"), &tc),
            vec!["TC"]
        );
    }

    #[test]
    fn classify_candidates_stops_promptly_on_slow_walk() {
        let candidates: Vec<Candidate> = (0..10)
            .map(|i| Candidate {
                repo: "Demo".into(),
                name: format!("wt-{i}"),
                path: PathBuf::from(format!("/nonexistent/wt-{i}")),
                canon_path: PathBuf::from(format!("/nonexistent/wt-{i}")),
                workspace: None,
            })
            .collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let timer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            cancel_bg.store(true, Ordering::Relaxed);
        });
        let t0 = Instant::now();
        let out = classify_candidates(&candidates, Some(&cancel), &|_path| {
            std::thread::sleep(Duration::from_millis(60));
            (DirKind::NoGit, None)
        });
        timer.join().unwrap();
        let took = t0.elapsed();
        assert!(took < Duration::from_millis(300), "took {took:?}");
        assert!(out.iter().any(|x| x.is_none()), "expected cancelled tail");
        assert!(out.iter().any(|x| x.is_some()), "expected early items");
    }
}
