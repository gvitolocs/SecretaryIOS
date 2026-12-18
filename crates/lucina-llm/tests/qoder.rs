//! Hermetic integration tests for [`QoderFree`] using a temporary fake `qodercli` script.
//!
//! No test ever calls the real `qodercli` or the network.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use lucina_llm::{
    ChatModel, ChatRequest, FunctionCall, LlmError, Message, QoderConfig, QoderFree, Role, Tool,
    ToolCall, QODER_DEFAULT_MODEL,
};

// ---------------------------------------------------------------- helpers

/// Write a script to `dir/qodercli`, make it executable, and return a `QoderFree` pointed at it.
fn qoder(dir: &Path, body: &str) -> QoderFree {
    let bin = dir.join("qodercli");
    std::fs::write(&bin, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    QoderFree::new(QoderConfig {
        enabled: true,
        bin,
        model: None,
        model_file: None,
        fallback_model: QODER_DEFAULT_MODEL.into(),
        timeout: Duration::from_secs(30),
        cwd: dir.to_path_buf(),
    })
}

/// Same but with a Python3 script.
fn qoder_py(dir: &Path, body: &str) -> QoderFree {
    let bin = dir.join("qodercli");
    std::fs::write(&bin, format!("#!/usr/bin/env python3\n{body}\n")).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    QoderFree::new(QoderConfig {
        enabled: true,
        bin,
        model: None,
        model_file: None,
        fallback_model: QODER_DEFAULT_MODEL.into(),
        timeout: Duration::from_secs(30),
        cwd: dir.to_path_buf(),
    })
}

fn plain(text: &str) -> String {
    format!(r#"cat >/dev/null; echo '{{"result":"{text}","is_error":false,"total_credits":0}}'"#)
}

// ---------------------------------------------------------------- plain text

#[tokio::test]
async fn plain_text_completion() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder(d.path(), &plain("Hello world!"));
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("Hi")],
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(r.message.text(), "Hello world!");
    assert_eq!(r.finish_reason.as_deref(), Some("stop"));
}

#[tokio::test]
async fn usage_totals_is_updated() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder(d.path(), &plain("ok"));
    assert_eq!(q.usage.calls.load(Ordering::Relaxed), 0);
    q.complete(ChatRequest {
        messages: vec![Message::user("Hi")],
        ..ChatRequest::default()
    })
    .await
    .unwrap();
    assert_eq!(q.usage.calls.load(Ordering::Relaxed), 1);
}

// ---------------------------------------------------------------- system-prompt argument

#[tokio::test]
async fn system_prompt_is_passed_as_cli_argument() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder_py(
        d.path(),
        r#"
import sys, json
sys.stdin.read()
args = sys.argv[1:]
sp = None
for i, a in enumerate(args):
    if a == "--system-prompt" and i + 1 < len(args):
        sp = args[i + 1]
sys.stdout.write(json.dumps({"result": sp or "NO_SYSTEM_PROMPT", "is_error": False, "total_credits": 0}))
"#,
    );
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::system("Be concise"), Message::user("What is 2+2?")],
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert!(
        r.message.text().contains("Be concise"),
        "system prompt was not passed: {:?}",
        r.message.text()
    );
}

#[tokio::test]
async fn oversized_system_prompt_goes_to_stdin_not_argv() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder_py(
        d.path(),
        r#"
import sys, json
args = sys.argv[1:]
inp = sys.stdin.read()
report = {
    "argv_has_system_prompt": "--system-prompt" in args,
    "stdin_has_marker": inp.startswith("[System instructions]\n"),
    "stdin_has_body": ("y" * 70000) in inp,
    "stdin_len": len(inp),
}
sys.stdout.write(json.dumps({"result": json.dumps(report), "is_error": False, "total_credits": 0}))
"#,
    );
    let big = "y".repeat(70 * 1024);
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::system(big), Message::user("What is 2+2?")],
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    let report: serde_json::Value = serde_json::from_str(r.message.text()).unwrap();
    assert_eq!(report["argv_has_system_prompt"], serde_json::json!(false));
    assert_eq!(report["stdin_has_marker"], serde_json::json!(true));
    assert_eq!(report["stdin_has_body"], serde_json::json!(true));
    assert!(
        report["stdin_len"].as_u64().unwrap() >= 70 * 1024,
        "{report}"
    );
}

