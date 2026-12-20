//! `lagent system-mcp`: Lucina's own system tools for agents she started.
//!
//! An agent Lucina launches (`from=lucina` or `lucina.system=true`) gets this
//! server beside `lucina-agents`. Each tool is a Secretary API call on the local
//! Lucina (`LUCINA_SYSTEM_URL`, default `http://127.0.0.1:8790`) with the
//! Secretary bearer from `SECRETARY_API_TOKEN_FILE` / `LUCINA_SYSTEM_TOKEN_FILE`.
//! Mail send, purchases and permission answers stay off this server: those still
//! go through Lucina and the owner.

use std::time::Duration;

use serde_json::{json, Value};

/// The server name agents see (`mcp__lucina-system__<tool>`).
pub const SERVER: &str = "lucina-system";
const PROTOCOL: &str = "2025-06-18";
const MAX_TEXT: usize = 12_000;

/// The server entry for a given `lagent` path.
pub fn attach_with(lagent: &std::path::Path) -> Value {
    json!({"type": "stdio", "command": lagent.display().to_string(), "args": ["system-mcp"]})
}

fn base_url() -> String {
    std::env::var("LUCINA_SYSTEM_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8790".into())
}

fn token() -> Option<String> {
    for key in ["LUCINA_SYSTEM_TOKEN", "SECRETARY_API_TOKEN"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim().to_string();
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    for key in ["LUCINA_SYSTEM_TOKEN_FILE", "SECRETARY_API_TOKEN_FILE"] {
        if let Ok(path) = std::env::var(key) {
            if let Ok(v) = std::fs::read_to_string(path) {
                let v = v.trim().to_string();
                if !v.is_empty() {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn tools() -> Vec<Value> {
    let empty = json!({"type": "object", "properties": {}, "additionalProperties": false});
    vec![
        tool(
            "lucina_status",
            "Lucina runtime health: persona, time zone, and whether the Secretary API answered.",
            empty.clone(),
        ),
        tool(
            "notes_search",
            "Search the owner's notes by text. Read-only.",
            json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"],"additionalProperties":false}),
        ),
        tool(
            "calendar_list",
            "The owner's agenda for today (Lucina calendar).",
            empty.clone(),
        ),
        tool("reminders_list", "The owner's reminders.", empty.clone()),
        tool("shopping_list", "The owner's shopping list.", empty.clone()),
        tool(
            "mail_accounts",
            "LuciMail accounts Lucina can read. Addresses only, never secrets.",
            empty.clone(),
        ),
        tool(
            "mail_list",
            "Recent messages in one LuciMail account. Read-only; sending is not offered here.",
            json!({"type":"object","properties":{"account":{"type":"string"},"limit":{"type":"integer"}},"additionalProperties":false}),
        ),
        tool(
            "computer_status",
            "Whether Lucina's own computer (tetris / sandbox) is reachable.",
            empty.clone(),
        ),
        tool(
            "computer_bash",
            "Run a command on Lucina's own computer sandbox, as designed. Not the owner's PCs.",
            json!({"type":"object","properties":{"command":{"type":"string"}},"required":["command"],"additionalProperties":false}),
        ),
        tool(
            "computer_screenshot",
            "A screenshot of Lucina's own computer.",
            empty.clone(),
        ),
        tool(
            "phone_status",
            "Lucina's Android phone / iOS chat reachability as the Secretary API reports it.",
            empty,
        ),
    ]
}

fn tool(name: &str, description: &str, schema: Value) -> Value {
    json!({"name": name, "description": description, "inputSchema": schema})
}

async fn secretary(method: &str, path: &str, body: Option<Value>) -> Result<Value, String> {
    let url = format!("{}/api/secretary{path}", base_url());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = match method {
        "GET" => client.get(&url),
        "POST" => client.post(&url),
        other => return Err(format!("unsupported method {other}")),
    };
    if let Some(t) = token() {
        req = req.bearer_auth(t);
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("Lucina is not reachable: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(json!({"raw": text}));
    if !status.is_success() {
        return Err(format!("Lucina {status}: {}", clip(&text, 400)));
    }
    Ok(v)
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

fn pretty(v: &Value) -> String {
    clip(
        &serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()),
        MAX_TEXT,
    )
}

async fn call(name: &str, args: &Value) -> Result<String, String> {
    match name {
        "lucina_status" => Ok(pretty(&secretary("GET", "/health", None).await?)),
        "notes_search" => {
            let q = args["query"].as_str().unwrap_or("").trim();
            if q.is_empty() {
                return Err("notes_search needs `query`".into());
            }
            // Notes live on secretary-server in production; Lucina also keeps
            // memory search on the Secretary API when that route exists.
            match secretary("GET", &format!("/notes?q={}", urlencoding(q)), None).await {
                Ok(v) => Ok(pretty(&v)),
                Err(_) => Ok(pretty(
                    &secretary("GET", &format!("/timeline?q={}", urlencoding(q)), None).await?,
                )),
            }
        }
        "calendar_list" => Ok(pretty(&secretary("GET", "/agenda", None).await?)),
        "reminders_list" => Ok(pretty(&secretary("GET", "/reminders", None).await?)),
        "shopping_list" => Ok(pretty(&secretary("GET", "/shopping", None).await?)),
        "mail_accounts" => Ok(pretty(
            &secretary("POST", "/mail/accounts", Some(json!({}))).await?,
        )),
        "mail_list" => {
            let account = args["account"].as_str().unwrap_or("");
            let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 50);
            Ok(pretty(
                &secretary(
                    "POST",
                    "/mail/list",
                    Some(json!({"account": account, "count": limit})),
                )
                .await?,
            ))
        }
        "computer_status" | "phone_status" => {
            let health = secretary("GET", "/health", None)
                .await
                .unwrap_or(json!({"ok": false}));
            let computer = secretary("GET", "/computer", None).await.ok();
            Ok(pretty(&json!({
                "health": health,
                "computer": computer,
                "phone": "Secretary iOS chat reaches Lucina through /api/secretary/chat; this run can read status here and report back on that chat.",
            })))
        }
        "computer_bash" => {
            let command = args["command"].as_str().unwrap_or("").trim();
            if command.is_empty() {
                return Err("computer_bash needs `command`".into());
            }
            Ok(pretty(
                &secretary(
                    "POST",
                    "/computer/call",
                    Some(json!({"op": "bash", "command": command})),
                )
                .await?,
            ))
        }
        "computer_screenshot" => Ok(pretty(
            &secretary("GET", "/computer/screenshot", None).await?,
        )),
        other => Err(format!("unknown tool {other}")),
    }
}

fn urlencoding(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// One JSON-RPC message in, at most one out.
pub async fn handle(msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Lucina system tools for an agent she started: status, notes, calendar, reminders, shopping, mail (read), her computer, and phone/chat reachability. Do not send mail or buy anything. Report results in your final message so they return to the owner's chat.",
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = msg["params"]["arguments"].clone();
            let (text, is_error) = match call(name, &args).await {
                Ok(t) => (t, false),
                Err(t) => (t, true),
            };
            Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
        }
        _ => Err(json!({"code": -32601, "message": format!("Method not found: {method}")})),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

/// Serve stdio until EOF.
pub async fn serve() -> std::io::Result<()> {
    crate::mcp::serve_stdio(handle).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_tools_cover_the_owner_subsystems() {
        let names: Vec<_> = tools()
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_string))
            .collect();
        for need in [
            "lucina_status",
            "notes_search",
            "calendar_list",
            "reminders_list",
            "shopping_list",
            "mail_accounts",
            "mail_list",
            "computer_bash",
            "computer_screenshot",
            "phone_status",
        ] {
            assert!(
                names.iter().any(|n| n == need),
                "{need} missing from {names:?}"
            );
        }
        assert!(
            !names.iter().any(|n| n.contains("send")),
            "mail send stays off this server"
        );
    }

    #[tokio::test]
    async fn tools_list_is_served() {
        let reply = handle(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .await
            .unwrap();
        assert!(reply["result"]["tools"].as_array().unwrap().len() >= 10);
    }
}
