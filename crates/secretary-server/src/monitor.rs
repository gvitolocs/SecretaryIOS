//! `POST /v1/monitor/alarm`: a monitoring service's alarm, shown to the owner as a plain line in
//! his Lucina chat and pushed to his phone, the chat closed or not. No card, no buttons, nothing to
//! answer.
//!
//! - One route, one token: the `mon_` token of `SECRETARY_MONITOR_TOKEN_FILE`
//!   ([`crate::service::require_monitor`], ten calls a minute, `Retry-After` on 429). That token is
//!   accepted here and nowhere else, the `svc_` one is refused here, and without the setting the
//!   route answers 503 `monitor_token_not_configured`.
//! - Four kinds. A `fault` opens its key and a second one for that key is a repeat, shown nowhere
//!   and sent nowhere, while the key has been open less than [`REPEAT_WINDOW`]; after that the fault
//!   is a new alarm and the key's `alarm` and `since` are renewed once it was delivered, since an
//!   `over` that never reached the owner must not silence the fault that comes next. An `over` closes
//!   the key; a `reminder` comes at most once every [`REMINDER_WINDOW`] while the key is open; a
//!   `test` opens nothing. The open keys and the last reminder live in `monitor-state.json` (0600),
//!   so a restart keeps them.
//! - The alarm is pushed to every registered device of the owner with
//!   [`crate::notify::Notifier::publish_alarm`]: no category switch, no presence, no quiet hours and
//!   no per-device filter applies, and the push is urgent on every channel (Web Push `Urgency: high`,
//!   APNs `time-sensitive`). That delivery has a time limit
//!   ([`crate::notify::push::ALARM_PUSH_BUDGET`]) and running out of it counts as reaching nobody,
//!   unless a device had already taken the alarm. When no device could be reached the answer is 502
//!   `{"error":"push_failed","id":…}` and nothing is kept, so the monitor's retry with the same body
//!   shows the alarm once. An `over` is the one exception: a recovery is not an alarm, so an `over`
//!   that reached nobody closes its key all the same, its line is written or queued as usual, its
//!   inbox entry stays, and the answer is 201
//!   `{"status":"closed","id":…,"line":…,"pushed":false}`. An inbox that will not take the entry (a
//!   full disk) stops nothing: the alarm is pushed all the same, its store failure logged, and the
//!   answer rests on that push.
//! - The key's state of a `fault`, a `reminder` or a `test` is written only once the push was
//!   delivered, and is never undone: a push that reached nobody leaves the key exactly as it was. An
//!   `over` writes its close whether or not its push was delivered — a key left open by an `over`
//!   that reached nobody would answer every later `fault` for it as a repeat nobody saw — and when
//!   that write fails the answer is 500, since the key is not closed. One lock per key is held from
//!   the decision to that write, so a second call for the same key waits for the first and then
//!   decides on the state it left — a repeat after a delivered fault, a fresh alarm after a failed
//!   one — while a call for another key never waits for this one's push. The work from the decision
//!   to the last state write runs in its own task, so a caller that hangs up does not stop an alarm
//!   half way.
//! - The table of open keys is bounded ([`MAX_OPEN_KEYS`]) and gives none up: when it is full a new
//!   `fault` is refused with 503 `monitor_store_full` and `Retry-After`, while an `over` or a
//!   `reminder` for a key that is open still works. The lines waiting for the timeline are bounded
//!   too ([`MAX_PENDING`]), but a full list never refuses an alarm: the line that has waited longest
//!   is dropped to make room for the new one.
//! - The line in the chat is written by lucina-server (`POST /monitor/line`, through
//!   [`secretary_core::client::LucinaClient::monitor_line`]) and never reaches a model: it is a
//!   timeline item, not a chat turn. When Lucina does not take it the alarm is still pushed and
//!   answered `line: "pending"`, and [`spawn_sweeper`] sends the same id again until it is stored,
//!   at most [`LINE_RETRY`]. When the store cannot be written at all the answer is `line: "failed"`,
//!   and nothing retries it. The route and the sweeper therefore write the same id from two places,
//!   and Lucina keeps the check and the write of one line in one critical section.
//!
//! Title and text are data everywhere: they are stored and pushed as the alarm's own words and
//! never read as a command, a route or markup. They are also never logged.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router, middleware};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::AppState;
use crate::error::{ApiError, JsonBody};
use crate::notify::model;
use crate::notify::store::JsonFile;
use crate::notify::{Category, NewNotification};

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
/// A `fault` for an open key is a repeat of that key's alarm only while the key has been open less
/// than this long. After it the fault is shown as a new alarm and the key's `alarm` and `since` are
/// renewed once its push was delivered: an `over` whose push never arrived must not silence the
/// fault that comes next. A `since` in the future counts as expired too (a clock that moved back).
pub const REPEAT_WINDOW: Duration = Duration::from_secs(6 * 3600);
/// A line the timeline has not taken is retried for this long, then given up on.
pub const LINE_RETRY: Duration = Duration::from_secs(24 * 3600);
/// At most this many open keys. A monitor that never sends its `over` cannot grow the file, and a
/// new `fault` is refused with 503 `monitor_store_full` rather than an open key being given up: an
/// open key that is dropped would turn the next `fault` for it into a new alarm the owner has
/// already seen.
pub const MAX_OPEN_KEYS: usize = 500;
/// At most this many lines waiting for the timeline. A full list never refuses an alarm: the line
/// that has waited longest is dropped to make room for the new one, since a line a day old was going
/// to be dropped by [`LINE_RETRY`] anyway and a new alarm's line is worth more than the oldest retry.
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
    /// The table of open keys is full, so a new fault is refused and its sender retries.
    Full,
    /// Show and push.
    Send(Then),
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
        return Err(bad(
            "title and text: only a fault's own marker starts with !",
        ));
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
///
/// `Err` when the random source fails. An id of zeros would give two alarms of the same millisecond
/// one id, and Lucina would store one line for both, so the call is refused instead.
pub fn new_alarm_id(now: i64) -> Result<String, ApiError> {
    let mut r = [0u8; 4];
    getrandom::fill(&mut r).map_err(|e| {
        tracing::error!(error = %e, "cannot mint an alarm id");
        ApiError::internal("cannot store the alarm")
    })?;
    Ok(format!(
        "alrm_{:013}{:02x}{:02x}{:02x}{:02x}",
        now.max(0),
        r[0],
        r[1],
        r[2],
        r[3]
    ))
}

/// Whether a key's open alarm is too old to silence a new fault: [`REPEAT_WINDOW`] has passed, or
/// the key was written with a `since` in the future (a clock that moved back), which counts as
/// expired too.
fn too_old(since: i64, now: i64) -> bool {
    since > now || now - since >= REPEAT_WINDOW.as_millis() as i64
}

