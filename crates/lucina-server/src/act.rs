//! Acting through an agent: what the owner asks for on one of his devices or machines, which she
//! has no tool of her own for ("turn on nespc and put Pokemon Diamond on this DSi"), goes to a
//! Lucina Agents run. `chat::act_turn` turns Jev's `agent_task` into a job; the job body is [`job`].
//!
//! - [`brief`]: the agent's prompt, from his words and the device he asked from. Pure.
//! - [`run`]: start the agent, poll it until it finishes or the time cap, read its final message
//!   through agentd (`POST /agents/{id}/wait` has it as `lastMessage`), word it for the owner.
//! - [`project`], [`spreadsheet`], [`bot_hospital_repair`]: the jobs that work in his project or on
//!   his Drive (`cursor_task`, `spreadsheet_update_task`) and the Bot Hospital's repair run through
//!   the same agent in [`workspace`], not through the retired dsh-remote Harness.
//! - [`crate::config::ActConfig`]: what she runs it with (`LUCINA_ACT_*`): a free opencode model
//!   and a mode that doesn't ask, never the flaw dispatcher's Claude policy.
//! - [`Hands`]: what [`run`] does to the world, so a test can stand in for agentd.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use lucina_tools::tools::reach::{agentd_request, allowed_model};
use serde_json::{json, Value};

use crate::config::ActConfig;
use crate::AppState;

/// The planner action and job action.
pub const ACTION: &str = "agent_task";
/// The agentd origin of every run started here is `service:lucina` (`agentd_request`).
const POLL: Duration = Duration::from_secs(5);
/// Failed status reads in a row before the run is given up.
const MAX_STATUS_ERRORS: u32 = 6;

/// Wire contract of agentd's CreateRequest.labels. No booleans or nulls.
pub type AgentLabels = BTreeMap<String, String>;

/// What [`AgentdHands::start_agent`] sends agentd: only the keys the settings carry.
pub fn agentd_body(
    act: &ActConfig,
    cwd: &str,
    prompt: &str,
    title: &str,
    labels: AgentLabels,
) -> Value {
    let mut labels = labels;
    labels
        .entry("from".into())
        .or_insert_with(|| "lucina".into());
    labels
        .entry("lucina.system".into())
        .or_insert_with(|| "true".into());
    labels
        .entry("lucina.browser".into())
        .or_insert_with(|| "true".into());
    let launch = lucina_tools::agent_launch::AgentLaunch {
        provider: act.provider.clone(),
        model: Some(act.model.clone()),
        cwd: cwd.to_string(),
        prompt: prompt.to_string(),
        title: clip(title, 80),
        labels,
        mode_id: act.mode.clone(),
        thinking_option_id: act.effort.clone(),
        workspace_id: None,
        queue: true,
        browser: true,
    };
    launch.to_value()
}

/// What the run does to the world: agentd on its socket, or a test's stand-in.
#[async_trait::async_trait]
pub trait Hands: Send + Sync {
    /// An agent working in `cwd`: its id.
    async fn start_agent(
        &self,
        act: &ActConfig,
        cwd: &str,
        prompt: &str,
        title: &str,
        labels: AgentLabels,
    ) -> Result<String, String>;
    /// The agent's status; `Ok(None)`: it no longer exists; `Err`: agentd can't say now.
    async fn agent_status(&self, id: &str) -> Result<Option<String>, String>;
    /// The agent's final message (and its error, if it ended on one) once it is not running.
    async fn agent_answer(&self, id: &str) -> Result<Answer, String>;
    async fn stop_agent(&self, id: &str);
}

/// What a finished agent left.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    pub text: Option<String>,
    pub error: Option<String>,
}

/// The real hands: agentd on its socket, as `service:lucina`.
pub struct AgentdHands;

