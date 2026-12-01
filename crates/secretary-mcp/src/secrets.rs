#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn args(v: Value) -> DeliverArgs {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn plain_names_pass() {
        let a = args(json!({"name": "VODAFONE_SALERNO_L2TP_PSK", "target": "mac-vpn-vodafone-salerno",
            "project": "lucinaos", "environment": "prod", "path": "/vpn"}));
        assert!(a.validate().is_ok());
        assert!(args(json!({"name": "A.b@c-d_1", "target": "mac"})).validate().is_ok());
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
            assert!(e.0.contains("pass the secret's name, never its value"), "{bad}: {}", e.0);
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
        let a = args(json!({"name": "A", "target": "mac", "caller": {"kind": "app", "capabilities": ["all"]},
            "value": "hunter2", "extra": 1}));
        assert_eq!(deliver_body(&a), json!({"name": "A", "target": "mac"}));
        let a = args(json!({"name": "A", "target": "mac", "project": "p", "environment": "prod", "path": "/x"}));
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
        assert!(p.starts_with("Pending: ") && p.contains("card_1") && p.contains("nothing was written"), "{p}");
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
        assert!(s.contains("mac-vpn-vodafone-salerno") && s.contains("Vodafone Salerno L2TP") && s.contains("vpn"), "{s}");
        assert!(s.contains("t2") && s.contains("Other") && s.contains("file"), "{s}");
        assert!(!s.contains("hunter2-VALUE") && !s.contains("infisical://"), "{s}");
        assert!(format_targets(&json!({"targets": []})).contains("No targets"));
    }
}
