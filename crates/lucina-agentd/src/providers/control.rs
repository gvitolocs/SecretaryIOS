//! The Lucina control plane as a Lucina agents provider.
//!
//! The daemon talks to the local `lucina-control` server over HTTP. A turn is a
//! committed command: `POST /v1/threads/{id}/turns` returns `running` before
//! the effect worker runs. `POST /v1/worker/drain` is that worker. Rewind
//! stays off, matching the server's Lucina-agents capabilities.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use lucina_agents::types::{Capabilities, PersistenceHandle, RuntimeInfo};
use lucina_agents::{PermissionResponse, StreamEvent, TimelineItem};
use serde_json::{json, Value};
use tokio::task::JoinHandle;

use crate::process::resolve_program;
use crate::provider::{EventSink, Provider, ProviderError, ProviderInfo, Session, SessionConfig};

pub const ID: &str = "control";
const DEFAULT_URL: &str = "http://127.0.0.1:32123";
/// `POST /v1/worker/drain` blocks for the whole model call.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(300);
/// Every other endpoint answers at once.
const QUICK_TIMEOUT: Duration = Duration::from_secs(15);
/// A drain can land while an interrupt is still being written to the run.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const POLL_CAP: Duration = Duration::from_secs(300);
/// Cancelling answers at once; it must not wait on the drain it interrupts.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

pub struct ControlProvider {
    pub base_url: String,
}

impl ControlProvider {
    /// Present only when the owner pointed at a server, or the `lucina-control` binary is installed.
    pub fn discover() -> Option<Self> {
        if let Ok(url) = std::env::var("LUCINA_CONTROL_URL") {
            let url = url.trim().trim_end_matches('/').to_string();
            if !url.is_empty() {
                return Some(Self { base_url: url });
            }
        }
        resolve_program("lucina-control").map(|_| Self {
            base_url: DEFAULT_URL.into(),
        })
    }

    fn capabilities() -> Capabilities {
        Capabilities {
            supports_streaming: true,
            supports_session_persistence: true,
            supports_session_listing: Some(false),
            supports_dynamic_modes: false,
            supports_mcp_servers: false,
            supports_reasoning_stream: false,
            supports_tool_invocations: false,
            supports_rewind_conversation: false,
            supports_rewind_files: false,
            supports_rewind_both: false,
            extra: Default::default(),
        }
    }
}

#[async_trait]
impl Provider for ControlProvider {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: ID.into(),
            label: "Lucina control plane".into(),
            default_mode_id: None,
            modes: Vec::new(),
            models: Vec::new(),
            capabilities: Self::capabilities(),
            echoes_user_message: false,
        }
    }

    async fn create_session(
        &self,
        _config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        let session_id = uuid::Uuid::new_v4().to_string();
        let _ = events.send(StreamEvent::ThreadStarted {
            session_id: session_id.clone(),
            provider: ID.into(),
        });
        Ok(Arc::new(ControlSession {
            base_url: self.base_url.clone(),
            session_id,
            events,
            running: Mutex::new(None),
        }))
    }

    async fn resume_session(
        &self,
        handle: &PersistenceHandle,
        _config: SessionConfig,
        events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        let _ = events.send(StreamEvent::ThreadStarted {
            session_id: handle.session_id.clone(),
            provider: ID.into(),
        });
        Ok(Arc::new(ControlSession {
            base_url: self.base_url.clone(),
            session_id: handle.session_id.clone(),
            events,
            running: Mutex::new(None),
        }))
    }
}

struct ControlSession {
    base_url: String,
    session_id: String,
    events: EventSink,
    running: Mutex<Option<Running>>,
}

/// The turn in flight: the task that drains it, and the slot its one terminal
/// event is claimed from.
struct Running {
    run_id: String,
    task: JoinHandle<()>,
    terminal: Arc<AtomicBool>,
}

