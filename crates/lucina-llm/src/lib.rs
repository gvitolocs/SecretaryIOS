//! Chat client for OpenAI-compatible `/chat/completions`: DeepSeek, the local Qwen gateway and Mistral.
//! [`Dialect`] holds what Mistral does differently; the type keeps its old name, [`DeepSeek`].
//!
//! - Chat completions with **tool/function calling** ([`Tool`], [`ToolCall`]).
//! - **SSE streaming** ([`DeepSeek::stream`]): content deltas to a callback,
//!   tool-call fragments assembled into whole calls.
//! - Per-request timeout, **retry with backoff** on 429/5xx and transport
//!   errors (honouring `Retry-After`), no retry on other 4xx.
//! - **Token usage** logged per call (`tracing` target `lucina_llm::usage`)
//!   and summed in [`UsageTotals`].
//! - The API key is read from `DEEPSEEK_KEY_FILE` (re-read every 5 s, so a
//!   rotation lands without a restart) or `DEEPSEEK_API_KEY` (`MISTRAL_*` for
//!   Mistral); it is never logged or printed (`Debug` redacts it).
//!
//! [`ChatModel`] is the seam the agent loop uses; tests plug in a scripted
//! model instead of the network.
//!
//! [`FreeChain`] is how the server asks the free models: Qoder first, the other
//! free choices behind it, and a paid provider in the chain only when the owner
//! named it as the primary.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod chain;
mod fallback;
mod qoder;

pub use chain::{FreeChain, LegState};
pub use fallback::{should_fallback, FallbackModel, FallbackSnapshot, PAYMENT_COOLDOWN};
pub use qoder::{
    free_qoder_model, free_qoder_model_on, listed_free_models, paid_qoder_model,
    qoder_lane_refused, turn_tier, with_turn_tier, QoderConfig, QoderFree, Tier, TurnTier,
    DEFAULT_HARD_TIMEOUT, KNOWN_FREE_QODER_MODELS, QODER_DEFAULT_MODEL,
};

pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com/v1";
pub const DEFAULT_MODEL: &str = "deepseek-flash";
pub const PRO_MODEL: &str = "deepseek-v4-pro";
pub const MISTRAL_BASE_URL: &str = "https://api.mistral.ai/v1";
pub const MISTRAL_MODEL: &str = "mistral-small-latest";
/// A llama-server on another machine, reached over the tailnet.
pub const RAFFY_BASE_URL: &str = "http://100.74.158.126:8080/v1";
pub const RAFFY_MODEL: &str = "qwen3-4b";

// ---------------------------------------------------------------- wire types

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    /// JSON-encoded arguments, as the model produced them.
    #[serde(default)]
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type", default = "function_type")]
    pub kind: String,
    pub function: FunctionCall,
}

fn function_type() -> String {
    "function".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(default, deserialize_with = "text_or_chunks")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// DeepSeek thinking models: kept and sent back within a tool loop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
}

/// The text of a `content` value: a string, or Mistral's list of chunks, where only `text` chunks are
/// the answer (a reasoning model also sends `thinking` chunks).
fn chunk_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => {
            let text: String = parts
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .collect();
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

/// The reasoning in a list of chunks: `{"type": "thinking", "thinking": [{"type": "text", "text": …}]}`.
fn chunk_thinking(v: &Value) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["type"] == "thinking")
        .filter_map(|p| p["thinking"].as_array())
        .flatten()
        .filter_map(|t| t["text"].as_str())
        .collect()
}

fn text_or_chunks<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<Value>::deserialize(d)?.and_then(|v| chunk_text(&v)))
}

impl Message {
    fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }
    }
    pub fn system(content: impl Into<String>) -> Self {
        Self::new(Role::System, content)
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content)
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content)
    }
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_call_id: Some(call_id.into()),
            ..Self::new(Role::Tool, content)
        }
    }
    pub fn text(&self) -> &str {
        self.content.as_deref().unwrap_or("")
    }
}

