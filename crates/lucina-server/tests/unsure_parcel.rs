//! LS-C042, item 3: an owner turn Jev could not place that still asks for a parcel change runs the
//! real tool loop, is grounded in the live tracked set, and acts on it — rather than the old
//! tool-less plan that could only describe the parcel. `chat::unsure_tools_finish` is the divert;
//! `context::parcels_block` / `recent_notifications_block` are the grounding; the `parcel` tool's
//! `remove` is the mutation. The same turns prove the ground-truth rule rides in the system prompt,
//! so a parcel she never touched is never reported gone. And the divert is narrow: a plain listing, or
//! a turn whose carrier cannot be reached at all, keeps the planner it always had.

mod common;

use chrono::{DateTime, Utc};
use common::{harness, script, H};
use lucina_server::fake::kind_of;
use lucina_server::Config;
use lucina_store::timeline::{Meta, NewItem};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

const NUMBER: &str = "3UW1S8IAAKA23";
const LABEL: &str = "Red shoes";

/// Detects no tracking number in anything: so a parcel turn never takes the deterministic add, and
/// the decision to leave the fast path is the reference check, not the scraper being down.
struct DetectNothing;

impl Respond for DetectNothing {
    fn respond(&self, _req: &wiremock::Request) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "trackingNumber": null, "source": "none", "carrier": null,
            "confidence": "none", "candidates": [], "preferred": []
        }))
    }
}

async fn scraper_stub() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/detect"))
        .respond_with(DetectNothing)
        .mount(&server)
        .await;
    server
}

/// Jev unsure of everything: an owner turn falls to the tool loop through `is_unsure_plan`.
fn unsure_script(final_reply: &str) -> lucina_server::fake::Script {
    script(json!({"rules": [
        {"kind": "intent", "content": "{\"intent\":\"chat\",\"confidence\":0.5,\"reply_mode\":\"full_plan\",\"needs_tools\":false}"},
        {"kind": "agent", "once": true, "toolCalls": [
            {"name": "parcel", "arguments": {"action": "remove", "id": NUMBER}}
        ]},
        {"kind": "agent", "afterTool": true, "content": final_reply},
    ]}))
}

async fn harness_with_parcel(rules: lucina_server::fake::Script) -> (H, MockServer) {
    let scraper = scraper_stub().await;
    let url = scraper.uri();
    let h = harness(rules, move |c: &mut Config| {
        c.parcels.enabled = true;
        c.parcels.scraper_url = url;
    })
    .await;
    let svc = h.state.tool_env.parcels.clone().expect("the tracker is on");
    let id = svc
        .store
        .add(NUMBER, None, Some(LABEL), Utc::now())
        .parcel
        .id;
    // Fresh, so the fast listing never reaches for the network either.
    svc.store.update(&id, |p| p.last_checked = Some(Utc::now()));
    (h, scraper)
}

/// Nothing in tier 0 may take the sentence, so the turn is the classifier's alone (and, with no JEV,
/// the scripted `intent` answer is what classifies it).
fn tier0_leaves_it_alone(message: &str) {
    assert!(
        lucina_intent::tier0::classify_tier0(
            message,
            "",
            &lucina_intent::heuristics::Settings::default()
        )
        .is_none(),
        "a tier-0 rule takes {message:?}, so the classifier never runs"
    );
}

fn stored(h: &H) -> Vec<lucina_parcels::Parcel> {
    h.state
        .tool_env
        .parcels
        .as_ref()
        .map(|s| s.store.list())
        .unwrap_or_default()
}

