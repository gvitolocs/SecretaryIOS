//! The repo pipeline every coding session goes through (design: `docs/design/agents-pipeline.md`):
//! task → workspace → merge → deploy → device.
//!
//! - A **task** is a workspace someone registered with `lagent task start` (or adopted from a
//!   hand-made worktree): who owns it, which session works in it, its branch.
//! - A **job** is one merge or deploy. Each repo has its own FIFO queue and lock: one job at a
//!   time per repo, so one repo's long gate never holds up another's.
//!   Each runs as its own process (`lagent pipeline-exec <dir>`, under the repo's merge lock,
//!   as a transient systemd unit when there is one), so restarting agentd, or deploying it,
//!   doesn't stop a job. agentd writes `job.json`; the executor ([`exec`]) appends to `log`
//!   and writes `result.json`.
//! - A **lease** says who may use a device (iPhone, Kindle, ...) until when.
//!
//! The queue worker and what happens after a job are in `manager/pipeline.rs`.

use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::store::{Store, StoreError};

pub mod exec;
mod kill;
pub mod repo;
mod sweep;
mod warm;

/// A registered piece of work: one workspace, one branch, one session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub workspace_id: String,
    pub title: String,
    /// The main checkout.
    pub repo: String,
    pub branch: String,
    /// The branch it merges into (`main`).
    pub trunk: String,
    /// The commit its worktree was made from, when `lagent task start --base` named one instead
    /// of the trunk tip: the full id it resolved to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// What the caller typed for it (`--base`): a tag, a branch, an abbreviation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    /// Who asked for it (`owner`, a session's name, an agent id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The Claude session (`local_…`) or Lucina agent working in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// `start` (lagent task start) or `adopt` (a hand-made worktree taken over).
    pub via: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_job: Option<String>,
    /// The commit main got from this task's last merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    /// The flaw this task fixes (`lagent task start --flaw`): a merge records its commit there,
    /// a deploy its tag (`lucina-rs flaws`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flaw: Option<String>,
    /// The platform of that flaw (`--target`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flaw_target: Option<String>,
    /// The stale question sent to Lucina's decide API (`dc-…`), so it is asked once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_decision: Option<String>,
}

/// A Claude session working in Lucina workspaces, and the agent that shows it
/// (`manager/sessions.rs`). A live session's workspaces are never swept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSession {
    pub session_id: String,
    pub agent_id: String,
    pub host: String,
    /// The workspaces it works in, the latest last.
    #[serde(default)]
    pub workspaces: Vec<String>,
    pub last_seen_ms: u64,
    /// It ended, or went silent. The next beat clears this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Merge,
    Deploy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn done(self) -> bool {
        matches!(
            self,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        )
    }
}

/// What the executor reads (`job.json`). Paths are absolute.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spec {
    pub job_id: String,
    pub kind: JobKind,
    /// The main checkout.
    pub repo: String,
    pub trunk: String,
    /// `origin` when the repo has one; else the trunk is a local branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// Where the landing and deploy worktrees go (`~/Projects/.worktrees/<Repo>`).
    pub work_root: String,
    /// `CARGO_TARGET_DIR` for the gates and builds (shared between jobs of a repo).
    pub target_dir: String,
    /// The configured boundary for cache cleanup; absent in jobs queued by older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_root: Option<PathBuf>,
    /// The host's build root as the daemon saw it when it queued the job (LA-R201 S1): the executor
    /// guards a target under it with its marker. Absent on a host without one, and in older jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_root: Option<PathBuf>,
    /// Merge: the branch and the commit queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Deploy: the runtime (a `deploy/targets.tsv` row with a recipe in `.lucina/pipeline.toml`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// diffgate waivers, `rule=reason` (said in the report).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// Deploy even when `deploy-guard plan` sees nothing new.
    #[serde(default)]
    pub force: bool,
    /// Merge: run the tests of touched crates even under `cargo = "check"`.
    #[serde(default)]
    pub full: bool,
    /// The commit ledger (`<state>/commit-ledger.jsonl`), exported to the gates as
    /// `LAGENT_COMMIT_LEDGER`; absent in jobs queued by older daemons (the default state dir is used).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<String>,
    /// Merge: who requested it (`by` in the waivers file); absent in jobs queued by older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
    /// Merge: the `Lead:` trailer values of the commits it lands (distinct, first seen first, at most 8,
    /// each cleaned and at most 40 characters), read when it was queued; empty when none, when git failed, and in jobs
    /// queued by older daemons.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leads: Vec<String>,
    /// Merge: the same for the `Change:` trailers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateResult {
    pub name: String,
    pub command: String,
    pub ok: bool,
    pub seconds: u64,
    /// It failed, then passed when run again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub flaky: bool,
}

