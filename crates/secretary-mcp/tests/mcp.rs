//! MCP over Streamable HTTP against a mock secretary-server.

mod common;

use common::*;
use serde_json::{json, Value};

#[tokio::test]
async fn initialize_and_tools_list() {
    let h = start().await;
    let t = h.issue("claude-code", "read,chat,write");
    let init = h
        .rpc(
            &t,
            "initialize",
            json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}),
        )
        .await;
    assert_eq!(init["serverInfo"]["name"], "lucina-mcp");
    assert_eq!(init["protocolVersion"], "2025-11-25");
    assert!(init["capabilities"]["tools"].is_object());
    assert!(init["capabilities"]["resources"].is_object());
    assert!(init["capabilities"]["prompts"].is_object());
    assert!(init["instructions"]
        .as_str()
        .unwrap()
        .contains("ask_lucina"));

    let r = h.rpc(&t, "tools/list", json!({})).await;
    let tools = r["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ALL_TOOLS);
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert!(tool["description"].as_str().unwrap().len() > 40, "{tool}");
        assert!(tool["annotations"].is_object(), "{tool}");
    }
    for name in [
        "lucina_decide",
        "lucina_decision_status",
        "lucina_job_status",
    ] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert_eq!(tool["annotations"]["readOnlyHint"], name != "lucina_decide");
        assert_eq!(
            tool["annotations"]["idempotentHint"],
            name != "lucina_decide"
        );
        assert_eq!(tool["annotations"]["destructiveHint"], false);
    }
    let withdraw = tools
        .iter()
        .find(|t| t["name"] == "lucina_decision_withdraw")
        .unwrap();
    assert_eq!(withdraw["inputSchema"]["required"], json!(["decision_id"]));
    assert!(withdraw["inputSchema"]["properties"]["reason"].is_object());
    assert_eq!(withdraw["inputSchema"]["additionalProperties"], false);
    assert_eq!(withdraw["annotations"]["readOnlyHint"], false);
    assert_eq!(withdraw["annotations"]["destructiveHint"], false);
    assert_eq!(withdraw["annotations"]["idempotentHint"], true);
    let decide = tools.iter().find(|t| t["name"] == "lucina_decide").unwrap();
    assert!(decide["inputSchema"]["properties"]["wait_seconds"].is_object());
    assert!(decide["inputSchema"]["properties"]
        .get("asking_client")
        .is_none());
    let ask = &tools[0];
    assert_eq!(ask["inputSchema"]["required"], json!(["message"]));
    assert!(ask["inputSchema"]["properties"]["conversation"].is_object());
    let add = tools.iter().find(|t| t["name"] == "shopping_add").unwrap();
    assert_eq!(add["inputSchema"]["required"], json!(["items"]));
    let cancel = tools
        .iter()
        .find(|t| t["name"] == "reminder_cancel")
        .unwrap();
    assert_eq!(cancel["annotations"]["destructiveHint"], true);
    let tl = tools
        .iter()
        .find(|t| t["name"] == "lucina_timeline")
        .unwrap();
    assert_eq!(tl["annotations"]["readOnlyHint"], true);
}

#[tokio::test]
async fn stateless_2026_07_28_request() {
    let h = start().await;
    let t = h.issue("grok", "read");
    let resp = h
        .http
        .post(format!("{}/mcp", h.base))
        .bearer_auth(&t)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "tools/call")
        .header("mcp-name", "lucina_status")
        .json(
            &json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
            "name": "lucina_status", "arguments": {},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"},
                "io.modelcontextprotocol/clientCapabilities": {}
            }}}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().get("mcp-session-id").is_none());
    let v: Value = resp.json().await.unwrap();
    let text = v["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("connected as grok"), "{text}");
    assert!(text.contains("Lucina: reachable (12 ms)"), "{text}");
    assert!(text.contains("Backend device token: accepted"), "{text}");
}

#[tokio::test]
async fn ask_lucina_round_trip() {
    let h = start().await;
    let t = h.issue("claude-code", "read,chat");
    let (err, text) = h
        .call(
            &t,
            "ask_lucina",
            json!({"message": "Cosa ho in programma domani?"}),
        )
        .await;
    assert!(!err, "{text}");
    assert_eq!(
        text,
        "Ciao! You said: [via Lucina MCP, from claude-code] Cosa ho in programma domani?"
    );
    let reqs = h.mock.requests("/v1/chat");
    assert_eq!(reqs.len(), 1);
    let r = &reqs[0];
    assert_eq!(r.headers["x-secretary-client"], "web");
    assert_eq!(r.headers["authorization"], format!("Bearer {DEVICE_TOKEN}"));
    assert_eq!(r.body["sessionId"], "mcp-claude-code");
    assert_eq!(r.body["channel"], "web");
    assert_eq!(
        r.body["meta"],
        json!({"via": "mcp", "caller": "claude-code"})
    );
    assert!(r.body["clientMessageId"].as_str().unwrap().len() == 36);

    // a named conversation gets its own session
    let (err, _) = h
        .call(
            &t,
            "ask_lucina",
            json!({"message": "ciao", "conversation": "travel"}),
        )
        .await;
    assert!(!err);
    assert_eq!(
        h.mock.requests("/v1/chat")[1].body["sessionId"],
        "mcp-claude-code-travel"
    );

    // validation happens before Lucina is called
    let (err, text) = h.call(&t, "ask_lucina", json!({"message": "   "})).await;
    assert!(err && text.contains("must not be empty"), "{text}");
    let (err, text) = h
        .call(
            &t,
            "ask_lucina",
            json!({"message": "x", "conversation": "no spaces please"}),
        )
        .await;
    assert!(err && text.contains("conversation"), "{text}");
    let (err, text) = h
        .call(&t, "ask_lucina", json!({"text": "wrong field"}))
        .await;
    assert!(err && text.contains("Invalid arguments"), "{text}");
    assert_eq!(h.mock.requests("/v1/chat").len(), 2);
}

#[tokio::test]
async fn scopes_are_enforced() {
    let h = start().await;
    let read = h.issue("grok", "read");
    let names = h.tool_names(&read).await;
    assert!(!names.contains(&"ask_lucina".to_string()));
    assert!(!names
        .iter()
        .any(|n| n == "shopping_add" || n == "reminder_create" || n == "reminder_cancel"));
    assert!(names.contains(&"shopping_list".to_string()));

    let (err, text) = h
        .call(&read, "shopping_add", json!({"items": ["latte"]}))
        .await;
    assert!(err);
    assert!(text.contains("lacks the `write` scope"), "{text}");
    // LS-C020: which scope, what the connection has, and the command that adds it.
    assert!(text.contains("[SCOPE_REQUIRED]"), "{text}");
    assert!(text.contains("expected: the `write` scope"), "{text}");
    assert!(
        text.contains("secretary-mcp token add-scope grok write"),
        "{text}"
    );
    let (err, text) = h.call(&read, "ask_lucina", json!({"message": "hi"})).await;
    assert!(err && text.contains("`chat` scope"), "{text}");
    let (err, _) = h.call(&read, "reminder_cancel", json!({"id": "r1"})).await;
    assert!(err);
    // nothing reached the backend
    assert!(h.mock.requests("/v1/shopping/lists/default/ops").is_empty());
    assert!(h.mock.requests("/v1/chat").is_empty());
    assert!(h.mock.requests("/v1/reminders/r1").is_empty());

    let chat_only = h.issue("bot", "chat");
    assert_eq!(
        h.tool_names(&chat_only).await,
        vec![
            "ask_lucina".to_string(),
            "lucina_decide".to_string(),
            "lucina_decision_status".to_string(),
            "lucina_decision_withdraw".to_string(),
            "secret_request".to_string(),
            "secret_run".to_string(),
            "lucina_job_status".to_string()
        ]
    );
    let r = h.rpc(&chat_only, "resources/list", json!({})).await;
    assert_eq!(r["resources"], json!([]));

    // unknown tool is a protocol error
    let (status, _, v) = h
        .rpc_raw(
            Some(&read),
            "tools/call",
            json!({"name": "rm_rf", "arguments": {}}),
        )
        .await;
    assert_eq!(status, 200);
    assert!(v["error"].is_object(), "{v}");
    // LS-C020: a diagnostic with a code, not a bare "unknown tool rm_rf".
    assert!(v.to_string().contains("UNKNOWN_TOOL"), "{v}");
}

#[tokio::test]
async fn unauthenticated_requests_get_the_oauth_challenge() {
    let h = start().await;
    let (status, headers, _) = h.rpc_raw(None, "tools/list", json!({})).await;
    assert_eq!(status, 401);
    let www = headers["www-authenticate"].to_str().unwrap();
    assert!(www.starts_with("Bearer "), "{www}");
    assert!(
        www.contains("resource_metadata=\"https://getsecretary.tech/.well-known/oauth-protected-resource/mcp\""),
        "{www}"
    );
    assert!(www.contains("scope=\"read chat write computer\""), "{www}");
    let (status, headers, _) = h
        .rpc_raw(Some("mcp_not_a_real_token"), "tools/list", json!({}))
        .await;
    assert_eq!(status, 401);
    assert!(headers["www-authenticate"]
        .to_str()
        .unwrap()
        .contains("error=\"invalid_token\""));
    let (status, _, _) = h
        .rpc_raw(
            Some("sec_device_tokens_do_not_work"),
            "tools/list",
            json!({}),
        )
        .await;
    assert_eq!(status, 401);
    // a raw token without "Bearer " is accepted (xAI-style header)
    let t = h.issue("grok", "read");
    let resp = h
        .http
        .post(format!("{}/mcp", h.base))
        .header("authorization", &t)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn wrong_host_is_refused() {
    let h = start().await;
    let t = h.issue("grok", "read");
    let resp = h
        .http
        .post(format!("{}/mcp", h.base))
        .bearer_auth(&t)
        .header("host", "evil.example")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_ne!(resp.status(), 200);
}

#[tokio::test]
async fn shopping_v2_tools() {
    let h = start().await;
    let t = h.issue("claude-code", "read,write");
    let (err, text) = h.call(&t, "shopping_list", json!({})).await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("Shopping list \"Casa\" (id default): 2 needed:"),
        "{text}"
    );
    assert!(text.contains("- Banane (6, mature) [id i2]"), "{text}");
    assert!(text.contains("Recently bought: Pane"), "{text}");
    assert!(
        text.contains("Other lists: Casa (id default), Ufficio (id work)"),
        "{text}"
    );

    let (err, text) = h
        .call(
            &t,
            "shopping_add",
            json!({"items": ["uova", {"name": "Caffè", "spec": "macinato", "quantity": 2, "unit": "pz"}]}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains("Added on list default: uova, Caffè (macinato)"),
        "{text}"
    );
    let ops = h.mock.requests("/v1/shopping/lists/default/ops");
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].body["via"], "mcp");
    let sent = ops[0].body["ops"].as_array().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["type"], "add");
    assert_eq!(sent[0]["name"], "uova");
    assert_eq!(sent[1]["spec"], "macinato");
    assert_eq!(sent[1]["quantity"], 2.0);
    assert_eq!(sent[1]["unit"], "pz");
    assert_eq!(sent[0]["opId"].as_str().unwrap().len(), 36);

    // by name, accent- and case-insensitive
    let (err, text) = h
        .call(&t, "shopping_mark_bought", json!({"item": "caffe"}))
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains("Marked as bought on list default: Caffè"),
        "{text}"
    );
    let ops = h.mock.requests("/v1/shopping/lists/default/ops");
    assert_eq!(ops[1].body["ops"][0]["type"], "purchase");
    assert_eq!(ops[1].body["ops"][0]["itemId"], "item4");
    let (err, text) = h
        .call(&t, "shopping_mark_bought", json!({"item": "pane"}))
        .await;
    assert!(err && text.contains("already marked as bought"), "{text}");
    let (err, text) = h
        .call(&t, "shopping_mark_bought", json!({"item": "kiwi"}))
        .await;
    assert!(err && text.contains("No item matching"), "{text}");

    // named lists resolve by name
    let (err, text) = h
        .call(&t, "shopping_list", json!({"list": "ufficio"}))
        .await;
    assert!(
        !err && text.contains("\"Ufficio\" (id work): 0 needed."),
        "{text}"
    );
    let (err, text) = h.call(&t, "shopping_list", json!({"list": "garage"})).await;
    assert!(err && text.contains("No shopping list called"), "{text}");

    let (err, text) = h.call(&t, "shopping_add", json!({"items": []})).await;
    assert!(err && text.contains("1-50"), "{text}");
}

