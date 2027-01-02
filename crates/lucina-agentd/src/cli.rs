//! `lagent`: the CLI. Commands, flags and `--json` output follow Paseo 0.13.2's
//! (`cli/dist/commands/agent/*.js`), so scripts and the differential tests can use
//! either. Errors print `{"error": {code, message}}` (JSON) or `Error: ...` and exit 1.

use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Parser, Subcommand};
use lucina_agents::curator::{curate_activity, CurateOptions};
use lucina_agents::external::SESSION_PROVIDER;
use lucina_agents::projection::project_rows;
use lucina_agents::{TimelineItem, TimelineRow};
use serde_json::{json, Value};

use crate::client::{Client, ClientError};
use crate::config::{default_socket, shorten_path};
use crate::router;

pub mod accounts;
mod attest;
mod device;
mod ids;
mod orch;
mod pipe;
mod rewind;
mod session;
mod term;
mod work;
mod ws;
mod ws_join;

#[derive(Parser, Debug)]
#[command(
    name = "lagent",
    about = "Lucina Agents: control coding agents from the command line",
    version
)]
pub struct Cli {
    /// Output format: table, json
    #[arg(short = 'o', long = "format", global = true, default_value = "table")]
    pub format: String,
    /// JSON output (alias for --format json)
    #[arg(long, global = true)]
    pub json: bool,
    /// Daemon socket (default: $LUCINA_AGENTD_SOCKET or $XDG_RUNTIME_DIR/lucina-agentd/agentd.sock)
    #[arg(long, global = true)]
    pub socket: Option<std::path::PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

// Parsed once per process; boxing `RunArgs` would only make the matches noisier.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Create and start an agent with a task
    Run(RunArgs),
    /// List agents. By default excludes archived agents.
    Ls(LsArgs),
    /// View agent activity/timeline
    Logs(LogsArgs),
    /// Attach to a running agent's output stream
    Attach { id: String },
    /// Send a message/task to an existing agent
    Send(SendArgs),
    /// Interrupt an agent if it is running (no-op for idle agents)
    Stop(TargetArgs),
    /// Wait for an agent to become idle
    Wait(WaitArgs),
    /// Archive an agent (soft-delete)
    Archive(ArchiveArgs),
    /// Restore an archived agent
    Unarchive { id: String },
    /// Delete an agent (interrupt if running, then hard-delete)
    Delete(TargetArgs),
    /// Show detailed information about an agent
    Inspect { id: String },
    /// List providers; `providers clear <provider>` clears a provider whose breaker tripped
    Providers(ProvidersArgs),
    /// Who would get the work right now, and why not the others
    Route(RouteArgs),
    /// Manage Antigravity Google accounts (usage, refresh, add, dirs, switch, remove)
    Accounts(accounts::AccountsArgs),
    /// Manage permission requests
    #[command(subcommand)]
    Permit(PermitCommand),
    /// Manage projects
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Manage workspaces
    #[command(subcommand)]
    Workspace(WorkspaceCommand),
    /// Clone a GitHub repo (owner/repo or URL) and register it as a workspace
    Clone(CloneArgs),
    /// Manage workspace terminals
    #[command(subcommand)]
    Terminal(term::TerminalCommand),
    /// Manage configured workspace scripts
    #[command(subcommand)]
    Script(term::ScriptCommand),
    /// Record agent hook activity (called by agent CLIs running in terminals)
    Hooks { agent: String, event: String },
    /// Manage schedules (recurring agent runs)
    #[command(subcommand)]
    Schedule(orch::ScheduleCommand),
    /// Recurring prompts to the calling agent (inside an agent)
    #[command(subcommand)]
    Heartbeat(orch::HeartbeatCommand),
    /// Search agents by title, workspace, branch or what was said
    Search(orch::SearchArgs),
    /// Make a subagent independent without stopping or moving it
    Detach { id: String },
    /// Take an agent back to an earlier user message: its conversation, its files, or both (Lucina only)
    Rewind(rewind::RewindArgs),
    /// Start a new agent from an agent's chat history (Lucina only)
    Fork(rewind::ForkArgs),
    /// Move a chat onto another model as one continuous thread (Lucina only)
    Swap(rewind::SwapArgs),
    /// The chats an agent is linked with, both directions (Lucina only)
    Peers(orch::PeersArgs),
    /// Link two chats so they talk to each other (Lucina only)
    LinkPeer(orch::LinkPeerArgs),
    /// Cut the link between two chats (Lucina only)
    UnlinkPeer(orch::UnlinkPeerArgs),
    /// Carry one chat's news into another, optionally linking them (Lucina only)
    Relay(orch::RelayArgs),
    /// Serve the agents' MCP tools on stdio (agentd attaches this to its agents)
    Mcp,
    /// Serve the Juno shell tool (`juno_bash`) on stdio, for CodeCor's Claude agents
    /// labelled `codecor.juno=bash` (every call asks the owner; see `juno_mcp`)
    JunoMcp,
    /// Serve the read-only browser research tools on stdio, for Qoder agents labelled
    /// `lucina.browser=true` (LucinaNet on tetris; see `browser_mcp`)
    BrowserMcp,
    /// Serve Lucina's system tools on stdio (computer, mail, notes, calendar,
    /// reminders, phone) for agents she started (`lucina.system=true`).
    SystemMcp,
    /// Tasks: one workspace from main per piece of work (Lucina only)
    #[command(subcommand)]
    Task(pipe::TaskCommand),
    /// Put a workspace's commits on main: queued, merged with a merge commit, gated, pushed, archived (Lucina only)
    Merge(pipe::MergeArgs),
    /// Deploy a runtime from main's tip through deploy-guard (Lucina only)
    Deploy(pipe::DeployArgs),
    /// Merge and deploy jobs (Lucina only)
    #[command(subcommand)]
    Job(pipe::JobCommand),
    /// Claude sessions working in Lucina workspaces, shown as agents (Lucina only)
    #[command(subcommand)]
    Session(session::SessionCommand),
    /// Device leases: iPhone, stick, Kindle, POCO (Lucina only)
    #[command(subcommand)]
    Device(pipe::DeviceCommand),
    /// Every workspace's state, the queue, leases and recent deploys (Lucina only)
    Board,
    /// Worker runs that go through `lane`: start, list, show and wait (Lucina only)
    #[command(subcommand)]
    Work(work::WorkCommand),
    /// Identifiers of runs, changes, versions and findings: issue, change state, list, import (Lucina only)
    #[command(subcommand)]
    Id(ids::IdCommand),
    /// Follow an id, or a commit, to the runs, lanes, models and briefs behind it (Lucina only)
    Trace(ids::TraceArgs),
    /// Which workspaces and main checkouts have processes running, and how much memory they use (Lucina only)
    Top,
    /// Record which model wrote commits, after checking their Co-Authored-By trailer (Lucina only)
    Attest(attest::AttestCli),
    /// The commit attribution ledger: show entries, verify its hash chain (Lucina only)
    #[command(subcommand)]
    Ledger(attest::LedgerCommand),
    /// Run one pipeline job (agentd starts this under the merge lock)
    #[command(hide = true)]
    PipelineExec { dir: std::path::PathBuf },
}

