//! Integration tests for [`FallbackModel`].
//!
//! All tests use scripted in-memory models — no real `qodercli`, no network.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lucina_llm::{
    ChatModel, ChatRequest, ChatResponse, FallbackModel, LlmError, Message, ScriptedModel,
    PAYMENT_COOLDOWN,
};

mod support;

fn req(model: Option<&str>) -> ChatRequest {
    ChatRequest {
        model: model.map(str::to_owned),
        messages: vec![Message::user("hi")],
        ..ChatRequest::default()
    }
}

fn fallback(primary: Arc<ScriptedModel>, backup: Arc<ScriptedModel>) -> FallbackModel {
    FallbackModel::new(
        primary as Arc<dyn ChatModel>,
        backup as Arc<dyn ChatModel>,
        "primary".into(),
        "backup".into(),
    )
    .with_cooldowns(
        Duration::from_millis(80),
        Duration::from_millis(400),
        Duration::from_millis(40),
        Duration::from_millis(20),
    )
}

// ---------------------------------------------------------------- should_fallback

#[test]
fn should_fallback_covers_all_recoverable_cases() {
    use lucina_llm::should_fallback;

    macro_rules! assert_some {
        ($e:expr) => {
            assert!(should_fallback(&$e).is_some(), "{:?}", $e)
        };
    }
    macro_rules! assert_none {
        ($e:expr) => {
            assert!(should_fallback(&$e).is_none(), "{:?}", $e)
        };
    }
    for code in [401u16, 402, 403] {
        assert_some!(LlmError::Status {
            status: code,
            body: String::new()
        });
    }
    assert_some!(LlmError::NoKey);
    assert_some!(LlmError::Status {
        status: 429,
        body: String::new()
    });
    for code in [500u16, 502, 503, 599] {
        assert_some!(LlmError::Status {
            status: code,
            body: String::new()
        });
    }
    assert_some!(LlmError::Timeout);
    assert_some!(LlmError::Transport("x".into()));
    // Non-recoverable:
    for code in [400u16, 404, 422] {
        assert_none!(LlmError::Status {
            status: code,
            body: String::new()
        });
    }
    assert_none!(LlmError::Decode("bad json".into()));
}

// ---------------------------------------------------------------- 402 -> backup succeeds

#[tokio::test]
async fn primary_402_falls_back_to_backup() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Status {
        status: 402,
        body: "no credit".into(),
    }));
    backup.push_text("backup answer");
    let fb = fallback(primary.clone(), backup.clone());
    let r = fb.complete(req(Some("deepseek-flash"))).await.unwrap();
    assert_eq!(r.message.text(), "backup answer");
    // CRITICAL: backup must receive model=None so primary model names never reach Qoder.
    let last = backup.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.model, None, "primary model name leaked to backup");
}

// ---------------------------------------------------------------- cooldown skips primary

#[tokio::test]
async fn cooldown_skips_primary_on_next_call() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Status {
        status: 402,
        body: "no credit".into(),
    }));
    backup.push_text("b1");
    backup.push_text("b2");
    let fb = fallback(primary.clone(), backup.clone());
    // First call: primary fails, backup called.
    fb.complete(req(None)).await.unwrap();
    assert_eq!(primary.request_count(), 1);
    // Second call during cooldown: primary is NOT tried; goes directly to backup.
    fb.complete(req(None)).await.unwrap();
    assert_eq!(
        primary.request_count(),
        1,
        "primary should be skipped during cooldown"
    );
    assert_eq!(backup.request_count(), 2);
}

// ---------------------------------------------------------------- cooldown expiry re-probes primary

#[tokio::test]
async fn cooldown_expiry_reprobes_primary() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    // 401 triggers the fatal cooldown (80 ms in tests); a 402 now waits a day (TC-C038).
    primary.push(Err(LlmError::Status {
        status: 401,
        body: "bad key".into(),
    }));
    backup.push_text("b1");
    // After cooldown: primary succeeds.
    primary.push_text("primary recovered");
    let fb = fallback(primary.clone(), backup.clone());
    fb.complete(req(None)).await.unwrap(); // triggers cooldown
    tokio::time::sleep(Duration::from_millis(100)).await;
    let r = fb.complete(req(None)).await.unwrap();
    assert_eq!(r.message.text(), "primary recovered");
    assert_eq!(primary.request_count(), 2);
}

// ---------------------------------------------------------------- other fallback triggers

#[tokio::test]
async fn rate_limit_falls_back() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Status {
        status: 429,
        body: "slow down".into(),
    }));
    backup.push_text("ok");
    let fb = fallback(primary, backup);
    assert_eq!(fb.complete(req(None)).await.unwrap().message.text(), "ok");
}

