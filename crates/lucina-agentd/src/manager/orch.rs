//! Agents driving agents (Paseo `agent-messages/*`, `finish-subscriptions/*`,
//! `mcp-server.js` create/send for agent callers).
//!
//! - **Who:** a request from a process an agent started is that agent's
//!   ([`Caller::Agent`], see [`crate::peer::calling_agent`]).
//! - **Subagents:** an agent's `create` makes a child: labels
//!   [`PARENT_LABEL`] and [`DEPTH_LABEL`], the parent's workspace by default, and the
//!   same supervision as the MCP (no provider without permission prompts, no mode that
//!   skips them, no `verify`, `toolPolicy` or chain). No non-owner caller — an agent or an
//!   MCP token — brings an `env` or a `lucina.*`/`paseo.*` label of its own: those are
//!   agentd's to set (`prepare_create`, and `supervise_schedule` for a schedule).
//!   Depth is limited as in lucina-delegate: the owner's agents are depth 0, their
//!   children 1, and a child
//!   starts nothing ([`MAX_DEPTH`]). An agent may steer, stop, archive or detach only
//!   its own children.
//! - **Messages:** what an agent sends another is wrapped in a `<lucina-system
//!   kind="agent-message">` envelope and delivered after 2 quiet seconds per
//!   recipient, several in one prompt (Paseo `delivery.js`).
//! - **Peers:** chats the owner linked ([`PEERS_LABEL`], both sides, at most [`MAX_PEERS`]
//!   each) talk to each other: each may message the other and read its timeline, as it may
//!   its own subagents and parent. The owner relays a message into a linked chat with
//!   [`Manager::relay_message`], optionally carrying its own last reply with it.
//! - **Notify on finish:** a parent subscribes to its child (by default when an agent
//!   creates or prompts one). When the child finishes, errors, is closed or needs
//!   permission, the parent gets one message with the child's last answer
//!   ([`envelope::finish_body`]). Subscriptions are in the database, so they survive a
//!   restart, and each is delivered once. A child the parent hears about doesn't push
//!   "finished" to the owner's phone; permission pushes always go (only the owner
//!   answers them).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use lucina_agents::envelope::{self, FinishReason, Message, Source, PERMISSION_HINT};
use lucina_agents::permission_gate::Origin;
use lucina_agents::timeline::NotificationLevel::Info;
use lucina_agents::{AgentStatus, PermissionRequest};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::{
    last_assistant_text, ActiveTurnBehavior, Agent, CreateRequest, Manager, ManagerError,
    PARENT_LABEL,
};
use crate::now_iso;
use crate::store::Store;

/// The child's delegation depth (`0` for the owner's agents).
pub const DEPTH_LABEL: &str = "lucina.delegation-depth";
/// Who started it (`agent:<id>`, `mcp:<name>`), as the MCP labels its runs.
pub const ORIGIN_LABEL: &str = "lucina.origin";
/// The MCP token that started an agent (set by secretary-mcp); that token owns the agent.
pub const MCP_TOKEN_LABEL: &str = "lucina.mcp-token";
/// The peer chats this one talks to: agent ids, comma-separated, written on both sides by
/// [`Manager::link_peer`] (module docs).
pub const PEERS_LABEL: &str = "lucina.peers";
/// Deepest delegation (lucina-delegate's `max_depth`, secretary-mcp's `MAX_DEPTH`).
pub const MAX_DEPTH: u32 = 1;
/// How many peer chats one agent is linked to.
const MAX_PEERS: usize = 16;
/// How much of a chat's last reply a relay carries to its peer.
const MAX_RELAY_REPLY: usize = 8000;
/// Paseo `schedule(2000, flush)`.
pub const QUIET: Duration = Duration::from_secs(2);
/// Providers with no permission prompts at all (as secretary-mcp's `UNSUPERVISED`).
pub const UNSUPERVISED: [&str; 2] = ["zcode", "pi"];
/// The finish notices' `Server:` line.
pub const SERVER_ID: &str = "lucina-agentd";

/// Who is asking, for the rules above and schedule ownership.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    /// `lagent` on the host or one of the owner's devices: `local` / `device:<id>`.
    Owner(String),
    /// `mcp:<token id>` (or `mcp`).
    Mcp(String),
    /// A process the agent with this id started.
    Agent(String),
    /// Lucina's own service (`service:lucina`): starts and reads agents, never
    /// answers permissions, never takes owner-only pipeline steps.
    Service,
    /// Loopback TCP or an unknown origin header: as before phase 6 for agents (the
    /// permission gate already refuses its answers); schedules it may only read.
    Unknown,
}

impl Caller {
    pub fn from_origin(origin: Origin, header: Option<&str>, agent: Option<String>) -> Caller {
        match origin {
            Origin::Local => Caller::Owner("local".into()),
            Origin::OwnerDevice => Caller::Owner(header.unwrap_or("device").to_string()),
            Origin::Mcp => Caller::Mcp(
                header
                    .filter(|h| h.starts_with("mcp"))
                    .unwrap_or("mcp")
                    .to_string(),
            ),
            // An agent process agentd can't place gets an id no agent has: it may do
            // nothing an agent may do only to its own.
            Origin::Agent => Caller::Agent(agent.unwrap_or_default()),
            Origin::Service => Caller::Service,
            Origin::Policy | Origin::Unknown => Caller::Unknown,
        }
    }

