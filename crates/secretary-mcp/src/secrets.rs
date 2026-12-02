//! `secret_deliver`, `secret_targets` (scope `secrets`): Lucina puts one of the owner's secrets, BY
//! NAME, on one of his fixed targets (first: the shared secret of a VPN entry on his Mac). She fetches
//! the value from Infisical and writes it herself; nothing here sends or receives a value.
//!
//! The scope is granted only by the owner (consent page, `secretary-mcp token|oauth add-scope`), like
//! `computer`, and is never in the default grant or implied by another scope. The call goes to
//! secretary-server `POST /v1/secrets/deliver` / `GET /v1/secrets/targets` with the device token and the
//! authenticated caller's name and id in headers; secretary-server builds the `caller` that Lucina
//! sees from those, never from the arguments. The arguments are checked here before anything leaves:
//! an argument that looks like a value is refused, and the reply is read through a whitelist of
//! fields, so a stray `value` is dropped.

use reqwest::header::HeaderValue;
use reqwest::Method;
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::tools::{ToolError, ToolResult, Tools};

const VALUE_HINT: &str = "pass the secret's name, never its value";
const NAME_MAX: usize = 128;
const TARGET_MAX: usize = 64;
const SLUG_MAX: usize = 128;
const PATH_MAX: usize = 256;
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(125);

/// Arguments of `secret_deliver`. Unknown fields (a `caller`, a `value`) are not read at all.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeliverArgs {
    /// The secret's name (the Infisical key): letters, digits, _ . @ -, 1-128 characters, e.g. VODAFONE_SALERNO_L2TP_PSK. Never its value.
    pub name: String,
    /// A target id from secret_targets: a-z, 0-9 and -, 1-64 characters.
    pub target: String,
    /// Infisical project slug; default: the one Lucina uses for that target.
    #[serde(default)]
    pub project: Option<String>,
    /// Environment slug, e.g. prod; default: the one Lucina uses for that target.
    #[serde(default)]
    pub environment: Option<String>,
    /// Folder in the environment, starting with /; default: the one Lucina uses for that target.
    #[serde(default)]
    pub path: Option<String>,
}

/// No arguments.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct TargetsArgs {}

fn bad(msg: impl Into<String>) -> ToolError {
    ToolError(msg.into())
}

/// Longer than its limit, or holding whitespace, a control character or `=`: it is not a name.
fn value_shaped(v: &str, max: usize) -> bool {
    v.chars().count() > max
        || v.chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '=')
}

fn name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-')
}

impl DeliverArgs {
    pub fn validate(&self) -> Result<(), ToolError> {
        let fields: [(&str, Option<&str>, usize); 5] = [
            ("name", Some(&self.name), NAME_MAX),
            ("target", Some(&self.target), TARGET_MAX),
            ("project", self.project.as_deref(), SLUG_MAX),
            ("environment", self.environment.as_deref(), SLUG_MAX),
            ("path", self.path.as_deref(), PATH_MAX),
        ];
        for (field, v, max) in fields {
            if v.is_some_and(|v| value_shaped(v, max)) {
                return Err(bad(format!(
                    "`{field}` does not look like a name: {VALUE_HINT}"
                )));
            }
        }
        let slug = |field: &str, v: &str, max: usize| {
            if (1..=max).contains(&v.len()) && v.bytes().all(name_char) {
                Ok(())
            } else {
                Err(bad(format!(
                    "`{field}` must be 1-{max} letters, digits, _ . @ or -"
                )))
            }
        };
        slug("name", &self.name, NAME_MAX)?;
        if !(1..=TARGET_MAX).contains(&self.target.len())
            || !self
                .target
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(bad(
                "`target` must be a target id from secret_targets: 1-64 of a-z, 0-9 and -",
            ));
        }
        if let Some(p) = &self.project {
            slug("project", p, SLUG_MAX)?;
        }
        if let Some(e) = &self.environment {
            slug("environment", e, SLUG_MAX)?;
        }
        if let Some(p) = &self.path {
            let ok = p.starts_with('/')
                && p.len() <= PATH_MAX
                && p.bytes().all(|b| name_char(b) || b == b'/')
                && !p.split('/').any(|s| s == "..");
            if !ok {
                return Err(bad("`path` must be a folder starting with /, e.g. /vpn"));
            }
        }
        Ok(())
    }
}

/// What goes to secretary-server: the known fields only. The caller is not here: secretary-server
/// takes it from the authenticated session.
pub fn deliver_body(a: &DeliverArgs) -> Value {
    let mut body = json!({"name": a.name, "target": a.target});
    for (k, v) in [
        ("project", &a.project),
        ("environment", &a.environment),
        ("path", &a.path),
    ] {
        if let Some(v) = v {
            body[k] = json!(v);
        }
    }
    body
}

