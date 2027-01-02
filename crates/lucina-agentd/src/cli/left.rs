//! `lagent left`: one list of every unfinished worktree and registered workspace.

use clap::Args;
use serde_json::Value;

use super::{pipe, table, CmdError, Output};
use crate::client::Client;

#[derive(Args, Debug)]
pub struct LeftArgs {
    /// Only worktrees of this lead (two letters from run id, branch prefix, or `Lead:` trailer)
    #[arg(long)]
    pub lead: Option<String>,
    /// Only worktrees of this repository name
    #[arg(long)]
    pub repo: Option<String>,
    /// Only worktrees belonging to the current session (like `lagent task start`)
    #[arg(long)]
    pub mine: bool,
    /// Include merged and clean worktrees
    #[arg(long)]
    pub all: bool,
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
    let path = if params.is_empty() {
        "/left".to_string()
    } else {
        format!("/left?{}", params.join("&"))
    };
    let v = client.get(&path).await?;
    let rows = v["rows"].as_array().cloned().unwrap_or_default();
    let hidden = v["mergedCleanCount"].as_u64().unwrap_or(0);

    let table_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            let repo_name = format!("{}/{}", s(&r["repo"]), s(&r["name"]));
            let branch = match r["branch"].as_str() {
                Some(b) if !b.is_empty() => b.to_string(),
                _ => "(detached)".to_string(),
            };
            let head = if let Some(err) = r["gitError"].as_str() {
                err.to_string()
            } else {
                match (r["head"].as_str(), r["headAge"].as_str()) {
                    (Some(h), Some(age)) => format!("{h} {age}"),
                    (Some(h), None) => h.to_string(),
                    _ => "-".to_string(),
                }
            };
            let uncmt = r["uncommitted"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "-".to_string());
            let ahead = r["ahead"]
                .as_u64()
                .map(|n| if n == 0 { "0".to_string() } else { format!("+{n}") })
                .unwrap_or_else(|| "-".to_string());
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
            vec![repo_name, branch, head, uncmt, ahead, agent, end, title, next]
        })
        .collect();

    let mut text = if rows.is_empty() {
        "Nothing left.".to_string()
    } else {
        table(
            &["WORKTREE", "BRANCH", "HEAD", "DIRTY", "AHEAD", "AGENT", "END", "TITLE", "NEXT"],
            &table_rows,
        )
    };
    if !a.all && hidden > 0 {
        text.push_str(&format!(
            "\n{hidden} merged and clean hidden (use --all to show)."
        ));
    }

    Ok(Output {
        text,
        json: Some(v),
    })
}
