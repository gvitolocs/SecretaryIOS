//! The direct browser: Lucinet on Lucina's PC (`tetris`), spoken to over its
//! own `lucina-ax` control socket instead of through the Cua Spaces daemon.
//!
//! Driving Lucinet through [`crate::Sandbox`] costs a `space_bash` / `call_tool`
//! round-trip per step; Lucinet already answers structured requests itself, one
//! JSON object per line on `/run/lucina/ax/<pid>.sock` (or, over a tunnel, on a
//! TCP port, or through `lucinet-ctl --json` on her PC). This module is that
//! transport: one line out, one line back — two for an `act`, whose `version` is
//! the one the `tree` on the same connection gave it.
//!
//! Where Lucinet is comes from the environment ([`BrowserEndpoint`]):
//! `LUCINA_BROWSER_SOCKET`, `LUCINA_BROWSER_ADDR`, `LUCINA_BROWSER_SSH`, or a
//! socket found locally. Nothing here runs a host command: the only process is
//! `ssh` on the SSH route, and every word of its remote command is either a
//! number or single-quoted, so no text from a caller can inject a shell token.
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
use serde::{Deserialize, Serialize};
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
/// Where `screenshot` writes: Lucinet's own private `0700` runtime tmpfs on her
/// PC. The `lucina-ax` op insists on a `.png` path, and a world-writable
/// directory is not where her browser should leave a shot of the page.
const SHOT_PATH: &str = "/run/lucina/net/browser-shot.png";
/// `timeout_ms` of a request that does not say.
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
/// The longest one browser call waits.
pub const MAX_TIMEOUT_MS: u64 = 60_000;
/// The most one follow-up `status` probe waits for the active tab: a probe never
/// holds up an action that already finished.
const PROBE_BUDGET: Duration = Duration::from_millis(2_500);
/// Added to a request's own timeout: connecting, and `ssh` logging in.
const MARGIN: Duration = Duration::from_secs(10);
/// `ssh` never waits for a prompt: with no user named, her PC's own
/// `~/.ssh/config` supplies the account and its key.
const SSH_OPTS: [&str; 4] = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"];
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
const NO_ENDPOINT: &str =
    "no Lucinet endpoint: set LUCINA_BROWSER_SOCKET, LUCINA_BROWSER_ADDR or LUCINA_BROWSER_SSH";

/// One tab as Lucinet reports it: its number, its title, its address and whether
/// it is the one drawn (`shown`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabBrief {
    /// The number `tabs_switch`/`tabs_close` take.
    pub id: Option<u64>,
    /// The tab's title, empty when Lucinet reported none.
    pub title: String,
    /// The tab's address, empty when Lucinet reported none.
    pub url: String,
    /// Whether this is the tab the user is looking at (`shown`/`active`).
    pub active: bool,
}

/// The Lucinet tab a browser call happened on: what a failure must name and a
/// success repeats, so every action points out the active tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LucinetTabContext {
    /// The active tab's number, when Lucinet gave one.
    pub active_tab_id: Option<u64>,
    /// The active tab's title.
    pub title: Option<String>,
    /// The active tab's address.
    pub url: Option<String>,
    /// How many tabs are open, when the reply carried a tab list.
    pub tab_count: Option<usize>,
    /// Every tab, so a caller can pick one to switch to.
    pub tabs: Vec<TabBrief>,
    /// A one-line rendering of the active tab, e.g.
    /// `Lucinet tab #3 "GitHub" (https://github.com/…) [4 tabs open]`.
    pub summary: String,
}

impl LucinetTabContext {
    /// Enough to name the tab without a follow-up `status`: an id or a url, and
    /// a tab count. A reply that carries less is worth one cheap probe.
    pub(crate) fn is_complete(&self) -> bool {
        (self.active_tab_id.is_some() || self.url.is_some()) && self.tab_count.is_some()
    }

    /// The active tab as `lucina-ax` reports it. Understands a `status` reply
    /// (`{url, title, tabs: [{id, title, url, shown}]}`), a `tabs`/`list` reply
    /// (a bare `tabs` array), and a `navigate` reply (`navigated.url`); also
    /// reads `active_tab` and a top-level `tab_id`. Returns `None` when the
    /// reply names no tab at all, so a caller knows to ask for `status`.
    pub fn from_lucinet_reply(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let text = |val: Option<&Value>| -> Option<String> {
            val.and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        };
        let number = |val: Option<&Value>| -> Option<u64> {
            match val {
                Some(Value::Number(n)) => n.as_u64(),
                Some(Value::String(s)) => s.trim().parse().ok(),
                _ => None,
            }
        };
        let nested = |parent: &str, key: &str| -> Option<String> {
            text(obj.get(parent).and_then(|p| p.get(key)))
        };

        let tabs: Vec<TabBrief> = obj
            .get("tabs")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|t| {
                        let active = t
                            .get("shown")
                            .and_then(Value::as_bool)
                            .or_else(|| t.get("active").and_then(Value::as_bool))
                            .unwrap_or(false);
                        TabBrief {
                            id: number(t.get("id")),
                            title: text(t.get("title")).unwrap_or_default(),
                            url: text(t.get("url")).unwrap_or_default(),
                            active,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let tab_count = (!tabs.is_empty()).then_some(tabs.len());

        let active_entry = obj.get("active_tab").filter(|a| a.is_object());
        let shown = tabs.iter().find(|t| t.active);

        let mut active_tab_id = number(active_entry.and_then(|a| a.get("id")))
            .or_else(|| shown.and_then(|t| t.id))
            .or_else(|| number(obj.get("tab_id")));
        let mut title = text(active_entry.and_then(|a| a.get("title")))
            .or_else(|| shown.map(|t| t.title.clone()).filter(|t| !t.is_empty()))
            .or_else(|| text(obj.get("title")))
            .or_else(|| nested("page_summary", "title"));
        let mut url = text(active_entry.and_then(|a| a.get("url")))
            .or_else(|| shown.map(|t| t.url.clone()).filter(|u| !u.is_empty()))
            .or_else(|| text(obj.get("url")))
            .or_else(|| nested("navigated", "url"))
            .or_else(|| nested("page_summary", "url"));

        // Nothing named a tab: fall back to the first one in the list.
        if active_tab_id.is_none() && title.is_none() && url.is_none() {
            if let Some(first) = tabs.first() {
                active_tab_id = first.id;
                title = (!first.title.is_empty()).then(|| first.title.clone());
                url = (!first.url.is_empty()).then(|| first.url.clone());
            }
        }
        if active_tab_id.is_none() && title.is_none() && url.is_none() && tabs.is_empty() {
            return None;
        }
        let summary =
            format_tab_summary(active_tab_id, title.as_deref(), url.as_deref(), tab_count);
        Some(Self {
            active_tab_id,
            title,
            url,
            tab_count,
            tabs,
            summary,
        })
    }
}

/// `Lucinet tab #3 "GitHub" (https://github.com/…) [4 tabs open]`, dropping the
/// parts Lucinet did not report.
fn format_tab_summary(
    id: Option<u64>,
    title: Option<&str>,
    url: Option<&str>,
    tab_count: Option<usize>,
) -> String {
    let mut s = match id {
        Some(id) => format!("Lucinet tab #{id}"),
        None => "Lucinet active tab".to_string(),
    };
    if let Some(t) = title {
        s.push_str(&format!(" \"{t}\""));
    }
    if let Some(u) = url {
        s.push_str(&format!(" ({u})"));
    }
    if let Some(c) = tab_count {
        s.push_str(&format!(
            " [{} {} open]",
            c,
            if c == 1 { "tab" } else { "tabs" }
        ));
    }
    s
}

/// The tab from the action's own reply, filled in from a follow-up `status` when
/// the action named less.
fn merge_ctx(
    base: Option<LucinetTabContext>,
    probe: Option<LucinetTabContext>,
) -> Option<LucinetTabContext> {
    match (base, probe) {
        (Some(b), None) | (None, Some(b)) => Some(b),
        (None, None) => None,
        (Some(b), Some(p)) => {
            let active_tab_id = b.active_tab_id.or(p.active_tab_id);
            let title = b.title.or(p.title);
            let url = b.url.or(p.url);
            let tab_count = b.tab_count.or(p.tab_count);
            let tabs = if b.tabs.is_empty() { p.tabs } else { b.tabs };
            let summary =
                format_tab_summary(active_tab_id, title.as_deref(), url.as_deref(), tab_count);
            Some(LucinetTabContext {
                active_tab_id,
                title,
                url,
                tab_count,
                tabs,
                summary,
            })
        }
    }
}

/// A browser failure with the tab it happened on, so a caller sees which Lucinet
/// tab was active at the moment of the error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserDiag {
    /// The underlying refusal or transport failure.
    pub base: Error,
    /// The stable `UPPER_SNAKE_CASE` diagnostic code.
    pub code: &'static str,
    /// The active tab when the action failed.
    pub tab: Option<LucinetTabContext>,
    /// A concrete next step, when one is known.
    pub hint: Option<String>,
    /// What the call was expected to carry, when the arguments were wrong.
    pub expected: Option<String>,
    /// The bare reason, without the `[CODE]`/`in:`/`hint:` framing.
    pub reason: String,
}

impl std::fmt::Display for BrowserDiag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.base)?;
        if let Some(t) = &self.tab {
            write!(f, "\nin: {}", t.summary)?;
        }
        Ok(())
    }
}

