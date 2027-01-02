//! Qoder through its headless CLI: `qodercli -p -m <model> --output-format json
//! [--permission-mode <mode>] [-r <session_id>] … <prompt>`, one process per turn —
//! the same call the `qoder` lane makes and the one [`crate::hosts`] makes on a remote
//! host. The CLI has no streaming JSON, so a turn's answer arrives in one piece when
//! the process ends: the last JSON object on stdout holds `result`, `session_id` and
//! `is_error`.
//!
//! A call is sealed against Qoder's own state: its memory, dream, hooks and user MCP
//! servers are switched off (`--setting-sources ""`, `--strict-mcp-config`), so the run
//! touches nothing outside the workspace and the conversation it was given. What stays on
//! is `lucina-agentd`'s own tooling: the `lucina-agents` MCP server (unless disabled with
//! `LUCINA_AGENTD_MCP=0` or unavailable), so a Qoder agent can spawn and coordinate
//! supervised subagents, and, for a browser run, `lucina-browser`.
//!
//! **Only the free model runs here.** The paid ones are neither advertised nor
//! accepted ([`paid_only`]), so a Qoder agent never spends credits nobody agreed to.
//!
//! Permission modes are the CLI's own (`default`, `accept_edits`,
//! `bypass_permissions`); the last is marked `dangerous` and so is refused for an MCP
//! or agent caller by [`crate::manager::orch::supervise`], like Claude's
//! `bypassPermissions` and Codex's `full-access`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use lucina_agents::events::Usage;
use lucina_agents::types::{AgentMode, Capabilities, PersistenceHandle, RuntimeInfo};
use lucina_agents::{PermissionResponse, StreamEvent, TimelineItem};
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

use crate::process::{resolve_program, Proc, Registry, Spec};
use crate::provider::{
    EventSink, ModelInfo, Provider, ProviderError, ProviderInfo, Session, SessionConfig,
};
use crate::providers::zcode::last_json;

pub const ID: &str = "qoder";
/// The free Qoder model this provider falls back to when the lane names none.
pub const FREE_MODEL: &str = "efficient";
/// The mode a call uses when it names none: Qoder runs without asking.
pub const DEFAULT_MODE: &str = "dont_ask";
/// The lane file that names the active free model (`~/.config/qoder-lane/model`).
pub const MODEL_FILE: &str = ".config/qoder-lane/model";
/// No MCP server at all, not even one the owner's Qoder config defines.
const MCP_CONFIG_NONE: &str = r#"{"mcpServers":{}}"#;
/// The tools a non-bypass call may use; Bash is refused (see [`call_args_with`]).
const ALLOWED_TOOLS: &str = "Read,Grep,Glob,Edit,Write";
/// The directories a call may not edit or write inside its workspace, and the one file.
const DENY_DIRS: &[&str] = &[".git", ".qoder", ".cargo", ".claude", ".githooks"];
const DENY_FILE: &str = ".mcp.json";

/// The CLI, when it is installed.
pub fn find_bin() -> Option<PathBuf> {
    resolve_program("qodercli").or_else(|| resolve_program("~/.local/bin/qodercli"))
}

/// The `lagent` binary beside the running daemon, whatever `LUCINA_AGENTD_MCP` says (M2): a
/// browser call's `lucina-browser` server must not vanish just because subagent MCP was turned
/// off, so this checks only for the file, not the switch [`crate::mcp::lagent_path`] honors.
fn lagent_binary() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?.parent()?.join("lagent");
    p.is_file().then_some(p)
}

/// The active free model: the lane file's, trimmed, or [`FREE_MODEL`] when it is absent,
/// empty, or not on the free list. A paid value in the lane file is ignored, never run (B1), and so is
/// a name nothing says is free (TC-C038 fix 3, N5).
pub fn active_model() -> String {
    active_model_on(
        std::env::var_os("HOME").as_deref(),
        &lucina_llm::listed_free_models(),
    )
}

/// [`active_model`] for a given home and lane list: the file's trimmed value when the free list holds
/// it, else [`FREE_MODEL`].
fn active_model_on(home: Option<&std::ffi::OsStr>, free: &[String]) -> String {
    if let Some(home) = home {
        let p = PathBuf::from(home).join(MODEL_FILE);
        if let Ok(s) = std::fs::read_to_string(&p) {
            let t = s.trim();
            if !t.is_empty() && lucina_llm::free_qoder_model_on(t, free) {
                return t.to_string();
            }
            if !t.is_empty() && lucina_llm::qoder_lane_refused(t, "the daemon's lane file") {
                tracing::warn!(
                    lane = %t,
                    "this Qoder lane is not on the free list: the daemon runs the free model"
                );
            }
        }
    }
    FREE_MODEL.into()
}

/// The permission modes, as `qodercli --permission-mode` takes them (`qodercli 1.1.101`).
/// `bypass_permissions` is the only dangerous one; the rest run workspace-fenced.
pub fn modes() -> Vec<AgentMode> {
    let mode = |id: &str, label: &str, tier: &str| AgentMode {
        id: id.into(),
        label: label.into(),
        description: None,
        icon: None,
        color_tier: Some(tier.into()),
    };
    vec![
        mode(DEFAULT_MODE, "Don't ask", "safe"),
        mode("auto", "Auto", "safe"),
        mode("default", "Default", "safe"),
        mode("accept_edits", "Accept edits", "safe"),
        mode("bypass_permissions", "Bypass permissions", "dangerous"),
    ]
}

/// The `--permission-mode` value for a mode id: `accept_edits` runs as `dont_ask` (the CLI has
/// no `accept_edits`), the rest map to themselves.
pub fn cli_mode(mode: &str) -> String {
    match mode {
        "accept_edits" => "dont_ask".into(),
        other => other.to_string(),
    }
}

/// Whether `m` names a Qoder model that costs credits (`ultimate`, `performance`, `auto`): the same
/// list the server's Qoder client filters with, so the two cannot disagree (TC-C038, finding 14).
/// `auto-free` and [`FREE_MODEL`] are the free ones ([`crate::hosts::qoder_model`]).
pub fn paid_only(m: &str) -> bool {
    lucina_llm::paid_qoder_model(m)
}

/// The model of a call: the active free model, or the asked (or lane) model when it is a free
/// one. A paid model is refused plainly rather than quietly run as something else.
pub fn model_for(asked: Option<&str>, lane: Option<&str>) -> Result<String, ProviderError> {
    let active = active_model();
    // Defense in depth (B1): a paid value in the lane file never leaves here, whatever
    // `active_model` did with it.
    let active = if paid_only(&active) {
        FREE_MODEL.to_string()
    } else {
        active
    };
    let wanted = asked
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .or_else(|| lane.map(str::trim).filter(|m| !m.is_empty()));
    match wanted {
        None => Ok(active),
        Some(m) => {
            let lm = m.to_ascii_lowercase();
            if paid_only(&lm) {
                return Err(ProviderError::new(format!(
                    "qoder model {m:?} costs credits; this provider runs the free model only (\"{active}\")"
                )));
            }
            if lm == "auto-free" || lm == FREE_MODEL || lm == active.to_ascii_lowercase() {
                Ok(active)
            } else {
                Err(ProviderError::new(format!(
                    "qoder model {m:?} is not a free model; this provider runs \"{active}\" only"
                )))
            }
        }
    }
}

