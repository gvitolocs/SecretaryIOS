//! Typed client for Lucina's `/api/secretary/*` contract.
//!
//! A request is described by a [`Call`], built only through validating
//! constructors, so every path, query and body that reaches Lucina has been
//! checked. [`LucinaClient::call`] sends it with the server-held Bearer
//! token, unwraps the `{ok, data}` envelope and classifies failures into
//! [`Error`] (Lucina status/code, unreachable, timeout, decode).

use std::fmt;
use std::time::Duration;

use reqwest::{Method, Url};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;

use crate::chat_stream::ChatStream;
use crate::error::{Error, Result};
use crate::models::{
    Agenda, AgendaQuery, CancelledReminder, ChatReply, ChatRequest, CommandResult, CreateList,
    CreateReminder, CreatedReminder, DeviceEvents, DeviceRef, DeviceState, Envelope, Health,
    ItemObject, Job, ListState, OpsBatch, OpsResult, ReminderList, ReminderQuery, ReminderScope,
    ShoppingItem, ShoppingList, ShoppingListData, ShoppingListsData, ShoppingOp,
    TimelineConversations, TimelinePage, TimelineQuery, UpdateList,
};
use crate::validate;

/// Per-class request deadlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// `POST /chat` (the LLM turn): 120 s by default.
    pub chat: Duration,
    /// Everything else: 15 s by default.
    pub default: Duration,
    /// TCP/TLS connect: 5 s by default.
    pub connect: Duration,
    /// TCP/TLS connect of the timeline event stream: 10 s by default.
    pub stream_connect: Duration,
    /// The event stream ends when Lucina sends nothing (not even its 20 s
    /// `: ping`) for this long: 60 s by default. Also bounds the wait for
    /// the response headers. There is no total deadline on the stream.
    pub stream_idle: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            chat: Duration::from_secs(120),
            default: Duration::from_secs(15),
            connect: Duration::from_secs(5),
            stream_connect: Duration::from_secs(10),
            stream_idle: Duration::from_secs(60),
        }
    }
}

/// Which deadline a [`Call`] runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutClass {
    Chat,
    Default,
}

/// One validated request against the contract. `Debug` names the body's
/// size only: a body may carry a secret value ([`Call::secrets_grant`]).
#[derive(Clone, PartialEq)]
pub struct Call {
    method: Method,
    segments: Vec<String>,
    query: Vec<(&'static str, String)>,
    body: Option<Value>,
    class: TimeoutClass,
    /// Unwrap this key of `data` (`{items}` -> array, `{item}` -> item).
    extract: Option<&'static str>,
    /// `x-lucina-caller`: who asks (`app`, `mcp:claude`), for Lucina's computer log.
    caller: Option<String>,
    /// The route may answer bare JSON instead of the `{ok, data}` envelope
    /// (the AU Find routes); an envelope is still unwrapped.
    bare: bool,
}

impl fmt::Debug for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Call")
            .field("method", &self.method)
            .field("segments", &self.segments)
            .field("query", &self.query)
            .field(
                "body",
                &self
                    .body
                    .as_ref()
                    .map(|b| format!("<{} bytes>", b.to_string().len())),
            )
            .field("class", &self.class)
            .field("extract", &self.extract)
            .field("caller", &self.caller)
            .field("bare", &self.bare)
            .finish()
    }
}

/// One monitor alarm's line for Lucina's `POST /monitor/line`, sent by secretary-server's
/// `POST /v1/monitor/alarm` (`crates/secretary-server`, monitor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorLine {
    /// The alarm's id, minted per call by secretary-server: Lucina stores this line once, so a
    /// retry of it never doubles.
    pub id: String,
    /// The monitored thing (`nas-disk`).
    pub key: String,
    /// `fault`, `over`, `reminder` or `test`.
    pub kind: String,
    /// Who posted the alarm.
    pub source: String,
    /// The alarm's title.
    pub title: String,
    /// The line as the owner is shown it: the alarm's marker (`!!!!! `, `TEST: `) included.
    pub text: String,
}

/// Characters of an alarm's title and of its line's text, the limits `POST /v1/monitor/alarm` sets:
/// the alarm's own `text` (1000 characters) plus the six of the marker in front of it (`!!!!! `,
/// `TEST: `), which secretary-server composes before sending.
const MAX_ALARM_TITLE_CHARS: usize = 120;
const MAX_ALARM_TEXT_CHARS: usize = 1006;

/// What Lucina answered a [`Call::monitor_line`]: `stored` is false when its timeline took nothing,
/// so the line is sent again under the same id.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MonitorLineStored {
    pub id: String,
    pub stored: bool,
}

impl Call {
    /// `POST /secrets/grant {grant, value?, held?}`: relay an owner grant
    /// to the broker ("Add secret"). The grant is already signed and checked
    /// by secretary-server; `value` only for `put_secret`.
    pub fn secrets_grant(
        grant: String,
        value: Option<String>,
        held: Option<String>,
        request: Option<String>,
    ) -> Result<Self> {
        if !grant.starts_with("g1.") || grant.len() > 4096 {
            return Err(Error::Invalid {
                field: "grant",
                message: "malformed".into(),
            });
        }
        let mut body = serde_json::json!({ "grant": grant });
        if let Some(v) = value {
            body["value"] = Value::String(v);
        }
        if let Some(h) = held {
            body["held"] = Value::String(h);
        }
        // The queue entry this save answers (names only; see lucina-server `secret_requests`).
        if let Some(r) = request {
            body["request"] = Value::String(r);
        }
        Ok(Self::new(Method::POST, &["secrets", "grant"]).with_body(body))
    }

    /// `POST /secrets/request {name, project, environment, path?, reason, from?, new_project?}`:
    /// an agent asks the owner for a secret by name (Lucina checks the fields and refuses a
    /// value). A JSON object up to 8 KiB.
    pub fn secret_request(body: Value) -> Result<Self> {
        if !body.is_object() || body.to_string().len() > 8 * 1024 {
            return Err(Error::Invalid {
                field: "body",
                message: "must be a JSON object up to 8 KB".into(),
            });
        }
        Ok(Self::new(Method::POST, &["secrets", "request"]).with_body(body))
    }

    /// `POST /secrets/run {name, project, environment, plan, run, path?, env?}`:
    /// find a stored secret and start a program. The body is names and the
    /// program, never a value. A JSON object up to 8 KiB.
    pub fn secret_run(body: Value) -> Result<Self> {
        if !body.is_object() || body.to_string().len() > 8 * 1024 {
            return Err(Error::Invalid {
                field: "body",
                message: "must be a JSON object up to 8 KB".into(),
            });
        }
        Ok(Self::new(Method::POST, &["secrets", "run"]).with_body(body))
    }

    /// `GET /secrets/requests`: the owner's queue of secret requests, names only.
    pub fn secret_requests() -> Self {
        Self::new(Method::GET, &["secrets", "requests"])
    }

    /// `POST /secrets/tile {request, fields: [{name, grant, value|held}]}`: an open multi-value card,
    /// one owner-signed grant per field. The values are in memory only; up to 128 KiB.
    pub fn secrets_tile(body: Value) -> Result<Self> {
        if !body.is_object() || body.to_string().len() > 128 * 1024 {
            return Err(Error::Invalid {
                field: "body",
                message: "must be a JSON object up to 128 KB".into(),
            });
        }
        let mut c = Self::new(Method::POST, &["secrets", "tile"]).with_body(body);
        c.class = TimeoutClass::Chat;
        Ok(c)
    }

