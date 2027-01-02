//! What keeps a dispatcher from burying the host (AGENT-01, 2026-11-19: 29 agents created
//! in one second, each failed on an expired login in 2 s, and every one kept its provider
//! and MCP processes, 8.8 GiB).
//!
//! 1. **Release**: an agent that turned `error` and is not being handed on gives up its
//!    session ([`Manager::release_if_errored`]): the provider process and the processes
//!    under it end ([`crate::process::kill_tree`]). The row keeps status `error`, its log and
//!    its timeline; a later `send` starts a new session for it.
//! 2. **Provider breaker**: a turn that failed on authentication, or on a quota with no
//!    one to hand on to, marks its provider unavailable ([`Breaker`]); `create` for it is
//!    refused until the wait has passed — the reset time a quota error carries, or, for a dead
//!    login, a backoff that grows with each failed probe up to two hours (LA-C169, P1-12).
//!    Then one agent at a time is let through to probe the provider: a successful turn clears
//!    the trip, a failed one waits longer, and `lagent providers clear <provider>` clears it by
//!    hand. Kept in memory and in `provider-breaker.json` in the state dir. The trip is logged
//!    once as a `tracing` warning with the stable message `provider breaker tripped` (agentd has
//!    no ops-record helper).
//! 3. **Create caps** ([`CapsConfig`]): counted are only agents made through
//!    [`Manager::create`] with a caller (`CreateRequest::created_by`: set by the create route, by
//!    a fork for the forking caller, and by a schedule fire for the schedule's owner)
//!    for which agentd spawns a provider process. NOT counted: worker runs of
//!    `lagent work start` (lane's own pool is their limit), merge and deploy jobs (the
//!    pipeline's `lagent-job` units), `claude-session` and other external agents (nothing
//!    is spawned), helper agents, and continuations of a hand-off. The caps never refuse
//!    a work run, a merge or a deploy.
//! 4. **The queue** ([`QueueConfig`], LA-C156): a create that asks to wait
//!    (`CreateRequest::queue`, what `secretary-mcp`'s `agent_run` sends) is not refused when
//!    the caps are full — it takes the next place in a bounded FIFO and starts when an
//!    execution slot frees. Any other create keeps the caps' plain refusal.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};
use lucina_agents::external as ext;
use lucina_agents::{AgentStatus, TimelineItem};
use serde::{Deserialize, Serialize};

use super::handoff::HANDOFF_LABEL;
use super::{Agent, Inner, Manager, ManagerError};
use crate::lane::Outcome;

/// Who created the agent (the API's caller identity); set by `create`, never from a body.
pub const CALLER_LABEL: &str = "lucina.created-by";

/// The rolling window of the creates-per-caller cap.
pub const WINDOW: Duration = Duration::from_secs(60);

/// A cap read from the environment, falling back to the built-in default.
fn num(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(default)
}

/// The create caps. `0` turns a cap off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapsConfig {
    /// Running spawned agents one caller may hold (`LUCINA_AGENTD_MAX_AGENTS_PER_CALLER`, 4);
    /// idle and errored agents hold no per-caller slot.
    pub per_caller: usize,
    /// Creates one caller may make in [`WINDOW`] (`LUCINA_AGENTD_MAX_CREATES_PER_MINUTE`, 4).
    pub per_minute: usize,
    /// Live spawned agents on the host (`LUCINA_AGENTD_MAX_AGENTS_HOST`, 12).
    pub host: usize,
}

impl Default for CapsConfig {
    fn default() -> Self {
        CapsConfig {
            per_caller: 4,
            per_minute: 4,
            host: 12,
        }
    }
}

impl CapsConfig {
    pub fn from_env() -> Self {
        let d = CapsConfig::default();
        CapsConfig {
            per_caller: num("LUCINA_AGENTD_MAX_AGENTS_PER_CALLER", d.per_caller),
            per_minute: num("LUCINA_AGENTD_MAX_CREATES_PER_MINUTE", d.per_minute),
            host: num("LUCINA_AGENTD_MAX_AGENTS_HOST", d.host),
        }
    }
}

/// The bounded FIFO queue's settings (LA-C156), for creates that ask to wait instead of
/// getting a 429 ([`super::CreateRequest::queue`]). `0` turns a limit off, except
/// `max_queued_per_caller`, which `0` switches the queue off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueConfig {
    /// Queued (not yet started) agents one caller may hold before a create is refused with a
    /// queue-full message (`LUCINA_AGENTD_MAX_QUEUED_PER_CALLER`, 64).
    pub max_queued_per_caller: usize,
    /// Concurrent `lucinacode` (local Qwen) turns the host runs
    /// (`LUCINA_AGENTD_QWEN_MAX_CONCURRENT`, 1).
    pub qwen_max_concurrent: usize,
    /// Concurrent `qoder` turns the host runs (`LUCINA_AGENTD_QODER_MAX_CONCURRENT`, 8).
    pub qoder_max_concurrent: usize,
}

