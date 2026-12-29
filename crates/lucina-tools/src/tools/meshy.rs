//! `meshy`: 3D models with Meshy AI (crate `lucina-meshy`).
//!
//! - `plan` spends nothing: steps, clips, formats and the credit total, plus
//!   today's budget. Lucina shows it and asks "Good to go?".
//! - `text_to_3d`, `image_to_3d`, `remesh`, `texture`, `rig`, `animate`,
//!   `export` spend credits: the call becomes a **pending action** (the
//!   owner's explicit yes, in the app or with the Telegram button) and only
//!   then starts a background job. A plan over the per-plan cap or today's
//!   budget is refused before anyone is asked.
//! - `status` (a job) and `list` (the gallery) are reads.
//! - MCP callers (ChatGPT, Grok, Claude) may only `plan` and `list`.
//!
//! Registered by the server only when `LUCINA_MESHY=true`.

use std::sync::Arc;

use lucina_meshy::{Action, Args, MeshyService, Origin};
use serde_json::{json, Value};

use crate::{CallOutcome, Ctx, Origin as TurnOrigin, SideEffect, Tool, ToolError, ToolResult};

pub struct MeshyTool {
    svc: Arc<MeshyService>,
}

impl MeshyTool {
    pub fn new(svc: Arc<MeshyService>) -> Self {
        Self { svc }
    }
}

fn spends(args: &Value) -> bool {
    args["action"]
        .as_str()
        .and_then(Action::parse)
        .is_some_and(Action::spends)
}

/// What stopped a Meshy call. The service's own words stay (they never carry the
/// key or a signed URL); the code says what kind of stop it is and the hint what
/// to do in the next turn.
fn meshy_err(msg: String) -> ToolError {
    let l = msg.to_ascii_lowercase();
    let (code, hint) = if l.contains("meshy is not configured")
        || l.contains("api_key_file")
        || l.contains("cannot be read")
        || l.contains("chmod")
    {
        (
            "NOT_CONFIGURED",
            "Meshy has no usable key on this host: tell Giuseppe; never ask him to paste one into chat.",
        )
    } else if l.contains("(401)") || l.contains("rejected the api key") {
        (
            "AUTH_REQUIRED",
            "The key was refused or revoked: tell Giuseppe to renew it; do not retry the call.",
        )
    } else if l.contains("not enough meshy credits") || l.contains("(402)") {
        (
            "PERMISSION_DENIED",
            "His Meshy plan has no credits for this: offer a cheaper plan (fewer clips, low_poly, no textures).",
        )
    } else if l.contains("(403)") {
        (
            "PERMISSION_DENIED",
            "Meshy does not allow this for his plan: tell him and stop; do not try another route.",
        )
    } else if l.contains("(404)") || l.contains("no such task or model") {
        (
            "NOT_FOUND",
            "Call meshy(action=\"list\") for the models that are there; a job id comes from a started run.",
        )
    } else if l.contains("(409)") {
        (
            "PRECONDITION_FAILED",
            "It collides with a task still running: tell Giuseppe and wait for that one.",
        )
    } else if l.contains("(422)") || l.contains("could not process") {
        (
            "UPSTREAM_ERROR",
            "Meshy could not work with that input (an unreadable photo, a pose it cannot see): change it and try once.",
        )
    } else if l.contains("rate limit") || l.contains("queue for this account is full") {
        (
            "RATE_LIMITED",
            "Wait the seconds the answer names before calling again; do not loop.",
        )
    } else if l.contains("unreachable") || l.contains("server error") {
        (
            "UPSTREAM_UNAVAILABLE",
            "Meshy is unreachable: tell Giuseppe. After a create, check meshy(action=\"list\") before sending anything again — the task may exist and be charged.",
        )
    } else if l.contains("still running after") {
        (
            "UPSTREAM_UNAVAILABLE",
            "It is still running at Meshy: tell him to wait and call meshy(action=\"status\") later; do not start it again.",
        )
    } else if l.contains("task") && l.contains("failed") {
        (
            "UPSTREAM_ERROR",
            "The task failed at Meshy: tell him what it said and change the prompt or the image before trying again.",
        )
    } else if l.contains("refused to download") || l.contains("download larger than") {
        (
            "UPSTREAM_ERROR",
            "The result could not be brought here; the model stays in his gallery: tell Giuseppe.",
        )
    } else if l.contains("unexpected answer") {
        (
            "UPSTREAM_ERROR",
            "Meshy answered in a way we cannot read: tell Giuseppe; do not retry in a loop.",
        )
    } else {
        (
            "INVALID_ARG_VALUE",
            "Call meshy(action=\"plan\") with the argument the message names; nothing was created or charged.",
        )
    };
    ToolError::diag(code, msg)
        .with_context(json!({"tool": "meshy"}))
        .with_hint(hint)
}

