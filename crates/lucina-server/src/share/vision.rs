use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use base64::Engine;
use serde_json::{json, Value};
use tokio::process::{Child, Command};
use tokio::sync::Notify;

use crate::AppState;

use super::timing::{Outcome, ShareTiming, Sizes};

/// Image subtypes the vision model picks from (first line of its answer).
pub(super) const CATEGORIES: &[&str] = &[
    "photo",
    "screenshot_chat",
    "screenshot_error",
    "screenshot_other",
    "receipt",
    "document_photo",
    "whiteboard",
    "meme",
    "other",
];
const PROMPT: &str = "First line exactly: CATEGORY: <one of photo, screenshot_chat, screenshot_error, screenshot_other, receipt, document_photo, whiteboard, meme, other>. Then describe this image for an assistant who cannot see it: what it shows, people/objects/places, and transcribe any visible text exactly (for an error screenshot, the full error message; for a chat screenshot, who wrote each message).";

const READ_TEXT_PROMPT: &str = "Transcribe all the text in this image exactly as written, line by line, keeping each label with its value. Digits and letters matter: do not guess, and write [?] for a character you cannot read. Nothing else.";

/// Split the model's answer into (category, description).
pub(super) fn split_category(answer: &str) -> (Option<String>, String) {
    let trimmed = answer.trim_start();
    let (first, rest) = trimmed.split_once('\n').unwrap_or((trimmed, ""));
    let label = first
        .trim()
        .trim_start_matches(['*', '#', ' '])
        .strip_prefix("CATEGORY:")
        .or_else(|| first.trim().strip_prefix("Category:"))
        .map(|c| c.trim().trim_matches(['*', '.', ' ']).to_ascii_lowercase());
    match label {
        Some(c) => {
            let c = CATEGORIES.contains(&c.as_str()).then_some(c);
            (c, rest.trim().to_owned())
        }
        None => (None, trimmed.trim().to_owned()),
    }
}

pub(super) struct Server {
    /// Taken by `Drop`, which hands it to the share's [`Ending`]; always there before that.
    child: Option<Child>,
    process_group: Option<i32>,
    url: String,
    last_use: Instant,
    /// The server's (and gpu-lease's) output of this start: why it exited, when it does.
    log: std::path::PathBuf,
    /// Started through `gpu-lease`, so it holds the lease the text model needs. The CPU start holds none.
    leased: bool,
    /// Where this server's group goes when it is dropped, so a release can wait for it.
    ending: Arc<Ending>,
}

/// Where a server's leader stands. `Exited` is a zombie: dead, not yet reaped, so it still holds its pid
/// and with it the group id.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Leader {
    Running,
    Exited,
    Reaped,
}

/// Look at the leader without reaping it (`WNOWAIT`): the group id stays reserved by the zombie, so the
/// group can still be signalled as ours afterwards. `try_wait` would reap first and leave no such proof.
fn leader_state(child: &Child) -> Leader {
    let Some(pid) = child.id() else {
        return Leader::Reaped;
    };
    // SAFETY: an all-zero `siginfo_t` is a valid out-parameter; `waitid` with `WNOHANG | WNOWAIT` on the pid
    // of a child this code spawned reaps nothing and signals nothing.
    let exited = unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) == 0
            && info.si_pid() != 0
    };
    if exited {
        Leader::Exited
    } else {
        Leader::Running
    }
}

/// SIGKILL the group, only while its leader is unreaped: the zombie then holds the id, so the id is ours.
/// Once the leader is reaped the id may belong to anyone, and nothing is ever signalled to it again. An id
/// of 1 or less is refused: `kill(-1)` is every process the user may signal.
fn signal_group(group: Option<i32>, child: &Child) {
    let Some(group) = group.filter(|&g| g > 1) else {
        return;
    };
    if child.id().is_none() {
        return;
    }
    // SAFETY: the id is the pid of the child this code spawned with `process_group(0)`, so the group is its
    // own; it is above 1; the child is unreaped, so the id is reserved.
    unsafe {
        libc::kill(-group, libc::SIGKILL);
    }
}

impl Server {
    fn child(&mut self) -> &mut Child {
        self.child.as_mut().expect("a live server holds its child")
    }
    /// The leader has exited (reaped or not): nothing answers on this server any more.
    fn leader_gone(&self) -> bool {
        self.child
            .as_ref()
            .is_some_and(|c| leader_state(c) != Leader::Running)
    }
}

impl Drop for Server {
    /// Kills the group now, and hands the child and the group to the share's [`Ending`] so that a release
    /// can wait until the group is gone. Drop cannot await: a task is spawned to confirm it when there is a
    /// runtime, and the entry stays where the release finds it either way, whether or not that task ever
    /// runs or the release is cancelled.
    fn drop(&mut self) {
        let Some(child) = self.child.take() else {
            return;
        };
        let group = take_group(self);
        signal_group(group, &child);
        let dying = Arc::new(Dying {
            state: tokio::sync::Mutex::new(Reaping { child, group }),
            leased: self.leased,
        });
        self.ending.add(dying.clone());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let ending = self.ending.clone();
            runtime.spawn(async move {
                // A failure is logged by the wait itself; the entry stays for the next release.
                let _ = ending.settle(&dying, Instant::now() + STOP_WAIT).await;
            });
        }
    }
}

/// A server's child and group after the server itself is gone: still to be reaped, and its group still to
/// be confirmed empty.
struct Reaping {
    child: Child,
    group: Option<i32>,
}

/// One ended server that has not been confirmed gone.
struct Dying {
    state: tokio::sync::Mutex<Reaping>,
    /// It held the lease.
    leased: bool,
}

/// Every server this code has ended and not yet confirmed gone: the idle stop's `slot.take()`, a start
/// dropped by cancellation, a leader found dead, the release's own take. An entry leaves only once its group
/// has been seen gone, so a release that finds none leaves nothing behind.
#[derive(Default)]
pub(crate) struct Ending {
    list: std::sync::Mutex<Vec<Arc<Dying>>>,
}