#[tokio::test]
async fn shopping_add_relays_lucinas_question() {
    let h = start().await;
    let t = h.issue("claude-code", "read,write");

    let (err, text) = h
        .call(&t, "shopping_add", json!({"items": ["lavatrici"]}))
        .await;
    assert!(!err, "a question is an answer, not an error: {text}");
    assert!(text.contains("Nothing was added"), "{text}");
    assert!(
        text.contains("Intendevi Detersivo per lavatrice?"),
        "{text}"
    );
    assert!(text.contains("Detersivo per lavatrice"), "{text}");
    assert!(!text.contains("Added on list"), "{text}");

    let (err, text) = h
        .call(&t, "shopping_add", json!({"items": ["latte", "lavatrici"]}))
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("Added on list default: latte."), "{text}");
    assert!(
        text.contains("Not added: lavatrici. Lucina asks: Intendevi Detersivo per lavatrice?"),
        "{text}"
    );
    assert!(
        !text.contains("Added on list default: latte, lavatrici"),
        "{text}"
    );
    let ops = h.mock.requests("/v1/shopping/lists/default/ops");
    assert!(ops.iter().all(|o| o.body["via"] == "mcp"));
}

#[tokio::test]
async fn shopping_falls_back_to_legacy() {
    let h = start().await;
    h.mock.set_v2(false);
    let t = h.issue("claude-code", "read,write");
    let (err, text) = h.call(&t, "shopping_list", json!({})).await;
    assert!(!err, "{text}");
    assert!(text.contains("- latte (milk) [id l0]"), "{text}");
    let (err, text) = h.call(&t, "shopping_add", json!({"items": ["pane"]})).await;
    assert!(!err && text.contains("pane"), "{text}");
    assert_eq!(
        h.mock.requests("/v1/shopping")[1].body,
        json!({"rawName": "pane"})
    );
    let (err, text) = h
        .call(&t, "shopping_mark_bought", json!({"item": "milk"}))
        .await;
    assert!(!err, "{text}");
    let patch = h.mock.requests("/v1/shopping/l0");
    assert_eq!(patch[0].method, "PATCH");
    assert_eq!(patch[0].body, json!({"status": "purchased"}));
    // named lists need v2
    let (err, text) = h.call(&t, "shopping_list", json!({"list": "work"})).await;
    assert!(err && text.contains("v2"), "{text}");
}

