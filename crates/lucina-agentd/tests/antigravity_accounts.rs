//! End-to-end and unit tests for multi-account Antigravity lanes, keyring isolation,
//! post-start email verification, usage polling & choosing order, Gemini-only rule,
//! per-caller cap release for idle/errored agents, and `full_access_providers`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, FixedOffset, TimeZone, Utc};
use lucina_agentd::api::router;
use lucina_agentd::cli::accounts::{
    format_account_dirs, format_relative_in, render_accounts_table,
};
use lucina_agentd::cli::provider_accounts_cell;
use lucina_agentd::config::{full_access_mode_for, ServiceConfig};
use lucina_agentd::lane::LaneConfig;
use lucina_agentd::manager::{
    carry_mode, Caller, CapsConfig, CreateRequest, Manager, ManagerError, Options,
    ACCOUNT_ID_LABEL, ACCOUNT_LABEL_LABEL, ANTIGRAVITY_EARLIEST_RESET_LABEL,
    ANTIGRAVITY_STATE_LABEL,
};
use lucina_agentd::mock::MockAltProvider;
use lucina_agentd::peer::Peer;
use lucina_agentd::provider::Provider;
use lucina_agentd::providers::acp::{broadest_allow_option, quota_reply_error};
use lucina_agentd::providers::antigravity::{
    choose_account, classify_error, fetch_models_for_account, fetch_usage_for_account,
    is_gemini_model, is_host_profile, keyring_env_for, may_use_model, parse_agy_usage_json,
    parse_reset_time, switch_account_at, verify_session_email, AccountEntry, AccountErrorKind,
    AccountPool, AccountView, AntigravityConfig, AntigravityProvider, Clock, RunningView,
    UsageView, CONTINUATION_SENTENCE, FULL_MODE_ID, KEYRING_BLOCK_ENV,
};
use lucina_agentd::providers::qoder;
use lucina_agentd::store::Store;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

const FAKE_AGY: &str = env!("CARGO_BIN_EXE_lucina-fake-agy");
const LAGENT: &str = env!("CARGO_BIN_EXE_lagent");

/// Exact real Antigravity quota line from VS-R544 (came as the last line of an otherwise normal turn).
const REAL_QUOTA_LINE: &str = "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 95h6m4s.";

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

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap()
}

fn setup_profile(home: &Path, app_data_dir: &str, email: Option<&str>, behavior: Value) {
    let dir = home.join(".gemini").join(app_data_dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Existence only (fake content, never a real credential).
    std::fs::write(dir.join("antigravity-oauth-token"), b"FAKE-TEST-TOKEN\n").unwrap();
    if let Some(em) = email {
        std::fs::write(
            dir.join("cli.log"),
            format!("applyAuthResult: email={em}, authMethod=consumer\n"),
        )
        .unwrap();
    }
    std::fs::write(
        dir.join("behavior.json"),
        serde_json::to_string_pretty(&behavior).unwrap(),
    )
    .unwrap();
}

fn write_manifest(home: &Path, active_id: Option<&str>, accounts: Value) {
    let path = home.join(".config/lucina-agentd/antigravity-accounts.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = json!({
        "activeId": active_id,
        "accounts": accounts,
    });
    std::fs::write(path, serde_json::to_string_pretty(&body).unwrap()).unwrap();
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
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

async fn wait_json(mgr: &Manager, id: &str) -> Value {
    let w = mgr
        .wait(id, Some(Duration::from_secs(15)), false)
        .await
        .unwrap();
    serde_json::to_value(w).unwrap()
}

fn canned_usage_json(
    gemini_week: f64,
    gemini_week_reset: Option<&str>,
    gemini_5h: f64,
    gemini_5h_reset: Option<&str>,
    third_party_week: f64,
    disabled_5h: bool,
) -> Value {
    let mut wk = json!({
        "id": "gemini-weekly",
        "window": "weekly",
        "remaining_fraction": gemini_week,
        "disabled": false,
        "description": "Weekly Gemini quota"
    });
    if let Some(r) = gemini_week_reset {
        wk["reset_time"] = json!(r);
    }
    let mut fh = json!({
        "id": "gemini-5h",
        "window": "5h",
        "remaining_fraction": gemini_5h,
        "disabled": disabled_5h,
        "description": "5-hour Gemini quota"
    });
    if let Some(r) = gemini_5h_reset {
        fh["reset_time"] = json!(r);
    }
    json!({
        "command": {
            "data": {
                "groups": [
                    {
                        "name": "Gemini",
                        "description": "Gemini 4 Neon, Gemini 3 Pro",
                        "buckets": [wk, fh]
                    },
                    {
                        "name": "Other makers",
                        "description": "Claude, GPT",
                        "buckets": [
                            {
                                "id": "3p-weekly",
                                "window": "weekly",
                                "remaining_fraction": third_party_week,
                                "reset_time": "2027-01-02T00:00:00Z",
                                "disabled": false,
                                "description": "3P weekly"
                            },
                            {
                                "id": "3p-5h",
                                "window": "5h",
                                "remaining_fraction": 0.0,
                                "disabled": true,
                                "description": "3P 5h"
                            },
                            {
                                "id": "experimental-daily",
                                "window": "24h",
                                "remaining_fraction": 0.5,
                                "disabled": false,
                                "description": "Future bucket"
                            }
                        ]
                    }
                ]
            }
        }
    })
}

fn mock_account_view(
    id: &str,
    label: &str,
    is_host: bool,
    running: usize,
    last_used: Option<&str>,
    usage: Option<UsageView>,
) -> AccountView {
    AccountView {
        entry: AccountEntry {
            id: id.into(),
            label: label.into(),
            email: Some(format!("{id}@example.com")),
            app_data_dir: if is_host {
                "antigravity-cli".into()
            } else {
                format!("antigravity-cli-{id}")
            },
            signed_in: true,
            active: false,
            is_default: is_host,
            added_at: None,
        },
        preferred: false,
        is_host_profile: is_host,
        running: RunningView {
            count: running,
            agents: Vec::new(),
        },
        runs_this_week: 0,
        held: None,
        exhausted_until: None,
        reason: None,
        last_used: last_used.map(str::to_string),
        models: Vec::new(),
        usage,
    }
}

/// 1. Two accounts run concurrently on separate `--app-data-dir` profiles, and the third session
/// lands on the freer account.
#[tokio::test]
async fn two_accounts_run_concurrently_and_third_goes_to_freer() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"delay_ms": 350, "log_email": "a@example.com"}),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-b",
        Some("b@example.com"),
        json!({"delay_ms": 350, "log_email": "b@example.com"}),
    );
    write_manifest(
        &home,
        None,
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": false, "isDefault": false},
            {"id": "acct-b", "label": "Beta", "email": "b@example.com", "appDataDir": "antigravity-cli-acct-b", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );

    let (_, clock) = fixed_clock(t0());
    let agy = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock,
    );
    let mgr = open_manager(&state, vec![agy.clone()], Options::default());

    let req = |title: &str| CreateRequest {
        provider: "antigravity".into(),
        cwd: work.display().to_string(),
        title: Some(title.into()),
        prompt: Some(format!("work on {title}")),
        ..CreateRequest::default()
    };

    // Start two concurrent runs; they must land on two different accounts at once.
    let (s1, s2) = tokio::join!(mgr.create(req("lane-1")), mgr.create(req("lane-2")));
    let s1 = s1.unwrap();
    let s2 = s2.unwrap();
    let a1 = s1.labels.get(ACCOUNT_ID_LABEL).cloned().unwrap();
    let a2 = s2.labels.get(ACCOUNT_ID_LABEL).cloned().unwrap();
    assert_ne!(a1, a2, "two concurrent runs must use two distinct accounts");

    // Wait for both to settle, then pin acct-a busy (1 running) and verify a 3rd goes to acct-b.
    let _ = mgr
        .wait(&s1.id, Some(Duration::from_secs(10)), false)
        .await
        .unwrap();
    let _ = mgr
        .wait(&s2.id, Some(Duration::from_secs(10)), false)
        .await
        .unwrap();

    // Verify each profile received its own `--app-data-dir` call.
    let calls_a = read_jsonl(&home.join(".gemini/antigravity-cli-acct-a/acp_calls.jsonl"));
    let calls_b = read_jsonl(&home.join(".gemini/antigravity-cli-acct-b/acp_calls.jsonl"));
    assert_eq!(calls_a.len(), 1);
    assert_eq!(calls_b.len(), 1);
    assert_eq!(calls_a[0]["appDataDir"], "antigravity-cli-acct-a");
    assert_eq!(calls_b[0]["appDataDir"], "antigravity-cli-acct-b");

    // Occupy acct-a so acct-b is freer -> 3rd session must pick acct-b.
    agy.pool().acquire_running("acct-a");
    let s3 = mgr.create(req("lane-3")).await.unwrap();
    assert_eq!(
        s3.labels.get(ACCOUNT_ID_LABEL).map(String::as_str),
        Some("acct-b")
    );
    agy.pool().release_running("acct-a");
    let _ = mgr.wait(&s3.id, Some(Duration::from_secs(10)), false).await;
}

