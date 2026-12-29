//! `telegram`: Lucina's Telegram bot, driven through a server-side bridge.
//!
//! The model sees one clean `telegram` action; the real `BotApi`, the poller
//! health, the allow-list and the timeline stay behind [`TelegramBridge`]
//! (lucina-server's `ServerTelegramBridge`). The bridge is `None` unless a
//! Telegram token is configured, so an unconfigured host answers with a
//! [`TELEGRAM_UNCONFIGURED`] diagnostic instead of a half-truth.
//!
//! It is an owner-only, no-MCP tool. The bot token never crosses this boundary:
//! [`TelegramStatus`] carries the bot's public username and numeric id only.
//! Outbound text and returned recent text are run through the secret redactor.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

/// Longest message this tool accepts (Telegram itself splits at 4096 UTF-16
/// units; the bridge chunks it — this is the authoring cap).
const TEXT_MAX: usize = 4000;
const DEFAULT_LIMIT: usize = 10;
const MIN_LIMIT: usize = 1;
const MAX_LIMIT: usize = 20;

/// The bot's shape, as the tool shows it. NEVER holds the bot token.
#[derive(Debug, Clone, Serialize)]
pub struct TelegramStatus {
    pub enabled: bool,
    pub bot_username: Option<String>,
    /// The bot's numeric id (public; the token is not).
    pub bot_id: Option<i64>,
    /// The poller's state string: `polling` | `deferred` | `off` | …
    pub poller_state: String,
    pub owner_chat_id: Option<String>,
    /// How many chats are on the allow-list (`0`: everyone is allowed).
    pub allowed_chats: usize,
}

/// One recent Telegram item, as read back from the timeline.
#[derive(Debug, Clone, Serialize)]
pub struct TelegramRecentItem {
    pub id: String,
    pub at: String,
    /// `"user"` or `"lucina"`.
    pub role: String,
    /// The chat it came from, when the item carries one.
    pub chat_id: Option<String>,
    pub text: String,
}

/// One send, resolved against the bridge's owner chat when `chat_id` is absent.
#[derive(Debug, Clone)]
pub struct TelegramSendRequest {
    /// `None`: the bridge sends to its configured owner chat.
    pub chat_id: Option<String>,
    pub text: String,
    pub reply_to_message_id: Option<i64>,
    /// Deliver without a notification sound.
    pub silent: bool,
}

/// What one successful send returned.
#[derive(Debug, Clone, Serialize)]
pub struct TelegramSendResult {
    pub chat_id: String,
    /// The `message_id` of every chunk that landed.
    pub message_ids: Vec<i64>,
    /// How many messages were sent (long text is split).
    pub chunks: usize,
}

/// The server side of the tool (lucina-server's `ServerTelegramBridge`). Each
/// method returns `Err(text)` for anything that went wrong; the tool turns that
/// text into an AI-first diagnostic.
#[async_trait::async_trait]
pub trait TelegramBridge: Send + Sync {
    async fn status(&self) -> Result<TelegramStatus, String>;
    async fn recent(&self, limit: usize) -> Result<Vec<TelegramRecentItem>, String>;
    async fn send(&self, req: TelegramSendRequest) -> Result<TelegramSendResult, String>;
    /// Both return the chat the action actually reached: the bridge names the
    /// owner's chat when `chat_id` is absent, and the tool reports that back.
    async fn delete(&self, chat_id: Option<&str>, message_id: i64) -> Result<String, String>;
    async fn typing(&self, chat_id: Option<&str>) -> Result<String, String>;
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// status | recent | send | delete | typing.
    action: String,
    /// send: the message text (1-4000 characters).
    #[serde(default)]
    text: Option<String>,
    /// The chat to act on: a numeric id (optional leading `-`) or an @username.
    /// Omitted for send, it goes to the owner's chat.
    #[serde(default)]
    chat_id: Option<String>,
    /// send: reply to this message id.
    #[serde(default)]
    reply_to_message_id: Option<i64>,
    /// send: deliver silently (no notification sound).
    #[serde(default)]
    silent: bool,
    /// delete: the message id to remove (required, positive).
    #[serde(default)]
    message_id: Option<i64>,
    /// recent: how many items to read back (1-20, default 10).
    #[serde(default)]
    limit: Option<usize>,
}

