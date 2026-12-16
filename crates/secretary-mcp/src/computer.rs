//! `computer_*` and `android_*`: Lucina's own computers, driven directly by
//! the owner's agents (secretary-server `/v1/computer/*` → Lucina).
//!
//! - `computer_task`: a whole job for Lucina's computer-use engine on her
//!   Linux desktop. A task runs up to 200 s and MCP clients give up near two
//!   minutes, so it starts a job and waits at most `wait_seconds` (≤ 50);
//!   `computer_task_status` waits for it again, `computer_task_cancel` stops it.
//! - `computer_bash` / `computer_screenshot` / `computer_tools` /
//!   `computer_call` on the desktop, and the same four as `android_*` on the
//!   Android sandbox.
//! - `android_ui_tree` / `android_act` / `android_notifications` / `android_mfa`
//!   (crate::android_phone) drive that same Android sandbox natively — by the
//!   phone's own widgets over `adb`, not by a screenshot — over this transport.
//! - `computer_lucina_secret`: one secret of Lucina secrets, typed into one
//!   field of LucinaNet or one window of the tetris desktop through
//!   `/v1/secrets/run`, and asked for with `/v1/secrets/request` when it is not
//!   there yet (docs/lucina-rust/BROWSER-SECRET-FILL.md). The value never comes
//!   back here: only what the fill answers.
//!
//! Scope `computer`, which only the owner grants (consent page or
//! `secretary-mcp token|oauth add-scope`); agent-scoped tokens never get it.
//! The sandboxes are isolated containers with no host mounts, so the tools are
//! annotated as non-destructive, as the owner wants them on "Always allow".
//! While the owner drives a sandbox from the apps' live view, every mutating
//! call is refused (`owner_driving`); screenshots still work.

use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::Method;
use rmcp::model::{ContentBlock, JsonObject};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::backend::{BResult, Backend};
use crate::format;
use crate::tools::{check_text, read_message, ToolError, Tools};

/// Longest a single tool call waits on a job.
pub const MAX_WAIT_SECS: u64 = 50;
const POLL_EVERY: Duration = Duration::from_secs(3);
/// Text returned to the model from one call.
const MAX_TEXT: usize = 12_000;
const CALL_TIMEOUT: Duration = Duration::from_secs(125);

/// Arguments of `computer_task`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskArgs {
    /// The whole job in words, e.g. "open example.com in Chromium and tell me the page title".
    pub task: String,
    /// Seconds to wait for the result before returning the job id (0-50, default 45).
    #[serde(default)]
    pub wait_seconds: Option<u64>,
}

/// Arguments of `computer_task_status` / `computer_task_cancel`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobArgs {
    /// The job id `computer_task` returned.
    pub job_id: String,
    /// `computer_task_status` only: seconds to wait for it to finish (0-50, default 45).
    #[serde(default)]
    pub wait_seconds: Option<u64>,
}

/// Arguments of `computer_bash` / `android_bash`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BashArgs {
    /// One shell command, run as user `cua` inside the sandbox.
    pub command: String,
    /// Seconds before the command is stopped (default: the sandbox's own limit).
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

/// Arguments of `computer_tools` / `android_tools`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolsArgs {
    /// A substring of a tool name, to get the full input schemas of the matching tools.
    #[serde(default)]
    pub name: Option<String>,
}

/// Arguments of `computer_call` / `android_call`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CallArgs {
    /// A driver tool from `computer_tools`, e.g. click, type_text, press_key, scroll, launch_app, get_window_state (web pages: get_window_state, click and type_text on the open Chromium window; see computer_call). The workspace uses Chromium only; never install or launch Firefox. Android is separate.
    pub tool: String,
    /// The tool's arguments. Most take the pid and window_id that a screenshot lists.
    #[serde(default)]
    pub arguments: Option<JsonObject>,
}

/// Arguments of `browser_action`: one step in Lucinet on Lucina's PC (`tetris`).
/// The fields are Lucinet's own (`lucina_computer_use::browser::BrowserRequest`);
/// each one says the action it belongs to, and Lucina refuses what an action does
/// not read.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BrowserArgs {
    /// What to do. Looking: status, tree, find, tabs_list, screenshot, console, inspect. Changing the page: navigate, back, forward, reload, wait, act, tabs_new, tabs_switch, tabs_close, press, click_at, eval.
    pub action: String,
    /// `navigate` (required) and `tabs_new`: the page address, http:// or https://.
    #[serde(default)]
    pub url: Option<String>,
    /// `find`: the words to look for in names and labels.
    #[serde(default)]
    pub query: Option<String>,
    /// `find`: only nodes of one role (button, link, textbox, …).
    #[serde(default)]
    pub role: Option<String>,
    /// `find` (1-256) and `console` (1-100): how many results.
    #[serde(default)]
    pub limit: Option<u32>,
    /// `inspect` and `click_at` (required): a pixel of the page.
    #[serde(default)]
    pub x: Option<i64>,
    /// `inspect` and `click_at` (required): a pixel of the page.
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
    /// How long Lucinet may take, in milliseconds (1-60000, default 10000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// `act` (required): the node id `tree` or `find` answered.
    #[serde(default)]
    pub node_id: Option<String>,
    /// `act` (required): what to do with that node (click, type, focus, …).
    #[serde(default)]
    pub node_action: Option<String>,
    /// `act`: the text `node_action` types or selects.
    #[serde(default)]
    pub value: Option<String>,
    /// `tabs_switch` and `tabs_close` (required): the tab id `tabs_list` answered.
    #[serde(default)]
    pub tab_id: Option<String>,
    /// `press` (required): Enter, Escape, Tab, Backspace, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, Space.
    #[serde(default)]
    pub key: Option<String>,
    /// `eval` (required): the JavaScript expression to run in the page.
    #[serde(default)]
    pub expr: Option<String>,
}

/// One field of the body, as the caller set it: typed text is never trimmed or
/// rewritten on the way.
fn put(v: &mut Value, key: &str, s: Option<&str>) {
    if let Some(s) = s {
        v[key] = json!(s);
    }
}

impl BrowserArgs {
    /// The `POST /v1/computer/browser` body: the action and only what was set.
    /// Lucina checks it again before anything reaches her PC.
    fn body(&self) -> Value {
        let mut v = json!({"action": self.action.trim()});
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
        if let Some(t) = self.timeout_ms {
            v["timeout_ms"] = json!(t.clamp(1, 60_000));
        }
        v
    }

    /// The action and its fields, checked the way Lucina checks them, so a call
    /// that could not work is refused here with what was expected instead of
    /// after a round trip to her PC (LS-C020). Nothing is sent when this fails.
    fn checked(&self) -> Result<(), ToolError> {
        let action = self.action.trim();
        if !BROWSER_ACTIONS.contains(&action) {
            return Err(ToolError::diag(
                "BROWSER_UNKNOWN_ACTION",
                format!("`{action}` is not a browser action; nothing was sent to Lucinet."),
            )
            .with_context(format!("browser_action action={action}"))
            .with_expected(BROWSER_EXPECTED)
            .with_hint(
                "Send one of those as `action`, with only the fields that action reads. \
                 browser_action(action=\"status\") first names the active Lucinet tab.",
            ));
        }
        // Text a locator holds is plain text: Lucinet refuses a control character
        // in it, so the call is refused here with the same words.
        for (field, v) in [
            ("query", self.query.as_deref()),
            ("role", self.role.as_deref()),
            ("node_action", self.node_action.as_deref()),
            ("selector", self.selector.as_deref()),
        ] {
            if let Some(s) = v {
                if s.chars().any(char::is_control) {
                    return Err(browser_bad(
                        field,
                        action,
                        "plain text with no newline, tab or other control character",
                    ));
                }
            }
        }
        match action {
            "navigate" => {
                let url = browser_need(
                    "url",
                    action,
                    self.url.as_deref(),
                    "the page address, http:// or https://",
                )?;
                browser_url_ok(&url, action)?;
            }
            "tabs_new" => {
                if let Some(url) = self.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
                    browser_url_ok(url, action)?;
                }
            }
            "act" => {
                let id = browser_need(
                    "node_id",
                    action,
                    self.node_id.as_deref(),
                    "the 16 lowercase hex characters `tree` or `find` answered",
                )?;
                if id.len() != 16
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(browser_bad(
                        "node_id",
                        action,
                        "16 lowercase hex characters taken from a fresh browser_action(action=\"tree\") or \"find\"",
                    ));
                }
                browser_need(
                    "node_action",
                    action,
                    self.node_action.as_deref(),
                    "what to do with that node (click, type, focus, …)",
                )?;
            }
            "press" => {
                let key = browser_need(
                    "key",
                    action,
                    self.key.as_deref(),
                    &format!("one of {}", BROWSER_KEYS.join(", ")),
                )?;
                if !BROWSER_KEYS.contains(&key.as_str()) {
                    return Err(browser_bad(
                        "key",
                        action,
                        &format!("one of {}", BROWSER_KEYS.join(", ")),
                    ));
                }
            }
            "tabs_switch" | "tabs_close" => {
                let id = browser_need(
                    "tab_id",
                    action,
                    self.tab_id.as_deref(),
                    "the numeric id `tabs_list` answered",
                )?;
                if id.parse::<u64>().is_err() {
                    return Err(browser_bad(
                        "tab_id",
                        action,
                        "a numeric id, e.g. \"3\", taken from browser_action(action=\"tabs_list\")",
                    ));
                }
            }
            "click_at" => {
                if self.x.is_none() || self.y.is_none() {
                    return Err(browser_bad(
                        "x and y",
                        action,
                        "both page pixels, e.g. taken from browser_action(action=\"tree\")",
                    ));
                }
            }
            "eval" => {
                browser_need(
                    "expr",
                    action,
                    self.expr.as_deref(),
                    "the JavaScript expression to run in the page",
                )?;
            }
            "wait" => {
                let has = |v: Option<&str>| v.map(str::trim).is_some_and(|s| !s.is_empty());
                if !has(self.wait_for.as_deref()) && !has(self.text.as_deref()) {
                    return Err(ToolError::diag(
                        "MISSING_REQUIRED_ARG",
                        format!(
                            "`wait` needs `wait_for` or `text`; nothing was sent to Lucinet."
                        ),
                    )
                    .with_context(format!("browser_action action={action}"))
                    .with_expected("`wait_for` (a selector or a node id) or `text` to wait until it appears")
                    .with_hint(
                        "Send one of the two; browser_action(action=\"tree\") gives the node ids and \
                         selectors to wait for.",
                    ));
                }
            }
            "find" | "inspect" => {
                if let Some(l) = self.limit {
                    if !(1..=256).contains(&l) {
                        return Err(browser_bad("limit", action, "1-256"));
                    }
                }
            }
            "console" => {
                if let Some(l) = self.limit {
                    if !(1..=100).contains(&l) {
                        return Err(browser_bad("limit", action, "1-100"));
                    }
                }
            }
            _ => {}
        }
        // `inspect` looks at one thing: a pixel pair, a selector, or what is drawn
        // over a pixel.
        if action == "inspect" {
            if self.x.is_some() || self.y.is_some() {
                if self.x.is_none() || self.y.is_none() {
                    return Err(browser_bad(
                        "x and y",
                        action,
                        "both page pixels, or neither",
                    ));
                }
            } else if self.selector.is_none() && self.overlays != Some(true) {
                return Err(browser_bad(
                    "x, y, selector or overlays",
                    action,
                    "x and y, a `selector`, or `overlays: true`",
                ));
            }
        }
        Ok(())
    }
}