/// A function the model may call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolFunction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolFunction {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl Tool {
    pub fn function(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
    ) -> Self {
        Self {
            kind: "function".into(),
            function: ToolFunction {
                name: name.into(),
                description: description.into(),
                parameters,
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub prompt_cache_hit_tokens: u64,
    #[serde(default)]
    pub prompt_cache_miss_tokens: u64,
}

/// A chat request. `model: None` uses the client's default model.
#[derive(Debug, Clone, Default)]
pub struct ChatRequest {
    pub model: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
    /// `"auto"` (default with tools), `"none"`, `"required"`.
    pub tool_choice: Option<String>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    /// Free-form purpose for the usage log (`chat`, `briefing`, ...).
    pub purpose: &'static str,
    /// JSON output mode (`response_format: {type: "json_object"}`); the
    /// prompt must ask for JSON and show the shape.
    pub json_object: bool,
    /// DeepSeek thinking (`thinking: {type: enabled|disabled}`); `None` leaves
    /// the model's default. Reasoning tokens count against `max_tokens`.
    pub thinking: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatResponse {
    pub message: Message,
    pub finish_reason: Option<String>,
    pub usage: Option<Usage>,
    pub model: String,
}

/// DeepSeek sometimes writes its tool calls into the text in its own markup
/// (`<｜DSML｜function_calls> <｜DSML｜invoke name="x"> <｜DSML｜parameter
/// name="k" string="true">v</｜DSML｜parameter> …`, bars and spacing vary)
/// instead of returning structured `tool_calls`. Turn such text back into
/// tool calls so the loop runs them and the markup never reaches a user.
/// Only when there are no structured calls and the text has DSML `invoke`s.
pub fn recover_text_tool_calls(msg: &mut Message) {
    if msg.tool_calls.as_ref().is_some_and(|c| !c.is_empty()) {
        return;
    }
    let Some(text) = msg.content.as_deref() else {
        return;
    };
    if !text.contains("DSML") || !text.contains("invoke name=\"") {
        return;
    }
    let calls = parse_dsml_calls(text);
    if calls.is_empty() {
        return;
    }
    // Keep only what came before the markup (an intro sentence, if any).
    let cut = text
        .find("DSML")
        .and_then(|i| text[..i].rfind('<'))
        .unwrap_or(text.len());
    let rest = text[..cut].trim();
    msg.content = (!rest.is_empty()).then(|| rest.to_owned());
    msg.tool_calls = Some(calls);
}

/// Raw tool-call markup in a reply text: DeepSeek DSML (`<｜｜DSML｜｜ calls>`),
/// its special tokens (`<｜tool▁calls▁begin｜>`), `<tool_call>` / `<function_calls>`
/// blocks. Such text is never an answer for the owner (seen live 2026-10-25 in
/// a drive loop): re-ask, or fail honestly.
pub fn has_tool_markup(text: &str) -> bool {
    const MARKS: &[&str] = &[
        "DSML",
        "<\u{ff5c}tool",
        "<tool_call",
        "</tool_call",
        "<function_calls",
        "<invoke name=\"",
        "<|tool_call",
    ];
    MARKS.iter().any(|m| text.contains(m))
}

fn parse_dsml_calls(text: &str) -> Vec<ToolCall> {
    const INVOKE: &str = "invoke name=\"";
    const PARAM: &str = "parameter name=\"";
    let mut calls = Vec::new();
    let starts: Vec<usize> = text.match_indices(INVOKE).map(|(i, _)| i).collect();
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(text.len());
        let seg = &text[start + INVOKE.len()..end];
        let Some(q) = seg.find('"') else { continue };
        let name = seg[..q].trim().to_owned();
        if name.is_empty() {
            continue;
        }
        let mut args = serde_json::Map::new();
        let mut rest = &seg[q..];
        while let Some(p) = rest.find(PARAM) {
            rest = &rest[p + PARAM.len()..];
            let Some(q) = rest.find('"') else { break };
            let key = rest[..q].to_owned();
            let Some(gt) = rest.find('>') else { break };
            let attrs = &rest[q..gt];
            let as_string = !attrs.contains("string=\"false\"");
            let body = &rest[gt + 1..];
            let close = body.find("</").unwrap_or(body.len());
            let raw = &body[..close];
            let value = if as_string {
                Value::String(raw.to_owned())
            } else {
                serde_json::from_str(raw.trim()).unwrap_or_else(|_| Value::String(raw.to_owned()))
            };
            args.insert(key, value);
            rest = &body[close..];
        }
        calls.push(ToolCall {
            id: format!("call_dsml_{n}"),
            kind: "function".into(),
            function: FunctionCall {
                name,
                arguments: Value::Object(args).to_string(),
            },
        });
    }
    calls
}

impl ChatResponse {
    pub fn tool_calls(&self) -> &[ToolCall] {
        self.message.tool_calls.as_deref().unwrap_or(&[])
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("no model API key (DEEPSEEK_KEY_FILE / DEEPSEEK_API_KEY, MISTRAL_KEY_FILE / MISTRAL_API_KEY)")]
    NoKey,
    /// Nothing free can answer: no `qodercli` to run and no free HTTP model keyed. Kept apart from
    /// [`NoKey`](Self::NoKey) because that one names a paid provider's variables, and an owner who has
    /// configured nothing should be pointed at the free remedy (TC-C038 review, finding 7).
    #[error("no free model here: no qodercli to run (LUCINA_QODER_FALLBACK=off takes it out) and MISTRAL_KEY_FILE / MISTRAL_API_KEY are unset")]
    NoModel,
    /// A notebook keeps its documents on this machine, and the model here is not answering. Kept apart
    /// from [`NoModel`](Self::NoModel) because that one is about the free *cloud* lanes and points the
    /// owner at a key, while this one is the route that must not be left for a cloud model at all
    /// (TC-C038, finding 1).
    #[error("the local model is not available (`LUCINA_NOTEBOOKS_QWEN_URL`)")]
    NoLocalModel,
    #[error("model HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("model request timed out")]
    Timeout,
    #[error("model transport: {0}")]
    Transport(String),
    #[error("model response: {0}")]
    Decode(String),
}

impl LlmError {
    pub fn retryable(&self) -> bool {
        match self {
            LlmError::Status { status, .. } => *status == 429 || *status >= 500,
            LlmError::Timeout | LlmError::Transport(_) => true,
            LlmError::NoKey | LlmError::NoModel | LlmError::NoLocalModel | LlmError::Decode(_) => {
                false
            }
        }
    }

    /// The error's class alone (`"status-429"`, `"timeout"`, `"transport"`, …): what a log line says
    /// about a failure. A provider's body and a CLI's own words ride inside [`LlmError::Status`] and
    /// [`LlmError::Transport`], and the redactor does not pass through a log statement, so anything
    /// printed goes through here (TC-C038 review, finding 12).
    pub fn code(&self) -> String {
        match self {
            LlmError::Status { status, .. } => format!("status-{status}"),
            LlmError::Timeout => "timeout".into(),
            LlmError::Transport(_) => "transport".into(),
            LlmError::Decode(_) => "decode".into(),
            LlmError::NoKey => "no-key".into(),
            LlmError::NoModel => "no-model".into(),
            LlmError::NoLocalModel => "no-local-model".into(),
        }
    }
}

/// What the agent loop needs from a model.
#[async_trait::async_trait]
pub trait ChatModel: Send + Sync {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse, LlmError>;

    /// Like [`complete`](Self::complete), but `on_delta` gets the reply text as the model writes it, for a
    /// listener that speaks the first sentence before the rest exists (the voice stream of
    /// `POST /api/secretary/chat`). The default has nothing to stream: it completes, then hands the whole
    /// text over as one delta, so scripted and wrapped models keep working. The returned response is the
    /// same as `complete` would give.
    async fn complete_streaming(
        &self,
        request: ChatRequest,
        on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
    ) -> Result<ChatResponse, LlmError> {
        let response = self.complete(request).await?;
        let text = response.message.text();
        if !text.is_empty() {
            on_delta(text);
        }
        Ok(response)
    }
}

// ---------------------------------------------------------------- client

/// Where the key comes from. Never printed.
#[derive(Clone)]
pub enum KeySource {
    File(PathBuf),
    Inline(String),
    None,
}

impl std::fmt::Debug for KeySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeySource::File(p) => write!(f, "File({})", p.display()),
            KeySource::Inline(_) => f.write_str("Inline(<redacted>)"),
            KeySource::None => f.write_str("None"),
        }
    }
}

