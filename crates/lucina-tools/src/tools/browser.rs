//! `browser`: Lucinet on Lucina's PC (`tetris`), her own browser, driven
//! directly over its `lucina-ax` control socket (crate
//! `lucina_computer_use::browser`): one request per call, no Cua Spaces daemon
//! and no shell round-trip. Registered by the server when
//! `LUCINA_COMPUTER_USE_ENABLED=true`, alongside [`crate::tools::computer`].
//!
//! Looking (`status`, `tree`, `find`, `tabs_list`, `screenshot`, `console`,
//! `inspect`) is allowed while the owner drives her PC from the live view;
//! everything that changes the page waits for him to give it back
//! ([`lucina_computer_use::control`]).
//!
//! Nothing here reaches Giuseppe's own machines: the endpoint is Lucinet on
//! `tetris`, named by the server's environment, not by the caller.

use lucina_computer_use::browser::{
    run_browser, BrowserRequest, DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS,
};
use serde_json::{json, to_value, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

/// Added to a request's own timeout: opening the socket, and ssh logging in.
const MARGIN_MS: u64 = 15_000;

pub struct BrowserTool;

#[async_trait::async_trait]
impl Tool for BrowserTool {
    fn name(&self) -> &'static str {
        "browser"
    }

    fn description(&self) -> &'static str {
        "Lucinet on your PC (tetris), your own browser, driven directly over its control socket: one call per step, no Cua daemon and no shell round-trip. Lucinet IS the browser on her PC: use this tool for every web page. To look: `status` (is Lucinet up, which page is open, how many tabs), `tree` (the page's nodes, with the node ids `act` needs), `find` (nodes matching `query`, optionally of one `role`), `tabs_list`, `screenshot`, `console`, `inspect` (one node or the pixels x, y). To act: `navigate` (a http:// or https:// url), `back`, `forward`, `reload`, `wait`, `act` (node_action on a node_id: click, type, focus), `tabs_new`, `tabs_switch`, `tabs_close`, `press` (Enter, Escape, Tab, Backspace, an arrow, Space), `click_at` (x, y), `eval` (JavaScript in the page). Look first, then act on what you found: never guess a node id. `timeout_ms` says how long Lucinet may take (1..=60000). While Giuseppe drives your PC from the live view only looking is allowed. Use the `computer` tool only for work that is not in the browser: a terminal, files, or a desktop app, and for a whole job on it action `task`. Never drive Giuseppe's own machines from here."
    }

    fn parameters(&self) -> Value {
        schema_for::<BrowserRequest>()
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::Local
    }
    /// Looking (`status`, `tree`, `find`, `tabs_list`, `screenshot`, `console`, `inspect`) and
    /// standing still (`wait`) move nothing; every other answer names the action that did. Each
    /// answer carries the action it ran, so the question is asked of the answer.
    fn outcome(&self, _: &Value, output: &Value) -> CallOutcome {
        if matches!(
            output.get("action").and_then(Value::as_str),
            Some("status")
                | Some("tree")
                | Some("find")
                | Some("tabs_list")
                | Some("screenshot")
                | Some("console")
                | Some("inspect")
                | Some("wait")
        ) {
            CallOutcome::Nothing
        } else {
            CallOutcome::Changed
        }
    }

    /// A call waits for Lucinet's own `timeout_ms` plus the connect, and over
    /// ssh plus the login.
    fn time_limit(&self, args: &Value) -> std::time::Duration {
        let ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .min(MAX_TIMEOUT_MS);
        std::time::Duration::from_millis(ms + MARGIN_MS)
    }

    /// Never the typed text: a summary is read by more than the turn that asked.
    fn summarize(&self, args: &Value) -> String {
        let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("");
        let what = [s("url"), s("query"), s("selector"), s("key"), s("node_id")]
            .into_iter()
            .find(|v| !v.is_empty())
            .unwrap_or("");
        let what: String = what.chars().take(80).collect();
        format!("browser {} {}", s("action"), what)
            .trim_end()
            .to_owned()
    }

    async fn call(&self, args: Value, _ctx: &Ctx) -> ToolResult {
        let r: BrowserRequest = super::args_for::<BrowserRequest>("browser", args)?;
        let out = run_browser("lucina", &r)
            .await
            .map_err(|e| browser_error(&r, e))?;
        Ok(success_json(&r, out))
    }
}

