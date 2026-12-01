//! `secret_deliver`: Lucina puts a secret where the owner needs it, with no model in the copy-and-paste step
//! (design: docs/design/secret-deliver.md).
//!
//! A caller names a secret and a target from the owner's fixed list ([`config`]); Lucina checks the approval
//! ([`decide::approval_decision`]), that one of his daily devices is online and proving itself right now
//! ([`decide::presence_decision`]), and the target's own precondition (the Mac is unlocked); she then reads the value
//! from the broker straight into a [`SecretValue`], sends it to the receiver on the ssh child's stdin and checks that it
//! landed. The answer is the secret's name and the target, never a value. Every attempt goes in his timeline.

pub mod config;
pub mod decide;
pub mod receiver;
pub mod tailnet;

#[cfg(test)]
mod flow_tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lucina_approvals::Approvals;
use lucina_store::timeline::TimelineStore;
use serde_json::{json, Value};

use config::DeliverConfig;
use receiver::Receiver;
use tailnet::Tailnet;

/// Who is asking. Set by the server that forwards the request from the authenticated session, never from a tool
/// argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// `mcp` (an authenticated MCP session), `chat` (Lucina's own chat tool), `telegram`, `web`, ...
    pub kind: String,
    pub name: String,
    pub id: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub name: String,
    pub project: Option<String>,
    pub environment: Option<String>,
    pub path: Option<String>,
    pub target: String,
    pub caller: Caller,
}

impl Request {
    /// `{name, project?, environment?, path?, target, caller:{kind, name, id, capabilities}}`.
    pub fn from_json(body: &Value) -> Result<Request, String> {
        let _ = body;
        Err("not written".into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    Refused,
    PendingCard,
}

/// The answer: names and a status, never a value, a length or a hash of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: Status,
    pub secret_name: String,
    pub target: String,
    pub reason: Option<String>,
    pub card_id: Option<String>,
    pub verified: Option<bool>,
}

impl Reply {
    pub fn to_json(&self) -> Value {
        let _ = json!({});
        Value::Null
    }
}

pub struct Deps {
    pub cfg: DeliverConfig,
    pub tailnet: Arc<dyn Tailnet>,
    pub receiver: Arc<dyn Receiver>,
    /// `None`: owner approvals are not configured, so anything that needs a card is refused.
    pub approvals: Option<Arc<Approvals>>,
    pub timeline: Arc<TimelineStore>,
    pub broker_socket: PathBuf,
    /// `LUCINA_SECRET_DELIVER_TOKEN_FILE`: the dedicated broker caller `svc-lucina-deliver`.
    pub token_file: Option<PathBuf>,
    /// How long one request waits for the owner's card before it answers `pending_card`.
    pub card_wait: Duration,
}

pub struct Deliverer {
    deps: Deps,
}

impl Deliverer {
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// The target ids and labels, for `secret_targets`. No refs and no values.
    pub fn targets(&self) -> Value {
        let _ = &self.deps;
        Value::Null
    }

    pub async fn deliver(&self, req: &Request) -> Reply {
        Reply {
            status: Status::Refused,
            secret_name: String::new(),
            target: req.target.clone(),
            reason: Some("not built".into()),
            card_id: None,
            verified: None,
        }
    }
}
