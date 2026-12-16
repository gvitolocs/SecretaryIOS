//! `lagent browser-mcp`: read-only browser research tools backed by LucinaNet on tetris.
//!
//! agentd attaches this server (`lucina-browser`) to a Qoder agent whose labels carry
//! `lucina.browser=true`. Every tool runs a `lucinet-ctl` command over a single non-interactive
//! ssh to the host in `LUCINA_BROWSER_SSH_HOST` (default `tetris`); nothing writes, and a URL
//! may not point at a private, loopback or link-local address, nor at `file:` or `javascript:`.
//!
//! The tools are `browser_status`, `browser_navigate`, `browser_read`, `browser_find` and
//! `browser_tabs`. `browser_read` returns readable text plus provenance (`url`, `title`,
//! `fetchedAt`, `excerptChars`, `truncated`).

use std::time::Duration;

use serde_json::{json, Value};

use crate::hosts::sq;

/// The server name agents see (`mcp__lucina-browser__<tool>`).
pub const SERVER: &str = "lucina-browser";
/// Same protocol version as `lagent mcp`.
const PROTOCOL: &str = "2025-06-18";
/// The readable-text cap for a read (`browser_read`), matching `mcp.rs`'s `MAX_TEXT`.
const MAX_TEXT: usize = 12_000;
/// The ssh connect timeout for a call.
const CONNECT_TIMEOUT_SECS: u64 = 5;

/// `LUCINA_BROWSER_SSH_HOST`, else `tetris`. The value may only be an ssh host name:
/// non-empty, at most 128 characters, never starting with `-`, and made of ASCII
/// alphanumeric, `.`, `-` and `_`. Anything else falls back to `tetris`, so a bad
/// environment value can never inject an ssh flag (N11).
pub fn ssh_host() -> String {
    std::env::var("LUCINA_BROWSER_SSH_HOST")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| valid_ssh_host(s))
        .unwrap_or_else(|| "tetris".into())
}

/// Whether `s` is a plain ssh host name (N11).
fn valid_ssh_host(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

/// The server entry for a given `lagent` path (next to `lucina-agents`).
pub fn attach_with(lagent: &std::path::Path) -> Value {
    json!({"type": "stdio", "command": lagent.display().to_string(), "args": ["browser-mcp"]})
}

/// Whether a URL may be navigated to: `http:` or `https:` only, and never a host that is
/// loopback, private, link-local or otherwise local. `file:` and `javascript:` are refused.
pub fn check_url(url: &str) -> Result<String, String> {
    let u = url.trim();
    let lower = u.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(format!(
            "only http:// and https:// URLs are allowed, not {url:?}"
        ));
    }
    let rest = lower.split_once("://").map(|(_, r)| r).unwrap_or("");
    let hostport = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = hostport
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(hostport);
    // A bracketed IPv6 literal holds its own colons: read it whole, before the port is cut off.
    let host = match hostport.strip_prefix('[') {
        Some(b) => {
            let Some(end) = b.find(']') else {
                return Err(format!(
                    "the URL {url:?} opens an IPv6 host but never closes its bracket"
                ));
            };
            &b[..end]
        }
        None => hostport.split(':').next().unwrap_or(hostport),
    };
    if host.is_empty() {
        return Err(format!("the URL {url:?} names no host"));
    }
    if is_local_host(host) {
        return Err(format!(
            "refusing to navigate to a local or private address: {url:?}"
        ));
    }
    Ok(u.to_string())
}

/// Whether a bare host names something local, private or otherwise off-limits. Every
/// spelling of a blocked address is refused (B2): literal and bracketed IPv4/IPv6,
/// IPv4-mapped and IPv4-compatible IPv6, NAT64, carrier-grade NAT, multicast and
/// broadcast, and the `inet_aton` integer/hex/octal/short forms that never parse.
fn is_local_host(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    // Literal IPv6 loopback and its bracketed forms.
    if h == "::1" || h == "[::1]" {
        return true;
    }
    let h = h.trim_start_matches('[').trim_end_matches(']');
    if h == "localhost" || h.ends_with(".localhost") || h.ends_with(".internal") {
        return true;
    }
    if let Ok(addr) = h.parse::<std::net::IpAddr>() {
        return match addr {
            std::net::IpAddr::V4(v4) => is_private_v4(&v4),
            std::net::IpAddr::V6(v6) => is_private_v6(&v6),
        };
    }
    // An `inet_aton` spelling (integer, hex, octal or short forms such as `2130706433`,
    // `0x7f.0.0.1`, `0177.0.0.1`, `127.1`) resolves to an address without parsing as one:
    // block every dot-separated label that starts with an ASCII digit. Real DNS names
    // (`arxiv.org`, `en.wikipedia.org`) keep their letters and stay allowed.
    if h.split('.')
        .all(|l| l.starts_with(|c: char| c.is_ascii_digit()))
    {
        return true;
    }
    // Decimal and dotted forms that fall in the blocked ranges, spelled without a parse.
    h.starts_with("127.")
        || h.starts_with("10.")
        || h.starts_with("192.168.")
        || h.starts_with("169.254.")
        || is_172_private(h)
}

