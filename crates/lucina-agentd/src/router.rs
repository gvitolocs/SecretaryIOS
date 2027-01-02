//! Which agent gets the work (VS-C150): the free ones first, always by what is left right now.
//!
//! Owner, 2027-01-02: his own Antigravity account stood at 100 % while the work went to Claude, because
//! nothing looked at free quota before an agent was picked. This module is the one decision behind
//! `provider: auto`, behind the hand-off of a run that hit its limit ([`crate::manager`]'s `handoff`)
//! and behind `lagent route`. It is pure: the manager gathers [`Facts`], this orders them.
//!
//! The order, for a piece of work of some [`Kind`]:
//!
//! 1. **The tier the kind asks for.** Building and planning: free agents, then free ones for public code
//!    only, then the subscription. Easy work and reading: the small subscription model first (owner: "if
//!    the task is easy or just reading things just use haiku anyway"), then the free ones. The local
//!    model takes only work nobody waits for, and the repositories that may not leave the house.
//! 2. **What would be lost soonest.** Inside a tier the score is the share that is left divided by the
//!    hours until it renews, so quota that is about to expire unused is spent before quota that lasts
//!    the week. Only the longest window counts for the score; every window counts for whether an agent
//!    may be used at all.
//! 3. **Who has less to do**, then the configured order.
//!
//! What is not known is not guessed at the extremes: an agent without a reading scores like a fresh,
//! untouched week, so it neither wins every time nor starves. A reading whose renewal lies further off
//! than any real window is not believed. Nothing here asks a provider anything: readings come from the
//! polls and from what ordinary runs report.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A window cannot renew later than this; a reading that says so is not believed.
const LONGEST_WINDOW: i64 = 8 * 24;
/// The score of an agent nobody has a reading of: one fresh week.
const FRESH_WEEK: f64 = 1.0 / (7.0 * 24.0);
/// Nearer than this the renewal counts as this far, so a score stays finite.
const NEAREST_RENEWAL_HOURS: f64 = 0.25;

/// What sort of work it is. It decides which tier comes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Reading, searching, summaries, small mechanical edits.
    Easy,
    /// Code from a brief, tests, fixes.
    #[default]
    Build,
    /// Planning a large piece, judging a design.
    Plan,
    /// Work nobody waits for.
    Background,
}

impl Kind {
    pub const NAMES: &'static str = "easy, build, plan, background";

    /// The kind a caller names; nothing means [`Kind::Build`].
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "" | "build" | "code" | "deep" => Kind::Build,
            "easy" | "read" | "reading" | "routine" => Kind::Easy,
            "plan" | "review" => Kind::Plan,
            "background" | "idle" => Kind::Background,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Easy => "easy",
            Kind::Build => "build",
            Kind::Plan => "plan",
            Kind::Background => "background",
        }
    }

    /// The place of a tier for this kind, smallest first; `None`: not for this kind.
    fn place(self, tier: Tier) -> Option<u8> {
        match (self, tier) {
            (Kind::Easy, Tier::Subscription) => Some(0),
            (Kind::Easy, Tier::Free) => Some(1),
            (Kind::Easy, Tier::FreePublic) => Some(2),
            (_, Tier::Free) => Some(0),
            (_, Tier::FreePublic) => Some(1),
            (Kind::Background, Tier::Local) => Some(2),
            (Kind::Background, Tier::Subscription) => None,
            (_, Tier::Subscription) => Some(2),
            (_, Tier::Local) => None,
        }
    }
}

/// What an agent costs, and what it may see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Costs nothing.
    Free,
    /// Costs nothing and may keep what it is sent: public repositories only.
    FreePublic,
    /// Paid for by the month; draws on the owner's own limit.
    Subscription,
    /// The model on this host: one at a time, slow, and nothing leaves the house.
    Local,
}

/// One agent the router may pick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub thinking: Option<String>,
    /// The mode of a run that names none (else the provider's own default).
    #[serde(default)]
    pub mode: Option<String>,
    pub tier: Tier,
    /// The hour (UTC) its free use comes back every day, for one that does not say what is left.
    #[serde(default)]
    pub renews_daily_at: Option<u32>,
    /// The lane of `chains.toml` that draws on the same quota: out there is out here.
    #[serde(default)]
    pub lane: Option<String>,
}