/// The code a refusal of a request carries: a bad argument is a bad request, but
/// a refused missing node/tab/timeout names its own cause.
pub(crate) fn refusal_code(msg: &str) -> &'static str {
    let l = msg.to_lowercase();
    let gone = l.contains("no such")
        || l.contains("not found")
        || l.contains("does not exist")
        || l.contains("stale");
    if (l.contains("time") && (l.contains("out") || l.contains("exceed"))) || l.contains("timeout")
    {
        "BROWSER_TIMEOUT"
    } else if gone && l.contains("node") {
        "BROWSER_NODE_NOT_FOUND"
    } else if gone && l.contains("tab") {
        "BROWSER_TAB_NOT_FOUND"
    } else if l.contains("eval") {
        "BROWSER_EVAL_ERROR"
    } else {
        "BROWSER_BAD_REQUEST"
    }
}

/// The code a transport failure (a dead socket, a timeout) carries.
pub(crate) fn transport_code(msg: &str) -> &'static str {
    let l = msg.to_lowercase();
    if l.contains("in time")
        || l.contains("timed out")
        || l.contains("timeout")
        || l.contains("wait")
    {
        "BROWSER_TIMEOUT"
    } else if l.contains("eval") {
        "BROWSER_EVAL_ERROR"
    } else {
        "BROWSER_UNAVAILABLE"
    }
}

/// The `(expected, hint)` that repairs a refused request, keyed on the field its
/// message names.
pub(crate) fn request_repair(msg: &str) -> (Option<&'static str>, &'static str) {
    let l = msg.to_lowercase();
    let gone = l.contains("no such")
        || l.contains("not found")
        || l.contains("does not exist")
        || l.contains("stale");
    if l.contains("url") {
        (
            Some("`url`: a string starting with `http://` or `https://`"),
            "Set `url` to a full address starting with http:// or https:// (for example `https://example.com`).",
        )
    } else if gone && l.contains("node") {
        (
            Some("`node_id`: a node still on the current page, straight from a fresh `tree`"),
            "Re-read the tree with browser(action=\"tree\") and use a node_id from it; the page may have moved.",
        )
    } else if gone && l.contains("tab") {
        (
            Some("`tab_id`: a tab still open, taken from a fresh `tabs_list`"),
            "Re-read the tabs with browser(action=\"tabs_list\") and use a tab_id from it.",
        )
    } else if l.contains("node_id") {
        (
            Some("`node_id`: 16 lowercase hex characters straight from a fresh `tree` or `find`"),
            "Call browser(action=\"tree\") or browser(action=\"find\") and pass a node_id from that result; never guess one.",
        )
    } else if l.contains("node_action") {
        (
            Some("`node_action`: one of `click`, `type` or `focus`"),
            "Set `node_action` to one of click, type or focus.",
        )
    } else if l.contains("tab") {
        (
            Some("`tab_id`: a numeric id taken from `tabs_list`"),
            "Call browser(action=\"tabs_list\") and set `tab_id` to a numeric id from that result.",
        )
    } else if l.contains("key") {
        (
            Some("`key`: one of Enter, Escape, Tab, Backspace, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, Space"),
            "Set `key` to one of the supported keys (Enter, Escape, Tab, Backspace, the arrows, Space).",
        )
    } else if l.contains("limit") {
        (
            Some("`limit`: an integer in 1..=max (find/inspect 256, console 100)"),
            "Set `limit` to a number within that action's range, or omit it.",
        )
    } else if l.contains("expr") {
        (
            Some("`expr`: a JavaScript expression to run in the page"),
            "Set `expr` to the JavaScript expression you want evaluated.",
        )
    } else if l.contains("wait") {
        (
            Some("`wait_for` or `text`: what to wait for on the page"),
            "Set `wait_for` (a selector or node) or `text` to wait until it appears.",
        )
    } else if l.contains("inspect") {
        (
            Some("`inspect`: x and y, a `selector`, or `overlays: true`"),
            "Give `inspect` both x and y, a `selector`, or `overlays: true`.",
        )
    } else if l.contains("click_at") {
        (
            Some("`click_at`: both `x` and `y`"),
            "Give `click_at` both x and y pixel coordinates.",
        )
    } else {
        (
            None,
            "Reissue the browser call with arguments matching the `browser` tool schema.",
        )
    }
}

/// The next step for a transport failure, keyed on what went wrong.
pub(crate) fn unavailable_hint(msg: &str) -> &'static str {
    let l = msg.to_lowercase();
    if l.contains("in time") || l.contains("timed out") || l.contains("timeout") {
        "Lucinet did not answer before the deadline; retry with a larger `timeout_ms`, or check that Lucinet is running on tetris."
    } else if l.contains("version") {
        "Ask for a fresh tree (browser(action=\"tree\")) and issue the act on the same connection before the page changes."
    } else if l.contains("closed") {
        "Lucinet closed the connection; confirm it is running and the control socket (`LUCINA_BROWSER_SOCKET`) is correct, then retry."
    } else if l.contains("endpoint") || l.contains("LUCINA_BROWSER_SOCKET") {
        "Set LUCINA_BROWSER_SOCKET, LUCINA_BROWSER_ADDR or LUCINA_BROWSER_SSH so the server can reach Lucinet on tetris."
    } else if l.contains("ssh") {
        "Check that `ssh` reaches tetris (BatchMode, her `~/.ssh/config`) and that lucinet-ctl is installed there."
    } else {
        "Confirm Lucinet is running on tetris and its control socket is reachable, then retry."
    }
}

/// A `status` request that inherits only the caller's timeout, for a tab probe.
fn status_request(req: &BrowserRequest) -> BrowserRequest {
    BrowserRequest {
        action: BrowserAction::Status,
        timeout_ms: req.timeout_ms,
        url: None,
        query: None,
        role: None,
        limit: None,
        x: None,
        y: None,
        selector: None,
        overlays: None,
        wait_for: None,
        text: None,
        node_id: None,
        node_action: None,
        value: None,
        tab_id: None,
        key: None,
        expr: None,
    }
}

/// A probe waits a short beat, never the caller's whole budget.
fn probe_limit(req: &BrowserRequest) -> Duration {
    Duration::from_millis(req.timeout_ms().min(3_000) + 1_000)
}

/// Wrap a plain browser failure into one that carries the active tab, keeping the
/// base variant (and so its `code()`) intact; without a tab it is the original.
pub(crate) fn with_tab(e: Error, tab: Option<LucinetTabContext>) -> Error {
    let Some(tab) = tab else { return e };
    let code = e.diag_code();
    let reason = match &e {
        Error::BrowserBadRequest(m) | Error::BrowserUnavailable(m) => m.clone(),
        _ => return e,
    };
    let (expected, hint) = match &e {
        Error::BrowserBadRequest(m) => {
            let (ex, h) = request_repair(m);
            (ex.map(str::to_owned), Some(h.to_owned()))
        }
        Error::BrowserUnavailable(m) => (None, Some(unavailable_hint(m).to_owned())),
        _ => (None, None),
    };
    Error::BrowserDiag(Box::new(BrowserDiag {
        base: e,
        code,
        tab: Some(tab),
        hint,
        expected,
        reason,
    }))
}

