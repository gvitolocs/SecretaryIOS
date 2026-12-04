//! LucinaMail on the secretary API: `/api/secretary/mail/*`.
//!
//! The program runs on this machine. The OAuth token stays in the account
//! file; these routes only pass the uid, the recipient and the text.
//!
//! - `POST /mail/list` `{count?}` → `{account, messages: [{uid, date, from, subject}]}`
//! - `POST /mail/read` `{uid}` → `{uid, text}`
//! - `POST /mail/send` `{to, subject, text}` → `{sent: true, to}`

use axum::body::Body;
use axum::http::Method;
use axum::response::Response;
use lucina_tools::mail::Mailbox;
use serde_json::{Value, json};

use crate::api::{ApiError, ok, read_json};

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

fn run(box_: &Mailbox, action: &str, body: &Value) -> Result<Value, String> {
    match action {
        "list" => {
            let count = body.get("count").and_then(Value::as_u64).unwrap_or(15);
            if !(1u64..=50).contains(&count) {
                return Err("count must be 1..=50".into());
            }
            let rows = box_.list(count as u32)?;
            Ok(json!({
                "account": box_.account,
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
            let text = box_.read(uid)?;
            Ok(json!({ "uid": uid, "text": text }))
        }
        "send" => {
            let to = text_field(body, "to")?;
            let subject = text_field(body, "subject")?;
            let text = text_field(body, "text")?;
            box_.send(to, subject, text)?;
            Ok(json!({ "sent": true, "to": to }))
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
