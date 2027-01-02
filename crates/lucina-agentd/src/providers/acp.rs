//! Agents that speak the Agent Client Protocol over stdio (JSON-RPC, one JSON object
//! per line): Cursor (`cursor-agent acp`), OpenCode (`opencode acp`), Copilot
//! (`copilot --acp`), and any agent listed in `~/.config/lucina-agentd/acp.toml`.
//! Paseo: `acp-agent.js`, `generic-acp-agent.js`, `cursor-acp-agent.js`,
//! `copilot-acp-agent.js` (Paseo drives OpenCode through `opencode serve`; its ACP
//! mode covers the same flow).
//!
//! - `initialize`, then `session/new` or `session/load`. Updates replayed during a
//!   load are dropped, because the timeline is already stored.
//! - `session/prompt` is answered when the turn ends, so it runs in the
//!   background. `session/cancel` interrupts it.
//! - `session/update` chunks become assistant, reasoning, tool-call and plan items.
//! - `session/request_permission` becomes a permission request whose actions are
//!   the agent's options.
//!
//! The client doesn't offer file system or terminal methods. Agents use their own
//! tools.
//!
//! **Turn watch** ([`lucina_agents::turn_watch`]): a turn the agent never ends is ended
//! as a quota stop when the agent's own error log reports a usage limit for the session
//! (OpenCode on Zen's free tier: `Free usage limit reached`, then silence), or when it
//! sends nothing for its stall time while no tool call and no permission request is open.
//! The manager then hands the run on like any quota stop (`manager/handoff.rs`).
//! `LUCINA_AGENTD_ACP_STALL_SECS` overrides every agent's stall time (0 = off).
//!
//! **Model list** ([`ModelSource`]): a custom agent may name its `default_model` and a loopback
//! `models_url` (an OpenAI-style list). `info()` never waits for it: the fetch runs in the
//! background at startup and again once the cached list is 60 s old and the providers are asked,
//! a failed fetch keeps the last list, and a new run on a model the list does not carry is refused
//! before the agent starts. The ask goes to this machine directly: no proxy from the environment,
//! no redirect, and `localhost` pinned to the loopback addresses ([`models_client`]).
//!
//! A list entry carries what a picker shows beyond the id — `label`, the context window, whether it
//! takes images, where its bytes live and how big they are, which one is the default, the reasoning
//! effort it prefers, and the aliases it answers to ([`GatewayModel`]). A gateway that only answers
//! `id` and `context_window` is read as it always was.
//!
//! **Reasoning effort**: a run's `thinking_option_id` reaches the agent twice — as `{effort}` on the
//! launch command line and as `LUCINACODE_REASONING_EFFORT` in its environment, the way
//! `deploy/lucina-agentd/lucinacode-acp.sh` builds the sampler settings of the turn. What the session
//! was started with is what [`Session::runtime_info`] reports back. An effort outside the five the
//! script knows (`xhigh` from a run rewound off Claude, say) is never put on LucinaCode's command
//! line — the script would refuse it and crash the launch — so its `--effort` pair drops and only the
//! environment carries it, where the script falls back to the gateway's own preference.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lucina_agents::permission::{
    ActionVariant, Behavior, PermissionAction, PermissionKind, PermissionRequest,
};
use lucina_agents::timeline::{
    SearchDetail, TodoEntry, TodoStatus, ToolCall, ToolCallDetail, ToolCallStatus,
};
use lucina_agents::turn_watch::{self, Verdict, WatchFacts};
use lucina_agents::types::{AgentMode, Capabilities, PersistenceHandle, RuntimeInfo};
use lucina_agents::{PermissionResponse, StreamEvent, TimelineItem};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::sync::mpsc::UnboundedReceiver;

use super::acp_subagents::{is_task_call, Children, Ended};
use crate::jsonrpc::{Incoming, Rpc, RpcError};
use crate::process::{resolve_program, Proc, Registry, Spec};
use crate::provider::{
    EventSink, ModelInfo, Provider, ProviderError, ProviderInfo, Session, SessionConfig,
};

const RPC_TIMEOUT: Duration = Duration::from_secs(120);
const TURN_TIMEOUT: Duration = Duration::from_secs(24 * 3600);

/// One ACP agent: how to launch it and what to call it.
#[derive(Debug, Clone)]
pub struct AcpDef {
    pub id: &'static str,
    pub label: &'static str,
    pub bin: &'static str,
    /// Arguments; `{model}` and `{effort}` are replaced, and each pair is dropped when there is
    /// no model or no effort to put there.
    pub args: &'static [&'static str],
    /// `clientCapabilities._meta` sent at `initialize`.
    pub client_meta: Option<&'static str>,
    /// Seconds without output (nothing open) after which a turn counts as stalled.
    pub stall_secs: Option<u64>,
    /// The agent's own log, where it reports errors it never sends over ACP (`~` = home).
    pub error_log: Option<&'static str>,
}

/// The ACP agents agentd knows (Paseo's built-in and plugin providers).
pub fn builtin() -> Vec<AcpDef> {
    vec![
        // The parameterized picker exposes Cursor's model parameters (context,
        // reasoning effort, fast) as separate config options (Paseo
        // CURSOR_CLIENT_CAPABILITY_META); without it, `grok-4.7` resolves to fast=true.
        AcpDef {
            id: "cursor",
            label: "Cursor",
            bin: "cursor-agent",
            args: &["--model", "{model}", "acp"],
            client_meta: Some(r#"{"parameterizedModelPicker":true}"#),
            stall_secs: Some(600),
            error_log: None,
        },
        // OpenCode logs Zen's "Free usage limit reached" and then never answers the prompt.
        AcpDef {
            id: "opencode",
            label: "OpenCode",
            bin: "opencode",
            args: &["acp"],
            client_meta: None,
            stall_secs: Some(300),
            error_log: Some("~/.local/share/opencode/log/opencode.log"),
        },
        AcpDef {
            id: "copilot",
            label: "Copilot",
            bin: "copilot",
            args: &["--acp"],
            client_meta: None,
            stall_secs: Some(600),
            error_log: None,
        },
    ]
}

/// A custom agent from `~/.config/lucina-agentd/acp.toml`:
/// `[agents.kimi] label = "Kimi", command = ["kimi", "--acp"]`.
#[derive(Debug, Clone, Deserialize)]
pub struct CustomAcp {
    #[serde(default)]
    pub label: Option<String>,
    pub command: Vec<String>,
    /// The turn watch's stall time (none by default: a local model may queue for its GPU).
    #[serde(default)]
    pub stall_secs: Option<u64>,
    /// The agent's own error log, for usage limits it never reports over ACP.
    #[serde(default)]
    pub error_log: Option<String>,
    /// The model a run gets when it asks for none; advertised with `isDefault`.
    #[serde(default)]
    pub default_model: Option<String>,
    /// An OpenAI-style model list the agent advertises, loopback only ([`loopback_models_url`]).
    #[serde(default)]
    pub models_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct CustomFile {
    #[serde(default)]
    agents: std::collections::BTreeMap<String, CustomAcp>,
}

/// How an `acp.toml` `models_url` has to look: only a gateway on this machine is asked, and
/// never with credentials. `MODELS_URL_RULE` is what the reader says when it refuses one.
const MODELS_URL_RULE: &str =
    "models_url must be an http:// URL on 127.0.0.1, localhost or [::1] with no user info";

/// The loopback `models_url` of an agent, or `None` when it names anything else (another host,
/// `https`, a host that merely starts with `localhost`, user info, a non-URL).
///
/// `localhost` is kept as a form an owner may write, because that is what a gateway on this machine
/// reads as, and it is never resolved by name: [`models_client`] pins it to the loopback addresses
/// with [`LoopbackDns`], so the name cannot be pointed at another host by `/etc/hosts` or a
/// resolver answer.
fn loopback_models_url(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw).ok()?;
    if url.scheme() != "http" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    // An IPv6 host is written between brackets in the URL.
    let host = url.host_str()?.trim_matches(|c| c == '[' || c == ']');
    match host {
        "127.0.0.1" | "localhost" | "::1" => Some(url.to_string()),
        _ => None,
    }
}

/// The custom agents whose program exists, as providers.
pub fn custom(registry: &Registry) -> Vec<Arc<dyn Provider>> {
    let path = PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".config/lucina-agentd/acp.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let file: CustomFile = match toml::from_str(&text) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "unreadable acp.toml");
            return Vec::new();
        }
    };
    providers_from(file, registry)
}

/// The agents of a read `acp.toml`, as providers. One whose `models_url` is not loopback is
/// refused here with a single warning and keeps advertising only its `default_model`.
fn providers_from(file: CustomFile, registry: &Registry) -> Vec<Arc<dyn Provider>> {
    file.agents
        .into_iter()
        .filter_map(|(id, agent)| {
            let (program, args) = agent.command.split_first()?;
            let bin = resolve_program(program)?;
            let provider = AcpProvider {
                id: id.clone(),
                label: agent.label.unwrap_or_else(|| id.clone()),
                bin,
                args: args.to_vec(),
                default_model: agent.default_model.clone(),
                client_meta: None,
                registry: Some(registry.clone()),
                stall: stall_override()
                    .unwrap_or(agent.stall_secs.map(Duration::from_secs))
                    .filter(|d| !d.is_zero()),
                error_log: agent.error_log.as_deref().map(expand_home),
            };
            let url = match agent.models_url.as_deref() {
                Some(raw) => match loopback_models_url(raw) {
                    Some(url) => url,
                    None => {
                        tracing::warn!(
                            agent = %provider.id,
                            models_url = %raw,
                            rule = MODELS_URL_RULE,
                            "refusing acp.toml models_url: the agent advertises only its default_model"
                        );
                        return Some(Arc::new(provider) as Arc<dyn Provider>);
                    }
                },
                None => return Some(Arc::new(provider) as Arc<dyn Provider>),
            };
            Some(ModelSource::wrap(provider, url))
        })
        .collect()
}

/// How long a cached model list is used before somebody asking for the providers re-arms the
/// background fetch.
const MODELS_TTL: Duration = Duration::from_secs(60);
/// How long the gateway may take to answer; a fetch that outstays it keeps the last list.
const MODELS_TIMEOUT: Duration = Duration::from_secs(2);
/// The whole answer is read up to here, however the gateway frames it.
const MODELS_MAX_BYTES: usize = 256 * 1024;
/// At most this many models are advertised.
const MODELS_MAX: usize = 64;
/// An advertised id is at most this many bytes, of these characters.
const MODEL_ID_MAX_BYTES: usize = 128;
/// A label or a tier shown in the picker is at most this many characters.
const MODEL_TEXT_MAX_CHARS: usize = 128;
/// At most this many aliases are kept for one model.
const MODEL_ALIASES_MAX: usize = 32;

/// How a reasoning effort reaches a start script's environment, next to `{effort}` on its command
/// line. A script that does not read it is none the worse for having it.
const REASONING_EFFORT_ENV: &str = "LUCINACODE_REASONING_EFFORT";
/// An effort token handed to a child is at most this many bytes, of letters, digits, `_` and `-`.
const EFFORT_MAX_BYTES: usize = 32;
/// The reasoning efforts a gateway's `default_reasoning` may name, the same five
/// `lucinacode-acp.sh` builds sampler settings for.
const REASONING_EFFORTS: [&str; 5] = ["off", "low", "medium", "high", "max"];

/// An id the gateway reports that can be advertised and handed to a start script as data:
/// non-empty, bounded, and letters, digits, space and `. : _ - /`.
fn model_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MODEL_ID_MAX_BYTES
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | ':' | '_' | '-' | '/'))
}