/// Which API's rules a request follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dialect {
    /// DeepSeek and the local Qwen gateway.
    #[default]
    DeepSeek,
    /// Mistral has no `stream_options` or `thinking`, takes no `reasoning_content` back, and wants tool
    /// call ids of exactly 9 letters and digits.
    Mistral,
}

impl Dialect {
    pub fn name(self) -> &'static str {
        match self {
            Dialect::DeepSeek => "deepseek",
            Dialect::Mistral => "mistral",
        }
    }
}

/// A URL whose host is this machine: `localhost` by name, or a loopback address (`127.0.0.0/8`, `::1`).
/// The host is taken from the parsed URL, never from a prefix of the string: an IPv6 host arrives
/// bracketed (`[::1]`), and a name that merely starts with `127.` (a host like `127.evil.example`) is a
/// domain, not a loopback address.
pub fn host_is_loopback(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // `host_str` keeps the brackets of an IPv6 literal; `IpAddr` wants them off.
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

#[derive(Debug, Clone)]
pub struct DeepSeekConfig {
    pub base_url: String,
    pub model: String,
    pub key: KeySource,
    pub timeout: Duration,
    pub max_retries: u32,
    /// First backoff step; doubles per retry (plus jitter), capped at 10 s.
    pub backoff: Duration,
    pub dialect: Dialect,
}

impl DeepSeekConfig {
    /// The provider as logs and /health name it: `local` for a Mistral-dialect model whose base URL is on this
    /// machine, else the dialect's name (a DeepSeek-dialect model on loopback is still `deepseek`).
    pub fn provider_label(&self) -> &'static str {
        if self.dialect == Dialect::Mistral && host_is_loopback(&self.base_url) {
            "local"
        } else {
            self.dialect.name()
        }
    }

    /// Is a key here, asked of the config so no client has to exist to answer it (TC-C038, finding 1):
    /// the default provider builds no paid client, yet `/health` still says what that provider holds.
    /// Says only whether one is there — never what it is.
    pub fn key_present(&self) -> bool {
        match &self.key {
            KeySource::Inline(k) => !clean_key(k).is_empty(),
            KeySource::None => false,
            KeySource::File(p) => {
                std::fs::read_to_string(p).is_ok_and(|raw| !clean_key(&raw).is_empty())
            }
        }
    }
}

