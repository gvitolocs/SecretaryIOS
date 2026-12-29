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
use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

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

impl Action {
    fn as_str(self) -> &'static str {
        match self {
            Action::Accounts => "accounts",
            Action::List => "list",
            Action::Read => "read",
            Action::Attachments => "attachments",
            Action::Attachment => "attachment",
            Action::Folders => "folders",
            Action::Send => "send",
        }
    }
}

pub struct MailTool;

fn message_id(uid: Option<u64>, id: Option<&str>) -> Result<String, ToolError> {
    if let Some(id) = id.map(str::trim).filter(|s| !s.is_empty()) {
        if id.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(ToolError::diag(
                "INVALID_ARG_VALUE",
                "the message id is not valid",
            )
            .with_context(json!({"tool": "mail", "argument": "id"}))
            .with_received(json!({"id": id}))
            .with_expected("an `id` from `list` (a number for IMAP, a Graph id for Outlook), no spaces")
            .with_hint("Call mail(action=\"list\") to get a message id, then read it with that id."));
        }
        return Ok(id.to_string());
    }
    match uid {
        Some(uid) if uid > 0 => Ok(uid.to_string()),
        _ => Err(ToolError::diag(
            "MISSING_REQUIRED_ARG",
            "this action needs uid or id",
        )
        .with_context(json!({"tool": "mail"}))
        .with_expected("field `uid`: the number `list` prints, or field `id`: the message id `list` prints")
        .with_hint("Call mail(action=\"list\") first and pass the id or uid of the message you want.")),
    }
}

fn need<'a>(v: &'a Option<String>, what: &str, action: &str) -> Result<&'a str, ToolError> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ToolError::diag(
                "MISSING_REQUIRED_ARG",
                format!("mail {action} is missing required argument(s): {what}"),
            )
            .with_context(json!({"tool": "mail", "action": action}))
            .with_expected(format!("field `{what}`: a non-empty string"))
            .with_hint(match action {
                "send" => "Call mail(action=\"send\", account=\"…\", to=\"…\", subject=\"…\", text=\"…\") with all four.".to_owned(),
                "attachment" => "Call mail(action=\"attachments\", id=…) to see the file names, then pass one as `file`.".to_owned(),
                other => format!("Call mail(action=\"{other}\") again with `{what}` set."),
            })
        })
}

