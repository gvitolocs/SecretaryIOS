//! Work runs on another host (LA-C088): Qoder on the S20 phone or on surya, placed only when the
//! start asks for the host by name and the host answers its probe and has room.
//!
//! nezopt connects out; the host gets no key and never pulls. What goes there is a git bundle
//! of the run's branch that gitleaks scanned first (any finding, or a scanner that fails, and
//! nothing is sent), and the spec over ssh's stdin. What comes back is a bundle of the new
//! commits over ssh's stdout, fetched into the nezopt worktree. Verify, diffgate, review and
//! merge stay on nezopt. A run that loses the host is `suspended`, never failed: `lagent work
//! resume` picks it up on the host, or with `--here` on nezopt through `lane`.

use super::*;
use crate::hosts::{self, Host, RemoteExit, RemoteInfo};

/// How long the probe may take.
const PROBE_LIMIT: Duration = Duration::from_secs(2);
/// How often the poller probes the hosts for the board.
const PROBE_EVERY: Duration = Duration::from_secs(60);
/// How long a short ssh call (info, bundle back, remove) may take.
const SSH_SHORT: Duration = Duration::from_secs(120);
/// How long sending the bundle may take.
const SSH_SEND: Duration = Duration::from_secs(900);
/// What a run call gets over the run's own timeout before it counts as a lost host.
const SSH_GRACE: Duration = Duration::from_secs(300);
/// How long the verify of a remote run may take on nezopt.
const VERIFY_LIMIT: Duration = Duration::from_secs(3600);
/// How long `git bundle`, `git clone` and gitleaks may take on nezopt.
const LOCAL_LIMIT: Duration = Duration::from_secs(900);

/// The last probe of one host.
#[derive(Debug, Clone)]
pub(in crate::manager) struct Probe {
    online: bool,
    at: String,
    when: Instant,
}

/// One configured host, as the board and `lagent work ls` show it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostView {
    pub name: String,
    pub ssh: String,
    /// The last probe's answer; `None` before the first one.
    pub online: Option<bool>,
    /// When the last probe ran (RFC 3339).
    pub probed_at: Option<String>,
    /// The runs the host holds now.
    pub runs: u32,
    pub max_runs: u32,
}

/// Why a remote run stopped before its end.
enum Stop {
    /// The host went away: the run is resumable.
    Suspend(String),
    /// Nothing more can be done for this run on the host.
    Fail(String),
}

/// What one ssh call gave: the exit code (`None` on a signal or a timeout), stdout and the
/// tail of stderr.
struct SshOut {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// What goes into ssh's stdin.
enum Input {
    None,
    File(PathBuf),
    Bytes(Vec<u8>),
}

/// Where a run was placed, decided at its start.
pub(in crate::manager) enum Placement {
    /// No host was asked for.
    Nezopt,
    /// The host takes it.
    Host(Host),
    /// A host was asked for and cannot take it: the run goes to nezopt with this note.
    Fallback(String),
}

impl Manager {
    /// The host table's checks of a start that names a host, then the probe and the count.
    /// Refusals are errors; a host that is down or full is a [`Placement::Fallback`]. The
    /// caller holds the placement lock until the job is saved.
    pub(in crate::manager) async fn place(
        &self,
        name: &str,
        lane: Option<&str>,
        verify: Option<&str>,
    ) -> Result<Placement, ManagerError> {
        let host = self.work().hosts.get(name).cloned().ok_or_else(|| {
            ManagerError::Invalid(format!(
                "no host \"{name}\" in {}",
                self.work().cfg.hosts_file.display()
            ))
        })?;
        if lane != Some("qoder") {
            return Err(ManagerError::Invalid(
                "a run on another host takes only the qoder lane (--lane qoder)".into(),
            ));
        }
        if verify.is_some() && self.work().hosts.verify_runner.is_empty() {
            return Err(ManagerError::Invalid(format!(
                "the verify of a run on {name} runs on nezopt in the fence, and hosts.toml names no verify_runner: start it without --verify"
            )));
        }
        if self.work().cfg.ssh.is_none() {
            return Err(ManagerError::Invalid("no ssh on this host".into()));
        }
        let held = self.host_runs(name);
        if !self.probe_host(&host).await {
            return Ok(Placement::Fallback(format!(
                "{name} offline: ran on nezopt"
            )));
        }
        if held >= host.max_runs {
            return Ok(Placement::Fallback(format!(
                "{name} busy ({held} of {} runs): ran on nezopt",
                host.max_runs
            )));
        }
        Ok(Placement::Host(host))
    }

