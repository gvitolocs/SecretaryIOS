//! `about_me`: Lucina's memory about Giuseppe ("About you"). She looks things up in it and keeps it
//! true herself: a new fact he tells her, a change, something that stopped holding, something that was
//! wrong. The summary of what holds is already in her context every turn; this is for detail, history
//! and changes. Owner turns only; never a secret.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, Origin, SideEffect, Tool, ToolError, ToolResult};

/// The server's store.
#[async_trait::async_trait]
pub trait AboutMemory: Send + Sync {
    /// `action`: lookup, add, update, confirm, end, retract. `Err`: why, for the model.
    async fn act(&self, session_id: &str, action: &str, body: Value) -> Result<Value, String>;
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Action {
    /// Find facts by words (empty: all that hold). `history: true` adds what no longer holds.
    Lookup,
    /// Something new about him.
    Add,
    /// A fact changed: new text, category or how long it holds.
    Update,
    /// He said it again, or it is clearly still true.
    Confirm,
    /// It held and stopped holding (moved, finished, ended).
    End,
    /// It was never true ("that's wrong").
    Retract,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    action: Action,
    /// The fact's id, e.g. af-0123456789abcdef (update, confirm, end, retract).
    #[serde(default)]
    id: Option<String>,
    /// The fact in one sentence about him, third person: "He studies X at Aarhus University." Never a password, key or number like an ID.
    #[serde(default)]
    text: Option<String>,
    /// identity, education, work, money, health, home, people, preferences, schedule or other.
    #[serde(default)]
    category: Option<String>,
    /// The last day it holds, YYYY-MM-DD, when it has one.
    #[serde(default)]
    valid_until: Option<String>,
    /// What ends it, when it holds until something happens: "until he graduates".
    #[serde(default)]
    valid_until_condition: Option<String>,
    /// Lookup: words to look for.
    #[serde(default)]
    query: Option<String>,
    /// Lookup: include what no longer holds.
    #[serde(default)]
    history: bool,
    /// End or retract: why, in a few words.
    #[serde(default)]
    reason: Option<String>,
}

pub struct AboutMeTool {
    pub memory: Arc<dyn AboutMemory>,
}

#[async_trait::async_trait]
impl Tool for AboutMeTool {
    fn name(&self) -> &'static str {
        "about_me"
    }
    fn description(&self) -> &'static str {
        "Your memory about Giuseppe as a person (studies, work, money, health, home, people, preferences, schedule). What \
         holds is already in your context; use this to look up detail or history, and to keep it true yourself: add what he \
         tells you about himself, update what changed, end what stopped holding (with the date it holds until when there is \
         one), retract what he says is wrong. One fact per call, a short sentence in the third person. Never a secret: those \
         go to Infisical."
    }
    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Local
    }
    /// `lookup` finds facts and stores nothing; every other action changes his memory, and each of
    /// those answers with the fact it wrote (a failure raises).
    fn outcome(&self, args: &Value, _: &Value) -> CallOutcome {
        if args.get("action").and_then(Value::as_str) == Some("lookup") {
            CallOutcome::Nothing
        } else {
            CallOutcome::Changed
        }
    }
    fn summarize(&self, args: &Value) -> String {
        format!(
            "about_me {} {}",
            args["action"].as_str().unwrap_or(""),
            args["id"].as_str().unwrap_or("")
        )
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        if ctx.origin != Origin::Owner {
            return Err(ToolError::diag(
                "PERMISSION_DENIED",
                "only the owner's own turns read or change the memory about him",
            )
            .with_context(json!({"tool": "about_me", "origin": format!("{:?}", ctx.origin)}))
            .with_expected("an `about_me` call made in one of Giuseppe's own turns (not an MCP client, not a scheduled initiative)")
            .with_hint("Ask Giuseppe directly instead: about_me is closed to this turn, and his memory must not change behind his back."));
        }
        let a: Args = super::args_for("about_me", args)?;
        let action = match a.action {
            Action::Lookup => "lookup",
            Action::Add => "add",
            Action::Update => "update",
            Action::Confirm => "confirm",
            Action::End => "end",
            Action::Retract => "retract",
        };
        let body = json!({
            "id": a.id, "text": a.text, "category": a.category, "validUntil": a.valid_until,
            "validUntilCondition": a.valid_until_condition, "query": a.query, "history": a.history, "reason": a.reason,
        });
        self.memory
            .act(&ctx.session_id, action, body)
            .await
            .map_err(|e| memory_err(action, e))
    }
}

