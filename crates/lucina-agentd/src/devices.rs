//! Installs on leased devices: the owner's iPhone (rules: [`lucina_agents::device`];
//! leases: [`crate::pipeline`]).
//!
//! The phone hangs off the Mac, so the build and `devicectl` run there: agentd checks
//! the request against the lease, origin/main and the owner's approval, issues a one-use
//! grant and runs the Mac executor (`ios-install executor`) over SSH. The executor shows
//! the grant back (`lagent device grant-check`) before it builds and again before it
//! installs. agentd then records a main install with `deploy-guard record --runtime ios`
//! (the ledger and the `deploy/ios/*` tag stay deploy-guard's); test installs and test
//! runs go to this module's history only.
//!
//! The device installs its own app, `SecretaryIOS`: it alone has main installs and a place
//! in deploy-guard's ledger. An app the owner lists beside it (`CardRailsIOS`) is test builds
//! and test runs only; its commits come from its own repository and its checkout is its own,
//! so it never reaches the iOS deploy tags or ledger.
//!
//! State: `<state>/devices/state.json` (what is installed, open grants) and
//! `<state>/devices/history.jsonl`; executor logs in `<state>/devices/logs`; the clean
//! detached checkout deploy-guard reads in `<state>/devices/<device>-ledger`, another app's
//! in `<state>/devices/<device>-<app>-ledger`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lucina_agents::device::{
    self, Approval, Grant, GrantState, Holder, InstallDecision, InstallFacts, InstallKind,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;

use crate::manager::{LeaseRequest, Manager, ReleaseRequest};
use crate::pipeline::Lease;

/// One app the device runs, with the repository its builds come from. The device's own app
/// (`SecretaryIOS`) is `DeviceSpec::repo`; these are the ones listed beside it, for test
/// builds and test runs only.
#[derive(Debug, Clone)]
pub struct AppSpec {
    pub name: String,
    pub label: String,
    pub repo: PathBuf,
}

/// A device agentd can install on.
#[derive(Debug, Clone)]
pub struct DeviceSpec {
    pub name: String,
    pub label: String,
    /// SSH hosts (this host's `~/.ssh/config`) of the machine the device is attached to, tried in order.
    pub hosts: Vec<String>,
    /// The executor on that machine.
    pub executor: String,
    /// The repository the builds come from (a checkout on this host).
    pub repo: PathBuf,
    /// deploy-guard's runtime for main installs.
    pub runtime: String,
    /// Apps the owner listed beside the default one, test builds and test runs only.
    pub apps: Vec<AppSpec>,
}

impl DeviceSpec {
    /// Every app the device takes, the default one first.
    pub fn listed_apps(&self) -> Vec<&str> {
        std::iter::once(device::DEFAULT_APP)
            .chain(self.apps.iter().map(|a| a.name.as_str()))
            .collect()
    }

    /// The app a request names; no name is the device's own app. A name the device does not
    /// list is refused with the apps it knows, before anything reads a repository.
    pub fn app(&self, name: Option<&str>) -> DevResult<AppSpec> {
        let name = name.unwrap_or(device::DEFAULT_APP);
        if name == device::DEFAULT_APP {
            return Ok(AppSpec {
                name: name.to_string(),
                label: self.label.clone(),
                repo: self.repo.clone(),
            });
        }
        self.apps.iter().find(|a| a.name == name).cloned().ok_or_else(|| {
            DevError::Refused(vec![format!(
                "{name} is not an app {} takes ({}); --app is case-sensitive and the owner lists them in its config",
                self.name,
                self.listed_apps().join(", ")
            )])
        })
    }