impl Ending {
    fn entries(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Dying>>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn add(&self, dying: Arc<Dying>) {
        self.entries().push(dying);
    }
    /// Whether an ended server that held the lease is still to be confirmed gone.
    fn has_leased(&self) -> bool {
        self.entries().iter().any(|d| d.leased)
    }
    /// The ended servers that held the lease.
    fn leased(&self) -> Vec<Arc<Dying>> {
        self.entries()
            .iter()
            .filter(|d| d.leased)
            .cloned()
            .collect()
    }
    fn contains(&self, dying: &Arc<Dying>) -> bool {
        self.entries().iter().any(|d| Arc::ptr_eq(d, dying))
    }
    /// Wait until this ended server's group is gone, up to `deadline`. Two waiters on one entry take turns;
    /// an entry another one confirmed is done. A wait that is cancelled or runs out leaves the entry.
    async fn settle(&self, dying: &Arc<Dying>, deadline: Instant) -> anyhow::Result<()> {
        let mut state = dying.state.lock().await;
        if !self.contains(dying) {
            return Ok(());
        }
        state.confirm_gone(deadline).await?;
        self.entries().retain(|d| !Arc::ptr_eq(d, dying));
        Ok(())
    }
}

/// The lease wait (`--wait 90` below) plus a cold load. On 2 Nov 2026 a 120 s limit, counting the 51 s the
/// lease waited for Qwen to unload, killed a load that needed longer; the slow CPU start then ate the read's
/// whole limit, and the screenshot "stayed unread".
const GPU_READY_SECS: u64 = 240;
/// How long a picture waits for another's start of the server.
const START_WAIT: Duration = Duration::from_secs(GPU_READY_SECS + 30);

/// A vision server outlives a restart of lucina-rs: it runs in its own scope (`scoped-llama-server`) and its
/// `Drop` never ran. It then holds VRAM the lease no longer accounts for. Stop any left over at startup.
///
/// Two things say which process that may be. The owner's `LUCINA_VISION_URL` says *none of them*: an endpoint
/// he manages himself serves the same weights, so it carries the same `--mmproj` and a name ending in
/// `llama-server`, and `docs/share.md` and `deploy/lucina-rs/share.env.example` both make it his to manage
/// (TC-C038, round 7, finding 1). What the address does not answer, the record does: `note_lease` writes one
/// line per start of this machine's own server, and only a process standing in one of those groups is
/// signalled. The command line on its own is the discriminator it is not — it is the one field a second
/// endpoint on the same model shares.
pub fn stop_orphans(cfg: &super::ShareConfig) {
    if cfg.vision_url.is_some() {
        return;
    }
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return;
    };
    let mmproj = cfg.vision_mmproj.to_string_lossy();
    let ours = our_lease_groups(&cfg.dir);
    for pid in dir
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
    {
        let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let args: Vec<_> = raw
            .split(|b| *b == 0)
            .map(String::from_utf8_lossy)
            .collect();
        if !is_vision_server(&args, &mmproj) {
            continue;
        }
        if !ours.iter().any(|&group| process_group(pid) == Some(group)) {
            tracing::info!(pid, "leaving a vision server this lucina-rs did not start");
            continue;
        }
        tracing::info!(pid, "stopping a vision server left by an earlier lucina-rs");
        // SAFETY: a signal to the process standing in the group of a server this code started.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
}

/// Lucina's vision server, and not the `systemd-run` or lease wrappers holding the same arguments.
fn is_vision_server(args: &[std::borrow::Cow<'_, str>], mmproj: &str) -> bool {
    args.first().is_some_and(|a| a.ends_with("llama-server"))
        && args
            .windows(2)
            .any(|w| w[0] == "--mmproj" && w[1] == mmproj)
}

/// Where this machine's own picture servers are written down, one start per line.
fn lease_file(dir: &Path) -> std::path::PathBuf {
    dir.join("vision-lease.pid")
}

/// `/proc/<pid>/stat`, the fields after the parenthesised command name (which may itself hold spaces and
/// parentheses): field `n` of `stat` is the `n - 3`rd of them. `None` for a process that is gone.
fn stat_field(pid: i32, n: usize) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    Some(
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(n.checked_sub(3)?)?
            .to_owned(),
    )
}

/// The process group a process stands in — field 5, the one the sweep aims by.
fn process_group(pid: i32) -> Option<i32> {
    stat_field(pid, 5)?.parse().ok()
}

/// When the kernel started it, in clock ticks (field 22): stable for the process's whole life, so a pid the
/// kernel recycled can be seen for the different process it is.
fn start_ticks(pid: i32) -> Option<String> {
    stat_field(pid, 22)
}

/// Write down the group this start made, so the next start of this machine knows which server it leased. Its
/// payload stays in that group: a scope is a new cgroup, not a new process group (`confirm_gone` below). The
/// newest line comes first and at most four are kept — the sweep runs before anything of this process's own is
/// started, and an orphan older than that holds the card against the lease's own accounting anyway.
fn note_lease(dir: &Path, pid: u32) {
    let record = format!("{pid} {pid} {}\n", start_ticks(pid as i32).unwrap_or_default());
    let kept = earlier_leases(dir);
    let text: String = std::iter::once(record).chain(kept).collect();
    let written = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(lease_file(dir), text));
    if let Err(e) = written {
        // Nothing is signalled without a line here, so a write that fails leaves an orphan standing until
        // the idle stop or the next machine takes it. The read itself does not depend on it.
        tracing::warn!(error = %e, "vision: could not write down this lease for the start-up sweep");
    }
}

/// The lines the record file held before this start, newest first.
fn earlier_leases(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(lease_file(dir))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(4)
        .map(str::to_owned)
        .collect()
}

/// The process groups this machine started a picture server in. A record whose leader id is alive again as
/// another process (different start ticks) is dropped: that group is the new leader's own, and a server of
/// someone else standing in it is nobody this machine leased.
fn our_lease_groups(dir: &Path) -> Vec<i32> {
    let Ok(text) = std::fs::read_to_string(lease_file(dir)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| {
            let mut fields = l.split_whitespace();
            let pid = fields.next()?.parse::<i32>().ok()?;
            let group = fields.next()?.parse::<i32>().ok()?;
            let ticks = fields.next().unwrap_or_default();
            if group <= 1 {
                return None;
            }
            if !ticks.is_empty()
                && start_ticks(pid).is_some_and(|now| now.as_str() != ticks)
            {
                return None;
            }
            Some(group)
        })
        .collect()
}

async fn start(st: &AppState, gpu: bool) -> anyhow::Result<Server> {
    let cfg = &st.cfg.share;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port().to_string();
    drop(listener);
    let mut cmd = if gpu {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/home/nez".into());
        let mut cmd = Command::new(format!("{home}/bin/gpu-lease"));
        cmd.args([
            "run",
            "--name",
            "lucina-vision",
            "--mb",
            "11000",
            "--wait",
            "90",
            "--",
        ])
        .arg(&cfg.vision_bin);
        cmd
    } else {
        Command::new(&cfg.vision_bin)
    };
    cmd.process_group(0);
    // Its output goes to a file, rewritten at each start: a deny from gpu-lease ("budget: held 21500 …") or a
    // crash used to be invisible ("exited before becoming ready", 5 Nov 2026).
    let log = st.cfg.data_dir.join("vision-server.log");
    let out = {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&log)?
    };
    let child = cmd
        .arg("-m")
        .arg(&cfg.vision_model)
        .arg("--mmproj")
        .arg(&cfg.vision_mmproj)
        .args([
            "--host",
            "127.0.0.1",
            "--port",
            &port,
            "-ngl",
            if gpu { "99" } else { "0" },
            "-c",
            "8192",
            // An image goes to the encoder in one batch, and a landscape picture is more tokens than the
            // default 512: the server aborts on it (GGML_ASSERT n_ubatch >= n_tokens, 2 Nov 2026).
            "-b",
            "4096",
            "-ub",
            "4096",
        ])
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .kill_on_drop(true)
        .spawn()?;
    // Written down for the start-up sweep of the next lucina-rs: this group is ours to stop, and no other one
    // is (TC-C038, round 7, finding 1).
    if let Some(pid) = child.id() {
        note_lease(&cfg.dir, pid);
    }
    Ok(Server {
        process_group: child.id().map(|id| id as i32),
        child: Some(child),
        url: format!("http://127.0.0.1:{port}"),
        last_use: Instant::now(),
        log,
        leased: gpu,
        ending: st.share.ending.clone(),
    })
}
/// Waiting for the server to answer `/health`. A start through gpu-lease answers only once the GPU has
/// been handed over, so the wait for its first answer is the lease's own line (`gpu_lease`) and the wait
/// from there to an `ok` is the cold load of the model (`vision_ready`); a start that needs no lease gets
/// the one line. Where a picture that never got a description spent its time is then in the log.
async fn ready(
    server: &mut Server,
    seconds: u64,
    lease: bool,
    timing: &ShareTiming,
) -> anyhow::Result<()> {
    let http = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut gpu_lease = lease.then(|| timing.begin("gpu_lease", true));
    let mut health = (!lease).then(|| timing.begin("vision_ready", true));
    loop {
        if Instant::now() >= deadline {
            for phase in [gpu_lease.take(), health.take()].into_iter().flatten() {
                phase.finish(Outcome::Timeout, Sizes::NONE);
            }
            bail!("vision startup timeout");
        }
        if server.leader_gone() {
            for phase in [gpu_lease.take(), health.take()].into_iter().flatten() {
                phase.finish(Outcome::Error, Sizes::NONE);
            }
            // The members it left are signalled before the leader is reaped, while the zombie still holds
            // the group id; the reap only fetches the status. The group is then confirmed by whoever ends
            // the server (the drop), never signalled again here.
            signal_group(server.process_group, server.child());
            let status = server
                .child()
                .try_wait()
                .ok()
                .flatten()
                .map_or_else(|| "unknown".to_owned(), |s| s.to_string());
            bail!(
                "vision process exited before becoming ready ({status}): {}",
                last_lines(&server.log, 3)
            );
        }
        let answer = http
            .get(format!("{}/health", server.url))
            .timeout(Duration::from_secs(1))
            .send()
            .await;
        let healthy = answer.as_ref().is_ok_and(|r| r.status().is_success());
        // A refused connection is no server yet: the lease has not been handed over. Anything else, an
        // answer or a slow connect, is the process itself standing at the port.
        let standing = match &answer {
            Ok(_) => true,
            Err(e) => !e.is_connect(),
        };
        if standing && gpu_lease.is_some() {
            if let Some(phase) = gpu_lease.take() {
                phase.finish(Outcome::Ok, Sizes::NONE);
            }
            health = Some(timing.begin("vision_ready", true));
        }
        if healthy {
            for phase in [gpu_lease.take(), health.take()].into_iter().flatten() {
                phase.finish(Outcome::Ok, Sizes::NONE);
            }
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}
/// The last `n` non-empty lines of a log file, on one line (empty when there is none).
fn last_lines(path: &Path, n: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines[lines.len().saturating_sub(n)..]
        .join(" | ")
        .chars()
        .take(400)
        .collect()
}

async fn completion(url: &str, path: &Path, prompt: &str) -> anyhow::Result<String> {
    let bytes = tokio::fs::read(path).await?;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    let v: Value = reqwest::Client::new().post(format!("{}/v1/chat/completions", url.trim_end_matches('/')))
        .timeout(Duration::from_secs(120)).json(&json!({"model":"gemma-4", "max_tokens":2048, "chat_template_kwargs":{"enable_thinking":false},
            "messages":[{"role":"user","content":[{"type":"text","text":prompt},{"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{data}")}}]}]}))
        .send().await?.error_for_status()?.json().await?;
    let message = &v["choices"][0]["message"];
    message["content"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| message["reasoning_content"].as_str())
        .map(str::to_owned)
        .context("vision returned no description")
}
/// One request to the server, with the line for the wait it is: this is the seconds the model
/// spends looking at the picture.
async fn completion_timed(
    url: &str,
    path: &Path,
    prompt: &str,
    timing: &ShareTiming,
) -> anyhow::Result<String> {
    let phase = timing.begin("vision_request", true);
    let out = completion(url, path, prompt).await;
    phase.finish(
        Outcome::of(&out),
        Sizes::chars(out.as_ref().ok().map_or(0, |s| s.chars().count())),
    );
    out
}