impl Default for QueueConfig {
    fn default() -> Self {
        QueueConfig {
            max_queued_per_caller: 64,
            qwen_max_concurrent: 1,
            qoder_max_concurrent: 8,
        }
    }
}

impl QueueConfig {
    pub fn from_env() -> Self {
        let d = QueueConfig::default();
        QueueConfig {
            max_queued_per_caller: num(
                "LUCINA_AGENTD_MAX_QUEUED_PER_CALLER",
                d.max_queued_per_caller,
            ),
            qwen_max_concurrent: num("LUCINA_AGENTD_QWEN_MAX_CONCURRENT", d.qwen_max_concurrent),
            qoder_max_concurrent: num("LUCINA_AGENTD_QODER_MAX_CONCURRENT", d.qoder_max_concurrent),
        }
    }
}

/// The caps' bookkeeping: creates in the window, and slots reserved by creates that
/// are on their way into the agent table.
#[derive(Default)]
pub(super) struct Caps {
    state: Mutex<CapsState>,
}

#[derive(Default)]
struct CapsState {
    windows: HashMap<String, VecDeque<Instant>>,
    reserved: HashMap<String, usize>,
}

/// A reserved slot; released when the agent is in the table, or on any early exit.
pub(super) struct Slot {
    inner: Arc<Inner>,
    caller: String,
    held: bool,
}

impl Slot {
    /// The agent is in the table: count the create in the rolling window, give the slot back
    /// (call with the agent table's lock held, right after the insert, so the agent is never
    /// counted twice). A create that fails before this is not counted by the rate cap.
    pub(super) fn commit(&mut self) {
        if self.held {
            let mut st = self
                .inner
                .caps
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            st.windows
                .entry(self.caller.clone())
                .or_default()
                .push_back(Instant::now());
        }
        self.release();
    }

    /// Give the slot back without counting the create (a create that failed).
    pub(super) fn release(&mut self) {
        if self.held {
            self.held = false;
            let mut st = self
                .inner
                .caps
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(n) = st.reserved.get_mut(&self.caller) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    st.reserved.remove(&self.caller);
                }
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.release();
    }
}

/// An agent that counts toward the caps: live (starting, running or idle), a provider process
/// agentd spawns, and made for a caller (it carries [`CALLER_LABEL`], which only `create` with
/// `created_by` sets). A hand-off continuation carries none, so it never counts.
fn counts(a: &Agent) -> bool {
    let r = &a.record;
    !r.internal
        && !r.external
        && r.labels.contains_key(CALLER_LABEL)
        && !r.labels.contains_key(super::QUEUED_LABEL)
        && r.archived_at.is_none()
        && !ext::is_session(&r.provider)
        && r.provider != ext::PROVIDER
        && matches!(
            a.k.status,
            AgentStatus::Initializing | AgentStatus::Running | AgentStatus::Idle
        )
}

/// Whether a live spawned agent counts toward the caps (used by `GET /capabilities`).
pub(super) fn is_capped(a: &Agent) -> bool {
    counts(a)
}

/// Whether a live spawned agent runs a provider turn right now, so it holds an execution slot
/// (LA-C156): a queued agent never took one, and one whose turn ended (`idle`, `error` or
/// `closed`) has given it back. Unlike [`is_capped`], an idle agent counts as free — which is
/// what lets a queued batch drain without first waiting for its finished agents to be archived.
pub(super) fn is_executing(a: &Agent) -> bool {
    counts(a) && matches!(a.k.status, AgentStatus::Initializing | AgentStatus::Running)
}

/// Why a provider is refused, and until when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trip {
    /// `authentication` or `quota`.
    pub reason: String,
    /// The first line of the failure.
    pub detail: String,
    pub since: String,
    /// The provider's reset time, when the error carried one: the breaker clears then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

impl Trip {
    fn until_time(&self) -> Option<DateTime<Utc>> {
        self.until
            .as_deref()
            .and_then(|u| DateTime::parse_from_rfc3339(u).ok())
            .map(|d| d.with_timezone(&Utc))
    }
}

/// Why a provider was refused when its login is dead (LA-C169, P1-12).
pub const AUTH_REASON: &str = "authentication";

/// The wait before an authentication trip is probed again, and the longest it grows to
/// (LA-C169, P1-12): 5 min, 15 min, 45 min, then 2 h. A provider whose login is dead is not
/// probed every minute, and it is never shut out for good — `create` refused it for ever, and
/// no agent of it could run the turn that would have cleared the trip.
const AUTH_BACKOFF_BASE: Duration = Duration::from_secs(5 * 60);
const AUTH_BACKOFF_CAP: Duration = Duration::from_secs(2 * 3600);

