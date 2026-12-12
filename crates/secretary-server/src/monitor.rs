//! `POST /v1/monitor/alarm`: a monitoring service's alarm, shown to the owner as a plain line in
//! his Lucina chat and pushed to his phone, the chat closed or not. No card, no buttons, nothing to
//! answer.
//!
//! - One route, one token: the `mon_` token of `SECRETARY_MONITOR_TOKEN_FILE`
//!   ([`crate::service::require_monitor`], ten calls a minute, `Retry-After` on 429). That token is
//!   accepted here and nowhere else, the `svc_` one is refused here, and without the setting the
//!   route answers 503 `monitor_token_not_configured`.
//! - Four kinds. A `fault` opens its key and a second one for that key is a repeat, shown nowhere
//!   and sent nowhere; an `over` closes the key; a `reminder` comes at most once every
//!   [`REMINDER_WINDOW`] while the key is open; a `test` opens nothing. The open keys and the last
//!   reminder live in `monitor-state.json` (0600), so a restart keeps them.
//! - The alarm is pushed to every registered device of the owner with
//!   [`crate::notify::Notifier::publish_alarm`]: no category switch, no presence, no quiet hours and
//!   no per-device filter applies. When no device could be reached the answer is 502
//!   `{"error":"push_failed","id":…}` and nothing is kept, so the monitor's retry with the same body
//!   shows the alarm once.
//! - The key's state is decided and written under [`Monitor::locked`], the lock is released before the
//!   push (a slow push holds no other alarm back) and the push's result settles it: a `fault` whose
//!   push failed leaves its key not open. The open keys and the lines waiting for the timeline are
//!   bounded ([`MAX_OPEN_KEYS`], [`MAX_PENDING`]) and **nothing is ever evicted**: when one of them
//!   is full a new `fault` is refused with 503 `monitor_store_full` and `Retry-After`, while an `over`
//!   or a `reminder` for a key that is open still works.
//! - The line in the chat is written by lucina-server (`POST /monitor/line`, through
//!   [`secretary_core::client::LucinaClient::monitor_line`]) and never reaches a model: it is a
//!   timeline item, not a chat turn. When Lucina does not take it the alarm is still pushed and
//!   answered `line: "pending"`, and [`spawn_sweeper`] sends the same id again until it is stored,
//!   at most [`LINE_RETRY`]. The route and the sweeper therefore write the same id from two places,
//!   and Lucina keeps the check and the write of one line in one critical section.
//!
//! Title and text are data everywhere: they are stored and pushed as the alarm's own words and
//! never read as a command, a route or markup. They are also never logged.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{middleware, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ApiError, JsonBody};
use crate::notify::model;
use crate::notify::store::JsonFile;
use crate::notify::{Category, NewNotification};
use crate::AppState;

/// The monitor's own state in the data dir.
pub const FILE: &str = "monitor-state.json";
pub const BODY_LIMIT: usize = 8 * 1024;
/// A key's length limit is `secretary_core::validate`'s, the one definition of the rule.
pub const MAX_KEY_CHARS: usize = secretary_core::validate::MAX_MONITOR_KEY_CHARS;
pub const MAX_SOURCE_CHARS: usize = 40;
pub const MAX_TITLE_CHARS: usize = 120;
/// Characters of the alarm's own `text`.
pub const MAX_TEXT_CHARS: usize = 1000;
/// A key's reminder comes at most once per this long.
pub const REMINDER_WINDOW: Duration = Duration::from_secs(4 * 3600);
/// A line the timeline has not taken is retried for this long, then given up on.
pub const LINE_RETRY: Duration = Duration::from_secs(24 * 3600);
/// At most this many open keys. A monitor that never sends its `over` cannot grow the file, and a
/// new `fault` is refused with 503 `monitor_store_full` rather than an open key being given up: an
/// open key that is dropped would turn the next `fault` for it into a new alarm the owner has
/// already seen.
pub const MAX_OPEN_KEYS: usize = 500;
/// At most this many lines waiting for the timeline. Full means refused, never evicted: the lines
/// that wait longest are the ones the [`LINE_RETRY`] rule is about.
pub const MAX_PENDING: usize = 200;
/// `Retry-After` of a refused alarm (503 `monitor_store_full`): the monitor's own retries come back
/// later.
pub const RETRY_AFTER: Duration = Duration::from_secs(60);
/// How often the sweeper retries the lines that are not stored yet.
const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// What the monitor posted: `kind`, `key`, `source`, `title`, `text`. Every field is required and
/// nothing else is accepted.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlarmBody {
    /// `fault`, `over`, `reminder` or `test`.
    pub kind: String,
    /// The monitored thing (`nas-disk`).
    pub key: String,
    /// Who posted the alarm (`monitoring`).
    pub source: String,
    pub title: String,
    pub text: String,
}

/// One alarm, as the store keeps it: the alarm's own words and the line the owner is shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Alarm {
    /// The alarm's id: the idempotency of its line in Lucina's timeline.
    pub id: String,
    pub kind: String,
    pub key: String,
    pub source: String,
    pub title: String,
    /// The line as the owner is shown it, the marker ([`shown`]) included.
    pub text: String,
}

impl Alarm {
    /// The same alarm as the call Lucina's server takes.
    fn line(&self) -> secretary_core::client::MonitorLine {
        secretary_core::client::MonitorLine {
            id: self.id.clone(),
            key: self.key.clone(),
            kind: self.kind.clone(),
            source: self.source.clone(),
            title: self.title.clone(),
            text: self.text.clone(),
        }
    }
}

/// One open key: the alarm that opened it, when, and its last reminder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenKey {
    pub alarm: String,
    /// Epoch ms.
    pub since: i64,
    /// Epoch ms of the last reminder; `None`: never.
    pub last_reminder: Option<i64>,
}

/// A line the timeline has not taken yet, and when it was queued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingLine {
    pub alarm: Alarm,
    /// Epoch ms.
    pub queued_at: i64,
}

/// What the route remembers between calls, and across a restart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MonitorState {
    /// Key → the alarm that opened it.
    pub open: BTreeMap<String, OpenKey>,
    /// Oldest first.
    pub pending: Vec<PendingLine>,
}

/// What a pushed alarm does to its key.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Then {
    /// `fault`: the key is open until an `over`.
    Open(String),
    /// `over`: the key is closed.
    Close,
    /// `reminder`: the key stays open, this reminder noted.
    Reminded,
    /// `test`: nothing.
    Nothing,
}

/// What a validated alarm does, before anything is stored or pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Decision {
    /// The key is open and this alarm adds nothing to it.
    Repeat { alarm: String },
    /// `over` or `reminder` for a key that is not open.
    NotOpen,
    /// Show and push.
    Send(Then),
}

/// What an alarm claims on its key: [`Decision`]'s answer, the two caps, and the state the claim
/// writes. The route holds [`Monitor::locked`] across the claim only, so the push and the line that
/// follow happen without it, and [`Monitor::settle`] lets their result put the key back.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Claim {
    /// The key is open and this alarm adds nothing to it.
    Repeat { alarm: String },
    /// `over` or `reminder` for a key that is not open.
    NotOpen,
    /// A cap is full. Nothing is ever evicted, so the alarm is refused and its sender retries.
    Full,
    /// Show and push. The key's state is written already and `before` is what it was, so a push that
    /// failed puts it back.
    Send {
        then: Then,
        before: Option<OpenKey>,
    },
}

fn bad(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "bad_request", message)
}

fn source_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
}

/// Free text: 1 to `max` characters, not blank, and no control character at all. An alarm is data:
/// a control code in it could rewrite what a client shows, and the line is one line.
fn plain(field: &str, s: &str, max: usize) -> Result<(), ApiError> {
    if s.trim().is_empty() || s.chars().count() > max || s.chars().any(char::is_control) {
        return Err(bad(format!(
            "{field}: 1 to {max} characters, no control characters"
        )));
    }
    Ok(())
}