/// What the executor wrote (`result.json`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub ok: bool,
    /// `MERGED`, `NOTHING_TO_MERGE`, `CONFLICT`, `GATE_FAILED`, `PUSH_FAILED`, `DEPLOYED`,
    /// `NOTHING_TO_DEPLOY`, `REFUSED`, `NO_RECIPE`, `INSTALL_FAILED`, `FAILED`, ...
    pub code: String,
    pub message: String,
    /// Merge: the commit the trunk now points at. Deploy: the commit deployed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<String>,
    /// `merge` or `already` (`rebase` in jobs from before 2026-11-07).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<GateResult>,
    /// Files that conflicted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    /// Merge: gate files (`.lucina/`, scripts the gates run, `[merge] gate_files`) this merge changes.
    /// Set when the merge was refused for it (`GATE_CHANGE_NEEDS_ALLOW`) or let through by `--allow gate-change`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gate_changes: Vec<String>,
    /// Merge: the trunk had no pipeline file and this merge's added one judged the merge (`--allow gate-change`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rules_from_merge: bool,
    /// Merge: the reason of the `spec-change` allow the gates were run with (lagent only carries it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_change: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub job_id: String,
    pub seq: i64,
    pub kind: JobKind,
    pub state: JobState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
    /// Keep the workspace after the merge (it continues from the merged commit).
    #[serde(default)]
    pub keep: bool,
    /// `lagent job next`: ahead of the other queued jobs of its repo.
    #[serde(default)]
    pub priority: bool,
    pub spec: Spec,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// The systemd unit (or `pid:<n>`) running it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    /// What agentd did after the job (archived the workspace, kept it, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// Who may use a device, until when.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lease {
    pub device: String,
    pub holder: String,
    pub purpose: String,
    pub acquired_at: String,
    pub expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// The devices Lucina hands out (`lagent device ls`).
pub const DEVICES: &[(&str, &str)] = &[
    (
        "iphone",
        "Giuseppe - iPhone (iPhone 16e): Secretary iOS builds, installed from the Mac with ios-install",
    ),
    (
        "stick",
        "Samsung laptop USB stick (gbgo): LucinaOS Juno images",
    ),
    (
        "kindle",
        "Kindle Paperwhite 3 (pw3): LucinaOS Minerva reader",
    ),
    ("poco", "POCO X3 (surya): LucinaOS Diana"),
];

/// The build root's marker (LA-C089): the regular file `<root>/.lucina-build-root`, written once by
/// hand at install; it is there exactly when the root's volume is mounted.
pub const BUILD_ROOT_MARKER: &str = ".lucina-build-root";

/// The build root on the mybook disk (LA-C089): `<passwd home>/mnt/mybook/cargo-target`, the home
/// read from the user database and never `$HOME`. Only a host with the directory
/// `<passwd home>/mnt/mybook` has one (nezopt, mounted or not); elsewhere (surya) there is none, and
/// nothing asks for its marker. A uid without a passwd home has none here either, but its executor
/// fails its jobs closed (LA-R201 S1).
pub fn build_root() -> Option<PathBuf> {
    build_root_of(exec::passwd_home().as_deref())
}

/// The directory whose presence under the passwd home says the host has a build root.
const MYBOOK_DIR: &str = "mnt/mybook";

/// [`build_root`] for the passwd home `home`.
fn build_root_of(home: Option<&Path>) -> Option<PathBuf> {
    let mybook = home?.join(MYBOOK_DIR);
    mybook.is_dir().then(|| mybook.join("cargo-target"))
}

/// The default target root: `<build root>/landing` on a host with a build root, with no fallback;
/// on a host without one, `<home>/.cache/cargo-target` as before LA-C089.
fn default_target_root(build_root: Option<PathBuf>, home: &Path) -> PathBuf {
    build_root
        .map(|r| r.join("landing"))
        .unwrap_or_else(|| home.join(".cache/cargo-target"))
}

/// How much of the finished history a tick keeps: this many jobs however old, plus every job younger
/// than [`KEEP_JOB_DAYS`] (P2-3). A daemon may set its own in [`Config`].
pub const KEEP_JOBS: usize = 200;
/// Days a finished job is kept for, past [`KEEP_JOBS`] of them.
pub const KEEP_JOB_DAYS: i64 = 30;

