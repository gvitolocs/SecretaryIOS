//! `secrets_status` and `secrets_audit`: what the owner may know about
//! Lucina's secrets. Names, set or missing, last change (rotation), last
//! use and by which tool, and the audit log. Never a value: there is no tool
//! that returns one. Owner only ([`crate::OWNER_ONLY_TOOLS`]).

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

const NOT_CONFIGURED: &str =
    "secrets are not configured on this host (LUCINA_SECRETS_CONFIG is not set)";

/// An Infisical failure, described by its kind. The secrets crate's own text is
/// never copied: an HTTP error carries the response body and a config error a
/// file path, and neither may reach the model.
fn secret_err(tool: &str, e: lucina_secrets::SecretError) -> ToolError {
    let (code, what, hint) = match &e {
        lucina_secrets::SecretError::Unauthorized(_) => (
            "AUTH_REQUIRED",
            "Infisical refused this host's machine identity".to_owned(),
            "Tell Giuseppe the machine identity is refused and needs renewing; do not retry the call.".to_owned(),
        ),
        lucina_secrets::SecretError::Http(s, _) => {
            let hint = if *s == 401 || *s == 403 {
                "Tell Giuseppe the machine identity was rejected by Infisical (401/403); do not retry."
            } else {
                "Tell Giuseppe what Infisical answered; only retry once when the reason says the call itself was wrong."
            };
            (
                super::http_status_code(*s),
                format!("Infisical answered {s}"),
                hint.to_owned(),
            )
        }
        lucina_secrets::SecretError::Network(_) => (
            "UPSTREAM_UNAVAILABLE",
            "Infisical could not be reached from this host".to_owned(),
            "Tell Giuseppe Infisical is unreachable now; offer to try once later, do not loop.".to_owned(),
        ),
        lucina_secrets::SecretError::Config(_) | lucina_secrets::SecretError::NotConfigured(_) => (
            "NOT_CONFIGURED",
            NOT_CONFIGURED.to_owned(),
            "Secrets are off here: say so, and never ask Giuseppe to paste a value into chat.".to_owned(),
        ),
        lucina_secrets::SecretError::Denied(..) | lucina_secrets::SecretError::OutOfScope(_) => (
            "PERMISSION_DENIED",
            "the secrets skill refused this request".to_owned(),
            "This is outside what Lucina may read: tell Giuseppe and stop; he can change the secrets config himself.".to_owned(),
        ),
        _ => (
            "UPSTREAM_ERROR",
            "the secret store could not answer".to_owned(),
            "Tell Giuseppe the secret store failed and move on; do not retry in a loop.".to_owned(),
        ),
    };
    ToolError::diag(code, format!("{tool} failed: {what}"))
        .with_context(json!({"tool": tool, "upstream_code": e.code()}))
        .with_expected(
            "Infisical configured for this host and reachable, with a valid machine identity",
        )
        .with_hint(hint)
}

#[derive(Deserialize, JsonSchema)]
struct StatusArgs {}

pub struct SecretsStatusTool;

#[async_trait::async_trait]
impl Tool for SecretsStatusTool {
    fn name(&self) -> &'static str {
        "secrets_status"
    }
    fn description(&self) -> &'static str {
        "Lucina's secrets in Infisical (owner only): each secret's name, whether it is set, when it last \
         changed (rotation), when and by which tool it was last used, and which tool settings use it. \
         It never returns values, and nothing else can: if the owner asks for a password, token or key, \
         say you cannot show secret values and point to Infisical."
    }
    fn parameters(&self) -> Value {
        schema_for::<StatusArgs>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::None
    }
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Nothing
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let _: StatusArgs = super::args_for("secrets_status", args)?;
        let store = ctx.env.secrets.as_ref().ok_or_else(|| {
            ToolError::diag("NOT_CONFIGURED", NOT_CONFIGURED)
                .with_context(json!({"tool": "secrets_status"}))
                .with_hint(
                    "Secrets are off here: tell Giuseppe and never ask him for a value in chat.",
                )
        })?;
        let items = store
            .status()
            .await
            .map_err(|e| secret_err("secrets_status", e))?;
        Ok(json!({
            "folder": store.config().scope_summary(),
            "secrets": items,
            "note": "Names and metadata only; values are never available to Lucina's model.",
        }))
    }
}