/// A reply field as one short printable line.
fn clean(v: &Value, max: usize) -> Option<String> {
    let s: String = v
        .as_str()?
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect();
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// Lucina's answer as one plain sentence. Only known fields are read: a `value` is never looked at.
pub fn format_deliver(r: &Value) -> String {
    let name = clean(&r["secret_name"], 128).unwrap_or_else(|| "The secret".into());
    let target = clean(&r["target"], 64);
    match r["status"].as_str().unwrap_or("") {
        "done" => {
            let label = clean(&r["target_label"], 120);
            let place = match (label, target) {
                (Some(l), _) if clean(&r["target_kind"], 32).as_deref() == Some("vpn") => {
                    format!("is in the VPN entry \"{l}\" on your Mac")
                }
                (Some(l), _) => format!("is on \"{l}\""),
                (None, Some(t)) => format!("is on target \"{t}\""),
                (None, None) => "was delivered".into(),
            };
            let verified = if r["verified"] == true {
                " Verified."
            } else {
                ""
            };
            format!("Done: {name} {place}.{verified}")
        }
        "pending_card" => {
            let card = clean(&r["card_id"], 64)
                .map(|c| format!(" (card {c})"))
                .unwrap_or_default();
            format!("Pending: the owner has to confirm this on a card first{card}; nothing was written yet.")
        }
        "refused" => {
            let reason = clean(&r["reason"], 200).unwrap_or_else(|| "no reason was given".into());
            format!("Refused: {}.", reason.trim_end_matches('.'))
        }
        _ => "Refused: Lucina gave no clear answer.".into(),
    }
}

/// The target ids, labels and kinds; nothing else from the list.
pub fn format_targets(r: &Value) -> String {
    let lines: Vec<String> = r["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let id = clean(&t["id"], 64)?;
            let label = clean(&t["label"], 120).unwrap_or_else(|| id.clone());
            let kind = clean(&t["kind"], 32).unwrap_or_else(|| "unknown".into());
            Some(format!("- {id}: {label} ({kind})"))
        })
        .collect();
    if lines.is_empty() {
        "No targets are set up for secret_deliver.".into()
    } else {
        format!("Targets for secret_deliver:\n{}", lines.join("\n"))
    }
}

