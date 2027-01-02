//! `GET /left` and `lagent left`: one fast view of every unfinished worktree and registered
//! workspace, with its git state, its newest agent (how it ended in one word), and the exact
//! command that goes on with it.
//!
//! Git is queried in parallel (at most [`MAX_CONCURRENT_GIT`] processes at once, each bounded
//! to [`GIT_TIMEOUT`]). What is known about a worktree's commit, age, commits-ahead and `Lead:`
//! trailers is cached against the modification times (and sizes, plus loose ref text) of its
//! `HEAD`, its `index`, its branch ref, `packed-refs`, and the repo's trunk ref; uncommitted
//! files are always asked.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use futures_util::stream::{self, StreamExt};
use lucina_agents::events::SYSTEM_ERROR_PREFIX;
use lucina_agents::ids::{parse_id, Kind};
use lucina_agents::workspace::WorkspaceRecord;
use lucina_agents::{AgentStatus, TimelineItem};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use super::Manager;
use crate::trunks;

/// Most git subprocesses allowed in flight at once.
pub const MAX_CONCURRENT_GIT: usize = 16;
/// Hard timeout for every git subprocess.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(3);
/// Error label shown when a worktree's git cannot be read or times out.
pub const GIT_NO_ANSWER: &str = "git: no answer";
/// Maximum distinct `Lead:` trailer values stored per worktree.
const MAX_LEADS: usize = 8;

/// Query parameters for `GET /left`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LeftQuery {
    /// Keep only worktrees matching this lead code (from run id, branch prefix, or `Lead:` trailer).
    pub lead: Option<String>,
    /// Keep only worktrees in this repository (case-insensitive).
    pub repo: Option<String>,
    /// Keep only worktrees belonging to this session (`--mine`).
    pub session: Option<String>,
    /// Include merged and clean worktrees.
    pub all: Option<bool>,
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
    pub total_count: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub elapsed_ms: u64,
}

/// Lightweight fingerprint for a git metadata file (mtime + size + optional short text).
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    mtime: Option<SystemTime>,
    len: Option<u64>,
    text: Option<String>,
}

/// The full cache key for everything derived from HEAD/refs/commits of one worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorktreeStamp {
    head: FileStamp,
    index: FileStamp,
    branch_ref: FileStamp,
    packed_refs: FileStamp,
    trunk_ref: FileStamp,
    base_ref: Option<String>,
}

/// Cached commit/branch facts for one worktree (uncommitted files are never cached).
#[derive(Debug, Clone)]
struct CachedGit {
    stamp: WorktreeStamp,
    branch: Option<String>,
    head_short: Option<String>,
    head_ts: Option<i64>,
    ahead: Option<usize>,
    trunk_ref: Option<String>,
    trailer_leads: Vec<String>,
}

#[derive(Debug, Clone)]
struct CachedTrunk {
    config_mtime: Option<SystemTime>,
    origin_head: FileStamp,
    packed_refs: FileStamp,
    base_ref: String,
}

/// In-memory cache kept on the daemon's `Inner`.
#[derive(Default)]
pub(super) struct Cache {
    entries: Mutex<HashMap<PathBuf, CachedGit>>,
    trunks: Mutex<HashMap<PathBuf, CachedTrunk>>,
}

impl Cache {
    fn get_entry(&self, path: &Path, stamp: &WorktreeStamp) -> Option<CachedGit> {
        let map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.get(path)?;
        if &entry.stamp == stamp {
            Some(entry.clone())
        } else {
            None
        }
    }

    fn put_entry(&self, path: PathBuf, entry: CachedGit) {
        let mut map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        map.insert(path, entry);
    }

    fn retain_entries(&self, alive: &HashSet<PathBuf>) {
        let mut map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|k, _| alive.contains(k));
    }

    fn get_trunk(&self, common_dir: &Path, cfg_m: Option<SystemTime>, origin_head: &FileStamp, packed: &FileStamp) -> Option<String> {
        let map = self.trunks.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.get(common_dir)?;
        if entry.config_mtime == cfg_m && &entry.origin_head == origin_head && &entry.packed_refs == packed {
            Some(entry.base_ref.clone())
        } else {
            None
        }
    }

    fn put_trunk(&self, common_dir: PathBuf, entry: CachedTrunk) {
        let mut map = self.trunks.lock().unwrap_or_else(|p| p.into_inner());
        map.insert(common_dir, entry);
    }
}

