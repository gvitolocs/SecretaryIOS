//! When a provider runs out and comes back (VS-C130).
//!
//! [`super::breaker`] keeps a provider that ran out refused until its reset time and then waits for
//! somebody to try it: on 2026-12-31 the owner's qoder came back and nothing noticed for nearly two
//! hours, because nobody happened to start a run. This module is the noticing.
//!
//! One task of the service ([`Manager::spawn_provider_watch`]) follows every provider that is out:
//!
//! - a **tripped breaker** ([`super::Breaker`]),
//! - an **Antigravity account that is held** (`exhaustedUntil` in the accounts manifest),
//! - a **lane that is cooling, or whose newest run ended on a quota** (`lane cooldown ls`, `lane ls`;
//!   the path of `lane` is [`super::WorkConfig::lane`], and no path turns that part off).
//!
//! It asks at the known reset time plus [`AFTER_RESET`], and besides that every [`ASK_EVERY`] — a
//! reset often comes earlier than it was said. Per provider one question at a time
//! ([`Outage::asking`]), the cheapest that exists, capped at [`ASK_LIMIT`]: `lane probe --lane
//! <name>` for a lane, the usage query for an Antigravity account, and the provider's own
//! reply-with-ok run otherwise. A provider that costs money for a question is never asked
//! ([`WatchSettings::free_only`]), and a dead login is not asked either: it says "sign in" once.
//!
//! The first good answer clears the breaker, the hold or the cooldown and makes one `provider_back`
//! event with what waited for it. A provider that came back and ran out again within [`FLAP`] is not
//! told as back on one good answer: the next notice waits for two good answers [`FLAP_AGAIN`] apart.
//!
//! What is said, and to whom:
//!
//! - the owner: one push per provider and outage through [`crate::notify`], and one when it runs out;
//!   quiet hours are the server's, as everywhere else in agentd;
//! - the chats and agents that hold or started a run that stopped on it, and the agents that asked
//!   with `lagent providers watch <provider>`: one message each, through the queue a peer's message
//!   takes ([`Manager::send_from_agent`]);
//! - the pages: `GET /providers`, `GET /capabilities` and `lagent providers` read
//!   [`Manager::provider_watch`] and [`Manager::lane_watch`], and the stream carries
//!   [`super::BusEvent::ProviderBack`].
//!
//! Then the work goes on by itself ([`Manager::resume_waiting`]): the agents that stopped on the
//! provider are continued in their own sessions, oldest first, the owner's runs before others, at
//! most [`RESUME_PER_MINUTE`] a minute and never above the create caps; for a lane, `lane
//! resume-held --lane <name>` when that command exists.
//!
//! The watch survives a restart: the outages, the log, the watchers and what was said live in
//! `<state>/provider-watch.json`, beside the breaker's own file, and are read back on the first
//! pass. The live sources — the breaker's file, the accounts manifest, the cooldown markers — say
//! what is out, so the watch never has to remember a question it had not asked yet.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Duration as Chrono, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use lucina_agents::timeline::NotificationLevel::{Info, Warning};
use lucina_agents::{AgentStatus, StreamEvent};

use super::breaker::AUTH_REASON;
use super::orch::SERVER_ID;
use super::{
    ActiveTurnBehavior, BusEvent, Manager, ACCOUNT_ID_LABEL, CALLER_LABEL, CONTINUED_ON_LABEL,
    PARENT_LABEL, STARTED_ON_DEVICE_LABEL,
};
use crate::provider::SessionConfig;

/// A provider that is out is asked again this often, whatever its reset time said (a reset often
/// comes earlier than it was promised).
pub const ASK_EVERY: Duration = Duration::from_secs(10 * 60);
/// The minute after a known reset time before the question about it.
pub const AFTER_RESET: Duration = Duration::from_secs(60);
/// How often the watch task looks.
pub const TICK: Duration = Duration::from_secs(30);

/// [`TICK`], or `LUCINA_AGENTD_WATCH_TICK_MS` for a test that runs the real service.
fn tick_every() -> Duration {
    std::env::var("LUCINA_AGENTD_WATCH_TICK_MS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|ms| *ms > 0)
        .map_or(TICK, Duration::from_millis)
}
/// One question takes at most this long.
pub const ASK_LIMIT: Duration = Duration::from_secs(60);
/// Back and out again inside this window is a flap: the next notice needs two good answers, and
/// several accounts of one provider coming back inside it are one notice.
pub const FLAP: Duration = Duration::from_secs(5 * 60);
/// The two good answers that end a flap are this far apart.
pub const FLAP_AGAIN: Duration = Duration::from_secs(60);
/// How many runs may be continued in a minute after a provider comes back.
pub const RESUME_PER_MINUTE: usize = 2;
/// How many lines the watch keeps.
pub const LOG_KEEP: usize = 200;
/// How many of them `lagent providers log` shows.
pub const LOG_SHOW: usize = 50;
/// The watch's file, beside the breaker's.
pub const WATCH_FILE: &str = "provider-watch.json";
/// The providers a question costs nothing, unless the owner's settings name others.
pub const DEFAULT_FREE_ONLY: &[&str] = &["qoder", "antigravity", "zen-free"];
/// What the reply-with-ok run asks for.
const PROBE_PROMPT: &str = "Reply with exactly this and nothing else: ok";
/// The label a lane's run carries, set by the work path.
const LANE_LABEL: &str = "lucina.lane";

/// The watch's settings, from the daemon's own `config.toml` (the file [`crate::config::ServiceConfig`]
/// reads); these keys belong to the watch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", default)]
pub struct WatchSettings {
    /// The providers and lanes that may be asked whether they are back. Asking one of the others
    /// costs money, so they are never asked. Default `qoder`, `antigravity`, `zen-free`.
    pub free_only: Vec<String>,
    /// Push the owner one notice when a provider comes back. Default on.
    pub notify_provider_back: bool,
    /// Push the owner one notice when a provider runs out, and only when something was running or
    /// waiting on it. Default on.
    pub notify_provider_out: bool,
    /// Continue what stopped on a provider by itself when it comes back. Default on.
    pub resume_on_provider_back: bool,
}

impl Default for WatchSettings {
    fn default() -> Self {
        WatchSettings {
            free_only: DEFAULT_FREE_ONLY.iter().map(|s| (*s).to_string()).collect(),
            notify_provider_back: true,
            notify_provider_out: true,
            resume_on_provider_back: true,
        }
    }
}

impl WatchSettings {
    /// The settings as the file has them: a key that is not there keeps its default, and so does a
    /// file that is not there or does not read — the watch then runs on the defaults.
    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        match toml::from_str::<Self>(&text) {
            Ok(s) => s.normalized(),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "unreadable provider watch settings; using defaults");
                Self::default()
            }
        }
    }

    /// The settings from `$LUCINA_AGENTD_CONFIG`, else `$HOME/.config/lucina-agentd/config.toml`.
    pub fn load() -> Self {
        let path = std::env::var_os(crate::config::SERVICE_CONFIG_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(crate::config::SERVICE_CONFIG_REL))
            });
        path.map(|p| Self::load_from(&p)).unwrap_or_default()
    }

    /// An empty `free_only` list would switch the whole watch off, which is never what writing
    /// `free_only = []` beside other keys means; the default list stands.
    fn normalized(self) -> Self {
        if self.free_only.iter().any(|f| !f.trim().is_empty()) {
            return self;
        }
        WatchSettings {
            free_only: Self::default().free_only,
            ..self
        }
    }

    /// Whether a question about `name` (a provider id, or a lane name) may be asked at all.
    pub fn may_ask(&self, name: &str) -> bool {
        self.free_only.iter().any(|f| f == name)
    }

    fn json(&self) -> Value {
        json!({
            "freeOnly": self.free_only,
            "notifyProviderBack": self.notify_provider_back,
            "notifyProviderOut": self.notify_provider_out,
            "resumeOnProviderBack": self.resume_on_provider_back,
        })
    }
}

/// What the watch follows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Subject {
    /// A tripped provider breaker.
    Provider { provider: String },
    /// An Antigravity account held out of quota.
    Account { account: String },
    /// A lane that is cooling, or whose newest run ended on a quota. `provider` is the provider the
    /// lane runs, when the owner's lane config says one.
    Lane {
        lane: String,
        provider: Option<String>,
    },
}

impl Subject {
    /// The key the watch keeps an outage under.
    pub fn key(&self) -> String {
        match self {
            Subject::Provider { provider } => format!("provider:{provider}"),
            Subject::Account { account } => format!("account:{account}"),
            Subject::Lane { lane, .. } => format!("lane:{lane}"),
        }
    }

    /// The provider it belongs to, which is what the pages group under and a notice names. A lane
    /// with no provider of its own stands for itself.
    pub fn provider(&self) -> String {
        match self {
            Subject::Provider { provider } => provider.clone(),
            Subject::Account { .. } => crate::providers::antigravity::ID.to_string(),
            Subject::Lane { lane, provider } => provider.clone().unwrap_or_else(|| lane.clone()),
        }
    }

    /// What [`WatchSettings::free_only`] is compared against: the provider id, or the lane name for
    /// a lane — the owner's list holds both (`zen-free` is a lane).
    pub fn ask_name(&self) -> &str {
        match self {
            Subject::Provider { provider } => provider,
            Subject::Account { .. } => crate::providers::antigravity::ID,
            Subject::Lane { lane, .. } => lane,
        }
    }

    pub fn lane(&self) -> Option<&str> {
        match self {
            Subject::Lane { lane, .. } => Some(lane),
            _ => None,
        }
    }

    pub fn account(&self) -> Option<&str> {
        match self {
            Subject::Account { account } => Some(account),
            _ => None,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Subject::Provider { .. } => "provider",
            Subject::Account { .. } => "account",
            Subject::Lane { .. } => "lane",
        }
    }
}

/// One provider, account or lane that is out, as the watch keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outage {
    pub subject: Subject,
    /// What makes this the same outage: the breaker trip's `since`, a hold's or a cooldown's reset
    /// time, the run that ended on a quota. Another id is another outage.
    pub id: String,
    /// When it went out, or when the watch first saw it out (a hold and a cooldown marker carry no
    /// start of their own).
    pub since: DateTime<Utc>,
    pub expected_back: Option<DateTime<Utc>>,
    pub last_asked: Option<DateTime<Utc>>,
    pub next_ask_at: DateTime<Utc>,
    /// The login is dead: it is not asked, and the owner is told to sign in once.
    pub dead_login: bool,
    /// A question about it is running: never start a second one. Not kept over a restart.
    #[serde(default, skip_serializing)]
    pub asking: bool,
    /// The first good answer of a flap, which the notice waits for the second of.
    pub good_at: Option<DateTime<Utc>>,
    /// One good answer is not enough to tell this one as back (it flapped).
    pub needs_two: bool,
    pub said_sign_in: bool,
    pub told_out: bool,
    /// What was waiting for it when it was last looked at, so the notice can say it.
    pub waiting: usize,
}

