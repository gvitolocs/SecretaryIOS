//! Projects, workspaces, diffs, files and checkout operations.
//!
//! | Method | Path | Body / query | Returns |
//! |---|---|---|---|
//! | GET/POST | `/projects` | `{path}` | `{projects}` / project |
//! | POST | `/projects/organize` | `{dryRun}` | `{updated: [{projectId, name, parentProjectId, parentName, via}], skipped}` (owner) |
//! | PATCH/DELETE | `/projects/{id}` | `{name, parentProjectId}` (null resets / unnests) | project / `{projectId, removedWorkspaceIds}` |
//! | POST | `/projects/{id}/move` | `{path, name}` | `{project, moved, skipped}` (the checkout moved on disk) |
//! | GET/POST | `/workspaces` | `?background=true` / create request | `{workspaces}` / `{workspace, setupSkippedReason}` |
//! | GET/PATCH | `/workspaces/{id}` | `{title, pinned, parentWorkspaceId}` | workspace |
//! | POST | `/workspaces/{id}/labels` | `{label, assigned}` | workspace |
//! | POST | `/workspaces/{id}/archive` | | `{workspaceId, archivedAt}` |
//! | POST | `/workspaces/{id}/setup` | | `{workspaceId, status}` |
//! | POST | `/workspaces/sweep` | | `{removed: [{workspaceId, reason}]}` |
//! | GET | `/workspaces/{id}/diff` | `?mode=uncommitted\|base\|all&baseRef=&ignoreWhitespace=` | `{cwd, files, diffTooLarge, error}` |
//! | GET | `/workspaces/{id}/status` | | checkout status |
//! | GET | `/workspaces/{id}/files` | `?path=` | `{path, entries}` (owner, or the agent of that workspace) |
//! | GET/PUT | `/workspaces/{id}/file` | `?path=&maxBytes=&acceptBinary=` / `{path, content, expectedRevision}` | file (read: owner or own agent; write: owner) |
//! | POST | `/workspaces/{id}/download-token` | `{path}` | `{token, url}` (owner) |
//! | GET | `/files/download` | `?token=` | the file (one use, 60 s) |
//! | POST | `/workspaces/{id}/commit` | `{message, addAll}` | `{sha}` |
//! | POST | `/workspaces/{id}/push` | | `{branch}` |
//! | GET/POST | `/workspaces/{id}/pr` | `{title, body, baseRef}` | PR status / `{url}` |
//! | POST | `/clone` | `{repo, dir, protocol}` | `{repo, checkoutPath, project}` |
//!
//! Pushing, opening a PR, allowing an untrusted workspace's scripts, archiving,
//! deleting a project and organizing the project tree need the owner (not an MCP token
//! or an agent's process). So do writing a file and making a download token: a run can
//! read its own workspace's files, never write one, and never read another's.

use std::collections::HashSet;
use std::path::PathBuf;

use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use lucina_agents::permission_gate::Origin;
use lucina_agents::workspace::WorkspaceRecord;
use lucina_agents::worktree_guard::Trigger;
use serde::Deserialize;
use serde_json::{json, Value};

use super::pipeline::allow_mcp;
use super::{to_json, ApiError, ApiResult};
use crate::manager::{Manager, ManagerError};
use crate::peer::{origin, Peer};
use crate::workspaces::{checkout, files, icons, CreateWorkspace, WsError};

pub fn routes() -> Router<Manager> {
    Router::new()
        .route("/projects", get(projects).post(create_project))
        .route("/projects/init", post(init_project))
        .route("/projects/organize", post(organize))
        .route(
            "/projects/{id}",
            axum::routing::patch(rename_project).delete(delete_project),
        )
        .route("/projects/{id}/move", post(move_project))
        .route(
            "/projects/{id}/memory",
            get(project_memory).post(remember_project),
        )
        .route("/projects/{id}/icon", get(project_icon))
        .route("/workspaces", get(list).post(create))
        .route("/workspaces/sweep", post(sweep))
        .route("/workspaces/join-duplicates", post(join_duplicates))
        .route("/workspaces/{id}", get(inspect).patch(update))
        .route("/workspaces/{id}/labels", post(label))
        .route("/workspaces/{id}/archive", post(archive))
        .route("/workspaces/{id}/setup", post(setup))
        .route("/workspaces/{id}/diff", get(diff))
        .route("/workspaces/{id}/status", get(status))
        .route("/workspaces/{id}/files", get(list_files))
        .route("/workspaces/{id}/file", get(read_file).put(write_file))
        .route("/workspaces/{id}/download-token", post(download_token))
        .route("/files/download", get(download))
        .route("/workspaces/{id}/commit", post(commit))
        .route("/workspaces/{id}/push", post(push))
        .route("/workspaces/{id}/pr", get(pr_status).post(pr_create))
        .route("/clone", post(clone))
}