/// Check what the monitor sent; the error names the field.
pub fn validate(body: &AlarmBody) -> Result<(), ApiError> {
    if !secretary_core::validate::ALARM_KINDS.contains(&body.kind.as_str()) {
        return Err(bad(format!(
            "kind: one of {}",
            secretary_core::validate::ALARM_KINDS.join(", ")
        )));
    }
    // The one definition of a valid key, `secretary_core::validate::monitor_key_ok`, which the line
    // write in lucina-server applies too: a key the route takes is a key its line can be written
    // under, `.` and `..` included in neither.
    if !secretary_core::validate::monitor_key_ok(&body.key) {
        return Err(bad(format!(
            "key: 1 to {MAX_KEY_CHARS} characters of a-z, 0-9, '.', '_', ':' and '-', not a dot segment"
        )));
    }
    if body.source.is_empty()
        || body.source.chars().count() > MAX_SOURCE_CHARS
        || !body.source.chars().all(source_char)
    {
        return Err(bad(format!(
            "source: 1 to {MAX_SOURCE_CHARS} characters of a-z, 0-9 and '-'"
        )));
    }
    plain("title", &body.title, MAX_TITLE_CHARS)?;
    plain("text", &body.text, MAX_TEXT_CHARS)?;
    // A fault's `!!!!! ` is its own marker: nothing else may wear it, or the owner cannot tell the
    // two apart on his lock screen.
    if body.kind != "fault" && (body.title.starts_with('!') || body.text.starts_with('!')) {
        return Err(bad("title and text: only a fault's own marker starts with !"));
    }
    Ok(())
}

/// The line as the owner is shown it: a fault's `!!!!! `, a test's `TEST: `, nothing else. The six
/// characters of a marker are what [`MAX_TEXT_CHARS`] leaves room for.
pub fn shown(kind: &str, text: &str) -> String {
    match kind {
        "fault" => format!("!!!!! {text}"),
        "test" => format!("TEST: {text}"),
        _ => text.to_owned(),
    }
}

/// A new alarm's id (`alrm_<13-digit ms><8 hex>`), minted per call. The monitor's sender supplies no
/// id and reuses none: the id is the idempotency of *this* alarm's line, so the sweeper that retries
/// a line Lucina did not take sends the same id and Lucina stores one line.
pub fn new_alarm_id(now: i64) -> String {
    let mut r = [0u8; 4];
    let _ = getrandom::fill(&mut r);
    format!(
        "alrm_{:013}{:02x}{:02x}{:02x}{:02x}",
        now.max(0),
        r[0],
        r[1],
        r[2],
        r[3]
    )
}

fn decide(st: &MonitorState, kind: &str, key: &str, id: &str, now: i64) -> Decision {
    let open = st.open.get(key);
    match kind {
        "fault" => match open {
            // The alarm is already shown: a second one for the same key is nothing new.
            Some(o) => Decision::Repeat {
                alarm: o.alarm.clone(),
            },
            None => Decision::Send(Then::Open(id.to_owned())),
        },
        "over" => match open {
            Some(_) => Decision::Send(Then::Close),
            None => Decision::NotOpen,
        },
        "reminder" => match open {
            None => Decision::NotOpen,
            Some(o)
                if o.last_reminder.is_none_or(|at| now - at >= REMINDER_WINDOW.as_millis() as i64) =>
            {
                Decision::Send(Then::Reminded)
            }
            Some(o) => Decision::Repeat {
                alarm: o.alarm.clone(),
            },
        },
        // A test opens no key and is always shown.
        _ => Decision::Send(Then::Nothing),
    }
}

/// What an alarm does to its key, written inside [`Monitor::claim`]'s one critical section. No cap
/// is checked here: a full one refuses the alarm before this runs, and nothing is ever evicted.
fn apply_then(st: &mut MonitorState, key: &str, then: &Then, now: i64) {
    match then {
        Then::Open(alarm) => {
            st.open.insert(
                key.to_owned(),
                OpenKey {
                    alarm: alarm.clone(),
                    since: now,
                    last_reminder: None,
                },
            );
        }
        Then::Close => {
            st.open.remove(key);
        }
        Then::Reminded => {
            if let Some(o) = st.open.get_mut(key) {
                o.last_reminder = Some(now);
            }
        }
        Then::Nothing => {}
    }
}

pub struct Monitor {
    state: JsonFile<MonitorState>,
    /// One alarm at a time from the decision to the state it writes, or two faults for one key would
    /// both be shown. Held for [`Monitor::claim`] alone: the push and the line in the chat follow
    /// without it, so a slow or hanging push service holds no other alarm back.
    lock: tokio::sync::Mutex<()>,
}

impl Monitor {
    pub fn open(data_dir: &Path) -> Self {
        Self {
            state: JsonFile::open(data_dir, FILE),
            lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Hold the route's lock for one claim.
    pub async fn locked(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.lock.lock().await
    }

    /// What a validated alarm does to its key: [`decide`]'s answer, the two caps and the state
    /// written for it — one read-check-write, under the caller's [`Monitor::locked`].
    fn claim(&self, kind: &str, key: &str, id: &str, now: i64) -> io::Result<Claim> {
        self.state.update(|st| match decide(st, kind, key, id, now) {
            // A cap that is full refuses a new fault rather than giving an open key or a waiting line
            // up: an open key that is dropped would turn the next fault for it into a new alarm the
            // owner has already seen, and the lines that wait longest are the ones [`LINE_RETRY`] is
            // about. The sender retries; an `over` or a `reminder` for a key that is open still works.
            Decision::Send(Then::Open(_))
                if st.open.len() >= MAX_OPEN_KEYS || st.pending.len() >= MAX_PENDING =>
            {
                Claim::Full
            }
            Decision::Send(then) => {
                let before = st.open.get(key).cloned();
                apply_then(st, key, &then, now);
                Claim::Send { then, before }
            }
            Decision::Repeat { alarm } => Claim::Repeat { alarm },
            Decision::NotOpen => Claim::NotOpen,
        })
    }

    /// The push's result settles what [`Monitor::claim`] wrote. `delivered` false — no device was
    /// reached, or the alarm could not be stored at all — puts the key back as the claim found it, so
    /// the sender's retry with the same body shows the alarm once instead of meeting a repeat.
    fn settle(&self, key: &str, before: Option<OpenKey>, delivered: bool) -> io::Result<()> {
        if delivered {
            return Ok(());
        }
        self.state.update(|st| match before {
            Some(was) => {
                st.open.insert(key.to_owned(), was);
            }
            None => {
                st.open.remove(key);
            }
        })
    }

    /// Queue a line the route could not write. `Ok(false)` when [`MAX_PENDING`] lines already wait:
    /// nothing is evicted, so this line is not queued and the caller says so.
    fn queue(&self, alarm: &Alarm, now: i64) -> io::Result<bool> {
        self.state.update(|st| {
            if st.pending.len() >= MAX_PENDING {
                return false;
            }
            st.pending.retain(|p| p.alarm.id != alarm.id);
            st.pending.push(PendingLine {
                alarm: alarm.clone(),
                queued_at: now,
            });
            true
        })
    }

    /// The lines that are still young enough to be retried, oldest first.
    fn due_lines(&self, now: i64) -> Vec<Alarm> {
        self.state.read(|st| {
            st.pending
                .iter()
                .filter(|p| now - p.queued_at < LINE_RETRY.as_millis() as i64)
                .map(|p| p.alarm.clone())
                .collect()
        })
    }

    /// One line is on the timeline: forget it.
    fn drop_line(&self, id: &str) -> io::Result<()> {
        self.state.update(|st| {
            st.pending.retain(|p| p.alarm.id != id);
        })
    }

    /// The lines [`LINE_RETRY`] has passed, dropped: the alarm was pushed and is in the inbox, only
    /// its line in the chat is gone.
    fn age_out(&self, now: i64) -> io::Result<Vec<Alarm>> {
        let limit = LINE_RETRY.as_millis() as i64;
        self.state.update(|st| {
            let mut gone = Vec::new();
            st.pending.retain(|p| {
                let keep = now - p.queued_at < limit;
                if !keep {
                    gone.push(p.alarm.clone());
                }
                keep
            });
            gone
        })
    }
}

pub fn store(data_dir: &Path) -> Arc<Monitor> {
    Arc::new(Monitor::open(data_dir))
}

/// The alarm's line to Lucina's timeline: `true` when it is stored there. `false` when it could not
/// be (no Lucina token, Lucina refused, its timeline took nothing) and the sweeper tries again under
/// the same id. Never an error: a line that is not written does not undo a delivered alarm.
async fn write_line(st: &AppState, alarm: &Alarm) -> bool {
    let Some(client) = st.lucina.as_ref() else {
        tracing::warn!(id = %alarm.id, "no Lucina token: the alarm's line waits for one");
        return false;
    };
    match client.monitor_line(&alarm.line()).await {
        Ok(stored) => stored.stored,
        Err(e) => {
            // The alarm's own words are never logged: only its id and its key.
            tracing::warn!(
                id = %alarm.id,
                key = %alarm.key,
                error = %e,
                "the alarm's line is not on the timeline yet"
            );
            false
        }
    }
}

/// 200: the key is open and this alarm adds nothing to it.
fn repeat(alarm: &str) -> (StatusCode, Json<Value>) {
    (StatusCode::OK, Json(json!({"status": "repeat", "id": alarm})))
}

/// 502: no device could be reached, so the alarm is not kept. The specification's own shape — the
/// two top-level fields a sender reads and nothing else. [`ApiError`]'s house shape nests the code
/// under `error`, which leaves it nowhere to put the id beside it, and this route's caller is a
/// machine that matches on `error` and `id`.
fn push_failed(id: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({"error": "push_failed", "id": id})),
    )
}