/// Resolved `.git` directory and common dir for a worktree (zero subprocesses).
#[derive(Debug, Clone)]
struct GitDirs {
    git_dir: PathBuf,
    common_dir: PathBuf,
}

fn resolve_git_dirs(worktree: &Path) -> Option<GitDirs> {
    let dot_git = worktree.join(".git");
    let meta = std::fs::symlink_metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let content = std::fs::read_to_string(&dot_git).ok()?;
        let first = content.lines().next()?.trim();
        let raw = first.strip_prefix("gitdir:")?.trim();
        if raw.is_empty() {
            return None;
        }
        let p = Path::new(raw);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            worktree.join(p)
        }
    } else {
        return None;
    };
    if !git_dir.is_dir() {
        return None;
    }
    let common_file = git_dir.join("commondir");
    let common_dir = if common_file.is_file() {
        let raw = std::fs::read_to_string(&common_file).ok()?;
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
        return None;
    }
    Some(GitDirs { git_dir, common_dir })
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
        std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
    } else {
        None
    };
    FileStamp {
        mtime: meta.modified().ok(),
        len: Some(meta.len()),
        text,
    }
}

fn parse_head_branch(head_text: Option<&str>) -> Option<String> {
    let t = head_text?.trim();
    let b = t.strip_prefix("ref: refs/heads/")?.trim();
    (!b.is_empty()).then(|| b.to_string())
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

fn repo_root_from_common(common_dir: &Path) -> PathBuf {
    let canon = std::fs::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf());
    if canon.file_name().is_some_and(|n| n == ".git") {
        canon.parent().map(Path::to_path_buf).unwrap_or(canon)
    } else {
        canon
    }
}

/// Resolve the trunk base ref for a repo's common dir, caching across worktrees and calls.
async fn resolve_trunk_cached(cache: &Cache, common_dir: &Path) -> Option<String> {
    let cfg_m = std::fs::metadata(common_dir.join("config"))
        .ok()
        .and_then(|m| m.modified().ok());
    let origin_head = stat_file(&common_dir.join("refs/remotes/origin/HEAD"), true);
    let packed = stat_file(&common_dir.join("packed-refs"), false);
    if let Some(cached) = cache.get_trunk(common_dir, cfg_m, &origin_head, &packed) {
        return Some(cached);
    }
    let root = repo_root_from_common(common_dir);
    let resolved = tokio::time::timeout(
        GIT_TIMEOUT,
        tokio::task::spawn_blocking(move || trunks::resolve(&root).map(|t| t.base_ref())),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .flatten();
    if let Some(base_ref) = resolved {
        cache.put_trunk(
            common_dir.to_path_buf(),
            CachedTrunk {
                config_mtime: cfg_m,
                origin_head,
                packed_refs: packed,
                base_ref: base_ref.clone(),
            },
        );
        return Some(base_ref);
    }
    // Fast file-based fallback if `trunks::resolve` failed or timed out.
    if let Some(t) = origin_head.text.as_deref().and_then(|s| s.strip_prefix("ref: refs/remotes/")) {
        return Some(t.trim().to_string());
    }
    for candidate in ["refs/remotes/origin/main", "refs/remotes/origin/master"] {
        if common_dir.join(candidate).is_file() {
            return Some(candidate.trim_start_matches("refs/remotes/").to_string());
        }
    }
    for candidate in ["refs/heads/main", "refs/heads/master"] {
        if common_dir.join(candidate).is_file() {
            return Some(candidate.trim_start_matches("refs/heads/").to_string());
        }
    }
    None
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

/// Run a single git command bounded by [`GIT_TIMEOUT`], returning stdout on exit 0.
async fn run_git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.quotePath=false",
            "-c",
            "color.ui=false",
        ])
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

/// Extract the two-letter lead prefix from a branch name like `tc-agent-left` or `la/fix`.
pub fn extract_branch_lead(branch: &str) -> Option<String> {
    let b = branch.as_bytes();
    if b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1].is_ascii_alphabetic()
        && (b[2] == b'-' || b[2] == b'/')
    {
        Some(branch[..2].to_ascii_uppercase())
    } else {
        None
    }
}

