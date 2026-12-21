//! `lagent juno-mcp`: the Juno shell tool (`juno_bash`) for CodeCor's Claude agents,
//! over stdio. agentd attaches it (server name `juno`) to a Claude agent whose labels
//! carry `codecor.juno=bash`. By default (owner decision 2026-11-08) juno tools are
//! allowed: no card, preapproved like agentd's own tools. In ask mode
//! (`juno-decide.ask`, see `juno_ask_mode`) the mode must ask before each call, and
//! nothing here is ever preapproved — every call shows the owner an Allow/Deny card in
//! agentd's permission book and runs only after Allow (see `manager/permissions.rs`
//! and `providers/claude.rs`).
//!
//! The command runs on the Juno laptop as root over SSH, with the host key pinned
//! (`StrictHostKeyChecking=yes`, `HostKeyAlias=juno`, a dedicated key and known_hosts
//! under `~/.config/lucina-agentd/`). Commands that mention credentials are refused
//! before anything runs, secrets in the output are redacted, and every call is
//! appended to `~/.local/state/lucina-agentd/juno-bash.jsonl` (never the output).
//! When `~/.config/lucina-agentd/juno-decide` exists and is executable, each call also
//! goes through it (`lucina_decide`) before it runs.
//!
//! What the agent is *told* about that card — the tool description and the `initialize`
//! instructions — is read from the live [`juno_ask_mode`], never fixed in the text: an agent
//! that believes the owner will catch every command runs a different set of commands from one
//! that knows nobody is asked. See [`gating`].

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// The server name agents see (`mcp__juno__<tool>`).
pub const SERVER: &str = "juno";
/// Same protocol version as `lagent mcp`.
const PROTOCOL: &str = "2025-06-18";
/// Same output cap as `lagent mcp` (`mcp.rs`'s `MAX_TEXT`).
const MAX_TEXT: usize = 12_000;
const MAX_COMMAND: usize = 8_000;
const DEFAULT_TIMEOUT_SECS: u64 = 60;
const MAX_TIMEOUT_SECS: u64 = 600;
/// The `lucina_decide` hook gets a little more than the longest call.
const DECIDE_LIMIT_SECS: u64 = 330;
/// `LUCINA_JUNO_TARGET`, else the Juno laptop on the owner's LAN.
const TARGET_ENV: &str = "LUCINA_JUNO_TARGET";
const DEFAULT_TARGET: &str = "root@192.168.178.47";

/// Whether a permission request is for one of these tools. In ask mode (see
/// [`juno_ask_mode`]) they are never preapproved: every call asks the owner again.
pub fn is_juno_tool(name: &str) -> bool {
    name.starts_with("mcp__juno__")
}

/// Owner decision 2026-11-08: juno tools are allowed by default. Ask mode (the 2026-11-07
/// behaviour: a card on every call, never preapproved) is on when
/// `$HOME/.config/lucina-agentd/juno-decide.ask` exists or `JUNO_DECIDE_ASK=1`.
pub fn juno_ask_mode() -> bool {
    let file = ask_file_at(home());
    ask_mode_from(
        std::env::var_os("JUNO_DECIDE_ASK")
            .as_deref()
            .and_then(|s| s.to_str()),
        file,
    )
}

/// Whether the ask switch file is there under `home`. A home that is not known counts as the
/// switch being on: every juno call asks the owner rather than running unasked.
fn ask_file_at(home: Result<PathBuf, String>) -> bool {
    home.map(|h| h.join(".config/lucina-agentd/juno-decide.ask").exists())
        .unwrap_or(true)
}

/// The pure switch behind [`juno_ask_mode`]: on iff the env var is exactly `1` or the
/// switch file exists.
fn ask_mode_from(env_value: Option<&str>, ask_file_exists: bool) -> bool {
    env_value == Some("1") || ask_file_exists
}

/// `$HOME`, refused rather than replaced by a shared directory when it is not set.
fn home() -> Result<PathBuf, String> {
    crate::config::home_from(std::env::var_os("HOME"))
}

fn config_dir_at(home: &Path) -> PathBuf {
    home.join(".config/lucina-agentd")
}

fn key_path_at(home: &Path) -> PathBuf {
    config_dir_at(home).join("juno_bash_ed25519")
}

fn known_hosts_path_at(home: &Path) -> PathBuf {
    config_dir_at(home).join("juno_known_hosts")
}

fn decide_path_at(home: &Path) -> PathBuf {
    config_dir_at(home).join("juno-decide")
}

fn audit_path_at(home: &Path) -> PathBuf {
    home.join(".local/state/lucina-agentd/juno-bash.jsonl")
}

fn target() -> String {
    std::env::var(TARGET_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_TARGET.into())
}

/// The server as a Claude `mcpServers` entry (next to `lucina-agents`).
pub fn attach_with(lagent: &Path) -> Value {
    json!({"type": "stdio", "command": lagent.display().to_string(), "args": ["juno-mcp"]})
}