/// Where Lucinet is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserEndpoint {
    /// `LUCINA_BROWSER_SOCKET`: a unix domain socket speaking `lucina-ax`.
    Socket(PathBuf),
    /// `LUCINA_BROWSER_ADDR`: a TCP `host:port` speaking `lucina-ax`.
    Addr(String),
    /// `LUCINA_BROWSER_SSH`: her PC, driven by `lucinet-ctl --json` over ssh.
    /// With no user named, `ssh` is given the bare host: her PC's own
    /// `~/.ssh/config` then supplies the account and the key that reach it.
    Ssh { host: String, user: Option<String> },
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
            return Self::Ssh {
                host,
                user: env("LUCINA_BROWSER_SSH_USER"),
            };
        }
        match local_socket(&env) {
            Some(path) => Self::Socket(path),
            None => Self::Missing(NO_ENDPOINT.to_owned()),
        }
    }

    /// Where `ssh` goes: `user@host` when `LUCINA_BROWSER_SSH_USER` names an
    /// account, the bare host when it does not.
    fn ssh_destination(&self) -> Result<String, Error> {
        match self {
            Self::Ssh { host, user: None } => Ok(ssh_word(host, "LUCINA_BROWSER_SSH")?),
            Self::Ssh {
                host,
                user: Some(u),
            } => Ok(format!(
                "{}@{}",
                ssh_word(u, "LUCINA_BROWSER_SSH_USER")?,
                ssh_word(host, "LUCINA_BROWSER_SSH")?
            )),
            _ => Err(Error::BrowserUnavailable(
                "only the ssh route runs a command".to_owned(),
            )),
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
    found.sort_by_key(|e| std::cmp::Reverse(e.0));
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

    /// The `lucina-ax` line: `op`, and only the fields that op reads. An `act`
    /// carries no `version` here — over a socket it is added from the `tree` on
    /// the same connection ([`on_socket`]).
    pub fn payload(&self) -> Value {
        match self.action {
            BrowserAction::Status => json!({"op": "status"}),
            BrowserAction::Tree => json!({"op": "tree"}),
            BrowserAction::Find => {
                let mut v = json!({"op": "find"});
                put(&mut v, "query", trimmed(self.query.as_deref()));
                put(&mut v, "role", trimmed(self.role.as_deref()));
                put_limit(&mut v, self.limit);
                v
            }
            BrowserAction::TabsList => json!({"op": "tabs", "action": "list"}),
            BrowserAction::TabsNew => {
                let mut v = json!({"op": "tabs", "action": "new"});
                put(&mut v, "url", trimmed(self.url.as_deref()));
                v
            }
            BrowserAction::TabsSwitch | BrowserAction::TabsClose => {
                let verb = if matches!(self.action, BrowserAction::TabsSwitch) {
                    "switch"
                } else {
                    "close"
                };
                let mut v = json!({"op": "tabs", "action": verb});
                if let Some(id) = self.tab_id_u64() {
                    v["id"] = json!(id);
                }
                v
            }
            BrowserAction::Screenshot => json!({"op": "screenshot", "path": SHOT_PATH}),
            BrowserAction::Console => {
                let mut v = json!({"op": "console"});
                put_limit(&mut v, self.limit);
                v
            }
            BrowserAction::Inspect => {
                if let (Some(x), Some(y)) = (self.x, self.y) {
                    json!({"op": "inspect", "x": x, "y": y})
                } else if let Some(selector) = trimmed(self.selector.as_deref()) {
                    let mut v = json!({"op": "inspect", "selector": selector});
                    put_limit(&mut v, self.limit);
                    v
                } else if self.overlays == Some(true) {
                    json!({"op": "inspect", "overlays": true})
                } else {
                    json!({"op": "inspect"})
                }
            }
            BrowserAction::Navigate => {
                let wait_for = trimmed(self.wait_for.as_deref()).unwrap_or("load");
                let mut v = json!({
                    "op": "navigate",
                    "url": trimmed(self.url.as_deref()).unwrap_or(""),
                    "wait_for": wait_for,
                    "timeout_ms": self.timeout_ms()
                });
                put(&mut v, "text", trimmed(self.text.as_deref()));
                v
            }
            BrowserAction::Back | BrowserAction::Forward | BrowserAction::Reload => {
                let mut v = json!({"op": self.action.as_str(), "timeout_ms": self.timeout_ms()});
                put(&mut v, "wait_for", trimmed(self.wait_for.as_deref()));
                put(&mut v, "text", trimmed(self.text.as_deref()));
                v
            }
            BrowserAction::Wait => {
                let mut v = json!({"op": "wait", "timeout_ms": self.timeout_ms()});
                put(&mut v, "wait_for", trimmed(self.wait_for.as_deref()));
                put(&mut v, "text", trimmed(self.text.as_deref()));
                v
            }
            BrowserAction::Act => {
                let mut v = json!({
                    "op": "act",
                    "id": trimmed(self.node_id.as_deref()).unwrap_or(""),
                    "action": self.node_action.as_deref().unwrap_or("")
                });
                put(&mut v, "value", self.value.as_deref());
                v
            }
            BrowserAction::Press => {
                json!({"op": "press", "key": trimmed(self.key.as_deref()).unwrap_or("")})
            }
            BrowserAction::ClickAt => json!({
                "op": "click_at",
                "x": self.x.unwrap_or_default(),
                "y": self.y.unwrap_or_default()
            }),
            BrowserAction::Eval => {
                json!({"op": "eval", "expr": trimmed(self.expr.as_deref()).unwrap_or("")})
            }
        }
    }

    /// The one command her PC runs on the SSH route: `lucinet-ctl --json` with a
    /// subcommand, every argument either a number or a single-quoted word. An
    /// `act` takes no `version` here — `lucinet-ctl` resolves the node itself.
    pub(crate) fn ctl_command(&self) -> String {
        let mut out = String::from(LUCINET_CTL);
        out.push_str(" --json");
        match self.action {
            BrowserAction::Status => out.push_str(" status"),
            BrowserAction::Tree => out.push_str(" tree"),
            BrowserAction::Find => {
                out.push_str(" find");
                if let Some(query) = trimmed(self.query.as_deref()) {
                    out.push_str(&format!(" {}", shell_quote(query)));
                }
                if let Some(role) = trimmed(self.role.as_deref()) {
                    out.push_str(&format!(" --role {}", shell_quote(role)));
                }
                if let Some(limit) = self.limit {
                    out.push_str(&format!(" --limit {limit}"));
                }
            }
            BrowserAction::TabsList => out.push_str(" tabs list"),
            BrowserAction::TabsNew => {
                out.push_str(" tabs new");
                if let Some(url) = trimmed(self.url.as_deref()) {
                    out.push_str(&format!(" {}", shell_quote(url)));
                }
            }
            BrowserAction::TabsSwitch | BrowserAction::TabsClose => {
                let verb = if matches!(self.action, BrowserAction::TabsSwitch) {
                    "switch"
                } else {
                    "close"
                };
                // A tab id is a number; anything else is quoted rather than
                // handed to the shell as a word of its own.
                let id = match self.tab_id_u64() {
                    Some(id) => id.to_string(),
                    None => shell_quote(self.tab_id.as_deref().unwrap_or("")),
                };
                out.push_str(&format!(" tabs {verb} {id}"));
            }
            BrowserAction::Screenshot => {
                out.push_str(&format!(" screenshot {}", shell_quote(SHOT_PATH)));
            }
            BrowserAction::Console => {
                out.push_str(" console");
                if let Some(limit) = self.limit {
                    out.push_str(&format!(" --limit {limit}"));
                }
            }
            BrowserAction::Inspect => {
                out.push_str(" inspect");
                if let (Some(x), Some(y)) = (self.x, self.y) {
                    out.push_str(&format!(" --at {x},{y}"));
                } else if let Some(selector) = trimmed(self.selector.as_deref()) {
                    out.push_str(&format!(" --selector {}", shell_quote(selector)));
                    if let Some(limit) = self.limit {
                        out.push_str(&format!(" --limit {limit}"));
                    }
                } else if self.overlays == Some(true) {
                    out.push_str(" --overlays");
                }
            }
            BrowserAction::Navigate
            | BrowserAction::Back
            | BrowserAction::Forward
            | BrowserAction::Reload => {
                out.push_str(&format!(" {}", self.action.as_str()));
                if matches!(self.action, BrowserAction::Navigate) {
                    out.push_str(&format!(" {}", arg(trimmed(self.url.as_deref()))));
                }
                if let Some(wait_for) = trimmed(self.wait_for.as_deref()) {
                    out.push_str(&format!(" --wait {}", shell_quote(wait_for)));
                }
                if let Some(text) = trimmed(self.text.as_deref()) {
                    out.push_str(&format!(" --text {}", shell_quote(text)));
                }
                if self.timeout_ms.is_some() {
                    out.push_str(&format!(" --timeout {}", self.timeout_ms()));
                }
            }
            BrowserAction::Wait => {
                let wait_for = trimmed(self.wait_for.as_deref());
                let text = trimmed(self.text.as_deref());
                // lucinet-ctl wait <load|idle|text> [text]: emit the mode
                // positional only when one is set, defaulting to `text` when the
                // caller waits on text alone (validate guarantees one of them).
                let mode = match (wait_for, text) {
                    (Some(w), _) => Some(w),
                    (None, Some(_)) => Some("text"),
                    (None, None) => None,
                };
                if let Some(mode) = mode {
                    out.push_str(&format!(" wait {}", shell_quote(mode)));
                    if let Some(text) = text {
                        out.push_str(&format!(" {}", shell_quote(text)));
                    }
                } else {
                    out.push_str(" wait");
                }
                if self.timeout_ms.is_some() {
                    out.push_str(&format!(" --timeout {}", self.timeout_ms()));
                }
            }
            BrowserAction::Act => {
                out.push_str(&format!(
                    " act {} {}",
                    arg(trimmed(self.node_id.as_deref())),
                    arg(self.node_action.as_deref())
                ));
                if let Some(value) = self.value.as_deref() {
                    out.push_str(&format!(" {}", shell_quote(value)));
                }
            }
            BrowserAction::Press => {
                out.push_str(&format!(" press {}", arg(trimmed(self.key.as_deref()))))
            }
            BrowserAction::ClickAt => out.push_str(&format!(
                " click-at {} {}",
                self.x.unwrap_or_default(),
                self.y.unwrap_or_default()
            )),
            BrowserAction::Eval => {
                out.push_str(&format!(" eval {}", arg(trimmed(self.expr.as_deref()))))
            }
        }
        out
    }

    /// Strict checks before anything is sent to her PC: the url's scheme, the
    /// node id, the tab id's number, the key, what `inspect` needs to look at,
    /// and no control characters in the text a locator holds. Typed text
    /// (`value`, `text`) is data: it is escaped on the wire and never read as a
    /// locator.
    pub fn validate(&self) -> Result<(), String> {
        for (what, v) in [
            ("query", &self.query),
            ("role", &self.role),
            ("node_action", &self.node_action),
            ("selector", &self.selector),
        ] {
            if let Some(s) = v {
                if s.chars().any(char::is_control) {
                    return Err(format!(
                        "{what} contains control characters; {what} must be plain text with no newline, tab or other control character"
                    ));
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
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(
                        "node_id must be 16 lowercase hex characters taken from a fresh tree or find"
                            .to_string(),
                    );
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
                if self.tab_id_u64().is_none() {
                    return Err("tab_id must be a numeric id taken from tabs_list".to_string());
                }
            }
            BrowserAction::ClickAt => {
                if self.x.is_none() || self.y.is_none() {
                    return Err("click_at needs both x and y page pixels".to_string());
                }
            }
            BrowserAction::Eval => {
                need(&self.expr, "expr")?;
            }
            BrowserAction::Wait => {
                if trimmed(self.wait_for.as_deref()).is_none()
                    && trimmed(self.text.as_deref()).is_none()
                {
                    return Err(
                        "wait needs wait_for (a selector or node) or text to wait until it appears"
                            .to_string(),
                    );
                }
            }
            BrowserAction::Find => {
                check_limit(self.limit, 256)?;
            }
            BrowserAction::Inspect => {
                if self.x.is_some() || self.y.is_some() {
                    if self.x.is_none() || self.y.is_none() {
                        return Err("inspect needs both x and y (or neither)".to_string());
                    }
                } else if self.selector.is_none() && self.overlays != Some(true) {
                    return Err("inspect needs x and y, a selector, or overlays: true".to_string());
                }
                check_limit(self.limit, 256)?;
            }
            BrowserAction::Console => {
                check_limit(self.limit, 100)?;
            }
            BrowserAction::Status
            | BrowserAction::Tree
            | BrowserAction::TabsList
            | BrowserAction::Screenshot
            | BrowserAction::Back
            | BrowserAction::Forward
            | BrowserAction::Reload => {}
        }
        Ok(())
    }

    /// How long one call may take: the request's own timeout plus [`MARGIN`].
    fn limit(&self) -> Duration {
        Duration::from_millis(self.timeout_ms()) + MARGIN
    }

    /// The tab id as the number `lucina-ax` takes; `validate` refuses anything
    /// that is not one.
    fn tab_id_u64(&self) -> Option<u64> {
        self.tab_id.as_deref().and_then(|t| t.trim().parse().ok())
    }
}

fn put(v: &mut Value, key: &str, s: Option<&str>) {
    if let Some(s) = s {
        v[key] = json!(s);
    }
}

fn put_limit(v: &mut Value, limit: Option<u32>) {
    if let Some(limit) = limit {
        v["limit"] = json!(limit);
    }
}

/// An optional field as written: trimmed, and unset when it holds only
/// whitespace.
fn trimmed(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|t| !t.is_empty())
}

/// One single-quoted argument of the ssh command.
fn arg(s: Option<&str>) -> String {
    shell_quote(s.unwrap_or(""))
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

/// A set `limit` must be within 1..=max, or unset.
fn check_limit(limit: Option<u32>, max: u32) -> Result<(), String> {
    if let Some(n) = limit {
        if n == 0 || n > max {
            return Err(format!("limit must be 1..={max} for this action"));
        }
    }
    Ok(())
}

/// One round trip on an open `lucina-ax` connection: the reply value and the tab
/// it named, or [`Failure`] and the tab that was known when it failed.
type Answered = Result<(Value, Option<LucinetTabContext>), Failure>;

/// The failure half of [`Answered`], boxed so a round trip stays small enough to
/// hand back by value.
type Failure = Box<(Error, Option<LucinetTabContext>)>;

/// One [`Failure`]: the error, and the tab that was known when it failed.
fn failure(e: Error, tab: Option<LucinetTabContext>) -> Failure {
    Box::new((e, tab))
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
            on_socket(stream, req, limit).await
        }
        BrowserEndpoint::Addr(addr) => {
            let stream = TcpStream::connect(addr.as_str())
                .await
                .map_err(|e| Error::BrowserUnavailable(format!("{addr}: {e}")))?;
            on_socket(stream, req, limit).await
        }
        BrowserEndpoint::Ssh { .. } => over_ssh(endpoint, &req.ctl_command(), req, limit).await,
        BrowserEndpoint::Missing(why) => Err(Error::BrowserUnavailable(why.clone())),
    }
}