/// Parse commit count and distinct `Lead:` trailer values from `git log --format=%H%x00%B%x1e`.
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
        }
    }
    (count, leads)
}

/// Classify an agent's status and failure text into one of the seven words:
/// `running`, `quota`, `refused`, `error`, `stopped`, `done`, `none`.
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

    // No agent, with uncommitted files, unmerged commits, or a git error.
    let next = format!("review: lagent workspace diff {target}");
    (3, next, false)
}

#[derive(Clone)]
struct AgentSnap {
    id: String,
    workspace_id: Option<String>,
    canon_cwd: PathBuf,
    title: Option<String>,
    provider: String,
    end: AgentEnd,
    updated_at: String,
    archived: bool,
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
            git_error: Some(GIT_NO_ANSWER.to_string()),
            cache_hit: false,
        }
    }
}

#[cfg(test)]
async fn inspect_worktree(
    cache: &Cache,
    path: &Path,
    explicit_base: Option<&str>,
    pre_resolved_trunk: Option<&str>,
) -> GitResult {
    let dirs = path.is_dir().then(|| resolve_git_dirs(path)).flatten();
    inspect_worktree_with_dirs(cache, path, dirs, explicit_base, pre_resolved_trunk).await
}

async fn inspect_worktree_with_dirs(
    cache: &Cache,
    path: &Path,
    dirs: Option<GitDirs>,
    explicit_base: Option<&str>,
    pre_resolved_trunk: Option<&str>,
) -> GitResult {
    let Some(dirs) = dirs else {
        return GitResult::no_answer(None);
    };
    let base_ref = match explicit_base {
        Some(b) if !b.trim().is_empty() => Some(b.trim().to_string()),
        _ => match pre_resolved_trunk {
            Some(t) => Some(t.to_string()),
            None => resolve_trunk_cached(cache, &dirs.common_dir).await,
        },
    };
    let (stamp, branch) = build_stamp(&dirs, base_ref.as_deref());

    // Uncommitted files are always asked.
    let Some(status_out) = run_git(path, &["status", "--porcelain", "--untracked-files=normal"]).await
    else {
        return GitResult::no_answer(branch);
    };
    let uncommitted = count_porcelain_lines(&status_out);

    if let Some(hit) = cache.get_entry(path, &stamp) {
        return GitResult {
            branch: hit.branch,
            head_short: hit.head_short,
            head_ts: hit.head_ts,
            uncommitted: Some(uncommitted),
            ahead: hit.ahead,
            trunk_ref: hit.trunk_ref,
            trailer_leads: hit.trailer_leads,
            git_error: None,
            cache_hit: true,
        };
    }

    // Cache miss: ask HEAD short hash + commit timestamp, and ahead + Lead: trailers.
    let Some(head_out) = run_git(path, &["log", "-1", "--format=%h%x09%ct", "HEAD"]).await else {
        return GitResult::no_answer(branch);
    };
    let mut parts = head_out.trim().split('\t');
    let head_short = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
    let head_ts = parts.next().and_then(|s| s.parse::<i64>().ok());

    let (ahead, trailer_leads) = if let Some(base) = base_ref.as_deref() {
        let range = format!("{base}..HEAD");
        match run_git(path, &["log", "--format=%H%x00%B%x1e", &range]).await {
            Some(out) => {
                let (c, l) = parse_ahead_and_leads(&out);
                (Some(c), l)
            }
            None => (None, Vec::new()),
        }
    } else {
        (None, Vec::new())
    };

    let cached = CachedGit {
        stamp,
        branch: branch.clone(),
        head_short: head_short.clone(),
        head_ts,
        ahead,
        trunk_ref: base_ref.clone(),
        trailer_leads: trailer_leads.clone(),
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
        git_error: None,
        cache_hit: false,
    }
}

