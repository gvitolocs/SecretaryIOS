//! The seven sweeps.
//!
//! Each collector returns [`GcItem`]s and never touches the filesystem except to read. The rule that
//! runs through all of them is the one every cleanup tool that lost somebody's work learned the hard
//! way: an item is only actionable when the shield clears it, and a candidate the shield stops is
//! still reported (with the reason) rather than quietly dropped — an owner needs to know that 40 GB
//! of `/tmp` is sitting there *because* an agent has it open, not wonder where it went.
//!
//! Nothing in this module deletes. Deletion lives in `crate::clean`, behind `--apply`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use walkdir::WalkDir;

use crate::config::Config;
use crate::pressure::EffectivePolicy;
use crate::shield::{ActiveShield, ShieldDecision};
use crate::{path_bytes, Action, Category, GcItem};

/// What a collector needs to decide: the paths, the tier-adjusted thresholds, the live-process
/// shield, and the moment the run started (so one sweep is one consistent snapshot of "now").
pub struct ScanCtx<'a> {
    pub cfg: &'a Config,
    pub policy: &'a EffectivePolicy,
    pub shield: &'a ActiveShield,
    pub now: SystemTime,
    /// `/tmp` and the archive are on different filesystems, or archiving buys nothing.
    pub archive_ok: bool,
}

impl<'a> ScanCtx<'a> {
    pub fn new(
        cfg: &'a Config,
        policy: &'a EffectivePolicy,
        shield: &'a ActiveShield,
        now: SystemTime,
    ) -> Self {
        let archive_ok = archive_is_usable(cfg);
        Self {
            cfg,
            policy,
            shield,
            now,
            archive_ok,
        }
    }

    /// The dated archive directory: `lucinagc-YYYYMMDD`.
    pub fn archive_day(&self) -> PathBuf {
        let stamp = chrono::DateTime::<chrono::Utc>::from(self.now)
            .format("lucinagc-%Y%m%d")
            .to_string();
        self.cfg
            .archive_root
            .clone()
            .unwrap_or_else(|| PathBuf::from("/dev/null"))
            .join(stamp)
    }

    /// The shield's answer for a candidate, as the reason field a report shows.
    fn blocked(&self, candidate: &Path) -> Option<String> {
        match self.shield.check_path(candidate) {
            ShieldDecision::Allowed => None,
            ShieldDecision::Protected(reason) => Some(reason),
        }
    }
}

/// How deep to look for a cargo target under a standalone root, and for a project marker in a
/// worktree tree, from the root itself: `<worktrees>/<repo>/<branch>/target` is four, and a workspace
/// member built from its own directory lives two deeper (`<branch>/crates/<m>/target`) — six. Shallow
/// enough that a stray archive of someone's home directory does not become a Tuesday, and the walk
/// never descends into build output anyway ([`is_output_tree`] cuts those branches).
const STANDALONE_MAX_DEPTH: usize = 3;
const WORKTREE_MAX_DEPTH: usize = 6;
/// How far inside a candidate the idleness probe goes.
const TOUCH_PROBE_DEPTH: usize = 2;

fn item(
    category: Category,
    path: PathBuf,
    bytes: u64,
    action: Action,
    reason: String,
    protected_reason: Option<String>,
) -> GcItem {
    GcItem {
        category,
        path,
        bytes,
        action,
        reason,
        protected_reason,
        command: None,
        dest: None,
    }
}

/// `PATH` lookup without shelling out: the collectors only need to know whether a maintenance
/// command exists before they plan to run it.
pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let p = PathBuf::from(program);
        return is_executable(&p).then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(p: &Path) -> bool {
    match fs::metadata(p) {
        Ok(m) => m.is_file() && m.mode() & 0o111 != 0,
        Err(_) => false,
    }
}

fn mtime_of(meta: &fs::Metadata) -> SystemTime {
    meta.modified().unwrap_or(UNIX_EPOCH)
}

/// Hours since `when`, saturating: a clock skew backwards reads as "just touched", never as
/// "ancient".
fn idle_hours(when: SystemTime, now: SystemTime) -> u64 {
    now.duration_since(when).unwrap_or(Duration::ZERO).as_secs() / 3600
}

