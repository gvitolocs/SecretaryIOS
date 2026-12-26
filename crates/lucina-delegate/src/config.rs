//! `delegate.toml` (`LUCINA_DELEGATE_CONFIG`): every key optional, the
//! defaults below are the nezopt values. No secrets in this file: API keys
//! are named by a secrets-skill setting or a key file path.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::types::{AgentId, Kind};

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/nez"))
}

/// How delegated processes are isolated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    /// bubblewrap: read-only system, the sandbox dir writable, other repos,
    /// SSH keys, `~/.config`, systemd and docker hidden (default). Network stays
    /// (the agents need their APIs).
    Bwrap,
    /// The **pinned pilot** fence, tighter than [`Isolation::Bwrap`]: the run does not
    /// see the host filesystem with pieces hidden — it sees a filesystem built for it.
    /// Read-only it gets the system's program and library tree (`/usr`) and the closed
    /// allowlist of system configuration files this host has; the classic top-level names
    /// (`/bin`, `/lib`, `/lib64`, `/sbin`) are carried over **as the host has them** — recreated
    /// as the merged-`/usr` symlinks where the host's are links, bound read-only where they are
    /// real directories, and not created where the host has no such name
    /// ([`crate::sandbox::pilot_bwrap_args`]). It gets fresh `proc` and `dev` views of its own;
    /// `/dev` is remounted read-only apart from the device nodes a program needs, so it holds no
    /// file, and `/tmp` and `/dev/shm` are each a size-capped tmpfs charged to the scope's memory.
    /// Its job directory is `HOME`. The run's own root is then remounted **read-only**, so the
    /// writable set is the job directory and the two sized tmpfses — every one of them bounded,
    /// the job directory against [`PilotCaps::scratch_total_mib`] by the host-side supervisor. It
    /// does not get: his home directory — nor any other home directory either, since the fence
    /// builds its own root and mounts nothing from `/home` — the host's mounts, the host's
    /// system-information tree, the host's runtime directories or sockets, or any variable from
    /// the server's environment (`--clearenv` plus a fixed minimal set). **What it does disclose:**
    /// bwrap creates the ancestor chain of a bind destination on the run's root as empty
    /// directories, so the *path* of the job directory is visible inside the fence — a job under
    /// `/home/nez/scratch/…` shows the components `home`, `nez`, `scratch`, `lucina-delegate` and
    /// the job id, holding nothing of the host (the owner's name is already in the bound
    /// `/etc/passwd`). Network is off entirely (`--unshare-net`), so nothing of the owner's is
    /// readable inside it by construction and none of his can reach the report the run
    /// writes. Memory, the process count, CPU and the wall clock are enforced on the run as
    /// one transient systemd *scope* of the user manager (`MemoryMax`/`TasksMax`/`CPUQuota`
    /// from [`PilotCaps`] and `RuntimeMaxSec` from the run's timeout **plus** the
    /// [`crate::sandbox::SCOPE_TIME_MARGIN`] that keeps the caller's own deadline the one that
    /// ends a live run); the largest single file stays an `RLIMIT_FSIZE` (`prlimit`), and the
    /// total bytes the job directory may hold are bounded by a host-side supervisor that stops
    /// the run and removes the directory. This is what a pinned pilot run of a stranger's
    /// repository gets (TC-C043). It is
    /// **never selected by configuration** — [`DelegateConfig::load`] refuses it, because
    /// the fence is chosen per run by the code that starts a pinned pilot — and no API agent
    /// runs under it (those need network and their own state dir).
    Locked,
    /// No isolation (tests). Code tasks are refused in this mode.
    None,
}

