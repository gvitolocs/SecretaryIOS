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
#[cfg(test)]
mod verus_gate_tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lucina_approvals::client::clip;
use lucina_approvals::{ApprovalError, Approvals, GrantError, NewApproval, Outcome, RequesterInfo};
use lucina_secrets::SecretValue;
use lucina_store::timeline::TimelineStore;
use serde_json::{json, Value};
use zeroize::Zeroize;

use config::DeliverConfig;
use decide::{Approval, CardState, DeviceObs, ResolveError};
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

/// A key (`VODAFONE_SALERNO_L2TP_PSK`) or a whole ref. Anything else (a space, a quote, a pasted value) is not a name.
fn name_ok(s: &str) -> bool {
    if s.starts_with(lucina_secrets::SecretRef::SCHEME) {
        return s.len() <= 300 && lucina_secrets::SecretRef::parse(s).is_ok();
    }
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn plain(v: &Value, key: &str, max: usize) -> Result<String, String> {
    match &v[key] {
        Value::String(s) if s.chars().count() <= max && !s.chars().any(char::is_control) => {
            Ok(s.trim().to_owned())
        }
        Value::Null => Ok(String::new()),
        _ => Err(format!("{key} must be a short plain string")),
    }
}

fn optional(v: &Value, key: &str) -> Result<Option<String>, String> {
    Ok(Some(plain(v, key, 128)?).filter(|s| !s.is_empty()))
}

impl Request {
    /// `{name, project?, environment?, path?, target, caller:{kind, name, id, capabilities}}`. Any other field, a
    /// `value` above all, is refused.
    pub fn from_json(body: &Value) -> Result<Request, String> {
        let obj = body.as_object().ok_or("the body must be an object")?;
        if let Some(k) = obj.keys().find(|k| {
            ![
                "name",
                "project",
                "environment",
                "path",
                "target",
                "caller",
                "assertion",
            ]
            .contains(&k.as_str())
        }) {
            return Err(format!(
                "unknown field {k:?}: callers pass names and targets, never values"
            ));
        }
        let name = plain(body, "name", 300)?;
        if !name_ok(&name) {
            return Err("name must be a secret's name (or a secret:// ref)".into());
        }
        let target = plain(body, "target", 64)?;
        if target.is_empty() {
            return Err("target is required".into());
        }
        let c = &body["caller"];
        if !c.is_object() {
            return Err(
                "caller is required: the forwarding server sets it from the authenticated session"
                    .into(),
            );
        }
        let caller = Caller {
            kind: plain(c, "kind", 32)?,
            name: plain(c, "name", 64)?,
            id: plain(c, "id", 128)?,
            capabilities: match &c["capabilities"] {
                Value::Array(a) => a
                    .iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect(),
                Value::Null => Vec::new(),
                _ => return Err("caller.capabilities must be a list".into()),
            },
        };
        if caller.kind.is_empty() || caller.name.is_empty() {
            return Err("caller.kind and caller.name are required".into());
        }
        Ok(Request {
            name,
            project: optional(body, "project")?,
            environment: optional(body, "environment")?,
            path: optional(body, "path")?,
            target,
            caller,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    Refused,
    PendingCard,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Done => "done",
            Status::Refused => "refused",
            Status::PendingCard => "pending_card",
        }
    }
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
        let mut v = json!({"status": self.status.as_str(), "secret_name": self.secret_name, "target": self.target});
        if let Some(r) = &self.reason {
            v["reason"] = json!(r);
        }
        if let Some(c) = &self.card_id {
            v["card_id"] = json!(c);
        }
        if let Some(b) = self.verified {
            v["verified"] = json!(b);
        }
        v
    }

    fn refused(target: &str, name: &str, reason: impl Into<String>) -> Reply {
        Reply {
            status: Status::Refused,
            secret_name: name.into(),
            target: target.into(),
            reason: Some(reason.into()),
            card_id: None,
            verified: None,
        }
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
    /// Assertion nonces already used, until they would no longer verify anyway. In memory: a restart inside the two
    /// minutes of an assertion forgets them, so one assertion could be used once more across a restart (accepted).
    seen: std::sync::Mutex<Seen>,
    /// [`RUN_DEADLINE`]; shorter in tests.
    deadline: Duration,
    /// Unix seconds for the assertion checks: [`lucina_approvals::now_unix`] unless set.
    clock: Clock,
}

/// The source of `now` (unix seconds) for the assertion checks.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The nonce cache (nonce -> the last second it is kept) and the largest `now` any check has used. Every check runs
/// under its one lock with `max(clock, floor)`, so no check sees an earlier `now` than one before it (SDV-04: a
/// replay that read the clock before another call's eviction, or a clock stepping back, found its nonce gone).
#[derive(Default)]
struct Seen {
    nonces: std::collections::HashMap<String, i64>,
    floor: i64,
}

/// The cache reads as its nonce map.
impl std::ops::Deref for Seen {
    type Target = std::collections::HashMap<String, i64>;
    fn deref(&self) -> &Self::Target {
        &self.nonces
    }
}

impl std::ops::DerefMut for Seen {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.nonces
    }
}

/// What the timeline entry says about one attempt, besides the reply.
#[derive(Default)]
struct Trail {
    approval: String,
    device: Option<String>,
    /// The deliver to the Mac has started: from here a deadline cannot say nothing was sent.
    sent: bool,
}

/// From the approval to the end (presence, the Mac's state, fetch, deliver, check): one deadline, so the reply reaches
/// secretary-server before its 120 s chat timeout (the card wait, at most 20 s, comes before it).
pub const RUN_DEADLINE: Duration = Duration::from_secs(90);
/// A deadline hit once the deliver had started.
const LATE_AFTER_SEND: &str =
    "the Mac did not answer in time; it may or may not have the new secret";

/// A card lives ten minutes.
const CARD_TTL_SECS: u64 = 600;
/// The target kind the Mac can write but never read back (only Apple's VPN tools can decrypt the item): its deliver
/// answers `verified: false`, which is done, unverified. Every other kind must verify.
const UNREADABLE_KIND: &str = "macos_vpn_shared_secret";
/// The Mac receiver's own limit for a value; a longer one is refused here, before it leaves lucina-rs.
const MAX_VALUE_BYTES: usize = 4096;

fn card_state(r: &Result<Outcome, ApprovalError>) -> CardState {
    match r {
        Ok(Outcome::Approved(_)) => CardState::Approved,
        Ok(Outcome::Denied { .. }) => CardState::Denied,
        Ok(Outcome::Expired { .. }) | Err(ApprovalError::Grant(GrantError::Expired)) => {
            CardState::Expired
        }
        Ok(Outcome::Pending { .. }) => CardState::Waiting,
        Err(ApprovalError::Grant(GrantError::Replay)) => CardState::Replayed,
        Err(ApprovalError::Grant(
            GrantError::WrongPayload | GrantError::WrongAction { .. } | GrantError::WrongId,
        )) => CardState::WrongRequest,
        Err(_) => CardState::Unavailable,
    }
}

fn broker_reason(code: &str) -> &'static str {
    match code {
        "not_allowed" | "unauthorized" => "Lucina has no access to that secret",
        c if c.starts_with("grant_") => "Lucina has no access to that secret",
        "broker_unavailable" | "upstream_unavailable" | "upstream_error" => {
            "the secret store is unreachable"
        }
        "not_found" | "unknown_project" | "unknown_environment" => {
            "that secret does not exist in the secret store"
        }
        _ => "the secret store refused",
    }
}