fn idle_days(when: SystemTime, now: SystemTime) -> u64 {
    idle_hours(when, now) / 24
}

/// Is `path` a cargo target directory? Any one of the four signatures is enough: a real target is
/// written by cargo itself, and each shape below is something only cargo makes.
pub fn is_cargo_target(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let has = |name: &str| dir.join(name).symlink_metadata().is_ok();
    // The cache tag plus rustc's fingerprint file is the unambiguous case.
    if has("CACHEDIR.TAG") && has(".rustc_info.json") {
        return true;
    }
    // `debug/deps` (or `release/deps`) is what a link step writes into.
    if dir.join("debug/deps").is_dir() || dir.join("release/deps").is_dir() {
        return true;
    }
    if dir.join("incremental").is_dir() && (has(".rustc_info.json") || has("CACHEDIR.TAG")) {
        return true;
    }
    false
}

/// The directory's own modification time.
fn dir_mtime(dir: &Path) -> Option<SystemTime> {
    dir.symlink_metadata().ok().map(|m| mtime_of(&m))
}

/// Did anything at or below `dir` change at or after `since`?
///
/// The probe answers "busy" as soon as it sees one newer object, so a live build is usually caught
/// by the directory's own mtime; it stops at [`TOUCH_PROBE_DEPTH`] and after `max_stats` objects so a
/// 40 GB `node_modules` does not cost a minute. Any failure to look — a vanished entry, an unreadable
/// directory, or the stat budget running out before the tree was fully surveyed — is treated as busy,
/// never as idle: a candidate the probe could not finish reading is one the sweep refuses to delete.
/// The same rule holds when the caller re-probes an item at apply time (`crate::clean`), so a build
/// that starts after the scan makes the item read busy and it is skipped rather than removed.
pub(crate) fn touched_since(dir: &Path, since: SystemTime, max_stats: usize) -> bool {
    let top = match dir.symlink_metadata() {
        Ok(m) => m,
        Err(_) => return true,
    };
    if mtime_of(&top) > since {
        return true;
    }
    let mut queue: Vec<(PathBuf, usize)> = vec![(dir.to_path_buf(), 0)];
    let mut stats = 0usize;
    while let Some((current, depth)) = queue.pop() {
        if depth >= TOUCH_PROBE_DEPTH {
            continue;
        }
        let entries = match fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(_) => return true,
        };
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => return true,
            };
            stats += 1;
            if stats > max_stats {
                // Out of budget with nothing newer seen yet: refuse to call this idle. A directory too
                // big to finish reading is exactly the one a running tool may still be writing.
                return true;
            }
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => return true,
            };
            if mtime_of(&meta) > since {
                return true;
            }
            if meta.is_dir() {
                queue.push((entry.path(), depth + 1));
            }
        }
    }
    false
}

/// Is `dir` idle: untouched for at least `hours` before `now`, within a `max_stats`-object budget?
fn idle_for(dir: &Path, hours: u64, now: SystemTime, max_stats: usize) -> bool {
    let since = now
        .checked_sub(Duration::from_secs(hours * 3600))
        .unwrap_or(UNIX_EPOCH);
    !touched_since(dir, since, max_stats)
}

/// Names never descended into while hunting for build output: repository history is not a candidate
/// and a dependency tree is judged by the directory that owns it.
fn is_never_walked(entry: &walkdir::DirEntry) -> bool {
    entry.file_type().is_dir()
        && matches!(
            entry.file_name().to_string_lossy().as_ref(),
            ".git" | "node_modules"
        )
}

/// Build output is never a project root: a manifest inside `target` or `node_modules` belongs to a
/// vendored copy, and walking there would turn one artifact into a hundred.
fn is_output_tree(name: &str) -> bool {
    matches!(
        name,
        "target"
            | "node_modules"
            | "dist"
            | "build"
            | ".next"
            | ".nuxt"
            | ".turbo"
            | ".gradle"
            | ".venv"
            | ".mypy_cache"
            | ".pytest_cache"
            | ".ruff_cache"
            | "__pycache__"
            | ".git"
    )
}