/// Caps for an [`Isolation::Locked`] pilot run: a filesystem built for it and no network,
/// held down by a memory, process-count and CPU quota on its group, a per-file write limit,
/// size-capped tmpfses and a total write bound. A runaway guard for untrusted code, not a
/// budget; ignored by [`Isolation::Bwrap`] and [`Isolation::None`].
/// Memory, the process count and CPU are applied to the run's systemd *scope* (as
/// a group); the per-file limit is `RLIMIT_FSIZE`, the tmpfs sizes are the `--size`
/// bwrap puts on the run's `/tmp` and `/dev/shm`, and the total the job directory may
/// hold is a host-side supervisor. The scope also carries the run's wall clock as
/// `RuntimeMaxSec`, set from [`DelegateConfig::timeout`] (the engine's `ajob.timeout`)
/// **plus** the [`crate::sandbox::SCOPE_TIME_MARGIN`] the scope is given so the caller's own
/// deadline is the one that ends a live run and systemd is only the backstop,
/// so stopping the scope stops the run however it changed its own process group
/// (findings 3 and 6).
///
/// A field of **zero**, or of a number no host could bound, is refused by
/// [`DelegateConfig::load`] naming that setting: `MemoryMax=0` kills the scope as soon as
/// the run exists and `scratch_total_mib = 0` is over the write bound on the supervisor's
/// first poll, so an unreasonable value does not mean "no limit" — it means every locked
/// run stops immediately and is reported as having passed its bounds (finding N8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PilotCaps {
    /// Group memory ceiling for the run's scope (`MemoryMax`), MiB.
    pub mem_mib: u64,
    /// Largest single file it may write (`RLIMIT_FSIZE`), MiB.
    pub disk_mib: u64,
    /// Most processes / PIDs in the run's scope (`TasksMax`).
    pub max_pids: u64,
    /// Size of each tmpfs the locked run creates for `/tmp` and `/dev/shm`, MiB.
    pub tmpfs_mib: u64,
    /// Total bytes the run's job directory may hold before the supervisor stops
    /// the run and removes the directory (the possible overshoot of one poll
    /// interval is documented on the supervisor). MiB.
    pub scratch_total_mib: u64,
    /// `CPUQuota` for the run's scope: `100` is one core's worth, `200` two, and
    /// so on. A runaway CPU burn is otherwise bounded only by the run's timeout.
    pub cpu_percent: u64,
}

impl Default for PilotCaps {
    fn default() -> Self {
        // A small home server has room for exactly one cautious stranger: a few
        // GiB, no fork bomb, a capped scratch tmpfs, no CPU monopoly.
        Self {
            mem_mib: 8192,
            disk_mib: 2048,
            max_pids: 256,
            tmpfs_mib: 512,
            scratch_total_mib: 2048,
            cpu_percent: 200,
        }
    }
}

impl PilotCaps {
    /// Refuse a cap that cannot describe a run: **zero** or an absurd number. A zero is not
    /// "no limit", it is a limit that fires at once — `MemoryMax=0` kills the scope as soon as
    /// the run exists, and `scratch_total_mib = 0` is over the total write bound on the
    /// supervisor's first poll, so the operator reads a run that "passed its total write bound"
    /// about a repository that never ran a command. An absurd number is the other half of the
    /// same typo: it leaves the run unbounded. Called by [`DelegateConfig::load`], and the
    /// message names the setting it refused.
    pub fn validate(&self) -> Result<(), String> {
        // (setting as the owner writes it, its value, the largest usable value, its unit)
        let fields = [
            ("pilot_caps.mem_mib", self.mem_mib, 1 << 20, "MiB"),
            ("pilot_caps.disk_mib", self.disk_mib, 1 << 20, "MiB"),
            ("pilot_caps.tmpfs_mib", self.tmpfs_mib, 1 << 20, "MiB"),
            (
                "pilot_caps.scratch_total_mib",
                self.scratch_total_mib,
                1 << 20,
                "MiB",
            ),
            ("pilot_caps.max_pids", self.max_pids, 1_000_000, "processes"),
            (
                "pilot_caps.cpu_percent",
                self.cpu_percent,
                100_000,
                "% of a core",
            ),
        ];
        for (name, value, max, unit) in fields {
            if value == 0 {
                return Err(format!(
                    "{name} = 0 is not a cap: a locked run would be stopped by it the moment it \
                     starts. Give it a positive number of {unit}."
                ));
            }
            if value > max {
                return Err(format!(
                    "{name} = {value} is beyond any usable cap (at most {max} {unit})"
                ));
            }
        }
        Ok(())
    }