/// 2. Named account via `--account` / `CreateRequest.account` and `antigravity@<label>`, plus
/// refusals for unknown and signed-out accounts.
#[tokio::test]
async fn named_account_and_unknown_or_signed_out_refusals() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-work",
        Some("work@example.com"),
        json!({"log_email": "work@example.com"}),
    );
    // acct-out has NO token file on disk -> signed out.
    write_manifest(
        &home,
        None,
        json!([
            {"id": "acct-work", "label": "Work", "email": "work@example.com", "appDataDir": "antigravity-cli-acct-work", "signedIn": true, "active": false, "isDefault": false},
            {"id": "acct-out", "label": "SignedOut", "email": "out@example.com", "appDataDir": "antigravity-cli-acct-out", "signedIn": false, "active": false, "isDefault": false}
        ]),
    );

    let (_, clock) = fixed_clock(t0());
    let agy = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock,
    );
    let mgr = open_manager(&state, vec![agy], Options::default());

    // By explicit account field.
    let s1 = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            account: Some("Work".into()),
            cwd: work.display().to_string(),
            prompt: Some("hi".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(
        s1.labels.get(ACCOUNT_ID_LABEL).map(String::as_str),
        Some("acct-work")
    );
    assert_eq!(
        s1.labels.get(ACCOUNT_LABEL_LABEL).map(String::as_str),
        Some("Work")
    );
    let _ = mgr.wait(&s1.id, Some(Duration::from_secs(10)), false).await;

    // By `antigravity@<label>/<model>` provider syntax.
    let s2 = mgr
        .create(CreateRequest {
            provider: "antigravity@Work/gemini-helium-low".into(),
            cwd: work.display().to_string(),
            prompt: Some("hi2".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(
        s2.labels.get(ACCOUNT_ID_LABEL).map(String::as_str),
        Some("acct-work")
    );
    let _ = mgr.wait(&s2.id, Some(Duration::from_secs(10)), false).await;

    // Unknown account refused by name.
    let err = mgr
        .create(CreateRequest {
            provider: "antigravity@NoSuchAcct".into(),
            cwd: work.display().to_string(),
            ..CreateRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ManagerError::Invalid(_)), "{err:?}");
    assert!(err.to_string().contains("NoSuchAcct"), "{err}");

    // Signed-out account refused by name.
    let err = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            account: Some("SignedOut".into()),
            cwd: work.display().to_string(),
            ..CreateRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ManagerError::Invalid(_)), "{err:?}");
    assert!(err.to_string().contains("SignedOut"), "{err}");
}

/// 3. Held account is skipped, and when all accounts are held the create is refused with the
/// earliest reset time.
#[tokio::test]
async fn held_account_is_skipped_and_all_held_reports_earliest() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com"}),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-b",
        Some("b@example.com"),
        json!({"log_email": "b@example.com"}),
    );
    write_manifest(
        &home,
        Some("acct-a"),
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": true, "isDefault": false},
            {"id": "acct-b", "label": "Beta", "email": "b@example.com", "appDataDir": "antigravity-cli-acct-b", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );

    let now = t0();
    let (_, clock) = fixed_clock(now);
    let agy = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock,
    );
    agy.pool()
        .mark_exhausted("acct-a", now + chrono::Duration::hours(3), "quota")
        .unwrap();

    let mgr = open_manager(&state, vec![agy.clone()], Options::default());
    let snap = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            cwd: work.display().to_string(),
            prompt: Some("go".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(
        snap.labels.get(ACCOUNT_ID_LABEL).map(String::as_str),
        Some("acct-b"),
        "held preferred account must be skipped"
    );
    let _ = mgr
        .wait(&snap.id, Some(Duration::from_secs(10)), false)
        .await;

    // Now hold acct-b until +1h (earlier than acct-a's +3h).
    let earliest = now + chrono::Duration::hours(1);
    agy.pool()
        .mark_exhausted("acct-b", earliest, "quota on b")
        .unwrap();
    let err = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            cwd: work.display().to_string(),
            ..CreateRequest::default()
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err, ManagerError::ProviderUnavailable(_)),
        "{err:?}"
    );
    assert!(
        err.to_string().contains("2026-12-31T13:00:00"),
        "expected earliest reset time in refusal: {err}"
    );
}

