//! Resume agents that were cut off (TC-C105): `POST /agents/resume`, `lagent resume`.
//!
//! - Targets resolve by agent id or unique prefix, run id in a title (newest), or workspace
//!   (newest). Archived agents count and are unarchived when resumed in place.
//! - Running agents are left alone and reported as running. Normally ended agents are left alone
//!   unless explicitly named with `--again`.
//! - When an agent's own provider has not refused and answers within [`RESUME_PROBE_TIMEOUT`]
//!   (60 s), the same session goes on with a short continuation message.
//! - When its provider already refused, or refuses within 60 s, a new agent starts in the same
//!   workspace through the router ([`Manager::route`]) — never through the raw chain, no second
//!   chooser — with the original task, the resume message, and inherited title and labels, and
//!   the old agent is archived with a link to the new one (reusing [`super::handoff`]'s linking
//!   labels and helpers).
//! - Allowed lanes/models: Qoder, Antigravity with `gemini-helium` or `gemini-4-hydrogen`
//!   (checked through [`crate::providers::antigravity::may_use_model`]), Claude with
//!   `claude-haiku-5-5` at `medium` only, and OpenCode. Never another model of these providers,
//!   and never a paid-by-use one.
//! - Batch resumes run up to the daemon's caps and queue the rest using the daemon's own FIFO
//!   queue ([`CreateRequest::queue`]).
//! - Two concurrent resume calls for the same agent start only one.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use lucina_agents::external as ext;
use lucina_agents::fork_context::{self, Boundary};
use lucina_agents::timeline::NotificationLevel::Info;
use lucina_agents::{AgentStatus, TimelineItem};
use serde::{Deserialize, Serialize};

use super::breaker::{
    is_auth_failure, is_qoder_auth_failure, is_qoder_quota_failure, is_subscription_failure,
};
use super::handoff::{
    self, carry_mode, original_task, CONTINUED_FROM_LABEL, CONTINUED_ON_LABEL,
    CONTINUED_PROVIDER_LABEL, COUNT_LABEL, HANDOFF_LABEL, TRIED_LABEL,
};
use super::routing::KIND_LABEL;
use super::{
    ActiveTurnBehavior, Agent, Caller, CreateRequest, Manager, ManagerError, JUNO_LABEL,
    QUEUED_LABEL, QUEUE_POSITION_LABEL,
};
use crate::lane::Outcome;
use crate::providers::antigravity;
use crate::router::Kind;

/// How long a same-session resume waits to see whether its provider answers or refuses.
pub const RESUME_PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// Human-readable summary of the lanes and models `lagent resume` may use.
pub const ALLOWED_LANES_HELP: &str = "allowed lanes: qoder, antigravity (gemini-helium, gemini-4-hydrogen), claude (claude-haiku-5-5 at medium), opencode (models ending in -free)";

const RESTART_NOTE: &str = "The agent daemon restarted; this run was interrupted.";

/// Request body for `POST /agents/resume`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeRequest {
    /// Agent ids (or prefixes), run ids (in titles), or workspaces.
    #[serde(default)]
    pub targets: Vec<String>,
    /// Resume cut-off agents belonging to this lead (e.g. `TC`).
    #[serde(default)]
    pub lead: Option<String>,
    /// Resume every cut-off agent.
    #[serde(default)]
    pub all_cut_off: bool,
    /// Override target provider (also accepts `provider/model`).
    #[serde(default)]
    pub provider: Option<String>,
    /// Override target model.
    #[serde(default)]
    pub model: Option<String>,
    /// Report what would happen without unarchiving, starting, queueing, or archiving.
    #[serde(default)]
    pub dry_run: bool,
    /// Also resume agents that ended normally when explicitly named.
    #[serde(default)]
    pub again: bool,
}

/// Result for one resolved agent.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeItem {
    pub target: String,
    pub label: String,
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_agent_id: Option<String>,
    /// `resumed`, `continued`, `queued`, `running`, `completed`, `already_resuming`, `skipped`, `error`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// `same_session` or `handover`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub archived_old: bool,
    pub unarchived: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response body for `POST /agents/resume`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeOutcome {
    pub dry_run: bool,
    pub items: Vec<ResumeItem>,
    pub started: Vec<String>,
    pub queued: Vec<String>,
    pub skipped: Vec<String>,
}

/// In-flight guard so two concurrent resume calls for the same agent start only one.
fn in_flight() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

struct ResumeGuard {
    id: String,
}

impl ResumeGuard {
    fn acquire(id: &str) -> Option<Self> {
        let mut set = in_flight().lock().unwrap_or_else(|p| p.into_inner());
        set.insert(id.to_string())
            .then(|| Self { id: id.to_string() })
    }
}

impl Drop for ResumeGuard {
    fn drop(&mut self) {
        let mut set = in_flight().lock().unwrap_or_else(|p| p.into_inner());
        set.remove(&self.id);
    }
}

struct ResolvedTarget {
    id: String,
    target: String,
    explicit: bool,
}

struct ChosenLane {
    name: String,
    provider: String,
    model: Option<String>,
    thinking: Option<String>,
    mode: Option<String>,
}

enum ProbeResult {
    Answered,
    Refused(String),
}

/// Split an optional `provider` (which may carry `provider/model`) and explicit `model`.
fn split_provider_spec(
    provider: Option<&str>,
    model: Option<&str>,
) -> Result<(Option<String>, Option<String>), ManagerError> {
    let provider = provider.map(str::trim).filter(|s| !s.is_empty());
    let model = model.map(str::trim).filter(|s| !s.is_empty());
    if model.is_some() && provider.is_none() {
        return Err(ManagerError::Invalid(format!(
            "--model requires --provider; pass --provider <P> --model <M> ({ALLOWED_LANES_HELP})"
        )));
    }
    let Some(p) = provider else {
        return Ok((None, None));
    };
    if let Some((prov, embedded_model)) = p.split_once('/') {
        let prov = prov.trim().to_ascii_lowercase();
        let embedded = embedded_model.trim();
        let final_model = model
            .map(str::to_string)
            .or_else(|| (!embedded.is_empty()).then(|| embedded.to_string()));
        Ok((Some(prov), final_model))
    } else {
        Ok((Some(p.to_ascii_lowercase()), model.map(str::to_string)))
    }
}

/// The free OpenCode model the router names (`src/router.rs`).
fn default_opencode_model() -> String {
    crate::router::Settings::default()
        .agents
        .into_iter()
        .find(|e| e.provider == "opencode")
        .and_then(|e| e.model)
        .unwrap_or_else(|| "opencode/deepseek-v4.1-flash-free".to_string())
}

/// Validate a `(provider, model, thinking)` tuple against the owner's resume policy.
/// Returns the normalized `(provider, model, thinking)` to launch with.
/// `mock` and `mock-alt` are refused here; use [`validate_lane_with`] or
/// [`Manager::validate_resume_lane`] when checking against a daemon's registered providers.
#[cfg(test)]
pub fn validate_lane(
    provider: &str,
    model: Option<&str>,
    thinking: Option<&str>,
) -> Result<(String, Option<String>, Option<String>), String> {
    validate_lane_with(provider, model, thinking, false)
}

/// Like [`validate_lane`], allowing `mock` and `mock-alt` only when `mock_registered` is true.
pub fn validate_lane_with(
    provider: &str,
    model: Option<&str>,
    thinking: Option<&str>,
    mock_registered: bool,
) -> Result<(String, Option<String>, Option<String>), String> {
    let prov = provider.trim().to_ascii_lowercase();
    let model = model.map(str::trim).filter(|s| !s.is_empty());
    let thinking = thinking.map(str::trim).filter(|s| !s.is_empty());

    if prov == "codex" || prov == "deepseek-paid" {
        return Err(format!(
            "provider `{prov}` is not allowed for resume (paid/forbidden); {ALLOWED_LANES_HELP}"
        ));
    }
    if let Some(m) = model {
        if m.to_ascii_lowercase().contains("paid") {
            return Err(format!(
                "model `{m}` is paid by use and not allowed for resume; {ALLOWED_LANES_HELP}"
            ));
        }
    }

    match prov.as_str() {
        "qoder" => Ok((
            prov,
            model.map(str::to_string),
            thinking.map(str::to_string),
        )),
        "opencode" => {
            let m = match model {
                Some(m) => m.to_string(),
                None => default_opencode_model(),
            };
            if !m.to_ascii_lowercase().ends_with("-free") {
                return Err(format!(
                    "opencode model `{m}` is not allowed for resume (only models ending in -free); {ALLOWED_LANES_HELP}"
                ));
            }
            Ok((prov, Some(m), thinking.map(str::to_string)))
        }
        "mock" | "mock-alt" => {
            if !mock_registered {
                return Err(format!(
                    "provider `{prov}` is not registered in this daemon; {ALLOWED_LANES_HELP}"
                ));
            }
            Ok((
                prov,
                model.map(str::to_string),
                thinking.map(str::to_string),
            ))
        }
        antigravity::ID => {
            let m = model.unwrap_or(antigravity::ALLOWED_MODELS[0]);
            if !antigravity::may_use_model(m) {
                return Err(format!(
                    "antigravity model `{m}` is not allowed for resume; {ALLOWED_LANES_HELP}"
                ));
            }
            Ok((prov, Some(m.to_string()), thinking.map(str::to_string)))
        }
        "claude" => {
            let Some(m) = model else {
                return Err(format!(
                    "claude needs --model claude-haiku-5-5 at medium; {ALLOWED_LANES_HELP}"
                ));
            };
            let base = m
                .to_ascii_lowercase()
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_string();
            if base != "claude-haiku-5-5" {
                return Err(format!(
                    "claude model `{m}` is not allowed for resume; {ALLOWED_LANES_HELP}"
                ));
            }
            if let Some(t) = thinking {
                if !t.eq_ignore_ascii_case("medium") {
                    return Err(format!(
                        "claude effort `{t}` is not allowed for resume (only medium); {ALLOWED_LANES_HELP}"
                    ));
                }
            }
            Ok((prov, Some("claude-haiku-5-5".into()), Some("medium".into())))
        }
        other => Err(format!(
            "provider `{other}` is not allowed for resume; {ALLOWED_LANES_HELP}"
        )),
    }
}

