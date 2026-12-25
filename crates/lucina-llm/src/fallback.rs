//! Routes to a backup model when a paid primary fails in a recoverable way.
//!
//! [`FallbackModel`] wraps the primary [`ChatModel`] and a backup [`ChatModel`].  It is only built
//! when the owner named a paid provider (`LUCINA_MODEL_PROVIDER=deepseek` or `mistral`); the default
//! turn runs on [`FreeChain`](crate::FreeChain), which holds free models alone.  When the primary
//! returns an error covered by [`should_fallback`] the call is re-routed to the backup, and the
//! primary is placed on a cooldown so subsequent calls skip it directly.  When routing to the backup
//! the request's `model` field is always set to `None`, so primary-specific model names (e.g.
//! `"deepseek-flash"`) are never passed to Qoder.
//!
//! **A payment error is not a blip.** An explicit paid primary that answers 402 (out of credit)
//! stays out for [`PAYMENT_COOLDOWN`] (24 h) rather than the 300 s an auth refusal gets: the owner's
//! key is not refilled by waiting five minutes, and every retry that fails is a paid request the
//! turn does not need. The event is logged once, with how long it waits, and `/health` keeps the
//! remaining seconds in [`FallbackSnapshot::primary_down_for_secs`]. Other errors keep their cooldowns.
//!
//! For streaming calls the backup is only tried when the primary failed before any content delta
//! was emitted: text the caller has already heard cannot be taken back.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::{ChatModel, ChatRequest, ChatResponse, LlmError};

/// How long a paid primary that answered 402 stays out (TC-C038): a day, not five minutes.
pub const PAYMENT_COOLDOWN: Duration = Duration::from_secs(24 * 60 * 60);

/// Whether `err` warrants falling back, and how long the primary should be considered down.
///
/// Returns `None` for errors that should be surfaced to the caller (bad requests, decode errors).
pub fn should_fallback(err: &LlmError) -> Option<Duration> {
    match err {
        LlmError::Status { status: 402, .. } => Some(PAYMENT_COOLDOWN),
        LlmError::Status {
            status: 401 | 403, ..
        }
        | LlmError::NoKey => Some(Duration::from_secs(300)),
        LlmError::Status { status: 429, .. }
        | LlmError::Status {
            status: 500..=599, ..
        } => Some(Duration::from_secs(60)),
        LlmError::Timeout | LlmError::Transport(_) => Some(Duration::from_secs(30)),
        _ => None,
    }
}

#[derive(Default)]
struct FallbackState {
    primary_down_until: Option<Instant>,
    last_reason: Option<String>,
    /// Set with the line that announces it, so a payment error logs once and not once per call.
    payment: Option<Instant>,
    primary_calls: u64,
    fallback_calls: u64,
}

/// A point-in-time snapshot of the fallback state, exposed on `/health`.
#[derive(Clone, Debug, Serialize)]
pub struct FallbackSnapshot {
    pub backup: String,
    pub active: bool,
    pub primary_down_for_secs: Option<u64>,
    pub last_reason: Option<String>,
    /// The primary answered a payment error: it is out until `retry_in_secs`, and the key needs
    /// the owner (TC-C038).
    pub payment_cooldown: bool,
    pub primary_calls: u64,
    pub fallback_calls: u64,
}

/// Wraps a primary and a backup [`ChatModel`], routing to the backup when the primary fails.
pub struct FallbackModel {
    primary: Arc<dyn ChatModel>,
    backup: Arc<dyn ChatModel>,
    primary_name: String,
    backup_name: String,
    state: Mutex<FallbackState>,
    cooldown_fatal: Duration,
    cooldown_payment: Duration,
    cooldown_status: Duration,
    cooldown_transient: Duration,
}

impl std::fmt::Debug for FallbackModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FallbackModel")
            .field("primary", &self.primary_name)
            .field("backup", &self.backup_name)
            .finish()
    }
}

impl FallbackModel {
    pub fn new(
        primary: Arc<dyn ChatModel>,
        backup: Arc<dyn ChatModel>,
        primary_name: String,
        backup_name: String,
    ) -> Self {
        Self {
            primary,
            backup,
            primary_name,
            backup_name,
            state: Mutex::new(FallbackState::default()),
            cooldown_fatal: Duration::from_secs(300),
            cooldown_payment: PAYMENT_COOLDOWN,
            cooldown_status: Duration::from_secs(60),
            cooldown_transient: Duration::from_secs(30),
        }
    }

    /// Override the four cooldown durations (tests use short values).
    pub fn with_cooldowns(
        mut self,
        fatal: Duration,
        payment: Duration,
        status: Duration,
        transient: Duration,
    ) -> Self {
        self.cooldown_fatal = fatal;
        self.cooldown_payment = payment;
        self.cooldown_status = status;
        self.cooldown_transient = transient;
        self
    }

