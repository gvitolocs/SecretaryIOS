//! Work runs on another host (LA-C088): Qoder on the S20 phone or on surya, placed only when the
//! start asks for the host by name and the host answers its probe and has room.
//!
//! nezopt connects out; the host gets no key and never pulls. What goes there is a git bundle
//! of the run's pinned branch and the spec (the shared guidelines first), each scanned by
//! gitleaks before anything is sent (any finding, or a scanner that fails, and nothing goes).
//! What comes back is a bundle of that branch's new commits over ssh's stdout, fetched into the
//! nezopt worktree and kept at `refs/lucina/remote/<job>` before it is judged: gitleaks over the
//! range that is new, then the owner's own `diffgate`, both asked while the branch still points
//! where the owner left it, and only after both say yes is the pinned branch fast-forwarded (a
//! refusal, or a check that cannot answer, keeps the commits and fails the run). Verify, review and
//! merge stay on nezopt. A run that loses the host is `suspended`, never failed: `lagent work
//! resume` picks it up on the host, or with `--here` on nezopt through `lane`.

use super::*;
use crate::hosts::{self, Host, RemoteExit, RemoteInfo};

/// How long the probe may take.
const PROBE_LIMIT: Duration = Duration::from_secs(2);
/// How often the poller probes the hosts for the board.
const PROBE_EVERY: Duration = Duration::from_secs(60);
/// How long the question about a host's tools may take.
const TOOLS_LIMIT: Duration = Duration::from_secs(15);
/// How long the question about its free room may take. It is asked while the placement lock is
/// held, so a host that will not answer has to stop being asked soon: `df` of a mounted directory
/// answers in a moment or the machine is in trouble.
const SPACE_LIMIT: Duration = Duration::from_secs(10);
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
/// How long the owner's gate may take over commits that came back. The gate takes the whole
/// range a host was asked to work on, so it is slower than a single file check; past this it is
/// out of the way, and the run has kept its commits rather than merged unchecked ones.
const GATE_LIMIT: Duration = Duration::from_secs(600);
/// How long a suspended run keeps its place on a host. Its Qoder may still be running there and
/// agentd cannot tell without asking, but a run nobody takes up again is somebody else's slot on
/// a machine that is not the coordinator's, kept for ever.
pub(in crate::manager) const SUSPENDED_SLOT_TTL: Duration = Duration::from_secs(24 * 3600);
/// How old a terminal run's directory on a host has to be before the sweep removes it: a day, so
/// the owner can still look at what the host left after a run that ended dirty or refused.
const SWEEP_IDLE: Duration = Duration::from_secs(24 * 3600);
/// How often one host is swept. The sweep is a `find` over the work root: no reason to ask twice
/// an hour.
const SWEEP_EVERY: Duration = Duration::from_secs(3600);
/// What `LUCINA_AGENTD_WORK_MIN_FREE_KIB` defaults to: room for a clone, a bundle and a build.
pub(in crate::manager) const MIN_FREE_KIB: u64 = 2 * 1024 * 1024;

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