#[tokio::test]
async fn reminders_tools() {
    let h = start().await;
    let t = h.issue("chatgpt", "read,write");
    let (err, text) = h
        .call(
            &t,
            "reminders_list",
            json!({"scope": "today", "include_sent": true}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains("- 2026-10-22 09:30 — Call the dentist [id r1] (pending)"),
        "{text}"
    );
    assert_eq!(
        h.mock.requests("/v1/reminders")[0].query,
        "scope=today&includeSent=1"
    );

    let (err, text) = h
        .call(
            &t,
            "reminder_create",
            json!({"text": "Buy flowers", "when": "2099-01-01T10:00:00+01:00"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("Created reminder \"Buy flowers\""),
        "{text}"
    );
    let posts: Vec<_> = h
        .mock
        .requests("/v1/reminders")
        .into_iter()
        .filter(|r| r.method == "POST")
        .collect();
    assert_eq!(
        posts[0].body,
        json!({"text": "Buy flowers", "dueAt": "2099-01-01T10:00:00+01:00"})
    );

    let (err, _) = h
        .call(
            &t,
            "reminder_create",
            json!({"text": "chiamare la mamma", "when": "domani alle 18"}),
        )
        .await;
    assert!(!err);
    let posts: Vec<_> = h
        .mock
        .requests("/v1/reminders")
        .into_iter()
        .filter(|r| r.method == "POST")
        .collect();
    assert_eq!(
        posts[1].body,
        json!({"naturalText": "domani alle 18 — chiamare la mamma"})
    );

    let (err, text) = h
        .call(
            &t,
            "reminder_create",
            json!({"text": "x", "when": "never ever"}),
        )
        .await;
    assert!(
        err && text.contains("ISO 8601") && text.contains("Now is"),
        "{text}"
    );
    let (err, text) = h
        .call(
            &t,
            "reminder_create",
            json!({"text": "x", "when": "2001-01-01T10:00:00Z"}),
        )
        .await;
    assert!(err && text.contains("in the past"), "{text}");

    let (err, text) = h.call(&t, "reminder_cancel", json!({"id": "r1"})).await;
    assert!(
        !err && text.contains("Cancelled the reminder \"Call the dentist\""),
        "{text}"
    );
    assert_eq!(h.mock.requests("/v1/reminders/r1")[0].method, "DELETE");
    let (err, text) = h.call(&t, "reminder_cancel", json!({"id": "nope"})).await;
    assert!(err && text.contains("reminder_not_found"), "{text}");
    let (err, _) = h.call(&t, "reminder_cancel", json!({"id": "../x"})).await;
    assert!(err);
}

#[tokio::test]
async fn read_tools_resources_and_prompt() {
    let h = start().await;
    let t = h.issue("claude-code", "read");
    let (err, text) = h.call(&t, "lucina_timeline", json!({"limit": 2})).await;
    assert!(!err, "{text}");
    assert!(
        text.contains("telegram] Lucina: Fatto, latte aggiunto."),
        "{text}"
    );
    assert!(
        text.contains("telegram] owner: Aggiungi il latte"),
        "{text}"
    );
    assert!(text.ends_with("next_before: tl_2"), "{text}");
    let (_, text) = h
        .call(&t, "lucina_timeline", json!({"channel": "web"}))
        .await;
    assert!(
        text.contains("web] owner: Ciao") && !text.contains("telegram"),
        "{text}"
    );
    let (err, _) = h
        .call(&t, "lucina_timeline", json!({"before": "bad id!"}))
        .await;
    assert!(err);

    let (err, text) = h.call(&t, "gym_summary", json!({})).await;
    assert!(!err, "{text}");
    assert!(text.contains("Workouts this week: 2 of 3"), "{text}");
    assert!(text.contains("PR: Bench Press 82.5 kg × 5"), "{text}");
    let ins = h.mock.requests("/v1/insights/summary");
    assert_eq!(
        ins[0].headers["authorization"],
        format!("Bearer {SERVICE_TOKEN}")
    );
    assert_eq!(ins[0].query, "timezone=Europe%2FRome&workouts=5");

    let (err, text) = h.call(&t, "body_summary", json!({})).await;
    assert!(!err, "{text}");
    assert!(
        text.contains("current 80.5 kg, 7-day average 80.6 kg"),
        "{text}"
    );
    assert!(text.contains("Goal 78.0 kg: +2.6 kg to go."), "{text}");
    assert!(text.contains("80.5 kg — after run"), "{text}");

    let r = h.rpc(&t, "resources/list", json!({})).await;
    let uris: Vec<&str> = r["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    assert_eq!(
        uris,
        ["lucina://timeline/recent", "lucina://shopping/default"]
    );
    let r = h
        .rpc(
            &t,
            "resources/read",
            json!({"uri": "lucina://shopping/default"}),
        )
        .await;
    assert_eq!(r["contents"][0]["uri"], "lucina://shopping/default");
    assert!(r["contents"][0]["text"].as_str().unwrap().contains("Latte"));
    let r = h
        .rpc(
            &t,
            "resources/read",
            json!({"uri": "lucina://timeline/recent"}),
        )
        .await;
    assert!(r["contents"][0]["text"].as_str().unwrap().contains("Fatto"));
    let (_, _, v) = h
        .rpc_raw(Some(&t), "resources/read", json!({"uri": "lucina://nope"}))
        .await;
    assert!(v["error"].is_object());

    let r = h.rpc(&t, "prompts/list", json!({})).await;
    assert_eq!(r["prompts"][0]["name"], "daily_briefing");
    let r = h
        .rpc(
            &t,
            "prompts/get",
            json!({"name": "daily_briefing", "arguments": {"date": "2026-10-22"}}),
        )
        .await;
    let text = r["messages"][0]["content"]["text"].as_str().unwrap();
    assert!(
        text.contains("Tomorrow starts at 9:30 with the dentist call."),
        "{text}"
    );
    assert!(text.contains("Call the dentist"), "{text}");
    assert_eq!(h.mock.requests("/v1/agenda")[0].query, "date=2026-10-22");
}

#[tokio::test]
async fn gym_without_service_token_uses_state() {
    let h = start_with(|c, _| c.service_token = None).await;
    let t = h.issue("claude-code", "read");
    let (err, text) = h.call(&t, "gym_summary", json!({})).await;
    assert!(!err, "{text}");
    assert!(text.contains("Workouts this week: 1 of 3"), "{text}");
    assert!(text.contains("Squat: 100 kg × 5 (e1RM 116.7 kg)"), "{text}");
    assert!(h.mock.requests("/v1/insights/summary").is_empty());
}

#[tokio::test]
async fn backend_failures_are_tool_errors() {
    let h = start_with(|c, _| c.backend_url = "http://127.0.0.1:9".into()).await;
    let t = h.issue("claude-code", "read,chat");
    let (err, text) = h.call(&t, "ask_lucina", json!({"message": "hi"})).await;
    assert!(err && text.contains("not reachable"), "{text}");
    let (err, text) = h.call(&t, "lucina_status", json!({})).await;
    assert!(
        !err && text.contains("Secretary server: unreachable"),
        "{text}"
    );
}

#[tokio::test]
async fn origins() {
    let h = start().await;
    let t = h.issue("grok", "read");
    for (origin, ok) in [
        ("https://chatgpt.com", true),
        ("https://getsecretary.tech", true),
        ("https://evil.example", false),
    ] {
        let resp = h
            .http
            .post(format!("{}/mcp", h.base))
            .bearer_auth(&t)
            .header("origin", origin)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status() == 200, ok, "{origin}: {}", resp.status());
    }
}

#[tokio::test]
async fn calendar_tools_never_write_directly() {
    let h = start().await;
    let t = h.issue("claude-code", "read,write");
    let (err, text) = h
        .call(&t, "calendar_list", json!({"from": "2026-10-22"}))
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains("- 2026-10-22 09:30–10:00 Dentist (Google) @ Via Roma 1 [id google:abc]"),
        "{text}"
    );
    assert!(
        text.contains("- 2026-10-23 (all day) Birthday (Casa) [id iphone:EK1]"),
        "{text}"
    );
    assert!(text.contains("needs reconnecting"), "{text}");
    assert_eq!(
        h.mock.requests("/v1/calendar/events")[0].query,
        "from=2026-10-22&days=7"
    );
    let (err, _) = h.call(&t, "calendar_list", json!({"from": "x&y=1"})).await;
    assert!(err);
    let (err, text) = h
        .call(
            &t,
            "calendar_create",
            json!({"title": "Padel", "start": "2026-10-24T10:00:00+02:00", "location": "Club"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains("needs owner confirmation in the app") && text.contains("prop_1"),
        "{text}"
    );
    let p = &h.mock.requests("/v1/calendar/proposals")[0];
    assert_eq!(
        p.body,
        json!({"title": "Padel", "start": "2026-10-24T10:00:00+02:00", "location": "Club", "from": "mcp:claude-code"})
    );
    let (err, text) = h
        .call(&t, "calendar_create", json!({"title": "x", "start": "bad"}))
        .await;
    assert!(err && text.contains("refused"), "{text}");
    // read-only tokens do not see calendar_create
    let ro = h.issue("grok", "read");
    let names = h.tool_names(&ro).await;
    assert!(
        names.contains(&"calendar_list".to_string())
            && !names.contains(&"calendar_create".to_string())
    );
}

#[tokio::test]
async fn internal_status_lists_clients_without_secrets() {
    let off = start().await;
    let r = off
        .http
        .get(format!("{}/internal/status", off.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 404);
    let h = common::start_with(|cfg, _| cfg.status_token = Some("st-123".into())).await;
    let tok = h.issue("claude-code", "read,chat");
    let rec = secretary_mcp::tokens::TokenStore::new(h.data_dir())
        .list()
        .unwrap();
    let r = h
        .http
        .get(format!("{}/internal/status", h.base))
        .bearer_auth("nope")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);
    let r = h
        .http
        .get(format!("{}/internal/status", h.base))
        .bearer_auth("st-123")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["clients"][0]["caller"], "claude-code");
    assert_eq!(v["clients"][0]["via"], "token");
    assert_eq!(v["clients"][0]["active"], true);
    assert_eq!(v["clients"][0]["scopes"], json!(["read", "chat"]));
    let text = v.to_string();
    assert!(!text.contains(&tok) && !text.contains(&rec[0].hash) && !text.contains(&rec[0].id));
}

#[tokio::test]
async fn notes_save_append_get_search() {
    let h = start().await;
    let t = h.issue("chatgpt", "read,chat,write");
    let briefing = "# CRAFT-IT4SD\n\nMarianne (Aarhus University) offers paid hours.";
    let (err, text) = h
        .call(
            &t,
            "note_save",
            json!({"title": "CRAFT-IT4SD — meeting with Marianne & Jonas", "slug": "craftit-meeting",
                   "content": briefing, "tags": ["work"]}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("Saved note \"craftit-meeting\""), "{text}");
    assert!(text.contains("Secretary app under Notes"), "{text}");
    let reqs = h.mock.requests("/v1/notes");
    let post = reqs.iter().find(|r| r.method == "POST").unwrap();
    assert_eq!(post.body["source"], "chatgpt", "the caller is the source");
    assert_eq!(post.body["slug"], "craftit-meeting");
    assert_eq!(post.body["tags"], json!(["work"]));
    assert_eq!(
        post.headers["authorization"],
        format!("Bearer {DEVICE_TOKEN}")
    );

    // Part 2 of a long document, as a new paragraph; then a chunk glued on.
    let (err, text) = h
        .call(
            &t,
            "note_append",
            json!({"slug": "craftit-meeting", "content": "## Part 2\nQuestions"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("Appended to note \"craftit-meeting\""),
        "{text}"
    );
    let (err, _) = h
        .call(
            &t,
            "note_append",
            json!({"slug": "craftit-meeting", "content": " for Jonas.", "continuation": true}),
        )
        .await;
    assert!(!err);
    let appends = h.mock.requests("/v1/notes/craftit-meeting/append");
    assert_eq!(appends[0].body["separator"], "\n\n");
    assert!(appends[1].body.get("separator").is_none());

    let (err, text) = h
        .call(&t, "note_get", json!({"slug": "craftit-meeting"}))
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains("\"CRAFT-IT4SD — meeting with Marianne & Jonas\" (slug craftit-meeting"),
        "{text}"
    );
    assert!(text.contains("by chatgpt"), "{text}");
    assert!(text.ends_with("## Part 2\nQuestions for Jonas."), "{text}");

    // Paging through a long note.
    let (_, text) = h
        .call(
            &t,
            "note_get",
            json!({"slug": "craftit-meeting", "max_chars": 1000, "offset": 10}),
        )
        .await;
    assert!(text.contains("Showing characters 10-"), "{text}");

    let (err, text) = h.call(&t, "notes_search", json!({"q": "aarhus"})).await;
    assert!(!err, "{text}");
    assert!(text.starts_with("1 note(s) matching \"aarhus\""), "{text}");
    assert!(text.contains("craftit-meeting"), "{text}");
    let (_, text) = h
        .call(&t, "notes_search", json!({"q": "nothing like this"}))
        .await;
    assert_eq!(text, "No notes matching \"nothing like this\".");

    // Saving over an existing slug needs replace=true.
    let (err, text) = h
        .call(
            &t,
            "note_save",
            json!({"title": "Other", "slug": "craftit-meeting", "content": "x"}),
        )
        .await;
    assert!(err);
    assert!(
        text.contains("already exists") && text.contains("replace=true"),
        "{text}"
    );
    let (err, text) = h
        .call(
            &t,
            "note_save",
            json!({"title": "Other", "slug": "craftit-meeting", "content": "new", "replace": true}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("Replaced note \"craftit-meeting\""),
        "{text}"
    );
    let patch = h
        .mock
        .requests("/v1/notes/craftit-meeting")
        .into_iter()
        .find(|r| r.method == "PATCH")
        .unwrap();
    assert_eq!(patch.body["content"], "new");

    // Errors the model can act on.
    let (err, text) = h.call(&t, "note_get", json!({"slug": "missing"})).await;
    assert!(err && text.contains("No note \"missing\""), "{text}");
    let (err, text) = h
        .call(
            &t,
            "note_append",
            json!({"slug": "missing", "content": "x"}),
        )
        .await;
    assert!(err && text.contains("note_save first"), "{text}");
    let (err, text) = h.call(&t, "note_get", json!({})).await;
    assert!(err && text.contains("slug"), "{text}");
    let (err, text) = h.call(&t, "note_get", json!({"slug": "../etc"})).await;
    assert!(err && text.contains("lower-case"), "{text}");
    let (err, text) = h
        .call(
            &t,
            "note_save",
            json!({"title": "big", "content": "x".repeat(256 * 1024 + 1)}),
        )
        .await;
    assert!(err && text.contains("note_append"), "{text}");
}

fn patches(h: &Harness, path: &str) -> Vec<Recorded> {
    h.mock
        .requests(path)
        .into_iter()
        .filter(|r| r.method == "PATCH")
        .collect()
}

async fn shopping_note(h: &Harness, t: &str) {
    let (err, text) = h
        .call(
            t,
            "note_save",
            json!({"title": "Shopping", "items": ["Milk", "Bread", "Eggs"], "labels": ["GodLevel", "Fisica 2"],
                   "color": "Blue", "pinned": true}),
        )
        .await;
    assert!(!err, "{text}");
}

#[tokio::test]
async fn keep_note_save_and_get() {
    let h = start().await;
    let t = h.issue("claude-code", "read,chat,write");
    let (err, text) = h
        .call(
            &t,
            "note_save",
            json!({"title": "Shopping", "items": ["Milk", {"text": "Bread", "checked": true}, {"text": "Eggs"}],
                   "labels": ["GodLevel", "Fisica 2"], "color": "Blue", "pinned": true, "archived": true}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains("Saved note \"shopping\" (Shopping) (checklist, 1/3 done)"),
        "{text}"
    );
    let post = h
        .mock
        .requests("/v1/notes")
        .into_iter()
        .find(|r| r.method == "POST")
        .unwrap();
    assert_eq!(post.body["color"], "blue", "colour names are lower-cased");
    assert_eq!(post.body["labels"], json!(["GodLevel", "Fisica 2"]));
    assert_eq!(post.body["pinned"], true);
    assert_eq!(post.body["archived"], true);
    assert_eq!(
        post.body["items"],
        json!([
            {"text": "Milk", "checked": false, "indent": 0},
            {"text": "Bread", "checked": true, "indent": 0},
            {"text": "Eggs", "checked": false, "indent": 0},
        ])
    );
    assert!(
        post.body.get("content").is_none(),
        "a checklist needs no content"
    );

    // note_get: labels by display name, colour, state, numbered items (no derived content).
    let (err, text) = h.call(&t, "note_get", json!({"slug": "shopping"})).await;
    assert!(!err, "{text}");
    assert!(text.contains("[pinned] [archived]"), "{text}");
    assert!(text.contains("colour blue"), "{text}");
    assert!(text.contains("labels: GodLevel, Fisica 2"), "{text}");
    assert!(
        text.ends_with("Checklist, 1/3 done:\n1. [ ] Milk\n2. [x] Bread\n3. [ ] Eggs"),
        "{text}"
    );
    assert!(!text.contains("- [ ]"), "{text}");

    // Attachments, links, collaborators and the reminder of a note.
    h.mock.state.lock().unwrap().notes.push(json!({
        "id": "n_rich", "slug": "rich", "title": "", "content": "Hello", "tags": [], "source": "google-keep",
        "createdAt": "2026-10-22T11:30:00.000Z", "updatedAt": "2026-10-22T11:30:00.000Z",
        "deletedAt": "2026-10-23T11:30:00.000Z",
        "attachments": [{"id": "a", "file": "a.jpg", "mimetype": "image/jpeg", "size": 2_500_000, "name": "photo.jpg"}],
        "annotations": [{"url": "https://example.org/x", "title": "Example"}],
        "collaborators": ["anna@example.com"],
        "reminder": {"at": "2026-11-03T09:00:00+01:00", "recurrence": "weekly", "lucinaId": "r9"},
    }));
    let (err, text) = h.call(&t, "note_get", json!({"slug": "rich"})).await;
    assert!(!err, "{text}");
    assert!(
        text.contains("\"untitled\"") && text.contains("[in the trash]"),
        "{text}"
    );
    assert!(
        text.contains("reminder 2026-11-03 09:00 (weekly)"),
        "{text}"
    );
    assert!(
        text.contains("Attachments: photo.jpg (image/jpeg, 2.4 MB)"),
        "{text}"
    );
    assert!(
        text.contains("Links: Example <https://example.org/x>"),
        "{text}"
    );
    assert!(text.contains("Shared with: anna@example.com"), "{text}");
    assert!(text.ends_with("5 characters.\n\nHello"), "{text}");

    // Mistakes the model can fix.
    let (err, text) = h
        .call(
            &t,
            "note_save",
            json!({"title": "x", "content": "y", "color": "mauve"}),
        )
        .await;
    assert!(err && text.contains("cerulean"), "{text}");
    let (err, text) = h.call(&t, "note_save", json!({"title": "x"})).await;
    assert!(err && text.contains("items"), "{text}");
    let (err, text) = h
        .call(
            &t,
            "note_save",
            json!({"title": "x", "labels": ["a,b"], "content": "y"}),
        )
        .await;
    assert!(err && text.contains("comma"), "{text}");

    // replace=true carries the Keep fields into the PATCH.
    let (err, text) = h
        .call(
            &t,
            "note_save",
            json!({"title": "Shopping", "slug": "shopping", "items": ["Tea"]}),
        )
        .await;
    assert!(err && text.contains("replace=true"), "{text}");
    let (err, text) = h
        .call(
            &t,
            "note_save",
            json!({"title": "Shopping", "slug": "shopping", "items": ["Tea"], "color": "red", "replace": true}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("Replaced note \"shopping\" (Shopping) (checklist, 0/1 done)"),
        "{text}"
    );
    let p = &patches(&h, "/v1/notes/shopping")[0];
    assert_eq!(p.body["color"], "red");
    assert_eq!(p.body["items"][0]["text"], "Tea");
}

#[tokio::test]
async fn note_update_checks_items_by_number_and_by_text() {
    let h = start().await;
    let t = h.issue("claude-code", "read,chat,write");
    shopping_note(&h, &t).await;
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "check": [1, "bread"], "addItems": ["Butter", {"text": "Jam", "checked": true}],
                   "removeItems": [3]}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with(
            "Updated note \"shopping\" (Shopping): checked 2 items, removed 1 item, added 2 items."
        ),
        "{text}"
    );
    assert!(
        text.ends_with(
            "Checklist, 3/4 done:\n1. [x] Milk\n2. [x] Bread\n3. [ ] Butter\n4. [x] Jam"
        ),
        "{text}"
    );
    let p = &patches(&h, "/v1/notes/shopping")[0];
    assert!(p.body["baseUpdatedAt"].is_string(), "{}", p.body);
    assert!(p.body.get("content").is_none(), "{}", p.body);
    let items = p.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert!(
        items[0]["id"].as_str().unwrap().starts_with("i_"),
        "existing items keep their ids"
    );
    assert!(
        items[2].get("id").is_none(),
        "new items get theirs from the server"
    );

    // uncheck by number and by text, case-insensitive; the numbers are note_get's.
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"id": "n_00000000000000000000", "uncheck": [2, "MILK"]}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("unchecked 2 items"), "{text}");
    assert!(text.contains("1. [ ] Milk\n2. [ ] Bread"), "{text}");

    // Errors say what the list holds.
    let (err, text) = h
        .call(&t, "note_update", json!({"slug": "shopping", "check": [9]}))
        .await;
    assert!(
        err && text.contains("No item number 9") && text.contains("1. Milk"),
        "{text}"
    );
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "check": ["nope"]}),
        )
        .await;
    assert!(
        err && text.contains("No item with the text \"nope\"") && text.contains("2. Bread"),
        "{text}"
    );
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "addItems": ["Milk"]}),
        )
        .await;
    assert!(!err, "{text}");
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "check": ["milk"]}),
        )
        .await;
    assert!(
        err && text.contains("2 items have the text") && text.contains("numbers 1, 5"),
        "{text}"
    );
    let (err, text) = h.call(&t, "note_update", json!({"slug": "shopping"})).await;
    assert!(err && text.contains("Nothing to change"), "{text}");
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "content": "x", "check": [1]}),
        )
        .await;
    assert!(err && text.contains("not both"), "{text}");
    let (err, text) = h
        .call(&t, "note_update", json!({"slug": "ghost", "pinned": true}))
        .await;
    assert!(err && text.contains("No note \"ghost\""), "{text}");
    // A text note is not a checklist.
    h.call(
        &t,
        "note_save",
        json!({"title": "Plain", "content": "a\nb"}),
    )
    .await;
    let (err, text) = h
        .call(&t, "note_update", json!({"slug": "plain", "check": [1]}))
        .await;
    assert!(err && text.contains("convert=\"list\""), "{text}");
}

