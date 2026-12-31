//! Watched accounts: what the warmer remembers about each one (docs/instagram.md, "Watching").
//!
//! The state is one JSON file (0600) in the data dir. The diff logic here is pure: it takes what
//! the backend showed on a check and says what is new and what the owner should be told.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

const MAX_SAVED_IDS: usize = 5000;
const MAX_KNOWN_POSTS: usize = 60;
const NOTICE_MAX_AGE_SECS: i64 = 24 * 3600;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Account {
    pub username: String,
    /// Instagram's numeric id, from the profile. A different id under the same name means the
    /// name now belongs to another account.
    pub user_id: Option<String>,
    pub full_name: String,
    /// Instagram CDN URL of the profile picture (signed again on every read).
    pub pic_cdn: Option<String>,
    pub verified: bool,
    pub auto_save: bool,
    pub added_at: i64,
    pub last_check: Option<i64>,
    /// Unix seconds of the next refresh.
    pub next_due: i64,
    pub is_private: Option<bool>,
    /// The username answered 404 after it had answered before.
    pub gone: bool,
    /// The last check's problem, if any. `not_found`/`private` are about the account and keep the
    /// ordinary interval; a check that could not be made because the backend was not ready is kept
    /// short and reads `backend_unavailable`; a 429 reads `rate_limited` (TC-C052, fix 5). A check the
    /// backend refused, or never answered at all, while saying it was ready is about the account too, and
    /// reads `error` with the account's own `failed` count behind it (TC-C057).
    pub status: Option<String>,
    /// Consecutive checks that failed because of *this* account and not because the backend could not
    /// answer (TC-C057, point 2). Each one doubles the wait before it is tried again, from `backend_retry`
    /// up to six hours or the watch interval, whichever is shorter, so a name the backend will not read
    /// costs ever fewer tries instead of three every five minutes for as long as the service runs. One
    /// check that answered clears it. It is kept here, with the account, so a restart does not start the
    /// doubling again, and a watch file from before it has no such field and reads it as zero.
    pub failed: u32,
    /// When a check of this account last failed, whichever way it was blamed (TC-C057, point 1): whose
    /// failure the next one is comes from whether the backend has said anything about being well since
    /// this moment, and when nothing it said is later than it, the warmer goes and asks it
    /// (TC-C057, round 3).
    pub last_failure: Option<i64>,
    /// The first check only records what is there; later ones report what is new.
    pub baselined: bool,
    pub known_posts: Vec<String>,
    pub known_stories: Vec<String>,
    pub unseen_posts: Vec<String>,
    pub unseen_stories: Vec<String>,
    /// Instagram ids of the stories already saved to the Gallery (the dedupe key).
    pub saved_stories: Vec<String>,
    /// UTC day (`YYYY-MM-DD`) and the bytes auto-saved on it.
    pub day: String,
    pub day_bytes: u64,
    pub last_opened: Option<i64>,
}

impl Account {
    pub fn new(username: &str, now: i64) -> Account {
        Account {
            username: username.to_string(),
            auto_save: true,
            added_at: now,
            next_due: now,
            ..Default::default()
        }
    }

    /// Stories and posts the owner has not opened yet.
    pub fn badge(&self) -> usize {
        self.unseen_stories.len() + self.unseen_posts.len()
    }

    pub fn is_saved(&self, ig_id: &str) -> bool {
        self.saved_stories.iter().any(|s| s == ig_id)
    }

    pub fn mark_saved(&mut self, ig_id: &str) {
        if !self.is_saved(ig_id) {
            self.saved_stories.push(ig_id.to_string());
            let excess = self.saved_stories.len().saturating_sub(MAX_SAVED_IDS);
            self.saved_stories.drain(..excess);
        }
    }

    /// Bytes still allowed today.
    pub fn room_today(&self, cap: u64, today: &str) -> u64 {
        if self.day == today {
            cap.saturating_sub(self.day_bytes)
        } else {
            cap
        }
    }

    pub fn add_bytes(&mut self, today: &str, n: u64) {
        if self.day != today {
            self.day = today.to_string();
            self.day_bytes = 0;
        }
        self.day_bytes += n;
    }
}

/// What a check saw.
#[derive(Debug, Clone)]
pub struct Observation {
    pub user_id: Option<String>,
    pub is_private: bool,
    pub full_name: String,
    pub pic_cdn: Option<String>,
    pub verified: bool,
    pub post_ids: Vec<String>,
    /// `None` when stories were not asked for (a private account).
    pub story_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    BecamePrivate,
    BecamePublic,
    DifferentAccount,
    Gone,
    Back,
}

impl Change {
    pub fn text(&self, user: &str) -> String {
        match self {
            Change::BecamePrivate => format!("@{user} is now private"),
            Change::BecamePublic => format!("@{user} is now public"),
            Change::DifferentAccount => format!(
                "@{user} now belongs to a different account (the old one was renamed or deleted)"
            ),
            Change::Gone => format!("@{user} is gone: the account was renamed, deleted or blocked"),
            Change::Back => format!("@{user} is back"),
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Change::BecamePrivate => "private",
            Change::BecamePublic => "public",
            Change::DifferentAccount => "other",
            Change::Gone => "gone",
            Change::Back => "back",
        }
    }
}

/// Fold a check into the account and return what changed about the account itself.
pub fn apply_observation(acc: &mut Account, obs: &Observation, now: i64) -> Vec<Change> {
    let mut changes = Vec::new();
    if acc.gone {
        acc.gone = false;
        changes.push(Change::Back);
    }
    if let (Some(old), Some(new)) = (&acc.user_id, &obs.user_id) {
        if old != new {
            changes.push(Change::DifferentAccount);
            // A different account has different posts and stories: start over.
            acc.baselined = false;
            acc.known_posts.clear();
            acc.known_stories.clear();
            acc.unseen_posts.clear();
            acc.unseen_stories.clear();
        }
    }
    if obs.user_id.is_some() {
        acc.user_id = obs.user_id.clone();
    }
    match acc.is_private {
        Some(old) if old != obs.is_private => changes.push(if obs.is_private {
            Change::BecamePrivate
        } else {
            Change::BecamePublic
        }),
        _ => {}
    }
    acc.is_private = Some(obs.is_private);
    acc.full_name = obs.full_name.clone();
    acc.pic_cdn = obs.pic_cdn.clone();
    acc.verified = obs.verified;
    acc.status = None;
    // A check that answered is the end of any run of failures about this account, however long the
    // doubling had got it (TC-C057, point 2).
    acc.failed = 0;
    acc.last_failure = None;
    acc.last_check = Some(now);

    // Posts: the first check is the baseline; after it, an id not seen before is new.
    let mut known_posts = std::mem::take(&mut acc.known_posts);
    if acc.baselined {
        for id in &obs.post_ids {
            if !known_posts.contains(id) {
                if !acc.unseen_posts.contains(id) {
                    acc.unseen_posts.push(id.clone());
                }
                known_posts.insert(0, id.clone());
            }
        }
    } else {
        known_posts = obs.post_ids.clone();
    }
    known_posts.truncate(MAX_KNOWN_POSTS);
    acc.known_posts = known_posts;

    // Stories: same rule; stories that expired are no longer unseen.
    if let Some(current) = &obs.story_ids {
        if acc.baselined {
            for id in current {
                if !acc.known_stories.contains(id) && !acc.unseen_stories.contains(id) {
                    acc.unseen_stories.push(id.clone());
                }
            }
        }
        acc.unseen_stories.retain(|id| current.contains(id));
        acc.known_stories = current.clone();
    }
    acc.baselined = true;
    changes
}

/// When an account should be checked next, given the interval and jitter in force (seconds) and
/// a random `offset` in `-jitter..=jitter`. A `next_due` inside `last_check + interval ± jitter` is
/// kept; one outside it (an older schedule, or a changed setting) becomes
/// `last_check + interval + offset`, so a restart or a deploy never adds a check. Kept as well:
/// an account never checked, a `rate_limited` one pushed past the window's start by a 429, and a
/// backoff of the account's own that has not come due yet (TC-C057, round 4, F2).
pub fn rescheduled_due(acc: &Account, interval: i64, jitter: i64, offset: i64) -> i64 {
    let Some(last) = acc.last_check else {
        return acc.next_due;
    };
    let (start, end) = (last + interval - jitter, last + interval + jitter);
    if (start..=end).contains(&acc.next_due) {
        return acc.next_due;
    }
    if acc.status.as_deref() == Some("rate_limited") && acc.next_due > start {
        return acc.next_due;
    }
    // A ladder the warmer wrote is a schedule the file already owes. The window above is measured from the
    // last check that *answered*, so a name that has been failing for a day sits outside it however its
    // waits were chosen — and `last_check + interval` is then *earlier* than the stored wait, often in the
    // past: a restart would read a name the schedule said was hours away, which is the one thing this
    // function exists to prevent. Kept while the count stands, the moment it was counted from is stored, and
    // the wait is one this rule could have written: no longer than [`BACKOFF_MAX_SECS`] from its own failure,
    // and not already due. A changed interval re-plans everything else and not this — shortening it does not
    // make a dead name worth reading sooner, and its count comes down again the first time it answers.
    let pending_backoff = acc.failed > 0
        && acc.last_failure.is_some_and(|f| {
            acc.next_due > f && acc.next_due.saturating_sub(f) <= BACKOFF_MAX_SECS
        });
    if pending_backoff {
        return acc.next_due;
    }
    last + interval + offset.clamp(-jitter, jitter)
}

/// The accounts to check now, in catch-up order: the one the owner opened most recently first, then
/// the longest overdue (smallest `next_due`). Only overdue accounts (`next_due <= now`) are offered;
/// a never-opened account sorts last on the opening key.
fn overdue_sorted(accounts: &[Account], now: i64) -> Vec<&Account> {
    let mut v: Vec<&Account> = accounts.iter().filter(|a| a.next_due <= now).collect();
    v.sort_by(|a, b| {
        b.last_opened
            .unwrap_or(i64::MIN)
            .cmp(&a.last_opened.unwrap_or(i64::MIN))
            .then(a.next_due.cmp(&b.next_due))
            .then(a.username.cmp(&b.username))
    });
    v
}

/// How long one newly watched account's first check stands from the next one's, in milliseconds. A fresh
/// watch is promised its first check *within seconds*, and the promise holds while a backlog drains
/// ([`next_catch_up`]) — but accounts watched in one sitting are all due at once, and the gap that stops a
/// backlog being checked back to back must not be something a client can step over by adding more of them.
/// So the exemption is one account at a time, on this fixed interval of its own: the first of a new list
/// still goes in seconds, and the rest follow a spacing that no setting can turn off
/// (TC-C052, finding 2).
pub const NEW_CHECK_GAP_MS: i64 = 20_000;

