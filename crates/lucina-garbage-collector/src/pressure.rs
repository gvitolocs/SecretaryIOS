//! Disk pressure and the policy it selects.
//!
//! The collector does not run one schedule: a disk with room to spare is swept gently (a week of
//! idle build output is left alone), and a disk at 90% is swept hard (yesterday's is fair game).
//! The tier is decided by the single fullest filesystem among the *configured working roots* — the
//! scratch, worktree, agent-log, sccache and `/tmp` paths `scan` is pointed at — measured with
//! `statvfs`. A root that shares a device with a mounted archive is left out, so the MyBook's own
//! fullness does not drive the working disk's tier; `/` is measured only when no configured root
//! resolves at all.

use std::ffi::CString;
use std::mem::MaybeUninit;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::config::{Config, TierOverrides};

/// The read-only view of one filesystem, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DiskUsage {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
    /// Percentage of the space a non-root user may account for, the way `df` reports it.
    pub use_pct: u64,
}

impl DiskUsage {
    /// `statvfs` on the filesystem holding `path`.
    pub fn of(path: &Path) -> Result<Self> {
        let cpath = CString::new(path.to_string_lossy().as_bytes())
            .with_context(|| format!("path is not usable with statvfs: {}", path.display()))?;
        let mut raw = MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: libc fills the struct and returns -1 with errno set on failure; the result is
        // only read after a successful call.
        let rc = unsafe { libc::statvfs(cpath.as_ptr(), raw.as_mut_ptr()) };
        if rc != 0 {
            return Err(anyhow::Error::new(std::io::Error::last_os_error()))
                .with_context(|| format!("statvfs {}", path.display()));
        }
        let s = unsafe { raw.assume_init() };
        // The arithmetic stays in `fsblkcnt_t`, the type `statvfs` reports counts in: on this platform
        // it is already wide enough for a byte total, and naming it here rather than casting to `u64`
        // keeps a host where it is narrower from silently overflowing.
        let frsize = if s.f_frsize == 0 {
            s.f_bsize
        } else {
            s.f_frsize
        };
        let total = s.f_blocks * frsize;
        let free_root = s.f_bfree * frsize;
        let avail = s.f_bavail * frsize;
        let used = total.saturating_sub(free_root);
        let denom = used + avail;
        // df rounds up, so a filesystem with any used block is never reported as 0%. A mount that
        // reports no blocks at all answers 0, which is the tier that sweeps least.
        let use_pct = (used * 100).div_ceil(denom.max(1));
        Ok(Self {
            total_bytes: total,
            used_bytes: used,
            avail_bytes: avail,
            use_pct,
        })
    }

    pub fn tier(&self) -> PressureTier {
        PressureTier::from_pct(self.use_pct)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureTier {
    Normal,
    High,
    Critical,
}

impl PressureTier {
    pub const HIGH_PCT: u64 = 80;
    pub const CRITICAL_PCT: u64 = 90;

    pub fn from_pct(use_pct: u64) -> Self {
        if use_pct >= Self::CRITICAL_PCT {
            PressureTier::Critical
        } else if use_pct >= Self::HIGH_PCT {
            PressureTier::High
        } else {
            PressureTier::Normal
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            PressureTier::Normal => "normal",
            PressureTier::High => "high",
            PressureTier::Critical => "critical",
        }
    }
}

/// One flat set of thresholds: the config's Normal values with the tier's overrides applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EffectivePolicy {
    pub stale_target_hours: u64,
    pub worktree_artifact_hours: u64,
    pub sccache_max_age_days: u64,
    pub sccache_max_gb: u64,
    pub agent_log_days: u64,
    pub keep_bin_backups: usize,
    pub tmp_idle_hours: u64,
    pub tmp_large_file_mb: u64,
    pub enable_docker: bool,
    pub enable_blaze: bool,
    pub enable_uv: bool,
    pub enable_journal: bool,
    pub tier: PressureTier,
    /// `--aggressive`, or a disk in the critical tier: caches are pruned completely, and untagged
    /// images go with them.
    pub aggressive: bool,
}

impl EffectivePolicy {
    pub fn for_tier(cfg: &Config, tier: PressureTier, aggressive: bool) -> Self {
        let over: &TierOverrides = match tier {
            PressureTier::Normal => &TierOverrides::NONE,
            PressureTier::High => &cfg.high,
            PressureTier::Critical => &cfg.critical,
        };
        Self {
            stale_target_hours: over.stale_target_hours.unwrap_or(cfg.stale_target_hours),
            worktree_artifact_hours: over
                .worktree_artifact_hours
                .unwrap_or(cfg.worktree_artifact_hours),
            sccache_max_age_days: over
                .sccache_max_age_days
                .unwrap_or(cfg.sccache_max_age_days),
            sccache_max_gb: over.sccache_max_gb.unwrap_or(cfg.sccache_max_gb),
            agent_log_days: over.agent_log_days.unwrap_or(cfg.agent_log_days),
            keep_bin_backups: over.keep_bin_backups.unwrap_or(cfg.keep_bin_backups),
            tmp_idle_hours: over.tmp_idle_hours.unwrap_or(cfg.tmp_idle_hours),
            tmp_large_file_mb: over.tmp_large_file_mb.unwrap_or(cfg.tmp_large_file_mb),
            enable_docker: over.enable_docker.unwrap_or(cfg.enable_docker),
            enable_blaze: over.enable_blaze.unwrap_or(cfg.enable_blaze),
            enable_uv: over.enable_uv.unwrap_or(cfg.enable_uv),
            enable_journal: over.enable_journal.unwrap_or(cfg.enable_journal),
            tier,
            aggressive: aggressive || tier == PressureTier::Critical,
        }
    }
}

/// Bytes as a short human string, for the report and the CLI.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let text = if value >= 10.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    };
    format!("{text} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statvfs_reads_the_real_filesystem() {
        let u = DiskUsage::of(Path::new("/")).expect("statvfs /");
        assert!(u.total_bytes > 0);
        assert!(u.use_pct <= 100, "use_pct {}", u.use_pct);
        // `avail` is what this user may write; root's reserve is the difference to the total.
        assert!(u.used_bytes + u.avail_bytes <= u.total_bytes);
        // A read-only path outside any filesystem still resolves; a missing one does not.
        assert!(DiskUsage::of(Path::new("/definitely/not/here")).is_err());
    }