impl Deliverer {
    pub fn new(deps: Deps) -> Self {
        Self {
            deps,
            seen: Default::default(),
            deadline: RUN_DEADLINE,
            clock: Arc::new(lucina_approvals::now_unix),
        }
    }

    /// Replace the clock the assertion checks read.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    #[cfg(test)]
    pub(crate) fn set_deadline(&mut self, deadline: Duration) {
        self.deadline = deadline;
    }

    /// The target ids, labels and kinds, for `secret_targets`. No refs and no values.
    pub fn targets(&self) -> Value {
        let list: Vec<Value> = self
            .deps
            .cfg
            .targets
            .iter()
            .map(|t| json!({"id": t.id, "label": t.label, "kind": t.kind}))
            .collect();
        json!({"targets": list})
    }

    /// One attempt, whatever its end, leaves one entry in the owner's timeline.
    pub async fn deliver(&self, req: &Request) -> Reply {
        let mut trail = Trail {
            approval: "none".into(),
            ..Trail::default()
        };
        let reply = self.run(req, &mut trail).await;
        self.record(req, &reply, &trail);
        reply
    }

    fn record(&self, req: &Request, reply: &Reply, trail: &Trail) {
        let label = self.deps.cfg.target(&req.target).map(|t| t.label.as_str());
        let name = if reply.secret_name.is_empty() {
            "(not on the list)"
        } else {
            reply.secret_name.as_str()
        };
        let result = match reply.status {
            Status::Done if reply.verified == Some(false) => {
                "done, written, not verified (connecting the VPN is the proof)".to_owned()
            }
            Status::Done => "done, verified".to_owned(),
            Status::PendingCard => "waiting for the card".to_owned(),
            Status::Refused => format!("refused: {}", reply.reason.as_deref().unwrap_or("")),
        };
        let mut text = format!(
            "Secret delivery: {name} to {} ({}). Caller: {} {}. Approval: {}. Presence: {}. Result: {result}. At {}.",
            label.unwrap_or("unknown target"),
            req.target,
            req.caller.kind,
            req.caller.name,
            trail.approval,
            trail.device.as_deref().unwrap_or("none"),
            chrono::Utc::now().to_rfc3339(),
        );
        lucina_secrets::redactor().redact_string(&mut text);
        tracing::info!(secret = name, target = %req.target, caller_kind = %req.caller.kind, caller = %req.caller.name, result = reply.status.as_str(), "secret delivery");
        let _ =
            crate::owner_secrets::lucina_item(&self.deps.timeline, &text, "secret_deliver", None);
    }