/// Which overdue account, if any, the warmer may check this pass, and whether it is one of a burst.
///
/// The account is `(username, was_catch_up)`, where `was_catch_up` is `true` when two or more are
/// overdue — the check that just ran was part of a catch-up, so the caller arms the next gap. When only
/// one is overdue it is a check on that account's own schedule and arms nothing: a service catching up
/// on nothing never waits for this gate.
///
/// Spacing, and where it applies: the gap spaces a *catch-up* — two or more accounts overdue at once —
/// and nothing else. It is honoured while `overdue.len() >= 2`; a single overdue account is that account
/// on its own schedule, so it is offered on the pass that finds it even when the last catch-up was made
/// inside the gap (a burst check a moment ago does not hold a lone due account back) (TC-C052, finding 3).
/// A never-checked account (`last_check` is `None`) is a fresh watch, whose first check is promised
/// "within seconds"; a backlog's armed gap does not push that baseline late, so it too goes ahead of the
/// gate (TC-C052, finding 4) — one at a time, on [`NEW_CHECK_GAP_MS`] of its own, and it is not a catch-up
/// so it arms no gap behind it (TC-C052, finding 2).
///
/// `since_last_catch_up_ms` is how long ago the gate was last armed and `gap_ms` how long it holds;
/// `since_last_new_check_ms` is how long ago the last first check of a fresh watch went out. All three are
/// milliseconds, and the elapsed figures come from the warmer's monotonic clock, not the wall clock — a
/// backward step in the wall clock must not read as "the gap has not opened" for its whole width, which
/// would freeze the warmer (TC-C052, finding 3). `now_secs` is the second clock `next_due` lives on.
pub fn next_catch_up(
    accounts: &[Account],
    now_secs: i64,
    since_last_catch_up_ms: Option<i64>,
    gap_ms: i64,
    since_last_new_check_ms: Option<i64>,
) -> Option<(String, bool)> {
    let overdue = overdue_sorted(accounts, now_secs);
    if let Some(fresh) = overdue.iter().find(|a| a.last_check.is_none()) {
        let held = since_last_new_check_ms.is_some_and(|ago| ago < NEW_CHECK_GAP_MS);
        if !held {
            return Some((fresh.username.clone(), false));
        }
    }
    if overdue.len() >= 2 && since_last_catch_up_ms.is_some_and(|ago| ago < gap_ms) {
        return None;
    }
    // The head of the backlog — never one of the fresh accounts the spacing above is holding: their own
    // spacing decides when they go, so a list of them cannot step around the gap (TC-C052, finding 2).
    let head = overdue.iter().find(|a| a.last_check.is_some())?;
    Some((head.username.clone(), overdue.len() >= 2))
}

/// The username answered 404. `Some(Gone)` the first time after it had answered before.
pub fn apply_not_found(acc: &mut Account, now: i64) -> Option<Change> {
    acc.last_check = Some(now);
    acc.status = Some("not_found".into());
    if acc.user_id.is_some() && !acc.gone {
        acc.gone = true;
        return Some(Change::Gone);
    }
    None
}

/// What a check that could not be made costs the account (TC-C057); see [`note_failed_check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The backend is the one not answering: it keeps TC-C052's short `backend_retry` and
    /// `backend_unavailable`, and writes nothing off about the account.
    Backend,
    /// This account is the one failing: it is due again after this many seconds.
    Account(i64),
}

/// How far an account's own backoff is allowed to run, whoever its interval is (TC-C057, round 3, F2): the
/// doubling stops here as well as at the watch interval, so a stretch during which the backend kept saying
/// it was ready while its data failed cannot leave a whole list written off for a day. Six hours is the
/// longest an account that is *not* answering is ever left alone by this rule — an account that answers is
/// not left alone by it at all, since one check that came back and parses clears the run outright
/// ([`apply_observation`]).
pub const BACKOFF_MAX_SECS: i64 = 6 * 3600;

/// The wait an account's own consecutive failures ask for (TC-C057, point 2): `backend_retry` doubled once
/// per failure since the last check that answered, and never more than [`BACKOFF_MAX_SECS`] nor more than
/// the watch `interval` — whichever of the two is shorter. A name that will not be read is retried further
/// and further apart, up to once every [`BACKOFF_MAX_SECS`]. Saturating, because the count is kept across
/// restarts and a dead name can drive it past what fits in an `i64`.
pub fn account_backoff(failed: u32, backend_retry: i64, interval: i64) -> i64 {
    let doubled = backend_retry.saturating_mul(1i64 << failed.saturating_sub(1).min(30));
    doubled.min(interval.clamp(0, BACKOFF_MAX_SECS)).max(1)
}

/// Has the backend said it is well *since* this account last failed (TC-C057, point 1)? The one question
/// [`note_failed_check`] asks, on its own so that the warmer can ask it before deciding to go and ask the
/// backend at all: when the mark already answers it, there is nothing to ask (round 3, F1).
pub fn well_since(well_at: Option<i64>, last_failure: Option<i64>) -> bool {
    match (well_at, last_failure) {
        // A mark from the failure's own second was reached inside it, which says nothing either way.
        (Some(w), Some(f)) => w > f,
        // Never failed before, so everything up to now is "since": and the backend has said well.
        (Some(_), None) => true,
        // A process that has never been told the backend is well cannot blame an account for it.
        (None, _) => false,
    }
}

/// Fold a check the backend could not answer into the account and say whose failure it is (TC-C057).
///
/// `well_at` is the last moment this process learned the backend was generally well — its `GET /health`
/// named `ok`, or any request to it was answered (`Upstream::backend_well_at`). A server error on one
/// account is the backend's failure **only while the backend is failing in general**, and that is exactly
/// what the two dates say: while nothing has said well since this account last failed, everybody else is
/// failing too, and [`Fault::Backend`] keeps the last change's rule — a short retry, `backend_unavailable`,
/// the account's own count left as it was, since a failure that is not about it says nothing about it
/// (point 3). Once the backend has been seen well again, an answer about *this* account is about this
/// account: `failed` counts it, the status is the one an unreadable account has always carried, `error`,
/// and the wait is that count's doubling (point 2). One check that answers ends the run
/// ([`apply_observation`]).
///
/// Both sides live on whole UTC seconds, the only clock either is stamped with, and that resolution is
/// what the rule turns on: a well-signal in the *same second* as the account's last failure is inside it,
/// not since it, and only a strictly later one says the backend was answering after the failure. So the
/// comparison is `>`: one second of doubt is never settled by blaming the account. What the second costs
/// depends on whether the mark is the whole answer — with the fresh question below it usually is not, since
/// the ask stamps its own later second, and `last_failure` here is still the *previous* failure — so the
/// strictness decides only where no ask can run: a health that names nothing, or a minute somebody else is
/// holding (round 4, F7).
///
/// `well_at` is only what this process has heard *so far*, and on a deployment that is often nothing since
/// this account failed: the successes that move the mark come once an interval per account. So the warmer
/// asks the backend once more when [`well_since`] says the mark does not answer, and hands what it hears
/// back in here (round 3, F1). `now` is the moment of this check.
pub fn note_failed_check(
    acc: &mut Account,
    well_at: Option<i64>,
    now: i64,
    backend_retry: i64,
    interval: i64,
) -> Fault {
    let about_account = well_since(well_at, acc.last_failure);
    acc.last_failure = Some(now);
    if !about_account {
        acc.status = Some("backend_unavailable".into());
        return Fault::Backend;
    }
    acc.failed = acc.failed.saturating_add(1);
    acc.status = Some("error".into());
    Fault::Account(account_backoff(acc.failed, backend_retry, interval))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Notice {
    /// Sent as `dedupKey`: one per detected change, so a retry cannot notify twice.
    pub key: String,
    pub text: String,
    pub route: String,
    pub at: i64,
}

/// How long the backend has to be waiting on its owner before he is told (TC-C052). A refusal that
/// clears in a minute is not his business; one that has stood for ten is.
pub const OWNER_NOTICE_SECS: i64 = 600;

/// The prefix of a notice about the backend's own stretch, as opposed to one about an account's change
/// (`instagram:{user}:…`).
pub const BACKEND_NOTICE_PREFIX: &str = "instagram:backend:";

/// The dedup key of the owner's notice about a stretch: what it was called and when it began.
fn backend_notice_key(state: &str, since: i64) -> String {
    format!("{BACKEND_NOTICE_PREFIX}{state}:{since}")
}

/// Whether a delivered notice was the one this stretch owes. Its key names the state as it was first
/// heard, and the same stretch can be heard under another name, so what identifies it is when it began.
/// A notice about the end of it (`ok`) tells him nothing new about the stretch, so it is not one (TC-C070).
fn backend_notice_for(key: &str, since: i64) -> bool {
    let Some(rest) = key.strip_prefix(BACKEND_NOTICE_PREFIX) else {
        return false;
    };
    match rest.split_once(':') {
        Some((state, stamp)) => backend_needs_owner(state) && stamp == since.to_string(),
        None => false,
    }
}

/// Whether a queued notice asks the owner about a backend stretch at all — under whatever name it was
/// heard, and so of a stretch that has since ended. Not the notice that ends one, and not one about an
/// account's change (TC-C070).
fn backend_needs_owner_notice(key: &str) -> bool {
    match key.strip_prefix(BACKEND_NOTICE_PREFIX) {
        Some(rest) => {
            matches!(rest.split_once(':'), Some((state, _)) if backend_needs_owner(state))
        }
        None => false,
    }
}

/// What the backend's state means for the owner: it needs him, or it is refreshing again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendAlert {
    NeedsOwner,
    Recovered,
}

impl BackendAlert {
    pub fn text(&self, state: &str) -> String {
        match self {
            BackendAlert::NeedsOwner => match state {
                "session_expired" => "The Instagram sign-in expired".to_string(),
                _ => "Instagram asks you to confirm the account in the Instagram app".to_string(),
            },
            BackendAlert::Recovered => "Instagram is refreshing again".to_string(),
        }
    }
}