/// Whether an IPv4 address is loopback, private, link-local, unspecified, multicast,
/// broadcast or in the carrier-grade NAT range 100.64.0.0/10.
fn is_private_v4(v4: &std::net::Ipv4Addr) -> bool {
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_multicast()
        || v4.is_broadcast()
        || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
}

/// Whether an IPv6 address is loopback, unspecified, unique-local, link-local, NAT64
/// (`64:ff9b::/96`, which also covers `64:ff9b:1::/48`), or carries a blocked IPv4
/// address (mapped or compatible).
fn is_private_v6(v6: &std::net::Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
        return is_private_v4(&v4);
    }
    let segments = v6.segments();
    if segments[0] == 0x0064 && segments[1] == 0xff9b {
        return true;
    }
    let seg0 = segments[0];
    v6.is_loopback()
        || v6.is_unspecified()
        || (seg0 & 0xfe00) == 0xfc00
        || (seg0 & 0xffc0) == 0xfe80
}

/// The 172.16.0.0/12 private range (172.16. through 172.31.).
fn is_172_private(h: &str) -> bool {
    let Some(rest) = h.strip_prefix("172.") else {
        return false;
    };
    let Some(first) = rest.split('.').next() else {
        return false;
    };
    let Ok(oct) = first.parse::<u32>() else {
        return false;
    };
    (16..=31).contains(&oct)
}

/// The ssh argv that runs `cmd` on the browser host: non-interactive, a short connect, nothing
/// forwarded, the host key already known.
fn ssh_argv(cmd: &str, host: &str) -> Vec<String> {
    vec![
        "-n".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        format!("ConnectTimeout={CONNECT_TIMEOUT_SECS}"),
        "-o".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
        "-o".to_string(),
        "ForwardAgent=no".to_string(),
        "-o".to_string(),
        "ClearAllForwardings=yes".to_string(),
        host.to_string(),
        "--".to_string(),
        cmd.to_string(),
    ]
}

/// Run one `lucinet-ctl` line over ssh; its stdout, or an error string.
async fn run_lucinet(args: &[String]) -> Result<Value, String> {
    let mut argv = vec!["lucinet-ctl".to_string()];
    argv.push("--json".to_string());
    argv.extend(args.iter().cloned());
    let quoted: Vec<String> = argv.iter().map(|a| sq(a)).collect();
    let cmd = quoted.join(" ");
    let host = ssh_host();
    let argv = ssh_argv(&cmd, &host);
    let out = tokio::time::timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS + 55), {
        tokio::process::Command::new("ssh").args(&argv).output()
    })
    .await
    .map_err(|_| "the browser host did not answer in time".to_string())?
    .map_err(|e| format!("cannot reach the browser host over ssh: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "lucinet-ctl failed".to_string()
        } else {
            err
        });
    }
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    serde_json::from_str(&text)
        .map_err(|_| format!("the browser host did not answer with JSON: {}", text.trim()))
}

/// The tools, as MCP `tools/list` entries.
pub fn tools() -> Vec<Value> {
    vec![
        json!({
            "name": "browser_status",
            "description": "The LucinaNet browser state on the research host: whether it is up, the current page, and open tabs. Read-only.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "browser_navigate",
            "description": "Navigate the research browser to an http(s) URL and wait for the page to load. Refuses local, private and link-local addresses. Returns {url, title, fetchedAt, status}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "The http(s) URL to open"},
                    "timeoutMs": {"type": "integer", "minimum": 100, "maximum": 60000, "description": "How long to wait for the load (default 15000)"}
                },
                "required": ["url"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "browser_read",
            "description": "Read the current page as text plus provenance. Returns {url, title, fetchedAt, text, excerptChars, truncated}.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "browser_find",
            "description": "Find elements on the current page by query text. Returns the matches and their roles when asked.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "role": {"type": "string", "description": "Optional ARIA role to narrow by"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200}
                },
                "required": ["query"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "browser_tabs",
            "description": "List, open or close tabs in the research browser. The `new` action opens an http(s) URL.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "new", "close"]},
                    "url": {"type": "string", "description": "For `new`: the http(s) URL to open"},
                    "index": {"type": "integer", "description": "For `close`: the 1-based tab index"}
                },
                "required": ["action"],
                "additionalProperties": false
            }
        }),
    ]
}

/// The `fetchedAt` stamp for a call: an ISO-8601 UTC second.
fn fetched_at() -> String {
    crate::now_iso()
}

