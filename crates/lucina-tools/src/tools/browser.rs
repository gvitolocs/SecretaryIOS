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
use serde_json::{json, Value};

use crate::{schema_for, Ctx, SideEffect, Tool, ToolError, ToolResult};

/// Added to a request's own timeout: opening the socket, and ssh logging in.
const MARGIN_MS: u64 = 15_000;

pub struct BrowserTool;

#[async_trait::async_trait]
impl Tool for BrowserTool {
    fn name(&self) -> &'static str {
        "browser"
    }

    fn description(&self) -> &'static str {
        "Lucinet on your PC (tetris), your own browser, driven directly over its control socket: one call per step, no Cua daemon and no shell round-trip. Use it for anything that happens in the browser on tetris. To look: `status` (is Lucinet up, which page is open, how many tabs), `tree` (the page's nodes, with the node ids `act` needs), `find` (nodes matching `query`, optionally of one `role`), `tabs_list`, `screenshot`, `console`, `inspect` (one node or the pixels x, y). To act: `navigate` (a http:// or https:// url), `back`, `forward`, `reload`, `wait`, `act` (node_action on a node_id: click, type, focus), `tabs_new`, `tabs_switch`, `tabs_close`, `press` (Enter, Escape, Tab, Backspace, an arrow, Space), `click_at` (x, y), `eval` (JavaScript in the page). Look first, then act on what you found: never guess a node id. `timeout_ms` says how long Lucinet may take (1..=60000). While Giuseppe drives your PC from the live view only looking is allowed. This is Lucinet, not the Chromium window of your Linux desktop: for that desktop and its signed-in Chromium window use the `computer` tool, and for a whole job on it action `task`. Never drive Giuseppe's own machines from here."
    }

    fn parameters(&self) -> Value {
        schema_for::<BrowserRequest>()
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::Local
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
        format!("browser {} {}", s("action"), what).trim_end().to_owned()
    }

    async fn call(&self, args: Value, _ctx: &Ctx) -> ToolResult {
        let r: BrowserRequest = super::args(args)?;
        let err = |e: lucina_computer_use::Error| ToolError::new(format!("{}: {e}", e.code()));
        let out = run_browser("lucina", &r).await.map_err(err)?;
        Ok(json!({"action": r.action.as_str(), "result": out}))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{json, Value};

    use super::BrowserTool;
    use crate::{Ctx, SideEffect, Tool, ToolEnv, ToolResult};

    fn ctx(dir: &std::path::Path) -> Ctx {
        Ctx::new(Arc::new(ToolEnv::new(dir, chrono_tz::Europe::Rome)), "web", "s1")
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
        assert_eq!(limit(json!({"action": "navigate", "timeout_ms": 30000})).as_secs(), 45);
        assert_eq!(limit(json!({"action": "navigate", "timeout_ms": 60000})).as_secs(), 75);
        // More than Lucinet accepts: the request itself is clamped to 60 s.
        assert_eq!(limit(json!({"action": "navigate", "timeout_ms": 999999})).as_secs(), 75);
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
        assert_eq!(BrowserTool.summarize(&json!({"action": "status"})), "browser status");
    }

    #[tokio::test]
    async fn a_request_that_is_not_ok_never_reaches_her_pc() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        let e = call(json!({"action": "navigate"}), &c).await.unwrap_err();
        assert!(e.0.contains("url is required"), "{}", e.0);
        let e = call(json!({"action": "press", "key": "ctrl+c"}), &c).await.unwrap_err();
        assert!(e.0.contains("bad_request"), "{}", e.0);
        let e = call(json!({"action": "status", "nope": true}), &c).await.unwrap_err();
        assert!(e.0.contains("invalid arguments"), "{}", e.0);
        let e = call(json!({}), &c).await.unwrap_err();
        assert!(e.0.contains("invalid arguments"), "{}", e.0);
    }
}
