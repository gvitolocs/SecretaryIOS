//! The Secretary chat bridges to secretary-server, as the Node Lucina runs
//! them in front of the planner (`src/notes-bridge.js`,
//! `src/calendar-bridge.js`, `src/tasks-bridge.js`, `src/avatar-outfit.js`,
//! `src/app-notify.js`):
//! deterministic parsing (crate `lucina-intent`), one HTTP call with the
//! service token, fixed it/en/da replies.
//!
//! secretary-server: `LUCINA_SECRETARY_SERVER_URL` + the token in
//! `LUCINA_SECRETARY_SERVICE_TOKEN_FILE` (read per call). Missing either is
//! `not_configured`, as in Node.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use lucina_intent::calendar::{self as cal, Create};
use lucina_intent::calendar_event as ev;
use lucina_intent::name_match::PersonAliases;
use lucina_intent::notes::{self as nt, NotesIntent};
use lucina_intent::outfit::{self, LookIntent};
use lucina_intent::tasks as tk;
use reqwest::Method;
use serde_json::{json, Value};

pub const PART_TTL: Duration = Duration::from_secs(30 * 60);
/// How long the Undo of a calendar event created from a chat stays available.
pub const CALENDAR_UNDO_TTL: Duration = Duration::from_secs(cal::UNDO_MINUTES as u64 * 60);
const LIST_CACHE: Duration = Duration::from_secs(60);
const CALL_TIMEOUT: Duration = Duration::from_secs(8);

/// One secretary-server answer (`{ok, status, code, data}` as in Node).
#[derive(Debug, Clone)]
pub struct Answer {
    pub ok: bool,
    pub status: u16,
    pub code: String,
    pub data: Value,
}

impl Answer {
    fn err(code: &str) -> Self {
        Self {
            ok: false,
            status: 0,
            code: code.into(),
            data: Value::Null,
        }
    }
}

/// secretary-server with Lucina's service token.
#[derive(Clone)]
pub struct Secretary {
    pub http: reqwest::Client,
    pub url: Option<String>,
    pub token_file: Option<PathBuf>,
}

impl Secretary {
    fn token(&self) -> Option<String> {
        let p = self.token_file.as_ref()?;
        std::fs::read_to_string(p)
            .ok()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
    }

    pub async fn call(&self, method: Method, path: &str, body: Option<&Value>) -> Answer {
        let (Some(url), Some(token)) =
            (self.url.as_deref().filter(|u| !u.is_empty()), self.token())
        else {
            return Answer::err("not_configured");
        };
        let mut req = self
            .http
            .request(method, format!("{}{path}", url.trim_end_matches('/')))
            .bearer_auth(token)
            .header("accept", "application/json")
            .timeout(CALL_TIMEOUT);
        if let Some(b) = body {
            req = req.json(b);
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let data: Value = resp.json().await.unwrap_or(Value::Null);
                if (200..300).contains(&status) {
                    Answer {
                        ok: true,
                        status,
                        code: String::new(),
                        data,
                    }
                } else {
                    let code = data["error"]["code"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("http_{status}"));
                    Answer {
                        ok: false,
                        status,
                        code,
                        data,
                    }
                }
            }
            Err(e) if e.is_timeout() => Answer::err("timeout"),
            Err(_) => Answer::err("unreachable"),
        }
    }
}

pub(crate) fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn seg(key: &str) -> String {
    enc(&key.trim().to_lowercase())
}

/// What a bridge turn produced.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub reply: String,
    pub action: String,
    pub action_result: String,
    pub meta: Option<lucina_store::timeline::Meta>,
    /// Notes: a note to answer from (the caller generates the reply).
    pub read_note: Option<Value>,
    /// Notes: a saved note for Honcho.
    pub memory_note: Option<Value>,
    /// Calendar: the events the answer was made from (place blocks).
    pub events: Vec<Value>,
    /// Calendar: the answer is an agenda (one sentence, then a card per event).
    pub agenda: Option<crate::agenda::Agenda>,
    /// The reply's own buttons (the Undo of a calendar event just created).
    pub routes: Vec<Value>,
}

fn meta_note(slug: &str) -> lucina_store::timeline::Meta {
    lucina_store::timeline::Meta {
        slug: Some(slug.to_owned()),
        ..lucina_store::timeline::Meta::kind("note")
    }
}

/// A calendar event created from a chat, kept for its Undo.
#[derive(Debug, Clone)]
struct Created {
    id: String,
    title: String,
    lang: &'static str,
}

/// In-memory bridge state: multi-part saves, the calendar events created in
/// the last 10 minutes (per session, for the Undo), the notes list cache.
#[derive(Default)]
pub struct BridgeState {
    parts: Mutex<HashMap<String, (String, Instant)>>,
    calendar: Mutex<HashMap<String, (Created, Instant)>>,
    notes_cache: Mutex<Option<(Instant, Vec<Value>)>>,
}

impl BridgeState {
    /// The note a "parte 2" in this session continues, or "".
    pub fn pending_part(&self, session: &str) -> String {
        let map = self.parts.lock().unwrap_or_else(|e| e.into_inner());
        map.get(session)
            .filter(|(_, at)| at.elapsed() <= PART_TTL)
            .map(|(s, _)| s.clone())
            .unwrap_or_default()
    }

    fn remember_part(&self, session: &str, slug: &str) {
        let mut map = self.parts.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, (_, at)| at.elapsed() <= PART_TTL);
        map.insert(session.to_owned(), (slug.to_owned(), Instant::now()));
    }

    fn clear_part(&self, session: &str) {
        self.parts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session);
    }
}

// ---------------------------------------------------------------- notes

/// `handleNotesTurn`. Never fails: errors become replies.
/// `findNote`: a note by slug, else the best search hit for a title or words.
pub async fn find_note(s: &Secretary, name: &str) -> Answer {
    let key = Some(nt::slugify(name))
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| name.to_owned());
    let r = s
        .call(Method::GET, &format!("/v1/notes/{}", seg(&key)), None)
        .await;
    if r.ok || r.status != 404 {
        return r;
    }
    let found = s
        .call(
            Method::GET,
            &format!("/v1/notes?limit=1&q={}", enc(name)),
            None,
        )
        .await;
    match found
        .ok
        .then(|| found.data["notes"][0]["slug"].as_str().map(str::to_owned))
        .flatten()
    {
        Some(slug) => {
            s.call(Method::GET, &format!("/v1/notes/{}", seg(&slug)), None)
                .await
        }
        None => r,
    }
}