/// 4. Real VS-R544 quota sample (`Individual quota reached. Please upgrade your subscription to
/// increase your limits. Resets in 95h6m4s.`) arriving as the last line of an otherwise normal
/// (`end_turn`) turn counts as out of quota, holds acct-a for 95h6m4s, and fails over to acct-b
/// in the exact same directory.
#[tokio::test]
async fn real_idle_turn_quota_sample_fails_over_in_same_directory() {
    // Unit-check the exact sample parsing first.
    let now = t0();
    assert_eq!(
        quota_reply_error(&format!("Did some work.\n{REAL_QUOTA_LINE}")),
        Some(REAL_QUOTA_LINE.to_string())
    );
    let expected_reset = now + chrono::Duration::seconds(95 * 3600 + 6 * 60 + 4);
    assert_eq!(parse_reset_time(REAL_QUOTA_LINE, now), Some(expected_reset));
    assert!(matches!(
        classify_error(REAL_QUOTA_LINE, now),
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
        Some("a@example.com"),
        json!({"log_email": "a@example.com", "quota_mode": "idle_real_sample"}),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-b",
        Some("b@example.com"),
        json!({"log_email": "b@example.com", "write_file": "finished.txt"}),
    );
    write_manifest(
        &home,
        Some("acct-a"),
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
            prompt: Some("Finish the feature cleanly".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();

    let wait = wait_json(&mgr, &snap.id).await;
    assert_eq!(wait["status"], "idle", "{wait}");
    assert_eq!(
        wait["final"]["labels"][ACCOUNT_ID_LABEL], "acct-b",
        "must have failed over to Beta"
    );

    // acct-b ran in the exact same directory and received the original task + continuation sentence.
    let marker = std::fs::read_to_string(work.join("finished.txt")).unwrap();
    assert!(marker.contains("antigravity-cli-acct-b"), "{marker}");
    assert!(marker.contains("Finish the feature cleanly"), "{marker}");
    assert!(marker.contains(CONTINUATION_SENTENCE), "{marker}");

    // acct-a is persisted as held in the manifest until now + 95h6m4s.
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

    // Timeline carries the failover notification line.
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

/// 5. When all accounts hit quota during failover, the agent ends with `all_accounts_exhausted`
/// and the earliest reset time.
#[tokio::test]
async fn all_accounts_exhausted_ends_with_state_and_earliest_reset() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com", "quota_mode": "idle_real_sample"}),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-b",
        Some("b@example.com"),
        json!({"log_email": "b@example.com", "quota_mode": "rpc_quota", "quota_message": "Individual quota reached. Resets in 2h0m0s."}),
    );
    write_manifest(
        &home,
        Some("acct-a"),
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": true, "isDefault": false},
            {"id": "acct-b", "label": "Beta", "email": "b@example.com", "appDataDir": "antigravity-cli-acct-b", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );

    let (_, clock) = fixed_clock(t0());
    let agy = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock,
    );
    let mgr = open_manager(&state, vec![agy], Options::default());

    let snap = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            cwd: work.display().to_string(),
            prompt: Some("Do work".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();

    let wait = wait_json(&mgr, &snap.id).await;
    assert_eq!(wait["status"], "error", "{wait}");
    assert_eq!(
        wait["final"]["labels"][ANTIGRAVITY_STATE_LABEL],
        "all_accounts_exhausted"
    );
    let earliest = wait["final"]["labels"][ANTIGRAVITY_EARLIEST_RESET_LABEL]
        .as_str()
        .expect("earliest reset label");
    // Beta resets in 2h (14:00Z), earlier than Alpha's 95h6m4s.
    assert!(earliest.starts_with("2026-12-31T14:00:00"), "{earliest}");
}

/// 5b. ... and the work does not end with them: the next agent takes it over (VS-C150).
#[tokio::test]
async fn work_goes_on_with_another_agent_when_every_account_is_out() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com", "quota_mode": "idle_real_sample"}),
    );
    write_manifest(
        &home,
        Some("acct-a"),
        json!([{"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": true, "isDefault": false}]),
    );
    let (_, clock) = fixed_clock(t0());
    let agy = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home,
        AntigravityConfig::default(),
        clock,
    );
    let lanes = LaneConfig::parse(
        "[lanes.other]\nkind = \"mock-alt\"\nmodel = \"e2e-fast-stream\"\n[categories]\ndeep-lucina = [\"other\"]\n",
    )
    .unwrap();
    let mgr = Manager::open_with(
        Store::open(&dir.path().join("state")).unwrap(),
        vec![agy, Arc::new(MockAltProvider)],
        lanes,
        Options::default(),
    )
    .unwrap();
    let snap = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            cwd: work.display().to_string(),
            prompt: Some("Do work".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let wait = wait_json(&mgr, &snap.id).await;
    assert_eq!(wait["status"], "idle", "{wait}");
    let last = &wait["final"];
    assert_eq!(last["provider"], "mock-alt", "{wait}");
    assert_eq!(last["labels"]["lucina.continued-from"], json!(snap.id));
    assert!(
        last["labels"][ACCOUNT_ID_LABEL].is_null(),
        "the account was the other agent's: {wait}"
    );
}

/// 6. Host profile is taken last when others are free, and used when it is the only free one.
#[tokio::test]
async fn host_profile_taken_last_and_used_when_only_one() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    setup_profile(
        &home,
        "antigravity-cli",
        Some("owner@example.com"),
        json!({"log_email": "owner@example.com"}),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com"}),
    );
    write_manifest(
        &home,
        None,
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );
    let now = t0();
    let (_, clock) = fixed_clock(now);
    let pool = AccountPool::new(home.clone(), true, AntigravityConfig::default(), clock);
    let view = pool.list_view(true).unwrap();
    let picked = choose_account(
        &view.accounts,
        None,
        &[],
        None,
        AntigravityConfig::default(),
        now,
    )
    .unwrap();
    assert_eq!(picked.entry.id, "acct-a", "non-host account picked first");

    // Hold acct-a -> host default profile must be used.
    pool.mark_exhausted("acct-a", now + chrono::Duration::hours(2), "quota")
        .unwrap();
    let view2 = pool.list_view(true).unwrap();
    let picked2 = choose_account(
        &view2.accounts,
        None,
        &[],
        None,
        AntigravityConfig::default(),
        now,
    )
    .unwrap();
    assert_eq!(
        picked2.entry.id, "default",
        "host profile used when no other is free"
    );
}

/// 7. Resumed session keeps its original account even after `switch` and daemon restart.
#[tokio::test]
async fn resumed_session_keeps_original_account_after_switch_and_restart() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com"}),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-b",
        Some("b@example.com"),
        json!({"log_email": "b@example.com"}),
    );
    write_manifest(
        &home,
        Some("acct-a"),
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": true, "isDefault": false},
            {"id": "acct-b", "label": "Beta", "email": "b@example.com", "appDataDir": "antigravity-cli-acct-b", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );

    let (_, clock) = fixed_clock(t0());
    let agy1 = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock.clone(),
    );
    let mgr1 = open_manager(&state, vec![agy1], Options::default());
    let snap = mgr1
        .create(CreateRequest {
            provider: "antigravity".into(),
            account: Some("acct-a".into()),
            cwd: work.display().to_string(),
            prompt: Some("turn 1".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let _ = mgr1
        .wait(&snap.id, Some(Duration::from_secs(10)), false)
        .await
        .unwrap();
    mgr1.shutdown().await;

    // Switch preferred account to acct-b, then restart Manager on the same store.
    switch_account_at(&home, "acct-b").unwrap();

    let agy2 = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock,
    );
    let mgr2 = open_manager(&state, vec![agy2], Options::default());
    mgr2.send(
        &snap.id,
        "turn 2 after restart",
        lucina_agentd::manager::ActiveTurnBehavior::Interrupt,
    )
    .await
    .unwrap();
    let wait = wait_json(&mgr2, &snap.id).await;
    assert_eq!(wait["status"], "idle", "{wait}");
    assert_eq!(wait["final"]["labels"][ACCOUNT_ID_LABEL], "acct-a");

    let calls_a = read_jsonl(&home.join(".gemini/antigravity-cli-acct-a/acp_calls.jsonl"));
    let calls_b = read_jsonl(&home.join(".gemini/antigravity-cli-acct-b/acp_calls.jsonl"));
    assert_eq!(calls_a.len(), 2, "resumed session must relaunch on acct-a");
    assert_eq!(calls_b.len(), 0, "acct-b must never be touched for resume");
}

/// 8. An old manifest without `exhaustedUntil`, `reason`, `lastUsed`, `runTimestamps`, or `usage`
///    loads cleanly and can be updated atomically.
#[test]
fn old_manifest_loads_cleanly() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    setup_profile(
        &home,
        "antigravity-cli-acct-old1",
        Some("old@example.com"),
        json!({}),
    );
    write_manifest(
        &home,
        Some("acct-old1"),
        json!([
            {
                "id": "acct-old1",
                "label": "Old",
                "email": "old@example.com",
                "appDataDir": "antigravity-cli-acct-old1",
                "signedIn": true,
                "active": true,
                "isDefault": false,
                "addedAt": "2026-10-01T00:00:00Z"
            }
        ]),
    );
    let (_, clock) = fixed_clock(t0());
    let pool = AccountPool::new(home, true, AntigravityConfig::default(), clock);
    let view = pool.list_view(true).unwrap();
    assert_eq!(view.accounts.len(), 1);
    assert_eq!(view.accounts[0].entry.id, "acct-old1");
    assert_eq!(view.accounts[0].runs_this_week, 0);
    assert!(view.accounts[0].held.is_none());
    assert!(view.accounts[0].usage.is_none());
}

