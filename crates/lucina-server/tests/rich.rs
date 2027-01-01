//! Lucina message format v1 (`LUCINA_RICH_REPLIES=true`) through `/chat`,
//! against the fake DeepSeek: the owner's 2026-10-22 "inventario" text wall
//! now arrives as at most 3 bubbles plus widgets and buttons.

mod common;

use common::{harness, script, TOKEN};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const QUESTION: &str = "Mi serve SOLO un inventario fattuale e breve di ciò che la tua app/backend supporta ORA. Distingui presente da ipotesi.";

fn wall() -> String {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/inventario-reply-2026-10-22.txt"
    ))
    .unwrap()
}

fn deepseek_json() -> String {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/inventario-rich-v1.json"
    ))
    .unwrap()
}

fn rules(rich: Option<&str>) -> lucina_server::fake::Script {
    let mut rules = vec![
        json!({"kind": "intent", "content": "{\"intent\":\"chat\",\"confidence\":0.95,\"reply_mode\":\"chat\",\"needs_tools\":false}"}),
        json!({"kind": "reply", "content": wall()}),
    ];
    if let Some(r) = rich {
        rules.push(json!({"kind": "rich", "content": r}));
    }
    script(json!({ "rules": rules }))
}

#[tokio::test]
async fn the_inventario_reply_is_bubbles_widgets_and_buttons() {
    let h = harness(rules(Some(&deepseek_json())), |c| c.rich_replies = true).await;
    let (s, b) = h
        .post(
            "/chat",
            json!({"message": QUESTION, "clientMessageId": "inv-1"}),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let d = &b["data"];
    assert_eq!(d["format"], "v1");
    assert_eq!(d["lang"], "en");
    let bubbles = d["bubbles"].as_array().unwrap();
    assert!((1..=3).contains(&bubbles.len()), "{bubbles:?}");
    assert!(!d["blocks"].as_array().unwrap().is_empty());
    let actions: Vec<&str> = d["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions[0], "hint-reminder",
        "the 💡 footer became a button: {actions:?}"
    );
    let reply = d["reply"].as_str().unwrap();
    assert!(!reply.contains("Posso anche"), "{reply}");
    assert!(reply.contains("↪︎ reply:"), "{reply}");
    // DeepSeek was asked in JSON output mode, with the v1 schema.
    let reqs = h.fake.requests();
    let composer = reqs
        .iter()
        .find(|r| lucina_server::fake::kind_of(r) == "rich")
        .expect("a composer call");
    assert_eq!(composer["response_format"], json!({"type": "json_object"}));
    // The timeline stores the plain fallback plus the validated parts.
    let lines = h.timeline_lines();
    let item = lines.iter().find(|l| l["id"] == d["lucinaItemId"]).unwrap();
    assert_eq!(item["text"], d["reply"]);
    assert_eq!(item["meta"]["format"], "v1");
    assert_eq!(item["meta"]["bubbles"], d["bubbles"]);
    assert_eq!(item["meta"]["actions"], d["actions"]);
}

#[tokio::test]
async fn invalid_composer_json_falls_back_to_split_bubbles() {
    let h = harness(rules(Some("this is not json")), |c| c.rich_replies = true).await;
    let (_, b) = h.post("/chat", json!({"message": QUESTION})).await;
    let d = &b["data"];
    assert_eq!(d["format"], "v1");
    assert!(d["bubbles"].as_array().unwrap().len() <= 3);
    assert!(
        d["blocks"].as_array().unwrap().len() >= 3,
        "{}",
        d["blocks"]
    );
    let composer_calls = h
        .fake
        .requests()
        .iter()
        .filter(|r| lucina_server::fake::kind_of(r) == "rich")
        .count();
    assert_eq!(composer_calls, 2, "one retry, then the fallback");
}

#[tokio::test]
async fn off_by_default_the_reply_is_unchanged() {
    let h = harness(rules(None), |_| {}).await;
    let (_, b) = h.post("/chat", json!({"message": QUESTION})).await;
    let d = &b["data"];
    assert_eq!(d.get("format"), None);
    assert!(d["reply"].as_str().unwrap().contains("**Canali**"));
    assert!(h
        .fake
        .requests()
        .iter()
        .all(|r| r.get("response_format").is_none()));
    let system = h
        .fake
        .requests()
        .iter()
        .find(|r| lucina_server::fake::kind_of(r) == "reply")
        .map(|r| r["messages"][0]["content"].as_str().unwrap().to_owned())
        .unwrap();
    assert!(!system.contains("How you talk (every channel)"));
}

#[tokio::test]
async fn style_rules_reach_the_prompts_when_on() {
    let h = harness(rules(Some(&deepseek_json())), |c| c.rich_replies = true).await;
    let _ = h.post("/chat", json!({"message": QUESTION})).await;
    let reply_req = h
        .fake
        .requests()
        .into_iter()
        .find(|r| lucina_server::fake::kind_of(r) == "reply")
        .unwrap();
    let system = reply_req["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("How you talk (every channel)"), "{system}");
}

/// The composer's answer, `delayMs` after the plain bubbles were already delivered (TC-C068 §1).
fn slow_composer(delay_ms: u64) -> lucina_server::fake::Script {
    script(json!({ "rules": [
        {"kind": "intent", "content": "{\"intent\":\"chat\",\"confidence\":0.95,\"reply_mode\":\"chat\",\"needs_tools\":false}"},
        {"kind": "reply", "content": wall()},
        {"kind": "rich", "content": deepseek_json(), "delayMs": delay_ms},
    ] }))
}

/// A block list as a client tells its widgets apart: type and title. The whole JSON of a block is not the
/// comparison — an unchecked item arrives without the `done: false` the composer wrote.
fn shape(blocks: &Value) -> Vec<(String, String)> {
    blocks
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            (
                b["type"].as_str().unwrap_or_default().to_owned(),
                b["title"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_composer_that_answers_late_replaces_that_one_item() {
    const DELAY_MS: u64 = 4_000;
    let composed: Value = serde_json::from_str(&deepseek_json()).unwrap();
    let first = composed["bubbles"][0].clone();
    let h = harness(slow_composer(DELAY_MS), |c| {
        c.rich_replies = true;
        c.rich_fast_reply = Duration::from_millis(50);
    })
    .await;
    let asked = Instant::now();
    let (s, b) = h
        .post(
            "/chat",
            json!({"message": QUESTION, "clientMessageId": "late-1"}),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert!(
        asked.elapsed() < Duration::from_millis(DELAY_MS),
        "the reply was held {} for a composer that had not answered",
        asked.elapsed().as_secs_f32()
    );
    let d = &b["data"];
    assert_eq!(d["format"], "v1");
    let id = d["lucinaItemId"].as_str().unwrap().to_owned();
    assert_ne!(
        d["bubbles"][0], first,
        "he was answered with the composed bubbles of a composer that had not answered"
    );
    let before = h.timeline_lines();
    assert_eq!(
        before.iter().filter(|l| l["id"] == id).count(),
        1,
        "the plain reply is one item"
    );
    assert_eq!(
        before.iter().filter(|l| l["role"] == "lucina").count(),
        1,
        "one reply of his question: {before:?}"
    );

    // The answer arrives where he is already reading: the same item, rewritten.
    let until = Instant::now() + Duration::from_secs(30);
    let item = loop {
        let lines = h.timeline_lines();
        let found = lines
            .iter()
            .find(|l| l["id"] == id && l["meta"]["bubbles"].get(0) == Some(&first))
            .cloned();
        if let Some(item) = found {
            break item;
        }
        assert!(
            Instant::now() < until,
            "the composer's answer never reached the item {id}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(item["meta"]["bubbles"], composed["bubbles"]);
    assert_eq!(shape(&item["meta"]["blocks"]), shape(&composed["blocks"]));
    let action_ids: Vec<&str> = item["meta"]["actions"]
        .as_array()
        .expect("late rewrite must preserve actions")
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    assert_eq!(
        action_ids,
        vec!["hint-reminder", "next"],
        "late rewrite must keep preset actions ahead of composer actions: {}",
        item["meta"]["actions"]
    );
    assert_ne!(
        item["text"],
        json!(d["reply"].as_str().unwrap()),
        "the item still says what the plain bubbles said: it was never replaced"
    );
    let after = h.timeline_lines();
    assert_eq!(
        after.len(),
        before.len(),
        "the late answer appended a timeline line of its own"
    );
    assert_eq!(
        after.iter().filter(|l| l["id"] == id).count(),
        1,
        "the item he was answered with is the one that was rewritten"
    );
    assert_eq!(
        after.iter().filter(|l| l["role"] == "lucina").count(),
        1,
        "a reply is shown once: {after:?}"
    );
    // DeepSeek was asked once for the composition, however late it answered.
    assert_eq!(
        h.fake
            .requests()
            .iter()
            .filter(|r| lucina_server::fake::kind_of(r) == "rich")
            .count(),
        1,
        "the composer was asked twice for one reply"
    );
}

/// Extract `(id, data)` pairs for `event: item` frames in an SSE buffer.
fn sse_items(buf: &str) -> Vec<(String, Value)> {
    buf.split("\n\n")
        .filter_map(|frame| {
            let mut is_item = false;
            let mut id = None;
            let mut data = None;
            for line in frame.lines() {
                if line == "event: item" {
                    is_item = true;
                } else if let Some(rest) = line.strip_prefix("id: ") {
                    id = Some(rest.to_owned());
                } else if let Some(rest) = line.strip_prefix("data: ") {
                    data = serde_json::from_str::<Value>(rest).ok();
                }
            }
            if is_item {
                Some((id?, data?))
            } else {
                None
            }
        })
        .collect()
}

/// TC-C068 round 2 §1: on the real `/timeline/stream`, a plain reply followed by its late rewrite
/// arrives twice under the same id and in order (plain then composed), never a third time; an
/// unchanged edit stays dropped; a client that reconnects gets the newest form once.
#[tokio::test]
async fn a_rewritten_item_reaches_an_open_stream_twice_in_order_and_never_a_third_time() {
    const DELAY_MS: u64 = 1_500;
    let composed: Value = serde_json::from_str(&deepseek_json()).unwrap();
    let first = composed["bubbles"][0].clone();
    let h = harness(slow_composer(DELAY_MS), |c| {
        c.rich_replies = true;
        c.rich_fast_reply = Duration::from_millis(50);
    })
    .await;

    // Open the real event stream before the turn begins.
    let resp = h
        .http
        .get(h.url("/timeline/stream"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let mut stream = resp.bytes_stream();
    let mut buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !buf.contains(": connected") && tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(200), stream.next()).await
        {
            buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(buf.contains(": connected"), "{buf}");

    let (s, b) = h
        .post(
            "/chat",
            json!({"message": QUESTION, "clientMessageId": "late-sse-1"}),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let d = &b["data"];
    let user_id = d["userItemId"].as_str().unwrap().to_owned();
    let id = d["lucinaItemId"].as_str().unwrap().to_owned();

    // Wait for both forms (plain delivery, then composed rewrite) on the open stream.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while sse_items(&buf).iter().filter(|(eid, _)| eid == &id).count() < 2
        && tokio::time::Instant::now() < deadline
    {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(200), stream.next()).await
        {
            buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }

    // Trigger an unchanged edit (returns true without changing the line) and wait past two follow ticks:
    // neither may produce a third event for `id`.
    let _ = h.state.timeline.edit(&id, |_| true).unwrap();
    let quiet = tokio::time::Instant::now() + Duration::from_millis(2_400);
    while tokio::time::Instant::now() < quiet {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(200), stream.next()).await
        {
            buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }

    let got: Vec<Value> = sse_items(&buf)
        .into_iter()
        .filter(|(eid, _)| eid == &id)
        .map(|(_, data)| data)
        .collect();
    assert_eq!(
        got.len(),
        2,
        "expected delivered + rewritten (no third time): {got:?}"
    );
    assert_eq!(got[0]["id"], id);
    assert_eq!(got[1]["id"], id);
    assert_eq!(
        got[0]["meta"]["bubbles"], d["bubbles"],
        "first event must be the delivered plain bubbles"
    );
    assert_ne!(got[0]["meta"]["bubbles"][0], first);
    assert_eq!(
        got[1]["meta"]["bubbles"], composed["bubbles"],
        "second event must be the composed rewrite"
    );

    // Reconnecting from the user item replays the newest form of the reply once.
    drop(stream);
    let resp = h
        .http
        .get(h.url("/timeline/stream"))
        .bearer_auth(TOKEN)
        .header("last-event-id", &user_id)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let mut stream = resp.bytes_stream();
    let mut rbuf = String::new();
    let until = tokio::time::Instant::now() + Duration::from_millis(2_400);
    while tokio::time::Instant::now() < until {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(200), stream.next()).await
        {
            rbuf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    let replayed: Vec<Value> = sse_items(&rbuf)
        .into_iter()
        .filter(|(eid, _)| eid == &id)
        .map(|(_, data)| data)
        .collect();
    assert_eq!(
        replayed.len(),
        1,
        "reconnect must deliver the newest form once: {replayed:?}"
    );
    assert_eq!(replayed[0]["meta"]["bubbles"], composed["bubbles"]);
}
