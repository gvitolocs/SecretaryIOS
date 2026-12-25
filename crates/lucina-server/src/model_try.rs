//! `POST /api/secretary/models/try`: one model call through a named provider, on the same path as a turn
//! (the redacting wrapper, her keys, her tool specs), so a provider can be checked and benchmarked without
//! changing what she answers with. No turn runs: nothing reaches the timeline, Honcho or recent chat, and no
//! tool is executed. The `lucina-rs model-try` CLI calls it. Not forwarded by secretary-server.
//!
//! Body: `{provider?: "deepseek"|"mistral"|"raffy"|"qoder", model?, prompt? | messages?, system?, tools?: "registry" | [...],
//! toolChoice?, stream?, maxTokens?, temperature?, json?, thinking?}`.

use std::sync::Arc;
use std::time::Instant;

use lucina_llm::{ChatModel, ChatRequest, LlmError, Message, Tool};
use serde_json::{json, Value};

use crate::api::ApiError;

/// The longest answer one try may ask for.
const MAX_TOKENS: u32 = 4096;

/// The chat models a try can name, each behind the redactor. Mistral and raffy are here only when they have a
/// key. DeepSeek is here only when the provider setting names it: otherwise this route builds it when the owner
/// names it, which is the only thing that puts a paid client in this process (TC-C038, finding 1).
pub struct NamedModels {
    pub deepseek: Option<Arc<dyn ChatModel>>,
    pub mistral: Option<Arc<dyn ChatModel>>,
    /// The tailnet llama-server (`RAFFY_*`).
    pub raffy: Option<Arc<dyn ChatModel>>,
    /// Qoder CLI free-model backup (`LUCINA_QODER_*`); `None` when unavailable.
    pub qoder: Option<Arc<dyn ChatModel>>,
}

fn messages(body: &Value) -> Result<Vec<Message>, ApiError> {
    let mut out = Vec::new();
    if let Some(system) = body["system"].as_str() {
        out.push(Message::system(system));
    }
    if let Some(list) = body.get("messages").filter(|m| !m.is_null()) {
        let list: Vec<Message> = serde_json::from_value(list.clone())
            .map_err(|e| ApiError::bad_request(format!("messages: {e}")))?;
        out.extend(list);
    }
    if let Some(prompt) = body["prompt"].as_str() {
        out.push(Message::user(prompt));
    }
    if out.is_empty() {
        return Err(ApiError::bad_request("prompt or messages is required"));
    }
    Ok(out)
}

fn upstream_error(e: LlmError) -> ApiError {
    let status = match &e {
        LlmError::Status { status: 429, .. } => 429,
        LlmError::NoKey => 503,
        LlmError::NoModel => 503,
        LlmError::Timeout => 504,
        _ => 502,
    };
    ApiError::new(status, "model_error", e.to_string())
}

pub async fn handle(st: &crate::AppState, body: &Value) -> Result<Value, ApiError> {
    let provider = body["provider"].as_str().unwrap_or("mistral");
    let model = match provider {
        "deepseek" => match st.named_models.deepseek.clone() {
            Some(m) => m,
            // The owner named the paid provider to this route, which is the one thing that makes it exist:
            // it is built for this request rather than kept from the start (TC-C038, finding 1).
            None => Arc::new(crate::secrets::RedactingModel(Arc::new(
                lucina_llm::DeepSeek::new(st.cfg.deepseek.clone())
                    .map_err(|e| ApiError::new(500, "internal_error", e.to_string()))?,
            ))) as Arc<dyn ChatModel>,
        },
        "mistral" => st.named_models.mistral.clone().ok_or_else(|| {
            ApiError::new(
                503,
                "no_key",
                "Mistral has no key here (MISTRAL_API_KEY / MISTRAL_KEY_FILE)",
            )
        })?,
        "raffy" => st.named_models.raffy.clone().ok_or_else(|| {
            ApiError::new(
                503,
                "no_key",
                "the tailnet llama-server has no key (RAFFY_API_KEY / RAFFY_KEY_FILE)",
            )
        })?,
        "qoder" => st.named_models.qoder.clone().ok_or_else(|| {
            ApiError::new(
                503,
                "unavailable",
                "qodercli is not available (LUCINA_QODER_FALLBACK=off or binary missing)",
            )
        })?,
        other => return Err(ApiError::bad_request(format!("unknown provider {other}"))),
    };
    let tools: Vec<Tool> = match body.get("tools") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) if s == "registry" => st.registry.specs(),
        Some(list) => serde_json::from_value(list.clone())
            .map_err(|e| ApiError::bad_request(format!("tools: {e}")))?,
    };
    let request = ChatRequest {
        model: body["model"].as_str().map(str::to_owned),
        messages: messages(body)?,
        tool_choice: (!tools.is_empty())
            .then(|| body["toolChoice"].as_str().unwrap_or("auto").to_owned()),
        tools,
        temperature: body["temperature"].as_f64().map(|t| t as f32),
        max_tokens: Some(
            body["maxTokens"]
                .as_u64()
                .map_or(1024, |n| n.min(u64::from(MAX_TOKENS)) as u32),
        ),
        purpose: "model_try",
        json_object: body["json"].as_bool().unwrap_or(false),
        thinking: body["thinking"].as_bool(),
    };
    let started = Instant::now();
    let mut first_delta = None;
    let response = if body["stream"].as_bool().unwrap_or(false) {
        let mut on_delta = |_: &str| {
            first_delta.get_or_insert_with(|| started.elapsed().as_millis() as u64);
        };
        model.complete_streaming(request, &mut on_delta).await
    } else {
        model.complete(request).await
    }
    .map_err(upstream_error)?;
    Ok(json!({
        "provider": provider,
        "model": response.model,
        "reply": response.message.content,
        "toolCalls": response.message.tool_calls,
        "finishReason": response.finish_reason,
        "usage": response.usage,
        "elapsedMs": started.elapsed().as_millis() as u64,
        "firstDeltaMs": first_delta,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Returns a `Config` with a working fake `qodercli` in a temp dir.
    fn qoder_cfg(dir: &std::path::Path) -> crate::Config {
        let mut cfg = crate::Config::for_data_dir(dir);
        let bin = dir.join("qodercli");
        std::fs::write(
            &bin,
            "#!/bin/sh\ncat >/dev/null; echo '{\"result\":\"qoder reply\",\"is_error\":false,\"total_credits\":0}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        cfg.qoder.enabled = true;
        cfg.qoder.bin = bin;
        cfg.qoder.cwd = dir.to_path_buf();
        cfg
    }

    #[tokio::test]
    async fn qoder_provider_returns_503_when_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::Config::for_data_dir(dir.path());
        let st = crate::AppState::build(cfg, None).unwrap();
        let err = handle(&st, &json!({"provider": "qoder", "prompt": "hi"}))
            .await
            .unwrap_err();
        assert_eq!(err.status.as_u16(), 503);
    }

    #[tokio::test]
    async fn qoder_provider_returns_reply_when_available() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = qoder_cfg(dir.path());
        let st = crate::AppState::build(cfg, None).unwrap();
        let r = handle(&st, &json!({"provider": "qoder", "prompt": "hi"}))
            .await
            .unwrap();
        assert_eq!(r["provider"], "qoder");
        assert_eq!(r["reply"], "qoder reply");
    }
}