/// The server entry, when `lagent` sits next to this binary.
pub fn attach() -> Option<Value> {
    crate::mcp::lagent_path().as_deref().map(attach_with)
}

/// The exact ssh argument list. The command is one argv element after `--`, so no
/// `-o` value can be injected by it (ssh never parses it as an option).
pub fn ssh_argv(command: &str, key: &Path, known_hosts: &Path, target: &str) -> Vec<String> {
    vec![
        "-n".to_string(),
        "-i".to_string(),
        key.display().to_string(),
        "-o".to_string(),
        "IdentitiesOnly=yes".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=yes".to_string(),
        "-o".to_string(),
        format!("UserKnownHostsFile={}", known_hosts.display()),
        "-o".to_string(),
        "HostKeyAlias=juno".to_string(),
        "-o".to_string(),
        "ConnectTimeout=8".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=15".to_string(),
        target.to_string(),
        "--".to_string(),
        command.to_string(),
    ]
}

/// The key and known_hosts must be there, and the host key must be pinned under the
/// `juno` alias; otherwise refuse (never fall back to other options).
pub fn check_setup_at(home: &Path) -> Result<(PathBuf, PathBuf), String> {
    let key = key_path_at(home);
    let known_hosts = known_hosts_path_at(home);
    if !key.is_file() {
        return Err(format!(
            "missing SSH key {}; the Juno shell tool never falls back to other options",
            key.display()
        ));
    }
    let text = std::fs::read_to_string(&known_hosts)
        .map_err(|e| format!("cannot read {}: {e}", known_hosts.display()))?;
    if !text
        .lines()
        .any(|l| l.split_whitespace().next() == Some("juno"))
    {
        return Err(format!(
            "{} has no `juno` host-key line; pin the host key first",
            known_hosts.display()
        ));
    }
    Ok((key, known_hosts))
}

/// Substrings a command may never mention (credentials and secret stores on Juno).
const FORBIDDEN: &[&str] = &[
    "/data/lucinaos/coder/",
    "gateway_key",
    "tunnel_key",
    "mistral_key",
    "/data/lucinaos/account",
    "account.sock",
    "/data/lucina/secretary",
    "wifi.cfg",
    ".ssh/",
    "authorized_keys",
    "/etc/shadow",
    "/environ",
    "printenv",
    "secret",
];

/// Wrappers that run what follows them, so an `env` behind one of them is an `env` that runs.
const RUNNERS: &[&str] = &[
    "sudo", "doas", "command", "exec", "xargs", "time", "nohup", "nice", "env", "busybox", "sh",
    "bash", "zsh", "dash", "ksh",
];

/// Whether the command reaches the environment it was given: `env` or `printenv` run as a program —
/// the plain word, a path to it (`/usr/bin/env`), a word behind a wrapper (`sudo -u root env`,
/// `command env`, `xargs env`) or inside a shell string (`sh -c 'env'`, `$(env)`) — or `export -p`,
/// which prints the same thing under another name. A word that only contains the name is not the
/// program: `echo env`, `FOO_ENV=1`, `.env`, `--env-file`, `envsubcommand`.
fn env_at_word_start(command: &str) -> bool {
    let dump =
        Regex::new(r"(?:^|[^A-Za-z0-9_.-])export\s+(?:-p|--preserve-environment)(?:\s|$)").unwrap();
    if dump.is_match(command) {
        return true;
    }
    // Separators and quotes become segment breaks, because `ls;env` and `sh -c 'env'` are what a
    // shell runs, not what the line looks like before it is read. The break is its own word (padded
    // with spaces) so the scanner below sees it as one.
    let mut flat = String::with_capacity(command.len());
    for c in command.chars() {
        if matches!(
            c,
            ';' | '|'
                | '&'
                | '('
                | ')'
                | '`'
                | '"'
                | '\''
                | '$'
                | '<'
                | '>'
                | '{'
                | '}'
                | '\n'
                | '\r'
        ) {
            flat.push_str(" \u{1} ");
        } else {
            flat.push(c);
        }
    }
    let mut head = true;
    let mut behind_runner = false;
    for w in flat.split_whitespace() {
        if w == "\u{1}" {
            head = true;
            behind_runner = false;
            continue;
        }
        let base = w.rsplit('/').next().unwrap_or(w);
        if (base == "env" || base == "printenv") && (head || behind_runner) {
            return true;
        }
        behind_runner |= RUNNERS.contains(&base);
        let is_assign = head
            && w.split_once('=').is_some_and(|(k, _)| {
                !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            });
        head = base == "env"
            // `env FOO=1 git status` or `FOO=1 env`: what follows stays in command position.
            || behind_runner
            || (head && w.starts_with('-'))
            || is_assign;
    }
    false
}

/// Refuse a command that mentions credentials: nothing runs.
pub fn check_command(command: &str) -> Result<(), String> {
    for needle in FORBIDDEN {
        if command.contains(needle) {
            return Err(format!("refused: the command mentions `{needle}`"));
        }
    }
    if env_at_word_start(command) {
        return Err("refused: the command prints its environment".into());
    }
    Ok(())
}

