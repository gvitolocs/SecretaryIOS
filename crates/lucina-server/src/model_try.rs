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
/// key. DeepSeek is here only when the owner's provider setting names it, and that is the only thing that ever
/// puts a paid client in this process: naming the provider in a request body is not naming it in the setting,
/// so this route cannot add one (TC-C038, finding 1 and N1).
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
        // The local model, asked by name: it is not here, which is a state of this machine rather than a
        // bad request from the caller (TC-C038, finding 1).
        LlmError::NoLocalModel => 503,
        LlmError::Timeout => 504,
        _ => 502,
    };
    // Only the error's class reaches the caller (TC-C038, finding N10): a provider's body and a CLI's own
    // stderr ride inside `Status` and `Transport`, and this route answers a client directly. The class is
    // what a log line says too (`LlmError::code`).
    let code = e.code();
    ApiError::new(status, &code, format!("{code}: the provider did not answer"))
}

pub async fn handle(st: &crate::AppState, body: &Value) -> Result<Value, ApiError> {
    let provider = body["provider"].as_str().unwrap_or("mistral");
    let model = match provider {
        // A body word is not the owner's setting (TC-C038, finding N1): the paid client exists in this
        // process only for a config that names `LUCINA_MODEL_PROVIDER=deepseek` (`AppState::build`, and
        // nothing else builds one), so a try reaches it exactly then and this route never builds it.
        "deepseek" => st.named_models.deepseek.clone().ok_or_else(|| {
            ApiError::new(
                403,
                "not_enabled",
                "the paid provider is not what her turns run on (LUCINA_MODEL_PROVIDER)",
            )
        })?,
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

    /// TC-C038, finding N1: the owner naming a paid provider in his setting is the only thing that makes it
    /// reachable, and a body word is not that setting. The route holds no paid client to build one from.
    #[tokio::test]
    async fn deepseek_is_refused_until_the_provider_setting_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::Config::for_data_dir(dir.path());
        assert_eq!(cfg.model_provider, crate::ModelProvider::Qoder);
        let st = crate::AppState::build(cfg, None).unwrap();
        let e = handle(&st, &json!({"provider": "deepseek", "prompt": "hi"}))
            .await
            .unwrap_err();
        assert_eq!(e.status.as_u16(), 403, "{e:?}");
        assert!(
            e.message.contains("LUCINA_MODEL_PROVIDER"),
            "the refusal does not say what to set: {e:?}"
        );
    }

    /// TC-C038, finding N10: a failed try reports the error's class, never the provider's or the CLI's own
    /// words — those can name an account, a path or a token, and this route answers a client directly.
    #[tokio::test]
    async fn a_failed_try_reports_the_class_and_not_the_providers_words() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::Config::for_data_dir(dir.path());
        let bin = dir.path().join("qodercli");
        std::fs::write(
            &bin,
            "#!/bin/sh\ncat >/dev/null; echo 'token for giuseppe@owner.example is Zp9qL2vX8rT5wY1u, file /home/nez/.qoder/cli' >&2; exit 3\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        cfg.qoder.enabled = true;
        cfg.qoder.bin = bin;
        cfg.qoder.cwd = dir.path().to_path_buf();
        let st = crate::AppState::build(cfg, None).unwrap();
        let e = handle(&st, &json!({"provider": "qoder", "prompt": "hi"}))
            .await
            .unwrap_err();
        assert_eq!(e.code, "transport", "{e:?}");
        assert_eq!(e.status.as_u16(), 502, "{e:?}");
        for word in ["giuseppe", "Zp9qL2vX8rT5wY1u", ".qoder", "exit 3"] {
            assert!(
                !e.message.contains(word),
                "the CLI wrote {word:?} and the caller reads it: {e:?}"
            );
        }
    }
}