/// Extract a run id like `TC-R435` from a title.
pub fn extract_run_id(title: &str) -> Option<String> {
    let bytes = title.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let prefix_len = i - start;
        if (1..=6).contains(&prefix_len)
            && i + 2 < bytes.len()
            && bytes[i] == b'-'
            && (bytes[i + 1] == b'R' || bytes[i + 1] == b'r')
            && bytes[i + 2].is_ascii_digit()
        {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let end_ok = j == bytes.len() || !bytes[j].is_ascii_alphanumeric();
            let start_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            if start_ok && end_ok {
                return Some(title[start..j].to_ascii_uppercase());
            }
            i = j;
            continue;
        }
        i += 1;
    }
    None
}

/// True when `title` contains `run_id` as a whole token (case-insensitive).
pub fn title_has_run_id(title: &str, run_id: &str) -> bool {
    let hay = title.to_ascii_lowercase();
    let needle = run_id.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return false;
    }
    let hb = hay.as_bytes();
    let nb = needle.as_bytes();
    let mut from = 0;
    while let Some(pos) = hay[from..].find(&needle) {
        let start = from + pos;
        let end = start + nb.len();
        let left_ok = start == 0 || !hb[start - 1].is_ascii_alphanumeric();
        let right_ok = end == hb.len() || !hb[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

/// The lead prefix of a run id (`TC-R435` -> `TC`).
pub fn lead_of_run_id(run_id: &str) -> Option<&str> {
    let (prefix, rest) = run_id
        .split_once("-R")
        .or_else(|| run_id.split_once("-r"))?;
    (!prefix.is_empty() && !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        .then_some(prefix)
}

fn agent_matches_lead(title: Option<&str>, labels: &BTreeMap<String, String>, lead: &str) -> bool {
    let want = lead.trim();
    if want.is_empty() {
        return false;
    }
    if let Some(l) = labels.get("lucina.lead").or_else(|| labels.get("lead")) {
        if l.eq_ignore_ascii_case(want) {
            return true;
        }
    }
    title
        .and_then(extract_run_id)
        .and_then(|r| lead_of_run_id(&r).map(|p| p.eq_ignore_ascii_case(want)))
        .unwrap_or(false)
}

/// The short message sent to a resumed session or handover.
pub fn resume_message(reason: &str) -> String {
    let why = reason.trim();
    let why = if why.is_empty() {
        "an interruption"
    } else {
        why
    };
    format!(
        "You were cut off by {why}, not by a mistake of yours. Read `git status`, `git diff` and `git log`, keep what is right, and go on with the same task."
    )
}

/// Prompt sent to a new agent on handover: keeps the exact resume message and wraps the
/// original task with [`handoff::continuation_prompt`] so future handovers recover it.
pub fn handover_prompt(from_label: &str, reason: &str, task: &str, status: Option<&str>) -> String {
    let msg = resume_message(reason);
    let cont = handoff::continuation_prompt(from_label, reason, task, status);
    format!("{msg}\n\n{cont}")
}

/// Kind of provider refusal detected from an agent's last turn message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RefusalKind {
    Quota,
    Refused,
}

/// How an agent's last turn actually stands or ended, independent of whether
/// a daemon restart later transitioned `idle` to `closed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LastTurnOutcome {
    Running,
    Completed,
    Quota(String),
    Refused(String),
    Error(String),
    Stopped(String),
}

impl LastTurnOutcome {
    pub(super) fn is_cut_off(&self) -> bool {
        matches!(
            self,
            LastTurnOutcome::Quota(_)
                | LastTurnOutcome::Refused(_)
                | LastTurnOutcome::Error(_)
                | LastTurnOutcome::Stopped(_)
        )
    }

    pub(super) fn reason(&self) -> Option<&str> {
        match self {
            LastTurnOutcome::Quota(r)
            | LastTurnOutcome::Refused(r)
            | LastTurnOutcome::Error(r)
            | LastTurnOutcome::Stopped(r) => Some(r.as_str()),
            LastTurnOutcome::Running | LastTurnOutcome::Completed => None,
        }
    }
}

/// Whether `text` indicates a provider refusal / outage / quota / auth failure.
/// Used for error/failure texts where the turn already failed.
pub fn is_provider_refusal_text(provider: &str, text: &str) -> bool {
    if crate::providers::acp::quota_reply_error(text).is_some() {
        return true;
    }
    let t = text.to_ascii_lowercase();
    if t.contains("code: quota")
        || t.contains("individual quota reached")
        || t.contains("upgrade your subscription to increase your limits")
        || t.contains("upgrade your plan to continue")
        || t.contains("exceeded your monthly quota")
        || t.contains("exceeded your current quota")
        || t.contains("quota exceeded")
        || t.contains("insufficient_quota")
        || t.contains("quota_exhausted")
        || t.contains("out of quota")
        || t.contains("free usage limit reached")
        || t.contains("http 403")
        || t.contains("status 403")
        || t.contains("403 forbidden")
        || t.contains("forbidden")
        || t.contains("refused")
        || t.contains("429")
        || t.contains("rate limit")
        || t.contains("rate-limit")
        || t.contains("usage limit")
        || t.contains("session limit")
        || t.contains("weekly limit")
        || is_subscription_failure(&t)
        || is_auth_failure(&t)
    {
        return true;
    }
    if provider == "qoder" && (is_qoder_auth_failure(&t) || is_qoder_quota_failure(&t)) {
        return true;
    }
    false
}

/// Match a provider refusal/quota notice written as the **last assistant message** of a
/// normally-ended turn. Unlike [`is_provider_refusal_text`], this requires the whole
/// provider phrase (via [`crate::providers::acp::quota_reply_error`] or an anchored prefix
/// of a short reply), so a normal report that merely mentions "quota" or "429" never matches.
pub(super) fn reply_refusal(provider: &str, reply: &str) -> Option<(RefusalKind, String)> {
    if let Some(line) = crate::providers::acp::quota_reply_error(reply) {
        return Some((RefusalKind::Quota, line));
    }
    let trimmed = reply.trim();
    if trimmed.is_empty() || trimmed.len() >= 400 {
        return None;
    }
    let whole = crate::providers::acp::normalize_notice_prefix(trimmed);
    let clip = |s: &str| s.chars().take(160).collect::<String>();

    const REFUSED_PHRASES: &[&str] = &[
        "http 403 forbidden",
        "status 403 forbidden",
        "http 403",
        "status 403",
        "403 forbidden",
        "failed to authenticate",
        "claude code can't use your claude subscription",
        "can't use your claude subscription",
        "your plan has ended",
        "plan has ended",
        "payment is past due",
        "subscription has expired",
        "oauth session expired",
        "please sign in",
    ];
    if REFUSED_PHRASES
        .iter()
        .any(|p| crate::providers::acp::starts_with_notice_phrase(&whole, p))
    {
        return Some((RefusalKind::Refused, clip(trimmed)));
    }

    const QUOTA_PHRASES: &[&str] = &[
        "you've hit your weekly limit",
        "you've hit your session limit",
        "free usage limit reached",
        "exceeded your current quota",
        "quota exceeded",
        "insufficient_quota",
        "quota_exhausted",
        "out of quota",
        "code: quota",
        "http 429 too many requests",
        "status 429 too many requests",
        "http 429",
        "status 429",
        "too many requests",
        "rate limit exceeded",
        "rate limit reached",
        "rate-limit exceeded",
        "rate_limit_exceeded",
        "upgrade your subscription to increase your limits",
    ];
    if QUOTA_PHRASES
        .iter()
        .any(|p| crate::providers::acp::starts_with_notice_phrase(&whole, p))
        || (provider == "qoder"
            && crate::providers::acp::starts_with_notice_phrase(
                &whole,
                "remotechat.stream failed (403)",
            ))
    {
        return Some((RefusalKind::Quota, clip(trimmed)));
    }

    None
}

fn first_non_empty_line(text: &str, max_chars: usize) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(max_chars)
        .collect()
}

/// Slice rows belonging to the last turn (everything after the last `UserMessage`).
pub(super) fn last_turn_rows(rows: &[lucina_agents::TimelineRow]) -> &[lucina_agents::TimelineRow] {
    match rows
        .iter()
        .rposition(|r| matches!(r.item, TimelineItem::UserMessage { .. }))
    {
        Some(idx) => &rows[idx + 1..],
        None => rows,
    }
}

/// Slice rows belonging to the last assistant segment of the last turn
/// (everything after the last `UserMessage` or `Notification`).
fn last_message_rows(rows: &[lucina_agents::TimelineRow]) -> &[lucina_agents::TimelineRow] {
    match rows.iter().rposition(|r| {
        matches!(
            r.item,
            TimelineItem::UserMessage { .. } | TimelineItem::Notification { .. }
        )
    }) {
        Some(idx) => &rows[idx + 1..],
        None => rows,
    }
}

/// Classify an error/failure text into `Refused`, `Quota`, `Stopped`, or `Error`,
/// combining the existing `breaker`, `acp`, `left`, and `resume` rules in one place.
pub(super) fn classify_failure_text(provider: &str, failure_text: &str) -> LastTurnOutcome {
    let t = failure_text.to_ascii_lowercase();
    let reason = {
        let line = first_non_empty_line(failure_text, 160);
        if line.is_empty() {
            "turn failed".to_string()
        } else {
            line
        }
    };

    // Qoder's remotechat.stream 403 is a quota/rate failure, not a login refusal.
    if provider == "qoder" && t.contains("remotechat.stream failed (403)") {
        return LastTurnOutcome::Quota(reason);
    }

    // Check refused (403, billing, sign-in, subscription) before quota so "billing" lands in refused.
    if [
        "403",
        "forbidden",
        "billing",
        "payment required",
        "402",
        "sign-in",
        "sign in",
        "please sign",
        "logged out",
        "login",
        "log in",
        "failed to authenticate",
        "authentication",
        "unauthoriz",
        "401",
        "credential",
        "api key",
        "permission_error",
    ]
    .iter()
    .any(|k| t.contains(k))
        || is_subscription_failure(&t)
        || is_auth_failure(&t)
        || (provider == "qoder" && is_qoder_auth_failure(&t))
    {
        return LastTurnOutcome::Refused(reason);
    }

    if crate::providers::acp::quota_reply_error(failure_text).is_some()
        || [
            "individual quota reached",
            "quota",
            "rate limit",
            "rate-limit",
            "rate_limit",
            "usage limit",
            "usage_limit",
            "weekly limit",
            "daily limit",
            "monthly limit",
            "session limit",
            "hit your limit",
            "too many requests",
            "429",
            "code: quota",
            "insufficient_quota",
            "insufficient credits",
            "out of credits",
            "credits",
            "exhausted",
        ]
        .iter()
        .any(|k| t.contains(k))
        || (provider == "qoder" && is_qoder_quota_failure(&t))
    {
        return LastTurnOutcome::Quota(reason);
    }

    if [
        "interrupted",
        "daemon restarted",
        "cancelled",
        "canceled",
        "aborted",
    ]
    .iter()
    .any(|k| t.contains(k))
    {
        return LastTurnOutcome::Stopped(reason);
    }

    LastTurnOutcome::Error(reason)
}