    /// The `createdBy` of what this caller makes.
    pub fn origin(&self) -> String {
        match self {
            Caller::Owner(o) | Caller::Mcp(o) => o.clone(),
            Caller::Agent(id) => format!("agent:{id}"),
            Caller::Service => "service:lucina".into(),
            Caller::Unknown => "unknown".into(),
        }
    }

    pub fn is_owner(&self) -> bool {
        matches!(self, Caller::Owner(_))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FinishSub {
    id: String,
    caller_agent_id: String,
    child_agent_id: String,
    created_at: String,
    /// The child has run since: an idle child now means it finished.
    seen_active: bool,
    /// Permission requests already reported.
    #[serde(default)]
    notified: Vec<String>,
}

#[derive(Default)]
struct Queue {
    prompts: Vec<String>,
    token: u64,
}

/// How many queued prompts one recipient may have. A caller that floods an agent would
/// otherwise hold its memory and every later message behind it.
const MAX_QUEUED_PROMPTS: usize = 64;
/// The same limit in bytes: the queue of a recipient is joined into one prompt.
const MAX_QUEUED_BYTES: usize = 256 * 1024;

/// Orchestration state kept by the manager.
pub(crate) struct Orch {
    subs: Mutex<Vec<FinishSub>>,
    queues: Mutex<HashMap<String, Queue>>,
    /// Agents whose current turn a heartbeat started (no "finished" push).
    pub(super) quiet_turns: Mutex<HashSet<String>>,
    pub(super) running_schedules: Mutex<HashSet<String>>,
    /// Serializes schedule read-modify-writes (Paseo `serializeScheduleMutation`).
    pub(super) schedule_lock: Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Orch {
    pub(crate) fn open(store: &Store) -> Result<Self, crate::store::StoreError> {
        let subs = store.with_db(|db| -> rusqlite::Result<Vec<FinishSub>> {
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS finish_subs (id TEXT PRIMARY KEY, record TEXT NOT NULL);
                 CREATE TABLE IF NOT EXISTS schedules (id TEXT PRIMARY KEY, created_at TEXT NOT NULL, record TEXT NOT NULL);",
            )?;
            let mut stmt = db.prepare("SELECT record FROM finish_subs")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            Ok(rows.flatten().filter_map(|j| serde_json::from_str(&j).ok()).collect())
        })?;
        super::search::init(store)?;
        Ok(Orch {
            subs: Mutex::new(subs),
            queues: Mutex::new(HashMap::new()),
            quiet_turns: Mutex::new(HashSet::new()),
            running_schedules: Mutex::new(HashSet::new()),
            schedule_lock: Mutex::new(()),
        })
    }
}

fn depth_of(labels: &std::collections::BTreeMap<String, String>) -> u32 {
    labels
        .get(DEPTH_LABEL)
        .and_then(|d| d.parse().ok())
        .unwrap_or(0)
}

/// The ids a [`PEERS_LABEL`] names: trimmed, once each, never blank.
fn parse_peers(labels: &BTreeMap<String, String>) -> Vec<String> {
    let mut peers: Vec<String> = Vec::new();
    for id in labels
        .get(PEERS_LABEL)
        .map(String::as_str)
        .unwrap_or_default()
        .split(',')
    {
        let id = id.trim();
        if !id.is_empty() && !peers.iter().any(|p| p == id) {
            peers.push(id.to_string());
        }
    }
    peers
}

/// The other half of [`parse_peers`]: an empty list takes the label off.
fn write_peers(labels: &mut BTreeMap<String, String>, peers: &[String]) {
    if peers.is_empty() {
        labels.remove(PEERS_LABEL);
    } else {
        labels.insert(PEERS_LABEL.into(), peers.join(","));
    }
}

/// At most `max` characters of `text`, `…` when it was longer (a peer's last reply goes
/// into one prompt, not into a page of it).
fn clip(text: &str, max: usize) -> String {
    let mut out = String::new();
    for (n, c) in text.chars().enumerate() {
        if n >= max {
            out.push('…');
            break;
        }
        out.push(c);
    }
    out
}

/// A chat as its peer sees it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerInfo {
    pub id: String,
    pub short_id: String,
    pub title: Option<String>,
    pub status: AgentStatus,
    pub provider: String,
    pub model: Option<String>,
    pub cwd: String,
}

fn peer_info(a: &Agent) -> PeerInfo {
    PeerInfo {
        id: a.record.id.clone(),
        short_id: a.record.short_id(),
        title: a.record.title.clone(),
        status: a.k.status,
        provider: a.record.provider.clone(),
        model: a.record.config.model.clone(),
        cwd: a.record.cwd.clone(),
    }
}

/// What a chat is called on a peer's timeline: its title, or its short id.
fn chat_name(a: &Agent) -> String {
    a.record
        .title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| a.record.short_id())
}

/// The MCP token id a caller presents (`mcp:<id>` from the origin header secretary-server
/// set). `None` for a bare `mcp`, or the `unknown` one secretary-server uses when its own
/// token has no id: a caller that names no token owns no agent.
pub fn mcp_token_of(caller: &Caller) -> Option<&str> {
    match caller {
        Caller::Mcp(header) => header
            .strip_prefix("mcp:")
            .filter(|t| !t.is_empty() && *t != "unknown"),
        _ => None,
    }
}

