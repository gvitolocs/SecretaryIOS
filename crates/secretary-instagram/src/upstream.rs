//! Everything that leaves the machine.
//!
//! - **API** (`storyview.yodams.com/api/v1/*`): one request at a time with a minimum spacing
//!   (env, default and floor 1000 ms). 429 and 5xx are retried with exponential backoff plus
//!   jitter, honouring `Retry-After`; when the retries run out on a 429 the service refuses to
//!   call the backend again until the `Retry-After` (or a default) has passed, and the client
//!   gets a clean `429 rate_limited`. A background request (`api_get_low`) gives way to the
//!   owner's, but only for `yield_max`, and the gate is never held across a retry's wait: the
//!   owner never waits behind a refresh that is only sitting out a `Retry-After`.
//! - **The backend's own state** ([`BackendState`], TC-C052): a `503` says what is wrong with it
//!   (`state` in its JSON, or in its words for an older backend) and the service remembers it.
//!   While the state is not `ok` nothing is retried at it: the owner's pages come from the store
//!   and `GET /health` is asked no more than twice a `health_interval` whatever the page or poll
//!   rate, and only when health says ready do requests go again. One log line per change, never
//!   one per request. Every answer that says the backend is well — a request it answered, or a
//!   health that named `ok` — also moves the mark [`backend_well_at`](Upstream::backend_well_at)
//!   reads, which is how a caller tells an account's own server error from a backend that cannot
//!   answer anybody (TC-C057, point 1).
//! - **Media** (Instagram CDN): only `*.cdninstagram.com` and `*.fbcdn.net`, https, no
//!   redirects, a small concurrency and a spacing of its own (a CDN is not the rate-limited
//!   API; one request per second would make a profile page take a minute). Streams to a file
//!   and enforces a size limit while it goes.

use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::Instant;

use crate::media::{allowed_cdn_url, ctype_from_url};

#[derive(Debug, Clone)]
pub struct UpstreamConfig {
    /// `https://storyview.yodams.com` (tests: the mock server).
    pub base: String,
    /// Tests only: serve `https://<allowlisted host>/<rest>` from `<override>/<host>/<rest>`.
    pub media_base_override: Option<String>,
    pub timeout: Duration,
    /// A media download as a whole (a video takes longer than an API answer).
    pub media_timeout: Duration,
    pub api_interval: Duration,
    pub media_interval: Duration,
    pub media_concurrency: usize,
    pub user_agent: String,
    /// Retries after the first attempt, for 429 and 5xx on the API.
    pub max_retries: u32,
    pub backoff_base: Duration,
    pub backoff_cap: Duration,
    /// How long to refuse the backend after a 429 with no usable `Retry-After`.
    pub default_block: Duration,
    /// How long a background request gives way to the owner's requests before asking anyway. Long
    /// enough that an owner reloading a page keeps the lane, short enough that a refresh is not
    /// held off the wire for ever (IGB-02).
    pub yield_max: Duration,
    /// How often the backend's `/health` is asked while its state is not `ok` (TC-C052). Requests
    /// of their own are not sent meanwhile, so this is how long it takes the service to notice that
    /// the backend can refresh again.
    pub health_interval: Duration,
    pub max_image_bytes: u64,
    pub max_video_bytes: u64,
}

impl Default for UpstreamConfig {
    fn default() -> Self {
        UpstreamConfig {
            base: instarust_core::BASE_URL.to_string(),
            media_base_override: None,
            timeout: Duration::from_secs(30),
            media_timeout: Duration::from_secs(300),
            api_interval: Duration::from_millis(1000),
            media_interval: Duration::from_millis(250),
            media_concurrency: 2,
            user_agent: "InstaRust/0.1.0".into(),
            max_retries: 2,
            backoff_base: Duration::from_secs(2),
            backoff_cap: Duration::from_secs(30),
            default_block: Duration::from_secs(60),
            yield_max: Duration::from_secs(5),
            health_interval: Duration::from_secs(60),
            max_image_bytes: 32 * 1024 * 1024,
            max_video_bytes: 256 * 1024 * 1024,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    /// The backend refused (after the retries) or is being left alone; seconds to wait.
    #[error("rate limited, retry after {0}s")]
    RateLimited(u64),
    /// A 4xx/5xx from upstream that is not worth retrying (or ran out of retries).
    #[error("upstream status {0}")]
    Status(u16),
    /// This service's own gate would not let the request out: the backend was never asked, so this is
    /// not an answer about the account or the caller's page (TC-C052, finding 1). A caller that asked in
    /// order to check an account stands down on it instead of writing anything off.
    #[error("the backend is not being asked yet")]
    NotReady,
    #[error("upstream unreachable")]
    Network,
    #[error("upstream body too large")]
    TooLarge,
    #[error("host not allowed")]
    Forbidden,
    #[error("upstream sent something that is not an image or video")]
    NotMedia,
}

/// What the backend says about itself, and what the service makes of a `503` that says nothing
/// (docs/instagram.md, "The backend's state").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendState {
    /// It answers, and a refresh brings something.
    Ok,
    /// Its signed-in account is waiting for its holder to confirm it in the Instagram app.
    NeedsAccountCheck,
    /// Its sign-in is gone and only the holder can start it again.
    SessionExpired,
    /// It is being throttled by Instagram.
    Throttled,
    /// It has no signed-in account at all.
    NoSession,
    /// It refused without saying why: the service knows something is wrong, not what.
    Unknown,
}

impl BackendState {
    pub fn as_str(self) -> &'static str {
        match self {
            BackendState::Ok => "ok",
            BackendState::NeedsAccountCheck => "needs_account_check",
            BackendState::SessionExpired => "session_expired",
            BackendState::Throttled => "throttled",
            BackendState::NoSession => "no_session",
            BackendState::Unknown => "unknown",
        }
    }

