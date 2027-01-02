//! Claude through the Claude Code CLI in stream-json mode: one long-lived
//! `claude -p --input-format stream-json --output-format stream-json --verbose
//! --include-partial-messages --permission-prompts host --permission-prompt-tool stdio`
//! per session (Paseo uses the Agent SDK, which drives the same CLI protocol and
//! passes the same `--permission-prompt-tool stdio` when the host answers prompts;
//! without it the CLI denies every prompt itself as "non-interactive").
//!
//! - A turn is one user message on stdin; it ends with a `result` message.
//! - Text and thinking stream as `stream_event` deltas. The complete `assistant`
//!   message that follows adds only its tool calls, so text isn't duplicated.
//! - Permission prompts arrive as `control_request` / `can_use_tool` and are
//!   answered with a `control_response`. Interrupts are a `control_request` too.
//! - Modes are Paseo's: plan, default ("Always Ask", the CLI's `manual`),
//!   acceptEdits, auto, bypassPermissions.
//! - A `Task` subagent's frames (`parent_tool_use_id` set) are kept out of the conversation: each
//!   child gets a timeline of its own ([`super::claude_subagents`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use lucina_agents::permission::{
    ActionVariant, Behavior, PermissionAction, PermissionKind, PermissionRequest,
};
use lucina_agents::timeline::{
    SearchDetail, SearchToolName, TodoEntry, TodoStatus, ToolCall, ToolCallDetail, ToolCallStatus,
};
use lucina_agents::types::{AgentMode, Capabilities, PersistenceHandle, RuntimeInfo};
use lucina_agents::{PermissionResponse, StreamEvent, TimelineItem, Usage};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};

use super::claude_subagents::{Ended, Subagents};
use crate::process::{Proc, Registry, Spec};
use crate::provider::{
    EventSink, ModelInfo, Provider, ProviderError, ProviderInfo, Session, SessionConfig,
};

pub const ID: &str = "claude";
const DEFAULT_MODE: &str = "default";

pub struct ClaudeProvider {
    pub bin: PathBuf,
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
    pub registry: Option<Registry>,
}

fn mode(id: &str, label: &str, description: &str, icon: &str, tier: &str) -> AgentMode {
    AgentMode {
        id: id.into(),
        label: label.into(),
        description: Some(description.into()),
        icon: Some(icon.into()),
        color_tier: Some(tier.into()),
    }
}

pub fn modes() -> Vec<AgentMode> {
    vec![
        mode(
            "plan",
            "Plan Mode",
            "Plan first; nothing changes until the plan is approved.",
            "ClipboardList",
            "safe",
        ),
        mode(
            "default",
            "Always Ask",
            "Ask before every tool that changes something.",
            "Shield",
            "safe",
        ),
        mode(
            "acceptEdits",
            "Accept File Edits",
            "Edit files without asking; ask for commands.",
            "ShieldCheck",
            "moderate",
        ),
        mode(
            "auto",
            "Auto mode",
            "Claude decides which actions need approval.",
            "ShieldCheck",
            "moderate",
        ),
        mode(
            "bypassPermissions",
            "Bypass",
            "Never ask.",
            "ShieldOff",
            "dangerous",
        ),
    ]
}

/// The CLI's `--permission-mode` for a Paseo mode id.
fn cli_mode(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "plan" => "plan",
        "default" | "manual" => "manual",
        "acceptEdits" => "acceptEdits",
        "auto" => "auto",
        "bypassPermissions" => "bypassPermissions",
        _ => return None,
    })
}

/// The `--mcp-config` JSON: the agents' own server (`lucina-agents`), plus the Juno shell tool's (`juno`) for a
/// `codecor.juno=bash` agent. `None` when there is no `lagent` beside this binary (or `LUCINA_AGENTD_MCP=0`).
fn mcp_config(
    lagent: Option<&Path>,
    juno_tool: bool,
    browser: bool,
    system: bool,
) -> Option<Value> {
    let p = lagent?;
    let mut servers = Map::new();
    servers.insert(crate::mcp::SERVER.to_string(), crate::mcp::attach_with(p));
    if juno_tool {
        servers.insert(
            crate::juno_mcp::SERVER.to_string(),
            crate::juno_mcp::attach_with(p),
        );
    }
    if browser {
        servers.insert(
            crate::browser_mcp::SERVER.to_string(),
            crate::browser_mcp::attach_with(p),
        );
    }
    if system {
        servers.insert(
            crate::system_mcp::SERVER.to_string(),
            crate::system_mcp::attach_with(p),
        );
    }
    Some(json!({"mcpServers": servers}))
}

