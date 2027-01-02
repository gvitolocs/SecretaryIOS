//! `lagent left`: one list of every unfinished worktree and registered workspace.

use clap::Args;
use serde_json::Value;

use super::{pipe, table, CmdError, Output};
use crate::client::Client;

#[derive(Args, Debug)]
pub struct LeftArgs {
    /// Only worktrees of this lead (two letters from run id, branch/dir prefix, or cached `Lead:` trailer)
    #[arg(long)]
    pub lead: Option<String>,
    /// Only worktrees of this repository name
    #[arg(long)]
    pub repo: Option<String>,
    /// Only worktrees belonging to the current session (like `lagent task start`)
    #[arg(long)]
    pub mine: bool,
    /// Include merged and clean worktrees, directories without `.git`, and broken `.git` dirs
    #[arg(long)]
    pub all: bool,
    /// Wait for every matching worktree to finish reading instead of returning after 1.5 s
    #[arg(long)]
    pub wait: bool,
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn short_id(id: &str) -> String {
    id.chars().take(10).collect()
}

fn trunc(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn format_read_age(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{} min ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

fn format_dirty_cell(r: &Value) -> String {
    let reading = r["reading"].as_bool().unwrap_or(false);
    match (r["uncommitted"].as_u64(), r["readAgeSecs"].as_u64()) {
        (Some(n), Some(age)) => {
            let word = if n == 1 { "file" } else { "files" };
            format!("{n} {word}, {}", format_read_age(age))
        }
        (Some(n), None) => n.to_string(),
        (None, _) if reading => "reading".to_string(),
        (None, _) => "-".to_string(),
    }
}

fn query_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub async fn left(client: &Client, a: &LeftArgs) -> Result<Output, CmdError> {
    let mut params: Vec<String> = Vec::new();
    if let Some(lead) = a.lead.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(format!("lead={}", query_encode(lead)));
    }
    if let Some(repo) = a.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(format!("repo={}", query_encode(repo)));
    }
    if a.mine {
        let session = pipe::session();
        params.push(format!("session={}", query_encode(&session)));
    }
    if a.all {
        params.push("all=true".to_string());
    }
    if a.wait {
        params.push("wait=true".to_string());
    }
    let path = if params.is_empty() {
        "/left".to_string()
    } else {
        format!("/left?{}", params.join("&"))
    };
    let v = client.get(&path).await?;
    let rows = v["rows"].as_array().cloned().unwrap_or_default();
    let hidden_merged = v["mergedCleanCount"].as_u64().unwrap_or(0);
    let hidden_no_git = v["noGitCount"].as_u64().unwrap_or(0);
    let hidden_broken = v["brokenCount"].as_u64().unwrap_or(0);

    let table_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            let repo_name = format!("{}/{}", s(&r["repo"]), s(&r["name"]));
            let branch = match r["branch"].as_str() {
                Some(b) if !b.is_empty() => b.to_string(),
                _ => "(detached)".to_string(),
            };
            let reading = r["reading"].as_bool().unwrap_or(false);
            let head = if let Some(err) = r["gitError"].as_str() {
                err.to_string()
            } else {
                match (r["head"].as_str(), r["headAge"].as_str()) {
                    (Some(h), Some(age)) => format!("{h} {age}"),
                    (Some(h), None) => h.to_string(),
                    (None, _) if reading => "reading".to_string(),
                    _ => "-".to_string(),
                }
            };
            let uncmt = format_dirty_cell(r);
            let ahead = r["ahead"]
                .as_u64()
                .map(|n| {
                    if n == 0 {
                        "0".to_string()
                    } else {
                        format!("+{n}")
                    }
                })
                .unwrap_or_else(|| {
                    if reading && r["uncommitted"].is_null() {
                        "reading".to_string()
                    } else {
                        "-".to_string()
                    }
                });
            let agent = if r["agent"].is_object() {
                let mut parts = Vec::new();
                if let Some(id) = r["agent"]["id"].as_str() {
                    parts.push(short_id(id));
                }
                if let Some(rid) = r["agent"]["runId"].as_str() {
                    parts.push(rid.to_string());
                }
                if let Some(p) = r["agent"]["provider"].as_str() {
                    parts.push(p.to_string());
                }
                parts.join(" ")
            } else {
                "-".to_string()
            };
            let end = s(&r["agentEnd"]);
            let title = r["agent"]["title"]
                .as_str()
                .map(|t| trunc(t, 40))
                .unwrap_or_default();
            let next = s(&r["next"]);
            vec![
                repo_name, branch, head, uncmt, ahead, agent, end, title, next,
            ]
        })
        .collect();

    let mut text = if rows.is_empty() {
        "Nothing left.".to_string()
    } else {
        table(
            &[
                "WORKTREE", "BRANCH", "HEAD", "DIRTY", "AHEAD", "AGENT", "END", "TITLE", "NEXT",
            ],
            &table_rows,
        )
    };
    if !a.all {
        let mut parts = Vec::new();
        if hidden_merged > 0 {
            parts.push(format!("{hidden_merged} merged and clean"));
        }
        if hidden_no_git > 0 {
            parts.push(format!("{hidden_no_git} without .git"));
        }
        if hidden_broken > 0 {
            parts.push(format!("{hidden_broken} broken"));
        }
        if !parts.is_empty() {
            text.push_str(&format!(
                "\n{} hidden (use --all to show).",
                parts.join(", ")
            ));
        }
    }

    Ok(Output {
        text,
        json: Some(v),
    })
}
