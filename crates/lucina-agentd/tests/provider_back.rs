//! VS-C130: the service notices when a provider that ran out takes work again, says it, and sets
//! what waited for it going.
//!
//! The watch (`manager/provider_back.rs`) is driven here with a clock the test hands in
//! ([`Manager::watch_pass`]), stand-in providers, a stand-in `lane` and a notify server of the test's
//! own, so a scenario says what really happens rather than what a mock hopes for.
//!
//! | Scenario | Fails when |
//! |---|---|
//! | `a_provider_is_told_back_at_the_time_it_promised` | the watch only looks when somebody tries the provider, as it did before: no question at the reset time, no `provider_back`, no notice, the breaker stays shut |
//! | `a_provider_that_came_back_earlier_than_said_is_told_early` | the watch trusts the said reset time over the ten-minute pace and sleeps through the free provider |
//! | `back_and_out_again_within_five_minutes_is_told_once` | every good answer is announced, and an owner whose provider flipped gets a notice each minute |
//! | `two_accounts_of_one_provider_are_one_notice` | each account pushes its own notice for the same provider |
//! | `a_restart_keeps_what_the_watch_knew` | the outage lives only in memory: after a restart nothing is asked, nothing is said, and the log is empty |
//! | `a_dead_login_is_not_asked_and_says_sign_in_once` | the watch spends a provider run on a login that cannot answer, and repeats the same "sign in" every tick |
//! | `a_provider_that_costs_money_is_never_asked` | `free_only` is not honoured, and checking whether a paid provider is back costs the owner money |
//! | `what_waited_goes_in_order_and_at_a_pace` | everything stopped on a provider is thrown at it at once, over the two-a-minute pace |
//! | `an_archived_run_is_left_alone` | the watch continues runs the owner closed or another agent took on |
//! | `quiet_settings_say_nothing_and_set_nothing_going` | `notify_provider_back` / `resume_on_provider_back` off still pushes and still starts runs |
//! | `a_lane_goes_on_when_the_installed_lane_says_so` | the cooldown marker is left in place, so the lane keeps refusing after it is free |
//! | `no_lane_binary_means_only_providers_are_followed` | a service without `lane` loses its provider watch too, or crashes on the missing binary |

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use lucina_agentd::lane::LaneConfig;
use lucina_agentd::manager::{CapsConfig, CreateRequest, Manager, Options, WorkConfig};
use lucina_agentd::notify::{Notifier, TOKEN_ENV, URL_ENV};
use lucina_agentd::provider::{
    EventSink, Provider, ProviderError, ProviderInfo, Session, SessionConfig,
};
use lucina_agentd::store::Store;
use lucina_agents::types::{Capabilities, PersistenceHandle, RuntimeInfo};
use lucina_agents::{AgentStatus, PermissionResponse, StreamEvent};
use serde_json::{json, Value};
use tokio::sync::broadcast;

// -- one scenario at a time ------------------------------------------------------------

/// The watch keeps its outages in one place per process, which is what one service means. A test
/// binary runs several scenarios at once, so they take turns here: the state file, `HOME` and the
/// settings path belong to whoever holds this.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

/// `HOME` and the service's config file, pointed at a scenario's own directory and put back after it.
struct Scrub {
    home: Option<std::ffi::OsString>,
    config: Option<std::ffi::OsString>,
}

impl Scrub {
    fn to(home: &Path, config: &Path) -> Scrub {
        let scrub = Scrub {
            home: std::env::var_os("HOME"),
            config: std::env::var_os(lucina_agentd::config::SERVICE_CONFIG_ENV),
        };
        std::env::set_var("HOME", home);
        std::env::set_var(lucina_agentd::config::SERVICE_CONFIG_ENV, config);
        scrub
    }
}

