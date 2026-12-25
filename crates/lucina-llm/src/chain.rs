//! The free models, in the order Lucina asks them (TC-C038).
//!
//! [`FreeChain`] is the model a turn runs on when the owner has not named a paid provider: Qoder
//! first, then Mistral, then the tailnet llama-server, each only when it is configured. A paid
//! provider is never a leg of the chain — it answers a turn only as the primary of a
//! [`FallbackModel`](crate::FallbackModel), which the owner has to ask for by name.
//!
//! Every leg is called with `model: None`: a model name written for one provider must not reach
//! another. The tier JEV gave the turn rides on the Qoder leg ([`QoderFree::set_tier`]), which is
//! where it decides between the plain lane and the hard one.

use std::sync::Arc;

use crate::{ChatModel, ChatRequest, ChatResponse, LlmError, QoderFree, Tier, UsageTotals};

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
        Self { qoder, backups }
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

    /// Sets the tier of the turn in flight on the Qoder leg; `false` when the chain has none.
    pub fn set_tier(&self, tier: Tier) -> bool {
        match self.qoder.as_ref() {
            Some(q) => {
                q.set_tier(tier);
                true
            }
            None => false,
        }
    }

    pub fn tier(&self) -> Tier {
        self.qoder.as_ref().map_or(Tier::Standard, |q| q.tier())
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
        let legs = self.legs();
        let mut first_err: Option<LlmError> = None;
        for (i, leg) in legs.iter().enumerate() {
            match leg.model.complete(request.clone()).await {
                Ok(r) => return Ok(r),
                Err(e) => {
                    Self::report(&e, leg.name, legs.get(i + 1).map(|l| l.name));
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        // The first failure is what the turn reports: the plain phrase for a chain nobody configured.
        Err(first_err.unwrap_or(LlmError::NoKey))
    }

    async fn complete_streaming(
        &self,
        request: ChatRequest,
        on_delta: &mut (dyn for<'s> FnMut(&'s str) + Send),
    ) -> Result<ChatResponse, LlmError> {
        let request = Self::plain(request);
        let legs = self.legs();
        let mut first_err: Option<LlmError> = None;
        for (i, leg) in legs.iter().enumerate() {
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
                Ok(r) => return Ok(r),
                // Text the owner has already heard cannot be taken back: stop and report it.
                Err(e) if emitted => return Err(e),
                Err(e) => {
                    Self::report(&e, leg.name, legs.get(i + 1).map(|l| l.name));
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        Err(first_err.unwrap_or(LlmError::NoKey))
    }
}
