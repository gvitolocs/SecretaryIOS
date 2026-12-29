//! Delegation in the server (`LUCINA_DELEGATE=true`, policy in
//! `LUCINA_DELEGATE_CONFIG`, crate `lucina-delegate`): the sink (timeline
//! cards, notes, app notifications), the helpers both planners use, and the
//! API (`/api/secretary/delegations`, `/api/secretary/delegate` for the
//! proactive engine).

use std::sync::Arc;
use std::time::Duration;
// The delegation's wait is planned from the turn's own clock, so it is the runtime's instant: one
// clock answers both what the turn has left and when this wait ends (TC-C064).
use tokio::time::Instant;

use lucina_delegate::engine::{chat_result, Card, Sink};
use lucina_delegate::policy::Refusal;
use lucina_delegate::types::{clip, guess_lang};
use lucina_delegate::{
    DelegateConfig, Delegator, JobRecord, JobStatus, Kind, Origin, Request, StartOutcome,
};
use lucina_store::timeline::{Meta, NewItem, TimelineStore, CHANNELS};
use reqwest::Method;
use serde_json::{json, Value};

use crate::bridges::Secretary;

fn channel_of(c: &str) -> String {
    if CHANNELS.contains(&c) {
        c.to_owned()
    } else {
        "other".to_owned()
    }
}

/// Timeline, notes (`/v1/notes`) and notifications (`/v1/notify`).
pub struct ServerSink {
    pub timeline: Arc<TimelineStore>,
    /// The self-test conversation's timeline: a self-test's jobs post there, never in his chat.
    pub selftest: Arc<TimelineStore>,
    pub secretary: Secretary,
}
impl ServerSink {
    fn timeline_of(&self, session: &str) -> &TimelineStore {
        if crate::selftest::is_session(session) {
            &self.selftest
        } else {
            &self.timeline
        }
    }
}

#[async_trait::async_trait]
impl Sink for ServerSink {
    async fn save_note(
        &self,
        title: &str,
        content: &str,
        tags: &[String],
    ) -> Result<String, String> {
        let mut content = content.to_owned();
        lucina_secrets::redactor().redact_string(&mut content);
        let body =
            |t: &str| json!({"title": t, "content": content, "source": "lucina", "tags": tags});
        let mut r = self
            .secretary
            .call(Method::POST, "/v1/notes", Some(&body(title)))
            .await;
        if !r.ok && r.code == "slug_taken" {
            let t = format!("{title} · {}", chrono::Utc::now().format("%Y%m%d-%H%M%S"));
            r = self
                .secretary
                .call(Method::POST, "/v1/notes", Some(&body(&t)))
                .await;
        }
        if r.ok {
            r.data["slug"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| "no slug".to_owned())
        } else {
            Err(format!("notes: {}", r.code))
        }
    }

    async fn notify(&self, title: &str, body: &str) {
        let mut payload = json!({
            "category": "lucina_message",
            "title": clip(title, 120),
            "body": clip(body, 480),
            "route": "/",
        });
        lucina_secrets::redactor().redact_json(&mut payload);
        crate::bridges::notify(&self.secretary, &payload).await;
    }

    fn quiet(&self, session: &str) -> bool {
        crate::selftest::is_session(session)
    }

    fn card(&self, card: &Card) {
        let j = &card.job;
        let meta = Meta {
            job_id: Some(j.id.clone()),
            tool: Some(j.agent.as_str().to_owned()),
            ok: Some(j.status != JobStatus::Error),
            slug: j.note_slug.clone(),
            // Someone else asked: the card belongs to that agent's conversation, no alert.
            via: j.caller.as_ref().map(|_| "mcp".to_owned()),
            caller: j.caller.clone(),
            ..Meta::kind("delegation")
        };
        let meta = match &card.rich {
            Some(m) => meta.merge(Meta::rich(m)),
            None => meta,
        };
        let mut text = card.plain.clone();
        lucina_secrets::redactor().redact_string(&mut text);
        self.timeline_of(&j.session_id).record(NewItem {
            channel: channel_of(&j.channel),
            role: "lucina".into(),
            text,
            meta: Some(meta),
            ..Default::default()
        });
    }