/// The stretch the backend has been waiting on its owner, and whether he was told about it. Kept in
/// `watch.json`, so a restart does not tell him twice about the same thing (TC-C052).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct BackendEpisode {
    /// The state it waits on; `""` when nothing is pending.
    pub state: String,
    /// When that state began (UTC seconds), as the backend said or as we first heard it.
    pub since: i64,
    /// A notice about this stretch was raised, so the ten minutes are not counted again. Not that he got
    /// one: that is `delivered`.
    pub told: bool,
    /// The notice reached secretary-server with a success answer (TC-C070). Absent — so `false` — in a
    /// file written before this change, where a notice that could not be delivered was dropped all the
    /// same.
    pub delivered: bool,
}

/// Fold what the backend says into the episode: `Some` when that means a notice now. At most one of
/// each per stretch: the ten minutes are counted from `since`, and a state that only changes its
/// name for the same problem does not tell again (TC-C052). `Some` here is what is *owed*: this fold
/// never saw an answer, so only the store can tell a notice that was delivered from one that merely
/// left the queue (TC-C070).
pub fn note_backend_state(
    ep: &mut BackendEpisode,
    state: &str,
    since: i64,
    now: i64,
) -> Option<BackendAlert> {
    if state == "ok" {
        let owed = ep.told;
        *ep = BackendEpisode::default();
        return owed.then_some(BackendAlert::Recovered);
    }
    if !backend_needs_owner(state) {
        // throttled, no_session, unknown: the apps say it; it is not something the owner is asked
        // to do, and it does not end a stretch that is waiting on him.
        return None;
    }
    if ep.state != state || ep.since != since {
        // The same problem under another name, or a backend that stamps every refusal with the
        // clock: the stretch began when we first heard of it, not now.
        let since = if backend_needs_owner(&ep.state) {
            ep.since.min(since)
        } else {
            since
        };
        let told = ep.told;
        let delivered = ep.delivered;
        *ep = BackendEpisode {
            state: state.to_string(),
            since,
            told,
            delivered,
        };
    }
    // Count the ten minutes from the episode's own (clamped) start, not from the stamp this call
    // carried: an episode that changes its name must not restart its clock on the newest stamp
    // (TC-C052, finding 2).
    if ep.told || now - ep.since < OWNER_NOTICE_SECS {
        return None;
    }
    ep.told = true;
    Some(BackendAlert::NeedsOwner)
}

/// The two states the owner can do something about.
fn backend_needs_owner(state: &str) -> bool {
    state == "needs_account_check" || state == "session_expired"
}

/// The owner's choices from the app (`/v1/instagram/watch-settings`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Hours between two checks of an account; `None`: the service's default.
    pub interval_hours: Option<u32>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    accounts: BTreeMap<String, Account>,
    #[serde(default)]
    notices: Vec<Notice>,
    #[serde(default)]
    settings: Settings,
    /// The backend's stretch of waiting on its owner (TC-C052).
    #[serde(default)]
    backend: BackendEpisode,
}

#[derive(Debug)]
pub struct WatchStore {
    path: Option<PathBuf>,
    state: Mutex<State>,
    /// The one writer of the file, held without the state lock (IGB-10).
    disk: Mutex<()>,
}

impl WatchStore {
    /// `Err` when the file is there but cannot be read: a service that starts on an empty list
    /// forgets every watched account, so it does not start at all. The bytes are kept aside first,
    /// where they can be looked at and put back (IGB-04). A file that is simply not there is a
    /// clean first start, and says so with an empty list.
    pub fn open(path: Option<PathBuf>) -> std::io::Result<WatchStore> {
        let mut state = match &path {
            Some(p) => crate::cache::read_state::<State>(p, "watch")?,
            None => State::default(),
        };
        // A file written before TC-C070 can say `told: true` for a stretch the owner never heard
        // about: that code dropped the notice when there was nowhere to deliver it. While the stretch
        // is still open it is read as not told, so the notice is owed again (TC-C070).
        if state.backend.told
            && !state.backend.delivered
            && backend_needs_owner(&state.backend.state)
        {
            state.backend.told = false;
        }
        Ok(WatchStore {
            path,
            state: Mutex::new(state),
            disk: Mutex::new(()),
        })
    }

