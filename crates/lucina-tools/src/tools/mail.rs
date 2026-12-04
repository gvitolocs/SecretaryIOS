//! `mail`: LucinaMail, Lucina's own mailbox (`mylucina20@gmail.com`).
//!
//! `list` and `read` just look. `send` leaves the machine, so the turn that
//! asks for it stores a pending action and runs only after Giuseppe says yes.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::mail::{self, Mailbox};
use crate::{Ctx, SideEffect, Tool, ToolError, ToolResult, schema_for};

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    /// The newest messages in the inbox.
    List,
    /// One message, by the uid from `list`.
    Read,
    /// Send a real email from her mailbox. She asks Giuseppe first.
    Send,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    action: Action,
    /// list: how many of the newest messages (1-50, default 15).
    #[serde(default)]
    count: Option<u32>,
    /// read: the uid from `list`.
    #[serde(default)]
    uid: Option<u64>,
    /// send: the recipient.
    #[serde(default)]
    to: Option<String>,
    /// send: the subject, one line.
    #[serde(default)]
    subject: Option<String>,
    /// send: the message.
    #[serde(default)]
    text: Option<String>,
}

pub struct MailTool;

fn need<'a>(v: &'a Option<String>, what: &str) -> Result<&'a str, ToolError> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::new(format!("this action needs {what}")))
}

#[async_trait::async_trait]
impl Tool for MailTool {
    fn name(&self) -> &'static str {
        "mail"
    }
    fn description(&self) -> &'static str {
        concat!(
            "LucinaMail, her own mailbox ",
            crate::default_account!(),
            ". list: the newest inbox messages (uid, date, from, subject). read: one message by uid. \
send: a real email from that mailbox. Sending asks Giuseppe before it goes out."
        )
    }
    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::External
    }
    fn needs_confirmation(&self, args: &Value) -> bool {
        args.get("action").and_then(Value::as_str) == Some("send")
    }
    fn time_limit(&self, _args: &Value) -> std::time::Duration {
        mail::RUN_LIMIT
    }
    fn summarize(&self, args: &Value) -> String {
        match args.get("action").and_then(Value::as_str).unwrap_or("") {
            "send" => format!(
                "mail send to {}",
                args.get("to")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .take(80)
                    .collect::<String>()
            ),
            "read" => format!(
                "mail read {}",
                args.get("uid").and_then(Value::as_u64).unwrap_or(0)
            ),
            _ => "mail list".into(),
        }
    }
    async fn call(&self, args: Value, _ctx: &Ctx) -> ToolResult {
        let a: Args = super::args(args)?;
        let box_ = Mailbox::from_env();
        let result = tokio::task::spawn_blocking(move || -> Result<Value, String> {
            match a.action {
                Action::List => {
                    let count = a.count.unwrap_or(15);
                    if !(1..=50).contains(&count) {
                        return Err("count must be 1..=50".into());
                    }
                    let rows = box_.list(count)?;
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
                Action::Read => {
                    let uid = a.uid.ok_or_else(|| "this action needs uid".to_string())?;
                    let text = box_.read(uid)?;
                    Ok(json!({ "uid": uid, "text": text }))
                }
                Action::Send => {
                    let to = need(&a.to, "to").map_err(|e| e.0)?;
                    let subject = need(&a.subject, "subject").map_err(|e| e.0)?;
                    let text = need(&a.text, "text").map_err(|e| e.0)?;
                    box_.send(to, subject, text)?;
                    Ok(json!({ "sent": true, "to": to }))
                }
            }
        })
        .await
        .map_err(|_| ToolError::new("lucinamail stopped"))?
        .map_err(ToolError::new)?;
        Ok(result)
    }
}
