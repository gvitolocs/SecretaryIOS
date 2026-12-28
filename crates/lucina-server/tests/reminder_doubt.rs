//! TC-C044 (F4, F1d): the Jev escape hatch `doubts` opens on a reminder rule, and the ask a reminder
//! keeps when its time cannot be read.
//!
//! `DOUBTFUL_RULES` is read in exactly one place, `doubts`, which is called in exactly one place,
//! `context::classify`, on the tier-0 branch and only with `LUCINA_JEV_FIRST` off — so `JEV_FIRST=1`
//! (`tests/unsure_plan.rs:50`), which is the only other test with a real Jev, never reaches it. This
//! file has its own binary because `lucina_jev::shared()` reads its settings from the environment
//! once. A turn is read by the model calls it makes — a `plan` call is the planner, no call at all is
//! the rule acting on its own — and by what lands in the reminders file.

mod common;

use common::{harness, script, H};
use serde_json::{json, Value};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// A reminder request by its leading clock time, which this change leaves a request: the question
/// mark on it names no report.
const DOUBTED: &str = "alle 09:00 chiamare il dentista?";
const UNDOUBTED: &str = "alle 10:00 chiamare il dentista?";
/// The study's consult turn: a clock time inside a question, with a report word on it.
const CONSULT: &str = "is that the post you shared on iOS at 13:51 today?";
/// A reminder that names itself and carries a time she cannot read.
const UNRESOLVED: &str = "ricordami alle 90:00 di pagare la bolletta?";

/// Jev, answering per turn: the `(intent, confidence)` this file names for the message in the
/// request, and an unsure `unknown` for anything else.
struct Jev;

impl Respond for Jev {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or_default();
        let text = body["state"]["message"].as_str().unwrap_or("");
        let (intent, p) = [
            (DOUBTED, "chat", 0.7),
            (UNDOUBTED, "chat", 0.55),
            (CONSULT, "chat", 0.7),
            (UNRESOLVED, "schedule_reminder", 0.55),
        ]
        .iter()
        .find(|(m, _, _)| text.contains(m))
        .map_or(("unknown", 0.3), |(_, i, p)| (*i, *p));
        let other = if intent == "chat" {
            "schedule_reminder"
        } else {
            "chat"
        };
        ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.14.0",
            "usage": {"input_tokens": 100, "output_tokens": 10},
            "answers": {
                "intent": {"type": "choice", "choice": intent, "confidence": p,
                           "probabilities": {intent: p, other: 1.0 - p}},
                "scope": {"type": "choice", "choice": "all", "confidence": 0.9,
                          "probabilities": {"all": 0.9, "today": 0.1}},
                "needs_memory": {"type": "noul", "noul": 0.1},
                "needs_tools": {"type": "noul", "noul": 0.1},
            }
        }))
    }
}

/// The model calls a turn made, from request number `from` on.
fn kinds(h: &H, from: usize) -> Vec<&'static str> {
    h.fake
        .requests()
        .iter()
        .skip(from)
        .map(lucina_server::fake::kind_of)
        .collect()
}