fn invalid_args(e: ToolError) -> ToolError {
    ToolError::diag(
        "TELEGRAM_INVALID_ARGS",
        format!("telegram got arguments it could not read: {}", e.0),
    )
    .with_context(json!({"tool": "telegram"}))
    .with_expected("action: one of status | recent | send | delete | typing, plus only the fields that action documents")
    .with_hint("Reissue telegram with one of: {\"action\":\"status\"}, {\"action\":\"recent\"}, {\"action\":\"send\",\"text\":\"…\"}, {\"action\":\"delete\",\"chat_id\":\"…\",\"message_id\":123}, or {\"action\":\"typing\"}.")
}

fn unconfigured() -> ToolError {
    ToolError::diag(
        "TELEGRAM_UNCONFIGURED",
        "the Telegram bridge is not running on this server",
    )
    .with_context(json!({"tool": "telegram"}))
    .with_expected("a Lucina Telegram bot token configured on this server (LUCINA_TELEGRAM_ENABLED and the token)")
    .with_hint("No telegram action can run here: tell Giuseppe to configure the Telegram bot, and never say a message was sent.")
}

fn unknown_action(got: &str) -> ToolError {
    ToolError::diag(
        "TELEGRAM_UNKNOWN_ACTION",
        format!("telegram has no action `{got}`"),
    )
    .with_context(json!({"tool": "telegram", "action": got}))
    .with_received(json!({"action": got}))
    .with_expected("action: one of status | recent | send | delete | typing")
    .with_hint("Reissue telegram with one of those five actions.")
}