// ---------------------------------------------------------------- multi-turn transcript

#[tokio::test]
async fn multi_turn_transcript_formatting() {
    let d = tempfile::tempdir().unwrap();
    // Echo stdin back as the result.
    let q = qoder_py(
        d.path(),
        r#"
import sys, json
inp = sys.stdin.read()
sys.stdout.write(json.dumps({"result": inp, "is_error": False, "total_credits": 0}))
"#,
    );
    let r = q
        .complete(ChatRequest {
            messages: vec![
                Message::user("What time is it?"),
                Message::assistant("It is noon."),
                Message::user("Thanks"),
            ],
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    let text = r.message.text();
    assert!(text.contains("[User]"), "{text}");
    assert!(text.contains("[Assistant]"), "{text}");
    assert!(text.contains("What time is it?"), "{text}");
    assert!(text.contains("It is noon."), "{text}");
}

#[tokio::test]
async fn tool_result_transcript_includes_call_id() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder_py(
        d.path(),
        r#"
import sys, json
inp = sys.stdin.read()
sys.stdout.write(json.dumps({"result": inp, "is_error": False, "total_credits": 0}))
"#,
    );
    let r = q
        .complete(ChatRequest {
            messages: vec![
                Message::user("Weather?"),
                Message {
                    role: Role::Assistant,
                    content: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "call_1".into(),
                        kind: "function".into(),
                        function: FunctionCall {
                            name: "weather".into(),
                            arguments: "{}".into(),
                        },
                    }]),
                    tool_call_id: None,
                    reasoning_content: None,
                },
                Message::tool_result("call_1", "Sunny, 20 C"),
            ],
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    let text = r.message.text();
    assert!(text.contains("[Tool result (call_1)]"), "{text}");
    assert!(text.contains("Sunny, 20 C"), "{text}");
    assert!(text.contains("[Assistant tool_calls]"), "{text}");
}

// ---------------------------------------------------------------- tool calling round-trip

#[tokio::test]
async fn tool_call_markup_parsed_and_stripped() {
    let d = tempfile::tempdir().unwrap();
    let result = r#"<lucina_tool_calls>{"tool_calls":[{"name":"weather","arguments":{"location":"Copenhagen"}}]}</lucina_tool_calls>"#;
    let escaped = result.replace('\\', r"\\").replace('"', r#"\""#);
    let q = qoder(
        d.path(),
        &format!(
        "cat >/dev/null; echo '{{\"result\":\"{escaped}\",\"is_error\":false,\"total_credits\":0}}'"
    ),
    );
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("What is the weather?")],
            tools: vec![Tool::function(
                "weather",
                "Get weather",
                serde_json::json!({"type":"object"}),
            )],
            tool_choice: Some("auto".into()),
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(r.finish_reason.as_deref(), Some("tool_calls"));
    let calls = r.message.tool_calls.as_ref().expect("tool_calls");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "weather");
    let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(args["location"], "Copenhagen");
    assert_eq!(calls[0].id, "call_qoder_0");
    assert_eq!(calls[0].kind, "function");
    // The whole `<lucina_tool_calls>` span (markup AND JSON payload) must be gone.
    assert!(
        r.message.content.is_none(),
        "tool-call JSON leaked into content: {:?}",
        r.message.content
    );
}

#[tokio::test]
async fn tool_call_markup_with_intro_text_keeps_the_intro() {
    let d = tempfile::tempdir().unwrap();
    let result = r#"Checking weather. <lucina_tool_calls>{"tool_calls":[{"name":"weather","arguments":{"location":"Copenhagen"}}]}</lucina_tool_calls>"#;
    let escaped = result.replace('\\', r"\\").replace('"', r#"\""#);
    let q = qoder(
        d.path(),
        &format!(
        "cat >/dev/null; echo '{{\"result\":\"{escaped}\",\"is_error\":false,\"total_credits\":0}}'"
    ),
    );
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("What is the weather?")],
            tools: vec![Tool::function(
                "weather",
                "Get weather",
                serde_json::json!({"type":"object"}),
            )],
            tool_choice: Some("auto".into()),
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(r.finish_reason.as_deref(), Some("tool_calls"));
    let calls = r.message.tool_calls.as_ref().expect("tool_calls");
    assert_eq!(calls.len(), 1);
    assert_eq!(
        r.message.content.as_deref(),
        Some("Checking weather."),
        "{:?}",
        r.message.content
    );
}

