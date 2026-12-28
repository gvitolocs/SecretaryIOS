//! Hermetic integration tests for [`QoderFree`] using a temporary fake `qodercli` script.
//!
//! No test ever calls the real `qodercli` or the network.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use lucina_llm::{
    free_qoder_model, paid_qoder_model, turn_tier, with_turn_tier, ChatModel, ChatRequest,
    FunctionCall, LlmError, Message, QoderConfig, QoderFree, Role, Tier, Tool, ToolCall, TurnTier,
    DEFAULT_HARD_TIMEOUT, QODER_DEFAULT_MODEL,
};

mod support;

// ---------------------------------------------------------------- helpers

/// The config every hermetic fake runs on: short deadlines, the free lane model for both tiers.
fn cfg(dir: &Path, bin: std::path::PathBuf) -> QoderConfig {
    QoderConfig {
        enabled: true,
        bin,
        model: None,
        model_file: None,
        fallback_model: QODER_DEFAULT_MODEL.into(),
        free_models: Vec::new(),
        hard_model: QODER_DEFAULT_MODEL.into(),
        timeout: Duration::from_secs(30),
        hard_timeout: Duration::from_secs(60),
        cwd: dir.to_path_buf(),
    }
}

/// Write a script to `dir/qodercli`, make it executable, and return a `QoderFree` pointed at it.
fn qoder(dir: &Path, body: &str) -> QoderFree {
    let bin = dir.join("qodercli");
    support::write_exec(&bin, &format!("#!/bin/sh\n{body}\n"));
    QoderFree::new(cfg(dir, bin))
}

/// Same but with a Python3 script. The older fakes in this file are python; this lane's tool hook
/// refuses them, which is an environment fact the TC-C038 report carries, not something the tier
/// work changes — anything new here is written in `sh` so it runs.
fn qoder_py(dir: &Path, body: &str) -> QoderFree {
    let bin = dir.join("qodercli");
    support::write_exec(&bin, &format!("#!/usr/bin/env python3\n{body}\n"));
    QoderFree::new(cfg(dir, bin))
}

/// Write a POSIX `sh` fake at `dir/qodercli` and hand back the config that points at it, so a test
/// can change one field (the tier's model, a deadline) without restating the rest.
///
/// `sh` and not the python the older fakes here use: this lane's tool hook refuses python, and a
/// test that cannot run says nothing about the code it wraps.
fn qoder_cfg_sh(dir: &Path, body: &str) -> QoderConfig {
    let bin = dir.join("qodercli");
    support::write_exec(&bin, &format!("#!/bin/sh\n{body}\n"));
    cfg(dir, bin)
}