/// The plan's own arguments: what Meshy was asked for, before any request.
fn args_err(msg: String) -> ToolError {
    let l = msg.to_ascii_lowercase();
    let (code, expected) = if l.starts_with("action:") || l.contains("for_action:") {
        (
            "UNKNOWN_ACTION",
            "`action`: one of plan, text_to_3d, image_to_3d, remesh, texture, rig, animate, export, status, list",
        )
    } else {
        (
            "INVALID_ARG_VALUE",
            "the fields meshy documents: action, prompt, image_url or model_id, animations, formats, target_polycount, topology",
        )
    };
    ToolError::diag(code, format!("meshy: {msg}"))
        .with_context(json!({"tool": "meshy"}))
        .with_expected(expected)
        .with_hint("Call meshy(action=\"plan\") with the same arguments first: it spends nothing and shows what the call would do.")
}

fn limit_err(e: lucina_meshy::budget::LimitError) -> ToolError {
    ToolError::diag("PRECONDITION_FAILED", e.to_string())
        .with_context(json!({"tool": "meshy"}))
        .with_expected("a plan that fits the per-plan and daily credit limits")
        .with_hint("Call meshy(action=\"plan\") again with a cheaper plan (fewer clips, low_poly, texture false) and show it to Giuseppe.")
}