/// The `--settings` JSON for a call: Qoder's own memory, dream and hooks off, and its file
/// tools fenced to `cwd` (canonicalized so `..` and symlinks cannot escape it). It also allows
/// the tools of whichever MCP servers `lucina-agentd` attaches: `lucina-agents` when
/// `agents_mcp`, `lucina-browser` when `browser_mcp`.
pub fn settings_json(cwd: &str, agents_mcp: bool, browser_mcp: bool) -> Value {
    settings_json_with(cwd, agents_mcp, browser_mcp, false)
}

/// [`settings_json`] plus `lucina-system` when that server is attached.
pub fn settings_json_with(
    cwd: &str,
    agents_mcp: bool,
    browser_mcp: bool,
    system_mcp: bool,
) -> Value {
    let canon = std::fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    let base = canon.display().to_string();
    // qoder-lane's proven fence: the absolute path carries its own leading `/`, so the
    // pattern reads `//…` (B1).
    let mut allow = vec![
        format!("Read(/{base}/**)"),
        "Grep".into(),
        "Glob".into(),
        format!("Edit(/{base}/**)"),
        format!("Write(/{base}/**)"),
    ];
    if agents_mcp {
        allow.push(format!("mcp__{}__*", crate::mcp::SERVER));
    }
    if browser_mcp {
        allow.push(format!("mcp__{}__*", crate::browser_mcp::SERVER));
    }
    if system_mcp {
        allow.push(format!("mcp__{}__*", crate::system_mcp::SERVER));
    }
    let mut deny = Vec::new();
    for dir in DENY_DIRS {
        deny.push(format!("Edit(/{base}/{dir})"));
        deny.push(format!("Edit(/{base}/{dir}/**)"));
        deny.push(format!("Edit(/{base}/**/{dir}/**)"));
        deny.push(format!("Write(/{base}/{dir})"));
        deny.push(format!("Write(/{base}/{dir}/**)"));
        deny.push(format!("Write(/{base}/**/{dir}/**)"));
    }
    deny.push(format!("Edit(/{base}/{DENY_FILE})"));
    deny.push(format!("Edit(/{base}/**/{DENY_FILE})"));
    deny.push(format!("Write(/{base}/{DENY_FILE})"));
    deny.push(format!("Write(/{base}/**/{DENY_FILE})"));
    json!({
        "autoMemoryEnabled": false,
        "autoMemoryUserScopeEnabled": false,
        "dream": {"enabled": false},
        "disableAllHooks": true,
        "permissions": {"allow": allow, "deny": deny},
    })
}

/// The `--mcp-config` JSON for a browser call: the `lucina-browser` server (`lagent
/// browser-mcp`), built by [`crate::browser_mcp::attach_with`] so it is the single source of
/// truth for that entry (M3).
pub fn browser_mcp_config(lagent: &std::path::Path) -> Value {
    json!({"mcpServers": {
        crate::browser_mcp::SERVER: crate::browser_mcp::attach_with(lagent)
    }})
}

/// Puts `LUCINA_AGENT_ID` onto the `lucina-agents` server entry's env, keeping whatever is
/// already there (the socket). A missing or empty id leaves the entry untouched. `lagent mcp`
/// reads it to mark a caller's own subagents (`me = Some(id)` in `list_agents`) even where
/// `qodercli` filters the ambient environment; `Manager::calling_agent` still authenticates
/// the caller through `/proc/<qodercli_pid>/environ` regardless.
fn with_agent_id(mut entry: Value, agent_id: Option<&str>) -> Value {
    let Some(id) = agent_id.filter(|s| !s.is_empty()) else {
        return entry;
    };
    if !entry.get("env").is_some_and(Value::is_object) {
        entry["env"] = json!({});
    }
    entry["env"]["LUCINA_AGENT_ID"] = json!(id);
    entry
}

/// The `lucina-agents` server entry for a call, or `None` when attaching is off
/// (`LUCINA_AGENTD_MCP=0`) or the server is unavailable. `LUCINA_AGENT_ID` is carried onto the
/// entry from `agent_id` when set, else from the launch env's last such entry.
fn agents_mcp_entry(agent_id: Option<&str>, env: &[(String, String)]) -> Option<Value> {
    agents_entry_for(agent_id, env, crate::mcp::attach())
}

/// The pure seam behind [`agents_mcp_entry`] (M1): `attach` is whatever [`crate::mcp::attach`]
/// would hand back (already gated by `LUCINA_AGENTD_MCP` and the daemon socket), `agent_id`
/// wins over the launch env's `LUCINA_AGENT_ID` when non-empty, and duplicate env entries pick
/// the last one (`rfind`). A non-object `attach` (e.g. `Value::Null`) is dropped rather than
/// spliced into `--mcp-config` (N7).
fn agents_entry_for(
    agent_id: Option<&str>,
    env: &[(String, String)],
    attach: Option<Value>,
) -> Option<Value> {
    let entry = attach.filter(Value::is_object)?;
    let id = agent_id.filter(|s| !s.is_empty()).or_else(|| {
        env.iter()
            .rfind(|(k, _)| k == "LUCINA_AGENT_ID")
            .map(|(_, v)| v.as_str())
    });
    Some(with_agent_id(entry, id))
}

/// The `--mcp-config` JSON and its `--allowed-mcp-server-names` for whichever servers a call
/// attaches: `lucina-agents` (`agents_entry`) and `lucina-browser` (`browser_lagent`). `None`
/// when neither is attached, so the caller passes [`MCP_CONFIG_NONE`] and allows no server.
pub fn mcp_config(
    agents_entry: Option<Value>,
    browser_lagent: Option<&std::path::Path>,
) -> Option<(Value, Vec<&'static str>)> {
    mcp_config_with(agents_entry, browser_lagent, None)
}

/// [`mcp_config`] plus `lucina-system` when Lucina started the run.
pub fn mcp_config_with(
    agents_entry: Option<Value>,
    browser_lagent: Option<&std::path::Path>,
    system_lagent: Option<&std::path::Path>,
) -> Option<(Value, Vec<&'static str>)> {
    let agents_entry = agents_entry.filter(Value::is_object);
    let mut servers = serde_json::Map::new();
    let mut names = Vec::new();
    if let Some(entry) = agents_entry {
        servers.insert(crate::mcp::SERVER.to_string(), entry);
        names.push(crate::mcp::SERVER);
    }
    if let Some(lagent) = browser_lagent {
        servers.insert(
            crate::browser_mcp::SERVER.to_string(),
            crate::browser_mcp::attach_with(lagent),
        );
        names.push(crate::browser_mcp::SERVER);
    }
    if let Some(lagent) = system_lagent {
        servers.insert(
            crate::system_mcp::SERVER.to_string(),
            crate::system_mcp::attach_with(lagent),
        );
        names.push(crate::system_mcp::SERVER);
    }
    if servers.is_empty() {
        None
    } else {
        Some((json!({"mcpServers": servers}), names))
    }
}

/// The arguments of one headless turn for the given MCP servers, the prompt last. Kept pure so
/// the exact flags a call gets are testable without an ambient `lagent` or daemon socket:
/// `agents_entry` is the `lucina-agents` server (see [`agents_mcp_entry`]), `browser_lagent`
/// the path backing `lucina-browser`. A non-bypass mode runs the read/edit tools with Bash
/// refused and the workspace fenced.
pub fn call_args_with(
    model: &str,
    mode: Option<&str>,
    resume: Option<&str>,
    cwd: &str,
    agents_entry: Option<Value>,
    browser_lagent: Option<&std::path::Path>,
    prompt: &str,
) -> Vec<String> {
    call_args_with_system(
        model,
        mode,
        resume,
        cwd,
        agents_entry,
        browser_lagent,
        None,
        prompt,
    )
}

