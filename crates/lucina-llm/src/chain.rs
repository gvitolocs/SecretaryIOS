//! The free models, in the order Lucina asks them (TC-C038).
//!
//! [`FreeChain`] is the model a turn runs on when the owner has not named a paid provider: Qoder
//! first, then Mistral, then the tailnet llama-server, each only when it is configured. A paid
//! provider is never a leg of the chain — it answers a turn only as the primary of a
//! [`FallbackModel`](crate::FallbackModel), which the owner has to ask for by name.
//!
//! Every leg is called with `model: None`: a model name written for one provider must not reach
//! another. The tier JEV gave the turn rides on the turn itself ([`with_turn_tier`](crate::
//! with_turn_tier)), which is where the Qoder leg reads it when it decides between the plain lane and
//! the hard one.
//!
//! **A model that is gone costs no turn any time.** A leg that fails sits out, twice as long at every
//! failure in a row, and one that refuses the account sits out half an hour at least. When its time is
//! over and another leg is ready, the turn goes to that one and the leg is asked one short question
//! beside it: an answer puts it back in its place. Nothing is asked while nobody talks to her.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::time::Instant;

use crate::{
    should_fallback, ChatModel, ChatRequest, ChatResponse, LlmError, Message, QoderFree,
    UsageTotals,
};

/// The shortest a leg sits out that refuses the account (no free model, a login that is gone).
const REFUSED: Duration = Duration::from_secs(30 * 60);
/// The longest a leg sits out by failing again and again.
const LONGEST: Duration = Duration::from_secs(6 * 60 * 60);
/// How long the question beside a turn may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);

/// A leg that failed: until when it sits out, and what that is counted from next time.
#[derive(Clone, Debug)]
struct Bench {
    until: Instant,
    length: Duration,
    error: String,
    /// It is being asked whether it is back.
    checking: bool,
}

/// One leg for the health route: names and numbers, never a provider's words.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegState {
    pub name: &'static str,
    pub ready: bool,
    pub benched_for_secs: Option<u64>,
    pub last_error: Option<String>,
}

/// One leg of the chain: the name it logs under, free of whatever the turn asked for.
struct Leg {
    name: &'static str,
    model: Arc<dyn ChatModel>,
}

/// Qoder first, then the free providers configured behind it.
#[derive(Clone)]
pub struct FreeChain {
    qoder: Option<Arc<QoderFree>>,
    backups: Vec<(&'static str, Arc<dyn ChatModel>)>,
    /// The legs that failed and have not answered since, by name.
    down: Arc<Mutex<HashMap<&'static str, Bench>>>,
}

impl std::fmt::Debug for FreeChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FreeChain")
            .field("first", &self.first_name())
            .field("behind", &self.behind())
            .finish()
    }
}

impl FreeChain {
    /// The chain as the config wires it: `qoder` first when the CLI is there, then `backups` in the
    /// order given. A leg of `None` (a provider without a key) is left out by the caller.
    pub fn new(
        qoder: Option<Arc<QoderFree>>,
        backups: Vec<(&'static str, Arc<dyn ChatModel>)>,
    ) -> Self {
        Self {
            qoder,
            backups,
            down: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The CLI leg, so the server can hand it the turn's tier without wrapping it twice.
    pub fn qoder(&self) -> Option<&Arc<QoderFree>> {
        self.qoder.as_ref()
    }

    /// Nothing to ask: every leg is missing, so no model answers the turn.
    pub fn is_empty(&self) -> bool {
        self.qoder.is_none() && self.backups.is_empty()
    }

    /// The name of the model a turn goes to first (`"none"` when the chain is empty).
    pub fn first_name(&self) -> &'static str {
        self.legs().first().map(|l| l.name).unwrap_or("none")
    }

    /// The names that stand behind the first one, in order.
    pub fn behind(&self) -> Vec<&'static str> {
        self.legs().iter().skip(1).map(|l| l.name).collect()
    }

    /// Every leg's name, in the order a turn asks them.
    pub fn names(&self) -> Vec<&'static str> {
        self.legs().iter().map(|l| l.name).collect()
    }

    /// Usage totals of the model the chain asks first, for the health route.
    pub fn usage(&self) -> Option<Arc<UsageTotals>> {
        self.qoder.as_ref().map(|q| q.usage.clone())
    }