#[derive(Subcommand, Debug)]
pub enum ProjectCommand {
    /// Register a project directory
    Create { path: Option<String> },
    /// List projects
    Ls,
    /// Set display name
    Rename {
        id: String,
        name: Option<String>,
        #[arg(long)]
        reset: bool,
    },
    /// The checkout moved on disk (renamed, regrouped): the project and its workspaces follow
    Move {
        id: String,
        /// The checkout's new path
        #[arg(long)]
        path: String,
        #[arg(long)]
        name: Option<String>,
    },
    /// Delete a project and its workspaces
    Delete { id: String },
    /// Nest the projects that sit inside an umbrella project, in the store
    Organize {
        /// Print what would change, change nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Put a project under an umbrella project, or back at the top with --clear
    Parent {
        id: String,
        /// The umbrella project to nest it under
        parent: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    /// The memory a new agent on this project starts from
    Memory { id: String },
    /// Record a decision into the project's Lucinavira memory (its `.lucinavira` store)
    Remember {
        id: String,
        /// The decision
        decision: String,
        /// Why it won
        #[arg(long)]
        context: Option<String>,
        /// A file inside the project the decision is about
        #[arg(long)]
        file: Option<String>,
        /// Later sessions must surface this before proposing a change that drops it
        #[arg(long)]
        do_not_revert: bool,
    },
}

#[derive(Args, Debug, Default)]
pub struct WorktreeArgs {
    /// Worktree mode: branch-off, checkout-branch, or checkout-pr (default: branch-off)
    #[arg(long = "mode")]
    pub mode: Option<String>,
    /// Managed worktree path slug
    #[arg(long)]
    pub worktree_slug: Option<String>,
    /// New branch name (--mode branch-off)
    #[arg(long)]
    pub new_branch: Option<String>,
    /// Base ref (--mode branch-off)
    #[arg(long)]
    pub base: Option<String>,
    /// Existing branch (--mode checkout-branch)
    #[arg(long)]
    pub branch: Option<String>,
    /// Pull request number (--mode checkout-pr)
    #[arg(long)]
    pub pr_number: Option<String>,
    /// Forge for --mode checkout-pr (github)
    #[arg(long)]
    pub forge: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum WorkspaceCommand {
    /// Allow and run setup for a workspace
    Setup { id: String },
    /// Create a workspace
    Create {
        /// Workspace isolation: local or worktree
        #[arg(long)]
        isolation: String,
        /// Local directory or source checkout (default: current)
        #[arg(long)]
        path: Option<String>,
        /// Existing project id
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[command(flatten)]
        worktree: WorktreeArgs,
        /// Create a background workspace
        #[arg(long)]
        background: bool,
    },
    /// List active workspaces
    Ls {
        /// Include background workspaces
        #[arg(long)]
        background: bool,
    },
    /// Set a workspace's user-visible title
    Rename {
        id: String,
        title: Option<String>,
        /// Clear the title and revert to the branch or directory name
        #[arg(long)]
        reset: bool,
    },
    /// Archive a workspace and everything it owns
    Archive { id: String },
    /// Show a workspace's changes (Lucina only)
    Diff {
        id: String,
        /// all (default), uncommitted or base
        #[arg(long, default_value = "all")]
        mode: String,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        ignore_whitespace: bool,
    },
    /// List a workspace's files (Lucina only)
    Files { id: String, path: Option<String> },
    /// Print a file of a workspace (Lucina only)
    Cat { id: String, path: String },
    /// Git status of a workspace (Lucina only)
    Status { id: String },
    /// Remove worktrees whose branch is merged (Lucina only; also runs every 10 minutes)
    Sweep,
    /// Join duplicate active workspaces for the same folder (dry run by default)
    JoinDuplicates {
        /// Apply the join (backs up the store beside itself first)
        #[arg(long, conflicts_with = "dry_run")]
        apply: bool,
        /// Show what would be joined without changing anything (default)
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args, Debug)]
pub struct CloneArgs {
    pub repo: String,
    /// Parent directory
    #[arg(long)]
    pub dir: String,
    /// https or ssh
    #[arg(long)]
    pub protocol: Option<String>,
}

#[derive(Args, Debug)]
pub struct ProvidersArgs {
    #[command(subcommand)]
    pub command: Option<ProvidersCommand>,
}

#[derive(Subcommand, Debug)]
pub enum ProvidersCommand {
    /// Let agents start for a provider again after its breaker tripped (a turn failed on
    /// authentication, or on a quota): owner only
    Clear {
        /// Provider id
        provider: String,
    },
    /// Ask to be told when a provider that is out takes work again, and say what the watch holds;
    /// without a provider: everything the watch knows (VS-C130)
    Watch {
        /// Provider id, or a lane name
        provider: Option<String>,
    },
    /// Ask a provider the cheapest question now and say what it answered (owner only)
    Ask {
        /// Provider id, or a lane name
        provider: String,
    },
    /// The last providers that ran out and came back, with their times
    Log,
}

#[derive(Subcommand, Debug)]
pub enum PermitCommand {
    /// List all pending permissions
    Ls {
        /// Also list external requests (the Infisical broker's) (Lucina only)
        #[arg(long)]
        external: bool,
    },
    /// Allow a permission request (an `ext_` id answers an external request)
    Allow {
        /// Agent ID (or prefix), or an external request id
        agent: String,
        /// Permission request ID (optional if --all)
        req_id: Option<String>,
        /// Allow all pending permissions for this agent
        #[arg(long)]
        all: bool,
        /// Modified input parameters (JSON)
        #[arg(long)]
        input: Option<String>,
    },
    /// Deny a permission request (an `ext_` id answers an external request)
    Deny {
        /// Agent ID (or prefix), or an external request id
        agent: String,
        /// Permission request ID (optional if --all)
        req_id: Option<String>,
        /// Deny all pending permissions for this agent
        #[arg(long)]
        all: bool,
        /// Denial reason message
        #[arg(long)]
        message: Option<String>,
        /// Stop agent after denial
        #[arg(long)]
        interrupt: bool,
    },
    /// Auto-approve local agent tool requests while on (Lucina only)
    #[command(subcommand)]
    Auto(PermitAutoCommand),
}

#[derive(Subcommand, Debug)]
pub enum PermitAutoCommand {
    /// Turn approve-all on (also approves pending local agent tool requests)
    On,
    /// Turn approve-all off
    Off,
    /// Show whether approve-all is on or off
    Status,
}

#[derive(Args, Debug)]
pub struct RouteArgs {
    /// What sort of work it is: easy (also reading), build, plan, background
    #[arg(long, default_value = "build")]
    pub kind: String,
    #[arg(long)]
    pub cwd: Option<String>,
}

#[derive(Args, Debug)]
pub struct RunArgs {
    pub prompt: String,
    #[arg(long)]
    pub title: Option<String>,
    /// Agent provider, provider/model, or antigravity@<label>. Left out: the free agent with quota to
    /// spare takes it (`lagent route` shows which)
    #[arg(long, default_value = "auto")]
    pub provider: String,
    /// What sort of work it is: easy (also reading), build, plan, background [default: build]
    #[arg(long)]
    pub kind: Option<String>,
    /// Insist on the named provider although a free agent could take the work
    #[arg(long)]
    pub pin: bool,
    /// Antigravity account id or label
    #[arg(long)]
    pub account: Option<String>,
    /// Model id. `--provider claude` needs one: `claude-haiku-5-5` is the cheap one.
    #[arg(long)]
    pub model: Option<String>,
    /// Let a Claude run on an Opus, Sonnet or Fable model start: it costs money (VS-C149).
    #[arg(long)]
    pub allow_costly: bool,
    #[arg(long)]
    pub thinking: Option<String>,
    #[arg(long)]
    pub mode: Option<String>,
    #[arg(long)]
    pub cwd: Option<String>,
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub env: Vec<String>,
    #[arg(long = "label", value_name = "KEY=VALUE")]
    pub label: Vec<String>,
    /// Return right after creating the agent
    #[arg(long)]
    pub no_wait: bool,
    /// Deprecated alias of --no-wait (Paseo 0.12)
    #[arg(short = 'd', long)]
    pub background: bool,
    #[arg(long)]
    pub wait_timeout: Option<String>,
    #[arg(long)]
    pub idempotency_key: Option<String>,
    /// Run through a lane category (deep, routine, bulk) with quota fall-through;
    /// overrides --provider/--model
    #[arg(long)]
    pub chain: Option<String>,
    /// Proof command for the finished-run gate (default: `verify` in .lucina/agents.toml)
    #[arg(long)]
    pub verify: Option<String>,
    /// Run the proof through verify-gate (one at a time, memory-capped)
    #[arg(long)]
    pub heavy: bool,
    /// Send the gate's refusals back to the agent, up to N times
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub auto_fix: u32,
    /// Wait for the finished-run gate too, and print its result
    #[arg(long)]
    pub gate: bool,
    /// Preapprove an exact MCP tool (repeatable): SERVER/TOOL
    #[arg(long = "preapprove", value_name = "SERVER/TOOL")]
    pub preapprove: Vec<String>,
    /// Create a separate local or worktree workspace
    #[arg(long)]
    pub new_workspace: Option<String>,
    /// Legacy workspace isolation alias (a worktree with this slug)
    #[arg(long, hide = true)]
    pub worktree: Option<String>,
    /// Worktree mode: branch-off, checkout-branch, or checkout-pr
    #[arg(long)]
    pub worktree_mode: Option<String>,
    /// Managed worktree path slug
    #[arg(long)]
    pub worktree_slug: Option<String>,
    /// New branch name for branch-off mode
    #[arg(long)]
    pub new_branch: Option<String>,
    /// Base ref for branch-off mode
    #[arg(long)]
    pub base: Option<String>,
    /// Existing branch for checkout-branch mode
    #[arg(long)]
    pub branch: Option<String>,
    /// Pull request number for checkout-pr mode
    #[arg(long)]
    pub pr_number: Option<String>,
    /// Forge for checkout-pr mode
    #[arg(long)]
    pub forge: Option<String>,
    /// Run in an existing workspace (default: $LUCINA_WORKSPACE_ID inside an agent)
    #[arg(long)]
    pub workspace: Option<String>,
    /// Allow this run to edit a main checkout (the owner only; Lucina)
    #[arg(long)]
    pub allow_main_checkout: bool,
    /// Run on this host of the host table (`tetris`, `surya`, `nezopt`); the coordinator is local
    #[arg(long)]
    pub host: Option<String>,
}

#[derive(Args, Debug)]
pub struct LsArgs {
    /// Include archived agents
    #[arg(short = 'a', long)]
    pub all: bool,
    #[arg(long)]
    pub status: Option<String>,
    #[arg(long)]
    pub cwd: Option<String>,
    #[arg(long = "label", value_name = "KEY=VALUE")]
    pub label: Vec<String>,
    /// Only agents agentd runs itself, not the Claude sessions it shows (Lucina only)
    #[arg(long)]
    pub supervised: bool,
}

#[derive(Args, Debug)]
pub struct LogsArgs {
    pub id: String,
    #[arg(short = 'f', long)]
    pub follow: bool,
    #[arg(long)]
    pub tail: Option<String>,
    #[arg(long)]
    pub filter: Option<String>,
    /// Lucina only: show this provider subagent's activity (a Claude `Task`; id or unique
    /// prefix, as `lagent inspect` lists them) instead of the agent's.
    #[arg(long)]
    pub subagent: Option<String>,
}

#[derive(Args, Debug)]
pub struct SendArgs {
    pub id: String,
    pub prompt: Option<String>,
    #[arg(long = "prompt", id = "prompt_flag")]
    pub prompt_flag: Option<String>,
    #[arg(long)]
    pub no_wait: bool,
    /// interrupt (default) or steer
    #[arg(long)]
    pub behavior: Option<String>,
}

#[derive(Args, Debug)]
pub struct TargetArgs {
    pub id: Option<String>,
    #[arg(long)]
    pub all: bool,
    #[arg(long)]
    pub cwd: Option<String>,
}

#[derive(Args, Debug)]
pub struct WaitArgs {
    pub id: String,
    /// Maximum wait time (e.g. 30, 30s, 5m)
    #[arg(long)]
    pub timeout: Option<String>,
    /// Also wait for the finished-run gate (Lucina only)
    #[arg(long)]
    pub gate: bool,
}

#[derive(Args, Debug)]
pub struct ArchiveArgs {
    pub id: String,
    /// Archive a running agent (interrupts the active run first)
    #[arg(long)]
    pub force: bool,
}

/// A command failure, rendered like Paseo's `CommandError`.
#[derive(Debug)]
pub struct CmdError {
    pub code: String,
    pub message: String,
    pub details: Option<String>,
}

impl CmdError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        CmdError {
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    fn details(mut self, d: &str) -> Self {
        self.details = Some(d.into());
        self
    }
}

impl From<ClientError> for CmdError {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::Api { code, message, .. } => CmdError {
                code,
                message,
                details: None,
            },
            other => CmdError::new("DAEMON_UNREACHABLE", other.to_string()),
        }
    }
}

/// What a command prints: a value for `--json`, and the table/plain text.
pub struct Output {
    pub json: Option<Value>,
    pub text: String,
}

/// What `lagent run` refuses on the command line before it sends anything (VS-C149). A Claude run
/// without a model starts Opus 5.6, and Opus, Sonnet and Fable cost money, so those need
/// `--allow-costly`. Other providers are not looked at. The HTTP API and the apps are not either: the
/// check belongs to this command alone, and `--chain` names its own lanes and is not checked here.
fn costly_run_refusal(provider: &str, model: Option<&str>, allow_costly: bool) -> Option<CmdError> {
    let (provider, provider_model) = match provider.split_once('/') {
        Some((p, m)) if !m.is_empty() => (p, Some(m)),
        _ => (provider, None),
    };
    if provider != "claude" {
        return None;
    }
    let model = model.filter(|m| !m.trim().is_empty()).or(provider_model);
    match model {
        None => Some(CmdError::new(
            "MODEL_REQUIRED",
            "lagent run --provider claude needs --model: without one it starts Opus 5.6, which costs money. Use --model claude-haiku-5-5.",
        )),
        Some(m) => {
            let lower = m.to_ascii_lowercase();
            let costly = ["opus", "sonnet", "fable"].iter().any(|w| lower.contains(w));
            (costly && !allow_costly).then(|| {
                CmdError::new(
                    "COSTLY_MODEL",
                    format!("--model {m} costs money. Pass --allow-costly to run it, or use --model claude-haiku-5-5."),
                )
            })
        }
    }
}

fn parse_kind(s: &str) -> Result<router::Kind, CmdError> {
    router::Kind::parse(s).ok_or_else(|| {
        CmdError::new(
            "INVALID_KIND",
            format!("Unknown --kind {s}: one of {}", router::Kind::NAMES),
        )
    })
}

async fn routing(client: &Client, kind: router::Kind, cwd: &str) -> Result<Value, ClientError> {
    let cwd = crate::mcp::urlencode(cwd);
    client
        .get(&format!("/routing?kind={}&cwd={cwd}", kind.name()))
        .await
}

/// Why a run on the owner's subscription is not started by name: a free agent could take it (VS-C150).
/// A daemon that cannot say keeps the run as it was asked for.
async fn free_agent_waits(
    client: &Client,
    provider: &str,
    kind: router::Kind,
    cwd: &str,
) -> Option<String> {
    let v = routing(client, kind, cwd).await.ok()?;
    router::free_first(v["agents"].as_array()?, provider, kind)
}

fn parse_duration_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, mult) = if let Some(n) = s.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1000)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60_000)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3_600_000)
    } else {
        (s, 1000)
    };
    num.trim()
        .parse::<f64>()
        .ok()
        .filter(|n| *n > 0.0)
        .map(|n| (n * mult as f64) as u64)
}