impl AgentdHands {
    async fn agentd(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, String> {
        agentd_request(&crate::agentd::socket_path(), method, path, body).await
    }
}

#[async_trait::async_trait]
impl Hands for AgentdHands {
    async fn start_agent(
        &self,
        act: &ActConfig,
        cwd: &str,
        prompt: &str,
        title: &str,
        labels: AgentLabels,
    ) -> Result<String, String> {
        let mut body = agentd_body(act, cwd, prompt, title, labels);
        // A service cannot authorize edits in a main checkout. Ask agentd to own
        // the worktree and its lifecycle before submitting the prompt exactly once.
        // Linked worktrees have a .git file and already provide isolation.
        if !matches!(act.mode.as_deref(), Some("plan" | "read-only"))
            && std::path::Path::new(cwd).join(".git").is_dir()
        {
            let request = json!({
                "isolation": "worktree",
                "path": cwd,
                "title": clip(title, 80),
                "provider": act.provider,
            });
            let created = self.agentd("POST", "/workspaces", Some(&request)).await?;
            let ws = &created["workspace"];
            let id = ws["workspaceId"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("agentd returned no workspace id")?;
            if ws["isolation"] != "worktree" {
                return Err("agentd did not create an isolated worktree".into());
            }
            // agentd resolves an empty cwd from workspaceId. The original project
            // may also contain separate repositories absent from the checkout.
            body["workspaceId"] = json!(id);
            body["cwd"] = json!("");
            body["prompt"] = json!(format!(
                "Your working directory is an isolated worktree. The original project at {cwd} is read-only context. For a separate repository under it, use its own managed worktree.\n\n{prompt}"
            ));
            tracing::info!(workspace = id, "act: created agent workspace");
        }
        let v = self.agentd("POST", "/agents", Some(&body)).await?;
        v["id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "agentd returned no agent id".to_owned())
    }

    async fn agent_status(&self, id: &str) -> Result<Option<String>, String> {
        match self.agentd("GET", &format!("/agents/{id}"), None).await {
            Ok(v) => Ok(v["status"].as_str().map(str::to_owned)),
            Err(e) if e.starts_with("agentd 404") => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn agent_answer(&self, id: &str) -> Result<Answer, String> {
        // The agent is not running, so the wait answers at once with `{status, error?, lastMessage?}`.
        let v = self
            .agentd(
                "POST",
                &format!("/agents/{id}/wait?timeoutMs=1000"),
                Some(&json!({})),
            )
            .await?;
        Ok(Answer {
            text: v["lastMessage"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            error: v["error"].as_str().map(str::to_owned),
        })
    }

    async fn stop_agent(&self, id: &str) {
        if let Err(e) = self
            .agentd("POST", &format!("/agents/{id}/stop"), Some(&json!({})))
            .await
        {
            tracing::warn!(agent = id, error = %e, "act: couldn't stop the agent");
        }
    }
}

fn clip(s: &str, max: usize) -> String {
    lucina_delegate::types::clip(s, max)
}

/// How often the run looks at the agent, and when it gives up.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub poll: Duration,
    pub cap: Duration,
}

impl Timing {
    /// The act settings' run minutes, looked at every few seconds.
    pub fn of(act: &ActConfig) -> Self {
        Self {
            poll: POLL,
            cap: Duration::from_secs(act.minutes.max(1) * 60),
        }
    }
}

/// The agent's prompt: his request as he wrote it, the device he asked from and that it is on and
/// connected right now, what is known about that device and his machines, and the rules.
pub fn brief(message: &str, device_channel: &str) -> String {
    let device = crate::device::label(device_channel);
    let mut out = String::new();
    out.push_str("You are an agent started by Lucina, the owner's personal assistant, to carry out one request for him. He asked in his own words:\n\n");
    out.push_str(message.trim());
    out.push_str("\n\n");
    out.push_str(&format!(
        "He sent it from his {device} (channel `{device_channel}`). The {device} is switched on and connected to Lucina right now: this message came from it.\n\n"
    ));
    let notes = crate::device::agent_notes(device_channel);
    if !notes.is_empty() {
        out.push_str(&format!("About the {device}: {notes}\n\n"));
    }
    out.push_str(crate::device::MACHINES);
    out.push_str("\n\nRules:\n");
    out.push_str("- Do the thing he asked. Do not write code into repositories, and do not change anything he did not ask about.\n");
    out.push_str("- Kill nothing you did not start yourself.\n");
    out.push_str("- STOP and ask through `lucina_decide` (never proceed on your own) for anything that costs money, needs credentials or a password, accepts terms or an agreement, or sends a message in his name.\n");
    out.push_str(
        "- Finish with 1-3 plain sentences saying what was done, what was not, and why. No logs.\n",
    );
    out
}

/// The pilot run's brief (TC-C043 §3-f/§4.6). A single clean clone of one external
/// repository at a pinned commit, under [`lucina_delegate::config::Isolation::Locked`],
/// that runs only what the author ships and writes `report.md`. Unlike [`brief`] this is
/// not a device request and names no machine: it is the one fenced test the evaluation may
/// start on its own.
///
/// The text says what the fence really is, in the words `sandbox::pilot_command` builds it
/// with: a filesystem built for the run (only the read-only program and library tree and a
/// closed configuration allowlist; nothing of the owner's mounted in, no host mount or
/// system-information tree or
/// server environment), no network, no GPU device, an empty start environment but
/// PATH/LANG/HOME, memory/PIDs/CPU **and a wall clock** capped for the run as a *group* on
/// its systemd scope (`MemoryMax`/`TasksMax`/`CPUQuota`/`RuntimeMaxSec`/`TimeoutStopSec`), a
/// per-file size limit, and a total-bytes supervisor that stops the run and deletes its
/// directory. Nothing
/// is claimed that is not enforced (findings 4, 6, 11) — in particular `report.md` is the
/// run's only artifact, and the run's lifetime belongs to its scope: it is ended by
/// `RuntimeMaxSec` even if it `setsid`s out of its process group, and the time that stop may
/// take is its scope's own `TimeoutStopSec` rather than the manager's default. The fence is
/// proven by a run of the real sandbox under `LUCINA_REQUIRE_FENCE=1`, not by skipping
/// (findings 2, 3).
///
/// The stop-and-report rule mirrors §3-f's brief ("do not install anything; if you need
/// money, credentials or a network egress that is not a package fetch, stop and report") —
/// under `Locked` even a package fetch has no network, so the honest instruction is to stop
/// rather than try to route around the fence.
pub fn pilot_brief(task: &str, url: &str, sha: &str) -> String {
    let mut out = String::new();
    out.push_str(
        "You are an agent Lucina started to test whether one claim about an external project is true. \
         This is a pilot run: a single clean clone at a fixed commit in a scratch directory, behind a \
         fence. There is no network at all and no GPU device. You see a filesystem built for this run \
         alone: only the system's program and library directories read-only and a short allowlist of \
         public configuration — nothing of the owner's is mounted in, so the only part of the host's \
         paths that exists here is the empty chain of directories leading to the job; no host mount or \
         system-information tree, and no \
         variable from the server's environment apart from PATH, LANG and HOME. The run is capped as a \
         whole in memory, process count and CPU and given a hard time limit. It may write in two places: its \
         working directory, which is measured against a byte budget and whose files cannot grow past a size \
         limit, and its own size-capped temporary filesystems `/tmp` and `/dev/shm`; nothing else in its \
         filesystem can hold a file — its `/dev` is read-only apart from the device nodes a program opens, \
         which store nothing. If the run writes past its total byte budget it is \
         stopped and its directory deleted.\n\n",
    );
    out.push_str("The claim to test:\n");
    out.push_str(task.trim());
    out.push_str(&format!(
        "\n\nThe source is already cloned for you from `{url}` at commit `{sha}`, checked out detached \
         with no remote — read it, and run only what the author ships as a test or demo. Never assume the \
         clone is newer than `{sha}`; the commit you were given is the thing under test.\n\n"
    ));
    out.push_str(
        "Hard rules (what the fence actually holds you to: no network, no GPU, a build-for-the-run \
         filesystem with nothing of the owner's mounted in it, capped memory, processes, CPU, time \
         and bytes written):\n",
    );
    out.push_str("- Write your findings to `report.md` in the working directory; that file is the run's only artifact.\n");
    out.push_str("- Do not install anything (no pip, npm, apt or other host packages) and change nothing outside the working directory.\n");
    out.push_str("- If you need money, a credential or a password, a network egress, or a host install to continue, STOP: write what blocked you and what would unblock it into `report.md`. Do not try to get around the fence.\n");
    out.push_str("- Never write into one of the owner's repositories (there is no remote here, and none should be added).\n");
    out.push_str("- Kill nothing you did not start yourself.\n");
    out
}

/// Start the agent, wait for it, and word what it did. `word` turns the agent's final message into
/// the reply the owner reads. The agent is stopped when it overruns `timing.cap`.
/// `Ok((reply, raw))`: the reply and the agent's own final message.
pub async fn run<W, F>(
    hands: &dyn Hands,
    act: &ActConfig,
    prompt: &str,
    title: &str,
    cwd: &std::path::Path,
    timing: Timing,
    word: W,
) -> Result<(String, String), String>
where
    W: FnOnce(String) -> F,
    F: std::future::Future<Output = Result<String, String>>,
{
    allowed_model(&act.provider, Some(&act.model))?;
    tokio::fs::create_dir_all(cwd)
        .await
        .map_err(|e| format!("no working directory for the agent: {e}"))?;
    let cwd = cwd.display().to_string();
    let labels = AgentLabels::from([
        ("from".into(), "lucina".into()),
        ("act".into(), "true".into()),
    ]);
    let id = hands.start_agent(act, &cwd, prompt, title, labels).await?;
    tracing::info!(agent = %id, "act: agent started");
    let started = Instant::now();
    let mut errors = 0u32;
    loop {
        tokio::time::sleep(timing.poll).await;
        match hands.agent_status(&id).await {
            Ok(Some(s)) if s == "running" || s == "initializing" => errors = 0,
            Ok(Some(_)) => break,
            Ok(None) => return Err("the agent is gone: Lucina Agents no longer knows it".into()),
            Err(e) => {
                errors += 1;
                tracing::warn!(agent = %id, error = %e, "act: agentd can't say");
                if errors >= MAX_STATUS_ERRORS {
                    return Err(format!(
                        "I lost contact with Lucina Agents while the agent was working ({e})"
                    ));
                }
            }
        }
        if started.elapsed() >= timing.cap {
            hands.stop_agent(&id).await;
            return Err(format!(
                "the agent did not finish within {} minutes, so I stopped it",
                (timing.cap.as_secs() / 60).max(1)
            ));
        }
    }
    let answer = hands.agent_answer(&id).await?;
    let raw = match (answer.text, answer.error) {
        // An errored turn may still have partial assistant text.
        (Some(text), None) => text,
        (_, Some(e)) => return Err(format!("the agent ended on an error: {}", clip(&e, 200))),
        (None, None) => return Err("the agent finished without saying what it did".into()),
    };
    let reply = word(raw.clone()).await?;
    Ok((reply, raw))
}

/// The owner is told the class of the model's refusal, never the provider's own words: this text
/// reaches the job record, the timeline and his phone, so the provider's body goes to the log only.
fn reply_failed(st: &AppState, job_id: &str, e: &lucina_llm::LlmError) -> String {
    tracing::error!(job_id = %job_id, error = %e, "act job reply call failed");
    crate::planner::model_error_text_with(
        e,
        &crate::planner::turn_lang(),
        crate::planner::CardHolder::read(st),
    )
    .to_owned()
}

/// The job body of an `agent_task`: [`run`] over agentd, worded by the planner.
pub async fn job(
    st: &AppState,
    t: &crate::planner::TurnInput<'_>,
    plan: &Value,
    job_id: &str,
) -> Result<(String, String), String> {
    let message = plan["task"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(t.user_text);
    let channel = plan["channel"].as_str().unwrap_or("web");
    let prompt = plan["brief"]
        .as_str()
        .map(str::to_owned)
        .filter(|b| !b.trim().is_empty())
        .unwrap_or_else(|| brief(message, channel));
    // Whatever produced the brief, the prompt an agent runs with is sanitized like the other three.
    let prompt = crate::jobs::sanitize_task_prompt(&prompt)?;
    let act = &st.cfg.act;
    // Device jobs need scratch space, never a repository. The live data_dir
    // itself sits inside a protected checkout.
    let scratch = tempfile::Builder::new()
        .prefix("lucina-act-")
        .tempdir()
        .map_err(|e| format!("no working directory for the agent: {e}"))?;
    let cwd = scratch.path();
    let title = format!("Lucina act: {}", clip(message, 60));
    run(&AgentdHands, act, &prompt, &title, cwd, Timing::of(act), |answer| async move {
        st.planner
            .generate_skill_reply(
                t,
                "Lucina Agents",
                &answer,
                "Answer in 1-3 short sentences. Say what the agent did, or what blocked it. No raw logs.",
            )
            .await
            .map_err(|e| reply_failed(st, job_id, &e))
    })
    .await
}

/// `jobs::blocker` for an `agent_task`: the agents' daemon has to be there.
pub fn blocker() -> Option<String> {
    if crate::agentd::socket_path().exists() {
        None
    } else {
        Some(
            "Lucina Agents (agentd) isn't running, so I can't start an agent for that right now."
                .into(),
        )
    }
}

// ------------------------------------------------- project and spreadsheet work

/// Where project work runs: `LUCINA_WORK_WORKSPACE`, else the workspace of [`crate::jobs::DshConfig`]
/// (`DSH_REMOTE_WORKSPACE`, then `HERMES_HARNESS_WORKSPACE`, then the SecretaryIOS checkout).
pub fn workspace(st: &AppState) -> std::path::PathBuf {
    std::env::var_os("LUCINA_WORK_WORKSPACE")
        .map(std::path::PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::PathBuf::from(&st.cfg.dsh.workspace))
}

/// One task of the workspace through Lucina Agents: the prompt, sanitized, to an agent in
/// [`workspace`], and the planner's wording of what it did (`skill`, `instruction`).
async fn workspace_task(
    st: &AppState,
    t: &crate::planner::TurnInput<'_>,
    prompt: &str,
    skill: &str,
    instruction: &str,
    job_id: &str,
) -> Result<(String, String), String> {
    let prompt = crate::jobs::sanitize_task_prompt(prompt)?;
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err("Lucina Agents task prompt is empty".into());
    }
    let act = &st.cfg.act;
    let cwd = workspace(st);
    let title = format!("Lucina Agents: {}", clip(prompt, 60));
    run(
        &AgentdHands,
        act,
        prompt,
        &title,
        &cwd,
        Timing::of(act),
        |answer| async move {
            st.planner
                .generate_skill_reply(t, skill, &answer, instruction)
                .await
                .map_err(|e| reply_failed(st, job_id, &e))
        },
    )
    .await
}

/// The `cursor_task` job body: the planner's prompt for the project, through Lucina Agents.
pub async fn project(
    st: &AppState,
    t: &crate::planner::TurnInput<'_>,
    prompt: &str,
    job_id: &str,
) -> Result<(String, String), String> {
    workspace_task(
        st,
        t,
        prompt,
        "Lucina Agents",
        "Answer in 1-3 short sentences. Say what was done or found. Do not dump raw logs.",
        job_id,
    )
    .await
}

/// The `spreadsheet_update_task` job body: [`crate::jobs::spreadsheet_prompt`] through Lucina
/// Agents, and a reply that says "updated" only on the agent's own `Verification: PASS`.
pub async fn spreadsheet(
    st: &AppState,
    t: &crate::planner::TurnInput<'_>,
    spreadsheet_name: &str,
    instruction: &str,
    user_text: &str,
    memory: &str,
    job_id: &str,
) -> Result<(String, String), String> {
    let prompt = crate::jobs::spreadsheet_prompt(spreadsheet_name, instruction, user_text, memory);
    workspace_task(
        st,
        t,
        &prompt,
        "Google Drive spreadsheet update through Lucina Agents",
        "Answer in 1-3 short sentences. Say updated only if the result contains \"Verification: PASS\"; otherwise say it was not confirmed.",
        job_id,
    )
    .await
}

/// The Bot Hospital repair: `None` when there is nothing to run it with (jobs off, or no agentd),
/// else the agent's own answer to the repair prompt.
pub async fn bot_hospital_repair(st: &AppState, prompt: &str) -> Option<Result<String, String>> {
    if !st.cfg.jobs_enabled || !crate::agentd::socket_path().exists() {
        return None;
    }
    let prompt = match crate::jobs::sanitize_task_prompt(prompt) {
        Ok(p) => {
            let p = p.trim();
            if p.is_empty() {
                return Some(Err("Bot Hospital repair prompt is empty".into()));
            }
            p.to_owned()
        }
        Err(e) => return Some(Err(e)),
    };
    let act = &st.cfg.act;
    let cwd = workspace(st);
    let out = run(
        &AgentdHands,
        act,
        &prompt,
        "Bot Hospital repair",
        &cwd,
        Timing::of(act),
        |answer| async move { Ok::<String, String>(answer) },
    )
    .await;
    Some(out.map(|(_, answer)| answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DEFAULT_ACT_MODEL, DEFAULT_ACT_PROVIDER};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        /// What each started agent was asked for, in the shape agentd gets.
        started: Mutex<Vec<Value>>,
        stopped: Mutex<Vec<String>>,
        /// Statuses to give, in order; the last one repeats.
        statuses: Mutex<Vec<Result<Option<String>, String>>>,
        answer: Mutex<Answer>,
        down: bool,
    }

    #[async_trait::async_trait]
    impl Hands for Fake {
        async fn start_agent(
            &self,
            act: &ActConfig,
            cwd: &str,
            prompt: &str,
            title: &str,
            labels: AgentLabels,
        ) -> Result<String, String> {
            if self.down {
                return Err("Lucina Agents (agentd) is not reachable: no such file".into());
            }
            self.started
                .lock()
                .unwrap()
                .push(agentd_body(act, cwd, prompt, title, labels));
            Ok("ag-1".into())
        }
        async fn agent_status(&self, _id: &str) -> Result<Option<String>, String> {
            let mut s = self.statuses.lock().unwrap();
            if s.len() > 1 {
                s.remove(0)
            } else {
                s[0].clone()
            }
        }
        async fn agent_answer(&self, _id: &str) -> Result<Answer, String> {
            Ok(self.answer.lock().unwrap().clone())
        }
        async fn stop_agent(&self, id: &str) {
            self.stopped.lock().unwrap().push(id.into());
        }
    }

    /// The act settings with nothing set: what Lucina runs on her own.
    fn act() -> ActConfig {
        ActConfig::from_lookup(&|_| None)
    }

    fn quick() -> Timing {
        Timing {
            poll: Duration::from_millis(5),
            cap: Duration::from_millis(80),
        }
    }

    fn running() -> Result<Option<String>, String> {
        Ok(Some("running".into()))
    }

    fn idle() -> Result<Option<String>, String> {
        Ok(Some("idle".into()))
    }

    async fn worded(answer: String) -> Result<String, String> {
        Ok(format!("worded: {answer}"))
    }

    #[tokio::test]
    async fn act_run_starts_one_agent_with_the_brief_and_returns_its_answer_worded() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("act").join("job-1");
        let h = Fake {
            statuses: Mutex::new(vec![running(), running(), idle()]),
            answer: Mutex::new(Answer {
                text: Some("Pokemon Diamond is on the DSi's SD card.".into()),
                error: None,
            }),
            ..Fake::default()
        };
        let b = brief(
            "Accendi nespc e passami Pokemon Diamante su questo DSi",
            "dsi",
        );
        let (reply, raw) = run(&h, &act(), &b, "t", &cwd, quick(), worded)
            .await
            .unwrap();
        assert_eq!(raw, "Pokemon Diamond is on the DSi's SD card.");
        assert_eq!(reply, "worded: Pokemon Diamond is on the DSi's SD card.");
        let started = h.started.lock().unwrap();
        assert_eq!(started.len(), 1, "exactly one agent");
        assert_eq!(started[0]["prompt"], b, "the brief is the prompt");
        assert_eq!(started[0]["cwd"], cwd.display().to_string());
        assert_eq!(
            started[0]["provider"], DEFAULT_ACT_PROVIDER,
            "her own settings, not the flaw dispatcher's Claude"
        );
        assert_eq!(started[0]["model"], DEFAULT_ACT_MODEL, "a free model");
        assert_eq!(
            started[0]["modeId"], "build",
            "a mode that runs its tools without asking: nobody answers a prompt here"
        );
        assert!(
            started[0].get("thinkingOptionId").is_none(),
            "no effort set, so the key isn't sent"
        );
        assert!(cwd.is_dir(), "the per-job directory was made");
        assert!(h.stopped.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn act_run_that_overruns_stops_the_agent_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let h = Fake {
            statuses: Mutex::new(vec![running()]),
            ..Fake::default()
        };
        let e = run(&h, &act(), "b", "t", dir.path(), quick(), worded)
            .await
            .unwrap_err();
        assert!(
            e.contains("did not finish") && e.contains("stopped it"),
            "{e}"
        );
        assert_eq!(*h.stopped.lock().unwrap(), vec!["ag-1".to_owned()]);
    }

    #[tokio::test]
    async fn act_run_with_agentd_down_is_an_error_and_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let h = Fake {
            down: true,
            statuses: Mutex::new(vec![idle()]),
            ..Fake::default()
        };
        let e = run(&h, &act(), "b", "t", dir.path(), quick(), worded)
            .await
            .unwrap_err();
        assert!(e.contains("not reachable"), "{e}");
        assert!(h.started.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn act_run_reports_an_agent_that_ended_on_an_error_or_said_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let h = Fake {
            statuses: Mutex::new(vec![Ok(Some("error".into()))]),
            answer: Mutex::new(Answer {
                text: Some("Starting the task".into()),
                error: Some("quota".into()),
            }),
            ..Fake::default()
        };
        let e = run(&h, &act(), "b", "t", dir.path(), quick(), worded)
            .await
            .unwrap_err();
        assert!(
            e.contains("ended on an error") && e.contains("quota"),
            "{e}"
        );
        let h = Fake {
            statuses: Mutex::new(vec![idle()]),
            ..Fake::default()
        };
        let e = run(&h, &act(), "b", "t", dir.path(), quick(), worded)
            .await
            .unwrap_err();
        assert!(e.contains("without saying"), "{e}");
        let h = Fake {
            statuses: Mutex::new(vec![Ok(None)]),
            ..Fake::default()
        };
        let e = run(&h, &act(), "b", "t", dir.path(), quick(), worded)
            .await
            .unwrap_err();
        assert!(e.contains("gone"), "{e}");
    }

    #[test]
    fn act_brief_has_the_request_the_device_and_the_four_stops() {
        let b = brief(
            "Accendi i Anespici e passami Pokémon Diamante su questo DSi",
            "dsi",
        );
        assert!(
            b.contains("Accendi i Anespici e passami Pokémon Diamante su questo DSi"),
            "verbatim"
        );
        assert!(b.contains("Nintendo DSi"));
        assert!(b.contains("connected"));
        assert!(b.contains("switched on"));
        for stop in [
            "costs money",
            "credentials or a password",
            "accepts terms",
            "sends a message in his name",
        ] {
            assert!(b.contains(stop), "{stop}");
        }
        assert!(b.contains("lucina_decide"));
        assert!(
            b.contains("dsi.sh") && b.contains("SITE BOOT"),
            "device notes"
        );
        assert!(b.contains("nespc") && b.contains("nezopt"));
        assert!(
            b.contains("do not write code into repositories")
                || b.contains("Do not write code into repositories")
        );
        assert!(b.contains("Kill nothing you did not start"));
        let mac = brief("apri Safari", "mac");
        assert!(mac.contains("Mac") && mac.contains("connected") && !mac.contains("dsi.sh"));
    }

    #[test]
    fn pilot_brief_names_the_pin_the_fence_and_the_report_artifact() {
        let b = pilot_brief(
            "KV-cache is O(1) at 27 MB on a 35B model, under MIT-NC",
            "https://github.com/Symbolia-Assured/x",
            "deadbeefcafe0001",
        );
        assert!(b.contains("27 MB"), "the claim verbatim");
        assert!(
            b.contains("https://github.com/Symbolia-Assured/x"),
            "the url"
        );
        assert!(b.contains("deadbeefcafe0001"), "the pinned commit");
        assert!(b.contains("no remote"), "nothing to push back to");
        assert!(b.contains("report.md"), "the artifact");
        assert!(b.contains("no network"), "the fence");
        // Finding 4: the brief says what the fence enforces, in those words. Not a
        // "disk" limit, which nothing applies as such.
        assert!(b.contains("no GPU"), "no card in the fence (finding 8)");
        assert!(
            b.contains("memory, process count and CPU")
                && b.contains("size limit")
                && b.contains("total byte budget"),
            "{b}"
        );
        assert!(!b.contains("capped memory, disk"), "no invented disk cap");
        assert!(b.contains("Do not install"), "no installs");
        assert!(b.contains("STOP"), "stop and report on a boundary");
        assert!(b.contains("Kill nothing you did not start"));
        // Findings 6/11: the brief names the caps the fence now really carries — a wall
        // clock on the scope, and a filesystem built for the run rather than the host's
        // with pieces hidden. Before this fix the brief claimed neither (and claimed host
        // files merely "not visible").
        assert!(
            b.contains("hard time limit"),
            "the wall clock is a cap (finding 6)"
        );
        assert!(
            b.contains("filesystem built for this run"),
            "the fence builds the run its own filesystem (finding 11)"
        );
        assert!(
            !b.contains("no host configuration is visible"),
            "no longer claims host files are merely hidden (finding 11)"
        );
        // Finding 1: what it says about the run's filesystem is what the fence gives — nothing of
        // the owner's mounted in, and the empty ancestor chain of the job path named as the
        // disclosure, instead of a flat promise that no home directory is visible.
        assert!(
            b.contains("nothing of the owner's is mounted in")
                && b.contains("the empty chain of directories leading to the job"),
            "the disclosure the brief states is the real one: {b}"
        );
        assert!(
            !b.contains("no home directory"),
            "no claim broader than what is built: {b}"
        );
        // Finding N1: the writable set the brief names is the set the argv mounts — two places, each
        // bounded, and a `/dev` that holds no file without pretending a program cannot open its nodes.
        assert!(
            b.contains("write in two places")
                && b.contains("/tmp")
                && b.contains("/dev/shm")
                && b.contains("size-capped")
                && b.contains("device nodes"),
            "the brief does not name the run's writable set: {b}"
        );
        assert!(
            !b.contains("takes a write, its `/dev` included"),
            "the brief still claims `/dev` takes no write at all, which `>/dev/null` contradicts: {b}"
        );
        assert!(
            !b.contains("lucina_decide") && !b.contains("He sent it from"),
            "a pilot run is not a device request and does not go through the decisions tool"
        );
    }
}
