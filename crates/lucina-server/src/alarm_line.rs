//! One plain system line of a monitor alarm in the owner's chat: `POST /api/secretary/monitor/line`,
//! behind the same bearer check as every other `/api/secretary` route (crate::api::bearer_ok), called
//! by secretary-server's `POST /v1/monitor/alarm` with its `mon_` token.
//!
//! The line goes on the timeline and nowhere else. It is not a chat turn: `RecentChat` is never
//! touched, so no model ever reads an alarm as conversation and nothing of it reaches a prompt. The
//! item carries `meta.kind: "monitor"` and `meta.source`, so the apps can style it and the notifier
//! keeps it off the owner's phone; it has no card, no buttons and nothing to answer.
//!
//! The alarm's `id` is the idempotency: a second call with the same id answers the item that is
//! already on the timeline and stores nothing, so a sender that retries never doubles the line. The
//! mapping lives in `alarm-lines.json` in the data dir and is written like `card-choices.json`
//! (temporary file, rename).
//!
//! `title` and `text` are data everywhere: they are stored as the line's text and never read as a
//! command, a route or markup. The `text` is the line as the owner is shown it, composed by
//! secretary-server (a fault's `!!!!! ` and a test's `TEST: ` included).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use chrono::Utc;
use lucina_store::timeline::{Meta, NewItem, TimelineStore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::ApiError;

const MAX_LINES: usize = 500;
const MAX_ID_CHARS: usize = 64;
const MAX_KEY_CHARS: usize = 120;
const MAX_SOURCE_CHARS: usize = 40;
const MAX_TITLE_CHARS: usize = 120;
/// The alarm's own text (1000 characters, what `POST /v1/monitor/alarm` allows) plus the six of the
/// marker in front of it, which secretary-server composes.
const MAX_TEXT_CHARS: usize = 1006;
/// The alarms a monitor posts.
const KINDS: [&str; 4] = ["fault", "over", "reminder", "test"];

fn bad(message: impl Into<String>) -> ApiError {
    ApiError::bad_request(message)
}

/// `POST /monitor/line`, body `{id, key, kind, source, title, text}`. The answer is
/// `{"id", "stored"}`: `stored` is false when the timeline took nothing, and the caller retries the
/// same id until it is true.
pub fn line(dir: &Path, timeline: &TimelineStore, body: &Value) -> Result<Value, ApiError> {
    let id = field(body, "id", MAX_ID_CHARS, alarm_id_ok)?;
    let key = field(body, "key", MAX_KEY_CHARS, key_ok)?;
    let source = field(body, "source", MAX_SOURCE_CHARS, source_ok)?;
    let title = field(body, "title", MAX_TITLE_CHARS, plain_ok)?;
    let text = field(body, "text", MAX_TEXT_CHARS, plain_ok)?;
    let kind = body["kind"].as_str().ok_or_else(|| bad("kind is required"))?;
    if !KINDS.contains(&kind) {
        return Err(bad("kind: fault, over, reminder or test"));
    }
    let stored = lines(dir);
    if let Some(item) = stored.get(&id).filter(|i| timeline.get(i).ok().flatten().is_some()) {
        return Ok(json!({"id": id, "stored": true}));
    }
    let item = timeline.record(NewItem {
        // `other` is the channel of a line that belongs to no device: its conversation is the
        // owner's main one (`lucina`), which every device's `scope=mine` shows.
        channel: "other".into(),
        role: "lucina".into(),
        text: format!("{title}\n{text}"),
        client_message_id: Some(id.clone()),
        meta: Some(Meta {
            source: Some(source.clone()),
            ..Meta::kind("monitor")
        }),
        ..Default::default()
    });
    let Some(item) = item else {
        tracing::warn!(key = %key, kind, "monitor alarm line: the timeline took nothing");
        return Ok(json!({"id": id, "stored": false}));
    };
    stored.put(&id, &item.id);
    tracing::info!(key = %key, kind, source = %source, item = %item.id, "monitor alarm line on the timeline");
    Ok(json!({"id": id, "stored": true}))
}

fn field(body: &Value, name: &str, max: usize, ok: fn(&str) -> bool) -> Result<String, ApiError> {
    let v = body[name].as_str().ok_or_else(|| bad(format!("{name} is required")))?;
    if !ok(v) || v.chars().count() > max {
        return Err(bad(format!("{name}: 1 to {max} characters")));
    }
    Ok(v.to_owned())
}

/// The alarm's id, secretary-server's own (`alrm_…`).
fn alarm_id_ok(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The monitored thing: lowercase letters, digits, `.`, `_`, `:` and `-`.
fn key_ok(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// Who posted the alarm: lowercase letters, digits and `-`.
fn source_ok(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Free text: not blank and nothing a client could read as markup or a control code.
fn plain_ok(s: &str) -> bool {
    !s.trim().is_empty() && !s.chars().any(char::is_control)
}

/// One line already on the timeline: its item id and when it was stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Line {
    item: String,
    at: i64,
}

/// Alarm id → item id, for every line stored so far.
struct Lines {
    path: PathBuf,
    items: Mutex<BTreeMap<String, Line>>,
}

impl Lines {
    fn open(dir: &Path) -> Self {
        let path = dir.join("alarm-lines.json");
        let items =
            std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self {
            path,
            items: Mutex::new(items),
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Line>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, alarm: &str) -> Option<String> {
        self.lock().get(alarm).map(|l| l.item.clone())
    }

    fn put(&self, alarm: &str, item: &str) {
        let mut items = self.lock();
        items.insert(alarm.to_owned(), Line { item: item.to_owned(), at: Utc::now().timestamp_millis() });
        while items.len() > MAX_LINES {
            let Some(oldest) = items.iter().min_by_key(|(_, l)| l.at).map(|(k, _)| k.clone()) else {
                break;
            };
            items.remove(&oldest);
        }
        if let Ok(bytes) = serde_json::to_vec(&*items) {
            let tmp = self.path.with_extension("json.tmp");
            let _ = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, &self.path));
        }
    }
}

fn lines(dir: &Path) -> Arc<Lines> {
    static ALL: OnceLock<Mutex<HashMap<PathBuf, Arc<Lines>>>> = OnceLock::new();
    let mut m = ALL.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.entry(dir.to_path_buf()).or_insert_with(|| Arc::new(Lines::open(dir))).clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucina_store::recent::RecentChat;

    fn store(dir: &Path) -> TimelineStore {
        TimelineStore::new(dir.join("t.jsonl"), 1 << 20, true)
    }

    fn body(id: &str) -> Value {
        json!({
            "id": id,
            "key": "nas-disk",
            "kind": "fault",
            "source": "monitoring",
            "title": "NAS disk almost full",
            "text": "!!!!! /var on nas is at 94 percent",
        })
    }

    #[test]
    fn the_line_is_on_the_timeline_and_the_recent_chat_never_sees_it() {
        let dir = tempfile::tempdir().unwrap();
        let timeline = store(dir.path());
        let recent_path = dir.path().join("recent.json");
        let recent = RecentChat::new(Some(recent_path.clone()));
        recent.append("secretary_ios-1", "user", "how are you", Utc::now());
        let before = std::fs::read(&recent_path).unwrap();

        let got = line(dir.path(), &timeline, &body("alrm_0123456789ab")).unwrap();
        assert_eq!(got, json!({"id": "alrm_0123456789ab", "stored": true}));

        let items = timeline.read_all().unwrap();
        assert_eq!(items.len(), 1);
        let item: Value = serde_json::from_str(&items[0].raw).unwrap();
        assert_eq!(item["role"], "lucina");
        assert_eq!(item["channel"], "other");
        assert_eq!(item["text"], "NAS disk almost full\n!!!!! /var on nas is at 94 percent");
        assert_eq!(item["meta"]["kind"], "monitor");
        assert_eq!(item["meta"]["source"], "monitoring");
        assert_eq!(item["clientMessageId"], "alrm_0123456789ab");
        assert!(item["meta"].get("via").is_none(), "no `via`: the line stays in the main conversation");

        let all = timeline.conversations().unwrap();
        let main = all.iter().find(|c| c.key == "lucina").expect("the main conversation");
        assert_eq!(main.count, 1);

        assert_eq!(std::fs::read(&recent_path).unwrap(), before, "the file a prompt is read from");
        assert_eq!(recent.turns("secretary_ios-1").len(), 1);
        assert_eq!(RecentChat::new(Some(recent_path)).turns("secretary_ios-1").len(), 1);
    }

    #[test]
    fn the_same_alarm_again_stores_nothing_and_answers_the_same_item() {
        let dir = tempfile::tempdir().unwrap();
        let timeline = store(dir.path());
        let first_call = line(dir.path(), &timeline, &body("alrm_repeat")).unwrap();
        assert_eq!(first_call["stored"], json!(true));
        let first = timeline.read_all().unwrap();
        let again = line(dir.path(), &timeline, &body("alrm_repeat")).unwrap();
        assert_eq!(again, first_call);
        let stored = timeline.read_all().unwrap();
        assert_eq!(stored[0].raw, first[0].raw, "the same item, nothing stored twice");
        assert_eq!(stored.len(), 1);
        line(dir.path(), &timeline, &body("alrm_other")).unwrap();
        assert_eq!(timeline.len().unwrap(), 2, "a different alarm is a different line");
    }

    #[test]
    fn the_map_of_stored_lines_is_on_disk_and_a_restart_stores_nothing_twice() {
        let dir = tempfile::tempdir().unwrap();
        let timeline = store(dir.path());
        line(dir.path(), &timeline, &body("alrm_restart")).unwrap();
        let stored = timeline.read_all().unwrap();
        let reopened = Lines::open(dir.path());
        assert_eq!(reopened.get("alrm_restart").as_deref(), stored[0].id.as_str());

        let restarted = store(dir.path());
        let again = line(dir.path(), &restarted, &body("alrm_restart")).unwrap();
        assert_eq!(again, json!({"id": "alrm_restart", "stored": true}));
        assert_eq!(restarted.len().unwrap(), 1);
    }

    #[test]
    fn a_body_that_is_not_a_line_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let timeline = store(dir.path());
        for (name, value) in [
            ("id", json!("")),
            ("id", json!("has/slash")),
            ("key", json!("NAS Disk")),
            ("source", json!("monitoring app")),
            ("title", json!("   ")),
            ("text", json!("line\u{7}break")),
            ("kind", json!("panic")),
        ] {
            let mut b = body("alrm_bad");
            b[name] = value;
            assert!(line(dir.path(), &timeline, &b).is_err(), "{name}");
        }
        let mut b = body("alrm_missing");
        b.as_object_mut().unwrap().remove("text");
        assert!(line(dir.path(), &timeline, &b).is_err());
        assert!(timeline.is_empty().unwrap());
    }
}