pub async fn notes_turn(
    s: &Secretary,
    st: &BridgeState,
    intent: &NotesIntent,
    session: &str,
    source: &str,
) -> Outcome {
    let lang = lucina_intent::lang::ReplyLang::from_code(intent.lang());
    let out = |reply: String, action_result: String| Outcome {
        reply,
        action: "notes".into(),
        action_result,
        ..Outcome::default()
    };
    match intent {
        NotesIntent::List { .. } => {
            let r = s
                .call(Method::GET, "/v1/notes?limit=30&archived=exclude", None)
                .await;
            if !r.ok {
                return out(
                    nt::reply_read_failed(lang, &r.code),
                    format!("[notes list failed: {}]", r.code),
                );
            }
            let notes = r.data["notes"].as_array().cloned().unwrap_or_default();
            if notes.is_empty() {
                return out(nt::reply_none(lang).into(), "[notes: none]".into());
            }
            let lines: Vec<String> = notes
                .iter()
                .map(|n| {
                    format!(
                        "• {}{} ({})",
                        if n["pinned"].as_bool().unwrap_or(false) {
                            "📌 "
                        } else {
                            ""
                        },
                        n["title"].as_str().unwrap_or(""),
                        n["slug"].as_str().unwrap_or("")
                    )
                })
                .collect();
            Outcome {
                meta: Some(lucina_store::timeline::Meta::kind("notes")),
                ..out(
                    nt::reply_list(lang, notes.len(), &lines.join("\n")),
                    format!("[notes listed: {}]", notes.len()),
                )
            }
        }
        NotesIntent::Read { name, .. } => {
            let r = find_note(s, name).await;
            if !r.ok {
                if r.status == 404 {
                    let all = s.call(Method::GET, "/v1/notes?limit=10", None).await;
                    let names = if all.ok {
                        all.data["notes"]
                            .as_array()
                            .map(|l| {
                                l.iter()
                                    .filter_map(|n| n["slug"].as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    return out(
                        nt::reply_not_found(lang, name, &names),
                        "[note not found]".into(),
                    );
                }
                return out(
                    nt::reply_read_failed(lang, &r.code),
                    format!("[note read failed: {}]", r.code),
                );
            }
            let slug = r.data["slug"].as_str().unwrap_or("").to_owned();
            Outcome {
                action: "notes".into(),
                action_result: format!("[note read: {slug}]"),
                meta: Some(meta_note(&slug)),
                read_note: Some(r.data),
                ..Outcome::default()
            }
        }
        NotesIntent::Save {
            name,
            slug,
            title,
            content,
            more,
            ..
        } => {
            let content = content.trim();
            if content.is_empty() {
                return out(
                    nt::reply_ask_content(lang, name),
                    "[note: no content]".into(),
                );
            }
            if content.len() > nt::MAX_NOTE_BYTES {
                return out(nt::reply_too_long(lang).into(), "[note too long]".into());
            }
            let content = content.replace("\r\n", "\n").replace('\r', "\n");
            let mut body = json!({"title": if title.is_empty() { "Nota" } else { title.as_str() }, "content": content, "source": source});
            if !slug.is_empty() {
                body["slug"] = json!(slug);
            }
            let mut r = s.call(Method::POST, "/v1/notes", Some(&body)).await;
            let mut existed = false;
            if !r.ok && r.code == "slug_taken" {
                existed = true;
                r = s
                    .call(
                        Method::POST,
                        &format!("/v1/notes/{}/append", seg(slug)),
                        Some(&json!({"content": content, "separator": "\n\n", "source": source})),
                    )
                    .await;
            }
            if !r.ok {
                let reply = if r.code == "note_too_large" {
                    nt::reply_too_long(lang).to_owned()
                } else {
                    nt::reply_failed(lang, &r.code)
                };
                return out(reply, format!("[note save failed: {}]", r.code));
            }
            let saved_slug = r.data["slug"].as_str().unwrap_or("").to_owned();
            if *more {
                st.remember_part(session, &saved_slug);
            }
            tracing::info!(slug = %saved_slug, chars = content.chars().count(), %source, existed, "lucina note saved");
            let v = nt::view(&r.data);
            Outcome {
                reply: if existed {
                    nt::reply_existed(lang, &v)
                } else {
                    nt::reply_saved(lang, &v, *more)
                },
                action: "notes".into(),
                action_result: format!(
                    "[note {}: {saved_slug}]",
                    if existed { "appended" } else { "saved" }
                ),
                meta: Some(meta_note(&saved_slug)),
                memory_note: Some(r.data),
                read_note: None,
                events: Vec::new(),
                agenda: None,
                routes: Vec::new(),
            }
        }
        NotesIntent::Part { content, more, .. } => {
            let content = content.trim();
            if content.is_empty() {
                return out(nt::reply_ask_content(lang, ""), "[note: no content]".into());
            }
            if content.len() > nt::MAX_NOTE_BYTES {
                return out(nt::reply_too_long(lang).into(), "[note too long]".into());
            }
            let content = content.replace("\r\n", "\n").replace('\r', "\n");
            let slug = st.pending_part(session);
            let r = s
                .call(
                    Method::POST,
                    &format!("/v1/notes/{}/append", seg(&slug)),
                    Some(&json!({"content": content, "separator": "\n\n", "source": source})),
                )
                .await;
            if !r.ok {
                let reply = if r.code == "note_too_large" {
                    nt::reply_too_long(lang).to_owned()
                } else {
                    nt::reply_failed(lang, &r.code)
                };
                return out(reply, format!("[note append failed: {}]", r.code));
            }
            if *more {
                st.remember_part(session, &slug);
            } else {
                st.clear_part(session);
            }
            Outcome {
                reply: nt::reply_appended(lang, &nt::view(&r.data), *more),
                action: "notes".into(),
                action_result: format!("[note appended: {slug}]"),
                meta: Some(meta_note(&slug)),
                memory_note: Some(r.data),
                read_note: None,
                events: Vec::new(),
                agenda: None,
                routes: Vec::new(),
            }
        }
    }
}

/// `buildNotesContext`: the notes the prompt names, or "".
pub async fn notes_context(s: &Secretary, st: &BridgeState, prompt: &str) -> String {
    let cached = {
        let c = st.notes_cache.lock().unwrap_or_else(|e| e.into_inner());
        c.as_ref()
            .filter(|(at, _)| at.elapsed() < LIST_CACHE)
            .map(|(_, l)| l.clone())
    };
    let list = match cached {
        Some(l) => l,
        None => {
            let r = s.call(Method::GET, "/v1/notes?limit=200", None).await;
            if !r.ok {
                return String::new();
            }
            let l = r.data["notes"].as_array().cloned().unwrap_or_default();
            *st.notes_cache.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((Instant::now(), l.clone()));
            l
        }
    };
    let hits = nt::mentioned_notes(prompt, &list);
    let mut blocks = Vec::new();
    for h in hits {
        let slug = h["slug"].as_str().unwrap_or("");
        let r = s
            .call(Method::GET, &format!("/v1/notes/{}", seg(slug)), None)
            .await;
        if r.ok {
            let block = nt::render_note_context(&r.data, nt::MAX_CONTEXT_CHARS);
            let block = lucina_secrets::labelled::mask(&block).into_owned();
            // A slug made from a first line that holds a token.
            blocks.push(if lucina_secrets::labelled::slug_holds_token(slug) {
                block.replace(slug, r.data["id"].as_str().unwrap_or("note"))
            } else {
                block
            });
        }
    }
    if blocks.is_empty() {
        String::new()
    } else {
        format!(
            "Owner notes named in this message (Secretary app, Notes):\n{}",
            blocks.join("\n\n")
        )
    }
}

// ---------------------------------------------------------------- calendar

pub(crate) async fn events(s: &Secretary, from: &str, to: &str) -> Answer {
    s.call(
        Method::GET,
        &format!("/v1/calendar/events?from={}&to={}", enc(from), enc(to)),
        None,
    )
    .await
}

/// Who asked for a calendar event in a chat turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarCaller {
    /// The owner's own message (his app, his Telegram/Discord DMs, voice), on `channel`:
    /// the event is created at once, with an Undo.
    Owner { channel: String },
    /// One of the owner's assistant apps through trusted Lucina MCP (`mcp:<caller>`): a
    /// client, not the owner himself, so the event is a proposal he confirms in Links.
    Client { from: String },
    /// A guarded turn (an agent's MCP turn, someone else in a channel): refused, the
    /// agent files a proposal with the `calendar_create` MCP tool instead.
    Guarded,
}

/// The Undo button of a direct create (the clients send its text back as the owner's message).
pub fn undo_action(lang: &str) -> Value {
    let (label, text) = cal::undo_action(lang);
    json!({"id": "calendar-undo", "label": label, "emoji": "↩️", "kind": "reply", "payload": {"text": text}})
}

/// Files `created` as a proposal in Links (`reason`: why it was not created directly).
async fn propose(s: &Secretary, created: &Create, from: &str, reason: Option<&str>) -> Answer {
    let mut body = created.event.clone();
    body["from"] = json!(from.chars().take(64).collect::<String>());
    if let Some(r) = reason {
        body["reason"] = json!(r);
    }
    s.call(Method::POST, "/v1/calendar/proposals", Some(&body))
        .await
}

/// A calendar part of a chat turn: `Err(blocked)` for a guarded create.
pub async fn calendar_turn(
    s: &Secretary,
    st: &BridgeState,
    message: &str,
    session: &str,
    caller: &CalendarCaller,
    now: DateTime<Utc>,
    tz: Tz,
) -> Option<Result<Outcome, &'static str>> {
    let key = if session.is_empty() {
        "default"
    } else {
        session
    }
    .to_owned();
    let out = |reply: String, action: &str, action_result: String| Outcome {
        reply,
        action: action.into(),
        action_result,
        meta: Some(lucina_store::timeline::Meta::kind("calendar")),
        ..Outcome::default()
    };
    // "annulla" / "undo" right after a direct create: the event comes off the calendar.
    if matches!(caller, CalendarCaller::Owner { .. }) && cal::is_undo(message) {
        let undo = {
            let mut map = st.calendar.lock().unwrap_or_else(|e| e.into_inner());
            map.retain(|_, (_, at)| at.elapsed() < CALENDAR_UNDO_TTL);
            map.remove(&key)
        };
        if let Some((c, _)) = undo {
            let r = s
                .call(
                    Method::DELETE,
                    &format!("/v1/calendar/events/{}?confirm=true", enc(&c.id)),
                    None,
                )
                .await;
            return Some(Ok(if r.ok {
                out(
                    cal::undone_text(c.lang, &c.title),
                    "calendar_undo",
                    format!("[calendar event removed: {}]", c.title),
                )
            } else {
                out(
                    cal::undo_failed_text(c.lang, &r.code),
                    "calendar_undo",
                    format!("[calendar undo failed: {}]", r.code),
                )
            }));
        }
    }
    // "Aggiungi al calendario …", or an event said plainly ("Mentor session 6 november at
    // 12:30"); one the event parser cannot complete goes on to the planner.
    let parsed = cal::parse_create(message, now, tz)
        .or_else(|| cal::parse_event(message, now, tz).filter(Result::is_ok));
    // A create whose name is the owner's whole sentence (a correction of one hour for another)
    // names no event: the rule cannot tell the event from the words around it, so the planner,
    // which sees the recent turns, is asked for the name. A guarded caller is refused here, as
    // below, and never costs a planner call.
    let parsed = match parsed {
        Some(Ok(c))
            if *caller != CalendarCaller::Guarded
                && ev::title_is_sentence(c.event["title"].as_str().unwrap_or(""), message) =>
        {
            tracing::info!(
                target: "lucina_chat::calendar",
                event = "title_replan",
                words = message.split_whitespace().count()
            );
            None
        }
        p => p,
    };
    if let Some(parsed) = parsed {
        if *caller == CalendarCaller::Guarded {
            return Some(Err("calendar.create"));
        }
        let created = match parsed {
            Err((error, lang)) => {
                return Some(Ok(out(
                    cal::text(lang, "unclear").into(),
                    "calendar_create",
                    format!("[calendar create unclear: {error}]"),
                )))
            }
            Ok(c) => c,
        };
        return Some(Ok(create_event(s, st, created, key, caller, tz).await));
    }
    calendar_read(s, message, now, tz).await.map(Ok)
}

/// The link a reply gives to a created event: the Calendar tab for Lucina's own calendar,
/// the Google Calendar page for a Google event.
fn event_link(s: &Secretary, event: &Value) -> Option<String> {
    if let Some(u) = event["url"].as_str().filter(|u| u.starts_with("https://")) {
        return Some(u.to_owned());
    }
    let id = event["id"].as_str().filter(|i| i.starts_with("lucina:"))?;
    let base = s.url.as_deref()?.trim_end_matches('/');
    base.starts_with("https://")
        .then(|| format!("{base}/calendar?event={}", enc(id)))
}

/// Creates `created` for `caller` (not a guarded one): directly for the owner, with an Undo
/// for the chat `key`; a proposal for one of his clients, or when the write fails.
pub async fn create_event(
    s: &Secretary,
    st: &BridgeState,
    created: Create,
    key: String,
    caller: &CalendarCaller,
    tz: Tz,
) -> Outcome {
    let out = |reply: String, action: &str, action_result: String| Outcome {
        reply,
        action: action.into(),
        action_result,
        meta: Some(lucina_store::timeline::Meta::kind("calendar")),
        ..Outcome::default()
    };
    let title = created.event["title"].as_str().unwrap_or("").to_owned();
    let channel = match caller {
        CalendarCaller::Owner { channel } => channel,
        CalendarCaller::Client { from } => {
            let p = propose(s, &created, from, None).await;
            return if p.ok {
                out(
                    cal::proposed_text(&created, tz, None),
                    "calendar_create",
                    format!("[calendar event proposed: {title}]"),
                )
            } else {
                out(
                    cal::create_failed_text(created.lang, &p.code),
                    "calendar_create",
                    format!("[calendar proposal failed: {}]", p.code),
                )
            };
        }
        CalendarCaller::Guarded => {
            return out(
                cal::text(created.lang, "unclear").into(),
                "calendar_create",
                "[calendar create refused: guarded turn]".into(),
            )
        }
    };
    let r = s
        .call(Method::POST, "/v1/calendar/events", Some(&created.event))
        .await;
    let event = r.data.get("event").filter(|e| e.is_object()).cloned();
    if let (true, Some(event)) = (r.ok, event) {
        let id = event["id"].as_str().unwrap_or("").to_owned();
        let mut routes = Vec::new();
        if !id.is_empty() {
            st.calendar
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    key,
                    (
                        Created {
                            id,
                            title: title.clone(),
                            lang: created.lang,
                        },
                        Instant::now(),
                    ),
                );
            routes.push(undo_action(created.lang));
        }
        return Outcome {
            routes,
            events: vec![event.clone()],
            ..out(
                cal::added_text(&created, tz, event_link(s, &event).as_deref()),
                "calendar_create",
                format!("[calendar event created: {title}]"),
            )
        };
    }
    // Not connected, or Google failed: a proposal in Links, and the reply says why.
    let code = if r.ok {
        "no_event".to_owned()
    } else {
        r.code.clone()
    };
    let reason = cal::reason_text(created.lang, &code);
    let channel = if channel.is_empty() {
        "chat"
    } else {
        channel.as_str()
    };
    let p = propose(s, &created, &format!("lucina:{channel}"), Some(&reason)).await;
    if p.ok {
        return out(
            cal::proposed_text(&created, tz, Some(&reason)),
            "calendar_create",
            format!("[calendar create failed: {code}; proposed instead]"),
        );
    }
    let reply = if code == "google_reconnect_needed" || code == "google_not_connected" {
        cal::text(created.lang, "reconnect").to_owned()
    } else {
        cal::create_failed_text(created.lang, &code)
    };
    out(
        reply,
        "calendar_create",
        format!("[calendar create failed: {code}]"),
    )
}

fn calendar_outcome(reply: String, action_result: String) -> Outcome {
    Outcome {
        reply,
        action: "calendar".into(),
        action_result,
        meta: Some(lucina_store::timeline::Meta::kind("calendar")),
        ..Outcome::default()
    }
}

/// A calendar read: the events of the days asked ("cosa ho domani?") or the event asked about
/// ("dove si tiene la Hack Night di domani?"). `None` when the text is neither, or when no event
/// matches the one asked about (the planner then answers with [`calendar_context`]).
pub async fn calendar_read(
    s: &Secretary,
    message: &str,
    now: DateTime<Utc>,
    tz: Tz,
) -> Option<Outcome> {
    if let Some(q) = cal::parse_question(message, now, tz) {
        let r = events(s, &q.from, &q.to).await;
        if !r.ok {
            return Some(calendar_outcome(
                cal::text(q.lang, "unavailable").into(),
                format!("[calendar unavailable: {}]", r.code),
            ));
        }
        let evs = r.data["events"].as_array().cloned().unwrap_or_default();
        let mut reply = cal::format_answer(&q, &evs, now, tz);
        let mut sentence = (!evs.is_empty()).then(|| ev::listing_sentence(&q, evs.len(), now, tz));
        if r.data["sources"]["google"]["status"] == "reconnect" {
            reply.push_str(cal::text(q.lang, "reconnect_note"));
            if let Some(s) = sentence.as_mut() {
                s.push_str(cal::text(q.lang, "reconnect_note"));
            }
        }
        let action_result = format!("[calendar {}..{}: {} events]", q.from, q.to, evs.len());
        return Some(Outcome {
            events: evs,
            agenda: sentence.map(|sentence| crate::agenda::Agenda {
                sentence,
                lang: q.lang,
            }),
            ..calendar_outcome(reply, action_result)
        });
    }
    let q = ev::parse_event_question(message, now, tz)?;
    // Unreachable calendar: the planner answers, told so by [`calendar_context`].
    let r = events(s, &q.from, &q.to).await;
    if !r.ok {
        return None;
    }
    let evs = r.data["events"].as_array().cloned().unwrap_or_default();
    let aliases = person_aliases(&q);
    let hits = ev::select_with(&q, &evs, now, tz, &aliases);
    let first = hits.first()?;
    let sentence = ev::answer_sentence(first, now, tz, q.lang);
    let action_result = format!(
        "[calendar event \"{}\" {}..{}: {} of {} events]",
        q.topic,
        q.from,
        q.to,
        hits.len(),
        evs.len()
    );
    Some(Outcome {
        agenda: Some(crate::agenda::Agenda {
            sentence: sentence.clone(),
            lang: q.lang,
        }),
        events: hits,
        ..calendar_outcome(sentence, action_result)
    })
}

/// `buildCalendarContext`: the events a calendar question asks about.
pub async fn calendar_context(s: &Secretary, prompt: &str, now: DateTime<Utc>, tz: Tz) -> String {
    let Some(q) = cal::parse_question(prompt, now, tz) else {
        return event_context(s, prompt, now, tz).await;
    };
    let r = events(s, &q.from, &q.to).await;
    if !r.ok {
        return format!(
            "Calendar ({}..{}): unavailable right now; do not guess appointments.",
            q.from, q.to
        );
    }
    let evs = r.data["events"].as_array().cloned().unwrap_or_default();
    let lines = cal::event_lines(&evs, tz, "en");
    let range = if q.from == q.to {
        q.from.clone()
    } else {
        format!("{}..{}", q.from, q.to)
    };
    format!(
        "Giuseppe's calendar {range} ({}, Google + iPhone + subscriptions): {}. Answer from this list only.",
        tz.name(),
        if lines.is_empty() { "nothing scheduled".to_owned() } else { lines.join("; ") }
    )
}

/// Where the owner's "X is Y" statements about names are kept: `person-aliases.json` next to
/// the other state of this server (`LUCINA_DATA_DIR`, as in [`crate::config`]).
fn person_aliases_path() -> PathBuf {
    let dir = std::env::var("LUCINA_DATA_DIR").unwrap_or_else(|_| "data".into());
    PathBuf::from(dir)
        .join("lucina-rs")
        .join("person-aliases.json")
}

/// The names the owner said are one person, read on every event question. When the question
/// itself says it ("the meeting Therese è Teresa"), the pair is saved first, so a later question
/// naming only one of them finds the event too.
fn person_aliases(q: &ev::EventQuestion) -> PersonAliases {
    static WRITE: Mutex<()> = Mutex::new(());
    let path = person_aliases_path();
    if q.kind == ev::EventKind::Named {
        if let Some((a, b)) = lucina_intent::name_match::alias_to_remember(&q.topic) {
            let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = PersonAliases::remember(&path, &a, &b) {
                tracing::warn!(error = %e, "person alias not saved");
            }
        }
    }
    PersonAliases::load(&path)
}

/// The calendar's answer to a question about one event, for the planner: the matching events,
/// or that none matches (so the model never answers it from memory or notes).
async fn event_context(s: &Secretary, prompt: &str, now: DateTime<Utc>, tz: Tz) -> String {
    let Some(q) = ev::parse_event_question(prompt, now, tz) else {
        return String::new();
    };
    let r = events(s, &q.from, &q.to).await;
    if !r.ok {
        return format!(
            "Calendar ({}..{}): unavailable right now; do not guess appointments.",
            q.from, q.to
        );
    }
    let evs = r.data["events"].as_array().cloned().unwrap_or_default();
    let aliases = person_aliases(&q);
    let hits = ev::select_with(&q, &evs, now, tz, &aliases);
    if hits.is_empty() {
        return ev::no_match_context_in(&q, &evs, now, tz);
    }
    format!(
        "Giuseppe's calendar, events matching \"{}\" ({}): {}. Answer from this list only.",
        q.topic,
        tz.name(),
        cal::event_lines(&hits, tz, "en").join("; ")
    )
}

/// `eventsForBriefing`: the day's events (empty when unavailable).
pub async fn events_for_briefing(s: &Secretary, date: &str) -> Vec<Value> {
    let r = events(s, date, date).await;
    if r.ok {
        r.data["events"].as_array().cloned().unwrap_or_default()
    } else {
        Vec::new()
    }
}

// ---------------------------------------------------------------- outfit

/// `changeOutfit`: save the look, answer in the request's language.
pub async fn change_look(s: &Secretary, i: &LookIntent) -> Outcome {
    let r = s
        .call(Method::PUT, "/v1/avatar", Some(&outfit::patch_for(i)))
        .await;
    let result: Result<(), &str> = if r.ok { Ok(()) } else { Err(r.code.as_str()) };
    if let Err(code) = result {
        if !code.starts_with("unknown_") {
            tracing::warn!(status = r.status, %code, "avatar look change failed");
        }
    }
    let (reply, saved) = outfit::reply_for(i, result);
    Outcome {
        reply,
        action: "avatar_outfit".into(),
        action_result: outfit::action_result(i, result),
        meta: saved.then(|| lucina_store::timeline::Meta {
            outfit: if i.hair.is_some() {
                None
            } else {
                i.outfit.clone()
            },
            hair: i.hair.clone(),
            ..lucina_store::timeline::Meta::kind("avatar_outfit")
        }),
        ..Outcome::default()
    }
}

// ---------------------------------------------------------------- notify

/// `notifyApp` (`POST /v1/notify`), best effort with one retry on a network
/// error or 5xx. Used by the reminder scheduler when it moves to Rust.
pub async fn notify(s: &Secretary, body: &Value) -> Answer {
    let mut last = Answer::err("unreachable");
    for attempt in 0..2 {
        let r = s.call(Method::POST, "/v1/notify", Some(body)).await;
        if r.ok || (r.status > 0 && r.status < 500) {
            // A 4xx is an answer (bad body, quiet hours…): the path works.
            crate::delivery_monitor::record_notify(true);
            return r;
        }
        last = r;
        if attempt == 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    tracing::warn!(status = last.status, code = %last.code, "app notification failed");
    crate::delivery_monitor::record_notify(false);
    last
}

// ---------------------------------------------------------------- tasks

/// `/v1/tasks/state?view=…` (`fetchTasks`).
async fn fetch_tasks(s: &Secretary, view: &str, query: Option<&str>, tz: Tz) -> Answer {
    let mut path = format!(
        "/v1/tasks/state?view={}&timezone={}",
        enc(view),
        enc(tz.name())
    );
    if let Some(q) = query {
        path.push_str(&format!("&query={}", enc(q)));
    }
    s.call(Method::GET, &path, None).await
}

/// `POST /v1/tasks/command` (`taskCommand`), with a fresh op id.
async fn task_command(s: &Secretary, command: Value, tz: Tz) -> Answer {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let mut ms = Utc::now().timestamp_millis().max(0) as u64;
    let mut b36 = Vec::new();
    loop {
        b36.push(char::from_digit((ms % 36) as u32, 36).unwrap_or('0'));
        ms /= 36;
        if ms == 0 {
            break;
        }
    }
    let ts: String = b36.into_iter().rev().collect();
    let op_id = format!("lucina-rs-{ts}-{}-{n}", std::process::id());
    let body = json!({"op_id": op_id, "timezone": tz.name(), "command": command});
    s.call(Method::POST, "/v1/tasks/command", Some(&body)).await
}

fn tasks_outcome(reply: String, action: &str, action_result: String) -> Outcome {
    Outcome {
        reply,
        action: action.into(),
        action_result,
        meta: Some(lucina_store::timeline::Meta::kind("tasks")),
        ..Outcome::default()
    }
}

fn game_base() -> Option<String> {
    if std::env::var("LUCINA_GAME")
        .map(|v| v.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
    {
        return None;
    }
    let base = std::env::var("LUCINA_GAME_URL").unwrap_or_else(|_| "http://127.0.0.1:18767".into());
    Some(base.trim_end_matches('/').to_owned())
}

/// What the chat brain is told about her own playing self: identity, the actions, and the live game state.
pub const GAME_IDENTITY: &str = "This Pokémon Red run is YOU: your own playing self (the same Lucina) playing on nezopt through the game tools while Giuseppe watches. Never deny being the player and never say you cannot see the game: the state below is live. From chat you do not press buttons yourself; your playing self acts in its own turn loop, and you can pass it advice. When Giuseppe gives in-game advice or an instruction for the run (even without saying Pokémon, e.g. \"that was a tree to cut, go back there\"), choose {\"action\":\"game_hint\",\"text\":\"<his advice as one clear instruction to your playing self, in English>\",\"ack\":\"<short reply in English (Danish when he writes Danish; never Italian) saying you passed it to your playing self>\"}. To start or resume the run choose {\"action\":\"game_start\"}; to pause it {\"action\":\"game_pause\"} (only when he asks). Questions about the game (where are you, how is it going, why did you do that) are a normal reply from this state, in your own words. If he asks you to look up how to progress (next badge, an item, a blocked path), use your own Pokémon Red knowledge and pass the concrete next step to your playing self as game_hint.";

/// Live summary of Lucina's Pokémon Red run for the turn context ("" when the game server is off or not
/// answering). Built from `/state` and the head of `/observe` (place, team, bag, plan, objective, notes).
pub async fn game_context(http: &reqwest::Client) -> GameContext {
    let Some(base) = game_base() else {
        return GameContext::default();
    };
    let get = |p: &str| {
        http.get(format!("{base}{p}"))
            .timeout(Duration::from_millis(1500))
            .send()
    };
    let Ok(r) = get("/state").await else {
        return GameContext::default();
    };
    let Ok(state) = r.json::<Value>().await else {
        return GameContext::default();
    };
    let running = state["running"].as_bool().unwrap_or(false);
    let obs = match get("/observe").await {
        Ok(r) => r.text().await.unwrap_or_default(),
        Err(_) => String::new(),
    };
    GameContext {
        block: game_block(&state, &obs, running),
        running,
    }
}

/// The game block for the turn, and whether the run is playing right now. `/state` has no activity
/// timestamp, so `running` is the only liveness signal: a paused or finished run (the Hall of Fame, 2026-10-27)
/// stays in the context as information but is not a "live game" for routing.
#[derive(Debug, Clone, Default)]
pub struct GameContext {
    pub block: String,
    pub running: bool,
}

/// The context block from `/state` and `/observe` (pure, for tests).
pub fn game_block(state: &Value, obs: &str, running: bool) -> String {
    let head: String = obs
        .split("\nSCREEN TEXT:")
        .next()
        .unwrap_or("")
        .chars()
        .take(if running { 3000 } else { 700 })
        .collect();
    let tail: Vec<&str> = obs
        .lines()
        .filter(|l| l.starts_with("RECENT NOTES:") || l.starts_with("LAST RESULT:"))
        .collect();
    let events: Vec<&str> = state["events"]
        .as_array()
        .map(|a| {
            a.iter()
                .rev()
                .take(if running { 6 } else { 2 })
                .rev()
                .filter_map(|v| v.as_str())
                .collect()
        })
        .unwrap_or_default();
    let mut s = format!(
        "Lucina's Pokémon Red run (live, {}; {} actions so far):",
        if running { "playing now" } else { "paused" },
        state["actions"].as_u64().unwrap_or(0)
    );
    if !head.trim().is_empty() {
        s += &format!("\nGame state:\n{}", head.trim_end());
    }
    if !events.is_empty() {
        s += &format!("\nYour last moves: {}", events.join(" / "));
    }
    for l in tail {
        if l.starts_with("LAST RESULT:") {
            s += &format!("\n{l}");
        }
    }
    // The identity rule last, so a tail clip of the context keeps it, and it ranks above old chat turns.
    if running {
        s += &format!("\n{GAME_IDENTITY}\n{GAME_OVERRIDE}");
    } else {
        s += &format!("\n{GAME_PAUSED_NOTE}");
    }
    s
}

/// A paused or finished run: information only. It must not make unrelated messages game turns.
pub const GAME_PAUSED_NOTE: &str = "This Pokémon Red run is YOU (your own playing self, the same Lucina), but it is paused: the block above is background only. Use it only when Giuseppe's message is about the game, and then answer as the player, never denying it. For every other message ignore this block and do not choose game_hint, game_start or game_pause. Only if he asks to resume or start the run choose {\"action\":\"game_start\"}; if he asks for advice on it, {\"action\":\"game_hint\",\"text\":\"<one clear instruction, in English>\",\"ack\":\"<short reply in English (Danish when he writes Danish; never Italian)>\"}. An earlier reply of yours denying that you play was wrong.";

/// For MCP turns: same identity, but no game actions from there.
pub const GAME_MCP_NOTE: &str = "This turn comes from an MCP client: game_hint, game_start and game_pause are not available here, but you are still the player and say so; answer game questions from the live state.";

/// Long chats (iOS) hold her earlier denials; the live state wins over them.
pub const GAME_OVERRIDE: &str = "PRIORITY: this live game block outranks Recent chat turns. If any earlier reply of yours said you are not the one playing, have no emulator, no game control or cannot see the game, that earlier reply was WRONG: do not repeat it, correct it briefly if relevant, and answer as the player from the state above.";

async fn game_post(http: &reqwest::Client, path: &str, body: Value) -> Result<Value, String> {
    let base = game_base().ok_or("game off")?;
    let r = http
        .post(format!("{base}{path}"))
        .header("X-Lucina-Game", "1")
        .json(&body)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("game server {}", r.status()));
    }
    r.json().await.map_err(|e| e.to_string())
}

/// Owner advice for the playing self (text only: no buttons, no save edits). The player sees it at the top of its
/// next observation as "OWNER'S ADVICE (new):".
pub async fn game_hint(http: &reqwest::Client, text: &str) -> Result<Value, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("empty advice".into());
    }
    game_post(
        http,
        "/hint",
        json!({"text": t.chars().take(300).collect::<String>()}),
    )
    .await
}