fn entry(name: &str, provider: &str, model: Option<&str>, tier: Tier) -> Entry {
    Entry {
        name: name.into(),
        provider: provider.into(),
        model: model.map(str::to_string),
        thinking: None,
        mode: None,
        tier,
        renews_daily_at: None,
        lane: None,
    }
}

/// `[routing]` of `~/.config/lucina-agentd/config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The agents, in the order that settles a tie.
    pub agents: Vec<Entry>,
    /// Providers the owner has paused: nothing of them runs, named or not, until he takes them out.
    pub paused: Vec<String>,
    /// An agent with less than this share left in any window is out.
    pub reserve: f64,
    /// The share of the owner's own Antigravity account that stays his.
    pub owner_account_reserve: f64,
    /// The share of the subscription's windows that stays the owner's.
    pub subscription_reserve: f64,
    /// Repositories whose code is public: [`Tier::FreePublic`] agents may see them.
    pub public_repos: Vec<String>,
    /// Repositories that no cloud agent may see (a name, or the start of one).
    pub local_only_repos: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            agents: vec![
                Entry {
                    renews_daily_at: Some(16),
                    lane: Some("qoder".into()),
                    ..entry("qoder", "qoder", Some("auto-free"), Tier::Free)
                },
                Entry {
                    thinking: Some("high".into()),
                    ..entry(
                        "antigravity",
                        crate::providers::antigravity::ID,
                        Some("gemini-helium"),
                        Tier::Free,
                    )
                },
                Entry {
                    lane: Some("zen-free".into()),
                    ..entry(
                        "zen",
                        "opencode",
                        Some("opencode/deepseek-v4.1-flash-free"),
                        Tier::FreePublic,
                    )
                },
                Entry {
                    thinking: Some("medium".into()),
                    mode: Some("auto".into()),
                    ..entry(
                        "haiku",
                        "claude",
                        Some("claude-haiku-5-5"),
                        Tier::Subscription,
                    )
                },
                entry("local", "lucinacode", None, Tier::Local),
            ],
            paused: Vec::new(),
            reserve: 0.03,
            owner_account_reserve: 0.2,
            subscription_reserve: 0.15,
            public_repos: vec!["SecretaryIOS".into(), "Vesta".into()],
            local_only_repos: vec!["LucinaNet".into(), "Lucinet".into()],
        }
    }
}

impl Settings {
    /// `[routing]` of the service's file; a file that is not there or does not read means the defaults.
    pub fn load() -> Self {
        #[derive(Default, Deserialize)]
        struct File {
            #[serde(default)]
            routing: Settings,
        }
        let Some(path) = crate::config::service_config_path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        match toml::from_str::<File>(&text) {
            Ok(f) if !f.routing.agents.is_empty() => f.routing,
            Ok(f) => Settings {
                agents: Self::default().agents,
                ..f.routing
            },
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "unreadable [routing]; using the defaults");
                Self::default()
            }
        }
    }

    pub fn is_paused(&self, provider: &str) -> bool {
        self.paused.iter().any(|p| p == provider)
    }

    pub fn is_public(&self, repo: Option<&str>) -> bool {
        repo.is_some_and(|r| self.public_repos.iter().any(|p| p == r))
    }

    pub fn is_local_only(&self, repo: Option<&str>) -> bool {
        repo.is_some_and(|r| {
            self.local_only_repos
                .iter()
                .any(|p| !p.is_empty() && r.starts_with(p.as_str()))
        })
    }

    /// The same for a directory: also a clone or a worktree somewhere else, by the names in its path.
    pub fn is_local_only_dir(&self, repo: Option<&str>, cwd: &str) -> bool {
        self.is_local_only(repo) || cwd.split('/').any(|part| self.is_local_only(Some(part)))
    }
}

/// One limit of an agent: what is left of it, and when it renews.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub name: String,
    /// 0 to 1.
    pub left: f64,
    pub renews_at: Option<DateTime<Utc>>,
    /// How long the whole window is, in hours.
    pub hours: i64,
}

impl Window {
    /// The window is over: what was used of it is back.
    fn renewed(&self, now: DateTime<Utc>) -> bool {
        self.renews_at.is_some_and(|t| t <= now)
    }
}

