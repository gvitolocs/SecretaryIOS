//! AGENT-01 (2026-11-19): an agent that failed on an expired login kept its provider and
//! MCP processes, and nothing limited how many agents a caller made. Pinned here:
//! - an errored agent's provider process and the processes under it end, the row stays `error`;
//! - an authentication or quota failure trips the provider's breaker, `create` is refused
//!   before anything starts, other providers are untouched, `providers clear` (or a reset time,
//!   or a success) reopens it;
//! - the create caps (per caller live, per caller per minute, host-wide) refuse with 429.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lucina_agentd::lane::LaneConfig;
use lucina_agentd::manager::{
    ActiveTurnBehavior, Caller, CapsConfig, CreateRequest, ForkRequest, Manager, ManagerError,
    Options, ScheduleInput,
};
use lucina_agentd::process::{Proc, Spec};
use lucina_agentd::provider::{
    EventSink, Provider, ProviderError, ProviderInfo, Session, SessionConfig,
};
use lucina_agentd::store::Store;
use lucina_agents::types::{Capabilities, PersistenceHandle, RuntimeInfo};
use lucina_agents::{AgentStatus, PermissionResponse, StreamEvent};
use serde_json::{json, Value};

/// What a fake provider's next turn does: `None` completes, `Some((error, code))` fails.
type Failure = Arc<Mutex<Option<(String, Option<String>)>>>;

#[derive(Clone)]
struct Fake {
    id: &'static str,
    /// Where `provider.pid` and `child.pid` go, when `spawn` is set.
    dir: PathBuf,
    starts: Arc<AtomicUsize>,
    failure: Failure,
    /// Start a real process group: a shell and a `sleep` child.
    spawn: bool,
    /// Turns that stay open until the test ends them (`release_turns`): an agent whose turn is
    /// open is `running`, which is what holds a per-caller cap slot (VS-C119 point 5).
    hold_open: Arc<AtomicBool>,
    hold_count: Arc<AtomicUsize>,
    open_turns: Arc<Mutex<Vec<(EventSink, String)>>>,
    /// The mode this provider reports as its own default (VS-C119: where the full-access rule
    /// says nothing, a run gets the provider's default mode).
    default_mode: Option<&'static str>,
    /// The mode id each session was started with, with the agent it was started for; an empty mode
    /// id is the one that was named none (VS-C119).
    sessions: Arc<Mutex<Vec<(String, String)>>>,
}

impl Fake {
    fn new(id: &'static str, dir: &Path) -> Fake {
        Fake {
            id,
            dir: dir.to_path_buf(),
            starts: Arc::new(AtomicUsize::new(0)),
            failure: Arc::new(Mutex::new(None)),
            spawn: false,
            hold_open: Arc::new(AtomicBool::new(false)),
            hold_count: Arc::new(AtomicUsize::new(0)),
            open_turns: Arc::new(Mutex::new(Vec::new())),
            default_mode: None,
            sessions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn failing(self, error: &str, code: Option<&str>) -> Fake {
        *self.failure.lock().unwrap() = Some((error.into(), code.map(str::to_string)));
        self
    }

    /// Every turn of this provider stays open until `release_turns`.
    fn holding(self) -> Fake {
        self.hold_open.store(true, Ordering::SeqCst);
        self
    }

    /// The next turn of this provider stays open until `release_turns`.
    fn hold_next_turn(&self) {
        self.hold_count.store(1, Ordering::SeqCst);
    }

    /// The mode this provider reports as its own default.
    fn with_default_mode(self, mode: &'static str) -> Fake {
        Fake {
            default_mode: Some(mode),
            ..self
        }
    }

    /// The modes this provider was asked to start `agent`'s sessions in, oldest first. Empty: it
    /// was never asked to start a session for that agent.
    fn session_modes(&self, agent: &str) -> Vec<Option<String>> {
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| id == agent)
            .map(|(_, mode)| {
                if mode.is_empty() {
                    None
                } else {
                    Some(mode.clone())
                }
            })
            .collect()
    }

    /// Ends the turns standing open, so their agents go `idle`.
    fn release_turns(&self) {
        let open: Vec<(EventSink, String)> = std::mem::take(&mut *self.open_turns.lock().unwrap());
        for (events, turn) in open {
            let _ = events.send(StreamEvent::TurnCompleted {
                provider: self.id.to_string(),
                turn_id: Some(turn),
                usage: None,
            });
        }
    }

    fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Provider for Fake {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: self.id.into(),
            label: self.id.into(),
            default_mode_id: self.default_mode.map(str::to_string),
            modes: Vec::new(),
            models: Vec::new(),
            capabilities: Capabilities {
                supports_streaming: true,
                ..Capabilities::default()
            },
            echoes_user_message: false,
        }
    }

    async fn create_session(
        &self,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.sessions.lock().unwrap().push((
            config.agent_id.clone().unwrap_or_default(),
            config.mode_id.clone().unwrap_or_default(),
        ));
        let proc_ = if self.spawn {
            let child = self.dir.join("child.pid");
            let spec = Spec {
                program: "sh".into(),
                args: vec![
                    "-c".into(),
                    format!("sleep 300 & echo $! > {}; wait", child.display()),
                ],
                cwd: self.dir.display().to_string(),
                ..Spec::default()
            };
            let (p, _stdin, _stdout) =
                Proc::spawn(&spec, None).map_err(|e| ProviderError::new(e.to_string()))?;
            std::fs::write(self.dir.join("provider.pid"), p.pid.to_string()).unwrap();
            Some(p)
        } else {
            None
        };
        Ok(Arc::new(FakeSession {
            fake: self.clone(),
            events,
            proc_: tokio::sync::Mutex::new(proc_),
        }))
    }