impl Drop for Scrub {
    fn drop(&mut self) {
        put("HOME", self.home.take());
        put(
            lucina_agentd::config::SERVICE_CONFIG_ENV,
            self.config.take(),
        );
        fn put(key: &str, value: Option<std::ffi::OsString>) {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn scratch() -> tempfile::TempDir {
    let base = std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/nez/scratch/tmp"));
    let _ = std::fs::create_dir_all(&base);
    tempfile::tempdir_in(base).expect("scenario directory")
}

/// A quota failure that says when it lifts, in the shape the providers really answer with.
fn quota_error(reset: DateTime<Utc>) -> String {
    format!(
        "You've hit your usage limit · resets_at={}",
        reset.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    )
}

const AUTH: &str = "Failed to authenticate: OAuth session expired and could not be refreshed";

// -- stand-in providers ----------------------------------------------------------------

/// What the next turn of a stand-in provider does: `None` answers `ok`, `Some` fails with that error.
type Failure = Arc<Mutex<Option<(String, Option<String>)>>>;

#[derive(Clone)]
struct StandIn {
    id: String,
    starts: Arc<AtomicUsize>,
    /// The sessions the watch's question opened: they sit in the service's `probe` directory, which
    /// is how a scenario tells a question apart from a run.
    asks: Arc<AtomicUsize>,
    failure: Failure,
}

impl StandIn {
    fn new(id: &str) -> StandIn {
        StandIn {
            id: id.into(),
            starts: Arc::new(AtomicUsize::new(0)),
            asks: Arc::new(AtomicUsize::new(0)),
            failure: Arc::new(Mutex::new(None)),
        }
    }

    fn free(&self) {
        *self.failure.lock().unwrap() = None;
    }

    /// Fail every turn with this error until [`StandIn::free`] is called.
    fn blocks(&self, error: &str, code: Option<&str>) {
        *self.failure.lock().unwrap() = Some((error.into(), code.map(str::to_string)));
    }

    fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }

    fn asks(&self) -> usize {
        self.asks.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Provider for StandIn {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: self.id.clone(),
            label: self.id.clone(),
            default_mode_id: None,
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
        if config.cwd.ends_with("/probe") {
            self.asks.fetch_add(1, Ordering::SeqCst);
        }
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(StandInSession {
            provider: self.clone(),
            events,
        }))
    }

    async fn resume_session(
        &self,
        h: &PersistenceHandle,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        let _ = h;
        self.create_session(config, events).await
    }
}

struct StandInSession {
    provider: StandIn,
    events: EventSink,
}

#[async_trait]
impl Session for StandInSession {
    fn session_id(&self) -> String {
        "stand-in".into()
    }

    async fn start_turn(
        &self,
        _prompt: &str,
        _client_message_id: Option<String>,
    ) -> Result<String, ProviderError> {
        let turn = uuid::Uuid::new_v4().to_string();
        let id = self.provider.id.clone();
        let _ = self.events.send(StreamEvent::TurnStarted {
            provider: id.clone(),
            turn_id: Some(turn.clone()),
        });
        let failure = self.provider.failure.lock().unwrap().clone();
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

    async fn close(&self) {}

    fn runtime_info(&self) -> RuntimeInfo {
        RuntimeInfo {
            provider: self.provider.id.clone(),
            session_id: Some("stand-in".into()),
            model: None,
            thinking_option_id: None,
            mode_id: None,
            extra: None,
        }
    }

    fn persistence(&self) -> PersistenceHandle {
        PersistenceHandle {
            provider: self.provider.id.clone(),
            session_id: "stand-in".into(),
            native_handle: None,
            metadata: None,
        }
    }

    fn current_mode(&self) -> Option<String> {
        None
    }
}

// -- the service under test ------------------------------------------------------------

/// The notify server a scenario reads: what the owner would have got on his phone.
struct Pushes(Arc<Mutex<Vec<Value>>>);

impl Pushes {
    fn titles(&self) -> Vec<String> {
        self.seen()
            .iter()
            .map(|p| p["title"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn bodies(&self) -> Vec<String> {
        self.seen()
            .iter()
            .map(|p| p["body"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn keys(&self) -> Vec<String> {
        self.seen()
            .iter()
            .map(|p| p["dedupKey"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// What the server holds, without taking it: a scenario reads the same notices again below.
    fn seen(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }

    /// What the server holds, and empty it: for a scenario that counts the notices of one pass.
    fn taken(&self) -> Vec<Value> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

/// A service with stand-in providers, its own state directory, and a notify server of ours.
struct World {
    dir: tempfile::TempDir,
    m: Manager,
    pushes: Pushes,
    /// What the service's stream published: caught from the moment the scenario's service was made,
    /// because a journal numbers its events from the wall clock and cannot be read from `0`.
    live: Mutex<broadcast::Receiver<Arc<lucina_agentd::journal::Sequenced>>>,
    seen: Mutex<Vec<Value>>,
    /// So each run of a scenario gets its own directory.
    runs: Arc<AtomicUsize>,
    /// `HOME` and the settings path, back to the real ones when the scenario ends.
    _scrub: Scrub,
}

impl World {
    async fn start(providers: Vec<Arc<dyn Provider>>) -> World {
        World::with(providers, None, "").await
    }

    /// `lane`: the path of the installed `lane`, and nothing else about it; `settings`: the
    /// service config text the daemon reads.
    async fn with(
        providers: Vec<Arc<dyn Provider>>,
        lane: Option<PathBuf>,
        settings: &str,
    ) -> World {
        let dir = scratch();
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let config = dir.path().join("config.toml");
        std::fs::write(&config, settings).unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let _scrub = Scrub::to(&home, &config);
        let (url, pushes) = notify_server().await;
        std::env::set_var(URL_ENV, &url);
        std::env::set_var(TOKEN_ENV, "svc_test");
        let options = Options {
            notifier: Notifier::from_env(),
            caps: CapsConfig {
                per_caller: 1000,
                per_minute: 1000,
                host: 1000,
            },
            breaker_file: Some(state.join("provider-breaker.json")),
            work: WorkConfig {
                lane,
                ..WorkConfig::default()
            },
            ..Options::default()
        };
        let m = Manager::open_with(
            Store::open(&state).unwrap(),
            providers,
            LaneConfig::default(),
            options,
        )
        .unwrap();
        std::env::remove_var(URL_ENV);
        std::env::remove_var(TOKEN_ENV);
        let sub = m.journal().subscribe(None);
        World {
            dir,
            m,
            pushes: Pushes(pushes),
            live: Mutex::new(sub.live),
            seen: Mutex::new(Vec::new()),
            runs: Arc::new(AtomicUsize::new(0)),
            _scrub,
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// A run of `provider` that stops on it, in a directory of its own. Two runs in one directory
    /// would say the older one was replaced by the newer, which is a thing the watch leaves alone.
    /// `by` is the caller: `device:pad` is the owner's own run, which goes on first.
    async fn errored(&self, provider: &str, by: Option<&str>) -> String {
        self.run_with(provider, by, &[]).await
    }

    /// As [`World::errored`], with labels the run starts with — `lucina.continued-on` for a run
    /// another agent has taken on, which the watch must not touch.
    async fn run_with(&self, provider: &str, by: Option<&str>, extra: &[(&str, &str)]) -> String {
        let n = self.runs.fetch_add(1, Ordering::SeqCst);
        let cwd = self.dir.path().join(format!("run{n}"));
        std::fs::create_dir_all(&cwd).unwrap();
        let mut req = CreateRequest {
            provider: provider.into(),
            cwd: cwd.display().to_string(),
            prompt: Some("go".into()),
            created_by: by.map(str::to_string),
            ..CreateRequest::default()
        };
        req.labels.insert("lucina.test".into(), "1".into());
        for (k, v) in extra {
            req.labels.insert((*k).to_string(), (*v).to_string());
        }
        let snap = self.m.create(req).await.expect("create");
        until("the run stopped on the provider", || {
            self.status(&snap.id) == AgentStatus::Error
        })
        .await;
        snap.id
    }

    /// The scenario's own runs, oldest first, by the label `errored` gives them.
    fn runs_of(&self) -> Vec<String> {
        let mut list: Vec<(String, String)> = self
            .m
            .snapshots(true)
            .into_iter()
            .filter(|a| a.labels.contains_key("lucina.test"))
            .map(|a| (a.created_at.clone(), a.id))
            .collect();
        list.sort();
        list.into_iter().map(|(_, id)| id).collect()
    }

    fn status(&self, id: &str) -> AgentStatus {
        self.m
            .snapshots(true)
            .into_iter()
            .find(|a| a.id == id)
            .expect("agent")
            .status
    }

    /// Take what the stream published since the last look and keep it for the scenario.
    fn drain(&self) {
        let mut live = self.live.lock().unwrap();
        let mut seen = self.seen.lock().unwrap();
        while let Ok(e) = live.try_recv() {
            if let Ok(v) = serde_json::from_str::<Value>(&e.data) {
                seen.push(v);
            }
        }
    }

    /// The `provider_back` events the service has published, oldest first.
    fn backs(&self) -> Vec<Value> {
        self.drain();
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v["type"] == json!("provider_back"))
            .cloned()
            .collect()
    }

    /// One pass of the watch at `now`, with a moment for the notice it sends in the background.
    async fn pass(&self, now: DateTime<Utc>) {
        self.m.watch_pass(now).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        self.drain();
    }

    /// Wait for `n` notices to reach our notify server: the service sends them in the background, so
    /// a scenario reads them once they have actually arrived.
    async fn waits_for(&self, n: usize) {
        until("notices at the notify server", || self.pushes.count() >= n).await;
    }
}

/// The notify server: it collects what the service posts.
async fn notify_server() -> (String, Arc<Mutex<Vec<Value>>>) {
    use axum::extract::State as AxumState;
    use axum::routing::post;
    use axum::Json;
    use tokio::net::TcpListener;

    let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let app = axum::Router::new().route(
        "/v1/notify",
        post(
            |AxumState(s): AxumState<Arc<Mutex<Vec<Value>>>>, Json(b): Json<Value>| async move {
                s.lock().unwrap().push(b);
            },
        )
        .with_state(seen.clone()),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen)
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The lines of an agent's timeline, as text.
fn timeline(w: &World, id: &str) -> Vec<String> {
    w.m.timeline(id, 0, 0)
        .unwrap()
        .1
        .into_iter()
        .filter_map(|r| match r.item {
            lucina_agents::TimelineItem::Notification { message, .. } => Some(message),
            lucina_agents::TimelineItem::UserMessage { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

// -- settings --------------------------------------------------------------------------

/// The service's config file, as a scenario wants it. The watch's keys sit at the root of the
/// daemon's own `config.toml`, beside `full_access_providers` and the rest.
fn config(free_only: &[&str], notify_back: bool, notify_out: bool, resume: bool) -> String {
    let mut out = String::new();
    if !free_only.is_empty() {
        out.push_str(&format!(
            "free_only = [{}]\n",
            free_only
                .iter()
                .map(|f| format!("\"{f}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    out.push_str(&format!("notify_provider_back = {notify_back}\n"));
    out.push_str(&format!("notify_provider_out = {notify_out}\n"));
    out.push_str(&format!("resume_on_provider_back = {resume}\n"));
    out
}

// -- the scenarios ---------------------------------------------------------------------

/// Points 1, 2, 3 and 4 together: the question at the said reset time plus a minute, the breaker
/// opening, the notice to the owner, the message to the agents that stopped on it, the event for the
/// pages, and the run that goes on.
///
/// Fails when the watch only looks when somebody tries the provider, as it did before VS-C130: the
/// question is never asked, so nothing after it happens.
#[tokio::test]
async fn a_provider_is_told_back_at_the_time_it_promised() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::start(vec![qoder.clone()]).await;
    let reset = Utc::now() + chrono::Duration::seconds(2);
    qoder.blocks(&quota_error(reset), Some("quota"));
    let stopped = w.errored("qoder", None).await;
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;

    // The pass that finds it out. Nothing is asked yet: the reset time plus a minute is later.
    w.pass(Utc::now()).await;
    assert_eq!(
        qoder.asks(),
        0,
        "the watch did not ask a provider that is out"
    );
    let outages = w.m.watch_snapshot()["outages"].as_array().unwrap().clone();
    assert_eq!(outages.len(), 1, "the outage is followed");
    assert_eq!(outages[0]["provider"], json!("qoder"));
    assert!(
        outages[0]["expectedBack"] != Value::Null,
        "the said reset time is kept: {:?}",
        outages[0]
    );
    w.waits_for(1).await;
    let bodies = w.pushes.bodies();
    assert!(
        bodies.iter().any(|b| b.starts_with("Qoder is out about")),
        "the owner hears it is out and when: {bodies:?}"
    );

    // The promised time has passed; the watch asks one minute after it.
    until("the promised time has passed", || Utc::now() > reset).await;
    qoder.free();
    w.pass(reset + chrono::Duration::seconds(61)).await;

    assert!(
        !w.m.tripped_providers().contains_key("qoder"),
        "the good answer opened the provider"
    );
    let backs = w.backs();
    assert_eq!(backs.len(), 1, "one provider_back event: {backs:?}");
    assert_eq!(
        qoder.asks(),
        1,
        "one session asked it, and no run was started to do it"
    );
    assert_eq!(backs[0]["provider"], json!("qoder"));
    assert_eq!(
        backs[0]["waiting"],
        json!(1),
        "the run that stopped on the quota waited for it"
    );
    assert_eq!(
        backs[0]["resumed"],
        json!(1),
        "and it went on: {:?}",
        backs[0]
    );
    w.waits_for(2).await;
    let titles = w.pushes.titles();
    assert_eq!(
        titles.len(),
        2,
        "one notice that it is out, one that it is back: {titles:?}"
    );
    assert_eq!(
        titles[1],
        "Qoder is back".to_string(),
        "and the second says it is back"
    );
    let bodies = w.pushes.bodies();
    assert!(
        bodies
            .iter()
            .any(|b| b.starts_with("Out for ") && b.ends_with("paused job goes on.")),
        "the length of the outage and what went on: {bodies:?}"
    );
    assert!(
        w.pushes
            .keys()
            .iter()
            .any(|k| k.starts_with("provider-back:qoder:")),
        "a dedup key per provider and outage: {:?}",
        w.pushes.keys()
    );
    until("the run is going again", || {
        !matches!(w.status(&stopped), AgentStatus::Error)
    })
    .await;
    let lines = timeline(&w, &stopped);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Qoder is back") && l.contains("goes on")),
        "the timeline says why it goes on: {lines:?}"
    );
    let log = w.m.watch_log();
    assert!(
        log.iter()
            .any(|l| l["kind"] == json!("back") && l["provider"] == json!("qoder")),
        "the log holds the coming back: {log:?}"
    );
}

/// Point 1: resets often come earlier than said, so the ten-minute pace asks besides the reset time.
///
/// Fails when the watch waits for the said reset time and nothing else: a provider free after four
/// minutes is still refused an hour later.
#[tokio::test]
async fn a_provider_that_came_back_earlier_than_said_is_told_early() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::start(vec![qoder.clone()]).await;
    let reset = Utc::now() + chrono::Duration::hours(4);
    qoder.blocks(&quota_error(reset), Some("quota"));
    w.errored("qoder", None).await;
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;
    let t0 = Utc::now();
    w.pass(t0).await;
    assert_eq!(qoder.asks(), 0, "the first pass only counts it out");

    // It lifted at once. The watch asks ten minutes in, not four hours in.
    qoder.free();
    w.pass(t0 + chrono::Duration::minutes(10)).await;
    assert_eq!(qoder.asks(), 1, "the pace asked before the promised time");
    assert_eq!(
        w.backs().len(),
        1,
        "and the owner hears it early, not at four o'clock"
    );
    let backs = w.backs();
    assert!(
        backs[0]["outFor"].as_i64().unwrap_or(i64::MAX) < 11 * 60,
        "the notice says how long it was really out, not the four hours it promised: {:?}",
        backs[0]
    );
}

/// Point 2: one good answer followed by a quota within five minutes is not told as back twice; the
/// next notice needs two good answers a minute apart.
///
/// Fails when the watch takes the first good answer at its word: an owner whose provider flips every
/// few minutes gets a notice each time, and his runs are started and stopped on a provider that is
/// not really free.
#[tokio::test]
async fn back_and_out_again_within_five_minutes_is_told_once() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::start(vec![qoder.clone()]).await;
    let reset = Utc::now() + chrono::Duration::seconds(2);
    qoder.blocks(&quota_error(reset), Some("quota"));
    w.errored("qoder", None).await;
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;
    w.pass(Utc::now()).await;
    w.pushes.taken();
    qoder.free();
    let asked = reset + chrono::Duration::seconds(61);
    w.pass(asked).await;
    assert_eq!(
        w.backs().len(),
        1,
        "the first coming back is told: it was not a flap"
    );
    w.waits_for(1).await;
    assert_eq!(w.pushes.taken().len(), 1, "once");

    // It runs out again a minute later, inside the five-minute window.
    qoder.blocks(&quota_error(reset), Some("quota"));
    w.errored("qoder", None).await;
    until("the breaker tripped again", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;
    let t = asked + chrono::Duration::minutes(1);
    w.pass(t).await;
    w.waits_for(1).await;
    w.pushes.taken();
    qoder.free();
    w.pass(t + chrono::Duration::minutes(2)).await;
    assert_eq!(
        w.backs().len(),
        1,
        "a first good answer of a flap opens the provider but is not told as back: {:?}",
        w.backs()
    );
    assert!(
        !w.m.tripped_providers().contains_key("qoder"),
        "it is open all the same, so work is not held up by the caution"
    );

    // The second good answer, a minute later, is what says it is back.
    w.pass(t + chrono::Duration::minutes(3)).await;
    assert_eq!(
        w.backs().len(),
        2,
        "two good answers a minute apart: the second notice"
    );
    assert_eq!(
        w.pushes.count(),
        0,
        "and the owner is not told twice in five minutes: {:?}",
        w.pushes.titles()
    );
}

/// Points 1 and 3a: a login that cannot answer is never asked, and the owner is told to sign in once
/// — not every tick, and not with an "is out until about" the provider cannot answer.
///
/// Fails when the watch spends a provider run on a dead login and repeats the same notice each pass.
#[tokio::test]
async fn a_dead_login_is_not_asked_and_says_sign_in_once() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::start(vec![qoder.clone()]).await;
    qoder.blocks(AUTH, None);
    w.errored("qoder", None).await;
    until("the breaker tripped on the login", || {
        w.m.tripped_providers()
            .get("qoder")
            .is_some_and(|t| t.reason == "authentication")
    })
    .await;

    let t0 = Utc::now();
    w.pass(t0).await;
    w.waits_for(1).await;
    let titles = w.pushes.titles();
    assert_eq!(
        titles,
        vec!["Qoder needs you to sign in".to_string()],
        "one notice, and it asks for a sign-in rather than a wait: {titles:?}"
    );
    assert_eq!(qoder.asks(), 0, "a login that cannot answer is not asked");
    assert_eq!(
        w.m.provider_watch()["qoder"]["deadLogin"],
        json!(true),
        "and the pages say why it is out"
    );

    // The pace comes round twice more. Nothing is asked, and the owner is not told again.
    w.pass(t0 + chrono::Duration::minutes(10)).await;
    w.pass(t0 + chrono::Duration::minutes(20)).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        qoder.asks(),
        0,
        "still not asked, ten and twenty minutes in"
    );
    assert_eq!(
        w.pushes.count(),
        1,
        "the sign-in is said once per outage: {:?}",
        w.pushes.titles()
    );
    let log = w.m.watch_log();
    assert_eq!(
        log.iter()
            .filter(|l| l["kind"] == json!("sign-in") && l["provider"] == json!("qoder"))
            .count(),
        1,
        "one line in the log too: {log:?}"
    );
    assert_eq!(
        w.m.watch_snapshot()["outages"].as_array().unwrap().len(),
        1,
        "and it is still followed"
    );
    assert!(
        w.backs().is_empty(),
        "a login the watch cannot ask has no coming back to tell"
    );
}

/// Point 1: a provider that costs money for a question is never asked. It is followed, and the owner
/// still hears about it when its own source says it is free again.
///
/// Fails when `free_only` is not honoured: every ten minutes the owner pays for asking whether the
/// provider he pays for is working.
#[tokio::test]
async fn a_provider_that_costs_money_is_never_asked() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::with(
        vec![qoder.clone()],
        None,
        &config(&["zen-free"], true, true, true),
    )
    .await;
    let reset = Utc::now() + chrono::Duration::seconds(2);
    qoder.blocks(&quota_error(reset), Some("quota"));
    w.errored("qoder", None).await;
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;

    let t0 = Utc::now();
    w.pass(t0).await;
    w.pass(t0 + chrono::Duration::minutes(10)).await;
    w.pass(t0 + chrono::Duration::minutes(20)).await;
    assert_eq!(
        qoder.asks(),
        0,
        "qoder is not in the list of providers a question is free for"
    );
    assert_eq!(
        w.m.watch_snapshot()["outages"].as_array().unwrap().len(),
        1,
        "it is followed all the same"
    );
    assert_eq!(
        w.m.watch_snapshot()["settings"]["freeOnly"],
        json!(["zen-free"]),
        "and the pages show the list the owner set"
    );

    // A run got through, or the owner cleared it by hand: the watch never asked, and still tells him.
    qoder.free();
    assert!(w.m.clear_provider("qoder"), "the breaker held it");
    w.pass(t0 + chrono::Duration::minutes(21)).await;
    let backs = w.backs();
    assert_eq!(backs.len(), 1, "the source said it is free: {backs:?}");
    assert_eq!(
        qoder.asks(),
        0,
        "and asking it cost nothing because it never happened"
    );
    w.waits_for(1).await;
    assert_eq!(
        w.pushes.titles().last().map(String::as_str),
        Some("Qoder is back"),
        "the owner hears it either way: {:?}",
        w.pushes.titles()
    );
}

/// Point 1: what the watch knew lives in `<state>/provider-watch.json`, so a service started again
/// goes on asking and telling about an outage it never saw begin.
///
/// Fails when the outages live only in memory: after a restart nothing is asked, nothing is said, and
/// `lagent providers log` is empty.
#[tokio::test]
async fn a_restart_keeps_what_the_watch_knew() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::start(vec![qoder.clone()]).await;
    let reset = Utc::now() + chrono::Duration::seconds(2);
    qoder.blocks(&quota_error(reset), Some("quota"));
    w.errored("qoder", None).await;
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;
    let t0 = Utc::now();
    w.pass(t0).await;

    // The service is started again: everything in memory is gone, and only the file is read back.
    w.m.reload_watch_state();
    let file = w.path().join("state").join("provider-watch.json");
    assert!(
        file.is_file(),
        "the watch keeps its file beside the breaker's"
    );
    let outages = w.m.watch_snapshot()["outages"].as_array().unwrap().clone();
    assert_eq!(
        outages.len(),
        1,
        "the outage came back from the file: {outages:?}"
    );
    assert_eq!(outages[0]["provider"], json!("qoder"));
    assert_eq!(
        outages[0]["expectedBack"],
        json!(reset.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        "with the reset time it had been given"
    );
    assert!(
        w.m.watch_log()
            .iter()
            .any(|l| l["kind"] == json!("out") && l["provider"] == json!("qoder")),
        "and so did the log the owner reads: {:?}",
        w.m.watch_log()
    );

    qoder.free();
    w.pass(reset + chrono::Duration::seconds(61)).await;
    assert_eq!(
        w.backs().len(),
        1,
        "the restarted watch still asks, and still tells"
    );
    assert_eq!(
        qoder.asks(),
        1,
        "one question, from the schedule the file kept"
    );
}

/// A run that failed on its own work has nothing to do with its provider coming back (VS-C154).
///
/// Fails when every failed run of a provider counts as waiting for it: then old and unrelated runs start
/// again by themselves the moment the provider answers.
#[tokio::test]
async fn a_run_that_failed_on_its_own_work_is_not_set_going_again() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::start(vec![qoder.clone()]).await;
    qoder.blocks("the parser test does not compile", None);
    let own = w.errored("qoder", None).await;
    assert!(w.m.tripped_providers().is_empty());
    let reset = Utc::now() + chrono::Duration::seconds(2);
    qoder.blocks(&quota_error(reset), Some("quota"));
    let stopped = w.errored("qoder", None).await;
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;
    qoder.free();
    w.pass(reset + chrono::Duration::seconds(61)).await;
    let backs = w.backs();
    assert_eq!(backs.len(), 1, "{backs:?}");
    assert_eq!(backs[0]["resumed"], json!(1), "{:?}", backs[0]);
    until("the stopped run went on", || {
        w.status(&stopped) != AgentStatus::Error
    })
    .await;
    assert_eq!(
        w.status(&own),
        AgentStatus::Error,
        "the other stays as it is"
    );
}

/// An old "queued" mark is not a run that waits: the queue itself says who does (VESTA-150).
///
/// Fails when the mark counts: eighteen runs of weeks ago were told as waiting for Qoder.
#[tokio::test]
async fn an_old_queue_mark_does_not_count_as_waiting() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::start(vec![qoder.clone()]).await;
    qoder.blocks("the parser test does not compile", None);
    w.run_with("qoder", None, &[("lucina.queued", "true")])
        .await;
    let reset = Utc::now() + chrono::Duration::seconds(60);
    qoder.blocks(&quota_error(reset), Some("quota"));
    w.errored("qoder", None).await;
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;
    w.pass(Utc::now()).await;
    let log = w.m.watch_log();
    let out = log.iter().find(|l| l["kind"] == "out").expect("it is out");
    assert_eq!(out["waiting"], json!(1), "only the run that stopped: {out}");
}

/// Point 4: a run the owner closed, or that another agent took on, is left alone.
///
/// Fails when the watch starts everything it can find: the owner's archived run is running again, and
/// the one another agent continued runs twice.
#[tokio::test]
async fn an_archived_run_is_left_alone() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::start(vec![qoder.clone()]).await;
    let reset = Utc::now() + chrono::Duration::seconds(2);
    qoder.blocks(&quota_error(reset), Some("quota"));
    let closed = w.errored("qoder", None).await;
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;
    w.m.archive(&closed).await.expect("archive");

    // The trip the first run left would refuse the create of the second, and the watch has no
    // interest in it: open the provider and let the run fail on its own again.
    w.m.clear_provider("qoder");
    let taken = w
        .run_with(
            "qoder",
            Some("agent:mate"),
            &[("lucina.continued-on", "agent:other")],
        )
        .await;
    until("it ran out again", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;

    qoder.free();
    w.pass(reset + chrono::Duration::seconds(61)).await;

    let backs = w.backs();
    assert_eq!(backs.len(), 1, "the provider is back: {backs:?}");
    assert_eq!(
        backs[0]["resumed"],
        json!(0),
        "and neither of the two runs was the watch's to continue: {:?}",
        backs[0]
    );
    assert_eq!(
        w.status(&closed),
        AgentStatus::Closed,
        "the archived run is still closed"
    );
    assert_eq!(
        w.status(&taken),
        AgentStatus::Error,
        "and so is the handed-on one"
    );
    assert_eq!(
        qoder.starts(),
        3,
        "two runs and the one question, and no session for either of them: {}",
        qoder.starts()
    );
    assert_eq!(qoder.asks(), 1, "the watch asked the provider once");
    w.waits_for(1).await;
    assert!(
        w.pushes
            .bodies()
            .iter()
            .any(|b| b.ends_with("Nothing was waiting.")),
        "and the owner is told that nothing went on: {:?}",
        w.pushes.bodies()
    );
}

/// Point 3a and 4: the settings that turn the notices and the continuing off leave the pages, the log
/// and the stream alone.
///
/// Fails when `notify_provider_back` / `resume_on_provider_back` off also hides the outage, so the
/// owner who does not want pushes cannot see what is out.
#[tokio::test]
async fn quiet_settings_say_nothing_and_set_nothing_going() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::with(vec![qoder.clone()], None, &config(&[], false, true, false)).await;
    let reset = Utc::now() + chrono::Duration::seconds(2);
    qoder.blocks(&quota_error(reset), Some("quota"));
    let stopped = w.errored("qoder", None).await;
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;
    w.pass(Utc::now()).await;
    w.waits_for(1).await;
    assert_eq!(
        w.pushes.count(),
        1,
        "the notice that it ran out is still sent"
    );
    w.pushes.taken();

    qoder.free();
    w.pass(reset + chrono::Duration::seconds(61)).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let backs = w.backs();
    assert_eq!(
        backs.len(),
        1,
        "the pages and the stream still see the coming back: {backs:?}"
    );
    assert_eq!(
        backs[0]["resumed"],
        json!(0),
        "resume_on_provider_back = off starts nothing"
    );
    assert_eq!(
        w.pushes.count(),
        0,
        "notify_provider_back = off pushes nothing"
    );
    assert_eq!(
        w.status(&stopped),
        AgentStatus::Error,
        "the run waits for somebody to try it, as it did before VS-C130"
    );
    assert!(
        !w.m.tripped_providers().contains_key("qoder"),
        "the provider is open all the same"
    );
    assert!(
        w.m.watch_log()
            .iter()
            .any(|l| l["kind"] == json!("back") && l["provider"] == json!("qoder")),
        "and the log holds it: {:?}",
        w.m.watch_log()
    );
}

/// Point 4: what waited goes on oldest first, the owner's run before others, at two a minute, and the
/// ones the pace held back go on at the next minute.
///
/// Fails when everything stopped on a provider is thrown at it at once: the provider that just came
/// back takes four runs at once and runs out again, and the owner's own work waits behind a batch.
#[tokio::test]
async fn what_waited_goes_in_order_and_at_a_pace() {
    let _gate = serial().await;
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::start(vec![qoder.clone()]).await;
    let reset = Utc::now() + chrono::Duration::seconds(2);
    qoder.blocks(&quota_error(reset), Some("quota"));
    let mut ids = Vec::new();
    for by in ["agent:mate", "agent:mate", "agent:mate", "device:pad"] {
        // The trip the run before left behind would refuse this create; the watch follows the outage,
        // not the four runs it took to fill the queue. The last run's trip is left standing.
        w.m.clear_provider("qoder");
        tokio::time::sleep(Duration::from_millis(5)).await;
        ids.push(w.errored("qoder", Some(by)).await);
    }
    let (oldest, middle, newest, mine) = (
        ids[0].clone(),
        ids[1].clone(),
        ids[2].clone(),
        ids[3].clone(),
    );
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;
    qoder.free();

    // The watch asks at the promised reset plus a minute, and what waited goes on with the answer.
    let back_at = reset + chrono::Duration::seconds(61);
    w.pass(back_at).await;
    let backs = w.backs();
    assert_eq!(backs.len(), 1, "one notice for the coming back: {backs:?}");
    assert_eq!(
        backs[0]["waiting"],
        json!(4),
        "it says what waited: {:?}",
        backs[0]
    );
    assert_eq!(
        backs[0]["resumed"],
        json!(2),
        "two a minute, and no more: {:?}",
        backs[0]
    );
    until("the first two went on", || {
        w.status(&mine) != AgentStatus::Error && w.status(&oldest) != AgentStatus::Error
    })
    .await;
    assert_ne!(
        w.status(&mine),
        AgentStatus::Error,
        "the owner's run went first, though it started last"
    );
    assert_ne!(
        w.status(&oldest),
        AgentStatus::Error,
        "then the oldest of the others"
    );
    assert_eq!(
        w.status(&middle),
        AgentStatus::Error,
        "the pace held these back"
    );
    assert_eq!(w.status(&newest), AgentStatus::Error);
    let lines = timeline(&w, &mine);
    assert!(
        lines.iter().any(|l| l.contains("Qoder is back")),
        "the timeline says why it goes on: {lines:?}"
    );
    let back =
        w.m.watch_log()
            .into_iter()
            .find(|l| l["kind"] == json!("back"))
            .expect("a back line");
    assert_eq!(back["resumed"], json!(2), "and the log says how many");

    // The next minute: the two it owed go on, and nothing is owed after that.
    w.pass(back_at + chrono::Duration::minutes(1)).await;
    until("the rest of the queue went on", || {
        w.status(&middle) != AgentStatus::Error && w.status(&newest) != AgentStatus::Error
    })
    .await;
    assert_eq!(w.runs_of().len(), 4, "no run was started besides the four");
}

// -- the scenarios the header names for accounts and for no `lane` --------------------------

const FAKE_AGY: &str = env!("CARGO_BIN_EXE_lucina-fake-agy");

/// An Antigravity profile and its account entry in the manifest, as the pool reads them back.
fn stage_account(home: &Path, id: &str, email: &str) {
    let dir = home.join(".gemini").join(format!("antigravity-cli-{id}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("antigravity-oauth-token"), b"FAKE-TEST-TOKEN\n").unwrap();
    std::fs::write(
        dir.join("cli.log"),
        format!("applyAuthResult: email={email}, authMethod=consumer\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("behavior.json"),
        serde_json::to_string_pretty(&json!({ "log_email": email })).unwrap(),
    )
    .unwrap();
}

fn stage_manifest(home: &Path, accounts: Value) {
    let path = home.join(".config/lucina-agentd/antigravity-accounts.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = json!({ "activeId": "acct-a", "accounts": accounts });
    std::fs::write(path, serde_json::to_string_pretty(&body).unwrap()).unwrap();
}

/// Point 6, "two accounts within 5 minutes": two Antigravity accounts of one provider are held
/// until the same reset; both come back in one pass. The pages and the stream see both comings back,
/// the owner gets one "is back" notice.
///
/// Fails when each account pushes its own notice for the one provider, so the owner is told the same
/// thing twice within a minute.
#[tokio::test]
async fn two_accounts_of_one_provider_are_one_notice() {
    let _gate = serial().await;
    let keep = scratch();
    let home = keep.path().join("agy-home");
    stage_account(&home, "acct-a", "a@example.com");
    stage_account(&home, "acct-b", "b@example.com");
    stage_manifest(
        &home,
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": true, "isDefault": false},
            {"id": "acct-b", "label": "Beta", "email": "b@example.com", "appDataDir": "antigravity-cli-acct-b", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );
    let start = Utc::now();
    let clock_cell = Arc::new(Mutex::new(start));
    let cell = clock_cell.clone();
    let clock: lucina_agentd::providers::antigravity::Clock =
        Arc::new(move || *cell.lock().unwrap());
    let agy = lucina_agentd::providers::antigravity::AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        lucina_agentd::providers::antigravity::AntigravityConfig::default(),
        clock,
    );
    let reset = start + chrono::Duration::seconds(2);
    for id in ["acct-a", "acct-b"] {
        agy.pool().mark_exhausted(id, reset, "quota").unwrap();
    }
    let w = World::start(vec![agy.clone() as Arc<dyn Provider>]).await;

    // Both are held: the pass sees two outages of one provider.
    w.pass(start).await;
    w.pushes.taken();

    // The reset passes, both accounts answer, in one pass.
    let back_at = reset + chrono::Duration::seconds(61);
    *clock_cell.lock().unwrap() = back_at;
    w.pass(back_at).await;
    w.waits_for(1).await;
    assert_eq!(
        w.backs().len(),
        2,
        "each account's coming back is still said to the pages: {:?}",
        w.backs()
    );
    assert_eq!(
        w.pushes.count(),
        1,
        "one notice to the owner for the provider: {:?}",
        w.pushes.titles()
    );
}

/// Point 6, "`lane` absent": a service without a `lane` path, or with one that is not on disk,
/// still follows its providers and says when they are back. Asked of the lane, the watch gets
/// nothing and moves on.
///
/// Fails when the provider watch depends on `lane` being there, or when the missing binary is an
/// error that stops the pass.
async fn follows_a_provider_back_without_lane(lane: Option<PathBuf>) {
    let qoder = Arc::new(StandIn::new("qoder"));
    let w = World::with(vec![qoder.clone()], lane, "").await;
    let reset = Utc::now() + chrono::Duration::seconds(2);
    qoder.blocks(&quota_error(reset), Some("quota"));
    w.errored("qoder", None).await;
    until("the breaker tripped", || {
        w.m.tripped_providers().contains_key("qoder")
    })
    .await;
    w.pass(Utc::now()).await;
    w.pushes.taken();
    qoder.free();
    w.pass(reset + chrono::Duration::seconds(61)).await;
    assert_eq!(
        w.backs().len(),
        1,
        "the provider is followed without a lane: {:?}",
        w.backs()
    );
    w.waits_for(1).await;
}

#[tokio::test]
async fn no_lane_binary_means_only_providers_are_followed() {
    let _gate = serial().await;
    let keep = scratch();
    follows_a_provider_back_without_lane(None).await;
    follows_a_provider_back_without_lane(Some(keep.path().join("no-such-lane"))).await;
}

/// Point 6 and the header's lane row: a lane that is cooling is asked with `lane probe`, and when it
/// answers without a quota its cooldown marker is removed, so it is not seen as out any more. The
/// stand-in `lane` answers from files the scenario writes; the service's own marker is the one it
/// removes.
///
/// Fails when the marker is left in place after the lane is free, so the lane keeps refusing
/// work, or when the lane's probe is never asked at its reset time.
#[tokio::test]
async fn a_lane_goes_on_when_the_installed_lane_says_so() {
    let _gate = serial().await;
    let keep = scratch();
    let quota_flag = keep.path().join("quota-flag");
    let lane_bin = keep.path().join("lane");
    let start = Utc::now();
    let until = start + chrono::Duration::seconds(2);
    // The marker the service reads and removes, in the HOME the scenario gives the service.
    let w = World::with(Vec::new(), Some(lane_bin.clone()), "").await;
    let marker = w.path().join("home/.cache/lane/cooldowns/zen-free.json");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(
        &marker,
        format!(
            "{{\"lane\":\"zen-free\",\"until\":\"{}\"}}\n",
            until.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        ),
    )
    .unwrap();
    std::fs::write(&quota_flag, b"").unwrap();
    let script = format!(
        "#!/bin/sh\n\
         case \"$1\" in\n\
           cooldown) if [ -f '{marker}' ]; then echo '{{\"lane\":\"zen-free\",\"until\":\"{until}\"}}'; fi; exit 0;;\n\
           probe) if [ -f '{flag}' ]; then echo 'quota: zen-free exhausted'; exit 1; fi; echo ok; exit 0;;\n\
           resume-held) echo '[]'; exit 0;;\n\
           *) exit 1;;\n\
         esac\n",
        marker = marker.display(),
        until = until.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        flag = quota_flag.display(),
    );
    common::write_exec(&lane_bin, &script);

    // Out: the cooldown says so, and the question is due at the reset plus a minute.
    w.pass(start).await;
    assert!(w.backs().is_empty(), "not back while the lane is cooling");
    // The lane still answers with a quota: nothing is said.
    let back_at = until + chrono::Duration::seconds(61);
    w.pass(back_at).await;
    assert!(w.backs().is_empty(), "a quota answer is not a coming back");
    std::fs::remove_file(&quota_flag).unwrap();
    w.pass(back_at + chrono::Duration::minutes(11)).await;
    let backs = w.backs();
    assert_eq!(backs.len(), 1, "the lane is told back once: {backs:?}");
    assert!(
        !marker.exists(),
        "its cooldown marker is removed, so the lane takes work again"
    );
    w.waits_for(1).await;
}