impl Manager {
    fn orch(&self) -> &Orch {
        &self.inner.orch
    }

    fn save_sub(&self, sub: &FinishSub) {
        let json = serde_json::to_string(sub).unwrap_or_default();
        let r = self.inner.store.with_db(|db| {
            db.execute("INSERT INTO finish_subs (id, record) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET record = excluded.record", params![sub.id, json])
        });
        if let Err(e) = r {
            tracing::error!(error = %e, "failed to save finish subscription");
        }
    }

    fn drop_sub(&self, id: &str) {
        let _ = self
            .inner
            .store
            .with_db(|db| db.execute("DELETE FROM finish_subs WHERE id = ?1", params![id]));
    }

    /// The agent behind a process agentd launched (`None`: not an agent's).
    pub fn calling_agent(&self, pid: Option<i32>) -> Option<String> {
        let provider = crate::peer::provider_of(pid?, &self.provider_pids())?;
        // A terminal acts for the agent it serves (phase 5); one no agent owns acts for none.
        let id = match self.terminals().by_pid(provider) {
            Some(t) => t.agent_id.clone()?,
            None => crate::peer::agent_of(provider)?,
        };
        self.lock().contains_key(&id).then_some(id)
    }

    /// The same rules for every run neither the owner nor a schedule of the owner's
    /// starts: a provider with permission prompts and a mode that keeps them. A provider
    /// that reports no modes at all is refused here: agentd cannot tell that a run of it
    /// would keep asking the owner, and an unsupervised run of someone else's making is
    /// exactly what these rules exist to stop.
    pub(crate) fn supervise(
        &self,
        provider: &str,
        mode: &mut Option<String>,
    ) -> Result<(), ManagerError> {
        let (pid, _) = super::split_provider(provider, None);
        if UNSUPERVISED.contains(&pid.as_str()) {
            return Err(ManagerError::Forbidden(format!(
                "{pid} runs without permission prompts, so only the owner may start it"
            )));
        }
        let Some(info) = self.inner.providers.get(&pid).map(|p| p.info()) else {
            return Err(ManagerError::UnknownProvider(pid));
        };
        if info.modes.is_empty() {
            return Err(ManagerError::ProviderUnavailable(format!(
                "{} reports no permission modes, so agentd cannot check that it asks the owner; \
                 only the owner may start it",
                pid
            )));
        }
        let safe =
            |m: &lucina_agents::types::AgentMode| m.color_tier.as_deref() != Some("dangerous");
        match mode.as_deref() {
            Some(asked) => match info.modes.iter().find(|m| m.id == asked) {
                Some(m) if !safe(m) => Err(ManagerError::Forbidden(format!(
                    "Mode {asked:?} skips permission prompts; only the owner may use it"
                ))),
                Some(_) => Ok(()),
                None => Err(ManagerError::Invalid(format!(
                    "{pid} has no mode {asked:?}"
                ))),
            },
            None => {
                let default = info.default_mode_id.as_deref();
                let pick = info
                    .modes
                    .iter()
                    .filter(|m| safe(m))
                    .find(|m| Some(m.id.as_str()) == default)
                    .or_else(|| info.modes.iter().find(|m| safe(m)))
                    .ok_or_else(|| {
                        ManagerError::Forbidden(format!(
                            "{pid} has no mode that keeps permission prompts"
                        ))
                    })?;
                *mode = Some(pick.id.clone());
                Ok(())
            }
        }
    }