/// 503: [`MAX_OPEN_KEYS`] or [`MAX_PENDING`] is full and nothing is evicted, so a new fault is
/// refused and told when to come again. An `over` or a `reminder` for a key that is open is not
/// refused ([`Monitor::claim`]).
fn store_full() -> ApiError {
    let mut e = ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "monitor_store_full",
        "the monitor's store is full: the alarm is not shown, try again later",
    );
    e.retry_after = Some(RETRY_AFTER.as_secs());
    e
}

/// A push that reached nobody puts the key back as the claim found it, so the monitor's retry with
/// the same body shows the alarm once.
fn settle_back(st: &AppState, key: &str, before: Option<OpenKey>, id: &str) {
    if let Err(e) = st.monitor.settle(key, before, false) {
        tracing::warn!(id = %id, error = %e, "cannot put the alarm's key state back");
    }
}

/// `POST /v1/monitor/alarm`, behind [`crate::service::require_monitor`].
async fn alarm(
    State(st): State<AppState>,
    JsonBody(body): JsonBody<AlarmBody>,
) -> Result<Response, ApiError> {
    validate(&body)?;
    let now = model::now_ms();
    let id = new_alarm_id(now);
    // The decision and the state it writes are one critical section, and the lock is released before
    // the push: two calls for one key still produce one notification, and a slow push service holds
    // no other alarm back.
    let before = {
        let _hold = st.monitor.locked().await;
        match st.monitor.claim(&body.kind, &body.key, &id, now) {
            Ok(Claim::Repeat { alarm }) => return Ok(repeat(&alarm).into_response()),
            Ok(Claim::NotOpen) => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "not_open",
                    format!("{}: no open alarm for this {}", body.key, body.kind),
                ))
            }
            Ok(Claim::Send { before, .. }) => before,
            Ok(Claim::Full) => return Err(store_full()),
            Err(e) => {
                tracing::warn!(id = %id, error = %e, "cannot read the alarm's key state");
                return Err(ApiError::internal("cannot store the alarm"));
            }
        }
    };
    let shown_text = shown(&body.kind, &body.text);
    let delivered = match st
        .notify
        .publish_alarm(NewNotification {
            category: Some(Category::System),
            title: Some(body.title.clone()),
            body: shown_text.clone(),
            dedup_key: Some(format!("monitor:{id}")),
            // So the apps can style the notification; the line in the chat carries the same mark.
            data: Some(json!({
                "monitor": true,
                "kind": body.kind.clone(),
                "source": body.source.clone(),
            })),
            ..Default::default()
        })
        .await
    {
        Ok(delivered) => delivered,
        Err(e) => {
            tracing::warn!(id = %id, error = %e, "cannot store the alarm");
            // The claim wrote the key's state before the push, so put it back: a retry must not meet
            // a repeat of an alarm nobody saw.
            settle_back(&st, &body.key, before, &id);
            return Err(ApiError::internal("cannot store the alarm"));
        }
    };
    if !delivered {
        // Nothing is kept, so the monitor's retry with the same body shows the alarm once.
        settle_back(&st, &body.key, before, &id);
        return Ok(push_failed(&id).into_response());
    }
    let record = Alarm {
        id: id.clone(),
        kind: body.kind.clone(),
        key: body.key.clone(),
        source: body.source.clone(),
        title: body.title.clone(),
        text: shown_text,
    };
    // The line in the chat: stored once per id, retried by the sweeper until it is. The key's state is
    // already written by the claim, so nothing here can undo a delivered alarm.
    let stored = write_line(&st, &record).await;
    let line = if stored {
        "stored"
    } else {
        match st.monitor.queue(&record, now) {
            Ok(true) => "pending",
            // [`MAX_PENDING`] lines already wait and none is evicted: the owner got the alarm by push,
            // but this line in the chat is not retried. Only the id and the key are logged.
            Ok(false) => {
                tracing::warn!(
                    id = %record.id,
                    key = %record.key,
                    "the alarm's line has no room in the pending list and is not retried"
                );
                "pending"
            }
            Err(e) => {
                tracing::warn!(id = %record.id, error = %e, "cannot queue the alarm's line");
                "pending"
            }
        }
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({"status": "sent", "id": id, "line": line})),
    )
        .into_response())
}

/// Behind [`crate::service::require_monitor`]: the monitor token alone.
pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/v1/monitor/alarm",
            post(alarm).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route_layer(middleware::from_fn_with_state(
            state,
            crate::service::require_monitor,
        ))
}

/// Retry the lines the timeline has not taken, every [`SWEEP_EVERY`], until they are stored or
/// [`LINE_RETRY`] has passed.
pub fn spawn_sweeper(st: &AppState) {
    tokio::spawn(sweep_loop(st.clone(), SWEEP_EVERY));
}

/// The loop behind [`spawn_sweeper`], with the interval given: a test runs it with a short one and
/// ends it with the server's shutdown ([`crate::AppState::begin_shutdown`]).
async fn sweep_loop(st: AppState, every: Duration) {
    let mut shutdown = st.shutdown.subscribe();
    let mut interval = tokio::time::interval(every);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => sweep_once(&st).await,
            () = crate::notify::stopped(&mut shutdown) => break,
        }
    }
}