    /// The unfinished runs placed on the host.
    fn host_runs(&self, name: &str) -> u32 {
        self.work()
            .jobs()
            .iter()
            .filter(|j| j.host.as_deref() == Some(name) && !j.state.is_terminal())
            .count() as u32
    }

    /// One probe, recorded for the board.
    async fn probe_host(&self, host: &Host) -> bool {
        let online = hosts::probe(&host.probe, PROBE_LIMIT).await;
        self.work()
            .probes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                host.name.clone(),
                Probe {
                    online,
                    at: now_iso(),
                    when: Instant::now(),
                },
            );
        online
    }

    /// Probes every host whose last probe is older than [`PROBE_EVERY`] (the poller's tick).
    pub(in crate::manager) async fn probe_hosts_if_due(&self) {
        let due: Vec<Host> = {
            let probes = self.work().probes.lock().unwrap_or_else(|p| p.into_inner());
            self.work()
                .hosts
                .hosts
                .iter()
                .filter(|h| {
                    probes
                        .get(&h.name)
                        .is_none_or(|p| p.when.elapsed() >= PROBE_EVERY)
                })
                .cloned()
                .collect()
        };
        for h in due {
            self.probe_host(&h).await;
        }
    }

    /// Every configured host with its last probe and the runs it holds.
    pub fn work_hosts(&self) -> Vec<HostView> {
        let probes = self
            .work()
            .probes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        self.work()
            .hosts
            .hosts
            .iter()
            .map(|h| {
                let p = probes.get(&h.name);
                HostView {
                    name: h.name.clone(),
                    ssh: h.ssh.clone(),
                    online: p.map(|p| p.online),
                    probed_at: p.map(|p| p.at.clone()),
                    runs: self.host_runs(&h.name),
                    max_runs: h.max_runs,
                }
            })
            .collect()
    }

    /// Starts the task that carries a placed run to its end. The id is in `launching` until
    /// the task ends, so the poller never asks `lane` about it.
    pub(in crate::manager) fn spawn_remote(&self, id: String, host: Host, resume: bool) {
        let manager = self.clone();
        tokio::spawn(async move {
            let out = manager.drive(&id, &host, resume).await;
            match out {
                Ok(()) => {}
                Err(Stop::Suspend(note)) => {
                    tracing::warn!(job = %id, host = %host.name, "{note}");
                    manager.update_job(&id, |j| {
                        j.state = WorkState::Suspended;
                        j.note = Some(note);
                        j.note_from_lane = false;
                    });
                }
                Err(Stop::Fail(note)) => {
                    if let Some(job) = manager.update_job(&id, |j| {
                        j.state = WorkState::Failed;
                        j.note = Some(note);
                        j.note_from_lane = false;
                        j.ended_at = Some(now_iso());
                    }) {
                        manager.write_end_row(&job);
                    }
                }
            }
            manager.work().unlaunch(&id);
        });
    }

    /// Changes one stored job and saves the list; the job as it is now.
    fn update_job(&self, id: &str, f: impl FnOnce(&mut WorkJob)) -> Option<WorkJob> {
        let mut jobs = self.work().jobs();
        let j = jobs.iter_mut().find(|j| j.id == id)?;
        f(j);
        let out = j.clone();
        self.work().persist(&jobs);
        Some(out)
    }