/// A candidate another user owns cannot be removed by this sweep, and trying is a wall of errors.
fn ownership_reason(meta: &fs::Metadata) -> Option<String> {
    if owned_by_us(meta) {
        None
    } else {
        Some(format!("owned by uid {}, not this user", meta.uid()))
    }
}

/// The uid the sweep runs as: everything it acts on must be its own to remove.
fn own_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

fn owned_by_us(meta: &fs::Metadata) -> bool {
    meta.uid() == own_uid()
}

/// The device id of `path`'s nearest existing ancestor, so an absent or half-mounted root is still
/// judged by the filesystem its directory actually sits on. `None` when nothing on the way up exists.
fn dev_of_nearest_existing(path: &Path) -> Option<u64> {
    let mut probe = path.to_path_buf();
    loop {
        if let Ok(meta) = fs::metadata(&probe) {
            return Some(meta.dev());
        }
        if !probe.pop() {
            return None;
        }
    }
}

/// Whether large `/tmp` files can be archived onto storage that is genuinely separate.
///
/// The archive only buys space if it lives on a different device than everything the sweep frees, so
/// `root` is rejected when it shares a filesystem with `tmp_dir` *or* with any configured working
/// root (`standalone_target_roots`, `worktree_roots`, `sccache_dir`, `bin_backup_dir`, `state_dir`).
/// This is what stops an unmounted MyBook — where `~/mnt/mybook/archive` is just an empty directory on
/// the NVMe — from being read as usable: its `st_dev` is the working disk's, so archiving would copy
/// bytes onto the very filesystem they were freed from. `allow_same_fs_archive` is the test hook that
/// skips the whole comparison.
pub fn archive_is_usable(cfg: &Config) -> bool {
    let Some(root) = cfg.archive_root.as_ref().filter(|r| r.is_dir()) else {
        return false;
    };
    if cfg.allow_same_fs_archive {
        return true;
    }
    let Some(archive_dev) = dev_of_nearest_existing(root) else {
        return false;
    };
    let mut working: Vec<PathBuf> = Vec::new();
    working.extend(cfg.standalone_target_roots.iter().cloned());
    working.extend(cfg.worktree_roots.iter().cloned());
    working.push(cfg.sccache_dir.clone());
    working.push(cfg.bin_backup_dir.clone());
    working.push(cfg.state_dir.clone());
    working.push(cfg.tmp_dir.clone());
    for path in &working {
        if dev_of_nearest_existing(path) == Some(archive_dev) {
            return false;
        }
    }
    true
}

// 1. Standalone cargo targets ------------------------------------------------

/// Cargo `target` trees under the scratch and cache roots.
///
/// These are not projects: `~/scratch` holds throwaway clones, lane checkouts and the odd
/// half-finished experiment, and a `target` there is pure derived data. What makes the sweep safe is
/// the signature test — a directory is only a candidate if cargo itself wrote into it — so the
/// `README.md`, `.sh` and log files that sit next to a target are never in scope, and only the
/// matched directory is removed.
pub fn standalone_targets(ctx: &ScanCtx) -> Vec<GcItem> {
    let mut out = Vec::new();
    for root in Config::existing_dirs(&ctx.cfg.standalone_target_roots) {
        let mut walk = WalkDir::new(&root)
            .follow_links(false)
            .max_depth(STANDALONE_MAX_DEPTH)
            .same_file_system(true)
            .into_iter()
            .filter_entry(|e| !is_never_walked(e));
        while let Some(entry) = walk.next() {
            let Ok(entry) = entry else { continue };
            if entry.depth() == 0 || !entry.file_type().is_dir() {
                continue;
            }
            let path = entry.path();
            if !is_cargo_target(path) {
                continue;
            }
            // Matched: the whole tree is one unit, and a member's `target` inside it would be
            // counted a second time.
            walk.skip_current_dir();
            if let Some(item) = stale_target_item(ctx, path, "cargo target") {
                out.push(item);
            }
        }
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));
    out
}