fn kv(list: &[String], code: &str) -> Result<serde_json::Map<String, Value>, CmdError> {
    let mut map = serde_json::Map::new();
    for item in list {
        let (k, v) = item
            .split_once('=')
            .ok_or_else(|| CmdError::new(code, format!("Expected KEY=VALUE, got: {item}")))?;
        map.insert(k.to_string(), Value::String(v.to_string()));
    }
    Ok(map)
}

fn relative_time(iso: &str) -> String {
    let then = chrono::DateTime::parse_from_rfc3339(iso)
        .map(|d| d.timestamp())
        .unwrap_or(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let s = (now - then).max(0);
    if s < 60 {
        "just now".into()
    } else if s < 3600 {
        format!("{} minutes ago", s / 60)
    } else if s < 86400 {
        format!("{} hours ago", s / 3600)
    } else {
        format!("{} days ago", s / 86400)
    }
}

fn normalize_model(v: &Value) -> Option<String> {
    let s = v.as_str()?.trim();
    (!s.is_empty() && !s.eq_ignore_ascii_case("default")).then(|| s.to_string())
}

fn resolved_model(snap: &Value) -> Option<String> {
    normalize_model(&snap["runtimeInfo"]["model"]).or_else(|| normalize_model(&snap["model"]))
}

/// Paseo `toListItem`, enriched with Antigravity account label beside the provider and
/// non-mock run mode.
fn ls_item(snap: &Value) -> Value {
    let provider = snap["provider"].as_str().unwrap_or_default();
    let account_label = snap["labels"][crate::manager::ACCOUNT_LABEL_LABEL]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let provider_base = match account_label {
        Some(lbl) => format!("{provider}@{lbl}"),
        None => provider.to_string(),
    };
    let mut item = json!({
        "id": snap["id"],
        "shortId": snap["id"].as_str().unwrap_or_default().chars().take(7).collect::<String>(),
        "name": snap["title"].as_str().unwrap_or("-"),
        "provider": match resolved_model(snap) {
            Some(m) => format!("{provider_base}/{m}"),
            None => provider_base,
        },
        "thinking": snap["effectiveThinkingOptionId"].as_str().unwrap_or("auto"),
        "status": snap["status"],
        "cwd": shorten_path(snap["cwd"].as_str().unwrap_or_default()),
        "created": relative_time(snap["createdAt"].as_str().unwrap_or_default()),
    });
    if provider != "mock" {
        if let Some(mode) = snap["currentModeId"].as_str() {
            item["mode"] = json!(mode);
        }
    }
    item
}

/// Paseo `toInspectData`.
fn inspect_data(snap: &Value) -> Value {
    let mut data = inspect_paseo(snap);
    // Lucina only, and only once a run was gated (Paseo's key set stays the same).
    if !snap["gate"].is_null() {
        data["Gate"] = snap["gate"].clone();
    }
    // Likewise the guidelines version, only for a run that was given one (LA-C082).
    if !snap["guidelinesHash"].is_null() {
        data["GuidelinesHash"] = snap["guidelinesHash"].clone();
    }
    if !snap["projectMemoryHash"].is_null() {
        data["ProjectMemoryHash"] = snap["projectMemoryHash"].clone();
    }
    data
}

fn inspect_paseo(snap: &Value) -> Value {
    let usage = &snap["lastUsage"];
    let caps = &snap["capabilities"];
    let num = |v: &Value| if v.is_number() { v.clone() } else { json!(0) };
    let flag = |v: &Value| Value::Bool(v.as_bool().unwrap_or(false));
    json!({
        "Id": snap["id"],
        "Name": snap["title"].as_str().unwrap_or("-"),
        "Provider": snap["provider"],
        "Model": resolved_model(snap).unwrap_or_else(|| "-".into()),
        "Thinking": snap["effectiveThinkingOptionId"].as_str().unwrap_or("auto"),
        "Status": snap["status"],
        "Archived": !snap["archivedAt"].is_null(),
        "ArchivedAt": snap["archivedAt"],
        "Mode": snap["currentModeId"].as_str().unwrap_or("default"),
        "Cwd": snap["cwd"],
        "CreatedAt": snap["createdAt"],
        "UpdatedAt": snap["updatedAt"],
        "LastUsage": if usage.is_object() { json!({
            "InputTokens": num(&usage["inputTokens"]),
            "OutputTokens": num(&usage["outputTokens"]),
            "CachedTokens": num(&usage["cachedInputTokens"]),
            "CostUsd": num(&usage["totalCostUsd"]),
        }) } else { Value::Null },
        "Capabilities": if caps.is_object() { json!({
            "Streaming": flag(&caps["supportsStreaming"]),
            "Persistence": flag(&caps["supportsSessionPersistence"]),
            "DynamicModes": flag(&caps["supportsDynamicModes"]),
            "McpServers": flag(&caps["supportsMcpServers"]),
        }) } else { Value::Null },
        "AvailableModes": snap["availableModes"].as_array().map(|m| m.iter().map(|x| json!({"id": x["id"], "label": x["label"]})).collect::<Vec<_>>()),
        "PendingPermissions": snap["pendingPermissions"].as_array().map(|p| p.iter().map(|x| json!({"id": x["id"], "tool": x["name"].as_str().unwrap_or("unknown")})).collect::<Vec<_>>()).unwrap_or_default(),
        "Worktree": snap["labels"]["lucina.worktree"],
        "ParentAgentId": snap["labels"][crate::manager::PARENT_LABEL],
    })
}

fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            widths[i] = widths[i].max(c.chars().count());
        }
    }
    let line = |cells: Vec<String>| {
        cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c:<w$}", w = widths[i]))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_string()
    };
    let mut out = vec![line(headers.iter().map(|h| h.to_string()).collect())];
    out.extend(rows.iter().map(|r| line(r.clone())));
    out.join("\n")
}