/// A `chat_id` is a numeric id (optional leading `-`, then digits) or an
/// `@username` (at least 5 characters, ASCII alphanumerics and `_`).
fn chat_id_ok(v: &str) -> bool {
    if let Some(name) = v.strip_prefix('@') {
        return name.len() >= 5 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    let digits = v.strip_prefix('-').unwrap_or(v);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn invalid_chat_id(got: &str) -> ToolError {
    ToolError::diag(
        "TELEGRAM_INVALID_CHAT_ID",
        format!("telegram: `{got}` is not a valid chat id"),
    )
    .with_context(json!({"tool": "telegram", "argument": "chat_id"}))
    .with_received(json!({"chat_id": got}))
    .with_expected("chat_id: a numeric chat id (an optional leading `-`, then digits) or an @username of 5+ characters")
    .with_hint("Pass a numeric chat id like \"123456789\" or \"-1001234567890\", a username like \"@someuser\", or leave chat_id out to reach the owner's chat.")
}

/// `chat_id`, trimmed: `Some` only when present and non-empty; validated.
fn resolve_chat(a: &Args) -> Result<Option<String>, ToolError> {
    let Some(raw) = a.chat_id.as_deref() else {
        return Ok(None);
    };
    let v = raw.trim();
    if v.is_empty() {
        return Ok(None);
    }
    if !chat_id_ok(v) {
        return Err(invalid_chat_id(v));
    }
    Ok(Some(v.to_owned()))
}

fn missing_text() -> ToolError {
    ToolError::diag(
        "TELEGRAM_MISSING_TEXT",
        "telegram send needs a non-empty `text`",
    )
    .with_context(json!({"tool": "telegram", "action": "send", "argument": "text"}))
    .with_expected("field `text`: a non-empty string of at most 4000 characters")
    .with_hint("Call telegram(action=\"send\", text=\"…\") with the message filled in.")
}

fn text_too_long(len: usize) -> ToolError {
    ToolError::diag(
        "TELEGRAM_TEXT_TOO_LONG",
        format!("telegram send: the message is {len} characters, over the {TEXT_MAX} limit"),
    )
    .with_context(json!({"tool": "telegram", "action": "send", "argument": "text"}))
    .with_received(json!({"length": len}))
    .with_expected(format!("text: at most {TEXT_MAX} characters"))
    .with_hint(
        "Shorten the message; the bridge splits anything that fits into Telegram's own chunks.",
    )
}

fn missing_message_id() -> ToolError {
    ToolError::diag(
        "TELEGRAM_MISSING_MESSAGE_ID",
        "telegram delete needs a `message_id`",
    )
    .with_context(json!({"tool": "telegram", "action": "delete", "argument": "message_id"}))
    .with_expected("field `message_id`: a positive integer from a send result or recent item")
    .with_hint("Call telegram(action=\"recent\") to see message ids, then delete with one.")
}

fn invalid_message_id(got: i64) -> ToolError {
    ToolError::diag(
        "TELEGRAM_INVALID_MESSAGE_ID",
        format!("telegram: message_id must be positive, got {got}"),
    )
    .with_context(json!({"tool": "telegram", "argument": "message_id"}))
    .with_received(json!({"message_id": got}))
    .with_expected("message_id: an integer greater than 0")
    .with_hint("Pass the positive `message_id` from telegram(action=\"recent\") or a send result.")
}

fn invalid_reply_to(got: i64) -> ToolError {
    ToolError::diag(
        "TELEGRAM_INVALID_ARGS",
        format!("telegram send: reply_to_message_id must be positive, got {got}"),
    )
    .with_context(json!({"tool": "telegram", "action": "send", "argument": "reply_to_message_id"}))
    .with_received(json!({"reply_to_message_id": got}))
    .with_expected("reply_to_message_id: an integer greater than 0")
    .with_hint(
        "Pass the positive message id you want to reply to, or leave `reply_to_message_id` out.",
    )
}

/// A bridge `Err(text)` for one action, as an AI-first diagnostic.
fn bridge_err(action: &str, err: String) -> ToolError {
    let code = match action {
        "status" => "TELEGRAM_STATUS_FAILED",
        "recent" => "TELEGRAM_RECENT_FAILED",
        "send" => "TELEGRAM_SEND_FAILED",
        "delete" => "TELEGRAM_DELETE_FAILED",
        _ => "TELEGRAM_TYPING_FAILED",
    };
    let redacted = {
        let mut v = Value::String(err);
        lucina_secrets::redactor().redact_json(&mut v);
        v.as_str().unwrap_or_default().to_owned()
    };
    let mut e = ToolError::diag(code, format!("telegram {action} failed: {redacted}"))
        .with_context(json!({"tool": "telegram", "action": action}));
    e = match action {
        "send" => e.with_expected("a chat the bot can reach (an allowed chat, or the owner's chat) and a bot that can send").with_hint("Call telegram(action=\"status\") to see whether the poller is up; do not resend on the doubt that the first one landed."),
        "status" => e.with_hint("Tell Giuseppe Telegram status is unreadable right now; do not claim the bot is off."),
        other => e.with_hint(format!("Tell Giuseppe the telegram {other} call could not be carried out; retry once later, not in a loop.")),
    };
    e
}

fn link(ctx: &Ctx) -> Result<&std::sync::Arc<dyn TelegramBridge>, ToolError> {
    ctx.env.telegram.as_ref().ok_or_else(unconfigured)
}

pub struct TelegramTool;

#[async_trait::async_trait]
impl Tool for TelegramTool {
    fn name(&self) -> &'static str {
        "telegram"
    }
    fn description(&self) -> &'static str {
        "Lucina's Telegram bot. \
status: whether Telegram runs here, the bot's username and id, the poller state and the owner chat. \
recent: her newest Telegram messages (id, time, role, chat_id, text). \
send: a message to a chat by id or @username; with no chat_id it goes to the owner's chat. \
delete: remove one message by chat_id and message_id. \
typing: show the typing indicator in a chat. \
reply_to_message_id threads a send; silent sends without a sound. \
The text is secret-redacted before it leaves. Only the owner's turns get this tool."
    }
    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::External
    }
    fn needs_confirmation(&self, _args: &Value) -> bool {
        false
    }
    /// `status` and `recent` ask the bridge what it holds. `send`, `delete` and `typing` each answer
    /// with what they let out (`sent`, `deleted`).
    fn outcome(&self, _: &Value, output: &Value) -> CallOutcome {
        let out = |k: &str| output[k].as_bool() == Some(true);
        if out("sent") || out("deleted") {
            CallOutcome::Changed
        } else {
            CallOutcome::Nothing
        }
    }
    fn summarize(&self, args: &Value) -> String {
        let action = args.get("action").and_then(Value::as_str).unwrap_or("");
        let chat = args
            .get("chat_id")
            .and_then(Value::as_str)
            .unwrap_or("owner")
            .chars()
            .take(40)
            .collect::<String>();
        format!("telegram {action} {chat}")
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: Args = crate::tools::args_for::<Args>("telegram", args).map_err(invalid_args)?;
        let action = a.action.trim().to_ascii_lowercase();
        let bridge = link(ctx)?;
        match action.as_str() {
            "status" => {
                let s = bridge.status().await.map_err(|e| bridge_err("status", e))?;
                Ok(json!({ "action": "status", "telegram": s }))
            }
            "recent" => {
                let limit = a.limit.unwrap_or(DEFAULT_LIMIT).clamp(MIN_LIMIT, MAX_LIMIT);
                let items = bridge
                    .recent(limit)
                    .await
                    .map_err(|e| bridge_err("recent", e))?;
                let items: Vec<Value> = items
                    .into_iter()
                    .map(|mut it| {
                        it.text = redact(&it.text);
                        json!(it)
                    })
                    .collect();
                Ok(json!({ "action": "recent", "count": items.len(), "items": items }))
            }
            "send" => {
                let chat = resolve_chat(&a)?;
                let raw = a
                    .text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(missing_text)?;
                if raw.chars().count() > TEXT_MAX {
                    return Err(text_too_long(raw.chars().count()));
                }
                if a.reply_to_message_id.is_some_and(|id| id <= 0) {
                    return Err(invalid_reply_to(a.reply_to_message_id.unwrap_or_default()));
                }
                let req = TelegramSendRequest {
                    chat_id: chat,
                    text: redact(raw),
                    reply_to_message_id: a.reply_to_message_id,
                    silent: a.silent,
                };
                let r = bridge.send(req).await.map_err(|e| bridge_err("send", e))?;
                Ok(json!({
                    "action": "send",
                    "sent": true,
                    "chat_id": r.chat_id,
                    "message_ids": r.message_ids,
                    "chunks": r.chunks,
                }))
            }
            "delete" => {
                let chat = resolve_chat(&a)?;
                let message_id = a.message_id.ok_or_else(missing_message_id)?;
                if message_id <= 0 {
                    return Err(invalid_message_id(message_id));
                }
                let resolved = bridge
                    .delete(chat.as_deref(), message_id)
                    .await
                    .map_err(|e| bridge_err("delete", e))?;
                Ok(json!({
                    "action": "delete",
                    "deleted": true,
                    "chat_id": resolved,
                    "message_id": message_id,
                }))
            }
            "typing" => {
                let chat = resolve_chat(&a)?;
                let resolved = bridge
                    .typing(chat.as_deref())
                    .await
                    .map_err(|e| bridge_err("typing", e))?;
                Ok(json!({ "action": "typing", "sent": true, "chat_id": resolved }))
            }
            other => Err(unknown_action(other)),
        }
    }
}

