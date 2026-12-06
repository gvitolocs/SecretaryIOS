//! LuciMail on the secretary API: `/api/secretary/mail/*`.
//!
//! The program is LuciMail, on Juno when `LUCIMAIL_SSH` is set. The OAuth token stays in the account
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
    let mut requested = account_of(body);
    if requested.is_none() {
        if let Ok(caps) = box_.capabilities() {
            let tool = match action {
                "list" => "mail_list",
                "read" => "mail_read",
                "send" => "mail_send",
                _ => "",
            };
            if !tool.is_empty() {
                requested = sender_mentioned(body, &caps, tool);
            }
        }
    }
    let requested = requested.as_deref();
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
}