impl Default for DeepSeekConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.into(),
            model: DEFAULT_MODEL.into(),
            key: KeySource::None,
            timeout: Duration::from_millis(90_000),
            max_retries: 3,
            backoff: Duration::from_millis(500),
            dialect: Dialect::DeepSeek,
        }
    }
}

impl DeepSeekConfig {
    /// `DEEPSEEK_BASE_URL`, `DEEPSEEK_MODEL`, `DEEPSEEK_TIMEOUT_MS`,
    /// `DEEPSEEK_MAX_RETRIES`, `DEEPSEEK_API_KEY` (wins, as in Node) or
    /// `DEEPSEEK_KEY_FILE`.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        Self::default().with_env("DEEPSEEK", get)
    }

    /// The same settings under `MISTRAL_*`. Without a key the client exists but every call is [`LlmError::NoKey`].
    pub fn mistral_from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            base_url: MISTRAL_BASE_URL.into(),
            model: MISTRAL_MODEL.into(),
            dialect: Dialect::Mistral,
            ..Self::default()
        }
        .with_env("MISTRAL", get)
    }

    /// The same settings under `RAFFY_*`: a llama-server started with `--jinja`, so the plain OpenAI
    /// rules ([`Dialect::DeepSeek`]) apply and only the base URL and the model differ. Without a key
    /// the client exists but every call is [`LlmError::NoKey`].
    pub fn raffy_from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            base_url: RAFFY_BASE_URL.into(),
            model: RAFFY_MODEL.into(),
            ..Self::default()
        }
        .with_env("RAFFY", get)
    }

    fn with_env(mut self, prefix: &str, get: impl Fn(&str) -> Option<String>) -> Self {
        let var = |name: &str| get(&format!("{prefix}_{name}"));
        if let Some(v) = var("BASE_URL") {
            self.base_url = v.trim().trim_end_matches('/').to_owned();
        }
        if let Some(v) = var("MODEL") {
            self.model = v.trim().to_owned();
        }
        if let Some(ms) = var("TIMEOUT_MS").and_then(|v| v.trim().parse::<u64>().ok()) {
            self.timeout = Duration::from_millis(ms.max(1000));
        }
        if let Some(n) = var("MAX_RETRIES").and_then(|v| v.trim().parse::<u32>().ok()) {
            self.max_retries = n.min(8);
        }
        self.key = match (var("API_KEY"), var("KEY_FILE")) {
            (Some(k), _) if !clean_key(&k).is_empty() => KeySource::Inline(clean_key(&k)),
            (_, Some(f)) if !f.trim().is_empty() => KeySource::File(PathBuf::from(f.trim())),
            _ => KeySource::None,
        };
        self
    }
}

/// An API key as a header can carry it. A paste can bring invisible characters along (the Mistral key
/// saved on 2026-11-02 had four stray bytes, and the API answered 401); no provider's key has any.
fn clean_key(raw: &str) -> String {
    raw.chars().filter(char::is_ascii_graphic).collect()
}

/// A tool call id Mistral accepts: kept when it already is 9 letters and digits, else a hash of it, so a
/// call and its result still match. Ids from another model or from DSML recovery are the longer ones.
fn mistral_tool_id(id: &str) -> String {
    if id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return id.to_owned();
    }
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut h = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    (0..9)
        .map(|_| {
            let c = ALPHABET[(h % 62) as usize] as char;
            h /= 62;
            c
        })
        .collect()
}

/// The messages as Mistral takes them back.
fn mistral_messages(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .cloned()
        .map(|mut m| {
            m.reasoning_content = None;
            m.tool_call_id = m.tool_call_id.as_deref().map(mistral_tool_id);
            for call in m.tool_calls.iter_mut().flatten() {
                call.id = mistral_tool_id(&call.id);
            }
            m
        })
        .collect()
}

/// Totals since start (exposed on the health route).
#[derive(Debug, Default)]
pub struct UsageTotals {
    pub calls: AtomicU64,
    pub failures: AtomicU64,
    pub prompt_tokens: AtomicU64,
    pub completion_tokens: AtomicU64,
}