#[tokio::test]
async fn server_5xx_falls_back() {
    for code in [500u16, 502, 503, 550] {
        let p = Arc::new(ScriptedModel::new());
        let b = Arc::new(ScriptedModel::new());
        p.push(Err(LlmError::Status {
            status: code,
            body: "down".into(),
        }));
        b.push_text("ok");
        let fb = fallback(p, b);
        assert_eq!(
            fb.complete(req(None)).await.unwrap().message.text(),
            "ok",
            "{code}"
        );
    }
}

#[tokio::test]
async fn timeout_falls_back() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Timeout));
    backup.push_text("ok");
    let fb = fallback(primary, backup);
    assert_eq!(fb.complete(req(None)).await.unwrap().message.text(), "ok");
}

#[tokio::test]
async fn transport_falls_back() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Transport("connection refused".into())));
    backup.push_text("ok");
    let fb = fallback(primary, backup);
    assert_eq!(fb.complete(req(None)).await.unwrap().message.text(), "ok");
}

#[tokio::test]
async fn no_key_falls_back() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::NoKey));
    backup.push_text("ok");
    let fb = fallback(primary, backup);
    assert_eq!(fb.complete(req(None)).await.unwrap().message.text(), "ok");
}

// ---------------------------------------------------------------- non-fallback errors

#[tokio::test]
async fn bad_request_does_not_fall_back() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Status {
        status: 400,
        body: "bad request".into(),
    }));
    let fb = fallback(primary, backup.clone());
    let err = fb.complete(req(None)).await.unwrap_err();
    assert!(
        matches!(&err, LlmError::Status { status: 400, .. }),
        "{err}"
    );
    assert_eq!(
        backup.request_count(),
        0,
        "backup must not be called for 400"
    );
}

#[tokio::test]
async fn decode_error_does_not_fall_back() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Decode("bad json".into())));
    let fb = fallback(primary, backup.clone());
    let err = fb.complete(req(None)).await.unwrap_err();
    assert!(matches!(err, LlmError::Decode(_)), "{err}");
    assert_eq!(backup.request_count(), 0);
}

// ---------------------------------------------------------------- both fail

#[tokio::test]
async fn both_fail_returns_primary_error() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Status {
        status: 402,
        body: "primary out of credit".into(),
    }));
    backup.push(Err(LlmError::Status {
        status: 402,
        body: "backup also broke".into(),
    }));
    let fb = fallback(primary, backup);
    let err = fb.complete(req(None)).await.unwrap_err();
    // Must be the *primary* error, not the backup error.
    assert!(
        matches!(&err, LlmError::Status { status: 402, body } if body.contains("primary")),
        "{err}"
    );
}

// ---------------------------------------------------------------- streaming

#[tokio::test]
async fn streaming_error_before_delta_falls_back() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    // ScriptedModel.complete_streaming uses the default (calls complete then emits the text),
    // so an Err response is emitted before any delta.
    primary.push(Err(LlmError::Status {
        status: 402,
        body: "no credit".into(),
    }));
    backup.push_text("streamed ok");
    let fb = fallback(primary, backup);
    let mut got = String::new();
    let r = fb
        .complete_streaming(req(None), &mut |d| got.push_str(d))
        .await
        .unwrap();
    assert_eq!(r.message.text(), "streamed ok");
    assert_eq!(got, "streamed ok");
}

#[tokio::test]
async fn streaming_error_after_delta_does_not_fall_back() {
    struct EmitsThenFails {
        calls: Mutex<usize>,
    }

    #[async_trait::async_trait]
    impl ChatModel for EmitsThenFails {
        async fn complete(&self, _: ChatRequest) -> Result<ChatResponse, LlmError> {
            Err(LlmError::Status {
                status: 402,
                body: "no credit".into(),
            })
        }
        async fn complete_streaming(
            &self,
            _: ChatRequest,
            on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
        ) -> Result<ChatResponse, LlmError> {
            *self.calls.lock().unwrap() += 1;
            on_delta("some text ");
            Err(LlmError::Status {
                status: 402,
                body: "no credit".into(),
            })
        }
    }

    let primary = Arc::new(EmitsThenFails {
        calls: Mutex::new(0),
    });
    let backup = Arc::new(ScriptedModel::new());
    backup.push_text("should not appear");
    let fb = FallbackModel::new(
        primary as Arc<dyn ChatModel>,
        backup.clone() as Arc<dyn ChatModel>,
        "primary".into(),
        "backup".into(),
    );
    let mut got = String::new();
    let e = fb
        .complete_streaming(req(None), &mut |d| got.push_str(d))
        .await
        .unwrap_err();
    assert!(matches!(&e, LlmError::Status { status: 402, .. }), "{e}");
    assert_eq!(got, "some text ");
    assert_eq!(
        backup.request_count(),
        0,
        "backup must not be called after a delta was emitted"
    );
}