    fn legs(&self) -> Vec<Leg> {
        let mut legs: Vec<Leg> = Vec::with_capacity(1 + self.backups.len());
        if let Some(q) = self.qoder.as_ref().filter(|q| q.available()) {
            legs.push(Leg {
                name: "qoder-free",
                model: q.clone(),
            });
        }
        legs.extend(self.backups.iter().map(|(name, m)| Leg {
            name,
            model: m.clone(),
        }));
        legs
    }

    /// How long a failure of this class benches a leg, and `None` when it benches nothing: the same
    /// classes and lengths [`should_fallback`] gives a paid primary, so the two rules cannot disagree
    /// (TC-C038 review, finding 6). A leg that is merely missing or malformed (`Decode`) is asked again
    /// on the next turn.
    fn bench_for(err: &LlmError) -> Option<Duration> {
        should_fallback(err)
    }

    fn benches(&self) -> std::sync::MutexGuard<'_, HashMap<&'static str, Bench>> {
        self.down.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Is this leg still in the window after its last failure?
    pub fn leg_is_down(&self, name: &str) -> bool {
        self.benches()
            .get(name)
            .is_some_and(|b| Instant::now() < b.until)
    }

    /// Every leg and whether it is ready, in the order a turn asks them.
    pub fn states(&self) -> Vec<LegState> {
        let benches = self.benches();
        let now = Instant::now();
        self.names()
            .into_iter()
            .map(|name| {
                let bench = benches.get(name);
                LegState {
                    name,
                    ready: bench.is_none(),
                    benched_for_secs: bench
                        .map(|b| b.until.saturating_duration_since(now).as_secs()),
                    last_error: bench.map(|b| b.error.clone()),
                }
            })
            .collect()
    }

    fn mark_down(&self, name: &'static str, err: &LlmError) {
        let Some(mut base) = Self::bench_for(err) else {
            return;
        };
        if matches!(
            err,
            LlmError::NoKey
                | LlmError::Status {
                    status: 401 | 403,
                    ..
                }
        ) {
            base = base.max(REFUSED);
        }
        let mut benches = self.benches();
        let length = benches
            .get(name)
            .map_or(base, |b| (b.length * 2).min(LONGEST).max(base));
        benches.insert(
            name,
            Bench {
                until: Instant::now() + length,
                length,
                error: err.code(),
                checking: false,
            },
        );
    }

    /// It answered: whatever it did before is forgotten.
    fn mark_up(&self, name: &str) {
        if self.benches().remove(name).is_some() {
            tracing::info!(model = name, "free model answers again");
        }
    }

    /// Asks a leg whose time is over whether it is back, beside the turn and once at a time.
    fn check(&self, leg: Leg) {
        match self.benches().get_mut(leg.name) {
            Some(b) if !b.checking => b.checking = true,
            _ => return,
        }
        let chain = self.clone();
        tokio::spawn(async move {
            let request = ChatRequest {
                messages: vec![Message::user("Answer with the word ready.")],
                purpose: "availability",
                ..ChatRequest::default()
            };
            let failure =
                match tokio::time::timeout(CHECK_TIMEOUT, leg.model.complete(request)).await {
                    Ok(Ok(r)) if Self::answered(&r) => return chain.mark_up(leg.name),
                    Ok(Err(e)) if Self::bench_for(&e).is_some() => e,
                    _ => LlmError::Timeout,
                };
            chain.mark_down(leg.name, &failure);
        });
    }

    /// Tests stand in for the window running out: forget that `name` failed.
    #[doc(hidden)]
    pub fn mark_leg_up(&self, name: &str) {
        self.benches().remove(name);
    }

    /// What the turn may ask now, in order: the legs that did not fail last time. A leg whose time is over
    /// is asked by the turn itself only when no other is ready; else it is checked beside the turn. When
    /// every leg is still benched the first is asked anyway, so a model that came back early is noticed.
    fn legs_ready(&self) -> Vec<Leg> {
        let now = Instant::now();
        let (mut ready, mut due, mut first) = (Vec::new(), Vec::new(), None);
        for leg in self.legs() {
            let until = self.benches().get(leg.name).map(|b| b.until);
            match until {
                None => ready.push(leg),
                Some(until) if until <= now => due.push(leg),
                Some(_) => {
                    first.get_or_insert(leg);
                }
            }
        }
        if ready.is_empty() {
            return if due.is_empty() {
                first.into_iter().collect()
            } else {
                due
            };
        }
        for leg in due {
            self.check(leg);
        }
        ready
    }

    /// Did this answer anything? A CLI that prints `{"result":""}` or a provider that answers an empty
    /// message is not an answer: the turn must reach the leg behind it, or the plain sentence
    /// (TC-C038 review, finding 6).
    fn answered(r: &ChatResponse) -> bool {
        !r.message.text().is_empty() || r.message.tool_calls.as_ref().is_some_and(|c| !c.is_empty())
    }

    /// The turn's own words for a leg that answered nothing: a failure of the answer, not of the call.
    fn empty_answer(name: &str) -> LlmError {
        LlmError::Decode(format!("{name} answered with no text"))
    }

    /// A leg never sees the turn's model name: it belongs to whichever provider was asked for.
    fn plain(request: ChatRequest) -> ChatRequest {
        let mut req = request;
        req.model = None;
        req
    }

    /// What one failed leg costs the owner: the leg's name, the error's class, and where the turn goes
    /// next. Never `%err` — a provider body or a CLI's echo of the prompt would reach the log here, and
    /// the redactor wraps the model, not the log statement (finding 12).
    fn report(err: &LlmError, from: &str, to: Option<&str>) {
        match to {
            Some(next) => tracing::warn!(
                error = err.code(),
                model = from,
                next,
                "free model failed; the next one answers"
            ),
            None => tracing::warn!(
                error = err.code(),
                model = from,
                "no free model answered this turn"
            ),
        }
    }
}

#[async_trait::async_trait]
impl ChatModel for FreeChain {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse, LlmError> {
        let request = Self::plain(request);
        let legs = self.legs_ready();
        let mut first_err: Option<LlmError> = None;
        for (i, leg) in legs.iter().enumerate() {
            let next = legs.get(i + 1).map(|l| l.name);
            match leg.model.complete(request.clone()).await {
                Ok(r) if Self::answered(&r) => {
                    self.mark_up(leg.name);
                    return Ok(r);
                }
                Ok(_) => {
                    let e = Self::empty_answer(leg.name);
                    Self::report(&e, leg.name, next);
                    first_err.get_or_insert(e);
                }
                Err(e) => {
                    Self::report(&e, leg.name, next);
                    self.mark_down(leg.name, &e);
                    first_err.get_or_insert(e);
                }
            }
        }
        // The first failure is what the turn reports: the plain phrase for a chain nobody configured.
        Err(first_err.unwrap_or(LlmError::NoModel))
    }