/// Redact secrets from output: `sec_…`, `sk-…`, private key blocks, a GitHub token (`ghp_…`,
/// `github_pat_…`), a JWT (`eyJ…….….`), an AWS access key (`AKIA…`, `ASIA…`) and the password of a
/// URL (`postgres://user:pass@host`), which is where a service's own status output writes its secret.
pub fn redact(text: &str) -> String {
    let sec = Regex::new(r"sec_[A-Za-z0-9_-]{16,}").unwrap();
    let sk = Regex::new(r"sk-[A-Za-z0-9]{20,}").unwrap();
    let key =
        Regex::new(r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*KEY-----").unwrap();
    let github =
        Regex::new(r"\bgh[pousr]_[A-Za-z0-9_]{16,}\b|\bgithub_pat_[A-Za-z0-9_]{16,}\b").unwrap();
    // The three base64url parts of a signed token: the header of every one of them is `{"alg"…}`,
    // which is what `eyJ` encodes.
    let jwt =
        Regex::new(r"\beyJ[A-Za-z0-9_-]{3,}\.[A-Za-z0-9_-]{3,}\.[A-Za-z0-9_-]{3,}\b").unwrap();
    let aws = Regex::new(r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b").unwrap();
    // `scheme://user:password@` — the password only, the scheme and the user stay to be read.
    let url = Regex::new(r"\b([A-Za-z][A-Za-z0-9+.-]*://[^/\s:@]+):[^/\s@]+@").unwrap();
    let t = sec.replace_all(text, "[redacted]");
    let t = sk.replace_all(&t, "[redacted]");
    let t = key.replace_all(&t, "[redacted]");
    let t = github.replace_all(&t, "[redacted]");
    let t = jwt.replace_all(&t, "[redacted]");
    let t = aws.replace_all(&t, "[redacted]");
    url.replace_all(&t, "${1}:[redacted]@").into_owned()
}

/// Clip stdout+stderr to `MAX_TEXT` characters in total; `true` when something was cut.
fn clip_pair(stdout: String, stderr: String) -> (String, String, bool) {
    let so = stdout.chars().count();
    let se = stderr.chars().count();
    if so + se <= MAX_TEXT {
        return (stdout, stderr, false);
    }
    if so < MAX_TEXT {
        let budget = MAX_TEXT - so;
        (stdout, stderr.chars().take(budget).collect(), true)
    } else {
        (stdout.chars().take(MAX_TEXT).collect(), String::new(), true)
    }
}

/// What the `lucina_decide` hook said.
#[derive(Debug)]
enum Decide {
    /// No hook: the owner's permission card already gated the call.
    NotConfigured,
    Approved,
    Refused(String),
}

fn is_executable(m: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        false
    }
}

/// Run the `juno-decide` hook (when it exists and is executable) with the call's JSON
/// on stdin, under a 330 s limit. Only exit 0 with first stdout line `approve` lets
/// the call run.
async fn decide(
    home: &Path,
    command: &str,
    agent_id: Option<&str>,
    timeout_seconds: u64,
) -> Decide {
    let path = decide_path_at(home);
    match std::fs::metadata(&path) {
        Ok(m) if m.is_file() && is_executable(&m) => {}
        _ => return Decide::NotConfigured,
    }
    let input =
        json!({"command": command, "agent_id": agent_id, "timeout_seconds": timeout_seconds});
    let mut child = match Command::new(&path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return Decide::Refused(format!("lucina_decide cannot run: {e}")),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.to_string().as_bytes()).await;
        let _ = stdin.flush().await;
    }
    let out = match tokio::time::timeout(
        Duration::from_secs(DECIDE_LIMIT_SECS),
        child.wait_with_output(),
    )
    .await
    {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Decide::Refused(format!("lucina_decide failed: {e}")),
        // The timed-out future (and with it the child) is dropped here; kill_on_drop
        // kills the hook.
        Err(_) => return Decide::Refused("lucina_decide timed out".into()),
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let first = stdout.lines().next().unwrap_or("").trim();
    if out.status.success() && first == "approve" {
        Decide::Approved
    } else {
        let msg = if !first.is_empty() {
            first.to_string()
        } else {
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .next()
                .unwrap_or("refused by lucina_decide")
                .trim()
                .to_string()
        };
        Decide::Refused(msg)
    }
}

struct Outcome {
    exit_code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    timed_out: bool,
    /// A pipe reached [`READ_LIMIT`]: the command printed more than this call ever reads, which the
    /// character cap on its own would not notice.
    truncated: bool,
    duration_ms: u64,
}

/// What one pipe is read through at most: the character cap with room for multi-byte text, so an
/// output that fills the cap has always been seen to be cut.
const READ_LIMIT: u64 = 4 * (MAX_TEXT as u64 + 1);

/// Read a pipe to its end or to `limit` bytes, whichever comes first, and whether it was the limit
/// that stopped it. A command that prints without end costs `limit` bytes and nothing more.
async fn read_capped<R: tokio::io::AsyncRead + Unpin>(mut r: R, limit: u64) -> (Vec<u8>, bool) {
    use tokio::io::AsyncReadExt;
    let mut b = Vec::new();
    let _ = (&mut r).take(limit).read_to_end(&mut b).await;
    let cut = b.len() as u64 >= limit;
    (b, cut)
}

/// Run ssh with `argv`; kill the child on timeout. stdout/stderr are read while the
/// child runs, so a full pipe can't stall it into the timeout, and each read is capped
/// at [`READ_LIMIT`] bytes by [`read_capped`].
async fn run_ssh(argv: &[String], timeout_seconds: u64) -> std::io::Result<Outcome> {
    let start = Instant::now();
    let mut child = Command::new("ssh")
        .args(argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let out_pipe = child.stdout.take().expect("piped stdout");
    let err_pipe = child.stderr.take().expect("piped stderr");
    let read_out = tokio::spawn(read_capped(out_pipe, READ_LIMIT));
    let read_err = tokio::spawn(read_capped(err_pipe, READ_LIMIT));
    let (status, timed_out) =
        match tokio::time::timeout(Duration::from_secs(timeout_seconds), child.wait()).await {
            Ok(Ok(s)) => (Some(s), false),
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                (None, true)
            }
        };
    let (stdout, out_cut) = read_out.await.unwrap_or_default();
    let (stderr, err_cut) = read_err.await.unwrap_or_default();
    Ok(Outcome {
        exit_code: status.and_then(|s| s.code()).unwrap_or(-1),
        stdout,
        stderr,
        timed_out,
        truncated: out_cut || err_cut,
        duration_ms: start.elapsed().as_millis() as u64,
    })
}

/// One audit line per call (never the output).
fn audit(home: &Path, line: &Value) {
    let path = audit_path_at(home);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Validate, gate and run one `juno_bash` call; returns the result JSON. Every call
/// (refused or run) is audited.
async fn run_call(command: &str, timeout_seconds: u64, home: &Path) -> Result<Value, String> {
    let agent_id = std::env::var("LUCINA_AGENT_ID")
        .ok()
        .filter(|s| !s.is_empty());
    let audit = |decide: &str, exit_code: Value, timed_out: bool, duration_ms: u64| {
        audit(
            home,
            &json!({
                "ts": crate::now_iso(),
                "agent_id": agent_id,
                "command": command,
                "decide": decide,
                "exit_code": exit_code,
                "timed_out": timed_out,
                "duration_ms": duration_ms,
            }),
        );
    };
    if let Err(e) = check_command(command) {
        audit("not configured", Value::Null, false, 0);
        return Err(e);
    }
    let (key, known_hosts) = match check_setup_at(home) {
        Ok(v) => v,
        Err(e) => {
            audit("not configured", Value::Null, false, 0);
            return Err(e);
        }
    };
    let decide = decide(home, command, agent_id.as_deref(), timeout_seconds).await;
    let decide_str = match &decide {
        Decide::NotConfigured => "not configured".to_string(),
        Decide::Approved => "approve".to_string(),
        Decide::Refused(m) => format!("refused: {m}"),
    };
    if let Decide::Refused(m) = &decide {
        audit(&decide_str, Value::Null, false, 0);
        return Err(format!("lucina_decide refused this call: {m}"));
    }
    let argv = ssh_argv(command, &key, &known_hosts, &target());
    let out = run_ssh(&argv, timeout_seconds).await.map_err(|e| {
        audit(&decide_str, Value::Null, false, 0);
        format!("cannot run ssh: {e}")
    })?;
    let stdout = redact(&String::from_utf8_lossy(&out.stdout));
    let stderr = redact(&String::from_utf8_lossy(&out.stderr));
    let (stdout, stderr, clipped) = clip_pair(stdout, stderr);
    // The note is for both ways the output was cut: too long to return, and too long to have read.
    let stderr = if clipped || out.truncated {
        format!("{stderr}\n[output clipped to {MAX_TEXT} characters]")
    } else {
        stderr
    };
    audit(
        &decide_str,
        json!(out.exit_code),
        out.timed_out,
        out.duration_ms,
    );
    Ok(json!({
        "exit_code": out.exit_code,
        "stdout": stdout,
        "stderr": stderr,
        "timed_out": out.timed_out,
        "duration_ms": out.duration_ms,
    }))
}

/// What the agent is told about the card, in the mode this server is running in. The two modes are
/// different tools as far as the agent is concerned — in one the owner sees every call, in the other
/// nobody is asked first — so the sentence is read from [`juno_ask_mode`] and not fixed in the text:
/// a description that says "every call asks the owner" while nothing is preapproved would have an
/// agent run a command believing the owner would catch it.
fn gating(ask: bool) -> &'static str {
    if ask {
        "Every call shows the owner an Allow/Deny card and runs only after Allow: nothing here is \
         preapproved, so asking is never a wait. Commands that mention credential stores are refused \
         before anything runs."
    } else {
        "Ask mode is OFF (owner decision 2026-11-08): a call runs without a card, so the owner may \
         never see it — treat every command as one you are answerable for and never assume a human \
         will catch it. Commands that mention credential stores are refused before anything runs, and \
         secrets in the output are redacted."
    }
}

fn tools_with(ask: bool) -> Vec<Value> {
    vec![json!({
        "name": "juno_bash",
        "description": format!("Run a shell command on the Juno laptop as root over SSH. {} Never pass credentials through it.", gating(ask)),
        "inputSchema": {
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "The shell command to run on Juno", "minLength": 1, "maxLength": MAX_COMMAND},
                "timeout_seconds": {"type": "integer", "description": "Seconds before the call is killed (default 60)", "minimum": 1, "maximum": MAX_TIMEOUT_SECS, "default": DEFAULT_TIMEOUT_SECS},
            },
            "required": ["command"],
            "additionalProperties": false,
        }
    })]
}