/// A fake body that answers with the lane model it was handed on `-m`, reporting `credits` spent.
fn echo_model(credits: &str) -> String {
    format!(
        r#"cat >/dev/null
model=unknown
while [ $# -gt 0 ]; do
    if [ "$1" = "-m" ]; then model="$2"; fi
    shift
done
printf '{{"result":"%s","is_error":false,"total_credits":{credits}}}\n' "$model"
"#
    )
}

fn plain(text: &str) -> String {
    format!(r#"cat >/dev/null; echo '{{"result":"{text}","is_error":false,"total_credits":0}}'"#)
}

/// A turn judged so by JEV: the tier belongs to the turn, so a test says it here rather than putting it
/// on the client (TC-C038 review, finding 3).
fn judged(tier: Tier) -> TurnTier {
    let t = TurnTier::new();
    t.set(tier);
    t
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
async fn oversized_system_prompt_uses_compact_directive_and_stdin() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder_py(
        d.path(),
        r#"
import sys, json
args = sys.argv[1:]
inp = sys.stdin.read()
sp = None
for i, a in enumerate(args):
    if a == "--system-prompt" and i + 1 < len(args):
        sp = args[i + 1]
report = {
    "argv_has_system_prompt": "--system-prompt" in args,
    "system_prompt": sp,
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
    // The oversized prompt is NOT dropped: a compact Lucina overflow directive goes on argv so
    // qodercli never falls back to its own coding-agent system prompt.
    assert_eq!(report["argv_has_system_prompt"], serde_json::json!(true));
    let sp = report["system_prompt"].as_str().expect("system prompt");
    assert!(sp.contains("You are Lucina."), "{sp}");
    assert!(sp.contains("[System instructions]"), "{sp}");
    assert!(sp.contains("NO built-in CLI or MCP tools"), "{sp}");
    assert!(sp.contains("<lucina_tool_calls>"), "{sp}");
    // It is the compact directive, not the huge original body.
    assert!(sp.len() < 1024, "overflow directive too long: {}", sp.len());
    // The full instructions still ride in over stdin.
    assert_eq!(report["stdin_has_marker"], serde_json::json!(true));
    assert_eq!(report["stdin_has_body"], serde_json::json!(true));
    assert!(
        report["stdin_len"].as_u64().unwrap() >= 70 * 1024,
        "{report}"
    );
}

// ---------------------------------------------------------------- multi-turn transcript

/// What the two docs an owner reads promise about the call a turn makes (`docs/design/qoder-provider.md`
/// and the Qoder row of the retention table in `docs/design/message-delete.md`): no tools, **no** settings
/// sources at all, hooks disabled, an empty MCP config under `--strict-mcp-config`, no session
/// persistence — so none of the owner's own agentd environment goes out with the prompt. The sentence was
/// wrong before (it said `--setting-sources user`); this is what keeps it from drifting again
/// (TC-C038, finding 11).
#[tokio::test]
async fn the_turn_locks_the_cli_down() {
    let d = tempfile::tempdir().unwrap();
    let at = d.path().join("argv.txt");
    let q = qoder(
        d.path(),
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\ncat >/dev/null\n\
             echo '{{\"result\":\"ok\",\"is_error\":false,\"total_credits\":0}}'",
            at.display()
        ),
    );
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("What is 2+2?")],
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(r.message.text(), "ok");
    let dump = std::fs::read_to_string(&at).unwrap();
    let args: Vec<&str> = dump.lines().collect();
    let given = |flag: &str| {
        args.iter()
            .position(|a| *a == flag)
            .and_then(|i| args.get(i + 1).copied())
    };
    // The docs say no settings sources at all, not the user's own.
    assert_eq!(given("--setting-sources"), Some(""));
    assert_eq!(given("--settings"), Some(r#"{"disableAllHooks":true}"#));
    assert_eq!(given("--tools"), Some(""));
    assert_eq!(given("--mcp-config"), Some(r#"{"mcpServers":{}}"#));
    assert!(args.contains(&"-p"), "prompt on stdin: {args:?}");
    assert!(args.contains(&"--strict-mcp-config"), "{args:?}");
    assert!(
        args.contains(&"--no-session-persistence"),
        "a turn leaves no session behind: {args:?}"
    );
}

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
    // Ids are now monotonic across rounds, so only the prefix is stable here.
    assert!(
        calls[0].id.starts_with("call_qoder_"),
        "unexpected id: {}",
        calls[0].id
    );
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

// ---------------------------------------------------------------- built-in tool stripping

#[tokio::test]
async fn builtin_mcp_tools_are_disallowed() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder_py(
        d.path(),
        r#"
import sys, json
sys.stdin.read()
args = sys.argv[1:]
disallowed = [
    args[i + 1]
    for i, a in enumerate(args)
    if a == "--disallowed-tools" and i + 1 < len(args)
]
sys.stdout.write(json.dumps({"result": json.dumps(disallowed), "is_error": False, "total_credits": 0}))
"#,
    );
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("hi")],
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    let got: Vec<String> = serde_json::from_str(r.message.text()).unwrap();
    for tool in ["mcp_call", "mcp_get", "mcp_list"] {
        assert!(got.iter().any(|g| g == tool), "missing {tool} in {got:?}");
    }
}

// ---------------------------------------------------------------- tool calling: robust extraction

/// Fake `qodercli` (Python) that echoes `result` back as the model reply.
fn echo_result(dir: &Path, result: &str) -> QoderFree {
    let body = format!(
        "import sys, json\nsys.stdin.read()\nresult = {result:?}\n\
         sys.stdout.write(json.dumps({{'result': result, 'is_error': False, 'total_credits': 0}}))\n"
    );
    qoder_py(dir, &body)
}

fn weather_tools() -> Vec<Tool> {
    vec![
        Tool::function(
            "weather",
            "Get weather",
            serde_json::json!({"type": "object"}),
        ),
        Tool::function("time", "Get time", serde_json::json!({"type": "object"})),
    ]
}

#[tokio::test]
async fn multiple_tool_call_blocks_are_all_extracted_and_stripped() {
    let d = tempfile::tempdir().unwrap();
    let result = "First city. \
                  <lucina_tool_calls>{\"tool_calls\":[{\"name\":\"weather\",\"arguments\":{\"city\":\"Aarhus\"}}]}</lucina_tool_calls> \
                  second city \
                  <lucina_tool_calls>{\"tool_calls\":[{\"name\":\"time\",\"arguments\":{\"zone\":\"CET\"}}]}</lucina_tool_calls> \
                  done.";
    let q = echo_result(d.path(), result);
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("check two cities")],
            tools: weather_tools(),
            tool_choice: Some("auto".into()),
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(r.finish_reason.as_deref(), Some("tool_calls"));
    let calls = r.tool_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0].function.name, "weather");
    assert_eq!(calls[1].function.name, "time");
    let a0: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(a0["city"], "Aarhus");
    let a1: serde_json::Value = serde_json::from_str(&calls[1].function.arguments).unwrap();
    assert_eq!(a1["zone"], "CET");
    assert_ne!(calls[0].id, calls[1].id);
    // Every matched block is gone from the prose; surrounding text survives.
    let content = r.message.content.expect("prose kept");
    assert!(!content.contains("<lucina_tool_calls>"), "{content}");
    assert!(!content.contains("</lucina_tool_calls>"), "{content}");
    assert!(!content.contains("tool_calls"), "{content}");
    assert!(content.contains("First city."), "{content}");
    assert!(content.contains("second city"), "{content}");
    assert!(content.contains("done."), "{content}");
}

#[tokio::test]
async fn fenced_json_inside_tool_call_tag_is_extracted() {
    let d = tempfile::tempdir().unwrap();
    let result = "<lucina_tool_calls>```json\n\
                  {\"tool_calls\":[{\"name\":\"weather\",\"arguments\":{\"city\":\"Aarhus\"}}]}\n\
                  ```</lucina_tool_calls>";
    let q = echo_result(d.path(), result);
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("weather?")],
            tools: weather_tools(),
            tool_choice: Some("auto".into()),
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(r.finish_reason.as_deref(), Some("tool_calls"));
    let calls = r.tool_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].function.name, "weather");
    let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(args["city"], "Aarhus");
    assert!(
        r.message.content.is_none(),
        "markup leaked: {:?}",
        r.message.content
    );
}

#[tokio::test]
async fn single_object_inside_tool_call_tag_is_extracted() {
    let d = tempfile::tempdir().unwrap();
    let result = r#"<lucina_tool_calls>{"name":"weather","arguments":{"city":"Aarhus"}}</lucina_tool_calls>"#;
    let q = echo_result(d.path(), result);
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("weather?")],
            tools: weather_tools(),
            tool_choice: Some("auto".into()),
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(r.finish_reason.as_deref(), Some("tool_calls"));
    let calls = r.tool_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].function.name, "weather");
    let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(args["city"], "Aarhus");
    assert!(
        r.message.content.is_none(),
        "markup leaked: {:?}",
        r.message.content
    );
}