/// Why an agent cannot be picked now, and until when.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Out {
    pub why: String,
    pub until: Option<DateTime<Utc>>,
}

/// One account of an agent (an agent without accounts has one, unnamed).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Account {
    pub label: Option<String>,
    pub out: Option<Out>,
    /// The owner's own: taken when none of the others is open, as the account pool takes it.
    pub own: bool,
    /// The share of it that is not for agents.
    pub reserve: f64,
    pub windows: Vec<Window>,
}

/// What the manager knows about one agent of the list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    /// The whole agent is out, whatever its accounts say.
    pub out: Option<Out>,
    pub accounts: Vec<Account>,
    pub running: usize,
}

/// One agent in its place, with the reason in words.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
    pub entry: Entry,
    pub model: Option<String>,
    /// `None`: it can take the work now.
    pub out: Option<Out>,
    pub score: f64,
    /// The account that would be used, and what is left of it.
    pub account: Option<String>,
    pub left: Option<f64>,
    pub renews_at: Option<DateTime<Utc>>,
    pub running: usize,
    place: u8,
}

impl Ranked {
    pub fn open(&self) -> bool {
        self.out.is_none()
    }

    /// Its tier stands before the one of `other` for this kind of work.
    pub fn before(&self, other: &Ranked) -> bool {
        self.place < other.place || (self.place == other.place && self.score > other.score)
    }

    /// The agent costs nothing.
    pub fn free(&self) -> bool {
        matches!(self.entry.tier, Tier::Free | Tier::FreePublic)
    }

    /// One plain line: why it stands where it stands.
    pub fn why(&self) -> String {
        if let Some(o) = &self.out {
            return match o.until {
                Some(t) => format!("{}, until {}", o.why, short(t)),
                None => o.why.clone(),
            };
        }
        let cost = match self.entry.tier {
            Tier::Free => "free",
            Tier::FreePublic => "free, public code only",
            Tier::Subscription => "the owner's subscription",
            Tier::Local => "on this host",
        };
        let mut s = cost.to_string();
        if let Some(l) = self.left {
            s.push_str(&format!(", {:.0} % left", (l * 100.0).floor()));
        }
        if let Some(a) = &self.account {
            s.push_str(&format!(" on {a}"));
        }
        if let Some(t) = self.renews_at {
            s.push_str(&format!(", renews {}", short(t)));
        }
        s
    }

    pub fn json(&self) -> Value {
        json!({
            "name": self.entry.name,
            "provider": self.entry.provider,
            "model": self.model,
            "thinking": self.entry.thinking,
            "tier": self.entry.tier,
            "free": self.free(),
            "open": self.open(),
            "account": self.account,
            "left": self.left,
            "renewsAt": self.renews_at,
            "outUntil": self.out.as_ref().and_then(|o| o.until),
            "running": self.running,
            "why": self.why(),
        })
    }
}

fn short(t: DateTime<Utc>) -> String {
    t.format("%d %b %H:%M UTC").to_string()
}

/// The next time of day `hour` comes round.
fn next_daily(hour: u32, now: DateTime<Utc>) -> DateTime<Utc> {
    let today = now
        .with_hour(hour.min(23))
        .and_then(|t| t.with_minute(0))
        .and_then(|t| t.with_second(0))
        .and_then(|t| t.with_nanosecond(0))
        .unwrap_or(now);
    if today > now {
        today
    } else {
        today + Duration::days(1)
    }
}

/// When the daily free use of `provider` comes back, for one whose settings name an hour.
pub fn daily_renewal(provider: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    Settings::load()
        .agents
        .iter()
        .find(|e| e.provider == provider)
        .and_then(|e| e.renews_daily_at)
        .map(|h| next_daily(h, now))
}

struct Judged {
    out: Option<Out>,
    score: f64,
    left: Option<f64>,
    renews_at: Option<DateTime<Utc>>,
}