/// How long a half-open probe may be in flight before it is forgotten: one whose agent never
/// reported back must not hold the breaker shut.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The wait before the probe that follows `attempts` failed probes.
fn auth_backoff(attempts: u32) -> Duration {
    let secs = AUTH_BACKOFF_BASE
        .as_secs()
        .saturating_mul(3u64.pow(attempts.min(3)));
    Duration::from_secs(secs.min(AUTH_BACKOFF_CAP.as_secs()))
}

/// What the breaker keeps per provider (LA-C169, P1-12): the trip the API shows, and how many
/// probes of that provider have failed since the trip began. The JSON stays flat, so a file
/// written before the count reads as `attempts: 0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TripRecord {
    #[serde(flatten)]
    pub trip: Trip,
    #[serde(default)]
    pub attempts: u32,
}

/// The providers agentd refuses to start agents for.
#[derive(Default)]
pub struct Breaker {
    file: Option<PathBuf>,
    records: Mutex<BTreeMap<String, TripRecord>>,
    /// The providers with a half-open probe in flight (LA-C169, P1-12): one create at a time
    /// is let through to find out whether the provider works again.
    probes: Mutex<HashMap<String, Instant>>,
}

impl Breaker {
    /// Load the state file (when there is one); an unreadable file is an empty breaker.
    pub fn open(file: Option<PathBuf>) -> Self {
        let records = file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Breaker {
            file,
            records: Mutex::new(records),
            probes: Mutex::new(HashMap::new()),
        }
    }

    fn save(&self, records: &BTreeMap<String, TripRecord>) {
        let Some(file) = &self.file else {
            return;
        };
        let Ok(json) = serde_json::to_string_pretty(records) else {
            return;
        };
        let tmp = file.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, file);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, TripRecord>> {
        self.records.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The trip for `provider` that still refuses a create at `now`, or `None` when one may go
    /// through: its wait has passed, and this caller takes the one half-open probe
    /// (LA-C169, P1-12). A trip with no reset time — a quota error that carried none, or one
    /// written before LA-C169 — waits [`AUTH_BACKOFF_CAP`] before it is probed.
    pub fn check(&self, provider: &str, now: DateTime<Utc>) -> Option<Trip> {
        let record = {
            let records = self.lock();
            let record = records.get(provider).cloned()?;
            let waited = match record.trip.until_time() {
                Some(until) => until <= now,
                None => trip_age(&record.trip.since, now) >= AUTH_BACKOFF_CAP,
            };
            if !waited {
                return Some(record.trip);
            }
            record
        };
        // The wait has passed: the provider is probed once before it is trusted again. Only one
        // create at a time is let through, and a probe that never reported back is forgotten
        // after [`PROBE_TIMEOUT`].
        if !self.admit_probe(provider) {
            tracing::debug!(
                provider,
                "provider breaker half-open: its probe is still running"
            );
            return Some(record.trip);
        }
        tracing::info!(
            provider,
            reason = %record.trip.reason,
            attempts = record.attempts,
            "provider breaker half-open: one agent is let through to probe it"
        );
        None
    }

    /// The trip that would refuse a create for `provider` at `now`, without taking the half-open probe:
    /// for a decision that may still go elsewhere (VS-C150). [`Self::check`] takes it at the create.
    pub fn holds(&self, provider: &str, now: DateTime<Utc>) -> Option<Trip> {
        let trip = self.stored(provider)?;
        let waited = match trip.until_time() {
            Some(until) => until <= now,
            None => trip_age(&trip.since, now) >= AUTH_BACKOFF_CAP,
        };
        let probing = self
            .probes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(provider)
            .is_some_and(|at| at.elapsed() < PROBE_TIMEOUT);
        (!waited || probing).then_some(trip)
    }

    /// Mark `provider` unavailable. Returns whether it was available before.
    ///
    /// A provider tripped again has waited longer: an authentication trip's wait grows with
    /// each failed probe up to [`AUTH_BACKOFF_CAP`] (LA-C169, P1-12), and the probe that just
    /// failed is over.
    pub fn trip(&self, provider: &str, mut trip: Trip) -> bool {
        let fresh = {
            let mut records = self.lock();
            let fresh = !records.contains_key(provider);
            let attempts = records.get(provider).map_or(0, |r| r.attempts + 1);
            if trip.reason == AUTH_REASON {
                trip.until = Some(
                    (Utc::now() + auth_backoff(attempts))
                        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                );
            }
            records.insert(provider.to_string(), TripRecord { trip, attempts });
            self.save(&records);
            fresh
        };
        self.probe_done(provider);
        fresh
    }

    /// Clear `provider`; returns whether it was tripped.
    pub fn clear(&self, provider: &str) -> bool {
        let had = {
            let mut records = self.lock();
            let had = records.remove(provider).is_some();
            if had {
                self.save(&records);
            }
            had
        };
        if had {
            self.probe_done(provider);
        }
        had
    }

    /// Every tripped provider as it stands (LA-C169, P1-12): what `lagent providers` and
    /// `GET /capabilities` show. Nothing is admitted or cleared here — a listing must not let
    /// a create through.
    pub fn list(&self) -> BTreeMap<String, Trip> {
        self.lock()
            .iter()
            .map(|(p, r)| (p.clone(), r.trip.clone()))
            .collect()
    }

    /// The trip as stored for `provider`: `trip` sets an authentication trip's wait, so what
    /// the caller logs is what the breaker kept.
    pub fn stored(&self, provider: &str) -> Option<Trip> {
        self.lock().get(provider).map(|r| r.trip.clone())
    }

    /// Take the one half-open probe of `provider`, or find one still running.
    fn admit_probe(&self, provider: &str) -> bool {
        let mut probes = self.probes.lock().unwrap_or_else(|p| p.into_inner());
        if probes
            .get(provider)
            .is_some_and(|at| at.elapsed() < PROBE_TIMEOUT)
        {
            return false;
        }
        probes.insert(provider.to_string(), Instant::now());
        true
    }

    /// The probe of `provider` is over, whatever it found (LA-C169, P1-12).
    fn probe_done(&self, provider: &str) {
        self.probes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(provider);
    }
}

/// How long the trip has stood (LA-C169, P1-12): a `since` that can't be read is old enough.
fn trip_age(since: &str, now: DateTime<Utc>) -> Duration {
    DateTime::parse_from_rfc3339(since)
        .map(|s| {
            (now - s.with_timezone(&Utc))
                .to_std()
                .unwrap_or(Duration::ZERO)
        })
        .unwrap_or(AUTH_BACKOFF_CAP)
}

/// Reason of a trip whose cause is the account behind the provider: the plan ended, or a payment is due.
/// It names no time of its return, so it is probed like a dead login that waited its longest.
pub const SUBSCRIPTION_REASON: &str = "subscription";

/// Whether the provider says that the subscription behind it cannot be used (VS-C150). On 2027-01-02 every
/// Claude run ended on this sentence, and the provider still counted as fine.
pub fn is_subscription_failure(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "can't use your claude subscription",
        "plan has ended",
        "payment is past due",
        "subscription has expired",
    ]
    .iter()
    .any(|k| t.contains(k))
}