fn bad(code: &str, message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, code.into(), message.into())
}

/// Who the owner is himself: `lagent` on the daemon's host, or his signed-in device. Everyone else —
/// an agent, an MCP token, a service, a caller agentd cannot place — is somebody working for him.
fn is_owner(o: &Origin) -> bool {
    matches!(o, Origin::Local | Origin::OwnerDevice)
}

fn owner_only(m: &Manager, peer: &Peer, headers: &HeaderMap, what: &str) -> Result<(), ApiError> {
    if is_owner(&origin(peer, headers, &m.provider_pids())) {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::FORBIDDEN,
            "OWNER_ONLY".into(),
            format!("Only the owner can {what}"),
        ))
    }
}

/// The largest read `/workspaces/{id}/file` ever returns, whatever the caller asks for.
const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;

/// What one read is capped to: a caller may ask for less, never for more, and asking for nothing is
/// the reader's own default.
fn read_cap(asked: Option<u64>) -> Option<u64> {
    asked.map(|b| b.min(MAX_READ_BYTES))
}

fn files_forbidden(id: &str) -> ApiError {
    ApiError(
        StatusCode::FORBIDDEN,
        "OWNER_ONLY".into(),
        format!("Only the owner, or an agent working in workspace {id}, can read its files"),
    )
}

/// Whose request opens a workspace's files, once the agent behind it has been looked up
/// (`agent_in_this_workspace` is what the manager says about the calling agent; nobody else has one).
/// The files of a checkout are the owner's, and a run only ever needs its own tree.
fn origin_may_read_files(o: &Origin, agent_in_this_workspace: bool) -> bool {
    is_owner(o) || matches!(o, Origin::Agent) && agent_in_this_workspace
}

/// Who may see a workspace's files: the owner, or an agent whose *own* workspace this is.
/// An MCP token, a service, a TCP caller and another workspace's agent are refused: the
/// files of a checkout are the owner's, and a run only ever needs its own tree.
fn may_read_files(
    m: &Manager,
    peer: &Peer,
    headers: &HeaderMap,
    w: &WorkspaceRecord,
) -> Result<(), ApiError> {
    let o = origin(peer, headers, &m.provider_pids());
    // Only an agent's own workspace counts; a caller agentd cannot place refuses with the rest.
    let own = o == Origin::Agent
        && m.calling_agent(peer.pid)
            .and_then(|agent| m.snapshot(&agent).ok())
            .and_then(|s| s.workspace_id)
            .is_some_and(|id| id == w.workspace_id);
    if origin_may_read_files(&o, own) {
        Ok(())
    } else {
        Err(files_forbidden(&w.workspace_id))
    }
}

/// A workspace as clients see it: the record plus its name, project and isolation.
pub fn view(m: &Manager, w: &WorkspaceRecord) -> Value {
    let mut v = serde_json::to_value(w).unwrap_or(Value::Null);
    v["name"] = json!(w.name());
    v["projectDisplayName"] = json!(m.workspaces().project_name(w));
    v["isolation"] = json!(
        if w.kind == lucina_agents::workspace::WorkspaceKind::Worktree {
            "worktree"
        } else {
            "local"
        }
    );
    // Whether the checkout is still on disk: a workspace whose cwd is gone is a ghost (LA-C156).
    v["cwdExists"] = json!(std::path::Path::new(&w.cwd).is_dir());
    v["parentWorkspaceId"] = json!(w.parent_workspace_id);
    v
}

fn workspace(m: &Manager, id: &str) -> Result<WorkspaceRecord, ApiError> {
    m.workspaces()
        .get(id)
        .filter(|w| w.archived_at.is_none())
        .ok_or_else(|| {
            ManagerError::from(WsError::NotFound(format!("Workspace not found: {id}"))).into()
        })
}

fn project_view(p: &lucina_agents::workspace::ProjectRecord) -> Value {
    let mut v = serde_json::to_value(p).unwrap_or(Value::Null);
    v["name"] = json!(p.name());
    v["parentProjectId"] = json!(p.parent_project_id);
    v
}

