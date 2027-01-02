//! LuciMail for the apps and the MCP: `/v1/mail/*`, forwarded to Lucina's
//! `/api/secretary/mail/*`.
//!
//! Owner devices only, like `/v1/ops`. The addresses are the ones on the
//! LuciMail desk. Adding one grants the tools ticked there. Removing one
//! takes them away. `POST /v1/mail/send` really sends; the caller is who asked.
//!
//! - `POST /v1/mail/accounts` the addresses and their tools
//! - `POST /v1/mail/list`  `{count?, account?, folder?, since_uid?}` the newest messages of one folder, each with the `id` to read it by
//! - `POST /v1/mail/read`  `{id | uid, account?, folder?}` one message, with its html and files
//! - `POST /v1/mail/folders` `{account?}` the folders of one address
//! - `POST /v1/mail/entities` the entities on the desk and what each address may do
//! - `POST /v1/mail/send`  `{to, subject, text, account?}` send from that address
//! - `POST /v1/mail/protocols` what LuciMail can register: protocols, presets, fields
//! - `POST /v1/mail/register/start` `{protocol, email}` the link and code of a sign-in to approve
//! - `POST /v1/mail/register/finish` `{registration_id}` the approval the owner gave
//! - `POST /v1/mail/register/account` `{protocol, email, secret, host/port?}` an address that opens with a password
//!
//! `POST /v1/mail/owner` `{subject, text}` is the one mail route for a service token: a letter from
//! Lucina's own mailbox to the owner's login address. Neither address is the caller's to choose.
//!
//! The `secret` of a registration is read out of the body and put back into a
//! body of its own, so nothing else the caller sent travels with it. It is
//! never an argument, never a path and never part of a log line.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use secretary_core::Call;
use serde_json::{json, Value};

use crate::computer::caller;
use crate::error::{ApiError, JsonBody};
use crate::AppState;

/// The mailbox Lucina writes to the owner from.
const LUCINA_MAILBOX: &str = "mylucina20@gmail.com";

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

/// The folder the app is looking at. Left out, or blank, Lucina answers with
/// the inbox. The name itself is checked by [`Call::mail_list_in`], the one
/// rule the app and Lucina share.
fn folder_of(body: &Value) -> Result<Option<String>, ApiError> {
    match body.get("folder") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let folder = v
                .as_str()
                .ok_or_else(|| bad("folder must be a folder name"))?
                .trim();
            Ok(Some(folder.to_string()))
        }
    }
}

/// The highest uid the caller already has. Nothing older comes back.
fn since_uid_of(body: &Value) -> Result<Option<u64>, ApiError> {
    match body.get("since_uid") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| bad("since_uid must be a number")),
    }
}

/// The message to read: the `id` `/v1/mail/list` printed, or the `uid` of an
/// app that only knows IMAP. A Microsoft Graph id of an Outlook or university
/// mailbox is not a number, so `id` is how such a letter is reached.
fn message_id_of(body: &Value) -> Result<String, ApiError> {
    if let Some(id) = body.get("id").filter(|v| !v.is_null()) {
        let id = match id {
            Value::String(raw) => raw.trim().to_string(),
            Value::Number(n) => n.to_string(),
            _ => return Err(bad("id must be a message id")),
        };
        secretary_core::validate::mail_id("id", &id)?;
        return Ok(id);
    }
    match body.get("uid") {
        None | Some(Value::Null) => Err(bad("uid or id is required")),
        Some(uid) => uid
            .as_u64()
            .filter(|uid| *uid > 0)
            .map(|uid| uid.to_string())
            .ok_or_else(|| bad("uid must be a number of at least 1")),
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
    let folder = folder_of(&body)?;
    let since_uid = since_uid_of(&body)?;
    forward(
        &st,
        Call::mail_list_in(count as u32, account, folder.as_deref(), since_uid)?
            .with_caller(&caller(&headers)),
    )
    .await
}

async fn read(
    State(st): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult {
    let id = message_id_of(&body)?;
    let account = account_of(&body)?;
    let folder = folder_of(&body)?;
    forward(
        &st,
        Call::mail_read_id(&id, account, folder.as_deref())?.with_caller(&caller(&headers)),
    )
    .await
}

async fn folders(
    State(st): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult {
    let account = account_of(&body)?;
    forward(
        &st,
        Call::mail_folders(account)?.with_caller(&caller(&headers)),
    )
    .await
}

async fn entities(State(st): State<AppState>, headers: HeaderMap) -> ApiResult {
    forward(&st, Call::mail_entities().with_caller(&caller(&headers))).await
}

/// The subject (one line) and the text of a letter.
fn letter_of(body: &Value) -> Result<(&str, &str), ApiError> {
    let subject = field(body, "subject")?;
    let text = field(body, "text")?;
    if subject.chars().count() > 200 || subject.chars().any(|c| c == '\n' || c == '\r') {
        return Err(bad("the subject must be one line, at most 200 characters"));
    }
    if text.chars().count() > 20_000 || text.trim().is_empty() {
        return Err(bad("the message is empty or too long"));
    }
    Ok((subject, text))
}

/// A service on the owner's machines tells the owner something by email.
async fn to_owner(State(st): State<AppState>, JsonBody(body): JsonBody<Value>) -> ApiResult {
    let (subject, text) = letter_of(&body)?;
    let store = st.owner.clone();
    let owner = tokio::task::spawn_blocking(move || store.load())
        .await
        .map_err(|_| ApiError::internal("owner account unreadable"))?
        .map_err(|_| ApiError::internal("owner account unreadable"))?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "no_owner_account",
                "no owner account, so there is nobody to write to",
            )
        })?;
    let letter =
        json!({ "to": owner.email, "subject": subject, "text": text, "account": LUCINA_MAILBOX });
    // The answer names the address: a service gets only that the letter went out.
    let (status, _) = forward(&st, Call::mail_send(letter).with_caller("service")).await?;
    Ok((status, Json(json!({ "sent": status.is_success() }))))
}

