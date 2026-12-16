//! Lucina's messages to Claude, Grok and Lucina Agents in the server (`lucina_tools::tools::reach`):
//! where replies land, the mailbox API Claude sessions answer through, and the `lucina-rs reach`
//! CLI.
//!
//! - A reply goes back into the conversation the message came from: the owner's timeline under
//!   that channel (the self-test timeline for a self-test) and the session's recent turns (so her
//!   next answer knows it). It is shown as information from that assistant ("💬 Claude replied …"),
//!   never run as an instruction, and it alerts nobody: the owner's phone rings for messages to
//!   him, not for her chats with agents (owner, 2026-11-02). An agent that needs him uses
//!   `lucina_decide`.
//! - `GET  /api/secretary/reach/threads?to=claude&status=open&limit=20`  the threads, newest first
//! - `GET  /api/secretary/reach/threads/<id>`                            one thread
//! - `POST /api/secretary/reach/threads/<id>/reply` `{"from", "text"}`   a reply (≤ 8000 chars)
//! - `POST /api/secretary/reach/inbound`                                 a handoff from an agent
//!   (Poko): `{"from", "subject", "text", "project"?, "workflow"?, "fingerprint"?, "checked_at"?,
//!   "new_expansions"?, "needs_integration"?, "open_workspace_question"?}`
//!
//! The Secretary bearer guards these like every `/api/secretary` route.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Uri};
use axum::response::Response;
use lucina_store::recent::RecentChat;
use lucina_store::timeline::{Meta, NewItem, TimelineStore, CHANNELS};
use lucina_tools::tools::reach::{self, Reach, ReachConfig, ReachSink, Reply, Target, Thread};
use serde_json::{json, Value};

use crate::api::{ok, query_param, read_json, ApiError};
use crate::AppState;

/// Where replies go.
pub struct ServerSink {
    pub timeline: Arc<TimelineStore>,
    pub selftest_timeline: Arc<TimelineStore>,
    pub recent: Arc<RecentChat>,
}

/// What the owner reads for a reply.
pub fn reply_text(t: &Thread, r: &Reply) -> String {
    let (who, verb) = match t.to {
        Target::Agents => (
            format!("Lucina Agents ({})", r.from),
            "replied to my message",
        ),
        Target::Mistral => ("Mistral".to_owned(), "replied to my message"),
        Target::Poko => ("Poko".to_owned(), "reported"),
        _ => (r.from.clone(), "replied to my message"),
    };
    format!(
        "💬 {who} {verb} \"{}\" ({}):\n\n{}",
        t.subject, t.id, r.text
    )
}

#[async_trait::async_trait]
impl ReachSink for ServerSink {
    async fn deliver(&self, t: &Thread, r: &Reply) {
        let text = reply_text(t, r);
        let channel = if CHANNELS.contains(&t.channel.as_str()) {
            t.channel.clone()
        } else {
            "other".to_owned()
        };
        let timeline = if t.test {
            &self.selftest_timeline
        } else {
            &self.timeline
        };
        timeline.record(NewItem {
            channel,
            role: "lucina".into(),
            text: text.clone(),
            meta: Some(Meta {
                tool: Some(format!("reach_{}", t.to.as_str())),
                ok: Some(true),
                ..Meta::kind("reach")
            }),
            ..Default::default()
        });
        if t.to == Target::Mistral {
            // The exchange has its own conversation in All chats: the agent's words as a caller's turn.
            timeline.record(NewItem {
                channel: "other".into(),
                role: "user".into(),
                text: r.text.clone(),
                meta: Some(mistral_meta(t)),
                ..Default::default()
            });
        }
        // Her next turn in that conversation sees the reply as something said to her.
        self.recent
            .append(&t.session, "assistant", &text, chrono::Utc::now());
    }