#[async_trait::async_trait]
impl Tool for MeshyTool {
    fn name(&self) -> &'static str {
        "meshy"
    }
    fn description(&self) -> &'static str {
        "Make 3D models with Meshy AI: from text or a photo, then remesh (poly count, quad/tri), retexture, \
         rig a humanoid, animate it with library clips (in-place walks and runs by default) and export \
         (GLB always; FBX, USDZ, OBJ, STL for 3D printing, 3MF). Models land in Giuseppe's private gallery. \
         ALWAYS call action=plan first and show the plan (steps, clips with their ids, credits, today's budget) \
         and ask whether to go ahead; spending actions then wait for his explicit yes. Jobs run in the \
         background (2-5 minutes per step) and he is notified when the model is ready; do not claim it is done."
    }
    fn parameters(&self) -> Value {
        crate::schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::External
    }
    /// A spend answers that the job `started` and carries its `jobId`; a started job whose id is
    /// missing is not yet provably his. `plan`, `list` and `status` answer without spending, and a
    /// spend without his yes raises rather than answering.
    fn outcome(&self, _: &Value, output: &Value) -> CallOutcome {
        match (
            output["status"].as_str(),
            output["jobId"].as_str().filter(|s| !s.is_empty()),
        ) {
            (Some("started"), Some(_)) => CallOutcome::Changed,
            (Some("started"), None) => CallOutcome::Unconfirmed,
            _ => CallOutcome::Nothing,
        }
    }
    fn needs_confirmation(&self, args: &Value) -> bool {
        // A plan over the limits is refused by `call` without asking anyone.
        spends(args)
            && Args::from_value(args)
                .ok()
                .and_then(|a| self.svc.estimate(&a).ok())
                .is_some_and(|p| self.svc.check(&p).is_ok())
    }
    fn summarize(&self, args: &Value) -> String {
        match Args::from_value(args)
            .ok()
            .and_then(|a| self.svc.estimate(&a).ok())
        {
            Some(p) if spends(args) => p.summary(),
            _ => format!("meshy {}", args["action"].as_str().unwrap_or("?")),
        }
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a = Args::from_value(&args).map_err(args_err)?;
        let action = a.action().map_err(args_err)?;
        if ctx.origin == TurnOrigin::Mcp && !action.mcp_allowed() {
            return Err(ToolError::diag(
                "PERMISSION_DENIED",
                "refused: via Lucina MCP, Meshy can only plan and list. Spending credits needs Giuseppe's own yes in the Secretary app or on Telegram.",
            )
            .with_context(json!({"tool": "meshy", "action": args["action"].as_str().unwrap_or("?").to_owned()}))
            .with_hint("Call meshy(action=\"plan\") and show him the plan here; he starts it himself in the app."));
        }
        let svc = &self.svc;
        match action {
            Action::List => {
                let models = svc.list(a.limit.unwrap_or(10)).await.map_err(meshy_err)?;
                Ok(json!({"models": models, "count": models.len()}))
            }
            Action::Status => {
                let id = a
                    .job_id
                    .as_deref()
                    .ok_or_else(|| {
                        ToolError::diag("MISSING_REQUIRED_ARG", "meshy status needs `job_id`")
                            .with_context(json!({"tool": "meshy", "action": "status"}))
                            .with_expected("`job_id`: the id meshy returned when the job started")
                            .with_hint("Use the jobId from the call that started it, or call meshy(action=\"list\") for the gallery.")
                    })?;
                svc.job(id).ok_or_else(|| {
                    ToolError::diag("NOT_FOUND", format!("no Meshy job with id {id:?}"))
                        .with_context(json!({"tool": "meshy", "action": "status"}))
                        .with_received(json!({"job_id": id}))
                        .with_expected("`job_id`: a job this host started and still remembers")
                        .with_hint("Call meshy(action=\"list\"): the model is in the gallery even when the job record is gone.")
                })
            }
            Action::Plan => {
                let plan = svc.plan(&a).await.map_err(meshy_err)?;
                let limit = svc.check(&plan).err().map(|e| e.to_string());
                Ok(json!({
                    "plan": plan.to_json(),
                    "text": plan.text(),
                    "budget": svc.budget(),
                    "withinLimits": limit.is_none(),
                    "limit": limit,
                    "spent": 0,
                    "next": if limit.is_none() {
                        "Show this plan (steps, clip ids, credits) and ask whether to go ahead. If he says yes, call meshy again with the same arguments and action set to the planned action."
                    } else {
                        "Over the limit: say so and suggest a cheaper plan (fewer clips, low_poly, no textures). Nothing was spent."
                    },
                }))
            }
            _ => {
                let plan = svc.plan(&a).await.map_err(meshy_err)?;
                svc.check(&plan).map_err(limit_err)?;
                if !ctx.confirmed {
                    return Err(ToolError::diag(
                        "CONFIRMATION_REQUIRED",
                        "not started: spending Meshy credits needs Giuseppe's explicit yes first",
                    )
                    .with_context(json!({"tool": "meshy", "credits": plan.total}))
                    .with_expected("his yes in the Secretary app or on the Telegram button, then the same call again")
                    .with_hint("Call meshy(action=\"plan\") with these arguments, show him the plan and ask; only after his yes repeat this call."));
                }
                let job = svc
                    .start(
                        plan.clone(),
                        Origin {
                            channel: ctx.channel.clone(),
                            session_id: ctx.session_id.clone(),
                            reply_to: None,
                            lang: "en".into(),
                        },
                    )
                    .await
                    .map_err(meshy_err)?;
                Ok(json!({
                    "status": "started",
                    "jobId": job.id,
                    "plan": plan.to_json(),
                    "instruction": "The job runs in the background (a few minutes per step). Say it started and that he will be notified with the model; do not claim it is done.",
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use lucina_llm::{FunctionCall, ToolCall};
    use lucina_meshy::budget::Limits;
    use lucina_meshy::key::{Secret, StaticKey};
    use lucina_meshy::mock::{self, MockConfig};
    use lucina_meshy::{MeshyConfig, MeshyService};
    use lucina_store::{JobStore, TimelineStore};
    use serde_json::json;

    use super::MeshyTool;
    use crate::pending::{PendingStore, DEFAULT_TTL};
    use crate::{Ctx, Registry, Tool, ToolEnv};

    async fn tool(dir: &std::path::Path, limits: Limits) -> (Arc<MeshyTool>, mock::MockHandle) {
        let m = mock::spawn(MockConfig {
            assets: dir.to_owned(),
            polls_to_finish: 1,
            ..MockConfig::default()
        })
        .await
        .unwrap();
        let get = |k: &str| (k == "LUCINA_MESHY").then(|| "true".to_owned());
        let mut cfg = MeshyConfig::from_lookup(&get, dir, chrono_tz::Europe::Rome, None, None);
        cfg.api_base = m.api_base();
        cfg.limits = limits;
        cfg.poll = Duration::from_millis(5);
        cfg.poll_min = Duration::from_millis(1);
        cfg.preview.enabled = false;
        let svc = MeshyService::new(
            cfg,
            Arc::new(StaticKey(Secret::new("msy_tool_test_key_000"))),
            Arc::new(JobStore::new(dir.join("jobs.json"))),
            Arc::new(TimelineStore::new(
                dir.join("timeline.jsonl"),
                1 << 20,
                true,
            )),
        );
        (Arc::new(MeshyTool::new(Arc::new(svc))), m)
    }

    fn ctx(dir: &std::path::Path) -> Ctx {
        Ctx::new(
            Arc::new(ToolEnv::new(dir, chrono_tz::Europe::Rome)),
            "web",
            "secretary_app",
        )
    }

    const KNIGHT: &str =
        r#"{"action": "text_to_3d", "prompt": "a knight", "animations": ["walk", "wave"]}"#;

    #[tokio::test]
    async fn plan_is_free_and_spending_waits_for_a_yes() {
        let dir = tempfile::tempdir().unwrap();
        let (t, m) = tool(dir.path(), Limits::new(60, 60)).await;
        let knight: serde_json::Value = serde_json::from_str(KNIGHT).unwrap();
        assert!(t.needs_confirmation(&knight));
        assert!(!t.needs_confirmation(&json!({"action": "plan", "prompt": "a knight"})));
        assert!(!t.needs_confirmation(&json!({"action": "list"})));
        assert_eq!(t.summarize(&knight), "meshy text_to_3d \"A knight\": preview 20 + refine 10 + rig 5 + animate 6 = 41 credits");
        let c = ctx(dir.path());
        let mut plan_args = knight.clone();
        plan_args["action"] = json!("plan");
        plan_args["for_action"] = json!("text_to_3d");
        let p = t.call(plan_args, &c).await.unwrap();
        assert_eq!(p["plan"]["totalCredits"], 41);
        assert_eq!(
            p["plan"]["clips"][0],
            json!({"actionId": 613, "name": "Casual Walk", "inPlace": true})
        );
        assert_eq!(p["withinLimits"], true);
        assert_eq!(p["budget"]["leftToday"], 60);
        // unconfirmed spending never reaches Meshy
        let err = t.call(knight.clone(), &c).await.unwrap_err();
        assert!(err.0.contains("explicit yes"), "{err}");
        assert_eq!(err.code(), "CONFIRMATION_REQUIRED");
        assert!(err.0.contains("hint: Call meshy(action=\"plan\")"), "{err}");
        assert_eq!(err.to_json()["context"]["credits"], 41);
        assert_eq!(m.creates("/openapi/v2/text-to-3d"), 0);
        // confirmed: a background job starts
        let ok = t.call(knight, &ctx(dir.path()).confirmed()).await.unwrap();
        assert_eq!(ok["status"], "started");
        assert!(ok["jobId"].is_string());
    }

    /// The table of this tool's own answers (fix 9, decision 8): the row `ok["jobId"].is_string()`
    /// above is the same fact the `Unconfirmed` row of this table pins.
    #[tokio::test]
    async fn meshy_outcome_table() {
        let dir = tempfile::tempdir().unwrap();
        let (t, _m) = tool(dir.path(), Limits::new(60, 60)).await;
        let rows: &[(
            &str,
            serde_json::Value,
            serde_json::Value,
            crate::CallOutcome,
        )] = &[
            // A plan spends nothing (meshy.rs:238).
            (
                "plan",
                json!({"action": "plan"}),
                json!({"plan": {"totalCredits": 41}, "text": "…", "spent": 0, "withinLimits": true}),
                crate::CallOutcome::Nothing,
            ),
            // The gallery and a job's state are reads (meshy.rs:215).
            (
                "list",
                json!({"action": "list"}),
                json!({"models": [{"id": "m1"}], "count": 1}),
                crate::CallOutcome::Nothing,
            ),
            (
                "status",
                json!({"action": "status", "job_id": "j1"}),
                json!({"jobId": "j1", "state": "running", "credits": 41}),
                crate::CallOutcome::Nothing,
            ),
            // A spend that started, with the job that proves it (meshy.rs:276).
            (
                "started",
                json!({"action": "text_to_3d"}),
                json!({"status": "started", "jobId": "j1", "plan": {}}),
                crate::CallOutcome::Changed,
            ),
            // Started with no job id: the credits went and the job cannot be named (decision 2), so
            // the row the `ok["jobId"].is_string()` assertion above is the same fact.
            (
                "started, empty id",
                json!({"action": "text_to_3d"}),
                json!({"status": "started", "jobId": ""}),
                crate::CallOutcome::Unconfirmed,
            ),
            (
                "started, no id field",
                json!({"action": "text_to_3d"}),
                json!({"status": "started"}),
                crate::CallOutcome::Unconfirmed,
            ),
        ];
        for (what, args, out, want) in rows {
            assert_eq!(t.outcome(args, out), *want, "row: {what}");
        }
    }

    #[tokio::test]
    async fn over_the_cap_is_refused_without_asking() {
        let dir = tempfile::tempdir().unwrap();
        let (t, m) = tool(dir.path(), Limits::new(60, 30)).await;
        let knight: serde_json::Value = serde_json::from_str(KNIGHT).unwrap();
        assert!(
            !t.needs_confirmation(&knight),
            "no pending action for a plan over the cap"
        );
        let err = t
            .call(knight, &ctx(dir.path()).confirmed())
            .await
            .unwrap_err();
        assert!(err.0.contains("30-credit limit"), "{err}");
        assert_eq!(err.code(), "PRECONDITION_FAILED");
        assert!(
            err.0
                .contains("hint: Call meshy(action=\"plan\") again with a cheaper plan"),
            "{err}"
        );
        assert_eq!(m.creates("/openapi/v2/text-to-3d"), 0);
    }

    #[tokio::test]
    async fn mcp_callers_can_only_plan_and_list() {
        let dir = tempfile::tempdir().unwrap();
        let (t, m) = tool(dir.path(), Limits::new(60, 60)).await;
        let mcp = || ctx(dir.path()).with_origin(crate::Origin::Mcp).confirmed();
        let knight: serde_json::Value = serde_json::from_str(KNIGHT).unwrap();
        for a in [knight.clone(), json!({"action": "status", "job_id": "x"})] {
            let err = t.call(a, &mcp()).await.unwrap_err();
            assert!(err.0.contains("only plan and list"), "{err}");
            assert_eq!(err.code(), "PERMISSION_DENIED");
            assert!(err.0.contains("hint: Call meshy(action=\"plan\")"), "{err}");
        }
        assert!(t
            .call(json!({"action": "plan", "prompt": "a knight"}), &mcp())
            .await
            .is_ok());
        // through the agent loop: refused, and no pending action to confirm later
        let mut reg = Registry::new();
        reg.register(t.clone()).unwrap();
        let pending = PendingStore::memory(DEFAULT_TTL);
        let call = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "meshy".into(),
                arguments: knight.to_string(),
            },
        };
        let c = ctx(dir.path()).with_origin(crate::Origin::Mcp);
        let rec = crate::agent::handle_call_for_test(&reg, &call, &c, &pending).await;
        assert!(!rec.ok);
        assert!(rec.output["error"].as_str().unwrap().contains("Lucina MCP"));
        assert!(pending.current("secretary_app", c.now).is_none());
        assert_eq!(m.creates("/openapi/v2/text-to-3d"), 0);
        // the owner's own turn gets a pending action instead
        let own = ctx(dir.path());
        let rec = crate::agent::handle_call_for_test(&reg, &call, &own, &pending).await;
        assert!(rec.pending.is_some());
        assert_eq!(rec.output["status"], "awaiting_confirmation");
        assert!(rec.output["action"]
            .as_str()
            .unwrap()
            .contains("41 credits"));
    }

    #[tokio::test]
    async fn a_status_without_a_job_says_where_ids_come_from() {
        let dir = tempfile::tempdir().unwrap();
        let (t, _m) = tool(dir.path(), Limits::new(60, 60)).await;
        let c = ctx(dir.path());
        let e = t.call(json!({"action": "status"}), &c).await.unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG");
        assert_eq!(e.to_json()["context"]["action"], "status");
        assert!(
            e.0.contains("expected: `job_id`: the id meshy returned when the job started"),
            "{e}"
        );
        let e = t
            .call(json!({"action": "status", "job_id": "j-nope"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "NOT_FOUND");
        assert!(e.0.contains("hint: Call meshy(action=\"list\")"), "{e}");
        // An action that is not one of theirs is named as such.
        let e = t.call(json!({"action": "sculpt"}), &c).await.unwrap_err();
        assert_eq!(e.code(), "UNKNOWN_ACTION");
        assert!(e.0.contains("expected: `action`: one of plan"), "{e}");
    }
}