impl UsageTotals {
    pub fn snapshot(&self) -> Value {
        serde_json::json!({
            "calls": self.calls.load(Ordering::Relaxed),
            "failures": self.failures.load(Ordering::Relaxed),
            "promptTokens": self.prompt_tokens.load(Ordering::Relaxed),
            "completionTokens": self.completion_tokens.load(Ordering::Relaxed),
        })
    }
}

struct KeyCache {
    value: String,
    checked: Option<Instant>,
}

pub struct DeepSeek {
    cfg: DeepSeekConfig,
    http: reqwest::Client,
    key_cache: Mutex<KeyCache>,
    pub usage: Arc<UsageTotals>,
    /// Whether a call may go out with no credential. See [`DeepSeek::key_optional`].
    key_optional: bool,
}

impl std::fmt::Debug for DeepSeek {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeepSeek").field("cfg", &self.cfg).finish()
    }
}

#[derive(Serialize)]
struct WireRequest<'a> {
    model: &'a str,
    messages: Cow<'a, [Message]>,
    #[serde(skip_serializing_if = "<[Tool]>::is_empty")]
    tools: &'a [Tool],
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Value>,
}

#[derive(Deserialize)]
struct WireResponse {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<WireChoice>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct WireChoice {
    message: Message,
    #[serde(default)]
    finish_reason: Option<String>,
}

fn jitter(max_ms: u64) -> u64 {
    let mut b = [0u8; 2];
    let _ = getrandom::fill(&mut b);
    u64::from(u16::from_le_bytes(b)) % max_ms.max(1)
}

impl DeepSeek {
    pub fn new(cfg: DeepSeekConfig) -> Result<Self, LlmError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("lucina-llm/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| LlmError::Transport(e.without_url().to_string()))?;
        Ok(Self {
            cfg,
            http,
            key_cache: Mutex::new(KeyCache {
                value: String::new(),
                checked: None,
            }),
            usage: Arc::new(UsageTotals::default()),
            key_optional: false,
        })
    }

    /// This address is asked whether or not a key is configured: the call goes out with no credential, and
    /// whatever the endpoint says is the answer. A model on the owner's own machine usually takes none —
    /// `llama-server` and `ollama` answer without one — so whether it is there is something only asking it can
    /// tell, and a key file cannot stand in for the question (`notebooks.rs`, TC-C038, finding 1). Every
    /// client built for a provider that does hold a key keeps [`LlmError::NoKey`], which is what the free
    /// chain's legs and `/health` read.
    pub fn key_optional(mut self) -> Self {
        self.key_optional = true;
        self
    }

    pub fn config(&self) -> &DeepSeekConfig {
        &self.cfg
    }

    /// Is a key available right now (without revealing it)? One rule with
    /// [`DeepSeekConfig::key_present`], which is the same question asked without a client.
    pub fn has_key(&self) -> bool {
        self.cfg.key_present()
    }

    fn api_key(&self) -> Option<String> {
        match &self.cfg.key {
            KeySource::Inline(k) => Some(k.clone()),
            KeySource::None => None,
            KeySource::File(path) => {
                let mut cache = self.key_cache.lock().unwrap_or_else(|e| e.into_inner());
                if cache
                    .checked
                    .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
                {
                    cache.value = std::fs::read_to_string(path)
                        .map(|s| clean_key(&s))
                        .unwrap_or_default();
                    cache.checked = Some(Instant::now());
                }
                (!cache.value.is_empty()).then(|| cache.value.clone())
            }
        }
    }