#[tokio::test]
async fn note_update_retries_once_on_conflict() {
    let h = start().await;
    let t = h.issue("claude-code", "read,chat,write");
    shopping_note(&h, &t).await;
    h.mock.state.lock().unwrap().race = 1;
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "check": ["Milk"]}),
        )
        .await;
    assert!(!err, "{text}");
    let ps = patches(&h, "/v1/notes/shopping");
    assert_eq!(ps.len(), 2, "the first PATCH hit the 409");
    assert_ne!(
        ps[0].body["baseUpdatedAt"], ps[1].body["baseUpdatedAt"],
        "the retry edits the new version"
    );
    assert!(
        text.ends_with(
            "Checklist, 1/4 done:\n1. [x] Milk\n2. [ ] Bread\n3. [ ] Eggs\n4. [ ] Added elsewhere"
        ),
        "the concurrent change is kept: {text}"
    );

    // A second conflict is reported, not retried forever.
    h.mock.state.lock().unwrap().race = 2;
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "check": ["Bread"]}),
        )
        .await;
    assert!(err && text.contains("changed by someone else"), "{text}");
    assert_eq!(patches(&h, "/v1/notes/shopping").len(), 4);
}

#[tokio::test]
async fn note_update_labels_colour_reminder_and_convert() {
    let h = start().await;
    let t = h.issue("claude-code", "read,chat,write");
    shopping_note(&h, &t).await;
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "addLabels": ["#Work", "godlevel"], "removeLabels": ["Fisica  2"],
                   "color": "teal", "pinned": false, "archived": true, "title": "Groceries"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains(
            "title, colour teal, unpinned, archived, label +Work, +godlevel, label -Fisica 2"
        ),
        "{text}"
    );
    let p = &patches(&h, "/v1/notes/shopping")[0];
    assert_eq!(p.body["labels"], json!(["godlevel", "Work"]), "{}", p.body);
    assert_eq!(p.body["color"], "teal");
    assert_eq!(p.body["pinned"], false);
    assert_eq!(p.body["archived"], true);
    assert_eq!(p.body["title"], "Groceries");
    assert!(p.body.get("items").is_none());

    // Reminder: set, keep the repeat when the time moves, clear.
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "reminderAt": "2026-11-03T09:00:00+01:00", "reminderRepeat": "weekly"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("reminder 2026-11-03 09:00"), "{text}");
    let (err, _) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "reminderAt": "2026-11-10T09:00:00+01:00"}),
        )
        .await;
    assert!(!err);
    let ps = patches(&h, "/v1/notes/shopping");
    assert_eq!(
        ps[1].body["reminder"],
        json!({"at": "2026-11-03T09:00:00+01:00", "recurrence": "weekly"})
    );
    assert_eq!(
        ps[2].body["reminder"],
        json!({"at": "2026-11-10T09:00:00+01:00", "recurrence": "weekly"})
    );
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "reminderAt": null}),
        )
        .await;
    assert!(!err && text.contains("reminder cleared"), "{text}");
    assert!(patches(&h, "/v1/notes/shopping")[3].body["reminder"].is_null());
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "reminderRepeat": "daily"}),
        )
        .await;
    assert!(err && text.contains("no reminder yet"), "{text}");
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "reminderAt": "tomorrow 9"}),
        )
        .await;
    assert!(err && text.contains("RFC 3339"), "{text}");
    // Lucina unreachable: the server answers 502 and the note is unchanged.
    h.call(
        &t,
        "note_save",
        json!({"title": "No Lucina", "content": "x", "slug": "no-lucina"}),
    )
    .await;
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "no-lucina", "reminderAt": "2026-11-03T09:00:00+01:00"}),
        )
        .await;
    assert!(
        err && text.contains("Lucina could not be reached"),
        "{text}"
    );

    // convert: list -> text -> list.
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "convert": "text"}),
        )
        .await;
    assert!(!err && text.contains("converted to text"), "{text}");
    assert!(!text.contains("Checklist"), "{text}");
    let (err, text) = h
        .call(
            &t,
            "note_update",
            json!({"slug": "shopping", "convert": "list", "addItems": ["Tea"]}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("converted to list, added 1 item"), "{text}");
    assert!(
        text.ends_with("Checklist, 0/4 done:\n1. [ ] Milk\n2. [ ] Bread\n3. [ ] Eggs\n4. [ ] Tea"),
        "{text}"
    );
}

#[tokio::test]
async fn notes_search_filters_and_hits_show_keep_fields() {
    let h = start().await;
    let t = h.issue("claude-code", "read,chat,write");
    shopping_note(&h, &t).await;
    h.call(&t, "note_update", json!({"slug": "shopping", "check": [1], "reminderAt": "2026-11-03T09:00:00+01:00", "archived": true})).await;
    h.call(
        &t,
        "note_save",
        json!({"title": "Plain", "content": "milk is white"}),
    )
    .await;

    let (err, text) = h
        .call(
            &t,
            "notes_search",
            json!({"label": "#GodLevel", "color": "Blue", "type": "list", "archived": "only"}),
        )
        .await;
    assert!(!err, "{text}");
    let q = &h
        .mock
        .requests("/v1/notes")
        .into_iter()
        .filter(|r| r.method == "GET")
        .last()
        .unwrap()
        .query;
    for part in ["tag=godlevel", "color=blue", "type=list", "archived=only"] {
        assert!(q.contains(part), "{q}");
    }
    assert!(
        text.starts_with(
            "1 note(s) with label \"GodLevel\" in colour blue of type list (archived only):"
        ),
        "{text}"
    );
    assert!(text.contains("[pinned] [archived]"), "{text}");
    assert!(text.contains("colour blue · labels: GodLevel, Fisica 2 · checklist 1/3 done · reminder 2026-11-03 09:00"), "{text}");
    assert!(
        text.contains("- [x] Milk"),
        "the excerpt is the derived checklist: {text}"
    );

    // The old `tag` argument still works, and archived=exclude hides the archived one.
    let (_, text) = h
        .call(
            &t,
            "notes_search",
            json!({"tag": "godlevel", "archived": "exclude"}),
        )
        .await;
    assert_eq!(text, "No notes with label \"godlevel\" (archive excluded).");
    let (_, text) = h.call(&t, "notes_search", json!({"tag": "godlevel"})).await;
    assert!(
        text.starts_with("1 note(s) with label \"godlevel\":"),
        "{text}"
    );
    let (_, text) = h
        .call(&t, "notes_search", json!({"q": "milk", "type": "text"}))
        .await;
    assert!(
        text.contains("\"Plain\"") && !text.contains("\"Shopping\""),
        "{text}"
    );
    let (err, text) = h.call(&t, "notes_search", json!({"type": "video"})).await;
    assert!(err && text.contains("Invalid arguments"), "{text}");
}