/// Where jobs live and how they are started.
#[derive(Debug, Clone)]
pub struct Config {
    /// `<state>/pipeline`: `jobs/<id>/{job.json,log,result.json}`.
    pub dir: PathBuf,
    /// The executor (`LUCINA_AGENTD_LAGENT`, else `lagent` beside this binary, else `~/.local/bin/lagent`).
    pub lagent: PathBuf,
    /// Run jobs as transient systemd user units (`LUCINA_AGENTD_PIPELINE_SPAWN=direct` turns it off).
    pub systemd: bool,
    /// `CARGO_TARGET_DIR`s go under it (`<build root>/landing`, [`build_root`]; on a host without
    /// one, `~/.cache/cargo-target`).
    pub target_root: PathBuf,
    /// This host's build root ([`build_root`]), put into every job queued ([`Spec::build_root`]).
    pub build_root: Option<PathBuf>,
    /// `$WT_ROOT` (`~/Projects/.worktrees`).
    pub work_root: PathBuf,
    /// `<state>/locks`: the merge locks of this state directory, mode 0700 ([`Config::lock_for`]).
    pub locks: PathBuf,
    /// The merge lock of the shared repos: SecretaryIOS's merges and every deploy
    /// (`LUCINA_AGENTD_MERGE_LOCK` for tests, else `<locks>/merge.lock`).
    pub lock: PathBuf,
    /// The lock the installed deploy-guard names itself ([`MERGE_LOCK`]), which a job of the shared
    /// repos holds beside [`Config::lock`]. `None` when `LUCINA_AGENTD_MERGE_LOCK` replaces the whole
    /// pair: a test's lock is a file of its own, and taking the host's would queue the test behind a
    /// real deploy.
    pub guard_lock: Option<PathBuf>,
    /// How much of the finished history the tick keeps ([`KEEP_JOBS`], [`KEEP_JOB_DAYS`]), given to
    /// [`Pipeline::prune_old_jobs`].
    pub keep_jobs: usize,
    pub keep_job_days: i64,
}

impl Config {
    pub fn from_env(state_dir: &Path) -> Self {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let lagent = std::env::var_os("LUCINA_AGENTD_LAGENT")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.join("lagent")))
                    .filter(|p| p.is_file())
            })
            .unwrap_or_else(|| home.join(".local/bin/lagent"));
        let systemd = std::env::var("LUCINA_AGENTD_PIPELINE_SPAWN")
            .map(|v| v != "direct")
            .unwrap_or(true)
            && std::env::var_os("XDG_RUNTIME_DIR").is_some()
            && crate::process::resolve_program("systemd-run").is_some();
        let projects = std::env::var_os("WT_PROJECTS")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("Projects"));
        let build_root = build_root();
        let locks = state_dir.join("locks");
        // The one name a test may stand in for: it replaces both locks of a shared job, so nothing
        // under /tmp is taken from a test run.
        let only = std::env::var_os("LUCINA_AGENTD_MERGE_LOCK").map(PathBuf::from);
        Config {
            dir: state_dir.join("pipeline"),
            lagent,
            systemd,
            target_root: std::env::var_os("LUCINA_AGENTD_TARGET_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| default_target_root(build_root.clone(), &home)),
            build_root,
            work_root: std::env::var_os("WT_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| projects.join(".worktrees")),
            locks: locks.clone(),
            lock: only.clone().unwrap_or_else(|| locks.join("merge.lock")),
            guard_lock: only.is_none().then(|| PathBuf::from(MERGE_LOCK)),
            keep_jobs: KEEP_JOBS,
            keep_job_days: KEEP_JOB_DAYS,
        }
    }

    /// The locks a job holds, outermost first. Each repo has its own under the state directory, so a
    /// long LucinaOS gate never holds up SecretaryIOS. A deploy, and a SecretaryIOS merge, also hold
    /// [`MERGE_LOCK`]: the deploy-guard every recipe runs (`deploy/surya/install-binary.sh`,
    /// `deploy/tetris/install-binary.sh`) and the runbooks in `docs/repo-workflow.md` name that path
    /// themselves, so a job that moved the trunk they protect without holding it would race them.
    pub fn lock_for(&self, repo: &str, kind: JobKind) -> Vec<PathBuf> {
        let name = Path::new(repo)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if kind == JobKind::Deploy || name == SHARED_LOCK_REPO {
            return match &self.guard_lock {
                Some(g) if g != &self.lock => vec![self.lock.clone(), g.clone()],
                _ => vec![self.lock.clone()],
            };
        }
        vec![self.locks.join(format!("merge-{name}.lock"))]
    }

    pub fn job_dir(&self, id: &str) -> PathBuf {
        self.dir.join("jobs").join(id)
    }

    /// Make the lock files real before `flock` is asked to take them: it creates the file it is
    /// given, but no directory, and neither it nor `mkdir` chooses the mode. `0700` on the directory
    /// and `O_NOFOLLOW` on the file are the point — a lock in a directory anyone may write to is
    /// only a lock if nobody else can name a file into its place (P1-9). A job that cannot prepare
    /// its lock does not start.
    pub fn prepare_locks(&self, locks: &[PathBuf]) -> std::io::Result<()> {
        make_lock_dir(&self.locks)?;
        for lock in locks {
            // Only a lock under the state directory is ours to make and to set the mode of: the
            // guard lock ([`MERGE_LOCK`]) sits in `/tmp`, whose directory belongs to the system.
            if lock.starts_with(&self.locks) {
                if let Some(parent) = lock.parent() {
                    make_lock_dir(parent)?;
                }
            }
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .mode(0o600)
                .custom_flags(O_NOFOLLOW)
                .open(lock)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", lock.display())))?;
        }
        Ok(())
    }
}