    fn body<'a>(&'a self, req: &'a ChatRequest, model: &'a str, stream: bool) -> WireRequest<'a> {
        let mistral = self.cfg.dialect == Dialect::Mistral;
        WireRequest {
            model,
            messages: if mistral {
                Cow::Owned(mistral_messages(&req.messages))
            } else {
                Cow::Borrowed(&req.messages)
            },
            tools: &req.tools,
            tool_choice: if req.tools.is_empty() {
                None
            } else {
                req.tool_choice.as_deref()
            },
            temperature: req.temperature,
            max_tokens: req.max_tokens,
            stream,
            stream_options: (stream && !mistral)
                .then(|| serde_json::json!({"include_usage": true})),
            response_format: req
                .json_object
                .then(|| serde_json::json!({"type": "json_object"})),
            thinking: req
                .thinking
                .filter(|_| !mistral)
                .map(|on| serde_json::json!({"type": if on { "enabled" } else { "disabled" }})),
        }
    }

    /// One HTTP attempt; returns the response once the status is 2xx.
    async fn send_once(
        &self,
        req: &ChatRequest,
        model: &str,
        stream: bool,
    ) -> Result<reqwest::Response, (LlmError, Option<Duration>)> {
        let key = match (self.api_key(), self.key_optional) {
            (Some(k), _) => Some(k),
            (None, true) => None,
            (None, false) => return Err((LlmError::NoKey, None)),
        };
        let url = format!(
            "{}/chat/completions",
            self.cfg.base_url.trim_end_matches('/')
        );
        let mut builder = self.http.post(url).json(&self.body(req, model, stream));
        if let Some(key) = key {
            builder = builder.bearer_auth(key);
        }
        if !stream {
            builder = builder.timeout(self.cfg.timeout);
        }
        let resp = builder.send().await.map_err(|e| {
            if e.is_timeout() {
                (LlmError::Timeout, None)
            } else {
                (LlmError::Transport(e.without_url().to_string()), None)
            }
        })?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|s| Duration::from_secs(s.min(10)));
        let body: String = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect();
        Err((
            LlmError::Status {
                status: status.as_u16(),
                body,
            },
            retry_after,
        ))
    }

    /// Send with retries on 429/5xx/transport errors.
    async fn send(
        &self,
        req: &ChatRequest,
        model: &str,
        stream: bool,
    ) -> Result<reqwest::Response, LlmError> {
        let mut attempt = 0u32;
        loop {
            match self.send_once(req, model, stream).await {
                Ok(resp) => return Ok(resp),
                Err((err, retry_after)) => {
                    if !err.retryable() || attempt >= self.cfg.max_retries {
                        return Err(err);
                    }
                    let base = self.cfg.backoff.as_millis() as u64 * (1u64 << attempt.min(5));
                    let wait = retry_after.unwrap_or_else(|| {
                        Duration::from_millis((base + jitter(base / 2 + 1)).min(10_000))
                    });
                    tracing::warn!(
                        provider = self.cfg.provider_label(),
                        model,
                        attempt = attempt + 1,
                        wait_ms = wait.as_millis() as u64,
                        error = err.code(),
                        "model retry"
                    );
                    tokio::time::sleep(wait).await;
                    attempt += 1;
                }
            }
        }
    }

    fn record(&self, purpose: &str, model: &str, usage: Option<&Usage>, started: Instant) {
        self.usage.calls.fetch_add(1, Ordering::Relaxed);
        let u = usage.cloned().unwrap_or_default();
        self.usage
            .prompt_tokens
            .fetch_add(u.prompt_tokens, Ordering::Relaxed);
        self.usage
            .completion_tokens
            .fetch_add(u.completion_tokens, Ordering::Relaxed);
        tracing::info!(
            target: "lucina_llm::usage",
            provider = self.cfg.provider_label(),
            purpose,
            model,
            prompt_tokens = u.prompt_tokens,
            completion_tokens = u.completion_tokens,
            total_tokens = u.total_tokens,
            cache_hit_tokens = u.prompt_cache_hit_tokens,
            ms = started.elapsed().as_millis() as u64,
            "model usage"
        );
    }

    /// Non-streaming completion.
    pub async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, LlmError> {
        let started = Instant::now();
        let model = req.model.clone().unwrap_or_else(|| self.cfg.model.clone());
        let result = async {
            let resp = self.send(&req, &model, false).await?;
            let text = resp.text().await.map_err(|e| {
                if e.is_timeout() {
                    LlmError::Timeout
                } else {
                    LlmError::Transport(e.without_url().to_string())
                }
            })?;
            let wire: WireResponse =
                serde_json::from_str(&text).map_err(|e| LlmError::Decode(e.to_string()))?;
            let choice = wire
                .choices
                .into_iter()
                .next()
                .ok_or_else(|| LlmError::Decode("no choices".into()))?;
            let mut message = choice.message;
            recover_text_tool_calls(&mut message);
            Ok(ChatResponse {
                message,
                finish_reason: choice.finish_reason,
                usage: wire.usage,
                model: wire.model.unwrap_or_else(|| model.clone()),
            })
        }
        .await;
        match &result {
            Ok(r) => self.record(req.purpose, &model, r.usage.as_ref(), started),
            Err(e) => {
                self.usage.failures.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(provider = self.cfg.provider_label(), purpose = req.purpose, model = %model, error = %e, "model call failed");
            }
        }
        result
    }

    /// Streaming completion: `on_delta` gets each content fragment; the
    /// assembled response (tool calls included) is returned at the end.
    pub async fn stream(
        &self,
        req: ChatRequest,
        mut on_delta: impl FnMut(&str) + Send,
    ) -> Result<ChatResponse, LlmError> {
        let started = Instant::now();
        let model = req.model.clone().unwrap_or_else(|| self.cfg.model.clone());
        let resp = match self.send(&req, &model, true).await {
            Ok(r) => r,
            Err(e) => {
                self.usage.failures.fetch_add(1, Ordering::Relaxed);
                return Err(e);
            }
        };
        let mut acc = StreamAccumulator::default();
        let mut buffer = String::new();
        let mut bytes = resp.bytes_stream();
        let deadline = tokio::time::Instant::now() + self.cfg.timeout;
        loop {
            let next = tokio::time::timeout_at(deadline, bytes.next())
                .await
                .map_err(|_| LlmError::Timeout)?;
            let Some(chunk) = next else { break };
            let chunk = chunk.map_err(|e| LlmError::Transport(e.without_url().to_string()))?;
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(pos) = buffer.find('\n') {
                let line: String = buffer.drain(..=pos).collect();
                if acc.feed_line(line.trim_end_matches(['\r', '\n']), &mut on_delta)? {
                    let r = acc.finish(&model);
                    self.record(req.purpose, &model, r.usage.as_ref(), started);
                    return Ok(r);
                }
            }
        }
        if !buffer.trim().is_empty() {
            acc.feed_line(buffer.trim(), &mut on_delta)?;
        }
        let r = acc.finish(&model);
        self.record(req.purpose, &model, r.usage.as_ref(), started);
        Ok(r)
    }
}