/// One `lucina-ax` connection, and the active tab reported around it. An `act`
/// travels as two lines on it, because the `version` it must carry is the version
/// of the `tree` that named its node. Whatever the action returned, the active
/// Lucinet tab is pointed out: attached to `lucinet_tab` on success, and folded
/// into the failure on error. A reply that did not already carry a full tab gets
/// one cheap `status` probe on the same connection.
async fn on_socket<T>(stream: T, req: &BrowserRequest, limit: Duration) -> Result<Value, Error>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut buf = BufReader::new(reader);
    // Two lines on one connection share the single timeout budget: both wait
    // only until this deadline, never a fresh `limit` each.
    let deadline = tokio::time::Instant::now() + limit;
    let left = || deadline.saturating_duration_since(tokio::time::Instant::now());
    let res: Answered = if !matches!(req.action, BrowserAction::Act) {
        round_trip(&mut buf, &mut writer, &req.payload().to_string(), left()).await
    } else {
        match round_trip(
            &mut buf,
            &mut writer,
            &json!({"op": "tree"}).to_string(),
            left(),
        )
        .await
        {
            Ok((tree, _)) => match tree.get("version").filter(|v| !v.is_null()).cloned() {
                Some(version) => {
                    let mut act = req.payload();
                    act["version"] = version;
                    round_trip(&mut buf, &mut writer, &act.to_string(), left()).await
                }
                None => Err(failure(
                    Error::BrowserUnavailable(
                        "Lucinet's tree carried no version for the act".to_string(),
                    ),
                    None,
                )),
            },
            Err(e) => Err(e),
        }
    };
    match res {
        Ok((mut out, tab)) => {
            if let Some(t) = finish_tab(&mut buf, &mut writer, req, tab, left).await {
                if let Ok(v) = serde_json::to_value(&t) {
                    out["lucinet_tab"] = v;
                }
            }
            Ok(out)
        }
        Err(failed) => {
            let (e, tab) = *failed;
            let tab = finish_tab(&mut buf, &mut writer, req, tab, left).await;
            Err(with_tab(e, tab))
        }
    }
}

/// Fill in the tab a reply left out with one cheap `status` on the same
/// connection. Best-effort: a peer that already closed the socket gives back
/// whatever tab was known, and the action is never failed for the probe.
async fn finish_tab<R, W>(
    buf: &mut BufReader<R>,
    writer: &mut W,
    req: &BrowserRequest,
    tab: Option<LucinetTabContext>,
    left: impl Fn() -> Duration,
) -> Option<LucinetTabContext>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if tab.as_ref().is_some_and(|t| t.is_complete()) || matches!(req.action, BrowserAction::Status)
    {
        return tab;
    }
    let budget = left().min(PROBE_BUDGET);
    match round_trip(buf, writer, &json!({"op": "status"}).to_string(), budget).await {
        Ok((_, extra)) => merge_ctx(tab, extra),
        Err(_) => tab,
    }
}

/// One request on an open connection: the line out, the answer back, and the tab
/// the answer named.
async fn round_trip<R, W>(
    buf: &mut BufReader<R>,
    writer: &mut W,
    line: &str,
    limit: Duration,
) -> Answered
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let round = async {
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| failure(Error::BrowserUnavailable(format!("Lucinet: {e}")), None))?;
        writer
            .write_all(b"\n")
            .await
            .map_err(|e| failure(Error::BrowserUnavailable(format!("Lucinet: {e}")), None))?;
        writer
            .flush()
            .await
            .map_err(|e| failure(Error::BrowserUnavailable(format!("Lucinet: {e}")), None))?;
        let mut l = String::new();
        loop {
            l.clear();
            match buf.read_line(&mut l).await {
                Ok(0) => {
                    return Err(failure(
                        Error::BrowserUnavailable(
                            "Lucinet closed the socket without answering".to_string(),
                        ),
                        None,
                    ));
                }
                Ok(_) => {
                    let t = l.trim();
                    if t.is_empty() {
                        continue;
                    }
                    return parse_answer(t);
                }
                Err(e) => {
                    return Err(failure(
                        Error::BrowserUnavailable(format!("Lucinet: {e}")),
                        None,
                    ));
                }
            }
        }
    };
    match timeout(limit, round).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(failure(
            Error::BrowserUnavailable("Lucinet did not answer in time".to_string()),
            None,
        )),
    }
}

