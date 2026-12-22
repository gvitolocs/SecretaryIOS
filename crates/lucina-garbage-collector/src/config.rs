//! Config for `lucinagarbagecollector`: what to sweep, what never to touch, and how hard to sweep
//! when the disk is under pressure.
//!
//! The file lives at `~/.config/lucina-garbage-collector/config.toml` and is written by
//! `lucinagarbagecollector init-config`. Every field has a default, so a file that names only the
//! paths the owner wants changed still works; an unknown key is an error rather than a silent
//! ignore, because a typo in a key that guards a secret directory is exactly the mistake worth
//! catching.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Where the config sits, relative to `$HOME`.
pub const CONFIG_REL: &str = ".config/lucina-garbage-collector/config.toml";

/// Thresholds of one pressure tier. `None` means "same as the base `[Normal]` values".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TierOverrides {
    pub stale_target_hours: Option<u64>,
    pub worktree_artifact_hours: Option<u64>,
    pub sccache_max_age_days: Option<u64>,
    pub sccache_max_gb: Option<u64>,
    pub agent_log_days: Option<u64>,
    pub keep_bin_backups: Option<usize>,
    pub tmp_idle_hours: Option<u64>,
    pub tmp_large_file_mb: Option<u64>,
    pub enable_docker: Option<bool>,
    pub enable_blaze: Option<bool>,
    pub enable_uv: Option<bool>,
    pub enable_journal: Option<bool>,
}

impl TierOverrides {
    /// Nothing overridden: every tier falls back to the base values.
    pub const NONE: TierOverrides = TierOverrides {
        stale_target_hours: None,
        worktree_artifact_hours: None,
        sccache_max_age_days: None,
        sccache_max_gb: None,
        agent_log_days: None,
        keep_bin_backups: None,
        tmp_idle_hours: None,
        tmp_large_file_mb: None,
        enable_docker: None,
        enable_blaze: None,
        enable_uv: None,
        enable_journal: None,
    };