    pub fn mem_bytes(&self) -> u64 {
        self.mem_mib.saturating_mul(1 << 20)
    }
    pub fn fsize_bytes(&self) -> u64 {
        self.disk_mib.saturating_mul(1 << 20)
    }
    pub fn tmpfs_bytes(&self) -> u64 {
        self.tmpfs_mib.saturating_mul(1 << 20)
    }
    /// The whole-run write ceiling the host supervisor enforces on the job dir.
    pub fn total_disk_bytes(&self) -> u64 {
        self.scratch_total_mib.saturating_mul(1 << 20)
    }
    /// The `CPUQuota=` value for the run's systemd scope.
    pub fn cpu_quota(&self) -> String {
        format!("{}%", self.cpu_percent)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentBudget {
    pub calls_per_day: u32,
    pub wall_minutes_per_day: u32,
    /// Claude only: model turns per day.
    pub turns_per_day: u32,
}

impl AgentBudget {
    fn new(calls: u32, minutes: u32, turns: u32) -> Self {
        Self {
            calls_per_day: calls,
            wall_minutes_per_day: minutes,
            turns_per_day: turns,
        }
    }
}

impl Default for AgentBudget {
    fn default() -> Self {
        Self::new(80, 240, 0)
    }
}

/// The runaway guard: generous caps, a pause (and one message) when hit.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Budget {
    pub total_calls_per_day: u32,
    pub claude: AgentBudget,
    pub grok: AgentBudget,
    pub chatgpt: AgentBudget,
    /// The Mistral fallback.
    pub mistral: AgentBudget,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            total_calls_per_day: 200,
            claude: AgentBudget::new(80, 480, 1500),
            grok: AgentBudget::new(80, 240, 0),
            chatgpt: AgentBudget::new(80, 240, 0),
            mistral: AgentBudget::new(80, 240, 0),
        }
    }
}