    async fn sent(&self, t: &Thread, text: &str) {
        if t.to == Target::Mistral {
            let timeline = if t.test {
                &self.selftest_timeline
            } else {
                &self.timeline
            };
            timeline.record(NewItem {
                channel: "other".into(),
                role: "lucina".into(),
                text: text.to_owned(),
                meta: Some(mistral_meta(t)),
                ..Default::default()
            });
        }
    }

    async fn received(&self, t: &Thread) {
        // An inbound handoff: information from the agent, kept off his phone (`via` and the
        // `reach` kind) and shown as something said to her.
        let channel = if CHANNELS.contains(&t.channel.as_str()) {
            t.channel.clone()
        } else {
            "other".to_owned()
        };
        let timeline = if t.test {
            &self.selftest_timeline
        } else {
            &self.timeline
        };
        timeline.record(NewItem {
            channel,
            role: "user".into(),
            text: format!(
                "{} sent a handoff \"{}\" ({}):\n\n{}",
                t.to.label(),
                t.subject,
                t.id,
                t.text
            ),
            meta: Some(inbound_meta(t)),
            ..Default::default()
        });
        // Her next turn in the conversation it came from sees it (no session: nothing appended).
        self.recent
            .append(&t.session, "user", &t.text, chrono::Utc::now());
    }
}

/// An item of an inbound handoff. `via` and the `reach` kind keep it off his phone.
fn inbound_meta(t: &Thread) -> Meta {
    Meta {
        via: Some("mcp".into()),
        caller: Some(t.to.as_str().into()),
        tool: Some(format!("reach_{}", t.to.as_str())),
        ok: Some(true),
        ..Meta::kind("reach")
    }
}

/// An item of the `agent:mistral` conversation. `via` and the `reach` kind keep it off his phone.
fn mistral_meta(t: &Thread) -> Meta {
    Meta {
        via: Some("mcp".into()),
        caller: Some("mistral".into()),
        tool: Some(format!("reach_{}", t.to.as_str())),
        ok: Some(true),
        ..Meta::kind("reach")
    }
}

/// The reach state from the environment (`LUCINA_REACH`, default on), its sink still unset.
pub fn build(data_dir: &std::path::Path, ops: Option<Arc<lucina_ops::Ops>>) -> Option<Arc<Reach>> {
    let cfg = ReachConfig::from_env(data_dir)?;
    tracing::info!(
        claude_channel = cfg.claude_channel.as_deref().unwrap_or("-"),
        grok = %cfg.grok_target,
        agents = %cfg.agents_provider,
        "reach: Lucina can message Claude (mailbox), Grok and Lucina Agents"
    );
    let r = Arc::new(Reach::new(cfg));
    if let Some(ops) = ops {
        r.set_ops(ops);
    }
    Some(r)
}

fn reach_of(st: &AppState) -> Result<Arc<Reach>, ApiError> {
    st.tool_env.reach.clone().ok_or_else(|| {
        ApiError::new(
            404,
            "reach_disabled",
            "Messaging is off on this host (LUCINA_REACH)",
        )
    })
}