    async fn resume_session(
        &self,
        _h: &PersistenceHandle,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        self.create_session(config, events).await
    }
}

struct FakeSession {
    fake: Fake,
    events: EventSink,
    proc_: tokio::sync::Mutex<Option<Proc>>,
}

#[async_trait]
impl Session for FakeSession {
    fn session_id(&self) -> String {
        "fake-session".into()
    }

    async fn start_turn(
        &self,
        _prompt: &str,
        _client_message_id: Option<String>,
    ) -> Result<String, ProviderError> {
        let turn = uuid::Uuid::new_v4().to_string();
        let id = self.fake.id.to_string();
        let _ = self.events.send(StreamEvent::TurnStarted {
            provider: id.clone(),
            turn_id: Some(turn.clone()),
        });
        let failure = self.fake.failure.lock().unwrap().clone();
        if failure.is_none()
            && (self.fake.hold_open.load(Ordering::SeqCst)
                || self.fake.hold_count.swap(0, Ordering::SeqCst) > 0)
        {
            self.fake
                .open_turns
                .lock()
                .unwrap()
                .push((self.events.clone(), turn.clone()));
            return Ok(turn);
        }
        let _ = self.events.send(match failure {
            Some((error, code)) => StreamEvent::TurnFailed {
                provider: id,
                turn_id: Some(turn.clone()),
                error,
                code,
                diagnostic: None,
            },
            None => StreamEvent::TurnCompleted {
                provider: id,
                turn_id: Some(turn.clone()),
                usage: None,
            },
        });
        Ok(turn)
    }

    async fn steer(&self, _prompt: &str, _turn: &str) -> Result<bool, ProviderError> {
        Ok(false)
    }

    async fn interrupt(&self) -> Result<(), ProviderError> {
        Ok(())
    }

    async fn respond_permission(
        &self,
        _id: &str,
        _r: PermissionResponse,
    ) -> Result<(), ProviderError> {
        Ok(())
    }

    async fn close(&self) {
        if let Some(mut p) = self.proc_.lock().await.take() {
            p.shutdown(Duration::from_secs(2)).await;
        }
    }

    fn runtime_info(&self) -> RuntimeInfo {
        RuntimeInfo {
            provider: self.fake.id.into(),
            session_id: Some("fake-session".into()),
            model: None,
            thinking_option_id: None,
            mode_id: None,
            extra: None,
        }
    }

    fn persistence(&self) -> PersistenceHandle {
        PersistenceHandle {
            provider: self.fake.id.into(),
            session_id: "fake-session".into(),
            native_handle: None,
            metadata: None,
        }
    }

    fn current_mode(&self) -> Option<String> {
        None
    }
}

const AUTH: &str = "Failed to authenticate: OAuth session expired and could not be refreshed";

fn manager(dir: &Path, providers: &[&Fake], caps: CapsConfig) -> Manager {
    manager_with_lanes(dir, providers, caps, LaneConfig::default())
}

fn manager_with_lanes(
    dir: &Path,
    providers: &[&Fake],
    caps: CapsConfig,
    lanes: LaneConfig,
) -> Manager {
    let state = dir.join("state");
    let options = Options {
        caps,
        breaker_file: Some(state.join("provider-breaker.json")),
        ..Options::default()
    };
    Manager::open_with(
        Store::open(&state).unwrap(),
        providers
            .iter()
            .map(|f| Arc::new((*f).clone()) as Arc<dyn Provider>)
            .collect(),
        lanes,
        options,
    )
    .unwrap()
}

fn roomy() -> CapsConfig {
    CapsConfig {
        per_caller: 1000,
        per_minute: 1000,
        host: 1000,
    }
}

fn request(provider: &str, cwd: &Path, by: Option<&str>) -> CreateRequest {
    CreateRequest {
        provider: provider.into(),
        cwd: cwd.display().to_string(),
        created_by: by.map(str::to_string),
        ..CreateRequest::default()
    }
}

fn status(m: &Manager, id: &str) -> AgentStatus {
    m.snapshots(true)
        .into_iter()
        .find(|a| a.id == id)
        .expect("agent")
        .status
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|s| !s.contains(") Z "))
        .unwrap_or(false)
}

fn pid_in(path: &Path) -> u32 {
    std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn an_errored_agent_releases_its_provider_and_the_processes_under_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = Fake::new("fake-a", dir.path()).failing(AUTH, None);
    fake.spawn = true;
    let m = manager(dir.path(), &[&fake], roomy());
    let snap = m.create(request("fake-a", dir.path(), None)).await.unwrap();
    until("the child pid file", || {
        dir.path().join("child.pid").exists()
    })
    .await;
    until("the child pid", || {
        std::fs::read_to_string(dir.path().join("child.pid")).is_ok_and(|s| !s.trim().is_empty())
    })
    .await;
    let provider = pid_in(&dir.path().join("provider.pid"));
    let child = pid_in(&dir.path().join("child.pid"));
    assert!(
        alive(provider) && alive(child),
        "both run before the failure"
    );

    m.send(&snap.id, "go", ActiveTurnBehavior::Interrupt)
        .await
        .unwrap();
    until("status error", || {
        status(&m, &snap.id) == AgentStatus::Error
    })
    .await;
    until("both processes gone", || !alive(provider) && !alive(child)).await;
    assert_eq!(
        status(&m, &snap.id),
        AgentStatus::Error,
        "the row stays error"
    );
}