/// The runs that hold a place on a host: the unfinished ones, and the suspended ones younger than
/// [`SUSPENDED_SLOT_TTL`]. A suspended run's Qoder may still be working there, so its place is
/// kept; one nobody takes up again within a day is left to the sweep, and its slot is someone
/// else's. A suspend that carries no end time at all keeps its place: an age that cannot be read
/// is never old enough to throw away a run that may still be on the host.
fn holds_place(j: &WorkJob, host: &str) -> bool {
    if j.host.as_deref() != Some(host) {
        return false;
    }
    if !j.state.is_terminal() {
        return true;
    }
    j.state == WorkState::Suspended
        && age_secs(j.ended_at.as_deref().unwrap_or(&j.created_at))
            .is_none_or(|age| age < SUSPENDED_SLOT_TTL.as_secs() as i64)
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
    /// lock, by [`Manager::check_tools`]), the room its work root has and the count. A host that
    /// is down, lacks a tool, has no room or is full is a [`Placement::Fallback`]. The caller
    /// holds the placement lock until the job is saved.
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
        // Room is asked last: it is the one part of the placement that costs the host a call, and
        // a host that cannot take the run anyway need not be asked for its disk.
        if let Err(why) = self.host_room(&host).await {
            return Placement::Fallback(format!("{name} {why}: ran on {here}"));
        }
        Placement::Host(host, timeout)
    }

    /// Whether the host's work root has the room a run needs: a bundle, a clone, and whatever
    /// `cargo` writes under it. Asking is one short call, and no answer is no room — a host that
    /// will not say is a host whose disk agentd cannot trust. `min_free_kib` of 0 turns the check
    /// off (`LUCINA_AGENTD_WORK_MIN_FREE_KIB`).
    async fn host_room(&self, host: &Host) -> Result<(), String> {
        let need = self.work().min_free_kib;
        if need == 0 {
            return Ok(());
        }
        let out = self
            .ssh(
                host,
                &hosts::space_cmd(host),
                Input::None,
                None,
                SPACE_LIMIT,
            )
            .await
            .map_err(|_| {
                format!(
                    "did not answer the check for its free space in {}",
                    host.work_root
                )
            })?;
        match hosts::parse_space(&out.stdout) {
            Some(free) if free >= need => Ok(()),
            Some(free) => Err(format!(
                "has {} KiB free in {}, less than the {} KiB a run needs",
                free, host.work_root, need
            )),
            None => Err(format!(
                "did not say what is free in its work root {}: {}",
                host.work_root,
                why(&out)
            )),
        }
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
    /// host, and keeps the answer, ok or not, with its time. `None` from [`Manager::ask_tools`]
    /// is no answer at all: the old one is dropped rather than kept and believed, because a
    /// connection that broke says nothing about what the host has.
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
            let mut tools = m.work().tools.lock().unwrap_or_else(|p| p.into_inner());
            match answer {
                Some(answer) => {
                    tools.insert(
                        host.name.clone(),
                        ToolsAnswer {
                            answer,
                            when: Instant::now(),
                        },
                    );
                }
                None => {
                    tools.remove(&host.name);
                }
            }
            drop(tools);
            m.work()
                .tools_asking
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&host.name);
        });
    }

    /// The question itself: whether the host has `timeout` (with `-k`), `sha256sum`, `wc`, `git`
    /// and `qodercli`, in [`TOOLS_LIMIT`] at most. `None` when the call never reached the host:
    /// no verdict to keep, and asking again in a moment is right.
    async fn ask_tools(&self, host: &Host) -> Option<Result<(), String>> {
        let out = match self
            .ssh(host, &hosts::tools_cmd(), Input::None, None, TOOLS_LIMIT)
            .await
        {
            Ok(out) => out,
            Err(SshFail::Lost(e)) => {
                tracing::debug!(host = %host.name, error = %e, "the host did not answer the tool check");
                return None;
            }
            // A host that floods this call said something, and it was not an answer: that is the
            // verdict, and it is kept like one.
            Err(SshFail::TooMuch(_)) => {
                return Some(Err("printed too much for the check of its tools".into()));
            }
        };
        Some(match hosts::parse_tools(&out.stdout) {
            Some(missing) if missing.is_empty() => Ok(()),
            Some(missing) => Err(format!("lacks {}", missing.join(", "))),
            None => Err("did not answer the check for its tools".into()),
        })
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

    /// Probes every host whose last probe is older than [`PROBE_EVERY`] — all of them at once, so
    /// a host that answers slowly does not push the next one's probe past the tick — and asks
    /// the ones that answer about their tools when that answer is due. Then the sweep of what the
    /// hosts hold.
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
        // One connect per host, at the same time: each is capped by PROBE_LIMIT, and asking them
        // one after another would make the tick as slow as the sum of every host there is.
        futures_util::future::join_all(due.iter().map(|h| self.probe_host(h))).await;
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
        self.sweep_remote_dirs().await;
    }

    /// Removes the run directories of every online host that no live job holds and that nothing
    /// wrote to for [`SWEEP_IDLE`] (at most once an hour per host): a host is somebody's machine,
    /// and agentd's leftovers on it are its business until they are a day old. What went is
    /// logged; a host that does not finish its own removal is asked again the next hour.
    async fn sweep_remote_dirs(&self) {
        let hosts: Vec<Host> = self
            .work()
            .hosts
            .hosts
            .iter()
            .filter(|h| !h.local)
            .cloned()
            .collect();
        for host in hosts {
            let last = self
                .work()
                .swept
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&host.name)
                .cloned();
            if last.is_some_and(|t| t.elapsed() < SWEEP_EVERY) {
                continue;
            }
            let online = self
                .work()
                .probes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&host.name)
                .is_some_and(|p| p.online);
            if !online || self.work().cfg.ssh.is_none() {
                continue;
            }
            // When this host was last swept, whether or not it answered: a host that is asked and
            // does not reply is not asked again for another hour either.
            self.work()
                .swept
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(host.name.clone(), Instant::now());
            let keep: Vec<String> = self
                .work()
                .jobs()
                .iter()
                .filter(|j| holds_place(j, &host.name))
                .map(|j| j.id.clone())
                .collect();
            let out = self
                .ssh(
                    &host,
                    &hosts::gc_cmd(&host, SWEEP_IDLE.as_secs() / 60, &keep),
                    Input::None,
                    None,
                    TOOLS_LIMIT,
                )
                .await;
            match out.ok().and_then(|o| hosts::parse_gc(&o.stdout)) {
                Some(gone) if !gone.is_empty() => {
                    tracing::info!(host = %host.name, removed = ?gone, "swept the run directories on the host");
                }
                Some(_) => {}
                // A host that did not finish its sweep, or answered `find` with noise: its
                // directories stay, which is the safe way to be wrong.
                None => {
                    tracing::debug!(host = %host.name, "the host did not finish its sweep");
                }
            }
        }
    }

    /// What the host still holds for a run that agentd restarted without: the run directory is
    /// asked, and a run whose clone is not there any more has nothing left to resume. Nothing is
    /// landed or collected here: a run that ended while agentd was down keeps its commits at the
    /// host until `lagent work resume` brings them back, so that the person who asks for it is
    /// the one whose branch they move to.
    pub(in crate::manager) async fn reconcile_hosts(&self) {
        let ask: Vec<(String, String, Host)> = {
            let jobs = self.work().jobs();
            jobs.iter()
                .filter(|j| j.state == WorkState::Suspended)
                .filter_map(|j| {
                    let name = j.host.clone()?;
                    let host = self.work().hosts.get(&name)?.clone();
                    Some((j.id.clone(), name, host))
                })
                .collect()
        };
        for (id, name, host) in ask {
            let online = hosts::probe(&host.probe, PROBE_LIMIT).await;
            if !online {
                continue;
            }
            let job = match self.stored_job(&id) {
                Some(j) => j,
                None => continue,
            };
            let info = match self.remote_info(&host, &job).await {
                Ok(i) => i,
                Err(_) => continue,
            };
            if info.ws {
                // Still there, running or not: resumable, and its place on the host is real.
                continue;
            }
            // A run that never got its clone has nothing for the host to have lost: resuming it
            // starts over from the send, which is what the send's own half-done state is for.
            if job.remote_dir.is_none() {
                continue;
            }
            let note =
                format!("{name} has no {id} directory to resume: the run ended with agentd down");
            tracing::warn!(job = %id, host = %name, "{note}");
            if let Some(out) = self.update_job(&id, |j| {
                if j.state != WorkState::Suspended {
                    return;
                }
                j.state = WorkState::Lost;
                j.note = Some(note.clone());
                j.note_from_lane = false;
                j.ended_at = Some(now_iso());
            }) {
                self.write_end_row(&out);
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
                        // When the run went quiet, not when it ended: a suspended run owes no end
                        // row to the id store (`run_state_for` says nothing of it), and without
                        // this there is no way to tell a run that lost its host an hour ago from
                        // one that lost it last week — the place it holds on that machine is
                        // worth [`SUSPENDED_SLOT_TTL`], no more.
                        j.ended_at.get_or_insert_with(now_iso);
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
                        )));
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
        let report = run_dir.join("gitleaks-spec.json");
        self.run_gitleaks(
            gitleaks_args("dir", &file, &report, None, None, None),
            &report,
            "the spec",
            &format!("not sent to {}", host.name),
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
        let scanned = self
            .scan_bundle(
                &bundle,
                &run_dir,
                &branch,
                None,
                &format!("not sent to {}", host.name),
            )
            .await;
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

    /// gitleaks over a bare clone of the bundle, by the rules the repository being sent carries.
    ///
    /// `base_sha` is the commit the run started from, and it means everything up to it was
    /// already looked at: a head that is still the base has nothing new to scan, and a range
    /// that is only scanned once is a range that is scanned properly. No base is the whole
    /// history, which is what sending a bundle is.
    ///
    /// `outcome` is what a refusal costs (`not sent to s20`), said in every message.
    async fn scan_bundle(
        &self,
        bundle: &Path,
        run_dir: &Path,
        branch: &str,
        base_sha: Option<&str>,
        outcome: &str,
    ) -> Result<(), String> {
        let scan = run_dir.join("scan.git");
        let _ = std::fs::remove_dir_all(&scan);
        let cloned = local(
            "git",
            &[
                "clone",
                "-q",
                "--bare",
                "-b",
                branch,
                &bundle.display().to_string(),
                &scan.display().to_string(),
            ],
        )
        .await;
        if let Err(e) = cloned {
            return Err(format!(
                "cannot open the bundle for gitleaks: {e}: {outcome}"
            ));
        }
        let where_ = scan.display().to_string();
        // A bundle of `refs/heads/<branch>` has no `HEAD` symref of its own unless cloned with
        // `-b <branch>`, so query the bundled branch ref explicitly when reading `.gitleaks.toml`
        // and `.gitleaksignore` (LA-C167).
        let tip = format!("refs/heads/{branch}");
        let head = git_output(&where_, &["rev-parse", &tip]).await;
        // A base the history does not contain makes "since the base" meaningless: the whole
        // thing is new to this machine, and the whole thing is looked at.
        let ancestor = match base_sha {
            Some(b) => local(
                "git",
                &["-C", &where_, "merge-base", "--is-ancestor", b, &tip],
            )
            .await
            .is_ok(),
            None => false,
        };
        let range = match new_only(base_sha, head.as_deref(), ancestor) {
            NewOnly::Nothing => {
                let _ = std::fs::remove_dir_all(&scan);
                return Ok(());
            }
            NewOnly::Range(r) => Some(r),
            NewOnly::Everything => None,
        };
        // The rules come from the head of what is being sent: that repository is the owner's, and
        // a scan that ignores what it says about its own fixtures is a scan that gets argued
        // with, every run, until it is switched off.
        let (cfg, ignore) = self.scan_rules(&where_, run_dir, &tip).await;
        let res = self
            .run_gitleaks(
                gitleaks_args(
                    "git",
                    &scan,
                    &run_dir.join("gitleaks.json"),
                    cfg.as_ref().map(|c| c.0.as_path()),
                    ignore.as_ref().map(|c| c.0.as_path()),
                    range.as_deref(),
                ),
                &run_dir.join("gitleaks.json"),
                "the bundle",
                outcome,
            )
            .await;
        let _ = std::fs::remove_dir_all(&scan);
        res
    }

    /// gitleaks over the commits a host sent back, before the owner's branch is moved and before
    /// they are kept: work that carries a secret is not made permanent first and refused after.
    ///
    /// They are scanned where they are — in `ws`, which the fetch just put them in — over the
    /// range that is new. A second bundle clone is not an option: a bundle of `base..head` holds
    /// its own commits and names `base` as something the reader already has, and a repository
    /// that has never seen it cannot open it.
    ///
    /// The rules are read from `base`, the commit the owner started the run from: what the worker
    /// added is not allowed to write the rules that judge it.
    async fn scan_incoming(
        &self,
        ws: &str,
        run_dir: &Path,
        base: &str,
        sha: &str,
        outcome: &str,
    ) -> Result<(), String> {
        let report = run_dir.join("gitleaks-back.json");
        let (cfg, ignore) = self.scan_rules(ws, run_dir, base).await;
        self.run_gitleaks(
            gitleaks_args(
                "git",
                Path::new(ws),
                &report,
                cfg.as_ref().map(|c| c.0.as_path()),
                ignore.as_ref().map(|c| c.0.as_path()),
                Some(&format!("{base}..{sha}")),
            ),
            &report,
            "the commits the host sent back",
            outcome,
        )
        .await
    }

    /// The project's own gitleaks files — `.gitleaks.toml` and `.gitleaksignore` at commit `from`
    /// of the repository at `repo` — copied into the run's directory, where the scan is pointed
    /// at them and where they go again when it is done (the guard takes them back on every path,
    /// a panic included). `None` is a repository that carries no such file, or will not say what
    /// it holds: the default rules are then the ones used, which is the stricter answer.
    async fn scan_rules(
        &self,
        repo: &str,
        run_dir: &Path,
        from: &str,
    ) -> (Option<RemoveOnDrop>, Option<RemoveOnDrop>) {
        async fn extract(
            repo: &str,
            run_dir: &Path,
            from: &str,
            name: &str,
        ) -> Option<RemoveOnDrop> {
            let text = git_output(repo, &["show", &format!("{from}:{name}")]).await?;
            let path = run_dir.join(name);
            std::fs::write(&path, format!("{text}\n")).ok()?;
            Some(RemoveOnDrop(path))
        }
        (
            extract(repo, run_dir, from, ".gitleaks.toml").await,
            extract(repo, run_dir, from, ".gitleaksignore").await,
        )
    }

    /// One gitleaks run: the arguments it was built with, the report it writes, what was scanned
    /// and what refusing costs. Only a clean exit 0 lets the bytes go on; a finding, any other
    /// code, a crash, no binary and a scan that never ends are all the same answer. The note
    /// counts what was found and names the files: a report can hold the secret itself, and a
    /// secret repeated in a note reaches the board, the CLI and the id row, which is where a
    /// secret must not go.
    async fn run_gitleaks(
        &self,
        args: Vec<String>,
        report: &Path,
        what: &str,
        outcome: &str,
    ) -> Result<(), String> {
        let gitleaks = self.work().cfg.gitleaks.clone().ok_or_else(|| {
            format!("gitleaks was not found (LUCINA_AGENTD_GITLEAKS): {what}: {outcome}")
        })?;
        let mut c = clean_command(&gitleaks);
        c.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        match tokio::time::timeout(LOCAL_LIMIT, c.output()).await {
            Ok(Ok(o)) if o.status.success() => Ok(()),
            Ok(Ok(o)) if o.status.code() == Some(1) => Err(format!(
                "gitleaks refused {what} ({}): {outcome}",
                scan_summary(report)
            )),
            Ok(Ok(o)) => Err(format!(
                "gitleaks failed on {what} ({}): {outcome}",
                exit_text(o.status.code())
            )),
            Ok(Err(e)) => Err(format!("cannot start gitleaks on {what}: {e}: {outcome}")),
            Err(_) => Err(format!("gitleaks did not finish on {what}: {outcome}")),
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

    /// Nezopt's own look at the workspace a remote run lands in: the pinned branch's commit and how
    /// many files are uncommitted in this worktree. These are the facts the end of a run is judged
    /// on, and what a host says about its own clone is not a substitute for them: a machine agentd
    /// does not control can report whatever it likes about itself, and the one repository whose
    /// state must not be taken on trust is the owner's. `None` head is a branch that is not there,
    /// or a repository that will not say: a worktree agentd cannot read adds no dirty files, but a
    /// branch it cannot read is never the branch a landing was made on.
    async fn local_worktree(&self, ws: &str, branch: &str) -> (Option<String>, u64) {
        let r = format!("refs/heads/{branch}");
        let head = git_output(ws, &["rev-parse", "-q", "--verify", &r]).await;
        let dirty = git_output(ws, &["status", "--porcelain"])
            .await
            .map(|l| l.lines().count() as u64)
            .unwrap_or(0);
        (head, dirty)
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
        // A3: what the host said about its own clone is no evidence about the repository the owner
        // works in, and a run cannot be called finished because a machine agentd does not control
        // reported itself clean. So after the fetch nezopt looks at its own worktree: the pinned
        // branch has to hold the commits the landing claims, and files dirty here end the run
        // dirty however tidy the host's answer was. Both can only make the end worse, never better.
        let (here_head, here_dirty) = self.local_worktree(&job.workspace, &pinned).await;
        let spoofed = landed
            && after
                .as_deref()
                .is_some_and(|sha| here_head.as_deref() != Some(sha));
        let (landed, after) = if spoofed {
            notes.push(format!(
                "{pinned} on nezopt is at {} and not at the commits fetched from {name}: they are kept, not landed",
                here_head.as_deref().unwrap_or("no commit"),
                name = host.name
            ));
            (false, None)
        } else {
            (landed, after)
        };
        if state == WorkState::Done && here_dirty > 0 {
            notes.push(format!("{here_dirty} file(s) left uncommitted on nezopt"));
            state = WorkState::EndedDirty;
        }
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
        if landed && info.dirty == 0 && here_dirty == 0 && !left_branch {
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
            j.dirty_files = info.dirty.max(here_dirty);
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
    /// gets into it. A bundle over 2 GiB is refused. It is fetched with no tags and every object
    /// checked, kept at `refs/lucina/remote/<id>` first, then scanned and gated over the new range,
    /// and only then fast-forwarded onto the pinned branch — which happens only when the worktree
    /// has that branch checked out. A scan or a gate that says no, or cannot answer, leaves the
    /// commits at the ref and does not touch the branch. The error is a lost host (or one that
    /// flooded a call).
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
        if let Err(e) = fetched {
            drop(file);
            return Ok(Landing::Missing(format!(
                "cannot fetch the bundle from {}: {e}",
                host.name
            )));
        }
        let Some(sha) = git_output(ws, &["rev-parse", "FETCH_HEAD"])
            .await
            .filter(|s| s == head)
        else {
            drop(file);
            return Ok(Landing::Missing(format!(
                "the bundle from {} did not hold {head}",
                host.name
            )));
        };
        // The commits are made durable before anything is decided about them. A refusal below is a
        // refusal of the merge, not of the work: an hour spent on a brief on another machine is
        // not thrown away because the branch it was meant for said no, and
        // `refs/lucina/remote/<id>` is where the owner finds it afterwards.
        let keep = format!("refs/lucina/remote/{}", job.id);
        if local("git", &["-C", ws, "update-ref", &keep, &sha])
            .await
            .is_err()
        {
            drop(file);
            return Ok(Landing::Missing(format!(
                "cannot keep the commits from {} at {keep}",
                host.name
            )));
        }
        // The bundle is the last copy of bytes nobody has looked at, and the objects it holds are
        // in the repository now: it goes before the scanning, not after.
        drop(file);
        // Nothing is merged before it has been looked at. The scanner that guarded the way out
        // guards the way back as well, over the range that is new, and the owner's own gate sits
        // on top of it. Both are asked while the branch still points where the owner left it,
        // because a fast-forward is not something a later "no" can take back off their branch.
        let refused = format!("they stay at {keep} and are not merged");
        if let Err(why) = self.scan_incoming(ws, &run_dir, base, &sha, &refused).await {
            tracing::warn!(job = %job.id, host = %host.name, "the scan refused what came back: {why}");
            return Ok(Landing::Kept(why));
        }
        if let Err(why) = self.diffgate_in(&host.name, ws, base, &sha, &run_dir).await {
            tracing::warn!(job = %job.id, host = %host.name, "diffgate refused what came back: {why}");
            return Ok(Landing::Kept(why));
        }
        let checked_out = git_output(ws, &["symbolic-ref", "-q", "--short", "HEAD"]).await;
        if checked_out.as_deref() == Some(branch.as_str()) {
            let merged = local("git", &["-C", ws, "merge", "--ff-only", "-q", &sha]).await;
            let on_branch = git_output(ws, &["rev-parse", &r]).await;
            if merged.is_ok() && on_branch.as_deref() == Some(sha.as_str()) {
                return Ok(Landing::Landed(Some(sha)));
            }
        }
        Ok(Landing::Kept(format!(
            "the commits did not land on {branch} (the worktree has {} checked out or cannot fast-forward): they are at {keep}",
            checked_out.as_deref().unwrap_or("no branch")
        )))
    }

    /// The owner's own gate over the commits a host sent back, before the branch moves:
    /// `diffgate --repo <ws> --range <base>..<sha> --json` — the range that is new and nothing
    /// else, so a worker cannot be judged against commits it was never given. Only a clean exit 0
    /// lets the merge happen: a refusal, any other code, a crash and a gate that never ends are
    /// all kept commits and a failed run. No gate installed asks nothing, which is the same answer
    /// the local gate gives: whether the machine has the tool in `~/.local/bin` is not a verdict
    /// about the work, and a missing tool must not quietly make landings depend on it.
    async fn diffgate_in(
        &self,
        host_name: &str,
        ws: &str,
        base: &str,
        sha: &str,
        run_dir: &Path,
    ) -> Result<(), String> {
        let kept = "they are kept and not merged onto the owner's branch";
        let Some(diffgate) = self.inner.options.gate.diffgate.clone() else {
            return Ok(());
        };
        let range = format!("{base}..{sha}");
        let mut c = clean_command(&diffgate);
        c.args(["--repo", ws, "--range", &range, "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match tokio::time::timeout(GATE_LIMIT, c.output()).await {
            Ok(Ok(o)) if o.status.success() => Ok(()),
            Ok(Ok(o)) => {
                let _ = std::fs::write(run_dir.join("diffgate.out"), &o.stdout);
                let _ = std::fs::write(run_dir.join("diffgate.err"), &o.stderr);
                let said = gate_summary(&o.stdout)
                    .map(|s| format!("{s}: "))
                    .unwrap_or_default();
                Err(format!(
                    "diffgate refused the commits from {host_name} ({said}{}): {kept}",
                    exit_text(o.status.code())
                ))
            }
            Ok(Err(e)) => Err(format!(
                "diffgate could not be started on the commits from {host_name}: {e}: {kept}"
            )),
            Err(_) => Err(format!(
                "diffgate did not finish on the commits from {host_name}: {kept}"
            )),
        }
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
                )));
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
    /// compare-and-set under the placement lock, which is let go of before anything slow, and the
    /// job comes back with its new host while the start on nezopt goes on in its own task.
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
        // A15: the resume answers as soon as the run is moved, the way a start on a host does.
        // `lane run` detaches what it starts, but starting it is still a child process, and a
        // machine that is busy (or a `systemd-run` that takes its time) must not hold up the caller
        // who asked: `launch` writes the job's end, its id row and its place in `launching` itself.
        // The guard is for the task that dies with the start half-made: the id goes back to the
        // poller either way, and a job nobody is carrying is said so on the job rather than left
        // hanging in `starting`, where the poller would not touch it.
        tokio::spawn(async move {
            let unlaunch = Unlaunch {
                manager: manager.clone(),
                id: id.clone(),
            };
            let carrier = manager.clone();
            let run = async move { carrier.launch(lane_bin, launched, run_dir).await };
            if let Err(why) = caught(run).await {
                tracing::error!(job = %id, "the local half of the resume failed ({why})");
                manager.update_job(&id, |j| {
                    if !j.state.is_terminal() {
                        j.state = WorkState::Failed;
                        j.note = Some(format!("the start did not finish: {why}"));
                        j.note_from_lane = false;
                        j.ended_at = Some(now_iso());
                    }
                });
            }
            drop(unlaunch);
        });
        Ok(job)
    }
}

/// The first twelve characters of a commit.
fn short(head: &str) -> &str {
    head.get(..12).unwrap_or(head)
}

/// What part of a scanned repository a run added, given the commit it started from: `Nothing`
/// when the head is still that commit (nothing new was scanned on the way out either), `Range`
/// when the base really is in this history, and `Everything` when there is no base or the base is
/// not an ancestor of the head — the safe answer for a history agentd cannot place.
#[derive(Debug, PartialEq, Eq)]
enum NewOnly {
    Nothing,
    Range(String),
    Everything,
}

fn new_only(base: Option<&str>, head: Option<&str>, ancestor: bool) -> NewOnly {
    match (base, head) {
        (Some(b), Some(h)) if b == h => NewOnly::Nothing,
        (Some(b), Some(_)) if ancestor => NewOnly::Range(format!("{b}..HEAD")),
        _ => NewOnly::Everything,
    }
}

/// The command line of one gitleaks scan: the mode, the flags that make a finding an exit 1 and
/// keep the values out of the report, where the report goes, the project's own rules and the
/// range to look at when it is not the whole history, and the target last (gitleaks reads the
/// free argument there).
fn gitleaks_args(
    mode: &str,
    target: &Path,
    report: &Path,
    cfg: Option<&Path>,
    ignore: Option<&Path>,
    range: Option<&str>,
) -> Vec<String> {
    let mut a: Vec<String> = vec![
        mode.to_string(),
        "--no-banner".into(),
        "--redact".into(),
        "--exit-code".into(),
        "1".into(),
        "--report-path".into(),
        report.display().to_string(),
    ];
    if let Some(c) = cfg {
        a.push("--config".into());
        a.push(c.display().to_string());
    }
    if let Some(i) = ignore {
        a.push("--gitleaks-ignore-path".into());
        a.push(i.display().to_string());
    }
    if let Some(r) = range {
        a.push(format!("--log-opts={r}"));
    }
    a.push(target.display().to_string());
    a
}

/// What a gitleaks report says, in as many words as are safe to say: how many findings and in
/// which files. The report's own text can carry the secret (`Secret`, `Match`, `Line`), so it is
/// read for its counts and its paths and nothing else, and the file itself stays in the run's
/// directory on nezopt for the owner to open.
fn scan_summary(report: &Path) -> String {
    const MOST: usize = 6;
    let text = std::fs::read_to_string(report).unwrap_or_default();
    let empty: Vec<Value> = Vec::new();
    let items = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or(empty);
    let mut files: Vec<String> = Vec::new();
    for it in &items {
        if let Some(f) = it.get("File").and_then(Value::as_str) {
            if !files.iter().any(|x| x == f) {
                files.push(f.to_string());
            }
        }
    }
    let where_ = if files.is_empty() {
        String::new()
    } else {
        let shown = files.len().min(MOST);
        let more = files.len() - shown;
        format!(
            " in {}{}",
            files[..shown].join(", "),
            if more > 0 {
                format!(" (+{more} more)")
            } else {
                String::new()
            }
        )
    };
    format!(
        "{} finding(s){where_}; the values are not repeated here, the report is at {}",
        items.len(),
        report.display()
    )
}

/// The first refusal rules diffgate's report names, so a note says which gate said no without
/// carrying any of the diff it looked at. `None` is a report that does not read.
fn gate_summary(out: &[u8]) -> Option<String> {
    let line = String::from_utf8_lossy(out)
        .lines()
        .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok())?;
    let refusals = line.get("refusals")?.as_array()?;
    let mut rules: Vec<String> = Vec::new();
    for r in refusals {
        let rule = r
            .get("rule")
            .and_then(Value::as_str)
            .unwrap_or("a rule")
            .to_string();
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    Some(format!(
        "{} refusal(s){}",
        refusals.len(),
        if rules.is_empty() {
            String::new()
        } else {
            format!(" ({})", rules.join(", "))
        }
    ))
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

    #[test]
    fn a_suspended_run_holds_its_place_for_a_day_and_not_for_longer() {
        let stamp = |hours: i64| (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339();
        let mut j = suspended("a", "s20");
        // Its Qoder may still be running there: a run that lost its host an hour ago keeps its
        // place, and so does one that lost it the day before.
        for hours in [0, 1, 23] {
            j.ended_at = Some(stamp(hours));
            assert!(holds_place(&j, "s20"), "{hours} hours");
        }
        // A day is as long as a run nobody takes up gets to keep somebody else's slot.
        for hours in [25, 80] {
            j.ended_at = Some(stamp(hours));
            assert!(!holds_place(&j, "s20"), "{hours} hours");
        }
        // A suspended run written before the stamp existed is aged from when it started; one that
        // says nothing at all keeps its place, since the reconciliation after a restart is what
        // decides whether the host still holds it.
        j.ended_at = None;
        j.created_at = stamp(80);
        assert!(!holds_place(&j, "s20"));
        j.created_at = String::new();
        assert!(holds_place(&j, "s20"));
        // A run that ended for good gives its place up at once, however fresh it is.
        j.state = WorkState::Failed;
        j.created_at = stamp(0);
        assert!(!holds_place(&j, "s20"));
    }

    #[test]
    fn only_what_the_run_added_is_scanned() {
        // The head still being the base is nothing new: not even the redundant history scan.
        assert_eq!(new_only(Some("b"), Some("b"), true), NewOnly::Nothing);
        assert_eq!(
            new_only(Some("b"), Some("h"), true),
            NewOnly::Range("b..HEAD".into())
        );
        // A base this history does not contain is no boundary, and no base means the whole thing.
        assert_eq!(new_only(Some("b"), Some("h"), false), NewOnly::Everything);
        assert_eq!(new_only(None, Some("h"), true), NewOnly::Everything);
        // A head the repository will not name is scanned whole rather than not at all.
        assert_eq!(new_only(Some("b"), None, true), NewOnly::Everything);
    }

    #[test]
    fn the_scan_line_refuses_and_leaves_the_values_out() {
        let report = Path::new("/run/gitleaks.json");
        let plain = gitleaks_args("git", Path::new("/run/scan.git"), report, None, None, None);
        assert_eq!(plain[0], "git");
        assert_eq!(plain.last().map(String::as_str), Some("/run/scan.git"));
        // A finding is an exit 1, so a scan that found something cannot end well by accident, and
        // `--redact` keeps the value out of the report the note is read from.
        assert!(plain
            .windows(2)
            .any(|w| w[0] == "--exit-code" && w[1] == "1"));
        assert!(plain.iter().any(|s| s == "--redact"));
        assert!(plain.iter().any(|s| s == "--no-banner"));
        assert!(plain
            .windows(2)
            .any(|w| w[0] == "--report-path" && w[1] == "/run/gitleaks.json"));
        assert!(!plain.iter().any(|s| s.starts_with("--log-opts")));
        // The project's own rules and the range, when there are any.
        let wired = gitleaks_args(
            "git",
            Path::new("/run/scan.git"),
            report,
            Some(Path::new("/run/.gitleaks.toml")),
            Some(Path::new("/run/.gitleaksignore")),
            Some("abc123..HEAD"),
        );
        assert!(wired
            .windows(2)
            .any(|w| w[0] == "--config" && w[1] == "/run/.gitleaks.toml"));
        assert!(wired
            .windows(2)
            .any(|w| w[0] == "--gitleaks-ignore-path" && w[1] == "/run/.gitleaksignore"));
        assert!(wired.iter().any(|s| s == "--log-opts=abc123..HEAD"));
        assert_eq!(wired.last().map(String::as_str), Some("/run/scan.git"));
        // A spec is bytes on disk, not history: `dir`, and no range to ask it for.
        let spec = gitleaks_args(
            "dir",
            Path::new("/run/spec.md"),
            Path::new("/run/spec-gitleaks.json"),
            None,
            None,
            None,
        );
        assert_eq!(spec[0], "dir");
        assert!(!spec.iter().any(|s| s.starts_with("--log-opts")));
        assert!(!spec.iter().any(|s| s == "--config"));
    }

    #[test]
    fn a_refusal_says_how_many_and_where_and_never_the_secret() {
        let dir = tempfile::tempdir().unwrap();
        let hits = dir.path().join("gitleaks.json");
        std::fs::write(
            &hits,
            r#"[{"File":"src/a.rs","Secret":"hunter2","Match":"key = \"hunter2\"","Line":"key = \"hunter2\""},
                {"File":"src/b.rs","Secret":"hunter3"},
                {"File":"src/a.rs","Secret":"hunter4"}]"#,
        )
        .unwrap();
        let s = scan_summary(&hits);
        assert!(s.contains("3 finding(s)"), "{s}");
        // The file is named twice over and counted once.
        assert_eq!(s.matches("src/a.rs").count(), 1, "{s}");
        assert!(s.contains("src/b.rs"), "{s}");
        // The part that makes a report worth reading is not part of what may be said about it.
        assert!(!s.contains("hunter"), "{s}");
        assert!(!s.contains("Secret"), "{s}");
        assert!(!s.contains("key ="), "{s}");
        // Where to look is in the note, because the note is all that is shown.
        assert!(s.contains("gitleaks.json"), "{s}");
        // Eight files is six names and a count of the rest.
        let many = dir.path().join("many.json");
        let rows: Vec<String> = (0..8)
            .map(|i| format!(r#"{{"File":"f{i}.rs","Secret":"s{i}"}}"#))
            .collect();
        std::fs::write(&many, format!("[{}]", rows.join(","))).unwrap();
        let s = scan_summary(&many);
        assert!(s.contains("8 finding(s)"), "{s}");
        assert!(s.contains("f0.rs") && s.contains("f5.rs"), "{s}");
        assert!(s.contains("(+2 more)"), "{s}");
        assert!(!s.contains("f6.rs"), "{s}");
        // No report at all (a scan that died before writing one) is still a refusal said honestly.
        let gone = dir.path().join("nothing.json");
        let s = scan_summary(&gone);
        assert!(s.contains("0 finding(s)"), "{s}");
        assert!(s.contains("nothing.json"), "{s}");
        // A report that is not JSON is not read as one.
        let junk = dir.path().join("junk.json");
        std::fs::write(&junk, "gitleaks: open /run/scan.git: permission denied").unwrap();
        assert!(scan_summary(&junk).contains("0 finding(s)"));
    }

    #[test]
    fn the_gate_says_which_rules_refused_and_nothing_else() {
        let out = b"banner line\n{\"refusals\":[{\"rule\":\"no-secrets\",\"file\":\"a.rs\",\
                    \"snippet\":\"token = hunter2\"},{\"rule\":\"no-toml-secrets\",\
                    \"file\":\"b.toml\",\"snippet\":\"x\"}]}\n";
        assert_eq!(
            gate_summary(out).as_deref(),
            Some("2 refusal(s) (no-secrets, no-toml-secrets)")
        );
        // The count is the refusals, the names are the distinct rules.
        let twice = br#"{"refusals":[{"rule":"x"},{"rule":"x"}]}"#;
        assert_eq!(gate_summary(twice).as_deref(), Some("2 refusal(s) (x)"));
        assert_eq!(
            gate_summary(br#"{"refusals":[]}"#).as_deref(),
            Some("0 refusal(s)")
        );
        // A gate that printed nothing the daemon can read is still a refusal: `None`, and the
        // caller says only what it knows (the exit code).
        assert_eq!(gate_summary(b"not json at all"), None);
        assert_eq!(gate_summary(b"{}"), None);
        assert_eq!(gate_summary(b"{\"refusals\":\"no\"}"), None);
    }

    /// LA-C167: a bundle created from `refs/heads/<feature>` carries no `HEAD` symref, so cloning it
    /// with `-b <branch>` and reading `refs/heads/<branch>:.gitleaksignore` still finds the repo's
    /// ignore file rather than failing on a dangling `refs/heads/master`.
    #[tokio::test]
    async fn scan_rules_reads_gitleaksignore_from_bundled_feature_branch() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let run_git = |dir: &Path, args: &[&str]| {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        };
        run_git(&src, &["init", "-q", "-b", "feature-non-default"]);
        run_git(&src, &["config", "user.name", "t"]);
        run_git(&src, &["config", "user.email", "t@t"]);
        std::fs::write(src.join(".gitleaksignore"), "abc123:file.rs:rule:1\n").unwrap();
        run_git(&src, &["add", ".gitleaksignore"]);
        run_git(&src, &["commit", "-q", "-m", "add ignore"]);

        let bundle = root.path().join("send.bundle");
        run_git(
            &src,
            &[
                "bundle",
                "create",
                "-q",
                &bundle.display().to_string(),
                "refs/heads/feature-non-default",
            ],
        );
        let scan = root.path().join("scan.git");
        let o = std::process::Command::new("git")
            .args([
                "clone",
                "-q",
                "--bare",
                "-b",
                "feature-non-default",
                &bundle.display().to_string(),
                &scan.display().to_string(),
            ])
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let text = git_output(
            &scan.display().to_string(),
            &["show", "refs/heads/feature-non-default:.gitleaksignore"],
        )
        .await;
        assert_eq!(text.as_deref(), Some("abc123:file.rs:rule:1"));
    }
}
