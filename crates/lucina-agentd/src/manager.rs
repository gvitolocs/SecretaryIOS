//! Agents, turns and permissions (Paseo `server/agent/agent-manager.js`).
//!
//! Every state change goes through [`lucina_agents::lifecycle::step`]; the manager
//! carries out the effects it returns. Provider events arrive on one channel per
//! session and are applied in order by a pump task. State lives behind one mutex
//! that is never held across an await; provider calls run outside it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lucina_agents::bucket::{state_bucket, BucketInput};
use lucina_agents::events::{format_turn_failed, system_error_item};
use lucina_agents::external::{self as ext, CommandBody};
use lucina_agents::lifecycle::{self, AgentState, Effect, Event, LifecycleError};
use lucina_agents::title::resolve_titles;
use lucina_agents::types::{ActiveTurn, AgentConfig, AgentMode, Capabilities};
use lucina_agents::{
    AgentListItem, AgentRecord, AgentSnapshot, AgentStatus, AttentionReason, PermissionRequest,
    PermissionResponse, StreamEvent, TimelineItem, TimelineRow,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, watch, Notify};

use crate::external::{Commands, ExternalProvider};
use crate::journal::Journal;
use crate::lane::{Lane, LaneConfig, Outcome};
use crate::notify::Notifier;
use crate::now_iso;
use crate::process::Registry;
use crate::provider::{Provider, ProviderInfo, Session, SessionConfig};
use crate::store::{Store, StoreError, AGENT_KEEP_MIN, AGENT_RETENTION_DAYS};

mod breaker;
pub use breaker::is_qoder_quota_failure;
mod external_agents;
mod gate;
mod handoff;
mod ids;
mod left;
mod one_workspace;
mod orch;
mod permissions;
pub(crate) mod pipeline;
mod provider_back;
mod provider_subagents;
mod resume;
mod rewind;
mod routing;
mod schedules;
mod search;
mod sessions;
mod shelf;
mod work;
mod workspaces;

pub use shelf::{ShelfItem, ShelfReport, ShelfRequest, SkippedItem};

pub use breaker::{parse_reset, Breaker, CapsConfig, QueueConfig, Trip, CALLER_LABEL};
pub use gate::{GateConfig, GateRequest, CONFIG_FILE};
pub use handoff::{
    carry_mode, CONTINUED_FROM_LABEL, CONTINUED_ON_LABEL, CONTINUED_PROVIDER_LABEL, HANDOFF_LABEL,
};
pub use ids::{ImportIds, NewId, StateId};
pub use left::{AgentEnd, LeftAgent, LeftQuery, LeftReport, LeftRow};
pub use one_workspace::{JoinReport, JoinedGroup, MovedCounts, SkippedGroup};
pub use orch::{Caller, DEPTH_LABEL, MAX_DEPTH, MCP_TOKEN_LABEL, ORIGIN_LABEL, PEERS_LABEL};
pub use permissions::{
    ApprovalCandidate, ApprovalsBridgeGuard, ApproveAllState, ExternalRequest, PermissionView,
    Resolution, EXPIRED_MESSAGE,
};
pub use pipeline::{
    AdoptTask, DeployRequest, LeaseRequest, MergeRequest, ReleaseRequest, StartTask, STALE_DAYS,
};
pub use provider_back::{Answer as ProviderAnswer, Subject as ProviderSubject, WatchSettings};
pub use provider_subagents::{Direction as SubagentDirection, SubagentTimeline};
pub use resume::{ResumeItem, ResumeOutcome, ResumeRequest, ALLOWED_LANES_HELP};
pub use rewind::{
    ForkOutcome, ForkRequest, RewindOutcome, RewindRequest, SwapOutcome, SwapRequest,
    SWAPPED_FROM_LABEL, SWAPPED_TO_LABEL,
};
pub use schedules::{owner_timezone, ScheduleInput, RUN_LABEL, SCHEDULE_LABEL};
pub use search::{PromptEntry, SearchMatch, SearchResult};
pub use work::{StartWork, WorkConfig, WorkList};
pub use workspaces::{metadata_provider, SWEEP_EVERY};

use crate::workspaces::{Registry as Workspaces, WsError};
use lucina_agents::workspace::WorkspaceRecord;

/// The most timeline rows one agent keeps in RAM (LA-C169, P1-11A). A resident agent holds
/// at most this many of the newest rows; past twice this many the oldest half is given back
/// (its durable copy is in `timelines/<id>.jsonl`), and an agent that is closed, archived or
/// brought back terminal by a restart holds none until [`Manager::timeline`] asks for it.
pub const MAX_RESIDENT_ROWS: usize = 500;

/// The hard cap on the rows [`Manager::timeline`] returns, whatever the caller asked for
/// (LA-C169, P1-11A): a client cannot make the daemon serialise a whole history.
pub const MAX_TIMELINE_RETURN: usize = 2000;

/// How long a scanned `~/.cache/lane/cooldowns` map is reused (LA-C169, P3): `GET
/// /providers` and `GET /capabilities` are polled, the directory is walked on disk.
const COOLDOWN_TTL: Duration = Duration::from_secs(5);

/// How often the maintenance sweeper runs (LA-C169, P1-11B), and how long it waits after
/// startup so the first sweep never competes with loading the agent table.
pub const MAINTENANCE_EVERY: Duration = Duration::from_secs(6 * 3600);
const MAINTENANCE_STARTUP_DELAY: Duration = Duration::from_secs(120);

/// Daemon-wide settings beyond the store, providers and lanes.
pub struct Options {
    /// Provider processes, to recognise callers that agents started.
    pub registry: Option<Registry>,
    pub notifier: Option<Notifier>,
    /// How long an agent's permission request waits for the owner.
    pub permission_ttl: Duration,
    pub gate: GateConfig,
    pub workspaces: crate::workspaces::Config,
    pub terminals: crate::terminals::Config,
    pub pipeline: crate::pipeline::Config,
    /// Installs on leased devices (the owner's iPhone).
    pub devices: crate::devices::Config,
    /// Work jobs run through `lane` (`LUCINA_AGENTD_LANE`).
    pub work: WorkConfig,
    /// The create caps (`LUCINA_AGENTD_MAX_AGENTS_PER_CALLER`, `LUCINA_AGENTD_MAX_CREATES_PER_MINUTE`,
    /// `LUCINA_AGENTD_MAX_AGENTS_HOST`); see [`breaker`].
    pub caps: CapsConfig,
    /// The bounded FIFO queue a `queue: true` create waits in, and the per-provider execution
    /// caps it drains against (`LUCINA_AGENTD_MAX_QUEUED_PER_CALLER`,
    /// `LUCINA_AGENTD_QWEN_MAX_CONCURRENT`, `LUCINA_AGENTD_QODER_MAX_CONCURRENT`); see [`breaker`].
    pub queue: QueueConfig,
    /// Where the provider breaker keeps its state (`<state>/provider-breaker.json`); `None`: memory only.
    pub breaker_file: Option<std::path::PathBuf>,
    /// Providers whose owner-started runs default to full access when no mode is named
    /// (`~/.config/lucina-agentd/config.toml` `full_access_providers`).
    pub full_access_providers: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            registry: None,
            notifier: None,
            permission_ttl: Duration::from_secs(3600),
            gate: GateConfig::default(),
            workspaces: crate::workspaces::Config::from_env(),
            terminals: crate::terminals::Config::default(),
            pipeline: crate::pipeline::Config::from_env(
                &std::env::temp_dir().join("lucina-agentd"),
            ),
            devices: crate::devices::Config::default(),
            work: WorkConfig::default(),
            caps: CapsConfig::from_env(),
            queue: QueueConfig::from_env(),
            breaker_file: None,
            full_access_providers: crate::config::ServiceConfig::default().full_access_providers,
        }
    }
}

/// Labels for Antigravity multi-account exhaustion state when no free account remains.
pub const ANTIGRAVITY_STATE_LABEL: &str = "lucina.antigravity-state";
pub const ANTIGRAVITY_EARLIEST_RESET_LABEL: &str = "lucina.antigravity-earliest-reset";

/// The Antigravity account bound to this agent (id and display label).
pub const ACCOUNT_ID_LABEL: &str = "lucina.account-id";
pub const ACCOUNT_LABEL_LABEL: &str = "lucina.account-label";

/// Label that links a child agent to its parent (Paseo `paseo.parent-agent-id`).
pub const PARENT_LABEL: &str = "lucina.parent-agent-id";

/// The owner started this run on one of his devices (set by the API from the caller's origin).
pub const STARTED_ON_DEVICE_LABEL: &str = "lucina.started-on-device";

/// The label that marks an agent accepted into the bounded FIFO queue but not yet started
/// (LA-C156): it holds a queue slot, not a run slot, until the dispatcher wakes it.
pub const QUEUED_LABEL: &str = "lucina.queued";
/// The 1-based position of a queued agent in the FIFO, refreshed as the queue drains.
pub const QUEUE_POSITION_LABEL: &str = "lucina.queue-position";

/// The agent label that opts into the Juno shell tool: `codecor.juno=bash` gives a
/// Claude agent the `juno_bash` tool (server `juno`, `lagent juno-mcp`; see
/// [`crate::juno_mcp`]). By default (owner decision 2026-11-08) juno tools are
/// allowed; in ask mode (`juno-decide.ask`, [`crate::juno_mcp::juno_ask_mode`]) the
/// agent must be in a mode that asks before each call, and every call shows the
/// owner an Allow/Deny card.
pub const JUNO_LABEL: &str = "codecor.juno";
pub const JUNO_LABEL_VALUE: &str = "bash";
/// The modes where Claude asks before an MCP tool call.
pub const JUNO_SAFE_MODES: &[&str] = &["default", "plan", "acceptEdits"];

/// Whether these labels opt into the Juno shell tool.
pub fn juno_tool(labels: &std::collections::BTreeMap<String, String>) -> bool {
    labels
        .get(JUNO_LABEL)
        .is_some_and(|v| v == JUNO_LABEL_VALUE)
}

/// The agent label that opts into the browser research tool: `lucina.browser=true` gives a
/// Qoder agent the `lucina-browser` MCP server (`lagent browser-mcp`, backed by LucinaNet on
/// tetris; see [`crate::browser_mcp`]).
pub const BROWSER_LABEL: &str = "lucina.browser";
pub const BROWSER_LABEL_VALUE: &str = "true";

/// Whether these labels opt into the browser research tool.
pub fn browser(labels: &std::collections::BTreeMap<String, String>) -> bool {
    labels
        .get(BROWSER_LABEL)
        .is_some_and(|v| v == BROWSER_LABEL_VALUE)
}

/// The agent label that opts into Lucina's own system tools (notes, calendar,
/// reminders, mail, computer, phone): `lucina.system=true` attaches
/// `lagent system-mcp`.
pub const SYSTEM_LABEL: &str = "lucina.system";
pub const SYSTEM_LABEL_VALUE: &str = "true";

/// Whether these labels opt into Lucina's system tools.
pub fn system(labels: &std::collections::BTreeMap<String, String>) -> bool {
    labels
        .get(SYSTEM_LABEL)
        .is_some_and(|v| v == SYSTEM_LABEL_VALUE)
        || labels.get("from").is_some_and(|v| v == "lucina")
}

/// Refuse the Juno shell tool unless the agent is a Claude agent; in ask mode
/// (the 2026-11-07 behaviour, on via `juno-decide.ask` / `JUNO_DECIDE_ASK=1`) it
/// must also be in a mode that asks before each call and its tool policy must
/// preapprove no `mcp__juno__*` tool. Allowed by default (owner decision 2026-11-08):
/// only the provider is checked.
pub fn check_juno_tool(
    provider_id: &str,
    mode: Option<&str>,
    tool_policy: Option<&Value>,
) -> Result<(), ManagerError> {
    check_juno_tool_with(
        provider_id,
        mode,
        tool_policy,
        crate::juno_mcp::juno_ask_mode(),
    )
}

