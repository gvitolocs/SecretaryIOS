//! LucinaMail on the secretary API: `/api/secretary/mail/*`.
//!
//! The program runs on this machine. The OAuth token stays in the account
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