async fn projects(State(m): State<Manager>) -> ApiResult {
    let projects = m.workspaces().projects();
    // Which projects carry a real icon, so a client skips a 404 round trip (TC-C036). The scan stats
    // a bounded set of paths per root: collect each root once, stat them all in a single blocking
    // job, and never on the async runtime.
    let mut roots: Vec<PathBuf> = projects
        .iter()
        .map(|p| PathBuf::from(&p.root_path))
        .collect();
    roots.sort_unstable();
    roots.dedup();
    let with_icon = tokio::task::spawn_blocking(move || {
        roots
            .into_iter()
            .filter(|root| icons::has_icon(root))
            .collect::<HashSet<PathBuf>>()
    })
    .await
    .unwrap_or_default();
    let views = projects
        .iter()
        .map(|p| {
            let mut v = project_view(p);
            v["hasIcon"] = json!(with_icon.contains(std::path::Path::new(&p.root_path)));
            v
        })
        .collect::<Vec<_>>();
    to_json(json!({"projects": views}))
}

/// `GET /projects/{id}/icon`: a project's real icon as raw image bytes, or a 404 when it has none.
/// Owner-only, like the other project reads (TC-C036).
async fn project_icon(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    owner_only(&m, &peer, &headers, "read a project icon")?;
    let project = m
        .workspaces()
        .project(&id)
        .filter(|p| p.archived_at.is_none())
        .ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                "PROJECT_NOT_FOUND".into(),
                format!("Project not found: {id}"),
            )
        })?;
    let root = std::path::PathBuf::from(&project.root_path);
    // The scan stats a bounded set of files and reads at most 2 MiB; keep it off the async runtime.
    let icon = tokio::task::spawn_blocking(move || icons::read_icon(&root))
        .await
        .ok()
        .flatten();
    match icon {
        Some((mime, bytes)) => Ok((
            [
                (header::CONTENT_TYPE, mime),
                (header::CACHE_CONTROL, "private, max-age=3600"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            Body::from(bytes),
        )
            .into_response()),
        None => Err(ApiError(
            StatusCode::NOT_FOUND,
            "PROJECT_ICON_NOT_FOUND".into(),
            "No project icon found".into(),
        )),
    }
}

#[derive(Deserialize)]
struct PathBody {
    path: String,
}

async fn create_project(State(m): State<Manager>, Json(b): Json<PathBody>) -> ApiResult {
    let p = m
        .workspaces()
        .create_project(&b.path)
        .await
        .map_err(ManagerError::from)?;
    to_json(project_view(&p))
}

/// The groups a project may live under (`<projects_root>/<group>/<slug>`), LA-C156.
const PROJECT_GROUPS: [&str; 9] = [
    "Personal",
    "Work",
    "University",
    "AI",
    "Homelab",
    "Startup",
    "Lucina",
    "Games",
    "Commissioned",
];

/// Lowercase `[a-z0-9-]`: every run of other characters becomes one hyphen, edges trimmed.
fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

/// A git ref the worktree accepts: lowercase letters, digits, `-`, `_`, `/`, no traversal,
/// no empty segment, no leading or trailing separator (LA-C156).
fn valid_branch(s: &str) -> bool {
    !s.is_empty()
        && !s.contains("..")
        && !s.starts_with('/')
        && !s.ends_with('/')
        && !s.contains("//")
        && s.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' || c == '/'
        })
}

