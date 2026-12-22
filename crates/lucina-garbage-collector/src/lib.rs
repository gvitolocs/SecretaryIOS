//! `lucina-garbage-collector`: the disk and artifact sweep for the Lucina host.
//!
//! Seven collectors, one safety shield, one pressure-aware policy:
//!
//! - [`collectors::standalone_targets`] — cargo `target` trees under scratch and cache roots, the
//!   `cargo-target-gc` shape: only a directory that reads as a cargo target and has been idle long
//!   enough is a candidate.
//! - [`collectors::worktree_artifacts`] — build output anchored by a project marker inside a git
//!   worktree (`kondo`), so source and history are never in scope.
//! - [`collectors::build_caches`] — `sccache` by age and LRU budget, plus `blaze gc` / `uv cache`.
//! - [`collectors::agent_debris`] — agent debug logs and the `*.bak-<stamp>` rollback binaries that
//!   install scripts pile up in `~/.local/bin`.
//! - [`collectors::docker`] — build cache and dangling images, never containers or volumes.
//! - [`collectors::tmpfs`] — the `/tmp` pressure guard: stale targets go, large idle files are
//!   archived to the MyBook before their source is unlinked, anything else is only reported.
//! - [`collectors::system_maintenance`] — `/var/crash` and the user journal.
//!
//! Nothing is ever removed by a call to this library's own `scan`; deletion needs `clean --apply`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub mod collectors;
pub mod config;
pub mod history;
pub mod pressure;
pub mod shield;

pub use config::Config;
pub use history::RunRecord;
pub use pressure::{DiskUsage, EffectivePolicy, PressureTier};
pub use shield::{ActiveShield, ShieldDecision};

/// What a run would do to one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    DeleteDir,
    DeleteFile,
    /// Copy to the archive, verify the size, then unlink the source.
    ArchiveFile,
    /// Run an external maintenance command (`docker builder prune`, `uv cache prune`).
    ExternalCommand,
    /// Reported only: the collector will not act on it.
    ManualReview,
}

impl Action {
    pub fn as_str(&self) -> &'static str {
        match self {
            Action::DeleteDir => "delete-dir",
            Action::DeleteFile => "delete-file",
            Action::ArchiveFile => "archive-file",
            Action::ExternalCommand => "external-command",
            Action::ManualReview => "manual-review",
        }
    }

    /// Whether carrying out this action takes disk space away for good.
    pub fn is_destructive(&self) -> bool {
        !matches!(self, Action::ManualReview | Action::ExternalCommand)
    }
}

/// The seven sweep areas, and the names `--only` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    StandaloneTargets,
    WorktreeArtifacts,
    BuildCaches,
    AgentDebris,
    Docker,
    Tmpfs,
    SystemMaintenance,
}

impl Category {
    pub const ALL: [Category; 7] = [
        Category::StandaloneTargets,
        Category::WorktreeArtifacts,
        Category::BuildCaches,
        Category::AgentDebris,
        Category::Docker,
        Category::Tmpfs,
        Category::SystemMaintenance,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Category::StandaloneTargets => "standalone-targets",
            Category::WorktreeArtifacts => "worktree-artifacts",
            Category::BuildCaches => "build-caches",
            Category::AgentDebris => "agent-debris",
            Category::Docker => "docker",
            Category::Tmpfs => "tmpfs",
            Category::SystemMaintenance => "system-maintenance",
        }
    }

    pub fn parse(name: &str) -> Option<Category> {
        let key = name.trim().to_ascii_lowercase().replace('_', "-");
        Category::ALL
            .into_iter()
            .find(|c| c.as_str() == key || c.alias() == key)
    }

    /// The shorter spelling an owner types at a shell.
    fn alias(&self) -> &'static str {
        match self {
            Category::StandaloneTargets => "targets",
            Category::WorktreeArtifacts => "worktrees",
            Category::BuildCaches => "caches",
            Category::AgentDebris => "agents",
            Category::Docker => "docker",
            Category::Tmpfs => "tmp",
            Category::SystemMaintenance => "system",
        }
    }
}

