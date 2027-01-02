//! End-to-end test for Antigravity's warning-prefixed quota line at the end of a normal turn
//! (TC-C108 / AGENT-25):
//! `⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.`

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use lucina_agentd::lane::LaneConfig;
use lucina_agentd::manager::{CreateRequest, Manager, Options, ACCOUNT_ID_LABEL};
use lucina_agentd::provider::Provider;
use lucina_agentd::providers::acp::quota_reply_error;
use lucina_agentd::providers::antigravity::{
    classify_error, parse_reset_time, AccountErrorKind, AntigravityConfig, AntigravityProvider,
    Clock, CONTINUATION_SENTENCE,
};
use lucina_agentd::store::Store;
use serde_json::{json, Value};

const FAKE_AGY: &str = env!("CARGO_BIN_EXE_lucina-fake-agy");
const WARNING_QUOTA_LINE: &str = "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.";

fn scratch_dir() -> tempfile::TempDir {
    let base = std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join("scratch/tmp"))
        })
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&base);
    tempfile::tempdir_in(base).expect("scratch tempdir")
}

fn fixed_clock(t: DateTime<Utc>) -> (Arc<Mutex<DateTime<Utc>>>, Clock) {
    let cell = Arc::new(Mutex::new(t));
    let clone = cell.clone();
    let clock: Clock = Arc::new(move || *clone.lock().unwrap());
    (cell, clock)
}

fn setup_profile(home: &Path, app_data_dir: &str, email: &str, behavior: Value) {
    let dir = home.join(".gemini").join(app_data_dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("antigravity-oauth-token"), b"FAKE-TEST-TOKEN\n").unwrap();
    std::fs::write(
        dir.join("cli.log"),
        format!("applyAuthResult: email={email}, authMethod=consumer\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("behavior.json"),
        serde_json::to_string_pretty(&behavior).unwrap(),
    )
    .unwrap();
}

fn write_manifest(home: &Path, active_id: &str, accounts: Value) {
    let path = home.join(".config/lucina-agentd/antigravity-accounts.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = json!({
        "activeId": active_id,
        "accounts": accounts,
    });
    std::fs::write(path, serde_json::to_string_pretty(&body).unwrap()).unwrap();
}

fn open_manager(state_dir: &Path, providers: Vec<Arc<dyn Provider>>, options: Options) -> Manager {
    Manager::open_with(
        Store::open(state_dir).unwrap(),
        providers,
        LaneConfig::default(),
        options,
    )
    .unwrap()
}

#[tokio::test]
async fn warning_prefixed_idle_quota_line_triggers_account_recovery() {
    let now = Utc.with_ymd_and_hms(2027, 1, 2, 14, 0, 0).unwrap();
    let expected_reset = now + chrono::Duration::seconds(5 * 60 + 48);
    assert_eq!(
        quota_reply_error(WARNING_QUOTA_LINE),
        Some(WARNING_QUOTA_LINE.to_string())
    );
    assert_eq!(
        parse_reset_time(WARNING_QUOTA_LINE, now),
        Some(expected_reset)
    );
    assert!(matches!(
        classify_error(WARNING_QUOTA_LINE, now),
        AccountErrorKind::OutOfQuota { until, .. } if until == expected_reset
    ));

    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        "a@example.com",
        json!({
            "log_email": "a@example.com",
            "quota_mode": "idle_message",
            "quota_message": format!("Checked the files first.\n{WARNING_QUOTA_LINE}"),
        }),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-b",
        "b@example.com",
        json!({"log_email": "b@example.com", "write_file": "recovered.txt"}),
    );
    write_manifest(
        &home,
        "acct-a",
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": true, "isDefault": false},
            {"id": "acct-b", "label": "Beta", "email": "b@example.com", "appDataDir": "antigravity-cli-acct-b", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );

    let (_, clock) = fixed_clock(now);
    let agy = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock,
    );
    let mgr = open_manager(&state, vec![agy.clone()], Options::default());

    let snap = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            cwd: work.display().to_string(),
            prompt: Some("Finish TC-C108 cleanly".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();

    let wait = serde_json::to_value(
        mgr.wait(&snap.id, Some(Duration::from_secs(15)), false)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(wait["status"], "idle", "{wait}");
    assert_eq!(
        wait["final"]["labels"][ACCOUNT_ID_LABEL], "acct-b",
        "must have recovered onto acct-b"
    );

    let marker = std::fs::read_to_string(work.join("recovered.txt")).unwrap();
    assert!(marker.contains("antigravity-cli-acct-b"), "{marker}");
    assert!(marker.contains("Finish TC-C108 cleanly"), "{marker}");
    assert!(marker.contains(CONTINUATION_SENTENCE), "{marker}");

    let view = agy.pool().list_view(true).unwrap();
    let alpha = view
        .accounts
        .iter()
        .find(|a| a.entry.id == "acct-a")
        .unwrap();
    let held = alpha.held.as_ref().expect("Alpha must be held");
    assert_eq!(
        DateTime::parse_from_rfc3339(&held.until)
            .unwrap()
            .with_timezone(&Utc),
        expected_reset
    );
    assert!(held.reason.contains("Individual quota reached"), "{held:?}");

    let (_, rows) = mgr.timeline(&snap.id, 0, 100).unwrap();
    let has_note = rows.iter().any(|r| {
        matches!(
            &r.item,
            lucina_agents::TimelineItem::Notification { message, .. }
                if message.contains("Alpha") && message.contains("Beta")
        )
    });
    assert!(has_note, "expected failover notification in timeline");
}