    async fn run(&self, req: &Request, trail: &mut Trail) -> Reply {
        let cfg = &self.deps.cfg;
        let Some(target) = cfg.target(&req.target) else {
            return Reply::refused(&req.target, "", "that target is not on the owner's list");
        };
        let secret = match decide::resolve_ref(
            &target.allowed,
            req.name.trim(),
            req.project.as_deref(),
            req.environment.as_deref(),
            req.path.as_deref(),
        ) {
            Ok(r) => r,
            Err(ResolveError::NotAllowed) => {
                return Reply::refused(
                    &target.id,
                    "",
                    "that is not one of the secrets this target may receive",
                )
            }
            Err(ResolveError::Ambiguous) => {
                return Reply::refused(
                    &target.id,
                    &req.name,
                    "that name is in more than one project: name the project",
                )
            }
        };
        let refuse = |why: &str| Reply::refused(&target.id, &secret.key, why);

        // Approval: a card, unless this is the authenticated MCP with `secrets` and the config says so.
        let needs_card = decide::card_needed(
            &req.caller.kind,
            &req.caller.capabilities,
            cfg.mcp_secrets_needs_card,
        );
        let mut card = CardState::None;
        let mut card_id = None;
        if needs_card {
            let Some(approvals) = &self.deps.approvals else {
                return refuse(
                    "owner approvals are not configured here, so a card cannot be asked",
                );
            };
            let ask = self.card(req, target, &secret);
            let begun = approvals.begin(&ask).await;
            let result = match &begun {
                Ok(b) => {
                    card_id = Some(b.id.clone());
                    trail.approval = format!("card {}", b.id);
                    approvals.finish(&ask, b, self.deps.card_wait).await
                }
                Err(e) => Err(e.clone()),
            };
            card = card_state(&result);
        } else {
            trail.approval = "mcp, no card".into();
        }
        match decide::approval_decision(needs_card, card) {
            Approval::Go => {}
            Approval::Wait => {
                return Reply {
                    status: Status::PendingCard,
                    secret_name: secret.key.clone(),
                    target: target.id.clone(),
                    reason: Some(
                        "waiting for Giuseppe to answer the card; ask again after he has".into(),
                    ),
                    card_id,
                    verified: None,
                }
            }
            Approval::Stop(why) => return refuse(why),
        }

        // The rest, from presence to the end, under one deadline. A deadline hit before the deliver started sent
        // nothing; after that, the Mac may or may not have the new value.
        let rest = self.go(target, &secret, card_id, trail);
        match tokio::time::timeout(self.deadline, rest).await {
            Ok(reply) => reply,
            Err(_) if trail.sent => refuse(LATE_AFTER_SEND),
            Err(_) => refuse("it took too long; nothing was sent to your Mac"),
        }
    }