/// `/api/secretary/reach/…` (`parts` without `reach`).
pub async fn route(
    st: &AppState,
    method: &Method,
    uri: &Uri,
    parts: &[String],
    body: Body,
) -> Result<Response, ApiError> {
    let r = reach_of(st)?;
    match parts.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["inbound"] => {
            if *method != Method::POST {
                return Err(ApiError::method_not_allowed(&["POST"]));
            }
            inbound(st, &r, body).await
        }
        ["threads"] => {
            if *method != Method::GET {
                return Err(ApiError::method_not_allowed(&["GET"]));
            }
            let to = match query_param(uri, "to") {
                Some(t) => Some(Target::parse(&t).ok_or_else(|| {
                    ApiError::bad_request("to is claude, grok, agents, mistral or poko")
                })?),
                None => None,
            };
            let status = query_param(uri, "status");
            let limit = query_param(uri, "limit")
                .and_then(|l| l.parse().ok())
                .unwrap_or(20);
            let mut v = json!({"threads": r
                .list(to, status.as_deref(), limit)
                .iter()
                .map(Thread::view)
                .collect::<Vec<_>>()});
            lucina_secrets::redactor().redact_json(&mut v);
            Ok(ok(v))
        }
        ["threads", id] => {
            if *method != Method::GET {
                return Err(ApiError::method_not_allowed(&["GET"]));
            }
            let t = thread(&r, id)?;
            let mut v = t.view();
            v["envelope"] = json!(r.envelope(&t));
            lucina_secrets::redactor().redact_json(&mut v);
            Ok(ok(v))
        }
        ["threads", id, "reply"] => {
            if *method != Method::POST {
                return Err(ApiError::method_not_allowed(&["POST"]));
            }
            thread(&r, id)?;
            let b = read_json(body, crate::api::MAX_BODY_BYTES).await?;
            let text = b["text"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .ok_or_else(|| ApiError::bad_request("text is required"))?;
            if text.chars().count() > 8000 {
                return Err(ApiError::bad_request("text is at most 8000 characters"));
            }
            let from = b["from"].as_str().unwrap_or("Claude");
            let t = r
                .add_reply(id, from, text)
                .await
                .ok_or_else(ApiError::not_found)?;
            tracing::info!(thread = %t.id, to = t.to.as_str(), "reach: reply delivered");
            Ok(ok(
                json!({"thread": t.id, "status": t.status, "delivered": true}),
            ))
        }
        _ => Err(ApiError::not_found()),
    }
}

fn thread(r: &Reach, id: &str) -> Result<Thread, ApiError> {
    if !reach::valid_id(id) {
        return Err(ApiError::bad_request(
            "a thread id is rt- and 12 hex digits",
        ));
    }
    r.get(id).ok_or_else(ApiError::not_found)
}

// ---------------------------------------------------------------- inbound

/// `POST /api/secretary/reach/inbound`: a handoff from an agent (Poko). Recorded as a thread,
/// written to ops, and — when it asks for one and the fingerprint is new — turned into the owner's
/// decision about a Pokoin integration workspace, so `lucina-rs upstream reconcile` acts on the
/// answer like any other upstream question ("Port into ours" opens the workspace and the brief).
async fn inbound(st: &AppState, r: &Reach, body: Body) -> Result<Response, ApiError> {
    let b = read_json(body, crate::api::MAX_BODY_BYTES).await?;
    let from = field(&b, "from", "from is required")?;
    let target = Target::parse(&from)
        .ok_or_else(|| ApiError::bad_request("from is claude, grok, agents, mistral or poko"))?;
    let subject = field(&b, "subject", "subject is required")?;
    if subject.chars().count() > 200 {
        return Err(ApiError::bad_request("subject is at most 200 characters"));
    }
    let text = field(&b, "text", "text is required")?;
    if text.chars().count() > 8000 {
        return Err(ApiError::bad_request("text is at most 8000 characters"));
    }
    let project = b["project"]
        .as_str()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if from.eq_ignore_ascii_case("poko") {
                "pokoin".into()
            } else {
                "lucina".into()
            }
        });
    let thread = r
        .record_inbound(target, &from, &subject, &text, "other")
        .await
        .map_err(ApiError::bad_request)?;
    tracing::info!(thread = %thread.id, from = %from, "reach: inbound handoff recorded");

    // Ops record: the handoff itself, deduplicated per fingerprint (or per day without one).
    let fingerprint = b["fingerprint"].as_str().unwrap_or("").trim().to_owned();
    let dedup_key = format!(
        "reach-inbound-{from}-{}",
        if fingerprint.is_empty() {
            chrono::Utc::now().format("%Y-%m-%d").to_string()
        } else {
            fingerprint.clone()
        }
    );
    let mut ops_id: Option<String> = None;
    if let Some(ops) = st.ops.clone() {
        let rec = serde_json::from_value::<lucina_ops::NewRecord>(json!({
            "kind": "status",
            "project": project,
            "title": subject,
            "body": text,
            "host": "nezopt",
            "dedup_key": dedup_key,
        }));
        match rec {
            Ok(rec) => match ops.record(rec, "reach-inbound").await {
                Ok(rec) => ops_id = Some(rec.id),
                Err(e) => tracing::warn!(error = %e, "reach: inbound ops record not written"),
            },
            Err(e) => tracing::warn!(error = %e, "reach: inbound ops record invalid"),
        }
    }

    let workflow = b["workflow"].as_str().unwrap_or("").trim();
    let open_question = b["open_workspace_question"].as_bool().unwrap_or(false);
    let new_expansions = b["new_expansions"].as_array().cloned().unwrap_or_default();
    let needs_integration = b["needs_integration"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let checked_at = b["checked_at"].as_str().unwrap_or("").trim().to_owned();
    let mut decision_id: Option<String> = None;
    let mut decision_deduped = false;
    if workflow == "pokoin_new_expansions" && open_question && !new_expansions.is_empty() {
        if fingerprint.is_empty() {
            tracing::warn!("reach: pokoin workspace question asked without a fingerprint");
        } else {
            match pokoin_workspace_question(
                st,
                &from,
                &fingerprint,
                &checked_at,
                &new_expansions,
                &needs_integration,
            )
            .await
            {
                Ok((id, deduped)) => {
                    decision_id = id;
                    decision_deduped = deduped;
                }
                Err(e) => tracing::warn!(
                    error = %e.message,
                    "reach: pokoin workspace question not created"
                ),
            }
        }
    }

    let mut v = json!({
        "ok": true,
        "thread": thread.id,
        "ops_id": ops_id,
        "decision_id": decision_id,
        "decision_deduped": decision_deduped,
    });
    lucina_secrets::redactor().redact_json(&mut v);
    Ok(ok(v))
}

