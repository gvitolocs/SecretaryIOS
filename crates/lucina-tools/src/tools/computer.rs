//! `computer`: Lucina's own two computers (Cua spaces): a Linux desktop
//! (browser, terminal, files) and an Android sandbox, by default the
//! `lucina-workspace` and `lucina-android` containers. Registered by the server when
//! `LUCINA_COMPUTER_USE_ENABLED=true` (crate `lucina_computer_use`).
//!
//! The desktop is a machine of her own (not the owner's own computers) and its
//! only browser is Chromium; the sandbox layer refuses Firefox launches and
//! installs.
//!
//! Her PC (`tetris`) is not this desktop: it runs Lucinet, not Chromium, and is
//! driven by the [`super::browser`] tool, straight over Lucinet's own control
//! socket. Anything in the browser on `tetris` goes there, not through a shell
//! command here.
//!
//! `task` hands a whole job to her computer-use engine (Hermes + Cua, capped at
//! 200 s) and returns its receipts; the other actions call the sandbox directly.
//! Nothing here touches the host: the sandboxes have no host mounts and guest
//! paths naming host locations are refused.

use lucina_computer_use::{control, image_of, run_task, text_of, Cancel, Sandbox, SandboxId};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, to_value, Map, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

/// Longest text a call returns to the model.
const MAX_TEXT: usize = 12_000;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    Task,
    Bash,
    Screenshot,
    Tools,
    Tool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Which {
    Workspace,
    Android,
}

#[derive(Deserialize, JsonSchema)]
struct Args {
    /// `task`: describe a whole job in words; your computer-use engine does it on your Linux desktop and reports what it did (best for browsing, downloads, multi-step work). `bash`: one shell command in the sandbox. `screenshot`: what is on the screen now (windows and their state). `tools`: list the desktop's driver tools. `tool`: call one driver tool (click, type_text, press_key, launch_app, get_accessibility_tree; for web pages use get_window_state, click and type_text on the open Chromium window; never open a second browser). Chromium only; never install or launch Firefox. A page on Giuseppe's PC (tetris) is Lucinet's, not this desktop's: use the `browser` tool for those.
    action: Action,
    /// For `task`: the job, e.g. "open example.com and tell me the page title".
    task: Option<String>,
    /// For `bash`: the command (runs as user `cua` inside the sandbox).
    command: Option<String>,
    /// For `tool`: the driver tool name from `tools`.
    tool: Option<String>,
    /// For `tool`: the tool's arguments.
    arguments: Option<Map<String, Value>>,
    /// Which computer: `workspace` (Linux desktop, default) or `android`.
    sandbox: Option<Which>,
}

fn clip(s: String) -> String {
    if s.chars().count() <= MAX_TEXT {
        return s;
    }
    s.chars().take(MAX_TEXT).collect::<String>() + "\n[truncated]"
}

fn need<'a>(v: &'a Option<String>, what: &str) -> Result<&'a str, ToolError> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ToolError::diag(
                "MISSING_REQUIRED_ARG",
                format!("{what} is required for this action"),
            )
            .with_context(json!({"tool": "computer"}))
            .with_expected(format!("a non-empty `{what}` for this action"))
            .with_hint(format!(
                "Call computer again with action set and `{what}` carrying a non-empty value."
            ))
        })
}

/// A `lucina_computer_use` failure as an AI-first `[CODE]` diagnostic: her own
/// stable code (not the lowercase wire code), her message — which already names
/// the active Lucinet tab — where it happened, and the expectation and hint that
/// repair it (LS-C020).
fn computer_error(e: lucina_computer_use::Error) -> ToolError {
    let mut context = json!({"tool": "computer"});
    if let Some(tab) = e.lucinet_tab() {
        if let Ok(v) = to_value(tab) {
            context["lucinet_tab"] = v;
        }
    }
    let mut err = ToolError::diag(e.diag_code(), e.to_string()).with_context(context);
    if let Some(expected) = e.expected() {
        err = err.with_expected(expected);
    }
    if let Some(hint) = e.hint() {
        err = err.with_hint(hint);
    }
    err
}

pub struct ComputerTool;

/// The driver's looking-only tools: the same 18 the live view allows while the owner drives
/// (`lucina-server`'s private `LOOK_TOOLS`), plus the three discovery tools the computer-use crate
/// publishes. `computer` with `action: "tool"` forwards one of these unchanged, so a forwarded look
/// is a read, not an effect.
const LOOK_TOOLS: [&str; 21] = [
    "get_desktop_state",
    "get_screen_size",
    "list_apps",
    "list_windows",
    "get_window_state",
    "get_accessibility_tree",
    "get_cursor_position",
    "get_browser_state",
    "zoom",
    "health_report",
    "get_config",
    "get_guide",
    "list_sessions",
    "get_session",
    "get_session_state",
    "get_recording_state",
    "get_agent_cursor_state",
    "check_permissions",
    "list_spaces",
    "list_tools",
    "stream_endpoint",
];