/// All the text the model was shown for the agent requests of this turn (system + user blocks).
fn agent_prompt(h: &H) -> String {
    h.fake
        .requests()
        .iter()
        .filter(|r| kind_of(r) == "agent")
        .flat_map(|r| {
            r["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["content"].as_str().map(str::to_owned))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn kinds(h: &H) -> Vec<&'static str> {
    h.fake.requests().iter().map(kind_of).collect()
}

#[tokio::test]
async fn an_unsure_owner_turn_acts_on_a_parcel_it_was_asked_to_stop() {
    tier0_leaves_it_alone("Stop updating me on that shipping");
    let (h, _scraper) =
        harness_with_parcel(unsure_script("Done — I stopped following them.")).await;
    assert_eq!(stored(&h).len(), 1, "one parcel is tracked before the turn");

    let d = h.chat("Stop updating me on that shipping").await;
    assert!(
        d["reply"]
            .as_str()
            .unwrap_or("")
            .contains("stopped following"),
        "the loop's answer never reached him: {d}"
    );

    // The dead-end is gone: the turn went through the tool loop, not one tool-less plan.
    let ks = kinds(&h);
    assert!(
        ks.contains(&"agent"),
        "the unsure owner turn never ran the tool loop: {ks:?}"
    );
    assert!(
        !ks.contains(&"plan"),
        "the tool-less planner still answered the unsure owner turn: {ks:?}"
    );

    // Grounded in the live tracked set, and told the ground-truth rule.
    let prompt = agent_prompt(&h);
    assert!(
        prompt.contains("ACTIVE PARCELS you are tracking for him"),
        "the turn never saw the parcel she was asked about:\n{prompt}"
    );
    assert!(
        prompt.contains(LABEL) && prompt.contains(NUMBER),
        "the ACTIVE PARCELS block did not name the tracked parcel:\n{prompt}"
    );
    assert!(
        prompt.contains("Never claim you stopped, cancelled, removed"),
        "the ground-truth rule was not in the system prompt:\n{prompt}"
    );

    // And the mutation actually ran: the parcel is gone from the store.
    assert!(stored(&h).is_empty(), "the parcel was not actually removed");
}

#[tokio::test]
async fn a_recent_proactive_is_shown_so_she_does_not_repeat_it() {
    tier0_leaves_it_alone("Stop updating me on that shipping");
    let (h, _scraper) =
        harness_with_parcel(unsure_script("Done — I stopped following them.")).await;
    // Something she already told him about this parcel, an hour ago.
    let at: DateTime<Utc> = Utc::now() - chrono::Duration::hours(1);
    h.state.timeline.record(NewItem {
        channel: "ios".into(),
        role: "lucina".into(),
        text: "Your parcel Red shoes left the hub this morning.".into(),
        ts: Some(at.to_rfc3339()),
        meta: Some(Meta::kind("proactive")),
        ..Default::default()
    });

    h.chat("Stop updating me on that shipping").await;
    let prompt = agent_prompt(&h);
    assert!(
        prompt.contains("WHAT YOU ALREADY TOLD HIM in the last 24 h"),
        "the recent-notifications block was not in the turn:\n{prompt}"
    );
    assert!(
        prompt.contains("left the hub this morning"),
        "the notification he was already sent was not shown:\n{prompt}"
    );
    assert!(stored(&h).is_empty(), "the parcel was not removed");
}

#[tokio::test]
async fn a_parcel_track_turn_that_names_a_tracked_parcel_leaves_the_fast_path() {
    tier0_leaves_it_alone(&format!("remove my {LABEL} parcel"));
    // A turn Jev routed to `parcel_track` that names one of his tracked parcels is about THAT parcel
    // (a change), not a new number and not a plain listing — so `parcel_turn` declines it and the
    // parcel guard in `json_turn_planner` gives it the tool loop (its intent is not the unsure one).
    let (h, _scraper) = harness_with_parcel(script(json!({"rules": [
        {"kind": "intent", "content": "{\"intent\":\"parcel_track\",\"confidence\":0.8,\"reply_mode\":\"full_plan\",\"needs_tools\":true}"},
        {"kind": "agent", "once": true, "toolCalls": [
            {"name": "parcel", "arguments": {"action": "remove", "id": NUMBER}}
        ]},
        {"kind": "agent", "afterTool": true, "content": "Stopped following your Red shoes."},
    ]})))
    .await;

    let d = h.chat(&format!("remove my {LABEL} parcel")).await;
    let ks = kinds(&h);
    assert!(
        ks.contains(&"agent"),
        "a per-parcel ask never reached the tool loop: {ks:?} {d}"
    );
    assert!(
        !ks.contains(&"plan"),
        "the per-parcel ask ran the tool-less planner: {ks:?}"
    );
    assert!(
        stored(&h).is_empty(),
        "the named parcel was not removed: {d}"
    );
}

#[tokio::test]
async fn a_plain_listing_still_answers_without_the_loop() {
    tier0_leaves_it_alone("which parcels are you tracking?");
    // The decline is narrow: a general "which am I tracking?" names no particular parcel, so it is
    // still the fast `parcel_turn` listing — one model call at most (the classifier), no tool loop.
    let (h, _scraper) = harness_with_parcel(script(json!({"rules": [
        {"kind": "intent", "content": "{\"intent\":\"parcel_track\",\"confidence\":0.8,\"reply_mode\":\"full_plan\",\"needs_tools\":true}"},
        {"kind": "plan", "content": "{\"action\":\"reply\",\"text\":\"should not be reached\"}"},
    ]})))
    .await;

    let d = h.chat("which parcels are you tracking?").await;
    let ks = kinds(&h);
    assert!(
        !ks.contains(&"agent"),
        "a plain listing was sent to the tool loop: {ks:?}"
    );
    assert_eq!(d["action"], "parcel_track", "{d}");
    assert_eq!(stored(&h).len(), 1, "listing never removes");
}

#[tokio::test]
async fn an_unreachable_carrier_does_not_buy_the_loop() {
    tier0_leaves_it_alone(&format!("remove my {LABEL} parcel"));
    // The same sentence as above, with the tracker's scraper dead: what `parcel_turn` declined for that
    // reason alone is not a per-parcel ask, so the turn keeps the planner it always had rather than
    // starting a loop whose parcel tool would call the same unreachable carrier.
    let h = harness(
        script(json!({"rules": [
            {"kind": "intent", "content": "{\"intent\":\"parcel_track\",\"confidence\":0.8,\"reply_mode\":\"full_plan\",\"needs_tools\":true}"},
            {"kind": "plan", "content": "{\"action\":\"reply\",\"text\":\"I cannot reach the carrier right now.\"}"},
        ]})),
        |c: &mut Config| {
            c.parcels.enabled = true;
            // Nothing listens on this port: the detect call fails.
            c.parcels.scraper_url = "http://127.0.0.1:1".into();
        },
    )
    .await;
    let svc = h.state.tool_env.parcels.clone().expect("the tracker is on");
    svc.store.add(NUMBER, None, Some(LABEL), Utc::now());

    let d = h.chat(&format!("remove my {LABEL} parcel")).await;
    let ks = kinds(&h);
    assert!(
        !ks.contains(&"agent"),
        "a dead carrier sent the turn into the tool loop: {ks:?} {d}"
    );
    assert_eq!(
        d["reply"], "I cannot reach the carrier right now.",
        "the planner's own answer never reached him: {d}"
    );
    assert_eq!(stored(&h).len(), 1, "nothing was removed");
}
