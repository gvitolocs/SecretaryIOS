//! Per-project memory a new agent is handed on its first turn.
//!
//! The store is Lucinavira's: `<project>/.lucinavira/` (`decisions.jsonl`,
//! `roadmap.yaml`, `sessions.jsonl`). A checkout that still has only
//! `.codevira/` is read from there; new decisions are written to
//! `.lucinavira/`. The brief never uses the old name. A linked git worktree
//! reads and writes the main checkout's directory, one memory for every
//! worktree of a repo. `LUCINAVIRA_WORKTREE_ISOLATED=1` (or `true` / `yes` /
//! `on`) keeps the worktree's own directory. `CODEVIRA_WORKTREE_ISOLATED` is
//! still honored.
//!
//! [`load`] renders the current phase, decisions that are still in force, and
//! the two newest sessions, and [`crate::manager`] puts that brief after the
//! guidelines and before a fork's history, inside `<lucinavira>`. A file over
//! a megabyte, or a brief that cannot be cut to [`CAP`], is not injected.
//! Nothing here is required for a turn to start.
//!
//! [`record`] appends one decision in the same JSONL shape (and a digest line)
//! under `flock`, so the next new agent reads it.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

/// The largest brief that is ever injected. It is a prefix of the session's
/// first prompt, and a longer one could bury the task.
pub const CAP: usize = 4096;

/// How long the disk read may take before the turn starts without the brief.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

const DECISIONS_CAP: u64 = 1024 * 1024;
const ROADMAP_CAP: u64 = 256 * 1024;
const SESSIONS_CAP: u64 = 256 * 1024;

const MAX_DECISIONS: usize = 5;
const DECISION_CHARS: usize = 200;
const WHY_CHARS: usize = 140;
const SESSION_CHARS: usize = 120;

/// The directory Lucinavira writes. Reads prefer it.
const STORE: &str = ".lucinavira";
/// A checkout that has not moved yet. Read when `.lucinavira` has no copy of a file.
/// Never written, and never named in the brief.
const LEGACY_STORE: &str = ".codevira";

/// What the project's Lucinavira directory had to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// The brief to inject, without the surrounding tags.
    Text(String),
    /// `decisions.jsonl` is `bytes` long, or the brief cannot fit in [`CAP`].
    Oversized(u64),
    /// No Lucinavira store, or nothing in it a new agent should see.
    Nothing,
}

/// The block `text` becomes, between the guidelines and a fork's history.
pub fn wrap(text: &str) -> String {
    format!("<lucinavira>\n{text}\n</lucinavira>\n\n")
}

/// The brief for an agent whose cwd is `cwd` (a worktree resolves to the main checkout).
pub fn read(cwd: &Path) -> Found {
    let root = memory_root(cwd);
    match brief(&root) {
        Brief::Text(text) => Found::Text(text),
        Brief::Oversized(n) => Found::Oversized(n),
        Brief::Nothing => Found::Nothing,
    }
}

/// [`read`], off the runtime, with [`READ_TIMEOUT`]. A slow disk is no brief.
pub async fn load(cwd: &Path) -> Found {
    let dir = cwd.to_path_buf();
    let shown = dir.display().to_string();
    let read = tokio::task::spawn_blocking(move || read(&dir));
    match tokio::time::timeout(READ_TIMEOUT, read).await {
        Ok(Ok(found)) => found,
        _ => {
            tracing::warn!("lucinavira: could not be read for {shown}");
            Found::Nothing
        }
    }
}

/// Where a project's memory lives, and the brief [`read`] would inject.
pub fn inspect(cwd: &Path) -> (PathBuf, Found) {
    let root = memory_root(cwd);
    let found = match brief(&root) {
        Brief::Text(text) => Found::Text(text),
        Brief::Oversized(n) => Found::Oversized(n),
        Brief::Nothing => Found::Nothing,
    };
    (root, found)
}

/// One decision to append. Empty text is refused; a long one is refused rather
/// than silently cut, so the caller sees what was stored.
#[derive(Debug, Clone)]
pub struct NewDecision {
    pub decision: String,
    pub context: Option<String>,
    pub file_path: Option<String>,
    pub do_not_revert: bool,
    pub tags: Vec<String>,
}