/// One thing the sweep found: a path, what it would cost to keep, and what would be done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcItem {
    pub category: Category,
    pub path: PathBuf,
    pub bytes: u64,
    pub action: Action,
    pub reason: String,
    /// Set when the shield (or a missing archive) stopped the collector from acting. The item stays
    /// in the report: an owner deciding what to move needs to see what the sweep refused to touch.
    pub protected_reason: Option<String>,
    /// The argv for an [`Action::ExternalCommand`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// The destination for an [`Action::ArchiveFile`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest: Option<PathBuf>,
}

impl GcItem {
    pub fn actionable(&self) -> bool {
        self.protected_reason.is_none() && self.action != Action::ManualReview
    }

    pub fn reclaimable_bytes(&self) -> u64 {
        if self.actionable() && self.action.is_destructive() {
            self.bytes
        } else {
            0
        }
    }
}

/// Bytes used below `path`. Symlinks are never followed, so a link out of a candidate cannot make
/// the estimate escape the tree it is in.
pub fn path_bytes(path: &Path) -> u64 {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => return 0,
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    for entry in walkdir::WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !is_git_dir(e))
        .flatten()
    {
        if entry.file_type().is_file() {
            total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
        }
    }
    total
}

fn is_git_dir(entry: &walkdir::DirEntry) -> bool {
    entry.file_type().is_dir() && entry.file_name() == ".git"
}

// Orchestration -------------------------------------------------------------

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::process::Command;
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result};

/// Everything one sweep found, and the policy that judged it.
#[derive(Debug, Clone, Serialize)]
pub struct ScanOutcome {
    pub tier: PressureTier,
    pub use_pct: u64,
    /// The filesystem that decided the tier: pressure is read where the bytes are.
    pub worst_filesystem: PathBuf,
    pub policy: EffectivePolicy,
    pub items: Vec<GcItem>,
    /// The instant the sweep was taken. `clean --apply` re-checks each destructive item against this, so
    /// anything touched since the scan is skipped rather than removed.
    pub scanned_at: SystemTime,
}

impl ScanOutcome {
    pub fn reclaimable_bytes(&self) -> u64 {
        self.items.iter().map(GcItem::reclaimable_bytes).sum()
    }

    pub fn by_category(&self) -> BTreeMap<String, (usize, u64)> {
        let mut out: BTreeMap<String, (usize, u64)> = BTreeMap::new();
        for item in &self.items {
            let e = out
                .entry(item.category.as_str().to_string())
                .or_insert((0, 0));
            e.0 += 1;
            e.1 += item.reclaimable_bytes();
        }
        out
    }

    pub fn protected_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.protected_reason.is_some())
            .count()
    }
}

/// Reads disk pressure, builds the shield, and runs the collectors.
///
/// The shield is taken once: it is a snapshot of the process table, and a sweep that re-reads it
/// halfway through could delete a directory that a build which started five seconds ago is now
/// writing into.
pub fn scan(
    cfg: &Config,
    shield: &ActiveShield,
    aggressive: bool,
    only: Option<Category>,
    now: SystemTime,
) -> Result<ScanOutcome> {
    let (worst, usage) = worst_pressure(cfg)?;
    let tier = usage.tier();
    let policy = EffectivePolicy::for_tier(cfg, tier, aggressive);
    let ctx = collectors::ScanCtx::new(cfg, &policy, shield, now);

    let mut items = Vec::new();
    let mut run = |category: Category, collector: fn(&collectors::ScanCtx) -> Vec<GcItem>| {
        if only.is_none_or(|want| want == category) {
            items.extend(collector(&ctx));
        }
    };
    run(Category::StandaloneTargets, collectors::standalone_targets);
    run(Category::WorktreeArtifacts, collectors::worktree_artifacts);
    run(Category::BuildCaches, collectors::build_caches);
    run(Category::AgentDebris, collectors::agent_debris);
    run(Category::Docker, collectors::docker);
    run(Category::Tmpfs, collectors::tmpfs);
    run(Category::SystemMaintenance, collectors::system_maintenance);
    // The same tree can surface from two collectors (a `target` under a root that is both standalone and
    // a worktree), so collapse by resolved path before ranking: a duplicate would be deleted twice and
    // its bytes counted twice.
    let mut items = dedup_by_path(items);
    // Biggest wins first: the report is read top-down, and a 12 GB target is the reason for the run.
    items.sort_by(|a, b| {
        b.reclaimable_bytes()
            .cmp(&a.reclaimable_bytes())
            .then_with(|| a.path.cmp(&b.path))
    });

    Ok(ScanOutcome {
        tier,
        use_pct: usage.use_pct,
        worst_filesystem: worst,
        policy,
        items,
        scanned_at: now,
    })
}