#[tokio::test]
async fn note_labels_lists_display_names_with_counts() {
    let h = start().await;
    let t = h.issue("claude-code", "read");
    let (_, text) = h.call(&t, "note_labels", json!({})).await;
    assert_eq!(text, "No labels yet.");
    let w = h.issue("claude-code", "read,write");
    shopping_note(&h, &w).await;
    h.call(
        &w,
        "note_save",
        json!({"title": "Two", "content": "x", "labels": ["GodLevel"]}),
    )
    .await;
    let (err, text) = h.call(&t, "note_labels", json!({})).await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("2 label(s):\n- GodLevel (2 notes)\n- Fisica 2 (1 note)\n"),
        "{text}"
    );
    assert_eq!(h.mock.requests("/v1/notes/labels")[1].method, "GET");
}

#[tokio::test]
async fn notes_need_the_right_scopes() {
    let h = start().await;
    let reader = h.issue("grok", "read");
    let names = h.tool_names(&reader).await;
    assert!(names.contains(&"note_get".to_owned()) && names.contains(&"notes_search".to_owned()));
    assert!(!names.contains(&"note_save".to_owned()) && !names.contains(&"note_append".to_owned()));
    assert!(
        names.contains(&"note_labels".to_owned()) && !names.contains(&"note_update".to_owned())
    );
    let (err, text) = h
        .call(&reader, "note_update", json!({"slug": "x", "pinned": true}))
        .await;
    assert!(err && text.contains("lacks the `write` scope"), "{text}");
    let (err, text) = h
        .call(&reader, "note_save", json!({"title": "x", "content": "y"}))
        .await;
    assert!(err && text.contains("lacks the `write` scope"), "{text}");
    assert!(h.mock.requests("/v1/notes").is_empty());
}

#[tokio::test]
async fn ask_lucina_takes_12000_characters_and_points_to_notes() {
    let h = start().await;
    let t = h.issue("chatgpt", "read,chat");
    let (err, text) = h
        .call(&t, "ask_lucina", json!({"message": "x".repeat(12_000)}))
        .await;
    assert!(!err, "{text}");
    let (err, text) = h
        .call(&t, "ask_lucina", json!({"message": "x".repeat(12_001)}))
        .await;
    assert!(err && text.contains("12000"), "{text}");
    let r = h.rpc(&t, "tools/list", json!({})).await;
    let ask = r["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "ask_lucina")
        .unwrap()
        .clone();
    assert!(ask["description"].as_str().unwrap().contains("note_save"));
}

#[tokio::test]
async fn tasks_list_add_complete() {
    let h = start().await;
    let t = h.issue("claude-code", "read,chat,write");
    let (err, text) = h.call(&t, "tasks_list", json!({})).await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("Today (today is 2026-10-22; done today 1/5):"),
        "{text}"
    );
    assert!(text.contains("Overdue:\n- 10 min anki/memrise · Inbox · overdue since 2026-10-20 (2 d) ↻ every day · @lingue [id a2]"), "{text}");
    assert!(
        text.contains("- 20min speaking · Lingue · today · p1 [id a5]"),
        "{text}"
    );
    let q = &h.mock.requests("/v1/tasks/state")[0].query;
    assert_eq!(q, "view=today");
    // a project is a Todoist filter
    let _ = h.call(&t, "tasks_list", json!({"project": "Lingue"})).await;
    assert_eq!(
        h.mock.requests("/v1/tasks/state")[1].query,
        "view=filter&query=%23Lingue"
    );
    let (err, _) = h.call(&t, "tasks_list", json!({"view": "weird"})).await;
    assert!(err);

    let (err, text) = h
        .call(
            &t,
            "task_add",
            json!({"text": "chiamare Marco domani", "due": "today"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("Added \"chiamare Marco domani\", due \"domani\" (2026-10-23)"),
        "{text}"
    );
    let post = h.mock.requests("/v1/tasks/command").pop().unwrap();
    assert!(post.body["op_id"].as_str().unwrap().starts_with("mcp-"));
    assert_eq!(
        post.body["command"],
        json!({"type": "quick_add", "text": "chiamare Marco domani", "default_due": "today"})
    );
    assert!(
        post.body.get("timezone").is_none(),
        "the server fills in the owner's zone"
    );

    // by title: one match among today's tasks
    let (err, text) = h
        .call(&t, "task_complete", json!({"title": "shadowing"}))
        .await;
    assert!(!err, "{text}");
    let post = h.mock.requests("/v1/tasks/command").pop().unwrap();
    assert_eq!(
        post.body["command"],
        json!({"type": "complete", "task_id": "a1"})
    );
    // several matches: the ids come back
    let (err, text) = h.call(&t, "task_complete", json!({"title": "min"})).await;
    assert!(
        err && text.contains("Several tasks match")
            && text.contains("[id a5]")
            && text.contains("[id a2]"),
        "{text}"
    );
    // falls back to a search over all open tasks
    let (err, text) = h.call(&t, "task_complete", json!({"title": "club"})).await;
    assert!(!err, "{text}");
    let (err, text) = h.call(&t, "task_complete", json!({"id": "nope"})).await;
    assert!(err && text.contains("Task not found"), "{text}");
    let (err, text) = h
        .call(&t, "task_complete", json!({"title": "piano lessons"}))
        .await;
    assert!(err && text.contains("No open task matches"), "{text}");
}

#[tokio::test]
async fn tasks_need_the_right_scopes() {
    let h = start().await;
    let reader = h.issue("grok", "read");
    let names = h.tool_names(&reader).await;
    assert!(names.contains(&"tasks_list".to_owned()));
    assert!(
        !names.contains(&"task_add".to_owned()) && !names.contains(&"task_complete".to_owned())
    );
    assert!(
        !names.iter().any(|n| n.contains("delete")),
        "no delete tool"
    );
    let (err, text) = h.call(&reader, "task_add", json!({"text": "x"})).await;
    assert!(err && text.contains("lacks the `write` scope"), "{text}");
    assert!(h.mock.requests("/v1/tasks/command").is_empty());
}

#[tokio::test]
async fn library_tools_refs_scopes_and_backend_calls() {
    let h = start().await;
    let read = h.issue("reader", "read");
    for (name, args, expected) in [
        (
            "library_list_books",
            json!({"q":"book","onKindle":true,"kind":"dictionary"}),
            "[bk_0123456789abcdef, library]",
        ),
        (
            "library_search",
            json!({"q":"thought"}),
            "[bk_0123456789abcdef p.12 loc 170-172, kindle-clippings]",
        ),
        (
            "library_get_book",
            json!({"id":"bk_0123456789abcdef"}),
            "[bk_0123456789abcdef, library]",
        ),
        (
            "library_get_progress",
            json!({"id":"bk_0123456789abcdef"}),
            "progress unknown",
        ),
        (
            "library_get_highlights",
            json!({"id":"bk_0123456789abcdef"}),
            "[bk_0123456789abcdef p.12 loc 170-172, kindle-clippings]",
        ),
        (
            "library_get_recent_reading",
            json!({"days":7}),
            "sessions unavailable",
        ),
        (
            "library_get_brief",
            json!({"id":"bk_0123456789abcdef"}),
            "Generated extractive brief",
        ),
        (
            "library_find_related_notes",
            json!({"id":"bk_0123456789abcdef"}),
            "[obsidian:Vault/Reading/Book.md#L2]",
        ),
        (
            "library_find_related_notes",
            json!({"id":"bk_fedcba9876543210"}),
            "no Obsidian vault has been indexed",
        ),
        ("library_sync_status", json!({}), "imports log"),
    ] {
        let (err, text) = h.call(&read, name, args).await;
        assert!(!err, "{name}: {text}");
        assert!(text.contains(expected), "{name}: {text}");
    }
    assert!(h
        .mock
        .requests("/v1/library/books")
        .iter()
        .any(|r| r.query.contains("kind=dictionary")));
    let notes = h
        .mock
        .requests("/v1/library/books/bk_0123456789abcdef/notes");
    assert!(
        !notes.is_empty()
            && notes
                .iter()
                .all(|r| r.method == "GET" && r.query == "limit=20")
    );
    let args = json!({"id":"bk_0123456789abcdef"});
    assert!(
        h.call(&read, "library_generate_brief", args.clone())
            .await
            .0
    );
    let write = h.issue("writer", "write");
    let (err, text) = h.call(&write, "library_generate_brief", args).await;
    assert!(!err, "{text}");
    assert!(text.contains("not the owner's words"));
    assert!(text.contains("kindle-clippings]"));
    let requests = h
        .mock
        .requests("/v1/library/books/bk_0123456789abcdef/brief");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(
        requests[0].headers["authorization"],
        format!("Bearer {DEVICE_TOKEN}")
    );
    for (name, args) in [
        ("library_get_book", json!({"id":"../escape"})),
        ("library_list_books", json!({"limit":0})),
        ("library_get_recent_reading", json!({"days":0})),
        ("library_list_books", json!({"status":"owned"})),
        ("library_get_book", json!({})),
    ] {
        assert!(h.call(&read, name, args).await.0);
    }
}

#[tokio::test]
async fn computer_tools_need_the_computer_scope() {
    let h = start().await;
    let full = h.issue("grok", "read,chat,write");
    let names = h.tool_names(&full).await;
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("computer_") || n.starts_with("android_")),
        "{names:?}"
    );
    let (err, text) = h
        .call(&full, "computer_bash", json!({"command": "id"}))
        .await;
    assert!(err && text.contains("`computer` scope"), "{text}");
    assert!(h.mock.requests("/v1/computer/call").is_empty());
    let (err, text) = h
        .call(&full, "browser_action", json!({"action": "status"}))
        .await;
    assert!(err && text.contains("`computer` scope"), "{text}");
    assert!(h.mock.requests("/v1/computer/browser").is_empty());

    let owner = h.issue("claude", "read,computer");
    let r = h.rpc(&owner, "tools/list", json!({})).await;
    let tools: Vec<&Value> = r["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| {
            t["name"].as_str().unwrap().contains("computer_")
                || t["name"].as_str().unwrap().starts_with("android_")
        })
        .collect();
    assert_eq!(tools.len(), 16);
    for t in &tools {
        assert_eq!(t["annotations"]["destructiveHint"], false, "{t}");
    }

    let r = h
        .rpc(
            &owner,
            "tools/call",
            json!({"name": "computer_screenshot", "arguments": {}}),
        )
        .await;
    assert_eq!(r["content"][0]["type"], "image");
    assert_eq!(r["content"][0]["mimeType"], "image/png");
    assert!(r["content"][1]["text"]
        .as_str()
        .unwrap()
        .contains("window_id"));

    let (err, text) = h
        .call(&owner, "computer_bash", json!({"command": "echo hi"}))
        .await;
    assert!(!err && text == "hi\n", "{text}");
    let sent = h.mock.requests("/v1/computer/call");
    assert_eq!(sent.last().unwrap().body["sandbox"], "workspace");
    assert_eq!(
        sent.last().unwrap().headers["x-secretary-caller"],
        "mcp:claude"
    );

    let (err, text) = h
        .call(&owner, "android_bash", json!({"command": "id"}))
        .await;
    assert!(err && text.contains("driving"), "{text}");

    let (err, text) = h
        .call(
            &owner,
            "computer_task",
            json!({"task": "open example.com", "wait_seconds": 10}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains("completed in 12 s") && text.ends_with("Example Domain."),
        "{text}"
    );
    assert_eq!(
        h.mock.requests("/v1/computer/task")[0].body["task"],
        "open example.com"
    );
}