/// `git -C <repo> <args>`, trimmed stdout, or a 400 with the stderr.
async fn git(repo: &std::path::Path, args: &[&str]) -> Result<String, ApiError> {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| bad("GIT_FAILED", e.to_string()))?;
    if !out.status.success() {
        return Err(bad(
            "GIT_FAILED",
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitProjectBody {
    name: String,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    create_workspace: Option<bool>,
    #[serde(default)]
    workspace_branch: Option<String>,
    /// `"error"` (default) refuses an existing project; `"reuse"` registers it.
    #[serde(default)]
    if_exists: Option<String>,
}

/// Bootstrap a project (LA-C156): scaffold `<projects_root>/<group>/<slug>` with `git init`, a
/// README and a .gitignore, one initial commit, register it, and optionally cut a worktree
/// workspace. Open to the owner and a depth-0 MCP caller; an agent-delegated caller is refused.
async fn init_project(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(b): Json<InitProjectBody>,
) -> ApiResult {
    allow_mcp(&m, &peer, &headers, false, "bootstrap a project")?;
    let name = b.name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(bad(
            "INVALID_NAME",
            "project name must be 1..=80 characters",
        ));
    }
    let slug = slugify(name);
    if slug.is_empty() || slug.contains("..") || slug.contains('/') {
        return Err(bad(
            "INVALID_NAME",
            format!("\"{}\" does not reduce to a safe project name", b.name),
        ));
    }
    let group = b
        .group
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .unwrap_or("Personal");
    if !PROJECT_GROUPS.contains(&group) {
        return Err(bad(
            "INVALID_GROUP",
            format!("group must be one of: {}", PROJECT_GROUPS.join(", ")),
        ));
    }
    let description = b.description.as_deref().unwrap_or("").trim();
    let create_workspace = b.create_workspace.unwrap_or(true);
    let branch = b
        .workspace_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("work-initial");
    if !valid_branch(branch) {
        return Err(bad(
            "INVALID_BRANCH",
            format!("\"{branch}\" is not a valid branch slug (lowercase letters, digits, - _ /)"),
        ));
    }
    let reuse = b.if_exists.as_deref().map(str::trim) == Some("reuse");
    let repo_dir = m
        .workspaces()
        .config()
        .projects_root
        .join(group)
        .join(&slug);

    if repo_dir.is_dir() {
        let is_repo = repo_dir.join(".git").exists();
        if !(reuse && is_repo) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "PROJECT_EXISTS".into(),
                format!(
                    "{} already exists; pass ifExists=\"reuse\" to adopt it",
                    repo_dir.display()
                ),
            ));
        }
        let p = m
            .workspaces()
            .create_project(&repo_dir.display().to_string())
            .await
            .map_err(ManagerError::from)?;
        let workspace = if create_workspace {
            Some(make_project_workspace(&m, &repo_dir, name, branch).await?)
        } else {
            None
        };
        return to_json(json!({
            "project": project_view(&p),
            "repoPath": repo_dir.display().to_string(),
            "created": false,
            "initialCommit": null,
            "workspace": workspace,
        }));
    }

    std::fs::create_dir_all(&repo_dir).map_err(|e| {
        bad(
            "CREATE_FAILED",
            format!("could not create {}: {e}", repo_dir.display()),
        )
    })?;
    git(&repo_dir, &["init", "-b", "main"]).await?;
    std::fs::write(
        repo_dir.join("README.md"),
        format!("# {name}\n\n{description}\n"),
    )
    .map_err(|e| bad("CREATE_FAILED", format!("README write failed: {e}")))?;
    std::fs::write(repo_dir.join(".gitignore"), ".DS_Store\ntarget/\n*.tmp\n")
        .map_err(|e| bad("CREATE_FAILED", format!(".gitignore write failed: {e}")))?;
    git(&repo_dir, &["add", "README.md", ".gitignore"]).await?;
    let commit = tokio::process::Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args([
            "-c",
            "user.name=Lucina Agents",
            "-c",
            "user.email=agents@lucina.local",
            "commit",
            "-m",
            "Initial project scaffold",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| bad("GIT_FAILED", e.to_string()))?;
    if !commit.status.success() {
        return Err(bad(
            "GIT_FAILED",
            String::from_utf8_lossy(&commit.stderr).trim().to_string(),
        ));
    }
    let initial = git(&repo_dir, &["rev-parse", "HEAD"]).await.ok();
    let p = m
        .workspaces()
        .create_project(&repo_dir.display().to_string())
        .await
        .map_err(ManagerError::from)?;
    let workspace = if create_workspace {
        Some(make_project_workspace(&m, &repo_dir, name, branch).await?)
    } else {
        None
    };
    to_json(json!({
        "project": project_view(&p),
        "repoPath": repo_dir.display().to_string(),
        "created": true,
        "initialCommit": initial,
        "workspace": workspace,
    }))
}

/// Cut the worktree workspace for a bootstrapped project (LA-C156).
async fn make_project_workspace(
    m: &Manager,
    repo_dir: &std::path::Path,
    name: &str,
    branch: &str,
) -> Result<Value, ApiError> {
    let (w, _skipped) = m
        .create_workspace(CreateWorkspace {
            isolation: "worktree".into(),
            path: Some(repo_dir.display().to_string()),
            mode: Some("branch-off".into()),
            worktree_slug: Some(branch.to_string()),
            title: Some(format!("{name} ({branch})")),
            ..Default::default()
        })
        .await?;
    Ok(view(m, &w))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NameBody {
    /// A string sets the name, null resets it; absent leaves it.
    #[serde(default, with = "serde_with_absent")]
    name: Option<Option<String>>,
    /// A project id nests this project under it, null puts it back at the top; absent leaves it.
    #[serde(default, with = "serde_with_absent")]
    parent_project_id: Option<Option<String>>,
}

async fn rename_project(
    State(m): State<Manager>,
    Path(id): Path<String>,
    Json(b): Json<NameBody>,
) -> ApiResult {
    let mut p = m
        .workspaces()
        .project(&id)
        .filter(|p| p.archived_at.is_none())
        .ok_or_else(|| ManagerError::from(WsError::NotFound(format!("Project not found: {id}"))))?;
    if let Some(name) = b.name {
        p = m
            .workspaces()
            .rename_project(&id, name.filter(|n| !n.trim().is_empty()))
            .map_err(ManagerError::from)?;
    }
    if let Some(parent) = b.parent_project_id {
        p = m
            .workspaces()
            .reparent_project(&id, parent)
            .map_err(ManagerError::from)?;
    }

    to_json(project_view(&p))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrganizeBody {
    #[serde(default)]
    dry_run: bool,
}

/// `POST /projects/organize`: nest the projects that sit inside an umbrella, or report what
/// that would do (`dryRun`).
async fn organize(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    body: Option<Json<OrganizeBody>>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "organize projects")?;
    let dry_run = body.is_some_and(|Json(b)| b.dry_run);
    let report = m
        .workspaces()
        .organize_projects(dry_run)
        .map_err(ManagerError::from)?;
    let v = serde_json::to_value(report).map_err(|e| bad("ORGANIZE_FAILED", e.to_string()))?;
    to_json(v)
}

#[derive(Deserialize)]
struct MoveBody {
    path: String,
    #[serde(default)]
    name: Option<String>,
}

async fn move_project(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<MoveBody>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "move a project")?;
    to_json(m.move_project(&id, &b.path, b.name)?)
}