impl Budget {
    pub fn of(&self, a: AgentId) -> &AgentBudget {
        match a {
            AgentId::Claude => &self.claude,
            AgentId::Grok => &self.grok,
            AgentId::Chatgpt => &self.chatgpt,
            AgentId::Mistral => &self.mistral,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClaudeConfig {
    pub bin: PathBuf,
    /// The owner's rule: Opus 5.5 at medium effort, never silently changed.
    pub model: String,
    pub effort: String,
    pub max_turns_per_job: u32,
    pub timeout_secs: u64,
    pub code_timeout_secs: u64,
}

impl Default for ClaudeConfig {
    fn default() -> Self {
        Self {
            bin: home().join(".local/bin/claude"),
            model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            max_turns_per_job: 40,
            timeout_secs: 900,
            code_timeout_secs: 2700,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GrokConfig {
    /// `auto` (gbot when its session is signed in, else xAI), `gbot`, `xai`.
    pub backend: String,
    pub gbot_bin: PathBuf,
    /// The Grok Bot bot that takes Lucina's questions (`gbot bots list`).
    pub bot: String,
    pub xai_url: String,
    pub xai_model: String,
    /// Secrets-skill setting holding the xAI key (`[refs]` in secrets.toml).
    pub xai_key_setting: String,
    /// Or a key file (one line, 0600).
    pub xai_key_file: Option<PathBuf>,
    pub timeout_secs: u64,
    pub poll_secs: u64,
    /// The answer is complete after this long without new bot entries.
    pub quiet_secs: u64,
}

impl Default for GrokConfig {
    fn default() -> Self {
        Self {
            backend: "auto".into(),
            gbot_bin: home().join(".local/bin/gbot"),
            bot: "Grok Bot".into(),
            xai_url: "https://api.x.ai".into(),
            xai_model: "grok-4".into(),
            xai_key_setting: "delegate.xai_api_key".into(),
            xai_key_file: None,
            timeout_secs: 900,
            poll_secs: 5,
            quiet_secs: 25,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChatgptConfig {
    /// `auto` (OpenAI API when a key is configured, else Codex), `openai`, `codex`.
    pub backend: String,
    pub codex_bin: PathBuf,
    /// Codex's sign-in (the owner's ChatGPT account).
    pub codex_auth: PathBuf,
    pub codex_model: String,
    pub codex_effort: String,
    pub openai_url: String,
    pub openai_model: String,
    pub openai_key_setting: String,
    pub openai_key_file: Option<PathBuf>,
    pub timeout_secs: u64,
}

impl Default for ChatgptConfig {
    fn default() -> Self {
        Self {
            backend: "auto".into(),
            codex_bin: home().join(".local/bin/codex"),
            codex_auth: home().join(".codex/auth.json"),
            codex_model: "gpt-6.1-sol".into(),
            codex_effort: "medium".into(),
            openai_url: "https://api.openai.com".into(),
            openai_model: "gpt-5.5".into(),
            openai_key_setting: "delegate.openai_api_key".into(),
            openai_key_file: None,
            timeout_secs: 900,
        }
    }
}

/// The Mistral fallback (Lucina's own Mistral model, present only when it has a key).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MistralConfig {
    pub max_tokens: u32,
    pub timeout_secs: u64,
}

impl Default for MistralConfig {
    fn default() -> Self {
        Self {
            max_tokens: 4000,
            timeout_secs: 180,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DelegateConfig {
    pub enabled: bool,
    /// Hard limit; values above 1 are clamped to 1.
    pub max_depth: u8,
    /// How long a chat turn waits for a quick answer before it says "I'll tell you".
    pub inline_wait_secs: u64,
    /// Answers longer than this are saved as a note; the chat gets a summary.
    pub note_threshold_chars: usize,
    pub sandbox_root: PathBuf,
    /// Code tasks may name a repo only under these roots (it is cloned into the sandbox).
    pub allowed_repo_roots: Vec<PathBuf>,
    pub isolation: Isolation,
    /// Caps applied to an [`Isolation::Locked`] pilot run: the values here are the
    /// ones the run's scope (`MemoryMax`/`TasksMax`/`CPUQuota`), the `RLIMIT_FSIZE`,
    /// the tmpfs `--size` and the write-cap supervisor actually enforce. `Bwrap` and
    /// `None` ignore this field, so existing runs are untouched.
    pub pilot_caps: PilotCaps,
    /// Self-review: one JSON-mode model call before each delegation.
    pub judge: bool,
    pub judge_timeout_secs: u64,
    /// State (budget use, toggles) and jobs; default under the data dir.
    pub state_path: Option<PathBuf>,
    pub jobs_path: Option<PathBuf>,
    pub audit_path: Option<PathBuf>,
    pub budget: Budget,
    pub claude: ClaudeConfig,
    pub grok: GrokConfig,
    pub chatgpt: ChatgptConfig,
    pub mistral: MistralConfig,
}

impl Default for DelegateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_depth: 1,
            inline_wait_secs: 20,
            note_threshold_chars: 1200,
            sandbox_root: home().join("scratch/lucina-delegate"),
            allowed_repo_roots: vec![home().join("Projects")],
            isolation: Isolation::Bwrap,
            pilot_caps: PilotCaps::default(),
            judge: true,
            judge_timeout_secs: 25,
            state_path: None,
            jobs_path: None,
            audit_path: None,
            budget: Budget::default(),
            claude: ClaudeConfig::default(),
            grok: GrokConfig::default(),
            chatgpt: ChatgptConfig::default(),
            mistral: MistralConfig::default(),
        }
    }
}

impl DelegateConfig {
    /// The file, or the defaults when `path` is `None` or missing.
    pub fn load(path: Option<&Path>, data_dir: &Path) -> Result<Self, String> {
        let mut cfg = match path {
            Some(p) if p.exists() => {
                let text =
                    std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
                toml::from_str::<DelegateConfig>(&text)
                    .map_err(|e| format!("{}: {e}", p.display()))?
            }
            _ => DelegateConfig::default(),
        };
        cfg.max_depth = cfg.max_depth.min(1);
        // `locked` is chosen per pinned pilot run by the code that starts one, never
        // as the global setting: an owner who writes it here would silently cut the
        // network from every API agent. Reject it with the reason and the valid values.
        if cfg.isolation == Isolation::Locked {
            return Err(
                "isolation = \"locked\" is not a config setting: it is chosen per pinned \
                 pilot run by the code that starts one. Use \"bwrap\" or \"none\" here."
                    .to_owned(),
            );
        }
        // The pilot caps are read here, so they are checked here: a zero or an absurd value
        // would otherwise reach the scope and the supervisor verbatim (finding N8).
        cfg.pilot_caps.validate()?;
        let dir = data_dir.join("lucina-rs");
        cfg.state_path
            .get_or_insert_with(|| dir.join("delegate-state.json"));
        cfg.jobs_path
            .get_or_insert_with(|| dir.join("delegate-jobs.json"));
        cfg.audit_path
            .get_or_insert_with(|| dir.join("delegate-audit.jsonl"));
        Ok(cfg)
    }

    pub fn timeout(&self, agent: AgentId, kind: Kind) -> Duration {
        Duration::from_secs(match agent {
            AgentId::Claude if kind == Kind::Code => self.claude.code_timeout_secs,
            AgentId::Claude => self.claude.timeout_secs,
            AgentId::Grok => self.grok.timeout_secs,
            AgentId::Chatgpt => self.chatgpt.timeout_secs,
            AgentId::Mistral => self.mistral.timeout_secs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let c = DelegateConfig::load(None, dir.path()).unwrap();
        assert_eq!(c.claude.model, "claude-opus-5-5");
        assert_eq!(c.claude.effort, "medium");
        assert_eq!(c.budget.total_calls_per_day, 200);
        assert_eq!(
            c.state_path.unwrap(),
            dir.path().join("lucina-rs/delegate-state.json")
        );
        let p = dir.path().join("d.toml");
        std::fs::write(
            &p,
            "max_depth = 5\n[budget]\ntotal_calls_per_day = 7\n[grok]\nbot = \"Researcher\"\n",
        )
        .unwrap();
        let c = DelegateConfig::load(Some(&p), dir.path()).unwrap();
        assert_eq!(c.max_depth, 1, "depth is a hard limit");
        assert_eq!(c.budget.total_calls_per_day, 7);
        assert_eq!(c.budget.claude.turns_per_day, 1500);
        assert_eq!(c.grok.bot, "Researcher");
        assert_eq!(
            c.budget.mistral.calls_per_day, 80,
            "old files keep the Mistral defaults"
        );
        assert_eq!(c.mistral.timeout_secs, 180);
        std::fs::write(
            &p,
            "[budget.mistral]\ncalls_per_day = 9\n[mistral]\nmax_tokens = 2000\n",
        )
        .unwrap();
        let c = DelegateConfig::load(Some(&p), dir.path()).unwrap();
        assert_eq!(c.budget.mistral.calls_per_day, 9);
        assert_eq!(c.mistral.max_tokens, 2000);
        std::fs::write(&p, "nope = 1\n").unwrap();
        assert!(DelegateConfig::load(Some(&p), dir.path()).is_err());
        // The pilot caps default; an old file with no `[pilot_caps]` keeps them,
        // a set one overrides only the keys it names.
        let d = PilotCaps::default();
        // `locked` is *not* a valid global setting (finding 12): it is chosen per
        // pinned pilot run in code, so the loader refuses it with the reason.
        std::fs::write(&p, "isolation = \"locked\"\n").unwrap();
        let e = DelegateConfig::load(Some(&p), dir.path()).unwrap_err();
        assert!(
            e.contains("locked") && e.contains("pinned pilot run"),
            "{e}"
        );
        assert!(e.contains("\"bwrap\"") && e.contains("\"none\""), "{e}");
        // N8: a cap of zero, or an absurd number, is refused **when the settings are read**,
        // and the message names the setting that was refused. `scratch_total_mib = 0` stops a
        // run on the first poll and the operator reads "it passed its total write bound" about
        // a repository that never ran a command; `mem_mib = 0` emits `MemoryMax=0` and the
        // scope dies at once.
        assert!(
            DelegateConfig::default().pilot_caps.validate().is_ok(),
            "the shipped caps must be usable"
        );
        for (key, value) in [
            ("scratch_total_mib", "0"),
            ("mem_mib", "0"),
            ("max_pids", "0"),
            ("tmpfs_mib", "0"),
            ("disk_mib", "0"),
            ("cpu_percent", "0"),
            ("mem_mib", "999999999999"),
            ("max_pids", "999999999999"),
        ] {
            std::fs::write(&p, format!("[pilot_caps]\n{key} = {value}\n")).unwrap();
            let e = DelegateConfig::load(Some(&p), dir.path())
                .err()
                .unwrap_or_else(|| panic!("{key} = {value} was accepted"));
            assert!(e.contains(key), "{e} does not name {key}");
        }
        // The `[pilot_caps]` table still loads on its own.
        std::fs::write(&p, "[pilot_caps]\nmem_mib = 1024\n").unwrap();
        let c = DelegateConfig::load(Some(&p), dir.path()).unwrap();
        assert_eq!(
            c.isolation,
            Isolation::Bwrap,
            "caps load without selecting locked"
        );
        assert_eq!(c.pilot_caps.mem_mib, 1024);
        assert_eq!(c.pilot_caps.tmpfs_mib, d.tmpfs_mib);
        assert_eq!(c.pilot_caps.cpu_percent, d.cpu_percent, "new keys default");
        assert_eq!(c.pilot_caps.scratch_total_mib, d.scratch_total_mib);
        assert_eq!(c.pilot_caps.mem_bytes(), 1024 << 20);
        assert_eq!(c.pilot_caps.cpu_quota(), format!("{}%", d.cpu_percent));
        std::fs::write(&p, "[pilot_caps]\nnope = 1\n").unwrap();
        assert!(DelegateConfig::load(Some(&p), dir.path()).is_err());
    }

    #[test]
    fn the_deploy_example_parses_to_the_defaults() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/lucina-delegate/delegate.example.toml");
        let dir = tempfile::tempdir().unwrap();
        let c = DelegateConfig::load(Some(&p), dir.path()).unwrap();
        let d = DelegateConfig::default();
        assert_eq!(c.budget.total_calls_per_day, d.budget.total_calls_per_day);
        assert_eq!(c.budget.claude.turns_per_day, d.budget.claude.turns_per_day);
        assert_eq!(c.claude.model, d.claude.model);
        assert_eq!(c.chatgpt.codex_model, d.chatgpt.codex_model);
        assert_eq!(c.grok.bot, d.grok.bot);
        assert_eq!(c.isolation, Isolation::Bwrap);
        assert_eq!(
            c.pilot_caps, d.pilot_caps,
            "the example keeps the pilot caps"
        );
    }

    /// Finding N5: the two files an operator reads must not claim what the code disclaims. Neither
    /// check needs a fence. Every **repository-relative** path the shipped example points at is a
    /// path this tree has — an example that names a script nobody wrote is a shell error waiting
    /// for the reader. And the `Locked` block states what the argv this crate builds actually
    /// carries: the margin the scope clock is given, the root that is remounted read-only, the
    /// ancestors the disclosure leaves visible, and every classic name the fence handles. Before
    /// the finding the block said `RuntimeMaxSec` came from the run timeout alone, never mentioned
    /// the root, said nothing about the disclosure, and the example's caller was unnamed.
    #[test]
    fn the_shipped_prose_names_only_what_the_tree_has() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo = manifest.join("../..");
        let example = std::fs::read_to_string(
            manifest.join("../../deploy/lucina-delegate/delegate.example.toml"),
        )
        .expect("the example an operator copies is in the tree");
        let mut stale = Vec::new();
        for word in example.split_whitespace() {
            let w = word.trim_matches(|c: char| ",;()\"'`#".contains(c));
            let names_a_file = w.contains('/')
                && !w.starts_with(['/', '~', '<'])
                && [".md", ".toml", ".sh", ".rs"]
                    .iter()
                    .any(|e| w.ends_with(e));
            if names_a_file && !repo.join(w).exists() {
                stale.push(format!(
                    "the example points an operator at {w}, which this tree does not ship"
                ));
            }
        }
        let src = std::fs::read_to_string(manifest.join("src/config.rs")).unwrap();
        let enum_at = src.find("pub enum Isolation").unwrap();
        let caps_at = src.find("/// Caps for an").unwrap();
        let struct_at = src.find("pub struct PilotCaps").unwrap();
        let doc = &src[enum_at..caps_at];
        if !doc.contains("SCOPE_TIME_MARGIN") {
            stale.push(
                "the Locked block promises a RuntimeMaxSec taken from the run timeout alone"
                    .to_owned(),
            );
        }
        if !doc.contains("root is then remounted") {
            stale.push(
                "the Locked block does not say the run's own root takes no writes".to_owned(),
            );
        }
        if !doc.contains("What it does disclose") {
            stale.push(
                "the Locked block still claims the run sees no home directory at all".to_owned(),
            );
        }
        for (_, link) in crate::sandbox::PILOT_SYSTEM_SYMLINKS {
            if !doc.contains(link) {
                stale.push(format!(
                    "the fence carries the classic name {link}, the block omits it"
                ));
            }
        }
        if !src[caps_at..struct_at].contains("SCOPE_TIME_MARGIN") {
            stale.push("the caps' own block sets RuntimeMaxSec from the timeout alone".to_owned());
        }
        assert!(
            stale.is_empty(),
            "operator prose the build does not keep:\n  {}",
            stale.join("\n  ")
        );
    }
}
