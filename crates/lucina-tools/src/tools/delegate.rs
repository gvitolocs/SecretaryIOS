//! `ask_claude`, `ask_grok`, `ask_chatgpt` and the router `delegate`:
//! Lucina hands work to another AI agent on her own (crate
//! `lucina-delegate`). No owner confirmation: her self-review decides, the
//! hard limits hold (no secrets out, no money, depth 1, never from Lucina
//! MCP, code only in a sandbox). The tool waits a few seconds for a quick
//! answer; otherwise the answer arrives as a timeline card.
//! `delegation_jobs` lists the recent jobs; `delegation_cancel` stops a running one ("stop them").

use std::time::Duration;

use lucina_delegate::engine::chat_result;
use lucina_delegate::{AgentId, Kind, Origin, Request, StartOutcome};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

/// The slack TC-C037 §5-D2's formula adds over `judge + inline_wait`, so the call returns its
/// own answer instead of meeting the tool loop's cut.
const HANDOVER_MARGIN: Duration = Duration::from_secs(5);
/// Time kept back from the budget of a live call for writing its answer: the inline wait never
/// runs to the last millisecond of what the turn can afford (§2.4, §2.5).
const ANSWER_MARGIN: Duration = Duration::from_secs(3);
/// Longest an inline wait runs however much time the call has: the turn has to answer too.
const INLINE_WAIT_CAP: Duration = Duration::from_secs(20);

/// The time limit a hand-over asks for: the self-review the engine runs *inside* `start()`
/// plus the inline wait, from the live configuration of this host rather than a constant.
/// Never below the loop's default: a code job also clones its sandbox inside `start()`.
fn handover_limit(d: &lucina_delegate::Delegator) -> Duration {
    let cfg = d.config();
    // Two attempts over the same timeout, not one: `judge::judge` retries when the first answer is
    // invalid and only breaks on an error or a timeout, so a slow-and-invalid review followed by a
    // timing-out one costs the call twice what one attempt is (§2.4, review N5). Asked for one, the
    // call meets the loop's cut inside the second attempt — with the day's call and that agent's
    // whole queue held until the reservation is given back.
    let judge = if cfg.judge {
        Duration::from_secs(cfg.judge_timeout_secs * 2)
    } else {
        Duration::ZERO
    };
    (judge + Duration::from_secs(cfg.inline_wait_secs) + HANDOVER_MARGIN)
        .max(crate::agent::PER_TOOL_TIMEOUT)
}

/// What a call asks the loop to give it: the live formula where delegation is configured.
fn asked_limit(ctx: &Ctx) -> Duration {
    ctx.env
        .delegator
        .as_ref()
        .map_or(crate::agent::PER_TOOL_TIMEOUT, |d| handover_limit(d))
}

/// How long a hand-over may wait inline for the answer (TC-C037 §2.4, §2.5; reviews N6, M1): the
/// delegate's inline wait, capped, and never past what the caller can answer inside. `given` is this
/// call's wall, `turn` what the turn has left of its clock, `spent` what has gone since the call
/// began, `inline_wait` what the delegate offers.
///
/// Half of `given` at most, so a turn with two hand-overs still has the other half for the next one
/// and its answer; and three quarters of what the turn has left at most, because what remains when
/// the wait ends has to carry the answer this round writes *and* a second hand-over's own
/// self-review — that remainder is not slack, it is the turn's last round. The planner path's
/// delegation (the server's `delegation::run`) calls this same function, which is why the rule is a
/// function and not four lines inside the hand-over: whichever path asked for the wait, it cannot
/// outlast the clock it was given.
pub fn handover_wait(
    given: Duration,
    turn: Duration,
    spent: Duration,
    inline_wait: Duration,
) -> Duration {
    let given = given.min(turn - turn / 4);
    let afford = given.saturating_sub(spent + ANSWER_MARGIN);
    inline_wait.min(INLINE_WAIT_CAP).min(afford).min(given / 2)
}

/// The answer about a job this call really started, read from the job record: the finished
/// answer, or the running fact with the job named. Nothing here is a promise about later
/// (TC-C037 §2.5): it is only ever called on a job the store holds.
fn handover_answer(job: &lucina_delegate::types::JobRecord) -> Value {
    let mut v = chat_result(job);
    if job.status == lucina_delegate::types::JobStatus::Running {
        v["instruction"] = json!(format!(
            "Still working: tell the owner you asked {} and name the job ({}); its answer is posted in this chat when it lands. Do not invent the answer.",
            job.agent.label(),
            job.short_id()
        ));
        return v;
    }
    v["instruction"] = json!(if job.error.is_some() {
        // A job that did not finish is not an answer to relay: say it stopped, and why (review N8,
        // §2.5's rule that the call reports only what the store really holds).
        format!(
            "Say plainly that {} did not finish this and why (see error). Do not invent the answer.",
            job.agent.label()
        )
    } else if job.fallback.is_some() {
        "Relay the answer and say plainly which agent answered and why the one asked did not (see fallback)."
            .to_owned()
    } else if job.note_slug.is_some() {
        "Relay the answer briefly, say which agent gave it, and that the full answer is in Notes."
            .to_owned()
    } else {
        "Relay the answer, saying which agent gave it.".to_owned()
    });
    v
}

/// The delegation tools (never offered on Lucina MCP turns).
pub const DELEGATION_TOOLS: &[&str] = &[
    "ask_claude",
    "ask_grok",
    "ask_chatgpt",
    "delegate",
    "delegation_jobs",
    "delegation_cancel",
];

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum KindArg {
    Question,
    Research,
    Analysis,
    Code,
}