    async fn drive(&self, id: &str, host: &Host, resume: bool) -> Result<(), Stop> {
        let job = self
            .stored_job(id)
            .ok_or_else(|| Stop::Fail("the job is gone".into()))?;
        if resume {
            let info = self.remote_info(host, id).await?;
            if info.ws {
                let rc = match info.exit {
                    RemoteExit::Code(rc) => rc,
                    RemoteExit::Running => {
                        return Err(Stop::Suspend(format!(
                            "Qoder is still running on {}: resume again later",
                            host.name
                        )))
                    }
                    RemoteExit::Never => self.remote_run(host, &job).await?,
                };
                return self.collect(host, &job, rc).await;
            }
            // The clone never got there: start over from the send.
        }
        self.send_bundle(host, &job).await?;
        let rc = self.remote_run(host, &job).await?;
        self.collect(host, &job, rc).await
    }

    /// One ssh call to the host: `cmd` under the host's shell prefix.
    async fn ssh(
        &self,
        host: &Host,
        cmd: &str,
        input: Input,
        stdout_to: Option<&Path>,
        limit: Duration,
    ) -> Result<SshOut, String> {
        let bin = self.work().cfg.ssh.clone().ok_or("no ssh on this host")?;
        let mut c = clean_command(&bin);
        c.args(hosts::ssh_args(host))
            .arg(hosts::remote_line(host, cmd));
        if let Some(sock) = std::env::var_os("SSH_AUTH_SOCK") {
            c.env("SSH_AUTH_SOCK", sock);
        }
        let mut bytes = None;
        match input {
            Input::None => {
                c.stdin(Stdio::null());
            }
            Input::File(p) => {
                let f = std::fs::File::open(&p)
                    .map_err(|e| format!("cannot open {}: {e}", p.display()))?;
                c.stdin(Stdio::from(f));
            }
            Input::Bytes(b) => {
                c.stdin(Stdio::piped());
                bytes = Some(b);
            }
        }
        match stdout_to {
            Some(p) => {
                let f = std::fs::File::create(p)
                    .map_err(|e| format!("cannot write {}: {e}", p.display()))?;
                c.stdout(Stdio::from(f));
            }
            None => {
                c.stdout(Stdio::piped());
            }
        }
        c.stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| format!("cannot start ssh: {e}"))?;
        if let (Some(b), Some(mut stdin)) = (bytes, child.stdin.take()) {
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = stdin.write_all(&b).await;
                let _ = stdin.shutdown().await;
            });
        }
        match tokio::time::timeout(limit, child.wait_with_output()).await {
            Ok(Ok(out)) => Ok(SshOut {
                code: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).to_string(),
                stderr: tail_chars(String::from_utf8_lossy(&out.stderr).trim(), 300),
            }),
            Ok(Err(e)) => Err(format!("ssh: {e}")),
            // The child is killed when the future that owns it is dropped.
            Err(_) => Err(format!("ssh to {} did not answer in time", host.name)),
        }
    }

    /// What the run directory on the host holds; a call that does not end with the marker is
    /// a lost host.
    async fn remote_info(&self, host: &Host, id: &str) -> Result<RemoteInfo, Stop> {
        let out = self
            .ssh(
                host,
                &hosts::info_cmd(host, id, ""),
                Input::None,
                None,
                SSH_SHORT,
            )
            .await
            .map_err(|e| Stop::Suspend(format!("lost {}: {e}", host.name)))?;
        hosts::parse_info(&out.stdout).ok_or_else(|| {
            Stop::Suspend(format!(
                "lost {} while asking for the run: {}",
                host.name,
                why(&out)
            ))
        })
    }

    /// Bundles the branch, scans the bundle, and sends it to a fresh clone on the host.
    async fn send_bundle(&self, host: &Host, job: &WorkJob) -> Result<(), Stop> {
        let facts = git_facts(&job.workspace).await;
        let branch = facts.branch.ok_or_else(|| {
            Stop::Fail("the workspace is not on a branch: nothing to send".into())
        })?;
        let run_dir = self.work().cfg.dir.join(&job.id);
        let bundle = run_dir.join("send.bundle");
        let _ = std::fs::remove_file(&bundle);
        local(
            "git",
            &[
                "-C",
                &job.workspace,
                "bundle",
                "create",
                "-q",
                &bundle.display().to_string(),
                &format!("refs/heads/{branch}"),
            ],
        )
        .await
        .map_err(|e| Stop::Fail(format!("cannot bundle {branch}: {e}")))?;
        let scanned = self.scan(&bundle, &run_dir, &host.name).await;
        if let Err(e) = scanned {
            let _ = std::fs::remove_file(&bundle);
            return Err(Stop::Fail(e));
        }
        let out = self
            .ssh(
                host,
                &hosts::receive_cmd(host, &job.id, &branch),
                Input::File(bundle.clone()),
                None,
                SSH_SEND,
            )
            .await;
        let _ = std::fs::remove_file(&bundle);
        let out =
            out.map_err(|e| Stop::Suspend(format!("lost {} while sending: {e}", host.name)))?;
        if !out.stdout.lines().any(|l| l.trim() == "LUCINA-OK") {
            return Err(Stop::Suspend(format!(
                "lost {} while sending: {}",
                host.name,
                why(&out)
            )));
        }
        let dir = format!("{}/{}", host.work_root.trim_end_matches('/'), job.id);
        self.update_job(&job.id, |j| {
            j.state = WorkState::Running;
            j.remote_dir = Some(dir);
        });
        Ok(())
    }

    /// gitleaks over a bare clone of the bundle: a clean scan or the reason nothing is sent.
    async fn scan(&self, bundle: &Path, run_dir: &Path, host: &str) -> Result<(), String> {
        let gitleaks = self.work().cfg.gitleaks.clone().ok_or_else(|| {
            format!("gitleaks was not found (LUCINA_AGENTD_GITLEAKS): not sent to {host}")
        })?;
        let scan = run_dir.join("scan.git");
        let _ = std::fs::remove_dir_all(&scan);
        let cloned = local(
            "git",
            &[
                "clone",
                "-q",
                "--bare",
                &bundle.display().to_string(),
                &scan.display().to_string(),
            ],
        )
        .await;
        if let Err(e) = cloned {
            return Err(format!(
                "cannot open the bundle for gitleaks: {e}: not sent to {host}"
            ));
        }
        let report = run_dir.join("gitleaks.json");
        let mut c = clean_command(&gitleaks);
        c.args(["git", "--no-banner", "--redact", "--exit-code", "1"])
            .arg("--report-path")
            .arg(&report)
            .arg(&scan)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let res = tokio::time::timeout(LOCAL_LIMIT, c.output()).await;
        let _ = std::fs::remove_dir_all(&scan);
        match res {
            Ok(Ok(o)) if o.status.success() => Ok(()),
            Ok(Ok(o)) if o.status.code() == Some(1) => Err(format!(
                "gitleaks found a secret in the bundle or could not scan it (see {}): not sent to {host}",
                report.display()
            )),
            Ok(Ok(o)) => Err(format!(
                "gitleaks failed ({}): {}: not sent to {host}",
                exit_text(o.status.code()),
                tail_chars(String::from_utf8_lossy(&o.stderr).trim(), 200)
            )),
            Ok(Err(e)) => Err(format!("cannot start gitleaks: {e}: not sent to {host}")),
            Err(_) => Err(format!("gitleaks did not finish: not sent to {host}")),
        }
    }

    /// The Qoder call on the host, the spec (with the shared guidelines first) on stdin; its
    /// exit code, or a lost host.
    async fn remote_run(&self, host: &Host, job: &WorkJob) -> Result<i32, Stop> {
        let spec = std::fs::read_to_string(&job.spec_path)
            .map_err(|e| Stop::Fail(format!("cannot read the spec: {e}")))?;
        let mut sent = match crate::guidelines::load(Path::new(&job.workspace)).await {
            crate::guidelines::Found::Text(text) => crate::guidelines::wrap(&text),
            _ => String::new(),
        };
        sent.push_str(&spec);
        let model = job
            .model
            .clone()
            .unwrap_or_else(|| hosts::qoder_model(None));
        let timeout = job.timeout_secs.unwrap_or(host.timeout_secs);
        self.update_job(&job.id, |j| {
            j.state = WorkState::Running;
            j.note = None;
        });
        let out = self
            .ssh(
                host,
                &hosts::run_cmd(host, &job.id, &model, timeout),
                Input::Bytes(sent.into_bytes()),
                None,
                Duration::from_secs(timeout) + SSH_GRACE,
            )
            .await
            .map_err(|e| Stop::Suspend(format!("lost {} mid-run: {e}", host.name)))?;
        hosts::parse_rc(&out.stdout)
            .ok_or_else(|| Stop::Suspend(format!("lost {} mid-run: {}", host.name, why(&out))))
    }

    /// Fetches what the run committed, decides its end like `lane` does, runs the verify on
    /// nezopt, and removes the run directory on the host after a clean fetch.
    async fn collect(&self, host: &Host, job: &WorkJob, rc: i32) -> Result<(), Stop> {
        let info = self.remote_info(host, &job.id).await?;
        let base = job.base_head.clone();
        let moved = info.head.as_ref().filter(|h| Some(*h) != base.as_ref());
        let mut notes = Vec::new();
        let mut fetched = true;
        if let Some(head) = moved {
            match self.fetch_back(host, job, head).await? {
                Ok(note) => notes.extend(note),
                Err(e) => {
                    fetched = false;
                    notes.push(e);
                }
            }
        }
        let mut state = if rc != 0 {
            notes.insert(0, format!("Qoder exited {rc} on {}", host.name));
            WorkState::Failed
        } else if info.dirty > 0 {
            notes.insert(
                0,
                format!(
                    "{} file(s) left uncommitted on {} in {}",
                    info.dirty,
                    host.name,
                    job.remote_dir.as_deref().unwrap_or_default()
                ),
            );
            WorkState::EndedDirty
        } else if moved.is_none() {
            WorkState::EndedEmpty
        } else {
            WorkState::Done
        };
        if !fetched && state == WorkState::Done {
            state = WorkState::Failed;
        }
        let mut verify = None;
        if state == WorkState::Done {
            if let Some(cmd) = &job.verify {
                let code = self.verify_here(job, cmd).await;
                verify = Some(code);
                state = if code == 0 {
                    WorkState::Verified
                } else {
                    WorkState::VerifyFailed
                };
            }
        }
        if fetched && info.dirty == 0 {
            let removed = self
                .ssh(
                    host,
                    &hosts::remove_cmd(host, &job.id),
                    Input::None,
                    None,
                    SSH_SHORT,
                )
                .await;
            if !removed.is_ok_and(|o| o.code == Some(0)) {
                notes.push(format!(
                    "could not remove {} on {}",
                    job.remote_dir.as_deref().unwrap_or_default(),
                    host.name
                ));
            }
        }
        let after = moved.cloned();
        let Some(out) = self.update_job(&job.id, |j| {
            j.state = state;
            j.final_lane = Some("qoder".into());
            j.dirty_files = info.dirty;
            j.after_head = after.clone();
            if let Some(code) = verify {
                j.verify_exit = Some(code);
                j.verify_head = after.clone().or_else(|| j.base_head.clone());
            }
            j.note = (!notes.is_empty()).then(|| notes.join("; "));
            j.note_from_lane = false;
            finish(j);
        }) else {
            return Ok(());
        };
        self.write_end_row(&out);
        Ok(())
    }

    /// Brings the commits after the base home: a bundle over ssh's stdout, fetched into the
    /// worktree and fast-forwarded onto its branch. The outer error is a lost host; the inner
    /// one a fetch that did not land; the inner `Ok` a note to keep.
    async fn fetch_back(
        &self,
        host: &Host,
        job: &WorkJob,
        head: &str,
    ) -> Result<Result<Option<String>, String>, Stop> {
        let Some(base) = &job.base_head else {
            return Ok(Err("the run has no base commit to bundle from".into()));
        };
        let file = self.work().cfg.dir.join(&job.id).join("back.bundle");
        let out = self
            .ssh(
                host,
                &hosts::bundle_cmd(host, &job.id, base, ""),
                Input::None,
                Some(file.as_path()),
                SSH_SEND,
            )
            .await
            .map_err(|e| Stop::Suspend(format!("lost {} while fetching: {e}", host.name)))?;
        if out.code != Some(0) {
            return Err(Stop::Suspend(format!(
                "lost {} while fetching: {}",
                host.name,
                why(&out)
            )));
        }
        let ws = job.workspace.as_str();
        let f = file.display().to_string();
        let fetched = local("git", &["-C", ws, "fetch", "-q", &f, "HEAD"]).await;
        let landed = match fetched {
            Err(e) => {
                return Ok(Err(format!(
                    "cannot fetch the bundle from {}: {e}",
                    host.name
                )))
            }
            Ok(()) => git_output(ws, &["rev-parse", "FETCH_HEAD"]).await,
        };
        if landed.as_deref() != Some(head) {
            return Ok(Err(format!(
                "the bundle from {} did not hold {head}",
                host.name
            )));
        }
        let _ = std::fs::remove_file(&file);
        if let Err(e) = local("git", &["-C", ws, "merge", "--ff-only", "-q", head]).await {
            let r = format!("refs/lucina/remote/{}", job.id);
            let _ = local("git", &["-C", ws, "update-ref", &r, head]).await;
            return Ok(Ok(Some(format!(
                "the worktree did not fast-forward to {head} ({e}): the commits are at {r}"
            ))));
        }
        Ok(Ok(None))
    }

    /// The verify of a remote run, on nezopt, under the fenced runner of the host table.
    async fn verify_here(&self, job: &WorkJob, cmd: &str) -> i32 {
        let runner = self.work().hosts.verify_runner.clone();
        let Some((first, rest)) = runner.split_first() else {
            return -1;
        };
        let out = |name: &str| {
            std::fs::File::create(self.work().cfg.dir.join(&job.id).join(name))
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::null())
        };
        let mut c = clean_command(first);
        c.args(rest)
            .args(["sh", "-c", cmd])
            .current_dir(&job.workspace)
            .stdin(Stdio::null())
            .stdout(out("verify.out"))
            .stderr(out("verify.err"));
        match tokio::time::timeout(VERIFY_LIMIT, c.status()).await {
            Ok(Ok(s)) => s.code().unwrap_or(-1),
            _ => -1,
        }
    }

    /// `lagent work resume`: a suspended run goes on, on its host (which must answer and have
    /// room) or, with `here`, on nezopt through `lane` from the head the worktree has after
    /// whatever could still be fetched.
    pub async fn work_resume(
        &self,
        id: &str,
        here: bool,
        _force: bool,
    ) -> Result<WorkJob, ManagerError> {
        let job = self.work_get(id)?;
        let name = match (&job.host, job.state) {
            (Some(h), WorkState::Suspended) => h.clone(),
            _ => {
                return Err(ManagerError::Invalid(format!(
                    "{id} is {}: only a suspended run on another host is resumed",
                    job.state.as_str()
                )))
            }
        };
        let host = self.work().hosts.get(&name).cloned().ok_or_else(|| {
            ManagerError::Invalid(format!("no host \"{name}\" in the host table any more"))
        })?;
        if here {
            return self.resume_here(job, &host).await;
        }
        let _placing = self.work().place.lock().await;
        if !self.probe_host(&host).await {
            return Err(ManagerError::Invalid(format!(
                "{name} offline: resume later, or resume --here to run it on nezopt"
            )));
        }
        let held = self.host_runs(&name);
        if held >= host.max_runs {
            return Err(ManagerError::Invalid(format!(
                "{name} busy ({held} of {} runs): resume later",
                host.max_runs
            )));
        }
        self.work()
            .launching
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.to_string());
        let out = self
            .update_job(id, |j| {
                j.state = WorkState::Running;
                j.note = Some(format!("resumed on {name}"));
                j.note_from_lane = false;
            })
            .ok_or_else(|| ManagerError::WorkNotFound(id.to_string()))?;
        self.spawn_remote(id.to_string(), host, true);
        Ok(out)
    }

    async fn resume_here(&self, job: WorkJob, host: &Host) -> Result<WorkJob, ManagerError> {
        let lane_bin = self.work_lane()?.to_path_buf();
        let scoped = self.start_scope().await?;
        let id = job.id.clone();
        // Whatever the run committed before it was cut off, when the host answers now.
        let mut note = format!("{} lost: ran on nezopt", host.name);
        if self.probe_host(host).await {
            if let Ok(info) = self.remote_info(host, &id).await {
                if let Some(head) = info
                    .head
                    .as_ref()
                    .filter(|h| Some(*h) != job.base_head.as_ref())
                {
                    if let Ok(Ok(_)) = self.fetch_back(host, &job, head).await {
                        note = format!("{} lost: ran on nezopt from {}", host.name, short(head));
                    }
                }
            }
        }
        let scope = if scoped {
            Some(scope_unit(&id).map_err(ManagerError::Invalid)?)
        } else {
            None
        };
        if let Some(run_id) = &job.run_id {
            // The run moves: its row says where it goes on.
            if let Err(e) = self.append_run_row(
                run_id,
                IdRow {
                    state: "started".into(),
                    where_: job.workspace.clone(),
                    result: note.clone(),
                    ..IdRow::default()
                },
            ) {
                tracing::error!(run = run_id, error = %e, "cannot write the run's id row");
            }
        }
        self.work()
            .launching
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone());
        let job = self
            .update_job(&id, |j| {
                j.host = None;
                j.state = WorkState::Starting;
                j.note = Some(note.clone());
                j.note_from_lane = false;
                j.ended_at = None;
                j.scope = scope.clone();
            })
            .ok_or_else(|| ManagerError::WorkNotFound(id.clone()))?;
        let run_dir = self.work().cfg.dir.join(&id);
        let manager = self.clone();
        let launched = job.clone();
        let handle = tokio::spawn(async move { manager.launch(lane_bin, launched, run_dir).await });
        handle
            .await
            .map_err(|e| ManagerError::Invalid(format!("the start did not finish: {e}")))
    }
}

