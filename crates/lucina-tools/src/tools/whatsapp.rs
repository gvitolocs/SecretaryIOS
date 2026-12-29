//! `whatsapp`: Lucina's WhatsApp path, driven through a server-side bridge.
//!
//! The tool itself lives here (`lucina-tools`) so the model sees one clean
//! `whatsapp` action; everything real (the allowlist, the Waydroid/lucinet
//! sender, the timeline) stays behind [`WhatsAppBridge`], which lucina-server
//! implements. The bridge is `None` unless the server runs WhatsApp, so an
//! unconfigured host answers with a [`WHATSAPP_UNCONFIGURED`] diagnostic
//! rather than a half-truth.
//!
//! It is an owner-only, no-MCP tool (`lucina-server` registers it in the
//! owner registry only). Sending leaves the machine, so every outbound text is
//! run through the secret redactor first, and every recent message handed back
//! is redacted too.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

/// Longest message the WhatsApp path sends (matches the responder's own cap).
const TEXT_MAX: usize = 1500;
/// `recent` without `limit`, and its clamp.
const DEFAULT_LIMIT: usize = 10;
const MIN_LIMIT: usize = 1;
const MAX_LIMIT: usize = 20;

/// One allowlisted sender, as the tool shows it.
#[derive(Debug, Clone, Serialize)]
pub struct WhatsAppContact {
    pub name: String,
    pub aliases: Vec<String>,
    pub phones: Vec<String>,
    /// `"owner"` or `"trusted"`.
    pub role: String,
    pub can_report_bugs: bool,
    pub can_trigger_tasks: bool,
}

/// The responder's shape: whether it runs, what it sends through, how many it
/// knows. Never a phone of a stranger or any secret.
#[derive(Debug, Clone, Serialize)]
pub struct WhatsAppStatus {
    pub enabled: bool,
    /// The outgoing backend: `"waydroid"` or `"lucinet"`.
    pub backend: String,
    /// The WhatsApp package an outgoing reply is typed into.
    pub package: String,
    pub allowlist_count: usize,
    pub seen_count: usize,
}

/// One recent WhatsApp item, as read back from the timeline.
#[derive(Debug, Clone, Serialize)]
pub struct WhatsAppRecentItem {
    pub id: String,
    /// ISO-8601 timestamp of the item.
    pub at: String,
    /// `"user"` or `"lucina"`.
    pub role: String,
    /// The sender's display name when the item carries one.
    pub sender: Option<String>,
    pub text: String,
}

/// What one successful send returned.
#[derive(Debug, Clone, Serialize)]
pub struct WhatsAppSendResult {
    /// The recipient as given.
    pub to: String,
    /// The name the message was addressed under.
    pub display: String,
    /// The phone it went to, when the target resolved to one.
    pub phone: Option<String>,
    /// The backend it left through: `"waydroid"` or `"lucinet"`.
    pub backend: String,
}

/// The server side of the tool (lucina-server's `ServerWhatsAppBridge`). Each
/// method returns `Err(text)` for anything that went wrong; the tool turns that
/// text into an AI-first diagnostic.
#[async_trait::async_trait]
pub trait WhatsAppBridge: Send + Sync {
    async fn status(&self) -> Result<WhatsAppStatus, String>;
    async fn contacts(&self) -> Result<Vec<WhatsAppContact>, String>;
    async fn recent(&self, limit: usize) -> Result<Vec<WhatsAppRecentItem>, String>;
    async fn send(&self, to: &str, text: &str) -> Result<WhatsAppSendResult, String>;
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// status | contacts | recent | send.
    action: String,
    /// send: the name or phone to message (an allowlisted contact, or a number).
    #[serde(default)]
    to: Option<String>,
    /// send: the message text (1-1500 characters).
    #[serde(default)]
    text: Option<String>,
    /// recent: how many items to read back (1-20, default 10).
    #[serde(default)]
    limit: Option<usize>,
}

fn action_of(a: &Args) -> String {
    a.action.trim().to_ascii_lowercase()
}

/// An args failure for `whatsapp`: the stable code, and the shape it expected.
fn invalid_args(e: ToolError) -> ToolError {
    ToolError::diag(
        "WHATSAPP_INVALID_ARGS",
        format!("whatsapp got arguments it could not read: {}", e.0),
    )
    .with_context(json!({"tool": "whatsapp"}))
    .with_expected("action: one of status | contacts | recent | send, plus only the fields that action documents")
    .with_hint("Reissue whatsapp with one of: {\"action\":\"status\"}, {\"action\":\"contacts\"}, {\"action\":\"recent\",\"limit\":10}, or {\"action\":\"send\",\"to\":\"…\",\"text\":\"…\"}.")
}