#[async_trait::async_trait]
impl ChatModel for DeepSeek {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse, LlmError> {
        self.chat(request).await
    }

    async fn complete_streaming(
        &self,
        request: ChatRequest,
        on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
    ) -> Result<ChatResponse, LlmError> {
        self.stream(request, |d| on_delta(d)).await
    }
}

/// Assembles OpenAI-style `chat.completion.chunk` events.
#[derive(Default)]
pub struct StreamAccumulator {
    content: String,
    reasoning: String,
    calls: Vec<ToolCall>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
    model: Option<String>,
}

impl StreamAccumulator {
    /// Feed one SSE line. Returns `true` on `data: [DONE]`.
    pub fn feed_line(
        &mut self,
        line: &str,
        on_delta: &mut (impl FnMut(&str) + ?Sized),
    ) -> Result<bool, LlmError> {
        let Some(data) = line.strip_prefix("data:") else {
            return Ok(false); // comments (": keep-alive"), event:, id:, blank
        };
        let data = data.trim();
        if data == "[DONE]" {
            return Ok(true);
        }
        if data.is_empty() {
            return Ok(false);
        }
        let v: Value = serde_json::from_str(data)
            .map_err(|e| LlmError::Decode(format!("stream chunk: {e}")))?;
        if let Some(m) = v.get("model").and_then(Value::as_str) {
            self.model = Some(m.to_owned());
        }
        if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
            self.usage = serde_json::from_value(u.clone()).ok();
        }
        let Some(choice) = v.get("choices").and_then(|c| c.get(0)) else {
            return Ok(false);
        };
        if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(fr.to_owned());
        }
        let Some(delta) = choice.get("delta") else {
            return Ok(false);
        };
        if let Some(content) = delta.get("content") {
            if let Some(text) = chunk_text(content).filter(|t| !t.is_empty()) {
                self.content.push_str(&text);
                on_delta(&text);
            }
            self.reasoning.push_str(&chunk_thinking(content));
        }
        if let Some(text) = delta.get("reasoning_content").and_then(Value::as_str) {
            self.reasoning.push_str(text);
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or(self.calls.len() as u64) as usize;
                while self.calls.len() <= index {
                    self.calls.push(ToolCall {
                        id: String::new(),
                        kind: "function".into(),
                        function: FunctionCall {
                            name: String::new(),
                            arguments: String::new(),
                        },
                    });
                }
                let slot = &mut self.calls[index];
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    slot.id = id.to_owned();
                }
                if let Some(f) = call.get("function") {
                    if let Some(name) = f.get("name").and_then(Value::as_str) {
                        slot.function.name.push_str(name);
                    }
                    if let Some(args) = f.get("arguments").and_then(Value::as_str) {
                        slot.function.arguments.push_str(args);
                    }
                }
            }
        }
        Ok(false)
    }

    pub fn finish(self, model: &str) -> ChatResponse {
        let calls: Vec<ToolCall> = self
            .calls
            .into_iter()
            .filter(|c| !c.function.name.is_empty())
            .collect();
        let mut message = Message {
            role: Role::Assistant,
            content: (!self.content.is_empty()).then_some(self.content),
            tool_calls: (!calls.is_empty()).then_some(calls),
            tool_call_id: None,
            reasoning_content: (!self.reasoning.is_empty()).then_some(self.reasoning),
        };
        recover_text_tool_calls(&mut message);
        ChatResponse {
            message,
            finish_reason: self.finish_reason,
            usage: self.usage,
            model: self.model.unwrap_or_else(|| model.to_owned()),
        }
    }
}