fn redact(text: &str) -> String {
    lucina_secrets::redactor().redact(text).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Recorded {
        sends: Vec<TelegramSendRequest>,
        deletes: Vec<(Option<String>, i64)>,
        typings: Vec<Option<String>>,
        recent_limits: Vec<usize>,
        fail_send: bool,
    }

    struct FakeBridge {
        state: Mutex<Recorded>,
    }

    #[async_trait::async_trait]
    impl TelegramBridge for FakeBridge {
        async fn status(&self) -> Result<TelegramStatus, String> {
            Ok(TelegramStatus {
                enabled: true,
                bot_username: Some("Lucina00_bot".into()),
                bot_id: Some(123456),
                poller_state: "polling".into(),
                owner_chat_id: Some("42".into()),
                allowed_chats: 3,
            })
        }
        async fn recent(&self, limit: usize) -> Result<Vec<TelegramRecentItem>, String> {
            self.state.lock().unwrap().recent_limits.push(limit);
            Ok(vec![TelegramRecentItem {
                id: "01ABC".into(),
                at: "2026-12-16T09:00:00Z".into(),
                role: "user".into(),
                chat_id: Some("42".into()),
                text: "hi lucina".into(),
            }])
        }
        async fn send(&self, req: TelegramSendRequest) -> Result<TelegramSendResult, String> {
            let mut st = self.state.lock().unwrap();
            if st.fail_send {
                return Err("telegram: bot was kicked from the chat".into());
            }
            let chat = req.chat_id.clone().unwrap_or_else(|| "42".into());
            let n = req.text.chars().count();
            st.sends.push(req);
            Ok(TelegramSendResult {
                chat_id: chat,
                message_ids: vec![7],
                chunks: if n > 4096 { 2 } else { 1 },
            })
        }
        async fn delete(&self, chat_id: Option<&str>, message_id: i64) -> Result<String, String> {
            self.state
                .lock()
                .unwrap()
                .deletes
                .push((chat_id.map(str::to_owned), message_id));
            Ok(chat_id.unwrap_or("42").to_owned())
        }
        async fn typing(&self, chat_id: Option<&str>) -> Result<String, String> {
            self.state
                .lock()
                .unwrap()
                .typings
                .push(chat_id.map(str::to_owned));
            Ok(chat_id.unwrap_or("42").to_owned())
        }
    }

    fn ctx() -> (Arc<FakeBridge>, Ctx) {
        let b = Arc::new(FakeBridge {
            state: Mutex::new(Recorded::default()),
        });
        let mut env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::UTC);
        env.telegram = Some(b.clone());
        (b, Ctx::new(Arc::new(env), "web", "s1"))
    }

    #[tokio::test]
    async fn unconfigured_is_refused() {
        let mut env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::UTC);
        env.telegram = None;
        let c = Ctx::new(Arc::new(env), "web", "s1");
        let e = TelegramTool
            .call(json!({"action": "status"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "TELEGRAM_UNCONFIGURED", "{e}");
    }

    #[tokio::test]
    async fn all_five_actions_round_trip() {
        let (b, c) = ctx();
        let v = TelegramTool
            .call(json!({"action": "status"}), &c)
            .await
            .unwrap();
        assert_eq!(v["telegram"]["bot_username"], "Lucina00_bot");
        assert_eq!(v["telegram"]["bot_id"], 123456);

        let v = TelegramTool
            .call(json!({"action": "recent", "limit": 0}), &c)
            .await
            .unwrap();
        // limit is clamped up to the minimum.
        assert_eq!(b.state.lock().unwrap().recent_limits, vec![MIN_LIMIT]);
        assert_eq!(v["items"][0]["chat_id"], "42");

        let v = TelegramTool
            .call(json!({"action": "send", "text": "hello"}), &c)
            .await
            .unwrap();
        assert_eq!(v["sent"], true);
        assert_eq!(v["chat_id"], "42");

        let v = TelegramTool
            .call(
                json!({"action": "delete", "chat_id": "42", "message_id": 7}),
                &c,
            )
            .await
            .unwrap();
        assert_eq!(v["deleted"], true);
        assert_eq!(v["chat_id"], "42");
        assert_eq!(
            b.state.lock().unwrap().deletes,
            vec![(Some("42".into()), 7)]
        );

        let v = TelegramTool
            .call(json!({"action": "typing"}), &c)
            .await
            .unwrap();
        assert_eq!(v["action"], "typing");
        assert_eq!(b.state.lock().unwrap().typings, vec![None]);
    }

    #[tokio::test]
    async fn delete_and_typing_report_the_resolved_owner_chat() {
        let (b, c) = ctx();
        // Neither names a chat: the bridge resolved the owner's, and that is what
        // the tool answers — never `null`.
        let v = TelegramTool
            .call(json!({"action": "delete", "message_id": 3}), &c)
            .await
            .unwrap();
        assert_eq!(v["chat_id"], "42");
        let v = TelegramTool
            .call(json!({"action": "typing"}), &c)
            .await
            .unwrap();
        assert_eq!(v["chat_id"], "42");
        // The requests still carried no chat for the bridge to resolve.
        let st = b.state.lock().unwrap();
        assert_eq!(st.deletes, vec![(None, 3)]);
        assert_eq!(st.typings, vec![None]);
    }

    #[tokio::test]
    async fn default_versus_explicit_chat_id() {
        let (b, c) = ctx();
        // No chat_id: the request reaches the bridge as None (the owner resolves it).
        TelegramTool
            .call(json!({"action": "send", "text": "hi"}), &c)
            .await
            .unwrap();
        // An explicit numeric id and a username both pass.
        TelegramTool
            .call(
                json!({"action": "send", "chat_id": "-100123", "text": "hi"}),
                &c,
            )
            .await
            .unwrap();
        TelegramTool
            .call(
                json!({"action": "send", "chat_id": "@someuser", "text": "hi"}),
                &c,
            )
            .await
            .unwrap();
        let sends = b.state.lock().unwrap();
        assert_eq!(sends.sends[0].chat_id, None);
        assert_eq!(sends.sends[1].chat_id.as_deref(), Some("-100123"));
        assert_eq!(sends.sends[2].chat_id.as_deref(), Some("@someuser"));
        // silent and reply_to carry through.
        assert!(!sends.sends[0].silent);
        assert_eq!(sends.sends[0].reply_to_message_id, None);
    }

    #[tokio::test]
    async fn invalid_chat_id_and_ids_and_text() {
        let (_b, c) = ctx();
        for bad in ["not a chat", "12 34", "@ab", "abc123", "+45"] {
            let e = TelegramTool
                .call(json!({"action": "send", "chat_id": bad, "text": "hi"}), &c)
                .await
                .unwrap_err();
            assert_eq!(e.code(), "TELEGRAM_INVALID_CHAT_ID", "{bad}: {e}");
        }

        let e = TelegramTool
            .call(json!({"action": "send"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "TELEGRAM_MISSING_TEXT", "{e}");

        let e = TelegramTool
            .call(
                json!({"action": "send", "text": "x".repeat(TEXT_MAX + 1)}),
                &c,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "TELEGRAM_TEXT_TOO_LONG", "{e}");

        let e = TelegramTool
            .call(json!({"action": "delete"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "TELEGRAM_MISSING_MESSAGE_ID", "{e}");

        for bad in [0, -5] {
            let e = TelegramTool
                .call(json!({"action": "delete", "message_id": bad}), &c)
                .await
                .unwrap_err();
            assert_eq!(e.code(), "TELEGRAM_INVALID_MESSAGE_ID", "{bad}: {e}");
        }

        let e = TelegramTool
            .call(
                json!({"action": "send", "text": "hi", "reply_to_message_id": 0}),
                &c,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "TELEGRAM_INVALID_ARGS", "{e}");
    }

    #[tokio::test]
    async fn unknown_field_action_and_send_failure() {
        let (b, c) = ctx();
        let e = TelegramTool
            .call(json!({"action": "status", "nope": true}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "TELEGRAM_INVALID_ARGS", "{e}");

        let e = TelegramTool
            .call(json!({"action": "broadcast"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "TELEGRAM_UNKNOWN_ACTION", "{e}");

        b.state.lock().unwrap().fail_send = true;
        let e = TelegramTool
            .call(json!({"action": "send", "text": "hi"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "TELEGRAM_SEND_FAILED", "{e}");
        assert!(
            e.0.contains("hint: Call telegram(action=\"status\")"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn outbound_and_recent_text_is_redacted() {
        let (b, c) = ctx();
        // Outbound: a token-shaped string is masked before the bridge sees it.
        TelegramTool
            .call(
                json!({"action": "send", "text": "use sk-ABCDEFGHIJKLMNOPQRSTUV please"}),
                &c,
            )
            .await
            .unwrap();
        let sent = b.state.lock().unwrap().sends[0].text.clone();
        assert!(!sent.contains("sk-ABCDEFGHIJKLMNOPQRSTUV"), "{sent}");
        // Returned recent text is redacted too.
        struct Leak;
        #[async_trait::async_trait]
        impl TelegramBridge for Leak {
            async fn status(&self) -> Result<TelegramStatus, String> {
                unreachable!()
            }
            async fn recent(&self, _l: usize) -> Result<Vec<TelegramRecentItem>, String> {
                Ok(vec![TelegramRecentItem {
                    id: "1".into(),
                    at: "now".into(),
                    role: "user".into(),
                    chat_id: None,
                    text: "secret sk-ZZZabcdefghijklmnop".into(),
                }])
            }
            async fn send(&self, _r: TelegramSendRequest) -> Result<TelegramSendResult, String> {
                unreachable!()
            }
            async fn delete(&self, _c: Option<&str>, _m: i64) -> Result<String, String> {
                unreachable!()
            }
            async fn typing(&self, _c: Option<&str>) -> Result<String, String> {
                unreachable!()
            }
        }
        let mut env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::UTC);
        env.telegram = Some(Arc::new(Leak));
        let c = Ctx::new(Arc::new(env), "web", "s1");
        let v = TelegramTool
            .call(json!({"action": "recent"}), &c)
            .await
            .unwrap();
        let text = v["items"][0]["text"].as_str().unwrap();
        assert!(!text.contains("sk-ZZZabcdefghijklmnop"), "{text}");
    }

    #[test]
    fn chat_id_shape() {
        assert!(chat_id_ok("123"));
        assert!(chat_id_ok("-1001234567890"));
        assert!(chat_id_ok("@someuser"));
        assert!(chat_id_ok("@a_b_c_d"));
        assert!(!chat_id_ok("@ab"));
        assert!(!chat_id_ok("plainuser"));
        assert!(!chat_id_ok(""));
        assert!(!chat_id_ok("-"));
        assert!(!chat_id_ok("12a"));
        assert!(!chat_id_ok("@user name"));
    }

    #[test]
    fn schema_is_a_plain_object() {
        let p = TelegramTool.parameters();
        assert_eq!(p["type"], "object");
        assert!(p["properties"]["chat_id"].is_object());
    }
}