/// Whether an account can be used, and how soon what it has is lost.
fn judge(e: &Entry, a: &Account, reserve: f64, now: DateTime<Utc>) -> Judged {
    let believed: Vec<&Window> = a
        .windows
        .iter()
        .filter(|w| !w.renewed(now))
        .filter(|w| {
            w.renews_at
                .is_none_or(|t| t - now <= Duration::hours(LONGEST_WINDOW))
        })
        .collect();
    let out = a.out.clone().or_else(|| {
        let empty: Vec<&&Window> = believed
            .iter()
            .filter(|w| !w.left.is_finite() || w.left <= reserve)
            .collect();
        // Out until the last of the windows that hold it back has renewed.
        (!empty.is_empty()).then(|| Out {
            why: if reserve > 0.1 && empty.iter().any(|w| w.left > 0.03) {
                format!("the last {:.0} % stay the owner's", reserve * 100.0)
            } else {
                "out of quota".into()
            },
            until: empty.iter().filter_map(|w| w.renews_at).max(),
        })
    });
    let longest = believed.iter().max_by_key(|w| w.hours);
    let (left, renews_at, score) = match longest {
        Some(w) => {
            let left = w.left.clamp(0.0, 1.0);
            match w.renews_at {
                Some(t) => (Some(left), Some(t), per_hour(left, t, now)),
                None => (Some(left), None, left * FRESH_WEEK),
            }
        }
        // No number, but it is known when the day's free use is over.
        None => match e.renews_daily_at {
            Some(h) => {
                let t = next_daily(h, now);
                (None, Some(t), per_hour(1.0, t, now))
            }
            None => (None, None, FRESH_WEEK),
        },
    };
    Judged {
        out,
        score,
        left,
        renews_at,
    }
}

fn per_hour(left: f64, renews: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
    let hours = (renews - now).num_seconds() as f64 / 3600.0;
    left / hours.max(NEAREST_RENEWAL_HOURS)
}

/// The agents for `kind` in `repo`, best first. Those that are out stand behind every one that is not,
/// with the reason; those the kind or the repository rules out are not in the list.
pub fn rank(
    settings: &Settings,
    kind: Kind,
    repo: Option<&str>,
    facts: &BTreeMap<String, Facts>,
    now: DateTime<Utc>,
) -> Vec<Ranked> {
    let local_only = settings.is_local_only(repo);
    let public = settings.is_public(repo);
    let mut list: Vec<Ranked> = settings
        .agents
        .iter()
        .filter_map(|e| {
            let place = if local_only {
                (e.tier == Tier::Local).then_some(0)?
            } else {
                if e.tier == Tier::FreePublic && !public {
                    return None;
                }
                kind.place(e.tier)?
            };
            let none = Facts::default();
            let f = facts.get(&e.name).unwrap_or(&none);
            let reserve = match e.tier {
                Tier::Subscription => settings.subscription_reserve,
                _ => settings.reserve,
            };
            let unnamed = [Account::default()];
            let accounts = if f.accounts.is_empty() {
                &unnamed[..]
            } else {
                &f.accounts[..]
            };
            // The account that loses the most first; when all are out, the one that is back first.
            let (account, j) = accounts
                .iter()
                .map(|a| (a, judge(e, a, reserve.max(a.reserve), now)))
                .min_by(|(x, a), (y, b)| {
                    let (a, b) = ((a, x.own), (b, y.own));
                    (a.0.out.is_some())
                        .cmp(&b.0.out.is_some())
                        .then(a.1.cmp(&b.1))
                        .then_with(|| match (&a.0.out, &b.0.out) {
                            (Some(x), Some(y)) => match (x.until, y.until) {
                                (Some(p), Some(q)) => p.cmp(&q),
                                (p, q) => q.is_some().cmp(&p.is_some()),
                            },
                            _ => b.0.score.total_cmp(&a.0.score),
                        })
                })?;
            Some(Ranked {
                entry: e.clone(),
                model: e.model.clone(),
                out: f.out.clone().or(j.out),
                score: j.score,
                account: account.label.clone(),
                left: j.left,
                renews_at: j.renews_at,
                running: f.running,
                place,
            })
        })
        .collect();
    // Stable: a full tie keeps the configured order.
    list.sort_by(|a, b| {
        (a.out.is_some())
            .cmp(&b.out.is_some())
            .then(a.place.cmp(&b.place))
            .then_with(|| b.score.total_cmp(&a.score))
            .then(a.running.cmp(&b.running))
    });
    list
}