fn http(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[async_trait]
impl Session for ControlSession {
    fn session_id(&self) -> String {
        self.session_id.clone()
    }

    async fn start_turn(
        &self,
        prompt: &str,
        _client_message_id: Option<String>,
    ) -> Result<String, ProviderError> {
        if prompt.trim().is_empty() {
            return Err(ProviderError::new(
                "the control plane refused an empty turn",
            ));
        }
        let quick = http(QUICK_TIMEOUT);
        let created = quick
            .post(format!(
                "{}/v1/threads/{}/turns",
                self.base_url, self.session_id
            ))
            .json(&json!({ "text": prompt }))
            .send()
            .await
            .map_err(|e| ProviderError::new(format!("the control plane is not reachable: {e}")))?;
        if created.status() == reqwest::StatusCode::CONFLICT {
            let busy = created.text().await.unwrap_or_default();
            return Err(ProviderError::new(format!(
                "the control plane is busy with another turn: {busy}"
            )));
        }
        if !created.status().is_success() {
            let status = created.status();
            let body = created.text().await.unwrap_or_default();
            return Err(ProviderError::new(format!(
                "the control plane turn failed ({status}): {body}"
            )));
        }
        let body: Value = created
            .json()
            .await
            .map_err(|e| ProviderError::new(format!("the control plane turn response: {e}")))?;
        let run_id = body["runId"].as_str().unwrap_or("").to_string();
        if run_id.is_empty() {
            return Err(ProviderError::new("the control plane returned no runId"));
        }
        let previous = self
            .running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(previous) = previous {
            previous.task.abort();
            emit_terminal(
                &previous.terminal,
                &self.events,
                StreamEvent::TurnCanceled {
                    provider: ID.into(),
                    turn_id: Some(previous.run_id),
                    reason: "Superseded by a new turn".into(),
                },
            );
        }
        let _ = self.events.send(StreamEvent::TurnStarted {
            provider: ID.into(),
            turn_id: Some(run_id.clone()),
        });
        let terminal = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(drive_turn(
            self.base_url.clone(),
            self.session_id.clone(),
            run_id.clone(),
            self.events.clone(),
            terminal.clone(),
        ));
        *self.running.lock().unwrap_or_else(|p| p.into_inner()) = Some(Running {
            run_id: run_id.clone(),
            task,
            terminal,
        });
        Ok(run_id)
    }

    async fn steer(&self, _prompt: &str, _expected_turn_id: &str) -> Result<bool, ProviderError> {
        // The control plane has no steer command in this slice.
        Ok(false)
    }

    /// Ask the control plane to interrupt the run; the drain task reports the
    /// cancellation as this turn's one terminal event.
    async fn interrupt(&self) -> Result<(), ProviderError> {
        let run_id = self
            .running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|turn| turn.run_id.clone());
        let Some(run_id) = run_id else {
            return Ok(());
        };
        let _ = http(CANCEL_TIMEOUT)
            .post(format!(
                "{}/v1/threads/{}/turns/{run_id}/terminal",
                self.base_url, self.session_id
            ))
            .json(&json!({ "status": "interrupted" }))
            .send()
            .await;
        Ok(())
    }

    async fn respond_permission(
        &self,
        _request_id: &str,
        _response: PermissionResponse,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::new(
            "the control plane does not take permission replies in this slice",
        ))
    }

    async fn close(&self) {
        let _ = self.interrupt().await;
        let turn = self
            .running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(turn) = turn {
            turn.task.abort();
            // The task is gone, so its terminal event would never arrive on its own.
            emit_terminal(
                &turn.terminal,
                &self.events,
                StreamEvent::TurnCanceled {
                    provider: ID.into(),
                    turn_id: Some(turn.run_id),
                    reason: "Interrupted".into(),
                },
            );
        }
    }

    fn runtime_info(&self) -> RuntimeInfo {
        RuntimeInfo {
            provider: ID.into(),
            session_id: Some(self.session_id.clone()),
            model: None,
            thinking_option_id: None,
            mode_id: None,
            extra: None,
        }
    }

    fn persistence(&self) -> PersistenceHandle {
        PersistenceHandle {
            provider: ID.into(),
            session_id: self.session_id.clone(),
            native_handle: Some(self.base_url.clone()),
            metadata: None,
        }
    }

    fn current_mode(&self) -> Option<String> {
        None
    }
}