    async fn complete_streaming(
        &self,
        request: ChatRequest,
        on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
    ) -> Result<ChatResponse, LlmError> {
        let request = Self::plain(request);
        let legs = self.legs_ready();
        let mut first_err: Option<LlmError> = None;
        for (i, leg) in legs.iter().enumerate() {
            let next = legs.get(i + 1).map(|l| l.name);
            let mut emitted = false;
            let result = {
                let mut forward = |d: &str| {
                    if !d.is_empty() {
                        emitted = true;
                    }
                    on_delta(d);
                };
                leg.model
                    .complete_streaming(request.clone(), &mut forward)
                    .await
            };
            match result {
                Ok(r) if Self::answered(&r) => {
                    self.mark_up(leg.name);
                    return Ok(r);
                }
                // Silence from this leg is not the end of the turn: the leg behind it is asked, and an
                // empty answer benches nothing, so the same leg may answer on the next turn.
                Ok(_) if !emitted => {
                    let e = Self::empty_answer(leg.name);
                    Self::report(&e, leg.name, next);
                    first_err.get_or_insert(e);
                }
                // The owner has already heard deltas, so the turn ends here even if the text was empty.
                Ok(r) => return Ok(r),
                // Text the owner has already heard cannot be taken back: stop and report it.
                Err(e) if emitted => return Err(e),
                Err(e) => {
                    Self::report(&e, leg.name, next);
                    self.mark_down(leg.name, &e);
                    first_err.get_or_insert(e);
                }
            }
        }
        Err(first_err.unwrap_or(LlmError::NoModel))
    }
}