    /// Prepare a create from a caller that isn't the owner (module docs). Returns
    /// whether the caller subscribes to the child's finish by default.
    pub fn prepare_create(
        &self,
        caller: &Caller,
        req: &mut CreateRequest,
    ) -> Result<bool, ManagerError> {
        if caller.is_owner() {
            return Ok(false);
        }
        if *caller == Caller::Unknown {
            // An unauthenticated loopback/unknown caller cannot choose a dangerous/no-ask mode.
            if let Some(asked) = req.mode_id.clone() {
                let mut m = Some(asked);
                self.supervise(&req.provider, &mut m)?;
            }
            return Ok(false);
        }
        req.verify = None;
        req.auto_fix = 0;
        req.tool_policy = None;
        req.allow_main_checkout = false;
        // The owner's word about a directory is not a label to be repeated: the flag is gone above, so
        // the record of it goes too (a hand-off reads it back as permission).
        req.labels
            .remove(lucina_agents::worktree_guard::OWNER_OVERRIDE_LABEL);
        if req.chain.is_some() {
            return Err(ManagerError::Forbidden(
                "Only the owner runs lane chains".into(),
            ));
        }
        let parent = match caller {
            Caller::Agent(id) => {
                let agents = self.lock();
                let p = agents
                    .get(id)
                    .ok_or_else(|| ManagerError::NotFound(id.clone()))?;
                let depth = depth_of(&p.record.labels);
                if depth >= MAX_DEPTH {
                    return Err(ManagerError::DelegationDepth(format!(
                        "This agent is a subagent (delegation depth {depth}); subagents can't start further agents. Do the work yourself, or report back to your parent."
                    )));
                }
                Some((
                    id.clone(),
                    depth,
                    p.record.given_workspace_id().map(str::to_string),
                    p.record.cwd.clone(),
                ))
            }
            Caller::Mcp(_) | Caller::Service => None,
            Caller::Owner(_) | Caller::Unknown => return Ok(false),
        };
        // What a caller is, is agentd's business: no non-owner caller brings its own
        // environment (it is the launch environment, and `LUCINA_*` would be read back as
        // agentd's own settings) or its own `lucina.*` / `paseo.*` labels (depth, parent,
        // origin, mcp-token: the labels that decide what agentd lets the run do).
        if matches!(caller, Caller::Agent(_) | Caller::Mcp(_)) {
            req.env.clear();
            req.labels
                .retain(|k, _| !k.starts_with("lucina.") && !k.starts_with("paseo."));
        }
        // Only the owner opts an agent into the Juno shell tool; an agent or an MCP token can't hand it on.
        req.labels.remove(super::JUNO_LABEL);
        // LA-C158: resolve `auto`/`qwen` before `supervise` looks the provider up — and after
        // the label scrub above, so the routing labels `resolve_provider_alias` sets survive.
        self.resolve_provider_alias(req)?;
        let mut mode = req.mode_id.take();
        self.supervise(&req.provider, &mut mode)?;
        req.mode_id = mode;
        if matches!(caller, Caller::Mcp(_)) {
            // What an MCP token starts, that token owns (see [`Manager::may_read`], and the
            // same stamping in `rewind`): from the authenticated header, never from the
            // caller's own labels.
            req.labels.insert(ORIGIN_LABEL.into(), "mcp".into());
            if let Some(token) = mcp_token_of(caller) {
                req.labels.insert(MCP_TOKEN_LABEL.into(), token.to_string());
            }
        }
        if let Some((id, depth, workspace, cwd)) = parent {
            req.labels.insert(PARENT_LABEL.into(), id.clone());
            req.labels
                .insert(DEPTH_LABEL.into(), (depth + 1).to_string());
            req.labels
                .insert(ORIGIN_LABEL.into(), format!("agent:{id}"));
            if req.cwd.trim().is_empty() && req.workspace_id.is_none() {
                req.workspace_id = workspace;
                req.cwd = cwd;
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// May `caller` change agent `id`? An agent only its own children.
    pub fn may_touch(&self, caller: &Caller, id: &str) -> Result<(), ManagerError> {
        match caller {
            Caller::Agent(me) => {
                let agents = self.lock();
                let a = agents
                    .get(id)
                    .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
                if a.record.labels.get(PARENT_LABEL) == Some(me) {
                    Ok(())
                } else {
                    Err(ManagerError::NotYourAgent(format!(
                        "Agent {id} is not a subagent of this agent"
                    )))
                }
            }
            _ => Ok(()),
        }
    }

    /// May `caller` read agent `id`'s private data — its timeline, prompts, permissions and
    /// provider subagents? What a run was told and what it said is the owner's: an agent
    /// reads itself, its own children and the peers it is linked to, an MCP token only the
    /// runs it started, and a caller agentd cannot place (loopback TCP, an unknown origin)
    /// reads nothing.
    pub fn may_read(&self, caller: &Caller, id: &str) -> Result<(), ManagerError> {
        match caller {
            Caller::Owner(_) | Caller::Service => Ok(()),
            Caller::Unknown => Err(ManagerError::Forbidden(format!(
                "This caller cannot read agent {id}"
            ))),
            Caller::Agent(me) => {
                if !me.is_empty()
                    && (me == id || self.is_child_of(id, me) || self.is_peer_of(me, id))
                {
                    Ok(())
                } else {
                    Err(ManagerError::NotYourAgent(format!(
                        "Agent {id} is neither this agent, its subagent nor a linked peer"
                    )))
                }
            }
            Caller::Mcp(_) => {
                let owned = match mcp_token_of(caller) {
                    None => false,
                    Some(token) => self.lock().get(id).is_some_and(|a| {
                        a.record.labels.get(MCP_TOKEN_LABEL).map(String::as_str) == Some(token)
                    }),
                };
                if owned {
                    Ok(())
                } else {
                    Err(ManagerError::NotYourAgent(format!(
                        "Agent {id} was not started by this MCP token"
                    )))
                }
            }
        }
    }

    /// Paseo `detach`: the subagent keeps running, on its own.
    pub fn detach(&self, id: &str) -> Result<lucina_agents::AgentSnapshot, ManagerError> {
        let snap = {
            let mut agents = self.lock();
            let a = agents
                .get_mut(id)
                .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
            a.record.labels.remove(PARENT_LABEL);
            self.persist(a);
            self.publish_state(a);
            super::Manager::snapshot_of(a)
        };
        let gone: Vec<String> = {
            let mut subs = lock(&self.orch().subs);
            let ids = subs
                .iter()
                .filter(|s| s.child_agent_id == id)
                .map(|s| s.id.clone())
                .collect();
            subs.retain(|s| s.child_agent_id != id);
            ids
        };
        for g in gone {
            self.drop_sub(&g);
        }
        self.bump();
        Ok(snap)
    }

    /// `caller` hears when `child`'s run ends. A newer subscription replaces an older one
    /// for the same pair (Paseo supersession).
    pub fn subscribe_finish(&self, caller: &str, child: &str, running: bool) {
        let sub = FinishSub {
            id: uuid::Uuid::new_v4().to_string(),
            caller_agent_id: caller.to_string(),
            child_agent_id: child.to_string(),
            created_at: now_iso(),
            seen_active: running,
            notified: Vec::new(),
        };
        let old: Vec<String> = {
            let mut subs = lock(&self.orch().subs);
            let old = subs
                .iter()
                .filter(|s| s.caller_agent_id == caller && s.child_agent_id == child)
                .map(|s| s.id.clone())
                .collect();
            subs.retain(|s| !(s.caller_agent_id == caller && s.child_agent_id == child));
            subs.push(sub.clone());
            old
        };
        for o in old {
            self.drop_sub(&o);
        }
        self.save_sub(&sub);
        self.bump();
    }

    /// Whether someone hears about `id`'s finish (its own push stays quiet).
    pub(super) fn parent_hears(&self, id: &str) -> bool {
        lock(&self.orch().subs)
            .iter()
            .any(|s| s.child_agent_id == id)
    }

    /// One pass over the subscriptions: deliver what happened (called on every change).
    pub fn check_finishes(&self) {
        let subs = lock(&self.orch().subs).clone();
        for mut sub in subs {
            let outcome = self.finish_outcome(&mut sub);
            match outcome {
                Outcome::Wait { changed } => {
                    if changed {
                        self.save_sub(&sub);
                        let mut all = lock(&self.orch().subs);
                        if let Some(s) = all.iter_mut().find(|s| s.id == sub.id) {
                            *s = sub;
                        }
                    }
                }
                Outcome::Drop => self.remove_sub(&sub.id),
                Outcome::Permission(requests, title) => {
                    for r in &requests {
                        self.notify_parent(
                            &sub,
                            &title,
                            FinishReason::NeedsPermission,
                            None,
                            Some(r),
                        );
                        sub.notified.push(r.id.clone());
                    }
                    self.save_sub(&sub);
                    let mut all = lock(&self.orch().subs);
                    if let Some(s) = all.iter_mut().find(|s| s.id == sub.id) {
                        *s = sub;
                    }
                }
                Outcome::Done(reason, title, last) => {
                    // Removed first: whatever happens to the delivery, it is sent once.
                    self.remove_sub(&sub.id);
                    self.notify_parent(&sub, &title, reason, last.as_deref(), None);
                }
            }
        }
    }

    fn remove_sub(&self, id: &str) {
        lock(&self.orch().subs).retain(|s| s.id != id);
        self.drop_sub(id);
    }

    fn finish_outcome(&self, sub: &mut FinishSub) -> Outcome {
        let agents = self.lock();
        let caller_ok = agents
            .get(&sub.caller_agent_id)
            .is_some_and(|a| a.record.archived_at.is_none());
        if !caller_ok {
            return Outcome::Drop;
        }
        let Some(child) = agents.get(&sub.child_agent_id) else {
            return Outcome::Done(
                FinishReason::IsUnavailable,
                sub.child_agent_id.clone(),
                None,
            );
        };
        if child.record.labels.get(PARENT_LABEL) != Some(&sub.caller_agent_id) {
            return Outcome::Drop;
        }
        let title = child
            .record
            .title
            .clone()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| sub.child_agent_id.clone());
        let fresh: Vec<PermissionRequest> = child
            .pending
            .iter()
            .filter(|p| !sub.notified.contains(&p.id))
            .cloned()
            .collect();
        if !child.pending.is_empty() {
            sub.notified
                .retain(|n| child.pending.iter().any(|p| &p.id == n));
            if !fresh.is_empty() {
                sub.seen_active = true;
                return Outcome::Permission(fresh, title);
            }
            let changed = !sub.seen_active;
            sub.seen_active = true;
            return Outcome::Wait { changed };
        }
        // A child handed on to another agent (manager/handoff.rs): follow the continuation.
        if child.k.status == AgentStatus::Error {
            if let Some(next) = child
                .record
                .labels
                .get(super::CONTINUED_ON_LABEL)
                .filter(|n| agents.contains_key(n.as_str()))
            {
                sub.child_agent_id = next.clone();
                return Outcome::Wait { changed: true };
            }
        }
        let handing_off = child.k.status == AgentStatus::Error
            && child
                .record
                .labels
                .get(super::HANDOFF_LABEL)
                .is_some_and(|v| v == "pending");
        let busy = matches!(
            child.k.status,
            AgentStatus::Running | AgentStatus::Initializing
        ) || child.chain_active
            || child.gate_pending
            || handing_off;
        if busy {
            let changed = !sub.seen_active || !sub.notified.is_empty();
            sub.seen_active = true;
            sub.notified.clear();
            return Outcome::Wait { changed };
        }
        if !sub.seen_active {
            return Outcome::Wait { changed: false };
        }
        let reason = match child.k.status {
            AgentStatus::Closed => FinishReason::WasClosed,
            AgentStatus::Error => FinishReason::Errored,
            _ => FinishReason::Finished,
        };
        Outcome::Done(reason, title, last_assistant_text(&child.rows))
    }

    fn notify_parent(
        &self,
        sub: &FinishSub,
        title: &str,
        reason: FinishReason,
        last: Option<&str>,
        request: Option<&PermissionRequest>,
    ) {
        let body = envelope::finish_body(
            &sub.child_agent_id,
            Some(SERVER_ID),
            title,
            reason,
            last,
            request,
            PERMISSION_HINT,
        );
        let message = Message {
            id: uuid::Uuid::new_v4().to_string(),
            source: Some(Source::AgentNotification {
                agent_id: sub.child_agent_id.clone(),
                server_id: Some(SERVER_ID.into()),
                title: Some(title.to_string()),
                event: reason.event(),
            }),
            text: body,
        };
        if let Err(e) =
            self.enqueue_message(&sub.caller_agent_id, envelope::format_message(&message))
        {
            tracing::warn!(
                parent = %sub.caller_agent_id,
                child = %sub.child_agent_id,
                error = %e,
                "finish notice not queued: the parent's message queue is full"
            );
        }
    }

    /// An agent's message to another (Paseo `send_agent_prompt` from an agent caller):
    /// queued for 2 quiet seconds. Returns the message id.
    pub fn send_from_agent(
        &self,
        from: &str,
        to: &str,
        prompt: &str,
        notify_on_finish: bool,
    ) -> Result<String, ManagerError> {
        let title = self
            .lock()
            .get(from)
            .and_then(|a| a.record.title.clone())
            .filter(|t| !t.is_empty());
        let id = uuid::Uuid::new_v4().to_string();
        let message = Message {
            id: id.clone(),
            source: Some(Source::AgentMessage {
                agent_id: from.to_string(),
                server_id: None,
                title,
            }),
            text: prompt.to_string(),
        };
        self.enqueue_message(to, envelope::format_message(&message))?;
        if notify_on_finish {
            self.subscribe_finish(from, to, true);
        }
        Ok(id)
    }

    /// Queue one prompt for `recipient`'s next quiet moment. Refused once its queue is
    /// full: the messages of one flooded recipient are one joined prompt, and an
    /// unbounded queue is both a memory problem and a way to bury a later message.
    fn enqueue_message(&self, recipient: &str, text: String) -> Result<(), ManagerError> {
        let token = {
            let mut queues = lock(&self.orch().queues);
            let q = queues.entry(recipient.to_string()).or_default();
            let bytes = q.prompts.iter().map(|p| p.len()).sum::<usize>() + text.len();
            if q.prompts.len() >= MAX_QUEUED_PROMPTS || bytes > MAX_QUEUED_BYTES {
                let held = q.prompts.len();
                if held == 0 {
                    // A single oversized prompt: leave no empty queue behind.
                    queues.remove(recipient);
                }
                return Err(ManagerError::Invalid(format!(
                    "Agent {recipient}'s message queue is full ({held} queued prompts, \
                     {MAX_QUEUED_PROMPTS} at most, {MAX_QUEUED_BYTES} bytes at most)"
                )));
            }
            q.prompts.push(text);
            q.token += 1;
            q.token
        };
        let manager = self.clone();
        let recipient = recipient.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(QUIET).await;
            let prompts = {
                let mut queues = lock(&manager.orch().queues);
                match queues.get(&recipient) {
                    Some(q) if q.token == token => queues
                        .remove(&recipient)
                        .map(|q| q.prompts)
                        .unwrap_or_default(),
                    _ => return,
                }
            };
            manager.deliver(&recipient, prompts.join("\n\n")).await;
        });
        Ok(())
    }