/// A Lucinet failure as an AI-first `[CODE]` diagnostic: the stable code, the
/// message (which already names the active tab), where it happened, and the
/// expectation and hint that repair it.
fn browser_error(r: &BrowserRequest, e: lucina_computer_use::Error) -> ToolError {
    let mut context = json!({"tool": "browser", "action": r.action.as_str()});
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

/// The tool result on success: the action, the Lucinet tab it ran on hoisted to
/// the top so every call points the tab out, and the raw reply under `result`.
fn success_json(r: &BrowserRequest, mut out: Value) -> Value {
    match out.as_object_mut().and_then(|o| o.remove("lucinet_tab")) {
        Some(tab) => json!({
            "action": r.action.as_str(),
            "lucinet_tab": tab,
            "result": out,
        }),
        None => json!({"action": r.action.as_str(), "result": out}),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{json, Value};

    use super::{browser_error, success_json, BrowserTool};
    use crate::{Ctx, SideEffect, Tool, ToolEnv, ToolResult};
    use lucina_computer_use::browser::{BrowserRequest, LucinetTabContext};

    fn ctx(dir: &std::path::Path) -> Ctx {
        Ctx::new(
            Arc::new(ToolEnv::new(dir, chrono_tz::Europe::Rome)),
            "web",
            "s1",
        )
    }

    async fn call(body: Value, c: &Ctx) -> ToolResult {
        BrowserTool.call(body, c).await
    }

    #[test]
    fn schema_lists_every_action_and_field() {
        let s = BrowserTool.parameters().to_string();
        for a in [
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
            assert!(s.contains(&format!("\"{a}\"")), "{a} missing from {s}");
        }
        for field in [
            "action",
            "url",
            "query",
            "role",
            "limit",
            "x",
            "y",
            "selector",
            "overlays",
            "wait_for",
            "text",
            "timeout_ms",
            "node_id",
            "node_action",
            "value",
            "tab_id",
            "key",
            "expr",
        ] {
            assert!(s.contains(&format!("\"{field}\"")), "{field} missing");
        }
        assert!(s.contains("\"required\""), "the action is required");
        assert_eq!(BrowserTool.side_effect(), SideEffect::Local);
        assert!(!BrowserTool.needs_confirmation(&json!({"action": "navigate"})));
        assert!(!BrowserTool.confirm());
    }

    #[test]
    fn a_call_gets_lucinet_own_timeout_plus_the_connect() {
        let limit = |v: Value| BrowserTool.time_limit(&v);
        assert_eq!(limit(json!({"action": "status"})).as_secs(), 25);
        assert_eq!(
            limit(json!({"action": "navigate", "timeout_ms": 30000})).as_secs(),
            45
        );
        assert_eq!(
            limit(json!({"action": "navigate", "timeout_ms": 60000})).as_secs(),
            75
        );
        // More than Lucinet accepts: the request itself is clamped to 60 s.
        assert_eq!(
            limit(json!({"action": "navigate", "timeout_ms": 999999})).as_secs(),
            75
        );
    }

    #[test]
    fn summary_names_the_action_and_never_the_typed_text() {
        let act = json!({
            "action": "act",
            "node_id": "0123456789abcdef",
            "node_action": "type",
            "value": "hunter2",
        });
        assert_eq!(BrowserTool.summarize(&act), "browser act 0123456789abcdef");
        assert!(!BrowserTool.summarize(&act).contains("hunter2"));
        assert_eq!(
            BrowserTool.summarize(&json!({"action": "navigate", "url": "https://example.com"})),
            "browser navigate https://example.com"
        );
        assert_eq!(
            BrowserTool.summarize(&json!({"action": "find", "query": "wolt"})),
            "browser find wolt"
        );
        assert_eq!(
            BrowserTool.summarize(&json!({"action": "status"})),
            "browser status"
        );
    }

    #[tokio::test]
    async fn a_request_that_is_not_ok_never_reaches_her_pc() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        // A local refusal never opens a connection at all, and arrives as a
        // structured `[BROWSER_*]` diagnostic that names what was expected.
        let e = call(json!({"action": "navigate"}), &c).await.unwrap_err();
        assert!(e.0.contains("[BROWSER_BAD_REQUEST]"), "{e}");
        assert!(e.0.contains("url is required"), "{e}");
        assert!(e.0.contains("expected:"), "{e}");
        assert!(e.0.contains("hint:"), "{e}");
        assert_eq!(e.code(), "BROWSER_BAD_REQUEST");
        let e = call(
            json!({"action": "act", "node_action": "click", "node_id": "zz"}),
            &c,
        )
        .await
        .unwrap_err();
        assert!(e.0.contains("[BROWSER_BAD_REQUEST]"), "{e}");
        assert!(e.0.contains("16 lowercase hex characters"), "{e}");
        // A call that is not even a valid request is refused while parsing.
        let e = call(json!({"action": "status", "nope": true}), &c)
            .await
            .unwrap_err();
        assert!(e.0.contains("invalid arguments"), "{e}");
        let e = call(json!({}), &c).await.unwrap_err();
        assert!(e.0.contains("invalid arguments"), "{e}");
    }

    #[test]
    fn a_failure_is_handed_to_the_ai_with_the_tab_and_repair() {
        let r = serde_json::from_value::<BrowserRequest>(json!({"action": "act"})).unwrap();
        // A transport failure with no tab: still a stable code and a hint, and no
        // `lucinet_tab` key at all rather than a null one.
        let plain = lucina_computer_use::Error::BrowserUnavailable(
            "Lucinet did not answer in time".to_string(),
        );
        let e = browser_error(&r, plain);
        assert_eq!(e.code(), "BROWSER_TIMEOUT");
        assert!(e.0.contains("[BROWSER_TIMEOUT]"), "{e}");
        assert!(e.0.contains("hint:"), "{e}");
        assert!(e.to_json()["context"]["action"] == json!("act"));
        assert!(
            e.to_json()["context"].get("lucinet_tab").is_none(),
            "no tab was read, so the key is left out: {}",
            e.to_json()
        );
    }

    #[test]
    fn a_failure_that_knows_the_tab_points_at_it() {
        let r = serde_json::from_value::<BrowserRequest>(json!({"action": "act"})).unwrap();
        let tab = LucinetTabContext {
            active_tab_id: Some(3),
            title: Some("Trending".to_string()),
            url: Some("https://github.com/trending".to_string()),
            tab_count: Some(2),
            tabs: vec![],
            summary: "Lucinet tab #3 \"Trending\" (https://github.com/trending) [2 tabs open]"
                .to_string(),
        };
        let diag = lucina_computer_use::browser::BrowserDiag {
            base: lucina_computer_use::Error::BrowserBadRequest(
                "no such node 0123456789abcdef".to_string(),
            ),
            code: "BROWSER_NODE_NOT_FOUND",
            tab: Some(tab),
            hint: Some("Re-read the tree with browser(action=\"tree\")".to_string()),
            expected: Some("`node_id`: a node still on the page".to_string()),
            reason: "no such node 0123456789abcdef".to_string(),
        };
        let e = browser_error(&r, lucina_computer_use::Error::BrowserDiag(Box::new(diag)));
        // The active tab reaches the model both in the message and as structured
        // context, so it can point the failure at the very tab.
        assert!(e.0.contains("in: Lucinet tab #3"), "{e}");
        let j = e.to_json();
        assert_eq!(j["context"]["lucinet_tab"]["active_tab_id"], json!(3));
        assert_eq!(j["code"], json!("BROWSER_NODE_NOT_FOUND"));
    }

    #[test]
    fn success_hoists_the_tab_and_keeps_every_field_of_the_reply() {
        let r = serde_json::from_value::<BrowserRequest>(json!({"action": "find"})).unwrap();
        let out = json!({
            "ok": true,
            "nodes": [{"id": "abc"}],
            "lucinet_tab": {"active_tab_id": 3, "summary": "Lucinet tab #3 \"T\" [1 tab open]"},
        });
        let v = success_json(&r, out);
        assert_eq!(v["action"], json!("find"));
        assert_eq!(v["lucinet_tab"]["active_tab_id"], json!(3));
        // The reply's own fields survive under `result`, minus the hoisted tab.
        assert_eq!(v["result"]["ok"], json!(true));
        assert_eq!(v["result"]["nodes"][0]["id"], json!("abc"));
        assert!(v["result"].get("lucinet_tab").is_none());
    }
}