fn error_text_from_rows(rows: &[lucina_agents::TimelineRow]) -> Option<String> {
    rows.iter().rev().find_map(|r| match &r.item {
        TimelineItem::Error { message } => Some(message.clone()),
        TimelineItem::AssistantMessage { text, .. }
            if text.starts_with(lucina_agents::events::SYSTEM_ERROR_PREFIX) =>
        {
            Some(text.clone())
        }
        _ => None,
    })
}

/// Same logic as [`classify_last_turn`], taking only the needed record fields so callers
/// like `lagent left` do not have to clone full `AgentRecord`s for every agent.
pub(super) fn classify_last_turn_parts(
    status: AgentStatus,
    provider: &str,
    last_error: Option<&str>,
    has_uncontinued_handoff: bool,
    rows: &[lucina_agents::TimelineRow],
) -> LastTurnOutcome {
    match status {
        AgentStatus::Initializing | AgentStatus::Running => LastTurnOutcome::Running,
        AgentStatus::Error => {
            let turn = last_turn_rows(rows);
            let row_err = error_text_from_rows(turn).or_else(|| error_text_from_rows(rows));
            let combined = format!(
                "{}\n{}",
                last_error.unwrap_or_default(),
                row_err.as_deref().unwrap_or_default()
            );
            classify_failure_text(provider, &combined)
        }
        AgentStatus::Idle | AgentStatus::Closed => {
            if let Some(err) = last_error.filter(|s| !s.trim().is_empty()) {
                return classify_failure_text(provider, err);
            }
            if has_uncontinued_handoff {
                return LastTurnOutcome::Stopped("a hand-off interruption".into());
            }
            let turn = last_turn_rows(rows);
            if turn.iter().rev().any(|r| {
                matches!(&r.item, TimelineItem::Notification { message, .. } if message == RESTART_NOTE)
            }) {
                return LastTurnOutcome::Stopped("a daemon restart".into());
            }
            if let Some(msg) = super::last_assistant_text(last_message_rows(rows)) {
                if let Some((kind, line)) = reply_refusal(provider, &msg) {
                    return match kind {
                        RefusalKind::Quota => LastTurnOutcome::Quota(line),
                        RefusalKind::Refused => LastTurnOutcome::Refused(line),
                    };
                }
            }
            LastTurnOutcome::Completed
        }
    }
}

/// Single source of truth for how an agent's last turn ended, shared by `lagent left`
/// and `lagent resume`.
///
/// A daemon restart moves `idle` agents to `closed` without recording an error or a
/// restart note; those agents return [`LastTurnOutcome::Completed`]. Only an error,
/// an uncontinued hand-off, a restart note in the last turn, or a provider refusal/quota
/// phrase as the last message of the last turn counts as cut off.
pub(super) fn classify_last_turn(
    status: AgentStatus,
    record: &lucina_agents::AgentRecord,
    rows: &[lucina_agents::TimelineRow],
) -> LastTurnOutcome {
    let has_uncontinued_handoff = record.labels.contains_key(HANDOFF_LABEL)
        && !record.labels.contains_key(CONTINUED_ON_LABEL);
    classify_last_turn_parts(
        status,
        &record.provider,
        record.last_error.as_deref(),
        has_uncontinued_handoff,
        rows,
    )
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn display_label(title: Option<&str>, id: &str) -> String {
    title
        .and_then(extract_run_id)
        .unwrap_or_else(|| short_id(id))
}

fn short_reason(a: &Agent) -> String {
    classify_last_turn(a.k.status, &a.record, &a.rows)
        .reason()
        .unwrap_or("an interruption")
        .to_string()
}

fn is_running_or_busy(a: &Agent) -> bool {
    matches!(a.k.status, AgentStatus::Initializing | AgentStatus::Running)
        || a.rewinding
        || a.record.labels.contains_key(QUEUED_LABEL)
        || a.record.labels.get(HANDOFF_LABEL).map(String::as_str) == Some("pending")
}

fn is_resumable_agent(a: &Agent) -> bool {
    let r = &a.record;
    !r.internal && !r.external && !ext::is_session(&r.provider) && r.provider != ext::PROVIDER
}

fn is_cut_off(a: &Agent) -> bool {
    classify_last_turn(a.k.status, &a.record, &a.rows).is_cut_off()
}

struct HandoverCtx<'a> {
    old_id: &'a str,
    label: &'a str,
    target: &'a str,
    reason: &'a str,
    caller: &'a Caller,
    override_lane: Option<&'a (String, Option<String>, Option<String>)>,
    unarchived: bool,
}

type RecencyKey = (String, String, String);

fn recency_key(a: &Agent) -> RecencyKey {
    (
        a.record.created_at.clone(),
        a.record.updated_at.clone(),
        a.record.id.clone(),
    )
}

impl Manager {
    fn provider_already_refused(&self, a: &Agent) -> bool {
        let r = &a.record;
        if self.inner.breaker.holds(&r.provider, Utc::now()).is_some() {
            return true;
        }
        if matches!(
            classify_last_turn(a.k.status, r, &a.rows),
            LastTurnOutcome::Quota(_) | LastTurnOutcome::Refused(_)
        ) {
            return true;
        }
        let text = handoff::failure_text(a);
        if is_provider_refusal_text(&r.provider, &text) {
            return true;
        }
        if let Some((name, lane)) = self
            .inner
            .lanes
            .lane_of_provider(&r.provider, r.labels.get("lucina.lane").map(String::as_str))
        {
            if matches!(
                self.inner.lanes.classify(&name, &lane.kind, &text, None),
                Outcome::Quota(_) | Outcome::Unavailable(_)
            ) {
                return true;
            }
        }
        false
    }

    fn resolve_one_target(&self, target: &str) -> Result<String, ManagerError> {
        let t = target.trim();
        if t.is_empty() {
            return Err(ManagerError::Invalid(
                "Target cannot be empty. Pass an agent id/prefix, run id, or workspace.".into(),
            ));
        }

        // 1 & 2: Exact agent id or unique prefix (includes archived).
        let (exact_or_prefix, by_title, ws_agents) = {
            let agents = self.lock();
            if agents.contains_key(t) {
                (Ok(Some(t.to_string())), None, None)
            } else {
                let prefixes: Vec<String> = agents
                    .keys()
                    .filter(|k| k.starts_with(t))
                    .cloned()
                    .collect();
                if prefixes.len() > 1 {
                    (
                        Err(ManagerError::Ambiguous(format!(
                            "Agent id prefix `{t}` matches {} agents; pass a longer prefix.",
                            prefixes.len()
                        ))),
                        None,
                        None,
                    )
                } else if prefixes.len() == 1 {
                    (Ok(Some(prefixes[0].clone())), None, None)
                } else {
                    // 3: Run id in title (newest agent that has it, archived included).
                    let title_hit = agents
                        .values()
                        .filter(|a| is_resumable_agent(a))
                        .filter(|a| {
                            a.record
                                .title
                                .as_deref()
                                .is_some_and(|title| title_has_run_id(title, t))
                        })
                        .max_by_key(|a| recency_key(a))
                        .map(|a| a.record.id.clone());

                    // 4: Workspace match (newest agent in it, archived included).
                    let ws_ids_and_cwds: Vec<(String, String)> = self
                        .inner
                        .workspaces
                        .list(true)
                        .into_iter()
                        .filter(|w| {
                            w.workspace_id == t
                                || w.workspace_id.starts_with(t)
                                || w.name().eq_ignore_ascii_case(t)
                                || std::path::Path::new(&w.cwd)
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .is_some_and(|n| n.eq_ignore_ascii_case(t))
                                || w.cwd == t
                        })
                        .map(|w| (w.workspace_id, w.cwd))
                        .collect();

                    let ws_hit = agents
                        .values()
                        .filter(|a| is_resumable_agent(a))
                        .filter(|a| {
                            let direct_cwd = a.record.cwd == t
                                || std::path::Path::new(&a.record.cwd)
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .is_some_and(|n| n.eq_ignore_ascii_case(t));
                            let in_ws = ws_ids_and_cwds.iter().any(|(wid, cwd)| {
                                a.record.workspace_id.as_deref() == Some(wid.as_str())
                                    || a.record.cwd == *cwd
                            });
                            direct_cwd || in_ws
                        })
                        .max_by_key(|a| recency_key(a))
                        .map(|a| a.record.id.clone());

                    (Ok(None), title_hit, ws_hit)
                }
            }
        };

        if let Some(id) = exact_or_prefix? {
            return Ok(id);
        }
        if let Some(id) = by_title {
            return Ok(id);
        }
        if let Some(id) = ws_agents {
            return Ok(id);
        }
        Err(ManagerError::NotFound(format!(
            "No agent matched `{t}`. Pass an agent id/prefix, run id in title, or workspace (see `lagent ls --archived`)."
        )))
    }