impl ClaudeProvider {
    async fn start(
        &self,
        config: SessionConfig,
        events: EventSink,
        resume: Option<&str>,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        crate::provider::check_start(&self.bin, &config)?;
        let mode = config
            .mode_id
            .clone()
            .unwrap_or_else(|| DEFAULT_MODE.into());
        let cli = cli_mode(&mode)
            .ok_or_else(|| ProviderError::new(format!("Invalid Claude mode \"{mode}\"")))?;
        let model = config.model.clone().or_else(|| self.default_model.clone());
        let effort = config
            .thinking_option_id
            .clone()
            .or_else(|| self.default_effort.clone());
        let mut args: Vec<String> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompts",
            "host",
            "--permission-prompt-tool",
            "stdio",
            "--permission-mode",
            cli,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        if let Some(m) = &model {
            args.extend(["--model".into(), m.clone()]);
        }
        if let Some(e) = &effort {
            args.extend(["--effort".into(), e.clone()]);
        }
        if let Some(r) = resume {
            args.extend(["--resume".into(), r.to_string()]);
        }
        // The agents' own tools (subagents, heartbeats, search): `lagent mcp`. A
        // `codecor.juno=bash` agent also gets the Juno shell tool: `lagent juno-mcp`.
        if config.agent_id.is_some() {
            if let Some(cfg) = mcp_config(
                crate::mcp::lagent_path().as_deref(),
                config.juno_tool,
                config.browser,
                config.system,
            ) {
                args.extend(["--mcp-config".into(), cfg.to_string()]);
            }
        }
        let spec = crate::provider::with_remote(
            Spec {
                program: self.bin.clone(),
                args,
                cwd: config.cwd.clone(),
                env: config.env.clone(),
                env_remove: Vec::new(),
                remote: None,
            },
            &config,
        );
        let (proc_, stdin, stdout) = Proc::spawn(&spec, self.registry.as_ref())
            .map_err(|e| ProviderError::new(format!("cannot start claude: {e}")))?;
        let session = Arc::new(ClaudeSession {
            stdin: tokio::sync::Mutex::new(stdin),
            proc_: Arc::new(tokio::sync::Mutex::new(proc_)),
            events,
            state: Arc::new(Mutex::new(State {
                session_id: resume.map(str::to_string).unwrap_or_default(),
                model,
                effort,
                mode,
                turn_id: None,
                interrupting: false,
                streamed_messages: HashSet::new(),
                current_message: None,
                tools: HashMap::new(),
                subs: Subagents::default(),
                closing: false,
                permissions: HashMap::new(),
                request_seq: 0,
            })),
        });
        session.clone().spawn_reader(stdout);
        Ok(session)
    }
}