fn stale_target_item(ctx: &ScanCtx, path: &Path, label: &str) -> Option<GcItem> {
    let meta = path.symlink_metadata().ok()?;
    let threshold = ctx.policy.stale_target_hours;
    if !idle_for(path, threshold, ctx.now, ctx.cfg.touch_probe_max_stats) {
        return None;
    }
    let last = dir_mtime(path).unwrap_or(UNIX_EPOCH);
    let reason = format!(
        "{label}: untouched for {}h (threshold {}h)",
        idle_hours(last, ctx.now),
        threshold
    );
    let blocked = ctx.blocked(path).or_else(|| ownership_reason(&meta));
    Some(item(
        Category::StandaloneTargets,
        path.to_path_buf(),
        path_bytes(path),
        Action::DeleteDir,
        reason,
        blocked,
    ))
}

// 2. Worktree and project artifacts -----------------------------------------

/// Build output inside git worktrees and checkouts, anchored by a project marker.
///
/// A worktree is where an agent may be compiling *right now*, so nothing here is judged by name
/// alone: the directory must sit next to a manifest (`Cargo.toml`, `package.json`, `build.gradle`,
/// `pyproject.toml`), and only the artifact directories that tooling can rebuild are candidates.
/// Source, manifests and `.git` are never named by the map below, and the shield will refuse a
/// path a running `cargo`/`node` holds open.
pub fn worktree_artifacts(ctx: &ScanCtx) -> Vec<GcItem> {
    let mut out = Vec::new();
    for root in Config::existing_dirs(&ctx.cfg.worktree_roots) {
        let walk = WalkDir::new(&root)
            .follow_links(false)
            .max_depth(WORKTREE_MAX_DEPTH)
            .same_file_system(true)
            .into_iter()
            .filter_entry(|e| {
                !e.file_type().is_dir() || !is_output_tree(&e.file_name().to_string_lossy())
            });
        for entry in walk.flatten() {
            if entry.depth() == 0 || !entry.file_type().is_dir() {
                continue;
            }
            let dir = entry.path();
            for (artifact, kind) in artifacts_in(dir) {
                let Some(meta) = fs::symlink_metadata(&artifact).ok() else {
                    continue;
                };
                if !meta.is_dir()
                    || !idle_for(
                        &artifact,
                        ctx.policy.worktree_artifact_hours,
                        ctx.now,
                        ctx.cfg.touch_probe_max_stats,
                    )
                {
                    continue;
                }
                let blocked = ctx.blocked(&artifact).or_else(|| ownership_reason(&meta));
                out.push(item(
                    Category::WorktreeArtifacts,
                    artifact.clone(),
                    path_bytes(&artifact),
                    Action::DeleteDir,
                    format!(
                        "rebuildable {kind} output idle {}h (threshold {}h)",
                        idle_hours(mtime_of(&meta), ctx.now),
                        ctx.policy.worktree_artifact_hours
                    ),
                    blocked,
                ));
            }
        }
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));
    out
}