fn looks_only(tool: &Value) -> bool {
    tool.as_str().is_some_and(|t| LOOK_TOOLS.contains(&t))
}

#[async_trait::async_trait]
impl Tool for ComputerTool {
    fn name(&self) -> &'static str {
        "computer"
    }

    fn description(&self) -> &'static str {
        "Your own computers: a Linux desktop (with Chromium, a terminal and files) and an Android sandbox. Use it yourself whenever a request needs a real browser or desktop: visiting a website, downloading and inspecting a file, filling a web page, checking how something looks. Prefer action `task` for multi-step work; use `bash`, `screenshot` and `tool` for quick direct steps. Nothing here can reach Giuseppe's own machines or files. The desktop is a machine of your own, not Giuseppe's own computers. Its only browser is Chromium, one window already open and signed in to Giuseppe's accounts (Outlook, Google): for web pages use action `tool` with get_window_state on that window, then click, type_text and press_key. Never open a second browser window or an isolated profile, and never install or launch Firefox. Giuseppe's PC (tetris) is not this desktop: it runs Lucinet, not Chromium, and has its own `browser` tool, driven directly over Lucinet's control socket. For anything in the browser on tetris use `browser` (status, find, tree, navigate, act, press, click_at) and never drive it from `bash` or `tool` here. In those signed-in sessions read and navigate freely, but never send email or messages, buy anything, accept terms or change account settings without Giuseppe's explicit OK."
    }

    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::Local
    }
    /// `screenshot` looks at the desktop, `tools` lists what it can do, and `tool` may forward a
    /// driver tool that only looks; a task, a command or a moving driver tool changes the desktop.
    fn outcome(&self, args: &Value, _: &Value) -> CallOutcome {
        match args.get("action").and_then(Value::as_str) {
            Some("screenshot") | Some("tools") => CallOutcome::Nothing,
            // The answer carries the driver's own text, not its kind, so the driver tool's name is
            // read from the arguments the call was built with.
            Some("tool") if looks_only(&args["tool"]) => CallOutcome::Nothing,
            _ => CallOutcome::Changed,
        }
    }

    /// A whole task runs the Jev engine, then Hermes for up to 200 s; a shell command can install something.
    fn time_limit(&self, args: &Value) -> std::time::Duration {
        match args.get("action").and_then(Value::as_str) {
            Some("task") => std::time::Duration::from_secs(330),
            Some("bash") => std::time::Duration::from_secs(120),
            _ => crate::agent::PER_TOOL_TIMEOUT,
        }
    }

    fn summarize(&self, args: &Value) -> String {
        let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("");
        let what = [s("task"), s("command"), s("tool")]
            .into_iter()
            .find(|v| !v.is_empty())
            .unwrap_or("");
        let what: String = what.chars().take(120).collect();
        format!("computer {} {what}", s("action"))
    }

    async fn call(&self, args: Value, _ctx: &Ctx) -> ToolResult {
        let a: Args = super::args_for("computer", args)?;
        let (sb, id) = match a.sandbox.unwrap_or(Which::Workspace) {
            Which::Workspace => (Sandbox::workspace(), SandboxId::Workspace),
            Which::Android => (Sandbox::android(), SandboxId::Android),
        };
        // While the owner drives from the live view, only looking is allowed.
        let mutating = matches!(a.action, Action::Bash | Action::Tool);
        if mutating {
            control().agent_call(id, "lucina").map_err(computer_error)?;
        }
        match a.action {
            Action::Task => {
                let task = need(&a.task, "task")?;
                let r = run_task("lucina", task, &Cancel::new())
                    .await
                    .map_err(computer_error)?;
                Ok(r.to_json())
            }
            Action::Bash => {
                let cmd = need(&a.command, "command")?;
                let r = sb.bash(cmd, None).await.map_err(computer_error)?;
                Ok(json!({"sandbox": sb.space(), "output": clip(text_of(&r))}))
            }
            Action::Screenshot => {
                let r = sb
                    .call_tool("get_desktop_state", json!({}))
                    .await
                    .map_err(computer_error)?;
                Ok(json!({
                    "sandbox": sb.space(),
                    "screen": clip(text_of(&r)),
                    "image": image_of(&r).is_some(),
                }))
            }
            Action::Tools => {
                let r = sb.tools(None).await.map_err(computer_error)?;
                Ok(json!({"sandbox": sb.space(), "tools": clip(text_of(&r))}))
            }
            Action::Tool => {
                let tool = need(&a.tool, "tool")?;
                let r = lucina_computer_use::input::agent_tool(
                    &sb,
                    id,
                    tool,
                    Value::Object(a.arguments.unwrap_or_default()),
                )
                .await
                .map_err(computer_error)?;
                Ok(json!({
                    "sandbox": sb.space(),
                    "result": clip(text_of(&r)),
                    "image": image_of(&r).is_some(),
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucina_computer_use::browser::{BrowserDiag, LucinetTabContext};

    /// 2 Nov 2026: a 30 s cap cut her task off from the chat while Hermes went on driving her desktop.
    #[test]
    fn a_whole_task_gets_its_real_time() {
        let limit = |action: &str| ComputerTool.time_limit(&json!({"action": action}));
        assert!(
            limit("task").as_secs() > 200 + 60,
            "Hermes' own 200 s and the Jev try"
        );
        assert!(
            limit("bash").as_secs() >= 90,
            "the sandbox call's own limit"
        );
        assert_eq!(limit("screenshot"), crate::agent::PER_TOOL_TIMEOUT);
    }

    /// LS-C020: a `computer` failure arrives as Lucina's own `[CODE]` diagnostic,
    /// not as the lowercase wire code with nothing else.
    #[test]
    fn an_owner_driving_refusal_keeps_its_code_and_hint() {
        let e = computer_error(lucina_computer_use::Error::OwnerDriving);
        assert_eq!(e.code(), "OWNER_DRIVING");
        assert!(e.0.starts_with("[OWNER_DRIVING] "), "{e}");
        assert!(e.0.contains("\nhint: "), "{e}");
        assert_eq!(e.to_json()["context"]["tool"], json!("computer"));
    }

    #[test]
    fn a_browser_policy_refusal_keeps_its_code_and_hint() {
        let e = computer_error(lucina_computer_use::Error::BrowserPolicy);
        assert_eq!(e.code(), "SANDBOX_DENIED");
        assert!(e.0.starts_with("[SANDBOX_DENIED] "), "{e}");
        assert!(e.to_json()["hint"].is_string());
    }

    /// The tab a browser failure happened on travels as structured context, next
    /// to the code Lucina chose for it.
    #[test]
    fn a_browser_failure_carries_its_tab_and_repair() {
        let tab = LucinetTabContext {
            active_tab_id: Some(3),
            title: Some("Trending".to_string()),
            url: Some("https://github.com/trending".to_string()),
            tab_count: Some(2),
            tabs: vec![],
            summary: "Lucinet tab #3 \"Trending\" (https://github.com/trending) [2 tabs open]"
                .to_string(),
        };
        let diag = BrowserDiag {
            base: lucina_computer_use::Error::BrowserUnavailable("no answer".to_string()),
            code: "BROWSER_UNAVAILABLE",
            tab: Some(tab),
            hint: Some("Check that Lucinet is running on tetris.".to_string()),
            expected: Some("Lucinet's control socket to answer".to_string()),
            reason: "no answer".to_string(),
        };
        let e = computer_error(lucina_computer_use::Error::BrowserDiag(Box::new(diag)));
        assert_eq!(e.code(), "BROWSER_UNAVAILABLE");
        let j = e.to_json();
        assert_eq!(j["code"], json!("BROWSER_UNAVAILABLE"));
        assert_eq!(j["context"]["tool"], json!("computer"));
        assert_eq!(j["context"]["lucinet_tab"]["active_tab_id"], json!(3));
        assert_eq!(j["hint"], json!("Check that Lucinet is running on tetris."));
        assert_eq!(j["expected"], json!("Lucinet's control socket to answer"));
    }

    /// A missing argument says which one, what it had to be, and the call to make.
    #[test]
    fn a_missing_argument_names_what_is_expected() {
        let e = need(&None::<String>, "task").unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG");
        assert!(e.0.contains("task is required for this action"), "{e}");
        assert!(e.0.contains("\nexpected: a non-empty `task`"), "{e}");
        assert!(e.0.contains("\nhint: Call computer again"), "{e}");
        assert_eq!(e.to_json()["context"]["tool"], json!("computer"));
    }

    #[test]
    fn schema_lists_every_action() {
        let s = ComputerTool.parameters().to_string();
        for a in ["task", "bash", "screenshot", "tools", "tool"] {
            assert!(s.contains(&format!("\"{a}\"")), "{a} missing from {s}");
        }
    }

    #[test]
    fn summary_names_the_action_and_what() {
        let s = ComputerTool.summarize(&json!({"action": "bash", "command": "uname -a"}));
        assert_eq!(s, "computer bash uname -a");
    }

    #[test]
    fn long_output_is_clipped() {
        let out = clip("x".repeat(MAX_TEXT + 10));
        assert!(out.ends_with("[truncated]"));
    }
}