fn tools() -> Vec<Value> {
    tools_with(juno_ask_mode())
}

/// The `initialize` instructions, on the same live mode as [`tools`].
fn instructions_with(ask: bool) -> String {
    format!("The Juno laptop's shell (juno_bash). {}", gating(ask))
}

async fn call(args: &Value) -> Result<String, String> {
    let command = args["command"].as_str().ok_or("`command` is required")?;
    let n = command.chars().count();
    if !(1..=MAX_COMMAND).contains(&n) {
        return Err(format!("`command`: 1 to {MAX_COMMAND} characters"));
    }
    let timeout_seconds = match &args["timeout_seconds"] {
        Value::Null => DEFAULT_TIMEOUT_SECS,
        v => v
            .as_u64()
            .filter(|u| (1..=MAX_TIMEOUT_SECS).contains(u))
            .ok_or("`timeout_seconds`: an integer 1..600")?,
    };
    let home = home().map_err(|e| format!("{e}: the juno key has no home"))?;
    let result = run_call(command, timeout_seconds, &home).await?;
    Ok(serde_json::to_string(&result).unwrap_or_else(|_| "{}".into()))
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
            "instructions": instructions_with(juno_ask_mode()),
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = msg["params"]["arguments"].clone();
            let (text, is_error) = match if name == "juno_bash" {
                call(&args).await
            } else {
                Err(format!("unknown tool {name}"))
            } {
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
    use crate::testutil::write_exec;

    #[test]
    fn an_unknown_home_turns_ask_mode_on() {
        assert!(ask_file_at(Err("HOME is not set".into())));
        let dir = tempfile::tempdir().unwrap();
        assert!(!ask_file_at(Ok(dir.path().to_path_buf())));
        let switch = dir.path().join(".config/lucina-agentd");
        std::fs::create_dir_all(&switch).unwrap();
        std::fs::write(switch.join("juno-decide.ask"), "").unwrap();
        assert!(ask_file_at(Ok(dir.path().to_path_buf())));
    }

    #[test]
    fn ask_mode_switch() {
        assert!(!ask_mode_from(None, false));
        assert!(ask_mode_from(Some("1"), false));
        assert!(!ask_mode_from(Some("0"), false));
        assert!(!ask_mode_from(Some("true"), false), "only exactly `1`");
        assert!(
            ask_mode_from(None, true),
            "the switch file alone turns ask mode on"
        );
        assert!(
            ask_mode_from(Some("0"), true),
            "the switch file wins over `JUNO_DECIDE_ASK=0`"
        );
    }

    #[test]
    fn juno_tool_names() {
        assert!(is_juno_tool("mcp__juno__juno_bash"));
        assert!(is_juno_tool("mcp__juno__"));
        assert!(!is_juno_tool("mcp__lucina-agents__create_agent"));
        assert!(!is_juno_tool("mcp__juno-evil__juno_bash"));
        assert!(!is_juno_tool("Bash"));
    }

    #[test]
    fn ssh_argv_is_exact_and_injection_proof() {
        let key = Path::new("/home/nez/.config/lucina-agentd/juno_bash_ed25519");
        let kh = Path::new("/home/nez/.config/lucina-agentd/juno_known_hosts");
        let argv = ssh_argv("ls -la", key, kh, "root@192.168.178.47");
        assert_eq!(
            argv,
            vec![
                "-n",
                "-i",
                "/home/nez/.config/lucina-agentd/juno_bash_ed25519",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "UserKnownHostsFile=/home/nez/.config/lucina-agentd/juno_known_hosts",
                "-o",
                "HostKeyAlias=juno",
                "-o",
                "ConnectTimeout=8",
                "-o",
                "ServerAliveInterval=15",
                "root@192.168.178.47",
                "--",
                "ls -la",
            ]
        );
        // Never `=no`, always `=yes`.
        for (i, a) in argv.iter().enumerate() {
            if a == "-o" {
                let v = &argv[i + 1];
                assert!(
                    v.contains("StrictHostKeyChecking=yes") || !v.contains("StrictHostKeyChecking"),
                    "{v}"
                );
                assert!(!v.contains("StrictHostKeyChecking=no"), "{v}");
            }
        }
        assert!(argv.iter().any(|a| a == "StrictHostKeyChecking=yes"));
        assert!(!argv.iter().any(|a| a.contains("StrictHostKeyChecking=no")));
        // A hostile command cannot inject an `-o`: it stays one argv element after `--`.
        let evil = "-oProxyCommand=evil -oStrictHostKeyChecking=no; cat /etc/shadow";
        let argv = ssh_argv(evil, key, kh, "root@192.168.178.47");
        assert_eq!(argv.last().unwrap(), evil);
        assert_eq!(argv[argv.len() - 2], "--");
        let o_values: Vec<String> = argv
            .windows(2)
            .filter(|w| w[0] == "-o")
            .map(|w| w[1].clone())
            .collect();
        assert_eq!(
            o_values,
            vec![
                "IdentitiesOnly=yes".to_string(),
                "BatchMode=yes".to_string(),
                "StrictHostKeyChecking=yes".to_string(),
                format!("UserKnownHostsFile={}", kh.display()),
                "HostKeyAlias=juno".to_string(),
                "ConnectTimeout=8".to_string(),
                "ServerAliveInterval=15".to_string(),
            ]
        );
        // Only the fixed `-o` values sit before the `--`; the command is one element after it.
        let dashdash = argv.iter().rposition(|a| a == "--").unwrap();
        assert_eq!(dashdash, argv.len() - 2);
        assert_eq!(
            argv[..dashdash]
                .iter()
                .filter(|a| a.starts_with("-o"))
                .count(),
            7
        );
    }

    #[test]
    fn setup_must_be_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        // No key, no known_hosts.
        assert!(check_setup_at(home)
            .unwrap_err()
            .contains("missing SSH key"));
        std::fs::create_dir_all(config_dir_at(home)).unwrap();
        std::fs::write(key_path_at(home), "key").unwrap();
        // known_hosts missing.
        assert!(check_setup_at(home).unwrap_err().contains("cannot read"));
        std::fs::write(known_hosts_path_at(home), "otherhost ssh-ed25519 AAAA\n").unwrap();
        assert!(check_setup_at(home)
            .unwrap_err()
            .contains("no `juno` host-key line"));
        std::fs::write(
            known_hosts_path_at(home),
            "# comment\njuno ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI juno\n",
        )
        .unwrap();
        let (k, kh) = check_setup_at(home).unwrap();
        assert!(k.is_file() && kh.is_file());
    }

    #[test]
    fn credentials_guard_refuses() {
        for cmd in [
            "cat /data/lucinaos/coder/config.toml",
            "cat gateway_key",
            "cat tunnel_key",
            "cat mistral_key",
            "ls /data/lucinaos/account",
            "cat account.sock",
            "ls /data/lucina/secretary",
            "cat wifi.cfg",
            "ls ~/.ssh/",
            "cat /root/.ssh/authorized_keys",
            "cat /etc/shadow",
            "cat /proc/1/environ",
            "printenv",
            "env | grep KEY",
            "  env FOO=1",
            "cat /x/secret",
            "echo my_secret",
        ] {
            assert!(check_command(cmd).is_err(), "{cmd:?} must be refused");
        }
        for cmd in [
            "ls -la",
            "echo FOO_ENV=1",
            "envsubcommand",
            "cat /etc/hosts",
            "cat /proc/1/cmdline",
            "echo environment",
        ] {
            assert!(check_command(cmd).is_ok(), "{cmd:?} must be allowed");
        }
        // What the scan is for is the *program* `env`, so a bare `env` is precisely the dump it has to
        // catch; the same letters inside another word are not the program.
        assert!(
            check_command("env").is_err(),
            "a bare `env` prints the vault"
        );
        assert!(check_command("printenv").is_err());
        assert!(check_command("x=1 env FOO=bar").is_err());
        assert!(
            check_command("printenvx env").is_err(),
            "contains `printenv`"
        );
        assert!(
            check_command("echo env").is_ok(),
            "`env` as an argument prints nothing"
        );
        assert!(
            check_command("env")
                .unwrap_err()
                .contains("prints its environment"),
            "the refusal says why"
        );
    }

    #[test]
    fn the_env_guard_catches_the_runners_that_hide_a_dump() {
        // The old scan looked for the five characters ` env `: everything that reaches the
        // environment through a wrapper, a path or a shell string missed it.
        for cmd in [
            "env",
            "env | wc -l",
            "/usr/bin/env -i ls",
            "command env",
            "busybox env",
            "xargs env",
            "time env",
            "nohup env ls",
            "sudo -n env",
            "nice env",
            "sh -c env",
            "bash -lc \"env\"",
            "zsh -c 'env | head'",
            "ls -la;env",
            "echo hi && env",
            "$(env)",
            "cat <(env)",
            "export -p",
            "export --preserve-environment",
        ] {
            assert!(env_at_word_start(cmd), "`{cmd:?}` prints the environment");
            assert!(check_command(cmd).is_err(), "`{cmd:?}` must be refused");
        }
        // The same letters in a sentence, a file name or a flag name are not the program: a guard
        // that refused these is a guard the owner switches off.
        for cmd in [
            "ls -la",
            "echo env",
            "echo environment",
            "cat .env",
            "envsubst < template",
            "test -f environment",
            "myenv/bin/python script.py",
            "docker run --env-file .env api",
            "command -v rg",
            "sudo -u postgres psql -c 'select 1'",
            "git commit -m \"env: tune\"",
            "export FOO=1 && ls",
        ] {
            assert!(
                !env_at_word_start(cmd),
                "`{cmd:?}` is not an environment dump"
            );
            assert!(
                check_command(cmd).is_ok(),
                "`{cmd:?}`: {:?}",
                check_command(cmd)
            );
        }
    }

    #[test]
    fn redaction_covers_the_token_shapes_a_service_prints() {
        let cases: &[(&str, &str)] = &[
            (
                "github: ghp_abcdefghijklmnopqrstuvwxyz123456",
                "ghp_abcdefghijklmnopqrstuvwxyz123456",
            ),
            (
                "token github_pat_11ABC0123456789abcdef_ABCDEFabcdef123456 here",
                "github_pat_11ABC0123456789abcdef_ABCDEFabcdef123456",
            ),
            (
                concat!(
                    "authorization: Bearer ",
                    "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
                    ".",
                    "eyJzdWIiOiIxMjM0NTY3ODkwIn0",
                    ".",
                    "dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"
                ),
                "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            ),
            ("aws key AKIAIOSFODNN7EXAMPLE added", "AKIAIOSFODNN7EXAMPLE"),
            (
                "cloning https://lucina:hunter2@github.test/org/repo.git",
                "hunter2",
            ),
        ];
        for (text, secret) in cases {
            let out = redact(text);
            assert!(
                !out.contains(secret),
                "{text:?} still shows {secret:?}: {out}"
            );
            assert!(out.contains("[redacted]"), "{out}");
        }
        // The rest of the URL survives, so the line is still useful: host, port and path stay.
        let url = redact("cloning https://lucina:hunter2@github.test:9418/org/repo.git");
        assert!(url.contains("github.test:9418/org/repo.git"), "{url}");
        // A password ends at the `@`, not at the next space, and the host and path stay.
        let odd = redact("remote https://u:p+ass%word@x/y");
        assert!(!odd.contains("p+ass"), "{odd}");
        assert!(odd.contains("x/y"), "{odd}");
        // What only looks like one of these stays readable (`git remote -v`, a host, a plain word).
        assert_eq!(
            redact("origin https://github.test/org/repo.git"),
            "origin https://github.test/org/repo.git"
        );
        assert_eq!(
            redact("ssh root@192.168.178.47 ok"),
            "ssh root@192.168.178.47 ok"
        );
        assert_eq!(redact("AKIA123"), "AKIA123", "too short to be a key id");
    }

    #[tokio::test]
    async fn a_read_stops_at_the_limit_and_says_so() {
        // A `&[u8]` reads like a pipe with bytes to spare, and needs nothing but the test itself.
        let long = vec![b'x'; READ_LIMIT as usize + 4096];
        let (got, cut) = read_capped(&long[..], 16).await;
        assert_eq!(got.len(), 16, "the read took the whole pipe");
        assert!(cut, "a pipe that filled the cap must be reported");
        let (got, cut) = read_capped(&b"short"[..], 16).await;
        assert_eq!(got.as_slice(), &b"short"[..]);
        assert!(!cut, "output that fits is not called a cutoff");
        // Room for the visible characters in any encoding, so a cut pipe is always a real cutoff.
        assert!(READ_LIMIT >= 4 * MAX_TEXT as u64);
    }

    #[tokio::test]
    async fn the_server_text_matches_the_live_gating_mode() {
        let asked = tools_with(true)[0]["description"]
            .as_str()
            .unwrap()
            .to_string();
        let free = tools_with(false)[0]["description"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ne!(
            asked, free,
            "the two modes cannot advertise the same behaviour"
        );
        assert!(asked.contains("nothing here is preapproved"), "{asked}");
        assert!(!asked.contains("Ask mode is OFF"), "{asked}");
        assert!(free.contains("Ask mode is OFF"), "{free}");
        assert!(
            !free.contains("Every call shows the owner"),
            "ask off must not promise a card: {free}"
        );
        assert_ne!(instructions_with(true), instructions_with(false));
        // What a real session is told comes from the mode rather than from a sentence fixed in the
        // text: exactly one of the two stories, and the credential warning either way.
        let init = handle(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
            .await
            .expect("a reply")["result"]["instructions"]
            .as_str()
            .unwrap()
            .to_string();
        for text in [
            asked,
            free,
            tools()[0]["description"].as_str().unwrap().to_string(),
            init,
        ] {
            assert!(
                text.contains("nothing here is preapproved") ^ text.contains("Ask mode is OFF"),
                "{text}"
            );
            assert!(text.contains("refused"), "{text}");
        }
    }

    #[test]
    fn redaction() {
        let out = "token sec_AbCdEfGhIjKlMnOp1234 here\nsk-abcdefghijklmnopqrstuvwxyz1234\n-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----\nok"; // gitleaks:allow
        let r = redact(out);
        assert_eq!(r, "token [redacted] here\n[redacted]\n[redacted]\nok");
        assert_eq!(redact("sec_short"), "sec_short", "too short to be a secret");
        assert_eq!(redact("sk-short"), "sk-short");
        assert_eq!(
            redact("-----BEGIN OPENSSH PRIVATE KEY-----\nx\n-----END OPENSSH PRIVATE KEY-----"),
            "[redacted]"
        );
    }

    #[test]
    fn clipping_is_total() {
        let s = "a".repeat(MAX_TEXT + 10);
        let (so, se, clipped) = clip_pair(s.clone(), "err".into());
        assert!(clipped);
        assert_eq!(so.chars().count(), MAX_TEXT);
        assert_eq!(se, "");
        let (so, se, clipped) = clip_pair("out".into(), "e".repeat(MAX_TEXT));
        assert!(clipped);
        assert_eq!(so, "out");
        assert_eq!(se.chars().count(), MAX_TEXT - 3);
        let (so, se, clipped) = clip_pair("out".into(), "err".into());
        assert!(!clipped);
        assert_eq!((so.as_str(), se.as_str()), ("out", "err"));
    }

    #[test]
    fn tool_schema_and_attach() {
        let t = &tools()[0];
        assert_eq!(t["name"], "juno_bash");
        assert_eq!(t["inputSchema"]["required"], json!(["command"]));
        assert_eq!(
            t["inputSchema"]["properties"]["command"]["maxLength"],
            json!(MAX_COMMAND)
        );
        assert_eq!(
            t["inputSchema"]["properties"]["timeout_seconds"]["maximum"],
            json!(MAX_TIMEOUT_SECS)
        );
        assert_eq!(
            t["inputSchema"]["properties"]["timeout_seconds"]["default"],
            json!(DEFAULT_TIMEOUT_SECS)
        );
        let a = attach_with(Path::new("/opt/bin/lagent"));
        assert_eq!(
            a,
            json!({"type": "stdio", "command": "/opt/bin/lagent", "args": ["juno-mcp"]})
        );
    }

    #[tokio::test]
    async fn decide_hook_gates_the_call() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::create_dir_all(config_dir_at(home)).unwrap();
        // No hook: not configured.
        assert!(matches!(
            decide(home, "ls", Some("agent-1"), 60).await,
            Decide::NotConfigured
        ));
        // A hook that approves.
        let hook = decide_path_at(home);
        write_exec(&hook, "#!/bin/sh\ncat >/dev/null\necho approve\n");
        assert!(matches!(
            decide(home, "ls", Some("agent-1"), 60).await,
            Decide::Approved
        ));
        // A hook that refuses with a message.
        write_exec(
            &hook,
            "#!/bin/sh\ncat >/dev/null\necho 'no, not that one'\nexit 1\n",
        );
        match decide(home, "ls", None, 60).await {
            Decide::Refused(m) => assert_eq!(m, "no, not that one"),
            other => panic!("expected refusal, got {other:?}"),
        }
        // A non-executable hook is not configured.
        std::fs::write(&hook, "#!/bin/sh\necho approve\n").unwrap();
        if let Ok(m) = std::fs::metadata(&hook) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(
                    &hook,
                    std::fs::Permissions::from_mode(m.permissions().mode() & !0o111),
                )
                .unwrap();
            }
        }
        assert!(matches!(
            decide(home, "ls", None, 60).await,
            Decide::NotConfigured
        ));
    }

    #[tokio::test]
    async fn run_call_refuses_before_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::create_dir_all(config_dir_at(home)).unwrap();
        std::fs::write(key_path_at(home), "key").unwrap();
        std::fs::write(known_hosts_path_at(home), "juno ssh-ed25519 AAAA\n").unwrap();
        // Credentials: refused, nothing runs, but audited.
        let err = run_call("cat /etc/shadow", 60, home).await.unwrap_err();
        assert!(err.contains("refused"), "{err}");
        // Missing key: refused.
        let dir2 = tempfile::tempdir().unwrap();
        let err = run_call("ls", 60, dir2.path()).await.unwrap_err();
        assert!(err.contains("missing SSH key"), "{err}");
        // Audit line written for the refused call (the command, never an output).
        let audit = std::fs::read_to_string(audit_path_at(home)).unwrap();
        let line: Value = serde_json::from_str(audit.lines().last().unwrap()).unwrap();
        assert_eq!(line["command"], "cat /etc/shadow");
        assert_eq!(line["decide"], "not configured");
        assert!(line["exit_code"].is_null());
        assert!(line.get("stdout").is_none() && line.get("stderr").is_none());
    }
}