/// 9. Idle and errored agents hold no per-caller cap slot (`LUCINA_AGENTD_MAX_AGENTS_PER_CALLER`),
/// while currently running agents still count against the cap.
#[tokio::test]
async fn idle_and_errored_agents_free_per_caller_cap_slots() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com"}),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-err",
        Some("err@example.com"),
        json!({"log_email": "err@example.com", "quota_mode": "error"}),
    );
    write_manifest(
        &home,
        None,
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": false, "isDefault": false},
            {"id": "acct-err", "label": "ErrAcct", "email": "err@example.com", "appDataDir": "antigravity-cli-acct-err", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );

    let (_, clock) = fixed_clock(t0());
    let agy = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig {
            max_per_account: 4,
            ..AntigravityConfig::default()
        },
        clock,
    );
    let opts = Options {
        caps: CapsConfig {
            per_caller: 2,
            per_minute: 0,
            host: 0,
        },
        ..Options::default()
    };
    let mgr = open_manager(&state, vec![agy], opts);

    let create_for = |account: &str, title: &str| CreateRequest {
        provider: "antigravity".into(),
        account: Some(account.into()),
        cwd: work.display().to_string(),
        title: Some(title.into()),
        prompt: Some("run".into()),
        created_by: Some("caller-1".into()),
        ..CreateRequest::default()
    };

    // Two finished (idle) agents + one errored agent must NOT block a 4th agent.
    for i in 1..=2 {
        let s = mgr
            .create(create_for("acct-a", &format!("idle-{i}")))
            .await
            .unwrap();
        let w = wait_json(&mgr, &s.id).await;
        assert_eq!(w["status"], "idle");
    }
    let err_agent = mgr.create(create_for("acct-err", "err-1")).await.unwrap();
    let w = wait_json(&mgr, &err_agent.id).await;
    assert_eq!(w["status"], "error");

    // 4th agent succeeds because idle & errored agents hold no slot!
    let s4 = mgr
        .create(create_for("acct-a", "after-idle-and-err"))
        .await
        .unwrap();
    let _ = mgr
        .wait(&s4.id, Some(Duration::from_secs(10)), false)
        .await
        .unwrap();

    // Now make acct-a slow so 2 agents are running simultaneously -> 3rd must be refused.
    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com", "delay_ms": 500}),
    );
    let r1 = mgr.create(create_for("acct-a", "run-1")).await.unwrap();
    let r2 = mgr.create(create_for("acct-a", "run-2")).await.unwrap();
    let refused = mgr.create(create_for("acct-a", "run-3")).await.unwrap_err();
    assert!(
        matches!(refused, ManagerError::TooManyAgents(_)),
        "3rd concurrent running agent must be refused: {refused:?}"
    );
    let _ = mgr.wait(&r1.id, Some(Duration::from_secs(10)), false).await;
    let _ = mgr.wait(&r2.id, Some(Duration::from_secs(10)), false).await;
}