/// What is said when nobody can take the work: each with its reason, and who is back first.
pub fn nobody(list: &[Ranked]) -> String {
    if list.is_empty() {
        return "no agent may take this work here".into();
    }
    let each: Vec<String> = list
        .iter()
        .map(|r| format!("{}: {}", r.entry.name, r.why()))
        .collect();
    let first = list
        .iter()
        .filter_map(|r| r.out.as_ref().and_then(|o| o.until).map(|t| (t, r)))
        .min_by_key(|(t, _)| *t)
        .map(|(t, r)| format!(" First back: {} at {}.", r.entry.name, short(t)))
        .unwrap_or_default();
    format!("every agent is out ({}).{first}", each.join("; "))
}

/// Why `lagent run` does not start a run on the subscription by name: a free agent is open and the work
/// is not easy. `list` is the `agents` of `GET /routing`.
pub fn free_first(list: &[Value], provider: &str, kind: Kind) -> Option<String> {
    let provider = provider.split('/').next().unwrap_or_default();
    if kind == Kind::Easy
        || !list
            .iter()
            .any(|r| r["provider"] == provider && r["tier"] == "subscription")
    {
        return None;
    }
    let free = list
        .iter()
        .find(|r| r["open"] == true && r["free"] == true)?;
    Some(format!(
        "{} can take this now ({}). Leave --provider out and it goes there; `--kind easy` is for easy work and reading; `--pin` insists on {provider}.",
        free["name"].as_str().unwrap_or("a free agent"),
        free["why"].as_str().unwrap_or("free"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().to_utc()
    }

    fn now() -> DateTime<Utc> {
        at("2027-01-02T09:00:00Z")
    }

    fn week(left: f64, renews: &str) -> Window {
        Window {
            name: "weekly".into(),
            left,
            renews_at: Some(at(renews)),
            hours: 168,
        }
    }

    fn five_hours(left: f64, renews: &str) -> Window {
        Window {
            name: "5h".into(),
            hours: 5,
            ..week(left, renews)
        }
    }

    fn with(windows: Vec<Window>) -> Facts {
        Facts {
            accounts: vec![Account {
                windows,
                ..Account::default()
            }],
            ..Facts::default()
        }
    }

    fn is_out(why: &str, until: Option<&str>) -> Facts {
        Facts {
            out: Some(Out {
                why: why.into(),
                until: until.map(at),
            }),
            ..Facts::default()
        }
    }

    fn facts(list: &[(&str, Facts)]) -> BTreeMap<String, Facts> {
        list.iter()
            .map(|(n, f)| (n.to_string(), f.clone()))
            .collect()
    }

    fn open(kind: Kind, repo: Option<&str>, f: &[(&str, Facts)]) -> Vec<String> {
        rank(&Settings::default(), kind, repo, &facts(f), now())
            .into_iter()
            .filter(Ranked::open)
            .map(|r| r.entry.name)
            .collect()
    }

    /// The day this was written for: Qoder out, Antigravity untouched, and the work went to Claude.
    #[test]
    fn a_free_agent_with_quota_comes_before_the_subscription() {
        let f = [
            (
                "qoder",
                is_out("out of quota", Some("2027-01-02T16:00:00Z")),
            ),
            ("antigravity", with(vec![week(1.0, "2027-01-04T14:05:00Z")])),
            ("haiku", with(vec![week(0.99, "2027-01-08T18:00:00Z")])),
        ];
        assert_eq!(open(Kind::Build, None, &f), ["antigravity", "haiku"]);
        assert_eq!(open(Kind::Plan, None, &f), ["antigravity", "haiku"]);
    }

    #[test]
    fn easy_work_and_reading_go_to_the_small_subscription_model() {
        assert_eq!(
            open(Kind::Easy, None, &[]),
            ["haiku", "qoder", "antigravity"]
        );
    }

    #[test]
    fn the_local_model_only_takes_what_nobody_waits_for() {
        for k in [Kind::Easy, Kind::Build, Kind::Plan] {
            assert!(!open(k, None, &[]).contains(&"local".to_string()), "{k:?}");
        }
        assert_eq!(
            open(Kind::Background, None, &[]).last().unwrap(),
            "local",
            "and even there the free ones come first"
        );
    }

    #[test]
    fn a_repository_that_may_not_leave_the_house_stays_there() {
        for k in [Kind::Easy, Kind::Build, Kind::Plan, Kind::Background] {
            assert_eq!(open(k, Some("LucinaNet-servo"), &[]), ["local"]);
            assert_eq!(open(k, Some("Lucinet"), &[]), ["local"]);
        }
    }

    #[test]
    fn a_clone_of_it_elsewhere_is_known_by_its_path() {
        let s = Settings::default();
        assert!(s.is_local_only_dir(None, "/home/nez/scratch/review/Lucinet/src"));
        assert!(s.is_local_only_dir(Some("Lucinet"), "/anywhere"));
        assert!(!s.is_local_only_dir(Some("LucinaOS"), "/home/nez/Projects/Lucina/LucinaOS"));
    }

    #[test]
    fn the_owners_own_account_is_taken_when_no_other_is_open() {
        let account = |label: &str, own: bool, w: Vec<Window>| Account {
            label: Some(label.into()),
            own,
            windows: w,
            ..Account::default()
        };
        let pick = |other: Vec<Window>| {
            let f = Facts {
                accounts: vec![
                    account("his", true, vec![week(0.9, "2027-01-03T09:00:00Z")]),
                    account("other", false, other),
                ],
                ..Facts::default()
            };
            rank(
                &Settings::default(),
                Kind::Build,
                None,
                &facts(&[("antigravity", f)]),
                now(),
            )
            .into_iter()
            .find(|r| r.entry.name == "antigravity")
            .and_then(|r| r.account)
        };
        assert_eq!(pick(Vec::new()).as_deref(), Some("other"));
        assert_eq!(
            pick(vec![week(0.0, "2027-01-06T09:00:00Z")]).as_deref(),
            Some("his")
        );
    }

    #[test]
    fn the_public_only_agent_sees_public_code_only() {
        assert!(open(Kind::Build, Some("Vesta"), &[]).contains(&"zen".to_string()));
        for repo in [None, Some("LucinaOS"), Some("pokoin-web")] {
            assert!(!open(Kind::Build, repo, &[]).contains(&"zen".to_string()));
        }
    }

    #[test]
    fn what_is_lost_first_is_used_first() {
        // At 09:00 the day's free use of Qoder ends in seven hours; the week lasts two days.
        let agy = ("antigravity", with(vec![week(1.0, "2027-01-04T14:05:00Z")]));
        assert_eq!(open(Kind::Build, None, &[agy])[0], "qoder");
        // Hours before the week ends the week is what would be lost.
        let agy = ("antigravity", with(vec![week(0.9, "2027-01-02T11:00:00Z")]));
        assert_eq!(open(Kind::Build, None, &[agy])[0], "antigravity");
    }

    #[test]
    fn an_account_that_renews_sooner_is_used_before_one_that_lasts() {
        let two = Facts {
            accounts: vec![
                Account {
                    label: Some("late".into()),
                    windows: vec![week(1.0, "2027-01-08T09:00:00Z")],
                    ..Account::default()
                },
                Account {
                    label: Some("soon".into()),
                    windows: vec![week(0.5, "2027-01-03T09:00:00Z")],
                    ..Account::default()
                },
            ],
            ..Facts::default()
        };
        let list = rank(
            &Settings::default(),
            Kind::Build,
            None,
            &facts(&[("antigravity", two)]),
            now(),
        );
        let agy = list.iter().find(|r| r.entry.name == "antigravity").unwrap();
        assert_eq!(agy.account.as_deref(), Some("soon"));
    }

    #[test]
    fn any_empty_window_holds_an_agent_back_until_the_last_one_renews() {
        let f = facts(&[(
            "antigravity",
            with(vec![
                week(0.02, "2027-01-04T14:05:00Z"),
                five_hours(0.0, "2027-01-02T14:10:00Z"),
            ]),
        )]);
        let list = rank(&Settings::default(), Kind::Build, None, &f, now());
        let agy = list.iter().find(|r| r.entry.name == "antigravity").unwrap();
        assert_eq!(
            agy.out.as_ref().unwrap().until,
            Some(at("2027-01-04T14:05:00Z"))
        );
        // A spent short window is enough, and the full week does not hide it.
        let short = (
            "antigravity",
            with(vec![
                week(1.0, "2027-01-04T14:05:00Z"),
                five_hours(0.0, "2027-01-02T14:10:00Z"),
            ]),
        );
        assert!(!open(Kind::Build, None, &[short]).contains(&"antigravity".to_string()));
    }

    #[test]
    fn a_window_that_has_renewed_since_the_reading_is_full_again() {
        let f = ("antigravity", with(vec![week(0.0, "2027-01-02T08:59:00Z")]));
        assert!(open(Kind::Build, None, &[f]).contains(&"antigravity".to_string()));
    }

    #[test]
    fn the_owners_share_is_left_alone() {
        let mut f = with(vec![week(0.18, "2027-01-04T14:05:00Z")]);
        f.accounts[0].reserve = 0.2;
        let list = rank(
            &Settings::default(),
            Kind::Build,
            None,
            &facts(&[("antigravity", f)]),
            now(),
        );
        let agy = list.iter().find(|r| r.entry.name == "antigravity").unwrap();
        assert!(agy.why().contains("stay the owner's"), "{}", agy.why());
        let sub = ("haiku", with(vec![week(0.1, "2027-01-08T18:00:00Z")]));
        assert_eq!(open(Kind::Easy, None, &[sub]), ["qoder", "antigravity"]);
    }

    #[test]
    fn no_reading_neither_wins_nor_starves() {
        // No number for Antigravity: like a fresh week, behind Qoder's day that ends at 16:00.
        assert_eq!(open(Kind::Build, None, &[])[..2], ["qoder", "antigravity"]);
        // A renewal beyond every real window is no reading either.
        let odd = ("antigravity", with(vec![week(1.0, "2029-01-01T00:00:00Z")]));
        let list = rank(
            &Settings::default(),
            Kind::Build,
            None,
            &facts(&[odd]),
            now(),
        );
        let agy = list.iter().find(|r| r.entry.name == "antigravity").unwrap();
        assert!(agy.open());
        assert_eq!(agy.score, FRESH_WEEK);
    }

    #[test]
    fn nobody_says_who_is_back_first() {
        let f = facts(&[
            (
                "qoder",
                is_out("out of quota", Some("2027-01-02T16:00:00Z")),
            ),
            (
                "antigravity",
                is_out("out of quota", Some("2027-01-04T09:18:00Z")),
            ),
            ("haiku", is_out("not installed", None)),
        ]);
        let list = rank(&Settings::default(), Kind::Build, None, &f, now());
        assert!(list.iter().all(|r| !r.open()));
        let said = nobody(&list);
        assert!(
            said.ends_with("First back: qoder at 02 Jan 16:00 UTC."),
            "{said}"
        );
        assert!(said.contains("haiku: not installed"), "{said}");
    }

    #[test]
    fn a_named_subscription_run_is_sent_to_the_free_agent() {
        let list: Vec<Value> = rank(
            &Settings::default(),
            Kind::Build,
            None,
            &BTreeMap::new(),
            now(),
        )
        .iter()
        .map(Ranked::json)
        .collect();
        assert!(free_first(&list, "claude", Kind::Build)
            .unwrap()
            .starts_with("qoder can take this now"));
        assert!(free_first(&list, "claude/claude-haiku-5-5", Kind::Build).is_some());
        assert_eq!(free_first(&list, "claude", Kind::Easy), None);
        assert_eq!(free_first(&list, "antigravity", Kind::Build), None);
        let out = facts(&[
            ("qoder", is_out("out of quota", None)),
            ("antigravity", is_out("out of quota", None)),
        ]);
        let list: Vec<Value> = rank(&Settings::default(), Kind::Build, None, &out, now())
            .iter()
            .map(Ranked::json)
            .collect();
        assert_eq!(free_first(&list, "claude", Kind::Build), None);
    }

    #[test]
    fn the_file_may_change_one_thing_and_keep_the_rest() {
        #[derive(Deserialize)]
        struct File {
            routing: Settings,
        }
        let f: File = toml::from_str("[routing]\nsubscription_reserve = 0.5\n").unwrap();
        assert_eq!(f.routing.subscription_reserve, 0.5);
        assert_eq!(f.routing.agents, Settings::default().agents);
    }
}