#[derive(Debug)]
pub struct Recorded {
    pub id: String,
    pub root: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("decision text is empty")]
    Empty,
    #[error("decision text is longer than {0} characters")]
    TooLong(usize),
    #[error("context is longer than {0} characters")]
    ContextTooLong(usize),
    #[error("file path must be a relative path inside the project")]
    BadPath,
    #[error("tag {0:?} must be a short label (letters, digits, hyphen, underscore)")]
    BadTag(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

const DECISION_MAX: usize = 2000;
const CONTEXT_MAX: usize = 2000;

/// Append `decision` to the project's `decisions.jsonl` and a matching digest line.
pub fn record(cwd: &Path, decision: NewDecision) -> Result<Recorded, WriteError> {
    let decision_text = decision.decision.trim().to_string();
    if decision_text.is_empty() {
        return Err(WriteError::Empty);
    }
    if decision_text.chars().count() > DECISION_MAX {
        return Err(WriteError::TooLong(DECISION_MAX));
    }
    let context = match decision.context {
        Some(c) => {
            let c = c.trim().to_string();
            if c.is_empty() {
                None
            } else if c.chars().count() > CONTEXT_MAX {
                return Err(WriteError::ContextTooLong(CONTEXT_MAX));
            } else {
                Some(c)
            }
        }
        None => None,
    };
    let file_path = match decision.file_path {
        Some(p) => Some(check_file_path(&p)?),
        None => None,
    };
    let tags = check_tags(&decision.tags)?;
    let root = memory_root(cwd);
    let dir = root.join(STORE);
    fs::create_dir_all(&dir)?;
    let decisions = dir.join("decisions.jsonl");
    let ts = crate::now_iso();
    let session_id = format!("lucina-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let stored_decision = decision_text.clone();
    let stored_context = context.clone();
    let stored_tags = tags.clone();
    let stored_file = file_path.clone();
    let locked = decision.do_not_revert;
    let legacy_ids = legacy_decision_text(&root);
    let id = with_exclusive(&decisions, |file| {
        let existing = read_file_string(file)?;
        let id = next_decision_id(&format!("{legacy_ids}{existing}"));
        let rec = json!({
            "ts": &ts,
            "session_id": &session_id,
            "file_path": &stored_file,
            "symbol": Value::Null,
            "decision": &stored_decision,
            "context": &stored_context,
            "do_not_revert": locked,
            "tags": &stored_tags,
            "supersedes": Value::Null,
            "superseded_by": Value::Null,
            "outcome": Value::Null,
            "origin": {"ide": "lucinavira", "agent_model": Value::Null, "ts": &ts},
            "id": &id,
        });
        append_line(file, &rec)?;
        Ok(id)
    })?;
    let digest = json!({
        "id": &id,
        "summary": summary(&decision_text),
        "tags": tags,
        "file": file_path,
        "do_not_revert": decision.do_not_revert,
        "weight": 0.5,
        "ts": ts,
        "outcome": Value::Null,
        "why": context.as_deref().map(|c| clip(c, WHY_CHARS)),
    });
    // The decision line is already durable. The brief is read from
    // decisions.jsonl, so a missing digest line does not hide it from the
    // next agent.
    if let Err(e) = with_exclusive(&dir.join("digest.jsonl"), |file| append_line(file, &digest)) {
        tracing::warn!("lucinavira: digest line for {id} was not written: {e}");
    }
    ensure_roadmap(&dir, &root, &decision_text);
    Ok(Recorded { id, root })
}

fn check_file_path(path: &str) -> Result<String, WriteError> {
    let path = path.trim();
    if path.is_empty() || path.len() > 300 || path.contains('\n') || path.contains('\0') {
        return Err(WriteError::BadPath);
    }
    let p = Path::new(path);
    if p.is_absolute()
        || p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(WriteError::BadPath);
    }
    Ok(path.to_string())
}

fn check_tags(tags: &[String]) -> Result<Vec<String>, WriteError> {
    if tags.len() > 8 {
        return Err(WriteError::BadTag(format!("{} tags", tags.len())));
    }
    let mut out = Vec::new();
    for t in tags {
        let t = t.trim();
        if t.is_empty() {
            continue;
        }
        if t.len() > 32
            || !t
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(WriteError::BadTag(t.to_string()));
        }
        out.push(t.to_string());
    }
    Ok(out)
}