/// The memory server's own words, as an AI-first diagnostic. Its answer never
/// carries a secret value; only its code or short reason.
fn memory_err(action: &str, msg: String) -> ToolError {
    let l = msg.to_ascii_lowercase();
    let (code, hint) = if l.contains("not found")
        || l.contains("no such")
        || l.contains("unknown fact")
    {
        (
            "NOT_FOUND",
            "Call about_me(action=\"lookup\") to read the facts and their ids, then use one of those ids.".to_string(),
        )
    } else if l.contains("already") || l.contains("duplicate") {
        (
            "PRECONDITION_FAILED",
            "That fact is already in his memory: call about_me(action=\"lookup\") and update the existing one instead of adding it again.".to_string(),
        )
    } else if l.contains("secret") || l.contains("password") || l.contains("token") {
        (
            "PERMISSION_DENIED",
            "A secret never goes into the memory about him: keep it with the secrets tools and store only the fact that it exists.".to_string(),
        )
    } else if l.contains("only the owner") || l.contains("forbidden") || l.contains("denied") {
        (
            "PERMISSION_DENIED",
            "This turn may not change his memory: ask Giuseppe in his own chat instead."
                .to_string(),
        )
    } else if l.contains("required")
        || l.contains("needed")
        || l.contains("missing")
        || l.contains("empty")
    {
        (
            "MISSING_REQUIRED_ARG",
            format!("Call about_me(action=\"{action}\") again with the argument the message names; about_me(action=\"lookup\") shows what exists."),
        )
    } else if l.contains("invalid") || l.contains("unknown") || l.contains("must") {
        (
            "INVALID_ARG_VALUE",
            "Fix the argument the message names: about_me(action=\"lookup\") shows the valid ids, categories and dates.".to_string(),
        )
    } else {
        (
            "UPSTREAM_ERROR",
            "Tell the owner his memory could not be read or changed; call about_me(action=\"lookup\") once to see what is there.".to_string(),
        )
    };
    ToolError::diag(
        code,
        format!(
            "about_me {action} failed: {}",
            msg.chars().take(300).collect::<String>()
        ),
    )
    .with_context(json!({"tool": "about_me", "action": action}))
    .with_hint(hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The memory server as it fails: one line back, every time.
    struct Server(&'static str);

    #[async_trait::async_trait]
    impl AboutMemory for Server {
        async fn act(&self, _s: &str, _a: &str, _b: Value) -> Result<Value, String> {
            Err(self.0.to_owned())
        }
    }

    fn tool(err: &'static str, origin: Origin) -> (AboutMeTool, Ctx) {
        let env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Rome);
        (
            AboutMeTool {
                memory: Arc::new(Server(err)),
            },
            Ctx::new(Arc::new(env), "web", "s1").with_origin(origin),
        )
    }

    #[tokio::test]
    async fn a_turn_that_is_not_the_owners_is_closed_and_says_what_unlocks_it() {
        let (t, c) = tool("never reached", Origin::Mcp);
        let e = t
            .call(
                json!({"action": "add", "text": "He studies chemistry."}),
                &c,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "PERMISSION_DENIED", "{e}");
        assert!(e.0.contains("only the owner's own turns"), "{e}");
        assert!(
            e.0.contains("expected: an `about_me` call made in one of Giuseppe's own turns"),
            "{e}"
        );
        assert!(e.0.contains("hint: Ask Giuseppe directly"), "{e}");
        assert_eq!(e.to_json()["context"]["origin"], "Mcp");
    }

    #[tokio::test]
    async fn what_the_memory_server_refuses_becomes_the_next_call() {
        let cases = [
            ("no such fact", "NOT_FOUND", "about_me(action=\"lookup\")"),
            (
                "that fact is already in his memory",
                "PRECONDITION_FAILED",
                "update the existing one",
            ),
            (
                "a secret may not be stored",
                "PERMISSION_DENIED",
                "secrets tools",
            ),
            (
                "only the owner may change this",
                "PERMISSION_DENIED",
                "ask Giuseppe in his own chat",
            ),
            (
                "text is required",
                "MISSING_REQUIRED_ARG",
                "the argument the message names",
            ),
            (
                "category must be one of identity, work",
                "INVALID_ARG_VALUE",
                "the valid ids, categories and dates",
            ),
            (
                "the memory service closed the socket",
                "UPSTREAM_ERROR",
                "lookup\") once",
            ),
        ];
        for (line, code, needle) in cases {
            let (t, c) = tool(line, Origin::Owner);
            let e = t
                .call(
                    json!({"action": "add", "text": "He studies chemistry."}),
                    &c,
                )
                .await
                .unwrap_err();
            assert_eq!(e.code(), code, "{line}");
            assert!(
                e.0.starts_with(&format!("[{code}] about_me add failed: ")),
                "the server's own line stays in the message: {e}"
            );
            assert!(e.0.contains("\ncontext: "), "{e}");
            assert!(e.hint().is_some_and(|h| h.contains(needle)), "{line}: {e}");
        }
    }

    #[tokio::test]
    async fn a_word_the_schema_does_not_know_lists_the_ones_it_does() {
        let (t, c) = tool("never reached", Origin::Owner);
        let e = t.call(json!({"action": "day_r18"}), &c).await.unwrap_err();
        assert_eq!(e.code(), "UNKNOWN_ACTION", "{e}");
        assert!(e.0.contains("expected: one of `lookup`"), "{e}");
        assert!(e.0.contains("hint: Reissue the call"), "{e}");

        // `deny_unknown_fields`: a field that is not in the schema is named.
        let e = t
            .call(json!({"action": "lookup", "colour": "blue"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE", "{e}");
        assert!(e.0.contains("unknown field `colour`"), "{e}");
        assert!(
            e.0.contains("hint: Reissue the call without `colour`"),
            "{e}"
        );
    }
}
