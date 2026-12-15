//! The direct browser: Lucinet on Lucina's PC (`tetris`), spoken to over its
//! own `lucina-ax` control socket instead of through the Cua Spaces daemon.
//!
//! Driving Lucinet through [`crate::Sandbox`] costs a `space_bash` / `call_tool`
//! round-trip per step; Lucinet already answers structured requests itself, one
//! JSON object per line on `/run/lucina/ax/<pid>.sock` (or, over a tunnel, on a
//! TCP port, or through `lucinet-ctl --json` on her PC). This module is that
//! transport: one line out, one line back, and nothing else.
//!
//! Where Lucinet is comes from the environment ([`BrowserEndpoint`]):
//! `LUCINA_BROWSER_SOCKET`, `LUCINA_BROWSER_ADDR`, `LUCINA_BROWSER_SSH`, or a
//! socket found locally. Nothing here runs a host command: the only process is
//! `ssh` on the SSH route, and its remote command is one single-quoted argument,
//! so no text from a caller can inject a shell token.
//!
//! A [`BrowserRequest`] is checked before anything is sent
//! ([`BrowserRequest::validate`]), and every mutating action goes through
//! [`crate::control`] first, so the owner's live-view takeover is always
//! respected; looking (`status`, `tree`, `screenshot`, …) stays allowed while he
//! drives.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixStream};
use tokio::process::Command;
use tokio::time::timeout;

use crate::control::{control, SandboxId};
use crate::Error;

/// Where Lucinet keeps its per-process control sockets on her PC.
pub const AX_DIR: &str = "/run/lucina/ax";
/// The controller on her PC, used on the SSH route.
pub const LUCINET_CTL: &str = "/usr/local/bin/lucinet-ctl";
/// The ssh user of her PC when `LUCINA_BROWSER_SSH_USER` names none.
pub const DEFAULT_SSH_USER: &str = "tetris";
/// `timeout_ms` of a request that does not say.
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
/// The longest one browser call waits.
pub const MAX_TIMEOUT_MS: u64 = 60_000;
/// Added to a request's own timeout: connecting, and `ssh` logging in.
const MARGIN: Duration = Duration::from_secs(10);
/// The keys `press` may send: nothing else reaches the page as a shortcut.
const KEYS: [&str; 9] = [
    "Enter",
    "Escape",
    "Tab",
    "Backspace",
    "ArrowUp",
    "ArrowDown",
    "ArrowLeft",
    "ArrowRight",
    "Space",
];
/// Why nothing was sent when no endpoint is configured.
const NO_ENDPOINT: &str = "no Lucinet endpoint: set LUCINA_BROWSER_SOCKET, LUCINA_BROWSER_ADDR or LUCINA_BROWSER_SSH";

/// Where Lucinet is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserEndpoint {
    /// `LUCINA_BROWSER_SOCKET`: a unix domain socket speaking `lucina-ax`.
    Socket(PathBuf),
    /// `LUCINA_BROWSER_ADDR`: a TCP `host:port` speaking `lucina-ax`.
    Addr(String),
    /// `LUCINA_BROWSER_SSH`: her PC, driven by `lucinet-ctl --json` over ssh.
    Ssh { host: String, user: String },
    /// Nothing named and no socket found.
    Missing(String),
}