impl From<KindArg> for Kind {
    fn from(k: KindArg) -> Self {
        match k {
            KindArg::Question => Kind::Question,
            KindArg::Research => Kind::Research,
            KindArg::Analysis => Kind::Analysis,
            KindArg::Code => Kind::Code,
        }
    }
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum ToArg {
    Auto,
    Claude,
    Grok,
    Chatgpt,
}

#[derive(Deserialize, JsonSchema)]
struct AskArgs {
    /// The task, self-contained, with only the details the agent needs (no
    /// private data beyond that, never passwords or secrets). In English
    /// (or Danish for a Danish task); the answer comes back in English or Danish.
    task: String,
    /// question (default), research, analysis or code.
    kind: Option<KindArg>,
    /// Code only: a repo under /home/nez/Projects to work on (as a sandbox
    /// clone on branch lucina/<job>; never main).
    workspace: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct DelegateArgs {
    /// auto (default: Grok for live web and X/news research, Claude for code
    /// and long analysis, ChatGPT for general second opinions), or an agent.
    to: Option<ToArg>,
    /// The task, self-contained and minimal (no secrets, no private data
    /// the agent does not need).
    task: String,
    /// question, research, analysis or code.
    kind: KindArg,
    /// Code only: a repo under /home/nez/Projects (worked on as a sandbox clone).
    workspace: Option<String>,
}

async fn run(
    ctx: &Ctx,
    to: Option<AgentId>,
    kind: Kind,
    task: String,
    workspace: Option<String>,
) -> ToolResult {
    // Hard limit: outside agents calling Lucina never make her delegate.
    if ctx.origin == crate::Origin::Mcp {
        return Err(ToolError::diag(
            "PERMISSION_DENIED",
            "refused: requests that come through Lucina MCP cannot start a delegation",
        )
        .with_context(json!({"tool": "delegate", "origin": "Mcp"}))
        .with_hint("Answer it yourself or tell the owner to ask you in his own chat; delegation is his channel only."));
    }
    let Some(d) = ctx.env.delegator.clone() else {
        return Err(ToolError::diag(
            "NOT_CONFIGURED",
            "delegation is not enabled on this host (LUCINA_DELEGATE)",
        )
        .with_context(json!({"tool": "delegate"}))
        .with_hint("No other agent is reachable from here: do the work yourself and say so."));
    };
    let req = Request {
        to,
        kind,
        task,
        workspace: workspace.filter(|w| !w.trim().is_empty()),
        origin: Origin::Owner,
        depth: 0,
        caller: None,
        session_id: ctx.session_id.clone(),
        channel: ctx.channel.clone(),
        lang: None,
        resume_job: None,
    };
    let lang = lucina_delegate::types::guess_lang(&req.task);
    // The self-review and the sandbox clone run *inside* `start()` (§2.4). A start cut in the
    // middle never reaches the point where a job exists, so nothing of it is kept and nothing
    // of it may be reported as running: only the wait after a real start is planned here, from
    // the budget the loop actually gave this call.
    // The wall this call spends inside the turn is the turn's clock, which is what the wait it plans
    // is measured against (TC-C064).
    let began = tokio::time::Instant::now();
    // The call's own budget goes into the start with it (review M5): the clone a code job does
    // inside `start()` gets what the budget still holds instead of outlasting the call that asked.
    match d.start_within(req, ctx.call_budget()).await {
        StartOutcome::Refused(r) => Ok(json!({
            "status": "refused",
            "code": r.code(),
            "reason": r.message(lang),
            "instruction": "Tell the owner in one sentence why it was not delegated; answer yourself if you can."
        })),
        StartOutcome::Skipped(job) => {
            let mut v = chat_result(&job);
            v["instruction"] =
                json!("You decided not to delegate (see why). Answer yourself if you can.");
            Ok(v)
        }
        StartOutcome::Started(mut s) => {
            // The job is in the store from here on: a call cut after this point can report it.
            ctx.note_handover(&s.job.id);
            // Wait at most the inline wait, capped, and never past what this call can afford to
            // answer inside — the shared rule, so the planner path plans the same wait (§2.4, §2.5).
            let given = ctx.call_budget().unwrap_or_else(|| handover_limit(&d));
            let turn = ctx.call_turn_left().unwrap_or(given);
            let wait = handover_wait(given, turn, began.elapsed(), d.inline_wait());
            match s.wait(wait).await {
                Some(job) => Ok(handover_answer(&job)),
                // The watch closed without a change: the job may have landed in that instant, so
                // read it back rather than announce the snapshot from when it started (review N8).
                None => Ok(handover_answer(
                    &d.job(&s.job.id).unwrap_or_else(|| s.job.clone()),
                )),
            }
        }
    }
}

/// The cut path's answer ([`crate::Tool::after_cut`]): the job this call started, read back
/// from the job store. `None` when the store does not hold it — then nothing was started, and
/// the loop's own cut text is all that may be said (TC-C037 §2.5, §5-D2).
fn handover_report(ctx: &Ctx) -> Option<Value> {
    let id = ctx.handover()?;
    let job = ctx.env.delegator.as_ref()?.job(&id)?;
    Some(handover_answer(&job))
}

fn kind_or(k: Option<KindArg>, default: Kind) -> Kind {
    k.map(Kind::from).unwrap_or(default)
}

fn summarize(name: &str, args: &Value) -> String {
    let task: String = args["task"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(80)
        .collect();
    format!("{name} {task}").trim().to_owned()
}

/// What a hand-over call did. The answers this file's `call` can build carry one of five `status`
/// values: `refused` (:222), and the engine's `JobStatus` as `chat_result` writes it — `skipped`
/// (:227, the self-review decided not to ask), `running`, `done`, `error`. Only the two that name a
/// job an agent was really given changed something, so those are the ones listed: a status this file
/// has never seen answers `Nothing`, which is the direction a new word cannot be announced as done
/// (review 9, finding 4 — `skipped` was such a word, and the list of the old ones was a denial).
fn handed_over(output: &Value) -> CallOutcome {
    match output.get("status").and_then(Value::as_str) {
        Some("running") | Some("done") => CallOutcome::Changed,
        _ => CallOutcome::Nothing,
    }
}

macro_rules! ask_tool {
    ($ty:ident, $name:literal, $agent:expr, $default_kind:expr, $desc:literal) => {
        pub struct $ty;

        #[async_trait::async_trait]
        impl Tool for $ty {
            fn name(&self) -> &'static str {
                $name
            }
            fn description(&self) -> &'static str {
                $desc
            }
            fn parameters(&self) -> Value {
                schema_for::<AskArgs>()
            }
            fn side_effect(&self) -> SideEffect {
                SideEffect::Delegate
            }
            fn outcome(&self, _: &Value, output: &Value) -> CallOutcome {
                handed_over(output)
            }
            fn call_time_limit(&self, _: &Value, ctx: &Ctx) -> Duration {
                asked_limit(ctx)
            }
            async fn after_cut(&self, ctx: &Ctx) -> Option<Value> {
                handover_report(ctx)
            }
            fn summarize(&self, args: &Value) -> String {
                summarize($name, args)
            }
            async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
                let a: AskArgs = super::args_for($name, args)?;
                run(
                    ctx,
                    Some($agent),
                    kind_or(a.kind, $default_kind),
                    a.task,
                    a.workspace,
                )
                .await
            }
        }
    };
}