/// The running server's address, marking it used. The lock is held only for this: a turn that stalls
/// while starting the server or waiting for an answer must not stop every later picture (2 Nov 2026).
pub(super) async fn running(st: &AppState) -> Option<String> {
    let mut slot = st.share.vision.lock().await;
    // Seen without reaping, so the drop below still signals the group under a reserved id and the release
    // waits for it.
    if slot.as_ref().is_some_and(Server::leader_gone) {
        *slot = None;
    }
    slot.as_mut().map(|s| {
        s.last_use = Instant::now();
        s.url.clone()
    })
}

/// How long a running vision server may sit unused before the idle timer stops it.
const IDLE_LIMIT: Duration = Duration::from_secs(300);

/// What the idle timer does with a server: `Some(wait)` to look at it again later, `None` to stop it now.
/// Past its idle time a server is still never taken while a vision request is in flight — the read holds
/// the server it is answering, and cutting that off is what the lease rules forbid — it is looked at again
/// shortly, when the request has had its answer.
fn idle_wait(last_use: Instant, in_use: bool) -> Option<Duration> {
    let remaining = IDLE_LIMIT.saturating_sub(last_use.elapsed());
    if !remaining.is_zero() {
        return Some(remaining);
    }
    in_use.then(|| Duration::from_secs(1))
}

/// The server's address, starting it when none runs. One start at a time; a wait for another's start is bounded.
async fn server_url(st: &AppState, cpu_too: bool, timing: &ShareTiming) -> anyhow::Result<String> {
    if let Some(url) = running(st).await {
        return Ok(url);
    }
    // A picture queued behind another's start waits here, up to START_WAIT.
    let lock_phase = timing.begin("vision_start_lock", true);
    let start_lock = tokio::time::timeout(START_WAIT, st.share.vision_start.lock()).await;
    lock_phase.finish(
        match &start_lock {
            Ok(_) => Outcome::Ok,
            Err(_) => Outcome::Timeout,
        },
        Sizes::NONE,
    );
    let _start = start_lock.context("another start of the vision server is taking too long")?;
    if let Some(url) = running(st).await {
        return Ok(url);
    }
    let spawn = timing.begin("vision_spawn", false);
    let started = start(st, true).await;
    spawn.finish(Outcome::of(&started), Sizes::NONE);
    let mut server = started?;
    if let Err(e) = ready(&mut server, GPU_READY_SECS, true, timing).await {
        drop(server);
        if !cpu_too {
            tracing::info!(error = %e, "vision did not start on the GPU; the OCR text will do");
            bail!("the GPU is busy");
        }
        tracing::warn!(error = %e, "vision did not start on the GPU; trying the CPU");
        let spawn = timing.begin("vision_spawn", false);
        let started = start(st, false).await;
        spawn.finish(Outcome::of(&started), Sizes::NONE);
        server = started?;
        ready(&mut server, 100, false, timing).await?;
    }
    let url = server.url.clone();
    *st.share.vision.lock().await = Some(server);
    let weak = std::sync::Arc::downgrade(&st.0);
    tokio::spawn(async move {
        loop {
            let delay = {
                let Some(inner) = weak.upgrade() else { return };
                let mut slot = inner.share.vision.lock().await;
                match slot.as_ref() {
                    Some(server) => {
                        match idle_wait(server.last_use, !inner.share.vision_use.is_idle()) {
                            Some(wait) => wait,
                            None => {
                                slot.take();
                                return;
                            }
                        }
                    }
                    None => return,
                }
            };
            tokio::time::sleep(delay).await;
        }
    });
    Ok(url)
}

/// Whose picture model a read may ask, and what it means when that model does not answer. Named by the
/// caller, the way the text model of the same read is (`share::extract::image`), because the owner's picture
/// address for shares is not a route a notebook was ever given (TC-C038, finding 2).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// A share: the endpoint the owner named in `LUCINA_VISION_URL` when he wrote one, else this
    /// machine's server under the GPU lease. A picture that stays unread is a warning; the words OCR found
    /// still answer.
    Share,
    /// A notebook: this machine's picture model and no other, whatever the share's setting holds. A model
    /// that does not answer fails the read, with the same sentence the notebook's text route says.
    ThisMachine,
}

impl Route {
    /// The endpoint this route reads from without starting a server: the share's own, when the route is the
    /// share's and the owner named one.
    pub(crate) fn endpoint(self, st: &AppState) -> Option<&str> {
        (self == Route::Share)
            .then_some(st.cfg.share.vision_url.as_deref())
            .flatten()
    }

    /// Whether a picture this machine cannot read is the read's own failure rather than a warning.
    pub(crate) fn fails_without_it(self) -> bool {
        self == Route::ThisMachine
    }
}

/// `cpu_too`: fall back to the CPU (minutes) when the GPU is taken. Not worth it once OCR has the text.
pub(crate) async fn describe(
    st: &AppState,
    path: &Path,
    cpu_too: bool,
    timing: &ShareTiming,
    route: Route,
) -> anyhow::Result<String> {
    if let Some(url) = route.endpoint(st) {
        return completion_timed(url, path, PROMPT, timing).await;
    }
    // The whole look holds a use, so a lease release waits for it (never stops a server in use).
    let _use = st.share.vision_use.acquire(st);
    let url = server_url(st, cpu_too, timing).await?;
    let result = completion_timed(&url, path, PROMPT, timing).await;
    // Its idle time counts from the answer.
    let _ = running(st).await;
    result
}

/// Every piece of text in a picture, as written. Only with the server already up: it follows a description.
pub(crate) async fn read_text(
    st: &AppState,
    path: &Path,
    timing: &ShareTiming,
    route: Route,
) -> anyhow::Result<String> {
    if let Some(url) = route.endpoint(st) {
        return completion_timed(url, path, READ_TEXT_PROMPT, timing).await;
    }
    let _use = st.share.vision_use.acquire(st);
    let url = running(st)
        .await
        .context("the vision server is not running")?;
    let result = completion_timed(&url, path, READ_TEXT_PROMPT, timing).await;
    let _ = running(st).await;
    result
}

