//! AI-first diagnostics for tool errors (LS-C020).
//!
//! Every tool failure carries a stable `UPPER_SNAKE_CASE` code, says what
//! failed and why, in which context, what was received against what was
//! expected, and one concrete repair hint for the very next turn — the Blaze
//! structured-diagnostics / Solid v2 `[CODE]` message standard.
//!
//! `ToolError.0` stays the fully formatted diagnostic string (`[CODE]
//! <message>` plus the `context:` / `expected:` / `hint:` lines that are set),
//! so every existing reader of the message keeps working; `ToolError.1`
//! (a boxed [`Diag`] — kept boxed so `ToolError` stays small enough to return
//! by value) carries the same facts as structured fields for machine
//! consumption ([`ToolError::to_json`]).

use std::borrow::Cow;

use serde_json::{json, Value};

/// The structured half of a [`ToolError`].
#[derive(Debug, Clone, Default)]
pub struct Diag {
    /// Stable machine code, `UPPER_SNAKE_CASE`.
    pub code: Cow<'static, str>,
    /// What failed and why: the root cause, without the `[CODE]` prefix and
    /// without the extra lines.
    pub message: String,
    /// Where it failed: the tool, its action, the active Lucinet tab, ...
    pub context: Option<Value>,
    /// What was passed (never a secret value).
    pub received: Option<Value>,
    /// What was expected: valid variants, type, range, format.
    pub expected: Option<String>,
    /// The concrete next call that repairs it.
    pub hint: Option<String>,
}

impl Diag {
    /// `[CODE] message` plus the `context:` / `expected:` / `hint:` lines that
    /// are set.
    pub fn render(&self) -> String {
        let mut s = format!("[{}] {}", self.code, self.message);
        if let Some(c) = &self.context {
            s.push_str(&format!("\ncontext: {}", compact(c)));
        }
        if let Some(e) = &self.expected {
            s.push_str(&format!("\nexpected: {e}"));
        }
        if let Some(h) = &self.hint {
            s.push_str(&format!("\nhint: {h}"));
        }
        s
    }
}

fn compact(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() <= 400 {
        s
    } else {
        let cut: String = s.chars().take(397).collect();
        format!("{cut}...")
    }
}

/// A tool failure, returned to the model as a JSON object built by
/// [`ToolError::to_json`] (or as `{"error": <the formatted string>}` by older
/// callers reading `.0`).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct ToolError(pub String, pub Box<Diag>);

impl ToolError {
    /// A failure from a plain message: a leading `[CODE]` becomes the code and
    /// the rest the message; otherwise a code is inferred from the wording
    /// ([`infer_code`], `TOOL_ERROR` as the fallback).
    pub fn new(msg: impl Into<String>) -> Self {
        let (code, message) = split_code(&msg.into());
        Self::build(Diag {
            code,
            message,
            ..Diag::default()
        })
    }

    /// A failure with an explicit stable code.
    pub fn diag(code: impl Into<Cow<'static, str>>, msg: impl Into<String>) -> Self {
        Self::build(Diag {
            code: code.into(),
            message: msg.into(),
            ..Diag::default()
        })
    }

    fn build(diag: Diag) -> Self {
        let rendered = diag.render();
        Self(rendered, Box::new(diag))
    }

    /// Where it failed (tool, action, active Lucinet tab, ...).
    pub fn with_context(mut self, v: Value) -> Self {
        self.1.context = Some(v);
        self.0 = self.1.render();
        self
    }

    /// What was passed (never a secret value).
    pub fn with_received(mut self, v: Value) -> Self {
        self.1.received = Some(v);
        self.0 = self.1.render();
        self
    }

    /// What was expected: valid variants, type, range, format.
    pub fn with_expected(mut self, e: impl Into<String>) -> Self {
        self.1.expected = Some(e.into());
        self.0 = self.1.render();
        self
    }

    /// The concrete next call that repairs it.
    pub fn with_hint(mut self, h: impl Into<String>) -> Self {
        self.1.hint = Some(h.into());
        self.0 = self.1.render();
        self
    }

    /// The stable diagnostic code.
    pub fn code(&self) -> &str {
        &self.1.code
    }

    /// The repair hint, when set.
    pub fn hint(&self) -> Option<&str> {
        self.1.hint.as_deref()
    }

    /// `{"error": "<formatted>", "code": ..., "context"?, "received"?,
    /// "expected"?, "hint"?}` — the machine-readable half next to the same
    /// formatted string the model reads.
    pub fn to_json(&self) -> Value {
        let mut o = json!({"error": self.0.clone(), "code": self.1.code.as_ref()});
        if let Some(c) = &self.1.context {
            o["context"] = c.clone();
        }
        if let Some(r) = &self.1.received {
            o["received"] = r.clone();
        }
        if let Some(e) = &self.1.expected {
            o["expected"] = json!(e);
        }
        if let Some(h) = &self.1.hint {
            o["hint"] = json!(h);
        }
        o
    }
}