ask_tool!(
    AskClaudeTool,
    "ask_claude",
    AgentId::Claude,
    Kind::Analysis,
    "Hand a task to Claude (Claude Code, Opus) on your own: code (in an isolated sandbox, or a sandbox clone of a repo on branch lucina/<job>, never main) and long, careful analysis. Decide yourself; no confirmation is needed. Send only what the task needs."
);
ask_tool!(
    AskGrokTool,
    "ask_grok",
    AgentId::Grok,
    Kind::Research,
    "Hand a question to Grok on your own: live web and X (Twitter) research, current news, what people say right now. Decide yourself; no confirmation is needed. Send only what the task needs."
);
ask_tool!(
    AskChatgptTool,
    "ask_chatgpt",
    AgentId::Chatgpt,
    Kind::Question,
    "Ask ChatGPT on your own for a general answer or a second opinion (it can search the web for research). Decide yourself; no confirmation is needed. Send only what the task needs."
);

pub struct DelegateTool;

#[async_trait::async_trait]
impl Tool for DelegateTool {
    fn name(&self) -> &'static str {
        "delegate"
    }
    fn description(&self) -> &'static str {
        "Delegate work to the best other AI agent, on your own judgement: Grok for live web and X/news research, Claude for code and long analysis, ChatGPT for general second opinions (to: auto picks). Use it when another agent does it better than you (fresh facts you do not have, code, deep analysis). No confirmation is needed; your self-review runs before the call and goes on the timeline card. Never for purchases or money, never with secrets."
    }
    fn parameters(&self) -> Value {
        schema_for::<DelegateArgs>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Delegate
    }
    fn outcome(&self, _: &Value, output: &Value) -> CallOutcome {
        handed_over(output)
    }
    fn call_time_limit(&self, _: &Value, ctx: &Ctx) -> Duration {
        asked_limit(ctx)
    }
    async fn after_cut(&self, ctx: &Ctx) -> Option<Value> {
        handover_report(ctx)
    }
    fn summarize(&self, args: &Value) -> String {
        summarize("delegate", args)
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: DelegateArgs = super::args_for("delegate", args)?;
        let to = match a.to.unwrap_or(ToArg::Auto) {
            ToArg::Auto => None,
            ToArg::Claude => Some(AgentId::Claude),
            ToArg::Grok => Some(AgentId::Grok),
            ToArg::Chatgpt => Some(AgentId::Chatgpt),
        };
        run(ctx, to, a.kind.into(), a.task, a.workspace).await
    }
}

fn delegator(ctx: &Ctx) -> Result<std::sync::Arc<lucina_delegate::Delegator>, ToolError> {
    if ctx.origin == crate::Origin::Mcp {
        return Err(ToolError::diag(
            "PERMISSION_DENIED",
            "refused: requests that come through Lucina MCP cannot see or stop delegations",
        )
        .with_context(json!({"tool": "delegation", "origin": "Mcp"}))
        .with_hint(
            "Tell the owner to ask you in his own chat if he wants the agents listed or stopped.",
        ));
    }
    ctx.env.delegator.clone().ok_or_else(|| {
        ToolError::diag(
            "NOT_CONFIGURED",
            "delegation is not enabled on this host (LUCINA_DELEGATE)",
        )
        .with_context(json!({"tool": "delegation"}))
        .with_hint("There is nothing delegated from this host: say so instead of looking again.")
    })
}

/// `HH:MM` in the owner's time zone from an RFC 3339 time.
fn local_time(ctx: &Ctx, iso: Option<&str>) -> Option<String> {
    let t = chrono::DateTime::parse_from_rfc3339(iso?).ok()?;
    Some(
        t.with_timezone(&ctx.env.time_zone)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
    )
}

#[derive(Deserialize, JsonSchema)]
struct JobsArgs {}

pub struct DelegationJobsTool;