/// A LuciMail failure as an AI-first diagnostic: the stable code, what it
/// means, and the call that recovers. The program's own line stays in the
/// message; it never carries a token (`public_failure` strips those).
fn mail_err(action: &str, err: String) -> ToolError {
    let l = err.to_ascii_lowercase();
    let (code, hint, expected): (&'static str, String, Option<String>) = if l
        .contains("not available")
        || l.contains("no such file")
    {
        (
            "UPSTREAM_UNAVAILABLE",
            "LuciMail is not installed or not reachable on this host: tell the owner, and do not retry the call.".to_owned(),
            None,
        )
    } else if l.contains("took too long") {
        (
            "TOOL_TIMEOUT",
            "The mailbox did not answer in time. Say so; retry once later rather than in a loop."
                .to_owned(),
            None,
        )
    } else if l.contains("not signed in") {
        (
            "AUTH_REQUIRED",
            "Call mail(action=\"accounts\") to see which addresses are signed in, and ask the owner to sign that one in.".to_owned(),
            Some("an `account` whose `connected` is true in mail(action=\"accounts\")".to_owned()),
        )
    } else if l.contains("may not") {
        (
            "PERMISSION_DENIED",
            "Call mail(action=\"accounts\") to see the tools this address allows, and use another address or action.".to_owned(),
            Some("an address granted this tool on the LuciMail desk".to_owned()),
        )
    } else if l.contains("not one of the lucimail addresses") {
        (
            "NOT_FOUND",
            "Call mail(action=\"accounts\") and pass one of the addresses or account names it lists.".to_owned(),
            Some("`account`: one of the addresses or names from mail(action=\"accounts\")".to_owned()),
        )
    } else if l.contains("which address") || l.contains("more than one") {
        (
            "AMBIGUOUS_MATCH",
            "Set `account` to the address the message should come from.".to_owned(),
            Some("field `account`: the address to use, since several can do this".to_owned()),
        )
    } else if l.contains("no address can do that") {
        (
            "NOT_CONFIGURED",
            "Tell the owner no address grants this tool; he can add or grant one on the LuciMail desk.".to_owned(),
            Some("an address with this tool granted".to_owned()),
        )
    } else if l.contains("was not understood") || l.contains("did not confirm") {
        (
            "UPSTREAM_ERROR",
            "The mail program answered in a shape Lucina did not expect: report it, and check mail(action=\"accounts\") once.".to_owned(),
            None,
        )
    } else if l.contains("not an email address") {
        (
            "INVALID_ARG_VALUE",
            "Pass one plain recipient address in `to`, e.g. \"name@example.com\".".to_owned(),
            Some(
                "`to`: a single RFC-shaped email address, no display name, commas or angles"
                    .to_owned(),
            ),
        )
    } else if l.contains("subject") {
        (
            "INVALID_ARG_VALUE",
            "Rewrite `subject` as one short line and send again.".to_owned(),
            Some("`subject`: one line, 1-200 characters".to_owned()),
        )
    } else if l.contains("message is empty") || l.contains("message is too long") {
        (
            "INVALID_ARG_VALUE",
            "Write the message in `text` (at most 20000 characters) and send again.".to_owned(),
            Some("`text`: non-empty, at most 20000 characters".to_owned()),
        )
    } else {
        (
            "UPSTREAM_ERROR",
            "Call mail(action=\"accounts\") to see what the desk allows, then retry once."
                .to_owned(),
            None,
        )
    };
    let mut err = ToolError::diag(code, format!("lucimail {action} failed: {err}"))
        .with_context(json!({"tool": "mail", "action": action}))
        .with_hint(hint);
    if let Some(e) = expected {
        err = err.with_expected(e);
    }
    err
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
    /// Only a sent message left: the answer of `send` says `sent: true`, and every other action
    /// reads what the mailbox already holds.
    fn outcome(&self, _: &Value, output: &Value) -> CallOutcome {
        if output["sent"].as_bool() == Some(true) {
            CallOutcome::Changed
        } else {
            CallOutcome::Nothing
        }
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
        let a: Args = super::args_for("mail", args)?;
        let action = a.action.as_str();
        let box_ = Mailbox::from_env();
        let result = tokio::task::spawn_blocking(move || -> Result<Value, ToolError> {
            let account = a.account.as_deref();
            let fail = |e: String| mail_err(action, e);
            match a.action {
                Action::Accounts => {
                    let caps = box_.capabilities().map_err(fail)?;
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
                        return Err(ToolError::diag(
                            "INVALID_ARG_VALUE",
                            format!("mail list: count must be between 1 and 50, got {count}"),
                        )
                        .with_context(json!({"tool": "mail", "action": "list", "argument": "count"}))
                        .with_received(json!({"count": count}))
                        .with_expected("count: an integer from 1 to 50; leave it out for 15")
                        .with_hint("Call mail(action=\"list\") without count, or with count=15."));
                    }
                    let name = box_.resolve(account, "mail_list").map_err(fail)?;
                    let rows = box_.list(&name, count).map_err(fail)?;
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
                    let name = box_.resolve(account, "mail_read").map_err(fail)?;
                    let id = message_id(a.uid, a.id.as_deref())?;
                    let text = box_.read_id(&name, &id).map_err(fail)?;
                    Ok(json!({ "account": name, "id": id, "text": text }))
                }
                Action::Attachments => {
                    let name = box_.resolve(account, "mail_attachment").map_err(fail)?;
                    let id = message_id(a.uid, a.id.as_deref())?;
                    Ok(json!({ "account": name, "id": id, "text": box_.attachments(&name, &id).map_err(fail)? }))
                }
                Action::Attachment => {
                    let name = box_.resolve(account, "mail_attachment").map_err(fail)?;
                    let id = message_id(a.uid, a.id.as_deref())?;
                    let file = need(&a.file, "file", "attachment")?;
                    Ok(json!({
                        "account": name,
                        "id": id,
                        "file": file,
                        "text": box_.attachment(&name, &id, file).map_err(fail)?,
                    }))
                }
                Action::Folders => {
                    let name = box_.resolve(account, "mail_folders").map_err(fail)?;
                    Ok(json!({ "account": name, "text": box_.folders(&name).map_err(fail)? }))
                }
                Action::Send => {
                    let name = box_.resolve(account, "mail_send").map_err(fail)?;
                    let to = need(&a.to, "to", "send")?;
                    let subject = need(&a.subject, "subject", "send")?;
                    let text = need(&a.text, "text", "send")?;
                    box_.send(&name, to, subject, text).map_err(fail)?;
                    Ok(json!({ "sent": true, "account": name, "to": to }))
                }
            }
        })
        .await
        .map_err(|_| {
            ToolError::diag(
                "UPSTREAM_UNAVAILABLE",
                "lucimail stopped before answering",
            )
            .with_context(json!({"tool": "mail", "action": action}))
            .with_hint("The mail program died mid-call: tell the owner, and do not retry in a loop.")
        })?;
        Ok(result?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn ctx() -> Ctx {
        let env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Rome);
        // The mail tool runs a program of its own: no part of the environment
        // is reached before the arguments are checked.
        Ctx::new(Arc::new(env), "web", "s1")
    }

    #[tokio::test]
    async fn misuse_is_refused_before_the_mail_program_is_asked() {
        let c = ctx();
        let e = MailTool
            .call(json!({"action": "day_r18"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "UNKNOWN_ACTION", "{e}");
        assert!(e.0.contains("expected: one of `accounts`"), "{e}");
        assert!(e.0.contains("hint: Reissue the call"), "{e}");

        for count in [0, 51] {
            let e = MailTool
                .call(json!({"action": "list", "count": count}), &c)
                .await
                .unwrap_err();
            assert_eq!(e.code(), "INVALID_ARG_VALUE", "{e}");
            assert!(e.0.contains("count must be between 1 and 50"), "{e}");
            assert!(
                e.0.contains("expected: count: an integer from 1 to 50"),
                "{e}"
            );
            assert!(e.0.contains("hint: Call mail(action=\"list\")"), "{e}");
            assert_eq!(e.to_json()["received"]["count"], count);
        }
    }

    #[test]
    fn an_action_needing_a_message_names_the_call_that_finds_one() {
        let e = message_id(None, None).unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG", "{e}");
        assert!(e.0.contains("needs uid or id"), "{e}");
        assert!(
            e.0.contains("hint: Call mail(action=\"list\")"),
            "the hint names the call that lists ids: {e}"
        );
        let e = message_id(None, Some("two words")).unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE", "{e}");
        assert!(e.0.contains("no spaces"), "{e}");
        assert!(e.0.contains("hint: Call mail(action=\"list\")"), "{e}");
        assert_eq!(e.to_json()["received"]["id"], "two words");

        let e = need(&None, "to", "send").unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG", "{e}");
        assert!(
            e.0.contains("send is missing required argument(s): to"),
            "{e}"
        );
        assert!(e.0.contains("account=\"…\", to=\"…\""), "{e}");
        let e = need(&Some("  ".to_owned()), "file", "attachment").unwrap_err();
        assert!(
            e.0.contains("hint: Call mail(action=\"attachments\""),
            "the hint names the call that lists file names: {e}"
        );
    }

    #[test]
    fn a_failure_from_the_desk_becomes_the_next_move() {
        for (line, code, needle) in [
            ("the address is not signed in", "AUTH_REQUIRED", "accounts"),
            ("this address may not send", "PERMISSION_DENIED", "accounts"),
            (
                "foo@example.com is not one of the lucimail addresses",
                "NOT_FOUND",
                "accounts",
            ),
            (
                "which address should this come from?",
                "AMBIGUOUS_MATCH",
                "account",
            ),
            ("no address can do that", "NOT_CONFIGURED", "LuciMail desk"),
            (
                "lucimail is not available on this host",
                "UPSTREAM_UNAVAILABLE",
                "tell the owner",
            ),
            ("the call took too long", "TOOL_TIMEOUT", "retry once later"),
            (
                "to is not an email address",
                "INVALID_ARG_VALUE",
                "recipient",
            ),
        ] {
            let e = mail_err("send", line.to_owned());
            assert_eq!(e.code(), code, "{line}");
            assert!(
                e.0.starts_with(&format!("[{code}] lucimail send failed: ")),
                "{e}"
            );
            assert!(e.0.contains("hint: "), "{e}");
            assert!(e.hint().is_some_and(|h| h.contains(needle)), "{line}: {e}");
        }
        let e = mail_err("send", "you are not signed in".to_owned());
        assert!(
            e.0.contains("expected: an `account` whose `connected` is true"),
            "{e}"
        );
    }
}
