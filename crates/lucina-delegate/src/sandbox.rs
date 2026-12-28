//! Where delegated agents run, and how they are fenced in.
//!
//! - Every job gets a fresh directory `<sandbox_root>/<job>/`.
//! - Code on a real repo: the repo (under `allowed_repo_roots`) is cloned
//!   into `<job>/repo` on a new branch `lucina/<job>`. When the job ends the
//!   branch is fetched back into the repo as `lucina/<job>`: never `main`,
//!   never pushed, never deployed. Undo: delete that branch and the sandbox.
//! - Processes run under bubblewrap: the system read-only; writable only the
//!   job directory and the agent's own state (`~/.claude`, `~/.codex`, with
//!   their instruction and settings files read-only); hidden: `~/Projects`
//!   (other repos), `~/scratch` (other jobs), `~/.ssh`, `~/.config`,
//!   `~/secrets`, keyrings, the user's systemd and D-Bus, the docker socket.
//!   Network stays (the agents need their APIs).
//! - A **pinned pilot run** of a stranger's repository (`Isolation::Locked`,
//!   TC-C043): `prepare_pinned` clones one full commit over `https` from a public host
//!   into `<job>/repo` and leaves no remote behind. This fence is **built for the run**
//!   rather than the host's tree with pieces hidden: no `/` is bound at all, only the
//!   read-only system directories, the classic `/bin`, `/lib`, `/lib64`, `/sbin` carried
//!   over as the host has them (a merged-`/usr` symlink recreated, a real directory bound
//!   read-only) and a closed
//!   configuration allowlist (the three lists in [`pilot_bwrap_args`]), the run's own
//!   `/proc` and a read-only `/dev` that keeps only its device nodes, and four bounded
//!   writable places with the root remounted read-only behind them: the job directory
//!   (measured against the total byte cap), `/tmp` and `/dev/shm` (each capped at
//!   `tmpfs_mib`, and charged to the scope's memory), and `/dev` (read-only, so it holds
//!   no file). The run is capped: no agent state
//!   directory and no caller environment
//!   (an empty start plus PATH, LANG and HOME), no network, memory/PIDs/CPU limited on
//!   the run's own transient systemd scope, an `RLIMIT_FSIZE` per file, and a host-side
//!   supervisor stopping the run when its directory passes the total byte cap. Without
//!   a user manager to hold those caps the run is refused, never started uncapped;
//!   `pilot_command` builds the argv, and no API agent runs under this kind.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

use crate::config::{DelegateConfig, Isolation, PilotCaps};

/// A prepared workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    /// `<root>/<job>`: what the sandbox may write.
    pub dir: PathBuf,
    /// Where the agent starts (`dir`, or `dir/repo`).
    pub workdir: PathBuf,
    /// Code on a repo: the real repo and the branch.
    pub repo: Option<PathBuf>,
    pub branch: Option<String>,
    /// A pinned clone: the commit checked out (TC-C043). `None` for the moving
    /// default-branch clone and the plain (non-repo) sandbox.
    pub sha: Option<String>,
}

pub fn branch_name(job_id: &str) -> String {
    format!("lucina/{}", &job_id[..job_id.len().min(8)])
}

/// A repo path the owner named: must be a git repo under an allowed root.
pub fn check_repo(cfg: &DelegateConfig, path: &str) -> Result<PathBuf, String> {
    let p = Path::new(path.trim());
    if !p.is_absolute() {
        return Err("the repo path must be absolute".into());
    }
    let canon = std::fs::canonicalize(p).map_err(|_| "no such folder".to_owned())?;
    if !cfg
        .allowed_repo_roots
        .iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .any(|root| canon.starts_with(&root) && canon != root)
    {
        return Err("it is outside the allowed project folders".into());
    }
    if canon.starts_with(
        std::fs::canonicalize(&cfg.sandbox_root).unwrap_or_else(|_| cfg.sandbox_root.clone()),
    ) {
        return Err("it is a sandbox".into());
    }
    if !canon.join(".git").exists() {
        return Err("it is not a git repository".into());
    }
    Ok(canon)
}

/// The names removed from the environment of every `git` the delegate runs outside the
/// fence (the repo clone/publish steps). The owner's own `HOME` stays, so his identity
/// and aliases in `~/.gitconfig` still apply — but a variable that would **redirect** git
/// at some other config, object store, index or trace file is dropped, so neither the
/// server's loaded environment nor a concurrent test's `set_var` can make one of these
/// git calls read an attacker-chosen config or write outside the job directory (findings
/// 8, 12). The pinned-clone path is stricter still (it empties the environment outright).
const GIT_UNSAFE_ENV: &[&str] = &[
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_TRACE",
    "GIT_TRACE2",
    "GIT_TRACE2_EVENT",
    "GIT_TRACE2_PERF",
    "GIT_TRACE_SETUP",
    "GIT_ASKPASS",
    "SSH_AUTH_SOCK",
];

async fn git(args: &[&str], cwd: &Path) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for k in GIT_UNSAFE_ENV {
        cmd.env_remove(k);
    }
    let out = cmd.output().await.map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(format!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        ))
    }
}

/// The transports `git` may use for the pinned clone: only `https`. Everything
/// else (`file`, `ext`, `ssh`, …) is denied by `protocol.allow=never`, with
/// `https` re-allowed explicitly, so no attacker-chosen URL reaches the host's
/// filesystem, a helper program, or another protocol (TC-C043 findings 2/3). A
/// test build re-allows `file` for the one offline source (see [`git_pinned`]).
const GIT_PINNED_CONFIG: &[&str] = &[
    // `-c` keys that must never be overridden: no credential helper, no hooks, no
    // submodules, no sideways protocol, only https, and no automatic maintenance.
    "credential.helper=",
    "protocol.allow=never",
    "protocol.https.allow=always",
    "protocol.ext.allow=never",
    "protocol.file.allow=never",
    "protocol.ssh.allow=never",
    "protocol.git.allow=never",
    "core.hooksPath=/dev/null",
    "submodule.recurse=false",
    "fetch.recurseSubmodules=no",
    "gc.auto=0",
    "maintenance.auto=0",
];

/// The one `PATH` a pinned clone's git sees (finding 8), the same pinned value the
/// fence hands the run, so `git` and its helpers still resolve from an emptied
/// environment.
const GIT_PINNED_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// Run one step of the pinned clone with every config attack surface closed.
/// `git -c …` overrides come from [`GIT_PINNED_CONFIG`], with `protocol.file`
/// flipped to `allow` only when `allow_local` is set (a test build's offline
/// `file://` source). The environment is **emptied** first and rebuilt from
/// [`GIT_PINNED_PATH`] plus the git-pinning names (finding 8), so nothing the
/// delegate process carries — `GIT_TRACE`, `GIT_TRACE2_EVENT`,
/// `GIT_ALTERNATE_OBJECT_DIRECTORIES`, `http_proxy`, a stray token — reaches the
/// one step that runs with the owner's rights; `GIT_CONFIG_GLOBAL`/`GIT_CONFIG_SYSTEM`
/// point at `/dev/null` and `GIT_CONFIG_NOSYSTEM` is a second belt, so the host's
/// gitconfig cannot rewrite the URL (`insteadOf`) or install a filter/helper;
/// `GIT_ALLOW_PROTOCOL` is the transport pin at the environment layer; a pinned
/// `HOME` (the fresh clone dir) means nothing user-scoped is read; and with no
/// askpass / ssh-agent variable surviving the clear, no prompt or agent can be
/// reached. No shell is involved (args are passed directly), and a fresh, empty
/// repo defines no filter program or attribute macro, so no content filter or hook
/// can run.
async fn git_pinned(cwd: &Path, allow_local: bool, sub: &[&str]) -> Result<String, String> {
    let mut args: Vec<String> = Vec::new();
    for kv in GIT_PINNED_CONFIG {
        if allow_local && *kv == "protocol.file.allow=never" {
            continue;
        }
        args.push("-c".into());
        args.push((*kv).into());
    }
    if allow_local {
        args.push("-c".into());
        args.push("protocol.file.allow=always".into());
    }
    args.extend(sub.iter().map(|s| (*s).to_string()));
    // `GIT_ALLOW_PROTOCOL` is a colon-separated list: the same pin as the `-c`
    // protocol keys above, at the environment layer.
    let protocol = if allow_local { "file:https" } else { "https" };
    let out = tokio::process::Command::new("git")
        .args(&args)
        .current_dir(cwd)
        // Empty the environment (finding 8): the clone is the one step that runs
        // with the owner's rights, so it must not inherit anything he carries.
        .env_clear()
        .env("PATH", GIT_PINNED_PATH)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_COUNT", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "false")
        .env("GIT_ALLOW_PROTOCOL", protocol)
        .env("HOME", cwd)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(format!(
            "git {}: {}",
            sub.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        ))
    }
}

/// The public repository host and the public model hub the tree's source-lookup
/// design names (§3-b): the *only* hosts a shipped pinned clone may fetch from.
/// Closed on purpose — a new host is a code change, not configuration.
pub const PINNED_SOURCE_HOSTS: &[&str] = &["github.com", "huggingface.co"];

/// How long and how much a pinned clone may grow to (finding 4). The clone is the
/// one step of a pilot that runs with the owner's rights and no fence, so it gets a
/// bound **of its own**, enforced while it runs: a wall-clock limit (a `git`
/// subprocess is `kill_on_drop`, the fetch cannot outlive the await) and a total
/// byte limit checked against the growing clone directory on a poll, so a hostile
/// repository cannot fill the host disk before the fenced run even starts. The
/// caller (the pilot dispatcher, P5) derives both from its configuration; the
/// defaults are generous for a real source-tree fetch.
#[derive(Debug, Clone, Copy)]
pub struct CloneBudget {
    pub time: Duration,
    pub max_bytes: u64,
}

impl Default for CloneBudget {
    fn default() -> Self {
        Self {
            time: Duration::from_secs(600),
            max_bytes: 1 << 30,
        }
    }
}

/// Validate a `https://` source URL for a pinned clone: exact scheme, the host on
/// [`PINNED_SOURCE_HOSTS`], no port, no userinfo. Returns the host on success.
fn check_pinned_url(url: &str) -> Result<String, String> {
    let rest = url.strip_prefix("https://").ok_or_else(|| {
        "a pinned clone fetches from an https:// public source host only".to_owned()
    })?;
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "a pinned clone needs a host after https://".to_owned())?;
    if authority.contains('@') {
        return Err("the pinned source must not carry userinfo".into());
    }
    if authority.contains(':') {
        return Err("the pinned source must not name a port".into());
    }
    if authority.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return Err("the pinned source must be a named host, never a bare address".into());
    }
    let host = authority.to_ascii_lowercase();
    if PINNED_SOURCE_HOSTS.contains(&host.as_str()) {
        Ok(host)
    } else {
        Err(format!(
            "the pinned source host {host} is not one of the public hosts"
        ))
    }
}

/// The pin must be a full commit id, never a short one or a branch name: a prefix is
/// ambiguous, and the checkout is compared against it in full (finding 7).
fn check_pinned_sha(sha: &str) -> Result<String, String> {
    let sha = sha.trim();
    if sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(sha.to_owned())
    } else {
        Err("the pinned commit must be a full 40-character hex sha".into())
    }
}

/// A clean clone of one external repository at a **pinned commit**, into the job's
/// sandbox (TC-C043 §3-f/§4.6). Unlike [`prepare`] this is not one of the owner's
/// repos: it fetches one of the public source hosts at `sha` with depth 1, checks
/// the commit out detached, and strips the remote so nothing can be pushed back or
/// fetched from inside. The commit it wrote down is the one the **clone** held —
/// verified against the pin in full — not a moving branch tip; whether the fenced run went on to
/// read that tree is known only from what the run itself writes (finding 10's row 9). The caller
/// pairs this with [`Isolation::Locked`] (no
/// network) so only this one-time fetch reaches the internet.
///
/// Hardening (findings 2, 3, 4, 7, 8): the shipped form accepts only `https://` to
/// a host on [`PINNED_SOURCE_HOSTS`], and every `git` step runs from an emptied,
/// fixed environment with no system or user config, no credential helper, no prompt,
/// no URL rewriting, no content filter, no hook, no submodule and only the https
/// transport. The fetch itself is bounded by `budget` — a wall clock and a total byte
/// bound checked while it runs (finding 4). Any failure, or a task cancelled mid
/// fetch, removes the whole job directory, so a bad pin neither leaks scratch nor
/// holds the job id forever (finding 7). The checked-out commit is compared in full,
/// and the id must be one.
pub async fn prepare_pinned(
    cfg: &DelegateConfig,
    job_id: &str,
    url: &str,
    sha: &str,
    budget: CloneBudget,
) -> Result<Workspace, String> {
    check_job_id(job_id)?;
    let sha = check_pinned_sha(sha)?;
    let url = url.trim();
    check_pinned_url(url)?;
    prepare_pinned_at(cfg, job_id, url, &sha, false, budget).await
}

/// A local `file://` pinned clone, **test and debug builds only** (`#[cfg(debug_assertions)]`:
/// a release binary — what the service actually runs — has no reachable `file://` path, so
/// this preserves decision (c), "local/`file` only in test builds"). It exists so the offline
/// fetch tests, and the integration binary that owns its process environment (finding 12), can
/// run without reaching a live host. `prepare_pinned` (the shipped entry point) never reaches
/// it, and it runs every `git` step just as hardened (only the `file` transport is re-allowed).
///
/// A debug build has no **standing** local-copy entry point either (finding 11): `file://` is
/// reachable only while the process carries `LUCINA_ALLOW_LOCAL_PIN=1`, which each test that
/// clones locally sets for itself. Without it the call is refused before any path is read, so a
/// locally-run debug binary cannot be walked into copying an owner-readable repository.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub async fn prepare_pinned_local(
    cfg: &DelegateConfig,
    job_id: &str,
    url: &str,
    sha: &str,
    budget: CloneBudget,
) -> Result<Workspace, String> {
    if std::env::var("LUCINA_ALLOW_LOCAL_PIN").as_deref() != Ok("1") {
        return Err(
            "a local pinned clone needs LUCINA_ALLOW_LOCAL_PIN=1: no standing file:// entry point"
                .into(),
        );
    }
    check_job_id(job_id)?;
    let sha = check_pinned_sha(sha)?;
    let url = url.trim();
    if !url.starts_with("file://") {
        return Err("a test-only pinned clone takes a file:// source".into());
    }
    prepare_pinned_at(cfg, job_id, url, &sha, true, budget).await
}

/// A job id is joined into `sandbox_root`, so it must be a single safe path
/// component: hex characters and dashes only, never `..` or an absolute path
/// (finding 10).
fn check_job_id(job_id: &str) -> Result<(), String> {
    let ok = !job_id.is_empty()
        && job_id.len() <= 64
        && job_id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err("the job id must be 1-64 hex characters or dashes".into())
    }
}

/// Removes a job's sandbox directory when it is dropped still armed (finding 7): any
/// `Err` return *and* a task cancelled at an `.await` inside the fetch run the `Drop`,
/// so an interrupted clone leaves no half-built tree and does not hold the job id.
/// Disarmed once the clone succeeds. A removal that itself fails — a tree with a mode-000
/// directory cannot be descended — is reported, never discarded, because it does leave the
/// directory and hold the id (finding 9).
struct CloneGuard {
    dir: PathBuf,
    armed: bool,
}

impl CloneGuard {
    fn new(dir: PathBuf) -> Self {
        Self { dir, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CloneGuard {
    fn drop(&mut self) {
        if self.armed {
            // The reporting sibling, not a discarded `let _ =` (finding 9): a tree this
            // process could not take back leaves the job id occupied forever, so it has to
            // leave a record too.
            remove_job_dir(&self.dir);
        }
    }
}

async fn prepare_pinned_at(
    cfg: &DelegateConfig,
    job_id: &str,
    url: &str,
    sha: &str,
    allow_local: bool,
    budget: CloneBudget,
) -> Result<Workspace, String> {
    // The job directory is created atomically (a plain `create_dir`, so two races
    // cannot both win) and canonicalised, so git's pinned `HOME` and the guard's
    // removal path are absolute (finding 7).
    let raw = cfg.sandbox_root.join(job_id);
    if let Some(parent) = raw.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("sandbox: {e}"))?;
    }
    std::fs::create_dir(&raw).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            "sandbox already exists".to_owned()
        } else {
            format!("sandbox: {e}")
        }
    })?;
    let dir = std::fs::canonicalize(&raw).map_err(|e| format!("sandbox: {e}"))?;
    // Armed from the moment the directory exists: any failure or cancellation below
    // removes the whole job directory, not just a sub-step (finding 7).
    let mut guard = CloneGuard::new(dir.clone());
    let clone = dir.join("repo");
    let head = pinned_clone(&clone, url, sha, allow_local, budget).await?;
    guard.disarm();
    Ok(Workspace {
        dir,
        workdir: clone,
        // Not one of the owner's repos, and detached: nothing to publish back.
        repo: None,
        branch: None,
        sha: Some(head),
    })
}

/// The hardened `git` steps that fetch exactly `sha` at depth 1, detach onto it and
/// strip the remote, bounded while they run by `budget` (finding 4): a wall clock on
/// the whole sequence, and a poll of the growing clone directory against the byte
/// limit that stops the fetch the moment it is passed. Returns the checked-out head
/// (verified == sha in full).
async fn pinned_clone(
    clone: &Path,
    url: &str,
    sha: &str,
    allow_local: bool,
    budget: CloneBudget,
) -> Result<String, String> {
    std::fs::create_dir_all(clone).map_err(|e| format!("sandbox: {e}"))?;
    let fetch = clone_steps(clone, url, sha, allow_local);
    let breach = watch_size(clone, budget.max_bytes);
    // Whichever bound bites first cancels the other: a timed-out `git` child is
    // `kill_on_drop`, so the fetch cannot outlive the await.
    let raced = tokio::time::timeout(
        budget.time,
        // The select must be a future to sit under the timeout: an un-awaited `select!` is
        // an expression, not a future.
        async move {
            tokio::select! {
                r = fetch => Ok(r),
                _ = breach => Err("the pinned clone passed its byte budget".to_owned()),
            }
        },
    )
    .await;
    match raced {
        Err(_elapsed) => Err("the pinned clone passed its time budget".to_owned()),
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(e),
    }
}

/// The six `git` steps of a pinned clone, split out so [`pinned_clone`] can race them
/// against the byte-budget watcher under one timeout.
async fn clone_steps(
    clone: &Path,
    url: &str,
    sha: &str,
    allow_local: bool,
) -> Result<String, String> {
    git_pinned(clone, allow_local, &["init", "--quiet"]).await?;
    git_pinned(clone, allow_local, &["remote", "add", "origin", url]).await?;
    git_pinned(
        clone,
        allow_local,
        &["fetch", "--quiet", "--depth", "1", "origin", sha],
    )
    .await?;
    git_pinned(
        clone,
        allow_local,
        &["checkout", "--quiet", "--detach", "FETCH_HEAD"],
    )
    .await?;
    git_pinned(clone, allow_local, &["remote", "remove", "origin"]).await?;
    let head = git_pinned(clone, allow_local, &["rev-parse", "HEAD"]).await?;
    // The commit that was cloned, compared in full (finding 7). This is what the fetch
    // checked out, not a claim that the fenced run executed it: the run's own report of
    // where it ran comes from inside the fence (finding 9).
    if head.len() != 40 || !head.eq_ignore_ascii_case(sha) {
        return Err(format!(
            "pinned checkout mismatch: got {head}, wanted {sha}"
        ));
    }
    Ok(head)
}