#[tokio::test]
async fn an_auth_failure_trips_its_provider_and_clear_reopens_it() {
    let dir = tempfile::tempdir().unwrap();
    let a = Fake::new("fake-a", dir.path()).failing(AUTH, None);
    let b = Fake::new("fake-b", dir.path());
    let m = manager(dir.path(), &[&a, &b], roomy());
    let mut req = request("fake-a", dir.path(), None);
    req.prompt = Some("go".into());
    let first = m.create(req).await.unwrap();
    until("status error", || {
        status(&m, &first.id) == AgentStatus::Error
    })
    .await;
    until("breaker tripped", || {
        m.tripped_providers().contains_key("fake-a")
    })
    .await;
    assert_eq!(a.starts(), 1);

    let refused = m
        .create(request("fake-a", dir.path(), None))
        .await
        .unwrap_err();
    assert!(
        matches!(refused, ManagerError::ProviderUnavailable(_)),
        "{refused}"
    );
    let text = refused.to_string();
    assert!(
        text.contains("fake-a") && text.contains("authentication"),
        "{text}"
    );
    assert!(text.contains("providers clear fake-a"), "{text}");
    assert_eq!(a.starts(), 1, "nothing was spawned for the refused create");

    m.create(request("fake-b", dir.path(), None))
        .await
        .expect("another provider is untouched");

    // The state file survives a restart.
    let again = manager(dir.path(), &[&a, &b], roomy());
    assert!(again.tripped_providers().contains_key("fake-a"));

    assert!(m.clear_provider("fake-a"));
    m.create(request("fake-a", dir.path(), None))
        .await
        .expect("cleared");
    assert_eq!(a.starts(), 2);
}