/// The artifact directories a marker implies, all of them named children so a match cannot reach
/// into unrelated parts of a tree.
fn artifacts_in(dir: &Path) -> Vec<(PathBuf, &'static str)> {
    fn present(dir: &Path, names: &[(&str, &'static str)], out: &mut Vec<(PathBuf, &'static str)>) {
        for (name, kind) in names {
            let child = dir.join(name);
            if child.symlink_metadata().is_ok() {
                out.push((child, kind));
            }
        }
    }

    let mut found = Vec::new();
    if dir.join("Cargo.toml").is_file() {
        // The top-level manifest's own `target`. A workspace member's `target` is not collected here:
        // the caller's walk reaches the member directory within `WORKTREE_MAX_DEPTH` and applies this
        // same rule to it, so naming it from the parent would add it twice.
        present(dir, &[("target", "cargo")], &mut found);
    }
    if dir.join("package.json").is_file() {
        present(
            dir,
            &[
                ("node_modules", "node"),
                (".next", "node"),
                (".nuxt", "node"),
                (".turbo", "node"),
                ("dist", "node"),
            ],
            &mut found,
        );
    }
    if dir.join("build.gradle").is_file() || dir.join("build.gradle.kts").is_file() {
        present(
            dir,
            &[
                ("build", "gradle"),
                ("app/build", "gradle"),
                (".gradle", "gradle"),
            ],
            &mut found,
        );
    }
    if dir.join("pyproject.toml").is_file() || dir.join("requirements.txt").is_file() {
        present(
            dir,
            &[
                (".pytest_cache", "python"),
                (".mypy_cache", "python"),
                (".ruff_cache", "python"),
            ],
            &mut found,
        );
    }
    found
}

// 3. Build caches ------------------------------------------------------------

/// `sccache` by age and by budget, plus the maintainer commands that need a tool's own knowledge:
/// `blaze gc` and `uv cache`.
///
/// A shared compile cache is the rare artifact that is worth more than the bytes it costs, so it is
/// trimmed rather than emptied: entries nobody has hit in `sccache_max_age_days` go first, then the
/// oldest until the directory fits its budget. `blaze` and `uv` are asked to prune themselves,
/// because only they know what their own index still references.
pub fn build_caches(ctx: &ScanCtx) -> Vec<GcItem> {
    let mut out = Vec::new();
    out.extend(sccache_evictions(ctx));

    if ctx.policy.enable_blaze && which("blaze").is_some() {
        out.push(external(
            Category::BuildCaches,
            "blaze",
            &["blaze", "gc"],
            "blaze's own gc: it knows which action cache entries are still referenced".to_string(),
        ));
    }
    if ctx.policy.enable_uv && which("uv").is_some() {
        // `clean` throws the whole cache away; `prune` only what the tool knows is unreferenced. The
        // high tier is still a normal sweep, so only an aggressive one (the flag, or critical) wipes
        // everything: pressure alone should not nuke a cache the owner is about to hit again.
        let sub = if ctx.policy.aggressive {
            "clean"
        } else {
            "prune"
        };
        out.push(external(
            Category::BuildCaches,
            "uv",
            &["uv", "cache", sub],
            format!("uv cache {sub}: {sub}s the wheel and source cache"),
        ));
    }
    out
}

pub fn sccache_evictions(ctx: &ScanCtx) -> Vec<GcItem> {
    let dir = match ctx.cfg.sccache_dir.as_path() {
        d if d.is_dir() => d,
        _ => return Vec::new(),
    };
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    let walk = WalkDir::new(dir)
        .follow_links(false)
        .same_file_system(true)
        .into_iter()
        .flatten();
    for entry in walk {
        if entry.depth() == 0 {
            continue;
        }
        let file_type = entry.file_type();
        // A symlink inside a cache points somewhere we do not own; a directory carries no bytes.
        if !file_type.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        total = total.saturating_add(meta.len());
        files.push((entry.path().to_path_buf(), meta.len(), mtime_of(&meta)));
    }

    let age_floor = ctx
        .now
        .checked_sub(Duration::from_secs(ctx.policy.sccache_max_age_days * 86400))
        .unwrap_or(UNIX_EPOCH);
    let cap_bytes = ctx.policy.sccache_max_gb.saturating_mul(1024 * 1024 * 1024);

    let mut by_age: Vec<&(PathBuf, u64, SystemTime)> = files.iter().collect();
    by_age.sort_by_key(|(_, _, when)| *when);

    // Age first: nobody has read these in weeks. Then the oldest until the directory fits.
    let mut evicted: BTreeSet<PathBuf> = BTreeSet::new();
    let mut remaining = total;
    for (path, len, when) in &by_age {
        if *when < age_floor {
            evicted.insert((*path).clone());
            remaining = remaining.saturating_sub(*len);
        }
    }
    for (path, len, _) in &by_age {
        if remaining <= cap_bytes {
            break;
        }
        if evicted.contains(path.as_path()) {
            continue;
        }
        evicted.insert((*path).clone());
        remaining = remaining.saturating_sub(*len);
    }

    let mut out = Vec::new();
    for (path, len, when) in &files {
        if !evicted.contains(path.as_path()) {
            continue;
        }
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let by_age_entry = *when < age_floor;
        let reason = if by_age_entry {
            format!(
                "sccache entry untouched for {}d (max age {}d)",
                idle_days(*when, ctx.now),
                ctx.policy.sccache_max_age_days
            )
        } else {
            format!(
                "sccache over its {} GiB budget: evicted LRU entry ({}d idle), cache was {} GiB",
                ctx.policy.sccache_max_gb,
                idle_days(*when, ctx.now),
                total / (1024 * 1024 * 1024)
            )
        };
        let blocked = ctx.blocked(path).or_else(|| ownership_reason(&meta));
        out.push(item(
            Category::BuildCaches,
            path.clone(),
            *len,
            Action::DeleteFile,
            reason,
            blocked,
        ));
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));
    out
}

