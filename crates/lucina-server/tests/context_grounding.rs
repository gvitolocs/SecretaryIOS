//! Cross-channel grounding in context: the owner's active parcels and what Lucina already told him,
//! rendered into the turn context (LS-C042 item 2). The blocks are built straight off an `AppState`
//! with a live parcel store and timeline, no chat turn and no model.

mod common;

use chrono::{TimeZone, Utc};
use common::{harness, script};
use lucina_parcels::{Stage, Status};
use lucina_server::context::{parcels_block, recent_notifications_block};
use lucina_server::Config;
use lucina_store::timeline::{Meta, NewItem};
use serde_json::json;

async fn harness_parcels() -> common::H {
    harness(script(json!({"rules": []})), |c: &mut Config| {
        c.parcels.enabled = true
    })
    .await
}

fn status(stage: Stage, text: &str, last_update: &str) -> Status {
    Status {
        carrier: "poste-italiane".into(),
        stage,
        text: Some(text.into()),
        last_update: Some(last_update.into()),
        expected_delivery: None,
        location: Some("Milano".into()),
        destination_country: None,
        events: Vec::new(),
    }
}

#[tokio::test]
async fn parcels_block_lists_active_parcels_with_cadence() {
    let h = harness_parcels().await;
    let svc = h.state.tool_env.parcels.clone().unwrap();
    let now = Utc::now();

    // One label, one number only; a delivered parcel is not "active" and must not show.
    let moving = svc
        .store
        .add("3UW1S8IAAKA23", Some("poste-italiane"), Some("Headphones"), now)
        .parcel;
    svc.store.update(&moving.id, |p| {
        p.status = Some(status(
            Stage::InTransit,
            "Arrived at the sorting centre",
            "2026-09-28T08:00:00Z",
        ))
    });
    let fresh = svc
        .store
        .add("JJ000000000DK", None, Some("Second"), now)
        .parcel;
    svc.store.update(&fresh.id, |p| {
        p.status = Some(status(Stage::OutForDelivery, "", &now.to_rfc3339()));
    });
    let done = svc
        .store
        .add("DELIVERED1", None, None, now)
        .parcel;
    svc.store.update(&done.id, |p| {
        p.state = lucina_parcels::ParcelState::Delivered
    });
    // No status yet: an empty lookup, kept for the daily check.
    let blank = svc.store.add("BLANK123", None, None, now).parcel;

    let block = parcels_block(&h.state, now);
    assert!(
        block.starts_with("ACTIVE PARCELS you are tracking for him (live state now):"),
        "{block}"
    );
    assert!(
        block.contains(&format!(
            "- [{}] Headphones (3UW1S8IAAKA23): Arrived at the sorting centre (cadence: daily)",
            moving.id
        )),
        "{block}"
    );
    assert!(
        block.contains(&format!(
            "- [{}] Second (JJ000000000DK): out for delivery (cadence: hourly)",
            fresh.id
        )),
        "an empty status text falls back to the stage: {block}"
    );
    assert!(
        block.contains(&format!(
            "- [{}] BLANK123 (BLANK123): no status yet (cadence: daily)",
            blank.id
        )),
        "{block}"
    );
    assert!(!block.contains("DELIVERED1"), "a delivered parcel is not active");
    assert!(block.contains("parcel(action=\"remove\")"), "{block}");
}

#[tokio::test]
async fn an_empty_or_off_tracker_gives_no_parcel_block() {
    // Enabled but nothing tracked.
    let h = harness_parcels().await;
    assert_eq!(parcels_block(&h.state, Utc::now()), "");
    // Off entirely: no service at all.
    let off = harness(script(json!({"rules": []})), |c: &mut Config| {
        c.parcels.enabled = false
    })
    .await;
    assert!(off.state.tool_env.parcels.is_none());
    assert_eq!(parcels_block(&off.state, Utc::now()), "");
}

#[tokio::test]
async fn recent_notifications_shows_only_her_own_kind_and_day() {
    let h = harness_parcels().await;
    let tl = h.state.timeline.clone();
    let now = Utc::now();
    let at = |secs: i64| {
        Utc.timestamp_opt(now.timestamp() - secs, 0)
            .unwrap()
            .to_rfc3339()
    };
    let tell = |kind: &str, role: &str, text: &str, ts: String| {
        tl.record(NewItem {
            channel: "web".into(),
            role: role.into(),
            text: text.into(),
            ts: Some(ts),
            meta: Some(Meta::kind(kind)),
            ..Default::default()
        })
    };

    tell(
        "parcel_update",
        "lucina",
        "Headphones arrived at the sorting centre.",
        at(2 * 3600),
    );
    let long = "x".repeat(300);
    tell("proactive", "lucina", &long, at(3600));
    // Excluded: a user turn, a chat kind, and a message older than a day.
    tell("parcel_update", "user", "did you tell me about the parcel?", at(1800));
    tell("chat", "lucina", "an ordinary reply, not a proactive notice", at(900));
    tell(
        "morning_brief",
        "lucina",
        "a brief from yesterday",
        at(30 * 3600),
    );

    let block = recent_notifications_block(&h.state, now);
    assert!(
        block.starts_with("WHAT YOU ALREADY TOLD HIM in the last 24 h"),
        "{block}"
    );
    assert!(
        block.contains("[parcel_update]: Headphones arrived"),
        "{block}"
    );
    assert!(
        block.contains(&format!("[proactive]: {}\u{2026}", "x".repeat(220))),
        "clipped to 220 chars + an ellipsis: {block}"
    );
    assert!(!block.contains("ordinary reply"), "chat kind excluded");
    assert!(
        !block.contains("did you tell me"),
        "a user turn is not one of hers"
    );
    assert!(!block.contains("brief from yesterday"), "older than a day");
    // Newest first: the proactive (1 h ago) precedes the parcel update (2 h ago).
    let proactive_at = block.find("[proactive]").unwrap();
    let parcel_at = block.find("[parcel_update]").unwrap();
    assert!(proactive_at < parcel_at, "{block}");
}

#[tokio::test]
async fn no_recent_notifications_is_an_empty_block() {
    let h = harness_parcels().await;
    h.state.timeline.record(NewItem {
        channel: "web".into(),
        role: "lucina".into(),
        text: "just a normal reply".into(),
        meta: Some(Meta::kind("chat")),
        ..Default::default()
    });
    assert_eq!(recent_notifications_block(&h.state, Utc::now()), "");
}