/// Keeps the first item seen for each filesystem location. `canonicalize` where the object exists so two
/// spellings of one path collapse; otherwise a lexical compare of the path the collector produced.
fn dedup_by_path(items: Vec<GcItem>) -> Vec<GcItem> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let key = fs::canonicalize(&item.path).unwrap_or_else(|_| item.path.clone());
        if seen.insert(key) {
            out.push(item);
        }
    }
    out
}

/// The fullest filesystem among the places the sweep is pointed at.
///
/// Pressure is judged where the bytes are, so only the configured working roots are probed — not `/`
/// by reflex, which on a host that runs its services off the working disk would report that disk's
/// fullness even when the roots live elsewhere. A root that does not exist yet is asked of its nearest
/// existing ancestor (an absent path still sits on a filesystem). Any root sharing a device with a
/// mounted archive is skipped: filling the archive is not the working disk's problem. `/` is measured
/// only as a last resort, when no configured root resolves at all.
fn worst_pressure(cfg: &Config) -> Result<(PathBuf, DiskUsage)> {
    let mut roots: Vec<PathBuf> = Vec::new();
    roots.extend(cfg.standalone_target_roots.iter().cloned());
    roots.extend(cfg.worktree_roots.iter().cloned());
    roots.extend(cfg.agent_log_dirs.iter().cloned());
    roots.push(cfg.bin_backup_dir.clone());
    roots.push(cfg.sccache_dir.clone());
    roots.push(cfg.tmp_dir.clone());

    // The archive volume, only when it is actually mounted: a path that resolves to the working disk
    // because nothing is mounted there must not make us skip the working disk.
    let archive_dev = cfg
        .archive_root
        .as_ref()
        .filter(|r| r.is_dir())
        .and_then(|r| fs::metadata(r).ok())
        .map(|m| m.dev());

    let mut best: Option<(PathBuf, DiskUsage)> = None;
    for root in roots {
        let mut probe = root.clone();
        // An absent path still belongs to a filesystem: ask its nearest existing ancestor.
        while !probe.exists() {
            if !probe.pop() {
                break;
            }
        }
        if !probe.exists() {
            continue;
        }
        if let Some(ad) = archive_dev {
            if fs::metadata(&probe).map(|m| m.dev()).ok() == Some(ad) {
                continue;
            }
        }
        let Ok(usage) = DiskUsage::of(&probe) else {
            continue;
        };
        if best
            .as_ref()
            .map(|(_, b)| usage.use_pct > b.use_pct)
            .unwrap_or(true)
        {
            best = Some((probe, usage));
        }
    }
    match best {
        Some(found) => Ok(found),
        None => {
            let root = PathBuf::from("/");
            let usage = DiskUsage::of(&root).context(
                "no filesystem to measure: no configured root exists and even / is unreachable",
            )?;
            Ok((root, usage))
        }
    }
}

/// What a run did (or, in a dry run, would have done).
#[derive(Debug, Clone, Serialize)]
pub struct CleanReport {
    pub applied: bool,
    pub actions: usize,
    pub bytes_reclaimed: u64,
    pub by_category: BTreeMap<String, (usize, u64)>,
    pub commands: Vec<String>,
    pub errors: Vec<String>,
    pub seconds: u64,
}