    fn message(&self, channel: &str, text: &str) {
        self.timeline.record(NewItem {
            channel: channel_of(channel),
            role: "lucina".into(),
            text: text.to_owned(),
            meta: Some(Meta::kind("delegation")),
            ..Default::default()
        });
    }
}

/// The delegator from the config (`None` when `LUCINA_DELEGATE` is off or
/// the policy file is invalid).
pub fn build(
    cfg: &crate::Config,
    model: Arc<dyn lucina_llm::ChatModel>,
    http: reqwest::Client,
    secrets: Option<Arc<lucina_secrets::SecretStore>>,
    timeline: Arc<TimelineStore>,
    selftest: Arc<TimelineStore>,
    mistral: Option<Arc<dyn lucina_llm::ChatModel>>,
) -> Option<Arc<Delegator>> {
    if !cfg.delegate_enabled {
        return None;
    }
    let dc = match DelegateConfig::load(cfg.delegate_config.as_deref(), &cfg.data_dir) {
        Ok(c) if c.enabled => c,
        Ok(_) => {
            tracing::info!("delegation: disabled in the policy file");
            return None;
        }
        Err(e) => {
            tracing::error!(error = %e, "delegation: invalid policy file; delegation stays off");
            return None;
        }
    };
    // Long agent calls: no client-wide timeout (each call sets its own).
    let agent_http = reqwest::Client::builder()
        .user_agent(concat!(
            "lucina-rs/",
            env!("CARGO_PKG_VERSION"),
            " (delegation)"
        ))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .unwrap_or(http.clone());
    // Lucina's Mistral model (redacting, only with a key) stands in for non-code work.
    let fallback = mistral.is_some();
    let agents = lucina_delegate::agents::real(&dc, agent_http, secrets, mistral);
    let sink = Arc::new(ServerSink {
        timeline,
        selftest,
        secretary: Secretary {
            http,
            url: cfg.secretary_url.clone(),
            token_file: cfg.secretary_service_token_file.clone(),
        },
    });
    tracing::info!(
        sandbox = %dc.sandbox_root.display(),
        total_cap = dc.budget.total_calls_per_day,
        mistral_fallback = fallback,
        "delegation enabled (self-judged, hard limits on)"
    );
    Some(Arc::new(Delegator::new(
        dc,
        agents,
        Some(model),
        sink,
        cfg.time_zone,
    )))
}

/// What a chat turn's delegation came to.
pub struct Ran {
    pub lang: &'static str,
    pub job: Option<JobRecord>,
    pub refusal: Option<Refusal>,
    /// The job finished within the turn's wait.
    pub finished: bool,
}