/// 10. Keyring isolation environment: isolated account profiles get
/// `DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent` (for sessions, usage, and models) and
/// symlinked shim HOME for usage/models; host profile keeps desktop keyring access.
#[tokio::test]
async fn keyring_isolation_env_for_account_profiles_vs_host_profile() {
    assert!(is_host_profile("default", "antigravity-cli"));
    assert!(!is_host_profile("acct-a", "antigravity-cli-acct-a"));
    assert!(keyring_env_for("default", "antigravity-cli").is_empty());
    assert_eq!(
        keyring_env_for("acct-a", "antigravity-cli-acct-a"),
        vec![(
            KEYRING_BLOCK_ENV.0.to_string(),
            KEYRING_BLOCK_ENV.1.to_string()
        )]
    );

    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli",
        Some("owner@example.com"),
        json!({"log_email": "owner@example.com"}),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com"}),
    );
    let usage_body = serde_json::to_string(&canned_usage_json(
        0.75,
        Some("2027-01-04T10:00:00Z"),
        0.90,
        Some("2026-12-31T17:00:00Z"),
        0.5,
        false,
    ))
    .unwrap();
    std::fs::write(
        home.join(".gemini/antigravity-cli/fake_usage.json"),
        &usage_body,
    )
    .unwrap();
    std::fs::write(
        home.join(".gemini/antigravity-cli-acct-a/fake_usage.json"),
        &usage_body,
    )
    .unwrap();
    write_manifest(
        &home,
        None,
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );

    let bin = PathBuf::from(FAKE_AGY);
    let (_, clock) = fixed_clock(t0());
    let agy = AntigravityProvider::new_with(
        bin.clone(),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock,
    );
    let mgr = open_manager(&state, vec![agy], Options::default());

    // Run one session on acct-a and one on default (host profile).
    let sa = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            account: Some("acct-a".into()),
            cwd: work.display().to_string(),
            prompt: Some("check acct".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let _ = mgr.wait(&sa.id, Some(Duration::from_secs(10)), false).await;

    let sh = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            account: Some("default".into()),
            cwd: work.display().to_string(),
            prompt: Some("check host".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let _ = mgr.wait(&sh.id, Some(Duration::from_secs(10)), false).await;

    // Also run usage and models queries for both.
    assert!(
        fetch_usage_for_account(&home, &bin, "acct-a", "antigravity-cli-acct-a", t0())
            .await
            .is_some()
    );
    assert!(
        fetch_usage_for_account(&home, &bin, "default", "antigravity-cli", t0())
            .await
            .is_some()
    );
    assert!(
        fetch_models_for_account(&home, &bin, "acct-a", "antigravity-cli-acct-a")
            .await
            .is_some()
    );
    assert!(
        fetch_models_for_account(&home, &bin, "default", "antigravity-cli")
            .await
            .is_some()
    );

    // Check ACP session envs.
    let acct_acp = read_jsonl(&home.join(".gemini/antigravity-cli-acct-a/acp_calls.jsonl"));
    assert_eq!(acct_acp[0]["dbus"], KEYRING_BLOCK_ENV.1);
    let host_acp = read_jsonl(&home.join(".gemini/antigravity-cli/acp_calls.jsonl"));
    assert_ne!(host_acp[0]["dbus"], KEYRING_BLOCK_ENV.1);

    // Check usage & models envs and symlinked shim HOME for acct-a.
    let acct_usage = read_jsonl(&home.join(".gemini/antigravity-cli-acct-a/usage_calls.jsonl"));
    assert_eq!(acct_usage[0]["dbus"], KEYRING_BLOCK_ENV.1);
    assert_ne!(acct_usage[0]["home"], home.display().to_string());
    assert!(acct_usage[0]["linkTarget"]
        .as_str()
        .unwrap()
        .ends_with("/.gemini/antigravity-cli-acct-a"));

    let host_usage = read_jsonl(&home.join(".gemini/antigravity-cli/usage_calls.jsonl"));
    assert_ne!(host_usage[0]["dbus"], KEYRING_BLOCK_ENV.1);
    assert_eq!(host_usage[0]["home"], home.display().to_string());

    let acct_models = read_jsonl(&home.join(".gemini/antigravity-cli-acct-a/models_calls.jsonl"));
    assert_eq!(acct_models[0]["dbus"], KEYRING_BLOCK_ENV.1);
    let host_models = read_jsonl(&home.join(".gemini/antigravity-cli/models_calls.jsonl"));
    assert_ne!(host_models[0]["dbus"], KEYRING_BLOCK_ENV.1);
}

/// 11. Post-start email verification: matching email succeeds and counts use; mismatch ends the
/// session with that reason and NEVER counts `lastUsed` or `runsThisWeek` for the wrong account.
#[tokio::test]
async fn post_start_email_comparison_and_mismatch_ends_session_without_counting() {
    assert!(verify_session_email(Some("a@example.com"), Some("A@example.com")).is_ok());
    let mismatch =
        verify_session_email(Some("a@example.com"), Some("owner@example.com")).unwrap_err();
    assert!(mismatch.contains("owner@example.com") && mismatch.contains("a@example.com"));

    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    // acct-bad expects bob@example.com, but fake_agy logs host-owner@example.com (mismatch!).
    setup_profile(
        &home,
        "antigravity-cli-acct-bad",
        Some("bob@example.com"),
        json!({"log_email": "host-owner@example.com"}),
    );
    write_manifest(
        &home,
        None,
        json!([
            {"id": "acct-bad", "label": "Bob", "email": "bob@example.com", "appDataDir": "antigravity-cli-acct-bad", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );

    let (_, clock) = fixed_clock(t0());
    let agy = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock,
    );
    let mgr = open_manager(&state, vec![agy.clone()], Options::default());

    let err = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            account: Some("acct-bad".into()),
            cwd: work.display().to_string(),
            prompt: Some("should fail on mismatch".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("host-owner@example.com") && msg.contains("bob@example.com"),
        "mismatch reason missing: {msg}"
    );

    // Running count is 0 and use was NEVER counted for acct-bad!
    let view = agy.pool().list_view(true).unwrap();
    let bob = view
        .accounts
        .iter()
        .find(|a| a.entry.id == "acct-bad")
        .unwrap();
    assert_eq!(bob.running.count, 0);
    assert!(bob.last_used.is_none(), "mismatch must not stamp lastUsed");
    assert_eq!(
        bob.runs_this_week, 0,
        "mismatch must not increment runsThisWeek"
    );
}

/// 12. Canned `agy usage --json` parsing (missing `reset_time`, `disabled`, new bucket, no answer,
/// not signed in), clock-driven `stale` / polling intervals / relative formatting (`in 3 d 22 h`),
/// and usage-aware account choosing order (<3% last, soonest weekly renewal first, 3p ignored).
#[tokio::test]
async fn usage_json_canned_clock_formatting_and_choosing_order() {
    let now = t0();
    let (clock_cell, clock) = fixed_clock(now);

    // Parse canned JSON with missing reset_time, disabled bucket, and a new unknown bucket id.
    let canned = canned_usage_json(
        0.82,
        Some("2027-01-04T10:00:00Z"),
        0.0,
        None, // missing reset_time
        0.0,  // 3p-weekly at 0% (must be shown, never used for picking)
        true, // gemini-5h disabled
    );
    let parsed = parse_agy_usage_json(&canned.to_string(), now).unwrap();
    assert_eq!(parsed.groups.len(), 2);
    assert_eq!(parsed.groups[0].buckets[0].id, "gemini-weekly");
    assert_eq!(parsed.groups[0].buckets[1].reset_time, None);
    assert!(parsed.groups[0].buckets[1].disabled);
    assert!(parsed.groups[1]
        .buckets
        .iter()
        .any(|b| b.id == "experimental-daily"));
    assert!(parse_agy_usage_json("not json", now).is_none());

    // Relative time formatting on injected clock & host timezone (+01:00).
    let target = now + chrono::Duration::days(3) + chrono::Duration::hours(22);
    assert_eq!(format_relative_in(target, now), "in 3 d 22 h");

    // Polling with stand-in agy: good answer, then failure keeps last good answer; unsigned skipped.
    let dir = scratch_dir();
    let home = dir.path().join("home");
    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({}),
    );
    std::fs::write(
        home.join(".gemini/antigravity-cli-acct-a/fake_usage.json"),
        serde_json::to_string(&canned_usage_json(
            0.75,
            Some("2027-01-04T10:00:00Z"),
            0.90,
            Some("2026-12-31T17:00:00Z"),
            0.0,
            false,
        ))
        .unwrap(),
    )
    .unwrap();
    write_manifest(
        &home,
        None,
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": false, "isDefault": false},
            {"id": "acct-out", "label": "Out", "email": "out@example.com", "appDataDir": "antigravity-cli-acct-out", "signedIn": false, "active": false, "isDefault": false}
        ]),
    );
    let bin = PathBuf::from(FAKE_AGY);
    let pool = AccountPool::new(home.clone(), true, AntigravityConfig::default(), clock);
    assert!(pool.poll_account_usage(&bin, "acct-a").await);
    assert!(
        !pool.poll_account_usage(&bin, "acct-out").await,
        "signed-out account must not be polled"
    );
    let v1 = pool.list_view(true).unwrap();
    let ua = v1.accounts[0].usage.as_ref().unwrap();
    assert!(!ua.stale, "fresh usage is not stale");
    assert!(v1.accounts[1].usage.is_none());

    // Simulate failure ("no answer") -> last good answer and its checkedAt MUST stay.
    std::fs::write(
        home.join(".gemini/antigravity-cli-acct-a/fake_usage.fail"),
        b"1",
    )
    .unwrap();
    *clock_cell.lock().unwrap() = now + chrono::Duration::minutes(30);
    assert!(!pool.poll_account_usage(&bin, "acct-a").await);
    let v2 = pool.list_view(true).unwrap();
    assert_eq!(
        v2.accounts[0].usage.as_ref().unwrap().checked_at,
        ua.checked_at,
        "failed poll must keep last good answer"
    );

    // Advance clock > 1 hour -> stale becomes true!
    *clock_cell.lock().unwrap() = now + chrono::Duration::minutes(61);
    let v3 = pool.list_view(true).unwrap();
    assert!(v3.accounts[0].usage.as_ref().unwrap().stale);

    // Active vs idle poll intervals: 15 min when running, 6 h when idle.
    assert!(!pool.usage_poll_due("acct-a"), "31m < 6h idle interval");
    pool.acquire_running("acct-a");
    assert!(pool.usage_poll_due("acct-a"), "31m >= 15m active interval");
    pool.release_running("acct-a");
    *clock_cell.lock().unwrap() = now + chrono::Duration::hours(6) + chrono::Duration::minutes(31);
    assert!(pool.usage_poll_due("acct-a"), ">= 6h idle interval");

    // Table rendering in +01:00 timezone with "in 3 d 22 h".
    let table = render_accounts_table(
        &serde_json::to_value(&v1).unwrap(),
        now,
        FixedOffset::east_opt(3600).unwrap(),
    );
    assert!(table.contains("LABEL") && table.contains("WEEK LEFT") && table.contains("5H RENEWS"));
    assert!(table.contains("75%"), "{table}");
    assert!(table.contains("in 3 d 22 h"), "{table}");

    // Choosing order with usage:
    // 1. <3% of gemini-weekly or gemini-5h is taken last.
    // 2. Among free accounts of equal load, soonest gemini-weekly renewal is taken first.
    // 3. 3p group at 0% does NOT penalize an account with healthy Gemini quota.
    let make_usage = |wk: f64, wk_reset: &str, fh: f64, tp: f64| {
        let s = parse_agy_usage_json(
            &canned_usage_json(
                wk,
                Some(wk_reset),
                fh,
                Some("2026-12-31T17:00:00Z"),
                tp,
                false,
            )
            .to_string(),
            now,
        )
        .unwrap();
        UsageView::from_stored(&s, now)
    };
    let low_week = mock_account_view(
        "low-wk",
        "LowWeek",
        false,
        0,
        None,
        Some(make_usage(0.02, "2027-01-01T00:00:00Z", 0.90, 1.0)),
    );
    let low_5h = mock_account_view(
        "low-5h",
        "Low5h",
        false,
        0,
        None,
        Some(make_usage(0.90, "2027-01-01T00:00:00Z", 0.02, 1.0)),
    );
    let later_renew = mock_account_view(
        "later",
        "Later",
        false,
        0,
        None,
        Some(make_usage(0.80, "2027-01-06T00:00:00Z", 0.80, 1.0)),
    );
    let sooner_renew_zero_3p = mock_account_view(
        "sooner",
        "Sooner",
        false,
        0,
        None,
        Some(make_usage(0.40, "2027-01-02T00:00:00Z", 0.50, 0.0)),
    );
    let all_accts = [
        low_week.clone(),
        low_5h.clone(),
        later_renew.clone(),
        sooner_renew_zero_3p.clone(),
    ];
    let picked = choose_account(
        &all_accts,
        None,
        &[],
        None,
        AntigravityConfig::default(),
        now,
    )
    .unwrap();
    assert_eq!(
        picked.entry.id, "sooner",
        "soonest gemini-weekly renewal must win over later renewal and <3% accounts, ignoring 3p=0%"
    );

    // When only <3% accounts remain, one is still picked as last resort.
    let low_accts = [low_week, low_5h];
    let picked_low = choose_account(
        &low_accts,
        None,
        &[],
        None,
        AntigravityConfig::default(),
        now,
    )
    .unwrap();
    assert!(matches!(picked_low.entry.id.as_str(), "low-wk" | "low-5h"));
}