// ---------------------------------------------------------------- the payment rule (TC-C038)

/// A 402 is not a blip: it keeps an explicitly chosen paid primary out for a day, and the other
/// error kinds keep the cooldowns they always had.
#[test]
fn a_payment_error_is_out_for_a_day_and_the_rest_are_not() {
    use lucina_llm::should_fallback;

    let status = |code: u16| LlmError::Status {
        status: code,
        body: String::new(),
    };
    assert_eq!(should_fallback(&status(402)), Some(PAYMENT_COOLDOWN));
    assert_eq!(PAYMENT_COOLDOWN, Duration::from_secs(24 * 60 * 60));
    assert_eq!(
        should_fallback(&status(401)),
        Some(Duration::from_secs(300))
    );
    assert_eq!(
        should_fallback(&status(403)),
        Some(Duration::from_secs(300))
    );
    assert_eq!(
        should_fallback(&LlmError::NoKey),
        Some(Duration::from_secs(300))
    );
    assert_eq!(should_fallback(&status(429)), Some(Duration::from_secs(60)));
    assert_eq!(should_fallback(&status(503)), Some(Duration::from_secs(60)));
    assert_eq!(
        should_fallback(&LlmError::Timeout),
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        should_fallback(&LlmError::Transport("x".into())),
        Some(Duration::from_secs(30))
    );
}

/// Out for the whole window (not just the 24 s the other fallbacks get in this file's helper),
/// announced once, and retried when the day is up — here the shortened window.
#[tokio::test]
async fn paid_primary_402_stays_out_and_is_announced_once() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Status {
        status: 402,
        body: "insufficient credits".into(),
    }));
    for i in 1..=3 {
        backup.push_text(&format!("free answer {i}"));
    }
    let fb = fallback(primary.clone(), backup.clone());

    let ((), announced) = support::with_target_count("lucina_llm::payment", async {
        fb.complete(req(None)).await.unwrap();
        // Past the fatal/status/transient windows this file's helper uses; still inside payment's.
        tokio::time::sleep(Duration::from_millis(150)).await;
        fb.complete(req(None)).await.unwrap();
        fb.complete(req(None)).await.unwrap();
    })
    .await;

    assert_eq!(announced, 1, "one line per outage, not one per call");
    assert_eq!(
        primary.request_count(),
        1,
        "the paid primary is skipped, not probed"
    );
    assert_eq!(backup.request_count(), 3);
    let s = fb.snapshot();
    assert!(s.active && s.payment_cooldown, "{s:?}");
    assert!(
        s.primary_down_for_secs.is_some(),
        "the health route keeps the remaining time: {s:?}"
    );

    // The day is up (400 ms here): the primary is tried again, and an answer clears the state.
    tokio::time::sleep(Duration::from_millis(300)).await;
    primary.push_text("credits bought back");
    assert_eq!(
        fb.complete(req(None)).await.unwrap().message.text(),
        "credits bought back"
    );
    assert!(!fb.snapshot().payment_cooldown);
}

/// A 401 is an auth refusal, not an empty wallet: it must not get the day-long treatment.
#[tokio::test]
async fn auth_error_keeps_the_short_cooldown() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Status {
        status: 401,
        body: "bad key".into(),
    }));
    backup.push_text("free answer");
    backup.push_text("free answer again");
    primary.push_text("key fixed");
    let fb = fallback(primary.clone(), backup.clone());
    fb.complete(req(None)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        fb.complete(req(None)).await.unwrap().message.text(),
        "key fixed"
    );
    assert_eq!(primary.request_count(), 2);
    assert!(!fb.snapshot().payment_cooldown);
}

// ---------------------------------------------------------------- snapshot

#[tokio::test]
async fn snapshot_reports_cooldown_state() {
    let primary = Arc::new(ScriptedModel::new());
    let backup = Arc::new(ScriptedModel::new());
    primary.push(Err(LlmError::Status {
        status: 402,
        body: "no credit".into(),
    }));
    backup.push_text("ok");
    backup.push_text("ok2");
    let fb = fallback(primary, backup);
    // Before any call: not active.
    let s = fb.snapshot();
    assert!(!s.active);
    // After primary failure + cooldown: active.
    fb.complete(req(None)).await.unwrap();
    let s = fb.snapshot();
    assert!(s.active);
    assert_eq!(s.backup, "backup");
    assert_eq!(s.primary_calls, 0);
    assert_eq!(s.fallback_calls, 1);
    assert!(s.last_reason.as_deref().unwrap_or("").contains("402"));
}