/// Carries out the actionable items. With `apply == false` nothing is removed and nothing is run.
///
/// An applied run re-checks each destructive item against the filesystem as it stands now — a path that
/// has become a symlink, or that was modified after the scan, is skipped rather than removed. To also
/// re-read the live-process shield per item (the way `clean --apply` does on a real host), call
/// [`clean_with_shield_recheck`].
pub fn clean(outcome: &ScanOutcome, cfg: &Config, apply: bool) -> CleanReport {
    clean_with_shield_recheck(outcome, cfg, apply, None)
}

/// [`clean`], plus an optional `shield_recheck` invoked for every destructive item just before it is
/// acted on. The caller passes a closure answering [`ShieldDecision`] for the path *now* — on a real
/// host, `ActiveShield::from_proc()` read fresh — and anything the fresh shield now protects is skipped
/// and recorded in [`CleanReport::errors`] instead of deleted. The scan-time shield is a snapshot; this
/// closes the window between planning an item and wiping it.
pub fn clean_with_shield_recheck(
    outcome: &ScanOutcome,
    cfg: &Config,
    apply: bool,
    shield_recheck: Option<&dyn Fn(&Path) -> ShieldDecision>,
) -> CleanReport {
    let started = Instant::now();
    let mut report = CleanReport {
        applied: apply,
        actions: 0,
        bytes_reclaimed: 0,
        by_category: BTreeMap::new(),
        commands: Vec::new(),
        errors: Vec::new(),
        seconds: 0,
    };
    for item in &outcome.items {
        if !item.actionable() {
            continue;
        }
        if apply && item.action.is_destructive() {
            if let Err(reason) = revalidate(item, cfg, outcome.scanned_at, shield_recheck) {
                // A dry run reports the plan; only an applied run refuses an item that changed under it.
                report
                    .errors
                    .push(format!("skipped {}: {reason}", item.path.display()));
                continue;
            }
        }
        report.actions += 1;
        let gained = apply_item(item, cfg, apply, &mut report);
        report.bytes_reclaimed += gained;
        let e = report
            .by_category
            .entry(item.category.as_str().to_string())
            .or_insert((0, 0));
        e.0 += 1;
        e.1 += gained;
    }
    report.seconds = started.elapsed().as_secs();
    report
}

/// Re-examines a destructive item at apply time: still the plain file or directory the scan named, still
/// outside the live-process shield, and untouched since the snapshot. Any failure to confirm returns the
/// reason it must not be removed.
fn revalidate(
    item: &GcItem,
    cfg: &Config,
    scanned_at: SystemTime,
    shield_recheck: Option<&dyn Fn(&Path) -> ShieldDecision>,
) -> Result<(), String> {
    let meta =
        fs::symlink_metadata(&item.path).map_err(|e| format!("it is gone or unreadable ({e})"))?;
    // The shield refused symlinks at scan time; if one appeared since, deleting it would follow it.
    if meta.file_type().is_symlink() {
        return Err("it has become a symlink".to_string());
    }
    let mtime = meta.modified().ok();
    match item.action {
        Action::DeleteDir if !meta.is_dir() => {
            return Err("it is no longer a directory".to_string())
        }
        Action::DeleteFile if !meta.is_file() => return Err("it is no longer a file".to_string()),
        Action::ArchiveFile if !meta.is_file() => {
            return Err("it is no longer a regular file".to_string())
        }
        _ => {}
    }
    if let Some(recheck) = shield_recheck {
        if let ShieldDecision::Protected(reason) = recheck(&item.path) {
            return Err(format!("now held by a live process ({reason})"));
        }
    }
    // Anything written since the scan means the object is live again — a build kicked off while the plan
    // sat on screen. Fail closed: skip it and let the next sweep re-judge. A directory is surveyed inside
    // (its own mtime moves less readily than a child's); a single file is judged by its own mtime, since
    // there is nothing below it to walk.
    let touched = match item.action {
        Action::DeleteDir => {
            collectors::touched_since(&item.path, scanned_at, cfg.touch_probe_max_stats)
        }
        _ => mtime.map(|m| m > scanned_at).unwrap_or(true),
    };
    if touched {
        return Err("it was modified after the scan".to_string());
    }
    Ok(())
}

