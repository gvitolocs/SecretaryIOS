//! `lagent archive`, `lagent unarchive`, and the shared filters for `lagent ls --ended` /
//! `--archived` (`--lead`, `--repo`, `--older-than`).
//!
//! Single-id `lagent archive <id>` and `lagent unarchive <id>` keep their existing output (except
//! when unarchive sees a missing worktree, in which case it also says so and names the branch).
//! Passing multiple targets, any filter, or `--dry-run` sends one batch request to
//! `POST /agents/archive` or `POST /agents/unarchive`.

use std::collections::HashMap;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use clap::Args;
use lucina_agents::ids::{parse_id, Kind};
use serde_json::{json, Value};

use super::{resolve_as, s, single, table, CmdError, NotFound, Output};
use crate::client::{Client, ClientError};
use lucina_agents::external::SESSION_PROVIDER;

/// Shared filters for `lagent ls`.
#[derive(Args, Debug, Default)]
pub struct LsFilters {
    /// Only ended agents (done, error, or stopped)
    #[arg(long)]
    pub ended: bool,
    /// Only archived agents
    #[arg(long)]
    pub archived: bool,
    /// Filter by lead code (e.g. TC)
    #[arg(long)]
    pub lead: Option<String>,
    /// Filter by repository name (e.g. SecretaryIOS)
    #[arg(long)]
    pub repo: Option<String>,
    /// Only agents older than this duration (e.g. 2d, 12h, 30m)
    #[arg(long)]
    pub older_than: Option<String>,
}

#[derive(Args, Debug)]
pub struct ArchiveArgs {
    /// Agent ids, run ids (e.g. TC-R443), or workspace ids / names / paths
    pub targets: Vec<String>,
    /// Filter by lead code (e.g. TC)
    #[arg(long)]
    pub lead: Option<String>,
    /// Filter by repository name (e.g. SecretaryIOS)
    #[arg(long)]
    pub repo: Option<String>,
    /// Only ended agents (done, error, or stopped)
    #[arg(long)]
    pub ended: bool,
    /// Only agents older than this duration (e.g. 2d, 12h, 30m)
    #[arg(long)]
    pub older_than: Option<String>,
    /// Preview what would be archived and what would be skipped
    #[arg(long)]
    pub dry_run: bool,
    /// Override safety checks only for agents explicitly named by id
    #[arg(long)]
    pub force: bool,
}

