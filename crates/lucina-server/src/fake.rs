//! A fake DeepSeek (OpenAI-compatible `/v1/chat/completions`) for parity
//! runs and tests (port plan §4 "Fake DeepSeek"): scripted completions,
//! every request recorded. Both runtimes can talk to it: point the Node
//! Lucina's and this server's `DEEPSEEK_BASE_URL` at `http://<bind>/v1`.
//!
//! Script (JSON):
//! ```json
//! {"rules": [
//!   {"kind": "intent", "contains": "tempo", "content": "{\"intent\":\"chat\",\"confidence\":0.9,\"reply_mode\":\"chat\"}"},
//!   {"kind": "agent", "contains": "tempo", "toolCalls": [{"name": "weather", "arguments": {"location": "Copenhagen"}}]},
//!   {"kind": "agent", "afterTool": true, "content": "Domani a Copenaghen 10 gradi e pioggia."}
//! ], "default": {"content": "{\"action\":\"reply\",\"text\":\"ok\"}"}}
//! ```
//! `kind`: `intent` (the tier-1 classifier), `plan` (the JSON planner),
//! `agent` (requests that carry tools), `reply` (everything else) or `any`.
//! `contains` is matched (case-insensitively) against the last user message;
//! `afterTool` matches only when the last message is a tool result. Rules are
//! tried in order; `once: true` rules are used at most once. `delayMs` holds the answer back (a slow
//! model). A request with `"stream": true` is answered as SSE `chat.completion.chunk` events, the
//! content cut into words (`chunkDelayMs` between them), so the streaming client can be tested.
//! A rule with `status` answers with that HTTP status and this `body` instead of a completion, so a
//! provider that refuses the call (402, 401/403, 429, 5xx) can be tested. A rule with `model` says that in the
//! answer's `model` field, which is the name a reply is labelled with; without it the field reads
//! `fake-deepseek`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub contains: Option<String>,
    #[serde(default)]
    pub after_tool: Option<bool>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<FakeCall>>,
    #[serde(default)]
    pub once: bool,
    /// Wait this long before answering.
    #[serde(default)]
    pub delay_ms: Option<u64>,
    /// A streamed answer waits this long between two chunks.
    #[serde(default)]
    pub chunk_delay_ms: Option<u64>,
    /// Answer with this HTTP status instead of a completion: a provider that refuses the call (402 out
    /// of credit, 401/403 sign-in, 429 limit, 5xx down). `body` is what it says with it.
    #[serde(default)]
    pub status: Option<u16>,
    /// The body of a refused request. Never shown to the owner by the chat turn (LA-C060).
    #[serde(default)]
    pub body: Option<String>,
    /// Say this in the answer's `model` field instead of `fake-deepseek`: what an endpoint reports about
    /// itself, which is what a reply is labelled with (`lucina-notebooks`, TC-C038 round 6).
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FakeCall {
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Script {
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub default: Option<Rule>,
}

#[derive(Default)]
pub struct FakeState {
    rules: Mutex<Vec<(Rule, bool)>>,
    default: Option<Rule>,
    pub requests: Mutex<Vec<Value>>,
    record: Option<PathBuf>,
}

/// Which prompt a request is (Lucina's prompt families).
pub fn kind_of(req: &Value) -> &'static str {
    if req["tools"].as_array().is_some_and(|t| !t.is_empty()) {
        return "agent";
    }
    let system = req["messages"]
        .as_array()
        .and_then(|m| m.iter().find(|x| x["role"] == "system"))
        .and_then(|m| m["content"].as_str())
        .unwrap_or("");
    if system.starts_with("You classify ") {
        "intent"
    } else if system.starts_with("You turn a draft reply by Lucina") {
        "rich"
    } else if system
        .contains("a concise helpful assistant connected to chat platforms through Hermes")
        && system.contains("Return only compact JSON with this schema:")
    {
        "plan"
    } else {
        "reply"
    }
}

fn last_user(req: &Value) -> String {
    req["messages"]
        .as_array()
        .and_then(|m| m.iter().rev().find(|x| x["role"] == "user"))
        .and_then(|m| m["content"].as_str())
        .map(|s| s.rsplit("Message:\n").next().unwrap_or(s).to_owned())
        .unwrap_or_default()
}

fn after_tool(req: &Value) -> bool {
    req["messages"]
        .as_array()
        .and_then(|m| m.last())
        .is_some_and(|m| m["role"] == "tool")
}

fn matches(rule: &Rule, req: &Value) -> bool {
    let kind = kind_of(req);
    rule.kind.as_deref().is_none_or(|k| k == "any" || k == kind)
        && rule
            .contains
            .as_deref()
            .is_none_or(|c| last_user(req).to_lowercase().contains(&c.to_lowercase()))
        && rule.after_tool.is_none_or(|a| a == after_tool(req))
}

fn completion(rule: Option<&Rule>, n: usize) -> Value {
    let content = rule.and_then(|r| r.content.clone());
    let calls: Option<Vec<Value>> = rule.and_then(|r| r.tool_calls.as_ref()).map(|calls| {
        calls
            .iter()
            .enumerate()
            .map(|(i, c)| json!({"id": format!("call_{n}_{i}"), "type": "function", "function": {"name": c.name, "arguments": c.arguments.to_string()}}))
            .collect()
    });
    let finish = if calls.is_some() {
        "tool_calls"
    } else {
        "stop"
    };
    let mut message = json!({"role": "assistant", "content": content.unwrap_or_else(|| if calls.is_some() { String::new() } else { "{\"action\":\"reply\",\"text\":\"ok\"}".into() })});
    if let Some(c) = calls {
        message["tool_calls"] = Value::Array(c);
        message["content"] = Value::Null;
    }
    let json = json!({
        "id": format!("fake-{n}"), "object": "chat.completion",
        "model": rule.and_then(|r| r.model.clone()).unwrap_or_else(|| "fake-deepseek".into()),
        "choices": [{"index": 0, "finish_reason": finish, "message": message}],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}
    });
    json
}