fn s(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

/// The BREAKER column of `lagent providers` from a provider's `breaker` (see
/// `manager/breaker.rs`): a provider the daemon reports no breaker for reads as closed.
fn breaker_cell(b: &Value) -> String {
    if b["state"] != "open" {
        return "closed".into();
    }
    let mut out = format!("open: {} since {}", s(&b["reason"]), s(&b["since"]));
    if b["until"] != Value::Null {
        out.push_str(&format!(" until {}", s(&b["until"])));
    }
    out
}

/// The `WATCH` cell of `lagent providers` from a provider's `watch` (see
/// `manager/provider_back.rs`, VS-C130): what is out, when it should be back, when it was last
/// asked, or when it came back.
fn watch_cell(w: &Value) -> String {
    if !w.is_object() {
        return "-".into();
    }
    if w["outSince"] == Value::Null {
        return format!("back since {}", s(&w["backSince"]));
    }
    let mut out = format!("out since {}", s(&w["outSince"]));
    if w["expectedBack"] != Value::Null {
        out.push_str(&format!(", back about {}", s(&w["expectedBack"])));
    }
    if w["lastAsked"] != Value::Null {
        out.push_str(&format!(", asked {}", s(&w["lastAsked"])));
    }
    if w["deadLogin"] == true {
        out.push_str(" — sign in");
    }
    out
}

/// Renders the `ACCOUNTS` cell for `lagent providers` (e.g. `"3 of 4 accounts free"` for
/// Antigravity, `"-"` for single-account providers).
pub fn provider_accounts_cell(p: &Value) -> String {
    let Some(summary) = p.get("accountsSummary").filter(|s| s.is_object()) else {
        return "-".into();
    };
    let free = summary["freeNow"].as_u64().unwrap_or(0);
    let total = summary["total"].as_u64().unwrap_or(0);
    format!("{free} of {total} accounts free")
}

fn single(v: Value, keys: &[&str]) -> Output {
    let rows: Vec<Vec<String>> = vec![keys.iter().map(|k| s(&v[*k])).collect()];
    let headers: Vec<String> = keys.iter().map(|k| upper_snake(k)).collect();
    let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
    Output {
        text: table(&headers, &rows),
        json: Some(v),
    }
}

fn upper_snake(k: &str) -> String {
    let mut out = String::new();
    for c in k.chars() {
        if c.is_uppercase() {
            out.push(' ');
        }
        out.push(c.to_ascii_uppercase());
    }
    out
}

/// Projected timeline items (Paseo `fetchProjectedTimelineItems`).
async fn projected_items(
    client: &Client,
    id: &str,
    subagent: Option<&str>,
) -> Result<Vec<TimelineItem>, CmdError> {
    let path = match subagent {
        Some(sub) => format!("/agents/{id}/provider-subagents/{sub}/timeline"),
        None => format!("/agents/{id}/timeline"),
    };
    let v = client.get(&path).await?;
    let rows: Vec<TimelineRow> = serde_json::from_value(v["rows"].clone())
        .map_err(|e| CmdError::new("BAD_RESPONSE", e.to_string()))?;
    Ok(project_rows(&rows).into_iter().map(|e| e.item).collect())
}

/// Paseo `matchesFilter`.
fn matches_filter(item: &TimelineItem, filter: Option<&str>) -> bool {
    let Some(f) = filter else { return true };
    let f = f.to_lowercase();
    let t = item.kind();
    match f.as_str() {
        "tools" => t == "tool_call",
        "text" => matches!(t, "user_message" | "assistant_message" | "reasoning"),
        "errors" => t == "error",
        "permissions" => t.contains("permission"),
        _ => t.contains(&f),
    }
}

/// Paseo `formatAgentActivityTranscript`.
fn transcript(items: &[TimelineItem], tail: Option<usize>) -> String {
    if tail == Some(0) {
        return String::new();
    }
    curate_activity(
        items,
        &CurateOptions {
            max_items: tail.unwrap_or(0),
            ..CurateOptions::default()
        },
    )
}

/// How a command words "no such agent" (Paseo's differ per command).
#[derive(Clone, Copy)]
enum NotFound {
    /// logs, stop, delete, send, wait: "No agent found matching: <id>".
    Matching,
    /// inspect, archive: "Agent not found: <id>".
    Plain,
}

async fn resolve_as(client: &Client, id: &str, style: NotFound) -> Result<Value, CmdError> {
    client
        .get(&format!("/agents/{id}"))
        .await
        .map_err(|e| match e {
            ClientError::Api { status: 404, .. } => match style {
                NotFound::Matching => {
                    CmdError::new("AGENT_NOT_FOUND", format!("No agent found matching: {id}"))
                        .details("Use `lagent ls` to list available agents")
                }
                NotFound::Plain => {
                    CmdError::new("AGENT_NOT_FOUND", format!("Agent not found: {id}"))
                        .details("Use \"lagent ls\" to list available agents")
                }
            },
            other => other.into(),
        })
}

async fn resolve(client: &Client, id: &str) -> Result<Value, CmdError> {
    resolve_as(client, id, NotFound::Matching).await
}

async fn wait_for(
    client: &Client,
    id: &str,
    timeout_ms: u64,
    gate: bool,
) -> Result<Value, CmdError> {
    Ok(client
        .post(
            &format!("/agents/{id}/wait?timeoutMs={timeout_ms}&gate={gate}"),
            &json!({}),
        )
        .await?)
}

/// Paseo `permitLsSchema` items.
fn permit_item(agent: &Value, p: &Value) -> Value {
    let agent_id = agent["id"].as_str().unwrap_or_default();
    json!({
        "id": p["id"],
        "agentId": agent_id,
        "agentShortId": agent_id.chars().take(7).collect::<String>(),
        "name": p["name"],
        "description": p["description"].as_str().unwrap_or("-"),
    })
}

/// Paseo `toPermissionResponseItem`.
fn permit_result(agent_id: &str, p: &Value, result: &str) -> Value {
    json!({
        "requestId": p["id"],
        "agentId": agent_id,
        "agentShortId": agent_id.chars().take(7).collect::<String>(),
        "name": p["name"],
        "result": result,
    })
}

fn permit_output(items: Vec<Value>) -> Output {
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|i| {
            vec![
                s(&i["requestId"]).chars().take(8).collect(),
                s(&i["agentShortId"]),
                s(&i["name"]),
                s(&i["result"]),
            ]
        })
        .collect();
    Output {
        text: table(&["REQUEST ID", "AGENT", "TOOL", "RESULT"], &rows),
        json: Some(Value::Array(items)),
    }
}

/// `lagent permit allow|deny` (Paseo `createAllowCommand` / `createDenyCommand`).
async fn permit_answer(
    client: &Client,
    agent: &str,
    req_id: Option<&str>,
    all: bool,
    response: Value,
    deny: bool,
) -> Result<Output, CmdError> {
    let result = if deny { "denied" } else { "allowed" };
    if agent.starts_with("ext_") {
        let body = json!({"behavior": response["behavior"], "message": response["message"]});
        let v = client.post(&format!("/permissions/{agent}"), &body).await?;
        let item = json!({"requestId": v["id"], "agentId": v["source"], "agentShortId": v["source"], "name": v["title"], "result": result});
        return Ok(permit_output(vec![item]));
    }
    if deny && !all && req_id.is_none() {
        return Err(CmdError::new(
            "MISSING_ARGUMENT",
            "Request ID is required unless --all is specified",
        )
        .details(
            "Usage: lagent permit deny <agent> <req_id> or lagent permit deny <agent> --all",
        ));
    }
    let snap = resolve_as(client, agent, NotFound::Plain).await?;
    let agent_id = snap["id"].as_str().unwrap_or_default().to_string();
    let pending = snap["pendingPermissions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if pending.is_empty() {
        return Err(CmdError::new(
            "NO_PENDING_PERMISSIONS",
            format!(
                "No pending permissions for agent {}",
                &agent_id[..agent_id.len().min(7)]
            ),
        ));
    }
    let chosen: Vec<Value> = match req_id.filter(|_| !all) {
        None => pending.clone(),
        Some(r) => match pending.iter().find(|p| {
            p["id"]
                .as_str()
                .is_some_and(|id| id == r || id.starts_with(r))
        }) {
            Some(p) => vec![p.clone()],
            None => {
                let ids: Vec<String> = pending
                    .iter()
                    .map(|p| s(&p["id"]).chars().take(8).collect())
                    .collect();
                return Err(CmdError::new(
                    "PERMISSION_NOT_FOUND",
                    format!("Permission request not found: {r}"),
                )
                .details(&format!("Available requests: {}", ids.join(", "))));
            }
        },
    };
    let mut items = Vec::new();
    for p in &chosen {
        let rid = s(&p["id"]);
        match client
            .post(&format!("/agents/{agent_id}/permissions/{rid}"), &response)
            .await
        {
            Ok(_) => items.push(permit_result(&agent_id, p, result)),
            Err(ClientError::Api { code, message, .. })
                if code == "PERMISSION_FORBIDDEN"
                    || code == "PERMISSION_EXPIRED"
                    || code == "PERMISSION_ALREADY_ANSWERED" =>
            {
                return Err(CmdError::new(&code, message));
            }
            Err(e) => {
                return Err(CmdError::new(
                    "PERMISSION_RESPONSE_UNCONFIRMED",
                    format!("Permission response unconfirmed for request {rid}: {e}"),
                )
                .details(
                    "Use \"lagent permit ls\" to check whether the request is still pending",
                ));
            }
        }
    }
    Ok(permit_output(items))
}

/// Agents selected by an id, `--all` or `--cwd` (Paseo stop/delete).
async fn targets(client: &Client, args: &TargetArgs) -> Result<Vec<Value>, CmdError> {
    if args.id.is_none() && !args.all && args.cwd.is_none() {
        return Err(CmdError::new(
            "MISSING_ARGUMENT",
            "Agent ID required unless --all or --cwd is specified",
        ));
    }
    if let Some(id) = &args.id {
        return Ok(vec![resolve(client, id).await?]);
    }
    let all = client.get("/agents?archived=true").await?;
    let agents = all["agents"].as_array().cloned().unwrap_or_default();
    Ok(agents
        .into_iter()
        .filter(|a| a["archivedAt"].is_null())
        .filter(|a| match &args.cwd {
            Some(cwd) => a["cwd"].as_str().is_some_and(|c| {
                c == cwd || c.starts_with(&format!("{}/", cwd.trim_end_matches('/')))
            }),
            None => true,
        })
        .collect())
}