#[tokio::test]
async fn a_quota_failure_with_a_reset_time_refuses_until_that_time() {
    let dir = tempfile::tempdir().unwrap();
    let reset = chrono::Utc::now() + chrono::Duration::seconds(2);
    let error = format!(
        "You've hit your usage limit · resets_at={}",
        reset.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    let a = Fake::new("fake-a", dir.path()).failing(&error, Some("quota"));
    let m = manager(dir.path(), &[&a], roomy());
    let mut req = request("fake-a", dir.path(), None);
    req.prompt = Some("go".into());
    let first = m.create(req).await.unwrap();
    until("status error", || {
        status(&m, &first.id) == AgentStatus::Error
    })
    .await;
    until("breaker tripped", || {
        m.tripped_providers().contains_key("fake-a")
    })
    .await;
    let refused = m
        .create(request("fake-a", dir.path(), None))
        .await
        .unwrap_err();
    assert!(
        matches!(refused, ManagerError::ProviderUnavailable(_)),
        "{refused}"
    );
    assert!(refused.to_string().contains("quota"), "{refused}");
    tokio::time::sleep(Duration::from_millis(2200)).await;
    m.create(request("fake-a", dir.path(), None))
        .await
        .expect("allowed after the reset time");
}

#[tokio::test]
async fn a_success_clears_a_tripped_provider() {
    let dir = tempfile::tempdir().unwrap();
    let a = Fake::new("fake-a", dir.path()).failing(AUTH, None);
    let m = manager(dir.path(), &[&a], roomy());
    let mut req = request("fake-a", dir.path(), None);
    req.prompt = Some("go".into());
    let first = m.create(req).await.unwrap();
    until("tripped", || m.tripped_providers().contains_key("fake-a")).await;
    // The login is fixed: the same agent's next turn works and clears the breaker.
    *a.failure.lock().unwrap() = None;
    until("status error", || {
        status(&m, &first.id) == AgentStatus::Error
    })
    .await;
    m.send(&first.id, "again", ActiveTurnBehavior::Interrupt)
        .await
        .unwrap();
    until("cleared", || m.tripped_providers().is_empty()).await;
}

#[tokio::test]
async fn the_per_caller_cap_refuses_a_fifth_live_agent_and_closed_ones_do_not_count() {
    let dir = tempfile::tempdir().unwrap();
    // VS-C119 point 5: a slot is held by an agent that is working, so the four agents below
    // keep their turn open (`holding`) instead of finishing it the moment it starts.
    let a = Fake::new("fake-a", dir.path()).holding();
    let caps = CapsConfig {
        per_caller: 4,
        per_minute: 1000,
        host: 1000,
    };
    let m = manager(dir.path(), &[&a], caps);
    let mut ids = Vec::new();
    for _ in 0..4 {
        let mut req = request("fake-a", dir.path(), Some("local"));
        req.prompt = Some("go".into());
        let id = m.create(req).await.unwrap().id;
        until("the agent works", || {
            status(&m, &id) == AgentStatus::Running
        })
        .await;
        ids.push(id);
    }
    let refused = m
        .create(request("fake-a", dir.path(), Some("local")))
        .await
        .unwrap_err();
    assert!(
        matches!(refused, ManagerError::TooManyAgents(_)),
        "{refused}"
    );
    let text = refused.to_string();
    assert!(text.contains("cap 4") && text.contains("local 4"), "{text}");
    assert_eq!(a.starts(), 4, "the refused create started nothing");
    // Another caller has its own count.
    m.create(request("fake-a", dir.path(), Some("agent:x")))
        .await
        .unwrap();
    // Archived agents do not count.
    m.archive(&ids[0]).await.unwrap();
    m.create(request("fake-a", dir.path(), Some("local")))
        .await
        .expect("a slot is free again");
    // And neither does an agent that only waits: end every open turn and the caller is under
    // its cap again with the same agents alive (point 5: idle or errored agents hold no slot).
    a.release_turns();
    until("the agents idle", || {
        m.snapshots(false)
            .iter()
            .all(|s| s.status != AgentStatus::Running)
    })
    .await;
    m.create(request("fake-a", dir.path(), Some("local")))
        .await
        .expect("an idle agent holds no slot");
}

#[tokio::test]
async fn the_host_cap_refuses_a_thirteenth_live_agent() {
    let dir = tempfile::tempdir().unwrap();
    let a = Fake::new("fake-a", dir.path());
    let m = manager(dir.path(), &[&a], CapsConfig::default());
    for caller in ["c1", "c2", "c3"] {
        for _ in 0..4 {
            m.create(request("fake-a", dir.path(), Some(caller)))
                .await
                .unwrap();
        }
    }
    assert_eq!(m.capped_agents(), 12);
    let refused = m
        .create(request("fake-a", dir.path(), Some("c4")))
        .await
        .unwrap_err();
    assert!(
        matches!(refused, ManagerError::TooManyAgents(_)),
        "{refused}"
    );
    let text = refused.to_string();
    assert!(
        text.contains("host") && text.contains("12") && text.contains("c1 4"),
        "{text}"
    );
}

#[tokio::test]
async fn the_per_minute_cap_refuses_a_fifth_create_even_when_the_others_are_closed() {
    let dir = tempfile::tempdir().unwrap();
    let a = Fake::new("fake-a", dir.path());
    let m = manager(dir.path(), &[&a], CapsConfig::default());
    for _ in 0..4 {
        let id = m
            .create(request("fake-a", dir.path(), Some("local")))
            .await
            .unwrap()
            .id;
        m.archive(&id).await.unwrap();
    }
    assert_eq!(m.capped_agents(), 0);
    let refused = m
        .create(request("fake-a", dir.path(), Some("local")))
        .await
        .unwrap_err();
    assert!(
        matches!(refused, ManagerError::TooManyAgents(_)),
        "{refused}"
    );
    assert!(refused.to_string().contains("per window"), "{refused}");
}

#[tokio::test]
async fn agents_the_caps_do_not_count_are_not_refused() {
    // A create that did not come through the route (no `created_by`: a hand-off, a
    // schedule, a helper) is neither counted nor refused.
    let dir = tempfile::tempdir().unwrap();
    let a = Fake::new("fake-a", dir.path());
    let caps = CapsConfig {
        per_caller: 1,
        per_minute: 1,
        host: 1,
    };
    let m = manager(dir.path(), &[&a], caps);
    for _ in 0..3 {
        m.create(request("fake-a", dir.path(), None)).await.unwrap();
    }
}

fn git_dir() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git")
        .arg("-C")
        .arg(d.path())
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    d
}

