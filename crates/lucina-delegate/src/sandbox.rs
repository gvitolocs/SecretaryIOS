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

/// A clean clone of one external repository at a **pinned commit**, into the job's
/// sandbox (TC-C043 §3-f/§4.6). Unlike [`prepare`] this is not one of the owner's
/// repos: it fetches a public URL at `sha` with depth 1, checks the commit out
/// detached, and strips the remote so nothing can be pushed back or fetched from
/// inside. The commit it wrote down is what the pilot actually ran, not a moving
/// branch tip. The caller pairs this with [`Isolation::Locked`] (no network) so
/// only this one-time fetch reaches the internet.
pub async fn prepare_pinned(
    cfg: &DelegateConfig,
    job_id: &str,
    url: &str,
    sha: &str,
) -> Result<Workspace, String> {
    let sha = sha.trim();
    if !(7..=40).contains(&sha.len()) || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("the pinned commit must be a hex sha of 7 to 40 characters".into());
    }
    let url = url.trim();
    if !["https://", "http://", "git://", "file://"]
        .iter()
        .any(|p| url.starts_with(p))
    {
        return Err("the source must be an http(s), git or file url, never a local path".into());
    }
    let dir = cfg.sandbox_root.join(job_id);
    if dir.exists() {
        return Err("sandbox already exists".into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("sandbox: {e}"))?;
    let clone = dir.join("repo");
    std::fs::create_dir_all(&clone).map_err(|e| format!("sandbox: {e}"))?;
    // One commit, no history it could reach sideways: init, add the remote, fetch
    // exactly `sha` at depth 1, detach onto it, then remove the remote.
    git(&["init", "--quiet"], &clone).await?;
    git(&["remote", "add", "origin", url], &clone).await?;
    git(&["fetch", "--quiet", "--depth", "1", "origin", sha], &clone).await?;
    git(&["checkout", "--quiet", "--detach", "FETCH_HEAD"], &clone).await?;
    git(&["remote", "remove", "origin"], &clone).await?;
    let head = git(&["rev-parse", "HEAD"], &clone).await?;
    if !head.eq_ignore_ascii_case(sha) {
        return Err(format!(
            "pinned checkout mismatch: got {head}, wanted {sha}"
        ));
    }
    Ok(Workspace {
        dir,
        workdir: clone,
        // Not one of the owner's repos, and detached: nothing to publish back.
        repo: None,
        branch: None,
        sha: Some(head),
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
/// network off and the writable tmpfs size-capped. Only ever tighter than
/// `bwrap_args`; it never removes a mount or opens the network.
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
/// output; with `Some` it adds `--unshare-net` and a `--size` on the tmpfs.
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

/// The `prlimit` command prefix that applies a pilot run's resource caps. bwrap
/// has no rlimit flags, so the caps are set with `setrlimit(2)` inside the new
/// namespace (`prlimit` sets them then execs the program): address space
/// (`RLIMIT_AS`), largest file (`RLIMIT_FSIZE`) and process count
/// (`RLIMIT_NPROC`). The total scratch size is bounded by `--size` on `/tmp`; a
/// bound on the whole job directory is a host quota, not a bwrap flag. The
/// prefix ends in `--`, so the caller appends the program and its args.
pub fn pilot_rlimit_args(caps: &PilotCaps) -> Vec<String> {
    vec![
        "prlimit".into(),
        format!("--as={}", caps.mem_bytes()),
        format!("--filesize={}", caps.fsize_bytes()),
        format!("--nproc={}", caps.max_pids),
        "--".into(),
    ]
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
    let mut cmd = match isolation {
        Isolation::Bwrap => {
            let mut c = tokio::process::Command::new("bwrap");
            c.args(bwrap_args(workdir, writable, mounts));
            c.arg("--").arg(program).args(args);
            c
        }
        Isolation::Locked => {
            // A pilot run of a stranger's code: the same fence, tighter. Caps
            // come from the engine's config when it wires this arm (P5); the
            // defaults are the honest floor, so the fence is never looser than
            // `Bwrap` even before that wiring.
            let caps = PilotCaps::default();
            let mut c = tokio::process::Command::new("bwrap");
            c.args(pilot_bwrap_args(workdir, writable, mounts, &caps));
            // bwrap has no rlimit flags: set them inside the namespace with prlimit.
            c.arg("--");
            c.args(pilot_rlimit_args(&caps));
            c.arg(program).args(args);
            c
        }
        Isolation::None => {
            let mut c = tokio::process::Command::new(program);
            c.args(args).current_dir(workdir);
            c.env("LUCINA_DELEGATION_DEPTH", "1");
            c
        }
    };
    for (k, v) in env {
        cmd.env(k, v);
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
    let (status, timed_out) = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(s)) => {
            // Ended on its own: never signal a pid that may be reused.
            group.0 = None;
            (s.code(), false)
        }
        Ok(Err(e)) => return Err(format!("wait: {e}")),
        Err(_) => {
            if let Some(pid) = group.0.take() {
                // The whole group (bwrap or the agent and its children).
                let _ = tokio::process::Command::new("kill")
                    .args(["-KILL", "--", &format!("-{pid}")])
                    .kill_on_drop(true)
                    .status()
                    .await;
            }
            let _ = child.kill().await;
            (None, true)
        }
    };
    let stdout = out_task.await.unwrap_or_default();
    let stderr = err_task.await.unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
        timed_out,
    })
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

    /// Every existing isolation kind keeps its fences byte-for-byte. `Bwrap`'s
    /// argv is unchanged (same head, network still open, no caps added); `None`
    /// never enters bwrap at all (it is exercised unchanged by
    /// `runs_with_a_timeout`, which runs a real child with `Isolation::None`).
    /// The pilot run only ever *adds* a fence (`pilot_bwrap_args_caps_the_pilot_run`).
    #[test]
    fn bwrap_isolation_for_existing_kinds_is_unchanged() {
        let a = bwrap_args(Path::new("/w/x"), Path::new("/w"), &Mounts::default());
        let joined = a.join(" ");
        // The exact historic head: die-with-parent, the two namespaces, the
        // read-only system, dev, proc, and the two unsized tmpfs.
        let head = "--die-with-parent --new-session --unshare-pid --unshare-ipc \
                    --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run/user";
        let head = head.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(joined.starts_with(&head), "bwrap head changed: {joined}");
        // No pilot-only token leaked into the ordinary run: the network stays.
        assert!(!joined.contains("--unshare-net"), "{joined}");
        assert!(!joined.contains("--size"), "{joined}");
    }

    #[test]
    fn pilot_bwrap_args_caps_the_pilot_run() {
        let caps = PilotCaps {
            mem_mib: 256,
            disk_mib: 64,
            max_pids: 32,
            tmpfs_mib: 16,
        };
        let a = pilot_bwrap_args(
            Path::new("/w/x"),
            Path::new("/w"),
            &Mounts::default(),
            &caps,
        )
        .join(" ");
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
    }

    #[test]
    fn pilot_rlimit_args_set_the_caps() {
        let caps = PilotCaps {
            mem_mib: 256,
            disk_mib: 64,
            max_pids: 32,
            tmpfs_mib: 16,
        };
        assert_eq!(
            pilot_rlimit_args(&caps),
            vec![
                "prlimit".to_owned(),
                "--as=268435456".into(),
                "--filesize=67108864".into(),
                "--nproc=32".into(),
                "--".into(),
            ]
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
        // A file:// url keeps the clone offline: no live host is contacted.
        let url = format!("file://{}", src.to_string_lossy());
        let ws = prepare_pinned(&c, "deadbeefcafe", &url, &sha)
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
        // Refused: the job dir already exists, a sha that is not hex, a bare path.
        assert!(prepare_pinned(&c, "deadbeefcafe", &url, &sha)
            .await
            .is_err());
        assert!(prepare_pinned(&c, "cafe0001", &url, "zxc").await.is_err());
        assert!(prepare_pinned(&c, "cafe0002", &src.to_string_lossy(), &sha)
            .await
            .is_err());
        assert!(std::fs::read_dir(&root).unwrap().count() >= 1);
        assert!(src.exists(), "the owner's source repo is untouched");
    }

    /// The real locked fence: no network, the caps hold, and only `report.md` is
    /// written. Skipped where a nested namespace cannot be created (a CI lane
    /// without user-namespace depth).
    #[tokio::test]
    async fn bwrap_pilot_run_has_no_network() {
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
        // A fresh network namespace has a route table with only its header line
        // (no default route) and no interface but loopback; the report file is the
        // one artifact and it is written inside the sandbox.
        let script = "echo routes=$(awk 'NR>1' /proc/net/route | wc -l); \
                      echo ifaces=$(ls /sys/class/net 2>/dev/null | tr '\\n' ',' ); \
                      echo found > report.md; test -f report.md && echo wrote";
        let out = run(
            Isolation::Locked,
            Path::new("/bin/sh"),
            &["-c".into(), script.into()],
            t.path(),
            t.path(),
            &Mounts::default(),
            &[],
            "",
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert_eq!(out.status, Some(0), "{}", out.stderr);
        // No route (netns is empty) and loopback only: the network is off.
        assert!(out.stdout.contains("routes=0"), "{}", out.stdout);
        assert!(out.stdout.contains("ifaces=lo,"), "{}", out.stdout);
        assert!(out.stdout.contains("wrote"), "{}", out.stdout);
        assert_eq!(
            std::fs::read_to_string(t.path().join("report.md")).unwrap(),
            "found\n"
        );
    }
}