/// Bytes this item gives back. A dry run returns the estimate, an applied run returns it only once
/// the object is really gone.
fn apply_item(item: &GcItem, cfg: &Config, apply: bool, report: &mut CleanReport) -> u64 {
    if !apply {
        if let Some(command) = &item.command {
            report.commands.push(command.join(" "));
        }
        return item.bytes;
    }
    let result = match item.action {
        Action::DeleteDir => remove_dir(&item.path),
        Action::DeleteFile => {
            let len = fs::symlink_metadata(&item.path)
                .map(|m| m.len())
                .unwrap_or(item.bytes);
            match fs::remove_file(&item.path) {
                Ok(()) => Ok(len),
                Err(e) => {
                    Err(anyhow::Error::new(e).context(format!("removing {}", item.path.display())))
                }
            }
        }
        Action::ArchiveFile => archive_file(item, cfg),
        Action::ExternalCommand => run_command(item, report),
        Action::ManualReview => Ok(0),
    };
    match result {
        Ok(bytes) => bytes,
        Err(e) => {
            // A busy mount, a vanished file, a daemon that is not up: report and carry on. The next
            // sweep sees the same thing and an owner sees the same line in the log.
            report.errors.push(format!("{e:#}"));
            0
        }
    }
}

fn remove_dir(path: &Path) -> Result<u64> {
    // The shield refused symlinks; double-checked here because the tree may have changed since.
    let meta =
        fs::symlink_metadata(path).with_context(|| format!("inspecting {}", path.display()))?;
    anyhow::ensure!(meta.is_dir(), "{} is not a directory", path.display());
    let bytes = path_bytes(path);
    fs::remove_dir_all(path).with_context(|| format!("removing tree {}", path.display()))?;
    Ok(bytes)
}

/// Copy to the archive atomically, verify, then unlink the source. A file is only ever lost once its
/// proven copy is on disk and recorded in the manifest.
///
/// The source must be a regular file, and the destination is opened with `create_new` so an existing
/// file *or* a planted symlink there is refused without a check-then-use race. The bytes are streamed,
/// the destination fsynced, and the size plus the source's own mtime re-checked before a single byte of
/// the source is removed. Any failure after the destination is created deletes that partial copy and
/// leaves the source exactly where it was.
fn archive_file(item: &GcItem, cfg: &Config) -> Result<u64> {
    let dest = item
        .dest
        .as_ref()
        .context("archive item carries no destination")?;

    // Archiving through a symlink would copy (and then unlink) a target we do not own.
    let src_meta = fs::symlink_metadata(&item.path)
        .with_context(|| format!("inspecting {}", item.path.display()))?;
    anyhow::ensure!(
        src_meta.is_file(),
        "{} is not a regular file: nothing archived",
        item.path.display()
    );
    let source_len = src_meta.len();
    let source_mtime = src_meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    // `create_new` fails on an existing path (file or symlink) before writing to it, so a pre-planted
    // destination is refused rather than followed or clobbered.
    let mut dest_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .with_context(|| format!("creating archive destination {}", dest.display()))?;

    // From here the copy is ours: on any failure below, remove it and keep the source.
    if let Err(e) = write_verified_copy(&mut dest_file, &item.path, source_len, source_mtime) {
        drop(dest_file);
        let _ = fs::remove_file(dest);
        return Err(e);
    }

    // The manifest is the only record of where these bytes came from; fsync it before the source lives
    // in one place only.
    let day_dir: PathBuf = dest
        .ancestors()
        .find(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().starts_with("lucinagc-"))
                .unwrap_or(false)
        })
        .map(Path::to_path_buf)
        .unwrap_or_else(|| {
            cfg.archive_root
                .clone()
                .unwrap_or_else(|| PathBuf::from("/var/tmp"))
        });
    let manifest = day_dir.join("MANIFEST.txt");
    let line = format!(
        "{}\t{}\t->\t{}\t{} bytes\n",
        history::RunRecord::now(),
        item.path.display(),
        dest.display(),
        source_len
    );
    if let Err(e) = append_manifest(&manifest, &line) {
        drop(dest_file);
        let _ = fs::remove_file(dest);
        return Err(e);
    }
    drop(dest_file);

    fs::remove_file(&item.path)
        .with_context(|| format!("removing archived source {}", item.path.display()))?;
    Ok(source_len)
}

