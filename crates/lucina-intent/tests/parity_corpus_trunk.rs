//! TC-C044 F5 (fix round 2): every case of the parity corpus answers on this branch what the trunk
//! port answers, for every field `lucina parity-parsers` compares.
//!
//! `tools/parity/parser-corpus.json` is read, never written. Each case goes through the same
//! functions as `crates/lucina-server/src/parity/parsers.rs::rust_case`, on the same fixed clock,
//! under both `Settings` the parity command runs with (`fast_chat` off, which is the default, and
//! on), and the answers are compared with `parity-corpus-trunk.json` — that same sweep run on this
//! branch's merge base, generated once and committed as the expected table.
//!
//! `selfDesc` is the one field of that comparison missing here: it comes from
//! `lucina_server::capabilities::looks_like_self_description`, outside this crate, and no commit of
//! this branch touches that file.
//!
//! The `now()` below is what the calendar parsers are handed, not the whole clock of the sweep: two
//! readers of the swept `reminderReq` take the wall clock, `heuristics::looks_like_timer` (a
//! `ParseOptions { now: Utc::now() }`, `heuristics.rs:47-57`) and `calendar::looks_like_event` /
//! `looks_like_dated_time` through `event_now()` (`calendar.rs:454`), and nothing in the tree lets a
//! test set either. What can therefore move on a run far from 2026-12-25 is a relative-duration case —
//! `tra 20 minuti`, `tonight`, `Timer 20 minutes` — not the corpus's absolute-day rows: `day_of_ex`
//! answers a `dd/mm` or `6 november` form with a literal remover for any year and both vetoes only ask
//! whether a day exists, not whether it has passed.
//!
//! Nor does this sweep see every shape the reminder rule has: no corpus case is over the 80-unit cap
//! with a clock time, none has a change verb beside an hour, and one of its six clock-time cases ends
//! in a `?`. `heuristics.rs`'s 130-row table test is the proof for those, and it is the review's own
//! two tables.

use chrono::{DateTime, TimeZone, Utc};
use lucina_intent::heuristics::{self as h, Settings};
use lucina_intent::{
    calendar as cal, domains, grocery, hints, mcp, notes, outfit, presence, tasks, tier0,
};
use serde_json::{json, Value};

const TZ: chrono_tz::Tz = chrono_tz::Europe::Rome;

/// The clock both TC-C044 fix rounds measured on: 12:00 Europe/Rome, 2026-12-25.
fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 25, 11, 0, 0).unwrap()
}

fn fixture() -> &'static str {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/parity-corpus-trunk.json"
    )
}