/// Splits a leading `[CODE]` off a message; without that prefix, infers the
/// code from the wording.
fn split_code(msg: &str) -> (Cow<'static, str>, String) {
    if let Some(rest) = msg.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let cand = &rest[..end];
            if !cand.is_empty()
                && cand
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                return (
                    Cow::Owned(cand.to_owned()),
                    rest[end + 1..].trim_start().to_owned(),
                );
            }
        }
    }
    (infer_code(msg), msg.to_owned())
}

/// The code a plain message most likely describes.
pub fn infer_code(msg: &str) -> Cow<'static, str> {
    let l = msg.to_ascii_lowercase();
    const RULES: &[(&str, &str)] = &[
        ("timed out", "TOOL_TIMEOUT"),
        ("timeout", "TOOL_TIMEOUT"),
        ("unknown tool", "UNKNOWN_TOOL"),
        ("unknown variant", "UNKNOWN_ACTION"),
        ("unknown action", "UNKNOWN_ACTION"),
        ("not found", "NOT_FOUND"),
        ("no such", "NOT_FOUND"),
        ("does not exist", "NOT_FOUND"),
        ("refused", "TOOL_FORBIDDEN"),
        ("denied", "TOOL_FORBIDDEN"),
        ("forbidden", "TOOL_FORBIDDEN"),
        ("not allowed", "TOOL_FORBIDDEN"),
        ("only the owner", "TOOL_FORBIDDEN"),
        ("missing", "MISSING_REQUIRED_ARG"),
        ("required", "MISSING_REQUIRED_ARG"),
        ("unknown field", "INVALID_ARG_VALUE"),
        ("invalid arguments", "INVALID_ARG_VALUE"),
        ("invalid type", "INVALID_ARG_TYPE"),
        ("invalid value", "INVALID_ARG_VALUE"),
        ("invalid", "INVALID_ARG_VALUE"),
        ("unauthorized", "AUTH_REQUIRED"),
        ("not authenticated", "AUTH_REQUIRED"),
        ("refresh token", "AUTH_REQUIRED"),
        ("expired", "AUTH_REQUIRED"),
        ("not configured", "NOT_CONFIGURED"),
        ("not available", "NOT_CONFIGURED"),
        ("is off", "NOT_CONFIGURED"),
        ("unreachable", "UPSTREAM_ERROR"),
        ("unavailable", "UPSTREAM_ERROR"),
        ("connection", "UPSTREAM_ERROR"),
        ("is empty", "INVALID_ARG_VALUE"),
    ];
    for (needle, code) in RULES {
        if l.contains(needle) {
            return Cow::Borrowed(code);
        }
    }
    Cow::Borrowed("TOOL_ERROR")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_keeps_an_explicit_code_and_infers_other_ones() {
        let e = ToolError::new("[BROWSER_NODE_NOT_FOUND] no node with that id on the current tab");
        assert_eq!(e.code(), "BROWSER_NODE_NOT_FOUND");
        assert_eq!(e.1.message, "no node with that id on the current tab");
        assert!(e.0.starts_with("[BROWSER_NODE_NOT_FOUND] "));
        assert_eq!(
            ToolError::new("the tool timed out after 30s").code(),
            "TOOL_TIMEOUT"
        );
        assert_eq!(
            ToolError::new("unknown tool no_such_tool").code(),
            "UNKNOWN_TOOL"
        );
        assert_eq!(
            ToolError::new(
                "invalid arguments: unknown variant `day_r18`, expected one of `day`, `week`"
            )
            .code(),
            "UNKNOWN_ACTION"
        );
        assert_eq!(ToolError::new("no such record").code(), "NOT_FOUND");
        assert_eq!(
            ToolError::new("something else entirely").code(),
            "TOOL_ERROR"
        );
    }

    #[test]
    fn builders_render_lines_and_serialize_the_structured_half() {
        let e = ToolError::diag(
            "MISSING_REQUIRED_ARG",
            "calculator is missing required argument(s): expression",
        )
        .with_context(json!({"tool": "calculator"}))
        .with_received(json!({}))
        .with_expected("field `expression`: a string with the arithmetic expression")
        .with_hint("Call calculator again with {\"expression\": \"1+1\"}.");
        assert!(e
            .0
            .starts_with("[MISSING_REQUIRED_ARG] calculator is missing"));
        assert!(e.0.contains("\ncontext: "));
        assert!(e.0.contains("\nexpected: field `expression`"));
        assert!(e.0.contains("\nhint: Call calculator again"));
        let j = e.to_json();
        assert_eq!(j["error"], e.0.as_str());
        assert_eq!(j["code"], "MISSING_REQUIRED_ARG");
        assert_eq!(j["context"]["tool"], "calculator");
        assert_eq!(j["received"], json!({}));
        assert!(j["expected"].is_string());
        assert!(j["hint"].is_string());
    }

    #[test]
    fn to_json_omits_unset_fields_and_display_has_no_trailing_lines() {
        let e = ToolError::new("query is empty");
        let j = e.to_json();
        assert_eq!(j["code"], "INVALID_ARG_VALUE");
        assert!(j.get("context").is_none());
        assert!(j.get("received").is_none());
        assert!(j.get("expected").is_none());
        assert!(j.get("hint").is_none());
        assert!(!e.0.contains('\n'));
    }
}
