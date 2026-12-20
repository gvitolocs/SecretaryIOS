//! Work runs on another host (LA-C088): Qoder on the S20 phone or on surya, placed only when the
//! start asks for the host by name and the host answers its probe and has room.
//!
//! nezopt connects out; the host gets no key and never pulls. What goes there is a git bundle
//! of the run's pinned branch and the spec (the shared guidelines first), each scanned by
//! gitleaks before anything is sent (any finding, or a scanner that fails, and nothing goes).
//! What comes back is a bundle of that branch's new commits over ssh's stdout, fetched into the
//! nezopt worktree and landed only on the pinned branch. Verify, diffgate, review and merge
//! stay on nezopt. A run that loses the host is `suspended`, never failed: `lagent work resume`
//! picks it up on the host, or with `--here` on nezopt through `lane`.

use super::*;
use crate::hosts::{self, Host, RemoteExit, RemoteInfo};

/// How long the probe may take.
const PROBE_LIMIT: Duration = Duration::from_secs(2);
/// How often the poller probes the hosts for the board.
const PROBE_EVERY: Duration = Duration::from_secs(60);
/// How long the question about a host's tools may take.
const TOOLS_LIMIT: Duration = Duration::from_secs(15);
/// How long a short ssh call (info, remove) may take.
const SSH_SHORT: Duration = Duration::from_secs(120);
/// How long sending or fetching a bundle may take.
const SSH_SEND: Duration = Duration::from_secs(900);
/// What a run call gets over the run's own timeout before it counts as a lost host.
const SSH_GRACE: Duration = Duration::from_secs(300);
/// How long the verify of a remote run may take on nezopt when the host table names no
/// `verify_timeout_secs`.
const VERIFY_LIMIT: Duration = Duration::from_secs(3600);
/// How long `git bundle`, `git clone` and gitleaks may take on nezopt.
const LOCAL_LIMIT: Duration = Duration::from_secs(900);

/// A host's answer about the tools a remote run needs, and when it came.
#[derive(Debug, Clone)]
pub(in crate::manager) struct ToolsAnswer {
    answer: Result<(), String>,
    when: Instant,
}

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
    /// The runs the host holds now: unfinished and suspended ones.
    pub runs: u32,
    pub max_runs: u32,
    /// The host's last answer about its tools: `ok`, `lacks <tool>`, or why it gave none;
    /// `None` before it was asked.
    pub tools: Option<String>,
}

/// Why a remote run stopped before its end.
enum Stop {
    /// The host went away: the run is resumable.
    Suspend(String),
    /// Nothing more can be done for this run on the host.
    Fail(String),
}

/// How much stderr one ssh call may print.
const STDERR_CAP: u64 = 1 << 20;

/// Why an ssh call gave no answer.
enum SshFail {
    /// The connection, or ssh itself, failed: the host is unreachable until a later probe
    /// answers.
    Lost(String),
    /// The host printed more than a cap: nothing it says is taken.
    TooMuch(String),
}

impl SshFail {
    /// The stop it makes: a lost host suspends the run, a host that floods it fails it.
    fn stop(self, host: &str, what: &str) -> Stop {
        match self {
            SshFail::Lost(e) => Stop::Suspend(format!("lost {host} {what}: {e}")),
            SshFail::TooMuch(e) => Stop::Fail(format!("{host} printed too much {what}: {e}")),
        }
    }
}

/// What one ssh call gave: the exit code (`None` on a signal), stdout and the tail of stderr.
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
    /// No host was asked for, or the named host is the coordinator: run locally.
    Local,
    /// The host takes it, with the run's checked timeout.
    Host(Host, u64),
    /// A host was asked for and cannot take it: the run goes to the coordinator with this note.
    Fallback(String),
}

/// How the commits a run made came home.
enum Landing {
    /// The pinned branch has them, at this head (the fetched sha); `None`: nothing to bring.
    Landed(Option<String>),
    /// They are on nezopt, but not on the pinned branch: kept at a ref of their own.
    Kept(String),
    /// They are not on nezopt.
    Missing(String),
}

/// The runs that hold a place on a host: the unfinished ones, and the suspended ones, whose
/// Qoder may still be running there (agentd cannot tell until it asks the host).
fn holds_place(j: &WorkJob, host: &str) -> bool {
    j.host.as_deref() == Some(host) && (!j.state.is_terminal() || j.state == WorkState::Suspended)
}

/// The compare-and-set of a resume: the job must still be suspended on `host` at the moment
/// `next` changes it, under the one lock that guards the list, and, with `expect_resumes`, it
/// must be the run the caller read: no other resume took it up since (its `resumes` counts
/// them). A claim that takes counts one more.
fn claim_suspended(
    jobs: &mut [WorkJob],
    id: &str,
    host: &str,
    expect_resumes: Option<u32>,
    next: impl FnOnce(&mut WorkJob),
) -> Result<WorkJob, String> {
    let j = jobs
        .iter_mut()
        .find(|j| j.id == id)
        .ok_or_else(|| format!("no work job {id}"))?;
    if j.state != WorkState::Suspended || j.host.as_deref() != Some(host) {
        return Err(format!(
            "{id} is {}: only a suspended run on another host is resumed",
            j.state.as_str()
        ));
    }
    // Suspended again, but not the run the caller read: another resume took it in between.
    if expect_resumes.is_some_and(|n| n != j.resumes) {
        return Err(format!("{id}: the run changed meanwhile; try again"));
    }
    next(j);
    j.resumes = j.resumes.saturating_add(1);
    Ok(j.clone())
}