    /// Presence, the Mac's state, fetch, deliver and check, once the approval has passed.
    async fn go(
        &self,
        target: &config::Target,
        secret: &lucina_secrets::SecretRef,
        card_id: Option<String>,
        trail: &mut Trail,
    ) -> Reply {
        let cfg = &self.deps.cfg;
        let refuse = |why: &str| Reply::refused(&target.id, &secret.key, why);

        // Presence: one of his daily devices is online and proves itself right now.
        let peers = match self.deps.tailnet.peers().await {
            Ok(p) => p,
            Err(_) => {
                return refuse("I can't tell whether you are around: Tailscale did not answer")
            }
        };
        let mut seen = Vec::new();
        for d in &cfg.devices {
            let peer = peers.iter().find(|p| p.id == d.node_id);
            let online = peer.is_some_and(|p| p.online);
            let ip = peer.and_then(|p| p.ip.as_deref());
            let proven = match (online, ip) {
                (true, Some(ip)) => match d.proof {
                    config::Proof::Receiver => self.deps.receiver.hello(ip).await.is_ok(),
                    config::Proof::Ping => self.deps.tailnet.ping(ip).await,
                },
                _ => false,
            };
            seen.push(DeviceObs {
                name: d.name.clone(),
                online,
                proven,
            });
            if online && proven {
                break;
            }
        }
        match decide::presence_decision(&seen) {
            Ok(device) => trail.device = Some(device),
            Err(why) => return refuse(why),
        }

        // The target's own precondition: the Mac is on the tailnet and unlocked.
        let mac = cfg
            .device(&target.device)
            .and_then(|d| peers.iter().find(|p| p.id == d.node_id));
        let Some(mac_ip) = mac.filter(|p| p.online).and_then(|p| p.ip.clone()) else {
            return refuse("your Mac is not on the tailnet right now");
        };
        match self.deps.receiver.hello(&mac_ip).await {
            Ok(h) => {
                if let Err(why) = decide::console_decision(h.console) {
                    return refuse(why);
                }
            }
            Err(e) => return refuse(&e.reason()),
        }

        // Fetch: the broker, straight into a SecretValue.
        let value = match self.fetch(secret).await {
            Ok(v) => v,
            Err(why) => return refuse(&why),
        };
        if value.is_empty() {
            return refuse("the secret store returned a value the Mac receiver cannot take");
        }
        if value.len() > MAX_VALUE_BYTES {
            return refuse("the secret is too long for the Mac receiver");
        }

        // Deliver and check. The value is dropped (zeroized) when this function ends, or when the deadline drops it.
        trail.sent = true;
        let verified = match self
            .deps
            .receiver
            .deliver(&mac_ip, &target.id, &value)
            .await
        {
            Ok(true) => true,
            // The real VPN item: macOS lets only its own VPN tools decrypt it, so the Mac writes it but cannot read it
            // back (measured 2026-12-02). Any other kind, the canary included, must verify.
            Ok(false) if target.kind == UNREADABLE_KIND => false,
            Ok(false) => return refuse("the Mac could not verify what it wrote"),
            Err(e) => return refuse(&e.reason()),
        };
        drop(value);
        match self.deps.receiver.check(&mac_ip, &target.id).await {
            Ok(true) => Reply {
                status: Status::Done,
                secret_name: secret.key.clone(),
                target: target.id.clone(),
                reason: (!verified).then(|| {
                    "written; macOS lets only its VPN tools read it, so connecting the VPN is the proof"
                        .to_owned()
                }),
                card_id,
                verified: Some(verified),
            },
            _ => refuse("the secret was sent but could not be checked on the Mac"),
        }
    }

