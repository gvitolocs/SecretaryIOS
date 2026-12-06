//! LucinaMail on the secretary API: `/api/secretary/mail/*`.
//!
//! The program is LucinaMail, on Juno when `LUCINAMAIL_SSH` is set. The OAuth token stays in the account
//! file; these routes only pass the uid, the recipient and the text.
//!
//! - `POST /mail/accounts` → `{addresses: [{address, account, connected, tools}]}`
//! - `POST /mail/list` `{count?, account?}` → `{account, messages: [{uid, date, from, subject}]}`
//! - `POST /mail/read` `{uid, account?}` → `{account, id, text}`
//! - `POST /mail/send` `{to, subject, text, account?}` → `{sent: true, account, to}`
//!
//! `account` is an address. With one address that has the tool, it can be
//! left out. An address that was removed, or a tool that was taken off, is refused.

use axum::body::Body;
use axum::http::Method;
use axum::response::Response;
use lucina_tools::mail::Mailbox;
use serde_json::{json, Value};

use crate::api::{ok, read_json, ApiError};

const BODY_BYTES: usize = 64 * 1024;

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
    let action = parts.first().cloned().unwrap_or_default();
    let box_ = Mailbox::from_env();
    let data = tokio::task::spawn_blocking(move || run(&box_, &action, &b))
        .await
        .map_err(|_| ApiError::new(500, "mail_failed", "lucinamail stopped"))?
        .map_err(mail_error)?;
    Ok(ok(data))
}

fn account_of(body: &Value) -> Option<&str> {
    body.get("account")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// What Jev's email action does with LucinaMail. A letter written out in
/// `message` (from, to, subject, body) is sent. A bare `email.send` says what
/// `mail_send` needs and sends nothing. List and read use the one address that
/// has the tool, or say which addresses he has to name.
pub async fn from_message(action: &str, message: &str) -> String {
    if action == "email.accounts" || lucina_intent::computer_route::mail_status_question(message) {
        let message = message.to_owned();
        let joined = tokio::task::spawn_blocking(move || account_status(&message))
            .await
            .unwrap_or_else(|_| Err("lucinamail stopped".into()));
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
                .unwrap_or_else(|_| Err("lucinamail stopped".into()));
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
        .unwrap_or_else(|_| Err("lucinamail stopped".into()));
    match joined {
        Ok(text) => text,
        Err(e) => e,
    }
}

fn account_status(message: &str) -> Result<String, String> {
    let caps = Mailbox::from_env().capabilities()?;
    let asked = capture_address(message);
    if caps.is_empty() {
        return Ok("No address is signed in on LucinaMail.".into());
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
            "{} is not signed in on LucinaMail.",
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
                row.uid, row.date, row.from, row.subject
            ));
        }
        return Ok(out);
    }
    let rows = box_.list(&name, 1)?;
    let Some(row) = rows.first() else {
        return Ok(format!("{name}: the inbox is empty"));
    };
    let text = box_.read(&name, row.uid)?;
    Ok(format!("{name}\nuid {}\n{text}", row.uid))
}

fn run(box_: &Mailbox, action: &str, body: &Value) -> Result<Value, String> {
    let requested = account_of(body);
    match action {
        "accounts" => {
            let caps = box_.capabilities()?;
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
            let name = box_.resolve(requested, "mail_list")?;
            let rows = box_.list(&name, count as u32)?;
            Ok(json!({
                "account": name,
                "messages": rows.into_iter().map(|r| json!({
                    "uid": r.uid,
                    "date": r.date,
                    "from": r.from,
                    "subject": r.subject,
                })).collect::<Vec<_>>(),
            }))
        }
        "read" => {
            let uid = body
                .get("uid")
                .and_then(Value::as_u64)
                .ok_or("uid is required")?;
            let name = box_.resolve(requested, "mail_read")?;
            let text = box_.read(&name, uid)?;
            Ok(json!({ "account": name, "uid": uid, "text": text }))
        }
        "send" => {
            let to = text_field(body, "to")?;
            let subject = text_field(body, "subject")?;
            let text = text_field(body, "text")?;
            let name = box_.resolve(requested, "mail_send")?;
            box_.send(&name, to, subject, text)?;
            Ok(json!({ "sent": true, "account": name, "to": to }))
        }
        _ => Err("unknown mail route".into()),
    }
}

fn mail_error(message: String) -> ApiError {
    if message == "unknown mail route" {
        ApiError::not_found()
    } else if message.starts_with("lucinamail") {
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