async fn delete_project(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "delete a project")?;
    let ids = m
        .workspaces()
        .delete_project(&id)
        .map_err(ManagerError::from)?;
    for w in &ids {
        m.archive_workspace(w, Trigger::Archive, None).await?;
    }
    to_json(json!({"projectId": id, "removedWorkspaceIds": ids}))
}

#[derive(Deserialize, Default)]
struct ListQuery {
    #[serde(default)]
    background: bool,
    /// `?existing=true` lists only workspaces whose cwd is still a directory on disk (LA-C156):
    /// the ghost workspaces (cwd gone) are left out.
    #[serde(default)]
    existing: Option<bool>,
}

async fn list(State(m): State<Manager>, Query(q): Query<ListQuery>) -> ApiResult {
    let existing_only = q.existing == Some(true);
    let mut out = Vec::new();
    for w in m.workspaces().list(q.background) {
        if existing_only && !std::path::Path::new(&w.cwd).is_dir() {
            continue;
        }
        let w = m.workspaces().refresh(&w.workspace_id).await.unwrap_or(w);
        out.push(view(&m, &w));
    }
    to_json(json!({"workspaces": out}))
}

async fn create(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(req): Json<CreateWorkspace>,
) -> ApiResult {
    let (mut w, skipped) = m.create_workspace(req).await?;
    // An MCP token's workspaces carry `mcp:<token>`: its scripts may run there.
    if let super::terminals::Principal::Mcp(token) =
        super::terminals::principal(&m, &peer, &headers)
    {
        w = m
            .workspaces()
            .set_label(&w.workspace_id, &super::terminals::mcp_label(&token), true)
            .map_err(ManagerError::from)?;
    }
    to_json(json!({"workspace": view(&m, &w), "setupSkippedReason": skipped}))
}

async fn inspect(State(m): State<Manager>, Path(id): Path<String>) -> ApiResult {
    let w = m
        .workspaces()
        .get(&id)
        .ok_or_else(|| ManagerError::from(WsError::NotFound("Workspace not found".into())))?;
    to_json(view(&m, &w))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateBody {
    /// A string sets the title, null resets it; absent leaves it.
    #[serde(default, with = "serde_with_absent")]
    title: Option<Option<String>>,
    #[serde(default)]
    pinned: Option<bool>,
    /// A workspace id nests this one under it, null puts it back at the top; absent leaves it.
    #[serde(default, with = "serde_with_absent")]
    parent_workspace_id: Option<Option<String>>,
}

mod serde_with_absent {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Option<String>>, D::Error> {
        Ok(Some(Option::<String>::deserialize(d)?))
    }
}

async fn update(
    State(m): State<Manager>,
    Path(id): Path<String>,
    Json(b): Json<UpdateBody>,
) -> ApiResult {
    let mut w = workspace(&m, &id)?;
    if let Some(title) = b.title {
        w = m
            .workspaces()
            .rename(&id, title)
            .map_err(ManagerError::from)?;
    }
    if let Some(p) = b.pinned {
        w = m
            .workspaces()
            .set_pinned(&id, p)
            .map_err(ManagerError::from)?;
    }
    if let Some(parent) = b.parent_workspace_id {
        w = m
            .workspaces()
            .reparent_workspace(&id, parent)
            .map_err(ManagerError::from)?;
    }
    to_json(view(&m, &w))
}

#[derive(Deserialize)]
struct LabelBody {
    label: String,
    assigned: bool,
}

async fn label(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<LabelBody>,
) -> ApiResult {
    workspace(&m, &id)?;
    // `mcp:<token>` gives a token the workspace's scripts: only the owner sets it by hand.
    if b.label.trim().to_lowercase().starts_with("mcp:") {
        owner_only(&m, &peer, &headers, "set mcp: labels")?;
    }
    let w = m
        .workspaces()
        .set_label(&id, &b.label, b.assigned)
        .map_err(ManagerError::from)?;
    to_json(view(&m, &w))
}

async fn archive(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "archive a workspace")?;
    let w = m.archive_workspace(&id, Trigger::Archive, None).await?;
    to_json(json!({"workspaceId": id, "archivedAt": w.archived_at, "note": w.removed_reason}))
}