/// The first twelve characters of a commit.
fn short(head: &str) -> &str {
    head.get(..12).unwrap_or(head)
}

fn exit_text(code: Option<i32>) -> String {
    code.map(|c| format!("exit {c}"))
        .unwrap_or_else(|| "a signal".into())
}

/// What an ssh call said when it did not end as it should.
fn why(out: &SshOut) -> String {
    match (out.code, out.stderr.is_empty()) {
        (Some(255), true) => "the connection broke (ssh exit 255)".into(),
        (code, true) => format!("ssh ended with {}", exit_text(code)),
        (code, false) => format!("ssh ended with {}: {}", exit_text(code), out.stderr),
    }
}

/// A local command with the cleared environment; Err: the tail of its stderr.
async fn local(program: &str, args: &[&str]) -> Result<(), String> {
    let mut c = clean_command(program);
    c.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    match tokio::time::timeout(LOCAL_LIMIT, c.output()).await {
        Ok(Ok(o)) if o.status.success() => Ok(()),
        Ok(Ok(o)) => Err(format!(
            "{} ({})",
            tail_chars(String::from_utf8_lossy(&o.stderr).trim(), 200),
            exit_text(o.status.code())
        )),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("it did not finish in time".into()),
    }
}

/// Runs `fut` on a task of its own: a panic in it comes back as an `Err` with its message, so
/// the end of a run (its state, `launching`) is always handled by the caller.
async fn caught<T: Send + 'static>(
    fut: impl std::future::Future<Output = T> + Send + 'static,
) -> Result<T, String> {
    Ok(fut.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_panic_in_the_run_is_an_error_and_not_a_lost_end() {
        assert_eq!(caught(async { 7 }).await, Ok(7));
        let e = caught(async {
            if std::hint::black_box(true) {
                panic!("boom");
            }
            1
        })
        .await
        .unwrap_err();
        assert!(e.contains("boom"), "{e}");
    }
}