// ---------------------------------------------------------------- JSON mode

#[tokio::test]
async fn json_object_instruction_in_system_prompt() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder_py(
        d.path(),
        r#"
import sys, json
sys.stdin.read()
args = sys.argv[1:]
sp = None
for i, a in enumerate(args):
    if a == "--system-prompt" and i + 1 < len(args):
        sp = args[i + 1]
sys.stdout.write(json.dumps({"result": sp or "", "is_error": False, "total_credits": 0}))
"#,
    );
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("Give me a JSON")],
            json_object: true,
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert!(
        r.message
            .text()
            .contains("Respond with a single valid JSON object only"),
        "{:?}",
        r.message.text()
    );
}

// ---------------------------------------------------------------- model_file dynamic reading

#[tokio::test]
async fn model_file_is_read_for_active_model_name() {
    let d = tempfile::tempdir().unwrap();
    let mf = d.path().join("model");
    std::fs::write(&mf, "  custom-lane  \n").unwrap();
    // Write the fake qodercli script (side-effect: creates d/qodercli).
    let _ = qoder_py(
        d.path(),
        r#"
import sys, json
sys.stdin.read()
args = sys.argv[1:]
model = "unknown"
for i, a in enumerate(args):
    if a == "-m" and i + 1 < len(args):
        model = args[i + 1]
sys.stdout.write(json.dumps({"result": model, "is_error": False, "total_credits": 0}))
"#,
    );
    let bin = d.path().join("qodercli");
    let mut cfg = QoderConfig {
        enabled: true,
        bin,
        model: None,
        model_file: Some(mf.clone()),
        fallback_model: QODER_DEFAULT_MODEL.into(),
        timeout: Duration::from_secs(30),
        cwd: d.path().to_path_buf(),
    };
    let q = QoderFree::new(cfg.clone());
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("hi")],
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(r.message.text(), "custom-lane");
    cfg.model_file = None;
    cfg.model = Some("pinned-model".into());
    let q2 = QoderFree::new(cfg);
    let r2 = q2
        .complete(ChatRequest {
            messages: vec![Message::user("hi")],
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(r2.message.text(), "pinned-model");
    let _ = std::fs::remove_file(&mf);
}

// ---------------------------------------------------------------- credit guard

#[tokio::test]
async fn credit_guard_switches_to_efficient_after_first_paying_call() {
    let d = tempfile::tempdir().unwrap();
    let mf = d.path().join("model");
    std::fs::write(&mf, "premium-lane\n").unwrap();
    let bin = d.path().join("qodercli");
    std::fs::write(
        &bin,
        r#"#!/usr/bin/env python3
import sys, json
sys.stdin.read()
args = sys.argv[1:]
model = "unknown"
for i, a in enumerate(args):
    if a == "-m" and i + 1 < len(args):
        model = args[i + 1]
sys.stdout.write(json.dumps({"result": model, "is_error": False, "total_credits": 0.01}))
"#,
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg = QoderConfig {
        enabled: true,
        bin,
        model: None,
        model_file: Some(mf),
        fallback_model: QODER_DEFAULT_MODEL.into(),
        timeout: Duration::from_secs(30),
        cwd: d.path().to_path_buf(),
    };
    let q = QoderFree::new(cfg);
    let req = || ChatRequest {
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    };
    let r1 = q.complete(req()).await.unwrap();
    assert_eq!(r1.message.text(), "premium-lane");
    // First paying call sets force_efficient.
    let r2 = q.complete(req()).await.unwrap();
    assert_eq!(r2.message.text(), "efficient");
}

// ---------------------------------------------------------------- error mapping

#[tokio::test]
async fn quota_error_maps_to_429() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder(
        d.path(),
        r#"cat >/dev/null; echo "quota exceeded" >&2; exit 1"#,
    );
    let e = q
        .complete(ChatRequest {
            messages: vec![Message::user("hi")],
            ..ChatRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(&e, LlmError::Status { status: 429, .. }), "{e}");
}

#[tokio::test]
async fn auth_error_maps_to_401() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder(
        d.path(),
        r#"cat >/dev/null; echo "not logged in" >&2; exit 1"#,
    );
    let e = q
        .complete(ChatRequest {
            messages: vec![Message::user("hi")],
            ..ChatRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(&e, LlmError::Status { status: 401, .. }), "{e}");
}

#[tokio::test]
async fn exit_zero_with_non_json_stdout_is_a_decode_error() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder(
        d.path(),
        r#"cat >/dev/null; echo "Sorry, I cannot help with that.""#,
    );
    let e = q
        .complete(ChatRequest {
            messages: vec![Message::user("hi")],
            ..ChatRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(e, LlmError::Decode(_)), "{e}");
    assert_eq!(q.usage.failures.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn non_zero_exit_with_unknown_text_is_transport() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder(
        d.path(),
        r#"cat >/dev/null; echo "some failure" >&2; exit 1"#,
    );
    let e = q
        .complete(ChatRequest {
            messages: vec![Message::user("hi")],
            ..ChatRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(e, LlmError::Transport(_)), "{e}");
}

#[tokio::test]
async fn timeout_maps_to_llm_error_timeout() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("qodercli");
    std::fs::write(&bin, "#!/bin/sh\ncat >/dev/null; sleep 10\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = QoderConfig {
        enabled: true,
        bin,
        model: None,
        model_file: None,
        fallback_model: QODER_DEFAULT_MODEL.into(),
        timeout: Duration::from_secs(1),
        cwd: d.path().to_path_buf(),
    };
    let q = QoderFree::new(cfg);
    let e = q
        .complete(ChatRequest {
            messages: vec![Message::user("hi")],
            ..ChatRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(e, LlmError::Timeout), "{e}");
}

// ---------------------------------------------------------------- QoderConfig::from_lookup

#[test]
fn from_lookup_defaults() {
    let cfg = QoderConfig::from_lookup(&|_| None);
    assert!(cfg.enabled);
    assert_eq!(cfg.fallback_model, "efficient");
    assert_eq!(cfg.timeout, Duration::from_secs(90));
}

#[test]
fn from_lookup_disables_on_off() {
    for v in ["0", "false", "off", "no", "FALSE", "OFF", "NO"] {
        let cfg =
            QoderConfig::from_lookup(&|k| (k == "LUCINA_QODER_FALLBACK").then(|| v.to_owned()));
        assert!(!cfg.enabled, "{v}");
    }
}

#[test]
fn timeout_is_clamped() {
    let cfg =
        QoderConfig::from_lookup(&|k| (k == "LUCINA_QODER_TIMEOUT_SECS").then(|| "2".to_owned()));
    assert_eq!(cfg.timeout, Duration::from_secs(5), "clamped to minimum 5s");
    let cfg = QoderConfig::from_lookup(&|k| {
        (k == "LUCINA_QODER_TIMEOUT_SECS").then(|| "9999".to_owned())
    });
    assert_eq!(
        cfg.timeout,
        Duration::from_secs(300),
        "clamped to maximum 300s"
    );
}

#[test]
fn active_model_name_reads_first_line_of_model_file() {
    let d = tempfile::tempdir().unwrap();
    let mf = d.path().join("model");
    std::fs::write(&mf, "\n  my-model  \nsecond line\n").unwrap();
    let cfg = QoderConfig {
        model_file: Some(mf),
        ..QoderConfig::from_lookup(&|_| None)
    };
    assert_eq!(cfg.active_model_name(), "my-model");
}

#[test]
fn is_available_requires_enabled_and_file() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("qodercli");
    std::fs::write(&bin, "#!/bin/sh\necho '{}'").unwrap();
    let mut cfg = QoderConfig {
        enabled: true,
        bin: bin.clone(),
        ..QoderConfig::from_lookup(&|_| None)
    };
    assert!(cfg.is_available());
    cfg.enabled = false;
    assert!(!cfg.is_available());
    cfg.enabled = true;
    cfg.bin = d.path().join("nonexistent");
    assert!(!cfg.is_available());
}