/// A required, trimmed, non-empty string field.
fn field(b: &Value, key: &str, error: &str) -> Result<String, ApiError> {
    b[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ApiError::bad_request(error))
}

/// The upstream watch data dir (`LUCINA_UPSTREAM_DATA_DIR`, else the registry default).
fn upstream_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(
        crate::decide::cli::setting("LUCINA_UPSTREAM_DATA_DIR")
            .unwrap_or_else(|| "/home/nez/Projects/Lucina/data/upstream-watch".to_owned()),
    )
}

/// The owner was already asked about this `latest` and it is still open (pending or decided).
fn asked_about(state: &lucina_upstream::state::State, latest: &str) -> bool {
    state
        .upstream
        .get("cardtrader-expansions")
        .is_some_and(|es| {
            es.pending()
                || (es.notified_latest.as_deref() == Some(latest)
                    && es.decision_status.as_deref() == Some("decided"))
        })
}

/// One expansion from the handoff as a context line: `- [game] code — name (ct_id=id)`.
fn expansion_line(x: &Value) -> String {
    let game = x["game"].as_str().unwrap_or("?");
    let code = x["code"].as_str().unwrap_or("?");
    let name = x["name"].as_str().unwrap_or("?");
    let id = match x["expansion_id"].as_u64() {
        Some(i) => format!(" (ct_id={i})"),
        None => String::new(),
    };
    format!("- [{game}] {code} — {name}{id}")
}