/// How long a lease release waits for vision uses in flight to finish. This is the model's own time, not
/// the stop's: a request holds the server it is answering, and the release will not cut it off. On give-up
/// the lease stays where it is, with one warning, and the caller goes on.
const RELEASE_WAIT: Duration = Duration::from_secs(15);
/// How long the release waits, once its signal has gone out, for the process group to be gone. SIGKILL is
/// quick; the bound is only for a process stuck in uninterruptible sleep. A use that finishes late and a
/// server that will not die are different facts, so they have different waits and different warnings.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// One vision request in flight, or none, and wakers for a release waiting for it to reach zero.
#[derive(Default)]
pub(crate) struct UseCount {
    active: AtomicUsize,
    idle: Notify,
}

impl UseCount {
    /// Mark a use begun for as long as the guard lives (across its awaits).
    fn acquire(&self, st: &AppState) -> UseGuard {
        self.active.fetch_add(1, Ordering::AcqRel);
        UseGuard { st: st.clone() }
    }

    /// Whether no vision request is in flight.
    fn is_idle(&self) -> bool {
        self.active.load(Ordering::Acquire) == 0
    }

    /// Wait until no use is in flight, up to `deadline`; true when it reached zero.
    async fn wait_idle(&self, deadline: Instant) -> bool {
        loop {
            if self.is_idle() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let mut notified = std::pin::pin!(self.idle.notified());
            notified.as_mut().enable();
            if self.is_idle() {
                return true;
            }
            let _ = tokio::time::timeout(deadline - now, notified).await;
        }
    }
}

/// A live vision use: the release will not stop the server until this is dropped.
pub(crate) struct UseGuard {
    st: AppState,
}
impl Drop for UseGuard {
    fn drop(&mut self) {
        if self
            .st
            .share
            .vision_use
            .active
            .fetch_sub(1, Ordering::AcqRel)
            == 1
        {
            self.st.share.vision_use.idle.notify_waiters();
        }
    }
}

/// Hold a vision use for as long as the returned guard lives, without asking the server for anything.
/// A caller that looks at the server twice — the close reading checks it is there, then reads from it —
/// takes this in between, so a release cannot empty the slot under it.
pub(crate) fn hold_use(st: &AppState) -> UseGuard {
    st.share.vision_use.acquire(st)
}

/// Whether the text model this turn asks is one on this machine (so it wants the GPU the vision lease holds).
/// Decided when the state is built, from the base URL of the model wired to answer, never from a probe.
fn text_model_is_local(st: &AppState) -> bool {
    st.model_is_local
}

/// Whether Lucina's own picture model holds the graphics card at this moment: a server that started
/// through `gpu-lease` and is still alive in the slot, or one this code ended and has not yet confirmed
/// gone (LA-C066, TURN-15). A look only — it never waits for the slot, never takes a vision use, signals
/// nothing and reaps nothing — so the turn that is about to answer a failure can ask it.
///
/// The answer is the bookkeeping and not the owner's `LUCINA_VISION_URL`: a notebook's picture read starts and
/// leases this server even when that address is set, and the card is held whoever pointed the read elsewhere
/// (TC-C038 round 6, finding 2).
pub(crate) fn picture_holds_card(st: &AppState) -> bool {
    // An ended leased server holds the card until its group is confirmed gone, and that list needs no
    // lock of the async kind.
    if st.share.ending.has_leased() {
        return true;
    }
    // The slot: looked at if nobody holds it this moment, never waited for. Whoever holds it is starting,
    // stopping or releasing a server, which is a moment and not a wait.
    match st.share.vision.try_lock() {
        Ok(slot) => slot.as_ref().is_some_and(|s| s.leased && !s.leader_gone()),
        Err(_) => false,
    }
}

/// The group a server's payload runs in, taken from the record so nothing ever signals it twice.
///
/// An id of 1 or less is rejected: a negative signal to it is `kill(-1)`, which goes to every process the
/// user may signal. `None` leaves only the server's own process, which `start_kill` and `kill_on_drop`
/// cover.
fn take_group(server: &mut Server) -> Option<i32> {
    match server.process_group.take() {
        Some(group) if group > 1 => Some(group),
        Some(group) => {
            tracing::warn!(
                group,
                "vision: this server holds no process group of its own, only its process is stopped"
            );
            None
        }
        None => None,
    }
}