fn ensure_roadmap(dir: &Path, root: &Path, decision: &str) {
    let path = dir.join("roadmap.yaml");
    // A roadmap already in `.codevira` stays the one that is read until this
    // directory has its own. Writing a stub here would hide it.
    if path.exists() || root.join(LEGACY_STORE).join("roadmap.yaml").exists() {
        return;
    }
    let name = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("project");
    let body = format!(
        "project: {}\nversion: '1.0'\ncurrent_phase:\n  number: 1\n  name: In progress\n  status: in_progress\n  next_action: {}\n  description: Recorded by Lucina agents.\n  goal: Recorded by Lucina agents.\nupcoming_phases: []\ndeferred: []\ncompleted_phases: []\n",
        yaml_quote(name),
        yaml_quote(&clip(decision, 200))
    );
    let tmp = dir.join(format!(".roadmap-{}.tmp", std::process::id()));
    if fs::write(&tmp, body).is_ok() {
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }
}

fn yaml_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

enum Brief {
    Text(String),
    Oversized(u64),
    Nothing,
}

/// `.lucinavira` when that file exists, otherwise the same file in `.codevira`.
fn read_roadmap(primary: &Path, legacy: Option<&Path>) -> Result<Option<String>, ReadErr> {
    match read_limited(&primary.join("roadmap.yaml"), ROADMAP_CAP) {
        Ok(Some(text)) => Ok(Some(text)),
        Ok(None) => match legacy {
            Some(dir) => read_limited(&dir.join("roadmap.yaml"), ROADMAP_CAP),
            None => Ok(None),
        },
        Err(e) => Err(e),
    }
}

/// Both stores, legacy first, so a decision written to `.lucinavira` sits after
/// the ones still in `.codevira` and an amendment can overlay either.
fn read_merged(
    primary: &Path,
    legacy: Option<&Path>,
    name: &str,
    cap: u64,
) -> Result<Option<String>, ReadErr> {
    let mut out = String::new();
    let mut any = false;
    for dir in legacy.into_iter().chain(std::iter::once(primary)) {
        match read_limited(&dir.join(name), cap) {
            Ok(Some(text)) => {
                any = true;
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&text);
            }
            Ok(None) => {}
            Err(e) => return Err(e),
        }
    }
    if any {
        Ok(Some(out))
    } else {
        Ok(None)
    }
}

fn legacy_decision_text(root: &Path) -> String {
    fs::read_to_string(root.join(LEGACY_STORE).join("decisions.jsonl")).unwrap_or_default()
}

fn brief(root: &Path) -> Brief {
    let primary = root.join(STORE);
    let legacy_dir = root.join(LEGACY_STORE);
    let legacy = legacy_dir.is_dir().then_some(legacy_dir.as_path());
    if !primary.is_dir() && legacy.is_none() {
        return Brief::Nothing;
    }
    let phase = match read_roadmap(&primary, legacy) {
        Ok(Some(text)) => phase_of(&text).filter(|p| !phase_is_stub(p)),
        _ => None,
    };
    let decisions = match read_merged(&primary, legacy, "decisions.jsonl", DECISIONS_CAP) {
        Ok(Some(text)) => live_decisions(&text),
        Ok(None) => Vec::new(),
        Err(ReadErr::Oversized(n)) => return Brief::Oversized(n),
        Err(ReadErr::Io(e)) => {
            tracing::warn!("lucinavira: decisions.jsonl: {e}");
            Vec::new()
        }
    };
    let sessions = match read_merged(&primary, legacy, "sessions.jsonl", SESSIONS_CAP) {
        Ok(Some(text)) => recent_sessions(&text),
        Ok(None) | Err(ReadErr::Oversized(_)) => Vec::new(),
        Err(ReadErr::Io(e)) => {
            tracing::warn!("lucinavira: sessions.jsonl: {e}");
            Vec::new()
        }
    };
    if phase.is_none() && decisions.is_empty() && sessions.is_empty() {
        return Brief::Nothing;
    }
    match render(phase.as_ref(), &decisions, &sessions) {
        Some(text) => Brief::Text(text),
        None => Brief::Oversized(CAP as u64),
    }
}

struct Phase {
    name: String,
    status: String,
    next_action: String,
}