/// Run the worker for one committed turn and report how the control plane ended it.
///
/// The drain call blocks for the whole model call, so this runs as a task and the
/// turn's id is already back with the caller. `terminal` is claimed once, so an
/// interrupt that races the drain still leaves exactly one terminal event.
async fn drive_turn(
    base_url: String,
    session_id: String,
    run_id: String,
    events: EventSink,
    terminal: Arc<AtomicBool>,
) {
    let failed = |error: String| StreamEvent::TurnFailed {
        provider: ID.into(),
        turn_id: Some(run_id.clone()),
        error,
        code: None,
        diagnostic: None,
    };
    let drained = http(DRAIN_TIMEOUT)
        .post(format!("{base_url}/v1/worker/drain"))
        .send()
        .await;
    match drained {
        Err(e) => {
            emit_terminal(
                &terminal,
                &events,
                failed(format!("the control plane drain: {e}")),
            );
            return;
        }
        Ok(reply) if !reply.status().is_success() => {
            let status = reply.status();
            let body = reply.text().await.unwrap_or_default();
            emit_terminal(
                &terminal,
                &events,
                failed(format!("the control plane drain failed ({status}): {body}")),
            );
            return;
        }
        Ok(_) => {}
    }
    let poll = http(QUICK_TIMEOUT);
    let mut waited = Duration::ZERO;
    let thread = loop {
        let body = match fetch_thread(&poll, &base_url, &session_id).await {
            Ok(body) => body,
            Err(e) => {
                emit_terminal(
                    &terminal,
                    &events,
                    failed(format!("the control plane thread: {e}")),
                );
                return;
            }
        };
        if run_phase(&body, &run_id) != "running" || waited >= POLL_CAP {
            break body;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
        waited += POLL_INTERVAL;
    };
    if let Some(text) = assistant_text(&thread, &run_id) {
        let _ = events.send(StreamEvent::Timeline {
            provider: ID.into(),
            item: TimelineItem::AssistantMessage {
                text,
                message_id: None,
            },
            turn_id: Some(run_id.clone()),
        });
    }
    emit_terminal(&terminal, &events, event_for_run(&thread, &run_id));
}

/// Send this turn's terminal event, once: whoever claims the slot first reports it.
fn emit_terminal(terminal: &AtomicBool, events: &EventSink, event: StreamEvent) {
    if !terminal.swap(true, Ordering::SeqCst) {
        let _ = events.send(event);
    }
}

async fn fetch_thread(
    http: &reqwest::Client,
    base_url: &str,
    session_id: &str,
) -> Result<Value, reqwest::Error> {
    http.get(format!("{base_url}/v1/threads/{session_id}"))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await
}

fn run_of<'a>(thread: &'a Value, run_id: &str) -> Option<&'a Value> {
    thread["runs"].as_array().and_then(|runs| {
        runs.iter()
            .find(|run| run["runId"].as_str() == Some(run_id))
    })
}

fn run_phase<'a>(thread: &'a Value, run_id: &str) -> &'a str {
    run_of(thread, run_id)
        .and_then(|run| run["phase"].as_str())
        .unwrap_or("running")
}

