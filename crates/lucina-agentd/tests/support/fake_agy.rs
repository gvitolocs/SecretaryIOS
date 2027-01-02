//! Stand-in `agy` binary for `tests/antigravity_accounts.rs` (never installed).
//!
//! Supports:
//! - `usage --json`: reads `$HOME/.gemini/antigravity-cli/fake_usage.json` (through symlinked shim
//!   HOME for isolated accounts), logs invocation env/args to `usage_calls.jsonl`, and fails if
//!   `fake_usage.fail` exists.
//! - `models`: reads `$HOME/.gemini/antigravity-cli/fake_models.txt` (or prints a default Gemini
//!   model list) and logs invocation env/args to `models_calls.jsonl`.
//! - `acp --stdio --app-data-dir <dir> [--dangerously-skip-permissions]`: speaks ACP over stdio,
//!   records argv/env/cwd into `<profile>/acp_calls.jsonl`, optionally writes `applyAuthResult:
//!   email=...` into `<profile>/cli.log`, and drives scripted behaviors from `<profile>/behavior.json`.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

const PERMISSION_ID: u64 = 7701;

type Out = Arc<Mutex<std::io::Stdout>>;

fn send(out: &Out, v: Value) {
    let mut o = out.lock().unwrap_or_else(|p| p.into_inner());
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

fn reply(out: &Out, id: &Value, result: Value) {
    send(out, json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn reply_err(out: &Out, id: &Value, code: i64, message: &str) {
    send(
        out,
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
    );
}

fn say(out: &Out, session_id: &str, text: &str) {
    send(
        out,
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": text}
                }
            }
        }),
    );
}

fn append_jsonl(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{value}");
    }
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

fn env_record(args: &[String]) -> Value {
    let dbus = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    let home = std::env::var("HOME").ok();
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string());
    let resolved_profile = home_dir().join(".gemini/antigravity-cli");
    let link_target = fs::read_link(&resolved_profile)
        .ok()
        .map(|p| p.display().to_string());
    json!({
        "args": args,
        "dbus": dbus,
        "home": home,
        "cwd": cwd,
        "pid": std::process::id(),
        "linkTarget": link_target,
    })
}

fn run_usage(args: &[String]) -> i32 {
    let profile = home_dir().join(".gemini/antigravity-cli");
    append_jsonl(&profile.join("usage_calls.jsonl"), &env_record(args));
    if profile.join("fake_usage.fail").exists() {
        eprintln!("simulated usage failure");
        return 1;
    }
    match fs::read_to_string(profile.join("fake_usage.json")) {
        Ok(body) => {
            print!("{body}");
            0
        }
        Err(_) => {
            eprintln!("no fake_usage.json");
            1
        }
    }
}

fn run_models(args: &[String]) -> i32 {
    let profile = home_dir().join(".gemini/antigravity-cli");
    append_jsonl(&profile.join("models_calls.jsonl"), &env_record(args));
    match fs::read_to_string(profile.join("fake_models.txt")) {
        Ok(body) => print!("{body}"),
        Err(_) => {
            println!("gemini-4-neon-high\tGemini 4 Neon High\thigh");
            println!("gemini-4-neon-low\tGemini 4 Neon Low\tlow");
        }
    }
    0
}

