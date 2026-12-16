//! LucinaPhone (LS-C022): the four native Android tools end to end, over the MCP
//! transport and the mocked Android sandbox (`common::android_sandbox`).
//!
//! What these tests hold: the phone's own widgets are read and acted on instead
//! of a screenshot, every command names Lucina's one adb serial, a batch is one
//! round-trip and is never half done, and an MFA code reaches the phone without
//! ever coming back.

mod common;

use common::*;
use serde_json::json;

const SERIAL: &str = "192.168.240.112:5555";
const ADB: &str = "/opt/android-sdk/platform-tools/adb";
const PHONE_TOOLS: [&str; 4] = [
    "android_ui_tree",
    "android_act",
    "android_notifications",
    "android_mfa",
];

/// The commands that reached the Android sandbox, in order.
fn commands(h: &Harness) -> Vec<String> {
    h.mock
        .requests("/v1/computer/call")
        .iter()
        .map(|r| r.body["command"].as_str().unwrap_or("").to_owned())
        .collect()
}

/// A command with its shell quoting put back: what the phone's shell runs.
fn device_view(command: &str) -> String {
    command.replace(r"'\''", "'")
}

#[tokio::test]
async fn the_phone_is_read_by_its_own_widgets() {
    let h = start().await;
    let owner = h.issue("claude", "read,computer");
    let names = h.tool_names(&owner).await;
    for t in PHONE_TOOLS {
        assert!(
            names.contains(&t.to_owned()),
            "tools/list lacks {t}: {names:?}"
        );
    }

    let (err, text) = h
        .call(
            &owner,
            "android_ui_tree",
            json!({"interactive_only": false}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.contains(&format!("LucinaPhone ({SERIAL})")), "{text}");
    assert!(
        text.contains(
            "foreground com.azure.authenticator/com.microsoft.identity.clientui.MainActivity"
        ),
        "{text}"
    );
    assert!(
        text.contains("[1] TextView \"Enter the number shown\""),
        "{text}"
    );
    assert!(text.contains("[2] EditText"), "{text}");
    assert!(text.contains("editable"), "{text}");
    assert!(
        text.contains("[3] Button \"Yes\" id=com.azure.authenticator:id/yes (300,1170)"),
        "{text}"
    );

    // The guard, then one dump: two round-trips, each naming the one phone.
    let sent = h.mock.requests("/v1/computer/call");
    assert_eq!(sent.len(), 2);
    for r in &sent {
        assert_eq!(r.body["sandbox"], "android");
        assert_eq!(r.body["op"], "bash");
        assert_eq!(r.headers["x-secretary-caller"], "mcp:claude");
        let command = r.body["command"].as_str().unwrap();
        assert!(command.contains(&format!("-s {SERIAL}")), "{command}");
    }
    let guard = sent[0].body["command"].as_str().unwrap();
    assert!(guard.starts_with(&format!("{ADB} devices -l")), "{guard}");
    assert!(guard.contains("getprop ro.product.model"), "{guard}");
    let dump = sent[1].body["command"].as_str().unwrap();
    assert!(
        dump.contains("uiautomator dump /sdcard/lucina-phone.xml"),
        "{dump}"
    );
    assert!(dump.contains("rm -f /sdcard/lucina-phone.xml"), "{dump}");
    assert!(dump.contains("mCurrentFocus"), "{dump}");
}

#[tokio::test]
async fn actions_are_one_round_trip_and_never_a_guess() {
    let h = start().await;
    let owner = h.issue("claude", "read,computer");
    let (err, text) = h
        .call(
            &owner,
            "android_act",
            json!({"actions": [
                {"type": "tap_text", "text": "Yes"},
                {"type": "key", "key": "BACK"}
            ], "return_tree": false}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains(&format!("LucinaPhone ({SERIAL}): 2 action(s)")),
        "{text}"
    );
    assert!(text.contains("1. tapped \"Yes\" at (300,1170)"), "{text}");
    assert!(text.contains("2. pressed key 4"), "{text}");

    // The guard, the tree, and both actions in one script (with settle pause).
    let sent = commands(&h);
    assert_eq!(sent.len(), 3);
    assert!(sent[1].contains("uiautomator dump"), "{}", sent[1]);
    assert_eq!(
        sent[2],
        format!("{ADB} -s {SERIAL} shell 'input tap 300 1170; sleep 0.25; input keyevent 4'")
    );

    // An element that is not there refuses the whole batch: nothing is tapped.
    let before = sent.len();
    let (err, text) = h
        .call(
            &owner,
            "android_act",
            json!({"actions": [{"type": "tap_text", "text": "Cancel"}]}),
        )
        .await;
    assert!(err, "{text}");
    assert!(text.contains("no element"), "{text}");
    let after = commands(&h);
    assert_eq!(after.len(), before + 2, "the guard and the tree only");
    assert!(
        after[before..]
            .iter()
            .all(|c| !device_view(c).contains("input ")),
        "{after:?}"
    );

    // Arguments are checked before the phone is asked anything.
    let (err, text) = h.call(&owner, "android_act", json!({"actions": []})).await;
    assert!(err && text.contains("1-20 actions"), "{text}");
    let (err, text) = h
        .call(
            &owner,
            "android_act",
            json!({"actions": [{"type": "tap_xy", "x": 5000, "y": 1}]}),
        )
        .await;
    assert!(err && text.contains("at most 4096"), "{text}");
    let (err, text) = h
        .call(&owner, "android_act", json!({"actions": [], "oops": 1}))
        .await;
    assert!(err && text.contains("Invalid arguments"), "{text}");
    assert_eq!(
        commands(&h).len(),
        after.len(),
        "a refused call touches nothing"
    );
}

#[tokio::test]
async fn notifications_are_read_without_opening_them() {
    let h = start().await;
    let owner = h.issue("claude", "read,computer");
    let (err, text) = h.call(&owner, "android_notifications", json!({})).await;
    assert!(!err, "{text}");
    assert!(text.contains("2 active notification(s)"), "{text}");
    assert!(
        text.contains(
            "- com.whatsapp — Giuseppe: Ciao, how are you? (2 new messages) [2025-12-15 09:51 UTC]"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "- com.google.android.apps.maps — Traffic on your route: Slow down ahead [2025-12-15 09:50 UTC]"
        ),
        "{text}"
    );
    assert_eq!(commands(&h).len(), 2);

    let (err, text) = h
        .call(&owner, "android_notifications", json!({"package": "maps"}))
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("1 active notification(s)"), "{text}");
    assert!(text.contains("com.google.android.apps.maps"), "{text}");
    assert!(!text.contains("whatsapp"), "{text}");
    assert_eq!(commands(&h).len(), 4);
}

#[tokio::test]
async fn the_mfa_prompt_is_answered_and_the_code_never_comes_back() {
    let h = start().await;
    let owner = h.issue("claude", "read,computer");
    let (err, text) = h
        .call(
            &owner,
            "android_mfa",
            json!({"action": "approve_microsoft", "code": "42"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("answered and gone from the screen"), "{text}");
    assert!(!text.contains("42"), "the code is never reported: {text}");

    let sent = commands(&h);
    assert_eq!(sent.len(), 6, "{sent:?}");
    assert!(
        sent.iter().any(|c| c.contains("resolve-activity")),
        "{sent:?}"
    );
    assert!(sent.iter().any(|c| c.contains("am start -n")), "{sent:?}");
    let typed = sent.iter().find(|c| c.contains("input text")).unwrap();
    let view = device_view(typed);
    assert!(view.contains("input text '42'"), "{view}");
    assert!(view.contains("input tap 540 960"), "{view}");
    assert!(view.contains("input tap 300 1170"), "{view}");

    // A code that is not two digits is refused, and no secret field can be added.
    let before = sent.len();
    let (err, text) = h
        .call(
            &owner,
            "android_mfa",
            json!({"action": "approve_microsoft", "code": "4"}),
        )
        .await;
    assert!(err && text.contains("two digits"), "{text}");
    let (err, text) = h
        .call(
            &owner,
            "android_mfa",
            json!({"action": "read_codes", "app": "microsoft", "password": "hunter2"}),
        )
        .await;
    assert!(err && text.contains("Invalid arguments"), "{text}");
    assert_eq!(commands(&h).len(), before, "a refused call touches nothing");

    // The prompt answered: the app's codes are read, with their account.
    h.mock.state.lock().unwrap().phone_prompt = false;
    let (err, text) = h
        .call(
            &owner,
            "android_mfa",
            json!({"action": "read_codes", "app": "microsoft"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains("1 code(s) in com.azure.authenticator"),
        "{text}"
    );
    assert!(text.contains("- 123456 (nez@example.com)"), "{text}");
}

#[tokio::test]
async fn the_phone_tools_show_their_own_schemas() {
    let h = start().await;
    let owner = h.issue("claude", "read,computer");
    let r = h.rpc(&owner, "tools/list", json!({})).await;
    let tools = r["tools"].as_array().unwrap();
    for name in PHONE_TOOLS {
        let t = tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(t["inputSchema"]["type"], "object", "{name}");
        assert_eq!(t["inputSchema"]["additionalProperties"], false, "{name}");
        assert!(t["description"].as_str().unwrap().len() > 40, "{name}");
    }

    // `android_act` shows the model every action kind and the one field it needs.
    let act = tools.iter().find(|t| t["name"] == "android_act").unwrap();
    assert_eq!(act["inputSchema"]["required"], json!(["actions"]));
    let raw_item = &act["inputSchema"]["properties"]["actions"]["items"];
    let item = raw_item
        .get("$ref")
        .and_then(|r| r.as_str())
        .and_then(|r| r.strip_prefix("#/$defs/"))
        .map(|k| &act["inputSchema"]["$defs"][k])
        .unwrap_or(raw_item);
    assert_eq!(item["additionalProperties"], false);
    assert_eq!(item["required"], json!(["type"]));
    let raw_type = &item["properties"]["type"];
    let kinds = raw_type
        .get("$ref")
        .and_then(|r| r.as_str())
        .and_then(|r| r.strip_prefix("#/$defs/"))
        .map(|k| act["inputSchema"]["$defs"][k].to_string())
        .unwrap_or_else(|| raw_type.to_string());
    for k in [
        "tap_text",
        "tap_id",
        "tap_desc",
        "tap_xy",
        "type_text",
        "key",
        "swipe",
        "wait_text",
        "launch_app",
        "stop_app",
        "list_apps",
    ] {
        assert!(kinds.contains(k), "{k} is not an action: {kinds}");
    }

    // There is no field for a secret, so none can be passed.
    let mfa = tools.iter().find(|t| t["name"] == "android_mfa").unwrap();
    assert!(mfa["inputSchema"]["properties"].get("password").is_none());
    assert!(mfa["inputSchema"]["properties"].get("seed").is_none());
}

#[tokio::test]
async fn the_phone_tools_need_the_computer_scope() {
    let h = start().await;
    let full = h.issue("grok", "read,chat,write");
    let names = h.tool_names(&full).await;
    assert!(
        !names.iter().any(|n| PHONE_TOOLS.contains(&n.as_str())),
        "{names:?}"
    );
    for t in PHONE_TOOLS {
        let (err, text) = h.call(&full, t, json!({})).await;
        assert!(err, "{t}");
        assert!(text.contains("`computer` scope"), "{text}");
    }
    assert!(h.mock.requests("/v1/computer/call").is_empty());
}

#[tokio::test]
async fn multi_screen_act_dumps_fresh_tree_after_mutation() {
    let h = start().await;
    let owner = h.issue("claude", "read,computer");
    // Action 1 taps "Yes" (dismissing the prompt to the code list); Action 2
    // targets "nez@example.com", which only exists on the NEW screen.
    let (err, text) = h
        .call(
            &owner,
            "android_act",
            json!({"actions": [
                {"type": "tap_text", "text": "Yes"},
                {"type": "tap_text", "text": "nez@example.com"}
            ], "return_tree": false}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("1. tapped \"Yes\" at (300,1170)"), "{text}");
    assert!(
        text.contains("2. tapped \"nez@example.com\" at (540,250)"),
        "{text}"
    );
    let sent = commands(&h);
    let dumps = sent
        .iter()
        .filter(|c| c.contains("@@LUCINA_DUMP@@"))
        .count();
    assert_eq!(dumps, 2, "must re-dump before resolving action 2: {sent:?}");
}

#[tokio::test]
async fn mfa_refuses_wrong_foreground_and_swipes_on_screen() {
    let h = start().await;
    let owner = h.issue("claude", "read,computer");

    // Wrong foreground app: refuse both approve_microsoft and read_codes without typing.
    h.mock.state.lock().unwrap().phone_foreground = Some("com.whatsapp/.HomeActivity".to_owned());
    let (err, text) = h
        .call(
            &owner,
            "android_mfa",
            json!({"action": "approve_microsoft", "code": "42"}),
        )
        .await;
    assert!(err && text.contains("com.whatsapp/.HomeActivity"), "{text}");
    let (err, text) = h
        .call(
            &owner,
            "android_mfa",
            json!({"action": "read_codes", "app": "microsoft"}),
        )
        .await;
    assert!(err && text.contains("com.whatsapp/.HomeActivity"), "{text}");
    assert!(
        commands(&h)
            .iter()
            .all(|c| !device_view(c).contains("input text")),
        "must never type into another app"
    );

    // Pull-to-refresh swipe coordinates stay strictly inside the 1080x1920 screen (never 2048).
    {
        let mut st = h.mock.state.lock().unwrap();
        st.phone_foreground = None;
        st.phone_prompt = false;
        st.phone_refresh_opens_prompt = true;
    }
    let (err, text) = h
        .call(
            &owner,
            "android_mfa",
            json!({"action": "approve_microsoft", "code": "42"}),
        )
        .await;
    assert!(!err, "{text}");
    let swipe = commands(&h)
        .into_iter()
        .find(|c| c.contains("input swipe"))
        .expect("pull-to-refresh swipe");
    let view = device_view(&swipe);
    assert!(!view.contains("2048"), "off-screen swipe: {view}");
    assert!(
        view.contains("input swipe 520 "),
        "expected x=520 from 1040px bounds: {view}"
    );
}