    /// `POST /secrets/requests/<id>/activate`: bring a queued card to the front for this client.
    pub fn secret_request_activate(id: &str, who: &str) -> Result<Self> {
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(Error::Invalid {
                field: "id",
                message: "malformed".into(),
            });
        }
        let mut body = serde_json::json!({});
        if !who.is_empty() && who.len() <= 120 {
            body["who"] = Value::String(who.to_owned());
        }
        Ok(Self::new(Method::POST, &["secrets", "requests", id, "activate"]).with_body(body))
    }

    /// `GET /bitvavo/balance`: the owner's Bitvavo balance, read through
    /// LucinaTrading. It takes nothing and returns `lucina-trading`'s own JSON
    /// with the two keys removed: the balance is the answer, never a command.
    pub fn bitvavo_balance() -> Self {
        Self::new(Method::GET, &["bitvavo", "balance"])
    }

    /// `POST /secrets/requests/<id>/dismiss`: "Not now" on a request's card.
    pub fn secret_request_dismiss(id: &str) -> Result<Self> {
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(Error::Invalid {
                field: "id",
                message: "malformed".into(),
            });
        }
        Ok(
            Self::new(Method::POST, &["secrets", "requests", id, "dismiss"])
                .with_body(serde_json::json!({})),
        )
    }

    fn new(method: Method, segments: &[&str]) -> Self {
        Self {
            method,
            segments: segments.iter().map(|s| (*s).to_owned()).collect(),
            query: Vec::new(),
            body: None,
            class: TimeoutClass::Default,
            extract: None,
            caller: None,
            bare: false,
        }
    }

    /// Names the caller for Lucina (`[a-z0-9:-]{1,40}`; anything else is dropped).
    pub fn with_caller(mut self, caller: &str) -> Self {
        let ok = (1..=40).contains(&caller.len())
            && caller
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b':' || b == b'-');
        self.caller = ok.then(|| caller.to_owned());
        self
    }

    fn extracting(mut self, key: &'static str) -> Self {
        self.extract = Some(key);
        self
    }

    fn with_body(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }

    /// Adds `?lang=it|en|da` (the language of shopping item names); `None` keeps
    /// Lucina's default (the owner's language).
    pub fn with_lang(mut self, lang: Option<&str>) -> Result<Self> {
        if let Some(lang) = lang {
            validate::lang("lang", lang)?;
            self.query.push(("lang", lang.to_owned()));
        }
        Ok(self)
    }

    /// `GET /health`.
    pub fn health() -> Self {
        Self::new(Method::GET, &["health"])
    }

    /// `GET /hermes`: the Hermes desk settings.
    pub fn hermes() -> Self {
        Self::new(Method::GET, &["hermes"])
    }

    /// `PUT /hermes`.
    pub fn hermes_update(body: Value) -> Result<Self> {
        Ok(Self::new(Method::PUT, &["hermes"]).with_body(body))
    }

    /// `GET /game/state`: Lucina's Pokémon run (map, party, badges, objective, notes).
    pub fn game_state() -> Self {
        Self::new(Method::GET, &["game", "state"])
    }

    /// `GET /game/screenshot`: the current screen as PNG (send with [`LucinaClient::bytes`]).
    pub fn game_screenshot() -> Self {
        Self::new(Method::GET, &["game", "screenshot"])
    }

    /// `GET /computer`: Lucina's computer: task engine, sandboxes, who drives each.
    pub fn computer_status() -> Self {
        Self::new(Method::GET, &["computer"])
    }

    /// `POST /computer/task` as a job (`{task}` → 202 `{jobId}`): a task runs up to 200 s.
    pub fn computer_task(task: &str) -> Result<Self> {
        let task = task.trim();
        if task.is_empty() || task.chars().count() > 16_000 {
            return Err(Error::Invalid {
                field: "task",
                message: "must be 1..16000 chars".into(),
            });
        }
        Ok(Self::new(Method::POST, &["computer", "task"])
            .with_body(serde_json::json!({"task": task, "async": true})))
    }

    /// `GET /computer/task/{id}`.
    pub fn computer_job(id: &str) -> Result<Self> {
        validate::id("jobId", id)?;
        Ok(Self::new(Method::GET, &["computer", "task", id]))
    }

    /// `POST /computer/task/{id}/cancel`.
    pub fn computer_job_cancel(id: &str) -> Result<Self> {
        validate::id("jobId", id)?;
        Ok(Self::new(Method::POST, &["computer", "task", id, "cancel"]))
    }

    /// `POST /computer/call`: `{sandbox?, op, ...}` (a bash command may run a while).
    pub fn computer_call(body: Value) -> Self {
        let mut c = Self::new(Method::POST, &["computer", "call"]).with_body(body);
        c.class = TimeoutClass::Chat;
        c
    }

    /// `POST /computer/browser`: `{action, ...}` — Lucinet on Lucina's PC
    /// (`tetris`), driven directly over its own socket. One step per call, so it
    /// runs under the chat's own deadline like [`Call::computer_call`].
    pub fn computer_browser(body: Value) -> Self {
        let mut c = Self::new(Method::POST, &["computer", "browser"]).with_body(body);
        c.class = TimeoutClass::Chat;
        c
    }

    /// `GET /computer/screenshot?sandbox=`: PNG (use [`LucinaClient::bytes`]).
    pub fn computer_screenshot(sandbox: &str) -> Result<Self> {
        let mut c = Self::new(Method::GET, &["computer", "screenshot"]);
        c.query
            .push(("sandbox", computer_sandbox(sandbox)?.to_owned()));
        Ok(c)
    }

    /// `GET /computer/control?sandbox=`: who drives, and the recent takeover/input log.
    pub fn computer_control_state(sandbox: &str) -> Result<Self> {
        let mut c = Self::new(Method::GET, &["computer", "control"]);
        c.query
            .push(("sandbox", computer_sandbox(sandbox)?.to_owned()));
        Ok(c)
    }

    /// `POST /computer/control`: `{sandbox, action: take|release|heartbeat, device}`.
    pub fn computer_control(body: Value) -> Self {
        Self::new(Method::POST, &["computer", "control"]).with_body(body)
    }

    /// `POST /computer/input`: the owner's input batch (each event is a driver call).
    pub fn computer_input(body: Value) -> Self {
        let mut c = Self::new(Method::POST, &["computer", "input"]).with_body(body);
        c.class = TimeoutClass::Chat;
        c
    }

    /// `GET /computer/lan`: the home-network door to the live view, `{url, publicIp}`
    /// (`url` null when it is not set up).
    pub fn computer_lan() -> Self {
        Self::new(Method::GET, &["computer", "lan"])
    }

    /// `POST /computer/view`: a live-view ticket and its view id.
    pub fn computer_view(body: Value) -> Self {
        Self::new(Method::POST, &["computer", "view"]).with_body(body)
    }

    /// `POST /computer/desk`: a single-use LucinaDesk ticket (`lucinadesk.v1`).
    pub fn computer_desk(body: Value) -> Self {
        Self::new(Method::POST, &["computer", "desk"]).with_body(body)
    }

    /// `POST /computer/view/<id>/ticket`: the same view again — a renewal, or
    /// the watch↔control switch of a takeover — without a new view id.
    pub fn computer_view_ticket(view_id: &str, body: Value) -> Self {
        Self::new(Method::POST, &["computer", "view", view_id, "ticket"]).with_body(body)
    }

    /// `POST /ops/records`: one record for Lucina's ops record (`NewRecord`;
    /// Lucina validates it and denies unknown fields). 201 new, 200 duplicate:
    /// send it with [`LucinaClient::call_with_status`].
    pub fn ops_record(body: Value) -> Self {
        Self::new(Method::POST, &["ops", "records"]).with_body(body)
    }

    /// `POST /mail/accounts`: the addresses and the tools each one allows.
    pub fn mail_accounts() -> Self {
        Self::new(Method::POST, &["mail", "accounts"]).with_body(serde_json::json!({}))
    }

    /// `POST /mail/list`: the newest messages in one mailbox.
    ///
    /// `account` is the address. Leave it out when only one address can list.
    pub fn mail_list(count: u32, account: Option<&str>) -> Result<Self> {
        Self::mail_list_in(count, account, None, None)
    }

    /// `POST /mail/list` with a folder and an incremental read.
    ///
    /// `folder` is the mailbox folder (`inbox`, `sent`, `drafts`, `junk`,
    /// `promotions`, `trash`); left out it is the inbox. `since_uid` is the
    /// highest uid the caller already has: only newer messages come back. A
    /// Microsoft Graph mailbox (Outlook, a university address) has no uids, so
    /// its rows are never filtered away by a cursor.
    pub fn mail_list_in(
        count: u32,
        account: Option<&str>,
        folder: Option<&str>,
        since_uid: Option<u64>,
    ) -> Result<Self> {
        if !(1..=50).contains(&count) {
            return Err(Error::Invalid {
                field: "count",
                message: "must be 1..=50".into(),
            });
        }
        let mut body = serde_json::json!({"count": count});
        if let Some(account) = account.map(str::trim).filter(|s| !s.is_empty()) {
            body["account"] = serde_json::json!(account);
        }
        if let Some(folder) = folder.map(str::trim).filter(|s| !s.is_empty()) {
            validate::folder("folder", folder)?;
            body["folder"] = serde_json::json!(folder);
        }
        if let Some(since_uid) = since_uid {
            body["since_uid"] = serde_json::json!(since_uid);
        }
        Ok(Self::new(Method::POST, &["mail", "list"]).with_body(body))
    }

    /// `POST /mail/read`: one message by IMAP uid.
    pub fn mail_read(uid: u64, account: Option<&str>) -> Result<Self> {
        Self::mail_read_in(uid, account, None)
    }

    /// `POST /mail/read` in one folder. The answer carries `html` and
    /// `attachments` when Lucina's LuciMail can give them.
    pub fn mail_read_in(uid: u64, account: Option<&str>, folder: Option<&str>) -> Result<Self> {
        if uid == 0 {
            return Err(Error::Invalid {
                field: "uid",
                message: "must be at least 1".into(),
            });
        }
        Self::mail_read_id(&uid.to_string(), account, folder)
    }

    /// `POST /mail/read` by the id `mail_list` printed. An IMAP mailbox prints
    /// a number and is asked with `uid`, so an older Lucina still answers it;
    /// an Outlook or university mailbox prints an opaque Microsoft Graph id
    /// (`AAMkADJk…`), which only `id` can carry.
    pub fn mail_read_id(id: &str, account: Option<&str>, folder: Option<&str>) -> Result<Self> {
        let id = id.trim();
        validate::mail_id("id", id)?;
        let mut body = match id.parse::<u64>() {
            Ok(uid) if uid > 0 => serde_json::json!({"uid": uid}),
            Ok(_) => {
                return Err(Error::Invalid {
                    field: "id",
                    message: "must be at least 1".into(),
                })
            }
            Err(_) => serde_json::json!({"id": id}),
        };
        if let Some(account) = account.map(str::trim).filter(|s| !s.is_empty()) {
            body["account"] = serde_json::json!(account);
        }
        if let Some(folder) = folder.map(str::trim).filter(|s| !s.is_empty()) {
            validate::folder("folder", folder)?;
            body["folder"] = serde_json::json!(folder);
        }
        Ok(Self::new(Method::POST, &["mail", "read"]).with_body(body))
    }

    /// `POST /mail/folders`: the folders of one mailbox. Leave `account` out
    /// when only one address can list.
    pub fn mail_folders(account: Option<&str>) -> Result<Self> {
        let mut body = serde_json::json!({});
        if let Some(account) = account.map(str::trim).filter(|s| !s.is_empty()) {
            body["account"] = serde_json::json!(account);
        }
        Ok(Self::new(Method::POST, &["mail", "folders"]).with_body(body))
    }

    /// `POST /mail/entities`: the entities on the LuciMail desk and what each
    /// address of theirs may do.
    pub fn mail_entities() -> Self {
        Self::new(Method::POST, &["mail", "entities"]).with_body(serde_json::json!({}))
    }

    /// `POST /mail/send`: send from one mailbox. The server checks the address
    /// is one that may send.
    pub fn mail_send(body: Value) -> Self {
        Self::new(Method::POST, &["mail", "send"]).with_body(body)
    }

    /// `POST /mail/protocols`: what LuciMail can register — the protocols, the
    /// provider presets and the fields each one takes.
    pub fn mail_protocols() -> Self {
        Self::new(Method::POST, &["mail", "protocols"]).with_body(serde_json::json!({}))
    }

    /// `POST /mail/register/start`: the sign-in of `gmail` or `outlook` starts.
    /// The answer is the link and the code the owner approves in a browser,
    /// with the `registration_id` that finishes it. No password of his is
    /// asked for here, and none is ever sent.
    pub fn mail_register_start(protocol: &str, email: &str) -> Result<Self> {
        let protocol = protocol.trim();
        let email = email.trim();
        validate::mail_protocol("protocol", protocol)?;
        validate::email("email", email)?;
        Ok(Self::new(Method::POST, &["mail", "register", "start"])
            .with_body(serde_json::json!({"protocol": protocol, "email": email})))
    }

    /// `POST /mail/register/finish`: the registration the owner has just
    /// approved in the browser is put on the desk.
    pub fn mail_register_finish(registration_id: &str) -> Result<Self> {
        let registration_id = registration_id.trim();
        validate::registration_id("registration_id", registration_id)?;
        Ok(Self::new(Method::POST, &["mail", "register", "finish"])
            .with_body(serde_json::json!({"registration_id": registration_id})))
    }

    /// `POST /mail/register/account`: an account that signs in with a secret —
    /// an app password (imap, pop3 or a provider preset) or a JMAP bearer
    /// token. `{protocol, email, secret, username?, imap_host?, imap_port?,
    /// smtp_host?, smtp_port?, pop3_host?, pop3_port?, jmap_url?}`
    ///
    /// The secret is in the body and nowhere else: the log records only its
    /// length, `Debug` of a `Call` only the size of the body, and Lucina hands
    /// the value to the program on stdin. The host and port of an override are
    /// Lucina's to check, being a matter for the mailbox, not for this client.
    pub fn mail_register_account(body: Value) -> Result<Self> {
        let field = |key: &str| body.get(key).and_then(Value::as_str).unwrap_or("");
        validate::mail_protocol("protocol", field("protocol"))?;
        validate::email("email", field("email"))?;
        validate::secret("secret", field("secret"))?;
        Ok(Self::new(Method::POST, &["mail", "register", "account"]).with_body(body))
    }

    /// `GET /flaws?q=&state=&platform=&status=&limit=`: Lucina's flaw tracker, worst first.
    pub fn flaws_list(
        q: Option<&str>,
        state: Option<&str>,
        platform: Option<&str>,
        status: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Self> {
        let mut c = Self::new(Method::GET, &["flaws"]);
        for (field, v, max) in [
            ("q", q, 500),
            ("state", state, 32),
            ("platform", platform, 32),
            ("status", status, 32),
        ] {
            if let Some(v) = present(v) {
                if v.chars().count() > max || v.chars().any(char::is_control) {
                    return Err(Error::Invalid {
                        field,
                        message: format!("must be at most {max} characters"),
                    });
                }
                c.query.push((field, v.to_owned()));
            }
        }
        if let Some(n) = limit {
            if !(1..=200).contains(&n) {
                return Err(Error::Invalid {
                    field: "limit",
                    message: "must be 1..=200".into(),
                });
            }
            c.query.push(("limit", n.to_string()));
        }
        Ok(c)
    }

    /// `POST /flaws`: a report (Lucina validates the fields and denies unknown ones).
    pub fn flaw_report(body: Value) -> Self {
        Self::new(Method::POST, &["flaws"]).with_body(body)
    }

    /// `GET /flaws/matrix`: every live flaw against every client.
    pub fn flaws_matrix() -> Self {
        Self::new(Method::GET, &["flaws", "matrix"])
    }

    fn flaw_id(id: &str) -> Result<()> {
        let ok = id.strip_prefix("fl-").is_some_and(|h| {
            h.len() == 8
                && h.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        if ok {
            Ok(())
        } else {
            Err(Error::Invalid {
                field: "id",
                message: "must be fl- and 8 lowercase hex digits".into(),
            })
        }
    }

    /// `GET /flaws/{id}`: one flaw, its targets and history.
    pub fn flaw_get(id: &str) -> Result<Self> {
        Self::flaw_id(id)?;
        Ok(Self::new(Method::GET, &["flaws", id]))
    }

    /// `PATCH /flaws/{id}`.
    pub fn flaw_patch(id: &str, body: Value) -> Result<Self> {
        Self::flaw_id(id)?;
        Ok(Self::new(Method::PATCH, &["flaws", id]).with_body(body))
    }

    /// `PUT /flaws/{id}/targets/{platform}`: closing without evidence is refused by Lucina.
    pub fn flaw_target(id: &str, platform: &str, body: Value) -> Result<Self> {
        Self::flaw_id(id)?;
        if platform.is_empty()
            || platform.len() > 32
            || !platform.bytes().all(|b| b.is_ascii_lowercase())
        {
            return Err(Error::Invalid {
                field: "platform",
                message: "must be a platform name".into(),
            });
        }
        Ok(Self::new(Method::PUT, &["flaws", id, "targets", platform]).with_body(body))
    }

    /// `POST /flaws/{id}/dispatch`: `{platform}`, start that task now.
    pub fn flaw_dispatch(id: &str, body: Value) -> Result<Self> {
        Self::flaw_id(id)?;
        Ok(Self::new(Method::POST, &["flaws", id, "dispatch"]).with_body(body))
    }

    /// `GET /ops/ingest`: the Obsidian ingest's status (queue depth, last
    /// run, next try, followed repos).
    pub fn ops_ingest_status() -> Self {
        Self::new(Method::GET, &["ops", "ingest"])
    }

    /// `POST /ops/ingest {cold}`: ingest now (in the background; `cold`: it
    /// may load the local model when the GPU is free).
    pub fn ops_ingest_run(cold: bool) -> Self {
        Self::new(Method::POST, &["ops", "ingest"]).with_body(serde_json::json!({ "cold": cold }))
    }

    /// `GET /ops/records/{id}`: one record (id = 16 lowercase hex).
    pub fn ops_record_get(id: &str) -> Result<Self> {
        if id.len() != 16
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::Invalid {
                field: "id",
                message: "must be 16 lowercase hex digits".into(),
            });
        }
        Ok(Self::new(Method::GET, &["ops", "records", id]))
    }

    /// `GET /ops/search?q=&project=&kind=&since=&until=&limit=`: Lucina's record
    /// by words, project, kind and dates. Blank parameters are left out.
    pub fn ops_search(
        q: Option<&str>,
        project: Option<&str>,
        kind: Option<&str>,
        since: Option<&str>,
        until: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Self> {
        let mut c = Self::new(Method::GET, &["ops", "search"]);
        if let Some(q) = present(q) {
            if q.chars().count() > validate::MAX_OPS_QUERY_CHARS {
                return Err(Error::Invalid {
                    field: "q",
                    message: format!(
                        "must be at most {} characters",
                        validate::MAX_OPS_QUERY_CHARS
                    ),
                });
            }
            c.query.push(("q", q.to_owned()));
        }
        for (field, v) in [
            ("project", project),
            ("kind", kind),
            ("since", since),
            ("until", until),
        ] {
            if let Some(v) = present(v) {
                if v.len() > 64 || v.chars().any(char::is_control) {
                    return Err(Error::Invalid {
                        field,
                        message: "must be at most 64 characters".into(),
                    });
                }
                c.query.push((field, v.to_owned()));
            }
        }
        if let Some(n) = limit {
            if !(1..=validate::MAX_OPS_SEARCH_LIMIT).contains(&n) {
                return Err(Error::Invalid {
                    field: "limit",
                    message: format!("must be 1..={}", validate::MAX_OPS_SEARCH_LIMIT),
                });
            }
            c.query.push(("limit", n.to_string()));
        }
        Ok(c)
    }

    /// `POST /callers/screen`: Jev's verdict on 1-20 phone numbers (`{numbers, lang?,
    /// context?, call?}`; Lucina validates the rest and denies unknown fields).
    pub fn callers_screen(body: Value) -> Result<Self> {
        let numbers = body
            .get("numbers")
            .and_then(Value::as_array)
            .filter(|a| (1..=20).contains(&a.len()))
            .filter(|a| {
                a.iter().all(|n| {
                    n.as_str()
                        .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 40)
                })
            });
        if !body.is_object() || numbers.is_none() {
            return Err(Error::Invalid {
                field: "numbers",
                message: "must be 1-20 phone numbers of at most 40 characters".into(),
            });
        }
        if body.to_string().len() > 8 * 1024 {
            return Err(Error::Invalid {
                field: "body",
                message: "must be at most 8 KiB".into(),
            });
        }
        Ok(Self::new(Method::POST, &["callers", "screen"]).with_body(body))
    }

    /// `GET /callers/directory`: Call Directory labels for numbers that called before.
    pub fn callers_directory() -> Self {
        Self::new(Method::GET, &["callers", "directory"])
    }

    /// `GET /callers/directory?block=1&spam=&pickup=`: the labels plus the numbers above
    /// the owner's auto-reject thresholds (0..1 each; Lucina's defaults when absent).
    pub fn callers_directory_block(spam: Option<&str>, pickup: Option<&str>) -> Result<Self> {
        let mut c = Self::callers_directory();
        c.query.push(("block", "1".to_owned()));
        for (field, v) in [("spam", spam), ("pickup", pickup)] {
            if let Some(v) = present(v) {
                let ok = v.len() <= 8
                    && v.parse::<f64>()
                        .is_ok_and(|f| f.is_finite() && (0.0..=1.0).contains(&f));
                if !ok {
                    return Err(Error::Invalid {
                        field,
                        message: "must be a number 0..1".into(),
                    });
                }
                c.query.push((field, v.to_owned()));
            }
        }
        Ok(c)
    }

    /// `POST /callers/rejected`: a phone rejected a call (Lucina validates the body).
    pub fn callers_rejected(body: Value) -> Result<Self> {
        if !body.is_object() || body.to_string().len() > 4 * 1024 {
            return Err(Error::Invalid {
                field: "body",
                message: "must be a JSON object of at most 4 KiB".into(),
            });
        }
        Ok(Self::new(Method::POST, &["callers", "rejected"]).with_body(body))
    }

    /// `POST /callers/allow` `{number}`: the owner allows a number (never rejected or blocked again).
    pub fn callers_allow(body: Value) -> Result<Self> {
        let ok = body
            .get("number")
            .and_then(Value::as_str)
            .is_some_and(|n| !n.trim().is_empty() && n.chars().count() <= 40)
            && body.as_object().is_some_and(|o| o.len() == 1);
        if !ok {
            return Err(Error::Invalid {
                field: "number",
                message: "must be one phone number of at most 40 characters".into(),
            });
        }
        Ok(Self::new(Method::POST, &["callers", "allow"]).with_body(body))
    }

    /// `GET /parcels`: the parcels Lucina follows, with `digestHour`.
    pub fn parcels_list() -> Self {
        Self::new(Method::GET, &["parcels"])
    }

    /// `POST /parcels` `{number, carrier?, label?}`: follow a parcel (number 4-80 characters,
    /// carrier at most 40, label at most 80; no other keys).
    pub fn parcels_add(body: Value) -> Result<Self> {
        Self::parcel_body(&body, &["number", "carrier", "label"])?;
        let number_ok = body
            .get("number")
            .and_then(Value::as_str)
            .is_some_and(|n| (4..=80).contains(&n.trim().chars().count()));
        if !number_ok {
            return Err(Error::Invalid {
                field: "number",
                message: "must be 4 to 80 characters".into(),
            });
        }
        Self::parcel_text(&body, "carrier", 40)?;
        Self::parcel_text(&body, "label", 80)?;
        // A carrier lookup can take a minute: the long deadline.
        let mut c = Self::new(Method::POST, &["parcels"]).with_body(body);
        c.class = TimeoutClass::Chat;
        Ok(c)
    }

    /// `GET /parcels/{id}`.
    pub fn parcels_get(id: &str) -> Result<Self> {
        Self::parcel_id(id)?;
        Ok(Self::new(Method::GET, &["parcels", id]))
    }

    /// `POST /parcels/{id}/refresh`: check the carrier now (unless checked under 10 minutes ago).
    pub fn parcels_refresh(id: &str) -> Result<Self> {
        Self::parcel_id(id)?;
        let mut c = Self::new(Method::POST, &["parcels", id, "refresh"]);
        c.class = TimeoutClass::Chat;
        Ok(c)
    }

    /// `PATCH /parcels/{id}` `{label: text | null}` (at most 80 characters; no other keys).
    pub fn parcels_rename(id: &str, body: Value) -> Result<Self> {
        Self::parcel_id(id)?;
        Self::parcel_body(&body, &["label"])?;
        if body.get("label").is_none() {
            return Err(Error::Invalid {
                field: "label",
                message: "is required (text or null)".into(),
            });
        }
        Self::parcel_text(&body, "label", 80)?;
        Ok(Self::new(Method::PATCH, &["parcels", id]).with_body(body))
    }

    /// `DELETE /parcels/{id}`: stop following a parcel and forget it.
    pub fn parcels_remove(id: &str) -> Result<Self> {
        Self::parcel_id(id)?;
        Ok(Self::new(Method::DELETE, &["parcels", id]))
    }

    fn parcel_id(id: &str) -> Result<()> {
        let ok = id.strip_prefix("pc-").is_some_and(|h| {
            h.len() == 8
                && h.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        if ok {
            Ok(())
        } else {
            Err(Error::Invalid {
                field: "id",
                message: "must be pc- and 8 lowercase hex digits".into(),
            })
        }
    }

    fn parcel_body(body: &Value, allowed: &[&str]) -> Result<()> {
        match body.as_object() {
            Some(o) if o.keys().all(|k| allowed.contains(&k.as_str())) => Ok(()),
            Some(_) => Err(Error::Invalid {
                field: "body",
                message: format!("only {} are allowed", allowed.join(", ")),
            }),
            None => Err(Error::Invalid {
                field: "body",
                message: "must be a JSON object".into(),
            }),
        }
    }

    /// `key` is absent, null, or text of at most `max` characters.
    fn parcel_text(body: &Value, key: &'static str, max: usize) -> Result<()> {
        match body.get(key) {
            None | Some(Value::Null) => Ok(()),
            Some(Value::String(s)) if s.trim().chars().count() <= max => Ok(()),
            _ => Err(Error::Invalid {
                field: key,
                message: format!("must be text of at most {max} characters, or null"),
            }),
        }
    }

    /// `GET /au/health`: whether AU Find answers (`{reachable, af_server, error?}`).
    pub fn au_health() -> Self {
        Self::new(Method::GET, &["au", "health"]).bare()
    }

    /// `GET /au/people?q=&lang=`: Aarhus University people through AU Find
    /// (retries and disambiguation happen on Lucina's side).
    pub fn au_people(q: Option<&str>, lang: Option<&str>) -> Result<Self> {
        let mut c = Self::new(Method::GET, &["au", "people"]).bare();
        c.query.push(("q", au_query(q)?));
        if let Some(lang) = lang {
            if !matches!(lang, "da" | "en") {
                return Err(Error::Invalid {
                    field: "lang",
                    message: "must be da or en".into(),
                });
            }
            c.query.push(("lang", lang.to_owned()));
        }
        Ok(c)
    }

    /// `GET /au/buildings?q=`: Aarhus University buildings through AU Find.
    pub fn au_buildings(q: Option<&str>) -> Result<Self> {
        let mut c = Self::new(Method::GET, &["au", "buildings"]).bare();
        c.query.push(("q", au_query(q)?));
        Ok(c)
    }

    /// `GET /au/map.png?building=&z=` or `?lat=&lng=&z=`: an 800×600 campus map
    /// (send with [`LucinaClient::bytes`]). A building or both coordinates;
    /// `z` 14..=18 is optional.
    pub fn au_map(
        building: Option<&str>,
        lat: Option<&str>,
        lng: Option<&str>,
        z: Option<&str>,
    ) -> Result<Self> {
        let mut c = Self::new(Method::GET, &["au", "map.png"]);
        match (building, lat, lng) {
            (Some(b), None, None) => {
                if b.is_empty() || b.len() > 6 || !b.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    return Err(Error::Invalid {
                        field: "building",
                        message: "must be 1-6 letters or digits".into(),
                    });
                }
                c.query.push(("building", b.to_owned()));
            }
            (None, Some(lat), Some(lng)) => {
                c.query.push(("lat", au_coord("lat", lat, 54.0, 58.0)?));
                c.query.push(("lng", au_coord("lng", lng, 8.0, 16.0)?));
            }
            _ => {
                return Err(Error::Invalid {
                    field: "building",
                    message: "give a building, or lat and lng (not both)".into(),
                })
            }
        }
        if let Some(z) = z {
            c.query
                .push(("z", validate::bounded_int("z", z, 14, 18)?.to_string()));
        }
        Ok(c)
    }

    fn bare(mut self) -> Self {
        self.bare = true;
        self
    }

    /// `POST /game/control`: start (`true`) or pause the run.
    pub fn game_control(running: bool) -> Self {
        let reason = if running {
            "Started by the owner from the app"
        } else {
            "Paused by the owner from the app"
        };
        Self::new(Method::POST, &["game", "control"])
            .with_body(serde_json::json!({"running": running, "reason": reason}))
    }

    /// `POST /chat`.
    pub fn chat(req: &ChatRequest) -> Result<Self> {
        validate::text("message", &req.message, validate::MAX_MESSAGE_CHARS)?;
        if let Some(sid) = req.session_id.as_deref() {
            validate::session_id("sessionId", sid)?;
        }
        validate::opt_id("clientMessageId", req.client_message_id.as_deref())?;
        if let Some(c) = req.channel.as_deref() {
            validate::chat_channel("channel", c)?;
        }
        if let Some(r) = req.reply_to.as_deref() {
            validate::timeline_ref("replyTo", r)?;
        }
        if let Some(s) = req.source.as_deref() {
            validate::session_id("source", s)?;
        }
        if let Some(c) = req.conversation.as_deref() {
            validate::session_id("conversation", c)?;
        }
        if let Some(m) = req.voice_meta.as_ref() {
            if !m.is_object() || m.to_string().len() > MAX_VOICE_META_BYTES {
                return Err(Error::Invalid {
                    field: "voiceMeta",
                    message: format!("must be a JSON object up to {MAX_VOICE_META_BYTES} bytes"),
                });
            }
        }
        let body = serde_json::to_value(req).map_err(|e| Error::Decode(e.to_string()))?;
        let mut call = Self::new(Method::POST, &["chat"]).with_body(body);
        call.class = TimeoutClass::Chat;
        Ok(call)
    }

    /// `GET /voice-learn`: the Voice Learn vocabulary (docs/lucinavoice-protocol.md section 8).
    pub fn voice_learn_list() -> Self {
        Self::new(Method::GET, &["voice-learn"])
    }

    /// `POST /voice-learn {word, soundsLike?, meaning?, lang?}`: add an entry.
    /// Lucina validates the fields (at most 500 entries, 100 characters each);
    /// the body here must be an object of at most [`MAX_VOICE_LEARN_BYTES`].
    pub fn voice_learn_create(body: Value) -> Result<Self> {
        voice_learn_body(&body)?;
        Ok(Self::new(Method::POST, &["voice-learn"]).with_body(body))
    }

    /// `PATCH /voice-learn/{id}`: change fields of an entry.
    pub fn voice_learn_update(id: &str, body: Value) -> Result<Self> {
        validate::id("id", id)?;
        voice_learn_body(&body)?;
        Ok(Self::new(Method::PATCH, &["voice-learn", id]).with_body(body))
    }

    /// `DELETE /voice-learn/{id}`.
    pub fn voice_learn_delete(id: &str) -> Result<Self> {
        validate::id("id", id)?;
        Ok(Self::new(Method::DELETE, &["voice-learn", id]))
    }

    /// `POST /voice-learn/suggest {transcript, corrected}`: candidate entries
    /// from a transcript edit (the "add to Voice Learn" offer).
    pub fn voice_learn_suggest(transcript: &str, corrected: &str) -> Result<Self> {
        validate::text("transcript", transcript, validate::MAX_MESSAGE_CHARS)?;
        validate::text("corrected", corrected, validate::MAX_MESSAGE_CHARS)?;
        Ok(Self::new(Method::POST, &["voice-learn", "suggest"])
            .with_body(serde_json::json!({"transcript": transcript, "corrected": corrected})))
    }

    /// `GET /jobs/{id}`.
    pub fn job(id: &str) -> Result<Self> {
        validate::id("id", id)?;
        Ok(Self::new(Method::GET, &["jobs", id]))
    }

    /// `POST /decisions`: opaque JSON object, at most 32 KiB.
    pub fn create_decision(body: Value) -> Result<Self> {
        if !body.is_object() || body.to_string().len() > 32 * 1024 {
            return Err(Error::Invalid {
                field: "body",
                message: "must be a JSON object up to 32 KB".into(),
            });
        }
        Ok(Self::new(Method::POST, &["decisions"]).with_body(body))
    }

    /// `GET /decisions/{id}` with a contract decision id.
    pub fn decision(id: &str) -> Result<Self> {
        decision_id(id)?;
        Ok(Self::new(Method::GET, &["decisions", id]))
    }

    /// `DELETE /decisions/{id}?reason=`: the asker takes back a pending
    /// decision. The reason is trimmed, optional, at most 500 characters.
    pub fn withdraw_decision(id: &str, reason: Option<&str>) -> Result<Self> {
        decision_id(id)?;
        let mut call = Self::new(Method::DELETE, &["decisions", id]);
        if let Some(reason) = reason.map(str::trim).filter(|r| !r.is_empty()) {
            validate::text("reason", reason, 500)?;
            call.query.push(("reason", reason.to_owned()));
        }
        Ok(call)
    }

    /// `GET /decisions?status=&limit=`.
    pub fn decisions(status: Option<&str>, limit: Option<&str>) -> Result<Self> {
        let mut call = Self::new(Method::GET, &["decisions"]);
        if let Some(status) = status {
            if !matches!(status, "pending" | "decided" | "expired" | "withdrawn") {
                return Err(Error::Invalid {
                    field: "status",
                    message: "must be pending, decided, expired or withdrawn".into(),
                });
            }
            call.query.push(("status", status.to_owned()));
        }
        if let Some(limit) = limit {
            validate::bounded_int("limit", limit, 1, 100)?;
            call.query.push(("limit", limit.to_owned()));
        }
        Ok(call)
    }

    /// `GET /about`: what Lucina knows about the owner (`{facts, history}`).
    pub fn about() -> Self {
        Self::new(Method::GET, &["about"])
    }

    /// `POST /about {text, category, validUntil?, validUntilCondition?}`: the
    /// owner adds a fact. A JSON object up to 4 KiB.
    pub fn about_add(body: Value) -> Result<Self> {
        about_body(&body)?;
        Ok(Self::new(Method::POST, &["about"]).with_body(body))
    }

    /// `PATCH /about/{id}`: change a fact's fields (`""` clears a validity part).
    pub fn about_update(id: &str, body: Value) -> Result<Self> {
        about_id(id)?;
        about_body(&body)?;
        Ok(Self::new(Method::PATCH, &["about", id]).with_body(body))
    }

    /// `POST /about/{id}/end {reason?}`: the fact is no longer true.
    pub fn about_end(id: &str, body: Value) -> Result<Self> {
        about_id(id)?;
        about_body(&body)?;
        Ok(Self::new(Method::POST, &["about", id, "end"]).with_body(body))
    }

    /// `POST /about/{id}/retract {reason?}`: the fact was wrong.
    pub fn about_retract(id: &str, body: Value) -> Result<Self> {
        about_id(id)?;
        about_body(&body)?;
        Ok(Self::new(Method::POST, &["about", id, "retract"]).with_body(body))
    }

    /// `GET /reach/threads?to=&status=&limit=`: Lucina's messages to Claude, Grok and
    /// Lucina Agents (the mailbox). `to` is claude|grok|agents, `status` open|all|answered|
    /// failed|queued|sent, `limit` 1..=100. Blank parameters are left out.
    pub fn reach_threads(
        to: Option<&str>,
        status: Option<&str>,
        limit: Option<&str>,
    ) -> Result<Self> {
        let mut call = Self::new(Method::GET, &["reach", "threads"]);
        if let Some(to) = present(to) {
            if !matches!(to, "claude" | "grok" | "agents") {
                return Err(Error::Invalid {
                    field: "to",
                    message: "must be claude, grok or agents".into(),
                });
            }
            call.query.push(("to", to.to_owned()));
        }
        if let Some(status) = present(status) {
            if !matches!(
                status,
                "open" | "all" | "answered" | "failed" | "queued" | "sent"
            ) {
                return Err(Error::Invalid {
                    field: "status",
                    message: "must be open, all, answered, failed, queued or sent".into(),
                });
            }
            call.query.push(("status", status.to_owned()));
        }
        if let Some(limit) = present(limit) {
            validate::bounded_int("limit", limit, 1, 100)?;
            call.query.push(("limit", limit.to_owned()));
        }
        Ok(call)
    }

    /// `GET /reach/threads/{id}` with a thread id (`rt-` and 12 lowercase hex digits).
    pub fn reach_thread(id: &str) -> Result<Self> {
        reach_id(id)?;
        Ok(Self::new(Method::GET, &["reach", "threads", id]))
    }

    /// `POST /reach/threads/{id}/reply {from?, text}`: answer one of Lucina's messages; the
    /// reply goes back into the conversation it came from. `text` is 1..=8000 characters
    /// (control characters other than newline and tab are refused), `from` at most 120.
    pub fn reach_reply(id: &str, from: Option<&str>, text: &str) -> Result<Self> {
        reach_id(id)?;
        let text = text.trim();
        validate::text("text", text, 8000)?;
        let mut body = serde_json::json!({ "text": text });
        if let Some(from) = present(from) {
            validate::text("from", from, 120)?;
            if from.contains(['\n', '\t']) {
                return Err(Error::Invalid {
                    field: "from",
                    message: "must be one line".into(),
                });
            }
            body["from"] = Value::String(from.to_owned());
        }
        Ok(Self::new(Method::POST, &["reach", "threads", id, "reply"]).with_body(body))
    }

    /// `GET /reminders?scope=&includeSent=`.
    pub fn reminders(q: &ReminderQuery) -> Result<Self> {
        let mut call = Self::new(Method::GET, &["reminders"]);
        if let Some(scope) = q.scope.as_deref() {
            let scope = ReminderScope::parse(scope).ok_or(Error::Invalid {
                field: "scope",
                message: "must be upcoming, today or all".into(),
            })?;
            call.query.push(("scope", scope.as_str().to_owned()));
        }
        if let Some(f) = q.include_sent.as_deref() {
            call.query
                .push(("includeSent", validate::flag("includeSent", f)?.to_owned()));
        }
        Ok(call)
    }

    /// `POST /reminders` with `{text, dueAt}` or `{naturalText}`.
    pub fn create_reminder(req: &CreateReminder) -> Result<Self> {
        match req {
            CreateReminder::Explicit { text, due_at } => {
                validate::text("text", text, validate::MAX_TEXT_CHARS)?;
                validate::timestamp("dueAt", due_at)?;
            }
            CreateReminder::Natural { natural_text } => {
                validate::text("naturalText", natural_text, validate::MAX_TEXT_CHARS)?;
            }
        }
        let body = serde_json::to_value(req).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(Self::new(Method::POST, &["reminders"]).with_body(body))
    }

    /// `DELETE /reminders/{id}`.
    pub fn cancel_reminder(id: &str) -> Result<Self> {
        validate::id("id", id)?;
        Ok(Self::new(Method::DELETE, &["reminders", id]))
    }

    /// `GET /agenda?date=&refresh=`.
    pub fn agenda(q: &AgendaQuery) -> Result<Self> {
        let mut call = Self::new(Method::GET, &["agenda"]);
        if let Some(d) = q.date.as_deref() {
            validate::date("date", d)?;
            call.query.push(("date", d.to_owned()));
        }
        if let Some(f) = q.refresh.as_deref() {
            call.query
                .push(("refresh", validate::flag("refresh", f)?.to_owned()));
        }
        Ok(call)
    }

    /// `GET /shopping`; Lucina's `{items}` is unwrapped to the array.
    pub fn shopping() -> Self {
        Self::new(Method::GET, &["shopping"]).extracting("items")
    }

    /// `POST /shopping` `{rawName, product?}`; `{item}` is unwrapped.
    pub fn shopping_add(body: Value) -> Result<Self> {
        validate::shopping_item(&body)?;
        Ok(Self::new(Method::POST, &["shopping"])
            .with_body(body)
            .extracting("item"))
    }

    /// `PATCH /shopping/{itemId}` (body passed through; must be an object,
    /// Lucina accepts `{status: needed|purchased}`); `{item}` is unwrapped.
    pub fn shopping_update(item_id: &str, body: Value) -> Result<Self> {
        validate::id("itemId", item_id)?;
        validate::object("body", &body)?;
        Ok(Self::new(Method::PATCH, &["shopping", item_id])
            .with_body(body)
            .extracting("item"))
    }

    /// `GET /shopping/items`: the owner's custom item objects; `{items}` is unwrapped.
    pub fn shopping_items() -> Self {
        Self::new(Method::GET, &["shopping", "items"]).extracting("items")
    }

    /// `GET /shopping/lists`.
    pub fn shopping_lists() -> Self {
        Self::new(Method::GET, &["shopping", "lists"])
    }

    /// `POST /shopping/lists {name, theme?}`.
    pub fn shopping_list_create(req: &CreateList) -> Result<Self> {
        validate::text("name", &req.name, validate::MAX_LIST_NAME_CHARS)?;
        if let Some(t) = req.theme.as_deref() {
            validate::list_theme("theme", t)?;
        }
        let body = serde_json::to_value(req).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(Self::new(Method::POST, &["shopping", "lists"]).with_body(body))
    }

    /// `GET /shopping/lists/{id}`.
    pub fn shopping_list(id: &str) -> Result<Self> {
        validate::id("id", id)?;
        Ok(Self::new(Method::GET, &["shopping", "lists", id]))
    }

    /// `PATCH /shopping/lists/{id} {name?, theme?}`.
    pub fn shopping_list_update(id: &str, req: &UpdateList) -> Result<Self> {
        validate::id("id", id)?;
        if req.name.is_none() && req.theme.is_none() {
            return Err(Error::Invalid {
                field: "body",
                message: "needs name and/or theme".into(),
            });
        }
        if let Some(n) = req.name.as_deref() {
            validate::text("name", n, validate::MAX_LIST_NAME_CHARS)?;
        }
        if let Some(t) = req.theme.as_deref() {
            validate::list_theme("theme", t)?;
        }
        let body = serde_json::to_value(req).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(Self::new(Method::PATCH, &["shopping", "lists", id]).with_body(body))
    }

    /// `DELETE /shopping/lists/{id}` (Lucina refuses the default list).
    pub fn shopping_list_delete(id: &str) -> Result<Self> {
        validate::id("id", id)?;
        Ok(Self::new(Method::DELETE, &["shopping", "lists", id]))
    }

    /// `POST /shopping/lists/{id}/ops`: 1..=200 ops with distinct UUID
    /// `opId`s; every field is checked (ids, lengths, quantities).
    pub fn shopping_ops(id: &str, batch: &OpsBatch) -> Result<Self> {
        validate::id("id", id)?;
        if let Some(via) = batch.via.as_deref() {
            if via != "mcp" {
                return Err(Error::Invalid {
                    field: "via",
                    message: "must be \"mcp\" when present".into(),
                });
            }
        }
        if batch.ops.is_empty() || batch.ops.len() > validate::MAX_OPS_PER_BATCH {
            return Err(Error::Invalid {
                field: "ops",
                message: format!("must hold 1..={} ops", validate::MAX_OPS_PER_BATCH),
            });
        }
        if let Some(lang) = batch.lang.as_deref() {
            validate::lang("lang", lang)?;
        }
        let mut seen = std::collections::HashSet::new();
        for (i, op) in batch.ops.iter().enumerate() {
            validate_op(op).map_err(|e| index_error("ops", i, e))?;
            if !seen.insert(op.op_id()) {
                return Err(Error::Invalid {
                    field: "ops",
                    message: format!("[{i}].opId: repeated in this batch"),
                });
            }
        }
        let body = serde_json::to_value(batch).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(Self::new(Method::POST, &["shopping", "lists", id, "ops"]).with_body(body))
    }

    /// `POST /device/events`: 1..=500 events, whitelisted `type`/`source`,
    /// `data` an object of at most 8 KiB.
    pub fn device_events(batch: &DeviceEvents) -> Result<Self> {
        if batch.events.is_empty() || batch.events.len() > validate::MAX_DEVICE_EVENTS {
            return Err(Error::Invalid {
                field: "events",
                message: format!("must hold 1..={} events", validate::MAX_DEVICE_EVENTS),
            });
        }
        for (i, ev) in batch.events.iter().enumerate() {
            let check = || -> Result<()> {
                validate::id("id", &ev.id)?;
                validate::event_ts("ts", &ev.ts)?;
                validate::one_of("type", &ev.kind, validate::DEVICE_EVENT_TYPES)?;
                validate::one_of("source", &ev.source, validate::DEVICE_SOURCES)?;
                validate::object("data", &ev.data)?;
                validate::json_size("data", &ev.data, validate::MAX_EVENT_DATA_BYTES)
            };
            check().map_err(|e| index_error("events", i, e))?;
        }
        let body = serde_json::to_value(batch).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(Self::new(Method::POST, &["device", "events"]).with_body(body))
    }

    /// `POST /device/commands/{id}/result {ok, error?, deviceObjectId?}`.
    pub fn command_result(id: &str, res: &CommandResult) -> Result<Self> {
        validate::id("id", id)?;
        if let Some(e) = res.error.as_deref() {
            validate::text("error", e, validate::MAX_COMMAND_TEXT_CHARS)?;
        }
        if let Some(d) = res.device_object_id.as_deref() {
            validate::text("deviceObjectId", d, validate::MAX_COMMAND_TEXT_CHARS)?;
        }
        let body = serde_json::to_value(res).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(Self::new(Method::POST, &["device", "commands", id, "result"]).with_body(body))
    }

    /// `POST /device/juno/next {device, waitSecs}`: Juno's next call to run
    /// (long-poll; `waitSecs` 0..=25).
    pub fn juno_next(device: &DeviceRef, wait_secs: u64) -> Result<Self> {
        if !(0..=25).contains(&wait_secs) {
            return Err(Error::Invalid {
                field: "wait",
                message: "must be 0..=25".into(),
            });
        }
        Ok(
            Self::new(Method::POST, &["device", "juno", "next"]).with_body(serde_json::json!({
                "device": device,
                "waitSecs": wait_secs,
            })),
        )
    }

    /// `GET /juno/screenshots/{id}.png`: a screenshot Juno sent for a reply
    /// (`id` is `[A-Za-z0-9_-]{1,64}`).
    pub fn juno_screenshot(file: &str) -> Result<Self> {
        let id = file.strip_suffix(".png").unwrap_or("");
        validate::session_id("id", id)?;
        Ok(Self::new(Method::GET, &["juno", "screenshots", file]))
    }

    /// `POST /device/juno/result {device, id, ok, result?, error?}`: Juno's
    /// answer to one call (`id` is `[A-Za-z0-9_-]{1,64}`). A longer `error` is
    /// cut to its first 2000 chars: a refusal that carries the screen's tree must
    /// still reach the waiting call, not fail the whole post.
    pub fn juno_result(
        device: &DeviceRef,
        id: &str,
        ok: bool,
        result: Option<Value>,
        error: Option<String>,
    ) -> Result<Self> {
        validate::session_id("id", id)?;
        let error = error.map(|e| {
            if e.chars().count() > 2000 {
                e.chars().take(2000).collect::<String>()
            } else {
                e
            }
        });
        if let Some(e) = error.as_deref() {
            validate::text("error", e, 2000)?;
        }
        let mut body = serde_json::json!({
            "device": device,
            "id": id,
            "ok": ok,
        });
        if let Some(r) = result {
            body["result"] = r;
        }
        if let Some(e) = error {
            body["error"] = Value::String(e);
        }
        Ok(Self::new(Method::POST, &["device", "juno", "result"]).with_body(body))
    }

    /// `POST /device/juno/events {device, events, lost}`: the laptop's events
    /// (at most 64, each already checked by secretary-server).
    pub fn juno_events(device: &DeviceRef, events: Vec<Value>, lost: u64) -> Result<Self> {
        if events.len() > 64 {
            return Err(Error::Invalid {
                field: "events",
                message: "at most 64 per batch".into(),
            });
        }
        Ok(
            Self::new(Method::POST, &["device", "juno", "events"]).with_body(serde_json::json!({
                "device": device,
                "events": events,
                "lost": lost,
            })),
        )
    }

    /// `POST /device/state`: each list at most 500 objects of at most 8 KiB.
    pub fn device_state(st: &DeviceState) -> Result<Self> {
        for (field, items) in [
            ("alarms", &st.alarms),
            ("timers", &st.timers),
            ("reminders", &st.reminders),
            ("events", &st.events),
        ] {
            if items.len() > validate::MAX_STATE_ITEMS {
                return Err(Error::Invalid {
                    field,
                    message: format!("must hold at most {} items", validate::MAX_STATE_ITEMS),
                });
            }
            for (i, it) in items.iter().enumerate() {
                validate::object("item", it)
                    .and_then(|()| validate::json_size("item", it, validate::MAX_STATE_ITEM_BYTES))
                    .map_err(|e| index_error(field, i, e))?;
            }
        }
        if !matches!(st.focus, Value::Null | Value::String(_) | Value::Object(_)) {
            return Err(Error::Invalid {
                field: "focus",
                message: "must be an object, a string or null".into(),
            });
        }
        validate::json_size("focus", &st.focus, validate::MAX_STATE_ITEM_BYTES)?;
        if let Some(ts) = &st.ts {
            validate::event_ts("ts", ts)?;
        }
        let body = serde_json::to_value(st).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(Self::new(Method::POST, &["device", "state"]).with_body(body))
    }

    /// Validated history or incremental timeline query.
    pub fn timeline(q: &TimelineQuery) -> Result<Self> {
        if q.before.is_some() && q.after.is_some() {
            return Err(Error::Invalid {
                field: "after",
                message: "cannot be combined with before".into(),
            });
        }
        if q.scope.is_some() && q.conversation.is_some() {
            return Err(Error::Invalid {
                field: "scope",
                message: "cannot be combined with conversation".into(),
            });
        }
        let mut call = Self::new(Method::GET, &["timeline"]);
        if let Some(a) = q.after.as_deref() {
            validate::id("after", a)?;
            call.query.push(("after", a.to_owned()));
        }
        if let Some(c) = q.conversation.as_deref() {
            validate::conversation(c)?;
            call.query.push(("conversation", c.to_owned()));
        }
        if let Some(scope) = q.scope.as_deref() {
            if scope != "mine" {
                return Err(Error::Invalid {
                    field: "scope",
                    message: "must be mine".into(),
                });
            }
            call.query.push(("scope", scope.to_owned()));
        }
        if let Some(b) = q.before.as_deref() {
            validate::id("before", b)?;
            call.query.push(("before", b.to_owned()));
        }
        if let Some(l) = q.limit.as_deref() {
            let n = validate::bounded_int("limit", l, 1, validate::MAX_TIMELINE_LIMIT)?;
            call.query.push(("limit", n.to_string()));
        }
        Ok(call)
    }

    /// Add trusted identity filters for `scope=mine` only.
    pub fn timeline_for_device(q: &TimelineQuery, device: &str, channel: &str) -> Result<Self> {
        let mut call = Self::timeline(q)?;
        if q.scope.as_deref() == Some("mine") {
            validate::id("device", device)?;
            validate::chat_channel("channel", channel)?;
            call.query.push(("device", device.to_owned()));
            call.query.push(("channel", channel.to_owned()));
        }
        Ok(call)
    }

    pub fn timeline_conversations() -> Self {
        Self::new(Method::GET, &["timeline", "conversations"])
    }

    /// `GET /timeline/cards`: which items' buttons are closed.
    pub fn timeline_cards() -> Self {
        Self::new(Method::GET, &["timeline", "cards"])
    }

    /// `POST /timeline/cards/<item>`: the owner used this button.
    pub fn timeline_card_choice(item: &str, body: Value) -> Result<Self> {
        validate::timeline_ref("item", item)?;
        Ok(Self::new(Method::POST, &["timeline", "cards", item]).with_body(body))
    }

    /// `POST /monitor/line`: one plain system line of a monitor alarm in the owner's chat, asked
    /// for by secretary-server's `POST /v1/monitor/alarm`. Lucina stores the line once per
    /// [`MonitorLine::id`], so the sweeper that retries a line the timeline did not take never
    /// doubles it. The sender posts a new alarm per call and does not reuse an id.
    pub fn monitor_line(line: &MonitorLine) -> Result<Self> {
        validate::id("id", &line.id)?;
        validate::monitor_key("key", &line.key)?;
        validate::one_of("kind", &line.kind, validate::ALARM_KINDS)?;
        validate::id("source", &line.source)?;
        validate::text("title", &line.title, MAX_ALARM_TITLE_CHARS)?;
        validate::text("text", &line.text, MAX_ALARM_TEXT_CHARS)?;
        Ok(
            Self::new(Method::POST, &["monitor", "line"]).with_body(serde_json::json!({
                "id": line.id,
                "key": line.key,
                "kind": line.kind,
                "source": line.source,
                "title": line.title,
                "text": line.text,
            })),
        )
    }

    /// `GET /grocery/deals/map?radiusM=`: Lucina's deals map around home.
    /// The optional radius is in meters, 500..=15 000.
    pub fn deals_map(radius_m: Option<u32>) -> Result<Self> {
        let mut call = Self::new(Method::GET, &["grocery", "deals", "map"]);
        if let Some(r) = radius_m {
            if !(validate::DEALS_RADIUS_MIN..=validate::DEALS_RADIUS_MAX).contains(&r) {
                return Err(Error::Invalid {
                    field: "radiusM",
                    message: format!(
                        "must be an integer {}..={}",
                        validate::DEALS_RADIUS_MIN,
                        validate::DEALS_RADIUS_MAX
                    ),
                });
            }
            call.query.push(("radiusM", r.to_string()));
        }
        Ok(call)
    }

    pub fn method(&self) -> &Method {
        &self.method
    }

    pub fn timeout_class(&self) -> TimeoutClass {
        self.class
    }

    pub fn body(&self) -> Option<&Value> {
        self.body.as_ref()
    }

    /// Path below `/api/secretary/`, for diagnostics (ids included).
    pub fn path(&self) -> String {
        format!("/api/secretary/{}", self.segments.join("/"))
    }
}

/// An AU Find search: trimmed, 1..=200 characters, no control characters.
fn au_query(q: Option<&str>) -> Result<String> {
    match present(q) {
        Some(q) if q.chars().count() <= 200 && !q.chars().any(char::is_control) => Ok(q.to_owned()),
        _ => Err(Error::Invalid {
            field: "q",
            message: "must be 1..200 characters".into(),
        }),
    }
}

/// A decimal coordinate within `min..=max` (Denmark), passed on as given.
fn au_coord(field: &'static str, s: &str, min: f64, max: f64) -> Result<String> {
    let ok = s.len() <= 24
        && s.bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b'-')
        && s.parse::<f64>().is_ok_and(|v| (min..=max).contains(&v));
    if !ok {
        return Err(Error::Invalid {
            field,
            message: format!("must be a number {min}..={max}"),
        });
    }
    Ok(s.to_owned())
}