async fn setup(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "allow and run a workspace's setup")?;
    let status = m.workspaces().run_setup(&id).map_err(ManagerError::from)?;
    to_json(json!({"workspaceId": id, "status": status}))
}

async fn sweep(State(m): State<Manager>) -> ApiResult {
    let removed: Vec<Value> = m
        .sweep()
        .await
        .into_iter()
        .map(|(id, reason)| json!({"workspaceId": id, "reason": reason}))
        .collect();
    to_json(json!({"removed": removed}))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct JoinDuplicatesBody {
    #[serde(default)]
    apply: bool,
    #[serde(default)]
    dry_run: Option<bool>,
}

/// `POST /workspaces/join-duplicates`: dry run by default; `{"apply": true}` backs up the store
/// beside itself and joins duplicate active entries for the same folder (owner only, TC-C107).
async fn join_duplicates(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    body: Option<Json<JoinDuplicatesBody>>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "join duplicate workspaces")?;
    let b = body.map(|Json(b)| b).unwrap_or_default();
    if b.apply && b.dry_run == Some(true) {
        return Err(bad(
            "INVALID_OPTIONS",
            "apply and dryRun cannot both be true",
        ));
    }
    let apply = b.apply || b.dry_run == Some(false);
    let report = m.join_duplicate_workspaces(apply).await?;
    let v = serde_json::to_value(report).map_err(|e| bad("JOIN_FAILED", e.to_string()))?;
    to_json(v)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DiffQuery {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    base_ref: Option<String>,
    #[serde(default)]
    ignore_whitespace: bool,
}

async fn diff(
    State(m): State<Manager>,
    Path(id): Path<String>,
    Query(q): Query<DiffQuery>,
) -> ApiResult {
    let w = workspace(&m, &id)?;
    let mode = q.mode.unwrap_or_else(|| "all".into());
    let dir = PathBuf::from(&w.cwd);
    match checkout::diff(
        &dir,
        &mode,
        q.base_ref.as_deref(),
        w.base_ref.as_deref(),
        q.ignore_whitespace,
    )
    .await
    {
        Ok(d) => to_json(
            json!({"cwd": w.cwd, "files": d.files, "diffTooLarge": d.too_large, "error": null}),
        ),
        Err(e) => Err(bad("DIFF_FAILED", e)),
    }
}

async fn status(State(m): State<Manager>, Path(id): Path<String>) -> ApiResult {
    let w = workspace(&m, &id)?;
    to_json(
        checkout::status(
            std::path::Path::new(&w.cwd),
            w.base_ref.as_deref(),
            w.owned_worktree,
        )
        .await,
    )
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct FileQuery {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    max_bytes: Option<u64>,
    #[serde(default)]
    accept_binary: bool,
}

async fn list_files(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<FileQuery>,
) -> ApiResult {
    let w = workspace(&m, &id)?;
    may_read_files(&m, &peer, &headers, &w)?;
    let rel = q.path.unwrap_or_default();
    let rel = if rel == "." { String::new() } else { rel };
    let (path, entries) =
        files::list(std::path::Path::new(&w.cwd), &rel).map_err(|e| bad("FILES_FAILED", e))?;
    to_json(json!({"path": path, "entries": entries}))
}

async fn read_file(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<FileQuery>,
) -> ApiResult {
    let w = workspace(&m, &id)?;
    may_read_files(&m, &peer, &headers, &w)?;
    let rel = q
        .path
        .ok_or_else(|| bad("MISSING_PATH", "path is required"))?;
    to_json(
        files::read(
            std::path::Path::new(&w.cwd),
            &rel,
            read_cap(q.max_bytes),
            q.accept_binary,
        )
        .map_err(|e| bad("FILES_FAILED", e))?,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteBody {
    path: String,
    content: String,
    #[serde(default)]
    expected_revision: Option<String>,
}

async fn write_file(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<WriteBody>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "edit a workspace's files")?;
    let w = workspace(&m, &id)?;
    to_json(
        files::write(
            std::path::Path::new(&w.cwd),
            &b.path,
            &b.content,
            b.expected_revision.as_deref(),
        )
        .map_err(|e| bad("FILES_FAILED", e))?,
    )
}

async fn download_token(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<PathBody>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "make a workspace download token")?;
    let w = workspace(&m, &id)?;
    let token = m
        .workspaces()
        .tokens()
        .create(std::path::Path::new(&w.cwd), &b.path)
        .map_err(|e| bad("FILES_FAILED", e))?;
    to_json(
        json!({"token": token, "url": format!("/files/download?token={token}"), "expiresInSec": 60}),
    )
}

#[derive(Deserialize)]
struct TokenQuery {
    token: String,
}

async fn download(State(m): State<Manager>, Query(q): Query<TokenQuery>) -> Response {
    let Some(path) = m.workspaces().tokens().take(&q.token) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error": {"code": "TOKEN_INVALID", "message": "Unknown or used download token"}}))).into_response();
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().replace('"', ""))
                .unwrap_or_default();
            (
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"{name}\""),
                    ),
                ],
                Body::from(bytes),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "FILES_FAILED", "message": e.to_string()}})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitBody {
    message: String,
    #[serde(default)]
    add_all: bool,
    /// `{name, email}` for this commit.
    #[serde(default)]
    author: Option<Author>,
}

