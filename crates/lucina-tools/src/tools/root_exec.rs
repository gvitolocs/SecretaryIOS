//! `root_exec`: Lucina asks to run commands as root on the nezopt host.
//!
//! Nothing runs until Giuseppe approves the exact commands on his phone
//! (Face ID). The tool asks at once and waits in the background; the result
//! arrives as an app notification. See the `lucina-approvals` crate. Not
//! offered to guarded MCP callers ([`crate::NO_MCP_TOOLS`]); registered by the
//! server only when approvals are configured (pinned key present).

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

#[derive(Deserialize, JsonSchema)]
struct Args {
    /// Why these commands are needed (one sentence, shown to Giuseppe on the approval prompt).
    reason: String,
    /// The commands in order. Each command is an argv array: the program first, then every
    /// argument as its own string (no shell, no pipes or `&&`; a path with spaces is one string).
    commands: Vec<Vec<String>>,
}

pub struct RootExecTool;

/// What stopped the approval from being asked for. The approvals crate's text is
/// about the request, never a secret, so it stays.
fn approval_err(e: lucina_approvals::ApprovalError) -> ToolError {
    use lucina_approvals::ApprovalError as E;
    let (code, expected, hint) = match &e {
        E::NotConfigured(_) => (
            "NOT_CONFIGURED",
            None,
            "Root approvals are not set up on this host: tell Giuseppe; change nothing yourself.",
        ),
        E::Invalid(_) => (
            "INVALID_ARG_VALUE",
            Some("each command as an argv array: the program first, then every argument as its own string (no shell, no pipes)"),
            "Reissue root_exec with the commands as argv arrays, and a `reason` he can read on the prompt.",
        ),
        E::Server { status, .. } if matches!(*status, 401 | 403) => (
            "PERMISSION_DENIED",
            None,
            "This host is not allowed to ask for approvals: tell Giuseppe, do not retry in a loop.",
        ),
        E::Server { status, .. } => (
            super::http_status_code(*status),
            None,
            "secretary-server refused the approval: tell Giuseppe what it answered.",
        ),
        E::Http(_) | E::Io(_) => (
            "UPSTREAM_UNAVAILABLE",
            None,
            "secretary-server did not answer: tell Giuseppe no approval was asked for, and try once later.",
        ),
        E::NotFound => (
            "NOT_FOUND",
            None,
            "That approval is gone: tell Giuseppe and, if he still wants it, ask for it again with root_exec.",
        ),
        E::NoGrant => (
            "PRECONDITION_FAILED",
            None,
            "He approved without a grant coming with it: tell him to approve again from the app.",
        ),
        E::Grant(_) => (
            "PERMISSION_DENIED",
            None,
            "The grant covers other commands: tell Giuseppe which ones were refused; do not try another spelling.",
        ),
    };
    let mut err = ToolError::diag(code, e.to_string())
        .with_context(json!({"tool": "root_exec"}))
        .with_hint(hint);
    if let Some(x) = expected {
        err = err.with_expected(x);
    }
    err
}

#[async_trait::async_trait]
impl Tool for RootExecTool {
    fn name(&self) -> &'static str {
        "root_exec"
    }
    fn description(&self) -> &'static str {
        "Ask to run commands as root on the nezopt host (systemd units, installing files under /etc, restarting \
         services). Nothing runs until Giuseppe approves these exact commands on his phone; this call returns at \
         once with an approval id and the result is sent to him as a notification. Never claim the commands ran: \
         say you asked for approval. The commands are argv arrays, not shell strings."
    }
    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Device
    }
    fn summarize(&self, args: &Value) -> String {
        format!(
            "root_exec {} command(s)",
            args["commands"].as_array().map_or(0, Vec::len)
        )
    }
    /// An accepted call has started a root command reaching the machine: the answer is only that the
    /// request waits for his approval (`awaiting_owner_approval`, or `already_waiting_for_approval`), and
    /// the command itself runs later, outside this call, so nothing here says whether it changed anything.
    /// An effect is never hidden — this is the call whose outcome the answer cannot read back, so it is
    /// `Unconfirmed`, not `Nothing`.
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Unconfirmed
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: Args = super::args_for("root_exec", args)?;
        let approvals = ctx.env.approvals.clone().ok_or_else(|| {
            ToolError::diag(
                "NOT_CONFIGURED",
                "root commands are not set up on this host (no approvals configuration)",
            )
            .with_context(json!({"tool": "root_exec"}))
            .with_hint("Root commands cannot be approved here: tell Giuseppe and stop; never run them another way.")
        })?;
        let who = lucina_approvals::Who::lucina(format!(
            "root_exec from chat (channel {}, session {})",
            ctx.channel, ctx.session_id
        ));
        let notifier = Notifier::from_env(ctx);
        let spawned = approvals
            .root_spawn(a.commands, a.reason, who, move |report| async move {
                notifier.send(&report).await;
            })
            .await
            .map_err(approval_err)?;
        Ok(json!({
            "status": if spawned.already_waiting { "already_waiting_for_approval" } else { "awaiting_owner_approval" },
            "approvalId": spawned.id,
            "note": "Not run yet. Giuseppe must approve these exact commands on his phone (Face ID); the result \
                     comes to him as a notification. Tell him you asked, and do not say it is done.",
        }))
    }
}

