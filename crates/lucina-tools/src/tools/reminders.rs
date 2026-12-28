//! `reminders`: create, list and cancel the owner's reminders.
//!
//! Reads come from `reminders.json`; writes go through the configured
//! [`crate::reminder_writer::ReminderWriter`] (the Node Lucina in phase 1).
//! Cancelling needs the owner's confirmation.

use chrono::Utc;
use lucina_store::parser::{parse_reminder_message, ParseOptions};
use lucina_store::reminders::{
    filter_for_scope, format_confirmation, format_list, CancelOutcome, CreateReminder, Reminder,
};
use lucina_store::timeutil::{iso_ms, parse_js_date};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, Effect, SideEffect, Tool, ToolError, ToolResult};

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Create,
    List,
    Cancel,
}

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Scope {
    Upcoming,
    Today,
}

/// The reminder writer's own failure line, as an AI-first diagnostic. The
/// writer's stable code (`reminders_disabled`, `already_sent`, `due_in_past`,
/// …) stays in the message so readers keep matching it.
fn writer_err(action: &str, msg: String) -> ToolError {
    let l = msg.to_ascii_lowercase();
    let code = if l.contains("disabled")
        || l.contains("unconfigured")
        || l.contains("not configured")
    {
        "NOT_CONFIGURED"
    } else if l.contains("due_in_past") || l.contains("in the past") || l.contains("unparseable") {
        "INVALID_ARG_VALUE"
    } else if l.contains("already_sent") || l.contains("already") {
        "PRECONDITION_FAILED"
    } else if l.contains("not_found") || l.contains("not found") || l.contains("no such") {
        "NOT_FOUND"
    } else if l.contains("unauthorized") || l.contains("forbidden") || l.contains("token") {
        "AUTH_REQUIRED"
    } else if l.contains("unreachable") || l.contains("timed out") || l.contains("timeout") {
        "UPSTREAM_UNAVAILABLE"
    } else {
        "UPSTREAM_ERROR"
    };
    let mut err = ToolError::diag(code, format!("reminders {action} failed: {msg}"))
        .with_context(json!({"tool": "reminders", "action": action}));
    err = match code {
        "NOT_CONFIGURED" => err.with_hint("Reminders are switched off or the owner's chat is missing on this host: tell the owner; do not retry."),
        "INVALID_ARG_VALUE" => err.with_hint("Call reminders(action=\"create\") with a `dueAt` in the future (RFC 3339 with offset, e.g. 2026-10-22T09:30:00+02:00)."),
        "PRECONDITION_FAILED" => err.with_hint("The reminder is no longer cancellable (already delivered): tell the owner; do not call cancel again for it."),
        "NOT_FOUND" => err.with_hint("Call reminders(action=\"list\") to see the reminder ids, then cancel with one of those."),
        "AUTH_REQUIRED" => err.with_hint("Lucina is not allowed to write reminders here: tell the owner to fix the Secretary/Lucina link; do not retry."),
        "UPSTREAM_UNAVAILABLE" => err.with_hint("The reminder writer is not answering: tell the owner the reminder did not change, and retry once later."),
        _ => err.with_hint("Tell the owner the reminder writer refused; check reminders(action=\"list\") once before doing anything else."),
    };
    err
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Args {
    action: Action,
    /// What to remind (create).
    text: Option<String>,
    /// When, ISO 8601 with an offset, in the future (create), e.g. "2026-10-22T09:30:00+02:00".
    due_at: Option<String>,
    /// Instead of dueAt: the owner's own words ("alle 18:30 di chiamare la mamma", "in 2 hours to stretch").
    natural_text: Option<String>,
    /// list: upcoming (default) or today.
    scope: Option<Scope>,
    /// Reminder id (cancel).
    id: Option<String>,
}

fn owner_reminders(ctx: &Ctx) -> Result<Vec<Reminder>, ToolError> {
    let store = ctx.env.reminders.as_ref().ok_or_else(|| {
        ToolError::diag("NOT_CONFIGURED", "reminders are not configured")
            .with_context(json!({"tool": "reminders"}))
            .with_expected("a readable reminders store on this host (LUCINA_REMINDERS_FILE)")
            .with_hint("Reminders are off here: tell the owner, and answer without them. Do not retry this call.")
    })?;
    let chat = ctx.env.owner_chat_id.clone().unwrap_or_default();
    if chat.is_empty() {
        return Ok(Vec::new());
    }
    Ok(store
        .list(true)
        .map_err(|e| {
            ToolError::diag("UPSTREAM_ERROR", format!("reminders unreadable: {e}"))
                .with_context(json!({"tool": "reminders"}))
                .with_hint("The reminders file cannot be read: tell the owner; do not create or cancel anything until it is fixed.")
        })?
        .into_iter()
        .filter(|r| r.chat_id == chat)
        .collect())
}

pub struct RemindersTool;

#[async_trait::async_trait]
impl Tool for RemindersTool {
    fn name(&self) -> &'static str {
        "reminders"
    }
    fn description(&self) -> &'static str {
        "The owner's timed reminders (delivered on Telegram): create one (text + dueAt, or naturalText), list upcoming/today, or cancel one by id."
    }
    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Local
    }
    /// `list` reads his reminders. A create that found the same one already there answers
    /// `created: false`, and a cancel of one already gone answers `cancelled: false` — nothing was
    /// changed either way.
    fn outcome(&self, _: &Value, output: &Value) -> CallOutcome {
        let done = |k: &str| output[k].as_bool() == Some(true);
        if done("created") || done("cancelled") {
            CallOutcome::Changed
        } else {
            CallOutcome::Nothing
        }
    }
    fn needs_confirmation(&self, args: &Value) -> bool {
        args["action"] == "cancel"
    }
    fn summarize(&self, args: &Value) -> String {
        match args["action"].as_str() {
            Some("cancel") => format!("cancel reminder {}", args["id"].as_str().unwrap_or("?")),
            Some("create") => format!(
                "reminder at {}",
                args["dueAt"]
                    .as_str()
                    .or(args["naturalText"].as_str())
                    .unwrap_or("?")
            ),
            _ => "list reminders".into(),
        }
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: Args = super::args_for("reminders", args)?;
        let env = &ctx.env;
        let tz = env.time_zone;
        match a.action {
            Action::List => {
                let all = owner_reminders(ctx)?;
                let today = a.scope == Some(Scope::Today);
                let mut pending = filter_for_scope(&all, today, tz, ctx.now);
                pending.sort_by_key(|r| r.due());
                ctx.push_effect(Effect::RemindersListed);
                Ok(json!({
                    "timeZone": tz.name(),
                    "reminders": pending.iter().map(Reminder::public).collect::<Vec<_>>(),
                    "formatted": format_list(&all, tz, &env.persona, today, ctx.now),
                }))
            }
            Action::Create => {
                if !env.reminders_enabled {
                    return Err(ToolError::diag(
                        "NOT_CONFIGURED",
                        "reminders are disabled on this host",
                    )
                    .with_context(json!({"tool": "reminders", "action": "create"}))
                    .with_expected("LUCINA_REMINDERS=1 (or the secretary-server writer) on this host")
                    .with_hint("Reminders are switched off here: tell the owner, and offer to note it instead. Do not retry."));
                }
                let chat = env
                    .owner_chat_id
                    .clone()
                    .filter(|c| !c.is_empty())
                    .ok_or_else(|| {
                        ToolError::diag(
                            "NOT_CONFIGURED",
                            "no owner Telegram chat is configured, so a reminder has nowhere to be delivered",
                        )
                        .with_context(json!({"tool": "reminders", "action": "create"}))
                        .with_expected("LUCINA_OWNER_CHAT_ID set to the owner's Telegram chat")
                        .with_hint("Tell the owner reminders need his Telegram chat configured; do not retry this call.")
                    })?;
                let writer = env.reminder_writer.as_ref().ok_or_else(|| {
                    ToolError::diag("NOT_CONFIGURED", "reminder writes are not configured")
                        .with_context(json!({"tool": "reminders", "action": "create"}))
                        .with_expected("a reminder writer (LUCINA_REMINDER_URL / the Node Lucina, or the Lucina secret)")
                        .with_hint("Only reading is possible here: tell the owner reminders cannot be created on this host.")
                })?;
                let (text, due) = match (a.due_at.as_deref(), a.natural_text.as_deref()) {
                    (Some(d), _) => {
                        let text = a
                            .text
                            .clone()
                            .map(|t| t.trim().to_owned())
                            .filter(|t| !t.is_empty())
                            .ok_or_else(|| {
                                ToolError::diag(
                                    "MISSING_REQUIRED_ARG",
                                    "reminders create with dueAt is missing required argument(s): text",
                                )
                                .with_context(json!({"tool": "reminders", "action": "create"}))
                                .with_expected("field `text`: what to remind him of, e.g. \"call mum\"")
                                .with_hint("Call reminders(action=\"create\", text=\"…\", dueAt=\"2026-10-22T09:30:00+02:00\").")
                            })?;
                        let has_offset = d.ends_with('Z')
                            || d.len() > 19 && matches!(d.as_bytes()[d.len() - 6], b'+' | b'-');
                        if !has_offset {
                            return Err(ToolError::diag(
                                "INVALID_ARG_VALUE",
                                "dueAt needs a UTC offset, e.g. 2026-10-22T09:30:00+02:00",
                            )
                            .with_context(json!({"tool": "reminders", "action": "create", "argument": "dueAt"}))
                            .with_received(json!({"dueAt": d}))
                            .with_expected("RFC 3339 date-time with an offset: \"2026-10-22T09:30:00+02:00\", or UTC as \"…Z\"")
                            .with_hint(format!("Pass dueAt with the owner's offset, or use naturalText (\"{d} to …\") and let Lucina parse it.")));
                        }
                        let due = parse_js_date(d).ok_or_else(|| {
                            ToolError::diag(
                                "INVALID_ARG_VALUE",
                                "dueAt is not a valid ISO 8601 time",
                            )
                            .with_context(json!({"tool": "reminders", "action": "create", "argument": "dueAt"}))
                            .with_received(json!({"dueAt": d}))
                            .with_expected("\"YYYY-MM-DDTHH:MM:SS+HH:MM\" (or \"…Z\")")
                            .with_hint("Call reminders(action=\"create\", text=\"…\", dueAt=\"2026-10-22T09:30:00+02:00\"), or pass naturalText instead.")
                        })?;
                        (text, due)
                    }
                    (None, Some(nat)) => {
                        let p = parse_reminder_message(
                            nat,
                            &ParseOptions {
                                tz,
                                default_hour: env.reminder_default_hour,
                                default_minute: env.reminder_default_minute,
                                now: ctx.now,
                            },
                        )
                        .map_err(|e| {
                            ToolError::diag(
                                "INVALID_ARG_VALUE",
                                format!("could not parse the reminder ({e}); pass text and dueAt"),
                            )
                            .with_context(json!({"tool": "reminders", "action": "create", "argument": "naturalText"}))
                            .with_received(json!({"naturalText": nat}))
                            .with_expected("naturalText with a time in the owner's words (\"alle 18:30 di chiamare la mamma\", \"in 2 hours to stretch\"), or `text` + `dueAt`")
                            .with_hint("Call reminders(action=\"create\", text=\"…\", dueAt=\"2026-10-22T09:30:00+02:00\") with the time stated in ISO 8601.")
                        })?;
                        (
                            a.text
                                .clone()
                                .filter(|t| !t.trim().is_empty())
                                .unwrap_or(p.text),
                            p.due_at,
                        )
                    }
                    (None, None) => {
                        return Err(ToolError::diag(
                            "MISSING_REQUIRED_ARG",
                            "reminders create is missing required argument(s): dueAt (or naturalText)",
                        )
                        .with_context(json!({"tool": "reminders", "action": "create"}))
                        .with_expected("field `dueAt`: ISO 8601 with offset (\"2026-10-22T09:30:00+02:00\"), or field `naturalText`: the owner's own words (\"in 2 hours to stretch\")")
                        .with_hint("Call reminders(action=\"create\", text=\"…\", dueAt=\"…\"), or reminders(action=\"create\", naturalText=\"alle 18:30 di chiamare la mamma\")."));
                    }
                };
                if due <= Utc::now() {
                    return Err(ToolError::diag(
                        "INVALID_ARG_VALUE",
                        "due_in_past: the reminder time is not in the future",
                    )
                    .with_context(json!({"tool": "reminders", "action": "create", "argument": "dueAt"}))
                    .with_received(json!({"dueAt": iso_ms(due), "now": iso_ms(ctx.now)}))
                    .with_expected("a dueAt strictly after now, with the owner's UTC offset")
                    .with_hint(format!(
                        "It is now {} in {}; recompute the date in his zone and call reminders(action=\"create\") with a future dueAt.",
                        ctx.now.with_timezone(&tz).format("%Y-%m-%d %H:%M"),
                        tz.name()
                    )));
                }
                let (created, reminder) = writer
                    .create(CreateReminder {
                        text,
                        due_at: iso_ms(due),
                        chat_id: chat,
                        user_peer_id: env.owner_peer_id.clone(),
                        user_label: env.user_label.clone(),
                        persona: env.persona.clone(),
                        time_zone: tz.name().to_owned(),
                        dedupe_key: None,
                        source: "secretary".into(),
                    })
                    .await
                    .map_err(|e| writer_err("create", e.to_string()))?;
                let confirmation = format_confirmation(&reminder, tz);
                ctx.push_effect(Effect::ReminderCreated {
                    reminder: reminder.clone(),
                    created,
                });
                Ok(
                    json!({"created": created, "reminder": reminder.public(), "confirmation": confirmation}),
                )
            }
            Action::Cancel => {
                let id =
                    a.id.as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ToolError::diag(
                                "MISSING_REQUIRED_ARG",
                                "reminders cancel is missing required argument(s): id",
                            )
                            .with_context(json!({"tool": "reminders", "action": "cancel"}))
                            .with_expected("field `id`: a reminder id from reminders(action=\"list\")")
                            .with_hint("Call reminders(action=\"list\") (or \"today\") first and pass the reminder's `id`.")
                        })?;
                let writer = env.reminder_writer.as_ref().ok_or_else(|| {
                    ToolError::diag("NOT_CONFIGURED", "reminder writes are not configured")
                        .with_context(json!({"tool": "reminders", "action": "cancel", "id": id}))
                        .with_expected("a reminder writer (LUCINA_REMINDER_URL / the Node Lucina, or the Lucina secret)")
                        .with_hint("Reminders cannot be cancelled on this host: tell the owner he can cancel it in his own reminder list.")
                })?;
                let chat = env.owner_chat_id.clone().unwrap_or_default();
                match writer
                    .cancel(id, &chat)
                    .await
                    .map_err(|e| writer_err("cancel", e.to_string()))?
                {
                    CancelOutcome::Cancelled(r) => {
                        ctx.push_effect(Effect::ReminderCancelled {
                            reminder: r.clone(),
                        });
                        Ok(json!({"cancelled": true, "reminder": r.public()}))
                    }
                    CancelOutcome::AlreadyCancelled(r) => {
                        Ok(json!({"cancelled": false, "reminder": r.public()}))
                    }
                    CancelOutcome::AlreadySent(_) => Err(ToolError::diag(
                        "PRECONDITION_FAILED",
                        "already_sent: that reminder was already delivered",
                    )
                    .with_context(json!({"tool": "reminders", "action": "cancel", "id": id}))
                    .with_expected("a reminder whose status is \"pending\"")
                    .with_hint("It is too late to cancel: tell the owner. Call reminders(action=\"list\") to see what is still pending.")),
                    CancelOutcome::NotFound => Err(ToolError::diag(
                        "NOT_FOUND",
                        format!("reminder_not_found: there is no pending reminder with id {id} in this chat"),
                    )
                    .with_context(json!({"tool": "reminders", "action": "cancel", "id": id}))
                    .with_expected("an `id` from reminders(action=\"list\")")
                    .with_hint("Call reminders(action=\"list\") to read the reminder ids, then cancel with one of those.")),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolEnv;
    use std::sync::Arc;

    /// A host with a readable reminder file; `writes` also has a writer.
    fn env(dir: &std::path::Path, writes: bool) -> Arc<ToolEnv> {
        let mut e = crate::ToolEnv::new(dir, chrono_tz::Europe::Rome);
        e.reminders = Some(Arc::new(lucina_store::reminders::ReminderStore::new(
            dir.join("reminders.json"),
            500,
        )));
        e.owner_chat_id = Some("42".into());
        e.reminders_enabled = writes;
        if writes {
            e.reminder_writer = Some(Arc::new(crate::reminder_writer::LocalWriter(
                e.reminders.clone().unwrap(),
            )));
        }
        Arc::new(e)
    }

    #[tokio::test]
    async fn reminders_off_here_name_the_setting_and_the_next_move() {
        let dir = tempfile::tempdir().unwrap();
        // ToolEnv's default keeps reminders enabled: this host switched them
        // off and has no store to read either.
        let mut bare = crate::ToolEnv::new(dir.path(), chrono_tz::Europe::Rome);
        bare.reminders_enabled = false;
        let c = Ctx::new(Arc::new(bare), "telegram", "s");

        let e = RemindersTool
            .call(json!({"action": "list"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "NOT_CONFIGURED", "{e}");
        assert!(e.0.contains("reminders are not configured"), "{e}");
        assert!(
            e.0.contains(
                "expected: a readable reminders store on this host (LUCINA_REMINDERS_FILE)"
            ),
            "{e}"
        );
        assert!(e.0.contains("hint: Reminders are off here"), "{e}");

        let e = RemindersTool
            .call(
                json!({"action": "create", "text": "call mum", "dueAt": "2030-01-01T09:00:00+01:00"}),
                &c,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "NOT_CONFIGURED", "{e}");
        assert!(e.0.contains("reminders are disabled on this host"), "{e}");
        assert!(e.0.contains("LUCINA_REMINDERS=1"), "{e}");
        assert!(e.0.contains("hint: Reminders are switched off here"), "{e}");

        let e = RemindersTool
            .call(json!({"action": "day_r18"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "UNKNOWN_ACTION", "{e}");
    }

    #[tokio::test]
    async fn a_reminder_without_a_time_is_an_argument_not_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let c = Ctx::new(env(dir.path(), true), "telegram", "s");

        let e = RemindersTool
            .call(json!({"action": "create", "text": "call mum"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG", "{e}");
        assert!(e.0.contains("dueAt (or naturalText)"), "{e}");
        assert!(
            e.0.contains("expected: field `dueAt`: ISO 8601 with offset"),
            "{e}"
        );
        assert!(
            e.0.contains("hint: Call reminders(action=\"create\", text=\"…\", dueAt=\"…\")"),
            "{e}"
        );

        let e = RemindersTool
            .call(
                json!({"action": "create", "text": "call mum", "dueAt": "2030-01-01T09:00:00"}),
                &c,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE", "{e}");
        assert!(e.0.contains("dueAt needs a UTC offset"), "{e}");
        assert_eq!(e.to_json()["received"]["dueAt"], "2030-01-01T09:00:00");

        let e = RemindersTool
            .call(
                json!({"action": "create", "text": "call mum", "dueAt": "2020-01-01T09:00:00+01:00"}),
                &c,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE", "{e}");
        assert!(e.0.contains("due_in_past"), "{e}");
        assert!(e.0.contains("hint: It is now "), "{e}");

        // Natural words that hold no time say so, and name the ISO call instead.
        let e = RemindersTool
            .call(json!({"action": "create", "naturalText": "domani"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE", "{e}");
        assert!(e.0.contains("could not parse the reminder"), "{e}");
        assert!(
            e.0.contains("hint: Call reminders(action=\"create\""),
            "{e}"
        );
    }

    #[tokio::test]
    async fn cancelling_points_at_the_list_and_keeps_the_writers_code() {
        let dir = tempfile::tempdir().unwrap();
        let c = Ctx::new(env(dir.path(), true), "telegram", "s");

        let e = RemindersTool
            .call(json!({"action": "cancel"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG", "{e}");
        assert!(
            e.0.contains("cancel is missing required argument(s): id"),
            "{e}"
        );
        assert!(e.0.contains("expected: field `id`: a reminder id"), "{e}");
        assert!(e.0.contains("hint: Call reminders(action=\"list\")"), "{e}");

        let e = RemindersTool
            .call(json!({"action": "cancel", "id": "r-404"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "NOT_FOUND", "{e}");
        assert!(e.0.contains("reminder_not_found"), "{e}");
        assert!(
            e.0.contains("expected: an `id` from reminders(action=\"list\")"),
            "{e}"
        );
        assert!(
            e.0.contains("hint: Call reminders(action=\"list\") to read the reminder ids"),
            "{e}"
        );

        // Reads work without a writer; a write says what is missing.
        let c = Ctx::new(env(dir.path(), false), "telegram", "s");
        let e = RemindersTool
            .call(json!({"action": "cancel", "id": "r-1"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "NOT_CONFIGURED", "{e}");
        assert!(
            e.0.contains("hint: Reminders cannot be cancelled on this host"),
            "{e}"
        );
    }

    #[test]
    fn the_writers_own_codes_become_the_next_call() {
        for (line, code, needle) in [
            (
                "reminders_disabled (off on this host)",
                "NOT_CONFIGURED",
                "tell the owner",
            ),
            (
                "due_in_past (it was yesterday)",
                "INVALID_ARG_VALUE",
                "dueAt",
            ),
            (
                "already_sent (the owner was told)",
                "PRECONDITION_FAILED",
                "already delivered",
            ),
            ("not_found", "NOT_FOUND", "reminders(action=\"list\")"),
            (
                "unauthorized (bad token)",
                "AUTH_REQUIRED",
                "tell the owner to fix",
            ),
            (
                "reminders unreachable",
                "UPSTREAM_UNAVAILABLE",
                "did not change",
            ),
            (
                "something the writer never said before",
                "UPSTREAM_ERROR",
                "check reminders(action=\"list\") once",
            ),
        ] {
            let e = writer_err("cancel", line.to_owned());
            assert_eq!(e.code(), code, "{line}");
            assert!(
                e.0.starts_with(&format!("[{code}] reminders cancel failed: ")),
                "the writer's own line stays in the message: {e}"
            );
            assert!(e.0.contains("\ncontext: "), "{e}");
            assert!(e.hint().is_some_and(|h| h.contains(needle)), "{line}: {e}");
        }
    }
}