#[async_trait::async_trait]
impl Tool for DelegationJobsTool {
    fn name(&self) -> &'static str {
        "delegation_jobs"
    }
    fn description(&self) -> &'static str {
        "The 10 most recent delegations to other agents (Claude, Grok, ChatGPT, Mistral): short id, agent asked, agent that answered, backend, status, start and end time, duration, error, why another agent stood in, and the answer's start. Use it before delegation_cancel, or when the owner asks what the agents are doing."
    }
    fn parameters(&self) -> Value {
        schema_for::<JobsArgs>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Delegate
    }
    /// Asking which delegated jobs there are starts, stops and changes nothing.
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Nothing
    }
    fn summarize(&self, _: &Value) -> String {
        "delegation_jobs".into()
    }
    async fn call(&self, _args: Value, ctx: &Ctx) -> ToolResult {
        let d = delegator(ctx)?;
        let jobs: Vec<Value> = d
            .recent(10)
            .iter()
            .map(|j| {
                json!({
                    "id": j.short_id(),
                    "asked": j.agent.label(),
                    "answeredBy": j.answered_by().label(),
                    "backend": j.backend,
                    "kind": j.kind.as_str(),
                    "status": j.status.as_str(),
                    "started": local_time(ctx, Some(&j.created_at)),
                    "finished": local_time(ctx, j.finished_at.as_deref()),
                    "durationSec": j.duration_ms / 1000,
                    "error": j.error,
                    "fallback": j.fallback.as_ref().map(|f| {
                        lucina_delegate::card::fallback_sentence(f, j.answered_by(), "en")
                    }),
                    "task": j.task,
                    "answer": j.summary.clone().or_else(|| {
                        j.result.as_deref().map(|r| r.chars().take(300).collect::<String>())
                    }),
                })
            })
            .collect();
        Ok(json!({"jobs": jobs}))
    }
}

#[derive(Deserialize, JsonSchema)]
struct CancelArgs {
    /// The job id, or its first 6+ characters (from delegation_jobs).
    job: String,
}

pub struct DelegationCancelTool;