    async fn deliver(&self, recipient: &str, prompt: String) {
        let mut last = String::new();
        for attempt in 0..3u32 {
            let gone = self
                .lock()
                .get(recipient)
                .is_none_or(|a| a.record.archived_at.is_some());
            if gone {
                tracing::info!(recipient, "agent message dropped: the recipient is gone");
                return;
            }
            match self
                .send(recipient, &prompt, ActiveTurnBehavior::Steer)
                .await
            {
                Ok(d) => {
                    tracing::debug!(recipient, disposition = ?d, "agent message delivered");
                    return;
                }
                Err(e) => {
                    last = e.to_string();
                    tracing::warn!(recipient, attempt, error = %e, "agent message delivery failed");
                    tokio::time::sleep(Duration::from_millis(1000 * 2u64.pow(attempt))).await;
                }
            }
        }
        // Never a silent drop: the sender and the owner both see that the message died.
        tracing::error!(recipient, error = %last, "agent message undelivered after 3 tries");
        self.note(
            recipient,
            lucina_agents::timeline::NotificationLevel::Warning,
            format!("A queued agent message could not be delivered: {last}"),
        );
    }

    /// May agent `from` message agent `to`? Its children, its parent, and the peer chats it
    /// is linked with.
    pub fn may_message(&self, from: &str, to: &str) -> Result<(), ManagerError> {
        let agents = self.lock();
        let target = agents
            .get(to)
            .ok_or_else(|| ManagerError::NotFound(to.to_string()))?;
        let parent_of_from = agents
            .get(from)
            .and_then(|a| a.record.labels.get(PARENT_LABEL));
        // Either side's label links them ([`Manager::is_peer_of`]; the lock is held here, so
        // the link is read rather than asked for).
        let links = |x: &str, y: &str| {
            agents
                .get(x)
                .is_some_and(|a| parse_peers(&a.record.labels).iter().any(|p| p == y))
        };
        if target.record.labels.get(PARENT_LABEL).map(String::as_str) == Some(from)
            || parent_of_from.map(String::as_str) == Some(to)
            || (from != to && (links(from, to) || links(to, from)))
        {
            Ok(())
        } else {
            Err(ManagerError::NotYourAgent(format!(
                "Agent {to} is neither a subagent nor the parent of this agent, nor a linked peer"
            )))
        }
    }