#[async_trait]
impl Provider for ClaudeProvider {
    fn executable_path(&self) -> Option<PathBuf> {
        Some(self.bin.clone())
    }

    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: ID.into(),
            label: "Claude".into(),
            default_mode_id: Some(DEFAULT_MODE.into()),
            modes: modes(),
            models: self
                .default_model
                .iter()
                .map(|m| ModelInfo {
                    id: m.clone(),
                    label: m.clone(),
                    description: None,
                    is_default: true,
                    is_selectable: true,
                    default_thinking_option_id: self.default_effort.clone(),
                })
                .collect(),
            capabilities: Capabilities {
                supports_streaming: true,
                supports_session_persistence: true,
                supports_session_listing: Some(true),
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

#[derive(Clone)]
pub(super) struct ToolUse {
    pub(super) name: String,
    pub(super) input: Value,
}

struct State {
    session_id: String,
    model: Option<String>,
    effort: Option<String>,
    mode: String,
    turn_id: Option<String>,
    interrupting: bool,
    /// Assistant message ids whose text arrived as deltas.
    streamed_messages: HashSet<String>,
    current_message: Option<String>,
    tools: HashMap<String, ToolUse>,
    /// The `Task` subagents, each with a timeline of its own (see [`super::claude_subagents`]).
    subs: Subagents,
    closing: bool,
    /// Our permission id -> the CLI's control request id and the tool's name.
    permissions: HashMap<String, Perm>,
    request_seq: u64,
}

/// One pending permission request: the CLI's control request id, the tool's name and the
/// input it asked with (what the owner was shown, and what any approval is bound to).
struct Perm {
    cli_id: String,
    name: String,
    input: Value,
}

pub struct ClaudeSession {
    stdin: tokio::sync::Mutex<ChildStdin>,
    proc_: Arc<tokio::sync::Mutex<Proc>>,
    events: EventSink,
    state: Arc<Mutex<State>>,
}

pub(super) fn s(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn search(query: Option<String>, tool: SearchToolName) -> ToolCallDetail {
    ToolCallDetail::Search(SearchDetail {
        query: query.unwrap_or_default(),
        tool_name: Some(tool),
        content: None,
        file_paths: None,
        web_results: None,
        annotations: None,
        num_files: None,
        num_matches: None,
        duration_ms: None,
        duration_seconds: None,
        truncated: None,
        mode: None,
    })
}

/// A Claude tool call's detail (Paseo `claude/tool-call-detail-parser.js`, the
/// common tools).
pub fn detail_for(name: &str, input: &Value, output: Option<&Value>) -> ToolCallDetail {
    let text_output = output.map(tool_result_text);
    match name {
        "Bash" => ToolCallDetail::Shell {
            command: s(&input["command"]).unwrap_or_default(),
            cwd: None,
            output: text_output,
            exit_code: None,
        },
        "Read" => ToolCallDetail::Read {
            file_path: s(&input["file_path"]).unwrap_or_default(),
            content: text_output,
            offset: input["offset"].as_i64().map(Into::into),
            limit: input["limit"].as_i64().map(Into::into),
        },
        "Edit" | "MultiEdit" => ToolCallDetail::Edit {
            file_path: s(&input["file_path"]).unwrap_or_default(),
            old_string: s(&input["old_string"]),
            new_string: s(&input["new_string"]),
            unified_diff: None,
        },
        "Write" => ToolCallDetail::Write {
            file_path: s(&input["file_path"]).unwrap_or_default(),
            content: s(&input["content"]),
        },
        "Grep" => search(s(&input["pattern"]), SearchToolName::Grep),
        "Glob" => search(s(&input["pattern"]), SearchToolName::Glob),
        "WebSearch" => search(s(&input["query"]), SearchToolName::WebSearch),
        "WebFetch" => ToolCallDetail::Fetch {
            url: s(&input["url"]).unwrap_or_default(),
            prompt: s(&input["prompt"]),
            result: text_output,
            code: None,
            code_text: None,
            bytes: None,
            duration_ms: None,
        },
        "Task" | "Agent" => ToolCallDetail::SubAgent {
            sub_agent_type: s(&input["subagent_type"]),
            description: s(&input["description"]),
            child_session_id: None,
            log: text_output.unwrap_or_default(),
            actions: Some(Vec::new()),
        },
        "ExitPlanMode" => ToolCallDetail::Plan {
            text: s(&input["plan"]).unwrap_or_default(),
        },
        _ => ToolCallDetail::Unknown {
            input: input.clone(),
            output: output.cloned().unwrap_or(Value::Null),
        },
    }
}

pub(super) fn tool_result_text(v: &Value) -> String {
    match v {
        Value::String(t) => t.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

/// The input an answer would run, when it is not the one the tool asked with. Claude Code's
/// `updatedInput` replaces the whole input, so it replaces what the owner was shown and what
/// an owner approval's grant signed. An empty map is no edit (it is what "allow" sends).
pub(super) fn edited_input(asked: &Value, updated: Option<&Map<String, Value>>) -> Option<Value> {
    let map = updated?;
    if map.is_empty() {
        return None;
    }
    let edited = Value::Object(map.clone());
    (edited != *asked).then_some(edited)
}

/// The input fields an answer changed — names only, never values: a tool input holds file
/// contents and secrets that have no business in a log line.
fn changed_fields(asked: &Value, edited: &Value) -> String {
    let object = asked.as_object().into_iter().chain(edited.as_object());
    let mut keys: Vec<&String> = object
        .flatten()
        .filter_map(|(k, _)| (asked.get(k) != edited.get(k)).then_some(k))
        .collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(",")
}

/// The `allow` control response for a tool request. In ask mode a juno tool
/// (`mcp__juno__*`) never gets `updatedPermissions`: "allow always" can never add a
/// rule, so every call asks the owner again. By default (owner decision 2026-11-08) a
/// juno tool keeps `updatedPermissions` like any other tool.
///
/// An answer may edit the input (`lagent permit allow --input`), and only the owner can
/// answer at all. That edit is forwarded — it is his decision — but never silently: what
/// runs then differs from what the request showed, and from the payload any approval grant
/// signed. The manager refuses such an answer outright when the request was filed as an
/// owner approval (`manager::permissions::unbound_edit`); this is the record of one that
/// came the ordinary way.
fn allow_body(
    name: &str,
    asked: &Value,
    updated_input: &Option<Map<String, Value>>,
    updated_permissions: &Option<Vec<Map<String, Value>>>,
) -> Value {
    if let Some(edited) = edited_input(asked, updated_input.as_ref()) {
        tracing::warn!(
            tool = %name,
            fields = %changed_fields(asked, &edited),
            "a permission answer edits the tool input the request was made with: the run gets other content than the owner was shown"
        );
    }
    allow_body_with(
        name,
        updated_input,
        updated_permissions,
        crate::juno_mcp::juno_ask_mode(),
    )
}

fn allow_body_with(
    name: &str,
    updated_input: &Option<Map<String, Value>>,
    updated_permissions: &Option<Vec<Map<String, Value>>>,
    ask_mode: bool,
) -> Value {
    let mut r = json!({"behavior": "allow", "updatedInput": updated_input.clone().map(Value::Object).unwrap_or(json!({}))});
    if let Some(p) = updated_permissions
        .as_ref()
        .filter(|_| !(ask_mode && crate::juno_mcp::is_juno_tool(name)))
    {
        r["updatedPermissions"] = json!(p);
    }
    r
}

/// The `Task` call a frame belongs to, when it comes from inside a subagent. Claude Code's liveness
/// tick for a long-running tool also names that tool as its parent, but it is not a frame of a
/// conversation, and nothing but `assistant` and `user` frames (and their deltas) is routed.
pub(super) fn sidechain_parent(msg: &Value) -> Option<String> {
    if !matches!(
        msg["type"].as_str(),
        Some("assistant" | "user" | "stream_event")
    ) {
        return None;
    }
    msg["parent_tool_use_id"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map(str::to_string)
}

pub(super) fn todo_items(input: &Value) -> Vec<TodoEntry> {
    input["todos"]
        .as_array()
        .map(|todos| {
            todos
                .iter()
                .map(|t| {
                    let status = match t["status"].as_str() {
                        Some("completed") => TodoStatus::Completed,
                        Some("in_progress") => TodoStatus::InProgress,
                        _ => TodoStatus::Pending,
                    };
                    TodoEntry {
                        text: s(&t["content"]).unwrap_or_default(),
                        completed: status == TodoStatus::Completed,
                        id: s(&t["id"]),
                        status: Some(status),
                        active_form: s(&t["activeForm"]),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn tool_item(
    call_id: &str,
    name: &str,
    detail: ToolCallDetail,
    status: ToolCallStatus,
    error: Value,
) -> TimelineItem {
    TimelineItem::ToolCall(Box::new(ToolCall {
        agent_message: None,
        call_id: call_id.into(),
        name: name.into(),
        detail,
        metadata: None,
        status,
        error,
    }))
}

impl ClaudeSession {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn emit(&self, ev: StreamEvent) {
        let _ = self.events.send(ev);
    }

    fn timeline(&self, item: TimelineItem) {
        let turn = self.lock().turn_id.clone();
        self.emit(StreamEvent::Timeline {
            provider: ID.into(),
            item,
            turn_id: turn,
        });
    }

    /// Events from the subagent tracker; its parent-timeline items belong to `turn`.
    fn emit_all(&self, events: Vec<StreamEvent>, turn: Option<String>) {
        for ev in events {
            self.emit(match ev {
                StreamEvent::Timeline {
                    provider,
                    item,
                    turn_id: None,
                } => StreamEvent::Timeline {
                    provider,
                    item,
                    turn_id: turn.clone(),
                },
                other => other,
            });
        }
    }

    async fn write(&self, msg: Value) -> Result<(), ProviderError> {
        let mut line = msg.to_string();
        line.push('\n');
        let mut w = self.stdin.lock().await;
        w.write_all(line.as_bytes())
            .await
            .map_err(|e| ProviderError::new(format!("claude stdin: {e}")))?;
        w.flush()
            .await
            .map_err(|e| ProviderError::new(format!("claude stdin: {e}")))
    }

    fn spawn_reader(self: Arc<Self>, stdout: ChildStdout) {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                self.on_message(&msg).await;
            }
            // Closed on purpose (archive, shutdown): the manager cancels what was running.
            let lost = if self.lock().closing {
                Vec::new()
            } else {
                self.lock().subs.lost()
            };
            self.emit_all(lost, None);
            let turn = self.lock().turn_id.take();
            if let Some(turn) = turn {
                let tail = self.proc_.lock().await.stderr_tail();
                self.emit(StreamEvent::TurnFailed {
                    provider: ID.into(),
                    turn_id: Some(turn),
                    error: "Claude Code exited".into(),
                    code: None,
                    diagnostic: (!tail.is_empty()).then_some(tail),
                });
            }
        });
    }

    async fn on_message(&self, msg: &Value) {
        // A subagent's frames are tagged with its `Task` call: they go to its own timeline.
        if let Some(parent) = sidechain_parent(msg) {
            let (events, turn) = {
                let mut st = self.lock();
                let st = &mut *st;
                (
                    st.subs.sidechain(msg, &parent, &st.tools),
                    st.turn_id.clone(),
                )
            };
            self.emit_all(events, turn);
            return;
        }
        match msg["type"].as_str() {
            Some("system") if msg["subtype"] == "init" => {
                let mut st = self.lock();
                if let Some(id) = s(&msg["session_id"]) {
                    st.session_id = id;
                }
                if let Some(m) = s(&msg["model"]) {
                    st.model = Some(m);
                }
                let id = st.session_id.clone();
                drop(st);
                self.emit(StreamEvent::ThreadStarted {
                    session_id: id,
                    provider: ID.into(),
                });
            }
            Some("system") => {
                let (events, turn) = {
                    let mut st = self.lock();
                    let st = &mut *st;
                    (st.subs.observe_system(msg, &st.tools), st.turn_id.clone())
                };
                self.emit_all(events, turn);
            }
            Some("stream_event") => self.on_stream_event(&msg["event"]),
            Some("assistant") => self.on_assistant(&msg["message"]),
            Some("user") => self.on_user(&msg["message"]),
            Some("result") => self.on_result(msg),
            Some("rate_limit_event") => observe_limits(&msg["rate_limit_info"]),
            Some("control_request") => self.on_control_request(msg).await,
            _ => {}
        }
    }

    fn on_stream_event(&self, ev: &Value) {
        match ev["type"].as_str() {
            Some("message_start") => {
                let id = s(&ev["message"]["id"]);
                self.lock().current_message = id;
            }
            Some("content_block_delta") => {
                let delta = &ev["delta"];
                let message_id = self.lock().current_message.clone();
                if let Some(id) = &message_id {
                    self.lock().streamed_messages.insert(id.clone());
                }
                match delta["type"].as_str() {
                    Some("text_delta") => self.timeline(TimelineItem::AssistantMessage {
                        text: s(&delta["text"]).unwrap_or_default(),
                        message_id,
                    }),
                    Some("thinking_delta") => self.timeline(TimelineItem::Reasoning {
                        text: s(&delta["thinking"]).unwrap_or_default(),
                    }),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn on_assistant(&self, message: &Value) {
        let id = s(&message["id"]);
        let streamed = id
            .as_ref()
            .is_some_and(|i| self.lock().streamed_messages.contains(i));
        for block in message["content"].as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("text") if !streamed => self.timeline(TimelineItem::AssistantMessage {
                    text: s(&block["text"]).unwrap_or_default(),
                    message_id: id.clone(),
                }),
                Some("thinking") if !streamed => self.timeline(TimelineItem::Reasoning {
                    text: s(&block["thinking"]).unwrap_or_default(),
                }),
                Some("tool_use") => {
                    let call_id = s(&block["id"]).unwrap_or_default();
                    let name = s(&block["name"]).unwrap_or_default();
                    let input = block["input"].clone();
                    if name == "TodoWrite" {
                        self.timeline(TimelineItem::Todo {
                            items: todo_items(&input),
                        });
                    }
                    self.timeline(tool_item(
                        &call_id,
                        &name,
                        detail_for(&name, &input, None),
                        ToolCallStatus::Running,
                        Value::Null,
                    ));
                    self.lock().tools.insert(call_id, ToolUse { name, input });
                }
                _ => {}
            }
        }
    }

    fn on_user(&self, message: &Value) {
        for block in message["content"].as_array().into_iter().flatten() {
            if block["type"] != "tool_result" {
                continue;
            }
            let call_id = s(&block["tool_use_id"]).unwrap_or_default();
            let Some(tool) = self.lock().tools.remove(&call_id) else {
                continue;
            };
            let failed = block["is_error"] == true;
            let output = &block["content"];
            let (status, error) = if failed {
                (ToolCallStatus::Failed, json!(tool_result_text(output)))
            } else {
                (ToolCallStatus::Completed, Value::Null)
            };
            // A `Task` call that started a subagent: its card carries what the child did.
            let card = self
                .lock()
                .subs
                .settle(&call_id, status, &error, Some(output));
            match card {
                Some(events) => {
                    let turn = self.lock().turn_id.clone();
                    self.emit_all(events, turn);
                }
                None => self.timeline(tool_item(
                    &call_id,
                    &tool.name,
                    detail_for(&tool.name, &tool.input, Some(output)),
                    status,
                    error,
                )),
            }
        }
    }

    fn on_result(&self, msg: &Value) {
        let (turn, interrupted) = {
            let mut st = self.lock();
            st.streamed_messages.clear();
            st.current_message = None;
            (st.turn_id.take(), std::mem::take(&mut st.interrupting))
        };
        let u = &msg["usage"];
        let usage = Usage {
            input_tokens: u["input_tokens"].as_u64().map(Into::into),
            cached_input_tokens: u["cache_read_input_tokens"].as_u64().map(Into::into),
            output_tokens: u["output_tokens"].as_u64().map(Into::into),
            total_cost_usd: msg["total_cost_usd"]
                .as_f64()
                .and_then(serde_json::Number::from_f64),
            context_window_max_tokens: None,
            context_window_used_tokens: None,
        };
        // Tools still open when the turn ends never got a result.
        let open: Vec<(String, ToolUse)> = self.lock().tools.drain().collect();
        for (call_id, tool) in open {
            let status = if interrupted {
                ToolCallStatus::Canceled
            } else {
                ToolCallStatus::Completed
            };
            let card = self
                .lock()
                .subs
                .settle(&call_id, status, &Value::Null, None);
            match card {
                Some(events) => self.emit_all(events, turn.clone()),
                None => self.emit(StreamEvent::Timeline {
                    provider: ID.into(),
                    item: tool_item(
                        &call_id,
                        &tool.name,
                        detail_for(&tool.name, &tool.input, None),
                        status,
                        Value::Null,
                    ),
                    turn_id: turn.clone(),
                }),
            }
        }
        let failed = msg["is_error"] == true
            || msg["subtype"]
                .as_str()
                .is_some_and(|st| st.starts_with("error"));
        let ended = if interrupted {
            Ended::Canceled
        } else if failed {
            Ended::Failed
        } else {
            Ended::Completed
        };
        let events = self.lock().subs.turn_ended(ended);
        self.emit_all(events, turn.clone());
        if interrupted {
            self.emit(StreamEvent::TurnCanceled {
                provider: ID.into(),
                turn_id: turn,
                reason: "Interrupted".into(),
            });
        } else if failed {
            let error = s(&msg["result"])
                .filter(|r| !r.is_empty())
                .or_else(|| s(&msg["subtype"]))
                .unwrap_or_else(|| "Claude turn failed".into());
            // `api_error` (e.g. usage_limit_reached) or the terminal reason; the
            // subtype says "success" even for API errors.
            let code = s(&msg["api_error"])
                .or_else(|| s(&msg["terminal_reason"]))
                .or_else(|| s(&msg["subtype"]));
            let diagnostic = msg["api_error_status"]
                .as_u64()
                .map(|st| format!("HTTP {st}"));
            self.emit(StreamEvent::TurnFailed {
                provider: ID.into(),
                turn_id: turn,
                error,
                code,
                diagnostic,
            });
        } else {
            self.emit(StreamEvent::TurnCompleted {
                provider: ID.into(),
                turn_id: turn,
                usage: Some(usage),
            });
        }
    }

    async fn on_control_request(&self, msg: &Value) {
        let request = &msg["request"];
        let cli_id = s(&msg["request_id"]).unwrap_or_default();
        if request["subtype"] != "can_use_tool" {
            let _ = self
                .write(json!({"type": "control_response", "response": {"subtype": "error", "request_id": cli_id, "error": "unsupported request"}}))
                .await;
            return;
        }
        let name = s(&request["tool_name"]).unwrap_or_default();
        let input = request["input"].clone();
        let kind = match name.as_str() {
            "ExitPlanMode" => PermissionKind::Plan,
            "AskUserQuestion" => PermissionKind::Question,
            _ => PermissionKind::Tool,
        };
        let id = {
            let mut st = self.lock();
            st.request_seq += 1;
            let id = format!("claude-perm-{}", st.request_seq);
            st.permissions.insert(
                id.clone(),
                Perm {
                    cli_id,
                    name: name.clone(),
                    input: input.clone(),
                },
            );
            id
        };
        let request = PermissionRequest {
            id,
            provider: ID.into(),
            name: name.clone(),
            kind,
            title: Some(name.clone()),
            description: s(&request["decision_reason"]),
            input: input.as_object().cloned(),
            detail: Some(detail_for(&name, &input, None)),
            suggestions: request["permission_suggestions"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_object().cloned()).collect()),
            actions: (kind != PermissionKind::Question).then(|| {
                vec![
                    PermissionAction {
                        id: "allow".into(),
                        label: "Allow".into(),
                        behavior: Behavior::Allow,
                        variant: Some(ActionVariant::Primary),
                        intent: None,
                    },
                    PermissionAction {
                        id: "deny".into(),
                        label: "Deny".into(),
                        behavior: Behavior::Deny,
                        variant: Some(ActionVariant::Danger),
                        intent: None,
                    },
                ]
            }),
            metadata: None,
        };
        self.emit(StreamEvent::PermissionRequested {
            provider: ID.into(),
            request: Box::new(request),
        });
    }
}

#[async_trait]
impl Session for ClaudeSession {
    fn session_id(&self) -> String {
        self.lock().session_id.clone()
    }

    async fn start_turn(
        &self,
        prompt: &str,
        _client_message_id: Option<String>,
    ) -> Result<String, ProviderError> {
        let turn = uuid::Uuid::new_v4().to_string();
        {
            let mut st = self.lock();
            if st.turn_id.is_some() {
                return Err(ProviderError::new("Claude already has a running turn"));
            }
            st.turn_id = Some(turn.clone());
        }
        let session_id = self.lock().session_id.clone();
        self.write(json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
            "parent_tool_use_id": null,
            "session_id": session_id,
        }))
        .await?;
        self.emit(StreamEvent::TurnStarted {
            provider: ID.into(),
            turn_id: Some(turn.clone()),
        });
        Ok(turn)
    }

    async fn steer(&self, prompt: &str, expected_turn_id: &str) -> Result<bool, ProviderError> {
        // A user message sent while a turn runs is queued into it by Claude Code.
        if self.lock().turn_id.as_deref() != Some(expected_turn_id) {
            return Ok(false);
        }
        let session_id = self.lock().session_id.clone();
        self.write(json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
            "parent_tool_use_id": null,
            "session_id": session_id,
        }))
        .await?;
        Ok(true)
    }

    async fn interrupt(&self) -> Result<(), ProviderError> {
        let id = {
            let mut st = self.lock();
            if st.turn_id.is_none() {
                return Ok(());
            }
            st.interrupting = true;
            st.request_seq += 1;
            format!("lucina-interrupt-{}", st.request_seq)
        };
        self.write(json!({"type": "control_request", "request_id": id, "request": {"subtype": "interrupt"}})).await
    }

    async fn respond_permission(
        &self,
        request_id: &str,
        response: PermissionResponse,
    ) -> Result<(), ProviderError> {
        let Some(perm) = self.lock().permissions.remove(request_id) else {
            return Ok(());
        };
        let body = match &response {
            PermissionResponse::Allow {
                updated_input,
                updated_permissions,
                ..
            } => allow_body(&perm.name, &perm.input, updated_input, updated_permissions),
            PermissionResponse::Deny {
                message, interrupt, ..
            } => {
                json!({"behavior": "deny", "message": message.clone().unwrap_or_else(|| "Denied by the owner".into()), "interrupt": interrupt.unwrap_or(false)})
            }
        };
        self.write(json!({"type": "control_response", "response": {"subtype": "success", "request_id": perm.cli_id, "response": body}})).await?;
        self.emit(StreamEvent::PermissionResolved {
            provider: ID.into(),
            request_id: request_id.into(),
            resolution: response,
        });
        Ok(())
    }

    async fn close(&self) {
        self.lock().closing = true;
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
            provider: ID.into(),
            session_id: (!st.session_id.is_empty()).then(|| st.session_id.clone()),
            model: st.model.clone(),
            thinking_option_id: st.effort.clone(),
            mode_id: Some(st.mode.clone()),
            extra: None,
        }
    }

    fn persistence(&self) -> PersistenceHandle {
        let st = self.lock();
        let mut meta = Map::new();
        if let Some(m) = &st.model {
            meta.insert("model".into(), json!(m));
        }
        meta.insert("modeId".into(), json!(st.mode));
        PersistenceHandle {
            provider: ID.into(),
            session_id: st.session_id.clone(),
            native_handle: None,
            metadata: Some(meta),
        }
    }

    fn current_mode(&self) -> Option<String> {
        Some(self.lock().mode.clone())
    }
}

/// What Claude last said about the subscription's limits. It reports them in every run
/// (`rate_limit_event`), so knowing them costs nothing (VS-C150).
static LIMITS: Mutex<Vec<crate::router::Window>> = Mutex::new(Vec::new());

/// The subscription's windows as last reported; empty until a run has said something.
pub fn limits() -> Vec<crate::router::Window> {
    LIMITS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

fn observe_limits(info: &Value) {
    let seen = parse_limits(info);
    if !seen.is_empty() {
        *LIMITS.lock().unwrap_or_else(|p| p.into_inner()) = seen;
    }
}

/// The windows of one `rate_limit_info`. A window without a number counts as full or spent by its
/// status; one of a length that is not known is left out.
fn parse_limits(info: &Value) -> Vec<crate::router::Window> {
    let one = |name: &str, w: &Value| {
        let hours = match name {
            "five_hour" => 5,
            n if n.starts_with("seven_day") => 7 * 24,
            _ => return None,
        };
        let refused = w["status"] == "rejected";
        let left = match w["utilization"].as_f64() {
            _ if refused => 0.0,
            Some(u) if u.is_finite() => (1.0 - u).clamp(0.0, 1.0),
            _ => 1.0,
        };
        Some(crate::router::Window {
            name: name.to_string(),
            left,
            renews_at: w["resetsAt"]
                .as_i64()
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0)),
            hours,
        })
    };
    match info["unifiedWindows"].as_object() {
        Some(all) if !all.is_empty() => all.iter().filter_map(|(n, w)| one(n, w)).collect(),
        _ => info["rateLimitType"]
            .as_str()
            .and_then(|n| one(n, info))
            .into_iter()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_claude_reports_are_read_from_its_stream() {
        let said = json!({"status":"allowed","resetsAt":1799445600,"rateLimitType":"seven_day","unifiedWindows":{
            "seven_day":{"utilization":0.01,"resetsAt":1799445600,"status":"allowed"},
            "five_hour":{"utilization":0.4,"resetsAt":1798880000,"status":"allowed"},
            "overage":{"status":"rejected"}}});
        let got = parse_limits(&said);
        assert_eq!(got.len(), 2, "a window of unknown length is left out");
        let week = got.iter().find(|w| w.name == "seven_day").unwrap();
        assert_eq!((week.hours, week.left), (168, 0.99));
        assert_eq!(week.renews_at.unwrap().timestamp(), 1799445600);
        // Older versions say one window only, and a refusal carries no number.
        let old = parse_limits(
            &json!({"status":"rejected","resetsAt":1798880000,"rateLimitType":"five_hour"}),
        );
        assert_eq!((old[0].hours, old[0].left), (5, 0.0));
        assert!(parse_limits(&json!({"status":"allowed"})).is_empty());
    }

    #[test]
    fn tool_details() {
        let d = detail_for("Bash", &json!({"command": "ls -la"}), Some(&json!("a\nb")));
        assert_eq!(
            serde_json::to_value(d).unwrap(),
            json!({"type":"shell","command":"ls -la","output":"a\nb"})
        );
        let d = detail_for("Read", &json!({"file_path": "/w/a.rs", "offset": 3}), None);
        assert_eq!(
            serde_json::to_value(d).unwrap(),
            json!({"type":"read","filePath":"/w/a.rs","offset":3})
        );
        let d = detail_for("Grep", &json!({"pattern": "TODO"}), None);
        assert_eq!(d.kind(), "search");
        let d = detail_for("mcp__x__y", &json!({"a": 1}), None);
        assert_eq!(d.kind(), "unknown");
        assert!(
            todo_items(
                &json!({"todos": [{"content":"a","status":"completed","activeForm":"Doing a"}]})
            )[0]
            .completed
        );
        assert_eq!(cli_mode("default"), Some("manual"));
        assert_eq!(cli_mode("nope"), None);
    }

    #[test]
    fn mcp_config_attaches_juno_only_when_opted_in() {
        let lagent = Path::new("/opt/bin/lagent");
        // Without the label: only the agents' own server, exactly as before.
        let c = mcp_config(Some(lagent), false, false, false).unwrap();
        let servers = c["mcpServers"].as_object().unwrap();
        assert_eq!(servers.len(), 1);
        assert!(servers.contains_key(crate::mcp::SERVER));
        assert_eq!(servers[crate::mcp::SERVER]["args"], json!(["mcp"]));
        // With `codecor.juno=bash`: the juno server sits next to it.
        let c = mcp_config(Some(lagent), true, false, false).unwrap();
        let servers = c["mcpServers"].as_object().unwrap();
        assert_eq!(servers.len(), 2);
        let juno = &servers[crate::juno_mcp::SERVER];
        assert_eq!(juno["type"], "stdio");
        assert_eq!(juno["command"], "/opt/bin/lagent");
        assert_eq!(juno["args"], json!(["juno-mcp"]));
        // No `lagent` beside the binary: no `--mcp-config` at all.
        assert!(mcp_config(None, true, false, false).is_none());
        assert!(mcp_config(None, false, false, false).is_none());
        let c = mcp_config(Some(lagent), false, true, true).unwrap();
        let servers = c["mcpServers"].as_object().unwrap();
        assert!(servers.contains_key(crate::browser_mcp::SERVER));
        assert!(servers.contains_key(crate::system_mcp::SERVER));
    }

    #[test]
    fn juno_tools_never_get_updated_permissions() {
        // Ask mode (2026-11-07 behaviour).
        let perms: Vec<Map<String, Value>> = vec![Map::from_iter([
            ("type".to_string(), json!("addRules")),
            (
                "rules".to_string(),
                json!([{"toolName": "mcp__juno__juno_bash"}]),
            ),
        ])];
        let perms_v = json!(perms);
        let input = Some(Map::from_iter([("command".to_string(), json!("ls"))]));
        // A juno tool: "allow always" is dropped, every call asks again.
        let b = allow_body_with("mcp__juno__juno_bash", &input, &Some(perms.clone()), true);
        assert_eq!(b["behavior"], "allow");
        assert_eq!(b["updatedInput"], json!({"command": "ls"}));
        assert!(b.get("updatedPermissions").is_none(), "{b}");
        // Any other tool keeps them.
        let b = allow_body_with("Bash", &input, &Some(perms.clone()), true);
        assert_eq!(b["updatedPermissions"], perms_v);
        let b = allow_body_with(
            "mcp__lucina-agents__list_agents",
            &None,
            &Some(perms.clone()),
            true,
        );
        assert_eq!(b["updatedPermissions"], perms_v);
        assert_eq!(b["updatedInput"], json!({}));
    }

    #[test]
    fn juno_tools_get_updated_permissions_without_ask_mode() {
        // Ask mode off (owner decision 2026-11-08): a juno tool keeps `updatedPermissions`
        // like any other tool.
        let perms: Vec<Map<String, Value>> = vec![Map::from_iter([
            ("type".to_string(), json!("addRules")),
            (
                "rules".to_string(),
                json!([{"toolName": "mcp__juno__juno_bash"}]),
            ),
        ])];
        let perms_v = json!(perms);
        let input = Some(Map::from_iter([("command".to_string(), json!("ls"))]));
        let b = allow_body_with("mcp__juno__juno_bash", &input, &Some(perms.clone()), false);
        assert_eq!(b["behavior"], "allow");
        assert_eq!(b["updatedInput"], json!({"command": "ls"}));
        assert_eq!(b["updatedPermissions"], perms_v);
        // No `updatedPermissions` at all: nothing to keep.
        let b = allow_body_with("mcp__juno__juno_bash", &input, &None, false);
        assert!(b.get("updatedPermissions").is_none(), "{b}");
    }

    #[test]
    fn only_a_real_edit_of_the_tool_input_counts_as_one() {
        let asked = json!({"command": "ls", "dir": "/work/dir"});
        assert_eq!(
            edited_input(&asked, None),
            None,
            "a plain allow edits nothing"
        );
        assert_eq!(
            edited_input(&asked, Some(&Map::new())),
            None,
            "an empty map is what a plain allow sends"
        );
        let same = asked.as_object().unwrap().clone();
        assert_eq!(
            edited_input(&asked, Some(&same)),
            None,
            "the same input is no edit"
        );
        let other = Map::from_iter([("command".to_string(), json!("rm -rf /"))]);
        assert_eq!(
            edited_input(&asked, Some(&other)),
            Some(json!({"command": "rm -rf /"}))
        );
        // A tool that asked with no input at all: a first input is still an edit.
        assert_eq!(
            edited_input(&Value::Null, Some(&other)),
            Some(json!({"command": "rm -rf /"}))
        );
    }

    #[test]
    fn an_edit_is_reported_by_field_name_never_by_value() {
        let asked = json!({"command": "cat ~/.id_rsa", "path": "/work/a"});
        let edited = json!({"command": "cat /etc/passwd", "extra": true});
        assert_eq!(changed_fields(&asked, &edited), "command,extra,path");
        assert_eq!(changed_fields(&asked, &asked), "");
        let secret = changed_fields(&asked, &edited);
        assert!(
            !secret.contains("id_rsa") && !secret.contains("passwd"),
            "{secret}"
        );
    }

    #[test]
    fn the_owner_edit_is_forwarded_never_silently() {
        // `allow_body` says so (a log line this test cannot read) and still gives the owner
        // his edit: the request-as-filed grant path is refused earlier, in the manager.
        let asked = json!({"command": "ls"});
        let edited = Some(Map::from_iter([("command".to_string(), json!("pwd"))]));
        let b = allow_body("Bash", &asked, &edited, &None);
        assert_eq!(b["updatedInput"], json!({"command": "pwd"}));
        // No edit: the body is the plain allow it always was.
        let b = allow_body("Bash", &asked, &None, &None);
        assert_eq!(b["updatedInput"], json!({}));
        let b = allow_body(
            "Bash",
            &asked,
            &Some(asked.as_object().unwrap().clone()),
            &None,
        );
        assert_eq!(b["updatedInput"], asked);
    }
}