impl BrowserEndpoint {
    /// What this process was configured with.
    pub fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// From any lookup of variable names: the environment's, or a test's. A
    /// variable that is unset, empty or whitespace counts as unset. In order:
    /// `LUCINA_BROWSER_SOCKET`, `LUCINA_BROWSER_ADDR`, `LUCINA_BROWSER_SSH`,
    /// then a socket found locally.
    pub fn from_lookup(look: impl Fn(&str) -> Option<String>) -> Self {
        let env = |k: &str| {
            look(k)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        if let Some(path) = env("LUCINA_BROWSER_SOCKET") {
            return Self::Socket(PathBuf::from(path));
        }
        if let Some(addr) = env("LUCINA_BROWSER_ADDR") {
            return Self::Addr(addr);
        }
        if let Some(host) = env("LUCINA_BROWSER_SSH") {
            let user =
                env("LUCINA_BROWSER_SSH_USER").unwrap_or_else(|| DEFAULT_SSH_USER.to_owned());
            return Self::Ssh { host, user };
        }
        match local_socket(&env) {
            Some(path) => Self::Socket(path),
            None => Self::Missing(NO_ENDPOINT.to_owned()),
        }
    }
}

/// The socket to use when nothing is named: the first [`found`] candidate that
/// exists.
fn local_socket(look: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    found(look, Path::new(AX_DIR))
}

/// The sockets to try when nothing is named, in order: `$LUCINANET_AX`, the
/// newest `*.sock` of `dir`, then `$HOME/.local/share/lucinanet/ax.sock`.
fn candidates_in(look: &impl Fn(&str) -> Option<String>, dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = look("LUCINANET_AX") {
        out.push(PathBuf::from(p));
    }
    out.extend(newest_sockets(dir));
    if let Some(home) = look("HOME") {
        out.push(PathBuf::from(home).join(".local/share/lucinanet/ax.sock"));
    }
    out
}

/// The first candidate that exists.
fn found(look: &impl Fn(&str) -> Option<String>, dir: &Path) -> Option<PathBuf> {
    candidates_in(look, dir).into_iter().find(|p| p.exists())
}

/// The `*.sock` of a directory, newest first (Lucinet names its socket by pid,
/// so the newest one is the running browser).
fn newest_sockets(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .map(|e| (e.path(), e.metadata().ok()))
        .filter(|(p, _)| p.extension().is_some_and(|x| x == "sock"))
        .map(|(p, m)| {
            let at = m.and_then(|m| m.modified().ok());
            (at.unwrap_or(SystemTime::UNIX_EPOCH), p)
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, p)| p).collect()
}

/// What Lucinet can be asked. The read-only actions come first: they are the
/// ones allowed while the owner drives her PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BrowserAction {
    /// Whether Lucinet is up, which page is open and how many tabs there are.
    Status,
    /// The page's accessibility tree: the nodes `act` takes a `node_id` from.
    Tree,
    /// The nodes of the page matching `query` (optionally of one `role`).
    Find,
    /// The open tabs, with the `tab_id` the other tab actions take.
    TabsList,
    /// A screenshot of the page.
    Screenshot,
    /// The page console's last messages.
    Console,
    /// One node, or the pixels at `x`, `y`: its box, its text, its overlays.
    Inspect,
    /// Load `url`.
    Navigate,
    /// Back in the page's history.
    Back,
    /// Forward in the page's history.
    Forward,
    /// Reload the page.
    Reload,
    /// Wait for `wait_for` (and optionally `text`) to be on the page.
    Wait,
    /// Do `node_action` on the node `node_id` (`value` when it takes one).
    Act,
    /// Open a tab, optionally at `url`.
    TabsNew,
    /// Switch to the tab `tab_id`.
    TabsSwitch,
    /// Close the tab `tab_id`.
    TabsClose,
    /// Send one key (`Enter`, `Escape`, `Tab`, `Backspace`, an arrow, `Space`).
    Press,
    /// Click the pixels `x`, `y`.
    ClickAt,
    /// Run `expr` in the page and return its value.
    Eval,
}

impl BrowserAction {
    /// The name on the wire and in the log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Tree => "tree",
            Self::Find => "find",
            Self::TabsList => "tabs_list",
            Self::Screenshot => "screenshot",
            Self::Console => "console",
            Self::Inspect => "inspect",
            Self::Navigate => "navigate",
            Self::Back => "back",
            Self::Forward => "forward",
            Self::Reload => "reload",
            Self::Wait => "wait",
            Self::Act => "act",
            Self::TabsNew => "tabs_new",
            Self::TabsSwitch => "tabs_switch",
            Self::TabsClose => "tabs_close",
            Self::Press => "press",
            Self::ClickAt => "click_at",
            Self::Eval => "eval",
        }
    }
}