pub async fn run(cli: &Cli) -> Result<Output, CmdError> {
    let socket = match cli.socket.clone() {
        Some(s) => s,
        None => default_socket().map_err(|e| CmdError::new("NO_SOCKET", e))?,
    };
    let client = Client::new(socket);
    match &cli.command {
        Command::Run(a) => {
            let wait = !a.no_wait && !a.background;
            let timeout_ms = match &a.wait_timeout {
                Some(t) => parse_duration_ms(t).ok_or_else(|| {
                    CmdError::new("INVALID_TIMEOUT", "Invalid --wait-timeout value")
                })?,
                None => 0,
            };
            let cwd = match &a.cwd {
                Some(c) => c.clone(),
                None => std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| ".".into()),
            };
            if a.prompt.trim().is_empty() {
                return Err(CmdError::new("MISSING_PROMPT", "A prompt is required")
                    .details("Usage: lagent run [options] <prompt>"));
            }
            let kind = parse_kind(a.kind.as_deref().unwrap_or_default())?;
            if a.chain.is_none() {
                if let Some(refusal) =
                    costly_run_refusal(&a.provider, a.model.as_deref(), a.allow_costly)
                {
                    return Err(refusal);
                }
            }
            if a.chain.is_none() && !a.pin && a.provider != "auto" {
                if let Some(why) = free_agent_waits(&client, &a.provider, kind, &cwd).await {
                    return Err(CmdError::new("FREE_AGENT_OPEN", why));
                }
            }
            let (workspace_id, cwd) = ws::for_run(&client, a, &cwd).await?;
            let body = json!({
                "provider": a.provider,
                "account": a.account,
                "model": a.model,
                "cwd": cwd,
                "workspaceId": workspace_id,
                "allowMainCheckout": a.allow_main_checkout,
                "prompt": a.prompt,
                "title": a.title,
                "labels": kv(&a.label, "INVALID_LABEL")?,
                "env": kv(&a.env, "INVALID_ENV")?,
                "modeId": a.mode,
                "thinkingOptionId": a.thinking,
                "idempotencyKey": a.idempotency_key,
                "chain": a.chain,
                "kind": kind.name(),
                "verify": a.verify,
                "verifyHeavy": a.heavy,
                "autoFix": a.auto_fix,
                "host": a.host,
            });
            let mut body = body;
            if !a.preapprove.is_empty() {
                let mut grants = Vec::new();
                for g in &a.preapprove {
                    match g.split_once('/') {
                        Some((server, tool)) if !server.is_empty() && !tool.is_empty() => {
                            grants.push(json!({"kind": "mcp", "server": server, "tool": tool}))
                        }
                        _ => {
                            return Err(CmdError::new(
                                "INVALID_PREAPPROVE",
                                format!("Invalid --preapprove value: {g} (expected SERVER/TOOL)"),
                            ));
                        }
                    }
                }
                body["toolPolicy"] = json!({"preapproved": grants});
            }
            let created = client.post("/agents", &body).await.map_err(|e| match e {
                ClientError::Api { code, message, .. } if code != "AGENT_NOT_FOUND" => CmdError {
                    code: "AGENT_CREATE_FAILED".into(),
                    message: format!("Failed to create agent: {message}"),
                    details: Some(code),
                },
                other => other.into(),
            })?;
            let id = created["id"].as_str().unwrap_or_default().to_string();
            if workspace_id.is_none() {
                ws::announce_run_workspace(&client, &created).await;
            }
            let (agent, status) = if wait {
                let state = wait_for(&client, &id, timeout_ms, a.gate).await?;
                let status = match state["status"].as_str().unwrap_or("idle") {
                    "idle" => "completed".to_string(),
                    other => other.to_string(),
                };
                (state["final"].clone(), status)
            } else {
                let st = if created["status"] == "running" {
                    "running"
                } else {
                    "created"
                };
                (created, st.to_string())
            };
            let mut result = json!({
                "agentId": agent["id"],
                "status": status,
                "provider": agent["provider"],
                "cwd": agent["cwd"],
                "title": agent["title"],
            });
            if a.gate && wait {
                result["gate"] = agent["gate"].clone();
                result["verdict"] = agent["gate"]["verdict"].clone();
                return Ok(single(
                    result,
                    &["agentId", "status", "provider", "cwd", "title", "verdict"],
                ));
            }
            Ok(single(
                result,
                &["agentId", "status", "provider", "cwd", "title"],
            ))
        }
        Command::Ls(a) => {
            let v = client.get(&format!("/agents?archived={}", a.all)).await?;
            let mut agents: Vec<Value> = v["agents"].as_array().cloned().unwrap_or_default();
            if !a.all {
                agents.retain(|x| x["archivedAt"].is_null());
            }
            if a.supervised {
                agents.retain(|x| x["provider"] != SESSION_PROVIDER);
            }
            if let Some(st) = &a.status {
                agents.retain(|x| x["status"] == st.as_str());
            }
            if let Some(cwd) = &a.cwd {
                agents.retain(|x| {
                    x["cwd"].as_str().is_some_and(|c| {
                        c == cwd || c.starts_with(&format!("{}/", cwd.trim_end_matches('/')))
                    })
                });
            }
            let labels = kv(&a.label, "INVALID_LABEL")?;
            agents.retain(|x| labels.iter().all(|(k, v)| x["labels"][k] == *v));
            let order = |st: &Value| match st.as_str() {
                Some("running") => 0,
                Some("idle") => 1,
                _ => 999,
            };
            agents.sort_by(|x, y| {
                order(&x["status"])
                    .cmp(&order(&y["status"]))
                    .then_with(|| y["createdAt"].as_str().cmp(&x["createdAt"].as_str()))
            });
            let items: Vec<Value> = agents.iter().map(ls_item).collect();
            let rows: Vec<Vec<String>> = agents
                .iter()
                .zip(items.iter())
                .map(|(snap, i)| {
                    let mode = snap["currentModeId"].as_str().unwrap_or("-").to_string();
                    vec![
                        s(&i["shortId"]),
                        s(&i["name"]),
                        s(&i["provider"]),
                        mode,
                        s(&i["thinking"]),
                        s(&i["status"]),
                        s(&i["cwd"]),
                        s(&i["created"]),
                    ]
                })
                .collect();
            // One line the list cannot say: the runs that go through `lane` are not in it.
            // `--json` keeps Paseo's shape, so the count only ever goes on the text.
            let counts = client.get("/agents/summary").await.ok();
            let running = counts.as_ref().and_then(|c| c["running"].as_u64());
            let queued = counts.as_ref().and_then(|c| c["queued"].as_u64());
            let partial = counts
                .as_ref()
                .and_then(|c| c["partial"].as_bool())
                .unwrap_or(false);
            let text = table(
                &[
                    "AGENT ID", "NAME", "PROVIDER", "MODE", "THINKING", "STATUS", "CWD", "CREATED",
                ],
                &rows,
            );
            Ok(Output {
                text: match (running, queued) {
                    (Some(r), Some(q)) => {
                        let part = if partial { " (partial)" } else { "" };
                        format!("{r} running · {q} queued{part}\n{text}")
                    }
                    _ => text,
                },
                json: Some(Value::Array(items)),
            })
        }
        Command::Logs(a) => {
            let agent = resolve(&client, &a.id).await?;
            let id = agent["id"].as_str().unwrap_or_default().to_string();
            let tail = match &a.tail {
                Some(t) => Some(t.parse::<usize>().map_err(|_| {
                    CmdError::new("INVALID_TAIL", format!("Invalid --tail value: {t}"))
                })?),
                None => None,
            };
            if a.follow && a.subagent.is_some() {
                return Err(CmdError::new(
                    "INVALID_ARGUMENT",
                    "--follow is not supported with --subagent",
                ));
            }
            let items: Vec<TimelineItem> = projected_items(&client, &id, a.subagent.as_deref())
                .await?
                .into_iter()
                .filter(|i| matches_filter(i, a.filter.as_deref()))
                .collect();
            if a.follow {
                let existing = transcript(&items, Some(tail.unwrap_or(10)));
                if !existing.is_empty() && existing != "No activity to display." {
                    println!("{existing}");
                }
                println!("\n--- Following logs (Ctrl+C to stop) ---\n");
                follow(&client, &id, a.filter.clone(), false).await?;
                return Ok(Output {
                    json: None,
                    text: String::new(),
                });
            }
            Ok(Output {
                json: None,
                text: transcript(&items, tail),
            })
        }
        Command::Attach { id } => {
            let agent = resolve(&client, id).await?;
            let id = agent["id"].as_str().unwrap_or_default().to_string();
            follow(&client, &id, None, true).await?;
            Ok(Output {
                json: None,
                text: String::new(),
            })
        }
        Command::Send(a) => {
            let prompt = match (&a.prompt, &a.prompt_flag) {
                (Some(_), Some(_)) => {
                    return Err(CmdError::new(
                        "CONFLICTING_PROMPT_INPUT",
                        "Provide exactly one of prompt argument, --prompt, or --prompt-file",
                    ));
                }
                (Some(p), None) | (None, Some(p)) => p.clone(),
                (None, None) => {
                    return Err(CmdError::new("MISSING_PROMPT", "A prompt is required"));
                }
            };
            let agent = resolve(&client, &a.id).await?;
            let id = agent["id"].as_str().unwrap_or_default().to_string();
            let is_session = agent["provider"] == SESSION_PROVIDER;
            let behavior = a.behavior.clone().unwrap_or_else(|| "interrupt".into());
            client
                .post(
                    &format!("/agents/{id}/send"),
                    &json!({"prompt": prompt, "activeTurnBehavior": behavior}),
                )
                .await
                .map_err(|e| {
                    CmdError::new("SEND_FAILED", format!("Failed to send message: {e}"))
                })?;
            let result = if is_session {
                json!({"agentId": id, "status": "queued", "message": "Queued: the Claude session reads it at its next tool call or prompt, or wakes up for it when idle. Nothing waits for an answer here."})
            } else if a.no_wait {
                json!({"agentId": a.id, "status": "sent", "message": "Message sent, not waiting for completion"})
            } else {
                let state = wait_for(&client, &id, 600_000, false).await?;
                match state["status"].as_str() {
                    Some("timeout") => {
                        json!({"agentId": id, "status": "timeout", "message": "Timed out waiting for agent to finish"})
                    }
                    Some("permission") => {
                        json!({"agentId": id, "status": "permission", "message": "Agent is waiting for permission"})
                    }
                    Some("error") => {
                        json!({"agentId": id, "status": "error", "message": state["error"].as_str().unwrap_or("Agent finished with error")})
                    }
                    _ => {
                        json!({"agentId": id, "status": "completed", "message": "Agent completed processing the message"})
                    }
                }
            };
            Ok(single(result, &["agentId", "status", "message"]))
        }
        Command::Stop(a) => {
            let agents = targets(&client, a).await?;
            if let [one] = agents.as_slice() {
                if one["provider"] == SESSION_PROVIDER {
                    return Err(CmdError::new(
                        "NOT_SUPERVISED",
                        format!(
                            "{} is a Claude session on {}, not a run Lucina Agents supervises: it can't be stopped from here. `lagent send` leaves it a message.",
                            s(&one["id"]).chars().take(7).collect::<String>(),
                            s(&one["host"])
                        ),
                    ));
                }
            }
            let mut stopped = Vec::new();
            for agent in agents {
                let id = agent["id"].as_str().unwrap_or_default().to_string();
                // `Manager::stop` interrupts the turn and kills the agent's terminals "also when it
                // was idle", so every supervised agent is asked; only a running turn is counted as
                // stopped, so an idle one leaves the output as it was.
                if agent["provider"] == SESSION_PROVIDER {
                    continue;
                }
                match client.post(&format!("/agents/{id}/stop"), &json!({})).await {
                    Ok(v) if v["stopped"] == true => stopped.push(Value::String(id)),
                    Ok(_) => {}
                    Err(e) => eprintln!(
                        "Warning: Failed to stop agent {}: {e}",
                        &id[..id.len().min(7)]
                    ),
                }
            }
            let result = json!({"stoppedCount": stopped.len(), "agentIds": stopped});
            Ok(single(result, &["stoppedCount", "agentIds"]))
        }
        Command::Wait(a) => {
            let agent = resolve(&client, &a.id).await?;
            let id = agent["id"].as_str().unwrap_or_default().to_string();
            let (timeout_ms, label) = match &a.timeout {
                Some(t) => {
                    let ms = parse_duration_ms(t)
                        .ok_or_else(|| CmdError::new("INVALID_TIMEOUT", "Invalid timeout value"))?;
                    let secs = ms / 1000;
                    (
                        ms,
                        Some(format!("{secs} second{}", if secs == 1 { "" } else { "s" })),
                    )
                }
                None => (0, None),
            };
            let state = wait_for(&client, &id, timeout_ms, a.gate).await?;
            let recent = projected_items(&client, &id, None)
                .await
                .ok()
                .map(|items| transcript(&items, Some(5)));
            let with_recent = |msg: String| match recent.as_deref().filter(|t| !t.trim().is_empty())
            {
                Some(t) => format!("{msg}\nLast 5 activity items:\n{t}"),
                None => msg,
            };
            let result = match state["status"].as_str() {
                Some("timeout") => {
                    let msg = match &label {
                        Some(l) => format!(
                            "Agent did not finish within {l}. Run `lagent wait {id}` again to keep waiting."
                        ),
                        None => format!(
                            "Agent wait timed out. Run `lagent wait {id}` again to keep waiting."
                        ),
                    };
                    json!({"agentId": id, "status": "timeout", "message": with_recent(msg)})
                }
                Some("permission") => {
                    let kind = state["final"]["pendingPermissions"][0]["kind"]
                        .as_str()
                        .map(str::to_string);
                    let msg = match kind {
                        Some(k) => format!("Agent is waiting for permission: {k}"),
                        None => "Agent is waiting for permission".into(),
                    };
                    json!({"agentId": id, "status": "permission", "message": msg})
                }
                Some("error") => {
                    json!({"agentId": id, "status": "error", "message": state["error"].as_str().unwrap_or("Agent finished with error")})
                }
                _ => {
                    json!({"agentId": id, "status": "idle", "message": with_recent("Agent is idle.".into())})
                }
            };
            Ok(single(result, &["agentId", "status", "message"]))
        }
        Command::Archive(a) => {
            let agent = resolve_as(&client, &a.id, NotFound::Plain).await?;
            let id = agent["id"].as_str().unwrap_or_default().to_string();
            let short = &id[..id.len().min(7)];
            if !agent["archivedAt"].is_null() {
                return Err(CmdError::new(
                    "AGENT_ALREADY_ARCHIVED",
                    format!("Agent {short} is already archived"),
                ));
            }
            // A Claude session's refusal comes from the daemon, which knows if it is live.
            if agent["status"] == "running" && !a.force && agent["provider"] != SESSION_PROVIDER {
                return Err(CmdError::new("AGENT_RUNNING", format!("Agent {short} is currently running")).details(
                    "Use --force to archive a running agent (it will interrupt the active run), or stop it first with: lagent stop. Use lagent delete to hard-delete it.",
                ));
            }
            let v = client
                .post(&format!("/agents/{id}/archive"), &json!({}))
                .await
                .map_err(|e| {
                    CmdError::new("ARCHIVE_FAILED", format!("Failed to archive agent: {e}"))
                })?;
            Ok(single(
                json!({"agentId": id, "status": "archived", "archivedAt": v["archivedAt"]}),
                &["agentId", "status", "archivedAt"],
            ))
        }
        Command::Unarchive { id } => {
            let agent = resolve(&client, id).await?;
            let id = agent["id"].as_str().unwrap_or_default().to_string();
            let v = client
                .post(&format!("/agents/{id}/unarchive"), &json!({}))
                .await?;
            Ok(single(
                json!({"agentId": id, "status": v["status"]}),
                &["agentId", "status"],
            ))
        }
        Command::Delete(a) => {
            let agents = targets(&client, a).await?;
            let mut deleted = Vec::new();
            let only = agents.len() == 1;
            for agent in agents {
                let id = agent["id"].as_str().unwrap_or_default().to_string();
                match client
                    .request("DELETE", &format!("/agents/{id}"), None)
                    .await
                {
                    Ok(_) => deleted.push(Value::String(id)),
                    Err(e) if only && agent["provider"] == SESSION_PROVIDER => {
                        return Err(CmdError::new("NOT_SUPERVISED", e.to_string()));
                    }
                    Err(e) => eprintln!(
                        "Warning: Failed to delete agent {}: {e}",
                        &id[..id.len().min(7)]
                    ),
                }
            }
            Ok(single(
                json!({"deletedCount": deleted.len(), "agentIds": deleted}),
                &["deletedCount", "agentIds"],
            ))
        }
        Command::Inspect { id } => {
            let agent = resolve_as(&client, id, NotFound::Plain).await?;
            let mut data = inspect_data(&agent);
            // Lucina only, and only when the provider ran subagents (Paseo's key set stays the same).
            let subs = match agent["id"].as_str() {
                Some(id) => client
                    .get(&format!("/agents/{id}/provider-subagents"))
                    .await
                    .ok()
                    .and_then(|v| v["subagents"].as_array().cloned())
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            if !subs.is_empty() {
                data["Subagents"] = Value::Array(
                    subs.iter()
                        .map(|x| json!({"Id": x["id"], "Title": x["title"], "Description": x["description"], "Status": x["status"], "Subtitle": x["subtitle"], "ParentSubagentId": x["parentSubagentId"]}))
                        .collect(),
                );
            }
            let mut rows = Vec::new();
            for key in [
                "Id",
                "Name",
                "Provider",
                "Model",
                "Thinking",
                "Status",
                "Archived",
                "ArchivedAt",
                "Mode",
                "Cwd",
                "CreatedAt",
                "UpdatedAt",
            ] {
                let value = if key == "Cwd" {
                    shorten_path(data[key].as_str().unwrap_or_default())
                } else {
                    s(&data[key])
                };
                rows.push(vec![key.to_string(), value]);
            }
            rows.push(vec!["PendingPermissions".into(), {
                let p = data["PendingPermissions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if p.is_empty() {
                    "[]".into()
                } else {
                    p.iter()
                        .map(|x| format!("{} ({})", s(&x["id"]), s(&x["tool"])))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            }]);
            if !data["GuidelinesHash"].is_null() {
                rows.push(vec!["GuidelinesHash".into(), s(&data["GuidelinesHash"])]);
            }
            if !subs.is_empty() {
                rows.push(vec![
                    "Subagents".into(),
                    subs.iter()
                        .map(|x| {
                            format!(
                                "{} ({}, {}): {}",
                                s(&x["id"]),
                                x["title"].as_str().unwrap_or("-"),
                                s(&x["status"]),
                                x["description"].as_str().unwrap_or("-")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                ]);
            }
            Ok(Output {
                text: table(&["KEY", "VALUE"], &rows),
                json: Some(data),
            })
        }
        Command::Route(a) => {
            let cwd = match &a.cwd {
                Some(c) => c.clone(),
                None => std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
            };
            let v = routing(&client, parse_kind(&a.kind)?, &cwd).await?;
            let rows: Vec<Vec<String>> = v["agents"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|r| {
                    vec![
                        if r["name"] == v["pick"] {
                            "->"
                        } else if r["open"] == true {
                            ""
                        } else {
                            "out"
                        }
                        .to_string(),
                        s(&r["name"]),
                        s(&r["model"]),
                        s(&r["running"]),
                        s(&r["why"]),
                    ]
                })
                .collect();
            Ok(Output {
                text: table(&["", "AGENT", "MODEL", "RUNNING", "WHY"], &rows),
                json: Some(v),
            })
        }
        Command::Providers(ProvidersArgs {
            command: Some(ProvidersCommand::Clear { provider }),
        }) => {
            let v = client
                .post(&format!("/providers/{provider}/clear"), &json!({}))
                .await?;
            let text = if v["cleared"] == true {
                format!("Provider {provider} cleared: agents may start for it again")
            } else {
                format!("Provider {provider} was not tripped")
            };
            Ok(Output {
                text,
                json: Some(v),
            })
        }
        Command::Providers(ProvidersArgs {
            command: Some(ProvidersCommand::Watch { provider: Some(p) }),
        }) => {
            let v = client
                .post(&format!("/providers/{p}/watch"), &json!({}))
                .await?;
            let watch = v["watch"].clone();
            let mut text = format!("Provider {p}: the watch tells you when it is back");
            if watch.is_object() {
                text = format!("{p}: {}", watch_cell(&watch));
            }
            Ok(Output {
                text,
                json: Some(v),
            })
        }
        Command::Providers(ProvidersArgs {
            command: Some(ProvidersCommand::Watch { provider: None }),
        }) => {
            let v = client.get("/providers/watch").await?;
            let outages = v["outages"].as_array().cloned().unwrap_or_default();
            let rows: Vec<Vec<String>> = outages
                .iter()
                .map(|o| {
                    vec![
                        s(&o["kind"]),
                        s(&o["name"]),
                        s(&o["outSince"]),
                        s(&o["expectedBack"]),
                        s(&o["lastAsked"]),
                        s(&o["waiting"]),
                    ]
                })
                .collect();
            let text = table(
                &[
                    "KIND",
                    "NAME",
                    "OUT SINCE",
                    "EXPECTED BACK",
                    "LAST ASKED",
                    "WAITING",
                ],
                &rows,
            );
            Ok(Output {
                text,
                json: Some(v),
            })
        }
        Command::Providers(ProvidersArgs {
            command: Some(ProvidersCommand::Ask { provider }),
        }) => {
            let v = client
                .post(&format!("/providers/{provider}/ask"), &json!({}))
                .await?;
            let answers = v["answers"].as_array().cloned().unwrap_or_default();
            let rows: Vec<Vec<String>> = answers
                .iter()
                .map(|a| vec![s(&a["subject"]), s(&a["kind"]), s(&a["answer"])])
                .collect();
            Ok(Output {
                text: table(&["SUBJECT", "KIND", "ANSWER"], &rows),
                json: Some(v),
            })
        }
        Command::Providers(ProvidersArgs {
            command: Some(ProvidersCommand::Log),
        }) => {
            let v = client.get("/providers/watch/log").await?;
            let rows: Vec<Vec<String>> = v
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|l| {
                    vec![
                        s(&l["at"]),
                        s(&l["kind"]),
                        s(&l["provider"]),
                        s(&l["account"]),
                        s(&l["lane"]),
                        s(&l["outFor"]),
                        s(&l["waiting"]),
                        s(&l["resumed"]),
                    ]
                })
                .collect();
            Ok(Output {
                text: table(
                    &[
                        "AT", "KIND", "PROVIDER", "ACCOUNT", "LANE", "OUT FOR", "WAITING",
                        "RESUMED",
                    ],
                    &rows,
                ),
                json: Some(v),
            })
        }
        Command::Providers(_) => {
            let v = client.get("/providers").await?;
            let list = v.as_array().cloned().unwrap_or_default();
            let has_accounts = list
                .iter()
                .any(|p| p.get("accountsSummary").is_some_and(Value::is_object));
            let has_watch = list
                .iter()
                .any(|p| p.get("watch").is_some_and(Value::is_object));
            let mut headers: Vec<&str> = if has_accounts {
                vec!["PROVIDER", "LABEL", "DEFAULT MODE", "ACCOUNTS", "BREAKER"]
            } else {
                vec!["PROVIDER", "LABEL", "DEFAULT MODE", "BREAKER"]
            };
            if has_watch {
                headers.push("WATCH");
            }
            let rows: Vec<Vec<String>> = list
                .iter()
                .map(|p| {
                    let mut r = vec![s(&p["id"]), s(&p["label"]), s(&p["defaultModeId"])];
                    if has_accounts {
                        r.push(provider_accounts_cell(p));
                    }
                    r.push(breaker_cell(&p["breaker"]));
                    if has_watch {
                        r.push(watch_cell(&p["watch"]));
                    }
                    r
                })
                .collect();
            let text = table(&headers, &rows);
            Ok(Output {
                text,
                json: Some(Value::Array(list)),
            })
        }
        Command::Accounts(a) => accounts::accounts(&client, a).await,
        Command::Permit(PermitCommand::Ls { external }) => {
            let v = client.get("/agents?archived=true").await.map_err(|e| {
                CmdError::new(
                    "LIST_PERMISSIONS_FAILED",
                    format!("Failed to list permissions: {e}"),
                )
            })?;
            let mut items = Vec::new();
            for agent in v["agents"].as_array().cloned().unwrap_or_default() {
                for p in agent["pendingPermissions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                {
                    items.push(permit_item(&agent, &p));
                }
            }
            if *external {
                let ext = client.get("/permissions").await?;
                for p in ext["permissions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|p| p["kind"] == "external")
                {
                    items.push(json!({"id": p["id"], "agentId": p["source"], "agentShortId": p["source"], "name": p["title"], "description": p["description"].as_str().unwrap_or("-")}));
                }
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|i| {
                    vec![
                        s(&i["agentShortId"]),
                        s(&i["id"]).chars().take(8).collect(),
                        s(&i["name"]),
                        s(&i["description"]),
                    ]
                })
                .collect();
            Ok(Output {
                text: table(&["AGENT", "REQ_ID", "TOOL", "DESCRIPTION"], &rows),
                json: Some(Value::Array(items)),
            })
        }
        Command::Permit(PermitCommand::Allow {
            agent,
            req_id,
            all,
            input,
        }) => {
            let mut response = json!({"behavior": "allow"});
            if let Some(raw) = input {
                let parsed: Value = serde_json::from_str(raw).map_err(|e| {
                    CmdError::new("INVALID_JSON", format!("Invalid JSON for --input: {e}"))
                        .details("Provide valid JSON, e.g., --input '{\"key\": \"value\"}'")
                })?;
                response["updatedInput"] = parsed;
            }
            permit_answer(&client, agent, req_id.as_deref(), *all, response, false).await
        }
        Command::Permit(PermitCommand::Deny {
            agent,
            req_id,
            all,
            message,
            interrupt,
        }) => {
            let mut response = json!({"behavior": "deny"});
            if let Some(m) = message {
                response["message"] = json!(m);
            }
            if *interrupt {
                response["interrupt"] = json!(true);
            }
            permit_answer(&client, agent, req_id.as_deref(), *all, response, true).await
        }
        Command::Permit(PermitCommand::Auto(cmd)) => match cmd {
            PermitAutoCommand::Status => {
                let v = client.get("/permissions/auto").await?;
                let text = if v["enabled"].as_bool().unwrap_or(false) {
                    "approve-all: on".to_string()
                } else {
                    "approve-all: off".to_string()
                };
                Ok(Output {
                    text,
                    json: Some(v),
                })
            }
            PermitAutoCommand::On => {
                let v = client
                    .post("/permissions/auto", &json!({"enabled": true}))
                    .await?;
                let approved = v["approved"].as_u64().unwrap_or(0);
                let text = if approved > 0 {
                    format!("approve-all: on (approved {approved} pending request(s))")
                } else {
                    "approve-all: on".to_string()
                };
                Ok(Output {
                    text,
                    json: Some(v),
                })
            }
            PermitAutoCommand::Off => {
                let v = client
                    .post("/permissions/auto", &json!({"enabled": false}))
                    .await?;
                Ok(Output {
                    text: "approve-all: off".to_string(),
                    json: Some(v),
                })
            }
        },
        Command::Project(cmd) => ws::project(&client, cmd).await,
        Command::Workspace(cmd) => ws::workspace(&client, cmd).await,
        Command::Clone(a) => ws::clone(&client, a).await,
        Command::Terminal(cmd) => term::terminal(&client, cmd).await,
        Command::Script(cmd) => term::script(&client, cmd).await,
        Command::Hooks { agent, event } => Ok(term::hooks(&client, agent, event).await),
        Command::Schedule(cmd) => orch::schedule(&client, cmd).await,
        Command::Heartbeat(cmd) => orch::heartbeat(&client, cmd).await,
        Command::Search(a) => orch::search(&client, a).await,
        Command::Detach { id } => orch::detach(&client, id).await,
        Command::Rewind(a) => rewind::rewind(&client, a).await,
        Command::Fork(a) => rewind::fork(&client, a).await,
        Command::Swap(a) => rewind::swap(&client, a).await,
        Command::Peers(a) => orch::peers(&client, a).await,
        Command::LinkPeer(a) => orch::link_peer(&client, a).await,
        Command::UnlinkPeer(a) => orch::unlink_peer(&client, a).await,
        Command::Relay(a) => orch::relay(&client, a).await,
        Command::Mcp => {
            crate::mcp::serve(client)
                .await
                .map_err(|e| CmdError::new("MCP_FAILED", e.to_string()))?;
            Ok(Output {
                json: None,
                text: String::new(),
            })
        }
        Command::JunoMcp => {
            crate::juno_mcp::serve()
                .await
                .map_err(|e| CmdError::new("MCP_FAILED", e.to_string()))?;
            Ok(Output {
                json: None,
                text: String::new(),
            })
        }
        Command::BrowserMcp => {
            crate::browser_mcp::serve()
                .await
                .map_err(|e| CmdError::new("MCP_FAILED", e.to_string()))?;
            Ok(Output {
                json: None,
                text: String::new(),
            })
        }
        Command::SystemMcp => {
            crate::system_mcp::serve()
                .await
                .map_err(|e| CmdError::new("MCP_FAILED", e.to_string()))?;
            Ok(Output {
                json: None,
                text: String::new(),
            })
        }
        Command::Task(cmd) => pipe::task(&client, cmd).await,
        Command::Merge(a) => pipe::merge(&client, a).await,
        Command::Deploy(a) => pipe::deploy(&client, a).await,
        Command::Job(cmd) => pipe::job(&client, cmd).await,
        Command::Session(cmd) => session::session_cmd(&client, cmd).await,
        Command::Device(cmd) => pipe::device(&client, cmd).await,
        Command::Board => pipe::board(&client).await,
        Command::Work(cmd) => work::work(&client, cmd, cli.json || cli.format == "json").await,
        Command::Id(cmd) => ids::ids(&client, cmd).await,
        Command::Trace(a) => ids::trace(&client, a).await,
        Command::Top => pipe::top(&client).await,
        Command::Attest(a) => attest::attest(a),
        Command::Ledger(cmd) => attest::ledger_cmd(cmd),
        Command::PipelineExec { dir } => {
            let code = crate::pipeline::exec::run(dir);
            std::process::exit(code);
        }
    }
}

/// Stream an agent's timeline (Paseo `createFollowTranscriptWriter`, simplified:
/// one line per projected text chunk run). `until_idle` stops when a turn ends.
async fn follow(
    client: &Client,
    id: &str,
    filter: Option<String>,
    until_idle: bool,
) -> Result<(), CmdError> {
    use std::io::Write;
    let id = id.to_string();
    let mut chain: Option<&'static str> = None;
    client
        .stream(|ev| {
            if ev["agentId"] != id.as_str() || ev["type"] != "agent_stream" {
                return true;
            }
            let event = &ev["event"];
            match event["type"].as_str() {
                Some("timeline") => {
                    let Ok(item) = serde_json::from_value::<TimelineItem>(event["item"].clone())
                    else {
                        return true;
                    };
                    if !matches_filter(&item, filter.as_deref()) {
                        return true;
                    }
                    let mut out = std::io::stdout();
                    match &item {
                        TimelineItem::AssistantMessage { text, .. }
                        | TimelineItem::Reasoning { text } => {
                            let kind = item.kind();
                            if chain != Some(kind) {
                                if chain.is_some() {
                                    let _ = writeln!(out);
                                }
                                if kind == "reasoning" {
                                    let _ = write!(out, "[Thought] ");
                                }
                                chain = Some(kind);
                            }
                            let _ = write!(out, "{text}");
                        }
                        _ => {
                            if chain.take().is_some() {
                                let _ = writeln!(out);
                            }
                            let t = transcript(std::slice::from_ref(&item), None);
                            if t != "No activity to display." {
                                let _ = writeln!(out, "{t}");
                            }
                        }
                    }
                    let _ = out.flush();
                    true
                }
                Some("turn_completed") | Some("turn_failed") | Some("turn_canceled") => {
                    if chain.take().is_some() {
                        println!();
                    }
                    !until_idle
                }
                _ => true,
            }
        })
        .await?;
    Ok(())
}

/// Print an [`Output`] or an error the way Paseo's `withOutput` does; returns the
/// exit code.
pub fn render(cli: &Cli, result: Result<Output, CmdError>) -> i32 {
    let json_mode = cli.json || cli.format == "json";
    match result {
        Ok(out) => {
            if json_mode {
                if let Some(v) = out.json {
                    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                    return 0;
                }
            }
            if !out.text.is_empty() {
                println!("{}", out.text);
            }
            0
        }
        Err(e) => {
            if json_mode {
                let mut err = json!({"code": e.code, "message": e.message});
                if let Some(d) = &e.details {
                    err["details"] = Value::String(d.clone());
                }
                eprintln!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"error": err})).unwrap_or_default()
                );
            } else {
                match &e.details {
                    Some(d) => eprintln!("Error: {}\n{d}", e.message),
                    None => eprintln!("Error: {}", e.message),
                }
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::breaker_cell;
    use serde_json::json;

    #[test]
    fn the_breaker_column_reads_closed_or_names_the_trip() {
        assert_eq!(breaker_cell(&json!({"state": "closed"})), "closed");
        // A daemon that answers no breaker (an older one) reads as closed too.
        assert_eq!(breaker_cell(&serde_json::Value::Null), "closed");
        assert_eq!(
            breaker_cell(&json!({
                "state": "open",
                "reason": "authentication",
                "detail": "Failed to authenticate",
                "since": "2026-11-19T10:00:00Z",
            })),
            "open: authentication since 2026-11-19T10:00:00Z"
        );
        assert_eq!(
            breaker_cell(&json!({
                "state": "open",
                "reason": "quota",
                "detail": "You've hit your usage limit",
                "since": "2026-11-19T10:00:00Z",
                "until": "2026-11-19T11:00:00Z",
            })),
            "open: quota since 2026-11-19T10:00:00Z until 2026-11-19T11:00:00Z"
        );
        // The provider's error text (`detail`) never reaches the table.
        let cell = breaker_cell(&json!({
            "state": "open",
            "reason": "quota",
            "detail": "SECRET-ERROR-TEXT",
            "since": "2026-11-19T10:00:00Z",
        }));
        assert!(!cell.contains("SECRET-ERROR-TEXT"), "{cell}");
    }

    /// A run that was given the guidelines shows its version in `lagent inspect`; one that
    /// was not shows Paseo's key set unchanged (LA-C082).
    #[test]
    fn the_guidelines_version_shows_in_inspect_only_for_a_run_that_has_one() {
        use super::inspect_data;
        let given = inspect_data(&json!({"id": "abc1234", "guidelinesHash": "deadbeef0000"}));
        assert_eq!(given["GuidelinesHash"], "deadbeef0000");
        let none = inspect_data(&json!({"id": "abc1234"}));
        assert!(none.get("GuidelinesHash").is_none(), "{none}");
        let memory = inspect_data(&json!({"id": "abc1234", "projectMemoryHash": "abc123abc123"}));
        assert_eq!(memory["ProjectMemoryHash"], "abc123abc123");
        assert!(none.get("ProjectMemoryHash").is_none(), "{none}");
    }
}

/// VS-C149: the command line's `run` refuses a costly Claude run it was not told to make.
#[cfg(test)]
mod run_refusal_tests {
    use super::costly_run_refusal;

    /// Fails when a Claude run without a model goes on to start Opus 5.6.
    #[test]
    fn a_claude_run_without_a_model_is_refused_with_the_way_out() {
        let e = costly_run_refusal("claude", None, false).expect("refused");
        assert_eq!(e.code, "MODEL_REQUIRED");
        assert!(
            e.message.contains("--model claude-haiku-5-5"),
            "{}",
            e.message
        );
        assert!(!e.message.contains('\n'), "one plain line: {}", e.message);
        // A blank model is no model.
        assert!(costly_run_refusal("claude", Some("  "), false).is_some());
        // The flag does not stand in for a model: without one the run is still not made.
        assert!(costly_run_refusal("claude", None, true).is_some());
    }

    /// Fails when the cheap model is refused, or when a Haiku run needs the flag.
    #[test]
    fn haiku_passes() {
        assert!(costly_run_refusal("claude", Some("claude-haiku-5-5"), false).is_none());
        assert!(costly_run_refusal("claude/claude-haiku-5-5", None, false).is_none());
    }

    /// Fails when an Opus, Sonnet or Fable run goes without `--allow-costly`.
    #[test]
    fn opus_sonnet_and_fable_are_refused_without_the_flag() {
        for model in ["claude-opus-5-6", "claude-sonnet-5-6", "claude-fable-5-2"] {
            let e = costly_run_refusal("claude", Some(model), false).expect("refused");
            assert_eq!(e.code, "COSTLY_MODEL");
            assert!(e.message.contains("--allow-costly"), "{}", e.message);
        }
        assert!(costly_run_refusal("claude/claude-opus-5-6", None, false).is_some());
    }

    /// Fails when the flag does not let the costly run through.
    #[test]
    fn opus_with_the_flag_passes() {
        assert!(costly_run_refusal("claude", Some("claude-opus-5-6"), true).is_none());
        assert!(costly_run_refusal("claude", Some("claude-sonnet-5-6"), true).is_none());
    }

    /// Fails when another provider is refused, or when a provider's own model is looked at.
    #[test]
    fn other_providers_are_untouched() {
        assert!(costly_run_refusal("qoder", None, false).is_none());
        assert!(costly_run_refusal("antigravity", None, false).is_none());
        assert!(costly_run_refusal("zen-free", None, false).is_none());
        assert!(costly_run_refusal("qoder", Some("claude-opus-5-6"), false).is_none());
        assert!(costly_run_refusal("antigravity@Alpha", None, false).is_none());
    }
}