    /// Whether `child` is `parent`'s subagent.
    pub fn is_child_of(&self, child: &str, parent: &str) -> bool {
        self.lock()
            .get(child)
            .is_some_and(|a| a.record.labels.get(PARENT_LABEL).map(String::as_str) == Some(parent))
    }

    /// Whether `a` and `b` are linked as peers. One side's label is enough: a link the other
    /// half lost (its record was rewritten, a peer list was truncated) still lets them talk.
    pub fn is_peer_of(&self, a: &str, b: &str) -> bool {
        if a.is_empty() || b.is_empty() || a == b {
            return false;
        }
        let agents = self.lock();
        let links = |x: &str, y: &str| {
            agents
                .get(x)
                .is_some_and(|chat| parse_peers(&chat.record.labels).iter().any(|p| p == y))
        };
        links(a, b) || links(b, a)
    }

    /// The chats `id` is linked with, in link order. A peer that has gone (deleted, or never
    /// existed) drops out of the listing; the label keeps its name for the other half.
    pub fn list_peers(&self, caller: &Caller, id: &str) -> Result<Vec<PeerInfo>, ManagerError> {
        self.may_read(caller, id)?;
        Ok(self.peers_of(id))
    }

    fn peers_of(&self, id: &str) -> Vec<PeerInfo> {
        let agents = self.lock();
        let Some(a) = agents.get(id) else {
            return Vec::new();
        };
        parse_peers(&a.record.labels)
            .iter()
            .filter_map(|p| agents.get(p))
            .map(peer_info)
            .collect()
    }