fn unconfigured() -> ToolError {
    ToolError::diag(
        "WHATSAPP_UNCONFIGURED",
        "the WhatsApp bridge is not running on this server",
    )
    .with_context(json!({"tool": "whatsapp"}))
    .with_expected("LUCINA_WHATSAPP_ENABLED=true on a server that has the WhatsApp responder")
    .with_hint("No whatsapp action can run here: tell Giuseppe to turn WhatsApp on, and never say a message was sent.")
}

fn unknown_action(got: &str) -> ToolError {
    ToolError::diag(
        "WHATSAPP_UNKNOWN_ACTION",
        format!("whatsapp has no action `{got}`"),
    )
    .with_context(json!({"tool": "whatsapp", "action": got}))
    .with_received(json!({"action": got}))
    .with_expected("action: one of status | contacts | recent | send")
    .with_hint("Reissue whatsapp with one of those four actions.")
}

fn need(field: &str, action: &str) -> ToolError {
    ToolError::diag(
        format!("WHATSAPP_MISSING_{}", field.to_ascii_uppercase()),
        format!("whatsapp {action} needs a non-empty `{field}`"),
    )
    .with_context(json!({"tool": "whatsapp", "action": action, "argument": field}))
    .with_expected(format!("field `{field}`: a non-empty string"))
    .with_hint(format!(
        "Call whatsapp(action=\"{action}\", to=\"…\", text=\"…\") with `{field}` filled in."
    ))
}

fn text_too_long(len: usize) -> ToolError {
    ToolError::diag(
        "WHATSAPP_TEXT_TOO_LONG",
        format!("whatsapp send: the message is {len} characters, over the {TEXT_MAX} limit"),
    )
    .with_context(json!({"tool": "whatsapp", "action": "send", "argument": "text"}))
    .with_received(json!({"length": len}))
    .with_expected(format!("text: at most {TEXT_MAX} characters"))
    .with_hint("Shorten the message to fit one WhatsApp bubble, or split it into two sends.")
}

/// A bridge `Err(text)` for one action, as an AI-first diagnostic.
fn bridge_err(action: &str, err: String) -> ToolError {
    let code = match action {
        "status" => "WHATSAPP_STATUS_FAILED",
        "contacts" => "WHATSAPP_CONTACTS_FAILED",
        "recent" => "WHATSAPP_RECENT_FAILED",
        _ => "WHATSAPP_SEND_FAILED",
    };
    let redacted = {
        let mut v = Value::String(err);
        lucina_secrets::redactor().redact_json(&mut v);
        v.as_str().unwrap_or_default().to_owned()
    };
    let mut e = ToolError::diag(code, format!("whatsapp {action} failed: {redacted}"))
        .with_context(json!({"tool": "whatsapp", "action": action}));
    e = match action {
        "send" => e.with_expected("a recipient on the WhatsApp allowlist, or a valid phone number (7-15 digits), and a bridge that can reach the phone").with_hint("Call whatsapp(action=\"contacts\") to see the names and numbers that may be messaged; do not resend on the doubt that the first one landed."),
        "status" => e.with_hint("Tell Giuseppe WhatsApp status is unreadable right now; do not claim it is off."),
        other => e.with_hint(format!("Tell Giuseppe the whatsapp {other} list could not be read; retry once later, not in a loop.")),
    };
    e
}

fn link(ctx: &Ctx) -> Result<&std::sync::Arc<dyn WhatsAppBridge>, ToolError> {
    ctx.env.whatsapp.as_ref().ok_or_else(unconfigured)
}

pub struct WhatsAppTool;