/// The actions `browser_action` takes, as Lucinet reads them.
const BROWSER_ACTIONS: [&str; 19] = [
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
];

/// The keys `press` may send: nothing else reaches the page as a shortcut.
const BROWSER_KEYS: [&str; 9] = [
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

/// What `action` has to be, as Lucina states it.
const BROWSER_EXPECTED: &str = "`action` is one of status, tree, find, tabs_list, screenshot, console, inspect, navigate, back, forward, reload, wait, act, tabs_new, tabs_switch, tabs_close, press, click_at or eval, plus only the fields that action reads";

/// A field `browser_action` needs for one action, trimmed.
fn browser_need(
    field: &str,
    action: &str,
    given: Option<&str>,
    what: &str,
) -> Result<String, ToolError> {
    match given.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Ok(s.to_owned()),
        None => Err(ToolError::diag(
            "MISSING_REQUIRED_ARG",
            format!("`{field}` is required for `{action}`; nothing was sent to Lucinet."),
        )
        .with_context(format!("browser_action action={action}"))
        .with_expected(format!("`{field}`: {what}"))
        .with_hint(format!(
            "Send `{field}` with {what}. browser_action(action=\"status\") first names the tab \
             the call would act on."
        ))),
    }
}

/// A field of `browser_action` whose value Lucinet would refuse.
fn browser_bad(field: &str, action: &str, expected: &str) -> ToolError {
    ToolError::diag(
        "BROWSER_BAD_REQUEST",
        format!("`{field}` is not a value `{action}` accepts; nothing was sent to Lucinet."),
    )
    .with_context(format!("browser_action action={action}"))
    .with_expected(expected)
    .with_hint(format!(
        "Send `{field}` as {expected}, then one action per call: browser_action(action=\"status\") \
         shows the tab and what the page holds."
    ))
}

/// The address an action may open: http or https, and plain text.
fn browser_url_ok(url: &str, action: &str) -> Result<(), ToolError> {
    if url.chars().any(char::is_control) {
        return Err(browser_bad(
            "url",
            action,
            "a plain-text address with no control character",
        ));
    }
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err(browser_bad(
            "url",
            action,
            "an address that starts with http:// or https://",
        ));
    }
    Ok(())
}

/// The Lucinet tab a browser answer happened on, as one line the model reads
/// first: `Lucinet tab #3: "GitHub" — https://github.com/… (4 tabs open)`. Every
/// action names it (LS-C020), so the model always knows which page it acted on.
fn tab_header(tab: &Value) -> Option<String> {
    let id = tab.get("active_tab_id").and_then(Value::as_u64);
    let title = tab
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let url = tab
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty());
    let count = tab.get("tab_count").and_then(Value::as_u64);
    if id.is_none() && title.is_none() && url.is_none() && count.is_none() {
        // Nothing but Lucina's own one-liner: `Lucinet tab #3 "GitHub" (…) [4 tabs open]`.
        return tab
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    let mut out = match id {
        Some(id) => format!("Lucinet tab #{id}"),
        None => "Lucinet active tab".to_owned(),
    };
    if let Some(title) = title {
        out.push_str(&format!(": \"{title}\""));
    }
    if let Some(url) = url {
        out.push_str(&format!(" — {url}"));
    }
    if let Some(count) = count {
        out.push_str(&format!(
            " ({count} {} open)",
            if count == 1 { "tab" } else { "tabs" }
        ));
    }
    Some(out)
}

/// The open tabs, one line each and the active one marked with `*`: what the
/// actions that name a tab answer, so the next `tab_id` is right there.
fn tab_lines(tab: &Value) -> Option<String> {
    let tabs = tab.get("tabs").and_then(Value::as_array)?;
    if tabs.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for t in tabs.iter().take(20) {
        let id = t.get("id").and_then(Value::as_u64);
        let title = t
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let url = t
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mark = if t.get("active").and_then(Value::as_bool).unwrap_or(false) {
            "*"
        } else {
            " "
        };
        let mut line = match id {
            Some(id) => format!("{mark} #{id}"),
            None => format!("{mark} tab"),
        };
        if let Some(title) = title {
            line.push_str(&format!(" \"{title}\""));
        }
        if let Some(url) = url {
            line.push_str(&format!(" — {url}"));
        }
        out.push(line);
    }
    if tabs.len() > 20 {
        out.push(format!("  … {} more tabs", tabs.len() - 20));
    }
    Some(out.join("\n"))
}

/// What `find` matched, one line each: the role, the name, and the node id `act`
/// takes.
fn find_lines(v: &Value) -> Option<String> {
    let hits = v
        .get("matches")
        .and_then(Value::as_array)
        .or_else(|| v.get("nodes").and_then(Value::as_array))?;
    if hits.is_empty() {
        return Some("Nothing on the page matched.".to_owned());
    }
    let mut out = Vec::new();
    for h in hits.iter().take(20) {
        let role = h.get("role").and_then(Value::as_str).unwrap_or("?");
        let name = h
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| h.get("text").and_then(Value::as_str))
            .unwrap_or("");
        let id = h
            .get("node_id")
            .and_then(Value::as_str)
            .or_else(|| h.get("nodeId").and_then(Value::as_str));
        let mut line = format!("- {role}");
        if !name.is_empty() {
            line.push_str(&format!(" \"{name}\""));
        }
        if let Some(id) = id {
            line.push_str(&format!(" (node {id})"));
        }
        out.push(line);
    }
    if hits.len() > 20 {
        out.push(format!("  … {} more matches", hits.len() - 20));
    }
    Some(out.join("\n"))
}

/// The rest of Lucinet's reply as JSON. The tab is left out — the header above
/// names it — and so is a picture, which is a picture block of its own.
fn reply_json(v: &Value) -> String {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("lucinet_tab");
        o.remove("image");
        if o.is_empty() {
            return String::new();
        }
    }
    serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string())
}

/// What Lucinet answered, in words: the tabs of the actions that name one, what
/// `find` matched, and otherwise the reply itself.
fn browser_text(action: &str, v: &Value) -> String {
    let mut out: Vec<String> = Vec::new();
    if matches!(
        action,
        "status" | "tabs_list" | "tabs_new" | "tabs_switch" | "tabs_close"
    ) {
        if let Some(lines) = v.get("lucinet_tab").and_then(tab_lines) {
            out.push(lines);
        }
    }
    if action == "find" {
        if let Some(lines) = find_lines(v) {
            out.push(lines);
        }
    }
    let rest = reply_json(v);
    if !rest.is_empty() {
        out.push(rest);
    }
    if out.is_empty() {
        return "Done.".to_owned();
    }
    out.join("\n")
}

/// No arguments.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoArgs {}

/// The program `secret_run` starts on nezopt (docs/lucina-rust/BROWSER-SECRET-FILL.md).
const FILL: &str = "/home/nez/.local/bin/lucinet-fill";
/// Longest window title `lucinet-fill-secret` decodes and matches.
const MAX_TITLE: usize = 120;
/// Longest click coordinate, pixels on the tetris desktop.
const MAX_COORD: u32 = 4096;