/// Posts the outcome to the owner's apps (`/v1/notify`, category `system`).
struct Notifier {
    http: reqwest::Client,
    base: Option<String>,
    token_file: Option<std::path::PathBuf>,
}

impl Notifier {
    fn from_env(ctx: &Ctx) -> Self {
        Self {
            http: ctx.env.http.clone(),
            base: ctx
                .env
                .secretary_url
                .as_deref()
                .map(|u| u.trim_end_matches('/').to_owned()),
            token_file: ctx.env.secretary_service_token_file.clone(),
        }
    }

    async fn send(&self, report: &lucina_approvals::RootReport) {
        let (Some(base), Some(file)) = (&self.base, &self.token_file) else {
            return;
        };
        let Some(token) = std::fs::read_to_string(file)
            .ok()
            .map(|t| t.trim().to_owned())
            .filter(|t| t.starts_with("svc_"))
        else {
            return;
        };
        let mut body = report.summary();
        if let Some(s) = report.steps.last().filter(|s| !s.ok) {
            let tail = s.stderr.trim();
            if !tail.is_empty() {
                let tail: String = tail
                    .chars()
                    .rev()
                    .take(200)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                body.push_str(&format!(" {tail}"));
            }
        }
        let mut body: String = body.chars().take(480).collect();
        lucina_secrets::redactor().redact_string(&mut body);
        let mut payload = json!({
            "category": "system",
            "title": "Root commands",
            "body": body,
            "route": "/",
        });
        if let Some(id) = &report.approval_id {
            payload["dedupKey"] = json!(format!("lucina:root:{id}"));
        }
        if let Err(e) = self
            .http
            .post(format!("{base}/v1/notify"))
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await
        {
            tracing::warn!(error = %e.without_url(), "root_exec result notification failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn a_host_without_approvals_says_so_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(
            Arc::new(crate::ToolEnv::new(dir.path(), chrono_tz::Europe::Rome)),
            "web",
            "s",
        );
        let e = RootExecTool
            .call(
                json!({"reason": "restart the unit", "commands": [["systemctl", "restart", "lucina"]]}),
                &ctx,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "NOT_CONFIGURED");
        assert!(e.to_string().contains("no approvals configuration"), "{e}");
        assert!(
            e.to_string()
                .contains("hint: Root commands cannot be approved here"),
            "{e}"
        );
        // A command list that is not argv arrays never reaches the approvals service.
        let e = RootExecTool
            .call(json!({"reason": "restart"}), &ctx)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG");
        assert_eq!(e.to_json()["context"]["tool"], "root_exec");
    }

    #[test]
    fn the_kinds_of_stop_are_told_apart() {
        use lucina_approvals::ApprovalError as E;
        let e = approval_err(E::NotConfigured("no pinned key".into()));
        assert_eq!(e.code(), "NOT_CONFIGURED");
        let e = approval_err(E::Server {
            status: 403,
            code: "denied".into(),
        });
        assert_eq!(e.code(), "PERMISSION_DENIED");
        assert!(
            e.to_string()
                .contains("hint: This host is not allowed to ask for approvals"),
            "{e}"
        );
        let e = approval_err(E::Server {
            status: 404,
            code: "gone".into(),
        });
        assert_eq!(e.code(), "NOT_FOUND");
        let e = approval_err(E::Http("connection refused".into()));
        assert_eq!(e.code(), "UPSTREAM_UNAVAILABLE");
        let e = approval_err(E::Invalid("empty command".into()));
        assert_eq!(e.code(), "INVALID_ARG_VALUE");
        assert!(
            e.to_string()
                .contains("expected: each command as an argv array"),
            "{e}"
        );
    }
}
