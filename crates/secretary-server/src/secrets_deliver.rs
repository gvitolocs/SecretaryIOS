//! `POST /v1/secrets/deliver` and `GET /v1/secrets/targets`: the MCP's `secret_deliver` and
//! `secret_targets`, forwarded to Lucina's `/api/secretary/secrets/deliver` and `…/targets`.
//!
//! Authenticated like `/v1/computer/*` (an owner device token: the one the MCP service holds; Lucina's
//! service token is not accepted), and only for an MCP session: the MCP names its authenticated client
//! in `X-Secretary-Caller: mcp:<name>` and `X-Secretary-Caller-Id: <token or grant id>`. Without them
//! (an app, a bare device token) the routes answer 403.
//!
//! What reaches Lucina is built here, not copied: `{name, target, project?, environment?, path?}`
//! after the same checks the MCP makes (an argument that looks like a value is a 400, and nothing is
//! forwarded) plus `caller: {kind: "mcp", name, id, capabilities: ["secrets"]}` from those headers.
//! Any `caller`, `value` or other field in the client's body is dropped. Lucina's reply is passed
//! through a whitelist of fields (`status`, `secret_name`, `target`, `target_label`, `target_kind`,
//! `reason`, `card_id`, `verified`), so a stray `value` never reaches the client.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use secretary_core::Call;
use serde_json::{json, Map, Value};

use crate::error::{ApiError, JsonBody};
use crate::AppState;

type ApiResult = Result<(StatusCode, Json<Value>), ApiError>;

const ID_HEADER: &str = "x-secretary-caller-id";
const VALUE_HINT: &str = "pass the secret's name, never its value";

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "bad_request", msg.into())
}

/// `(name, id)` of the authenticated MCP client, or `None` when the call is not an MCP session.
pub(crate) fn mcp_caller(headers: &HeaderMap) -> Option<(String, String)> {
    let name = crate::computer::caller(headers)
        .strip_prefix("mcp:")?
        .to_owned();
    let id = headers.get(ID_HEADER)?.to_str().ok()?.trim();
    let ok = (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'));
    ok.then(|| (name, id.to_owned()))
}

fn require_mcp(headers: &HeaderMap) -> Result<(String, String), ApiError> {
    mcp_caller(headers).ok_or_else(|| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "secrets are delivered for an MCP client with the `secrets` scope only",
        )
    })
}

fn name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-')
}

/// One string field: absent is `None`; longer than `max`, or with whitespace, a control character
/// or `=`, is a value, not a name.
fn field<'a>(
    m: &'a Map<String, Value>,
    key: &str,
    max: usize,
) -> Result<Option<&'a str>, ApiError> {
    let Some(v) = m.get(key) else { return Ok(None) };
    let s = v
        .as_str()
        .ok_or_else(|| bad(format!("{key}: must be a string")))?;
    if s.chars().count() > max
        || s.chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '=')
    {
        return Err(bad(format!(
            "{key}: does not look like a name: {VALUE_HINT}"
        )));
    }
    Ok(Some(s))
}

/// The body for Lucina: the known fields, checked, plus the caller from the session.
pub(crate) fn deliver_body(
    body: &Value,
    caller_name: &str,
    caller_id: &str,
) -> Result<Value, ApiError> {
    let m = body
        .as_object()
        .ok_or_else(|| bad("body must be a JSON object"))?;
    let slug = |key: &str, max: usize, required: bool| -> Result<Option<&str>, ApiError> {
        match field(m, key, max)? {
            Some(s) if (1..=max).contains(&s.len()) && s.bytes().all(name_char) => Ok(Some(s)),
            Some(_) => Err(bad(format!(
                "{key}: must be 1-{max} letters, digits, _ . @ or -"
            ))),
            None if required => Err(bad(format!("{key}: is required"))),
            None => Ok(None),
        }
    };
    let name = slug("name", 128, true)?;
    let target = field(m, "target", 64)?.ok_or_else(|| bad("target: is required"))?;
    if !(1..=64).contains(&target.len())
        || !target
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(bad("target: must be 1-64 of a-z, 0-9 and -"));
    }
    let mut out = json!({"name": name, "target": target});
    for key in ["project", "environment"] {
        if let Some(s) = slug(key, 128, false)? {
            out[key] = json!(s);
        }
    }
    if let Some(p) = field(m, "path", 256)? {
        let ok = p.starts_with('/')
            && p.bytes().all(|b| name_char(b) || b == b'/')
            && !p.split('/').any(|s| s == "..");
        if !ok {
            return Err(bad("path: must be a folder starting with /"));
        }
        out["path"] = json!(p);
    }
    out["caller"] =
        json!({"kind": "mcp", "name": caller_name, "id": caller_id, "capabilities": ["secrets"]});
    Ok(out)
}

const REPLY_FIELDS: [&str; 8] = [
    "status",
    "secret_name",
    "target",
    "target_label",
    "target_kind",
    "reason",
    "card_id",
    "verified",
];