/// Behind `require_service`.
pub fn service_routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/mail/owner", post(to_owner))
        .route_layer(axum::middleware::from_fn_with_state(
            state,
            crate::service::require_service,
        ))
}

async fn send(
    State(st): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult {
    let to = field(&body, "to")?;
    let (subject, text) = letter_of(&body)?;
    let account = account_of(&body)?;
    if !email_ok(to) {
        return Err(bad("that is not an email address"));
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

/// What LuciMail can register: the protocols, the provider presets and the
/// fields each one takes.
async fn protocols(State(st): State<AppState>, headers: HeaderMap) -> ApiResult {
    forward(&st, Call::mail_protocols().with_caller(&caller(&headers))).await
}

/// The sign-in of `gmail` or `outlook` starts. The answer is the link and the
/// code the owner approves in a browser; no password of his is asked for here.
async fn register_start(
    State(st): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult {
    let protocol = field(&body, "protocol")?;
    let email = field(&body, "email")?;
    if !email_ok(email) {
        return Err(bad("that is not an email address"));
    }
    forward(
        &st,
        Call::mail_register_start(protocol, email)?.with_caller(&caller(&headers)),
    )
    .await
}

/// A registration the owner has just approved in the browser is put on the desk.
async fn register_finish(
    State(st): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult {
    let id = field(&body, "registration_id")?;
    forward(
        &st,
        Call::mail_register_finish(id)?.with_caller(&caller(&headers)),
    )
    .await
}

/// An account that opens with an app password or a JMAP bearer token. Only the
/// fields of a registration are read out of the request and put into a body of
/// their own, so nothing else the caller sent travels on with the secret — and
/// the secret itself is never named back.
async fn register_account(
    State(st): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult {
    let out = registration_body(&body)?;
    forward(
        &st,
        Call::mail_register_account(out)?.with_caller(&caller(&headers)),
    )
    .await
}

/// The body that goes on to Lucina: the three fields of a registration and the
/// settings it names, nothing else of what the caller sent. The secret is read
/// and put back as it came; an error says which field is wrong and never what
/// was in it.
fn registration_body(body: &Value) -> Result<Value, ApiError> {
    let protocol = field(body, "protocol")?;
    let email = field(body, "email")?;
    if !email_ok(email) {
        return Err(bad("that is not an email address"));
    }
    let secret = match body.get("secret") {
        None | Some(Value::Null) => return Err(bad("secret is required")),
        Some(Value::String(raw)) => {
            let raw = raw.trim();
            if raw.is_empty() {
                return Err(bad("secret is required"));
            }
            raw
        }
        Some(_) => return Err(bad("secret must be the password as text")),
    };
    let mut out = json!({"protocol": protocol, "email": email, "secret": secret});
    for key in REGISTRATION_SETTINGS {
        if let Some(value) = body.get(key).filter(|v| !v.is_null()) {
            out[key] = value.clone();
        }
    }
    Ok(out)
}

/// The fields of a registration that say where a mailbox is, not who opens it.
const REGISTRATION_SETTINGS: &[&str] = &[
    "username",
    "imap_host",
    "imap_port",
    "smtp_host",
    "smtp_port",
    "pop3_host",
    "pop3_port",
    "jmap_url",
];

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
        .route("/v1/mail/folders", post(folders))
        .route("/v1/mail/entities", post(entities))
        .route("/v1/mail/send", post(send))
        .route("/v1/mail/protocols", post(protocols))
        .route("/v1/mail/register/start", post(register_start))
        .route("/v1/mail/register/finish", post(register_finish))
        .route("/v1/mail/register/account", post(register_account))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_request_keeps_its_old_shape_and_adds_the_folder() {
        // What the phone sends today: the folder and the cursor are not there.
        let body = json!({"count": 20, "account": "gvitolocs@gmail.com"});
        assert_eq!(account_of(&body).unwrap(), Some("gvitolocs@gmail.com"));
        assert_eq!(folder_of(&body).unwrap(), None);
        assert_eq!(since_uid_of(&body).unwrap(), None);
        let call = Call::mail_list_in(
            20,
            account_of(&body).unwrap(),
            folder_of(&body).unwrap().as_deref(),
            since_uid_of(&body).unwrap(),
        )
        .unwrap();
        assert_eq!(
            call.body(),
            Some(&json!({"count": 20, "account": "gvitolocs@gmail.com"}))
        );
        // A blank folder is no folder, so the inbox stays the answer.
        let body = json!({"count": 20, "folder": "  "});
        assert_eq!(folder_of(&body).unwrap().as_deref(), Some(""));
        let call = Call::mail_list_in(
            20,
            None,
            folder_of(&body).unwrap().as_deref(),
            since_uid_of(&body).unwrap(),
        )
        .unwrap();
        assert_eq!(call.body(), Some(&json!({"count": 20})));
    }

    #[test]
    fn a_folder_and_a_cursor_reach_the_forwarded_call() {
        let body = json!({"count": 20, "folder": " Junk ", "since_uid": 41});
        let call = Call::mail_list_in(
            20,
            None,
            folder_of(&body).unwrap().as_deref(),
            since_uid_of(&body).unwrap(),
        )
        .unwrap();
        assert_eq!(call.path(), "/api/secretary/mail/list");
        assert_eq!(
            call.body(),
            Some(&json!({"count": 20, "folder": "Junk", "since_uid": 41}))
        );
        assert!(Call::mail_list_in(
            20,
            None,
            folder_of(&json!({"folder": "junk; reboot"}))
                .unwrap()
                .as_deref(),
            None
        )
        .is_err());
        assert!(since_uid_of(&json!({"since_uid": "41"})).is_err());
        assert!(folder_of(&json!({"folder": 7})).is_err());
        assert_eq!(since_uid_of(&json!({"since_uid": null})).unwrap(), None);
    }

    #[test]
    fn a_read_names_the_folder_it_was_listed_in() {
        let body = json!({"uid": 7, "account": "ada@example.com", "folder": "Sent Items"});
        let call = Call::mail_read_in(
            body.get("uid").unwrap().as_u64().unwrap(),
            account_of(&body).unwrap(),
            folder_of(&body).unwrap().as_deref(),
        )
        .unwrap();
        assert_eq!(call.path(), "/api/secretary/mail/read");
        assert_eq!(
            call.body(),
            Some(&json!({"uid": 7, "account": "ada@example.com", "folder": "Sent Items"}))
        );
        // The phone's request today: uid and account only.
        let body = json!({"uid": 7, "account": "ada@example.com"});
        let call = Call::mail_read_in(
            7,
            account_of(&body).unwrap(),
            folder_of(&body).unwrap().as_deref(),
        )
        .unwrap();
        assert_eq!(
            call.body(),
            Some(&json!({"uid": 7, "account": "ada@example.com"}))
        );
    }

    #[test]
    fn a_read_by_a_graph_id_is_forwarded_as_an_id() {
        let id = "AAMkADJkZDQyLWM0MzQtNDM1Yy0hMDAwLTY3NTlmNmM0MzQy=";
        let body = json!({"id": id, "account": "au810677@uni.au.dk", "folder": "Junk"});
        assert_eq!(message_id_of(&body).unwrap(), id);
        let call = Call::mail_read_id(
            &message_id_of(&body).unwrap(),
            account_of(&body).unwrap(),
            folder_of(&body).unwrap().as_deref(),
        )
        .unwrap();
        assert_eq!(
            call.body(),
            Some(&json!({"id": id, "account": "au810677@uni.au.dk", "folder": "Junk"}))
        );
        // A numeric id is a uid again, so an older Lucina answers it, and the
        // `uid` an app sends today needs no change at all.
        assert_eq!(message_id_of(&json!({"id": " 43620 "})).unwrap(), "43620");
        assert_eq!(message_id_of(&json!({"uid": 43_620})).unwrap(), "43620");
        assert_eq!(
            Call::mail_read_id(&message_id_of(&json!({"uid": 43_620})).unwrap(), None, None)
                .unwrap()
                .body(),
            Some(&json!({"uid": 43620}))
        );
        // The id wins when a caller sends both.
        assert_eq!(
            message_id_of(&json!({"id": "AAMk1", "uid": 7})).unwrap(),
            "AAMk1"
        );
        for bad in [
            json!({}),
            json!({"uid": null, "id": null}),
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
    fn the_two_new_routes_need_no_body_at_all() {
        let empty = json!({});
        assert_eq!(account_of(&empty).unwrap(), None);
        assert_eq!(
            Call::mail_folders(None).unwrap().path(),
            "/api/secretary/mail/folders"
        );
        assert_eq!(Call::mail_entities().path(), "/api/secretary/mail/entities");
    }

    #[test]
    fn a_registration_body_carries_the_secret_and_nothing_else() {
        let body = json!({
            "protocol": " imap ",
            "email": "ada@example.com",
            "secret": "aaaa-bbbb-cccc-dddd",
            "imap_host": "imap.example.com",
            "imap_port": 993,
            "jmap_url": null,
            "account": "someone.else@example.com",
            "text": "a field of no business here",
        });
        let out = registration_body(&body).unwrap();
        assert_eq!(
            out,
            json!({
                "protocol": "imap",
                "email": "ada@example.com",
                "secret": "aaaa-bbbb-cccc-dddd",
                "imap_host": "imap.example.com",
                "imap_port": 993,
            })
        );
        let call = Call::mail_register_account(out).unwrap();
        assert_eq!(call.path(), "/api/secretary/mail/register/account");
        // The secret is a body field: not in the path, not in the debug line.
        assert!(!call.path().contains("aaaa"));
        assert!(!format!("{call:?}").contains("aaaa"));

        for (bad, message) in [
            (
                json!({"protocol": "imap", "email": "ada@example.com"}),
                "secret is required",
            ),
            (
                json!({"protocol": "imap", "email": "ada@example.com", "secret": "  "}),
                "secret is required",
            ),
            (
                json!({"protocol": "imap", "email": "ada@example.com", "secret": 7}),
                "secret must be the password as text",
            ),
            (
                json!({"protocol": "imap", "email": "ada example.com", "secret": "aaaa"}),
                "that is not an email address",
            ),
            (
                json!({"email": "ada@example.com", "secret": "aaaa"}),
                "protocol is required",
            ),
        ] {
            let e = registration_body(&bad).unwrap_err();
            assert_eq!(e.message, message, "{bad}");
            assert_eq!(e.status, StatusCode::BAD_REQUEST);
            assert!(!e.message.contains("aaaa"), "{:?}", e.message);
        }
        // A protocol that is not a word is refused on the way out, not here.
        let rogue = json!({"protocol": "imap; reboot", "email": "ada@example.com", "secret": "x"});
        assert!(Call::mail_register_account(registration_body(&rogue).unwrap()).is_err());
    }

    #[test]
    fn a_sign_in_starts_with_a_protocol_and_an_address() {
        let body = json!({"protocol": "gmail", "email": "ada@example.com"});
        let call = Call::mail_register_start(
            field(&body, "protocol").unwrap(),
            field(&body, "email").unwrap(),
        )
        .unwrap();
        assert_eq!(call.path(), "/api/secretary/mail/register/start");
        assert_eq!(
            call.body(),
            Some(&json!({"protocol": "gmail", "email": "ada@example.com"}))
        );
        assert!(field(&json!({"protocol": " "}), "protocol").is_err());
        assert!(field(&json!({}), "protocol").is_err());
        // A sign-in that waits for the owner is named by its id alone.
        let pending = json!({"registration_id": "reg-7"});
        let call = Call::mail_register_finish(field(&pending, "registration_id").unwrap()).unwrap();
        assert_eq!(call.path(), "/api/secretary/mail/register/finish");
        assert_eq!(call.body(), Some(&json!({"registration_id": "reg-7"})));
        assert!(Call::mail_register_finish("reg 7").is_err());
        assert_eq!(
            Call::mail_protocols().path(),
            "/api/secretary/mail/protocols"
        );
    }
}