    /// The two chats a peer operation joins: they must exist, not be archived, and not be
    /// one chat. Their names come back for the timeline notes.
    fn check_pair(&self, a: &str, b: &str, what: &str) -> Result<(String, String), ManagerError> {
        if a == b {
            return Err(ManagerError::Invalid(format!(
                "An agent can't {what} itself"
            )));
        }
        let agents = self.lock();
        let names = |id: &str| -> Result<String, ManagerError> {
            let agent = agents
                .get(id)
                .ok_or_else(|| ManagerError::NotFound(id.to_string()))?;
            if agent.record.archived_at.is_some() {
                return Err(ManagerError::Invalid(format!(
                    "Agent {id} is archived; unarchive it first"
                )));
            }
            Ok(chat_name(agent))
        };
        Ok((names(a)?, names(b)?))
    }

    /// Link two chats as peers, on both sides (module docs). Idempotent: a pair already
    /// linked stays as it is and says nothing new on their timelines.
    pub fn link_peer(
        &self,
        caller: &Caller,
        id: &str,
        peer_id: &str,
    ) -> Result<Vec<PeerInfo>, ManagerError> {
        if !caller.is_owner() {
            return Err(ManagerError::NotOwner(
                "Only the owner links a chat to a peer".into(),
            ));
        }
        let (name, peer_name) = self.check_pair(id, peer_id, "link with")?;
        {
            let agents = self.lock();
            let full = |x: &str, y: &str| match agents.get(x) {
                Some(a) => {
                    let peers = parse_peers(&a.record.labels);
                    !peers.iter().any(|p| p == y) && peers.len() >= MAX_PEERS
                }
                None => false,
            };
            if full(id, peer_id) || full(peer_id, id) {
                return Err(ManagerError::Invalid(format!(
                    "A chat is linked to at most {MAX_PEERS} peers"
                )));
            }
        }
        // Both halves go in under one lock, each written on its own: a HashMap hands out one
        // mutable agent at a time.
        let added = {
            let mut agents = self.lock();
            let mut add = |who: &str, other: &str| -> Result<bool, ManagerError> {
                let a = agents
                    .get_mut(who)
                    .ok_or_else(|| ManagerError::NotFound(who.to_string()))?;
                let mut peers = parse_peers(&a.record.labels);
                if peers.iter().any(|p| p == other) {
                    return Ok(false);
                }
                peers.push(other.to_string());
                write_peers(&mut a.record.labels, &peers);
                self.persist(a);
                self.publish_state(a);
                Ok(true)
            };
            let this_side = add(id, peer_id)?;
            let that_side = add(peer_id, id)?;
            this_side || that_side
        };
        if added {
            self.note(
                id,
                Info,
                format!("Linked peer chat {peer_name} ({peer_id})"),
            );
            self.note(peer_id, Info, format!("Linked peer chat {name} ({id})"));
        }
        self.bump();
        Ok(self.peers_of(id))
    }