fn phase_is_stub(p: &Phase) -> bool {
    let next = p.next_action.to_lowercase();
    let name = p.name.to_lowercase();
    (next.is_empty() || next.contains("auto-generated stub"))
        && (name.is_empty() || name == "getting started" || name.contains("initial development"))
}

fn render(phase: Option<&Phase>, decisions: &[Value], sessions: &[String]) -> Option<String> {
    let mut picked: Vec<&Value> = decisions
        .iter()
        .filter(|d| truthy_bool(d, "do_not_revert"))
        .collect();
    for d in decisions {
        if picked.len() >= MAX_DECISIONS {
            break;
        }
        if !truthy_bool(d, "do_not_revert") {
            picked.push(d);
        }
    }
    picked.truncate(MAX_DECISIONS);

    let header = "Background for this checkout, from Lucinavira. Verify it against the tree.";
    let mut phase_block = String::new();
    if let Some(p) = phase {
        if !p.name.is_empty() {
            if p.status.is_empty() {
                phase_block.push_str(&format!("Phase: {}\n", p.name));
            } else {
                phase_block.push_str(&format!("Phase: {} ({})\n", p.name, p.status));
            }
        }
        if !p.next_action.is_empty() {
            phase_block.push_str(&format!("Next: {}\n", clip(&p.next_action, 300)));
        }
    }

    let mut decision_lines: Vec<String> = picked.iter().map(|d| decision_line(d)).collect();
    let mut session_lines = sessions.to_vec();

    loop {
        let text = assemble(header, &phase_block, &decision_lines, &session_lines);
        if text.len() <= CAP {
            let text = neutralize(&text);
            return (!text.trim().is_empty()).then_some(text);
        }
        if !decision_lines.is_empty() {
            decision_lines.pop();
            continue;
        }
        if !session_lines.is_empty() {
            session_lines.pop();
            continue;
        }
        if !phase_block.is_empty() {
            phase_block.clear();
            continue;
        }
        return None;
    }
}