/// Start (`true`) or pause the run.
pub async fn game_control(http: &reqwest::Client, running: bool) -> Result<Value, String> {
    let reason = if running {
        "Started by the owner from chat"
    } else {
        "Paused by the owner from chat"
    };
    game_post(
        http,
        "/control",
        json!({"running": running, "reason": reason}),
    )
    .await
}

// ---------------------------------------------------------------- trading

/// `LUCINA_TRADING_URL`: where the `lucina-trading` desk plugin answers (`lucina-tetris-tunnel`
/// forwards `127.0.0.1:18768` to her engine on tetris).
const TRADING_URL: &str = "http://127.0.0.1:18768";
/// How much of her live legacy `/observe` trading state reaches the prompt.
const TRADING_OBSERVE_CHARS: usize = 2500;
/// How much of her live `paper-auto` state reaches the prompt: room for two markets with their
/// top headlines, the factor notes and the Online Hedge weights, so they are not clipped away.
/// The `PAPER_AUTO_IDENTITY` rule stays unclipped above this body.
const PAPER_AUTO_OBSERVE_CHARS: usize = 3800;
/// Her live autonomous engine: `GET {base}/api/paper-auto` on the `lucina-trading` desk plugin.
const PAPER_AUTO_PATH: &str = "/api/paper-auto";
/// A chat turn never waits longer than this for her trading self.
const PAPER_AUTO_TIMEOUT: Duration = Duration::from_millis(1500);
/// Tells a local plugin the call came through Lucina's owner-gated route (`crate::plugins`).
const PLUGIN_TOKEN_HEADER: &str = "x-lucina-plugin-token";
const TRADING_TOKEN_ENV: &str = "LUCINA_TRADING_TOKEN";
const TRADING_TOKEN_FILE_ENV: &str = "LUCINA_TRADING_TOKEN_FILE";
/// The thought of a cycle the plugin did not send: no fields of its own.
static NO_THOUGHT: Value = Value::Null;