fn run_acp(args: &[String]) -> i32 {
    let mut app_data_dir = "antigravity-cli".to_string();
    let mut skip_permissions = false;
    let mut i = 0;
    while i < args.len() {
        if (args[i] == "--app-data-dir" || args[i] == "--app_data_dir") && i + 1 < args.len() {
            app_data_dir = args[i + 1].clone();
            i += 2;
            continue;
        }
        if args[i] == "--dangerously-skip-permissions" {
            skip_permissions = true;
        }
        i += 1;
    }
    let profile = home_dir().join(".gemini").join(&app_data_dir);
    let _ = fs::create_dir_all(&profile);
    let mut rec = env_record(args);
    rec["appDataDir"] = json!(app_data_dir);
    rec["dangerouslySkipPermissions"] = json!(skip_permissions);
    append_jsonl(&profile.join("acp_calls.jsonl"), &rec);

    let behavior: Value = fs::read_to_string(profile.join("behavior.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));

    if let Some(email) = behavior["log_email"].as_str() {
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(profile.join("cli.log"))
        {
            let _ = writeln!(f, "applyAuthResult: email={email}, authMethod=consumer");
        }
    }

    let out: Out = Arc::new(Mutex::new(std::io::stdout()));
    let mut session_id = format!("ses_{}_{}", app_data_dir, std::process::id());
    let mut pending_prompt: Option<(Value, String)> = None;
    let mut turn_count: u64 = 0;
    let mut session_cwd = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ".".into());

    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = msg["id"].clone();
        match msg["method"].as_str() {
            Some("initialize") => reply(
                &out,
                &id,
                json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {"loadSession": true}
                }),
            ),
            Some("session/new") => {
                if let Some(c) = msg["params"]["cwd"].as_str() {
                    session_cwd = c.to_string();
                }
                reply(
                    &out,
                    &id,
                    json!({
                        "sessionId": session_id,
                        "modes": {"currentModeId": "default"},
                        "models": {
                            "currentModelId": "gemini-4-neon-high",
                            "availableModels": [
                                {"modelId": "gemini-4-neon-high"},
                                {"modelId": "gemini-4-neon-low"},
                                {"modelId": "gemini-helium"},
                                {"modelId": "gemini-4-neon"},
                                {"modelId": "claude-sonnet-4-5"}
                            ]
                        }
                    }),
                );
            }
            Some("session/load") => {
                if let Some(sid) = msg["params"]["sessionId"].as_str() {
                    session_id = sid.to_string();
                }
                if let Some(c) = msg["params"]["cwd"].as_str() {
                    session_cwd = c.to_string();
                }
                reply(
                    &out,
                    &id,
                    json!({
                        "modes": {"currentModeId": "default"},
                        "models": {
                            "currentModelId": "gemini-4-neon-high",
                            "availableModels": [
                                {"modelId": "gemini-4-neon-high"},
                                {"modelId": "gemini-4-neon-low"},
                                {"modelId": "gemini-helium"},
                                {"modelId": "gemini-4-neon"},
                                {"modelId": "claude-sonnet-4-5"}
                            ]
                        }
                    }),
                );
            }
            Some("session/set_model") | Some("session/set_mode") => {
                reply(&out, &id, json!({}));
            }
            Some("session/cancel") => {
                if let Some((p, _)) = pending_prompt.take() {
                    reply(&out, &p, json!({"stopReason": "cancelled"}));
                }
            }
            Some("session/prompt") => {
                turn_count += 1;
                let prompt_text = msg["params"]["prompt"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|p| p["text"].as_str())
                    .unwrap_or("")
                    .to_string();
                append_jsonl(
                    &profile.join("prompts.jsonl"),
                    &json!({"sessionId": session_id, "cwd": session_cwd, "prompt": prompt_text}),
                );

                // Re-read behavior on every turn so tests can flip behavior dynamically.
                let turn_behavior: Value = fs::read_to_string(profile.join("behavior.json"))
                    .ok()
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_else(|| behavior.clone());

                if let Some(ms) = turn_behavior["delay_ms"].as_u64() {
                    if ms > 0 {
                        std::thread::sleep(Duration::from_millis(ms));
                    }
                }
                if turn_behavior["request_permission"].as_bool() == Some(true) {
                    send(
                        &out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": PERMISSION_ID,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": session_id,
                                "toolCall": {"toolCallId": "call-1", "title": "Run shell command", "kind": "execute"},
                                "options": [
                                    {"optionId": "allow_once_opt", "name": "Allow once", "kind": "allow_once"},
                                    {"optionId": "allow_always_opt", "name": "Always allow", "kind": "allow_always"},
                                    {"optionId": "deny_opt", "name": "Deny", "kind": "reject_once"}
                                ]
                            }
                        }),
                    );
                    pending_prompt = Some((id, prompt_text));
                    continue;
                }
                match turn_behavior["quota_mode"].as_str() {
                    Some("idle_real_sample") => {
                        say(
                            &out,
                            &session_id,
                            "Checked the files and started making changes.\n\
                             Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 95h6m4s.",
                        );
                        // Ends normally (agent would go to `idle` unless detected!).
                        reply(&out, &id, json!({"stopReason": "end_turn"}));
                    }
                    Some("idle_message") => {
                        let msg = turn_behavior["quota_message"].as_str().unwrap_or(
                            "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.",
                        );
                        say(&out, &session_id, msg);
                        reply(&out, &id, json!({"stopReason": "end_turn"}));
                    }
                    Some("rpc_quota") => {
                        let msg = turn_behavior["quota_message"].as_str().unwrap_or(
                            "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 2h0m0s.",
                        );
                        reply_err(&out, &id, -32000, msg);
                    }
                    Some("rate_limit_once") if turn_count == 1 => {
                        reply_err(
                            &out,
                            &id,
                            -32000,
                            "HTTP 429 Too Many Requests; retry after 20ms",
                        );
                    }
                    Some("error") => {
                        reply_err(&out, &id, -32000, "ordinary build error: syntax error");
                    }
                    _ => {
                        if let Some(fname) = turn_behavior["write_file"].as_str() {
                            let target = PathBuf::from(&session_cwd).join(fname);
                            let _ = fs::write(
                                target,
                                format!("done by {app_data_dir} on prompt: {prompt_text}\n"),
                            );
                        }
                        say(&out, &session_id, &format!("ok from {app_data_dir}"));
                        reply(&out, &id, json!({"stopReason": "end_turn"}));
                    }
                }
            }
            None if id == json!(PERMISSION_ID) => {
                let chosen = msg["result"]["outcome"]["optionId"]
                    .as_str()
                    .unwrap_or("none");
                let _ = fs::write(profile.join("perm_answer.txt"), chosen);
                if let Some((p, _)) = pending_prompt.take() {
                    say(&out, &session_id, &format!("permitted:{chosen}"));
                    reply(&out, &p, json!({"stopReason": "end_turn"}));
                }
            }
            Some(_) if !id.is_null() => reply(&out, &id, json!({})),
            _ => {}
        }
    }
    0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("usage") => run_usage(&args),
        Some("models") => run_models(&args),
        Some("acp") => run_acp(&args),
        _ => {
            eprintln!("fake_agy: unsupported args: {args:?}");
            2
        }
    };
    std::process::exit(code);
}