/// One answer: Lucinet's JSON and the tab it named, or its refusal of the
/// request with whatever tab the refusal carried. Lucinet refuses with
/// `ok: false` and the reason under `error` or under `why`. The JSON arrives on
/// one line over the socket, and pretty-printed across several from
/// `lucinet-ctl --json` (see [`parse_ssh_stdout`]).
fn parse_answer(answer: &str) -> Answered {
    let v: Value = serde_json::from_str(answer.trim()).map_err(|_| {
        failure(
            Error::BrowserUnavailable("Lucinet answered something that is not JSON".to_string()),
            None,
        )
    })?;
    // LS-R106 F1: one object is the answer, so a top-level array or scalar never
    // reaches the tab and refusal reading below.
    if !v.is_object() {
        return Err(failure(
            Error::BrowserUnavailable("Lucinet answered something that is not JSON".to_string()),
            None,
        ));
    }
    let tab = LucinetTabContext::from_lucinet_reply(&v);
    if v.get("ok") == Some(&json!(false)) {
        let why = ["error", "why"]
            .into_iter()
            .filter_map(|k| v.get(k).filter(|e| !e.is_null()))
            .next()
            .map(|e| match e {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_else(|| "Lucinet refused the request".to_string());
        return Err(failure(Error::BrowserBadRequest(why), tab));
    }
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        let message = match err {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        return Err(failure(Error::BrowserBadRequest(message), tab));
    }
    Ok((v, tab))
}

/// Her PC over ssh: one `lucinet-ctl --json` subcommand, and the active tab
/// pointed out around its result.
async fn over_ssh(
    endpoint: &BrowserEndpoint,
    command: &str,
    req: &BrowserRequest,
    limit: Duration,
) -> Result<Value, Error> {
    match ssh_exec(endpoint, command, limit).await {
        Ok((mut out, tab)) => {
            let tab = if tab.as_ref().is_some_and(|t| t.is_complete()) {
                tab
            } else {
                merge_ctx(tab, probe_ssh(endpoint, req).await)
            };
            if let Some(t) = tab {
                if let Ok(v) = serde_json::to_value(&t) {
                    out["lucinet_tab"] = v;
                }
            }
            Ok(out)
        }
        Err(failed) => {
            let (e, tab) = *failed;
            let tab = if tab.is_some() {
                tab
            } else {
                probe_ssh(endpoint, req).await
            };
            Err(with_tab(e, tab))
        }
    }
}

/// A best-effort `status` on a fresh ssh call for the active tab, never the one
/// that just failed.
async fn probe_ssh(endpoint: &BrowserEndpoint, req: &BrowserRequest) -> Option<LucinetTabContext> {
    if matches!(req.action, BrowserAction::Status) {
        return None;
    }
    let status = status_request(req);
    let limit = probe_limit(&status);
    match ssh_exec(endpoint, &status.ctl_command(), limit).await {
        Ok((_, tab)) => tab,
        Err(_) => None,
    }
}

/// The ssh run itself: one `lucinet-ctl --json` subcommand, every argument either
/// a number or single-quoted, so nothing in it can end the word.
async fn ssh_exec(endpoint: &BrowserEndpoint, command: &str, limit: Duration) -> Answered {
    let dest = match endpoint.ssh_destination() {
        Ok(d) => d,
        Err(e) => return Err(failure(e, None)),
    };
    let mut cmd = Command::new("ssh");
    cmd.args(SSH_OPTS)
        .arg(dest)
        .arg(command)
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
    let out = match timeout(limit, cmd.output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return Err(failure(
                Error::BrowserUnavailable(format!("ssh: {e}")),
                None,
            ))
        }
        Err(_) => {
            return Err(failure(
                Error::BrowserUnavailable(
                    "lucinet-ctl over ssh did not answer in time".to_string(),
                ),
                None,
            ))
        }
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    // A refusal comes back on a non-zero exit too, and it names the tab and the
    // cause; only when stdout is not one does the exit code alone describe the
    // failure (LS-C026).
    if !out.status.success() && !refused_on_stdout(&stdout) {
        // `ssh`'s own stderr names the key, the host and the home directory, so it
        // stays in the log and the model gets a fixed phrase (LS-C020).
        tracing::debug!(
            target: "lucina_browser",
            exit = ?out.status.code(),
            stderr = %String::from_utf8_lossy(&out.stderr),
            "lucinet-ctl over ssh failed"
        );
        return Err(failure(
            Error::BrowserUnavailable(format!(
                "lucinet-ctl over ssh failed (exit {})",
                out.status
                    .code()
                    .map_or_else(|| "?".to_owned(), |c| c.to_string())
            )),
            None,
        ));
    }
    parse_ssh_stdout(&stdout)
}

/// `lucinet-ctl --json` answers with one JSON object pretty-printed across lines,
/// so the whole of its stdout is the answer: the first line of it alone is a bare
/// `{`.
fn parse_ssh_stdout(stdout: &str) -> Answered {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(failure(
            Error::BrowserUnavailable("lucinet-ctl printed nothing".to_string()),
            None,
        ));
    }
    parse_answer(trimmed)
}

/// Whether stdout is Lucinet's own `{"ok": false, ...}` refusal, the one an error
/// exit still carries.
fn refused_on_stdout(stdout: &str) -> bool {
    serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .is_some_and(|v| v.get("ok") == Some(&json!(false)))
}

/// An ssh destination is a bare word: letters, digits, `.` `_` and `-`, never a
/// leading `-` (which `ssh` would read as an option), and nothing a shell could
/// read as a token of its own.
fn ssh_word(s: &str, what: &str) -> Result<String, Error> {
    let t = s.trim();
    let ok = !t.is_empty()
        && !t.starts_with('-')
        && t.len() <= 64
        && t.bytes()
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
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k: &str| {
            pairs
                .iter()
                .find(|(key, _)| key == k)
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

    /// A Lucinet on a TCP port: `times` calls, each answered with the request
    /// line it was sent.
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
                let answer = json!({"ok": true, "request": got});
                writer
                    .write_all(format!("{answer}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        (handle, addr)
    }

    /// A Lucinet on a unix socket: `times` calls, each answered with the request
    /// line it was sent.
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
                let answer = json!({"ok": true, "request": got});
                writer
                    .write_all(format!("{answer}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        (handle, path)
    }

    /// A Lucinet that answers the `tree` of an `act` with a version, echoes the
    /// `act`, then answers the tab probe: three lines on one connection.
    async fn tree_then_status_act() -> (tokio::task::JoinHandle<Value>, std::net::SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = tokio::io::split(stream);
            let mut buf = BufReader::new(reader);
            let mut line = String::new();
            buf.read_line(&mut line).await.unwrap();
            writer
                .write_all(b"{\"ok\": true, \"version\": 7}\n")
                .await
                .unwrap();
            let mut act = String::new();
            buf.read_line(&mut act).await.unwrap();
            writer
                .write_all(format!("{}\n", act.trim()).as_bytes())
                .await
                .unwrap();
            // The engine asks for the tab on this same connection.
            let mut probe = String::new();
            buf.read_line(&mut probe).await.unwrap();
            let asked: Value = serde_json::from_str(probe.trim()).unwrap();
            assert_eq!(asked, json!({"op": "status"}));
            writer
                .write_all(
                    b"{\"ok\": true, \"tabs\": [{\"id\": 1, \"url\": \"https://lucina.test/start\"}]}\n",
                )
                .await
                .unwrap();
            writer.flush().await.unwrap();
            serde_json::from_str(act.trim()).unwrap()
        });
        (handle, addr)
    }

    /// A Lucinet that answers the first line with a reply that names no tab, and
    /// the `status` probe on the same connection with the active tab.
    async fn answer_then_status(
        first: &str,
        status: &str,
    ) -> (tokio::task::JoinHandle<()>, std::net::SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (first, status) = (first.to_owned(), status.to_owned());
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = tokio::io::split(stream);
            let mut buf = BufReader::new(reader);
            let mut line = String::new();
            buf.read_line(&mut line).await.unwrap();
            writer
                .write_all(format!("{first}\n").as_bytes())
                .await
                .unwrap();
            // The engine must come back for the tab on this same connection.
            let mut probe = String::new();
            buf.read_line(&mut probe).await.unwrap();
            let asked: Value = serde_json::from_str(probe.trim()).unwrap();
            assert_eq!(
                asked,
                json!({"op": "status"}),
                "the tab is read with a status probe"
            );
            writer
                .write_all(format!("{status}\n").as_bytes())
                .await
                .unwrap();
            writer.flush().await.unwrap();
        });
        (handle, addr)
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
                user: None,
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
                user: Some("nez".to_owned()),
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
        assert_eq!(out["request"], json!({"op": "status"}));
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
        assert_eq!(
            out["request"],
            json!({"op": "find", "query": "wolt", "role": "link", "limit": 12})
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_mutating_action_waits_for_the_owner_to_give_the_pc_back() {
        // The refusal comes before the socket is opened, so Lucinet is called once.
        let (server, addr) = echo_tcp(1).await;
        let endpoint = BrowserEndpoint::Addr(addr.to_string());
        let go = req(json!({"action": "navigate", "url": "https://example.com"}));
        control().take(SandboxId::Workspace, "test");
        let owned = run_browser_on(&endpoint, "lucina", &go).await.unwrap_err();
        assert_eq!(owned, Error::OwnerDriving);
        assert_eq!(owned.diag_code(), "OWNER_DRIVING");
        assert!(
            owned.hint().unwrap().contains("read-only actions"),
            "the hint must list the still-working reads: {owned:?}"
        );
        control().release(SandboxId::Workspace, "test");
        assert_eq!(
            run_browser_on(&endpoint, "lucina", &go).await.unwrap()["request"],
            json!({
                "op": "navigate",
                "url": "https://example.com",
                "wait_for": "load",
                "timeout_ms": DEFAULT_TIMEOUT_MS
            })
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
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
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
    fn the_payload_is_the_lucina_ax_line_and_only_what_the_op_reads() {
        assert_eq!(status().payload(), json!({"op": "status"}));
        assert_eq!(
            req(json!({"action": "tree"})).payload(),
            json!({"op": "tree"})
        );
        assert_eq!(
            req(json!({"action": "screenshot"})).payload(),
            json!({"op": "screenshot", "path": "/run/lucina/net/browser-shot.png"})
        );
        assert_eq!(
            req(json!({"action": "console", "limit": 20})).payload(),
            json!({"op": "console", "limit": 20})
        );
        assert_eq!(
            req(json!({"action": "find", "query": "wolt", "role": "link", "limit": 30})).payload(),
            json!({"op": "find", "query": "wolt", "role": "link", "limit": 30})
        );
        // The tabs are one op with an action of its own, and numbered tabs.
        assert_eq!(
            req(json!({"action": "tabs_list"})).payload(),
            json!({"op": "tabs", "action": "list"})
        );
        assert_eq!(
            req(json!({"action": "tabs_new", "url": "https://example.com"})).payload(),
            json!({"op": "tabs", "action": "new", "url": "https://example.com"})
        );
        assert_eq!(
            req(json!({"action": "tabs_switch", "tab_id": "7"})).payload(),
            json!({"op": "tabs", "action": "switch", "id": 7})
        );
        assert_eq!(
            req(json!({"action": "tabs_close", "tab_id": " 9 "})).payload(),
            json!({"op": "tabs", "action": "close", "id": 9})
        );
        // A navigate that says nothing waits for the load, and always says how
        // long it may take.
        assert_eq!(
            req(json!({"action": "navigate", "url": "https://example.com"})).payload(),
            json!({
                "op": "navigate",
                "url": "https://example.com",
                "wait_for": "load",
                "timeout_ms": DEFAULT_TIMEOUT_MS
            })
        );
        assert_eq!(
            req(json!({
                "action": "reload",
                "wait_for": "#main",
                "text": "hei",
                "timeout_ms": 0
            }))
            .payload(),
            json!({"op": "reload", "wait_for": "#main", "text": "hei", "timeout_ms": 1})
        );
        assert_eq!(
            req(json!({"action": "wait", "wait_for": "button", "timeout_ms": 2500})).payload(),
            json!({"op": "wait", "wait_for": "button", "timeout_ms": 2500})
        );
        // One node, the pixels at a point, or what is drawn over that point.
        assert_eq!(
            req(json!({"action": "inspect", "x": 12, "y": 34})).payload(),
            json!({"op": "inspect", "x": 12, "y": 34})
        );
        assert_eq!(
            req(json!({"action": "inspect", "selector": "a", "limit": 5})).payload(),
            json!({"op": "inspect", "selector": "a", "limit": 5})
        );
        assert_eq!(
            req(json!({"action": "inspect", "overlays": true})).payload(),
            json!({"op": "inspect", "overlays": true})
        );
        assert_eq!(
            req(json!({"action": "click_at", "x": 1, "y": 2})).payload(),
            json!({"op": "click_at", "x": 1, "y": 2})
        );
        assert_eq!(
            req(json!({"action": "press", "key": "Enter"})).payload(),
            json!({"op": "press", "key": "Enter"})
        );
        assert_eq!(
            req(json!({"action": "eval", "expr": "document.title"})).payload(),
            json!({"op": "eval", "expr": "document.title"})
        );
        // An act carries no version of its own: the tree on the connection does.
        let act = req(json!({
            "action": "act",
            "node_id": "0123456789abcdef",
            "node_action": "type",
            "value": "hei"
        }));
        assert_eq!(
            act.payload(),
            json!({
                "op": "act",
                "id": "0123456789abcdef",
                "action": "type",
                "value": "hei"
            })
        );
        assert_eq!(status().timeout_ms(), DEFAULT_TIMEOUT_MS);
        assert_eq!(status().limit().as_secs(), 20);
        let unknown = json!({"action": "status", "nope": 1});
        assert!(serde_json::from_value::<BrowserRequest>(unknown).is_err());
    }

    #[test]
    fn every_action_name_is_the_op_it_sends() {
        for (name, op) in [
            ("status", "status"),
            ("tree", "tree"),
            ("find", "find"),
            ("tabs_list", "tabs"),
            ("screenshot", "screenshot"),
            ("console", "console"),
            ("inspect", "inspect"),
            ("navigate", "navigate"),
            ("back", "back"),
            ("forward", "forward"),
            ("reload", "reload"),
            ("wait", "wait"),
            ("act", "act"),
            ("tabs_new", "tabs"),
            ("tabs_switch", "tabs"),
            ("tabs_close", "tabs"),
            ("press", "press"),
            ("click_at", "click_at"),
            ("eval", "eval"),
        ] {
            let r = req(json!({"action": name}));
            assert_eq!(r.action.as_str(), name);
            assert_eq!(r.payload()["op"], json!(op));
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
        for action in [
            "status",
            "tree",
            "find",
            "tabs_list",
            "screenshot",
            "console",
            "inspect",
        ] {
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
        assert!(
            act.validate().is_err(),
            "a control character in node_action"
        );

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
        assert!(tabs.validate().is_err(), "a tab id is a number");
        tabs.tab_id = Some("7".to_owned());
        assert!(tabs.validate().is_ok());
        assert!(req(json!({"action": "tabs_close", "tab_id": "9"}))
            .validate()
            .is_ok());

        let mut look = req(json!({"action": "inspect"}));
        assert!(look.validate().is_err(), "inspect has nothing to look at");
        look.x = Some(1);
        assert!(look.validate().is_err(), "inspect needs both pixels");
        look.y = Some(2);
        assert!(look.validate().is_ok());
        look.x = None;
        look.y = None;
        look.selector = Some("a".to_owned());
        assert!(look.validate().is_ok());
        look.selector = None;
        look.overlays = Some(false);
        assert!(look.validate().is_err(), "overlays: false looks at nothing");
        look.overlays = Some(true);
        assert!(look.validate().is_ok());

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
        for word in [
            "",
            "tetris; rm -rf /",
            "tetris && id",
            "a b",
            "x'.y",
            "$(id)",
        ] {
            assert!(ssh_word(word, "LUCINA_BROWSER_SSH").is_err(), "{word}");
        }
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(
            shell_quote("'; shutdown now; '"),
            "''\\''; shutdown now; '\\'''"
        );
        assert_eq!(
            shell_quote(r#"{"action":"press","key":"Enter"}"#),
            r#"'{"action":"press","key":"Enter"}'"#
        );
    }

    #[tokio::test]
    async fn an_act_is_two_lines_and_carries_the_version_of_the_tree() {
        let (server, addr) = tree_then_status_act().await;
        let stream = TcpStream::connect(addr).await.unwrap();
        let act = req(json!({
            "action": "act",
            "node_id": "0123456789abcdef",
            "node_action": "click"
        }));
        let out = on_socket(stream, &act, Duration::from_secs(20))
            .await
            .unwrap();
        assert_eq!(out["op"], json!("act"), "the engine echoes the act it ran");
        assert_eq!(out["id"], json!("0123456789abcdef"));
        assert_eq!(out["action"], json!("click"));
        assert_eq!(
            out["version"],
            json!(7),
            "the act carries the version of the tree"
        );
        assert_eq!(
            out["lucinet_tab"]["summary"].as_str().unwrap(),
            "Lucinet tab #1 (https://lucina.test/start) [1 tab open]",
            "the tab is pointed out on every successful action"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_refusal_that_only_says_ok_false_is_a_bad_request() {
        for (answer, why) in [
            (r#"{"ok": false, "error": "no such node"}"#, "no such node"),
            (
                r#"{"ok": false, "why": "the page moved on"}"#,
                "the page moved on",
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (reader, mut writer) = tokio::io::split(stream);
                let mut line = String::new();
                BufReader::new(reader).read_line(&mut line).await.unwrap();
                writer
                    .write_all(format!("{answer}\n").as_bytes())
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
            assert_eq!(e, Error::BrowserBadRequest(why.to_owned()));
            assert_eq!(e.code(), "bad_request");
            server.await.unwrap();
        }
    }

    #[test]
    fn the_ssh_route_runs_one_lucinet_ctl_subcommand() {
        let cmd = |body: Value| req(body).ctl_command();
        assert_eq!(
            cmd(json!({"action": "status"})),
            "/usr/local/bin/lucinet-ctl --json status"
        );
        assert_eq!(
            cmd(json!({"action": "tree"})),
            "/usr/local/bin/lucinet-ctl --json tree"
        );
        assert_eq!(
            cmd(json!({"action": "find", "query": "wolt", "role": "link", "limit": 12})),
            "/usr/local/bin/lucinet-ctl --json find 'wolt' --role 'link' --limit 12"
        );
        assert_eq!(
            cmd(json!({"action": "find", "query": "wolt"})),
            "/usr/local/bin/lucinet-ctl --json find 'wolt'"
        );
        assert_eq!(
            cmd(json!({
                "action": "act",
                "node_id": "0123456789abcdef",
                "node_action": "type",
                "value": "hei"
            })),
            "/usr/local/bin/lucinet-ctl --json act '0123456789abcdef' 'type' 'hei'"
        );
        assert_eq!(
            cmd(json!({
                "action": "navigate",
                "url": "https://example.com",
                "wait_for": "#main",
                "text": "hei",
                "timeout_ms": 3000
            })),
            "/usr/local/bin/lucinet-ctl --json navigate 'https://example.com' --wait '#main' --text 'hei' --timeout 3000"
        );
        assert_eq!(
            cmd(json!({"action": "reload"})),
            "/usr/local/bin/lucinet-ctl --json reload"
        );
        assert_eq!(
            cmd(json!({"action": "back", "timeout_ms": 1500})),
            "/usr/local/bin/lucinet-ctl --json back --timeout 1500"
        );
        assert_eq!(
            cmd(json!({"action": "wait", "wait_for": "button", "text": "hei", "timeout_ms": 2000})),
            "/usr/local/bin/lucinet-ctl --json wait 'button' 'hei' --timeout 2000"
        );
        assert_eq!(
            cmd(json!({"action": "tabs_list"})),
            "/usr/local/bin/lucinet-ctl --json tabs list"
        );
        assert_eq!(
            cmd(json!({"action": "tabs_new"})),
            "/usr/local/bin/lucinet-ctl --json tabs new"
        );
        assert_eq!(
            cmd(json!({"action": "tabs_new", "url": "https://example.com"})),
            "/usr/local/bin/lucinet-ctl --json tabs new 'https://example.com'"
        );
        assert_eq!(
            cmd(json!({"action": "tabs_switch", "tab_id": "7"})),
            "/usr/local/bin/lucinet-ctl --json tabs switch 7"
        );
        assert_eq!(
            cmd(json!({"action": "tabs_close", "tab_id": "7"})),
            "/usr/local/bin/lucinet-ctl --json tabs close 7"
        );
        assert_eq!(
            cmd(json!({"action": "press", "key": "Enter"})),
            "/usr/local/bin/lucinet-ctl --json press 'Enter'"
        );
        assert_eq!(
            cmd(json!({"action": "screenshot"})),
            "/usr/local/bin/lucinet-ctl --json screenshot '/run/lucina/net/browser-shot.png'"
        );
        assert_eq!(
            cmd(json!({"action": "eval", "expr": "document.title"})),
            "/usr/local/bin/lucinet-ctl --json eval 'document.title'"
        );
        assert_eq!(
            cmd(json!({"action": "inspect", "x": 12, "y": 34})),
            "/usr/local/bin/lucinet-ctl --json inspect --at 12,34"
        );
        assert_eq!(
            cmd(json!({"action": "inspect", "selector": "a", "limit": 5})),
            "/usr/local/bin/lucinet-ctl --json inspect --selector 'a' --limit 5"
        );
        assert_eq!(
            cmd(json!({"action": "inspect", "overlays": true})),
            "/usr/local/bin/lucinet-ctl --json inspect --overlays"
        );
        assert_eq!(
            cmd(json!({"action": "click_at", "x": 1, "y": 2})),
            "/usr/local/bin/lucinet-ctl --json click-at 1 2"
        );
        assert_eq!(
            cmd(json!({"action": "console", "limit": 20})),
            "/usr/local/bin/lucinet-ctl --json console --limit 20"
        );
        // A quote in typed text cannot end the word it is in.
        assert_eq!(
            cmd(json!({"action": "eval", "expr": "'; shutdown now; '"})),
            "/usr/local/bin/lucinet-ctl --json eval ''\\''; shutdown now; '\\'''"
        );
    }

    #[test]
    fn ssh_goes_to_the_bare_host_when_no_user_is_named() {
        // Her PC's own `~/.ssh/config` names the account and its key, so forcing
        // `tetris@tetris` would fail the very host this is meant to reach.
        let bare = BrowserEndpoint::Ssh {
            host: "tetris".to_owned(),
            user: None,
        };
        assert_eq!(bare.ssh_destination().unwrap(), "tetris");
        let named = BrowserEndpoint::Ssh {
            host: "tetris".to_owned(),
            user: Some("nez".to_owned()),
        };
        assert_eq!(named.ssh_destination().unwrap(), "nez@tetris");
        // With no user named the environment leaves the route bare too.
        let e = BrowserEndpoint::from_lookup(env(&[("LUCINA_BROWSER_SSH", "tetris")]));
        assert!(matches!(e, BrowserEndpoint::Ssh { user: None, .. }));
        assert_eq!(e.ssh_destination().unwrap(), "tetris");
        let e = BrowserEndpoint::from_lookup(env(&[
            ("LUCINA_BROWSER_SSH", "tetris"),
            ("LUCINA_BROWSER_SSH_USER", "nez"),
        ]));
        assert_eq!(e.ssh_destination().unwrap(), "nez@tetris");
        // A name that is not a bare word is refused, not handed to the shell.
        let bad_host = BrowserEndpoint::Ssh {
            host: "tetris; rm -rf /".to_owned(),
            user: None,
        };
        assert!(bad_host.ssh_destination().is_err());
        let bad_user = BrowserEndpoint::Ssh {
            host: "tetris".to_owned(),
            user: Some("nez && id".to_owned()),
        };
        assert!(bad_user.ssh_destination().is_err());
        // The other routes run no command at all.
        assert!(BrowserEndpoint::Missing(NO_ENDPOINT.to_owned())
            .ssh_destination()
            .is_err());
    }

    /// LS-R041: the ssh route passes the clamped timeout, never the raw value it
    /// was handed, so a nonsense `--timeout 0` or a 999999 ms one is out of range
    /// the same way the socket route reads it.
    #[test]
    fn ctl_timeout_is_clamped_to_lucinet_its_own_range() {
        let cmd = |body: Value| req(body).ctl_command();
        assert_eq!(
            cmd(json!({"action": "navigate", "url": "https://example.com", "timeout_ms": 0})),
            "/usr/local/bin/lucinet-ctl --json navigate 'https://example.com' --timeout 1"
        );
        assert_eq!(
            cmd(json!({"action": "back", "timeout_ms": 999_999})),
            "/usr/local/bin/lucinet-ctl --json back --timeout 60000"
        );
        // A wait that carries neither wait_for nor text is refused by validate.
        assert!(req(json!({"action": "wait"})).validate().is_err());
        // But a wait named only by its text still runs, defaulting the mode.
        assert_eq!(
            cmd(json!({"action": "wait", "text": "hei"})),
            "/usr/local/bin/lucinet-ctl --json wait 'text' 'hei'"
        );
        // A find with nothing to look for runs without an empty positional arg.
        assert_eq!(
            cmd(json!({"action": "find"})),
            "/usr/local/bin/lucinet-ctl --json find"
        );
    }

    #[test]
    fn a_limit_out_of_range_is_refused() {
        assert!(req(json!({"action": "find", "limit": 0}))
            .validate()
            .is_err());
        assert!(req(json!({"action": "find", "limit": 257}))
            .validate()
            .is_err());
        assert!(req(json!({"action": "find", "limit": 256}))
            .validate()
            .is_ok());
        assert!(req(json!({"action": "console", "limit": 0}))
            .validate()
            .is_err());
        assert!(req(json!({"action": "console", "limit": 101}))
            .validate()
            .is_err());
        assert!(
            req(json!({"action": "inspect", "x": 1, "y": 2, "limit": 0}))
                .validate()
                .is_err()
        );
        // Unset stays allowed.
        assert!(req(json!({"action": "find", "query": "x"}))
            .validate()
            .is_ok());
    }

    #[test]
    fn a_leading_hyphen_is_not_an_ssh_destination() {
        // No host or user may be read by ssh as an option flag.
        for word in ["-oProxyCommand=id", "-o", "-4", "-6"] {
            assert!(ssh_word(word, "LUCINA_BROWSER_SSH").is_err(), "{word}");
        }
        // A hyphen inside the name is still a name.
        assert_eq!(
            ssh_word("tetris-eu", "LUCINA_BROWSER_SSH").unwrap(),
            "tetris-eu"
        );
    }

    #[tokio::test]
    async fn a_tree_with_a_null_version_is_not_actable() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = tokio::io::split(stream);
            let mut line = String::new();
            BufReader::new(reader).read_line(&mut line).await.unwrap();
            writer
                .write_all(b"{\"ok\": true, \"version\": null}\n")
                .await
                .unwrap();
        });
        let act = req(json!({
            "action": "act",
            "node_id": "0123456789abcdef",
            "node_action": "click"
        }));
        let stream = TcpStream::connect(addr).await.unwrap();
        let e = on_socket(stream, &act, Duration::from_secs(20))
            .await
            .unwrap_err();
        // The tab could not be read either, so the plain variant survives.
        assert_eq!(
            e,
            Error::BrowserUnavailable("Lucinet's tree carried no version for the act".to_owned())
        );
        assert_eq!(e.code(), "browser_unavailable");
        assert_eq!(e.diag_code(), "BROWSER_UNAVAILABLE");
        assert!(
            e.hint().unwrap().contains("browser(action=\"tree\")"),
            "the hint must name the repair: {e:?}"
        );
        server.await.unwrap();
    }

    #[test]
    fn a_status_reply_becomes_a_full_tab_context() {
        let reply = json!({
            "ok": true,
            "url": "https://github.com/trending",
            "title": "Trending · GitHub",
            "tabs": [
                {"id": 3, "title": "Trending · GitHub", "url": "https://github.com/trending", "shown": true},
                {"id": 4, "title": "Inbox", "url": "https://mail.example.com", "shown": false}
            ]
        });
        let tab = LucinetTabContext::from_lucinet_reply(&reply).expect("a status names a tab");
        assert_eq!(tab.active_tab_id, Some(3));
        assert_eq!(tab.title.as_deref(), Some("Trending · GitHub"));
        assert_eq!(tab.tab_count, Some(2));
        assert_eq!(tab.tabs.len(), 2);
        assert!(tab.tabs[0].active && !tab.tabs[1].active);
        assert!(tab.is_complete());
        assert_eq!(
            tab.summary,
            "Lucinet tab #3 \"Trending · GitHub\" (https://github.com/trending) [2 tabs open]"
        );
    }

    #[test]
    fn a_tabs_list_reply_names_the_tabs_it_sees() {
        // A `tabs_list`/`tabs` reply has no shown tab: the first one stands in, so
        // the action still points at a tab without a further probe.
        let reply = json!({
            "ok": true,
            "tabs": [
                {"id": 1, "title": "A", "url": "https://a.example"},
                {"id": 2, "title": "B", "url": "https://b.example"}
            ]
        });
        let tab = LucinetTabContext::from_lucinet_reply(&reply).expect("a tabs list names tabs");
        assert_eq!(tab.tab_count, Some(2));
        assert_eq!(tab.tabs.len(), 2);
        assert_eq!(
            tab.active_tab_id,
            Some(1),
            "with no tab shown the first stands in"
        );
        assert!(tab.is_complete());
    }

    #[test]
    fn a_bare_page_url_is_merged_with_a_probe_that_counts_the_tabs() {
        // A reply that names the page but not the tab count is not enough on its
        // own; a status probe supplies the count and the active id, while the page
        // the action reported is kept.
        let base = LucinetTabContext::from_lucinet_reply(
            &json!({"ok": true, "url": "https://b.example", "title": "B"}),
        )
        .unwrap();
        assert!(
            !base.is_complete(),
            "a bare url with no tab count needs a probe"
        );
        let probe = LucinetTabContext::from_lucinet_reply(&json!({
            "ok": true,
            "tabs": [{"id": 5, "url": "https://b.example"}]
        }))
        .unwrap();
        let merged = merge_ctx(Some(base), Some(probe)).unwrap();
        assert_eq!(merged.tab_count, Some(1));
        assert_eq!(merged.active_tab_id, Some(5));
        assert_eq!(merged.url.as_deref(), Some("https://b.example"));
        assert_eq!(
            merged.title.as_deref(),
            Some("B"),
            "the action's own title wins"
        );
    }

    #[test]
    fn a_reply_with_no_page_and_no_tabs_carries_no_tab_context() {
        assert!(
            LucinetTabContext::from_lucinet_reply(&json!({"ok": true, "version": 7})).is_none()
        );
        assert!(LucinetTabContext::from_lucinet_reply(&json!("not an object")).is_none());
    }

    #[tokio::test]
    async fn a_read_that_names_no_tab_is_probed_on_the_same_socket() {
        // A `find` whose reply carries no tab: `run_browser_on` must still point
        // the tab out, by asking for status on the same connection.
        let (server, addr) = answer_then_status(
            r#"{"ok": true, "op": "find", "nodes": []}"#,
            r#"{"ok": true, "url": "https://lucina.test/start", "title": "Lucina", "tabs": [{"id": 12, "url": "https://lucina.test/start", "shown": true}, {"id": 13, "url": "https://b.example", "shown": false}, {"id": 14, "url": "https://c.example", "shown": false}]}"#,
        )
        .await;
        let out = run_browser_on(
            &BrowserEndpoint::Addr(addr.to_string()),
            "lucina",
            &req(json!({"action": "find", "query": "wolt"})),
        )
        .await
        .unwrap();
        assert_eq!(
            out["lucinet_tab"]["summary"].as_str().unwrap(),
            "Lucinet tab #12 \"Lucina\" (https://lucina.test/start) [3 tabs open]"
        );
        assert_eq!(out["lucinet_tab"]["tab_count"], json!(3));
        // The action's own result is untouched by the probe.
        assert_eq!(out["op"], json!("find"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_failure_names_the_active_lucinet_tab() {
        // The node is gone, but Lucinet is still showing tab #3: the failure must
        // say so, and upgrade to a stable `[BROWSER_*]` code with a repair hint.
        let (server, addr) = answer_then_status(
            r#"{"ok": false, "error": "no such node 0123456789abcdef"}"#,
            r#"{"ok": true, "url": "https://github.com/trending", "title": "Trending", "tabs": [{"id": 3, "url": "https://github.com/trending", "shown": true}]}"#,
        )
        .await;
        let e = run_browser_on(
            &BrowserEndpoint::Addr(addr.to_string()),
            "lucina",
            &req(json!({"action": "find", "query": "wolt"})),
        )
        .await
        .unwrap_err();
        assert_eq!(e.diag_code(), "BROWSER_NODE_NOT_FOUND");
        // The tab is named inside the error the caller reads.
        assert!(e.to_string().contains("in: Lucinet tab #3"), "{e}");
        // Framed as an AI-first diagnostic it also carries the stable code, the
        // expectation and a repair hint that names the very next call.
        let diag = e.to_diagnostic_json();
        let message = diag["error"].as_str().unwrap();
        assert!(message.starts_with("[BROWSER_NODE_NOT_FOUND]"), "{message}");
        assert!(message.contains("in: Lucinet tab #3"), "{message}");
        assert!(message.contains("browser(action=\"tree\")"), "{message}");
        let tab = e.lucinet_tab().expect("the failure carries the tab");
        assert_eq!(tab.active_tab_id, Some(3));
        assert_eq!(diag["code"], json!("BROWSER_NODE_NOT_FOUND"));
        assert_eq!(diag["lucinet_tab"]["active_tab_id"], json!(3));
        server.await.unwrap();
    }

    #[test]
    fn a_browser_code_travels_as_ai_first_json() {
        let e = Error::BrowserBadRequest("no such node 0123456789abcdef".to_owned());
        assert_eq!(e.diag_code(), "BROWSER_NODE_NOT_FOUND");
        assert_eq!(e.code(), "bad_request", "the wire code is unchanged");
        let json = e.to_diagnostic_json();
        let message = json["error"].as_str().unwrap();
        assert!(message.starts_with("[BROWSER_NODE_NOT_FOUND]"), "{message}");
        assert!(message.contains("expected:"), "{message}");
        assert!(message.contains("hint:"), "{message}");
        assert_eq!(json["code"], json!("BROWSER_NODE_NOT_FOUND"));
        assert!(json["expected"].is_string());
        assert!(json["hint"].is_string());
        assert!(json.get("lucinet_tab").is_none(), "no tab was known here");
    }

    #[test]
    fn the_browser_policy_hint_points_at_lucinet() {
        let e = Error::BrowserPolicy;
        assert_eq!(e.diag_code(), "SANDBOX_DENIED");
        assert_eq!(e.code(), "bad_request", "the wire code is unchanged");
        assert!(
            e.hint()
                .unwrap()
                .contains("Use the `browser` tool to drive Lucinet"),
            "{e:?}"
        );
    }

    #[test]
    fn a_status_reply_with_no_tab_list_summarises_the_page_alone() {
        let tab = LucinetTabContext::from_lucinet_reply(&json!({
            "ok": true,
            "url": "https://lucina.test/start"
        }))
        .expect("a url is a tab");
        assert_eq!(tab.active_tab_id, None);
        assert_eq!(tab.tab_count, None);
        assert_eq!(
            tab.summary,
            "Lucinet active tab (https://lucina.test/start)"
        );
    }

    #[test]
    fn a_pretty_printed_ssh_status_is_one_answer() {
        // LS-C026: `lucinet-ctl --json status` on tetris prints its JSON across
        // lines, so reading only the first line handed `parse_answer` a bare `{`
        // and a healthy Lucinet answered "something that is not JSON".
        let stdout = r#"{
  "app": "lucinanet",
  "loading": false,
  "ok": true,
  "pid": 218365,
  "title": "Trending",
  "url": "https://github.com/trending",
  "tabs": [
    {"id": 3, "title": "Trending", "url": "https://github.com/trending", "shown": true},
    {"id": 4, "title": "Inbox", "url": "https://mail.example.com", "shown": false}
  ]
}
"#;
        let (out, tab) = parse_ssh_stdout(stdout).expect("a status is one answer");
        assert_eq!(out["ok"], json!(true));
        assert_eq!(out["pid"], json!(218365));
        let tab = tab.expect("the status names the tabs it sees");
        assert_eq!(tab.active_tab_id, Some(3));
        assert_eq!(tab.title.as_deref(), Some("Trending"));
        assert_eq!(tab.tab_count, Some(2));
        assert_eq!(tab.tabs.len(), 2);
        assert!(tab.is_complete());
        assert_eq!(
            tab.summary,
            "Lucinet tab #3 \"Trending\" (https://github.com/trending) [2 tabs open]"
        );
    }

    #[test]
    fn a_single_line_ssh_answer_is_still_one_answer() {
        let stdout = r#"{"ok": true, "url": "https://lucina.test/start", "title": "Lucina"}"#;
        let (out, tab) = parse_ssh_stdout(stdout).expect("one line is one answer");
        assert_eq!(out["url"], json!("https://lucina.test/start"));
        let tab = tab.expect("a url is a tab");
        assert_eq!(tab.url.as_deref(), Some("https://lucina.test/start"));
        assert_eq!(
            tab.summary,
            "Lucinet active tab \"Lucina\" (https://lucina.test/start)"
        );
        // The newline `lucinet-ctl` closes its answer with is part of the answer.
        let line = format!("{stdout}\n");
        let (again, _) = parse_ssh_stdout(&line).expect("a trailing newline");
        assert_eq!(again["ok"], json!(true));
    }

    #[test]
    fn an_ssh_run_that_printed_nothing_is_not_an_answer() {
        for stdout in ["", "   ", "\n", " \t\n\r "] {
            let failed = parse_ssh_stdout(stdout);
            let (e, tab) = *failed.expect_err("nothing is no answer");
            assert_eq!(
                e,
                Error::BrowserUnavailable("lucinet-ctl printed nothing".to_owned()),
                "{stdout:?}"
            );
            assert!(tab.is_none());
        }
    }

    #[test]
    fn an_ssh_run_printing_prose_is_not_an_answer() {
        let answered = parse_ssh_stdout("lucinet-ctl: unknown command 'status'\n");
        let (e, _) = *answered.expect_err("prose is no answer");
        assert_eq!(
            e,
            Error::BrowserUnavailable("Lucinet answered something that is not JSON".to_owned())
        );
        assert_eq!(e.diag_code(), "BROWSER_UNAVAILABLE");
    }

    #[test]
    fn an_ssh_answer_that_is_not_an_object_is_refused() {
        // LS-R106 F1: one JSON object is the answer, so a top-level array or scalar
        // is refused rather than handed back as a success that names no tab.
        let failed = parse_ssh_stdout(r#"[{"ok": true}]"#);
        let (e, _) = *failed.expect_err("a bare array is no answer");
        assert_eq!(
            e,
            Error::BrowserUnavailable("Lucinet answered something that is not JSON".to_owned())
        );
        assert!(parse_ssh_stdout("true").is_err(), "a scalar is no answer");
    }

    #[test]
    fn a_pretty_printed_ssh_refusal_keeps_its_own_code() {
        // The refusal arrives pretty-printed as well, and it must come back as
        // Lucinet's own `[BROWSER_NODE_NOT_FOUND]`, never as "not JSON".
        let stdout = r#"{
  "ok": false,
  "error": "node not found"
}
"#;
        let answered = parse_ssh_stdout(stdout);
        let (e, tab) = *answered.expect_err("a refusal is no answer");
        assert_eq!(e, Error::BrowserBadRequest("node not found".to_owned()));
        assert_eq!(e.diag_code(), "BROWSER_NODE_NOT_FOUND");
        assert!(tab.is_none(), "the refusal named no tab");
    }

    #[test]
    fn only_lucinas_own_refusal_survives_a_failed_exit() {
        // Lucinet exits non-zero on its own refusal, so the exit code may only
        // describe the failure when stdout is not that refusal.
        let pretty = "{\n  \"ok\": false,\n  \"error\": \"no such tab\"\n}";
        let flat = r#"{"ok": false, "error": "no such tab"}"#;
        assert!(refused_on_stdout(pretty));
        assert!(refused_on_stdout(flat));
        assert!(!refused_on_stdout(""));
        let noise = "kex_exchange_identification: Connection closed by remote host";
        assert!(!refused_on_stdout(noise));
        assert!(!refused_on_stdout(r#"{"ok": true}"#));
        assert!(!refused_on_stdout(r#"{"ok": null}"#));
        assert!(!refused_on_stdout(r#"{"error": "node not found"}"#));
    }
}