/// Extract readable text from a lucinet tree/text value, capped at [`MAX_TEXT`].
fn readable_text(v: &Value) -> String {
    let raw = match v {
        Value::String(s) => s.clone(),
        other => {
            // Prefer a `text`/`tree` field, else the whole thing as JSON.
            if let Some(t) = other.get("text").and_then(Value::as_str) {
                t.to_string()
            } else if let Some(t) = other.get("tree").and_then(Value::as_str) {
                t.to_string()
            } else {
                serde_json::to_string_pretty(other).unwrap_or_default()
            }
        }
    };
    let raw = raw.trim();
    if raw.chars().count() <= MAX_TEXT {
        return raw.to_string();
    }
    raw.chars().take(MAX_TEXT).collect()
}

/// The provenance object for a read.
fn provenance(url: &str, title: &str, text: &str) -> Value {
    let total = text.chars().count();
    json!({
        "url": url,
        "title": title,
        "fetchedAt": fetched_at(),
        "excerptChars": total.min(MAX_TEXT),
        "truncated": total >= MAX_TEXT,
    })
}

/// One tool call; its result as MCP text, and whether it is an error.
pub async fn call(name: &str, args: &Value) -> Result<String, String> {
    match name {
        "browser_status" => {
            let v = run_lucinet(&["status".into()]).await?;
            Ok(pretty(&v))
        }
        "browser_navigate" => {
            let url = check_url(args.get("url").and_then(Value::as_str).unwrap_or(""))?;
            let timeout_ms = args
                .get("timeoutMs")
                .and_then(Value::as_u64)
                .unwrap_or(15_000)
                .clamp(100, 60_000);
            let _ = run_lucinet(&[
                "navigate".into(),
                url.clone(),
                "--wait".into(),
                "load".into(),
                "--timeout".into(),
                timeout_ms.to_string(),
            ])
            .await?;
            let status = run_lucinet(&["status".into()]).await?;
            let title = status
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let state = status.get("state").and_then(Value::as_str).unwrap_or("");
            Ok(pretty(&json!({
                "url": url,
                "title": title,
                "fetchedAt": fetched_at(),
                "status": state,
            })))
        }
        "browser_read" => {
            let status = run_lucinet(&["status".into()]).await?;
            let url = status
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let title = status
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let tree = run_lucinet(&["tree".into()]).await?;
            let text = readable_text(&tree);
            Ok(pretty(&json!({
                "provenance": provenance(&url, &title, &text),
                "text": text,
            })))
        }
        "browser_find" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or("browser_find needs a `query`")?;
            let mut a = vec!["find".to_string(), query.to_string()];
            if let Some(role) = args
                .get("role")
                .and_then(Value::as_str)
                .filter(|r| !r.is_empty())
            {
                a.push("--role".into());
                a.push(role.to_string());
            }
            if let Some(limit) = args.get("limit").and_then(Value::as_u64) {
                a.push("--limit".into());
                a.push(limit.clamp(1, 200).to_string());
            }
            let v = run_lucinet(&a).await?;
            Ok(pretty(&v))
        }
        "browser_tabs" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .ok_or("browser_tabs needs an `action`")?;
            match action {
                "list" => {
                    let v = run_lucinet(&["tabs".into(), "list".into()]).await?;
                    Ok(pretty(&v))
                }
                "new" => {
                    let url = check_url(args.get("url").and_then(Value::as_str).unwrap_or(""))?;
                    let v = run_lucinet(&["tabs".into(), "new".into(), url]).await?;
                    Ok(pretty(&v))
                }
                "close" => {
                    let index = args
                        .get("index")
                        .and_then(Value::as_u64)
                        .ok_or("browser_tabs `close` needs an `index`")?;
                    let v =
                        run_lucinet(&["tabs".into(), "close".into(), index.to_string()]).await?;
                    Ok(pretty(&v))
                }
                other => Err(format!("unknown browser_tabs action {other:?}")),
            }
        }
        other => Err(format!("unknown tool {other}")),
    }
}