/// LS-C019: `browser_action` is Lucinet on her PC (`tetris`), one step per call
/// over `POST /v1/computer/browser`, and it needs the `computer` scope.
#[tokio::test]
async fn browser_action_drives_lucinet_on_her_pc() {
    let h = start().await;
    let owner = h.issue("claude", "read,computer");
    let names = h.tool_names(&owner).await;
    assert!(names.contains(&"browser_action".to_owned()), "{names:?}");

    let (err, text) = h
        .call(
            &owner,
            "browser_action",
            json!({"action": "navigate", "url": "https://example.com"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("Example Domain"), "{text}");
    let sent = h.mock.requests("/v1/computer/browser");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "POST");
    assert_eq!(sent[0].body["action"], "navigate");
    assert_eq!(sent[0].body["url"], "https://example.com");
    assert!(sent[0].body.get("timeoutMs").is_none(), "{}", sent[0].body);
    assert_eq!(sent[0].headers["x-secretary-caller"], "mcp:claude");

    let (err, text) = h
        .call(
            &owner,
            "browser_action",
            json!({"action": "find", "query": "more"}),
        )
        .await;
    assert!(!err && text.contains("More information"), "{text}");
    let sent = h.mock.requests("/v1/computer/browser");
    assert_eq!(sent.last().unwrap().body["query"], "more");

    let (err, text) = h
        .call(
            &owner,
            "browser_action",
            json!({"action": "navigate", "url": "https://down.example.com"}),
        )
        .await;
    assert!(
        err && text.contains("Lucinet") && text.contains("tetris"),
        "{text}"
    );

    let (err, text) = h
        .call(
            &owner,
            "browser_action",
            json!({"action": "act", "oops": 1}),
        )
        .await;
    assert!(err && text.contains("Invalid arguments"), "{text}");
    assert_eq!(h.mock.requests("/v1/computer/browser").len(), 3);
}

/// LS-C020: every browser action points out the active Lucinet tab — on success
/// and on failure — and a call that could not work is answered with a diagnostic
/// that says what was expected and what to call next, without a round trip.
#[tokio::test]
async fn browser_action_names_the_tab_and_diagnoses_a_wrong_call() {
    let h = start().await;
    let owner = h.issue("claude", "read,computer");

    // Success: the tab is the first line, before what the action answered.
    let (err, text) = h
        .call(&owner, "browser_action", json!({"action": "status"}))
        .await;
    assert!(!err, "{text}");
    assert_eq!(
        text.lines().next(),
        Some("[Lucinet tab #3: \"GitHub\" — https://github.com/nexu/SecretaryIOS (4 tabs open)]"),
        "{text}"
    );
    assert!(text.contains("Example Domain"), "{text}");

    // The actions that name a tab list them, the active one marked with `*`.
    let (err, text) = h
        .call(&owner, "browser_action", json!({"action": "tabs_list"}))
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("* #3 \"GitHub\""), "{text}");
    assert!(text.contains("#1 \"New Tab\" — chrome://newtab/"), "{text}");

    // What `find` matched is one line each.
    let (err, text) = h
        .call(
            &owner,
            "browser_action",
            json!({"action": "find", "query": "more"}),
        )
        .await;
    assert!(
        !err && text.contains("- link \"More information\""),
        "{text}"
    );

    // A refusal Lucina rendered herself keeps her code, her words and the tab.
    let (err, text) = h
        .call(
            &owner,
            "browser_action",
            json!({"action": "act", "node_id": "0123456789abcdef", "node_action": "click"}),
        )
        .await;
    assert!(err, "{text}");
    assert!(text.contains("[BROWSER_NODE_NOT_FOUND]"), "{text}");
    assert!(text.contains("in: Lucinet tab #3"), "{text}");
    assert!(text.contains("expected: a node_id from a fresh"), "{text}");
    assert!(
        text.contains("hint: Call browser_action(action=\"tree\")"),
        "{text}"
    );

    // LS-C020 (F2): a refusal that arrived with a diagnostic of Lucina's own keeps
    // her code (`BROWSER_TIMEOUT`, not the flattened `BROWSER_UNAVAILABLE`), her
    // `expected` and `hint`, and the tab it happened on.
    let (err, text) = h
        .call(
            &owner,
            "browser_action",
            json!({"action": "navigate", "url": "https://slow.example.com"}),
        )
        .await;
    assert!(err, "{text}");
    assert!(text.contains("[BROWSER_TIMEOUT]"), "{text}");
    assert!(text.contains("in: Lucinet tab #3"), "{text}");
    assert!(
        text.contains("expected: Lucinet to answer within"),
        "{text}"
    );
    assert!(text.contains("hint: Retry with a larger"), "{text}");
    assert!(
        !text.contains("not reachable right now"),
        "the generic paragraph must not be substituted: {text}"
    );

    // A call that could not work is refused here, with what was expected and a
    // hint, and never reaches her PC.
    let before = h.mock.requests("/v1/computer/browser").len();
    for (args, want) in [
        (json!({"action": "nope"}), "[BROWSER_UNKNOWN_ACTION]"),
        (json!({"action": "navigate"}), "[MISSING_REQUIRED_ARG]"),
        (
            json!({"action": "navigate", "url": "example.com"}),
            "[BROWSER_BAD_REQUEST]",
        ),
        (json!({"action": "act"}), "[MISSING_REQUIRED_ARG]"),
        (
            json!({"action": "press", "key": "F1"}),
            "[BROWSER_BAD_REQUEST]",
        ),
        (
            json!({"action": "tabs_switch", "tab_id": "three"}),
            "[BROWSER_BAD_REQUEST]",
        ),
        (
            json!({"action": "click_at", "x": 1}),
            "[BROWSER_BAD_REQUEST]",
        ),
        (json!({"action": "wait"}), "[MISSING_REQUIRED_ARG]"),
        (
            json!({"action": "find", "limit": 300}),
            "[BROWSER_BAD_REQUEST]",
        ),
        (json!({"action": "inspect"}), "[BROWSER_BAD_REQUEST]"),
    ] {
        let (err, text) = h.call(&owner, "browser_action", args.clone()).await;
        assert!(err, "{args}: {text}");
        assert!(text.contains(want), "{args}: {text}");
        assert!(text.contains("expected:"), "{args}: {text}");
        assert!(text.contains("hint:"), "{args}: {text}");
    }
    assert_eq!(h.mock.requests("/v1/computer/browser").len(), before);

    // A field the schema does not have is refused before the round trip, too.
    let (err, text) = h
        .call(
            &owner,
            "browser_action",
            json!({"action": "status", "oops": 1}),
        )
        .await;
    assert!(
        err && text.contains("[UNKNOWN_FIELD]") && text.contains("Drop `oops`"),
        "{text}"
    );
    assert_eq!(h.mock.requests("/v1/computer/browser").len(), before);
}

#[tokio::test]
async fn au_find_tools() {
    let h = start().await;
    let read = h.issue("claude", "read");
    let r = h.rpc(&read, "tools/list", json!({})).await;
    let tools = r["tools"].as_array().unwrap();
    for name in ["au_people_search", "au_building", "au_campus_map"] {
        let t = tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name}"));
        assert_eq!(t["annotations"]["readOnlyHint"], true, "{t}");
        assert_eq!(t["annotations"]["destructiveHint"], false, "{t}");
        assert_eq!(t["inputSchema"]["additionalProperties"], false, "{t}");
    }
    let people = tools
        .iter()
        .find(|t| t["name"] == "au_people_search")
        .unwrap();
    assert_eq!(people["inputSchema"]["required"], json!(["query"]));
    assert!(people["description"]
        .as_str()
        .unwrap()
        .contains("never pick one"));
    let init = h
        .rpc(
            &read,
            "initialize",
            json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}),
        )
        .await;
    assert!(init["instructions"]
        .as_str()
        .unwrap()
        .contains("au_campus_map"));
    // a coding agent may look things up too
    let agent = h.issue("agent-x", "agents");
    let names = h.tool_names(&agent).await;
    for t in ["au_people_search", "au_building", "au_campus_map"] {
        assert!(names.contains(&t.to_owned()), "{t} missing");
    }
    let (err, _) = h
        .call(&agent, "au_building", json!({"query": "1532"}))
        .await;
    assert!(!err);

    let r = h
        .rpc(
            &read,
            "tools/call",
            json!({"name": "au_people_search", "arguments": {"query": " Jens Hansen ", "lang": "da"}}),
        )
        .await;
    assert_eq!(r["isError"], false, "{r}");
    let text = r["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("1. Jens Hansen — Lektor — Datalogi — room 1532-123 — jh@cs.au.dk — +45 8715 0000 — https://www.au.dk/en/jh@cs"),
        "{text}"
    );
    assert!(
        text.ends_with("Raw fields only; nothing inferred."),
        "{text}"
    );
    let raw: Value = serde_json::from_str(r["content"][1]["text"].as_str().unwrap()).unwrap();
    assert_eq!(raw["people"][0]["uuid"], "u1");
    let sent = h.mock.requests("/v1/au/people");
    assert_eq!(sent[0].query, "q=Jens+Hansen&lang=da");
    assert_eq!(sent[0].headers["x-secretary-caller"], "mcp:claude");

    let (err, text) = h
        .call(&read, "au_people_search", json!({"query": "down"}))
        .await;
    assert!(
        err && text.contains("unreachable") && text.contains("pure.au.dk"),
        "{text}"
    );

    // arguments are checked before the round trip
    for (tool, args) in [
        ("au_people_search", json!({"query": ""})),
        ("au_people_search", json!({"query": "x".repeat(201)})),
        ("au_people_search", json!({"query": "x", "lang": "it"})),
        ("au_building", json!({})),
        ("au_campus_map", json!({"zoom": 19})),
        ("au_campus_map", json!({"building": "../etc"})),
        ("au_campus_map", json!({"latitude": 56.1})),
        (
            "au_campus_map",
            json!({"latitude": 40.0, "longitude": 10.0}),
        ),
    ] {
        let (err, text) = h.call(&read, tool, args.clone()).await;
        assert!(err, "{tool} {args}: {text}");
    }
    assert_eq!(h.mock.requests("/v1/au/people").len(), 2);
    assert!(h.mock.requests("/v1/au/map.png").is_empty());

    let r = h
        .rpc(
            &read,
            "tools/call",
            json!({"name": "au_campus_map", "arguments": {"building": "1532"}}),
        )
        .await;
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["content"][0]["type"], "image");
    assert_eq!(r["content"][0]["mimeType"], "image/png");
    assert_eq!(r["content"][0]["data"], "iVBORw0KGgo=");
    let caption = r["content"][1]["text"].as_str().unwrap();
    assert!(caption.contains("building 1532, zoom 17"), "{caption}");
    assert!(
        caption.contains("© OpenStreetMap contributors"),
        "{caption}"
    );
    let (err, caption) = h.call(&read, "au_campus_map", json!({})).await;
    assert!(
        !err && caption.contains("AU park") && caption.contains("zoom 15"),
        "{caption}"
    );
    let maps = h.mock.requests("/v1/au/map.png");
    assert_eq!(maps[0].query, "building=1532&z=17");
    assert_eq!(maps[1].query, "lat=56.1697&lng=10.2039&z=15");
}