    fn parse(s: &str) -> Option<BackendState> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "ok" => BackendState::Ok,
            "needs_account_check" => BackendState::NeedsAccountCheck,
            "session_expired" => BackendState::SessionExpired,
            "throttled" => BackendState::Throttled,
            "no_session" => BackendState::NoSession,
            "unknown" => BackendState::Unknown,
            _ => return None,
        })
    }

    /// The two states the owner can do something about, from here (TC-C052).
    pub fn needs_owner(self) -> bool {
        matches!(
            self,
            BackendState::NeedsAccountCheck | BackendState::SessionExpired
        )
    }

    /// What a refusal says about the backend: its `state` field, or for a backend that sends none,
    /// the words it is known to use. Nothing recognisable is `Unknown`.
    fn from_body(body: &str) -> (BackendState, Option<i64>) {
        let said: Option<serde_json::Value> = serde_json::from_str(body).ok();
        if let Some(v) = &said {
            if let Some(s) = v
                .get("state")
                .and_then(|s| s.as_str())
                .and_then(Self::parse)
            {
                return (s, since_of(v));
            }
        }
        let words = body.to_ascii_lowercase();
        let s = if words.contains("challenge required") {
            BackendState::NeedsAccountCheck
        } else if words.contains("session expired") {
            BackendState::SessionExpired
        } else {
            BackendState::Unknown
        };
        (s, said.as_ref().and_then(since_of))
    }
}

/// `since` of an answer, in UTC seconds: a number, or the ISO-8601 text the backend sends.
fn since_of(v: &serde_json::Value) -> Option<i64> {
    let s = v.get("since")?;
    if let Some(n) = s.as_i64() {
        return Some(n);
    }
    let text = s.as_str()?.trim();
    if let Ok(n) = text.parse::<i64>() {
        return Some(n);
    }
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|d| d.timestamp())
}

/// What the backend last said, and how much of this process's knowledge of it is the backend's own.
#[derive(Debug, Clone, Copy)]
struct BackendStatus {
    state: BackendState,
    since: i64,
    /// Whether the backend has *named a state* to this process — set only by [`set_state`](Self::set_state),
    /// where a state is actually stored. The remembered state starts `ok` before any such answer, and the
    /// owner's notices must not read that untouched default as a recovery from a stretch he was already
    /// told about (TC-C052, finding 2).
    seen: bool,
    /// Whether anything at all came back from the backend this process — set by [`mark_heard`](Self::mark_heard)
    /// for any response, even one that named no state. The fresh-process health probe stops on this, so it
    /// does not ask once an interval for the life of a process that only ever meets wordless answers; the
    /// owner's notices do not, because a wordless answer is not a recovery (TC-C052, finding 2).
    reached: bool,
    /// The last moment this process learned the backend was generally well: a request it answered, or a
    /// `GET /health` that named `ok` (TC-C057, point 1). Unlike `since`, which stands at the moment a
    /// state *began*, this moves on every such answer — the question asked of it is whether the backend
    /// said well *since some account last failed*, and a backend that has been well the whole time never
    /// begins being well again. `None` while no answer has said it: the `ok` this starts on is this
    /// service's own default, not the backend's word.
    well_at: Option<i64>,
}

struct Limiter {
    next: Mutex<Instant>,
    interval: Duration,
}

impl Limiter {
    fn new(interval: Duration) -> Limiter {
        Limiter {
            next: Mutex::new(Instant::now()),
            interval,
        }
    }

    /// Wait for this caller's slot (slots are `interval` apart).
    async fn wait(&self) {
        let at = {
            let mut next = self.next.lock().await;
            let at = (*next).max(Instant::now());
            *next = at + self.interval;
            at
        };
        tokio::time::sleep_until(at).await;
    }
}

pub struct Upstream {
    cfg: UpstreamConfig,
    http: reqwest::Client,
    /// Earliest start of the next API request; held across one request and its body, so there is
    /// never more than one in flight. Never held across a retry's wait (IGB-01).
    api_gate: Mutex<Instant>,
    blocked_until: std::sync::Mutex<Option<Instant>>,
    /// What the backend last said about itself (TC-C052).
    status: std::sync::Mutex<BackendStatus>,
    /// The earliest next `/health` call: what keeps the asking to one per interval while the
    /// backend is not answering, however many pages are open.
    health_next: Mutex<Instant>,
    /// When a `GET /backend` poll last handed the health minute back: the cap that stops that route's
    /// client-scheduled poll rate from deciding how often `GET /health` is asked (TC-C052, finding 1).
    health_returned: Mutex<Option<Instant>>,
    media_limiter: Limiter,
    media_slots: Semaphore,
    /// Requests from the owner that are waiting for (or holding) the API gate; the warmer yields
    /// to them, for `yield_max` at most.
    users_waiting: AtomicUsize,
    pub api_requests: AtomicU64,
}

const MAX_JSON: usize = 8 * 1024 * 1024;

/// How much of a refusal is read looking for its `state`.
const MAX_REFUSAL: usize = 16 * 1024;

/// How far back (seconds) the backend's `since` is allowed to run before the service stops trusting
/// it as a notice clock and clamps it (TC-C052, finding 8).
const SINCE_WINDOW_SECS: i64 = 30 * 86_400;

/// How often a background request looks to see whether the owner is done.
const YIELD_STEP: Duration = Duration::from_millis(100);

fn jitter_ms(max: u64) -> u64 {
    let mut b = [0u8; 8];
    if getrandom::fill(&mut b).is_err() || max == 0 {
        return 0;
    }
    u64::from_le_bytes(b) % max
}