fn external(category: Category, program: &str, argv: &[&str], reason: String) -> GcItem {
    let path = which(program).unwrap_or_else(|| PathBuf::from(program));
    let mut it = item(category, path, 0, Action::ExternalCommand, reason, None);
    it.command = Some(argv.iter().map(|a| a.to_string()).collect());
    it
}

// 4. Agent and vibe-coding debris -------------------------------------------

/// Agent debug logs and the rollback binaries install scripts leave behind.
///
/// Every agent that runs on this host writes a verbose log per session, and every deploy keeps the
/// binary it replaced. Both are kept deliberately by the tools that make them and forgotten by
/// everyone: the log side is a plain age cut, and the binary side keeps the newest copies per base
/// name so a rollback is always still possible.
pub fn agent_debris(ctx: &ScanCtx) -> Vec<GcItem> {
    let mut out = Vec::new();
    let age_floor = ctx
        .now
        .checked_sub(Duration::from_secs(ctx.policy.agent_log_days * 86400))
        .unwrap_or(UNIX_EPOCH);
    for dir in Config::existing_dirs(&ctx.cfg.agent_log_dirs) {
        let walk = WalkDir::new(&dir)
            .follow_links(false)
            .same_file_system(true)
            .max_depth(4)
            .into_iter()
            .filter_entry(|e| !is_never_walked(e))
            .flatten();
        for entry in walk {
            if entry.depth() == 0 || !entry.file_type().is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if mtime_of(&meta) >= age_floor {
                continue;
            }
            let path = entry.path().to_path_buf();
            let blocked = ctx.blocked(&path).or_else(|| ownership_reason(&meta));
            out.push(item(
                Category::AgentDebris,
                path,
                meta.len(),
                Action::DeleteFile,
                format!(
                    "agent log older than {}d ({}d)",
                    ctx.policy.agent_log_days,
                    idle_days(mtime_of(&meta), ctx.now)
                ),
                blocked,
            ));
        }
    }
    out.extend(rollback_backups(ctx));
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));
    out
}

