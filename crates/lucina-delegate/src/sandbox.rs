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
//!   into `<job>/repo` and leaves no remote behind. The fence is narrower than the one
//!   above and the run is capped: no agent state directory and no caller environment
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

async fn git(args: &[&str], cwd: &Path) -> Result<String, String> {
    let out = tokio::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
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

/// Run one step of the pinned clone with every config attack surface closed.
/// `git -c …` overrides come from [`GIT_PINNED_CONFIG`], with `protocol.file`
/// flipped to `allow` only when `allow_local` is set (a test build's offline
/// `file://` source); `GIT_CONFIG_GLOBAL`/`GIT_CONFIG_SYSTEM` point at `/dev/null`
/// so the host's gitconfig cannot rewrite the URL (`insteadOf`) or install a
/// filter/helper, `GIT_ALLOW_PROTOCOL=https` is the transport pin at the
/// environment layer too, a pinned `HOME` (the fresh clone dir) means nothing
/// user-scoped is read, and the askpass / ssh-agent variables are removed so no
/// prompt or agent can be reached. No shell is involved (args are passed
/// directly), and a fresh, empty repo defines no filter program or attribute
/// macro, so no content filter or hook can run.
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_COUNT", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "false")
        .env("GIT_ALLOW_PROTOCOL", protocol)
        .env("HOME", cwd)
        .env_remove("SSH_AUTH_SOCK")
        .env_remove("GPG_TTY")
        .env_remove("GIT_ASKPASS")
        .env_remove("VSCODE_GIT_ASKPASS_MAIN")
        .env_remove("GIT_REDIRECT_STDERR")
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
/// fetched from inside. The commit it wrote down is what the pilot actually ran,
/// not a moving branch tip. The caller pairs this with [`Isolation::Locked`] (no
/// network) so only this one-time fetch reaches the internet.
///
/// Hardening (findings 2, 3, 7): the shipped form accepts only `https://` to a
/// host on [`PINNED_SOURCE_HOSTS`], and every `git` step runs with no system or
/// user configuration, no credential helper, no prompt, no URL rewriting, no
/// content filter, no hook, no submodule and only the https transport. A failure
/// after the directory is made removes it, so a bad pin neither leaks scratch nor
/// poisons the job id (finding 9). The checked-out commit is compared in full, and
/// the id must be one (finding 7).
pub async fn prepare_pinned(
    cfg: &DelegateConfig,
    job_id: &str,
    url: &str,
    sha: &str,
) -> Result<Workspace, String> {
    check_job_id(job_id)?;
    let sha = check_pinned_sha(sha)?;
    let url = url.trim();
    check_pinned_url(url)?;
    prepare_pinned_at(cfg, job_id, url, &sha, false).await
}

/// A local `file://` pinned clone, **test builds only**: it exists so the offline
/// fetch tests can run without reaching a live host. `prepare_pinned` (the shipped
/// entry point) never reaches it, and it runs every `git` step just as hardened
/// (only the `file` transport is re-allowed).
#[cfg(test)]
async fn prepare_pinned_local(
    cfg: &DelegateConfig,
    job_id: &str,
    url: &str,
    sha: &str,
) -> Result<Workspace, String> {
    check_job_id(job_id)?;
    let sha = check_pinned_sha(sha)?;
    let url = url.trim();
    if !url.starts_with("file://") {
        return Err("a test-only pinned clone takes a file:// source".into());
    }
    prepare_pinned_at(cfg, job_id, url, &sha, true).await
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

async fn prepare_pinned_at(
    cfg: &DelegateConfig,
    job_id: &str,
    url: &str,
    sha: &str,
    allow_local: bool,
) -> Result<Workspace, String> {
    let dir = cfg.sandbox_root.join(job_id);
    if dir.exists() {
        return Err("sandbox already exists".into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("sandbox: {e}"))?;
    let clone = dir.join("repo");
    let result = pinned_clone(&clone, url, sha, allow_local).await;
    match result {
        Ok(head) => Ok(Workspace {
            dir,
            workdir: clone,
            // Not one of the owner's repos, and detached: nothing to publish back.
            repo: None,
            branch: None,
            sha: Some(head),
        }),
        Err(e) => {
            // Leave no half-built clone behind (finding 9): a failed pin must not
            // hold the job id forever, nor keep fetched objects on the host.
            let _ = std::fs::remove_dir_all(&dir);
            Err(e)
        }
    }
}

/// The five hardened `git` steps that fetch exactly `sha` at depth 1, detach onto
/// it and strip the remote. Returns the checked-out head (verified == sha in full).
async fn pinned_clone(
    clone: &Path,
    url: &str,
    sha: &str,
    allow_local: bool,
) -> Result<String, String> {
    std::fs::create_dir_all(clone).map_err(|e| format!("sandbox: {e}"))?;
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
    // The commit the pilot ran, compared in full (finding 7).
    if head.len() != 40 || !head.eq_ignore_ascii_case(sha) {
        return Err(format!(
            "pinned checkout mismatch: got {head}, wanted {sha}"
        ));
    }
    Ok(head)
}

/// Make the job's directory (and the repo clone for code on a repo).
pub async fn prepare(
    cfg: &DelegateConfig,
    job_id: &str,
    repo: Option<&Path>,
) -> Result<Workspace, String> {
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

/// The bubblewrap arguments (before the program) for a normal (`Bwrap`) run.
/// Byte-for-byte what this function produced before the pilot run existed: the
/// network stays open and there are no resource caps, exactly as the API agents
/// need. A [`Isolation::Locked`] pilot run uses [`pilot_bwrap_args`] instead.
pub fn bwrap_args(workdir: &Path, writable: &Path, mounts: &Mounts) -> Vec<String> {
    bwrap_args_for(workdir, writable, mounts, None)
}

/// The bubblewrap arguments for a pinned pilot run: the same read-only system,
/// hidden paths and credential `/dev/null` list as [`bwrap_args`], with the
/// network off, the `/tmp` and `/run/user` tmpfs size-capped, **no agent state
/// directory bound** (findings 1), and the environment cleared to a fixed minimal
/// set (finding 11). Only ever tighter than `bwrap_args`: it never removes the
/// read-only system mount or opens the network.
pub fn pilot_bwrap_args(
    workdir: &Path,
    writable: &Path,
    mounts: &Mounts,
    caps: &PilotCaps,
) -> Vec<String> {
    bwrap_args_for(workdir, writable, mounts, Some(caps))
}

/// The bubblewrap arguments (before the program). `caps` selects the locked
/// pilot form: with `None` the argv is exactly the historical [`bwrap_args`]
/// output; with `Some` it adds `--unshare-net`, a `--size` on the tmpfs, drops the
/// agent's own state mounts and clears the environment to a fixed minimal set.
fn bwrap_args_for(
    workdir: &Path,
    writable: &Path,
    mounts: &Mounts,
    caps: Option<&PilotCaps>,
) -> Vec<String> {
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
    // A pilot run of untrusted code has no network at all; an API run keeps it.
    if caps.is_some() {
        a.push("--unshare-net".into());
    }
    a.extend([
        "--ro-bind".into(),
        "/".into(),
        "/".into(),
        "--dev".into(),
        "/dev".into(),
        "--proc".into(),
        "/proc".into(),
    ]);
    // A size-capped tmpfs only for the locked run; otherwise no `--size` token.
    let size: Vec<String> = match caps {
        Some(c) => vec!["--size".into(), c.tmpfs_bytes().to_string()],
        None => Vec::new(),
    };
    for dest in ["/tmp", "/run/user"] {
        a.extend(size.iter().cloned());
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
    // A locked pilot run binds none of an agent's own state directories, read-write
    // or read-only (finding 1): it sees the read-only system, its job directory, and
    // nothing of the home dir beyond the hidden list already applied above. Only an
    // API run (`caps == None`) gets `mounts`; that path is byte-for-byte unchanged.
    if caps.is_none() {
        for p in mounts.rw.iter().filter_map(|p| real(p)) {
            a.extend(["--bind".into(), s(&p), s(&p)]);
        }
        for p in mounts.ro.iter().filter_map(|p| real(p)) {
            a.extend(["--ro-bind".into(), s(&p), s(&p)]);
        }
    }
    // The untrusted run starts from an *empty* environment plus a fixed minimal set
    // (finding 11): `--clearenv` drops everything the delegate/server process
    // carries, and only PATH/LANG and a sandboxed HOME (the job dir, so `~` cannot
    // name the real home) are set. The caller's env pairs are never forwarded here.
    if caps.is_some() {
        a.push("--clearenv".into());
        for (k, v) in [
            ("PATH", "/usr/local/bin:/usr/bin:/bin".to_string()),
            ("LANG", "C.UTF-8".to_string()),
            ("HOME", s(&w)),
        ] {
            a.extend(["--setenv".into(), k.into(), v]);
        }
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
/// fork bomb escapes it (findings 5/6). The prefix ends in `--`, so the caller
/// appends the program and its args.
pub fn pilot_rlimit_args(caps: &PilotCaps) -> Vec<String> {
    vec![
        "prlimit".into(),
        format!("--fsize={}", caps.fsize_bytes()),
        "--".into(),
    ]
}

/// The command prefix that puts a pilot run inside its own **transient scope of
/// the user manager**, so the memory maximum, task maximum and CPU quota of
/// `caps` are enforced on the whole process tree rather than per process
/// (`MemoryMax`, `TasksMax`, `CPUQuota`). This is a group cgroup limit: an agent
/// that forks many processes still shares one memory/PID budget (findings 5/6).
/// The prefix ends in `--`, so the caller appends the sandbox command.
pub fn pilot_scope_args(caps: &PilotCaps) -> Vec<String> {
    vec![
        "systemd-run".into(),
        "--user".into(),
        "--scope".into(),
        "-p".into(),
        format!("MemoryMax={}", caps.mem_bytes()),
        "-p".into(),
        format!("TasksMax={}", caps.max_pids),
        "-p".into(),
        format!("CPUQuota={}", caps.cpu_quota()),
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

/// Total size in bytes of everything under `dir` (following the tree, not
/// symlinks). Used by the write-cap supervisor.
pub fn dir_size_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if md.is_dir() {
                stack.push(p);
            } else {
                total += md.len();
            }
        }
    }
    total
}

/// The whole command line a locked pilot run executes, in order:
///
/// `systemd-run --user --scope [-p MemoryMax=… -p TasksMax=… -p CPUQuota=…] --`
/// `bwrap <pilot fence> -- prlimit --fsize=… -- <program> <args…>`
///
/// The group caps are the scope's, the network and the filesystem fence are
/// bwrap's, the per-file cap is the rlimit. This is one function so the argv a
/// pilot really runs is inspectable (and testable) without starting a process.
pub fn pilot_command(
    program: &Path,
    args: &[String],
    workdir: &Path,
    writable: &Path,
    mounts: &Mounts,
    caps: &PilotCaps,
) -> Vec<String> {
    let mut a = pilot_scope_args(caps);
    a.push("bwrap".into());
    a.extend(pilot_bwrap_args(workdir, writable, mounts, caps));
    a.push("--".into());
    a.extend(pilot_rlimit_args(caps));
    a.push(program.to_string_lossy().into_owned());
    a.extend(args.iter().cloned());
    a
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

/// The job's task was aborted mid-run: kill the agent and everything it started (its process group).
struct GroupKill(Option<u32>);

impl Drop for GroupKill {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }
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
/// - `systemd-run --user --scope -p MemoryMax -p TasksMax -p CPUQuota` puts the
///   whole tree in its own transient scope, so memory, process count and CPU are
///   enforced on the run **as a group** (findings 5/6). If the user manager is not
///   reachable the run is refused: a locked run never starts uncapped.
/// - inside it, `bwrap` with [`pilot_bwrap_args`] (network off, size-capped tmpfs,
///   no agent state directories, a cleared environment), and
/// - `prlimit --fsize` for the one per-process cap that stays an rlimit
///   (the largest single file).
/// - while it runs, the job directory is policed against
///   [`PilotCaps::scratch_total_mib`]: past that cap the run is stopped and its
///   job directory removed, and this returns `Err` (finding 4). The overshoot is
///   bounded by the poll interval, not by a filesystem quota — see
///   [`dir_size_bytes`].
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
            if !pilot_scope_available() {
                return Err(
                    "no user manager to run the locked pilot in (systemd --user is not \
                     reachable): refusing to start a locked run uncapped"
                        .to_owned(),
                );
            }
            // The group caps come from a transient scope of the user manager; the
            // per-file one from `prlimit` inside the sandbox.
            let argv = pilot_command(program, args, workdir, writable, mounts, caps);
            let mut c = tokio::process::Command::new(&argv[0]);
            c.args(&argv[1..]);
            c
        }
        Isolation::None => {
            let mut c = tokio::process::Command::new(program);
            c.args(args).current_dir(workdir);
            c.env("LUCINA_DELEGATION_DEPTH", "1");
            c
        }
    };
    // The caller's environment pairs go to an API run only. A locked run starts
    // from an empty environment plus the fixed minimal set bwrap sets, so nothing
    // of what the delegate process carries is handed to it (finding 11); the
    // launcher (`systemd-run`) still keeps the process environment it needs to
    // reach the user manager.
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
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    let pid = child.id();
    let mut group = GroupKill(pid);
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
    // A locked run's total write bound is policed *while* it runs (finding 4).
    let job_dir = std::fs::canonicalize(writable).unwrap_or_else(|_| writable.to_path_buf());
    let police: Option<(&Path, u64)> = match (isolation, caps) {
        (Isolation::Locked, Some(c)) => Some((&job_dir, c.total_disk_bytes())),
        _ => None,
    };
    let outcome = wait_run(&mut child, &mut group, police, timeout).await?;
    let stdout = out_task.await.unwrap_or_default();
    let stderr = err_task.await.unwrap_or_default();
    match outcome {
        Outcome::Exited(status) => Ok(Output {
            status,
            stdout,
            stderr,
            timed_out: false,
        }),
        Outcome::TimedOut => Ok(Output {
            status: None,
            stdout,
            stderr,
            timed_out: true,
        }),
        Outcome::OverCap { dir, cap } => Err(format!(
            "the pilot run passed its total write cap of {cap} bytes: it was stopped and its \
             job directory {} removed",
            dir.display()
        )),
    }
}

/// How a waited-for run ended.
#[derive(Debug)]
enum Outcome {
    Exited(Option<i32>),
    TimedOut,
    /// Past its total write cap: the run was stopped and its job directory removed.
    OverCap {
        dir: PathBuf,
        cap: u64,
    },
}

/// How often a pilot run's job directory is measured against its total write cap.
const WRITE_POLL: Duration = Duration::from_millis(250);

/// Wait for a run. With `police` it also enforces a total write cap **while the run
/// goes on** (finding 4): every [`WRITE_POLL`] the job directory — the pinned clone
/// plus everything the run writes into it — is measured, and past `cap` the whole
/// process group is killed and the directory removed.
///
/// Overshoot, stated plainly: this is a supervisor converging on a bound, not a
/// filesystem quota, so between two polls the run can write past the cap by up to
/// one poll interval of work, and the size is accounting of the directory tree.
/// The exact bounds are the `--size` tmpfs inside bwrap and the per-file
/// `RLIMIT_FSIZE`; this one is the total.
async fn wait_run(
    child: &mut tokio::process::Child,
    group: &mut GroupKill,
    police: Option<(&Path, u64)>,
    timeout: Duration,
) -> Result<Outcome, String> {
    let Some((dir, cap)) = police else {
        return Ok(match tokio::time::timeout(timeout, child.wait()).await {
            Ok(Ok(s)) => {
                // Ended on its own: never signal a pid that may be reused.
                group.0 = None;
                Outcome::Exited(s.code())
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
                group.0 = None;
                return Ok(Outcome::Exited(s.code()));
            }
            Ok(Err(e)) => return Err(format!("wait: {e}")),
            // Not yet: check the write bound, then keep waiting.
            Err(_) => {
                if dir_size_bytes(dir) > cap {
                    tracing::warn!(dir = %dir.display(), cap, "pilot run passed its total write cap; stopping it");
                    stop_run(child, group).await;
                    let dir = dir.to_path_buf();
                    let _ = std::fs::remove_dir_all(&dir);
                    return Ok(Outcome::OverCap { dir, cap });
                }
            }
        }
    }
}

/// Kill the run and everything in its process group (the `systemd-run`/`bwrap`
/// tree, or the agent and its children).
async fn stop_run(child: &mut tokio::process::Child, group: &mut GroupKill) {
    if let Some(pid) = group.0.take() {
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

    /// The real fence (skipped where bubblewrap is not installed).
    #[tokio::test]
    async fn bwrap_runs_fenced_in() {
        if std::process::Command::new("bwrap")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("bwrap not installed: skipped");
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
        if !pilot_scope_available() {
            let e = call(t.path(), &Mounts::default(), Some(&caps))
                .await
                .unwrap_err();
            assert!(e.contains("user manager"), "{e}");
        }
    }

    #[test]
    fn pilot_bwrap_args_caps_the_pilot_run() {
        let caps = PilotCaps {
            mem_mib: 256,
            disk_mib: 64,
            max_pids: 32,
            tmpfs_mib: 16,
            scratch_total_mib: 48,
            cpu_percent: 150,
        };
        // Finding 1: the agent's own state directories exist and are passed, and are
        // still not bound anywhere.
        let t = tempfile::tempdir().unwrap();
        let agent = t.path().join("claude-state");
        let conf = t.path().join("settings.json");
        std::fs::create_dir(&agent).unwrap();
        std::fs::write(&conf, "{}").unwrap();
        let mounts = Mounts {
            rw: vec![agent.clone()],
            ro: vec![conf.clone()],
        };
        let a = pilot_bwrap_args(Path::new("/w/x"), Path::new("/w"), &mounts, &caps).join(" ");
        // Tighter: the network is gone and the scratch tmpfs is size-capped.
        assert!(a.contains("--unshare-net"), "{a}");
        assert!(a.contains("--size 16777216 --tmpfs /tmp"), "{a}");
        assert!(a.contains("--size 16777216 --tmpfs /run/user"), "{a}");
        // Still every existing fence: read-only system, the writable job dir, the
        // depth and the chdir.
        assert!(a.contains("--ro-bind / /"), "{a}");
        assert!(a.contains("--bind /w /w"), "{a}");
        assert!(a.contains("--chdir /w/x"), "{a}");
        assert!(a.contains("LUCINA_DELEGATION_DEPTH 1"), "{a}");
        // Nothing of an agent's state is mounted in, read-write or read-only.
        for p in [agent, conf] {
            let s = p.to_string_lossy().into_owned();
            assert!(
                !a.contains(&s),
                "a locked run binds no agent state ({s}): {a}"
            );
        }
        // Finding 11: an empty environment plus a fixed minimal set, with a HOME
        // that is the job directory rather than the owner's home.
        assert!(a.contains("--clearenv"), "{a}");
        assert!(
            a.contains("--setenv PATH /usr/local/bin:/usr/bin:/bin"),
            "{a}"
        );
        assert!(a.contains("--setenv LANG C.UTF-8"), "{a}");
        assert!(a.contains("--setenv HOME /w"), "{a}");
        assert!(
            !a.contains(format!("--setenv HOME {}", home().display()).as_str()),
            "{a}"
        );
    }

    /// Findings 5/6: the memory, process and CPU bounds are group limits on the
    /// run's own transient scope, and the values applied are the configured ones.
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
            pilot_scope_args(&caps),
            vec![
                "systemd-run".to_owned(),
                "--user".into(),
                "--scope".into(),
                "-p".into(),
                "MemoryMax=268435456".into(),
                "-p".into(),
                "TasksMax=32".into(),
                "-p".into(),
                "CPUQuota=150%".into(),
                "--".into(),
            ]
        );
        // Not silently the defaults.
        assert_ne!(
            pilot_scope_args(&caps),
            pilot_scope_args(&PilotCaps::default())
        );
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
            pilot_rlimit_args(&caps),
            vec!["prlimit".to_owned(), "--fsize=67108864".into(), "--".into()]
        );
    }

    /// The command a locked run really executes, in order: scope, fence, rlimit,
    /// program. This is the argv quoted in the TC-C043 fix report.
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
        let argv = pilot_command(
            Path::new("/bin/sh"),
            &["-c".into(), "make test".into()],
            Path::new("/w/x"),
            Path::new("/w"),
            &Mounts::default(),
            &caps,
        );
        let j: Vec<&str> = argv.iter().map(String::as_str).collect();
        let scope = pilot_scope_args(&caps);
        assert_eq!(&j[..scope.len()], &scope[..], "the scope comes first");
        assert_eq!(j[scope.len()], "bwrap", "inside it, bubblewrap");
        assert!(j.ends_with(&[
            "--",
            "prlimit",
            "--fsize=67108864",
            "--",
            "/bin/sh",
            "-c",
            "make test"
        ]));
        // One fence, no gaps: the network is off and the environment is cleared.
        assert_eq!(j.iter().filter(|t| **t == "--unshare-net").count(), 1);
        assert_eq!(j.iter().filter(|t| **t == "--clearenv").count(), 1);
    }

    /// Finding 4: the total write bound is enforced *while* the run goes on. A run
    /// that writes past it is stopped and its job directory is removed — the bound
    /// is not something measured after the fact.
    #[tokio::test]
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
        let mut group = GroupKill(pid);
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
            Outcome::OverCap { dir, cap: c } => {
                assert_eq!(c, cap);
                dir
            }
            other => panic!("the run was not stopped by its write cap: {other:?}"),
        };
        assert_eq!(dir, job);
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

    /// [`dir_size_bytes`] adds the tree up, nested, and does not follow a symlink
    /// out of the job directory.
    #[test]
    fn dir_size_counts_the_tree_not_a_symlink() {
        let t = tempfile::tempdir().unwrap();
        let outside = t.path().join("outside");
        std::fs::write(&outside, vec![0u8; 64 << 10]).unwrap();
        std::fs::create_dir(t.path().join("d")).unwrap();
        std::fs::write(t.path().join("d/x"), vec![0u8; 1000]).unwrap();
        std::os::unix::fs::symlink(&outside, t.path().join("d/link")).unwrap();
        let job = t.path().join("d");
        let n = dir_size_bytes(&job);
        assert!(n >= 1000, "the file inside is counted: {n}");
        assert!(n < 8192, "the symlink is not followed out: {n}");
        assert_eq!(dir_size_bytes(&t.path().join("gone")), 0);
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
            ("file:///home/nez/Projects/demo", "https://"),
            ("/home/nez/Projects/demo", "https://"),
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
            let e = prepare_pinned(&c, "cafe0001", url, sha).await.unwrap_err();
            assert!(e.contains(why), "{url}: {e}");
            assert!(
                !c.sandbox_root.join("cafe0001").exists(),
                "left a dir for {url}"
            );
        }
        // A short or non-hex pin is refused (finding 7), before any git runs.
        for sha in ["0123456789abcdef0123456789abcdef0123456", "zzz", "", "main"] {
            let e = prepare_pinned(&c, "cafe0002", "https://github.com/o/r", sha)
                .await
                .unwrap_err();
            assert!(e.contains("40-character"), "{sha}: {e}");
        }
        // A job id that escapes the sandbox root is refused (finding 10).
        let long = "d".repeat(65);
        for id in ["", "../../etc/passwd", "a/b", "..", &long, "café", "job;1"] {
            let e = prepare_pinned(&c, id, "https://github.com/o/r", sha)
                .await
                .unwrap_err();
            assert!(e.contains("job id"), "{id:?}: {e}");
        }
        assert!(
            std::fs::read_dir(&c.sandbox_root).is_err(),
            "a refused pin made no directory at all"
        );
    }

    /// Findings 3/9: every step of the clone runs with no system or user config, no
    /// credential helper, no prompt, no hook, no submodule and no URL rewriting, and
    /// a fetch that fails leaves no half-built clone holding the job id. The poisoned
    /// host gitconfig rewrites the source url and names a helper that would create a
    /// file: a clone that succeeds with no such file proves none of it was read.
    #[tokio::test]
    async fn the_pinned_clone_ignores_host_git_config_and_leaves_nothing_on_failure() {
        struct Poison;
        impl Drop for Poison {
            fn drop(&mut self) {
                std::env::remove_var("GIT_CONFIG_GLOBAL");
                std::env::remove_var("GIT_CONFIG_SYSTEM");
            }
        }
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
        assert_eq!(sha.len(), 40, "a full commit id");
        let g = t.path().join("gitconfig");
        std::fs::write(
            &g,
            format!(
                "[url \"file:///nonexistent/\"]\n\tinsteadOf = \"file://\"\n\
                 [credential \"file://\"]\n\thelper = /bin/touch {}\n\
                 [core]\n\thooksPath = {}\n\tfsmonitor = {}\n\
                 [filter \"lfs\"]\n\tclean = /bin/touch {}\n\tsmudge = /bin/touch {}\n\
                 [fetch]\n\trecurseSubmodules = yes\n",
                t.path().join("ESCAPED").display(),
                t.path().join("HOOKS").display(),
                t.path().join("ESCAPED").display(),
                t.path().join("ESCAPED").display(),
                t.path().join("ESCAPED").display(),
            ),
        )
        .unwrap();
        std::env::set_var("GIT_CONFIG_GLOBAL", &g);
        std::env::set_var("GIT_CONFIG_SYSTEM", &g);
        let _poison = Poison;
        let root = t.path().join("sandboxes");
        let c = cfg(&root, &projects);
        let url = format!("file://{}", src.display());
        // Read: the host config is not consulted, so the url is not rewritten and no
        // helper, filter, fsmonitor or hook program runs.
        let ws = prepare_pinned_local(&c, "cafe0010", &url, &sha)
            .await
            .unwrap();
        assert_eq!(ws.sha.as_deref(), Some(sha.as_str()));
        assert!(
            !t.path().join("ESCAPED").exists(),
            "a host-configured helper, filter or fsmonitor ran"
        );
        let local = git(&["config", "--local", "--list"], &ws.workdir)
            .await
            .unwrap();
        for bad in [
            "helper",
            "hookspath",
            "insteadof",
            "fsmonitor",
            "origin",
            "lfs",
        ] {
            assert!(
                !local.to_lowercase().contains(bad),
                "the clone carries {bad}: {local}"
            );
        }
        // A pin that the source does not have: refused, and the job directory is gone
        // rather than left half-built (finding 9).
        let ghost = "ffffffffffffffffffffffffffffffffffffffff";
        let e = prepare_pinned_local(&c, "cafe0011", &url, ghost)
            .await
            .unwrap_err();
        assert!(e.contains("git"), "{e}");
        assert!(
            !root.join("cafe0011").exists(),
            "a failed pin left a directory"
        );
        assert!(
            root.join("cafe0010").exists(),
            "the good pin keeps its directory"
        );
    }

    #[tokio::test]
    async fn prepare_pinned_clones_one_commit_and_records_the_sha() {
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
        let ws = prepare_pinned_local(&c, "deadbeefcafe", &url, &sha)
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
        let e = prepare_pinned_local(&c, "deadbeefcafe", &url, &sha)
            .await
            .unwrap_err();
        assert!(e.contains("sandbox") || e.contains("already exists"), "{e}");
        assert!(
            prepare_pinned_local(&c, "cafe0002", &src.to_string_lossy(), &sha)
                .await
                .is_err()
        );
        assert!(src.exists(), "the owner's source repo is untouched");
    }

    /// The real locked fence: no network, an empty environment beyond the fixed
    /// set, and only `report.md` written. Skipped where a nested namespace cannot be
    /// created (a CI lane without user-namespace depth) or where there is no user
    /// manager to hold the caps — the way the bwrap tests skip without bwrap.
    #[tokio::test]
    async fn bwrap_pilot_run_has_no_network() {
        if !pilot_scope_available() {
            eprintln!("no user manager for the pilot scope: skipped");
            return;
        }
        let probe = std::process::Command::new("bwrap")
            .args([
                "--unshare-pid",
                "--unshare-net",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--ro-bind",
                "/",
                "/",
                "--",
                "/bin/true",
            ])
            .output();
        if probe.map(|o| !o.status.success()).unwrap_or(true) {
            eprintln!("bwrap namespaces unavailable: skipped");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let caps = PilotCaps::default();
        // A fresh network namespace has a route table with only its header line
        // (no default route) and no interface but loopback; the report file is the
        // one artifact and it is written inside the sandbox. The environment the run
        // sees is the fixed minimal set only, so `SHOULD_BE_GONE` is empty and `HOME`
        // is the job directory (finding 11).
        let script = "echo routes=$(awk 'NR>1' /proc/net/route | wc -l); \
                      echo ifaces=$(ls /sys/class/net 2>/dev/null | tr '\\n' ',' ); \
                      echo secret=${SHOULD_BE_GONE-nothing}; echo home=$HOME; \
                      echo found > report.md; test -f report.md && echo wrote";
        let out = run_with_caps(
            Isolation::Locked,
            Path::new("/bin/sh"),
            &["-c".into(), script.into()],
            t.path(),
            t.path(),
            &Mounts::default(),
            &[("SHOULD_BE_GONE".to_owned(), "leaked".to_owned())],
            "",
            Duration::from_secs(30),
            Some(&caps),
        )
        .await
        .unwrap();
        assert_eq!(out.status, Some(0), "{}", out.stderr);
        // No route (netns is empty) and loopback only: the network is off.
        assert!(out.stdout.contains("routes=0"), "{}", out.stdout);
        assert!(out.stdout.contains("ifaces=lo,"), "{}", out.stdout);
        assert!(out.stdout.contains("secret=nothing"), "{}", out.stdout);
        assert!(
            out.stdout.contains(&format!("home={}", t.path().display())),
            "{}",
            out.stdout
        );
        assert!(out.stdout.contains("wrote"), "{}", out.stdout);
        assert_eq!(
            std::fs::read_to_string(t.path().join("report.md")).unwrap(),
            "found\n"
        );
    }
}