/// The completion as SSE chunks: the content word by word, the tool calls in one chunk, then the usage.
fn sse_chunks(completion: &Value) -> Vec<String> {
    let message = &completion["choices"][0]["message"];
    let finish = completion["choices"][0]["finish_reason"].clone();
    let chunk = |delta: Value, finish: Value| {
        let c = json!({"id": completion["id"], "object": "chat.completion.chunk", "model": completion["model"],
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
        format!("data: {c}\n\n")
    };
    let mut out = Vec::new();
    if let Some(text) = message["content"].as_str().filter(|t| !t.is_empty()) {
        for word in text.split_inclusive(' ') {
            out.push(chunk(json!({"content": word}), Value::Null));
        }
    }
    if let Some(calls) = message["tool_calls"].as_array() {
        let calls: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(i, c)| json!({"index": i, "id": c["id"], "type": "function", "function": c["function"]}))
            .collect();
        out.push(chunk(json!({"tool_calls": calls}), Value::Null));
    }
    out.push(chunk(json!({}), finish));
    out.push(format!(
        "data: {}\n\n",
        json!({"choices": [], "usage": completion["usage"]})
    ));
    out.push("data: [DONE]\n\n".into());
    out
}

async fn chat(State(st): State<Arc<FakeState>>, Json(req): Json<Value>) -> Response {
    let n = {
        let mut r = st.requests.lock().unwrap();
        r.push(req.clone());
        r.len()
    };
    if let Some(path) = &st.record {
        use std::io::Write;
        let line = json!({"kind": kind_of(&req), "lastUser": last_user(&req), "afterTool": after_tool(&req), "request": req});
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "{line}");
        }
    }
    let rule = {
        let mut rules = st.rules.lock().unwrap();
        let hit = rules
            .iter_mut()
            .find(|(r, used)| !(*used && r.once) && matches(r, &req));
        hit.map(|(r, used)| {
            *used = true;
            r.clone()
        })
    };
    let rule = rule.as_ref().or(st.default.as_ref());
    if let Some(ms) = rule.and_then(|r| r.delay_ms) {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
    if let Some(status) = rule.and_then(|r| r.status) {
        let code =
            axum::http::StatusCode::from_u16(status).unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
        let body = rule
            .and_then(|r| r.body.clone())
            .unwrap_or_else(|| format!("{{\"error\":{{\"message\":\"fake refusal {status}\"}}}}"));
        return (code, body).into_response();
    }
    let done = completion(rule, n);
    if req["stream"] != true {
        return Json(done).into_response();
    }
    let chunk_delay = rule.and_then(|r| r.chunk_delay_ms).unwrap_or(0);
    let chunks = sse_chunks(&done);
    let stream = futures_util::stream::unfold(chunks.into_iter(), move |mut it| async move {
        let next = it.next()?;
        if chunk_delay > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(chunk_delay)).await;
        }
        Some((Ok::<_, std::convert::Infallible>(next), it))
    });
    let mut resp = Response::new(Body::from_stream(stream));
    resp.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    resp
}

/// A running fake: its base URL (`.../v1`) and recorded requests.
pub struct Fake {
    pub base_url: String,
    pub state: Arc<FakeState>,
}

impl Fake {
    pub fn requests(&self) -> Vec<Value> {
        self.state.requests.lock().unwrap().clone()
    }
}

pub fn router(script: Script, record: Option<PathBuf>) -> (Router, Arc<FakeState>) {
    let state = Arc::new(FakeState {
        rules: Mutex::new(script.rules.into_iter().map(|r| (r, false)).collect()),
        default: script.default,
        requests: Mutex::new(Vec::new()),
        record,
    });
    (
        Router::new()
            .route("/v1/chat/completions", post(chat))
            .route("/chat/completions", post(chat))
            .with_state(state.clone()),
        state,
    )
}

/// Serve on `addr` (port 0 for an ephemeral port).
pub async fn spawn(
    addr: SocketAddr,
    script: Script,
    record: Option<PathBuf>,
) -> std::io::Result<Fake> {
    let (app, state) = router(script, record);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(Fake {
        base_url: format!("http://{local}/v1"),
        state,
    })
}

/// The agents daemon's way of writing a fake command-line tool, reached by path the way that crate's own
/// integration tests reach it (`crates/lucina-agentd/tests/devices.rs:40`), so there is one method in the
/// workspace and not a copy of it per crate. A `write` plus a `chmod` leaves the name existing before it is
/// runnable, and a spawn landing in that window is refused `ETXTBSY` — the failure `TC-C038-FIX3-BRIEF.md`
/// measured at one red run in eight on the host. Here the script is written by a child that is reaped first,
/// under a name nothing runs, and reaches its final path by rename.
#[allow(dead_code)]
#[path = "../../lucina-agentd/src/testutil.rs"]
mod agentd;

pub use agentd::write_exec;