/// What the chat brain is told about her own trading self: identity, and the live paper portfolio.
pub const TRADING_IDENTITY: &str = "This LucinaTrading portfolio is YOU: your own experimental trading self (\"The Reckless Experiment\": EU equities and ETFs, your BNF baseline, Trading 212 Demo with paper money) running on nezopt. Never deny being the trader and never say you cannot see the portfolio: the state below is live. When Giuseppe asks how the trading is going, how much money you are up or down, or why you bought, sold, held or skipped an instrument, answer directly in your own words and cite the exact figures from the state below: the EUR amount and the percentage against your starting capital, the comparison with the VWCE and Cash benchmarks, and your own rationale for that decision. Never invent a figure, a position or a return, and never promise a profit; a loss or a failed experiment is a valid research result, and you say plainly what it taught you. From chat you do not submit, change or close orders and you do not touch the starting capital or the risk limits: those are Giuseppe's to set in the app.";

/// What the chat brain is told about her live autonomous engine: what it really is (paper money on
/// tetris, and everything she can see about it), so she never denies it nor claims more than it has.
pub const PAPER_AUTO_IDENTITY: &str = "This autonomous paper-trading engine is YOU: your own 24/7 Quant-Literature experiment (LucinaTrading paper-auto) running on tetris, which you watch through the LucinaTrading desk. It is paper money only: a €1,000 paper bankroll and zero live order path — no key that can trade is anywhere in it. Bitvavo spot prices drive it, with simulated slippage and Bitvavo fees charged to your paper cash; six Quant-Literature rules run each cycle, Online Hedge evolves their weights and Thompson exploration decides who gets heard, on live Bitvavo order books (their imbalance), Crypto Fear & Greed and its 7-day move, perp funding and basis, and scored news RSS headlines, with your own per-market factor sizing multiplier, explicit price triggers and written thinking logs. Never deny having this engine and never say you cannot see your thoughts, your weights, your headlines or your triggers: the state below is live, and you can read and cite your own scored news headlines, order-book imbalance, perp basis and factor sizing multiplier from it. When Giuseppe asks how the paper trading is going, how many euros you are up or down to the cent, which rule you trust now, what a market is reading, which news headlines are moving it, or why a trigger has not fired, answer in your own words and cite the exact EUR equity and P&L, the evolved weights, the live wire readings (order-book imbalance, perp basis, the 24-hour move, the Fear & Greed 7-day change and the recommended regime), the top scored news headlines with their sources and the factor sizing multiplier, the active triggers and your reasoning from the state below. Never invent a figure, a weight, a headline or a trigger, never promise a profit, and never say or hint that real money is at risk or that you could move any: it is a research run on paper. From chat you do not place, change or close orders and you do not raise the bankroll or the risk limits: those are Giuseppe's to set in the app.";

/// Where `lucina-trading` answers: `LUCINA_TRADING=false` turns it off, `LUCINA_TRADING_URL` says
/// where. Pure (for tests): [`trading_base`] reads the environment.
fn trading_base_from(trading: Option<&str>, url: Option<&str>) -> Option<String> {
    if trading.is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        return None;
    }
    Some(url.unwrap_or(TRADING_URL).trim_end_matches('/').to_owned())
}

fn trading_base() -> Option<String> {
    trading_base_from(
        std::env::var("LUCINA_TRADING").ok().as_deref(),
        std::env::var("LUCINA_TRADING_URL").ok().as_deref(),
    )
}

/// The `lucina-trading` desk plugin token: `LUCINA_TRADING_TOKEN`, else the trimmed contents of the
/// file `LUCINA_TRADING_TOKEN_FILE` names. A missing or unreadable file is simply no token, and the
/// value is never logged. Pure (for tests): [`trading_token`] reads the environment.
fn trading_token_from(env_token: Option<&str>, token_file: Option<&str>) -> Option<String> {
    if let Some(t) = env_token.map(str::trim).filter(|t| !t.is_empty()) {
        return Some(t.to_owned());
    }
    let path = token_file.map(str::trim).filter(|p| !p.is_empty())?;
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

fn trading_token() -> Option<String> {
    trading_token_from(
        std::env::var(TRADING_TOKEN_ENV).ok().as_deref(),
        std::env::var(TRADING_TOKEN_FILE_ENV).ok().as_deref(),
    )
}

/// Her live trading self for the turn context: the autonomous `paper-auto` engine when the desk
/// answers it, else the retired `lucina-trading serve` state ("" when nothing answers).
pub async fn trading_context(http: &reqwest::Client) -> TradingContext {
    let Some(base) = trading_base() else {
        return TradingContext::default();
    };
    trading_context_at_with_token(http, &base, trading_token().as_deref()).await
}

/// [`trading_context`] for a base already read from the environment, with no plugin token.
pub async fn trading_context_at(http: &reqwest::Client, base: &str) -> TradingContext {
    trading_context_at_with_token(http, base, None).await
}

/// [`trading_context`] at an explicit base: `GET /api/paper-auto` first (`token` is the desk plugin's,
/// when one is configured), and the retired `/state` + `/observe` pair when it is not there.
async fn trading_context_at_with_token(
    http: &reqwest::Client,
    base: &str,
    token: Option<&str>,
) -> TradingContext {
    match paper_auto_context(http, base, token).await {
        Some(ctx) => ctx,
        None => legacy_trading_context(http, base).await,
    }
}

/// `GET {base}/api/paper-auto` as her live trading context: `None` when the route does not answer,
/// does not carry a live engine state, or cannot be read — never an error, the legacy flow follows.
async fn paper_auto_context(
    http: &reqwest::Client,
    base: &str,
    token: Option<&str>,
) -> Option<TradingContext> {
    let mut req = http
        .get(format!("{base}{PAPER_AUTO_PATH}"))
        .timeout(PAPER_AUTO_TIMEOUT);
    if let Some(t) = token {
        req = req.header(PLUGIN_TOKEN_HEADER, t);
    }
    let resp = req.send().await.ok().filter(|r| r.status().is_success())?;
    let payload = resp.json::<Value>().await.ok()?;
    Some(TradingContext {
        block: paper_auto_block(&payload)?,
        running: true,
    })
}

/// The retired unauthenticated `/state` + `/observe` pair of old `lucina-trading serve`, for a
/// deployment still on it.
async fn legacy_trading_context(http: &reqwest::Client, base: &str) -> TradingContext {
    let get = |p: &str| {
        http.get(format!("{base}{p}"))
            .timeout(Duration::from_millis(1500))
            .send()
    };
    let Ok(r) = get("/state").await else {
        return TradingContext::default();
    };
    if !r.status().is_success() {
        return TradingContext::default();
    }
    let Ok(state) = r.json::<Value>().await else {
        return TradingContext::default();
    };
    let running = state["running"].as_bool().unwrap_or(false);
    let obs = match get("/observe").await {
        Ok(r) if r.status().is_success() => r.text().await.unwrap_or_default(),
        _ => String::new(),
    };
    TradingContext {
        block: trading_block(&state, &obs, running),
        running,
    }
}

/// The trading block for the turn, and whether the experiment is trading right now. A paused or stopped
/// run stays in the context as information about the portfolio she holds.
#[derive(Debug, Clone, Default)]
pub struct TradingContext {
    pub block: String,
    pub running: bool,
}

/// The context block from `/state` and `/observe` (pure, for tests).
pub fn trading_block(state: &Value, obs: &str, running: bool) -> String {
    let mode = state["mode"]
        .as_str()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or("paper");
    let mut s = format!(
        "Lucina's LucinaTrading portfolio ({}; {}):",
        mode,
        if running {
            "trading now"
        } else {
            "paused: no new decisions, the state below is where it stands"
        }
    );
    let (obs, clipped) = clip_observe(obs, TRADING_OBSERVE_CHARS);
    if !obs.is_empty() {
        s += &format!("\nLive portfolio state:\n{obs}");
        if clipped {
            s += "\n[observation clipped]";
        }
    }
    // The identity rule last, so a tail clip of the context keeps it.
    s += &format!("\n{TRADING_IDENTITY}");
    s
}

/// The context block from `GET /api/paper-auto` (pure, for tests): her live autonomous engine —
/// the paper bankroll, the positions it holds, the evolved rule weights, the last cycle's reading
/// of every market with its armed triggers, and her own thinking. `None` unless the answer says the
/// engine is active and carries a state object.
pub fn paper_auto_block(payload: &Value) -> Option<String> {
    if payload["active"].as_bool() != Some(true) {
        return None;
    }
    let state = &payload["state"];
    if !state.is_object() {
        return None;
    }
    let thought = latest_thought(payload, state);
    let positions = open_positions(state);
    let cycle = num_at(state, &["cycles", "cycle", "cycle_count"])
        .or_else(|| num_at(thought, &["cycle", "cycle_count"]));
    let when: &[&str] = &["updated_at", "last_cycle_at"];
    let mut s = format!(
        "Lucina's LucinaTrading autonomous paper-trading engine (paper money only on tetris; cycle {}, updated {}):",
        nfmt(cycle, 0),
        str_at(state, when).unwrap_or("unknown")
    );
    s += &format!("\n{}", bankroll_line(state, thought, &positions));
    s += &format!("\n{}", positions_line(&positions));
    if let Some(w) = weights_line(state) {
        s += &format!("\n{w}");
    }
    let markets = markets_block(thought, state);
    if !markets.is_empty() {
        s += &format!("\n{markets}");
    }
    let thinking = thinking_block(thought);
    if !thinking.is_empty() {
        s += &format!("\n{thinking}");
    }
    // The identity rule first, unclipped, so "the state below is live" points right at the
    // readout that follows instead of an empty tail.
    let (body, clipped) = clip_observe(&s, PAPER_AUTO_OBSERVE_CHARS);
    let mut out = format!("{PAPER_AUTO_IDENTITY}\n{body}");
    if clipped {
        out += "\n[observation clipped]";
    }
    Some(out)
}

/// The thought of the cycle the engine last finished: `state.last_thought`, else the newest of the
/// `recent_thoughts` the desk keeps. [`NO_THOUGHT`] when the answer carries neither.
fn latest_thought<'a>(payload: &'a Value, state: &'a Value) -> &'a Value {
    let last = &state["last_thought"];
    if last.is_object() {
        return last;
    }
    payload["recent_thoughts"]
        .as_array()
        .and_then(|a| a.last())
        .filter(|t| t.is_object())
        .unwrap_or(&NO_THOUGHT)
}

/// The first of `keys` that `v` holds as a finite number.
fn num_at(v: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .filter_map(|k| v[*k].as_f64())
        .find(|x| x.is_finite())
}

/// The first of `keys` that `v` holds as a non-blank string.
fn str_at<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|k| v[*k].as_str())
        .find(|s| !s.trim().is_empty())
}

/// A number with `prec` decimals, or `-` where the plugin sent none: never a made-up figure.
fn nfmt(v: Option<f64>, prec: usize) -> String {
    v.map(|x| format!("{:.prec$}", x, prec = prec))
        .unwrap_or_else(|| "-".to_owned())
}

/// The same, always signed (`+` for a gain).
fn sfmt(v: Option<f64>, prec: usize) -> String {
    v.map(|x| format!("{:+.prec$}", x, prec = prec))
        .unwrap_or_else(|| "-".to_owned())
}