fn count(ks: &[&'static str], kind: &str) -> usize {
    ks.iter().filter(|k| **k == kind).count()
}

fn reminders(h: &H) -> Vec<Value> {
    let s = std::fs::read_to_string(&h.state.cfg.reminders_path).unwrap_or_default();
    serde_json::from_str::<Value>(&s)
        .ok()
        .and_then(|v| v["reminders"].as_array().cloned())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_doubted_reminder_rule_goes_to_the_planner_and_a_consult_turn_schedules_nothing() {
    let jev = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(Jev)
        .mount(&jev)
        .await;
    std::env::set_var("JEV_API_KEY", "test-key");
    std::env::set_var("LUCINA_JEV", "on");
    std::env::set_var("LUCINA_JEV_URL", format!("{}/v1/systemone", jev.uri()));
    // The branch `doubts` is in: with Jev first on, a rule is never reached.
    std::env::set_var("LUCINA_JEV_FIRST", "off");
    assert!(
        lucina_jev::shared().available(),
        "the stub Jev is not in use"
    );

    let h = harness(
        script(json!({"rules": [
            {"kind": "plan", "contains": DOUBTED,
             "content": "{\"action\":\"reply\",\"text\":\"It is the 09:00 call to the dentist.\"}"},
            {"kind": "plan", "contains": UNDOUBTED,
             "content": "{\"action\":\"reply\",\"text\":\"It is the 10:00 call to the dentist.\"}"},
            {"kind": "plan", "contains": CONSULT,
             "content": "{\"action\":\"reply\",\"text\":\"Yes, that is the post I shared this morning.\"}"},
            {"kind": "plan", "contains": UNRESOLVED,
             "content": "{\"action\":\"reply\",\"text\":\"The bill is on the kitchen table.\"}"},
            {"kind": "intent",
             "content": "{\"intent\":\"chat\",\"confidence\":0.8,\"reply_mode\":\"chat\"}"},
            {"kind": "reply", "content": "Yes, that is the post I shared this morning."}
        ]})),
        |_| {},
    )
    .await;

    // 1. Jev reads the turn as chat from the doubt bar up: the rule that only guessed at a time loses
    //    its shortcut, and the planner is asked.
    let n = h.fake.requests().len();
    let d = h.chat(DOUBTED).await;
    let ks = kinds(&h, n);
    assert_eq!(
        count(&ks, "plan"),
        1,
        "the doubted rule never reached the planner: {ks:?} {d}"
    );
    assert_eq!(
        count(&ks, "reply"),
        0,
        "the turn was answered as plain chat: {ks:?}"
    );
    //    It still schedules: `plan_response`'s guard — the single predicate F2 left it with — turns a
    //    `reply` plan for a reminder request back into the reminder, with the whole message as its
    //    date. The route is what this case pins, not the outcome.
    assert_eq!(
        reminders(&h).len(),
        1,
        "the planned turn scheduled nothing: {d} {ks:?}"
    );

    // 2. The same words under the bar: no second opinion, so the rule runs on its own and the turn
    //    never asks the model.
    let n = h.fake.requests().len();
    let d = h.chat(UNDOUBTED).await;
    let ks = kinds(&h, n);
    assert_eq!(
        count(&ks, "plan"),
        0,
        "the undoubted rule was sent to the planner: {ks:?} {d}"
    );
    assert_eq!(
        reminders(&h).len(),
        2,
        "the rule did not schedule on its own: {d} {ks:?}"
    );

    // 3. The consult string, which the demotion takes out of the rule altogether: it is answered, and
    //    nothing is scheduled.
    let n = h.fake.requests().len();
    let d = h.chat(CONSULT).await;
    let ks = kinds(&h, n);
    assert_eq!(
        reminders(&h).len(),
        2,
        "the consult turn scheduled a reminder: {d} {ks:?}"
    );
    assert!(
        d["reply"]
            .as_str()
            .unwrap_or("")
            .contains("the post I shared this morning"),
        "the consult turn did not answer the question: {d} {ks:?}"
    );

    // 4. A reminder that names itself with an unreadable time keeps the recoverable ask, question mark
    //    and all: what and when, not an answer about bills, and nothing scheduled.
    let n = h.fake.requests().len();
    let d = h.chat(UNRESOLVED).await;
    let ks = kinds(&h, n);
    assert_eq!(
        count(&ks, "plan"),
        1,
        "the tier-0 plan asked for no second pass: {ks:?} {d}"
    );
    assert_eq!(
        reminders(&h).len(),
        2,
        "an unreadable time scheduled a reminder: {d} {ks:?}"
    );
    assert!(
        d["reply"]
            .as_str()
            .unwrap_or("")
            .starts_with("When is that?"),
        "the unresolved reminder did not ask for what is missing: {d} {ks:?}"
    );
}