    /// The clean checkout of one app's repository. The default app keeps the device's own
    /// directory and its git commands; another app's never touches the deploy ledger.
    fn ledger_dir(&self, app: &str) -> String {
        if app == device::DEFAULT_APP {
            format!("{}-ledger", self.name)
        } else {
            format!("{}-{app}-ledger", self.name)
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub dir: PathBuf,
    pub devices: Vec<DeviceSpec>,
    pub deploy_guard: String,
    pub decide: String,
    /// Where deploy-guard keeps its records: `DEPLOY_GUARD_LEDGER`, else
    /// `$HOME/.local/state/deploy-guard`. A main install is checked against the `<runtime>.commit`
    /// file here, so this is what the daemon must be able to read to say what the device runs. Not
    /// the clean checkout under [`Config::dir`], which is where the commit being installed is read.
    pub deploy_guard_ledger: PathBuf,
    /// How long one install (build included) may take.
    pub install_timeout: Duration,
}

fn env_or(key: &str, default: String) -> String {
    std::env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or(default)
}

impl Config {
    /// The iPhone, with `LUCINA_DEVICE_IPHONE_HOSTS` (comma-separated), `…_EXECUTOR`,
    /// `…_REPO` and `…_CARDRAILS_REPO` overrides; `LUCINA_DEPLOY_GUARD` and
    /// `LUCINA_DECIDE_BIN` for the tools; `DEPLOY_GUARD_LEDGER` for deploy-guard's records.
    pub fn from_env(state_dir: &Path) -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let iphone = DeviceSpec {
            name: "iphone".into(),
            label: "iPhone 16e".into(),
            hosts: env_or(
                "LUCINA_DEVICE_IPHONE_HOSTS",
                "mac-home,mac-via-cursor".into(),
            )
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
            executor: env_or(
                "LUCINA_DEVICE_IPHONE_EXECUTOR",
                "~/.local/bin/ios-install".into(),
            ),
            repo: PathBuf::from(env_or(
                "LUCINA_DEVICE_IPHONE_REPO",
                format!("{home}/Projects/Lucina/SecretaryIOS"),
            )),
            runtime: "ios".into(),
            apps: vec![AppSpec {
                name: "CardRailsIOS".into(),
                label: "Card Rails".into(),
                repo: PathBuf::from(env_or(
                    "LUCINA_DEVICE_IPHONE_CARDRAILS_REPO",
                    format!("{home}/Projects/Startup/CardRails/CardRailsIOS"),
                )),
            }],
        };
        Config {
            dir: state_dir.join("devices"),
            devices: vec![iphone],
            deploy_guard: env_or(
                "LUCINA_DEPLOY_GUARD",
                format!("{home}/.local/bin/deploy-guard"),
            ),
            decide: env_or("LUCINA_DECIDE_BIN", format!("{home}/.local/bin/lucina-rs")),
            deploy_guard_ledger: PathBuf::from(env_or(
                "DEPLOY_GUARD_LEDGER",
                format!("{home}/.local/state/deploy-guard"),
            )),
            install_timeout: Duration::from_secs(50 * 60),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config::from_env(&std::env::temp_dir().join("lucina-agentd"))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DevError {
    #[error("{0}")]
    NotFound(String),
    #[error("{}", .0.join("; "))]
    Refused(Vec<String>),
    #[error("{0}")]
    Busy(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Failed(String),
}

impl DevError {
    pub fn code(&self) -> &'static str {
        match self {
            DevError::NotFound(_) => "DEVICE_NOT_FOUND",
            DevError::Refused(_) => "DEVICE_REFUSED",
            DevError::Busy(_) => "DEVICE_BUSY",
            DevError::Invalid(_) => "DEVICE_INVALID",
            DevError::Failed(_) => "DEVICE_FAILED",
        }
    }
}

type DevResult<T> = Result<T, DevError>;

/// What is on the device, as far as agentd installed it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Installed {
    pub kind: InstallKind,
    pub commit: String,
    pub holder: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    pub at: String,
    #[serde(default)]
    pub approval: Option<String>,
    #[serde(default)]
    pub appex: Vec<String>,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceState {
    /// The device's own app only (`SecretaryIOS`): what `lagent device ls` shows.
    #[serde(default)]
    installed: Option<Installed>,
    /// What agentd last installed of the apps listed beside the default one, by app name.
    #[serde(default)]
    apps: BTreeMap<String, Installed>,
    #[serde(default)]
    grants: Vec<Grant>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct InstallRequest {
    pub holder: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Which app to build: absent is the device's own one.
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    /// A branch build (needs `approval` and the caller's lease).
    #[serde(default)]
    pub test: bool,
    #[serde(default)]
    pub approval: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
    /// In a dry run, build too (still nothing on the device).
    #[serde(default)]
    pub build: bool,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GrantRequest {
    pub holder: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Which app the test run builds: absent is the device's own one.
    #[serde(default)]
    pub app: Option<String>,
    pub commit: String,
    #[serde(default)]
    pub approval: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GrantDone {
    pub exit: i32,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub dirty: bool,
    #[serde(default)]
    pub appex: Vec<String>,
}

/// Who asks: the session that holds (or wants) the lease, its workspace if any, and the kind
/// of install it asks for.
#[derive(Debug, Clone, Copy)]
struct Who<'a> {
    holder: &'a str,
    workspace: Option<&'a str>,
    kind: InstallKind,
}

#[derive(Clone)]
pub struct Devices {
    cfg: Arc<Config>,
    state: Arc<Mutex<BTreeMap<String, DeviceState>>>,
    /// One install at a time per agentd.
    installing: Arc<tokio::sync::Mutex<()>>,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn iso(ms: u64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms as i64)
        .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

fn live(l: &Lease) -> bool {
    chrono::DateTime::parse_from_rfc3339(&l.expires_at)
        .map(|t| t > chrono::Utc::now())
        .unwrap_or(false)
}

fn holder_of(l: &Lease) -> Holder<'_> {
    Holder {
        holder: &l.holder,
        purpose: &l.purpose,
        expires_at: &l.expires_at,
    }
}

/// Output of a finished command: (success, stdout, stderr).
async fn run(cmd: &mut Command, timeout: Duration) -> DevResult<(bool, String, String)> {
    cmd.kill_on_drop(true).stdin(std::process::Stdio::null());
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| DevError::Failed(format!("timed out after {} s", timeout.as_secs())))?
        .map_err(|e| DevError::Failed(e.to_string()))?;
    Ok((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

async fn git(repo: &Path, args: &[&str]) -> DevResult<String> {
    let (ok, out, err) = run(
        Command::new("git").arg("-C").arg(repo).args(args),
        Duration::from_secs(120),
    )
    .await?;
    if ok {
        Ok(out.trim().to_string())
    } else {
        Err(DevError::Failed(format!(
            "git {}: {}",
            args.join(" "),
            err.trim()
        )))
    }
}

fn last_line(s: &str) -> String {
    s.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// How long to wait before the second attempt to give back an install's own lease.
const LEASE_RETRY: Duration = Duration::from_millis(250);

/// Give back a lease an install took for itself: once, then once more a moment later, and the last
/// failure as a message. A lease that outlives the install blocks the next caller for the whole of
/// `AUTO_LEASE_MIN`, so it is said rather than dropped (P2-6).
async fn release_auto(m: &Manager, device: &str, holder: &str) -> Result<(), String> {
    release_with(
        |device, holder| {
            m.release_device(
                device,
                ReleaseRequest {
                    holder: holder.to_string(),
                    force: false,
                    reason: None,
                },
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
        },
        device,
        holder,
    )
    .await
}

/// [`release_auto`]'s shape without a manager: `f` runs, and on failure once more after
/// [`LEASE_RETRY`]. Both attempts are named in the error, so a reader sees the first refusal too.
async fn release_with<F, E>(mut f: F, device: &str, holder: &str) -> Result<(), String>
where
    F: FnMut(&str, &str) -> Result<(), E>,
    E: std::fmt::Display,
{
    let first = match f(device, holder) {
        Ok(()) => return Ok(()),
        Err(e) => e.to_string(),
    };
    tokio::time::sleep(LEASE_RETRY).await;
    match f(device, holder) {
        Ok(()) => Ok(()),
        Err(e) => Err(format!("{first}; tried again: {e}")),
    }
}

/// Give an install's own lease back, and return what is left to say about it — nothing when it is
/// released, the still-held sentence otherwise. Only ever called for a lease this install took.
async fn give_back(m: &Manager, device: &str, holder: &str, took: bool) -> Option<String> {
    if !took {
        return None;
    }
    match release_auto(m, device, holder).await {
        Ok(()) => None,
        Err(e) => {
            tracing::warn!(
                device = %device,
                holder = %holder,
                error = %e,
                "the lease this install took for itself is still held"
            );
            Some(format!(
                "{device} is still leased to {holder} by this install: lagent device release --force"
            ))
        }
    }
}

/// An install's own error, with the lease it could not give back said in the same breath. The
/// variant stays, so the error code a caller matches on does not change.
fn say_lease(error: DevError, note: Option<&str>) -> DevError {
    let Some(note) = note else { return error };
    match error {
        DevError::Refused(mut why) => {
            why.push(note.to_string());
            DevError::Refused(why)
        }
        DevError::NotFound(s) => DevError::NotFound(format!("{s}; {note}")),
        DevError::Busy(s) => DevError::Busy(format!("{s}; {note}")),
        DevError::Invalid(s) => DevError::Invalid(format!("{s}; {note}")),
        DevError::Failed(s) => DevError::Failed(format!("{s}; {note}")),
    }
}

impl Devices {
    pub fn open(cfg: Config) -> Self {
        let state = std::fs::read(cfg.dir.join("state.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Devices {
            cfg: Arc::new(cfg),
            state: Arc::new(Mutex::new(state)),
            installing: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    fn spec(&self, device: &str) -> DevResult<&DeviceSpec> {
        self.cfg
            .devices
            .iter()
            .find(|d| d.name == device)
            .ok_or_else(|| {
                let known: Vec<&str> = self.cfg.devices.iter().map(|d| d.name.as_str()).collect();
                DevError::NotFound(format!(
                    "no installer for {device} yet (installers: {})",
                    known.join(", ")
                ))
            })
    }

    fn with_state<T>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, DeviceState>) -> T,
    ) -> DevResult<T> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let out = f(&mut state);
        std::fs::create_dir_all(&self.cfg.dir).map_err(|e| DevError::Failed(e.to_string()))?;
        let tmp = self.cfg.dir.join(".state.json.tmp");
        let body =
            serde_json::to_vec_pretty(&*state).map_err(|e| DevError::Failed(e.to_string()))?;
        std::fs::write(&tmp, body)
            .and_then(|_| std::fs::rename(&tmp, self.cfg.dir.join("state.json")))
            .map_err(|e| DevError::Failed(e.to_string()))?;
        Ok(out)
    }

    /// Count stored `workspace_id` references matching `ids` without writing (TC-C107).
    pub fn count_workspace_refs(&self, ids: &std::collections::HashSet<String>) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0usize;
        let hit = |slot: &Option<String>, c: &mut usize| {
            if slot.as_deref().is_some_and(|w| ids.contains(w)) {
                *c += 1;
            }
        };
        for ds in state.values() {
            if let Some(inst) = ds.installed.as_ref() {
                hit(&inst.workspace_id, &mut count);
            }
            for inst in ds.apps.values() {
                hit(&inst.workspace_id, &mut count);
            }
            for grant in &ds.grants {
                hit(&grant.workspace_id, &mut count);
            }
        }
        count
    }

    /// Rewrite stored `workspace_id` fields according to `map` (`old_id -> new_id`), saving
    /// `state.json` only when at least one reference changed (TC-C107).
    pub fn rewrite_workspace_ids(
        &self,
        map: &std::collections::HashMap<String, String>,
    ) -> DevResult<usize> {
        if map.is_empty() {
            return Ok(0);
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut moved = 0usize;
        let rewrite = |slot: &mut Option<String>, count: &mut usize| {
            if let Some(old) = slot.as_deref() {
                if let Some(new) = map.get(old) {
                    *slot = Some(new.clone());
                    *count += 1;
                }
            }
        };
        for ds in state.values_mut() {
            if let Some(inst) = ds.installed.as_mut() {
                rewrite(&mut inst.workspace_id, &mut moved);
            }
            for inst in ds.apps.values_mut() {
                rewrite(&mut inst.workspace_id, &mut moved);
            }
            for grant in ds.grants.iter_mut() {
                rewrite(&mut grant.workspace_id, &mut moved);
            }
        }
        if moved > 0 {
            std::fs::create_dir_all(&self.cfg.dir).map_err(|e| DevError::Failed(e.to_string()))?;
            let tmp = self.cfg.dir.join(".state.json.tmp");
            let body =
                serde_json::to_vec_pretty(&*state).map_err(|e| DevError::Failed(e.to_string()))?;
            std::fs::write(&tmp, body)
                .and_then(|_| std::fs::rename(&tmp, self.cfg.dir.join("state.json")))
                .map_err(|e| DevError::Failed(e.to_string()))?;
        }
        Ok(moved)
    }

    fn history(&self, entry: Value) {
        use std::io::Write;
        let _ = std::fs::create_dir_all(&self.cfg.dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.cfg.dir.join("history.jsonl"))
        {
            let _ = writeln!(f, "{entry}");
        }
    }

    /// What agentd last installed on the device (for `lagent device ls` and the board): the
    /// device's own app only.
    pub fn installed(&self, device: &str) -> Option<Installed> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(device)
            .and_then(|s| s.installed.clone())
    }

    /// What agentd last installed of the apps listed beside the device's own one.
    fn installed_other(&self, device: &str) -> BTreeMap<String, Installed> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(device)
            .map(|s| s.apps.clone())
            .unwrap_or_default()
    }

    pub fn history_tail(&self, device: &str, limit: usize) -> DevResult<Value> {
        self.spec(device)?;
        let text = std::fs::read_to_string(self.cfg.dir.join("history.jsonl")).unwrap_or_default();
        let rows: Vec<Value> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v["device"] == device)
            .collect();
        let start = rows.len().saturating_sub(limit);
        Ok(
            json!({"device": device, "installed": self.installed(device), "apps": self.installed_other(device), "history": rows[start..]}),
        )
    }

    /// The clean detached checkout of one app's repository, fetched fresh: `(path, tip)`.
    async fn ledger(&self, spec: &DeviceSpec, app: &AppSpec) -> DevResult<(PathBuf, String)> {
        let path = self.cfg.dir.join(spec.ledger_dir(&app.name));
        if git(&path, &["rev-parse", "--git-dir"]).await.is_err() {
            let _ = git(&app.repo, &["worktree", "prune"]).await;
            std::fs::create_dir_all(&self.cfg.dir).map_err(|e| DevError::Failed(e.to_string()))?;
            let p = path.display().to_string();
            git(
                &app.repo,
                &["worktree", "add", "-q", "--detach", &p, "origin/main"],
            )
            .await?;
        }
        let tags = format!(
            "+refs/tags/deploy/{0}/*:refs/tags/deploy/{0}/*",
            spec.runtime
        );
        let mut fetch = vec![
            "fetch",
            "-q",
            "origin",
            "+refs/heads/main:refs/remotes/origin/main",
        ];
        if app.name == device::DEFAULT_APP {
            // deploy-guard's tags belong to the device's own app alone.
            fetch.push(tags.as_str());
        }
        git(&path, &fetch).await?;
        let tip = git(&path, &["rev-parse", "origin/main"]).await?;
        Ok((path, tip))
    }

    /// The live build (deploy-guard's ledger entry) is an ancestor of `commit`.
    ///
    /// No entry is not "nothing is live, so anything goes": it means the daemon cannot say what the
    /// device runs, and a main install of a commit that does not contain it would roll the device back
    /// (P1-8). So a `deploy_guard_ledger` whose file is missing, unreadable or names a commit the
    /// checkout cannot resolve is an error that says where it looked, and a main install does not go
    /// through on a guess.
    async fn contains_live(
        &self,
        spec: &DeviceSpec,
        ledger: &Path,
        commit: &str,
    ) -> DevResult<bool> {
        let file = self
            .cfg
            .deploy_guard_ledger
            .join(format!("{}.commit", spec.runtime));
        let text = std::fs::read_to_string(&file).map_err(|e| {
            DevError::Failed(format!(
                "{} cannot be read ({e}): deploy-guard's record of what {} runs is what a main \
                 install is checked against; install it once, or point DEPLOY_GUARD_LEDGER at its ledger",
                file.display(),
                spec.runtime
            ))
        })?;
        let Some(live) = text
            .lines()
            .find_map(|l| l.strip_prefix("commit ").map(|c| c.trim().to_string()))
        else {
            return Err(DevError::Failed(format!(
                "{} names no live commit",
                file.display()
            )));
        };
        if git(
            ledger,
            &["rev-parse", "--verify", &format!("{live}^{{commit}}")],
        )
        .await
        .is_err()
        {
            return Err(DevError::Failed(format!(
                "{} names {live} as what {} runs, and {} cannot resolve it",
                file.display(),
                spec.runtime,
                ledger.display()
            )));
        }
        let (ok, _, _) = run(
            Command::new("git").arg("-C").arg(ledger).args([
                "merge-base",
                "--is-ancestor",
                &live,
                commit,
            ]),
            Duration::from_secs(60),
        )
        .await?;
        Ok(ok)
    }

    async fn approval(&self, id: &str) -> DevResult<Approval> {
        if !(id.starts_with("dc-")
            && id.len() == 15
            && id[3..].bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(DevError::Invalid(format!(
                "{id} is not a decision id (dc- and 12 hex digits)"
            )));
        }
        let (ok, out, err) = run(
            Command::new(&self.cfg.decide).args(["decide", "status", id]),
            Duration::from_secs(30),
        )
        .await?;
        if !ok {
            return Err(DevError::Refused(vec![format!(
                "decision {id}: {}",
                last_line(&err)
            )]));
        }
        let v: Value = serde_json::from_str(&out)
            .map_err(|e| DevError::Failed(format!("decision {id}: {e}")))?;
        let at = v["decided_at"]
            .as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.timestamp_millis() as u64)
            .unwrap_or(0);
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        Ok(Approval {
            id: id.into(),
            status: s("status"),
            decision: s("decision"),
            decided_by: s("decided_by"),
            decided_at_ms: at,
            question: s("question"),
        })
    }

    /// Resolve the commit in the app's own repository and check everything:
    /// `(ledger, tip, commit, approval, take_lease)`.
    async fn check(
        &self,
        m: &Manager,
        spec: &DeviceSpec,
        app: &AppSpec,
        who: Who<'_>,
        rev: Option<&str>,
        approval: Option<&str>,
    ) -> DevResult<(PathBuf, String, String, Option<Approval>, bool)> {
        let Who {
            holder,
            workspace,
            kind,
        } = who;
        if holder.trim().is_empty() {
            return Err(DevError::Invalid(
                "a holder is required (the session id)".into(),
            ));
        }
        let (ledger, tip) = self.ledger(spec, app).await?;
        let commit = match rev {
            Some(r) => git(
                &ledger,
                &["rev-parse", "--verify", &format!("{r}^{{commit}}")],
            )
            .await
            .map_err(|_| {
                DevError::Invalid(format!(
                    "unknown revision {r}: push it (or fetch it into {})",
                    app.repo.display()
                ))
            })?,
            None if kind == InstallKind::Main => tip.clone(),
            None => {
                return Err(DevError::Invalid(format!(
                    "--commit is required for a {}",
                    kind.noun()
                )));
            }
        };
        if kind == InstallKind::Main && approval.is_some() {
            return Err(DevError::Invalid(
                "--approval is for test builds (--test)".into(),
            ));
        }
        let approval = match approval {
            Some(id) => Some(self.approval(id).await?),
            None => None,
        };
        // The live build is the deploy ledger's, and the deploy ledger is the device's own
        // app's: another app never reads it, and no main install of it is possible anyway. Only a
        // main install can care what the device runs — a test build goes beside it — so only one
        // asks, and a missing deploy-guard record cannot refuse a test build it never reads.
        let contains_live = kind == InstallKind::Main
            && app.name == device::DEFAULT_APP
            && self.contains_live(spec, &ledger, &commit).await?;
        let lease = m.pipeline().lease(&spec.name).filter(live);
        let listed = spec.listed_apps();
        let facts = InstallFacts {
            kind,
            holder,
            workspace_id: workspace,
            commit: &commit,
            tip: &tip,
            contains_live,
            lease: lease.as_ref().map(holder_of),
            approval: approval.as_ref(),
            now_ms: now_ms(),
            app: &app.name,
            listed_apps: &listed,
        };
        match device::decide_install(&facts) {
            InstallDecision::Refuse(why) => Err(DevError::Refused(why)),
            InstallDecision::Proceed { take_lease } => {
                Ok((ledger, tip, commit, approval, take_lease))
            }
        }
    }

    fn issue(
        &self,
        device: &str,
        app: &str,
        who: Who<'_>,
        commit: &str,
        approval: Option<String>,
        dry_run: bool,
    ) -> DevResult<Grant> {
        let Who {
            holder,
            workspace,
            kind,
        } = who;
        let now = now_ms();
        let g = Grant {
            id: format!("gr_{}", &uuid::Uuid::new_v4().simple().to_string()[..16]),
            device: device.into(),
            app: app.into(),
            holder: holder.into(),
            workspace_id: workspace.map(String::from),
            kind,
            commit: commit.into(),
            created_at_ms: now,
            expires_at_ms: now + device::GRANT_TTL_MS,
            state: GrantState::Issued,
            approval,
            dry_run,
        };
        self.with_state(|st| {
            let s = st.entry(device.to_string()).or_default();
            s.grants
                .retain(|x| x.state == GrantState::Issued && now < x.expires_at_ms);
            s.grants.push(g.clone());
        })?;
        Ok(g)
    }

    fn finish_grant(&self, device: &str, id: &str, to: GrantState) {
        let _ = self.with_state(|st| {
            if let Some(g) = st
                .get_mut(device)
                .and_then(|s| s.grants.iter_mut().find(|g| g.id == id))
            {
                g.state = to;
            }
        });
    }

    /// The executor's check: the grant is live, issued, and its holder holds the device.
    pub fn grant_check(&self, m: &Manager, device: &str, id: &str) -> DevResult<Value> {
        self.spec(device)?;
        let g = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(device)
            .and_then(|s| s.grants.iter().find(|g| g.id == id).cloned())
            .ok_or_else(|| DevError::Refused(vec![format!("no open grant {id} for {device}")]))?;
        let lease = m.pipeline().lease(device).filter(live);
        if let Some(p) = device::grant_problem(&g, lease.as_ref().map(holder_of).as_ref(), now_ms())
        {
            return Err(DevError::Refused(vec![p]));
        }
        Ok(json!({"device": device, "grant": g}))
    }

    /// A grant for a phone test run the Mac starts itself (`ios-install exec`).
    pub async fn grant(&self, m: &Manager, device: &str, req: &GrantRequest) -> DevResult<Value> {
        let spec = self.spec(device)?.clone();
        let app = spec.app(req.app.as_deref())?;
        let ws = req.workspace_id.as_deref();
        let who = Who {
            holder: &req.holder,
            workspace: ws,
            kind: InstallKind::TestRun,
        };
        let (_, tip, commit, approval, _) = self
            .check(
                m,
                &spec,
                &app,
                who,
                Some(&req.commit),
                req.approval.as_deref(),
            )
            .await?;
        let g = self.issue(
            device,
            &app.name,
            who,
            &commit,
            approval.map(|a| a.id),
            false,
        )?;
        self.history(json!({"device": device, "event": "grant", "kind": "test-run", "app": app.name, "grant": g.id, "commit": commit, "holder": req.holder, "workspaceId": ws, "approval": g.approval, "at": iso(now_ms())}));
        // Without an approval the run must be main's clean tip: the executor checks the tree.
        Ok(
            json!({"device": device, "grant": g, "requireCleanTip": g.approval.is_none(), "tip": tip}),
        )
    }

    /// The Mac reports a test run's end: the device now runs that build's test host. The owner
    /// reports it, never the agent that asked for the run: this record is evidence the
    /// finished-run gate reads (`api/devices.rs` refuses an `Origin::Agent` call).
    pub fn grant_done(&self, device: &str, id: &str, done: &GrantDone) -> DevResult<Value> {
        self.spec(device)?;
        let now = now_ms();
        let g = self.with_state(|st| {
            let s = st.entry(device.to_string()).or_default();
            let g = s
                .grants
                .iter_mut()
                .find(|g| g.id == id && g.state == GrantState::Issued)?;
            g.state = if done.exit == 0 {
                GrantState::Done
            } else {
                GrantState::Failed
            };
            let g = g.clone();
            let rec = Installed {
                kind: g.kind,
                commit: g.commit.clone(),
                holder: g.holder.clone(),
                workspace_id: g.workspace_id.clone(),
                at: iso(now),
                approval: g.approval.clone(),
                appex: done.appex.clone(),
                note: format!(
                    "{} (exit {}{})",
                    done.command,
                    done.exit,
                    if done.dirty {
                        ", uncommitted changes"
                    } else {
                        ""
                    }
                ),
            };
            // A test run of another app says nothing about the device's own app.
            if g.app == device::DEFAULT_APP {
                s.installed = Some(rec);
            } else {
                s.apps.insert(g.app.clone(), rec);
            }
            Some(g)
        })?;
        let g = g.ok_or_else(|| DevError::Refused(vec![format!("no open grant {id}")]))?;
        self.history(json!({"device": device, "event": "test-run", "kind": "test-run", "app": g.app, "grant": id, "commit": g.commit, "holder": g.holder, "workspaceId": g.workspace_id, "exit": done.exit, "dirty": done.dirty, "command": done.command, "approval": g.approval, "at": iso(now)}));
        Ok(json!({"device": device, "recorded": true}))
    }

    /// Check, build on the Mac and install; a main install is recorded with deploy-guard.
    pub async fn install(
        &self,
        m: &Manager,
        device: &str,
        req: &InstallRequest,
    ) -> DevResult<Value> {
        let spec = self.spec(device)?.clone();
        let app = spec.app(req.app.as_deref())?;
        let _one = self
            .installing
            .try_lock()
            .map_err(|_| DevError::Busy(format!("another install on {device} is running")))?;
        let kind = if req.test {
            InstallKind::Test
        } else {
            InstallKind::Main
        };
        let ws = req.workspace_id.as_deref();
        let who = Who {
            holder: &req.holder,
            workspace: ws,
            kind,
        };
        let (ledger, tip, commit, approval, take_lease) = self
            .check(
                m,
                &spec,
                &app,
                who,
                req.commit.as_deref(),
                req.approval.as_deref(),
            )
            .await?;
        // Only the device's own app can be a main install, so this is `SecretaryIOS` alone.
        if kind == InstallKind::Main {
            git(&ledger, &["checkout", "-q", "--detach", "--force", &commit]).await?;
            // Not inside the merge lock: an install never pushes main, and merges hold that
            // lock through whole builds; `installing` orders this daemon's installs.
            let (ok, out, err) = run(
                Command::new(&self.cfg.deploy_guard)
                    .args(["check", "--runtime", &spec.runtime, "--no-lock-check"])
                    .arg("--repo")
                    .arg(&ledger),
                Duration::from_secs(120),
            )
            .await?;
            if !ok {
                let mut why = vec![format!("deploy-guard check refused {}", short(&commit))];
                why.extend(
                    format!("{out}\n{err}")
                        .lines()
                        .filter(|l| l.trim_start().starts_with("- "))
                        .map(|l| l.trim().to_string()),
                );
                return Err(DevError::Refused(why));
            }
        }
        let took = take_lease && !req.dry_run;
        if took {
            let lease = LeaseRequest {
                holder: req.holder.clone(),
                purpose: Some(format!(
                    "{} {} (lagent device install)",
                    kind.noun(),
                    short(&commit)
                )),
                minutes: Some(device::AUTO_LEASE_MIN),
                workspace_id: req.workspace_id.clone(),
            };
            m.lease_device(device, lease)
                .map_err(|e| DevError::Refused(vec![e.to_string()]))?;
        }
        let g = match self.issue(
            device,
            &app.name,
            who,
            &commit,
            approval.as_ref().map(|a| a.id.clone()),
            req.dry_run,
        ) {
            Ok(g) => g,
            Err(e) => {
                // Nothing ran and no grant stands: the lease we just took would otherwise sit on
                // the device until it expires, with no install to show for it.
                let left = give_back(m, device, &req.holder, took).await;
                return Err(say_lease(e, left.as_deref()));
            }
        };
        let result = self.execute(&spec, &g, req.build).await;
        // The install took the lease for itself, so it gives it back before anything is reported.
        // A release that still fails after the retry is logged and said, not swallowed — a device
        // left leased to a finished install blocks the next caller for the whole of
        // `AUTO_LEASE_MIN` (P2-6).
        let lease_left = give_back(m, device, &req.holder, took).await;
        let (log, outcome) = match result {
            Ok(r) => r,
            Err(e) => {
                self.finish_grant(device, &g.id, GrantState::Failed);
                return Err(say_lease(e, lease_left.as_deref()));
            }
        };
        self.finish_grant(device, &g.id, GrantState::Done);
        let appex: Vec<String> = outcome["appex"]
            .as_str()
            .unwrap_or_default()
            .split(',')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        if req.dry_run {
            return Ok(
                json!({"device": device, "dryRun": true, "kind": kind.as_str(), "commit": commit, "tip": tip, "log": log, "executor": outcome}),
            );
        }
        let note = req.note.clone().unwrap_or_else(|| match kind {
            InstallKind::Main => format!(
                "Main {} on the {} (Release, devicectl)",
                short(&commit),
                spec.label
            ),
            _ => format!(
                "test build {} ({})",
                short(&commit),
                approval.as_ref().map(|a| a.id.as_str()).unwrap_or("")
            ),
        });
        let note = format!("{note} [lagent device install by {}]", req.holder);
        let installed = Installed {
            kind,
            commit: commit.clone(),
            holder: req.holder.clone(),
            workspace_id: req.workspace_id.clone(),
            at: iso(now_ms()),
            approval: approval.as_ref().map(|a| a.id.clone()),
            appex: appex.clone(),
            note: note.clone(),
        };
        let own_app = app.name == device::DEFAULT_APP;
        self.with_state(|st| {
            let s = st.entry(device.to_string()).or_default();
            // Another app's build is history for that app: what the device runs of its own
            // app is what `lagent device ls` shows.
            if own_app {
                s.installed = Some(installed);
            } else {
                s.apps.insert(app.name.clone(), installed);
            }
        })?;
        self.history(json!({"device": device, "event": "install", "kind": kind.as_str(), "app": app.name, "commit": commit, "holder": req.holder, "workspaceId": ws, "approval": approval.as_ref().map(|a| &a.id), "appex": appex, "log": log, "at": iso(now_ms())}));
        let mut recorded = Value::Null;
        if kind == InstallKind::Main {
            git(&ledger, &["checkout", "-q", "--detach", "--force", &commit])
                .await
                .map_err(|e| say_lease(e, lease_left.as_deref()))?;
            let (ok, out, err) = run(
                Command::new(&self.cfg.deploy_guard)
                    .args([
                        "record",
                        "--runtime",
                        &spec.runtime,
                        "--commit",
                        &commit,
                        "--note",
                        &note,
                    ])
                    .arg("--repo")
                    .arg(&ledger),
                Duration::from_secs(120),
            )
            .await
            .map_err(|e| say_lease(e, lease_left.as_deref()))?;
            if !ok {
                return Err(say_lease(
                    DevError::Failed(format!(
                        "installed {} but deploy-guard record failed ({}); record it: deploy-guard record --runtime {} --repo {} --commit {commit}",
                        short(&commit),
                        last_line(&err),
                        spec.runtime,
                        ledger.display()
                    )),
                    lease_left.as_deref(),
                ));
            }
            recorded = json!(out.trim());
        }
        let mut answer = json!({"device": device, "dryRun": false, "kind": kind.as_str(), "commit": commit, "tip": tip, "appex": appex, "log": log, "deployGuard": recorded});
        if let Some(still) = lease_left {
            answer["leaseStillHeld"] = json!(still);
        }
        Ok(answer)
    }

    /// Run the executor on the first reachable host; its last `IOS_INSTALL_RESULT {json}`
    /// line is the outcome. `(log path, outcome)`.
    async fn execute(
        &self,
        spec: &DeviceSpec,
        g: &Grant,
        build: bool,
    ) -> DevResult<(String, Value)> {
        let logs = self.cfg.dir.join("logs");
        std::fs::create_dir_all(&logs).map_err(|e| DevError::Failed(e.to_string()))?;
        let own_app = g.app == device::DEFAULT_APP;
        // Only an app besides the device's own adds its name to the log.
        let mut name = g.kind.as_str().to_string();
        if !own_app {
            name.push('-');
            name.push_str(&g.app);
        }
        let log = logs.join(format!(
            "{}-{}-{}.log",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
            short(&g.commit),
            name
        ));
        // No socket to give the executor: a plain refusal, never a guessed path.
        let socket = crate::config::default_socket()
            .map_err(DevError::Failed)?
            .display()
            .to_string();
        // The executor checks its grant with the `lagent` next to this daemon (a dev build
        // answers for a dev daemon).
        let lagent = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("lagent")))
            .filter(|p| p.exists())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "~/.local/bin/lagent".into());
        let mut remote = format!(
            "{} executor --grant {} --commit {} --kind {} --agentd-socket {} --lagent {}",
            spec.executor,
            g.id,
            g.commit,
            g.kind.as_str(),
            shell_quote(&socket),
            shell_quote(&lagent)
        );
        if !own_app {
            remote.push_str(&format!(" --app {}", shell_quote(&g.app)));
        }
        if g.dry_run {
            remote.push_str(" --dry-run");
            if build {
                remote.push_str(" --build");
            }
        }
        let mut transcript = String::new();
        for host in &spec.hosts {
            // `local`: the device hangs off this host (and the tests use it).
            let mut cmd = if host == "local" {
                let mut c = Command::new("sh");
                c.args(["-c", &remote]);
                c
            } else {
                let mut c = Command::new("ssh");
                c.args([
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=8",
                    "-o",
                    "ServerAliveInterval=30",
                    host,
                    &remote,
                ]);
                c
            };
            let (ok, out, err) = run(&mut cmd, self.cfg.install_timeout).await?;
            transcript.push_str(&format!("== {host}: {remote}\n{out}\n{err}\n"));
            let _ = std::fs::write(&log, &transcript);
            let unreachable = !ok
                && out.is_empty()
                && [
                    "Could not resolve",
                    "Connection refused",
                    "timed out",
                    "No route",
                ]
                .iter()
                .any(|s| err.contains(s));
            if unreachable {
                continue;
            }
            let outcome = out
                .lines()
                .rev()
                .find_map(|l| l.strip_prefix("IOS_INSTALL_RESULT "))
                .and_then(|j| serde_json::from_str::<Value>(j).ok());
            return match (ok, outcome) {
                (true, Some(v)) if v["ok"] == json!(true) => Ok((log.display().to_string(), v)),
                (_, Some(v)) => Err(DevError::Refused(vec![
                    format!(
                        "executor on {host}: {}",
                        v["error"].as_str().unwrap_or("failed")
                    ),
                    format!("log {}", log.display()),
                ])),
                (_, None) => Err(DevError::Failed(format!(
                    "executor on {host} failed: {} (log {})",
                    last_line(&format!("{out}\n{err}")),
                    log.display()
                ))),
            };
        }
        Err(DevError::Failed(format!(
            "no host of {} is reachable ({}); log {}",
            spec.name,
            spec.hosts.join(", "),
            log.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> DeviceSpec {
        DeviceSpec {
            name: "iphone".into(),
            label: "iPhone".into(),
            hosts: Vec::new(),
            executor: String::new(),
            repo: PathBuf::from("/r"),
            runtime: "ios".into(),
            apps: Vec::new(),
        }
    }

    fn git_at(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A repository with two commits, `(path, older, newer)`.
    fn repo_with_two_commits(root: &Path) -> (PathBuf, String, String) {
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .arg(&repo)
            .status()
            .unwrap();
        assert!(init.success());
        git_at(&repo, &["config", "user.email", "t@t"]);
        git_at(&repo, &["config", "user.name", "t"]);
        for (msg, body) in [("one", "1\n"), ("two", "2\n")] {
            std::fs::write(repo.join("a"), body).unwrap();
            git_at(&repo, &["add", "-A"]);
            git_at(&repo, &["commit", "-q", "-m", msg]);
        }
        let newer = git_at(&repo, &["rev-parse", "HEAD"]);
        let older = git_at(&repo, &["rev-parse", "HEAD~1"]);
        (repo, older, newer)
    }

    #[tokio::test]
    async fn a_release_that_first_fails_is_tried_once_more() {
        let tries = std::cell::Cell::new(0);
        let ok = release_with(
            |_device, _holder| -> Result<(), &'static str> {
                let n = tries.get() + 1;
                tries.set(n);
                if n == 1 {
                    return Err("the store is busy");
                }
                Ok(())
            },
            "iphone",
            "local_s1",
        )
        .await;
        assert!(ok.is_ok(), "{ok:?}");
        assert_eq!(tries.get(), 2, "one retry");

        // Two refusals and it stops: the message carries both, in order.
        let tries = std::cell::Cell::new(0);
        let bad = release_with(
            |_device, _holder| -> Result<(), &'static str> {
                tries.set(tries.get() + 1);
                Err("iphone is leased to someone else")
            },
            "iphone",
            "local_s1",
        )
        .await
        .unwrap_err();
        assert_eq!(tries.get(), 2, "never a third try: {bad}");
        assert_eq!(
            bad,
            "iphone is leased to someone else; tried again: iphone is leased to someone else"
        );
    }

    #[test]
    fn a_lease_that_stays_held_is_said_inside_the_error_it_belongs_to() {
        let note = "iphone is still leased to local_s1 by this install";
        let e = say_lease(
            DevError::Refused(vec!["executor on mac-home: devicectl failed".into()]),
            Some(note),
        );
        assert_eq!(e.code(), "DEVICE_REFUSED");
        assert_eq!(
            e.to_string(),
            "executor on mac-home: devicectl failed; iphone is still leased to local_s1 by this install"
        );
        assert_eq!(
            say_lease(DevError::Busy("an install runs".into()), Some(note)).code(),
            "DEVICE_BUSY"
        );
        assert_eq!(
            say_lease(DevError::Invalid("no holder".into()), Some(note)).code(),
            "DEVICE_INVALID"
        );
        assert_eq!(
            say_lease(DevError::NotFound("nokia".into()), Some(note)).code(),
            "DEVICE_NOT_FOUND"
        );
        // Nothing to say leaves the error exactly as it was.
        let same = say_lease(DevError::Failed("no host is reachable".into()), None);
        assert_eq!(same.to_string(), "no host is reachable");
    }

    #[tokio::test]
    async fn a_main_install_cannot_guess_what_the_device_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (repo, older, newer) = repo_with_two_commits(root);
        let ledger = root.join("guard");
        std::fs::create_dir_all(&ledger).unwrap();
        let d = Devices::open(Config {
            deploy_guard_ledger: ledger.clone(),
            ..Config::from_env(root)
        });
        let spec = device();
        let live = |sha: &str| {
            std::fs::write(
                ledger.join("ios.commit"),
                format!("runtime ios\ncommit {sha}\n"),
            )
            .unwrap();
        };

        // No record at all: the daemon says where it looked instead of saying "nothing is live".
        let e = d
            .contains_live(&spec, &repo, &newer)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("ios.commit cannot be read"), "{e}");
        assert!(e.contains("DEPLOY_GUARD_LEDGER"), "{e}");
        assert!(
            e.contains(&ledger.join("ios.commit").display().to_string()),
            "{e}"
        );

        // A record that names no commit, and one the checkout cannot resolve, are said too.
        std::fs::write(ledger.join("ios.commit"), "runtime ios\n").unwrap();
        let e = d
            .contains_live(&spec, &repo, &newer)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("names no live commit"), "{e}");
        live("0000000000000000000000000000000000000000");
        let e = d
            .contains_live(&spec, &repo, &newer)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("cannot resolve it"), "{e}");

        // What is live answers: the tip contains it, its parent does not.
        live(&newer);
        assert!(d.contains_live(&spec, &repo, &newer).await.unwrap());
        assert!(!d.contains_live(&spec, &repo, &older).await.unwrap());
    }
}