#[async_trait::async_trait]
impl Tool for DelegationCancelTool {
    fn name(&self) -> &'static str {
        "delegation_cancel"
    }
    fn description(&self) -> &'static str {
        "Stop a running delegation (the owner said \"stop it\", \"stop them\"): the agent's process is killed and the job is marked cancelled. Find the id with delegation_jobs; call it once per running job."
    }
    fn parameters(&self) -> Value {
        schema_for::<CancelArgs>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Delegate
    }
    fn summarize(&self, args: &Value) -> String {
        format!("delegation_cancel {}", args["job"].as_str().unwrap_or(""))
    }
    /// The answer says which it was: a stopped job (`cancelled`) or one that was not stopped
    /// (`not_cancelled`, because it was already finished or never existed).
    fn outcome(&self, _: &Value, output: &Value) -> CallOutcome {
        if output["status"].as_str() == Some("cancelled") {
            CallOutcome::Changed
        } else {
            CallOutcome::Nothing
        }
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: CancelArgs = super::args_for("delegation_cancel", args)?;
        let d = delegator(ctx)?;
        let id = a.job.trim();
        Ok(match d.cancel(id, "en").await {
            Ok(job) => json!({
                "status": "cancelled",
                "jobId": job.id,
                "result": format!(
                    "I stopped {}'s job {} after {} s.",
                    job.answered_by().label(),
                    job.short_id(),
                    job.duration_ms / 1000
                ),
            }),
            Err(why) => json!({
                "status": "not_cancelled",
                "result": format!("Delegation {id} was not stopped: {why}."),
                "hint": "Call delegation_jobs to see which jobs are still running.",
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use lucina_delegate::agents::{Agent, AgentJob, AgentReply};
    use lucina_delegate::engine::NullSink;
    use lucina_delegate::{DelegateConfig, Delegator};
    use serde_json::json;

    use super::*;
    use crate::agent::{call_gate, CallGate};
    use crate::{Registry, ToolEnv, ToolSelection, NO_MCP_TOOLS};

    struct Echo(Arc<Mutex<Vec<String>>>);

    #[async_trait::async_trait]
    impl Agent for Echo {
        fn id(&self) -> AgentId {
            AgentId::Grok
        }
        fn supports(&self, k: Kind) -> bool {
            k != Kind::Code
        }
        async fn backend(&self) -> Result<String, String> {
            Ok("mock".into())
        }
        async fn run(&self, job: &AgentJob) -> Result<AgentReply, String> {
            self.0.lock().unwrap().push(job.prompt.clone());
            Ok(AgentReply {
                text: "Rust 1.95 è uscito.".into(),
                session: None,
                turns: 1,
                backend: "mock".into(),
            })
        }
    }

    /// Never answers inside any inline wait: the job is still running when the call returns.
    /// One agent each, because the engine runs one job per agent at a time.
    struct Slow(AgentId);

    #[async_trait::async_trait]
    impl Agent for Slow {
        fn id(&self) -> AgentId {
            self.0
        }
        fn supports(&self, k: Kind) -> bool {
            k != Kind::Code
        }
        async fn backend(&self) -> Result<String, String> {
            Ok("mock".into())
        }
        async fn run(&self, _: &AgentJob) -> Result<AgentReply, String> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(AgentReply {
                text: "too late for this call".into(),
                session: None,
                turns: 1,
                backend: "mock".into(),
            })
        }
    }

    fn ctx(dir: &std::path::Path, origin: crate::Origin) -> (Ctx, Arc<Mutex<Vec<String>>>) {
        let mut cfg = DelegateConfig::load(None, dir).unwrap();
        cfg.sandbox_root = dir.join("sb");
        cfg.isolation = lucina_delegate::config::Isolation::None;
        cfg.judge = false;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let d = Delegator::new(
            cfg,
            vec![Arc::new(Echo(seen.clone()))],
            None,
            Arc::new(NullSink),
            chrono_tz::Europe::Rome,
        );
        let mut env = ToolEnv::new(dir, chrono_tz::Europe::Rome);
        env.delegator = Some(Arc::new(d));
        (
            Ctx::new(Arc::new(env), "web", "s1").with_origin(origin),
            seen,
        )
    }

    /// A delegator whose live config `setup` adjusts, with an agent that never answers in
    /// time: the call returns while the job runs (TC-C037 §2.4).
    fn ctx_running(dir: &std::path::Path, inline_wait_secs: u64) -> Ctx {
        let mut cfg = DelegateConfig::load(None, dir).unwrap();
        cfg.sandbox_root = dir.join("sb");
        cfg.isolation = lucina_delegate::config::Isolation::None;
        cfg.judge = true;
        cfg.inline_wait_secs = inline_wait_secs;
        let judge = lucina_llm::ScriptedModel::new();
        // Enough scripted judgments for the two-hand-over turn; extra ones go unused.
        for _ in 0..4 {
            judge.push_text(
                r#"{"goal":"g","risk":"low","reversible":true,"why":"ok","decision":"act"}"#,
            );
        }
        let d = Delegator::new(
            cfg,
            vec![
                Arc::new(Slow(AgentId::Grok)),
                Arc::new(Slow(AgentId::Claude)),
            ],
            Some(Arc::new(judge)),
            Arc::new(NullSink),
            chrono_tz::Europe::Rome,
        );
        let mut env = ToolEnv::new(dir, chrono_tz::Europe::Rome);
        env.delegator = Some(Arc::new(d));
        Ctx::new(Arc::new(env), "web", "s1").with_origin(crate::Origin::Owner)
    }

    /// A delegator with a hand-over configured the other way round, for reading the limit
    /// back: no job is started here.
    fn ctx_limit(dir: &std::path::Path, judge_timeout_secs: u64, inline_wait_secs: u64) -> Ctx {
        let mut cfg = DelegateConfig::load(None, dir).unwrap();
        cfg.sandbox_root = dir.join("sb");
        cfg.isolation = lucina_delegate::config::Isolation::None;
        cfg.judge = true;
        cfg.judge_timeout_secs = judge_timeout_secs;
        cfg.inline_wait_secs = inline_wait_secs;
        let d = Delegator::new(
            cfg,
            vec![Arc::new(Echo(Arc::new(Mutex::new(Vec::new()))))],
            None,
            Arc::new(NullSink),
            chrono_tz::Europe::Rome,
        );
        let mut env = ToolEnv::new(dir, chrono_tz::Europe::Rome);
        env.delegator = Some(Arc::new(d));
        Ctx::new(Arc::new(env), "web", "s1").with_origin(crate::Origin::Owner)
    }

    /// A self-review that takes real time before it answers: §2.4's incident measured 24.6 s of a
    /// 90 s turn, and this is that ratio at a tenth of the scale.
    struct SlowJudge(lucina_llm::ScriptedModel);

    #[async_trait::async_trait]
    impl lucina_llm::ChatModel for SlowJudge {
        async fn complete(
            &self,
            r: lucina_llm::ChatRequest,
        ) -> Result<lucina_llm::ChatResponse, lucina_llm::LlmError> {
            tokio::time::sleep(Duration::from_millis(2500)).await;
            lucina_llm::ChatModel::complete(&self.0, r).await
        }
    }

    /// A host whose self-review is slow and whose agents never answer in time.
    fn ctx_slow_judge(dir: &std::path::Path, inline_wait_secs: u64) -> Ctx {
        let mut cfg = DelegateConfig::load(None, dir).unwrap();
        cfg.sandbox_root = dir.join("sb");
        cfg.isolation = lucina_delegate::config::Isolation::None;
        cfg.judge = true;
        cfg.inline_wait_secs = inline_wait_secs;
        let judge = lucina_llm::ScriptedModel::new();
        for _ in 0..4 {
            judge.push_text(
                r#"{"goal":"g","risk":"low","reversible":true,"why":"ok","decision":"act"}"#,
            );
        }
        let d = Delegator::new(
            cfg,
            vec![
                Arc::new(Slow(AgentId::Grok)),
                Arc::new(Slow(AgentId::Claude)),
            ],
            Some(Arc::new(SlowJudge(judge))),
            Arc::new(NullSink),
            chrono_tz::Europe::Rome,
        );
        let mut env = ToolEnv::new(dir, chrono_tz::Europe::Rome);
        env.delegator = Some(Arc::new(d));
        Ctx::new(Arc::new(env), "web", "s1").with_origin(crate::Origin::Owner)
    }

    /// An agent the engine can reach and that fails: the job lands with an error and no answer.
    struct Failing;

    #[async_trait::async_trait]
    impl Agent for Failing {
        fn id(&self) -> AgentId {
            AgentId::Grok
        }
        fn supports(&self, k: Kind) -> bool {
            k != Kind::Code
        }
        async fn backend(&self) -> Result<String, String> {
            Ok("mock".into())
        }
        async fn run(&self, _: &AgentJob) -> Result<AgentReply, String> {
            Err("the agent is not answering".into())
        }
    }

    #[tokio::test]
    async fn the_handover_limit_covers_both_self_review_attempts() {
        // Review N5: `judge::judge` runs `for attempt in 0..2` with the whole timeout each time and
        // breaks only on an error or a timeout, so a slow invalid first answer plus a second that
        // times out is 2 × `judge_timeout_secs` inside `start()`. Asked for one attempt, the call
        // meets the loop's cut in the middle of the second — the day's call and that agent's queue
        // reserved until F9's guard gives them back.
        let dir = tempfile::tempdir().unwrap();
        let c = ctx_limit(dir.path(), 25, 20);
        let limit = AskGrokTool.call_time_limit(&json!({"task": "x", "kind": "research"}), &c);
        assert!(
            limit >= Duration::from_secs(2 * 25 + 20),
            "the limit is {limit:?}: it must outlast two self-review attempts and the wait",
        );
    }

    #[tokio::test]
    async fn two_handovers_with_a_slow_self_review_leave_the_turn_time_to_answer() {
        // Review N6, the incident at a tenth of its scale (§2.4: 24.6 s of self-review in a 90 s
        // turn, two hand-overs, the last round cut at 3 s): 2.5 s of self-review in a 12 s turn,
        // asked twice. The wait plans from the turn and not only from its own call, so the round
        // that writes the answer still has a quarter of the turn when the second hand-over returns.
        let dir = tempfile::tempdir().unwrap();
        let c = ctx_slow_judge(dir.path(), 20);
        let model = lucina_llm::ScriptedModel::new();
        model.push_calls(&[
            (
                "ask_grok",
                json!({"task": "ultime notizie su Rust", "kind": "research"}),
            ),
            (
                "ask_claude",
                json!({"task": "verificalo", "kind": "research"}),
            ),
        ]);
        model.push_text("ok");
        let reg = Registry::builtin(&ToolSelection::All);
        let pending = crate::pending::PendingStore::memory(crate::pending::DEFAULT_TTL);
        let cfg = crate::agent::AgentConfig {
            deadline: Duration::from_secs(12),
            ..crate::agent::AgentConfig::default()
        };
        let began = std::time::Instant::now();
        let out = crate::agent::run(
            &model,
            &reg,
            vec![lucina_llm::Message::user("x")],
            &c,
            &pending,
            &cfg,
            &|_| {},
        )
        .await
        .unwrap();
        let took = began.elapsed();
        assert_eq!(out.records.len(), 2, "both calls ran in the turn");
        for rec in &out.records {
            assert!(rec.ok, "{}: {}", rec.name, rec.output);
            assert_eq!(rec.output["status"], "running", "{}", rec.name);
            assert!(
                !rec.output.to_string().contains("TOOL_TIMEOUT"),
                "{}: {}",
                rec.name,
                rec.output
            );
        }
        assert_ne!(out.stop, crate::agent::Stop::Deadline, "took {took:?}");
        assert_eq!(out.text, "ok");
        let left = cfg.deadline - took;
        assert!(
            left >= Duration::from_secs(3),
            "the turn kept {left:?} for its answer, which is not enough to write one: took {took:?}"
        );
    }

    #[tokio::test]
    async fn a_handover_that_failed_is_not_an_answer_to_relay() {
        // Review N8: the non-running branch kept the base's "Relay the answer, saying which agent
        // gave it" for a job that answered nothing — reached from the wait's normal arm, from the
        // cut path, and from any read of a job that failed.
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = DelegateConfig::load(None, dir.path()).unwrap();
        cfg.sandbox_root = dir.path().join("sb");
        cfg.isolation = lucina_delegate::config::Isolation::None;
        cfg.judge = false;
        cfg.inline_wait_secs = 5;
        let d = Delegator::new(
            cfg,
            vec![Arc::new(Failing)],
            None,
            Arc::new(NullSink),
            chrono_tz::Europe::Rome,
        );
        let mut env = ToolEnv::new(dir.path(), chrono_tz::Europe::Rome);
        env.delegator = Some(Arc::new(d));
        let c = Ctx::new(Arc::new(env), "web", "s1").with_origin(crate::Origin::Owner);
        let out = AskGrokTool
            .call(
                json!({"task": "chi ha vinto il girone?", "kind": "question"}),
                &c,
            )
            .await
            .unwrap();
        assert_eq!(out["status"], "error", "{out}");
        assert!(
            out["error"].as_str().is_some_and(|e| !e.is_empty()),
            "the failure is in the output: {out}"
        );
        assert!(out["answer"].is_null(), "{out}");
        let ins = out["instruction"].as_str().unwrap_or_default();
        assert!(ins.contains("did not finish"), "{ins}");
        assert!(ins.contains("Grok"), "{ins}");
        assert!(
            !ins.to_lowercase().contains("relay"),
            "a failed job is not an answer to relay: {ins}"
        );
    }

    #[tokio::test]
    async fn the_handover_limit_follows_the_live_delegate_config() {
        // The ask-* tools and the router must outlast the self-review (which runs inside
        // `start()`) and the inline wait, and they must take that time from this host's
        // config: change the judge timeout, and the limit changes with it (TC-C037 §2.4, §5-D2).
        let dir = tempfile::tempdir().unwrap();
        let short = ctx_limit(dir.path(), 4, 5);
        let long = ctx_limit(dir.path(), 60, 40);
        let args = json!({"task": "x", "kind": "research"});
        // A host with a quick judge and a short wait never needs more than the loop default,
        // and a code job's clone inside `start()` is why that floor exists.
        assert_eq!(
            AskGrokTool.call_time_limit(&args, &short),
            crate::agent::PER_TOOL_TIMEOUT
        );
        // 2 × 60 of self-review + 40 of wait + the answer margin: a constant budget would cut this
        // call mid-wait, and one judge timeout would not cover a retry (review N5).
        assert_eq!(
            AskGrokTool.call_time_limit(&args, &long),
            Duration::from_secs(165)
        );
        assert_eq!(
            DelegateTool.call_time_limit(&args, &long),
            Duration::from_secs(165)
        );
        assert!(AskGrokTool.call_time_limit(&args, &long) > crate::agent::PER_TOOL_TIMEOUT);
        // Reading and cancelling stay quick: they answer from the job store.
        assert_eq!(
            DelegationJobsTool.call_time_limit(&json!({}), &long),
            crate::agent::PER_TOOL_TIMEOUT
        );
        assert_eq!(
            DelegationCancelTool.call_time_limit(&json!({"job": "abcdef"}), &long),
            crate::agent::PER_TOOL_TIMEOUT
        );
    }

    /// The rule on its own, because the planner path now plans its wait with it too (review M1):
    /// what it returns always fits the wall it was given, with the answer's margin left over.
    #[test]
    fn the_handover_wait_fits_the_wall_it_is_given() {
        let s = |n: u64| Duration::from_secs(n);
        // Plenty of room: the delegate's offer, capped by the inline cap (§2.4).
        assert_eq!(handover_wait(s(120), s(120), s(0), s(40)), s(20));
        // A short turn with a second of it spent: three quarters of what the turn has left is the
        // wall, half of that wall the wait, and the answer's margin never comes off the wall.
        assert_eq!(handover_wait(s(30), s(8), s(1), s(20)), s(2));
        // No room to answer once a wait ends: it waits not at all, and the caller is left to report
        // the job it started (§2.5: never a promise about a wait that cannot end).
        assert_eq!(handover_wait(s(30), s(3), s(0), s(20)), Duration::ZERO);
        // The shape the planner path passes, where the run's wall *is* the turn's clock.
        let wait = handover_wait(s(20), s(20), s(0), s(60));
        assert_eq!(wait, Duration::from_millis(7500));
        assert!(wait + s(3) <= s(20) - s(20) / 4, "{wait:?} of a 20s turn");
    }

    #[tokio::test]
    async fn a_handover_reports_the_job_when_the_turn_has_no_time_left() {
        // The turn has ~2 s and the wait this call would like is 20 s. The call has to answer
        // with the job it started, inside the time the loop gave it — not be cut mid-wait and
        // leave the model a tool timeout to explain (TC-C037 §2.4, §2.5).
        let dir = tempfile::tempdir().unwrap();
        let c = ctx_running(dir.path(), 20);
        let model = lucina_llm::ScriptedModel::new();
        model.push_calls(&[("ask_grok", json!({"task": "ultime notizie su Rust"}))]);
        model.push_text("ok");
        let reg = Registry::builtin(&ToolSelection::All);
        let pending = crate::pending::PendingStore::memory(crate::pending::DEFAULT_TTL);
        let cfg = crate::agent::AgentConfig {
            deadline: Duration::from_secs(2),
            ..crate::agent::AgentConfig::default()
        };
        let began = std::time::Instant::now();
        let out = crate::agent::run(
            &model,
            &reg,
            vec![lucina_llm::Message::user("x")],
            &c,
            &pending,
            &cfg,
            &|_| {},
        )
        .await
        .unwrap();
        let took = began.elapsed();
        let rec = out
            .records
            .iter()
            .find(|r| r.name == "ask_grok")
            .expect("the call ran");
        let seen = rec.output.to_string();
        assert!(!seen.contains("TOOL_TIMEOUT"), "the model saw: {seen}");
        assert!(
            rec.ok,
            "a hand-over that is still going is not a failed call"
        );
        assert_eq!(rec.output["status"], "running");
        assert!(rec.output["jobId"]
            .as_str()
            .is_some_and(|id| !id.is_empty()));
        assert!(took < Duration::from_secs(5), "the turn took {took:?}");
    }

    #[tokio::test]
    async fn two_handovers_in_one_short_turn_both_come_back_and_the_turn_answers() {
        // An ordinary turn (90 s scaled to 4 s) that asks two agents. Each call has to keep
        // half of its time for the next round, or the second call eats the deadline and the
        // owner gets no answer at all (TC-C037 §2.4, review F7).
        let dir = tempfile::tempdir().unwrap();
        let c = ctx_running(dir.path(), 20);
        let model = lucina_llm::ScriptedModel::new();
        model.push_calls(&[
            (
                "ask_grok",
                json!({"task": "ultime notizie su Rust", "kind": "research"}),
            ),
            (
                "ask_claude",
                json!({"task": "verificalo", "kind": "research"}),
            ),
        ]);
        model.push_text("ok");
        let reg = Registry::builtin(&ToolSelection::All);
        let pending = crate::pending::PendingStore::memory(crate::pending::DEFAULT_TTL);
        let cfg = crate::agent::AgentConfig {
            deadline: Duration::from_secs(4),
            ..crate::agent::AgentConfig::default()
        };
        let out = crate::agent::run(
            &model,
            &reg,
            vec![lucina_llm::Message::user("x")],
            &c,
            &pending,
            &cfg,
            &|_| {},
        )
        .await
        .unwrap();
        assert_eq!(out.records.len(), 2, "both calls ran in the turn");
        for rec in &out.records {
            let seen = rec.output.to_string();
            assert!(!seen.contains("TOOL_TIMEOUT"), "{}: {seen}", rec.name);
            assert_eq!(rec.output["status"], "running", "{}: {seen}", rec.name);
        }
        assert_ne!(
            out.stop,
            crate::agent::Stop::Deadline,
            "the turn ran out of its own budget"
        );
        assert_eq!(out.text, "ok");
    }

    #[tokio::test]
    async fn a_call_cut_inside_the_wait_reports_the_job_it_started() {
        // The other clock: the call was given 50 s and is sitting in its 20 s wait when an
        // outside deadline cuts it. The cut path reads the job store and says what is really
        // true — the job is running and its answer is posted here (review F3).
        let dir = tempfile::tempdir().unwrap();
        let c = ctx_running(dir.path(), 20);
        c.begin_call(Duration::from_secs(50), Duration::from_secs(50));
        let cut = tokio::time::timeout(
            Duration::from_millis(1500),
            AskGrokTool.call(json!({"task": "ultime notizie su Rust"}), &c),
        )
        .await;
        assert!(
            cut.is_err(),
            "the wait was still running when the clock fired"
        );
        let v = AskGrokTool
            .after_cut(&c)
            .await
            .expect("the job this call started is reported");
        assert_eq!(v["status"], "running");
        assert!(!v["jobId"].as_str().unwrap_or_default().is_empty());
        let instruction = v["instruction"].as_str().unwrap();
        assert!(instruction.contains("Grok"), "{instruction}");
        assert!(!v.to_string().contains("TOOL_TIMEOUT"));
        // What the cut path said matches the store, and the job is still there to be read:
        // `delegation_jobs` names it by its short id.
        let jobs = DelegationJobsTool.call(json!({}), &c).await.unwrap();
        assert_eq!(jobs["jobs"][0]["status"], "running");
        let short = &v["jobId"].as_str().unwrap()[..8];
        assert_eq!(jobs["jobs"][0]["id"].as_str(), Some(short));
    }

    #[tokio::test]
    async fn asks_without_confirmation_and_relays_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let (c, seen) = ctx(dir.path(), crate::Origin::Owner);
        let out = AskGrokTool
            .call(json!({"task": "ultime notizie su Rust"}), &c)
            .await
            .unwrap();
        assert_eq!(out["status"], "done");
        assert_eq!(out["agent"], "Grok");
        assert_eq!(out["answer"], "Rust 1.95 è uscito.");
        assert_eq!(seen.lock().unwrap().len(), 1);
        // no pending action: delegation is Lucina's own decision
        let reg = Registry::builtin(&ToolSelection::All);
        for name in DELEGATION_TOOLS {
            assert_eq!(reg.get(name).unwrap().side_effect(), SideEffect::Delegate);
            assert_eq!(
                call_gate(
                    &reg,
                    name,
                    &json!({"task": "x", "kind": "question"}),
                    crate::Origin::Owner
                ),
                CallGate::Execute,
                "{name}"
            );
        }
        let out = DelegateTool
            .call(
                json!({"task": "compra le cuffie Sony", "kind": "question"}),
                &c,
            )
            .await
            .unwrap();
        assert_eq!(out["status"], "refused");
        assert_eq!(out["code"], "money");

        let jobs = DelegationJobsTool.call(json!({}), &c).await.unwrap();
        let first = &jobs["jobs"][0];
        assert_eq!(first["asked"], "Grok");
        assert_eq!(first["answeredBy"], "Grok");
        assert_eq!(first["status"], "done");
        assert_eq!(first["answer"], "Rust 1.95 è uscito.");
        let id = first["id"].as_str().unwrap().to_owned();
        let out = DelegationCancelTool
            .call(json!({"job": id}), &c)
            .await
            .unwrap();
        assert_eq!(out["status"], "not_cancelled");
        assert!(out["result"].as_str().unwrap().contains("already done at"));
        let out = DelegationCancelTool
            .call(json!({"job": "zzzzzz"}), &c)
            .await
            .unwrap();
        assert!(out["result"].as_str().unwrap().contains("no such job"));
        assert_eq!(
            out["hint"],
            "Call delegation_jobs to see which jobs are still running."
        );
    }

    #[tokio::test]
    async fn a_task_argument_is_named_when_it_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let (c, _seen) = ctx(dir.path(), crate::Origin::Owner);
        let e = AskClaudeTool
            .call(json!({"kind": "code"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG");
        assert_eq!(e.to_json()["context"]["tool"], "ask_claude");
        assert!(
            e.0.contains("hint: Reissue the call with `task` set"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn a_host_without_delegation_says_so_once() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(
            Arc::new(ToolEnv::new(dir.path(), chrono_tz::Europe::Rome)),
            "web",
            "s2",
        );
        let e = DelegateTool
            .call(json!({"task": "news", "kind": "research"}), &ctx)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "NOT_CONFIGURED");
        assert!(e.0.contains("LUCINA_DELEGATE"), "{e}");
        assert!(e.0.contains("hint: No other agent is reachable"), "{e}");
        let e = DelegationJobsTool.call(json!({}), &ctx).await.unwrap_err();
        assert_eq!(e.code(), "NOT_CONFIGURED");
    }

    #[tokio::test]
    async fn never_from_lucina_mcp() {
        let dir = tempfile::tempdir().unwrap();
        let (c, seen) = ctx(dir.path(), crate::Origin::Mcp);
        let err = DelegateTool
            .call(json!({"task": "news", "kind": "research"}), &c)
            .await
            .unwrap_err();
        assert!(err.0.contains("Lucina MCP"));
        assert_eq!(err.code(), "PERMISSION_DENIED");
        assert!(err.0.contains("hint: Answer it yourself"), "{err}");
        assert!(DelegationCancelTool
            .call(json!({"job": "abcdef"}), &c)
            .await
            .is_err());
        assert!(seen.lock().unwrap().is_empty());
        let mcp = Registry::builtin(&ToolSelection::All).without(NO_MCP_TOOLS);
        for name in DELEGATION_TOOLS {
            assert!(mcp.get(name).is_none(), "{name} offered on MCP turns");
        }
        let _ = Duration::ZERO;
    }
}