/// Start it and wait a little for a quick answer.
///
/// `turn_left`: what the turn that asked still has of its own clock, `None` when no turn waits on this
/// answer (the proactive engine's own API call). This is the path the live JSON planner takes, and it
/// runs no tool loop, so nothing on it bounded a delegation before: the self-review and the sandbox
/// clone inside `start()` could take a judge timeout twice and a clone of any length, and the inline
/// wait was the flat setting on top of that. The turn's clock now reaches both — a start that cannot
/// fit inside it is refused before a job exists, and the wait is capped by the same rule the tool
/// hand-over plans with, from the same function (review M1).
///
/// Every await of this path, with the bound that holds it (review 4, finding 2 — the planner-path
/// rows of the list of a turn's awaits):
///
/// - the self-review and `agent.backend()` inside the start: only the caller's wall, twice over — the
///   outer `timeout(turn_left)` here and `turn_left` as `start_within`'s own (`engine.rs:618`,
///   `:626`; neither is handed `within` itself);
/// - the sandbox clone inside the start: `turn_left` minus what the start had already spent
///   (`engine.rs:683`), and refused before git runs when nothing is left (`engine.rs:799`);
/// - the inline wait: `handover_wait(turn_left, …)` from the tool hand-over's own function, so the
///   wait ends with that number;
/// - the answer the turn writes with what `run` returns: the relay of a job that answered, inside the
///   turn's remaining clock at its call site (`chat::delegated_finish`, `chat.rs`); with no job that
///   answered there is no call at all, only the fixed sentence.
///
/// Bounded at its own call sites, not here: the plan this turn is asked with, through
/// `asked_in_time(t.turn_left(), …)` in `chat::json_turn_planner` (`chat.rs`, the `plan_response` and
/// `route_classified` calls), and the three sub-turns that answer from their own files —
/// `expansions_turn`, `ops_turn`, `au_turn` — which `chat::json_turn` awaits bare, each one putting the
/// bound on its own reply calls in its own file, so the answers it gives without a model still reach the
/// owner (review 5, finding 4; moved off the dispatch by review 6, finding 2). Those four files —
/// `chat.rs` and the three arms — hold every model call the planner path makes after the turn's start,
/// and every one of them is under the turn's clock.
///
/// What is asked before the plan has no bound of the turn's, and it is these five and nothing else,
/// each with the number it does have (review 4, finding 3, closed as its list rather than a count):
/// the intent classification (`chat.rs:1474`, `context.rs:188`), whose busy-wait is
/// `busy_wait::bound_for` — half the turn's *deadline*, not what the turn has *left*; the memory read
/// of the context, 12 s of its own (`context.rs:717`); Jev's route and its verdict, 2.5 s and 5 s
/// (`jev_route.rs:153`, `jev_yesno.rs:58-59`); the secrets pre-check, which asks no model but waits on
/// an approval for `guard_wait` seconds (`chat.rs:1443`, `secrets.rs:254`); and the replies inside the
/// planner's own fallbacks, each under `generate_reply`'s client bound (`planner.rs:533`, `:595`,
/// `:610`). A bound of the turn's for any of these needs the file it sits in, which this branch may
/// not touch.
pub async fn run(d: &Arc<Delegator>, req: Request, turn_left: Option<Duration>) -> Ran {
    let began = Instant::now();
    let lang = req
        .lang
        .as_deref()
        .map(|l| match l {
            // Never Italian (owner rule 2026-11-02).
            "da" => "da",
            _ => "en",
        })
        .unwrap_or_else(|| guess_lang(&req.task));
    let started = match turn_left {
        None => d.start_within(req, None).await,
        Some(left) => {
            // `req` goes into the start, and a start the turn cuts is refused from here rather than
            // from the engine, which never had a job to write: the copy carries its ledger line.
            let asked = req.clone();
            match tokio::time::timeout(left, d.start_within(req, Some(left))).await {
                Ok(out) => out,
                // Nothing of a start this late reached the store: no job exists to report, so the turn
                // says so itself rather than waiting for an answer no job will send.
                Err(_) => {
                    tracing::warn!(
                        seconds = left.as_secs_f64(),
                        "delegation: the turn's clock ran out before the start did"
                    );
                    // The turn's clock is what stopped this, not an agent that was busy and not a
                    // folder that is not allowed (review 4, finding 1): its own kind of refusal, so
                    // the owner's sentence, the memory line and the API code say the same thing. What
                    // this arm got as far as doing is its own to say, and here it is the truth: the
                    // start never reached the store, so nothing was started (review 5, finding 2).
                    let refusal = Refusal::OutOfTime(format!(
                        "{}s was all it had left, and nothing was started",
                        left.as_secs_f64()
                    ));
                    // And the surface the operator reads: every other refusal, this engine's own clone
                    // cut included, has its `refused:…` line in the delegation ledger (review 5,
                    // finding 3).
                    d.note_refusal(&asked, &refusal);
                    return Ran {
                        lang,
                        job: None,
                        refusal: Some(refusal),
                        finished: false,
                    };
                }
            }
        }
    };
    match started {
        StartOutcome::Refused(r) => Ran {
            lang,
            job: None,
            refusal: Some(r),
            finished: true,
        },
        StartOutcome::Skipped(j) => Ran {
            lang,
            job: Some(j),
            refusal: None,
            finished: true,
        },
        StartOutcome::Started(mut s) => {
            // The wait the tool hand-over would plan, planned here (review M1): the wait ends with
            // this number, and the answer after it is the fixed sentence unless the job answered
            // inside it. What the turn writes when a job *did* answer is a model call of its own,
            // bounded by that call site and not by this number (review 4, finding 2: the claim that
            // it was inside this clock is what the code did not do; `chat::delegated_finish` now
            // puts the relay inside the turn's remaining clock). With no turn behind it, the inline
            // wait is the setting, as it has always been.
            let wait = match turn_left {
                None => d.inline_wait(),
                Some(turn) => lucina_tools::tools::delegate::handover_wait(
                    turn,
                    turn,
                    began.elapsed(),
                    d.inline_wait(),
                ),
            };
            match s.wait(wait).await {
                Some(j) => Ran {
                    lang,
                    job: Some(j),
                    refusal: None,
                    finished: true,
                },
                None => Ran {
                    lang,
                    job: Some(s.job.clone()),
                    refusal: None,
                    finished: false,
                },
            }
        }
    }
}