    /// The owner's card: names the secret, the target and the caller; one use; ten minutes.
    fn card(
        &self,
        req: &Request,
        target: &config::Target,
        secret: &lucina_secrets::SecretRef,
    ) -> NewApproval {
        let caller = format!("{} {}", req.caller.kind, req.caller.name);
        let hash = lucina_approvals::payload_hash(&json!({
            "action": "secret.deliver",
            "ref": secret.to_string(),
            "target": target.id,
            "caller": {"kind": req.caller.kind, "name": req.caller.name, "id": req.caller.id},
        }));
        NewApproval {
            requester: RequesterInfo { kind: "lucina".into(), name: "Lucina".into(), detail: clip(&format!("{caller} via Lucina"), 200) },
            action: "secret.deliver".into(),
            summary: clip(&format!("{caller} asks Lucina to put {} into {}", secret.key, target.label), 200),
            details: format!(
                "caller: {} {} (id {})\nsecret: {}\ntarget: {} ({})\nLucina places it there herself; nobody sees the value.",
                req.caller.kind, req.caller.name, req.caller.id, secret.key, target.label, target.id
            ),
            risk: "high".into(),
            sensitive: true,
            payload_hash: hash,
            ttl_secs: CARD_TTL_SECS,
        }
    }

    /// Broker op `exec` with the dedicated token: the value is in the reply at `env.V`.
    async fn fetch(&self, secret: &lucina_secrets::SecretRef) -> Result<SecretValue, String> {
        let not_set_up =
            || "secret delivery is not set up on this server (no broker token)".to_owned();
        let file = self.deps.token_file.as_ref().ok_or_else(not_set_up)?;
        let mut raw = std::fs::read_to_string(file).map_err(|_| not_set_up())?;
        let token = SecretValue::new(raw.trim().to_owned());
        raw.zeroize();
        if token.is_empty() {
            return Err(not_set_up());
        }
        lucina_secrets::redactor().register("LUCINA_SECRET_DELIVER_TOKEN", token.expose_secret());
        let req =
            json!({"token": token.expose_secret(), "op": "exec", "env": {"V": secret.to_string()}});
        let mut result =
            match crate::owner_secrets::broker_call(&self.deps.broker_socket, req).await {
                Ok(r) => r,
                Err((code, _message)) => return Err(broker_reason(&code).to_owned()),
            };
        // Exactly `{"env":{"V":"…"}}` (the broker's exec reply); anything else is a bad reply.
        let exact = result.as_object().is_some_and(|o| o.len() == 1)
            && result["env"].as_object().is_some_and(|e| e.len() == 1);
        let taken = match (exact, result["env"]["V"].take()) {
            (true, Value::String(s)) if !s.is_empty() => s,
            _ => String::new(),
        };
        crate::owner_secrets::wipe_value(&mut result);
        if taken.is_empty() {
            return Err("the secret store gave a bad reply (broker_bad_reply)".into());
        }
        let value = SecretValue::new(taken);
        lucina_secrets::redactor().register(&secret.key, value.expose_secret());
        Ok(value)
    }
}

impl Deliverer {
    /// Load the owner's config (`LUCINA_SECRET_DELIVER_CONFIG`, default `<data_dir>/secret-deliver.toml`). No file:
    /// the feature is off. A file that is refused (a readable kind, a target without refs, ...): off, and loudly.
    pub fn from_env(
        data_dir: &std::path::Path,
        broker_socket: PathBuf,
        approvals: Option<Arc<Approvals>>,
        timeline: Arc<TimelineStore>,
    ) -> Option<Arc<Deliverer>> {
        let get = |k: &str| std::env::var(k).ok();
        let path = config::config_path(&get, data_dir);
        let cfg = match config::load(&path) {
            Ok(Some(c)) => c,
            Ok(None) => {
                tracing::info!(path = %path.display(), "secret_deliver: no config, off");
                return None;
            }
            Err(e) => {
                tracing::error!(error = %e, "secret_deliver: config refused, off");
                return None;
            }
        };
        let token_file = get("LUCINA_SECRET_DELIVER_TOKEN_FILE")
            .map(|p| PathBuf::from(p.trim()))
            .filter(|p| !p.as_os_str().is_empty());
        tracing::info!(
            targets = cfg.targets.len(),
            devices = cfg.devices.len(),
            "secret_deliver: on"
        );
        Some(Arc::new(Deliverer::new(Deps {
            tailnet: Arc::new(tailnet::TailscaleCli {
                binary: cfg.tailscale.clone(),
            }),
            receiver: Arc::new(receiver::SshReceiver {
                cfg: cfg.ssh.clone(),
            }),
            cfg,
            approvals,
            timeline,
            broker_socket,
            token_file,
            card_wait: Duration::from_secs(20),
        })))
    }