fn discover_candidates(
    wt_root: &Path,
    workspaces: Vec<WorkspaceRecord>,
    project_name: impl Fn(&WorkspaceRecord) -> String,
) -> Vec<Candidate> {
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut by_canon: HashMap<PathBuf, usize> = HashMap::new();

    if let Ok(repos) = std::fs::read_dir(wt_root) {
        let mut repo_dirs: Vec<(String, PathBuf)> = repos
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    return None;
                }
                let p = e.path();
                p.is_dir().then_some((name, p))
            })
            .collect();
        repo_dirs.sort_by(|a, b| a.0.cmp(&b.0));

        for (repo, repo_path) in repo_dirs {
            let Ok(entries) = std::fs::read_dir(&repo_path) else {
                continue;
            };
            let mut wt_dirs: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with('.') {
                        return None;
                    }
                    let p = e.path();
                    p.is_dir().then_some((name, p))
                })
                .collect();
            wt_dirs.sort_by(|a, b| a.0.cmp(&b.0));

            for (name, path) in wt_dirs {
                let canon_path = canon_or_raw(&path);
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
        }
    }

    for w in workspaces {
        let path = PathBuf::from(&w.cwd);
        let canon_path = canon_or_raw(&path);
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

fn collect_leads(run_id: Option<&str>, branch: Option<&str>, trailer_leads: &[String]) -> Vec<String> {
    let mut leads = Vec::new();
    let mut push = |l: String| {
        let u = l.to_ascii_uppercase();
        if !u.is_empty() && !leads.contains(&u) {
            leads.push(u);
        }
    };
    if let Some(r) = run_id {
        if let Some(p) = parse_id(r) {
            push(p.prefix);
        }
    }
    if let Some(b) = branch {
        if let Some(l) = extract_branch_lead(b) {
            push(l);
        }
    }
    for t in trailer_leads {
        push(t.clone());
    }
    leads
}

fn agent_failure_text(a: &super::Agent) -> String {
    let last_item = a.rows.iter().rev().find_map(|r| match &r.item {
        TimelineItem::Error { message } => Some(message.clone()),
        TimelineItem::AssistantMessage { text, .. } if text.starts_with(SYSTEM_ERROR_PREFIX) => {
            Some(text.clone())
        }
        _ => None,
    });
    format!(
        "{}\n{}",
        a.record.last_error.clone().unwrap_or_default(),
        last_item.unwrap_or_default()
    )
}

impl Manager {
    /// One list of unfinished worktrees and registered workspaces (`GET /left`).
    pub async fn left(&self, q: LeftQuery) -> LeftReport {
        let start = Instant::now();
        let wt_root = self.inner.workspaces.config().wt_root.clone();
        let workspaces = self.inner.workspaces.list(true);
        let ws_reg = &self.inner.workspaces;
        let mut candidates = discover_candidates(&wt_root, workspaces, |w| ws_reg.project_name(w));

        // Snapshot non-internal agents without holding the mutex across awaits.
        let agents: Vec<AgentSnap> = {
            let map = self.lock();
            map.values()
                .filter(|a| !a.record.internal)
                .map(|a| {
                    let failure = if a.k.status == AgentStatus::Error {
                        agent_failure_text(a)
                    } else {
                        String::new()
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
                    AgentSnap {
                        id: a.record.id.clone(),
                        workspace_id: a.record.workspace_id.clone(),
                        canon_cwd: canon_or_raw(Path::new(&a.record.cwd)),
                        title: a.record.title.clone(),
                        provider: a.record.provider.clone(),
                        end: classify_agent_end(a.k.status, &failure),
                        updated_at: a.record.updated_at.clone(),
                        archived: a.record.archived_at.is_some(),
                        session_ids,
                    }
                })
                .collect()
        };

        // Build lookup indexes for agents.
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

        // Filter by --repo and --mine before running git commands.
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
                        (!a.archived, a.updated_at.as_str(), a.id.as_str())
                            > (!b.archived, b.updated_at.as_str(), b.id.as_str())
                    }
                };
                if replace {
                    best = Some(a);
                }
            }
            best
        };

        if let Some(rf) = &repo_filter {
            candidates.retain(|c| c.repo.to_ascii_lowercase() == *rf);
        }
        if let Some(sf) = &session_filter {
            candidates.retain(|c| {
                let wid = c.workspace.as_ref().map(|w| w.workspace_id.as_str());
                if let Some(wid) = wid {
                    if task_sessions.get(wid) == Some(&sf.as_str()) {
                        return true;
                    }
                    if live_sessions.get(wid).map(String::as_str) == Some(sf.as_str()) {
                        return true;
                    }
                }
                match_agent(c).is_some_and(|a| a.session_ids.iter().any(|s| s == sf))
            });
        }

        // Pre-resolve GitDirs once per candidate and resolve trunk once per unique common_dir in parallel.
        let mut unique_commons: HashSet<PathBuf> = HashSet::new();
        let cand_dirs: Vec<(Candidate, Option<GitDirs>)> = candidates
            .into_iter()
            .map(|c| {
                let dirs = c.path.is_dir().then(|| resolve_git_dirs(&c.path)).flatten();
                if let Some(d) = &dirs {
                    unique_commons.insert(d.common_dir.clone());
                }
                (c, dirs)
            })
            .collect();
        let cache = &self.inner.left_cache;
        let resolved_trunks: HashMap<PathBuf, Option<String>> = stream::iter(unique_commons)
            .map(|common| async move {
                let t = resolve_trunk_cached(cache, &common).await;
                (common, t)
            })
            .buffer_unordered(MAX_CONCURRENT_GIT)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect();

        // Keep cache pruned only on full unfiltered scans so filtered runs don't evict entries.
        if repo_filter.is_none() && session_filter.is_none() {
            let alive: HashSet<PathBuf> = cand_dirs.iter().map(|(c, _)| c.path.clone()).collect();
            cache.retain_entries(&alive);
        }

        let now_unix = chrono::Utc::now().timestamp();

        let items: Vec<(Candidate, Option<AgentSnap>, GitResult)> = stream::iter(cand_dirs)
            .map(|(c, dirs)| {
                let agent = match_agent(&c).cloned();
                let explicit_base = c.workspace.as_ref().and_then(|w| w.base_ref.clone());
                let pre_trunk = dirs
                    .as_ref()
                    .and_then(|d| resolved_trunks.get(&d.common_dir).cloned().flatten());
                async move {
                    let git = inspect_worktree_with_dirs(
                        cache,
                        &c.path,
                        dirs,
                        explicit_base.as_deref(),
                        pre_trunk.as_deref(),
                    )
                    .await;
                    (c, agent, git)
                }
            })
            .buffer_unordered(MAX_CONCURRENT_GIT)
            .collect()
            .await;

        let mut cache_hits = 0usize;
        let mut cache_misses = 0usize;
        let mut merged_clean_count = 0usize;
        let mut total_count = 0usize;
        let mut rows: Vec<LeftRow> = Vec::new();

        for (c, agent_opt, git) in items {
            if git.cache_hit {
                cache_hits += 1;
            } else {
                cache_misses += 1;
            }

            let run_id = agent_opt
                .as_ref()
                .and_then(|a| a.title.as_deref())
                .and_then(extract_run_id);
            let branch = git
                .branch
                .clone()
                .or_else(|| c.workspace.as_ref().and_then(|w| w.branch.clone()));
            let leads = collect_leads(run_id.as_deref(), branch.as_deref(), &git.trailer_leads);

            if let Some(lf) = &lead_filter {
                if !leads.iter().any(|l| l == lf) {
                    continue;
                }
            }

            total_count += 1;

            let agent_end = agent_opt.as_ref().map_or(AgentEnd::None, |a| a.end);
            let agent_id = agent_opt.as_ref().map(|a| a.id.as_str());
            let workspace_id = c.workspace.as_ref().map(|w| w.workspace_id.clone());
            let target = workspace_id
                .as_deref()
                .unwrap_or_else(|| c.path.to_str().unwrap_or(""));

            let (rank, next, is_merged_clean) = rank_and_next(
                agent_end,
                agent_id,
                target,
                git.uncommitted,
                git.ahead,
                git.git_error.as_deref(),
            );

            if is_merged_clean && !include_all {
                merged_clean_count += 1;
                continue;
            }

            let head_age_secs = git
                .head_ts
                .map(|ts| now_unix.saturating_sub(ts).max(0) as u64);
            let head_age = head_age_secs.map(format_age);
            let merged = git.ahead == Some(0);

            let agent = agent_opt.map(|a| {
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
                repo: c.repo,
                name: c.name,
                path: c.path.display().to_string(),
                workspace_id,
                branch,
                head: git.head_short,
                head_age_secs,
                head_age,
                uncommitted: git.uncommitted,
                ahead: git.ahead,
                trunk: git.trunk_ref,
                merged,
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

        LeftReport {
            rows,
            merged_clean_count,
            total_count,
            cache_hits,
            cache_misses,
            elapsed_ms: start.elapsed().as_millis() as u64,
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
        assert_eq!(extract_run_id("TC-R441 lagent left"), Some("TC-R441".into()));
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
        assert_eq!(classify_agent_end(AgentStatus::Running, ""), AgentEnd::Running);
        assert_eq!(classify_agent_end(AgentStatus::Initializing, ""), AgentEnd::Running);
        assert_eq!(classify_agent_end(AgentStatus::Idle, ""), AgentEnd::Done);
        assert_eq!(classify_agent_end(AgentStatus::Closed, ""), AgentEnd::Stopped);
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
            classify_agent_end(AgentStatus::Error, "The agent daemon restarted; this run was interrupted."),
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
        let (r_cut_dirty, n_cut_dirty, h0) =
            rank_and_next(AgentEnd::Quota, Some("ag_1"), "wks_1", Some(2), Some(1), None);
        let (r_cut_clean, n_cut_clean, h1) =
            rank_and_next(AgentEnd::Refused, Some("ag_2"), "wks_2", Some(0), Some(1), None);
        let (r_done_clean, n_done_clean, h2) =
            rank_and_next(AgentEnd::Done, Some("ag_3"), "wks_3", Some(0), Some(2), None);
        let (r_done_dirty, n_done_dirty, h3) =
            rank_and_next(AgentEnd::Done, Some("ag_4"), "wks_4", Some(1), Some(2), None);
        let (r_rest, n_rest, h4) =
            rank_and_next(AgentEnd::None, None, "wks_5", Some(1), Some(0), None);
        let (r_merged, n_merged, h5) =
            rank_and_next(AgentEnd::Done, Some("ag_6"), "wks_6", Some(0), Some(0), None);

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
        git_ok(&root, &["init", "-q", "-b", "main", &repo.display().to_string()]);
        git_ok(&repo, &["config", "user.email", "t@t"]);
        git_ok(&repo, &["config", "user.name", "t"]);
        write(&repo, "a.txt", "1\n");
        git_ok(&repo, &["add", "-A"]);
        git_ok(&repo, &["commit", "-q", "-m", "init"]);
        git_ok(
            &repo,
            &["worktree", "add", "-q", "-b", "tc-one", &wt.display().to_string(), "main"],
        );

        let cache = Cache::default();
        // 1. Cold read: cache miss, 0 ahead, 0 uncommitted.
        let r1 = inspect_worktree(&cache, &wt, Some("main"), None).await;
        assert!(!r1.cache_hit);
        assert_eq!(r1.ahead, Some(0));
        assert_eq!(r1.uncommitted, Some(0));
        assert!(r1.git_error.is_none());

        // 2. Second read without changes: cache hit!
        let r2 = inspect_worktree(&cache, &wt, Some("main"), None).await;
        assert!(r2.cache_hit);
        assert_eq!(r2.ahead, Some(0));
        assert_eq!(r2.uncommitted, Some(0));
        assert_eq!(r2.head_short, r1.head_short);

        // 3. New uncommitted file: still a cache hit for commit metadata, but uncommitted updates!
        write(&wt, "dirty.txt", "hello\n");
        let r3 = inspect_worktree(&cache, &wt, Some("main"), None).await;
        assert!(r3.cache_hit);
        assert_eq!(r3.uncommitted, Some(1));
        assert_eq!(r3.ahead, Some(0));

        // 4. New commit: cache notices the move (miss), updates head, ahead, and Lead: trailer!
        git_ok(&wt, &["add", "-A"]);
        git_ok(&wt, &["commit", "-q", "-m", "work\n\nLead: TC\nChange: TC-C104"]);
        let r4 = inspect_worktree(&cache, &wt, Some("main"), None).await;
        assert!(!r4.cache_hit);
        assert_eq!(r4.ahead, Some(1));
        assert_eq!(r4.uncommitted, Some(0));
        assert_ne!(r4.head_short, r1.head_short);
        assert_eq!(r4.trailer_leads, vec!["TC"]);

        // 5. Third read after commit: cache hit again with the new commit facts.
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
        let r = inspect_worktree(&cache, &broken, None, None).await;
        assert_eq!(r.git_error.as_deref(), Some(GIT_NO_ANSWER));
        assert!(r.uncommitted.is_none());
        assert!(r.ahead.is_none());
    }
}