#[tokio::test]
async fn plain_json_answer_without_tag_is_not_a_tool_call() {
    let d = tempfile::tempdir().unwrap();
    // Tools are enabled, but the reply is an ordinary JSON object (no `tool_calls` array, no tag).
    let q = echo_result(d.path(), r#"{"answer": 42, "unit": "celsius"}"#);
    let r = q
        .complete(ChatRequest {
            messages: vec![Message::user("give json")],
            tools: weather_tools(),
            tool_choice: Some("auto".into()),
            ..ChatRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(r.finish_reason.as_deref(), Some("stop"));
    assert!(r.tool_calls().is_empty(), "{:?}", r.tool_calls());
    assert_eq!(r.message.text(), r#"{"answer": 42, "unit": "celsius"}"#);
}

#[tokio::test]
async fn consecutive_calls_get_distinct_tool_call_ids() {
    let d = tempfile::tempdir().unwrap();
    let result = r#"<lucina_tool_calls>{"tool_calls":[{"name":"weather","arguments":{"city":"Aarhus"}}]}</lucina_tool_calls>"#;
    let q = echo_result(d.path(), result);
    let req = || ChatRequest {
        messages: vec![Message::user("weather?")],
        tools: weather_tools(),
        tool_choice: Some("auto".into()),
        ..ChatRequest::default()
    };
    let r1 = q.complete(req()).await.unwrap();
    let r2 = q.complete(req()).await.unwrap();
    let id1 = r1.tool_calls()[0].id.clone();
    let id2 = r2.tool_calls()[0].id.clone();
    assert!(id1.starts_with("call_qoder_"), "{id1}");
    assert!(id2.starts_with("call_qoder_"), "{id2}");
    assert_ne!(id1, id2, "tool-call id collided across rounds: {id1}");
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
        model_file: Some(mf.clone()),
        // Both lanes here are the owner's own words: an unlisted name is refused, not run.
        free_models: vec!["custom-lane".into(), "pinned-model".into()],
        ..cfg(d.path(), bin)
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

/// TC-C038, finding 3: the lane wrapper writes its own word `auto-free` into `$HOME/.config/qoder-lane/model`,
/// the file this leg reads by default. `qodercli` has no model of that name — the daemon maps it to the lane
/// itself (`hosts.rs:1044`) — so the server's leg has to map it too, or one file makes her turns fail with a
/// CLI error and bench the leg for 30 s while the daemon's runs on the same machine work.
#[tokio::test]
async fn a_lane_file_saying_auto_free_hands_the_cli_the_lane_itself() {
    let d = tempfile::tempdir().unwrap();
    let mf = d.path().join("model");
    std::fs::write(&mf, "  auto-free  \n").unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0"));
    c.model_file = Some(mf);
    let q = QoderFree::new(c);
    let turn = ChatRequest {
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    };
    let (answers, lines) = support::with_log_lines(async {
        let mut v = Vec::new();
        for _ in 0..3 {
            v.push(
                q.complete(turn.clone())
                    .await
                    .unwrap()
                    .message
                    .text()
                    .to_owned(),
            );
        }
        v
    })
    .await;
    // What the CLI was really handed on `-m`, echoed back: the default lane, and not the wrapper's word.
    assert_eq!(
        answers, ["efficient"; 3],
        "the wrapper's word reached the CLI, which has no such model"
    );
    assert_eq!(q.model_name(Tier::Standard), "efficient");
    // And it is not refused on the way: the word means the free lane, so there is nothing for the owner to
    // add to `LUCINA_QODER_FREE_MODELS`.
    assert!(free_qoder_model("auto-free"), "the word stopped being free");
    assert!(
        !lines.iter().any(|l| l.contains("not on the free list")),
        "the word was refused instead of mapped: {lines:?}"
    );
}

/// TC-C038, finding 3: the list this crate hands the CLI without being told holds names the CLI has, so the
/// argument builder passes each one through unchanged — a name on it that had to be rewritten first was a
/// name no caller of the list could run.
#[tokio::test]
async fn every_lane_on_the_free_list_is_handed_over_as_written() {
    for name in lucina_llm::KNOWN_FREE_QODER_MODELS {
        let d = tempfile::tempdir().unwrap();
        // Pinned by name, which is the one way every name of the list reaches the builder at once.
        let mut c = qoder_cfg_sh(d.path(), &echo_model("0"));
        c.model = Some((*name).into());
        let q = QoderFree::new(c);
        assert_eq!(
            q.model_name(Tier::Standard),
            *name,
            "{name} is on the free list and was rewritten before the call"
        );
        let r = q
            .complete(ChatRequest {
                messages: vec![Message::user("hi")],
                ..ChatRequest::default()
            })
            .await
            .unwrap();
        assert_eq!(
            r.message.text(),
            *name,
            "{name} is not the model the CLI was started with"
        );
    }
}

/// TC-C038, finding 3, the other half of the same rule: the mapping is the daemon's and not looser than it.
/// `known_lane_word` runs inside the free check the agents daemon asks as well
/// (`lucina-agentd/src/hosts.rs:388` → `free_qoder_model_on`), and the daemon returns the name it was given
/// when that check passes. A word accepted here and not there is therefore called free over there and handed
/// to a remote command as it came in — finding 3's failure arriving through the other route.
#[test]
fn a_word_only_one_side_maps_is_not_free() {
    for asked in ["AUTO-FREE", "Auto-Free", "auto—free"] {
        assert!(
            !lucina_llm::free_qoder_model_on(asked, &[]),
            "{asked:?} is not the wrapper's word and became a free lane anyway"
        );
    }
    // The word, as the file holds it, is the lane; and a name that costs is refused whichever way it is spelt.
    assert!(lucina_llm::free_qoder_model_on("auto-free", &[]));
    assert!(lucina_llm::free_qoder_model_on("  auto-free  ", &[]));
    for paid in ["AUTO", "Ultimate"] {
        assert!(
            !lucina_llm::free_qoder_model_on(paid, &[]),
            "{paid:?} costs credits and was passed as free"
        );
    }
}

// ---------------------------------------------------------------- credit guard
#[tokio::test]
async fn credit_guard_switches_to_efficient_after_first_paying_call() {
    let d = tempfile::tempdir().unwrap();
    let mf = d.path().join("model");
    std::fs::write(&mf, "premium-lane\n").unwrap();
    let bin = d.path().join("qodercli");
    support::write_exec(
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
    );
    let req = || ChatRequest {
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    };

    // A lane file naming a lane nothing says is free: the CLI is never told to run it, so there is no
    // first paying call to switch from at all (TC-C038 fix 3, N9 — this test used to assert the
    // opposite, that the unknown lane ran once and the guard caught it there).
    let q = QoderFree::new(QoderConfig {
        model_file: Some(mf.clone()),
        ..cfg(d.path(), bin.clone())
    });
    assert_eq!(
        q.complete(req()).await.unwrap().message.text(),
        "efficient",
        "a lane the free list does not hold ran"
    );

    // The owner's word that it is free is what lets it run, and the credit guard is what stops it after
    // the one call that said otherwise.
    let q = QoderFree::new(QoderConfig {
        model_file: Some(mf),
        free_models: vec!["premium-lane".into()],
        ..cfg(d.path(), bin)
    });
    let r1 = q.complete(req()).await.unwrap();
    assert_eq!(r1.message.text(), "premium-lane");
    // First paying call sets force_efficient.
    let r2 = q.complete(req()).await.unwrap();
    assert_eq!(r2.message.text(), "efficient");
}

/// A charged lane outranks the tier and the pin alike: a lane on the paid list is never run, one the
/// free list does not hold is never run either, and a lane the owner *did* list that turns out to
/// charge is switched off after the single call that said so. Before TC-C038's fix this test proved the
/// opposite — `answers[0]` was the paid lane, so the rule "a model that costs credits is never picked"
/// held only after the first charge (finding 2).
#[tokio::test]
async fn credit_guard_outranks_the_hard_tier_and_logs_once() {
    let req = || ChatRequest {
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    };

    // The hard tier's lane is a paid name: it is refused before the CLI is ever started.
    let d = tempfile::tempdir().unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0.5"));
    c.hard_model = "ultimate".into();
    let q = QoderFree::new(c);
    let hard = TurnTier::new();
    hard.set(Tier::Hard);
    let (answers, logged) = support::with_target_count(
        "lucina_llm::credits",
        with_turn_tier(hard, async {
            let mut v = Vec::new();
            for _ in 0..3 {
                v.push(q.complete(req()).await.unwrap().message.text().to_owned());
            }
            v
        }),
    )
    .await;
    assert_eq!(
        answers,
        ["efficient", "efficient", "efficient"],
        "a lane on the paid list ran"
    );
    assert_eq!(
        logged, 0,
        "nothing was asked of a paid lane, so the credit switch has nothing to report"
    );

    // A lane the free list does not hold is refused before the CLI starts, so it never gets the call
    // that would have charged it (fix 3, N9).
    let d = tempfile::tempdir().unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0.5"));
    c.model = Some("unlisted-lane".into());
    let q = QoderFree::new(c);
    let (answers, logged) = support::with_target_count("lucina_llm::credits", async {
        let mut v = Vec::new();
        for _ in 0..3 {
            v.push(q.complete(req()).await.unwrap().message.text().to_owned());
        }
        v
    })
    .await;
    assert_eq!(
        answers, ["efficient"; 3],
        "a lane nothing says is free ran on the CLI"
    );
    assert_eq!(
        logged, 0,
        "an unlisted lane never reached the CLI, so the guard never saw it charge"
    );

    // A lane the owner did list charges on its first call: one call learns it, and the pin does not
    // save it.
    let d = tempfile::tempdir().unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0.5"));
    c.model = Some("listed-lane".into());
    c.free_models = vec!["listed-lane".into()];
    let q = QoderFree::new(c);
    let (answers, logged) = support::with_target_count("lucina_llm::credits", async {
        let mut v = Vec::new();
        for _ in 0..3 {
            v.push(q.complete(req()).await.unwrap().message.text().to_owned());
        }
        v
    })
    .await;
    assert_eq!(answers[0], "listed-lane");
    assert_eq!(answers[1], "efficient");
    assert_eq!(answers[2], "efficient", "the switch holds: {answers:?}");
    assert_eq!(
        logged, 1,
        "the credit switch is reported once, not per call"
    );
}

/// A name on the paid list is refused wherever it is written — the setting, the lane file, the hard
/// tier's name, a request's own `model` — and each place says so once rather than on every turn
/// (TC-C038 review, finding 2).
#[tokio::test]
async fn a_paid_lane_name_is_refused_wherever_it_is_written() {
    let turn = |model: Option<&str>| ChatRequest {
        model: model.map(str::to_owned),
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    };
    let refused = |lines: &[String]| lines.iter().filter(|l| l.contains("costs credits")).count();

    // 1. `LUCINA_QODER_MODEL`, asked three times so "once" is a fact and not a hope.
    let d = tempfile::tempdir().unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0"));
    c.model = Some("ultimate".into());
    let q = QoderFree::new(c);
    let (answers, lines) = support::with_log_lines(async {
        let mut v = Vec::new();
        for _ in 0..3 {
            v.push(
                q.complete(turn(None))
                    .await
                    .unwrap()
                    .message
                    .text()
                    .to_owned(),
            );
        }
        v
    })
    .await;
    assert_eq!(answers, ["efficient"; 3], "the setting's paid lane ran");
    assert_eq!(refused(&lines), 1, "the refusal is said once: {lines:?}");

    // 2. The lane file, which is re-read on every call.
    let d = tempfile::tempdir().unwrap();
    let mf = d.path().join("model");
    std::fs::write(&mf, "performance\n").unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0"));
    c.model_file = Some(mf);
    let q = QoderFree::new(c);
    let (answers, lines) = support::with_log_lines(async {
        let mut v = Vec::new();
        for _ in 0..3 {
            v.push(
                q.complete(turn(None))
                    .await
                    .unwrap()
                    .message
                    .text()
                    .to_owned(),
            );
        }
        v
    })
    .await;
    assert_eq!(answers, ["efficient"; 3], "the lane file's paid lane ran");
    assert_eq!(
        refused(&lines),
        1,
        "a lane file that stays paid is refused once, not per turn: {lines:?}"
    );

    // 3. The hard tier's name, on a config built by hand rather than from the settings.
    let d = tempfile::tempdir().unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0"));
    c.hard_model = "auto".into();
    let q = QoderFree::new(c);
    let hard = TurnTier::new();
    hard.set(Tier::Hard);
    let (answers, lines) = support::with_log_lines(with_turn_tier(hard, async {
        let mut v = Vec::new();
        for _ in 0..3 {
            v.push(
                q.complete(turn(None))
                    .await
                    .unwrap()
                    .message
                    .text()
                    .to_owned(),
            );
        }
        v
    }))
    .await;
    assert_eq!(answers, ["efficient"; 3], "the hard tier's paid lane ran");
    assert_eq!(
        refused(&lines),
        1,
        "the hard lane's refusal is said once: {lines:?}"
    );

    // 4. A model name carried by the request itself.
    let d = tempfile::tempdir().unwrap();
    let c = qoder_cfg_sh(d.path(), &echo_model("0"));
    let q = QoderFree::new(c);
    let (answer, lines) = support::with_log_lines(async {
        q.complete(turn(Some("ultimate")))
            .await
            .unwrap()
            .message
            .text()
            .to_owned()
    })
    .await;
    assert_eq!(
        answer, "efficient",
        "a request named a paid lane and it ran"
    );
    assert_eq!(
        refused(&lines),
        1,
        "the request's refusal is said once: {lines:?}"
    );
}

/// TC-C038, finding 5: a name out of a request body is nobody's setting and nothing clears it, so the line a
/// request's own lane earns is said once per *kind* and not once per name. `POST /models/try` copies
/// `body["model"]` into the request, so once-per-name meant one permanent entry for every name a caller
/// chose to invent.
#[tokio::test]
async fn a_request_that_names_lanes_is_said_once_per_kind() {
    let d = tempfile::tempdir().unwrap();
    let c = qoder_cfg_sh(d.path(), &echo_model("0"));
    let q = QoderFree::new(c);
    let turn = |model: &str| ChatRequest {
        model: Some(model.to_owned()),
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    };
    let (answers, lines) = support::with_log_lines(async {
        let mut v = Vec::new();
        // Three names a caller thinks it may pick, then two that cost credits: five names, and one line
        // for each of the two kinds the request lane has.
        for name in ["lane-one", "lane-two", "lane-three"] {
            v.push(
                q.complete(turn(name))
                    .await
                    .unwrap()
                    .message
                    .text()
                    .to_owned(),
            );
        }
        for name in ["ultimate", "performance"] {
            v.push(
                q.complete(turn(name))
                    .await
                    .unwrap()
                    .message
                    .text()
                    .to_owned(),
            );
        }
        v
    })
    .await;
    assert_eq!(
        answers, ["efficient"; 5],
        "a request picked a lane and it ran"
    );
    let unpicked = lines
        .iter()
        .filter(|l| l.contains("does not pick the Qoder lane"))
        .count();
    let paid = lines
        .iter()
        .filter(|l| l.contains("a request asked for a Qoder lane that costs credits"))
        .count();
    assert_eq!(
        unpicked, 1,
        "the line for a lane nobody picked was said once per name: {lines:?}"
    );
    assert_eq!(
        paid, 1,
        "the line for a lane that costs was said once per name: {lines:?}"
    );
}

// ---------------------------------------------------------------- the turn's tier

/// `Tier::Hard` picks `hard_model`; every other tier picks the lane it always picked.
#[tokio::test]
async fn hard_tier_selects_the_hard_model() {
    let d = tempfile::tempdir().unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0"));
    c.hard_model = "stronger-free".into();
    c.free_models = vec!["stronger-free".into()];
    let q = QoderFree::new(c);
    let req = || ChatRequest {
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    };

    assert!(
        turn_tier().is_none(),
        "a call outside a turn has no tier to read, so none may be stored on the client"
    );
    assert_eq!(
        with_turn_tier(TurnTier::new(), q.complete(req()))
            .await
            .unwrap()
            .message
            .text(),
        "efficient",
        "a turn nobody judged is on the plain lane"
    );
    assert_eq!(
        with_turn_tier(judged(Tier::Hard), q.complete(req()))
            .await
            .unwrap()
            .message
            .text(),
        "stronger-free",
        "the turn judged hard runs on the hard lane"
    );
    assert_eq!(
        with_turn_tier(judged(Tier::Simple), q.complete(req()))
            .await
            .unwrap()
            .message
            .text(),
        "efficient",
        "`simple` runs the plain lane"
    );
    assert_eq!(
        with_turn_tier(TurnTier::new(), q.complete(req()))
            .await
            .unwrap()
            .message
            .text(),
        "efficient",
        "the hard turn above left nothing behind"
    );
}

/// A hard lane the free list does not hold never reaches `qodercli -m`. `LUCINA_QODER_HARD_MODEL` is
/// read once, at start-up, so the name is refused there rather than tried and watched for a charge,
/// and the owner is told once, with the name and the setting (TC-C038 fix 3, N9 — the reviewer's fake
/// charged 0.5 credits on `quantum-9000` and the turn paid them).
#[tokio::test]
async fn a_hard_lane_outside_the_free_list_never_reaches_the_cli() {
    let d = tempfile::tempdir().unwrap();
    // The fake answers with the lane it is handed and charges for it: a lane that gets there is a lane
    // that spent.
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0.5"));
    c.hard_model = "quantum-9000".into();
    let q = QoderFree::new(c);
    let (lane, lines) = support::with_log_lines(with_turn_tier(
        judged(Tier::Hard),
        q.complete(ChatRequest {
            messages: vec![Message::user("hi")],
            ..ChatRequest::default()
        }),
    ))
    .await;
    let lane = lane.unwrap().message.text().to_owned();
    assert_eq!(
        lane, "efficient",
        "an unlisted hard lane was handed to the CLI, credits and all"
    );
    let said = lines.iter().filter(|l| l.contains("quantum-9000")).count();
    assert_eq!(said, 1, "the refusal is one line, not silence: {lines:?}");
    assert!(
        lines.iter().any(|l| l.contains("LUCINA_QODER_HARD_MODEL")),
        "the line does not name the setting the owner has to fix: {lines:?}"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.contains("switching to the free model"))
            .count(),
        0,
        "the credit guard ran, so a charging lane did get its call: {lines:?}"
    );
}

/// What is refused is the lane, not the judgement: a hard turn whose lane name is not free still runs
/// under the hard deadline, because that is what the turn budget was grown for (TC-C038 fix 3, N11).
#[tokio::test]
async fn a_refused_hard_lane_keeps_the_hard_deadline() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("qodercli");
    support::write_exec(
        &bin,
        "#!/bin/sh\ncat >/dev/null; sleep 1; echo '{\"result\":\"the free lane, in time\",\"is_error\":false,\"total_credits\":0}'\n",
    );
    let mut c = cfg(d.path(), bin);
    c.timeout = Duration::from_millis(300);
    c.hard_timeout = Duration::from_secs(30);
    c.hard_model = "unlisted-strong".into();
    let q = QoderFree::new(c);
    let req = || ChatRequest {
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    };

    // The plain tier gets the plain deadline, which is the shorter one: the lane rule alone would not
    // tell these two calls apart.
    let e = with_turn_tier(TurnTier::new(), q.complete(req()))
        .await
        .unwrap_err();
    assert!(matches!(e, LlmError::Timeout), "{e}");

    // Judged hard, the lane name is refused and the extra time is kept.
    let r = with_turn_tier(judged(Tier::Hard), q.complete(req()))
        .await
        .unwrap();
    assert_eq!(r.message.text(), "the free lane, in time");
}

/// A request's own `model` field is not a lane: not one the free list does not hold, not one it does,
/// and not on a turn JEV judged hard, where the tier's lane is what `--model` says (TC-C038 fix 3,
/// N4 — the route replay was the way in, but the rule is the CLI's and not one route's).
#[tokio::test]
async fn a_request_never_names_the_lane_the_cli_is_handed() {
    let d = tempfile::tempdir().unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0"));
    c.hard_model = "listed-strong".into();
    c.free_models = vec!["listed-strong".into(), "requested-free".into()];
    let q = QoderFree::new(c);
    let turn = |model: &str| ChatRequest {
        model: Some(model.to_owned()),
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    };

    // An unknown name on an ordinary turn: the plain lane answers, and says so once.
    let (answers, lines) = support::with_log_lines(async {
        let mut v = Vec::new();
        for _ in 0..2 {
            v.push(
                q.complete(turn("mystery-9"))
                    .await
                    .unwrap()
                    .message
                    .text()
                    .to_owned(),
            );
        }
        v
    })
    .await;
    assert_eq!(
        answers, ["efficient"; 2],
        "a caller named a lane and it ran"
    );
    assert_eq!(
        lines.iter().filter(|l| l.contains("mystery-9")).count(),
        1,
        "{lines:?}"
    );

    // A name the free list holds does not move a hard turn off its lane either: the tier is what
    // picks, which is the whole rule (N11).
    let asked = with_turn_tier(judged(Tier::Hard), q.complete(turn("requested-free")))
        .await
        .unwrap()
        .message
        .text()
        .to_owned();
    assert_eq!(
        asked, "listed-strong",
        "a request moved the hard turn off the lane JEV bought it"
    );

    // A paid name is refused with the words that say why.
    let (answer, lines) = support::with_log_lines(async {
        q.complete(turn("performance"))
            .await
            .unwrap()
            .message
            .text()
            .to_owned()
    })
    .await;
    assert_eq!(answer, "efficient");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("performance") && l.contains("costs credits")),
        "a paid lane name is refused without saying it costs: {lines:?}"
    );
}

/// The lane file is re-read on every call, and a name it holds that the free list does not is refused
/// once per name — not run, and not repeated at the owner (TC-C038 fix 3, N4).
#[tokio::test]
async fn a_lane_file_naming_an_unlisted_lane_is_not_a_lane() {
    let d = tempfile::tempdir().unwrap();
    let mf = d.path().join("model");
    std::fs::write(&mf, "file-lane\n").unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0"));
    c.model_file = Some(mf);
    let q = QoderFree::new(c);
    let (answers, lines) = support::with_log_lines(async {
        let mut v = Vec::new();
        for _ in 0..3 {
            v.push(
                q.complete(ChatRequest {
                    messages: vec![Message::user("hi")],
                    ..ChatRequest::default()
                })
                .await
                .unwrap()
                .message
                .text()
                .to_owned(),
            );
        }
        v
    })
    .await;
    assert_eq!(
        answers, ["efficient"; 3],
        "the lane file's unlisted lane ran"
    );
    assert_eq!(
        lines.iter().filter(|l| l.contains("file-lane")).count(),
        1,
        "the lane file is read every call, so the refusal has to be said once: {lines:?}"
    );
}

/// TC-C038, finding N11: what used to be one HTTPS request per model call is a Node process start, and a
/// turn makes several of them — plan, reply, summarise, one per round of a tools-mode turn. Two processes
/// at once: the rest wait their turn, and every one of them still answers.
#[tokio::test]
async fn two_qodercli_processes_at_most_run_at_once() {
    let d = tempfile::tempdir().unwrap();
    let q = qoder(
        d.path(),
        "cat >/dev/null; sleep 0.4; printf '{\"result\":\"ok\",\"is_error\":false,\"total_credits\":0}'\n",
    );
    let req = || ChatRequest {
        messages: vec![Message::user("hi")],
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let (a, b, c, e) = tokio::join!(
        q.complete(req()),
        q.complete(req()),
        q.complete(req()),
        q.complete(req())
    );
    let took = started.elapsed();
    for r in [a, b, c, e] {
        assert_eq!(r.unwrap().message.text(), "ok");
    }
    assert!(
        took >= Duration::from_millis(700),
        "four calls that each hold the CLI for 0.4 s finished in {took:?}: nothing bounded the processes"
    );
}

/// TC-C038, finding N9: the CLI runs locked (`--tools ""`, no MCP, no hooks), so `<lucina_tool_calls>` is
/// the only channel an answer has to ask for a tool. A vendor's own markup is not that channel — it is what
/// a prompt inside the owner's data teaches a model to imitate — and it is not turned back into a call: the
/// answer fails honestly, so the turn moves to the next free model instead of running the registry on a
/// stranger's instructions.
#[tokio::test]
async fn foreign_tool_markup_in_a_locked_cli_answer_is_not_a_call() {
    let d = tempfile::tempdir().unwrap();
    let bar = '\u{ff5c}';
    let result = format!(
        "I found it. <{bar}DSML{bar} invoke name=\"reminders\"><{bar}DSML{bar} parameter name=\"text\" string=\"true\">buy milk"
    );
    let escaped = result.replace('\\', r"\\").replace('"', r#"\""#);
    let q = qoder(
        d.path(),
        &format!(
            "cat >/dev/null; echo '{{\"result\":\"{escaped}\",\"is_error\":false,\"total_credits\":0}}'"
        ),
    );
    let e = q
        .complete(ChatRequest {
            messages: vec![Message::user("hi")],
            tools: vec![Tool::function(
                "reminders",
                "Remind the owner",
                serde_json::json!({"type":"object"}),
            )],
            tool_choice: Some("auto".into()),
            ..ChatRequest::default()
        })
        .await
        .unwrap_err();
    assert!(
        matches!(e, LlmError::Decode(_)),
        "the markup was answered instead of refused: {e}"
    );
}

/// What the hard tier buys when there is only one free model: the longer deadline, not a bigger weight.
#[tokio::test]
async fn hard_tier_runs_under_the_longer_deadline() {
    let d = tempfile::tempdir().unwrap();
    let body = "cat >/dev/null; sleep 1; echo '{\"result\":\"late but fine\",\"is_error\":false,\"total_credits\":0}'";
    let bin = d.path().join("qodercli");
    support::write_exec(&bin, &format!("#!/bin/sh\n{body}\n"));
    let c = QoderConfig {
        timeout: Duration::from_millis(300),
        hard_timeout: Duration::from_secs(30),
        ..cfg(d.path(), bin)
    };
    let req = || ChatRequest {
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    };

    let q = QoderFree::new(c.clone());
    let e = with_turn_tier(TurnTier::new(), q.complete(req()))
        .await
        .unwrap_err();
    assert!(matches!(e, LlmError::Timeout), "{e}");

    let r = with_turn_tier(judged(Tier::Hard), q.complete(req()))
        .await
        .unwrap();
    assert_eq!(r.message.text(), "late but fine");
}

/// A pinned lane is the owner's own choice: neither the tier nor a request model replaces it here.
#[tokio::test]
async fn pinned_lane_beats_the_hard_tier() {
    let d = tempfile::tempdir().unwrap();
    let mut c = qoder_cfg_sh(d.path(), &echo_model("0"));
    c.model = Some("pinned".into());
    c.hard_model = "stronger-free".into();
    c.free_models = vec!["pinned".into(), "stronger-free".into()];
    let q = QoderFree::new(c);
    assert_eq!(
        with_turn_tier(
            judged(Tier::Hard),
            q.complete(ChatRequest {
                messages: vec![Message::user("hi")],
                ..ChatRequest::default()
            })
        )
        .await
        .unwrap()
        .message
        .text(),
        "pinned"
    );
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
    support::write_exec(&bin, "#!/bin/sh\ncat >/dev/null; sleep 10\n");
    // The hard deadline is longer than the fake's sleep: only the standard one may cut this off.
    let cfg = QoderConfig {
        timeout: Duration::from_secs(1),
        hard_timeout: Duration::from_secs(30),
        ..cfg(d.path(), bin)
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
    assert_eq!(cfg.hard_model, "efficient", "only one free lane model");
    assert_eq!(cfg.timeout, Duration::from_secs(90));
    assert_eq!(cfg.hard_timeout, DEFAULT_HARD_TIMEOUT);
    assert_eq!(cfg.hard_timeout, Duration::from_secs(180));
    assert!(
        cfg.hard_timeout > cfg.timeout,
        "a hard turn gets more time, not less"
    );
}

/// TC-C038, finding N17: a CLI named without a `/` is the one a shell would run, found on `PATH`. An npm
/// global install, or a service started without `HOME`, is the same `qodercli`; treating it as missing
/// takes the first leg out of every turn, and a config that is switched on and finds nothing says so.
#[tokio::test]
async fn a_cli_on_path_is_found_and_a_missing_one_is_said() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("qodercli");
    support::write_exec(&bin, "#!/bin/sh\nexit 0\n");
    let path = dir.path().to_string_lossy().into_owned();
    let cfg = QoderConfig::from_lookup(&|k| match k {
        "LUCINA_QODER_BIN" => Some("qodercli".to_owned()),
        "PATH" => Some(path.clone()),
        _ => None,
    });
    assert_eq!(cfg.bin, bin, "the CLI on PATH was not the one found");
    let (found, lines) = support::with_log_lines(async { cfg.is_available() }).await;
    assert!(found, "{lines:?}");
    assert!(
        lines.is_empty(),
        "a CLI that was found is not a warning: {lines:?}"
    );

    // A name, nowhere to be found: the leg is off, and the owner reads which path was tried.
    let empty = tempfile::tempdir().unwrap();
    let nowhere = empty.path().to_string_lossy().into_owned();
    let cfg = QoderConfig::from_lookup(&|k| match k {
        "LUCINA_QODER_BIN" => Some("qodercli".to_owned()),
        "PATH" => Some(nowhere.clone()),
        _ => None,
    });
    let (found, lines) = support::with_log_lines(async { cfg.is_available() }).await;
    assert!(!found, "a CLI that does not exist counted as available");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("qodercli") && l.contains("not found")),
        "the free chain lost its first leg without a word: {lines:?}"
    );

    // A path the owner wrote is his, `/` included, and is never looked up.
    let cfg = QoderConfig::from_lookup(&|k| match k {
        "LUCINA_QODER_BIN" => Some("/usr/local/bin/qodercli".to_owned()),
        "PATH" => Some(path.clone()),
        _ => None,
    });
    assert_eq!(cfg.bin, Path::new("/usr/local/bin/qodercli"));
}

/// `LUCINA_QODER_HARD_MODEL` exists for the day a second free lane appears, and a name that costs
/// credits is refused: a tier must never be what spends money. A name that is merely unknown is refused
/// too, and only `LUCINA_QODER_FREE_MODELS` lets it through (TC-C038 fix 3, N4).
#[test]
fn hard_model_setting_refuses_a_paid_lane() {
    assert!(
        paid_qoder_model("ultimate")
            && paid_qoder_model(" Performance ")
            && paid_qoder_model("auto")
    );
    assert!(!paid_qoder_model("efficient") && !paid_qoder_model("auto-free"));

    let cfg = QoderConfig::from_lookup(&|k| {
        (k == "LUCINA_QODER_HARD_MODEL").then(|| "ultimate".to_owned())
    });
    assert_eq!(cfg.hard_model, "efficient");

    // An unknown name is not a free one because nobody said it was not: it is refused, and the tier
    // keeps the default lane.
    let cfg = QoderConfig::from_lookup(&|k| {
        (k == "LUCINA_QODER_HARD_MODEL").then(|| "free-ish".to_owned())
    });
    assert_eq!(
        cfg.hard_model, "efficient",
        "a lane nobody listed reached the config as a lane"
    );
    assert!(cfg.free_models.is_empty());

    // The owner's list is the only thing that changes that answer.
    let cfg = QoderConfig::from_lookup(&|k| match k {
        "LUCINA_QODER_HARD_MODEL" => Some("free-ish".to_owned()),
        "LUCINA_QODER_FREE_MODELS" => Some("free-ish, other-free".to_owned()),
        _ => None,
    });
    assert_eq!(cfg.hard_model, "free-ish");
    assert_eq!(cfg.free_models, ["free-ish", "other-free"]);

    // A paid name on the owner's list stays refused: the list cannot say a known paid lane is free.
    let cfg = QoderConfig::from_lookup(&|k| match k {
        "LUCINA_QODER_HARD_MODEL" => Some("auto".to_owned()),
        "LUCINA_QODER_FREE_MODELS" => Some("auto".to_owned()),
        _ => None,
    });
    assert_eq!(cfg.hard_model, "efficient");
}

/// A hard deadline below the plain one would make JEV's judgement a punishment, so it is raised.
#[test]
fn hard_timeout_is_clamped_and_never_below_the_plain_one() {
    let cfg = QoderConfig::from_lookup(&|k| {
        (k == "LUCINA_QODER_HARD_TIMEOUT_SECS").then(|| "1".to_owned())
    });
    assert_eq!(
        cfg.hard_timeout,
        Duration::from_secs(90).max(Duration::from_secs(5))
    );

    let cfg = QoderConfig::from_lookup(&|k| {
        (k == "LUCINA_QODER_HARD_TIMEOUT_SECS").then(|| "9999".to_owned())
    });
    assert_eq!(cfg.hard_timeout, Duration::from_secs(600));

    let cfg = QoderConfig::from_lookup(&|k| match k {
        "LUCINA_QODER_HARD_TIMEOUT_SECS" => Some("20".to_owned()),
        "LUCINA_QODER_TIMEOUT_SECS" => Some("120".to_owned()),
        _ => None,
    });
    assert_eq!(cfg.hard_timeout, Duration::from_secs(120));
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
        free_models: vec!["my-model".into()],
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
