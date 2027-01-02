//! One workspace per folder (TC-C107, AGENT-22):
//!
//! - Creating an agent with a cwd reuses the newest active workspace of that exact folder
//!   (compared after resolving links). A new local workspace is registered only when none
//!   exists; an archived workspace is never unarchived or reused silently.
//! - Concurrent creates for the same new folder serialize on a per-`(store, folder)` lock
//!   so only one workspace is registered.
//! - If a create is refused (or fails before a session starts), a workspace registered for
//!   that create is removed in the same step (if nothing else claimed it). Pre-existing
//!   workspaces are left untouched.
//! - `join_duplicate_workspaces` merges duplicate active entries for the same folder without
//!   calling `archive`, without touching files, branches or worktrees, and without changing
//!   any agent's state. Dry run is the default; applying backs up `agents.db` beside itself
//!   first via SQLite `VACUUM INTO`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{DateTime, Utc};
use lucina_agents::schedule::Target as ScheduleTarget;
use lucina_agents::workspace::WorkspaceRecord;
use serde::{Deserialize, Serialize};

use super::{Manager, ManagerError};
use crate::workspaces::{canonical_folder, CreateWorkspace};

type FolderLockMap = Mutex<HashMap<(PathBuf, PathBuf), Arc<tokio::sync::Mutex<()>>>>;

fn folder_lock(store_dir: &Path, canon_folder: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<FolderLockMap> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (
        canonical_folder(&store_dir.display().to_string()),
        canon_folder.to_path_buf(),
    );
    let mut guard = map.lock().unwrap_or_else(|p| p.into_inner());
    guard
        .entry(key)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn join_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Counts of what moved (or would move on dry run) into the kept workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovedCounts {
    pub agents: usize,
    pub tasks: usize,
    pub flaws: usize,
    pub jobs: usize,
    pub leases: usize,
    pub sessions: usize,
    pub links: usize,
    pub schedules: usize,
    pub device_refs: usize,
    /// Rows in append-only `ids.jsonl` whose `where_` or `workspace` literally matched a
    /// removed id (reported only; the hash-chained file is never rewritten).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub id_refs_seen: Vec<String>,
}

impl MovedCounts {
    pub fn total(&self) -> usize {
        self.agents
            + self.tasks
            + self.jobs
            + self.leases
            + self.sessions
            + self.links
            + self.schedules
            + self.device_refs
    }
}

/// One folder whose duplicate active entries were joined (or would be joined).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinedGroup {
    pub folder: String,
    pub kept: String,
    pub kept_reason: String,
    pub removed: Vec<String>,
    pub moved: MovedCounts,
}

/// One folder with multiple active entries that was left alone because entries differ in
/// more than age (or cannot be merged safely).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedGroup {
    pub folder: String,
    pub workspaces: Vec<String>,
    pub reasons: Vec<String>,
}

/// Response of `POST /workspaces/join-duplicates` and `lagent workspace join-duplicates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinReport {
    pub dry_run: bool,
    /// Path of the SQLite backup made before applying (`None` on dry run or when nothing changed).
    pub backup: Option<String>,
    pub joined: Vec<JoinedGroup>,
    pub skipped: Vec<SkippedGroup>,
}

fn created_key(w: &WorkspaceRecord) -> (Option<DateTime<Utc>>, &str, &str) {
    let ts = DateTime::parse_from_rfc3339(&w.created_at)
        .ok()
        .map(|dt| dt.with_timezone(&Utc));
    (ts, w.created_at.as_str(), w.workspace_id.as_str())
}

fn norm_title(w: &WorkspaceRecord) -> Option<&str> {
    w.title.as_deref().map(str::trim).filter(|t| !t.is_empty())
}