    pub fn is_empty(&self) -> bool {
        self == &TierOverrides::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Roots that hold independent checkouts / scratch builds: a `target` under one of these is
    /// disposable on its own schedule, no project marker required.
    pub standalone_target_roots: Vec<PathBuf>,
    /// Roots that hold git worktrees and real projects: artifacts are anchored by a project marker.
    pub worktree_roots: Vec<PathBuf>,
    pub sccache_dir: PathBuf,
    pub agent_log_dirs: Vec<PathBuf>,
    /// Where `install.sh` scripts leave `*.bak-<stamp>` copies of binaries they replaced.
    pub bin_backup_dir: PathBuf,
    pub tmp_dir: PathBuf,
    /// Mount point large `/tmp` files are archived to before their source is unlinked. `None`
    /// means such files are only ever reported.
    pub archive_root: Option<PathBuf>,
    /// Test hook: allows archiving onto the same filesystem as `tmp_dir`, which a real MyBook
    /// never is (and which would buy nothing but a copy).
    pub allow_same_fs_archive: bool,
    /// Never read as a candidate, never descended into for deletion, never reported.
    pub protected_paths: Vec<PathBuf>,
    /// Where `history.jsonl` is appended.
    pub state_dir: PathBuf,

    // --- Normal-tier thresholds (see `high` / `critical` below) ---
    /// A cargo target idle longer than this is stale.
    pub stale_target_hours: u64,
    /// A worktree artifact idle longer than this is rebuildable.
    pub worktree_artifact_hours: u64,
    pub sccache_max_age_days: u64,
    pub sccache_max_gb: u64,
    pub agent_log_days: u64,
    /// Rollback backups kept per binary base name.
    pub keep_bin_backups: usize,
    pub tmp_idle_hours: u64,
    pub tmp_large_file_mb: u64,
    pub enable_docker: bool,
    pub enable_blaze: bool,
    pub enable_uv: bool,
    pub enable_journal: bool,

    /// Applied when the filesystem is at or above 80% full. An absent block keeps these defaults; a
    /// written block falls back to the base values for whatever it does not name.
    pub high: TierOverrides,
    /// Applied when the filesystem is at or above 90% full. Same layering as [`Config::high`].
    pub critical: TierOverrides,
}

impl Default for Config {
    fn default() -> Self {
        Self::default_for_home(Path::new("/home/user"))
    }
}

impl Config {
    /// The Lucina host's shape: NVMe for work, MyBook for archives, secrets and models off limits.
    pub fn default_for_home(home: &Path) -> Self {
        Self {
            standalone_target_roots: vec![
                home.join("scratch"),
                home.join(".cache"),
                home.join("surya-offload/scratch"),
                PathBuf::from("/build"),
            ],
            worktree_roots: vec![
                home.join("Projects/.worktrees"),
                home.join(".codex/worktrees"),
                home.join(".paseo/worktrees"),
            ],
            sccache_dir: home.join(".cache/sccache"),
            agent_log_dirs: vec![
                home.join(".qoder/logs"),
                home.join(".claude/debug"),
                home.join(".codex/log"),
            ],
            bin_backup_dir: home.join(".local/bin"),
            tmp_dir: PathBuf::from("/tmp"),
            archive_root: Some(home.join("mnt/mybook/archive")),
            allow_same_fs_archive: false,
            protected_paths: vec![
                home.join("secrets"),
                home.join(".ssh"),
                home.join(".gnupg"),
                home.join(".config/infisical"),
                home.join("data"),
                home.join("models"),
                home.join("mnt"),
                home.join("scratch/offload/lane"),
            ],
            state_dir: home.join(".local/state/lucinagarbagecollector"),
            stale_target_hours: 24 * 7,
            worktree_artifact_hours: 24 * 3,
            sccache_max_age_days: 14,
            sccache_max_gb: 20,
            agent_log_days: 14,
            keep_bin_backups: 1,
            tmp_idle_hours: 24,
            tmp_large_file_mb: 256,
            enable_docker: true,
            enable_blaze: true,
            enable_uv: true,
            enable_journal: true,
            high: TierOverrides {
                stale_target_hours: Some(24 * 2),
                worktree_artifact_hours: Some(24),
                sccache_max_age_days: Some(7),
                sccache_max_gb: Some(8),
                agent_log_days: Some(7),
                tmp_idle_hours: Some(6),
                tmp_large_file_mb: Some(64),
                ..TierOverrides::default()
            },
            critical: TierOverrides {
                stale_target_hours: Some(12),
                worktree_artifact_hours: Some(6),
                sccache_max_age_days: Some(3),
                sccache_max_gb: Some(2),
                agent_log_days: Some(3),
                tmp_idle_hours: Some(2),
                tmp_large_file_mb: Some(16),
                enable_docker: Some(true),
                enable_uv: Some(true),
                enable_journal: Some(true),
                ..TierOverrides::default()
            },
        }
    }

    /// The config path for `$HOME` (or the given override).
    pub fn default_path(home: &Path) -> PathBuf {
        home.join(CONFIG_REL)
    }

    /// Reads the file. A missing file is not an error: `None` means "use the defaults for this
    /// home", which is what `scan` does before it knows anything.
    pub fn load(path: &Path) -> Result<Option<Self>> {
        match fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text)
                .with_context(|| format!("parsing {}", path.display()))
                .map(Some),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn from_toml(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(anyhow::Error::new)
    }

    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(anyhow::Error::new)
    }

