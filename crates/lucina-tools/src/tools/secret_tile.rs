//! `secret_tile`: the owner wants to give Lucina a key, a password or a token, so she opens the
//! "Add secret" card in his chat now (web, Mac and iPhone apps). He pastes the value there and it
//! goes straight to Infisical: no model, chat or memory ever has it. She picks the name and the
//! place; the server fills in a place already in use when she leaves it out. Owner turns only.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, Origin, SideEffect, Tool, ToolError, ToolResult};

/// The server's queue of cards, for the owner's own requests.
#[async_trait::async_trait]
pub trait SecretCardOpener: Send + Sync {
    /// Names only, never a value. `Err`: why it was refused, for the model.
    async fn open(&self, session_id: &str, body: Value) -> Result<Value, String>;
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// The secret's name in UPPER_SNAKE, e.g. GOOGLE_MAPS_SERVER_KEY. When an open card or an earlier secret
    /// already names it, use that name.
    name: String,
    /// The Infisical project, e.g. personal or lucina. Leave it out unless he said one or a place in use fits:
    /// the card then goes where this name, or his own secrets, already live.
    #[serde(default)]
    project: Option<String>,
    /// The environment slug, e.g. prod.
    #[serde(default)]
    environment: Option<String>,
    /// The folder, default "/".
    #[serde(default)]
    path: Option<String>,
}

/// The queue's answer: a rule or a field, never a value, so the words stay. The
/// code says what kind of stop it is and the hint what Lucina does next.
fn open_err(msg: String) -> ToolError {
    let l = msg.to_ascii_lowercase();
    let (code, expected, hint) = if l.contains("self-test") {
        (
            "PERMISSION_DENIED",
            None::<String>,
            "These runs may not open a secret card: leave it to a turn of Giuseppe's own.",
        )
    } else if l.contains("too many") {
        (
            "RATE_LIMITED",
            None::<String>,
            "Tell Giuseppe he still has cards open: one at a time, so finish that one first.",
        )
    } else if l.contains("not configured") || l.contains("is off") {
        (
            "NOT_CONFIGURED",
            None::<String>,
            "The cards are off here: tell him, and never ask him to write a value in chat.",
        )
    } else if ["name:", "project:", "environment:", "path:"]
        .iter()
        .any(|p| l.starts_with(p))
    {
        (
            "INVALID_ARG_VALUE",
            Some(msg.clone()),
            "Reissue secret_tile with that field the way it says: a name and a place, never a value.",
        )
    } else {
        (
            "UPSTREAM_ERROR",
            None::<String>,
            "The card could not be opened: tell Giuseppe what the server answered; do not retry in a loop.",
        )
    };
    let mut err = ToolError::diag(code, format!("secret_tile: {msg}"))
        .with_context(json!({"tool": "secret_tile"}))
        .with_hint(hint);
    if let Some(e) = expected {
        err = err.with_expected(e);
    }
    err
}

pub struct SecretCardTool {
    pub opener: Arc<dyn SecretCardOpener>,
}

#[async_trait::async_trait]
impl Tool for SecretCardTool {
    fn name(&self) -> &'static str {
        "secret_tile"
    }
    fn description(&self) -> &'static str {
        "Open the Add secret card in Giuseppe's chat right now, when he wants to give you a key, password or token. \
         He pastes the value in the card and it goes straight to Infisical; you never see it. Pick the name yourself \
         (reuse the name of an open card or an earlier secret when it is the same one) and leave the place out unless \
         you know it. Secrets only ever go to Infisical: never offer an env file, a config file or the chat."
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
            "secret_tile {} {}/{}",
            args["name"].as_str().unwrap_or(""),
            args["project"].as_str().unwrap_or(""),
            args["environment"].as_str().unwrap_or("")
        )
    }
    /// Every answer of this call is an open card in his chat: a refusal (a card is already open,
    /// the cards are off, too many) comes back as an error and is never asked.
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Changed
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        if ctx.origin != Origin::Owner {
            return Err(ToolError::diag(
                "PERMISSION_DENIED",
                "only the owner's own turns open a secret card",
            )
            .with_context(json!({"tool": "secret_tile", "origin": format!("{:?}", ctx.origin)}))
            .with_expected("a turn that came from Giuseppe himself")
            .with_hint(
                "Do not open a card from here: tell him to ask you for the secret in his own chat.",
            ));
        }
        let a: Args = super::args_for("secret_tile", args)?;
        let body = json!({
            "name": a.name, "project": a.project.unwrap_or_default(),
            "environment": a.environment.unwrap_or_default(), "path": a.path.unwrap_or_default(),
        });
        let mut out = self
            .opener
            .open(&ctx.session_id, body)
            .await
            .map_err(open_err)?;
        out["note"] = json!(
            "The card is open at the bottom of his chat. Tell him in one short sentence to paste it there and where it goes. \
             Don't ask for the value and don't mention any file."
        );
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolEnv;
    use std::sync::Arc;

    struct Cards(&'static str);

    #[async_trait::async_trait]
    impl SecretCardOpener for Cards {
        async fn open(&self, _session: &str, _body: Value) -> Result<Value, String> {
            Err(self.0.to_owned())
        }
    }

    fn ctx(origin: Origin) -> Ctx {
        let dir = tempfile::tempdir().unwrap();
        Ctx::new(
            Arc::new(ToolEnv::new(dir.path(), chrono_tz::Europe::Rome)),
            "web",
            "s",
        )
        .owner_turn()
        .with_origin(origin)
    }

    #[tokio::test]
    async fn only_his_own_turn_opens_a_card() {
        let tool = SecretCardTool {
            opener: Arc::new(Cards("no such project")),
        };
        let e = tool
            .call(json!({"name": "GOOGLE_MAPS_SERVER_KEY"}), &ctx(Origin::Mcp))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "PERMISSION_DENIED");
        assert_eq!(e.to_json()["context"]["origin"], "Mcp");
        assert!(
            e.to_string().contains("hint: Do not open a card from here"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn the_cards_answer_becomes_a_stop_with_a_next_move() {
        let his = ctx(Origin::Owner);
        let args = json!({"name": "GOOGLE_MAPS_SERVER_KEY", "project": "maps"});
        let e = SecretCardTool {
            opener: Arc::new(Cards("the owner already has too many secret requests open")),
        }
        .call(args.clone(), &his)
        .await
        .unwrap_err();
        assert_eq!(e.code(), "RATE_LIMITED");
        assert!(
            e.to_string()
                .contains("hint: Tell Giuseppe he still has cards open"),
            "{e}"
        );
        let e = SecretCardTool {
            opener: Arc::new(Cards("project: letters, digits, _ . @ -")),
        }
        .call(args, &his)
        .await
        .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE");
        assert!(
            e.to_string()
                .contains("expected: project: letters, digits, _ . @ -"),
            "{e}"
        );
        assert!(
            e.to_string()
                .contains("hint: Reissue secret_tile with that field"),
            "{e}"
        );
        // A field that is not there never reaches the queue.
        let e = SecretCardTool {
            opener: Arc::new(Cards("unused")),
        }
        .call(json!({"project": "maps"}), &his)
        .await
        .unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG");
        assert!(
            e.to_string()
                .contains("hint: Reissue the call with `name` set"),
            "{e}"
        );
    }
}
