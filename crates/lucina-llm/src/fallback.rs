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
//! **The day outlives the process.** A restart is how the owner's settings land, and a cooldown held in
//! memory alone would make every restart spend one more paid request on a key that was already seen to be
//! empty. So [`FallbackModel::with_payment_state`] keeps the deadline in one small file under the server's
//! data directory — the unix second the hold ends at and the error that opened it, written by replacing the
//! file, never appending to it — and a model built on that path starts the day where it was. A healthy
//! answer from the primary clears it.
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
    /// Where the payment cooldown is kept across a restart ([`Self::with_payment_state`]); `None` is memory
    /// only, which is what the tests that never restart use.
    payment_file: Option<std::path::PathBuf>,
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
            payment_file: None,
        }
    }

    /// Keep the day after a payment error in `path`, and read it back here: a server restart is how the
    /// owner's settings land, and a cooldown that lives only in memory makes every restart spend one more
    /// paid request on a key that was already seen to be empty (TC-C038, finding 8).
    ///
    /// The file is one line — the unix second the hold ends at, a tab, the error code that opened it — and
    /// it is written by replacing it, so a restart that lands mid-write sees either the old hold or the new
    /// one. Only the payment cooldown is kept: a 401 or a timeout is not worth a restart's attention. A hold
    /// whose time has run out is dropped on the floor, so a key the owner refilled is tried again.
    pub fn with_payment_state(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        let path = path.into();
        self.payment_file = Some(path.clone());
        self.load_payment_state(&path);
        self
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

    /// The wall-clock second now, or 0 when the clock is set before the epoch (a machine whose clock is
    /// wrong cannot hold a paid model out forever, and the free chain answers regardless).
    fn unix_now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// The kept hold, if the file says one: its end and the code that opened it. Anything unreadable is no
    /// hold — a payment cooldown is not worth failing start-up over.
    fn read_payment_file(path: &std::path::Path) -> Option<(u64, String)> {
        let text = std::fs::read_to_string(path).ok()?;
        let line = text.lines().next()?.trim().to_owned();
        let (secs, code) = match line.split_once('\t') {
            Some((s, c)) => (s, c.replace(char::is_whitespace, "_")),
            None => (line.as_str(), "payment".to_string()),
        };
        Some((secs.parse().ok()?, code))
    }

    fn load_payment_state(&self, path: &std::path::Path) {
        let Some((until, code)) = Self::read_payment_file(path) else {
            return;
        };
        let now = Self::unix_now();
        if until <= now {
            let _ = std::fs::remove_file(path);
            return;
        }
        let left = Duration::from_secs(until - now);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.primary_down_until = Some(Instant::now() + left);
        s.payment = Some(Instant::now() + left);
        s.last_reason = Some(code);
        drop(s);
        tracing::warn!(
            target: "lucina_llm::payment",
            primary = %self.primary_name,
            backup = %self.backup_name,
            retry_in_secs = left.as_secs(),
            "the paid primary was already out of credit when this process started: the free models answer"
        );
    }

    fn save_payment_state(&self, cd: Duration, code: &str) {
        let Some(path) = self.payment_file.as_deref() else {
            return;
        };
        let until = Self::unix_now().saturating_add(cd.as_secs());
        let body = format!("{until}\t{}\n", code.replace(char::is_whitespace, "_"));
        let file = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = path.with_file_name(format!("{file}.tmp"));
        let dir = path.parent().unwrap_or(std::path::Path::new("."));
        // The owner's billing state, not the world's: the mode is set on the way in, and again after it,
        // because a `.tmp` left by an older build keeps the permissions it already had (TC-C038, N16).
        let wrote = std::fs::create_dir_all(dir).and_then(|_| {
            use std::io::Write as _;
            use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(body.as_bytes())?;
            f.flush()?;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
            std::fs::rename(&tmp, path)
        });
        if let Err(e) = wrote {
            // A half-written temp file is not a hold anyone can read, and it is not to be left behind.
            let _ = std::fs::remove_file(&tmp);
            // The hold stands for this process; only the restart would forget it, and that is worth a line.
            tracing::warn!(
                target: "lucina_llm::payment",
                path = %path.display(), error = %e,
                "the payment hold could not be kept: a restart asks the paid primary once more"
            );
        }
    }

    fn clear_payment_state(&self) {
        if let Some(path) = self.payment_file.as_deref() {
            let _ = std::fs::remove_file(path);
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
        let held = s.payment.take().is_some();
        s.primary_down_until = None;
        s.last_reason = None;
        s.primary_calls += 1;
        drop(s);
        // The key answers again: the kept hold is history, and a file left behind would hold a healthy
        // primary out of the next restart too.
        if held {
            self.clear_payment_state();
        }
    }

    fn record_fallback_trigger(&self, err: &LlmError) {
        let cd = self.cooldown_for(err);
        let now = Instant::now();
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.primary_down_until = Some(now + cd);
        s.last_reason = Some(err.code());
        // One line per outage, not one per call: while a payment cooldown is open the next 402
        // would say the same thing, and the calls do not reach the primary in that time anyway.
        if Self::is_payment(err) {
            self.save_payment_state(cd, &err.code());
            if !s.payment.is_some_and(|until| now < until) {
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
                            error = be.code(),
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