#[tokio::test]
async fn secret_requests_send_names_and_never_a_value() {
    let h = start().await;
    let t = h.issue("claude-code", "chat");
    let r = h.rpc(&t, "tools/list", json!({})).await;
    let tools = r["tools"].as_array().unwrap();
    let tool = tools
        .iter()
        .find(|t| t["name"] == "secret_request")
        .unwrap();
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(
        tool["inputSchema"]["required"],
        json!(["project", "environment", "reason", "plan"])
    );
    assert!(tool["inputSchema"]["properties"].get("value").is_none());
    assert!(tool["inputSchema"]["properties"]
        .get("asking_client")
        .is_none());
    assert!(tool["description"]
        .as_str()
        .unwrap()
        .contains("never takes a value"));
    assert!(!tool["description"]
        .as_str()
        .unwrap()
        .contains("own broker caller"));
    let plan =
        "1. Find GBGO_WIFI_PSK in Lucina's secrets.\n2. Run the join tool after it is saved.";
    let base = json!({"name":"GBGO_WIFI_PSK","project":"lucinaos","environment":"prod",
                      "reason":"The laptop image joins the home Wi-Fi","from":"gbgo-wifi","plan": plan});
    for (field, value) in [
        ("value", json!("hunter2-hunter2")),
        ("secret", json!("x")),
        ("asking_client", json!("spoof")),
        ("name", json!("A B")),
        ("project", json!("")),
        ("environment", json!("prod/x")),
        ("reason", json!(" ")),
        ("reason", json!("x".repeat(501))),
        ("from", json!("x".repeat(121))),
        ("plan", json!("1. Find it.")),
        (
            "plan",
            json!("1. Find it.\n2. Use ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
        ),
    ] {
        let mut args = base.clone();
        args[field] = value;
        assert!(h.call(&t, "secret_request", args).await.0, "{field}");
    }
    assert!(h.mock.requests("/v1/secrets/request").is_empty());
    let (err, text) = h.call(&t, "secret_request", base.clone()).await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("Asked the owner for `GBGO_WIFI_PSK` in lucinaos / prod / /"),
        "{text}"
    );
    assert!(text.contains("never comes back here"), "{text}");
    let sent = &h.mock.requests("/v1/secrets/request")[0];
    assert_eq!(sent.body["asking_client"], "claude-code");
    assert_eq!(sent.body["from"], "gbgo-wifi");
    assert!(sent.body["plan"]
        .as_str()
        .unwrap()
        .contains("Find GBGO_WIFI_PSK"));
    assert!(sent.body.get("path").is_none() && sent.body.get("new_project").is_none());
    assert_eq!(
        sent.headers["authorization"],
        format!("Bearer {DEVICE_TOKEN}")
    );
    let mut args = base.clone();
    args["new_project"] = json!(true);
    let (err, text) = h.call(&t, "secret_request", args).await;
    assert!(!err && text.contains("create the project"), "{text}");
    // Needs the chat scope.
    let read = h.issue("reader", "read");
    let (err, text) = h.call(&read, "secret_request", base).await;
    assert!(err && text.contains("`chat` scope"), "{text}");
}

#[tokio::test]
async fn a_multi_value_card_sends_field_names_only() {
    let h = start().await;
    let t = h.issue("claude-code", "chat");
    let plan = "1. Sign in to LucinaMail.\n2. Read the inbox once it is saved.";
    let base = json!({
        "project": "lucina", "environment": "prod",
        "reason": "LucinaMail needs a login", "plan": plan,
        "title": "Sign in to LucinaMail", "scope": "mylucina20 Gmail",
        "fields": [
            {"name": "LUCINAMAIL_USER", "label": "Username", "kind": "text"},
            {"name": "LUCINAMAIL_PASSWORD", "label": "Password", "kind": "secret"},
        ],
    });
    // A value in the top-level args, or in a field, is refused.
    let mut v = base.clone();
    v["value"] = json!("hunter2");
    assert!(h.call(&t, "secret_request", v).await.0, "top-level value");
    let mut v = base.clone();
    v["fields"][0]["value"] = json!("hunter2");
    assert!(h.call(&t, "secret_request", v).await.0, "field value");
    // A duplicate field name, and a token-shaped label, are refused.
    let mut v = base.clone();
    v["fields"][1]["name"] = json!("LUCINAMAIL_USER");
    assert!(h.call(&t, "secret_request", v).await.0, "duplicate name");
    let mut v = base.clone();
    v["fields"][1]["label"] = json!("ghp_abcdefghijklmnopqrstuvwxyz0123456789");
    assert!(h.call(&t, "secret_request", v).await.0, "token label");
    // The good call sends names only, and the format lists the fields.
    let (err, text) = h.call(&t, "secret_request", base).await;
    assert!(!err, "{text}");
    assert!(
        text.contains("LUCINAMAIL_USER, LUCINAMAIL_PASSWORD"),
        "{text}"
    );
    let sent = &h.mock.requests("/v1/secrets/request")[0];
    assert_eq!(sent.body["fields"].as_array().unwrap().len(), 2);
    assert_eq!(sent.body["title"], "Sign in to LucinaMail");
    assert!(
        sent.body.get("name").is_none(),
        "name comes from the first field"
    );
    assert!(
        sent.body["fields"][0].get("value").is_none(),
        "no value leaves here"
    );
}

#[tokio::test]
async fn secret_run_uses_lucina_secrets_and_never_a_value() {
    let h = start().await;
    let t = h.issue("claude-code", "chat");
    let r = h.rpc(&t, "tools/list", json!({})).await;
    let tool = r["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "secret_run")
        .unwrap();
    assert!(tool["inputSchema"]["properties"].get("value").is_none());
    assert!(tool["description"]
        .as_str()
        .unwrap()
        .contains("Lucina secrets"));
    let plan = "1. Find GBGO_WIFI_PSK in Lucina secrets.\n2. Run lucimail list.";
    let base = json!({"name":"GBGO_WIFI_PSK","project":"lucinaos","environment":"prod","plan": plan, "run": ["lucimail", "list"]});
    let mut shell = base.clone();
    shell["run"] = json!(["bash", "-c"]);
    assert!(h.call(&t, "secret_run", shell).await.0);
    assert!(h.mock.requests("/v1/secrets/run").is_empty());
    let (err, text) = h.call(&t, "secret_run", base).await;
    assert!(!err, "{text}");
    assert!(
        text.contains("Ran `lucimail list` for `GBGO_WIFI_PSK`"),
        "{text}"
    );
    assert!(text.contains("Lucina secrets supplied the value"), "{text}");
    assert!(text.contains("exit 0"), "{text}");
    let sent = &h.mock.requests("/v1/secrets/run")[0];
    assert!(sent.body.get("value").is_none());
    assert_eq!(sent.body["run"], json!(["lucimail", "list"]));
    assert_eq!(sent.body["asking_client"], "claude-code");
}

#[tokio::test]
async fn bitvavo_balance_is_read_only_and_shows_the_numbers() {
    let h = start().await;
    let t = h.issue("claude-code", "read,chat,write");
    let r = h.rpc(&t, "tools/list", json!({})).await;
    let tool = r["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "bitvavo_balance")
        .unwrap();
    assert_eq!(tool["title"], "Bitvavo balance");
    assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
    assert_eq!(tool["annotations"]["destructiveHint"], false, "{tool}");
    assert_eq!(tool["annotations"]["idempotentHint"], true, "{tool}");
    assert!(
        tool["inputSchema"].get("required").is_none(),
        "the balance tool takes nothing: {tool}"
    );
    let description = tool["description"].as_str().unwrap();
    assert!(description.contains("places no order"), "{description}");
    assert!(description.contains("secret_request"), "{description}");
    assert!(
        description.contains("Bitvavo_apikey_ID") && description.contains("bitvavo_apikey_secret"),
        "the description names the secrets by their real names: {description}"
    );
    let init = h
        .rpc(
            &t,
            "initialize",
            json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}),
        )
        .await;
    assert!(
        init["instructions"]
            .as_str()
            .unwrap()
            .contains("nothing in this server places an order"),
        "the instructions say the one tool only reads"
    );

    let (err, text) = h.call(&t, "bitvavo_balance", json!({})).await;
    assert!(!err, "{text}");
    assert_eq!(
        text,
        "Bitvavo balance, read through LucinaTrading. Nothing was ordered or moved:\n\
         - BTC: available 0.0022, in order 0.0, held 0.0022, EUR 94.6\n\
         - ADA: available 12.5, in order 1.0, held 12.5, EUR -\n\
         No EUR price for: ADA\n\
         Total: EUR 94.6"
    );
    let sent = &h.mock.requests("/v1/bitvavo/balance")[0];
    assert_eq!(sent.method, "GET");
    assert!(sent.body.is_null(), "no body: {sent:?}");

    // reading the balance needs the read scope, and it is never a command
    let chat = h.issue("bot", "chat");
    assert!(!h
        .tool_names(&chat)
        .await
        .contains(&"bitvavo_balance".to_string()));
    let (err, text) = h.call(&chat, "bitvavo_balance", json!({})).await;
    assert!(err && text.contains("`read` scope"), "{text}");
    assert_eq!(h.mock.requests("/v1/bitvavo/balance").len(), 1);
}