impl Outage {
    /// When a question about it is next due: the reset time plus a minute, and every ten minutes.
    /// The pace runs from the last question, or from the start of the outage when none was asked —
    /// recomputing an unasked pace from `now` would postpone a provider that is looked at every pass
    /// for as long as it stays out.
    fn due(
        now: DateTime<Utc>,
        expected_back: Option<DateTime<Utc>>,
        last_asked: Option<DateTime<Utc>>,
        since: DateTime<Utc>,
    ) -> DateTime<Utc> {
        let every = Chrono::from_std(ASK_EVERY).unwrap();
        // The pace is a longest wait, the reset time a shortest one: whichever comes first, and
        // never in the past.
        let mut next = last_asked.unwrap_or(since) + every;
        if let Some(u) = expected_back {
            next = next.min(u + Chrono::from_std(AFTER_RESET).unwrap());
        }
        next.max(now)
    }
}

/// One line of the watch's log: an outage, a coming back, or a sign-in asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub at: DateTime<Utc>,
    /// `out`, `back` or `sign-in`.
    pub kind: String,
    pub subject: Subject,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    /// How long it was out, in seconds, for a `back` line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_for: Option<i64>,
    pub waiting: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed: Option<usize>,
}

impl LogEntry {
    /// `outSince` of a back line, which is what the pages and the notice show.
    fn out_since(&self) -> DateTime<Utc> {
        self.at - Chrono::seconds(self.out_for.unwrap_or(0).max(0))
    }
}

/// What the watch knows, all of it kept in `<state>/provider-watch.json`.
#[derive(Debug, Default)]
struct State {
    file: Option<PathBuf>,
    loaded: bool,
    outages: BTreeMap<String, Outage>,
    /// When a provider was last told as back: a new outage soon after that is a flap.
    back_at: BTreeMap<String, DateTime<Utc>>,
    /// When a provider was last seen free, which is what `backSince` on the pages shows.
    back_since: BTreeMap<String, DateTime<Utc>>,
    /// The back notices already sent, per provider: several accounts of one provider within
    /// [`FLAP`] are one notice.
    back_notice_at: BTreeMap<String, DateTime<Utc>>,
    /// The same window for the notice that a provider ran out, which the accounts of one provider
    /// share (point 3a).
    out_notice_at: BTreeMap<String, DateTime<Utc>>,
    log: VecDeque<LogEntry>,
    /// The agents that asked with `lagent providers watch <provider>`.
    watchers: BTreeMap<String, Vec<String>>,
    /// A good answer that must be confirmed by a second one a minute later (point 2). The outage is
    /// out of [`State::outages`] while it waits: the provider is open, and only the notice is held
    /// back.
    pending_back: BTreeMap<String, Outage>,
    /// A back whose runs the pace (two a minute) could not all set going: they go on from here,
    /// which the file keeps over a restart.
    pending_resume: Vec<Subject>,
    /// When a run was continued, for the pace of point 4. Not kept over a restart.
    resumed: VecDeque<DateTime<Utc>>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> MutexGuard<'static, State> {
    STATE
        .get_or_init(|| Mutex::new(State::default()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// The watch's file: beside the breaker's, so one state directory says where both live. No breaker
/// file is the breaker's own "memory only" and means the same here.
fn watch_file(breaker_file: Option<&Path>) -> Option<PathBuf> {
    breaker_file.map(|f| f.with_file_name(WATCH_FILE))
}

impl State {
    /// Read the file once per process, or again when the daemon's state directory changed. An
    /// unreadable one is an empty watch: the live sources say what is out anyway, so nothing is
    /// lost but the log.
    fn load(&mut self, file: Option<PathBuf>) {
        if self.loaded && self.file == file {
            return;
        }
        *self = State::default();
        self.loaded = true;
        self.file = file;
        let Some(file) = self.file.clone() else {
            return;
        };
        let Some(on_disk) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|s| serde_json::from_str::<OnDisk>(&s).ok())
        else {
            if file.exists() {
                tracing::warn!(file = %file.display(), "the provider watch could not read its state; starting empty");
            }
            return;
        };
        let OnDisk {
            outages,
            back_at,
            back_since,
            back_notice_at,
            out_notice_at,
            log,
            watchers,
            pending_back,
            pending_resume,
        } = on_disk;
        for (key, mut o) in outages {
            // A question that was in flight died with the daemon.
            o.asking = false;
            self.outages.insert(key, o);
        }
        self.pending_back = pending_back;
        self.pending_resume = pending_resume;
        self.back_at = back_at;
        self.back_since = back_since;
        self.back_notice_at = back_notice_at;
        self.out_notice_at = out_notice_at;
        self.log = log.into();
        self.watchers = watchers;
    }

    fn save(&self) {
        let Some(file) = self.file.clone() else {
            return;
        };
        let Ok(json) = serde_json::to_string_pretty(&OnDisk {
            outages: self.outages.clone(),
            back_at: self.back_at.clone(),
            back_since: self.back_since.clone(),
            back_notice_at: self.back_notice_at.clone(),
            out_notice_at: self.out_notice_at.clone(),
            log: self.log.iter().cloned().collect(),
            watchers: self.watchers.clone(),
            pending_back: self.pending_back.clone(),
            pending_resume: self.pending_resume.clone(),
        }) else {
            return;
        };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = file.with_extension("tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, file);
        }
    }

    fn push_log(&mut self, entry: LogEntry) {
        self.log.push_back(entry);
        while self.log.len() > LOG_KEEP {
            self.log.pop_front();
        }
    }

    /// The pace of point 4: [`RESUME_PER_MINUTE`] in a rolling minute.
    fn resume_room(&self, now: DateTime<Utc>) -> bool {
        self.resumed
            .iter()
            .filter(|at| **at > now - Chrono::seconds(60))
            .count()
            < RESUME_PER_MINUTE
    }

    fn mark_resumed(&mut self, now: DateTime<Utc>) {
        while self
            .resumed
            .front()
            .is_some_and(|at| *at <= now - Chrono::seconds(60))
        {
            self.resumed.pop_front();
        }
        self.resumed.push_back(now);
    }

    /// A subject whose runs the pace could not all set going: they go on from here, once.
    fn keep_waiting(&mut self, subject: &Subject) {
        if !self.pending_resume.iter().any(|s| s.key() == subject.key()) {
            self.pending_resume.push(subject.clone());
        }
    }

    fn drop_waiting(&mut self, subject: &Subject) {
        self.pending_resume.retain(|s| s.key() != subject.key());
    }
}

/// The shape of the watch's file. `asking` and the resume pace belong to this daemon and are not
/// written.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OnDisk {
    #[serde(default)]
    outages: BTreeMap<String, Outage>,
    #[serde(default)]
    back_at: BTreeMap<String, DateTime<Utc>>,
    #[serde(default)]
    back_since: BTreeMap<String, DateTime<Utc>>,
    #[serde(default)]
    back_notice_at: BTreeMap<String, DateTime<Utc>>,
    #[serde(default)]
    out_notice_at: BTreeMap<String, DateTime<Utc>>,
    #[serde(default)]
    log: Vec<LogEntry>,
    #[serde(default)]
    watchers: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pending_back: BTreeMap<String, Outage>,
    #[serde(default)]
    pending_resume: Vec<Subject>,
}

/// What a question found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The provider answers and takes work.
    Good,
    /// It answers and says it is out of quota: still out, and its reset time may have moved.
    Quota,
    /// It will not run anything until the owner signs in again.
    DeadLogin,
    /// Nothing was learned: no answer, a question that is not allowed, or one that did not run.
    Unknown,
}

impl Answer {
    fn word(self) -> &'static str {
        match self {
            Answer::Good => "good",
            Answer::Quota => "quota",
            Answer::DeadLogin => "dead-login",
            Answer::Unknown => "unknown",
        }
    }
}

/// A provider the watch found out, and what waits for it.
struct Sighting {
    subject: Subject,
    id: String,
    since: DateTime<Utc>,
    expected_back: Option<DateTime<Utc>>,
    dead_login: bool,
    waiting: usize,
}

/// Which live sources answered this pass: an outage that disappears because a source could not be
/// read is not a provider coming back.
#[derive(Debug, Default, Clone, Copy)]
struct Health {
    accounts_ok: bool,
    lanes_ok: bool,
}

/// What a pass decided to say, gathered under the lock and sent after it is dropped.
enum Speak {
    Out {
        label: String,
        provider: String,
        until: Option<DateTime<Utc>>,
        waiting: usize,
    },
    SignIn {
        label: String,
        provider: String,
    },
}

/// The answer of one `lane` command: whether it worked, and everything it said.
struct LaneRun {
    ok: bool,
    text: String,
}

/// `1 h 48 min`, `42 min`, `9 s` — a length as the owner's notice says it.
fn for_how_long(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs} s")
    } else if secs < 3600 {
        format!("{} min", secs / 60)
    } else {
        format!("{} h {} min", secs / 3600, (secs % 3600) / 60)
    }
}

fn seconds(d: Duration) -> i64 {
    i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
}

/// When a provider is expected back, in the owner's words: `about 17:00` for the rest of his day,
/// `about nov 4, 12pm` when it is later than that.
fn about_back(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let tz: chrono_tz::Tz = super::owner_timezone().parse().unwrap_or(chrono_tz::UTC);
    let local = at.with_timezone(&tz);
    if local.date_naive() == now.with_timezone(&tz).date_naive() {
        format!("about {}", local.format("%H:%M"))
    } else {
        format!(
            "about {}",
            local.format("%b %-d, %-I:%M%p").to_string().to_lowercase()
        )
    }
}

/// A name for a notice: the label, or the id, with its first letter up.
fn named(label: &str) -> String {
    let mut out = label.to_string();
    if let Some(c) = out.chars().next() {
        out.replace_range(..c.len_utf8(), &c.to_uppercase().to_string());
    }
    out
}