// ---------------------------------------------------------------- test double

/// A scripted model for tests: returns the queued responses in order and
/// records every request.
#[derive(Default)]
pub struct ScriptedModel {
    responses: Mutex<std::collections::VecDeque<Result<ChatResponse, LlmError>>>,
    pub requests: Mutex<Vec<ChatRequest>>,
}

impl ScriptedModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_text(&self, text: &str) -> &Self {
        self.push(Ok(ChatResponse {
            message: Message::assistant(text),
            finish_reason: Some("stop".into()),
            usage: None,
            model: "scripted".into(),
        }))
    }

    /// One assistant turn with tool calls: `(name, arguments json)`.
    pub fn push_calls(&self, calls: &[(&str, Value)]) -> &Self {
        let calls = calls
            .iter()
            .enumerate()
            .map(|(i, (name, args))| ToolCall {
                id: format!("call_{}_{i}", self.requests_len()),
                kind: "function".into(),
                function: FunctionCall {
                    name: (*name).into(),
                    arguments: args.to_string(),
                },
            })
            .collect();
        self.push(Ok(ChatResponse {
            message: Message {
                role: Role::Assistant,
                content: None,
                tool_calls: Some(calls),
                tool_call_id: None,
                reasoning_content: None,
            },
            finish_reason: Some("tool_calls".into()),
            usage: None,
            model: "scripted".into(),
        }))
    }

    pub fn push(&self, r: Result<ChatResponse, LlmError>) -> &Self {
        self.responses.lock().unwrap().push_back(r);
        self
    }

    fn requests_len(&self) -> usize {
        self.responses.lock().unwrap().len()
    }

    pub fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

#[async_trait::async_trait]
impl ChatModel for ScriptedModel {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse, LlmError> {
        self.requests.lock().unwrap().push(request);
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(LlmError::Decode("scripted model exhausted".into())))
    }
}

#[cfg(test)]
mod dsml_tests {
    use super::*;

    fn assistant(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: Some(text.to_owned()),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }
    }

    #[test]
    fn recovers_calls_written_as_dsml_text() {
        // As seen live on 2026-10-25 (full-width bars, spaced).
        let mut m = assistant(
            "<\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c} calls>\n<\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c} invoke name=\"drive\">\n<\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c} parameter name=\"action\" string=\"true\">search</\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c} parameter>\n<\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c} parameter name=\"page_size\" string=\"false\">5</\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c} parameter>\n</\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c} invoke>\n</\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c} calls>",
        );
        recover_text_tool_calls(&mut m);
        let calls = m.tool_calls.expect("calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "drive");
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(
            args,
            serde_json::json!({"action": "search", "page_size": 5})
        );
        assert!(m.content.is_none());
    }

    #[test]
    fn keeps_the_intro_and_handles_two_calls() {
        let mut m = assistant(
            "Controllo.\n<\u{ff5c}DSML\u{ff5c}function_calls><\u{ff5c}DSML\u{ff5c}invoke name=\"a\"></\u{ff5c}DSML\u{ff5c}invoke><\u{ff5c}DSML\u{ff5c}invoke name=\"b\"><\u{ff5c}DSML\u{ff5c}parameter name=\"x\" string=\"true\">1</\u{ff5c}DSML\u{ff5c}parameter></\u{ff5c}DSML\u{ff5c}invoke></\u{ff5c}DSML\u{ff5c}function_calls>",
        );
        recover_text_tool_calls(&mut m);
        let calls = m.tool_calls.expect("calls");
        assert_eq!(
            calls
                .iter()
                .map(|c| c.function.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(calls[1].function.arguments, r#"{"x":"1"}"#);
        assert_eq!(m.content.as_deref(), Some("Controllo."));
    }

    #[test]
    fn leaves_normal_text_and_real_calls_alone() {
        let mut m = assistant("Ho trovato la cartella Lucina.");
        recover_text_tool_calls(&mut m);
        assert!(m.tool_calls.is_none());
        assert_eq!(m.content.as_deref(), Some("Ho trovato la cartella Lucina."));
    }
    #[test]
    fn tool_markup_is_detected() {
        assert!(has_tool_markup("<\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c} calls>\n<\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c} invoke name=\"drive\">"));
        assert!(has_tool_markup(
            "<\u{ff5c}tool\u{2581}calls\u{2581}begin\u{ff5c}>"
        ));
        assert!(has_tool_markup(
            "ok <tool_call>{\"name\":\"drive\"}</tool_call>"
        ));
        assert!(has_tool_markup("<function_calls><invoke name=\"x\">"));
        assert!(!has_tool_markup("Ho trovato la cartella Lucina."));
        assert!(!has_tool_markup("I called a tool and it worked."));
    }
}
