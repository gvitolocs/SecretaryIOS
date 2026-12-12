//! One plain system line of a monitor alarm in the owner's chat: `POST /api/secretary/monitor/line`,
//! behind the same bearer check as every other `/api/secretary` route (crate::api::bearer_ok), called
//! by secretary-server's `POST /v1/monitor/alarm` with its `mon_` token.
//!
//! The line goes on the timeline and nowhere else. It is not a chat turn: `RecentChat` is never
//! touched, so no model ever reads an alarm as conversation and nothing of it reaches a prompt. The
//! item carries `meta.kind: "monitor"` and `meta.source`, so the apps can style it and the notifier
//! keeps it off the owner's phone; it has no card, no buttons and nothing to answer.
//!
//! The alarm's `id` is the idempotency of one line: a second call with the same id answers the item
//! that is already on the timeline and stores nothing. The sender — secretary-server's route — mints
//! a new id per alarm and reuses none; it is the sweeper that retries a line the timeline did not
//! take, under the same id, and it can run while the route is still writing that one. So the check,
//! the store and the mapping are one critical section (the `Lines` map's lock) and one id makes one
//! line. When the mapping is lost — a missing or damaged `alarm-lines.json` after a restart, an
//! eviction at `MAX_LINES`, or a write that failed and a restart after it — a second call for an id
//! that is still on the timeline can store one more line; a doubled line the owner sees is the safe
//! direction, where an alarm he never sees cannot be.
//!
//! The mapping lives in `alarm-lines.json` in the data dir and is written like `card-choices.json`
//! (temporary file, rename); a write that fails is an error the caller sees, not a silent loss.
//!
//! `title` and `text` are data everywhere: they are stored as the line's text and never read as a
//! command, a route or markup. The `text` is the line as the owner is shown it, composed by
//! secretary-server (a fault's `!!!!! ` and a test's `TEST: ` included).

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use chrono::Utc;
use lucina_store::timeline::{Meta, NewItem, TimelineStore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::ApiError;

const MAX_LINES: usize = 500;
const MAX_ID_CHARS: usize = 64;
/// The one rule for a key at both ends of the call, `secretary_core::validate::monitor_key_ok`.
const MAX_KEY_CHARS: usize = secretary_core::validate::MAX_MONITOR_KEY_CHARS;
const MAX_SOURCE_CHARS: usize = 40;
const MAX_TITLE_CHARS: usize = 120;
/// The alarm's own text (1000 characters, what `POST /v1/monitor/alarm` allows) plus the six of the
/// marker in front of it, which secretary-server composes.
const MAX_TEXT_CHARS: usize = 1006;

fn bad(message: impl Into<String>) -> ApiError {
    ApiError::bad_request(message)
}

/// `POST /monitor/line`, body `{id, key, kind, source, title, text}`. The answer is
/// `{"id", "stored"}`: `stored` is false when the timeline took nothing, and the caller retries the
/// same id until it is true.
pub fn line(dir: &Path, timeline: &TimelineStore, body: &Value) -> Result<Value, ApiError> {
    let id = field(body, "id", MAX_ID_CHARS, alarm_id_ok)?;
    let key = field(
        body,
        "key",
        MAX_KEY_CHARS,
        secretary_core::validate::monitor_key_ok,
    )?;
    let source = field(body, "source", MAX_SOURCE_CHARS, source_ok)?;
    let title = field(body, "title", MAX_TITLE_CHARS, plain_ok)?;
    let text = field(body, "text", MAX_TEXT_CHARS, plain_ok)?;
    let kind = body["kind"]
        .as_str()
        .ok_or_else(|| bad("kind is required"))?;
    // The kinds the monitor's own route takes, from the one list both servers share.
    if !secretary_core::validate::ALARM_KINDS.contains(&kind) {
        return Err(bad(format!(
            "kind: one of {}",
            secretary_core::validate::ALARM_KINDS.join(", ")
        )));
    }
    let stored = lines(dir);
    // One critical section for the check, the store and the mapping: the route and the sweeper can be
    // here for one id at the same moment, and one id makes one line.
    let ok = stored
        .once(&id, |known| -> io::Result<(bool, Option<String>)> {
            if known.is_some_and(|l| timeline.get(&l.item).ok().flatten().is_some()) {
                return Ok((true, None));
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
                return Ok((false, None));
            };
            tracing::info!(key = %key, kind, source = %source, item = %item.id, "monitor alarm line on the timeline");
            Ok((true, Some(item.id)))
        })
        .map_err(|e| {
            // Only the alarm's id, key and kind are logged: never its words.
            tracing::warn!(
                id = %id,
                key = %key,
                kind,
                error = %e,
                "monitor alarm line: the mapping cannot be written"
            );
            ApiError::new(500, "internal_error", format!("alarm lines: {e}"))
        })?;
    Ok(json!({"id": id, "stored": ok}))
}

fn field(body: &Value, name: &str, max: usize, ok: fn(&str) -> bool) -> Result<String, ApiError> {
    let v = body[name]
        .as_str()
        .ok_or_else(|| bad(format!("{name} is required")))?;
    if !ok(v) || v.chars().count() > max {
        return Err(bad(format!("{name}: 1 to {max} characters")));
    }
    Ok(v.to_owned())
}

/// The alarm's id, secretary-server's own (`alrm_…`).
fn alarm_id_ok(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Who posted the alarm: lowercase letters, digits and `-`.
fn source_ok(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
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
        let items = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            items: Mutex::new(items),
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Line>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What is stored for `alarm`, the work that follows from it, and the mapping written — one
    /// critical section, so two callers for one id cannot both store a line. `work` answers the value
    /// for the caller and the item id to remember, if any; an error from it writes nothing.
    fn once<R>(
        &self,
        alarm: &str,
        work: impl FnOnce(Option<&Line>) -> io::Result<(R, Option<String>)>,
    ) -> io::Result<R> {
        let mut items = self.lock();
        let known = items.get(alarm).cloned();
        let (out, stored) = work(known.as_ref())?;
        let Some(item) = stored else {
            return Ok(out);
        };
        items.insert(
            alarm.to_owned(),
            Line {
                item,
                at: Utc::now().timestamp_millis(),
            },
        );
        while items.len() > MAX_LINES {
            let Some(oldest) = items
                .iter()
                .min_by_key(|(_, l)| l.at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            items.remove(&oldest);
        }
        // Written through, and a failure is the caller's error: the mapping is what makes a retry of
        // an id from before a restart store nothing twice.
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&*items).map_err(io::Error::other)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(out)
    }
}

fn lines(dir: &Path) -> Arc<Lines> {
    static ALL: OnceLock<Mutex<HashMap<PathBuf, Arc<Lines>>>> = OnceLock::new();
    let mut m = ALL
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    m.entry(dir.to_path_buf())
        .or_insert_with(|| Arc::new(Lines::open(dir)))
        .clone()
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
        assert_eq!(
            item["text"],
            "NAS disk almost full\n!!!!! /var on nas is at 94 percent"
        );
        assert_eq!(item["meta"]["kind"], "monitor");
        assert_eq!(item["meta"]["source"], "monitoring");
        assert_eq!(item["clientMessageId"], "alrm_0123456789ab");
        assert!(
            item["meta"].get("via").is_none(),
            "no `via`: the line stays in the main conversation"
        );

        let all = timeline.conversations().unwrap();
        let main = all
            .iter()
            .find(|c| c.key == "lucina")
            .expect("the main conversation");
        assert_eq!(main.count, 1);

        assert_eq!(
            std::fs::read(&recent_path).unwrap(),
            before,
            "the file a prompt is read from"
        );
        assert_eq!(recent.turns("secretary_ios-1").len(), 1);
        assert_eq!(
            RecentChat::new(Some(recent_path))
                .turns("secretary_ios-1")
                .len(),
            1
        );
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
        assert_eq!(
            stored[0].raw, first[0].raw,
            "the same item, nothing stored twice"
        );
        assert_eq!(stored.len(), 1);
        line(dir.path(), &timeline, &body("alrm_other")).unwrap();
        assert_eq!(
            timeline.len().unwrap(),
            2,
            "a different alarm is a different line"
        );
    }

    #[test]
    fn the_map_of_stored_lines_is_on_disk_and_a_restart_stores_nothing_twice() {
        let dir = tempfile::tempdir().unwrap();
        let timeline = store(dir.path());
        line(dir.path(), &timeline, &body("alrm_restart")).unwrap();
        let stored = timeline.read_all().unwrap();
        // A fresh mapping, which is what a restart reads: it knows the id and names the item there.
        let reopened = Lines::open(dir.path());
        let known: Option<String> = reopened
            .once(
                "alrm_restart",
                |l| -> io::Result<(Option<String>, Option<String>)> {
                    Ok((l.map(|l| l.item.clone()), None))
                },
            )
            .unwrap();
        assert_eq!(known.as_deref(), Some(stored[0].id.as_str()));

        let restarted = store(dir.path());
        let again = line(dir.path(), &restarted, &body("alrm_restart")).unwrap();
        assert_eq!(again, json!({"id": "alrm_restart", "stored": true}));
        assert_eq!(restarted.len().unwrap(), 1);
    }

    #[test]
    fn the_route_and_the_sweeper_for_one_id_store_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let timeline = store(dir.path());
        let answers = std::sync::Mutex::new(Vec::new());
        let barrier = std::sync::Barrier::new(2);
        // Two callers for one id at the same moment: the route writing the line and the sweeper that
        // retries it, which is how one id arrives twice.
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    barrier.wait();
                    answers
                        .lock()
                        .unwrap()
                        .push(line(dir.path(), &timeline, &body("alrm_race")));
                });
            }
        });
        let answers = answers.into_inner().unwrap();
        assert_eq!(answers.len(), 2);
        for a in &answers {
            assert_eq!(
                a.as_ref().unwrap(),
                &json!({"id": "alrm_race", "stored": true})
            );
        }
        assert_eq!(timeline.len().unwrap(), 1, "one id, one line");
    }

    #[test]
    fn a_mapping_that_cannot_be_written_is_an_error_and_the_line_is_not_stored_twice() {
        let dir = tempfile::tempdir().unwrap();
        let timeline = store(dir.path());
        // `alarm-lines.json` cannot be a directory, so the write-and-rename fails.
        std::fs::create_dir(dir.path().join("alarm-lines.json")).unwrap();
        let e = line(dir.path(), &timeline, &body("alrm_nowrite")).unwrap_err();
        assert_eq!(e.status.as_u16(), 500);
        assert_eq!(e.code, "internal_error");
        // The line is on the timeline, so a retry of the same id answers it rather than storing a
        // second one: the error is about the mapping, not about the line.
        assert_eq!(timeline.len().unwrap(), 1);
        let again = line(dir.path(), &timeline, &body("alrm_nowrite")).unwrap();
        assert_eq!(again, json!({"id": "alrm_nowrite", "stored": true}));
        assert_eq!(timeline.len().unwrap(), 1);
    }

    /// The channels [`crate::voice_thread::app_block`] reads: a line on one of them is a model input
    /// unless `meta.kind` holds it out. Mirrors the `matches!` there.
    const BLOCK_READS: [&str; 4] = ["web", "ios", "dsi", "mac"];

    #[test]
    fn a_monitor_line_is_never_part_of_what_a_model_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        let st = crate::AppState::build(crate::Config::for_data_dir(dir.path()), None).unwrap();
        // A line of the owner's own app: the prompt block does carry it.
        st.timeline.record(NewItem {
            channel: "ios".into(),
            role: "user".into(),
            text: "what is on the nas disk".into(),
            ..Default::default()
        });
        // The alarm's line as the route stores it.
        line(dir.path(), &st.timeline, &body("alrm_prompt")).unwrap();
        // What holds that line out is proved of the item on the timeline itself: its channel is none
        // the block reads, and `meta.kind` is the string the block also refuses. Without both, the
        // block's silence below would only prove that one of the two happened to be enough.
        let stored = st
            .timeline
            .read_all()
            .unwrap()
            .into_iter()
            .filter_map(|i| serde_json::from_str::<Value>(&i.raw).ok())
            .find(|v| v["clientMessageId"] == json!("alrm_prompt"))
            .expect("the route's own line is on the timeline");
        let channel = stored["channel"].as_str().expect("a channel");
        assert!(
            !BLOCK_READS.contains(&channel),
            "app_block reads {channel}, so the line would be a model input"
        );
        assert_eq!(stored["meta"]["kind"], json!("monitor"));
        // The alarm's own words on a channel the block reads: `meta.kind` alone keeps it out.
        st.timeline.record(NewItem {
            channel: "ios".into(),
            role: "lucina".into(),
            text: "NAS disk almost full\n!!!!! /var on nas is at 94 percent".into(),
            meta: Some(Meta::kind("monitor")),
            ..Default::default()
        });

        let block = crate::voice_thread::app_block(&st, Utc::now());
        assert!(block.contains("what is on the nas disk"), "{block}");
        assert!(!block.contains("NAS disk almost full"), "{block}");
        assert!(!block.contains("94 percent"), "{block}");
    }

    #[test]
    fn a_body_that_is_not_a_line_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let timeline = store(dir.path());
        for (name, value) in [
            ("id", json!("")),
            ("id", json!("has/slash")),
            ("key", json!("NAS Disk")),
            // A dot segment: the monitor's own route refuses it under the same rule.
            ("key", json!(".")),
            ("key", json!("..")),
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
        // A key with a dot in it is a key, and all four kinds are the monitor's own.
        let mut b = body("alrm_dots");
        b["key"] = json!("nas.disk:1-a_b");
        assert_eq!(
            line(dir.path(), &timeline, &b).unwrap()["stored"],
            json!(true)
        );
        for kind in secretary_core::validate::ALARM_KINDS {
            let mut b = body("alrm_kinds");
            b["kind"] = json!(kind);
            assert!(line(dir.path(), &timeline, &b).is_ok(), "{kind}");
        }
    }
}