    pub fn snapshot(&self) -> FallbackSnapshot {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let down_for = state
            .primary_down_until
            .filter(|until| now < *until)
            .map(|until| until.duration_since(now).as_secs());
        FallbackSnapshot {
            backup: self.backup_name.clone(),
            active: down_for.is_some(),
            primary_down_for_secs: down_for,
            last_reason: state.last_reason.clone(),
            payment_cooldown: state.payment.is_some_and(|until| now < until),
            primary_calls: state.primary_calls,
            fallback_calls: state.fallback_calls,
        }
    }

    fn is_payment(err: &LlmError) -> bool {
        matches!(err, LlmError::Status { status: 402, .. })
    }

    fn cooldown_for(&self, err: &LlmError) -> Duration {
        match err {
            LlmError::Status { status: 402, .. } => self.cooldown_payment,
            LlmError::Status {
                status: 401 | 403, ..
            }
            | LlmError::NoKey => self.cooldown_fatal,
            LlmError::Status { status: 429, .. }
            | LlmError::Status {
                status: 500..=599, ..
            } => self.cooldown_status,
            _ => self.cooldown_transient,
        }
    }

    fn in_cooldown(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .primary_down_until
            .is_some_and(|until| Instant::now() < until)
    }

    fn record_primary_ok(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.primary_down_until = None;
        s.last_reason = None;
        s.payment = None;
        s.primary_calls += 1;
    }

    fn record_fallback_trigger(&self, err: &LlmError) {
        let cd = self.cooldown_for(err);
        let now = Instant::now();
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.primary_down_until = Some(now + cd);
        s.last_reason = Some(err.code());
        // One line per outage, not one per call: while a payment cooldown is open the next 402
        // would say the same thing, and the calls do not reach the primary in that time anyway.
        if Self::is_payment(err) && !s.payment.is_some_and(|until| now < until) {
            s.payment = Some(now + cd);
            tracing::warn!(
                target: "lucina_llm::payment",
                primary = %self.primary_name,
                backup = %self.backup_name,
                error = err.code(),
                retry_in_secs = cd.as_secs(),
                "paid primary is out of credit: the free models answer until then"
            );
        }
    }

    fn record_backup_call(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fallback_calls += 1;
    }

    /// Always clears `model` so primary model names never reach the backup.
    async fn call_backup(&self, request: ChatRequest) -> Result<ChatResponse, LlmError> {
        let mut req = request;
        req.model = None;
        let r = self.backup.complete(req).await;
        if r.is_ok() {
            self.record_backup_call();
        }
        r
    }

    async fn call_backup_streaming(
        &self,
        request: ChatRequest,
        on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
    ) -> Result<ChatResponse, LlmError> {
        let mut req = request;
        req.model = None;
        let r = self.backup.complete_streaming(req, on_delta).await;
        if r.is_ok() {
            self.record_backup_call();
        }
        r
    }
}

#[async_trait::async_trait]
impl ChatModel for FallbackModel {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse, LlmError> {
        if self.in_cooldown() {
            return self.call_backup(request).await;
        }
        match self.primary.complete(request.clone()).await {
            Ok(r) => {
                self.record_primary_ok();
                Ok(r)
            }
            Err(e) => {
                if should_fallback(&e).is_none() {
                    return Err(e);
                }
                tracing::warn!(
                    error = e.code(),
                    primary = %self.primary_name,
                    backup  = %self.backup_name,
                    "primary failed, routing to backup"
                );
                self.record_fallback_trigger(&e);
                match self.call_backup(request).await {
                    Ok(r) => Ok(r),
                    Err(be) => {
                        tracing::warn!(
                            error = be.code(),
                            backup = %self.backup_name,
                            "backup also failed"
                        );
                        Err(e)
                    }
                }
            }
        }
    }

    async fn complete_streaming(
        &self,
        request: ChatRequest,
        on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
    ) -> Result<ChatResponse, LlmError> {
        if self.in_cooldown() {
            return self.call_backup_streaming(request, on_delta).await;
        }
        let mut emitted = false;
        let result = {
            let mut forward = |d: &str| {
                if !d.is_empty() {
                    emitted = true;
                }
                on_delta(d);
            };
            self.primary
                .complete_streaming(request.clone(), &mut forward)
                .await
        };
        match result {
            Ok(r) => {
                self.record_primary_ok();
                Ok(r)
            }
            Err(e) => {
                if emitted || should_fallback(&e).is_none() {
                    return Err(e);
                }
                tracing::warn!(
                    error = e.code(),
                    primary = %self.primary_name,
                    backup  = %self.backup_name,
                    "primary streaming failed before any delta, routing to backup"
                );
                self.record_fallback_trigger(&e);
                match self.call_backup_streaming(request, on_delta).await {
                    Ok(r) => Ok(r),
                    Err(be) => {
                        tracing::warn!(
                            error = %be,
                            backup = %self.backup_name,
                            "backup streaming also failed"
                        );
                        Err(e)
                    }
                }
            }
        }
    }
}
