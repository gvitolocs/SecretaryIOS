//! A bounded wait for a busy local model (LA-C064, TURN-14).
//!
//! The local text model answers HTTP 503 "GPU is busy" while another job holds the card. [`BusyWaitModel`]
//! wraps the model a turn asks and, only when that model is local, waits and asks again instead of handing
//! the 503 to the turn. Only the gateway's busy answer is waited out (any other 503 is told at once), only
//! for the owner's turn (see [`waits_for`]). The wait holds no vision lock and no vision use: it is a sleep
//! inside the model call, so a turn that is cancelled or runs out of time drops it with the call.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lucina_llm::{ChatModel, ChatRequest, ChatResponse, LlmError};

/// The longest pause between two asks.
const LONGEST_BACKOFF: Duration = Duration::from_secs(5);

/// The purposes of the owner's turn: the intent classifier, the plan, the replies and the tool loop.
/// Every other caller (HTTP routing, video reports, share extraction, shopping names, a model try) has no
/// turn deadline of its own and never waits.
pub fn waits_for(purpose: &str) -> bool {
    matches!(
        purpose,
        "intent" | "plan" | "reply" | "heavy-reply" | "agent"
    )
}

/// The longest one call keeps asking: the configured wait, kept inside the turn's deadline (at most half of
/// it), so that when it runs out the caller still has time to answer with the 503 instead of meeting the
/// deadline.
pub fn bound_for(wait: Duration, turn_deadline: Duration) -> Duration {
    wait.min(turn_deadline / 2)
}

/// The gateway's busy answer: a 503 whose body says the GPU is busy. Any other 503 (a model that is down, a
/// proxy, a lease held for another reason) is an answer the turn should see at once.
pub(crate) fn gpu_is_busy(error: &LlmError) -> bool {
    matches!(error, LlmError::Status { status: 503, body } if body.to_ascii_lowercase().contains("gpu is busy"))
}

/// The model of the turn, with the wait for a busy local model (see the module).
pub struct BusyWaitModel {
    inner: Arc<dyn ChatModel>,
    local: bool,
    /// How long one call may keep asking, counted from its first ask. The caller passes [`bound_for`].
    bound: Duration,
    first_backoff: Duration,
}

impl BusyWaitModel {
    pub fn new(inner: Arc<dyn ChatModel>, local: bool, bound: Duration) -> Self {
        Self {
            inner,
            local,
            bound,
            first_backoff: Duration::from_millis(500),
        }
    }

    /// How long to pause after this failure, or `None` when it is not one to wait out: only the gateway's
    /// busy answer, only from a local model, only for the owner's turn, and only while the bound has time left.
    fn pause(
        &self,
        purpose: &str,
        error: &LlmError,
        since: Instant,
        backoff: &mut Duration,
    ) -> Option<Duration> {
        if !self.local || !waits_for(purpose) || !gpu_is_busy(error) {
            return None;
        }
        let left = self
            .bound
            .checked_sub(since.elapsed())
            .filter(|d| !d.is_zero())?;
        let pause = (*backoff).min(left);
        *backoff = (*backoff * 2).min(LONGEST_BACKOFF);
        Some(pause)
    }
}

#[async_trait::async_trait]
impl ChatModel for BusyWaitModel {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse, LlmError> {
        let purpose = request.purpose;
        let since = Instant::now();
        let mut backoff = self.first_backoff;
        loop {
            let error = match self.inner.complete(request.clone()).await {
                Ok(r) => return Ok(r),
                Err(e) => e,
            };
            let Some(pause) = self.pause(purpose, &error, since, &mut backoff) else {
                return Err(error);
            };
            tracing::info!(
                wait_ms = pause.as_millis() as u64,
                "the local model is busy; asking again"
            );
            tokio::time::sleep(pause).await;
        }
    }