    /// `POST /api/secretary/secrets/deliver`: the reply as JSON, or the refusal of a bad body.
    pub async fn handle(&self, body: &Value) -> Result<Value, String> {
        let mut req = Request::from_json(body)?;
        match self.authenticate(&req, body.get("assertion")) {
            Ok(caller) => req.caller = caller,
            Err(()) => {
                // The body claimed more than it proved: refused, and on the record under what it claimed.
                let reply = Reply::refused(&req.target, "", "the request could not be verified");
                req.caller.kind = format!("unverified (claimed {})", req.caller.kind);
                self.record(
                    &req,
                    &reply,
                    &Trail {
                        approval: "none (unverified)".into(),
                        ..Trail::default()
                    },
                );
                return Ok(reply.to_json());
            }
        }
        Ok(self.deliver(&req).await.to_json())
    }

    /// Who is really asking. The body is only a claim: `/api/secretary/*` has one bearer token that several of Lucina's
    /// own services hold. `kind: "mcp"` (and any request carrying an assertion) must come with a delivery assertion
    /// signed by secretary-server for exactly this request, with a nonce not seen before; anything else is a plain
    /// service caller with no capabilities, which needs the owner's card.
    fn authenticate(&self, req: &Request, assertion: Option<&Value>) -> Result<Caller, ()> {
        let claimed = req.caller.kind.as_str();
        let Some(signed) = assertion else {
            if claimed == "mcp" {
                return Err(());
            }
            let kind = if matches!(claimed, "chat" | "telegram" | "web") {
                claimed
            } else {
                "service"
            };
            return Ok(Caller {
                kind: kind.into(),
                name: req.caller.name.clone(),
                id: req.caller.id.clone(),
                capabilities: Vec::new(),
            });
        };
        let key = self.deps.cfg.assertion_key.ok_or(())?;
        // One lock and one `now`, never below an earlier check's, from the verify to the insert.
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let now = (self.clock)().max(seen.floor);
        seen.floor = now;
        let a = lucina_assertion::verify(&key, signed, now).map_err(|_| ())?;
        let same = a.name == req.name
            && a.target == req.target
            && a.project == req.project
            && a.environment == req.environment
            && a.path == req.path;
        if !same {
            return Err(());
        }
        seen.retain(|_, until| *until >= now);
        if seen.contains_key(&a.nonce) {
            return Err(());
        }
        seen.insert(
            a.nonce.clone(),
            a.exp.saturating_add(lucina_assertion::SKEW_SECS),
        );
        Ok(Caller {
            kind: "mcp".into(),
            name: a.caller_name,
            id: a.caller_id,
            capabilities: a.capabilities,
        })
    }
}

#[async_trait::async_trait]
impl lucina_tools::tools::secret_deliver::SecretDeliverer for Deliverer {
    async fn deliver(&self, body: Value) -> Result<Value, String> {
        self.handle(&body).await
    }
    async fn targets(&self) -> Result<Value, String> {
        Ok(Deliverer::targets(self))
    }
}

fn off() -> crate::api::ApiError {
    crate::api::ApiError::new(
        503,
        "secret_deliver_off",
        "secret delivery is not set up on this server",
    )
}

/// `POST /api/secretary/secrets/deliver`, behind the same bearer as the other `/api/secretary/*` routes (checked by the
/// caller of this). `None`: the feature is off.
pub async fn route(deliverer: Option<&Deliverer>, body: axum::body::Body) -> crate::api::ApiResult {
    use crate::api::ApiError;
    let deliverer = deliverer.ok_or_else(off)?;
    let body = crate::api::read_json(body, 16 * 1024).await?;
    let mut v = deliverer
        .handle(&body)
        .await
        .map_err(|e| ApiError::new(400, "bad_request", e))?;
    lucina_secrets::redactor().redact_json(&mut v);
    Ok(crate::api::ok(v))
}

/// `GET /api/secretary/secrets/targets`, behind the same bearer as `deliver`: `{targets: [{id, label, kind}]}`, never a
/// ref or a value. `None`: the feature is off.
pub fn targets_route(deliverer: Option<&Deliverer>, method: &str) -> crate::api::ApiResult {
    if method != "GET" {
        return Err(crate::api::ApiError::method_not_allowed(&["GET"]));
    }
    let deliverer = deliverer.ok_or_else(off)?;
    Ok(crate::api::ok(deliverer.targets()))
}