/// 13. Gemini-only rule: non-Gemini models are refused unless `allowNonGemini` is enabled.
#[tokio::test]
async fn gemini_only_rule_refuses_non_gemini_by_default() {
    assert!(is_gemini_model("gemini-4-neon-high"));
    assert!(is_gemini_model("google/gemini-3-pro"));
    assert!(!is_gemini_model("claude-sonnet-4-5"));
    assert!(!is_gemini_model("gpt-oss-120b"));
    // Owner, 2027-01-02: of Gemini, only Helium and Hydrogen, whatever the effort.
    for ok in [
        "gemini-helium",
        "gemini-helium-high",
        "google/gemini-helium-low",
        "gemini-4-hydrogen",
        "gemini-4-hydrogen-medium",
    ] {
        assert!(may_use_model(ok), "{ok}");
    }
    for no in [
        "gemini-4-neon",
        "gemini-4-neon-high",
        "gemini-4-carbon-high",
        "gemini-pro-orchestrator-neon",
        "gemini-helium-orchestrator",
        "claude-sonnet-4-5",
    ] {
        assert!(!may_use_model(no), "{no}");
    }

    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com"}),
    );
    write_manifest(
        &home,
        None,
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );

    let (_, clock) = fixed_clock(t0());
    let agy_strict = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock.clone(),
    );
    let mgr_strict = open_manager(&state.join("strict"), vec![agy_strict], Options::default());

    let err = mgr_strict
        .create(CreateRequest {
            provider: "antigravity".into(),
            model: Some("claude-sonnet-4-5".into()),
            cwd: work.display().to_string(),
            ..CreateRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ManagerError::Invalid(_)), "{err:?}");
    assert!(err.to_string().contains("Gemini"), "{err}");
    let err = mgr_strict
        .create(CreateRequest {
            provider: "antigravity".into(),
            model: Some("gemini-4-neon-high".into()),
            cwd: work.display().to_string(),
            ..CreateRequest::default()
        })
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("gemini-helium and gemini-4-hydrogen"),
        "{err}"
    );

    // With allowNonGemini = true, the non-Gemini model is accepted.
    let agy_allow = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig {
            allow_non_gemini: true,
            ..AntigravityConfig::default()
        },
        clock,
    );
    let mgr_allow = open_manager(&state.join("allow"), vec![agy_allow], Options::default());
    let ok = mgr_allow
        .create(CreateRequest {
            provider: "antigravity".into(),
            model: Some("claude-sonnet-4-5".into()),
            cwd: work.display().to_string(),
            ..CreateRequest::default()
        })
        .await;
    assert!(ok.is_ok(), "{ok:?}");
}