    /// Asked again only while nothing was delivered: text the listener has heard cannot be taken back.
    async fn complete_streaming(
        &self,
        request: ChatRequest,
        on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
    ) -> Result<ChatResponse, LlmError> {
        let purpose = request.purpose;
        let since = Instant::now();
        let mut backoff = self.first_backoff;
        loop {
            let mut delivered = false;
            let result = {
                let mut forward = |d: &str| {
                    delivered |= !d.is_empty();
                    on_delta(d)
                };
                self.inner
                    .complete_streaming(request.clone(), &mut forward)
                    .await
            };
            let error = match result {
                Ok(r) => return Ok(r),
                Err(e) => e,
            };
            if delivered {
                return Err(error);
            }
            let Some(pause) = self.pause(purpose, &error, since, &mut backoff) else {
                return Err(error);
            };
            tracing::info!(
                wait_ms = pause.as_millis() as u64,
                "the local model is busy; asking again"
            );
            tokio::time::sleep(pause).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    /// Answers 503 (or `status`) for the first `busy` calls, then a text. A streaming call that is told to
    /// deliver `stream_first` gives that text out before it fails.
    struct Flaky {
        busy: usize,
        status: u16,
        calls: AtomicUsize,
        stream_first: Option<&'static str>,
    }

    impl Flaky {
        fn new(busy: usize, status: u16) -> Arc<Self> {
            Arc::new(Self {
                busy,
                status,
                calls: AtomicUsize::new(0),
                stream_first: None,
            })
        }
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
        fn answer(&self) -> Result<ChatResponse, LlmError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n < self.busy {
                return Err(LlmError::Status {
                    status: self.status,
                    body: "GPU is busy".into(),
                });
            }
            Ok(ChatResponse {
                message: lucina_llm::Message::assistant("answer"),
                finish_reason: Some("stop".into()),
                usage: None,
                model: "m".into(),
            })
        }
    }

    #[async_trait::async_trait]
    impl ChatModel for Flaky {
        async fn complete(&self, _: ChatRequest) -> Result<ChatResponse, LlmError> {
            self.answer()
        }
        async fn complete_streaming(
            &self,
            _: ChatRequest,
            on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
        ) -> Result<ChatResponse, LlmError> {
            let r = self.answer();
            if let (Some(text), Err(_)) = (self.stream_first, &r) {
                on_delta(text);
            }
            r
        }
    }

    fn turn() -> ChatRequest {
        ChatRequest {
            purpose: "plan",
            ..ChatRequest::default()
        }
    }

    fn wrapped(inner: Arc<Flaky>, local: bool, bound_ms: u64) -> BusyWaitModel {
        let mut m = BusyWaitModel::new(inner, local, Duration::from_millis(bound_ms));
        m.first_backoff = Duration::from_millis(10);
        m
    }

    fn status(e: &LlmError) -> Option<u16> {
        match e {
            LlmError::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    #[tokio::test]
    async fn the_wait_succeeds_when_the_model_frees_within_the_bound() {
        let inner = Flaky::new(3, 503);
        let m = wrapped(inner.clone(), true, 5_000);
        let r = m.complete(turn()).await.unwrap();
        assert_eq!(r.message.text(), "answer");
        assert_eq!(inner.calls(), 4);
    }

    #[tokio::test]
    async fn the_wait_gives_up_at_the_bound_with_the_original_503() {
        let inner = Flaky::new(usize::MAX, 503);
        let m = wrapped(inner.clone(), true, 300);
        let start = Instant::now();
        let e = m.complete(turn()).await.unwrap_err();
        let took = start.elapsed();
        assert_eq!(status(&e), Some(503), "{e}");
        assert!(took >= Duration::from_millis(250), "{took:?}");
        assert!(took < Duration::from_millis(1500), "{took:?}");
        assert!(inner.calls() > 2, "it tried again: {}", inner.calls());
    }

    #[tokio::test]
    async fn a_remote_model_is_not_retried() {
        let inner = Flaky::new(3, 503);
        let m = wrapped(inner.clone(), false, 5_000);
        let e = m.complete(turn()).await.unwrap_err();
        assert_eq!(status(&e), Some(503));
        assert_eq!(inner.calls(), 1);
    }

    #[tokio::test]
    async fn another_status_is_not_retried() {
        for code in [400u16, 429, 500, 502] {
            let inner = Flaky::new(3, code);
            let m = wrapped(inner.clone(), true, 5_000);
            let e = m.complete(turn()).await.unwrap_err();
            assert_eq!(status(&e), Some(code));
            assert_eq!(inner.calls(), 1, "{code}");
        }
    }

    #[tokio::test]
    async fn a_stream_is_retried_while_nothing_was_delivered() {
        let inner = Flaky::new(2, 503);
        let m = wrapped(inner.clone(), true, 5_000);
        let mut got = String::new();
        let r = m
            .complete_streaming(turn(), &mut |d| got.push_str(d))
            .await
            .unwrap();
        assert_eq!(r.message.text(), "answer");
        assert_eq!(inner.calls(), 3);
    }

    #[tokio::test]
    async fn a_stream_is_not_retried_after_text_was_delivered() {
        let inner = Arc::new(Flaky {
            busy: 3,
            status: 503,
            calls: AtomicUsize::new(0),
            stream_first: Some("Hel"),
        });
        let m = wrapped(inner.clone(), true, 5_000);
        let mut got = String::new();
        let e = m
            .complete_streaming(turn(), &mut |d| got.push_str(d))
            .await
            .unwrap_err();
        assert_eq!(status(&e), Some(503));
        assert_eq!(inner.calls(), 1, "a second try would say the start twice");
        assert_eq!(got, "Hel");
    }

    #[tokio::test]
    async fn cancelling_the_turn_cancels_the_wait() {
        let inner = Flaky::new(usize::MAX, 503);
        let m = wrapped(inner.clone(), true, 60_000);
        let start = Instant::now();
        let r = tokio::time::timeout(Duration::from_millis(200), m.complete(turn())).await;
        assert!(r.is_err(), "still waiting when the turn gave up");
        assert!(start.elapsed() < Duration::from_secs(2));
        let calls = inner.calls();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            inner.calls(),
            calls,
            "nothing keeps asking after the cancel"
        );
    }
}

#[cfg(test)]
mod gateway_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Answers a 503 with `body` every time, counting the asks.
    struct Always503 {
        body: &'static str,
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl ChatModel for Always503 {
        async fn complete(&self, _: ChatRequest) -> Result<ChatResponse, LlmError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(LlmError::Status {
                status: 503,
                body: self.body.into(),
            })
        }
    }

    fn asking(purpose: &'static str) -> ChatRequest {
        ChatRequest {
            purpose,
            ..ChatRequest::default()
        }
    }

    async fn asks_for(body: &'static str, purpose: &'static str) -> usize {
        let inner = Arc::new(Always503 {
            body,
            calls: AtomicUsize::new(0),
        });
        let mut m = BusyWaitModel::new(inner.clone(), true, Duration::from_millis(300));
        m.first_backoff = Duration::from_millis(10);
        let e = m.complete(asking(purpose)).await.unwrap_err();
        assert!(matches!(e, LlmError::Status { status: 503, .. }), "{e}");
        inner.calls.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn only_the_gateways_busy_answer_is_waited_out() {
        assert!(asks_for("GPU is busy", "plan").await > 2);
        assert!(asks_for(r#"{"error":"the GPU is busy, try later"}"#, "plan").await > 2);
        for body in [
            "",
            "Service Unavailable",
            "upstream connect error",
            "the lease is held",
        ] {
            assert_eq!(asks_for(body, "plan").await, 1, "{body:?}");
        }
    }

    #[tokio::test]
    async fn only_the_owners_turn_waits() {
        for purpose in ["intent", "plan", "reply", "heavy-reply", "agent"] {
            assert!(asks_for("GPU is busy", purpose).await > 2, "{purpose}");
        }
        for purpose in [
            "",
            "decide",
            "yesno-reason",
            "youtube_report",
            "share_extract",
            "share_summary",
            "rich-reply",
            "shopping-item-names",
            "model_try",
        ] {
            assert_eq!(asks_for("GPU is busy", purpose).await, 1, "{purpose:?}");
        }
    }

    #[test]
    fn the_wait_ends_clearly_inside_the_turn_deadline() {
        let deadline = Duration::from_secs(90);
        let bound = bound_for(Duration::from_secs(90), deadline);
        assert!(bound <= deadline / 2, "{bound:?}");
        assert_eq!(
            bound_for(Duration::from_secs(10), deadline),
            Duration::from_secs(10)
        );
        assert_eq!(bound_for(Duration::ZERO, deadline), Duration::ZERO);
    }

    #[test]
    fn the_local_label_replaces_only_mistral() {
        let cfg = |dialect, base: &str| lucina_llm::DeepSeekConfig {
            base_url: base.into(),
            dialect,
            ..lucina_llm::DeepSeekConfig::default()
        };
        use lucina_llm::Dialect::{DeepSeek, Mistral};
        assert_eq!(
            cfg(Mistral, "http://127.0.0.1:11434/v1").provider_label(),
            "local"
        );
        assert_eq!(
            cfg(Mistral, "https://api.mistral.ai/v1").provider_label(),
            "mistral"
        );
        assert_eq!(
            cfg(DeepSeek, "http://127.0.0.1:11434/v1").provider_label(),
            "deepseek"
        );
        assert_eq!(
            cfg(DeepSeek, "https://api.deepseek.com").provider_label(),
            "deepseek"
        );
    }

    /// The model that answers decides, not the configured provider: a mistral setting without a key leaves
    /// something else answering (the free chain, since TC-C038), and a local mistral base URL must not
    /// make that count as local.
    #[tokio::test]
    async fn local_is_the_model_that_answers() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::Config::for_data_dir(dir.path());
        cfg.model_provider = crate::ModelProvider::Mistral;
        cfg.mistral.base_url = "http://127.0.0.1:11434/v1".into();
        cfg.mistral.key = lucina_llm::KeySource::None;
        cfg.deepseek.base_url = "https://api.deepseek.com".into();
        let st = crate::AppState::build(cfg, None).unwrap();
        assert!(
            !st.model_is_local,
            "Mistral never answers, and nothing local does"
        );

        let mut cfg = crate::Config::for_data_dir(dir.path());
        cfg.model_provider = crate::ModelProvider::Mistral;
        cfg.mistral.base_url = "http://127.0.0.1:11434/v1".into();
        cfg.mistral.key = lucina_llm::KeySource::Inline("k".into());
        let st = crate::AppState::build(cfg, None).unwrap();
        assert!(st.model_is_local, "a keyed local mistral answers");
    }
}
