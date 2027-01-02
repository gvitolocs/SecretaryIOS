//! Batch archive and unarchive in one pass over the store (`POST /agents/archive`,
//! `POST /agents/unarchive`).
//!
//! Protections for archive:
//! - With a filter (or when not explicitly named by agent id with `force: true`), never takes a
//!   running agent, a queued agent, one whose worktree has uncommitted files, or one whose worktree
//!   has commits that are on no other branch. Skipped agents are listed with the reason.
//! - Archiving removes no file and no worktree.
//! - Unarchiving restores the chat and keeps its `created_at` (its place in the list). If its
//!   worktree directory is gone, the item warns and names the branch when known (and whether that
//!   branch still exists in the main repository).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use chrono::{DateTime, Duration, Utc};
use lucina_agents::ids::{parse_id, Kind};
use lucina_agents::workspace::WorkspaceRecord;
use lucina_agents::{AgentRecord, AgentStatus};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::{Agent, Caller, Effect, Event, Manager, ManagerError, PARENT_LABEL, QUEUED_LABEL};
use crate::now_iso;
use crate::workspaces::git;

/// Request body for `POST /agents/archive` and `POST /agents/unarchive`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShelfRequest {
    /// Agent ids (or unique prefixes), run ids (`TC-R443`), or workspace ids / names / paths.
    #[serde(default)]
    pub targets: Vec<String>,
    /// Filter by lead code (e.g. `TC`), case-insensitive.
    #[serde(default)]
    pub lead: Option<String>,
    /// Filter by repository name (project name, main repo dir, or `.worktrees/<repo>/`).
    #[serde(default)]
    pub repo: Option<String>,
    /// Only ended agents (idle, error, or closed; not running, initializing, queued, or waiting
    /// for permission).
    #[serde(default)]
    pub ended: bool,
    /// Only agents whose last activity (else `updatedAt`, else `createdAt`) is at least this old
    /// (e.g. `2d`, `12h`, `30m`, `90s`, `1w`).
    #[serde(default)]
    pub older_than: Option<String>,
    /// Preview only; change nothing in memory or on disk.
    #[serde(default)]
    pub dry_run: bool,
    /// Override archive safety protections ONLY for agents explicitly named by id in `targets`.
    /// Never overrides filters.
    #[serde(default)]
    pub force: bool,
}

impl ShelfRequest {
    fn has_filter(&self) -> bool {
        self.lead.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.repo.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.ended
            || self
                .older_than
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }
}

/// One agent archived or unarchived (or previewed under `dryRun`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShelfItem {
    pub agent_id: String,
    pub short_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_missing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_exists: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// One agent skipped with the reason (and what to do next when helpful).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedItem {
    pub agent_id: String,
    pub short_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub status: String,
    pub reason: String,
}

/// Reply of `POST /agents/archive` and `POST /agents/unarchive`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShelfReport {
    pub action: &'static str,
    pub dry_run: bool,
    pub matched: usize,
    pub done: Vec<ShelfItem>,
    pub skipped: Vec<SkippedItem>,
    pub not_found: Vec<String>,
    pub elapsed_ms: u64,
}

/// Parse a duration string like `2d`, `12h`, `30m`, `90s`, `1w`, `500ms`. Bare numbers are seconds.
pub fn parse_older_than(s: &str) -> Option<Duration> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult_ms): (&str, f64) = if let Some(n) = s.strip_suffix("ms") {
        (n, 1.0)
    } else if let Some(n) = s.strip_suffix('w') {
        (n, 7.0 * 86_400_000.0)
    } else if let Some(n) = s.strip_suffix('d') {
        (n, 86_400_000.0)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3_600_000.0)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60_000.0)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1_000.0)
    } else {
        (s, 1_000.0)
    };
    let n: f64 = num.trim().parse().ok()?;
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    let ms = (n * mult_ms).round();
    if ms < 1.0 || ms > (i64::MAX / 2) as f64 {
        return None;
    }
    Some(Duration::milliseconds(ms as i64))
}

fn is_queued(record: &AgentRecord) -> bool {
    record.labels.get(QUEUED_LABEL).is_some_and(|v| v == "true")
}

/// Whether an agent has ended: done (`idle`), `error`, or stopped (`closed`), and not queued or
/// waiting for a permission prompt.
pub fn is_ended(status: AgentStatus, queued: bool, pending_permissions: usize) -> bool {
    !queued
        && pending_permissions == 0
        && matches!(
            status,
            AgentStatus::Idle | AgentStatus::Error | AgentStatus::Closed
        )
}

