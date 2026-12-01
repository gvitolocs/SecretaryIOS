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
        let r = pass_deliver(json!({"status": "done", "secret_name": "K", "target": "t", "target_label": "L",
            "target_kind": "vpn", "reason": "r", "card_id": "c", "verified": true,
            "value": "hunter2", "secret": "hunter2", "nested": {"value": "hunter2"}}));
        assert_eq!(
            r,
            json!({"status": "done", "secret_name": "K", "target": "t", "target_label": "L",
                "target_kind": "vpn", "reason": "r", "card_id": "c", "verified": true})
        );
        assert!(!r.to_string().contains("hunter2"));
        let t = pass_targets(json!({"targets": [{"id": "t1", "label": "L", "kind": "vpn", "value": "hunter2", "ref": "infisical://x"}], "value": "hunter2"}));
        assert_eq!(t, json!({"targets": [{"id": "t1", "label": "L", "kind": "vpn"}]}));
        assert_eq!(pass_targets(Value::Null), json!({"targets": []}));
    }
}