/// A query parameter that was given and is not blank, trimmed.
fn present(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// Longest `voiceMeta` object of a chat request (bytes of its JSON).
pub const MAX_VOICE_META_BYTES: usize = 4096;
/// Longest Voice Learn entry body (bytes of its JSON); Lucina holds the field limits.
pub const MAX_VOICE_LEARN_BYTES: usize = 4096;

/// A Voice Learn body: a JSON object up to [`MAX_VOICE_LEARN_BYTES`].
fn voice_learn_body(body: &Value) -> Result<()> {
    if !body.is_object() || body.to_string().len() > MAX_VOICE_LEARN_BYTES {
        return Err(Error::Invalid {
            field: "body",
            message: format!("must be a JSON object up to {MAX_VOICE_LEARN_BYTES} bytes"),
        });
    }
    Ok(())
}

/// A contract decision id: `dc-` and 12 lowercase hex digits.
fn decision_id(id: &str) -> Result<()> {
    if id.len() != 15
        || !id.starts_with("dc-")
        || !id.as_bytes()[3..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return Err(Error::Invalid {
            field: "id",
            message: "must be dc- followed by 12 lowercase hex digits".into(),
        });
    }
    Ok(())
}

/// An about-fact id: `af-` and 16 lowercase hex digits.
fn about_id(id: &str) -> Result<()> {
    if id.len() != 19
        || !id.starts_with("af-")
        || !id.as_bytes()[3..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return Err(Error::Invalid {
            field: "id",
            message: "must be af- followed by 16 lowercase hex digits".into(),
        });
    }
    Ok(())
}

/// An about-fact body: a JSON object up to 4 KiB.
fn about_body(body: &Value) -> Result<()> {
    if !body.is_object() || body.to_string().len() > 4 * 1024 {
        return Err(Error::Invalid {
            field: "body",
            message: "must be a JSON object up to 4 KB".into(),
        });
    }
    Ok(())
}

/// A reach thread id: `rt-` and 12 lowercase hex digits.
fn reach_id(id: &str) -> Result<()> {
    if id.len() != 15
        || !id.starts_with("rt-")
        || !id.as_bytes()[3..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return Err(Error::Invalid {
            field: "id",
            message: "must be rt- followed by 12 lowercase hex digits".into(),
        });
    }
    Ok(())
}

/// `workspace` | `android` (Lucina also accepts their aliases; the apps use these two).
fn computer_sandbox(s: &str) -> Result<&str> {
    match s {
        "workspace" | "android" => Ok(s),
        _ => Err(Error::Invalid {
            field: "sandbox",
            message: "must be workspace or android".into(),
        }),
    }
}

/// `Invalid{field}` of item `i` of list `list` -> `Invalid{list, "[i].field: ..."}`.
fn index_error(list: &'static str, i: usize, e: Error) -> Error {
    match e {
        Error::Invalid { field, message } => Error::Invalid {
            field: list,
            message: format!("[{i}].{field}: {message}"),
        },
        other => other,
    }
}

fn validate_op(op: &ShoppingOp) -> Result<()> {
    use ShoppingOp as O;
    validate::uuid("opId", op.op_id())?;
    match op {
        O::Add {
            item_id,
            text,
            catalog_id,
            name,
            spec,
            quantity,
            unit,
            section,
            ..
        } => {
            if item_id.is_none() && text.is_none() && catalog_id.is_none() && name.is_none() {
                return Err(Error::Invalid {
                    field: "itemId",
                    message: "add needs itemId or text (or the legacy catalogId or name)".into(),
                });
            }
            validate::opt_id("itemId", item_id.as_deref())?;
            validate::opt_id("catalogId", catalog_id.as_deref())?;
            if let Some(t) = text.as_deref() {
                validate::text("text", t, validate::MAX_SHOPPING_NAME_CHARS)?;
            }
            if let Some(n) = name.as_deref() {
                validate::text("name", n, validate::MAX_SHOPPING_NAME_CHARS)?;
            }
            validate::clearable_text("spec", spec.as_deref(), validate::MAX_SPEC_CHARS)?;
            if let Some(q) = quantity {
                validate::quantity("quantity", q)?;
            }
            validate::clearable_text("unit", unit.as_deref(), validate::MAX_UNIT_CHARS)?;
            validate::opt_id("section", section.as_deref())?;
        }
        O::Need { item_id, .. } | O::Purchase { item_id, .. } | O::Remove { item_id, .. } => {
            validate::id("itemId", item_id)?;
        }
        O::SetSpec { item_id, spec, .. } => {
            validate::id("itemId", item_id)?;
            validate::clearable_text("spec", spec.as_deref(), validate::MAX_SPEC_CHARS)?;
        }
        O::SetQuantity {
            item_id,
            quantity,
            unit,
            ..
        } => {
            validate::id("itemId", item_id)?;
            if let Some(q) = quantity {
                validate::quantity("quantity", q)?;
            }
            validate::clearable_text("unit", unit.as_deref(), validate::MAX_UNIT_CHARS)?;
        }
        O::SetSection {
            item_id, section, ..
        } => {
            validate::id("itemId", item_id)?;
            validate::id("section", section)?;
        }
        O::Rename { item_id, name, .. } => {
            validate::id("itemId", item_id)?;
            validate::text("name", name, validate::MAX_SHOPPING_NAME_CHARS)?;
        }
        O::Move {
            item_id,
            to_list_id,
            ..
        } => {
            validate::id("itemId", item_id)?;
            validate::id("toListId", to_list_id)?;
        }
        O::ClearRecent { .. } => {}
        O::EditItem {
            item_id,
            names,
            section,
            icon,
            ..
        } => {
            validate::id("itemId", item_id)?;
            if names.is_none() && section.is_none() && icon.is_none() {
                return Err(Error::Invalid {
                    field: "names",
                    message: "edit_item needs names, section or icon".into(),
                });
            }
            for (lang, name) in names.iter().flatten() {
                validate::lang("names", lang)?;
                validate::text("names", name, validate::MAX_ITEM_NAME_CHARS)?;
            }
            validate::opt_id("section", section.as_deref())?;
            if let Some(i) = icon.as_deref() {
                validate::icon("icon", i)?;
            }
        }
        O::Reorder {
            item_id, position, ..
        } => {
            validate::id("itemId", item_id)?;
            if *position > validate::MAX_POSITION {
                return Err(Error::Invalid {
                    field: "position",
                    message: format!("must be 0..={}", validate::MAX_POSITION),
                });
            }
        }
    }
    Ok(())
}

/// Client for Lucina's secretary API. Holds the server-side Lucina token;
/// `Debug` never prints it.
#[derive(Clone)]
pub struct LucinaClient {
    http: reqwest::Client,
    /// For the long-lived event stream: no gzip, its own connect and idle
    /// timeouts, no total deadline.
    stream_http: reqwest::Client,
    base: Url,
    token: String,
    timeouts: Timeouts,
}

impl fmt::Debug for LucinaClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LucinaClient")
            .field("base", &self.base.as_str())
            .field("token", &"<redacted>")
            .field("timeouts", &self.timeouts)
            .finish()
    }
}