    fn resolve_resume_targets(
        &self,
        req: &ResumeRequest,
    ) -> Result<Vec<ResolvedTarget>, ManagerError> {
        let has_targets = !req.targets.is_empty();
        let has_lead = req.lead.as_deref().is_some_and(|l| !l.trim().is_empty());
        if !has_targets && !has_lead && !req.all_cut_off {
            return Err(ManagerError::Invalid(
                "Nothing to resume: pass <agent id | run id | workspace> ..., --lead <LEAD>, or --all-cut-off.".into(),
            ));
        }

        let mut resolved: Vec<ResolvedTarget> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for t in &req.targets {
            let id = self.resolve_one_target(t)?;
            if seen.insert(id.clone()) {
                resolved.push(ResolvedTarget {
                    id,
                    target: t.clone(),
                    explicit: true,
                });
            }
        }

        if has_lead || req.all_cut_off {
            let lead_filter = req
                .lead
                .as_deref()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string);

            // Hydrate closed/idle agents without loaded rows so restart notes and
            // refusal messages in the last turn are visible.
            let maybe_unloaded: Vec<String> = self
                .lock()
                .values()
                .filter(|a| is_resumable_agent(a))
                .filter(|a| {
                    !a.rows_loaded && matches!(a.k.status, AgentStatus::Closed | AgentStatus::Idle)
                })
                .filter(|a| !a.record.labels.contains_key(CONTINUED_ON_LABEL))
                .filter(|a| {
                    lead_filter.as_deref().is_none_or(|l| {
                        agent_matches_lead(a.record.title.as_deref(), &a.record.labels, l)
                    })
                })
                .map(|a| a.record.id.clone())
                .collect();
            for id in maybe_unloaded {
                self.hydrate(&id);
            }

            let candidates: Vec<(String, String, Option<String>, RecencyKey)> = self
                .lock()
                .values()
                .filter(|a| is_resumable_agent(a))
                .filter(|a| !a.record.labels.contains_key(CONTINUED_ON_LABEL))
                .filter(|a| is_cut_off(a))
                .filter(|a| {
                    lead_filter.as_deref().is_none_or(|l| {
                        agent_matches_lead(a.record.title.as_deref(), &a.record.labels, l)
                    })
                })
                .map(|a| {
                    let run_id = a.record.title.as_deref().and_then(extract_run_id);
                    let label = display_label(a.record.title.as_deref(), &a.record.id);
                    (a.record.id.clone(), label, run_id, recency_key(a))
                })
                .collect();

            // When multiple cut-off agents share the same run id, keep only the newest one.
            let mut newest_by_run: BTreeMap<String, (String, String, RecencyKey)> = BTreeMap::new();
            let mut without_run: Vec<(String, String, RecencyKey)> = Vec::new();
            for (id, label, run_id, key) in candidates {
                if let Some(rid) = run_id {
                    match newest_by_run.get(&rid) {
                        Some((_, _, prev_key)) if *prev_key >= key => {}
                        _ => {
                            newest_by_run.insert(rid, (id, label, key));
                        }
                    }
                } else {
                    without_run.push((id, label, key));
                }
            }
            let mut batch: Vec<(String, String, RecencyKey)> =
                newest_by_run.into_values().collect();
            batch.extend(without_run);
            // Oldest first, matching `manager/provider_back.rs`.
            batch.sort_by(|a, b| a.2.cmp(&b.2));

            for (id, label, _) in batch {
                if seen.insert(id.clone()) {
                    resolved.push(ResolvedTarget {
                        id,
                        target: label,
                        explicit: false,
                    });
                }
            }
        }