/// The decision for the owner about a Pokoin integration workspace for this fingerprint, plus the
/// `state.json` entry `lucina-rs upstream reconcile` needs to act on the answer. The flag: already
/// asked about this fingerprint (pending or decided), so nothing was created again.
async fn pokoin_workspace_question(
    st: &AppState,
    from: &str,
    fingerprint: &str,
    checked_at: &str,
    new_expansions: &[Value],
    needs_integration: &[Value],
) -> Result<(Option<String>, bool), ApiError> {
    let short: String = fingerprint.chars().take(12).collect();
    let latest = format!("ct-{short}");
    let state_path = upstream_dir().join("state.json");
    let mut state = lucina_upstream::state::State::load(&state_path)
        .map_err(|e| ApiError::new(500, "internal_error", format!("upstream state: {e:#}")))?;
    if asked_about(&state, &latest) {
        let id = state
            .upstream
            .get("cardtrader-expansions")
            .and_then(|es| es.decision_id.clone());
        return Ok((id, true));
    }
    let mut seen_ids = std::collections::HashSet::new();
    for x in new_expansions {
        if let Some(id) = x["expansion_id"].as_u64() {
            seen_ids.insert(id);
        }
    }
    let extra_integ: Vec<&Value> = needs_integration
        .iter()
        .filter(|x| {
            x["expansion_id"]
                .as_u64()
                .is_none_or(|id| !seen_ids.contains(&id))
        })
        .collect();
    let n = new_expansions.len() + extra_integ.len();
    let mut lines = vec![format!(
        "Poko ({from}) checked CardTrader: {n} new set(s) for Pokoin (fingerprint {fingerprint}, checked at {checked_at})."
    )];
    if !new_expansions.is_empty() {
        lines.push("New since the last check:".to_owned());
        lines.extend(new_expansions.iter().map(expansion_line));
    }
    if !extra_integ.is_empty() {
        lines.push("Waiting on integration:".to_owned());
        lines.extend(extra_integ.iter().copied().map(expansion_line));
    }
    lines.push(
        "\"Port into ours\" opens a Pokoin integration workspace with the brief from \
         docs/NEW_SET_IMPORT.md in the pokoin-web repo; nothing is pushed to main."
            .to_owned(),
    );
    let body = json!({
        "question": format!(
            "Open a Pokoin workspace to integrate {}?",
            if n == 1 { "the new CardTrader set" } else { "the new CardTrader sets" }
        ),
        "options": ["Port into ours", "Later", "Ignore"],
        "recommendation": "Port into ours",
        "context": lucina_upstream::clip(&lines.join("\n"), 4000),
        "reversible": true,
        "impact": "high",
        "urgency": "normal",
        "topic": "upstream-watch",
        "asking_client": from,
    });
    let d = crate::decide::create(st, &body).await?;
    let cs = lucina_upstream::fetch::command_changeset(
        "cardtrader-expansions",
        &json!({
            "fingerprint": fingerprint,
            "checked_at": checked_at,
            "new_since_last_check": new_expansions,
            "needs_integration": needs_integration,
        }),
    );
    let summary = lucina_upstream::summary::summarize(&cs);
    let verdict = lucina_upstream::judge::Verdict {
        importance: 3,
        importance_conf: 0.5,
        breaking_p: 0.0,
        security_p: 0.0,
        relies_p: 0.8,
        effort: "medium".to_owned(),
        effort_conf: 0.5,
        judged_by: "rule".to_owned(),
        model: "poko-inbound".to_owned(),
    };
    let es = state
        .upstream
        .entry("cardtrader-expansions".to_string())
        .or_default();
    es.decision_id = Some(d.decision_id.clone());
    es.decision_status = Some(d.status.clone());
    es.notified_latest = Some(latest);
    es.chosen = None;
    es.owner_reply = None;
    es.decided_at = None;
    es.workspace_id = None;
    es.workspace_cwd = None;
    es.brief_path = None;
    es.asked = Some(lucina_upstream::state::Asked {
        changes: cs,
        summary,
        verdict,
    });
    state
        .save(&state_path)
        .map_err(|e| ApiError::new(500, "internal_error", format!("upstream state: {e:#}")))?;
    Ok((Some(d.decision_id), false))
}

// ---------------------------------------------------------------- CLI

/// `lucina-rs reach inbox|show|reply`, through the running server.
pub mod cli {
    use serde_json::{json, Value};

    use crate::decide::cli::Client;

    /// The open (unanswered) messages to `to` (default claude).
    pub async fn inbox(to: &str, all: bool, limit: u32) -> anyhow::Result<Value> {
        let c = Client::from_env()?;
        let status = if all { "all" } else { "open" };
        c.get_path(&format!(
            "reach/threads?to={to}&status={status}&limit={limit}"
        ))
        .await
    }