fn iso(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn read_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// Whether a provider's own words say it is out of quota.
fn quota_words(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "quota",
        "rate limit",
        "rate-limit",
        "usage limit",
        "credits",
        "429",
        "exhausted",
        "resets",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

/// What the words of a failed provider answer mean. Qoder's CLI reports both cases in its own words,
/// so its two extra tests are only run for it.
fn answer_words(provider: &str, text: &str) -> Answer {
    if super::breaker::is_auth_failure(text)
        || (provider == "qoder" && super::breaker::is_qoder_auth_failure(text))
    {
        Answer::DeadLogin
    } else if quota_words(text)
        || (provider == "qoder" && super::breaker::is_qoder_quota_failure(text))
    {
        Answer::Quota
    } else {
        Answer::Unknown
    }
}

/// The agent behind a caller id (`agent:<id>`), when the create was another agent's.
fn caller_agent(caller: &str) -> Option<String> {
    caller
        .strip_prefix("agent:")
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// A lane name is used as a file name: nothing that could escape the cooldown directory passes.
fn lane_names_file(lane: &str) -> bool {
    !lane.is_empty()
        && lane
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `lane`'s two words for a run that stopped on a quota.
fn lane_state_is_quota(state: &str) -> bool {
    matches!(state, "all_exhausted" | "dirty_after_quota")
}

/// Whether a cooldown's reason says the login, not the quota, is the problem.
fn dead_login_words(reason: &str) -> bool {
    let lower = reason.to_lowercase();
    lower.contains("login") || lower.contains("sign in") || lower.contains("auth")
}

fn outage_json(o: &Outage) -> Value {
    json!({
        "kind": o.subject.kind(),
        "name": o.subject.ask_name(),
        "provider": o.subject.provider(),
        "outSince": iso(o.since),
        "expectedBack": o.expected_back.map(iso),
        "lastAsked": o.last_asked.map(iso),
        "nextAskAt": iso(o.next_ask_at),
        "deadLogin": o.dead_login,
        "asking": o.asking,
        "needsTwo": o.needs_two,
        "waiting": o.waiting,
    })
}

fn line_json(l: &LogEntry) -> Value {
    json!({
        "at": iso(l.at),
        "kind": l.kind,
        "provider": l.provider,
        "account": l.account,
        "lane": l.lane,
        "until": l.until.map(iso),
        "outFor": l.out_for,
        "outSince": iso(l.out_since()),
        "waiting": l.waiting,
        "resumed": l.resumed,
    })
}

/// Did this agent's run stop on the subject the watch follows, so that it is the watch's to set
/// going again?
///
/// A run the auto-handoff is still working on (`lucina.handoff=pending`) counts: the handoff is
/// looking for another provider precisely because this one is out, and it leaves the run in error
/// when it finds none. A run a handoff moved elsewhere carries `CONTINUED_ON_LABEL`, and a closed one
/// is archived: neither waits for this provider any more.
fn stopped_on(a: &super::Agent, subject: &Subject) -> bool {
    let r = &a.record;
    if r.internal || r.external || r.archived_at.is_some() {
        return false;
    }
    if a.k.status != AgentStatus::Error {
        return false;
    }
    if r.labels.contains_key(CONTINUED_ON_LABEL) {
        return false;
    }
    if !stopped_on_a_limit(a, Utc::now()) {
        return false;
    }
    match subject {
        Subject::Provider { provider } => r.provider == *provider,
        Subject::Account { account } => {
            r.provider == crate::providers::antigravity::ID
                && r.labels
                    .get(ACCOUNT_ID_LABEL)
                    .is_some_and(|bound| bound == account)
        }
        Subject::Lane { lane, .. } => r.labels.get(LANE_LABEL).map(String::as_str) == Some(lane),
    }
}

/// A run older than this has been settled some other way; it is not set going again by itself.
const GOES_ON_WITHIN: i64 = 48;

/// Whether what ended the run was a limit, and lately. A run that failed on its own work, or weeks ago, has
/// nothing to do with its provider coming back.
fn stopped_on_a_limit(a: &super::Agent, now: DateTime<Utc>) -> bool {
    let text = super::breaker::failure_text(a);
    let limit = quota_words(&text)
        || text.contains("code: quota")
        || super::breaker::is_subscription_failure(&text)
        || (a.record.provider == "qoder" && super::breaker::is_qoder_quota_failure(&text));
    let lately =
        read_time(&a.record.updated_at).is_none_or(|t| now - t < Chrono::hours(GOES_ON_WITHIN));
    limit && lately
}

/// An agent waiting for a slot on this subject: it counts as waiting, and the queue dispatcher —
/// not the watch — starts it.
fn queues_for(a: &super::Agent, subject: &Subject, queue: &BTreeSet<String>) -> bool {
    let r = &a.record;
    if !queue.contains(&r.id) {
        return false;
    }
    match subject {
        Subject::Provider { provider } => r.provider == *provider,
        Subject::Account { .. } => r.provider == crate::providers::antigravity::ID,
        Subject::Lane { lane, .. } => {
            r.provider == *lane || r.labels.get(LANE_LABEL).map(String::as_str) == Some(lane)
        }
    }
}

/// Whether the owner started this run himself, which is what goes on first.
fn owner_run(a: &super::Agent) -> bool {
    let r = &a.record;
    r.labels.contains_key(STARTED_ON_DEVICE_LABEL)
        || r.labels
            .get(CALLER_LABEL)
            .is_some_and(|c| c == "local" || c.starts_with("device:"))
}

/// One run the watch may continue, with why it may not.
struct StoppedRun {
    id: String,
    owner: bool,
    created: DateTime<Utc>,
    skipped: Option<&'static str>,
    caller: Option<String>,
}

/// A run that was archived, handed on, or replaced by a newer one in the same directory is left
/// alone.
fn left_alone(a: &super::Agent, replaced: bool) -> Option<&'static str> {
    let r = &a.record;
    if r.archived_at.is_some() {
        return Some("archived");
    }
    if r.labels.contains_key(CONTINUED_ON_LABEL) {
        return Some("another agent has taken it on");
    }
    if replaced {
        return Some("a newer run works in its directory");
    }
    if matches!(
        a.k.status,
        AgentStatus::Initializing | AgentStatus::Running | AgentStatus::Idle
    ) {
        return Some("it is running again already");
    }
    None
}

/// The watch runs one pass at a time: a question that takes its 60 s must not be started again by
/// the next tick.
static PASS_RUNNING: AtomicBool = AtomicBool::new(false);

struct Guard(&'static AtomicBool);

impl Guard {
    fn try_new(flag: &'static AtomicBool) -> Option<Guard> {
        (!flag.swap(true, Ordering::SeqCst)).then_some(Guard(flag))
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Manager {
    /// Starts the watch task, in the shape of the Antigravity poller, ended by
    /// [`Manager::close_streams`]. Spawned only where a runtime is running, so a synchronous
    /// `Manager::open_with` in a test does not panic.
    pub fn spawn_provider_watch(&self) {
        if self.inner.options.breaker_file.is_none() {
            tracing::debug!("provider watch off: no state directory for its file");
            return;
        }
        self.read_state();
        let manager = self.clone();
        tokio::spawn(async move {
            let settings = WatchSettings::load();
            let mut closing = manager.closing();
            let mut tick = tokio::time::interval(tick_every());
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            tick.tick().await;
            loop {
                tokio::select! {
                    _ = closing.changed() => { if *closing.borrow() { break } }
                    _ = tick.tick() => {
                        // `run_pass` holds off a second pass itself. Taking its guard here as well made
                        // every pass of the real service return at once (VS-C154).
                        manager.run_pass(Utc::now(), &settings).await;
                    }
                }
            }
        });
        tracing::info!("provider watch started");
    }

    /// What the watch holds, read from this daemon's file.
    fn read_state(&self) {
        let file = watch_file(self.inner.options.breaker_file.as_deref());
        state().load(file);
    }

    /// Forget what this process holds and read the file again: what a restart of the service does.
    /// The daemon itself never calls this — it starts with an empty process and loads once.
    pub fn reload_watch_state(&self) {
        let file = watch_file(self.inner.options.breaker_file.as_deref());
        let mut st = state();
        *st = State::default();
        st.load(file);
    }

    fn settings(&self) -> WatchSettings {
        WatchSettings::load()
    }

    /// One pass of the watch at `now`, on the settings as the file has them. The clock is handed in
    /// so a test can walk it.
    pub async fn watch_pass(&self, now: DateTime<Utc>) {
        let settings = self.settings();
        self.run_pass(now, &settings).await;
    }

    async fn run_pass(&self, now: DateTime<Utc>, settings: &WatchSettings) {
        let Some(_guard) = Guard::try_new(&PASS_RUNNING) else {
            // A question that takes its 60 s outlives the tick it started on.
            return;
        };
        self.read_state();
        let every = Chrono::from_std(ASK_EVERY).unwrap();
        let (sighted, health) = self.sightings(now).await;
        let mut speak: Vec<Speak> = Vec::new();
        let mut ask: Vec<Subject> = Vec::new();
        let mut reopened: Vec<Outage> = Vec::new();
        let mut confirming: Vec<Outage> = Vec::new();
        {
            let mut st = state();
            let seen: BTreeSet<String> = sighted.iter().map(|s| s.subject.key()).collect();
            // A provider that ran out again has no coming back to confirm.
            st.pending_back.retain(|key, _| !seen.contains(key));
            st.outages.retain(|key, o| {
                if seen.contains(key) {
                    return true;
                }
                // Gone from the sources. When the source answered, it says the provider is free:
                // the breaker was cleared by hand, or a run of an agent got through.
                let free = match o.subject {
                    Subject::Provider { .. } => true,
                    Subject::Account { .. } => health.accounts_ok,
                    Subject::Lane { .. } => health.lanes_ok,
                };
                if free && !o.dead_login {
                    reopened.push(o.clone());
                    return false;
                }
                // A source that did not answer, or a login that is still dead: keep following it,
                // on the usual pace.
                o.next_ask_at = now + every;
                true
            });
            // The notices that a first good answer put a minute behind.
            let due: Vec<String> = st
                .pending_back
                .iter()
                .filter(|(_, o)| now >= o.next_ask_at)
                .map(|(key, _)| key.clone())
                .collect();
            for key in due {
                if let Some(o) = st.pending_back.remove(&key) {
                    confirming.push(o);
                }
            }
            for s in &sighted {
                let key = s.subject.key();
                let provider = s.subject.provider();
                // Point 2: a second good answer is needed when the provider was told as back within
                // FLAP, or when it ran out again while a coming back was being confirmed.
                let needs_two = st
                    .back_at
                    .get(&provider)
                    .is_some_and(|at| *at >= now - Chrono::from_std(FLAP).unwrap())
                    || st.pending_back.contains_key(&key);
                match st.outages.get_mut(&key) {
                    Some(o) => {
                        if o.id != s.id {
                            // The same provider ran out again: another outage.
                            o.id = s.id.clone();
                            o.since = s.since;
                            o.good_at = None;
                            o.said_sign_in = false;
                            o.told_out = false;
                            o.needs_two = needs_two;
                        }
                        o.expected_back = s.expected_back;
                        o.dead_login |= s.dead_login;
                        o.waiting = s.waiting;
                        o.next_ask_at = Outage::due(now, s.expected_back, o.last_asked, o.since);
                    }
                    None => {
                        st.outages.insert(
                            key.clone(),
                            Outage {
                                subject: s.subject.clone(),
                                id: s.id.clone(),
                                since: s.since,
                                expected_back: s.expected_back,
                                last_asked: None,
                                next_ask_at: Outage::due(now, s.expected_back, None, s.since),
                                dead_login: s.dead_login,
                                asking: false,
                                good_at: None,
                                needs_two,
                                said_sign_in: false,
                                told_out: false,
                                waiting: s.waiting,
                            },
                        );
                        st.push_log(LogEntry {
                            at: now,
                            kind: "out".into(),
                            subject: s.subject.clone(),
                            provider: provider.clone(),
                            account: s.subject.account().map(str::to_string),
                            lane: s.subject.lane().map(str::to_string),
                            until: s.expected_back,
                            out_for: None,
                            waiting: s.waiting,
                            resumed: None,
                        });
                        // A dead login gets the sign-in below, not an "is out until about" that it
                        // cannot answer.
                        if !s.dead_login {
                            if let Some(o) = st.outages.get_mut(&key) {
                                o.told_out = true;
                            }
                            speak.push(Speak::Out {
                                label: self.label_of(&s.subject),
                                provider,
                                until: s.expected_back,
                                waiting: s.waiting,
                            });
                        }
                    }
                }
                // A dead login is not asked; the owner is told to sign in, once per outage.
                let sign_in = st.outages.get_mut(&key).and_then(|o| {
                    (o.dead_login && !o.said_sign_in).then(|| {
                        o.said_sign_in = true;
                        (
                            LogEntry {
                                at: now,
                                kind: "sign-in".into(),
                                subject: o.subject.clone(),
                                provider: o.subject.provider(),
                                account: o.subject.account().map(str::to_string),
                                lane: o.subject.lane().map(str::to_string),
                                until: None,
                                out_for: None,
                                waiting: o.waiting,
                                resumed: None,
                            },
                            Speak::SignIn {
                                label: self.label_of(&o.subject),
                                provider: o.subject.provider(),
                            },
                        )
                    })
                });
                if let Some((entry, word)) = sign_in {
                    st.push_log(entry);
                    speak.push(word);
                }
                if let Some(o) = st.outages.get_mut(&key) {
                    if !o.dead_login && !o.asking && now >= o.next_ask_at {
                        if settings.may_ask(o.subject.ask_name()) {
                            o.asking = true;
                            o.next_ask_at = now + every;
                            ask.push(o.subject.clone());
                        } else {
                            // Asking it would cost money: it is followed, and never asked.
                            o.next_ask_at = now + every;
                        }
                    }
                }
            }
            st.save();
        }
        for word in speak {
            self.say(word, now, settings);
        }
        for o in reopened {
            // A provider that came back on its own, with nobody asking it: told the same way, but
            // the watch never measured the length of it.
            self.announce_back(&o, now, None, settings).await;
        }
        for o in confirming {
            self.confirm_back(o, now, settings).await;
        }
        self.drain_waiting(now, settings).await;
        for subject in &ask {
            let answer = self.ask(subject, now).await;
            self.settle(subject, now, answer, settings).await;
        }
    }

    /// The second good answer of a flap (point 2). Where a question is allowed the provider is
    /// asked again; a lane and a held account are confirmed by the source that says the same thing,
    /// which is what [`Manager::sightings`] re-reads every pass.
    async fn confirm_back(&self, o: Outage, now: DateTime<Utc>, settings: &WatchSettings) {
        let key = o.subject.key();
        if settings.may_ask(o.subject.ask_name()) {
            let answer = self.ask(&o.subject, now).await;
            if answer != Answer::Good {
                tracing::info!(subject = %key, answer = answer.word(), "it ran out again before the second answer");
                // Staying cautious: the window that needs two good answers is held open.
                let mut st = state();
                st.back_at.insert(o.subject.provider(), now);
                st.save();
                return;
            }
        }
        // Out for the length of the trip, which ended at the first of the two good answers.
        let measured = o
            .good_at
            .unwrap_or(o.since)
            .signed_duration_since(o.since)
            .to_std()
            .unwrap_or(Duration::ZERO);
        self.announce_back(&o, now, Some(measured.max(Duration::ZERO)), settings)
            .await;
    }

    /// What is out right now, and which sources said so.
    async fn sightings(&self, now: DateTime<Utc>) -> (Vec<Sighting>, Health) {
        let mut health = Health::default();
        let mut out: Vec<Sighting> = Vec::new();
        for (provider, trip) in self.inner.breaker.list() {
            let subject = Subject::Provider {
                provider: provider.clone(),
            };
            out.push(Sighting {
                waiting: self.waiting_on(&subject),
                subject,
                id: format!("trip:{}", trip.since),
                since: read_time(&trip.since).unwrap_or(now),
                expected_back: trip.until.as_deref().and_then(read_time),
                dead_login: trip.reason == AUTH_REASON,
            });
        }
        health.accounts_ok = true;
        match self.antigravity_accounts_view() {
            Ok(view) => {
                for a in view.accounts.iter().filter(|a| a.entry.signed_in) {
                    let Some(raw) = a.exhausted_until.as_deref() else {
                        continue;
                    };
                    let Some(until) = read_time(raw).filter(|u| *u > now) else {
                        continue;
                    };
                    let subject = Subject::Account {
                        account: a.entry.id.clone(),
                    };
                    out.push(Sighting {
                        waiting: self.waiting_on(&subject),
                        subject,
                        id: format!("hold:{}", iso(until)),
                        since: now,
                        expected_back: Some(until),
                        dead_login: false,
                    });
                }
            }
            Err(e) => {
                health.accounts_ok = false;
                tracing::warn!(error = ?e, "the watch could not read the Antigravity accounts");
            }
        }
        health.lanes_ok = true;
        out.extend(self.lane_outages(now).await);
        (out, health)
    }

    /// The lanes that are cooling, or whose newest run ended on a quota. Off entirely without a
    /// `lane` binary, whose path is a setting.
    async fn lane_outages(&self, now: DateTime<Utc>) -> Vec<Sighting> {
        let Some(bin) = self.inner.options.work.lane.clone() else {
            return Vec::new();
        };
        let mut by_lane: BTreeMap<String, Sighting> = BTreeMap::new();
        // `lane cooldown ls --json` when the installed lane has it, else the markers on disk.
        let listed = match self.run_lane(&bin, &["cooldown", "ls", "--json"]).await {
            Ok(r) if r.ok => Some(r.text),
            _ => None,
        };
        if let Some(text) = listed {
            for line in text.lines() {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let Some(name) = v
                    .get("lane")
                    .or_else(|| v.get("name"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let until = ["until", "cooldownUntil", "expiresAt"]
                    .iter()
                    .filter_map(|k| v.get(*k).and_then(Value::as_str))
                    .find_map(read_time);
                // A reset that has passed is still an outage until a question is answered: the lane
                // leaves `cooldown ls` on its own clock, and that is not a coming back (point 2).
                let dead = v
                    .get("reason")
                    .and_then(Value::as_str)
                    .is_some_and(dead_login_words);
                if until.is_none() && !dead {
                    continue;
                }
                by_lane.insert(name.to_string(), self.lane_sighting(name, until, dead, 0));
            }
        } else {
            for (name, cd) in self.lane_cooldowns_cached() {
                // What somebody put on hold is theirs to end: not an outage to follow.
                if !cd.cooling || cd.by_hand {
                    continue;
                }
                // As above: a marker whose reset has passed is asked, not taken as back.
                let until = cd.until.as_deref().and_then(read_time);
                let dead = cd.reason.as_deref().is_some_and(dead_login_words);
                if until.is_none() && !dead {
                    continue;
                }
                by_lane.insert(name.clone(), self.lane_sighting(&name, until, dead, 0));
            }
        }
        // A lane whose newest run ended on a quota, whether or not a marker was left behind.
        let Some(rows) = self.lane_ls_rows(&bin).await else {
            return by_lane.into_values().collect();
        };
        let mut newest: BTreeMap<String, (String, DateTime<Utc>)> = BTreeMap::new();
        let mut queued: BTreeMap<String, usize> = BTreeMap::new();
        for row in &rows {
            let Some(lane) = row
                .get("final_lane")
                .and_then(Value::as_str)
                .or_else(|| row.get("category").and_then(Value::as_str))
            else {
                continue;
            };
            let at = row
                .get("updated")
                .and_then(Value::as_str)
                .and_then(read_time)
                .unwrap_or(now);
            if row.get("state").and_then(Value::as_str) == Some("queued") {
                *queued.entry(lane.to_string()).or_default() += 1;
            }
            match newest.get(lane) {
                Some((_, keep)) if *keep >= at => {}
                _ => {
                    newest.insert(
                        lane.to_string(),
                        (
                            row.get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            at,
                        ),
                    );
                }
            }
        }
        for (lane, (id, at)) in newest {
            let waiting = queued.get(&lane).copied().unwrap_or(0);
            if let Some(o) = by_lane.get_mut(&lane) {
                o.waiting += waiting;
                if o.expected_back.is_none() {
                    o.expected_back = Some(at);
                    o.id = format!("run:{id}");
                }
                continue;
            }
            if !self.lane_run_ended_on_quota(&bin, &id).await {
                continue;
            }
            by_lane.insert(
                lane.clone(),
                self.lane_sighting(&lane, Some(at), false, waiting),
            );
        }
        by_lane.into_values().collect()
    }

    fn lane_sighting(
        &self,
        lane: &str,
        until: Option<DateTime<Utc>>,
        dead: bool,
        queued: usize,
    ) -> Sighting {
        let subject = Subject::Lane {
            lane: lane.to_string(),
            provider: self.lane_provider(lane),
        };
        let waiting = self.waiting_on(&subject) + queued;
        Sighting {
            subject,
            id: match until {
                Some(u) => format!("cool:{}", iso(u)),
                None => format!("run:{lane}"),
            },
            since: Utc::now(),
            expected_back: until,
            dead_login: dead,
            waiting,
        }
    }

    /// The provider a lane runs, when the owner's lane config says one.
    fn lane_provider(&self, lane: &str) -> Option<String> {
        self.inner
            .lanes
            .lanes
            .get(lane)
            .and_then(|l| crate::lane::agentd_provider(lane, l).map(|(p, _)| p.to_string()))
    }

    /// One `lane` command, capped at [`ASK_LIMIT`], with the environment a lane child gets.
    async fn run_lane(&self, bin: &Path, args: &[&str]) -> Result<LaneRun, String> {
        let joined = args.join(" ");
        let mut cmd = super::work::clean_command(bin);
        cmd.args(args).stdin(Stdio::null());
        let out = tokio::time::timeout(ASK_LIMIT, cmd.output())
            .await
            .map_err(|_| format!("lane {joined} timed out"))?
            .map_err(|e| format!("lane {joined}: {e}"))?;
        let mut text = String::from_utf8_lossy(&out.stdout).to_string();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        if !text.is_empty() && !err.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&err);
        Ok(LaneRun {
            ok: out.status.success(),
            text,
        })
    }

    async fn lane_ls_rows(&self, bin: &Path) -> Option<Vec<Value>> {
        let run = self
            .run_lane(bin, &["ls", "--json", "--limit", "200"])
            .await
            .ok()?;
        run.ok
            .then(|| lucina_agents::work::parse_ls(&run.text).rows)
    }

    /// Whether the newest run of a lane stopped on a quota. `lane status --json <id>`, cheap: one
    /// call per lane that has no cooldown marker of its own.
    async fn lane_run_ended_on_quota(&self, bin: &Path, id: &str) -> bool {
        if id.is_empty() {
            return false;
        }
        let Ok(run) = self.run_lane(bin, &["status", "--json", id]).await else {
            return false;
        };
        if !run.ok {
            return false;
        }
        let line = run
            .text
            .lines()
            .find(|l| l.trim_start().starts_with('{'))
            .unwrap_or("");
        serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| v.get("state").and_then(Value::as_str).map(str::to_string))
            .is_some_and(|s| lane_state_is_quota(&s))
    }

    /// The cheapest question that exists for this provider. `now` is the watch's clock, the same one
    /// the test hands in.
    async fn ask(&self, subject: &Subject, now: DateTime<Utc>) -> Answer {
        match subject {
            Subject::Lane { lane, .. } => self.ask_lane(lane).await,
            Subject::Account { account } => self.ask_account(account, now).await,
            Subject::Provider { provider } => self.ask_provider(provider).await,
        }
    }

    /// `lane probe --lane <name>`: an answer without quota words means the lane takes work again.
    async fn ask_lane(&self, lane: &str) -> Answer {
        let Some(bin) = self.inner.options.work.lane.clone() else {
            return Answer::Unknown;
        };
        match self.run_lane(&bin, &["probe", "--lane", lane]).await {
            Ok(run) => {
                if quota_words(&run.text) {
                    Answer::Quota
                } else if run.ok {
                    Answer::Good
                } else {
                    // A lane with no `probe` command, or one that could not answer.
                    Answer::Unknown
                }
            }
            Err(e) => {
                tracing::debug!(lane, error = %e, "the lane probe said nothing");
                Answer::Unknown
            }
        }
    }

    /// The usage query for one Antigravity account.
    async fn ask_account(&self, account: &str, now: DateTime<Utc>) -> Answer {
        let Some(p) = self.antigravity_provider() else {
            return Answer::Unknown;
        };
        let Some(agy) = p.antigravity() else {
            return Answer::Unknown;
        };
        agy.pool().poll_account_usage(&agy.bin, account).await;
        let Ok(view) = self.antigravity_accounts_view() else {
            return Answer::Unknown;
        };
        let Some(a) = view
            .accounts
            .iter()
            .find(|a| a.entry.id == account || a.entry.label == account)
        else {
            return Answer::Unknown;
        };
        if !a.entry.signed_in {
            return Answer::DeadLogin;
        }
        if crate::providers::antigravity::is_held(a, now)
            || crate::providers::antigravity::is_gemini_usage_exhausted(a, now)
        {
            Answer::Quota
        } else {
            Answer::Good
        }
    }

    /// The provider's own reply-with-ok run: one session, asked, closed. It goes to the provider
    /// directly rather than through `create` because the question is asked *while the provider is
    /// refused* — the breaker's own wait is what the watch is checking on, and a create refused by it
    /// could never answer. The good answer opens the provider again ([`Manager::open_source`]), which
    /// is where the breaker is told.
    async fn ask_provider(&self, provider: &str) -> Answer {
        let Some(p) = self.inner.providers.get(provider).cloned() else {
            tracing::debug!(provider, "the provider the watch follows is not registered");
            return Answer::Unknown;
        };
        let Some(cwd) = self.probe_dir() else {
            return Answer::Unknown;
        };
        let config = SessionConfig {
            cwd,
            has_initial_prompt: true,
            ..SessionConfig::default()
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let limit = ASK_LIMIT;
        let session = match tokio::time::timeout(limit, p.create_session(config, tx)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return answer_words(provider, &e.to_string()),
            Err(_) => {
                tracing::debug!(provider, "the provider check did not answer in time");
                return Answer::Unknown;
            }
        };
        let answer = match tokio::time::timeout(limit, session.start_turn(PROBE_PROMPT, None)).await
        {
            Err(_) => Answer::Unknown,
            Ok(Err(e)) => answer_words(provider, &e.to_string()),
            Ok(Ok(_)) => tokio::time::timeout(limit, async {
                while let Some(event) = rx.recv().await {
                    match event {
                        StreamEvent::TurnCompleted { .. } => return Answer::Good,
                        StreamEvent::TurnFailed { error, code, .. } => {
                            let text = match code {
                                Some(c) => format!("{error} {c}"),
                                None => error,
                            };
                            return answer_words(provider, &text);
                        }
                        _ => {}
                    }
                }
                Answer::Unknown
            })
            .await
            .unwrap_or(Answer::Unknown),
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), session.close()).await;
        answer
    }

    /// A directory that is nobody's checkout, for a check run to sit in.
    fn probe_dir(&self) -> Option<String> {
        let base = self
            .inner
            .options
            .breaker_file
            .as_ref()
            .and_then(|f| f.parent().map(Path::to_path_buf))
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join(".local/state/lucina-agentd"))
            })?;
        let dir = base.join("probe");
        match std::fs::create_dir_all(&dir) {
            Ok(()) => Some(dir.display().to_string()),
            Err(e) => {
                tracing::debug!(error = %e, dir = %dir.display(), "no directory for a provider check");
                None
            }
        }
    }

    /// What a provider's answer means (points 2 and 3).
    async fn settle(
        &self,
        subject: &Subject,
        now: DateTime<Utc>,
        answer: Answer,
        settings: &WatchSettings,
    ) {
        let key = subject.key();
        let mut back: Option<(Outage, Duration)> = None;
        {
            self.read_state();
            let mut st = state();
            let Some(o) = st.outages.get_mut(&key) else {
                // Hand-asked, and nothing was followed: the answer is for the caller alone.
                return;
            };
            o.asking = false;
            o.last_asked = Some(now);
            match answer {
                Answer::Good => {
                    // Point 2: after a flap, one good answer opens the provider and the notice waits
                    // for a second one a minute later. The outage leaves the watch's sight until
                    // then, so the provider is not shown as out while its notice is held back.
                    if o.needs_two {
                        o.good_at = Some(now);
                        o.next_ask_at = now + Chrono::from_std(FLAP_AGAIN).unwrap();
                        let pending = o.clone();
                        st.outages.remove(&key);
                        st.pending_back.insert(key.clone(), pending);
                        self.open_source(subject);
                        st.save();
                        return;
                    }
                    let out_for = now
                        .signed_duration_since(o.since)
                        .to_std()
                        .unwrap_or(Duration::ZERO);
                    let gone = st.outages.remove(&key).expect("it was there");
                    back = Some((gone, out_for));
                }
                Answer::Quota | Answer::Unknown => {
                    o.good_at = None;
                    o.next_ask_at = now + Chrono::from_std(ASK_EVERY).unwrap();
                }
                Answer::DeadLogin => {
                    o.good_at = None;
                    o.dead_login = true;
                }
            }
            st.save();
        }
        if let Some((o, out_for)) = back {
            self.announce_back(&o, now, Some(out_for), settings).await;
        }
    }

    /// Tell the owner, the agents and the pages that a provider is back, and set the waiting runs
    /// going. `out_for` is what the watch measured; a source that cleared itself has no measurement
    /// and uses the outage's own start.
    async fn announce_back(
        &self,
        o: &Outage,
        now: DateTime<Utc>,
        out_for: Option<Duration>,
        settings: &WatchSettings,
    ) {
        let subject = o.subject.clone();
        let provider = subject.provider();
        let measured = out_for
            .or_else(|| now.signed_duration_since(o.since).to_std().ok())
            .unwrap_or(Duration::ZERO);
        let waiting = self.waiting_on(&subject);
        let (resumed, _owed) = if settings.resume_on_provider_back {
            self.resume_waiting(&subject, now, settings).await
        } else {
            (0, 0)
        };
        let entry = LogEntry {
            at: now,
            kind: "back".into(),
            subject: subject.clone(),
            provider: provider.clone(),
            account: subject.account().map(str::to_string),
            lane: subject.lane().map(str::to_string),
            until: None,
            out_for: Some(seconds(measured)),
            waiting,
            resumed: Some(resumed),
        };
        {
            let mut st = state();
            st.back_at.insert(provider.clone(), now);
            st.back_since.insert(provider.clone(), now);
            // A coming back ends the outage that was noticed: a run out again after it is a new
            // outage, so its notice is not held back by the window of the last one.
            st.out_notice_at.remove(&provider);
            if let Some(lane) = subject.lane() {
                st.back_since.insert(lane.to_string(), now);
            }
            st.push_log(entry.clone());
            st.save();
        }
        self.open_source(&subject);
        self.publish_back(&entry, measured, waiting, resumed);
        self.notify_back(&entry, measured, waiting, resumed, settings);
        self.message_back(&entry, &subject, waiting, resumed);
        tracing::info!(
            provider,
            out_for = %for_how_long(measured),
            waiting,
            resumed,
            "a provider the watch followed is back"
        );
    }

    /// The first good answer opens the provider again: the breaker is cleared, the hold's reset time
    /// is given back, and the lane's cooldown marker is removed.
    fn open_source(&self, subject: &Subject) {
        match subject {
            Subject::Provider { provider } => {
                if self.inner.breaker.clear(provider) {
                    tracing::info!(
                        provider,
                        "cleared the provider breaker: the watch asked and it answered"
                    );
                }
            }
            Subject::Account { account } => {
                // A hold is `exhaustedUntil > now`, so writing the hour that has come clears it.
                if let Some(p) = self.antigravity_provider() {
                    if let Some(agy) = p.antigravity() {
                        if let Err(e) =
                            agy.pool()
                                .mark_exhausted(account, Utc::now(), "back: the watch asked")
                        {
                            tracing::warn!(account, error = ?e, "could not clear the Antigravity hold");
                        }
                    }
                }
            }
            Subject::Lane { lane, .. } => self.clear_cooldown(lane),
        }
    }

    /// Remove a lane's cooldown marker, the only place a lane is cooling, and forget it from the
    /// cached scan the pages read.
    fn clear_cooldown(&self, lane: &str) {
        if !lane_names_file(lane) {
            tracing::warn!(lane, "a lane name cannot name its cooldown file");
            return;
        }
        for dir in crate::lane::cooldown_dirs() {
            let path = dir.join(format!("{lane}.json"));
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    tracing::info!(lane, path = %path.display(), "cleared the lane cooldown: the watch asked and it answered");
                    self.forget_cooldown(lane);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!(lane, error = %e, "could not clear the lane cooldown"),
            }
        }
    }

    /// Take a lane out of the cached cooldown scan, so `GET /providers` says it is free at once
    /// instead of after the five-second cache.
    fn forget_cooldown(&self, lane: &str) {
        let mut cache = self
            .inner
            .cooldowns
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(cd) = cache.map.get_mut(lane) {
            cd.cooling = false;
            cd.quota = false;
            cd.until = None;
        }
    }

    /// What the watch decided to say (point 3a).
    fn say(&self, word: Speak, now: DateTime<Utc>, settings: &WatchSettings) {
        let Some(n) = &self.inner.options.notifier else {
            return;
        };
        match word {
            Speak::Out {
                label,
                provider,
                until,
                waiting,
            } => {
                if !settings.notify_provider_out || waiting == 0 {
                    return;
                }
                {
                    let mut st = state();
                    // Several accounts of one provider within the flap window are one notice, the
                    // same way its coming back is (point 3a).
                    if st
                        .out_notice_at
                        .get(&provider)
                        .is_some_and(|at| now - *at < Chrono::from_std(FLAP).unwrap())
                    {
                        return;
                    }
                    st.out_notice_at.insert(provider.clone(), now);
                    st.save();
                }
                // Asked here and not where the outage is noted: the router reads the watch's state, which
                // is locked there.
                let other = self.other_provider(&provider);
                let when = until
                    .map(|u| about_back(u, now))
                    .unwrap_or_else(|| "until later".to_string());
                let goes_on = match &other {
                    Some(p) => format!("Work goes on with {}.", self.watch_name(p)),
                    None => "Nothing else is free to take it.".to_string(),
                };
                n.send(crate::notify::Push {
                    category: "agent",
                    title: Some(format!("{label} is out {when}")),
                    body: format!("{label} is out {when}. {goes_on}"),
                    route: format!("/providers/{provider}"),
                    dedup_key: format!("provider-out:{provider}:{}", until.map(iso).unwrap_or_else(|| "said".to_string())),
                    data: json!({"provider": provider, "until": until.map(iso), "waiting": waiting, "goesOnWith": other}),
                });
            }
            Speak::SignIn { label, provider } => {
                if !settings.notify_provider_out {
                    return;
                }
                n.send(crate::notify::Push {
                    category: "agent",
                    title: Some(format!("{label} needs you to sign in")),
                    body: format!("{label} will not run anything until its login works again. Sign in, and it is asked again."),
                    route: format!("/providers/{provider}"),
                    dedup_key: format!("provider-sign-in:{provider}"),
                    data: json!({"provider": provider, "reason": AUTH_REASON}),
                });
            }
        }
    }

    /// The provider that takes the work while `out` is out: the router's pick ([`crate::router`]).
    fn other_provider(&self, out: &str) -> Option<String> {
        self.route(crate::router::Kind::Build, "")
            .into_iter()
            .find(|r| r.open() && r.entry.provider != out)
            .map(|r| r.entry.provider)
    }

    /// The push that says a provider is back.
    fn notify_back(
        &self,
        entry: &LogEntry,
        out_for: Duration,
        waiting: usize,
        resumed: usize,
        settings: &WatchSettings,
    ) {
        if !settings.notify_provider_back {
            return;
        }
        let Some(n) = &self.inner.options.notifier else {
            return;
        };
        let provider = entry.provider.clone();
        {
            let mut st = state();
            // Several accounts of one provider within the flap window are one notice.
            if st
                .back_notice_at
                .get(&provider)
                .is_some_and(|at| entry.at - *at < Chrono::from_std(FLAP).unwrap())
            {
                return;
            }
            st.back_notice_at.insert(provider.clone(), entry.at);
            st.save();
        }
        let label = self.label_of(&entry.subject);
        let body = if waiting == 0 {
            "Nothing was waiting.".to_string()
        } else if resumed == 0 {
            format!(
                "Out for {}. Nothing went on by itself.",
                for_how_long(out_for)
            )
        } else {
            // The owner's words, in the number the notice needs: `1 paused job goes on`,
            // `5 paused jobs go on`.
            let noun = if entry.lane.is_some() {
                "queued run"
            } else {
                "paused job"
            };
            let (noun, verb) = if resumed == 1 {
                (noun.to_string(), "goes on")
            } else {
                (format!("{noun}s"), "go on")
            };
            format!(
                "Out for {}. {resumed} {noun} {verb}.",
                for_how_long(out_for)
            )
        };
        n.send(crate::notify::Push {
            category: "agent",
            title: Some(format!("{label} is back")),
            body,
            route: format!("/providers/{provider}"),
            dedup_key: format!("provider-back:{provider}:{}", iso(entry.out_since())),
            data: json!({
                "provider": provider, "account": entry.account, "lane": entry.lane,
                "outSince": iso(entry.out_since()), "backSince": iso(entry.at),
                "outFor": entry.out_for, "waiting": waiting, "resumed": resumed,
            }),
        });
    }

    /// The message to the chats and agents that hold, started or asked about the provider (3b).
    fn message_back(&self, entry: &LogEntry, subject: &Subject, waiting: usize, resumed: usize) {
        let label = self.label_of(subject);
        let text = format!(
            "{label} is back after {} of being out. {waiting} were waiting for it, {resumed} went on.",
            for_how_long(Duration::from_secs(entry.out_for.unwrap_or(0).max(0) as u64))
        );
        let mut to: Vec<String> = Vec::new();
        {
            let agents = self.lock();
            for a in agents.values().filter(|a| stopped_on(a, subject)) {
                let r = &a.record;
                to.push(r.id.clone());
                if let Some(parent) = r
                    .labels
                    .get(PARENT_LABEL)
                    .filter(|p| agents.contains_key(p.as_str()))
                {
                    to.push(parent.clone());
                }
                if let Some(caller) = r
                    .labels
                    .get(CALLER_LABEL)
                    .and_then(|c| caller_agent(c))
                    .filter(|c| agents.contains_key(c.as_str()))
                {
                    to.push(caller);
                }
            }
        }
        to.extend(self.watchers(&subject.provider()));
        if let Some(lane) = subject.lane() {
            to.extend(self.watchers(lane));
        }
        to.sort();
        to.dedup();
        for id in to {
            if let Err(e) = self.send_from_agent(SERVER_ID, &id, &text, false) {
                tracing::debug!(agent = %id, error = %e, "the back notice could not be queued");
            }
        }
    }

    /// The event the pages read.
    fn publish_back(&self, entry: &LogEntry, out_for: Duration, waiting: usize, resumed: usize) {
        let _ = self.inner.bus.send(BusEvent::ProviderBack {
            provider: entry.provider.clone(),
            account: entry.account.clone(),
            lane: entry.lane.clone(),
            out_since: iso(entry.out_since()),
            back_since: iso(entry.at),
            out_for: seconds(out_for),
            waiting,
            resumed,
        });
    }

    /// `lagent providers watch <provider>`: `agent` wants to be told when it is back.
    pub fn add_provider_watcher(&self, provider: &str, agent: Option<&str>) -> Value {
        self.read_state();
        let watchers = {
            let mut st = state();
            if let Some(a) = agent.filter(|a| !a.is_empty()) {
                let list = st.watchers.entry(provider.to_string()).or_default();
                if !list.iter().any(|w| w == a) {
                    list.push(a.to_string());
                }
            }
            st.save();
            st.watchers.get(provider).cloned().unwrap_or_default()
        };
        let watch = self.provider_watch().get(provider).cloned();
        json!({"provider": provider, "watchers": watchers, "watch": watch})
    }

    /// `lagent providers ask <provider>`: the question, now. A provider that is not out is still
    /// asked, and its answer is what the caller learns.
    pub async fn ask_provider_now(&self, target: &str) -> Value {
        let now = Utc::now();
        let settings = self.settings();
        self.run_pass(now, &settings).await;
        let subjects: Vec<Subject> = {
            let st = state();
            let mut list: Vec<Subject> = st
                .outages
                .values()
                .map(|o| o.subject.clone())
                .filter(|s| {
                    s.ask_name() == target || s.provider() == target || s.account() == Some(target)
                })
                .collect();
            if list.is_empty() {
                list.push(Subject::Provider {
                    provider: target.to_string(),
                });
            }
            list
        };
        let mut answers = Vec::new();
        for subject in subjects {
            let answer = self.ask(&subject, now).await;
            self.settle(&subject, now, answer, &settings).await;
            answers.push(
                json!({"subject": subject.key(), "kind": subject.kind(), "answer": answer.word()}),
            );
        }
        json!({"target": target, "asked": answers.len(), "answers": answers})
    }

    /// `lagent providers log`: the last [`LOG_SHOW`] outs, backs and sign-ins, newest first.
    pub fn watch_log(&self) -> Vec<Value> {
        self.read_state();
        state()
            .log
            .iter()
            .rev()
            .take(LOG_SHOW)
            .map(line_json)
            .collect()
    }

    /// `lagent providers watch` with no agent, and `GET /providers/watch`: everything the watch holds.
    pub fn watch_snapshot(&self) -> Value {
        self.read_state();
        let (outages, watchers, back_since) = {
            let st = state();
            (
                st.outages.values().map(outage_json).collect::<Vec<_>>(),
                st.watchers.clone(),
                st.back_since
                    .iter()
                    .map(|(p, at)| json!({p: iso(*at)}))
                    .collect::<Vec<_>>(),
            )
        };
        json!({
            "outages": outages,
            "watchers": watchers,
            "backSince": back_since,
            "settings": self.settings().json(),
            "log": self.watch_log(),
        })
    }

    /// What the pages show per provider: `out since`, `expected back`, `last asked`, `back since`.
    pub fn provider_watch(&self) -> BTreeMap<String, Value> {
        self.read_state();
        let (grouped, back_since) = {
            let st = state();
            let mut grouped: BTreeMap<String, Vec<Outage>> = BTreeMap::new();
            for o in st.outages.values() {
                grouped
                    .entry(o.subject.provider())
                    .or_default()
                    .push(o.clone());
            }
            (grouped, st.back_since.clone())
        };
        let mut map: BTreeMap<String, Value> = BTreeMap::new();
        for (provider, list) in grouped {
            let since = list.iter().map(|o| o.since).min();
            let until = list.iter().filter_map(|o| o.expected_back).min();
            let asked = list.iter().filter_map(|o| o.last_asked).max();
            let waiting: usize = list.iter().map(|o| o.waiting).sum();
            let back = back_since.get(&provider).copied();
            map.insert(
                provider,
                json!({
                    "outSince": since.map(iso),
                    "expectedBack": until.map(iso),
                    "lastAsked": asked.map(iso),
                    "backSince": back.map(iso),
                    "heldAccounts": list.iter().filter_map(|o| o.subject.account()).collect::<Vec<_>>(),
                    "coolingLanes": list.iter().filter_map(|o| o.subject.lane()).collect::<Vec<_>>(),
                    "asking": list.iter().any(|o| o.asking),
                    "deadLogin": list.iter().any(|o| o.dead_login),
                    "waiting": waiting,
                }),
            );
        }
        for (provider, at) in back_since {
            let free = json!({"outSince": null, "expectedBack": null, "lastAsked": null,
                "backSince": iso(at), "heldAccounts": [], "coolingLanes": [], "asking": false,
                "deadLogin": false, "waiting": 0});
            map.entry(provider).or_insert(free);
        }
        map
    }

    /// What the pages show per lane.
    pub fn lane_watch(&self) -> BTreeMap<String, Value> {
        self.read_state();
        let st = state();
        let mut map = BTreeMap::new();
        for o in st.outages.values() {
            let Subject::Lane { lane, .. } = &o.subject else {
                continue;
            };
            map.insert(
                lane.clone(),
                json!({
                    "outSince": iso(o.since),
                    "expectedBack": o.expected_back.map(iso),
                    "lastAsked": o.last_asked.map(iso),
                    "backSince": st.back_since.get(lane).copied().map(iso),
                    "asking": o.asking,
                    "deadLogin": o.dead_login,
                    "waiting": o.waiting,
                }),
            );
        }
        map
    }

    /// The agents that asked to be told about a provider or a lane.
    pub fn watchers(&self, provider: &str) -> Vec<String> {
        self.read_state();
        state().watchers.get(provider).cloned().unwrap_or_default()
    }

    /// The label a notice and the pages use: a lane by its own name, a provider by its label.
    fn label_of(&self, subject: &Subject) -> String {
        match subject.lane() {
            Some(lane) => named(lane),
            None => self.watch_name(&subject.provider()),
        }
    }

    /// The provider's label with its first letter up, for a notice.
    fn watch_name(&self, provider: &str) -> String {
        let label = self
            .inner
            .providers
            .get(provider)
            .map(|p| p.info().label)
            .unwrap_or_else(|| provider.to_string());
        named(&label)
    }

    /// What waits on a subject: the runs that stopped on it and the agents queued for it. For a
    /// lane, `lane` itself adds the runs it holds behind the lane.
    fn waiting_on(&self, subject: &Subject) -> usize {
        let queue = self.queued_ids();
        let agents = self.lock();
        agents
            .values()
            .filter(|a| stopped_on(a, subject) || queues_for(a, subject, &queue))
            .count()
    }

    /// The runs that stopped on a subject, in the order point 4 continues them: the owner's runs
    /// first, then oldest first.
    fn resumable(&self, subject: &Subject) -> Vec<StoppedRun> {
        let agents = self.lock();
        let mut out: Vec<StoppedRun> = Vec::new();
        for a in agents.values().filter(|a| stopped_on(a, subject)) {
            let made = read_time(&a.record.created_at).unwrap_or_else(Utc::now);
            let replaced = agents.values().any(|other| {
                other.record.id != a.record.id
                    && other.record.cwd == a.record.cwd
                    && read_time(&other.record.created_at).is_some_and(|at| at > made)
                    && other.record.archived_at.is_none()
                    && matches!(
                        other.k.status,
                        AgentStatus::Initializing | AgentStatus::Running | AgentStatus::Idle
                    )
            });
            out.push(StoppedRun {
                skipped: left_alone(a, replaced),
                id: a.record.id.clone(),
                owner: owner_run(a),
                created: made,
                caller: a.record.labels.get(CALLER_LABEL).cloned(),
            });
        }
        out.sort_by(|a, b| (!a.owner).cmp(&!b.owner).then(a.created.cmp(&b.created)));
        out
    }

    /// Continue one run in its own session, with the timeline line that says why.
    async fn continue_run(&self, id: &str, label: &str) -> Result<(), super::ManagerError> {
        self.note(
            id,
            Info,
            format!("{label} is back; the run goes on here, where it stopped on it."),
        );
        let prompt = format!(
            "{label} is back after being out. Carry on with the task you were given, from where you \
             stopped. Nothing about your rules, your directory or your task has changed."
        );
        self.send(id, &prompt, ActiveTurnBehavior::Interrupt)
            .await?;
        Ok(())
    }

    /// Whether the create caps would take one more live run of `caller`. A continuation is not a
    /// create, but it spawns a provider process, so it is held to the same live caps.
    fn caps_room(&self, caller: &str) -> bool {
        let cfg = self.inner.options.caps;
        let agents = self.lock();
        let mut host = 0usize;
        let mut mine = 0usize;
        for a in agents.values().filter(|a| super::breaker::is_capped(a)) {
            host += 1;
            if a.record.labels.get(CALLER_LABEL).map(String::as_str) == Some(caller) {
                mine += 1;
            }
        }
        (cfg.host == 0 || host < cfg.host) && (cfg.per_caller == 0 || mine < cfg.per_caller)
    }

    /// `lane resume-held --lane <name>`, the command another run builds: its answer is a JSON list
    /// of ids. `None` when the installed `lane` has no such command.
    async fn lane_resume_held(&self, lane: &str) -> Option<Vec<String>> {
        let bin = self.inner.options.work.lane.clone()?;
        let run = self
            .run_lane(&bin, &["resume-held", "--lane", lane])
            .await
            .ok()?;
        if !run.ok {
            return None;
        }
        serde_json::from_str::<Value>(&run.text)
            .ok()
            .and_then(|v| v.as_array().cloned())
            .map(|rows| {
                rows.iter()
                    .filter_map(|r| r.as_str().map(str::to_string))
                    .collect()
            })
    }

    /// The runs a back notice could not all set going go on at the same pace, on the passes that
    /// follow (point 4). A subject with nothing left that stopped on it drops off the list.
    async fn drain_waiting(&self, now: DateTime<Utc>, settings: &WatchSettings) {
        let todo: Vec<Subject> = state().pending_resume.clone();
        for subject in todo {
            if self.resumable(&subject).is_empty() {
                let mut st = state();
                st.drop_waiting(&subject);
                st.save();
                continue;
            }
            self.resume_waiting(&subject, now, settings).await;
        }
    }

    /// What waited for the provider goes on (point 4): `lane resume-held --lane <name>` for a lane
    /// whose command exists, and the runs that stopped on it, at most [`RESUME_PER_MINUTE`] a
    /// minute and never above the create caps. Returns how many went on and how many the pace still
    /// owes; what it owes is remembered and drained on the passes that follow.
    /// `from` limits it to the runs that stopped on the provider before that moment, which is how a
    /// test of the pace names the runs it expects to see go on.
    pub async fn resume_waiting(
        &self,
        subject: &Subject,
        now: DateTime<Utc>,
        settings: &WatchSettings,
    ) -> (usize, usize) {
        self.resume_waiting_from(subject, now, settings, None).await
    }

    async fn resume_waiting_from(
        &self,
        subject: &Subject,
        now: DateTime<Utc>,
        settings: &WatchSettings,
        only_before: Option<DateTime<Utc>>,
    ) -> (usize, usize) {
        if !settings.resume_on_provider_back {
            return (0, 0);
        }
        let mut resumed = 0usize;
        if let Some(lane) = subject.lane() {
            if let Some(ids) = self.lane_resume_held(lane).await {
                resumed += ids.len();
                tracing::info!(lane, count = ids.len(), "the lane took its held runs on");
            }
        }
        let label = self.label_of(subject);
        let mut owed = 0usize;
        let mut stopped = false;
        for run in self.resumable(subject) {
            if only_before.is_some_and(|cut| run.created > cut) {
                continue;
            }
            if stopped {
                owed += usize::from(run.skipped.is_none());
                continue;
            }
            if let Some(why) = run.skipped {
                tracing::debug!(agent = %run.id, why, "left alone: not the watch's to continue");
                continue;
            }
            if !state().resume_room(now)
                || !self.caps_room(run.caller.as_deref().unwrap_or("local"))
            {
                tracing::info!(agent = %run.id, "not continued yet: the pace or the create caps are full");
                stopped = true;
                owed += 1;
                continue;
            }
            match self.continue_run(&run.id, &label).await {
                Ok(()) => {
                    resumed += 1;
                    let mut st = state();
                    st.mark_resumed(now);
                    st.save();
                }
                Err(e) => {
                    tracing::warn!(agent = %run.id, error = %e, "the run did not go on");
                    self.note(
                        &run.id,
                        Warning,
                        format!("{label} is back, but this run did not go on: {e}"),
                    );
                }
            }
        }
        {
            let mut st = state();
            if owed > 0 {
                st.keep_waiting(subject);
            } else {
                st.drop_waiting(subject);
            }
            st.save();
        }
        (resumed, owed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn a_notice_states_a_length_the_way_the_owner_reads_it() {
        assert_eq!(for_how_long(Duration::from_secs(9)), "9 s");
        assert_eq!(for_how_long(Duration::from_secs(42 * 60)), "42 min");
        assert_eq!(
            for_how_long(Duration::from_secs(6 * 3600 + 48 * 60)),
            "6 h 48 min"
        );
        assert_eq!(named("qoder"), "Qoder");
        assert_eq!(named(""), "");
    }

    /// Point 1: the known reset time plus a minute, and every ten minutes besides that — the pace
    /// running from the last question, or from the outage's start when none was asked.
    #[test]
    fn a_question_comes_at_the_reset_plus_a_minute_and_every_ten_minutes() {
        let now = at("2026-11-03T09:00:00Z");
        let started = now - Chrono::minutes(4);
        assert_eq!(
            Outage::due(now, None, None, now),
            now + Chrono::minutes(10),
            "no reset said: the pace alone"
        );
        assert_eq!(
            Outage::due(now, None, None, started),
            now + Chrono::minutes(6),
            "a provider looked at again before its pace is up keeps the wait it was owed"
        );
        assert_eq!(
            Outage::due(now, Some(now + Chrono::minutes(3)), None, started),
            now + Chrono::minutes(4),
            "a reset in three minutes is asked about at four"
        );
        assert_eq!(
            Outage::due(now, Some(now + Chrono::hours(4)), None, started),
            now + Chrono::minutes(6),
            "a reset further off than the pace is not waited for"
        );
        assert_eq!(
            Outage::due(
                now,
                Some(now + Chrono::minutes(3)),
                Some(now - Chrono::minutes(2)),
                started
            ),
            now + Chrono::minutes(4),
            "the reset plus a minute comes before ten minutes from the last question"
        );
        assert_eq!(
            Outage::due(
                now,
                None,
                Some(now - Chrono::minutes(2)),
                now - Chrono::minutes(30)
            ),
            now + Chrono::minutes(8),
            "ten minutes from the question that was asked, not from the outage"
        );
        assert_eq!(
            Outage::due(now, Some(now - Chrono::minutes(5)), None, started),
            now,
            "a reset time that has passed is asked about now, not in the past"
        );
    }

    #[test]
    fn the_settings_default_and_ignore_what_is_not_theirs() {
        let d = WatchSettings::default();
        assert_eq!(
            d.free_only,
            vec!["qoder".to_string(), "antigravity".into(), "zen-free".into()]
        );
        assert!(d.notify_provider_back && d.notify_provider_out && d.resume_on_provider_back);
        assert!(d.may_ask("qoder") && d.may_ask("zen-free") && !d.may_ask("claude"));
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            WatchSettings::load_from(&dir.path().join("nowhere.toml")),
            d,
            "no file is the defaults"
        );
        let file = dir.path().join("config.toml");
        std::fs::write(
            &file,
            "full_access_providers = [\"antigravity\"]\nfree_only = [\"qoder\", \"claude\"]\nnotify_provider_out = false\n",
        )
        .unwrap();
        let s = WatchSettings::load_from(&file);
        assert_eq!(s.free_only, vec!["qoder".to_string(), "claude".into()]);
        assert!(!s.notify_provider_out);
        assert!(
            s.notify_provider_back,
            "a key that is not there keeps its default"
        );
        assert!(s.resume_on_provider_back);
        // An empty list would switch the watch off, which is never what it means.
        std::fs::write(&file, "free_only = []\n").unwrap();
        assert_eq!(WatchSettings::load_from(&file).free_only, d.free_only);
        // And a file that does not read leaves the watch running on the defaults.
        std::fs::write(&file, "this = = 3\n").unwrap();
        assert_eq!(WatchSettings::load_from(&file), d);
    }

    #[test]
    fn the_keys_of_a_subject_separate_a_provider_from_its_accounts_and_a_lane() {
        let p = Subject::Provider {
            provider: "qoder".into(),
        };
        let a = Subject::Account {
            account: "work".into(),
        };
        let l = Subject::Lane {
            lane: "zen-free".into(),
            provider: Some("zen".into()),
        };
        let loose = Subject::Lane {
            lane: "mistral-deep".into(),
            provider: None,
        };
        assert_eq!(p.key(), "provider:qoder");
        assert_eq!(a.key(), "account:work");
        assert_eq!(l.key(), "lane:zen-free");
        assert_eq!(p.provider(), "qoder");
        assert_eq!(a.provider(), crate::providers::antigravity::ID);
        assert_eq!(l.provider(), "zen", "a lane belongs to its provider");
        assert_eq!(
            loose.provider(),
            "mistral-deep",
            "and otherwise stands for itself"
        );
        assert_eq!(l.ask_name(), "zen-free", "the settings list lanes by name");
        assert_eq!(a.ask_name(), crate::providers::antigravity::ID);
        assert_eq!(l.lane(), Some("zen-free"));
        assert_eq!(p.lane(), None);
        assert_eq!(a.account(), Some("work"));
        assert_eq!(p.kind(), "provider");
        let back: Subject = serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap();
        assert_eq!(back, l);
    }

    #[test]
    fn only_a_name_that_can_only_ever_name_its_own_file_is_used() {
        for bad in ["", "..", "../x", "a/b", "a b", "a\\b", ".hidden", "a.json"] {
            assert!(!lane_names_file(bad), "{bad} must not name a file");
        }
        assert!(lane_names_file("zen-free"));
        assert!(lane_names_file("qoder_il"));
    }

    /// Point 4's order and pace: the owner's runs before others, then oldest first, two a minute.
    #[test]
    fn the_owner_s_run_goes_first_then_the_oldest() {
        let now = at("2026-11-03T09:00:00Z");
        let run = |id: &str, owner: bool, at: DateTime<Utc>, skipped| StoppedRun {
            id: id.to_string(),
            owner,
            created: at,
            skipped,
            caller: None,
        };
        let mut runs = [
            run("late-other", false, now, None),
            run("old-other", false, now - Chrono::hours(3), None),
            run("old-owner", true, now - Chrono::hours(1), None),
            run("new-owner", true, now, Some("archived")),
        ];
        runs.sort_by(|a, b| (!a.owner).cmp(&!b.owner).then(a.created.cmp(&b.created)));
        assert_eq!(
            runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["old-owner", "new-owner", "old-other", "late-other"]
        );
        let mut st = State::default();
        assert!(st.resume_room(now));
        st.mark_resumed(now - Chrono::seconds(50));
        st.mark_resumed(now - Chrono::seconds(45));
        assert!(!st.resume_room(now), "two in a minute is the limit");
        assert!(
            st.resume_room(now + Chrono::seconds(11)),
            "the oldest of them is a minute old"
        );
    }

    #[test]
    fn words_that_mean_a_quota_and_words_that_do_not() {
        assert!(quota_words(
            "You've hit your weekly limit · resets Nov 4, 12pm (UTC)"
        ));
        assert!(quota_words("HTTP 429 Too Many Requests"));
        assert!(quota_words("lane probe: gemini-weekly still exhausted"));
        assert!(!quota_words("ok"));
        assert!(!quota_words("unknown command: probe"));
        assert!(lane_state_is_quota("all_exhausted") && lane_state_is_quota("dirty_after_quota"));
        assert!(!lane_state_is_quota("ended_dirty"));
        assert!(
            dead_login_words("qoder login expired") && dead_login_words("Needs authentication")
        );
        assert!(!dead_login_words("weekly quota"));
        assert_eq!(caller_agent("agent:ag-1"), Some("ag-1".to_string()));
        assert_eq!(caller_agent("agent:"), None);
        assert_eq!(caller_agent("local"), None);
    }

    /// The watch's own file, and what a restart brings back.
    #[test]
    fn the_watch_file_keeps_an_outage_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let breaker = dir.path().join("provider-breaker.json");
        let file = watch_file(Some(&breaker)).unwrap();
        assert_eq!(file.file_name().unwrap(), WATCH_FILE);
        assert_eq!(file.parent().unwrap(), dir.path(), "beside the breaker");
        assert_eq!(watch_file(None), None, "memory only, like the breaker");
        let o = Outage {
            subject: Subject::Lane {
                lane: "zen-free".into(),
                provider: Some("zen".into()),
            },
            id: "cool:2026-11-03T10:00:00.000Z".into(),
            since: at("2026-11-03T08:00:00Z"),
            expected_back: Some(at("2026-11-03T10:00:00Z")),
            last_asked: Some(at("2026-11-03T09:00:00Z")),
            next_ask_at: at("2026-11-03T09:10:00Z"),
            dead_login: false,
            asking: true,
            good_at: None,
            needs_two: true,
            said_sign_in: true,
            told_out: true,
            waiting: 3,
        };
        let line = LogEntry {
            at: at("2026-11-03T10:01:00Z"),
            kind: "back".into(),
            subject: o.subject.clone(),
            provider: "zen".into(),
            account: None,
            lane: Some("zen-free".into()),
            until: None,
            out_for: Some(7260),
            waiting: 3,
            resumed: Some(2),
        };
        assert_eq!(line.out_since(), at("2026-11-03T08:00:00Z"));
        let mut st = State::default();
        st.load(Some(file.clone()));
        st.outages.insert(o.subject.key(), o.clone());
        st.push_log(line.clone());
        st.watchers.insert("qoder".into(), vec!["ag-parent".into()]);
        st.back_since
            .insert("qoder".into(), at("2026-11-03T07:00:00Z"));
        st.save();
        assert!(file.exists(), "it is written where the breaker lives");
        let mut again = State::default();
        again.load(Some(file.clone()));
        let got = again
            .outages
            .get(&o.subject.key())
            .expect("the outage is back");
        assert_eq!(got.id, o.id);
        assert_eq!(got.expected_back, o.expected_back);
        assert_eq!(got.waiting, 3);
        assert!(got.needs_two && got.said_sign_in && got.told_out);
        assert!(
            !got.asking,
            "a question that was in flight died with the daemon"
        );
        assert_eq!(again.log.back().expect("one line"), &line);
        assert_eq!(
            again.watchers.get("qoder").map(Vec::as_slice),
            Some(&["ag-parent".to_string()][..])
        );
        assert_eq!(
            again.back_since.get("qoder"),
            Some(&at("2026-11-03T07:00:00Z"))
        );
        assert!(
            again.resume_room(Utc::now()),
            "the pace of a dead daemon is not kept"
        );
        // An unreadable file is an empty watch, and so is a state directory that is not there yet;
        // writing makes it.
        std::fs::write(&file, "not json").unwrap();
        let mut broken = State::default();
        broken.load(Some(file));
        assert!(broken.outages.is_empty() && broken.log.is_empty());
        let elsewhere = dir.path().join("deep").join(WATCH_FILE);
        let mut fresh = State::default();
        fresh.load(Some(elsewhere.clone()));
        assert!(!elsewhere.exists(), "reading does not write");
        fresh.save();
        assert!(
            elsewhere.exists(),
            "the watch makes its own state directory"
        );
    }
}