fn post_create(socket: &Path, cwd: &Path, provider: &str) -> String {
    let body = format!(r#"{{"provider":"{provider}","cwd":"{}"}}"#, cwd.display());
    let out = common::run(std::process::Command::new("curl").args([
        "-s",
        "-o",
        "/dev/null",
        "-w",
        "%{http_code}",
        "--unix-socket",
        &socket.display().to_string(),
        "-X",
        "POST",
        "-H",
        "content-type: application/json",
        "-d",
        &body,
        "http://x/agents",
    ]));
    out.stdout
}

#[test]
fn a_dispatcher_burst_of_29_creates_gets_4_agents_and_25_refusals() {
    let d = common::Daemon::start();
    let work = git_dir();
    let socket = d.socket();
    let cwd = work.path().to_path_buf();
    let handles: Vec<_> = (0..29)
        .map(|_| {
            let (socket, cwd) = (socket.clone(), cwd.clone());
            std::thread::spawn(move || post_create(&socket, &cwd, "mock"))
        })
        .collect();
    let codes: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let ok = codes.iter().filter(|c| *c == "200").count();
    let limited = codes.iter().filter(|c| *c == "429").count();
    assert_eq!((ok, limited), (4, 25), "{codes:?}");
}

/// `lagent <args>` with a deadline: `(exit code, elapsed, stdout, stderr)`; a command still
/// running at the deadline is killed and reports no exit code.
fn lagent_within(
    d: &common::Daemon,
    args: &[&str],
    limit: Duration,
) -> (Option<i32>, Duration, String, String) {
    use std::process::Stdio;
    let t = Instant::now();
    let mut c = std::process::Command::new(common::LAGENT)
        .args(args)
        .env("LUCINA_AGENTD_SOCKET", d.socket())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    loop {
        if let Some(st) = c.try_wait().unwrap() {
            let o = c.wait_with_output().unwrap();
            return (
                st.code(),
                t.elapsed(),
                String::from_utf8_lossy(&o.stdout).into(),
                String::from_utf8_lossy(&o.stderr).into(),
            );
        }
        if t.elapsed() > limit {
            let _ = c.kill();
            let _ = c.wait();
            return (None, t.elapsed(), String::new(), String::new());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The original daemon form: `lagent run` against the mock provider's auth failure. (The 600 s
/// this once took came from the mock's default model, `five-minute-stream`, whose turn
/// really runs five minutes: the hello runs use `e2e-fast-stream`.)
#[test]
fn providers_clear_reopens_a_provider_after_a_login_failure_through_the_daemon() {
    let d = common::Daemon::start();
    let work = git_dir();
    let cwd = work.path().display().to_string();
    let few = Duration::from_secs(10);
    let fast = |provider: &'static str| {
        move |d: &common::Daemon, cwd: &str| {
            lagent_within(
                d,
                &[
                    "run",
                    "--provider",
                    provider,
                    "--model",
                    "e2e-fast-stream",
                    "--cwd",
                    cwd,
                    "hello",
                ],
                Duration::from_secs(30),
            )
        }
    };

    // A failed turn returns at once, with the failure shown; the agent has released its processes.
    let (code, took, out, err) = lagent_within(
        &d,
        &[
            "run",
            "--provider",
            "mock",
            "--cwd",
            &cwd,
            "emit synthetic auth failure",
        ],
        few,
    );
    assert!(code.is_some() && took < few, "run did not return: {took:?}");
    assert!(out.contains("error"), "{out} {err}");
    let id = out
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().next())
        .unwrap()
        .to_string();

    // `wait` and a `send` that waits return at once too, with the error text.
    let (code, took, out, err) = lagent_within(&d, &["wait", &id], few);
    assert!(
        code.is_some() && took < few,
        "wait did not return: {took:?} {out} {err}"
    );
    let (code, took, out, err) =
        lagent_within(&d, &["send", &id, "emit synthetic auth failure"], few);
    assert!(
        code.is_some() && took < few,
        "send did not return: {took:?} {out} {err}"
    );
    assert!(out.contains("Failed to authenticate"), "{out} {err}");

    // The breaker refuses a create for that provider, naming it and how to clear it.
    let (code, _, out, err) = lagent_within(
        &d,
        &["run", "--provider", "mock", "--cwd", &cwd, "hello"],
        few,
    );
    assert!(code.is_some_and(|c| c != 0), "{out}");
    assert!(
        err.contains("mock") && err.contains("providers clear mock"),
        "{err}"
    );

    // Another provider is untouched.
    let (code, took, out, err) = fast("mock-alt")(&d, &cwd);
    assert_eq!(code, Some(0), "{took:?} {out} {err}");

    // Cleared by hand, the provider works again.
    let (code, _, out, err) = lagent_within(&d, &["providers", "clear", "mock"], few);
    assert_eq!(code, Some(0), "{out} {err}");
    let (code, took, out, err) = fast("mock")(&d, &cwd);
    assert_eq!(code, Some(0), "{took:?} {out} {err}");
}

/// LA-C037 (AGENT-08): `GET /providers` carries each provider's breaker, so the owner
/// sees a tripped one.
#[test]
fn get_providers_shows_the_breaker_state_of_every_provider() {
    let d = common::Daemon::start();
    let work = git_dir();
    let cwd = work.path().display().to_string();

    // Every provider starts out closed.
    let list = get_providers(&d.socket());
    assert_eq!(provider(&list, "mock")["breaker"]["state"], "closed");

    let (code, took, out, err) = lagent_within(
        &d,
        &[
            "run",
            "--provider",
            "mock",
            "--cwd",
            &cwd,
            "emit synthetic auth failure",
        ],
        Duration::from_secs(20),
    );
    assert!(
        code.is_some() && took < Duration::from_secs(20),
        "the failing run did not return: {took:?} {out} {err}"
    );

    let list = get_providers(&d.socket());
    let mock = provider(&list, "mock");
    assert_eq!(mock["breaker"]["state"], "open", "{mock}");
    assert_eq!(mock["breaker"]["reason"], "authentication", "{mock}");
    assert!(
        mock["breaker"]["detail"]
            .as_str()
            .is_some_and(|s| s.contains("Failed to authenticate")),
        "{mock}"
    );
    assert!(
        mock["breaker"]["since"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "{mock}"
    );
    assert!(
        mock["breaker"]["until"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "a login failure sets a bounded half-open backoff time: {mock}"
    );
    // The fields a JSON client reads are where they were.
    assert_eq!(mock["id"], "mock");
    assert!(mock["label"].is_string(), "{mock}");
    assert!(mock.get("defaultModeId").is_some(), "{mock}");

    // A provider nobody tripped stays closed.
    assert_eq!(
        provider(&list, "mock-alt")["breaker"],
        json!({"state": "closed"})
    );
}

/// LA-C037 (AGENT-08): `lagent providers` shows the tripped breaker in its BREAKER
/// column, and `--json` passes the API's objects through.
#[test]
fn lagent_providers_shows_the_breaker_column() {
    let d = common::Daemon::start();
    let work = git_dir();
    let cwd = work.path().display().to_string();

    let (code, took, out, err) = lagent_within(
        &d,
        &[
            "run",
            "--provider",
            "mock",
            "--cwd",
            &cwd,
            "emit synthetic auth failure",
        ],
        Duration::from_secs(20),
    );
    assert!(
        code.is_some() && took < Duration::from_secs(20),
        "the failing run did not return: {took:?} {out} {err}"
    );

    let r = d.lagent(&["providers"]);
    assert_eq!(r.code, 0, "{} {}", r.stdout, r.stderr);
    let header = r.stdout.lines().next().unwrap_or_default().to_string();
    assert!(header.contains("BREAKER"), "{header}");
    let row = |id: &str| -> String {
        r.stdout
            .lines()
            .find(|l| l.split_whitespace().next() == Some(id))
            .unwrap_or_else(|| panic!("{id} in the table: {}", r.stdout))
            .to_string()
    };
    let since = provider(&get_providers(&d.socket()), "mock")["breaker"]["since"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let mock_row = row("mock");
    assert!(
        mock_row.contains(&format!("open: authentication since {since}")),
        "{mock_row}"
    );
    assert!(
        mock_row.contains("until "),
        "a login trip shows its bounded backoff time: {mock_row}"
    );
    assert!(row("mock-alt").ends_with("closed"), "{}", row("mock-alt"));
    // The provider's error text is in the API, never in the table.
    assert!(
        !r.stdout.contains("Failed to authenticate"),
        "the table leaks the error text: {}",
        r.stdout
    );

    let passthrough = d.json(&["providers"]);
    let list = passthrough.as_array().cloned().unwrap_or_default();
    assert_eq!(provider(&list, "mock")["breaker"]["state"], "open");
    assert_eq!(provider(&list, "mock-alt")["breaker"]["state"], "closed");

    // `lagent providers clear` is unchanged, and the column goes back to closed.
    let (code, _, out, err) =
        lagent_within(&d, &["providers", "clear", "mock"], Duration::from_secs(10));
    assert_eq!(code, Some(0), "{out} {err}");
    let after = d.lagent(&["providers"]);
    let mock_row = after
        .stdout
        .lines()
        .find(|l| l.split_whitespace().next() == Some("mock"))
        .unwrap_or_default();
    assert!(mock_row.ends_with("closed"), "{mock_row}");
    assert_eq!(
        provider(&get_providers(&d.socket()), "mock")["breaker"],
        json!({"state": "closed"})
    );
}

/// `GET /providers`, parsed.
fn get_providers(socket: &Path) -> Vec<Value> {
    let out = common::run(std::process::Command::new("curl").args([
        "-s",
        "--unix-socket",
        &socket.display().to_string(),
        "http://x/providers",
    ]));
    assert_eq!(out.code, 0, "curl: {}", out.stderr);
    serde_json::from_str(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", out.stdout))
}

fn provider(list: &[Value], id: &str) -> Value {
    list.iter()
        .find(|p| p["id"] == id)
        .unwrap_or_else(|| panic!("no provider {id}: {list:?}"))
        .clone()
}

fn owner() -> Caller {
    Caller::Owner("local".into())
}

#[tokio::test]
async fn a_quota_failure_with_no_next_lane_ends_in_error_and_its_processes_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let mut fake =
        Fake::new("fake-a", dir.path()).failing("You've hit your weekly limit", Some("quota"));
    fake.spawn = true;
    // No lane chain: the hand-off has nobody to hand the run to and ends `exhausted`.
    let m = manager(dir.path(), &[&fake], roomy());
    let mut req = request("fake-a", dir.path(), None);
    req.prompt = Some("do the work".into());
    let snap = m.create(req).await.unwrap();
    until("the processes started", || {
        dir.path().join("provider.pid").exists()
            && std::fs::read_to_string(dir.path().join("child.pid"))
                .is_ok_and(|s| !s.trim().is_empty())
    })
    .await;
    let provider = pid_in(&dir.path().join("provider.pid"));
    let child = pid_in(&dir.path().join("child.pid"));
    until("status error", || {
        status(&m, &snap.id) == AgentStatus::Error
    })
    .await;
    until("the hand-off ended exhausted", || {
        m.snapshots(true)
            .into_iter()
            .find(|a| a.id == snap.id)
            .is_some_and(|a| {
                a.labels
                    .get("lucina.handoff")
                    .is_some_and(|v| v == "exhausted")
            })
    })
    .await;
    until("both processes gone", || !alive(provider) && !alive(child)).await;
    assert_eq!(status(&m, &snap.id), AgentStatus::Error);
}

const LANES: &str = r#"
[lanes.mock-a]
kind = "mock"
[lanes.mock-b]
kind = "mock-alt"
[categories]
deep-lucina = ["mock-a", "mock-b"]
"#;

#[tokio::test]
async fn a_hand_off_continuation_is_never_refused_and_never_counted() {
    let dir = tempfile::tempdir().unwrap();
    let failing =
        Fake::new("mock", dir.path()).failing("You've hit your weekly limit", Some("quota"));
    let next = Fake::new("mock-alt", dir.path());
    let m = manager_with_lanes(
        dir.path(),
        &[&failing, &next],
        CapsConfig::default(),
        LaneConfig::parse(LANES).unwrap(),
    );
    let mut held = Vec::new();
    for caller in ["c1", "c2", "c3"] {
        for _ in 0..4 {
            held.push(
                m.create(request("mock-alt", dir.path(), Some(caller)))
                    .await
                    .unwrap()
                    .id,
            );
        }
    }
    assert_eq!(m.capped_agents(), 12, "the host is at its cap");
    // A run that stops on a quota is handed on to the next lane: that create is not refused.
    let mut req = request("mock", dir.path(), None);
    req.prompt = Some("do the work".into());
    let first = m.create(req).await.unwrap();
    until("the continuation", || {
        m.snapshots(true).iter().any(|a| {
            a.labels
                .get("lucina.continued-from")
                .is_some_and(|f| *f == first.id)
        })
    })
    .await;
    assert_eq!(m.capped_agents(), 12, "the continuation does not count");
    let refused = m
        .create(request("mock-alt", dir.path(), Some("c4")))
        .await
        .unwrap_err();
    assert!(
        matches!(refused, ManagerError::TooManyAgents(_)),
        "{refused}"
    );
    // One slot freed: the next create fits, which it would not if the continuation counted.
    m.archive(&held[0]).await.unwrap();
    m.create(request("mock-alt", dir.path(), Some("c4")))
        .await
        .expect("a free slot");
}

#[tokio::test]
async fn a_fork_counts_like_a_create_and_is_refused_over_a_cap() {
    let dir = tempfile::tempdir().unwrap();
    let a = Fake::new("fake-a", dir.path());
    let caps = CapsConfig {
        per_caller: 1,
        per_minute: 1000,
        host: 1000,
    };
    let m = manager(dir.path(), &[&a], caps);
    let mut req = request("fake-a", dir.path(), None);
    req.prompt = Some("history".into());
    let source = m.create(req).await.unwrap();
    until("the source finished", || {
        status(&m, &source.id) == AgentStatus::Idle
    })
    .await;
    // The forked agent has to be working to hold the slot (VS-C119 point 5), so its first
    // turn stays open until the test ends it.
    a.hold_next_turn();
    let forked = m
        .fork(
            &owner(),
            &source.id,
            ForkRequest {
                prompt: Some("carry on".into()),
                ..ForkRequest::default()
            },
        )
        .await
        .expect("the first fork");
    assert_eq!(
        forked
            .agent
            .labels
            .get("lucina.created-by")
            .map(String::as_str),
        Some("local")
    );
    until("the fork works", || {
        status(&m, &forked.agent.id) == AgentStatus::Running
    })
    .await;
    let refused = m
        .fork(&owner(), &source.id, ForkRequest::default())
        .await
        .unwrap_err();
    assert!(
        matches!(refused, ManagerError::TooManyAgents(_)),
        "{refused}"
    );
    assert_eq!(a.starts(), 2, "the refused fork started nothing");
    // The fork that ended its turn holds no slot, so the next one fits.
    a.release_turns();
    until("the fork idles", || {
        status(&m, &forked.agent.id) == AgentStatus::Idle
    })
    .await;
    m.fork(&owner(), &source.id, ForkRequest::default())
        .await
        .expect("a fork that stopped working frees the slot");
}

#[tokio::test]
async fn a_schedule_fire_counts_for_its_owner_and_is_skipped_over_a_cap() {
    let dir = tempfile::tempdir().unwrap();
    let a = Fake::new("fake-a", dir.path());
    let caps = CapsConfig {
        per_caller: 1,
        per_minute: 1000,
        host: 1000,
    };
    let m = manager(dir.path(), &[&a], caps);
    let s = m
        .create_schedule(
            &owner(),
            ScheduleInput {
                prompt: "tick".into(),
                every_ms: Some(3_600_000),
                provider: Some("fake-a".into()),
                cwd: Some(dir.path().display().to_string()),
                archive_on_finish: Some(false),
                ..ScheduleInput::default()
            },
        )
        .unwrap();
    let finished = |n: usize| {
        let m = m.clone();
        let id = s.id.clone();
        move || {
            let runs = m.schedule(&id).unwrap().runs;
            runs.len() == n && runs.last().is_some_and(|r| r.ended_at.is_some())
        }
    };
    m.run_schedule_once(&owner(), &s.id).await.unwrap();
    until("the first fire ended", finished(1)).await;
    let runs = m.schedule(&s.id).unwrap().runs;
    assert_eq!(
        runs[0].status,
        lucina_agents::schedule::RunStatus::Succeeded,
        "{runs:?}"
    );
    assert_eq!(m.capped_agents(), 1, "the fired agent counts");
    // Its owner is now at the per-caller cap: the owner's own agent works, and only an agent
    // that works holds a slot (VS-C119 point 5), so this create's turn is held open.
    a.hold_next_turn();
    let mut hold = request("fake-a", dir.path(), Some("local"));
    hold.prompt = Some("work".into());
    let holder = m.create(hold).await.unwrap();
    until("the owner's agent works", || {
        status(&m, &holder.id) == AgentStatus::Running
    })
    .await;
    let refused = m
        .create(request("fake-a", dir.path(), Some("local")))
        .await
        .unwrap_err();
    assert!(
        matches!(refused, ManagerError::TooManyAgents(_)),
        "{refused}"
    );
    // And the next fire is skipped, with the reason, without taking the scheduler down.
    m.run_schedule_once(&owner(), &s.id).await.unwrap();
    until("the second fire ended", finished(2)).await;
    let runs = m.schedule(&s.id).unwrap().runs;
    assert_eq!(runs[1].status, lucina_agents::schedule::RunStatus::Failed);
    let why = runs[1].error.clone().unwrap_or_default();
    assert!(
        why.contains("Agent create refused") && why.contains("cap 1"),
        "{why}"
    );
    assert_eq!(a.starts(), 2, "the skipped fire started nothing");
    // The owner's agent finishing its turn frees the slot again.
    a.release_turns();
    until("the owner's agent idles", || {
        status(&m, &holder.id) == AgentStatus::Idle
    })
    .await;
    m.create(request("fake-a", dir.path(), Some("local")))
        .await
        .expect("an agent that stopped working holds no slot");
}

// ---------------------------------------------------------------------------------------------
// VS-C119: one rule decides the mode of a run. `create` and `switch_lane` both ask
// `full_access_mode_for_created_by` (see `manager.rs`), so an owner's run keeps its full access
// through a change of lane and nobody else picks it up. `qoder` is listed in
// `full_access_providers` by default and its full mode is `bypass_permissions`; the stand-in
// provider's own default mode here is `ask`.

#[tokio::test]
async fn the_full_access_mode_at_creation_follows_the_agent_s_creator() {
    let dir = tempfile::tempdir().unwrap();
    let q = Fake::new("qoder", dir.path()).with_default_mode("ask");
    let agy = Fake::new("antigravity", dir.path()).with_default_mode("ask");
    let m = manager(dir.path(), &[&q, &agy], roomy());
    for (by, want) in [
        ("local", Some("bypass_permissions")),
        ("device:dev_1", Some("bypass_permissions")),
        ("unknown", Some("ask")),
        ("mcp:hermes", Some("ask")),
        ("service:lucina", Some("ask")),
        ("agent:7", Some("ask")),
    ] {
        let mut req = request("qoder", dir.path(), Some(by));
        req.prompt = Some("do the work".into());
        let snap = m.create(req).await.unwrap();
        until("the session started", || {
            !q.session_modes(&snap.id).is_empty()
        })
        .await;
        let modes = q.session_modes(&snap.id);
        let seen: Vec<Option<&str>> = modes.iter().map(Option::as_deref).collect();
        assert_eq!(seen, vec![want], "created by {by}");
    }
    // The other listed provider gets its own full mode.
    let mut req = request("antigravity", dir.path(), Some("local"));
    req.prompt = Some("do the work".into());
    let snap = m.create(req).await.unwrap();
    until("the session started", || {
        !agy.session_modes(&snap.id).is_empty()
    })
    .await;
    let modes = agy.session_modes(&snap.id);
    assert_eq!(
        modes.iter().map(Option::as_deref).collect::<Vec<_>>(),
        vec![Some("full")],
        "antigravity's full mode"
    );
    // A mode the caller named is kept: the rule only speaks when nobody named one.
    let mut named = request("qoder", dir.path(), Some("local"));
    named.mode_id = Some("plan".into());
    named.prompt = Some("do the work".into());
    let snap = m.create(named).await.unwrap();
    until("the session started", || {
        !q.session_modes(&snap.id).is_empty()
    })
    .await;
    let modes = q.session_modes(&snap.id);
    assert_eq!(
        modes.iter().map(Option::as_deref).collect::<Vec<_>>(),
        vec![Some("plan")],
        "a named mode is kept at creation"
    );
}

const FULL_ACCESS_CHAIN: &str = r#"
[lanes.mock-a]
kind = "mock"
[lanes.qoder]
kind = "command"
[categories]
full-chain = ["mock-a", "qoder"]
[[detectors]]
name = "mock-a-quota"
kinds = ["mock"]
lanes = ["mock-a"]
outcome = "quota"
pattern = 'Requested mock provider failure'
"#;

#[tokio::test]
async fn a_change_of_lane_applies_the_same_full_access_rule() {
    let dir = tempfile::tempdir().unwrap();
    let first = Fake::new("mock", dir.path())
        .failing("Requested mock provider failure", None)
        .with_default_mode("ask");
    let next = Fake::new("qoder", dir.path()).with_default_mode("ask");
    let m = manager_with_lanes(
        dir.path(),
        &[&first, &next],
        roomy(),
        LaneConfig::parse(FULL_ACCESS_CHAIN).unwrap(),
    );
    for (by, want) in [
        ("local", Some("bypass_permissions")),
        ("device:dev_1", Some("bypass_permissions")),
        ("mcp:hermes", Some("ask")),
        ("unknown", Some("ask")),
    ] {
        let mut req = request("mock", dir.path(), Some(by));
        req.chain = Some("full-chain".into());
        req.prompt = Some("do the work".into());
        let snap = m.create(req).await.unwrap();
        until("the run goes on the next lane", || {
            m.snapshots(true)
                .iter()
                .any(|a| a.id == snap.id && a.provider == "qoder")
                && !next.session_modes(&snap.id).is_empty()
        })
        .await;
        let modes = next.session_modes(&snap.id);
        let seen: Vec<Option<&str>> = modes.iter().map(Option::as_deref).collect();
        assert_eq!(seen, vec![want], "created by {by}");
    }
}