/// The answer a finished job gives the reply writer.
pub fn answer_text(job: &JobRecord) -> String {
    // With a note the summary is enough; without one, the whole answer.
    let mut s = match (&job.note_slug, &job.summary) {
        (Some(_), Some(summary)) => summary.clone(),
        _ => job
            .result
            .clone()
            .map(|r| clip(&r, 6000))
            .unwrap_or_default(),
    };
    if let Some(slug) = &job.note_slug {
        s.push_str(&format!(
            "\n\n(The full answer is saved in the Secretary app under Notes: {slug}.)"
        ));
    }
    s
}

/// The reply without a model call (running, skipped, refused, failed, and
/// the fallback for done).
pub fn plain_reply(r: &Ran) -> String {
    if let Some(x) = &r.refusal {
        return x.message(r.lang);
    }
    let Some(j) = &r.job else {
        return String::new();
    };
    let a = j.agent.label();
    let why = j
        .judgement
        .as_ref()
        .map(|g| g.why.clone())
        .unwrap_or_default();
    match (j.status, r.finished) {
        (JobStatus::Skipped, _) => {
            format!("I thought about it and decided not to ask {a}: {why}")
        }
        (JobStatus::Done, true) => {
            let answer = answer_text(j);
            match &j.fallback {
                Some(f) => format!(
                    "{}: {answer}",
                    lucina_delegate::card::fallback_sentence(f, j.answered_by(), "en")
                ),
                None => format!("{a} says: {answer}"),
            }
        }
        (JobStatus::Error, true) => {
            let e = j.error.clone().unwrap_or_default();
            format!("{a} could not answer ({e}).")
        }
        _ => {
            format!("I asked {a}: I will post the answer here as soon as it replies.")
        }
    }
}

/// `[delegation grok research: done 12s]` for memory and the rich composer.
pub fn action_result(r: &Ran) -> String {
    match (&r.refusal, &r.job) {
        (Some(x), _) => format!("[delegation refused: {}]", x.code()),
        (None, Some(j)) => format!(
            "[delegation {} {}: {} {}s]",
            j.agent.as_str(),
            j.kind.as_str(),
            if r.finished {
                j.status.as_str()
            } else {
                "running"
            },
            j.duration_ms / 1000
        ),
        _ => "[delegation]".into(),
    }
}

/// The timeline meta of the turn's reply.
pub fn meta(r: &Ran) -> Option<Meta> {
    let j = r.job.as_ref()?;
    Some(Meta {
        job_id: Some(j.id.clone()),
        tool: Some(j.agent.as_str().to_owned()),
        ..Meta::kind("delegation")
    })
}

// ---------------------------------------------------------------- API

/// `GET /api/secretary/delegations`.
pub async fn api_status(d: Option<&Arc<Delegator>>) -> Value {
    match d {
        Some(d) => d.status().await,
        None => json!({"enabled": false}),
    }
}