/// A reasoning effort that is safe to put on a child's command line and environment: non-empty,
/// bounded, and letters, digits, `_` and `-`. Anything else is dropped, so the agent runs with the
/// effort it would have used anyway. An effort is not limited to the five a gateway may name as its
/// default: another agent's own scale is its business.
fn reasoning_effort_ok(e: &str) -> bool {
    !e.is_empty()
        && e.len() <= EFFORT_MAX_BYTES
        && e.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Gateway text shown in the picker: control characters stripped, trimmed, and cut at
/// [`MODEL_TEXT_MAX_CHARS`] characters, so one long answer cannot fill a device's model list and no
/// control or ANSI byte reaches a picker to be echoed back. `None` when nothing is left of it.
fn model_text(raw: &str) -> Option<String> {
    let t: String = raw.chars().filter(|c| !c.is_control()).collect();
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    Some(t.chars().take(MODEL_TEXT_MAX_CHARS).collect())
}

/// What the gateway says a model takes in, next to the window it was measured with.
///
/// A rich entry — one that carries a `label`, an `input`, a `storage_tier` or a `size_gib` — is read
/// into one short line of what a person picks on: `128k · Vision · nvme · 32.1G`. An entry with
/// nothing but `context_window` is said the way it always was (`context 122880 tokens`), because
/// that is the only thing such a gateway reports.
fn model_description(entry: &Value) -> Option<String> {
    let window = entry["context_window"].as_u64();
    let rich = ["label", "input", "storage_tier", "size_gib"]
        .iter()
        .any(|k| entry.get(*k).is_some_and(|v| !v.is_null()));
    if !rich {
        return window.map(|n| format!("context {n} tokens"));
    }
    let mut parts: Vec<String> = Vec::new();
    match window {
        // A window that divides by 1024 is a size, and said as one: 131072 is 128k.
        Some(n) if n >= 1024 && n % 1024 == 0 => parts.push(format!("{}k", n / 1024)),
        Some(n) => parts.push(format!("{n} tok")),
        None => {}
    }
    if entry["input"]
        .as_array()
        .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some("image")))
    {
        parts.push("Vision".to_string());
    }
    if let Some(tier) = entry["storage_tier"].as_str().and_then(model_text) {
        parts.push(tier);
    }
    if let Some(gib) = entry["size_gib"].as_f64() {
        parts.push(format!("{gib:.1}G"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The aliases a model answers to: bounded ids, each once, at most [`MODEL_ALIASES_MAX`] of them.
fn model_aliases(entry: &Value, id: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for alias in entry["aliases"].as_array().into_iter().flatten() {
        if out.len() >= MODEL_ALIASES_MAX {
            break;
        }
        let Some(a) = alias.as_str().filter(|a| model_id_ok(a)) else {
            continue;
        };
        if a != id && !out.iter().any(|kept| kept == a) {
            out.push(a.to_string());
        }
    }
    out
}

/// The effort a gateway names for a model, when it names one of the five.
fn default_reasoning(entry: &Value) -> Option<String> {
    entry["default_reasoning"]
        .as_str()
        .map(str::trim)
        .filter(|e| REASONING_EFFORTS.contains(e))
        .map(str::to_string)
}

/// One model of a gateway's list, as far as it is worth showing.
#[derive(Debug, Clone, PartialEq, Default)]
struct GatewayModel {
    id: String,
    /// What the gateway calls it, for the picker; `None` = the id stands.
    label: Option<String>,
    description: Option<String>,
    /// `default` on the entry: what a run gets when the agent names no `default_model` of its own.
    is_default: bool,
    default_thinking_option_id: Option<String>,
    /// Other ids this model answers to.
    aliases: Vec<String>,
}

/// What a `models_url` answered last.
#[derive(Default)]
struct CacheState {
    /// When the list was last fetched or tried, whatever came of it.
    tried_at: Option<Instant>,
    /// The last good list; a failed fetch keeps it.
    models: Vec<GatewayModel>,
    /// `"ok"` or the last error, so a failure is logged once per change of state, not per ask.
    outcome: Option<String>,
    fetching: bool,
}

/// The model list of one custom agent, fetched off the request path from its loopback gateway.
struct ModelCache {
    agent: String,
    url: String,
    default_model: Option<String>,
    state: Mutex<CacheState>,
}

impl ModelCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Starts a background fetch when the cached list is older than [`MODELS_TTL`] and none is
    /// running. Returns at once: `info()` calls it, so a stale list is renewed by the asking
    /// itself and the daemon's first provider registration starts the first fetch.
    fn kick(self: &Arc<Self>) {
        let mut st = self.lock();
        if st.fetching || st.tried_at.is_some_and(|t| t.elapsed() < MODELS_TTL) {
            return;
        }
        // With no runtime around (the CLI, a plain unit test) nothing can run in the background.
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        st.fetching = true;
        drop(st);
        let this = self.clone();
        tokio::spawn(async move {
            // Whatever ends the task — its answer, a panic, a runtime taking the task away — the
            // fetch is over with, and the next ask can start a new one.
            let _finished = FetchGuard {
                cache: this.clone(),
            };
            this.record(fetch_models(&this.url).await);
        });
    }

    /// Stores the outcome of a fetch: a good list replaces the cached one, a failure keeps the
    /// last good list. Logging happens once per change of state, not once per ask. The `fetching`
    /// flag is [`FetchGuard`]'s to clear, so it falls even when this never runs.
    fn record(&self, result: Result<Vec<GatewayModel>, String>) {
        let mut st = self.lock();
        st.tried_at = Some(Instant::now());
        let error = match result {
            Ok(models) => {
                st.models = models;
                None
            }
            Err(e) => Some(e),
        };
        let outcome = error.clone().unwrap_or_else(|| "ok".to_string());
        if st.outcome.as_deref() == Some(outcome.as_str()) {
            return;
        }
        st.outcome = Some(outcome);
        let models = st.models.len();
        drop(st);
        match error {
            None => tracing::info!(
                agent = %self.agent,
                url = %self.url,
                models,
                "fetched the agent's model list"
            ),
            Some(e) => tracing::warn!(
                agent = %self.agent,
                url = %self.url,
                error = %e,
                models,
                "model list not fetched: keeping the last one"
            ),
        }
    }

    /// What `lagent providers --json` shows: the cached list in the gateway's order, with the
    /// default model first when the gateway does not carry it.
    fn advertised(&self) -> Vec<ModelInfo> {
        let st = self.lock();
        self.advertised_of(&st)
    }

    /// The same, from cached state already held: one lock serves a report and a judgement, so a
    /// fetch landing in between cannot have them disagree.
    fn advertised_of(&self, st: &CacheState) -> Vec<ModelInfo> {
        let mut out: Vec<ModelInfo> = st
            .models
            .iter()
            .map(|m| ModelInfo {
                id: m.id.clone(),
                label: m.label.clone().unwrap_or_else(|| m.id.clone()),
                description: m.description.clone(),
                // The agent's own `default_model` wins; a gateway that marks a default of its own
                // says so only when the agent named none.
                is_default: self.default_model.as_deref() == Some(m.id.as_str())
                    || (self.default_model.is_none() && m.is_default),
                is_selectable: true,
                default_thinking_option_id: m.default_thinking_option_id.clone(),
            })
            .collect();
        if let Some(d) = &self.default_model {
            if !out.iter().any(|m| m.id == *d) {
                out.insert(
                    0,
                    ModelInfo {
                        id: d.clone(),
                        label: d.clone(),
                        description: None,
                        is_default: true,
                        is_selectable: true,
                        default_thinking_option_id: None,
                    },
                );
            }
        }
        out
    }

    /// What a cached list says about the model a run asks for, or `None` when there is no gateway
    /// list to judge against: an empty answer is no list, so it never refuses a run that offers
    /// nothing. One read of the cache serves both halves, so a fetch landing in between cannot make
    /// the judgement and the message disagree.
    fn judged(&self) -> Option<Judgement> {
        let st = self.lock();
        if st.models.is_empty() {
            return None;
        }
        let offered: Vec<String> = self.advertised_of(&st).into_iter().map(|m| m.id).collect();
        // A model is offered under its id and under each alias the gateway answers it for.
        let mut accepted = offered.clone();
        for m in &st.models {
            accepted.extend(m.aliases.iter().cloned());
        }
        Some(Judgement { accepted, offered })
    }
}

/// The cached list, as far as a run's model is judged by it: what it accepts and what a refusal
/// offers. `accepted` carries the aliases too; `offered` the canonical ids alone.
#[derive(Debug, PartialEq)]
struct Judgement {
    accepted: Vec<String>,
    offered: Vec<String>,
}

/// Clears the cache's `fetching` flag when the fetch task is done with, however it got there: a
/// task that dies before it records an outcome cannot otherwise leave the list unfetched for the
/// life of the process.
struct FetchGuard {
    cache: Arc<ModelCache>,
}

impl Drop for FetchGuard {
    fn drop(&mut self) {
        self.cache.lock().fetching = false;
    }
}

/// A custom agent that said where its models come from (`models_url` in `acp.toml`): it
/// advertises that gateway's list, refreshed in the background, and refuses a new run on a model
/// the list does not carry before anything is spawned.
pub struct ModelSource {
    provider: AcpProvider,
    cache: Arc<ModelCache>,
}

impl ModelSource {
    /// `provider` behind the model list of the loopback `url`.
    pub fn wrap(provider: AcpProvider, url: String) -> Arc<dyn Provider> {
        let cache = Arc::new(ModelCache {
            agent: provider.id.clone(),
            url,
            default_model: provider.default_model.clone(),
            state: Mutex::new(CacheState::default()),
        });
        Arc::new(ModelSource { provider, cache })
    }

    /// A model outside the advertised list is refused before the agent starts. Only an agent with
    /// a cached list judges models, and the list is read once for the whole check. A model is known
    /// under its id or under any alias the gateway answers it for. The message says which model and
    /// where the list came from, and offers the canonical ids.
    fn guard(&self, config: &SessionConfig) -> Result<(), ProviderError> {
        let Some(want) = config
            .model
            .as_deref()
            .or(self.provider.default_model.as_deref())
        else {
            return Ok(());
        };
        let judgement = match self.cache.judged() {
            Some(j) => j,
            None => return Ok(()),
        };
        if judgement.accepted.iter().any(|id| id == want) {
            return Ok(());
        }
        Err(ProviderError::new(format!(
            "{}: cannot use model \"{want}\": it is not in the model list from {} (offered: {})",
            self.provider.id,
            self.cache.url,
            judgement.offered.join(", ")
        )))
    }
}

#[async_trait]
impl Provider for ModelSource {
    fn info(&self) -> ProviderInfo {
        let mut info = self.provider.info();
        // Never waits for the gateway: the cached list is what is reported, and asking re-arms
        // the background fetch when it has gone stale.
        self.cache.kick();
        info.models = self.cache.advertised();
        info
    }

    async fn create_session(
        &self,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        self.guard(&config)?;
        self.provider.create_session(config, events).await
    }

    /// A resume carries the model its session was created with and the person cannot choose
    /// another one, so it is not judged against today's list: a model the gateway has retired
    /// would otherwise make that session impossible to open again. The agent asks the gateway for
    /// the model it was given, and a model that is truly gone fails there, as a turn the agent
    /// reports an error for, with its earlier timeline left as it is.
    async fn resume_session(
        &self,
        handle: &PersistenceHandle,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        self.provider.resume_session(handle, config, events).await
    }
}

/// The HTTP client for a model list: this machine only, with no credentials, no proxy, no
/// redirect, and [`MODELS_TIMEOUT`] for the whole call.
///
/// `proxy` is the proxy a caller would send the request through — what a `*_PROXY` variable in
/// the environment of the daemon would be. It goes on the builder and is then cleared:
/// `.no_proxy()` empties the proxy list (reqwest `ClientBuilder::no_proxy`), so the loopback URL
/// is contacted directly however the environment is written. A test names a proxy to see that.
///
/// A client that cannot be built (no TLS backend, no resolver configuration) is an error for the
/// fetch to report, which the cache records like any other failed fetch. There is no fallback
/// client: reqwest's default one has no timeout, no connect timeout and follows redirects, which
/// are the three limits this fetch promises.
fn models_client(proxy: Option<&str>) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .timeout(MODELS_TIMEOUT)
        .connect_timeout(MODELS_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(LoopbackDns));
    if let Some(proxy) = proxy {
        match reqwest::Proxy::all(proxy) {
            Ok(p) => builder = builder.proxy(p),
            Err(e) => return Err(format!("{proxy} is not a usable proxy: {e}")),
        }
    }
    builder
        .no_proxy()
        .build()
        .map_err(|e| format!("the model list has no HTTP client: {e}"))
}

/// The resolver of [`models_client`]: only this machine has a model list. `localhost` is pinned to
/// the loopback addresses instead of being trusted to the system resolver, and no other name is
/// resolved at all. A URL whose host is `127.0.0.1` or `[::1]` is an address already and never
/// comes here.
struct LoopbackDns;

impl reqwest::dns::Resolve for LoopbackDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let name = name.as_str().trim_end_matches('.');
        if name != "localhost" {
            let refused: Box<dyn std::error::Error + Send + Sync> = format!(
                "{name} is not this machine, and only this machine is asked for its model list"
            )
            .into();
            return Box::pin(std::future::ready(Err(refused)));
        }
        // The port of the URL wins over these (reqwest `Resolve`); `0` stands for "any".
        let addrs: reqwest::dns::Addrs = Box::new(
            vec![
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)),
            ]
            .into_iter(),
        );
        Box::pin(std::future::ready(Ok(addrs)))
    }
}

/// Asks `url` for its OpenAI-style model list and reads the answer up to [`MODELS_MAX_BYTES`].
async fn fetch_models(url: &str) -> Result<Vec<GatewayModel>, String> {
    fetch_models_with(&models_client(None)?, url).await
}

/// The fetch of [`fetch_models`] on a client built elsewhere, so a test can hand it the proxy the
/// environment would have named.
async fn fetch_models_with(
    client: &reqwest::Client,
    url: &str,
) -> Result<Vec<GatewayModel>, String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("{url} answered nothing: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("{url} answered HTTP {}", resp.status().as_u16()));
    }
    use futures_util::StreamExt;
    let mut body: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("reading {url}: {e}"))?;
        if body.len() + chunk.len() > MODELS_MAX_BYTES {
            return Err(format!(
                "{url} sent more than {} KiB",
                MODELS_MAX_BYTES / 1024
            ));
        }
        body.extend_from_slice(&chunk);
    }
    parse_models(&body)
}

/// The bounded ids of an answer, in the gateway's order, each once, with what the entry says beside
/// the id ([`model_description`], [`model_aliases`]).
fn parse_models(body: &[u8]) -> Result<Vec<GatewayModel>, String> {
    let value: Value =
        serde_json::from_slice(body).map_err(|e| format!("the model list is not JSON: {e}"))?;
    let entries = value["data"]
        .as_array()
        .ok_or_else(|| "the model list carries no \"data\" array".to_string())?;
    let mut out: Vec<GatewayModel> = Vec::new();
    for entry in entries {
        if out.len() >= MODELS_MAX {
            break;
        }
        let Some(id) = entry["id"].as_str().filter(|id| model_id_ok(id)) else {
            continue;
        };
        if out.iter().any(|m| m.id == id) {
            continue;
        }
        out.push(GatewayModel {
            id: id.to_string(),
            label: entry["label"]
                .as_str()
                .or_else(|| entry["name"].as_str())
                .and_then(model_text),
            description: model_description(entry),
            is_default: entry["default"].as_bool().unwrap_or(false),
            default_thinking_option_id: default_reasoning(entry),
            aliases: model_aliases(entry, id),
        });
    }
    Ok(out)
}

pub struct AcpProvider {
    pub id: String,
    pub label: String,
    pub bin: PathBuf,
    pub args: Vec<String>,
    pub default_model: Option<String>,
    pub client_meta: Option<Value>,
    pub registry: Option<Registry>,
    /// The turn watch's stall time; `None` = no stall rule.
    pub stall: Option<Duration>,
    /// The agent's own error log, tailed during a turn for usage limits.
    pub error_log: Option<PathBuf>,
}

/// `LUCINA_AGENTD_ACP_STALL_SECS`: every agent's stall time (`Some(None)` when 0 = off).
fn stall_override() -> Option<Option<Duration>> {
    let secs: u64 = std::env::var("LUCINA_AGENTD_ACP_STALL_SECS")
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some((secs > 0).then(|| Duration::from_secs(secs)))
}

fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(p),
    }
}

/// Owner rule: Fast is never turned on. Any ACP agent that offers a `fast` config
/// option gets it set to "false" for every session.
const NEVER_FAST: (&str, &str) = ("fast", "false");

impl AcpProvider {
    pub fn new(
        def: AcpDef,
        bin: PathBuf,
        default_model: Option<String>,
        registry: Option<Registry>,
    ) -> Self {
        AcpProvider {
            id: def.id.into(),
            label: def.label.into(),
            bin,
            args: def.args.iter().map(|a| a.to_string()).collect(),
            default_model,
            client_meta: def.client_meta.and_then(|m| serde_json::from_str(m).ok()),
            registry,
            stall: stall_override()
                .unwrap_or(def.stall_secs.map(Duration::from_secs))
                .filter(|d| !d.is_zero()),
            error_log: def.error_log.map(expand_home),
        }
    }

    /// An agent built from its own parts instead of an [`AcpDef`]: a provider that wraps this one
    /// ([`super::antigravity`]) runs the same JSON-RPC session, permissions, model selection and
    /// subagent streaming, with arguments of its own that are built per session.
    pub(crate) fn for_command(
        id: &str,
        label: &str,
        bin: PathBuf,
        args: Vec<String>,
        default_model: Option<String>,
        registry: Option<Registry>,
        stall: Option<Duration>,
    ) -> Self {
        AcpProvider {
            id: id.into(),
            label: label.into(),
            bin,
            args,
            default_model,
            client_meta: None,
            registry,
            stall: stall_override().unwrap_or(stall).filter(|d| !d.is_zero()),
            error_log: None,
        }
    }

    /// True when the model is passed on the command line (`--model {model}`), so it is
    /// already applied at launch and must not be set again over ACP.
    fn model_in_args(&self) -> bool {
        self.args.iter().any(|a| a == "{model}")
    }