/// Whether a failure is the provider refusing the login.
pub fn is_auth_failure(text: &str) -> bool {
    text.to_lowercase().contains("failed to authenticate")
}

/// Whether a qoder failure is the provider refusing the sign-in (LA-C156, M6). Qoder's CLI
/// reports an expired or missing login with many texts — not just "failed to authenticate" — so
/// `auto` would otherwise keep routing to a provider that cannot run anything.
pub fn is_qoder_auth_failure(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "auth",
        "login",
        "log in",
        "unauthoriz",
        "credential",
        "sign in",
        "please sign",
        "401",
    ]
    .iter()
    .any(|k| t.contains(k))
}

/// Whether a qoder failure is out of quota or rate-limited (LA-C156, M6), so `auto` falls
/// through to lucinacode instead of piling up against a provider that is throttling or spent.
pub fn is_qoder_quota_failure(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "quota",
        "rate limit",
        "rate-limit",
        "rate_limit",
        "remotechat.stream failed (403)",
        "credits",
        "usage limit",
        "insufficient",
        "billing",
        "429",
    ]
    .iter()
    .any(|k| t.contains(k))
}

fn month_number(name: &str) -> Option<u32> {
    let n = name.to_lowercase();
    [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|m| n.starts_with(m))
    .map(|i| i as u32 + 1)
}