        Ok(resolved)
    }

    /// Validate a lane against the resume policy, allowing `mock`/`mock-alt` only when this
    /// daemon really has that provider registered.
    fn validate_resume_lane(
        &self,
        provider: &str,
        model: Option<&str>,
        thinking: Option<&str>,
    ) -> Result<(String, Option<String>, Option<String>), String> {
        let key = provider.trim().to_ascii_lowercase();
        let mock_registered = self.inner.providers.contains_key(&key);
        validate_lane_with(provider, model, thinking, mock_registered)
    }

    /// Choose the handover lane using [`Manager::route`] (never the raw chain, no second chooser).
    fn pick_resume_taker(
        &self,
        kind: Kind,
        cwd: &str,
        tried: &[String],
        override_lane: Option<&(String, Option<String>, Option<String>)>,
    ) -> Result<ChosenLane, String> {
        if let Some((prov, model, thinking)) = override_lane {
            if !self.inner.providers.contains_key(prov) {
                return Err(format!(
                    "provider `{prov}` is not registered in this daemon; {ALLOWED_LANES_HELP}"
                ));
            }
            return Ok(ChosenLane {
                name: prov.clone(),
                provider: prov.clone(),
                model: model.clone(),
                thinking: thinking.clone(),
                mode: None,
            });
        }

        let ranked = self.route(kind, cwd);
        let mut reasons: Vec<String> = Vec::new();
        for r in ranked {
            if !r.open() {
                reasons.push(format!("{}: {}", r.entry.name, r.why()));
                continue;
            }
            let prov = &r.entry.provider;
            if prov == "codex" {
                reasons.push(format!("{}: codex is not allowed", r.entry.name));
                continue;
            }
            if !self.inner.providers.contains_key(prov) {
                reasons.push(format!("{}: provider not registered", r.entry.name));
                continue;
            }
            if tried.iter().any(|t| t == prov) {
                reasons.push(format!("{}: already tried/refused", r.entry.name));
                continue;
            }
            match self.validate_resume_lane(prov, r.model.as_deref(), r.entry.thinking.as_deref()) {
                Ok((p, m, th)) => {
                    return Ok(ChosenLane {
                        name: r.entry.name,
                        provider: p,
                        model: m,
                        thinking: th,
                        mode: r.entry.mode,
                    });
                }
                Err(why) => reasons.push(format!("{}: {why}", r.entry.name)),
            }
        }
        let detail = if reasons.is_empty() {
            "no routing entries configured".to_string()
        } else {
            reasons.join("; ")
        };
        Err(format!(
            "no allowed provider is open right now ({detail}). Pass --provider <P> [--model <M>] or wait for a provider to come back; {ALLOWED_LANES_HELP}"
        ))
    }

    async fn probe_same_session(&self, id: &str, prompt: &str, timeout: Duration) -> ProbeResult {
        let baseline_seq = self.lock().get(id).map(|a| a.durable_seq).unwrap_or(0);
        if let Err(e) = self.send(id, prompt, ActiveTurnBehavior::Interrupt).await {
            return ProbeResult::Refused(e.to_string());
        }
        let mut rx = self.inner.generation.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let (status, last_error, has_work_progress, has_assistant_text) = {
                let agents = self.lock();
                let Some(a) = agents.get(id) else {
                    return ProbeResult::Refused("agent disappeared during resume".into());
                };
                let mut work = false;
                let mut text_seen = false;
                for r in a.rows.iter().filter(|r| r.seq > baseline_seq) {
                    match &r.item {
                        TimelineItem::Reasoning { .. } | TimelineItem::ToolCall { .. } => {
                            work = true;
                        }
                        TimelineItem::AssistantMessage { text, .. }
                            if !text.starts_with(lucina_agents::events::SYSTEM_ERROR_PREFIX) =>
                        {
                            text_seen = true;
                        }
                        _ => {}
                    }
                }
                (a.k.status, a.record.last_error.clone(), work, text_seen)
            };
            match status {
                AgentStatus::Idle => return ProbeResult::Answered,
                AgentStatus::Error | AgentStatus::Closed => {
                    return ProbeResult::Refused(
                        last_error.unwrap_or_else(|| "provider turn failed".into()),
                    );
                }
                AgentStatus::Running if has_work_progress => return ProbeResult::Answered,
                AgentStatus::Initializing | AgentStatus::Running => {}
            }
            if tokio::time::timeout_at(deadline, rx.changed())
                .await
                .is_err()
            {
                return if has_assistant_text {
                    ProbeResult::Answered
                } else {
                    ProbeResult::Refused(format!(
                        "provider did not answer within {} s",
                        timeout.as_secs()
                    ))
                };
            }
        }
    }

    async fn handover_resume(&self, ctx: HandoverCtx<'_>) -> ResumeItem {
        let HandoverCtx {
            old_id,
            label,
            target,
            reason,
            caller,
            override_lane,
            unarchived,
        } = ctx;
        self.hydrate(old_id);
        let Some((record, task, history)) = ({
            let agents = self.lock();
            agents.get(old_id).map(|a| {
                let history = fork_context::build(
                    &a.rows,
                    &a.record.epoch,
                    Boundary::default(),
                    a.record.title.as_deref(),
                    Some(&a.record.cwd),
                )
                .map(|c| c.attachment.text)
                .ok();
                (a.record.clone(), original_task(a), history)
            })
        }) else {
            return ResumeItem {
                target: target.to_string(),
                label: label.to_string(),
                agent_id: old_id.to_string(),
                new_agent_id: None,
                status: "error".into(),
                provider: None,
                model: None,
                mode: Some("handover".into()),
                archived_old: false,
                unarchived,
                reason: Some(reason.to_string()),
                error: Some("agent not found".into()),
            };
        };

        let Some(task) = task.filter(|t| !t.trim().is_empty()) else {
            return ResumeItem {
                target: target.to_string(),
                label: label.to_string(),
                agent_id: old_id.to_string(),
                new_agent_id: None,
                status: "error".into(),
                provider: None,
                model: None,
                mode: Some("handover".into()),
                archived_old: record.archived_at.is_some(),
                unarchived,
                reason: Some(reason.to_string()),
                error: Some("no original task found in timeline to carry over".into()),
            };
        };

        let handoffs: u32 = record
            .labels
            .get(COUNT_LABEL)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let mut tried: Vec<String> = record
            .labels
            .get(TRIED_LABEL)
            .map(|t| {
                t.split(',')
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if override_lane.is_none() && !tried.contains(&record.provider) {
            tried.push(record.provider.clone());
        }
        let kind = record
            .labels
            .get(KIND_LABEL)
            .and_then(|k| Kind::parse(k))
            .unwrap_or_default();

        let taker = match self.pick_resume_taker(kind, &record.cwd, &tried, override_lane) {
            Ok(t) => t,
            Err(e) => {
                return ResumeItem {
                    target: target.to_string(),
                    label: label.to_string(),
                    agent_id: old_id.to_string(),
                    new_agent_id: None,
                    status: "error".into(),
                    provider: None,
                    model: None,
                    mode: Some("handover".into()),
                    archived_old: record.archived_at.is_some(),
                    unarchived,
                    reason: Some(reason.to_string()),
                    error: Some(e),
                };
            }
        };
        if !tried.contains(&taker.provider) {
            tried.push(taker.provider.clone());
        }

        let target_modes: Vec<String> = self
            .inner
            .providers
            .get(&taker.provider)
            .map(|p| p.info().modes.into_iter().map(|m| m.id).collect())
            .unwrap_or_default();
        let mut labels: BTreeMap<String, String> = record
            .labels
            .iter()
            .filter(|(k, _)| handoff::inherited(k))
            .filter(|(k, _)| k.as_str() != QUEUED_LABEL && k.as_str() != QUEUE_POSITION_LABEL)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if taker.provider != "claude" {
            labels.remove(JUNO_LABEL);
        }
        labels.insert(CONTINUED_FROM_LABEL.into(), old_id.to_string());
        labels.insert(TRIED_LABEL.into(), tried.join(","));
        labels.insert(COUNT_LABEL.into(), (handoffs + 1).to_string());
        labels.insert("lucina.lane".into(), taker.name.clone());

        let from_label = self.provider_label(&record.provider);
        let to_label = self.provider_label(&taker.provider);
        let status_text = Self::worktree_status(&record.cwd).await;
        let prompt = handover_prompt(&from_label, reason, &task, status_text.as_deref());

        let req = CreateRequest {
            provider: taker.provider.clone(),
            model: taker.model.clone(),
            thinking_option_id: taker.thinking.clone(),
            mode_id: carry_mode(
                record
                    .last_mode_id
                    .as_deref()
                    .or(record.config.mode_id.as_deref()),
                &target_modes,
            )
            .or_else(|| taker.mode.clone()),
            cwd: record.cwd.clone(),
            workspace_id: record.given_workspace_id().map(str::to_string),
            title: record.title.clone(),
            labels,
            tool_policy: None,
            allow_main_checkout: handoff::owner_approved(&record.labels),
            seed_context: history,
            prompt: Some(prompt),
            created_by: Some(caller.origin()),
            queue: true,
            ..CreateRequest::default()
        };

        match Box::pin(self.create(req)).await {
            Ok(snap) => {
                let is_queued = snap.labels.contains_key(QUEUED_LABEL);
                let new_short = short_id(&snap.id);
                let old_short = short_id(old_id);
                self.note(
                    &snap.id,
                    Info,
                    format!(
                        "Resumed from agent {old_short} ({from_label} was cut off by {reason})"
                    ),
                );
                let already_archived = {
                    let mut agents = self.lock();
                    if let Some(old) = agents.get_mut(old_id) {
                        old.record.labels.remove(HANDOFF_LABEL);
                        old.record
                            .labels
                            .insert(CONTINUED_ON_LABEL.into(), snap.id.clone());
                        old.record
                            .labels
                            .insert(CONTINUED_PROVIDER_LABEL.into(), taker.provider.clone());
                        let verb = if is_queued { "queued on" } else { "resumed on" };
                        self.append(
                            old,
                            TimelineItem::Notification {
                                level: Info,
                                message: format!(
                                    "{from_label} was cut off by {reason}; {verb} {to_label} as agent {new_short}"
                                ),
                            },
                            None,
                        );
                        self.persist(old);
                        self.publish_state(old);
                        old.record.archived_at.is_some()
                    } else {
                        false
                    }
                };
                self.bump();
                let archived_old = if already_archived {
                    true
                } else {
                    self.archive(old_id).await.is_ok()
                };
                ResumeItem {
                    target: target.to_string(),
                    label: label.to_string(),
                    agent_id: old_id.to_string(),
                    new_agent_id: Some(snap.id),
                    status: if is_queued {
                        "queued".into()
                    } else {
                        "resumed".into()
                    },
                    provider: Some(taker.provider),
                    model: snap.model.or(taker.model),
                    mode: Some("handover".into()),
                    archived_old,
                    unarchived,
                    reason: Some(reason.to_string()),
                    error: None,
                }
            }
            Err(e) => {
                // Clean up a stray half-created agent that never ran.
                let stray: Vec<String> = self
                    .lock()
                    .values()
                    .filter(|a| {
                        a.record.labels.get(CONTINUED_FROM_LABEL) == Some(&old_id.to_string())
                            && a.record.provider == taker.provider
                            && a.k.status == AgentStatus::Error
                            && a.rows.is_empty()
                    })
                    .map(|a| a.record.id.clone())
                    .collect();
                for s in stray {
                    let _ = self.delete(&s).await;
                }
                ResumeItem {
                    target: target.to_string(),
                    label: label.to_string(),
                    agent_id: old_id.to_string(),
                    new_agent_id: None,
                    status: "error".into(),
                    provider: Some(taker.provider),
                    model: taker.model,
                    mode: Some("handover".into()),
                    archived_old: record.archived_at.is_some(),
                    unarchived,
                    reason: Some(reason.to_string()),
                    error: Some(e.to_string()),
                }
            }
        }
    }

    async fn resume_one(
        &self,
        resolved: ResolvedTarget,
        caller: &Caller,
        override_lane: Option<&(String, Option<String>, Option<String>)>,
        dry_run: bool,
        again: bool,
    ) -> ResumeItem {
        let id = resolved.id;
        self.hydrate(&id);
        let Some((
            label,
            provider,
            model,
            thinking,
            cwd,
            kind,
            running,
            cut_off,
            continued_on,
            was_archived,
            reason,
            already_refused,
            tried,
        )) = ({
            let agents = self.lock();
            agents.get(&id).map(|a| {
                let r = &a.record;
                let label = display_label(r.title.as_deref(), &r.id);
                let kind = r
                    .labels
                    .get(KIND_LABEL)
                    .and_then(|k| Kind::parse(k))
                    .unwrap_or_default();
                let mut tried: Vec<String> = r
                    .labels
                    .get(TRIED_LABEL)
                    .map(|t| {
                        t.split(',')
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if override_lane.is_none() && !tried.contains(&r.provider) {
                    tried.push(r.provider.clone());
                }
                (
                    label,
                    r.provider.clone(),
                    r.config.model.clone(),
                    r.config.thinking_option_id.clone(),
                    r.cwd.clone(),
                    kind,
                    is_running_or_busy(a),
                    is_cut_off(a),
                    r.labels.get(CONTINUED_ON_LABEL).cloned(),
                    r.archived_at.is_some(),
                    short_reason(a),
                    self.provider_already_refused(a),
                    tried,
                )
            })
        })
        else {
            return ResumeItem {
                target: resolved.target,
                label: short_id(&id),
                agent_id: id,
                new_agent_id: None,
                status: "error".into(),
                provider: None,
                model: None,
                mode: None,
                archived_old: false,
                unarchived: false,
                reason: None,
                error: Some("agent not found".into()),
            };
        };

        if running {
            return ResumeItem {
                target: resolved.target,
                label,
                agent_id: id,
                new_agent_id: None,
                status: "running".into(),
                provider: Some(provider),
                model,
                mode: None,
                archived_old: false,
                unarchived: false,
                reason: Some("agent is currently running; left alone".into()),
                error: None,
            };
        }

        if let Some(next_id) = continued_on {
            if !(resolved.explicit && again) {
                return ResumeItem {
                    target: resolved.target,
                    label,
                    agent_id: id,
                    new_agent_id: Some(next_id.clone()),
                    status: "skipped".into(),
                    provider: Some(provider),
                    model,
                    mode: None,
                    archived_old: was_archived,
                    unarchived: false,
                    reason: Some(format!(
                        "already continued on agent {} (pass --again with its id to resume it)",
                        short_id(&next_id)
                    )),
                    error: None,
                };
            }
        }

        if !cut_off && !(resolved.explicit && again) {
            return ResumeItem {
                target: resolved.target,
                label,
                agent_id: id,
                new_agent_id: None,
                status: "completed".into(),
                provider: Some(provider),
                model,
                mode: None,
                archived_old: was_archived,
                unarchived: false,
                reason: Some("ended normally (pass --again with its id to resume)".into()),
                error: None,
            };
        }

        let forced_other_provider = override_lane.is_some_and(|(p, _, _)| p != &provider);
        let old_lane_allowed = self
            .validate_resume_lane(&provider, model.as_deref(), thinking.as_deref())
            .is_ok();
        let old_registered = self.inner.providers.contains_key(&provider);
        let try_same_session =
            !forced_other_provider && old_lane_allowed && old_registered && !already_refused;

        if dry_run {
            if try_same_session {
                return ResumeItem {
                    target: resolved.target,
                    label,
                    agent_id: id,
                    new_agent_id: None,
                    status: "continued".into(),
                    provider: Some(provider),
                    model,
                    mode: Some("same_session".into()),
                    archived_old: false,
                    unarchived: was_archived,
                    reason: Some(reason),
                    error: None,
                };
            }
            return match self.pick_resume_taker(kind, &cwd, &tried, override_lane) {
                Ok(taker) => ResumeItem {
                    target: resolved.target,
                    label,
                    agent_id: id,
                    new_agent_id: None,
                    status: "resumed".into(),
                    provider: Some(taker.provider),
                    model: taker.model,
                    mode: Some("handover".into()),
                    archived_old: true,
                    unarchived: false,
                    reason: Some(reason),
                    error: None,
                },
                Err(e) => ResumeItem {
                    target: resolved.target,
                    label,
                    agent_id: id,
                    new_agent_id: None,
                    status: "error".into(),
                    provider: None,
                    model: None,
                    mode: Some("handover".into()),
                    archived_old: was_archived,
                    unarchived: false,
                    reason: Some(reason),
                    error: Some(e),
                },
            };
        }

        let Some(guard) = ResumeGuard::acquire(&id) else {
            return ResumeItem {
                target: resolved.target,
                label,
                agent_id: id,
                new_agent_id: None,
                status: "already_resuming".into(),
                provider: Some(provider),
                model,
                mode: None,
                archived_old: was_archived,
                unarchived: false,
                reason: Some("another resume call for this agent is already in progress".into()),
                error: None,
            };
        };

        if try_same_session {
            let caller_origin = caller.origin();
            let account = self
                .lock()
                .get(&id)
                .and_then(|a| a.record.labels.get(super::ACCOUNT_ID_LABEL).cloned());
            if let Some(reservation) =
                self.try_reserve_start(&caller_origin, &provider, account.as_deref())
            {
                let mut unarchived = false;
                if was_archived {
                    if let Err(e) = self.unarchive(&id) {
                        drop(reservation);
                        return ResumeItem {
                            target: resolved.target,
                            label,
                            agent_id: id,
                            new_agent_id: None,
                            status: "error".into(),
                            provider: Some(provider),
                            model,
                            mode: Some("same_session".into()),
                            archived_old: was_archived,
                            unarchived: false,
                            reason: Some(reason),
                            error: Some(format!("could not unarchive agent: {e}")),
                        };
                    }
                    unarchived = true;
                }
                let msg = resume_message(&reason);
                self.note(
                    &id,
                    Info,
                    format!("Resuming same session after interruption ({reason})"),
                );
                let probe = self
                    .probe_same_session(&id, &msg, RESUME_PROBE_TIMEOUT)
                    .await;
                drop(reservation);
                match probe {
                    ProbeResult::Answered => {
                        return ResumeItem {
                            target: resolved.target,
                            label,
                            agent_id: id,
                            new_agent_id: None,
                            status: "continued".into(),
                            provider: Some(provider),
                            model,
                            mode: Some("same_session".into()),
                            archived_old: false,
                            unarchived,
                            reason: Some(reason),
                            error: None,
                        };
                    }
                    ProbeResult::Refused(why) => {
                        tracing::info!(
                            agent = %id,
                            provider = %provider,
                            error = %why,
                            "same-session resume refused; handing over"
                        );
                        return self
                            .handover_resume(HandoverCtx {
                                old_id: &id,
                                label: &label,
                                target: &resolved.target,
                                reason: &why,
                                caller,
                                override_lane,
                                unarchived,
                            })
                            .await;
                    }
                }
            } else {
                // Limits are full: queue the same-session resume in the daemon until a slot opens.
                let mut unarchived = false;
                if was_archived {
                    if let Err(e) = self.unarchive(&id) {
                        return ResumeItem {
                            target: resolved.target,
                            label,
                            agent_id: id,
                            new_agent_id: None,
                            status: "error".into(),
                            provider: Some(provider),
                            model,
                            mode: Some("same_session".into()),
                            archived_old: was_archived,
                            unarchived: false,
                            reason: Some(reason),
                            error: Some(format!("could not unarchive agent: {e}")),
                        };
                    }
                    unarchived = true;
                }
                self.note(
                    &id,
                    Info,
                    format!("Resume queued waiting for an execution slot ({reason})"),
                );
                let manager = self.clone();
                let qid = id.clone();
                let qlabel = label.clone();
                let qtarget = resolved.target.clone();
                let qreason = reason.clone();
                let qprovider = provider.clone();
                let qcaller = caller.clone();
                let qoverride = override_lane.cloned();
                let qaccount = account.clone();
                tokio::spawn(async move {
                    let _guard = guard;
                    let mut rx = manager.inner.generation.subscribe();
                    loop {
                        if let Some(res) = manager.try_reserve_start(
                            &caller_origin,
                            &qprovider,
                            qaccount.as_deref(),
                        ) {
                            let msg = resume_message(&qreason);
                            let probe = manager
                                .probe_same_session(&qid, &msg, RESUME_PROBE_TIMEOUT)
                                .await;
                            drop(res);
                            if let ProbeResult::Refused(why) = probe {
                                manager
                                    .handover_resume(HandoverCtx {
                                        old_id: &qid,
                                        label: &qlabel,
                                        target: &qtarget,
                                        reason: &why,
                                        caller: &qcaller,
                                        override_lane: qoverride.as_ref(),
                                        unarchived,
                                    })
                                    .await;
                            }
                            return;
                        }
                        if rx.changed().await.is_err() {
                            return;
                        }
                    }
                });
                return ResumeItem {
                    target: resolved.target,
                    label,
                    agent_id: id,
                    new_agent_id: None,
                    status: "queued".into(),
                    provider: Some(provider),
                    model,
                    mode: Some("same_session".into()),
                    archived_old: false,
                    unarchived,
                    reason: Some(reason),
                    error: None,
                };
            }
        }

        // Provider already refused (or forced different provider / disallowed model): hand over.
        self.handover_resume(HandoverCtx {
            old_id: &id,
            label: &label,
            target: &resolved.target,
            reason: &reason,
            caller,
            override_lane,
            unarchived: false,
        })
        .await
    }

    /// Resume one or more cut-off agents (`POST /agents/resume`, `lagent resume`).
    pub async fn resume(
        &self,
        caller: &Caller,
        req: ResumeRequest,
    ) -> Result<ResumeOutcome, ManagerError> {
        let (prov, model) = split_provider_spec(req.provider.as_deref(), req.model.as_deref())?;
        let override_lane = match prov {
            Some(p) => {
                let valid = self
                    .validate_resume_lane(&p, model.as_deref(), None)
                    .map_err(ManagerError::Invalid)?;
                Some(valid)
            }
            None => None,
        };

        let targets = self.resolve_resume_targets(&req)?;
        let mut items = Vec::with_capacity(targets.len());
        let mut started = Vec::new();
        let mut queued = Vec::new();
        let mut skipped = Vec::new();

        for target in targets {
            let item = self
                .resume_one(
                    target,
                    caller,
                    override_lane.as_ref(),
                    req.dry_run,
                    req.again,
                )
                .await;
            let active_id = item
                .new_agent_id
                .clone()
                .unwrap_or_else(|| item.agent_id.clone());
            match item.status.as_str() {
                "resumed" | "continued" => started.push(active_id),
                "queued" => queued.push(active_id),
                _ => skipped.push(item.agent_id.clone()),
            }
            items.push(item);
        }

        Ok(ResumeOutcome {
            dry_run: req.dry_run,
            items,
            started,
            queued,
            skipped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_matches_run_ids_on_word_boundaries() {
        assert_eq!(
            extract_run_id("TC-R435: fix the parser"),
            Some("TC-R435".into())
        );
        assert_eq!(
            extract_run_id("[vs-r12] update router"),
            Some("VS-R12".into())
        );
        assert_eq!(extract_run_id("no run id here"), None);
        assert!(title_has_run_id("TC-R435: fix", "TC-R435"));
        assert!(title_has_run_id("TC-R435: fix", "tc-r435"));
        assert!(!title_has_run_id("TC-R4350: fix", "TC-R435"));
        assert!(!title_has_run_id("XTC-R435: fix", "TC-R435"));
        assert_eq!(lead_of_run_id("TC-R435"), Some("TC"));
        assert_eq!(lead_of_run_id("bad"), None);
        let empty = BTreeMap::new();
        assert!(agent_matches_lead(Some("TC-R435: fix"), &empty, "tc"));
        assert!(!agent_matches_lead(Some("VS-R10: fix"), &empty, "TC"));
    }

    #[test]
    fn validates_allowed_lanes_and_refuses_others_with_names() {
        assert!(validate_lane("qoder", None, None).is_ok());
        assert_eq!(
            validate_lane("opencode", None, None).unwrap().1.as_deref(),
            Some("opencode/deepseek-v4.1-flash-free")
        );
        assert!(validate_lane("opencode", Some("opencode/deepseek-v4.1-flash-free"), None).is_ok());
        assert!(validate_lane("antigravity", Some("gemini-helium"), None).is_ok());
        assert!(validate_lane("antigravity", Some("gemini-4-hydrogen"), None).is_ok());
        assert!(validate_lane("antigravity", Some("gemini-helium-high"), None).is_ok());
        assert_eq!(
            validate_lane("antigravity", None, None)
                .unwrap()
                .1
                .as_deref(),
            Some("gemini-helium")
        );
        assert_eq!(
            validate_lane("claude", Some("claude-haiku-5-5"), None).unwrap(),
            (
                "claude".into(),
                Some("claude-haiku-5-5".into()),
                Some("medium".into())
            )
        );
        assert!(validate_lane("claude", Some("claude-haiku-5-5"), Some("medium")).is_ok());

        for (p, m, th) in [
            ("antigravity", Some("gemini-neon"), None),
            ("antigravity", Some("gemini-carbon"), None),
            ("antigravity", Some("claude-opus-5-5"), None),
            ("claude", None, None),
            ("claude", Some("claude-opus-5-5"), None),
            ("claude", Some("claude-sonnet-5-6"), None),
            ("claude", Some("claude-haiku-5-5"), Some("high")),
            ("opencode", Some("opencode/deepseek-v4.1"), None),
            ("opencode", Some("opencode/claude-sonnet-4"), None),
            ("opencode", Some("opencode/model-paid-free"), None),
            ("codex", Some("gpt-6.1-sol"), None),
            ("deepseek-paid", None, None),
            ("qoder", Some("some-paid-model"), None),
            ("cursor", None, None),
        ] {
            let err = validate_lane(p, m, th).unwrap_err();
            assert!(err.contains("qoder"), "{p}/{m:?}: {err}");
            assert!(err.contains("gemini-helium"), "{p}/{m:?}: {err}");
            assert!(err.contains("gemini-4-hydrogen"), "{p}/{m:?}: {err}");
            assert!(err.contains("claude-haiku-5-5"), "{p}/{m:?}: {err}");
            assert!(err.contains("opencode"), "{p}/{m:?}: {err}");
            assert!(err.contains("-free"), "{p}/{m:?}: {err}");
        }
    }

    /// A `Provider` wrapper presenting a mock backend under another provider id.
    struct NamedMock {
        id: String,
    }

    #[async_trait::async_trait]
    impl crate::provider::Provider for NamedMock {
        fn info(&self) -> crate::provider::ProviderInfo {
            let mut info = crate::mock::MockProvider.info();
            info.id = self.id.clone();
            info.label = self.id.clone();
            info
        }

        async fn create_session(
            &self,
            config: crate::provider::SessionConfig,
            events: crate::provider::EventSink,
        ) -> Result<std::sync::Arc<dyn crate::provider::Session>, crate::provider::ProviderError>
        {
            crate::mock::MockProvider
                .create_session(config, events)
                .await
        }

        async fn resume_session(
            &self,
            handle: &lucina_agents::types::PersistenceHandle,
            config: crate::provider::SessionConfig,
            events: crate::provider::EventSink,
        ) -> Result<std::sync::Arc<dyn crate::provider::Session>, crate::provider::ProviderError>
        {
            crate::mock::MockProvider
                .resume_session(handle, config, events)
                .await
        }
    }

    fn test_manager(
        dir: &tempfile::TempDir,
        providers: Vec<std::sync::Arc<dyn crate::provider::Provider>>,
    ) -> Manager {
        let store = crate::store::Store::open(dir.path()).unwrap();
        let opts = crate::manager::Options {
            breaker_file: Some(dir.path().join("breaker.json")),
            ..crate::manager::Options::default()
        };
        Manager::open_with(store, providers, crate::lane::LaneConfig::default(), opts).unwrap()
    }

    fn insert_cut_off_agent(
        m: &Manager,
        cwd: &str,
        provider: &str,
        model: Option<&str>,
        title: &str,
        task: &str,
    ) -> String {
        let now = crate::now_iso();
        let id = uuid::Uuid::new_v4().to_string();
        let mut agent = Agent {
            k: lucina_agents::lifecycle::AgentState {
                status: AgentStatus::Error,
                archived: false,
                deleted: false,
                pending_permissions: 0,
                internal: false,
                requires_attention: false,
                attention_reason: None,
            },
            record: lucina_agents::AgentRecord {
                id: id.clone(),
                provider: provider.into(),
                cwd: cwd.into(),
                workspace_id: None,
                workspace_assigned: false,
                created_at: now.clone(),
                updated_at: now,
                last_activity_at: None,
                last_user_message_at: None,
                title: Some(title.into()),
                labels: BTreeMap::new(),
                last_status: AgentStatus::Error,
                last_mode_id: None,
                config: lucina_agents::types::AgentConfig {
                    model: model.map(str::to_string),
                    ..Default::default()
                },
                runtime_info: None,
                persistence: None,
                last_error: Some("interrupted".into()),
                last_usage: None,
                requires_attention: false,
                attention_reason: None,
                attention_timestamp: None,
                internal: false,
                archived_at: None,
                idempotency_key: None,
                epoch: uuid::Uuid::new_v4().to_string(),
                gate: None,
                gate_request: None,
                external: false,
                owner_device_id: None,
                guidelines_hash: None,
                project_memory_hash: None,
                host: None,
                seed_context: None,
            },
            session: None,
            pending: Vec::new(),
            active_turn: None,
            rows: vec![lucina_agents::TimelineRow {
                seq: 1,
                timestamp: crate::now_iso(),
                item: TimelineItem::UserMessage {
                    text: task.into(),
                    message_id: None,
                    client_message_id: None,
                },
                turn_id: None,
            }],
            rows_loaded: true,
            durable_seq: 1,
            capabilities: lucina_agents::types::Capabilities::stored(),
            modes: Vec::new(),
            echoes_user_message: false,
            chain_active: false,
            turn_base: None,
            gate_pending: false,
            gate_running: false,
            gate_again: false,
            subagents: Vec::new(),
            rewinding: false,
            released: true,
            antigravity_recovering: false,
            antigravity_rate_retries: 0,
            antigravity_tried: Vec::new(),
        };
        m.persist(&mut agent);
        m.lock().insert(id.clone(), agent);
        id
    }

    #[test]
    fn mock_providers_allowed_only_when_registered() {
        for p in ["mock", "mock-alt"] {
            let err = validate_lane(p, None, None).unwrap_err();
            assert!(err.contains("not registered"), "{p}: {err}");
            assert!(err.contains("qoder"), "{p}: {err}");
            assert!(err.contains("opencode"), "{p}: {err}");
            assert!(validate_lane_with(p, None, None, true).is_ok());
        }
        let dir = tempfile::tempdir().unwrap();
        let m = test_manager(&dir, vec![std::sync::Arc::new(crate::mock::MockProvider)]);
        assert!(m.validate_resume_lane("mock", None, None).is_ok());
        assert!(m.validate_resume_lane("mock-alt", None, None).is_err());
    }

    /// Serializes unit tests that override `LUCINA_AGENTD_CONFIG`.
    fn env_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    #[tokio::test]
    async fn paid_opencode_agent_hands_over_instead_of_continuing() {
        let _env_lock = env_lock().lock().await;
        struct EnvGuard(Option<std::ffi::OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(v) => std::env::set_var("LUCINA_AGENTD_CONFIG", v),
                    None => std::env::remove_var("LUCINA_AGENTD_CONFIG"),
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(
            &cfg,
            "[routing]\n[[routing.agents]]\nname = \"opencode\"\nprovider = \"opencode\"\nmodel = \"opencode/deepseek-v4.1-flash-free\"\ntier = \"free\"\n[[routing.agents]]\nname = \"backup\"\nprovider = \"mock-alt\"\nmodel = \"e2e-fast-stream\"\ntier = \"free\"\n",
        )
        .unwrap();
        let _env = EnvGuard(std::env::var_os("LUCINA_AGENTD_CONFIG"));
        std::env::set_var("LUCINA_AGENTD_CONFIG", &cfg);

        let m = test_manager(
            &dir,
            vec![
                std::sync::Arc::new(NamedMock {
                    id: "opencode".into(),
                }),
                std::sync::Arc::new(NamedMock {
                    id: "mock-alt".into(),
                }),
            ],
        );
        let old_id = insert_cut_off_agent(
            &m,
            &work.path().display().to_string(),
            "opencode",
            Some("opencode/deepseek-v4.1"),
            "TC-R810: paid opencode run",
            "finish the task",
        );
        let out = m
            .resume(
                &Caller::Owner("local".into()),
                ResumeRequest {
                    targets: vec![old_id.clone()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(out.items.len(), 1);
        let item = &out.items[0];
        assert_eq!(item.mode.as_deref(), Some("handover"), "{item:?}");
        assert_eq!(item.status, "resumed", "{item:?}");
        assert_eq!(item.provider.as_deref(), Some("mock-alt"), "{item:?}");
        assert!(item.new_agent_id.is_some(), "{item:?}");
        assert!(item.archived_old, "{item:?}");
    }

    #[tokio::test]
    async fn qoder_paid_model_is_refused_by_qoder_provider_through_resume() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let qoder = std::sync::Arc::new(crate::providers::qoder::QoderProvider {
            bin: std::path::PathBuf::from("/bin/true"),
            default_model: None,
            registry: None,
        });
        let m = test_manager(&dir, vec![qoder]);
        let old_id = insert_cut_off_agent(
            &m,
            &work.path().display().to_string(),
            "qoder",
            Some("auto-free"),
            "TC-R811: qoder run",
            "finish the task",
        );
        let out = m
            .resume(
                &Caller::Owner("local".into()),
                ResumeRequest {
                    targets: vec![old_id.clone()],
                    provider: Some("qoder".into()),
                    model: Some("ultimate".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(out.items.len(), 1);
        let item = &out.items[0];
        assert_eq!(item.status, "error", "{item:?}");
        let err = item.error.as_deref().unwrap_or("");
        assert!(
            err.contains("ultimate") && err.contains("costs credits"),
            "{err}"
        );
        // Only the original agent should exist; no stray agent left behind.
        assert_eq!(m.lock().len(), 1);
    }

    /// A `Provider` that refuses `create_session`/`resume_session`, standing in for a provider
    /// that rejects a same-session resume on start (e.g. paused in `[routing]`).
    struct RefusingProvider {
        id: String,
        message: String,
    }

    #[async_trait::async_trait]
    impl crate::provider::Provider for RefusingProvider {
        fn info(&self) -> crate::provider::ProviderInfo {
            let mut info = crate::mock::MockProvider.info();
            info.id = self.id.clone();
            info.label = self.id.clone();
            info
        }

        async fn create_session(
            &self,
            _config: crate::provider::SessionConfig,
            _events: crate::provider::EventSink,
        ) -> Result<std::sync::Arc<dyn crate::provider::Session>, crate::provider::ProviderError>
        {
            Err(crate::provider::ProviderError::new(self.message.clone()))
        }

        async fn resume_session(
            &self,
            _handle: &lucina_agents::types::PersistenceHandle,
            _config: crate::provider::SessionConfig,
            _events: crate::provider::EventSink,
        ) -> Result<std::sync::Arc<dyn crate::provider::Session>, crate::provider::ProviderError>
        {
            Err(crate::provider::ProviderError::new(self.message.clone()))
        }
    }

    #[tokio::test]
    async fn same_session_refusal_falls_back_to_handover() {
        struct EnvGuard(Option<std::ffi::OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(v) => std::env::set_var("LUCINA_AGENTD_CONFIG", v),
                    None => std::env::remove_var("LUCINA_AGENTD_CONFIG"),
                }
            }
        }
        let _env_lock = env_lock().lock().await;
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(
            &cfg,
            "[routing]\n[[routing.agents]]\nname = \"backup\"\nprovider = \"mock-alt\"\nmodel = \"e2e-fast-stream\"\ntier = \"free\"\n",
        )
        .unwrap();
        let _env = EnvGuard(std::env::var_os("LUCINA_AGENTD_CONFIG"));
        std::env::set_var("LUCINA_AGENTD_CONFIG", &cfg);

        let m = test_manager(
            &dir,
            vec![
                std::sync::Arc::new(RefusingProvider {
                    id: "claude".into(),
                    message: "claude is paused for workers".into(),
                }),
                std::sync::Arc::new(NamedMock {
                    id: "mock-alt".into(),
                }),
            ],
        );
        let old_id = insert_cut_off_agent(
            &m,
            &work.path().display().to_string(),
            "claude",
            Some("claude-haiku-5-5"),
            "TC-R812: cut off claude run",
            "finish the task",
        );
        let out = m
            .resume(
                &Caller::Owner("local".into()),
                ResumeRequest {
                    targets: vec![old_id.clone()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(out.items.len(), 1);
        let item = &out.items[0];
        assert_eq!(item.mode.as_deref(), Some("handover"), "{item:?}");
        assert_eq!(item.status, "resumed", "{item:?}");
        assert_eq!(item.provider.as_deref(), Some("mock-alt"), "{item:?}");
        assert!(item.new_agent_id.is_some(), "{item:?}");
        assert!(item.archived_old, "{item:?}");
        let old_archived = m
            .lock()
            .get(&old_id)
            .is_some_and(|a| a.record.archived_at.is_some());
        assert!(old_archived);
    }

    #[test]
    fn resume_and_handover_messages_keep_original_task() {
        let m = resume_message("HTTP 403");
        assert!(m.contains("HTTP 403"));
        assert!(m.contains("not by a mistake of yours"));
        assert!(m.contains("git status"));
        assert!(m.contains("git diff"));
        assert!(m.contains("git log"));
        let h = handover_prompt("Qoder", "HTTP 403", "Fix bug #1", Some(" M a.rs\n"));
        assert!(h.contains("HTTP 403"));
        assert_eq!(handoff::extract_task(&h), "Fix bug #1");
    }

    #[test]
    fn detects_provider_refusal_texts() {
        assert!(is_provider_refusal_text("qoder", "HTTP 403 Forbidden"));
        assert!(is_provider_refusal_text(
            "claude",
            "Claude Code can't use your Claude subscription"
        ));
        assert!(is_provider_refusal_text(
            "mock",
            "Failed to authenticate: OAuth session expired"
        ));
        assert!(is_provider_refusal_text(
            "mock",
            "You've hit your weekly limit"
        ));
        assert!(!is_provider_refusal_text(
            "mock",
            "error[E0308]: mismatched types"
        ));
    }

    #[test]
    fn reply_refusal_matches_exact_quota_phrase_and_ignores_reports_mentioning_quota() {
        let exact = "Individual quota reached. Resets in 5m48s";
        assert!(is_provider_refusal_text("antigravity", exact));
        assert_eq!(
            reply_refusal("antigravity", exact),
            Some((RefusalKind::Quota, exact.to_string()))
        );
        // Antigravity may emit the quota notice as the last line after partial output.
        let with_prefix = "I inspected left.rs first.\n\nIndividual quota reached. Resets in 5m48s";
        assert_eq!(
            reply_refusal("antigravity", with_prefix),
            Some((RefusalKind::Quota, exact.to_string()))
        );
        // Reports talking about quotas or refusal words must NOT match.
        for report in [
            "I finished fixing the quota bug and added tests for quota limits and 429 rate limit handling.",
            "Fixed the quota message handling.",
            "Done. The report covers Individual quota reached. Resets in 5m48s and how it is handled.",
            "Summary:\nAll tests pass, including quota and HTTP 403 Forbidden cases.",
            "- Individual quota reached is now handled in left.rs",
            "- Claude Code can't use your Claude subscription is covered by a test",
        ] {
            assert_eq!(
                reply_refusal("antigravity", report),
                None,
                "report falsely matched: {report}"
            );
            assert_eq!(
                reply_refusal("qoder", report),
                None,
                "qoder report falsely matched: {report}"
            );
        }

        // Real warning-prefixed and bold-wrapped notices must match and return the line as written.
        let real_warning = "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.";
        assert_eq!(
            reply_refusal("antigravity", real_warning),
            Some((RefusalKind::Quota, real_warning.to_string()))
        );
        assert_eq!(
            reply_refusal("antigravity", "⚠️ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s."),
            Some((RefusalKind::Quota, "⚠️ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.".to_string()))
        );
        assert_eq!(
            reply_refusal("antigravity", "**Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.**"),
            Some((RefusalKind::Quota, "**Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 5m48s.**".to_string()))
        );
        assert_eq!(
            reply_refusal("claude", "⚠ Claude Code can't use your Claude subscription"),
            Some((
                RefusalKind::Refused,
                "⚠ Claude Code can't use your Claude subscription".to_string()
            ))
        );
    }

    fn test_row(seq: u64, item: TimelineItem) -> lucina_agents::TimelineRow {
        lucina_agents::TimelineRow {
            seq,
            timestamp: crate::now_iso(),
            item,
            turn_id: None,
        }
    }

    fn insert_agent_with_rows(
        m: &Manager,
        cwd: &str,
        provider: &str,
        model: Option<&str>,
        title: &str,
        status: AgentStatus,
        rows: Vec<lucina_agents::TimelineRow>,
    ) -> String {
        let now = crate::now_iso();
        let id = uuid::Uuid::new_v4().to_string();
        let durable_seq = rows.iter().map(|r| r.seq).max().unwrap_or(0);
        let mut agent = Agent {
            k: lucina_agents::lifecycle::AgentState {
                status,
                archived: false,
                deleted: false,
                pending_permissions: 0,
                internal: false,
                requires_attention: false,
                attention_reason: None,
            },
            record: lucina_agents::AgentRecord {
                id: id.clone(),
                provider: provider.into(),
                cwd: cwd.into(),
                workspace_id: None,
                workspace_assigned: false,
                created_at: now.clone(),
                updated_at: now,
                last_activity_at: None,
                last_user_message_at: None,
                title: Some(title.into()),
                labels: BTreeMap::new(),
                last_status: status,
                last_mode_id: None,
                config: lucina_agents::types::AgentConfig {
                    model: model.map(str::to_string),
                    ..Default::default()
                },
                runtime_info: None,
                persistence: None,
                last_error: None,
                last_usage: None,
                requires_attention: false,
                attention_reason: None,
                attention_timestamp: None,
                internal: false,
                archived_at: None,
                idempotency_key: None,
                epoch: uuid::Uuid::new_v4().to_string(),
                gate: None,
                gate_request: None,
                external: false,
                owner_device_id: None,
                guidelines_hash: None,
                project_memory_hash: None,
                host: None,
                seed_context: None,
            },
            session: None,
            pending: Vec::new(),
            active_turn: None,
            rows,
            rows_loaded: true,
            durable_seq,
            capabilities: lucina_agents::types::Capabilities::stored(),
            modes: Vec::new(),
            echoes_user_message: false,
            chain_active: false,
            turn_base: None,
            gate_pending: false,
            gate_running: false,
            gate_again: false,
            subagents: Vec::new(),
            rewinding: false,
            released: true,
            antigravity_recovering: false,
            antigravity_rate_retries: 0,
            antigravity_tried: Vec::new(),
        };
        m.persist(&mut agent);
        m.lock().insert(id.clone(), agent);
        id
    }

    #[tokio::test]
    async fn resume_handles_quota_text_without_again_and_skips_completed_closed() {
        let _env_lock = env_lock().lock().await;
        struct EnvGuard(Option<std::ffi::OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(v) => std::env::set_var("LUCINA_AGENTD_CONFIG", v),
                    None => std::env::remove_var("LUCINA_AGENTD_CONFIG"),
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(
            &cfg,
            "[routing]\n[[routing.agents]]\nname = \"backup\"\nprovider = \"mock-alt\"\nmodel = \"e2e-fast-stream\"\ntier = \"free\"\n",
        )
        .unwrap();
        let _env = EnvGuard(std::env::var_os("LUCINA_AGENTD_CONFIG"));
        std::env::set_var("LUCINA_AGENTD_CONFIG", &cfg);

        let m = test_manager(
            &dir,
            vec![
                std::sync::Arc::new(NamedMock {
                    id: "antigravity".into(),
                }),
                std::sync::Arc::new(NamedMock {
                    id: "mock-alt".into(),
                }),
            ],
        );
        let cwd = work.path().display().to_string();

        // A: Closed after completing normally (e.g. daemon restarted while idle).
        let completed_closed = insert_agent_with_rows(
            &m,
            &cwd,
            "antigravity",
            Some("gemini-helium"),
            "TC-R901: finished before restart",
            AgentStatus::Closed,
            vec![
                test_row(
                    1,
                    TimelineItem::UserMessage {
                        text: "do task".into(),
                        message_id: None,
                        client_message_id: None,
                    },
                ),
                test_row(
                    2,
                    TimelineItem::AssistantMessage {
                        text: "All done, tests pass.".into(),
                        message_id: None,
                    },
                ),
            ],
        );

        // B: Ended normally with the exact Antigravity quota text.
        let quota_text = "Individual quota reached. Resets in 5m48s";
        let quota_id = insert_agent_with_rows(
            &m,
            &cwd,
            "antigravity",
            Some("gemini-helium"),
            "TC-R902: quota text run",
            AgentStatus::Idle,
            vec![
                test_row(
                    1,
                    TimelineItem::UserMessage {
                        text: "finish TC-C108".into(),
                        message_id: None,
                        client_message_id: None,
                    },
                ),
                test_row(
                    2,
                    TimelineItem::AssistantMessage {
                        text: quota_text.into(),
                        message_id: None,
                    },
                ),
            ],
        );

        // C: Ended normally with a report that mentions "quota".
        let report_id = insert_agent_with_rows(
            &m,
            &cwd,
            "antigravity",
            Some("gemini-helium"),
            "TC-R903: quota report run",
            AgentStatus::Idle,
            vec![
                test_row(
                    1,
                    TimelineItem::UserMessage {
                        text: "report on quota bugs".into(),
                        message_id: None,
                        client_message_id: None,
                    },
                ),
                test_row(
                    2,
                    TimelineItem::AssistantMessage {
                        text: "I investigated the quota bugs and verified how quota resets behave."
                            .into(),
                        message_id: None,
                    },
                ),
            ],
        );

        // D: Closed with a restart note in turn 1, then resumed & completed normally in turn 2.
        let recovered_id = insert_agent_with_rows(
            &m,
            &cwd,
            "antigravity",
            Some("gemini-helium"),
            "TC-R904: recovered after restart",
            AgentStatus::Closed,
            vec![
                test_row(
                    1,
                    TimelineItem::UserMessage {
                        text: "first turn".into(),
                        message_id: None,
                        client_message_id: None,
                    },
                ),
                test_row(
                    2,
                    TimelineItem::Notification {
                        level: lucina_agents::timeline::NotificationLevel::Warning,
                        message: RESTART_NOTE.into(),
                    },
                ),
                test_row(
                    3,
                    TimelineItem::UserMessage {
                        text: "resume".into(),
                        message_id: None,
                        client_message_id: None,
                    },
                ),
                test_row(
                    4,
                    TimelineItem::AssistantMessage {
                        text: "Completed cleanly.".into(),
                        message_id: None,
                    },
                ),
            ],
        );

        // `--lead TC` must pick ONLY the quota-text agent (NOT A, C, or D) and hand it over!
        let batch = m
            .resume(
                &Caller::Owner("local".into()),
                ResumeRequest {
                    lead: Some("TC".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let ids: Vec<&str> = batch.items.iter().map(|i| i.agent_id.as_str()).collect();
        assert_eq!(ids, vec![quota_id.as_str()], "batch={:?}", batch.items);
        assert_eq!(batch.items[0].mode.as_deref(), Some("handover"));
        assert_eq!(batch.items[0].status, "resumed");
        assert_eq!(batch.items[0].reason.as_deref(), Some(quota_text));

        // Explicit check on A, C, D: all reported as completed (left alone).
        for cid in [&completed_closed, &report_id, &recovered_id] {
            let res = m
                .resume(
                    &Caller::Owner("local".into()),
                    ResumeRequest {
                        targets: vec![cid.clone()],
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                res.items[0].status, "completed",
                "agent {cid}: {:?}",
                res.items[0]
            );
        }

        // Verify `--all-cut-off` also skips A, C, D.
        let all_dry = m
            .resume(
                &Caller::Owner("local".into()),
                ResumeRequest {
                    all_cut_off: true,
                    dry_run: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        for item in &all_dry.items {
            assert_ne!(item.agent_id, completed_closed);
            assert_ne!(item.agent_id, report_id);
            assert_ne!(item.agent_id, recovered_id);
        }
    }
}