impl LucinaClient {
    /// `base_url` is Lucina's origin (e.g. `http://127.0.0.1:18788`); the
    /// `/api/secretary` prefix is added here.
    pub fn new(base_url: &str, token: impl Into<String>, timeouts: Timeouts) -> Result<Self> {
        let base = Url::parse(base_url).map_err(|e| Error::Config(format!("lucina url: {e}")))?;
        if !matches!(base.scheme(), "http" | "https") || base.cannot_be_a_base() {
            return Err(Error::Config("lucina url must be http(s)".into()));
        }
        let token = token.into();
        if token.is_empty() {
            return Err(Error::Config("lucina token is empty".into()));
        }
        let http = reqwest::Client::builder()
            .user_agent(concat!("secretary-core/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(timeouts.connect)
            .build()
            .map_err(|e| Error::Config(e.without_url().to_string()))?;
        let stream_http = reqwest::Client::builder()
            .user_agent(concat!("secretary-core/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(timeouts.stream_connect)
            .read_timeout(timeouts.stream_idle)
            .no_gzip()
            .build()
            .map_err(|e| Error::Config(e.without_url().to_string()))?;
        Ok(Self {
            http,
            stream_http,
            base,
            token,
            timeouts,
        })
    }

    pub fn timeouts(&self) -> Timeouts {
        self.timeouts
    }

    /// `http://host:port` Lucina origin and the `Authorization` value, for the
    /// computer live-view proxy (it splices a WebSocket and streams viewer
    /// responses, which the typed calls cannot). `None` over https.
    pub fn passthrough(&self) -> Option<(String, String)> {
        if self.base.scheme() != "http" {
            return None;
        }
        let host = self.base.host_str()?;
        let port = self.base.port_or_known_default()?;
        Some((format!("{host}:{port}"), format!("Bearer {}", self.token)))
    }

    fn url(&self, call: &Call) -> Url {
        let mut url = self.base.clone();
        {
            // `cannot_be_a_base` was rejected in `new`, so this cannot fail.
            let mut segs = url.path_segments_mut().expect("base url");
            segs.pop_if_empty().extend(["api", "secretary"]);
            segs.extend(call.segments.iter());
        }
        if !call.query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(call.query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        url
    }

    /// Send `call` under its class deadline and decode `data` as `T`
    /// (`serde_json::Value` for a pure passthrough).
    pub async fn call<T: DeserializeOwned>(&self, call: &Call) -> Result<T> {
        Ok(self.call_with_status(call).await?.1)
    }

    /// Like [`Self::call`], also returning Lucina's 2xx status (201 for a
    /// newly created reminder or shopping item, 200 otherwise).
    pub async fn call_with_status<T: DeserializeOwned>(&self, call: &Call) -> Result<(u16, T)> {
        let timeout = match call.class {
            TimeoutClass::Chat => self.timeouts.chat,
            TimeoutClass::Default => self.timeouts.default,
        };
        self.send(call, timeout).await
    }

    /// Like [`Self::call`] with an explicit deadline (e.g. a health probe).
    pub async fn call_with_timeout<T: DeserializeOwned>(
        &self,
        call: &Call,
        timeout: Duration,
    ) -> Result<T> {
        Ok(self.send(call, timeout).await?.1)
    }

    /// Send `call` and return the raw body with its content type, for non-JSON answers (the game screenshot).
    /// A non-2xx answer is decoded as Lucina's JSON error.
    pub async fn bytes(&self, call: &Call) -> Result<(String, Vec<u8>)> {
        let resp = self
            .http
            .request(call.method.clone(), self.url(call))
            .bearer_auth(&self.token)
            .timeout(self.timeouts.default)
            .send()
            .await
            .map_err(Error::from_reqwest)?;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let body = resp.bytes().await.map_err(Error::from_reqwest)?;
        if !status.is_success() {
            decode_response::<Value>(status.as_u16(), &body)?;
            return Err(Error::Decode(format!("unexpected status {status}")));
        }
        Ok((content_type, body.to_vec()))
    }

    /// The whole answer of `call` — `(status, the body as it arrived)` — for a
    /// route whose answer carries more than `data` and `error.code`: the computer
    /// browser answers a success with the active Lucinet tab and a failure with a
    /// `hint`, an `expected` and that same tab (LS-C020), which [`Self::call`]
    /// would drop. A transport failure is still [`Error::Unreachable`] /
    /// [`Error::Timeout`]; a body that is not JSON comes back as `Value::Null`.
    pub async fn raw(&self, call: &Call) -> Result<(u16, Value)> {
        let timeout = match call.class {
            TimeoutClass::Chat => self.timeouts.chat,
            TimeoutClass::Default => self.timeouts.default,
        };
        let mut req = self
            .http
            .request(call.method.clone(), self.url(call))
            .bearer_auth(&self.token)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(timeout);
        if let Some(caller) = &call.caller {
            req = req.header("x-lucina-caller", caller);
        }
        if let Some(body) = &call.body {
            req = req.json(body);
        }
        let resp = req.send().await.map_err(Error::from_reqwest)?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(Error::from_reqwest)?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    async fn send<T: DeserializeOwned>(&self, call: &Call, timeout: Duration) -> Result<(u16, T)> {
        let mut req = self
            .http
            .request(call.method.clone(), self.url(call))
            .bearer_auth(&self.token)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(timeout);
        if let Some(caller) = &call.caller {
            req = req.header("x-lucina-caller", caller);
        }
        if let Some(body) = &call.body {
            req = req.json(body);
        }
        let resp = req.send().await.map_err(Error::from_reqwest)?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(Error::from_reqwest)?;
        let data: Value = if call.bare && status.is_success() {
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(v) if v.get("ok").is_some_and(Value::is_boolean) => {
                    decode_response(status.as_u16(), &bytes)?
                }
                Ok(v) => v,
                Err(e) => return Err(Error::Decode(e.to_string())),
            }
        } else {
            decode_response(status.as_u16(), &bytes)?
        };
        let data = match call.extract {
            None => data,
            Some(key) => match data {
                Value::Object(mut m) => m
                    .remove(key)
                    .ok_or_else(|| Error::Decode(format!("data has no `{key}` field")))?,
                _ => return Err(Error::Decode(format!("data is not an object with `{key}`"))),
            },
        };
        let out = serde_json::from_value(data).map_err(|e| Error::Decode(e.to_string()))?;
        Ok((status.as_u16(), out))
    }

    // -- typed helpers ----------------------------------------------------

    pub async fn health(&self) -> Result<Health> {
        self.call(&Call::health()).await
    }

    pub async fn chat(&self, req: &ChatRequest) -> Result<ChatReply> {
        self.call(&Call::chat(req)?).await
    }

    /// `POST /chat` as a stream of events (`Accept: text/event-stream`). With
    /// `voice`, the body carries `"voice": true` and Lucina writes a short,
    /// speakable answer. A Lucina without streaming answers with its plain
    /// JSON; the stream then holds one `Reply` and the `Done`.
    ///
    /// One deadline of [`Timeouts::chat`] covers the whole turn; the connection
    /// also fails when Lucina is silent (not even its `: ping`) for
    /// [`Timeouts::stream_idle`]. Errors before the first event (a non-2xx
    /// answer, unreachable, timeout) are returned here; later ones by
    /// [`ChatStream::next`].
    pub async fn chat_stream(&self, req: &ChatRequest, voice: bool) -> Result<ChatStream> {
        let call = Call::chat(req)?;
        let mut body = call.body.clone().unwrap_or(Value::Null);
        if voice {
            body["voice"] = Value::Bool(true);
        }
        let resp = self
            .stream_http
            .post(self.url(&call))
            .bearer_auth(&self.token)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .header(reqwest::header::CACHE_CONTROL, "no-cache")
            .timeout(self.timeouts.chat)
            .json(&body)
            .send()
            .await
            .map_err(Error::from_reqwest)?;
        let status = resp.status().as_u16();
        let is_sse = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim_start().starts_with("text/event-stream"));
        if is_sse && (200..300).contains(&status) {
            return Ok(ChatStream::sse(resp));
        }
        let bytes = resp.bytes().await.map_err(Error::from_reqwest)?;
        Ok(ChatStream::json(decode_response::<Value>(status, &bytes)?))
    }

    pub async fn job(&self, id: &str) -> Result<Job> {
        self.call(&Call::job(id)?).await
    }

    pub async fn reminders(&self, q: &ReminderQuery) -> Result<ReminderList> {
        self.call(&Call::reminders(q)?).await
    }

    pub async fn create_reminder(&self, req: &CreateReminder) -> Result<CreatedReminder> {
        self.call(&Call::create_reminder(req)?).await
    }

    pub async fn cancel_reminder(&self, id: &str) -> Result<CancelledReminder> {
        self.call(&Call::cancel_reminder(id)?).await
    }

    pub async fn agenda(&self, q: &AgendaQuery) -> Result<Agenda> {
        self.call(&Call::agenda(q)?).await
    }

    pub async fn shopping(&self) -> Result<Vec<ShoppingItem>> {
        self.call(&Call::shopping()).await
    }

    pub async fn shopping_lists(&self) -> Result<Vec<ShoppingList>> {
        Ok(self
            .call::<ShoppingListsData>(&Call::shopping_lists())
            .await?
            .into_lists())
    }

    pub async fn shopping_list_create(&self, req: &CreateList) -> Result<ShoppingList> {
        Ok(self
            .call::<ShoppingListData>(&Call::shopping_list_create(req)?)
            .await?
            .into_list())
    }

    pub async fn shopping_list(&self, id: &str) -> Result<ListState> {
        self.call(&Call::shopping_list(id)?).await
    }

    pub async fn shopping_ops(&self, id: &str, batch: &OpsBatch) -> Result<OpsResult> {
        self.call(&Call::shopping_ops(id, batch)?).await
    }

    /// The owner's custom item objects (search shows them next to the catalog).
    pub async fn shopping_items(&self) -> Result<Vec<ItemObject>> {
        self.call(&Call::shopping_items()).await
    }

    pub async fn timeline(&self, q: &TimelineQuery) -> Result<TimelinePage> {
        self.call(&Call::timeline(q)?).await
    }

    pub async fn timeline_conversations(&self) -> Result<TimelineConversations> {
        self.call(&Call::timeline_conversations()).await
    }

    /// One plain system line of a monitor alarm in the owner's chat (Lucina's `POST /monitor/line`).
    pub async fn monitor_line(&self, line: &MonitorLine) -> Result<MonitorLineStored> {
        self.call(&Call::monitor_line(line)?).await
    }

    /// Open `GET /timeline/stream` (Server-Sent Events) and return the live
    /// response once Lucina answered 2xx with `text/event-stream`; read it
    /// with `bytes_stream()`. `last_event_id` (an id) is sent as
    /// `Last-Event-ID` so Lucina replays what was missed.
    ///
    /// Non-2xx answers are classified like [`Self::call`]; a body read that
    /// stalls longer than [`Timeouts::stream_idle`] fails with a timeout.
    pub async fn timeline_stream(&self, last_event_id: Option<&str>) -> Result<reqwest::Response> {
        validate::opt_id("lastEventId", last_event_id)?;
        let call = Call::new(Method::GET, &["timeline", "stream"]);
        let mut req = self
            .stream_http
            .get(self.url(&call))
            .bearer_auth(&self.token)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .header(reqwest::header::CACHE_CONTROL, "no-cache");
        if let Some(id) = last_event_id {
            req = req.header("last-event-id", id);
        }
        let resp = req.send().await.map_err(Error::from_reqwest)?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let bytes = resp.bytes().await.map_err(Error::from_reqwest)?;
            // Non-2xx always decodes to an error.
            return Err(decode_response::<Value>(status, &bytes)
                .err()
                .unwrap_or(Error::Api {
                    status,
                    code: format!("http_{status}"),
                    message: None,
                }));
        }
        let is_sse = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim_start().starts_with("text/event-stream"));
        if !is_sse {
            return Err(Error::Decode(
                "timeline stream is not text/event-stream".into(),
            ));
        }
        Ok(resp)
    }
}

/// Envelope handling, separate from I/O so it can be unit-tested.
/// Lucina's `{ok, data}` envelope (or its error) from an answer read some other way
/// than [`LucinaClient::call_with_status`], e.g. a streamed passthrough.
pub fn decode_envelope(status: u16, bytes: &[u8]) -> Result<Value> {
    decode_response(status, bytes)
}

/// The code and message of an error body. Lucina writes `{error: "code", message}`
/// (`api.rs::ApiError`); a body that nests them, `{error: {code, message}}` — the
/// shape the apps are answered with, and what a stand-in Lucina in a test answers
/// with — is read the same way, so `Api.code` is Lucina's code and not `http_<status>`.
fn error_fields(status: u16, bytes: &[u8]) -> (String, Option<String>) {
    let Ok(body) = serde_json::from_slice::<Value>(bytes) else {
        return (format!("http_{status}"), None);
    };
    let code = body
        .get("error")
        .and_then(|e| e.as_str().or_else(|| e.get("code").and_then(Value::as_str)))
        .filter(|c| !c.is_empty())
        .unwrap_or(format!("http_{status}").as_str())
        .to_owned();
    let message = body
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| body.pointer("/error/message").and_then(Value::as_str))
        .map(str::to_owned);
    (code, message)
}

fn decode_response<T: DeserializeOwned>(status: u16, bytes: &[u8]) -> Result<T> {
    if (200..300).contains(&status) {
        let env: Envelope<Value> =
            serde_json::from_slice(bytes).map_err(|e| Error::Decode(e.to_string()))?;
        if !env.ok {
            return Err(Error::Api {
                status: 502,
                code: env.error.unwrap_or_else(|| "lucina_error".into()),
                message: env.message,
            });
        }
        serde_json::from_value(env.data.unwrap_or(Value::Null))
            .map_err(|e| Error::Decode(e.to_string()))
    } else {
        let (code, message) = error_fields(status, bytes);
        Err(Error::Api {
            status,
            code,
            message,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn client(base: &str) -> LucinaClient {
        LucinaClient::new(base, "t", Timeouts::default()).unwrap()
    }

    #[test]
    fn urls_are_built_from_encoded_segments() {
        let c = client("http://127.0.0.1:18788");
        let call = Call::job("j-1").unwrap();
        assert_eq!(
            c.url(&call).as_str(),
            "http://127.0.0.1:18788/api/secretary/jobs/j-1"
        );
        let c = client("http://h:1/prefix/");
        let q = ReminderQuery {
            scope: Some("today".into()),
            include_sent: Some("true".into()),
        };
        assert_eq!(
            c.url(&Call::reminders(&q).unwrap()).as_str(),
            "http://h:1/prefix/api/secretary/reminders?scope=today&includeSent=1"
        );
        let q = TimelineQuery {
            before: Some("tl_9".into()),
            limit: Some("050".into()),
            ..Default::default()
        };
        assert_eq!(
            c.url(&Call::timeline(&q).unwrap()).as_str(),
            "http://h:1/prefix/api/secretary/timeline?before=tl_9&limit=50"
        );
        assert_eq!(
            c.url(&Call::deals_map(Some(2026)).unwrap()).as_str(),
            "http://h:1/prefix/api/secretary/grocery/deals/map?radiusM=2026"
        );
        assert!(
            !c.url(&Call::deals_map(None).unwrap())
                .as_str()
                .contains('?'),
            "no query without a radius"
        );
    }

    #[test]
    fn withdraw_decision_calls() {
        let c = client("http://h:1");
        let w = Call::withdraw_decision("dc-012345abcdef", Some("  settled & done ")).unwrap();
        assert_eq!(w.method(), &Method::DELETE);
        assert_eq!(
            c.url(&w).as_str(),
            "http://h:1/api/secretary/decisions/dc-012345abcdef?reason=settled+%26+done"
        );
        for reason in [None, Some(" ")] {
            let w = Call::withdraw_decision("dc-012345abcdef", reason).unwrap();
            assert_eq!(
                c.url(&w).as_str(),
                "http://h:1/api/secretary/decisions/dc-012345abcdef"
            );
        }
        assert!(Call::withdraw_decision("dc-012345abcdef", Some(&"x".repeat(500))).is_ok());
        assert!(Call::withdraw_decision("dc-012345abcdef", Some(&"x".repeat(501))).is_err());
        assert!(Call::withdraw_decision("dc-012345abcdef", Some(&"é".repeat(500))).is_ok());
        assert!(Call::withdraw_decision("dc-012345abcdef", Some(&"é".repeat(501))).is_err());
        assert!(Call::withdraw_decision("dc-012345ABCDEF", None).is_err());
    }

    #[test]
    fn a_monitor_line_is_one_post_carrying_the_alarm() {
        let c = client("http://h:1");
        let line = MonitorLine {
            id: "alrm_0123456789ab".into(),
            key: "nas-disk".into(),
            kind: "fault".into(),
            source: "monitoring".into(),
            title: "NAS disk almost full".into(),
            text: "!!!!! /var on nas is at 94 percent".into(),
        };
        let call = Call::monitor_line(&line).unwrap();
        assert_eq!(call.method(), &Method::POST);
        assert_eq!(
            c.url(&call).as_str(),
            "http://h:1/api/secretary/monitor/line"
        );
        let body = call.body().cloned().unwrap();
        assert_eq!(
            body,
            json!({
                "id": "alrm_0123456789ab",
                "key": "nas-disk",
                "kind": "fault",
                "source": "monitoring",
                "title": "NAS disk almost full",
                "text": "!!!!! /var on nas is at 94 percent",
            })
        );
        assert!(Call::monitor_line(&MonitorLine {
            id: String::new(),
            ..line.clone()
        })
        .is_err());
        assert!(Call::monitor_line(&MonitorLine {
            kind: "panic".into(),
            ..line.clone()
        })
        .is_err());
        assert!(Call::monitor_line(&MonitorLine {
            key: "nas disk".into(),
            ..line.clone()
        })
        .is_err());
        // The route's rule and this one are the same (`validate::monitor_key`), so a key the route
        // accepts is always a key this call sends: a dot segment and an uppercase key are refused.
        assert!(Call::monitor_line(&MonitorLine {
            key: ".".into(),
            ..line.clone()
        })
        .is_err());
        assert!(Call::monitor_line(&MonitorLine {
            key: "..".into(),
            ..line.clone()
        })
        .is_err());
        assert!(Call::monitor_line(&MonitorLine {
            key: "NAS-Disk".into(),
            ..line.clone()
        })
        .is_err());
        assert!(Call::monitor_line(&MonitorLine {
            source: String::new(),
            ..line.clone()
        })
        .is_err());
        assert!(Call::monitor_line(&MonitorLine {
            title: "   ".into(),
            ..line.clone()
        })
        .is_err());
        assert!(Call::monitor_line(&MonitorLine {
            text: "x".repeat(MAX_ALARM_TEXT_CHARS + 1),
            ..line.clone()
        })
        .is_err());
    }

    #[test]
    fn bitvavo_balance_is_one_get_with_no_input() {
        let c = client("http://h:1");
        let call = Call::bitvavo_balance();
        assert_eq!(call.method(), &Method::GET);
        assert_eq!(
            c.url(&call).as_str(),
            "http://h:1/api/secretary/bitvavo/balance"
        );
        assert_eq!(call.path(), "/api/secretary/bitvavo/balance");
        assert!(call.body().is_none(), "the balance tool takes nothing");
    }

    #[test]
    fn about_calls() {
        let c = client("http://h:1");
        let id = "af-0123456789abcdef";
        assert_eq!(
            c.url(&Call::about()).as_str(),
            "http://h:1/api/secretary/about"
        );
        let add = Call::about_add(json!({"text": "Lives in Aarhus", "category": "home"})).unwrap();
        assert_eq!(add.method(), &Method::POST);
        assert_eq!(c.url(&add).as_str(), "http://h:1/api/secretary/about");
        assert_eq!(add.body().unwrap()["category"], "home");
        let upd = Call::about_update(id, json!({"validUntil": ""})).unwrap();
        assert_eq!(upd.method(), &Method::PATCH);
        assert_eq!(
            c.url(&upd).as_str(),
            format!("http://h:1/api/secretary/about/{id}")
        );
        for (call, tail) in [
            (
                Call::about_end(id, json!({"reason": "moved"})).unwrap(),
                "end",
            ),
            (Call::about_retract(id, json!({})).unwrap(), "retract"),
        ] {
            assert_eq!(call.method(), &Method::POST);
            assert_eq!(
                c.url(&call).as_str(),
                format!("http://h:1/api/secretary/about/{id}/{tail}")
            );
        }
        for bad in [
            "af-0123456789ABCDEF",
            "af-0123456789abcde",
            "dc-012345abcdef",
            "../../x",
            "",
        ] {
            assert!(Call::about_update(bad, json!({})).is_err(), "{bad}");
            assert!(Call::about_end(bad, json!({})).is_err(), "{bad}");
            assert!(Call::about_retract(bad, json!({})).is_err(), "{bad}");
        }
        assert!(Call::about_add(json!([1, 2])).is_err());
        assert!(Call::about_add(json!({"text": "x".repeat(4097)})).is_err());
        assert!(Call::about_add(json!({"text": "x".repeat(4000)})).is_ok());
        assert!(Call::about_update(id, json!("nope")).is_err());
    }

    #[test]
    fn ops_calls() {
        let c = client("http://h:1");
        let rec = Call::ops_record(json!({"kind": "deploy", "project": "p1", "title": "x"}))
            .with_caller("mcp:claude");
        assert_eq!(rec.method(), &Method::POST);
        assert_eq!(c.url(&rec).as_str(), "http://h:1/api/secretary/ops/records");
        assert_eq!(rec.body().unwrap()["kind"], "deploy");
        assert_eq!(rec.caller.as_deref(), Some("mcp:claude"));
        assert_eq!(
            c.url(&Call::ops_ingest_status()).as_str(),
            "http://h:1/api/secretary/ops/ingest"
        );
        let run = Call::ops_ingest_run(false);
        assert_eq!(run.method(), &Method::POST);
        assert_eq!(run.body().unwrap()["cold"], false);

        assert_eq!(
            c.url(&Call::ops_record_get("0123456789abcdef").unwrap())
                .as_str(),
            "http://h:1/api/secretary/ops/records/0123456789abcdef"
        );
        for bad in [
            "0123456789ABCDEF",
            "0123456789abcde",
            "../../../../x/ab",
            "",
        ] {
            assert!(Call::ops_record_get(bad).is_err(), "{bad}");
        }

        let s = Call::ops_search(
            Some("go live"),
            Some("p1"),
            Some("deploy"),
            Some("2026-10-01"),
            None,
            Some(5),
        )
        .unwrap();
        assert_eq!(
            c.url(&s).as_str(),
            "http://h:1/api/secretary/ops/search?q=go+live&project=p1&kind=deploy&since=2026-10-01&limit=5"
        );
        let s = Call::ops_search(Some(" "), None, None, None, None, None).unwrap();
        assert_eq!(c.url(&s).as_str(), "http://h:1/api/secretary/ops/search");
        let long = "x".repeat(validate::MAX_OPS_QUERY_CHARS + 1);
        let at_max = "x".repeat(validate::MAX_OPS_QUERY_CHARS);
        assert!(Call::ops_search(Some(&at_max), None, None, None, None, Some(50)).is_ok());
        for (q, limit, field) in [
            (Some(long.as_str()), None, "q"),
            (None, Some(0), "limit"),
            (None, Some(51), "limit"),
        ] {
            match Call::ops_search(q, None, None, None, None, limit) {
                Err(Error::Invalid { field: f, .. }) => assert_eq!(f, field),
                other => panic!("{other:?}"),
            }
        }
        assert!(Call::ops_search(None, Some(&"p".repeat(65)), None, None, None, None).is_err());
    }

    #[test]
    fn callers_block_reject_allow_calls() {
        let c = client("http://h:1");
        assert_eq!(
            c.url(&Call::callers_directory_block(Some("0.6"), Some("0.25")).unwrap())
                .as_str(),
            "http://h:1/api/secretary/callers/directory?block=1&spam=0.6&pickup=0.25"
        );
        assert_eq!(
            c.url(&Call::callers_directory_block(None, None).unwrap())
                .as_str(),
            "http://h:1/api/secretary/callers/directory?block=1"
        );
        for bad in ["1.5", "-0.1", "NaN", "x", "0.600000001"] {
            assert!(
                Call::callers_directory_block(Some(bad), None).is_err(),
                "{bad}"
            );
        }
        assert!(Call::callers_rejected(
            json!({"number": "+4570405220", "line": "l", "source": "android"})
        )
        .is_ok());
        assert!(Call::callers_rejected(json!([1])).is_err());
        assert!(Call::callers_rejected(json!({"line": "x".repeat(5000)})).is_err());
        assert!(Call::callers_allow(json!({"number": "+4570405205"})).is_ok());
        for bad in [
            json!({}),
            json!({"number": ""}),
            json!({"number": "1", "x": 1}),
            json!({"number": 5}),
        ] {
            assert!(Call::callers_allow(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn callers_calls() {
        let c = client("http://h:1");
        let s =
            Call::callers_screen(json!({"numbers": ["+45 70 40 52 05"], "lang": "da"})).unwrap();
        assert_eq!(
            c.url(&s).as_str(),
            "http://h:1/api/secretary/callers/screen"
        );
        assert_eq!(
            c.url(&Call::callers_directory()).as_str(),
            "http://h:1/api/secretary/callers/directory"
        );
        for bad in [
            json!([]),
            json!({}),
            json!({"numbers": []}),
            json!({"numbers": "+4570405205"}),
            json!({"numbers": [1]}),
            json!({"numbers": [" "]}),
            json!({"numbers": ["1".repeat(41)]}),
            json!({"numbers": vec!["1"; 21]}),
            json!({"numbers": ["1"], "context": {"contact": "x".repeat(9000)}}),
        ] {
            assert!(Call::callers_screen(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn parcels_calls() {
        let c = client("http://h:1");
        assert_eq!(
            c.url(&Call::parcels_list()).as_str(),
            "http://h:1/api/secretary/parcels"
        );
        let a = Call::parcels_add(
            json!({"number": "3UW1S8IAAKA23", "carrier": "poste-italiane", "label": "Shoes"}),
        )
        .unwrap();
        assert_eq!(
            (a.method.as_str(), c.url(&a).as_str()),
            ("POST", "http://h:1/api/secretary/parcels")
        );
        assert!(Call::parcels_add(json!({"number": "ABCD"})).is_ok());
        for bad in [
            json!([]),
            json!({}),
            json!({"number": "abc"}),
            json!({"number": " ab  "}),
            json!({"number": "1".repeat(81)}),
            json!({"number": 12345}),
            json!({"number": "ABCD", "extra": 1}),
            json!({"number": "ABCD", "label": "x".repeat(81)}),
            json!({"number": "ABCD", "label": 5}),
            json!({"number": "ABCD", "carrier": "c".repeat(41)}),
        ] {
            assert!(Call::parcels_add(bad.clone()).is_err(), "{bad}");
        }
        let id = "pc-1a2b3c4d";
        assert_eq!(
            c.url(&Call::parcels_get(id).unwrap()).as_str(),
            "http://h:1/api/secretary/parcels/pc-1a2b3c4d"
        );
        let r = Call::parcels_refresh(id).unwrap();
        assert_eq!(
            (r.method.as_str(), c.url(&r).as_str()),
            (
                "POST",
                "http://h:1/api/secretary/parcels/pc-1a2b3c4d/refresh"
            )
        );
        let d = Call::parcels_remove(id).unwrap();
        assert_eq!(
            (d.method.as_str(), c.url(&d).as_str()),
            ("DELETE", "http://h:1/api/secretary/parcels/pc-1a2b3c4d")
        );
        let p = Call::parcels_rename(id, json!({"label": null})).unwrap();
        assert_eq!(p.method.as_str(), "PATCH");
        assert!(Call::parcels_rename(id, json!({"label": "Headphones"})).is_ok());
        for bad in [
            json!({}),
            json!({"label": 1}),
            json!({"label": "x".repeat(81)}),
            json!({"label": "a", "number": "b"}),
            json!("x"),
        ] {
            assert!(Call::parcels_rename(id, bad.clone()).is_err(), "{bad}");
        }
        for bad in [
            "",
            "pc-1",
            "pc-1A2B3C4D",
            "pc-1a2b3c4dd",
            "fl-1a2b3c4d",
            "../x",
            "pc-1a2b3c4g",
        ] {
            assert!(Call::parcels_get(bad).is_err(), "{bad}");
            assert!(Call::parcels_refresh(bad).is_err(), "{bad}");
            assert!(Call::parcels_remove(bad).is_err(), "{bad}");
            assert!(
                Call::parcels_rename(bad, json!({"label": null})).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn au_calls() {
        let c = client("http://h:1");
        assert_eq!(
            c.url(&Call::au_health()).as_str(),
            "http://h:1/api/secretary/au/health"
        );
        let p = Call::au_people(Some(" Jens Hansen "), Some("da")).unwrap();
        assert!(p.bare);
        assert_eq!(
            c.url(&p).as_str(),
            "http://h:1/api/secretary/au/people?q=Jens+Hansen&lang=da"
        );
        assert!(Call::au_people(Some(&"é".repeat(200)), None).is_ok());
        for (q, lang) in [
            (None, None),
            (Some(" "), None),
            (Some("a\nb"), None),
            (Some(&*"x".repeat(201)), None),
            (Some("x"), Some("it")),
        ] {
            assert!(Call::au_people(q, lang).is_err(), "{q:?} {lang:?}");
        }
        assert_eq!(
            c.url(&Call::au_buildings(Some("1532")).unwrap()).as_str(),
            "http://h:1/api/secretary/au/buildings?q=1532"
        );
        assert!(Call::au_buildings(None).is_err());

        let m = Call::au_map(Some("1532"), None, None, Some("17")).unwrap();
        assert!(!m.bare);
        assert_eq!(
            c.url(&m).as_str(),
            "http://h:1/api/secretary/au/map.png?building=1532&z=17"
        );
        let m = Call::au_map(None, Some("56.1697"), Some("10.2039"), None).unwrap();
        assert_eq!(
            c.url(&m).as_str(),
            "http://h:1/api/secretary/au/map.png?lat=56.1697&lng=10.2039"
        );
        for (b, lat, lng, z) in [
            (None, None, None, None),
            (Some("1532"), Some("56"), Some("10"), None),
            (None, Some("56"), None, None),
            (Some("../x"), None, None, None),
            (Some("1234567"), None, None, None),
            (Some(""), None, None, None),
            (Some("1532"), None, None, Some("13")),
            (Some("1532"), None, None, Some("19")),
            (None, Some("53.9"), Some("10"), None),
            (None, Some("56"), Some("16.1"), None),
            (None, Some("NaN"), Some("10"), None),
            (None, Some("5e1"), Some("10"), None),
        ] {
            assert!(
                Call::au_map(b, lat, lng, z).is_err(),
                "{b:?} {lat:?} {lng:?} {z:?}"
            );
        }
    }

    #[test]
    fn deals_map_radius_is_500_to_15000() {
        assert!(Call::deals_map(None).is_ok());
        assert!(Call::deals_map(Some(validate::DEALS_RADIUS_MIN)).is_ok());
        assert!(Call::deals_map(Some(validate::DEALS_RADIUS_MAX)).is_ok());
        for bad in [
            Some(validate::DEALS_RADIUS_MIN - 1),
            Some(validate::DEALS_RADIUS_MAX + 1),
            Some(0),
            Some(u32::MAX),
        ] {
            match Call::deals_map(bad) {
                Err(Error::Invalid { field, message }) => {
                    assert_eq!(field, "radiusM");
                    assert!(message.contains("500..=15000"), "{message}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn validation_happens_before_sending() {
        assert!(Call::job("../admin").is_err());
        assert!(Call::chat(&ChatRequest {
            message: " ".into(),
            session_id: None,
            client_message_id: None,
            channel: None,
            device: None,
            device_name: None,
            reply_to: None,
            voice_meta: None,
            source: None,
            conversation: None,
        })
        .is_err());
        assert!(Call::agenda(&AgendaQuery {
            date: Some("tomorrow".into()),
            refresh: None
        })
        .is_err());
        assert!(Call::create_reminder(&CreateReminder::Explicit {
            text: "x".into(),
            due_at: "soon".into()
        })
        .is_err());
        assert!(Call::shopping_add(json!("milk")).is_err());
        let chat = |channel: &str| {
            Call::chat(&ChatRequest {
                message: "hi".into(),
                session_id: None,
                client_message_id: None,
                channel: Some(channel.into()),
                device: None,
                device_name: None,
                reply_to: None,
                voice_meta: None,
                source: None,
                conversation: None,
            })
        };
        assert!(chat("ios").is_ok());
        assert!(chat("telegram").is_err());
        let reply = |id: &str| {
            Call::chat(&ChatRequest {
                message: "hi".into(),
                session_id: None,
                client_message_id: None,
                channel: None,
                device: None,
                device_name: None,
                reply_to: Some(id.into()),
                voice_meta: None,
                source: None,
                conversation: None,
            })
        };
        assert_eq!(
            reply("01K83ZK4Q6X1V9W2D3E4F5G6H7").unwrap().body().unwrap()["replyTo"],
            "01K83ZK4Q6X1V9W2D3E4F5G6H7"
        );
        assert!(reply("tl_2-x").is_ok());
        for bad in ["", "a/b", "a.b", &"x".repeat(65)] {
            assert!(reply(bad).is_err(), "{bad}");
        }
        let tq = |before: Option<&str>, limit: Option<&str>| TimelineQuery {
            before: before.map(str::to_owned),
            limit: limit.map(str::to_owned),
            ..Default::default()
        };
        assert!(Call::timeline(&tq(Some("a/b"), None)).is_err());
        assert!(Call::timeline(&tq(None, Some("0"))).is_err());
        assert!(Call::timeline(&tq(None, Some("201"))).is_err());
        assert!(Call::shopping_add(json!({"rawName": "latte"})).is_ok());
        assert_eq!(
            Call::chat(&ChatRequest {
                message: "hi".into(),
                session_id: None,
                client_message_id: None,
                channel: None,
                device: None,
                device_name: None,
                reply_to: None,
                voice_meta: None,
                source: None,
                conversation: None,
            })
            .unwrap()
            .timeout_class(),
            TimeoutClass::Chat
        );
    }

    #[test]
    fn shopping_item_objects() {
        const U1: &str = "6f1c2a3b-4d5e-4f60-8a7b-9c0d1e2f3a4b";
        let batch = |body: Value| -> Result<Call> {
            let b: OpsBatch =
                serde_json::from_value(body).map_err(|e| Error::Decode(e.to_string()))?;
            Call::shopping_ops("default", &b)
        };
        let call = batch(json!({"lang": "da", "ops": [
            {"opId": U1, "type": "add", "itemId": "milk", "text": "mælk"},
        ]}))
        .unwrap();
        let body = call.body().unwrap();
        assert_eq!(body["lang"], "da");
        assert_eq!(body["ops"][0]["itemId"], "milk");
        assert_eq!(body["ops"][0]["text"], "mælk");
        let edit = batch(json!({"ops": [{"opId": U1, "type": "edit_item", "itemId": "u_01JB8Z6Q3W4E5R6T7Y8U9I0P1A",
            "names": {"en": "Dish soap"}, "section": "household", "icon": "🧴"}]}))
        .unwrap();
        assert_eq!(edit.body().unwrap()["ops"][0]["names"]["en"], "Dish soap");
        assert!(batch(
            json!({"ops": [{"opId": U1, "type": "edit_item", "itemId": "u_1", "icon": ""}]})
        )
        .is_ok());
        let bad = |body: Value| match batch(body) {
            Err(Error::Invalid { message, field }) => format!("{field}: {message}"),
            other => panic!("{other:?}"),
        };
        assert!(
            bad(json!({"lang": "fr", "ops": [{"opId": U1, "type": "add", "text": "x"}]}))
                .starts_with("lang")
        );
        assert!(
            bad(json!({"ops": [{"opId": U1, "type": "edit_item", "itemId": "u_1"}]}))
                .contains("names, section or icon")
        );
        assert!(bad(json!({"ops": [{"opId": U1, "type": "edit_item", "itemId": "u_1", "names": {"fr": "x"}}]})).contains("names"));
        assert!(bad(
            json!({"ops": [{"opId": U1, "type": "edit_item", "itemId": "u_1", "icon": "soap"}]})
        )
        .contains("icon"));
        assert!(
            bad(json!({"ops": [{"opId": U1, "type": "add", "itemId": "../x"}]})).contains("itemId")
        );

        let list = Call::shopping_list("default")
            .unwrap()
            .with_lang(Some("en"))
            .unwrap();
        assert_eq!(list.path(), "/api/secretary/shopping/lists/default");
        assert!(Call::shopping().with_lang(Some("xx")).is_err());
        assert_eq!(
            Call::shopping_items().path(),
            "/api/secretary/shopping/items"
        );
    }

    #[test]
    fn voice_learn_calls_and_voice_meta() {
        let sig = |c: &Call| format!("{} {}", c.method(), c.path());
        let list = Call::voice_learn_list();
        assert_eq!(sig(&list), "GET /api/secretary/voice-learn");
        let add = Call::voice_learn_create(json!({"word": "Skibigårdsvej", "lang": "da"})).unwrap();
        assert_eq!(sig(&add), "POST /api/secretary/voice-learn");
        assert_eq!(add.body().unwrap()["word"], "Skibigårdsvej");
        let edit = Call::voice_learn_update("vl_01-a", json!({"meaning": "home"})).unwrap();
        assert_eq!(sig(&edit), "PATCH /api/secretary/voice-learn/vl_01-a");
        let del = Call::voice_learn_delete("vl_01-a").unwrap();
        assert_eq!(sig(&del), "DELETE /api/secretary/voice-learn/vl_01-a");
        let sug = Call::voice_learn_suggest("ciao skibi gard vai", "ciao Skibigårdsvej").unwrap();
        assert_eq!(sig(&sug), "POST /api/secretary/voice-learn/suggest");
        assert_eq!(sug.body().unwrap()["corrected"], "ciao Skibigårdsvej");
        // ids cannot walk the path; bodies are objects of bounded size
        for bad in ["", "a/b", "..", "a b"] {
            assert!(Call::voice_learn_delete(bad).is_err(), "{bad:?}");
            assert!(Call::voice_learn_update(bad, json!({})).is_err(), "{bad:?}");
        }
        assert!(Call::voice_learn_create(json!(["x"])).is_err());
        assert!(
            Call::voice_learn_create(json!({"word": "x".repeat(MAX_VOICE_LEARN_BYTES)})).is_err()
        );
        assert!(Call::voice_learn_suggest(" ", "x").is_err());
        assert!(Call::voice_learn_suggest("x", "").is_err());

        // `voice` is a chat channel for the server's own pipeline; voiceMeta is a bounded object
        let chat = |meta: Option<Value>| {
            Call::chat(&ChatRequest {
                message: "hi".into(),
                channel: Some("voice".into()),
                voice_meta: meta,
                ..Default::default()
            })
        };
        let ok = chat(Some(json!({"turnId": "voice-1-ab", "sttMs": 80}))).unwrap();
        assert_eq!(ok.body().unwrap()["channel"], "voice");
        assert_eq!(ok.body().unwrap()["voiceMeta"]["sttMs"], 80);
        assert!(chat(None)
            .unwrap()
            .body()
            .unwrap()
            .get("voiceMeta")
            .is_none());
        assert!(chat(Some(json!("x"))).is_err());
        assert!(chat(Some(json!({"x": "y".repeat(MAX_VOICE_META_BYTES)}))).is_err());
    }

    #[test]
    fn shopping_ops_validation() {
        const U1: &str = "6f1c2a3b-4d5e-4f60-8a7b-9c0d1e2f3a4b";
        const U2: &str = "7f1c2a3b-4d5e-4f60-8a7b-9c0d1e2f3a4b";
        let batch = |ops: Value| -> Result<Call> {
            let b: OpsBatch = serde_json::from_value(json!({"expectedRevision": 4, "ops": ops}))
                .map_err(|e| Error::Decode(e.to_string()))?;
            Call::shopping_ops("default", &b)
        };
        let call = batch(json!([
            {"opId": U1, "type": "add", "catalogId": "banana", "name": "Banane", "spec": "6",
             "quantity": 1.5, "unit": "kg", "section": "produce", "smuggled": true},
            {"opId": U2, "type": "purchase", "itemId": "i-1"},
        ]))
        .unwrap();
        assert_eq!(call.path(), "/api/secretary/shopping/lists/default/ops");
        let body = call.body().unwrap();
        assert_eq!(body["expectedRevision"], 4);
        assert_eq!(body["ops"][0]["type"], "add");
        assert_eq!(body["ops"][0]["quantity"], 1.5);
        assert!(
            body["ops"][0].get("smuggled").is_none(),
            "unknown op fields dropped"
        );
        assert_eq!(
            body["ops"][1],
            json!({"type": "purchase", "opId": U2, "itemId": "i-1"})
        );

        let bad = |ops: Value| match batch(ops) {
            Err(Error::Invalid { message, .. }) => message,
            Err(Error::Decode(m)) => format!("decode: {m}"),
            other => panic!("{other:?}"),
        };
        assert!(bad(json!([])).contains("1..=200"));
        assert!(bad(json!([{"opId": "nope", "type": "remove", "itemId": "x"}])).contains("opId"));
        assert!(bad(json!([{"opId": U1, "type": "explode"}])).starts_with("decode"));
        assert!(bad(json!([{"opId": U1, "type": "add"}])).contains("itemId or text"));
        assert!(
            bad(json!([{"opId": U1, "type": "add", "name": "x".repeat(201)}])).contains("name")
        );
        assert!(
            bad(json!([{"opId": U1, "type": "set_quantity", "itemId": "i", "quantity": -1}]))
                .contains("quantity")
        );
        assert!(
            bad(json!([{"opId": U1, "type": "move", "itemId": "i", "toListId": "../x"}]))
                .contains("toListId")
        );
        assert!(bad(json!([
            {"opId": U1, "type": "clear_recent"},
            {"opId": U1, "type": "clear_recent"}
        ]))
        .contains("[1].opId: repeated"));
        let many: Vec<Value> = (0..201)
            .map(|i| json!({"opId": format!("6f1c2a3b-4d5e-4f60-8a7b-{i:012}"), "type": "clear_recent"}))
            .collect();
        assert!(bad(Value::Array(many)).contains("1..=200"));
        // clearing values is allowed
        assert!(batch(json!([
            {"opId": U1, "type": "set_spec", "itemId": "i", "spec": null},
            {"opId": U2, "type": "set_quantity", "itemId": "i", "quantity": null}
        ]))
        .is_ok());

        assert!(Call::shopping_list_create(&CreateList {
            name: "Casa".into(),
            theme: Some("pool".into())
        })
        .is_err());
        assert!(Call::shopping_list_update("default", &UpdateList::default()).is_err());
        assert!(Call::shopping_list("a/b").is_err());
    }

    #[test]
    fn shopping_ops_via() {
        const U1: &str = "6f1c2a3b-4d5e-4f60-8a7b-9c0d1e2f3a4b";
        let batch = |extra: Value| -> Result<Call> {
            let mut v = json!({"ops": [{"opId": U1, "type": "add", "name": "latte"}]});
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let b: OpsBatch =
                serde_json::from_value(v).map_err(|e| Error::Decode(e.to_string()))?;
            Call::shopping_ops("default", &b)
        };
        let body = batch(json!({"via": "mcp"}))
            .unwrap()
            .body()
            .unwrap()
            .clone();
        assert_eq!(body["via"], "mcp");
        let body = batch(json!({})).unwrap().body().unwrap().clone();
        assert!(body.get("via").is_none(), "absent via stays absent: {body}");
        match batch(json!({"via": "web"})) {
            Err(Error::Invalid { field, .. }) => assert_eq!(field, "via"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn device_bridge_validation() {
        let ev = |kind: &str, data: Value| json!({"id": "ev-1", "ts": 1_761_048_000_000_i64, "type": kind, "source": "ios", "data": data});
        let batch = |events: Value| -> Result<Call> {
            let b: DeviceEvents = serde_json::from_value(json!({"events": events}))
                .map_err(|e| Error::Decode(e.to_string()))?;
            Call::device_events(&b)
        };
        assert!(batch(json!([ev("web_visit", json!({"domain": "example.com"}))])).is_ok());
        assert!(batch(json!([])).is_err());
        assert!(batch(json!([ev("keylogger", json!({}))])).is_err());
        assert!(batch(json!([ev("workout", json!([1]))])).is_err());
        assert!(batch(json!([ev("workout", json!({"x": "y".repeat(8200)}))])).is_err());
        let too_many: Vec<Value> = (0..501).map(|_| ev("app_open", json!({}))).collect();
        assert!(batch(Value::Array(too_many)).is_err());
        let iso =
            json!([{"id": "a", "ts": "2026-10-21T10:00:00Z", "type": "app_open", "source": "mac"}]);
        assert!(batch(iso).is_ok(), "data defaults to {{}}");
        match batch(json!([{"id": "a", "ts": "yesterday", "type": "app_open", "source": "ios"}])) {
            Err(Error::Invalid { field, message }) => {
                assert_eq!(field, "events");
                assert!(message.starts_with("[0].ts:"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        // the device is set by the server only
        let b: DeviceEvents =
            serde_json::from_value(json!({"events": [], "device": {"id": "spoof", "name": "x"}}))
                .unwrap();
        assert!(b.device.is_none());

        let res = |v: Value| Call::command_result("cmd-1", &serde_json::from_value(v).unwrap());
        let call = res(json!({"ok": true, "deviceObjectId": "ABC:123"})).unwrap();
        assert_eq!(call.path(), "/api/secretary/device/commands/cmd-1/result");
        assert!(res(json!({"ok": false, "error": "x".repeat(501)})).is_err());
        assert!(Call::command_result(
            "../x",
            &CommandResult {
                ok: true,
                error: None,
                device_object_id: None,
                device: None
            }
        )
        .is_err());

        let state = |v: Value| Call::device_state(&serde_json::from_value(v).unwrap());
        assert!(state(json!({"alarms": [{"id": "a1", "time": "07:00"}], "focus": "work"})).is_ok());
        assert!(state(json!({"alarms": ["07:00"]})).is_err());
        assert!(state(json!({"focus": 3})).is_err());
    }

    #[test]
    fn juno_calls() {
        let device = DeviceRef {
            id: "dev-1".into(),
            name: "Juno".into(),
        };
        let next = Call::juno_next(&device, 25).unwrap();
        assert_eq!(next.method(), &Method::POST);
        assert_eq!(next.path(), "/api/secretary/device/juno/next");
        assert_eq!(
            next.body().unwrap(),
            &json!({"device": {"id": "dev-1", "name": "Juno"}, "waitSecs": 25})
        );
        assert!(Call::juno_next(&device, 0).is_ok());
        match Call::juno_next(&device, 26) {
            Err(Error::Invalid { field, .. }) => assert_eq!(field, "wait"),
            other => panic!("{other:?}"),
        }

        let res = Call::juno_result(&device, "call-1", true, Some(json!({"a": 1})), None).unwrap();
        assert_eq!(res.path(), "/api/secretary/device/juno/result");
        assert_eq!(
            res.body().unwrap(),
            &json!({"device": {"id": "dev-1", "name": "Juno"}, "id": "call-1", "ok": true, "result": {"a": 1}})
        );
        let res = Call::juno_result(&device, "call-1", false, None, Some("boom".into())).unwrap();
        let body = res.body().unwrap();
        assert_eq!(body["error"], "boom");
        assert!(body.get("result").is_none());
        for bad in ["", "a/b", "a.b", &"x".repeat(65)] {
            assert!(
                Call::juno_result(&device, bad, true, None, None).is_err(),
                "{bad}"
            );
        }
        // A refusal carrying a whole screen tree is cut, not refused: the waiting call must get it.
        let long =
            Call::juno_result(&device, "call-1", false, None, Some("é".repeat(9000))).unwrap();
        assert_eq!(
            long.body().unwrap()["error"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            2000
        );
        assert!(Call::juno_result(&device, "call-1", false, None, Some("e".repeat(2000))).is_ok());
        assert!(
            Call::juno_result(&device, "call-1", false, None, Some("bad\u{0}".into())).is_err()
        );
        let ev = Call::juno_events(&device, vec![json!({"seq": 1})], 2).unwrap();
        assert_eq!(ev.method(), &Method::POST);
        assert_eq!(ev.path(), "/api/secretary/device/juno/events");
        assert_eq!(
            ev.body().unwrap(),
            &json!({"device": {"id": "dev-1", "name": "Juno"}, "events": [{"seq": 1}], "lost": 2})
        );
        match Call::juno_events(&device, vec![json!({}); 65], 0) {
            Err(Error::Invalid { field, .. }) => assert_eq!(field, "events"),
            other => panic!("{other:?}"),
        }
        let shot = Call::juno_screenshot("Ab9_x-1.png").unwrap();
        assert_eq!(shot.method(), &Method::GET);
        assert_eq!(shot.path(), "/api/secretary/juno/screenshots/Ab9_x-1.png");
        for bad in ["x", ".png", "a.b.png", "../x.png", "x.jpg"] {
            assert!(Call::juno_screenshot(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn envelope_decoding() {
        let v: Value = decode_response(200, br#"{"ok":true,"data":{"a":1}}"#).unwrap();
        assert_eq!(v, json!({"a": 1}));
        let v: Value = decode_response(200, br#"{"ok":true}"#).unwrap();
        assert_eq!(v, Value::Null);
        match decode_response::<Value>(404, br#"{"ok":false,"error":"not_found"}"#) {
            Err(Error::Api { status, code, .. }) => {
                assert_eq!((status, code.as_str()), (404, "not_found"))
            }
            other => panic!("{other:?}"),
        }
        match decode_response::<Value>(500, b"<html>") {
            Err(Error::Api { status, code, .. }) => {
                assert_eq!((status, code.as_str()), (500, "http_500"))
            }
            other => panic!("{other:?}"),
        }
        match decode_response::<Value>(200, br#"{"ok":false,"error":"busy"}"#) {
            Err(Error::Api { status, code, .. }) => {
                assert_eq!((status, code.as_str()), (502, "busy"))
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            decode_response::<Value>(200, b"nope"),
            Err(Error::Decode(_))
        ));
    }

    #[test]
    fn an_error_body_that_nests_its_code_still_carries_lucinas_code() {
        match decode_response::<Value>(
            404,
            br#"{"ok":false,"error":{"code":"not_found","message":"no such parcel"}}"#,
        ) {
            Err(Error::Api {
                status,
                code,
                message,
            }) => assert_eq!(
                (status, code.as_str(), message.as_deref()),
                (404, "not_found", Some("no such parcel"))
            ),
            other => panic!("{other:?}"),
        }
        for body in [
            br#"{"ok":false,"error":{}}"#.as_slice(),
            br#"{"ok":false,"error":""}"#.as_slice(),
            br#"{"ok":false}"#.as_slice(),
        ] {
            match decode_response::<Value>(404, body) {
                Err(Error::Api { code, .. }) => assert_eq!(code, "http_404", "{body:?}"),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn debug_redacts_token() {
        let c = LucinaClient::new("http://h", "supersecret", Timeouts::default()).unwrap();
        assert!(!format!("{c:?}").contains("supersecret"));
    }

    #[test]
    fn reach_calls_are_validated_and_routed() {
        let c = Call::reach_threads(Some("claude"), Some("open"), Some("20")).unwrap();
        assert_eq!(c.segments, vec!["reach".to_owned(), "threads".to_owned()],);
        assert_eq!(
            c.query,
            vec![
                ("to", "claude".to_owned()),
                ("status", "open".to_owned()),
                ("limit", "20".to_owned())
            ]
        );
        assert!(Call::reach_threads(None, None, None)
            .unwrap()
            .query
            .is_empty());
        assert!(Call::reach_threads(Some(" "), Some(""), None)
            .unwrap()
            .query
            .is_empty());
        for status in ["open", "all", "answered", "failed", "queued", "sent"] {
            assert!(
                Call::reach_threads(None, Some(status), None).is_ok(),
                "{status}"
            );
        }
        assert!(Call::reach_threads(Some("owner"), None, None).is_err());
        assert!(Call::reach_threads(None, Some("pending"), None).is_err());
        assert!(Call::reach_threads(None, None, Some("0")).is_err());
        assert!(Call::reach_threads(None, None, Some("101")).is_err());
        assert!(Call::reach_threads(None, None, Some("5; drop")).is_err());

        let t = Call::reach_thread("rt-0123456789ab").unwrap();
        assert_eq!(t.method, Method::GET);
        assert_eq!(t.segments.last().unwrap(), "rt-0123456789ab");
        for bad in [
            "rt-0123456789AB",
            "rt-0123456789a",
            "dc-0123456789ab",
            "rt-0123456789abc",
            "../../ops/search",
            "",
        ] {
            assert!(Call::reach_thread(bad).is_err(), "{bad}");
            assert!(Call::reach_reply(bad, None, "ok").is_err(), "{bad}");
        }

        let r = Call::reach_reply("rt-0123456789ab", Some(" coordinator "), "  Fixed.  ").unwrap();
        assert_eq!(r.method, Method::POST);
        assert_eq!(r.segments.last().unwrap(), "reply");
        assert_eq!(
            r.body.unwrap(),
            serde_json::json!({"from": "coordinator", "text": "Fixed."})
        );
        let r = Call::reach_reply("rt-0123456789ab", None, "Fixed.").unwrap();
        assert_eq!(r.body.unwrap(), serde_json::json!({"text": "Fixed."}));
        assert!(Call::reach_reply("rt-0123456789ab", None, "   ").is_err());
        assert!(Call::reach_reply("rt-0123456789ab", None, &"x".repeat(8000)).is_ok());
        assert!(Call::reach_reply("rt-0123456789ab", None, &"x".repeat(8001)).is_err());
        assert!(Call::reach_reply("rt-0123456789ab", None, &"é".repeat(8000)).is_ok());
        assert!(Call::reach_reply("rt-0123456789ab", None, "a\u{7}b").is_err());
        assert!(Call::reach_reply("rt-0123456789ab", Some("two\nlines"), "ok").is_err());
        assert!(Call::reach_reply("rt-0123456789ab", Some(&"f".repeat(121)), "ok").is_err());
    }

    #[test]
    fn decisions_list_takes_every_status_lucina_has() {
        // The web's Decisions page asks for all four; one refused status failed the whole page.
        for status in ["pending", "decided", "expired", "withdrawn"] {
            let call = Call::decisions(Some(status), Some("20")).unwrap();
            assert!(
                call.query.contains(&("status", status.to_owned())),
                "{status}"
            );
        }
        assert!(Call::decisions(Some("all"), None).is_err());
        assert!(Call::decisions(None, Some("101")).is_err());
    }

    #[test]
    fn mail_list_carries_the_folder_and_the_seen_uid() {
        let plain = Call::mail_list(20, Some("ada@example.com")).unwrap();
        assert_eq!(plain.path(), "/api/secretary/mail/list");
        assert_eq!(
            plain.body(),
            Some(&json!({"count": 20, "account": "ada@example.com"}))
        );
        let junk = Call::mail_list_in(20, None, Some(" Junk "), Some(41)).unwrap();
        assert_eq!(
            junk.body(),
            Some(&json!({"count": 20, "folder": "Junk", "since_uid": 41}))
        );
        assert!(Call::mail_list_in(20, None, Some("junk; rm -rf /"), None).is_err());
        assert!(Call::mail_list_in(0, None, None, None).is_err());
        assert!(Call::mail_list_in(51, None, None, None).is_err());
    }

    #[test]
    fn mail_read_names_the_folder_and_the_desk_needs_nothing() {
        let read = Call::mail_read_in(7, Some("ada"), Some("Sent Items")).unwrap();
        assert_eq!(read.path(), "/api/secretary/mail/read");
        assert_eq!(
            read.body(),
            Some(&json!({"uid": 7, "account": "ada", "folder": "Sent Items"}))
        );
        assert_eq!(
            Call::mail_read(7, None).unwrap().body(),
            Some(&json!({"uid": 7}))
        );
        assert!(Call::mail_read(0, None).is_err());
        assert!(Call::mail_read_in(7, None, Some("../etc")).is_err());
        // A Microsoft Graph id of an Outlook or university mailbox goes as `id`.
        let graph = Call::mail_read_id(
            "AAMkADJkZDQyLWM0MzQtNDM1Yy0hMDAwLTY3NTlmNmM0MzQy=",
            Some("au810677"),
            Some(" Sent Items "),
        )
        .unwrap();
        assert_eq!(graph.path(), "/api/secretary/mail/read");
        assert_eq!(
            graph.body(),
            Some(&json!({
                "id": "AAMkADJkZDQyLWM0MzQtNDM1Yy0hMDAwLTY3NTlmNmM0MzQy=",
                "account": "au810677",
                "folder": "Sent Items",
            }))
        );
        // A numeric id is a uid, so an older Lucina is asked the old question.
        assert_eq!(
            Call::mail_read_id(" 43620 ", None, None).unwrap().body(),
            Some(&json!({"uid": 43620}))
        );
        assert!(Call::mail_read_id("", None, None).is_err());
        assert!(Call::mail_read_id("0", None, None).is_err());
        assert!(Call::mail_read_id("two words", None, None).is_err());
        assert!(Call::mail_read_id("7\nread ada", None, None).is_err());
        assert!(Call::mail_read_id("AAMk1", None, Some("../etc")).is_err());
        let folders = Call::mail_folders(None).unwrap();
        assert_eq!(folders.path(), "/api/secretary/mail/folders");
        assert_eq!(folders.body(), Some(&json!({})));
        assert_eq!(
            Call::mail_folders(Some("ada")).unwrap().body(),
            Some(&json!({"account": "ada"}))
        );
        let entities = Call::mail_entities();
        assert_eq!(entities.path(), "/api/secretary/mail/entities");
        assert_eq!(entities.body(), Some(&json!({})));
    }

    #[test]
    fn a_registration_goes_to_the_register_routes() {
        let protocols = Call::mail_protocols();
        assert_eq!(protocols.method(), &Method::POST);
        assert_eq!(protocols.path(), "/api/secretary/mail/protocols");
        assert_eq!(protocols.body(), Some(&json!({})));

        let start = Call::mail_register_start(" gmail ", " ada@example.com ").unwrap();
        assert_eq!(start.path(), "/api/secretary/mail/register/start");
        assert_eq!(
            start.body(),
            Some(&json!({"protocol": "gmail", "email": "ada@example.com"}))
        );
        for bad in [
            Call::mail_register_start("", "ada@example.com"),
            Call::mail_register_start("gmail; id", "ada@example.com"),
            Call::mail_register_start("GMAIL", "ada@example.com"),
            Call::mail_register_start("gmail", "ada example.com"),
            Call::mail_register_start("gmail", "ada"),
        ] {
            assert!(bad.is_err());
        }

        let finish = Call::mail_register_finish(" reg-7 ").unwrap();
        assert_eq!(finish.path(), "/api/secretary/mail/register/finish");
        assert_eq!(finish.body(), Some(&json!({"registration_id": "reg-7"})));
        assert!(Call::mail_register_finish("reg 7").is_err());
        assert!(Call::mail_register_finish("").is_err());

        let body = json!({
            "protocol": "imap",
            "email": "ada@example.com",
            "secret": "aaaa-bbbb-cccc-dddd",
            "imap_host": "imap.example.com",
            "imap_port": 993,
        });
        let account = Call::mail_register_account(body.clone()).unwrap();
        assert_eq!(account.path(), "/api/secretary/mail/register/account");
        assert_eq!(account.body(), Some(&body));
        // The secret is a body field: it is not in the path and not in `Debug`.
        assert!(!account.path().contains("aaaa"));
        assert!(!format!("{account:?}").contains("aaaa"));
        for bad in [
            json!({"email": "a@b.co", "secret": "x"}),
            json!({"protocol": "imap", "email": "a@b.co"}),
            json!({"protocol": "imap", "email": "a@b.co", "secret": ""}),
            json!({"protocol": "imap", "email": "a@b.co", "secret": "a\nb"}),
            json!({"protocol": "imap; reboot", "email": "a@b.co", "secret": "x"}),
            json!({"protocol": "imap", "email": "a@b@example.com", "secret": "x"}),
            json!({"protocol": "imap", "email": "a@b.co", "secret": &"x".repeat(validate::MAX_SECRET_CHARS + 1)}),
        ] {
            assert!(Call::mail_register_account(bad.clone()).is_err(), "{bad}");
        }
    }

    /// LS-C019: the direct browser on her PC (`tetris`) is one POST carrying the
    /// caller's own body — no sandbox, no Cua space, no shell.
    #[test]
    fn the_browser_on_her_pc_is_one_post() {
        let c = client("http://h:1");
        let body = json!({"action": "navigate", "url": "https://example.com"});
        let call = Call::computer_browser(body.clone());
        assert_eq!(call.method(), &Method::POST);
        assert_eq!(call.path(), "/api/secretary/computer/browser");
        assert_eq!(
            c.url(&call).as_str(),
            "http://h:1/api/secretary/computer/browser"
        );
        assert_eq!(call.body(), Some(&body));
        assert!(!call.path().contains("call"), "not a sandbox call");
        let look = Call::computer_browser(json!({"action": "status"}));
        assert_eq!(look.body(), Some(&json!({"action": "status"})));
    }

    #[test]
    fn a_tile_save_and_an_activate_are_their_own_calls() {
        let body = json!({"request": "sr-0123456789ab", "fields": [
            {"name": "LUCINAMAIL_USER", "grant": "g1.abc"},
            {"name": "LUCINAMAIL_PASSWORD", "grant": "g1.def", "value": "hunter2"}
        ]});
        let call = Call::secrets_tile(body.clone()).unwrap();
        assert_eq!(call.method(), &Method::POST);
        assert_eq!(call.path(), "/api/secretary/secrets/tile");
        assert_eq!(call.body(), Some(&body));
        assert_eq!(call.timeout_class(), TimeoutClass::Chat);
        assert!(
            Call::secrets_tile(json!("nope")).is_err(),
            "must be an object"
        );
        assert!(
            Call::secrets_tile(json!({"pad": Value::String("x".repeat(128 * 1024 + 100))}))
                .is_err(),
            "refuses an oversized body"
        );

        let a = Call::secret_request_activate("sr-0123456789ab", "iphone").unwrap();
        assert_eq!(a.method(), &Method::POST);
        assert_eq!(
            a.path(),
            "/api/secretary/secrets/requests/sr-0123456789ab/activate"
        );
        assert_eq!(a.body(), Some(&json!({"who": "iphone"})));
        let anon = Call::secret_request_activate("sr-1", "").unwrap();
        assert_eq!(anon.body(), Some(&json!({})), "no name means no who field");
        assert!(Call::secret_request_activate("", "x").is_err());
        assert!(Call::secret_request_activate("bad id", "x").is_err());
        assert!(Call::secret_request_activate(&"s".repeat(65), "x").is_err());
    }
}