fn assemble(header: &str, phase: &str, decisions: &[String], sessions: &[String]) -> String {
    let mut out = String::from(header);
    out.push('\n');
    if !phase.is_empty() {
        out.push('\n');
        out.push_str(phase.trim_end());
        out.push('\n');
    }
    if !decisions.is_empty() {
        out.push_str("\nDecisions:\n");
        for line in decisions {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !sessions.is_empty() {
        out.push_str("\nRecent sessions:\n");
        for line in sessions {
            out.push_str("- ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

fn decision_line(d: &Value) -> String {
    let id = d.get("id").and_then(|v| v.as_str()).unwrap_or("?");
    let locked = if truthy_bool(d, "do_not_revert") {
        " locked:"
    } else {
        ""
    };
    let text = clip(
        d.get("decision").and_then(|v| v.as_str()).unwrap_or(""),
        DECISION_CHARS,
    );
    let file = d
        .get("file_path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    let why = d
        .get("context")
        .and_then(|v| v.as_str())
        .map(|s| clip(s, WHY_CHARS))
        .filter(|s| !s.is_empty());
    match why {
        Some(why) => format!("- [{id}]{locked} {text}{file} — {why}"),
        None => format!("- [{id}]{locked} {text}{file}"),
    }
}

fn neutralize(s: &str) -> String {
    s.replace("</lucinavira>", "</ lucinavira>")
}

fn live_decisions(text: &str) -> Vec<Value> {
    let folded = fold_jsonl(text);
    let mut live: Vec<Value> = folded.into_iter().filter(|d| !stale(d)).collect();
    live.sort_by(|a, b| {
        let ta = a.get("ts").and_then(|v| v.as_str()).unwrap_or("");
        let tb = b.get("ts").and_then(|v| v.as_str()).unwrap_or("");
        tb.cmp(ta)
    });
    live
}

fn stale(d: &Value) -> bool {
    d.get("outcome").and_then(|v| v.as_str()) == Some("reverted")
        || truthy_bool(d, "is_outdated")
        || truthy_bool(d, "is_superseded")
        || d.get("superseded_by")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty())
}

fn truthy_bool(d: &Value, key: &str) -> bool {
    d.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// Amendments overlay the base record and must not replace its `ts`.
fn fold_jsonl(text: &str) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut by_id: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    for raw in text.lines() {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        let amend = rec
            .get("_amendment_to_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let id = amend
            .clone()
            .or_else(|| rec.get("id").and_then(|v| v.as_str()).map(str::to_string));
        let Some(id) = id.filter(|s| !s.is_empty()) else {
            continue;
        };
        if amend.is_some() {
            if let Some(base) = by_id.get_mut(&id) {
                overlay(base, &rec);
            } else {
                by_id.insert(id.clone(), rec);
                order.push(id);
            }
        } else if let Some(existing) = by_id.get(&id).cloned() {
            if existing
                .get("_amendment_to_id")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty())
            {
                let mut merged = rec;
                overlay(&mut merged, &existing);
                by_id.insert(id, merged);
            } else {
                by_id.insert(id, rec);
            }
        } else {
            by_id.insert(id.clone(), rec);
            order.push(id);
        }
    }
    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect()
}

fn overlay(base: &mut Value, amend: &Value) {
    let Some(extra) = amend.as_object() else {
        return;
    };
    let Some(obj) = base.as_object_mut() else {
        return;
    };
    let has_ts = obj
        .get("ts")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty());
    for (k, v) in extra {
        if k.starts_with('_') || (k == "ts" && has_ts) {
            continue;
        }
        obj.insert(k.clone(), v.clone());
    }
}

fn recent_sessions(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for raw in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(raw.trim()) else {
            continue;
        };
        if v.get("_amendment_to_id")
            .and_then(|x| x.as_str())
            .is_some_and(|s| !s.is_empty())
        {
            continue;
        }
        let task = text_field(&v, "task");
        let summary = text_field(&v, "summary");
        let phase = text_field(&v, "phase");
        let body = if !summary.is_empty() { summary } else { phase };
        if task.is_empty() && body.is_empty() {
            continue;
        }
        let line = if body.is_empty() {
            clip(&task, SESSION_CHARS)
        } else if task.is_empty() {
            clip(&body, SESSION_CHARS)
        } else {
            format!("{} — {}", clip(&task, 80), clip(&body, 100))
        };
        lines.push(line);
    }
    lines.reverse();
    lines.truncate(2);
    lines
}

fn text_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn phase_of(yaml: &str) -> Option<Phase> {
    let lines: Vec<&str> = yaml.lines().collect();
    let start = lines.iter().position(|line| {
        let t = line.trim();
        !line.starts_with(' ')
            && !line.starts_with('\t')
            && (t == "current_phase:" || t.starts_with("current_phase:"))
    })? + 1;
    let mut name = String::new();
    let mut status = String::new();
    let mut next_action = String::new();
    let mut key: Option<String> = None;
    let mut val = String::new();
    let mut base: Option<usize> = None;
    for line in &lines[start..] {
        if line.trim().is_empty() {
            continue;
        }
        let indent = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        if base.is_none() {
            if indent == 0 {
                break;
            }
            base = Some(indent);
        }
        if indent < base.unwrap_or(0) {
            break;
        }
        let content = line.trim();
        if indent == base.unwrap_or(0) {
            take_phase_field(&mut key, &mut val, &mut name, &mut status, &mut next_action);
            let Some((k, rest)) = content.split_once(':') else {
                continue;
            };
            let rest = rest.trim();
            key = Some(k.trim().to_string());
            if rest == ">" || rest == "|" || rest == ">-" || rest == "|-" || rest.is_empty() {
                val.clear();
            } else {
                val = rest.to_string();
            }
        } else if key.is_some() {
            if !val.is_empty() {
                val.push(' ');
            }
            val.push_str(content);
        }
    }
    take_phase_field(&mut key, &mut val, &mut name, &mut status, &mut next_action);
    if name.is_empty() && next_action.is_empty() {
        None
    } else {
        Some(Phase {
            name,
            status,
            next_action,
        })
    }
}

fn take_phase_field(
    key: &mut Option<String>,
    val: &mut String,
    name: &mut String,
    status: &mut String,
    next: &mut String,
) {
    let Some(k) = key.take() else {
        return;
    };
    let v = unquote(val.trim());
    val.clear();
    match k.as_str() {
        "name" => *name = v,
        "status" => *status = v,
        "next_action" => *next = v,
        _ => {}
    }
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 {
        let b = s.as_bytes();
        if (b[0] == b'"' && b[s.len() - 1] == b'"') || (b[0] == b'\'' && b[s.len() - 1] == b'\'') {
            let inner = &s[1..s.len() - 1];
            if b[0] == b'"' {
                return inner.replace("\\\"", "\"").replace("\\\\", "\\");
            }
            return inner.to_string();
        }
    }
    s.to_string()
}

fn clip(s: &str, max: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max {
        return collapsed;
    }
    let take = max.saturating_sub(1);
    let mut out: String = collapsed.chars().take(take).collect();
    if let Some(space) = out.rfind(' ') {
        if space > take / 2 {
            out.truncate(space);
        }
    }
    out.push('…');
    out
}

fn summary(decision: &str) -> String {
    clip(decision, 80)
}

enum ReadErr {
    Oversized(u64),
    Io(std::io::Error),
}

fn read_limited(path: &Path, cap: u64) -> Result<Option<String>, ReadErr> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ReadErr::Io(e)),
    };
    if !meta.is_file() {
        return Ok(None);
    }
    if meta.len() > cap {
        return Err(ReadErr::Oversized(meta.len()));
    }
    let mut file = File::open(path).map_err(ReadErr::Io)?;
    let held = flock(&file, rustix::fs::FlockOperation::LockShared);
    let mut buf = String::new();
    let read = file.read_to_string(&mut buf).map_err(ReadErr::Io);
    if held {
        let _ = flock(&file, rustix::fs::FlockOperation::Unlock);
    }
    read?;
    Ok(Some(buf))
}

fn with_exclusive<T>(
    path: &Path,
    f: impl FnOnce(&mut File) -> Result<T, WriteError>,
) -> Result<T, WriteError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let held = flock(&file, rustix::fs::FlockOperation::LockExclusive);
    let result = f(&mut file);
    if held {
        let _ = flock(&file, rustix::fs::FlockOperation::Unlock);
    }
    result
}

