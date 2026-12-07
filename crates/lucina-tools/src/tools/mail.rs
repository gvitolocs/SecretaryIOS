//! `mail`: LuciMail. The addresses and the tools are whatever the desk has
//! now. Adding an address grants the tools ticked there. Removing it takes
//! them away.
//!
//! `list`, `read`, `folders` and `attachment` just look. `send` leaves the
//! machine, so the turn that asks for it stores a pending action and runs
//! only after the owner says yes.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::mail::{self, Mailbox};
use crate::{schema_for, Ctx, SideEffect, Tool, ToolError, ToolResult};

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    /// Which addresses exist, and which tools each one allows.
    Accounts,
    /// The newest messages in the inbox.
    List,
    /// One message, by the id or uid from `list`.
    Read,
    /// The files on one message.
    Attachments,
    /// One pdf or text file on a message. Junk and Deleted stay closed.
    Attachment,
    /// The folders of one address.
    Folders,
    /// Send a real email from that address. She asks the owner first.
    Send,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    action: Action,
    /// The address, or its account name. Needed when more than one address can do this.
    #[serde(default)]
    account: Option<String>,
    /// list: how many of the newest messages (1-50, default 15).
    #[serde(default)]
    count: Option<u32>,
    /// read: the uid from `list`.
    #[serde(default)]
    uid: Option<u64>,
    /// read, attachments, attachment: the message id when it is not a uid.
    #[serde(default)]
    id: Option<String>,
    /// attachment: the file name.
    #[serde(default)]
    file: Option<String>,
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

fn message_id(uid: Option<u64>, id: Option<&str>) -> Result<String, String> {
    if let Some(id) = id.map(str::trim).filter(|s| !s.is_empty()) {
        if id.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("the message id is not valid".into());
        }
        return Ok(id.to_string());
    }
    match uid {
        Some(uid) if uid > 0 => Ok(uid.to_string()),
        _ => Err("this action needs uid or id".into()),
    }
}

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
        "LuciMail on Juno. accounts: the addresses there and the tools each one allows. \
list: the newest inbox messages (id, uid, date, from, subject). read: one message by uid or id; an Outlook or university mailbox lists Graph ids, which are not numbers. \
attachments: the files on one message. attachment: one pdf or text file; Junk and Deleted stay closed. \
folders: the folders. send: a real email from that address. \
account is the address, and is required when more than one address can do the action. \
An address that was removed, or a tool that was taken off it, is refused. Sending asks the owner before it goes out."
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
        let account = args
            .get("account")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(80)
            .collect::<String>();
        let where_ = if account.is_empty() {
            String::new()
        } else {
            format!(" {account}")
        };
        match args.get("action").and_then(Value::as_str).unwrap_or("") {
            "accounts" => "mail accounts".into(),
            "send" => format!(
                "mail send{where_} to {}",
                args.get("to")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .take(80)
                    .collect::<String>()
            ),
            "read" => format!(
                "mail read{where_} {}",
                args.get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        args.get("uid")
                            .and_then(Value::as_u64)
                            .unwrap_or(0)
                            .to_string()
                    })
            ),
            "folders" => format!("mail folders{where_}"),
            "attachments" | "attachment" => format!("mail attachment{where_}"),
            _ => format!("mail list{where_}"),
        }
    }
    async fn call(&self, args: Value, _ctx: &Ctx) -> ToolResult {
        let a: Args = super::args(args)?;
        let box_ = Mailbox::from_env();
        let result = tokio::task::spawn_blocking(move || -> Result<Value, String> {
            let account = a.account.as_deref();
            match a.action {
                Action::Accounts => {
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
                Action::List => {
                    let count = a.count.unwrap_or(15);
                    if !(1..=50).contains(&count) {
                        return Err("count must be 1..=50".into());
                    }
                    let name = box_.resolve(account, "mail_list")?;
                    let rows = box_.list(&name, count)?;
                    Ok(json!({
                        "account": name,
                        "messages": rows.into_iter().map(|r| json!({
                            "id": r.id,
                            "uid": r.uid,
                            "date": r.date,
                            "from": r.from,
                            "subject": r.subject,
                        })).collect::<Vec<_>>(),
                    }))
                }
                Action::Read => {
                    let name = box_.resolve(account, "mail_read")?;
                    let id = message_id(a.uid, a.id.as_deref())?;
                    let text = box_.read_id(&name, &id)?;
                    Ok(json!({ "account": name, "id": id, "text": text }))
                }
                Action::Attachments => {
                    let name = box_.resolve(account, "mail_attachment")?;
                    let id = message_id(a.uid, a.id.as_deref())?;
                    Ok(json!({ "account": name, "id": id, "text": box_.attachments(&name, &id)? }))
                }
                Action::Attachment => {
                    let name = box_.resolve(account, "mail_attachment")?;
                    let id = message_id(a.uid, a.id.as_deref())?;
                    let file = need(&a.file, "file").map_err(|e| e.0)?;
                    Ok(json!({
                        "account": name,
                        "id": id,
                        "file": file,
                        "text": box_.attachment(&name, &id, file)?,
                    }))
                }
                Action::Folders => {
                    let name = box_.resolve(account, "mail_folders")?;
                    Ok(json!({ "account": name, "text": box_.folders(&name)? }))
                }
                Action::Send => {
                    let name = box_.resolve(account, "mail_send")?;
                    let to = need(&a.to, "to").map_err(|e| e.0)?;
                    let subject = need(&a.subject, "subject").map_err(|e| e.0)?;
                    let text = need(&a.text, "text").map_err(|e| e.0)?;
                    box_.send(&name, to, subject, text)?;
                    Ok(json!({ "sent": true, "account": name, "to": to }))
                }
            }
        })
        .await
        .map_err(|_| ToolError::new("lucimail stopped"))?
        .map_err(ToolError::new)?;
        Ok(result)
    }
}