/// One sweep: every line that is due and still young is written again under the same id — Lucina
/// stores one line per id, and the route may be writing this one at the same moment — and the lines
/// [`LINE_RETRY`] has passed are dropped.
async fn sweep_once(st: &AppState) {
    let now = model::now_ms();
    for record in st.monitor.due_lines(now) {
        if write_line(st, &record).await {
            if let Err(e) = st.monitor.drop_line(&record.id) {
                tracing::warn!(id = %record.id, error = %e, "cannot forget the alarm's line");
            }
        }
    }
    match st.monitor.age_out(now) {
        Ok(gone) => {
            for record in gone {
                tracing::warn!(
                    id = %record.id,
                    key = %record.key,
                    "the alarm's line never reached the chat"
                );
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "cannot drop the alarm's lines that are too old");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::notify::push;
    use crate::notify::settings::DevicePrefs;
    use crate::service::{self, ServiceToken, MONITOR_PREFIX};
    use axum::body::{to_bytes, Body};
    use axum::http::{header, HeaderMap, Request};
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use p256::elliptic_curve::sec1::ToEncodedPoint;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tower::ServiceExt;

    const NOW: i64 = 1_800_000_000_000;

    fn body() -> AlarmBody {
        AlarmBody {
            kind: "fault".into(),
            key: "nas-disk".into(),
            source: "monitoring".into(),
            title: "NAS disk almost full".into(),
            text: "/var on nas is at 94 percent".into(),
        }
    }

    fn record(id: &str) -> Alarm {
        Alarm {
            id: id.into(),
            kind: "fault".into(),
            key: "nas-disk".into(),
            source: "monitoring".into(),
            title: "NAS disk almost full".into(),
            text: "!!!!! /var on nas is at 94 percent".into(),
        }
    }

    fn open_key(alarm: &str, since: i64, last_reminder: Option<i64>) -> OpenKey {
        OpenKey {
            alarm: alarm.into(),
            since,
            last_reminder,
        }
    }

    fn opened(alarm: &str) -> MonitorState {
        let mut st = MonitorState::default();
        st.open.insert("nas-disk".into(), open_key(alarm, NOW, None));
        st
    }

    #[test]
    fn the_body_is_five_fields_and_nothing_else() {
        let b: AlarmBody = serde_json::from_value(json!({
            "kind": "fault",
            "key": "nas-disk",
            "source": "monitoring",
            "title": "NAS disk almost full",
            "text": "/var on nas is at 94 percent",
        }))
        .unwrap();
        assert_eq!(b, body());
        // A missing field and an unknown one are both refused.
        assert!(serde_json::from_value::<AlarmBody>(json!({"kind": "test"})).is_err());
        let mut extra = json!({"kind": "test", "key": "k", "source": "s", "title": "t", "text": "x"});
        extra["card"] = json!({"buttons": []});
        assert!(serde_json::from_value::<AlarmBody>(extra).is_err());
        // The keys are the words the monitor posts, not camelCase names of their own.
        assert!(serde_json::from_value::<AlarmBody>(json!({
            "kind": "test", "key": "k", "source": "s", "title": "t", "text": "x", "alarmId": "a",
        }))
        .is_err());
    }

    #[test]
    fn every_field_is_checked_and_named() {
        assert!(validate(&body()).is_ok());
        let refused = [
            AlarmBody {
                kind: "panic".into(),
                ..body()
            },
            AlarmBody {
                kind: String::new(),
                ..body()
            },
            AlarmBody {
                key: "NAS Disk".into(),
                ..body()
            },
            AlarmBody {
                key: "nas/disk".into(),
                ..body()
            },
            // A dot segment: the line write always refused it, so such a key could never be retried.
            AlarmBody {
                key: ".".into(),
                ..body()
            },
            AlarmBody {
                key: "..".into(),
                ..body()
            },
            AlarmBody {
                key: String::new(),
                ..body()
            },
            AlarmBody {
                key: "k".repeat(MAX_KEY_CHARS + 1),
                ..body()
            },
            AlarmBody {
                source: "monitoring app".into(),
                ..body()
            },
            AlarmBody {
                source: "monitoring_app".into(),
                ..body()
            },
            AlarmBody {
                source: "s".repeat(MAX_SOURCE_CHARS + 1),
                ..body()
            },
            AlarmBody {
                title: "   ".into(),
                ..body()
            },
            AlarmBody {
                title: "t".repeat(MAX_TITLE_CHARS + 1),
                ..body()
            },
            AlarmBody {
                title: "line\u{7}break".into(),
                ..body()
            },
            AlarmBody {
                text: String::new(),
                ..body()
            },
            AlarmBody {
                text: "x".repeat(MAX_TEXT_CHARS + 1),
                ..body()
            },
            AlarmBody {
                text: "tab\tbreak".into(),
                ..body()
            },
        ];
        for b in refused {
            let e = validate(&b).unwrap_err();
            assert_eq!(e.status, StatusCode::BAD_REQUEST);
            assert_eq!(e.code, "bad_request");
        }
        // The error names the field it refused.
        assert!(validate(&AlarmBody { key: "NAS".into(), ..body() })
            .unwrap_err()
            .message
            .starts_with("key"));
        assert!(validate(&AlarmBody { kind: "panic".into(), ..body() })
            .unwrap_err()
            .message
            .starts_with("kind"));
        assert!(validate(&AlarmBody { source: "S".into(), ..body() })
            .unwrap_err()
            .message
            .starts_with("source"));
        assert!(validate(&AlarmBody { title: String::new(), ..body() })
            .unwrap_err()
            .message
            .starts_with("title"));
        assert!(validate(&AlarmBody { text: String::new(), ..body() })
            .unwrap_err()
            .message
            .starts_with("text"));
    }

    #[test]
    fn only_a_fault_wears_the_marker() {
        for kind in ["over", "reminder", "test"] {
            assert!(validate(&AlarmBody {
                kind: kind.into(),
                title: "!loud".into(),
                ..body()
            })
            .is_err());
            assert!(validate(&AlarmBody {
                kind: kind.into(),
                text: "!loud".into(),
                ..body()
            })
            .is_err());
            // A fault may carry one in its own words; the route adds its marker anyway.
            assert!(validate(&AlarmBody {
                kind: "fault".into(),
                text: "!loud".into(),
                ..body()
            })
            .is_ok());
        }
    }

    #[test]
    fn the_line_carries_the_markers_and_nothing_else() {
        assert_eq!(shown("fault", "disk full"), "!!!!! disk full");
        assert_eq!(shown("test", "monitor at work"), "TEST: monitor at work");
        assert_eq!(shown("over", "disk back to 61 percent"), "disk back to 61 percent");
        assert_eq!(shown("reminder", "the disk is still full"), "the disk is still full");
        // Six characters of marker on top of the alarm's own text: what both ends of the call allow.
        assert_eq!(
            shown("fault", &"x".repeat(MAX_TEXT_CHARS)).chars().count(),
            MAX_TEXT_CHARS + 6
        );
    }

    #[test]
    fn a_fault_opens_its_key_and_a_second_one_is_a_repeat() {
        let st = MonitorState::default();
        assert_eq!(
            decide(&st, "fault", "nas-disk", "alrm_a", NOW),
            Decision::Send(Then::Open("alrm_a".into()))
        );
        let st = opened("alrm_a");
        assert_eq!(
            decide(&st, "fault", "nas-disk", "alrm_b", NOW + 1000),
            Decision::Repeat {
                alarm: "alrm_a".into()
            }
        );
        // Another key is another alarm.
        assert_eq!(
            decide(&st, "fault", "other-disk", "alrm_b", NOW + 1000),
            Decision::Send(Then::Open("alrm_b".into()))
        );
    }

    #[test]
    fn an_over_closes_its_key_and_a_second_one_is_not_open() {
        let st = MonitorState::default();
        assert_eq!(decide(&st, "over", "nas-disk", "alrm_b", NOW), Decision::NotOpen);
        assert_eq!(decide(&st, "reminder", "nas-disk", "alrm_b", NOW), Decision::NotOpen);
        let st = opened("alrm_a");
        assert_eq!(
            decide(&st, "over", "nas-disk", "alrm_b", NOW + 1000),
            Decision::Send(Then::Close)
        );
    }

    #[test]
    fn a_reminder_comes_once_in_four_hours() {
        let st = opened("alrm_a");
        assert_eq!(
            decide(&st, "reminder", "nas-disk", "alrm_r", NOW),
            Decision::Send(Then::Reminded)
        );
        let window = REMINDER_WINDOW.as_millis() as i64;
        let st = {
            let mut st = opened("alrm_a");
            st.open.get_mut("nas-disk").unwrap().last_reminder = Some(NOW);
            st
        };
        assert_eq!(
            decide(&st, "reminder", "nas-disk", "alrm_r", NOW + window - 1),
            Decision::Repeat {
                alarm: "alrm_a".into()
            }
        );
        assert_eq!(
            decide(&st, "reminder", "nas-disk", "alrm_r", NOW + window),
            Decision::Send(Then::Reminded)
        );
    }

    #[test]
    fn a_test_opens_no_key_and_is_always_shown() {
        let st = MonitorState::default();
        assert_eq!(
            decide(&st, "test", "nas-disk", "alrm_t", NOW),
            Decision::Send(Then::Nothing)
        );
        let st = opened("alrm_a");
        assert_eq!(
            decide(&st, "test", "nas-disk", "alrm_t", NOW + 1),
            Decision::Send(Then::Nothing)
        );
    }

    #[test]
    fn the_open_keys_and_the_lines_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let m = Monitor::open(dir.path());
        assert_eq!(
            m.claim("fault", "nas-disk", "alrm_a", NOW).unwrap(),
            Claim::Send {
                then: Then::Open("alrm_a".into()),
                before: None,
            }
        );
        assert_eq!(
            m.claim("reminder", "nas-disk", "alrm_r", NOW + 1000).unwrap(),
            Claim::Send {
                then: Then::Reminded,
                before: Some(open_key("alrm_a", NOW, None)),
            }
        );
        assert!(m.queue(&record("alrm_a"), NOW).unwrap());
        assert!(dir.path().join(FILE).exists());

        let again = Monitor::open(dir.path());
        assert_eq!(
            again.claim("fault", "nas-disk", "alrm_b", NOW + 2000).unwrap(),
            Claim::Repeat {
                alarm: "alrm_a".into()
            }
        );
        assert_eq!(
            again.claim("reminder", "nas-disk", "alrm_r", NOW + 2000).unwrap(),
            Claim::Repeat {
                alarm: "alrm_a".into()
            }
        );
        assert_eq!(again.due_lines(NOW + 2000), vec![record("alrm_a")]);

        assert_eq!(
            again.claim("over", "nas-disk", "alrm_o", NOW + 3000).unwrap(),
            Claim::Send {
                then: Then::Close,
                before: Some(open_key("alrm_a", NOW, Some(NOW + 1000))),
            }
        );
        let last = Monitor::open(dir.path());
        assert!(last.state.read(|s| s.open.is_empty()));
        assert_eq!(
            last.claim("over", "nas-disk", "alrm_x", NOW + 4000).unwrap(),
            Claim::NotOpen
        );
    }

    #[test]
    fn a_push_that_reached_nobody_puts_the_key_back() {
        let dir = tempfile::tempdir().unwrap();
        let m = Monitor::open(dir.path());
        let claimed = m.claim("fault", "nas-disk", "alrm_a", NOW).unwrap();
        assert!(matches!(claimed, Claim::Send { before: None, .. }));
        let before = match claimed {
            Claim::Send { before, .. } => before,
            _ => unreachable!(),
        };
        assert!(m.state.read(|s| s.open.contains_key("nas-disk")));
        m.settle("nas-disk", before, false).unwrap();
        assert!(m.state.read(|s| s.open.is_empty()));
        // The sender retries the same body and it is not a repeat any more.
        assert!(matches!(
            m.claim("fault", "nas-disk", "alrm_a", NOW + 1).unwrap(),
            Claim::Send { before: None, .. }
        ));
        // A delivered alarm keeps what the claim wrote.
        m.settle("nas-disk", None, true).unwrap();
        assert!(m.state.read(|s| s.open.contains_key("nas-disk")));
    }

    #[test]
    fn a_pending_line_is_retried_until_it_is_stored_and_then_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let m = Monitor::open(dir.path());
        assert!(m.queue(&record("alrm_a"), NOW).unwrap());
        assert_eq!(m.due_lines(NOW + 1000), vec![record("alrm_a")]);
        m.drop_line("alrm_a").unwrap();
        assert!(m.due_lines(NOW + 1000).is_empty());
        // Dropping a line that is not there is not an error.
        m.drop_line("alrm_gone").unwrap();

        // Not stored for a day: dropped, and the alarm itself is not undone.
        let after = NOW + LINE_RETRY.as_millis() as i64;
        assert!(m.queue(&record("alrm_b"), NOW).unwrap());
        assert!(m.due_lines(after).is_empty());
        assert_eq!(m.age_out(after).unwrap(), vec![record("alrm_b")]);
        assert!(m.state.read(|s| s.pending.is_empty()));
    }

    #[test]
    fn nothing_is_ever_given_up_when_a_cap_is_full() {
        let dir = tempfile::tempdir().unwrap();
        let m = Monitor::open(dir.path());
        for i in 0..MAX_OPEN_KEYS {
            assert!(
                matches!(
                    m.claim("fault", &format!("key-{i}"), &format!("alrm_{i}"), NOW + i as i64)
                        .unwrap(),
                    Claim::Send { before: None, .. }
                ),
                "key-{i}"
            );
        }
        assert_eq!(m.state.read(|s| s.open.len()), MAX_OPEN_KEYS);
        assert!(m.state.read(|s| s.open.contains_key("key-0")));
        // The table is full: a new fault is refused, and no open key is given up for it.
        assert_eq!(
            m.claim("fault", "one-more", "alrm_more", NOW).unwrap(),
            Claim::Full
        );
        assert_eq!(m.state.read(|s| s.open.len()), MAX_OPEN_KEYS);
        assert!(m.state.read(|s| s.open.contains_key("key-0")));
        // An `over` for a key that is open is not a new alarm, so the cap does not refuse it.
        assert!(matches!(
            m.claim("over", "key-0", "alrm_over", NOW).unwrap(),
            Claim::Send { .. }
        ));

        for i in 0..MAX_PENDING {
            assert!(m.queue(&record(&format!("alrm_{i}")), NOW).unwrap());
        }
        // The list is full: the line is refused, and the one that has waited longest stays first.
        assert!(!m.queue(&record("alrm_too_late"), NOW).unwrap());
        assert_eq!(m.state.read(|s| s.pending.len()), MAX_PENDING);
        assert_eq!(m.state.read(|s| s.pending[0].alarm.id.clone()), "alrm_0");
    }

    #[test]
    fn a_monitor_line_on_the_timeline_makes_no_notification_of_its_own() {
        // The line as lucina-server stores it (`meta.kind: "monitor"`), five seconds after it was
        // written: fresh, so the only reason it makes no notification is its marker.
        let item: secretary_core::models::TimelineItem = serde_json::from_value(json!({
            "id": "t1",
            "ts": "2026-10-22T07:30:00.000Z",
            "channel": "other",
            "role": "lucina",
            "text": "NAS disk almost full\n!!!!! /var on nas is at 94 percent",
            "meta": {"kind": "monitor", "source": "monitoring"},
        }))
        .unwrap();
        let now = 1_792_654_200_000 + 5000;
        assert!(crate::notify::ingest::classify(&item, now, 6 * 3600_000).is_none());
        // The same line without its marker is a message like any other.
        let mut unmarked = item;
        unmarked.meta = Some(json!({"source": "monitoring"}));
        assert!(crate::notify::ingest::classify(&unmarked, now, 6 * 3600_000).is_some());
    }

    // -- the route ---------------------------------------------------------------

    #[derive(Clone, Default)]
    struct Mocks {
        pushes: Arc<AtomicUsize>,
        lines: Arc<AtomicUsize>,
        /// What Lucina's timeline answers for `stored`. A derived `Default` is `false`, so [`rig`]
        /// starts it `true` and a test that wants the line not taken sets it `false`.
        takes: Arc<AtomicBool>,
        bodies: Arc<Mutex<Vec<Value>>>,
    }

    async fn take_push(State(m): State<Mocks>) -> StatusCode {
        m.pushes.fetch_add(1, Ordering::Relaxed);
        StatusCode::CREATED
    }

    async fn take_line(State(m): State<Mocks>, Json(b): Json<Value>) -> Json<Value> {
        m.lines.fetch_add(1, Ordering::Relaxed);
        m.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(b.clone());
        Json(json!({
            "ok": true,
            "data": {"id": b["id"].clone(), "stored": m.takes.load(Ordering::Relaxed)},
        }))
    }

    /// A mock service on the loopback interface: answers 201 to everything and counts.
    async fn mock(router: Router<Mocks>, mocks: Mocks) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router.with_state(mocks)).await.unwrap()
        });
        format!("http://{addr}")
    }

    struct Rig {
        st: AppState,
        mocks: Mocks,
        /// The monitor's own token, made up here.
        monitor_token: String,
        service_token: String,
        push_base: String,
        _dir: tempfile::TempDir,
    }

    /// A server with a monitor token (or none, `None`: the setting is unset), a mock push service
    /// and a mock Lucina.
    async fn rig(monitor: Option<String>) -> Rig {
        let mocks = Mocks::default();
        // Lucina's timeline takes the line, unless a test says it does not.
        mocks.takes.store(true, Ordering::Relaxed);
        let push_base = mock(Router::new().fallback(post(take_push)), mocks.clone()).await;
        let lucina = mock(
            Router::new().route("/api/secretary/monitor/line", post(take_line)),
            mocks.clone(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::new(lucina, Some("lucina-secret".into()));
        cfg.data_dir = dir.path().join("state");
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        cfg.notify.ingest = false;
        cfg.notify.push.allow_http = true;
        cfg.notify.push.hosts = vec!["127.0.0.1".into()];
        cfg.notify.push.retry_delays = vec![];
        cfg.monitor_token = monitor
            .as_deref()
            .map(|t| ServiceToken::from_prefixed(t, MONITOR_PREFIX).unwrap());
        let service_token = service::generate().unwrap();
        cfg.service_token = Some(ServiceToken::from_secret(&service_token).unwrap());
        let st = AppState::new(&cfg).unwrap();
        Rig {
            st,
            mocks,
            monitor_token: monitor.unwrap_or_else(monitor_token),
            service_token,
            push_base,
            _dir: dir,
        }
    }

    /// One registered device: a Web Push subscription of `device` at the mock push service.
    fn subscribe(r: &Rig, device: &str, seed: u8) {
        let secret = p256::SecretKey::from_slice(&[seed; 32]).unwrap();
        let sub = push::Subscription {
            id: format!("ps_{device}"),
            kind: push::Kind::Webpush,
            device_id: device.into(),
            device_name: device.into(),
            label: "iPhone · Safari".into(),
            endpoint: format!("{}/push/{device}", r.push_base),
            p256dh: URL_SAFE_NO_PAD.encode(
                secret.public_key().to_encoded_point(false).as_bytes(),
            ),
            auth: URL_SAFE_NO_PAD.encode([seed; 16]),
            lang: Some("en".into()),
            created_at: model::now_ms(),
            last_success_at: None,
            failures: 0,
            last_error: None,
        };
        r.st.notify.pusher.subs.update(|v| v.push(sub)).unwrap();
    }

    fn fault() -> Value {
        json!({
            "kind": "fault",
            "key": "nas-disk",
            "source": "monitoring",
            "title": "NAS disk almost full",
            "text": "/var on nas is at 94 percent",
        })
    }

    async fn ask(st: &AppState, token: &str, body: Value) -> (u16, Value, HeaderMap) {
        let req = Request::builder()
            .method("POST")
            .uri("/v1/monitor/alarm")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = crate::app(st.clone()).oneshot(req).await.unwrap();
        let (status, headers) = (resp.status().as_u16(), resp.headers().clone());
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            headers,
        )
    }

    fn inbox(r: &Rig) -> Vec<crate::notify::Notification> {
        r.st.notify.inbox.page(None, 10, false).items
    }

    #[tokio::test]
    async fn an_alarm_is_pushed_and_answered_with_the_line_it_asks_for() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert_eq!(out["line"], json!("stored"));
        let id = out["id"].as_str().unwrap().to_owned();
        assert!(id.starts_with("alrm_"), "{id}");

        // One push to the one device, one line asked for, in the alarm's own words.
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 1);
        let asked = r.mocks.bodies.lock().unwrap()[0].clone();
        assert_eq!(asked["id"], json!(id.clone()));
        assert_eq!(asked["kind"], json!("fault"));
        assert_eq!(asked["key"], json!("nas-disk"));
        assert_eq!(asked["source"], json!("monitoring"));
        assert_eq!(asked["title"], json!("NAS disk almost full"));
        assert_eq!(asked["text"], json!("!!!!! /var on nas is at 94 percent"));

        // The alarm is in the inbox as a system notification, marked so the apps can style it.
        let items = inbox(&r);
        assert_eq!(items.len(), 1);
        let n = &items[0];
        assert_eq!(n.category, Category::System);
        assert_eq!(n.title.as_deref(), Some("NAS disk almost full"));
        assert_eq!(n.body, "!!!!! /var on nas is at 94 percent");
        assert_eq!(n.route, "/");
        assert_eq!(n.dedup_key.as_deref(), Some(format!("monitor:{id}").as_str()));
        let data = n.data.as_ref().unwrap();
        assert_eq!(data["monitor"], json!(true));
        assert_eq!(data["kind"], json!("fault"));
        assert_eq!(data["source"], json!("monitoring"));

        // The key is open, so a second fault is a repeat: nothing pushed, no line.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 200);
        assert_eq!(out, json!({"status": "repeat", "id": id.clone()}));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 1);
        assert_eq!(inbox(&r).len(), 1);

        // An `over` closes the key and is shown once more.
        let (status, out, _) = ask(
            &r.st,
            &r.monitor_token,
            json!({"kind": "over", "key": "nas-disk", "source": "monitoring",
                   "title": "NAS disk back to 61 percent", "text": "the alarm is over"}),
        )
        .await;
        assert_eq!(status, 201);
        assert_eq!(out["line"], json!("stored"));
        assert_ne!(out["id"], json!(id), "another alarm, another id");
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);
        assert_eq!(inbox(&r).len(), 2);
        assert!(r.st.monitor.state.read(|s| s.open.is_empty()));
        // And after it, neither a `reminder` nor an `over` is open.
        let (status, _, _) = ask(
            &r.st,
            &r.monitor_token,
            json!({"kind": "reminder", "key": "nas-disk", "source": "monitoring",
                   "title": "still full", "text": "the disk is still full"}),
        )
        .await;
        assert_eq!(status, 409);
    }

    #[tokio::test]
    async fn a_reminder_comes_once_in_four_hours_and_needs_an_open_key() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        let reminder = || {
            json!({
                "kind": "reminder", "key": "nas-disk", "source": "monitoring",
                "title": "NAS disk almost full", "text": "still at 94 percent",
            })
        };
        // No key open yet.
        let (status, _, _) = ask(&r.st, &r.monitor_token, reminder()).await;
        assert_eq!(status, 409);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        let opened = out["id"].clone();
        let (status, out, _) = ask(&r.st, &r.monitor_token, reminder()).await;
        assert_eq!(status, 201);
        assert_eq!(out["line"], json!("stored"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);
        assert_eq!(inbox(&r).len(), 2);
        // The reminder carries no marker of its own.
        let asked = r.mocks.bodies.lock().unwrap()[1].clone();
        assert_eq!(asked["text"], json!("still at 94 percent"));
        assert_eq!(asked["kind"], json!("reminder"));
        // Another one right away is a repeat of the open alarm.
        let (status, out, _) = ask(&r.st, &r.monitor_token, reminder()).await;
        assert_eq!(status, 200);
        assert_eq!(out["id"], opened);
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);
        assert_eq!(inbox(&r).len(), 2);
        // Four hours on, it comes again.
        let window = REMINDER_WINDOW.as_millis() as i64;
        r.st
            .monitor
            .state
            .update(|s| {
                s.open.get_mut("nas-disk").unwrap().last_reminder =
                    Some(model::now_ms() - window - 1000);
            })
            .unwrap();
        let (status, _, _) = ask(&r.st, &r.monitor_token, reminder()).await;
        assert_eq!(status, 201);
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 3);
        assert_eq!(inbox(&r).len(), 3);
    }

    #[tokio::test]
    async fn a_test_never_opens_a_key() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        let test = || {
            json!({
                "kind": "test", "key": "nas-disk", "source": "monitoring",
                "title": "monitor at work", "text": "this is a test",
            })
        };
        let (status, out, _) = ask(&r.st, &r.monitor_token, test()).await;
        assert_eq!(status, 201);
        assert_eq!(out["line"], json!("stored"));
        let first = out["id"].clone();
        let asked = r.mocks.bodies.lock().unwrap()[0].clone();
        assert_eq!(asked["text"], json!("TEST: this is a test"));
        assert!(r.st.monitor.state.read(|s| s.open.is_empty()));
        assert_eq!(inbox(&r).len(), 1);
        // A test opens nothing, so a reminder for that key is not open.
        let (status, _, _) = ask(
            &r.st,
            &r.monitor_token,
            json!({"kind": "reminder", "key": "nas-disk", "source": "monitoring",
                   "title": "still full", "text": "the disk is still full"}),
        )
        .await;
        assert_eq!(status, 409);
        // And a second test is shown again: it opens no key, so it is never a repeat.
        let (status, out, _) = ask(&r.st, &r.monitor_token, test()).await;
        assert_eq!(status, 201);
        assert_ne!(out["id"], first, "another test, another alarm");
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);
        assert_eq!(inbox(&r).len(), 2);
    }

    #[tokio::test]
    async fn a_failed_push_keeps_nothing_and_a_retry_shows_the_alarm_once() {
        let r = rig(Some(monitor_token())).await;
        // No device registered: the push reaches nobody.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 502);
        let id = out["id"].as_str().unwrap().to_owned();
        assert!(id.starts_with("alrm_"), "{id}");
        // The specification's own shape: the two top-level fields a sender reads, and nothing else.
        assert_eq!(out["error"], json!("push_failed"));
        assert_eq!(out.as_object().map(|o| o.len()), Some(2));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 0);
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 0);
        // Nothing is kept: no inbox entry, no open key, no queued line.
        assert!(inbox(&r).is_empty());
        assert!(r
            .st
            .monitor
            .state
            .read(|s| s.open.is_empty() && s.pending.is_empty()));

        // The monitor's retry with the same body tries again and shows one alarm.
        subscribe(&r, "dev_phone", 7);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert_eq!(out["line"], json!("stored"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 1);
        assert_eq!(inbox(&r).len(), 1);
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 1);
        // The line asked for is the retry's own alarm.
        assert_eq!(r.mocks.bodies.lock().unwrap()[0]["id"], out["id"]);
    }

    #[tokio::test]
    async fn a_line_lucina_does_not_take_is_answered_pending_and_sent_again() {
        let r = rig(Some(monitor_token())).await;
        r.mocks.takes.store(false, Ordering::Relaxed);
        subscribe(&r, "dev_phone", 7);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        // The alarm was delivered, so it is answered as sent; only its line waits.
        assert_eq!(status, 201);
        assert_eq!(out["line"], json!("pending"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert_eq!(inbox(&r).len(), 1);
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 1);
        // Queued under the same id, so a retry never doubles the line.
        let pending = r.st.monitor.state.read(|s| s.pending.clone());
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].alarm.id, out["id"].as_str().unwrap());

        // The sweeper sends it again once Lucina takes it.
        r.mocks.takes.store(true, Ordering::Relaxed);
        let again = r.st.monitor.due_lines(model::now_ms());
        assert_eq!(again.len(), 1);
        assert!(write_line(&r.st, &again[0]).await);
        r.st.monitor.drop_line(&again[0].id).unwrap();
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 2);
        assert!(r.st.monitor.state.read(|s| s.pending.is_empty()));
        // A second fault for the same key is still a repeat: the line was not doubled.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 200);
        assert_eq!(out["id"], json!(pending[0].alarm.id.clone()));
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn two_calls_for_one_key_at_once_are_one_alarm() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        // Both calls are in flight together: the claim decides under the lock and the push follows
        // without it, so neither one can show the alarm twice.
        let (a, b) = tokio::join!(
            ask(&r.st, &r.monitor_token, fault()),
            ask(&r.st, &r.monitor_token, fault())
        );
        let mut statuses = [a.0, b.0];
        statuses.sort_unstable();
        assert_eq!(statuses, [200, 201], "one shows the alarm, the other is a repeat");
        let (shown, repeat) = if a.0 == 201 { (&a.1, &b.1) } else { (&b.1, &a.1) };
        let id = shown["id"].as_str().unwrap().to_owned();
        assert!(id.starts_with("alrm_"), "{id}");
        assert_eq!(shown["line"], json!("stored"));
        assert_eq!(repeat["status"], json!("repeat"));
        assert_eq!(repeat["id"], json!(id), "the repeat names the alarm that was shown");
        // One push, one line, one inbox entry, one open key.
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 1);
        assert_eq!(inbox(&r).len(), 1);
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 1);
        assert_eq!(r.mocks.bodies.lock().unwrap()[0]["id"], json!(id));
    }

    /// Fill the store's open-key table to [`MAX_OPEN_KEYS`], so a new `fault` has no room.
    fn fill_open_keys(r: &Rig) {
        r.st.monitor.state.update(|s| {
            for i in 0..MAX_OPEN_KEYS {
                s.open.insert(
                    format!("key-{i}"),
                    open_key(&format!("alrm_{i}"), model::now_ms(), None),
                );
            }
        })
        .unwrap();
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), MAX_OPEN_KEYS);
    }

    fn kind_body(kind: &str, key: &str) -> Value {
        json!({
            "kind": kind, "key": key, "source": "monitoring",
            "title": "NAS disk almost full", "text": "the disk is at 94 percent",
        })
    }

    #[tokio::test]
    async fn a_full_open_key_table_refuses_a_new_fault_and_not_an_over() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        fill_open_keys(&r);
        // A fault for a key that is not open needs an open key the table has no room for: nothing is
        // evicted, so it is refused and told when to come again.
        let (status, out, headers) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 503);
        assert_eq!(out["error"]["code"], json!("monitor_store_full"));
        let retry = headers
            .get(header::RETRY_AFTER)
            .map(|v| v.to_str().unwrap().to_owned());
        assert_eq!(retry.as_deref(), Some(RETRY_AFTER.as_secs().to_string().as_str()));
        // Nothing was pushed, nothing stored, and every open key is still there.
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 0);
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 0);
        assert!(inbox(&r).is_empty());
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), MAX_OPEN_KEYS);
        assert!(r.st.monitor.state.read(|s| s.open.contains_key("key-0")));

        // An `over` and a `reminder` for a key that is open are not a new alarm: they go through.
        let (status, out, _) = ask(&r.st, &r.monitor_token, kind_body("reminder", "key-1")).await;
        assert_eq!(status, 201);
        assert_eq!(out["line"], json!("stored"));
        let (status, out, _) = ask(&r.st, &r.monitor_token, kind_body("over", "key-0")).await;
        assert_eq!(status, 201);
        assert_eq!(out["line"], json!("stored"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), MAX_OPEN_KEYS - 1);
        // With one free slot the refused fault is shown.
        let (status, _, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
    }

    #[tokio::test]
    async fn a_full_pending_list_refuses_a_new_fault_and_keeps_the_lines_that_wait() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        r.st.monitor.state.update(|s| {
            s.open.insert(
                "nas-disk".into(),
                open_key("alrm_open", model::now_ms(), None),
            );
            for i in 0..MAX_PENDING {
                s.pending.push(PendingLine {
                    alarm: record(&format!("alrm_{i}")),
                    queued_at: model::now_ms(),
                });
            }
        })
        .unwrap();
        // A new fault needs a waiting line the list has no room for: refused, nothing evicted.
        let (status, out, headers) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 503);
        assert_eq!(out["error"]["code"], json!("monitor_store_full"));
        assert!(headers.contains_key(header::RETRY_AFTER), "{headers:?}");
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 0);
        let waiting = r.st.monitor.state.read(|s| s.pending.clone());
        assert_eq!(waiting.len(), MAX_PENDING);
        // The oldest line is still the first one, which is what [`LINE_RETRY`] is about.
        assert_eq!(waiting[0].alarm.id, "alrm_0");

        // The alarm that is already open is not refused: its `over` is shown and its line is written.
        let (status, out, _) = ask(&r.st, &r.monitor_token, kind_body("over", "nas-disk")).await;
        assert_eq!(status, 201);
        assert_eq!(out["line"], json!("stored"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert!(r.st.monitor.state.read(|s| s.open.is_empty()));
        assert_eq!(r.st.monitor.state.read(|s| s.pending.len()), MAX_PENDING);
    }

    #[tokio::test]
    async fn the_sweeper_writes_a_line_that_is_due_and_forgets_it_once_it_is_stored() {
        let r = rig(Some(monitor_token())).await;
        r.mocks.takes.store(false, Ordering::Relaxed);
        subscribe(&r, "dev_phone", 7);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["line"], json!("pending"));
        let id = out["id"].as_str().unwrap().to_owned();
        assert_eq!(r.st.monitor.state.read(|s| s.pending.len()), 1);

        // One tick while Lucina takes nothing: the same id is asked for again and the line stays.
        sweep_once(&r.st).await;
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 2);
        assert_eq!(r.st.monitor.state.read(|s| s.pending.len()), 1);
        assert_eq!(r.mocks.bodies.lock().unwrap()[1]["id"], json!(id));

        // One tick once it takes the line: written, forgotten, and never asked for again.
        r.mocks.takes.store(true, Ordering::Relaxed);
        sweep_once(&r.st).await;
        assert!(r.st.monitor.state.read(|s| s.pending.is_empty()));
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 3);
        sweep_once(&r.st).await;
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 3);

        // A line [`LINE_RETRY`] has passed is dropped without being written again.
        let old = model::now_ms() - LINE_RETRY.as_millis() as i64 - 1000;
        r.st.monitor.queue(&record("alrm_old"), old).unwrap();
        sweep_once(&r.st).await;
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 3);
        assert!(r.st.monitor.state.read(|s| s.pending.is_empty()));
    }

    #[tokio::test]
    async fn the_sweeper_loop_ticks_on_its_own_and_ends_with_the_server() {
        let r = rig(Some(monitor_token())).await;
        r.mocks.takes.store(false, Ordering::Relaxed);
        subscribe(&r, "dev_phone", 7);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["line"], json!("pending"));

        let done = tokio::spawn(sweep_loop(r.st.clone(), Duration::from_millis(10)));
        // The loop ticks without being driven: the line is asked for again on its own.
        tokio::time::timeout(Duration::from_secs(10), async {
            while r.mocks.lines.load(Ordering::Relaxed) < 4 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the sweeper loop ticks");
        // Once Lucina takes it, the loop writes it and forgets it, then the shutdown ends the loop.
        r.mocks.takes.store(true, Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(10), async {
            while !r.st.monitor.state.read(|s| s.pending.is_empty()) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the sweeper loop writes the line that is due");
        r.st.begin_shutdown();
        tokio::time::timeout(Duration::from_secs(10), done)
            .await
            .expect("the sweeper loop ends with the server")
            .unwrap();
    }

    #[tokio::test]
    async fn the_monitor_token_is_accepted_here_and_nowhere_else() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        // The `svc_` token is refused here.
        let (status, out, _) = ask(&r.st, &r.service_token, fault()).await;
        assert_eq!(status, 401);
        assert_eq!(out["error"]["code"], json!("unauthorized"));
        // Nothing was pushed for it.
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 0);
        assert!(inbox(&r).is_empty());
        // The monitor token is refused on the routes that take a service token …
        for (method, uri) in [
            ("GET", "/v1/insights/summary"),
            ("POST", "/v1/system/health"),
            ("POST", "/v1/notify"),
        ] {
            let (status, _, _) = ask_service(&r.st, method, &r.monitor_token, uri).await;
            assert_eq!(status, 401, "{method} {uri}");
        }
        // … and on the agents routes, which match tokens too.
        let (status, _, _) = ask_service(&r.st, "GET", &r.monitor_token, "/v1/agents").await;
        assert_eq!(status, 401);
        // No token at all is refused here too.
        let (status, _, _) = ask(&r.st, "", fault()).await;
        assert_eq!(status, 401);
        // The monitor token works on its own route.
        let (status, _, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        // Positive control: the `svc_` token is not refused by those routes, so the 401s above say
        // which token each route takes and not that the route answers 401 to everything.
        for (method, uri) in [
            ("GET", "/v1/insights/summary"),
            ("POST", "/v1/system/health"),
            ("POST", "/v1/notify"),
            ("GET", "/v1/agents"),
        ] {
            let (status, _, _) = ask_service(&r.st, method, &r.service_token, uri).await;
            assert_ne!(status, 401, "{method} {uri}");
        }
    }

    #[tokio::test]
    async fn without_the_setting_the_route_answers_503() {
        let r = rig(None).await;
        subscribe(&r, "dev_phone", 7);
        // `None` above means no token was configured: the route answers before the body is read.
        let (status, out, _) = ask(&r.st, &monitor_token(), fault()).await;
        assert_eq!(status, 503);
        assert_eq!(out["error"]["code"], json!("monitor_token_not_configured"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 0);
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 0);
        assert!(inbox(&r).is_empty());
        // A service token does not open it either.
        let (status, _, _) = ask(&r.st, &r.service_token, fault()).await;
        assert_eq!(status, 503);
    }

    #[tokio::test]
    async fn the_monitor_route_has_its_own_ten_a_minute() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        let test = |i: u32| {
            json!({
                "kind": "test", "key": format!("nas-disk-{i}"), "source": "monitoring",
                "title": "monitor at work", "text": "this is a test",
            })
        };
        // Ten calls a minute go through … (the literal, not `service::MONITOR_PER_MINUTE`, so that
        // changing the constant fails this test.)
        for i in 0..10u32 {
            let (status, _, _) = ask(&r.st, &r.monitor_token, test(i)).await;
            assert_eq!(status, 201, "call {i}");
        }
        // … the eleventh is held back, and says when to come again.
        let (status, out, headers) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 429);
        assert_eq!(out["error"]["code"], json!("rate_limited"));
        assert!(headers.contains_key(header::RETRY_AFTER), "{headers:?}");
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 10);
        // The service token's own bucket is untouched by them.
        let (status, _, _) = ask_service(&r.st, "POST", &r.service_token, "/v1/notify").await;
        assert_ne!(status, 429, "the two tokens do not share a bucket");
    }

    #[tokio::test]
    async fn a_body_that_is_not_an_alarm_is_refused() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        let (status, out, _) = ask(&r.st, &r.monitor_token, json!({"kind": "panic"})).await;
        assert_eq!(status, 400);
        assert_eq!(out["error"]["code"], json!("bad_request"));
        let (status, out, _) = ask(
            &r.st,
            &r.monitor_token,
            json!({"kind": "test", "key": "nas-disk", "source": "monitoring",
                   "title": "monitor at work", "text": "!this wears a fault's marker"}),
        )
        .await;
        assert_eq!(status, 400);
        assert!(out["error"]["message"].as_str().unwrap().contains("text"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 0);
        assert!(inbox(&r).is_empty());
    }

    #[tokio::test]
    async fn the_category_switch_does_not_hold_an_alarm() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        // The owner's `system` switch is off, as it is by default.
        assert!(!r.st.notify.settings.get().categories.system);
        // The same notification through `publish` is disabled …
        let outcome = r
            .st
            .notify
            .publish(NewNotification::new(Category::System, "a server notice"))
            .await
            .unwrap();
        assert_eq!(outcome.status(), "disabled");
        assert!(inbox(&r).is_empty());
        // … an alarm is not: stored and pushed whatever the switch says.
        let (status, _, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert_eq!(inbox(&r).len(), 1);
    }

    #[tokio::test]
    async fn quiet_hours_and_dnd_do_not_hold_an_alarm() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        r.st.notify.settings.update(|s| {
            s.quiet_hours.enabled = true;
            s.quiet_hours.start = "00:00".into();
            s.quiet_hours.end = "23:59".into();
            s.dnd_until = Some(model::now_ms() + 60 * 60_000);
        }).unwrap();
        let (status, _, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        // Held back for the digest it would be; an alarm is not.
        let n = &inbox(&r)[0];
        assert_eq!(n.category, Category::System);
        assert!(!n.deferred, "an alarm is never held back for the digest");
    }

    #[tokio::test]
    async fn a_muted_device_still_gets_the_alarm() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        subscribe(&r, "dev_pad", 9);
        // Both devices muted, and the `system` switch on for both of them.
        r.st.notify.settings.update(|s| {
            s.categories.system = true;
            for id in ["ps_dev_phone", "ps_dev_pad"] {
                s.devices.insert(
                    id.to_owned(),
                    DevicePrefs {
                        enabled: false,
                        categories: BTreeMap::new(),
                    },
                );
            }
        }).unwrap();
        // The owner has an app in front. That holds back a `lucina_message` or an `agent`
        // notification, never this one.
        r.st.notify.set_presence("dev_phone", true);
        assert!(r.st.notify.present());
        let (status, _, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        // Both devices, though the per-device filter says no to each.
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);
        assert_eq!(inbox(&r).len(), 1);
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 1);
    }

    #[tokio::test]
    async fn the_alarms_words_are_data_and_never_a_command() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        let words = "!!remind me to call the bank /v1/notify {\"category\":\"lucina_message\"}";
        let (status, _, _) = ask(
            &r.st,
            &r.monitor_token,
            json!({"kind": "fault", "key": "nas-disk", "source": "monitoring",
                   "title": "NAS disk almost full", "text": words}),
        )
        .await;
        assert_eq!(status, 201);
        let n = &inbox(&r)[0];
        // The whole thing is the body, one line, the marker in front.
        assert_eq!(n.body, format!("!!!!! {words}"));
        assert!(!n.body.contains('\n'), "an alarm is one line");
        // The route the app opens is the app's own, never the alarm's words.
        assert_eq!(n.route, "/");
        // And the line asked of Lucina carries the same words, unchanged.
        let asked = r.mocks.bodies.lock().unwrap()[0].clone();
        assert_eq!(asked["text"], json!(format!("!!!!! {words}")));
        assert_eq!(asked["title"], json!("NAS disk almost full"));
    }

    /// A request to a route that is not the monitor's, to show its token is refused there.
    async fn ask_service(st: &AppState, method: &str, token: &str, uri: &str) -> (u16, Value, HeaderMap) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let resp = crate::app(st.clone()).oneshot(req).await.unwrap();
        let (status, headers) = (resp.status().as_u16(), resp.headers().clone());
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            headers,
        )
    }

    fn monitor_token() -> String {
        format!("{MONITOR_PREFIX}{}", "k".repeat(43))
    }
}