/// Streams `source` into the freshly created `dest_file`, fsyncs it, and proves the copy matches the
/// source — both that exactly `expected_len` bytes landed, and that the source was not rewritten (size
/// or mtime changed) while it was being read.
fn write_verified_copy(
    dest_file: &mut fs::File,
    source: &Path,
    expected_len: u64,
    expected_mtime: SystemTime,
) -> Result<()> {
    let mut src =
        fs::File::open(source).with_context(|| format!("opening {}", source.display()))?;
    let copied = std::io::copy(&mut src, dest_file)
        .with_context(|| format!("archiving {}", source.display()))?;
    dest_file
        .sync_all()
        .with_context(|| format!("syncing archive copy of {}", source.display()))?;
    let dest_len = dest_file
        .metadata()
        .with_context(|| format!("statting archive copy of {}", source.display()))?
        .len();
    anyhow::ensure!(
        copied == expected_len && dest_len == expected_len,
        "archive of {} is {dest_len} bytes ({copied} written) against a {expected_len}-byte source: source kept",
        source.display()
    );
    let after = fs::symlink_metadata(source)
        .with_context(|| format!("re-statting {}", source.display()))?;
    anyhow::ensure!(
        after.len() == expected_len && after.modified().unwrap_or(expected_mtime) == expected_mtime,
        "{} changed while it was being archived: source kept",
        source.display()
    );
    Ok(())
}

/// Appends one manifest line and fsyncs it, so a power loss cannot lose the audit record of an archive
/// whose source is already gone.
fn append_manifest(manifest: &Path, line: &str) -> Result<()> {
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(manifest)
        .with_context(|| format!("opening {}", manifest.display()))?;
    log.write_all(line.as_bytes())
        .with_context(|| format!("appending to {}", manifest.display()))?;
    log.sync_all()
        .with_context(|| format!("syncing {}", manifest.display()))?;
    Ok(())
}

fn run_command(item: &GcItem, report: &mut CleanReport) -> Result<u64> {
    let argv = item
        .command
        .as_ref()
        .context("external command item carries no argv")?;
    // An empty argv would index out of bounds on `argv[0]`; there is nothing to run.
    let Some((bin, args)) = argv.split_first() else {
        anyhow::bail!("external command item carries an empty argv: nothing to run");
    };
    report.commands.push(argv.join(" "));
    let child = Command::new(bin)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| format!("starting `{}`", argv.join(" ")))?;
    let status = child
        .wait_with_output()
        .with_context(|| format!("running `{}`", argv.join(" ")))?;
    if !status.status.success() {
        let detail = String::from_utf8_lossy(&status.stderr).trim().to_string();
        anyhow::bail!(
            "`{}` exited {}: {}",
            argv.join(" "),
            status
                .status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_string()),
            if detail.is_empty() {
                "no output"
            } else {
                &detail
            }
        );
    }
    Ok(0)
}