fn default_project() -> String {
    "lucina".to_owned()
}

fn default_environment() -> String {
    "prod".to_owned()
}

fn default_path() -> String {
    "/".to_owned()
}

fn default_target() -> String {
    "lucinanet".to_owned()
}

/// Arguments of `computer_lucina_secret`: one secret of Lucina secrets, typed
/// into one place on tetris. Names and places only — there is no value field
/// and none can be added, `deny_unknown_fields` refuses one.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComputerLucinaSecretArgs {
    /// Secret name (the Infisical key): letters, digits, _ . @ -, 1-256 characters, e.g. AU_UNI_PASSWORD.
    pub name: String,
    /// Infisical project slug or name; default "lucina".
    #[serde(default = "default_project")]
    pub project: String,
    /// Environment slug, e.g. prod; default "prod".
    #[serde(default = "default_environment")]
    pub environment: String,
    /// Folder in the environment, e.g. / or /work; default "/".
    #[serde(default = "default_path")]
    pub path: String,
    /// Where the value goes: "lucinanet", one field of LucinaNet on tetris (the default), or "window", one visible window of the tetris desktop.
    #[serde(default = "default_target")]
    pub target: String,
    /// For target lucinanet, required there: the host of the page, e.g. login.microsoftonline.com. Refused for target window.
    #[serde(default)]
    pub host: Option<String>,
    /// For target lucinanet, required there: the 16 lowercase hexadecimal node id of the field, from `lucinet-ctl tree`. Refused for target window.
    #[serde(default)]
    pub node: Option<String>,
    /// For target window, required there: text a window title contains, 2-120 printable ASCII characters. Matched literally and case-insensitively; more than one match is refused, never guessed. Refused for target lucinanet.
    #[serde(default)]
    pub window_title: Option<String>,
    /// For target window: click there before typing, 0-4096. Both click_x and click_y, or neither. Refused for target lucinanet.
    #[serde(default)]
    pub click_x: Option<u32>,
    /// For target window, with click_x: 0-4096.
    #[serde(default)]
    pub click_y: Option<u32>,
    /// Select the field's current text before typing (default true).
    #[serde(default)]
    pub clear_first: Option<bool>,
    /// Press Enter after typing (default false).
    #[serde(default)]
    pub submit: Option<bool>,
    /// Why this fill happens, 1-500 characters, shown to the owner when the secret has to be requested. Never a value, never a token.
    pub reason: String,
    /// When Lucina secrets does not have the secret yet, ask the owner for it with a secret_request card (default true). False: answer with an error instead.
    #[serde(default)]
    pub request_if_missing: Option<bool>,
    /// Your session or task name, up to 120 characters.
    #[serde(default)]
    pub from: Option<String>,
}

/// A secret name, a project or an environment: letters, digits, `_ . @ -`.
fn name_ok(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'))
}

/// A folder: `/`, `/a/b`, segments like names, at most 512 bytes.
fn folder_ok(s: &str) -> bool {
    let t = s.trim().trim_matches('/');
    if t.is_empty() {
        return true;
    }
    t.len() < 512
        && t.split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != ".." && name_ok(seg, 128))
}

/// The host rule, aligned with `lucinet-fill-secret`: a real dotted hostname —
/// no trailing dot, and at least one dot — except the two single-label hosts it
/// also allows, `localhost` (the http://localhost page) and `data` (a data: test
/// page). A bare label like `intranet` is refused, so a fill cannot name one.
fn host_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 253
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && !s.ends_with('.')
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-'))
        && (s.contains('.') || s == "localhost" || s == "data")
}