    /// Cut the link between two chats, on both sides. Unlinking a pair that isn't linked is
    /// nothing: the listing is what it was.
    pub fn unlink_peer(
        &self,
        caller: &Caller,
        id: &str,
        peer_id: &str,
    ) -> Result<Vec<PeerInfo>, ManagerError> {
        if !caller.is_owner() {
            return Err(ManagerError::NotOwner(
                "Only the owner unlinks a chat from its peer".into(),
            ));
        }
        if id == peer_id {
            return Err(ManagerError::Invalid(
                "An agent can't unlink itself from itself".into(),
            ));
        }
        {
            let mut agents = self.lock();
            let mut cut = |who: &str, other: &str| {
                let Some(a) = agents.get_mut(who) else {
                    return;
                };
                let linked = parse_peers(&a.record.labels);
                let peers: Vec<String> = linked.iter().filter(|p| *p != other).cloned().collect();
                if peers.len() == linked.len() {
                    return;
                }
                write_peers(&mut a.record.labels, &peers);
                self.persist(a);
                self.publish_state(a);
            };
            cut(id, peer_id);
            cut(peer_id, id);
        }
        self.bump();
        Ok(self.peers_of(id))
    }

    /// A chat that was swapped for another one keeps its peers: every link that named
    /// `old_id` names `new_id` instead, so a peer chat goes on talking to the same task on
    /// its new model.
    pub fn migrate_peer_links(&self, old_id: &str, new_id: &str) {
        let mut agents = self.lock();
        let linked: Vec<String> = agents
            .values()
            .filter(|a| a.record.id != new_id)
            .filter(|a| parse_peers(&a.record.labels).iter().any(|p| p == old_id))
            .map(|a| a.record.id.clone())
            .collect();
        for who in linked {
            if let Some(a) = agents.get_mut(&who) {
                let mut peers: Vec<String> = Vec::new();
                for p in parse_peers(&a.record.labels) {
                    let p = if p == old_id { new_id.to_string() } else { p };
                    if p != who && !peers.contains(&p) {
                        peers.push(p);
                    }
                }
                write_peers(&mut a.record.labels, &peers);
                self.persist(a);
                self.publish_state(a);
            }
        }
        // The superseded chat keeps no peer reach of its own: its copy of the link goes, so the
        // archived source can no longer read or message the peers that now belong to the
        // continuation, even if it is ever unarchived (S4).
        if let Some(a) = agents.get_mut(old_id) {
            if a.record.labels.remove(PEERS_LABEL).is_some() {
                self.persist(a);
                self.publish_state(a);
            }
        }
    }

    /// The owner sends one chat's news to another: [`Manager::send_from_agent`] as if the
    /// first had written it itself, its last reply along, and a line on its own timeline
    /// saying what left. `link_peers` links the two first, so they go on talking on their
    /// own afterwards.
    pub fn relay_message(
        &self,
        caller: &Caller,
        from_id: &str,
        to_id: &str,
        message: &str,
        include_last_reply: bool,
        link_peers: bool,
    ) -> Result<String, ManagerError> {
        if !caller.is_owner() {
            return Err(ManagerError::NotOwner(
                "Only the owner relays a message from one chat to another".into(),
            ));
        }
        let (from_name, to_name) = self.check_pair(from_id, to_id, "relay from")?;
        if link_peers {
            self.link_peer(caller, from_id, to_id)?;
        }
        let reply = include_last_reply
            .then(|| self.last_assistant_message(from_id))
            .flatten();
        let said = message.trim();
        let mut text = String::new();
        if let Some(reply) = reply.filter(|r| !r.trim().is_empty()) {
            text.push_str(&format!(
                "What I answered last in chat {from_name} ({from_id}):\n{}\n\n",
                clip(&reply, MAX_RELAY_REPLY)
            ));
        }
        if !said.is_empty() {
            text.push_str(said);
        }
        if text.trim().is_empty() {
            return Err(ManagerError::Invalid(
                "Nothing to relay: no message, and this chat has no last reply".into(),
            ));
        }
        // The reply hint is only true of a linked pair: a relay between two chats that were
        // not linked stays a one-way message the owner carried (S7).
        let linked = self.is_peer_of(from_id, to_id);
        if linked {
            text.push_str(&format!(
                "\n\n(You are linked with chat {from_id}; you can reply directly using send_agent_prompt.)"
            ));
        }
        let message_id = self.send_from_agent(from_id, to_id, &text, false)?;
        let preview = match clip(said, 200).trim() {
            "" => "its last reply".to_string(),
            what => what.to_string(),
        };
        self.note(
            from_id,
            Info,
            if linked {
                format!("Sent message to peer chat {to_name}: {preview}")
            } else {
                format!("Relayed message to chat {to_name}: {preview}")
            },
        );
        self.bump();
        Ok(message_id)
    }

    /// Watch the subscriptions: on every change, and every 5 s.
    pub fn spawn_finish_watcher(&self) {
        let manager = self.clone();
        tokio::spawn(async move {
            let mut rx = manager.inner.generation.subscribe();
            let mut closing = manager.closing();
            loop {
                manager.check_finishes();
                tokio::select! {
                    r = rx.changed() => if r.is_err() { return },
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                    _ = closing.wait_for(|c| *c) => return,
                }
            }
        });
    }
}

enum Outcome {
    Wait { changed: bool },
    Drop,
    Permission(Vec<PermissionRequest>, String),
    Done(FinishReason, String, Option<String>),
}
