//! A bounded wait for a busy local model (LA-C064, TURN-14).
//!
//! The local text model answers HTTP 503 "GPU is busy" while another job holds the card. [`BusyWaitModel`]
//! wraps the model a turn asks and, only when that model is local, waits and asks again instead of handing
//! the 503 to the turn. The wait holds no vision lock and no vision use: it is a sleep inside the model
//! call, so a turn that is cancelled or runs out of time drops it with the call.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lucina_llm::{ChatModel, ChatRequest, ChatResponse, LlmError};

/// The longest pause between two asks.
const LONGEST_BACKOFF: Duration = Duration::from_secs(5);

/// The model of the turn, with the wait for a busy local model (see the module).
pub struct BusyWaitModel {
    inner: Arc<dyn ChatModel>,
    local: bool,
    /// How long one call may keep asking, counted from its first ask. The caller passes the smaller of the
    /// configured wait and the turn's deadline.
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

    /// How long to pause after this failure, or `None` when it is not one to wait out: only a 503, only
    /// from a local model, and only while the bound has time left.
    fn pause(&self, error: &LlmError, since: Instant, backoff: &mut Duration) -> Option<Duration> {
        if !self.local || !matches!(error, LlmError::Status { status: 503, .. }) {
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
        let since = Instant::now();
        let mut backoff = self.first_backoff;
        loop {
            let error = match self.inner.complete(request.clone()).await {
                Ok(r) => return Ok(r),
                Err(e) => e,
            };
            let Some(pause) = self.pause(&error, since, &mut backoff) else {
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
            let Some(pause) = self.pause(&error, since, &mut backoff) else {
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
        let r = m.complete(ChatRequest::default()).await.unwrap();
        assert_eq!(r.message.text(), "answer");
        assert_eq!(inner.calls(), 4);
    }

    #[tokio::test]
    async fn the_wait_gives_up_at_the_bound_with_the_original_503() {
        let inner = Flaky::new(usize::MAX, 503);
        let m = wrapped(inner.clone(), true, 300);
        let start = Instant::now();
        let e = m.complete(ChatRequest::default()).await.unwrap_err();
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
        let e = m.complete(ChatRequest::default()).await.unwrap_err();
        assert_eq!(status(&e), Some(503));
        assert_eq!(inner.calls(), 1);
    }

    #[tokio::test]
    async fn another_status_is_not_retried() {
        for code in [400u16, 429, 500, 502] {
            let inner = Flaky::new(3, code);
            let m = wrapped(inner.clone(), true, 5_000);
            let e = m.complete(ChatRequest::default()).await.unwrap_err();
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
            .complete_streaming(ChatRequest::default(), &mut |d| got.push_str(d))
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
            .complete_streaming(ChatRequest::default(), &mut |d| got.push_str(d))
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
        let r = tokio::time::timeout(
            Duration::from_millis(200),
            m.complete(ChatRequest::default()),
        )
        .await;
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