/// Reasons a group of active entries for the same canonical folder cannot be joined cleanly.
/// Entries that differ in more than age (branch, distinct human titles, kind, project,
/// base ref/sha, main repo root, owned flag, untrusted source, background flag, pin state,
/// labels) are reported and left alone.
fn diff_reasons(entries: &[WorkspaceRecord]) -> Vec<String> {
    let mut reasons = Vec::new();
    let first = &entries[0];

    let kinds: BTreeSet<String> = entries.iter().map(|w| format!("{:?}", w.kind)).collect();
    if kinds.len() > 1 {
        reasons.push(format!(
            "different kinds: {}",
            kinds.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }

    let branches: BTreeSet<String> = entries
        .iter()
        .map(|w| w.branch.as_deref().unwrap_or("(none)").to_string())
        .collect();
    if branches.len() > 1 {
        reasons.push(format!(
            "different branches: {}",
            branches.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }

    let titles: BTreeSet<&str> = entries.iter().filter_map(norm_title).collect();
    if titles.len() > 1 {
        reasons.push(format!(
            "different titles: {}",
            titles.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }

    let projects: BTreeSet<&str> = entries.iter().map(|w| w.project_id.as_str()).collect();
    if projects.len() > 1 {
        reasons.push(format!(
            "different projects: {}",
            projects.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }

    if entries.iter().any(|w| w.base_ref != first.base_ref) {
        reasons.push("different base refs".into());
    }

    if entries.iter().any(|w| w.base_sha != first.base_sha) {
        reasons.push("different base commits".into());
    }

    let roots: BTreeSet<Option<PathBuf>> = entries
        .iter()
        .map(|w| w.main_repo_root.as_deref().map(canonical_folder))
        .collect();
    if roots.len() > 1 {
        reasons.push("different main repo roots".into());
    }

    if entries
        .iter()
        .any(|w| w.owned_worktree != first.owned_worktree)
    {
        reasons.push("different ownedWorktree flags".into());
    }

    if entries
        .iter()
        .any(|w| w.untrusted_source != first.untrusted_source)
    {
        reasons.push("different untrustedSource metadata".into());
    }

    if entries.iter().any(|w| w.background != first.background) {
        reasons.push("different background flags".into());
    }

    if entries
        .iter()
        .any(|w| w.pinned_at.is_some() != first.pinned_at.is_some())
    {
        reasons.push("different pinned state".into());
    }

    let labels: BTreeSet<Vec<&str>> = entries
        .iter()
        .map(|w| {
            let mut l: Vec<&str> = w.labels.iter().map(String::as_str).collect();
            l.sort_unstable();
            l
        })
        .collect();
    if labels.len() > 1 {
        reasons.push("different labels".into());
    }

    reasons
}

/// From entries already sorted oldest-first, pick the oldest that owns an agent, a task or a
/// title given by a person; otherwise pick the oldest.
fn pick_keeper<'a>(
    entries: &'a [WorkspaceRecord],
    agent_owners: &HashSet<String>,
    task_owners: &HashSet<String>,
) -> (&'a WorkspaceRecord, String) {
    for w in entries {
        let mut why = Vec::new();
        if agent_owners.contains(&w.workspace_id) {
            why.push("owns agent");
        }
        if task_owners.contains(&w.workspace_id) {
            why.push("owns task");
        }
        if norm_title(w).is_some() {
            why.push("has title");
        }
        if !why.is_empty() {
            return (w, why.join(", "));
        }
    }
    (&entries[0], "oldest".into())
}

/// Replace `dup_id` keys in `list` with their mapped `keep_id`, deduplicating while keeping the
/// last occurrence (a session's last entry is the active/shown workspace).
fn remap_session_workspaces(list: &mut Vec<String>, map: &HashMap<String, String>) -> bool {
    let mut changed = false;
    let mapped: Vec<String> = list
        .iter()
        .map(|id| match map.get(id) {
            Some(new) => {
                changed = true;
                new.clone()
            }
            None => id.clone(),
        })
        .collect();
    if !changed {
        return false;
    }
    let mut seen = HashSet::new();
    let mut deduped = Vec::with_capacity(mapped.len());
    for id in mapped.into_iter().rev() {
        if seen.insert(id.clone()) {
            deduped.push(id);
        }
    }
    deduped.reverse();
    *list = deduped;
    true
}

impl Manager {
    /// An agent's workspace id only when a caller gave it (or the record predates
    /// `workspace_assigned`). A workspace assigned by `ensure_workspace_for_cwd` confers no
    /// permission, scope, or limit (TC-C107).
    pub fn given_workspace_id(&self, agent_id: &str) -> Option<String> {
        self.lock()
            .get(agent_id)
            .and_then(|a| a.record.given_workspace_id().map(str::to_string))
    }

    /// Whether `token` owns an agent whose *explicitly given* workspace is `workspace_id`
    /// (TC-C107).
    pub fn mcp_token_has_given_workspace(&self, token: &str, workspace_id: &str) -> bool {
        self.lock().values().any(|a| {
            a.record.given_workspace_id() == Some(workspace_id)
                && a.record
                    .labels
                    .get(super::MCP_TOKEN_LABEL)
                    .map(String::as_str)
                    == Some(token)
        })
    }

    /// Ensure an active workspace exists for `cwd` (exact match after resolving links),
    /// serializing concurrent creates for the same `(store, folder)`.
    ///
    /// Returns `(workspace_id, created_now_id, workspace_assigned)`.
    /// - When `explicit_run` is true (e.g., `lagent run --cwd DIR` without `--workspace`), the
    ///   workspace is treated as given (`workspace_assigned = false`), matching pre-TC-C107 CLI
    ///   behavior while still reusing existing entries, serializing races, and rolling back on
    ///   refusal.
    /// - When `explicit_run` is false (`POST /agents` with no `workspaceId`), reusing a
    ///   pre-existing explicit workspace matches pre-TC-C107 `find_by_cwd` (`false`); creating or
    ///   reusing an `auto_created` workspace sets `workspace_assigned = true` so it gives no
    ///   right the agent did not have before.
    /// - When `cwd` is not an existing local directory and no active workspace matches, returns
    ///   `(None, None, false)`.
    pub(super) async fn ensure_workspace_for_cwd(
        &self,
        cwd: &str,
        explicit_run: bool,
    ) -> Result<(Option<String>, Option<String>, bool), ManagerError> {
        let canon = canonical_folder(cwd);
        let lock = folder_lock(self.inner.store.dir(), &canon);
        let _guard = lock.lock().await;
        if let Some(w) = self.inner.workspaces.find_by_cwd(cwd) {
            let assigned = !explicit_run && w.auto_created;
            return Ok((Some(w.workspace_id), None, assigned));
        }
        if !Path::new(cwd).is_dir() {
            return Ok((None, None, false));
        }
        let (w, _) = self
            .inner
            .workspaces
            .create(CreateWorkspace {
                isolation: "local".into(),
                path: Some(canon.display().to_string()),
                ..Default::default()
            })
            .await?;
        let id = w.workspace_id;
        if !explicit_run {
            self.inner.workspaces.mark_auto_created(&id)?;
        }
        Ok((Some(id.clone()), Some(id), !explicit_run))
    }

    /// Take back a workspace that was registered for a create that was then refused or failed
    /// before a session started. A pre-existing workspace (`created_id == None`) is left as it
    /// was, and a newly created one that another agent/task/session/etc. already references is
    /// also left in place.
    pub(super) async fn rollback_new_workspace(
        &self,
        created_id: Option<&str>,
        agent_id: Option<&str>,
    ) {
        let Some(wid) = created_id else {
            return;
        };
        let Some(w) = self.inner.workspaces.get(wid) else {
            return;
        };
        let canon = canonical_folder(&w.cwd);
        let lock = folder_lock(self.inner.store.dir(), &canon);
        let _guard = lock.lock().await;

        let used_by_other_agent = self.lock().values().any(|a| {
            let is_this = agent_id.is_some_and(|aid| a.record.id == aid);
            if is_this {
                // Keep the workspace if this agent already holds a live provider session.
                a.session.is_some()
            } else {
                a.record.workspace_id.as_deref() == Some(wid)
            }
        });
        if used_by_other_agent {
            return;
        }
        if self.workspace_referenced_elsewhere(wid) {
            return;
        }
        let updated_agent = if let Some(aid) = agent_id {
            let mut agents = self.lock();
            agents.get_mut(aid).and_then(|a| {
                if a.record.workspace_id.as_deref() == Some(wid) && a.session.is_none() {
                    a.record.workspace_id = None;
                    a.record.workspace_assigned = false;
                    Some(a.record.clone())
                } else {
                    None
                }
            })
        } else {
            None
        };
        if let Some(rec) = updated_agent {
            if let Err(e) = self.inner.store.save(&rec) {
                tracing::warn!(agent = %rec.id, error = %e, "rollback: failed to clear workspaceId on refused agent");
            }
        }
        if let Err(e) = self.inner.workspaces.remove_record(wid) {
            tracing::warn!(workspace = %wid, error = %e, "rollback: failed to remove workspace record");
        }
    }

    fn workspace_referenced_elsewhere(&self, wid: &str) -> bool {
        if self.pipeline().task(wid).is_some() {
            return true;
        }
        if self
            .pipeline()
            .all_jobs()
            .iter()
            .any(|j| j.workspace_id.as_deref() == Some(wid))
        {
            return true;
        }
        if self
            .pipeline()
            .leases()
            .iter()
            .any(|l| l.workspace_id.as_deref() == Some(wid))
        {
            return true;
        }
        if self
            .pipeline()
            .claude_sessions()
            .iter()
            .any(|s| s.workspaces.iter().any(|x| x == wid))
        {
            return true;
        }
        if self
            .inner
            .workspaces
            .all_records()
            .iter()
            .any(|w| w.parent_workspace_id.as_deref() == Some(wid))
        {
            return true;
        }
        if self.inner.terminals.running_in_workspace(wid) {
            return true;
        }
        let mut single = HashSet::new();
        single.insert(wid.to_string());
        if self.inner.devices.count_workspace_refs(&single) > 0 {
            return true;
        }
        self.schedules().iter().any(|s| {
            let target_hit = matches!(
                &s.target,
                ScheduleTarget::NewAgent { config }
                    if config.workspace_id.as_deref() == Some(wid)
            );
            target_hit
                || s.runs
                    .iter()
                    .any(|r| r.workspace_id.as_deref() == Some(wid))
        })
    }

    /// Join duplicate active workspace entries that share the same canonical folder.
    /// Dry run by default (`apply == false`); when `apply == true` and at least one group
    /// will be changed, backs up `agents.db` beside itself via `VACUUM INTO` first.
    /// Never calls `archive`, touches no file, branch or worktree, and changes no agent state.
    pub async fn join_duplicate_workspaces(&self, apply: bool) -> Result<JoinReport, ManagerError> {
        let _jguard = join_lock().lock().await;

        let all_ws = self.inner.workspaces.all_records();
        let mut groups: BTreeMap<PathBuf, Vec<WorkspaceRecord>> = BTreeMap::new();
        for w in all_ws.iter().filter(|w| w.archived_at.is_none()) {
            groups
                .entry(canonical_folder(&w.cwd))
                .or_default()
                .push(w.clone());
        }

        let agent_records: Vec<(String, Option<String>)> = self
            .lock()
            .values()
            .map(|a| (a.record.id.clone(), a.record.workspace_id.clone()))
            .collect();
        let agent_owners: HashSet<String> = agent_records
            .iter()
            .filter_map(|(_, wid)| wid.clone())
            .collect();
        let tasks = self.pipeline().tasks();
        let task_owners: HashSet<String> = tasks.iter().map(|t| t.workspace_id.clone()).collect();
        let jobs = self.pipeline().all_jobs();
        let leases = self.pipeline().leases();
        let sessions = self.pipeline().claude_sessions();
        let schedules = self.schedules();

        let mut joined = Vec::new();
        let mut skipped = Vec::new();
        let mut plan_locks: Vec<PathBuf> = Vec::new();
        let mut move_map: HashMap<String, String> = HashMap::new();

        for (folder, mut entries) in groups {
            if entries.len() <= 1 {
                continue;
            }
            entries.sort_by(|a, b| created_key(a).cmp(&created_key(b)));
            let mut reasons = diff_reasons(&entries);
            let group_tasks: Vec<&crate::pipeline::Task> = tasks
                .iter()
                .filter(|t| entries.iter().any(|w| w.workspace_id == t.workspace_id))
                .collect();
            if group_tasks.len() > 1 {
                let ids: Vec<&str> = group_tasks
                    .iter()
                    .map(|t| t.workspace_id.as_str())
                    .collect();
                reasons.push(format!("multiple pipeline tasks: {}", ids.join(", ")));
            }
            if !reasons.is_empty() {
                skipped.push(SkippedGroup {
                    folder: folder.display().to_string(),
                    workspaces: entries.into_iter().map(|w| w.workspace_id).collect(),
                    reasons,
                });
                continue;
            }

            let (keeper, kept_reason) = pick_keeper(&entries, &agent_owners, &task_owners);
            let keep_id = keeper.workspace_id.clone();
            let removed: Vec<String> = entries
                .iter()
                .filter(|w| w.workspace_id != keep_id)
                .map(|w| w.workspace_id.clone())
                .collect();
            let running: Vec<&str> = removed
                .iter()
                .map(String::as_str)
                .filter(|id| self.inner.terminals.running_in_workspace(id))
                .collect();
            if !running.is_empty() {
                skipped.push(SkippedGroup {
                    folder: folder.display().to_string(),
                    workspaces: entries.into_iter().map(|w| w.workspace_id).collect(),
                    reasons: vec![format!(
                        "running terminal or script on {}",
                        running.join(", ")
                    )],
                });
                continue;
            }

            let removed_set: HashSet<String> = removed.iter().cloned().collect();
            let agents_count = agent_records
                .iter()
                .filter(|(_, wid)| wid.as_deref().is_some_and(|id| removed_set.contains(id)))
                .count();
            let moved_tasks: Vec<&&crate::pipeline::Task> = group_tasks
                .iter()
                .filter(|t| removed_set.contains(&t.workspace_id))
                .collect();
            let tasks_count = moved_tasks.len();
            let flaws_count = moved_tasks.iter().filter(|t| t.flaw.is_some()).count();
            let jobs_count = jobs
                .iter()
                .filter(|j| {
                    j.workspace_id
                        .as_deref()
                        .is_some_and(|id| removed_set.contains(id))
                })
                .count();
            let leases_count = leases
                .iter()
                .filter(|l| {
                    l.workspace_id
                        .as_deref()
                        .is_some_and(|id| removed_set.contains(id))
                })
                .count();
            let sessions_count = sessions
                .iter()
                .filter(|s| s.workspaces.iter().any(|id| removed_set.contains(id)))
                .count();
            let links_count = all_ws
                .iter()
                .filter(|w| {
                    w.parent_workspace_id
                        .as_deref()
                        .is_some_and(|id| removed_set.contains(id))
                })
                .count();
            let mut schedules_count = 0usize;
            for s in &schedules {
                if let ScheduleTarget::NewAgent { config } = &s.target {
                    if config
                        .workspace_id
                        .as_deref()
                        .is_some_and(|id| removed_set.contains(id))
                    {
                        schedules_count += 1;
                    }
                }
                schedules_count += s
                    .runs
                    .iter()
                    .filter(|r| {
                        r.workspace_id
                            .as_deref()
                            .is_some_and(|id| removed_set.contains(id))
                    })
                    .count();
            }
            let device_refs_count = self.inner.devices.count_workspace_refs(&removed_set);
            let id_refs_seen = self.inner.ids.find_workspace_refs(&removed_set);

            for id in &removed {
                move_map.insert(id.clone(), keep_id.clone());
            }
            plan_locks.push(folder.clone());
            joined.push(JoinedGroup {
                folder: folder.display().to_string(),
                kept: keep_id,
                kept_reason,
                removed,
                moved: MovedCounts {
                    agents: agents_count,
                    tasks: tasks_count,
                    flaws: flaws_count,
                    jobs: jobs_count,
                    leases: leases_count,
                    sessions: sessions_count,
                    links: links_count,
                    schedules: schedules_count,
                    device_refs: device_refs_count,
                    id_refs_seen,
                },
            });
        }

        if !apply || joined.is_empty() {
            return Ok(JoinReport {
                dry_run: !apply,
                backup: None,
                joined,
                skipped,
            });
        }

        // Hold per-folder locks while moving references and removing duplicate rows so a
        // concurrent create cannot pick an id that is being removed.
        plan_locks.sort();
        plan_locks.dedup();
        let lock_arcs: Vec<Arc<tokio::sync::Mutex<()>>> = plan_locks
            .iter()
            .map(|f| folder_lock(self.inner.store.dir(), f))
            .collect();
        let mut _folder_guards = Vec::with_capacity(lock_arcs.len());
        for arc in &lock_arcs {
            _folder_guards.push(arc.lock().await);
        }

        // Copy the store beside itself before mutating anything.
        let backup_path = self.inner.store.backup_beside("join-duplicates")?;

        // 1. Move agents (workspace_id only; never change status, turn or session).
        let agents_to_save: Vec<lucina_agents::AgentRecord> = {
            let mut agents = self.lock();
            let mut dirty = Vec::new();
            for a in agents.values_mut() {
                if let Some(old) = a.record.workspace_id.as_deref() {
                    if let Some(new) = move_map.get(old) {
                        a.record.workspace_id = Some(new.clone());
                        dirty.push(a.record.clone());
                    }
                }
            }
            dirty
        };
        for rec in &agents_to_save {
            self.inner.store.save(rec)?;
        }

        // 2. Move pipeline tasks (including their `flaw` and `flaw_target` fields).
        for mut task in self.pipeline().tasks() {
            if let Some(new_id) = move_map.get(&task.workspace_id).cloned() {
                let old_id = task.workspace_id;
                task.workspace_id = new_id;
                self.pipeline().save_task(&task)?;
                self.pipeline().delete_task(&old_id)?;
            }
        }

        // 3. Move pipeline jobs.
        for mut job in self.pipeline().all_jobs() {
            if let Some(old) = job.workspace_id.as_deref() {
                if let Some(new_id) = move_map.get(old) {
                    job.workspace_id = Some(new_id.clone());
                    self.pipeline().save_job(&job)?;
                }
            }
        }

        // 4. Move device leases.
        for mut lease in self.pipeline().leases() {
            if let Some(old) = lease.workspace_id.as_deref() {
                if let Some(new_id) = move_map.get(old) {
                    lease.workspace_id = Some(new_id.clone());
                    self.pipeline().save_lease(&lease)?;
                }
            }
        }

        // 5. Move Claude session workspace lists (deduplicating, preserving latest position).
        for mut session in self.pipeline().claude_sessions() {
            if remap_session_workspaces(&mut session.workspaces, &move_map) {
                self.pipeline().save_claude_session(&session)?;
            }
        }

        // 6. Move `parent_workspace_id` links on all workspaces (active and archived).
        for w in self.inner.workspaces.all_records() {
            if let Some(old) = w.parent_workspace_id.as_deref() {
                if let Some(new_id) = move_map.get(old) {
                    let next = if &w.workspace_id == new_id {
                        None
                    } else {
                        Some(new_id.clone())
                    };
                    self.inner
                        .workspaces
                        .set_parent_link(&w.workspace_id, next)?;
                }
            }
        }

        // 7. Move schedule config and run references.
        self.rewrite_schedule_workspace_ids(&move_map)?;

        // 8. Move device state references (`state.json`).
        if let Err(e) = self.inner.devices.rewrite_workspace_ids(&move_map) {
            return Err(ManagerError::Invalid(format!(
                "failed to rewrite device workspace refs: {e}"
            )));
        }

        // 9. Remove the now-empty duplicate workspace rows (never calls archive).
        let mut removed_ids: Vec<String> = move_map.keys().cloned().collect();
        removed_ids.sort();
        for old_id in &removed_ids {
            self.inner.workspaces.remove_record(old_id)?;
        }

        self.bump();
        Ok(JoinReport {
            dry_run: false,
            backup: Some(backup_path.display().to_string()),
            joined,
            skipped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucina_agents::workspace::WorkspaceKind;

    fn ws(id: &str, cwd: &str, created_at: &str) -> WorkspaceRecord {
        WorkspaceRecord {
            workspace_id: id.into(),
            project_id: "prj_1".into(),
            cwd: cwd.into(),
            kind: WorkspaceKind::Directory,
            display_name: "dir".into(),
            title: None,
            branch: None,
            base_ref: None,
            base_sha: None,
            main_repo_root: None,
            owned_worktree: false,
            created_at: created_at.into(),
            updated_at: created_at.into(),
            archived_at: None,
            pinned_at: None,
            labels: Vec::new(),
            untrusted_source: None,
            background: false,
            setup: None,
            port: None,
            auto_name: None,
            removed_reason: None,
            parent_workspace_id: None,
            auto_created: false,
        }
    }

    #[test]
    fn pick_keeper_prefers_oldest_with_agent_task_or_title_else_oldest() {
        let a = ws("wks_a", "/work-trees/x", "2026-01-01T00:00:00.000Z");
        let b = ws("wks_b", "/work-trees/x", "2026-01-02T00:00:00.000Z");
        let mut c = ws("wks_c", "/work-trees/x", "2026-01-03T00:00:00.000Z");
        c.title = Some("Named".into());
        let entries = vec![a.clone(), b.clone(), c.clone()];

        let empty = HashSet::new();
        let (k, why) = pick_keeper(&entries, &empty, &empty);
        assert_eq!(k.workspace_id, "wks_c");
        assert_eq!(why, "has title");

        let agents: HashSet<String> = ["wks_b".to_string()].into_iter().collect();
        let (k, why) = pick_keeper(&entries, &agents, &empty);
        assert_eq!(k.workspace_id, "wks_b");
        assert_eq!(why, "owns agent");

        let untitled = vec![a, b];
        let (k, why) = pick_keeper(&untitled, &empty, &empty);
        assert_eq!(k.workspace_id, "wks_a");
        assert_eq!(why, "oldest");
    }

    #[test]
    fn diff_reasons_catches_branch_and_distinct_titles() {
        let mut a = ws("wks_a", "/work-trees/x", "2026-01-01T00:00:00.000Z");
        let mut b = ws("wks_b", "/work-trees/x", "2026-01-02T00:00:00.000Z");
        assert!(diff_reasons(&[a.clone(), b.clone()]).is_empty());

        a.title = Some("Only one title".into());
        assert!(diff_reasons(&[a.clone(), b.clone()]).is_empty());

        b.title = Some("Another title".into());
        let r = diff_reasons(&[a.clone(), b.clone()]);
        assert!(r.iter().any(|s| s.contains("different titles")), "{r:?}");

        b.title = None;
        a.branch = Some("main".into());
        b.branch = Some("feat".into());
        let r = diff_reasons(&[a, b]);
        assert!(r.iter().any(|s| s.contains("different branches")), "{r:?}");
    }

    #[test]
    fn session_remap_dedups_keeping_last_occurrence() {
        let mut list = vec!["wks_keep".into(), "wks_other".into(), "wks_dup".into()];
        let map: HashMap<String, String> = [("wks_dup".into(), "wks_keep".into())]
            .into_iter()
            .collect();
        assert!(remap_session_workspaces(&mut list, &map));
        assert_eq!(list, vec!["wks_other", "wks_keep"]);
    }
}