fn decide(st: &MonitorState, kind: &str, key: &str, id: &str, now: i64) -> Decision {
    let open = st.open.get(key);
    match kind {
        "fault" => match open {
            // The alarm is still new to the key: a second one for the same key is nothing new.
            Some(o) if !too_old(o.since, now) => Decision::Repeat {
                alarm: o.alarm.clone(),
            },
            // [`REPEAT_WINDOW`] has passed, or the key's `since` is in the future: shown as a new
            // alarm, and [`Monitor::commit`] renews the key's `alarm` and `since` once the push was
            // delivered. The cap below is about a key that is not open yet, so it never applies here.
            Some(_) => Decision::Send(Then::Open(id.to_owned())),
            // [`MAX_OPEN_KEYS`] open keys refuse a new fault rather than give one up: an open key
            // that is dropped would turn the next fault for it into a new alarm the owner has already
            // seen. A full waiting list refuses nothing (`Monitor::queue` drops the oldest line).
            None if st.open.len() >= MAX_OPEN_KEYS => Decision::Full,
            None => Decision::Send(Then::Open(id.to_owned())),
        },
        "over" => match open {
            Some(_) => Decision::Send(Then::Close),
            None => Decision::NotOpen,
        },
        "reminder" => match open {
            None => Decision::NotOpen,
            Some(o)
                if o.last_reminder
                    .is_none_or(|at| now - at >= REMINDER_WINDOW.as_millis() as i64) =>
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

/// What an alarm does to its key, written by [`Monitor::commit`]: once its push was delivered, and
/// for a close whether or not it was.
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

/// One key's lock, and how many calls hold it or wait for it.
#[derive(Default)]
struct KeyLock {
    mutex: tokio::sync::Mutex<()>,
    /// Calls that hold this lock or wait for it.
    users: AtomicUsize,
}

/// One call's hold on a key: the lock it waits for, and the count that keeps the key's entry in
/// [`Monitor::keys`]. The caller lets the lock itself go (`drop(lock)`) once the key's state is
/// written; dropping this hold gives up the key's place, and when this was the last call on the key
/// the entry leaves the table, so the table holds no key no call is working on.
struct KeyHold<'a> {
    monitor: &'a Monitor,
    key: String,
    lock: Arc<KeyLock>,
}

impl<'a> KeyHold<'a> {
    /// Wait for the key's lock. The entry stays in the table until this hold is dropped, so a call
    /// that is still waiting keeps its key's place.
    async fn wait(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.lock.mutex.lock().await
    }
}

impl<'a> Drop for KeyHold<'a> {
    fn drop(&mut self) {
        // The count goes down and the entry goes out under the table's lock, one step: a call that
        // counts itself in under that same lock either finds the entry or makes a new one, so two
        // calls for one key never end up on two different locks, and the table holds no key no call
        // is working on.
        let mut keys = self.monitor.keys.lock().unwrap_or_else(|e| e.into_inner());
        if self.lock.users.fetch_sub(1, Ordering::AcqRel) == 1 {
            keys.remove(&self.key);
        }
    }
}

pub struct Monitor {
    state: JsonFile<MonitorState>,
    /// One lock per key, held from the decision to the state write: two calls for one key still make
    /// one alarm, and a call for another key never waits for this one's push. An entry is here only
    /// while a call holds or waits for it ([`KeyHold`]).
    keys: std::sync::Mutex<BTreeMap<String, Arc<KeyLock>>>,
}

impl Monitor {
    pub fn open(data_dir: &Path) -> Self {
        Self {
            state: JsonFile::open(data_dir, FILE),
            keys: std::sync::Mutex::new(BTreeMap::new()),
        }
    }

    /// One call's hold on `key`: the call counts itself in before it waits for the lock, so an entry
    /// nobody holds or waits for leaves the table.
    fn hold(&self, key: &str) -> KeyHold<'_> {
        let lock = {
            let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
            // Cloned out before the table is touched again: one lock at a time, and the count goes up
            // while the entry is still in it.
            let known = keys.get(key).cloned();
            let lock = match known {
                Some(lock) => lock,
                None => {
                    let fresh = Arc::new(KeyLock::default());
                    keys.insert(key.to_owned(), fresh.clone());
                    fresh
                }
            };
            lock.users.fetch_add(1, Ordering::AcqRel);
            lock
        };
        KeyHold {
            monitor: self,
            key: key.to_owned(),
            lock,
        }
    }

    /// What a validated alarm does to its key, read from the state as it is. Nothing is written here:
    /// the push that follows decides what the state becomes ([`Monitor::commit`]).
    fn decide(&self, kind: &str, key: &str, id: &str, now: i64) -> Decision {
        self.state.read(|st| decide(st, kind, key, id, now))
    }

    /// The state an alarm leaves behind: written once its push was delivered, and for an `over`
    /// whether or not it was. There is no rollback: a push that reached nobody never got here, so
    /// the key is as it was — the one exception being a close, which is written all the same.
    fn commit(&self, key: &str, then: &Then, now: i64) -> io::Result<()> {
        self.state.update(|st| apply_then(st, key, then, now))
    }

    /// Queue a line the timeline has not taken. [`MAX_PENDING`] lines wait at most: when the list is
    /// full the one that has waited longest is dropped to make room, and this line is queued.
    fn queue(&self, alarm: &Alarm, now: i64) -> io::Result<()> {
        self.state.update(|st| {
            st.pending.retain(|p| p.alarm.id != alarm.id);
            while st.pending.len() >= MAX_PENDING {
                let oldest = st.pending.remove(0);
                // Only the dropped line's id: never the alarm's words.
                tracing::warn!(id = %oldest.alarm.id, "the alarm's line that waited longest is dropped for a newer one");
            }
            st.pending.push(PendingLine {
                alarm: alarm.clone(),
                queued_at: now,
            });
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
    (
        StatusCode::OK,
        Json(json!({"status": "repeat", "id": alarm})),
    )
}

/// 502: no device could be reached and this is no `over`, so the alarm is not kept. The
/// specification's own shape — the two top-level fields a sender reads and nothing else.
/// [`ApiError`]'s house shape nests the code under `error`, which leaves it nowhere to put the id
/// beside it, and this route's caller is a machine that matches on `error` and `id`.
fn push_failed(id: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({"error": "push_failed", "id": id})),
    )
}

/// 503: [`MAX_OPEN_KEYS`] is full and no open key is given up, so a new fault is refused and told
/// when to come again. An `over` or a `reminder` for a key that is open is not refused, and a full
/// waiting list refuses nothing ([`Monitor::queue`]).
fn store_full() -> ApiError {
    let mut e = ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "monitor_store_full",
        "the monitor's store is full: the alarm is not shown, try again later",
    );
    e.retry_after = Some(RETRY_AFTER.as_secs());
    e
}

/// 201: the alarm was pushed, and the answer says what became of its line in the chat.
fn sent(id: &str, line: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::CREATED,
        Json(json!({"status": "sent", "id": id, "line": line})),
    )
}