/// 14. `full_access_providers` setting:
/// - start lines of `antigravity`, `qoder`, `lucinacode`, `claude`, `codex` with and without setting;
/// - outside callers refused `full` and `bypass_permissions` and never inherit them;
/// - continuation keeps `full` mode across failover;
/// - permission request in Antigravity `full` mode is answered immediately with broadest allow.
#[tokio::test]
async fn full_access_providers_start_lines_outside_caller_continuation_and_instant_allow() {
    // Config parsing and mode mapping with and without the setting.
    let default_cfg = ServiceConfig::default();
    assert_eq!(
        default_cfg.full_access_providers,
        vec!["antigravity", "qoder", "lucinacode"]
    );
    assert_eq!(
        full_access_mode_for("antigravity", &default_cfg.full_access_providers),
        Some("full")
    );
    assert_eq!(
        full_access_mode_for("qoder", &default_cfg.full_access_providers),
        Some("bypass_permissions")
    );
    // claude and codex are NOT named and do not change.
    assert_eq!(
        full_access_mode_for("claude", &default_cfg.full_access_providers),
        None
    );
    assert_eq!(
        full_access_mode_for("codex", &default_cfg.full_access_providers),
        None
    );
    // Without the setting: none gets full access.
    assert_eq!(full_access_mode_for("antigravity", &[]), None);
    assert_eq!(full_access_mode_for("qoder", &[]), None);

    // Start lines for Antigravity and Qoder with/without the setting.
    let agy_full_args =
        AntigravityProvider::launch_args_for("antigravity-cli-acct-a", Some("full"));
    assert!(agy_full_args.contains(&"--dangerously-skip-permissions".to_string()));
    let agy_default_args =
        AntigravityProvider::launch_args_for("antigravity-cli-acct-a", Some("default"));
    assert!(!agy_default_args.contains(&"--dangerously-skip-permissions".to_string()));

    let qoder_bypass_args = qoder::call_args_with(
        "efficient",
        Some("bypass_permissions"),
        None,
        ".",
        None,
        None,
        "hi",
    );
    assert!(qoder_bypass_args
        .windows(2)
        .any(|w| w == ["--permission-mode", "bypass_permissions"]));
    assert!(!qoder_bypass_args.iter().any(|a| a == "--disallowed-tools"));

    let qoder_default_args =
        qoder::call_args_with("efficient", Some("dont_ask"), None, ".", None, None, "hi");
    assert!(qoder_default_args
        .windows(2)
        .any(|w| w == ["--permission-mode", "dont_ask"]));
    assert!(qoder_default_args.iter().any(|a| a == "--disallowed-tools"));

    // Broadest allow option helper prefers allow_always over allow_once.
    assert_eq!(
        broadest_allow_option(&[
            ("once".into(), "Allow once".into(), "allow_once".into()),
            ("always".into(), "Always".into(), "allow_always".into()),
            ("deny".into(), "Deny".into(), "reject_once".into()),
        ]),
        Some("always".into())
    );

    // End-to-end with Manager: with setting vs without setting, permission auto-allow,
    // outside caller refusal, and continuation keeping `full`.
    let dir = scratch_dir();
    let home = dir.path().join("home");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com", "request_permission": true}),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-b",
        Some("b@example.com"),
        json!({"log_email": "b@example.com"}),
    );
    write_manifest(
        &home,
        Some("acct-a"),
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": true, "isDefault": false},
            {"id": "acct-b", "label": "Beta", "email": "b@example.com", "appDataDir": "antigravity-cli-acct-b", "signedIn": true, "active": false, "isDefault": false}
        ]),
    );

    let (_, clock) = fixed_clock(t0());
    let agy_on = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock.clone(),
    );
    let qoder_prov: Arc<dyn Provider> = Arc::new(qoder::QoderProvider {
        bin: PathBuf::from(FAKE_AGY),
        default_model: None,
        registry: None,
    });
    let mgr_on = open_manager(
        &dir.path().join("state-on"),
        vec![agy_on, qoder_prov.clone()],
        Options::default(),
    );

    // Owner run with no mode named -> gets `full`, passes `--dangerously-skip-permissions`,
    // and answers `session/request_permission` immediately with `allow_always_opt` without waiting!
    let snap = mgr_on
        .create(CreateRequest {
            provider: "antigravity".into(),
            account: Some("acct-a".into()),
            cwd: work.display().to_string(),
            prompt: Some("run a tool".into()),
            created_by: Some("local".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(snap.current_mode_id.as_deref(), Some(FULL_MODE_ID));
    let wait = wait_json(&mgr_on, &snap.id).await;
    assert_eq!(
        wait["status"], "idle",
        "permission request in full mode must never wait: {wait}"
    );
    let chosen =
        std::fs::read_to_string(home.join(".gemini/antigravity-cli-acct-a/perm_answer.txt"))
            .unwrap();
    assert_eq!(chosen.trim(), "allow_always_opt");
    let calls_a = read_jsonl(&home.join(".gemini/antigravity-cli-acct-a/acp_calls.jsonl"));
    assert_eq!(calls_a[0]["dangerouslySkipPermissions"], true);

    // Owner Qoder run with no mode named -> gets `bypass_permissions`!
    let q_snap = mgr_on
        .create(CreateRequest {
            provider: "qoder".into(),
            cwd: work.display().to_string(),
            created_by: Some("local".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(
        q_snap.current_mode_id.as_deref(),
        Some("bypass_permissions")
    );

    // Outside callers (MCP, Unknown) are refused `full` and `bypass_permissions` and never inherit them.
    for caller in [Caller::Mcp("mcp:tok1".into()), Caller::Unknown] {
        let mut req_full = CreateRequest {
            provider: "antigravity".into(),
            mode_id: Some("full".into()),
            cwd: work.display().to_string(),
            ..CreateRequest::default()
        };
        let err = mgr_on.prepare_create(&caller, &mut req_full).unwrap_err();
        assert!(
            matches!(err, ManagerError::Forbidden(_)),
            "{caller:?}: {err:?}"
        );

        let mut req_bypass = CreateRequest {
            provider: "qoder".into(),
            mode_id: Some("bypass_permissions".into()),
            cwd: work.display().to_string(),
            ..CreateRequest::default()
        };
        let err2 = mgr_on.prepare_create(&caller, &mut req_bypass).unwrap_err();
        assert!(
            matches!(err2, ManagerError::Forbidden(_)),
            "{caller:?}: {err2:?}"
        );
    }
    // MCP caller omitting mode gets safe `default`, NEVER `full`.
    let mut mcp_default = CreateRequest {
        provider: "antigravity".into(),
        cwd: work.display().to_string(),
        created_by: Some("mcp:tok1".into()),
        ..CreateRequest::default()
    };
    mgr_on
        .prepare_create(&Caller::Mcp("mcp:tok1".into()), &mut mcp_default)
        .unwrap();
    assert_eq!(mcp_default.mode_id.as_deref(), Some("default"));

    // Without the setting (`full_access_providers = []`), Antigravity stays `default` (no
    // `--dangerously-skip-permissions`) and Qoder stays `dont_ask`.
    let agy_off = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock.clone(),
    );
    let mgr_off = open_manager(
        &dir.path().join("state-off"),
        vec![agy_off, qoder_prov],
        Options {
            full_access_providers: Vec::new(),
            ..Options::default()
        },
    );
    let s_off = mgr_off
        .create(CreateRequest {
            provider: "antigravity".into(),
            account: Some("acct-b".into()),
            cwd: work.display().to_string(),
            created_by: Some("local".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(s_off.current_mode_id.as_deref(), Some("default"));
    let calls_b = read_jsonl(&home.join(".gemini/antigravity-cli-acct-b/acp_calls.jsonl"));
    assert_eq!(calls_b[0]["dangerouslySkipPermissions"], false);

    let q_off = mgr_off
        .create(CreateRequest {
            provider: "qoder".into(),
            cwd: work.display().to_string(),
            created_by: Some("local".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(q_off.current_mode_id.as_deref(), Some("dont_ask"));

    // Quota failover continuation keeps `full` mode (and passes `--dangerously-skip-permissions`
    // to the failover account!).
    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com", "quota_mode": "idle_real_sample"}),
    );
    let cont = mgr_on
        .create(CreateRequest {
            provider: "antigravity".into(),
            account: Some("acct-a".into()),
            cwd: work.display().to_string(),
            prompt: Some("continue in full".into()),
            created_by: Some("local".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let w = wait_json(&mgr_on, &cont.id).await;
    assert_eq!(w["status"], "idle", "{w}");
    assert_eq!(w["final"]["currentModeId"], "full");
    let calls_b_after = read_jsonl(&home.join(".gemini/antigravity-cli-acct-b/acp_calls.jsonl"));
    assert_eq!(
        calls_b_after.last().unwrap()["dangerouslySkipPermissions"],
        true,
        "failover continuation must keep --dangerously-skip-permissions"
    );

    // Cross-provider handoff carries `full` <-> `bypass_permissions` <-> `bypassPermissions`.
    let q_modes: Vec<String> = qoder::modes().into_iter().map(|m| m.id).collect();
    let agy_modes: Vec<String> = lucina_agentd::providers::antigravity::modes()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(
        carry_mode(Some("full"), &q_modes).as_deref(),
        Some("bypass_permissions")
    );
    assert_eq!(
        carry_mode(Some("bypass_permissions"), &agy_modes).as_deref(),
        Some("full")
    );

    // LucinaCode start script respects LUCINACODE_FULL_ACCESS=0 vs 1.
    let lc_dir = scratch_dir();
    let lc_home = lc_dir.path().join("home");
    let lc_bin = lc_home.join(".local/bin");
    std::fs::create_dir_all(&lc_bin).unwrap();
    let oc = lc_bin.join("oc-cli");
    std::fs::write(
        &oc,
        "#!/bin/sh\nprintf 'OC_PERMISSIONS=%s\\n' \"${OC_PERMISSIONS:-UNSET}\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&oc, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/lucina-agentd/lucinacode-acp.sh");
    let with_full = std::process::Command::new(&script)
        .env("HOME", &lc_home)
        .env("LUCINACODE_FULL_ACCESS", "1")
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&with_full.stdout)
            .contains(r#"[{"action":"*","resource":"*","effect":"allow"}]"#),
        "{}",
        String::from_utf8_lossy(&with_full.stdout)
    );
    let without_full = std::process::Command::new(&script)
        .env("HOME", &lc_home)
        .env("LUCINACODE_FULL_ACCESS", "0")
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&without_full.stdout).contains("OC_PERMISSIONS=UNSET"),
        "{}",
        String::from_utf8_lossy(&without_full.stdout)
    );
}

/// 15. HTTP API routes: `GET /providers/antigravity/accounts` (owner-only, full fields + summary),
/// `POST /providers/antigravity/accounts/refresh`, `GET /providers` summary, `GET /agents/items`
/// modeId, and `lagent accounts dirs` formatting.
#[tokio::test]
async fn accounts_api_owner_only_refresh_dirs_and_providers_summary() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com"}),
    );
    setup_profile(
        &home,
        "antigravity-cli-acct-b",
        Some("b@example.com"),
        json!({"log_email": "b@example.com"}),
    );
    std::fs::write(
        home.join(".gemini/antigravity-cli-acct-a/fake_usage.json"),
        serde_json::to_string(&canned_usage_json(
            0.85,
            Some("2027-01-04T10:00:00Z"),
            1.0,
            Some("2026-12-31T17:00:00Z"),
            0.5,
            false,
        ))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        home.join(".gemini/antigravity-cli-acct-b/fake_usage.json"),
        serde_json::to_string(&canned_usage_json(
            0.0,
            Some("2027-01-02T10:00:00Z"),
            0.0,
            Some("2026-12-31T16:00:00Z"),
            0.5,
            false,
        ))
        .unwrap(),
    )
    .unwrap();
    write_manifest(
        &home,
        Some("acct-a"),
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": true, "isDefault": false, "addedAt": "2026-12-20T00:00:00Z"},
            {"id": "acct-b", "label": "Beta", "email": "b@example.com", "appDataDir": "antigravity-cli-acct-b", "signedIn": true, "active": false, "isDefault": false, "addedAt": "2026-12-21T00:00:00Z"}
        ]),
    );

    let now = t0();
    let (_, clock) = fixed_clock(now);
    let agy = AntigravityProvider::new_with(
        PathBuf::from(FAKE_AGY),
        None,
        home.clone(),
        AntigravityConfig::default(),
        clock,
    );
    agy.pool()
        .mark_exhausted("acct-b", now + chrono::Duration::hours(4), "quota")
        .unwrap();

    let mgr = open_manager(&state, vec![agy], Options::default());
    let agent = mgr
        .create(CreateRequest {
            provider: "antigravity".into(),
            account: Some("acct-a".into()),
            cwd: work.display().to_string(),
            title: Some("Check API".into()),
            created_by: Some("local".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let sock = dir.path().join("agentd.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let app = router(mgr);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service_with_connect_info::<Peer>()).await;
    });

    let call_unix = |method: &str, uri: &str, origin: Option<&str>| {
        let sock = sock.clone();
        let method = method.to_string();
        let uri = uri.to_string();
        let origin = origin.map(str::to_string);
        async move {
            let mut stream = UnixStream::connect(&sock).await.unwrap();
            let body_str = if method == "POST" { "{}" } else { "" };
            let mut req = format!(
                "{method} {uri} HTTP/1.1\r\nHost: lucina-agentd\r\nConnection: close\r\nAccept: application/json\r\n"
            );
            if let Some(o) = origin {
                req.push_str(&format!("X-Lucina-Origin: {o}\r\n"));
            }
            if !body_str.is_empty() {
                req.push_str("Content-Type: application/json\r\n");
                req.push_str(&format!("Content-Length: {}\r\n", body_str.len()));
            }
            req.push_str("\r\n");
            req.push_str(body_str);
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.unwrap();
            let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            let head = String::from_utf8_lossy(&raw[..split]);
            let status: u16 = head
                .lines()
                .next()
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse()
                .unwrap();
            let body: Value = serde_json::from_slice(&raw[split + 4..]).unwrap_or(Value::Null);
            (status, body)
        }
    };

    // Non-owner is refused 403 OWNER_ONLY on both listing and refresh.
    let (st, body) = call_unix("GET", "/providers/antigravity/accounts", Some("mcp:tok1")).await;
    assert_eq!(st, 403, "{body}");
    assert_eq!(body["error"]["code"], "OWNER_ONLY");

    let (st, body) = call_unix(
        "POST",
        "/providers/antigravity/accounts/refresh",
        Some("mcp:tok1"),
    )
    .await;
    assert_eq!(st, 403, "{body}");

    // Owner refresh populates usage & models and returns all required fields.
    let (st, body) = call_unix("POST", "/providers/antigravity/accounts/refresh", None).await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["summary"]["total"], 2);
    assert_eq!(body["summary"]["freeNow"], 1);
    assert!(body["summary"]["earliestRenewal"].is_string());

    let alpha = body["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "acct-a")
        .unwrap();
    for key in [
        "id",
        "label",
        "email",
        "signedIn",
        "preferred",
        "isHostProfile",
        "addedAt",
        "lastUsed",
        "running",
        "runsThisWeek",
        "held",
        "models",
        "usage",
    ] {
        assert!(alpha.get(key).is_some(), "missing field `{key}` in {alpha}");
    }
    assert_eq!(alpha["preferred"], true);
    assert_eq!(alpha["isHostProfile"], false);
    assert_eq!(alpha["runsThisWeek"], 1);
    assert!(!alpha["models"].as_array().unwrap().is_empty());
    assert_eq!(alpha["usage"]["stale"], false);

    // `lagent accounts dirs` lists only signed-in, non-held accounts (acct-a, not held acct-b).
    let (dirs_text, _) = format_account_dirs(&body);
    assert_eq!(dirs_text, "acct-a antigravity-cli-acct-a");

    // `GET /providers` shows Antigravity summary -> "1 of 2 accounts free".
    let (st, providers) = call_unix("GET", "/providers", None).await;
    assert_eq!(st, 200);
    let agy_prov = providers
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "antigravity")
        .unwrap();
    assert_eq!(provider_accounts_cell(agy_prov), "1 of 2 accounts free");

    // `GET /agents/items` shows modeId (`full`).
    let (st, items) = call_unix("GET", "/agents/items", None).await;
    assert_eq!(st, 200);
    let found = items["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == agent.id)
        .unwrap();
    assert_eq!(found["modeId"], "full");

    // Verify `lagent` CLI commands end-to-end against the socket (`accounts`, `accounts --json`,
    // `accounts dirs`, `providers`, `ls`).
    let run_lagent = |args: &[&str]| {
        let sock = sock.clone();
        let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        tokio::task::spawn_blocking(move || {
            std::process::Command::new(LAGENT)
                .args(&args)
                .env("LUCINA_AGENTD_SOCKET", &sock)
                .output()
                .unwrap()
        })
    };
    let out_accounts = run_lagent(&["accounts"]).await.unwrap();
    assert!(
        out_accounts.status.success(),
        "{}",
        String::from_utf8_lossy(&out_accounts.stderr)
    );
    let accounts_txt = String::from_utf8_lossy(&out_accounts.stdout);
    assert!(
        accounts_txt.contains("Alpha") && accounts_txt.contains("85%"),
        "{accounts_txt}"
    );

    let out_dirs = run_lagent(&["accounts", "dirs"]).await.unwrap();
    assert!(out_dirs.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_dirs.stdout).trim(),
        "acct-a antigravity-cli-acct-a"
    );

    let out_prov = run_lagent(&["providers"]).await.unwrap();
    assert!(out_prov.status.success());
    let prov_txt = String::from_utf8_lossy(&out_prov.stdout);
    assert!(prov_txt.contains("1 of 2 accounts free"), "{prov_txt}");

    let out_ls = run_lagent(&["ls"]).await.unwrap();
    assert!(out_ls.status.success());
    let ls_txt = String::from_utf8_lossy(&out_ls.stdout);
    assert!(
        ls_txt.contains("antigravity@Alpha") && ls_txt.contains("full"),
        "lagent ls must show account label beside provider and mode: {ls_txt}"
    );

    server.abort();
}

/// 16. Temporary rate limit retries on the same account (without holding it or failing over),
/// and `lagent accounts add` takes no positional code argument (code comes from stdin only).
#[tokio::test]
async fn rate_limit_retries_same_account_and_accounts_add_takes_no_code_arg() {
    let dir = scratch_dir();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    setup_profile(
        &home,
        "antigravity-cli-acct-a",
        Some("a@example.com"),
        json!({"log_email": "a@example.com", "quota_mode": "rate_limit_once"}),
    );
    write_manifest(
        &home,
        Some("acct-a"),
        json!([
            {"id": "acct-a", "label": "Alpha", "email": "a@example.com", "appDataDir": "antigravity-cli-acct-a", "signedIn": true, "active": true, "isDefault": false}
        ]),
    );

    let (_, clock) = fixed_clock(t0());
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
            account: Some("acct-a".into()),
            cwd: work.display().to_string(),
            prompt: Some("retry me".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let wait = wait_json(&mgr, &snap.id).await;
    assert_eq!(wait["status"], "idle", "{wait}");
    assert_eq!(wait["final"]["labels"][ACCOUNT_ID_LABEL], "acct-a");
    let view = agy.pool().list_view(true).unwrap();
    assert!(
        view.accounts[0].held.is_none(),
        "temporary rate limit must not hold the account"
    );

    // `lagent accounts add` refuses a positional code argument (must come from stdin only).
    let bad = tokio::task::spawn_blocking(|| {
        std::process::Command::new(LAGENT)
            .args(["accounts", "add", "SHOULD_NOT_BE_AN_ARG"])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        !bad.status.success(),
        "accounts add must refuse positional code arg"
    );
}