impl Reaping {
    /// Return only once the whole process group is gone.
    ///
    /// `scoped-llama-server` runs `exec systemd-run --user --scope -- <server>`: the scope is a new *cgroup*
    /// only, the payload keeps this child's pid and process group. One signal to that group therefore reaches
    /// wrapper, lease and server alike — there is no survivor in another group to hunt, and sweeping `/proc`
    /// for the mmproj would only find someone else's servers, a replacement being started, or a recycled pid.
    ///
    /// The group is signalled only while the leader is unreaped: the zombie holds the pid, and so the group
    /// id, reserved, which is what makes the `ESRCH` probe afterwards say *this* group. Once the leader is
    /// reaped nothing is signalled again, for that same reason (the probe sends nothing). `Err` is "not gone
    /// in time", never "the lease stays"; the entry is kept for the next wait.
    async fn confirm_gone(&mut self, deadline: Instant) -> anyhow::Result<()> {
        signal_group(self.group, &self.child);
        let _ = self.child.start_kill();
        loop {
            if matches!(self.child.try_wait(), Ok(Some(_)) | Err(_)) {
                break;
            }
            if Instant::now() >= deadline {
                tracing::warn!(
                    "vision lease release: the vision server was signalled but never reaped; going on"
                );
                anyhow::bail!("the vision server was not reaped in time");
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        let Some(group) = self.group else {
            return Ok(());
        };
        // The leader is gone; the group may not be, since a member the payload forked outlives it. The lease is
        // only back on the GPU with the last one.
        loop {
            // SAFETY: signal 0 to the group this code created, which asks whether any member exists and kills
            // nothing. Nothing is signalled after the reap: the id is not ours to aim at any more.
            let gone = unsafe { libc::kill(-group, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            if gone {
                return Ok(());
            }
            if Instant::now() >= deadline {
                tracing::warn!(
                    group,
                    "vision lease release: the process group was signalled but is still there; going on"
                );
                anyhow::bail!("the vision process group did not go away in time");
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }
}

/// Give the text model its GPU back before asking it: stop the leased vision server and return only once
/// its process group is gone. Does nothing unless it would free something the turn's text model needs (the
/// text model is local); then it returns Ok only when nothing leased is left — no server in the slot, and every
/// leased server this code ended (idle stop, a start dropped by cancellation, a leader found dead, this release's
/// own take) confirmed gone. Every point where the share asks the text model calls this after its close reading.
/// An `Err` is "still in use" or "signalled, not confirmed gone"; callers go on regardless, so it is never fatal.
///
/// The owner's `LUCINA_VISION_URL` is not one of the conditions: a notebook's picture read takes the lease and
/// starts this server with that address set too, and the lease it took is the lease this call gives back
/// (TC-C038 round 6, finding 2). A read that does not end in the share's own text ask is released by
/// [`release_for_reader`] instead.
pub(crate) async fn release_for_text(st: &AppState) -> anyhow::Result<()> {
    if !text_model_is_local(st) {
        return Ok(());
    }
    release_lease(st).await
}

/// Give the card back to whoever reads next on this machine, whether or not the turn's model runs here.
///
/// The gate of [`release_for_text`] is the share's question — *will the model I am about to ask need the GPU* —
/// and it is the wrong one for a notebook's picture read. A notebook's pages are read by this machine, and the
/// reader that wants the card back is the notebook's own route (`notebooks.rs`), which on the default deployment
/// (`ModelProvider::Qoder`, the free chain) is not the model her turns run on: `model_is_local` is false there,
/// so nothing was ever given back and the leased server held 11 GB for the whole idle limit
/// (TC-C038, round 7, finding 3).
pub(crate) async fn release_for_reader(st: &AppState) -> anyhow::Result<()> {
    release_lease(st).await
}

/// Stop the leased vision server and return only once its process group is gone. Returns Ok only when nothing
/// leased is left — no server in the slot, and every leased server this code ended (idle stop, a start dropped
/// by cancellation, a leader found dead, this release's own take) confirmed gone. An `Err` is "still in use" or
/// "signalled, not confirmed gone"; callers go on regardless, so it is never fatal.
async fn release_lease(st: &AppState) -> anyhow::Result<()> {
    // Nothing leased in the slot and nothing leased dying: there is nothing to give back, and a vision use
    // of another share is no reason to wait (it used to cost the whole RELEASE_WAIT and end in "still in use").
    {
        let slot = st.share.vision.lock().await;
        if !slot.as_ref().is_some_and(|s| s.leased) && st.share.ending.leased().is_empty() {
            return Ok(());
        }
    }
    let deadline = Instant::now() + RELEASE_WAIT;
    loop {
        // Never stop a server somebody is using: the drain happens with the server still in its slot, so an
        // in-flight request keeps answering and no start of another one is raced. Nothing is signalled
        // before it, so a busy server here is a lease that stays exactly where it was.
        if !st.share.vision_use.wait_idle(deadline).await {
            tracing::warn!(
                "vision lease release: a vision request was still in use; the lease stays with it"
            );
            anyhow::bail!("the vision server was still in use");
        }
        let pending = {
            let mut slot = st.share.vision.lock().await;
            // A use begun between the drain and the lock holds the server: wait for it again, within the
            // same bound, rather than report a lease that is still held as given back.
            if !st.share.vision_use.is_idle() {
                continue;
            }
            // Dropped in the same lock section as the last checks, so its group is in `ending` before
            // anyone else can look: a use begun just after finds the slot empty and starts its own server
            // (never the stopped one).
            if slot.as_ref().is_some_and(|s| s.leased) {
                drop(slot.take());
            }
            st.share.ending.leased()
        };
        if pending.is_empty() {
            return Ok(());
        }
        // The drain's wait is spent; from here it is the stop's own, so a request that finished late cannot
        // be reported as a server that did not go away.
        for dying in &pending {
            st.share
                .ending
                .settle(dying, Instant::now() + STOP_WAIT)
                .await?;
        }
        // Something may have ended meanwhile: look again until nothing leased is left.
    }
}

/// The lease a picture read of this machine took, claimed back on the way out of the read however that way
/// out happens — including a read whose request went away and never reached one of the caller's exits
/// (TC-C038, round 7, findings 2 and 3).
///
/// Arming it releases nothing. Each exit of the read calls [`ReadLease::release`], which awaits
/// [`release_for_reader`] once and never twice; a `Drop` cannot await, so a read that reached no exit at all
/// hands the same release to the runtime instead.
pub(crate) struct ReadLease {
    st: Option<AppState>,
}

impl ReadLease {
    /// Only a notebook's read carries its own lease back. A share's release stays timed to the text ask that
    /// follows it, which is what keeps one share's next page off a cold start.
    pub(crate) fn arm(st: &AppState, route: Route) -> Self {
        ReadLease {
            st: route.fails_without_it().then(|| st.clone()),
        }
    }

    /// Give the lease back now, on the read's way out. Idle for a share's route, and for a read whose lease an
    /// earlier exit of the same read already returned.
    pub(crate) async fn release(&mut self) {
        let Some(st) = self.st.take() else { return };
        if let Err(e) = release_for_reader(&st).await {
            tracing::warn!(error = %e, "vision: the read could not give its lease back");
        }
    }
}

impl Drop for ReadLease {
    fn drop(&mut self) {
        let Some(st) = self.st.take() else { return };
        // A `Drop` runs before the rest of the dropped read's state, so a release attempted here would be
        // waiting behind a vision use this very read still holds. The runtime runs it a moment later, once the
        // whole read is gone; nothing is signalled that the read did not lease for itself.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            if let Err(e) = release_for_reader(&st).await {
                tracing::warn!(
                    error = %e,
                    "vision: a picture read that never finished did not give the lease back"
                );
            }
        });
    }
}

#[cfg(test)]
impl Server {
    /// A stand-in server for a test that owns `child`: it exercises the release, not a real start.
    pub(crate) fn for_test(
        ending: Arc<Ending>,
        child: Child,
        process_group: Option<i32>,
        leased: bool,
    ) -> Server {
        Server {
            child: Some(child),
            process_group,
            url: "http://127.0.0.1:1".into(),
            last_use: Instant::now(),
            log: std::path::PathBuf::new(),
            leased,
            ending,
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use lucina_llm::{ChatModel, ChatRequest, ChatResponse, LlmError, ScriptedModel};

    /// A stand-in for a started vision server: one sleeping process, in a process group of its own, which
    /// only the test that spawned it signals. No vision binary and no model path come near it.
    pub(crate) fn server_child() -> (Child, u32) {
        let child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        (child, pid)
    }

    /// Whether the process is still there. A stopped one often waits unreaped in the process table a moment
    /// longer (a zombie), so the state is read rather than signalling it.
    pub(crate) fn alive(pid: u32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        // Field 3, right after the parenthesised command name, which may itself hold spaces.
        match stat.rfind(')').map(|i| &stat[i + 2..]) {
            Some(after) => after
                .split_whitespace()
                .next()
                .is_some_and(|state| state != "Z"),
            None => true,
        }
    }

    /// Whether any process of the group is still there (a zombie counts: it holds the group until reaped).
    /// Signal 0 kills nothing; only a group id the test created itself is ever asked about.
    pub(crate) fn group_exists(group: u32) -> bool {
        // SAFETY: signal 0 to a group the calling test created: a probe, nothing is signalled.
        unsafe { libc::kill(-(group as i32), 0) == 0 }
    }

    /// Put a stand-in server in the slot, leased or not, with the group id the test created for it.
    pub(crate) async fn hold_server(st: &AppState, child: Child, group: Option<i32>, leased: bool) {
        hold_server_at(st, child, group, leased, "http://127.0.0.1:1").await
    }

    /// [`hold_server`], answering at `url` (a stand-in vision endpoint of the test).
    pub(crate) async fn hold_server_at(
        st: &AppState,
        child: Child,
        group: Option<i32>,
        leased: bool,
        url: &str,
    ) {
        let mut server = Server::for_test(st.share.ending.clone(), child, group, leased);
        server.url = url.to_owned();
        *st.share.vision.lock().await = Some(server);
    }

    /// The text model as the incident had it: 503 while a given vision process is alive (its lease is
    /// still held), answering from `after` once that process is gone. A call site that asks the model
    /// without releasing first therefore fails, rather than passing on a stub that always answers.
    pub(crate) struct Contended {
        pub(crate) holding: u32,
        pub(crate) after: ScriptedModel,
    }

    #[async_trait::async_trait]
    impl ChatModel for Contended {
        async fn complete(&self, request: ChatRequest) -> Result<ChatResponse, LlmError> {
            if alive(self.holding) {
                return Err(LlmError::Status {
                    status: 503,
                    body: "gpu busy: the vision lease is held".into(),
                });
            }
            self.after.complete(request).await
        }

        async fn complete_streaming(
            &self,
            request: ChatRequest,
            on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
        ) -> Result<ChatResponse, LlmError> {
            let response = self.complete(request).await?;
            on_delta(response.message.text());
            Ok(response)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModelProvider;

    #[test]
    fn only_the_vision_server_counts_as_an_orphan() {
        let cow = |a: &[&'static str]| -> Vec<std::borrow::Cow<'_, str>> {
            a.iter().map(|s| std::borrow::Cow::Borrowed(*s)).collect()
        };
        let m = "/models/mmproj.gguf";
        assert!(is_vision_server(
            &cow(&[
                "/home/nez/llama.cpp/build/bin/llama-server",
                "-m",
                "x",
                "--mmproj",
                m
            ]),
            m
        ));
        // Its scope and lease wrappers carry the same arguments; Qwen has no such mmproj.
        assert!(!is_vision_server(&cow(&["systemd-run", "--mmproj", m]), m));
        assert!(!is_vision_server(
            &cow(&["/bin/llama-server", "-m", "qwen.gguf"]),
            m
        ));
        assert!(!is_vision_server(
            &cow(&["/bin/llama-server", "--mmproj", "other"]),
            m
        ));
    }

    /// The arguments a process stands under, as the sweep reads them.
    fn cmdline(pid: u32) -> Option<Vec<std::borrow::Cow<'static, str>>> {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        Some(
            raw.split(|b| *b == 0)
                .map(|s| std::borrow::Cow::Owned(String::from_utf8_lossy(s).into_owned()))
                .collect(),
        )
    }

    /// A process that looks exactly like this machine's picture server to a walk of `/proc`: `argv[0]` ending
    /// in `llama-server` (the shipped wrapper `scoped-llama-server` does), our `--mmproj` among its arguments,
    /// a group of its own, and alive. Started by the calling test, which is the only thing allowed to signal it.
    fn lookalike(mmproj: &Path) -> (Child, u32) {
        let argv0 = mmproj
            .parent()
            .unwrap()
            .join("scoped-llama-server")
            .to_string_lossy()
            .into_owned();
        let child = Command::new("/bin/bash")
            .arg("-c")
            .arg(r#"exec -a "$0" /bin/bash -c 'sleep 40 & wait' "$0" "$1" "$2""#)
            .arg(argv0)
            .arg("--mmproj")
            .arg(mmproj)
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        (child, pid)
    }

    /// Until the process really stands under the arguments it was given: `exec` is not instant, and a sweep run
    /// in the meantime would see the shell that is about to become the server.
    async fn standing(mmproj: &Path, pid: u32) -> bool {
        let mmproj = mmproj.to_string_lossy();
        for _ in 0..250 {
            if cmdline(pid).is_some_and(|args| is_vision_server(&args, &mmproj)) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    /// A start of this server never stops the picture endpoint the owner runs himself. His endpoint is the
    /// shape the shipped deployment documents (`deploy/lucina-rs/share.env.example`, `docs/share.md`: an
    /// explicitly configured `LUCINA_VISION_URL` is managed externally), and it serves the same weights, so
    /// every field the sweep used to decide on — the name, the `--mmproj` — it shares with ours. The record is
    /// deliberately written for it here as well, so nothing but his own address says hands off: that is the
    /// guard round 6 removed, and the one thing this test is about
    /// (TC-C038, round 7, finding 1).
    #[tokio::test]
    async fn a_start_never_stops_the_picture_endpoint_the_owner_runs_himself() {
        let dir = tempfile::tempdir().unwrap();
        let mmproj = dir.path().join("mmproj-gemma-4.gguf");
        let mut cfg = crate::Config::for_data_dir(dir.path()).share;
        // Read from the tree, not from the machine running the tests: the record file and the address are both
        // things the owner's own environment can set.
        cfg.dir = dir.path().join("share");
        cfg.vision_mmproj = mmproj.clone();
        cfg.vision_url = Some("http://127.0.0.1:18830".into());
        let (mut child, pid) = lookalike(&mmproj);
        assert!(
            standing(&mmproj, pid).await,
            "the test's process is not the shape the sweep matches"
        );
        std::fs::create_dir_all(&cfg.dir).unwrap();
        note_lease(&cfg.dir, pid);
        stop_orphans(&cfg);
        // Not gone, and not merely unread: a signal that reached it would have ended it well inside this wait.
        let died = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
        assert!(
            died.is_err(),
            "a start of the server stopped the picture endpoint the owner manages himself"
        );
    }

    /// The same sweep with no address of the owner's: it reaches the server this machine started, which is the
    /// one it wrote down at the start, and no other. This is what keeps the orphan of a crashed lucina-rs from
    /// holding the card across the next start, which is the gap the guard alone would open again.
    #[tokio::test]
    async fn the_start_up_sweep_stops_the_lease_this_machine_started_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let mmproj = dir.path().join("mmproj-gemma-4.gguf");
        let mut cfg = crate::Config::for_data_dir(dir.path()).share;
        cfg.dir = dir.path().join("share");
        cfg.vision_mmproj = mmproj.clone();
        cfg.vision_url = None;
        let (mut ours, our_pid) = lookalike(&mmproj);
        let (mut other, other_pid) = lookalike(&mmproj);
        assert!(
            standing(&mmproj, our_pid).await && standing(&mmproj, other_pid).await,
            "the test's processes are not the shape the sweep matches"
        );
        // What `start` leaves behind for the next start of this machine, for the server it leased.
        std::fs::create_dir_all(&cfg.dir).unwrap();
        note_lease(&cfg.dir, our_pid);
        assert_eq!(
            our_lease_groups(&cfg.dir),
            vec![our_pid as i32],
            "the record does not name the group this machine started"
        );
        stop_orphans(&cfg);
        // The signal is confirmed rather than guessed at: a process sent one is not gone the instant `kill`
        // returns, and waiting for the child that was started is the honest way to say it died.
        let died = tokio::time::timeout(Duration::from_secs(5), ours.wait()).await;
        assert!(
            matches!(died, Ok(Ok(_))),
            "the vision server this machine leased was left holding the card: {died:?}"
        );
        assert!(
            alive(other_pid),
            "the sweep reached a matching server this machine never started"
        );
        let _ = other.start_kill();
    }

    #[test]
    fn categories() {
        let (c, d) =
            split_category("CATEGORY: screenshot_error\nA terminal showing `error[E0425]`.");
        assert_eq!(c.as_deref(), Some("screenshot_error"));
        assert_eq!(d, "A terminal showing `error[E0425]`.");
        let (c, d) = split_category("**CATEGORY: Receipt.**\nA Netto receipt.");
        assert_eq!(c.as_deref(), Some("receipt"));
        assert_eq!(d, "A Netto receipt.");
        let (c, d) = split_category("CATEGORY: spaceship\nSomething.");
        assert_eq!((c, d.as_str()), (None, "Something."));
        let (c, d) = split_category("A cat on a sofa.");
        assert_eq!((c, d.as_str()), (None, "A cat on a sofa."));
    }

    use lucina_llm::{ChatModel, ScriptedModel};
    use std::sync::Arc;
    use tempfile::TempDir;

    use super::super::structured;
    use super::test_support::{alive, server_child};

    /// The AppState of a share with the given text-model and vision URL; the temp dir lives as long as the
    /// caller keeps it. No vision binary or model path is set: the release stops the server in its slot, it
    /// never goes looking for one by its arguments.
    fn app(
        dir: &TempDir,
        base_url: &str,
        vision_url: Option<&str>,
        model: Option<Arc<dyn ChatModel>>,
    ) -> AppState {
        let mut cfg = crate::Config::for_data_dir(dir.path());
        cfg.model_provider = ModelProvider::DeepSeek;
        for provider in [&mut cfg.deepseek, &mut cfg.mistral, &mut cfg.raffy] {
            provider.base_url = base_url.into();
        }
        cfg.share.vision_url = vision_url.map(str::to_owned);
        AppState::build(cfg, model).unwrap()
    }

    async fn put_leased_server(st: &AppState, child: Child, group: Option<i32>, leased: bool) {
        test_support::hold_server(st, child, group, leased).await;
    }

    /// The shape of the real start: a wrapper (`gpu-lease`, `systemd-run --scope`) whose payload stays in
    /// the wrapper's own process group — a scope is a new *cgroup*, not a new group. The payload's pid is
    /// written to a file so the test can look for it afterwards.
    fn wrapper_child(dir: &Path) -> (Child, u32) {
        let child = Command::new("/bin/bash")
            .arg("-c")
            .arg(format!(
                "sleep 10 & echo $! > \"{}/payload.pid\"; wait",
                dir.display()
            ))
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        (child, pid)
    }

    /// The payload pid the wrapper wrote, waiting for the file to appear.
    async fn payload_pid(dir: &Path) -> u32 {
        let file = dir.join("payload.pid");
        for _ in 0..250 {
            if let Ok(text) = tokio::fs::read_to_string(&file).await {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    return pid;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the wrapper never wrote its payload's pid");
    }

    #[tokio::test]
    async fn a_group_of_one_or_less_is_never_a_target() {
        // `kill(-1)` reaches every process the user may signal, and `kill(-(-7))` is a plain `kill(7)`: an
        // id of one or less is never the group this code created, so it is refused rather than aimed at.
        for group in [None, Some(0), Some(1), Some(-7)] {
            let (child, pid) = server_child();
            let mut server = Server::for_test(Arc::default(), child, group, true);
            assert_eq!(
                take_group(&mut server),
                group.filter(|&g| g > 1),
                "the recorded group {group:?} is refused as a signal target"
            );
            assert!(alive(pid), "checking a group never harms the process");
        }
    }

    /// The idle timer shares the release's rule: a server that is answering nobody may be stopped, one
    /// with a request in flight is not — it is looked at again shortly.
    #[test]
    fn the_idle_timer_never_takes_a_server_somebody_is_using() {
        let now = Instant::now();
        let fresh = now - Duration::from_secs(10);
        let stale = now - IDLE_LIMIT - Duration::from_secs(1);
        assert!(
            idle_wait(fresh, false).is_some(),
            "in its idle time, it stays"
        );
        assert!(
            idle_wait(stale, true).is_some(),
            "out of its idle time but answering a request, it stays anyway"
        );
        assert_eq!(
            idle_wait(stale, false),
            None,
            "idle and unused: it is stopped"
        );
    }

    #[tokio::test]
    async fn the_release_returns_only_after_the_process_has_exited() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:1/v1", None, None);
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), true).await;
        assert!(alive(pid), "the stand-in is up before the release");

        release_for_text(&st).await.unwrap();

        // It comes back only once the process is gone, not merely when it was signalled.
        assert!(
            !alive(pid),
            "the vision process is gone when the release returns"
        );
        assert!(running(&st).await.is_none(), "the slot is empty afterwards");
    }

    #[tokio::test]
    async fn the_release_waits_for_the_whole_group_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:1/v1", None, None);
        // The slot holds the wrapper; the payload that actually holds the GPU is its group member.
        let (child, pid) = wrapper_child(dir.path());
        let payload = payload_pid(dir.path()).await;
        put_leased_server(&st, child, Some(pid as i32), true).await;
        assert!(
            alive(pid) && alive(payload),
            "wrapper and payload are up before the release"
        );

        release_for_text(&st).await.unwrap();

        // Stopping the process the slot holds is not enough, and returning before the group is empty is
        // not enough either: this is what the wait is for, and a release that signals the child alone — or
        // that never looks back — leaves the payload holding the lease.
        assert!(
            !alive(payload),
            "the payload in the group is gone, not just the wrapper"
        );
        assert!(!alive(pid), "the wrapper is gone");
        assert!(running(&st).await.is_none(), "the slot is empty afterwards");
    }

    #[tokio::test]
    async fn the_release_waits_for_a_vision_request_still_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:1/v1", None, None);
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), true).await;

        // A use in flight (a describe that has not answered): the release must wait, not kill.
        let guard = st.share.vision_use.acquire(&st);
        let releaser = {
            let st = st.clone();
            tokio::spawn(async move { release_for_text(&st).await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            alive(pid),
            "the release does not stop a server somebody is using"
        );

        drop(guard);
        releaser.await.unwrap().unwrap();
        assert!(
            !alive(pid),
            "once the use ended, the release stopped the server"
        );
        // A use that starts now finds no server and starts a fresh one: never the stopped one.
        assert!(
            running(&st).await.is_none(),
            "the stopped server is not left in the slot"
        );
    }

    /// A use that begins after the release's drain but before it holds the slot (the test holds the slot to
    /// make that gap): the release must wait for it again, never report Ok with the server still alive.
    #[tokio::test]
    async fn a_use_begun_in_the_gap_after_the_drain_holds_the_release_back() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:1/v1", None, None);
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), true).await;

        let slot = st.share.vision.lock().await;
        let releaser = {
            let st = st.clone();
            tokio::spawn(async move { release_for_text(&st).await })
        };
        // The release has seen no use and now waits for the slot.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let guard = st.share.vision_use.acquire(&st);
        drop(slot);
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert!(
            !releaser.is_finished(),
            "a use is in flight: the release must wait again, not return"
        );
        assert!(alive(pid), "and the server it uses is not stopped");

        drop(guard);
        releaser.await.unwrap().unwrap();
        assert!(!alive(pid), "once the use ended the release stopped it");
    }

    /// The idle timer's `slot.take()`: the server is dropped, and the release that follows must not see an
    /// empty slot as "nothing leased" while the group it signalled is still there.
    #[tokio::test]
    async fn a_server_the_idle_stop_dropped_is_waited_for_by_the_release() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:1/v1", None, None);
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), true).await;