/// One request to Lucinet: the action, and only the fields that action reads.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BrowserRequest {
    /// What to do on her PC.
    pub action: BrowserAction,
    /// `navigate`: the page address, `http://` or `https://`. `tabs_new`: where the new tab starts.
    #[serde(default)]
    pub url: Option<String>,
    /// `find`: the words to look for in names and labels.
    #[serde(default)]
    pub query: Option<String>,
    /// `find`: only nodes of this role (button, link, textbox, …).
    #[serde(default)]
    pub role: Option<String>,
    /// `find` (1..=256) and `console` (1..=100): how many results to get.
    #[serde(default)]
    pub limit: Option<u32>,
    /// `inspect` and `click_at`: a pixel of the page.
    #[serde(default)]
    pub x: Option<i64>,
    /// `inspect` and `click_at`: a pixel of the page.
    #[serde(default)]
    pub y: Option<i64>,
    /// `inspect`: a CSS selector instead of a pixel.
    #[serde(default)]
    pub selector: Option<String>,
    /// `inspect`: also report what is drawn over that point.
    #[serde(default)]
    pub overlays: Option<bool>,
    /// `navigate`, `back`, `forward`, `reload`, `wait`: wait for this node or selector.
    #[serde(default)]
    pub wait_for: Option<String>,
    /// `navigate`, `back`, `forward`, `reload`, `wait`: wait until this text is on the page.
    #[serde(default)]
    pub text: Option<String>,
    /// How long Lucinet may take, in milliseconds (1..=60000, default 10000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// `act`: the node from `tree` or `find`.
    #[serde(default)]
    pub node_id: Option<String>,
    /// `act`: what to do with that node (click, type, focus, …).
    #[serde(default)]
    pub node_action: Option<String>,
    /// `act`: the text `node_action` types or selects.
    #[serde(default)]
    pub value: Option<String>,
    /// `tabs_switch` and `tabs_close`: the tab from `tabs_list`.
    #[serde(default)]
    pub tab_id: Option<String>,
    /// `press`: the key to send.
    #[serde(default)]
    pub key: Option<String>,
    /// `eval`: the JavaScript expression to run in the page.
    #[serde(default)]
    pub expr: Option<String>,
}

impl BrowserRequest {
    /// `timeout_ms`, clamped to 1..=60000 ([`DEFAULT_TIMEOUT_MS`] when unset).
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(1, MAX_TIMEOUT_MS)
    }

    /// Does this action change the page? A mutating action waits for the
    /// owner's live-view takeover; a read-only one never does.
    pub fn is_mutating(&self) -> bool {
        matches!(
            self.action,
            BrowserAction::Navigate
                | BrowserAction::Back
                | BrowserAction::Forward
                | BrowserAction::Reload
                | BrowserAction::Wait
                | BrowserAction::Act
                | BrowserAction::TabsNew
                | BrowserAction::TabsSwitch
                | BrowserAction::TabsClose
                | BrowserAction::Press
                | BrowserAction::ClickAt
                | BrowserAction::Eval
        )
    }

    /// The `lucina-ax` line: the action and only the fields this one sets.
    pub fn payload(&self) -> Value {
        let mut v = json!({"action": self.action.as_str()});
        put(&mut v, "url", self.url.as_deref());
        put(&mut v, "query", self.query.as_deref());
        put(&mut v, "role", self.role.as_deref());
        put(&mut v, "wait_for", self.wait_for.as_deref());
        put(&mut v, "text", self.text.as_deref());
        put(&mut v, "selector", self.selector.as_deref());
        put(&mut v, "node_id", self.node_id.as_deref());
        put(&mut v, "node_action", self.node_action.as_deref());
        put(&mut v, "value", self.value.as_deref());
        put(&mut v, "tab_id", self.tab_id.as_deref());
        put(&mut v, "key", self.key.as_deref());
        put(&mut v, "expr", self.expr.as_deref());
        v["timeoutMs"] = json!(self.timeout_ms());
        if let Some(l) = self.limit {
            v["limit"] = json!(l);
        }
        if let Some(x) = self.x {
            v["x"] = json!(x);
        }
        if let Some(y) = self.y {
            v["y"] = json!(y);
        }
        if let Some(o) = self.overlays {
            v["overlays"] = json!(o);
        }
        v
    }

    /// Strict checks before anything is sent to her PC: the url's scheme, the
    /// node id, the key, and no control characters in the text a locator holds.
    /// Typed text (`value`, `text`) is data: it is escaped on the wire and never
    /// read as a locator.
    pub fn validate(&self) -> Result<(), String> {
        for (what, v) in [
            ("query", &self.query),
            ("role", &self.role),
            ("node_action", &self.node_action),
            ("selector", &self.selector),
        ] {
            if let Some(s) = v {
                if s.chars().any(char::is_control) {
                    return Err(format!("{what} contains control characters"));
                }
            }
        }
        match self.action {
            BrowserAction::Navigate => check_url(need(&self.url, "url")?)?,
            BrowserAction::TabsNew => {
                if let Some(url) = self.url.as_deref() {
                    check_url(url)?;
                }
            }
            BrowserAction::Act => {
                let id = need(&self.node_id, "node_id")?;
                need(&self.node_action, "node_action")?;
                if id.len() != 16
                    || !id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err("node_id must be 16 lowercase hex characters".to_string());
                }
            }
            BrowserAction::Press => {
                let key = need(&self.key, "key")?;
                if !KEYS.contains(&key) {
                    return Err(format!("key must be one of {}", KEYS.join(", ")));
                }
            }
            BrowserAction::TabsSwitch | BrowserAction::TabsClose => {
                need(&self.tab_id, "tab_id")?;
            }
            BrowserAction::ClickAt => {
                if self.x.is_none() || self.y.is_none() {
                    return Err("click_at needs x and y".to_string());
                }
            }
            BrowserAction::Eval => {
                need(&self.expr, "expr")?;
            }
            BrowserAction::Status
            | BrowserAction::Tree
            | BrowserAction::Find
            | BrowserAction::TabsList
            | BrowserAction::Screenshot
            | BrowserAction::Console
            | BrowserAction::Inspect
            | BrowserAction::Back
            | BrowserAction::Forward
            | BrowserAction::Reload
            | BrowserAction::Wait => {}
        }
        Ok(())
    }

    /// How long one call may take: the request's own timeout plus [`MARGIN`].
    fn limit(&self) -> Duration {
        Duration::from_millis(self.timeout_ms()) + MARGIN
    }
}