#[derive(Deserialize, JsonSchema)]
struct AuditArgs {
    /// How many entries, newest first (default 20, at most 100).
    #[schemars(range(min = 1, max = 100))]
    limit: Option<u32>,
    /// Only this secret name (e.g. "TODOIST_TOKEN").
    name: Option<String>,
    /// Only this tool (e.g. "weather").
    tool: Option<String>,
}

pub struct SecretsAuditTool;

#[async_trait::async_trait]
impl Tool for SecretsAuditTool {
    fn name(&self) -> &'static str {
        "secrets_audit"
    }
    fn description(&self) -> &'static str {
        "The audit log of Lucina's secret use (owner only): when each secret was resolved, by which \
         tool, whether it worked or why not. Names only, never values."
    }
    fn parameters(&self) -> Value {
        schema_for::<AuditArgs>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::None
    }
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Nothing
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: AuditArgs = super::args_for("secrets_audit", args)?;
        let store = ctx
            .env
            .secrets
            .as_ref()
            .ok_or_else(|| {
                ToolError::diag("NOT_CONFIGURED", NOT_CONFIGURED)
                    .with_context(json!({"tool": "secrets_audit"}))
                    .with_hint("Secrets are off here: tell Giuseppe there is no audit log to read on this host.")
            })?;
        let entries = store.audit_entries(
            a.limit.unwrap_or(20).clamp(1, 100) as usize,
            a.name.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            a.tool.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        );
        Ok(json!({"entries": entries}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Ctx, ToolEnv};
    use std::sync::Arc;

    #[tokio::test]
    async fn off_here_names_the_variable_and_the_next_move() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(
            Arc::new(ToolEnv::new(dir.path(), chrono_tz::Europe::Rome)),
            "web",
            "s",
        );
        let e = SecretsStatusTool.call(json!({}), &ctx).await.unwrap_err();
        assert_eq!(e.code(), "NOT_CONFIGURED");
        assert_eq!(e.to_json()["context"]["tool"], "secrets_status");
        assert!(e.to_string().contains("LUCINA_SECRETS_CONFIG"), "{e}");
        assert!(
            e.to_string()
                .contains("hint: Secrets are off here: tell Giuseppe"),
            "{e}"
        );
        let e = SecretsAuditTool
            .call(json!({"limit": 5}), &ctx)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "NOT_CONFIGURED");
        assert_eq!(e.to_json()["context"]["tool"], "secrets_audit");
    }

    #[test]
    fn an_upstream_body_or_config_path_never_reaches_the_model() {
        let e = secret_err(
            "secrets_status",
            lucina_secrets::SecretError::Http(401, "token infis_leaked_value rejected".into()),
        );
        assert_eq!(e.code(), "AUTH_REQUIRED");
        let s = e.to_string();
        assert!(s.contains("Infisical answered 401"), "{s}");
        assert!(!s.contains("infis_leaked_value"), "{s}");
        assert!(
            s.contains("hint: Tell Giuseppe the machine identity"),
            "{s}"
        );
        let e = secret_err(
            "secrets_audit",
            lucina_secrets::SecretError::Config(
                "/home/nez/.config/lucina-rs/secrets.toml: unknown key".into(),
            ),
        );
        assert_eq!(e.code(), "NOT_CONFIGURED");
        assert!(!e.to_string().contains("secrets.toml"), "{e}");
        assert!(e.to_string().contains("context: {"), "{e}");
        assert!(
            e.to_string().contains("expected: Infisical configured"),
            "{e}"
        );
    }
}