/// `*.bak-<stamp>` files in the bin directory, grouped by the name that was replaced: the newest
/// `keep_bin_backups` stay, the rest are bytes nobody will ever roll back to.
fn rollback_backups(ctx: &ScanCtx) -> Vec<GcItem> {
    let dir = match fs::read_dir(&ctx.cfg.bin_backup_dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut groups: BTreeMap<String, Vec<(PathBuf, u64, SystemTime)>> = BTreeMap::new();
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some((base, _)) = name.split_once(".bak-") else {
            continue;
        };
        // A name that begins with `.bak-` has no binary before it: `base` is empty and the entry is a
        // stray dotfile, not a rollback copy of anything.
        if base.is_empty() {
            continue;
        }
        // `symlink_metadata` so a link standing in for a backup is seen as a link: `is_file()` is false
        // for it, and following it would group and later unlink a file we do not own.
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        groups.entry(base.to_string()).or_default().push((
            entry.path(),
            meta.len(),
            mtime_of(&meta),
        ));
    }

    let keep = ctx.policy.keep_bin_backups.max(1);
    let mut out = Vec::new();
    for (base, mut copies) in groups {
        copies.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        for (index, (path, len, when)) in copies.iter().enumerate() {
            if index < keep {
                continue;
            }
            let meta = match fs::symlink_metadata(path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let blocked = ctx.blocked(path).or_else(|| ownership_reason(&meta));
            out.push(item(
                Category::AgentDebris,
                path.clone(),
                *len,
                Action::DeleteFile,
                format!(
                    "superseded rollback copy of {base}: kept {} newer ({})",
                    index,
                    chrono::DateTime::<chrono::Utc>::from(*when).format("%Y-%m-%dT%H:%M:%SZ")
                ),
                blocked,
            ));
        }
    }
    out
}

// 5. Docker ------------------------------------------------------------------

/// Docker build cache and dangling images, planned as commands so the daemon decides the details.
///
/// The line this collector never crosses is stated in the reason strings: containers and volumes are
/// somebody's running service and somebody's data, so only `builder`/`image` prune is ever planned,
/// and the image prune without `-a` (untagged only) is the default.
pub fn docker(ctx: &ScanCtx) -> Vec<GcItem> {
    if !ctx.policy.enable_docker || which("docker").is_none() {
        return Vec::new();
    }
    let mut out = vec![external(
        Category::Docker,
        "docker",
        &["docker", "builder", "prune", "-af", "--filter", "until=72h"],
        "build cache older than 72h; containers, networks and volumes are untouched".to_string(),
    )];
    let images: &[&str] = if ctx.policy.aggressive {
        &[
            "docker",
            "image",
            "prune",
            "-a",
            "-f",
            "--filter",
            "until=168h",
        ]
    } else {
        &["docker", "image", "prune", "-f"]
    };
    let reason = if ctx.policy.aggressive {
        "tagged and dangling images unused by any container for >168h".to_string()
    } else {
        "dangling images only: a tagged image may be what a container is about to start".to_string()
    };
    out.push(external(Category::Docker, "docker", images, reason));
    out
}

// 6. /tmp pressure -----------------------------------------------------------

/// The `/tmp` guard: idle cargo targets go, large idle files are archived before their source is
/// unlinked, and everything else is reported.
///
/// `/tmp` is where an agent drops a 3 GB model or a scratch checkout and then forgets it, and on this
/// host `/tmp` is tmpfs: those bytes are RAM the next build cannot use. But it is also the one
/// directory where a stranger's live scratch space is guaranteed to be found, so the rules are
/// strict — top level only, ours only, idle only, and an unrecognised file is never deleted, only
/// named. Archiving to the MyBook is the only way a large file is removed, and it is verified before
/// the source is unlinked.
pub fn tmpfs(ctx: &ScanCtx) -> Vec<GcItem> {
    let dir = &ctx.cfg.tmp_dir;
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let idle_limit = ctx.policy.tmp_idle_hours;
    let floor = ctx
        .now
        .checked_sub(Duration::from_secs(idle_limit * 3600))
        .unwrap_or(UNIX_EPOCH);
    let large_bytes = ctx.policy.tmp_large_file_mb.saturating_mul(1024 * 1024);

    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        // A symlink's target is somebody else's business; remove it and you have followed it.
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        let file_type = meta.file_type();
        if !file_type.is_dir() && !file_type.is_file() {
            continue;
        }
        if mtime_of(&meta) >= floor {
            continue;
        }
        let blocked = ctx.blocked(&path).or_else(|| ownership_reason(&meta));
        let idle = idle_hours(mtime_of(&meta), ctx.now);

        if file_type.is_dir() {
            if !is_cargo_target(&path) {
                continue;
            }
            let bytes = path_bytes(&path);
            out.push(item(
                Category::Tmpfs,
                path,
                bytes,
                Action::DeleteDir,
                format!(
                    "cargo target in {}: idle {}h (threshold {}h)",
                    dir.display(),
                    idle,
                    idle_limit
                ),
                blocked,
            ));
            continue;
        }
        if meta.len() < large_bytes {
            // Anything smaller is not worth the risk of being wrong about it.
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if ctx.archive_ok {
            let mut it = item(
                Category::Tmpfs,
                path,
                meta.len(),
                Action::ArchiveFile,
                format!(
                    "large idle file in {} ({} MiB idle {}h): archived to the archive volume, then unlinked",
                    dir.display(),
                    meta.len() / (1024 * 1024),
                    idle
                ),
                blocked,
            );
            it.dest = Some(ctx.archive_day().join("tmp").join(name));
            out.push(it);
        } else {
            out.push(item(
                Category::Tmpfs,
                path,
                meta.len(),
                Action::ManualReview,
                format!(
                    "large idle file in {} ({} MiB idle {}h) with no archive volume mounted: not deleted",
                    dir.display(),
                    meta.len() / (1024 * 1024),
                    idle
                ),
                blocked.or_else(|| Some("no usable archive root".to_string())),
            ));
        }
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));
    out
}

// 7. System maintenance ------------------------------------------------------

