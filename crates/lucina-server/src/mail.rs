//! LuciMail on the secretary API: `/api/secretary/mail/*`.
//!
//! The program is LuciMail, on Juno when `LUCIMAIL_SSH` is set. The OAuth token stays in the account
//! file; these routes only pass the message id, the recipient and the text.
//!
//! - `POST /mail/accounts` → `{addresses: [{address, account, connected, tools}]}`
//! - `POST /mail/list` `{count?, account?, folder?, since_uid?}` → `{account, folder, messages: [{id, uid, date, from, subject}]}`
//! - `POST /mail/read` `{id | uid, account?, folder?}` → `{account, id, uid, folder, text, html, attachments}`
//! - `POST /mail/folders` `{account?}` → `{account, folders: [{id, name, kind}]}`
//! - `POST /mail/entities` → `{entities: [{name, grants: [{address, actions}]}]}`
//! - `POST /mail/send` `{to, subject, text, account?}` → `{sent: true, account, to}`
//! - `POST /mail/protocols` → `{protocols, presets, overrides, how}`
//! - `POST /mail/register/start` `{protocol, email}` → the OAuth link and code, with `registration_id`
//! - `POST /mail/register/finish` `{registration_id}` → what the program answered
//! - `POST /mail/register/account` `{protocol, email, secret, host/port overrides}` → what the program answered
//!
//! The secret of a registration goes to LuciMail on stdin alone: it is never an
//! argument, never a log field and never part of an error line.
//!
//! `account` is an address. With one address that has the tool, it can be
//! left out. An address that was removed, or a tool that was taken off, is refused.
//! `folder` is the inbox unless named; `since_uid` keeps only the newer messages.
//! A message is the `id` `list` gave: a number in an IMAP mailbox, an opaque
//! Microsoft Graph string in an Outlook or university one, where `since_uid`
//! cannot order the rows and every letter of the folder comes back.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Method;
use axum::response::Response;
use lucina_tools::mail::{self, Cap, Entity, Folder, Listed, Mailbox};
use serde_json::{json, Value};

use crate::api::{ok, read_json, ApiError};

const BODY_BYTES: usize = 64 * 1024;
const CAPS_TTL: Duration = Duration::from_secs(60);
const ENTITIES_TTL: Duration = Duration::from_secs(60);
const FOLDERS_TTL: Duration = Duration::from_secs(300);
const MAX_CACHED_BODIES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MailboxKey {
    bin: PathBuf,
    dir: PathBuf,
    ssh_host: Option<String>,
}

impl MailboxKey {
    fn of(box_: &Mailbox) -> Self {
        Self {
            bin: box_.bin.clone(),
            dir: box_.dir.clone(),
            ssh_host: box_.ssh_host.clone(),
        }
    }
}

#[derive(Default)]
struct MailCache {
    caps: HashMap<MailboxKey, (Instant, Vec<Cap>)>,
    entities: HashMap<MailboxKey, (Instant, Vec<Entity>)>,
    folders: HashMap<(MailboxKey, String), (Instant, Vec<Folder>)>,
    bodies: HashMap<(MailboxKey, String, String, String), mail::Body>,
    body_order: VecDeque<(MailboxKey, String, String, String)>,
}

impl MailCache {
    fn invalidate_mailbox(&mut self, key: &MailboxKey) {
        self.caps.remove(key);
        self.entities.remove(key);
        self.folders.retain(|(mk, _), _| mk != key);
    }