/// A file of the run's own directory that goes when this does, whatever path the code takes.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Lets go of the run's place in `launching` however the task that carries it ends, a panic
/// included.
struct Unlaunch {
    manager: Manager,
    id: String,
}

impl Drop for Unlaunch {
    fn drop(&mut self) {
        self.manager.work().unlaunch(&self.id);
    }
}

impl Manager {
    /// The host table's checks of a start that names a host: the host and the run's timeout,
    /// or the refusal. Nothing here asks the host anything.
    pub(in crate::manager) fn host_for_start(
        &self,
        name: &str,
        lane: Option<&str>,
        verify: Option<&str>,
        timeout: Option<u64>,
    ) -> Result<(Host, u64), ManagerError> {
        let host = match self.work().hosts.resolve(name) {
            Ok(crate::hosts::Target::Remote(h)) => h,
            Ok(crate::hosts::Target::Local) => {
                return Err(ManagerError::Invalid(format!(
                    "host \"{name}\" is the coordinator ({}) and runs locally",
                    self.work().hosts.coordinator()
                )));
            }
            Err(e) => {
                return Err(ManagerError::Invalid(format!(
                    "{e} (in {})",
                    self.work().cfg.hosts_file.display()
                )));
            }
        };
        if lane != Some("qoder") {
            return Err(ManagerError::Invalid(
                "a run on another host takes only the qoder lane (--lane qoder); name the coordinator to run any lane locally, or start an interactive session on that host".into(),
            ));
        }
        let timeout = hosts::check_timeout(timeout, &host).map_err(ManagerError::Invalid)?;
        if verify.is_some() && self.work().hosts.verify_runner.is_empty() {
            return Err(ManagerError::Invalid(format!(
                "the verify of a run on {name} runs on nezopt in the fence, and hosts.toml names no verify_runner: start it without --verify"
            )));
        }
        if self.work().cfg.ssh.is_none() {
            return Err(ManagerError::Invalid("no ssh on this host".into()));
        }
        Ok((host, timeout))
    }

    /// Where a start that names `host` goes: the probe, the host's tools (asked before the
    /// lock, by [`Manager::check_tools`]) and the count. A host that is down, lacks a tool or
    /// is full is a [`Placement::Fallback`]. The caller holds the placement lock until the job is
    /// saved.
    pub(in crate::manager) async fn place(
        &self,
        host: Host,
        timeout: u64,
        tools: Result<(), String>,
    ) -> Placement {
        let name = host.name.clone();
        let held = self.host_runs(&name, None);
        let here = self.work().hosts.coordinator().to_string();
        if !self.probe_host(&host).await {
            return Placement::Fallback(format!("{name} offline: ran on {here}"));
        }
        if let Err(why) = tools {
            return Placement::Fallback(format!("{name} {why}: ran on {here}"));
        }
        if held >= host.max_runs {
            return Placement::Fallback(format!(
                "{name} busy ({held} of {} runs): ran on {here}",
                host.max_runs
            ));
        }
        Placement::Host(host, timeout)
    }