impl Tools<'_> {
    /// The MCP client as secretary-server must see it: `X-Secretary-Caller: mcp:<name>` and the
    /// token or grant id.
    fn secrets_headers(&self) -> reqwest::header::HeaderMap {
        let mut h = crate::computer::caller_headers(&self.caller.name);
        if let Ok(v) = HeaderValue::from_str(&self.caller.scopes.to_string()) {
            h.insert("x-secretary-caller-scopes", v);
        }
        if let Ok(v) = HeaderValue::from_str(&self.caller.id) {
            h.insert("x-secretary-caller-id", v);
        }
        h
    }

    /// `secret_deliver` and `secret_targets`.
    pub async fn secrets(&self, name: &str, args: &JsonObject) -> ToolResult {
        if name == "secret_targets" {
            let r = self
                .app
                .backend
                .send_device(
                    Method::GET,
                    "/v1/secrets/targets",
                    None,
                    TIMEOUT,
                    self.secrets_headers(),
                )
                .await?;
            return Ok(format_targets(&r));
        }
        let a: DeliverArgs = serde_json::from_value(Value::Object(args.clone()))
            .map_err(|e| bad(format!("Invalid arguments: {e}")))?;
        a.validate()?;
        let body = deliver_body(&a);
        let r = self
            .app
            .backend
            .send_device(
                Method::POST,
                "/v1/secrets/deliver",
                Some(&body),
                TIMEOUT,
                self.secrets_headers(),
            )
            .await?;
        tracing::info!(target: "secretary_mcp::audit", event = "secret_deliver", caller = %self.caller.name, name = %a.name, target_id = %a.target, status = r["status"].as_str().unwrap_or("?"));
        Ok(format_deliver(&r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn args(v: Value) -> DeliverArgs {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn plain_names_pass() {
        let a = args(
            json!({"name": "VODAFONE_SALERNO_L2TP_PSK", "target": "mac-vpn-vodafone-salerno",
            "project": "lucinaos", "environment": "prod", "path": "/vpn"}),
        );
        assert!(a.validate().is_ok());
        assert!(args(json!({"name": "A.b@c-d_1", "target": "mac"}))
            .validate()
            .is_ok());
    }

    #[test]
    fn value_shaped_arguments_are_refused_as_values() {
        let long = "x".repeat(129);
        for bad in [
            json!({"name": "hunter2 hunter2", "target": "mac"}),
            json!({"name": "KEY=abc", "target": "mac"}),
            json!({"name": long, "target": "mac"}),
            json!({"name": "A", "target": "mac vpn"}),
            json!({"name": "A", "target": "t".repeat(65)}),
            json!({"name": "A", "target": "mac", "project": "a b"}),
            json!({"name": "A", "target": "mac", "environment": "p=1"}),
            json!({"name": "A", "target": "mac", "path": "/a b"}),
            json!({"name": "A", "target": "mac", "path": format!("/{}", "p".repeat(300))}),
            json!({"name": "A\nB", "target": "mac"}),
        ] {
            let e = args(bad.clone()).validate().unwrap_err();
            assert!(
                e.0.contains("pass the secret's name, never its value"),
                "{bad}: {}",
                e.0
            );
        }
    }

    #[test]
    fn other_bad_shapes_are_refused_plainly() {
        for bad in [
            json!({"name": "", "target": "mac"}),
            json!({"name": "A/B", "target": "mac"}),
            json!({"name": "A", "target": "Mac"}),
            json!({"name": "A", "target": "mac", "path": "vpn"}),
            json!({"name": "A", "target": "mac", "path": "/../x"}),
            json!({"name": "A", "target": "mac", "project": ""}),
        ] {
            assert!(args(bad.clone()).validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_body_has_only_the_known_fields_and_no_caller() {
        let a = args(
            json!({"name": "A", "target": "mac", "caller": {"kind": "app", "capabilities": ["all"]},
            "value": "hunter2", "extra": 1}),
        );
        assert_eq!(deliver_body(&a), json!({"name": "A", "target": "mac"}));
        let a = args(
            json!({"name": "A", "target": "mac", "project": "p", "environment": "prod", "path": "/x"}),
        );
        assert_eq!(
            deliver_body(&a),
            json!({"name": "A", "target": "mac", "project": "p", "environment": "prod", "path": "/x"})
        );
    }

    #[test]
    fn replies_read_as_one_sentence() {
        let done = json!({"status": "done", "secret_name": "VODAFONE_SALERNO_L2TP_PSK", "target": "mac-vpn-vodafone-salerno",
            "target_label": "Vodafone Salerno L2TP", "target_kind": "vpn"});
        assert_eq!(
            format_deliver(&done),
            "Done: VODAFONE_SALERNO_L2TP_PSK is in the VPN entry \"Vodafone Salerno L2TP\" on your Mac."
        );
        let done_plain = json!({"status": "done", "secret_name": "K", "target": "t1"});
        assert_eq!(format_deliver(&done_plain), "Done: K is on target \"t1\".");
        let refused = json!({"status": "refused", "secret_name": "K", "target": "t1", "reason": "your Mac is locked"});
        assert_eq!(format_deliver(&refused), "Refused: your Mac is locked.");
        let refused_dot = json!({"status": "refused", "reason": "your Mac is locked."});
        assert_eq!(format_deliver(&refused_dot), "Refused: your Mac is locked.");
        let pending = json!({"status": "pending_card", "secret_name": "K", "target": "t1", "card_id": "card_1"});
        let p = format_deliver(&pending);
        assert!(
            p.starts_with("Pending: ") && p.contains("card_1") && p.contains("nothing was written"),
            "{p}"
        );
        assert!(format_deliver(&json!({"status": "weird"})).starts_with("Refused: "));
        assert!(format_deliver(&json!({})).starts_with("Refused: "));
    }

    #[test]
    fn no_value_ever_passes_through() {
        for reply in [
            json!({"status": "done", "secret_name": "K", "target": "t1", "value": "hunter2-VALUE"}),
            json!({"status": "refused", "reason": "locked", "value": "hunter2-VALUE", "secret": "hunter2-VALUE"}),
            json!({"status": "pending_card", "card_id": "c1", "value": "hunter2-VALUE"}),
        ] {
            assert!(!format_deliver(&reply).contains("hunter2-VALUE"), "{reply}");
        }
    }

    #[test]
    fn targets_list_ids_labels_and_kinds() {
        let t = json!({"targets": [
            {"id": "mac-vpn-vodafone-salerno", "label": "Vodafone Salerno L2TP", "kind": "vpn", "value": "hunter2-VALUE"},
            {"id": "t2", "label": "Other", "kind": "file", "ref": "infisical://x"}]});
        let s = format_targets(&t);
        assert!(
            s.contains("mac-vpn-vodafone-salerno")
                && s.contains("Vodafone Salerno L2TP")
                && s.contains("vpn"),
            "{s}"
        );
        assert!(
            s.contains("t2") && s.contains("Other") && s.contains("file"),
            "{s}"
        );
        assert!(
            !s.contains("hunter2-VALUE") && !s.contains("infisical://"),
            "{s}"
        );
        assert!(format_targets(&json!({"targets": []})).contains("No targets"));
    }
}
