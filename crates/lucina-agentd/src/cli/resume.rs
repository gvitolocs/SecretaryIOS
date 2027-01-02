//! `lagent resume`: resume agents that were cut off (TC-C105). Thin over `POST /agents/resume`.

use clap::Args;
use serde_json::{json, Value};

use super::{CmdError, Output};
use crate::client::Client;

#[derive(Args, Debug)]
pub struct ResumeArgs {
    /// Agent ids (or prefixes), run ids (in titles), or workspaces
    pub targets: Vec<String>,
    /// Resume cut-off agents belonging to this lead (e.g. TC)
    #[arg(long)]
    pub lead: Option<String>,
    /// Resume every cut-off agent
    #[arg(long)]
    pub all_cut_off: bool,
    /// Override target provider (also accepts provider/model)
    #[arg(long)]
    pub provider: Option<String>,
    /// Override target model (requires --provider)
    #[arg(long)]
    pub model: Option<String>,
    /// Show what would happen without changing anything
    #[arg(long)]
    pub dry_run: bool,
    /// Also resume agents that ended normally when explicitly named
    #[arg(long)]
    pub again: bool,
}

fn format_lane(item: &Value) -> String {
    let prov = item["provider"].as_str().unwrap_or("");
    let model = item["model"].as_str().unwrap_or("");
    if !prov.is_empty() && !model.is_empty() {
        format!("{prov}/{model}")
    } else if !prov.is_empty() {
        prov.to_string()
    } else {
        "unknown".into()
    }
}

fn format_line(item: &Value, dry_run: bool) -> String {
    let label = item["label"].as_str().unwrap_or("?");
    let status = item["status"].as_str().unwrap_or("unknown");
    let old_id = item["agentId"].as_str().unwrap_or("");
    let new_id = item["newAgentId"].as_str().unwrap_or(old_id);
    let lane = format_lane(item);
    let reason = item["reason"].as_str().unwrap_or("");
    let err = item["error"].as_str().unwrap_or("");
    match status {
        "resumed" => {
            let verb = if dry_run {
                "would resume on"
            } else {
                "resumed on"
            };
            format!("{label}  {verb} {lane}  {new_id}")
        }
        "continued" => {
            let verb = if dry_run {
                "would continue on"
            } else {
                "resumed on"
            };
            format!("{label}  {verb} {lane}  {old_id}")
        }
        "queued" => format!("{label}  queued on {lane}  {new_id}"),
        "running" => format!("{label}  running  {old_id}  (left alone)"),
        "completed" => format!("{label}  completed  {old_id}  (left alone; pass --again to resume)"),
        "already_resuming" => format!("{label}  already resuming  {old_id}"),
        "skipped" => format!("{label}  skipped  {old_id}  ({reason})"),
        "error" => format!("{label}  error  {old_id}  ({err})"),
        _ => format!("{label}  {status}  {old_id}"),
    }
}

pub async fn resume(client: &Client, a: &ResumeArgs) -> Result<Output, CmdError> {
    if a.model.is_some() && a.provider.is_none() {
        return Err(CmdError::new(
            "INVALID_REQUEST",
            "--model requires --provider",
        )
        .details(
            "Pass --provider <P> --model <M>. Allowed lanes: qoder, antigravity (gemini-helium, gemini-4-hydrogen), claude (claude-haiku-5-5 at medium), opencode (models ending in -free).",
        ));
    }
    if a.targets.is_empty() && a.lead.is_none() && !a.all_cut_off {
        return Err(CmdError::new("INVALID_REQUEST", "Nothing to resume")).map_err(|e| {
            e.details(
                "Pass <agent id | run id | workspace> ..., --lead <LEAD>, or --all-cut-off.",
            )
        });
    }
    let mut body = json!({
        "targets": a.targets,
        "allCutOff": a.all_cut_off,
        "dryRun": a.dry_run,
        "again": a.again,
    });
    if let Some(lead) = &a.lead {
        body["lead"] = json!(lead);
    }
    if let Some(provider) = &a.provider {
        body["provider"] = json!(provider);
    }
    if let Some(model) = &a.model {
        body["model"] = json!(model);
    }
    let v = client.post("/agents/resume", &body).await?;
    let dry_run = v["dryRun"].as_bool().unwrap_or(false);
    let items = v["items"].as_array().cloned().unwrap_or_default();
    let mut lines: Vec<String> = items.iter().map(|i| format_line(i, dry_run)).collect();
    if lines.is_empty() {
        lines.push("No matching agents to resume.".to_string());
    } else {
        let started = v["started"].as_array().map(Vec::len).unwrap_or(0);
        let queued = v["queued"].as_array().map(Vec::len).unwrap_or(0);
        if queued > 0 {
            lines.push(format!("{started} started, {queued} queued."));
        }
    }
    Ok(Output {
        text: lines.join("\n"),
        json: Some(v),
    })
}