    #[test]
    fn tiers_split_at_eighty_and_ninety() {
        assert_eq!(PressureTier::from_pct(0), PressureTier::Normal);
        assert_eq!(PressureTier::from_pct(79), PressureTier::Normal);
        assert_eq!(PressureTier::from_pct(80), PressureTier::High);
        assert_eq!(PressureTier::from_pct(89), PressureTier::High);
        assert_eq!(PressureTier::from_pct(90), PressureTier::Critical);
        assert_eq!(PressureTier::from_pct(100), PressureTier::Critical);
        assert!(PressureTier::Critical > PressureTier::High);
    }

    #[test]
    fn higher_pressure_means_lower_thresholds() {
        let cfg = Config::default_for_home(Path::new("/home/nez"));
        let n = EffectivePolicy::for_tier(&cfg, PressureTier::Normal, false);
        let h = EffectivePolicy::for_tier(&cfg, PressureTier::High, false);
        let c = EffectivePolicy::for_tier(&cfg, PressureTier::Critical, false);

        assert_eq!(n.stale_target_hours, cfg.stale_target_hours);
        assert_eq!(n.sccache_max_gb, cfg.sccache_max_gb);
        assert!(!n.aggressive);

        assert!(h.stale_target_hours < n.stale_target_hours);
        assert!(h.worktree_artifact_hours < n.worktree_artifact_hours);
        assert!(h.sccache_max_age_days < n.sccache_max_age_days);
        assert!(h.sccache_max_gb < n.sccache_max_gb);
        assert!(h.agent_log_days < n.agent_log_days);
        assert!(h.tmp_idle_hours < n.tmp_idle_hours);
        assert!(h.tmp_large_file_mb < n.tmp_large_file_mb);
        assert!(!h.aggressive);

        assert!(c.stale_target_hours < h.stale_target_hours);
        assert!(c.tmp_large_file_mb < h.tmp_large_file_mb);
        // The critical tier is aggressive on its own, without the flag.
        assert!(c.aggressive);
    }

    #[test]
    fn aggressive_flag_rises_to_the_policy() {
        let cfg = Config::default_for_home(Path::new("/home/nez"));
        let a = EffectivePolicy::for_tier(&cfg, PressureTier::Normal, true);
        assert!(a.aggressive);
        assert_eq!(a.stale_target_hours, cfg.stale_target_hours);
    }

    /// Two different absences, and the sweep needs both: a tier block that is *written* is the whole
    /// story for that tier, so what it leaves out comes from the base values; a tier block that is not
    /// written at all keeps the shipped tier, because turning the pressure response off has to be a
    /// decision the owner made.
    #[test]
    fn a_written_tier_block_falls_back_to_the_base_values() {
        let cfg = Config::from_toml(
            r#"
stale_target_hours = 100
worktree_artifact_hours = 50
sccache_max_gb = 9
[high]
"#,
        )
        .expect("parses");
        let h = EffectivePolicy::for_tier(&cfg, PressureTier::High, false);
        assert_eq!(h.stale_target_hours, 100, "the shipped 48 is not applied");
        assert_eq!(h.sccache_max_gb, 9);

        let cfg = Config::from_toml("stale_target_hours = 100\n").expect("parses");
        assert_eq!(
            EffectivePolicy::for_tier(&cfg, PressureTier::Normal, false).stale_target_hours,
            100,
            "normal is the base values"
        );
        assert_eq!(
            EffectivePolicy::for_tier(&cfg, PressureTier::High, false).stale_target_hours,
            cfg.high.stale_target_hours.expect("a shipped high tier"),
        );
    }

    #[test]
    fn byte_formatting_stays_short() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1024), "1.0 KiB");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(human_bytes(40 * 1024 * 1024), "40 MiB");
        assert_eq!(human_bytes(3 * 1024u64.pow(3)), "3.0 GiB");
        assert_eq!(human_bytes(2_500 * 1024u64.pow(3)), "2.4 TiB");
    }
}
