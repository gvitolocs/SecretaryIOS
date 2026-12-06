//! LuciMail for the apps and the MCP: `/v1/mail/*`, forwarded to Lucina's
//! `/api/secretary/mail/*`.
//!
//! Owner devices only, like `/v1/ops`. The addresses are the ones on the
//! LuciMail desk. Adding one grants the tools ticked there. Removing one
//! takes them away. `POST /v1/mail/send` really sends; the caller is who asked.
//!
//! - `POST /v1/mail/accounts` the addresses and their tools
//! - `POST /v1/mail/list`  `{count?, account?}` the newest inbox messages
//! - `POST /v1/mail/read`  `{uid, account?}` one message
//! - `POST /v1/mail/send`  `{to, subject, text, account?}` send from that address

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use secretary_core::Call;
use serde_json::{json, Value};

use crate::computer::caller;
use crate::error::{ApiError, JsonBody};
use crate::AppState;

type ApiResult = Result<(StatusCode, Json<serde_json::Value>), ApiError>;

async fn forward(st: &AppState, call: Call) -> ApiResult {
    let (status, data) = st.lucina()?.call_with_status::<Value>(&call).await?;
    Ok((
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        Json(data),
    ))
}

fn account_of(body: &Value) -> Result<Option<&str>, ApiError> {
    match body.get("account") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let account = v
                .as_str()
                .ok_or_else(|| bad("account must be an address"))?;
            let account = account.trim();
            if account.is_empty() {
                return Ok(None);
            }
            if !email_ok(account) && account.contains(char::is_whitespace) {
                return Err(bad("account must be an address"));
            }
            Ok(Some(account))
        }
    }
}

async fn accounts(State(st): State<AppState>, headers: HeaderMap) -> ApiResult {
    forward(&st, Call::mail_accounts().with_caller(&caller(&headers))).await
}

async fn list(
    State(st): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult {
    let count = match body.get("count") {
        None => 15,
        Some(v) => v.as_u64().ok_or_else(|| bad("count must be a number"))?,
    };
    if !(1u64..=50).contains(&count) {
        return Err(bad("count must be 1..=50"));
    }
    let account = account_of(&body)?;
    forward(
        &st,
        Call::mail_list(count as u32, account)?.with_caller(&caller(&headers)),
    )
    .await
}

async fn read(
    State(st): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult {
    let uid = body
        .get("uid")
        .and_then(Value::as_u64)
        .ok_or_else(|| bad("uid is required"))?;
    let account = account_of(&body)?;
    forward(
        &st,
        Call::mail_read(uid, account)?.with_caller(&caller(&headers)),
    )
    .await
}

async fn send(
    State(st): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult {
    let to = field(&body, "to")?;
    let subject = field(&body, "subject")?;
    let text = field(&body, "text")?;
    let account = account_of(&body)?;
    if !email_ok(to) {
        return Err(bad("that is not an email address"));
    }
    if subject.chars().count() > 200 || subject.chars().any(|c| c == '\n' || c == '\r') {
        return Err(bad("the subject must be one line, at most 200 characters"));
    }
    if text.chars().count() > 20_000 || text.trim().is_empty() {
        return Err(bad("the message is empty or too long"));
    }
    forward(
        &st,
        Call::mail_send(match account {
            Some(account) => {
                json!({ "to": to, "subject": subject, "text": text, "account": account })
            }
            None => json!({ "to": to, "subject": subject, "text": text }),
        })
        .with_caller(&caller(&headers)),
    )
    .await
}

fn field<'a>(body: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad(format!("{key} is required")))
}

fn email_ok(to: &str) -> bool {
    to.len() <= 200
        && to.is_ascii()
        && !to
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '<' | '>' | '"' | ','))
        && to.split_once('@').is_some_and(|(local, host)| {
            !local.is_empty()
                && host.contains('.')
                && !host.starts_with('.')
                && !host.ends_with('.')
        })
}

fn bad(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "bad_request", message)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/mail/accounts", post(accounts))
        .route("/v1/mail/list", post(list))
        .route("/v1/mail/read", post(read))
        .route("/v1/mail/send", post(send))
}