/// The node rule of `lucinet-fill`: 16 lowercase hexadecimal digits.
fn node_ok(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A window title: 2-120 printable ASCII characters, nothing else.
fn title_ok(s: &str) -> bool {
    (2..=MAX_TITLE).contains(&s.chars().count())
        && s.chars().all(|c| (32..=126).contains(&(c as u32)))
}

/// URL-safe base64 without padding: `-` and `_` are both characters
/// `plan::check_run` allows, so the title needs no loosening of that check.
fn title_b64(title: &str) -> String {
    URL_SAFE_NO_PAD.encode(title.as_bytes())
}

impl ComputerLucinaSecretArgs {
    /// The settings, checked. The value is not among them and cannot be.
    fn validate(&self) -> Result<(), ToolError> {
        if !name_ok(&self.name, 256) {
            return Err(bad("`name` is 1-256 letters, digits, _ . @ or -"));
        }
        if !name_ok(&self.project, 128) {
            return Err(bad("`project` is 1-128 letters, digits, _ . @ or -"));
        }
        if !name_ok(&self.environment, 128) {
            return Err(bad("`environment` is 1-128 letters, digits, _ . @ or -"));
        }
        if !folder_ok(&self.path) {
            return Err(bad("`path` is a folder like / or /work"));
        }
        match self.target.as_str() {
            "lucinanet" => {
                if self.window_title.is_some() {
                    return Err(bad("`window_title` is for target window"));
                }
                if self.click_x.is_some() || self.click_y.is_some() {
                    return Err(bad("`click_x` and `click_y` are for target window"));
                }
                if !self.node.as_deref().is_some_and(node_ok) {
                    return Err(bad(
                        "`node` is the 16 lowercase hexadecimal id of the field",
                    ));
                }
                if !self.host.as_deref().is_some_and(host_ok) {
                    return Err(bad(
                        "`host` is the host of the page, e.g. login.microsoftonline.com",
                    ));
                }
            }
            "window" => {
                if self.node.is_some() || self.host.is_some() {
                    return Err(bad("`node` and `host` are for target lucinanet"));
                }
                if !self.window_title.as_deref().is_some_and(title_ok) {
                    return Err(bad("`window_title` is 2-120 printable characters"));
                }
                match (self.click_x, self.click_y) {
                    (Some(x), Some(y)) if x <= MAX_COORD && y <= MAX_COORD => {}
                    (None, None) => {}
                    _ => return Err(bad("`click_x` and `click_y` go together, each 0-4096")),
                }
            }
            _ => return Err(bad("`target` is lucinanet or window")),
        }
        let _ = check_text("reason", &self.reason, 500)?;
        if let Some(f) = &self.from {
            if f.chars().count() > 120 {
                return Err(bad("`from` must be at most 120 characters"));
            }
        }
        Ok(())
    }

    /// The program and its arguments for `/v1/secrets/run`: `lucinet-fill` and
    /// one validated token per setting, and nothing else.
    fn argv(&self) -> Vec<String> {
        let mut argv = vec![FILL.to_owned(), format!("--target={}", self.target)];
        if self.target == "window" {
            argv.push(format!(
                "--window-b64={}",
                title_b64(self.window_title.as_deref().unwrap_or(""))
            ));
            if let (Some(x), Some(y)) = (self.click_x, self.click_y) {
                argv.push(format!("--click={x}:{y}"));
            }
        } else {
            argv.push(format!("--node={}", self.node.as_deref().unwrap_or("")));
            argv.push(format!("--host={}", self.host.as_deref().unwrap_or("")));
        }
        if self.clear_first == Some(false) {
            argv.push("--no-clear".to_owned());
        }
        if self.submit == Some(true) {
            argv.push("--submit".to_owned());
        }
        argv
    }

    /// The two steps `plan::check` wants: which secret to find, and the tool to
    /// run. A name too long for a 240-character line, or one the redactor would
    /// read as a token, gets the name-free step instead — a plan is never a
    /// place for a value, and never a place to argue with the redactor.
    fn plan(&self) -> String {
        let target = if self.target == "window" {
            "the owner's window on tetris"
        } else {
            "LucinaNet on tetris"
        };
        let run = format!(
            "Run lucinet-fill to type it into {target}; the value goes only into its environment."
        );
        let plan = format!("1. Find {} in Lucina secrets.\n2. {run}", self.name);
        if lucina_secrets::plan::check(&plan).is_ok() {
            return plan;
        }
        let unnamed = "1. Find the secret this fill asks for in Lucina secrets.";
        format!("{unnamed}\n2. {run}")
    }
}

pub(crate) fn bad(msg: impl Into<String>) -> ToolError {
    ToolError(read_message(msg.into()))
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(args: &JsonObject) -> Result<T, ToolError> {
    serde_json::from_value(Value::Object(args.clone()))
        .map_err(|e| bad(format!("Invalid arguments: {e}")))
}

pub(crate) fn clip(s: &str) -> String {
    if s.chars().count() <= MAX_TEXT {
        return s.to_owned();
    }
    s.chars().take(MAX_TEXT).collect::<String>() + "\n[truncated]"
}

fn job_id_ok(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn wait(v: Option<u64>) -> Duration {
    Duration::from_secs(v.unwrap_or(45).min(MAX_WAIT_SECS))
}

/// A refusal the model can act on: what the call has to be and what to do
/// instead, so it does not simply repeat it (LS-C020). A refusal that already
/// arrived with Lucina's own diagnostic keeps her code, her `expected` and her
/// `hint` and the tab it happened on; only one with nothing structured in it is
/// answered with the paragraph below.
fn refusal(e: crate::backend::BackendError) -> ToolError {
    if has_diagnostic(&e) {
        return ToolError::from(e);
    }
    match e.code.as_str() {
        "owner_driving" => ToolError::diag(
            "OWNER_DRIVING",
            "The owner is driving this computer from the Secretary app's live view right now. Nothing was done; try again after they give it back (computer_screenshot still works).",
        )
        .with_expected("the sandbox to be free of the apps' live view")
        .with_hint(
            "computer_screenshot still works while the owner drives; every mutating call waits for the give-back.",
        ),
        "busy" => ToolError::diag(
            "BUSY",
            "Lucina's desktop is already running another computer task; wait for it (computer_task_status) or cancel it.",
        )
        .with_expected("no other computer task to be running on the desktop")
        .with_hint("computer_task_status with the job id, or computer_task_cancel to stop it."),
        "quota_exhausted" => ToolError::diag(
            "QUOTA_EXHAUSTED",
            "Lucina's computer-use model is out of quota right now; no task was run. Try again later, or drive the desktop yourself with computer_call.",
        )
        .with_expected("computer-use quota on Lucina's account")
        .with_hint("computer_call drives the desktop directly and does not spend the model's quota."),
        "computer_use_disabled" | "not_enabled" => ToolError::diag(
            "COMPUTER_USE_DISABLED",
            "Lucina's computer-use engine is switched off on this server.",
        )
        .with_expected("the computer-use engine to be enabled on the server")
        .with_hint("Ask the owner to enable it; computer_call and computer_screenshot still work."),
        "job_not_found" => ToolError::diag(
            "JOB_NOT_FOUND",
            "No such computer job (jobs are kept for an hour).",
        )
        .with_expected("a job id computer_task answered within the last hour")
        .with_hint("computer_task starts a new job and answers with its job id."),
        "browser_unavailable" => ToolError::diag(
            "BROWSER_UNAVAILABLE",
            "Lucinet on Lucina's PC (tetris) is not reachable right now (no control socket, or it did not answer); nothing was done. Try again later, or look at her Linux desktop with computer_screenshot.",
        )
        .with_expected("Lucinet's control socket on tetris to be reachable")
        .with_hint(
            "computer_screenshot looks at her Linux desktop instead; try browser_action again later.",
        ),
        _ => e.into(),
    }
}

/// Where a browser step runs, for a refusal that names no tab of its own.
const BROWSER_CONTEXT: &str = "Lucinet on Lucina's PC (tetris), browser_action";

/// Lucina sent a structured diagnostic for this refusal: her own code, or the
/// tab it happened on. Both are hers, so both are kept as they are (LS-C020).
fn has_diagnostic(e: &crate::backend::BackendError) -> bool {
    e.diag_code().is_some_and(|c| !c.is_empty()) || e.lucinet_tab().is_some()
}

/// A refusal of a browser step: Lucina's own code, her `expected` and her `hint`
/// when she sent them, and the Lucinet tab it happened on beside them (LS-C020).
fn browser_refusal(e: crate::backend::BackendError) -> ToolError {
    let mut t = refusal(e);
    if t.0.context.is_none() {
        t = t.with_context(BROWSER_CONTEXT);
    }
    t
}

/// A refusal of `/v1/secrets/*`, in words the model can act on. The message
/// never carries a value: secretary-server redacts what it sends.
fn fill_refusal(e: crate::backend::BackendError) -> ToolError {
    match e.code.as_str() {
        "denied" => ToolError::diag(
            "SECRETS_DENIED",
            "Lucina secrets refused this secret: it is outside her Infisical folder, or its name is refused (a login, sudo or root password). Nothing was typed.",
        )
        .with_expected("a secret name inside Lucina's Infisical folder that is not a login password")
        .with_hint("secret_run lists what is there; ask the owner for a value the folder allows."),
        "unauthorized" => ToolError::diag(
            "SECRETS_UNAUTHORIZED",
            "Infisical refused Lucina secrets' machine identity, so the secret could not be resolved. Nothing was typed; the owner has to fix the grant.",
        )
        .with_expected("Lucina secrets' machine identity to be accepted by Infisical")
        .with_hint("Nothing to retry until the owner fixes the grant; tell him Infisical refused it."),
        "secrets_unconfigured" => ToolError::diag(
            "SECRETS_UNCONFIGURED",
            "Lucina secrets is not configured on this server, so no secret can be resolved. Nothing was typed.",
        )
        .with_expected("Lucina secrets to be configured on the server")
        .with_hint("The owner has to configure it; no call of this tool can work until then."),
        "bad_plan" | "bad_request" => ToolError::diag(
            "SECRETS_BAD_PLAN",
            format!(
                "Lucina secrets refused the plan or the tool ({}). Nothing was typed.",
                e.message
            ),
        )
        .with_expected("a plan and a run this tool builds from its own arguments")
        .with_hint("Send the settings the tool's schema names; the plan is built from them, never typed."),
        _ => e.into(),
    }
}

/// `X-Secretary-Caller: mcp:<name>`: the MCP client, as secretary-server passes it to Lucina.
pub(crate) fn caller_headers(caller: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&format!("mcp:{caller}")) {
        h.insert("x-secretary-caller", v);
    }
    h
}

impl Backend {
    /// A `/v1/computer/*` call named as the MCP client (`X-Secretary-Caller: mcp:<name>`).
    pub async fn computer(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        caller: &str,
    ) -> BResult<Value> {
        self.send_device(method, path, body, CALL_TIMEOUT, caller_headers(caller))
            .await
    }
}

/// The sandbox a tool acts on.
fn sandbox_of(name: &str) -> &'static str {
    if name.starts_with("android_") {
        "android"
    } else {
        "workspace"
    }
}

fn format_job(v: &Value) -> String {
    let id = v["jobId"].as_str().unwrap_or("?");
    let secs = v["elapsedMs"].as_u64().unwrap_or(0) / 1000;
    match v["status"].as_str().unwrap_or("") {
        "running" => format!(
            "Still running on Lucina's desktop (job {id}, {secs} s so far). Call computer_task_status with job_id \"{id}\" to wait for it, or computer_screenshot to watch."
        ),
        "done" => {
            let r = &v["result"];
            let status = r["status"].as_str().unwrap_or("unknown");
            let reply = r["reply"].as_str().unwrap_or("").trim();
            let tools: Vec<&str> = r["executedTools"]
                .as_array()
                .map(|a| a.iter().filter_map(|t| t.as_str().or_else(|| t["name"].as_str())).collect())
                .unwrap_or_default();
            let mut out = format!("Computer task {status} in {secs} s (job {id}).");
            if !tools.is_empty() {
                out.push_str(&format!(" Observed tool calls: {}.", tools.join(", ")));
            }
            if status != "completed" {
                out.push_str(" Not every step was confirmed: check with computer_screenshot.");
            }
            if !reply.is_empty() {
                out.push_str("\n\n");
                out.push_str(&clip(reply));
            }
            out
        }
        "cancelled" => format!("Job {id} was cancelled after {secs} s."),
        _ => {
            let code = v["error"]["code"].as_str().unwrap_or("failed");
            let msg = v["error"]["message"].as_str().unwrap_or("");
            if code == "owner_driving" {
                format!("Job {id} stopped after {secs} s: the owner took over the desktop from the live view.")
            } else {
                format!("Job {id} failed after {secs} s ({code}): {msg}")
            }
        }
    }
}

impl Tools<'_> {
    /// A `/v1/computer/*` call named as the MCP client (`X-Secretary-Caller: mcp:<name>`).
    pub(crate) async fn computer_req(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ToolError> {
        self.app
            .backend
            .computer(method, path, body, &self.caller.name)
            .await
            .map_err(refusal)
    }

    /// Polls a job until it ends or `limit` passes; `tick` runs between polls.
    async fn wait_job(
        &self,
        id: &str,
        limit: Duration,
        tick: &mut (dyn FnMut(u64) + Send),
    ) -> Result<Value, ToolError> {
        let started = Instant::now();
        loop {
            let v = self
                .computer_req(Method::GET, &format!("/v1/computer/task/{id}"), None)
                .await?;
            if v["status"].as_str() != Some("running") || started.elapsed() + POLL_EVERY > limit {
                return Ok(v);
            }
            tokio::time::sleep(POLL_EVERY).await;
            tick(started.elapsed().as_secs());
        }
    }

    /// Every `computer_*` / `android_*` tool, and `browser_action` on Lucinet.
    /// `tick` reports progress while waiting.
    pub async fn computer(
        &self,
        name: &str,
        args: &JsonObject,
        tick: &mut (dyn FnMut(u64) + Send),
    ) -> Result<Vec<ContentBlock>, ToolError> {
        let sandbox = sandbox_of(name);
        let text = |s: String| Ok(vec![ContentBlock::text(s)]);
        match name {
            "computer_task" => {
                let a: TaskArgs = parse(args)?;
                let task = a.task.trim();
                if task.is_empty() || task.chars().count() > 16_000 {
                    return Err(bad("`task` must be 1-16000 characters")
                        .with_context("arguments.task")
                        .with_expected("the whole job in words, 1-16000 characters")
                        .with_hint(
                            "One job per call: say what to do and how the model should know it is done. \
                             wait_seconds (0-50) says how long to wait for the answer.",
                        ));
                }
                let v = self
                    .computer_req(
                        Method::POST,
                        "/v1/computer/task",
                        Some(&json!({"task": task})),
                    )
                    .await?;
                let id = v["jobId"]
                    .as_str()
                    .filter(|i| job_id_ok(i))
                    .ok_or_else(|| {
                        ToolError::diag(
                            "BAD_RESPONSE",
                            "Lucina returned no job id, so the task cannot be waited for.",
                        )
                        .with_expected("a job id from POST /v1/computer/task")
                        .with_hint(
                            "computer_screenshot shows what the desktop is doing; try the task again.",
                        )
                    })?;
                let v = self.wait_job(id, wait(a.wait_seconds), tick).await?;
                text(format_job(&v))
            }
            "computer_task_status" | "computer_task_cancel" => {
                let a: JobArgs = parse(args)?;
                if !job_id_ok(&a.job_id) {
                    return Err(bad("`job_id` is the id computer_task returned")
                        .with_context(format!("arguments.job_id={}", a.job_id))
                        .with_expected("1-64 letters or digits, the id computer_task answered")
                        .with_hint(
                            "computer_task starts a job and answers with its id; \
                             computer_task_status with that id waits for it.",
                        ));
                }
                let v = if name == "computer_task_cancel" {
                    self.computer_req(
                        Method::POST,
                        &format!("/v1/computer/task/{}/cancel", a.job_id),
                        Some(&json!({})),
                    )
                    .await?;
                    self.wait_job(&a.job_id, Duration::from_secs(20), tick)
                        .await?
                } else {
                    self.wait_job(&a.job_id, wait(a.wait_seconds), tick).await?
                };
                text(format_job(&v))
            }
            "computer_bash" | "android_bash" => {
                let a: BashArgs = parse(args)?;
                let cmd = a.command.trim();
                if cmd.is_empty() || cmd.len() > 8000 {
                    return Err(bad("`command` must be 1-8000 bytes")
                        .with_context(format!("{} sandbox", sandbox))
                        .with_expected("one shell command, 1-8000 bytes, run as user `cua`")
                        .with_hint(
                            "Split a longer job into several calls; timeout_seconds (1-110) caps one command.",
                        ));
                }
                let mut body = json!({"sandbox": sandbox, "op": "bash", "command": cmd});
                if let Some(t) = a.timeout_seconds {
                    body["timeoutSecs"] = json!(t.clamp(1, 110));
                }
                let v = self
                    .computer_req(Method::POST, "/v1/computer/call", Some(&body))
                    .await?;
                text(clip(v["text"].as_str().unwrap_or("")))
            }
            "computer_screenshot" | "android_screenshot" => {
                let _: NoArgs = parse(args)?;
                let v = self
                    .computer_req(
                        Method::POST,
                        "/v1/computer/call",
                        Some(&json!({"sandbox": sandbox, "op": "screenshot"})),
                    )
                    .await?;
                let mut out = Vec::new();
                if let (Some(data), mime) = (
                    v["image"]["data"].as_str(),
                    v["image"]["mimeType"].as_str().unwrap_or("image/png"),
                ) {
                    out.push(ContentBlock::image(data, mime));
                }
                out.push(ContentBlock::text(clip(
                    v["text"].as_str().unwrap_or("No window list."),
                )));
                Ok(out)
            }
            "computer_tools" | "android_tools" => {
                let a: ToolsArgs = parse(args)?;
                let mut body = json!({"sandbox": sandbox, "op": "tools"});
                if let Some(n) = a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                    if n.len() > 64 {
                        return Err(bad("`name` is a short substring")
                            .with_context(format!("{} sandbox", sandbox))
                            .with_expected("at most 64 characters, a substring of a tool name")
                            .with_hint(
                                "Leave `name` out to get every tool with its input schema, or \
                                 search for a shorter substring.",
                            ));
                    }
                    body["tool"] = json!(n);
                }
                let v = self
                    .computer_req(Method::POST, "/v1/computer/call", Some(&body))
                    .await?;
                text(clip(v["text"].as_str().unwrap_or("")))
            }
            "computer_call" | "android_call" => {
                let a: CallArgs = parse(args)?;
                let tool = a.tool.trim();
                if tool.is_empty()
                    || tool.len() > 64
                    || !tool.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    return Err(bad("`tool` is a driver tool name from computer_tools")
                        .with_context(format!("{} sandbox", sandbox))
                        .with_expected(
                            "1-64 letters, digits or underscores, a name computer_tools listed",
                        )
                        .with_hint(
                            "computer_tools (or android_tools here) lists the driver tools with their \
                             input schemas; most take the pid and window_id a screenshot shows.",
                        ));
                }
                let body = json!({
                    "sandbox": sandbox,
                    "op": "tool",
                    "tool": tool,
                    "arguments": a.arguments.unwrap_or_default(),
                });
                let v = self
                    .computer_req(Method::POST, "/v1/computer/call", Some(&body))
                    .await?;
                let mut out = Vec::new();
                if let Some(data) = v["image"]["data"].as_str() {
                    out.push(ContentBlock::image(
                        data,
                        v["image"]["mimeType"].as_str().unwrap_or("image/png"),
                    ));
                }
                out.push(ContentBlock::text(clip(
                    v["text"].as_str().unwrap_or("done"),
                )));
                Ok(out)
            }
            "computer_lucina_secret" => {
                let out = self.computer_lucina_secret(args).await?;
                Ok(vec![ContentBlock::text(out)])
            }
            "browser_action" => self.browser_action(args).await,
            // LucinaPhone (crate::android_phone): the same transport, but the
            // phone's own accessibility tree instead of a screenshot.
            "android_ui_tree" | "android_act" | "android_notifications" | "android_mfa" => {
                crate::android_phone::run(self, name, args).await
            }
            _ => Err(crate::tools::unknown_tool(name)),
        }
    }

    /// `browser_action`: one step in Lucinet on Lucina's PC (`tetris`), over
    /// `POST /v1/computer/browser`. Every answer names the active Lucinet tab
    /// first — the owner wants it pointed out on every browser action — and every
    /// refusal says what was expected and what to call next (LS-C020).
    pub async fn browser_action(&self, args: &JsonObject) -> Result<Vec<ContentBlock>, ToolError> {
        let a: BrowserArgs = parse(args)?;
        a.checked()?;
        let v = self
            .app
            .backend
            .computer(
                Method::POST,
                "/v1/computer/browser",
                Some(&a.body()),
                &self.caller.name,
            )
            .await
            .map_err(browser_refusal)?;
        let mut out = Vec::new();
        if let Some(data) = v["image"]["data"].as_str() {
            out.push(ContentBlock::image(
                data,
                v["image"]["mimeType"].as_str().unwrap_or("image/png"),
            ));
        }
        // The tab first, on every success, before what the action answered.
        let mut text = String::new();
        if let Some(header) = v.get("lucinet_tab").and_then(tab_header) {
            text.push_str(&format!("[{header}]\n"));
        }
        text.push_str(&browser_text(a.action.trim(), &v));
        out.push(ContentBlock::text(clip(&text)));
        Ok(out)
    }

    /// `computer_lucina_secret`: one secret of Lucina secrets, typed into one
    /// place on tetris. `/v1/secrets/run` resolves the value and starts
    /// `lucinet-fill` with it in its environment only; when the secret is not
    /// there yet and `request_if_missing` is set (the default), the owner is
    /// asked for it with `/v1/secrets/request` instead. Nothing here holds a
    /// value, not even its length.
    pub async fn computer_lucina_secret(&self, args: &JsonObject) -> Result<String, ToolError> {
        let a: ComputerLucinaSecretArgs = parse(args)?;
        a.validate()?;
        let plan = a.plan();
        let run = a.argv();
        lucina_secrets::plan::check(&plan).map_err(|e| bad(e.0))?;
        lucina_secrets::plan::check_run(&run).map_err(|e| bad(e.0))?;
        let mut body = json!({
            "name": a.name,
            "project": a.project,
            "environment": a.environment,
            "path": a.path,
            "plan": plan,
            "run": run,
            "asking_client": self.caller.name,
        });
        if let Some(f) = &a.from {
            body["from"] = json!(f);
        }
        let run_call = self
            .app
            .backend
            .send_device(
                Method::POST,
                "/v1/secrets/run",
                Some(&body),
                Duration::from_secs(40),
                HeaderMap::new(),
            )
            .await;
        match run_call {
            Ok(v) => Ok(format::computer_lucina_secret(&v)),
            Err(e) if e.code == "secret_not_found" => {
                if !a.request_if_missing.unwrap_or(true) {
                    return Err(ToolError::diag(
                        "SECRET_NOT_FOUND",
                        format!(
                            "`{}` is not in Lucina secrets yet, so nothing was typed. \
                             Ask the owner for it with secret_request, or call this tool again \
                             with request_if_missing.",
                            a.name
                        ),
                    )
                    .with_context(format!("arguments.name={}", a.name))
                    .with_expected(
                        "a secret Lucina already holds, or `request_if_missing` to ask the owner for it",
                    )
                    .with_hint(
                        "Call secret_request with the reason, then run this again once the owner has answered.",
                    ));
                }
                let mut ask = body.clone();
                ask["reason"] = json!(a.reason.trim());
                let r = self
                    .app
                    .backend
                    .send_device(
                        Method::POST,
                        "/v1/secrets/request",
                        Some(&ask),
                        Duration::from_secs(30),
                        HeaderMap::new(),
                    )
                    .await?;
                let asked = format::secret_request(&r);
                Ok(format!(
                    "`{}` is not in Lucina secrets yet, so nothing was typed. {asked} \
                     Once the owner has saved it, call this tool again with the same settings.",
                    a.name
                ))
            }
            Err(e) => Err(fill_refusal(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::{Arc, Mutex};

    use crate::scope::{Caller, CallerKind, Scopes};
    use crate::{App, Config};

    #[test]
    fn jobs_read_well() {
        let running = json!({"jobId": "abc", "status": "running", "elapsedMs": 45000});
        assert!(format_job(&running).contains("computer_task_status"));
        let done = json!({"jobId": "abc", "status": "done", "elapsedMs": 61000,
            "result": {"status": "completed", "reply": "The title is Example Domain.", "executedTools": ["terminal", {"name": "get_desktop_state"}]}});
        let t = format_job(&done);
        assert!(t.contains("completed in 61 s"), "{t}");
        assert!(t.contains("terminal, get_desktop_state"));
        assert!(t.ends_with("The title is Example Domain."));
        let partial = json!({"jobId": "abc", "status": "done", "elapsedMs": 1, "result": {"status": "partial", "reply": ""}});
        assert!(format_job(&partial).contains("computer_screenshot"));
        let stopped = json!({"jobId": "abc", "status": "failed", "elapsedMs": 9000, "error": {"code": "owner_driving", "message": "x"}});
        assert!(format_job(&stopped).contains("took over"));
    }

    #[test]
    fn sandboxes_and_ids() {
        assert_eq!(sandbox_of("android_call"), "android");
        assert_eq!(sandbox_of("computer_call"), "workspace");
        assert!(job_id_ok("0123abcdef"));
        assert!(!job_id_ok("../x"));
        assert!(!job_id_ok(""));
        assert_eq!(wait(Some(500)), Duration::from_secs(MAX_WAIT_SECS));
        assert_eq!(wait(None), Duration::from_secs(45));
    }

    /// LS-C020 (F2): a browser refusal that already arrived with Lucina's own
    /// diagnostic keeps her code, her `expected` and her `hint`, and the tab it
    /// happened on, instead of being flattened into the generic paragraph.
    #[test]
    fn a_browser_refusal_keeps_lucinas_diagnostic_and_tab() {
        let tab = "Lucinet tab #3 \"GitHub\" (https://github.com/nexu/SecretaryIOS) [4 tabs open]";
        let e = crate::backend::BackendError {
            status: 503,
            code: "browser_unavailable".to_owned(),
            message: format!(
                "[BROWSER_TIMEOUT] Lucinet did not answer in time.\nin: {tab}\nexpected: Lucinet to answer within `timeout_ms`\nhint: Retry with a larger `timeout_ms`."
            ),
            retry_after: None,
            diag: Some(Box::new(crate::backend::BackendDiag {
                diag_code: Some("BROWSER_TIMEOUT".to_owned()),
                expected: Some("Lucinet to answer within `timeout_ms`".to_owned()),
                hint: Some("Retry with a larger `timeout_ms`.".to_owned()),
                lucinet_tab: Some(tab.to_owned()),
            })),
        };
        let t = browser_refusal(e);
        // Her code survives the bridge, not the generic `BROWSER_UNAVAILABLE`.
        assert_eq!(t.0.code, "BROWSER_TIMEOUT");
        assert!(t.0.message.contains("Lucinet did not answer in time"));
        // The tab stays visible, and her own wording is not replaced.
        assert!(
            t.0.render().contains("in: Lucinet tab #3"),
            "{}",
            t.0.render()
        );
        assert_eq!(
            t.0.expected.as_deref(),
            Some("Lucinet to answer within `timeout_ms`")
        );
        assert_eq!(
            t.0.hint.as_deref(),
            Some("Retry with a larger `timeout_ms`.")
        );
        assert!(
            !t.0.message.contains("not reachable right now"),
            "the generic paragraph must not be substituted: {}",
            t.0.render()
        );
    }

    /// A refusal that arrived with no diagnostic of hers is still answered with
    /// the paragraph that says what to do about it.
    #[test]
    fn a_browser_refusal_without_a_diagnostic_is_answered_in_words() {
        let e = crate::backend::BackendError {
            status: 503,
            code: "browser_unavailable".to_owned(),
            message: "browser_unavailable".to_owned(),
            retry_after: None,
            diag: None,
        };
        let t = browser_refusal(e);
        assert_eq!(t.0.code, "BROWSER_UNAVAILABLE");
        assert!(
            t.0.message.contains("not reachable right now"),
            "{}",
            t.0.render()
        );
        assert_eq!(t.0.context.as_deref(), Some(BROWSER_CONTEXT));
        assert!(t.0.expected.is_some());
        assert!(t.0.hint.is_some());
    }

    /// A host must be a real dotted name, not a bare label or a trailing dot,
    /// matching `lucinet-fill-secret`; `localhost` and `data` are the exceptions.
    #[test]
    fn a_host_must_be_a_dotted_name() {
        assert!(host_ok("login.microsoftonline.com"));
        assert!(host_ok("a.b-c"));
        assert!(host_ok("localhost"));
        assert!(host_ok("data"));
        assert!(!host_ok("intranet"), "a bare label is refused");
        assert!(!host_ok("example.com."), "a trailing dot is refused");
        assert!(!host_ok(""));
        assert!(!host_ok("Login.microsoftonline.com"));
    }

    /// A valid lucinanet fill: settings only, and never a value.
    fn lucinanet() -> Value {
        json!({
            "name": "AU_UNI_PASSWORD",
            "host": "login.microsoftonline.com",
            "node": "00000000000053a0",
            "reason": "Sign the owner in to his university account."
        })
    }

    /// The same secret into one window of the tetris desktop.
    fn window() -> Value {
        json!({
            "name": "AU_UNI_PASSWORD",
            "target": "window",
            "window_title": "Sign in - Outlook",
            "reason": "Sign the owner in to his university account."
        })
    }

    fn parsed(v: &Value) -> ComputerLucinaSecretArgs {
        parse(v.as_object().unwrap()).unwrap()
    }

    fn parse_err(v: &Value) -> String {
        let res = parse::<ComputerLucinaSecretArgs>(v.as_object().unwrap());
        res.unwrap_err().0.message
    }

    /// One setting of a valid fill, changed.
    fn changed(base: &Value, field: &str, value: Value) -> Value {
        let mut v = base.clone();
        v[field] = value;
        v
    }

    fn refused(v: &Value) -> String {
        parsed(v).validate().unwrap_err().0.message
    }

    #[test]
    fn a_fill_defaults_to_lucinanet() {
        let a = parsed(&lucinanet());
        assert_eq!(a.project, "lucina");
        assert_eq!(a.environment, "prod");
        assert_eq!(a.path, "/");
        assert_eq!(a.target, "lucinanet");
        assert_eq!(a.clear_first, None);
        assert_eq!(a.submit, None);
        assert_eq!(a.request_if_missing, None);
        assert_eq!(a.from, None);
        a.validate().unwrap();
        assert_eq!(
            a.argv(),
            vec![
                "/home/nez/.local/bin/lucinet-fill".to_owned(),
                "--target=lucinanet".to_owned(),
                "--node=00000000000053a0".to_owned(),
                "--host=login.microsoftonline.com".to_owned(),
            ]
        );
        lucina_secrets::plan::check_run(&a.argv()).unwrap();
    }

    #[test]
    fn a_window_fill_carries_the_title_as_base64() {
        let a = parsed(&window());
        a.validate().unwrap();
        assert_eq!(
            a.argv(),
            vec![
                "/home/nez/.local/bin/lucinet-fill".to_owned(),
                "--target=window".to_owned(),
                "--window-b64=U2lnbiBpbiAtIE91dGxvb2s".to_owned(),
            ]
        );
        lucina_secrets::plan::check_run(&a.argv()).unwrap();

        let mut click = window();
        click["click_x"] = json!(120);
        click["click_y"] = json!(240);
        click["clear_first"] = json!(false);
        click["submit"] = json!(true);
        let a = parsed(&click);
        a.validate().unwrap();
        assert_eq!(
            a.argv(),
            vec![
                "/home/nez/.local/bin/lucinet-fill".to_owned(),
                "--target=window".to_owned(),
                "--window-b64=U2lnbiBpbiAtIE91dGxvb2s".to_owned(),
                "--click=120:240".to_owned(),
                "--no-clear".to_owned(),
                "--submit".to_owned(),
            ]
        );
        lucina_secrets::plan::check_run(&a.argv()).unwrap();
    }

    /// URL-safe base64 without padding: `-` and `_` are both characters
    /// `plan::check_run` allows, so a title with punctuation in it stays a
    /// single argument and needs no loosening of that check.
    #[test]
    fn a_title_is_carried_as_url_safe_base64() {
        for title in [
            "Sign in - Outlook",
            "a-b_c.d/e+f",
            "  x  ",
            "Gmail - Inbox (12)",
        ] {
            assert!(title_ok(title), "{title}");
            let b64 = title_b64(title);
            assert!(
                b64.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "{b64} carries only what plan::check_run allows"
            );
            let back = URL_SAFE_NO_PAD.decode(&b64).unwrap();
            assert_eq!(String::from_utf8(back).unwrap(), title);
        }
        assert_eq!(title_b64("Sign in - Outlook"), "U2lnbiBpbiAtIE91dGxvb2s");
    }

    #[test]
    fn good_settings_pass() {
        let mut v = lucinanet();
        v["project"] = json!("lucina");
        v["environment"] = json!("dev");
        v["path"] = json!("/work/lucina");
        v["clear_first"] = json!(false);
        v["submit"] = json!(true);
        v["request_if_missing"] = json!(false);
        v["from"] = json!("task-1");
        assert!(parsed(&v).validate().is_ok(), "{v}");

        let mut w = window();
        w["click_x"] = json!(0);
        w["click_y"] = json!(4096);
        w["clear_first"] = json!(false);
        w["submit"] = json!(true);
        w["request_if_missing"] = json!(true);
        assert!(parsed(&w).validate().is_ok(), "{w}");

        for v in [
            changed(&lucinanet(), "name", json!("A")),
            changed(&lucinanet(), "name", json!("a@b.c-d_1")),
            changed(&lucinanet(), "name", json!("A".repeat(256))),
            changed(&lucinanet(), "node", json!("0".repeat(15) + "f")),
            changed(&lucinanet(), "host", json!("a.b-c")),
            changed(&lucinanet(), "host", json!("localhost")),
            changed(&lucinanet(), "host", json!("data")),
            changed(&window(), "window_title", json!("ab")),
            changed(&window(), "window_title", json!("x".repeat(120))),
        ] {
            assert!(parsed(&v).validate().is_ok(), "{v}");
        }
    }

    #[test]
    fn bad_settings_are_refused() {
        let cases = [
            (changed(&lucinanet(), "name", json!("")), "`name`"),
            (changed(&lucinanet(), "name", json!("a/b")), "`name`"),
            (changed(&lucinanet(), "name", json!("AU UNI")), "`name`"),
            (
                changed(&lucinanet(), "name", json!("A".repeat(257))),
                "`name`",
            ),
            (
                changed(&lucinanet(), "project", json!("lucina;rm")),
                "`project`",
            ),
            (
                changed(&lucinanet(), "environment", json!("")),
                "`environment`",
            ),
            (
                changed(&lucinanet(), "path", json!("/work/../etc")),
                "`path`",
            ),
            (changed(&lucinanet(), "path", json!("/a b")), "`path`"),
            (
                changed(&lucinanet(), "target", json!("browser")),
                "`target`",
            ),
            (changed(&lucinanet(), "node", json!("53a0")), "`node`"),
            (
                changed(&lucinanet(), "node", json!("00000000000053A0")),
                "`node`",
            ),
            (
                changed(&lucinanet(), "host", json!("Login.microsoftonline.com")),
                "`host`",
            ),
            (changed(&lucinanet(), "host", json!("a b")), "`host`"),
            (changed(&lucinanet(), "host", json!("intranet")), "`host`"),
            (
                changed(&lucinanet(), "host", json!("example.com.")),
                "`host`",
            ),
            (
                changed(&window(), "window_title", json!("a")),
                "`window_title`",
            ),
            (
                changed(&window(), "window_title", json!("x".repeat(121))),
                "`window_title`",
            ),
            (
                changed(&window(), "window_title", json!("Sign in\u{7}Outlook")),
                "`window_title`",
            ),
            (
                changed(&window(), "window_title", json!("Sign in\u{2013}Outlook")),
                "`window_title`",
            ),
            (changed(&window(), "reason", json!("")), "`reason`"),
            (changed(&window(), "reason", json!("why\u{1}")), "`reason`"),
            (
                changed(&window(), "reason", json!("w".repeat(501))),
                "`reason`",
            ),
            (changed(&window(), "from", json!("f".repeat(121))), "`from`"),
        ];
        for (v, want) in cases {
            let e = refused(&v);
            assert!(
                e.contains(want),
                "{v} was refused with {e}, not with {want}"
            );
        }

        // The two click coordinates go together, and neither is off the desktop.
        let mut both = window();
        both["click_x"] = json!(1);
        both["click_y"] = json!(4097);
        assert!(refused(&both).contains("`click_x`"));
        let mut x = window();
        x["click_x"] = json!(120);
        assert!(refused(&x).contains("`click_y`"));

        // Each target takes its own settings and refuses the other's.
        let w_node = changed(&window(), "node", json!("00000000000053a0"));
        assert!(refused(&w_node).contains("`node`"), "{w_node}");
        let w_host = changed(&window(), "host", json!("a.b"));
        assert!(refused(&w_host).contains("`host`"), "{w_host}");
        let n_title = changed(&lucinanet(), "window_title", json!("Sign in"));
        assert!(refused(&n_title).contains("`window_title`"), "{n_title}");
        let n_click = changed(&lucinanet(), "click_x", json!(120));
        assert!(refused(&n_click).contains("`click_x`"), "{n_click}");
        let mut bare = lucinanet();
        bare.as_object_mut().unwrap().remove("node");
        assert!(refused(&bare).contains("`node`"));
    }

    /// There is no value field and none can be added: `deny_unknown_fields`
    /// refuses one before anything is sent, and the refusal names no value.
    #[test]
    fn a_value_cannot_be_asked_for() {
        for field in ["value", "secret", "password", "secret_value", "env"] {
            let v = changed(&lucinanet(), field, json!("hunter2-canary"));
            let e = parse_err(&v);
            assert!(e.contains("Invalid arguments"), "{field}: {e}");
            assert!(!e.contains("hunter2"), "{field}: {e}");
        }
        let mut no_name = lucinanet();
        no_name.as_object_mut().unwrap().remove("name");
        assert!(parse_err(&no_name).contains("Invalid arguments"));
        let mut no_reason = window();
        no_reason.as_object_mut().unwrap().remove("reason");
        assert!(parse_err(&no_reason).contains("Invalid arguments"));
        let mut wrong_type = window();
        wrong_type["click_x"] = json!("120");
        assert!(parse_err(&wrong_type).contains("Invalid arguments"));
        wrong_type["click_x"] = json!(1.5);
        assert!(parse_err(&wrong_type).contains("Invalid arguments"));
    }

    #[test]
    fn the_plan_names_the_secret_and_the_tool() {
        for v in [lucinanet(), window()] {
            let p = parsed(&v).plan();
            assert!(p.starts_with("1. "), "{p}");
            assert!(p.contains("\n2. "), "{p}");
            assert!(p.to_lowercase().contains("find"), "{p}");
            assert!(p.to_lowercase().contains("run"), "{p}");
            assert!(p.to_lowercase().contains("lucinet-fill"), "{p}");
            assert!(p.lines().all(|l| l.chars().count() <= 240), "{p}");
            lucina_secrets::plan::check(&p).unwrap();
            for arg in parsed(&v).argv() {
                assert!((1..=200).contains(&arg.len()), "{arg}");
            }
        }

        // A name the redactor reads as a token, or too long for a line, gets the
        // name-free step instead of an argument with the redactor.
        const TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let token = changed(&lucinanet(), "name", json!(TOKEN));
        let p = parsed(&token).plan();
        assert!(!p.contains("ghp_"), "{p}");
        lucina_secrets::plan::check(&p).unwrap();
        let long_name = "A".repeat(256);
        let long = changed(&lucinanet(), "name", json!(long_name.as_str()));
        let p = parsed(&long).plan();
        assert!(!p.contains(&long_name), "{p}");
        assert!(p.lines().all(|l| l.chars().count() <= 240), "{p}");
        lucina_secrets::plan::check(&p).unwrap();
    }

    /// What the mock secretary-server was asked, and what it answers.
    struct Seen {
        calls: Vec<(String, Value)>,
        run: (u16, Value),
        request: (u16, Value),
    }

    impl Seen {
        fn answer(&mut self, which: &str, body: Value) -> (u16, Value) {
            self.calls.push((which.to_owned(), body));
            if which == "run" {
                self.run.clone()
            } else {
                self.request.clone()
            }
        }
    }

    async fn run_route(
        State(seen): State<Arc<Mutex<Seen>>>,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let (status, reply) = seen.lock().unwrap().answer("run", body);
        (StatusCode::from_u16(status).unwrap(), Json(reply))
    }

    async fn request_route(
        State(seen): State<Arc<Mutex<Seen>>>,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let (status, reply) = seen.lock().unwrap().answer("request", body);
        (StatusCode::from_u16(status).unwrap(), Json(reply))
    }

    /// A running mock secretary-server behind a real `Tools`, so the tool is
    /// tested as it runs: no Lucina secrets, no tetris, no value anywhere.
    struct Mock {
        seen: Arc<Mutex<Seen>>,
        app: Arc<App>,
        _dir: tempfile::TempDir,
    }

    impl Mock {
        /// A mock that answers `/v1/secrets/run` with `run_status` and
        /// `run_reply`, and `/v1/secrets/request` with 200 and `asked`.
        async fn start(run_status: u16, run_reply: Value, asked: Value) -> Mock {
            let seen = Arc::new(Mutex::new(Seen {
                calls: Vec::new(),
                run: (run_status, run_reply),
                request: (200, asked),
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = Router::new()
                .route("/v1/secrets/run", post(run_route))
                .route("/v1/secrets/request", post(request_route))
                .with_state(seen.clone());
            tokio::spawn(async move {
                axum::serve(listener, server).await.unwrap();
            });
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("data");
            let mut cfg = Config::new("https://getsecretary.tech", data).unwrap();
            cfg.backend_url = format!("http://{addr}");
            cfg.backend_token = Some("sec_test_device_token".to_owned());
            Mock {
                seen,
                app: App::new(cfg).unwrap(),
                _dir: dir,
            }
        }

        fn calls(&self) -> Vec<(String, Value)> {
            self.seen.lock().unwrap().calls.clone()
        }

        async fn call(&self, args: Value) -> Result<String, ToolError> {
            let caller = Caller {
                name: "claude-code".to_owned(),
                kind: CallerKind::ServiceToken,
                scopes: Scopes::parse_list("computer").unwrap(),
                id: "t1".to_owned(),
                depth: 0,
            };
            let app: &App = &self.app;
            let tools = Tools {
                app,
                caller: &caller,
            };
            let args = args.as_object().unwrap().clone();
            tools.computer_lucina_secret(&args).await
        }
    }

    #[tokio::test]
    async fn a_fill_that_worked_is_answered_in_words() {
        let filled = json!({
            "name": "AU_UNI_PASSWORD",
            "project": "lucina",
            "environment": "prod",
            "path": "/",
            "command": "/home/nez/.local/bin/lucinet-fill",
            "exit": 0,
            "value": "hunter2-canary",
            "output": "{\"ok\":true,\"target\":\"lucinanet\",\"role\":\"password_input\",\"host\":\"login.microsoftonline.com\",\"filled\":true,\"submitted\":false}"
        });
        let m = Mock::start(200, filled, json!({})).await;
        let out = m.call(lucinanet()).await.unwrap();
        assert!(out.contains("AU_UNI_PASSWORD"), "{out}");
        assert!(
            out.contains("LucinaNet on login.microsoftonline.com"),
            "{out}"
        );
        assert!(out.contains("password_input"), "{out}");
        assert!(out.contains("the field is filled"), "{out}");
        assert!(!out.contains("Enter was pressed"), "{out}");
        assert!(!out.contains("never came back"), "{out}");
        assert!(!out.contains("hunter2"), "{out}");

        let calls = m.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "run");
        let body = &calls[0].1;
        assert_eq!(body["name"], json!("AU_UNI_PASSWORD"));
        assert_eq!(body["project"], json!("lucina"));
        assert_eq!(body["environment"], json!("prod"));
        assert_eq!(body["path"], json!("/"));
        assert_eq!(body["asking_client"], json!("claude-code"));
        assert_eq!(body["plan"], json!(parsed(&lucinanet()).plan()));
        assert_eq!(body["run"][0], json!(FILL));
        assert_eq!(body["run"][1], json!("--target=lucinanet"));
        assert_eq!(body["run"][2], json!("--node=00000000000053a0"));
        assert_eq!(body["run"][3], json!("--host=login.microsoftonline.com"));
        let run = body["run"].as_array().unwrap();
        assert_eq!(run.len(), 4);
        assert!(
            body.get("reason").is_none(),
            "the run body carries no reason"
        );
        assert!(body.get("value").is_none());
        assert!(body.get("env").is_none());
    }

    #[tokio::test]
    async fn a_missing_secret_is_asked_for() {
        let missing = json!({"error": {"code": "secret_not_found", "message": "no such secret"}});
        let asked = json!({
            "name": "AU_UNI_PASSWORD",
            "project": "lucina",
            "environment": "prod",
            "path": "/",
            "status": "queued"
        });
        let m = Mock::start(404, missing, asked).await;
        let out = m.call(lucinanet()).await.unwrap();
        assert!(out.contains("AU_UNI_PASSWORD"), "{out}");
        assert!(out.contains("not in Lucina secrets yet"), "{out}");
        assert!(out.contains("Queued"), "{out}");
        assert!(!out.contains("no such secret"), "{out}");

        let calls = m.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "run");
        assert_eq!(calls[1].0, "request");
        let body = &calls[1].1;
        assert_eq!(body["name"], json!("AU_UNI_PASSWORD"));
        assert_eq!(body["project"], json!("lucina"));
        assert_eq!(
            body["reason"],
            json!("Sign the owner in to his university account.")
        );
        assert_eq!(body["plan"], json!(parsed(&lucinanet()).plan()));
        assert_eq!(body["run"][0], json!(FILL));
        assert_eq!(body["asking_client"], json!("claude-code"));
        assert!(body.get("value").is_none());
    }

    #[tokio::test]
    async fn a_missing_secret_can_be_refused_instead_of_asked_for() {
        let missing = json!({"error": {"code": "secret_not_found", "message": "no such secret"}});
        let m = Mock::start(404, missing, json!({})).await;
        let args = changed(&lucinanet(), "request_if_missing", json!(false));
        let e = m.call(args).await.unwrap_err();
        assert!(e.0.message.contains("not in Lucina secrets yet"), "{}", e.0);
        assert!(e.0.message.contains("secret_request"), "{}", e.0);
        let calls = m.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "run");
    }

    #[tokio::test]
    async fn a_fill_that_did_not_happen_is_reported() {
        let ambiguous = json!({
            "name": "AU_UNI_PASSWORD",
            "exit": 1,
            "output": "{\"ok\":false,\"target\":\"window\",\"error\":\"ambiguous_window\",\"why\":\"2 visible windows match that text\"}"
        });
        let m = Mock::start(200, ambiguous, json!({})).await;
        let mut args = window();
        args["click_x"] = json!(120);
        args["click_y"] = json!(240);
        let out = m.call(args).await.unwrap();
        assert!(out.contains("ambiguous_window"), "{out}");
        assert!(out.contains("more than one visible window"), "{out}");
        assert!(out.contains("2 visible windows match that text"), "{out}");
        assert!(out.contains("exit 1"), "{out}");
        assert!(out.contains("never came back"), "{out}");
        assert!(!out.contains("the field is filled"), "{out}");
        let body = &m.calls()[0].1;
        assert_eq!(
            body["run"][2],
            json!("--window-b64=U2lnbiBpbiAtIE91dGxvb2s")
        );
        assert_eq!(body["run"][3], json!("--click=120:240"));

        // A window the fill did find, and a helper that answered nothing at all.
        let found = json!({
            "name": "AU_UNI_PASSWORD",
            "exit": 0,
            "output": "{\"ok\":true,\"target\":\"window\",\"window\":\"Sign in - Outlook\",\"filled\":true,\"submitted\":true}"
        });
        let m = Mock::start(200, found, json!({})).await;
        let out = m.call(window()).await.unwrap();
        assert!(out.contains("the window \"Sign in - Outlook\""), "{out}");
        assert!(out.contains("Enter was pressed"), "{out}");
        // Honest wording: a window fill cannot read the field back, so it never
        // claims the field is filled.
        assert!(!out.contains("the field is filled"), "{out}");
        assert!(out.contains("cannot read the field back"), "{out}");

        // A stray stderr warning before the JSON line does not hide a good fill.
        let noisy = json!({
            "name": "AU_UNI_PASSWORD",
            "exit": 0,
            "output": "Xlib: warning: connection race condition\n{\"ok\":true,\"target\":\"lucinanet\",\"role\":\"password_input\",\"host\":\"login.microsoftonline.com\",\"filled\":true,\"submitted\":false}"
        });
        let m = Mock::start(200, noisy, json!({})).await;
        let out = m.call(lucinanet()).await.unwrap();
        assert!(out.contains("the field is filled"), "{out}");
        assert!(out.contains("password_input"), "{out}");
        assert!(!out.contains("no_answer"), "{out}");

        let silent = json!({"name": "AU_UNI_PASSWORD", "exit": 2, "output": "Connection closed"});
        let m = Mock::start(200, silent, json!({})).await;
        let out = m.call(lucinanet()).await.unwrap();
        assert!(out.contains("no_answer"), "{out}");
        assert!(out.contains("exit 2"), "{out}");
        assert!(out.contains("LucinaNet on tetris"), "{out}");
    }

    #[tokio::test]
    async fn another_refusal_is_words_the_model_can_act_on() {
        let denied = json!({"error": {"code": "denied", "message": "outside her folder"}});
        let m = Mock::start(403, denied, json!({})).await;
        let e = m.call(lucinanet()).await.unwrap_err();
        assert!(e.0.message.contains("Lucina secrets refused"), "{}", e.0);
        assert!(e.0.message.contains("Nothing was typed"), "{}", e.0);
        assert_eq!(m.calls().len(), 1);

        let unauthorized = json!({"error": {"code": "unauthorized"}});
        let m = Mock::start(401, unauthorized, json!({})).await;
        let e = m.call(window()).await.unwrap_err();
        assert!(e.0.message.contains("machine identity"), "{}", e.0);
        assert_eq!(m.calls().len(), 1);

        let unconfigured = json!({"error": {"code": "secrets_unconfigured"}});
        let m = Mock::start(503, unconfigured, json!({})).await;
        let e = m.call(lucinanet()).await.unwrap_err();
        assert!(e.0.message.contains("not configured"), "{}", e.0);
        assert_eq!(m.calls().len(), 1);
    }
}