#[async_trait::async_trait]
impl Tool for WhatsAppTool {
    fn name(&self) -> &'static str {
        "whatsapp"
    }
    fn description(&self) -> &'static str {
        "Lucina's own WhatsApp (the WhatsApp Business app on her phone). \
status: whether WhatsApp runs here, its backend, package and how many senders are allowlisted. \
contacts: the people she may message (name, aliases, phones, role). \
recent: her newest WhatsApp messages (id, time, role, sender, text). \
send: a message to an allowlisted contact by name, or to a phone number (7-15 digits). \
The text is secret-redacted before it leaves. Only the owner's turns get this tool."
    }
    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::External
    }
    /// `status`, `contacts` and `recent` ask the bridge what it holds; only a send answers
    /// `sent: true`.
    fn outcome(&self, _: &Value, output: &Value) -> CallOutcome {
        if output["sent"].as_bool() == Some(true) {
            CallOutcome::Changed
        } else {
            CallOutcome::Nothing
        }
    }
    fn needs_confirmation(&self, _args: &Value) -> bool {
        false
    }
    fn summarize(&self, args: &Value) -> String {
        let action = args.get("action").and_then(Value::as_str).unwrap_or("");
        if action == "send" {
            let to = args
                .get("to")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(60)
                .collect::<String>();
            format!("whatsapp send to {to}")
        } else {
            format!("whatsapp {action}")
        }
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: Args = crate::tools::args_for::<Args>("whatsapp", args).map_err(invalid_args)?;
        let action = action_of(&a);
        let bridge = link(ctx)?;
        match action.as_str() {
            "status" => {
                let s = bridge.status().await.map_err(|e| bridge_err("status", e))?;
                Ok(json!({ "action": "status", "whatsapp": s }))
            }
            "contacts" => {
                let c = bridge
                    .contacts()
                    .await
                    .map_err(|e| bridge_err("contacts", e))?;
                Ok(json!({ "action": "contacts", "count": c.len(), "contacts": c }))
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
                let to =
                    a.to.as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| need("to", "send"))?;
                let raw = a
                    .text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| need("text", "send"))?;
                if raw.chars().count() > TEXT_MAX {
                    return Err(text_too_long(raw.chars().count()));
                }
                let text = redact(raw);
                let r = bridge
                    .send(to, &text)
                    .await
                    .map_err(|e| bridge_err("send", e))?;
                Ok(json!({
                    "action": "send",
                    "sent": true,
                    "to": r.to,
                    "display": r.display,
                    "phone": r.phone,
                    "backend": r.backend,
                }))
            }
            other => Err(unknown_action(other)),
        }
    }
}

