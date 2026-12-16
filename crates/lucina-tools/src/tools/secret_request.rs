//! `secret_request`: Lucina asks the owner for a secret **by name**. A card opens in his chat in
//! the Secretary app: he pastes the value there, presses OK, and it goes straight to Infisical.
//! The value never comes back here, so it can't reach the model. The server owns the queue (one
//! card at a time) and registers this tool on owner turns only.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, Ctx, SideEffect, Tool, ToolError, ToolResult};

/// Where a request goes: the server's queue of cards.
#[async_trait::async_trait]
pub trait SecretAsker: Send + Sync {
    /// A body of names (never a value). `Err`: why it was refused, for the model.
    async fn ask(&self, session_id: &str, body: Value) -> Result<Value, String>;
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// The secret's name, e.g. GBGO_WIFI_PSK: letters, digits, _ . @ -
    name: String,
    /// The Infisical project, by name or slug.
    project: String,
    /// The environment slug, e.g. prod.
    environment: String,
    /// The folder, default "/".
    #[serde(default)]
    path: Option<String>,
    /// Why it is needed, one line. The owner reads it on the card. Never a value.
    reason: String,
    /// The project doesn't exist yet: the card also offers to create it.
    #[serde(default)]
    new_project: bool,
}

/// The queue's answer. Its body is names, never a value, so the words stay; the
/// code says what kind of stop it is and the hint what Lucina does next.
fn ask_err(msg: String) -> ToolError {
    let l = msg.to_ascii_lowercase();
    let (code, expected, hint) = if l.contains("self-test") {
        (
            "PERMISSION_DENIED",
            None::<String>,
            "These runs may not ask the owner for a secret: leave it to a turn of his own.",
        )
    } else if l.contains("too many") {
        (
            "RATE_LIMITED",
            None::<String>,
            "Tell Giuseppe he still has cards open and finish those before another is asked for.",
        )
    } else if l.contains("not configured") || l.contains("is off") {
        (
            "NOT_CONFIGURED",
            None::<String>,
            "The cards are off here: tell him, and never ask him to write a value in chat.",
        )
    } else if ["name:", "project:", "environment:", "path:", "reason:"]
        .iter()
        .any(|p| l.starts_with(p))
    {
        (
            "INVALID_ARG_VALUE",
            Some(msg.clone()),
            "Reissue secret_request with that field the way it says: names only, never a value.",
        )
    } else {
        (
            "UPSTREAM_ERROR",
            None::<String>,
            "The card could not be queued: tell Giuseppe what the server answered; do not retry in a loop.",
        )
    };
    let mut err = ToolError::diag(code, format!("secret_request: {msg}"))
        .with_context(json!({"tool": "secret_request"}))
        .with_hint(hint);
    if let Some(e) = expected {
        err = err.with_expected(e);
    }
    err
}

pub struct SecretRequestTool {
    pub asker: Arc<dyn SecretAsker>,
}

#[async_trait::async_trait]
impl Tool for SecretRequestTool {
    fn name(&self) -> &'static str {
        "secret_request"
    }
    fn description(&self) -> &'static str {
        "Ask Giuseppe for a secret (a password, API key, token) by name. He gets a card in the Secretary app, \
         pastes the value there and presses OK; it goes straight to Infisical and never to you, this chat or \
         your memory. Call it once per secret: he sees one card at a time and the next follows. NEVER ask him \
         to write a secret in chat, on any channel: use this tool. Then say in one short sentence that the card \
         is waiting in the app. You will not see the value; a receipt with the name appears after he saves."
    }
    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Local
    }
    /// Names only.
    fn summarize(&self, args: &Value) -> String {
        format!(
            "secret_request {} {}/{}",
            args["name"].as_str().unwrap_or(""),
            args["project"].as_str().unwrap_or(""),
            args["environment"].as_str().unwrap_or("")
        )
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: Args = super::args_for("secret_request", args)?;
        let mut body = json!({
            "name": a.name, "project": a.project, "environment": a.environment, "reason": a.reason,
            "asking_client": "Lucina", "new_project": a.new_project,
        });
        if let Some(p) = a.path {
            body["path"] = json!(p);
        }
        let answer = self
            .asker
            .ask(&ctx.session_id, body)
            .await
            .map_err(ask_err)?;
        let note = match answer["status"].as_str() {
            Some("queued") => "Queued: his card for it follows the one he has open. Tell him the card comes in the app.",
            Some("already_asked") => "He already has this card (or just answered it). Don't ask again.",
            _ => "The card is in his chat in the app. Tell him so in one short sentence; don't ask for the value.",
        };
        Ok(
            json!({"status": answer["status"], "projectKnown": answer["projectKnown"], "note": note}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolEnv;

    struct Queue(&'static str);

    #[async_trait::async_trait]
    impl SecretAsker for Queue {
        async fn ask(&self, _session: &str, _body: Value) -> Result<Value, String> {
            Err(self.0.to_owned())
        }
    }

    fn tool(msg: &'static str) -> SecretRequestTool {
        SecretRequestTool {
            asker: std::sync::Arc::new(Queue(msg)),
        }
    }

    fn ctx() -> Ctx {
        let dir = tempfile::tempdir().unwrap();
        Ctx::new(
            std::sync::Arc::new(ToolEnv::new(dir.path(), chrono_tz::Europe::Rome)),
            "web",
            "s",
        )
    }

    #[tokio::test]
    async fn a_full_card_queue_is_a_stop_the_model_can_act_on() {
        let e = tool("the owner already has too many secret requests open")
            .call(
                json!({"name": "GBGO_WIFI_PSK", "project": "personal", "environment": "prod",
                       "reason": "to join the shop wifi"}),
                &ctx(),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "RATE_LIMITED");
        assert_eq!(e.to_json()["context"]["tool"], "secret_request");
        assert!(
            e.to_string()
                .contains("hint: Tell Giuseppe he still has cards open"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn a_rejected_or_missing_field_names_the_call_that_fixes_it() {
        let good = |reason: Option<&str>| {
            let mut a =
                json!({"name": "GBGO_WIFI_PSK", "project": "personal", "environment": "prod"});
            if let Some(r) = reason {
                a["reason"] = json!(r);
            }
            a
        };
        let e = tool("name: letters, digits, _ . @ -")
            .call(good(Some("to join the shop wifi")), &ctx())
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE");
        assert!(
            e.to_string()
                .contains("expected: name: letters, digits, _ . @ -"),
            "{e}"
        );
        let e = tool("name: letters, digits, _ . @ -")
            .call(good(None), &ctx())
            .await
            .unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG");
        assert!(
            e.to_string()
                .contains("hint: Reissue the call with `reason` set"),
            "{e}"
        );
    }
}