#[tokio::test]
async fn decisions_validate_forward_and_stop_polling() {
    let h = start().await;
    let t = h.issue("claude-code", "chat");
    let base = json!({"question":"Ship?","options":["Ship","Wait"],"recommendation":"1","impact":"low","reversible":true});
    for (field, value) in [
        ("options", json!(["Ship"])),
        ("options", json!(["a", "b", "c", "d", "e", "f", "g"])),
        ("options", json!(["Ship", " ship "])),
        ("options", json!(["", "Wait"])),
        ("recommendation", json!("nope")),
        ("question", json!("x".repeat(2001))),
        ("context", json!("x".repeat(8001))),
        ("topic", json!("x".repeat(65))),
        ("asking_session", json!("x".repeat(121))),
        ("wait_seconds", json!(101)),
        ("wait_seconds", json!(-1)),
        ("asking_client", json!("spoof")),
        ("unknown", json!(true)),
    ] {
        let mut args = base.clone();
        args[field] = value;
        assert!(h.call(&t, "lucina_decide", args).await.0, "{field}");
    }
    assert!(h.mock.requests("/v1/decisions").is_empty());
    let mut args = base.clone();
    args["wait_seconds"] = json!(7);
    let (err, text) = h.call(&t, "lucina_decide", args).await;
    assert!(!err, "{text}");
    assert!(text.starts_with("Lucina decided: GO with \"Ship\" (confidence 0.86)."));
    assert_eq!(h.mock.requests("/v1/decisions/dc-012345abcdef").len(), 1);
    let sent = &h.mock.requests("/v1/decisions")[0];
    assert_eq!(sent.body["asking_client"], "claude-code");
    assert!(sent.body.get("wait_seconds").is_none());
    assert_eq!(
        sent.headers["authorization"],
        format!("Bearer {DEVICE_TOKEN}")
    );
    let (err, text) = h
        .call(
            &t,
            "lucina_decision_status",
            json!({"decision_id":"dc-012345abcdef","wait_seconds":7}),
        )
        .await;
    assert!(!err, "{text}");
    assert_eq!(h.mock.requests("/v1/decisions/dc-012345abcdef").len(), 2);
    for args in [
        json!({"decision_id":"bad"}),
        json!({"decision_id":"dc-012345abcdef","wait_seconds":101}),
        json!({"decision_id":"dc-012345abcdef","extra":true}),
    ] {
        assert!(h.call(&t, "lucina_decision_status", args).await.0);
    }
    let (err, text) = h
        .call(
            &t,
            "lucina_decision_withdraw",
            json!({"decision_id":"dc-012345abcdef","reason":" settled & done "}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.starts_with("Withdrawn: decision dc-012345abcdef needs no answer. Withdrawn by the asker: settled elsewhere"), "{text}");
    let sent = h.mock.requests("/v1/decisions/dc-012345abcdef");
    let sent = sent.last().unwrap();
    assert_eq!(sent.method, "DELETE");
    assert_eq!(sent.query, "reason=settled+%26+done");
    let count = h.mock.requests("/v1/decisions/dc-012345abcdef").len();
    for args in [
        json!({}),
        json!({"decision_id":"bad"}),
        json!({"decision_id":"dc-012345abcdef","reason":"x".repeat(501)}),
        json!({"decision_id":"dc-012345abcdef","extra":true}),
    ] {
        assert!(h.call(&t, "lucina_decision_withdraw", args).await.0);
    }
    assert_eq!(
        h.mock.requests("/v1/decisions/dc-012345abcdef").len(),
        count
    );
    let (err, text) = h
        .call(&t, "lucina_job_status", json!({"job_id":"j1"}))
        .await;
    assert!(!err, "{text}");
    for part in [
        "done",
        "research",
        "Found it",
        "createdAt",
        "startedAt",
        "finishedAt",
    ] {
        assert!(text.contains(part), "{text}");
    }
    assert!(
        h.call(&t, "lucina_job_status", json!({"job_id":"j1","extra":true}))
            .await
            .0
    );
}

#[tokio::test]
async fn ask_allow_is_encoded_in_prefix() {
    let h = start().await;
    let t = h.issue("claude-code", "chat");
    let (err, text) = h
        .call(
            &t,
            "ask_lucina",
            json!({"message":"Hi","allow":["tasks","notes","tasks"]}),
        )
        .await;
    assert!(!err, "{text}");
    assert_eq!(
        h.mock.requests("/v1/chat")[0].body["message"],
        "[via Lucina MCP, from claude-code; allow=notes,tasks] Hi"
    );
}

#[tokio::test]
async fn debug_events_lists_the_phone_steps_with_filters() {
    let h = start().await;
    let t = h.issue("claude-code", "read");
    let (err, text) = h
        .call(
            &t,
            "debug_events",
            json!({"device": "iphone", "since": "1h", "type": "net", "limit": 50}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("2 debug event(s) (device iphone, type net*, since 1h)"),
        "{text}"
    );
    assert!(text.contains("[Giuseppe's iPhone/app] notification.action action=approve id=ap_1  (seq 41, build adfd5fe)"), "{text}");
    assert!(
        text.contains(
            "net.request duration_ms=210 method=POST path=/v1/approvals/{id}/decide status=409"
        ),
        "{text}"
    );
    let q = &h.mock.requests("/v1/debug/events")[0].query;
    for (k, v) in [
        ("device", "iphone"),
        ("since", "1h"),
        ("type", "net"),
        ("limit", "50"),
    ] {
        assert_eq!(
            query_param(&format!("http://x/?{q}"), k).as_deref(),
            Some(v),
            "{q}"
        );
    }
    let (err, text) = h.call(&t, "debug_events", json!({"limit": 0})).await;
    assert!(err && text.contains("limit"), "{text}");
    let (err, _) = h.call(&t, "debug_events", json!({"nope": 1})).await;
    assert!(err);
}

#[tokio::test]
async fn a_new_mail_account_is_registered_over_mcp() {
    let h = start().await;
    let t = h.issue("claude-code", "read,chat,write");
    let r = h.rpc(&t, "tools/list", json!({})).await;
    let tool = |name: &str| -> Value {
        r["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|one| one["name"] == name)
            .cloned()
            .unwrap()
    };

    // The three are offered, each with the schema and the hints it promises.
    let protocols = tool("mail_protocols");
    assert_eq!(protocols["annotations"]["readOnlyHint"], true);
    assert_eq!(protocols["annotations"]["destructiveHint"], false);
    assert_eq!(protocols["annotations"]["idempotentHint"], true);
    assert_eq!(protocols["inputSchema"]["type"], "object");
    for word in ["protocols", "presets", "gmail", "proton-bridge"] {
        assert!(
            protocols["description"].as_str().unwrap().contains(word),
            "mail_protocols says nothing of {word}: {}",
            protocols["description"]
        );
    }
    let start_tool = tool("mail_register_start");
    assert_eq!(start_tool["annotations"]["readOnlyHint"], false);
    assert_eq!(start_tool["annotations"]["destructiveHint"], false);
    assert_eq!(
        start_tool["inputSchema"]["required"],
        json!(["protocol", "email"])
    );
    assert_eq!(start_tool["inputSchema"]["additionalProperties"], false);
    for field in [
        "protocol",
        "email",
        "secret",
        "username",
        "imap_host",
        "imap_port",
        "smtp_host",
        "smtp_port",
        "pop3_host",
        "pop3_port",
        "jmap_url",
    ] {
        assert!(
            start_tool["inputSchema"]["properties"].get(field).is_some(),
            "mail_register_start takes no {field}"
        );
    }
    assert!(
        start_tool["description"]
            .as_str()
            .unwrap()
            .contains("mail_register_finish"),
        "{}",
        start_tool["description"]
    );
    let finish = tool("mail_register_finish");
    assert_eq!(finish["annotations"]["readOnlyHint"], false);
    assert_eq!(
        finish["inputSchema"]["required"],
        json!(["registration_id"])
    );
    assert_eq!(finish["inputSchema"]["additionalProperties"], false);
    let accounts = tool("mail_accounts");
    assert!(accounts["description"]
        .as_str()
        .unwrap()
        .contains("mail_protocols"));
    assert!(accounts["description"]
        .as_str()
        .unwrap()
        .contains("mail_register_start"));

    let (err, text) = h.call(&t, "mail_protocols", json!({})).await;
    assert!(!err, "{text}");
    assert_eq!(h.mock.requests("/v1/mail/protocols").len(), 1);
    for word in [
        "gmail",
        "outlook",
        "imap",
        "pop3",
        "jmap",
        "icloud",
        "proton-bridge",
        "oauth",
        "account",
        "email secret",
    ] {
        assert!(
            text.contains(word),
            "the table says nothing of {word}: {text}"
        );
    }

    // gmail and outlook: a link, a code and an id, and no password asked for.
    let (err, text) = h
        .call(
            &t,
            "mail_register_start",
            json!({"protocol": "Gmail", "email": "ada@example.com"}),
        )
        .await;
    assert!(!err, "{text}");
    let sent = h.mock.requests("/v1/mail/register/start");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "POST");
    assert_eq!(
        sent[0].body,
        json!({"protocol": "gmail", "email": "ada@example.com"})
    );
    assert!(text.contains("https://example.test/device"), "{text}");
    assert!(text.contains("ABCD-EF01"), "{text}");
    assert!(text.contains("reg-7"), "{text}");
    assert!(text.contains("mail_register_finish"), "{text}");

    // A password for a protocol that signs in through the browser is refused,
    // and nothing at all goes out.
    let (err, text) = h
        .call(
            &t,
            "mail_register_start",
            json!({"protocol": "gmail", "email": "ada@example.com", "secret": "hunter2"}),
        )
        .await;
    assert!(err && text.contains("never asked for"), "{text}");
    assert_eq!(h.mock.requests("/v1/mail/register/start").len(), 1);
    assert!(h.mock.requests("/v1/mail/register/account").is_empty());

    // An app password goes into one request body and into nothing else.
    let secret = "aaaa-bbbb-cccc-dddd";
    let (err, text) = h
        .call(
            &t,
            "mail_register_start",
            json!({
                "protocol": "imap",
                "email": "ada@example.com",
                "secret": secret,
                "imap_host": "imap.example.com",
                "imap_port": 993,
            }),
        )
        .await;
    assert!(!err, "{text}");
    let sent = h.mock.requests("/v1/mail/register/account");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].body,
        json!({
            "protocol": "imap",
            "email": "ada@example.com",
            "secret": secret,
            "imap_host": "imap.example.com",
            "imap_port": 993,
        })
    );
    assert!(!sent[0].path.contains(secret), "{}", sent[0].path);
    assert!(
        !text.contains(secret),
        "the answer repeats the secret: {text}"
    );
    assert!(text.contains("imap.example.com"), "{text}");

    for (args, why) in [
        (
            json!({"protocol": "imap", "email": "ada@example.com"}),
            "needs its secret",
        ),
        (
            json!({"protocol": "imap", "email": "  ", "secret": secret}),
            "empty",
        ),
        (
            json!({"protocol": "imap", "email": "ada@example.com", "secret": secret, "nope": 1}),
            "Invalid arguments",
        ),
    ] {
        let (err, text) = h.call(&t, "mail_register_start", args.clone()).await;
        assert!(err && text.contains(why), "{args} answered {text}");
    }
    assert_eq!(h.mock.requests("/v1/mail/register/account").len(), 1);

    // The one that waited for the browser is finished by its id.
    let (err, text) = h
        .call(
            &t,
            "mail_register_finish",
            json!({"registration_id": "reg-7"}),
        )
        .await;
    assert!(!err, "{text}");
    let sent = h.mock.requests("/v1/mail/register/finish");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].body, json!({"registration_id": "reg-7"}));
    assert!(
        text.contains("reg-7") && text.contains("signed_in"),
        "{text}"
    );
    for args in [json!({}), json!({"registration_id": " "})] {
        let (err, _) = h.call(&t, "mail_register_finish", args.clone()).await;
        assert!(err, "{args} was taken");
    }
    assert_eq!(h.mock.requests("/v1/mail/register/finish").len(), 1);

    // `read,chat` may see the table, and register nothing.
    let ro = h.issue("grok", "read,chat");
    let (err, _) = h.call(&ro, "mail_protocols", json!({})).await;
    assert!(!err);
    for (name, args) in [
        (
            "mail_register_start",
            json!({"protocol": "gmail", "email": "ada@example.com"}),
        ),
        ("mail_register_finish", json!({"registration_id": "reg-7"})),
    ] {
        let (err, text) = h.call(&ro, name, args).await;
        assert!(
            err && text.contains("lacks the `write` scope"),
            "{name}: {text}"
        );
    }
    assert_eq!(h.mock.requests("/v1/mail/register/start").len(), 1);
    assert_eq!(h.mock.requests("/v1/mail/register/finish").len(), 1);
    assert_eq!(h.mock.requests("/v1/mail/register/account").len(), 1);
}