/// `(text, sessionId)` for every corpus case, in file order.
fn cases() -> Vec<(String, String)> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tools/parity/parser-corpus.json"
    );
    let raw = std::fs::read_to_string(path).expect("the parity corpus is readable");
    let json: Value = serde_json::from_str(&raw).expect("the parity corpus is JSON");
    json["cases"]
        .as_array()
        .expect("the parity corpus has a cases array")
        .iter()
        .map(|c| {
            (
                c["text"].as_str().unwrap_or("").to_owned(),
                c["sessionId"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect()
}

fn notes_json(n: Option<notes::NotesIntent>) -> Value {
    use notes::NotesIntent as N;
    match n {
        None => Value::Null,
        Some(N::Save {
            name,
            slug,
            title,
            content,
            more,
            lang,
        }) => {
            json!({"kind": "save", "name": name, "slug": slug, "title": title, "content": content, "more": more, "lang": lang})
        }
        Some(N::Read { name, lang }) => {
            json!({"kind": "read", "name": name, "slug": null, "title": null, "content": null, "more": null, "lang": lang})
        }
        Some(N::List { lang }) => {
            json!({"kind": "list", "name": null, "slug": null, "title": null, "content": null, "more": null, "lang": lang})
        }
        Some(N::Part {
            content,
            more,
            lang,
        }) => {
            json!({"kind": "part", "name": null, "slug": null, "title": null, "content": content, "more": more, "lang": lang})
        }
    }
}

/// This crate's answers for one phrase, in the Node script's shape.
fn answers(text: &str, session: &str, s: &Settings) -> Value {
    let t0 = tier0::classify_tier0(text, "", s);
    let g = grocery::parse_grocery_intent(text);
    let cc = cal::parse_create(text, now(), TZ);
    json!({
        "tier0": t0.map(|c| json!({"intent": c.intent, "confidence": c.confidence, "reply_mode": c.reply_mode,
            "scope": if c.intent == "list_reminders" { json!(c.scope) } else { Value::Null }})),
        "grocery": g.map(|g| json!({
            "intent": g.intent, "rawProduct": g.raw_product, "product": g.product.map(|p| p.id),
            "store": g.store.map(|s| s.display_name), "quantity": g.quantity, "unit": g.unit,
        })),
        "notes": notes_json(notes::parse_notes_intent(text, false)),
        "notesPending": notes::parse_notes_intent(text, true).map(|n| match n {
            notes::NotesIntent::Save { .. } => "save", notes::NotesIntent::Read { .. } => "read",
            notes::NotesIntent::List { .. } => "list", notes::NotesIntent::Part { .. } => "part",
        }),
        "outfit": outfit::parse_outfit_intent(text).map(|o| json!({"outfit": o.outfit, "hair": o.hair, "lang": o.lang})),
        "calQuestion": cal::parse_question(text, now(), TZ).map(|q| json!({"from": q.from, "to": q.to, "week": q.week, "lang": q.lang})),
        "calCreate": match &cc {
            None => Value::Null,
            Some(Err((e, l))) => json!({"error": e, "lang": l}),
            Some(Ok(c)) => json!({"event": c.event, "allDay": c.all_day, "lang": c.lang}),
        },
        "calConfirm": match &cc { Some(Ok(c)) => json!(cal::confirm_question(c, TZ)), _ => Value::Null },
        "mcp": mcp::turn_info(session, text).map(|m| json!({"caller": m.caller, "text": m.text})),
        "presenceQ": presence::is_presence_question(text),
        "reminderReq": h::looks_like_reminder_request(text),
        "reminderList": h::looks_like_reminder_list(text),
        "scope": h::reminder_list_scope(text),
        "complex": h::looks_like_complex(text, s),
        "recall": h::explicit_recall(text),
        "travel": h::looks_like_travel_info(text),
        "actionable": h::looks_like_actionable(text),
        "storeNote": notes::looks_like_store_note(text),
        "logInspect": tier0::looks_like_direct_log_inspect(text),
        "yesno": cal::classify_yes_no(text),
        "lang": hints::detect_language(text),
        "hints": hints::append_capability_hints("Ok, ci penso io.", text, true),
        "domains": domains::read_domains(text, now(), TZ, false),
        "tasks": tasks::parse_tasks_intent(text).map(|i| json!({"kind": i.kind.as_str(), "lang": i.lang, "text": i.text, "what": i.what, "date": i.date})),
    })
}

/// The two settings `lucina parity-parsers` can be run with (`main.rs` builds one from the flag).
fn both_settings() -> [(&'static str, Settings); 2] {
    [
        (
            "default",
            Settings {
                fast_chat: false,
                ..Settings::default()
            },
        ),
        (
            "fast",
            Settings {
                fast_chat: true,
                ..Settings::default()
            },
        ),
    ]
}

fn case_answers(text: &str, session: &str) -> Vec<(&'static str, Value)> {
    both_settings()
        .iter()
        .map(|(k, s)| (*k, answers(text, session, s)))
        .collect()
}

/// JSON equality with numbers compared as f64, as the parity comparison itself does.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            (x.as_f64().unwrap_or(f64::NAN) - y.as_f64().unwrap_or(f64::NAN)).abs() < 1e-9
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w))
        }
        _ => a == b,
    }
}

#[test]
fn every_corpus_case_keeps_the_trunk_answers() {
    let raw =
        std::fs::read_to_string(fixture()).expect("the trunk table is committed next to this test");
    let table: Vec<Value> = serde_json::from_str(&raw).expect("the trunk table is a JSON array");
    let cases = cases();
    assert_eq!(
        table.len(),
        cases.len(),
        "the trunk table covers a different number of cases than the corpus"
    );

    let mut diffs: Vec<String> = Vec::new();
    for (i, (text, session)) in cases.iter().enumerate() {
        let row = &table[i];
        assert_eq!(
            row["text"].as_str().unwrap_or(""),
            text,
            "case #{i} of the table is not the case #{i} of the corpus"
        );
        let row_session = row["session"].as_str().unwrap_or("");
        assert_eq!(row_session, session, "case #{i} lost its sessionId");
        for (setting, got) in case_answers(text, session) {
            let want = &row["answers"][setting];
            for (field, want_v) in want.as_object().expect("a table row is an object") {
                let got_v = &got[field];
                if !same(want_v, got_v) {
                    diffs.push(format!(
                        "#{i} {text:?} [{setting}] {field}: trunk={want_v} branch={got_v}"
                    ));
                }
            }
            assert_eq!(
                got.as_object().map(|o| o.len()),
                want.as_object().map(|o| o.len()),
                "#{i} {text:?} [{setting}] answers a different set of fields than the table"
            );
        }
    }
    assert!(
        diffs.is_empty(),
        "{} parity-corpus cases answer differently from trunk:\n{}",
        diffs.len(),
        diffs.join("\n")
    );
}
