//! The Lucina control plane as a Lucina agents provider.
//!
//! The daemon talks to the local `lucina-control` server over HTTP. A turn is a
//! committed command: `POST /v1/threads/{id}/turns` returns `running` before
//! the effect worker runs. `POST /v1/worker/drain` is that worker. Rewind
//! stays off, matching the server's Lucina-agents capabilities.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use lucina_agents::types::{Capabilities, PersistenceHandle, RuntimeInfo};
use lucina_agents::{PermissionResponse, StreamEvent};
use serde_json::{json, Value};

use crate::process::resolve_program;
use crate::provider::{EventSink, Provider, ProviderError, ProviderInfo, Session, SessionConfig};

pub const ID: &str = "control";
const DEFAULT_URL: &str = "http://127.0.0.1:32123";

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
            turn: Mutex::new(None),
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
            turn: Mutex::new(None),
        }))
    }
}

struct ControlSession {
    base_url: String,
    session_id: String,
    events: EventSink,
    turn: Mutex<Option<String>>,
}

impl ControlSession {
    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    }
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
        let http = Self::client();
        let created = http
            .post(format!(
                "{}/v1/threads/{}/turns",
                self.base_url, self.session_id
            ))
            .json(&json!({ "text": prompt }))
            .send()
            .await
            .map_err(|e| ProviderError::new(format!("the control plane is not reachable: {e}")))?;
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
        *self.turn.lock().unwrap_or_else(|p| p.into_inner()) = Some(run_id.clone());
        let _ = self.events.send(StreamEvent::TurnStarted {
            provider: ID.into(),
            turn_id: Some(run_id.clone()),
        });
        let drained = http
            .post(format!("{}/v1/worker/drain", self.base_url))
            .send()
            .await
            .map_err(|e| ProviderError::new(format!("the control plane drain: {e}")))?;
        if !drained.status().is_success() {
            let status = drained.status();
            let text = drained.text().await.unwrap_or_default();
            let _ = self.events.send(StreamEvent::TurnFailed {
                provider: ID.into(),
                turn_id: Some(run_id.clone()),
                error: format!("drain failed ({status}): {text}"),
                code: None,
                diagnostic: None,
            });
            return Ok(run_id);
        }
        let thread = http
            .get(format!("{}/v1/threads/{}", self.base_url, self.session_id))
            .send()
            .await
            .map_err(|e| ProviderError::new(format!("the control plane thread: {e}")))?
            .error_for_status()
            .map_err(|e| ProviderError::new(format!("the control plane thread: {e}")))?
            .json::<Value>()
            .await
            .map_err(|e| ProviderError::new(format!("the control plane thread: {e}")))?;
        let _ = self.events.send(event_for_run(&thread, &run_id));
        Ok(run_id)
    }

    async fn steer(&self, _prompt: &str, _expected_turn_id: &str) -> Result<bool, ProviderError> {
        // The control plane has no steer command in this slice.
        Ok(false)
    }

    async fn interrupt(&self) -> Result<(), ProviderError> {
        let run_id = self.turn.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let Some(run_id) = run_id else {
            return Ok(());
        };
        let _ = Self::client()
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

/// Map a `GET /v1/threads/{id}` body onto one stream event.
pub fn event_for_run(thread: &Value, run_id: &str) -> StreamEvent {
    let run = thread["runs"].as_array().and_then(|runs| {
        runs.iter()
            .find(|run| run["runId"].as_str() == Some(run_id))
    });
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
}