    /// Changes the state under its lock, then writes it with that lock back: a warmer pass that
    /// takes its time on the disk must not hold the owner's `/watch` route behind it (IGB-10). The
    /// file lock is taken while the state is still held, so the files land in the order the state
    /// had them.
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let r = f(&mut g);
        let bytes = serde_json::to_vec(&*g);
        let _d = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        drop(g);
        self.save(&bytes);
        r
    }

    /// [`with`](Self::with), but the file is written only when `f` reports that the state moved. A
    /// warmer pass folds the backend's state in at its head every ≤30 s; when that state is exactly
    /// what was already remembered nothing moved, and `watch.json` — a value that almost never
    /// changes — must not be rewritten for it (TC-C052, finding 9).
    fn with_if_changed<R>(&self, f: impl FnOnce(&mut State) -> (R, bool)) -> R {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (r, changed) = f(&mut g);
        if !changed {
            return r;
        }
        let bytes = serde_json::to_vec(&*g);
        let _d = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        drop(g);
        self.save(&bytes);
        r
    }

    fn save(&self, bytes: &Result<Vec<u8>, serde_json::Error>) {
        let (Some(path), Ok(bytes)) = (&self.path, bytes) else {
            return;
        };
        if let Err(e) = crate::cache::write_private_atomic(path, bytes) {
            // The list the owner keeps is the one thing here that cannot be fetched again.
            tracing::error!(error = %e, "instagram: the watch list was not written");
        }
    }

    pub fn list(&self) -> Vec<Account> {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.accounts.values().cloned().collect()
    }

    pub fn get(&self, user: &str) -> Option<Account> {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.accounts.get(user).cloned()
    }

    /// Add an account (or change its auto-save switch). New accounts are due at once.
    pub fn put(&self, user: &str, auto_save: Option<bool>, now: i64, first_due: i64) -> Account {
        self.with(|s| {
            let acc = s.accounts.entry(user.to_string()).or_insert_with(|| {
                let mut a = Account::new(user, now);
                a.next_due = first_due;
                a
            });
            if let Some(v) = auto_save {
                acc.auto_save = v;
            }
            acc.clone()
        })
    }

    pub fn remove(&self, user: &str) -> bool {
        self.with(|s| s.accounts.remove(user).is_some())
    }

    /// Change one account under the lock; `None` when it is not watched (any more).
    pub fn update<R>(&self, user: &str, f: impl FnOnce(&mut Account) -> R) -> Option<R> {
        self.with(|s| s.accounts.get_mut(user).map(f))
    }

    /// The watched account that is due first, if one is due.
    pub fn next_due(&self, now: i64) -> Option<String> {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.accounts
            .values()
            .filter(|a| a.next_due <= now)
            .min_by_key(|a| a.next_due)
            .map(|a| a.username.clone())
    }

    pub fn settings(&self) -> Settings {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.settings.clone()
    }

    pub fn set_interval_hours(&self, hours: Option<u32>) {
        self.with(|s| s.settings.interval_hours = hours);
    }

    /// [`rescheduled_due`] for every account, saved once; `offset` gives each one its own.
    pub fn reschedule(&self, interval: i64, jitter: i64, mut offset: impl FnMut() -> i64) {
        self.with(|s| {
            for a in s.accounts.values_mut() {
                a.next_due = rescheduled_due(a, interval, jitter, offset());
            }
        });
    }

    pub fn earliest_due(&self) -> Option<i64> {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.accounts.values().map(|a| a.next_due).min()
    }

    /// [`next_catch_up`] over the whole list under one lock: the overdue account the warmer may check
    /// now, and whether it is one of a burst that arms the next gap. `since_last_catch_up_ms` is how long
    /// ago the gate was armed on the warmer's monotonic clock and `gap_ms` how long it holds;
    /// `since_last_new_check_ms` how long ago the last first check of a fresh watch went out. `now_secs`
    /// is the second clock `next_due` is compared on.
    pub fn catch_up(
        &self,
        now_secs: i64,
        since_last_catch_up_ms: Option<i64>,
        gap_ms: i64,
        since_last_new_check_ms: Option<i64>,
    ) -> Option<(String, bool)> {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let accounts: Vec<Account> = g.accounts.values().cloned().collect();
        drop(g);
        next_catch_up(
            &accounts,
            now_secs,
            since_last_catch_up_ms,
            gap_ms,
            since_last_new_check_ms,
        )
    }

    /// How many watched accounts are overdue (waiting to be caught up), for `GET /backend`.
    pub fn overdue_count(&self, now: i64) -> usize {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.accounts.values().filter(|a| a.next_due <= now).count()
    }

    pub fn queue_notice(&self, user: &str, change: &Change, now: i64) {
        self.with(|s| {
            s.notices.push(Notice {
                key: format!("instagram:{user}:{}:{now}", change.key()),
                text: change.text(user),
                route: format!("/instagram/{user}"),
                at: now,
            })
        });
    }

    /// Fold the backend's state in and queue what it means for the owner: one notice when it has been
    /// waiting on him for ten minutes, one when it is refreshing again, never a second of either for
    /// the same stretch (TC-C052). What is owed is what was not delivered: the notice stands in the
    /// queue through a restart and a refused send, and comes back if it aged out of it, and the end of
    /// the stretch is owed only after its notice reached him (TC-C070). A notice whose stretch has ended
    /// without ever reaching him is dropped with it rather than told late (TC-C070). Answers the alert
    /// this pass put in the queue, which is the one thing the caller can still act on.
    pub fn note_backend(&self, state: &str, since: i64, now: i64) -> Option<BackendAlert> {
        self.with_if_changed(|s| {
            let before = (s.backend.clone(), s.notices.clone());
            // Whether the notice about this stretch reached him. The fold forgets the episode on the
            // way back to `ok`, so this is the last moment it can be asked (TC-C070).
            let delivered = s.backend.delivered;
            let alert = note_backend_state(&mut s.backend, state, since, now);
            // He is owed the end of the stretch only if he was told about the stretch itself. The
            // episode is still closed: what follows is a new one (TC-C070).
            let alert = match alert {
                Some(BackendAlert::Recovered) if !delivered => None,
                other => other,
            };
            // Asking him to confirm an account that has been checked, or to renew a sign-in that is
            // already back, is worse than not asking: a notice for a stretch that is over leaves with
            // it. Only the stretch standing now has a notice owed (TC-C070).
            let standing = backend_needs_owner(&s.backend.state).then_some(s.backend.since);
            s.notices.retain(|n| {
                !backend_needs_owner_notice(&n.key)
                    || matches!(standing, Some(began) if backend_notice_for(&n.key, began))
            });
            let mut queued = None;
            // The notice the standing episode owes, put back if the queue lost it to its own age: one
            // notice per stretch, however the backend named it while it lasted (TC-C070).
            if s.backend.told && !s.backend.delivered && backend_needs_owner(&s.backend.state) {
                let began = s.backend.since;
                let key = backend_notice_key(&s.backend.state, began);
                if !s.notices.iter().any(|n| backend_notice_for(&n.key, began)) {
                    s.notices.push(Notice {
                        text: BackendAlert::NeedsOwner.text(&s.backend.state),
                        route: "/instagram".into(),
                        at: now,
                        key,
                    });
                    queued = Some(BackendAlert::NeedsOwner);
                }
            }
            if let Some(BackendAlert::Recovered) = alert {
                // The end of it: the episode is gone by now, so this key cannot be the one above.
                s.notices.push(Notice {
                    key: backend_notice_key("ok", now),
                    text: BackendAlert::Recovered.text(state),
                    route: "/instagram".into(),
                    at: now,
                });
                queued = Some(BackendAlert::Recovered);
            }
            let changed = s.backend != before.0 || s.notices != before.1;
            (queued, changed)
        })
    }

    pub fn notices(&self) -> Vec<Notice> {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.notices.clone()
    }

    /// Drop a notice that was delivered, and any that are too old to matter. A delivered notice about
    /// the backend's stretch is also what counts that stretch as told: until this happens the owner is
    /// owed it, and the recovery is owed only after it (TC-C070). The file moves only when one actually
    /// left the queue: `flush_notices` calls this for every notice it looks at, once per warmer pass,
    /// and `watch.json` is the owner's list (TC-C052, N4).
    pub fn settle_notice(&self, key: &str, now: i64) {
        self.with_if_changed(|s| {
            let before = s.notices.len();
            let his_stretch =
                backend_needs_owner(&s.backend.state) && backend_notice_for(key, s.backend.since);
            s.notices
                .retain(|n| n.key != key && now - n.at < NOTICE_MAX_AGE_SECS);
            let left = s.notices.len() != before;
            if left && his_stretch {
                s.backend.delivered = true;
            }
            ((), left)
        });
    }

    /// The same for the notices that aged out on their own (TC-C052, N4).
    pub fn drop_old_notices(&self, now: i64) {
        self.with_if_changed(|s| {
            let before = s.notices.len();
            s.notices.retain(|n| now - n.at < NOTICE_MAX_AGE_SECS);
            ((), s.notices.len() != before)
        });
    }

    pub fn badges(&self) -> (usize, BTreeMap<String, usize>) {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let accounts: BTreeMap<String, usize> = g
            .accounts
            .values()
            .filter(|a| a.badge() > 0)
            .map(|a| (a.username.clone(), a.badge()))
            .collect();
        (accounts.values().sum(), accounts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(posts: &[&str], stories: Option<&[&str]>, private: bool, id: &str) -> Observation {
        Observation {
            user_id: Some(id.into()),
            is_private: private,
            full_name: "N".into(),
            pic_cdn: None,
            verified: false,
            post_ids: posts.iter().map(|s| s.to_string()).collect(),
            story_ids: stories.map(|s| s.iter().map(|x| x.to_string()).collect()),
        }
    }

    #[test]
    fn the_first_check_is_a_baseline_then_new_ids_are_unseen() {
        let mut a = Account::new("x", 0);
        assert!(
            apply_observation(&mut a, &obs(&["p1", "p2"], Some(&["s1"]), false, "1"), 10)
                .is_empty()
        );
        assert_eq!(a.badge(), 0, "what was already there is not new");
        apply_observation(
            &mut a,
            &obs(&["p3", "p1", "p2"], Some(&["s1", "s2"]), false, "1"),
            20,
        );
        assert_eq!(a.unseen_posts, vec!["p3"]);
        assert_eq!(a.unseen_stories, vec!["s2"]);
        assert_eq!(a.badge(), 2);
        // Seeing it again does not count it twice.
        apply_observation(
            &mut a,
            &obs(&["p3", "p1", "p2"], Some(&["s1", "s2"]), false, "1"),
            30,
        );
        assert_eq!(a.badge(), 2);
        // A story that expired is no longer unseen.
        apply_observation(
            &mut a,
            &obs(&["p3", "p1", "p2"], Some(&["s1"]), false, "1"),
            40,
        );
        assert_eq!(a.unseen_stories, Vec::<String>::new());
        assert_eq!(a.badge(), 1);
    }

    #[test]
    fn a_private_flip_is_reported_once_per_flip() {
        let mut a = Account::new("x", 0);
        assert!(apply_observation(&mut a, &obs(&[], None, false, "1"), 1).is_empty());
        assert_eq!(
            apply_observation(&mut a, &obs(&[], None, true, "1"), 2),
            vec![Change::BecamePrivate]
        );
        assert!(apply_observation(&mut a, &obs(&[], None, true, "1"), 3).is_empty());
        assert_eq!(
            apply_observation(&mut a, &obs(&[], None, false, "1"), 4),
            vec![Change::BecamePublic]
        );
    }

    #[test]
    fn gone_then_back_and_a_taken_over_name() {
        let mut a = Account::new("x", 0);
        assert_eq!(
            apply_not_found(&mut a, 1),
            None,
            "never seen: nothing to report"
        );
        apply_observation(&mut a, &obs(&["p"], None, false, "1"), 2);
        assert_eq!(apply_not_found(&mut a, 3), Some(Change::Gone));
        assert_eq!(apply_not_found(&mut a, 4), None, "reported once");
        assert_eq!(
            apply_observation(&mut a, &obs(&["p"], None, false, "1"), 5),
            vec![Change::Back]
        );
        assert_eq!(
            apply_observation(&mut a, &obs(&["q"], None, false, "2"), 6),
            vec![Change::DifferentAccount]
        );
        assert_eq!(a.user_id.as_deref(), Some("2"));
        assert_eq!(
            a.badge(),
            0,
            "a different account starts from a new baseline"
        );
    }

    #[test]
    fn the_saved_ids_and_the_daily_cap() {
        let mut a = Account::new("x", 0);
        a.mark_saved("s1");
        a.mark_saved("s1");
        assert_eq!(a.saved_stories, vec!["s1"]);
        assert_eq!(a.room_today(100, "2026-10-28"), 100);
        a.add_bytes("2026-10-28", 70);
        assert_eq!(a.room_today(100, "2026-10-28"), 30);
        assert_eq!(a.room_today(100, "2026-10-29"), 100, "a new day resets");
        a.add_bytes("2026-10-29", 5);
        assert_eq!(a.day_bytes, 5);
        for i in 0..(MAX_SAVED_IDS + 10) {
            a.mark_saved(&format!("id{i}"));
        }
        assert_eq!(a.saved_stories.len(), MAX_SAVED_IDS);
    }

    const H: i64 = 3600;
    const DAY: i64 = 23 * H;
    const J: i64 = 30 * 60;

    fn checked(last: i64, next_due: i64) -> Account {
        Account {
            last_check: Some(last),
            next_due,
            ..Account::new("x", 0)
        }
    }

    #[test]
    fn a_next_check_inside_the_window_is_kept() {
        let t = 1_000_000;
        for due in [t + DAY - J, t + DAY, t + DAY + J, t + DAY + 7] {
            assert_eq!(rescheduled_due(&checked(t, due), DAY, J, 0), due);
            assert_eq!(rescheduled_due(&checked(t, due), DAY, J, -J), due);
        }
    }

    #[test]
    fn the_old_twenty_to_forty_minute_schedule_moves_to_a_day_after_the_last_check() {
        let t = 1_000_000;
        for due in [t + 20 * 60, t + 40 * 60, t - 5] {
            assert_eq!(rescheduled_due(&checked(t, due), DAY, J, 0), t + DAY);
            assert_eq!(rescheduled_due(&checked(t, due), DAY, J, 99), t + DAY + 99);
        }
        // A shorter setting brings a far-off check closer.
        assert_eq!(
            rescheduled_due(&checked(t, t + DAY), 6 * H, J, 0),
            t + 6 * H
        );
    }

    #[test]
    fn the_random_offset_stays_inside_the_window_at_both_extremes() {
        let t = 1_000_000;
        let a = checked(t, t + 60);
        assert_eq!(rescheduled_due(&a, DAY, J, -J), t + DAY - J);
        assert_eq!(rescheduled_due(&a, DAY, J, J), t + DAY + J);
        // An offset beyond the jitter is held at its edge.
        assert_eq!(rescheduled_due(&a, DAY, J, -10 * J), t + DAY - J);
        assert_eq!(rescheduled_due(&a, DAY, J, 10 * J), t + DAY + J);
    }

    #[test]
    fn an_account_never_checked_keeps_its_first_check() {
        let a = Account {
            next_due: 1234,
            ..Account::new("x", 1000)
        };
        assert_eq!(rescheduled_due(&a, DAY, J, J), 1234);
    }

    #[test]
    fn a_rate_limited_account_pushed_out_by_a_429_keeps_its_next_check() {
        let t = 1_000_000;
        let mut a = checked(t, t + DAY + 2 * H);
        a.status = Some("rate_limited".into());
        assert_eq!(rescheduled_due(&a, DAY, J, 0), t + DAY + 2 * H);
        // One due before the window is moved like any other.
        a.next_due = t + 30 * 60;
        assert_eq!(rescheduled_due(&a, DAY, J, 0), t + DAY);
    }

    /// The reviewer's own sequence, at the shipped settings (round 4, F2): a name that last answered on day 1
    /// at noon, has climbed to the six-hour ceiling, and sits due at 15:00 on day 3. The process restarts at
    /// 10:00 that day. With a 23 h interval and 30 minutes of jitter the window is day 2 between 10:30 and
    /// 11:30, so 15:00 on day 3 is outside it — and the re-plan this function used to do lands at 11:00 on day
    /// 2, the day before the boot that reads it. Nothing may read that name before 15:00.
    #[test]
    fn a_backoff_that_has_not_come_due_survives_the_restart_and_the_interval() {
        let noon = 1_700_000_000;
        let failed_at = noon + 45 * H; // day 3, 09:00
        let due = failed_at + BACKOFF_MAX_SECS; // day 3, 15:00: the ceiling exactly, its own boundary
        let mut a = checked(noon, due);
        a.failed = 9;
        a.last_failure = Some(failed_at);
        a.status = Some("error".into());
        assert_eq!(
            rescheduled_due(&a, DAY, J, J),
            due,
            "the restart keeps the wait and spends no offset on it"
        );
        // A changed interval is the same call with another `interval`, and keeps it too — both the shortening
        // that used to pull the read forward and the lengthening that left it where it was.
        for interval in [4 * H, 6 * H, DAY, 2 * DAY] {
            assert_eq!(
                rescheduled_due(&a, interval, J, 0),
                due,
                "interval {interval}"
            );
        }
        // A ladder still on its first step survives the same way: it is the pending wait that decides, not
        // its length.
        let mut early = a.clone();
        early.failed = 1;
        early.next_due = failed_at + RETRY;
        assert_eq!(rescheduled_due(&early, DAY, J, 0), early.next_due);

        // The mirror, every one of them re-planned exactly as TC-C052 wrote: no count, no moment to measure
        // the wait from, a wait longer than the ceiling this rule could never have written, and a due that
        // has passed so the name is overdue rather than backed off.
        let replan = noon + DAY;
        let mut plain = a.clone();
        plain.failed = 0;
        assert_eq!(rescheduled_due(&plain, DAY, J, 0), replan);
        let mut unplaced = a.clone();
        unplaced.last_failure = None;
        assert_eq!(rescheduled_due(&unplaced, DAY, J, 0), replan);
        let mut beyond = a.clone();
        beyond.next_due = failed_at + BACKOFF_MAX_SECS + 1;
        assert_eq!(rescheduled_due(&beyond, DAY, J, 0), replan);
        let mut elapsed = a.clone();
        elapsed.next_due = failed_at;
        assert_eq!(rescheduled_due(&elapsed, DAY, J, 0), replan);
    }

    // ---- catching overdue accounts up after the backend comes back (TC-C052, fix 5) --------------

    /// The default catch-up gap, in seconds; the gate is measured in milliseconds, so this converts.
    const GAP: i64 = 300;
    fn ms(secs: i64) -> i64 {
        secs * 1000
    }

    fn overdue(name: &str, opened: Option<i64>, due: i64) -> Account {
        Account {
            username: name.into(),
            last_opened: opened,
            next_due: due,
            last_check: Some(due - DAY),
            ..Account::new(name, 0)
        }
    }

    #[test]
    fn a_single_overdue_account_is_caught_up_at_once_and_is_not_a_burst() {
        let now = 1_000_000;
        let accs = [overdue("only", None, now - 5)];
        // Nothing caught up yet: it goes now, and it is not one of a burst, so no gap is armed.
        assert_eq!(
            next_catch_up(&accs, now, None, ms(GAP), None),
            Some(("only".into(), false))
        );
        // A gap armed a moment ago does not hold a lone due account back: it is that account on its own
        // schedule, not a catch-up between two or more (TC-C052, finding 3).
        assert_eq!(
            next_catch_up(&accs, now, Some(1), ms(GAP), None),
            Some(("only".into(), false))
        );
    }

    #[test]
    fn a_lone_due_account_is_checked_at_once_while_a_catch_up_gap_is_armed() {
        let now = 1_000_000;
        // Two overdue: catching one up is a burst and arms the gap.
        let mut accs = vec![overdue("x", None, now - 500), overdue("y", None, now - 100)];
        assert_eq!(
            next_catch_up(&accs, now, None, ms(GAP), None),
            Some(("x".into(), true))
        );
        // With two still overdue inside the armed gap, the next one is held back (fix 5).
        assert_eq!(next_catch_up(&accs, now, Some(1), ms(GAP), None), None);
        // x is caught up and rescheduled a whole interval ahead. y alone remains overdue, and it goes on
        // the very next pass — the gap spaces a catch-up, not an account's own schedule (finding 3).
        accs.iter_mut()
            .find(|a| a.username == "x")
            .unwrap()
            .next_due = now + DAY;
        assert_eq!(
            next_catch_up(&accs, now, Some(1), ms(GAP), None),
            Some(("y".into(), false))
        );
    }

    #[test]
    fn a_never_checked_account_goes_ahead_of_an_armed_catch_up_gap() {
        let now = 1_000_000;
        // A backlog the gap is holding between, plus an account added while it drained — never checked,
        // so its first check is promised within seconds (service.rs, docs/instagram.md) (finding 4).
        let mut accs = vec![
            overdue("b1", None, now - 500),
            overdue("b2", None, now - 100),
            Account::new("new", now),
        ];
        // Mid-gap: with only the backlog nothing would be offered, so the fresh account goes ahead of it.
        assert_eq!(
            next_catch_up(&accs, now, Some(1), ms(GAP), None).map(|(u, _)| u),
            Some("new".into()),
            "a backlog's armed gap does not push a new watch's baseline late"
        );
        // Once it has been checked, the backlog is back under its own spacing.
        accs.iter_mut()
            .find(|a| a.username == "new")
            .unwrap()
            .last_check = Some(now);
        assert_eq!(
            next_catch_up(&accs, now, Some(1), ms(GAP), None),
            None,
            "the gap holds the backlog again"
        );
    }

    #[test]
    fn accounts_added_at_once_are_first_checked_one_per_new_check_spacing() {
        let now = 1_000_000;
        // A backlog the gap is holding between, plus five accounts watched in one sitting: none of them
        // checked and every one due. The first of them goes ahead of the armed gap (finding 4); the other
        // four wait for a spacing of their own, so adding accounts cannot bypass the catch-up gap without
        // limit and cannot make a burst of first checks (finding 2).
        let mut accs = vec![
            overdue("b1", None, now - 500),
            overdue("b2", None, now - 100),
        ];
        for i in 1..=5 {
            accs.push(Account::new(&format!("n{i}"), now));
        }
        // Nothing has been checked yet: the first one goes on this pass, and it is not a catch-up, so it
        // arms no gap of the backlog's behind it.
        assert_eq!(
            next_catch_up(&accs, now, Some(1), ms(GAP), None),
            Some(("n1".into(), false)),
            "the promise is the first check within seconds, and one of them goes"
        );
        // Its spacing armed a moment ago: none of the others goes, and the backlog is held by its own gap.
        accs.iter_mut()
            .find(|a| a.username == "n1")
            .unwrap()
            .last_check = Some(now);
        assert_eq!(next_catch_up(&accs, now, Some(1), ms(GAP), Some(1)), None);
        // The spacing has passed: the next one goes while the backlog's gap is still armed — the fresh
        // accounts are spaced by their own interval, not by `catch_up_gap`.
        assert_eq!(
            next_catch_up(&accs, now, Some(1), ms(GAP), Some(NEW_CHECK_GAP_MS)),
            Some(("n2".into(), false))
        );
        // n1 and n2 have their baseline by now: what is left is the backlog, under its own spacing.
        accs.iter_mut()
            .find(|a| a.username == "n2")
            .unwrap()
            .last_check = Some(now);
        assert_eq!(
            next_catch_up(&accs, now, Some(1), ms(GAP), Some(1)),
            None,
            "five accounts added at once never turn the catch-up into a burst"
        );
        // A lone fresh account held by its spacing is offered nobody else: a new watch's baseline goes on
        // its spacing or not at all.
        let only = [Account::new("n9", now)];
        assert_eq!(next_catch_up(&only, now, None, ms(GAP), Some(1)), None);
    }

    #[test]
    fn the_most_recently_opened_account_is_caught_up_first_then_the_longest_overdue() {
        let now = 1_000_000;
        // "opened" is the most recently opened but the *least* overdue; it still goes first. Then the
        // never-opened accounts by how long they have been overdue. An unopened account sorts last.
        let mut accs = vec![
            overdue("z", None, now - 5),
            overdue("mid", None, now - 500),
            overdue("opened", Some(now - 10), now - 1),
            overdue("old", None, now - 900),
        ];
        // One gap between the first (a burst) and the next offer.
        let (first, burst) = next_catch_up(&accs, now, None, ms(GAP), None).unwrap();
        assert_eq!(
            first, "opened",
            "the account the owner opened most recently"
        );
        assert!(burst, "four are overdue: this is a catch-up");
        assert_eq!(
            next_catch_up(&accs, now, Some(1), ms(GAP), None),
            None,
            "one per gap, and a millisecond inside it is still inside it"
        );
        // It was checked and rescheduled a whole interval ahead; the next gap opens on the stalest.
        accs.iter_mut()
            .find(|a| a.username == "opened")
            .unwrap()
            .next_due = now + DAY;
        assert_eq!(
            next_catch_up(&accs, now, Some(ms(GAP)), ms(GAP), None)
                .unwrap()
                .0,
            "old",
            "then the longest overdue"
        );
    }

    #[test]
    fn ten_overdue_accounts_are_worked_off_one_per_gap_in_ten_gaps() {
        let now = 1_000_000;
        let mut accs: Vec<Account> = (0..10)
            .map(|i| {
                // "a" was opened most recently and is the *least* overdue, so the order below can only
                // come from the rule: a first, then b, c, … by how long each has been overdue.
                let opened = (i == 0).then_some(now - 5);
                let stale = if i == 0 { 0 } else { (11 - i) * 100 };
                // `char::from`, not the `u8`: printed as a number the names would be "97"…"106", which
                // is the same order but not the one this assertion is written to read.
                overdue(&char::from(b'a' + i as u8).to_string(), opened, now - stale)
            })
            .collect();
        let mut armed: Option<i64> = None;
        let mut order: Vec<String> = Vec::new();
        let mut t = now;
        let mut in_first_20_min = 0;
        while let Some((name, burst)) =
            next_catch_up(&accs, t, armed.map(|at| ms(t - at)), ms(GAP), None)
        {
            order.push(name.clone());
            if t - now <= 20 * 60 {
                in_first_20_min += 1;
            }
            if burst {
                armed = Some(t);
            }
            // A successful catch-up reschedules that account a whole interval ahead.
            if let Some(a) = accs.iter_mut().find(|a| a.username == name) {
                a.next_due = t + DAY;
            }
            t += GAP;
        }
        assert_eq!(order.len(), 10, "all ten are caught up");
        assert_eq!(
            order.join(","),
            "a,b,c,d,e,f,g,h,i,j",
            "the one opened first, then the longest overdue"
        );
        assert!(
            in_first_20_min <= 5,
            "at most one per gap: {in_first_20_min} in 20 minutes"
        );
        // All ten land within ten gaps of the start.
        assert!(t - now <= 11 * GAP, "spread {}", t - now);
    }

    #[test]
    fn the_store_offers_the_catch_up_account_and_counts_the_backlog() {
        let s = WatchStore::open(None).unwrap();
        let now = 1_000_000;
        s.put("fresh", None, now, now + DAY);
        s.put("due1", None, now, now - 100);
        s.put("due2", None, now, now - 500);
        // The backlog is accounts already checked once whose schedule lapsed; none is fresh (a never-
        // checked account would go ahead of the gap, which the next assertion is not about).
        for u in ["due1", "due2"] {
            s.update(u, |a| a.last_check = Some(now - DAY));
        }
        assert_eq!(s.overdue_count(now), 2);
        // Two overdue: a burst, and the longest-overdue one (due2) goes first.
        let (who, burst) = s.catch_up(now, None, ms(GAP), None).unwrap();
        assert_eq!(who, "due2");
        assert!(burst);
        assert_eq!(
            s.catch_up(now + 10, Some(10), ms(GAP), None),
            None,
            "spaced by the gap"
        );
        // due2 was checked and rescheduled; the next gap opens on the one still overdue.
        s.update("due2", |a| a.next_due = now + DAY);
        assert_eq!(
            s.catch_up(now + GAP, Some(ms(GAP)), ms(GAP), None)
                .unwrap()
                .0,
            "due1"
        );
        assert_eq!(s.overdue_count(now), 1, "due1 still waits");
    }

    #[test]
    fn the_settings_persist_and_an_old_file_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        std::fs::write(
            &p,
            r#"{"accounts":{"a":{"username":"a","nextDue":5}},"notices":[]}"#,
        )
        .unwrap();
        let s = WatchStore::open(Some(p.clone())).unwrap();
        assert_eq!(s.list().len(), 1);
        assert_eq!(s.settings().interval_hours, None);
        s.set_interval_hours(Some(12));
        assert_eq!(
            WatchStore::open(Some(p)).unwrap().settings().interval_hours,
            Some(12)
        );
    }

    #[test]
    fn the_store_persists_privately_and_counts_badges() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        let s = WatchStore::open(Some(p.clone())).unwrap();
        s.put("a", None, 100, 100);
        s.put("b", Some(false), 100, 200);
        assert!(s.get("a").unwrap().auto_save);
        assert!(!s.get("b").unwrap().auto_save);
        assert_eq!(s.next_due(150).as_deref(), Some("a"));
        s.update("a", |a| a.unseen_posts.push("p".into()));
        assert_eq!(s.badges(), (1, BTreeMap::from([("a".to_string(), 1)])));
        s.queue_notice("a", &Change::BecamePublic, 5);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let again = WatchStore::open(Some(p)).unwrap();
        assert_eq!(again.list().len(), 2);
        assert_eq!(again.notices().len(), 1);
        assert_eq!(again.notices()[0].text, "@a is now public");
        again.settle_notice(&again.notices()[0].key.clone(), 6);
        assert!(again.notices().is_empty());
        assert!(again.remove("a"));
        assert!(!again.remove("a"));
    }

    /// The file the owner's whole watch list lives in, unreadable: keeping it and saying so beats
    /// starting over on an empty list, which would look like the owner had deleted everything
    /// (IGB-04).
    #[test]
    fn a_corrupt_state_file_is_kept_and_reported_not_silently_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        std::fs::write(&p, b"{ this is not json").unwrap();
        let e = WatchStore::open(Some(p.clone()))
            .expect_err("a corrupt watch list is not an empty one");
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
        assert!(!p.exists(), "it is moved aside, not written over");
        let kept: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let name = kept
            .iter()
            .find(|n| n.starts_with("watch.json.corrupt-"))
            .unwrap_or_else(|| panic!("nothing kept of {kept:?}"));
        let left = std::fs::read(dir.path().join(name)).unwrap();
        assert_eq!(left, b"{ this is not json");
        // A file that is simply not there is a first start, and not damage.
        let other = dir.path().join("other.json");
        let fresh = WatchStore::open(Some(other)).unwrap();
        assert!(fresh.list().is_empty());
        // Nothing is written while the state is unknown: the empty list stays in memory.
        assert!(!dir.path().join("other.json").exists());
    }

    // ---- the backend waiting on its owner (TC-C052) ---------------------------------------------------------

    #[test]
    fn the_owner_hears_of_a_refusal_only_once_it_has_stood_ten_minutes() {
        let mut ep = BackendEpisode::default();
        assert_eq!(
            note_backend_state(&mut ep, "needs_account_check", 1_000, 1_000),
            None
        );
        assert_eq!(
            note_backend_state(&mut ep, "needs_account_check", 1_000, 1_599),
            None
        );
        assert_eq!(
            note_backend_state(&mut ep, "needs_account_check", 1_000, 1_600),
            Some(BackendAlert::NeedsOwner)
        );
        assert!(ep.told, "the minute it turns ten is the minute he is told");
    }

    #[test]
    fn one_stretch_tells_once_and_the_end_of_it_once_more() {
        let mut ep = BackendEpisode::default();
        note_backend_state(&mut ep, "session_expired", 1_000, 1_700).unwrap();
        // The same stretch, however often it is folded and however the backend stamps it.
        assert_eq!(
            note_backend_state(&mut ep, "session_expired", 1_000, 5_000),
            None
        );
        assert_eq!(
            note_backend_state(&mut ep, "session_expired", 4_000, 9_000),
            None
        );
        // A different name for the same problem is the same stretch: no second notice.
        assert_eq!(
            note_backend_state(&mut ep, "needs_account_check", 6_000, 9_000),
            None
        );
        // Back to well: the one recovery notice.
        assert_eq!(
            note_backend_state(&mut ep, "ok", 9_500, 9_500),
            Some(BackendAlert::Recovered)
        );
        assert_eq!(
            note_backend_state(&mut ep, "ok", 9_600, 9_600),
            None,
            "and no repeat"
        );
        // A new stretch tells again, once.
        note_backend_state(&mut ep, "session_expired", 10_000, 11_000).unwrap();
        assert_eq!(
            note_backend_state(&mut ep, "session_expired", 10_000, 12_000),
            None
        );
    }

    #[test]
    fn a_stretch_keeps_the_earliest_time_it_was_heard_at() {
        let mut ep = BackendEpisode::default();
        // A backend that stamps every refusal with a newer clock must not restart the ten minutes,
        // nor postpone the notice for ever.
        note_backend_state(&mut ep, "needs_account_check", 1_000, 1_100);
        assert_eq!(
            note_backend_state(&mut ep, "session_expired", 1_200, 1_300),
            None
        );
        assert_eq!(
            ep.since, 1_000,
            "the stretch keeps the minute it began, not the newest stamp"
        );
        assert_eq!(
            note_backend_state(&mut ep, "session_expired", 1_400, 1_700),
            Some(BackendAlert::NeedsOwner),
            "ten minutes from the first hearing (1_700 - 1_000), not from the last stamp"
        );
    }

    #[test]
    fn a_state_that_is_not_the_owner_s_business_says_nothing() {
        let mut ep = BackendEpisode::default();
        for state in ["throttled", "no_session", "unknown"] {
            assert_eq!(
                note_backend_state(&mut ep, state, 1_000, 99_000),
                None,
                "{state}"
            );
            assert_eq!(
                ep,
                BackendEpisode::default(),
                "{state} leaves nothing pending"
            );
        }
        // It does not end a stretch that is waiting on him, and it owes no recovery notice.
        note_backend_state(&mut ep, "needs_account_check", 1_000, 1_700).unwrap();
        assert_eq!(note_backend_state(&mut ep, "throttled", 2_000, 2_000), None);
        assert_eq!(ep.state, "needs_account_check");
        assert_eq!(
            note_backend_state(&mut ep, "ok", 3_000, 3_000),
            Some(BackendAlert::Recovered)
        );
    }

    #[test]
    fn the_words_say_what_to_do() {
        assert_eq!(
            BackendAlert::NeedsOwner.text("needs_account_check"),
            "Instagram asks you to confirm the account in the Instagram app"
        );
        assert_eq!(
            BackendAlert::NeedsOwner.text("session_expired"),
            "The Instagram sign-in expired"
        );
        assert_eq!(
            BackendAlert::Recovered.text("ok"),
            "Instagram is refreshing again"
        );
    }

    #[test]
    fn the_store_queues_one_notice_per_stretch_and_a_restart_remembers_it() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        let store = WatchStore::open(Some(p.clone())).unwrap();
        assert!(store
            .note_backend("needs_account_check", 1_000, 1_000)
            .is_none());
        assert_eq!(store.notices().len(), 0, "ten minutes have not passed");
        store
            .note_backend("needs_account_check", 1_000, 1_700)
            .unwrap();
        let told = store.notices();
        assert_eq!(told.len(), 1);
        assert_eq!(
            told[0].text,
            "Instagram asks you to confirm the account in the Instagram app"
        );
        assert_eq!(told[0].route, "/instagram");
        assert_eq!(told[0].key, "instagram:backend:needs_account_check:1000");
        assert_eq!(
            store.note_backend("needs_account_check", 1_000, 4_000),
            None
        );
        assert_eq!(store.notices().len(), 1, "one per stretch");
        // A restart does not tell him twice about the same stretch.
        let again = WatchStore::open(Some(p.clone())).unwrap();
        assert_eq!(again.notices().len(), 1, "the queue survives");
        assert!(again
            .note_backend("needs_account_check", 1_000, 9_000)
            .is_none());
        assert_eq!(again.notices().len(), 1);
        // TC-C070 changed what the end of a stretch owes: he is told the backend is refreshing again
        // only if he was told it had stopped, and this stretch's notice never left the queue.
        assert!(again.note_backend("ok", 9_500, 9_500).is_none());
        // Round 2 of TC-C070, and the notice he never got goes with the stretch instead of standing in
        // the queue to reach him after the account had been checked.
        assert!(again.notices().is_empty());
        // The recovery, on its own file: told, delivered, and only then is the end of it his too.
        let told = WatchStore::open(Some(dir.path().join("told.json"))).unwrap();
        told.note_backend("needs_account_check", 9_700, 9_700);
        assert!(told
            .note_backend("needs_account_check", 9_700, 10_400)
            .is_some());
        let key = told.notices()[0].key.clone();
        told.settle_notice(&key, 10_400);
        assert!(told.notices().is_empty(), "the notice landed");
        assert_eq!(
            told.note_backend("ok", 10_500, 10_500),
            Some(BackendAlert::Recovered)
        );
        assert_eq!(told.notices()[0].text, "Instagram is refreshing again");
        assert!(told.note_backend("ok", 10_600, 10_600).is_none());
        assert_eq!(told.notices().len(), 1, "one recovery per stretch");
    }

    /// A warmer pass folds the backend's state in at its head every ≤30 s. When the fold changes
    /// nothing, `watch.json` — a value that almost never moves — is left alone rather than rewritten
    /// (an atomic write renames a fresh inode) (TC-C052, finding 9).
    #[test]
    fn a_backend_note_that_changes_nothing_writes_no_file() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        let store = WatchStore::open(Some(p.clone())).unwrap();
        // A real change writes the file, and its inode is now the one a rewrite would replace.
        store.note_backend("needs_account_check", 1_000, 1_000);
        let ino = std::fs::metadata(&p).unwrap().ino();
        // The same state folded again with ten minutes still to run: the episode does not move and
        // no notice is owed, so nothing is written.
        assert!(store
            .note_backend("needs_account_check", 1_000, 1_100)
            .is_none());
        assert_eq!(
            std::fs::metadata(&p).unwrap().ino(),
            ino,
            "a note that changes nothing must not rewrite watch.json"
        );
    }

    // ---- told means delivered (TC-C070) ------------------------------------------------------------

    /// The send failed and the service was restarted: the notice is still owed, and being owed is what
    /// the queue says — not a second notice beside it.
    #[test]
    fn a_notice_that_was_never_delivered_is_still_owed_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        let store = WatchStore::open(Some(p.clone())).unwrap();
        store
            .note_backend("needs_account_check", 1_000, 1_700)
            .unwrap();
        let again = WatchStore::open(Some(p)).unwrap();
        assert_eq!(again.notices().len(), 1, "the queue survives the restart");
        assert_eq!(
            again.notices()[0].key,
            "instagram:backend:needs_account_check:1000"
        );
        for t in [1_800, 2_000, 60_000] {
            assert!(
                again
                    .note_backend("needs_account_check", 1_000, t)
                    .is_none(),
                "owed once at {t}"
            );
        }
        assert_eq!(
            again.notices().len(),
            1,
            "and owed once, however many passes retry it"
        );
    }

    /// A success answer is what tells him. After that the stretch is quiet for good, through another
    /// restart, and nothing is queued again.
    #[test]
    fn a_delivered_notice_is_told_once() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        let store = WatchStore::open(Some(p.clone())).unwrap();
        store.note_backend("session_expired", 1_000, 1_700).unwrap();
        let key = store.notices()[0].key.clone();
        store.settle_notice(&key, 1_701);
        assert!(store.notices().is_empty());
        let again = WatchStore::open(Some(p)).unwrap();
        assert!(again.notices().is_empty(), "delivered, so nothing is owed");
        for t in [1_800, 60_000] {
            assert!(
                again.note_backend("session_expired", 1_000, t).is_none(),
                "he was told about this stretch"
            );
        }
        assert!(again.notices().is_empty(), "and it is not queued again");
    }

    /// The recovery is the end of the same conversation: he is told the backend refreshes again only
    /// when he was told it had stopped. Nothing landed here, so neither end of the stretch is told, and
    /// the notice that never left goes with it (TC-C070).
    #[test]
    fn the_end_of_a_stretch_is_told_only_when_its_notice_landed() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        let store = WatchStore::open(Some(p)).unwrap();
        store
            .note_backend("needs_account_check", 1_000, 1_700)
            .unwrap();
        assert_eq!(
            store.note_backend("ok", 2_000, 2_000),
            None,
            "nothing reached him, so the end of it is not news"
        );
        assert!(
            store.notices().is_empty(),
            "and the notice he never got is dropped with the stretch"
        );
        // A new stretch, told and delivered: now both ends of it are his.
        assert_eq!(
            store.note_backend("needs_account_check", 3_000, 3_700),
            Some(BackendAlert::NeedsOwner)
        );
        let key = store.notices()[0].key.clone();
        store.settle_notice(&key, 3_701);
        assert_eq!(
            store.note_backend("ok", 4_000, 4_000),
            Some(BackendAlert::Recovered)
        );
        assert_eq!(store.notices().len(), 1);
        assert_eq!(store.notices()[0].text, "Instagram is refreshing again");
    }

    /// The gateway was away for the whole stretch and came back only after it ended. A "confirm the
    /// account" that reaches him now asks for something that is already done, so it is dropped with the
    /// stretch — and a notice about an account's change, which is his business whatever the backend has
    /// been doing, stays (TC-C070).
    #[test]
    fn a_notice_that_outlived_its_stretch_is_not_told_late() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        let store = WatchStore::open(Some(p.clone())).unwrap();
        store.note_backend("session_expired", 1_000, 1_700).unwrap();
        store.queue_notice("a", &Change::BecamePublic, 1_700);
        assert_eq!(store.notices().len(), 2);
        assert!(store.note_backend("ok", 2_000, 2_000).is_none());
        let left = store.notices();
        assert_eq!(left.len(), 1, "the backend's notice went with its stretch");
        assert_eq!(left[0].key, "instagram:a:public:1700");
        // The queue on disk says so too: a restart cannot wake the dropped notice up again.
        let again = WatchStore::open(Some(p)).unwrap();
        assert_eq!(again.notices().len(), 1);
        assert!(again.note_backend("ok", 2_100, 2_100).is_none());
        assert_eq!(again.notices().len(), 1);
    }

    /// Two stretches with no send between them: what he is owed is the notice of the stretch standing
    /// now, however many ended without one, and one stretch is never told twice because the backend
    /// changed what it called the problem (TC-C070).
    #[test]
    fn a_stretch_after_an_undelivered_one_owes_only_its_own_notice() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        let store = WatchStore::open(Some(p)).unwrap();
        store
            .note_backend("needs_account_check", 1_000, 1_700)
            .unwrap();
        assert!(store.note_backend("ok", 2_000, 2_000).is_none());
        assert_eq!(
            store.note_backend("session_expired", 2_500, 3_200),
            Some(BackendAlert::NeedsOwner),
            "the new stretch is owed its own notice"
        );
        let q = store.notices();
        assert_eq!(
            q.len(),
            1,
            "one notice, not one for every stretch there was"
        );
        assert_eq!(q[0].key, "instagram:backend:session_expired:2500");
        assert_eq!(q[0].text, "The Instagram sign-in expired");
        // The same stretch under the other name: the queue keeps the notice it holds rather than
        // adding a second one for the minute it began.
        assert!(store
            .note_backend("needs_account_check", 3_400, 3_500)
            .is_none());
        assert_eq!(store.notices().len(), 1);
        // And when this one ends undelivered, it leaves the queue the same way.
        assert!(store.note_backend("ok", 3_600, 3_600).is_none());
        assert!(store.notices().is_empty());
    }

    /// A `watch.json` written before TC-C070: `told: true` with no notice in the queue, because that
    /// code dropped the notice when there was nowhere to deliver it. While the stretch is open it is
    /// read as not told, and the notice goes back.
    #[test]
    fn a_saved_told_that_was_never_delivered_is_read_as_not_told() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        std::fs::write(
            &p,
            serde_json::json!({"accounts": {}, "notices": [], "settings": {},
                               "backend": {"state": "needs_account_check", "since": 1_000, "told": true}})
                .to_string(),
        )
        .unwrap();
        let store = WatchStore::open(Some(p)).unwrap();
        assert_eq!(
            store.note_backend("needs_account_check", 1_000, 2_000),
            Some(BackendAlert::NeedsOwner),
            "the notice he was told about is owed again"
        );
        assert_eq!(
            store.notices()[0].key,
            "instagram:backend:needs_account_check:1000",
            "the same stretch, so the same dedup key"
        );
        let key = store.notices()[0].key.clone();
        store.settle_notice(&key, 2_100);
        assert_eq!(
            store.note_backend("ok", 2_200, 2_200),
            Some(BackendAlert::Recovered),
            "and delivered at last, so the end of it is owed too"
        );
        // A stretch that is already over stays over: nothing is owed for it, old file or not.
        let p2 = dir.path().join("watch-2.json");
        std::fs::write(
            &p2,
            serde_json::json!({"backend": {"state": "ok", "since": 0, "told": true}}).to_string(),
        )
        .unwrap();
        let closed = WatchStore::open(Some(p2)).unwrap();
        assert!(closed.note_backend("ok", 5_000, 5_000).is_none());
        assert!(closed.notices().is_empty());
    }

    #[test]
    fn a_watch_file_of_an_older_version_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        std::fs::write(
            &p,
            b"{\"accounts\":{\"natgeo\":{\"username\":\"natgeo\",\"autoSave\":true}}} ",
        )
        .unwrap();
        let store = WatchStore::open(Some(p)).unwrap();
        assert_eq!(store.list().len(), 1);
        assert_eq!(store.note_backend("session_expired", 1_000, 1_000), None);
        assert_eq!(
            store.note_backend("session_expired", 1_000, 1_700),
            Some(BackendAlert::NeedsOwner)
        );
    }

    // ---- an account the backend keeps failing for backs off by itself (TC-C057) --------------------

    /// The shipped short retry. `DAY` above is the shipped interval, 23 h.
    const RETRY: i64 = 300;

    #[test]
    fn a_server_error_from_a_backend_that_answers_the_rest_is_about_the_account() {
        let mut a = Account::new("dead", 0);
        // It has never failed for this process, and the backend has said it is well: this answer is
        // about the account, and it costs the short retry — the same wait the outage costs.
        assert_eq!(
            note_failed_check(&mut a, Some(1_000), 1_000, RETRY, DAY),
            Fault::Account(RETRY)
        );
        assert_eq!(a.failed, 1);
        assert_eq!(
            a.status.as_deref(),
            Some("error"),
            "the account could not be read, not that the backend was unavailable"
        );
        assert_eq!(a.last_failure, Some(1_000));
        // Another request to the backend was answered since: the next one is about the account too,
        // and it waits twice as long.
        assert_eq!(
            note_failed_check(&mut a, Some(1_400), 1_400, RETRY, DAY),
            Fault::Account(2 * RETRY)
        );
        assert_eq!(a.failed, 2);
        // The boundary, both ways. A well-signal in the *same second* as the last failure is inside it,
        // not since it: this failure is still the backend's, and one that is not about the account
        // writes nothing about it — the count stands where it was.
        assert_eq!(a.last_failure, Some(1_400));
        assert_eq!(
            note_failed_check(&mut a, Some(1_400), 1_400, RETRY, DAY),
            Fault::Backend,
            "the backend said well at the failure's own second, which is not *since* it"
        );
        assert_eq!(a.failed, 2);
        assert_eq!(a.status.as_deref(), Some("backend_unavailable"));
        // One second later it has: and the doubling goes on from the count it kept, not from the start.
        assert_eq!(
            note_failed_check(&mut a, Some(1_401), 1_401, RETRY, DAY),
            Fault::Account(4 * RETRY),
            "the third failure of the run, doubled twice from the retry it started on"
        );
        assert_eq!(a.failed, 3);
    }

    #[test]
    fn a_server_error_while_nothing_says_the_backend_is_well_is_not_the_account_s() {
        let mut a = Account::new("x", 0);
        // Nothing has told this process the backend is well at all: as far as it knows, an outage.
        assert_eq!(
            note_failed_check(&mut a, None, 1_000, RETRY, DAY),
            Fault::Backend
        );
        assert_eq!(a.status.as_deref(), Some("backend_unavailable"));
        assert_eq!(
            a.failed, 0,
            "a failure that is not about the account writes nothing off about it"
        );
        // The backend said well *before* this account failed and nothing since: still its failure, and
        // the count stands where it was.
        assert_eq!(
            note_failed_check(&mut a, Some(900), 2_000, RETRY, DAY),
            Fault::Backend,
            "the well-signal is older than the account's own last failure"
        );
        assert_eq!(a.failed, 0);
        assert_eq!(
            a.last_failure,
            Some(2_000),
            "the outage is still remembered as the last word"
        );
    }

    #[test]
    fn an_outage_blames_an_account_for_its_first_failure_and_no_more() {
        // The backend answers everybody, then goes quiet without ever saying what is wrong with it:
        // the account's own first failure is the one it is blamed for, and that failure's wait is the
        // short retry — so no schedule moves a whole interval anywhere in the outage (point 3).
        let mut a = Account::new("x", 0);
        // Blamed because there is no earlier failure to compare the mark with, not because it came after.
        assert_eq!(
            note_failed_check(&mut a, Some(1_000), 1_000, RETRY, DAY),
            Fault::Account(RETRY),
            "the last thing heard was that it is well"
        );
        // The same mark a second later excuses nothing: it is not *since* the failure at 1_000, and
        // this is where the count stops growing for good.
        for t in [2_000, 3_000, 5_000, 9_000] {
            assert_eq!(
                note_failed_check(&mut a, Some(1_000), t, RETRY, DAY),
                Fault::Backend,
                "nothing has been heard since the failure at 1_000: at {t}"
            );
        }
        assert_eq!(a.failed, 1, "and the count stood still through it");
        assert_eq!(a.status.as_deref(), Some("backend_unavailable"));
    }

    #[test]
    fn an_account_s_own_failures_double_the_wait_and_stop_at_six_hours() {
        let mut a = Account::new("dead", 0);
        let mut waits = Vec::new();
        let mut t = 1_000_000;
        for _ in 0..6 {
            // The mark moves with the clock, so it always sits in a later second than the previous
            // failure: every one of these is about the account.
            let Fault::Account(w) = note_failed_check(&mut a, Some(t), t, RETRY, DAY) else {
                panic!("the backend answered another request at {t}: this failure is about the account");
            };
            waits.push(w);
            t += w;
        }
        assert_eq!(waits, vec![300, 600, 1_200, 2_400, 4_800, 9_600]);
        // Six hours is the ceiling, whatever the interval says (round 3, F2): the seventh step is still
        // under it, the eighth would be 38 400 s, and from there the name is tried four times a day.
        assert_eq!(account_backoff(7, RETRY, DAY), 19_200);
        assert_eq!(account_backoff(8, RETRY, DAY), 6 * H);
        assert_eq!(account_backoff(9, RETRY, DAY), 6 * H);
        assert_eq!(account_backoff(31, RETRY, DAY), 6 * H);
        assert_eq!(
            account_backoff(u32::MAX, RETRY, DAY),
            6 * H,
            "and the count cannot drive it past the ceiling"
        );
        assert_eq!(6 * H, BACKOFF_MAX_SECS, "the one constant the docs name");
        // A shorter interval still binds earlier: a name kept on a 2 h schedule is written off 2 h,
        // not six.
        assert_eq!(account_backoff(9, RETRY, 2 * H), 2 * H);
        // The first failure is `backend_retry` itself, never less.
        assert_eq!(account_backoff(1, RETRY, DAY), RETRY);
        assert_eq!(
            account_backoff(1, 0, DAY),
            1,
            "and never zero: a retry every second is no backoff at all"
        );
    }

    #[test]
    fn one_unreadable_name_costs_ten_reads_its_first_day_and_four_a_day_after() {
        // The shape seen live, with nothing else on the list to answer for it: the backend healthy, one
        // username it answers `500` for every single time. The warmer walks a day of its own schedule at
        // the shipped numbers — `backend_retry` 300 s, interval 23 h — and each failure is settled by the
        // health answer round 3 added, which is what `Some(t)` below stands for.
        let calendar = 24 * H;
        let walk = |a: &mut Account, until: i64, t: &mut i64| {
            let mut reads = 0;
            while *t < until {
                reads += 1;
                let Fault::Account(w) = note_failed_check(a, Some(*t), *t, RETRY, DAY) else {
                    panic!(
                        "the backend said ready at {}: this failure is about the account",
                        *t
                    );
                };
                *t += w;
            }
            reads
        };
        let mut a = Account::new("dead", 0);
        let mut t = 0;
        let first_day = walk(&mut a, calendar, &mut t);
        assert_eq!(
            first_day,
            10,
            "300, 600, 1200 … seconds apart and six hours once the doubling reaches it — \
             not the {} a flat short retry makes in a day",
            calendar / RETRY
        );
        let later = walk(&mut a, 2 * calendar, &mut t);
        assert_eq!(later, 4, "and every day after the first is four reads");
        assert_eq!(a.failed, 14, "the run the walk counted");
    }

    #[test]
    fn a_mark_that_already_answers_the_question_needs_no_asking() {
        // The warmer asks the backend only when this says the mark does not answer (round 3, F1), so the
        // predicate is the whole of that decision and it is asserted on its own.
        assert!(
            well_since(Some(1_000), None),
            "no failure yet: it is the account's"
        );
        assert!(
            well_since(Some(1_001), Some(1_000)),
            "said well since it failed"
        );
        assert!(
            !well_since(Some(1_000), Some(1_000)),
            "the same second is inside the failure, not since it"
        );
        assert!(
            !well_since(Some(999), Some(1_000)),
            "older than the failure"
        );
        assert!(
            !well_since(None, Some(1_000)),
            "never told: ask, do not assume"
        );
        assert!(
            !well_since(None, None),
            "and the same for a name never failed before"
        );
    }

    #[test]
    fn one_check_that_answers_ends_the_run_and_the_status_with_it() {
        let mut a = Account::new("dead", 0);
        for i in 0..4i64 {
            let t = 1_000_000 + i * 4 * RETRY;
            assert!(matches!(
                note_failed_check(&mut a, Some(t), t, RETRY, DAY),
                Fault::Account(_)
            ));
        }
        assert_eq!(a.failed, 4);
        assert!(apply_observation(&mut a, &obs(&["p"], None, false, "1"), 2_000_000).is_empty());
        assert_eq!(
            a.failed, 0,
            "the name can be read again: the doubling starts over"
        );
        assert_eq!(a.last_failure, None);
        assert_eq!(a.status, None);
        assert_eq!(
            note_failed_check(&mut a, Some(2_000_000), 2_000_000, RETRY, DAY),
            Fault::Account(RETRY),
            "and it is the first failure of a new run again"
        );
    }

    #[test]
    fn the_count_lives_in_the_watch_file_so_a_restart_does_not_start_the_doubling_again() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        let s = WatchStore::open(Some(p.clone())).unwrap();
        s.put("dead", None, 0, 0);
        let waits: Vec<i64> = (0..3i64)
            .map(|i| {
                let t = 1_000_000 + i * 4 * RETRY;
                match s.update("dead", |a| note_failed_check(a, Some(t), t, RETRY, DAY)) {
                    Some(Fault::Account(w)) => w,
                    other => panic!("the backend was seen well at {t}: {other:?}"),
                }
            })
            .collect();
        assert_eq!(waits, vec![300, 600, 1_200]);
        // A process reading the same file finds the run that was already running, not a new one.
        let again = WatchStore::open(Some(p.clone())).unwrap();
        let a = again.get("dead").expect("the account is still watched");
        assert_eq!(a.failed, 3, "watch.json carries the count");
        assert_eq!(a.status.as_deref(), Some("error"));
        assert_eq!(a.last_failure, Some(1_000_000 + 2 * 4 * RETRY));
        assert_eq!(
            again.update("dead", |a| note_failed_check(
                a,
                Some(2_000_000),
                2_000_000,
                RETRY,
                DAY
            )),
            Some(Fault::Account(8 * RETRY)),
            "the fourth failure of the run waits the fourth step"
        );
        let on_disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        assert_eq!(on_disk["accounts"]["dead"]["failed"], 4);
    }

    #[test]
    fn a_watch_file_from_before_the_count_loads_it_as_zero() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.json");
        // The file the previous change wrote: no `failed`, no `lastFailure`.
        std::fs::write(
            &p,
            r#"{"accounts":{"natgeo":{"username":"natgeo","nextDue":100,"lastCheck":50,
                "status":"backend_unavailable","knownPosts":["p1"]}},"notices":[]}"#,
        )
        .unwrap();
        let s = WatchStore::open(Some(p.clone())).unwrap();
        let a = s
            .get("natgeo")
            .expect("the old file still lists its account");
        assert_eq!(a.failed, 0, "a run nobody counted was not running");
        assert_eq!(a.last_failure, None);
        assert_eq!(a.status.as_deref(), Some("backend_unavailable"));
        // Its first failure about itself is the first of a new run, not a doubled one.
        assert_eq!(
            s.update("natgeo", |a| note_failed_check(
                a,
                Some(1_000),
                1_000,
                RETRY,
                DAY
            )),
            Some(Fault::Account(RETRY))
        );
        let on_disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        assert_eq!(on_disk["accounts"]["natgeo"]["failed"], 1);
        assert_eq!(on_disk["accounts"]["natgeo"]["status"], "error");
        assert_eq!(
            on_disk["accounts"]["natgeo"]["knownPosts"],
            serde_json::json!(["p1"]),
            "and the rest of the account is as it was"
        );
    }
}