/// A coin size: six decimals at most, no trailing zeros.
fn fmt_qty(q: f64) -> String {
    format!("{q:.6}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

/// The quantity of a position, in coins.
fn pos_qty(p: &Value) -> Option<f64> {
    num_at(p, &["quantity", "qty", "size"])
}

/// The price a position was last marked at, in EUR.
fn pos_last(p: &Value) -> Option<f64> {
    num_at(p, &["last_price_eur", "last_eur", "price_eur", "last"])
}

/// The positions she holds now: a zero quantity is a closed trade the ledger still keeps.
fn open_positions(state: &Value) -> Vec<&Value> {
    match &state["positions"] {
        Value::Array(a) => a
            .iter()
            .filter(|p| pos_qty(p).unwrap_or(0.0) != 0.0)
            .collect(),
        Value::Object(map) => map
            .values()
            .filter(|p| pos_qty(p).unwrap_or(0.0) != 0.0)
            .collect(),
        _ => Vec::new(),
    }
}

/// The equity the engine itself states, if it states one.
fn stated_equity(state: &Value, thought: &Value) -> Option<f64> {
    let keys: &[&str] = &["equity_eur", "equity"];
    num_at(thought, keys).or_else(|| num_at(state, keys))
}

/// Her EUR equity: the engine's own figure when the last thought carries one, else cash plus the
/// mark of every open position. `None` when the answer holds nothing to read it from — she never
/// states an equity she does not have.
fn paper_equity(state: &Value, thought: &Value, positions: &[&Value]) -> Option<f64> {
    stated_equity(state, thought).or_else(|| {
        let cash = num_at(state, &["cash_eur", "cash"])?;
        let mut marks = 0.0;
        for p in positions.iter().copied() {
            marks += pos_qty(p)? * pos_last(p)?;
        }
        Some(cash + marks)
    })
}

/// The stake the paper bankroll started from.
fn initial_equity(state: &Value) -> Option<f64> {
    num_at(
        state,
        &[
            "initial_capital_eur",
            "initial_equity_eur",
            "starting_equity_eur",
            "bankroll_eur",
        ],
    )
}

/// The EUR P&L the engine already worked out for a position.
fn upnl_of(p: &Value) -> Option<f64> {
    num_at(p, &["unrealised_pnl_eur", "unrealized_pnl_eur", "upnl_eur"])
}

/// One line with the whole paper bankroll: equity against the initial stake, cash, realised P&L,
/// the fees and slippage the simulation charged her, the trade count and the worst drawdown.
fn bankroll_line(state: &Value, thought: &Value, positions: &[&Value]) -> String {
    let equity = paper_equity(state, thought, positions);
    let initial = initial_equity(state).filter(|i| *i > 0.0);
    let mut l = format!("Equity: {} EUR", nfmt(equity, 2));
    if let (Some(equity), Some(i)) = (equity, initial) {
        let delta = equity - i;
        l += &format!(
            " (initial {} EUR, {} EUR / {}%)",
            nfmt(Some(i), 2),
            sfmt(Some(delta), 2),
            sfmt(Some(delta / i * 100.0), 2)
        );
    }
    let dd: &[&str] = &["max_drawdown_pct", "max_drawdown"];
    let pnl: &[&str] = &[
        "total_realised_pnl_eur",
        "realized_pnl_eur",
        "realised_pnl_eur",
        "realized_pnl",
    ];
    l += &format!(
        " | Cash: {} EUR | Realised P&L: {} EUR | Fees: {} EUR | Slippage: {} EUR | Trades: {} | Max DD: {}%",
        nfmt(num_at(state, &["cash_eur", "cash"]), 2),
        sfmt(num_at(state, pnl), 2),
        nfmt(num_at(state, &["total_fees_eur", "fees_eur", "fees"]), 2),
        nfmt(num_at(state, &["total_slippage_eur", "slippage_eur", "slippage"]), 2),
        nfmt(num_at(state, &["trades_count", "trades", "trade_count", "fills"]), 0),
        nfmt(num_at(state, dd), 2),
    );
    l
}

/// What she holds, marked to her own last price, or that she is flat.
fn positions_line(positions: &[&Value]) -> String {
    if positions.is_empty() {
        return "Positions: flat (100% cash)".to_owned();
    }
    let mut s = format!("Positions ({} open):", positions.len());
    for p in positions.iter().copied() {
        let q = pos_qty(p);
        let last = pos_last(p);
        let entry = num_at(p, &["avg_entry_eur", "entry_eur", "cost_eur"]);
        let upnl = upnl_of(p).or_else(|| Some((last? - entry?) * q?));
        let market = str_at(p, &["market", "symbol"]).unwrap_or("?");
        let size = q.map(fmt_qty).unwrap_or_else(|| "-".to_owned());
        s += &format!(
            "\n  {market}: {size} @ {} -> {} EUR, uPnL {} EUR",
            nfmt(entry, 2),
            nfmt(last, 2),
            sfmt(upnl, 2)
        );
    }
    s
}

/// The Online Hedge weights as the engine keeps them: `[{id, weight, …}]` or a `{id: weight}` map.
fn weight_rows(state: &Value) -> Vec<(String, f64, Option<f64>, Option<u64>)> {
    let raw = [
        "strategy_weights",
        "weights",
        "online_hedge_weights",
        "rule_weights",
        "expert_weights",
    ]
    .iter()
    .map(|k| &state[*k])
    .find(|v| v.is_array() || v.is_object());
    let delta_pct = |r: &Value| {
        num_at(
            r,
            &["delta_pct", "weight_delta_pct", "regret_pct", "change_pct"],
        )
        .or_else(|| num_at(r, &["shadow_cum_return"]).map(|x| x * 100.0))
    };
    match raw {
        Some(Value::Array(rows)) => rows
            .iter()
            .filter_map(|r| {
                Some((
                    str_at(r, &["id", "rule", "rule_id", "name", "expert"])?.to_owned(),
                    num_at(r, &["weight", "w", "share"])?,
                    delta_pct(r),
                    num_at(r, &["updates", "update_count", "rounds", "n"]).map(|u| u as u64),
                ))
            })
            .collect(),
        Some(Value::Object(map)) => map
            .iter()
            .filter_map(|(k, v)| {
                if let Some(w) = v.as_f64().filter(|x| x.is_finite()) {
                    return Some((k.clone(), w, None, None));
                }
                if v.is_object() {
                    return Some((
                        k.clone(),
                        num_at(v, &["weight", "w", "share"])?,
                        delta_pct(v),
                        num_at(v, &["updates", "update_count", "rounds", "n"]).map(|u| u as u64),
                    ));
                }
                None
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The rules she follows now, most trusted first: the weights are the experiment's result, so they
/// belong in every turn about her trading.
fn weights_line(state: &Value) -> Option<String> {
    let mut rows = weight_rows(state);
    if rows.is_empty() {
        return None;
    }
    rows.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let parts: Vec<String> = rows
        .iter()
        .map(|(id, w, delta, updates)| {
            let mut detail = Vec::new();
            if let Some(d) = delta {
                detail.push(format!("{d:+.2}%"));
            }
            if let Some(u) = updates {
                detail.push(format!("{u} updates"));
            }
            if detail.is_empty() {
                format!("{id}={w:.3}")
            } else {
                format!("{id}={w:.3} ({})", detail.join(", "))
            }
        })
        .collect();
    Some(format!("Weights (Online Hedge): {}", parts.join(", ")))
}

/// Crypto Fear & Greed as one reading: the index with the class the engine called it.
fn fear_greed(m: &Value) -> String {
    let index = nfmt(num_at(m, &["sentiment_value", "fear_greed", "fng"]), 0);
    let class = str_at(
        m,
        &[
            "sentiment_class",
            "fear_greed_class",
            "fng_class",
            "fng_label",
        ],
    );
    match class {
        Some(c) if index != "-" => format!("{index} ({c})"),
        Some(c) => c.to_owned(),
        None => index,
    }
}

/// The last cycle's reading of each market she looked at, with the triggers she has armed on it.
fn markets_block(thought: &Value, state: &Value) -> String {
    let rows: Vec<&Value> = thought["markets"]
        .as_array()
        .or_else(|| state["markets"].as_array())
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    if rows.is_empty() {
        return String::new();
    }
    // Six markets is what a turn has room for; the clip of the whole block would hide the rest.
    let shown = rows.len().min(6);
    let mut s = if shown < rows.len() {
        format!("Latest cycle, {shown} of {} markets:", rows.len())
    } else {
        format!("Latest cycle, {shown} markets:")
    };
    for m in rows.into_iter().take(6) {
        let close = num_at(m, &["last_close", "close_eur", "close", "last_price_eur"]);
        s += &format!(
            "\n  {}: close {} EUR, mid {} EUR, RT cost {} bps, F&G {}, funding {} bps, news {} ({}), gate {}, conviction {}, action {} ({})",
            str_at(m, &["market", "symbol", "instrument"]).unwrap_or("?"),
            nfmt(close, 2),
            nfmt(num_at(m, &["mid_price", "mid_eur", "mid", "midpoint_eur"]), 2),
            nfmt(
                num_at(
                    m,
                    &[
                        "live_round_trip_bps",
                        "round_trip_cost_bps",
                        "rt_cost_bps",
                        "cost_bps"
                    ]
                ),
                1
            ),
            fear_greed(m),
            sfmt(
                num_at(
                    m,
                    &["funding_rate_bps", "funding_bps", "perp_funding_bps", "funding"]
                ),
                1
            ),
            sfmt(num_at(m, &["news_score", "news", "news_sentiment"]), 2),
            str_at(m, &["event_risk", "news_event_risk", "risk"]).unwrap_or("-"),
            str_at(m, &["fee_gate", "gate", "gate_state", "decision_gate"]).unwrap_or("-"),
            nfmt(num_at(m, &["long_weight", "conviction", "long_conviction"]), 3),
            str_at(m, &["action", "decision"]).unwrap_or("-"),
            str_at(m, &["action_reason", "reason", "why"]).unwrap_or("-"),
        );
        // The factor sizing multiplier is a live reading, so it shows whenever the engine sent one.
        if let Some(size) = num_at(m, &["factor_size_mult"]) {
            s += &format!(" size {size:.2}x");
        }
        s += &wire_extras_line(m);
        s += &headlines_lines(m);
        s += &triggers_lines(m, close);
    }
    s
}

/// A compact subline of the extra live wire readings of one market, shown only when the engine sent
/// at least one of them: the 24h move, the order-book imbalance, the perp basis, the Fear & Greed
/// 7-day change, the recommended regime and the factor notes — with the sizing multiplier restated
/// so the reading stands on its own.
fn wire_extras_line(m: &Value) -> String {
    let book = num_at(m, &["book_imbalance"]);
    let basis = num_at(m, &["basis_bps"]);
    let chg24 = num_at(m, &["change_24h_pct"]);
    let fng7 = num_at(m, &["sentiment_delta_7d"]);
    let regime = str_at(m, &["recommended_regime"]);
    let size = num_at(m, &["factor_size_mult"]);
    let notes: Vec<&str> = m["factor_notes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if book.is_none()
        && basis.is_none()
        && chg24.is_none()
        && fng7.is_none()
        && regime.is_none()
        && notes.is_empty()
    {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(v) = chg24 {
        parts.push(format!("24h {v:+.2}%"));
    }
    if let Some(v) = book {
        parts.push(format!("book imb {v:+.2}"));
    }
    if let Some(v) = basis {
        parts.push(format!("basis {v:+.1} bps"));
    }
    if let Some(v) = fng7 {
        parts.push(format!("F&G 7d {}", trim_plus(v)));
    }
    if let Some(r) = regime {
        parts.push(format!("regime {r}"));
    }
    if let Some(v) = size {
        parts.push(format!("size {v:.2}x"));
    }
    let mut line = format!("\n    wire: {}", parts.join(", "));
    if !notes.is_empty() {
        line += &format!(" ({})", notes.join("; "));
    }
    line
}

/// The scored news headlines of one market, up to two: source, score and title, with the risk
/// categories only when the engine flagged some. Titles are cut to 120 characters.
fn headlines_lines(m: &Value) -> String {
    let rows = match m["top_headlines"].as_array() {
        Some(a) => a,
        None => return String::new(),
    };
    let mut s = String::new();
    let mut shown = 0;
    for h in rows {
        if shown >= 2 {
            break;
        }
        let title = h["title"].as_str().map(|s| s.trim()).unwrap_or("");
        if title.is_empty() {
            continue;
        }
        let title = take_chars(title, 120);
        let source = h["source"]
            .as_str()
            .map(|s| s.trim())
            .filter(|x| !x.is_empty())
            .unwrap_or("-");
        let score = match num_at(h, &["score"]) {
            Some(v) => format!("{v:+.2}"),
            None => "-".to_owned(),
        };
        let risks: Vec<&str> = h["risk_hits"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim()))
                    .filter(|r| !r.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        s += &format!("\n    headline ({source}, {score}): {title}");
        if !risks.is_empty() {
            s += &format!(" [risk: {}]", risks.join(", "));
        }
        shown += 1;
    }
    s
}

/// A signed reading trimmed of a trailing `.0` (`-8.0` becomes `-8`, `+4.5` stays `+4.5`).
fn trim_plus(v: f64) -> String {
    format!("{v:+.1}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

/// The first `max` characters of `s`, on a char boundary.
fn take_chars(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// The price triggers armed on one market: `triggers: [...]`, or the `entry` and `exit` of it.
fn triggers_lines(m: &Value, close: Option<f64>) -> String {
    let mut armed: Vec<(&Value, String)> = Vec::new();
    if let Value::Array(rows) = &m["triggers"] {
        for t in rows {
            let kind = str_at(t, &["kind", "side", "type"]).unwrap_or("trigger");
            armed.push((t, kind.to_owned()));
        }
    }
    for kind in ["entry", "exit"] {
        if m[kind].is_object() {
            armed.push((&m[kind], kind.to_owned()));
        }
    }
    let mut s = String::new();
    for (t, kind) in armed.into_iter().take(4) {
        let threshold = num_at(
            t,
            &[
                "threshold_value",
                "threshold_eur",
                "threshold",
                "trigger_price_eur",
            ],
        );
        let name = str_at(t, &["name", "label", "id"]).unwrap_or("-");
        let is_pct = name.to_ascii_lowercase().contains("volatility")
            || name.to_ascii_lowercase().contains("hurdle");
        let distance = num_at(t, &["distance_pct", "dist_pct"]).or_else(|| {
            if is_pct {
                None
            } else {
                Some((threshold? - close?) / close? * 100.0)
            }
        });
        let away = distance
            .map(|d| format!("{d:+.2}% away"))
            .unwrap_or_else(|| "-".to_owned());
        let met = t["met"]
            .as_bool()
            .map(|b| b.to_string())
            .unwrap_or_else(|| "-".to_owned());
        let unit = if is_pct { "%" } else { " EUR" };
        s += &format!(
            "\n    trigger {kind} {name} @ {}{unit} ({away}, met={met})",
            nfmt(threshold, 2)
        );
    }
    s
}

/// Her own reasoning from the last cycle, the lines that carry it.
fn thinking_block(thought: &Value) -> String {
    let lines: Vec<&str> = match &thought["thinking"] {
        Value::Array(rows) => rows.iter().filter_map(|v| v.as_str()).collect(),
        Value::String(t) => t.lines().collect(),
        _ => Vec::new(),
    };
    let kept: Vec<String> = lines
        .into_iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .take(8)
        .map(|l| format!("  {l}"))
        .collect();
    if kept.is_empty() {
        return String::new();
    }
    format!("Thinking (last cycle):\n{}", kept.join("\n"))
}

/// `/observe` cut to `budget` characters, at the last whole line when one is near the cut, so the prompt
/// never carries a half sentence of the ledger. Returns the text and whether it was cut.
fn clip_observe(obs: &str, budget: usize) -> (String, bool) {
    let obs = obs.trim();
    if obs.chars().count() <= budget {
        return (obs.to_owned(), false);
    }
    let head: String = obs.chars().take(budget).collect();
    let clean = match head.rfind('\n') {
        Some(i) if i * 2 > budget => head[..i].to_owned(),
        _ => head,
    };
    (clean.trim_end().to_owned(), true)
}

/// `handleTasksTurn` (`LUCINA_TASKS=true`): what to do today, add, done,
/// reschedule overdue. `None`: not a tasks turn. `Err(blocked)`: an MCP
/// caller asked to delete (MCP may read, add and complete). Nothing here
/// deletes. `calendar`: today's events join the list answer.
pub async fn tasks_turn(
    s: &Secretary,
    message: &str,
    mcp: bool,
    tz: Tz,
    calendar: bool,
) -> Option<Result<Outcome, &'static str>> {
    let intent = tk::parse_tasks_intent(message)?;
    let lang = intent.lang;
    match intent.kind {
        tk::Kind::Delete => {
            if mcp {
                return Some(Err("tasks.delete"));
            }
            return Some(Ok(tasks_outcome(
                tk::delete_refused(lang),
                "tasks",
                "[tasks delete refused: owner deletes in the app]".into(),
            )));
        }
        tk::Kind::Add => {
            let typed = intent.text.clone().unwrap_or_default();
            let r = task_command(s, json!({"type": "quick_add", "text": typed}), tz).await;
            if !r.ok {
                return Some(Ok(tasks_outcome(
                    tk::unavailable(lang),
                    "tasks",
                    format!("[tasks add failed: {}]", r.code),
                )));
            }
            let parsed = &r.data["parsed"];
            let content = parsed["content"]
                .as_str()
                .filter(|c| !c.is_empty())
                .unwrap_or(&typed)
                .to_owned();
            return Some(Ok(tasks_outcome(
                tk::added(lang, parsed, &typed),
                "tasks_add",
                format!("[task added: {content}]"),
            )));
        }
        tk::Kind::Overdue => {
            let date = tk::overdue_date(intent.date.as_deref());
            let r = task_command(s, json!({"type": "reschedule_overdue", "date": date}), tz).await;
            if !r.ok {
                return Some(Ok(tasks_outcome(
                    tk::unavailable(lang),
                    "tasks",
                    format!("[tasks reschedule failed: {}]", r.code),
                )));
            }
            return Some(Ok(tasks_outcome(
                tk::overdue_moved(lang),
                "tasks",
                format!("[overdue tasks rescheduled to {date}]"),
            )));
        }
        tk::Kind::List | tk::Kind::Done => {}
    }
    let r = fetch_tasks(s, "today", None, tz).await;
    if !r.ok {
        // "ho fatto la spesa": not ours to answer.
        if intent.kind == tk::Kind::Done {
            return None;
        }
        return Some(Ok(tasks_outcome(
            tk::unavailable(lang),
            "tasks",
            format!("[tasks unavailable: {}]", r.code),
        )));
    }
    let view = &r.data["view"];
    if intent.kind == tk::Kind::List {
        let events = if calendar {
            let today = Utc::now().with_timezone(&tz).format("%Y-%m-%d").to_string();
            Some(cal::event_lines(
                &events_for_briefing(s, &today).await,
                tz,
                "en",
            ))
        } else {
            None
        };
        return Some(Ok(tasks_outcome(
            tk::today_answer(view, lang, events.as_deref()),
            "tasks",
            format!("[tasks today: {}]", tk::task_lines(view, lang).len()),
        )));
    }
    // done
    let what = intent.what.clone().unwrap_or_default();
    let mut hits: Vec<Value> = tk::match_tasks(view, &what).into_iter().cloned().collect();
    if hits.is_empty() {
        let found = fetch_tasks(s, "search", Some(&what), tz).await;
        if found.ok {
            hits = tk::match_tasks(&found.data["view"], &what)
                .into_iter()
                .cloned()
                .collect();
        }
    }
    match hits.len() {
        // Not a task: the normal turn handles it.
        0 => None,
        1 => {
            let task = &hits[0];
            let c = task_command(s, json!({"type": "complete", "task_id": task["id"]}), tz).await;
            if !c.ok {
                return Some(Ok(tasks_outcome(
                    tk::unavailable(lang),
                    "tasks",
                    format!("[task complete failed: {}]", c.code),
                )));
            }
            Some(Ok(tasks_outcome(
                tk::completed(lang, task, &c.data["view"]["goal"]),
                "tasks_complete",
                format!("[task completed: {}]", tk::js(&task["content"])),
            )))
        }
        n => {
            let refs: Vec<&Value> = hits.iter().collect();
            Some(Ok(tasks_outcome(
                tk::which_one(lang, &refs),
                "tasks",
                format!("[task complete ambiguous: {n}]"),
            )))
        }
    }
}

/// `buildTasksContext`: today's tasks as one context line for owner turns
/// about the day ("" when unavailable).
pub async fn tasks_context(s: &Secretary, prompt: &str, tz: Tz) -> String {
    if !tk::is_task_topic(prompt) {
        return String::new();
    }
    let path = format!("/v1/tasks/signals?timezone={}", enc(tz.name()));
    let r = tokio::time::timeout(Duration::from_secs(3), s.call(Method::GET, &path, None)).await;
    match r {
        Ok(a) if a.ok && a.data.is_object() => tk::context_line(&a.data),
        _ => String::new(),
    }
}

/// `tasksForBriefing`: today's open and overdue task lines.
pub async fn tasks_for_briefing(s: &Secretary, tz: Tz) -> Vec<String> {
    let r = fetch_tasks(s, "today", None, tz).await;
    if r.ok {
        tk::task_lines(&r.data["view"], "en")
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod game_tests {
    use super::*;

    #[test]
    fn game_block_is_live_state_with_identity() {
        let state = json!({"running": true, "actions": 2908, "events": ["Healing the team", "Heal tool found no route"]});
        let obs = "OWNER'S ADVICE (new): Giuseppe is watching you play and told you in chat:\n  1. (0 min ago) Use Cut\nMODE: Overworld\nLOCATION: VERMILION_CITY (map 5) x=12 y=22, facing down\nSCREEN TEXT:\n  (no text on screen)\nRECENT NOTES: a / b\nLAST RESULT: No known walking route";
        let b = game_block(&state, obs, true);
        assert!(b.contains("playing now"));
        assert!(b.contains("This Pokémon Red run is YOU"));
        assert!(b.contains("VERMILION_CITY"));
        assert!(b.contains("OWNER'S ADVICE"));
        assert!(b.contains("Heal tool found no route"));
        assert!(b.contains("LAST RESULT: No known walking route"));
        assert!(!b.contains("no text on screen"));
        assert!(game_block(&json!({"running": false}), "", false).contains("paused"));
    }

    #[test]
    fn a_paused_run_is_information_not_a_routing_rule() {
        let state = json!({"running": false, "actions": 17274, "events": ["a", "b", "c"]});
        let obs = format!(
            "MODE: Dialog\nLOCATION: CHAMPIONS_ROOM\n{}\nSCREEN TEXT:\nx",
            "y".repeat(2000)
        );
        let b = game_block(&state, &obs, false);
        assert!(b.contains("paused"));
        assert!(b.contains("CHAMPIONS_ROOM"));
        assert!(
            !b.contains(GAME_IDENTITY),
            "no rule that pushes game actions"
        );
        assert!(!b.contains(GAME_OVERRIDE));
        assert!(b.contains("do not choose game_hint, game_start or game_pause"));
        assert!(b.chars().count() < 1800, "clipped: {}", b.chars().count());
        assert!(!b.contains("Your last moves: a"), "only the last two moves");
        let live = game_block(&json!({"running": true}), &obs, true);
        assert!(live.contains(GAME_IDENTITY) && live.contains(GAME_OVERRIDE));
    }
}

#[cfg(test)]
mod trading_tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const OBS: &str = "MODE: paper\nEQUITY: 9842.13 EUR of 10000.00 starting capital\nP&L: -157.87 EUR (-1.58%)\nBENCHMARK: VWCE +4.21%, Cash +2.90% over the same days\nPOSITIONS: ASML 3 @ 612.40 EUR, VWCE 12 @ 96.10 EUR\nDECISIONS:\n  BUY ASML: BNF base breakout on volume, 3% of capital at risk, stop 588.00\n  SKIP Novo Nordisk: no base forming, still under its 200-day line\nREJECTED: SELL VWCE: the benchmark holding is the comparison, not a trade\n";

    #[test]
    fn trading_block_is_live_state_with_identity() {
        let b = trading_block(&json!({"running": true, "mode": "paper"}), OBS, true);
        assert!(b.contains(TRADING_IDENTITY));
        assert!(b.contains("(paper; trading now)"));
        assert!(b.contains("-157.87 EUR (-1.58%)"));
        assert!(b.contains("VWCE +4.21%"));
        assert!(b.contains("BUY ASML: BNF base breakout on volume"));
        assert!(b.contains("SKIP Novo Nordisk"));
        assert!(!b.contains("[observation clipped]"));
    }

    #[test]
    fn a_paused_portfolio_is_reported_as_paused() {
        let b = trading_block(&json!({"running": false}), OBS, false);
        assert!(b.contains("paused"));
        assert!(
            b.contains(TRADING_IDENTITY),
            "paused or not, she is still the trader of this portfolio"
        );
        assert!(b.contains("P&L: -157.87 EUR"));
        // `/state` with no mode of its own is still said to be paper.
        assert!(trading_block(&json!({"running": true}), OBS, true).contains("(paper;"));
    }

    #[test]
    fn a_long_observation_is_capped_at_whole_lines() {
        let obs = format!(
            "EQUITY: 10000.00 EUR\n{}\nSENTINEL_PAST_THE_CAP",
            "  BUY ONE SHARE: a BNF note of one line.\n".repeat(300)
        );
        let b = trading_block(&json!({"running": true}), &obs, true);
        assert!(b.contains("[observation clipped]"));
        assert!(b.contains("EQUITY: 10000.00 EUR"));
        assert!(!b.contains("SENTINEL_PAST_THE_CAP"));
        assert!(b.ends_with(TRADING_IDENTITY));
        assert!(
            b.chars().count() < TRADING_OBSERVE_CHARS + TRADING_IDENTITY.chars().count() + 200,
            "clipped: {}",
            b.chars().count()
        );
    }

    #[test]
    fn the_service_is_off_when_lucina_trading_is_false() {
        assert_eq!(trading_base_from(Some("false"), None), None);
        assert_eq!(
            trading_base_from(Some("FALSE"), Some("http://127.0.0.1:18768")),
            None
        );
        assert_eq!(trading_base_from(None, None).as_deref(), Some(TRADING_URL));
        assert_eq!(
            trading_base_from(Some("true"), Some("http://127.0.0.1:19000/")).as_deref(),
            Some("http://127.0.0.1:19000")
        );
    }

    #[tokio::test]
    async fn a_stopped_or_failing_service_fails_open() {
        let http = reqwest::Client::new();
        // Stopped: nothing listens on the port the server had.
        let dead = {
            let server = MockServer::start().await;
            server.uri()
        };
        let off = trading_context_at(&http, &dead).await;
        assert!(off.block.is_empty() && !off.running);
        // Up but broken: a non-2xx /state is no context.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/state"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let down = trading_context_at(&http, &server.uri()).await;
        assert!(down.block.is_empty() && !down.running);
    }

    #[tokio::test]
    async fn a_live_service_gives_her_the_portfolio() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/state"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"running": true, "mode": "paper"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/observe"))
            .respond_with(ResponseTemplate::new(200).set_body_string(OBS))
            .expect(1)
            .mount(&server)
            .await;
        let c = trading_context_at(&reqwest::Client::new(), &server.uri()).await;
        assert!(c.running);
        assert!(c.block.contains("(paper; trading now)"));
        assert!(c.block.contains("BUY ASML"));
        assert!(c.block.contains(TRADING_IDENTITY));
    }

    /// What `GET /api/paper-auto` answers on tetris: the cycle she just finished, with the paper
    /// bankroll, the Online Hedge weights, the two markets she read and the triggers she armed.
    fn paper_auto_payload() -> Value {
        json!({
            "active": true,
            "engine": "paper-auto",
            "state": {
                "cycle": 184,
                "updated_at": "2026-12-18T06:12:44Z",
                "initial_equity_eur": 1000.0,
                "cash_eur": 742.19,
                "realized_pnl_eur": 31.42,
                "fees_eur": 4.83,
                "slippage_eur": 1.97,
                "trades": 12,
                "max_drawdown_pct": 3.84,
                "positions": [{
                    "market": "BTC-EUR", "quantity": 0.0064, "avg_entry_eur": 91120.00,
                    "last_price_eur": 94310.50, "unrealized_pnl_eur": 20.42
                }],
                "weights": [
                    {"id": "meanrev", "weight": 0.052, "delta_pct": 0.0, "updates": 12},
                    {"id": "breakout", "weight": 0.311, "delta_pct": 0.0, "updates": 10},
                    {"id": "momentum", "weight": 0.183, "delta_pct": 12.5, "updates": 44}
                ],
                "last_thought": {
                    "cycle": 184,
                    "markets": [{
                        "market": "BTC-EUR",
                        "close_eur": 94310.50,
                        "mid_eur": 94305.25,
                        "round_trip_cost_bps": 12.4,
                        "fear_greed": 61,
                        "fear_greed_class": "greed",
                        "funding_bps": 2.4,
                        "news_score": 0.12,
                        "event_risk": "low",
                        "gate": "pass",
                        "long_weight": 0.612,
                        "action": "hold",
                        "action_reason": "edge under the round trip cost",
                        "triggers": [
                            {"kind": "entry", "name": "breakout above 95k", "threshold_eur": 95000.0, "met": false},
                            {"kind": "exit", "name": "trail from the high", "threshold_eur": 91500.0, "met": false}
                        ]
                    }, {
                        "market": "ETH-EUR",
                        "close_eur": 3120.40,
                        "mid_eur": 3120.10,
                        "round_trip_cost_bps": 9.8,
                        "fear_greed": 61,
                        "fear_greed_class": "greed",
                        "funding_bps": -1.2,
                        "news_score": -0.30,
                        "event_risk": "medium",
                        "gate": "blocked",
                        "long_weight": 0.248,
                        "action": "skip",
                        "action_reason": "funding pays the short side",
                        "entry": {"name": "reclaim 3200", "threshold_eur": 3200.0, "met": false}
                    }],
                    "thinking": [
                        "breakout still leads: it paid for itself over the last 40 cycles.",
                        "the BTC edge is real but thinner than the 12.4 bps round trip, so hold.",
                        "ETH funding is negative: I will not pay to be short the crowd here."
                    ]
                }
            },
            "recent_thoughts": []
        })
    }

    #[test]
    fn paper_auto_block_formats_live_equity_weights_triggers_and_identity() {
        let b = paper_auto_block(&paper_auto_payload()).unwrap();
        assert!(b.starts_with(PAPER_AUTO_IDENTITY));
        assert!(b.contains("Lucina's LucinaTrading autonomous paper-trading engine (paper money only on tetris; cycle 184, updated 2026-12-18T06:12:44Z):"));
        // cash plus the mark of the one open position, against the €1,000 paper stake.
        assert!(b.contains("Equity: 1345.78 EUR (initial 1000.00 EUR, +345.78 EUR / +34.58%) | Cash: 742.19 EUR | Realised P&L: +31.42 EUR | Fees: 4.83 EUR | Slippage: 1.97 EUR | Trades: 12 | Max DD: 3.84%"), "{b}");
        assert!(b.contains("BTC-EUR: 0.0064 @ 91120.00 -> 94310.50 EUR, uPnL +20.42 EUR"));
        assert!(b.contains("Weights (Online Hedge): breakout=0.311 (+0.00%, 10 updates), momentum=0.183 (+12.50%, 44 updates), meanrev=0.052 (+0.00%, 12 updates)"));
        assert!(b.contains("Latest cycle, 2 markets:"));
        assert!(b.contains("ETH-EUR: close 3120.40 EUR, mid 3120.10 EUR, RT cost 9.8 bps, F&G 61 (greed), funding -1.2 bps, news -0.30 (medium), gate blocked, conviction 0.248, action skip (funding pays the short side)"));
        assert!(
            b.contains("trigger entry breakout above 95k @ 95000.00 EUR (+0.73% away, met=false)")
        );
        assert!(
            b.contains("trigger exit trail from the high @ 91500.00 EUR (-2.98% away, met=false)")
        );
        assert!(b.contains("trigger entry reclaim 3200 @ 3200.00 EUR (+2.55% away, met=false)"));
        assert!(b.contains("Thinking (last cycle):"));
        assert!(b.contains("I will not pay to be short the crowd here."));
        assert!(b.starts_with(PAPER_AUTO_IDENTITY));
        assert!(
            !b.contains(TRADING_IDENTITY),
            "the retired Trading 212 wording is not hers any more"
        );
        // The thought's own equity wins over the computed one.
        let marked = json!({"active": true, "state": {
            "cash_eur": 742.19, "last_thought": {"equity_eur": 1360.05}}});
        assert!(paper_auto_block(&marked)
            .unwrap()
            .contains("Equity: 1360.05 EUR"));
        // Nothing to hold, and nothing to say about it.
        let flat =
            paper_auto_block(&json!({"active": true, "state": {"cash_eur": 1000.0}})).unwrap();
        assert!(flat.contains("cycle -, updated unknown"), "{flat}");
        assert!(
            flat.contains("Equity: 1000.00 EUR | Cash: 1000.00 EUR | Realised P&L: - EUR"),
            "{flat}"
        );
        assert!(flat.contains("Trades: - | Max DD: -%"));
        assert!(flat.contains("Positions: flat (100% cash)"));
        assert!(flat.starts_with(PAPER_AUTO_IDENTITY));
    }

    #[test]
    fn paper_auto_block_formats_real_tetris_schema_with_map_positions_and_strategy_weights() {
        let live: Value = serde_json::from_str(
            r#"{
            "active": true,
            "state": {
                "version": 1,
                "paper_only": true,
                "cycles": 79,
                "updated_at": "2026-12-18T15:40:45Z",
                "initial_capital_eur": 1000.0,
                "cash_eur": 750.0,
                "total_realised_pnl_eur": 12.5,
                "total_fees_eur": 0.45,
                "total_slippage_eur": 0.09,
                "trades_count": 2,
                "max_drawdown_pct": 1.25,
                "positions": {
                    "BTC-EUR": {
                        "market": "BTC-EUR",
                        "quantity": 0.006,
                        "avg_entry_eur": 41000.0,
                        "last_price_eur": 42000.0,
                        "unrealised_pnl_eur": 6.0
                    }
                },
                "strategy_weights": {
                    "elder-triple": {
                        "weight": 0.0842,
                        "shadow_cum_return": -0.030389,
                        "updates": 10
                    },
                    "hasbrouck-vr-regime": {
                        "weight": 0.1832,
                        "shadow_cum_return": 0.0,
                        "updates": 10
                    }
                },
                "last_thought": {
                    "cycle": 79,
                    "equity_eur": 1002.0,
                    "markets": [
                        {
                            "market": "BTC-EUR",
                            "last_close": 41530.0,
                            "mid_price": 41970.5,
                            "live_round_trip_bps": 36.2,
                            "sentiment_value": 10.0,
                            "sentiment_class": "Extreme Fear",
                            "funding_rate_bps": 0.53,
                            "news_score": -0.1,
                            "event_risk": "low",
                            "fee_gate": "clear",
                            "long_weight": 0.028,
                            "action": "hold",
                            "action_reason": "conviction below 0.15 floor",
                            "triggers": [
                                {
                                    "kind": "entry",
                                    "name": "BTC-EUR breakout level",
                                    "threshold_value": 45129.0,
                                    "distance_pct": 8.67,
                                    "met": false
                                },
                                {
                                    "kind": "risk",
                                    "name": "BTC-EUR volatility hurdle",
                                    "threshold_value": 1.5,
                                    "distance_pct": -76.76,
                                    "met": true
                                }
                            ]
                        }
                    ],
                    "thinking": [
                        "cycle 79 — paper money only",
                        "BTC-EUR: standing aside with 0.028 conviction"
                    ]
                }
            },
            "recent_thoughts": []
        }"#,
        )
        .unwrap();
        let b = paper_auto_block(&live).unwrap();
        assert!(b.contains("cycle 79, updated 2026-12-18T15:40:45Z"), "{b}");
        assert!(b.contains("Equity: 1002.00 EUR (initial 1000.00 EUR, +2.00 EUR / +0.20%) | Cash: 750.00 EUR | Realised P&L: +12.50 EUR | Fees: 0.45 EUR | Slippage: 0.09 EUR | Trades: 2 | Max DD: 1.25%"), "{b}");
        assert!(
            b.contains("BTC-EUR: 0.006 @ 41000.00 -> 42000.00 EUR, uPnL +6.00 EUR"),
            "{b}"
        );
        assert!(b.contains("hasbrouck-vr-regime=0.183 (+0.00%, 10 updates), elder-triple=0.084 (-3.04%, 10 updates)"), "{b}");
        assert!(b.contains("BTC-EUR: close 41530.00 EUR, mid 41970.50 EUR, RT cost 36.2 bps, F&G 10 (Extreme Fear), funding +0.5 bps, news -0.10 (low), gate clear, conviction 0.028, action hold (conviction below 0.15 floor)"), "{b}");
        assert!(
            b.contains(
                "trigger entry BTC-EUR breakout level @ 45129.00 EUR (+8.67% away, met=false)"
            ),
            "{b}"
        );
        assert!(
            b.contains("trigger risk BTC-EUR volatility hurdle @ 1.50% (-76.76% away, met=true)"),
            "{b}"
        );
        assert!(
            b.contains("BTC-EUR: standing aside with 0.028 conviction"),
            "{b}"
        );
        assert!(!b.contains("[observation clipped]"), "{b}");
        assert!(b.starts_with(PAPER_AUTO_IDENTITY));
    }

    #[test]
    fn a_long_paper_auto_state_is_capped_and_keeps_hers() {
        let reason =
            "the edge is real but thinner than the round trip cost, so the gate stays shut. "
                .repeat(8);
        let mut payload = paper_auto_payload();
        payload["state"]["last_thought"]["markets"] = json!((0..12)
            .map(|i| json!({
                "market": format!("TOK-{i}-EUR"),
                "close_eur": 10.0 + i as f64,
                "action": "hold",
                "action_reason": reason
            }))
            .collect::<Vec<Value>>());
        let b = paper_auto_block(&payload).unwrap();
        assert!(b.contains("[observation clipped]"));
        assert!(b.contains("TOK-0-EUR"));
        assert!(b.starts_with(PAPER_AUTO_IDENTITY));
        assert!(
            b.chars().count()
                <= PAPER_AUTO_OBSERVE_CHARS + PAPER_AUTO_IDENTITY.chars().count() + 40,
            "clipped: {}",
            b.chars().count()
        );
    }

    #[test]
    fn paper_auto_block_renders_live_headlines_and_wire_extras_and_omits_when_absent() {
        let enriched: Value = serde_json::from_str(r#"{
            "active": true,
            "state": {
                "cycle": 210,
                "updated_at": "2026-12-18T18:00:00Z",
                "initial_capital_eur": 1000.0,
                "cash_eur": 800.0,
                "last_thought": {
                    "cycle": 210,
                    "markets": [
                        {
                            "market": "BTC-EUR",
                            "close_eur": 43000.0,
                            "mid_eur": 43000.0,
                            "round_trip_cost_bps": 20.0,
                            "fear_greed": 12,
                            "fear_greed_class": "extreme fear",
                            "funding_bps": 0.5,
                            "news_score": -0.5,
                            "event_risk": "high",
                            "gate": "clear",
                            "long_weight": 0.70,
                            "action": "buy",
                            "action_reason": "edge clears the gate",
                            "factor_size_mult": 1.10,
                            "book_imbalance": 0.42,
                            "basis_bps": 4.2,
                            "change_24h_pct": 2.35,
                            "sentiment_delta_7d": -8.0,
                            "recommended_regime": "neutral",
                            "factor_notes": ["extreme fear contrarian tailwind"],
                            "top_headlines": [
                                {"title": "Bitcoin slips below 43k as ETF outflows accelerate", "source": "coindesk.com", "score": -0.5, "risk_hits": ["hack", "sec"]},
                                {"title": "Fed minutes hint at patience", "source": "theblock.co", "score": 0.2, "risk_hits": []},
                                {"title": "third headline must be ignored", "source": "x.com", "score": 0.1, "risk_hits": ["reg"]}
                            ]
                        },
                        {
                            "market": "ETH-EUR",
                            "close_eur": 2300.0,
                            "mid_eur": 2300.0,
                            "action": "hold",
                            "action_reason": "flat"
                        }
                    ],
                    "thinking": ["extreme fear gives the tailwind: size up, but the gate holds."]
                }
            },
            "recent_thoughts": []
        }"#).unwrap();
        let b = paper_auto_block(&enriched).unwrap();
        assert!(b.starts_with(PAPER_AUTO_IDENTITY), "{b}");
        assert!(
            !b.contains("[observation clipped]"),
            "fits the paper-auto budget: {b}"
        );
        // The factor sizing multiplier rides on the market line whenever the engine sent one.
        assert!(
            b.contains("action buy (edge clears the gate) size 1.10x"),
            "{b}"
        );
        // The compact wire-extras subline, with the Fear & Greed 7-day move trimmed of its ".0".
        assert!(b.contains("    wire: 24h +2.35%, book imb +0.42, basis +4.2 bps, F&G 7d -8, regime neutral, size 1.10x (extreme fear contrarian tailwind)"), "{b}");
        // Up to two scored headlines, the risk categories only where the engine flagged some.
        assert!(b.contains("    headline (coindesk.com, -0.50): Bitcoin slips below 43k as ETF outflows accelerate [risk: hack, sec]"), "{b}");
        assert!(
            b.contains("    headline (theblock.co, +0.20): Fed minutes hint at patience"),
            "{b}"
        );
        assert!(
            !b.contains("third headline must be ignored"),
            "only the top two headlines"
        );
        // The plain ETH-EUR market carries none of the extras, so it adds neither subline.
        assert_eq!(b.matches("\n    wire:").count(), 1, "one wire subline: {b}");
        assert_eq!(
            b.matches("\n    headline (").count(),
            2,
            "two headlines: {b}"
        );
        // Backwards compatibility: the older payload shape omits every extra line cleanly.
        let base = paper_auto_block(&paper_auto_payload()).unwrap();
        assert!(
            !base.contains("\n    wire:"),
            "no wire subline without the extras"
        );
        assert!(
            !base.contains("\n    headline ("),
            "no headline lines without top_headlines"
        );
        assert!(
            !base.contains(" size "),
            "no sizing multiplier without factor_size_mult"
        );
    }

    #[test]
    fn paper_auto_block_returns_none_when_inactive_or_missing_state() {
        assert!(paper_auto_block(&json!({"active": false, "state": {"cycle": 3}})).is_none());
        assert!(paper_auto_block(&json!({"active": true})).is_none());
        assert!(paper_auto_block(&json!({"state": {}})).is_none());
        assert!(paper_auto_block(&json!({"active": "true", "state": {}})).is_none());
        assert!(paper_auto_block(&json!({"active": true, "state": []})).is_none());
        assert!(paper_auto_block(&Value::Null).is_none());
    }

    #[test]
    fn the_desk_token_is_the_env_or_a_file_and_never_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("lucina-trading.token");
        std::fs::write(&good, "  file_token\n").unwrap();
        let blank = dir.path().join("blank.token");
        std::fs::write(&blank, "   \n").unwrap();
        assert_eq!(
            trading_token_from(Some(" env_token "), None).as_deref(),
            Some("env_token")
        );
        assert_eq!(
            trading_token_from(Some(""), Some(good.to_str().unwrap())).as_deref(),
            Some("file_token")
        );
        assert_eq!(
            trading_token_from(Some("   "), Some(good.to_str().unwrap())).as_deref(),
            Some("file_token")
        );
        assert_eq!(
            trading_token_from(None, Some(blank.to_str().unwrap())),
            None
        );
        // A token file that is not there is no token, and no error.
        assert_eq!(
            trading_token_from(None, Some(dir.path().join("gone.token").to_str().unwrap())),
            None
        );
        assert_eq!(trading_token_from(None, None), None);
        assert_eq!(trading_token_from(Some(""), Some("")), None);
    }

    #[tokio::test]
    async fn trading_context_reads_paper_auto_with_plugin_token_header() {
        use wiremock::matchers::header;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/paper-auto"))
            .and(header("x-lucina-plugin-token", "desk_test_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(paper_auto_payload()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/state"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"running": true})))
            .expect(0)
            .mount(&server)
            .await;
        let c = trading_context_at_with_token(
            &reqwest::Client::new(),
            &server.uri(),
            Some("desk_test_token"),
        )
        .await;
        assert!(c.running);
        assert!(c.block.contains("Equity: 1345.78 EUR"));
        assert!(c.block.contains("Weights (Online Hedge): breakout=0.311"));
        assert!(c.block.contains("trigger entry breakout above 95k"));
        assert!(c.block.contains(PAPER_AUTO_IDENTITY));
        assert!(!c.block.contains(TRADING_IDENTITY));
    }

    #[tokio::test]
    async fn trading_context_falls_back_to_legacy_state_when_paper_auto_returns_404() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/paper-auto"))
            .respond_with(
                ResponseTemplate::new(404).set_body_json(json!({"error": "unknown route"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/state"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"running": true, "mode": "paper"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/observe"))
            .respond_with(ResponseTemplate::new(200).set_body_string(OBS))
            .expect(1)
            .mount(&server)
            .await;
        let c = trading_context_at_with_token(&reqwest::Client::new(), &server.uri(), Some("nope"))
            .await;
        assert!(c.running);
        assert!(c.block.contains("(paper; trading now)"));
        assert!(c.block.contains(TRADING_IDENTITY));
        assert!(!c.block.contains(PAPER_AUTO_IDENTITY));
    }

    /// A `lucina-trading` still on the retired `serve`, answering 200 with its own engine off.
    #[tokio::test]
    async fn an_inactive_paper_auto_answer_still_falls_back_to_the_legacy_state() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/paper-auto"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"active": false, "state": null})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/state"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"running": false, "mode": "paper"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/observe"))
            .respond_with(ResponseTemplate::new(200).set_body_string(OBS))
            .expect(1)
            .mount(&server)
            .await;
        let c = trading_context_at_with_token(&reqwest::Client::new(), &server.uri(), None).await;
        assert!(!c.running);
        assert!(c.block.contains(TRADING_IDENTITY));
        assert!(!c.block.contains(PAPER_AUTO_IDENTITY));
    }
}

#[cfg(test)]
mod calendar_create_tests {
    use super::*;
    use wiremock::matchers::{body_partial_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TZ: Tz = chrono_tz::Europe::Copenhagen;

    fn now() -> DateTime<Utc> {
        // Thursday 29 October 2026, 20:00 in Copenhagen.
        DateTime::parse_from_rfc3339("2026-10-29T19:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn secretary(server: &MockServer, dir: &std::path::Path) -> Secretary {
        let tok = dir.join("svc.token");
        std::fs::write(&tok, "svc_test\n").unwrap();
        Secretary {
            http: reqwest::Client::new(),
            url: Some(server.uri()),
            token_file: Some(tok),
        }
    }

    const ASK: &str = "add Claude Max 5x unlocks to my calendar on 30/10 at 23:00";

    fn owner() -> CalendarCaller {
        CalendarCaller::Owner {
            channel: "ios".into(),
        }
    }

    #[tokio::test]
    async fn an_event_said_plainly_goes_in_his_calendar_with_a_link_to_it() {
        let server = MockServer::start().await;
        let event = json!({"id": "lucina:ev_1", "source": "lucina", "title": "Mentor session",
                           "start": "2026-11-06T11:30:00.000Z", "end": "2026-11-06T12:30:00.000Z", "allDay": false});
        Mock::given(method("POST"))
            .and(path("/v1/calendar/events"))
            .and(body_partial_json(json!({"title": "Mentor session", "start": "2026-11-06T12:30:00+01:00", "end": "2026-11-06T13:30:00+01:00"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"created": true, "event": event})))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let s = secretary(&server, dir.path());
        let st = BridgeState::default();
        let o = calendar_turn(
            &s,
            &st,
            "Mentor session 6 november at 12:30",
            "chat-1",
            &owner(),
            now(),
            TZ,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            o.reply,
            "Added to your calendar: \"Mentor session\", Friday 6 November at 12:30."
        );
        assert_eq!(o.routes, vec![undo_action("en")]);
        // Live (an https server) the reply links to the event in the Calendar tab.
        let live = Secretary {
            url: Some("https://getsecretary.tech/".into()),
            ..secretary(&server, dir.path())
        };
        let link = event_link(&live, &o.events[0]);
        assert_eq!(
            link.as_deref(),
            Some("https://getsecretary.tech/calendar?event=lucina%3Aev_1")
        );
        let created = cal::parse_event("Mentor session 6 november at 12:30", now(), TZ)
            .unwrap()
            .unwrap();
        assert_eq!(
            cal::added_text(&created, TZ, link.as_deref()),
            "Added to your calendar: \"Mentor session\", Friday 6 November at 12:30. [Open in calendar](https://getsecretary.tech/calendar?event=lucina%3Aev_1)"
        );
        // A reminder is not the calendar's.
        assert!(calendar_turn(
            &s,
            &st,
            "ricordami domani alle 9 di pagare",
            "chat-1",
            &owner(),
            now(),
            TZ
        )
        .await
        .is_none());
    }

    #[tokio::test]
    async fn the_owner_gets_the_event_at_once_with_an_undo() {
        let server = MockServer::start().await;
        let event = json!({"id": "google:new1", "title": "Claude Max 5x unlocks", "start": "2026-10-30T22:00:00.000Z",
                           "end": "2026-10-30T23:00:00.000Z", "allDay": false, "url": "https://calendar.google.com/event?eid=new1"});
        Mock::given(method("POST"))
            .and(path("/v1/calendar/events"))
            .and(body_partial_json(
                json!({"title": "Claude Max 5x unlocks", "start": "2026-10-30T23:00:00+01:00"}),
            ))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(json!({"created": true, "event": event})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/calendar/proposals"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "prop_x"})))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/v1/calendar/events/google%3Anew1"))
            .and(query_param("confirm", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"deleted": true})))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let s = secretary(&server, dir.path());
        let st = BridgeState::default();
        let o = calendar_turn(&s, &st, ASK, "chat-1", &owner(), now(), TZ)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            o.reply,
            "Added to your calendar: \"Claude Max 5x unlocks\", Friday 30 October at 23:00. [Open in Google Calendar](https://calendar.google.com/event?eid=new1)"
        );
        assert_eq!(
            o.action_result,
            "[calendar event created: Claude Max 5x unlocks]"
        );
        assert_eq!(o.events.len(), 1);
        assert_eq!(o.routes, vec![undo_action("en")]);
        assert_eq!(o.routes[0]["payload"]["text"], "undo");
        // Undo in another chat does nothing; in the same chat it deletes the event, once.
        assert!(
            calendar_turn(&s, &st, "undo", "chat-2", &owner(), now(), TZ)
                .await
                .is_none()
        );
        let u = calendar_turn(&s, &st, "undo", "chat-1", &owner(), now(), TZ)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            u.reply,
            "Undone: \"Claude Max 5x unlocks\" is off your calendar."
        );
        assert!(
            calendar_turn(&s, &st, "undo", "chat-1", &owner(), now(), TZ)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn clients_propose_and_agents_are_refused() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/calendar/events"))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/calendar/proposals"))
            .and(body_partial_json(
                json!({"title": "Claude Max 5x unlocks", "from": "mcp:claude-ai"}),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "prop_1"})))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let s = secretary(&server, dir.path());
        let st = BridgeState::default();
        let client = CalendarCaller::Client {
            from: "mcp:claude-ai".into(),
        };
        let o = calendar_turn(&s, &st, ASK, "m", &client, now(), TZ)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            o.reply,
            "I proposed \"Claude Max 5x unlocks\", Friday 30 October at 23:00: confirm it in Secretary → Links."
        );
        assert!(o.routes.is_empty());
        assert_eq!(
            calendar_turn(&s, &st, ASK, "g", &CalendarCaller::Guarded, now(), TZ)
                .await
                .unwrap()
                .unwrap_err(),
            "calendar.create"
        );
        // No undo for a client's turn.
        assert!(calendar_turn(&s, &st, "undo", "m", &client, now(), TZ)
            .await
            .is_none());
    }

    #[tokio::test]
    async fn a_google_failure_becomes_a_proposal_with_the_reason() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/calendar/events"))
            .respond_with(ResponseTemplate::new(409).set_body_json(
                json!({"error": {"code": "google_not_connected", "message": "Connect Google Calendar in Links first"}}),
            ))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/calendar/proposals"))
            .and(body_partial_json(
                json!({"from": "lucina:ios", "reason": "Google Calendar isn't connected"}),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "prop_2"})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/calendar/proposals"))
            .and(body_partial_json(json!({"from": "lucina:telegram"})))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let s = secretary(&server, dir.path());
        let st = BridgeState::default();
        let o = calendar_turn(&s, &st, ASK, "chat-1", &owner(), now(), TZ)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            o.reply,
            "I couldn't add it directly (Google Calendar isn't connected), so I proposed it instead: \"Claude Max 5x unlocks\", Friday 30 October at 23:00. Confirm it in Secretary → Links."
        );
        assert!(o.routes.is_empty());
        // The proposal fails too: say so plainly.
        let tg = CalendarCaller::Owner {
            channel: "telegram".into(),
        };
        let o = calendar_turn(&s, &st, ASK, "chat-2", &tg, now(), TZ)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            o.reply,
            "I couldn't: Google Calendar needs reconnecting in Secretary → Links."
        );
    }
}