/// Resolves once the directory at `dir` holds more than `max_bytes` (finding 4). A tree that
/// **refuses** to be measured counts as a breach; a name the fetch unlinked mid-walk does not
/// (finding 3). Polls fast enough to stop a large fetch while it is still running, not after
/// it has filled the disk, and walks on a blocking thread so a large tree cannot stall the
/// reactor every 20 ms (finding 3, the same move the run supervisor makes).
async fn watch_size(dir: &Path, max_bytes: u64) {
    let dir = dir.to_path_buf();
    loop {
        let d = dir.clone();
        let over = tokio::task::spawn_blocking(move || {
            dir_size_bytes(&d).map(|n| n > max_bytes).unwrap_or(true)
        })
        .await
        // A blocking walk that died cannot be trusted to have read the tree.
        .unwrap_or(true);
        if over {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Make the job's directory (and the repo clone for code on a repo).
pub async fn prepare(
    cfg: &DelegateConfig,
    job_id: &str,
    repo: Option<&Path>,
) -> Result<Workspace, String> {
    // The job id is joined into `sandbox_root` here too, so it is checked before any
    // path is built (finding 10).
    check_job_id(job_id)?;
    let dir = cfg.sandbox_root.join(job_id);
    if dir.exists() {
        return Err("sandbox already exists".into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("sandbox: {e}"))?;
    let Some(repo) = repo else {
        return Ok(Workspace {
            workdir: dir.clone(),
            dir,
            repo: None,
            branch: None,
            sha: None,
        });
    };
    let clone = dir.join("repo");
    let (src, dst) = (repo.to_string_lossy(), clone.to_string_lossy());
    git(&["clone", "--quiet", "--no-hardlinks", &src, &dst], &dir).await?;
    let branch = branch_name(job_id);
    git(&["checkout", "--quiet", "-b", &branch], &clone).await?;
    // No way back to the real repo from inside the sandbox.
    git(&["remote", "remove", "origin"], &clone).await?;
    Ok(Workspace {
        dir,
        workdir: clone,
        repo: Some(repo.to_path_buf()),
        branch: Some(branch),
        sha: None,
    })
}

/// After a code job on a repo: the branch goes back into the real repo as
/// `lucina/<job>` (only when it has commits). Returns the undo command.
pub async fn publish_branch(ws: &Workspace) -> Result<Option<String>, String> {
    let (Some(repo), Some(branch)) = (&ws.repo, &ws.branch) else {
        return Ok(None);
    };
    if branch == "main" || branch == "master" || !branch.starts_with("lucina/") {
        return Err("refusing to publish a non-lucina branch".into());
    }
    let base = git(&["rev-parse", "HEAD"], repo).await?;
    let head = git(&["rev-parse", "HEAD"], &ws.workdir).await?;
    if base == head {
        return Ok(None);
    }
    let refspec = format!("{branch}:{branch}");
    let src = ws.workdir.to_string_lossy().into_owned();
    git(&["fetch", "--quiet", &src, &refspec], repo).await?;
    Ok(Some(format!(
        "git -C {} branch -D {branch} && rm -rf {}",
        repo.display(),
        ws.dir.display()
    )))
}

/// Remove what a job left: its sandbox (only under the root) and its branch.
pub async fn undo(
    cfg: &DelegateConfig,
    sandbox: Option<&str>,
    repo: Option<&str>,
    branch: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut done = Vec::new();
    if let (Some(repo), Some(branch)) = (repo, branch) {
        if branch.starts_with("lucina/") {
            match git(&["branch", "-D", branch], Path::new(repo)).await {
                Ok(_) => done.push(format!("branch {branch} deleted")),
                Err(e) => done.push(format!("branch {branch}: {e}")),
            }
        }
    }
    if let Some(dir) = sandbox {
        let p = PathBuf::from(dir);
        let root = std::fs::canonicalize(&cfg.sandbox_root).unwrap_or(cfg.sandbox_root.clone());
        let canon = std::fs::canonicalize(&p).ok();
        match canon {
            Some(c) if c.starts_with(&root) && c != root => {
                std::fs::remove_dir_all(&c).map_err(|e| format!("sandbox: {e}"))?;
                done.push("sandbox removed".into());
            }
            Some(_) => return Err("not a sandbox".into()),
            None => done.push("sandbox already gone".into()),
        }
    }
    Ok(done)
}

/// What the sandboxed process may write besides its job directory.
#[derive(Debug, Clone, Default)]
pub struct Mounts {
    /// Writable (the agent's own state).
    pub rw: Vec<PathBuf>,
    /// Read-only on top of `rw` (instructions and settings the agent must not change).
    pub ro: Vec<PathBuf>,
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/nez"))
}

/// The system trees a **locked** pilot run is built from (finding 1): the program and
/// library directories a build or a test needs to start. On this host's merged-`/usr`
/// layout every executable, library and shared data lives under `/usr`, so that is the
/// only host tree bound — the run never gets the host's `/`, its `/home`, `/root`,
/// `/mnt`, `/media`, `/opt`, `/srv`, `/sys` or `/run`. Named in ONE place.
pub const PILOT_SYSTEM_RO: &[&str] = &["/usr"];

/// The classic top-level directories a locked run needs by name, with the merged-`/usr` target each
/// one has on this kind of host (relative target, absolute link), so a hard-coded `/bin/sh` or
/// `/lib` path still resolves. What the fence *does* with a name depends on what the host has there
/// — see [`HostClassicDir`] and [`pilot_classic_dir_args`]: the symlink is recreated where the host
/// has a symlink, the directory is bound read-only where the host has a real directory, and neither
/// where the host has nothing. The names are pinned; the treatment follows the host.
pub const PILOT_SYSTEM_SYMLINKS: &[(&str, &str)] = &[
    ("usr/lib", "/lib"),
    ("usr/lib64", "/lib64"),
    ("usr/bin", "/bin"),
    ("usr/sbin", "/sbin"),
];

/// The system configuration a **locked** run is handed (finding 1): a small, closed
/// allowlist of public system files, each bound read-only **only if it exists**, and
/// **only these** — the run's `/etc` is otherwise empty, so the owner's own files in
/// `/etc` (a gitconfig, a cargo credential, a netrc, whatever he dropped there) are not
/// visible. No name resolution: there is no network, so no resolver file is required and
/// none that could point at a host socket is bound.
pub const PILOT_ETC_RO: &[&str] = &[
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/alternatives",
    "/etc/ssl/certs",
    "/etc/os-release",
    "/etc/passwd",
    "/etc/group",
    "/etc/mime.types",
    "/etc/localtime",
];

/// The device nodes a build or a test program needs to *open*, named under `/dev`. The
/// locked run's `/dev` is remounted read-only (finding N1: a directory of nodes is not a place
/// to leave files), so each of these is handed back as its own bind — a bind of a node is a
/// mount of the node, so `>/dev/null` still works while `dd of=/dev/blob` cannot create
/// anything. The set is what `--dev` creates plus the one a terminal may want; the optional
/// ones are bound with `-try` so a host without them is not a failure.
pub const PILOT_DEV_NODES: &[&str] = &["null", "zero", "full", "random", "urandom", "tty"];

/// The device nodes handed back only if this host's device view has them.
///
/// `ptmx` is deliberately **not** one of them (finding 1, round 7). For `null`, `zero`, `full`,
/// `random` and `urandom` a re-bind is a no-op, because those are identified by their device
/// number; the multiplexer is not — the kernel routes an open of a ptmx inode (`c:136:0`) to the
/// `devpts` instance that inode belongs to. `--dev /dev` mounts a `newinstance` `devpts` at the
/// run's `/dev/pts` and gives it a `/dev/ptmx` wired to *that* instance, so binding the host's node
/// over it rewires the run to the **host's** default instance: every open then allocates a master
/// and a slave inode in the host's `/dev/pts`, owned by the delegate's uid, invisible inside the
/// run and bounded by no [`PilotCaps`] field (`TasksMax` counts tasks, `MemoryMax` pages, the write
/// supervisor walks the job directory), while the run's own `openpty()` fails with `ENOENT` when it
/// opens `/dev/pts/<N>` in the instance it can see. Both halves are the wrong answer: host state the
/// caps do not hold, and a run of `python3 -c "import pty"` or `script` dying for a reason that has
/// nothing to do with the repository (finding 8).
pub const PILOT_DEV_NODES_TRY: &[&str] = &["console"];

/// The bubblewrap arguments (before the program) for a normal (`Bwrap`) run.
/// Byte-for-byte what this function produced before the pilot run existed: the
/// network stays open and there are no resource caps, exactly as the API agents
/// need. A [`Isolation::Locked`] pilot run uses [`pilot_bwrap_args`] instead.
pub fn bwrap_args(workdir: &Path, writable: &Path, mounts: &Mounts) -> Vec<String> {
    bwrap_args_trunk(workdir, writable, mounts)
}

/// The bubblewrap arguments for a pinned pilot run (finding 1): a filesystem **built
/// for the run**, not the host's with pieces hidden. In order it gets — the private
/// namespaces (`--unshare-{user,ipc,pid,uts,cgroup,net}`, `--cap-drop ALL`,
/// `--disable-userns`), the read-only system tree [`PILOT_SYSTEM_RO`] with the
/// classic directories [`PILOT_SYSTEM_SYMLINKS`] carried over as the host has them (see
/// [`HostClassicDir`]), a fresh
/// `/proc` and a fresh `/dev`, the closed configuration allowlist [`PILOT_ETC_RO`] (and nothing
/// else in `/etc`), one fresh **size-capped** empty `/tmp`, and its own job directory as
/// `HOME`. The run's root is then remounted read-only, so the writable set is **four places
/// and each is bounded** (findings 4 and N1): the job directory, measured against
/// [`PilotCaps::scratch_total_mib`] by the host-side supervisor; `/tmp` and `/dev/shm`, each
/// `--size`-capped at [`PilotCaps::tmpfs_mib`] and charged to the scope's memory; and the run's
/// own `/dev`, which is remounted **read-only** once the device nodes [`PILOT_DEV_NODES`] have been
/// handed back as their own binds — a bind whose target the run's `/dev` does not hold yet has to
/// create it, which a read-only tmpfs refuses — so a node is opened, never written to as storage, and
/// no file can be left there. Nothing else takes a write: `--remount-ro` is not recursive, which is
/// exactly
/// why it is the last mount and why the four above are the only ones it leaves writable.
/// There is **no `--ro-bind / /`**: the host's home,
/// mounts, `/sys`, `/run` and the rest of `/etc` are simply not present, so nothing of
/// the owner's is readable inside it by construction. **What is disclosed:** bwrap creates the
/// ancestor chain of a bind destination on the run's own root, empty and owned by nobody else, so
/// the *path* of the job directory is visible inside it — a job under `/home/owner/scratch/…` shows
/// the components `home`, `owner`, `scratch`, `lucina-delegate` and the job id, as empty directories
/// containing nothing but the run's own. No host content comes with them, and the owner's name is
/// already in the bound `/etc/passwd` (finding 1). The environment is cleared to a
/// fixed minimal set (finding 11); the `mounts` — an API agent's own state — are **never**
/// bound for a locked run.
pub fn pilot_bwrap_args(
    workdir: &Path,
    writable: &Path,
    _mounts: &Mounts,
    caps: &PilotCaps,
) -> Vec<String> {
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let mut a: Vec<String> = vec![
        "--die-with-parent".into(),
        "--new-session".into(),
        "--unshare-user".into(),
        "--disable-userns".into(),
        "--unshare-ipc".into(),
        "--unshare-pid".into(),
        "--unshare-uts".into(),
        "--unshare-cgroup".into(),
        // A pilot run of untrusted code has no network at all.
        "--unshare-net".into(),
        "--cap-drop".into(),
        "ALL".into(),
    ];
    // The read-only system tree (only what a program needs to run a build or test), then the
    // classic top-level directories **as the host has them** (finding N2): where `/bin` is one of
    // the merged-`/usr` symlinks it is recreated, so a hard-coded `/bin/sh` resolves into the tree
    // that is already bound, and where it is a real directory it is bound read-only, because
    // nothing else in the run reaches it. A name the host does not have is not created.
    for d in PILOT_SYSTEM_RO {
        if real(Path::new(d)).is_some_and(|p| p.is_dir()) {
            a.extend(["--ro-bind".into(), (*d).into(), (*d).into()]);
        }
    }
    for (target, link) in PILOT_SYSTEM_SYMLINKS {
        a.extend(pilot_classic_dir_args(
            target,
            link,
            &host_classic_dir(target, link),
        ));
    }
    // Fresh process and device views of the run's own.
    a.extend([
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
    ]);
    // `/dev/shm` is writable inside a fresh `/dev`; put it on its own sized tmpfs so
    // shared-memory and POSIX-segment writes hit the same cap as `/tmp` and cannot outrun
    // the disk meter (finding 5). This must follow `--dev`, which creates the mount point, and
    // precede the read-only remount below, which could not create one.
    a.extend([
        "--size".into(),
        caps.tmpfs_bytes().to_string(),
        "--tmpfs".into(),
        "/dev/shm".into(),
    ]);
    // Finding N1: `--dev` must be a read-write tmpfs while bwrap creates its nodes, and the
    // non-recursive `--remount-ro /` at the end does not reach it, so a stranger's `make test`
    // could leave a 9 GiB file in `/dev` that neither `scratch_total_mib` (which walks the job
    // directory) nor `tmpfs_mib` bounds. The run's `/dev` is therefore remounted **read-only**
    // — a directory of device nodes is not a place to leave files — and the nodes a program
    // opens for write are handed back one at a time as their own binds, which is what keeps
    // `>/dev/null` and `read /dev/urandom` working (`dd of=/dev/blob` now fails).
    //
    // The nodes come first and the remount **last** among the mounts under `/dev`: bwrap creates
    // a bind's target when it is not there yet, and it cannot do that inside a tmpfs it has just
    // remounted read-only. Measured on nezopt with bubblewrap 0.11.1, where `--dev` makes no
    // `/dev/console` for the `--dev-bind-try` to mount over:
    // `--dev /dev --remount-ro /dev --dev-bind /dev/console /dev/console` dies with
    // `Can't create file at /dev/console: Read-only file system`, while the same options with the
    // remount last exit 0 and hold the property — a new name in `/dev` is refused, `/dev/null` and
    // the sized `/dev/shm` keep working. An option order that fails here fails *every* locked run on
    // such a host, which is the wrong-reason breakage finding 8 is about.
    for n in PILOT_DEV_NODES {
        let p = format!("/dev/{n}");
        a.extend(["--dev-bind".into(), p.clone(), p]);
    }
    for n in PILOT_DEV_NODES_TRY {
        let p = format!("/dev/{n}");
        a.extend(["--dev-bind-try".into(), p.clone(), p]);
    }
    a.extend(["--remount-ro".into(), "/dev".into()]);
    // The closed configuration allowlist, each bound read-only only if present. No name
    // resolution: with no network no resolver file is needed and none is bound.
    for f in PILOT_ETC_RO {
        if real(Path::new(f)).is_some() {
            a.extend(["--ro-bind".into(), (*f).into(), (*f).into()]);
        }
    }
    // One fresh, size-capped, empty temporary area: nothing of the host is under it, and
    // a run cannot fill it past `tmpfs_mib` (finding 5).
    a.extend(["--size".into(), caps.tmpfs_bytes().to_string()]);
    a.extend(["--tmpfs".into(), "/tmp".into()]);
    // The job directory: `HOME` and the only writable place that the byte cap *measures*.
    let w = real(writable).unwrap_or_else(|| writable.to_path_buf());
    a.extend(["--bind".into(), s(&w), s(&w)]);
    // The root of the run's own filesystem is then remounted **read-only**, so the directories
    // bwrap made for its mount points, and anything the run would create at the top of the
    // tree, take no writes (finding 4). It comes last, and `--remount-ro` is not recursive, so
    // the job bind, the two sized tmpfses and the read-only `/dev`'s node binds are the whole
    // writable set — every one of them bounded (finding N1).
    a.extend(["--remount-ro".into(), "/".into()]);
    // An *empty* environment plus a fixed minimal set (finding 11): `--clearenv` drops
    // everything the delegate/server process carries, and only PATH/LANG and a sandboxed
    // `HOME` (the job dir, so `~` cannot name the real home) are set.
    a.push("--clearenv".into());
    for (k, v) in [
        ("PATH", GIT_PINNED_PATH.to_string()),
        ("LANG", "C.UTF-8".to_string()),
        ("HOME", s(&w)),
    ] {
        a.extend(["--setenv".into(), k.into(), v]);
    }
    a.extend([
        "--setenv".into(),
        "LUCINA_DELEGATION_DEPTH".into(),
        "1".into(),
        "--chdir".into(),
        s(&real(workdir).unwrap_or_else(|| workdir.to_path_buf())),
    ]);
    a
}

/// The bubblewrap arguments for a normal (`Bwrap`) run: byte-for-byte what this module
/// produced before the pinned pilot existed — the network stays open, there are no
/// resource caps, and an API agent's own state (`mounts`) is bound. A [`Isolation::Locked`]
/// run never comes through here; it is built by [`pilot_bwrap_args`].
fn bwrap_args_trunk(workdir: &Path, writable: &Path, mounts: &Mounts) -> Vec<String> {
    let h = home();
    let s = |p: &Path| p.to_string_lossy().into_owned();
    // Mount targets must not go through a symlink: use the real paths.
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let mut a: Vec<String> = vec![
        "--die-with-parent".into(),
        "--new-session".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
    ];
    a.extend([
        "--ro-bind".into(),
        "/".into(),
        "/".into(),
        "--dev".into(),
        "/dev".into(),
        "--proc".into(),
        "/proc".into(),
    ]);
    for dest in ["/tmp", "/run/user"] {
        a.extend(["--tmpfs".into(), dest.into()]);
    }
    // The real socket path (`/var/run` is usually a symlink to `/run`, and
    // bwrap cannot mount over a path that goes through a symlink).
    let mut sockets: Vec<PathBuf> = ["/run/docker.sock", "/var/run/docker.sock"]
        .iter()
        .filter_map(|s| std::fs::canonicalize(s).ok())
        .collect();
    sockets.sort();
    sockets.dedup();
    for sock in sockets {
        a.extend(["--ro-bind".into(), "/dev/null".into(), s(&sock)]);
    }
    for hidden in [
        "Projects",
        "scratch",
        ".ssh",
        ".config",
        "secrets",
        ".local/share/keyrings",
        ".infisical",
        ".docker",
        ".kube",
        ".gnupg",
        ".password-store",
        ".aws",
        "mnt",
    ] {
        if let Some(p) = real(&h.join(hidden)).filter(|p| p.is_dir()) {
            a.extend(["--tmpfs".into(), s(&p)]);
        }
    }
    for f in [".git-credentials", ".netrc", ".npmrc", ".pypirc"] {
        if let Some(p) = real(&h.join(f)).filter(|p| p.is_file()) {
            a.extend(["--ro-bind".into(), "/dev/null".into(), s(&p)]);
        }
    }
    let w = real(writable).unwrap_or_else(|| writable.to_path_buf());
    a.extend(["--bind".into(), s(&w), s(&w)]);
    for p in mounts.rw.iter().filter_map(|p| real(p)) {
        a.extend(["--bind".into(), s(&p), s(&p)]);
    }
    for p in mounts.ro.iter().filter_map(|p| real(p)) {
        a.extend(["--ro-bind".into(), s(&p), s(&p)]);
    }
    a.extend([
        "--setenv".into(),
        "LUCINA_DELEGATION_DEPTH".into(),
        "1".into(),
        "--chdir".into(),
        s(&real(workdir).unwrap_or_else(|| workdir.to_path_buf())),
    ]);
    a
}

/// The `prlimit` command prefix that applies the one **per-process** cap a pilot
/// run keeps: the largest single file (`RLIMIT_FSIZE`; util-linux spells the option
/// `--fsize` and sets soft and hard together — `--filesize` is not an option and
/// would fail the run at spawn). bwrap has no rlimit flags, so the limit is set
/// inside the new namespace (`prlimit` sets it then execs the program). The memory,
/// process-count and CPU bounds are **not**
/// here — they are cgroup limits enforced on the run as a group by the transient
/// systemd scope in [`pilot_scope_args`], because an rlimit is per-process and a
/// fork bomb escapes it (findings 5/6). `prlimit` is the absolute path [`PilotTools::resolve`]
/// found, which is a path the run can reach from inside the fence: a bare name here would be
/// searched on the fence's `PATH` and found, or not, by whatever the host has in `/bin` (finding
/// N2). The prefix ends in `--`, so the caller appends the program and its args.
pub fn pilot_rlimit_args(prlimit: &Path, caps: &PilotCaps) -> Vec<String> {
    vec![
        prlimit.to_string_lossy().into_owned(),
        format!("--fsize={}", caps.fsize_bytes()),
        "--".into(),
    ]
}

/// The command prefix that puts a pilot run inside its own **transient scope of the
/// user manager**, so the memory maximum, task maximum and CPU quota of `caps` are
/// enforced on the whole process tree rather than per process (`MemoryMax`, `TasksMax`,
/// `CPUQuota`). This is a group cgroup limit: an agent that forks many processes still
/// shares one memory/PID budget (findings 5/6), and tmpfs the run fills (`/tmp`,
/// `/dev/shm`) is charged to the same memory budget (finding 5). `unit` names the scope
/// so it can be stopped through the user manager, and `run_time` becomes the scope's own
/// `RuntimeMaxSec` so the run cannot outlive its job even if the delegate dies before it
/// can stop the scope (finding 3). The prefix ends in `--`, so the caller appends the
/// sandbox command, and its first element is `systemd_run`: the **absolute path** the delegate execs,
/// resolved once by [`PilotTools::resolve`]. The delegate clears the launcher's environment, so a bare
/// name would be looked up in no `PATH` at all (finding N2).
///
/// `--quiet` is not decoration: a launcher that introduces itself writes onto the run's error stream.
/// Measured on nezopt with systemd 259, `systemd-run --user --scope /usr/bin/true` exits 0 and prints
/// "Running as unit: run-p….scope; invocation ID: …", and the same command with `--quiet` prints
/// nothing. The locked run's start-up check takes an empty error stream as part of what a clean start
/// is, so without this option a fence that works is refused for the launcher's own sentence.
///
/// `TimeoutStopSec` is the difference between "stopped" and "gone". The clock above (or the delegate's
/// own stop of the unit) reaches the scope with `SIGTERM`; a descendant the run `setsid`ed away from its
/// group can ignore that signal, and the manager then waits its own default — 90 s — before `SIGKILL`,
/// while the delegate has already returned its verdict and deleted the job directory. So the scope
/// carries a short stop bound of its own and the resource tail is [`SCOPE_STOP_TIMEOUT`], not a manager
/// default no configuration controls (round 5's finding 3).
pub fn pilot_scope_args(
    systemd_run: &Path,
    unit: &str,
    run_time: Duration,
    caps: &PilotCaps,
) -> Vec<String> {
    vec![
        systemd_run.to_string_lossy().into_owned(),
        "--user".into(),
        "--scope".into(),
        "--quiet".into(),
        format!("--unit={unit}"),
        "-p".into(),
        format!("MemoryMax={}", caps.mem_bytes()),
        "-p".into(),
        format!("TasksMax={}", caps.max_pids),
        "-p".into(),
        format!("CPUQuota={}", caps.cpu_quota()),
        "-p".into(),
        format!("RuntimeMaxSec={}", run_time.as_secs().max(1)),
        "-p".into(),
        format!("TimeoutStopSec={}", SCOPE_STOP_TIMEOUT.as_secs().max(1)),
        "--".into(),
    ]
}

/// Whether a transient scope of the user manager can be created here: the private
/// socket of the user `systemd` must be reachable (`$XDG_RUNTIME_DIR/systemd/private`).
/// A locked run never starts uncapped, so the caller refuses it when this is false
/// (finding 5), and the tests that need a user manager skip the way the bubblewrap
/// tests skip when bwrap is absent.
pub fn pilot_scope_available() -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| PathBuf::from(d).join("systemd/private"))
        .is_some_and(|p| {
            std::fs::metadata(&p)
                .map(|m| m.file_type().is_socket())
                .unwrap_or(false)
        })
}

/// Total **disk usage** in bytes of everything under `dir` (following the tree, not
/// symlinks), counted in allocated **blocks** not apparent length (finding 5: a sparse
/// file of length 1 TB occupies a handful of blocks) **including the directories
/// themselves**, so a tree of a million empty ones is charged too (finding 3). Used by the
/// write-cap supervisor.
/// The walk has **no budget of its own**: no ceiling on the entries it visits and none on the time
/// it spends, and its cost grows with the tree that is being measured. A caller that compares what
/// this returns against a cap therefore enforces that cap, and sees the child's exit and its own
/// deadline, only when the walk comes back (round 5's finding 4); the bounds a run cannot pass at any
/// instant are the cgroup, the tmpfs sizes and `RLIMIT_FSIZE`, not this one.
/// Returns `Err` only for a directory or entry that **refuses** to be measured — a run that
/// `chmod`s its own tree to hide its writes has not stayed within its bound. A name that is
/// simply gone by the time the walk reaches it is skipped: ordinary churn (`rm -rf build`,
/// `git checkout` swapping a file for a symlink) is not concealment, and the walk races the
/// run by one syscall (finding 3). `Err` for a missing `dir` itself, which is not churn:
/// the supervisor created that tree for the run.
#[allow(clippy::result_unit_err)] // the error is the flag "a tree refused to be measured"; it carries no message
pub fn dir_size_bytes(dir: &Path) -> Result<u64, ()> {
    use std::os::unix::fs::MetadataExt;
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    let mut walked_any = false;
    while let Some(d) = stack.pop() {
        let rd = match std::fs::read_dir(&d) {
            Ok(rd) => rd,
            // A subdirectory the run unlinked between the parent's listing and this read.
            Err(e) if walked_any && e.kind() == std::io::ErrorKind::NotFound => continue,
            // Cannot read the root, or a permission or I/O error anywhere: the run may be
            // hiding an over-cap tree.
            Err(_) => return Err(()),
        };
        walked_any = true;
        for e in rd {
            let Ok(e) = e else {
                // The same race seen from the iterator: a name that cannot be handed over
                // because it no longer exists is nothing to count.
                continue;
            };
            let p = e.path();
            let md = match std::fs::symlink_metadata(&p) {
                Ok(md) => md,
                // Listed a moment ago, gone now: the run deleted it, which is what a build
                // does. Only a refusal to be measured is a violation (finding 3).
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Err(()),
            };
            // Every inode of the tree costs blocks, a directory's own inode included.
            total += md.blocks().saturating_mul(512);
            if md.is_dir() {
                stack.push(p);
            }
        }
    }
    Ok(total)
}

/// A job directory that sits on a path the locked fence **mounts over**: its own sized
/// tmpfs at `/tmp`, and the run's fresh device view at `/dev` (which carries the sized
/// tmpfs at `/dev/shm`). Bound at the same path inside, such a directory would be covered
/// by the tmpfs (or cover it), so the run's writes would land on a tree the disk meter
/// never walks and the `--size` cap never bounds (finding 4). Compared component-wise, so
/// `/tmpx` is fine.
///
/// `/run` is deliberately **not** here: a locked run has no `/run` at all —
/// [`pilot_bwrap_args`] binds no runtime directory and mounts no tmpfs there, unlike the
/// `Bwrap` kind, which tmpfses `/run/user` — so a job directory under the owner's runtime
/// tree is bound at its own path, walked and capped like any other, and refusing it here
/// would blame a mount the builder never makes (finding N6).
fn fence_occupied_dir(p: &Path) -> Option<&'static str> {
    ["/tmp", "/dev"]
        .into_iter()
        .find(|special| p.starts_with(special))
}

/// How much longer the scope's own wall clock runs than the caller's deadline (finding 2).
/// `wait_run` stops the run itself at the caller's deadline; the scope clock is the backstop for
/// a delegate that never gets there, so it must not win the race against the caller's timer — a
/// run ended by systemd one second early would be a teardown the caller cannot tell from the
/// stranger's failure. Seconds, because `RuntimeMaxSec` is a whole-second property.
pub const SCOPE_TIME_MARGIN: Duration = Duration::from_secs(30);

/// The `RuntimeMaxSec` a locked run's scope gets for a caller deadline of `deadline`.
pub fn scope_run_time(deadline: Duration) -> Duration {
    deadline.saturating_add(SCOPE_TIME_MARGIN)
}

/// How long a locked run's scope may take to die once its clock (or the delegate) has stopped it
/// (`TimeoutStopSec`, 90 s in the manager by default). A run that hid a `setsid` descendant from the
/// stop signal would otherwise keep its memory and its pinned core for a minute and a half after the
/// delegate reported it stopped, deleted its directory and returned — long enough for a second pilot
/// of the same job to start alongside it. Ten seconds is the same order as [`SCOPE_TIME_MARGIN`] and
/// always inside the shortest clock a real run gets (`scope_run_time` is never below that margin), so
/// the bound can only ever shorten a stop, never pre-empt the clock that triggers it.
pub const SCOPE_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether `name` is an executable file in some directory of `path` (a `PATH`-shaped string), and
/// **which** file that is: the first directory that holds it, in order. Checked as a file with an
/// execute bit, not by running something: the answer must not depend on the tool working, only on
/// it being there to build the fence from (finding 8). A relative entry in `path` is not an answer,
/// because the argv has to carry the absolute path the exec uses (finding N2).
fn first_in_path(name: &str, path: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path).find_map(|d| {
        if !d.is_absolute() {
            return None;
        }
        let p = d.join(name);
        std::fs::metadata(&p)
            .ok()
            .filter(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .map(|_| p)
    })
}

/// Whether `name` is an executable file somewhere in `path`. See [`first_in_path`]. The product asks
/// for the file itself, so this is the tests' shorthand for "the check would find it".
#[cfg(test)]
fn resolves_in_path(name: &str, path: &str) -> bool {
    first_in_path(name, path).is_some()
}

/// Does any directory of the read-only system tree [`PILOT_SYSTEM_RO`] exist? If none does, the
/// fence has no program tree at all: `pilot_bwrap_args` binds nothing and the run's shebang
/// cannot be exec'd, which is a 127 that reads as a verdict on somebody else's repository
/// (finding 8).
fn system_tree_present(dirs: &[&str]) -> bool {
    dirs.iter()
        .any(|d| std::fs::metadata(d).is_ok_and(|m| m.is_dir()))
}

/// What the host has where a merged-`/usr` layout keeps its classic directories, asked of one name
/// against the target [`PILOT_SYSTEM_SYMLINKS`] pins for it. The fence has to know, because the two
/// layouts differ: on the merged one `/bin` is a link to `usr/bin` and the run needs the **link** —
/// the tree behind it is already bound read-only — while on a host where `/bin` is a real directory
/// the run needs that **directory bound**, or the program the caller named as `/bin/sh` does not
/// exist inside it at all (finding N2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostClassicDir {
    /// A link to the pinned target: the run gets the same name, pointing into the tree it is given.
    Symlink,
    /// A real directory of its own, which has to be bound for the run to see it.
    Dir,
    /// Nothing the fence can hand over: no name there, or a link out of the system tree the run is
    /// built from, which the run could follow to nothing.
    Absent,
}