fn put(v: &mut Value, key: &str, s: Option<&str>) {
    if let Some(s) = s {
        v[key] = json!(s);
    }
}

fn need<'a>(v: &'a Option<String>, what: &str) -> Result<&'a str, String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{what} is required for this action"))
}

fn check_url(url: &str) -> Result<(), String> {
    let t = url.trim();
    if !(t.starts_with("http://") || t.starts_with("https://")) {
        return Err("url must start with http:// or https://".to_string());
    }
    if t.chars().any(char::is_control) {
        return Err("url contains control characters".to_string());
    }
    Ok(())
}

/// One direct browser call on her PC ([`run_browser_on`] on whatever the
/// environment names).
pub async fn run_browser(who: &str, req: &BrowserRequest) -> Result<Value, Error> {
    run_browser_on(&BrowserEndpoint::from_env(), who, req).await
}

/// [`run_browser`] on an endpoint the caller resolved.
pub async fn run_browser_on(
    endpoint: &BrowserEndpoint,
    who: &str,
    req: &BrowserRequest,
) -> Result<Value, Error> {
    req.validate().map_err(Error::BrowserBadRequest)?;
    // While the owner drives her PC from the live view, only looking is allowed.
    if req.is_mutating() {
        control().agent_call(SandboxId::Workspace, who)?;
    }
    let payload = req.payload().to_string();
    tracing::info!(
        target: "lucina_browser",
        action = req.action.as_str(),
        who,
        mutating = req.is_mutating(),
        "direct browser call"
    );
    let limit = req.limit();
    match endpoint {
        BrowserEndpoint::Socket(path) => {
            let stream = UnixStream::connect(path)
                .await
                .map_err(|e| Error::BrowserUnavailable(format!("{}: {e}", path.display())))?;
            exchange(stream, &payload, limit).await
        }
        BrowserEndpoint::Addr(addr) => {
            let stream = TcpStream::connect(addr.as_str())
                .await
                .map_err(|e| Error::BrowserUnavailable(format!("{addr}: {e}")))?;
            exchange(stream, &payload, limit).await
        }
        BrowserEndpoint::Ssh { host, user } => over_ssh(host, user, &payload, limit).await,
        BrowserEndpoint::Missing(why) => Err(Error::BrowserUnavailable(why.clone())),
    }
}

/// One newline-delimited JSON exchange: the request line out, the answer back.
async fn exchange<T>(stream: T, line: &str, limit: Duration) -> Result<Value, Error>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = BufReader::new(reader).lines();
    timeout(limit, async {
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| Error::BrowserUnavailable(format!("Lucinet: {e}")))?;
        writer
            .write_all(b"\n")
            .await
            .map_err(|e| Error::BrowserUnavailable(format!("Lucinet: {e}")))?;
        writer
            .flush()
            .await
            .map_err(|e| Error::BrowserUnavailable(format!("Lucinet: {e}")))?;
        while let Some(l) = lines
            .next_line()
            .await
            .map_err(|e| Error::BrowserUnavailable(format!("Lucinet: {e}")))?
        {
            if l.trim().is_empty() {
                continue;
            }
            return parse_answer(&l);
        }
        Err(Error::BrowserUnavailable(
            "Lucinet closed the socket without answering".to_string(),
        ))
    })
    .await
    .map_err(|_| {
        Error::BrowserUnavailable("Lucinet did not answer in time".to_string())
    })?
}