/// 201: an `over` whose push reached nobody. Its key is closed all the same — a recovery is not an
/// alarm and must not leave a key open that silences the next fault — and `pushed: false` says that
/// no phone was told.
fn closed(id: &str, line: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::CREATED,
        Json(json!({"status": "closed", "id": id, "line": line, "pushed": false})),
    )
}

/// `POST /v1/monitor/alarm`, behind [`crate::service::require_monitor`].
async fn alarm(
    State(st): State<AppState>,
    JsonBody(body): JsonBody<AlarmBody>,
) -> Result<Response, ApiError> {
    validate(&body)?;
    let now = model::now_ms();
    let id = new_alarm_id(now)?;
    // The work from the decision to the last state write runs in its own task: a caller that hangs up
    // does not stop an alarm half way, and the answer is the task's.
    match tokio::spawn(alarm_call(st.clone(), body, id.clone(), now)).await {
        Ok(Ok(answer)) => Ok(answer.into_response()),
        Ok(Err(e)) => Err(e),
        Err(e) => {
            // The task panicked: nothing of this alarm is kept, so the monitor's retry tries again.
            tracing::error!(id = %id, error = %e, "the alarm's work failed");
            Err(ApiError::internal("cannot show the alarm"))
        }
    }
}

/// One call's work: decide under its key's lock, push, and write the key's state only once the push
/// was delivered. There is no rollback, so a push that reached nobody leaves the key as it was and
/// the monitor's retry with the same body is a fresh alarm — except for an `over`, whose close is
/// written whether or not its push was delivered, so that a recovery never leaves a key open.
async fn alarm_call(
    st: AppState,
    body: AlarmBody,
    id: String,
    now: i64,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let key = body.key.clone();
    // One lock per key, from the decision to the state write: a second call for this key waits for
    // this one and decides on the state it left, and a call for another key never waits for it.
    let hold = st.monitor.hold(&key);
    let lock = hold.wait().await;
    let decision = st.monitor.decide(&body.kind, &key, &id, now);
    let then = match decision {
        Decision::Repeat { alarm } => return Ok(repeat(&alarm)),
        Decision::NotOpen => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "not_open",
                format!("{}: no open alarm for this {}", key, body.kind),
            ));
        }
        Decision::Full => return Err(store_full()),
        Decision::Send(then) => then,
    };
    let shown_text = shown(&body.kind, &body.text);
    let record = Alarm {
        id: id.clone(),
        kind: body.kind.clone(),
        key: key.clone(),
        source: body.source.clone(),
        title: body.title.clone(),
        text: shown_text.clone(),
    };
    let notifier = st.notify.clone();
    // An `over` closes its key whether or not its push was delivered, so its inbox entry stays: a
    // recovery is not an alarm and leaving the key open would answer every later `fault` for it as a
    // repeat nobody saw.
    let close = matches!(then, Then::Close);
    let delivered = match notifier
        .publish_alarm(
            NewNotification {
                category: Some(Category::System),
                title: Some(body.title.clone()),
                body: shown_text,
                dedup_key: Some(format!("monitor:{id}")),
                // So the apps can style the notification; the line in the chat carries the same mark.
                data: Some(json!({
                    "monitor": true,
                    "kind": body.kind.clone(),
                    "source": body.source.clone(),
                })),
                ..Default::default()
            },
            close,
        )
        .await
    {
        Ok(delivered) => delivered,
        Err(e) => {
            // Only the alarm's work itself gets here: an inbox that will not take the entry is
            // logged by `publish_alarm`, which pushes the alarm all the same.
            tracing::error!(id = %id, key = %key, error = %e, "the alarm is not pushed");
            // Nothing was written and nothing is kept, so the key is as it was.
            return Err(ApiError::internal("cannot push the alarm"));
        }
    };
    if !delivered && !close {
        // No device was reached and this is not a close: nothing is kept, so the monitor's retry
        // with the same body shows the alarm once.
        return Ok(push_failed(&id));
    }
    // The key's state is written now: once the push was delivered, or for a close whether or not it
    // was. A write that fails does not undo the alarm the owner got — except for a close, which the
    // answer must not claim.
    if let Err(e) = st.monitor.commit(&key, &then, now) {
        tracing::error!(
            id = %id,
            key = %key,
            error = %e,
            "the alarm's key state is not written"
        );
        if close {
            return Err(ApiError::internal("cannot close the alarm's key"));
        }
    }
    // This key's own state is written, so its lock can go: the line in the chat follows, and a slow
    // Lucina holds no other call for this key back.
    drop(lock);
    let stored = write_line(&st, &record).await;
    let line = if stored {
        "stored"
    } else {
        match st.monitor.queue(&record, now) {
            Ok(()) => "pending",
            Err(e) => {
                // The store cannot be written, so the line is not queued and the sweeper will never
                // retry it: the answer says so instead of promising a retry that will not come.
                tracing::error!(
                    id = %record.id,
                    key = %record.key,
                    error = %e,
                    "the alarm's line cannot be queued and is not retried"
                );
                "failed"
            }
        }
    };
    if close && !delivered {
        return Ok(closed(&id, line));
    }
    Ok(sent(&id, line))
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
    use crate::notify::Outcome;
    use crate::service::{self, MONITOR_PREFIX, ServiceToken};
    use axum::body::{Body, to_bytes};
    use axum::http::{HeaderMap, Request, header};
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use p256::elliptic_curve::sec1::ToEncodedPoint;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
        st.open
            .insert("nas-disk".into(), open_key(alarm, NOW, None));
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
        let mut extra =
            json!({"kind": "test", "key": "k", "source": "s", "title": "t", "text": "x"});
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
        assert!(
            validate(&AlarmBody {
                key: "NAS".into(),
                ..body()
            })
            .unwrap_err()
            .message
            .starts_with("key")
        );
        assert!(
            validate(&AlarmBody {
                kind: "panic".into(),
                ..body()
            })
            .unwrap_err()
            .message
            .starts_with("kind")
        );
        assert!(
            validate(&AlarmBody {
                source: "S".into(),
                ..body()
            })
            .unwrap_err()
            .message
            .starts_with("source")
        );
        assert!(
            validate(&AlarmBody {
                title: String::new(),
                ..body()
            })
            .unwrap_err()
            .message
            .starts_with("title")
        );
        assert!(
            validate(&AlarmBody {
                text: String::new(),
                ..body()
            })
            .unwrap_err()
            .message
            .starts_with("text")
        );
    }

    #[test]
    fn only_a_fault_wears_the_marker() {
        for kind in ["over", "reminder", "test"] {
            assert!(
                validate(&AlarmBody {
                    kind: kind.into(),
                    title: "!loud".into(),
                    ..body()
                })
                .is_err()
            );
            assert!(
                validate(&AlarmBody {
                    kind: kind.into(),
                    text: "!loud".into(),
                    ..body()
                })
                .is_err()
            );
            // A fault may carry one in its own words; the route adds its marker anyway.
            assert!(
                validate(&AlarmBody {
                    kind: "fault".into(),
                    text: "!loud".into(),
                    ..body()
                })
                .is_ok()
            );
        }
    }

    #[test]
    fn the_line_carries_the_markers_and_nothing_else() {
        assert_eq!(shown("fault", "disk full"), "!!!!! disk full");
        assert_eq!(shown("test", "monitor at work"), "TEST: monitor at work");
        assert_eq!(
            shown("over", "disk back to 61 percent"),
            "disk back to 61 percent"
        );
        assert_eq!(
            shown("reminder", "the disk is still full"),
            "the disk is still full"
        );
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
        assert_eq!(
            decide(&st, "over", "nas-disk", "alrm_b", NOW),
            Decision::NotOpen
        );
        assert_eq!(
            decide(&st, "reminder", "nas-disk", "alrm_b", NOW),
            Decision::NotOpen
        );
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
        // A fault is decided, and its key is written once its push was delivered.
        assert_eq!(
            m.decide("fault", "nas-disk", "alrm_a", NOW),
            Decision::Send(Then::Open("alrm_a".into()))
        );
        m.commit("nas-disk", &Then::Open("alrm_a".into()), NOW)
            .unwrap();
        assert_eq!(
            m.decide("reminder", "nas-disk", "alrm_r", NOW + 1000),
            Decision::Send(Then::Reminded)
        );
        m.commit("nas-disk", &Then::Reminded, NOW + 1000).unwrap();
        m.queue(&record("alrm_a"), NOW).unwrap();
        assert!(dir.path().join(FILE).exists());

        let again = Monitor::open(dir.path());
        assert_eq!(
            again.decide("fault", "nas-disk", "alrm_b", NOW + 2000),
            Decision::Repeat {
                alarm: "alrm_a".into()
            }
        );
        assert_eq!(
            again.decide("reminder", "nas-disk", "alrm_r", NOW + 2000),
            Decision::Repeat {
                alarm: "alrm_a".into()
            }
        );
        assert_eq!(again.due_lines(NOW + 2000), vec![record("alrm_a")]);

        assert_eq!(
            again.decide("over", "nas-disk", "alrm_o", NOW + 3000),
            Decision::Send(Then::Close)
        );
        again.commit("nas-disk", &Then::Close, NOW + 3000).unwrap();
        let last = Monitor::open(dir.path());
        assert!(last.state.read(|s| s.open.is_empty()));
        assert_eq!(
            last.decide("over", "nas-disk", "alrm_x", NOW + 4000),
            Decision::NotOpen
        );
    }

    #[test]
    fn a_decision_writes_nothing_and_a_restart_before_the_push_loses_no_alarm() {
        let dir = tempfile::tempdir().unwrap();
        let m = Monitor::open(dir.path());
        assert_eq!(
            m.decide("fault", "other-disk", "alrm_a", NOW),
            Decision::Send(Then::Open("alrm_a".into()))
        );
        // Nothing is written before the push, so a state opened from disk is as it was before it:
        // the monitor's retry is a fresh alarm, not a repeat of one nobody saw.
        assert!(m.state.read(|s| s.open.is_empty()));
        let after = Monitor::open(dir.path());
        assert_eq!(
            after.decide("fault", "other-disk", "alrm_a", NOW + 1),
            Decision::Send(Then::Open("alrm_a".into()))
        );
        // Once the push was delivered the key is there, and a second fault for it is a repeat.
        after
            .commit("other-disk", &Then::Open("alrm_a".into()), NOW)
            .unwrap();
        assert!(after.state.read(|s| s.open.contains_key("other-disk")));
        assert_eq!(
            Monitor::open(dir.path()).decide("fault", "other-disk", "alrm_b", NOW + 2),
            Decision::Repeat {
                alarm: "alrm_a".into()
            }
        );
    }

    #[test]
    fn a_push_that_reached_nobody_writes_nothing_and_the_retry_is_a_fresh_alarm() {
        let dir = tempfile::tempdir().unwrap();
        let m = Monitor::open(dir.path());
        assert_eq!(
            m.decide("fault", "nas-disk", "alrm_a", NOW),
            Decision::Send(Then::Open("alrm_a".into()))
        );
        // The push reached nobody: no state is written at all, so there is nothing to put back.
        assert!(m.state.read(|s| s.open.is_empty()));
        // The sender retries the same body and it is a fresh alarm, not a repeat.
        assert_eq!(
            m.decide("fault", "nas-disk", "alrm_a", NOW + 1),
            Decision::Send(Then::Open("alrm_a".into()))
        );
        // A delivered alarm writes its key, and a second one for it is a repeat.
        m.commit("nas-disk", &Then::Open("alrm_a".into()), NOW)
            .unwrap();
        assert!(m.state.read(|s| s.open.contains_key("nas-disk")));
        assert_eq!(
            m.decide("fault", "nas-disk", "alrm_b", NOW + 2),
            Decision::Repeat {
                alarm: "alrm_a".into()
            }
        );
    }

    #[test]
    fn a_pending_line_is_retried_until_it_is_stored_and_then_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let m = Monitor::open(dir.path());
        m.queue(&record("alrm_a"), NOW).unwrap();
        assert_eq!(m.due_lines(NOW + 1000), vec![record("alrm_a")]);
        m.drop_line("alrm_a").unwrap();
        assert!(m.due_lines(NOW + 1000).is_empty());
        // Dropping a line that is not there is not an error.
        m.drop_line("alrm_gone").unwrap();

        // Not stored for a day: dropped, and the alarm itself is not undone.
        let after = NOW + LINE_RETRY.as_millis() as i64;
        m.queue(&record("alrm_b"), NOW).unwrap();
        assert!(m.due_lines(after).is_empty());
        assert_eq!(m.age_out(after).unwrap(), vec![record("alrm_b")]);
        assert!(m.state.read(|s| s.pending.is_empty()));
    }

    #[test]
    fn a_full_open_key_table_refuses_a_new_fault_and_a_full_waiting_list_drops_its_oldest_line() {
        let dir = tempfile::tempdir().unwrap();
        let m = Monitor::open(dir.path());
        m.state
            .update(|s| {
                for i in 0..MAX_OPEN_KEYS {
                    s.open.insert(
                        format!("key-{i}"),
                        open_key(&format!("alrm_{i}"), NOW, None),
                    );
                }
            })
            .unwrap();
        assert_eq!(m.state.read(|s| s.open.len()), MAX_OPEN_KEYS);
        // The table is full: a new fault is refused, and no open key is given up for it.
        assert_eq!(
            m.decide("fault", "one-more", "alrm_more", NOW),
            Decision::Full
        );
        assert_eq!(m.state.read(|s| s.open.len()), MAX_OPEN_KEYS);
        assert!(m.state.read(|s| s.open.contains_key("key-0")));
        // An `over` for a key that is open is not a new alarm, so the cap does not refuse it.
        assert_eq!(
            m.decide("over", "key-0", "alrm_over", NOW),
            Decision::Send(Then::Close)
        );

        for i in 0..MAX_PENDING {
            m.queue(&record(&format!("alrm_{i}")), NOW).unwrap();
        }
        assert_eq!(m.state.read(|s| s.pending.len()), MAX_PENDING);
        // The list is full: the new line waits too, and the one that has waited longest is gone.
        m.queue(&record("alrm_too_late"), NOW).unwrap();
        let waiting = m.state.read(|s| s.pending.clone());
        assert_eq!(waiting.len(), MAX_PENDING);
        assert_eq!(waiting[0].alarm.id, "alrm_1");
        assert_eq!(waiting[MAX_PENDING - 1].alarm.id, "alrm_too_late");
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
        /// Pushes the service refuses before it takes one, so a test can fail one call's push and let
        /// the next one through.
        refusals: Arc<AtomicUsize>,
        /// How many of the next pushes the service holds for a moment, so one call's push can be slow.
        slow: Arc<AtomicUsize>,
        /// How long those held pushes are held for, in milliseconds: [`Mocks::slow`]'s length, so a
        /// test can hold one longer than an alarm's push budget.
        held: Arc<AtomicUsize>,
        bodies: Arc<Mutex<Vec<Value>>>,
        /// The `Urgency` header of every push the service was asked for, in the order they arrived:
        /// what an alarm's push says about breaking through.
        urgencies: Arc<Mutex<Vec<String>>>,
    }

    async fn take_push(State(m): State<Mocks>, headers: HeaderMap) -> StatusCode {
        m.urgencies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(
                headers
                    .get("urgency")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned(),
            );
        m.pushes.fetch_add(1, Ordering::Relaxed);
        // The next `slow` pushes are held for a moment, and this push takes one of those slots: the
        // rest are answered at once, so a test knows which push was the slow one.
        if m.slow.load(Ordering::Relaxed) > 0 {
            m.slow.fetch_sub(1, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(m.held.load(Ordering::Relaxed) as u64))
                .await;
        }
        if m.refusals.load(Ordering::Relaxed) > 0 {
            m.refusals.fetch_sub(1, Ordering::Relaxed);
            return StatusCode::SERVICE_UNAVAILABLE;
        }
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
            axum::serve(listener, router.with_state(mocks))
                .await
                .unwrap()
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
        /// Where the monitor's state lives. Its file is what a restart reads, and a copy of it
        /// in a directory of its own is how a test reads that while this server is still up.
        data_dir: std::path::PathBuf,
        _dir: tempfile::TempDir,
    }

    /// A server with a monitor token (or none, `None`: the setting is unset), a mock push service
    /// and a mock Lucina, in a data dir of its own.
    async fn rig(monitor: Option<String>) -> Rig {
        rig_in(tempfile::tempdir().unwrap(), monitor).await
    }

    /// [`rig`], in a data dir the caller keeps, so it can stand a directory where the state file
    /// belongs.
    async fn rig_in(dir: tempfile::TempDir, monitor: Option<String>) -> Rig {
        rig_with(dir, monitor, push::ALARM_PUSH_BUDGET).await
    }

    /// [`rig_in`], with one alarm's whole delivery bounded by `budget`: a test that needs a push
    /// service to hang does not wait for [`push::ALARM_PUSH_BUDGET`]'s 50 s.
    async fn rig_with(dir: tempfile::TempDir, monitor: Option<String>, budget: Duration) -> Rig {
        let mocks = Mocks::default();
        // Lucina's timeline takes the line, unless a test says it does not.
        mocks.takes.store(true, Ordering::Relaxed);
        // A held push is held for a moment, so one call's push can be slow.
        mocks.held.store(400, Ordering::Relaxed);
        let push_base = mock(Router::new().fallback(post(take_push)), mocks.clone()).await;
        let lucina = mock(
            Router::new().route("/api/secretary/monitor/line", post(take_line)),
            mocks.clone(),
        )
        .await;
        let mut cfg = Config::new(lucina, Some("lucina-secret".into()));
        cfg.data_dir = dir.path().join("state");
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        cfg.notify.ingest = false;
        cfg.notify.push.allow_http = true;
        cfg.notify.push.hosts = vec!["127.0.0.1".into()];
        cfg.notify.push.retry_delays = vec![];
        cfg.notify.push.alarm_push_budget = budget;
        cfg.monitor_token = monitor
            .as_deref()
            .map(|t| ServiceToken::from_prefixed(t, MONITOR_PREFIX).unwrap());
        let service_token = service::generate().unwrap();
        cfg.service_token = Some(ServiceToken::from_secret(&service_token).unwrap());
        let data_dir = cfg.data_dir.clone();
        let st = AppState::new(&cfg).unwrap();
        Rig {
            st,
            mocks,
            monitor_token: monitor.unwrap_or_else(monitor_token),
            service_token,
            push_base,
            data_dir,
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
            p256dh: URL_SAFE_NO_PAD.encode(secret.public_key().to_encoded_point(false).as_bytes()),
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

    /// Waits until the mock push service has taken `want` pushes, and returns their `Urgency`
    /// headers in the order they arrived. A route's own push is waited for by the call, a
    /// notification pushed by `publish` arrives on a task of its own.
    async fn taken_urgencies(r: &Rig, want: usize) -> Vec<String> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let got = r
                    .mocks
                    .urgencies
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if got.len() >= want {
                    return got;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the push service took {want} pushes"))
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
        assert_eq!(
            n.dedup_key.as_deref(),
            Some(format!("monitor:{id}").as_str())
        );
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
        r.st.monitor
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
    async fn a_fault_is_a_repeat_only_while_its_key_is_younger_than_the_repeat_window() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        let opened = out["id"].clone();
        let since = |ms: i64| {
            r.st.monitor
                .state
                .update(|s| s.open.get_mut("nas-disk").unwrap().since = model::now_ms() - ms)
                .unwrap();
        };
        // 5 h 59 min on: still the same alarm, shown nowhere and sent nowhere.
        since(REPEAT_WINDOW.as_millis() as i64 - 60_000);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 200);
        assert_eq!(out["status"], json!("repeat"));
        assert_eq!(out["id"], opened);
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert_eq!(inbox(&r).len(), 1);

        // 6 h on: a new alarm, pushed, and the key's `alarm` and `since` renewed once it was
        // delivered — so the fault after it is a repeat again.
        since(REPEAT_WINDOW.as_millis() as i64);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert_ne!(out["id"], opened, "a new alarm, another id");
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);
        assert_eq!(inbox(&r).len(), 2);
        let renewed = r
            .st
            .monitor
            .state
            .read(|s| s.open.get("nas-disk").unwrap().clone());
        let shown = out["id"].as_str().unwrap().to_owned();
        assert_eq!(renewed.alarm, shown);
        assert!(
            model::now_ms() - renewed.since < 60_000,
            "the key's since is renewed, not the old one"
        );
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 200);
        assert_eq!(out["status"], json!("repeat"));
        assert_eq!(out["id"], json!(shown));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);

        // A key written with a `since` in the future is expired too: a clock that moved back must
        // not silence the next fault.
        r.st.monitor
            .state
            .update(|s| s.open.get_mut("nas-disk").unwrap().since = model::now_ms() + 3_600_000)
            .unwrap();
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 3);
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
        assert!(
            r.st.monitor
                .state
                .read(|s| s.open.is_empty() && s.pending.is_empty())
        );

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
    async fn an_over_that_reached_nobody_closes_its_key_and_the_next_fault_is_pushed() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        let (status, first, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 1);
        // The owner's phone is gone: the push service refuses this one push, so the `over` below
        // reaches nobody.
        r.mocks.refusals.store(1, Ordering::Relaxed);
        let (status, out, _) = ask(&r.st, &r.monitor_token, kind_body("over", "nas-disk")).await;
        // A recovery is not an alarm: the key is closed all the same, and the answer says the push
        // went nowhere.
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("closed"));
        assert_eq!(out["pushed"], json!(false));
        assert_eq!(out["line"], json!("stored"));
        assert_eq!(out.as_object().map(|o| o.len()), Some(4));
        assert!(r.st.monitor.state.read(|s| s.open.is_empty()));
        // The inbox entry stays: nothing was dropped, since the alarm is not given up on.
        assert_eq!(inbox(&r).len(), 2);
        // The recovery line is in the chat, under the `over`'s own id.
        let asked = r.mocks.bodies.lock().unwrap()[1].clone();
        assert_eq!(asked["id"], out["id"]);
        assert_eq!(asked["kind"], json!("over"));
        // And the fault that comes next is a new alarm, pushed: the closed key mutes nothing.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert_ne!(out["id"], first["id"], "a new alarm, not the one that recovered");
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 3);
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 1);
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
        // Both calls are in flight together: the second waits for the first one's key lock and then
        // decides on the state it left, so neither one can show the alarm twice.
        let (a, b) = tokio::join!(
            ask(&r.st, &r.monitor_token, fault()),
            ask(&r.st, &r.monitor_token, fault())
        );
        let mut statuses = [a.0, b.0];
        statuses.sort_unstable();
        assert_eq!(
            statuses,
            [200, 201],
            "one shows the alarm, the other is a repeat"
        );
        let (shown, repeat) = if a.0 == 201 {
            (&a.1, &b.1)
        } else {
            (&b.1, &a.1)
        };
        let id = shown["id"].as_str().unwrap().to_owned();
        assert!(id.starts_with("alrm_"), "{id}");
        assert_eq!(shown["line"], json!("stored"));
        assert_eq!(repeat["status"], json!("repeat"));
        assert_eq!(
            repeat["id"],
            json!(id),
            "the repeat names the alarm that was shown"
        );
        // One push, one line, one inbox entry, one open key.
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 1);
        assert_eq!(inbox(&r).len(), 1);
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 1);
        assert_eq!(r.mocks.bodies.lock().unwrap()[0]["id"], json!(id));
    }

    /// Fill the store's open-key table to [`MAX_OPEN_KEYS`], so a new `fault` has no room.
    fn fill_open_keys(r: &Rig) {
        r.st.monitor
            .state
            .update(|s| {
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
        assert_eq!(
            retry.as_deref(),
            Some(RETRY_AFTER.as_secs().to_string().as_str())
        );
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
    async fn a_full_waiting_list_does_not_refuse_a_new_fault_and_drops_the_oldest_line() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        // Lucina's timeline takes nothing, so every line of an outage waits.
        r.mocks.takes.store(false, Ordering::Relaxed);
        r.st.monitor
            .state
            .update(|s| {
                for i in 0..MAX_PENDING {
                    s.pending.push(PendingLine {
                        alarm: record(&format!("alrm_{i}")),
                        queued_at: model::now_ms(),
                    });
                }
            })
            .unwrap();
        // A new fault is pushed and answered 201 although the waiting list is full: a different
        // component being behind never silences the owner's phone.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert_eq!(out["line"], json!("pending"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert_eq!(inbox(&r).len(), 1);
        // Its line waits too: the list is still full, and the line that waited longest is gone.
        let id = out["id"].as_str().unwrap().to_owned();
        let waiting = r.st.monitor.state.read(|s| s.pending.clone());
        assert_eq!(waiting.len(), MAX_PENDING);
        assert_eq!(waiting[0].alarm.id, "alrm_1");
        assert_eq!(waiting[MAX_PENDING - 1].alarm.id, id);
        // The alarm's key is open, so a second fault is a repeat and queues no second line.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 200);
        assert_eq!(out["id"], json!(id));
        assert_eq!(r.st.monitor.state.read(|s| s.pending.len()), MAX_PENDING);
    }

    #[tokio::test]
    async fn a_push_that_reached_nobody_is_502_and_the_retry_is_a_fresh_alarm() {
        // A data dir whose `monitor-state.json` cannot be written: a directory stands in its
        // place, so every write to the store fails. The file need not exist yet, nothing
        // depends on the user's rights (the tests may run as root), and no other file is
        // touched: `load_or_default` defaults on the read, and the rename onto a directory fails.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        std::fs::create_dir(dir.path().join("state").join(FILE)).unwrap();
        let r = rig_in(dir, Some(monitor_token())).await;
        // Lucina's timeline takes nothing either, so the delivered alarm below has neither its line
        // stored nor its line queueable: the store is the only thing that could keep it.
        r.mocks.takes.store(false, Ordering::Relaxed);
        // No device is registered, so the push reaches nobody.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 502);
        assert_eq!(out["error"], json!("push_failed"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 0);
        // Nothing is kept, and the state file could not be written anyway.
        assert!(inbox(&r).is_empty());
        assert!(
            r.st.monitor
                .state
                .read(|s| s.open.is_empty() && s.pending.is_empty())
        );

        // The monitor's retry with the same body is a fresh alarm, not a repeat: it is pushed again,
        // and answered 201 although the key's state could not be written.
        subscribe(&r, "dev_phone", 7);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        // Its line is neither stored nor queued: `"failed"` is only answered when the write was
        // attempted and the store refused it, so this says both that Lucina took nothing and that
        // the queue was tried.
        assert_eq!(out["line"], json!("failed"));
        assert!(r.st.monitor.state.read(|s| s.pending.is_empty()));
        // The key is not open, because its state could not be written: the next call shows it again.
        assert!(r.st.monitor.state.read(|s| s.open.is_empty()));
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["line"], json!("failed"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_refused_push_writes_no_key_in_memory_and_no_state_file_at_all() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        // The push service refuses this one push, so the alarm reaches nobody.
        r.mocks.refusals.store(1, Ordering::Relaxed);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 502);
        assert_eq!(out["error"], json!("push_failed"));
        // The service was really asked and refused it: a delivery that reached nobody, not a call
        // with no device to push to.
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        // In memory: nothing is written before the push, so no key is open and no line waits.
        assert!(
            r.st.monitor
                .state
                .read(|s| s.open.is_empty() && s.pending.is_empty())
        );
        // On disk: the store was writable and nothing was written to it, so no state file was made
        // and a restart reads the default. This is the claim the rig above cannot make: a directory
        // where the file belongs keeps every assertion about its contents true whatever the code did.
        assert!(
            !r.data_dir.join(FILE).exists(),
            "nothing is written before the push"
        );

        // The retry is pushed and kept, and only then is the file there, with the key open.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert!(r.data_dir.join(FILE).exists());
        let copy = tempfile::tempdir().unwrap();
        std::fs::copy(r.data_dir.join(FILE), copy.path().join(FILE)).unwrap();
        let restarted = Monitor::open(copy.path());
        assert_eq!(restarted.state.read(|s| s.open.len()), 1);
    }

    #[tokio::test]
    async fn two_calls_for_one_key_at_once_where_the_first_push_fails_are_two_alarms() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        // The mock push service refuses the first push and takes the next one.
        r.mocks.refusals.store(1, Ordering::Relaxed);
        let (a, b) = tokio::join!(
            ask(&r.st, &r.monitor_token, fault()),
            ask(&r.st, &r.monitor_token, fault())
        );
        let mut statuses = [a.0, b.0];
        statuses.sort_unstable();
        assert_eq!(
            statuses,
            [201, 502],
            "the call whose push was refused keeps nothing, and the one that waited for it is shown"
        );
        // Both pushes were made: the refused one and the one that went through.
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);
        // One alarm is kept: one inbox entry, one line, one open key.
        assert_eq!(inbox(&r).len(), 1);
        assert_eq!(r.mocks.lines.load(Ordering::Relaxed), 1);
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 1);
    }

    #[tokio::test]
    async fn a_slow_push_for_one_key_holds_no_call_for_another_key() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        // The mock push service holds the next push for a moment.
        r.mocks.slow.store(1, Ordering::Relaxed);
        let began = tokio::time::Instant::now();
        let st = r.st.clone();
        let token = r.monitor_token.clone();
        let slow =
            tokio::spawn(async move { ask(&st, &token, kind_body("fault", "slow-key")).await });
        // The slow push is under way before the other key's call starts.
        tokio::time::timeout(Duration::from_secs(5), async {
            while r.mocks.slow.load(Ordering::Relaxed) > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the slow push starts");
        // A call for another key does not wait for it.
        let started = tokio::time::Instant::now();
        let (status, _, _) = tokio::time::timeout(
            Duration::from_millis(200),
            ask(&r.st, &r.monitor_token, kind_body("fault", "other-key")),
        )
        .await
        .expect("another key does not wait for a slow push");
        assert_eq!(status, 201);
        assert!(
            started.elapsed() < Duration::from_millis(300),
            "{:?}",
            started.elapsed()
        );
        // The slow call is answered too, once its push is done.
        let (status, _, _) = tokio::time::timeout(Duration::from_secs(5), slow)
            .await
            .expect("the slow call is answered")
            .unwrap();
        assert_eq!(status, 201);
        assert!(began.elapsed() >= Duration::from_millis(400));
        // One key each, both shown.
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 2);
    }

    #[tokio::test]
    async fn a_push_service_that_hangs_loses_the_alarm_within_its_budget() {
        // A budget of its own, so the test does not wait for `push::ALARM_PUSH_BUDGET`'s 50 s.
        let r = rig_with(
            tempfile::tempdir().unwrap(),
            Some(monitor_token()),
            Duration::from_millis(600),
        )
        .await;
        subscribe(&r, "dev_phone", 7);
        // The push service hangs on the next push for three seconds, far past the budget.
        r.mocks.held.store(3000, Ordering::Relaxed);
        r.mocks.slow.store(1, Ordering::Relaxed);
        let began = tokio::time::Instant::now();
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        // The call is answered as one that reached nobody, within the budget and not when the
        // service finally answers.
        assert_eq!(status, 502);
        assert_eq!(out["error"], json!("push_failed"));
        assert_eq!(out.as_object().map(|o| o.len()), Some(2));
        assert!(
            began.elapsed() < Duration::from_millis(2500),
            "{:?}",
            began.elapsed()
        );
        // Nothing is kept, and the inbox entry is dropped again as for any push that reached nobody.
        assert!(inbox(&r).is_empty());
        assert!(
            r.st.monitor
                .state
                .read(|s| s.open.is_empty() && s.pending.is_empty())
        );
        // The service has answered by now, and the monitor's retry with the same body is pushed.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 2);
        assert_eq!(inbox(&r).len(), 1);
    }

    #[tokio::test]
    async fn a_delivery_that_ran_out_of_its_budget_is_delivered_when_a_device_took_it() {
        let r = rig_with(
            tempfile::tempdir().unwrap(),
            Some(monitor_token()),
            Duration::from_millis(600),
        )
        .await;
        subscribe(&r, "dev_phone", 7);
        subscribe(&r, "dev_pad", 9);
        // One of the two pushes hangs; the other is answered at once.
        r.mocks.held.store(3000, Ordering::Relaxed);
        r.mocks.slow.store(1, Ordering::Relaxed);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        // The budget ran out, but a phone had taken the alarm, so it counts as delivered.
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert_eq!(out["line"], json!("stored"));
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 1);
        assert_eq!(inbox(&r).len(), 1);
    }

    #[tokio::test]
    async fn a_state_opened_from_disk_as_it_was_before_the_push_shows_the_alarm_again() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        // One delivered alarm for another key: the state file is there, with that key open.
        let (status, _, _) = ask(&r.st, &r.monitor_token, kind_body("fault", "other-disk")).await;
        assert_eq!(status, 201);
        // The push service refuses the next push, so this call's push reaches nobody.
        r.mocks.refusals.store(1, Ordering::Relaxed);
        let (status, _, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 502);
        // The state as a restart reads it: a copy of the file in a directory of its own, opened
        // fresh. A second whole server cannot be opened over this rig's data dir, whose gym data
        // file is already open, so the state is read from its file and the route below is the
        // rig's own — which holds that same state, since the failed push wrote nothing.
        let dir = tempfile::tempdir().unwrap();
        std::fs::copy(r.data_dir.join(FILE), dir.path().join(FILE)).unwrap();
        let restarted = Monitor::open(dir.path());
        assert!(restarted.state.read(|s| !s.open.contains_key("nas-disk")));
        assert!(restarted.state.read(|s| s.open.contains_key("other-disk")));
        // So the retry is a fresh alarm and not a repeat of one nobody saw.
        assert_eq!(
            restarted.decide("fault", "nas-disk", "alrm_again", model::now_ms()),
            Decision::Send(Then::Open("alrm_again".into()))
        );
        // And the route shows it too: the retry is a fresh alarm, 201 and pushed again.
        let (status, shown, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(shown["status"], json!("sent"));
        // Its key is open now, so the next call for it is a repeat.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 200);
        assert_eq!(out["id"], shown["id"]);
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
        let outcome =
            r.st.notify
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
        r.st.notify
            .settings
            .update(|s| {
                s.quiet_hours.enabled = true;
                s.quiet_hours.start = "00:00".into();
                s.quiet_hours.end = "23:59".into();
                s.dnd_until = Some(model::now_ms() + 60 * 60_000);
            })
            .unwrap();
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
        r.st.notify
            .settings
            .update(|s| {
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
            })
            .unwrap();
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

    #[tokio::test]
    async fn an_alarm_breaks_through_on_every_channel() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        let alarms = [("fault", fault()), ("test", kind_body("test", "nas-disk"))];
        for (i, (kind, body)) in alarms.iter().enumerate() {
            let (status, out, _) = ask(&r.st, &r.monitor_token, body.clone()).await;
            assert_eq!(status, 201, "{kind}");
            assert_eq!(out["line"], json!("stored"), "{kind}");
            // Web Push asks for `Urgency: high`; the same option is APNs priority 10.
            let taken = taken_urgencies(&r, i + 1).await;
            assert_eq!(taken.len(), i + 1, "{kind}");
            assert_eq!(taken[i], "high", "{kind}");
            // The alarm the route stored, as the phone's APNs body would carry it.
            let items = inbox(&r);
            let targets = r.st.notify.alarm_targets(&items[0], model::now_ms());
            assert_eq!(targets.len(), 1, "{kind}");
            assert!(targets[0].1.urgent, "{kind}");
            assert_eq!(
                push::apns_body(&targets[0].1)["aps"]["interruption-level"],
                json!("time-sensitive"),
                "{kind}"
            );
        }
    }

    #[tokio::test]
    async fn an_ordinary_system_notification_is_not_urgent_and_its_json_is_unchanged() {
        let r = rig(Some(monitor_token())).await;
        subscribe(&r, "dev_phone", 7);
        r.st.notify
            .settings
            .update(|s| s.categories.system = true)
            .unwrap();
        let mut n = NewNotification::new(Category::System, "the backup did not run");
        n.title = Some("Backup failed".into());
        // An alarm's own `data`, and nothing about it is urgent: the flag is `publish_alarm`'s and is
        // never read off what another sender fills here.
        n.data = Some(json!({"monitor": true, "kind": "fault", "source": "monitoring"}));
        let Outcome::Created { notification, .. } = r.st.notify.publish(n).await.unwrap() else {
            panic!("the notification is stored")
        };
        assert_eq!(taken_urgencies(&r, 1).await, vec!["normal".to_owned()]);

        let targets = r.st.notify.targets_for(&notification, model::now_ms());
        assert_eq!(targets.len(), 1);
        let payload = &targets[0].1;
        assert!(!payload.urgent);
        let apns = push::apns_body(payload);
        assert!(apns["aps"].get("interruption-level").is_none());
        assert_eq!(apns["category"], json!("system"));
        // What a client is handed is exactly what it was before, field for field.
        assert_eq!(
            serde_json::to_value(payload).unwrap(),
            json!({
                "id": notification.id,
                "category": "system",
                "title": "Backup failed",
                "body": "the backup did not run",
                "route": "/",
                "tag": notification.id,
                "ts": notification.ts,
                "unread": 1,
            })
        );
    }

    #[tokio::test]
    async fn an_alarm_is_pushed_when_the_inbox_cannot_be_written() {
        // A directory stands in the place of the inbox file, so every write to it fails: the rename
        // onto a directory fails whatever the user's rights are, and no other file is touched
        // (`load_or_default` defaults on the read).
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        std::fs::create_dir(
            dir.path()
                .join("state")
                .join(crate::notify::store::INBOX_FILE),
        )
        .unwrap();
        let r = rig_in(dir, Some(monitor_token())).await;
        // Nothing can be reached and the entry cannot be dropped again either: the answer is still
        // the specification's 502, not an error about the store.
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 502);
        assert_eq!(out["error"], json!("push_failed"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 0);
        assert!(inbox(&r).is_empty());

        // A device, and the alarm is pushed all the same: the answer rests on that push alone.
        subscribe(&r, "dev_phone", 7);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 201);
        assert_eq!(out["status"], json!("sent"));
        assert_eq!(out["line"], json!("stored"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
        assert_eq!(taken_urgencies(&r, 1).await, vec!["high".to_owned()]);
        // Its key is open: the alarm counts as delivered, whatever the inbox could not keep.
        assert_eq!(r.st.monitor.state.read(|s| s.open.len()), 1);
        let (status, out, _) = ask(&r.st, &r.monitor_token, fault()).await;
        assert_eq!(status, 200);
        assert_eq!(out["status"], json!("repeat"));
        assert_eq!(r.mocks.pushes.load(Ordering::Relaxed), 1);
    }

    /// A request to a route that is not the monitor's, to show its token is refused there.
    async fn ask_service(
        st: &AppState,
        method: &str,
        token: &str,
        uri: &str,
    ) -> (u16, Value, HeaderMap) {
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