fn flock(file: &File, op: rustix::fs::FlockOperation) -> bool {
    match rustix::fs::flock(file, op) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("lucinavira: flock failed ({e}); continuing without it");
            false
        }
    }
}

fn read_file_string(file: &mut File) -> Result<String, WriteError> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0))?;
    let mut buf = String::new();
    file.read_to_string(&mut buf)?;
    Ok(buf)
}

fn append_line(file: &mut File, value: &Value) -> Result<(), WriteError> {
    use std::io::{Seek, SeekFrom};
    let mut line = serde_json::to_string(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    if line.contains('\n') {
        line = line.replace('\n', " ");
    }
    line.push('\n');
    file.seek(SeekFrom::End(0))?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    Ok(())
}

fn next_decision_id(existing: &str) -> String {
    let mut max_n: i64 = 0;
    for raw in existing.lines() {
        let Ok(rec) = serde_json::from_str::<Value>(raw.trim()) else {
            continue;
        };
        if rec
            .get("_amendment_to_id")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty())
        {
            continue;
        }
        let Some(id) = rec.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(n) = parse_decision_seq(id) else {
            continue;
        };
        max_n = max_n.max(n);
    }
    format_decision_seq(max_n + 1)
}

fn parse_decision_seq(id: &str) -> Option<i64> {
    let body = id.strip_prefix('D')?;
    if body.len() > 6 || body.chars().any(|c| c.is_ascii_lowercase()) {
        return None;
    }
    i64::from_str_radix(body, 36).ok()
}

fn format_decision_seq(n: i64) -> String {
    const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut n = n.max(0) as u64;
    let mut buf = [b'0'; 6];
    for slot in buf.iter_mut().rev() {
        *slot = DIGITS[(n % 36) as usize];
        n /= 36;
    }
    format!("D{}", std::str::from_utf8(&buf).unwrap_or("000001"))
}

/// The directory whose Lucinavira store is this cwd's project memory.
pub fn memory_root(start: &Path) -> PathBuf {
    let start = if start.is_dir() {
        start.to_path_buf()
    } else {
        start
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| start.to_path_buf())
    };
    let mut cur = start.clone();
    let mut nearest_store: Option<PathBuf> = None;
    loop {
        if cur.join(".git").exists() {
            return main_worktree(&cur);
        }
        if nearest_store.is_none() && (cur.join(STORE).is_dir() || cur.join(LEGACY_STORE).is_dir())
        {
            nearest_store = Some(cur.clone());
        }
        if !cur.pop() {
            break;
        }
    }
    nearest_store.unwrap_or(start)
}

