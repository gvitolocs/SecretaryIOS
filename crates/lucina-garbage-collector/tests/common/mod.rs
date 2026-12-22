//! Shared fixtures for the sweep's integration tests: a scratch `$HOME` with the Lucina layout, and
//! the ability to say "this was last touched N hours ago".
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lucina_garbage_collector::shield::ActiveShield;
use lucina_garbage_collector::{
    Category, Config, EffectivePolicy, GcItem, PressureTier, ScanOutcome,
};

/// Ages in these fixtures are counted in hours, which is what every threshold in the config is:
/// `HOUR` is one, `DAY` is twenty-four, `30 * DAY` is a month.
pub const HOUR: u64 = 1;
pub const DAY: u64 = 24 * HOUR;

pub struct Scratch {
    pub dir: tempfile::TempDir,
    pub home: PathBuf,
    pub cfg: Config,
}

impl Scratch {
    /// A tempdir home with every configured root present, the external maintainers switched off (a
    /// test must never run `docker` or `uv`), and one-day thresholds so the fixtures stay small.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().to_path_buf();
        let mut cfg = Config::default_for_home(&home);
        cfg.standalone_target_roots = vec![home.join("scratch")];
        cfg.worktree_roots = vec![home.join("Projects/.worktrees")];
        cfg.sccache_dir = home.join(".cache/sccache");
        cfg.agent_log_dirs = vec![home.join(".qoder/logs")];
        cfg.bin_backup_dir = home.join(".local/bin");
        cfg.tmp_dir = home.join("tmp");
        cfg.archive_root = Some(home.join("mnt/mybook/archive"));
        cfg.allow_same_fs_archive = true;
        cfg.protected_paths = vec![home.join("secrets"), home.join("mnt")];
        cfg.state_dir = home.join(".local/state/lucinagarbagecollector");
        cfg.enable_docker = false;
        cfg.enable_blaze = false;
        cfg.enable_uv = false;
        cfg.enable_journal = false;
        cfg.stale_target_hours = DAY;
        cfg.worktree_artifact_hours = DAY;
        cfg.tmp_idle_hours = DAY;
        cfg.tmp_large_file_mb = 1;
        cfg.sccache_max_age_days = 14;
        cfg.sccache_max_gb = 2;
        cfg.agent_log_days = 14;
        cfg.keep_bin_backups = 1;
        for path in [
            home.join("scratch"),
            home.join("Projects/.worktrees"),
            home.join(".cache/sccache"),
            home.join(".qoder/logs"),
            home.join(".local/bin"),
            home.join("tmp"),
            home.join("mnt/mybook/archive"),
            home.join("secrets"),
        ] {
            fs::create_dir_all(path).expect("create the scratch layout");
        }
        Self { dir, home, cfg }
    }

    pub fn ctx<'a>(
        &'a self,
        shield: &'a ActiveShield,
        policy: &'a EffectivePolicy,
        now: SystemTime,
    ) -> lucina_garbage_collector::collectors::ScanCtx<'a> {
        lucina_garbage_collector::collectors::ScanCtx::new(&self.cfg, policy, shield, now)
    }

    pub fn shield(&self, active: &[&Path]) -> ActiveShield {
        let active: Vec<PathBuf> = active.iter().map(|p| (*p).to_path_buf()).collect();
        ActiveShield::from_paths(&active, &self.cfg.protected_paths)
    }

    pub fn policy(&self, tier: PressureTier, aggressive: bool) -> EffectivePolicy {
        EffectivePolicy::for_tier(&self.cfg, tier, aggressive)
    }

    /// Wraps collector output so `clean` can act on it without a real `/proc` or `statvfs` sweep.
    pub fn outcome(&self, items: Vec<GcItem>) -> ScanOutcome {
        ScanOutcome {
            tier: PressureTier::Normal,
            use_pct: 42,
            worst_filesystem: self.home.join("scratch"),
            policy: self.policy(PressureTier::Normal, false),
            items,
            scanned_at: self.now(),
        }
    }

    /// The same, but with the scan stamped at a chosen instant — so a test can make an item look like it
    /// was modified after the sweep planned it and watch `clean --apply` refuse it.
    pub fn outcome_scanned_at(&self, items: Vec<GcItem>, scanned_at: SystemTime) -> ScanOutcome {
        ScanOutcome {
            scanned_at,
            ..self.outcome(items)
        }
    }

    pub fn now(&self) -> SystemTime {
        // The scratch is built relative to a fixed instant so "30 days ago" means the same thing in
        // the fixture and in the assertion.
        SystemTime::now()
    }
}