/// Run outbound or returned text through the secret redactor.
fn redact(text: &str) -> String {
    lucina_secrets::redactor().redact(text).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Recorded {
        sends: Vec<(String, String)>,
        recent_limits: Vec<usize>,
        fail_send: bool,
    }

    struct FakeBridge {
        state: Mutex<Recorded>,
        status: WhatsAppStatus,
        contacts: Vec<WhatsAppContact>,
        recent: Vec<WhatsAppRecentItem>,
    }

    impl FakeBridge {
        fn new() -> Self {
            Self {
                state: Mutex::new(Recorded::default()),
                status: WhatsAppStatus {
                    enabled: true,
                    backend: "waydroid".into(),
                    package: "com.whatsapp.w4b".into(),
                    allowlist_count: 2,
                    seen_count: 7,
                },
                contacts: vec![WhatsAppContact {
                    name: "Giuseppe".into(),
                    aliases: vec!["owner".into()],
                    phones: vec!["+45 12 34 56 78".into()],
                    role: "owner".into(),
                    can_report_bugs: true,
                    can_trigger_tasks: true,
                }],
                recent: vec![WhatsAppRecentItem {
                    id: "01ABC".into(),
                    at: "2026-12-16T09:00:00Z".into(),
                    role: "user".into(),
                    sender: Some("Giuseppe".into()),
                    text: "hello there".into(),
                }],
            }
        }
    }

    #[async_trait::async_trait]
    impl WhatsAppBridge for FakeBridge {
        async fn status(&self) -> Result<WhatsAppStatus, String> {
            Ok(self.status.clone())
        }
        async fn contacts(&self) -> Result<Vec<WhatsAppContact>, String> {
            Ok(self.contacts.clone())
        }
        async fn recent(&self, limit: usize) -> Result<Vec<WhatsAppRecentItem>, String> {
            self.state.lock().unwrap().recent_limits.push(limit);
            Ok(self.recent.clone())
        }
        async fn send(&self, to: &str, text: &str) -> Result<WhatsAppSendResult, String> {
            let mut st = self.state.lock().unwrap();
            if st.fail_send {
                return Err("the phone did not answer".into());
            }
            st.sends.push((to.to_owned(), text.to_owned()));
            Ok(WhatsAppSendResult {
                to: to.to_owned(),
                display: to.to_owned(),
                phone: Some("4512345678".into()),
                backend: "waydroid".into(),
            })
        }
    }

    fn ctx(bridge: Option<Arc<dyn WhatsAppBridge>>) -> Ctx {
        let mut env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::UTC);
        env.whatsapp = bridge;
        Ctx::new(Arc::new(env), "web", "s1")
    }

    #[tokio::test]
    async fn unconfigured_bridge_is_refused() {
        let c = ctx(None);
        let e = WhatsAppTool
            .call(json!({"action": "status"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "WHATSAPP_UNCONFIGURED", "{e}");
        assert!(
            e.hint().is_some_and(|h| h.contains("turn WhatsApp on")),
            "{e}"
        );
    }

    #[tokio::test]
    async fn status_and_contacts_and_recent() {
        let b = Arc::new(FakeBridge::new());
        let c = ctx(Some(b.clone()));
        let v = WhatsAppTool
            .call(json!({"action": "status"}), &c)
            .await
            .unwrap();
        assert_eq!(v["whatsapp"]["backend"], "waydroid");
        assert_eq!(v["whatsapp"]["allowlist_count"], 2);

        let v = WhatsAppTool
            .call(json!({"action": "contacts"}), &c)
            .await
            .unwrap();
        assert_eq!(v["count"], 1);
        assert_eq!(v["contacts"][0]["name"], "Giuseppe");

        let v = WhatsAppTool
            .call(json!({"action": "recent", "limit": 99}), &c)
            .await
            .unwrap();
        // limit is clamped to the maximum.
        assert_eq!(b.state.lock().unwrap().recent_limits, vec![MAX_LIMIT]);
        assert_eq!(v["items"][0]["text"], "hello there");
    }

    #[tokio::test]
    async fn send_happy_path_and_defaults() {
        let b = Arc::new(FakeBridge::new());
        let c = ctx(Some(b.clone()));
        let v = WhatsAppTool
            .call(
                json!({"action": "send", "to": " Giuseppe ", "text": "  hi  "}),
                &c,
            )
            .await
            .unwrap();
        assert_eq!(v["action"], "send");
        assert_eq!(v["sent"], true);
        assert_eq!(v["backend"], "waydroid");
        // Both `to` and `text` reach the bridge trimmed.
        {
            let sends = b.state.lock().unwrap();
            assert_eq!(sends.sends[0].0, "Giuseppe");
            assert_eq!(sends.sends[0].1, "hi");
        }

        // recent without a limit uses the default.
        WhatsAppTool
            .call(json!({"action": "recent"}), &c)
            .await
            .unwrap();
        assert_eq!(b.state.lock().unwrap().recent_limits, vec![DEFAULT_LIMIT]);
    }

    #[tokio::test]
    async fn missing_and_overlong_send_args_are_named() {
        let b = Arc::new(FakeBridge::new());
        let c = ctx(Some(b.clone()));

        let e = WhatsAppTool
            .call(json!({"action": "send", "text": "hi"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "WHATSAPP_MISSING_TO", "{e}");

        let e = WhatsAppTool
            .call(json!({"action": "send", "to": "Giuseppe"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "WHATSAPP_MISSING_TEXT", "{e}");

        let e = WhatsAppTool
            .call(
                json!({"action": "send", "to": "Giuseppe", "text": "x".repeat(TEXT_MAX + 1)}),
                &c,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "WHATSAPP_TEXT_TOO_LONG", "{e}");
        assert!(e.0.contains("over the 1500 limit"), "{e}");
    }

    #[tokio::test]
    async fn unknown_field_action_and_send_failure() {
        let b = Arc::new(FakeBridge::new());
        let c = ctx(Some(b.clone()));

        let e = WhatsAppTool
            .call(json!({"action": "status", "nope": 1}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "WHATSAPP_INVALID_ARGS", "{e}");

        let e = WhatsAppTool
            .call(json!({"action": "broadcast"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "WHATSAPP_UNKNOWN_ACTION", "{e}");

        b.state.lock().unwrap().fail_send = true;
        let e = WhatsAppTool
            .call(
                json!({"action": "send", "to": "Giuseppe", "text": "hi"}),
                &c,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "WHATSAPP_SEND_FAILED", "{e}");
        assert!(
            e.0.contains("hint: Call whatsapp(action=\"contacts\")"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn recent_text_is_redacted_on_the_way_out() {
        struct Leak;
        #[async_trait::async_trait]
        impl WhatsAppBridge for Leak {
            async fn status(&self) -> Result<WhatsAppStatus, String> {
                unreachable!()
            }
            async fn contacts(&self) -> Result<Vec<WhatsAppContact>, String> {
                unreachable!()
            }
            async fn recent(&self, _l: usize) -> Result<Vec<WhatsAppRecentItem>, String> {
                Ok(vec![WhatsAppRecentItem {
                    id: "1".into(),
                    at: "now".into(),
                    role: "user".into(),
                    sender: None,
                    text: "my token sk-ABCDEFGHIJKLMNOPQRSTUV".into(),
                }])
            }
            async fn send(&self, _t: &str, _x: &str) -> Result<WhatsAppSendResult, String> {
                unreachable!()
            }
        }
        let c = ctx(Some(Arc::new(Leak)));
        let v = WhatsAppTool
            .call(json!({"action": "recent"}), &c)
            .await
            .unwrap();
        let text = v["items"][0]["text"].as_str().unwrap();
        assert!(!text.contains("sk-ABCDEFGHIJKLMNOPQRSTUV"), "{text}");
    }

    #[test]
    fn schema_is_a_plain_object() {
        let p = WhatsAppTool.parameters();
        assert_eq!(p["type"], "object");
        assert!(p["properties"]["action"].is_object());
    }
}