/// How the host's `/bin` (or `/lib`, `/lib64`, `/sbin`) looks, given the merged-`/usr` target that
/// name is expected to have. `symlink_metadata`, so a link is seen as a link and not as whatever it
/// points at, and the link text compared with `target`: `/bin -> usr/bin` is the name this fence
/// holds, `/bin -> /opt/bin` is a path into a tree the run never gets, which is `Absent` rather than
/// a link the run can follow (finding N2).
pub fn host_classic_dir(target: &str, link: &str) -> HostClassicDir {
    let p = Path::new(link);
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() => match std::fs::read_link(p) {
            Ok(t) if t == Path::new(target) => HostClassicDir::Symlink,
            _ => HostClassicDir::Absent,
        },
        Ok(m) if m.is_dir() => HostClassicDir::Dir,
        _ => HostClassicDir::Absent,
    }
}

/// The arguments that give the run one classic directory of the host, given what the host has there
/// (see [`HostClassicDir`]). Public so the three answers are written out as literals in
/// `tests/pilot_argv.rs`: the merged-`/usr` link `target` is recreated when the host's name is that
/// link, the host's real directory is bound read-only when it has one, and a name the host does not
/// have is not created.
pub fn pilot_classic_dir_args(target: &str, link: &str, host: &HostClassicDir) -> Vec<String> {
    match host {
        HostClassicDir::Symlink => vec!["--symlink".into(), target.into(), link.into()],
        HostClassicDir::Dir => vec!["--ro-bind".into(), link.into(), link.into()],
        HostClassicDir::Absent => Vec::new(),
    }
}

/// Is `p` a path the **run** can exec, not merely the delegate? The fence binds no `/`: only the
/// trees of [`PILOT_SYSTEM_RO`] and the classic directories [`pilot_bwrap_args`] carries over are
/// in it. A helper found on the host but outside those is a tool the run cannot reach, which is the
/// same failure the check exists to prevent (finding N2).
fn pilot_run_reaches(p: &Path) -> bool {
    PILOT_SYSTEM_RO.iter().any(|d| p.starts_with(d))
        || PILOT_SYSTEM_SYMLINKS.iter().any(|(target, link)| {
            p.starts_with(link) && host_classic_dir(target, link) != HostClassicDir::Absent
        })
}

/// The helpers a locked run execs, each by the **absolute path the exec really uses**: resolved once,
/// here, and put in the argv as it was found. The delegate starts the scope with an emptied
/// environment, so nothing in the chain has the agent's `PATH` to fall back on, and a bare name in
/// the argv would be looked up on a search path that this exec never consults (finding N2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PilotTools {
    /// The launcher, run by the delegate.
    pub systemd_run: PathBuf,
    /// The fence builder, run by the launcher inside the scope.
    pub bwrap: PathBuf,
    /// The per-file cap, run **inside** the fence, so it must also be reachable from within it.
    pub prlimit: PathBuf,
    /// The tool that ends a run from **outside** it (`systemctl --user stop <unit>`), which is the
    /// only way to reach a process that `setsid`s out of its group (finding 3), so it is resolved by
    /// the same rule as the rest (finding N2).
    pub systemctl: PathBuf,
}

impl PilotTools {
    /// Resolve the helpers. `launcher_path` is the `PATH` **the delegate's own exec searches** for
    /// the tools that run outside the fence — it is the environment `Command::new` consults for a
    /// bare name — and `fence_path` is the `PATH` the fence sets, which is the only search path the
    /// tool inside it has. Each found file is put in the argv as an absolute path, so nothing is
    /// resolved twice and the check cannot approve a place the exec would not look (finding N2).
    /// `Err` names the pieces an operator can check, in the order a run needs them (finding 8).
    pub fn resolve(launcher_path: &str, fence_path: &str) -> Result<Self, Vec<&'static str>> {
        let systemd_run = first_in_path("systemd-run", launcher_path);
        let bwrap = first_in_path("bwrap", launcher_path);
        let systemctl = first_in_path("systemctl", launcher_path);
        let prlimit = first_in_path("prlimit", fence_path).filter(|p| pilot_run_reaches(p));
        let mut missing = Vec::new();
        for (name, got) in [
            ("systemd-run", &systemd_run),
            ("bwrap", &bwrap),
            ("prlimit", &prlimit),
            ("systemctl", &systemctl),
        ] {
            if got.is_none() {
                missing.push(name);
            }
        }
        match (systemd_run, bwrap, prlimit, systemctl) {
            (Some(systemd_run), Some(bwrap), Some(prlimit), Some(systemctl)) => Ok(Self {
                systemd_run,
                bwrap,
                prlimit,
                systemctl,
            }),
            _ => Err(missing),
        }
    }

    /// The tools, or **every** piece a locked run needs from this host: the four helpers and a
    /// program tree to bind. `Ok` means the argument list can be built from paths the exec chain
    /// itself holds (findings 8, N2).
    pub fn check(launcher_path: &str, fence_path: &str) -> Result<Self, Vec<&'static str>> {
        let tools = Self::resolve(launcher_path, fence_path);
        if system_tree_present(PILOT_SYSTEM_RO) {
            tools
        } else {
            Err(match tools {
                Ok(_) => vec![PILOT_SYSTEM_RO[0]],
                Err(mut m) => {
                    m.push(PILOT_SYSTEM_RO[0]);
                    m
                }
            })
        }
    }
}

/// The pieces the locked argv assumes this host has, in the order a run needs them, as the names
/// an operator can check: the launcher (`systemd-run`), the fence (`bwrap`), the tool that sets
/// the per-file cap **inside** the fence (`prlimit`, reachable from within it, not merely from the
/// delegate), the tool that ends a runaway scope from outside it (`systemctl`), and a program tree
/// to bind. Empty means the argv a pilot runs can actually be built here (finding 8). The product
/// reports the same list from [`PilotTools::check`] in the refusal it gives the caller.
#[cfg(test)]
fn pilot_fence_pieces(host_path: &str, fence_path: &str) -> Vec<&'static str> {
    PilotTools::check(host_path, fence_path)
        .err()
        .unwrap_or_default()
}

/// The whole command line a locked pilot run executes, in order:
///
/// `<systemd-run> --user --scope --quiet --unit=<unit> [-p MemoryMax=… -p TasksMax=… -p CPUQuota=… -p RuntimeMaxSec=…] --`
/// `<bwrap> <pilot fence> -- <prlimit> --fsize=… -- <program> <args…>`
///
/// The three helpers come from `tools` and are **absolute paths**, because the exec chain that runs
/// them has no search path of the agent's to consult: the delegate clears the launcher's environment,
/// the launcher passes that cleared environment to the fence, and the fence's own `PATH` is the fixed
/// one [`pilot_bwrap_args`] sets (finding N2).
///
/// The group caps are the scope's, the network and the filesystem fence are bwrap's,
/// the per-file cap is the rlimit, and the run's lifetime is the scope's own
/// `RuntimeMaxSec` (finding 3): even if the delegate dies before it can stop the run,
/// the user manager retires the scope at the deadline, so a stranger's process cannot
/// outlive its job. The clock is [`scope_run_time`] — the caller's deadline plus a margin, so
/// the caller normally ends its own run (finding 2). `unit` names the transient scope so it can
/// be stopped through the user manager (finding 3) and so two concurrent pilots never share one.
/// This is one function so the argv a pilot really runs is inspectable (and testable) without
/// starting a process.
#[allow(clippy::too_many_arguments)]
pub fn pilot_command(
    program: &Path,
    args: &[String],
    workdir: &Path,
    writable: &Path,
    mounts: &Mounts,
    unit: &str,
    deadline: Duration,
    caps: &PilotCaps,
    tools: &PilotTools,
) -> Vec<String> {
    // The scope outlives the caller's own timer by [`SCOPE_TIME_MARGIN`], so the caller ends a
    // run it is watching and the scope only ends one it cannot reach (finding 2).
    let mut a = pilot_scope_args(&tools.systemd_run, unit, scope_run_time(deadline), caps);
    a.push(tools.bwrap.to_string_lossy().into_owned());
    a.extend(pilot_bwrap_args(workdir, writable, mounts, caps));
    a.push("--".into());
    a.extend(pilot_rlimit_args(&tools.prlimit, caps));
    a.push(program.to_string_lossy().into_owned());
    a.extend(args.iter().cloned());
    a
}

/// The program the host-acceptance probe starts: a shell, by an absolute path the fence reaches,
/// for the one trivial command. It is found by the same rule the run's own program is held to
/// below — an absolute path inside a tree the fence mounts — so the probe asks whether *this*
/// argument list runs here, not whether some other program would (finding N3).
pub const PILOT_PROBE_PROGRAM: &str = "/bin/sh";

/// The command the probe runs in it: exit successfully, write nothing, read nothing.
pub const PILOT_PROBE_ARGS: &str = "exit 0";

/// How long the host-acceptance probe may take before it is answered as a failure. The scope's own
/// clock is what ends the process; this is the backstop for the delegate that asked. It bounds one
/// **asking**, not one process: [`pilot_fence_answer_once`] keeps no refusal, so a host that refused
/// is asked again by the next locked run and each of those askers waits on this — the old wording,
/// one static holding every locked run of its life, described a memo that no longer keeps one. That
/// wait is on the thread that asked, which review 6's finding 1 counts against the async path; the
/// lead left that for the change that adds the first production caller of [`run_with_caps`].
pub const PILOT_PROBE_LIMIT: Duration = Duration::from_secs(45);