/// Pretty-print a value, falling back to its raw text when it is already one.
fn pretty(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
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
            "instructions": "Read-only browser research on the LucinaNet host. Every call runs over ssh; URLs may not be local, private or link-local.",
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

/// Serve stdio until EOF (the shared loop in `mcp.rs`).
pub async fn serve() -> std::io::Result<()> {
    crate::mcp::serve_stdio(handle).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_http_urls_are_navigable() {
        assert!(check_url("https://example.com/x").is_ok());
        assert!(check_url("http://example.com").is_ok());
        assert!(check_url("file:///etc/passwd").is_err());
        assert!(check_url("javascript:alert(1)").is_err());
        assert!(check_url("ftp://example.com").is_err());
        assert!(check_url("https://127.0.0.1/").is_err());
        assert!(check_url("http://localhost/x").is_err());
        assert!(check_url("https://192.168.1.5/").is_err());
        assert!(check_url("https://10.0.0.1/").is_err());
        assert!(check_url("https://169.254.1.1/").is_err());
        assert!(check_url("https://172.16.0.1/").is_err());
        assert!(check_url("https://172.31.255.255/").is_err());
        // Outside the private 172 range: allowed.
        assert!(check_url("https://172.32.0.1/").is_ok());
        assert!(check_url("https://8.8.8.8/").is_ok());
        assert!(check_url("https://[::1]/").is_err());
        // A userinfo trick does not smuggle a local host past the check.
        assert!(check_url("http://8.8.8.8@127.0.0.1/").is_err());
    }

    #[test]
    fn local_hosts_are_recognised() {
        assert!(is_local_host("localhost"));
        assert!(is_local_host("127.0.0.1"));
        assert!(is_local_host("10.1.2.3"));
        assert!(is_local_host("::1"));
        assert!(!is_local_host("example.com"));
        assert!(!is_local_host("8.8.8.8"));
    }

    /// Every SSRF bypass the review named (B2): mapped and NAT64 IPv6, CGNAT, multicast,
    /// and the `inet_aton` integer/hex/octal/short spellings, all refused; real DNS
    /// names still allowed.
    #[test]
    fn ssrf_bypasses_are_rejected() {
        for url in [
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://[64:ff9b::7f00:1]/",
            "http://[64:ff9b:1::1]/",
            "http://2130706433/",
            "http://0x7f.0.0.1/",
            "http://0177.0.0.1/",
            "http://127.1/",
            "http://100.64.0.1/",
            "http://100.127.255.255/",
            "http://224.0.0.1/",
            "http://255.255.255.255/",
            "http://[fc00::1]/",
            "http://[fe80::1]/",
        ] {
            assert!(check_url(url).is_err(), "{url} was allowed");
        }
        assert!(is_local_host("[::ffff:127.0.0.1]"));
        assert!(is_local_host("::ffff:169.254.169.254"));
        assert!(is_local_host("64:ff9b::7f00:1"));
        assert!(!is_local_host("arxiv.org"));
        assert!(!is_local_host("en.wikipedia.org"));
        assert!(check_url("https://arxiv.org/abs/2301.00001").is_ok());
    }

    /// The ssh host can never be an injected ssh flag (N11).
    #[test]
    fn the_ssh_host_is_a_plain_host_name() {
        assert!(valid_ssh_host("tetris"));
        assert!(valid_ssh_host("my-host_1.example.com"));
        assert!(!valid_ssh_host(""));
        assert!(!valid_ssh_host("-oProxyCommand=touch /tmp/pwned"));
        assert!(!valid_ssh_host("host name"));
        assert!(!valid_ssh_host("host\nname"));
        assert!(!valid_ssh_host(&"h".repeat(129)));
        assert!(valid_ssh_host(&"h".repeat(128)));
        // Whatever the environment says, `ssh_host` yields a valid name.
        assert!(valid_ssh_host(&ssh_host()));
        assert!(!ssh_host().starts_with('-'));
        assert!(ssh_host().len() <= 128);
    }

    #[test]
    fn the_tools_are_listed_and_read_only() {
        let t = tools();
        assert_eq!(t.len(), 5);
        let names: Vec<&str> = t.iter().filter_map(|v| v["name"].as_str()).collect();
        assert_eq!(
            names,
            vec![
                "browser_status",
                "browser_navigate",
                "browser_read",
                "browser_find",
                "browser_tabs"
            ]
        );
    }

    #[tokio::test]
    async fn initialize_and_tools_list_answer_over_jsonrpc() {
        let init = handle(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))
            .await
            .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], SERVER);
        assert!(init["result"]["protocolVersion"].is_string());
        let list = handle(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
            .await
            .unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 5);
        // A notification (no id) gets no reply.
        assert!(
            handle(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await
                .is_none()
        );
    }

    #[test]
    fn provenance_names_the_source_and_caps() {
        let text = "x".repeat(MAX_TEXT + 5);
        let p = provenance("https://example.com", "Ex", &text);
        assert_eq!(p["url"], "https://example.com");
        assert_eq!(p["excerptChars"], MAX_TEXT);
        assert_eq!(p["truncated"], true);
        let short = provenance("https://a.b", "T", "hi");
        assert_eq!(short["excerptChars"], 2);
        assert_eq!(short["truncated"], false);
    }

    #[test]
    fn readable_text_is_capped_and_prefers_a_text_field() {
        let big = Value::String("y".repeat(MAX_TEXT + 100));
        assert_eq!(readable_text(&big).chars().count(), MAX_TEXT);
        let nested = json!({"text": "hello"});
        assert_eq!(readable_text(&nested), "hello");
    }
}