    /// Writes the config, creating the parent directory. Refuses to overwrite unless `force`.
    pub fn write_to(&self, path: &Path, force: bool) -> Result<bool> {
        if path.exists() && !force {
            return Ok(false);
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        // Round-tripped through the parser: an install must not write a file it cannot read back.
        let text = self.to_toml()?;
        Self::from_toml(&text).context("the config just written does not parse back")?;
        fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
        Ok(true)
    }

    /// Drops paths that do not exist as directories, so a collector never walks a stale symlinked
    /// mount or an absent MyBook.
    pub fn existing_dirs(paths: &[PathBuf]) -> Vec<PathBuf> {
        paths.iter().filter(|p| p.is_dir()).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from("/home/nez")
    }

    #[test]
    fn defaults_for_home_point_at_the_lucina_layout() {
        let c = Config::default_for_home(&home());
        assert!(c
            .standalone_target_roots
            .contains(&PathBuf::from("/home/nez/scratch")));
        assert!(c.standalone_target_roots.contains(&PathBuf::from("/build")));
        assert!(c
            .worktree_roots
            .contains(&PathBuf::from("/home/nez/Projects/.worktrees")));
        assert_eq!(c.sccache_dir, PathBuf::from("/home/nez/.cache/sccache"));
        assert!(c
            .agent_log_dirs
            .contains(&PathBuf::from("/home/nez/.qoder/logs")));
        assert_eq!(c.bin_backup_dir, PathBuf::from("/home/nez/.local/bin"));
        assert_eq!(c.tmp_dir, PathBuf::from("/tmp"));
        assert_eq!(
            c.archive_root,
            Some(PathBuf::from("/home/nez/mnt/mybook/archive"))
        );
        assert!(c
            .protected_paths
            .contains(&PathBuf::from("/home/nez/secrets")));
        assert!(c.protected_paths.contains(&PathBuf::from("/home/nez/.ssh")));
        assert_eq!(c.keep_bin_backups, 1);
    }

    #[test]
    fn toml_round_trips_every_field() {
        let c = Config::default_for_home(&home());
        let text = c.to_toml().expect("serialise");
        let back = Config::from_toml(&text).expect("parse back");
        assert_eq!(c, back);
    }

    #[test]
    fn a_partial_file_inherits_the_defaults() {
        let c: Config = Config::from_toml(
            r#"
sccache_max_gb = 3
protected_paths = ["/home/nez/secrets"]
[critical]
stale_target_hours = 1
"#,
        )
        .expect("partial file parses");
        assert_eq!(c.sccache_max_gb, 3);
        assert_eq!(c.protected_paths, vec![PathBuf::from("/home/nez/secrets")]);
        assert_eq!(c.critical.stale_target_hours, Some(1));
        // untouched keys keep the defaults rather than going zero
        let d = Config::default_for_home(&home());
        assert_eq!(c.tmp_large_file_mb, d.tmp_large_file_mb);
        // A tier block that is not written at all keeps the shipped tier: dropping `[high]` from a
        // config turns off the pressure response, and that has to be a decision, not a side effect.
        assert_eq!(c.high, d.high, "{:?}", c.high);
        assert!(!c.high.is_empty());
        // A tier block that *is* written is the whole story for that tier: what it leaves out comes
        // from the base values, so `[critical]` above means "critical, but nothing else changed".
        assert_eq!(c.critical.tmp_large_file_mb, None);
        assert_eq!(c.critical.keep_bin_backups, None);
        assert!(!c.critical.is_empty());
    }

    #[test]
    fn an_unknown_key_is_an_error() {
        let e = Config::from_toml("sccache_max_gbxx = 3").unwrap_err();
        assert!(
            e.to_string().contains("unknown field"),
            "unexpected error: {e}"
        );
    }

    #[test]
    fn write_to_creates_the_parent_and_refuses_clobbering() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir
            .path()
            .join(".config/lucina-garbage-collector/config.toml");
        let c = Config::default_for_home(dir.path());

        assert!(c.write_to(&path, false).expect("first write"));
        assert!(path.is_file());
        assert!(!c.write_to(&path, false).expect("second write is a no-op"));
        assert!(c.write_to(&path, true).expect("forced write"));

        let loaded = Config::load(&path).expect("load").expect("present");
        assert_eq!(loaded, c);
    }

    #[test]
    fn load_says_nothing_when_the_file_is_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            Config::load(&dir.path().join("nope.toml")).expect("missing is ok"),
            None
        );
    }
}