/// Why this host does **not** accept the locked fence, in the tool's own words, or `None` when it
/// does. The answer is not inferred from files being present: the real argument list
/// ([`pilot_command`], with the same helpers, the same caps and the same job directory the run will
/// use) is started once with [`PILOT_PROBE_PROGRAM`] in it, so a bubblewrap that rejects an option,
/// a user manager that refuses a scope property, and a fence whose `PATH` does not hold the tool
/// argv names all answer here rather than as a failed run whose empty stdout the caller files as
/// a verdict on the repository (finding N3).
///
/// The launcher is started with the environment the run's launcher gets, because a probe that
/// cleared `XDG_RUNTIME_DIR` would answer "no" on a host where the fence works (finding 11).
fn pilot_fence_refusal(argv: &[String], tools: &PilotTools, unit: &str) -> Option<String> {
    let why = |e: String| {
        stop_scope(&tools.systemctl, unit);
        Some(e)
    };
    let mut c = std::process::Command::new(&argv[0]);
    c.args(&argv[1..]).env_clear();
    for k in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
    let child = match c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return why(format!("{}: {e}", argv[0])),
    };
    // Bounded by the scope's own clock (`RuntimeMaxSec` of the probe is [`SCOPE_TIME_MARGIN`]), so
    // the process cannot outlive the question; this wait cannot, either, and a manager that never
    // answers is itself the answer (finding N3).
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let out = match rx.recv_timeout(PILOT_PROBE_LIMIT) {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return why(format!("waiting for the probe of the locked fence: {e}")),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            return why(format!(
                "the probe of the locked fence did not answer within {} s",
                PILOT_PROBE_LIMIT.as_secs()
            ))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            return why("the probe of the locked fence ended without an answer".to_owned())
        }
    };
    if out.status.success() {
        return None;
    }
    why(format!(
        "exited {}: {}",
        out.status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "on a signal".to_owned()),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// The memoised answer of [`pilot_fence_refusal`] for this process: it holds **only the answer that
/// the fence works**, so the question is asked of the host once for a host that accepts it (finding
/// N3) and again after a refusal (finding 2, round 7 — see [`pilot_fence_answer_once`]).
static PILOT_FENCE_ANSWER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Ask the host the question `memo` holds, and keep only a good answer in it.
///
/// A refusal is *not* memoised. Every way a start can fail — a spawn error, a non-zero exit, no
/// answer within [`PILOT_PROBE_LIMIT`], a thread that died — is an answer about this host's
/// configuration only when the cause is configuration, and several causes are momentary: the user
/// manager mid-reload (`Transaction is being processed`), a D-Bus timeout under load, `TasksMax` at
/// the user slice's limit because twenty builds are running, a scope start that lost a race. This
/// library is used inside the long-lived server, so a failure kept forever would refuse **every**
/// locked run of the process's life with the first bad moment's stale sentence, until the server is
/// restarted — the mirror of finding N3, for a fence that is present and buildable. What is
/// remembered, then, is one thing only: this host ran the real argv once. For how long: until the
/// process ends (a `static`). What is not remembered: any refusal, which costs the next locked run
/// one more bounded probe.
///
/// The consequence of dropping `OnceLock::get_or_init` is stated for the record: concurrent first
/// callers may each start a probe rather than queueing behind one, and each probe is bounded by
/// [`PILOT_PROBE_LIMIT`] and the scope's own clock.
fn pilot_fence_answer_once(
    memo: &std::sync::OnceLock<Option<String>>,
    argv: &[String],
    tools: &PilotTools,
    unit: &str,
) -> Option<String> {
    if let Some(kept) = memo.get() {
        // Only ever a `None` was stored, so this is the host that ran the fence.
        return kept.clone();
    }
    let answer = pilot_fence_refusal(argv, tools, unit);
    if answer.is_none() {
        let _ = memo.set(None);
    }
    answer
}

/// Ask this host whether it accepts the locked fence, by starting [`PILOT_PROBE_PROGRAM`] in the real
/// argument list (see [`pilot_fence_refusal`]). `Some(text)` is the reason a locked run must be refused
/// here, in the tool's own words; `None` is a host that ran it. A host that ran it is asked **once per
/// process**; a host that refused is asked again by the next run, because a refusal is as likely to be
/// a busy manager as a broken fence (see [`pilot_fence_answer_once`], finding 2 of review 5).
///
/// `job_dir` is the directory the run would get — already canonicalised and already cleared of the
/// paths the fence mounts over — so the probe builds the *same* binds and the same `--chdir`, and a
/// fence that starts for one job directory starts for the next. Its own scope unit, so stopping it
/// touches nothing else.
pub fn pilot_fence_accepts(job_dir: &Path, caps: &PilotCaps, tools: &PilotTools) -> Option<String> {
    // Asked with a program the run itself could exec, by the rule the run's program is held to: on a
    // host where even `/bin/sh` is not a path the fence holds, there is no fence, and that is the
    // answer rather than a spawn error from a helper the run cannot name.
    let program = Path::new(PILOT_PROBE_PROGRAM);
    if !pilot_run_reaches(program) {
        return Some(format!(
            "{PILOT_PROBE_PROGRAM}, the program the host is asked with, is not a path this fence holds"
        ));
    }
    // The probe writes nothing, so its working directory is the job directory itself; the clone's
    // subdirectory it will really run in is created by the pin, later. Only the first caller's argv is
    // ever started: building it is a few `stat`s, and the answer is the host's, not the directory's.
    let unit = pilot_unit_name();
    let argv = pilot_command(
        program,
        &[("-c".to_owned()), PILOT_PROBE_ARGS.to_owned()],
        job_dir,
        job_dir,
        &Mounts::default(),
        &unit,
        // The scope's own clock bounds the probe: zero deadline, so `RuntimeMaxSec` is the margin, and
        // a manager that never ran the property is itself the answer.
        Duration::ZERO,
        caps,
        tools,
    );
    pilot_fence_answer_once(&PILOT_FENCE_ANSWER, &argv, tools, &unit)
}

/// A finished process.
#[derive(Debug, Clone)]
pub struct Output {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

const MAX_OUTPUT: usize = 4 * 1024 * 1024;

async fn read_all<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>) -> String {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    if let Some(mut p) = pipe {
        let mut chunk = [0u8; 8192];
        loop {
            match p.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() < MAX_OUTPUT {
                        buf.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// The job's task was aborted mid-run: kill the agent and everything it started (its
/// process group), and — for a locked run — stop its transient scope through the user
/// manager, so a process that `setsid`s out of the group cannot keep running (finding 3).
struct RunKill {
    pid: Option<u32>,
    unit: Option<(String, PathBuf)>,
}

impl RunKill {
    fn group(pid: Option<u32>) -> Self {
        Self { pid, unit: None }
    }
    fn scope(pid: Option<u32>, unit: String, systemctl: PathBuf) -> Self {
        Self {
            pid,
            unit: Some((unit, systemctl)),
        }
    }
}

impl Drop for RunKill {
    fn drop(&mut self) {
        // Best-effort: a cancelled future must not leak the whole tree past its job.
        if let Some((unit, systemctl)) = self.unit.take() {
            stop_scope(&systemctl, &unit);
        }
        if let Some(pid) = self.pid.take() {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }
}

/// Ask the user manager to stop a pilot's transient scope, which kills **every** task in
/// its cgroup (a `setsid`/daemonised escape a bare group signal misses) and retires the
/// unit (finding 3). Best-effort and non-blocking; the scope's own `RuntimeMaxSec` is the
/// backstop if the manager cannot be reached.
fn stop_scope(systemctl: &Path, unit: &str) {
    let _ = std::process::Command::new(systemctl)
        .args(["--user", "stop", "--no-block", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Run `program args` (under bubblewrap unless isolation is off), feeding
/// `stdin`, with a hard timeout that kills the whole process group. Dropping
/// the future (a cancelled job) kills the group too.
///
/// An [`Isolation::Locked`] pilot run needs its caps, so it goes through
/// [`run_with_caps`]; this entry point passes none and refuses the locked kind.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    isolation: Isolation,
    program: &Path,
    args: &[String],
    workdir: &Path,
    writable: &Path,
    mounts: &Mounts,
    env: &[(String, String)],
    stdin: &str,
    timeout: Duration,
) -> Result<Output, String> {
    run_with_caps(
        isolation, program, args, workdir, writable, mounts, env, stdin, timeout, None,
    )
    .await
}

/// The same run with a pilot run's [`PilotCaps`] (findings 4, 5, 6).
///
/// `Bwrap` and `None` are exactly [`run`]: the arguments, mounts, environment and
/// network rule are what they were before a locked kind existed, and `caps` is
/// ignored for them.
///
/// `Locked` is the pinned pilot run of a stranger's code, and it is *only* ever
/// the locked kind when the caller supplies caps:
///
/// - `systemd-run --user --scope --quiet -p MemoryMax -p TasksMax -p CPUQuota -p RuntimeMaxSec
///   -p TimeoutStopSec` puts the whole tree in its own transient scope: memory, process count and CPU
///   are enforced on the run **as a group** (findings 5/6), and the scope holds its own wall clock and
///   its own bound on dying, so neither is left to the delegate's patience or to the manager's 90 s
///   default (round 5's finding 3). If the user manager is not reachable the run is refused: a locked
///   run never starts uncapped.
/// - inside it, `bwrap` with [`pilot_bwrap_args`] (network off, size-capped tmpfs,
///   no agent state directories, a cleared environment), and
/// - `prlimit --fsize` for the one per-process cap that stays an rlimit
///   (the largest single file).
/// - while it runs, the job directory is policed against
///   [`PilotCaps::scratch_total_mib`]: past that cap the run is stopped and its
///   job directory removed, and this returns `Err` (finding 4). This bound is
///   **measured after the fact**, not enforced: there is no filesystem quota under it, what a run
///   writes between two polls gets counted, and the walk that counts it has no budget of its own
///   (see [`dir_size_bytes`]), so the cap, the child's exit and this function's own deadline are all
///   observed only once a walk returns.
///
/// A locked run given extra mounts is refused: it binds none of the agents' own
/// state directories, so there is nothing legitimate to pass (finding 1).
#[allow(clippy::too_many_arguments)]
pub async fn run_with_caps(
    isolation: Isolation,
    program: &Path,
    args: &[String],
    workdir: &Path,
    writable: &Path,
    mounts: &Mounts,
    env: &[(String, String)],
    stdin: &str,
    timeout: Duration,
    caps: Option<&PilotCaps>,
) -> Result<Output, String> {
    // For a locked run only: the scope's unit name, and the job directory policed
    // against its total write bound. Both are computed inside the `Locked` arm below,
    // so no other isolation kind ever canonicalises a path or clears the environment
    // it did not before (finding 12).
    let mut unit: Option<String> = None;
    let mut systemctl: Option<PathBuf> = None;
    let mut police: Option<(PathBuf, u64)> = None;
    let mut cmd = match isolation {
        Isolation::Bwrap => {
            let mut c = tokio::process::Command::new("bwrap");
            c.args(bwrap_args(workdir, writable, mounts));
            c.arg("--").arg(program).args(args);
            c
        }
        Isolation::Locked => {
            // Refuse, rather than start, a locked run that is not fully fenced.
            let Some(caps) = caps else {
                return Err(
                    "a locked pilot run must be given its resource caps: it never starts uncapped"
                        .to_owned(),
                );
            };
            if !mounts.rw.is_empty() || !mounts.ro.is_empty() {
                return Err(
                    "a locked pilot run binds no agent state directories: refusing a run given \
                     extra mounts"
                        .to_owned(),
                );
            }
            // Finding 8: every piece the argument list assumes is here before anything starts, and
            // each one is the **absolute path its own exec holds** rather than a bare name resolved
            // on a search path the exec never consults (finding N2). A missing `prlimit` inside the
            // fence, a missing `bwrap`/`systemd-run` outside it, or a host with no `/usr` to bind all
            // end in a non-zero exit and an empty stdout, which the server files as a result about
            // the stranger's repository. This is a refusal about *this host*, and it says so.
            //
            // These two gates come **first** (finding N4): a lane with no user manager or no
            // bubblewrap has a broken fence, and that is the sentence an operator needs, whatever
            // the job directory is named. A `/tmp`-rooted `TMPDIR` — a container's default — must
            // not pre-empt it.
            let launcher_path = std::env::var("PATH").unwrap_or_default();
            let tools = match PilotTools::check(&launcher_path, GIT_PINNED_PATH) {
                Ok(t) => t,
                Err(missing) => {
                    return Err(format!(
                        "the locked pilot's fence cannot be built here: {} is missing or not \
                         executable. Refusing to start a run whose failure would read as a verdict \
                         on the repository",
                        missing.join(", ")
                    ));
                }
            };
            if !pilot_scope_available() {
                return Err(
                    "no user manager to run the locked pilot in (systemd --user is not \
                     reachable): refusing to start a locked run uncapped"
                        .to_owned(),
                );
            }
            // The job directory is the run's writable place, so it may not sit on a path the
            // fence mounts over (finding 4). Checked on the given path first, so the refusal
            // does not depend on the name resolving.
            if let Some(special) = fence_occupied_dir(writable) {
                return Err(format!(
                    "the locked run's job directory {} is under {special}, which the fence covers \
                     with a tmpfs of its own: refusing to start a run whose writable place the \
                     fence itself mounts over",
                    writable.display()
                ));
            }
            // The job directory is the run's only writable place and the bound the
            // supervisor measures against; it is resolved here, for this kind only.
            let job_dir = std::fs::canonicalize(writable)
                .map_err(|e| format!("the locked run's job directory: {e}"))?;
            if let Some(special) = fence_occupied_dir(&job_dir) {
                return Err(format!(
                    "the locked run's job directory {} resolves under {special}, which the fence \
                     covers with a tmpfs of its own: refusing to start a run whose writable place \
                     the fence itself mounts over",
                    job_dir.display()
                ));
            }
            // The program is exec'd **inside** the fence, where the only trees are the ones the argv
            // mounts: a relative name, or an absolute one outside them, is a 127 the caller would
            // read as the repository failing (finding N2). The probe below uses the same rule.
            if !program.is_absolute() || !pilot_run_reaches(program) {
                return Err(format!(
                    "the locked run's program {} is not a path its fence holds: a locked pilot is \
                     started by an absolute path under the system tree the run is given, because \
                     nothing outside it exists inside",
                    program.display()
                ));
            }
            police = Some((job_dir.clone(), caps.total_disk_bytes()));
            // A unique scope per run, so two concurrent pilots are stopped separately
            // and one run's lifetime cannot be shared with another's (finding 3).
            let u = pilot_unit_name();
            // Finding N3: the host is asked in the argument list itself, before the run whose verdict a
            // failure would explain. Files being present is not the question; this bubblewrap taking
            // these options and this manager taking this scope is. A host that ran it answers once per
            // process; a refusal is re-asked by the next run, so one busy manager does not stand as
            // this process's answer forever (review 5's finding 2).
            if let Some(why) = pilot_fence_accepts(&job_dir, caps, &tools) {
                return Err(format!(
                    "the locked pilot's fence does not run on this host: {why}. Refusing to start a \
                     run whose failure would read as a verdict on the repository"
                ));
            }
            systemctl = Some(tools.systemctl.clone());
            // The group caps and the run's own lifetime come from a transient scope of
            // the user manager; the per-file one from `prlimit` inside the sandbox.
            let argv = pilot_command(
                program, args, workdir, writable, mounts, &u, timeout, caps, &tools,
            );
            let mut c = tokio::process::Command::new(&argv[0]);
            c.args(&argv[1..]);
            // Empty the *launcher's* environment (finding 2, finding 11). The delegate
            // process must not hand the scope — and through it the run — anything it
            // carries: only the names `systemd-run --user` needs to reach the user
            // manager survive. A variable the fence should not show is dropped *at the
            // source*, not filtered by a test assertion that merely tolerates it.
            c.env_clear();
            for k in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
                if let Some(v) = std::env::var_os(k) {
                    c.env(k, v);
                }
            }
            unit = Some(u);
            c
        }
        Isolation::None => {
            let mut c = tokio::process::Command::new(program);
            c.args(args).current_dir(workdir);
            c.env("LUCINA_DELEGATION_DEPTH", "1");
            c
        }
    };
    // The caller's environment pairs go to an API run only. A locked run starts from an
    // empty environment plus the fixed minimal set bwrap sets (finding 11).
    if isolation != Isolation::Locked {
        for (k, v) in env {
            cmd.env(k, v);
        }
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            // A locked run that never started leaves no scratch behind (finding 3).
            if let Some((dir, _)) = &police {
                remove_job_dir(dir);
            }
            return Err(format!("{}: {e}", program.display()));
        }
    };
    let pid = child.id();
    let mut group = match (unit, systemctl) {
        (Some(u), Some(s)) => RunKill::scope(pid, u, s),
        _ => RunKill::group(pid),
    };
    if let Some(mut si) = child.stdin.take() {
        let input = stdin.to_owned();
        tokio::spawn(async move {
            let _ = si.write_all(input.as_bytes()).await;
            let _ = si.shutdown().await;
        });
    }
    let so = child.stdout.take();
    let se = child.stderr.take();
    let out_task = tokio::spawn(read_all(so));
    let err_task = tokio::spawn(read_all(se));
    let police_ref = police.as_ref().map(|(d, c)| (d.as_path(), *c));
    let outcome = wait_run(&mut child, &mut group, police_ref, timeout).await?;
    let stdout = out_task.await.unwrap_or_default();
    let stderr = err_task.await.unwrap_or_default();
    match outcome {
        Outcome::Exited(status) => Ok(Output {
            status,
            stdout,
            stderr,
            timed_out: false,
        }),
        Outcome::TimedOut => {
            // The scope is stopped by `RunKill`/`stop_run`; the job directory goes too
            // (finding 3). A failed removal is reported, not discarded.
            if let Some((dir, _)) = &police {
                remove_job_dir(dir);
            }
            Ok(Output {
                status: None,
                stdout,
                stderr,
                timed_out: true,
            })
        }
        Outcome::OverCap { dir, cap, tampered } => {
            let stopped = if tampered {
                "it made its job directory unreadable to hide its writes, which counts as \
                 passing the bound"
            } else {
                "it passed its total write bound"
            };
            // A failed removal of the tree is reported, never discarded (finding 3): a
            // run that `chmod 000`s its own directory is stopped but cannot be cleaned.
            let cleanup = match remove_job_dir(&dir) {
                true => format!("its job directory {} was removed", dir.display()),
                false => format!(
                    "its job directory {} could NOT be removed and must be cleaned up by hand",
                    dir.display()
                ),
            };
            Err(format!(
                "the pilot run {stopped} (cap {cap} bytes): it was stopped, and {cleanup}"
            ))
        }
    }
}

/// Names a locked pilot's transient scope uniquely: the process id and a per-process
/// counter, so two concurrent runs (or two runs of the same job) never collide on one
/// unit (finding 3).
fn pilot_unit_name() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static PILOT_SEQ: AtomicU64 = AtomicU64::new(0);
    let n = PILOT_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("lucina-pilot-{}-{n}.scope", std::process::id())
}

/// Removes a locked run's job directory (the tree that held its scratch and pinned
/// clone), reporting — not discarding — a failure so the operator knows a tree is left
/// behind (finding 3). Returns whether the directory is gone.
fn remove_job_dir(dir: &Path) -> bool {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            tracing::error!(dir = %dir.display(), "could not remove the pilot job directory: {e}");
            false
        }
    }
}

/// How a waited-for run ended.
#[derive(Debug)]
enum Outcome {
    Exited(Option<i32>),
    TimedOut,
    /// Past its total write bound (or its tree made unreadable to dodge the bound): the
    /// run was stopped; the job directory is removed by the caller, which reports a
    /// failed removal (findings 3, 5).
    OverCap {
        dir: PathBuf,
        cap: u64,
        tampered: bool,
    },
}

/// How often a pilot run's job directory is measured against its total write cap.
const WRITE_POLL: Duration = Duration::from_millis(250);

/// Whether a run that has just ended was ended by **its own scope's clock** rather than by its
/// own failure (finding 2): the user manager stops the unit at `RuntimeMaxSec` with SIGTERM
/// (signal 15, which arrives with no exit code, or as 143 from a shell reporting it) and then
/// SIGKILL (9 / 137), and the scope cannot fire before the caller's own deadline had passed.
/// Without that last condition a run that killed itself with SIGTERM immediately — a `make`
/// recipe, a test harness — would be recorded as a timeout, which is the same misattribution
/// this function exists to remove.
fn ended_by_scope_clock(
    status: &std::process::ExitStatus,
    elapsed: Duration,
    deadline: Duration,
) -> bool {
    use std::os::unix::process::ExitStatusExt;
    let stopped = matches!(status.signal(), Some(15) | Some(9))
        || matches!(status.code(), Some(143) | Some(137));
    stopped && elapsed >= deadline
}

/// Wait for a run. With `police` it also enforces the total write bound **while the run
/// goes on** (finding 5): every [`WRITE_POLL`] the job directory — the pinned clone plus
/// everything the run writes into it — is measured in allocated blocks, and past the cap
/// (or on any entry the walk cannot read, which is how a run hides an over-cap tree) the
/// run is stopped; the caller removes the directory and reports a failed removal.
///
/// Overshoot, stated plainly: this is a supervisor converging on a bound, not a
/// filesystem quota, so between two polls the run can write past the cap by up to one
/// poll interval of work — and one interval is a walk with no budget of its own (see
/// [`dir_size_bytes`]), so a tree of a few hundred thousand directories can hold a single
/// poll for seconds to minutes, during which the cap is not compared, the child's exit is
/// not observed and this run's timeout does not fire either. It converges: the directory is
/// removed and a failed removal is reported. The exact bounds that a run cannot turn off are
/// the `--size` tmpfses inside bwrap (its `/tmp`, capped by `tmpfs_mib`) and the cgroup
/// `MemoryMax` (which charges every tmpfs write, e.g. `/dev/shm`, against the memory bound),
/// plus the per-file `RLIMIT_FSIZE`; this one is the total on the writable job directory.
/// A run the memory controller stops is not reported here as a cap either: it dies of
/// `SIGKILL` inside its deadline, so this returns `Exited(None)` — the shape of the fenced
/// program's own crash — which is what `config.rs`'s `Locked` block says out loud.
async fn wait_run(
    child: &mut tokio::process::Child,
    group: &mut RunKill,
    police: Option<(&Path, u64)>,
    timeout: Duration,
) -> Result<Outcome, String> {
    let started = tokio::time::Instant::now();
    let Some((dir, cap)) = police else {
        return Ok(match tokio::time::timeout(timeout, child.wait()).await {
            Ok(Ok(s)) => {
                // Ended on its own: never signal a pid that may be reused.
                group.pid = None;
                group.unit = None;
                if ended_by_scope_clock(&s, started.elapsed(), timeout) {
                    Outcome::TimedOut
                } else {
                    Outcome::Exited(s.code())
                }
            }
            Ok(Err(e)) => return Err(format!("wait: {e}")),
            Err(_) => {
                stop_run(child, group).await;
                Outcome::TimedOut
            }
        });
    };
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            stop_run(child, group).await;
            return Ok(Outcome::TimedOut);
        }
        match tokio::time::timeout(left.min(WRITE_POLL), child.wait()).await {
            Ok(Ok(s)) => {
                group.pid = None;
                group.unit = None;
                if ended_by_scope_clock(&s, started.elapsed(), timeout) {
                    return Ok(Outcome::TimedOut);
                }
                return Ok(Outcome::Exited(s.code()));
            }
            Ok(Err(e)) => return Err(format!("wait: {e}")),
            // Not yet: measure the write bound off the runtime (a walk of a large tree
            // must not stall the reactor), then keep waiting.
            Err(_) => {
                let dir_owned = dir.to_path_buf();
                let measured = tokio::task::spawn_blocking(move || dir_size_bytes(&dir_owned))
                    .await
                    // A blocking task that died cannot be trusted to have read the tree.
                    .unwrap_or(Err(()));
                match measured {
                    // The tree (or part of it) cannot be read: a run hiding its writes has
                    // not stayed within its bound, so it is stopped the same as if it grew
                    // past the cap (finding 5).
                    Err(()) => {
                        tracing::warn!(dir = %dir.display(), cap, "pilot run made its job directory unreadable; stopping it");
                        stop_run(child, group).await;
                        return Ok(Outcome::OverCap {
                            dir: dir.to_path_buf(),
                            cap,
                            tampered: true,
                        });
                    }
                    Ok(n) if n > cap => {
                        tracing::warn!(dir = %dir.display(), cap, size = n, "pilot run passed its total write cap; stopping it");
                        stop_run(child, group).await;
                        return Ok(Outcome::OverCap {
                            dir: dir.to_path_buf(),
                            cap,
                            tampered: false,
                        });
                    }
                    Ok(_) => {}
                }
            }
        }
    }
}

/// Stop the run: for a locked run first through its scope on the user manager (which
/// kills every task in the cgroup, so a `setsid`/daemonised escape still dies), then the
/// process group, then the direct child (the fence itself). The scope's own
/// `RuntimeMaxSec` is the backstop if the manager is unreachable (finding 3).
async fn stop_run(child: &mut tokio::process::Child, group: &mut RunKill) {
    if let Some((unit, systemctl)) = group.unit.take() {
        // The absolute path the run's check resolved, for the same reason (finding N2): a bare
        // `systemctl` here is a lookup this exec may not answer.
        let _ = tokio::process::Command::new(&systemctl)
            .args(["--user", "stop", "--no-block", &unit])
            .kill_on_drop(true)
            .status()
            .await;
    }
    if let Some(pid) = group.pid.take() {
        let _ = tokio::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .kill_on_drop(true)
            .status()
            .await;
    }
    let _ = child.kill().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens the `file://` seam of [`prepare_pinned_local`] for this process (finding 11). The gate
    /// exists so a debug binary has no *standing* local-copy entry point; a test that clones locally
    /// asks for it, once, and nothing else in this binary reads the name.
    fn allow_local_pin() {
        use std::sync::Once;
        static OPENED: Once = Once::new();
        OPENED.call_once(|| std::env::set_var("LUCINA_ALLOW_LOCAL_PIN", "1"));
    }

    fn cfg(root: &Path, projects: &Path) -> DelegateConfig {
        DelegateConfig {
            sandbox_root: root.to_path_buf(),
            allowed_repo_roots: vec![projects.to_path_buf()],
            ..DelegateConfig::default()
        }
    }

    async fn sh(cmd: &str, cwd: &Path) {
        let ok = tokio::process::Command::new("sh")
            .args(["-c", cmd])
            .current_dir(cwd)
            .kill_on_drop(true)
            .status()
            .await
            .unwrap()
            .success();
        assert!(ok, "{cmd}");
    }

    #[tokio::test]
    async fn repo_jobs_work_on_a_clone_and_leave_a_lucina_branch() {
        let t = tempfile::tempdir().unwrap();
        let projects = t.path().join("Projects");
        let repo = projects.join("demo");
        std::fs::create_dir_all(&repo).unwrap();
        sh("git init -q -b main && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m init", &repo).await;
        let root = t.path().join("sandboxes");
        let c = cfg(&root, &projects);
        assert!(check_repo(&c, "relative/path").is_err());
        assert!(
            check_repo(&c, t.path().to_str().unwrap()).is_err(),
            "outside the roots"
        );
        assert!(
            check_repo(&c, projects.to_str().unwrap()).is_err(),
            "the root itself"
        );
        let canon = check_repo(&c, repo.to_str().unwrap()).unwrap();
        let ws = prepare(&c, "abcdef0123456789", Some(&canon)).await.unwrap();
        assert_eq!(ws.branch.as_deref(), Some("lucina/abcdef01"));
        assert!(ws.workdir.join(".git").exists());
        assert!(
            git(&["remote"], &ws.workdir).await.unwrap().is_empty(),
            "no origin"
        );
        // nothing committed: nothing published
        assert_eq!(publish_branch(&ws).await.unwrap(), None);
        sh("echo hi > a.txt && git add a.txt && git -c user.name=t -c user.email=t@t commit -q -m work", &ws.workdir).await;
        let undo_cmd = publish_branch(&ws).await.unwrap().unwrap();
        assert!(undo_cmd.contains("branch -D lucina/abcdef01"));
        let branches = git(&["branch", "--list"], &canon).await.unwrap();
        assert!(
            branches.contains("lucina/abcdef01") && branches.contains("* main"),
            "{branches}"
        );
        // main untouched
        assert_eq!(
            git(&["log", "--oneline", "main"], &canon)
                .await
                .unwrap()
                .lines()
                .count(),
            1
        );
        let done = undo(
            &c,
            Some(ws.dir.to_str().unwrap()),
            Some(canon.to_str().unwrap()),
            ws.branch.as_deref(),
        )
        .await
        .unwrap();
        assert_eq!(done.len(), 2, "{done:?}");
        assert!(!ws.dir.exists());
        assert!(!git(&["branch", "--list"], &canon)
            .await
            .unwrap()
            .contains("lucina/"));
        // undo refuses anything outside the sandbox root
        assert!(undo(&c, Some(repo.to_str().unwrap()), None, None)
            .await
            .is_err());
        assert!(repo.exists());
    }

    #[tokio::test]
    async fn runs_with_a_timeout() {
        let t = tempfile::tempdir().unwrap();
        let out = run(
            Isolation::None,
            Path::new("sh"),
            &[
                "-c".into(),
                "cat; echo depth=$LUCINA_DELEGATION_DEPTH".into(),
            ],
            t.path(),
            t.path(),
            &Mounts::default(),
            &[],
            "hello\n",
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert_eq!(out.stdout, "hello\ndepth=1\n");
        let out = run(
            Isolation::None,
            Path::new("sh"),
            &["-c".into(), "sleep 30".into()],
            t.path(),
            t.path(),
            &Mounts::default(),
            &[],
            "",
            Duration::from_millis(300),
        )
        .await
        .unwrap();
        assert!(out.timed_out);
    }

    #[tokio::test]
    async fn a_dropped_run_kills_the_whole_group() {
        // This test reaps a grandchild by a group `kill(1)`; a lane that forbids the `kill`
        // program cannot run it. Skip there, fail under `LUCINA_REQUIRE_FENCE=1` (finding 2).
        if !kill_group_available() {
            assert!(
                !fence_required(),
                "LUCINA_REQUIRE_FENCE=1 but a group kill cannot be performed here"
            );
            eprintln!("kill(1) unavailable (a lane forbids it): skipped");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let pid_file = t.path().join("pid");
        let args = [
            "-c".to_owned(),
            format!("sleep 30 & echo $! > {}; wait", pid_file.display()),
        ];
        let mounts = Mounts::default();
        let run = run(
            Isolation::None,
            Path::new("sh"),
            &args,
            t.path(),
            t.path(),
            &mounts,
            &[],
            "",
            Duration::from_secs(60),
        );
        // Dropped mid-run, as an aborted job's task is.
        assert!(tokio::time::timeout(Duration::from_millis(500), run)
            .await
            .is_err());
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let proc_dir = Path::new("/proc").join(pid.trim());
        for _ in 0..40 {
            let zombie_or_gone = std::fs::read_to_string(proc_dir.join("stat"))
                .map(|s| s.split_whitespace().nth(2) == Some("Z"))
                .unwrap_or(true);
            if zombie_or_gone {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the grandchild {} survived", pid.trim());
    }

    /// The real fence. Skipped where bubblewrap cannot build a namespace here, and failed
    /// there when `LUCINA_REQUIRE_FENCE=1` is set — a fence test must not pass by skipping
    /// (finding 2).
    #[tokio::test]
    async fn bwrap_runs_fenced_in() {
        if let Some(why) = bwrap_namespaces_ok() {
            assert!(
                !fence_required(),
                "LUCINA_REQUIRE_FENCE=1 but the bubblewrap fence cannot run: {why}"
            );
            eprintln!("bubblewrap fence unavailable ({why}): skipped");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let script = "ls \"$HOME/Projects\" 2>/dev/null | wc -l; ls \"$HOME/.ssh\" 2>/dev/null | wc -l; \
                      echo hi > out.txt; (touch \"$HOME/lucina-bwrap-probe\" 2>/dev/null && echo leaked) || echo ro; \
                      (systemctl --user status >/dev/null 2>&1 && echo bus) || echo nobus; echo depth=$LUCINA_DELEGATION_DEPTH";
        let out = run(
            Isolation::Bwrap,
            Path::new("/bin/sh"),
            &["-c".into(), script.into()],
            t.path(),
            t.path(),
            &Mounts::default(),
            &[],
            "",
            Duration::from_secs(20),
        )
        .await
        .unwrap();
        assert_eq!(out.status, Some(0), "{}", out.stderr);
        let lines: Vec<&str> = out.stdout.lines().collect();
        assert_eq!(
            lines,
            ["0", "0", "ro", "nobus", "depth=1"],
            "{}",
            out.stderr
        );
        assert_eq!(
            std::fs::read_to_string(t.path().join("out.txt")).unwrap(),
            "hi\n"
        );
        assert!(!home().join("lucina-bwrap-probe").exists());
    }

    #[test]
    fn bwrap_hides_the_rest_of_home() {
        let a = bwrap_args(Path::new("/w/x"), Path::new("/w"), &Mounts::default()).join(" ");
        assert!(a.contains("--ro-bind / /"));
        assert!(a.contains("--bind /w /w"));
        assert!(a.contains("--tmpfs /run/user"));
        assert!(a.contains("--chdir /w/x"));
        assert!(a.contains("LUCINA_DELEGATION_DEPTH 1"));
    }

    /// What [`bwrap_args`] produced on trunk (`2c4ba897`), transcribed here so the
    /// first-round rule is checked by full equality and not by eye: for the two
    /// kinds that existed before this change the arguments, the mounts and the
    /// environment are this, token for token, in this order.
    fn trunk_bwrap_args(workdir: &Path, writable: &Path, mounts: &Mounts) -> Vec<String> {
        let h = home();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let real = |p: &Path| std::fs::canonicalize(p).ok();
        let mut a: Vec<String> = [
            "--die-with-parent",
            "--new-session",
            "--unshare-pid",
            "--unshare-ipc",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/run/user",
        ]
        .iter()
        .map(|x| x.to_string())
        .collect();
        let mut sockets: Vec<PathBuf> = ["/run/docker.sock", "/var/run/docker.sock"]
            .iter()
            .filter_map(|s| std::fs::canonicalize(s).ok())
            .collect();
        sockets.sort();
        sockets.dedup();
        for sock in sockets {
            a.extend(["--ro-bind".into(), "/dev/null".into(), s(&sock)]);
        }
        for hidden in [
            "Projects",
            "scratch",
            ".ssh",
            ".config",
            "secrets",
            ".local/share/keyrings",
            ".infisical",
            ".docker",
            ".kube",
            ".gnupg",
            ".password-store",
            ".aws",
            "mnt",
        ] {
            if let Some(p) = real(&h.join(hidden)).filter(|p| p.is_dir()) {
                a.extend(["--tmpfs".into(), s(&p)]);
            }
        }
        for f in [".git-credentials", ".netrc", ".npmrc", ".pypirc"] {
            if let Some(p) = real(&h.join(f)).filter(|p| p.is_file()) {
                a.extend(["--ro-bind".into(), "/dev/null".into(), s(&p)]);
            }
        }
        let w = real(writable).unwrap_or_else(|| writable.to_path_buf());
        a.extend(["--bind".into(), s(&w), s(&w)]);
        for p in mounts.rw.iter().filter_map(|p| real(p)) {
            a.extend(["--bind".into(), s(&p), s(&p)]);
        }
        for p in mounts.ro.iter().filter_map(|p| real(p)) {
            a.extend(["--ro-bind".into(), s(&p), s(&p)]);
        }
        a.extend([
            "--setenv".into(),
            "LUCINA_DELEGATION_DEPTH".into(),
            "1".into(),
            "--chdir".into(),
            s(&real(workdir).unwrap_or_else(|| workdir.to_path_buf())),
        ]);
        a
    }

    /// The first-round rule: nothing about an existing isolation kind moved. The
    /// `Bwrap` argv is identical to trunk's for an empty and a full mount list (the
    /// network stays open, no `--size`, no `--clearenv`), and an `Isolation::None`
    /// run still gets the caller's environment pairs.
    #[test]
    fn bwrap_isolation_for_existing_kinds_is_unchanged() {
        let t = tempfile::tempdir().unwrap();
        let agent = t.path().join("claude-state");
        let conf = t.path().join("settings.json");
        std::fs::create_dir(&agent).unwrap();
        std::fs::write(&conf, "{}").unwrap();
        let cases = [
            Mounts::default(),
            Mounts {
                rw: vec![agent.clone()],
                ro: vec![conf.clone()],
            },
            Mounts {
                rw: vec![conf.clone()],
                ro: vec![agent.clone(), t.path().join("gone")],
            },
        ];
        for mounts in cases {
            for (workdir, writable) in [
                (Path::new("/w/x"), Path::new("/w")),
                (t.path(), agent.as_path()),
            ] {
                let now = bwrap_args(workdir, writable, &mounts);
                assert_eq!(
                    now,
                    trunk_bwrap_args(workdir, writable, &mounts),
                    "the ordinary bwrap run changed"
                );
                // And explicitly: no pilot token anywhere.
                let j = now.join(" ");
                assert!(!j.contains("--unshare-net"), "{j}");
                assert!(!j.contains("--size"), "{j}");
                assert!(!j.contains("--clearenv"), "{j}");
            }
        }
        let a = bwrap_args(Path::new("/w/x"), Path::new("/w"), &Mounts::default()).join(" ");
        assert!(a.starts_with("--die-with-parent --new-session --unshare-pid --unshare-ipc --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run/user"), "{a}");
        assert!(a.contains("--chdir /w/x") && a.contains("LUCINA_DELEGATION_DEPTH 1"));
    }

    /// The other half of the first-round rule, live: an unfenced run still runs the
    /// program with the caller's environment and the depth marker (this is what the
    /// API agents rely on), and still times out by killing its group.
    #[tokio::test]
    async fn an_unfenced_run_keeps_its_environment() {
        let t = tempfile::tempdir().unwrap();
        let out = run(
            Isolation::None,
            Path::new("sh"),
            &[
                "-c".into(),
                "echo $LUCINA_PROBE-$LUCINA_DELEGATION_DEPTH".into(),
            ],
            t.path(),
            t.path(),
            &Mounts::default(),
            &[("LUCINA_PROBE".to_owned(), "kept".to_owned())],
            "",
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert_eq!(out.stdout, "kept-1\n");
    }

    /// A locked run that is given an agent's own state directories is refused, and
    /// a locked run without its caps is refused: it never starts uncapped and never
    /// borrows another agent's home (findings 1, 6).
    #[tokio::test]
    async fn a_locked_run_is_refused_before_it_starts() {
        async fn call(dir: &Path, m: &Mounts, c: Option<&PilotCaps>) -> Result<Output, String> {
            run_with_caps(
                Isolation::Locked,
                Path::new("/bin/sh"),
                &[],
                dir,
                dir,
                m,
                &[],
                "",
                Duration::from_secs(5),
                c,
            )
            .await
        }
        let t = tempfile::tempdir().unwrap();
        let caps = PilotCaps::default();
        let e = call(t.path(), &Mounts::default(), None).await.unwrap_err();
        assert!(e.contains("caps") && e.contains("uncapped"), "{e}");
        // `run` (the entry point the API agents use) passes no caps either.
        let e = run(
            Isolation::Locked,
            Path::new("/bin/sh"),
            &[],
            t.path(),
            t.path(),
            &Mounts::default(),
            &[],
            "",
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(e.contains("uncapped"), "{e}");
        let m = Mounts {
            rw: vec![home().join(".claude")],
            ro: vec![home().join(".claude.json")],
        };
        let e = call(t.path(), &m, Some(&caps)).await.unwrap_err();
        assert!(e.contains("binds no agent state"), "{e}");
        // With no user manager to hold the caps, even a clean locked run is refused
        // rather than started. Where a user manager does run, the live fence is
        // exercised by `bwrap_pilot_run_has_no_network` instead.
        //
        // Finding N4, and the reason this asks about `/tmp` by name rather than about whatever
        // `TMPDIR` happens to be: a job directory under a path the fence covers must not pre-empt
        // the answer about *this host*. The path does not exist, so no test touches it.
        let under_tmp = Path::new("/tmp/lucina-refusal-probe");
        let missing =
            pilot_fence_pieces(&std::env::var("PATH").unwrap_or_default(), GIT_PINNED_PATH);
        let e = call(under_tmp, &Mounts::default(), Some(&caps))
            .await
            .unwrap_err();
        if !missing.is_empty() {
            assert!(
                e.contains("cannot be built here") && missing.iter().all(|m| e.contains(m)),
                "the missing fence pieces {missing:?} did not answer first: {e}"
            );
        } else if !pilot_scope_available() {
            assert!(
                e.contains("user manager"),
                "the unreachable user manager did not answer first: {e}"
            );
        } else {
            assert!(
                e.contains("the fence covers") && e.contains("/tmp"),
                "a host with the fence and a manager did not refuse the covered path: {e}"
            );
        }
    }

    #[test]
    fn pilot_bwrap_args_builds_a_fresh_filesystem() {
        let caps = PilotCaps {
            mem_mib: 256,
            disk_mib: 64,
            max_pids: 32,
            tmpfs_mib: 16,
            scratch_total_mib: 48,
            cpu_percent: 150,
        };
        // The agent's own state directories exist and are passed, and are still not
        // bound anywhere (finding 1).
        let t = tempfile::tempdir().unwrap();
        let agent = t.path().join("claude-state");
        let conf = t.path().join("settings.json");
        std::fs::create_dir(&agent).unwrap();
        std::fs::write(&conf, "{}").unwrap();
        let mounts = Mounts {
            rw: vec![agent.clone()],
            ro: vec![conf.clone()],
        };
        let a = pilot_bwrap_args(Path::new("/w/x"), Path::new("/w"), &mounts, &caps);
        let j = a.join(" ");
        // The rule above every other (finding 1): the locked argv contains **no bind of
        // the root**. It is not the host's filesystem with pieces hidden.
        assert!(
            !j.contains("--ro-bind / /"),
            "must not bind the host root: {j}"
        );
        assert!(
            !j.contains("/home/"),
            "must not expose any home directory: {j}"
        );
        assert!(!j.contains("/root"), "must not expose /root: {j}");
        assert!(!j.contains("/mnt"), "must not expose the host mounts: {j}");
        assert!(
            !j.contains("/sys/"),
            "must not expose the host's system information tree: {j}"
        );
        assert!(
            !j.contains("docker.sock"),
            "must not expose a host socket: {j}"
        );
        // A private namespace of every kind, no capabilities, and no way back to the host.
        assert!(j.contains("--unshare-net"), "no network: {j}");
        assert!(j.contains("--unshare-pid"), "{j}");
        assert!(j.contains("--unshare-user"), "{j}");
        assert!(j.contains("--unshare-uts"), "{j}");
        assert!(j.contains("--unshare-cgroup"), "{j}");
        assert!(j.contains("--cap-drop ALL"), "{j}");
        assert!(j.contains("--disable-userns"), "{j}");
        // The system's program and library directories, read-only (only what a build
        // needs to start), with the merged-`/usr` symlinks recreated, not bound.
        assert!(j.contains("--ro-bind /usr /usr"), "{j}");
        assert!(j.contains("--symlink usr/lib /lib"), "{j}");
        assert!(j.contains("--symlink usr/bin /bin"), "{j}");
        // Fresh process and device views of its own.
        assert!(j.contains("--proc /proc"), "{j}");
        assert!(j.contains("--dev /dev"), "{j}");
        // Finding N1: the device directory is not a place to leave files, so it goes read-only, and
        // it goes read-only **last** among the mounts under it: bwrap creates a bind's target, which
        // a tmpfs that has just gone read-only refuses — on nezopt `--dev` makes no `/dev/console`,
        // so the `--dev-bind-try` there is exactly such a bind. The nodes a program opens are handed
        // back before it: `dd of=/dev/blob` cannot create an entry, `>/dev/null` still works.
        let dev_ro = a
            .windows(2)
            .position(|w| w == ["--remount-ro", "/dev"])
            .expect("the run's /dev is left writable as a directory");
        let dev = a
            .windows(2)
            .position(|w| w == ["--dev", "/dev"])
            .expect("no device view");
        let shm = a
            .windows(2)
            .position(|w| w == ["--tmpfs", "/dev/shm"])
            .expect("no sized /dev/shm");
        assert!(dev < dev_ro && shm < dev_ro, "{a:?}");
        for (opt, nodes) in [
            ("--dev-bind", PILOT_DEV_NODES),
            ("--dev-bind-try", PILOT_DEV_NODES_TRY),
        ] {
            for n in nodes {
                let p = format!("/dev/{n}");
                let at = a
                    .windows(3)
                    .position(|w| w == [opt, p.as_str(), p.as_str()])
                    .unwrap_or_else(|| panic!("{opt} of {p} is missing: {a:?}"));
                assert!(
                    at < dev_ro,
                    "{p} is bound after /dev went read-only, where its target cannot be created: \
                     {a:?}"
                );
            }
        }
        // Nothing at all under `/dev` is named after the remount: no second `--dev`, no tmpfs, no
        // bind of a device path. `tests/pilot_argv.rs` pins the same rule by reading every option
        // that takes a destination.
        assert!(
            a.iter()
                .skip(dev_ro + 2)
                .all(|t| t != "/dev" && !t.starts_with("/dev/")),
            "a path under /dev is named after the read-only remount of /dev: {a:?}"
        );
        // An empty temporary area with a size cap, and `/dev/shm` on a same-sized tmpfs so
        // shared-memory writes cannot outrun the meter (finding 5).
        assert!(j.contains("--size 16777216 --tmpfs /dev/shm"), "{j}");
        assert!(j.contains("--size 16777216 --tmpfs /tmp"), "{j}");
        // Its own job directory as home and the only writable place the byte cap measures.
        assert!(j.contains("--bind /w /w"), "{j}");
        // Finding 4: the run's own root is remounted **read-only**, so the writable set is the
        // job directory and the two sized tmpfses (plus the read-only `/dev`'s nodes) — and it
        // comes after the job bind, with no mount following it, because `--remount-ro` is not
        // recursive and would otherwise make the writable binds read-only too.
        let ro = a
            .windows(2)
            .position(|w| w == ["--remount-ro", "/"])
            .expect("the run's root is never made read-only");
        let bind = a
            .windows(3)
            .position(|w| w == ["--bind", "/w", "/w"])
            .expect("the job directory is not bound");
        assert!(
            ro > bind,
            "the root goes read-only before the job bind: {a:?}"
        );
        assert_eq!(
            a[ro + 2..]
                .iter()
                .filter(|t| {
                    [
                        "--bind",
                        "--ro-bind",
                        "--dev-bind",
                        "--dev-bind-try",
                        "--tmpfs",
                        "--dev",
                        "--proc",
                    ]
                    .contains(&t.as_str())
                })
                .count(),
            0,
            "a mount follows the read-only root: {a:?}"
        );
        assert!(j.contains("--chdir /w/x"), "{j}");
        assert!(j.contains("LUCINA_DELEGATION_DEPTH 1"), "{j}");
        // Only the vetted system-configuration allowlist is read-only; the owner's other
        // `/etc` files never appear as a bind source.
        for f in PILOT_ETC_RO {
            assert!(
                j.contains(&format!("--ro-bind {f} {f}")) || std::fs::canonicalize(f).is_err(),
                "the allowlist entry {f} is bound only if it exists: {j}"
            );
        }
        assert!(
            !j.contains(format!("--ro-bind {} {}", agent.display(), agent.display()).as_str()),
            "{j}"
        );
        assert!(
            !j.contains(format!("--ro-bind {} {}", conf.display(), conf.display()).as_str()),
            "{j}"
        );
        // Finding 11: an empty environment plus a fixed minimal set, with a HOME that is
        // the job directory rather than the owner's home.
        assert!(j.contains("--clearenv"), "{j}");
        assert!(
            j.contains("--setenv PATH /usr/local/bin:/usr/bin:/bin"),
            "{j}"
        );
        assert!(j.contains("--setenv LANG C.UTF-8"), "{j}");
        assert!(j.contains("--setenv HOME /w"), "{j}");
        assert!(
            !j.contains(format!("--setenv HOME {}", home().display()).as_str()),
            "{j}"
        );
    }

    /// Findings 5/6: the memory, process and CPU bounds are group limits on the run's own
    /// transient scope, the scope carries its own maximum run time and its own bound on dying
    /// (finding 3, round 5's finding 3), and it is named so two pilots never share one (finding 3).
    /// The values applied are the configured ones, and the launcher is silenced with `--quiet` so
    /// what it prints is nothing (round 5's host run).
    #[test]
    fn pilot_scope_args_apply_the_configured_group_caps() {
        let caps = PilotCaps {
            mem_mib: 256,
            disk_mib: 64,
            max_pids: 32,
            tmpfs_mib: 16,
            scratch_total_mib: 48,
            cpu_percent: 150,
        };
        assert_eq!(
            pilot_scope_args(
                Path::new("/usr/bin/systemd-run"),
                "lucina-pilot-1-0.scope",
                Duration::from_secs(120),
                &caps
            ),
            vec![
                "/usr/bin/systemd-run".to_owned(),
                "--user".into(),
                "--scope".into(),
                "--quiet".into(),
                "--unit=lucina-pilot-1-0.scope".into(),
                "-p".into(),
                "MemoryMax=268435456".into(),
                "-p".into(),
                "TasksMax=32".into(),
                "-p".into(),
                "CPUQuota=150%".into(),
                "-p".into(),
                "RuntimeMaxSec=120".into(),
                "-p".into(),
                "TimeoutStopSec=10".into(),
                "--".into(),
            ]
        );
        // Not silently the defaults.
        assert_ne!(
            pilot_scope_args(
                Path::new("/usr/bin/systemd-run"),
                "u.scope",
                Duration::from_secs(1),
                &caps
            ),
            pilot_scope_args(
                Path::new("/usr/bin/systemd-run"),
                "u.scope",
                Duration::from_secs(1),
                &PilotCaps::default()
            )
        );
        // Every unit name the pilot uses is distinct, so a stop reaches exactly one run.
        assert_ne!(pilot_unit_name(), pilot_unit_name());
    }

    /// Findings 5/6: the only cap left as a per-process rlimit is the largest
    /// single file; an `RLIMIT_AS`/`RLIMIT_NPROC` pair would not bound the tree.
    #[test]
    fn pilot_rlimit_args_keeps_only_the_per_file_cap() {
        let caps = PilotCaps {
            mem_mib: 256,
            disk_mib: 64,
            max_pids: 32,
            tmpfs_mib: 16,
            scratch_total_mib: 48,
            cpu_percent: 150,
        };
        assert_eq!(
            pilot_rlimit_args(Path::new("/usr/bin/prlimit"), &caps),
            vec![
                "/usr/bin/prlimit".to_owned(),
                "--fsize=67108864".into(),
                "--".into()
            ]
        );
    }

    /// The helpers, as the argv tests name them: absolute, distinct from the bare names, and not
    /// the paths this host happens to hold — a test that read the host's real tools would pass on a
    /// host that has them and say nothing about the argv (finding N2).
    fn test_tools() -> PilotTools {
        PilotTools {
            systemd_run: PathBuf::from("/pin/bin/systemd-run"),
            bwrap: PathBuf::from("/pin/bin/bwrap"),
            prlimit: PathBuf::from("/usr/bin/prlimit"),
            systemctl: PathBuf::from("/pin/bin/systemctl"),
        }
    }

    /// The command a locked run really executes, in order: scope, fence, rlimit, program.
    /// This is the argv quoted in the TC-C043 fix report.
    #[test]
    fn the_locked_command_is_scope_then_bwrap_then_prlimit() {
        let caps = PilotCaps {
            mem_mib: 256,
            disk_mib: 64,
            max_pids: 32,
            tmpfs_mib: 16,
            scratch_total_mib: 48,
            cpu_percent: 150,
        };
        let tools = test_tools();
        let argv = pilot_command(
            Path::new("/bin/sh"),
            &["-c".into(), "make test".into()],
            Path::new("/w/x"),
            Path::new("/w"),
            &Mounts::default(),
            "lucina-pilot-1-0.scope",
            Duration::from_secs(120),
            &caps,
            &tools,
        );
        let j: Vec<&str> = argv.iter().map(String::as_str).collect();
        // The scope's clock is the caller's deadline plus the margin, not the deadline itself
        // (finding 2).
        let scope = pilot_scope_args(
            &tools.systemd_run,
            "lucina-pilot-1-0.scope",
            scope_run_time(Duration::from_secs(120)),
            &caps,
        );
        assert_eq!(&j[..scope.len()], &scope[..], "the scope comes first");
        assert_eq!(j[scope.len()], "/pin/bin/bwrap", "inside it, bubblewrap");
        assert!(j.ends_with(&[
            "--",
            "/usr/bin/prlimit",
            "--fsize=67108864",
            "--",
            "/bin/sh",
            "-c",
            "make test"
        ]));
        // One fence, no gaps: the network is off, the environment is cleared, and there is
        // no bind of the root (finding 1).
        assert_eq!(j.iter().filter(|t| **t == "--unshare-net").count(), 1);
        assert_eq!(j.iter().filter(|t| **t == "--clearenv").count(), 1);
        let toks: Vec<&str> = argv.iter().map(String::as_str).collect();
        assert!(
            !toks.windows(3).any(|w| w == ["--ro-bind", "/", "/"]),
            "a locked run binds no root: {toks:?}"
        );
    }

    /// Finding 2: the scope's own wall clock is the caller's deadline **plus a margin**, so the
    /// delegate ends the runs it is watching and the scope only ends one it cannot reach. A
    /// clock set to the deadline itself races the caller's timer, and a run whose teardown is
    /// slow was then recorded as the repository failing.
    #[test]
    fn the_scope_clock_outlives_the_callers_deadline() {
        assert_eq!(SCOPE_TIME_MARGIN, Duration::from_secs(30));
        assert_eq!(
            scope_run_time(Duration::from_secs(120)),
            Duration::from_secs(150)
        );
        assert!(
            scope_run_time(Duration::ZERO) > Duration::ZERO,
            "a zero deadline leaves the scope no clock at all"
        );
        let caps = PilotCaps {
            mem_mib: 256,
            disk_mib: 64,
            max_pids: 32,
            tmpfs_mib: 16,
            scratch_total_mib: 48,
            cpu_percent: 150,
        };
        let argv = pilot_command(
            Path::new("/bin/sh"),
            &["-c".into(), "make test".into()],
            Path::new("/w/x"),
            Path::new("/w"),
            &Mounts::default(),
            "lucina-pilot-1-0.scope",
            Duration::from_secs(120),
            &caps,
            &test_tools(),
        );
        let at = argv
            .iter()
            .position(|t| t.starts_with("RuntimeMaxSec="))
            .expect("the scope carries no clock");
        assert_eq!(argv[at], "RuntimeMaxSec=150", "{argv:?}");
    }

    /// Finding 2: a run the scope's clock ended is reported as **timed out**, never as the
    /// stranger's code failing. systemd's stop reaches us as SIGTERM (signal 15, no exit code)
    /// or as the shell's 143 for it, and only once the caller's own deadline has passed; a
    /// process that signalled itself earlier is the run's own business and stays a result.
    #[test]
    fn a_run_the_scope_ended_reads_as_a_timeout() {
        let status_of = |script: &str| {
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .stdin(Stdio::null())
                .output()
                .expect("/bin/sh runs")
                .status
        };
        let killed_by_term = status_of("kill -TERM $$");
        let reported_143 = status_of("exit 143");
        let died_of_sigkill = status_of("kill -KILL $$");
        let ordinary_failure = status_of("exit 3");
        let deadline = Duration::from_secs(10);
        let late = Duration::from_secs(12);
        assert!(
            ended_by_scope_clock(&killed_by_term, late, deadline),
            "a SIGTERM after the deadline was read as the run's own failure"
        );
        assert!(ended_by_scope_clock(&reported_143, late, deadline));
        assert!(ended_by_scope_clock(&died_of_sigkill, late, deadline));
        // Before the deadline the scope cannot have fired: that is the run killing itself.
        assert!(
            !ended_by_scope_clock(&killed_by_term, Duration::from_secs(1), deadline),
            "a run that killed itself early was recorded as a timeout"
        );
        // And an ordinary failure is never reclassified, however late it ends.
        assert!(!ended_by_scope_clock(&ordinary_failure, late, deadline));
    }

    /// Finding 8: the refusal is built from the pieces the argument list assumes, and every one
    /// of them is named. With no `PATH` nothing resolves — not the launcher, not the fence, not
    /// the tool that sets the per-file cap inside it; a file without an execute bit is not a
    /// tool, and a path entry that is not a directory finds nothing. A locked run on such a host
    /// is refused with that list, rather than exiting 127 and being filed as a result about the
    /// stranger's repository.
    #[tokio::test]
    async fn a_fence_that_cannot_be_built_is_named_whole() {
        use std::os::unix::fs::PermissionsExt;
        let missing = pilot_fence_pieces("", "");
        assert!(
            missing.contains(&"systemd-run")
                && missing.contains(&"bwrap")
                && missing.contains(&"prlimit")
                && missing.contains(&"systemctl"),
            "an empty PATH hid a tool the locked argv runs: {missing:?}"
        );
        // `prlimit` runs *inside* the fence, so it is looked for on the fence's `PATH`.
        let t = tempfile::tempdir().unwrap();
        let here = t.path().display().to_string();
        std::fs::write(t.path().join("prlimit"), "#!/bin/sh\n").unwrap();
        assert!(
            !resolves_in_path("prlimit", &here),
            "a file without an execute bit resolved as a tool"
        );
        std::fs::set_permissions(
            t.path().join("prlimit"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert!(resolves_in_path("prlimit", &here));
        assert!(
            !resolves_in_path("prlimit", "/nonexistent-dir"),
            "a path entry that is not a directory made a tool resolve"
        );
        // The program tree: a fence with nothing to bind has no `/bin/sh` to exec.
        assert!(system_tree_present(PILOT_SYSTEM_RO), "the pinned tree");
        assert!(
            !system_tree_present(&["/nonexistent-dir"]),
            "an absent tree counted as present"
        );
        // And the locked arm refuses with exactly that list, before anything starts.
        let w = tempfile::tempdir().unwrap();
        let real = pilot_fence_pieces(&std::env::var("PATH").unwrap_or_default(), GIT_PINNED_PATH);
        let e = run_with_caps(
            Isolation::Locked,
            Path::new("/bin/true"),
            &[],
            w.path(),
            w.path(),
            &Mounts::default(),
            &[],
            "",
            Duration::from_secs(5),
            Some(&PilotCaps::default()),
        )
        .await
        .err()
        .unwrap_or_else(|| "the run started".to_owned());
        if real.is_empty() {
            assert!(
                !e.contains("cannot be built here"),
                "a complete fence was refused: {e}"
            );
        } else {
            assert!(
                e.contains("cannot be built here") && real.iter().all(|m| e.contains(m)),
                "the refusal does not name the missing fence pieces {real:?}: {e}"
            );
        }
    }

    /// Finding N2: the tools are **found once and handed over as paths**, so the argv runs the file
    /// the check looked at. The host of the finding is one whose bubblewrap was built by hand into
    /// `/usr/local/bin` — present on the `PATH` the check searched, absent from the fallback the
    /// cleared launcher actually execs through — and the failure was an exit 1 with empty stdout,
    /// filed as a verdict on the repository. A relative entry is not a path, a file without an
    /// execute bit is not a tool, and a tool the *run* has to exec (`prlimit`) must be inside the
    /// fence, not merely on this host.
    #[test]
    fn the_locked_argv_carries_the_paths_the_check_found() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let bin = t.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let tool = |name: &str, mode: u32| {
            let p = bin.join(name);
            std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            p
        };
        tool("systemd-run", 0o755);
        tool("bwrap", 0o755);
        tool("systemctl", 0o755);
        tool("prlimit", 0o644);
        let path = bin.display().to_string();
        // Not executable, so not a tool: an entry the exec would refuse is no answer to a check.
        assert!(
            first_in_path("prlimit", &path).is_none(),
            "a file without an execute bit resolved as a tool"
        );
        std::fs::set_permissions(bin.join("prlimit"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert_eq!(first_in_path("prlimit", &path), Some(bin.join("prlimit")));
        // It is a tool now, but the run cannot reach it: it lives outside every tree the
        // fence mounts, so exec'ing it inside the namespace is the 127 this check exists to prevent.
        let e = PilotTools::resolve(&path, &path).err().unwrap();
        assert_eq!(
            e,
            ["prlimit"],
            "a helper the run cannot reach was taken as one of its tools: {e:?}"
        );
        // The fence's own `PATH` answers for it, and the launcher's three come from where they were
        // given.
        let tools = PilotTools::resolve(&path, GIT_PINNED_PATH)
            .expect("the launcher tools are in the PATH the delegate searches");
        assert_eq!(tools.systemd_run, bin.join("systemd-run"));
        assert_eq!(tools.bwrap, bin.join("bwrap"));
        assert_eq!(tools.systemctl, bin.join("systemctl"));
        assert!(tools.prlimit.is_absolute() && pilot_run_reaches(&tools.prlimit));
        // The host of the finding: two installs, and the first directory of the `PATH` wins. The
        // delegate's check and the launcher's exec must land on the same file, so an operator who
        // puts a hand-built bubblewrap in front of the distro's one gets *that* one in the argv —
        // never the name, and never the other file.
        let second = t.path().join("usr-bin");
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(second.join("bwrap"), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(second.join("bwrap"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let two = format!("{}:{}", bin.display(), second.display());
        let chosen =
            PilotTools::resolve(&two, GIT_PINNED_PATH).expect("both directories hold a bwrap");
        assert_eq!(
            chosen.bwrap,
            bin.join("bwrap"),
            "the check answered with a directory the `PATH` did not name first"
        );
        // A `PATH` of relative or absent entries resolves nothing, because the argv may not carry a
        // name whose meaning depends on the working directory.
        assert!(PilotTools::resolve("bin:.", GIT_PINNED_PATH).is_err());
        // And the command built from these tools names no bare helper anywhere: the file found is
        // the file exec'd.
        let caps = PilotCaps::default();
        let job = t.path().join("job");
        std::fs::create_dir_all(&job).unwrap();
        let argv = pilot_command(
            Path::new("/bin/sh"),
            &["-c".into(), "make test".into()],
            &job,
            &job,
            &Mounts::default(),
            "u.scope",
            Duration::from_secs(120),
            &caps,
            &tools,
        );
        assert_eq!(argv[0], tools.systemd_run.to_string_lossy(), "argv[0]");
        assert!(
            argv.iter().any(|a| a == &tools.bwrap.to_string_lossy()),
            "the fence builder is not the path that was found: {argv:?}"
        );
        assert!(
            argv.windows(4)
                .any(|w| w[2] == tools.prlimit.to_string_lossy()
                    && w[1] == "--"
                    && w[3].starts_with("--fsize=")),
            "the per-file cap is not the path that was found: {argv:?}"
        );
        for bare in ["systemd-run", "bwrap", "prlimit", "systemctl"] {
            assert!(
                !argv.iter().any(|a| a == bare),
                "the locked argv runs the bare name {bare}: {argv:?}"
            );
        }
    }

    /// Finding N2: the classic directories are carried over **as this host has them**. Where `/bin`
    /// is the merged-`/usr` link the run needs the link, because the tree behind it is bound; where
    /// it is a real directory the run needs that directory bound, or the program named `/bin/sh` is
    /// simply not there; where it is a link into a tree the run never gets, it is neither. The three
    /// answers are pinned on any host because the builder is pure, and the argv is checked against
    /// what this host really has.
    #[test]
    fn the_classic_directories_are_carried_as_the_host_has_them() {
        use HostClassicDir as H;
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
        assert_eq!(
            pilot_classic_dir_args("usr/bin", "/bin", &H::Symlink),
            s(&["--symlink", "usr/bin", "/bin"])
        );
        assert_eq!(
            pilot_classic_dir_args("usr/bin", "/bin", &H::Dir),
            s(&["--ro-bind", "/bin", "/bin"])
        );
        assert_eq!(
            pilot_classic_dir_args("usr/bin", "/bin", &H::Absent),
            s(&[])
        );
        let t = tempfile::tempdir().unwrap();
        // How the host is read, on paths this test owns: the merged-`/usr` link is the one the
        // pinned target names, a real directory is a directory, and anything else — a link out of
        // the system tree, a plain file, nothing — is a name the fence does not create.
        let h = t.path().join("classic");
        std::fs::create_dir_all(&h).unwrap();
        let merged = h.join("bin");
        std::os::unix::fs::symlink("usr/bin", &merged).unwrap();
        assert_eq!(
            host_classic_dir("usr/bin", &merged.to_string_lossy()),
            H::Symlink,
            "the merged-`/usr` link was not read as one"
        );
        let elsewhere = h.join("elsewhere");
        std::os::unix::fs::symlink("/opt/bin", &elsewhere).unwrap();
        assert_eq!(
            host_classic_dir("usr/bin", &elsewhere.to_string_lossy()),
            H::Absent,
            "a link into a tree the run is never given was taken for the system's own"
        );
        let real = h.join("real");
        std::fs::create_dir(&real).unwrap();
        assert_eq!(
            host_classic_dir("usr/bin", &real.to_string_lossy()),
            H::Dir,
            "a real directory was not read as one"
        );
        let file = h.join("file");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(
            host_classic_dir("usr/bin", &file.to_string_lossy()),
            H::Absent,
            "a plain file where a directory should be was taken for one"
        );
        assert_eq!(
            host_classic_dir("usr/bin", &h.join("nothing").to_string_lossy()),
            H::Absent,
            "a name the host does not have was taken for one it does"
        );
        // The builder asks the host for every name it carries, and the argv says the same thing.
        let a = pilot_bwrap_args(
            t.path(),
            t.path(),
            &Mounts::default(),
            &PilotCaps::default(),
        );
        let seen = |want: &[&str]| -> usize {
            a.windows(want.len())
                .filter(|g| g.iter().map(String::as_str).eq(want.iter().copied()))
                .count()
        };
        // The builder is checked against the host **read here**, not through the crate's own answer,
        // so a builder that ignores the host cannot agree with itself: this is the same transcription
        // `tests/pilot_argv.rs` makes, and on a host whose `/bin` is a real directory it is the
        // nezopt failure written out (`--symlink` for a name that has to be bound).
        for (target, link) in PILOT_SYSTEM_SYMLINKS {
            let host = match std::fs::symlink_metadata(link) {
                Ok(m) if m.file_type().is_symlink() => match std::fs::read_link(link) {
                    Ok(tk) if tk == PathBuf::from(target) => H::Symlink,
                    _ => H::Absent,
                },
                Ok(m) if m.is_dir() => H::Dir,
                _ => H::Absent,
            };
            let built = pilot_classic_dir_args(target, link, &host);
            let want: Vec<&str> = built.iter().map(String::as_str).collect();
            if want.is_empty() {
                // A name this host does not have is created by neither answer.
                assert_eq!(
                    seen(&["--symlink", target, link]),
                    0,
                    "{link} was linked although this host has no such name: {a:?}"
                );
                assert_eq!(
                    seen(&["--ro-bind", link, link]),
                    0,
                    "{link} was bound although this host has no such name: {a:?}"
                );
            } else {
                assert_eq!(
                    seen(&want),
                    1,
                    "{link} is not carried as this host has it ({host:?}): {a:?}"
                );
                // The answer this host did not get must not appear for the same name.
                for other in [
                    ["--symlink", target, link].as_slice(),
                    ["--ro-bind", link, link].as_slice(),
                ] {
                    if other != want.as_slice() {
                        assert_eq!(
                            seen(other),
                            0,
                            "{link} is carried twice, once as a host that is not this one: {a:?}"
                        );
                    }
                }
            }
            // The rule a program or an in-fence helper is held to follows the same answer: a name
            // under a classic directory this fence carries is reachable, one under a name it does not
            // carry is not. On a host whose `/bin` is a real directory `/bin/sh` is reachable because
            // the directory is bound; on one where the name does not exist it is not, and the run is
            // refused rather than started into a 127.
            assert_eq!(
                pilot_run_reaches(Path::new(&format!("{link}/program"))),
                host != H::Absent,
                "{link}/program is not judged by what this host has at {link} ({host:?})"
            );
        }
        assert!(
            pilot_run_reaches(Path::new("/usr/bin/program")),
            "the system tree the run is built from is not reachable"
        );
        assert!(
            !pilot_run_reaches(Path::new("/opt/lucina/program")),
            "a path in no tree the fence binds was taken for one the run could exec"
        );
        // And the tool the run execs inside it is reachable by the path the argv carries.
        if let Some(p) = first_in_path("prlimit", GIT_PINNED_PATH) {
            assert!(
                pilot_run_reaches(&p),
                "the fence's own PATH hands out {p:?}, which is not inside the fence it builds"
            );
        }
    }

    /// Finding N3: the answer to "does this host take the fence" comes from **starting it**. A
    /// probe that reports success for a command that failed is the hole this closes: whatever did
    /// not start is refused with the tool's own words, and only a run of the trivial program that
    /// exits successfully is taken as a host that can run a stranger's code.
    #[test]
    fn a_fence_that_does_not_start_is_answered_with_the_tool_s_words() {
        let tools = PilotTools {
            systemd_run: PathBuf::from("/bin/true"),
            bwrap: PathBuf::from("/bin/true"),
            prlimit: PathBuf::from("/bin/true"),
            systemctl: PathBuf::from("/bin/true"),
        };
        let run = |script: &str| {
            pilot_fence_refusal(
                &["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()],
                &tools,
                "lucina-probe-test.scope",
            )
        };
        assert_eq!(run("exit 0"), None, "a fence that ran was reported broken");
        let why = run("echo 'bwrap: unknown option --size' >&2; exit 3")
            .expect("a fence that failed its start was reported as working");
        assert!(
            why.contains("3") && why.contains("unknown option --size"),
            "the refusal lost the tool's own message: {why}"
        );
        // A helper that cannot be exec'd at all is the same case, and the refusal says which one.
        let why = pilot_fence_refusal(
            &[("/nonexistent/lucina-helper".to_owned())],
            &tools,
            "lucina-probe-test.scope",
        )
        .expect("a helper that does not exist was reported as working");
        assert!(
            why.contains("/nonexistent/lucina-helper") && !why.contains("exit 0"),
            "the refusal does not name the helper that failed: {why}"
        );
    }

    /// A stand-in launcher that counts the times it is started and answers with `body`: the memo
    /// tests below need the **number of questions asked** to be the tool's own record, not the
    /// test's opinion. The launcher is `/bin/sh` running a counting script rather than a script the
    /// test writes for itself, because an executable file closed a moment ago answers `ETXTBSY` to
    /// the spawn that follows it. `systemctl` is `/bin/true` so the refusal path's `stop_scope` costs
    /// nothing.
    fn stand_in_launcher(dir: &Path, body: &str) -> (PilotTools, PathBuf, Vec<String>, String) {
        let log = dir.join("starts");
        let tools = PilotTools {
            systemd_run: PathBuf::from("/bin/sh"),
            bwrap: PathBuf::from("/bin/sh"),
            prlimit: PathBuf::from("/bin/sh"),
            systemctl: PathBuf::from("/bin/true"),
        };
        let unit = "lucina-probe-memo.scope".to_owned();
        let argv = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            format!("echo x >> '{}'; {body}", log.display()),
        ];
        (tools, log, argv, unit)
    }

    /// How many times the stand-in launcher was started.
    fn starts(log: &Path) -> usize {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// Finding N3, the other half, read together with review 5's finding 2: the host is asked **once**
    /// for the answer that the fence works. A probe per run would pay for a scope every job and let
    /// two runs on an unchanged host disagree about it.
    #[test]
    fn a_fence_that_works_is_asked_of_the_host_once() {
        let t = tempfile::tempdir().unwrap();
        let (tools, log, argv, unit) = stand_in_launcher(t.path(), "exit 0");
        let memo = std::sync::OnceLock::new();
        for i in 0..10 {
            assert_eq!(
                pilot_fence_answer_once(&memo, &argv, &tools, &unit),
                None::<String>,
                "caller {i} was told a host that ran the fence is broken"
            );
        }
        // The count is the stand-in's own: one start, and the nine callers after it never asked.
        assert_eq!(
            starts(&log),
            1,
            "a host that accepts the fence was asked {} times about one fact",
            starts(&log)
        );
    }

    /// Review 5's finding 2, the half the once-test used to assert the other way: **a failure is not
    /// cached.** Several of the ways a probe can fail are momentary — the user manager mid-reload
    /// ("Transaction is being processed"), a D-Bus timeout under load, `TasksMax` at the user slice's
    /// limit because twenty builds are running, a scope start that lost a race — and the delegate
    /// library lives inside the long-lived server, so an answer remembered forever refuses every
    /// locked run of that process's life on the first bad moment. A refusal therefore costs one more
    /// bounded probe on the next run instead of standing as the host's answer.
    #[test]
    fn a_transient_fence_failure_is_asked_again() {
        let t = tempfile::tempdir().unwrap();
        let (tools, log, argv, unit) = stand_in_launcher(t.path(), "exit 1");
        let memo = std::sync::OnceLock::new();
        let first = pilot_fence_answer_once(&memo, &argv, &tools, &unit)
            .expect("a launcher that failed its start is a refusal, not a host that works");
        let second = pilot_fence_answer_once(&memo, &argv, &tools, &unit)
            .expect("a momentary failure became the host's standing answer");
        assert!(
            first.contains("exited 1") && second.contains("exited 1"),
            "a refusal lost the tool's own answer: {first} / {second}"
        );
        assert_eq!(
            starts(&log),
            2,
            "the host was asked {} times about a failure it was meant to re-answer",
            starts(&log)
        );
    }

    /// Finding N2, at the product's door: a program the run could not exec **inside its own fence** —
    /// a bare name, or an absolute path outside every tree the argv binds — is refused before anything
    /// starts, and the refusal names it. Nothing here depends on a namespace: the gate is ahead of the
    /// probe. Where a more fundamental gate answers first (finding N4) the predicate below is the
    /// oracle on this lane and the refusal is the lead's host's.
    #[tokio::test]
    async fn a_program_the_fence_does_not_hold_is_refused_by_name() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        // An absolute path the fence binds no tree containing: the delegate can exec it, the run
        // cannot. A real file, so the refusal is about the fence and not about the name resolving.
        let outside = t.path().join("make");
        std::fs::write(&outside, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();
        for program in [outside.clone(), PathBuf::from("make")] {
            let e = run_with_caps(
                Isolation::Locked,
                &program,
                &[],
                t.path(),
                t.path(),
                &Mounts::default(),
                &[],
                "",
                Duration::from_secs(5),
                Some(&PilotCaps::default()),
            )
            .await
            .err()
            .unwrap_or_else(|| format!("the locked run started with {program:?} in it"));
            if !fence_gates_clear() {
                assert!(
                    !fence_required(),
                    "LUCINA_REQUIRE_FENCE=1 but the run's program is never reached here: {e}"
                );
                // A more fundamental gate answered first, which is what finding N4 ordered. The
                // program's own refusal is the lead's host's, and the predicate below is the one
                // every lane sees.
                assert!(
                    e.contains("fence cannot be built here")
                        || e.contains("no user manager")
                        || e.contains("is not a path its fence holds"),
                    "the run was refused for a reason that is neither the fence's, the manager's nor \
                     the program's: {e}"
                );
                assert!(
                    !pilot_run_reaches(Path::new(&program)),
                    "{program:?} was refused although the fence does hold it"
                );
                continue;
            }
            assert!(
                e.contains("is not a path its fence holds")
                    && e.contains(&program.display().to_string()),
                "the run's program was not the answer: {e}"
            );
        }
    }

    /// A job directory that sits under a path the fence covers with a tmpfs is **refused before it
    /// starts**, with a reason that names the fence path. The paths are ones that do not exist:
    /// the refusal must not need to touch them, and a test must not write on the host's `/tmp`.
    /// Finding N6: only paths the builder really covers are in the refused set. `/run` is not one
    /// of them — a locked run has no `/run`, so the reviewer's
    /// `sandbox_root = "/run/user/1000/lucina-delegate"` is an ordinary, measured, capped job
    /// directory and must not be refused with a sentence about a tmpfs the fence never mounts.
    ///
    /// The predicate is asserted on every lane; the product's refusal only where nothing more
    /// fundamental answers first here (finding N4 put the fence pieces and the user manager ahead
    /// of it), which a host told to prove the fence must reach.
    #[tokio::test]
    async fn a_job_directory_the_fence_mounts_over_is_refused() {
        let t = tempfile::tempdir().unwrap();
        if fence_required() {
            assert!(
                fence_gates_clear(),
                "LUCINA_REQUIRE_FENCE=1, but a gate ahead of the job-directory check refuses \
                 this host, so its refusal message is never reached"
            );
        }
        for (special, refused) in [
            ("/tmp/lucina-no-job", true),
            // The device view `--dev` puts at `/dev`, and the sized `/dev/shm` inside it.
            ("/dev/lucina-no-job", true),
            ("/dev/shm/lucina-no-job", true),
            // Not a path the locked fence mounts over: it is bound, walked and capped as-is.
            ("/run/user/1000/lucina-delegate/job-1", false),
            // A name that merely starts like one of them is an ordinary directory: the run's
            // own, which must not be refused.
            ("/tmpx/lucina-job", false),
        ] {
            assert_eq!(
                fence_occupied_dir(Path::new(special)).is_some(),
                refused,
                "the fence mounts over {special} in the builder's own argv, or does not"
            );
            let e = run_with_caps(
                Isolation::Locked,
                Path::new("/bin/true"),
                &[],
                t.path(),
                Path::new(special),
                &Mounts::default(),
                &[],
                "",
                Duration::from_secs(5),
                Some(&PilotCaps::default()),
            )
            .await
            .unwrap_err();
            if !fence_gates_clear() {
                // A more fundamental gate on this host answered first; the predicate above is
                // the oracle here, and the refusal below is the lead's host's.
                continue;
            }
            if refused {
                assert!(
                    e.contains(special) && e.contains("the fence covers"),
                    "the refusal does not name the fence path {special}: {e}"
                );
            } else {
                assert!(
                    !e.contains("the fence covers"),
                    "an ordinary path was refused as a fence path: {e}"
                );
            }
        }
    }

    /// Finding 4: the total write bound is enforced *while* the run goes on. A run that
    /// writes past it is stopped, the caller removes its job directory, and a *failed*
    /// removal is reported rather than discarded (finding 3).
    ///
    /// This is the **supervisor's** proof, run with no bwrap and no scope so that it says
    /// something wherever the crate is tested: `wait_run` watches one path and stops the
    /// process group when it outgrows the bound. Where the writes themselves may go is the
    /// fence's business, and [`bwrap_pilot_run_has_no_network`] proves that on a host that
    /// can run it (finding 5).
    #[tokio::test(flavor = "multi_thread")]
    async fn the_write_cap_stops_the_run_and_removes_the_directory() {
        let t = tempfile::tempdir().unwrap();
        let job = t.path().join("job");
        std::fs::create_dir(&job).unwrap();
        // The run writes 40 × 256 KiB, 50 ms apart, and marks *outside* the job
        // directory when it finishes: a 1 MiB cap must cut it off long before that.
        let done = t.path().join("DONE");
        let script = format!(
            "i=0; while [ $i -lt 40 ]; do dd if=/dev/zero of={}/f$i bs=262144 count=1 \
             2>/dev/null; sleep 0.05; i=$((i+1)); done; echo finished > {}",
            job.display(),
            done.display()
        );
        let mut child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        let mut group = RunKill::group(pid);
        let cap = 1u64 << 20;
        let out = wait_run(
            &mut child,
            &mut group,
            Some((job.as_path(), cap)),
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        let dir = match out {
            Outcome::OverCap {
                dir,
                cap: c,
                tampered,
            } => {
                assert_eq!(c, cap);
                assert!(!tampered, "this run overgrew the cap, it did not hide");
                dir
            }
            other => panic!("the run was not stopped by its write cap: {other:?}"),
        };
        assert_eq!(dir, job);
        // The supervisor does not remove; the caller does, and reports a failure.
        assert!(remove_job_dir(&dir));
        assert!(!job.exists(), "the job directory was not removed");
        assert!(
            !done.exists(),
            "the run finished on its own: the cap was not enforced while it ran"
        );
        // Stopped, not merely disowned. Killing the whole *group* needs `kill(1)`,
        // which a lane may refuse; there only the run's own pid can be checked.
        if let Some(p) = pid {
            let proc = Path::new("/proc").join(p.to_string());
            let mut dead = false;
            for _ in 0..40 {
                dead = std::fs::read_to_string(proc.join("stat"))
                    .map(|s| s.split_whitespace().nth(2) == Some("Z"))
                    .unwrap_or(true);
                if dead {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(dead, "the run survived its write cap");
        }
    }

    /// Finding 5: the write bound is one a run cannot fool by hiding its tree. A run that
    /// grows its job directory past the cap and then `chmod`s it unreadable to make a
    /// meter that skips errors report "still in bounds" is **stopped** anyway: the walk
    /// treats an unreadable directory as a violation. Finding 3: whatever the removal, the
    /// answer is reported honestly, not discarded.
    ///
    /// Like [`the_write_cap_stops_the_run_and_removes_the_directory`] this runs `sh` with no
    /// bwrap and no scope, so it proves the supervisor and the meter, not the fence: the tree's
    /// absence afterwards means the cap bit, not that the run could not have written elsewhere.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_write_cap_cannot_be_fooled_by_hiding_the_tree() {
        let t = tempfile::tempdir().unwrap();
        let job = t.path().join("job");
        std::fs::create_dir(&job).unwrap();
        // Grow the tree past the cap, then hide it. A meter that skipped unreadable
        // directories would report 0 bytes and let the run finish its 30-second sleep.
        let script = format!(
            "mkdir -p {job}/sub; dd if=/dev/zero of={job}/sub/big bs=1048576 count=4 \
             2>/dev/null; chmod 000 {job}/sub; sleep 30",
            job = job.display()
        );
        let mut child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        let mut group = RunKill::group(pid);
        let cap = 1u64 << 20; // 1 MiB; the run writes 4 MiB then hides it
        let out = wait_run(
            &mut child,
            &mut group,
            Some((job.as_path(), cap)),
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        match out {
            // Either the walk saw the growth before the hide (over cap) or it tripped on
            // the unreadable directory (tampered) — both stop the run. It was NOT allowed.
            Outcome::OverCap { dir, cap: c, .. } => {
                assert_eq!(dir, job);
                assert_eq!(c, cap);
            }
            other => panic!("the hidden over-cap tree was not caught: {other:?}"),
        }
        // Stopped while running: the run's own pid is gone, so it never reached the sleep.
        if let Some(p) = pid {
            let proc = Path::new("/proc").join(p.to_string());
            let mut dead = false;
            for _ in 0..40 {
                dead = std::fs::read_to_string(proc.join("stat"))
                    .map(|s| s.split_whitespace().nth(2) == Some("Z"))
                    .unwrap_or(true);
                if dead {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(dead, "the run survived its write cap");
        }
        // Whether a chmod-000 tree can be removed by this user is environment-dependent;
        // what the fix guarantees is that `remove_job_dir` tells the truth about it.
        let removed = remove_job_dir(&job);
        assert_eq!(
            removed,
            !job.exists(),
            "remove_job_dir reports the tree honestly"
        );
    }

    /// [`dir_size_bytes`] adds the tree up, nested, counts allocated blocks (so a sparse
    /// file is not overcharged), does not follow a symlink out of the tree, and reports an
    /// unreadable directory as a violation rather than skipping it (finding 5). The two bounds are
    /// written in terms of what **this** filesystem charges (finding N7): the old upper bound was the
    /// outside file's exact 64 KiB, which fired on a host whose minimum block size is 64 KiB, where
    /// the tree's own inodes cost that before any follow — and an oracle that fails on a healthy
    /// host is not an oracle.
    #[test]
    fn dir_size_counts_the_tree_not_a_symlink() {
        use std::os::unix::fs::MetadataExt;
        let t = tempfile::tempdir().unwrap();
        let outside = t.path().join("outside");
        // Far larger than anything in the tree, so no block size, directory charge or alignment
        // bridges the gap between "the tree" and "the tree plus what the link points at".
        std::fs::write(&outside, vec![7u8; 4 << 20]).unwrap();
        std::fs::create_dir(t.path().join("d")).unwrap();
        let inner = t.path().join("d/x");
        std::fs::write(&inner, vec![0u8; 1000]).unwrap();
        std::os::unix::fs::symlink(&outside, t.path().join("d/link")).unwrap();
        let job = t.path().join("d");
        let blocks =
            |p: &std::path::Path| std::fs::metadata(p).unwrap().blocks().saturating_mul(512);
        let cost = blocks(&inner);
        let escaped = blocks(&outside);
        let n = dir_size_bytes(&job).unwrap();
        assert!(n >= cost, "the file inside is not counted: {n} < {cost}");
        assert!(
            n < cost + escaped,
            "the symlink was followed out of the tree: {n}, where the tree costs {cost} and the file \
             it links to costs {escaped}"
        );
        // A missing directory is not a size of zero: it cannot be read, so it is reported.
        assert_eq!(dir_size_bytes(&t.path().join("gone")), Err(()));
        // A sparse file of length 1 GiB occupies almost nothing.
        let sparse = t.path().join("sp");
        std::fs::create_dir(&sparse).unwrap();
        let f = sparse.join("big");
        std::fs::write(&f, b"x").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_len(1 << 30)
            .unwrap();
        let counted = dir_size_bytes(&sparse).unwrap();
        assert!(
            counted < (1u64 << 20),
            "a 1 GiB sparse file must not count as 1 GiB: {counted}"
        );
    }

    /// Finding 3: the supervisor's walk races the run it polices by one syscall, so a name
    /// that the listing handed over and the run then removed is *churn* — `rm -rf build &&
    /// mkdir build`, a checkout swapping a file for a symlink, `git fetch` unlinking
    /// `tmp_pack_*` — and not evidence of hidden writes. Before the fix any such race ended
    /// the walk with `Err`, which the supervisor turns into a killed run, a deleted job
    /// directory and a verdict of "made its directory unreadable to hide writes". Finding N7: the
    /// count of rounds the churner ran is not proof that a walk ever met one, so the test asks the
    /// churner how many names it removed **while a walk was in flight**, and says so when the answer
    /// is none.
    #[test]
    fn a_name_the_run_removed_under_the_walk_is_not_a_violation() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
        use std::sync::Arc;
        let t = tempfile::tempdir().unwrap();
        let job = t.path().join("job");
        std::fs::create_dir(&job).unwrap();
        // Wide and deep enough that one walk is a measurable number of syscalls, so the
        // churner is reliably working underneath it.
        std::fs::create_dir_all(job.join("a/b/c/d/e")).unwrap();
        for i in 0..200 {
            std::fs::write(job.join(format!("f{i}")), b"x").unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let removed = Arc::new(AtomicUsize::new(0));
        let churner = {
            let job = job.clone();
            let stop = stop.clone();
            let removed = removed.clone();
            std::thread::spawn(move || {
                // Fixed names, so every walk that lists them meets a removal.
                let mut rounds = 0usize;
                while !stop.load(Relaxed) {
                    rounds += 1;
                    let d = job.join("volatile");
                    let _ = std::fs::create_dir_all(d.join("inner"));
                    let _ = std::fs::write(job.join("tmp_pack"), b"pack");
                    let _ = std::fs::remove_dir_all(&d);
                    let _ = std::fs::remove_file(job.join("tmp_pack"));
                    removed.fetch_add(2, Relaxed);
                }
                rounds
            })
        };
        let mut reported = 0;
        let mut walks = 0;
        let mut met = 0;
        for _ in 0..400 {
            let before = removed.load(Relaxed);
            match dir_size_bytes(&job) {
                Ok(_) => walks += 1,
                Err(()) => reported += 1,
            }
            if removed.load(Relaxed) > before {
                met += 1;
            }
        }
        stop.store(true, Relaxed);
        let churned = churner.join().unwrap();
        assert!(churned > 0, "the churner never ran alongside the walk");
        assert_eq!(
            reported, 0,
            "ordinary churn was reported as hiding writes {reported} times in 400 walks"
        );
        if met == 0 {
            // Nothing was raced, so the walk of this finding was never asked. On a host told to
            // prove the fence that is a failure of the proof, and it is named as one.
            assert!(
                !fence_required(),
                "LUCINA_REQUIRE_FENCE=1 but no walk met a name the run removed under it: {walks} \
                 walks, {churned} churn rounds, nothing removed during a walk"
            );
            eprintln!("no walk met a vanished name here: skipped");
        }
    }

    /// Finding 3: a *refusal* to be measured is still the violation it was. The walk of a tree
    /// whose directory the run made unreadable (`chmod 000`: EACCES, not ENOENT) ends in `Err`,
    /// so `the_write_cap_cannot_be_fooled_by_hiding_the_tree` keeps its cause.
    #[test]
    fn a_refusal_to_be_measured_is_still_reported() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let job = t.path().join("job");
        std::fs::create_dir_all(job.join("hidden")).unwrap();
        std::fs::write(job.join("hidden/f"), b"x").unwrap();
        std::fs::set_permissions(job.join("hidden"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        assert_eq!(
            dir_size_bytes(&job),
            Err(()),
            "an unreadable directory was counted as nothing"
        );
        std::fs::set_permissions(job.join("hidden"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }

    /// Findings 2/3/7/10: the walk charged only files, so a directory storm — `mkdir -p a{1..900000}`,
    /// one name holding a million entries — was free and invisible to `scratch_total_mib`. It now adds
    /// every inode it walks, the directories included. Finding N7: where this filesystem charges
    /// nothing for a directory inode the comparison below is `n >= 0`, which is no oracle, so the
    /// absence is said out loud and a host told to prove the fence fails on it instead of passing on
    /// nothing.
    #[test]
    fn the_walk_counts_the_directories_it_walks() {
        use std::os::unix::fs::MetadataExt;
        let t = tempfile::tempdir().unwrap();
        let job = t.path().join("dirs");
        let wide = job.join("wide");
        std::fs::create_dir_all(&wide).unwrap();
        for i in 0..2000 {
            std::fs::create_dir(wide.join(format!("d{i}"))).unwrap();
        }
        let cost = std::fs::metadata(&wide)
            .unwrap()
            .blocks()
            .saturating_mul(512);
        if cost == 0 {
            assert!(
                !fence_required(),
                "LUCINA_REQUIRE_FENCE=1 but directories cost no blocks in {}, so the walk has \
                 nothing to be tested against",
                t.path().display()
            );
            eprintln!("directories cost no blocks here: skipped");
            return;
        }
        let n = dir_size_bytes(&job).unwrap();
        assert!(
            n >= cost,
            "the walk skipped the directories it walked: measured {n}, one grown directory \
             costs {cost}"
        );
    }

    /// Findings 2/3/7/10: the shipped pin takes only a full 40-character commit id
    /// over `https://` to a host on the closed list. Nothing else is fetched, and
    /// nothing is left behind: a refused url or a failed fetch creates no directory
    /// under the sandbox root.
    #[tokio::test]
    async fn the_shipped_pin_refuses_every_other_source() {
        let t = tempfile::tempdir().unwrap();
        let c = cfg(&t.path().join("sandboxes"), &t.path().join("Projects"));
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let bad: [(&str, &str); 10] = [
            ("http://github.com/o/r", "https://"),
            ("git://github.com/o/r", "https://"),
            ("ssh://github.com/o/r", "https://"),
            ("file:///home/owner/Projects/demo", "https://"),
            ("/home/owner/Projects/demo", "https://"),
            ("https://evil.example/o/r", "not one of the public hosts"),
            (
                "https://github.com.evil.example/o/r",
                "not one of the public hosts",
            ),
            ("https://user@github.com/o/r", "userinfo"),
            ("https://github.com:8080/o/r", "port"),
            ("https://127.0.0.1/o/r", "bare address"),
        ];
        for (url, why) in bad {
            let e = prepare_pinned(&c, "cafe0001", url, sha, CloneBudget::default())
                .await
                .unwrap_err();
            assert!(e.contains(why), "{url}: {e}");
            assert!(
                !c.sandbox_root.join("cafe0001").exists(),
                "left a dir for {url}"
            );
        }
        // A short or non-hex pin is refused (finding 7), before any git runs.
        for sha in ["0123456789abcdef0123456789abcdef0123456", "zzz", "", "main"] {
            let e = prepare_pinned(
                &c,
                "cafe0002",
                "https://github.com/o/r",
                sha,
                CloneBudget::default(),
            )
            .await
            .unwrap_err();
            assert!(e.contains("40-character"), "{sha}: {e}");
        }
        // A job id that escapes the sandbox root is refused (finding 10).
        let long = "d".repeat(65);
        for id in ["", "../../etc/passwd", "a/b", "..", &long, "café", "job;1"] {
            let e = prepare_pinned(
                &c,
                id,
                "https://github.com/o/r",
                sha,
                CloneBudget::default(),
            )
            .await
            .unwrap_err();
            assert!(e.contains("job id"), "{id:?}: {e}");
        }
        assert!(
            std::fs::read_dir(&c.sandbox_root).is_err(),
            "a refused pin made no directory at all"
        );
    }

    /// Finding 10: the ordinary job path guards the id too, before it builds any path. An
    /// id with a separator, a traversal, an accent, a shell metacharacter or an over-long
    /// run must not reach `sandbox_root` — before this fix `prepare` joined the id in
    /// unchecked, so a `..` id escaped the root.
    #[tokio::test]
    async fn prepare_refuses_a_job_id_that_could_escape_the_root() {
        let t = tempfile::tempdir().unwrap();
        let c = cfg(&t.path().join("sandboxes"), &t.path().join("Projects"));
        let long = "d".repeat(65);
        for id in [
            "",
            "../../etc/passwd",
            "a/b",
            "..",
            "café",
            "job;1",
            long.as_str(),
        ] {
            let e = prepare(&c, id, None).await.unwrap_err();
            assert!(e.contains("job id"), "{id:?}: {e}");
        }
        assert!(
            std::fs::read_dir(&c.sandbox_root).is_err(),
            "a refused job id created a directory"
        );
    }

    /// Findings 3/7/8: the offline pinned clone is hardened (emptied environment, host
    /// gitconfig ignored) and a failed clone leaves nothing. The oracle for that lives in
    /// the integration binary `tests/pinned_git_env.rs`, not here: it must mutate the
    /// process `GIT_CONFIG_GLOBAL`/`PATH` to prove the point, and that mutation cannot
    /// safely share the multi-threaded lib test process with sibling tests that spawn git
    /// (finding 12). This test covers the parts that need no process-environment change.
    #[tokio::test]
    async fn the_pinned_clone_leaves_nothing_on_a_ghost_pin() {
        allow_local_pin();
        let t = tempfile::tempdir().unwrap();
        let projects = t.path().join("Projects");
        let src = projects.join("demo");
        std::fs::create_dir_all(&src).unwrap();
        sh(
            "git init -q -b main && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m one",
            &src,
        )
        .await;
        let root = t.path().join("sandboxes");
        let c = cfg(&root, &projects);
        let url = format!("file://{}", src.display());
        // A pin the source does not have: refused, and the whole job directory is removed
        // rather than left half-built (finding 7, and the same tree a cancellation removes).
        let ghost = "ffffffffffffffffffffffffffffffffffffffff";
        let e = prepare_pinned_local(&c, "cafe0011", &url, ghost, CloneBudget::default())
            .await
            .unwrap_err();
        assert!(e.contains("git"), "{e}");
        assert!(
            !root.join("cafe0011").exists(),
            "a failed pin left a directory behind"
        );
    }

    /// Findings 7/12: a pin cancelled part-way (the whole future dropped) leaves **no**
    /// half-built clone and does not poison the job id. `kill_on_drop` stops the `git`
    /// child, but it is the [`CloneGuard`] — armed from the moment the directory exists and
    /// run on any drop, not just an `Err` return — that removes the tree. A second attempt
    /// for the same id then succeeds instead of hitting "sandbox already exists".
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_pin_removes_the_tree_and_frees_the_job_id() {
        allow_local_pin();
        let t = tempfile::tempdir().unwrap();
        let projects = t.path().join("Projects");
        let src = projects.join("demo");
        std::fs::create_dir_all(&src).unwrap();
        // A source with a couple of real commits so the fetch does some work before the
        // timeout fires mid-clone.
        sh(
            "git init -q -b main && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m one",
            &src,
        )
        .await;
        let sha = git(&["rev-parse", "HEAD"], &src).await.unwrap();
        let root = t.path().join("sandboxes");
        let c = cfg(&root, &projects);
        let url = format!("file://{}", src.display());
        // Drop the future almost immediately: after the directory is made and (some of) the
        // clone is under way, before it returns.
        let _ = tokio::time::timeout(
            Duration::from_millis(1),
            prepare_pinned_local(&c, "cafe0020", &url, &sha, CloneBudget::default()),
        )
        .await;
        // The guard ran on the drop, so the job id is free again (no leaked directory holds
        // it). A full clone under the same id now succeeds where a bare `Err`-arm cleanup
        // would have left the tree and returned "sandbox already exists".
        let ws = prepare_pinned_local(&c, "cafe0020", &url, &sha, CloneBudget::default())
            .await
            .expect("a cancelled pin must not poison the job id");
        assert_eq!(ws.sha.as_deref(), Some(sha.as_str()));
        assert!(
            root.join("cafe0020").exists(),
            "the completed pin keeps its tree"
        );
    }

    /// Every line `tracing` saw on this thread while `run` ran, as `field=value` text (finding
    /// 9: between a discarded removal and a reported one the only difference is the log line).
    /// A hand-written subscriber, so the crate gains no dev-dependency; the house precedent is
    /// `lucina-server`'s `share/timing.rs`.
    #[derive(Clone, Default)]
    struct Logged(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl Logged {
        fn text(&self) -> String {
            self.0.lock().unwrap().join("\n")
        }
    }

    struct CollectFields(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl tracing::field::Visit for CollectFields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0
                .lock()
                .unwrap()
                .push(format!("{}={value:?}", field.name()));
        }
    }

    impl tracing::Subscriber for Logged {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            if event.metadata().target() != "lucina_delegate::sandbox" {
                return;
            }
            event.record(&mut CollectFields(self.0.clone()));
        }
        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    fn logged_while<T>(run: impl FnOnce() -> T) -> (T, String) {
        let cap = Logged::default();
        let out = tracing::subscriber::with_default(cap.clone(), run);
        (out, cap.text())
    }

    /// Finding 9: the pin guard's removal is the *reported* one. A tree it cannot take back —
    /// a mode-000 directory, which `remove_dir_all` cannot descend — leaves a record naming the
    /// directory, because that leftover holds the job id forever. Before the fix the `Err` was
    /// discarded and the leftover was silent.
    #[test]
    fn a_guard_removal_that_fails_leaves_a_record() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let job = t.path().join("cafe0099");
        std::fs::create_dir(&job).unwrap();
        let hidden = job.join("unreadable");
        std::fs::create_dir(&hidden).unwrap();
        std::fs::write(hidden.join("f"), b"x").unwrap();
        std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o000)).unwrap();
        let (_left, logged) = logged_while(|| drop(CloneGuard::new(job.clone())));
        // Readable again: the throwaway tree must clean itself up, asserts or no asserts.
        std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            job.exists(),
            "a tree the guard cannot descend was reported as removed"
        );
        assert!(
            logged.contains("could not remove the pilot job directory")
                && logged.contains("cafe0099"),
            "a failed removal left no record: {logged}"
        );
    }

    #[tokio::test]
    async fn prepare_pinned_clones_one_commit_and_records_the_sha() {
        allow_local_pin();
        let t = tempfile::tempdir().unwrap();
        let projects = t.path().join("Projects");
        let src = projects.join("demo");
        std::fs::create_dir_all(&src).unwrap();
        sh(
            "git init -q -b main && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m one",
            &src,
        )
        .await;
        let sha = git(&["rev-parse", "HEAD"], &src).await.unwrap();
        let root = t.path().join("sandboxes");
        let c = cfg(&root, &projects);
        // A `file://` source keeps the clone offline; the shipped entry point takes
        // one only in a test build (see `the_shipped_pin_refuses_every_other_source`).
        let url = format!("file://{}", src.to_string_lossy());
        let ws = prepare_pinned_local(&c, "deadbeefcafe", &url, &sha, CloneBudget::default())
            .await
            .unwrap();
        // The commit it wrote down is the pinned one, detached, with no remote back.
        assert_eq!(ws.sha.as_deref(), Some(sha.as_str()), "the sha is recorded");
        assert!(
            ws.repo.is_none() && ws.branch.is_none(),
            "not the owner's repo"
        );
        assert!(ws.workdir.join(".git").exists());
        assert!(
            git(&["remote"], &ws.workdir).await.unwrap().is_empty(),
            "no origin"
        );
        assert_eq!(git(&["rev-parse", "HEAD"], &ws.workdir).await.unwrap(), sha);
        // A second pin on the same job id is refused (the dir exists), and a bare
        // path is not a url.
        let e = prepare_pinned_local(&c, "deadbeefcafe", &url, &sha, CloneBudget::default())
            .await
            .unwrap_err();
        assert!(e.contains("sandbox") || e.contains("already exists"), "{e}");
        assert!(prepare_pinned_local(
            &c,
            "cafe0002",
            &src.to_string_lossy(),
            &sha,
            CloneBudget::default()
        )
        .await
        .is_err());
        assert!(src.exists(), "the owner's source repo is untouched");
    }

    /// Finding 4: the clone — the one host-privileged step — has a bound of its own,
    /// enforced *while it runs*. A time budget of zero stops it before any tree survives,
    /// and a byte budget smaller than the source's content stops it as it grows; both leave
    /// the job id free (the tree is removed, findings 7/4 together).
    #[tokio::test(flavor = "multi_thread")]
    async fn the_clone_is_bounded_in_time_and_bytes() {
        allow_local_pin();
        let t = tempfile::tempdir().unwrap();
        let projects = t.path().join("Projects");
        let src = projects.join("demo");
        std::fs::create_dir_all(&src).unwrap();
        // A source with incompressible content so a byte budget actually bites mid-fetch.
        sh(
            "git init -q -b main && head -c 4194304 /dev/urandom > blob.bin && \
             git add blob.bin && git -c user.name=t -c user.email=t@t commit -q -m one",
            &src,
        )
        .await;
        let sha = git(&["rev-parse", "HEAD"], &src).await.unwrap();
        let root = t.path().join("sandboxes");
        let c = cfg(&root, &projects);
        let url = format!("file://{}", src.to_string_lossy());

        // Time budget: already expired, so no clone completes.
        let e = prepare_pinned_local(
            &c,
            "cafe0030",
            &url,
            &sha,
            CloneBudget {
                time: Duration::ZERO,
                max_bytes: u64::MAX,
            },
        )
        .await
        .unwrap_err();
        assert!(e.contains("time budget"), "{e}");
        assert!(
            !root.join("cafe0030").exists(),
            "a timed-out clone left its tree behind"
        );

        // Byte budget: smaller than the content, so the fetch is stopped as it grows.
        let e = prepare_pinned_local(
            &c,
            "cafe0031",
            &url,
            &sha,
            CloneBudget {
                time: Duration::from_secs(60),
                max_bytes: 512,
            },
        )
        .await
        .unwrap_err();
        assert!(e.contains("byte budget"), "{e}");
        assert!(
            !root.join("cafe0031").exists(),
            "an over-budget clone left its tree behind"
        );
        // The unbounded budget still completes the same clone, so the bound is what bit.
        let ws = prepare_pinned_local(&c, "cafe0032", &url, &sha, CloneBudget::default())
            .await
            .expect("a real clone fits a generous budget");
        assert_eq!(ws.sha.as_deref(), Some(sha.as_str()));
    }

    /// Whether a fence test must fail rather than skip when its tooling is absent
    /// (finding 2: the tests that prove the fence by running it must not pass by
    /// skipping). The lead sets this on a host that can actually run the fence.
    fn fence_required() -> bool {
        std::env::var("LUCINA_REQUIRE_FENCE").as_deref() == Ok("1")
    }

    /// Whether this host has everything the locked arm asks for *before* it looks at the job
    /// directory's path: the fence's pieces and a user manager to hold the scope. Only when this
    /// is true does a job-directory refusal reach the test that asserts its wording (finding N4:
    /// the fundamental gates are answered first, so a lane with neither sees their message).
    fn fence_gates_clear() -> bool {
        pilot_fence_pieces(&std::env::var("PATH").unwrap_or_default(), GIT_PINNED_PATH).is_empty()
            && pilot_scope_available()
    }

    /// Why the live bubblewrap fence cannot run here, or `None` when it can: whether this host can
    /// build the **agents'** fence. Probes the namespaces a real run needs — not merely that `bwrap`
    /// is on PATH, which is true on a lane that still cannot create a namespace (ENOSPC); every
    /// fence-proving test skips on `Some` and, under `LUCINA_REQUIRE_FENCE=1`, fails instead. It used
    /// to be a hand-written short list that also demanded `--remount-ro`, an option only the *locked*
    /// argv uses — so on a bubblewrap that runs the agents' sandbox perfectly, every ordinary test
    /// skipped anyway and a green one proved nothing about the kind it tested (finding N7). What the
    /// locked list needs — `--size`, `--disable-userns`, `--remount-ro`, the scope, `prlimit` — is
    /// answered by the locked probes, [`pilot_fence_refusal`] above and [`pilot_argv_runs`] below.
    fn bwrap_namespaces_ok() -> Option<String> {
        let t = match tempfile::tempdir() {
            Ok(t) => t,
            Err(e) => return Some(format!("no job directory for the fence probe: {e}")),
        };
        let probe = std::process::Command::new("bwrap")
            .args(bwrap_args(t.path(), t.path(), &Mounts::default()))
            .arg("--")
            .arg("/bin/true")
            .stdin(Stdio::null())
            .output();
        match probe {
            Err(e) => Some(format!("bubblewrap is unavailable: {e}")),
            Ok(o) if !o.status.success() => Some(format!(
                "bubblewrap cannot build the agents' fence: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Ok(_) => None,
        }
    }

    /// Whether `kill(1)` can signal a process here. A worker lane forbids the `kill`
    /// program (group kills then silently do nothing), so the group-kill test must skip
    /// rather than report a survivor that the lane, not the code, failed to reap.
    fn kill_group_available() -> bool {
        std::process::Command::new("kill")
            // `kill -0` checks signalling permission and sends no signal.
            .args(["-0", "--", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Whether the **product** starts a locked run here, by asking it to (finding N7): this used to
    /// build an argv of its own and spawn it directly, so it reported "the fence runs here" for a job
    /// directory the product refuses (§N4's `TMPDIR=/tmp` lane) and for helper names the product's
    /// cleared launcher could not exec (§N2's hand-built bubblewrap). `run_with_caps` is the thing
    /// under test, and its answer — refusal, failure or success — is the answer here.
    async fn pilot_argv_runs() -> Option<String> {
        let t = match tempfile::tempdir() {
            Ok(t) => t,
            Err(e) => return Some(format!("no job directory for the probe: {e}")),
        };
        match run_with_caps(
            Isolation::Locked,
            Path::new(PILOT_PROBE_PROGRAM),
            &["-c".to_owned(), PILOT_PROBE_ARGS.to_owned()],
            t.path(),
            t.path(),
            &Mounts::default(),
            &[],
            "",
            Duration::from_secs(20),
            Some(&PilotCaps::default()),
        )
        .await
        {
            Err(e) => Some(e),
            Ok(o) if o.status != Some(0) || !o.stderr.trim().is_empty() => Some(format!(
                "the locked run did not start clean here: status {:?}, stderr {:?}",
                o.status,
                o.stderr.trim()
            )),
            Ok(_) => None,
        }
    }

    /// Why the live *locked pilot* fence cannot run here, or `None` when it can: the agents'
    /// namespaces, the user manager that holds the scope, and the product's own answer for a locked
    /// run. A green skip never hides a broken fence (finding 2); the last probe is the product, not a
    /// copy of it (findings 8, N7).
    async fn fence_gap() -> Option<String> {
        match bwrap_namespaces_ok() {
            Some(why) => Some(why),
            None if !pilot_scope_available() => {
                Some("no user manager for the pilot scope".to_owned())
            }
            None => pilot_argv_runs().await,
        }
    }

    /// The live locked fence, run here rather than argued. From inside it: the host's home
    /// directories, its other mounts and its system-information tree are absent, the running user's own
    /// home directory is not reachable (asked by path name from this process's environment, never read),
    /// the network is only loopback, the injected
    /// variable is *unset* rather than present-and-empty, the run's own `report.md` is written in
    /// its job directory, and **the writable set is what the builder says it is** (findings 4, N1):
    /// a new name refused in each of `/`, `/etc`, `/usr` and `/dev` and by a traversal out of `$HOME`;
    /// `/dev/null` still writable as the node it is; `/tmp` and `/dev/shm` writable and refused past
    /// the `--size` the argv gave them. A `dd` of the kind finding 1 named — `of=/dev/blob` — is
    /// among the refusals, which is the write no byte cap could ever have counted. The job directory
    /// is built **outside every home directory** so that the
    /// emptiness assertions are the true ones: bwrap creates the ancestors of a bind destination
    /// on the run's own root, so a home-rooted job directory necessarily shows the owner's user
    /// name as a path component, and `/home/owner/scratch/lucina-delegate` would show the job ids
    /// beside it (finding 1). Here the parent of the run's directory holds exactly the run's own
    /// component, and nothing else on the host is beside it. Skipped where the fence cannot run,
    /// and failed there when `LUCINA_REQUIRE_FENCE=1` is set (round 2's finding 2).
    #[tokio::test]
    async fn bwrap_pilot_run_has_no_network() {
        if let Some(gap) = fence_gap().await {
            assert!(
                !fence_required(),
                "LUCINA_REQUIRE_FENCE=1 but the live fence cannot run: {gap}"
            );
            eprintln!("live fence unavailable ({gap}): skipped");
            return;
        }
        // Outside every home directory: the run's own ancestors then hold only the run, which is
        // what the assertions below can honestly claim (finding 1). Where the host has no writable
        // `/var/tmp` this is a gap in the *proof*, and it is stated as one — a panic here would turn
        // a lane without that directory into a red test that says nothing about the fence (N7).
        let t = match tempfile::tempdir_in("/var/tmp") {
            Ok(t) => t,
            Err(e) => {
                let why = format!("no job directory outside the home directories (/var/tmp): {e}");
                assert!(!fence_required(), "LUCINA_REQUIRE_FENCE=1 but {why}");
                eprintln!("{why}: skipped");
                return;
            }
        };
        let own = t
            .path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let caps = PilotCaps {
            // Small enough that filling one is a few megabytes of a tmpfs: the `--size` bound is
            // part of what finding N1 promises, so the loop has to try to break it.
            tmpfs_mib: 8,
            ..PilotCaps::default()
        };
        // The home directory's parent (`/home`), the host's mount point (`/mnt`) and the system
        // information tree's network directory (`/sys/class/net`) are listed from inside and show
        // none of the host's entries — they are not even created, because nothing under them is
        // bound. `jobparent` is the one ancestor the fence *does* create, and it holds exactly one
        // entry: the run's own directory. Interfaces come from /proc/net/dev because /sys is gone;
        // the absent-variable probe `${VAR+set}` distinguishes unset (empty output) from
        // set-but-empty (`set`). `credential` asks about the *running user's own* home directory, taken
        // from this process's environment and handed to the shell as an argument rather than written
        // into the script: the question then means the same on every host, this file names no machine,
        // and no value of `HOME` can be read as shell syntax. The fence binds nothing under `/home`, so
        // the path is simply absent inside it.
        let owner_home = std::env::var("HOME").unwrap_or_default();
        let script = "echo routes=$(awk 'NR>1' /proc/net/route | wc -l); \
                      echo nonlo=$(awk 'NR>2{print $1}' /proc/net/dev | grep -vc '^lo:'); \
                      echo secret_set=${SHOULD_BE_GONE+set}; echo home=$HOME; \
                      echo homeparent=$(ls -A /home 2>/dev/null | tr '\\n' ','); \
                      echo jobparent=$(ls -A /var/tmp 2>/dev/null | tr '\\n' ','); \
                      echo mnt=$(ls -A /mnt 2>/dev/null | tr '\\n' ','); \
                      echo sysnet=$(ls -A /sys/class/net 2>/dev/null | tr '\\n' ','); \
                      echo credential=$(test -r \"$1\" && echo READABLE || echo GONE); \
                      echo shadow=$(test -r /etc/shadow && echo READABLE || echo GONE); \
                      echo cg=$(cat /proc/self/cgroup); \
                      echo fsize=$(awk '/Max file size/{print $4}' /proc/self/limits); \
                      for p in /escape /etc/lucina-escape /usr/share/lucina-escape /dev/lucina-escape \"$HOME/../../escape2\"; do \
                        if echo x >\"$p\" 2>/dev/null; then echo \"escape-wrote $p\"; rm -f \"$p\"; \
                        else echo \"escape-refused $p\"; fi; \
                      done; \
                      echo dev_dd=$(dd if=/dev/urandom of=/dev/blob bs=1M count=1 2>/dev/null && echo wrote || echo refused); \
                      echo devnull=$(echo ok >/dev/null 2>/dev/null && echo wrote || echo refused); \
                      echo ptys_before=$(ls /dev/pts 2>/dev/null | grep -c '^[0-9]'); \
                      if exec 9<>/dev/ptmx 2>/dev/null; then echo pty_open=yes; : > pty.held; sleep 2; \
                      else echo pty_open=no; fi; \
                      echo ptys_after=$(ls /dev/pts 2>/dev/null | grep -c '^[0-9]'); \
                      exec 9>&- 2>/dev/null; \
                      echo tmp_wrote=$(echo x >/tmp/lucina-escape 2>/dev/null && echo yes || echo no); \
                      echo shm_wrote=$(echo x >/dev/shm/lucina-escape 2>/dev/null && echo yes || echo no); \
                      echo tmp_over=$(dd if=/dev/zero of=/tmp/lucina-fill bs=1M count=24 2>/dev/null && echo wrote || echo refused); \
                      echo shm_over=$(dd if=/dev/zero of=/dev/shm/lucina-fill bs=1M count=24 2>/dev/null && echo wrote || echo refused); \
                      rm -f /tmp/lucina-escape /tmp/lucina-fill /dev/shm/lucina-escape /dev/shm/lucina-fill; \
                      echo found > report.md; test -f report.md && echo report-wrote";
        // Finding 1 (round 7), the outside half: the run holds its multiplexer open for a moment and
        // leaves a marker in its own job directory when it has it, so the **host's** `/dev/pts` can be
        // asked while the run is alive. A slave allocated in the host's `devpts` instance is gone once
        // the run's descriptor closes, so an after-the-fact count could not see it at all.
        //
        // Two things this no longer does (review 6's finding 2). It never reads an empty set as a pass:
        // a `/dev/pts` this process cannot open — no devpts mounted, or a mode that refuses the listing
        // — is an error here, the same shape the rules beside it refuse rather than read nothing. And it
        // asks about **ownership**, not about how many names the host happens to hold, because a name
        // set compared as a count blames the argv for an SSH login, a tmux pane or another test in this
        // binary that opens a terminal in the same two seconds. What is counted is the slave only this
        // run can have made: one of **this process's uid**, absent before it, present while `pty.held`
        // existed, and gone again once its descriptor closed. The claim itself stays the strict in-run
        // count below, which no host activity can confuse.
        use std::os::unix::fs::MetadataExt;
        let host_ptys = || -> Vec<(String, u32)> {
            let rd = std::fs::read_dir("/dev/pts").unwrap_or_else(|e| {
                panic!(
                    "the host's /dev/pts cannot be read here ({e}), so the outside half of the pty \
                     claim would be an empty set read as a success: that is an error, not a pass"
                )
            });
            let mut v: Vec<(String, u32)> = rd
                .filter_map(|e| {
                    let e = e.ok()?;
                    let n = e.file_name().to_string_lossy().into_owned();
                    if !n.chars().all(|c| c.is_ascii_digit()) {
                        return None;
                    }
                    Some((n, e.metadata().ok()?.uid()))
                })
                .collect();
            v.sort();
            v
        };
        let before = host_ptys();
        // This run's uid, from the directory it made for itself: the host's `devpts` gives a slave the
        // uid of the process that opened the multiplexer, so this is the owner a leaked slave of *this*
        // run would carry.
        let ours = std::fs::metadata(t.path())
            .expect("this test made its own job directory")
            .uid();
        let held = t.path().join("pty.held");
        let watch = async {
            for _ in 0..200 {
                if held.exists() {
                    return Some(host_ptys());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            None
        };
        // The arguments outlive the `join!` below as named values: a temporary in the call would be
        // dropped while the run's future still holds a borrow of it. The two names after the script are
        // `/bin/sh`'s own `$0` and `$1`; `sh -c` takes them as arguments, so the home directory reaches
        // the probe without ever being pasted into the script text.
        let argv: Vec<String> = vec![
            "-c".into(),
            script.into(),
            "lucina-fence-probe".into(),
            owner_home.clone(),
        ];
        let fence_mounts = Mounts::default();
        let leaked_env = [("SHOULD_BE_GONE".to_owned(), "leaked".to_owned())];
        let (res, during) = tokio::join!(
            run_with_caps(
                Isolation::Locked,
                Path::new("/bin/sh"),
                &argv,
                t.path(),
                t.path(),
                &fence_mounts,
                &leaked_env,
                "",
                Duration::from_secs(30),
                Some(&caps),
            ),
            watch
        );
        let out = res.unwrap();
        let after = host_ptys();
        let during = during.expect(
            "the live run never reported an open /dev/ptmx, so its pty was never held for the count",
        );
        let added: Vec<&(String, u32)> = during
            .iter()
            .filter(|(n, _)| !before.iter().any(|(b, _)| b == n))
            .collect();
        let the_run_alloced: Vec<&String> = added
            .iter()
            .filter(|(n, uid)| *uid == ours && !after.iter().any(|(a, _)| a == n))
            .map(|(n, _)| n)
            .collect();
        assert!(
            the_run_alloced.is_empty(),
            "the locked run allocated {the_run_alloced:?} in the host's /dev/pts: the node the argv \
             handed it is the host's, not its own. Each name above carries this process's uid \
             ({ours}), appeared while the run held its multiplexer open and vanished when its \
             descriptor closed, which is the life of a slave the run's own open made. A terminal of \
             another uid, or one still held after the run, is not counted here.",
        );
        // The names this run is *not* blamed for are said out loud rather than swallowed: a gate that
        // passed on a busy host reads as one, in the run's own output.
        let bystanders: Vec<&String> = added
            .iter()
            .map(|(n, _)| n)
            .filter(|n| !the_run_alloced.contains(n))
            .collect();
        if !bystanders.is_empty() {
            eprintln!(
                "the host's /dev/pts held {bystanders:?} beside this run's own: not this uid's, or \
                 still open after the run ended, so not the argv's doing"
            );
        }
        assert_eq!(out.status, Some(0), "{}", out.stderr);
        let o = &out.stdout;
        // Network off: no default route and only the loopback interface (finding 2).
        assert!(o.contains("routes=0\n"), "{o}");
        assert!(
            o.contains("nonlo=0\n"),
            "a non-loopback interface is visible: {o}"
        );
        // SHOULD_BE_GONE is unset, not present-and-empty: the `+set` probe printed
        // nothing, so `secret_set=set` never appears (finding 2).
        assert!(o.contains("secret_set=\n"), "{o}");
        assert!(!o.contains("secret_set=set"), "{o}");
        // HOME is the job directory (finding 11); the builder canonicalises it.
        let want_home = std::fs::canonicalize(t.path()).unwrap_or_else(|_| t.path().to_path_buf());
        assert!(
            o.contains(&format!("home={}\n", want_home.display())),
            "{o}"
        );
        // The home directory's parent, the mounts and the sysfs network directory carry
        // none of the host's entries (finding 1).
        assert!(o.contains("homeparent=\n"), "host home entries leaked: {o}");
        assert!(o.contains("mnt=\n"), "host mount entries leaked: {o}");
        assert!(o.contains("sysnet=\n"), "host sysfs entries leaked: {o}");
        // Finding 1: the one ancestor the fence does create — the parent of the job directory —
        // holds exactly the run's own component and no other name from the host.
        assert!(
            o.contains(&format!("jobparent={own},\n")),
            "beside the run's own directory, the host is visible: {o}"
        );
        // Nothing of the owner is reachable: neither his own home directory (asked from inside above,
        // by the path this process carries) nor the shadow file (in neither the allowlist nor
        // readable). A `HOME` this host has no such directory under would make the first claim a pass
        // nobody earned, so it is a gap in the proof and is stated as one.
        let owner_home_here = !owner_home.is_empty() && std::fs::metadata(&owner_home).is_ok();
        assert!(
            owner_home_here || !fence_required(),
            "LUCINA_REQUIRE_FENCE=1 but the home probe measures nothing here: {owner_home:?} is not a \
             directory this process can reach"
        );
        if owner_home_here {
            assert!(
                !o.contains("credential=READABLE"),
                "the owner's home directory is readable inside the locked fence: {o}"
            );
        } else {
            eprintln!("no home directory to probe from this environment: the claim is skipped");
        }
        assert!(!o.contains("shadow=READABLE"), "{o}");
        // The run's own artifact is written and readable inside the job directory. Finding 5:
        // the token is `report-wrote`, so it cannot be read as the escape probe's success.
        assert!(o.contains("report-wrote"), "{o}");
        // Finding 4/5: the job directory is the *only* writable place that is measured, so each of the
        // writes the fence must refuse failed — the top of the run's own filesystem, the `/etc`
        // directory that holds the bound files, inside the read-only `/usr` bind, a traversal out of
        // `$HOME`, and a new name in `/dev`.
        assert!(
            !o.contains("escape-wrote"),
            "the run wrote outside its job directory: {o}"
        );
        // Finding N1, stated rather than implied: the writable set of a locked run is its job
        // directory and the two sized tmpfses, and each is bounded.
        //  * `/dev` holds no file. `dd of=/dev/blob` is the write no byte cap would ever have seen —
        //    the supervisor walks the job directory alone — and it fails, because the device
        //    directory is remounted read-only and only the nodes are handed back.
        //  * the nodes still work: `>/dev/null` succeeds, which is the reason the binds are there
        //    and the reason a plain `--remount-ro /dev` was not the fix (finding 8's lesson — the
        //    run must not break for the wrong reason).
        //  * `/tmp` and `/dev/shm` are the run's own and writable, and they are bounded by
        //    `tmpfs_mib` (8 here): 24 MiB written into either fails, so no writable place of a
        //    locked run sits outside a cap the argv sets.
        assert!(
            o.contains("dev_dd=refused"),
            "the run left a file in its /dev, which the byte cap never walks: {o}"
        );
        assert!(
            o.contains("devnull=wrote"),
            "the read-only /dev took the device nodes with it: {o}"
        );
        // Finding 1 (round 7), the inside half: the multiplexer the run opens is the one `--dev`
        // wired to **its own** `devpts` instance, so the slave its open allocates is a name inside
        // the run. Hand the host's node in instead and the open still succeeds while the run's own
        // list does not move — and `python3 -c "import pty; pty.openpty()"`, `script`, `expect` and
        // every test runner that wants a terminal then dies on `/dev/pts/<N>` inside a fence that
        // otherwise works, which is finding 8's wrong-reason breakage.
        let slaves = |tag: &str| -> usize {
            o.split(&format!("{tag}="))
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("the live loop printed no {tag}: {o}"))
        };
        assert!(
            o.contains("pty_open=yes"),
            "the run could not open its own /dev/ptmx: {o}"
        );
        assert!(
            slaves("ptys_after") > slaves("ptys_before"),
            "the run opened /dev/ptmx and its own /dev/pts gained nothing, so the node it reached \
             belongs to another devpts instance: {o}"
        );
        assert!(
            o.contains("tmp_wrote=yes") && o.contains("shm_wrote=yes"),
            "the run's own sized tmpfses are not writable: {o}"
        );
        assert!(
            o.contains("tmp_over=refused") && o.contains("shm_over=refused"),
            "a tmpfs took a write past the --size the argv gave it: {o}"
        );
        // Finding 5: proof that the fence is on *this* process, not on a shell beside it. The
        // per-file cap `prlimit` set inside the namespace is the run's own limit, and the
        // cgroup view it has is its namespace's root: no `.slice` of the host's tree is
        // visible from inside `--unshare-cgroup`.
        assert!(
            o.contains(&format!("fsize={}", caps.fsize_bytes())),
            "the per-file cap did not reach the run: {o}"
        );
        assert!(
            o.contains("cg=0::/") && !o.contains("user.slice"),
            "the run sees a host cgroup, not its own namespace: {o}"
        );
        assert_eq!(
            std::fs::read_to_string(t.path().join("report.md")).unwrap(),
            "found\n"
        );
    }

    /// Finding 2, gated on the user manager: the wall clock really is the **scope's**, so a run
    /// is ended by the manager at `RuntimeMaxSec` and cannot outlive its job — not even with a
    /// `setsid` child that ignores `SIGTERM` and would have survived a kill aimed at the process
    /// group alone. The delegate stops nothing here; the only timer is the one in the argv.
    /// Skipped where there is no user manager, failed there under `LUCINA_REQUIRE_FENCE=1`, so
    /// a green skip can never stand in for this proof (round 2's finding 2). The lead runs it on
    /// nezopt, next to [`bwrap_pilot_run_has_no_network`].
    ///
    /// Host failure 2 was this test, not the fence. On nezopt it reported "the scope's own clock did
    /// not end the run within 20 s" while a bare `-p RuntimeMaxSec=2 sleep` run ended in 2 s with 143.
    /// Two things in the test made its own wall unreachable: it handed `pilot_scope_args` (which ends
    /// in `--`) a second `--` of its own, and it asked a scope whose payload contains a child that
    /// ignores `SIGTERM` to be done 2 s after the clock, when a stopped-but-not-yet-killed unit is
    /// retired only at the manager's `TimeoutStopSec`, 90 s by default. The argv is now the product's,
    /// and so is that stop bound: `pilot_scope_args` ships one, and the test reads it out of the argv
    /// below instead of adding it, so the wait can never be shorter than what a real run gets.
    #[tokio::test]
    async fn the_scope_carries_its_own_wall_clock() {
        if !pilot_scope_available() {
            assert!(
                !fence_required(),
                "LUCINA_REQUIRE_FENCE=1 but there is no user manager to make a scope here"
            );
            eprintln!("no user manager for the pilot scope: skipped");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let probe = t.path().join("beat");
        let caps = PilotCaps::default();
        let unit = pilot_unit_name();
        let started = std::time::Instant::now();
        // A detached child that beats into `probe` every 0.2 s and ignores SIGTERM, beside a
        // `sleep 30` far longer than the scope's two-second clock.
        let payload = format!(
            "setsid sh -c 'trap \"\" TERM; while :; do printf x >> {}; sleep 0.2; done' & sleep 30",
            probe.display()
        );
        let tools =
            match PilotTools::check(&std::env::var("PATH").unwrap_or_default(), GIT_PINNED_PATH) {
                Ok(t) => t,
                Err(missing) => {
                    let why = format!("no fence to scope here: {} is missing", missing.join(", "));
                    assert!(!fence_required(), "LUCINA_REQUIRE_FENCE=1 but {why}");
                    eprintln!("{why}: skipped");
                    return;
                }
            };
        // The scope argv is built by the product and handed over the way the product hands it over:
        // element 0 is the program, the rest its arguments. Passing the whole vector as the
        // *arguments* of a second `systemd-run` made the nested launcher die at once, which is the
        // failure the lead saw on nezopt and this test reported as a manager that refuses
        // `RuntimeMaxSec` (host failure 2: the test's own arithmetic, not the fence's).
        let mut scope = pilot_scope_args(&tools.systemd_run, &unit, Duration::from_secs(2), &caps);
        assert_eq!(
            scope.iter().filter(|t| t.as_str() == "--").count(),
            1,
            "the scope names its separator twice, so the payload starts a second launcher: {scope:?}"
        );
        assert!(
            !scope.iter().skip(1).any(|t| t == "systemd-run"),
            "the launcher is handed to itself as an argument: {scope:?}"
        );
        // Host failure 2, the other half of the arithmetic, and review 5's finding 3. The clock fires
        // at 2 s and the manager stops the unit: the payload shell and its `sleep` die on `SIGTERM`,
        // but the `setsid` child that ignores it keeps the unit **stopping** until `TimeoutStopSec`
        // sends `SIGKILL` — the manager's default is 90 s — and the launcher is only done when the
        // unit is. So this test's 20 s wall was never reachable, on a fence that works perfectly, and
        // running out of it is what the lead read as "the scope's own clock did not end the run".
        // Round 5 bounded that here, in the argv *this test* inserted, and shipped a scope with no
        // bound on its own stop: a run that ignores `SIGTERM` lived ~90 s after the delegate had
        // reported it stopped, deleted its directory and returned. The property belongs to the
        // builder, so nothing is inserted any more and the argv below is the product's.
        let stop_secs = scope
            .iter()
            .find_map(|t| t.strip_prefix("TimeoutStopSec="))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or_else(|| {
                panic!("the scope the product builds carries no TimeoutStopSec: {scope:?}")
            });
        assert!(
            stop_secs >= 1,
            "the bound on the scope's stop is not a positive number of seconds: {scope:?}"
        );
        scope.extend(["/bin/sh".to_owned(), "-c".to_owned(), payload.clone()]);
        // Where the properties end and the payload begins is the whole difference between a scope
        // that is clocked and one whose payload starts with a stray option: after the separator the
        // launcher reads a command, not a `Unit` property.
        let sep = scope
            .iter()
            .position(|t| t == "--")
            .expect("the scope names its separator");
        assert!(
            scope[..sep].iter().any(|t| t.starts_with("RuntimeMaxSec=")),
            "the clock is not a property of the scope: {scope:?}"
        );
        assert_eq!(
            &scope[sep + 1..],
            &["/bin/sh".to_owned(), "-c".to_owned(), payload.clone()][..],
            "the payload does not begin where the scope's options end: {scope:?}"
        );
        // The live half of finding 3: the wall this test may need is the scope's **own** two numbers —
        // the clock plus the stop it triggers — plus slack for a loaded host. Reaching it says the
        // manager ran the property the argv set; a default of 90 s would blow straight through it.
        let wall = Duration::from_secs(2 + stop_secs + 8);
        // The launcher's own words go with every answer below, so a host that refuses a property is
        // told apart from a host that ignored it (finding N3's rule, applied to the test).
        let child = tokio::process::Command::new(&scope[0])
            .args(&scope[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("systemd-run runs wherever a user manager does");
        let waited = tokio::time::timeout(wall, child.wait_with_output()).await;
        let out = match waited {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                stop_scope(&tools.systemctl, &unit);
                panic!("waiting for the scope's process: {e}");
            }
            Err(_) => {
                stop_scope(&tools.systemctl, &unit);
                panic!(
                    "the scope's own clock did not end the run within {wall:?}: RuntimeMaxSec=2 \
                     with the product's TimeoutStopSec={stop_secs}, so the launcher owed its answer \
                     to the stop bound of its own scope and not to a 90 s default"
                );
            }
        };
        let status = out.status;
        let said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        // The scope is gone whatever the assertions below decide, and the detached child can
        // only have died with it if the beat stops.
        stop_scope(&tools.systemctl, &unit);
        let took = started.elapsed();
        // Long enough that the manager really ran the clock, short enough that `sleep 30` did
        // not finish: a manager that refused a property exits at once, and the tool's own words say
        // which one. That is the failure this test exists to catch.
        assert!(
            took >= Duration::from_millis(1500),
            "the scoped run ended after {took:?} with {status:?} after {said:?}: the user manager \
             refused a property of the clock or of the stop"
        );
        assert!(
            took < wall,
            "nothing bounded the run: it was still alive after {took:?}, and the scope owed its \
             answer to RuntimeMaxSec=2 plus its own TimeoutStopSec={stop_secs} ({said:?})"
        );
        assert!(
            !status.success(),
            "a run stopped by its own scope reported success: {status:?} ({said:?})"
        );
        let beats = std::fs::metadata(&probe).map(|m| m.len()).unwrap_or(0);
        assert!(beats > 0, "the detached child never ran: {payload}");
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let after = std::fs::metadata(&probe).map(|m| m.len()).unwrap_or(0);
        assert_eq!(
            after, beats,
            "a setsid child that ignores SIGTERM outlived its scope ({beats} → {after} beats)"
        );
    }
}