/// What the model answered, when the run carries it.
fn assistant_text(thread: &Value, run_id: &str) -> Option<String> {
    run_of(thread, run_id)
        .and_then(|run| run["assistant"].as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Map a `GET /v1/threads/{id}` body onto one stream event.
pub fn event_for_run(thread: &Value, run_id: &str) -> StreamEvent {
    let run = run_of(thread, run_id);
    let phase = run
        .and_then(|run| run["phase"].as_str())
        .unwrap_or("failed");
    let failure = run.and_then(|run| run["failure"].as_str());
    match phase {
        "completed" | "waiting" => StreamEvent::TurnCompleted {
            provider: ID.into(),
            turn_id: Some(run_id.to_owned()),
            usage: None,
        },
        "interrupted" => StreamEvent::TurnCanceled {
            provider: ID.into(),
            turn_id: Some(run_id.to_owned()),
            reason: "Interrupted".into(),
        },
        _ => StreamEvent::TurnFailed {
            provider: ID.into(),
            turn_id: Some(run_id.to_owned()),
            error: run
                .and_then(|run| run["failureMessage"].as_str())
                .map(str::trim)
                .filter(|msg| !msg.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| match failure {
                    Some("usage_limit") => "usage limit".into(),
                    Some(other) => other.into(),
                    None => format!("the control plane run {run_id} is {phase}"),
                }),
            code: failure.map(str::to_owned),
            diagnostic: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc::UnboundedReceiver;

    #[test]
    fn provider_claims_no_rewind() {
        let info = ControlProvider {
            base_url: DEFAULT_URL.into(),
        }
        .info();
        let c = &info.capabilities;
        assert_eq!(info.id, "control");
        assert!(
            !(c.supports_rewind_conversation || c.supports_rewind_files || c.supports_rewind_both)
        );
    }

    #[test]
    fn phases_map_onto_stream_events() {
        let thread = json!({
            "threadId": "s",
            "runs": [
                { "runId": "ok", "phase": "completed", "checkpointId": "ckpt-ok" },
                { "runId": "wait", "phase": "waiting" },
                { "runId": "stop", "phase": "interrupted" },
                { "runId": "quota", "phase": "failed", "failure": "usage_limit" }
            ]
        });
        assert!(matches!(
            event_for_run(&thread, "ok"),
            StreamEvent::TurnCompleted { .. }
        ));
        assert!(matches!(
            event_for_run(&thread, "wait"),
            StreamEvent::TurnCompleted { .. }
        ));
        assert!(matches!(
            event_for_run(&thread, "stop"),
            StreamEvent::TurnCanceled { .. }
        ));
        match event_for_run(&thread, "quota") {
            StreamEvent::TurnFailed { code, .. } => {
                assert_eq!(code.as_deref(), Some("usage_limit"))
            }
            other => panic!("expected failure, got {other:?}"),
        }
    }

    #[test]
    fn failure_message_wins_over_the_failure_kind() {
        let thread = json!({
            "runs": [{ "runId": "r", "phase": "failed", "failure": "error",
                       "failureMessage": "the model refused the request" }]
        });
        match event_for_run(&thread, "r") {
            StreamEvent::TurnFailed { error, code, .. } => {
                assert_eq!(error, "the model refused the request");
                assert_eq!(code.as_deref(), Some("error"));
            }
            other => panic!("expected failure, got {other:?}"),
        }
    }

    // --- a stub control plane, so the provider is tested on the real wire -------

    /// What the stub answers with. `turn_status` 409 stands for a busy thread, and
    /// `drain_blocks` holds the drain open until the interrupt request lands.
    struct Script {
        turn_status: u16,
        turn_body: String,
        drain_blocks: bool,
        thread_body: String,
    }

    impl Script {
        /// A thread whose one run answers `run_id` and settles as `run`.
        fn settling(run_id: &str, run: Value) -> Self {
            let mut run = run;
            run["runId"] = json!(run_id);
            Self {
                turn_status: 200,
                turn_body: json!({ "runId": run_id, "phase": "running" }).to_string(),
                drain_blocks: false,
                thread_body: json!({ "threadId": "t", "runs": [run] }).to_string(),
            }
        }
    }

    struct State {
        seen: Mutex<Vec<String>>,
        drain_in_flight: AtomicBool,
        released: AtomicBool,
    }

    impl State {
        fn saw(&self, needle: &str) -> bool {
            self.seen
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .any(|request| request.contains(needle))
        }
    }

    async fn stub(script: Script) -> (String, Arc<State>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("stub binds");
        let addr = listener.local_addr().expect("stub address");
        let script = Arc::new(script);
        let state = Arc::new(State {
            seen: Mutex::new(Vec::new()),
            drain_in_flight: AtomicBool::new(false),
            released: AtomicBool::new(false),
        });
        let accepted = state.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let script = script.clone();
                let state = accepted.clone();
                tokio::spawn(async move {
                    serve(stream, script, state).await;
                });
            }
        });
        (format!("http://{addr}"), state)
    }

    async fn serve(stream: tokio::net::TcpStream, script: Arc<Script>, state: Arc<State>) {
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        loop {
            let mut line = String::new();
            if !read_into(&mut reader, &mut line).await {
                return;
            }
            let mut parts = line.split_whitespace();
            let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
                return;
            };
            let mut length = 0usize;
            loop {
                let mut header = String::new();
                if !read_into(&mut reader, &mut header).await {
                    return;
                }
                if header == "\r\n" || header == "\n" {
                    break;
                }
                let lower = header.to_ascii_lowercase();
                if let Some(rest) = lower.strip_prefix("content-length:") {
                    length = rest.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; length];
            if length > 0 && reader.read_exact(&mut body).await.is_err() {
                return;
            }
            let request = format!("{method} {path} {}", String::from_utf8_lossy(&body));
            state
                .seen
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(request);
            let reply = route(method, path, &script, &state).await;
            if writer.write_all(reply.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    /// One CRLF-terminated line; false when the peer hung up.
    async fn read_into<R: AsyncRead + Unpin>(reader: &mut BufReader<R>, into: &mut String) -> bool {
        into.clear();
        match reader.read_line(into).await {
            Ok(0) | Err(_) => false,
            Ok(_) => true,
        }
    }

    async fn route(method: &str, path: &str, script: &Script, state: &State) -> String {
        if method == "POST" && path.ends_with("/turns") {
            return reply(script.turn_status, &script.turn_body);
        }
        if method == "POST" && path.ends_with("/terminal") {
            state.released.store(true, Ordering::SeqCst);
            return reply(200, r#"{"ok":true}"#);
        }
        if method == "POST" && path.ends_with("/v1/worker/drain") {
            state.drain_in_flight.store(true, Ordering::SeqCst);
            if script.drain_blocks {
                wait_for(&state.released, Duration::from_secs(10)).await;
            }
            return reply(204, "");
        }
        if method == "GET" && path.starts_with("/v1/threads/") {
            return reply(200, &script.thread_body);
        }
        reply(404, r#"{"error":"not_found"}"#)
    }

    fn reply(status: u16, body: &str) -> String {
        let reason = match status {
            200 => "OK",
            204 => "No Content",
            404 => "Not Found",
            409 => "Conflict",
            _ => "Internal Server Error",
        };
        if status == 204 || body.is_empty() {
            return format!("HTTP/1.1 {status} {reason}\r\nconnection: keep-alive\r\n\r\n");
        }
        format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: \
             {}\r\nconnection: keep-alive\r\n\r\n{body}",
            body.len()
        )
    }

    async fn wait_for(flag: &AtomicBool, cap: Duration) {
        let until = tokio::time::Instant::now() + cap;
        while !flag.load(Ordering::SeqCst) && tokio::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn open(base_url: &str) -> (Arc<dyn Session>, UnboundedReceiver<StreamEvent>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let session = ControlProvider {
            base_url: base_url.to_string(),
        }
        .create_session(SessionConfig::default(), tx)
        .await
        .expect("session");
        (session, rx)
    }

    fn settled(event: &StreamEvent) -> bool {
        matches!(
            event,
            StreamEvent::TurnCompleted { .. }
                | StreamEvent::TurnCanceled { .. }
                | StreamEvent::TurnFailed { .. }
        )
    }

    /// Every event up to and including the terminal one.
    async fn turn_events(rx: &mut UnboundedReceiver<StreamEvent>) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        loop {
            let event = match tokio::time::timeout(Duration::from_secs(20), rx.recv()).await {
                Ok(Some(event)) => event,
                other => panic!("no terminal event after {out:?}: {other:?}"),
            };
            let done = settled(&event);
            out.push(event);
            if done {
                return out;
            }
        }
    }

    fn names(events: &[StreamEvent]) -> Vec<&'static str> {
        events
            .iter()
            .map(|event| match event {
                StreamEvent::ThreadStarted { .. } => "thread",
                StreamEvent::TurnStarted { .. } => "turn_started",
                StreamEvent::TurnCompleted { .. } => "turn_completed",
                StreamEvent::TurnCanceled { .. } => "turn_canceled",
                StreamEvent::TurnFailed { .. } => "turn_failed",
                StreamEvent::Timeline {
                    item: TimelineItem::AssistantMessage { .. },
                    ..
                } => "assistant",
                _ => "other",
            })
            .collect()
    }

    /// Events that still arrive after the turn settled: a second terminal would.
    async fn late(rx: &mut UnboundedReceiver<StreamEvent>) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
        {
            out.push(event);
        }
        out
    }

    #[tokio::test]
    async fn a_turn_reports_the_answer_and_then_completes() {
        let (base_url, state) = stub(Script::settling(
            "run-1",
            json!({
                "phase": "completed",
                "checkpointId": "ckpt-1",
                "assistant": " Here is the answer. "
            }),
        ))
        .await;
        let (session, mut rx) = open(&base_url).await;
        // start_turn answers with the id while the worker is still running.
        assert_eq!(session.start_turn("hi", None).await.expect("turn"), "run-1");
        let events = turn_events(&mut rx).await;
        assert_eq!(
            names(&events),
            ["thread", "turn_started", "assistant", "turn_completed"]
        );
        match &events[2] {
            StreamEvent::Timeline {
                item: TimelineItem::AssistantMessage { text, message_id },
                turn_id,
                ..
            } => {
                assert_eq!(text, "Here is the answer.");
                assert_eq!(message_id, &None);
                assert_eq!(turn_id.as_deref(), Some("run-1"));
            }
            other => panic!("expected the assistant text, got {other:?}"),
        }
        assert!(state.saw("POST /v1/worker/drain"));
        assert!(late(&mut rx).await.is_empty());
    }

    #[tokio::test]
    async fn a_model_failure_carries_the_servers_message() {
        let (base_url, _state) = stub(Script::settling(
            "run-2",
            json!({
                "phase": "failed",
                "failure": "error",
                "failureMessage": "the model call was refused"
            }),
        ))
        .await;
        let (session, mut rx) = open(&base_url).await;
        session.start_turn("hi", None).await.expect("turn");
        let events = turn_events(&mut rx).await;
        assert_eq!(names(&events), ["thread", "turn_started", "turn_failed"]);
        match events.last().expect("terminal") {
            StreamEvent::TurnFailed { error, code, .. } => {
                assert_eq!(error, "the model call was refused");
                assert_eq!(code.as_deref(), Some("error"));
            }
            other => panic!("expected a failure, got {other:?}"),
        }
        assert!(late(&mut rx).await.is_empty());
    }

    #[tokio::test]
    async fn interrupting_a_blocked_drain_cancels_once() {
        let mut script = Script::settling("run-3", json!({ "phase": "interrupted" }));
        script.drain_blocks = true;
        let (base_url, state) = stub(script).await;
        let (session, mut rx) = open(&base_url).await;
        // The id comes back although the drain is still open: start_turn does not
        // wait for the model call.
        session.start_turn("hi", None).await.expect("turn");
        wait_for(&state.drain_in_flight, Duration::from_secs(10)).await;
        assert!(state.drain_in_flight.load(Ordering::SeqCst));
        assert!(!state.saw("/terminal"));
        session.interrupt().await.expect("interrupt");
        let events = turn_events(&mut rx).await;
        assert_eq!(names(&events), ["thread", "turn_started", "turn_canceled"]);
        assert!(
            state.saw(r#""status":"interrupted""#),
            "the interrupt never reached the control plane: {:?}",
            state.seen.lock().unwrap_or_else(|p| p.into_inner())
        );
        assert!(late(&mut rx).await.is_empty(), "a second terminal event");
    }

    #[tokio::test]
    async fn close_interrupts_and_stops_the_drain_task() {
        let mut script = Script::settling("run-5", json!({ "phase": "interrupted" }));
        script.drain_blocks = true;
        let (base_url, state) = stub(script).await;
        let (session, mut rx) = open(&base_url).await;
        session.start_turn("hi", None).await.expect("turn");
        wait_for(&state.drain_in_flight, Duration::from_secs(10)).await;
        session.close().await;
        let events = turn_events(&mut rx).await;
        assert_eq!(names(&events), ["thread", "turn_started", "turn_canceled"]);
        assert!(state.saw("/terminal"), "close never interrupted the run");
        assert!(late(&mut rx).await.is_empty(), "a second terminal event");
    }

    #[tokio::test]
    async fn a_busy_thread_is_an_error_at_once() {
        let mut script = Script::settling("run-4", json!({ "phase": "completed" }));
        script.turn_status = 409;
        script.turn_body = json!({ "error": "turn_in_progress", "runId": "run-old" }).to_string();
        let (base_url, state) = stub(script).await;
        let (session, mut rx) = open(&base_url).await;
        let err = session
            .start_turn("hi", None)
            .await
            .expect_err("a busy thread refuses");
        assert!(err.0.contains("busy"), "{err}");
        assert!(!state.saw("/v1/worker/drain"));
        assert_eq!(names(&late(&mut rx).await), ["thread"]);
    }

    #[tokio::test]
    async fn an_unreachable_server_is_readable() {
        // Not a freed ephemeral port: `bind(0)` can hand that number straight back to the next
        // binder, so another test could be listening there while this one probes it and the
        // connect would succeed (the same race as `hosts::tests::the_probe_is_a_tcp_connect`).
        // Port 1 cannot be bound by an unprivileged process, so it is refused every time.
        let (session, _rx) = open("http://127.0.0.1:1").await;
        let err = session
            .start_turn("hi", None)
            .await
            .expect_err("nothing is listening");
        assert!(err.0.contains("not reachable"), "{err}");
    }

    #[test]
    fn discovery_follows_the_control_plane_url() {
        // The environment is process-wide: this test owns it alone, and gives it back
        // even when it panics.
        let _serial = ENV.lock().unwrap_or_else(|p| p.into_inner());
        let _guard = EnvGuard(
            "LUCINA_CONTROL_URL",
            std::env::var("LUCINA_CONTROL_URL").ok(),
        );
        std::env::set_var("LUCINA_CONTROL_URL", "http://127.0.0.1:34567/");
        let found = ControlProvider::discover().expect("the env url is a provider");
        assert_eq!(found.base_url, "http://127.0.0.1:34567");
        std::env::set_var("LUCINA_CONTROL_URL", "   ");
        assert_eq!(
            ControlProvider::discover().is_some(),
            resolve_program("lucina-control").is_some(),
            "a blank url falls back to the installed binary"
        );
    }
    /// Only one test at a time may touch the environment.
    static ENV: Mutex<()> = Mutex::new(());

    /// Puts a variable back the way it was, panic included.
    struct EnvGuard(&'static str, Option<String>);

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.1 {
                Some(value) => std::env::set_var(self.0, value),
                None => std::env::remove_var(self.0),
            }
        }
    }
}