/// [`call_args_with`] plus `lucina-system` for a run Lucina started.
#[allow(clippy::too_many_arguments)]
pub fn call_args_with_system(
    model: &str,
    mode: Option<&str>,
    resume: Option<&str>,
    cwd: &str,
    agents_entry: Option<Value>,
    browser_lagent: Option<&std::path::Path>,
    system_lagent: Option<&std::path::Path>,
    prompt: &str,
) -> Vec<String> {
    // N7: guard the shape here too, so a malformed `agents_entry` never spuriously
    // preapproves `mcp__lucina-agents__*` via `settings_json`'s `has_agents` flag.
    let agents_entry = agents_entry.filter(Value::is_object);
    let has_agents = agents_entry.is_some();
    let has_browser = browser_lagent.is_some();
    let has_system = system_lagent.is_some();
    let bypass = mode == Some("bypass_permissions");
    let mut args = vec![
        "-p".into(),
        "-m".into(),
        model.into(),
        "--output-format".into(),
        "json".into(),
    ];
    if let Some(m) = mode {
        args.extend(["--permission-mode".into(), cli_mode(m)]);
    }
    if let Some(sid) = resume {
        args.extend(["-r".into(), sid.into()]);
    }
    if !bypass {
        args.extend(["--tools".into(), ALLOWED_TOOLS.into()]);
        args.extend(["--disallowed-tools".into(), "Bash".into()]);
    }
    // No settings source but this call's own: the user's `~/.qoder/settings.json` must
    // not leak into a headless MCP run (B1).
    args.extend(["--setting-sources".into(), String::new()]);
    args.extend([
        "--settings".into(),
        settings_json_with(cwd, has_agents, has_browser, has_system).to_string(),
    ]);
    args.extend(["--strict-mcp-config".into()]);
    match mcp_config_with(agents_entry, browser_lagent, system_lagent) {
        Some((cfg, names)) => {
            args.extend(["--mcp-config".into(), cfg.to_string()]);
            for name in names {
                args.extend(["--allowed-mcp-server-names".into(), name.into()]);
            }
        }
        None => {
            args.extend(["--mcp-config".into(), MCP_CONFIG_NONE.into()]);
        }
    }
    args.push(prompt.into());
    args
}

/// The arguments of one headless turn, the prompt last. Attaches the `lucina-agents` MCP server
/// when it is available (see [`crate::mcp::attach`]), and `lucina-browser` for a browser call.
/// Delegates to the pure [`call_args_with`], which takes no id because a plain call has none.
pub fn call_args(
    model: &str,
    mode: Option<&str>,
    resume: Option<&str>,
    cwd: &str,
    browser: bool,
    prompt: &str,
) -> Vec<String> {
    let browser_lagent = browser.then(crate::mcp::lagent_path).flatten();
    call_args_with(
        model,
        mode,
        resume,
        cwd,
        crate::mcp::attach(),
        browser_lagent.as_deref(),
        prompt,
    )
}