/// `Retry-After` in seconds (the delta form; an HTTP date is treated as absent).
fn retry_after(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

/// A refusal's body, read looking for what it says (`state`), and cut off at `max` bytes.
async fn body_text(resp: &mut reqwest::Response, max: usize) -> String {
    let mut body: Vec<u8> = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        if body.len() + chunk.len() > max {
            break;
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8_lossy(&body).into_owned()
}

impl Upstream {
    pub fn new(cfg: UpstreamConfig) -> anyhow::Result<Upstream> {
        let http = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(cfg.user_agent.clone())
            .build()?;
        Ok(Upstream {
            api_gate: Mutex::new(Instant::now()),
            blocked_until: std::sync::Mutex::new(None),
            status: std::sync::Mutex::new(BackendStatus {
                state: BackendState::Ok,
                since: chrono::Utc::now().timestamp(),
                seen: false,
                reached: false,
                well_at: None,
            }),
            health_next: Mutex::new(Instant::now()),
            health_returned: Mutex::new(None),
            media_limiter: Limiter::new(cfg.media_interval),
            media_slots: Semaphore::new(cfg.media_concurrency.max(1)),
            users_waiting: AtomicUsize::new(0),
            api_requests: AtomicU64::new(0),
            cfg,
            http,
        })
    }

    /// Seconds left of a block set by an earlier 429.
    pub fn blocked_for(&self) -> Option<u64> {
        let g = self.blocked_until.lock().unwrap_or_else(|e| e.into_inner());
        let until = (*g)?;
        let now = Instant::now();
        (until > now).then(|| (until - now).as_secs() + 1)
    }

    fn block(&self, secs: u64) {
        let mut g = self.blocked_until.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(Instant::now() + Duration::from_secs(secs));
    }

    /// What the backend said about itself last, and when it entered that state (UTC seconds).
    pub fn backend_status(&self) -> (BackendState, i64) {
        let g = self.status.lock().unwrap_or_else(|e| e.into_inner());
        (g.state, g.since)
    }

    /// Whether anything has come back from the backend at all this process: a state it named, or a bare
    /// answer that named none. The fresh-process health probe stops on this, so it does not ask once an
    /// interval for the life of a process that only ever meets wordless answers (TC-C052, finding 2).
    pub fn backend_heard(&self) -> bool {
        let g = self.status.lock().unwrap_or_else(|e| e.into_inner());
        g.seen || g.reached
    }

    /// Whether the backend has *named a state* to this process. Only the owner's notices read this: after
    /// a restart in the middle of an outage the process may have heard only wordless answers, and must not
    /// fold the untouched `ok` default in as a recovery the owner was owed (TC-C052, finding 2).
    pub fn backend_state_named(&self) -> bool {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).seen
    }

    /// The last moment (UTC seconds) this process learned the backend was generally well — a request it
    /// answered, or a `GET /health` that named `ok` — and `None` while it has heard neither. Whose failure
    /// a server error on one account is comes from this and from when that account last failed: a backend
    /// seen well since then answers everybody else, so its answer about this one is about this one
    /// (TC-C057, point 1). Contact is not enough: an answer that named no state, and an answer that was a
    /// server error, say nothing about the backend being well.
    pub fn backend_well_at(&self) -> Option<i64> {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .well_at
    }

    /// The backend answered a request, whatever it had to say: mark that this process has reached it,
    /// so the fresh-process health probe of [`refresh_backend_if_unheard`](Self::refresh_backend_if_unheard)
    /// stops at the first contact — not only at an answer that named a state (TC-C052, finding 2). It sets
    /// `reached` only, never `seen`: an answer this service cannot place is contact, but it names no state
    /// and so is not the recovery the owner's notices watch for. Reads no state and logs nothing.
    fn mark_heard(&self) {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reached = true;
    }

    /// Move the backend to `state` and mark that the backend was heard. The `since` it gives is
    /// clamped into a plausible window before it is stored: a stamp in the future (a clock running
    /// ahead, or a millisecond value read as seconds) must not mean the owner is never told, and one
    /// far in the past is the backend's guess, not our notice clock (TC-C052, finding 8). One log
    /// line when the state changes; nothing when it is what it already was (TC-C052).
    ///
    /// An answer of `ok` also moves [`well_at`](BackendStatus::well_at) whether or not the state changed:
    /// every request the backend answers, and every health that says ready, is word that it is well
    /// *now* (TC-C057, point 1). The mark is this process's clock, not the `since` the backend carries:
    /// both sides of the comparison TC-C057 makes — this and the moment an account last failed — are
    /// seconds we stamp.
    fn set_state(&self, state: BackendState, since: i64) {
        let now = chrono::Utc::now().timestamp();
        let since = since.clamp(now - SINCE_WINDOW_SECS, now);
        let changed = {
            let mut g = self.status.lock().unwrap_or_else(|e| e.into_inner());
            let changed = g.state != state;
            let reached = g.reached;
            g.seen = true;
            if state == BackendState::Ok {
                g.well_at = Some(now);
            }
            let well_at = g.well_at;
            if changed {
                *g = BackendStatus {
                    state,
                    since,
                    seen: true,
                    reached,
                    well_at,
                };
            }
            changed
        };
        if !changed {
            return;
        }
        match state {
            BackendState::Ok => tracing::info!(state = "ok", "instagram backend state"),
            other => tracing::warn!(state = other.as_str(), "instagram backend state"),
        }
    }

    /// May a request reach the backend now? While its state is not `ok` nothing is retried at it:
    /// `GET /health` is asked at most once an interval and the request goes only when health says
    /// ready (TC-C052). A caller that arrives inside that minute takes the same answer, so a storm
    /// of page views costs one health call and no API calls at all.
    async fn may_ask(&self) -> bool {
        self.health_gate(false).await.0
    }

    /// The warmer's gate before it checks an account: it asks the *same* question a page request asks
    /// ([`health_gate`](Self::health_gate), the one behind [`may_ask`](Self::may_ask)) rather than reading
    /// the remembered state. A backend whose health names a not-ready state is stood down here exactly as
    /// it is for a page, so nothing is checked and no schedule moves through the outage. A backend whose
    /// health this process cannot read (an older one, or a bare refusal that named nothing) leaves the
    /// state at `unknown`/`ok`; reading the state there would stop the warmer for the life of the process,
    /// so instead the health minute this call spent learning nothing is handed back — as
    /// [`refresh_backend_if_waiting`](Self::refresh_backend_if_waiting) did — which makes the account
    /// request the warmer is about to make the one attempt per interval the request path is allowed. That
    /// attempt either succeeds (clearing the state) or lands in the short `backend_retry` (TC-C052, finding 1).
    ///
    /// The question and the request are *one* claim on the slot, not two: the warmer may ask only when the
    /// minute it just spent came back to it. When the hand-back is refused — the one this interval allows
    /// was already spent, by the state route's poll — the slot stands to the end of the minute, so the
    /// warmer would be refused by its own gate a moment after being told it may ask. It stands down
    /// instead, which costs nothing, moves no schedule, and leaves the minute to the owner's pages
    /// ("Owner requests go first", TC-C052, finding 1).
    pub async fn warmer_may_ask(&self) -> bool {
        let (ask, until) = self.health_gate(false).await;
        match until {
            Some(until) => self.give_slot_back(until).await,
            None => ask,
        }
    }

    /// The warmer's *fresh* question about a check that failed: is the backend ready now? TC-C057 asks
    /// whose failure a server error is by whether the backend said well since this account last failed, and
    /// on a deployment the answers that move that mark are the accounts' own checks — one per interval each
    /// — so between two failures of the same name five minutes apart the mark is nearly always too old to
    /// say (round 3, F1). Rather than let a refused name keep the flat retry for ever, the pass asks here.
    ///
    /// It is the same capped question every other caller asks: [`health_gate`](Self::health_gate) with its
    /// early answer for a remembered `ok` skipped, so a backend that has said nothing for a day is actually
    /// asked. The `health_next` slot is what bounds it, and what it bounds is the *process*, not this
    /// caller: one claim per `health_interval`, plus the hand-back that interval allows — one, and only one
    /// — for a minute spent learning nothing, the way [`refresh_backend_if_waiting`] gives its minute back.
    /// Two asks an interval for everybody together is the ceiling TC-C052 left and `tests/backend_state.rs`
    /// measures. A minute another caller is holding is an answer of `false` in itself.
    ///
    /// `true` only when the answer *named a ready state*: a health that named another state says the
    /// backend is not well, and one this service could not read says nothing, so neither excuses an
    /// account. A slot still held by somebody else's minute is `false` too — this process asked a backend it
    /// did not call ready less than an interval ago.
    ///
    /// [`refresh_backend_if_waiting`]: Self::refresh_backend_if_waiting
    pub async fn asked_whether_ready(&self) -> bool {
        match self.health_gate(true).await {
            // The health named no state at all: that is the backend saying nothing about being ready, and
            // the minute it claimed was spent learning nothing, so it goes back to the callers that have a
            // request to make with it (TC-C052, N1).
            (_, Some(until)) => {
                self.give_slot_back(until).await;
                false
            }
            // `true` with no deadline is the health that named `ok`; `false` is one that named a state that
            // is not ready, or a minute that was somebody else's to spend.
            (ready, None) => ready,
        }
    }

    /// The gate behind [`may_ask`](Self::may_ask). The `bool` is whether a request may go now; the
    /// `Option` is the deadline this caller set on the one slot when it claimed it and `GET /health`
    /// named no state — a minute spent learning nothing, which a caller that came only to learn hands
    /// back (TC-C052, N1). `even_when_unheard` asks a process whose remembered `ok` is still the
    /// default rather than an answer (TC-C052, N5).
    async fn health_gate(&self, even_when_unheard: bool) -> (bool, Option<Instant>) {
        if !even_when_unheard && self.backend_status().0 == BackendState::Ok {
            return (true, None);
        }
        let claimed = {
            let mut next = self.health_next.lock().await;
            let now = Instant::now();
            if now < *next {
                None
            } else {
                let until = now + self.cfg.health_interval;
                *next = until;
                Some(until)
            }
        };
        let Some(until) = claimed else {
            return (false, None);
        };
        match self.health().await {
            Some((state, since)) => {
                self.set_state(
                    state,
                    since.unwrap_or_else(|| chrono::Utc::now().timestamp()),
                );
                (state == BackendState::Ok, None)
            }
            // A health this service cannot read (an older backend without the route, or an answer
            // that names no state) is no reason to keep the owner's requests from the backend.
            None => (true, Some(until)),
        }
    }

    /// Offer the slot to the next caller again — but only what this one claimed (a page that took it in
    /// the meantime keeps its minute), and at most once per `health_interval`. `GET /backend` is polled
    /// on the web's schedule, on every mount as well as every minute, so handing the minute back without
    /// limit would let that client's poll rate decide how often `GET /health` is asked (TC-C052,
    /// finding 1). The first poll of an interval still leaves its minute to the pages; a second one
    /// inside the same interval keeps what it claimed, which is the pre-round-3 behaviour, so any poll
    /// rate costs at most two asks per interval.
    ///
    /// The answer is whether the slot actually came back: a caller that needs it for a request of its own
    /// (the warmer) does better to stand down when it did not (TC-C052, finding 1).
    async fn give_slot_back(&self, until: Instant) -> bool {
        let now = Instant::now();
        let can_return = {
            let mut returned = self.health_returned.lock().await;
            if returned.is_some_and(|at| now - at < self.cfg.health_interval) {
                false
            } else {
                *returned = Some(now);
                true
            }
        };
        if !can_return {
            return false;
        }
        let mut next = self.health_next.lock().await;
        if *next > until {
            // Someone else claimed a later minute while this one was asking: it is theirs to keep.
            return false;
        }
        *next = now;
        true
    }

    /// `GET /backend` is polled by the web on entry and every minute, but it is not itself a health
    /// poll: until now the remembered state was only ever re-evaluated by page traffic. When that
    /// state is not `ok`, run the same capped `GET /health` a page request would, so a recovery is
    /// learned here instead of only when some store entry goes stale (up to a day) (TC-C052, finding 6).
    ///
    /// It came to learn, so a health that names nothing leaves it knowing no more than before: the
    /// minute it claimed goes back to the owner's pages, which are the callers with a request to make
    /// with it (TC-C052, N1). Because this route is polled on a client's schedule, that hand-back runs
    /// at most once per `health_interval` (see [`give_slot_back`](Self::give_slot_back)), so however
    /// fast any client asks it, the service still asks `GET /health` at most twice an interval
    /// (TC-C052, finding 1).
    pub async fn refresh_backend_if_waiting(&self) {
        if self.backend_status().0 == BackendState::Ok {
            return;
        }
        if let Some(until) = self.health_gate(false).await.1 {
            self.give_slot_back(until).await;
        }
    }

    /// The capped ask for a warmer pass of a process that has heard nothing from the backend yet: the
    /// `ok` it remembers is this process's default, not an answer it received, and `GET /backend`
    /// shows it to the apps (TC-C052, N5). Unlike [`Self::refresh_backend_if_waiting`] this one keeps
    /// the minute it claims — it is a probe of the same rate as every other ask. It ends at the first
    /// contact with the backend, not only at an answer that named a state: [`mark_heard`](Self::mark_heard)
    /// sets the flag when any request reaches it, so a `/health` that names nothing does not leave the
    /// probe asking once an interval for the life of the process (TC-C052, finding 2).
    pub async fn refresh_backend_if_unheard(&self) {
        if self.backend_heard() {
            return;
        }
        let _ = self.health_gate(true).await;
    }

    /// `GET /health`: the state it names (with the moment it says it began), or `None` when the
    /// answer names none.
    async fn health(&self) -> Option<(BackendState, Option<i64>)> {
        let url = format!("{}/health", self.cfg.base.trim_end_matches('/'));
        let mut resp = self.http.get(&url).send().await.ok()?;
        // A degraded backend reports its problem on `/health` with a non-2xx status and the same
        // `state` in the body — the shape the brief itself describes (`503 {"state": …}`). So read
        // and honour a named state before the status, and only treat health as unreadable when it
        // names nothing (an older backend with no such route, or an answer with no state in it).
        let said = BackendState::from_body(&body_text(&mut resp, MAX_REFUSAL).await);
        (said.0 != BackendState::Unknown).then_some(said)
    }

    /// `GET <base><path_and_query>` for the owner, the body as text. Owner requests go first:
    /// the background warmer (`api_get_low`) waits until none is pending.
    pub async fn api_get(&self, path_and_query: &str) -> Result<String, UpstreamError> {
        struct Pending<'a>(&'a AtomicUsize);
        impl Drop for Pending<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.users_waiting.fetch_add(1, Ordering::SeqCst);
        let _pending = Pending(&self.users_waiting);
        self.api_get_inner(path_and_query).await
    }

    /// The same request for the background warmer: yields to any owner request, and shares the one
    /// gate, spacing, backoff and 429 block. The yielding has a deadline: an owner who keeps
    /// reloading a page must not hold a refresh off the wire for ever, and a refresh that never
    /// asks is a refresh that never ends (IGB-02).
    pub async fn api_get_low(&self, path_and_query: &str) -> Result<String, UpstreamError> {
        let until = Instant::now() + self.cfg.yield_max;
        while self.users_waiting.load(Ordering::SeqCst) > 0 && Instant::now() < until {
            tokio::time::sleep(YIELD_STEP).await;
        }
        self.api_get_inner(path_and_query).await
    }

    /// How long a media download may take: a `.part` file older than this belongs to no request.
    pub fn media_timeout(&self) -> Duration {
        self.cfg.media_timeout
    }

    /// The request, and one log line with how long it took (the queue for the gate included):
    /// the backend is what makes a page slow, and the request log has only the route.
    async fn api_get_inner(&self, path_and_query: &str) -> Result<String, UpstreamError> {
        // The backend is waiting for someone else: nothing is sent and nothing is logged here — the
        // one line for the state change is the line for it, and the store answers the page (TC-C052).
        // The refusal is this service's own, so it is never shaped like an answer from the backend:
        // a caller that meant to check an account must not read it as one (TC-C052, finding 1).
        if !self.may_ask().await {
            return Err(UpstreamError::NotReady);
        }
        let started = Instant::now();
        let mut attempts = 0u32;
        let r = self.api_call(path_and_query, &mut attempts).await;
        // The path without the account or the cursor: `/api/v1/users/{u}/bundle` -> `users/bundle`.
        let parts: Vec<&str> = path_and_query
            .split('?')
            .next()
            .unwrap_or("")
            .trim_start_matches("/api/v1/")
            .split('/')
            .collect();
        let kind: Vec<&str> = match parts.as_slice() {
            ["users", _, rest @ ..] => std::iter::once("users")
                .chain(rest.iter().copied())
                .collect(),
            _ => parts,
        };
        let ms = started.elapsed().as_millis() as u64;
        match &r {
            Ok(_) => tracing::info!(kind = kind.join("/"), ms, attempts, "instagram backend"),
            Err(e) => {
                tracing::warn!(kind = kind.join("/"), ms, attempts, error = %e, "instagram backend")
            }
        }
        r
    }

    async fn api_call(
        &self,
        path_and_query: &str,
        sent_count: &mut u32,
    ) -> Result<String, UpstreamError> {
        if let Some(s) = self.blocked_for() {
            return Err(UpstreamError::RateLimited(s));
        }
        let url = format!("{}{}", self.cfg.base.trim_end_matches('/'), path_and_query);
        // Whether the backend was well when this request started: one that starts while it is
        // waiting for someone else spends no retries on it (TC-C052).
        let was_well = self.backend_status().0 == BackendState::Ok;
        let mut attempt = 0u32;
        loop {
            // One attempt, one holding of the gate: the request and its body, never the wait for
            // the next attempt. An owner request must not queue behind a background refresh that
            // is only sitting out a Retry-After (IGB-01).
            let mut gate = self.api_gate.lock().await;
            // Another caller may have hit a 429 while this one waited for the gate.
            if let Some(s) = self.blocked_for() {
                return Err(UpstreamError::RateLimited(s));
            }
            tokio::time::sleep_until(*gate).await;
            self.api_requests.fetch_add(1, Ordering::Relaxed);
            *sent_count += 1;
            let sent = self
                .http
                .get(&url)
                .header(reqwest::header::ACCEPT, "application/json")
                .send()
                .await;
            *gate = Instant::now() + self.cfg.api_interval;
            let mut resp = match sent {
                Ok(r) => r,
                Err(_) => return Err(UpstreamError::Network),
            };
            let status = resp.status().as_u16();
            // It answered: that is contact enough to end the fresh-process health probe, whether or not
            // this particular answer names a state (TC-C052, finding 2). The branches below still decide
            // what the remembered state is; this only says the backend is there.
            self.mark_heard();
            if (200..300).contains(&status) {
                let mut body = Vec::new();
                while let Some(chunk) = resp.chunk().await.map_err(|_| UpstreamError::Network)? {
                    if body.len() + chunk.len() > MAX_JSON {
                        return Err(UpstreamError::TooLarge);
                    }
                    body.extend_from_slice(&chunk);
                }
                let text = String::from_utf8(body).map_err(|_| UpstreamError::Network)?;
                // It answers: whatever it had to say about itself is over.
                self.set_state(BackendState::Ok, chrono::Utc::now().timestamp());
                return Ok(text);
            }
            let hinted = retry_after(&resp);
            // A 503 is the backend saying what is wrong with it, and a state it names is worth more
            // than a retry: it stands until its holder deals with it. One that says nothing the
            // service can act on (`unknown`, or an `ok` that refused this once) keeps the ordinary
            // 5xx policy (TC-C052).
            if status == 503 {
                let said = BackendState::from_body(&body_text(&mut resp, MAX_REFUSAL).await);
                // A `503` that names `ok` contradicts itself. A refusal never ends a not-ok stretch —
                // only a real answer (the 2xx above) does — so honour a named problem but do not let
                // a contradictory `ok` clear the state the service already has (TC-C052, finding 10).
                if said.0 != BackendState::Ok {
                    self.set_state(
                        said.0,
                        said.1.unwrap_or_else(|| chrono::Utc::now().timestamp()),
                    );
                }
                if !matches!(said.0, BackendState::Unknown | BackendState::Ok) {
                    return Err(UpstreamError::Status(status));
                }
            }
            let retryable = status == 429 || (500..600).contains(&status);
            if !retryable {
                return Err(UpstreamError::Status(status));
            }
            // A request that started while the backend was already waiting for someone else spends
            // no retry budget on it: one attempt, and the store answers the page (TC-C052). A `429`
            // keeps its contract there — the client gets `rate_limited` with the `Retry-After` the
            // backend asked for and the next request is held (TC-C052, finding 7) — but it is not
            // retried either: the one request the gate let out must not become three at a backend that
            // stood down, waited out inside the owner's request (TC-C052, N2).
            if !was_well && self.backend_status().0 != BackendState::Ok {
                if status == 429 {
                    let secs = hinted.unwrap_or(self.cfg.default_block.as_secs()).max(1);
                    self.block(secs);
                    return Err(UpstreamError::RateLimited(secs));
                }
                return Err(UpstreamError::Status(status));
            }
            if attempt < self.cfg.max_retries {
                let backoff = self.cfg.backoff_base * 2u32.pow(attempt)
                    + Duration::from_millis(jitter_ms(
                        (self.cfg.backoff_base.as_millis() as u64 / 4).max(1),
                    ));
                let wait = match hinted {
                    Some(s) => Duration::from_secs(s),
                    None => backoff,
                };
                // A Retry-After beyond the cap is not waited out inside a request.
                if wait <= self.cfg.backoff_cap {
                    attempt += 1;
                    drop(gate);
                    drop(resp);
                    tokio::time::sleep(wait).await;
                    continue;
                }
            }
            return Err(if status == 429 {
                let secs = hinted.unwrap_or(self.cfg.default_block.as_secs()).max(1);
                self.block(secs);
                UpstreamError::RateLimited(secs)
            } else {
                UpstreamError::Status(status)
            });
        }
    }

    /// Where an allowlisted CDN URL is actually requested.
    fn media_target(&self, cdn: &str) -> Result<String, UpstreamError> {
        let url = allowed_cdn_url(cdn).ok_or(UpstreamError::Forbidden)?;
        match &self.cfg.media_base_override {
            None => Ok(url),
            Some(base) => {
                let u = url::Url::parse(&url).map_err(|_| UpstreamError::Forbidden)?;
                let mut out = format!(
                    "{}/{}{}",
                    base.trim_end_matches('/'),
                    u.host_str().unwrap_or(""),
                    u.path()
                );
                if let Some(q) = u.query() {
                    out.push('?');
                    out.push_str(q);
                }
                Ok(out)
            }
        }
    }

    /// Download an allowlisted CDN URL into `dest`. Returns the content type
    /// (`image/…`/`video/…` only) and the byte count. Whatever the outcome — an error, a timeout,
    /// a caller that gave up and dropped this future — no half-written file is left at `dest`.
    pub async fn media_to_file(
        &self,
        cdn: &str,
        dest: &Path,
    ) -> Result<(&'static str, u64), UpstreamError> {
        let mut part = crate::cache::PartGuard::new(dest.to_path_buf());
        let r = self.media_inner(cdn, dest).await;
        if r.is_ok() {
            // Whose file it is now: the caller moves it to its real name.
            part.disarm();
        }
        r
    }

    async fn media_inner(
        &self,
        cdn: &str,
        dest: &Path,
    ) -> Result<(&'static str, u64), UpstreamError> {
        let target = self.media_target(cdn)?;
        let _slot = self
            .media_slots
            .acquire()
            .await
            .map_err(|_| UpstreamError::Network)?;
        self.media_limiter.wait().await;
        let mut resp = self
            .http
            .get(&target)
            .timeout(self.cfg.media_timeout)
            .header(reqwest::header::ACCEPT, "image/*,video/*;q=0.9,*/*;q=0.5")
            .send()
            .await
            .map_err(|_| UpstreamError::Network)?;
        let status = resp.status().as_u16();
        if status == 429 {
            return Err(UpstreamError::RateLimited(
                retry_after(&resp).unwrap_or(30).max(1),
            ));
        }
        if !resp.status().is_success() {
            return Err(UpstreamError::Status(status));
        }
        let header_ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| {
                v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default();
        // The CDN sometimes answers `binary/octet-stream` or `application/octet-stream` for
        // video; then the path extension decides. Anything else (HTML error pages…) is refused.
        let ctype: &'static str = crate::cache::MEDIA_TYPES
            .iter()
            .find(|(_, t)| *t == header_ctype)
            .map(|(_, t)| *t)
            .or_else(|| {
                (header_ctype.is_empty() || header_ctype.contains("octet-stream"))
                    .then(|| ctype_from_url(cdn))
                    .flatten()
            })
            .ok_or(UpstreamError::NotMedia)?;
        let limit = if ctype.starts_with("video/") {
            self.cfg.max_video_bytes
        } else {
            self.cfg.max_image_bytes
        };
        if resp.content_length().is_some_and(|n| n > limit) {
            return Err(UpstreamError::TooLarge);
        }
        let mut file = tokio::fs::File::create(dest)
            .await
            .map_err(|_| UpstreamError::Network)?;
        let mut written: u64 = 0;
        while let Some(chunk) = resp.chunk().await.map_err(|_| UpstreamError::Network)? {
            written += chunk.len() as u64;
            if written > limit {
                return Err(UpstreamError::TooLarge);
            }
            file.write_all(&chunk)
                .await
                .map_err(|_| UpstreamError::Network)?;
        }
        file.flush().await.map_err(|_| UpstreamError::Network)?;
        if written == 0 {
            return Err(UpstreamError::Network);
        }
        Ok((ctype, written))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn asked(server: &MockServer, p: &str) -> usize {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == p)
            .count()
    }

    /// A background refresh parks itself in front of the owner's requests so it cannot take the one
    /// gate from them. Two things must follow: an owner request still goes at once, and the parked
    /// refresh asks before long — a refresh that waits for the owner for ever is an account that
    /// stays "refreshing" for ever (IGB-01, IGB-02).
    #[tokio::test]
    async fn an_owner_call_is_not_blocked_by_a_low_call_yielding_to_another_owner() {
        let server = MockServer::start().await;
        for p in ["/api/v1/users/warm/bundle", "/api/v1/users/open/bundle"] {
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server)
                .await;
        }
        let up = Arc::new(
            Upstream::new(UpstreamConfig {
                base: server.uri(),
                api_interval: Duration::from_millis(1),
                yield_max: Duration::from_millis(1_500),
                ..Default::default()
            })
            .unwrap(),
        );
        // An owner request is pending, and the warmer has stopped in front of it.
        up.users_waiting.fetch_add(1, Ordering::SeqCst);
        let low = {
            let up = up.clone();
            tokio::spawn(async move { up.api_get_low("/api/v1/users/warm/bundle").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(asked(&server, "/api/v1/users/warm/bundle").await, 0);

        let t = Instant::now();
        up.api_get("/api/v1/users/open/bundle").await.unwrap();
        let took = t.elapsed();
        assert!(
            took < Duration::from_millis(300),
            "the owner waited behind the parked refresh: {took:?}"
        );
        assert_eq!(
            asked(&server, "/api/v1/users/warm/bundle").await,
            0,
            "the refresh is still parked, and the owner never noticed it"
        );

        // That owner is still pending: the refresh asks anyway once its yield is up.
        let r = tokio::time::timeout(Duration::from_secs(8), low)
            .await
            .expect("the refresh was starved by the owner")
            .expect("the refresh task died");
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(asked(&server, "/api/v1/users/warm/bundle").await, 1);
    }

    /// The mark TC-C057 asks about moves on **every** answer that says the backend is well, not only on the
    /// one that changed its state: a backend that has been `ok` the whole time changes nothing, and a state
    /// that changed nothing writes no `since`, so reading `since` would leave a long-healthy backend's word
    /// stuck at the moment it recovered — older than every failure since, and every account's own server
    /// error would read as the outage's (TC-C057, point 1).
    #[tokio::test]
    async fn every_answer_that_says_the_backend_is_well_moves_the_mark_of_it() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/users/natgeo/bundle"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"items": []})),
            )
            .mount(&server)
            .await;
        // No retries: the `500` at the end is one request, not three with their waits.
        let up = Upstream::new(UpstreamConfig {
            base: server.uri(),
            api_interval: Duration::from_millis(1),
            max_retries: 0,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            up.backend_well_at(),
            None,
            "the `ok` this process starts on is its own default, not the backend's word"
        );

        up.api_get("/api/v1/users/natgeo/bundle").await.unwrap();
        let first = up
            .backend_well_at()
            .expect("an answer it made is word that it is well");
        let since = up.backend_status().1;

        // A second answer, next second: the state was `ok` and stays `ok`, so its `since` is not written,
        // and the mark moves anyway.
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        up.api_get("/api/v1/users/natgeo/bundle").await.unwrap();
        let second = up.backend_well_at().unwrap();
        assert!(
            second > first,
            "the mark says the backend was well again, not only once"
        );
        assert_eq!(
            up.backend_status().1,
            since,
            "and it is a separate record: the state's own `since` stands at the change"
        );

        // A server error is contact, and nothing else: it is not the backend saying it is well.
        Mock::given(method("GET"))
            .and(path("/api/v1/users/dead/bundle"))
            .respond_with(
                ResponseTemplate::new(500).set_body_json(serde_json::json!({"detail": "boom"})),
            )
            .mount(&server)
            .await;
        let e = up
            .api_get("/api/v1/users/dead/bundle")
            .await
            .expect_err("a 500 is an error");
        assert!(matches!(e, UpstreamError::Status(500)), "{e:?}");
        assert_eq!(
            up.backend_well_at(),
            Some(second),
            "an answer that was a server error moves nothing"
        );
    }

    /// What the warmer's fresh question (TC-C057, round 3, F1) answers, one backend per case, since the
    /// decision it feeds is the account's whole schedule: only a health that *named* `ok` excuses an account,
    /// and none of the others may move the mark of the backend being well (round 4, F4). A named state that
    /// is not ready, an answer with no state in it, a health that cannot be reached, and a minute this process
    /// is still holding are each `false` by a different route, and the ceiling on the whole thing stays two
    /// asks an interval — the second ask of a minute is what the hand-back allows, not a third.
    ///
    /// Fake answers: `GET /health` says `200 {"state":"ok"}`, `503 {"state":"needs_account_check"}` or
    /// `200 {"detail": …}` with no state in it, and one case where nothing listens at all.
    #[tokio::test]
    async fn only_a_health_that_names_ready_answers_the_warmer_s_fresh_question() {
        // `ok`: the one answer that says the backend is ready — and it is word that it is well, so the mark
        // moves to this second.
        let ready = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"state": "ok"})),
            )
            .mount(&ready)
            .await;
        let up = question_upstream(ready.uri());
        assert!(
            up.asked_whether_ready().await,
            "a health that names `ok` says the backend is ready"
        );
        assert!(
            up.backend_well_at().is_some(),
            "and it is the mark the warmer was missing"
        );
        // The minute this one just claimed stands to the end of itself: the second question is refused, and
        // refused without reaching the backend.
        assert!(
            !up.asked_whether_ready().await,
            "a minute spent is a minute asked once"
        );
        assert_eq!(
            asked(&ready, "/health").await,
            1,
            "and the refusal never became a request"
        );

        // A state that is not ready: the backend said something, and what it said was not well.
        let busy = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(
                ResponseTemplate::new(503)
                    .set_body_json(serde_json::json!({"state": "needs_account_check"})),
            )
            .mount(&busy)
            .await;
        let up = question_upstream(busy.uri());
        assert!(
            !up.asked_whether_ready().await,
            "a named state that is not `ok` excuses nobody"
        );
        assert_eq!(
            up.backend_well_at(),
            None,
            "and it is not word that the backend is well"
        );
        assert_eq!(
            asked(&busy, "/health").await,
            1,
            "one ask, and the answer was heard"
        );

        // An answer with no state in it: an older backend, a proxy that rewrote the route. It claims the
        // minute and learns nothing, so it hands the minute back — which is why the next question is asked
        // rather than held, and why the interval still costs two asks and not a third.
        let silent = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"detail": "no state here"})),
            )
            .mount(&silent)
            .await;
        let up = question_upstream(silent.uri());
        assert!(
            !up.asked_whether_ready().await,
            "a health that names nothing is not a promise"
        );
        assert!(
            !up.asked_whether_ready().await,
            "and the second question, asked on the minute that came back, names nothing either"
        );
        assert_eq!(
            asked(&silent, "/health").await,
            2,
            "twice inside one interval is the cap TC-C052 left, not a leak"
        );
        assert_eq!(
            up.backend_well_at(),
            None,
            "and neither answer said the backend was well"
        );

        // A health that cannot be reached at all: nothing listens, so `health()` is no answer, and a backend
        // this service cannot read excuses no account.
        let up = question_upstream("http://127.0.0.1:0".to_string());
        assert!(
            !up.asked_whether_ready().await,
            "an unreachable health says nothing about being ready"
        );
        assert_eq!(
            up.backend_well_at(),
            None,
            "and it leaves the mark exactly where it was"
        );
    }

    /// An upstream for a caller that only ever asks `/health`: no retries, and the minute kept long enough
    /// that none of the cases above depends on a timer expiring mid-test.
    fn question_upstream(base: String) -> Upstream {
        Upstream::new(UpstreamConfig {
            base,
            max_retries: 0,
            health_interval: Duration::from_secs(60),
            ..Default::default()
        })
        .expect("a base and a default are an upstream")
    }
}