/// `dir` as a lock directory: 0700, whatever made it. Created recursively, and the mode set
/// afterwards because `DirBuilder`'s mode applies only to the directory this call made.
fn make_lock_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", dir.display())))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", dir.display())))
}

/// The repo whose merges share the trunk lock with every deploy.
pub const SHARED_LOCK_REPO: &str = "SecretaryIOS";

/// `O_NOFOLLOW` on Linux. rustix keeps it in a flag set; `std`'s `custom_flags` wants the number.
const O_NOFOLLOW: i32 = 0o400000;

/// Whether `name` can only ever be one directory of its own: no separator, no traversal, no empty
/// or dotted name. An id read back from a record is used to build a path ([`Config::job_dir`]), and
/// this is what makes that path stay where the pipeline put it.
fn is_dir_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && Path::new(name).file_name().is_some_and(|f| f == name)
}

/// The lock the installed deploy-guard checks by name, and the one the hand runbooks flock: a job of
/// the shared repos holds it beside its own lock under the state directory ([`Config::lock_for`]).
pub const MERGE_LOCK: &str = "/tmp/lucina-merge.lock";

/// The name of the transient systemd unit that runs a job's executor: `lagent-job-<id>` (without the
/// `job_` prefix), made by `manager::pipeline::start_runner`. The executor reads its own control group
/// against this name before it binds its steps to it (LA-C038).
pub fn runner_unit(job_id: &str) -> String {
    format!("lagent-job-{}", job_id.trim_start_matches("job_"))
}