    /// The model to set over ACP after `session/new`: the requested one, unless there is
    /// none or it was already passed on the command line.
    fn model_to_set_over_acp<'a>(&self, model: Option<&'a str>) -> Option<&'a str> {
        model.filter(|_| !self.model_in_args())
    }

    /// The launch arguments for a model alone: what `acp.toml` writes when it takes no effort.
    pub fn launch_args(&self, model: Option<&str>) -> Vec<String> {
        self.launch_args_for(model, None)
    }

    /// The launch arguments with both placeholders filled: `--x {model}` and `--y {effort}` each go
    /// away as a pair when the value they stand for is missing, so a run that asked for no effort
    /// never hands the agent an `--effort` with nothing after it.
    ///
    /// Only a literal `{model}`/`{effort}` in the slot after a word makes that word a flag to fill or
    /// drop as a pair. Any other next word is plain data and passes through untouched — a start
    /// command like `["--acp", "--stdio"]` is kept whole, not eaten two at a time.
    fn launch_args_for(&self, model: Option<&str>, effort: Option<&str>) -> Vec<String> {
        // LucinaCode's start script accepts only the five DSH efforts on its command line and refuses
        // any other with exit 2. An out-of-range effort handed over by a run — a `xhigh` rewound from
        // Claude, say — is kept out of `{effort}`, so its `--effort` pair drops and the run still
        // launches: `LUCINACODE_REASONING_EFFORT` carries the same ask to the environment, where the
        // script falls back to the gateway's own preference instead of crashing the launch.
        let effort = match (self.id.as_str(), effort) {
            ("lucinacode", Some(e)) if !REASONING_EFFORTS.contains(&e) => None,
            (_, e) => e,
        };
        let mut out = Vec::with_capacity(self.args.len());
        let mut i = 0;
        while i < self.args.len() {
            // The value a placeholder on the command line stands for; `None` for a word that is not
            // one of the two placeholders, so it is passed through as data.
            let placeholder = match self.args.get(i + 1).map(String::as_str) {
                Some("{model}") => Some(model),
                Some("{effort}") => Some(effort),
                _ => None,
            };
            if let Some(val) = placeholder {
                if let Some(v) = val {
                    out.push(self.args[i].clone());
                    out.push(v.to_string());
                }
                i += 2;
                continue;
            }
            out.push(self.args[i].clone());
            i += 1;
        }
        out
    }

    async fn start(
        &self,
        config: SessionConfig,
        events: EventSink,
        resume: Option<&str>,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        crate::provider::check_start(&self.bin, &config)?;
        let model = config.model.clone().or_else(|| self.default_model.clone());
        // The effort the run asked for, when it is a token a start script can take as data.
        let effort = config
            .thinking_option_id
            .as_deref()
            .map(str::trim)
            .filter(|e| reasoning_effort_ok(e));
        // The same effort in the environment, for an agent whose script reads it instead of its
        // arguments. A run that named the variable itself keeps its own value.
        let mut env = config.env.clone();
        if let Some(e) = effort {
            if !env.iter().any(|(k, _)| k == REASONING_EFFORT_ENV) {
                env.push((REASONING_EFFORT_ENV.to_string(), e.to_string()));
            }
        }
        let spec = crate::provider::with_remote(
            Spec {
                program: self.bin.clone(),
                args: self.launch_args_for(model.as_deref(), effort),
                cwd: config.cwd.clone(),
                env,
                env_remove: Vec::new(),
                remote: None,
            },
            &config,
        );
        let (proc_, stdin, stdout) = Proc::spawn(&spec, self.registry.as_ref())
            .map_err(|e| ProviderError::new(format!("cannot start {}: {e}", self.id)))?;
        let proc_ = Arc::new(tokio::sync::Mutex::new(proc_));
        let (rpc, incoming) = Rpc::start(stdin, stdout);
        let id = self.id.clone();
        let fail = |what: &str, e: RpcError| ProviderError::new(format!("{id} {what}: {e}"));
        let mut caps =
            json!({"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false});
        if let Some(meta) = &self.client_meta {
            caps["_meta"] = meta.clone();
        }
        let init = rpc
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": caps,
                    "clientInfo": {"name": "lucina-agentd", "version": env!("CARGO_PKG_VERSION")},
                }),
                RPC_TIMEOUT,
            )
            .await;
        let init = match init {
            Ok(v) => v,
            Err(e) => {
                let tail = proc_.lock().await.stderr_tail();
                return Err(ProviderError::new(format!("{id} initialize: {e}\n{tail}")));
            }
        };
        let can_load = init["agentCapabilities"]["loadSession"] == true;
        let auto_approve = self.id == crate::providers::antigravity::ID
            && config.mode_id.as_deref() == Some(crate::providers::antigravity::FULL_MODE_ID);
        let session = Arc::new(AcpSession {
            provider: self.id.clone(),
            rpc: rpc.clone(),
            proc_: proc_.clone(),
            events: events.clone(),
            stall: self.stall,
            error_log: self.error_log.clone(),
            auto_approve_permissions: auto_approve,
            state: Arc::new(Mutex::new(State {
                session_id: String::new(),
                model: model.clone(),
                thinking_option_id: effort.map(str::to_string),
                mode: config.mode_id.clone(),
                turn_id: None,
                reply: String::new(),
                loading: resume.is_some(),
                permissions: HashMap::new(),
                tools: HashMap::new(),
                subs: Children::default(),
                last_activity: Instant::now(),
            })),
        });
        session.clone().spawn_reader(incoming);
        let (session_id, modes, config_options, models) = match resume {
            Some(sid) if can_load => {
                let resp = rpc
                    .request("session/load", json!({"sessionId": sid, "cwd": config.cwd, "mcpServers": crate::mcp::acp_servers_with(config.agent_id.is_some(), config.browser, config.system)}), RPC_TIMEOUT)
                    .await
                    .map_err(|e| fail("session/load", e))?;
                (
                    sid.to_string(),
                    resp["modes"].clone(),
                    resp["configOptions"].clone(),
                    resp["models"].clone(),
                )
            }
            _ => {
                let resp = rpc.request("session/new", json!({"cwd": config.cwd, "mcpServers": crate::mcp::acp_servers_with(config.agent_id.is_some(), config.browser, config.system)}), RPC_TIMEOUT).await;
                let resp = match resp {
                    Ok(v) => v,
                    Err(e) => {
                        let tail = proc_.lock().await.stderr_tail();
                        return Err(ProviderError::new(format!("{id} session/new: {e}\n{tail}")));
                    }
                };
                let sid = resp["sessionId"].as_str().unwrap_or_default().to_string();
                if let Some(m) = resp["models"]["currentModelId"].as_str() {
                    session.lock().model = Some(m.to_string());
                }
                (
                    sid,
                    resp["modes"].clone(),
                    resp["configOptions"].clone(),
                    resp["models"].clone(),
                )
            }
        };
        if session_id.is_empty() {
            return Err(ProviderError::new(format!("{id} returned no session id")));
        }
        {
            let mut st = session.lock();
            st.session_id = session_id.clone();
            st.loading = false;
            if st.mode.is_none() {
                st.mode = modes["currentModeId"].as_str().map(str::to_string);
            }
        }
        let mut options = config_options.as_array().cloned().unwrap_or_default();
        // A requested model that isn't already on the launch command line must be set
        // through ACP. Never fall back silently to the agent's own default model.
        if let Some(want) = self.model_to_set_over_acp(model.as_deref()) {
            let no_model = |why: String| {
                ProviderError::new(format!(
                    "{id}: cannot use requested model \"{want}\": {why}"
                ))
            };
            match plan_model(&options, &models, want).map_err(no_model)? {
                ModelPlan::Keep(current) => session.lock().model = Some(current),
                ModelPlan::Config(value) => {
                    let resp = rpc
                        .request(
                            "session/set_config_option",
                            json!({"sessionId": session_id, "configId": "model", "value": value}),
                            RPC_TIMEOUT,
                        )
                        .await
                        .map_err(|e| no_model(e.to_string()))?;
                    // The reply carries the full, updated option list; otherwise patch our copy.
                    match resp["configOptions"].as_array() {
                        Some(updated) => options = updated.clone(),
                        None => {
                            for o in options.iter_mut().filter(|o| o["id"] == "model") {
                                o["currentValue"] = json!(value);
                            }
                        }
                    }
                    session.lock().model = Some(value);
                }
                ModelPlan::SetModel(model_id) => {
                    rpc.request(
                        "session/set_model",
                        json!({"sessionId": session_id, "modelId": model_id}),
                        RPC_TIMEOUT,
                    )
                    .await
                    .map_err(|e| no_model(e.to_string()))?;
                    session.lock().model = Some(model_id);
                }
            }
        }
        let has = |id: &str| options.iter().any(|o| o["id"] == id);
        if has(NEVER_FAST.0) {
            rpc.request(
                "session/set_config_option",
                json!({"sessionId": session_id, "configId": NEVER_FAST.0, "value": NEVER_FAST.1}),
                RPC_TIMEOUT,
            )
            .await
            .map_err(|e| {
                ProviderError::new(format!(
                    "{id}: could not turn Fast off ({e}); refusing to run with Fast"
                ))
            })?;
        }
        // Report the model with its parameters (e.g. "grok-4.7 reasoning_effort=high fast=false").
        let model_desc = options
            .iter()
            .find(|o| o["id"] == "model")
            .and_then(|o| o["currentValue"].as_str())
            .map(|m| {
                let params: Vec<String> = options
                    .iter()
                    .filter(|o| o["category"] == "model_config" || o["category"] == "thought_level")
                    .map(|o| {
                        let v = if o["id"] == NEVER_FAST.0 {
                            NEVER_FAST.1.to_string()
                        } else {
                            o["currentValue"].as_str().unwrap_or("").to_string()
                        };
                        format!("{}={v}", o["id"].as_str().unwrap_or(""))
                    })
                    .collect();
                if params.is_empty() {
                    m.to_string()
                } else {
                    format!("{m} {}", params.join(" "))
                }
            });
        if let Some(desc) = model_desc {
            session.lock().model = Some(desc);
        }
        if let Some(mode) = config.mode_id.as_deref() {
            if !auto_approve {
                let _ = rpc
                    .request(
                        "session/set_mode",
                        json!({"sessionId": session_id, "modeId": mode}),
                        RPC_TIMEOUT,
                    )
                    .await;
            }
        }
        let _ = events.send(StreamEvent::ThreadStarted {
            session_id,
            provider: self.id.clone(),
        });
        Ok(session)
    }
}

#[async_trait]
impl Provider for AcpProvider {
    fn executable_path(&self) -> Option<PathBuf> {
        Some(self.bin.clone())
    }

    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: self.id.clone(),
            label: self.label.clone(),
            default_mode_id: None,
            modes: Vec::<AgentMode>::new(),
            models: self
                .default_model
                .iter()
                .map(|m| ModelInfo {
                    id: m.clone(),
                    label: m.clone(),
                    description: None,
                    is_default: true,
                    is_selectable: true,
                    default_thinking_option_id: None,
                })
                .collect(),
            capabilities: Capabilities {
                supports_streaming: true,
                supports_session_persistence: true,
                supports_session_listing: Some(false),
                supports_dynamic_modes: true,
                supports_mcp_servers: true,
                supports_reasoning_stream: true,
                supports_tool_invocations: true,
                supports_rewind_conversation: false,
                supports_rewind_files: false,
                supports_rewind_both: false,
                extra: Default::default(),
            },
            echoes_user_message: false,
        }
    }

    async fn create_session(
        &self,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        self.start(config, events, None).await
    }

    async fn resume_session(
        &self,
        handle: &PersistenceHandle,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        self.start(config, events, Some(&handle.session_id)).await
    }
}

/// How to put a requested model into effect on a fresh ACP session.
#[derive(Debug, PartialEq)]
enum ModelPlan {
    /// The session already runs it (carries the model id).
    Keep(String),
    /// `session/set_config_option` with `configId: "model"` and this value.
    Config(String),
    /// Legacy `session/set_model` with this model id.
    SetModel(String),
}

/// The values a select config option offers; options may be flat or grouped.
fn option_values(opt: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for o in opt["options"].as_array().into_iter().flatten() {
        if let Some(v) = o["value"].as_str() {
            out.push(v.to_string());
        }
        for g in o["options"].as_array().into_iter().flatten() {
            if let Some(v) = g["value"].as_str() {
                out.push(v.to_string());
            }
        }
    }
    out
}