/// `status`: what the sweep would do now, and what the last run did.
#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub tier: PressureTier,
    pub use_pct: u64,
    pub filesystem: PathBuf,
    pub total_bytes: u64,
    pub avail_bytes: u64,
    /// The idle cutoff in force for cargo targets, so `status` explains the tier it picked.
    pub stale_target_hours: u64,
    pub items: usize,
    pub reclaimable_bytes: u64,
    pub protected_items: usize,
    pub by_category: BTreeMap<String, (usize, u64)>,
    pub last_run: Option<history::RunRecord>,
    pub config_path: PathBuf,
}

pub fn status(
    cfg: &Config,
    shield: &ActiveShield,
    aggressive: bool,
    now: SystemTime,
    config_path: &Path,
) -> Result<StatusReport> {
    let outcome = scan(cfg, shield, aggressive, None, now)?;
    let usage = DiskUsage::of(&outcome.worst_filesystem).unwrap_or(DiskUsage {
        total_bytes: 0,
        used_bytes: 0,
        avail_bytes: 0,
        use_pct: outcome.use_pct,
    });
    Ok(StatusReport {
        tier: outcome.tier,
        use_pct: outcome.use_pct,
        filesystem: outcome.worst_filesystem.clone(),
        total_bytes: usage.total_bytes,
        avail_bytes: usage.avail_bytes,
        stale_target_hours: outcome.policy.stale_target_hours,
        items: outcome.items.len(),
        reclaimable_bytes: outcome.reclaimable_bytes(),
        protected_items: outcome.protected_count(),
        by_category: outcome.by_category(),
        last_run: history::last_record(&cfg.state_dir).ok().flatten(),
        config_path: config_path.to_path_buf(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_round_trip_through_their_names() {
        for c in Category::ALL {
            assert_eq!(Category::parse(c.as_str()), Some(c));
            assert_eq!(Category::parse(c.as_str().to_uppercase().as_str()), Some(c));
        }
        assert_eq!(Category::parse("tmp"), Some(Category::Tmpfs));
        assert_eq!(Category::parse("build_caches"), Some(Category::BuildCaches));
        assert_eq!(Category::parse("docker "), Some(Category::Docker));
        assert_eq!(Category::parse("nope"), None);
    }

    #[test]
    fn only_unblocked_destructive_items_count_as_reclaimable() {
        let item = |action, protected: Option<&str>| GcItem {
            category: Category::Tmpfs,
            path: PathBuf::from("/var/cache/x"),
            bytes: 10,
            action,
            reason: "r".into(),
            protected_reason: protected.map(str::to_string),
            command: None,
            dest: None,
        };
        assert_eq!(item(Action::DeleteDir, None).reclaimable_bytes(), 10);
        assert_eq!(item(Action::ArchiveFile, None).reclaimable_bytes(), 10);
        assert_eq!(
            item(Action::DeleteFile, Some("in use")).reclaimable_bytes(),
            0
        );
        assert_eq!(item(Action::ManualReview, None).reclaimable_bytes(), 0);
        assert_eq!(item(Action::ExternalCommand, None).reclaimable_bytes(), 0);
        assert!(!item(Action::ManualReview, None).actionable());
        assert!(!item(Action::DeleteDir, Some("in use")).actionable());
        // A prune command is carried out by `--apply`; only its bytes are not ours to measure.
        assert!(item(Action::ExternalCommand, None).actionable());
    }

    #[test]
    fn path_bytes_adds_files_without_following_links() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("a"), vec![7u8; 100]).expect("write");
        fs::create_dir(dir.path().join("sub")).expect("mkdir");
        fs::write(dir.path().join("sub/b"), vec![7u8; 50]).expect("write");
        let outside = tempfile::tempdir().expect("outside tempdir");
        let outside_file = outside.path().join("outside-file");
        fs::write(&outside_file, vec![7u8; 4096]).expect("write");
        std::os::unix::fs::symlink(&outside_file, dir.path().join("out")).expect("symlink");
        assert_eq!(path_bytes(dir.path()), 150);
        assert_eq!(path_bytes(&dir.path().join("a")), 100);
        assert_eq!(path_bytes(&dir.path().join("absent")), 0);
    }
}