fn main_worktree(root: &Path) -> PathBuf {
    if isolated_worktree() {
        return root.to_path_buf();
    }
    let git_path = root.join(".git");
    if !git_path.is_file() {
        return root.to_path_buf();
    }
    let Ok(text) = fs::read_to_string(&git_path) else {
        return root.to_path_buf();
    };
    let text = text.trim();
    let Some(rest) = text.strip_prefix("gitdir:") else {
        return root.to_path_buf();
    };
    let mut gitdir = PathBuf::from(rest.trim());
    if gitdir.is_relative() {
        gitdir = root.join(gitdir);
    }
    let Some(parent) = gitdir.parent() else {
        return root.to_path_buf();
    };
    if parent.file_name().and_then(|s| s.to_str()) != Some("worktrees") {
        return root.to_path_buf();
    }
    let Some(git) = parent.parent() else {
        return root.to_path_buf();
    };
    if git.file_name().and_then(|s| s.to_str()) != Some(".git") {
        return root.to_path_buf();
    }
    let Some(main) = git.parent() else {
        return root.to_path_buf();
    };
    if main.is_dir() {
        main.to_path_buf()
    } else {
        root.to_path_buf()
    }
}

fn isolated_worktree() -> bool {
    env_flag("LUCINAVIRA_WORKTREE_ISOLATED") || env_flag("CODEVIRA_WORKTREE_ISOLATED")
}