        drop(st.share.vision.lock().await.take());
        release_for_text(&st).await.unwrap();

        assert!(
            !test_support::group_exists(pid),
            "the release returned Ok while the group the idle stop killed was still there"
        );
    }

    /// A start dropped by cancellation (`vision_budget` expiring during a GPU cold load): the server never
    /// reached the slot, and the release must still wait for its group.
    #[tokio::test]
    async fn a_start_dropped_by_cancellation_is_waited_for_by_the_release() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:1/v1", None, None);
        let (child, pid) = server_child();
        let ending = st.share.ending.clone();
        let cancelled = tokio::time::timeout(Duration::from_millis(50), async move {
            let _server = Server::for_test(ending, child, Some(pid as i32), true);
            std::future::pending::<()>().await;
        })
        .await;
        assert!(cancelled.is_err(), "the start was cancelled");

        release_for_text(&st).await.unwrap();

        assert!(
            !test_support::group_exists(pid),
            "the release returned Ok while the group of the cancelled start was still there"
        );
    }

    /// A leader that died on its own, found by `running()`: the payload it left in the group holds the
    /// lease, and the release must wait for it.
    #[tokio::test]
    async fn a_leader_found_dead_by_running_leaves_a_group_the_release_waits_for() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:1/v1", None, None);
        // The wrapper writes its payload's pid and exits, leaving the payload in its group.
        let child = Command::new("/bin/bash")
            .arg("-c")
            .arg(format!(
                "sleep 10 & echo $! > \"{}/payload.pid\"",
                dir.path().display()
            ))
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let payload = payload_pid(dir.path()).await;
        put_leased_server(&st, child, Some(pid as i32), true).await;
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert!(running(&st).await.is_none(), "a dead leader is no server");
        release_for_text(&st).await.unwrap();

        assert!(
            !test_support::group_exists(pid),
            "the release returned Ok while the group of the dead leader was still there"
        );
        assert!(!alive(payload), "the payload is gone");
    }

    /// Once the leader is reaped its group id is not ours any more (an unrelated group may hold it): the
    /// record may still be asked about, but nothing is signalled to it. The "other group" here is a stand-in
    /// the test made and owns.
    #[tokio::test]
    async fn a_reaped_leaders_group_id_is_never_signalled_again() {
        let mut leader = Command::new("true").process_group(0).spawn().unwrap();
        leader.wait().await.unwrap();
        assert_eq!(leader_state(&leader), Leader::Reaped);
        let (bystander, other) = server_child();

        // The recorded id is the bystander's group, as if the reaped id had been recycled for it.
        signal_group(Some(other as i32), &leader);
        let mut reaping = Reaping {
            child: leader,
            group: Some(other as i32),
        };
        let _ = reaping
            .confirm_gone(Instant::now() + Duration::from_millis(100))
            .await;

        assert!(
            alive(other),
            "nothing was signalled to a reaped leader's id"
        );
        drop(bystander);
    }

    /// A release that is cancelled while it waits loses nothing: the ended server is still in the share's
    /// record, and the next release waits for it.
    #[tokio::test]
    async fn a_cancelled_release_leaves_the_ended_group_for_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:1/v1", None, None);
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), true).await;

        let first = tokio::time::timeout(Duration::ZERO, release_for_text(&st)).await;
        drop(first);
        release_for_text(&st).await.unwrap();

        assert!(!test_support::group_exists(pid), "the group is gone");
        assert!(
            st.share.ending.leased().is_empty(),
            "and nothing is left in the record"
        );
    }

    #[tokio::test]
    async fn the_local_text_model_is_decided_from_its_configured_address() {
        for (base, local) in [
            ("http://127.0.0.1:11434/v1", true),
            ("http://127.0.0.2:11434/v1", true),
            ("http://localhost:11434/v1", true),
            ("http://[::1]:11434/v1", true),
            // A name is a name: only `localhost` is this machine by name.
            ("http://127.evil.example:11434/v1", false),
            ("https://api.deepseek.com/v1", false),
            ("https://api.mistral.ai/v1", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let st = app(&dir, base, None, None);
            assert_eq!(text_model_is_local(&st), local, "{base}");
        }
    }

    #[tokio::test]
    async fn no_lease_is_given_back_for_a_remote_text_model() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "https://api.deepseek.com/v1", None, None);
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), true).await;

        release_for_text(&st).await.unwrap();

        assert!(
            alive(pid),
            "a remote text model needs nothing: the server is left running"
        );
        assert!(running(&st).await.is_some(), "and it stays in the slot");
    }

    /// A managed endpoint is not ours to stop, and that is still true while nothing of ours holds the lease. What
    /// changed with round 5 is that a *notebook* read can be the one that took it — and a lease this machine took
    /// is a lease this machine gives back, whatever the owner's URL says (TC-C038 round 6, finding 2).
    #[tokio::test]
    async fn no_lease_is_given_back_for_a_cpu_server_and_one_is_for_a_configured_url() {
        // A CPU start holds no lease: nothing to give back.
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:1/v1", None, None);
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), false).await;
        release_for_text(&st).await.unwrap();
        assert!(alive(pid), "a CPU server is not stopped");

        // A URL of the owner's and a leased server of ours in the slot: the release gives it back, because the
        // bookkeeping says this machine holds the card — which is the fact the operator needs.
        let dir2 = tempfile::tempdir().unwrap();
        let st2 = app(
            &dir2,
            "http://127.0.0.1:1/v1",
            Some("http://127.0.0.1:9/v1"),
            None,
        );
        let (child2, pid2) = server_child();
        put_leased_server(&st2, child2, Some(pid2 as i32), true).await;
        assert!(alive(pid2), "the leased server is up before the release");
        release_for_text(&st2).await.unwrap();
        assert!(
            !alive(pid2),
            "a leased server was left holding the card behind a configured vision URL"
        );
        assert!(
            running(&st2).await.is_none(),
            "and it stayed in the slot"
        );
    }

    // The text model of the incident: 503 while the vision process is alive, an answer once it is gone.
    use super::test_support::Contended as GpuContended;

    #[tokio::test]
    async fn a_leased_vision_server_no_longer_503s_the_follow_on_text_model() {
        let dir = tempfile::tempdir().unwrap();
        // The text model is the local one; it is up against the same GPU the vision lease holds.
        let (child, pid) = server_child();
        let after = ScriptedModel::new();
        after.push_text(r#"{"merchant":"Netto","total":"42.00","currency":"DKK"}"#);
        let model = Arc::new(GpuContended {
            holding: pid,
            after,
        });
        let st = app(&dir, "http://127.0.0.1:11434/v1", None, Some(model.clone()));
        put_leased_server(&st, child, Some(pid as i32), true).await;

        let text = "Vision: a Netto receipt\nOCR text:\nNetto\n42.00 DKK";
        // Asked straight away, the text model meets the 503 that the held lease caused.
        assert!(
            structured::receipt(st.model.as_ref(), text).await.is_err(),
            "while the vision server holds the lease, the local text model 503s"
        );

        // The share gives the lease back before asking the text model (as the read sites now do).
        release_for_text(&st).await.unwrap();
        let fields = structured::receipt(st.model.as_ref(), text)
            .await
            .expect("the freed GPU answers");
        assert_eq!(fields["merchant"], "Netto", "{fields}");
        assert!(!alive(pid), "the vision server was stopped to free the GPU");
    }

    /// S-a: nothing leased, nothing dying: the release has nothing to give back, and a vision use of
    /// another share (here held for the whole test) is none of its business. It used to wait out its 15 s
    /// for that use and then say "still in use".
    #[tokio::test]
    async fn a_release_with_nothing_leased_does_not_wait_for_other_uses() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:11434/v1", None, None);
        let _use = hold_use(&st);
        let started = Instant::now();
        let done = tokio::time::timeout(Duration::from_secs(3), release_for_text(&st))
            .await
            .expect("the release stalled behind a use that holds nothing leased");
        assert!(done.is_ok(), "{done:?}");
        assert!(started.elapsed() < Duration::from_secs(1));

        // A server that holds no lease (the CPU start) is the same: nothing to give back.
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), false).await;
        let done = tokio::time::timeout(Duration::from_secs(3), release_for_text(&st))
            .await
            .expect("the release stalled behind a use, with only an unleased server in the slot");
        assert!(done.is_ok(), "{done:?}");
        assert!(alive(pid), "the unleased server is left alone");
    }

    // LA-C066 (TURN-15): what the turn reads when the gateway says the card is busy.

    /// A leased server that is alive holds the card; one that holds no lease, one that is gone and
    /// nothing at all do not. The look never takes a vision use, so a release is not held up by it.
    #[tokio::test]
    async fn only_a_leased_and_living_server_holds_the_card() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:11434/v1", None, None);
        assert!(
            !picture_holds_card(&st),
            "no vision server was ever started"
        );

        // The CPU start: it reads pictures and holds nothing of the text model's GPU.
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), false).await;
        assert!(
            !picture_holds_card(&st),
            "a server with no lease holds no card"
        );
        *st.share.vision.lock().await = None;

        // A server started through gpu-lease, alive: her own picture reader holds the card.
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), true).await;
        assert!(picture_holds_card(&st));
        assert!(
            st.share.vision_use.is_idle(),
            "the look took no use of the vision server"
        );

        // Ended, and its group is not confirmed gone yet: the card is still not the text model's.
        drop(st.share.vision.lock().await.take());
        assert!(
            picture_holds_card(&st),
            "an ending leased server still holds it"
        );
        let freed = tokio::time::timeout(Duration::from_secs(20), async {
            while picture_holds_card(&st) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(freed.is_ok(), "the ending leased server never left");
        assert!(!alive(pid), "the stopped reader is gone");
    }

    /// A slot somebody else is looking at is not waited for: the answer comes at once, and it is only
    /// the ending server that can still make it her reader.
    #[tokio::test]
    async fn the_card_is_read_without_waiting_for_the_slot() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(&dir, "http://127.0.0.1:11434/v1", None, None);
        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), true).await;
        assert!(picture_holds_card(&st));

        // Held by another share's look: the read of the card does not queue behind it.
        let mut slot = st.share.vision.lock().await;
        let started = Instant::now();
        assert!(
            !picture_holds_card(&st),
            "a slot somebody holds is looked at another way, not waited for"
        );
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "the read waited {:?}",
            started.elapsed()
        );

        // Ending, and the slot still held: the ending is seen without any wait.
        drop(slot.take());
        assert!(picture_holds_card(&st));
    }

    /// A managed endpoint took no lease of itself, so nothing of ours holds the card. A lease this machine took
    /// while that address was set does hold it — a notebook's picture read is how — and the turn that wants the
    /// card is told so rather than being sent at a server that is busy (TC-C038 round 6, finding 2).
    #[tokio::test]
    async fn a_managed_vision_endpoint_holds_no_card_until_this_machine_leases_one() {
        let dir = tempfile::tempdir().unwrap();
        let st = app(
            &dir,
            "http://127.0.0.1:11434/v1",
            Some("http://127.0.0.1:9/v1"),
            None,
        );
        assert!(
            !picture_holds_card(&st),
            "the owner's URL is not itself a lease of ours"
        );

        let (child, pid) = server_child();
        put_leased_server(&st, child, Some(pid as i32), true).await;
        assert!(
            picture_holds_card(&st),
            "this machine leased the card for a picture read and says it did not"
        );
    }
}