/// One answer line: Lucinet's JSON, or its refusal of the request.
fn parse_answer(line: &str) -> Result<Value, Error> {
    let v: Value = serde_json::from_str(line.trim()).map_err(|_| {
        Error::BrowserUnavailable("Lucinet answered something that is not JSON".to_string())
    })?;
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        let message = match err {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        return Err(Error::BrowserBadRequest(message));
    }
    Ok(v)
}

/// Her PC over ssh: `lucinet-ctl --json '<payload>'`, the payload as one
/// single-quoted argument, so nothing in it can end the word.
async fn over_ssh(host: &str, user: &str, payload: &str, limit: Duration) -> Result<Value, Error> {
    let host = ssh_word(host, "LUCINA_BROWSER_SSH")?;
    let user = ssh_word(user, "LUCINA_BROWSER_SSH_USER")?;
    let remote = format!("{LUCINET_CTL} --json {}", shell_quote(payload));
    let mut cmd = Command::new("ssh");
    cmd.arg(format!("{user}@{host}"))
        .arg(remote)
        .env_clear()
        .env(
            "HOME",
            std::env::var("HOME").unwrap_or_else(|_| "/home/nez".to_owned()),
        )
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let out = timeout(limit, cmd.output())
        .await
        .map_err(|_| {
            Error::BrowserUnavailable("lucinet-ctl over ssh did not answer in time".to_string())
        })?
        .map_err(|e| Error::BrowserUnavailable(format!("ssh: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let first = err
            .lines()
            .next()
            .unwrap_or("")
            .chars().take(200)
            .collect::<String>();
        return Err(Error::BrowserUnavailable(format!(
            "lucinet-ctl over ssh failed: {first}"
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| Error::BrowserUnavailable("lucinet-ctl printed nothing".to_string()))?;
    parse_answer(line)
}

/// An ssh destination is a bare word: letters, digits, `.` `_` and `-`, and
/// nothing a shell could read as a token of its own.
fn ssh_word(s: &str, what: &str) -> Result<String, Error> {
    let t = s.trim();
    let ok = !t.is_empty()
        && t.len() <= 64
        && t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-');
    if ok {
        Ok(t.to_owned())
    } else {
        Err(Error::BrowserUnavailable(format!(
            "{what} must be an ssh name of letters, digits, '.' '_' and '-'"
        )))
    }
}

/// One shell word: single-quoted, with every `'` closed, escaped and reopened.
fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(&str, String)> = pairs
            .iter()
            .map(|(k, v)| (*k, v.to_owned()))
            .collect();
        move |k: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.clone())
        }
    }

    /// A request as the apps and the MCP send it.
    fn req(body: Value) -> BrowserRequest {
        serde_json::from_value(body).unwrap()
    }

    fn status() -> BrowserRequest {
        req(json!({"action": "status"}))
    }

    /// A Lucinet on a TCP port: `times` calls, each answered with its own action.
    async fn echo_tcp(times: usize) -> (tokio::task::JoinHandle<()>, std::net::SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            for _ in 0..times {
                let (stream, _) = listener.accept().await.unwrap();
                let (reader, mut writer) = tokio::io::split(stream);
                let mut line = String::new();
                BufReader::new(reader).read_line(&mut line).await.unwrap();
                let got: Value = serde_json::from_str(line.trim()).unwrap();
                let answer = json!({"ok": true, "action": got["action"], "url": got["url"]});
                writer
                    .write_all(format!("{answer}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        (handle, addr)
    }

    /// A Lucinet on a unix socket: `times` calls, each answered with its own action.
    async fn echo_unix(dir: &Path, times: usize) -> (tokio::task::JoinHandle<()>, PathBuf) {
        let path = dir.join("ax.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let handle = tokio::spawn(async move {
            for _ in 0..times {
                let (stream, _) = listener.accept().await.unwrap();
                let (reader, mut writer) = tokio::io::split(stream);
                let mut line = String::new();
                BufReader::new(reader).read_line(&mut line).await.unwrap();
                let got: Value = serde_json::from_str(line.trim()).unwrap();
                let answer = json!({"ok": true, "action": got["action"]});
                writer
                    .write_all(format!("{answer}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        (handle, path)
    }

    /// A Lucinet that reads the call and then closes without answering.
    async fn silent_tcp() -> (tokio::task::JoinHandle<()>, std::net::SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, _writer) = tokio::io::split(stream);
            let mut line = String::new();
            BufReader::new(reader).read_line(&mut line).await.unwrap();
        });
        (handle, addr)
    }

    #[test]
    fn the_environment_names_lucinet_in_order() {
        let e = BrowserEndpoint::from_lookup(env(&[
            ("LUCINA_BROWSER_SOCKET", "/run/lucina/ax/4242.sock"),
            ("LUCINA_BROWSER_ADDR", "127.0.0.1:32183"),
            ("LUCINA_BROWSER_SSH", "tetris"),
        ]));
        assert_eq!(
            e,
            BrowserEndpoint::Socket(PathBuf::from("/run/lucina/ax/4242.sock"))
        );
        // A blank value is not set, and the next one is trimmed.
        let e = BrowserEndpoint::from_lookup(env(&[
            ("LUCINA_BROWSER_SOCKET", "   "),
            ("LUCINA_BROWSER_ADDR", " 127.0.0.1:32183 "),
            ("LUCINA_BROWSER_SSH", "tetris"),
        ]));
        assert_eq!(e, BrowserEndpoint::Addr("127.0.0.1:32183".to_owned()));
        let e = BrowserEndpoint::from_lookup(env(&[("LUCINA_BROWSER_SSH", "tetris")]));
        assert_eq!(
            e,
            BrowserEndpoint::Ssh {
                host: "tetris".to_owned(),
                user: DEFAULT_SSH_USER.to_owned(),
            }
        );
        let e = BrowserEndpoint::from_lookup(env(&[
            ("LUCINA_BROWSER_SSH", "tetris"),
            ("LUCINA_BROWSER_SSH_USER", "nez"),
        ]));
        assert_eq!(
            e,
            BrowserEndpoint::Ssh {
                host: "tetris".to_owned(),
                user: "nez".to_owned(),
            }
        );
    }

    #[test]
    fn the_socket_is_found_locally_when_nothing_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let ax = dir.path().join("ax");
        std::fs::create_dir(&ax).unwrap();
        let old = ax.join("1000.sock");
        let new = ax.join("2000.sock");
        std::fs::write(&old, b"").unwrap();
        std::fs::write(&new, b"").unwrap();
        std::fs::write(ax.join("notes.txt"), b"").unwrap();
        std::fs::File::open(&old)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        std::fs::File::open(&new)
            .unwrap()
            .set_modified(SystemTime::now())
            .unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let look = env(&[
            ("LUCINANET_AX", "/nonexistent/a.sock"),
            ("HOME", home.to_str().unwrap()),
        ]);
        let c = candidates_in(&look, &ax);
        assert_eq!(c[0], PathBuf::from("/nonexistent/a.sock"));
        assert_eq!(c[1], new, "the newest socket comes first");
        assert_eq!(c[2], old);
        assert_eq!(c.len(), 4, "notes.txt is not a socket");
        assert_eq!(c[3], home.join(".local/share/lucinanet/ax.sock"));
        // The first candidate that exists is the one used; none is invented.
        assert_eq!(found(&look, &ax), Some(new));
        assert_eq!(found(&env(&[]), &dir.path().join("nowhere")), None);
    }

    #[tokio::test]
    async fn a_call_travels_over_tcp_as_one_json_line() {
        let (server, addr) = echo_tcp(1).await;
        let out = run_browser_on(
            &BrowserEndpoint::Addr(addr.to_string()),
            "lucina",
            &status(),
        )
        .await
        .unwrap();
        assert_eq!(out, json!({"ok": true, "action": "status", "url": null}));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_call_travels_over_a_unix_socket() {
        let dir = tempfile::tempdir().unwrap();
        let (server, path) = echo_unix(dir.path(), 1).await;
        let out = run_browser_on(
            &BrowserEndpoint::Socket(path),
            "lucina",
            &req(json!({"action": "find", "query": "wolt", "role": "link", "limit": 12})),
        )
        .await
        .unwrap();
        assert_eq!(out, json!({"ok": true, "action": "find"}));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_mutating_action_waits_for_the_owner_to_give_the_pc_back() {
        // The refusal comes before the socket is opened, so Lucinet is called once.
        let (server, addr) = echo_tcp(1).await;
        let endpoint = BrowserEndpoint::Addr(addr.to_string());
        let go = req(json!({"action": "navigate", "url": "https://example.com"}));
        control().take(SandboxId::Workspace, "test");
        assert_eq!(
            run_browser_on(&endpoint, "lucina", &go).await.unwrap_err(),
            Error::OwnerDriving
        );
        control().release(SandboxId::Workspace, "test");
        assert_eq!(
            run_browser_on(&endpoint, "lucina", &go).await.unwrap()["action"],
            "navigate"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn an_unreachable_lucinet_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let e = run_browser_on(
            &BrowserEndpoint::Socket(dir.path().join("gone.sock")),
            "lucina",
            &status(),
        )
        .await
        .unwrap_err();
        assert_eq!(e.code(), "browser_unavailable");
        assert!(e.to_string().contains("gone.sock"), "{e}");
        let e = run_browser_on(
            &BrowserEndpoint::Missing(NO_ENDPOINT.to_owned()),
            "lucina",
            &status(),
        )
        .await
        .unwrap_err();
        assert_eq!(e.code(), "browser_unavailable");
        assert!(e.to_string().contains("LUCINA_BROWSER_SOCKET"), "{e}");
        // A socket that reads the call and closes: nothing came back.
        let (server, addr) = silent_tcp().await;
        let e = run_browser_on(
            &BrowserEndpoint::Addr(addr.to_string()),
            "lucina",
            &status(),
        )
        .await
        .unwrap_err();
        assert_eq!(e.code(), "browser_unavailable");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn lucinas_own_refusal_comes_back_as_a_bad_request() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = tokio::io::split(stream);
            let mut line = String::new();
            BufReader::new(reader).read_line(&mut line).await.unwrap();
            writer
                .write_all(b"{\"error\": \"no such node 0123456789abcdef\"}\n")
                .await
                .unwrap();
        });
        let e = run_browser_on(
            &BrowserEndpoint::Addr(addr.to_string()),
            "lucina",
            &status(),
        )
        .await
        .unwrap_err();
        assert_eq!(
            e,
            Error::BrowserBadRequest("no such node 0123456789abcdef".to_owned())
        );
        assert_eq!(e.code(), "bad_request");
        server.await.unwrap();
    }

    #[test]
    fn the_payload_carries_the_action_and_only_what_is_set() {
        assert_eq!(
            req(json!({"action": "find", "query": "wolt", "limit": 30, "timeout_ms": 0}))
                .payload(),
            json!({"action": "find", "query": "wolt", "limit": 30, "timeoutMs": 1})
        );
        let act = req(json!({
            "action": "act",
            "node_id": "0123456789abcdef",
            "node_action": "type",
            "value": "hei"
        }));
        assert_eq!(
            act.payload(),
            json!({
                "action": "act",
                "node_id": "0123456789abcdef",
                "node_action": "type",
                "value": "hei",
                "timeoutMs": 10000
            })
        );
        assert_eq!(status().timeout_ms(), DEFAULT_TIMEOUT_MS);
        assert_eq!(status().limit().as_secs(), 20);
        let unknown = json!({"action": "status", "nope": 1});
        assert!(serde_json::from_value::<BrowserRequest>(unknown).is_err());
    }

    #[test]
    fn every_action_name_is_the_one_on_the_wire() {
        for name in [
            "status",
            "tree",
            "find",
            "tabs_list",
            "screenshot",
            "console",
            "inspect",
            "navigate",
            "back",
            "forward",
            "reload",
            "wait",
            "act",
            "tabs_new",
            "tabs_switch",
            "tabs_close",
            "press",
            "click_at",
            "eval",
        ] {
            let r = req(json!({"action": name}));
            assert_eq!(r.payload()["action"], json!(name));
            assert_eq!(
                r.is_mutating(),
                matches!(
                    name,
                    "navigate"
                        | "back"
                        | "forward"
                        | "reload"
                        | "wait"
                        | "act"
                        | "tabs_new"
                        | "tabs_switch"
                        | "tabs_close"
                        | "press"
                        | "click_at"
                        | "eval"
                )
            );
        }
    }

    #[test]
    fn only_looking_is_read_only() {
        for action in ["status", "tree", "find", "tabs_list", "screenshot", "console", "inspect"] {
            assert!(!req(json!({"action": action})).is_mutating(), "{action}");
        }
        for action in [
            "navigate",
            "back",
            "forward",
            "reload",
            "wait",
            "act",
            "tabs_new",
            "tabs_switch",
            "tabs_close",
            "press",
            "click_at",
            "eval",
        ] {
            assert!(req(json!({"action": action})).is_mutating(), "{action}");
        }
    }

    #[test]
    fn a_request_is_checked_before_it_is_sent() {
        let mut go = req(json!({"action": "navigate"}));
        for url in [
            "ftp://example.com",
            "example.com",
            "javascript:alert(1)",
            "",
            "   ",
            "https://exa\nmple.com",
            "https://example.com\u{0}",
        ] {
            go.url = Some(url.to_owned());
            assert!(go.validate().is_err(), "{url}");
        }
        go.url = Some("http://example.com/x?a=1".to_owned());
        assert!(go.validate().is_ok());
        go.url = None;
        assert!(go.validate().is_err(), "navigate without a url");

        let mut act = req(json!({"action": "act", "node_action": "click"}));
        let bad_ids = [
            "",
            "0123456789abcde",
            "0123456789ABCDEF",
            "0123456789abcdeg",
            "0 3456789abcde",
        ];
        for id in bad_ids {
            act.node_id = Some(id.to_owned());
            assert!(act.validate().is_err(), "{id}");
        }
        act.node_id = Some("0123456789abcdef".to_owned());
        assert!(act.validate().is_ok());
        act.node_action = Some("cli\nck".to_owned());
        assert!(act.validate().is_err(), "a control character in node_action");

        let mut press = req(json!({"action": "press"}));
        for key in ["a", "", "Return", "ctrl+c", "enter"] {
            press.key = Some(key.to_owned());
            assert!(press.validate().is_err(), "{key}");
        }
        for key in KEYS {
            press.key = Some(key.to_owned());
            assert!(press.validate().is_ok(), "{key}");
        }

        let mut find = req(json!({"action": "find"}));
        find.query = Some("ok".to_owned());
        assert!(find.validate().is_ok());
        find.role = Some("link\n".to_owned());
        assert!(find.validate().is_err());
        find.role = None;
        find.selector = Some("a\u{0}b".to_owned());
        assert!(find.validate().is_err(), "a control character in selector");

        let mut tabs = req(json!({"action": "tabs_switch"}));
        assert!(tabs.validate().is_err(), "tabs_switch needs a tab_id");
        tabs.tab_id = Some("t1".to_owned());
        assert!(tabs.validate().is_ok());
        let mut click = req(json!({"action": "click_at"}));
        click.x = Some(3);
        assert!(click.validate().is_err(), "click_at needs both pixels");
        click.y = Some(4);
        assert!(click.validate().is_ok());
        let mut eval = req(json!({"action": "eval"}));
        assert!(eval.validate().is_err(), "eval needs an expression");
        eval.expr = Some("document.title".to_owned());
        assert!(eval.validate().is_ok());
        // Typed text is data: a newline in it is not refused.
        let mut typed = req(json!({
            "action": "act",
            "node_id": "0123456789abcdef",
            "node_action": "type"
        }));
        typed.value = Some("first\nsecond".to_owned());
        assert!(typed.validate().is_ok());
    }

    #[test]
    fn an_ssh_word_carries_no_shell_token() {
        for word in ["tetris", "tetris.local", "nez-1", "a_b.c"] {
            assert_eq!(ssh_word(word, "LUCINA_BROWSER_SSH").unwrap(), word);
        }
        for word in ["", "tetris; rm -rf /", "tetris && id", "a b", "x'.y", "$(id)"] {
            assert!(ssh_word(word, "LUCINA_BROWSER_SSH").is_err(), "{word}");
        }
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("'; shutdown now; '"), "''\\''; shutdown now; '\\''");
        assert_eq!(
            shell_quote(r#"{"action":"press","key":"Enter"}"#),
            r#"'{"action":"press","key":"Enter"}'"#
        );
    }
}