#[derive(Deserialize)]
struct Author {
    name: String,
    email: String,
}

async fn commit(
    State(m): State<Manager>,
    Path(id): Path<String>,
    Json(b): Json<CommitBody>,
) -> ApiResult {
    let w = workspace(&m, &id)?;
    let sha = checkout::commit(
        std::path::Path::new(&w.cwd),
        &b.message,
        b.add_all,
        b.author
            .as_ref()
            .map(|a| (a.name.as_str(), a.email.as_str())),
    )
    .await
    .map_err(|e| bad("COMMIT_FAILED", e))?;
    to_json(json!({"workspaceId": id, "sha": sha}))
}

async fn push(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "push")?;
    let w = workspace(&m, &id)?;
    let branch = checkout::push(std::path::Path::new(&w.cwd))
        .await
        .map_err(|e| bad("PUSH_FAILED", e))?;
    to_json(json!({"workspaceId": id, "branch": branch}))
}

async fn pr_status(State(m): State<Manager>, Path(id): Path<String>) -> ApiResult {
    let w = workspace(&m, &id)?;
    to_json(
        checkout::pr_status(std::path::Path::new(&w.cwd))
            .await
            .map_err(|e| bad("PR_FAILED", e))?,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrBody {
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    base_ref: Option<String>,
}

async fn pr_create(
    State(m): State<Manager>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<PrBody>,
) -> ApiResult {
    owner_only(&m, &peer, &headers, "open a pull request")?;
    let w = workspace(&m, &id)?;
    to_json(
        checkout::pr_create(
            std::path::Path::new(&w.cwd),
            &b.title,
            &b.body,
            b.base_ref.as_deref(),
        )
        .await
        .map_err(|e| bad("PR_FAILED", e))?,
    )
}

#[derive(Deserialize)]
struct CloneBody {
    repo: String,
    dir: String,
    #[serde(default)]
    protocol: Option<String>,
}

/// `owner/repo` or a URL into a clone URL.
fn clone_url(repo: &str, protocol: Option<&str>) -> Result<(String, String), String> {
    let repo = repo.trim().trim_end_matches('/');
    let name = repo
        .rsplit(['/', ':'])
        .next()
        .unwrap_or(repo)
        .trim_end_matches(".git")
        .to_string();
    if name.is_empty() || name.starts_with('.') || name.contains("..") {
        return Err(format!("Invalid repository: {repo}"));
    }
    if repo.contains("://") || repo.starts_with("git@") {
        return Ok((repo.to_string(), name));
    }
    let (owner, rname) = repo
        .split_once('/')
        .ok_or_else(|| format!("Expected owner/repo or a URL, got {repo}"))?;
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !ok(owner) || !ok(rname) {
        return Err(format!("Invalid repository: {repo}"));
    }
    Ok(match protocol {
        Some("ssh") => (format!("git@github.com:{owner}/{rname}.git"), name),
        _ => (format!("https://github.com/{owner}/{rname}.git"), name),
    })
}

async fn clone(State(m): State<Manager>, Json(b): Json<CloneBody>) -> ApiResult {
    let (url, name) =
        clone_url(&b.repo, b.protocol.as_deref()).map_err(|e| bad("CLONE_FAILED", e))?;
    let parent = PathBuf::from(&b.dir);
    if !parent.is_dir() {
        return Err(bad("CLONE_FAILED", format!("Not a directory: {}", b.dir)));
    }
    let dest = parent.join(&name);
    if dest.exists() {
        return Err(bad(
            "CLONE_FAILED",
            format!("{} already exists", dest.display()),
        ));
    }
    let out = tokio::process::Command::new("git")
        .args(["clone", "--", &url])
        .arg(&dest)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| bad("CLONE_FAILED", e.to_string()))?;
    if !out.status.success() {
        return Err(bad(
            "CLONE_FAILED",
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    let project = m
        .workspaces()
        .create_project(&dest.display().to_string())
        .await
        .map_err(ManagerError::from)?;
    to_json(
        json!({"repo": b.repo, "checkoutPath": dest.display().to_string(), "project": project_view(&project)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_urls() {
        assert_eq!(
            clone_url("gvitolocs/pokoin", None).unwrap(),
            (
                "https://github.com/gvitolocs/pokoin.git".into(),
                "pokoin".into()
            )
        );
        assert_eq!(
            clone_url("gvitolocs/pokoin", Some("ssh")).unwrap().0,
            "git@github.com:gvitolocs/pokoin.git"
        );
        assert_eq!(
            clone_url("https://example.com/a/b.git", None).unwrap().1,
            "b"
        );
        assert!(clone_url("../../etc", None).is_err());
        assert!(clone_url("a b/c", None).is_err());
    }

    /// The file endpoints answer the owner and the run that works in the tree — and nobody else — and
    /// read at most what agentd caps them to.
    #[test]
    fn a_files_request_is_answered_by_the_owner_or_the_agent_working_there() {
        assert!(is_owner(&Origin::Local));
        assert!(is_owner(&Origin::OwnerDevice));
        for o in [
            Origin::Agent,
            Origin::Mcp,
            Origin::Service,
            Origin::Policy,
            Origin::Unknown,
        ] {
            assert!(!is_owner(&o), "{o:?} is not the owner");
            assert!(
                !origin_may_read_files(&o, false),
                "{o:?} may not read a checkout it does not work in"
            );
        }
        assert!(
            origin_may_read_files(&Origin::Agent, true),
            "a run reads the tree it works in"
        );
        // A token or a service gets nothing, not even for the workspace it started.
        for o in [
            Origin::Mcp,
            Origin::Service,
            Origin::Policy,
            Origin::Unknown,
        ] {
            assert!(
                !origin_may_read_files(&o, true),
                "{o:?} is refused whatever it names"
            );
        }
        // The read cap: less is the caller's choice, more is not on offer, nothing is the reader's.
        assert_eq!(read_cap(None), None);
        assert_eq!(read_cap(Some(0)), Some(0));
        assert_eq!(read_cap(Some(16)), Some(16));
        assert_eq!(read_cap(Some(MAX_READ_BYTES)), Some(MAX_READ_BYTES));
        assert_eq!(read_cap(Some(MAX_READ_BYTES + 1)), Some(MAX_READ_BYTES));
        assert_eq!(read_cap(Some(u64::MAX)), Some(MAX_READ_BYTES));
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RememberBody {
    decision: String,
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    do_not_revert: bool,
    #[serde(default)]
    tags: Vec<String>,
}

async fn project_memory(
    State(m): State<Manager>,
    ConnectInfo(p): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    owner_only(&m, &p, &headers, "read project memory")?;
    let (root, found) = m.project_memory_of(&id)?;
    let body = match found {
        crate::project_memory::Found::Text(text) => json!({
            "projectId": id,
            "root": root.display().to_string(),
            "status": "ok",
            "text": text,
        }),
        crate::project_memory::Found::Oversized(bytes) => json!({
            "projectId": id,
            "root": root.display().to_string(),
            "status": "oversized",
            "bytes": bytes,
        }),
        crate::project_memory::Found::Nothing => json!({
            "projectId": id,
            "root": root.display().to_string(),
            "status": "empty",
        }),
    };
    Ok(Json(body))
}

async fn remember_project(
    State(m): State<Manager>,
    ConnectInfo(p): ConnectInfo<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RememberBody>,
) -> ApiResult {
    owner_only(&m, &p, &headers, "record project decision")?;
    let rec = m.remember_project(
        &id,
        crate::project_memory::NewDecision {
            decision: body.decision,
            context: body.context,
            file_path: body.file_path,
            do_not_revert: body.do_not_revert,
            tags: body.tags,
        },
    )?;
    Ok(Json(json!({
        "projectId": id,
        "decisionId": rec.id,
        "root": rec.root.display().to_string(),
    })))
}