pub fn new_id(prefix: &str) -> String {
    format!(
        "{prefix}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
}

/// The pipeline's tables in the agents database.
#[derive(Clone)]
pub struct Pipeline {
    store: Arc<Store>,
    pub config: Config,
    /// Wakes the queue worker.
    pub wake: Arc<tokio::sync::Notify>,
}

impl Pipeline {
    pub fn open(store: Arc<Store>, config: Config) -> Result<Self, StoreError> {
        store.with_db(|db| {
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS pipeline_tasks (id TEXT PRIMARY KEY, record TEXT NOT NULL);
                 CREATE TABLE IF NOT EXISTS pipeline_jobs (
                     id TEXT PRIMARY KEY,
                     seq INTEGER NOT NULL,
                     state TEXT NOT NULL,
                     record TEXT NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS pipeline_jobs_state ON pipeline_jobs (state, seq);
                 CREATE TABLE IF NOT EXISTS device_leases (device TEXT PRIMARY KEY, record TEXT NOT NULL);
                 CREATE TABLE IF NOT EXISTS claude_sessions (id TEXT PRIMARY KEY, record TEXT NOT NULL);",
            )
        })?;
        std::fs::create_dir_all(config.dir.join("jobs"))?;
        // The merge locks live with the jobs they protect, in a directory no other user may write
        // to (P1-9): `flock` makes the file it is given but never the directory above it.
        config.prepare_locks(&[])?;
        Ok(Pipeline {
            store,
            config,
            wake: Arc::new(tokio::sync::Notify::new()),
        })
    }

    fn put(&self, table: &str, id: &str, json: String) -> Result<(), StoreError> {
        self.store.with_db(|db| {
            db.execute(&format!("INSERT INTO {table} VALUES (?1, ?2) ON CONFLICT DO UPDATE SET record = excluded.record"), params![id, json])
        })?;
        Ok(())
    }

    fn get<T: serde::de::DeserializeOwned>(
        &self,
        table: &str,
        key: &str,
        id: &str,
    ) -> Result<Option<T>, StoreError> {
        let json: Option<String> = self.store.with_db(|db| {
            db.query_row(
                &format!("SELECT record FROM {table} WHERE {key} = ?1"),
                params![id],
                |r| r.get(0),
            )
            .optional()
        })?;
        Ok(match json {
            Some(j) => Some(serde_json::from_str(&j)?),
            None => None,
        })
    }

    fn all<T: serde::de::DeserializeOwned>(&self, sql: &str) -> Result<Vec<T>, StoreError> {
        let rows: Vec<String> = self.store.with_db(|db| {
            let mut stmt = db.prepare(sql)?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()
        })?;
        rows.iter()
            .map(|j| serde_json::from_str(j).map_err(StoreError::from))
            .collect()
    }

    pub fn save_task(&self, t: &Task) -> Result<(), StoreError> {
        self.put("pipeline_tasks", &t.workspace_id, serde_json::to_string(t)?)
    }

    pub fn task(&self, workspace_id: &str) -> Option<Task> {
        self.get("pipeline_tasks", "id", workspace_id)
            .ok()
            .flatten()
    }

    pub fn tasks(&self) -> Vec<Task> {
        self.all("SELECT record FROM pipeline_tasks ORDER BY id")
            .unwrap_or_default()
    }

    pub fn update_task(&self, workspace_id: &str, f: impl FnOnce(&mut Task)) -> Option<Task> {
        let mut t = self.task(workspace_id)?;
        f(&mut t);
        self.save_task(&t).ok()?;
        Some(t)
    }

    pub fn delete_task(&self, workspace_id: &str) -> Result<(), StoreError> {
        self.store.with_db(|db| {
            db.execute(
                "DELETE FROM pipeline_tasks WHERE id = ?1",
                params![workspace_id],
            )
        })?;
        Ok(())
    }

    pub fn save_job(&self, j: &Job) -> Result<(), StoreError> {
        let json = serde_json::to_string(j)?;
        let state = serde_json::to_value(j.state)?
            .as_str()
            .unwrap_or_default()
            .to_string();
        self.store.with_db(|db| {
            db.execute(
                "INSERT INTO pipeline_jobs (id, seq, state, record) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(id) DO UPDATE SET state = excluded.state, record = excluded.record",
                params![j.job_id, j.seq, state, json],
            )
        })?;
        Ok(())
    }

    pub fn next_seq(&self) -> i64 {
        self.store
            .with_db(|db| {
                db.query_row(
                    "SELECT COALESCE(MAX(seq), 0) + 1 FROM pipeline_jobs",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap_or(1)
    }

    pub fn job(&self, id: &str) -> Option<Job> {
        self.get("pipeline_jobs", "id", id).ok().flatten()
    }

    /// Newest first, at most `limit`.
    pub fn jobs(&self, limit: usize) -> Vec<Job> {
        self.all(&format!(
            "SELECT record FROM pipeline_jobs ORDER BY seq DESC LIMIT {limit}"
        ))
        .unwrap_or_default()
    }

    /// Every job, oldest first (for join-duplicates, TC-C107).
    pub fn all_jobs(&self) -> Vec<Job> {
        self.all("SELECT record FROM pipeline_jobs ORDER BY seq")
            .unwrap_or_default()
    }

    /// Queued and running jobs, oldest first.
    pub fn active_jobs(&self) -> Vec<Job> {
        self.all(
            "SELECT record FROM pipeline_jobs WHERE state IN ('queued', 'running') ORDER BY seq",
        )
        .unwrap_or_default()
    }

    pub fn update_job(&self, id: &str, f: impl FnOnce(&mut Job)) -> Option<Job> {
        let mut j = self.job(id)?;
        f(&mut j);
        self.save_job(&j).ok()?;
        Some(j)
    }

    /// Prune the jobs that finished, are older than `max_age_days`, and are not among the newest
    /// `keep_newest` (P2-3): each one's row *and* its `<state>/pipeline/jobs/<id>` directory, which
    /// holds the log and `job.json` nobody will read again. A queued or running job is never
    /// touched, an id that could not be a directory of its own is left alone (pruning must not be a
    /// way to delete outside the jobs directory), and the directory goes before the row so that a
    /// failure in between is retried by the next tick rather than left as a row without a job.
    /// Returns the ids removed.
    pub fn prune_old_jobs(
        &self,
        keep_newest: usize,
        max_age_days: i64,
    ) -> Result<Vec<String>, StoreError> {
        let rows: Vec<(String, String)> = self.store.with_db(|db| {
            let mut stmt = db.prepare(
                "SELECT id, record FROM pipeline_jobs
                 WHERE state NOT IN ('queued', 'running') ORDER BY seq DESC",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<Result<Vec<_>, _>>()
        })?;
        let cutoff = chrono::Utc::now() - chrono::Duration::days(max_age_days.max(0));
        let mut pruned = Vec::new();
        for (n, (id, record)) in rows.iter().enumerate() {
            if n < keep_newest {
                continue;
            }
            let Some(created) = serde_json::from_str::<Job>(record)
                .ok()
                .and_then(|j| chrono::DateTime::parse_from_rfc3339(&j.created_at).ok())
            else {
                // A record that does not read gives no age to judge, so the job stays.
                continue;
            };
            if created.with_timezone(&chrono::Utc) >= cutoff {
                continue;
            }
            if !is_dir_name(id) {
                tracing::warn!(job = %id, "pipeline: a job id is not a directory name, left alone");
                continue;
            }
            match std::fs::remove_dir_all(self.config.job_dir(id)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(job = %id, error = %e, "pipeline: could not remove the job directory");
                    continue;
                }
            }
            self.store
                .with_db(|db| db.execute("DELETE FROM pipeline_jobs WHERE id = ?1", params![id]))?;
            pruned.push(id.clone());
        }
        Ok(pruned)
    }

    pub fn lease(&self, device: &str) -> Option<Lease> {
        self.get("device_leases", "device", device).ok().flatten()
    }

    pub fn leases(&self) -> Vec<Lease> {
        self.all("SELECT record FROM device_leases ORDER BY device")
            .unwrap_or_default()
    }

    pub fn save_lease(&self, l: &Lease) -> Result<(), StoreError> {
        self.put("device_leases", &l.device, serde_json::to_string(l)?)
    }

    pub fn drop_lease(&self, device: &str) -> Result<(), StoreError> {
        self.store.with_db(|db| {
            db.execute(
                "DELETE FROM device_leases WHERE device = ?1",
                params![device],
            )
        })?;
        Ok(())
    }

    pub fn claude_session(&self, id: &str) -> Option<ClaudeSession> {
        self.get("claude_sessions", "id", id).ok().flatten()
    }

    pub fn claude_sessions(&self) -> Vec<ClaudeSession> {
        self.all("SELECT record FROM claude_sessions")
            .unwrap_or_default()
    }

    pub fn save_claude_session(&self, s: &ClaudeSession) -> Result<(), StoreError> {
        self.put("claude_sessions", &s.session_id, serde_json::to_string(s)?)
    }

    pub fn drop_claude_session(&self, id: &str) -> Result<(), StoreError> {
        self.store
            .with_db(|db| db.execute("DELETE FROM claude_sessions WHERE id = ?1", params![id]))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_and_tasks_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        let cfg = Config::from_env(dir.path());
        let p = Pipeline::open(store, cfg).unwrap();
        let spec = Spec {
            job_id: "job_1".into(),
            kind: JobKind::Merge,
            repo: "/r".into(),
            trunk: "main".into(),
            remote: Some("origin".into()),
            work_root: "/w".into(),
            target_dir: "/t".into(),
            target_root: None,
            build_root: None,
            branch: Some("b".into()),
            head: Some("abc".into()),
            title: None,
            runtime: None,
            note: None,
            allow: vec![],
            force: false,
            full: false,
            ledger: None,
            requested_by: None,
            leads: vec![],
            changes: vec![],
        };
        // LA-C039: ids a merge lands are kept when there are some, left out when not, and a
        // `job.json` written by an older daemon (no such keys) still loads.
        let with = Spec {
            leads: vec!["LA".into()],
            changes: vec!["LA-C001".into()],
            ..spec.clone()
        };
        let text = serde_json::to_string(&with).unwrap();
        assert!(text.contains(r#""leads":["LA"]"#) && text.contains(r#""changes":["LA-C001"]"#));
        assert_eq!(serde_json::from_str::<Spec>(&text).unwrap(), with);
        let old = serde_json::to_string(&spec).unwrap();
        assert!(!old.contains("leads") && !old.contains("changes"), "{old}");
        let loaded: Spec = serde_json::from_str(&old).unwrap();
        assert!(loaded.leads.is_empty() && loaded.changes.is_empty());
        for (i, id) in ["job_1", "job_2"].iter().enumerate() {
            let j = Job {
                job_id: id.to_string(),
                seq: p.next_seq(),
                kind: JobKind::Merge,
                state: JobState::Queued,
                workspace_id: None,
                runtime: None,
                repo: "/r".into(),
                branch: None,
                requested_by: None,
                keep: false,
                priority: false,
                spec: Spec {
                    job_id: id.to_string(),
                    ..spec.clone()
                },
                created_at: format!("t{i}"),
                started_at: None,
                finished_at: None,
                runner: None,
                outcome: None,
                after: None,
            };
            p.save_job(&j).unwrap();
        }
        assert_eq!(
            p.active_jobs().iter().map(|j| j.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );
        p.update_job("job_1", |j| j.state = JobState::Succeeded)
            .unwrap();
        assert_eq!(p.active_jobs().len(), 1);
        assert_eq!(p.jobs(10)[0].job_id, "job_2");
        // P1-9: each repo's lock is a file of the state directory's `locks`, mode 0700. A deploy and
        // a SecretaryIOS merge, whose trunk the installed deploy-guard and the hand runbooks protect
        // under the one name they hard-code, hold that name as well.
        assert_eq!(MERGE_LOCK, "/tmp/lucina-merge.lock");
        let c = Config::from_env(dir.path());
        assert_eq!(c.locks, dir.path().join("locks"));
        assert_eq!(c.lock, dir.path().join("locks/merge.lock"));
        assert_eq!(c.guard_lock.as_deref(), Some(Path::new(MERGE_LOCK)));
        assert_eq!(
            c.lock_for("/p/Lucina/SecretaryIOS", JobKind::Merge),
            vec![
                dir.path().join("locks/merge.lock"),
                PathBuf::from(MERGE_LOCK)
            ]
        );
        assert_eq!(
            c.lock_for("/p/Lucina/LucinaOS", JobKind::Merge),
            vec![dir.path().join("locks/merge-LucinaOS.lock")]
        );
        assert_eq!(
            c.lock_for("/p/Lucina/LucinaOS", JobKind::Deploy),
            vec![
                dir.path().join("locks/merge.lock"),
                PathBuf::from(MERGE_LOCK)
            ]
        );
        // `LUCINA_AGENTD_MERGE_LOCK` replaces the pair: a test takes a file of its own and never the
        // host's lock.
        let t = Config {
            lock: PathBuf::from("/t/lock"),
            guard_lock: None,
            ..Config::from_env(dir.path())
        };
        assert_eq!(
            t.lock_for("/p/Lucina/LucinaOS", JobKind::Deploy),
            vec![PathBuf::from("/t/lock")]
        );
    }

    /// P1-9: the lock directory is 0700, its files 0600, and a link standing at a lock's name is
    /// refused rather than followed: whoever may write the directory must not choose what the job
    /// locks.
    #[test]
    fn a_lock_is_a_file_of_our_own_not_a_link_someone_left() {
        let dir = tempfile::tempdir().unwrap();
        let c = Config::from_env(dir.path());
        let lock = c.locks.join("merge-proj.lock");
        c.prepare_locks(std::slice::from_ref(&lock)).unwrap();
        assert_eq!(
            c.locks.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(lock.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_file(&lock).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), &lock).unwrap();
        let e = c.prepare_locks(&[lock]).unwrap_err();
        assert!(e.to_string().contains("Too many levels"), "{e}");
        // A lock outside the state directory is opened, but the directory above it is not made ours
        // to change: `/tmp`, where the guard lock lives, belongs to the system.
        let foreign = dir.path().join("foreign");
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::set_permissions(&foreign, std::fs::Permissions::from_mode(0o755)).unwrap();
        c.prepare_locks(&[foreign.join("merge.lock")]).unwrap();
        assert_eq!(
            foreign.metadata().unwrap().permissions().mode() & 0o777,
            0o755
        );
        // And one whose directory nobody made is an error, not a job started under no lock at all.
        assert!(c
            .prepare_locks(&[dir.path().join("gone/merge.lock")])
            .is_err());
    }

    /// A job as the queue stores one, with the state and the age the test asks for.
    fn saved_job(p: &Pipeline, id: &str, state: JobState, created_at: &str) {
        let job = Job {
            job_id: id.to_string(),
            seq: p.next_seq(),
            kind: JobKind::Merge,
            state,
            workspace_id: None,
            runtime: None,
            repo: "/r".into(),
            branch: None,
            requested_by: None,
            keep: false,
            priority: false,
            spec: Spec {
                job_id: id.to_string(),
                kind: JobKind::Merge,
                repo: "/r".into(),
                trunk: "main".into(),
                remote: None,
                work_root: "/w".into(),
                target_dir: "/t".into(),
                target_root: None,
                build_root: None,
                branch: None,
                head: None,
                title: None,
                runtime: None,
                note: None,
                allow: vec![],
                force: false,
                full: false,
                ledger: None,
                requested_by: None,
                leads: vec![],
                changes: vec![],
            },
            created_at: created_at.to_string(),
            started_at: None,
            finished_at: None,
            runner: None,
            outcome: None,
            after: None,
        };
        p.save_job(&job).unwrap();
        let dir = p.config.job_dir(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("log"), "work\n").unwrap();
    }

    /// P2-3: a finished job goes when it is both out of the newest `keep_newest` and older than
    /// `max_age_days`, and its row and its directory go together. A job that has not finished stays
    /// however old it is: pruning a running job would leave its executor writing into nothing.
    #[test]
    fn an_old_finished_job_loses_its_row_and_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        let p = Pipeline::open(store, Config::from_env(dir.path())).unwrap();
        let old = "2020-01-01T00:00:00.000Z";
        saved_job(&p, "job_old", JobState::Succeeded, old);
        saved_job(&p, "job_run", JobState::Running, old);
        saved_job(&p, "job_new", JobState::Failed, &crate::now_iso());

        // The newest two cover everything, so nothing is old enough to prune yet.
        assert_eq!(p.prune_old_jobs(2, 30).unwrap(), Vec::<String>::new());
        assert!(p.job("job_old").is_some());
        // With room for one, the oldest finished job goes: row and directory both.
        assert_eq!(
            p.prune_old_jobs(1, 30).unwrap(),
            vec!["job_old".to_string()]
        );
        assert!(p.job("job_old").is_none());
        assert!(!p.config.job_dir("job_old").exists());
        assert!(p.job("job_run").is_some(), "a running job is never pruned");
        assert!(p.job("job_new").is_some(), "the newest kept their places");
        // Pruning again says nothing more went.
        assert_eq!(p.prune_old_jobs(0, 30).unwrap(), Vec::<String>::new());
    }

    /// P2-3: the age limit is the second way out, so a job queued today survives a `keep_newest` of
    /// nothing, and one stamped with a date nobody can read is not pruned by a guess.
    #[test]
    fn a_job_too_young_to_prune_and_one_whose_age_cannot_be_read_stay() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        let p = Pipeline::open(store, Config::from_env(dir.path())).unwrap();
        saved_job(&p, "job_young", JobState::Succeeded, &crate::now_iso());
        saved_job(&p, "job_unreadable", JobState::Succeeded, "yesterday");
        assert_eq!(p.prune_old_jobs(0, 30).unwrap(), Vec::<String>::new());
        assert!(p.job("job_young").is_some());
        assert!(p.job("job_unreadable").is_some());
        assert!(p.config.job_dir("job_unreadable").join("log").exists());
    }

    /// P2-3: an id that names a path rather than a directory of its own is left in the table. Without
    /// this the record of one corrupt job would be a `remove_dir_all` of anything the daemon can reach.
    #[test]
    fn a_job_id_that_is_not_a_directory_name_is_never_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        let p = Pipeline::open(store, Config::from_env(dir.path())).unwrap();
        for id in ["../outside", "a/b", "", "."] {
            saved_job(&p, id, JobState::Succeeded, "2020-01-01T00:00:00.000Z");
        }
        assert_eq!(p.prune_old_jobs(0, 30).unwrap(), Vec::<String>::new());
        for id in ["../outside", "a/b", "", "."] {
            assert!(p.job(id).is_some(), "{id} was pruned by its id");
        }
        assert!(dir.path().parent().unwrap().exists());
        for (name, ok) in [
            ("job_9c0d2e1f3a4b", true),
            ("../outside", false),
            ("a/b", false),
            ("", false),
            (".", false),
            ("..", false),
            ("a\\b", false),
        ] {
            assert_eq!(is_dir_name(name), ok, "{name}");
        }
    }

    /// LA-C089 item 8: a host has the build root exactly when `<passwd home>/mnt/mybook` is there,
    /// mounted or not; elsewhere the target root stays `<home>/.cache/cargo-target`.
    #[test]
    fn only_a_host_with_mnt_mybook_has_the_build_root() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().join("surya");
        std::fs::create_dir_all(&home).unwrap();
        assert_eq!(build_root_of(Some(&home)), None);
        assert_eq!(
            default_target_root(build_root_of(Some(&home)), &home),
            home.join(".cache/cargo-target")
        );
        assert_eq!(build_root_of(None), None);
        assert!(!home.join("mnt").exists(), "asking created the mount point");

        let home = scratch.path().join("nezopt");
        std::fs::create_dir_all(home.join("mnt/mybook")).unwrap();
        let root = home.join("mnt/mybook/cargo-target");
        assert_eq!(build_root_of(Some(&home)), Some(root.clone()));
        assert_eq!(
            default_target_root(build_root_of(Some(&home)), &home),
            root.join("landing")
        );
        assert!(!root.exists(), "asking created the build root");
    }

    /// LA-C089: `Config::from_env` in a child of this test binary, with `HOME` at `home` and
    /// `LUCINA_AGENTD_TARGET_ROOT` as `root`; the child prints its `target_root`.
    fn target_root_in_child(home: &Path, root: Option<&Path>) -> PathBuf {
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        c.args([
            "pipeline::tests::the_default_landing_root_is_on_the_mybook_root_of_the_passwd_home",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("HOME", home)
        .env("LA_C089_PRINT_TARGET_ROOT", "1");
        match root {
            Some(r) => c.env("LUCINA_AGENTD_TARGET_ROOT", r),
            None => c.env_remove("LUCINA_AGENTD_TARGET_ROOT"),
        };
        let out = c.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        text.lines()
            .find_map(|l| l.split_once("target_root="))
            .map(|(_, p)| PathBuf::from(p))
            .unwrap_or_else(|| panic!("the child printed no target_root: {text}"))
    }

    #[test]
    fn the_default_landing_root_is_on_the_mybook_root_of_the_passwd_home() {
        if std::env::var_os("LA_C089_PRINT_TARGET_ROOT").is_some() {
            let dir = tempfile::tempdir().unwrap();
            println!(
                "target_root={}",
                Config::from_env(dir.path()).target_root.display()
            );
            return;
        }
        // The passwd home, asked of the user database here and not through the code under test.
        let uid = rustix::process::getuid().as_raw().to_string();
        let entry = std::process::Command::new("getent")
            .args(["passwd", &uid])
            .output()
            .unwrap();
        let entry = String::from_utf8_lossy(&entry.stdout).to_string();
        let passwd_home = PathBuf::from(entry.trim().split(':').nth(5).unwrap());
        let scratch = tempfile::tempdir().unwrap();
        let fake_home = scratch.path().join("not-the-passwd-home");
        let got = target_root_in_child(&fake_home, None);
        // Item 8: only a host with `<passwd home>/mnt/mybook` has the build root (only looked at here).
        if passwd_home.join("mnt/mybook").is_dir() {
            assert_eq!(got, passwd_home.join("mnt/mybook/cargo-target/landing"));
            assert!(
                !got.starts_with(&fake_home),
                "the default followed $HOME: {got:?}"
            );
        } else {
            assert_eq!(got, fake_home.join(".cache/cargo-target"));
        }
        // The override still wins, as the tests use it.
        let over = scratch.path().join("override");
        assert_eq!(target_root_in_child(&fake_home, Some(&over)), over);
    }
}