fn env_flag(name: &str) -> bool {
    matches!(
        std::env::var(name)
            .ok()
            .as_deref()
            .map(str::trim)
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_tree(root: &Path) {
        let dir = root.join(STORE);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("roadmap.yaml"),
            "project: sample\nversion: '1.0'\ncurrent_phase:\n  number: 1\n  name: Persistence\n  status: in_progress\n  next_action: >\n    Load this phase\n    into every new agent\nupcoming_phases: []\n",
        )
        .unwrap();
        fs::write(
            dir.join("decisions.jsonl"),
            concat!(
                "{\"id\":\"D000001\",\"ts\":\"2026-01-01T00:00:00Z\",\"decision\":\"Keep the public API on the Pi.\",\"context\":\"The owner said so.\",\"do_not_revert\":true,\"outcome\":null,\"file_path\":\"docs/API.md\"}\n",
                "{\"id\":\"D000002\",\"ts\":\"2026-02-01T00:00:00Z\",\"decision\":\"This approach was reverted.\",\"do_not_revert\":false,\"outcome\":null}\n",
                "{\"id\":\"D000002\",\"ts\":\"2026-02-02T00:00:00Z\",\"_amendment_to_id\":\"D000002\",\"outcome\":\"reverted\"}\n",
                "{\"id\":\"D000003\",\"ts\":\"2026-03-01T00:00:00Z\",\"decision\":\"Use worktrees under Projects.\",\"context\":\"Each worktree had filled its own target dir.\",\"do_not_revert\":false,\"outcome\":null}\n",
            ),
        )
        .unwrap();
        fs::write(
            dir.join("sessions.jsonl"),
            "{\"id\":\"S000001\",\"ts\":\"2026-03-02T00:00:00Z\",\"task\":\"Wire project memory\",\"phase\":\"agentd reads .lucinavira\",\"summary\":null}\n",
        )
        .unwrap();
    }

    #[test]
    fn the_brief_keeps_the_phase_the_lock_and_drops_a_reverted_decision() {
        let dir = tempfile::tempdir().unwrap();
        write_tree(dir.path());
        let Found::Text(text) = read(dir.path()) else {
            panic!("expected a brief");
        };
        assert!(text.contains("Phase: Persistence (in_progress)"), "{text}");
        assert!(
            text.contains("Load this phase into every new agent"),
            "{text}"
        );
        assert!(text.contains("[D000001] locked"), "{text}");
        assert!(text.contains("docs/API.md"), "{text}");
        assert!(text.contains("[D000003]"), "{text}");
        assert!(!text.contains("reverted"), "{text}");
        assert!(text.contains("Wire project memory"), "{text}");
        assert!(text.len() <= CAP);
        let wrapped = wrap(&text);
        assert!(wrapped.starts_with("<lucinavira>\n"));
        assert!(wrapped.ends_with("</lucinavira>\n\n"));
        assert!(!text.to_ascii_lowercase().contains("codevira"), "{text}");
    }

    #[test]
    fn a_stub_phase_with_no_decisions_is_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let c = dir.path().join(STORE);
        fs::create_dir_all(&c).unwrap();
        fs::write(
            c.join("roadmap.yaml"),
            "current_phase:\n  name: Getting Started\n  status: pending\n  next_action: Auto-generated stub\n",
        )
        .unwrap();
        assert_eq!(read(dir.path()), Found::Nothing);
    }

    #[test]
    fn a_linked_worktree_reads_the_main_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        write_tree(&main);
        fs::create_dir_all(main.join(".git/worktrees/wt")).unwrap();
        let wt = dir.path().join("wt");
        fs::create_dir_all(&wt).unwrap();
        let gitdir = main.join(".git/worktrees/wt");
        fs::write(wt.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        let Found::Text(text) = read(&wt) else {
            panic!("worktree should see the main memory");
        };
        assert!(text.contains("[D000001]"), "{text}");
        assert_eq!(memory_root(&wt), main);
    }

    #[test]
    fn record_appends_the_next_id_and_the_next_read_shows_it() {
        let dir = tempfile::tempdir().unwrap();
        write_tree(dir.path());
        let recorded = record(
            dir.path(),
            NewDecision {
                decision: "New agents load this file.".into(),
                context: Some("So a session does not start blank.".into()),
                file_path: Some("crates/lucina-agentd/src/project_memory.rs".into()),
                do_not_revert: false,
                tags: vec!["agents".into()],
            },
        )
        .unwrap();
        assert_eq!(recorded.id, "D000004");
        let Found::Text(text) = read(dir.path()) else {
            panic!("brief");
        };
        assert!(text.contains("[D000004]"), "{text}");
        assert!(text.contains("New agents load this file."), "{text}");
        let digest = fs::read_to_string(dir.path().join(".lucinavira/digest.jsonl")).unwrap();
        assert!(digest.contains("D000004"), "{digest}");
    }

    #[test]
    fn a_legacy_store_is_read_and_a_new_decision_continues_its_ids() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join(LEGACY_STORE);
        fs::create_dir_all(&legacy).unwrap();
        fs::write(
            legacy.join("roadmap.yaml"),
            "current_phase:\n  name: Persistence\n  status: in_progress\n  next_action: Keep the old decisions\n",
        )
        .unwrap();
        fs::write(
            legacy.join("decisions.jsonl"),
            "{\"id\":\"D000001\",\"ts\":\"2026-01-01T00:00:00Z\",\"decision\":\"Keep the public API on the Pi.\",\"do_not_revert\":true,\"outcome\":null}\n",
        )
        .unwrap();
        let Found::Text(text) = read(dir.path()) else {
            panic!("a .codevira checkout is still a brief");
        };
        assert!(text.contains("[D000001] locked"), "{text}");
        assert!(text.contains("from Lucinavira"), "{text}");
        assert!(!text.to_ascii_lowercase().contains("codevira"), "{text}");

        let recorded = record(
            dir.path(),
            NewDecision {
                decision: "New decisions go in the Lucinavira directory.".into(),
                context: None,
                file_path: None,
                do_not_revert: false,
                tags: vec![],
            },
        )
        .unwrap();
        assert_eq!(recorded.id, "D000002");
        assert!(dir.path().join(".lucinavira/decisions.jsonl").is_file());
        assert!(!dir.path().join(".lucinavira/roadmap.yaml").exists());
        let Found::Text(text) = read(dir.path()) else {
            panic!("both stores");
        };
        assert!(text.contains("[D000001]"), "{text}");
        assert!(text.contains("[D000002]"), "{text}");
        assert!(text.contains("Phase: Persistence"), "{text}");
    }

    #[test]
    fn a_parent_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let err = record(
            dir.path(),
            NewDecision {
                decision: "no".into(),
                context: None,
                file_path: Some("../secrets".into()),
                do_not_revert: false,
                tags: vec![],
            },
        )
        .unwrap_err();
        assert!(matches!(err, WriteError::BadPath));
    }
}