/// The reset time a limit message carries, as the lane detectors' texts show it:
/// `resets_at=<RFC 3339>` / `reset at <RFC 3339>`, `resets 8pm`, or
/// `resets Nov 4, 12pm (UTC)`. A time of day without a zone is the owner's zone
/// ([`super::owner_timezone`]); one without a date is the next such time after `now`.
pub fn parse_reset(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    use regex::Regex;
    let iso = Regex::new(
        r"(?i)resets?(?:[_ ]at)?\s*[:=]?\s*(\d{4}-\d{2}-\d{2}T[0-9:.]+(?:Z|[+-]\d{2}:\d{2}))",
    )
    .ok()?;
    if let Some(c) = iso.captures(text) {
        if let Ok(t) = DateTime::parse_from_rfc3339(&c[1]) {
            return Some(t.with_timezone(&Utc));
        }
    }
    let human = Regex::new(
        r"(?i)resets?\s+(?:([a-z]{3})[a-z]*\.?\s+(\d{1,2}),?\s+)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)(?:\s*\(([^)]+)\))?",
    )
    .ok()?;
    let c = human.captures(text)?;
    let hour12: u32 = c[3].parse().ok()?;
    if !(1..=12).contains(&hour12) {
        return None;
    }
    let minute: u32 = c.get(4).map_or(Some(0), |m| m.as_str().parse().ok())?;
    let pm = c[5].eq_ignore_ascii_case("pm");
    let hour = hour12 % 12 + if pm { 12 } else { 0 };
    let zone = c.get(6).map(|z| z.as_str().trim().to_string());
    let tz: chrono_tz::Tz = match zone.as_deref() {
        Some(z) if z.eq_ignore_ascii_case("utc") || z.eq_ignore_ascii_case("gmt") => chrono_tz::UTC,
        Some(z) => z.parse().ok()?,
        None => super::owner_timezone().parse().ok()?,
    };
    let local_now = now.with_timezone(&tz);
    let at = |date: NaiveDate| {
        tz.from_local_datetime(&date.and_hms_opt(hour, minute, 0)?)
            .earliest()
            .map(|t| t.with_timezone(&Utc))
    };
    match (c.get(1), c.get(2)) {
        (Some(m), Some(d)) => {
            let (month, day): (u32, u32) = (month_number(m.as_str())?, d.as_str().parse().ok()?);
            let year = local_now.year();
            let t = at(NaiveDate::from_ymd_opt(year, month, day)?)?;
            if t > now {
                Some(t)
            } else {
                at(NaiveDate::from_ymd_opt(year + 1, month, day)?)
            }
        }
        _ => {
            let today = local_now.date_naive();
            let t = at(today)?;
            if t > now {
                Some(t)
            } else {
                at(today.succ_opt()?)
            }
        }
    }
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

impl Manager {
    /// `create` for `provider` is refused while it is tripped (LA-C169, P1-12): the wait has
    /// not passed, or its one half-open probe is still running.
    pub(super) fn check_breaker(&self, provider: &str) -> Result<(), ManagerError> {
        match self.inner.breaker.check(provider, Utc::now()) {
            None => Ok(()),
            Some(t) => Err(ManagerError::ProviderUnavailable(format!(
                "Provider {provider} is unavailable: its last turn failed on {} ({}), since {}. New agents for it are refused so they don't pile up. {}Clear it by hand with `lagent providers clear {provider}`.",
                t.reason,
                t.detail,
                t.since,
                match &t.until {
                    Some(u) => format!("One agent is let through at {u} to probe it; a successful turn clears it. "),
                    None => "It clears by itself after the first successful turn of an agent with this provider. ".into(),
                }
            ))),
        }
    }

    /// Tripped providers, for `lagent providers` (LA-C169, P1-12): read, never admitted.
    pub fn tripped_providers(&self) -> BTreeMap<String, Trip> {
        self.inner.breaker.list()
    }

    /// `lagent providers clear <provider>`: whether it was tripped.
    pub fn clear_provider(&self, provider: &str) -> bool {
        let had = self.inner.breaker.clear(provider);
        if had {
            tracing::info!(provider, "provider breaker cleared by hand");
        }
        had
    }

    /// A turn of `agent` just failed (called with the agent table's lock held, after
    /// its error is set): trip the breaker when it was a login or a quota failure.
    ///
    /// A half-open probe of this provider is over whatever it found (LA-C169, P1-12): the trip
    /// that follows counts the failed probe and waits longer before the next one.
    pub(super) fn breaker_observe_failure(&self, agent: &Agent) {
        let r = &agent.record;
        if r.external
            || ext::is_session(&r.provider)
            || r.provider == ext::PROVIDER
            || r.provider == crate::providers::antigravity::ID
        {
            return;
        }
        self.inner.breaker.probe_done(&r.provider);
        let text = failure_text(agent);
        // Qoder's failures carry many spellings of a dead login or a spent/throttled account
        // (LA-C156, M6): read those too, so `provider: "auto"` goes to the next agent.
        let qoder = r.provider == "qoder";
        let auth = is_auth_failure(&text) || (qoder && is_qoder_auth_failure(&text));
        let (reason, until) = if auth {
            (AUTH_REASON, None)
        } else if is_subscription_failure(&text) {
            (SUBSCRIPTION_REASON, None)
        } else {
            let quota = text.contains("code: quota")
                || (qoder && is_qoder_quota_failure(&text))
                || matches!(
                    self.inner
                        .lanes
                        .lane_of_provider(
                            &r.provider,
                            r.labels.get("lucina.lane").map(String::as_str)
                        )
                        .map(|(name, l)| self.inner.lanes.classify(&name, &l.kind, &text, None)),
                    Some(Outcome::Quota(_))
                );
            if !quota {
                return;
            }
            // A provider that does not say when it is back may have a free use that renews daily.
            (
                "quota",
                parse_reset(&text, Utc::now())
                    .or_else(|| crate::router::daily_renewal(&r.provider, Utc::now())),
            )
        };
        if until.is_some_and(|u| u <= Utc::now()) {
            return;
        }
        let trip = Trip {
            reason: reason.into(),
            detail: first_line(&text),
            since: crate::now_iso(),
            until: until.map(|u| u.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        };
        let detail = trip.detail.clone();
        if self.inner.breaker.trip(&r.provider, trip) {
            // An authentication trip's wait is the breaker's own (LA-C169, P1-12), so the log
            // says what was stored.
            let until_s = self
                .inner
                .breaker
                .stored(&r.provider)
                .and_then(|t| t.until)
                .unwrap_or_default();
            tracing::warn!(provider = %r.provider, reason, detail = %detail, until = %until_s, agent = %r.id, "provider breaker tripped");
        }
    }

    /// A turn of an agent with this provider succeeded: the provider works again.
    pub(super) fn breaker_observe_success(&self, provider: &str) {
        if self.inner.breaker.clear(provider) {
            tracing::info!(provider, "provider breaker cleared: a turn succeeded");
        }
    }

    /// An agent in `error` that is not being handed on gives up its session: the provider
    /// process and everything under it ends. Called with the agent table's lock held.
    pub(super) fn release_if_errored(&self, agent: &mut Agent) {
        let r = &agent.record;
        if agent.k.status != AgentStatus::Error
            || agent.chain_active
            || agent.antigravity_recovering
            || r.external
            || ext::is_session(&r.provider)
            || r.provider == ext::PROVIDER
            || r.labels.get(HANDOFF_LABEL).is_some_and(|v| v == "pending")
        {
            return;
        }
        let Some(session) = agent.session.take() else {
            return;
        };
        agent.released = true;
        tracing::info!(agent = %agent.record.id, provider = %agent.record.provider, "agent failed: releasing its provider process and the processes under it");
        tokio::spawn(async move { session.close().await });
    }

    /// Reserve a slot for a create by `caller`, or refuse it (HTTP 429).
    pub(super) fn reserve_slot(&self, caller: &str) -> Result<Slot, ManagerError> {
        let cfg = self.inner.options.caps;
        let agents = self.lock();
        let mut st = self
            .inner
            .caps
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut held: BTreeMap<String, usize> = BTreeMap::new();
        let mut running_held: BTreeMap<String, usize> = BTreeMap::new();
        for a in agents.values().filter(|a| counts(a)) {
            let who = a
                .record
                .labels
                .get(CALLER_LABEL)
                .cloned()
                .unwrap_or_else(|| "(no caller)".into());
            *held.entry(who.clone()).or_default() += 1;
            if is_executing(a) {
                *running_held.entry(who).or_default() += 1;
            }
        }
        for (who, n) in &st.reserved {
            *held.entry(who.clone()).or_default() += n;
            *running_held.entry(who.clone()).or_default() += n;
        }
        let holders = || {
            held.iter()
                .map(|(w, n)| format!("{w} {n}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let running_holders = || {
            running_held
                .iter()
                .map(|(w, n)| format!("{w} {n}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mine = running_held.get(caller).copied().unwrap_or(0);
        if cfg.per_caller > 0 && mine >= cfg.per_caller {
            return Err(ManagerError::TooManyAgents(format!(
                "Agent create refused: caller {caller} already runs {mine} live agents (cap {} per caller, LUCINA_AGENTD_MAX_AGENTS_PER_CALLER). Slots held: {}. Wait for some to finish, or stop/archive/delete them first.",
                cfg.per_caller,
                running_holders()
            )));
        }
        let in_flight = st.reserved.get(caller).copied().unwrap_or(0);
        let window = st.windows.entry(caller.to_string()).or_default();
        let now = Instant::now();
        while window
            .front()
            .is_some_and(|t| now.duration_since(*t) >= WINDOW)
        {
            window.pop_front();
        }
        if cfg.per_minute > 0 && window.len() + in_flight >= cfg.per_minute {
            return Err(ManagerError::TooManyAgents(format!(
                "Agent create refused: caller {caller} made {} creates in the last {} s (cap {} per window, LUCINA_AGENTD_MAX_CREATES_PER_MINUTE). Slots held: {}. Wait and retry.",
                window.len() + in_flight,
                WINDOW.as_secs(),
                cfg.per_minute,
                holders()
            )));
        }
        let total: usize = held.values().sum();
        if cfg.host > 0 && total >= cfg.host {
            return Err(ManagerError::TooManyAgents(format!(
                "Agent create refused: the host already runs {total} live agents (cap {}, LUCINA_AGENTD_MAX_AGENTS_HOST). Slots held: {}. Close, archive or delete some first.",
                cfg.host,
                holders()
            )));
        }
        *st.reserved.entry(caller.to_string()).or_default() += 1;
        Ok(Slot {
            inner: self.inner.clone(),
            caller: caller.to_string(),
            held: true,
        })
    }

    /// How many live spawned agents count against the caps now (tests, diagnostics).
    pub fn capped_agents(&self) -> usize {
        self.lock().values().filter(|a| counts(a)).count()
    }
}

/// The error and the last system error item of a failed run.
pub(super) fn failure_text(a: &Agent) -> String {
    let last_system = a.rows.iter().rev().find_map(|r| match &r.item {
        TimelineItem::AssistantMessage { text, .. }
            if text.starts_with(lucina_agents::events::SYSTEM_ERROR_PREFIX) =>
        {
            Some(text.clone())
        }
        _ => None,
    });
    format!(
        "{}\n{}",
        a.record.last_error.clone().unwrap_or_default(),
        last_system.unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn reset_times_in_the_forms_the_providers_print() {
        let now = at("2026-11-03T09:00:00Z");
        assert_eq!(
            parse_reset(
                "You've hit your weekly limit · resets Nov 4, 12pm (UTC)",
                now
            ),
            Some(at("2026-11-04T12:00:00Z"))
        );
        assert_eq!(
            parse_reset("quota; resets_at=2026-11-03T10:30:00.500Z", now),
            Some(at("2026-11-03T10:30:00.500Z"))
        );
        assert_eq!(parse_reset("rate limited, try later", now), None);
        // A date already past this year means next year's.
        assert_eq!(
            parse_reset("resets Jan 2, 1am (UTC)", now),
            Some(at("2027-01-02T01:00:00Z"))
        );
    }

    #[test]
    fn a_subscription_that_cannot_be_used_is_recognised() {
        let said = "Claude Code can't use your Claude subscription, usually because your plan has ended or a payment is past due \u{b7} Pay or renew at https://claude.ai/settings/billing (if you just paid, try again shortly)\n\ncode: api_error\n\nHTTP 403";
        assert!(is_subscription_failure(said));
        assert!(!is_auth_failure(said), "signing in again would not help");
        assert!(!is_subscription_failure("You've hit your weekly limit"));
        assert!(!is_subscription_failure("the billing page test failed"));
    }

    #[test]
    fn auth_failures_are_recognised() {
        assert!(is_auth_failure(
            "Failed to authenticate: OAuth session expired and could not be refreshed"
        ));
        assert!(!is_auth_failure("You've hit your weekly limit"));
    }

    /// Qoder's own spellings of a dead login and a spent account (LA-C156, M6): both trip the
    /// breaker so `provider: "auto"` falls through to lucinacode.
    #[test]
    fn qoder_auth_and_quota_failures_are_recognised() {
        for text in [
            "Error: not logged in — run `qoder login`",
            "HTTP 401 unauthorized",
            "session token is invalid, please sign in again",
            "Failed to authenticate: OAuth session expired",
        ] {
            assert!(is_qoder_auth_failure(text), "{text}");
            assert!(
                is_auth_failure(text) || is_qoder_auth_failure(text),
                "{text}"
            );
        }
        for text in [
            "You are out of credits: {\"code\":\"insufficient_quota\"}",
            "HTTP 429 rate limit reached, retry after 30s",
            "monthly usage limit reached",
            "billing: payment required to continue",
        ] {
            assert!(is_qoder_quota_failure(text), "{text}");
        }
        // A task's own failure is neither, and never trips the breaker.
        assert!(!is_qoder_auth_failure("error[E0308]: mismatched types"));
        assert!(!is_qoder_quota_failure("error[E0308]: mismatched types"));
    }

    #[test]
    fn the_breaker_keeps_its_state_and_probes_when_the_wait_passes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("provider-breaker.json");
        let b = Breaker::open(Some(file.clone()));
        let now = at("2026-11-03T09:00:00Z");
        let trip = |until: Option<&str>| Trip {
            reason: "quota".into(),
            detail: "limit".into(),
            since: "2026-11-03T08:00:00.000Z".into(),
            until: until.map(str::to_string),
        };
        assert!(b.trip("claude", trip(Some("2026-11-03T09:00:02.000Z"))));
        assert!(
            !b.trip("claude", trip(Some("2026-11-03T09:00:02.000Z"))),
            "one trip, one log line"
        );
        let again = Breaker::open(Some(file));
        assert!(
            again.check("claude", now).is_some(),
            "a restart keeps the breaker"
        );
        assert!(again.check("other", now).is_none());
        let past = at("2026-11-03T09:00:02Z");
        assert!(
            again.check("claude", past).is_none(),
            "the wait passed: one agent is let through to probe it"
        );
        assert!(
            again.check("claude", past).is_some(),
            "its probe is still running"
        );
        assert_eq!(
            again.list().len(),
            1,
            "the trip stands until the probe answers"
        );
        assert!(again.clear("claude"), "the probe answered");
        assert!(again.list().is_empty());
        assert!(!again.clear("claude"));
    }

    fn auth_trip(since: &str) -> Trip {
        Trip {
            reason: AUTH_REASON.into(),
            detail: "Failed to authenticate".into(),
            since: since.into(),
            until: None,
        }
    }

    /// LA-C169, P1-12: a dead login waits a bounded time and is probed then. It used to be
    /// refused for ever — `create` refused every agent of the provider, so no turn of it could
    /// ever succeed and clear the trip.
    #[test]
    fn an_auth_failure_trips_with_a_bounded_wait() {
        let b = Breaker::open(None);
        let now = Utc::now();
        assert!(b.trip("opencode", auth_trip("2026-11-29T00:00:00.000Z")));
        let stored = b.stored("opencode").expect("tripped");
        assert_eq!(stored.reason, AUTH_REASON);
        let until = stored
            .until
            .as_deref()
            .expect("an authentication trip waits");
        let until = DateTime::parse_from_rfc3339(until)
            .unwrap()
            .with_timezone(&Utc);
        assert!(until > now + chrono::Duration::minutes(4), "{until}");
        assert!(until <= now + chrono::Duration::minutes(6), "{until}");
        assert!(b.check("opencode", now).is_some(), "refused until then");
        // 5 min, 15 min, 45 min, then 2 h for good.
        assert_eq!(auth_backoff(0), Duration::from_secs(5 * 60));
        assert_eq!(auth_backoff(1), Duration::from_secs(15 * 60));
        assert_eq!(auth_backoff(2), Duration::from_secs(45 * 60));
        assert_eq!(auth_backoff(3), Duration::from_secs(2 * 3600));
        assert_eq!(auth_backoff(9), AUTH_BACKOFF_CAP);
    }

    /// LA-C169, P1-12: a trip written before the backoff (`"until": null`, a dead login, and no
    /// attempt count) is not stuck for ever either.
    #[test]
    fn a_legacy_trip_with_no_reset_time_recovers_into_a_probe() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("provider-breaker.json");
        std::fs::write(
            &file,
            r#"{"opencode":{"reason":"authentication","detail":"Failed to authenticate","since":"2026-11-29T00:00:00.000Z","until":null}}"#,
        )
        .unwrap();
        let early = Breaker::open(Some(file.clone()));
        assert!(
            early
                .check("opencode", at("2026-11-29T01:00:00Z"))
                .is_some(),
            "an hour is not the longest wait"
        );
        let b = Breaker::open(Some(file));
        let later = at("2026-11-29T03:00:00Z");
        assert!(
            b.check("opencode", later).is_none(),
            "two hours on, one agent is let through"
        );
        assert!(
            b.check("opencode", later).is_some(),
            "and only one at a time"
        );
        assert_eq!(b.list().len(), 1);
    }

    /// LA-C169, P1-12: while a probe runs, no other create is let through.
    #[test]
    fn only_one_probe_is_admitted_at_a_time() {
        let b = Breaker::open(None);
        b.trip("opencode", auth_trip("2026-11-29T00:00:00.000Z"));
        let past = Utc::now() + chrono::Duration::hours(3);
        assert!(
            b.check("opencode", past).is_none(),
            "the first create probes"
        );
        for _ in 0..5 {
            assert!(b.check("opencode", past).is_some(), "the rest wait for it");
        }
        b.probe_done("opencode");
        assert!(b.check("opencode", past).is_none(), "the probe is over");
    }

    /// LA-C169, P1-12: a probe that succeeds clears the trip; one that fails is counted and
    /// waits three times longer, up to two hours.
    #[test]
    fn a_probe_that_succeeds_clears_and_one_that_fails_waits_longer() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("provider-breaker.json");
        let b = Breaker::open(Some(file.clone()));
        let now = Utc::now();
        let trip = auth_trip("2026-11-29T00:00:00.000Z");
        assert!(b.trip("opencode", trip.clone()));
        let until = |b: &Breaker| {
            let stored = b.stored("opencode").expect("tripped");
            let u = stored.until.expect("an authentication trip waits");
            DateTime::parse_from_rfc3339(&u)
                .unwrap()
                .with_timezone(&Utc)
        };
        let attempts = |_b: &Breaker| {
            let saved: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
            saved["opencode"]["attempts"].as_u64().unwrap()
        };
        assert_eq!(attempts(&b), 0);
        assert!(until(&b) <= now + chrono::Duration::minutes(6));

        // The probe failed: the wait grows and the attempt is counted, on disk.
        assert!(!b.trip("opencode", trip.clone()), "already tripped");
        assert_eq!(attempts(&b), 1);
        assert!(until(&b) > now + chrono::Duration::minutes(14));
        assert!(until(&b) <= now + chrono::Duration::minutes(16));

        // However many probes fail, the wait never passes two hours.
        for _ in 0..6 {
            b.trip("opencode", trip.clone());
        }
        assert_eq!(attempts(&b), 7);
        assert!(until(&b) <= Utc::now() + chrono::Duration::minutes(121));

        // A probe that succeeds clears it, and the provider is open again.
        assert!(b.clear("opencode"));
        assert!(b.stored("opencode").is_none());
        assert!(b.check("opencode", Utc::now()).is_none());
        assert!(!b.clear("opencode"));
    }
}