    /// What a start knows about the host's tools: the poller's last answer while it is fresh.
    /// It never asks the host itself, so a host that hangs never holds up a start. No fresh
    /// answer is a refusal like a missing tool (the run goes to nezopt), and the host is asked
    /// in the background. `Err` is the end of the run's note (`lacks sha256sum`).
    pub(in crate::manager) fn tools_for_start(&self, host: &Host) -> Result<(), String> {
        match self.fresh_tools(&host.name) {
            Some(answer) => answer,
            None => {
                // Only a host that answered its last probe is asked; for one that did not, the
                // placement says it is offline.
                let online = self
                    .work()
                    .probes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&host.name)
                    .is_some_and(|p| p.online);
                if online {
                    self.refresh_tools(host);
                }
                Err("has not said yet whether it has the tools a run needs".into())
            }
        }
    }

    /// The host's last answer while it is believed: an ok one for an hour, one that is not for
    /// five minutes (`tools_ttl`), so a host that loses or gains a tool is noticed.
    fn fresh_tools(&self, name: &str) -> Option<Result<(), String>> {
        let (ok_ttl, bad_ttl) = self.work().tools_ttl;
        let tools = self.work().tools.lock().unwrap_or_else(|p| p.into_inner());
        let a = tools.get(name)?;
        let ttl = if a.answer.is_ok() { ok_ttl } else { bad_ttl };
        (a.when.elapsed() < ttl).then(|| a.answer.clone())
    }

    /// Whether the poller should ask again: no answer yet, or one past half its life, so a
    /// host that keeps answering ok never has a moment with no fresh answer.
    fn tools_due(&self, name: &str) -> bool {
        let (ok_ttl, bad_ttl) = self.work().tools_ttl;
        let tools = self.work().tools.lock().unwrap_or_else(|p| p.into_inner());
        tools.get(name).is_none_or(|a| {
            let ttl = if a.answer.is_ok() { ok_ttl } else { bad_ttl };
            a.when.elapsed() >= ttl / 2
        })
    }

    /// Asks the host about its tools on a task of its own, at most one question at a time per
    /// host, and keeps the answer, ok or not, with its time.
    pub(in crate::manager) fn refresh_tools(&self, host: &Host) {
        let fresh = self
            .work()
            .tools_asking
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(host.name.clone());
        if !fresh || self.work().cfg.ssh.is_none() {
            if fresh {
                self.work()
                    .tools_asking
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&host.name);
            }
            return;
        }
        let (m, host) = (self.clone(), host.clone());
        tokio::spawn(async move {
            let answer = m.ask_tools(&host).await;
            m.work()
                .tools
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(
                    host.name.clone(),
                    ToolsAnswer {
                        answer,
                        when: Instant::now(),
                    },
                );
            m.work()
                .tools_asking
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&host.name);
        });
    }

    /// The question itself: whether the host has `timeout` (with `-k`), `sha256sum` and `wc`,
    /// in [`TOOLS_LIMIT`] at most.
    async fn ask_tools(&self, host: &Host) -> Result<(), String> {
        let out = self
            .ssh(host, &hosts::tools_cmd(), Input::None, None, TOOLS_LIMIT)
            .await;
        match out.ok().and_then(|o| hosts::parse_tools(&o.stdout)) {
            Some(missing) if missing.is_empty() => Ok(()),
            Some(missing) => Err(format!("lacks {}", missing.join(", "))),
            None => Err("did not answer the check for its tools".into()),
        }
    }

    /// The runs that hold a place on the host ([`holds_place`]), leaving `except` out.
    fn host_runs(&self, name: &str, except: Option<&str>) -> u32 {
        self.work()
            .jobs()
            .iter()
            .filter(|j| holds_place(j, name) && Some(j.id.as_str()) != except)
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

    /// Probes every host whose last probe is older than [`PROBE_EVERY`], and asks the ones that
    /// answer about their tools when that answer is due (the poller's tick).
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
        // The tools of every host that answers its probe, asked again when the answer is old:
        // on a task of its own, so neither this tick nor a start waits for a host that hangs.
        let online: Vec<Host> = {
            let probes = self.work().probes.lock().unwrap_or_else(|p| p.into_inner());
            self.work()
                .hosts
                .hosts
                .iter()
                .filter(|h| probes.get(&h.name).is_some_and(|p| p.online))
                .cloned()
                .collect()
        };
        for h in online {
            if self.tools_due(&h.name) {
                self.refresh_tools(&h);
            }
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
                    runs: self.host_runs(&h.name, None),
                    max_runs: h.max_runs,
                    tools: self
                        .work()
                        .tools
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get(&h.name)
                        .map(|a| match &a.answer {
                            Ok(()) => "ok".to_string(),
                            Err(why) => why.clone(),
                        }),
                }
            })
            .collect()
    }

    /// Starts the task that carries a placed run to its end. The id is in `launching` until
    /// the task ends, so the poller never asks `lane` about it; the run itself goes on a task of
    /// its own, so a panic in it is an end like any other (the run is suspended: its Qoder may
    /// still be running on the host) and the id leaves `launching` whatever happens.
    pub(in crate::manager) fn spawn_remote(&self, id: String, host: Host, resume: bool) {
        let manager = self.clone();
        tokio::spawn(async move {
            let unlaunch = Unlaunch {
                manager: manager.clone(),
                id: id.clone(),
            };
            let run = {
                let (m, id, host) = (manager.clone(), id.clone(), host.clone());
                async move { m.drive(&id, &host, resume).await }
            };
            let out = match caught(run).await {
                Ok(out) => out,
                Err(why) => Err(Stop::Suspend(format!(
                    "the task that carried the run on {} failed ({why}): resume it",
                    host.name
                ))),
            };
            match out {
                Ok(()) => {}
                Err(Stop::Suspend(note)) => {
                    tracing::warn!(job = %id, host = %host.name, "{note}");
                    // Out of `launching` before the run is suspended: a resume can claim it only
                    // once its id is free for the resume's own place there.
                    drop(unlaunch);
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

    /// [`claim_suspended`] on the stored list, saved when it took.
    /// The run's place in `launching`, then [`claim_suspended`] on the stored list, saved when
    /// it took. A claim that does not take gives back only a place this call took itself: a
    /// resume that lost the race to another finds the id already there (the winner's), and
    /// taking it out would hand the winner's run to the poller, which follows it through `lane`,
    /// calls it lost, and frees its place on the host for a run too many.
    pub(super) fn claim_launch(
        &self,
        id: &str,
        host: &str,
        expect_resumes: Option<u32>,
        next: impl FnOnce(&mut WorkJob),
    ) -> Result<WorkJob, ManagerError> {
        let mine = self
            .work()
            .launching
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.to_string());
        let mut jobs = self.work().jobs();
        match claim_suspended(&mut jobs, id, host, expect_resumes, next) {
            Ok(out) => {
                self.work().persist(&jobs);
                Ok(out)
            }
            Err(e) => {
                drop(jobs);
                if mine {
                    self.work().unlaunch(id);
                }
                Err(ManagerError::Invalid(e))
            }
        }
    }

    async fn drive(&self, id: &str, host: &Host, resume: bool) -> Result<(), Stop> {
        let job = self
            .stored_job(id)
            .ok_or_else(|| Stop::Fail("the job is gone".into()))?;
        if resume {
            let info = self.remote_info(host, &job).await?;
            if info.ws {
                let rc = match info.exit {
                    RemoteExit::Code(rc) => rc,
                    RemoteExit::Running => {
                        return Err(Stop::Suspend(format!(
                            "Qoder is still running on {}: resume again later",
                            host.name
                        )))
                    }
                    RemoteExit::Never => {
                        let spec = self.prepare_spec(host, &job).await?;
                        self.remote_run(host, &job, spec).await?
                    }
                };
                return self.collect(host, &job, rc).await;
            }
            // The clone never got there: start over from the send.
        }
        // The spec is scanned before the bundle goes: nothing leaves when either has a secret.
        let spec = self.prepare_spec(host, &job).await?;
        self.send_bundle(host, &job).await?;
        let rc = self.remote_run(host, &job, spec).await?;
        self.collect(host, &job, rc).await
    }

    /// One ssh call to the host: `cmd` under the host's shell prefix. The child has the
    /// cleared environment of every agentd child, and the agent socket is taken off it by name
    /// too: with `-a` and `ForwardAgent=no` in [`hosts::ssh_args`], no key of nezopt's can be
    /// used on the host's behalf. What the host prints is capped: a bundle written to
    /// `stdout_to` at the cap given with it, anything kept in memory at [`hosts::MAX_OUTPUT_BYTES`],
    /// stderr at [`STDERR_CAP`]; past a cap the call ends with [`SshFail::TooMuch`].
    async fn ssh(
        &self,
        host: &Host,
        cmd: &str,
        input: Input,
        stdout_to: Option<(&Path, u64)>,
        limit: Duration,
    ) -> Result<SshOut, SshFail> {
        use tokio::io::AsyncWriteExt;
        let lost = SshFail::Lost;
        let bin = self
            .work()
            .cfg
            .ssh
            .clone()
            .ok_or_else(|| lost("no ssh on this host".into()))?;
        let mut c = clean_command(&bin);
        c.env_remove("SSH_AUTH_SOCK")
            .args(hosts::ssh_args(host))
            .arg(hosts::remote_line(host, cmd));
        let mut bytes = None;
        match input {
            Input::None => {
                c.stdin(Stdio::null());
            }
            Input::File(p) => {
                let f = std::fs::File::open(&p)
                    .map_err(|e| lost(format!("cannot open {}: {e}", p.display())))?;
                c.stdin(Stdio::from(f));
            }
            Input::Bytes(b) => {
                c.stdin(Stdio::piped());
                bytes = Some(b);
            }
        }
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c
            .spawn()
            .map_err(|e| lost(format!("cannot start ssh: {e}")))?;
        if let (Some(b), Some(mut stdin)) = (bytes, child.stdin.take()) {
            tokio::spawn(async move {
                let _ = stdin.write_all(&b).await;
                let _ = stdin.shutdown().await;
            });
        }
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(lost("ssh gave no output pipes".into()));
        };
        let mut kept = Vec::new();
        let mut errs = Vec::new();
        let work = async {
            let out = async {
                match stdout_to {
                    Some((p, cap)) => {
                        let mut f = tokio::fs::File::create(p)
                            .await
                            .map_err(|e| lost(format!("cannot write {}: {e}", p.display())))?;
                        read_capped(stdout, &mut f, cap)
                            .await
                            .map_err(SshFail::TooMuch)?;
                        f.flush().await.map_err(|e| lost(e.to_string()))
                    }
                    None => read_capped(stdout, &mut kept, hosts::MAX_OUTPUT_BYTES)
                        .await
                        .map(|_| ())
                        .map_err(SshFail::TooMuch),
                }
            };
            let err = async {
                read_capped(stderr, &mut errs, STDERR_CAP)
                    .await
                    .map_err(SshFail::TooMuch)
            };
            let (o, e) = tokio::join!(out, err);
            o?;
            e?;
            child.wait().await.map_err(|e| lost(format!("ssh: {e}")))
        };
        // On an error or the timeout the child is dropped, and killed with it.
        let status = tokio::time::timeout(limit, work)
            .await
            .map_err(|_| lost(format!("ssh to {} did not answer in time", host.name)))??;
        Ok(SshOut {
            code: status.code(),
            stdout: String::from_utf8_lossy(&kept).to_string(),
            stderr: tail_chars(String::from_utf8_lossy(&errs).trim(), 300),
        })
    }

    /// What the run directory on the host holds, its pinned branch's head included; a call
    /// that does not end with the marker is a lost host.
    async fn remote_info(&self, host: &Host, job: &WorkJob) -> Result<RemoteInfo, Stop> {
        let branch = job.branch.as_deref().unwrap_or_default();
        let out = self
            .ssh(
                host,
                &hosts::info_cmd(host, &job.id, branch),
                Input::None,
                None,
                SSH_SHORT,
            )
            .await
            .map_err(|e| e.stop(&host.name, "while asking for the run"))?;
        hosts::parse_info(&out.stdout).ok_or_else(|| {
            Stop::Suspend(format!(
                "lost {} while asking for the run: {}",
                host.name,
                why(&out)
            ))
        })
    }

    /// The run's own directory on nezopt: the only place its files go. A job without one is
    /// refused rather than written anywhere else.
    fn run_dir(&self, job: &WorkJob) -> Result<PathBuf, Stop> {
        let dir = self.work().cfg.dir.join(&job.id);
        std::fs::create_dir_all(&dir)
            .map_err(|e| Stop::Fail(format!("cannot make {}: {e}", dir.display())))?;
        Ok(dir)
    }

    /// The exact bytes the host's Qoder gets on stdin (the shared guidelines, then the spec),
    /// scanned by gitleaks as they are: a finding or a scanner that fails, and nothing goes.
    async fn prepare_spec(&self, host: &Host, job: &WorkJob) -> Result<Vec<u8>, Stop> {
        let spec = std::fs::read_to_string(&job.spec_path)
            .map_err(|e| Stop::Fail(format!("cannot read the spec: {e}")))?;
        let mut sent = match crate::guidelines::load(Path::new(&job.workspace)).await {
            crate::guidelines::Found::Text(text) => crate::guidelines::wrap(&text),
            _ => String::new(),
        };
        sent.push_str(&spec);
        let bytes = sent.into_bytes();
        let run_dir = self.run_dir(job)?;
        let file = run_dir.join("sent-spec.md");
        std::fs::write(&file, &bytes)
            .map_err(|e| Stop::Fail(format!("cannot write {}: {e}", file.display())))?;
        self.gitleaks(
            "dir",
            &file,
            &run_dir.join("gitleaks-spec.json"),
            "the spec",
            &host.name,
        )
        .await
        .map_err(Stop::Fail)?;
        Ok(bytes)
    }

    /// Bundles the pinned branch, scans the bundle, and sends it to a fresh clone on the host.
    async fn send_bundle(&self, host: &Host, job: &WorkJob) -> Result<(), Stop> {
        let branch = job
            .branch
            .clone()
            .ok_or_else(|| Stop::Fail("the run has no pinned branch: nothing to send".into()))?;
        let run_dir = self.run_dir(job)?;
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
        let scanned = self.scan_bundle(&bundle, &run_dir, &host.name).await;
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
        let out = out.map_err(|e| e.stop(&host.name, "while sending"))?;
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

    /// gitleaks over a bare clone of the bundle.
    async fn scan_bundle(&self, bundle: &Path, run_dir: &Path, host: &str) -> Result<(), String> {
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
        let res = self
            .gitleaks(
                "git",
                &scan,
                &run_dir.join("gitleaks.json"),
                "the bundle",
                host,
            )
            .await;
        let _ = std::fs::remove_dir_all(&scan);
        res
    }

    /// One gitleaks scan (`git` over a repository, `dir` over a file): a clean scan or the
    /// reason nothing is sent. Every answer but a clean exit 0 refuses.
    async fn gitleaks(
        &self,
        mode: &str,
        target: &Path,
        report: &Path,
        what: &str,
        host: &str,
    ) -> Result<(), String> {
        let gitleaks = self.work().cfg.gitleaks.clone().ok_or_else(|| {
            format!(
                "gitleaks was not found (LUCINA_AGENTD_GITLEAKS): {what} was not sent to {host}"
            )
        })?;
        let mut c = clean_command(&gitleaks);
        c.args([mode, "--no-banner", "--redact", "--exit-code", "1"])
            .arg("--report-path")
            .arg(report)
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        match tokio::time::timeout(LOCAL_LIMIT, c.output()).await {
            Ok(Ok(o)) if o.status.success() => Ok(()),
            Ok(Ok(o)) if o.status.code() == Some(1) => Err(format!(
                "gitleaks found a secret in {what} or could not scan it (see {}): not sent to {host}",
                report.display()
            )),
            Ok(Ok(o)) => Err(format!(
                "gitleaks failed on {what} ({}): {}: not sent to {host}",
                exit_text(o.status.code()),
                tail_chars(String::from_utf8_lossy(&o.stderr).trim(), 200)
            )),
            Ok(Err(e)) => Err(format!(
                "cannot start gitleaks on {what}: {e}: not sent to {host}"
            )),
            Err(_) => Err(format!(
                "gitleaks did not finish on {what}: not sent to {host}"
            )),
        }
    }

    /// The Qoder call on the host with `spec` (the scanned bytes) on stdin; its exit code, or a
    /// lost host.
    async fn remote_run(&self, host: &Host, job: &WorkJob, spec: Vec<u8>) -> Result<i32, Stop> {
        let model = job
            .model
            .clone()
            .unwrap_or_else(|| hosts::qoder_model(None));
        let timeout = hosts::check_timeout(job.timeout_secs, host).map_err(Stop::Fail)?;
        self.update_job(&job.id, |j| {
            j.state = WorkState::Running;
            j.note = None;
        });
        let out = self
            .ssh(
                host,
                &hosts::run_cmd(host, &job.id, &model, timeout),
                Input::Bytes(spec),
                None,
                Duration::from_secs(timeout).saturating_add(SSH_GRACE),
            )
            .await
            .map_err(|e| match e {
                // A host that floods the run call may still be running its Qoder: the run is
                // resumable, not failed, as for a host that went away.
                SshFail::TooMuch(e) => Stop::Suspend(format!(
                    "{} printed too much mid-run ({e}); its Qoder may still be running: resume it",
                    host.name
                )),
                e => e.stop(&host.name, "mid-run"),
            })?;
        hosts::parse_rc(&out.stdout)
            .ok_or_else(|| Stop::Suspend(format!("lost {} mid-run: {}", host.name, why(&out))))
    }

    /// Fetches what the run committed on its pinned branch, decides its end like `lane` does,
    /// runs the verify on nezopt only for commits that landed on that branch, and removes the
    /// run directory on the host after a clean landing. The job is read again first: what the
    /// send wrote on it (the remote directory) is part of what the end says.
    async fn collect(&self, host: &Host, job: &WorkJob, rc: i32) -> Result<(), Stop> {
        let job = &self.stored_job(&job.id).unwrap_or_else(|| job.clone());
        let info = self.remote_info(host, job).await?;
        let pinned = job.branch.clone().unwrap_or_default();
        let base = job.base_head.clone();
        let moved = info.head.as_ref().filter(|h| Some(*h) != base.as_ref());
        // A clone that left the pinned branch may hold work nowhere this run brings back.
        let left_branch = info.ws && info.branch.as_deref() != Some(pinned.as_str());
        let remote_dir = job.remote_dir.clone().unwrap_or_default();
        let mut notes = Vec::new();
        let landing = match moved {
            Some(head) => self.fetch_back(host, job, head).await?,
            None => Landing::Landed(None),
        };
        let mut state = if rc != 0 {
            notes.push(format!("Qoder exited {rc} on {}", host.name));
            WorkState::Failed
        } else if info.dirty > 0 || left_branch {
            if info.dirty > 0 {
                notes.push(format!(
                    "{} file(s) left uncommitted on {}",
                    info.dirty, host.name
                ));
            }
            if left_branch {
                notes.push(format!(
                    "the clone on {} is not on {pinned} any more",
                    host.name
                ));
            }
            WorkState::EndedDirty
        } else if moved.is_none() {
            WorkState::EndedEmpty
        } else {
            WorkState::Done
        };
        // The head the run ends at: only one that is on the pinned branch on nezopt.
        let (landed, after) = match landing {
            Landing::Landed(sha) => (true, sha),
            Landing::Kept(n) | Landing::Missing(n) => {
                notes.push(n);
                // Commits that are not on the pinned branch are never a finished run.
                if state == WorkState::Done {
                    state = WorkState::Failed;
                }
                (false, None)
            }
        };
        let mut verify = None;
        if state == WorkState::Done && landed {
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
        if landed && info.dirty == 0 && !left_branch {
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
                notes.push(format!("could not remove {remote_dir} on {}", host.name));
            }
        } else {
            notes.push(format!("the remote directory stays: {remote_dir}"));
        }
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

    /// Brings the pinned branch's commits after the base home. The host writes the bundle to a
    /// file and says its size and sha256; a second call streams it after a `LUCINA-BEGIN` line,
    /// and nezopt takes exactly those bytes and checks the sum, so nothing a login profile prints
    /// gets into it. A bundle over 2 GiB is refused. It is fetched with no tags and every
    /// object checked, then fast-forwarded onto the pinned branch only when the worktree has
    /// that branch checked out. Anything else keeps the commits at `refs/lucina/remote/<id>`
    /// and says so. The error is a lost host (or one that flooded a call).
    async fn fetch_back(&self, host: &Host, job: &WorkJob, head: &str) -> Result<Landing, Stop> {
        let (Some(base), Some(branch)) = (&job.base_head, &job.branch) else {
            return Ok(Landing::Missing(
                "the run has no base commit or pinned branch to fetch on".into(),
            ));
        };
        let run_dir = self.run_dir(job)?;
        let made = self
            .ssh(
                host,
                &hosts::bundle_cmd(host, &job.id, base, branch),
                Input::None,
                None,
                SSH_SEND,
            )
            .await
            .map_err(|e| e.stop(&host.name, "while bundling"))?;
        let Some((size, sha)) = hosts::parse_bundle_header(&made.stdout) else {
            return Ok(Landing::Missing(format!(
                "{} did not bundle the commits, or the bundle is over 2 GiB ({})",
                host.name,
                why(&made)
            )));
        };
        // The stream and the bundle taken out of it go on every path: a cut, a timeout, a stream
        // that runs on past its announced size, a bad sum, a fetch that does not land.
        let raw = RemoveOnDrop(run_dir.join("back.stream"));
        let file = RemoveOnDrop(run_dir.join("back.bundle"));
        let streamed = self
            .ssh(
                host,
                &hosts::stream_cmd(host, &job.id),
                Input::None,
                Some((raw.0.as_path(), hosts::stream_cap(size))),
                SSH_SEND,
            )
            .await;
        let out = match streamed {
            Ok(out) => out,
            Err(SshFail::TooMuch(e)) => {
                return Ok(Landing::Missing(format!(
                    "the bundle from {} was too big (it said {size} bytes): {e}",
                    host.name
                )));
            }
            Err(e) => return Err(e.stop(&host.name, "while fetching")),
        };
        if out.code != Some(0) {
            return Err(Stop::Suspend(format!(
                "lost {} while fetching: {}",
                host.name,
                why(&out)
            )));
        }
        let unframed = hosts::unframe(&raw.0, &file.0, size, &sha);
        drop(raw);
        if let Err(e) = unframed {
            return Ok(Landing::Missing(format!(
                "the bundle from {}: {e}",
                host.name
            )));
        }
        let ws = job.workspace.as_str();
        let f = file.0.display().to_string();
        let r = format!("refs/heads/{branch}");
        let fetched = local(
            "git",
            &[
                "-c",
                "transfer.fsckObjects=true",
                "-c",
                "fetch.fsckObjects=true",
                "-C",
                ws,
                "fetch",
                "--no-tags",
                "-q",
                &f,
                &r,
            ],
        )
        .await;
        drop(file);
        if let Err(e) = fetched {
            return Ok(Landing::Missing(format!(
                "cannot fetch the bundle from {}: {e}",
                host.name
            )));
        }
        let Some(sha) = git_output(ws, &["rev-parse", "FETCH_HEAD"])
            .await
            .filter(|s| s == head)
        else {
            return Ok(Landing::Missing(format!(
                "the bundle from {} did not hold {head}",
                host.name
            )));
        };
        let keep = format!("refs/lucina/remote/{}", job.id);
        let checked_out = git_output(ws, &["symbolic-ref", "-q", "--short", "HEAD"]).await;
        if checked_out.as_deref() == Some(branch.as_str()) {
            let merged = local("git", &["-C", ws, "merge", "--ff-only", "-q", &sha]).await;
            let on_branch = git_output(ws, &["rev-parse", &r]).await;
            if merged.is_ok() && on_branch.as_deref() == Some(sha.as_str()) {
                return Ok(Landing::Landed(Some(sha)));
            }
        }
        let _ = local("git", &["-C", ws, "update-ref", &keep, &sha]).await;
        Ok(Landing::Kept(format!(
            "the commits did not land on {branch} (the worktree has {} checked out or cannot fast-forward): they are at {keep}",
            checked_out.as_deref().unwrap_or("no branch")
        )))
    }

    /// The verify of a remote run, on nezopt, under the fenced runner of the host table.
    async fn verify_here(&self, job: &WorkJob, cmd: &str) -> i32 {
        let runner = self.work().hosts.verify_runner.clone();
        let Some((first, rest)) = runner.split_first() else {
            return -1;
        };
        let Ok(run_dir) = self.run_dir(job) else {
            return -1;
        };
        let out = |name: &str| std::fs::File::create(run_dir.join(name)).map(Stdio::from);
        let (Ok(stdout), Ok(stderr)) = (out("verify.out"), out("verify.err")) else {
            return -1;
        };
        // GNU timeout gives the command a process group of its own and signals all of it: at
        // the limit `sh -c` and everything it started get TERM, and KILL 10 s later. The wait
        // here is only the backstop for a runner that never ends.
        let secs = self
            .work()
            .hosts
            .verify_timeout_secs
            .unwrap_or(VERIFY_LIMIT.as_secs());
        let mut c = clean_command(first);
        c.args(rest)
            .args(["timeout", "-k", "10", &secs.to_string(), "sh", "-c", cmd])
            .current_dir(&job.workspace)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        let backstop = Duration::from_secs(secs).saturating_add(Duration::from_secs(60));
        match tokio::time::timeout(backstop, c.status()).await {
            Ok(Ok(s)) => s.code().unwrap_or(-1),
            _ => -1,
        }
    }

    /// `lagent work resume`: a suspended run goes on, on its host (which must answer and have
    /// room) or, with `here`, on nezopt through `lane` from the head the worktree has after
    /// whatever could still be fetched. The change of state is one compare-and-set on the stored
    /// list ([`claim_suspended`]): a run is taken up once. The placement lock is held only around
    /// the count and that compare-and-set, never across an ssh call that is not a probe, so a
    /// slow host never holds up a start on another run.
    pub async fn work_resume(
        &self,
        id: &str,
        here: bool,
        force: bool,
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
        // A host that left the table can still give its run back to nezopt.
        let host = self.work().hosts.get(&name).cloned();
        if here {
            return self.resume_here(job, &name, host, force).await;
        }
        let host = host.ok_or_else(|| {
            ManagerError::Invalid(format!(
                "no host \"{name}\" in the host table any more: resume --here to run it on {}",
                self.work().hosts.coordinator()
            ))
        })?;
        let claimed = {
            let _placing = self.work().place.lock().await;
            if !self.probe_host(&host).await {
                return Err(ManagerError::Invalid(format!(
                    "{name} offline: resume later, or resume --here to run it on {}",
                    self.work().hosts.coordinator()
                )));
            }
            let held = self.host_runs(&name, Some(id));
            if held >= host.max_runs {
                return Err(ManagerError::Invalid(format!(
                    "{name} busy ({held} of {} runs): resume later",
                    host.max_runs
                )));
            }
            self.claim_launch(id, &name, Some(job.resumes), |j| {
                j.state = WorkState::Running;
                j.note = Some(format!("resumed on {name}"));
                j.note_from_lane = false;
            })?
        };
        self.spawn_remote(id.to_string(), host, true);
        Ok(claimed)
    }

    /// The `--here` half of [`Manager::work_resume`]. The host is asked first, with no lock held:
    /// one that says its Qoder is still running refuses it unless `force` (two writers on one
    /// brief is what a resume must not make). A host that is not in the table, or does not
    /// answer, is not asked at all: the run goes on as lost and unreachable. Then the
    /// compare-and-set under the placement lock, which is let go of before anything slow.
    async fn resume_here(
        &self,
        job: WorkJob,
        name: &str,
        host: Option<Host>,
        force: bool,
    ) -> Result<WorkJob, ManagerError> {
        let lane_bin = self.work_lane()?.to_path_buf();
        let scoped = self.start_scope().await?;
        let id = job.id.clone();
        let host = match host {
            Some(h) if self.probe_host(&h).await => Some(h),
            _ => None,
        };
        let info = match &host {
            Some(h) => self.remote_info(h, &job).await.ok(),
            None => None,
        };
        if info.as_ref().is_some_and(|i| i.exit == RemoteExit::Running) && !force {
            return Err(ManagerError::Invalid(format!(
                "Qoder is still running on {name} for {id}: resume --here later, or with --force"
            )));
        }
        let scope = if scoped {
            Some(scope_unit(&id).map_err(ManagerError::Invalid)?)
        } else {
            None
        };
        let here = self.work().hosts.coordinator().to_string();
        let mut note = match &info {
            Some(_) => format!("{name} lost: ran on {here}"),
            None => format!(
                "{name} lost and unreachable: ran on {here}; what it committed since stays there"
            ),
        };
        let claimed = {
            let _placing = self.work().place.lock().await;
            self.claim_launch(&id, name, Some(job.resumes), |j| {
                j.host = None;
                j.state = WorkState::Starting;
                j.note = Some(note.clone());
                j.note_from_lane = false;
                j.ended_at = None;
                j.scope = scope.clone();
            })
        };
        let mut job = claimed?;
        // Whatever the run committed before it was cut off, when the host answered.
        if let (Some(h), Some(head)) = (
            &host,
            info.as_ref()
                .and_then(|i| i.head.as_ref())
                .filter(|h| Some(*h) != job.base_head.as_ref()),
        ) {
            note = match self.fetch_back(h, &job, head).await {
                Ok(Landing::Landed(_)) => {
                    format!("{name} lost: ran on {here} from {}", short(head))
                }
                Ok(Landing::Kept(n)) | Ok(Landing::Missing(n)) => format!("{note}; {n}"),
                Err(Stop::Suspend(n)) | Err(Stop::Fail(n)) => format!("{note}; {n}"),
            };
            if let Some(j) = self.update_job(&id, |j| j.note = Some(note.clone())) {
                job = j;
            }
        }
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
        let run_dir = self.work().cfg.dir.join(&id);
        let manager = self.clone();
        let launched = job.clone();
        let handle = tokio::spawn(async move { manager.launch(lane_bin, launched, run_dir).await });
        match handle.await {
            Ok(out) => Ok(out),
            Err(e) => {
                self.work().unlaunch(&id);
                Err(ManagerError::Invalid(format!(
                    "the start did not finish: {e}"
                )))
            }
        }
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

/// Copies `r` into `w`, refusing past `cap` bytes; the bytes copied.
async fn read_capped(
    mut r: impl tokio::io::AsyncRead + Unpin,
    mut w: impl tokio::io::AsyncWrite + Unpin,
    cap: u64,
) -> Result<u64, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = vec![0u8; 1 << 16];
    let mut total = 0u64;
    loop {
        let n = r.read(&mut buf).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(total);
        }
        total = total.saturating_add(n as u64);
        if total > cap {
            return Err(format!("more than {cap} bytes"));
        }
        w.write_all(&buf[..n]).await.map_err(|e| e.to_string())?;
    }
}

/// Runs `fut` on a task of its own: a panic in it comes back as an `Err` with its message, so
/// the end of a run (its state, `launching`) is always handled by the caller.
async fn caught<T: Send + 'static>(
    fut: impl std::future::Future<Output = T> + Send + 'static,
) -> Result<T, String> {
    match tokio::spawn(fut).await {
        Ok(v) => Ok(v),
        Err(e) if e.is_panic() => {
            let p = e.into_panic();
            Err(p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic".into()))
        }
        Err(e) => Err(e.to_string()),
    }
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

    #[tokio::test]
    async fn output_past_its_cap_is_refused() {
        let mut out = Vec::new();
        assert_eq!(read_capped(&b"0123456789"[..], &mut out, 10).await, Ok(10));
        assert_eq!(out, b"0123456789");
        let mut out = Vec::new();
        let e = read_capped(&b"0123456789x"[..], &mut out, 10)
            .await
            .unwrap_err();
        assert!(e.contains("10"), "{e}");
    }

    fn suspended(id: &str, host: &str) -> WorkJob {
        WorkJob {
            id: id.into(),
            host: Some(host.into()),
            state: WorkState::Suspended,
            ..WorkJob::default()
        }
    }

    #[test]
    fn a_resume_takes_a_run_up_once() {
        let mut jobs = vec![suspended("a", "s20")];
        let first = claim_suspended(&mut jobs, "a", "s20", None, |j| {
            j.state = WorkState::Running
        });
        assert_eq!(first.unwrap().state, WorkState::Running);
        // The second, on the same list, finds the run no longer suspended and changes nothing.
        let second = claim_suspended(&mut jobs, "a", "s20", None, |j| {
            j.state = WorkState::Starting
        });
        assert!(second.unwrap_err().contains("running"));
        assert_eq!(jobs[0].state, WorkState::Running);
        // Nor is a run on another host, or one that is not there, taken.
        let mut jobs = vec![suspended("a", "surya")];
        assert!(claim_suspended(&mut jobs, "a", "s20", None, |_| {}).is_err());
        assert!(claim_suspended(&mut jobs, "b", "surya", None, |_| {}).is_err());
    }

    #[test]
    fn a_resume_that_read_the_run_before_another_took_it_is_refused() {
        let mut jobs = vec![suspended("a", "s20")];
        // Another resume takes the run up, and it loses its host again: suspended once more.
        claim_suspended(&mut jobs, "a", "s20", Some(0), |j| {
            j.state = WorkState::Running
        })
        .unwrap();
        assert_eq!(jobs[0].resumes, 1);
        jobs[0].state = WorkState::Suspended;
        // The resume that read it before all that does not act on what it read.
        let e = claim_suspended(&mut jobs, "a", "s20", Some(0), |_| {}).unwrap_err();
        assert!(e.contains("the run changed meanwhile; try again"), "{e}");
        assert!(claim_suspended(&mut jobs, "a", "s20", Some(1), |_| {}).is_ok());
    }

    #[test]
    fn suspended_runs_hold_their_place_and_ended_ones_do_not() {
        let mut j = suspended("a", "s20");
        assert!(holds_place(&j, "s20"));
        assert!(!holds_place(&j, "surya"));
        for (state, holds) in [
            (WorkState::Starting, true),
            (WorkState::Running, true),
            (WorkState::Done, false),
            (WorkState::Failed, false),
            (WorkState::EndedDirty, false),
        ] {
            j.state = state;
            assert_eq!(holds_place(&j, "s20"), holds, "{state:?}");
        }
        j.host = None;
        j.state = WorkState::Running;
        assert!(!holds_place(&j, "s20"));
    }
}