impl ArchiveArgs {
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

#[derive(Args, Debug)]
pub struct UnarchiveArgs {
    /// Agent ids, run ids (e.g. TC-R443), or workspace ids / names / paths
    pub targets: Vec<String>,
    /// Filter by lead code (e.g. TC)
    #[arg(long)]
    pub lead: Option<String>,
    /// Filter by repository name (e.g. SecretaryIOS)
    #[arg(long)]
    pub repo: Option<String>,
    /// Only ended agents (done, error, or stopped)
    #[arg(long)]
    pub ended: bool,
    /// Only agents older than this duration (e.g. 2d, 12h, 30m)
    #[arg(long)]
    pub older_than: Option<String>,
    /// Preview what would be unarchived
    #[arg(long)]
    pub dry_run: bool,
}

impl UnarchiveArgs {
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

fn shelf_body(
    targets: &[String],
    lead: Option<&str>,
    repo: Option<&str>,
    ended: bool,
    older_than: Option<&str>,
    dry_run: bool,
    force: bool,
) -> Value {
    let mut v = json!({
        "targets": targets,
        "ended": ended,
        "dryRun": dry_run,
        "force": force,
    });
    if let Some(l) = lead {
        v["lead"] = json!(l);
    }
    if let Some(r) = repo {
        v["repo"] = json!(r);
    }
    if let Some(o) = older_than {
        v["olderThan"] = json!(o);
    }
    v
}

fn older_route_err(e: ClientError, code: &str, what: &str) -> CmdError {
    match e {
        ClientError::Api { status: 404, .. } => CmdError::new(
            "DAEMON_TOO_OLD",
            format!("this daemon is older than `{what}` (no batch route)"),
        )
        .details("Update and restart lucina-agentd, or pass a single agent id."),
        ClientError::Api { message, .. } => CmdError::new(code, message),
        other => other.into(),
    }
}

fn render_report(v: &Value) -> String {
    let dry = v["dryRun"].as_bool().unwrap_or(false);
    let action = v["action"].as_str().unwrap_or("archive");
    let done = v["done"].as_array().cloned().unwrap_or_default();
    let skipped = v["skipped"].as_array().cloned().unwrap_or_default();
    let not_found = v["notFound"].as_array().cloned().unwrap_or_default();
    let mut out = String::new();
    let verb = match (action, dry) {
        ("unarchive", true) => "Would unarchive",
        ("unarchive", false) => "Unarchived",
        (_, true) => "Would archive",
        (_, false) => "Archived",
    };
    out.push_str(&format!("{verb} {} agent(s)", done.len()));
    if !skipped.is_empty() {
        out.push_str(&format!(", skipped {}", skipped.len()));
    }
    if !not_found.is_empty() {
        out.push_str(&format!(", not found {}", not_found.len()));
    }
    if let Some(ms) = v["elapsedMs"].as_u64() {
        out.push_str(&format!(" ({ms} ms)"));
    }
    out.push('\n');

    if !done.is_empty() {
        let has_warn = done.iter().any(|i| i["warning"].is_string());
        let rows: Vec<Vec<String>> = done
            .iter()
            .map(|i| {
                let mut r = vec![
                    s(&i["shortId"]),
                    i["title"].as_str().unwrap_or("-").to_string(),
                    s(&i["status"]),
                ];
                if has_warn {
                    r.push(i["warning"].as_str().unwrap_or("").to_string());
                }
                r
            })
            .collect();
        let headers: Vec<&str> = if has_warn {
            vec!["AGENT ID", "NAME", "STATUS", "WARNING"]
        } else {
            vec!["AGENT ID", "NAME", "STATUS"]
        };
        out.push_str(&table(&headers, &rows));
        out.push('\n');
    }

    if !skipped.is_empty() {
        out.push_str("Skipped:\n");
        let rows: Vec<Vec<String>> = skipped
            .iter()
            .map(|i| {
                vec![
                    s(&i["shortId"]),
                    i["title"].as_str().unwrap_or("-").to_string(),
                    s(&i["status"]),
                    s(&i["reason"]),
                ]
            })
            .collect();
        out.push_str(&table(&["AGENT ID", "NAME", "STATUS", "REASON"], &rows));
        out.push('\n');
    }

    if !not_found.is_empty() {
        let list: Vec<&str> = not_found.iter().filter_map(Value::as_str).collect();
        out.push_str(&format!("Not found: {}\n", list.join(", ")));
    }
    out.trim_end().to_string()
}

pub async fn archive(client: &Client, a: &ArchiveArgs) -> Result<Output, CmdError> {
    if a.targets.is_empty() && !a.has_filter() {
        return Err(CmdError::new(
            "MISSING_TARGET",
            "Specify one or more agent ids, run ids, or workspaces, or pass a filter",
        )
        .details(
            "Examples: lagent archive <id>, lagent archive --ended --older-than 2d --dry-run",
        ));
    }

    // Preserve exact single-id output and error contract when no filters and not --dry-run.
    if a.targets.len() == 1 && !a.has_filter() && !a.dry_run {
        match resolve_as(client, &a.targets[0], NotFound::Plain).await {
            Ok(agent) => {
                let id = agent["id"].as_str().unwrap_or_default().to_string();
                let short = &id[..id.len().min(7)];
                if !agent["archivedAt"].is_null() {
                    return Err(CmdError::new(
                        "AGENT_ALREADY_ARCHIVED",
                        format!("Agent {short} is already archived"),
                    ));
                }
                if agent["status"] == "running" && !a.force && agent["provider"] != SESSION_PROVIDER
                {
                    return Err(CmdError::new(
                        "AGENT_RUNNING",
                        format!("Agent {short} is currently running"),
                    )
                    .details("Use --force to archive a running agent (it will interrupt the active run), or stop it first with: lagent stop. Use lagent delete to hard-delete it."));
                }
                let v = client
                    .post(&format!("/agents/{id}/archive"), &json!({}))
                    .await
                    .map_err(|e| {
                        CmdError::new("ARCHIVE_FAILED", format!("Failed to archive agent: {e}"))
                    })?;
                return Ok(single(
                    json!({"agentId": id, "status": "archived", "archivedAt": v["archivedAt"]}),
                    &["agentId", "status", "archivedAt"],
                ));
            }
            Err(e) if e.code == "AGENT_NOT_FOUND" => {
                // Might be a run id or workspace: try the batch route once before failing.
                let body = shelf_body(&a.targets, None, None, false, None, false, a.force);
                match client.post("/agents/archive", &body).await {
                    Ok(v)
                        if v["done"].as_array().is_some_and(|d| !d.is_empty())
                            || v["skipped"].as_array().is_some_and(|s| !s.is_empty()) =>
                    {
                        return Ok(Output {
                            text: render_report(&v),
                            json: Some(v),
                        });
                    }
                    Ok(_) | Err(ClientError::Api { status: 404, .. }) => return Err(e),
                    Err(err) => {
                        return Err(older_route_err(err, "ARCHIVE_FAILED", "lagent archive"))
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }

    let body = shelf_body(
        &a.targets,
        a.lead.as_deref(),
        a.repo.as_deref(),
        a.ended,
        a.older_than.as_deref(),
        a.dry_run,
        a.force,
    );
    let v = client
        .post("/agents/archive", &body)
        .await
        .map_err(|e| older_route_err(e, "ARCHIVE_FAILED", "lagent archive"))?;
    Ok(Output {
        text: render_report(&v),
        json: Some(v),
    })
}

pub async fn unarchive(client: &Client, a: &UnarchiveArgs) -> Result<Output, CmdError> {
    if a.targets.is_empty() && !a.has_filter() {
        return Err(CmdError::new(
            "MISSING_TARGET",
            "Specify one or more agent ids, run ids, or workspaces, or pass a filter",
        )
        .details("Examples: lagent unarchive <id>, lagent unarchive --lead TC --dry-run"));
    }

    let body = shelf_body(
        &a.targets,
        a.lead.as_deref(),
        a.repo.as_deref(),
        a.ended,
        a.older_than.as_deref(),
        a.dry_run,
        false,
    );
    let v = match client.post("/agents/unarchive", &body).await {
        Ok(v) => v,
        Err(ClientError::Api { status: 404, .. })
            if a.targets.len() == 1 && !a.has_filter() && !a.dry_run =>
        {
            // Fall back to the legacy single-id route on older daemons.
            let agent = resolve_as(client, &a.targets[0], NotFound::Matching).await?;
            let id = agent["id"].as_str().unwrap_or_default().to_string();
            let u = client
                .post(&format!("/agents/{id}/unarchive"), &json!({}))
                .await?;
            return Ok(single(
                json!({"agentId": id, "status": u["status"]}),
                &["agentId", "status"],
            ));
        }
        Err(e) => return Err(older_route_err(e, "UNARCHIVE_FAILED", "lagent unarchive")),
    };

    // Preserve exact single-id output when one agent was unarchived (no filters, no --dry-run).
    if a.targets.len() == 1 && !a.has_filter() && !a.dry_run {
        let done = v["done"].as_array().cloned().unwrap_or_default();
        let skipped = v["skipped"].as_array().cloned().unwrap_or_default();
        let not_found = v["notFound"].as_array().cloned().unwrap_or_default();
        if done.len() == 1 && skipped.is_empty() && not_found.is_empty() {
            let item = &done[0];
            if let Some(warn) = item["warning"].as_str() {
                let mut obj = json!({
                    "agentId": item["agentId"],
                    "status": item["status"],
                    "worktreeMissing": true,
                    "warning": warn,
                });
                if !item["branch"].is_null() {
                    obj["branch"] = item["branch"].clone();
                }
                if !item["branchExists"].is_null() {
                    obj["branchExists"] = item["branchExists"].clone();
                }
                let mut out = single(obj, &["agentId", "status"]);
                out.text.push_str(&format!("\nWarning: {warn}"));
                return Ok(out);
            }
            return Ok(single(
                json!({"agentId": item["agentId"], "status": item["status"]}),
                &["agentId", "status"],
            ));
        }
        if done.is_empty() && skipped.is_empty() && not_found.len() == 1 {
            let id = &a.targets[0];
            return Err(
                CmdError::new("AGENT_NOT_FOUND", format!("No agent found matching: {id}"))
                    .details("Use `lagent ls -a` to list available agents"),
            );
        }
        if done.is_empty() && skipped.len() == 1 && not_found.is_empty() {
            return Err(CmdError::new(
                "UNARCHIVE_SKIPPED",
                format!(
                    "Could not unarchive {}: {}",
                    s(&skipped[0]["shortId"]),
                    s(&skipped[0]["reason"])
                ),
            )
            .details("Use `lagent ls --archived` to see archived agents."));
        }
    }

    Ok(Output {
        text: render_report(&v),
        json: Some(v),
    })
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

fn agent_leads(snap: &Value, ws: Option<&Value>) -> Vec<String> {
    let mut leads = Vec::new();
    let mut push = |val: &str| {
        let up = val.trim().to_ascii_uppercase();
        if !up.is_empty() && !leads.contains(&up) {
            leads.push(up);
        }
    };
    for k in ["lead", "lucina.lead"] {
        if let Some(v) = snap["labels"][k].as_str() {
            push(v);
        }
    }
    for k in [
        "run",
        "lucina.run",
        "runId",
        "lucina.run-id",
        "change",
        "lucina.change",
    ] {
        if let Some(v) = snap["labels"][k].as_str() {
            if let Some(p) = parse_id(&v.to_ascii_uppercase()) {
                push(&p.prefix);
            }
        }
    }
    if let Some(title) = snap["title"].as_str() {
        if let Some(id) = first_issued_id(title, None) {
            if let Some(p) = parse_id(&id) {
                if matches!(p.kind, Kind::Run | Kind::Change | Kind::Version) {
                    push(&p.prefix);
                }
            }
        }
    }
    if let Some(w) = ws {
        if let Some(labels) = w["labels"].as_array() {
            for entry in labels.iter().filter_map(Value::as_str) {
                if let Some((k, v)) = entry.split_once('=') {
                    if k.eq_ignore_ascii_case("lead") || k.eq_ignore_ascii_case("lucina.lead") {
                        push(v);
                    } else if k.eq_ignore_ascii_case("run") || k.eq_ignore_ascii_case("lucina.run")
                    {
                        if let Some(p) = parse_id(&v.trim().to_ascii_uppercase()) {
                            push(&p.prefix);
                        }
                    }
                }
            }
        }
        for key in ["title", "branch", "displayName"] {
            if let Some(txt) = w[key].as_str() {
                if let Some(id) = first_issued_id(txt, None) {
                    if let Some(p) = parse_id(&id) {
                        if matches!(p.kind, Kind::Run | Kind::Change | Kind::Version) {
                            push(&p.prefix);
                        }
                    }
                }
            }
        }
    }
    leads
}

fn path_last(p: &str) -> Option<&str> {
    Path::new(p).file_name().and_then(|s| s.to_str())
}

fn agent_repo_match(snap: &Value, ws: Option<&Value>, want: &str) -> bool {
    let want = want.trim().trim_end_matches('/');
    if want.is_empty() {
        return true;
    }
    let want_lc = want.to_ascii_lowercase();
    let cwd = snap["cwd"].as_str().unwrap_or_default();
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(w) = ws {
        if let Some(p) = w["projectDisplayName"].as_str().filter(|s| !s.is_empty()) {
            candidates.push(p);
        }
        if let Some(mr) = w["mainRepoRoot"].as_str().filter(|s| !s.is_empty()) {
            candidates.push(mr);
            if let Some(seg) = path_last(mr) {
                candidates.push(seg);
            }
        }
    }
    if let Some((_, rest)) = cwd.split_once("/.worktrees/") {
        if let Some(repo) = rest.split('/').next().filter(|s| !s.is_empty()) {
            candidates.push(repo);
        }
    }
    if candidates.is_empty() {
        if let Some(seg) = path_last(cwd) {
            candidates.push(seg);
        }
    }
    candidates.iter().any(|c| {
        let c = c.trim_end_matches('/');
        if want.contains('/') {
            c.eq_ignore_ascii_case(want) || c.to_ascii_lowercase().ends_with(&format!("/{want_lc}"))
        } else {
            c.eq_ignore_ascii_case(want)
        }
    })
}

fn is_ended(snap: &Value) -> bool {
    let st = snap["status"].as_str().unwrap_or_default();
    let queued = snap["labels"]["lucina.queued"] == "true";
    let pending = snap["pendingPermissions"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    !queued && !pending && matches!(st, "idle" | "error" | "closed")
}

fn parse_older_than(s: &str) -> Option<Duration> {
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

/// Apply `lagent ls --ended|--archived|--lead|--repo|--older-than` to the fetched agent list.
pub async fn filter_ls(
    agents: &mut Vec<Value>,
    client: &Client,
    f: &LsFilters,
) -> Result<(), CmdError> {
    if f.archived {
        agents.retain(|x| !x["archivedAt"].is_null());
    }
    if f.ended {
        agents.retain(is_ended);
    }
    if let Some(raw) = f.older_than.as_deref().filter(|s| !s.trim().is_empty()) {
        let dur = parse_older_than(raw).ok_or_else(|| {
            CmdError::new(
                "INVALID_DURATION",
                format!("Invalid --older-than value: {raw}"),
            )
            .details("Use a duration such as 2d, 12h, 30m, 90s, or 1w.")
        })?;
        let cutoff = Utc::now() - dur;
        agents.retain(|x| {
            let ts = ["lastActivityAt", "updatedAt", "createdAt"]
                .iter()
                .find_map(|k| x[*k].as_str())
                .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                .map(|dt| dt.with_timezone(&Utc));
            ts.is_some_and(|t| t <= cutoff)
        });
    }
    let need_ws = f.lead.is_some() || f.repo.is_some();
    if need_ws {
        let ws_map: HashMap<String, Value> = client
            .get("/workspaces?archived=true")
            .await
            .ok()
            .and_then(|v| v["workspaces"].as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|w| {
                let id = w["workspaceId"].as_str()?.to_string();
                Some((id, w))
            })
            .collect();
        if let Some(lead) = f.lead.as_deref().filter(|s| !s.trim().is_empty()) {
            let want = lead.trim().to_ascii_uppercase();
            agents.retain(|x| {
                let ws = x["workspaceId"].as_str().and_then(|id| ws_map.get(id));
                agent_leads(x, ws).iter().any(|l| l == &want)
            });
        }
        if let Some(repo) = f.repo.as_deref().filter(|s| !s.trim().is_empty()) {
            agents.retain(|x| {
                let ws = x["workspaceId"].as_str().and_then(|id| ws_map.get(id));
                agent_repo_match(x, ws, repo)
            });
        }
    }
    Ok(())
}