fn check_juno_tool_with(
    provider_id: &str,
    mode: Option<&str>,
    tool_policy: Option<&Value>,
    ask_mode: bool,
) -> Result<(), ManagerError> {
    if provider_id != crate::providers::claude::ID {
        return Err(ManagerError::JunoToolRefused(format!(
            "provider {provider_id:?} is not claude"
        )));
    }
    if ask_mode {
        let mode = mode.unwrap_or("default");
        if !JUNO_SAFE_MODES.contains(&mode) {
            return Err(ManagerError::JunoToolRefused(format!(
                "mode {mode:?} does not ask before each call"
            )));
        }
        if let Some(tp) = tool_policy {
            let policy: lucina_agents::permission_gate::ToolPolicy =
                serde_json::from_value(tp.clone()).unwrap_or_default();
            let pre = policy.preapproved.iter().any(|g| {
                // `ToolPolicy` matches exact `mcp__<server>__<tool>` names, no wildcards.
                let name = format!("mcp__{}__{}", g.server, g.tool);
                name.starts_with("mcp__juno__") && policy.preapproves(&name)
            });
            if pre {
                return Err(ManagerError::JunoToolRefused(
                    "the tool policy preapproves a juno tool".into(),
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum ManagerError {
    #[error("No agent found matching: {0}")]
    NotFound(String),
    #[error("Agent id prefix {0} matches more than one agent")]
    Ambiguous(String),
    #[error("Unknown agent provider: {0}")]
    UnknownProvider(String),
    #[error("{0}")]
    Lifecycle(#[from] LifecycleError),
    #[error("{0}")]
    Provider(String),
    #[error("{0}")]
    Invalid(String),
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    PermissionNotFound(String),
    #[error("{0}")]
    AlreadyAnswered(String),
    #[error("{0}")]
    Expired(String),
    #[error("{0}")]
    Unconfirmed(String),
    #[error("{0}")]
    Workspace(#[from] WsError),
    /// The worktree guard refused the agent's workspace.
    #[error("{0}")]
    Guard(String),
    /// Only an external agent's owner device may do this.
    #[error("{0}")]
    NotOwner(String),
    #[error("{0}")]
    CommandNotFound(String),
    #[error(
        "no work job \"{0}\"; a run started with lane directly is read with `lane status {0}`"
    )]
    WorkNotFound(String),
    /// An id nobody issued (`lagent id show`, `lagent trace`).
    #[error("{0}")]
    IdNotFound(String),
    #[error("{0}")]
    CommandExpired(String),
    /// A subagent tried to start another agent (the depth limit).
    #[error("{0}")]
    DelegationDepth(String),
    /// An agent acted on an agent that is not its subagent.
    #[error("{0}")]
    NotYourAgent(String),
    #[error("{0}")]
    ScheduleNotFound(String),
    #[error("{0}")]
    ScheduleConflict(String),
    /// An MCP token or an agent changing a schedule it didn't create.
    #[error("{0}")]
    ScheduleForbidden(String),
    #[error("No provider subagent found matching: {0}")]
    SubagentNotFound(String),
    /// The provider can't rewind this way (Paseo `RewindCapabilityError`), or the agent
    /// isn't one a provider runs.
    #[error("{0}")]
    RewindUnsupported(String),
    /// The message to rewind to isn't a user message of the agent.
    #[error("{0}")]
    RewindTargetNotFound(String),
    /// A rewind of files the caller may not touch.
    #[error("{0}")]
    RewindForbidden(String),
    /// The fork boundary is gone or changed (Paseo's `fork_context` errors).
    #[error("{0}")]
    ForkBoundary(String),
    /// A rewind or a lane run holds the agent right now.
    #[error("{0}")]
    Busy(String),
    /// The owner's rule: Codex is not used on Lucina projects.
    #[error("{0}")]
    CodexNotAllowed(String),
    /// The Juno shell tool (`codecor.juno=bash`) needs a Claude agent in a mode that
    /// asks before each call, and no preapproved juno tool.
    #[error("The Juno shell tool needs a Claude agent in a mode that asks before each call ({0})")]
    JunoToolRefused(String),
    /// A create over a cap (HTTP 429).
    #[error("{0}")]
    TooManyAgents(String),
    /// The provider's breaker is tripped (HTTP 503).
    #[error("{0}")]
    ProviderUnavailable(String),
}

impl ManagerError {
    pub fn code(&self) -> &'static str {
        match self {
            ManagerError::NotFound(_) => "AGENT_NOT_FOUND",
            ManagerError::Ambiguous(_) => "AGENT_AMBIGUOUS",
            ManagerError::UnknownProvider(_) => "UNKNOWN_PROVIDER",
            ManagerError::Lifecycle(_) => "INVALID_STATE",
            ManagerError::Provider(_) => "PROVIDER_ERROR",
            ManagerError::Invalid(_) => "INVALID_REQUEST",
            ManagerError::Store(_) => "STORE_ERROR",
            ManagerError::Forbidden(_) => "PERMISSION_FORBIDDEN",
            ManagerError::PermissionNotFound(_) => "PERMISSION_NOT_FOUND",
            ManagerError::AlreadyAnswered(_) => "PERMISSION_ALREADY_ANSWERED",
            ManagerError::Expired(_) => "PERMISSION_EXPIRED",
            ManagerError::Unconfirmed(_) => "PERMISSION_RESPONSE_UNCONFIRMED",
            ManagerError::Workspace(WsError::NotFound(_)) => "WORKSPACE_NOT_FOUND",
            ManagerError::Workspace(WsError::Invalid(_)) => "WORKSPACE_INVALID",
            ManagerError::Workspace(WsError::Git(_)) => "WORKSPACE_GIT_FAILED",
            ManagerError::Workspace(WsError::Store(_)) => "STORE_ERROR",
            ManagerError::Guard(_) => "WORKSPACE_GUARD",
            ManagerError::NotOwner(_) => "NOT_OWNER",
            ManagerError::CommandNotFound(_) => "COMMAND_NOT_FOUND",
            ManagerError::CommandExpired(_) => "COMMAND_EXPIRED",
            ManagerError::DelegationDepth(_) => "DELEGATION_DEPTH",
            ManagerError::NotYourAgent(_) => "NOT_YOUR_AGENT",
            ManagerError::ScheduleNotFound(_) => "SCHEDULE_NOT_FOUND",
            ManagerError::ScheduleConflict(_) => "SCHEDULE_CONFLICT",
            ManagerError::ScheduleForbidden(_) => "SCHEDULE_FORBIDDEN",
            ManagerError::SubagentNotFound(_) => "PROVIDER_SUBAGENT_NOT_FOUND",
            ManagerError::RewindUnsupported(_) => "REWIND_UNSUPPORTED",
            ManagerError::RewindTargetNotFound(_) => "REWIND_TARGET_NOT_FOUND",
            ManagerError::RewindForbidden(_) => "REWIND_FORBIDDEN",
            ManagerError::ForkBoundary(_) => "FORK_BOUNDARY_UNAVAILABLE",
            ManagerError::Busy(_) => "AGENT_BUSY",
            ManagerError::CodexNotAllowed(_) => "CODEX_NOT_ALLOWED",
            ManagerError::JunoToolRefused(_) => "JUNO_TOOL_REFUSED",
            ManagerError::WorkNotFound(_) => "WORK_NOT_FOUND",
            ManagerError::IdNotFound(_) => "ID_NOT_FOUND",
            ManagerError::TooManyAgents(_) => "AGENT_LIMIT",
            ManagerError::ProviderUnavailable(_) => "PROVIDER_TRIPPED",
        }
    }
}

/// One message on the event bus (Paseo `agent_stream` / `agent_state`).
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum BusEvent {
    AgentStream {
        agent_id: String,
        event: Box<StreamEvent>,
        #[serde(skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        epoch: String,
        timestamp: String,
    },
    AgentState {
        agent: Box<AgentSnapshot>,
    },
    AgentDeleted {
        agent_id: String,
    },
    /// A provider subagent was created or changed, got a timeline item, or was removed
    /// (Paseo `agent.provider_subagents.update`).
    ProviderSubagent {
        event: Box<lucina_agents::subagent::SubagentUpdate>,
    },
    /// A rewind replaced the timeline (Paseo `agent.timeline.replacement`): clients drop
    /// what they hold for the agent and fetch it again under the new epoch.
    TimelineReplacement {
        agent_id: String,
        epoch: String,
    },
    /// Lucina only: a permission request (agent or external) was raised or changed.
    Permission {
        permission: Box<PermissionView>,
    },
    /// Lucina only: a workspace was created or changed (setup progress, title, archive).
    Workspace {
        workspace: Box<WorkspaceRecord>,
    },
    /// Lucina only: a command for an external agent's owner device. Streams send it
    /// to that device only.
    /// Lucina only: a terminal was created or changed (exit, title, size, activity, ports).
    Terminal {
        terminal: Box<crate::terminals::TerminalView>,
    },
    /// Lucina only: a terminal was killed and forgotten.
    TerminalRemoved {
        terminal_id: String,
        workspace_id: String,
    },
    /// Lucina only: a workspace's scripts changed (Paseo `script_status_update`).
    ScriptStatus {
        workspace_id: String,
        scripts: Vec<Value>,
    },
    /// Lucina only: an agent CLI in a terminal waits for input (Paseo `terminal_attention_required`).
    TerminalAttention {
        terminal_id: String,
        workspace_id: String,
        reason: String,
        title: String,
        body: String,
    },
    /// A provider that was out answered again, and what waited for it goes on (VS-C130).
    ProviderBack {
        provider: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
        out_since: String,
        back_since: String,
        out_for: i64,
        waiting: usize,
        resumed: usize,
    },
    AgentCommand {
        agent_id: String,
        command_id: String,
        command: CommandBody,
        created_at: String,
        expires_at: String,
        #[serde(skip_serializing)]
        device_id: String,
    },
}

impl BusEvent {
    /// Whether a stream opened by `device` (`None`: not a device) may see this event.
    pub fn visible_to(&self, device: Option<&str>) -> bool {
        match self {
            BusEvent::AgentCommand { device_id, .. } => device == Some(device_id.as_str()),
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRequest {
    /// `provider`, `provider/model`, `antigravity@<label>`, or `antigravity@<label>/<model>`.
    /// Empty or `auto`: the best agent that is free right now ([`crate::router`]).
    #[serde(default)]
    pub provider: String,
    /// Explicit provider account id or label (for `antigravity`; overrides `@<label>`).
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub cwd: String,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub labels: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub mode_id: Option<String>,
    #[serde(default)]
    pub thinking_option_id: Option<String>,
    #[serde(default)]
    pub feature_values: Map<String, Value>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Run through a lane category (`deep`, `routine`, `bulk`) with quota
    /// fall-through instead of one fixed provider.
    #[serde(default)]
    pub chain: Option<String>,
    /// What sort of work it is, for `auto` ([`crate::router::Kind`]); nothing means `build`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Paseo `toolPolicy` (`{preapproved: [{kind: "mcp", server, tool}]}`).
    #[serde(default)]
    pub tool_policy: Option<Value>,
    /// The finished-run gate's proof command (else `.lucina/agents.toml`).
    #[serde(default)]
    pub verify: Option<String>,
    #[serde(default)]
    pub verify_heavy: bool,
    /// Follow-up rounds after the gate refuses the run.
    #[serde(default)]
    pub auto_fix: u32,
    /// Run in this workspace (its cwd when `cwd` is empty).
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Like `lagent run`: if `workspace_id` is absent, ensure an explicit workspace for `cwd`
    /// (reusing an existing one, rolling back on refusal, serialized) instead of an auto-assigned
    /// one that confers no rights (TC-C107).
    #[serde(default)]
    pub create_workspace: bool,
    /// The owner allows this run in a main checkout or a stray worktree. Honoured only
    /// from the owner (the API clears it for other callers).
    #[serde(default)]
    pub allow_main_checkout: bool,
    /// The agent opts into the browser research tool (`lucina.browser=true`): a Qoder agent
    /// gets the `lucina-browser` MCP server (see [`crate::browser_mcp`]).
    #[serde(default)]
    pub browser: bool,
    /// How many times a queued agent's start may be retried on a transient error before it is
    /// marked `error` (clamped 0..=3).
    #[serde(default)]
    pub max_retries: u8,
    /// What a create over the caps does (LA-C156): `false` (the raw API, a fork, a schedule
    /// fire) refuses it with 429, `true` (`secretary-mcp`'s `agent_run`, a batch) waits in the
    /// bounded FIFO queue and starts when an execution slot frees.
    #[serde(default)]
    pub queue: bool,
    /// Hidden helper agents (title and branch generation); never from the API.
    #[serde(skip)]
    pub internal: bool,
    /// An agent another host runs (provider `secretary-code`); see [`crate::external`].
    #[serde(default)]
    pub external: bool,
    /// Where an external agent runs (`mac`).
    #[serde(default)]
    pub host: Option<String>,
    /// The device registering an external agent: set by the API from the caller, never
    /// from the body.
    #[serde(skip)]
    pub owner_device_id: Option<String>,
    /// A Claude session's agent (`manager/sessions.rs`); never from the API.
    #[serde(skip)]
    pub claude_session: bool,
    /// A fork's chat history, sent ahead of the first prompt (set by `fork`, never from
    /// the body).
    #[serde(skip)]
    pub seed_context: Option<String>,
    /// Who asked for the agent (the API's caller identity: `local`, `device:<id>`, `agent:<id>`):
    /// set by the create route, never from the body. Only a create carrying it is counted by the
    /// create caps (see [`breaker`]).
    #[serde(skip)]
    pub created_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ActiveTurnBehavior {
    Steer,
    #[default]
    Interrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    TurnStarted,
    Steered,
    OutOfBand,
    /// An external agent: the prompt is queued for its owner device.
    Queued,
}

/// Paseo `waitForFinish`'s result.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitResult {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    #[serde(rename = "final")]
    pub final_snapshot: AgentSnapshot,
}

struct Agent {
    record: AgentRecord,
    k: AgentState,
    session: Option<Arc<dyn Session>>,
    pending: Vec<PermissionRequest>,
    active_turn: Option<ActiveTurn>,
    /// The resident tail of the agent's timeline (LA-C169, P1-11A): at most
    /// [`MAX_RESIDENT_ROWS`] rows, never the whole history. The durable copy is
    /// `timelines/<id>.jsonl`; [`Manager::timeline`] hydrates what is not resident.
    rows: Vec<TimelineRow>,
    /// Whether [`Agent::rows`] holds the newest rows of the timeline. `false` for an agent
    /// brought back terminal by a restart, for one that was closed or archived (its rows
    /// were given back), and until [`Manager::hydrate`] reads them.
    rows_loaded: bool,
    /// The high-water mark of what the store has been given (LA-C169, P2-1): the highest
    /// `seq` written, so a row is handed to the store once, in order, and so a row appended
    /// while the timeline is not resident never reuses a sequence number. It moves with the
    /// take in [`Manager::take_owed`], under the agents lock.
    durable_seq: u64,
    capabilities: Capabilities,
    modes: Vec<AgentMode>,
    echoes_user_message: bool,
    /// A lane chain is still deciding (between attempts the agent may briefly be
    /// in error): `wait` keeps waiting.
    chain_active: bool,
    /// Where the current (not yet gated) run started.
    turn_base: Option<gate::Base>,
    /// `wait --gate` waits: a finished run is being checked, or its auto-fix
    /// follow-up is running.
    gate_pending: bool,
    /// The gate task is running (one per agent).
    gate_running: bool,
    /// A turn completed while the gate task ran: check again.
    gate_again: bool,
    /// The children the provider runs inside this agent, each with its own timeline.
    subagents: Vec<provider_subagents::Sub>,
    /// A rewind is changing the agent: no new turn starts until it is done.
    rewinding: bool,
    /// The agent failed and gave up its session (and its provider processes); a new
    /// prompt starts a new one.
    released: bool,
    /// Antigravity rate-limit retry or cross-account failover is in flight: `wait` keeps waiting
    /// and `release_if_errored` leaves the session alone until recovery finishes.
    antigravity_recovering: bool,
    /// Same-account temporary rate-limit retries already attempted on the current account (max 2).
    antigravity_rate_retries: u8,
    /// Antigravity account ids already tried during this run (at most once per account).
    antigravity_tried: Vec<String>,
}

/// Recovery action for a failed Antigravity turn.
enum AntigravityRecovery {
    RetrySame {
        account_label: String,
        retry_after: Duration,
        attempt: u8,
        reason: String,
    },
    Failover {
        from_label: String,
        until: chrono::DateTime<chrono::Utc>,
        tried: Vec<String>,
    },
}

impl Agent {
    fn next_seq(&self) -> u64 {
        self.rows
            .last()
            .map(|r| r.seq + 1)
            .unwrap_or(self.durable_seq + 1)
    }
}

/// An agent accepted into the bounded FIFO queue but not yet started (LA-C156): the dispatcher
/// wakes it when a run slot frees, starts its session and sends its prompt. `retries` counts the
/// transient start failures already spent on it, up to `max_retries`.
#[derive(Clone)]
struct QueuedAgent {
    id: String,
    provider: String,
    caller: Option<String>,
    config: SessionConfig,
    prompt: Option<String>,
    max_retries: u8,
    retries: u8,
}

/// The outcome of asking for a run slot at create time for a create that asked to wait
/// (LA-C156): start now — holding an in-flight reservation until the agent is in the table
/// (M2) — take a place in the bounded FIFO queue, or be refused because that queue is full.
enum SlotAcquire {
    Start(StartReservation),
    Queue,
    Full(String),
}

/// An in-flight execution reservation (LA-C156, M2): taken when the caps check passes and
/// held until the agent is in the table (or its start ends), so two concurrent `queue: true`
/// creates or drains cannot both take the last slot. The `(caller, provider)` entry leaves
/// [`Inner::inflight_starts`] on drop.
struct StartReservation {
    inner: Arc<Inner>,
    entry: Option<(String, String)>,
}

impl StartReservation {
    /// Give the reservation back (an early exit, before the agent is in the table).
    fn release(&mut self) {
        if let Some(entry) = self.entry.take() {
            let mut v = self
                .inner
                .inflight_starts
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(at) = v.iter().position(|e| *e == entry) {
                v.remove(at);
            }
        }
    }
}

impl Drop for StartReservation {
    fn drop(&mut self) {
        self.release();
    }
}

struct Inner {
    store: Arc<Store>,
    providers: HashMap<String, Arc<dyn Provider>>,
    lanes: LaneConfig,
    agents: Mutex<HashMap<String, Agent>>,
    /// The bounded FIFO of agents waiting for a run slot (LA-C156).
    queue: Mutex<VecDeque<QueuedAgent>>,
    /// The `(caller, provider)` of every start whose caps check passed but whose agent is not
    /// executing in the table yet (M2). Claimed and counted atomically by
    /// [`Manager::try_reserve_start`].
    inflight_starts: Mutex<Vec<(String, String)>>,
    /// Notified whenever a run slot may have freed, so the dispatcher drains the queue.
    queue_wake: Notify,
    bus: Journal,
    commands: Arc<Commands>,
    /// Set at shutdown: open streams end, so the server's graceful drain does not wait on them.
    closing: watch::Sender<bool>,
    generation: watch::Sender<u64>,
    book: Mutex<HashMap<String, permissions::Entry>>,
    approve_all: permissions::ApproveAllSwitch,
    /// Number of active approvals bridge tasks attached to this manager.
    approvals_bridge_active: AtomicUsize,
    options: Options,
    workspaces: Workspaces,
    terminals: crate::terminals::Hub,
    /// Schedules, subagents and agent messages (phase 6).
    orch: orch::Orch,
    pipeline: crate::pipeline::Pipeline,
    devices: crate::devices::Devices,
    work: work::Work,
    /// The identifiers of runs, changes, versions and findings.
    ids: ids::Ids,
    /// Providers whose last turn failed on authentication or a quota ([`breaker`]).
    breaker: Breaker,
    left_cache: left::Cache,
    caps: breaker::Caps,
    /// The lane cooldowns as last scanned, with a [`COOLDOWN_TTL`] lifetime (LA-C169, P3).
    cooldowns: Mutex<CooldownCache>,
}

/// A scanned lane cooldown map and when it was scanned.
#[derive(Default)]
struct CooldownCache {
    map: std::collections::BTreeMap<String, Cooldown>,
    scanned: Option<Instant>,
}

#[derive(Clone)]
pub struct Manager {
    inner: Arc<Inner>,
}

fn split_provider(spec: &str, model: Option<String>) -> (String, Option<String>) {
    let (base, embedded_model) = match spec.split_once('/') {
        Some((p, m)) if !m.is_empty() => (p, Some(m.to_string())),
        _ => (spec, None),
    };
    let provider = match base.strip_prefix("antigravity@") {
        Some(_) => crate::providers::antigravity::ID.to_string(),
        None => base.to_string(),
    };
    (provider, model.or(embedded_model))
}

/// Splits `spec` into `(provider_id, model, account)`. Supports `antigravity@<label>` (including
/// labels that contain `@`, such as email addresses) and `antigravity@<label>/<model>`, as well as
/// an explicit `account` field.
pub(crate) fn split_provider_with_account(
    spec: &str,
    model: Option<String>,
    account: Option<String>,
) -> Result<(String, Option<String>, Option<String>), ManagerError> {
    let (base, embedded_model) = match spec.split_once('/') {
        Some((p, m)) if !m.is_empty() => (p, Some(m.to_string())),
        _ => (spec, None),
    };
    let explicit = account
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(after) = base.strip_prefix("antigravity@") {
        let embedded = after.trim();
        if embedded.is_empty() {
            return Err(ManagerError::Invalid(
                "Antigravity account name after `@` cannot be empty".into(),
            ));
        }
        return Ok((
            crate::providers::antigravity::ID.to_string(),
            model.or(embedded_model),
            explicit.or_else(|| Some(embedded.to_string())),
        ));
    }
    if base != crate::providers::antigravity::ID && explicit.is_some() {
        return Err(ManagerError::Invalid(format!(
            "`account` is only supported for provider `antigravity`, not `{base}`"
        )));
    }
    Ok((base.to_string(), model.or(embedded_model), explicit))
}

/// The installed binary of a provider id, when agentd can name one (for `GET /capabilities`).
fn executable_for(id: &str) -> Option<PathBuf> {
    use crate::process::resolve_program;
    let home = |rel: &str| {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(rel))
            .filter(|p| p.is_file())
    };
    let found = |name: &str| resolve_program(name).or_else(|| home(&format!(".local/bin/{name}")));
    match id {
        "qoder" => crate::providers::qoder::find_bin(),
        "codex" => found("codex"),
        "claude" => found("claude"),
        "opencode" => found("opencode"),
        "cursor" => found("cursor-agent"),
        "copilot" => found("copilot"),
        "pi" => found("pi"),
        _ => None,
    }
}

/// One lane's hold, read from `<dir>/<lane>.json` of [`crate::lane::cooldown_dirs`].
#[derive(Debug, Clone, Default)]
struct Cooldown {
    cooling: bool,
    quota: bool,
    until: Option<String>,
    reason: Option<String>,
    /// Somebody set it, or it waits for somebody: nothing here ends it or asks about it.
    by_hand: bool,
}

/// The holds of `lane` on disk. A file agentd cannot read is skipped.
fn lane_cooldowns() -> std::collections::BTreeMap<String, Cooldown> {
    let mut out = std::collections::BTreeMap::new();
    for dir in crate::lane::cooldown_dirs() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            read_cooldowns(entries, &mut out);
        }
    }
    out
}

fn read_cooldowns(
    entries: std::fs::ReadDir,
    out: &mut std::collections::BTreeMap<String, Cooldown>,
) {
    for e in entries.flatten() {
        let path = e.path();
        let Some(name) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let until = v
            .get("until")
            .or_else(|| v.get("cooldownUntil"))
            .or_else(|| v.get("expiresAt"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let reason = v.get("reason").and_then(Value::as_str).map(str::to_string);
        let quota = v.get("quota").and_then(Value::as_bool).unwrap_or_else(|| {
            reason
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case("quota"))
        });
        // Cooling while the file names a future reset, or when it carries no time and lane's
        // own marker says so.
        let cooling = until.is_some() || v.get("cooling").and_then(Value::as_bool).unwrap_or(true);
        let by_hand = v["manual"] == true
            || reason
                .as_deref()
                .is_some_and(|r| r.starts_with("set by hand"));
        out.insert(
            name,
            Cooldown {
                cooling,
                quota,
                until,
                reason,
                by_hand,
            },
        );
    }
}

/// The shared cargo target agentd hands an agent working in a worktree of a Rust repo:
/// `CARGO_TARGET_DIR` and, with the same path, `LUCINA_AGENT_SHARED_TARGET` (so `scripts/check-fast`
/// can tell the shared target from one the agent chose). Nothing when the repo has no root
/// `Cargo.toml` or the request set its own `CARGO_TARGET_DIR`. The merge gate's `-landing`
/// target keeps only the `CARGO_TARGET_DIR` push, never the marker.
fn shared_target_env(
    root: &std::path::Path,
    request_sets_target: bool,
    home: &str,
) -> Vec<(String, String)> {
    if !root.join("Cargo.toml").is_file() || request_sets_target {
        return Vec::new();
    }
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let path = format!("{home}/.cache/cargo-target/{name}");
    let mut out = vec![("CARGO_TARGET_DIR".to_string(), path.clone())];
    if !name.ends_with("-landing") {
        out.push(("LUCINA_AGENT_SHARED_TARGET".to_string(), path));
    }
    out
}

/// Whether `created_by` belongs to the owner (`local`, signed-in owner devices) or an internal
/// pipeline path (`None`: jobs, chains, owner schedules, quota continuations).
pub(crate) fn is_owner_or_pipeline_caller(created_by: Option<&str>) -> bool {
    match created_by {
        None => true,
        Some("local") => true,
        Some(s) => s == "device" || s.starts_with("device:"),
    }
}

/// The mode a run gets when nobody named one (VS-C119): the full-access mode of `provider_id` when
/// that provider is listed in `full_access_providers` **and** `created_by` is the owner or an
/// internal pipeline path ([`is_owner_or_pipeline_caller`]). Nothing — the provider's own default
/// mode — for an unlisted provider (`claude`, `codex`), for a provider that takes full access
/// through its environment (`lucinacode`), for a provider left out of the list, and for any other
/// caller (`agent:x`, `mcp:x`, `service:lucina`, `unknown`). One rule decides the mode of a run
/// everywhere: [`Manager::create`] and [`Manager::switch_lane`] both ask this and neither picks a
/// mode of its own. A run this daemon does not execute itself — a hidden helper agent, an agent
/// another host runs — is never asked about, so it keeps the provider's default there too.
pub(crate) fn full_access_mode_for_created_by(
    provider_id: &str,
    full_access_providers: &[String],
    created_by: Option<&str>,
) -> Option<&'static str> {
    if !is_owner_or_pipeline_caller(created_by) {
        return None;
    }
    crate::config::full_access_mode_for(provider_id, full_access_providers)
}

fn session_config(record: &AgentRecord, env: Vec<(String, String)>) -> SessionConfig {
    SessionConfig {
        cwd: record.cwd.clone(),
        model: record.config.model.clone(),
        mode_id: record
            .config
            .mode_id
            .clone()
            .or_else(|| record.last_mode_id.clone()),
        thinking_option_id: record.config.thinking_option_id.clone(),
        feature_values: record.config.feature_values.clone().unwrap_or_default(),
        env,
        agent_id: Some(record.id.clone()),
        owner_device_id: record.owner_device_id.clone(),
        juno_tool: juno_tool(&record.labels),
        browser: browser(&record.labels),
        system: system(&record.labels),
        remote: None,
        account: record.labels.get(ACCOUNT_ID_LABEL).cloned(),
        has_initial_prompt: false,
        exclude_accounts: Vec::new(),
    }
}

/// Copies the bound account id and label from a provider session's persistence metadata onto the
/// agent's labels so `lagent ls` and quota failover know which account owns the session.
fn sync_account_labels(agent: &mut Agent, session: &dyn Session) {
    let persistence = session.persistence();
    let Some(meta) = persistence.metadata.as_ref() else {
        return;
    };
    if let Some(id) = meta
        .get(crate::providers::antigravity::META_ACCOUNT_ID)
        .and_then(Value::as_str)
    {
        agent
            .record
            .labels
            .insert(ACCOUNT_ID_LABEL.into(), id.to_string());
    }
    if let Some(label) = meta
        .get(crate::providers::antigravity::META_ACCOUNT_LABEL)
        .and_then(Value::as_str)
    {
        agent
            .record
            .labels
            .insert(ACCOUNT_LABEL_LABEL.into(), label.to_string());
    }
}

impl Manager {
    /// Resolve `host` for an interactive create: the coordinator is local, a table
    /// worker is remote, anything else is refused with the names that would work.
    fn resolve_run_host(
        &self,
        asked: Option<&str>,
    ) -> Result<(String, Option<crate::hosts::Host>), ManagerError> {
        let table = &self.work().hosts;
        let name = asked
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| table.coordinator());
        let name = name.to_string();
        match table.resolve(&name).map_err(ManagerError::Invalid)? {
            crate::hosts::Target::Local => Ok((table.coordinator().to_string(), None)),
            crate::hosts::Target::Remote(h) => {
                if self.work().cfg.ssh.is_none() {
                    return Err(ManagerError::Invalid(format!(
                        "cannot run on {}: no ssh on this host",
                        h.name
                    )));
                }
                Ok((h.name.clone(), Some(h)))
            }
        }
    }

    fn remote_of(&self, record: &AgentRecord) -> Option<crate::hosts::Host> {
        if record.external {
            return None;
        }
        let name = record.host.as_deref()?;
        match self.work().hosts.resolve(name) {
            Ok(crate::hosts::Target::Remote(h)) => Some(h),
            _ => None,
        }
    }
}

impl Manager {
    /// Open the store and bring every stored agent back as `closed` (Paseo's
    /// loader; lifecycle `RestartRepair`).
    pub fn open(
        store: Store,
        providers: Vec<Arc<dyn Provider>>,
        lanes: LaneConfig,
    ) -> Result<Self, ManagerError> {
        Self::open_with(store, providers, lanes, Options::default())
    }

    pub fn open_with(
        store: Store,
        providers: Vec<Arc<dyn Provider>>,
        lanes: LaneConfig,
        options: Options,
    ) -> Result<Self, ManagerError> {
        let mut providers: HashMap<String, Arc<dyn Provider>> =
            providers.into_iter().map(|p| (p.info().id, p)).collect();
        let bus = Journal::new();
        let (generation, _) = watch::channel(0);
        let store = Arc::new(store);
        let commands = Arc::new(Commands::new(store.clone(), bus.clone()));
        providers.insert(
            ext::PROVIDER.to_string(),
            Arc::new(ExternalProvider::new(commands.clone())),
        );
        providers.insert(
            ext::SESSION_PROVIDER.to_string(),
            Arc::new(ExternalProvider::claude_sessions(commands.clone())),
        );
        let term_bus = bus.clone();
        let terminals = crate::terminals::Hub::new(
            options.terminals.clone(),
            options.registry.clone(),
            Arc::new(move |e| {
                use crate::terminals::HubEvent;
                let _ = term_bus.send(match e {
                    HubEvent::Terminal(terminal) => BusEvent::Terminal { terminal },
                    HubEvent::Removed {
                        terminal_id,
                        workspace_id,
                    } => BusEvent::TerminalRemoved {
                        terminal_id,
                        workspace_id,
                    },
                    HubEvent::Scripts {
                        workspace_id,
                        scripts,
                    } => BusEvent::ScriptStatus {
                        workspace_id,
                        scripts,
                    },
                    HubEvent::Attention {
                        terminal_id,
                        workspace_id,
                        reason,
                        title,
                        body,
                    } => BusEvent::TerminalAttention {
                        terminal_id,
                        workspace_id,
                        reason,
                        title,
                        body,
                    },
                });
            }),
        );
        let ws_bus = bus.clone();
        let auto_terms = terminals.clone();
        let setup_seen: Mutex<HashMap<String, Option<String>>> = Mutex::new(HashMap::new());
        let publish: crate::workspaces::Publish = Arc::new(move |w: &WorkspaceRecord| {
            let _ = ws_bus.send(BusEvent::Workspace {
                workspace: Box::new(w.clone()),
            });
            // paseo.json `worktree.terminals` open once setup ends in this run (not on
            // later updates, nor for workspaces loaded at start).
            let now = w.setup.as_ref().map(|x| x.status.clone());
            let before = setup_seen
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(w.workspace_id.clone(), now.clone());
            let finished = matches!(now.as_deref(), Some("completed" | "none"));
            let was_pending = match &before {
                Some(None) => true,
                Some(Some(s)) => matches!(s.as_str(), "running" | "pending"),
                None => false,
            };
            if finished && was_pending && w.archived_at.is_none() && w.untrusted_source.is_none() {
                auto_terms.open_configured(&w.workspace_id, std::path::Path::new(&w.cwd));
            }
        });
        let workspaces = Workspaces::open(store.clone(), options.workspaces.clone(), publish)?;
        let orch = orch::Orch::open(&store)?;
        let pipeline = crate::pipeline::Pipeline::open(store.clone(), options.pipeline.clone())?;
        let devices = crate::devices::Devices::open(options.devices.clone());
        let work = work::Work::open(options.work.clone());
        let ids = ids::Ids::open(&options.work.dir);
        let breaker = Breaker::open(options.breaker_file.clone());
        let approve_all =
            permissions::ApproveAllSwitch::open(store.dir().join(permissions::APPROVE_ALL_FILE));
        let manager = Manager {
            inner: Arc::new(Inner {
                workspaces,
                terminals,
                orch,
                pipeline,
                devices,
                work,
                ids,
                breaker,
                left_cache: left::Cache::open(Some(store.dir().join(left::CACHE_FILE))),
                caps: Default::default(),
                queue: Mutex::new(VecDeque::new()),
                inflight_starts: Mutex::new(Vec::new()),
                queue_wake: Notify::new(),
                store,
                providers,
                lanes,
                agents: Mutex::new(HashMap::new()),
                bus,
                commands,
                closing: watch::channel(false).0,
                generation,
                book: Mutex::new(HashMap::new()),
                approve_all,
                approvals_bridge_active: AtomicUsize::new(0),
                cooldowns: Mutex::new(CooldownCache::default()),
                options,
            }),
        };
        for mut record in manager.inner.store.load_all()? {
            let k = AgentState {
                status: record.last_status,
                archived: record.archived_at.is_some(),
                deleted: false,
                pending_permissions: 0,
                // A Claude session pausing is nothing to push: it has its own window.
                internal: record.internal || ext::is_session(&record.provider),
                requires_attention: record.requires_attention,
                attention_reason: record.attention_reason,
            };
            let t = lifecycle::step(&k, Event::RestartRepair)?;
            // LA-C169, P1-11A: no timeline is read into RAM at startup. `RestartRepair` brings
            // every stored agent back `closed`, and a closed agent keeps its history on disk
            // until something asks for it ([`Manager::hydrate`]). What is read is the last
            // sequence number, so a row appended to an agent whose history is not resident never
            // reuses one.
            let mut durable_seq = manager
                .inner
                .store
                .load_rows_tail(&record.id, 1)?
                .iter()
                .map(|r| r.seq)
                .max()
                .unwrap_or(0);
            if t.effects.contains(&Effect::RecordInterrupted) && !ext::is_session(&record.provider)
            {
                let row = TimelineRow {
                    seq: durable_seq + 1,
                    timestamp: now_iso(),
                    item: TimelineItem::Notification {
                        level: lucina_agents::timeline::NotificationLevel::Warning,
                        message: "The agent daemon restarted; this run was interrupted.".into(),
                    },
                    turn_id: None,
                };
                manager.inner.store.append_row(&record.id, &row)?;
                durable_seq = row.seq;
            }
            record.last_status = t.next.status;
            manager.inner.store.save(&record)?;
            let info = manager
                .inner
                .providers
                .get(&record.provider)
                .map(|p| p.info());
            let agent = Agent {
                subagents: manager.load_subagents(&record.id),
                capabilities: Capabilities::stored(),
                modes: info.as_ref().map(|i| i.modes.clone()).unwrap_or_default(),
                echoes_user_message: info.as_ref().is_some_and(|i| i.echoes_user_message),
                chain_active: false,
                record,
                k: t.next,
                session: None,
                pending: Vec::new(),
                active_turn: None,
                rows: Vec::new(),
                rows_loaded: false,
                durable_seq,
                turn_base: None,
                gate_pending: false,
                gate_running: false,
                gate_again: false,
                rewinding: false,
                released: false,
                antigravity_recovering: false,
                antigravity_rate_retries: 0,
                antigravity_tried: Vec::new(),
            };
            manager.lock().insert(agent.record.id.clone(), agent);
        }
        // The queue dispatcher (LA-C156): drains the bounded FIFO when a run slot frees. Started
        // only when a runtime is present, so a synchronous `Manager::open` in a test does not panic.
        if tokio::runtime::Handle::try_current().is_ok() {
            let dispatcher = manager.clone();
            tokio::spawn(async move { dispatcher.run_queue_dispatcher().await });
        }
        Ok(manager)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Agent>> {
        self.inner.agents.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The numbered event bus (`GET /stream`).
    pub fn journal(&self) -> &Journal {
        &self.inner.bus
    }

    /// Ends every open stream (shutdown).
    pub fn close_streams(&self) {
        self.inner.closing.send_replace(true);
    }

    /// Becomes `true` at shutdown.
    pub fn closing(&self) -> watch::Receiver<bool> {
        self.inner.closing.subscribe()
    }

    /// The registered Antigravity provider, when `agy` is installed or registered in a test.
    pub(crate) fn antigravity_provider(&self) -> Option<Arc<dyn Provider>> {
        self.inner
            .providers
            .get(crate::providers::antigravity::ID)
            .cloned()
    }

    /// Running Antigravity agents grouped by bound account id (for `GET /providers/antigravity/accounts`).
    pub fn antigravity_running_agents(
        &self,
    ) -> HashMap<String, Vec<crate::providers::antigravity::RunningAgentRef>> {
        let mut by_account: HashMap<String, Vec<crate::providers::antigravity::RunningAgentRef>> =
            HashMap::new();
        let agents = self.lock();
        for a in agents.values() {
            if a.record.provider != crate::providers::antigravity::ID
                || a.record.internal
                || a.record.archived_at.is_some()
                || !matches!(a.k.status, AgentStatus::Running | AgentStatus::Initializing)
            {
                continue;
            }
            let acc_id = a
                .record
                .labels
                .get(ACCOUNT_ID_LABEL)
                .cloned()
                .or_else(|| {
                    a.record
                        .persistence
                        .as_ref()
                        .and_then(|p| p.metadata.as_ref())
                        .and_then(|m| m.get(crate::providers::antigravity::META_ACCOUNT_ID))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "default".to_string());
            by_account.entry(acc_id).or_default().push(
                crate::providers::antigravity::RunningAgentRef {
                    id: a.record.id.clone(),
                    title: a.record.title.clone(),
                },
            );
        }
        by_account
    }

    /// Full Antigravity accounts view combining the provider's live pool state, usage cache,
    /// per-account models, and live running agent references.
    pub fn antigravity_accounts_view(
        &self,
    ) -> Result<
        crate::providers::antigravity::AccountsView,
        crate::providers::antigravity::AccountError,
    > {
        let running_agents = self.antigravity_running_agents();
        if let Some(p) = self.antigravity_provider() {
            if let Some(agy) = p.antigravity() {
                let fallback = agy.fallback_account_models();
                return agy
                    .pool()
                    .list_view_with_agents(true, &running_agents, &fallback);
            }
        }
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let pool = crate::providers::antigravity::AccountPool::new(
            home,
            false,
            crate::providers::antigravity::AntigravityConfig::from_env(),
            crate::providers::antigravity::system_clock(),
        );
        pool.list_view_with_agents(
            crate::providers::antigravity::find_bin().is_some(),
            &running_agents,
            &[],
        )
    }

    /// Refreshes Antigravity account usage on demand (one account at a time, 25 s cap, skipped
    /// while a sign-in is open) and returns the updated accounts view.
    pub async fn refresh_antigravity_accounts(
        &self,
    ) -> Result<
        crate::providers::antigravity::AccountsView,
        crate::providers::antigravity::AccountError,
    > {
        if let Some(p) = self.antigravity_provider() {
            if let Some(agy) = p.antigravity() {
                agy.pool().poll_all_accounts(&agy.bin, true).await;
            }
        }
        self.antigravity_accounts_view()
    }

    /// Starts the background Antigravity usage poller: runs once at daemon start, then checks
    /// every minute to poll active accounts every 15 minutes and idle accounts every 6 hours.
    pub fn spawn_antigravity_poller(&self) {
        let Some(p) = self.antigravity_provider() else {
            return;
        };
        let Some(agy) = p.antigravity() else {
            return;
        };
        let pool = agy.pool().clone();
        let bin = agy.bin.clone();
        let mut closing = self.closing();
        tokio::spawn(async move {
            pool.poll_all_accounts(&bin, true).await;
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            tick.tick().await;
            loop {
                tokio::select! {
                    _ = closing.changed() => {
                        if *closing.borrow() {
                            break;
                        }
                    }
                    _ = tick.tick() => {
                        pool.poll_all_accounts(&bin, false).await;
                    }
                }
            }
        });
    }

    pub fn providers(&self) -> Vec<ProviderInfo> {
        // Nobody can start a Claude session from here.
        let mut v: Vec<ProviderInfo> = self
            .inner
            .providers
            .values()
            .map(|p| p.info())
            .filter(|i| !ext::is_session(&i.id))
            .collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    /// How many live spawned agents run a provider turn right now (for `GET /capabilities`):
    /// the same predicate `create` admits a queue against, so "busy" agrees with admission
    /// (LA-C156, N4).
    fn active_on(&self, provider: &str) -> usize {
        self.lock()
            .values()
            .filter(|a| breaker::is_executing(a) && a.record.provider == provider)
            .count()
    }

    // -----------------------------------------------------------------------
    // Bounded FIFO queue (LA-C156)
    // -----------------------------------------------------------------------

    /// The agents that really wait in the queue. The queue lives in memory: an agent that only carries the
    /// label was waiting before a restart, and nobody starts it any more (VESTA-150).
    fn queued_ids(&self) -> std::collections::BTreeSet<String> {
        let q = self.inner.queue.lock().unwrap_or_else(|p| p.into_inner());
        q.iter().map(|e| e.id.clone()).collect()
    }

    /// Wake the queue dispatcher: a run slot may have freed.
    fn wake_queue(&self) {
        self.inner.queue_wake.notify_one();
    }

    /// The dispatcher loop: on every wake, drain what the caps allow, front first.
    async fn run_queue_dispatcher(&self) {
        loop {
            self.inner.queue_wake.notified().await;
            self.drain_queue().await;
        }
    }

    /// How many agents execute right now for `caller` on `provider`: `caller`'s, the host total,
    /// and how many on `provider`. A queued agent never took an execution slot, and one whose
    /// turn ended has given it back. In-flight reservations (M2) are *not* counted here —
    /// [`Manager::try_reserve_start`] adds them atomically. Locks only the agents table
    /// (LA-C156).
    fn executing_counts(&self, caller: &str, provider: &str) -> (usize, usize, usize) {
        let agents = self.lock();
        let mut mine = 0;
        let mut host = 0;
        let mut on_provider = 0;
        for a in agents.values().filter(|a| breaker::is_executing(a)) {
            host += 1;
            if a.record.provider == provider {
                on_provider += 1;
            }
            if a.record
                .labels
                .get(CALLER_LABEL)
                .is_some_and(|c| c == caller)
            {
                mine += 1;
            }
        }
        (mine, host, on_provider)
    }

    /// Check the caps for `caller` on `provider` and, when an execution slot is free, claim it
    /// atomically with an in-flight reservation (M2): the check and the claim happen under one
    /// reservation lock, so two concurrent creates or drains can never both take the last slot and
    /// overrun the cap. A reservation is a start about to happen, so the total it claims must not
    /// exceed the cap (`<=`): filling the last slot exactly is allowed. A cap of `0` means no
    /// limit. Locks the agents table, then the reservation map — never both at once (LA-C156).
    fn try_reserve_start(
        &self,
        caller: &str,
        provider: &str,
        account: Option<&str>,
    ) -> Option<StartReservation> {
        let caps = self.inner.options.caps;
        let queue = self.inner.options.queue;
        // The executing counts now (agents lock taken and dropped above, before the reservation
        // lock, so the two are never held at once).
        let (e_mine, e_host, e_provider) = self.executing_counts(caller, provider);
        let entry = (caller.to_string(), provider.to_string());
        let mut v = self
            .inner
            .inflight_starts
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        // The reservations already in flight, counted exactly as executing agents are.
        let (mut i_mine, mut i_host, mut i_provider) = (0, 0, 0);
        for (c, p) in v.iter() {
            i_host += 1;
            if p == provider {
                i_provider += 1;
            }
            if !caller.is_empty() && c == caller {
                i_mine += 1;
            }
        }
        // This reservation counts against all three dimensions.
        let mine = e_mine + i_mine + 1;
        let host = e_host + i_host + 1;
        let on_provider = e_provider + i_provider + 1;
        let provider_ok = if provider == crate::providers::antigravity::ID {
            match self
                .antigravity_provider()
                .and_then(|p| p.antigravity().map(|a| a.pool().free_slots(account)))
            {
                Some(free) => free > i_provider,
                None => true,
            }
        } else {
            let provider_cap = match provider {
                "lucinacode" => queue.qwen_max_concurrent,
                "qoder" => queue.qoder_max_concurrent,
                _ => 0,
            };
            provider_cap == 0 || on_provider <= provider_cap
        };
        let caller_ok = caller.is_empty() || caps.per_caller == 0 || mine <= caps.per_caller;
        let fits = caller_ok && (caps.host == 0 || host <= caps.host) && provider_ok;
        if !fits {
            return None;
        }
        v.push(entry.clone());
        Some(StartReservation {
            inner: self.inner.clone(),
            entry: Some(entry),
        })
    }

    /// What a create that asked to wait (`queue: true`) does with `caller`'s caps (LA-C156): it
    /// starts when an execution slot is free — the per-minute burst cap does not apply to a
    /// batch, which is bounded by `max_queued_per_caller` and by the caller's own budget — and
    /// otherwise takes the next place in the queue, unless that queue is full too.
    fn acquire_slot(&self, caller: &str, provider: &str, account: Option<&str>) -> SlotAcquire {
        if let Some(reservation) = self.try_reserve_start(caller, provider, account) {
            return SlotAcquire::Start(reservation);
        }
        let queue = self.inner.options.queue;
        let caller_queued = {
            let q = self.inner.queue.lock().unwrap_or_else(|p| p.into_inner());
            q.iter()
                .filter(|qa| qa.caller.as_deref().unwrap_or("") == caller)
                .count()
        };
        if queue.max_queued_per_caller == 0 || caller_queued >= queue.max_queued_per_caller {
            return SlotAcquire::Full(format!(
                "Agent create refused: caller {caller} is at its caps and already has {caller_queued} agents queued (queue cap {}, LUCINA_AGENTD_MAX_QUEUED_PER_CALLER). Wait for one to start.",
                queue.max_queued_per_caller
            ));
        }
        SlotAcquire::Queue
    }

    /// Drain the queue: start what a free run slot admits, earliest first, refreshing the
    /// positions of what is left. The queue's lock and the agents' lock are never held at once
    /// (LA-C156): the waiting agents are copied out, then each one's slot is reserved (M2) and
    /// it is taken out of the queue. Each start runs in its own task, so one slow provider does
    /// not serialize the queue behind it (M3); the reservation keeps a concurrent drain from
    /// starting more agents than the caps allow.
    async fn drain_queue(&self) {
        loop {
            let waiting: Vec<QueuedAgent> = {
                let q = self.inner.queue.lock().unwrap_or_else(|p| p.into_inner());
                q.iter().cloned().collect()
            };
            // Not only the front: a Qwen task waiting on Qwen's single slot must not hold up
            // the Qoder task behind it.
            let Some((next, reservation)) = waiting.into_iter().find_map(|qa| {
                // The reservation (M2) and the take are one step: whoever reserves first owns
                // the start, and a slot that is gone by then is skipped, not retried in a loop.
                let reservation = self.try_reserve_start(
                    qa.caller.as_deref().unwrap_or(""),
                    &qa.provider,
                    qa.config.account.as_deref(),
                )?;
                // It left the queue meanwhile (stopped, archived or deleted while it waited);
                // the reservation goes back with it.
                let next = self.take_queued(&qa.id)?;
                Some((next, reservation))
            }) else {
                return;
            };
            self.refresh_positions();
            let manager = self.clone();
            tokio::spawn(async move {
                manager.start_queued(next, reservation).await;
            });
        }
    }

    /// Take one waiting agent out of the queue by id; `None` when it left before this call.
    fn take_queued(&self, id: &str) -> Option<QueuedAgent> {
        let mut q = self.inner.queue.lock().unwrap_or_else(|p| p.into_inner());
        let at = q.iter().position(|qa| qa.id == id)?;
        q.remove(at)
    }

    /// Rewrite the `lucina.queue-position` label of every queued agent, front first.
    fn refresh_positions(&self) {
        let q = self.inner.queue.lock().unwrap_or_else(|p| p.into_inner());
        let ids: Vec<(String, usize)> = q
            .iter()
            .enumerate()
            .map(|(i, qa)| (qa.id.clone(), i + 1))
            .collect();
        drop(q);
        let mut agents = self.lock();
        for (id, pos) in ids {
            if let Some(agent) = agents.get_mut(&id) {
                agent
                    .record
                    .labels
                    .insert(QUEUE_POSITION_LABEL.into(), pos.to_string());
                self.persist(agent);
            }
        }
    }

    /// Start one queued agent: activate its session, and isolate a start failure to this agent
    /// (retrying a transient one up to `max_retries`, else leaving it `error`). An agent stopped,
    /// archived or deleted while queued is left closed. The queued labels stay until it starts, so
    /// a queued agent never counts against the run caps (LA-C156). The in-flight reservation (M2)
    /// is held until the activate ends, and the activate is bounded (M3): a hung provider
    /// handshake reads as the transient failure it is, not as a queue that never drains.
    async fn start_queued(&self, qa: QueuedAgent, reservation: StartReservation) {
        let gone = {
            let agents = self.lock();
            match agents.get(&qa.id) {
                None => true,
                Some(a) => a.record.archived_at.is_some() || a.k.deleted,
            }
        };
        if gone {
            return;
        }
        let result = tokio::time::timeout(
            Duration::from_secs(60),
            self.activate(qa.id.clone(), qa.config.clone(), qa.prompt.clone()),
        )
        .await
        .unwrap_or_else(|_| {
            Err(ManagerError::Provider(
                "the provider did not answer within 60 s".into(),
            ))
        });
        match result {
            Ok(()) => {
                let mut agents = self.lock();
                if let Some(agent) = agents.get_mut(&qa.id) {
                    agent.record.labels.remove(QUEUED_LABEL);
                    agent.record.labels.remove(QUEUE_POSITION_LABEL);
                    self.persist(agent);
                    self.publish_state(agent);
                }
            }
            Err(e) => {
                let transient = matches!(
                    e,
                    ManagerError::Provider(_) | ManagerError::ProviderUnavailable(_)
                );
                if transient && qa.retries < qa.max_retries {
                    // Put it back at the end of the queue and reset the record so the next try
                    // starts clean; activate marked it error on this failed attempt (LA-C156).
                    let mut again = qa.clone();
                    again.retries = qa.retries + 1;
                    {
                        let mut agents = self.lock();
                        if let Some(agent) = agents.get_mut(&qa.id) {
                            agent.record.last_error = None;
                            agent.k.status = AgentStatus::Initializing;
                            agent
                                .record
                                .labels
                                .insert(QUEUED_LABEL.into(), "true".into());
                            self.persist(agent);
                        }
                    }
                    {
                        let mut q = self.inner.queue.lock().unwrap_or_else(|p| p.into_inner());
                        q.push_back(again);
                    }
                    // Give the reservation back before waking: the drain this wake triggers must
                    // see the freed slot and retry this agent, not strand it (M2/M3).
                    drop(reservation);
                    self.refresh_positions();
                    self.wake_queue();
                    return;
                }
                // Exhausted or not transient: activate already marked this agent error. Its
                // queued labels come off (M4), and its place is freed for the next one (LA-C156).
                {
                    let mut agents = self.lock();
                    if let Some(agent) = agents.get_mut(&qa.id) {
                        agent.record.labels.remove(QUEUED_LABEL);
                        agent.record.labels.remove(QUEUE_POSITION_LABEL);
                        self.persist(agent);
                        self.publish_state(agent);
                    }
                }
                drop(reservation);
                self.bump();
                self.wake_queue();
            }
        }
    }

    /// Set the queue-position label of one agent (for a re-queued agent).
    fn set_position(&self, id: &str, pos: usize) {
        let mut agents = self.lock();
        if let Some(agent) = agents.get_mut(id) {
            agent
                .record
                .labels
                .insert(QUEUE_POSITION_LABEL.into(), pos.to_string());
            self.persist(agent);
            self.publish_state(agent);
        }
    }

    /// Drop an agent from the queue (it was stopped, archived or deleted before it started) and
    /// renumber what is left (LA-C156). Its queued labels come off too (M4): it left the queue,
    /// so it is no longer queued, whatever its record says.
    fn dequeue(&self, id: &str) {
        if !self.take_queued(id).is_some() {
            return;
        }
        self.refresh_positions();
        let mut agents = self.lock();
        if let Some(agent) = agents.get_mut(id) {
            let removed = agent.record.labels.remove(QUEUED_LABEL).is_some()
                | agent.record.labels.remove(QUEUE_POSITION_LABEL).is_some();
            if removed {
                self.persist(agent);
                self.publish_state(agent);
            }
        }
    }

    /// Start an agent's session and first turn, the tail of a create (LA-C156): used inline by
    /// `create` and by the queue dispatcher. The agent must already be in the table.
    async fn activate(
        &self,
        id: String,
        config: SessionConfig,
        prompt: Option<String>,
    ) -> Result<(), ManagerError> {
        let provider_id = {
            let agents = self.lock();
            agents
                .get(&id)
                .map(|a| a.record.provider.clone())
                .ok_or_else(|| ManagerError::NotFound(id.clone()))?
        };
        let provider = self
            .inner
            .providers
            .get(&provider_id)
            .cloned()
            .ok_or_else(|| ManagerError::UnknownProvider(provider_id))?;
        let (tx, rx) = mpsc::unbounded_channel();
        match provider.create_session(config, tx).await {
            Ok(session) => {
                self.spawn_pump(id.clone(), rx);
                let mut agents = self.lock();
                if let Some(agent) = agents.get_mut(&id) {
                    sync_account_labels(agent, session.as_ref());
                    agent.session = Some(session);
                    self.transition(agent, Event::HandshakeDone, None)?;
                    self.persist(agent);
                    self.publish_state(agent);
                }
            }
            Err(e) => {
                let mut agents = self.lock();
                if let Some(agent) = agents.get_mut(&id) {
                    self.transition(agent, Event::LoadFailed, Some(&e.0))?;
                    self.persist(agent);
                    self.publish_state(agent);
                }
                drop(agents);
                self.bump();
                return Err(ManagerError::Provider(e.0));
            }
        }
        self.bump();
        if let Some(prompt) = prompt.filter(|p| !p.trim().is_empty()) {
            self.start_turn(&id, &prompt).await?;
        }
        Ok(())
    }

    /// The whole `GET /capabilities` answer: providers (registered and expected), lanes, chains,
    /// hosts, the caps in force and the browser tool (see [`crate::capabilities`]).
    /// The whole answer, with the order `auto` would take right now ([`crate::router`], VS-C150).
    pub async fn capabilities(&self) -> Value {
        let mut v = self.capabilities_fixed().await;
        let open: Vec<String> = self
            .route(crate::router::Kind::Build, "")
            .into_iter()
            .filter(|r| r.open())
            .map(|r| r.entry.provider)
            .collect();
        if let Some(first) = open.first() {
            v["defaultProvider"] = json!(first);
            v["autoOrder"] = json!(open);
        }
        v
    }

    async fn capabilities_fixed(&self) -> Value {
        use crate::capabilities as caps_mod;
        let trips = self.tripped_providers();
        let info_of = |id: &str| self.inner.providers.get(id).map(|p| p.info());
        let live = {
            let agents = self.lock();
            let live: usize = agents.values().filter(|a| breaker::is_capped(a)).count();
            live
        };
        let queued = self.queued_ids().len();

        let caps = self.inner.options.caps;
        let queue = self.inner.options.queue;
        let mut providers: Vec<caps_mod::ProviderCap> = Vec::new();
        for k in caps_mod::KNOWN {
            let id = k.id;
            let max_concurrent = match id {
                "qoder" => Some(queue.qoder_max_concurrent),
                "lucinacode" => Some(queue.qwen_max_concurrent),
                _ => k.max_concurrent,
            };
            let (installed, executable_path, remote_online, mut trip) = match id {
                "lucinacode" => {
                    // The local Qwen gateway: reachability decides, not a binary.
                    let registered = self.inner.providers.get("lucinacode");
                    let exec = registered
                        .and_then(|p| p.executable_path())
                        .or_else(|| executable_for("lucinacode"));
                    let installed = registered.is_some();
                    let online = if installed {
                        crate::hosts::probe("127.0.0.1:11436", Duration::from_millis(300)).await
                    } else {
                        false
                    };
                    let trip = if online {
                        None
                    } else {
                        Some(caps_mod::TripCap {
                            reason: "unavailable".into(),
                            detail: "local Qwen gateway 127.0.0.1:11436 unreachable".into(),
                            since: now_iso(),
                            until: None,
                        })
                    };
                    (installed, exec.map(|e| e.display().to_string()), None, trip)
                }
                "control" => {
                    let on = crate::providers::control::ControlProvider::discover().is_some();
                    (on, None, None, None)
                }
                _ => {
                    let registered = self.inner.providers.get(id);
                    let exec = registered
                        .and_then(|p| p.executable_path())
                        .or_else(|| executable_for(id));
                    let installed =
                        registered.is_some() && exec.as_ref().is_some_and(|p| p.is_file());
                    (installed, exec.map(|e| e.display().to_string()), None, None)
                }
            };
            if let Some(t) = trips.get(id) {
                trip = Some(caps_mod::TripCap {
                    reason: t.reason.clone(),
                    detail: t.detail.clone(),
                    since: t.since.clone(),
                    until: t.until.clone(),
                });
            }
            let models = info_of(id)
                .map(|i| i.models.iter().map(|m| m.id.clone()).collect())
                .unwrap_or_default();
            providers.push(caps_mod::ProviderCap {
                id: id.to_string(),
                label: k.label.to_string(),
                installed,
                executable_path,
                mcp_supported: k.mcp_supported,
                active_agents: self.active_on(id),
                max_concurrent,
                trip,
                remote_online,
                models,
            });
        }

        let lanes = self.lane_caps();
        let chains = self.chain_map();
        let hosts = self.host_caps().await;
        let limits = caps_mod::Limits {
            max_agents_per_caller: caps.per_caller,
            max_queued_per_caller: queue.max_queued_per_caller,
            max_agents_host: caps.host,
            max_creates_per_minute: caps.per_minute,
            qwen_max_concurrent: queue.qwen_max_concurrent,
            qoder_max_concurrent: queue.qoder_max_concurrent,
            active_agents: live,
            queued_agents: queued,
            // The owner's chains.toml `[defaults]` block (LA-C156, N3): the slots he keeps
            // there, reported as-is and never enforced by agentd.
            lane_light_slots: self.inner.lanes.defaults.light_slots.unwrap_or(0),
            lane_build_slots: self.inner.lanes.defaults.max_concurrent_runs.unwrap_or(0),
        };
        let browser_available = crate::mcp::lagent_path().is_some();
        caps_mod::build(
            &providers,
            &lanes,
            &chains,
            &hosts,
            &limits,
            browser_available,
        )
    }

    /// The lane cooldowns, scanned at most once per [`COOLDOWN_TTL`] (LA-C169, P3). The
    /// directory walk happens under the cooldowns' own lock, never the agents' lock, and is
    /// reused across the polls of `GET /providers` and `GET /capabilities`.
    fn lane_cooldowns_cached(&self) -> std::collections::BTreeMap<String, Cooldown> {
        let mut cache = self
            .inner
            .cooldowns
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if cache.scanned.is_some_and(|at| at.elapsed() < COOLDOWN_TTL) {
            return cache.map.clone();
        }
        cache.map = lane_cooldowns();
        cache.scanned = Some(Instant::now());
        cache.map.clone()
    }

    /// The lanes from the lane config, each with its cooldown status (`~/.cache/lane/cooldowns`).
    fn lane_caps(&self) -> Vec<crate::capabilities::LaneCap> {
        let cooldowns = self.lane_cooldowns_cached();
        self.inner
            .lanes
            .lanes
            .iter()
            .filter(|(name, l)| !crate::lane::is_forbidden(name, l))
            .map(|(name, l)| {
                let provider = crate::lane::agentd_provider(name, l).map(|(p, _)| p.to_string());
                let cd = cooldowns.get(name.as_str());
                let (status, until, reason) = match cd {
                    Some(c) if c.cooling => (
                        if c.quota {
                            "quota_exhausted"
                        } else {
                            "temporarily_unavailable"
                        },
                        c.until.clone(),
                        c.reason.clone(),
                    ),
                    _ => ("available", None, None),
                };
                crate::capabilities::LaneCap {
                    name: name.clone(),
                    kind: l.kind.clone(),
                    model: l.model.clone(),
                    provider,
                    exclusive: l.worker.as_deref().is_some_and(|w| w == "exclusive"),
                    max_concurrent: None,
                    status: status.to_string(),
                    cooldown_until: until,
                    cooldown_reason: reason,
                }
            })
            .collect()
    }

    /// The chain categories, as a map of category to lane names.
    fn chain_map(&self) -> Value {
        let mut m = serde_json::Map::new();
        for (cat, names) in &self.inner.lanes.categories {
            m.insert(cat.clone(), json!(names));
        }
        Value::Object(m)
    }

    /// The local host plus the remote hosts of the table, each probed for reachability.
    async fn host_caps(&self) -> Vec<crate::capabilities::HostCap> {
        let table = self.work().hosts.clone();
        let mut out = vec![crate::capabilities::HostCap {
            name: table.coordinator().to_string(),
            role: "local".into(),
            status: "available".into(),
            online: true,
            runs: 0,
            max_runs: 0,
            tools: vec![],
        }];
        for h in &table.hosts {
            if h.local || table.is_local(&h.name) {
                continue;
            }
            let online = crate::hosts::probe(&h.probe, Duration::from_millis(600)).await;
            out.push(crate::capabilities::HostCap {
                name: h.name.clone(),
                role: "remote".into(),
                status: if online {
                    "remote_host"
                } else {
                    "temporarily_unavailable"
                }
                .into(),
                online,
                runs: 0,
                max_runs: h.max_runs as usize,
                tools: vec!["timeout".into(), "sha256sum".into(), "wc".into()],
            });
        }
        out
    }

    fn bump(&self) {
        self.inner.generation.send_modify(|g| *g += 1);
    }

    /// Resolve an id or a unique id prefix.
    pub fn resolve(&self, id_or_prefix: &str) -> Result<String, ManagerError> {
        let agents = self.lock();
        if agents.contains_key(id_or_prefix) {
            return Ok(id_or_prefix.to_string());
        }
        let matches: Vec<&String> = agents
            .keys()
            .filter(|k| k.starts_with(id_or_prefix))
            .collect();
        match matches.len() {
            0 => Err(ManagerError::NotFound(id_or_prefix.to_string())),
            1 => Ok(matches[0].clone()),
            _ => Err(ManagerError::Ambiguous(id_or_prefix.to_string())),
        }
    }

    // -----------------------------------------------------------------------
    // Snapshots

    fn snapshot_of(agent: &Agent) -> AgentSnapshot {
        let r = &agent.record;
        let runtime = agent
            .session
            .as_ref()
            .map(|s| s.runtime_info())
            .or_else(|| r.runtime_info.clone());
        let current_mode = agent
            .session
            .as_ref()
            .and_then(|s| s.current_mode())
            .or_else(|| r.last_mode_id.clone());
        AgentSnapshot {
            id: r.id.clone(),
            provider: r.provider.clone(),
            cwd: r.cwd.clone(),
            workspace_id: r.workspace_id.clone(),
            workspace_assigned: r.workspace_assigned,
            model: r.config.model.clone(),
            features: None,
            thinking_option_id: r.config.thinking_option_id.clone(),
            effective_thinking_option_id: r.config.thinking_option_id.clone().or_else(|| {
                runtime
                    .as_ref()
                    .and_then(|ri| ri.thinking_option_id.clone())
            }),
            created_at: r.created_at.clone(),
            updated_at: r.updated_at.clone(),
            last_user_message_at: r.last_user_message_at.clone(),
            status: agent.k.status,
            active_turn: agent.active_turn.clone(),
            capabilities: agent.capabilities.clone(),
            current_mode_id: current_mode,
            available_modes: agent.modes.clone(),
            pending_permissions: agent.pending.clone(),
            persistence: agent
                .session
                .as_ref()
                .map(|s| s.persistence())
                .or_else(|| r.persistence.clone()),
            runtime_info: runtime,
            last_usage: r.last_usage.clone(),
            last_error: r.last_error.clone(),
            title: r.title.clone(),
            labels: r.labels.clone(),
            requires_attention: Some(agent.k.requires_attention),
            attention_reason: agent.k.attention_reason,
            attention_timestamp: r.attention_timestamp.clone(),
            archived_at: r.archived_at.clone(),
            provider_unavailable: None,
            internal: r.internal.then_some(true),
            gate: r.gate.clone(),
            external: r.external.then_some(true),
            owner_device_id: r.owner_device_id.clone(),
            host: r.host.clone(),
            guidelines_hash: r.guidelines_hash.clone(),
            project_memory_hash: r.project_memory_hash.clone(),
        }
    }

    fn list_item_of(agent: &Agent) -> AgentListItem {
        let r = &agent.record;
        AgentListItem {
            id: r.id.clone(),
            short_id: r.short_id(),
            title: r.title.clone(),
            provider: r.provider.clone(),
            model: r.config.model.clone(),
            thinking_option_id: r.config.thinking_option_id.clone(),
            status: agent.k.status,
            cwd: r.cwd.clone(),
            created_at: r.created_at.clone(),
            updated_at: r.updated_at.clone(),
            last_user_message_at: r.last_user_message_at.clone(),
            archived_at: r.archived_at.clone(),
            requires_attention: Some(agent.k.requires_attention),
            attention_reason: agent.k.attention_reason,
            attention_timestamp: r.attention_timestamp.clone(),
            labels: r.labels.clone(),
            provider_unavailable: None,
            bucket: match (
                r.labels.contains_key(CONTINUED_ON_LABEL),
                r.labels.get(HANDOFF_LABEL).map(String::as_str),
            ) {
                // Handed on: another agent carries the run (manager/handoff.rs).
                (true, _) if agent.k.status == AgentStatus::Error => {
                    lucina_agents::bucket::Bucket::Done
                }
                (_, Some("pending")) if agent.k.status == AgentStatus::Error => {
                    lucina_agents::bucket::Bucket::Running
                }
                _ => state_bucket(BucketInput {
                    status: agent.k.status,
                    pending_permission_count: agent.pending.len(),
                    requires_attention: agent.k.requires_attention,
                    attention_reason: agent.k.attention_reason,
                }),
            },
            external: r.external.then_some(true),
            owner_device_id: r.owner_device_id.clone(),
            host: r.host.clone(),
        }
    }

    pub fn snapshot(&self, id: &str) -> Result<AgentSnapshot, ManagerError> {
        let agents = self.lock();
        agents
            .get(id)
            .map(Self::snapshot_of)
            .ok_or_else(|| ManagerError::NotFound(id.to_string()))
    }

    /// All agents as snapshots (archived ones only when asked).
    pub fn snapshots(&self, include_archived: bool) -> Vec<AgentSnapshot> {
        let agents = self.lock();
        let mut v: Vec<AgentSnapshot> = agents
            .values()
            .filter(|a| include_archived || a.record.archived_at.is_none())
            .filter(|a| !a.record.internal)
            .map(Self::snapshot_of)
            .collect();
        v.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        v
    }

    pub fn list(&self, include_archived: bool) -> Vec<AgentListItem> {
        let agents = self.lock();
        let mut v: Vec<AgentListItem> = agents
            .values()
            .filter(|a| include_archived || a.record.archived_at.is_none())
            .filter(|a| !a.record.internal)
            .map(Self::list_item_of)
            .collect();
        v.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        v
    }

    /// Current mode id per agent id (for enriching `GET /agents/items`).
    pub fn agent_modes(&self, include_archived: bool) -> HashMap<String, String> {
        let agents = self.lock();
        agents
            .values()
            .filter(|a| include_archived || a.record.archived_at.is_none())
            .filter(|a| !a.record.internal)
            .filter_map(|a| {
                let mode = a
                    .session
                    .as_ref()
                    .and_then(|s| s.current_mode())
                    .or_else(|| a.record.last_mode_id.clone())
                    .or_else(|| a.record.config.mode_id.clone())?;
                Some((a.record.id.clone(), mode))
            })
            .collect()
    }

    /// The agent's timeline: the rows after `after_seq`, oldest first, up to `limit`
    /// (`0` = [`MAX_TIMELINE_RETURN`], the hard cap). Only the slice the caller asked for is
    /// copied under the agents lock; what is not resident is read from
    /// `timelines/<id>.jsonl` once the lock is dropped (LA-C169, P1-11A).
    pub fn timeline(
        &self,
        id: &str,
        after_seq: u64,
        limit: usize,
    ) -> Result<(String, Vec<TimelineRow>), ManagerError> {
        let limit = if limit == 0 {
            MAX_TIMELINE_RETURN
        } else {
            limit.min(MAX_TIMELINE_RETURN)
        };
        let (epoch, resident, oldest, loaded) = {
            let agents = self.lock();
            let a = agents
                .get(id)
                .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
            (
                a.record.epoch.clone(),
                a.rows
                    .iter()
                    .filter(|r| r.seq > after_seq)
                    .take(limit)
                    .cloned()
                    .collect::<Vec<_>>(),
                a.rows.first().map(|r| r.seq),
                a.rows_loaded,
            )
        };
        // The resident window answers the request when the agent's rows are resident and reach
        // back past `after_seq`. Anything else is read from the store here, outside the agents
        // lock, and merged with what RAM holds but the store has not been given yet.
        let covered = loaded && oldest.is_some_and(|o| o <= after_seq.saturating_add(1));
        let rows = if covered {
            resident
        } else {
            let mut rows = self.inner.store.load_rows_from(id, after_seq, limit)?;
            rows.extend(resident);
            rows.sort_by_key(|r| r.seq);
            rows.dedup_by_key(|r| r.seq);
            rows.truncate(limit);
            rows
        };
        Ok((epoch, rows))
    }

    // -----------------------------------------------------------------------
    // State changes (all under the lock, no awaits)

    fn publish_state(&self, agent: &Agent) {
        let _ = self.inner.bus.send(BusEvent::AgentState {
            agent: Box::new(Self::snapshot_of(agent)),
        });
    }

    /// Bring the record's derived fields up to date. No I/O (LA-C169, P2-1).
    fn sync_record(&self, agent: &mut Agent) {
        agent.record.last_status = agent.k.status;
        agent.record.requires_attention = agent.k.requires_attention;
        agent.record.attention_reason = agent.k.attention_reason;
        agent.record.updated_at = now_iso();
        if let Some(s) = &agent.session {
            agent.record.runtime_info = Some(s.runtime_info());
            agent.record.persistence = Some(s.persistence());
            agent.record.last_mode_id = s.current_mode();
        }
    }

    /// The rows the agent's timeline owes the store (LA-C169, P1-11A/P2-1): everything
    /// appended since the last write, in order, and nothing twice — `durable_seq` moves with
    /// the take, under the agents lock. A timeline replaced under the agent (a rewind) is
    /// clamped to what is resident, which that write put on disk as a whole.
    /// Called with the agents lock held; the rows are written by [`Manager::write_rows`].
    ///
    /// An agent that ended gives its rows back with the take: they are on disk by the time the
    /// write runs, and [`Manager::hydrate`] reads the newest ones again if the agent is used.
    fn take_owed(&self, agent: &mut Agent) -> (String, Vec<TimelineRow>) {
        let resident_last = agent.rows.last().map(|r| r.seq).unwrap_or(0);
        if resident_last > 0 && agent.durable_seq > resident_last {
            agent.durable_seq = resident_last;
        }
        let rows: Vec<TimelineRow> = agent
            .rows
            .iter()
            .filter(|r| r.seq > agent.durable_seq)
            .cloned()
            .collect();
        if let Some(last) = rows.last() {
            agent.durable_seq = last.seq;
        }
        if agent.k.status == AgentStatus::Closed || agent.record.archived_at.is_some() {
            agent.rows.clear();
            agent.rows.shrink_to_fit();
            agent.rows_loaded = false;
        }
        (agent.record.id.clone(), rows)
    }

    /// The record and the rows a critical section owes the store, taken under the agents lock
    /// so they can be written once it is dropped (LA-C169, P2-1).
    fn take_pending(&self, agent: &mut Agent) -> (String, Vec<TimelineRow>, AgentRecord) {
        self.sync_record(agent);
        let (id, rows) = self.take_owed(agent);
        (id, rows, agent.record.clone())
    }

    /// Save the agent's record and its owed rows. The paths that hold the agents lock take
    /// [`Manager::take_pending`] and write with [`Manager::write_back`] after dropping it;
    /// this is the synchronous form for the paths that mutate under the lock (LA-C169, P2-1).
    fn persist(&self, agent: &mut Agent) {
        let (id, rows) = {
            self.sync_record(agent);
            self.take_owed(agent)
        };
        self.write_rows(&id, &rows);
        if let Err(e) = self.inner.store.save(&agent.record) {
            tracing::error!(agent = %agent.record.id, error = %e, "failed to save agent");
        }
    }

    /// Write what a critical section owes the store once the agents lock is dropped
    /// (LA-C169, P2-1): the timeline rows in order, then the record. An agent deleted in the
    /// meantime is left deleted — its record and its timeline file are gone.
    fn write_back(&self, id: &str, rows: Vec<TimelineRow>, record: &AgentRecord) {
        let gone = self.lock().get(id).is_none();
        if gone {
            return;
        }
        self.write_rows(id, &rows);
        if let Err(e) = self.inner.store.save(record) {
            tracing::error!(agent = id, error = %e, "failed to save agent");
        }
    }

    fn write_rows(&self, id: &str, rows: &[TimelineRow]) {
        for row in rows {
            if let Err(e) = self.inner.store.append_row(id, row) {
                tracing::error!(agent = id, error = %e, "failed to append timeline row");
            }
        }
    }

    /// Append to the timeline. A prompt that is a `<lucina-system>` envelope (an agent's
    /// message, a finish notice, a heartbeat) shows as what it is (Paseo
    /// `projectAgentMessages`).
    fn append(&self, agent: &mut Agent, item: TimelineItem, turn_id: Option<String>) {
        if let TimelineItem::UserMessage { text, .. } = &item {
            if text.starts_with(&format!("<{}", lucina_agents::envelope::TAG)) {
                for projected in lucina_agents::envelope::project_user_text(text) {
                    self.append_row(agent, projected, turn_id.clone());
                }
                return;
            }
        }
        self.append_row(agent, item, turn_id)
    }

    /// One row on the timeline, in RAM. The store gets it from [`Manager::take_owed`] on the
    /// next write, so no file syscall happens here under the agents lock (LA-C169, P2-1).
    fn append_row(&self, agent: &mut Agent, item: TimelineItem, turn_id: Option<String>) {
        // Every user message has an id, so a rewind can name it (a provider that echoes
        // the message brings its own).
        let item = match item {
            TimelineItem::UserMessage {
                text,
                message_id: None,
                client_message_id,
            } => TimelineItem::UserMessage {
                text,
                message_id: Some(uuid::Uuid::new_v4().to_string()),
                client_message_id,
            },
            other => other,
        };
        let row = TimelineRow {
            seq: agent.next_seq(),
            timestamp: now_iso(),
            item,
            turn_id,
        };
        if let TimelineItem::UserMessage { .. } = row.item {
            agent.record.last_user_message_at = Some(row.timestamp.clone());
        }
        agent.record.last_activity_at = Some(row.timestamp.clone());
        let _ = self.inner.bus.send(BusEvent::AgentStream {
            agent_id: agent.record.id.clone(),
            event: Box::new(StreamEvent::Timeline {
                provider: agent.record.provider.clone(),
                item: row.item.clone(),
                turn_id: row.turn_id.clone(),
            }),
            seq: Some(row.seq),
            epoch: agent.record.epoch.clone(),
            timestamp: row.timestamp.clone(),
        });
        agent.rows.push(row);
        // LA-C169, P1-11A: the resident window is bounded.
        Self::evict(agent);
    }

    /// Drop the oldest resident rows once the window has grown past twice
    /// [`MAX_RESIDENT_ROWS`] (LA-C169, P1-11A). A row that has not reached the store yet is
    /// never dropped: [`Manager::take_owed`] claims rows by `seq > durable_seq`, so a row
    /// dropped before that claim would be lost for good.
    fn evict(agent: &mut Agent) {
        if !agent.rows_loaded || agent.rows.len() <= MAX_RESIDENT_ROWS * 2 {
            return;
        }
        let mut cut = agent.rows.len() - agent.rows.len() / 2;
        for (i, row) in agent.rows.iter().take(cut).enumerate() {
            if row.seq > agent.durable_seq {
                cut = i;
                break;
            }
        }
        agent.rows.drain(..cut);
        agent.rows.shrink_to_fit();
    }

    fn forward(&self, agent: &Agent, event: StreamEvent) {
        let _ = self.inner.bus.send(BusEvent::AgentStream {
            agent_id: agent.record.id.clone(),
            event: Box::new(event),
            seq: None,
            epoch: agent.record.epoch.clone(),
            timestamp: now_iso(),
        });
    }

    /// Run the kernel and apply the effects that need no provider call. Returns
    /// the effects for the caller to finish (Interrupt, CloseRuntime, ...).
    fn transition(
        &self,
        agent: &mut Agent,
        event: Event,
        error: Option<&str>,
    ) -> Result<Vec<Effect>, LifecycleError> {
        let t = lifecycle::step(&agent.k, event)?;
        agent.k = t.next;
        for effect in &t.effects {
            match effect {
                Effect::ClearLastError => agent.record.last_error = None,
                Effect::SetLastError => agent.record.last_error = error.map(str::to_string),
                Effect::AppendSystemError => {
                    if let Some(item) =
                        system_error_item(error.unwrap_or(""), agent.rows.last().map(|r| &r.item))
                    {
                        let turn = agent.active_turn.as_ref().map(|t| t.turn_id.clone());
                        self.append(agent, item, turn);
                    }
                }
                Effect::AutoDenyPending(message) => {
                    for request in std::mem::take(&mut agent.pending) {
                        self.withdraw_agent_request(
                            &agent.record.id,
                            &request.id,
                            &PermissionResponse::auto_deny(message),
                        );
                        self.forward(
                            agent,
                            StreamEvent::PermissionResolved {
                                provider: agent.record.provider.clone(),
                                request_id: request.id,
                                resolution: PermissionResponse::auto_deny(message),
                            },
                        );
                    }
                }
                Effect::SetAttention(reason) | Effect::NotifyAttention(reason) => {
                    let timestamp = now_iso();
                    if matches!(effect, Effect::SetAttention(_)) {
                        agent.record.attention_timestamp = Some(timestamp.clone());
                    }
                    let event = attention_event(agent, *reason, timestamp);
                    if let StreamEvent::AttentionRequired {
                        should_notify: true,
                        notification: Some(n),
                        ..
                    } = &event
                    {
                        self.push_attention(agent, *reason, &n.body);
                    }
                    self.forward(agent, event);
                }
                Effect::RecordInterrupted => {}
                Effect::Interrupt
                | Effect::CloseRuntime
                | Effect::CascadeArchiveChildren
                | Effect::RemoveRecord => {}
            }
        }
        Ok(t.effects)
    }

    /// Apply one provider event (called by the session pump, in order).
    fn on_event(&self, agent_id: &str, event: StreamEvent) {
        let mut agents = self.lock();
        let Some(agent) = agents.get_mut(agent_id) else {
            return;
        };
        let was = agent.k.status;
        let result = match event {
            StreamEvent::ThreadStarted { .. } => Ok(()),
            StreamEvent::TurnStarted { turn_id, .. } => {
                let r = self.transition(agent, Event::TurnStarted, None).map(|_| ());
                if agent.active_turn.is_none() {
                    agent.active_turn = turn_id.map(|t| ActiveTurn {
                        turn_id: t,
                        started_at: Some(now_iso()),
                    });
                }
                r
            }
            StreamEvent::Timeline { item, turn_id, .. } => {
                self.append(agent, item, turn_id);
                Ok(())
            }
            StreamEvent::UsageUpdated { usage, .. } => {
                agent.record.last_usage = Some(
                    agent
                        .record
                        .last_usage
                        .clone()
                        .unwrap_or_default()
                        .merged(&usage),
                );
                Ok(())
            }
            StreamEvent::TurnCompleted { usage, .. } => {
                if let Some(usage) = usage {
                    agent.record.last_usage = Some(
                        agent
                            .record
                            .last_usage
                            .clone()
                            .unwrap_or_default()
                            .merged(&usage),
                    );
                }
                // Defense-in-depth for Antigravity turns that ended normally (`idle`) with a
                // quota notice as their last line (e.g. `Individual quota reached. Please
                // upgrade your subscription to increase your limits. Resets in 95h6m4s.`).
                // Only inspect assistant output produced during this turn (after the latest user
                // message or failover notification).
                let turn_rows = match agent.rows.iter().rposition(|r| {
                    matches!(
                        r.item,
                        TimelineItem::UserMessage { .. } | TimelineItem::Notification { .. }
                    )
                }) {
                    Some(idx) => &agent.rows[idx + 1..],
                    None => &agent.rows[..],
                };
                let idle_quota = (agent.record.provider == crate::providers::antigravity::ID)
                    .then(|| last_assistant_text(turn_rows))
                    .flatten()
                    .and_then(|txt| crate::providers::acp::quota_reply_error(&txt));
                if let Some(quota_line) = idle_quota {
                    let message = format_turn_failed(&quota_line, Some("quota"), None);
                    let r = self
                        .transition(agent, Event::TurnFailed, Some(&message))
                        .map(|_| ());
                    agent.record.last_error = Some(quota_line);
                    agent.active_turn = None;
                    Self::gate_turn_ended(agent);
                    if r.is_ok() {
                        if let Some(recovery) = self.antigravity_recovery_check(agent) {
                            self.spawn_antigravity_recovery(agent_id.to_string(), recovery);
                        }
                        self.breaker_observe_failure(agent);
                        self.release_if_errored(agent);
                        self.wake_queue();
                    }
                    r
                } else {
                    let r = self
                        .transition(agent, Event::TurnCompleted, None)
                        .map(|_| ());
                    agent.active_turn = None;
                    if r.is_ok() {
                        agent.antigravity_rate_retries = 0;
                        self.breaker_observe_success(&agent.record.provider);
                    }
                    if r.is_ok() && agent.turn_base.is_some() && !agent.record.internal {
                        self.gate_turn_completed(agent);
                    }
                    r
                }
            }
            StreamEvent::TurnFailed {
                error,
                code,
                diagnostic,
                ..
            } => {
                let message = format_turn_failed(&error, code.as_deref(), diagnostic.as_deref());
                let r = self
                    .transition(agent, Event::TurnFailed, Some(&message))
                    .map(|_| ());
                agent.record.last_error = Some(error);
                agent.active_turn = None;
                Self::gate_turn_ended(agent);
                if r.is_ok() {
                    if let Some(recovery) = self.antigravity_recovery_check(agent) {
                        self.spawn_antigravity_recovery(agent_id.to_string(), recovery);
                    } else if agent.record.provider != crate::providers::antigravity::ID {
                        if let Some((class, detector)) = self.handoff_check(agent) {
                            self.spawn_handoff(agent_id.to_string(), class, detector);
                        }
                    }
                    self.breaker_observe_failure(agent);
                    self.release_if_errored(agent);
                    self.wake_queue();
                }
                r
            }
            StreamEvent::TurnCanceled { .. } => {
                let r = self
                    .transition(agent, Event::TurnCanceled, None)
                    .map(|_| ());
                agent.active_turn = None;
                Self::gate_turn_ended(agent);
                r
            }
            StreamEvent::PermissionRequested { request, provider } => {
                let antigravity_full = agent.record.provider == crate::providers::antigravity::ID
                    && agent
                        .record
                        .config
                        .mode_id
                        .as_deref()
                        .or(agent.record.last_mode_id.as_deref())
                        == Some(crate::providers::antigravity::FULL_MODE_ID);
                if antigravity_full || self.register_agent_request(agent, &request) {
                    // Preapproved by the tool policy or Antigravity `full` mode: allowed at once, never pending.
                    self.auto_allow(agent, &request.id);
                    Ok(())
                } else {
                    // Pending first, so the attention notification can preview it.
                    agent.pending.push((*request).clone());
                    let r = self
                        .transition(agent, Event::PermissionRequested, None)
                        .map(|_| ());
                    if r.is_ok() {
                        self.forward(
                            agent,
                            StreamEvent::PermissionRequested { provider, request },
                        );
                    } else {
                        agent.pending.pop();
                        self.withdraw_agent_request(
                            agent_id,
                            &request.id,
                            &PermissionResponse::auto_deny("Not accepted in this state"),
                        );
                    }
                    r
                }
            }
            StreamEvent::PermissionResolved {
                request_id,
                resolution,
                provider,
            } => match agent.pending.iter().position(|p| p.id == request_id) {
                Some(i) => {
                    agent.pending.remove(i);
                    self.withdraw_agent_request(agent_id, &request_id, &resolution);
                    let r = self
                        .transition(agent, Event::PermissionResolved, None)
                        .map(|_| ());
                    self.forward(
                        agent,
                        StreamEvent::PermissionResolved {
                            provider,
                            request_id,
                            resolution,
                        },
                    );
                    r
                }
                None => Ok(()),
            },
            StreamEvent::ProviderSubagent { provider, event } => {
                self.apply_subagent(agent, &provider, event);
                Ok(())
            }
            other @ StreamEvent::AttentionRequired { .. } => {
                self.forward(agent, other);
                Ok(())
            }
        };
        if let Err(e) = result {
            tracing::debug!(agent = agent_id, error = %e, "ignored provider event in this state");
        }
        // The run's end gives its execution slot back, so a waiting batch moves on (LA-C156).
        let freed_slot = agent.k.status != was
            && matches!(
                agent.k.status,
                AgentStatus::Idle | AgentStatus::Error | AgentStatus::Closed
            );
        // What the event owes the store is taken here and written once the agents lock is
        // dropped (LA-C169, P2-1): a pump event never holds it across a syscall. The rows are
        // claimed in order under the lock, so each one reaches the store exactly once, and an
        // agent that ended gives its rows back with the take.
        let owed = self.take_pending(agent);
        self.publish_state(agent);
        drop(agents);
        self.write_back(&owed.0, owed.1, &owed.2);
        self.bump();
        if freed_slot {
            self.wake_queue();
        }
    }

    fn spawn_pump(&self, agent_id: String, mut rx: mpsc::UnboundedReceiver<StreamEvent>) {
        let manager = self.clone();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                manager.on_event(&agent_id, event);
            }
        });
    }

    // -----------------------------------------------------------------------
    // Operations

    /// Provider normalization and auto-routing (LA-C156, VS-C150): `qwen` is `lucinacode`; an empty
    /// or `auto` provider is the best open agent of [`crate::router`], recording why.
    /// Idempotent once `req.provider` names a real provider, so `prepare_create` may run it
    /// before `supervise` looks the provider up (LA-C158): an MCP or agent caller's `auto`
    /// resolves here, never reaches `supervise` as an unknown alias.
    pub(crate) fn resolve_provider_alias(
        &self,
        req: &mut CreateRequest,
    ) -> Result<(), ManagerError> {
        if req.provider.eq_ignore_ascii_case("qwen") {
            req.provider = "lucinacode".into();
        }
        if req.provider.trim().is_empty() || req.provider.eq_ignore_ascii_case("auto") {
            self.route_request(req)?;
        }
        Ok(())
    }

    pub async fn create(&self, mut req: CreateRequest) -> Result<AgentSnapshot, ManagerError> {
        if let Some(key) = req.idempotency_key.as_deref() {
            if let Some(id) = self.inner.store.find_by_idempotency_key(key)? {
                return self.snapshot(&id);
            }
        }
        if let Some(category) = req.chain.clone() {
            let mut lanes: Vec<(String, &'static str, Lane)> = self
                .inner
                .lanes
                .chain(&category)
                .into_iter()
                .filter(|(_, p, _)| self.inner.providers.contains_key(*p))
                .collect();
            let mut tripped = None;
            lanes.retain(|(_, p, _)| {
                match self.check_paused(p).and_then(|()| self.check_breaker(p)) {
                    Ok(()) => true,
                    Err(e) => {
                        tripped.get_or_insert(e);
                        false
                    }
                }
            });
            let chain_cwd = if req.cwd.trim().is_empty() {
                req.workspace_id
                    .as_deref()
                    .and_then(|wid| self.inner.workspaces.get(wid))
                    .filter(|w| w.archived_at.is_none())
                    .map(|w| w.cwd.clone())
                    .unwrap_or_default()
            } else {
                req.cwd.clone()
            };
            if crate::workspaces::is_lucina_project(
                &self.inner.options.workspaces,
                std::path::Path::new(&chain_cwd),
            ) {
                lanes.retain(|(_, p, _)| *p != "codex");
            }
            let Some((first_name, first_provider, first_lane)) = lanes.first().cloned() else {
                if let Some(e) = tripped {
                    return Err(e);
                }
                return Err(ManagerError::Invalid(format!(
                    "no lane of chain \"{category}\" can run here"
                )));
            };
            req.provider = first_provider.to_string();
            req.model = first_lane.model.clone();
            req.thinking_option_id = first_lane.effort.clone();
            req.labels.insert("lucina.chain".into(), category.clone());
            req.labels.insert("lucina.lane".into(), first_name);
            let prompt = req.prompt.take();
            if req.title.is_none() {
                req.title = resolve_titles(None, prompt.as_deref()).1;
            }
            let snap = Box::pin(self.create(CreateRequest { chain: None, ..req })).await?;
            if let Some(prompt) = prompt.filter(|p| !p.trim().is_empty()) {
                if let Some(a) = self.lock().get_mut(&snap.id) {
                    a.chain_active = true;
                }
                let manager = self.clone();
                let id = snap.id.clone();
                tokio::spawn(async move { manager.run_chain(id, prompt, lanes).await });
            }
            return self.snapshot(&snap.id);
        }
        let routed = req.provider.trim().is_empty() || req.provider.eq_ignore_ascii_case("auto");
        self.resolve_provider_alias(&mut req)?;
        if routed && req.mode_id.is_none() {
            req.mode_id = self.routed_mode(&req.provider);
        }
        let (provider_id, model, requested_account) =
            split_provider_with_account(&req.provider, req.model.clone(), req.account.clone())?;
        if !req.claude_session
            && (req.external || provider_id == ext::PROVIDER || ext::is_session(&provider_id))
        {
            Self::check_external(&mut req, &provider_id)?;
        }
        let workspace = match &req.workspace_id {
            Some(wid) => Some(
                self.inner
                    .workspaces
                    .get(wid)
                    .filter(|w| w.archived_at.is_none())
                    .ok_or_else(|| WsError::NotFound(format!("Workspace not found: {wid}")))?,
            ),
            None => None,
        };
        if req.cwd.trim().is_empty() {
            match &workspace {
                Some(w) => req.cwd = w.cwd.clone(),
                None => return Err(ManagerError::Invalid("cwd is required".into())),
            }
        }
        if provider_id == "codex" {
            if let Some(repo) = crate::workspaces::lucina_repo_name(
                &self.inner.options.workspaces,
                std::path::Path::new(&req.cwd),
            ) {
                return Err(ManagerError::CodexNotAllowed(format!(
                    "Codex is not used on Lucina projects (owner rule). Pick Claude, Mistral or Qwen for {repo}."
                )));
            }
        }
        // A workspace agent whose cwd is gone is refused before a slot is reserved or a process
        // is spawned (LA-C156): the ghost workspace is not started into.
        let remote_session =
            if !req.external && !req.claude_session && !ext::is_session(&provider_id) {
                let (host, remote) = self.resolve_run_host(req.host.as_deref())?;
                req.host = Some(host);
                remote
            } else {
                None
            };
        if !req.external
            && !req.claude_session
            && !ext::is_session(&provider_id)
            && remote_session.is_none()
            && !std::path::Path::new(&req.cwd).is_dir()
        {
            return Err(ManagerError::Invalid(format!(
                "WORKSPACE_MISSING: workspace directory does not exist on disk: {}. Create a fresh workspace with workspace_create or bootstrap a new project with project_create.",
                req.cwd
            )));
        }
        // The browser research tool (LA-C156): `browser=true` labels the agent so its session
        // config attaches the `lucina-browser` MCP server.
        if req.browser {
            req.labels
                .insert(BROWSER_LABEL.into(), BROWSER_LABEL_VALUE.into());
        }
        let retries = req.max_retries.min(3);
        let provider = self
            .inner
            .providers
            .get(&provider_id)
            .cloned()
            .ok_or_else(|| ManagerError::UnknownProvider(provider_id.clone()))?;
        if let Some(agy) = provider.antigravity() {
            use crate::providers::antigravity::PickError;
            if let Err(msg) = agy.pool().check_model(model.as_deref()) {
                return Err(ManagerError::Invalid(msg));
            }
            match agy.pool().check_availability(requested_account.as_deref()) {
                Ok(()) => {}
                Err(
                    e @ (PickError::UnknownAccount(_)
                    | PickError::AmbiguousAccount { .. }
                    | PickError::SignedOut(_)),
                ) => return Err(ManagerError::Invalid(e.to_string())),
                Err(
                    e @ (PickError::Held { .. }
                    | PickError::AllHeld { .. }
                    | PickError::NoneSignedIn),
                ) => return Err(ManagerError::ProviderUnavailable(e.to_string())),
                Err(e @ (PickError::AllFull { .. } | PickError::AccountFull { .. })) => {
                    if !req.queue {
                        return Err(ManagerError::TooManyAgents(e.to_string()));
                    }
                }
                Err(PickError::Internal(msg)) => return Err(ManagerError::Provider(msg)),
            }
        }
        if !req.external && !req.claude_session {
            self.check_paused(&provider_id)?;
        }
        if !req.external && !req.claude_session {
            self.check_barred(&provider_id, &req.cwd)?;
        }
        self.check_breaker(&provider_id)?;
        // Caps (see `breaker`): only a create from the create route, for an agent whose provider
        // process agentd spawns. The slot is held from here until the agent is in the table.
        req.labels.remove(CALLER_LABEL);
        let spawns = !req.claude_session
            && !req.external
            && !req.internal
            && provider_id != ext::PROVIDER
            && !ext::is_session(&provider_id);
        // A create that asked to wait is queued rather than refused when no execution slot is
        // free (LA-C156); every other create keeps the caps' plain 429.
        let mut slot = None;
        // The in-flight start reservation (M2), held until the agent is in the table below.
        let mut in_flight: Option<StartReservation> = None;
        let mut queued = false;
        if spawns {
            if let Some(caller) = req.created_by.clone() {
                req.labels.insert(CALLER_LABEL.into(), caller.clone());
                if req.queue {
                    match self.acquire_slot(&caller, &provider_id, requested_account.as_deref()) {
                        SlotAcquire::Start(reservation) => in_flight = Some(reservation),
                        SlotAcquire::Queue => {
                            queued = true;
                            req.labels.insert(QUEUED_LABEL.into(), "true".into());
                        }
                        SlotAcquire::Full(msg) => return Err(ManagerError::TooManyAgents(msg)),
                    }
                } else {
                    slot = Some(self.reserve_slot(&caller)?);
                }
            } else if req.queue && provider_id == crate::providers::antigravity::ID {
                match self.acquire_slot("", &provider_id, requested_account.as_deref()) {
                    SlotAcquire::Start(reservation) => in_flight = Some(reservation),
                    SlotAcquire::Queue => {
                        queued = true;
                        req.labels.insert(QUEUED_LABEL.into(), "true".into());
                    }
                    SlotAcquire::Full(msg) => return Err(ManagerError::TooManyAgents(msg)),
                }
            }
        }
        let info = provider.info();
        // Owner decision (2026-12-31): runs that name no mode get full access on the providers
        // listed in `full_access_providers`, through one rule for every place a mode is decided
        // (`full_access_mode_for_created_by`): `antigravity` -> `full`, `qoder` ->
        // `bypass_permissions`, `lucinacode` -> `OC_PERMISSIONS`. A hidden helper agent
        // (`internal`) and an agent another host runs (`external`) are not runs this daemon starts
        // for its owner, so the rule is not asked for them, and unlisted providers (`claude`,
        // `codex`, ...) keep their own default.
        let started_here = !req.internal && !req.external;
        if started_here && req.mode_id.is_none() {
            if let Some(full_mode) = full_access_mode_for_created_by(
                &provider_id,
                &self.inner.options.full_access_providers,
                req.created_by.as_deref(),
            ) {
                req.mode_id = Some(full_mode.to_string());
            }
        }
        if provider_id == "lucinacode" && started_here {
            let allow = is_owner_or_pipeline_caller(req.created_by.as_deref())
                && crate::config::is_full_access_provider(
                    "lucinacode",
                    &self.inner.options.full_access_providers,
                );
            req.env
                .entry("LUCINACODE_FULL_ACCESS".into())
                .or_insert_with(|| if allow { "1".into() } else { "0".into() });
        }
        // The Juno shell tool only ever attaches to a Claude agent in a mode that
        // asks before each call, with no juno tool preapproved (fork lands here too).
        if juno_tool(&req.labels) {
            let mode = req.mode_id.clone().or_else(|| info.default_mode_id.clone());
            check_juno_tool(&provider_id, mode.as_deref(), req.tool_policy.as_ref())?;
        }
        if !req.internal && !req.external {
            let mode = req.mode_id.clone().or_else(|| info.default_mode_id.clone());
            self.guard_start(
                &req.cwd,
                &provider_id,
                mode.as_deref(),
                req.allow_main_checkout,
            )
            .await?;
        }
        let (workspace_id, created_workspace, workspace_assigned) =
            match req.external && !req.claude_session {
                // Its cwd is a path on another host.
                true => (None, None, false),
                false => match workspace {
                    Some(w) => (Some(w.workspace_id), None, false),
                    None => {
                        self.ensure_workspace_for_cwd(&req.cwd, req.create_workspace)
                            .await?
                    }
                },
            };
        let (_, provisional) = resolve_titles(req.title.as_deref(), req.prompt.as_deref());
        let now = now_iso();
        let record = AgentRecord {
            id: uuid::Uuid::new_v4().to_string(),
            provider: provider_id,
            cwd: req.cwd.clone(),
            workspace_id,
            workspace_assigned,
            created_at: now.clone(),
            updated_at: now,
            last_activity_at: None,
            last_user_message_at: None,
            title: provisional,
            labels: req.labels.clone(),
            last_status: AgentStatus::Initializing,
            last_mode_id: req.mode_id.clone().or_else(|| info.default_mode_id.clone()),
            config: AgentConfig {
                mode_id: req.mode_id.clone(),
                model,
                thinking_option_id: req.thinking_option_id.clone(),
                feature_values: (!req.feature_values.is_empty())
                    .then(|| req.feature_values.clone()),
                tool_policy: req.tool_policy.clone(),
                ..AgentConfig::default()
            },
            runtime_info: None,
            persistence: None,
            last_error: None,
            last_usage: None,
            requires_attention: false,
            attention_reason: None,
            attention_timestamp: None,
            internal: req.internal,
            archived_at: None,
            idempotency_key: req.idempotency_key.clone(),
            epoch: uuid::Uuid::new_v4().to_string(),
            gate: None,
            gate_request: (req.verify.is_some() || req.auto_fix > 0).then(|| GateRequest {
                verify: req.verify.clone().filter(|v| !v.trim().is_empty()),
                heavy: req.verify_heavy,
                auto_fix: req.auto_fix.min(5),
            }),
            external: req.external,
            owner_device_id: req.owner_device_id.clone(),
            host: req.host.clone(),
            seed_context: req.seed_context.clone().filter(|c| !c.trim().is_empty()),
            guidelines_hash: None,
            project_memory_hash: None,
        };
        if let Err(e) = self.inner.store.save(&record) {
            self.rollback_new_workspace(created_workspace.as_deref(), None)
                .await;
            return Err(e.into());
        }
        let id = record.id.clone();
        let provider_for_queue = record.provider.clone();
        let mut env: Vec<(String, String)> = req.env.clone().into_iter().collect();
        // A nested `lagent run` inside the agent reuses its workspace (Paseo: PASEO_WORKSPACE_ID).
        env.push(("LUCINA_AGENT_ID".into(), id.clone()));
        if let Some(w) = record.given_workspace_id() {
            env.push(("LUCINA_WORKSPACE_ID".into(), w.to_string()));
        }
        if let Some(w) = &record.workspace_id {
            // Worktrees of a Rust repo share one target dir (one `target/` per worktree
            // filled nezopt's disk before).
            if let Some(root) = self
                .inner
                .workspaces
                .get(w)
                .and_then(|ws| ws.main_repo_root)
            {
                let home = std::env::var("HOME").unwrap_or_default();
                env.extend(shared_target_env(
                    std::path::Path::new(&root),
                    req.env.contains_key("CARGO_TARGET_DIR"),
                    &home,
                ));
            }
        }
        let mut config = session_config(&record, env);
        config.remote = remote_session.clone();
        config.account = requested_account.clone();
        config.has_initial_prompt = req.prompt.as_deref().is_some_and(|p| !p.trim().is_empty());
        let owed = {
            let mut agents = self.lock();
            let mut agent = Agent {
                k: AgentState::new(ext::is_session(&record.provider)),
                record,
                session: None,
                pending: Vec::new(),
                active_turn: None,
                rows: Vec::new(),
                // Its own timeline, built here: resident from the first row (LA-C169, P1-11A).
                rows_loaded: true,
                durable_seq: 0,
                capabilities: info.capabilities.clone(),
                modes: info.modes.clone(),
                echoes_user_message: info.echoes_user_message,
                chain_active: false,
                turn_base: None,
                gate_pending: false,
                gate_running: false,
                gate_again: false,
                subagents: Vec::new(),
                rewinding: false,
                released: false,
                antigravity_recovering: false,
                antigravity_rate_retries: 0,
                antigravity_tried: Vec::new(),
            };
            // What the new agent owes the store is taken under the lock and written once it
            // is dropped (LA-C169, P2-1).
            let owed = self.take_pending(&mut agent);
            self.publish_state(&agent);
            agents.insert(id.clone(), agent);
            // In the table now: it counts as an agent, no longer as a reservation.
            if let Some(slot) = slot.as_mut() {
                slot.commit();
            }
            drop(agents);
            owed
        };
        self.write_back(&owed.0, owed.1, &owed.2);
        // The start reservation (M2) goes back outside the agents lock: the reservation map is
        // taken after the agents lock is dropped, never under it (LA-C156). From here the agent
        // counts as executing and the reservation no longer does.
        drop(in_flight);
        if queued {
            // Hold the agent in the bounded FIFO queue; the dispatcher starts it when a slot frees
            // (LA-C156). The snapshot already carries `lucina.queued` and `lucina.queue-position`.
            let mut q = self.inner.queue.lock().unwrap_or_else(|p| p.into_inner());
            q.push_back(QueuedAgent {
                id: id.clone(),
                provider: provider_for_queue,
                caller: req.created_by.clone(),
                config,
                prompt: req.prompt.clone(),
                max_retries: retries,
                retries: 0,
            });
            let pos = q.len();
            drop(q);
            self.set_position(&id, pos);
            self.wake_queue();
            return self.snapshot(&id);
        }
        if let Err(e) = self.activate(id.clone(), config, req.prompt.clone()).await {
            self.rollback_new_workspace(created_workspace.as_deref(), Some(&id))
                .await;
            return Err(e);
        }
        self.snapshot(&id)
    }

    /// Change an agent's mode. An agent with the `codecor.juno` label only ever gets
    /// a mode that asks before each call (the Juno shell tool's rule): a forbidden
    /// mode is refused the same way as at create.
    pub fn set_mode(&self, id: &str, mode: Option<String>) -> Result<AgentSnapshot, ManagerError> {
        let snap = {
            let mut agents = self.lock();
            let agent = agents
                .get_mut(id)
                .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
            if juno_tool(&agent.record.labels) {
                check_juno_tool(&agent.record.provider, mode.as_deref(), None)?;
            }
            agent.record.config.mode_id = mode.clone();
            agent.record.last_mode_id = mode;
            self.persist(agent);
            self.publish_state(agent);
            Self::snapshot_of(agent)
        };
        self.bump();
        Ok(snap)
    }

    /// Read an agent's newest rows back into RAM (LA-C169, P1-11A). The read happens here,
    /// with no agents lock held: the window costs one small read of the end of the timeline,
    /// whatever its length, and rows appended while the timeline was not resident stay.
    fn hydrate(&self, id: &str) {
        if self.lock().get(id).is_some_and(|a| a.rows_loaded) {
            return;
        }
        let rows = match self.inner.store.load_rows_tail(id, MAX_RESIDENT_ROWS) {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(agent = id, error = %e, "timeline not read back");
                return;
            }
        };
        let mut agents = self.lock();
        let Some(agent) = agents.get_mut(id) else {
            return;
        };
        if agent.rows_loaded {
            return;
        }
        let mut merged = rows;
        for row in &agent.rows {
            merged.push(row.clone());
        }
        merged.sort_by_key(|r| r.seq);
        merged.dedup_by_key(|r| r.seq);
        agent.rows = merged;
        agent.rows_loaded = true;
        Self::evict(agent);
    }

    /// Load a closed agent's session again (Paseo `ensureAgentLoaded`).
    async fn ensure_loaded(&self, id: &str) -> Result<Arc<dyn Session>, ManagerError> {
        // Its timeline comes back with it: a run reads the agent's history, and a rewind
        // looks for its message there (LA-C169, P1-11A).
        self.hydrate(id);
        let (record, released) = {
            let mut agents = self.lock();
            let agent = agents
                .get_mut(id)
                .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
            if let Some(s) = &agent.session {
                return Ok(s.clone());
            }
            // An agent that failed and gave up its session stays in `error`; it gets a new
            // session here, and its next turn starts from `error`.
            let released = agent.released && agent.k.status == AgentStatus::Error;
            if !released {
                self.transition(agent, Event::Resume, None)?;
            }
            self.publish_state(agent);
            (agent.record.clone(), released)
        };
        let provider = self
            .inner
            .providers
            .get(&record.provider)
            .cloned()
            .ok_or_else(|| ManagerError::UnknownProvider(record.provider.clone()))?;
        let (tx, rx) = mpsc::unbounded_channel();
        let mut config = session_config(&record, Vec::new());
        config.remote = self.remote_of(&record);
        let result = match &record.persistence {
            Some(handle) => provider.resume_session(handle, config, tx).await,
            None => provider.create_session(config, tx).await,
        };
        let mut agents = self.lock();
        let agent = agents
            .get_mut(id)
            .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
        match result {
            Ok(session) => {
                sync_account_labels(agent, session.as_ref());
                agent.session = Some(session.clone());
                if released {
                    agent.released = false;
                } else {
                    self.transition(agent, Event::HandshakeDone, None)?;
                }
                self.persist(agent);
                self.publish_state(agent);
                drop(agents);
                self.spawn_pump(id.to_string(), rx);
                self.bump();
                Ok(session)
            }
            Err(e) => {
                if !released {
                    self.transition(agent, Event::LoadFailed, Some(&e.0))?;
                }
                self.persist(agent);
                self.publish_state(agent);
                Err(ManagerError::Provider(e.0))
            }
        }
    }

    /// The directory an agent's guidelines are read from: its cwd, but only for the turn that
    /// starts a session. `None` when the agent has a history, when it was already given the
    /// guidelines (the once guard, and the reason its version is on the record), when agentd
    /// sends it nothing at all (an external agent) and when it is not in the table.
    ///
    /// Sampled in one short lock, before [`Self::start_turn`] marks the turn as started: the
    /// read itself is a `git` child process, so it never happens with the lock held.
    fn guidelines_dir(&self, id: &str) -> Option<PathBuf> {
        let agents = self.lock();
        let a = agents.get(id)?;
        // The agent has a history when it was given a prompt or its timeline is resident: a
        // restored agent holds no rows, so the record is what says so (LA-C169, P1-11A).
        if !a.rows.is_empty()
            || a.record.last_user_message_at.is_some()
            || a.record.guidelines_hash.is_some()
        {
            return None;
        }
        let r = &a.record;
        if r.external || r.provider == ext::PROVIDER || ext::is_session(&r.provider) {
            return None;
        }
        Some(PathBuf::from(&r.cwd))
    }

    fn project_path(&self, id: &str) -> Result<PathBuf, ManagerError> {
        let p = self
            .inner
            .workspaces
            .project(id)
            .filter(|p| p.archived_at.is_none())
            .ok_or_else(|| ManagerError::NotFound(format!("Project not found: {id}")))?;
        Ok(PathBuf::from(p.root_path))
    }

    /// The brief a new agent on this project would be given, and the directory it is read from.
    pub fn project_memory_of(
        &self,
        id: &str,
    ) -> Result<(PathBuf, crate::project_memory::Found), ManagerError> {
        let root = self.project_path(id)?;
        Ok(crate::project_memory::inspect(&root))
    }

    /// Append one decision to the project's Lucinavira memory.
    pub fn remember_project(
        &self,
        id: &str,
        decision: crate::project_memory::NewDecision,
    ) -> Result<crate::project_memory::Recorded, ManagerError> {
        let root = self.project_path(id)?;
        crate::project_memory::record(&root, decision)
            .map_err(|e| ManagerError::Invalid(e.to_string()))
    }

    /// A foreground turn: running right away (Paseo `streamAgent`), the provider's
    /// own `turn_started` is then a no-op.
    async fn start_turn(&self, id: &str, prompt: &str) -> Result<(), ManagerError> {
        // The shared guidelines, ahead of the first prompt of a session (LA-C082,
        // [`crate::guidelines`]), then the project's Lucinavira memory
        // ([`crate::project_memory`]). Both reads stay off the state mutex, and a
        // turn is never delayed for either. A title-only internal agent is not
        // given the project brief: that prompt is a naming instruction.
        let provider = self
            .lock()
            .get(id)
            .filter(|a| !a.record.external)
            .map(|a| a.record.provider.clone());
        if let Some(p) = provider {
            self.check_paused(&p)?;
        }
        let opening = self.guidelines_dir(id);
        let internal = self.lock().get(id).is_some_and(|a| a.record.internal);
        let (found, memory) = match opening {
            Some(cwd) => {
                let guidelines = crate::guidelines::load(&cwd);
                if internal {
                    (guidelines.await, crate::project_memory::Found::Nothing)
                } else {
                    let memory = crate::project_memory::load(&cwd);
                    tokio::join!(guidelines, memory)
                }
            }
            None => (
                crate::guidelines::Found::Nothing,
                crate::project_memory::Found::Nothing,
            ),
        };
        let session = self.ensure_loaded(id).await?;
        self.note_base(id).await;
        // A fork's chat history goes ahead of its first prompt, once; the timeline shows
        // the prompt as typed (a provider that echoes it shows what it was sent).
        let (sent, seed) = {
            let mut agents = self.lock();
            let agent = agents
                .get_mut(id)
                .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
            self.transition(agent, Event::TurnStarted, None)?;
            if !agent.echoes_user_message {
                self.append(
                    agent,
                    TimelineItem::UserMessage {
                        text: prompt.to_string(),
                        message_id: None,
                        client_message_id: None,
                    },
                    None,
                );
            }
            agent.record.last_user_message_at = Some(now_iso());
            let seed = agent.record.seed_context.take();
            // Guidelines, then the project's memory, then the fork's history, then the
            // prompt. An oversized file is only ever a note: the turn starts, and the
            // run is told in its timeline and in the log.
            let block = match &found {
                _ if agent.record.guidelines_hash.is_some() => None,
                crate::guidelines::Found::Text(text) => {
                    agent.record.guidelines_hash = Some(crate::guidelines::hash(text));
                    Some(crate::guidelines::wrap(text))
                }
                crate::guidelines::Found::Oversized(bytes) => {
                    let note = format!(
                        "guidelines not injected: {bytes} bytes, cap {}",
                        crate::guidelines::CAP
                    );
                    tracing::warn!("agent {}: {note}", agent.record.id);
                    self.append(
                        agent,
                        TimelineItem::Notification {
                            level: lucina_agents::timeline::NotificationLevel::Warning,
                            message: note,
                        },
                        None,
                    );
                    None
                }
                crate::guidelines::Found::Nothing => None,
            };
            let memory_block = match &memory {
                _ if agent.record.project_memory_hash.is_some() => None,
                crate::project_memory::Found::Text(text) => {
                    agent.record.project_memory_hash = Some(crate::guidelines::hash(text));
                    Some(crate::project_memory::wrap(text))
                }
                crate::project_memory::Found::Oversized(bytes) => {
                    let note = format!("Lucinavira memory not injected: {bytes} bytes");
                    tracing::warn!("agent {}: {note}", agent.record.id);
                    self.append(
                        agent,
                        TimelineItem::Notification {
                            level: lucina_agents::timeline::NotificationLevel::Warning,
                            message: note,
                        },
                        None,
                    );
                    None
                }
                crate::project_memory::Found::Nothing => None,
            };
            let mut sent = block.unwrap_or_default();
            if let Some(memory) = memory_block {
                sent.push_str(&memory);
            }
            if let Some(context) = &seed {
                sent.push_str(context);
                sent.push_str("\n\n");
            }
            sent.push_str(prompt);
            self.persist(agent);
            self.publish_state(agent);
            (sent, seed)
        };
        self.bump();
        match session.start_turn(&sent, None).await {
            Ok(turn_id) => {
                let mut agents = self.lock();
                if let Some(agent) = agents.get_mut(id) {
                    if agent.active_turn.is_none() && agent.k.status == AgentStatus::Running {
                        agent.active_turn = Some(ActiveTurn {
                            turn_id,
                            started_at: Some(now_iso()),
                        });
                    }
                }
                Ok(())
            }
            Err(e) => {
                let message = format_turn_failed(&e.0, None, None);
                let mut agents = self.lock();
                if let Some(agent) = agents.get_mut(id) {
                    let failed = self
                        .transition(agent, Event::TurnFailed, Some(&message))
                        .is_ok();
                    agent.record.last_error = Some(e.0.clone());
                    // The history wasn't delivered: the next prompt carries it.
                    agent.record.seed_context = seed;
                    // Nor were the guidelines or the project memory: the next one carries
                    // those too, and its own version is what the record ends up naming.
                    agent.record.guidelines_hash = None;
                    agent.record.project_memory_hash = None;
                    if failed {
                        if let Some(recovery) = self.antigravity_recovery_check(agent) {
                            self.spawn_antigravity_recovery(id.to_string(), recovery);
                        } else if agent.record.provider != crate::providers::antigravity::ID {
                            if let Some((class, detector)) = self.handoff_check(agent) {
                                self.spawn_handoff(id.to_string(), class, detector);
                            }
                        }
                        self.breaker_observe_failure(agent);
                        self.release_if_errored(agent);
                        self.wake_queue();
                    }
                    self.persist(agent);
                    self.publish_state(agent);
                }
                drop(agents);
                self.bump();
                Err(ManagerError::Provider(e.0))
            }
        }
    }

    pub async fn send(
        &self,
        id: &str,
        prompt: &str,
        behavior: ActiveTurnBehavior,
    ) -> Result<Disposition, ManagerError> {
        if prompt.trim().is_empty() {
            return Err(ManagerError::Invalid("A prompt is required".into()));
        }
        if let Some((owner, running)) = self.external_of(id)? {
            let prompt = prompt.to_string();
            // A Claude session is only ever told something: it reads it at its next tool call or prompt.
            let bodies = match (running, behavior) {
                _ if self.is_claude_session(id) => vec![CommandBody::Send { prompt }],
                (true, ActiveTurnBehavior::Steer) => vec![CommandBody::Steer { prompt }],
                (true, ActiveTurnBehavior::Interrupt) => {
                    vec![CommandBody::Stop {}, CommandBody::Send { prompt }]
                }
                (false, _) => vec![CommandBody::Send { prompt }],
            };
            for body in bodies {
                self.inner.commands.enqueue(id, &owner, body)?;
            }
            return Ok(Disposition::Queued);
        }
        if self.lock().get(id).is_some_and(|a| a.rewinding) {
            return Err(ManagerError::Busy(
                "The agent is being rewound; send again when it is done".into(),
            ));
        }
        let session = self.ensure_loaded(id).await?;
        if let Some(events) = session.out_of_band(prompt) {
            for ev in events {
                self.on_event(id, ev);
            }
            return Ok(Disposition::OutOfBand);
        }
        let (running, turn) = {
            let agents = self.lock();
            let a = agents
                .get(id)
                .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
            (
                a.k.status == AgentStatus::Running,
                a.active_turn.as_ref().map(|t| t.turn_id.clone()),
            )
        };
        if running {
            if behavior == ActiveTurnBehavior::Steer {
                if let Some(turn) = &turn {
                    if session
                        .steer(prompt, turn)
                        .await
                        .map_err(|e| ManagerError::Provider(e.0))?
                    {
                        let mut agents = self.lock();
                        if let Some(agent) = agents.get_mut(id) {
                            self.append(
                                agent,
                                TimelineItem::UserMessage {
                                    text: prompt.to_string(),
                                    message_id: None,
                                    client_message_id: None,
                                },
                                Some(turn.clone()),
                            );
                            self.persist(agent);
                        }
                        return Ok(Disposition::Steered);
                    }
                }
            }
            session
                .interrupt()
                .await
                .map_err(|e| ManagerError::Provider(e.0))?;
            self.wait_not_running(id, Duration::from_secs(10)).await;
        }
        self.start_turn(id, prompt).await?;
        Ok(Disposition::TurnStarted)
    }

    async fn wait_not_running(&self, id: &str, limit: Duration) {
        let mut rx = self.inner.generation.subscribe();
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let running = self
                .lock()
                .get(id)
                .is_some_and(|a| a.k.status == AgentStatus::Running);
            if !running {
                return;
            }
            if tokio::time::timeout_at(deadline, rx.changed())
                .await
                .is_err()
            {
                return;
            }
        }
    }

    /// Interrupt a running agent; `false` when it wasn't running.
    /// Interrupt the agent's turn, then kill its terminals (also when it was idle).
    pub async fn stop(&self, id: &str) -> Result<bool, ManagerError> {
        let stopped = self.stop_turn(id).await?;
        self.kill_agent_terminals(id).await;
        self.wake_queue();
        Ok(stopped)
    }

    async fn stop_turn(&self, id: &str) -> Result<bool, ManagerError> {
        self.refuse_for_session(id, "stopped")?;
        if let Some((owner, running)) = self.external_of(id)? {
            if running {
                self.inner
                    .commands
                    .enqueue(id, &owner, CommandBody::Stop {})?;
            }
            return Ok(running);
        }
        let session = {
            let agents = self.lock();
            let a = agents
                .get(id)
                .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
            if a.k.status != AgentStatus::Running {
                return Ok(false);
            }
            a.session.clone()
        };
        match session {
            Some(s) => s
                .interrupt()
                .await
                .map_err(|e| ManagerError::Provider(e.0))?,
            None => {
                let mut agents = self.lock();
                if let Some(agent) = agents.get_mut(id) {
                    self.transition(agent, Event::TurnCanceled, None)?;
                    self.persist(agent);
                    self.publish_state(agent);
                }
            }
        }
        self.wait_not_running(id, Duration::from_secs(10)).await;
        Ok(true)
    }

    /// The agent's terminals and scripts go when it stops, is archived or deleted.
    async fn kill_agent_terminals(&self, id: &str) {
        let n = self
            .inner
            .terminals
            .kill_where(|t| t.agent_id.as_deref() == Some(id))
            .await;
        if n > 0 {
            tracing::info!(agent = %id, terminals = n, "killed the agent's terminals");
        }
    }

    pub fn devices(&self) -> &crate::devices::Devices {
        &self.inner.devices
    }

    pub fn terminals(&self) -> &crate::terminals::Hub {
        &self.inner.terminals
    }

    async fn finish_effects(&self, effects: &[Effect], session: Option<Arc<dyn Session>>) {
        if let Some(s) = session {
            if effects.contains(&Effect::Interrupt) {
                let _ = s.interrupt().await;
            }
            if effects.contains(&Effect::CloseRuntime) || effects.contains(&Effect::RemoveRecord) {
                s.close().await;
            }
        }
    }

    pub async fn archive(&self, id: &str) -> Result<String, ManagerError> {
        self.refuse_for_live_session(id, "archived")?;
        let (effects, session, children, archived_at) = {
            let mut agents = self.lock();
            let agent = agents
                .get_mut(id)
                .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
            let effects = self.transition(agent, Event::Archive, None)?;
            let archived_at = now_iso();
            agent.record.archived_at = Some(archived_at.clone());
            agent.active_turn = None;
            let session = if effects.contains(&Effect::CloseRuntime) {
                agent.session.take()
            } else {
                None
            };
            if session.is_some() {
                self.cancel_running_subagents(agent);
            }
            self.persist(agent);
            self.publish_state(agent);
            let children: Vec<String> = agents
                .values()
                .filter(|a| {
                    a.record.archived_at.is_none()
                        && a.record.labels.get(PARENT_LABEL).map(String::as_str) == Some(id)
                })
                .map(|a| a.record.id.clone())
                .collect();
            (effects, session, children, archived_at)
        };
        self.finish_effects(&effects, session).await;
        self.kill_agent_terminals(id).await;
        if effects.contains(&Effect::CascadeArchiveChildren) {
            for child in children {
                if let Err(e) = Box::pin(self.archive(&child)).await {
                    tracing::warn!(child = %child, error = %e, "cascade archive failed");
                }
            }
        }
        self.dequeue(id);
        self.wake_queue();
        self.bump();
        Ok(archived_at)
    }

    pub fn unarchive(&self, id: &str) -> Result<AgentSnapshot, ManagerError> {
        let mut agents = self.lock();
        let agent = agents
            .get_mut(id)
            .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
        self.transition(agent, Event::Unarchive, None)?;
        agent.record.archived_at = None;
        self.persist(agent);
        self.publish_state(agent);
        let snap = Self::snapshot_of(agent);
        drop(agents);
        self.bump();
        Ok(snap)
    }

    pub async fn delete(&self, id: &str) -> Result<(), ManagerError> {
        self.refuse_for_live_session(id, "deleted")?;
        self.forget_session_of(id);
        let (effects, session) = {
            let mut agents = self.lock();
            let agent = agents
                .get_mut(id)
                .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
            let effects = self.transition(agent, Event::Delete, None)?;
            let session = agent.session.take();
            self.remove_subagents(agent);
            agents.remove(id);
            (effects, session)
        };
        self.finish_effects(&effects, session).await;
        self.kill_agent_terminals(id).await;
        self.inner.store.delete(id)?;
        let _ = self.inner.bus.send(BusEvent::AgentDeleted {
            agent_id: id.to_string(),
        });
        self.dequeue(id);
        self.wake_queue();
        self.bump();
        Ok(())
    }

    /// The last assistant message an agent produced (LA-C169, P1-11A): from its resident rows
    /// when it holds them, else from the end of its stored timeline, read here with no agents
    /// lock held and without holding a whole history for one message.
    fn last_assistant_message(&self, id: &str) -> Option<String> {
        let (resident, text) = {
            let agents = self.lock();
            let a = agents.get(id)?;
            (a.rows_loaded, last_assistant_text(&a.rows))
        };
        if resident {
            return text;
        }
        let tail = self
            .inner
            .store
            .load_rows_tail(id, MAX_RESIDENT_ROWS)
            .ok()?;
        last_assistant_text(&tail)
    }

    /// Paseo `waitForFinish`: until the agent stops running, needs permission,
    /// or `timeout` passes (`None` = no limit). With `gate`, also until the
    /// finished-run gate has checked the run (and any auto-fix rounds are done).
    /// A run handed on to another agent (manager/handoff.rs) is followed to that agent.
    pub async fn wait(
        &self,
        id: &str,
        timeout: Option<Duration>,
        gate: bool,
    ) -> Result<WaitResult, ManagerError> {
        let mut rx = self.inner.generation.subscribe();
        let deadline = timeout.map(|t| tokio::time::Instant::now() + t);
        let mut id = id.to_string();
        loop {
            {
                let agents = self.lock();
                let a = agents
                    .get(&id)
                    .ok_or_else(|| ManagerError::NotFound(id.clone()))?;
                let handing_off = a.k.status == AgentStatus::Error
                    && a.record
                        .labels
                        .get(HANDOFF_LABEL)
                        .is_some_and(|v| v == "pending");
                if a.k.status == AgentStatus::Error {
                    if let Some(next) = a
                        .record
                        .labels
                        .get(CONTINUED_ON_LABEL)
                        .filter(|n| agents.contains_key(n.as_str()))
                    {
                        id = next.clone();
                        continue;
                    }
                }
                let gating = gate && a.pending.is_empty() && a.gate_pending;
                let status = if gating
                    || handing_off
                    || a.antigravity_recovering
                    || (a.chain_active && a.pending.is_empty())
                {
                    None
                } else if !a.pending.is_empty() {
                    Some("permission")
                } else {
                    match a.k.status {
                        AgentStatus::Error => Some("error"),
                        AgentStatus::Idle | AgentStatus::Closed => Some("idle"),
                        AgentStatus::Running | AgentStatus::Initializing => None,
                    }
                };
                if let Some(status) = status {
                    let outcome = WaitResult {
                        status,
                        error: (status == "error")
                            .then(|| a.record.last_error.clone())
                            .flatten(),
                        last_message: None,
                        final_snapshot: Self::snapshot_of(a),
                    };
                    drop(agents);
                    return Ok(WaitResult {
                        last_message: self.last_assistant_message(&id),
                        ..outcome
                    });
                }
            }
            let changed = rx.changed();
            match deadline {
                Some(d) => {
                    if tokio::time::timeout_at(d, changed).await.is_err() {
                        let agents = self.lock();
                        let a = agents
                            .get(&id)
                            .ok_or_else(|| ManagerError::NotFound(id.clone()))?;
                        let outcome = WaitResult {
                            status: "timeout",
                            error: None,
                            last_message: None,
                            final_snapshot: Self::snapshot_of(a),
                        };
                        drop(agents);
                        return Ok(WaitResult {
                            last_message: self.last_assistant_message(&id),
                            ..outcome
                        });
                    }
                }
                None => {
                    if changed.await.is_err() {
                        return Err(ManagerError::Provider("daemon shutting down".into()));
                    }
                }
            }
        }
    }

    /// Classifies a failed Antigravity turn (called under the agents lock) and prepares either a
    /// same-account rate-limit retry (up to twice) or an automatic failover to another account
    /// (at most once per account). Returns `None` for signed-out or ordinary errors.
    fn antigravity_recovery_check(&self, agent: &mut Agent) -> Option<AntigravityRecovery> {
        use crate::providers::antigravity::{AccountErrorKind, ID, MAX_RATE_LIMIT_RETRIES};
        let r = &agent.record;
        if r.provider != ID
            || r.internal
            || r.external
            || agent.chain_active
            || agent.antigravity_recovering
            || r.archived_at.is_some()
        {
            return None;
        }
        let provider = self.antigravity_provider()?;
        let agy = provider.antigravity()?;
        let last_system = Self::last_system_error(&agent.rows);
        let text = format!(
            "{}\n{}",
            r.last_error.as_deref().unwrap_or_default(),
            last_system.as_deref().unwrap_or_default()
        );
        let account_id = r
            .labels
            .get(ACCOUNT_ID_LABEL)
            .cloned()
            .or_else(|| {
                r.persistence
                    .as_ref()
                    .and_then(|p| p.metadata.as_ref())
                    .and_then(|m| m.get(crate::providers::antigravity::META_ACCOUNT_ID))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "default".into());
        let account_label = r
            .labels
            .get(ACCOUNT_LABEL_LABEL)
            .cloned()
            .unwrap_or_else(|| account_id.clone());

        match agy.pool().classify_error(&text) {
            AccountErrorKind::Other => None,
            AccountErrorKind::SignedOut { reason } => {
                agy.pool().mark_signed_out(&account_id);
                self.append(
                    agent,
                    TimelineItem::Notification {
                        level: lucina_agents::timeline::NotificationLevel::Warning,
                        message: format!(
                            "Antigravity account {account_label} is signed out ({reason}); sign in again."
                        ),
                    },
                    None,
                );
                None
            }
            AccountErrorKind::RateLimited {
                retry_after,
                reason,
            } => {
                if agent.antigravity_rate_retries >= MAX_RATE_LIMIT_RETRIES {
                    return None;
                }
                agent.antigravity_rate_retries += 1;
                agent.antigravity_recovering = true;
                Some(AntigravityRecovery::RetrySame {
                    account_label,
                    retry_after,
                    attempt: agent.antigravity_rate_retries,
                    reason,
                })
            }
            AccountErrorKind::OutOfQuota { until, reason } => {
                if !agent.antigravity_tried.iter().any(|id| id == &account_id) {
                    agent.antigravity_tried.push(account_id.clone());
                }
                if let Err(e) = agy.pool().mark_exhausted(&account_id, until, &reason) {
                    tracing::warn!(
                        agent = %r.id,
                        account = %account_id,
                        error = %e,
                        "could not persist Antigravity quota hold"
                    );
                }
                agent.antigravity_recovering = true;
                Some(AntigravityRecovery::Failover {
                    from_label: account_label,
                    until,
                    tried: agent.antigravity_tried.clone(),
                })
            }
        }
    }

    fn spawn_antigravity_recovery(&self, id: String, recovery: AntigravityRecovery) {
        let manager = self.clone();
        tokio::spawn(async move {
            manager.run_antigravity_recovery(id, recovery).await;
        });
    }

    /// Reads the agent's original task (the first user message on its timeline, without any
    /// continuation suffix).
    fn antigravity_original_task(&self, id: &str) -> Option<String> {
        self.hydrate(id);
        let from_resident = {
            let agents = self.lock();
            let a = agents.get(id)?;
            a.rows.iter().find_map(|r| match &r.item {
                TimelineItem::UserMessage { text, .. } => Some(text.clone()),
                _ => None,
            })
        };
        let raw = match from_resident {
            Some(t) => Some(t),
            None => self
                .inner
                .store
                .load_rows_from(id, 0, 16)
                .ok()
                .and_then(|rows| {
                    rows.into_iter().find_map(|r| match r.item {
                        TimelineItem::UserMessage { text, .. } => Some(text),
                        _ => None,
                    })
                }),
        }?;
        let cleaned = raw
            .strip_suffix(crate::providers::antigravity::CONTINUATION_SENTENCE)
            .unwrap_or(&raw)
            .trim()
            .to_string();
        (!cleaned.is_empty()).then_some(cleaned)
    }

    fn antigravity_last_prompt(&self, id: &str) -> Option<String> {
        self.hydrate(id);
        let agents = self.lock();
        let a = agents.get(id)?;
        a.rows.iter().rev().find_map(|r| match &r.item {
            TimelineItem::UserMessage { text, .. } => Some(text.clone()),
            _ => None,
        })
    }

    async fn run_antigravity_recovery(&self, id: String, recovery: AntigravityRecovery) {
        use lucina_agents::timeline::NotificationLevel::{Info, Warning};
        match recovery {
            AntigravityRecovery::RetrySame {
                account_label,
                retry_after,
                attempt,
                reason,
            } => {
                let secs = retry_after.as_secs_f64();
                self.note(
                    &id,
                    Info,
                    format!(
                        "Account {account_label} hit a temporary rate limit ({reason}); retrying in {secs:.1}s (attempt {attempt}/{}).",
                        crate::providers::antigravity::MAX_RATE_LIMIT_RETRIES
                    ),
                );
                tokio::time::sleep(retry_after).await;
                let prompt = self
                    .antigravity_last_prompt(&id)
                    .or_else(|| self.antigravity_original_task(&id));
                let Some(prompt) = prompt else {
                    self.finish_antigravity_recovery_error(&id, None, None);
                    return;
                };
                let session = {
                    let mut agents = self.lock();
                    let Some(a) = agents.get_mut(&id) else {
                        return;
                    };
                    if a.record.archived_at.is_some() || a.k.deleted {
                        a.antigravity_recovering = false;
                        return;
                    }
                    a.session.clone()
                };
                let session = match session {
                    Some(s) => s,
                    None => match self.ensure_loaded(&id).await {
                        Ok(s) => s,
                        Err(e) => {
                            self.finish_antigravity_recovery_error(&id, Some(e.to_string()), None);
                            return;
                        }
                    },
                };
                {
                    let mut agents = self.lock();
                    let Some(agent) = agents.get_mut(&id) else {
                        return;
                    };
                    if self.transition(agent, Event::TurnStarted, None).is_err() {
                        agent.antigravity_recovering = false;
                        return;
                    }
                    agent.antigravity_recovering = false;
                    self.persist(agent);
                    self.publish_state(agent);
                }
                self.bump();
                if let Err(e) = session.start_turn(&prompt, None).await {
                    self.fail_antigravity_turn_start(&id, e.0);
                }
            }
            AntigravityRecovery::Failover {
                from_label,
                until,
                tried,
            } => {
                let until_iso = until.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                let (old_session, record) = {
                    let mut agents = self.lock();
                    let Some(a) = agents.get_mut(&id) else {
                        return;
                    };
                    if a.record.archived_at.is_some() || a.k.deleted {
                        a.antigravity_recovering = false;
                        return;
                    }
                    (a.session.take(), a.record.clone())
                };
                if let Some(s) = old_session {
                    s.close().await;
                }
                let Some(task) = self.antigravity_original_task(&id) else {
                    self.finish_antigravity_recovery_error(
                        &id,
                        Some(format!(
                            "Account {from_label} ran out of quota (held until {until_iso}); no original task found to continue."
                        )),
                        None,
                    );
                    return;
                };
                let Some(provider) = self.antigravity_provider() else {
                    self.finish_antigravity_recovery_error(
                        &id,
                        Some("Antigravity provider is not registered.".into()),
                        None,
                    );
                    return;
                };
                let Some(agy) = provider.antigravity() else {
                    self.finish_antigravity_recovery_error(
                        &id,
                        Some("Antigravity provider is unavailable.".into()),
                        None,
                    );
                    return;
                };
                let mut env = vec![("LUCINA_AGENT_ID".into(), id.clone())];
                if let Some(w) = record.given_workspace_id() {
                    env.push(("LUCINA_WORKSPACE_ID".into(), w.to_string()));
                }
                let mut config = session_config(&record, env);
                config.account = None;
                config.exclude_accounts = tried.clone();
                config.has_initial_prompt = true;
                config.remote = self.remote_of(&record);
                let (tx, rx) = mpsc::unbounded_channel();
                match provider.create_session(config, tx).await {
                    Ok(new_session) => {
                        let new_meta = new_session.persistence().metadata.unwrap_or_default();
                        let new_id = new_meta
                            .get(crate::providers::antigravity::META_ACCOUNT_ID)
                            .and_then(Value::as_str)
                            .unwrap_or("default")
                            .to_string();
                        let new_label = new_meta
                            .get(crate::providers::antigravity::META_ACCOUNT_LABEL)
                            .and_then(Value::as_str)
                            .unwrap_or(&new_id)
                            .to_string();
                        let alive = {
                            let mut agents = self.lock();
                            match agents.get_mut(&id) {
                                Some(agent)
                                    if agent.record.archived_at.is_none() && !agent.k.deleted =>
                                {
                                    sync_account_labels(agent, new_session.as_ref());
                                    agent.session = Some(new_session.clone());
                                    agent.released = false;
                                    agent.antigravity_rate_retries = 0;
                                    if !agent.antigravity_tried.iter().any(|x| x == &new_id) {
                                        agent.antigravity_tried.push(new_id.clone());
                                    }
                                    agent.record.labels.remove(ANTIGRAVITY_STATE_LABEL);
                                    agent.record.labels.remove(ANTIGRAVITY_EARLIEST_RESET_LABEL);
                                    self.append(
                                        agent,
                                        TimelineItem::Notification {
                                            level: Info,
                                            message: format!(
                                                "Account {from_label} ran out of quota (held until {until_iso}); continuing on {new_label} in the same directory."
                                            ),
                                        },
                                        None,
                                    );
                                    let _ = self.transition(agent, Event::TurnStarted, None);
                                    agent.antigravity_recovering = false;
                                    self.persist(agent);
                                    self.publish_state(agent);
                                    true
                                }
                                _ => false,
                            }
                        };
                        if !alive {
                            new_session.close().await;
                            return;
                        }
                        self.spawn_pump(id.clone(), rx);
                        self.bump();
                        let cont_prompt = format!(
                            "{task}\n\n{}",
                            crate::providers::antigravity::CONTINUATION_SENTENCE
                        );
                        if let Err(e) = new_session.start_turn(&cont_prompt, None).await {
                            self.fail_antigravity_turn_start(&id, e.0);
                        }
                    }
                    Err(e) => {
                        let earliest = agy.pool().earliest_reset();
                        let (msg, earliest_iso) = match earliest {
                            Some((dt, _)) => {
                                let iso = dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                                (
                                    format!(
                                        "All Antigravity accounts are out of quota (all_accounts_exhausted); earliest free again at {iso}."
                                    ),
                                    Some(iso),
                                )
                            }
                            None => (
                                format!(
                                    "Account {from_label} ran out of quota (held until {until_iso}) and no other Antigravity account is free ({e})."
                                ),
                                Some(until_iso),
                            ),
                        };
                        // No account is left, but other agents may be (VS-C150).
                        let goes_on = self.hand_on(&id);
                        self.finish_antigravity_recovery_error(
                            &id,
                            Some(msg.clone()),
                            earliest_iso,
                        );
                        self.note(&id, Warning, msg);
                        if goes_on {
                            self.spawn_handoff(
                                id,
                                lucina_agents::handoff::FailureClass::Quota,
                                "every Antigravity account is out".into(),
                            );
                        }
                    }
                }
            }
        }
    }

    fn finish_antigravity_recovery_error(
        &self,
        id: &str,
        error: Option<String>,
        earliest_reset: Option<String>,
    ) {
        {
            let mut agents = self.lock();
            if let Some(agent) = agents.get_mut(id) {
                agent.antigravity_recovering = false;
                agent.record.labels.insert(
                    ANTIGRAVITY_STATE_LABEL.into(),
                    "all_accounts_exhausted".into(),
                );
                if let Some(iso) = earliest_reset {
                    agent
                        .record
                        .labels
                        .insert(ANTIGRAVITY_EARLIEST_RESET_LABEL.into(), iso);
                }
                if let Some(err) = error {
                    agent.record.last_error = Some(err);
                }
                self.release_if_errored(agent);
                self.persist(agent);
                self.publish_state(agent);
            }
        }
        self.bump();
        self.wake_queue();
    }

    fn fail_antigravity_turn_start(&self, id: &str, err: String) {
        let message = format_turn_failed(&err, None, None);
        {
            let mut agents = self.lock();
            if let Some(agent) = agents.get_mut(id) {
                let failed = self
                    .transition(agent, Event::TurnFailed, Some(&message))
                    .is_ok();
                agent.record.last_error = Some(err);
                if failed {
                    if let Some(recovery) = self.antigravity_recovery_check(agent) {
                        self.spawn_antigravity_recovery(id.to_string(), recovery);
                    }
                    self.release_if_errored(agent);
                }
                self.persist(agent);
                self.publish_state(agent);
            }
        }
        self.bump();
        self.wake_queue();
    }

    /// Note something on an agent's timeline (lane decisions).
    fn note(&self, id: &str, level: lucina_agents::timeline::NotificationLevel, message: String) {
        let mut agents = self.lock();
        if let Some(agent) = agents.get_mut(id) {
            self.append(agent, TimelineItem::Notification { level, message }, None);
            self.persist(agent);
        }
    }

    /// Close the session and continue on another lane's provider (same agent).
    async fn switch_lane(
        &self,
        id: &str,
        lane_name: &str,
        provider: &str,
        lane: &Lane,
    ) -> Result<(), ManagerError> {
        let info = self
            .inner
            .providers
            .get(provider)
            .map(|p| p.info())
            .ok_or_else(|| ManagerError::UnknownProvider(provider.into()))?;
        let session = {
            let mut agents = self.lock();
            let agent = agents
                .get_mut(id)
                .ok_or_else(|| ManagerError::NotFound(id.into()))?;
            if agent.k.status != AgentStatus::Closed {
                self.transition(agent, Event::Close, None)?;
            }
            agent.session.take()
        };
        if let Some(s) = session {
            s.close().await;
        }
        let mut agents = self.lock();
        let agent = agents
            .get_mut(id)
            .ok_or_else(|| ManagerError::NotFound(id.into()))?;
        agent.record.provider = provider.to_string();
        agent.record.config.model = lane.model.clone();
        agent.record.config.thinking_option_id = lane.effort.clone();
        // The mode of the new lane follows the one rule of a run, on the agent's own creator
        // (`lucina.created-by`, which only a create from the create route carries): an agent the
        // owner or a pipeline path started keeps its full access through a change of lane, and any
        // other agent gets the provider's default mode here too, as before VS-C119.
        let creator = agent.record.labels.get(CALLER_LABEL).map(String::as_str);
        let chain_mode = if agent.record.internal || agent.record.external {
            None
        } else {
            full_access_mode_for_created_by(
                provider,
                &self.inner.options.full_access_providers,
                creator,
            )
        }
        .map(str::to_string);
        agent.record.config.mode_id = chain_mode.clone();
        agent.record.last_mode_id = chain_mode.or_else(|| info.default_mode_id.clone());
        agent.record.persistence = None;
        agent.record.runtime_info = None;
        agent
            .record
            .labels
            .insert("lucina.lane".into(), lane_name.to_string());
        agent.capabilities = info.capabilities.clone();
        agent.modes = info.modes.clone();
        agent.echoes_user_message = info.echoes_user_message;
        self.persist(agent);
        self.publish_state(agent);
        Ok(())
    }

    /// The text a failed attempt is classified on: the error and the last system
    /// error item (which carries the provider's code, e.g. `code: quota`).
    fn failure_text(&self, id: &str) -> String {
        let (error, last_system, resident) = {
            let agents = self.lock();
            let Some(a) = agents.get(id) else {
                return String::new();
            };
            (
                a.record.last_error.clone(),
                Self::last_system_error(&a.rows),
                a.rows_loaded,
            )
        };
        // An agent that holds no rows of its timeline (a restart brought it back, or it was
        // closed) is read from the store here, with no agents lock held (LA-C169, P1-11A).
        let last_system = match last_system {
            Some(t) => Some(t),
            None if resident => None,
            None => self
                .inner
                .store
                .load_rows_tail(id, MAX_RESIDENT_ROWS)
                .ok()
                .and_then(|rows| Self::last_system_error(&rows)),
        };
        format!(
            "{}\n{}",
            error.as_deref().unwrap_or_default(),
            last_system.unwrap_or_default()
        )
    }

    /// The last `[System Error]` item of a timeline: the provider's code travels in it.
    fn last_system_error(rows: &[TimelineRow]) -> Option<String> {
        rows.iter().rev().find_map(|r| match &r.item {
            TimelineItem::AssistantMessage { text, .. }
                if text.starts_with(lucina_agents::events::SYSTEM_ERROR_PREFIX) =>
            {
                Some(text.clone())
            }
            _ => None,
        })
    }

    async fn worktree_status(cwd: &str) -> Option<String> {
        let out = tokio::process::Command::new("git")
            .args(["-C", cwd, "status", "--porcelain"])
            .output()
            .await
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).to_string())
    }

    /// lane's rules: try each lane in order; fall through only on quota or
    /// unavailable, and never when the failed attempt left changes in the workspace.
    async fn run_chain(
        &self,
        id: String,
        prompt: String,
        lanes: Vec<(String, &'static str, Lane)>,
    ) {
        use lucina_agents::timeline::NotificationLevel::{Info, Warning};
        let cwd = self
            .lock()
            .get(&id)
            .map(|a| a.record.cwd.clone())
            .unwrap_or_default();
        let baseline = Self::worktree_status(&cwd).await;
        let lucina = crate::workspaces::is_lucina_project(
            &self.inner.options.workspaces,
            std::path::Path::new(&cwd),
        );
        for (i, (name, provider, lane)) in lanes.iter().enumerate() {
            if *provider == "codex" && lucina {
                continue;
            }
            if i > 0 {
                if let Err(e) = self.guard_start(&cwd, provider, None, false).await {
                    self.note(&id, Warning, format!("lane {name}: {e}; skipped"));
                    continue;
                }
                if let Err(e) = self.switch_lane(&id, name, provider, lane).await {
                    self.note(
                        &id,
                        Warning,
                        format!("lane {name}: cannot switch ({e}); the chain stops"),
                    );
                    break;
                }
            }
            let started = self.start_turn(&id, &prompt).await;
            if started.is_ok() {
                let mut rx = self.inner.generation.subscribe();
                loop {
                    let busy = self.lock().get(&id).is_some_and(|a| {
                        a.pending.is_empty()
                            && matches!(
                                a.k.status,
                                AgentStatus::Running | AgentStatus::Initializing
                            )
                    });
                    if !busy || rx.changed().await.is_err() {
                        break;
                    }
                }
            }
            let (status, waiting) = match self.lock().get(&id) {
                Some(a) => (a.k.status, !a.pending.is_empty()),
                None => return,
            };
            if waiting || (started.is_ok() && status != AgentStatus::Error) {
                break;
            }
            let text = match &started {
                Err(e) => format!("{e}\n{}", self.failure_text(&id)),
                Ok(()) => self.failure_text(&id),
            };
            let outcome = if text.contains("code: quota") {
                Outcome::Quota("provider-quota-reply".into())
            } else {
                self.inner.lanes.classify(name, &lane.kind, &text, None)
            };
            let (what, detector) = match &outcome {
                Outcome::Quota(d) => ("quota", d.clone()),
                Outcome::Unavailable(d) => ("unavailable", d.clone()),
                Outcome::Failed => {
                    self.note(
                        &id,
                        Warning,
                        format!("lane {name}: failed; the chain stops"),
                    );
                    break;
                }
            };
            if Self::worktree_status(&cwd).await != baseline {
                self.note(&id, Warning, format!("lane {name}: {what} ({detector}) after changing the workspace; the chain stops (dirty_after_quota)"));
                break;
            }
            match lanes.get(i + 1) {
                Some((next, _, _)) => self.note(
                    &id,
                    Info,
                    format!("lane {name}: {what} ({detector}); trying lane {next}"),
                ),
                None => self.note(
                    &id,
                    Warning,
                    format!("lane {name}: {what} ({detector}); no lanes left"),
                ),
            }
        }
        if let Some(a) = self.lock().get_mut(&id) {
            a.chain_active = false;
            self.release_if_errored(a);
            self.wake_queue();
        }
        self.bump();
    }

    /// Stop every running turn and close every session, all at once (shutdown).
    /// One maintenance pass (LA-C169, P1-11B): the store's hygiene, the workspaces whose
    /// directory is gone and the ended agents past their retention, the timelines those ended
    /// agents no longer need in RAM, and a WAL checkpoint.
    ///
    /// The workspace registry in memory is left alone: a pruned row is gone from the store and
    /// the registry is rebuilt from it at the next start.
    pub fn run_maintenance(&self) {
        let mut active: HashSet<String> = self.live_session_workspaces();
        {
            let agents = self.lock();
            active.extend(
                agents
                    .values()
                    .filter(|a| {
                        matches!(
                            a.k.status,
                            AgentStatus::Initializing | AgentStatus::Idle | AgentStatus::Running
                        )
                    })
                    .filter_map(|a| a.record.workspace_id.clone()),
            );
        }
        match self.inner.store.prune_orphaned_workspaces(&active) {
            Ok(removed) if !removed.is_empty() => {
                tracing::info!(
                    count = removed.len(),
                    "pruned workspaces whose directory is gone"
                );
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "workspaces not pruned"),
        }
        match self
            .inner
            .store
            .prune_old_agents(AGENT_RETENTION_DAYS, AGENT_KEEP_MIN)
        {
            Ok(removed) if !removed.is_empty() => {
                let count = removed.len();
                {
                    let mut agents = self.lock();
                    for id in &removed {
                        agents.remove(id);
                        let _ = self.inner.bus.send(BusEvent::AgentDeleted {
                            agent_id: id.clone(),
                        });
                    }
                }
                for id in &removed {
                    self.dequeue(id);
                }
                tracing::info!(count, "pruned ended agents past their retention");
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "agents not pruned"),
        }
        // An ended agent's timeline goes back to the disk it came from (LA-C169, P1-11A). What
        // it owes the store is written once the agents lock is dropped.
        let mut owed = Vec::new();
        {
            let mut agents = self.lock();
            for a in agents.values_mut() {
                let ended = a.k.status == AgentStatus::Closed || a.record.archived_at.is_some();
                if !ended || a.rows.is_empty() {
                    continue;
                }
                if a.rows.iter().any(|r| r.seq > a.durable_seq) {
                    owed.push(self.take_pending(a));
                } else {
                    a.rows.clear();
                    a.rows.shrink_to_fit();
                    a.rows_loaded = false;
                }
            }
        }
        for (id, rows, record) in owed {
            self.write_back(&id, rows, &record);
        }
        if let Err(e) = self.inner.store.maintenance() {
            tracing::warn!(error = %e, "the store was not maintained");
        }
    }

    /// The periodic maintenance pass (the daemon starts it; tests call `run_maintenance`).
    pub fn spawn_maintenance(&self) {
        let manager = self.clone();
        tokio::spawn(async move {
            let mut closing = manager.closing();
            // The first pass waits for the start-up load and the sweeps to settle.
            tokio::select! {
                _ = tokio::time::sleep(MAINTENANCE_STARTUP_DELAY) => {}
                _ = closing.wait_for(|c| *c) => return,
            }
            loop {
                manager.run_maintenance();
                tokio::select! {
                    _ = tokio::time::sleep(MAINTENANCE_EVERY) => {}
                    _ = closing.wait_for(|c| *c) => return,
                }
            }
        });
    }

    pub async fn shutdown(&self) {
        let sessions: Vec<Arc<dyn Session>> = self
            .lock()
            .values_mut()
            .filter_map(|a| a.session.take())
            .collect();
        let mut set = tokio::task::JoinSet::new();
        for s in sessions {
            set.spawn(async move { s.close().await });
        }
        while set.join_next().await.is_some() {}
        self.inner.terminals.shutdown().await;
    }
}

fn last_assistant_text(rows: &[TimelineRow]) -> Option<String> {
    let items: Vec<TimelineItem> = rows.iter().map(|r| r.item.clone()).collect();
    lucina_agents::projection::project_rows(&lucina_agents::projection::rows_from_items(&items))
        .into_iter()
        .rev()
        .find_map(|e| match e.item {
            TimelineItem::AssistantMessage { text, .. } => Some(text),
            _ => None,
        })
}

/// Paseo `agent-attention-notification.js` titles.
fn attention_event(agent: &Agent, reason: AttentionReason, timestamp: String) -> StreamEvent {
    let title = match reason {
        AttentionReason::Finished => "Agent finished",
        AttentionReason::Permission => "Agent needs permission",
        AttentionReason::Error => "Agent needs attention",
    };
    let assistant = match reason {
        AttentionReason::Finished => {
            let items: Vec<TimelineItem> = agent.rows.iter().map(|r| r.item.clone()).collect();
            lucina_agents::notification::latest_assistant_message(&items)
        }
        _ => None,
    };
    let body =
        lucina_agents::notification::body(reason, assistant.as_deref(), agent.pending.last());
    StreamEvent::AttentionRequired {
        provider: agent.record.provider.clone(),
        reason,
        timestamp,
        should_notify: reason != AttentionReason::Error,
        notification: Some(lucina_agents::events::AttentionNotification {
            title: title.to_string(),
            body,
            data: lucina_agents::events::AttentionNotificationData {
                server_id: "lucina-agentd".into(),
                workspace_id: agent.record.workspace_id.clone(),
                agent_id: agent.record.id.clone(),
                reason,
            },
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn labels(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn one_rule_decides_the_mode_of_a_run() {
        let listed = ["antigravity".to_string(), "qoder".to_string()];
        let mode = |p: &str, by: Option<&str>| full_access_mode_for_created_by(p, &listed, by);
        // The owner and an internal pipeline path (no creator: jobs, chains, owner schedules,
        // quota continuations) get the full mode of a listed provider.
        for by in [Some("local"), Some("device"), Some("device:dev_1"), None] {
            assert_eq!(mode("qoder", by), Some("bypass_permissions"), "{by:?}");
            assert_eq!(mode("antigravity", by), Some("full"), "{by:?}");
        }
        // Every other caller gets nothing, which is the provider's own default mode.
        for by in [
            "unknown",
            "mcp:hermes",
            "service:lucina",
            "agent:7",
            "service:infisical-broker",
        ] {
            assert_eq!(mode("qoder", Some(by)), None, "{by}");
            assert_eq!(mode("antigravity", Some(by)), None, "{by}");
        }
        // A provider that takes full access through its environment grants no mode.
        let with_lucinacode = ["lucinacode".to_string()];
        assert_eq!(
            full_access_mode_for_created_by("lucinacode", &with_lucinacode, Some("local")),
            None
        );
        // An unlisted provider, and nothing listed at all.
        for p in ["claude", "codex", "mock"] {
            assert_eq!(mode(p, Some("local")), None, "{p}");
        }
        assert_eq!(
            full_access_mode_for_created_by("qoder", &[], Some("local")),
            None
        );
    }

    #[test]
    fn juno_tool_label_opt_in() {
        assert!(!juno_tool(&labels(&[])));
        assert!(juno_tool(&labels(&[(JUNO_LABEL, JUNO_LABEL_VALUE)])));
        assert!(!juno_tool(&labels(&[(JUNO_LABEL, "no")])));
        assert!(!juno_tool(&labels(&[("codecor.other", "bash")])));
    }

    #[test]
    fn juno_tool_create_refusals() {
        // Ask mode (2026-11-07 behaviour). Only a Claude agent.
        for p in ["mock", "codex", "secretary-code"] {
            assert!(
                matches!(
                    check_juno_tool_with(p, Some("default"), None, true),
                    Err(ManagerError::JunoToolRefused(_))
                ),
                "{p}"
            );
        }
        // Only modes that ask before each call (None = the provider default, claude's `default`).
        for m in [Some("default"), Some("plan"), Some("acceptEdits"), None] {
            assert!(
                check_juno_tool_with("claude", m, None, true).is_ok(),
                "{m:?}"
            );
        }
        for m in ["bypassPermissions", "dontAsk", "auto", "whatever"] {
            assert!(
                matches!(
                    check_juno_tool_with("claude", Some(m), None, true),
                    Err(ManagerError::JunoToolRefused(_))
                ),
                "{m}"
            );
        }
        // A tool policy that preapproves a `mcp__juno__*` tool is refused.
        let tp = json!({"preapproved": [{"kind": "mcp", "server": "juno", "tool": "juno_bash"}]});
        assert!(matches!(
            check_juno_tool_with("claude", Some("default"), Some(&tp), true),
            Err(ManagerError::JunoToolRefused(_))
        ));
        let tp = json!({"preapproved": [{"kind": "mcp", "server": "juno", "tool": "anything"}]});
        assert!(matches!(
            check_juno_tool_with("claude", None, Some(&tp), true),
            Err(ManagerError::JunoToolRefused(_))
        ));
        // Other preapprovals are fine.
        let tp = json!({"preapproved": [{"kind": "mcp", "server": "lucina-agents", "tool": "list_agents"}]});
        assert!(check_juno_tool_with("claude", Some("plan"), Some(&tp), true).is_ok());
        assert!(check_juno_tool_with("claude", Some("default"), None, true).is_ok());
        // The error's code and message.
        let e = ManagerError::JunoToolRefused(
            "mode \"bypassPermissions\" does not ask before each call".into(),
        );
        assert_eq!(e.code(), "JUNO_TOOL_REFUSED");
        assert!(e.to_string().contains(
            "The Juno shell tool needs a Claude agent in a mode that asks before each call"
        ));
    }

    #[test]
    fn juno_tool_allowed_without_ask_mode() {
        // Ask mode off (owner decision 2026-11-08): only the provider is checked.
        for m in [
            Some("default"),
            Some("plan"),
            Some("acceptEdits"),
            Some("bypassPermissions"),
            Some("dontAsk"),
            Some("whatever"),
            None,
        ] {
            assert!(
                check_juno_tool_with("claude", m, None, false).is_ok(),
                "{m:?}"
            );
        }
        // A tool policy that preapproves a `mcp__juno__*` tool is fine.
        let tp = json!({"preapproved": [{"kind": "mcp", "server": "juno", "tool": "juno_bash"}]});
        assert!(check_juno_tool_with("claude", Some("default"), Some(&tp), false).is_ok());
        // A non-claude provider is refused in both modes.
        for p in ["mock", "codex", "secretary-code"] {
            assert!(
                matches!(
                    check_juno_tool_with(p, Some("default"), None, false),
                    Err(ManagerError::JunoToolRefused(_))
                ),
                "{p}"
            );
            assert!(
                matches!(
                    check_juno_tool_with(p, Some("default"), None, true),
                    Err(ManagerError::JunoToolRefused(_))
                ),
                "{p}"
            );
        }
    }

    #[test]
    fn juno_tool_mode_change_refusal() {
        // The same check `set_mode` applies to a later mode change (ask mode).
        assert!(matches!(
            check_juno_tool_with("claude", Some("bypassPermissions"), None, true),
            Err(ManagerError::JunoToolRefused(_))
        ));
        assert!(check_juno_tool_with("claude", Some("acceptEdits"), None, true).is_ok());
        assert!(check_juno_tool_with("claude", None, None, true).is_ok());
    }
    fn target_env(repo: &str, with_cargo: bool, own_target: bool) -> Vec<(String, String)> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(repo);
        std::fs::create_dir_all(&root).unwrap();
        if with_cargo {
            std::fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        }
        shared_target_env(&root, own_target, "/home/x")
    }

    fn get<'a>(env: &'a [(String, String)], k: &str) -> Option<&'a str> {
        env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }

    #[test]
    fn rust_worktree_gets_both_target_variables_with_one_value() {
        let env = target_env("SecretaryIOS", true, false);
        assert_eq!(
            get(&env, "CARGO_TARGET_DIR"),
            Some("/home/x/.cache/cargo-target/secretaryios")
        );
        assert_eq!(
            get(&env, "LUCINA_AGENT_SHARED_TARGET"),
            get(&env, "CARGO_TARGET_DIR")
        );
    }

    #[test]
    fn landing_target_name_gets_no_shared_target_marker() {
        for repo in ["SecretaryIOS-landing", "LucinaOS-LANDING"] {
            let env = target_env(repo, true, false);
            assert!(get(&env, "CARGO_TARGET_DIR").is_some(), "{repo}");
            assert_eq!(get(&env, "LUCINA_AGENT_SHARED_TARGET"), None, "{repo}");
        }
    }

    #[test]
    fn request_with_its_own_target_gets_neither_variable() {
        assert!(target_env("SecretaryIOS", true, true).is_empty());
    }

    #[test]
    fn non_rust_workspace_gets_neither_variable() {
        assert!(target_env("SecretaryIOS", false, false).is_empty());
    }

    // -----------------------------------------------------------------------
    // LA-C169: the bounded timeline window, off-mutex persistence and retention.

    fn row(seq: u64, text: &str) -> TimelineRow {
        TimelineRow {
            seq,
            timestamp: "2026-12-21T00:00:00.000Z".to_string(),
            item: TimelineItem::AssistantMessage {
                text: text.to_string(),
                message_id: None,
            },
            turn_id: None,
        }
    }

    fn seqs(rows: &[TimelineRow]) -> Vec<u64> {
        rows.iter().map(|r| r.seq).collect()
    }

    fn record(id: &str, status: AgentStatus, created_at: &str) -> AgentRecord {
        AgentRecord {
            id: id.to_string(),
            provider: crate::mock::MOCK_ID.to_string(),
            cwd: std::env::temp_dir().display().to_string(),
            workspace_id: None,
            workspace_assigned: false,
            created_at: created_at.to_string(),
            updated_at: created_at.to_string(),
            last_activity_at: None,
            last_user_message_at: None,
            title: None,
            labels: Default::default(),
            last_status: status,
            last_mode_id: None,
            config: Default::default(),
            runtime_info: None,
            persistence: None,
            last_error: None,
            last_usage: None,
            requires_attention: false,
            attention_reason: None,
            attention_timestamp: None,
            internal: false,
            archived_at: None,
            idempotency_key: None,
            epoch: "e1".to_string(),
            gate: None,
            gate_request: None,
            external: false,
            owner_device_id: None,
            host: None,
            seed_context: None,
            guidelines_hash: None,
            project_memory_hash: None,
        }
    }

    fn workspace(id: &str, cwd: &str) -> WorkspaceRecord {
        WorkspaceRecord {
            workspace_id: id.to_string(),
            project_id: "prj_0123456789abcdef".to_string(),
            cwd: cwd.to_string(),
            kind: lucina_agents::workspace::WorkspaceKind::Worktree,
            display_name: id.to_string(),
            title: None,
            branch: None,
            base_ref: None,
            base_sha: None,
            main_repo_root: None,
            owned_worktree: true,
            created_at: "2026-12-01T00:00:00.000Z".to_string(),
            updated_at: "2026-12-01T00:00:00.000Z".to_string(),
            archived_at: None,
            pinned_at: None,
            labels: Vec::new(),
            untrusted_source: None,
            background: false,
            setup: None,
            port: None,
            auto_name: None,
            removed_reason: None,
            parent_workspace_id: None,
            auto_created: false,
        }
    }

    fn days_ago(n: i64) -> String {
        (chrono::Utc::now() - chrono::Duration::days(n))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    fn manager_at(state: &std::path::Path) -> Manager {
        Manager::open(
            Store::open(state).unwrap(),
            vec![Arc::new(crate::mock::MockProvider) as Arc<dyn Provider>],
            LaneConfig::default(),
        )
        .unwrap()
    }

    fn manager(dir: &tempfile::TempDir) -> Manager {
        manager_at(&dir.path().join("state"))
    }

    /// `timelines/<id>.jsonl` under the store's directory: the store keeps that path to itself.
    fn timeline_file(state: &std::path::Path, id: &str) -> PathBuf {
        state.join("timelines").join(format!("{id}.jsonl"))
    }

    /// A create on the mock provider whose answer settles at once, so a turn costs no sleeping.
    fn request(prompt: Option<&str>) -> CreateRequest {
        let mut feature_values = Map::new();
        feature_values.insert("mockAssistantResponse".into(), Value::from("done"));
        CreateRequest {
            provider: crate::mock::MOCK_ID.to_string(),
            cwd: std::env::temp_dir().display().to_string(),
            prompt: prompt.map(str::to_string),
            feature_values,
            ..CreateRequest::default()
        }
    }

    /// An agent with no prompt: idle, and holding no timeline row.
    async fn create_idle(m: &Manager) -> String {
        m.create(request(None)).await.unwrap().id
    }

    /// Wait until the agent is idle and its rows are on disk: `wait` answers on the generation
    /// bump, which [`Manager::on_event`] sends after it has written what it owed.
    async fn settled(m: &Manager, id: &str) {
        let out = m
            .wait(id, Some(Duration::from_secs(20)), false)
            .await
            .unwrap_or_else(|e| panic!("the turn of {id} never settled: {e:?}"));
        assert_eq!(out.final_snapshot.status, AgentStatus::Idle);
    }

    /// The resident window is bounded (LA-C169, P1-11A): past twice [`MAX_RESIDENT_ROWS`] the
    /// oldest rows go, and only what the store has not been given stays. What is owed is
    /// written and the timeline still reads back whole.
    #[tokio::test]
    async fn the_resident_window_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&dir);
        let id = create_idle(&m).await;
        // 1202 rows, the store written every hundred as a run would leave it.
        for i in 0..1202u64 {
            let item = TimelineItem::AssistantMessage {
                text: format!("m{i}"),
                message_id: None,
            };
            let mut agents = m.lock();
            let agent = agents.get_mut(&id).unwrap();
            m.append_row(agent, item, None);
            if (i + 1) % 100 == 0 {
                m.persist(agent);
            }
        }
        let (resident, loaded, durable) = {
            let agents = m.lock();
            let agent = agents.get(&id).unwrap();
            (agent.rows.clone(), agent.rows_loaded, agent.durable_seq)
        };
        assert!(loaded);
        assert!(
            resident.len() <= MAX_RESIDENT_ROWS * 2,
            "{} resident rows",
            resident.len()
        );
        assert!(
            resident.windows(2).all(|w| w[1].seq == w[0].seq + 1),
            "the window is the newest rows, in order"
        );
        assert_eq!(resident.first().map(|r| r.seq), Some(502));
        assert_eq!(resident.last().map(|r| r.seq), Some(1202));
        assert_eq!(durable, 1200, "the last hundred rows are still owed");
        assert_eq!(
            m.inner.store.load_rows(&id).unwrap().len(),
            1200,
            "what was owed reached the store, once"
        );
        // The window and what is owed together are the whole timeline.
        let (_, timeline) = m.timeline(&id, 0, 0).unwrap();
        assert_eq!(seqs(&timeline), (1..=1202).collect::<Vec<u64>>());
        // And the owed rows are written when they are taken.
        {
            let mut agents = m.lock();
            m.persist(agents.get_mut(&id).unwrap());
        }
        assert_eq!(m.inner.store.load_rows(&id).unwrap().len(), 1202);
    }

    /// [`Manager::timeline`] never hands back more than [`MAX_TIMELINE_RETURN`] rows, and reads
    /// what is not resident from the store instead of filling RAM with it (LA-C169, P1-11A).
    #[tokio::test]
    async fn the_timeline_return_is_capped() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&dir);
        let id = create_idle(&m).await;
        for seq in 1..=2500u64 {
            m.inner
                .store
                .append_row(&id, &row(seq, &format!("m{seq}")))
                .unwrap();
        }
        let (epoch, rows) = m.timeline(&id, 0, 0).unwrap();
        assert!(!epoch.is_empty());
        assert_eq!(rows.len(), MAX_TIMELINE_RETURN, "0 asks for the cap");
        assert_eq!(seqs(&rows).first(), Some(&1));
        assert_eq!(seqs(&rows).last(), Some(&(MAX_TIMELINE_RETURN as u64)));
        assert_eq!(
            m.timeline(&id, 0, 5000).unwrap().1.len(),
            MAX_TIMELINE_RETURN,
            "a bigger ask is capped too"
        );
        assert_eq!(seqs(&m.timeline(&id, 0, 5).unwrap().1), vec![1, 2, 3, 4, 5]);
        assert_eq!(
            seqs(&m.timeline(&id, 2495, 0).unwrap().1),
            (2496..=2500).collect::<Vec<u64>>()
        );
        assert_eq!(
            {
                let agents = m.lock();
                agents.get(&id).unwrap().rows.len()
            },
            0,
            "the rows were read from the store, not kept in RAM"
        );
    }

    /// A restart reads no timeline into RAM (LA-C169, P1-11A): the record comes back, the last
    /// sequence number is read, the timeline answers from the store, and the numbering carries
    /// on without reusing a sequence or writing a row twice.
    #[tokio::test]
    async fn a_restart_reads_no_timeline_into_ram() {
        let dir = tempfile::tempdir().unwrap();
        let id;
        let stored_before;
        {
            let m = manager(&dir);
            id = m.create(request(Some("first"))).await.unwrap().id;
            settled(&m, &id).await;
            stored_before = m.inner.store.load_rows(&id).unwrap();
            assert!(!stored_before.is_empty(), "the turn left rows");
            let (resident, loaded) = {
                let agents = m.lock();
                let agent = agents.get(&id).unwrap();
                (agent.rows.len(), agent.rows_loaded)
            };
            assert!(loaded, "the rows of a live agent are resident");
            assert_eq!(resident, stored_before.len());
            m.shutdown().await;
        }
        let m = manager(&dir);
        let (rows, loaded, durable) = {
            let agents = m.lock();
            let agent = agents.get(&id).unwrap();
            (agent.rows.len(), agent.rows_loaded, agent.durable_seq)
        };
        assert_eq!((rows, loaded), (0, false), "nothing is resident at startup");
        assert_eq!(
            durable,
            stored_before.last().map(|r| r.seq).unwrap_or(0),
            "the last sequence number is read"
        );
        let (_, timeline) = m.timeline(&id, 0, 0).unwrap();
        assert_eq!(
            seqs(&timeline),
            seqs(&stored_before),
            "the timeline still answers"
        );
        m.send(&id, "again", ActiveTurnBehavior::Interrupt)
            .await
            .unwrap();
        settled(&m, &id).await;
        let after = m.inner.store.load_rows(&id).unwrap();
        assert!(
            after.windows(2).all(|w| w[1].seq > w[0].seq),
            "the numbering continues: {:?}",
            seqs(&after)
        );
        assert!(
            after.len() > stored_before.len(),
            "new turn rows appended after restart: before={} after={}",
            stored_before.len(),
            after.len()
        );
        m.shutdown().await;
    }

    /// An agent that ended gives its rows back (LA-C169, P1-11A): they are on disk, RAM holds
    /// none of them, and a later read brings the window back.
    #[tokio::test]
    async fn an_ended_agent_gives_its_rows_back() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&dir);
        let id = m.create(request(Some("first"))).await.unwrap().id;
        settled(&m, &id).await;
        let stored = m.inner.store.load_rows(&id).unwrap();
        assert!(!stored.is_empty());
        m.archive(&id).await.unwrap();
        let (rows, loaded) = {
            let agents = m.lock();
            let agent = agents.get(&id).unwrap();
            (agent.rows.len(), agent.rows_loaded)
        };
        assert_eq!((rows, loaded), (0, false), "archiving gave the rows back");
        assert_eq!(
            m.inner.store.load_rows(&id).unwrap().len(),
            stored.len(),
            "they are on disk"
        );
        // A read brings the window back, and the rows it holds are the newest ones.
        m.hydrate(&id);
        let resident = {
            let agents = m.lock();
            let agent = agents.get(&id).unwrap();
            (agent.rows.clone(), agent.rows_loaded, agent.durable_seq)
        };
        assert!(resident.1);
        assert_eq!(seqs(&resident.0), seqs(&stored));
        assert_eq!(resident.2, stored.last().map(|r| r.seq).unwrap_or(0));
        // And they are not written a second time.
        {
            let mut agents = m.lock();
            m.persist(agents.get_mut(&id).unwrap());
        }
        assert_eq!(m.inner.store.load_rows(&id).unwrap().len(), stored.len());
    }

    /// A create and a turn are on disk when the call answers (LA-C169, P2-1): the record and
    /// its rows are written with the agents lock dropped, so a reader never waits on the writer.
    #[tokio::test]
    async fn a_new_agent_and_its_turn_are_on_disk_when_the_call_answers() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&dir);
        let id = m.create(request(Some("first"))).await.unwrap().id;
        let saved = m
            .inner
            .store
            .load_all()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .expect("the record is saved by create");
        assert_eq!(saved.provider, crate::mock::MOCK_ID);
        assert_eq!(saved.cwd, std::env::temp_dir().display().to_string());
        settled(&m, &id).await;
        let rows = m.inner.store.load_rows(&id).unwrap();
        assert!(!rows.is_empty(), "the turn's rows are written");
        assert!(
            rows.windows(2).all(|w| w[1].seq > w[0].seq),
            "in order: {:?}",
            seqs(&rows)
        );
        // The agent is not deleted under a write: a record written after a delete stays deleted.
        m.delete(&id).await.unwrap();
        assert!(
            m.inner.store.load_all().unwrap().iter().all(|r| r.id != id),
            "the delete is not overwritten"
        );
        assert!(!timeline_file(&dir.path().join("state"), &id).exists());
    }

    /// One maintenance pass (LA-C169, P1-11B): the workspace rows whose directory is gone go,
    /// the ended agents past their retention go with their timelines, the write-ahead log is
    /// checkpointed, and the live agents are left alone.
    #[tokio::test]
    async fn maintenance_prunes_what_the_host_no_longer_needs() {
        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("state");
        let m = manager_at(&store_dir);
        let live = create_idle(&m).await;
        let gone = dir.path().join("wt-gone");
        m.inner
            .store
            .save_workspace(&workspace("wks-gone", gone.to_str().unwrap()))
            .unwrap();
        let here = dir.path().join("wt-here");
        std::fs::create_dir(&here).unwrap();
        m.inner
            .store
            .save_workspace(&workspace("wks-here", here.to_str().unwrap()))
            .unwrap();
        // 205 ended agents from before the retention: the newest 200 are kept whatever their age.
        for i in 0..205u32 {
            let id = format!("agt-old-{i:03}");
            m.inner
                .store
                .save(&record(
                    &id,
                    AgentStatus::Closed,
                    &days_ago((310 - i) as i64),
                ))
                .unwrap();
            m.inner.store.append_row(&id, &row(1, "m")).unwrap();
        }
        let wal = store_dir.join("agents.db-wal");
        assert!(
            wal.metadata().unwrap().len() > 0,
            "the writes are in the log"
        );
        m.run_maintenance();
        assert_eq!(wal.metadata().unwrap().len(), 0, "the log was checkpointed");
        let workspaces: HashSet<String> = m
            .inner
            .store
            .load_workspaces()
            .unwrap()
            .iter()
            .map(|w| w.workspace_id.clone())
            .collect();
        assert!(
            !workspaces.contains("wks-gone"),
            "the row whose directory is gone went"
        );
        assert!(
            workspaces.contains("wks-here"),
            "the row whose directory is there stayed"
        );
        let left: HashSet<String> = m
            .inner
            .store
            .load_all()
            .unwrap()
            .iter()
            .map(|r| r.id.clone())
            .collect();
        assert_eq!(left.len(), 200, "the live agent and the newest 200");
        assert!(left.contains(&live));
        assert!(!left.contains("agt-old-005"));
        assert!(left.contains("agt-old-006"));
        assert!(
            !timeline_file(&store_dir, "agt-old-000").exists(),
            "the timeline of a dropped agent goes with it"
        );
        assert!(timeline_file(&store_dir, "agt-old-006").exists());
        // The live agent is untouched, in RAM and on disk.
        assert!(m.snapshot(&live).is_ok());
        let resident = {
            let agents = m.lock();
            let agent = agents.get(&live).unwrap();
            (agent.rows.len(), agent.rows_loaded)
        };
        assert!(resident.1, "a live agent keeps its window");
        assert_eq!(resident.0, 0);
    }

    /// The lane cooldown scan is a directory walk of the owner's cache, so it happens at most
    /// once per [`COOLDOWN_TTL`] (LA-C169, P3) and the polls of `GET /providers` reuse it.
    #[tokio::test]
    async fn the_lane_cooldown_scan_happens_once_per_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&dir);
        let first = m.lane_cooldowns_cached();
        let (scanned, cached) = {
            let c = m.inner.cooldowns.lock().unwrap();
            (c.scanned.is_some(), c.map.len())
        };
        assert!(scanned, "the first call walked the directory");
        assert_eq!(cached, first.len());
        let lane = "la-c169-cached-lane".to_string();
        {
            let mut c = m.inner.cooldowns.lock().unwrap();
            c.map.insert(
                lane.clone(),
                Cooldown {
                    cooling: true,
                    ..Default::default()
                },
            );
        }
        assert_eq!(
            m.lane_cooldowns_cached().get(&lane).map(|c| c.cooling),
            Some(true),
            "inside the TTL the cached scan is reused"
        );
        {
            m.inner.cooldowns.lock().unwrap().scanned = None;
        }
        assert!(
            !m.lane_cooldowns_cached().contains_key(&lane),
            "past the TTL the directory is walked again"
        );
    }

    #[tokio::test]
    async fn capabilities_reports_registered_acp_and_zcode_executables() {
        let dir = tempfile::tempdir().unwrap();
        let mistral_bin = dir.path().join("mistral-acp");
        let vibe_bin = dir.path().join("vibe-codecor-acp");
        let zcode_dir = dir.path().join("glm");
        std::fs::create_dir_all(&zcode_dir).unwrap();
        let zcode_entry = zcode_dir.join("zcode.cjs");
        let fake_node = dir.path().join("node");
        for f in [&mistral_bin, &vibe_bin, &zcode_entry, &fake_node] {
            std::fs::write(f, "#!/bin/sh\n").unwrap();
        }
        let providers: Vec<Arc<dyn Provider>> = vec![
            Arc::new(crate::providers::acp::AcpProvider {
                id: "mistral".into(),
                label: "Mistral".into(),
                bin: mistral_bin.clone(),
                args: Vec::new(),
                default_model: None,
                client_meta: None,
                registry: None,
                stall: None,
                error_log: None,
            }),
            Arc::new(crate::providers::acp::AcpProvider {
                id: "vibe".into(),
                label: "Mistral Vibe".into(),
                bin: vibe_bin.clone(),
                args: Vec::new(),
                default_model: None,
                client_meta: None,
                registry: None,
                stall: None,
                error_log: None,
            }),
            Arc::new(crate::providers::zcode::ZcodeProvider {
                node: fake_node,
                dir: zcode_dir,
                registry: None,
            }),
        ];
        let store = crate::store::Store::open(dir.path()).unwrap();
        let mgr = Manager::open_with(
            store,
            providers,
            crate::lane::LaneConfig::default(),
            Options::default(),
        )
        .unwrap();
        let caps = mgr.capabilities().await;
        let list = caps["providers"].as_array().unwrap();
        let by_id = |id: &str| list.iter().find(|p| p["id"] == id).unwrap();
        assert_eq!(by_id("mistral")["availabilityStatus"], "available");
        assert_eq!(
            by_id("mistral")["executablePath"],
            mistral_bin.display().to_string()
        );
        assert_eq!(by_id("vibe")["availabilityStatus"], "available");
        assert_eq!(
            by_id("vibe")["executablePath"],
            vibe_bin.display().to_string()
        );
        assert_eq!(by_id("zcode")["availabilityStatus"], "unsupported");
        assert_eq!(
            by_id("zcode")["executablePath"],
            zcode_entry.display().to_string()
        );
    }
}