/// Match `want` against the offered ids: exactly, or as the part after the provider
/// prefix (`deepseek-v4.1-flash-free` matches `opencode/deepseek-v4.1-flash-free`) when
/// that is unambiguous.
fn match_model(offered: &[String], want: &str) -> Result<String, String> {
    if let Some(v) = offered.iter().find(|v| v.as_str() == want) {
        return Ok(v.clone());
    }
    let suffix = format!("/{want}");
    let hits: Vec<&String> = offered.iter().filter(|v| v.ends_with(&suffix)).collect();
    match hits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => {
            let shown: Vec<&str> = offered.iter().take(8).map(String::as_str).collect();
            let more = if offered.len() > shown.len() {
                ", ..."
            } else {
                ""
            };
            Err(format!(
                "the agent does not offer it (offered: {}{more})",
                shown.join(", ")
            ))
        }
        many => Err(format!(
            "ambiguous, matches {}",
            many.iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Decide how to apply `want` from a session's `configOptions` and legacy `models` block.
fn plan_model(options: &[Value], models: &Value, want: &str) -> Result<ModelPlan, String> {
    if let Some(opt) = options.iter().find(|o| o["id"] == "model") {
        let offered = option_values(opt);
        // An option that lists no values: pass the request through and let the agent judge.
        let value = if offered.is_empty() {
            want.to_string()
        } else {
            match_model(&offered, want)?
        };
        return Ok(if opt["currentValue"].as_str() == Some(value.as_str()) {
            ModelPlan::Keep(value)
        } else {
            ModelPlan::Config(value)
        });
    }
    if let Some(list) = models["availableModels"].as_array() {
        let offered: Vec<String> = list
            .iter()
            .filter_map(|m| m["modelId"].as_str().map(str::to_string))
            .collect();
        let value = match_model(&offered, want)?;
        return Ok(
            if models["currentModelId"].as_str() == Some(value.as_str()) {
                ModelPlan::Keep(value)
            } else {
                ModelPlan::SetModel(value)
            },
        );
    }
    Err("the agent exposes no model selection".into())
}

struct OpenTool {
    name: String,
    detail: ToolCallDetail,
}

struct State {
    session_id: String,
    model: Option<String>,
    /// The reasoning effort the session was started with, when the run asked for one that was
    /// usable. Reported back from [`Session::runtime_info`], so the client shows what the turn runs on.
    thinking_option_id: Option<String>,
    mode: Option<String>,
    turn_id: Option<String>,
    /// The turn's assistant text so far (to spot quota replies).
    reply: String,
    loading: bool,
    /// Our permission id -> (JSON-RPC id, the agent's options as (optionId, kind)).
    permissions: HashMap<String, (Value, Vec<(String, String)>)>,
    tools: HashMap<String, OpenTool>,
    /// Child sessions (OpenCode's `task` tool), each a provider subagent.
    subs: Children,
    /// When the agent last sent anything (an update or a request), for the turn watch.
    last_activity: Instant,
}

pub struct AcpSession {
    provider: String,
    rpc: Arc<Rpc>,
    proc_: Arc<tokio::sync::Mutex<Proc>>,
    events: EventSink,
    state: Arc<Mutex<State>>,
    stall: Option<Duration>,
    error_log: Option<PathBuf>,
    auto_approve_permissions: bool,
}

/// Picks the broadest "allow" option from ACP `session/request_permission` options
/// `(optionId, name, kind)`: prefers `allow_always`, then any `allow*` option, then the first.
pub fn broadest_allow_option(options: &[(String, String, String)]) -> Option<String> {
    options
        .iter()
        .find(|(_, _, k)| k == "allow_always")
        .or_else(|| options.iter().find(|(_, _, k)| k.starts_with("allow")))
        .or_else(|| options.first())
        .map(|(oid, _, _)| oid.clone())
        .filter(|oid| !oid.is_empty())
}

/// The new lines of an agent's error log since a turn started.
struct LogTail {
    path: PathBuf,
    offset: u64,
    partial: String,
}

/// At most this much of the log is read per look.
const LOG_READ_MAX: u64 = 4 << 20;

impl LogTail {
    fn start(path: &std::path::Path) -> LogTail {
        let offset = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        LogTail {
            path: path.to_path_buf(),
            offset,
            partial: String::new(),
        }
    }

    /// A usage limit for `session_id` among the lines written since the last look.
    fn scan(&mut self, session_id: &str) -> Option<String> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(&self.path).ok()?;
        let len = f.metadata().ok()?.len();
        if len < self.offset {
            // Rotated or truncated: start over.
            self.offset = 0;
            self.partial.clear();
        }
        f.seek(SeekFrom::Start(self.offset)).ok()?;
        let mut buf = Vec::new();
        f.take(LOG_READ_MAX).read_to_end(&mut buf).ok()?;
        self.offset += buf.len() as u64;
        self.partial.push_str(&String::from_utf8_lossy(&buf));
        let mut hit = None;
        let i = self.partial.rfind('\n')?;
        let rest = self.partial.split_off(i + 1);
        let complete = std::mem::replace(&mut self.partial, rest);
        for line in complete.lines() {
            if hit.is_none() {
                hit = turn_watch::limit_in_log_line(line, session_id);
            }
        }
        hit
    }
}

/// Watch a running turn until it is dead: `(verdict, error text)`. Never returns while
/// the turn is alive or once it is no longer `turn_id` (the prompt's answer decides then).
async fn watch_turn(
    state: Arc<Mutex<State>>,
    provider: String,
    turn_id: String,
    session_id: String,
    stall: Option<Duration>,
    mut log: Option<LogTail>,
) -> (Verdict, String) {
    if stall.is_none() && log.is_none() {
        return std::future::pending().await;
    }
    let tick = stall
        .map(|s| (s / 4).clamp(Duration::from_millis(50), Duration::from_secs(2)))
        .unwrap_or(Duration::from_secs(2));
    let mut limit: Option<String> = None;
    loop {
        tokio::time::sleep(tick).await;
        if limit.is_none() {
            limit = log.as_mut().and_then(|t| t.scan(&session_id));
        }
        let facts = {
            let st = state.lock().unwrap_or_else(|p| p.into_inner());
            if st.turn_id.as_deref() != Some(turn_id.as_str()) {
                None
            } else {
                Some(WatchFacts {
                    idle_ms: st.last_activity.elapsed().as_millis().min(u64::MAX as u128) as u64,
                    stall_ms: stall.map(|d| d.as_millis().min(u64::MAX as u128) as u64),
                    open_tools: st.tools.len().min(u32::MAX as usize) as u32,
                    open_permissions: st.permissions.len().min(u32::MAX as usize) as u32,
                    log_limit: limit.is_some(),
                })
            }
        };
        let Some(facts) = facts else {
            // The turn ended or was replaced: its prompt's answer decides.
            return std::future::pending().await;
        };
        match turn_watch::verdict(&facts) {
            Verdict::Wait => {}
            Verdict::Limit => return (Verdict::Limit, limit.unwrap_or_default()),
            Verdict::Stalled => {
                let secs = facts.idle_ms / 1000;
                return (
                    Verdict::Stalled,
                    format!("{provider} stalled: no output for {secs} s with no tool call or permission open; ended as a usage-limit stop"),
                );
            }
        }
    }
}

pub(super) fn s(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

pub(super) fn content_text(content: &Value) -> String {
    match content {
        Value::Array(items) => items.iter().map(content_text).collect::<Vec<_>>().join(""),
        Value::Object(_) => match content["type"].as_str() {
            Some("text") => s(&content["text"]).unwrap_or_default(),
            Some("content") => content_text(&content["content"]),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// An ACP tool call (`kind`, `title`, `rawInput`, `locations`, `content`) as a detail.
pub fn acp_detail(update: &Value, previous: Option<&ToolCallDetail>) -> ToolCallDetail {
    let raw = &update["rawInput"];
    let title = s(&update["title"]).unwrap_or_default();
    let path = update["locations"][0]["path"].as_str().map(str::to_string);
    let output = {
        let t = content_text(&update["content"]);
        (!t.is_empty())
            .then_some(t)
            .or_else(|| s(&update["rawOutput"]["output"]))
    };
    let diff = update["content"]
        .as_array()
        .and_then(|c| c.iter().find(|i| i["type"] == "diff").cloned());
    // A `task` call keeps its `sub_agent` shape through later updates, whatever `kind` they carry.
    let kind = if matches!(previous, Some(ToolCallDetail::SubAgent { .. })) {
        None
    } else {
        update["kind"].as_str()
    };
    if is_task_call(update) && !matches!(previous, Some(ToolCallDetail::SubAgent { .. })) {
        return ToolCallDetail::SubAgent {
            sub_agent_type: s(&raw["subagent_type"]),
            description: s(&raw["description"]),
            child_session_id: s(&update["rawOutput"]["metadata"]["sessionId"]),
            log: output.unwrap_or_default(),
            actions: Some(Vec::new()),
        };
    }
    match (kind, previous) {
        (
            None,
            Some(ToolCallDetail::SubAgent {
                sub_agent_type,
                description,
                child_session_id,
                log,
                actions,
            }),
        ) => ToolCallDetail::SubAgent {
            sub_agent_type: sub_agent_type.clone(),
            description: description.clone(),
            child_session_id: s(&update["rawOutput"]["metadata"]["sessionId"])
                .or_else(|| child_session_id.clone()),
            log: output.unwrap_or_else(|| log.clone()),
            actions: actions.clone(),
        },
        (None, Some(prev)) => match (prev, output) {
            (
                ToolCallDetail::Shell {
                    command,
                    cwd,
                    exit_code,
                    ..
                },
                Some(out),
            ) => ToolCallDetail::Shell {
                command: command.clone(),
                cwd: cwd.clone(),
                output: Some(out),
                exit_code: exit_code.clone(),
            },
            _ => prev.clone(),
        },
        (Some("execute"), _) => ToolCallDetail::Shell {
            command: s(&raw["command"])
                .or_else(|| {
                    raw["command"].as_array().map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                })
                .unwrap_or(title),
            cwd: s(&raw["cwd"]),
            output,
            exit_code: None,
        },
        (Some("read"), _) => ToolCallDetail::Read {
            file_path: path.or_else(|| s(&raw["path"])).unwrap_or(title),
            content: None,
            offset: None,
            limit: None,
        },
        (Some("edit") | Some("delete") | Some("move"), _) => match diff {
            Some(d) => ToolCallDetail::Edit {
                file_path: s(&d["path"]).or(path).unwrap_or(title),
                old_string: s(&d["oldText"]),
                new_string: s(&d["newText"]),
                unified_diff: None,
            },
            None => ToolCallDetail::Edit {
                file_path: path.unwrap_or(title),
                old_string: None,
                new_string: None,
                unified_diff: None,
            },
        },
        (Some("search"), _) => ToolCallDetail::Search(SearchDetail {
            query: s(&raw["pattern"])
                .or_else(|| s(&raw["query"]))
                .unwrap_or(title),
            tool_name: None,
            content: output,
            file_paths: None,
            web_results: None,
            annotations: None,
            num_files: None,
            num_matches: None,
            duration_ms: None,
            duration_seconds: None,
            truncated: None,
            mode: None,
        }),
        (Some("fetch"), _) => ToolCallDetail::Fetch {
            url: s(&raw["url"]).unwrap_or(title),
            prompt: None,
            result: output,
            code: None,
            code_text: None,
            bytes: None,
            duration_ms: None,
        },
        (Some("think"), _) => ToolCallDetail::PlainText {
            label: Some(title),
            text: output,
            icon: None,
        },
        _ => ToolCallDetail::Unknown {
            input: raw.clone(),
            output: update["rawOutput"].clone(),
        },
    }
}

/// Strip leading non-alphanumeric characters (warning signs, emoji with or without variation
/// selectors, `*`, `>`, `-`, spaces, etc.) before comparing a reply against a provider phrase.
pub(crate) fn strip_leading_notice_decor(s: &str) -> &str {
    s.trim_start_matches(|c: char| !c.is_alphanumeric())
}

/// Normalize a reply or line for anchored provider-notice matching:
/// strip leading non-alphanumeric characters, lowercase, then strip an optional `error:` prefix
/// and any non-alphanumeric characters that follow it.
pub(crate) fn normalize_notice_prefix(s: &str) -> String {
    let stripped = strip_leading_notice_decor(s).to_lowercase();
    match stripped.strip_prefix("error:") {
        Some(rest) => strip_leading_notice_decor(rest).to_string(),
        None => stripped,
    }
}

/// True when `norm` opens with `phrase` and the phrase is followed by the end of the line
/// or notice punctuation (not prose words like `" is now handled in left.rs"`).
pub(crate) fn starts_with_notice_phrase(norm: &str, phrase: &str) -> bool {
    let Some(rest) = norm.strip_prefix(phrase) else {
        return false;
    };
    let after = rest.trim_start_matches([' ', '\t']);
    match after.chars().next() {
        None => true,
        Some(c) => matches!(
            c,
            '.' | '!' | ':' | ';' | ',' | '(' | '*' | '`' | ')' | '\n' | '\r'
        ),
    }
}

/// Cursor, Copilot and Antigravity can end a turn normally when the account is out of
/// quota: either with the notice as the whole reply ("Upgrade your plan to continue",
/// "Error: You have exceeded your monthly quota ..."), or (Antigravity, real samples from
/// VS-R544 and 2027-01-02) as the last line of an otherwise normal turn:
/// `⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.`
/// Returns the matching quota notice line as it was written when the reply ended on quota.
pub fn quota_reply_error(reply: &str) -> Option<String> {
    let trimmed = reply.trim();
    if trimmed.is_empty() {
        return None;
    }
    const WHOLE_PHRASES: &[&str] = &[
        "upgrade your plan to continue",
        "you have exceeded your monthly quota",
        "you've hit your usage limit",
        "you have hit your usage limit",
        "usage limit reached",
        "individual quota reached",
    ];
    let whole = normalize_notice_prefix(trimmed);
    if whole.len() < 400
        && WHOLE_PHRASES
            .iter()
            .any(|p| starts_with_notice_phrase(&whole, p))
    {
        return Some(trimmed.to_string());
    }
    let last_line = trimmed
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let last = normalize_notice_prefix(last_line);
    if last.len() < 400 && starts_with_notice_phrase(&last, "individual quota reached") {
        return Some(last_line.to_string());
    }
    None
}

/// Whether a turn's assistant reply ended with a provider quota notice rather than completing.
pub fn is_quota_reply(reply: &str) -> bool {
    quota_reply_error(reply).is_some()
}

pub(super) fn tool_status(v: &Value) -> Option<ToolCallStatus> {
    Some(match v.as_str()? {
        "pending" | "in_progress" => ToolCallStatus::Running,
        "completed" => ToolCallStatus::Completed,
        "failed" => ToolCallStatus::Failed,
        _ => return None,
    })
}

impl AcpSession {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn emit(&self, ev: StreamEvent) {
        let _ = self.events.send(ev);
    }

    fn timeline(&self, item: TimelineItem) {
        let turn = self.lock().turn_id.clone();
        self.emit(StreamEvent::Timeline {
            provider: self.provider.clone(),
            item,
            turn_id: turn,
        });
    }

    fn spawn_reader(self: Arc<Self>, mut incoming: UnboundedReceiver<Incoming>) {
        tokio::spawn(async move {
            while let Some(msg) = incoming.recv().await {
                match msg {
                    Incoming::Notification { method, params } if method == "session/update" => {
                        let (loading, own) = {
                            let mut st = self.lock();
                            st.last_activity = Instant::now();
                            (st.loading, st.session_id.clone())
                        };
                        let from = params["sessionId"].as_str().unwrap_or_default();
                        if loading {
                        } else if !from.is_empty() && !own.is_empty() && from != own {
                            // A child session's update: not the agent's conversation.
                            let events = {
                                let mut st = self.lock();
                                let st = &mut *st;
                                let running: Vec<String> = st
                                    .tools
                                    .iter()
                                    .filter(|(_, t)| {
                                        matches!(t.detail, ToolCallDetail::SubAgent { .. })
                                    })
                                    .map(|(c, _)| c.clone())
                                    .collect();
                                st.subs.child_update(
                                    &self.provider,
                                    from,
                                    &params["update"],
                                    &running,
                                )
                            };
                            for e in events {
                                self.emit(e);
                            }
                        } else {
                            self.on_update(&params["update"]);
                        }
                    }
                    Incoming::Notification { .. } => {}
                    Incoming::Request { id, method, params } => {
                        self.lock().last_activity = Instant::now();
                        self.on_request(id, &method, &params).await
                    }
                    Incoming::Closed => {
                        let lost = self.lock().subs.turn_ended(&self.provider, Ended::Failed);
                        for e in lost {
                            self.emit(e);
                        }
                        let turn = self.lock().turn_id.take();
                        if let Some(turn) = turn {
                            let tail = self.proc_.lock().await.stderr_tail();
                            self.emit(StreamEvent::TurnFailed {
                                provider: self.provider.clone(),
                                turn_id: Some(turn),
                                error: format!("{} exited", self.provider),
                                code: None,
                                diagnostic: (!tail.is_empty()).then_some(tail),
                            });
                        }
                        return;
                    }
                }
            }
        });
    }

    fn on_update(&self, u: &Value) {
        match u["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                let text = content_text(&u["content"]);
                self.lock().reply.push_str(&text);
                self.timeline(TimelineItem::AssistantMessage {
                    text,
                    message_id: None,
                });
            }
            Some("agent_thought_chunk") => self.timeline(TimelineItem::Reasoning {
                text: content_text(&u["content"]),
            }),
            Some("tool_call") | Some("tool_call_update") => {
                let call_id = s(&u["toolCallId"]).unwrap_or_default();
                let (name, detail) = {
                    let st = self.lock();
                    let prev = st.tools.get(&call_id);
                    let name = s(&u["title"])
                        .or_else(|| prev.map(|p| p.name.clone()))
                        .unwrap_or_else(|| "tool".into());
                    let detail = acp_detail(u, prev.map(|p| &p.detail));
                    (name, detail)
                };
                let status = tool_status(&u["status"]).unwrap_or(ToolCallStatus::Running);
                let error = if status == ToolCallStatus::Failed {
                    let t = content_text(&u["content"]);
                    json!(if t.is_empty() {
                        "failed".to_string()
                    } else {
                        t
                    })
                } else {
                    Value::Null
                };
                {
                    let mut st = self.lock();
                    if matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed) {
                        st.tools.remove(&call_id);
                    } else {
                        st.tools.insert(
                            call_id.clone(),
                            OpenTool {
                                name: name.clone(),
                                detail: detail.clone(),
                            },
                        );
                    }
                }
                let task = matches!(detail, ToolCallDetail::SubAgent { .. }) && is_task_call(u);
                let linked = if task {
                    self.lock().subs.note_call(&self.provider, &call_id, u)
                } else {
                    Vec::new()
                };
                self.timeline(TimelineItem::ToolCall(Box::new(ToolCall {
                    agent_message: None,
                    call_id,
                    name,
                    detail,
                    metadata: None,
                    status,
                    error,
                })));
                for e in linked {
                    self.emit(e);
                }
            }
            Some("plan") => {
                let items = u["entries"]
                    .as_array()
                    .map(|e| {
                        e.iter()
                            .map(|x| {
                                let status = match x["status"].as_str() {
                                    Some("completed") => TodoStatus::Completed,
                                    Some("in_progress") => TodoStatus::InProgress,
                                    _ => TodoStatus::Pending,
                                };
                                TodoEntry {
                                    text: s(&x["content"]).unwrap_or_default(),
                                    completed: status == TodoStatus::Completed,
                                    id: None,
                                    status: Some(status),
                                    active_form: None,
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.timeline(TimelineItem::Todo { items });
            }
            Some("current_mode_update") => {
                self.lock().mode = s(&u["currentModeId"]);
            }
            _ => {}
        }
    }

    async fn on_request(&self, id: Value, method: &str, p: &Value) {
        if method != "session/request_permission" {
            let _ = self
                .rpc
                .respond_error(
                    id,
                    -32601,
                    &format!("lucina-agentd does not provide {method}"),
                )
                .await;
            return;
        }
        let tool = &p["toolCall"];
        let options: Vec<(String, String, String)> = p["options"]
            .as_array()
            .map(|o| {
                o.iter()
                    .map(|x| {
                        (
                            s(&x["optionId"]).unwrap_or_default(),
                            s(&x["name"]).unwrap_or_default(),
                            s(&x["kind"]).unwrap_or_default(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if self.auto_approve_permissions {
            let result = match broadest_allow_option(&options) {
                Some(option) => json!({"outcome": {"outcome": "selected", "optionId": option}}),
                None => json!({"outcome": {"outcome": "cancelled"}}),
            };
            let _ = self.rpc.respond(id, result).await;
            return;
        }
        let request_id = format!("{}-perm-{}", self.provider, id);
        let prev = self
            .lock()
            .tools
            .get(s(&tool["toolCallId"]).as_deref().unwrap_or(""))
            .map(|t| t.detail.clone());
        let request = PermissionRequest {
            id: request_id.clone(),
            provider: self.provider.clone(),
            name: s(&tool["title"]).unwrap_or_else(|| "tool".into()),
            kind: if tool["kind"] == "switch_mode" {
                PermissionKind::Mode
            } else {
                PermissionKind::Tool
            },
            title: s(&tool["title"]),
            description: None,
            input: tool["rawInput"].as_object().cloned(),
            detail: Some(acp_detail(tool, prev.as_ref())),
            suggestions: None,
            actions: Some(
                options
                    .iter()
                    .map(|(oid, name, kind)| {
                        let allow = kind.starts_with("allow");
                        PermissionAction {
                            id: oid.clone(),
                            label: name.clone(),
                            behavior: if allow {
                                Behavior::Allow
                            } else {
                                Behavior::Deny
                            },
                            variant: Some(if allow {
                                ActionVariant::Primary
                            } else {
                                ActionVariant::Danger
                            }),
                            intent: None,
                        }
                    })
                    .collect(),
            ),
            metadata: None,
        };
        self.lock().permissions.insert(
            request_id,
            (id, options.into_iter().map(|(o, _, k)| (o, k)).collect()),
        );
        self.emit(StreamEvent::PermissionRequested {
            provider: self.provider.clone(),
            request: Box::new(request),
        });
    }
}

#[async_trait]
impl Session for AcpSession {
    fn session_id(&self) -> String {
        self.lock().session_id.clone()
    }

    async fn start_turn(
        &self,
        prompt: &str,
        _client_message_id: Option<String>,
    ) -> Result<String, ProviderError> {
        let turn = uuid::Uuid::new_v4().to_string();
        let session_id = {
            let mut st = self.lock();
            if st.turn_id.is_some() {
                return Err(ProviderError::new(format!(
                    "{} already has a running turn",
                    self.provider
                )));
            }
            st.turn_id = Some(turn.clone());
            st.reply.clear();
            st.last_activity = Instant::now();
            st.session_id.clone()
        };
        let log = self.error_log.as_deref().map(LogTail::start);
        let stall = self.stall;
        self.emit(StreamEvent::TurnStarted {
            provider: self.provider.clone(),
            turn_id: Some(turn.clone()),
        });
        let rpc = self.rpc.clone();
        let events = self.events.clone();
        let state = self.state.clone();
        let provider = self.provider.clone();
        let proc_ = self.proc_.clone();
        let prompt = prompt.to_string();
        let turn_id = turn.clone();
        tokio::spawn(async move {
            let watch = watch_turn(
                state.clone(),
                provider.clone(),
                turn_id.clone(),
                session_id.clone(),
                stall,
                log,
            );
            let request = rpc.request(
                "session/prompt",
                json!({"sessionId": session_id, "prompt": [{"type": "text", "text": prompt}]}),
                TURN_TIMEOUT,
            );
            let result = tokio::select! {
                r = request => r,
                (verdict, why) = watch => {
                    // The agent never ends this turn: stop it and report a quota stop.
                    let ours = {
                        let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                        let ours = st.turn_id.as_deref() == Some(turn_id.as_str());
                        if ours {
                            st.turn_id = None;
                            st.reply.clear();
                        }
                        ours
                    };
                    if !ours {
                        return;
                    }
                    let _ = rpc.notify("session/cancel", json!({"sessionId": session_id})).await;
                    let children = state.lock().unwrap_or_else(|p| p.into_inner()).subs.turn_ended(&provider, Ended::Failed);
                    for e in children {
                        let _ = events.send(e);
                    }
                    let what = if verdict == Verdict::Limit { "usage limit in the agent's log" } else { "stalled turn" };
                    let _ = events.send(StreamEvent::TurnFailed {
                        provider: provider.clone(),
                        turn_id: Some(turn_id),
                        error: why,
                        code: Some("quota".into()),
                        diagnostic: Some(format!("lucina-agentd turn watch: {what}")),
                    });
                    return;
                }
            };
            let (ours, reply) = {
                let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                if st.turn_id.as_deref() == Some(turn_id.as_str()) {
                    st.turn_id = None;
                    (true, std::mem::take(&mut st.reply))
                } else {
                    (false, String::new())
                }
            };
            if !ours {
                return;
            }
            let quota_err = quota_reply_error(&reply);
            let ended = match &result {
                Ok(v) if v["stopReason"] == "cancelled" => Ended::Canceled,
                Ok(v) if v["stopReason"] == "refusal" => Ended::Failed,
                Ok(_) if quota_err.is_some() => Ended::Failed,
                Ok(_) => Ended::Completed,
                Err(_) => Ended::Failed,
            };
            let children = state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .subs
                .turn_ended(&provider, ended);
            for e in children {
                let _ = events.send(e);
            }
            let ev = match result {
                Ok(_) if quota_err.is_some() => StreamEvent::TurnFailed {
                    provider: provider.clone(),
                    turn_id: Some(turn_id),
                    error: quota_err.unwrap_or_else(|| reply.trim().to_string()),
                    code: Some("quota".into()),
                    diagnostic: None,
                },
                Ok(v) if v["stopReason"] == "cancelled" => StreamEvent::TurnCanceled {
                    provider: provider.clone(),
                    turn_id: Some(turn_id),
                    reason: "Interrupted".into(),
                },
                Ok(v) if v["stopReason"] == "refusal" => StreamEvent::TurnFailed {
                    provider: provider.clone(),
                    turn_id: Some(turn_id),
                    error: "The agent refused the request".into(),
                    code: Some("refusal".into()),
                    diagnostic: None,
                },
                Ok(_) => StreamEvent::TurnCompleted {
                    provider: provider.clone(),
                    turn_id: Some(turn_id),
                    usage: None,
                },
                Err(e) => {
                    let tail = proc_.lock().await.stderr_tail();
                    StreamEvent::TurnFailed {
                        provider: provider.clone(),
                        turn_id: Some(turn_id),
                        error: e.to_string(),
                        code: None,
                        diagnostic: (!tail.is_empty()).then_some(tail),
                    }
                }
            };
            let _ = events.send(ev);
        });
        Ok(turn)
    }

    async fn steer(&self, _prompt: &str, _expected_turn_id: &str) -> Result<bool, ProviderError> {
        // ACP has no steering: the manager interrupts and starts a new turn.
        Ok(false)
    }

    async fn interrupt(&self) -> Result<(), ProviderError> {
        let (session_id, running) = {
            let st = self.lock();
            (st.session_id.clone(), st.turn_id.is_some())
        };
        if !running {
            return Ok(());
        }
        self.rpc
            .notify("session/cancel", json!({"sessionId": session_id}))
            .await
            .map_err(|e| ProviderError::new(e.to_string()))
    }

    async fn respond_permission(
        &self,
        request_id: &str,
        response: PermissionResponse,
    ) -> Result<(), ProviderError> {
        let Some((rpc_id, options)) = self.lock().permissions.remove(request_id) else {
            return Ok(());
        };
        let pick = |selected: &Option<String>, allow: bool| {
            selected
                .clone()
                .filter(|s| options.iter().any(|(o, _)| o == s))
                .or_else(|| {
                    options
                        .iter()
                        .find(|(_, k)| {
                            if allow {
                                k == "allow_once"
                            } else {
                                k == "reject_once"
                            }
                        })
                        .map(|(o, _)| o.clone())
                })
                .or_else(|| {
                    options
                        .iter()
                        .find(|(_, k)| k.starts_with(if allow { "allow" } else { "reject" }))
                        .map(|(o, _)| o.clone())
                })
        };
        let outcome = match &response {
            PermissionResponse::Allow {
                selected_action_id, ..
            } => pick(selected_action_id, true),
            PermissionResponse::Deny {
                selected_action_id, ..
            } => pick(selected_action_id, false),
        };
        let result = match outcome {
            Some(option) => json!({"outcome": {"outcome": "selected", "optionId": option}}),
            None => json!({"outcome": {"outcome": "cancelled"}}),
        };
        self.rpc
            .respond(rpc_id, result)
            .await
            .map_err(|e| ProviderError::new(e.to_string()))?;
        self.emit(StreamEvent::PermissionResolved {
            provider: self.provider.clone(),
            request_id: request_id.into(),
            resolution: response,
        });
        Ok(())
    }

    async fn close(&self) {
        let _ = self.interrupt().await;
        self.proc_
            .lock()
            .await
            .shutdown(Duration::from_secs(3))
            .await;
    }

    fn runtime_info(&self) -> RuntimeInfo {
        let st = self.lock();
        RuntimeInfo {
            provider: self.provider.clone(),
            session_id: Some(st.session_id.clone()),
            model: st.model.clone(),
            thinking_option_id: st.thinking_option_id.clone(),
            mode_id: st.mode.clone(),
            extra: None,
        }
    }

    fn persistence(&self) -> PersistenceHandle {
        let st = self.lock();
        let mut meta = Map::new();
        if let Some(m) = &st.model {
            meta.insert("model".into(), json!(m));
        }
        PersistenceHandle {
            provider: self.provider.clone(),
            session_id: st.session_id.clone(),
            native_handle: None,
            metadata: Some(meta),
        }
    }

    fn current_mode(&self) -> Option<String> {
        self.lock().mode.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_args_drop_missing_model() {
        let p = AcpProvider::new(builtin()[0].clone(), PathBuf::from("/x"), None, None);
        assert_eq!(
            p.client_meta,
            Some(json!({"parameterizedModelPicker": true}))
        );
        assert_eq!(p.launch_args(None), ["acp"]);
        assert_eq!(
            p.launch_args(Some("composer-2.5")),
            ["--model", "composer-2.5", "acp"]
        );
    }

    /// An agent as `acp.toml` writes it: a program and its arguments, placeholders and all.
    fn launcher(args: &[&str]) -> AcpProvider {
        AcpProvider {
            id: "lucinacode".into(),
            label: "Local Models (LucinaCode)".into(),
            bin: PathBuf::from("/nonexistent/lucinacode-acp"),
            args: args.iter().map(|a| a.to_string()).collect(),
            default_model: None,
            client_meta: None,
            registry: None,
            stall: None,
            error_log: None,
        }
    }

    #[test]
    fn launch_args_fill_the_model_and_the_effort_as_pairs() {
        let p = launcher(&["--model", "{model}", "--effort", "{effort}", "acp"]);
        assert_eq!(
            p.launch_args_for(Some("qwen4"), Some("high")),
            ["--model", "qwen4", "--effort", "high", "acp"]
        );
        // A value that is missing takes its flag with it: the agent is never handed an `--effort`
        // with the next flag after it, which it would read as its own name.
        assert_eq!(
            p.launch_args_for(Some("qwen4"), None),
            ["--model", "qwen4", "acp"]
        );
        assert_eq!(
            p.launch_args_for(None, Some("low")),
            ["--effort", "low", "acp"]
        );
        assert_eq!(p.launch_args_for(None, None), ["acp"]);
        // The model alone, as before this second placeholder existed.
        assert_eq!(p.launch_args(Some("qwen4")), ["--model", "qwen4", "acp"]);
        // An agent that takes no effort keeps the effort to itself: an argument that is not a
        // placeholder is passed through as it stands.
        let plain = launcher(&["--model", "{model}", "--acp"]);
        assert_eq!(
            plain.launch_args_for(Some("qwen4"), Some("max")),
            ["--model", "qwen4", "--acp"]
        );
        assert_eq!(plain.launch_args_for(None, Some("max")), ["--acp"]);
    }

    #[test]
    fn launch_args_only_split_on_a_literal_placeholder() {
        // A plain start command carries no placeholder, so it passes through whole. The bug this
        // guards: a word after a flag (`--stdio` after `--acp`) read as if it were that flag's
        // value, so the two of them were dropped together and a run launched with neither.
        let plain = launcher(&["--acp", "--stdio"]);
        assert_eq!(plain.launch_args_for(None, None), ["--acp", "--stdio"]);
        assert_eq!(plain.launch_args(Some("qwen")), ["--acp", "--stdio"]);

        // A flag whose next word is a placeholder fills, or drops, as a pair.
        let m = launcher(&["run", "--model", "{model}"]);
        assert_eq!(
            m.launch_args_for(Some("qwen"), None),
            ["run", "--model", "qwen"]
        );
        assert_eq!(m.launch_args_for(None, None), ["run"]);

        // Plain leading words survive a placeholder further along.
        let both = launcher(&["--acp", "--stdio", "--model", "{model}"]);
        assert_eq!(
            both.launch_args_for(Some("qwen"), None),
            ["--acp", "--stdio", "--model", "qwen"]
        );

        // Both placeholders: all four combinations of a present and a missing model and effort.
        let pair = launcher(&["--model", "{model}", "--effort", "{effort}", "acp"]);
        assert_eq!(
            pair.launch_args_for(Some("qwen"), Some("high")),
            ["--model", "qwen", "--effort", "high", "acp"]
        );
        assert_eq!(
            pair.launch_args_for(Some("qwen"), None),
            ["--model", "qwen", "acp"]
        );
        assert_eq!(
            pair.launch_args_for(None, Some("low")),
            ["--effort", "low", "acp"]
        );
        assert_eq!(pair.launch_args_for(None, None), ["acp"]);
    }

    #[test]
    fn an_out_of_range_effort_is_kept_off_the_lucinacode_command_line() {
        // LucinaCode's script refuses any effort outside the five on `--effort`, so agentd never puts
        // one there: a `xhigh` rewound or handed off from Claude drops its `--effort` pair and travels
        // only in `LUCINACODE_REASONING_EFFORT`, where the script falls back to the gateway's own
        // preference instead of crashing the launch.
        let p = launcher(&["--model", "{model}", "--effort", "{effort}", "acp"]);
        assert_eq!(
            p.launch_args_for(Some("qwen4"), Some("xhigh")),
            ["--model", "qwen4", "acp"]
        );
        assert_eq!(p.launch_args(Some("qwen4")), ["--model", "qwen4", "acp"]);
        // One of the five still goes on the command line.
        assert_eq!(
            p.launch_args_for(Some("qwen4"), Some("max")),
            ["--model", "qwen4", "--effort", "max", "acp"]
        );
        // Another agent's effort scale is its own business: the guard is LucinaCode's, so a provider
        // that is not LucinaCode still carries `xhigh` on its command line.
        let other = AcpProvider {
            id: "kimi".into(),
            ..launcher(&["--effort", "{effort}", "acp"])
        };
        assert_eq!(
            other.launch_args_for(None, Some("xhigh")),
            ["--effort", "xhigh", "acp"]
        );
    }

    #[test]
    fn gateway_text_never_carries_a_control_byte() {
        // A newline, a tab and an ANSI escape byte are stripped, so a hostile gateway label cannot
        // split a picker line or inject escape sequences into a device's model list.
        assert_eq!(
            model_text("Qwen\u{1b}[31m 27B\u{0}").as_deref(),
            Some("Qwen[31m 27B")
        );
        assert_eq!(model_text("  hi\tthere\n").as_deref(), Some("hithere"));
        // Nothing but control characters and space is left: no label, so the id stands.
        assert_eq!(model_text("\u{1b}\u{7}\n "), None);
    }

    #[test]
    fn only_an_effort_that_is_data_is_carried() {
        let max = "e".repeat(EFFORT_MAX_BYTES);
        let over = "e".repeat(EFFORT_MAX_BYTES + 1);
        for ok in ["off", "high", "think-hard", "x", max.as_str()] {
            assert!(reasoning_effort_ok(ok), "{ok}");
        }
        // A token of another shape never reaches the child: it is passed as one argument after
        // `--effort`, so anything the child could mistake for more than a value is dropped here.
        for no in [
            "",
            over.as_str(),
            "medium; rm -rf /",
            "medium\nHIGH",
            "--effort=high",
            "$(hostname)",
            "medium true",
            "medium\x00",
        ] {
            assert!(!reasoning_effort_ok(no), "{no:?}");
        }
        // The five a gateway may name as its default are all usable efforts.
        for e in REASONING_EFFORTS {
            assert!(reasoning_effort_ok(e), "{e}");
        }
    }

    fn opencode_options(current: &str) -> Vec<Value> {
        vec![
            json!({"id":"model","category":"model","type":"select","currentValue":current,"options":[
                {"value":"opencode/big-pickle","name":"Big Pickle"},
                {"value":"opencode/deepseek-v4.1-flash-free","name":"DeepSeek"},
                {"value":"openrouter/x/deepseek-v4.1-flash-free","name":"Other"}]}),
            json!({"id":"mode","type":"select","currentValue":"build","options":[]}),
        ]
    }

    #[test]
    fn model_applied_via_config_option() {
        let opts = opencode_options("opencode/big-pickle");
        // The full id is set as given.
        assert_eq!(
            plan_model(&opts, &Value::Null, "opencode/deepseek-v4.1-flash-free"),
            Ok(ModelPlan::Config(
                "opencode/deepseek-v4.1-flash-free".into()
            ))
        );
        // Already current: nothing to send.
        assert_eq!(
            plan_model(&opts, &Value::Null, "opencode/big-pickle"),
            Ok(ModelPlan::Keep("opencode/big-pickle".into()))
        );
        // A bare id resolves to the one provider-prefixed value that ends with it.
        let opts2 = vec![
            json!({"id":"model","currentValue":"a/m","options":[{"value":"a/m"},{"value":"opencode/deepseek-v4.1-flash-free"}]}),
        ];
        assert_eq!(
            plan_model(&opts2, &Value::Null, "deepseek-v4.1-flash-free"),
            Ok(ModelPlan::Config(
                "opencode/deepseek-v4.1-flash-free".into()
            ))
        );
        // Grouped option lists are read too.
        let grouped = vec![
            json!({"id":"model","currentValue":"a","options":[{"group":"g","name":"G","options":[{"value":"a"},{"value":"b"}]}]}),
        ];
        assert_eq!(
            plan_model(&grouped, &Value::Null, "b"),
            Ok(ModelPlan::Config("b".into()))
        );
        // Legacy `models` block uses session/set_model.
        let legacy =
            json!({"currentModelId":"m1","availableModels":[{"modelId":"m1"},{"modelId":"m2"}]});
        assert_eq!(
            plan_model(&[], &legacy, "m2"),
            Ok(ModelPlan::SetModel("m2".into()))
        );
        assert_eq!(
            plan_model(&[], &legacy, "m1"),
            Ok(ModelPlan::Keep("m1".into()))
        );
    }

    #[test]
    fn model_not_offered_is_an_error() {
        let opts = opencode_options("opencode/big-pickle");
        let e = plan_model(&opts, &Value::Null, "gpt-nope").unwrap_err();
        assert!(
            e.contains("does not offer it") && e.contains("opencode/big-pickle"),
            "{e}"
        );
        // Ambiguous bare id: refuse rather than guess.
        let amb = vec![
            json!({"id":"model","currentValue":"a/m","options":[{"value":"a/m"},{"value":"b/z/m"},{"value":"c/m"}]}),
        ];
        assert!(plan_model(&amb, &Value::Null, "m")
            .unwrap_err()
            .contains("ambiguous"));
        // No model option and no models block at all.
        assert!(plan_model(&[json!({"id":"mode"})], &Value::Null, "x")
            .unwrap_err()
            .contains("no model selection"));
        let legacy = json!({"currentModelId":"m1","availableModels":[{"modelId":"m1"}]});
        assert!(plan_model(&[], &legacy, "m9").is_err());
    }

    #[test]
    fn model_in_args_skips_acp_set() {
        // Cursor takes `--model {model}` at launch; OpenCode and Copilot do not.
        let defs = builtin();
        let by = |id: &str| {
            AcpProvider::new(
                defs.iter().find(|d| d.id == id).unwrap().clone(),
                PathBuf::from("/x"),
                None,
                None,
            )
        };
        assert!(by("cursor").model_in_args());
        assert!(!by("opencode").model_in_args());
        assert!(!by("copilot").model_in_args());
        assert_eq!(
            by("cursor").model_to_set_over_acp(Some("composer-2.5")),
            None
        );
        assert_eq!(
            by("opencode").model_to_set_over_acp(Some("opencode/x")),
            Some("opencode/x")
        );
        // No model requested: nothing is set, whatever the provider.
        assert_eq!(by("opencode").model_to_set_over_acp(None), None);
        assert_eq!(by("copilot").model_to_set_over_acp(None), None);
    }

    #[test]
    fn maps_tool_calls() {
        let d = acp_detail(
            &json!({"kind":"execute","title":"Run ls","rawInput":{"command":"ls -la"}}),
            None,
        );
        assert_eq!(
            serde_json::to_value(&d).unwrap(),
            json!({"type":"shell","command":"ls -la"})
        );
        let d2 = acp_detail(
            &json!({"toolCallId":"t","status":"completed","content":[{"type":"content","content":{"type":"text","text":"out"}}]}),
            Some(&d),
        );
        assert_eq!(
            serde_json::to_value(&d2).unwrap(),
            json!({"type":"shell","command":"ls -la","output":"out"})
        );
        let e = acp_detail(
            &json!({"kind":"edit","title":"Edit","content":[{"type":"diff","path":"/w/a","oldText":"a","newText":"b"}]}),
            None,
        );
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            json!({"type":"edit","filePath":"/w/a","oldString":"a","newString":"b"})
        );
        let r = acp_detail(
            &json!({"kind":"read","title":"Read","locations":[{"path":"/w/b"}]}),
            None,
        );
        assert_eq!(r.kind(), "read");
        // OpenCode's `task` call is a sub_agent card, with the child's session once the result names it.
        let t = acp_detail(
            &json!({"kind":"other","title":"task","rawInput":{"subagent_type":"explore","description":"find it","prompt":"p"}}),
            None,
        );
        assert_eq!(
            serde_json::to_value(&t).unwrap(),
            json!({"type":"sub_agent","subAgentType":"explore","description":"find it","log":"","actions":[]})
        );
        let t2 = acp_detail(
            &json!({"toolCallId":"t","status":"completed","kind":"other","rawOutput":{"output":"found","metadata":{"sessionId":"ses_1"}}}),
            Some(&t),
        );
        assert_eq!(
            serde_json::to_value(&t2).unwrap(),
            json!({"type":"sub_agent","subAgentType":"explore","description":"find it","childSessionId":"ses_1","log":"found","actions":[]})
        );
        assert_eq!(
            tool_status(&json!("in_progress")),
            Some(ToolCallStatus::Running)
        );
        assert!(is_quota_reply("Upgrade your plan to continue"));
        assert!(is_quota_reply(
            "Error: You have exceeded your monthly quota (Request ID: F361)"
        ));
        assert!(!is_quota_reply("ok"));
        assert!(!is_quota_reply(
            "Here is how to upgrade your plan to continue using the API: ..."
        ));

        let real_warning = "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.";
        assert_eq!(
            quota_reply_error(real_warning).as_deref(),
            Some(real_warning)
        );
        assert_eq!(
            quota_reply_error(&format!(
                "Checked the repo and started edits.\n{real_warning}"
            ))
            .as_deref(),
            Some(real_warning)
        );
        let with_fe0f = "⚠️ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.";
        assert_eq!(quota_reply_error(with_fe0f).as_deref(), Some(with_fe0f));
        assert_eq!(
            quota_reply_error(&format!("Done reading.\n{with_fe0f}")).as_deref(),
            Some(with_fe0f)
        );
        let wrapped_bold = "**Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.**";
        assert_eq!(
            quota_reply_error(wrapped_bold).as_deref(),
            Some(wrapped_bold)
        );
        let wrapped_bold_warn = "**⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.**";
        assert_eq!(
            quota_reply_error(wrapped_bold_warn).as_deref(),
            Some(wrapped_bold_warn)
        );
        let vs_r544 = "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 95h6m4s.";
        assert_eq!(quota_reply_error(vs_r544).as_deref(), Some(vs_r544));
        assert_eq!(
            quota_reply_error("- Individual quota reached is now handled in left.rs"),
            None
        );
        assert_eq!(
            quota_reply_error("Summary:\n- Individual quota reached is now handled in left.rs"),
            None
        );
        assert_eq!(
            quota_reply_error("> Individual quota reached now triggers failover."),
            None
        );
    }

    // --- the model list of a custom agent (`acp.toml` `default_model`, `models_url`) ---

    /// A loopback HTTP server the test owns: bound on port 0, it answers every request with
    /// these bytes, or hangs when they are `None`. It writes down the first line of each request it
    /// is served, which is how a test sees whether an ask came to it or to a proxy instead. `Drop`
    /// stops it, so a panicking test leaves nothing behind.
    struct Gateway {
        url: String,
        seen: Arc<Mutex<Vec<String>>>,
        task: Option<tokio::task::JoinHandle<()>>,
    }

    /// A whole HTTP response: this status line, this body, `Content-Length` framing.
    fn response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    impl Gateway {
        async fn serving(body: String) -> Gateway {
            Gateway::start(Some(response("200 OK", &body))).await
        }

        /// Sends exactly these bytes as the answer (a status line with no body included).
        async fn raw(head: String) -> Gateway {
            Gateway::start(Some(head)).await
        }

        /// Accepts and never answers, to test the time limit.
        async fn hanging() -> Gateway {
            Gateway::start(None).await
        }

        /// The first line of each request this listener was served. A proxy is asked the target in
        /// absolute form (`GET http://127.0.0.1:PORT/v1/models`), the gateway itself in origin form.
        fn requests(&self) -> Vec<String> {
            self.seen.lock().unwrap_or_else(|p| p.into_inner()).clone()
        }

        async fn start(answer: Option<String>) -> Gateway {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("a loopback port");
            let port = listener.local_addr().unwrap().port();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let serving = seen.clone();
            let task = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        return;
                    };
                    let mut buf = [0u8; 512];
                    // The request itself is not read further than its first packet.
                    if let Ok(n) = sock.read(&mut buf).await {
                        let head = String::from_utf8_lossy(&buf[..n])
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .to_string();
                        serving.lock().unwrap_or_else(|p| p.into_inner()).push(head);
                    }
                    let Some(answer) = &answer else {
                        // The request stays unanswered until the client gives up on its own.
                        loop {
                            tokio::time::sleep(Duration::from_secs(3600)).await;
                        }
                    };
                    let _ = sock.write_all(answer.as_bytes()).await;
                }
            });
            Gateway {
                url: format!("http://127.0.0.1:{port}/v1/models"),
                seen,
                task: Some(task),
            }
        }
    }

    impl Drop for Gateway {
        fn drop(&mut self) {
            if let Some(task) = self.task.take() {
                task.abort();
            }
        }
    }

    /// An agent in `acp.toml` whose program is this file.
    fn program(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("lucinacode-acp");
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        path
    }

    fn providers_of(text: &str, registry: &Registry) -> Vec<Arc<dyn Provider>> {
        providers_from(toml::from_str::<CustomFile>(text).expect(text), registry)
    }

    /// The provider of a custom agent behind `url`, with its cache at hand. Its program is
    /// nowhere, so only a check before the spawn can be seen to pass.
    fn source_with(url: &str, default: Option<&str>) -> (Arc<ModelCache>, Arc<dyn Provider>) {
        let provider = AcpProvider {
            id: "lucinacode".into(),
            label: "Qwen (LucinaCode)".into(),
            bin: PathBuf::from("/nonexistent/lucinacode-acp"),
            args: ["--model", "{model}"]
                .iter()
                .map(|a| a.to_string())
                .collect(),
            default_model: default.map(str::to_string),
            client_meta: None,
            registry: None,
            stall: None,
            error_log: None,
        };
        let cache = Arc::new(ModelCache {
            agent: provider.id.clone(),
            url: url.to_string(),
            default_model: provider.default_model.clone(),
            state: Mutex::new(CacheState::default()),
        });
        let wrapped = Arc::new(ModelSource {
            provider,
            cache: cache.clone(),
        });
        (cache, wrapped)
    }

    /// A cache holding this list, as one fetch would have left it.
    fn cached(default: Option<&str>, models: &[(&str, Option<u64>)]) -> Arc<ModelCache> {
        let (cache, _) = source_with("http://127.0.0.1:11436/v1/models", default);
        cache.record(Ok(models
            .iter()
            .map(|(id, window)| GatewayModel {
                id: (*id).to_string(),
                description: window.map(|n| format!("context {n} tokens")),
                ..GatewayModel::default()
            })
            .collect()));
        cache
    }

    /// The ids a cache advertises right now.
    fn ids_of(cache: &ModelCache) -> Vec<String> {
        cache
            .advertised()
            .into_iter()
            .map(|m| m.id)
            .collect::<Vec<_>>()
    }

    #[test]
    fn the_model_list_limits_are_the_promised_ones() {
        assert_eq!(MODELS_TTL, Duration::from_secs(60));
        assert_eq!(MODELS_TIMEOUT, Duration::from_secs(2));
        assert_eq!(MODELS_MAX_BYTES, 256 * 1024);
        assert_eq!(MODELS_MAX, 64);
        assert_eq!(MODEL_ID_MAX_BYTES, 128);
        assert_eq!(MODEL_TEXT_MAX_CHARS, 128);
        assert_eq!(MODEL_ALIASES_MAX, 32);
        assert_eq!(EFFORT_MAX_BYTES, 32);
        assert_eq!(REASONING_EFFORT_ENV, "LUCINACODE_REASONING_EFFORT");
        assert_eq!(REASONING_EFFORTS, ["off", "low", "medium", "high", "max"]);
    }

    #[test]
    fn only_a_loopback_models_url_is_accepted() {
        for ok in [
            "http://127.0.0.1:11436/v1/models",
            "http://localhost:11436/v1/models",
            "http://[::1]:11436/v1/models",
        ] {
            assert_eq!(loopback_models_url(ok).as_deref(), Some(ok), "{ok}");
        }
        for no in [
            "http://tetris:11436/v1/models",
            "http://10.0.0.5:11436/v1/models",
            "http://127.0.0.2:11436/v1/models",
            "https://127.0.0.1:11436/v1/models",
            "http://localhost.evil.example/v1/models",
            "http://localhostx:11436/v1/models",
            "http://user@127.0.0.1:11436/v1/models",
            "http://user:secret@127.0.0.1:11436/v1/models",
            "file:///home/nez/models.json",
            "models.json",
            "",
        ] {
            assert_eq!(loopback_models_url(no), None, "{no}");
        }
    }

    #[test]
    fn acp_toml_reads_the_new_keys() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Registry::open(dir.path()).unwrap();
        let command = program(dir.path());
        let providers = providers_of(
            &format!(
                "[agents.lucinacode]\n\
                 label = \"Qwen (LucinaCode)\"\n\
                 command = [\"{}\", \"--model\", \"{{model}}\"]\n\
                 default_model = \"qwen3.8:27b-q4-72k\"\n\
                 models_url = \"http://127.0.0.1:11436/v1/models\"\n",
                command.display()
            ),
            &registry,
        );
        assert_eq!(providers.len(), 1);
        let info = providers[0].info();
        assert_eq!(info.id, "lucinacode");
        assert_eq!(info.label, "Qwen (LucinaCode)");
        // Before the first fetch the cache holds only the default model.
        assert_eq!(
            serde_json::to_value(&info.models).unwrap(),
            json!([{"id":"qwen3.8:27b-q4-72k","label":"qwen3.8:27b-q4-72k",
                    "isDefault":true,"isSelectable":true}])
        );
        // An agent without the new keys (the other custom ones) advertises nothing, as before.
        let plain = providers_of(
            &format!(
                "[agents.mistral]\nlabel = \"Mistral\"\ncommand = [\"{}\"]\n",
                command.display()
            ),
            &registry,
        );
        assert_eq!(plain.len(), 1);
        assert!(plain[0].info().models.is_empty());
        // An agent whose program is not there is still no provider.
        assert!(providers_of(
            "[agents.gone]\ncommand = [\"/nonexistent/gone\"]\n",
            &registry
        )
        .is_empty());
    }

    #[test]
    fn a_refused_models_url_leaves_the_agent_working_with_its_default_model() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Registry::open(dir.path()).unwrap();
        let command = program(dir.path());
        let providers = providers_of(
            &format!(
                "[agents.lucinacode]\ncommand = [\"{}\"]\n\
                 default_model = \"qwen3.8:27b-q4-72k\"\n\
                 models_url = \"https://gateway.example.com/v1/models\"\n",
                command.display()
            ),
            &registry,
        );
        assert_eq!(providers.len(), 1);
        let ids: Vec<String> = providers[0]
            .info()
            .models
            .iter()
            .map(|m| m.id.clone())
            .collect();
        assert_eq!(ids, ["qwen3.8:27b-q4-72k"]);
        // It is a plain agent: asking again changes nothing, because nothing is ever fetched.
        assert_eq!(providers[0].info().models.len(), 1);
    }

    #[test]
    fn the_chosen_model_goes_on_the_launch_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let command = program(dir.path());
        let file: CustomFile = toml::from_str(&format!(
            "[agents.lucinacode]\ncommand = [\"{}\", \"--model\", \"{{model}}\"]\n\
             default_model = \"qwen3.8:27b-q4-72k\"\n",
            command.display()
        ))
        .unwrap();
        let agent = file.agents.get("lucinacode").unwrap();
        let provider = AcpProvider {
            id: "lucinacode".into(),
            label: "Qwen (LucinaCode)".into(),
            bin: command.clone(),
            // What `custom` takes out of `command`, after the program.
            args: agent.command[1..].to_vec(),
            default_model: agent.default_model.clone(),
            client_meta: None,
            registry: None,
            stall: None,
            error_log: None,
        };
        // The model is applied at launch, so ACP is left alone with it.
        assert!(provider.model_in_args());
        assert_eq!(
            provider.launch_args(Some("qwen3.8:27b-32k")),
            ["--model", "qwen3.8:27b-32k"]
        );
        assert_eq!(
            provider.model_to_set_over_acp(Some("qwen3.8:27b-32k")),
            None
        );
        // A run that asks for none gets the default, as `start` resolves it.
        let asked = None.or_else(|| provider.default_model.clone());
        assert_eq!(
            provider.launch_args(asked.as_deref()),
            ["--model", "qwen3.8:27b-q4-72k"]
        );
    }

    #[test]
    fn the_cached_list_is_what_the_provider_advertises() {
        let cache = cached(
            Some("qwen3.8:27b-q4-72k"),
            &[
                ("qwen3.8:27b-q4-72k", Some(122880)),
                ("qwen3.8:27b-32k", Some(32768)),
                ("qwen tiny", None),
            ],
        );
        // The gateway's order, each once, with its context window as the description.
        assert_eq!(
            serde_json::to_value(cache.advertised()).unwrap(),
            json!([
                {"id":"qwen3.8:27b-q4-72k","label":"qwen3.8:27b-q4-72k",
                 "description":"context 122880 tokens","isDefault":true,"isSelectable":true},
                {"id":"qwen3.8:27b-32k","label":"qwen3.8:27b-32k",
                 "description":"context 32768 tokens","isDefault":false,"isSelectable":true},
                {"id":"qwen tiny","label":"qwen tiny",
                 "isDefault":false,"isSelectable":true}])
        );
        // A default the gateway does not carry is still advertised, and first.
        let other = cached(Some("qwen-default"), &[("a", None)]);
        assert_eq!(ids_of(&other), ["qwen-default", "a"]);
        // A failed fetch keeps the last good list.
        other.record(Err("no answer".into()));
        assert_eq!(ids_of(&other), ["qwen-default", "a"]);
        // Nothing cached yet: only the default, or nothing at all, and nothing to judge against.
        let (empty, _) = source_with("http://127.0.0.1:11436/v1/models", Some("d"));
        assert_eq!(empty.advertised().len(), 1);
        assert_eq!(empty.judged(), None);
        let (none, _) = source_with("http://127.0.0.1:11436/v1/models", None);
        assert!(none.advertised().is_empty());
    }

    #[test]
    fn only_clean_ids_of_the_gateways_list_are_advertised() {
        // Duplicates once; an id over 128 bytes, with a forbidden character, empty or not a
        // string, is skipped; at most 64 of them.
        let good = json!({"data":[
            {"id":"a","context_window":122880},{"id":"b"},{"id":"a","context_window":1}]})
        .to_string();
        assert_eq!(
            parse_models(good.as_bytes()).unwrap(),
            vec![
                GatewayModel {
                    id: "a".into(),
                    description: Some("context 122880 tokens".into()),
                    ..GatewayModel::default()
                },
                GatewayModel {
                    id: "b".into(),
                    description: None,
                    ..GatewayModel::default()
                }
            ]
        );
        let many = json!({"data": (0..100)
            .map(|i| json!({"id": format!("m{i}")}))
            .collect::<Vec<Value>>()})
        .to_string();
        assert_eq!(parse_models(many.as_bytes()).unwrap().len(), MODELS_MAX);
        let edge = json!({"data":[{"id":"x".repeat(MODEL_ID_MAX_BYTES)}]}).to_string();
        assert_eq!(parse_models(edge.as_bytes()).unwrap().len(), 1);
        let dirty = json!({"data":[
            {"id": "x".repeat(MODEL_ID_MAX_BYTES + 1)},
            {"id":"qwen; rm -rf /"},
            {"id":"qwen\t3"},
            {"id":"qwen?mark"},
            {"id":7},
            {"id":""},
            {"name":"no id"},
            {"id":"ok 1.2_3:4/5"},
            {"id":"tail"}]})
        .to_string();
        assert_eq!(
            parse_models(dirty.as_bytes())
                .unwrap()
                .into_iter()
                .map(|m| m.id)
                .collect::<Vec<_>>(),
            ["ok 1.2_3:4/5", "tail"]
        );
        assert!(parse_models(b"<html>nope</html>")
            .unwrap_err()
            .contains("not JSON"));
        assert!(parse_models(json!({"models": []}).to_string().as_bytes())
            .unwrap_err()
            .contains("data"));
        assert!(model_id_ok("qwen3.8:27b-q4-72k"));
        assert!(!model_id_ok("qwen3.8:27b-q4-72k; rm -rf /"));
    }

    /// A cache holding this parsed answer, as one fetch would have left it.
    fn cached_from(default: Option<&str>, body: &Value) -> Arc<ModelCache> {
        let (cache, _) = source_with("http://127.0.0.1:11436/v1/models", default);
        cache.record(Ok(
            parse_models(&body.to_string().into_bytes()).expect("a model list")
        ));
        cache
    }

    #[test]
    fn the_rich_metadata_of_an_entry_is_read_out() {
        // What the LucinaModel gateway answers today, beside the id.
        let models = parse_models(
            json!({"object":"list","data":[
                {"id":"qwen4","object":"model","owned_by":"llamacpp",
                 "label":"Qwen 4 35B-A3B","name":"Qwen 4 35B-A3B","key":"qwen4",
                 "family":"qwen4","role":"coding","selectable":true,"default":false,
                 "context_window":131072,"max_tokens":16384,"input":["text","image"],
                 "reasoning_efforts":["off","low","medium","high","max"],"default_reasoning":"high",
                 "size_gib":32.14,"storage_tier":"nvme+optane","lease_mb":21500,
                 "aliases":["qwen4","qwen4:35b-a3b","qwen4-abliterated","qwen4; rm -rf /","qwen4"]},
                {"id":"gemma-4:12b-it-qat","name":"Gemma 4 12B Vision","input":["text","image"],
                 "size_gib":6.2,"default":true,"default_reasoning":"sideways"},
                {"id":"qwen3.8:27b-q4-72k","context_window":122880}]})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(
            models,
            vec![
                GatewayModel {
                    id: "qwen4".into(),
                    label: Some("Qwen 4 35B-A3B".into()),
                    // One line of what a person picks on: window, modality, tier, weight.
                    description: Some("128k · Vision · nvme+optane · 32.1G".into()),
                    is_default: false,
                    default_thinking_option_id: Some("high".into()),
                    // The id itself is no alias of itself, and only a clean one is an alias.
                    aliases: ["qwen4:35b-a3b".to_string(), "qwen4-abliterated".to_string()].into(),
                },
                GatewayModel {
                    id: "gemma-4:12b-it-qat".into(),
                    // No `label`, so the gateway's `name` stands for it.
                    label: Some("Gemma 4 12B Vision".into()),
                    // A window the gateway never gave is not invented.
                    description: Some("Vision · 6.2G".into()),
                    is_default: true,
                    // An effort outside the five says nothing about the model.
                    default_thinking_option_id: None,
                    aliases: Vec::new(),
                },
                GatewayModel {
                    id: "qwen3.8:27b-q4-72k".into(),
                    label: None,
                    description: Some("context 122880 tokens".into()),
                    is_default: false,
                    default_thinking_option_id: None,
                    aliases: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn a_plain_entry_is_still_said_the_way_it_always_was() {
        // Only an id and a window: the legacy wording, byte for byte, so a client that has grown
        // used to it reads the same thing it read before.
        for body in [
            json!({"data":[{"id":"a","context_window":32768}]}),
            // The rich keys, every one of them said as nothing: no more was said about the model
            // than an older gateway says.
            json!({"data":[{"id":"b","context_window":32768,"label":null,"input":null,
                            "storage_tier":null,"size_gib":null}]}),
        ] {
            let models = parse_models(&body.to_string().into_bytes()).unwrap();
            assert_eq!(
                models[0].description.as_deref(),
                Some("context 32768 tokens"),
                "{body}"
            );
            assert_eq!(models[0].label, None, "{body}");
            assert!(models[0].aliases.is_empty(), "{body}");
        }
        // A window that is not a whole number of kibibytes is said as tokens, and nothing else.
        let odd = parse_models(
            json!({"data":[{"id":"c","context_window":100000,"input":["text"]}]})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(odd[0].description.as_deref(), Some("100000 tok"));
    }

    #[test]
    fn a_label_is_the_gateways_word_for_a_model_and_it_is_bounded() {
        let long = "x".repeat(200);
        let models = parse_models(
            json!({"data":[
                {"id":"a","name":"Qwen 3.8 27B"},
                {"id":"b","label":"  Padded  "},
                {"id":"c","label":long},
                {"id":"d","label":"   "},
                {"id":"e","label":7,"name":"The Name"}]})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let label = |id: &str| {
            models
                .iter()
                .find(|m| m.id == id)
                .and_then(|m| m.label.clone())
        };
        assert_eq!(label("a").as_deref(), Some("Qwen 3.8 27B"));
        assert_eq!(label("b").as_deref(), Some("Padded"));
        assert_eq!(
            label("c").map(|l| l.chars().count()),
            Some(MODEL_TEXT_MAX_CHARS)
        );
        // Nothing left of it, and a label that is not text at all: the id stands, which is what
        // the picker falls back to.
        assert_eq!(label("d"), None);
        assert_eq!(label("e").as_deref(), Some("The Name"));
    }

    #[test]
    fn only_a_bounded_number_of_aliases_is_kept() {
        let many = json!({"data":[{"id":"a",
            "aliases": (0..100).map(|i| json!(format!("al{i}"))).collect::<Vec<Value>>()}]})
        .to_string();
        let models = parse_models(many.as_bytes()).unwrap();
        assert_eq!(models[0].aliases.len(), MODEL_ALIASES_MAX);
        assert_eq!(models[0].aliases.first().map(String::as_str), Some("al0"));
    }

    #[test]
    fn the_picker_gets_the_label_the_default_and_the_effort() {
        let cache = cached_from(
            None,
            &json!({"data":[
                {"id":"qwen4","label":"Qwen 4 35B-A3B","context_window":131072,
                 "input":["text","image"],"default":true,"default_reasoning":"high",
                 "aliases":["qwen"]},
                {"id":"qwen3.8:27b-q4-72k","context_window":122880}]}),
        );
        // A gateway that marks its own default says which run a person gets when the agent named
        // no `default_model`.
        assert_eq!(
            serde_json::to_value(cache.advertised()).unwrap(),
            json!([
                {"id":"qwen4","label":"Qwen 4 35B-A3B",
                 "description":"128k · Vision","isDefault":true,"isSelectable":true,
                 "defaultThinkingOptionId":"high"},
                {"id":"qwen3.8:27b-q4-72k","label":"qwen3.8:27b-q4-72k",
                 "description":"context 122880 tokens",
                 "isDefault":false,"isSelectable":true}])
        );
        // The agent's own default wins over the gateway's, and the gateway list keeps its order.
        let named = cached_from(
            Some("qwen3.8:27b-q4-72k"),
            &json!({"data":[
                {"id":"qwen4","label":"Qwen 4 35B-A3B","default":true,"default_reasoning":"high"},
                {"id":"qwen3.8:27b-q4-72k","context_window":122880}]}),
        );
        let list = named.advertised();
        assert_eq!(
            list.iter()
                .map(|m| (m.id.clone(), m.is_default))
                .collect::<Vec<_>>(),
            [
                ("qwen4".to_string(), false),
                ("qwen3.8:27b-q4-72k".to_string(), true)
            ]
        );
    }

    #[test]
    fn a_list_accepts_an_alias_and_offers_the_canonical_ids() {
        let cache = cached_from(
            None,
            &json!({"data":[
                {"id":"qwen4","context_window":131072,
                 "aliases":["qwen4-35b","qwen 4","qwen4; rm -rf /"]},
                {"id":"gemma-4:12b-it-qat","context_window":65536}]}),
        );
        let judged = cache.judged().expect("a list to judge against");
        // What a refusal offers: the ids the gateway lists, never an alias.
        assert_eq!(judged.offered, ["qwen4", "gemma-4:12b-it-qat"]);
        // What a run may ask for: those ids and each clean alias beside them.
        assert!(judged.accepted.iter().any(|a| a == "qwen 4"));
        assert!(judged.accepted.iter().any(|a| a == "qwen4-35b"));
        assert!(!judged.accepted.iter().any(|a| a.contains("rm -rf")));
    }

    #[tokio::test]
    async fn a_model_asked_for_by_its_alias_starts() {
        let gw = Gateway::serving(
            json!({"data":[
                {"id":"qwen4","context_window":131072,"aliases":["qwen 4","qwen4-35b"]},
                {"id":"gemma-4:12b-it-qat","context_window":65536}]})
            .to_string(),
        )
        .await;
        let (_, provider) = source_with(&gw.url, Some("qwen4"));
        // The list lands through the background fetch that asking arms. Polled well past the
        // fetch's own 2 s limit, so a loaded machine cannot make it land too late.
        for _ in 0..400 {
            if advertised_ids(&provider).len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        // What a run on this model is answered with.
        async fn ask(provider: &Arc<dyn Provider>, tx: &EventSink, model: &str) -> String {
            provider
                .create_session(
                    SessionConfig {
                        cwd: "/nonexistent-workspace".into(),
                        model: Some(model.to_string()),
                        ..SessionConfig::default()
                    },
                    tx.clone(),
                )
                .await
                .err()
                .expect("an absent program cannot start")
                .to_string()
        }
        // An alias is the model the list carries: it is not refused for its model.
        let e = ask(&provider, &tx, "qwen 4").await;
        assert!(!e.contains("model list"), "{e}");
        // An id the list carries under neither name is refused, and the refusal names the canonical
        // ids rather than the alias a run could not have used anyway.
        let e = ask(&provider, &tx, "qwen4; rm -rf /").await;
        assert!(e.contains("model list") && e.contains(&gw.url), "{e}");
        assert!(e.contains("offered: qwen4, gemma-4:12b-it-qat"), "{e}");
    }

    #[tokio::test]
    async fn the_list_is_read_from_the_gateway_up_to_its_limits() {
        let ok = Gateway::serving(
            json!({"object":"list","data":[{"id":"qwen3.8:27b-q4-72k","context_window":122880}]})
                .to_string(),
        )
        .await;
        assert_eq!(
            fetch_models(&ok.url).await.unwrap(),
            vec![GatewayModel {
                id: "qwen3.8:27b-q4-72k".into(),
                description: Some("context 122880 tokens".into()),
                ..GatewayModel::default()
            }]
        );
        // An answer over 256 KiB is refused while it is read, not after.
        let big = Gateway::serving(format!(
            "{{\"data\":[{{\"id\":\"a\",\"pad\":\"{}\"}}]}}",
            "a".repeat(MODELS_MAX_BYTES)
        ))
        .await;
        assert!(fetch_models(&big.url).await.unwrap_err().contains("KiB"));
        // A redirect is not followed; an error status is not a list; an answer that is not
        // JSON is not a list.
        let redirect = Gateway::raw(
            "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/elsewhere\r\ncontent-length: 0\r\n\r\n"
                .into(),
        )
        .await;
        assert!(fetch_models(&redirect.url)
            .await
            .unwrap_err()
            .contains("302"));
        let broken = Gateway::raw(response("500 Internal Server Error", "boom")).await;
        assert!(fetch_models(&broken.url).await.unwrap_err().contains("500"));
        let html = Gateway::serving("<html>nope</html>".into()).await;
        assert!(fetch_models(&html.url)
            .await
            .unwrap_err()
            .contains("not JSON"));
    }

    #[tokio::test]
    async fn a_gateway_that_never_answers_hits_the_time_limit() {
        let hung = Gateway::hanging().await;
        let at = Instant::now();
        let e = tokio::time::timeout(Duration::from_secs(20), fetch_models(&hung.url))
            .await
            .expect("the request gives up on its own")
            .unwrap_err();
        assert!(
            e.contains(&hung.url) || e.to_lowercase().contains("timed out"),
            "{e}"
        );
        assert!(at.elapsed() <= MODELS_TIMEOUT + Duration::from_secs(1));
    }

    /// The model ids a provider advertises right now.
    fn advertised_ids(provider: &Arc<dyn Provider>) -> Vec<String> {
        provider.info().models.into_iter().map(|m| m.id).collect()
    }

    #[tokio::test]
    async fn info_returns_the_cache_and_never_waits_for_the_gateway() {
        let hung = Gateway::hanging().await;
        let (cache, provider) = source_with(&hung.url, Some("qwen3.8:27b-q4-72k"));
        let at = Instant::now();
        for _ in 0..5 {
            // Only the default model: the hanging gateway has never answered.
            assert_eq!(advertised_ids(&provider), ["qwen3.8:27b-q4-72k"]);
        }
        assert!(
            at.elapsed() < Duration::from_millis(500),
            "{:?}",
            at.elapsed()
        );
        // Asking five times started exactly one background fetch, and it is still running.
        assert!(cache.lock().fetching, "the fetch is off the request path");
    }

    #[tokio::test]
    async fn a_fresh_list_is_not_fetched_again_and_an_old_one_is() {
        let hung = Gateway::hanging().await;
        let (cache, _) = source_with(&hung.url, Some("d"));
        cache.record(Ok(vec![GatewayModel {
            id: "a".into(),
            description: None,
            ..GatewayModel::default()
        }]));
        cache.kick();
        assert!(
            !cache.lock().fetching,
            "a list younger than a minute is not fetched again"
        );
        // Past the minute, the next ask re-arms it.
        cache.lock().tried_at = Some(Instant::now() - MODELS_TTL - Duration::from_secs(1));
        cache.kick();
        assert!(cache.lock().fetching, "an older list is fetched again");
    }

    #[tokio::test]
    async fn a_model_outside_the_list_is_refused_before_anything_starts() {
        let gw = Gateway::serving(
            json!({"data":[
                {"id":"qwen3.8:27b-q4-72k","context_window":122880},
                {"id":"qwen3.8:27b-32k","context_window":32768}]})
            .to_string(),
        )
        .await;
        let (_cache, provider) = source_with(&gw.url, Some("qwen3.8:27b-q4-72k"));
        // The list lands through the background fetch that asking arms, not through the ask. Well
        // past the fetch's own 2 s limit, so a loaded machine cannot make it land too late.
        let mut ids = advertised_ids(&provider);
        for _ in 0..400 {
            if ids.len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
            ids = advertised_ids(&provider);
        }
        // The gateway's order, and nothing else.
        assert_eq!(ids, ["qwen3.8:27b-q4-72k", "qwen3.8:27b-32k"]);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        // What a run on this model is answered with.
        async fn ask(provider: &Arc<dyn Provider>, tx: &EventSink, model: Option<&str>) -> String {
            provider
                .create_session(
                    SessionConfig {
                        cwd: "/nonexistent-workspace".into(),
                        model: model.map(str::to_string),
                        ..SessionConfig::default()
                    },
                    tx.clone(),
                )
                .await
                .err()
                .expect("an absent program cannot start")
                .to_string()
        }
        // A model the list does not carry: refused, and the message says which and from where.
        let e = ask(&provider, &tx, Some("gpt-nope")).await;
        assert!(e.contains("gpt-nope") && e.contains(&gw.url), "{e}");
        // A listed model is not refused for its model: it reaches the start itself, which
        // fails on the agent's absent program and its absent workspace.
        let e = ask(&provider, &tx, Some("qwen3.8:27b-32k")).await;
        assert!(!e.contains("model list"), "{e}");
        // Asking for none is the default model, which the list carries.
        let e = ask(&provider, &tx, None).await;
        assert!(!e.contains("model list"), "{e}");
    }

    #[tokio::test]
    async fn a_list_that_was_never_fetched_judges_nothing() {
        let (cache, provider) = source_with("http://127.0.0.1:1/v1/models", Some("d"));
        assert_eq!(cache.judged(), None);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let e = provider
            .create_session(
                SessionConfig {
                    cwd: "/nonexistent-workspace".into(),
                    model: Some("anything".into()),
                    ..SessionConfig::default()
                },
                tx,
            )
            .await
            .err()
            .expect("an absent program cannot start")
            .to_string();
        assert!(!e.contains("model list"), "{e}");
    }

    /// True when the client asked the gateway itself: the answer is the gateway's, the gateway saw
    /// an origin-form line, and the proxy saw nothing.
    async fn went_to_the_gateway(
        client: &reqwest::Client,
        target: &Gateway,
        proxy: &Gateway,
    ) -> bool {
        let ok = client
            .get(target.url.as_str())
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
        let direct = target
            .requests()
            .iter()
            .any(|l| l.starts_with("GET /v1/models"));
        let diverted = proxy
            .requests()
            .iter()
            .any(|l| l.starts_with(&format!("GET {}", target.url)));
        ok && direct && !diverted
    }

    /// Where this listener would be as a proxy: its scheme and port, with no path.
    fn proxy_at(g: &Gateway) -> String {
        g.url.trim_end_matches("/v1/models").to_string()
    }

    #[tokio::test]
    async fn a_proxy_in_the_environment_never_carries_the_model_list() {
        let gw =
            Gateway::serving(json!({"data": [{"id": "qwen3.8:27b-q4-72k"}]}).to_string()).await;
        let decoy =
            Gateway::serving(json!({"data":[{"id":"the-protrys-model"}]}).to_string()).await;
        // What the daemon asks with, and what an environment naming a proxy would ask with: the
        // client is built from a proxy in both cases, so nothing here depends on changing the
        // environment of the test process.
        let client = models_client(Some(&proxy_at(&decoy))).expect("a model-list client");
        assert!(
            went_to_the_gateway(&client, &gw, &decoy).await,
            "gateway: {:?} proxy: {:?}",
            gw.requests(),
            decoy.requests()
        );
        // The fetch through the one function the daemon uses gives the gateway's own list.
        let models = fetch_models(&gw.url).await.unwrap();
        assert_eq!(
            models.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
            ["qwen3.8:27b-q4-72k"]
        );
        assert_eq!(
            decoy.requests(),
            Vec::<String>::new(),
            "the proxy was asked"
        );
        // The control: a client left to honour its proxy hands the whole target URL to it, which is
        // exactly what the loopback rule forbids.
        let obeying = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(proxy_at(&decoy)).unwrap())
            .timeout(MODELS_TIMEOUT)
            .build()
            .unwrap();
        let e = fetch_models_with(&obeying, &gw.url).await.unwrap();
        assert_eq!(
            e.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
            ["the-protrys-model"]
        );
        assert!(
            decoy
                .requests()
                .iter()
                .any(|l| l.starts_with(&format!("GET {}", gw.url))),
            "the proxy never saw the target: {:?}",
            decoy.requests()
        );
    }

    #[tokio::test]
    async fn the_model_list_ask_of_a_name_goes_to_this_machine() {
        let gw = Gateway::serving(json!({"data": [{"id": "a"}]}).to_string()).await;
        let client = models_client(None).unwrap();
        // The listener is bound on 127.0.0.1 and the URL is written with the name: the pinned
        // `localhost` reaches it.
        let by_name = gw.url.replace("127.0.0.1", "localhost");
        assert_eq!(fetch_models_with(&client, &by_name).await.unwrap().len(), 1);
        assert!(
            gw.requests()
                .iter()
                .any(|l| l.starts_with("GET /v1/models")),
            "{:?}",
            gw.requests()
        );
    }

    /// The pin itself, seen at the resolver: `localhost` is this machine and no other name is
    /// answered at all, so neither a rewritten `/etc/hosts` nor a resolver answer can take the ask
    /// somewhere else.
    #[tokio::test]
    async fn only_localhost_has_a_name_the_list_can_come_from() {
        use std::net::IpAddr;
        use std::str::FromStr;
        let asked = |name: &str| {
            let name = reqwest::dns::Name::from_str(name).unwrap();
            reqwest::dns::Resolve::resolve(&LoopbackDns, name)
        };
        let addrs: Vec<IpAddr> = asked("localhost").await.unwrap().map(|a| a.ip()).collect();
        assert!(
            addrs.iter().all(IpAddr::is_loopback) && !addrs.is_empty(),
            "{addrs:?}"
        );
        for name in [
            "gateway.example.com",
            "localhost.evil.test",
            "tetris",
            "example.com",
        ] {
            let e = asked(name)
                .await
                .err()
                .expect("a name that is not this machine has no answer")
                .to_string();
            assert!(e.contains("only this machine is asked"), "{name}: {e}");
        }
    }

    #[test]
    fn a_client_that_cannot_be_built_is_a_failed_fetch() {
        // No fallback client, so nothing can quietly fetch without the three limits: what the
        // builder cannot do is an error the cache records like any other failed fetch.
        let e = models_client(Some("not a proxy url")).expect_err("garbage is not a proxy");
        assert!(e.contains("not a usable proxy"), "{e}");
        let cache = cached(Some("d"), &[("a", None)]);
        cache.record(Err(e));
        assert_eq!(ids_of(&cache), ["d", "a"], "the last good list stands");
    }

    #[tokio::test]
    async fn a_fetch_task_that_ends_without_recording_frees_the_cache() {
        let hung = Gateway::hanging().await;
        let (cache, _) = source_with(&hung.url, Some("d"));
        // A fetch under way, as `kick` leaves it.
        cache.lock().fetching = true;
        let task = {
            let cache = cache.clone();
            tokio::spawn(async move {
                let _finished = FetchGuard {
                    cache: cache.clone(),
                };
                // The task is taken away before it can record anything, as a panic or a runtime
                // shutting down would leave it.
                std::future::pending::<()>().await;
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(cache.lock().fetching);
        task.abort();
        let _ = task.await;
        assert!(
            !cache.lock().fetching,
            "a dead task left the cache fetching for ever"
        );
        // So the next ask fetches again.
        cache.lock().tried_at = Some(Instant::now() - MODELS_TTL - Duration::from_secs(1));
        cache.kick();
        assert!(cache.lock().fetching);
    }

    #[tokio::test]
    async fn a_model_that_left_the_list_does_not_close_an_existing_session() {
        let gw = Gateway::serving(json!({"data": [{"id": "qwen-new"}]}).to_string()).await;
        let (cache, provider) = source_with(&gw.url, Some("qwen-new"));
        // Wait for the gateway list itself, not for a count the default alone can also give.
        for _ in 0..400 {
            if cache.judged().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
            provider.info();
        }
        assert_eq!(advertised_ids(&provider), ["qwen-new"]);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let config = SessionConfig {
            cwd: "/nonexistent-workspace".into(),
            model: Some("qwen-retired".into()),
            ..SessionConfig::default()
        };
        // A new run on it is refused, naming the model and where the list came from.
        let e = provider
            .create_session(config.clone(), tx.clone())
            .await
            .err()
            .expect("an absent program cannot start")
            .to_string();
        assert!(e.contains("qwen-retired") && e.contains(&gw.url), "{e}");
        // The session that was started with it still opens: its record carries that model and the
        // person cannot choose another one on a resume.
        let handle = PersistenceHandle {
            provider: "lucinacode".into(),
            session_id: "ses_1".into(),
            native_handle: None,
            metadata: None,
        };
        let e = provider
            .resume_session(&handle, config, tx)
            .await
            .err()
            .expect("an absent program cannot resume")
            .to_string();
        assert!(!e.contains("model list"), "the resume was refused: {e}");
    }

    #[tokio::test]
    async fn a_gateway_list_that_came_back_empty_refuses_nothing() {
        // One read under one lock: an empty list is no list, so it never refuses a run with an
        // `offered:` message that offers nothing.
        let cache = cached(Some("d"), &[]);
        assert_eq!(cache.judged(), None);
        let (_, provider) = source_with("http://127.0.0.1:1/v1/models", Some("d"));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let e = provider
            .create_session(
                SessionConfig {
                    cwd: "/nonexistent-workspace".into(),
                    model: Some("anything".into()),
                    ..SessionConfig::default()
                },
                tx,
            )
            .await
            .err()
            .expect("an absent program cannot start")
            .to_string();
        assert!(!e.contains("model list"), "{e}");
    }
}