    pub async fn show(id: &str) -> anyhow::Result<Value> {
        if !lucina_tools::tools::reach::valid_id(id) {
            anyhow::bail!("a thread id is rt- and 12 hex digits");
        }
        Client::from_env()?
            .get_path(&format!("reach/threads/{id}"))
            .await
    }

    pub async fn reply(id: &str, from: &str, text: &str) -> anyhow::Result<Value> {
        if !lucina_tools::tools::reach::valid_id(id) {
            anyhow::bail!("a thread id is rt- and 12 hex digits");
        }
        Client::from_env()?
            .post(
                &format!("reach/threads/{id}/reply"),
                &json!({"from": from, "text": text}),
            )
            .await
    }

    /// One line per thread for the console.
    pub fn lines(v: &Value) -> String {
        v["threads"]
            .as_array()
            .map(|ts| {
                ts.iter()
                    .map(|t| {
                        format!(
                            "{}  {:<8} {:<8} {}  {}",
                            t["id"].as_str().unwrap_or(""),
                            t["to"].as_str().unwrap_or(""),
                            t["status"].as_str().unwrap_or(""),
                            t["created"].as_str().unwrap_or("").get(..16).unwrap_or(""),
                            t["subject"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink(dir: &std::path::Path) -> (ServerSink, Arc<TimelineStore>) {
        let timeline = Arc::new(TimelineStore::new(dir.join("t.jsonl"), 1 << 20, true));
        let selftest = Arc::new(TimelineStore::new(dir.join("s.jsonl"), 1 << 20, true));
        let recent = Arc::new(RecentChat::new(None));
        (
            ServerSink {
                timeline: timeline.clone(),
                selftest_timeline: selftest,
                recent,
            },
            timeline,
        )
    }

    fn mistral_thread() -> Thread {
        Thread {
            id: "rt-abc".into(),
            to: Target::Mistral,
            kind: "message".into(),
            subject: "a 404".into(),
            text: "the report".into(),
            channel: "ios".into(),
            session: "sess".into(),
            created: chrono::Utc::now(),
            status: "sent".into(),
            route: "mistral-agent".into(),
            detail: Some("agent-1".into()),
            replies: vec![],
            test: false,
            session_url: None,
        }
    }

    #[tokio::test]
    async fn a_mistral_exchange_is_one_conversation_in_all_chats_and_stays_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let (sink, timeline) = sink(dir.path());
        let t = mistral_thread();
        sink.sent(&t, "the report").await;
        let reply = Reply {
            from: "mistral-agent".into(),
            text: "the cause".into(),
            at: chrono::Utc::now(),
        };
        sink.deliver(&t, &reply).await;

        let all = timeline.conversations().unwrap();
        let c = all
            .iter()
            .find(|c| c.key == "agent:mistral")
            .expect("a Mistral conversation");
        assert_eq!(c.title, "Mistral");
        assert_eq!(c.count, 2, "what she sent and what came back");
        // Her own chat gets the reply too, as a reach item.
        assert!(all.iter().any(|c| c.key != "agent:mistral"), "{all:?}");
        // What keeps it off his phone: secretary-server's ingester skips `meta.via` and the `reach` kind.
        let items = timeline.read_all().unwrap();
        assert_eq!(items.len(), 3);
        assert!(
            items.iter().all(|i| i.raw.contains(r#""kind":"reach""#)),
            "{:?}",
            items.iter().map(|i| i.raw.to_string()).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn other_targets_get_no_mistral_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let (sink, timeline) = sink(dir.path());
        let mut t = mistral_thread();
        t.to = Target::Claude;
        sink.sent(&t, "x").await;
        let reply = Reply {
            from: "c".into(),
            text: "y".into(),
            at: chrono::Utc::now(),
        };
        sink.deliver(&t, &reply).await;
        assert!(timeline
            .conversations()
            .unwrap()
            .iter()
            .all(|c| c.key != "agent:mistral"));
    }

    #[test]
    fn replies_read_as_information() {
        let t = Thread {
            id: "rt-0123456789ab".into(),
            to: Target::Claude,
            kind: "issue".into(),
            subject: "Share link opens without sign-in".into(),
            text: "…".into(),
            channel: "ios".into(),
            session: "secretary_ios-1".into(),
            created: chrono::Utc::now(),
            status: "answered".into(),
            route: "lucina-mailbox".into(),
            detail: None,
            replies: Vec::new(),
            test: false,
            session_url: None,
        };
        let r = Reply {
            from: "coordinator".into(),
            text: "Fixed: share links now need a session.".into(),
            at: chrono::Utc::now(),
        };
        let s = reply_text(&t, &r);
        assert!(s.starts_with("💬 coordinator replied to my message"));
        assert!(
            s.contains("rt-0123456789ab") && s.ends_with("Fixed: share links now need a session.")
        );
    }

    fn poko_thread() -> Thread {
        Thread {
            id: "rt-abc123def456".into(),
            to: Target::Poko,
            kind: "handoff".into(),
            subject: "New expansions".into(),
            text: "3 new sets on CardTrader.".into(),
            channel: "other".into(),
            session: String::new(),
            created: chrono::Utc::now(),
            status: "answered".into(),
            route: "inbound".into(),
            detail: Some("poko".into()),
            replies: vec![],
            test: false,
            session_url: None,
        }
    }

    #[tokio::test]
    async fn an_inbound_handoff_is_information_and_stays_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let (sink, timeline) = sink(dir.path());
        let t = poko_thread();
        sink.received(&t).await;
        let items = timeline.read_all().unwrap();
        assert_eq!(items.len(), 1);
        let raw = items[0].raw.to_string();
        assert!(raw.contains(r#""kind":"reach""#), "{raw}");
        assert!(raw.contains(r#""via":"mcp""#), "{raw}");
        assert!(raw.contains("3 new sets on CardTrader."), "{raw}");
    }

    #[test]
    fn poko_replies_read_as_reports() {
        let t = poko_thread();
        let r = Reply {
            from: "poko".into(),
            text: "the handoff".into(),
            at: chrono::Utc::now(),
        };
        let s = reply_text(&t, &r);
        assert!(s.starts_with("💬 Poko reported \"New expansions\""), "{s}");
    }

    #[test]
    fn dedupe_and_expansion_lines() {
        use lucina_upstream::state::{EntryState, State};
        let mut st = State::default();
        assert!(!asked_about(&st, "ct-abc123"));
        let es = EntryState {
            notified_latest: Some("ct-abc123".into()),
            decision_status: Some("pending".into()),
            ..Default::default()
        };
        st.upstream.insert("cardtrader-expansions".into(), es);
        assert!(asked_about(&st, "ct-abc123"));
        assert!(
            asked_about(&st, "ct-other"),
            "an open pending decision must not be overwritten"
        );
        st.upstream
            .get_mut("cardtrader-expansions")
            .unwrap()
            .decision_status = Some("decided".into());
        assert!(
            asked_about(&st, "ct-abc123"),
            "decided for the same latest counts"
        );
        st.upstream
            .get_mut("cardtrader-expansions")
            .unwrap()
            .decision_status = None;
        assert!(!asked_about(&st, "ct-abc123"));

        let x = serde_json::json!({
            "game": "pokemon", "code": "SV10", "name": "Prismatic Evolutions", "expansion_id": 42
        });
        assert_eq!(
            expansion_line(&x),
            "- [pokemon] SV10 — Prismatic Evolutions (ct_id=42)"
        );
        let y = serde_json::json!({"game": "one_piece", "code": "OP-09"});
        assert_eq!(expansion_line(&y), "- [one_piece] OP-09 — ?");
    }
}