/// `POST /api/secretary/delegate`: the proactive engine's door. Read-only
/// research only, same budget; `dryRun` plans without running anything.
pub async fn api_delegate(
    d: &Arc<Delegator>,
    body: &Value,
) -> Result<Value, (u16, &'static str, String)> {
    if body["origin"].as_str() != Some("proactive") {
        return Err((
            403,
            "forbidden",
            "only the proactive engine uses this endpoint".into(),
        ));
    }
    let task = body["task"].as_str().unwrap_or("").trim().to_owned();
    if task.is_empty() || task.chars().count() > 4000 {
        return Err((400, "bad_request", "task: 1 to 4000 characters".into()));
    }
    let kind = body["kind"]
        .as_str()
        .and_then(Kind::parse)
        .unwrap_or(Kind::Research);
    let req = Request {
        to: None,
        kind,
        task,
        workspace: None,
        origin: Origin::Proactive,
        depth: 0,
        caller: Some("lucina-proactive".into()),
        session_id: "proactive".into(),
        channel: "other".into(),
        lang: body["lang"].as_str().map(str::to_owned),
        resume_job: None,
    };
    if body["dryRun"].as_bool().unwrap_or(true) {
        return Ok(match d.plan(&req).await {
            Ok((agent, judgement)) => {
                json!({"dryRun": true, "status": "planned", "agent": agent.label(), "judgement": judgement})
            }
            Err(r) => {
                json!({"dryRun": true, "status": "refused", "code": r.code(), "reason": r.message("en")})
            }
        });
    }
    // No owner's turn waits on this one: the proactive engine reads the job back from the timeline,
    // so nothing here is bounded by a turn (`run`'s `None`, review M1).
    let r = run(d, req, None).await;
    Ok(match (&r.refusal, &r.job) {
        (Some(x), _) => json!({"status": "refused", "code": x.code(), "reason": x.message("en")}),
        (None, Some(j)) => {
            let mut v = chat_result(j);
            if !r.finished {
                v["status"] = json!("running");
            }
            v
        }
        _ => json!({"status": "error"}),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucina_delegate::types::{AgentId, Decision, Judgement, Risk};

    fn job(status: JobStatus) -> JobRecord {
        JobRecord {
            id: "1a2b3c4d-x".into(),
            agent: AgentId::Grok,
            answered_by: None,
            fallback: None,
            backend: "mock".into(),
            kind: Kind::Research,
            origin: Origin::Owner,
            caller: None,
            status,
            task: "t".into(),
            lang: "it".into(),
            session_id: "s".into(),
            channel: "web".into(),
            judgement: Some(Judgement {
                goal: String::new(),
                risk: Risk::Low,
                reversible: true,
                why: "non serve.".into(),
                decision: Decision::Skip,
                revised_task: None,
                source: "model".into(),
            }),
            created_at: String::new(),
            finished_at: None,
            duration_ms: 12_000,
            result: Some("Rust 1.95 è uscito.".into()),
            summary: None,
            note_slug: Some("grok-rust".into()),
            error: Some("timeout".into()),
            session: None,
            turns: 1,
            sandbox: None,
            branch: None,
            repo: None,
            undo: None,
        }
    }

    #[test]
    fn replies() {
        let r = |s, finished| Ran {
            lang: "en",
            job: Some(job(s)),
            refusal: None,
            finished,
        };
        assert!(
            plain_reply(&r(JobStatus::Done, true)).starts_with("Grok says: Rust 1.95 è uscito.")
        );
        assert!(plain_reply(&r(JobStatus::Done, true)).contains("Notes: grok-rust"));
        assert_eq!(
            plain_reply(&r(JobStatus::Running, false)),
            "I asked Grok: I will post the answer here as soon as it replies."
        );
        assert!(plain_reply(&r(JobStatus::Skipped, true))
            .contains("decided not to ask Grok: non serve."));
        assert!(plain_reply(&r(JobStatus::Error, true)).contains("(timeout)"));
        assert_eq!(
            action_result(&r(JobStatus::Running, false)),
            "[delegation grok research: running 12s]"
        );
        let refused = Ran {
            lang: "en",
            job: None,
            refusal: Some(Refusal::McpOrigin),
            finished: true,
        };
        assert!(plain_reply(&refused).contains("Lucina MCP"));
        assert_eq!(action_result(&refused), "[delegation refused: mcp_origin]");
        assert_eq!(channel_of("proactive"), "other");
    }

    // Review M1: on the planner mode this host runs (`LUCINA_PLANNER=json`, DELEGATION.md:16) a
    // delegation is started here, outside any tool loop, and until now no clock of the owner's turn
    // reached it — neither the self-review and clone inside `start()` nor the inline wait after it.
    // These two tests drive `run` with a short turn and an agent that never answers.

    /// The agent exists and never comes back: the job stays running, so nothing but the wait's own
    /// bound can end the run.
    struct NeverAnswers;

    #[async_trait::async_trait]
    impl lucina_delegate::agents::Agent for NeverAnswers {
        fn id(&self) -> AgentId {
            AgentId::Grok
        }
        fn supports(&self, _: Kind) -> bool {
            true
        }
        async fn backend(&self) -> Result<String, String> {
            Ok("never".into())
        }
        async fn run(
            &self,
            _: &lucina_delegate::agents::AgentJob,
        ) -> Result<lucina_delegate::agents::AgentReply, String> {
            std::future::pending::<()>().await;
            Err("never answers".into())
        }
    }

    /// A self-review that never returns: the state `start()` is in when the turn runs out (§2.4).
    struct SleepyJudge;

    #[async_trait::async_trait]
    impl lucina_llm::ChatModel for SleepyJudge {
        async fn complete(
            &self,
            _: lucina_llm::ChatRequest,
        ) -> Result<lucina_llm::ChatResponse, lucina_llm::LlmError> {
            std::future::pending::<Result<lucina_llm::ChatResponse, lucina_llm::LlmError>>().await
        }
    }

    /// A delegator of its own, on a temp dir: no agentd, no network, no other test's budget.
    fn engine(judge: bool) -> (Arc<Delegator>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = DelegateConfig::load(None, dir.path()).unwrap();
        cfg.sandbox_root = dir.path().join("sandboxes");
        cfg.isolation = lucina_delegate::config::Isolation::None;
        // The offer this host makes: longer than the turn these tests give it.
        cfg.inline_wait_secs = 30;
        cfg.judge = judge;
        cfg.judge_timeout_secs = 5;
        let judge_model: Option<Arc<dyn lucina_llm::ChatModel>> =
            judge.then(|| Arc::new(SleepyJudge) as Arc<dyn lucina_llm::ChatModel>);
        let d = Arc::new(Delegator::new(
            cfg,
            vec![Arc::new(NeverAnswers) as Arc<dyn lucina_delegate::agents::Agent>],
            judge_model,
            Arc::new(lucina_delegate::engine::NullSink),
            chrono_tz::Europe::Rome,
        ));
        (d, dir)
    }

    fn research() -> Request {
        Request {
            to: Some(AgentId::Grok),
            kind: Kind::Research,
            task: "chiedi le ultime notizie su Rust 1.95".into(),
            workspace: None,
            origin: Origin::Owner,
            depth: 0,
            caller: None,
            session_id: "secretary_fortuna-m1".into(),
            channel: "web".into(),
            lang: None,
            resume_job: None,
        }
    }

    #[tokio::test]
    async fn the_planner_paths_inline_wait_ends_inside_the_turn() {
        // The reviewer's numbers: `s.wait(d.inline_wait())` was a flat 20 s — here 30 s, whatever the
        // turn holds — on a path no tool loop bounds. Only the wait's own bound ends this run, so the
        // wait the tools path plans is the wait this one gets.
        let (d, _dir) = engine(false);
        let began = Instant::now();
        let ran = run(&d, research(), Some(Duration::from_millis(800))).await;
        let spent = began.elapsed();
        assert!(
            spent < Duration::from_secs(2),
            "the run outlasted the turn it was given: {spent:?}"
        );
        // §2.5: the job really started, so it is not a timeout — the turn stopped waiting for it and
        // says so, and nothing about it is invented.
        let job = ran.job.as_ref().expect("the delegation was started");
        assert_eq!(job.status, JobStatus::Running);
        assert!(!ran.finished);
        assert_eq!(
            plain_reply(&ran),
            "I asked Grok: I will post the answer here as soon as it replies."
        );
    }

    #[tokio::test]
    async fn a_start_that_cannot_fit_the_turn_is_cut_before_a_job_exists() {
        let (d, _dir) = engine(true);
        let turn = Duration::from_millis(400);
        let began = Instant::now();
        let ran = run(&d, research(), Some(turn)).await;
        let spent = began.elapsed();
        assert!(
            spent < Duration::from_secs(2),
            "the start outlasted the {turn:?} it was given: {spent:?}"
        );
        assert!(ran.job.is_none(), "a start the turn cut stores no job");
        // And the owner is told: `job: None` with no refusal would answer him with nothing at all.
        let reply = plain_reply(&ran);
        assert!(reply.contains("ran out"), "{reply}");
    }

    /// Review 4, finding 1, with the reviewer's input ("ask Grok the latest news about Rust 1.95"
    /// late in the owner's turn, the self-review still asking when the turn's clock fires): the cut
    /// was reported as *someone else's* problem. An agent was free and nothing was disallowed — the
    /// turn ran out of its own time, and that is what the owner's sentence, the memory line and the
    /// API code say, in English and in Danish.
    #[tokio::test]
    async fn a_cut_start_says_the_turn_ran_out_and_not_that_no_agent_was_free() {
        let (d, _dir) = engine(true);
        let turn = Duration::from_millis(600);
        let ran = run(&d, research(), Some(turn)).await;
        assert!(ran.job.is_none(), "a start the turn cut stores no job");
        let reply = plain_reply(&ran);
        assert!(reply.contains("This turn ran out of time"), "{reply}");
        assert!(reply.contains("ask again"), "{reply}");
        assert!(!reply.contains("No agent"), "{reply}");
        assert!(!reply.contains("folder"), "{reply}");
        // Review 5, finding 2: what was started is this arm's own truth, and here it is that nothing
        // was — the start was cut before it reached the store, which the refusal's reason says.
        assert!(reply.contains("nothing was started"), "{reply}");
        let r = ran.refusal.clone().expect("the cut is a refusal");
        // The same kind in memory (what the next turn reads) and in the API's code field.
        assert_eq!(r.code(), "out_of_time");
        assert_eq!(
            action_result(&Ran {
                lang: "en",
                job: None,
                refusal: Some(r.clone()),
                finished: false,
            }),
            "[delegation refused: out_of_time]"
        );
        let da = r.message("da");
        assert!(da.contains("løb ud for tid"), "{da}");
        assert!(da.contains("spørge igen"), "{da}");
        assert!(!da.contains("Ingen agent"), "{da}");
        assert!(!da.contains("mappe"), "{da}");
    }

    /// Review 5, finding 3, with the reviewer's input (the owner asks for a research job 0.5 s before
    /// his turn's deadline): he is told it ran out, and the operator who checks why finds the same
    /// refusal in the delegation ledger. This was the one refusal with no line there — `audit_refusal`
    /// was private to the engine, and a start the turn cut never reached it.
    #[tokio::test]
    async fn a_cut_start_is_audited_like_every_other_refusal() {
        let (d, dir) = engine(true);
        let ran = run(&d, research(), Some(Duration::from_millis(500))).await;
        assert!(ran.job.is_none(), "a start the turn cut stores no job");
        assert_eq!(
            ran.refusal.as_ref().map(|r| r.code()),
            Some("out_of_time"),
            "the same refusal the owner reads"
        );
        let ledger = std::fs::read_to_string(dir.path().join("lucina-rs/delegate-audit.jsonl"))
            .expect("the cut leaves its line in the ledger the operator reads");
        assert!(
            ledger.contains("\"outcome\":\"refused:out_of_time\""),
            "{ledger}"
        );
        assert!(ledger.contains("\"kind\":\"research\""), "{ledger}");
    }
}
