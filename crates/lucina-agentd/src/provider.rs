//! The provider interface. A provider starts or resumes sessions; a session runs
//! turns and reports what happens as [`StreamEvent`]s on the channel it was given.
//! (Paseo: `AgentClient` / `AgentSession` in `server/agent/agent-sdk-types`.)

use std::sync::Arc;

use async_trait::async_trait;
use lucina_agents::rewind::{unsupported_message, RewindMode};
use lucina_agents::types::{AgentMode, Capabilities, PersistenceHandle, RuntimeInfo};
use lucina_agents::{PermissionResponse, StreamEvent};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::mpsc::UnboundedSender;

pub type EventSink = UnboundedSender<StreamEvent>;

#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct ProviderError(pub String);

impl ProviderError {
    pub fn new(msg: impl Into<String>) -> Self {
        ProviderError(msg.into())
    }
}

/// Refuse a session whose provider executable is not there, before a process is spawned.
/// The message names the missing path so the owner can see exactly what is absent.
pub fn check_executable(bin: &std::path::Path) -> Result<(), ProviderError> {
    if !bin.is_file() {
        return Err(ProviderError::new(format!(
            "MISSING_EXECUTABLE: executable not found at {}",
            bin.display()
        )));
    }
    Ok(())
}

/// Refuse a session whose working directory is not there, before a process is spawned.
pub fn check_workspace(cwd: &str) -> Result<(), ProviderError> {
    if !std::path::Path::new(cwd).is_dir() {
        return Err(ProviderError::new(format!(
            "WORKSPACE_MISSING: working directory does not exist: {cwd}"
        )));
    }
    Ok(())
}

/// What a session is started with.
#[derive(Debug, Clone, Default)]
pub struct SessionConfig {
    pub cwd: String,
    pub model: Option<String>,
    pub mode_id: Option<String>,
    pub thinking_option_id: Option<String>,
    pub feature_values: Map<String, Value>,
    pub env: Vec<(String, String)>,
    /// The agent this session belongs to (external sessions address their commands with it).
    pub agent_id: Option<String>,
    /// An external agent's owner device.
    pub owner_device_id: Option<String>,
    /// The agent opted into the Juno shell tool (`codecor.juno=bash`): the provider
    /// attaches `lagent juno-mcp` (`juno_bash`) beside its own MCP server.
    pub juno_tool: bool,
    /// The agent opted into the browser research tool (`lucina.browser=true`): the provider
    /// attaches the `lucina-browser` MCP server (`lagent browser-mcp`, backed by LucinaNet on
    /// tetris) beside its own.
    pub browser: bool,
    /// The agent was started by Lucina (`from=lucina` or `lucina.system=true`): the
    /// provider attaches `lagent system-mcp` so the run can reach her computer,
    /// browser, mail, notes, calendar, reminders and phone.
    pub system: bool,
    /// The remote host this session runs on; `None` is the coordinator itself.
    pub remote: Option<crate::hosts::Host>,
    /// An explicit provider account id or label (`--account` / `antigravity@<label>`).
    pub account: Option<String>,
    /// Whether an initial turn starts right after `create_session` (so a per-account running
    /// slot stays reserved across the brief gap between handshake and `start_turn`).
    pub has_initial_prompt: bool,
    /// Account ids already tried by this run (for quota failover: at most once per account).
    pub exclude_accounts: Vec<String>,
}

/// Local sessions need the binary and the workspace on this machine. A remote
/// session's binary and cwd live on the worker, so those checks are skipped.
pub fn check_start(bin: &std::path::Path, config: &SessionConfig) -> Result<(), ProviderError> {
    if config.remote.is_some() {
        if config.cwd.trim().is_empty() {
            return Err(ProviderError::new(
                "WORKSPACE_MISSING: a remote session needs a working directory on its host",
            ));
        }
        return Ok(());
    }
    check_executable(bin)?;
    check_workspace(&config.cwd)
}

/// Copy the session's remote host onto a spawn spec.
pub fn with_remote(mut spec: crate::process::Spec, config: &SessionConfig) -> crate::process::Spec {
    spec.remote = config.remote.clone();
    spec
}

/// What a rewind asks of a session (Paseo `revertConversation` / `revertFiles` /
/// `revertBoth`, `{messageId}`).
#[derive(Debug, Clone)]
pub struct Rewind {
    pub mode: RewindMode,
    /// The target user message's id.
    pub message_id: String,
    /// How many user messages come before it (for providers that count turns).
    pub user_turn: usize,
}

/// One model a provider offers (Paseo `AgentModelDefinitionSchema`, the fields
/// lucina-agentd uses).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub is_default: bool,
    pub is_selectable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_thinking_option_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    pub id: String,
    pub label: String,
    pub default_mode_id: Option<String>,
    pub modes: Vec<AgentMode>,
    pub models: Vec<ModelInfo>,
    pub capabilities: Capabilities,
    /// The provider puts the user's prompt on the timeline itself (Paseo's mock
    /// does); otherwise the manager records it.
    pub echoes_user_message: bool,
}

#[async_trait]
pub trait Provider: Send + Sync {
    fn info(&self) -> ProviderInfo;
    /// The executable (or entry bundle) this provider runs locally, when it is backed by one.
    /// Reported in `GET /capabilities` and `GET /providers` so custom ACP entries and bundled
    /// CLIs such as ZCode do not depend on a duplicate hardcoded binary lookup table.
    fn executable_path(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// The Antigravity provider handle, when this provider is `antigravity`, so the manager and
    /// API routes can inspect accounts, run quota failover, and enforce per-account capacity.
    fn antigravity(&self) -> Option<&crate::providers::antigravity::AntigravityProvider> {
        None
    }
    async fn create_session(
        &self,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError>;
    async fn resume_session(
        &self,
        handle: &PersistenceHandle,
        config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError>;
}

#[async_trait]
pub trait Session: Send + Sync {
    fn session_id(&self) -> String;
    /// Start a turn; returns its id. Events follow on the sink.
    async fn start_turn(
        &self,
        prompt: &str,
        client_message_id: Option<String>,
    ) -> Result<String, ProviderError>;
    /// Steer the running turn; `false` when there's no such turn.
    async fn steer(&self, prompt: &str, expected_turn_id: &str) -> Result<bool, ProviderError>;
    /// Cancel the running turn (emits `turn_canceled`); a no-op when idle.
    async fn interrupt(&self) -> Result<(), ProviderError>;
    async fn respond_permission(
        &self,
        request_id: &str,
        response: PermissionResponse,
    ) -> Result<(), ProviderError>;
    /// A prompt the provider answers without a turn (Paseo `tryHandleOutOfBand`).
    fn out_of_band(&self, _prompt: &str) -> Option<Vec<StreamEvent>> {
        None
    }
    /// Revert the provider's own state to just before the target user message: its
    /// conversation, the files it changed, or both (`mode`). The manager has already
    /// checked the capability flag for the mode, cancelled the running turn, and
    /// checked the agent may touch its files; it takes the timeline back itself.
    /// Providers that set `supportsRewind*` implement this.
    async fn rewind(&self, rewind: &Rewind) -> Result<(), ProviderError> {
        Err(ProviderError::new(unsupported_message(rewind.mode)))
    }
    async fn close(&self);
    fn runtime_info(&self) -> RuntimeInfo;
    fn persistence(&self) -> PersistenceHandle;
    fn current_mode(&self) -> Option<String>;
}