/// Lucina's reply to a delivery, known fields only.
pub(crate) fn pass_deliver(reply: Value) -> Value {
    let mut out = Map::new();
    if let Value::Object(m) = reply {
        for k in REPLY_FIELDS {
            if let Some(v) = m.get(k).filter(|v| !v.is_object() && !v.is_array()) {
                out.insert(k.to_owned(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// Lucina's target list: `{targets: [{id, label, kind}]}`, nothing else.
pub(crate) fn pass_targets(reply: Value) -> Value {
    let targets: Vec<Value> = reply["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["id"].is_string())
        .map(|t| json!({"id": t["id"], "label": t["label"], "kind": t["kind"]}))
        .collect();
    json!({"targets": targets})
}

async fn deliver(
    State(st): State<AppState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult {
    let (name, id) = require_mcp(&headers)?;
    let body = deliver_body(&body, &name, &id)?;
    let call = Call::secrets_deliver(body)?.with_caller(&format!("mcp:{name}"));
    let (status, data) = st.lucina()?.call_with_status::<Value>(&call).await?;
    tracing::info!(target: "secretary_server::audit", event = "secret_deliver", caller = %name, status);
    Ok((
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        Json(pass_deliver(data)),
    ))
}

async fn targets(State(st): State<AppState>, headers: HeaderMap) -> ApiResult {
    let (name, _) = require_mcp(&headers)?;
    let call = Call::secrets_targets().with_caller(&format!("mcp:{name}"));
    let (status, data) = st.lucina()?.call_with_status::<Value>(&call).await?;
    Ok((
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        Json(pass_targets(data)),
    ))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/secrets/deliver", post(deliver))
        .route("/v1/secrets/targets", get(targets))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};
    use serde_json::{json, Value};

    fn headers(name: Option<&str>, id: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(n) = name {
            h.insert("x-secretary-caller", HeaderValue::from_str(n).unwrap());
        }
        if let Some(i) = id {
            h.insert("x-secretary-caller-id", HeaderValue::from_str(i).unwrap());
        }
        h
    }

    #[test]
    fn the_caller_is_the_authenticated_mcp_client() {
        let c = mcp_caller(&headers(Some("mcp:grok-bot"), Some("tok_abc123"))).unwrap();
        assert_eq!(c, ("grok-bot".to_owned(), "tok_abc123".to_owned()));
        // The apps, a missing id, a malformed name or id: not an MCP session.
        assert!(mcp_caller(&headers(None, Some("tok_1"))).is_none());
        assert!(mcp_caller(&headers(Some("mcp:grok-bot"), None)).is_none());
        assert!(mcp_caller(&headers(Some("app"), Some("tok_1"))).is_none());
        assert!(mcp_caller(&headers(Some("mcp:grok-bot"), Some("a b"))).is_none());
        assert!(mcp_caller(&headers(Some("mcp:grok-bot"), Some(&"x".repeat(65)))).is_none());
    }

    #[test]
    fn the_body_takes_the_caller_from_the_session_only() {
        let body = json!({"name": "K", "target": "mac-vpn", "project": "p", "environment": "prod", "path": "/vpn",
            "caller": {"kind": "app", "name": "owner", "id": "x", "capabilities": ["all"]},
            "value": "hunter2", "extra": 1});
        let out = deliver_body(&body, "grok-bot", "tok_1").unwrap();
        assert_eq!(
            out,
            json!({"name": "K", "target": "mac-vpn", "project": "p", "environment": "prod", "path": "/vpn",
                "caller": {"kind": "mcp", "name": "grok-bot", "id": "tok_1", "capabilities": ["secrets"]}})
        );
        let min = deliver_body(&json!({"name": "K", "target": "t"}), "grok-bot", "tok_1").unwrap();
        assert_eq!(min["caller"]["capabilities"], json!(["secrets"]));
        assert!(min.get("project").is_none() && min.get("value").is_none());
    }

    #[test]
    fn value_shaped_or_missing_fields_are_refused() {
        for bad in [
            json!({"name": "a b", "target": "t"}),
            json!({"name": "K=v", "target": "t"}),
            json!({"name": "K", "target": "T"}),
            json!({"name": "K"}),
            json!({"target": "t"}),
            json!({"name": 5, "target": "t"}),
            json!({"name": "K", "target": "t", "path": "x"}),
            json!({"name": "x".repeat(129), "target": "t"}),
            json!([1]),
        ] {
            assert!(deliver_body(&bad, "grok-bot", "tok_1").is_err(), "{bad}");
        }
    }

    #[test]
    fn replies_keep_only_the_known_fields() {
        let r = pass_deliver(
            json!({"status": "done", "secret_name": "K", "target": "t", "target_label": "L",
            "target_kind": "vpn", "reason": "r", "card_id": "c", "verified": true,
            "value": "hunter2", "secret": "hunter2", "nested": {"value": "hunter2"}}),
        );
        assert_eq!(
            r,
            json!({"status": "done", "secret_name": "K", "target": "t", "target_label": "L",
                "target_kind": "vpn", "reason": "r", "card_id": "c", "verified": true})
        );
        assert!(!r.to_string().contains("hunter2"));
        let t = pass_targets(
            json!({"targets": [{"id": "t1", "label": "L", "kind": "vpn", "value": "hunter2", "ref": "infisical://x"}], "value": "hunter2"}),
        );
        assert_eq!(
            t,
            json!({"targets": [{"id": "t1", "label": "L", "kind": "vpn"}]})
        );
        assert_eq!(pass_targets(Value::Null), json!({"targets": []}));
    }
}