fn first_issued_id(text: &str, want: Option<Kind>) -> Option<String> {
    for tok in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        if tok.is_empty() {
            continue;
        }
        let upper = tok.trim_matches('-').to_ascii_uppercase();
        if let Some(parsed) = parse_id(&upper) {
            if want.is_none() || want == Some(parsed.kind) {
                return Some(upper);
            }
        }
    }
    None
}

fn label_value(record: &AgentRecord, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = record
            .labels
            .get(*k)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            return Some(v.to_string());
        }
    }
    None
}

fn ws_label_value(ws: &WorkspaceRecord, keys: &[&str]) -> Option<String> {
    for entry in &ws.labels {
        if let Some((k, v)) = entry.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if !v.is_empty() && keys.iter().any(|want| k.eq_ignore_ascii_case(want)) {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Extract a run id (e.g. `TC-R443`) from labels, title, or workspace metadata.
fn agent_run_id(record: &AgentRecord, ws: Option<&WorkspaceRecord>) -> Option<String> {
    if let Some(v) = label_value(record, &["run", "lucina.run", "runId", "lucina.run-id"]) {
        return Some(v.to_ascii_uppercase());
    }
    if let Some(id) = record
        .title
        .as_deref()
        .and_then(|t| first_issued_id(t, Some(Kind::Run)))
    {
        return Some(id);
    }
    if let Some(w) = ws {
        if let Some(v) = ws_label_value(w, &["run", "lucina.run", "runId"]) {
            return Some(v.to_ascii_uppercase());
        }
        for s in [
            w.title.as_deref(),
            w.branch.as_deref(),
            Some(w.display_name.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(id) = first_issued_id(s, Some(Kind::Run)) {
                return Some(id);
            }
        }
    }
    None
}

fn agent_leads(record: &AgentRecord, ws: Option<&WorkspaceRecord>) -> Vec<String> {
    let mut leads = Vec::new();
    let mut push = |s: &str| {
        let up = s.trim().to_ascii_uppercase();
        if !up.is_empty() && !leads.contains(&up) {
            leads.push(up);
        }
    };
    if let Some(v) = label_value(record, &["lead", "lucina.lead"]) {
        push(&v);
    }
    if let Some(run) = agent_run_id(record, ws) {
        if let Some(p) = parse_id(&run) {
            push(&p.prefix);
        }
    }
    if let Some(chg) = label_value(record, &["change", "lucina.change"]) {
        if let Some(p) = parse_id(&chg.to_ascii_uppercase()) {
            push(&p.prefix);
        }
    }
    if let Some(title) = record.title.as_deref() {
        if let Some(id) = first_issued_id(title, None) {
            if let Some(p) = parse_id(&id) {
                if matches!(p.kind, Kind::Run | Kind::Change | Kind::Version) {
                    push(&p.prefix);
                }
            }
        }
    }
    if let Some(w) = ws {
        if let Some(v) = ws_label_value(w, &["lead", "lucina.lead"]) {
            push(&v);
        }
        for s in [
            w.title.as_deref(),
            w.branch.as_deref(),
            Some(w.display_name.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(id) = first_issued_id(s, None) {
                if let Some(p) = parse_id(&id) {
                    if matches!(p.kind, Kind::Run | Kind::Change | Kind::Version) {
                        push(&p.prefix);
                    }
                }
            }
        }
    }
    leads
}

fn path_last_segment(p: &str) -> Option<&str> {
    Path::new(p).file_name().and_then(|s| s.to_str())
}

fn worktree_repo_from_cwd(cwd: &str) -> Option<&str> {
    let (_, rest) = cwd.split_once("/.worktrees/")?;
    let repo = rest.split('/').next()?;
    (!repo.is_empty()).then_some(repo)
}

fn agent_repo_match(
    record: &AgentRecord,
    ws: Option<&WorkspaceRecord>,
    project_name: Option<&str>,
    project_root: Option<&str>,
    want: &str,
) -> bool {
    let want = want.trim().trim_end_matches('/');
    if want.is_empty() {
        return true;
    }
    let want_lc = want.to_ascii_lowercase();
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(p) = project_name.filter(|s| !s.is_empty()) {
        candidates.push(p);
    }
    if let Some(r) = project_root.filter(|s| !s.is_empty()) {
        candidates.push(r);
        if let Some(seg) = path_last_segment(r) {
            candidates.push(seg);
        }
    }
    if let Some(w) = ws {
        if let Some(mr) = w.main_repo_root.as_deref() {
            candidates.push(mr);
            if let Some(seg) = path_last_segment(mr) {
                candidates.push(seg);
            }
        }
    }
    if let Some(r) = worktree_repo_from_cwd(&record.cwd) {
        candidates.push(r);
    }
    if candidates.is_empty() {
        if let Some(seg) = path_last_segment(&record.cwd) {
            candidates.push(seg);
        }
    }
    candidates.iter().any(|c| {
        let c_trim = c.trim_end_matches('/');
        if want.contains('/') {
            c_trim.eq_ignore_ascii_case(want)
                || c_trim
                    .to_ascii_lowercase()
                    .ends_with(&format!("/{want_lc}"))
        } else {
            c_trim.eq_ignore_ascii_case(want)
        }
    })
}

fn agent_timestamp(record: &AgentRecord) -> Option<DateTime<Utc>> {
    for raw in [
        record.last_activity_at.as_deref(),
        Some(record.updated_at.as_str()),
        Some(record.created_at.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
            return Some(dt.with_timezone(&Utc));
        }
    }
    None
}

fn has_git_marker(dir: &Path) -> bool {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.join(".git").exists() {
            return true;
        }
        cur = d.parent();
    }
    false
}

/// Check whether a worktree directory has uncommitted files or commits on no other branch.
/// Returns `Some(reason)` if unsafe to archive by filter, `None` if clean / not a git dir / missing.
async fn worktree_block_reason(dir: &Path) -> Option<String> {
    if !dir.is_dir() || !has_git_marker(dir) {
        return None;
    }
    if git::is_dirty(dir).await {
        return Some(
            "uncommitted files in worktree (commit or stash them, or pass the agent id with --force)"
                .into(),
        );
    }
    // Check if HEAD exists (an unborn branch has no commits).
    git::read(dir, &["rev-parse", "--verify", "--quiet", "HEAD"]).await?;
    // Named branch vs detached HEAD.
    let branch = git::read(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await;
    let out = match branch.as_deref() {
        Some(b) if !b.is_empty() => {
            let ex_local = format!("--exclude={b}");
            let ex_remote = format!("--exclude=*/{b}");
            git::run(
                dir,
                &[
                    "rev-list",
                    "--count",
                    "HEAD",
                    "--not",
                    &ex_local,
                    "--branches",
                    &ex_remote,
                    "--remotes",
                ],
            )
            .await
        }
        _ => {
            git::run(
                dir,
                &[
                    "rev-list",
                    "--count",
                    "HEAD",
                    "--not",
                    "--branches",
                    "--remotes",
                ],
            )
            .await
        }
    };
    match out {
        Ok(o) if o.ok => {
            let count: u64 = o.stdout.trim().parse().unwrap_or(0);
            if count > 0 {
                let noun = if count == 1 { "commit" } else { "commits" };
                Some(format!(
                    "{count} {noun} on no other branch (merge or push to another branch, or pass the agent id with --force)"
                ))
            } else {
                None
            }
        }
        _ => Some(
            "could not verify worktree commits (inspect the worktree, or pass the agent id with --force)"
                .into(),
        ),
    }
}

/// Check if an agent's worktree directory is gone, and whether its branch still exists.
#[derive(Debug, Clone, Default)]
struct MissingWorktree {
    missing: bool,
    branch: Option<String>,
    branch_exists: Option<bool>,
    warning: Option<String>,
}

async fn check_missing_worktree(
    cwd: &str,
    ws: Option<&WorkspaceRecord>,
    project_root: Option<&str>,
) -> MissingWorktree {
    if Path::new(cwd).is_dir() {
        return MissingWorktree::default();
    }
    let branch = ws.and_then(|w| w.branch.clone()).filter(|b| !b.is_empty());
    let main_repo = ws
        .and_then(|w| w.main_repo_root.as_deref())
        .or(project_root)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let branch_exists = match (&branch, &main_repo) {
        (Some(b), Some(repo)) if repo.is_dir() => {
            let ref_name = format!("refs/heads/{b}");
            match git::run(repo, &["show-ref", "--verify", "--quiet", &ref_name]).await {
                Ok(o) => Some(o.ok),
                Err(_) => None,
            }
        }
        _ => None,
    };
    let warning = match (&branch, branch_exists) {
        (Some(b), Some(true)) => format!("worktree is gone ({cwd}); branch {b} still exists"),
        (Some(b), Some(false)) => format!("worktree is gone ({cwd}); branch {b} no longer exists"),
        (Some(b), None) => format!("worktree is gone ({cwd}); branch was {b}"),
        (None, _) => format!("worktree is gone ({cwd})"),
    };
    MissingWorktree {
        missing: true,
        branch,
        branch_exists,
        warning: Some(warning),
    }
}

fn target_matches_workspace(target: &str, ws: &WorkspaceRecord) -> bool {
    let t = target.trim().trim_end_matches('/');
    ws.workspace_id == t
        || ws.cwd.trim_end_matches('/') == t
        || ws.name().eq_ignore_ascii_case(t)
        || ws
            .branch
            .as_deref()
            .is_some_and(|b| b.eq_ignore_ascii_case(t))
}

#[derive(Clone)]
struct Candidate {
    id: String,
    short_id: String,
    title: Option<String>,
    status: AgentStatus,
    queued: bool,
    archived_at: Option<String>,
    cwd: String,
    workspace_id: Option<String>,
    explicit_by_id: bool,
}

struct ShelfSelection {
    candidates: Vec<Candidate>,
    not_found: Vec<String>,
    ws_by_id: HashMap<String, WorkspaceRecord>,
    proj_root_by_id: HashMap<String, String>,
}

impl Manager {
    fn save_records_batch(&self, records: &[AgentRecord]) -> Result<(), ManagerError> {
        if records.is_empty() {
            return Ok(());
        }
        self.inner.store.with_db(|db| -> Result<(), ManagerError> {
            db.execute_batch("BEGIN IMMEDIATE")
                .map_err(crate::store::StoreError::from)?;
            let res = (|| -> Result<(), ManagerError> {
                let mut stmt = db
                    .prepare_cached(
                        "INSERT INTO agents (id, idempotency_key, created_at, record, guidelines_hash)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(id) DO UPDATE SET record = excluded.record,
                                                       guidelines_hash = excluded.guidelines_hash",
                    )
                    .map_err(crate::store::StoreError::from)?;
                for record in records {
                    let json =
                        serde_json::to_string(record).map_err(crate::store::StoreError::from)?;
                    stmt.execute(params![
                        record.id,
                        record.idempotency_key,
                        record.created_at,
                        json,
                        record.guidelines_hash
                    ])
                    .map_err(crate::store::StoreError::from)?;
                }
                Ok(())
            })();
            match res {
                Ok(()) => {
                    db.execute_batch("COMMIT")
                        .map_err(crate::store::StoreError::from)?;
                    Ok(())
                }
                Err(e) => {
                    let _ = db.execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        })
    }

    /// Resolve `req.targets` and filters in one pass over the agent map and workspaces.
    fn select_shelf_candidates(
        &self,
        req: &ShelfRequest,
        include_archived: bool,
    ) -> Result<ShelfSelection, ManagerError> {
        let has_targets = req.targets.iter().any(|t| !t.trim().is_empty());
        let has_filter = req.has_filter();
        if !has_targets && !has_filter {
            return Err(ManagerError::Invalid(
                "specify agent ids, run ids, or workspaces, or pass a filter (--lead, --repo, --ended, --older-than)".into(),
            ));
        }
        let cutoff = match req
            .older_than
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let dur = parse_older_than(raw).ok_or_else(|| {
                    ManagerError::Invalid(format!(
                        "invalid olderThan duration {raw:?}: use e.g. 2d, 12h, 30m, 90s, or 1w"
                    ))
                })?;
                Some(Utc::now() - dur)
            }
            None => None,
        };
        let want_lead = req
            .lead
            .as_deref()
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty());
        let want_repo = req
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // Snapshot workspace & project metadata once (without holding the agents lock).
        let mut ws_by_id: HashMap<String, WorkspaceRecord> = HashMap::new();
        let mut proj_name_by_id: HashMap<String, String> = HashMap::new();
        let mut proj_root_by_id: HashMap<String, String> = HashMap::new();
        for p in self.inner.workspaces.projects() {
            proj_name_by_id.insert(p.project_id.clone(), p.name().to_string());
            proj_root_by_id.insert(p.project_id.clone(), p.root_path.clone());
        }
        for w in self.inner.workspaces.list(true) {
            ws_by_id.insert(w.workspace_id.clone(), w);
        }

        let agents = self.lock();
        // Also load archived workspaces referenced by agents so repo/lead/branch checks still work.
        let missing_ws_ids: HashSet<String> = agents
            .values()
            .filter_map(|a| a.record.workspace_id.as_deref())
            .filter(|wid| !ws_by_id.contains_key(*wid))
            .map(str::to_string)
            .collect();
        drop(agents);
        for wid in missing_ws_ids {
            if let Some(w) = self.inner.workspaces.get(&wid) {
                ws_by_id.insert(wid, w);
            }
        }

        let agents = self.lock();
        let mut selected: HashMap<String, Candidate> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        let mut not_found: Vec<String> = Vec::new();

        let matches_filters = |a: &Agent| -> bool {
            let ws = a
                .record
                .workspace_id
                .as_deref()
                .and_then(|wid| ws_by_id.get(wid));
            if req.ended && !is_ended(a.k.status, is_queued(&a.record), a.pending.len()) {
                return false;
            }
            if let Some(ref cut) = cutoff {
                match agent_timestamp(&a.record) {
                    Some(ts) if ts <= *cut => {}
                    _ => return false,
                }
            }
            if let Some(ref lead) = want_lead {
                if !agent_leads(&a.record, ws).iter().any(|l| l == lead) {
                    return false;
                }
            }
            if let Some(ref repo) = want_repo {
                let pname = ws.and_then(|w| proj_name_by_id.get(&w.project_id).map(String::as_str));
                let proot = ws.and_then(|w| proj_root_by_id.get(&w.project_id).map(String::as_str));
                if !agent_repo_match(&a.record, ws, pname, proot, repo) {
                    return false;
                }
            }
            true
        };

        let mut push_cand = |a: &Agent, explicit_by_id: bool| {
            if let Some(existing) = selected.get_mut(&a.record.id) {
                existing.explicit_by_id |= explicit_by_id;
                return;
            }
            let id = a.record.id.clone();
            order.push(id.clone());
            selected.insert(
                id.clone(),
                Candidate {
                    id,
                    short_id: a.record.short_id(),
                    title: a.record.title.clone(),
                    status: a.k.status,
                    queued: is_queued(&a.record),
                    archived_at: a.record.archived_at.clone(),
                    cwd: a.record.cwd.clone(),
                    workspace_id: a.record.workspace_id.clone(),
                    explicit_by_id,
                },
            );
        };

        if has_targets {
            for raw in &req.targets {
                let t = raw.trim();
                if t.is_empty() {
                    continue;
                }
                // 1. Exact agent id or unique prefix.
                if let Some(a) = agents.get(t) {
                    if !has_filter || matches_filters(a) {
                        push_cand(a, true);
                    }
                    continue;
                }
                let prefix_matches: Vec<&Agent> = agents
                    .values()
                    .filter(|a| a.record.id.starts_with(t))
                    .collect();
                if prefix_matches.len() == 1 {
                    let a = prefix_matches[0];
                    if !has_filter || matches_filters(a) {
                        push_cand(a, true);
                    }
                    continue;
                } else if prefix_matches.len() > 1 {
                    return Err(ManagerError::Ambiguous(t.to_string()));
                }

                // 2. Run id (case-insensitive) or workspace id / name / branch / cwd.
                let t_up = t.to_ascii_uppercase();
                let t_cwd = t.trim_end_matches('/');
                let mut matched_any = false;
                for a in agents.values() {
                    let ws = a
                        .record
                        .workspace_id
                        .as_deref()
                        .and_then(|wid| ws_by_id.get(wid));
                    let run_hit =
                        agent_run_id(&a.record, ws).is_some_and(|r| r.eq_ignore_ascii_case(&t_up));
                    let ws_hit = ws.is_some_and(|w| target_matches_workspace(t, w))
                        || a.record.cwd.trim_end_matches('/') == t_cwd;
                    if run_hit || ws_hit {
                        matched_any = true;
                        if !has_filter || matches_filters(a) {
                            push_cand(a, false);
                        }
                    }
                }
                if !matched_any {
                    not_found.push(t.to_string());
                }
            }
        } else {
            // Pure filter selection over store (only include archived when asked, i.e. unarchive).
            for a in agents.values() {
                let is_arch = a.record.archived_at.is_some();
                if include_archived != is_arch {
                    continue;
                }
                if matches_filters(a) {
                    push_cand(a, false);
                }
            }
            // Deterministic order: newest first (matching `lagent ls`).
            order.sort_by(|x, y| {
                let ax = &agents[x];
                let ay = &agents[y];
                ay.record
                    .created_at
                    .cmp(&ax.record.created_at)
                    .then_with(|| ax.record.id.cmp(&ay.record.id))
            });
        }
        drop(agents);

        let candidates = order
            .into_iter()
            .filter_map(|id| selected.remove(&id))
            .collect();
        Ok(ShelfSelection {
            candidates,
            not_found,
            ws_by_id,
            proj_root_by_id,
        })
    }

    /// Archive many agents in one pass over the store (`POST /agents/archive`).
    pub async fn archive_many(
        &self,
        caller: &Caller,
        req: ShelfRequest,
    ) -> Result<ShelfReport, ManagerError> {
        let started = Instant::now();
        let ShelfSelection {
            candidates,
            not_found,
            ..
        } = self.select_shelf_candidates(&req, false)?;
        let live_sessions: HashSet<String> = self
            .pipeline()
            .claude_sessions()
            .into_iter()
            .filter(|s| s.ended_at_ms.is_none())
            .map(|s| s.agent_id)
            .collect();

        // Deduplicated worktree safety checks (only for candidates that could be blocked by it).
        let mut need_check: HashSet<String> = HashSet::new();
        for c in &candidates {
            let allow_override = c.explicit_by_id && req.force;
            if !allow_override
                && c.archived_at.is_none()
                && c.status != AgentStatus::Running
                && !c.queued
                && !live_sessions.contains(&c.id)
            {
                need_check.insert(c.cwd.clone());
            }
        }
        let mut wt_reasons: HashMap<String, Option<String>> = HashMap::new();
        for cwd in need_check {
            let reason = worktree_block_reason(Path::new(&cwd)).await;
            wt_reasons.insert(cwd, reason);
        }

        let mut to_archive: Vec<String> = Vec::new();
        let mut done: Vec<ShelfItem> = Vec::new();
        let mut skipped: Vec<SkippedItem> = Vec::new();
        let archived_at = now_iso();

        for c in &candidates {
            let skip = |reason: String, skipped: &mut Vec<SkippedItem>| {
                skipped.push(SkippedItem {
                    agent_id: c.id.clone(),
                    short_id: c.short_id.clone(),
                    title: c.title.clone(),
                    status: c.status.as_str().to_string(),
                    reason,
                });
            };
            if c.archived_at.is_some() {
                skip("already archived".into(), &mut skipped);
                continue;
            }
            if let Err(e) = self.may_touch(caller, &c.id) {
                skip(format!("not allowed: {e}"), &mut skipped);
                continue;
            }
            if live_sessions.contains(&c.id) {
                skip(
                    "live Claude session (wait until it ends before archiving)".into(),
                    &mut skipped,
                );
                continue;
            }
            let allow_override = c.explicit_by_id && req.force;
            if !allow_override {
                if c.status == AgentStatus::Running {
                    skip(
                        format!(
                            "running (stop it with `lagent stop {}`, or pass its id with --force)",
                            c.short_id
                        ),
                        &mut skipped,
                    );
                    continue;
                }
                if c.queued {
                    skip(
                        format!(
                            "queued (stop it with `lagent stop {}`, or pass its id with --force)",
                            c.short_id
                        ),
                        &mut skipped,
                    );
                    continue;
                }
                if let Some(Some(reason)) = wt_reasons.get(&c.cwd) {
                    skip(reason.clone(), &mut skipped);
                    continue;
                }
            }
            if req.dry_run {
                done.push(ShelfItem {
                    agent_id: c.id.clone(),
                    short_id: c.short_id.clone(),
                    title: c.title.clone(),
                    status: "would_archive".into(),
                    archived_at: None,
                    worktree_missing: None,
                    branch: None,
                    branch_exists: None,
                    warning: None,
                });
            } else {
                to_archive.push(c.id.clone());
            }
        }

        if !req.dry_run && !to_archive.is_empty() {
            let mut records: Vec<AgentRecord> = Vec::with_capacity(to_archive.len());
            let mut pending_rows: Vec<(String, Vec<lucina_agents::TimelineRow>)> = Vec::new();
            type PostEffect = (
                Vec<Effect>,
                Option<std::sync::Arc<dyn crate::provider::Session>>,
            );
            let mut post_effects: Vec<PostEffect> = Vec::new();
            let mut archived_ids: HashSet<String> = HashSet::new();

            // Single lock pass over all agents to archive (plus any unarchived children of them).
            {
                let mut agents = self.lock();
                let mut archived_set: HashSet<String> = HashSet::new();
                for id in &to_archive {
                    let (effects, session, record, owed_id, owed_rows, item) = {
                        let Some(agent) = agents.get_mut(id) else {
                            continue;
                        };
                        if agent.record.archived_at.is_some() {
                            continue;
                        }
                        let effects = match self.transition(agent, Event::Archive, None) {
                            Ok(ef) => ef,
                            Err(e) => {
                                skipped.push(SkippedItem {
                                    agent_id: agent.record.id.clone(),
                                    short_id: agent.record.short_id(),
                                    title: agent.record.title.clone(),
                                    status: agent.k.status.as_str().to_string(),
                                    reason: e.to_string(),
                                });
                                continue;
                            }
                        };
                        agent.record.archived_at = Some(archived_at.clone());
                        agent.active_turn = None;
                        let session = if effects.contains(&Effect::CloseRuntime) {
                            agent.session.take()
                        } else {
                            None
                        };
                        if session.is_some() {
                            self.cancel_running_subagents(agent);
                        }
                        let (owed_id, owed_rows, record) = self.take_pending(agent);
                        self.publish_state(agent);
                        let item = ShelfItem {
                            agent_id: agent.record.id.clone(),
                            short_id: agent.record.short_id(),
                            title: agent.record.title.clone(),
                            status: "archived".into(),
                            archived_at: Some(archived_at.clone()),
                            worktree_missing: None,
                            branch: None,
                            branch_exists: None,
                            warning: None,
                        };
                        (effects, session, record, owed_id, owed_rows, item)
                    };
                    if !owed_rows.is_empty() {
                        pending_rows.push((owed_id, owed_rows));
                    }
                    archived_set.insert(id.clone());
                    archived_ids.insert(id.clone());
                    records.push(record);
                    post_effects.push((effects, session));
                    done.push(item);
                }

                // Single O(N) pass to cascade-archive any unarchived children of the archived batch.
                if !archived_set.is_empty() {
                    let mut more: Vec<String> = Vec::new();
                    for a in agents.values() {
                        if a.record.archived_at.is_none()
                            && !archived_set.contains(&a.record.id)
                            && a.record
                                .labels
                                .get(PARENT_LABEL)
                                .is_some_and(|p| archived_set.contains(p))
                            && !live_sessions.contains(&a.record.id)
                        {
                            more.push(a.record.id.clone());
                        }
                    }
                    for child_id in more {
                        let Some(agent) = agents.get_mut(&child_id) else {
                            continue;
                        };
                        if let Ok(effects) = self.transition(agent, Event::Archive, None) {
                            agent.record.archived_at = Some(archived_at.clone());
                            agent.active_turn = None;
                            let session = if effects.contains(&Effect::CloseRuntime) {
                                agent.session.take()
                            } else {
                                None
                            };
                            if session.is_some() {
                                self.cancel_running_subagents(agent);
                            }
                            let (owed_id, owed_rows, record) = self.take_pending(agent);
                            self.publish_state(agent);
                            if !owed_rows.is_empty() {
                                pending_rows.push((owed_id, owed_rows));
                            }
                            archived_ids.insert(child_id.clone());
                            records.push(record);
                            post_effects.push((effects, session));
                        }
                    }
                }
            }

            // Persist all timeline tails and commit all records in one SQLite transaction.
            for (id, rows) in pending_rows {
                self.write_rows(&id, &rows);
            }
            self.save_records_batch(&records)?;

            // Finish runtime effects and kill terminals in one pass.
            for (effects, session) in post_effects {
                self.finish_effects(&effects, session).await;
            }
            if !archived_ids.is_empty() {
                let ids = archived_ids.clone();
                let n = self
                    .inner
                    .terminals
                    .kill_where(|t| t.agent_id.as_deref().is_some_and(|a| ids.contains(a)))
                    .await;
                if n > 0 {
                    tracing::info!(
                        terminals = n,
                        agents = archived_ids.len(),
                        "killed archived agents' terminals"
                    );
                }
                for id in &archived_ids {
                    self.dequeue(id);
                }
            }
            self.wake_queue();
            self.bump();
        }

        Ok(ShelfReport {
            action: "archive",
            dry_run: req.dry_run,
            matched: candidates.len(),
            done,
            skipped,
            not_found,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// Unarchive many agents in one pass over the store (`POST /agents/unarchive`).
    /// Keeps each agent's `created_at` so its place in the list is restored, and warns if its
    /// worktree directory is gone (naming the branch if still present).
    pub async fn unarchive_many(
        &self,
        caller: &Caller,
        req: ShelfRequest,
    ) -> Result<ShelfReport, ManagerError> {
        let started = Instant::now();
        let ShelfSelection {
            candidates,
            not_found,
            ws_by_id,
            proj_root_by_id,
        } = self.select_shelf_candidates(&req, true)?;

        let mut to_unarchive: Vec<Candidate> = Vec::new();
        let mut skipped: Vec<SkippedItem> = Vec::new();
        for c in &candidates {
            if c.archived_at.is_none() {
                skipped.push(SkippedItem {
                    agent_id: c.id.clone(),
                    short_id: c.short_id.clone(),
                    title: c.title.clone(),
                    status: c.status.as_str().to_string(),
                    reason: "not archived".into(),
                });
                continue;
            }
            if let Err(e) = self.may_touch(caller, &c.id) {
                skipped.push(SkippedItem {
                    agent_id: c.id.clone(),
                    short_id: c.short_id.clone(),
                    title: c.title.clone(),
                    status: c.status.as_str().to_string(),
                    reason: format!("not allowed: {e}"),
                });
                continue;
            }
            to_unarchive.push(c.clone());
        }

        // Deduplicated missing-worktree checks (run without holding the agents lock).
        let mut wt_cache: HashMap<(String, Option<String>), MissingWorktree> = HashMap::new();
        for c in &to_unarchive {
            let key = (c.cwd.clone(), c.workspace_id.clone());
            if let std::collections::hash_map::Entry::Vacant(entry) = wt_cache.entry(key) {
                let ws = c.workspace_id.as_deref().and_then(|wid| ws_by_id.get(wid));
                let proot = ws.and_then(|w| proj_root_by_id.get(&w.project_id).map(String::as_str));
                let info = check_missing_worktree(&c.cwd, ws, proot).await;
                entry.insert(info);
            }
        }

        let mut done: Vec<ShelfItem> = Vec::new();
        if req.dry_run {
            for c in &to_unarchive {
                let info = wt_cache
                    .get(&(c.cwd.clone(), c.workspace_id.clone()))
                    .cloned()
                    .unwrap_or_default();
                done.push(ShelfItem {
                    agent_id: c.id.clone(),
                    short_id: c.short_id.clone(),
                    title: c.title.clone(),
                    status: "would_unarchive".into(),
                    archived_at: None,
                    worktree_missing: info.missing.then_some(true),
                    branch: info.branch,
                    branch_exists: info.branch_exists,
                    warning: info.warning,
                });
            }
        } else if !to_unarchive.is_empty() {
            let mut records: Vec<AgentRecord> = Vec::with_capacity(to_unarchive.len());
            {
                let mut agents = self.lock();
                for c in &to_unarchive {
                    let Some(agent) = agents.get_mut(&c.id) else {
                        continue;
                    };
                    if let Err(e) = self.transition(agent, Event::Unarchive, None) {
                        skipped.push(SkippedItem {
                            agent_id: agent.record.id.clone(),
                            short_id: agent.record.short_id(),
                            title: agent.record.title.clone(),
                            status: agent.k.status.as_str().to_string(),
                            reason: e.to_string(),
                        });
                        continue;
                    }
                    // Keep `created_at` untouched so the agent returns to its place in the list.
                    agent.record.archived_at = None;
                    self.sync_record(agent);
                    self.publish_state(agent);
                    records.push(agent.record.clone());
                    let info = wt_cache
                        .get(&(c.cwd.clone(), c.workspace_id.clone()))
                        .cloned()
                        .unwrap_or_default();
                    done.push(ShelfItem {
                        agent_id: agent.record.id.clone(),
                        short_id: agent.record.short_id(),
                        title: agent.record.title.clone(),
                        status: agent.k.status.as_str().to_string(),
                        archived_at: None,
                        worktree_missing: info.missing.then_some(true),
                        branch: info.branch,
                        branch_exists: info.branch_exists,
                        warning: info.warning,
                    });
                }
            }
            self.save_records_batch(&records)?;
            self.bump();
        }

        Ok(ShelfReport {
            action: "unarchive",
            dry_run: req.dry_run,
            matched: candidates.len(),
            done,
            skipped,
            not_found,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_older_than_durations() {
        assert_eq!(parse_older_than("2d"), Some(Duration::days(2)));
        assert_eq!(parse_older_than("1w"), Some(Duration::days(7)));
        assert_eq!(parse_older_than("12h"), Some(Duration::hours(12)));
        assert_eq!(parse_older_than("30m"), Some(Duration::minutes(30)));
        assert_eq!(parse_older_than("45s"), Some(Duration::seconds(45)));
        assert_eq!(parse_older_than("250ms"), Some(Duration::milliseconds(250)));
        assert_eq!(parse_older_than("10"), Some(Duration::seconds(10)));
        assert_eq!(parse_older_than(""), None);
        assert_eq!(parse_older_than("0d"), None);
        assert_eq!(parse_older_than("-1d"), None);
        assert_eq!(parse_older_than("abc"), None);
    }

    #[test]
    fn ended_predicate_excludes_live_and_queued() {
        assert!(is_ended(AgentStatus::Idle, false, 0));
        assert!(is_ended(AgentStatus::Error, false, 0));
        assert!(is_ended(AgentStatus::Closed, false, 0));
        assert!(!is_ended(AgentStatus::Running, false, 0));
        assert!(!is_ended(AgentStatus::Initializing, false, 0));
        assert!(!is_ended(AgentStatus::Idle, true, 0));
        assert!(!is_ended(AgentStatus::Idle, false, 1));
    }
}