/// Crash dumps the owner can remove, and the user journal.
const CRASH_DIR: &str = "/var/crash";
const CRASH_AGE_DAYS: u64 = 3;
const JOURNAL_MAX_SIZE: &str = "200M";

pub fn system_maintenance(ctx: &ScanCtx) -> Vec<GcItem> {
    let mut out = Vec::new();
    let floor = ctx
        .now
        .checked_sub(Duration::from_secs(CRASH_AGE_DAYS * 86400))
        .unwrap_or(UNIX_EPOCH);
    if let Ok(entries) = fs::read_dir(CRASH_DIR) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if !meta.is_file()
                || !path
                    .file_name()
                    .map(|n| n.to_string_lossy().ends_with(".crash"))
                    .unwrap_or(false)
                || mtime_of(&meta) >= floor
            {
                continue;
            }
            // apport writes these root-owned; only a dump this user may unlink is a candidate.
            let writable = owned_by_us(&meta) && meta.mode() & 0o200 != 0;
            let blocked = ctx
                .blocked(&path)
                .or_else(|| ownership_reason(&meta))
                .or_else(|| (!writable).then(|| format!("not writable by uid {}", own_uid())));
            out.push(item(
                Category::SystemMaintenance,
                path,
                meta.len(),
                Action::DeleteFile,
                format!(
                    "crash report older than {}d ({}d)",
                    CRASH_AGE_DAYS,
                    idle_days(mtime_of(&meta), ctx.now)
                ),
                blocked,
            ));
        }
    }
    if ctx.policy.enable_journal && which("journalctl").is_some() {
        out.push(external(
            Category::SystemMaintenance,
            "journalctl",
            &["journalctl", "--user", &format!("--vacuum-size={JOURNAL_MAX_SIZE}")],
            format!(
                "caps the user journal at {JOURNAL_MAX_SIZE}; the system journal needs root and is left alone"
            ),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The unmounted-MyBook case: `~/mnt/mybook/archive` is a real (empty) directory, but because the
    /// book is not mounted it lives on the same NVMe as a working root. `tmp_dir` is pointed at a path
    /// on a genuinely different filesystem (`/proc` is procfs) so a check that only compared against
    /// `tmp_dir` — the old behaviour — would wrongly call the archive usable.
    #[test]
    fn archive_sharing_a_working_root_device_is_not_usable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = Config::default_for_home(dir.path());
        cfg.allow_same_fs_archive = false;
        let archive = dir.path().join("mnt/mybook/archive");
        let scratch = dir.path().join("scratch");
        fs::create_dir_all(&archive).expect("archive dir");
        fs::create_dir_all(&scratch).expect("scratch dir");
        cfg.archive_root = Some(archive.clone());
        cfg.standalone_target_roots = vec![scratch];
        // A different filesystem than the tempdir, so it is not what trips the check.
        cfg.tmp_dir = PathBuf::from("/proc/self/nonexistent-leaf");

        assert!(
            !archive_is_usable(&cfg),
            "an archive on the working disk's device must read as unusable"
        );
    }

    /// The same fixture, with the whole scratch tree removed from the working roots: now the archive's
    /// device is not shared with any configured root, so it is usable again. Proves the check is the
    /// shared-device test and not a blanket refusal.
    #[test]
    fn archive_on_its_own_device_is_usable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = Config::default_for_home(dir.path());
        cfg.allow_same_fs_archive = false;
        let archive = dir.path().join("mnt/mybook/archive");
        fs::create_dir_all(&archive).expect("archive dir");
        cfg.archive_root = Some(archive);
        cfg.standalone_target_roots = vec![PathBuf::from("/proc/self/nonexistent-leaf")];
        cfg.worktree_roots = vec![PathBuf::from("/proc/self/nonexistent-leaf")];
        cfg.sccache_dir = PathBuf::from("/proc/self/nonexistent-leaf");
        cfg.bin_backup_dir = PathBuf::from("/proc/self/nonexistent-leaf");
        cfg.state_dir = PathBuf::from("/proc/self/nonexistent-leaf");
        cfg.tmp_dir = PathBuf::from("/proc/self/nonexistent-leaf");

        assert!(
            archive_is_usable(&cfg),
            "an archive sharing a device with nothing is usable"
        );
    }
}