    fn insert_body(&mut self, k: (MailboxKey, String, String, String), body: mail::Body) {
        if !self.bodies.contains_key(&k) {
            self.body_order.push_back(k.clone());
        }
        self.bodies.insert(k, body);
        while self.bodies.len() > MAX_CACHED_BODIES {
            if let Some(oldest) = self.body_order.pop_front() {
                self.bodies.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

fn cache() -> &'static Mutex<MailCache> {
    static CACHE: OnceLock<Mutex<MailCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(MailCache::default()))
}

fn cached_capabilities(box_: &Mailbox) -> Result<(Vec<Cap>, bool), String> {
    let key = MailboxKey::of(box_);
    if let Ok(guard) = cache().lock() {
        if let Some((at, caps)) = guard.caps.get(&key) {
            if at.elapsed() < CAPS_TTL {
                return Ok((caps.clone(), true));
            }
        }
    }
    let fresh = box_.capabilities()?;
    if let Ok(mut guard) = cache().lock() {
        guard.caps.insert(key, (Instant::now(), fresh.clone()));
    }
    Ok((fresh, false))
}

fn refresh_capabilities(box_: &Mailbox) -> Result<Vec<Cap>, String> {
    let fresh = box_.capabilities()?;
    if let Ok(mut guard) = cache().lock() {
        guard
            .caps
            .insert(MailboxKey::of(box_), (Instant::now(), fresh.clone()));
    }
    Ok(fresh)
}

fn resolve_cached(box_: &Mailbox, requested: Option<&str>, tool: &str) -> Result<String, String> {
    let (caps, from_cache) = cached_capabilities(box_)?;
    match mail::pick(&caps, requested, tool) {
        Ok(name) => Ok(name),
        Err(err) if from_cache => {
            // Re-check live once before refusing so a newly added account or grant works immediately.
            let fresh = refresh_capabilities(box_)?;
            mail::pick(&fresh, requested, tool).or(Err(err))
        }
        Err(err) => Err(err),
    }
}

fn cached_entities(box_: &Mailbox) -> Result<Vec<Entity>, String> {
    let key = MailboxKey::of(box_);
    if let Ok(guard) = cache().lock() {
        if let Some((at, entities)) = guard.entities.get(&key) {
            if at.elapsed() < ENTITIES_TTL {
                return Ok(entities.clone());
            }
        }
    }
    let fresh = box_.entities()?;
    if let Ok(mut guard) = cache().lock() {
        guard.entities.insert(key, (Instant::now(), fresh.clone()));
    }
    Ok(fresh)
}

fn cached_folders(box_: &Mailbox, account: &str) -> Vec<Folder> {
    let key = (MailboxKey::of(box_), account.to_string());
    if let Ok(guard) = cache().lock() {
        if let Some((at, folders)) = guard.folders.get(&key) {
            if at.elapsed() < FOLDERS_TTL {
                return folders.clone();
            }
        }
    }
    let fresh = box_.folder_list(account);
    if let Ok(mut guard) = cache().lock() {
        guard.folders.insert(key, (Instant::now(), fresh.clone()));
    }
    fresh
}

fn cached_read_body(
    box_: &Mailbox,
    account: &str,
    id: &str,
    folder: &str,
) -> Result<mail::Body, String> {
    let key = (
        MailboxKey::of(box_),
        account.to_string(),
        folder.to_string(),
        id.to_string(),
    );
    if let Ok(guard) = cache().lock() {
        if let Some(body) = guard.bodies.get(&key) {
            return Ok(body.clone());
        }
    }
    let fresh = box_.read_body(account, id, folder)?;
    if let Ok(mut guard) = cache().lock() {
        guard.insert_body(key, fresh.clone());
    }
    Ok(fresh)
}

pub async fn route(
    _st: &crate::AppState,
    method: &Method,
    parts: &[String],
    body: Body,
) -> Result<Response, ApiError> {
    if *method != Method::POST {
        return Err(ApiError::method_not_allowed(&["POST"]));
    }
    let b = read_json(body, BODY_BYTES).await?;
    // `register/start` is one action of two parts, not a folder of routes.
    let action = parts.join("/");
    let fields = log_fields(&b);
    let box_ = Mailbox::from_env();
    let action_for_run = action.clone();
    let data = tokio::task::spawn_blocking(move || run(&box_, &action_for_run, &b))
        .await
        .map_err(|_| ApiError::new(500, "mail_failed", "lucimail stopped"))?;
    match &data {
        Ok(_) => tracing::info!(
            action = %action,
            account = %fields.account,
            to = %fields.to,
            subject = %fields.subject,
            "lucimail"
        ),
        Err(e) => tracing::warn!(
            action = %action,
            account = %fields.account,
            to = %fields.to,
            subject = %fields.subject,
            error = %e,
            "lucimail"
        ),
    }
    let data = data.map_err(mail_error)?;
    Ok(ok(data))
}

/// What a mail log line may say. The message text stays out of the log.
struct LogFields {
    account: String,
    to: String,
    subject: String,
}

fn log_fields(body: &Value) -> LogFields {
    LogFields {
        account: account_of(body).unwrap_or_default(),
        to: body
            .get("to")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        subject: body
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
    }
}

fn account_of(body: &Value) -> Option<String> {
    for key in ["account", "from", "sender", "fromAddress", "from_address"] {
        if let Some(value) = body.get(key) {
            if let Some(found) = sender_value(value) {
                return Some(found);
            }
        }
    }
    None
}

fn sender_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                None
            } else {
                Some(text.to_string())
            }
        }
        Value::Object(map) => {
            for key in ["address", "email", "account", "from"] {
                if let Some(found) = map.get(key).and_then(Value::as_str) {
                    let found = found.trim();
                    if !found.is_empty() {
                        return Some(found.to_string());
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// What Jev's email action does with LuciMail. A letter written out in
/// `message` (from, to, subject, body) is sent. A bare `email.send` says what
/// `mail_send` needs and sends nothing. List and read use the one address that
/// has the tool, or say which addresses he has to name.
pub async fn from_message(action: &str, message: &str) -> String {
    if action == "email.accounts" || lucina_intent::computer_route::mail_status_question(message) {
        let message = message.to_owned();
        let joined = tokio::task::spawn_blocking(move || account_status(&message))
            .await
            .unwrap_or_else(|_| Err("lucimail stopped".into()));
        return match joined {
            Ok(text) => text,
            Err(e) => e,
        };
    }
    if action == "email.send" {
        if let Some(letter) = lucina_intent::computer_route::composed_send(message) {
            let letter = letter.clone();
            let joined = tokio::task::spawn_blocking(move || send_composed(&letter))
                .await
                .unwrap_or_else(|_| Err("lucimail stopped".into()));
            return match joined {
                Ok(text) => text,
                Err(e) => e,
            };
        }
    }
    from_intent(action).await
}

pub async fn from_intent(action: &str) -> String {
    let action = action.to_owned();
    let joined = tokio::task::spawn_blocking(move || from_intent_blocking(&action))
        .await
        .unwrap_or_else(|_| Err("lucimail stopped".into()));
    match joined {
        Ok(text) => text,
        Err(e) => e,
    }
}

fn account_status(message: &str) -> Result<String, String> {
    let caps = Mailbox::from_env().capabilities()?;
    let asked = capture_address(message);
    if caps.is_empty() {
        return Ok("No address is signed in on LuciMail.".into());
    }
    let mut lines = Vec::new();
    for cap in &caps {
        if let Some(asked) = asked.as_deref() {
            if !cap.address.eq_ignore_ascii_case(asked) && !cap.name.eq_ignore_ascii_case(asked) {
                continue;
            }
        }
        lines.push(cap.summary());
    }
    if lines.is_empty() {
        return Ok(format!(
            "{} is not signed in on LuciMail.",
            asked.unwrap_or_default()
        ));
    }
    Ok(lines.join("\n"))
}

fn capture_address(text: &str) -> Option<String> {
    let re = lucina_intent::jsre::Re::try_new(
        r"\b([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,})\b",
        "",
    )
    .ok()?;
    Some(re.exec(text)?.get(1)?.as_str().to_string())
}

fn send_composed(letter: &lucina_intent::computer_route::ComposedSend) -> Result<String, String> {
    let box_ = Mailbox::from_env();
    let name = box_.resolve(Some(letter.from.as_str()), "mail_send")?;
    box_.send(&name, &letter.to, &letter.subject, &letter.body)?;
    Ok(format!(
        "Sent from {} to {}.\nSubject: {}",
        letter.from, letter.to, letter.subject
    ))
}

fn from_intent_blocking(action: &str) -> Result<String, String> {
    let tool = match action {
        "email.list" => "mail_list",
        "email.read" => "mail_read",
        "email.send" => "mail_send",
        _ => return Err("that is not a mail action".into()),
    };
    if action == "email.send" {
        return Ok(
            "Sending is mail_send. It needs the address, who it goes to, a one-line subject and the text, and only when you asked to send it. Nothing was sent."
                .into(),
        );
    }
    let box_ = Mailbox::from_env();
    let name = box_.resolve(None, tool)?;
    if action == "email.list" {
        let rows = box_.list(&name, 15)?;
        if rows.is_empty() {
            return Ok(format!("{name}: the inbox is empty"));
        }
        let mut out = format!("{name}: {} shown", rows.len());
        for row in rows {
            out.push_str(&format!(
                "\n{}\t{}\t{}\t{}",
                row.id, row.date, row.from, row.subject
            ));
        }
        return Ok(out);
    }
    let rows = box_.list(&name, 1)?;
    let Some(row) = rows.first() else {
        return Ok(format!("{name}: the inbox is empty"));
    };
    let text = box_.read_id(&name, &row.id)?;
    Ok(format!("{name}\nid {}\n{text}", row.id))
}

fn run(box_: &Mailbox, action: &str, body: &Value) -> Result<Value, String> {
    let mut requested = account_of(body);
    if requested.is_none() {
        let tool = match action {
            "list" => "mail_list",
            "read" => "mail_read",
            "folders" => "mail_folders",
            "send" => "mail_send",
            _ => "",
        };
        // A registration names no account: the desk is not asked who it is for.
        if !tool.is_empty() {
            if let Ok((caps, _)) = cached_capabilities(box_) {
                requested = sender_mentioned(body, &caps, tool);
            }
        }
    }
    let requested = requested.as_deref();
    match action {
        "accounts" => {
            let (caps, _) = cached_capabilities(box_)?;
            Ok(json!({
                "addresses": caps.iter().map(|c| json!({
                    "address": c.address,
                    "account": c.name,
                    "connected": c.connected,
                    "tools": c.tools,
                })).collect::<Vec<_>>(),
            }))
        }
        "list" => {
            let count = body.get("count").and_then(Value::as_u64).unwrap_or(15);
            if !(1u64..=50).contains(&count) {
                return Err("count must be 1..=50".into());
            }
            let folder = folder_of(body)?;
            let since_uid = since_uid_of(body)?;
            let name = resolve_cached(box_, requested, "mail_list")?;
            let rows = box_.list_in(&name, count as u32, &folder)?;
            Ok(json!({
                "account": name,
                "folder": folder,
                "messages": messages_json(&mail::since_filter(rows, since_uid)),
            }))
        }
        "read" => {
            let id = message_id_of(body)?;
            let folder = folder_of(body)?;
            let name = resolve_cached(box_, requested, "mail_read")?;
            let letter = cached_read_body(box_, &name, &id, &folder)?;
            Ok(letter_json(&name, &id, &folder, &letter))
        }
        "folders" => {
            let name = resolve_any(box_, requested, &["mail_folders", "mail_list"])?;
            Ok(json!({
                "account": name,
                "folders": folders_json(&cached_folders(box_, &name)),
            }))
        }
        "entities" => Ok(json!({ "entities": entities_json(&cached_entities(box_)?) })),
        "send" => {
            let to = text_field(body, "to")?;
            let subject = text_field(body, "subject")?;
            let text = text_field(body, "text")?;
            let name = resolve_cached(box_, requested, "mail_send")?;
            box_.send(&name, to, subject, text)?;
            Ok(json!({ "sent": true, "account": name, "to": to }))
        }
        "protocols" => box_.protocols(),
        "register/start" => {
            let protocol = text_field(body, "protocol")?;
            let email = text_field(body, "email")?;
            box_.register_start(protocol, email)
        }
        "register/finish" => {
            let id = text_field(body, "registration_id")?;
            let res = box_.register_finish(id);
            if res.is_ok() {
                if let Ok(mut guard) = cache().lock() {
                    guard.invalidate_mailbox(&MailboxKey::of(box_));
                }
            }
            res
        }
        // The secret is read into the request and written to the program's
        // stdin; nothing here quotes a field of the body back.
        "register/account" => {
            let req = mail::RegisterAccountRequest::from_json(body)?;
            let res = box_.register_account(&req);
            if res.is_ok() {
                if let Ok(mut guard) = cache().lock() {
                    guard.invalidate_mailbox(&MailboxKey::of(box_));
                }
            }
            res
        }
        _ => Err("unknown mail route".into()),
    }
}

/// The folder a request names, or the inbox. Anything the program could not be
/// handed as a name is refused.
fn folder_of(body: &Value) -> Result<String, String> {
    match body.get("folder") {
        None | Some(Value::Null) => Ok(mail::DEFAULT_FOLDER.to_string()),
        Some(Value::String(raw)) if raw.trim().is_empty() => Ok(mail::DEFAULT_FOLDER.to_string()),
        Some(Value::String(raw)) => {
            mail::safe_folder(raw).ok_or_else(|| "folder is not a folder name".into())
        }
        Some(_) => Err("folder is not a folder name".into()),
    }
}

/// Only the messages newer than this uid, when the caller has seen the rest.
fn since_uid_of(body: &Value) -> Result<Option<u64>, String> {
    match body.get("since_uid") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| "since_uid must be a number".into()),
    }
}

/// The message to read: the `id` list gave, or the `uid` an older caller sends.
/// A Graph id is not a number, so `id` is the only way to a university letter.
fn message_id_of(body: &Value) -> Result<String, String> {
    let ok = |id: &str| !id.is_empty() && !id.chars().any(|c| c.is_whitespace() || c.is_control());
    if let Some(id) = body.get("id").filter(|v| !v.is_null()) {
        let id = match id {
            Value::String(raw) => raw.trim().to_string(),
            Value::Number(n) => n.to_string(),
            _ => return Err("id is not a message id".into()),
        };
        return if ok(&id) {
            Ok(id)
        } else {
            Err("id is not a message id".into())
        };
    }
    match body.get("uid") {
        None | Some(Value::Null) => Err("uid or id is required".into()),
        Some(uid) => uid
            .as_u64()
            .filter(|uid| *uid > 0)
            .map(|uid| uid.to_string())
            .ok_or_else(|| "uid must be at least 1".into()),
    }
}

/// The first tool the address may do. Listing is asked after folders so a desk
/// that granted only `list` still gets its folders.
fn resolve_any(box_: &Mailbox, requested: Option<&str>, tools: &[&str]) -> Result<String, String> {
    let mut last = Err("that address is not one of the LuciMail addresses".to_string());
    for tool in tools {
        last = resolve_cached(box_, requested, tool);
        if last.is_ok() {
            return last;
        }
    }
    last
}

fn messages_json(rows: &[Listed]) -> Vec<Value> {
    rows.iter()
        .map(|r| {
            json!({
                "id": r.id,
                "uid": r.uid,
                "date": r.date,
                "from": r.from,
                "subject": r.subject,
            })
        })
        .collect()
}

/// A read message. `uid` is 0 when the mailbox gives Graph ids, which the
/// caller has to read back as `id`. `html` is null and `attachments` empty when
/// the program has no `read-json`: the text alone is still the letter.
fn letter_json(name: &str, id: &str, folder: &str, letter: &mail::Body) -> Value {
    json!({
        "account": name,
        "id": id,
        "uid": mail::uid_of(id),
        "folder": folder,
        "text": letter.text,
        "html": letter.html,
        "attachments": letter.attachments.iter().map(|a| json!({
            "name": a.name,
            "size": a.size,
            "mime": a.mime,
        })).collect::<Vec<_>>(),
    })
}

fn folders_json(folders: &[Folder]) -> Vec<Value> {
    folders
        .iter()
        .map(|f| json!({"id": f.id, "name": f.name, "kind": f.kind}))
        .collect()
}

fn entities_json(entities: &[Entity]) -> Vec<Value> {
    entities
        .iter()
        .map(|e| {
            json!({
                "name": e.name,
                "grants": e.grants.iter().map(|g| json!({
                    "address": g.address,
                    "actions": g.actions,
                })).collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// If the request names exactly one signed-in mailbox that can do `tool`, use it.
fn sender_mentioned(body: &Value, caps: &[lucina_tools::mail::Cap], tool: &str) -> Option<String> {
    let blob = body.to_string().to_ascii_lowercase();
    let hits: Vec<_> = caps
        .iter()
        .filter(|cap| cap.connected && cap.allows(tool))
        .filter(|cap| {
            let address = cap.address.to_ascii_lowercase();
            if !address.is_empty() && blob.contains(&address) {
                return true;
            }
            let name = cap.name.to_ascii_lowercase();
            !name.is_empty() && blob.contains(&format!("\"{name}\""))
        })
        .collect();
    match hits.as_slice() {
        [one] => Some(if one.name.is_empty() {
            one.address.clone()
        } else {
            one.name.clone()
        }),
        _ => None,
    }
}

fn mail_error(message: String) -> ApiError {
    if message == "unknown mail route" {
        ApiError::not_found()
    } else if message.starts_with("lucimail") {
        ApiError::new(502, "mail_failed", message)
    } else {
        ApiError::bad_request(message)
    }
}

fn text_field<'a>(body: &'a Value, key: &str) -> Result<&'a str, String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{key} is required"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_names_the_sender_and_not_the_letter() {
        let body = json!({
            "from": "flapore1711@gmail.com",
            "to": "vitologiuseppe17@gmail.com",
            "subject": "LuciMail test",
            "text": "the letter itself stays out of the log"
        });
        let fields = log_fields(&body);
        assert_eq!(fields.account, "flapore1711@gmail.com");
        assert_eq!(fields.to, "vitologiuseppe17@gmail.com");
        assert_eq!(fields.subject, "LuciMail test");
    }

    #[test]
    fn from_is_the_same_as_account() {
        let body =
            json!({"from": "gvitolocs@gmail.com", "to": "a@b.c", "subject": "s", "text": "t"});
        assert_eq!(account_of(&body).as_deref(), Some("gvitolocs@gmail.com"));
    }

    #[test]
    fn a_nested_sender_counts() {
        let body = json!({"sender": {"address": "gvitolocs@gmail.com"}});
        assert_eq!(account_of(&body).as_deref(), Some("gvitolocs@gmail.com"));
    }

    #[test]
    fn a_letter_that_names_one_mailbox_uses_it() {
        use lucina_tools::mail::Cap;
        let caps = vec![
            Cap {
                address: "gvitolocs@gmail.com".into(),
                name: "gvitolocs".into(),
                connected: true,
                tools: vec!["mail_send".into()],
            },
            Cap {
                address: "mylucina20@gmail.com".into(),
                name: "mylucina20".into(),
                connected: true,
                tools: vec!["mail_send".into()],
            },
        ];
        let body =
            json!({"to": "burim.kurosi@ingka.ikea.com", "text": "send as gvitolocs@gmail.com"});
        assert_eq!(
            sender_mentioned(&body, &caps, "mail_send").as_deref(),
            Some("gvitolocs")
        );
    }

    #[test]
    fn the_folder_defaults_to_the_inbox_and_refuses_a_command() {
        assert_eq!(folder_of(&json!({})).unwrap(), "inbox");
        assert_eq!(folder_of(&json!({"folder": null})).unwrap(), "inbox");
        assert_eq!(folder_of(&json!({"folder": "  "})).unwrap(), "inbox");
        assert_eq!(folder_of(&json!({"folder": "Junk"})).unwrap(), "Junk");
        assert!(folder_of(&json!({"folder": "junk; reboot"})).is_err());
        assert!(folder_of(&json!({"folder": 7})).is_err());
        assert_eq!(since_uid_of(&json!({})).unwrap(), None);
        assert_eq!(since_uid_of(&json!({"since_uid": 41})).unwrap(), Some(41));
        assert!(since_uid_of(&json!({"since_uid": "41"})).is_err());
    }

    #[test]
    fn a_read_letter_says_html_and_files() {
        use lucina_tools::mail::Attachment;
        use lucina_tools::mail::Body as Letter;
        let letter = Letter {
            text: "the letter".into(),
            html: Some("<p>the letter</p>".into()),
            attachments: vec![Attachment {
                name: "factura.pdf".into(),
                size: Some(4187),
                mime: Some("application/pdf".into()),
            }],
        };
        let v = letter_json("ada", "7", "Junk", &letter);
        assert_eq!(v["account"], "ada");
        assert_eq!(v["id"], "7");
        assert_eq!(v["uid"], 7);
        assert_eq!(v["folder"], "Junk");
        assert_eq!(v["text"], "the letter");
        assert_eq!(v["html"], "<p>the letter</p>");
        assert_eq!(v["attachments"][0]["name"], "factura.pdf");
        assert_eq!(v["attachments"][0]["size"], 4187);
        // The plain-text answer of an older program keeps the same shape.
        let plain = letter_json(
            "ada",
            "7",
            "inbox",
            &Letter {
                text: "the letter".into(),
                html: None,
                attachments: Vec::new(),
            },
        );
        assert!(plain["html"].is_null());
        assert_eq!(plain["attachments"], json!([]));
        assert_eq!(plain["text"], "the letter");
    }

    #[test]
    fn a_read_takes_the_id_the_list_gave_or_the_uid_of_an_older_caller() {
        assert_eq!(
            message_id_of(&json!({"id": "AAMkADJkZDQyLWM0MzQ="})).unwrap(),
            "AAMkADJkZDQyLWM0MzQ="
        );
        assert_eq!(message_id_of(&json!({"id": " 43620 "})).unwrap(), "43620");
        assert_eq!(message_id_of(&json!({"uid": 43_620})).unwrap(), "43620");
        // The id wins when a caller sends both.
        assert_eq!(
            message_id_of(&json!({"id": "AAMk1", "uid": 7})).unwrap(),
            "AAMk1"
        );
        for bad in [
            json!({}),
            json!({"id": ""}),
            json!({"id": "two words"}),
            json!({"id": "7\nread ada"}),
            json!({"id": {"account": "ada"}}),
            json!({"uid": 0}),
            json!({"uid": "seven"}),
        ] {
            assert!(message_id_of(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_graph_row_is_listed_and_read_by_its_id() {
        let rows = mail::parse_list("AAMkADJkZDQyLWM0MzQ\tdis\tAida\tDeadline\n").unwrap();
        let messages = messages_json(&rows);
        assert_eq!(messages[0]["id"], "AAMkADJkZDQyLWM0MzQ");
        assert_eq!(messages[0]["uid"], 0);
        assert_eq!(
            messages_json(&mail::since_filter(rows, Some(43_620)))[0]["id"],
            "AAMkADJkZDQyLWM0MzQ"
        );
        let letter = letter_json(
            "au810677",
            "AAMkADJkZDQyLWM0MzQ",
            "inbox",
            &mail::Body {
                text: "the letter".into(),
                html: None,
                attachments: Vec::new(),
            },
        );
        assert_eq!(letter["account"], "au810677");
        assert_eq!(letter["id"], "AAMkADJkZDQyLWM0MzQ");
        assert_eq!(letter["uid"], 0);
        assert_eq!(letter["text"], "the letter");
    }

    #[test]
    fn the_read_route_hands_a_graph_id_to_the_program_and_answers_with_both() {
        let dir = scratch("read");
        let bin = dir.join("fake-lucimail");
        std::fs::write(
            &bin,
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$LUCIMAIL_DIR/seen\"; done\nif [ \"$1\" = capabilities ]; then printf '%s\\n' 'au810677@uni.au.dk\tau810677\tconnected\tmail_list mail_read'; exit 0; fi\nif [ \"$1\" = read-json ]; then printf '%s' '{\"text\":\"the letter\",\"html\":\"<p>the letter</p>\"}'; exit 0; fi\nexit 1\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&bin).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&bin, p).unwrap();
        }
        let box_ = Mailbox {
            bin,
            dir: dir.clone(),
            ssh_host: None,
        };
        let out = run(
            &box_,
            "read",
            &json!({"id": "AAMkADJkZDQyLWM0MzQ", "account": "au810677"}),
        )
        .unwrap();
        assert_eq!(out["id"], "AAMkADJkZDQyLWM0MzQ");
        assert_eq!(out["uid"], 0);
        assert_eq!(out["html"], "<p>the letter</p>");
        let seen = std::fs::read_to_string(dir.join("seen")).unwrap();
        assert!(seen.contains("AAMkADJkZDQyLWM0MzQ"), "{seen}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folders_and_entities_come_out_as_rows() {
        use lucina_tools::mail::{Entity, Folder, Grant};
        let folders = folders_json(&[
            Folder {
                id: "INBOX".into(),
                name: "Inbox".into(),
                kind: "inbox".into(),
            },
            Folder {
                id: "[Gmail]/Spam".into(),
                name: "Spam".into(),
                kind: "junk".into(),
            },
        ]);
        assert_eq!(folders[0]["id"], "INBOX");
        assert_eq!(folders[1]["kind"], "junk");
        let entities = entities_json(&[Entity {
            name: "Personal".into(),
            grants: vec![Grant {
                address: "gvitolocs@gmail.com".into(),
                actions: vec!["list".into(), "read".into()],
            }],
        }]);
        assert_eq!(
            entities,
            vec![json!({
                "name": "Personal",
                "grants": [{"address": "gvitolocs@gmail.com", "actions": ["list", "read"]}],
            })]
        );
    }

    #[test]
    fn a_folder_that_is_not_a_name_is_refused() {
        // 400 from the route, before the mailbox is asked anything.
        let e = mail_error(folder_of(&json!({"folder": "junk; reboot"})).unwrap_err());
        assert_eq!(e.status, axum::http::StatusCode::BAD_REQUEST);
        let box_ = Mailbox {
            bin: "/nonexistent/lucimail".into(),
            dir: "/nonexistent".into(),
            ssh_host: None,
        };
        let missing = run(&box_, "entities", &json!({})).unwrap_err();
        assert!(mail_error(missing).status.as_u16() >= 400);
    }

    /// A scratch directory for one fake LuciMail. Named per invocation — the process and a time nonce —
    /// rather than by the pid alone: a pid says which process is asking, not which run of the suite, and
    /// a test that panics leaves its directory behind for the next name-holder to find.
    fn scratch(tag: &str) -> std::path::PathBuf {
        let pid = std::process::id();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("lucimail-{tag}-{pid}-{nonce:x}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A LuciMail that writes down what it was called with and what it was fed.
    fn recording_lucimail(tag: &str) -> (Mailbox, std::path::PathBuf) {
        let dir = scratch(tag);
        let bin = dir.join("fake-lucimail");
        std::fs::write(
            &bin,
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$LUCIMAIL_DIR/seen\"; done\nprintf -- '---\\n' >> \"$LUCIMAIL_DIR/seen\"\ncase \"$1\" in\n  protocols) printf '%s' '{\"protocols\":[{\"name\":\"gmail\",\"method\":\"oauth\",\"required\":[\"email\"]}],\"presets\":[]}'; ;;\n  register-start) printf '%s' '{\"registration_id\":\"reg-1\",\"user_code\":\"ABCD\"}'; ;;\n  register-finish) printf '%s' '{\"added\":\"gmail\"}'; ;;\n  register-account) cat > \"$LUCIMAIL_DIR/stdin\"; printf '%s' '{\"added\":\"imap\"}'; ;;\n  *) echo 'lucimail: unknown command' >&2; exit 1;;\nesac\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&bin).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&bin, p).unwrap();
        }
        (
            Mailbox {
                bin,
                dir: dir.clone(),
                ssh_host: None,
            },
            dir,
        )
    }

    fn forget(dir: &std::path::Path) {
        let _ = std::fs::remove_file(dir.join("seen"));
    }

    fn said(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join("seen")).unwrap_or_default()
    }

    #[test]
    fn a_registration_is_called_by_its_two_part_name() {
        let (box_, dir) = recording_lucimail("register-route");
        let v = run(&box_, "protocols", &json!({})).unwrap();
        assert_eq!(v["protocols"][0]["name"], "gmail");
        // The desk was not asked who the account belongs to: a registration
        // adds an address, it does not read one.
        assert_eq!(said(&dir), "protocols\n---\n");

        forget(&dir);
        let v = run(
            &box_,
            "register/start",
            &json!({"protocol": "gmail", "email": "ada@example.com"}),
        )
        .unwrap();
        assert_eq!(v["registration_id"], "reg-1");
        assert_eq!(said(&dir), "register-start\ngmail\nada@example.com\n---\n");

        forget(&dir);
        let v = run(
            &box_,
            "register/finish",
            &json!({"registration_id": "reg-1"}),
        )
        .unwrap();
        assert_eq!(v["added"], "gmail");
        assert_eq!(said(&dir), "register-finish\nreg-1\n---\n");

        let secret = "aaaa-bbbb-cccc-dddd";
        forget(&dir);
        let v = run(
            &box_,
            "register/account",
            &json!({
                "protocol": "imap",
                "email": "ada@example.com",
                "secret": secret,
                "imap_host": "imap.example.com",
                "imap_port": 993,
            }),
        )
        .unwrap();
        assert_eq!(v["added"], "imap");
        let argv = said(&dir);
        assert!(
            argv.contains("register-account\nimap\nada@example.com\n--imap-host\nimap.example.com\n--imap-port\n993\n"),
            "{argv}"
        );
        assert!(!argv.contains(secret), "the secret was an argument: {argv}");
        assert_eq!(std::fs::read_to_string(dir.join("stdin")).unwrap(), secret);
        // A log line of such a request names nothing of it.
        let fields =
            log_fields(&json!({"protocol": "imap", "email": "ada@example.com", "secret": secret}));
        assert!(fields.account.is_empty() && fields.to.is_empty() && fields.subject.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_registration_that_is_not_filled_in_is_refused_before_the_run() {
        let (box_, dir) = recording_lucimail("register-refused");
        for (action, body, message) in [
            (
                "register/start",
                json!({"email": "ada@example.com"}),
                "protocol is required",
            ),
            (
                "register/start",
                json!({"protocol": "gmail"}),
                "email is required",
            ),
            (
                "register/start",
                json!({"protocol": "gmail; id", "email": "ada@example.com"}),
                "that is not a mail protocol",
            ),
            ("register/finish", json!({}), "registration_id is required"),
            (
                "register/finish",
                json!({"registration_id": "reg 1; id"}),
                "that is not a registration id",
            ),
            (
                "register/account",
                json!({"protocol": "imap", "email": "ada@example.com"}),
                "secret is required",
            ),
            (
                "register/account",
                json!({"protocol": "imap", "email": "ada@example.com", "secret": "x", "imap_port": 99999}),
                "imap_port must be a port 1..=65535",
            ),
        ] {
            forget(&dir);
            assert_eq!(
                run(&box_, action, &body).unwrap_err(),
                message,
                "{action} took {body}"
            );
            assert_eq!(said(&dir), "", "the program ran for {body}");
            assert_eq!(mail_error(message.into()).status.as_u16(), 400);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_route_of_one_part_that_is_not_mail_is_not_found() {
        let box_ = Mailbox {
            bin: "/nonexistent/lucimail".into(),
            dir: "/nonexistent".into(),
            ssh_host: None,
        };
        let e = mail_error(run(&box_, "register", &json!({})).unwrap_err());
        assert_eq!(e.status.as_u16(), 404);
    }

    #[test]
    fn mail_cache_reuses_capabilities_folders_entities_and_bodies_and_invalidates_on_register() {
        let dir = std::env::temp_dir().join(format!("lucimail-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-lucimail");
        std::fs::write(
            &bin,
            "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$LUCIMAIL_DIR/calls\"\ncase \"$1\" in\n  capabilities) printf 'ada@example.com\\tada\\tconnected\\tmail_list mail_read mail_folders\\n';;\n  entities) printf 'Personal\\t1\\n';;\n  entity) printf 'ada@example.com\\tlist read\\n';;\n  folders) printf 'INBOX\\tInbox\\tinbox\\n';;\n  list) printf '7\\t2026-12-29T10:00:00Z\\tbob@example.com\\tHello\\n';;\n  read-json) printf '{\"text\":\"Body 7\",\"html\":\"<p>Body 7</p>\"}';;\n  register-finish) printf '{\"added\":\"gmail\"}';;\n  *) exit 1;;\nesac\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&bin).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&bin, p).unwrap();
        }
        let box_ = Mailbox {
            bin,
            dir: dir.clone(),
            ssh_host: None,
        };
        // First pass populates caches.
        let _ = run(&box_, "accounts", &json!({})).unwrap();
        let _ = run(&box_, "entities", &json!({})).unwrap();
        let _ = run(&box_, "folders", &json!({"account": "ada@example.com"})).unwrap();
        let _ = run(&box_, "list", &json!({"account": "ada@example.com"})).unwrap();
        let _ = run(
            &box_,
            "read",
            &json!({"id": "7", "account": "ada@example.com"}),
        )
        .unwrap();
        // Second pass hits capabilities, entities, folders, and body caches; only `list` runs live.
        let _ = run(&box_, "accounts", &json!({})).unwrap();
        let _ = run(&box_, "entities", &json!({})).unwrap();
        let _ = run(&box_, "folders", &json!({"account": "ada@example.com"})).unwrap();
        let _ = run(&box_, "list", &json!({"account": "ada@example.com"})).unwrap();
        let _ = run(
            &box_,
            "read",
            &json!({"id": "7", "account": "ada@example.com"}),
        )
        .unwrap();

        let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
        let count = |name: &str| calls.lines().filter(|l| *l == name).count();
        assert_eq!(count("capabilities"), 1, "capabilities cached: {calls}");
        assert_eq!(count("entities"), 1, "entities cached: {calls}");
        assert_eq!(count("folders"), 1, "folders cached: {calls}");
        assert_eq!(count("read-json"), 1, "read body cached: {calls}");
        assert_eq!(count("list"), 2, "list always fetches fresh: {calls}");

        // Registering invalidates capabilities/entities/folders caches.
        let _ = run(
            &box_,
            "register/finish",
            &json!({"registration_id": "reg-1"}),
        )
        .unwrap();
        let _ = run(&box_, "accounts", &json!({})).unwrap();
        let calls_after = std::fs::read_to_string(dir.join("calls")).unwrap();
        assert_eq!(
            calls_after.lines().filter(|l| *l == "capabilities").count(),
            2,
            "register/finish must invalidate capabilities cache: {calls_after}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