pub fn ago(now: SystemTime, hours: u64) -> SystemTime {
    now - Duration::from_secs(hours * 3600)
}

/// Writes a file with a chosen age and content.
pub fn file_at(path: &Path, age_hours: u64, now: SystemTime, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    fs::write(path, content).expect("write");
    set_age(path, age_hours, now);
}

/// Sets the age of an existing file or directory.
pub fn set_age(path: &Path, age_hours: u64, now: SystemTime) {
    let when = ago(now, age_hours);
    let handle = fs::File::open(path).expect("open to stamp");
    handle
        .set_times(fs::FileTimes::new().set_modified(when))
        .expect("set_times");
    // The parent's own mtime moved when the entry was created; stamp it back.
    if let Some(parent) = path.parent() {
        if let Ok(handle) = fs::File::open(parent) {
            let _ = handle.set_times(fs::FileTimes::new().set_modified(ago(now, age_hours + 1)));
        }
    }
}

/// Stamps every directory in a tree, children before parents. Writing a file moves the mtime of the
/// directory that holds it, and the idle probe reads directories as well as files, so a fixture that
/// ages only its leaves still looks like a build in progress.
pub fn age_tree(dir: &Path, age_hours: u64, now: SystemTime) {
    let mut preorder = vec![dir.to_path_buf()];
    let mut queue = vec![dir.to_path_buf()];
    while let Some(current) = queue.pop() {
        let Ok(entries) = fs::read_dir(current) else {
            continue;
        };
        for entry in entries.flatten() {
            // Never followed, never stamped through a link: `set_age` opens the path it is given.
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let child = entry.path();
                preorder.push(child.clone());
                queue.push(child);
            }
        }
    }
    for d in preorder.iter().rev() {
        set_age(d, age_hours, now);
    }
}

/// A directory that reads as a cargo target: the cache tag, rustc's fingerprint, and an artifact.
pub fn cargo_target(dir: &Path, age_hours: u64, now: SystemTime) {
    fs::create_dir_all(dir.join("debug/deps")).expect("mkdir target");
    fs::create_dir_all(dir.join("release/deps")).expect("mkdir release");
    file_at(
        &dir.join("CACHEDIR.TAG"),
        age_hours,
        now,
        b"Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    file_at(
        &dir.join(".rustc_info.json"),
        age_hours,
        now,
        b"{\"rustc_vv\":\"rustc 1.99.0\"}\n",
    );
    file_at(
        &dir.join("debug/deps/libthing-1.rlib"),
        age_hours,
        now,
        &vec![7u8; 4096],
    );
    file_at(
        &dir.join("release/deps/tool-2"),
        age_hours,
        now,
        &vec![7u8; 2048],
    );
    // Every directory in the tree, not just the files: writing an artifact moves its directory's own
    // mtime to now, and the idle probe reads directory mtimes because that is what a link step
    // touches. A `debug/` left fresh reads as a build in progress.
    age_tree(dir, age_hours, now);
}

/// A project directory with a marker file and one artifact tree.
pub fn project(dir: &Path, marker: &Path, artifact: &Path, age_hours: u64, now: SystemTime) {
    file_at(&dir.join(marker), age_hours, now, b"# manifest\n");
    fs::create_dir_all(dir.join("src")).expect("mkdir src");
    file_at(&dir.join("src/main.rs"), age_hours, now, b"fn main() {}\n");
    fs::create_dir_all(dir.join(".git/objects")).expect("mkdir git");
    file_at(&dir.join(".git/objects/pack"), age_hours, now, b"pack\n");
    let built = dir.join(artifact);
    fs::create_dir_all(&built).expect("mkdir artifact");
    file_at(&built.join("output.bin"), age_hours, now, &vec![3u8; 1024]);
    age_tree(dir, age_hours, now);
}

pub fn find<'a>(items: &'a [GcItem], path: &Path) -> Option<&'a GcItem> {
    items.iter().find(|i| i.path == path)
}

pub fn paths(items: &[GcItem]) -> Vec<PathBuf> {
    items.iter().map(|i| i.path.clone()).collect()
}

pub fn only(items: &[GcItem], category: Category) -> Vec<GcItem> {
    items
        .iter()
        .filter(|i| i.category == category)
        .cloned()
        .collect()
}