/// The answer of a turn, from the CLI's last JSON object.
pub fn parse_result(stdout: &str) -> Option<QoderResult> {
    let v = last_json(stdout)?;
    Some(QoderResult {
        session_id: v["session_id"].as_str().map(str::to_string),
        text: v["result"].as_str().map(str::to_string),
        errors: v["errors"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| e.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default(),
        is_error: v["is_error"].as_bool().unwrap_or(false),
        subtype: v["subtype"].as_str().map(str::to_string),
        usage: v.get("usage").map(|_| Usage {
            input_tokens: v["usage"]["input_tokens"].as_u64().map(Into::into),
            cached_input_tokens: v["usage"]["cache_read_input_tokens"]
                .as_u64()
                .map(Into::into),
            output_tokens: v["usage"]["output_tokens"].as_u64().map(Into::into),
            total_cost_usd: v["total_cost_usd"]
                .as_f64()
                .and_then(serde_json::Number::from_f64),
            context_window_max_tokens: None,
            context_window_used_tokens: None,
        }),
    })
}

/// What one headless call reports.
pub struct QoderResult {
    pub session_id: Option<String>,
    pub text: Option<String>,
    /// The CLI's `errors`: a refusal of the service (out of free use, 403) stands only here, with no
    /// `result` at all.
    pub errors: String,
    pub is_error: bool,
    pub subtype: Option<String>,
    pub usage: Option<Usage>,
}

impl QoderResult {
    /// Why the turn failed, as one line.
    pub fn error(&self, code: Option<i32>) -> String {
        if self.is_error {
            let mut what = self.text.clone().unwrap_or_default();
            if what.trim().is_empty() {
                what = self.errors.clone();
            }
            format!(
                "qoder reported an error ({}): {}",
                self.subtype.as_deref().unwrap_or("error"),
                what.trim()
            )
        } else if self.text.is_some() {
            "qoder answered, but with an error".into()
        } else if code == Some(0) {
            "qoder printed no answer".into()
        } else {
            format!("qoder exited with {code:?}")
        }
    }
}

pub struct QoderProvider {
    pub bin: PathBuf,
    /// The `qoder` lane's model, free or paid; only the free one runs (module docs).
    pub default_model: Option<String>,
    pub registry: Option<Registry>,
}

impl QoderProvider {
    fn start(
        &self,
        config: SessionConfig,
        events: EventSink,
        resume: Option<String>,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        crate::provider::check_start(&self.bin, &config)?;
        let model = model_for(config.model.as_deref(), self.default_model.as_deref())?;
        Ok(Arc::new(QoderSession {
            bin: self.bin.clone(),
            registry: self.registry.clone(),
            model,
            cwd: config.cwd,
            env: config.env,
            agent_id: config.agent_id,
            browser: config.browser,
            system: config.system,
            remote: config.remote,
            mode: config
                .mode_id
                .clone()
                .or_else(|| Some(DEFAULT_MODE.to_string())),
            events,
            state: Arc::new(Mutex::new(State {
                session_id: resume,
                turn: None,
                canceled: false,
            })),
        }))
    }
}

#[async_trait]
impl Provider for QoderProvider {
    fn executable_path(&self) -> Option<PathBuf> {
        Some(self.bin.clone())
    }

    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: ID.into(),
            label: "Qoder".into(),
            default_mode_id: Some(DEFAULT_MODE.into()),
            modes: modes(),
            models: {
                let active = active_model();
                vec![ModelInfo {
                    id: active.clone(),
                    label: "Efficient".into(),
                    description: Some("the free Qoder model; the paid ones are not offered".into()),
                    is_default: true,
                    is_selectable: true,
                    default_thinking_option_id: None,
                }]
            },
            capabilities: Capabilities {
                supports_streaming: false,
                supports_session_persistence: true,
                supports_session_listing: Some(false),
                supports_dynamic_modes: false,
                supports_mcp_servers: true,
                supports_reasoning_stream: false,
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
        self.start(config, events, None)
    }

    async fn resume_session(
        &self,
        handle: &PersistenceHandle,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        self.start(config, events, Some(handle.session_id.clone()))
    }
}

struct State {
    session_id: Option<String>,
    turn: Option<(String, Arc<tokio::sync::Mutex<Option<Proc>>>)>,
    canceled: bool,
}

pub struct QoderSession {
    bin: PathBuf,
    registry: Option<Registry>,
    model: String,
    cwd: String,
    env: Vec<(String, String)>,
    agent_id: Option<String>,
    browser: bool,
    system: bool,
    remote: Option<crate::hosts::Host>,
    mode: Option<String>,
    events: EventSink,
    state: Arc<Mutex<State>>,
}

impl QoderSession {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[async_trait]
impl Session for QoderSession {
    fn session_id(&self) -> String {
        self.lock().session_id.clone().unwrap_or_default()
    }

    async fn start_turn(
        &self,
        prompt: &str,
        _client_message_id: Option<String>,
    ) -> Result<String, ProviderError> {
        let resume = self.lock().session_id.clone();
        if self.remote.is_none() {
            crate::provider::check_executable(&self.bin)?;
            crate::provider::check_workspace(&self.cwd)?;
        }
        // M2: `lucina-browser` is decoupled from `LUCINA_AGENTD_MCP` — use `lagent_binary`
        // (file presence only) rather than `crate::mcp::lagent_path` (which also honors the
        // subagent-MCP switch), so `LUCINA_AGENTD_MCP=0` cannot silently strip the browser
        // server from an explicitly `lucina.browser=true` run.
        let browser_lagent = if self.browser {
            let p = lagent_binary();
            if p.is_none() {
                tracing::warn!(
                    "lucina-browser MCP server is not offered: lagent binary not found beside daemon"
                );
            }
            p
        } else {
            None
        };
        let system_lagent = self.system.then(lagent_binary).flatten();
        let args = call_args_with_system(
            &self.model,
            self.mode.as_deref(),
            resume.as_deref(),
            &self.cwd,
            agents_mcp_entry(self.agent_id.as_deref(), &self.env),
            browser_lagent.as_deref(),
            system_lagent.as_deref(),
            prompt,
        );
        let spec = Spec {
            program: self.bin.clone(),
            args,
            cwd: self.cwd.clone(),
            env: self.env.clone(),
            env_remove: Vec::new(),
            remote: self.remote.clone(),
        };
        let (proc_, stdin, mut stdout) = Proc::spawn(&spec, self.registry.as_ref())
            .map_err(|e| ProviderError::new(format!("cannot start qoder: {e}")))?;
        drop(stdin);
        let turn = uuid::Uuid::new_v4().to_string();
        let slot = Arc::new(tokio::sync::Mutex::new(Some(proc_)));
        {
            let mut st = self.lock();
            if st.turn.is_some() {
                return Err(ProviderError::new("qoder already has a running turn"));
            }
            st.turn = Some((turn.clone(), slot.clone()));
            st.canceled = false;
        }
        let _ = self.events.send(StreamEvent::TurnStarted {
            provider: ID.into(),
            turn_id: Some(turn.clone()),
        });
        let events = self.events.clone();
        let state = self.state.clone();
        let turn_id = turn.clone();
        tokio::spawn(async move {
            let mut out = String::new();
            let _ = stdout.read_to_string(&mut out).await;
            let (code, tail) = {
                let mut guard = slot.lock().await;
                let mut code = None;
                let mut tail = String::new();
                if let Some(p) = guard.as_mut() {
                    for _ in 0..50 {
                        if let Some(c) = p.try_exit() {
                            code = c;
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    tail = p.stderr_tail();
                    p.shutdown(Duration::from_secs(1)).await;
                }
                (code, tail)
            };
            let canceled = {
                let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                st.turn = None;
                std::mem::take(&mut st.canceled)
            };
            let answer = parse_result(&out);
            if let Some(sid) = answer.as_ref().and_then(|a| a.session_id.clone()) {
                state.lock().unwrap_or_else(|p| p.into_inner()).session_id = Some(sid.clone());
                let _ = events.send(StreamEvent::ThreadStarted {
                    session_id: sid,
                    provider: ID.into(),
                });
            }
            let usage = answer.as_ref().and_then(|a| a.usage.clone());
            let ok = answer
                .as_ref()
                .is_some_and(|a| !a.is_error && a.text.is_some());
            let ev = if canceled {
                StreamEvent::TurnCanceled {
                    provider: ID.into(),
                    turn_id: Some(turn_id),
                    reason: "Interrupted".into(),
                }
            } else if ok {
                let text = answer
                    .as_ref()
                    .and_then(|a| a.text.clone())
                    .unwrap_or_default();
                let _ = events.send(StreamEvent::Timeline {
                    provider: ID.into(),
                    item: TimelineItem::AssistantMessage {
                        text,
                        message_id: None,
                    },
                    turn_id: Some(turn_id.clone()),
                });
                StreamEvent::TurnCompleted {
                    provider: ID.into(),
                    turn_id: Some(turn_id),
                    usage,
                }
            } else {
                let error = answer
                    .as_ref()
                    .map(|a| a.error(code))
                    .unwrap_or_else(|| format!("qoder printed no result JSON (exit {code:?})"));
                StreamEvent::TurnFailed {
                    provider: ID.into(),
                    turn_id: Some(turn_id),
                    error,
                    code: code.map(|c| c.to_string()),
                    diagnostic: (!tail.is_empty()).then_some(tail),
                }
            };
            let _ = events.send(ev);
        });
        Ok(turn)
    }

    async fn steer(&self, _prompt: &str, _expected_turn_id: &str) -> Result<bool, ProviderError> {
        Ok(false)
    }

    async fn interrupt(&self) -> Result<(), ProviderError> {
        let slot = {
            let mut st = self.lock();
            st.canceled = st.turn.is_some();
            st.turn.as_ref().map(|(_, s)| s.clone())
        };
        if let Some(slot) = slot {
            if let Some(p) = slot.lock().await.as_mut() {
                p.shutdown(Duration::from_secs(2)).await;
            }
        }
        Ok(())
    }

    async fn respond_permission(
        &self,
        _request_id: &str,
        _response: PermissionResponse,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::new(
            "qoder asks for permission itself; only the owner answers on its terminal",
        ))
    }

    async fn close(&self) {
        let _ = self.interrupt().await;
    }

    fn runtime_info(&self) -> RuntimeInfo {
        RuntimeInfo {
            provider: ID.into(),
            session_id: self.lock().session_id.clone(),
            model: Some(self.model.clone()),
            thinking_option_id: None,
            mode_id: self.mode.clone(),
            extra: None,
        }
    }

    fn persistence(&self) -> PersistenceHandle {
        PersistenceHandle {
            provider: ID.into(),
            session_id: self.lock().session_id.clone().unwrap_or_default(),
            native_handle: None,
            metadata: None,
        }
    }

    fn current_mode(&self) -> Option<String> {
        self.mode.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::write_exec;

    const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"PONG","total_cost_usd":0,"usage":{"input_tokens":7,"cache_read_input_tokens":3,"output_tokens":2},"session_id":"85ad4f1d-3eca-445e-9850-93355539b11f"}"#;

    #[test]
    fn the_answer_is_read_out_of_the_last_json_object() {
        let r = parse_result(&format!("loading…\n{RESULT}\n")).unwrap();
        assert_eq!(r.text.as_deref(), Some("PONG"));
        assert_eq!(
            r.session_id.as_deref(),
            Some("85ad4f1d-3eca-445e-9850-93355539b11f")
        );
        assert!(!r.is_error);
        let u = r.usage.clone().unwrap();
        assert_eq!(u.input_tokens.and_then(|n| n.as_u64()), Some(7));
        assert_eq!(u.output_tokens.and_then(|n| n.as_u64()), Some(2));
        assert!(parse_result("nothing here").is_none());
    }

    /// Word for word what the CLI answered on 2027-01-02, when the day's free use was gone.
    #[test]
    fn a_refusal_that_stands_only_in_errors_is_the_reason_and_a_quota() {
        let r = parse_result(r#"{"type":"result","subtype":"error_during_execution","duration_ms":273,"is_error":true,"num_turns":1,"permission_denials":[],"errors":["inference.remoteChat.stream failed (403): {\"isHighestTier\":false,\"pricingUrl\":\"https://qoder.com/pricing?client=qoder\"}"]}"#).unwrap();
        let e = r.error(Some(1));
        assert!(e.contains("remoteChat.stream failed (403)"), "{e}");
        assert!(crate::manager::is_qoder_quota_failure(&e), "{e}");
    }

    #[test]
    fn an_error_answer_says_so() {
        let r = parse_result(r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"Not logged in"}"#).unwrap();
        assert!(r.is_error);
        let e = r.error(Some(0));
        assert!(
            e.contains("error_during_execution") && e.contains("Not logged in"),
            "{e}"
        );
        // No JSON at all, and a non-zero exit, are each said plainly.
        assert_eq!(
            QoderResult {
                session_id: None,
                text: None,
                errors: String::new(),
                is_error: false,
                subtype: None,
                usage: None
            }
            .error(Some(137)),
            "qoder exited with Some(137)"
        );
        assert_eq!(
            QoderResult {
                session_id: None,
                text: None,
                errors: String::new(),
                is_error: false,
                subtype: None,
                usage: None
            }
            .error(Some(0)),
            "qoder printed no answer"
        );
    }

    #[test]
    fn only_the_free_model_runs() {
        let active = active_model();
        assert_eq!(model_for(None, None).unwrap(), active);
        assert_eq!(model_for(Some(""), None).unwrap(), active);
        // `auto-free` is the lane wrapper's name for it.
        assert_eq!(model_for(None, Some("auto-free")).unwrap(), active);
        assert_eq!(model_for(Some("Efficient"), None).unwrap(), active);
        assert!(model_for(Some("ultimate"), None).is_err());
        assert!(model_for(Some("performance"), None).is_err());
        assert!(model_for(Some("AUTO"), None).is_err());
        assert!(model_for(None, Some("ultimate"))
            .unwrap_err()
            .0
            .contains("costs credits"));
        assert!(paid_only("ultimate") && !paid_only("efficient") && !paid_only("auto-free"));
    }

    /// A paid model in the lane file never becomes the active one (B1): `active_model`,
    /// `model_for` and the model the CLI gets all fall back to [`FREE_MODEL`].
    #[test]
    fn a_paid_model_file_never_names_the_active_model() {
        let dir = tempfile::tempdir().unwrap();
        let lane = dir.path().join(".config/qoder-lane");
        std::fs::create_dir_all(&lane).unwrap();
        let file = lane.join("model");
        let saved = std::env::var_os("HOME");
        std::env::set_var("HOME", dir.path());
        for paid in ["ultimate", "performance", "auto"] {
            std::fs::write(&file, format!("{paid}\n")).unwrap();
            assert_eq!(active_model(), FREE_MODEL);
            assert_eq!(model_for(None, None).unwrap(), FREE_MODEL);
            assert_eq!(model_for(Some(FREE_MODEL), None).unwrap(), FREE_MODEL);
            assert_eq!(model_for(None, Some("auto-free")).unwrap(), FREE_MODEL);
            assert!(model_for(Some("ultimate"), None).is_err());
            assert!(model_for(Some("performance"), None).is_err());
        }
        // A free value in the file is still the active model.
        std::fs::write(&file, "efficient\n").unwrap();
        assert_eq!(active_model(), "efficient");
        match saved {
            Some(h) => std::env::set_var("HOME", h),
            None => std::env::remove_var("HOME"),
        }
    }

    /// A lane file naming a lane nothing says is free: the daemon runs the free model, and only the
    /// owner's list changes that answer (TC-C038 fix 3, N5 — the same rule the server's client holds, in
    /// the one function that says what is free).
    #[test]
    fn a_lane_file_naming_an_unlisted_lane_is_not_a_lane() {
        let dir = tempfile::tempdir().unwrap();
        let lane = dir.path().join(".config/qoder-lane");
        std::fs::create_dir_all(&lane).unwrap();
        let file = lane.join("model");
        std::fs::write(&file, "quantum-9000\n").unwrap();
        let home = std::ffi::OsStr::new(dir.path());
        assert_eq!(
            active_model_on(Some(home), &[]),
            FREE_MODEL,
            "an unlisted lane file named the model the daemon runs"
        );
        assert_eq!(
            active_model_on(Some(home), &["quantum-9000".to_owned()]),
            "quantum-9000",
            "the owner's list is the only thing that lets a new lane through"
        );
        // A name on the paid list stays refused even there.
        std::fs::write(&file, "ultimate\n").unwrap();
        assert_eq!(
            active_model_on(Some(home), &["ultimate".to_owned()]),
            FREE_MODEL
        );
    }

    #[test]
    fn a_call_is_sealed_and_names_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        // Deterministic: no MCP server attached, so nothing ambient leaks into the assertions.
        let a = call_args_with(
            "efficient",
            Some("accept_edits"),
            Some("sess-1"),
            &cwd,
            None,
            None,
            "do the thing",
        );
        let j = a.join("\u{1}");
        assert!(
            j.starts_with("-p\u{1}-m\u{1}efficient\u{1}--output-format\u{1}json"),
            "{j}"
        );
        // `accept_edits` runs as `dont_ask`, and the workspace is fenced to the cwd.
        assert!(j.contains("\u{1}--permission-mode\u{1}dont_ask"), "{j}");
        assert!(j.contains("\u{1}-r\u{1}sess-1"), "{j}");
        assert!(
            j.contains("\u{1}--tools\u{1}Read,Grep,Glob,Edit,Write"),
            "{j}"
        );
        assert!(j.contains("\u{1}--disallowed-tools\u{1}Bash"), "{j}");
        assert!(a.iter().any(|x| x == "--strict-mcp-config"), "{a:?}");
        // `--setting-sources ""` precedes `--settings`, so the user's own settings file
        // cannot leak into the run (B1).
        let sources_idx = a.iter().position(|x| x == "--setting-sources").unwrap();
        assert_eq!(a[sources_idx + 1], "");
        let settings_idx = a.iter().position(|x| x == "--settings").unwrap();
        assert!(sources_idx < settings_idx, "{j}");
        // The settings fence Read/Edit/Write to the cwd and deny the sensitive paths.
        let settings: Value = serde_json::from_str(&a[settings_idx + 1]).unwrap();
        let allow = settings["permissions"]["allow"].as_array().unwrap();
        assert!(
            allow
                .iter()
                .any(|v| v.as_str().unwrap().contains(&format!("Edit({cwd}"))
                    || v.as_str().unwrap().starts_with("Edit(")),
            "{allow:?}"
        );
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert!(
            deny.iter().any(|v| v.as_str().unwrap().contains(".git")),
            "{deny:?}"
        );
        // The fence is qoder-lane's double-leading-slash pattern (B1): the absolute path
        // carries its own leading `/`, and a denied directory is refused as itself, as its
        // tree, and as a same-named path nested anywhere below the workspace.
        let base = std::fs::canonicalize(&cwd).unwrap().display().to_string();
        assert!(
            allow
                .iter()
                .any(|v| v.as_str().unwrap() == format!("Read(/{base}/**)")),
            "{allow:?}"
        );
        for pattern in [
            format!("Edit(/{base}/.git)"),
            format!("Edit(/{base}/.git/**)"),
            format!("Edit(/{base}/**/.git/**)"),
            format!("Write(/{base}/.git)"),
            format!("Write(/{base}/.git/**)"),
            format!("Write(/{base}/**/.git/**)"),
            format!("Edit(/{base}/{DENY_FILE})"),
            format!("Edit(/{base}/**/{DENY_FILE})"),
            format!("Write(/{base}/{DENY_FILE})"),
            format!("Write(/{base}/**/{DENY_FILE})"),
        ] {
            assert!(
                deny.iter().any(|v| v.as_str().unwrap() == pattern.as_str()),
                "{pattern} missing from {deny:?}"
            );
        }
        assert_eq!(settings["disableAllHooks"], json!(true));
        assert_eq!(settings["dream"]["enabled"], json!(false));
        assert_eq!(a.last().map(String::as_str), Some("do the thing"));
        // No mode and no session: a first turn, still with the tools fenced and Bash refused.
        let b = call_args_with("efficient", None, None, &cwd, None, None, "hi");
        assert!(
            !b.iter().any(|x| x == "--permission-mode" || x == "-r"),
            "{b:?}"
        );
    }

    /// `call_args` is the ambient entry point (it reads `lagent_path`/`socket`), so only the
    /// seals that hold whatever the environment attaches are asserted here; the MCP config
    /// itself is covered deterministically by [`call_args_with`] in the tests below.
    #[test]
    fn the_public_call_args_seals_the_run_whatever_it_attaches() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        let a = call_args(
            "efficient",
            Some("default"),
            Some("sess-1"),
            &cwd,
            false,
            "do the thing",
        );
        let j = a.join("\u{1}");
        assert!(
            j.starts_with("-p\u{1}-m\u{1}efficient\u{1}--output-format\u{1}json"),
            "{j}"
        );
        assert!(j.contains("\u{1}--disallowed-tools\u{1}Bash"), "{j}");
        assert!(a.iter().any(|x| x == "--strict-mcp-config"), "{a:?}");
        let sources_idx = a.iter().position(|x| x == "--setting-sources").unwrap();
        assert_eq!(a[sources_idx + 1], "");
        let settings_idx = a.iter().position(|x| x == "--settings").unwrap();
        assert!(sources_idx < settings_idx, "{j}");
        assert!(j.contains("\u{1}-r\u{1}sess-1"), "{j}");
        assert_eq!(a.last().map(String::as_str), Some("do the thing"));
    }

    #[test]
    fn a_bypass_call_asks_for_no_tool_fence_and_a_browser_call_attaches_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        // Bypass: no `--tools`, no `--disallowed-tools Bash`. No server attached, so the run
        // is deterministic regardless of an ambient `lagent`.
        let a = call_args_with(
            "efficient",
            Some("bypass_permissions"),
            None,
            &cwd,
            None,
            None,
            "hi",
        );
        assert!(!a.iter().any(|x| x == "--tools"), "{a:?}");
        assert!(!a.iter().any(|x| x == "--disallowed-tools"), "{a:?}");
        // A browser call allows the lucina-browser MCP tools, and only those, in its settings.
        let s = settings_json(&cwd, false, true);
        let allow = perm(&s, "allow");
        assert!(allow.iter().any(|v| v == "mcp__lucina-browser__*"));
        assert!(!allow.iter().any(|v| v == "mcp__lucina-agents__*"));
        let cfg = browser_mcp_config(std::path::Path::new("/opt/bin/lagent"));
        assert_eq!(cfg["mcpServers"]["lucina-browser"]["type"], "stdio");
        assert_eq!(
            cfg["mcpServers"]["lucina-browser"]["command"],
            "/opt/bin/lagent"
        );
        assert_eq!(
            cfg["mcpServers"]["lucina-browser"]["args"],
            json!(["browser-mcp"])
        );
    }

    /// Bypass permissions with the `lucina-agents` server still attached (N13): no tool fence
    /// at all, but the server is named, its tool glob is preapproved, and `--mcp-config`
    /// carries it — turning off the fence must not silently drop the MCP server too.
    #[test]
    fn a_bypass_call_with_the_agents_server_still_asks_for_no_tool_fence() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        let agents = json!({
            "type": "stdio",
            "command": "/opt/bin/lagent",
            "args": ["mcp"],
            "env": {"LUCINA_AGENTD_SOCKET": "/run/agentd.sock", "LUCINA_AGENT_ID": "agent-9"},
        });
        let a = call_args_with(
            "efficient",
            Some("bypass_permissions"),
            None,
            &cwd,
            Some(agents),
            None,
            "go",
        );
        assert!(!a.iter().any(|x| x == "--tools"), "{a:?}");
        assert!(!a.iter().any(|x| x == "--disallowed-tools"), "{a:?}");
        assert_eq!(allowed_names(&a), vec!["lucina-agents"]);
        let cfg = mcp_config_json(&a);
        let servers = cfg["mcpServers"].as_object().unwrap();
        assert!(servers.contains_key("lucina-agents"), "{servers:?}");
        assert!(!servers.contains_key("lucina-browser"), "{servers:?}");
        let allow = perm(&settings_of(&a), "allow");
        assert!(allow.iter().any(|v| v == "mcp__lucina-agents__*"));
        assert!(!allow.iter().any(|v| v == "mcp__lucina-browser__*"));
    }

    fn mcp_config_json(a: &[String]) -> Value {
        // N12: exactly one `--mcp-config` flag, so a stray duplicate can never hide a second,
        // different server set behind the first.
        assert_eq!(
            a.iter().filter(|x| *x == "--mcp-config").count(),
            1,
            "{a:?}"
        );
        let i = a.iter().position(|x| x == "--mcp-config").unwrap();
        serde_json::from_str(&a[i + 1]).unwrap()
    }

    fn settings_of(a: &[String]) -> Value {
        let i = a.iter().position(|x| x == "--settings").unwrap();
        serde_json::from_str(&a[i + 1]).unwrap()
    }

    fn perm(s: &Value, which: &str) -> Vec<String> {
        s["permissions"][which]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }

    fn allowed_names(a: &[String]) -> Vec<&str> {
        a.iter()
            .enumerate()
            .filter(|(_, x)| *x == "--allowed-mcp-server-names")
            .map(|(i, _)| a[i + 1].as_str())
            .collect()
    }

    /// The `lucina-agents` server alone: it lands in `--mcp-config` with its env, it is the only
    /// name allowed, its tool glob is preapproved, and no browser entry leaks in.
    #[test]
    fn the_agents_server_alone_is_attached_and_named() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        let agents = json!({
            "type": "stdio",
            "command": "/opt/bin/lagent",
            "args": ["mcp"],
            "env": {"LUCINA_AGENTD_SOCKET": "/run/agentd.sock", "LUCINA_AGENT_ID": "agent-9"},
        });
        let a = call_args_with("efficient", None, None, &cwd, Some(agents), None, "go");
        let cfg = mcp_config_json(&a);
        let servers = cfg["mcpServers"].as_object().unwrap();
        assert_eq!(servers.len(), 1, "{servers:?}");
        assert!(servers.contains_key("lucina-agents"), "{servers:?}");
        assert!(!servers.contains_key("lucina-browser"), "{servers:?}");
        let entry = &servers["lucina-agents"];
        assert_eq!(entry["type"], "stdio");
        assert_eq!(entry["command"], "/opt/bin/lagent");
        assert_eq!(entry["args"], json!(["mcp"]));
        assert_eq!(entry["env"]["LUCINA_AGENTD_SOCKET"], "/run/agentd.sock");
        assert_eq!(entry["env"]["LUCINA_AGENT_ID"], "agent-9");
        assert_eq!(allowed_names(&a), vec!["lucina-agents"]);
        let sources_idx = a.iter().position(|x| x == "--setting-sources").unwrap();
        assert_eq!(a[sources_idx + 1], "");
        assert!(a.iter().any(|x| x == "--strict-mcp-config"), "{a:?}");
        let allow = perm(&settings_of(&a), "allow");
        assert!(allow.iter().any(|v| v == "mcp__lucina-agents__*"));
        assert!(!allow.iter().any(|v| v == "mcp__lucina-browser__*"));
    }

    /// Both servers together: `--mcp-config` lists `lucina-agents` and `lucina-browser`, both are
    /// allowed, both tool globs are preapproved, and the workspace fence (deny dirs, deny file,
    /// Bash refused) stays intact.
    #[test]
    fn both_servers_are_attached_with_the_fence_intact() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        let agents = json!({
            "type": "stdio",
            "command": "/opt/bin/lagent",
            "args": ["mcp"],
            "env": {"LUCINA_AGENTD_SOCKET": "/run/agentd.sock", "LUCINA_AGENT_ID": "agent-9"},
        });
        let a = call_args_with(
            "efficient",
            Some("default"),
            None,
            &cwd,
            Some(agents),
            Some(std::path::Path::new("/opt/bin/lagent")),
            "go",
        );
        let cfg = mcp_config_json(&a);
        let servers = cfg["mcpServers"].as_object().unwrap();
        assert!(servers.contains_key("lucina-agents"), "{servers:?}");
        assert!(servers.contains_key("lucina-browser"), "{servers:?}");
        assert_eq!(servers["lucina-browser"]["type"], "stdio");
        assert_eq!(servers["lucina-browser"]["args"], json!(["browser-mcp"]));
        let names = allowed_names(&a);
        assert!(names.contains(&"lucina-agents"), "{names:?}");
        assert!(names.contains(&"lucina-browser"), "{names:?}");
        assert_eq!(names.len(), 2, "{names:?}");
        let s = settings_of(&a);
        let allow = perm(&s, "allow");
        assert!(allow.iter().any(|v| v == "mcp__lucina-agents__*"));
        assert!(allow.iter().any(|v| v == "mcp__lucina-browser__*"));
        // The fence is untouched by the servers: Bash refused, sensitive paths denied.
        // N13: `--disallowed-tools` must be immediately followed by `Bash`, not merely both
        // present somewhere in the argv (a stray `Bash` elsewhere would pass the old check).
        assert!(
            a.windows(2)
                .any(|w| w[0] == "--disallowed-tools" && w[1] == "Bash"),
            "{a:?}"
        );
        let sources_idx = a.iter().position(|x| x == "--setting-sources").unwrap();
        assert_eq!(a[sources_idx + 1], "");
        assert!(a.iter().any(|x| x == "--strict-mcp-config"), "{a:?}");
        let deny = perm(&s, "deny");
        assert!(deny.iter().any(|v| v.contains(".git")));
        assert!(deny.iter().any(|v| v.contains(DENY_FILE)));
    }

    /// Neither server attached: an empty `--mcp-config`, no allowed name, and no MCP tool
    /// preapproved in `--settings`.
    #[test]
    fn no_servers_means_no_mcp_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        let a = call_args_with("efficient", None, None, &cwd, None, None, "hi");
        let i = a.iter().position(|x| x == "--mcp-config").unwrap();
        assert_eq!(a[i + 1], MCP_CONFIG_NONE);
        let cfg = mcp_config_json(&a);
        let servers = cfg["mcpServers"].as_object().unwrap();
        assert!(servers.is_empty(), "{servers:?}");
        // No allowed name at all: the flag is absent entirely.
        assert!(allowed_names(&a).is_empty(), "{a:?}");
        let sources_idx = a.iter().position(|x| x == "--setting-sources").unwrap();
        assert_eq!(a[sources_idx + 1], "");
        assert!(a.iter().any(|x| x == "--strict-mcp-config"), "{a:?}");
        let allow = perm(&settings_of(&a), "allow");
        assert!(!allow.iter().any(|v| v.starts_with("mcp__")));
    }

    /// `with_agent_id` adds `LUCINA_AGENT_ID` without dropping the socket, creates an env object
    /// when there is none, and leaves the entry untouched for a missing or empty id.
    #[test]
    fn the_agent_id_is_carried_onto_the_server_entry() {
        let with_socket = json!({
            "command": "/opt/bin/lagent",
            "args": ["mcp"],
            "env": {"LUCINA_AGENTD_SOCKET": "/run/agentd.sock"},
        });
        let out = with_agent_id(with_socket, Some("agent-7"));
        assert_eq!(out["env"]["LUCINA_AGENTD_SOCKET"], "/run/agentd.sock");
        assert_eq!(out["env"]["LUCINA_AGENT_ID"], "agent-7");

        // No env at all: one is created around the id.
        let bare = json!({"command": "/opt/bin/lagent", "args": ["mcp"]});
        let out = with_agent_id(bare, Some("agent-8"));
        assert_eq!(out["env"]["LUCINA_AGENT_ID"], "agent-8");

        // Missing or empty id: the entry is returned unchanged.
        let untouched = json!({
            "command": "/opt/bin/lagent",
            "env": {"LUCINA_AGENTD_SOCKET": "/run/b.sock"},
        });
        assert_eq!(with_agent_id(untouched.clone(), None), untouched);
        assert_eq!(with_agent_id(untouched.clone(), Some("")), untouched);
    }

    /// `agents_entry_for` is the pure seam behind `agents_mcp_entry` (M1): it drops `attach`
    /// when there is nothing there or it is not an object, prefers `agent_id` over the launch
    /// env's `LUCINA_AGENT_ID`, and picks the last of duplicate env entries (`rfind`).
    #[test]
    fn the_agents_entry_is_built_from_what_attaches_and_the_ids_it_is_given() {
        let attach = json!({"command": "/opt/bin/lagent", "args": ["mcp"]});

        // Nothing attaches at all, even with an id: `None`, never a server with no entry.
        assert!(agents_entry_for(Some("agent-1"), &[], None).is_none());
        assert!(agents_entry_for(None, &[], None).is_none());

        // A non-object `attach` (e.g. `Value::Null`) is dropped, not spliced in (N7).
        assert!(agents_entry_for(Some("agent-1"), &[], Some(Value::Null)).is_none());
        assert!(agents_entry_for(None, &[], Some(json!("lucina-agents"))).is_none());

        // `config.agent_id` wins over the launch env.
        let env = vec![("LUCINA_AGENT_ID".to_string(), "env-agent".to_string())];
        let out = agents_entry_for(Some("config-agent"), &env, Some(attach.clone())).unwrap();
        assert_eq!(out["env"]["LUCINA_AGENT_ID"], "config-agent");

        // No `agent_id`: the env's value is used, and duplicates pick the last one (`rfind`).
        let dup_env = vec![
            ("LUCINA_AGENT_ID".to_string(), "first".to_string()),
            ("LUCINA_AGENT_ID".to_string(), "last".to_string()),
        ];
        let out = agents_entry_for(None, &dup_env, Some(attach.clone())).unwrap();
        assert_eq!(out["env"]["LUCINA_AGENT_ID"], "last");

        // An empty `agent_id` falls through to the env, like a missing one.
        let out = agents_entry_for(Some(""), &env, Some(attach)).unwrap();
        assert_eq!(out["env"]["LUCINA_AGENT_ID"], "env-agent");
    }

    #[test]
    fn the_dangerous_mode_is_marked_so_agents_cannot_pick_it() {
        let p = QoderProvider {
            bin: PathBuf::from("/nonexistent/qodercli"),
            default_model: None,
            registry: None,
        };
        let info = p.info();
        assert_eq!(info.id, ID);
        assert_eq!(info.label, "Qoder");
        assert_eq!(info.default_mode_id.as_deref(), Some(DEFAULT_MODE));
        let tier = |id: &str| {
            info.modes
                .iter()
                .find(|m| m.id == id)
                .and_then(|m| m.color_tier.clone())
        };
        assert_eq!(tier("dont_ask").as_deref(), Some("safe"));
        assert_eq!(tier("auto").as_deref(), Some("safe"));
        assert_eq!(tier("default").as_deref(), Some("safe"));
        assert_eq!(tier("accept_edits").as_deref(), Some("safe"));
        assert_eq!(tier("bypass_permissions").as_deref(), Some("dangerous"));
        assert_eq!(info.models.len(), 1);
        assert_eq!(info.models[0].id, active_model());
        assert!(info.models[0].is_default && info.models[0].is_selectable);
        assert!(!info.capabilities.supports_streaming);
        assert!(info.capabilities.supports_session_persistence);
        assert!(info.capabilities.supports_mcp_servers);
    }

    /// The provider refuses a paid model before a process starts, and a session resumed
    /// by id carries that id into the next turn.
    #[tokio::test]
    async fn paid_models_are_refused_at_create_and_resume_keeps_the_session() {
        let dir = tempfile::tempdir().unwrap();
        // A file that stands in for the CLI: the provider checks it is there before it runs.
        let bin = dir.path().join("qodercli");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        let p = QoderProvider {
            bin: bin.clone(),
            default_model: Some("ultimate".into()),
            registry: None,
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let config = SessionConfig {
            cwd: dir.path().display().to_string(),
            model: None,
            ..Default::default()
        };
        assert!(p.create_session(config.clone(), tx.clone()).await.is_err());
        let p = QoderProvider {
            bin,
            default_model: None,
            registry: None,
        };
        let s = p.create_session(config.clone(), tx.clone()).await.unwrap();
        assert_eq!(
            s.runtime_info().model.as_deref(),
            Some(active_model().as_str())
        );
        let handle = PersistenceHandle {
            provider: ID.into(),
            session_id: "sess-9".into(),
            native_handle: None,
            metadata: None,
        };
        let s = p.resume_session(&handle, config, tx).await.unwrap();
        assert_eq!(s.session_id(), "sess-9");
        assert_eq!(s.persistence().session_id, "sess-9");
    }

    /// A missing workspace is refused before a session is built.
    #[tokio::test]
    async fn a_missing_workspace_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("qodercli");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        let p = QoderProvider {
            bin,
            default_model: None,
            registry: None,
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let config = SessionConfig {
            cwd: dir.path().join("nope").display().to_string(),
            ..Default::default()
        };
        let e = p
            .create_session(config, tx)
            .await
            .err()
            .expect("expected error");
        assert!(e.0.contains("WORKSPACE_MISSING"), "{}", e.0);
    }

    /// A session-level `start_turn` against a stub `qodercli` (M2/N6): the stub records its
    /// argv to a file and prints a valid success JSON result, so this asserts the real flags a
    /// turn sends — `--strict-mcp-config`, `--setting-sources ""`, `--settings`, `--mcp-config`
    /// — that `TurnCompleted` actually fires, and that the CLI's `session_id` is captured.
    /// `lagent` may not sit beside the test binary under `cargo test`, so `lucina-agents` is
    /// only checked when it is present in `--mcp-config`.
    #[tokio::test]
    async fn a_real_session_turn_invokes_the_cli_and_captures_its_flags() {
        let dir = tempfile::tempdir().unwrap();
        let argv_file = dir.path().join("argv.log");
        let bin = dir.path().join("qodercli");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$@" > '{argv}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"OK","session_id":"s-1"}}'
"#,
            argv = argv_file.display()
        );
        write_exec(&bin, &script);

        let p = QoderProvider {
            bin,
            default_model: None,
            registry: None,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let config = SessionConfig {
            cwd: dir.path().display().to_string(),
            agent_id: Some("agent-live-1".into()),
            ..Default::default()
        };
        let session = p.create_session(config, tx).await.unwrap();
        let turn_id = session.start_turn("hello", None).await.unwrap();
        assert!(!turn_id.is_empty());

        let mut events = Vec::new();
        loop {
            let event = match tokio::time::timeout(Duration::from_secs(20), rx.recv()).await {
                Ok(Some(event)) => event,
                other => panic!("no terminal event after {events:?}: {other:?}"),
            };
            let done = matches!(
                event,
                StreamEvent::TurnCompleted { .. }
                    | StreamEvent::TurnCanceled { .. }
                    | StreamEvent::TurnFailed { .. }
            );
            events.push(event);
            if done {
                break;
            }
        }
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::TurnCompleted { .. })),
            "{events:?}"
        );
        assert_eq!(session.session_id(), "s-1");

        let argv: Vec<String> = std::fs::read_to_string(&argv_file)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert!(argv.iter().any(|x| x == "--strict-mcp-config"), "{argv:?}");
        let sources_idx = argv.iter().position(|x| x == "--setting-sources").unwrap();
        assert_eq!(argv[sources_idx + 1], "");
        let settings_idx = argv.iter().position(|x| x == "--settings").unwrap();
        let settings: Value = serde_json::from_str(&argv[settings_idx + 1]).unwrap();
        assert_eq!(settings["disableAllHooks"], json!(true));
        let cfg = mcp_config_json(&argv);
        if let Some(servers) = cfg["mcpServers"].as_object() {
            if let Some(entry) = servers.get("lucina-agents") {
                assert_eq!(entry["env"]["LUCINA_AGENT_ID"], "agent-live-1");
            }
        }
        assert_eq!(argv.last().map(String::as_str), Some("hello"));
    }

    #[test]
    fn a_real_install_is_what_registers_the_provider() {
        // find_bin looks for the CLI on PATH and in ~/.local/bin, like every other provider.
        assert!(find_bin().is_none_or(|b| b.to_string_lossy().contains("qodercli")));
    }
}
