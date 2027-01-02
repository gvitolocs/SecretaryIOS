//! `lagent workspace join-duplicates` (TC-C107): dry run by default; `--apply` backs up
//! the store beside itself and joins duplicate active workspaces of the same folder.

use serde_json::{json, Value};

use super::{table, CmdError, Output};
use crate::client::{Client, ClientError};

pub async fn join_duplicates(
    client: &Client,
    apply: bool,
    dry_run: bool,
) -> Result<Output, CmdError> {
    if apply && dry_run {
        return Err(CmdError::new(
            "INVALID_OPTIONS",
            "--apply and --dry-run cannot be combined",
        ));
    }
    let body = json!({ "apply": apply, "dryRun": !apply });
    let v = client
        .post("/workspaces/join-duplicates", &body)
        .await
        .map_err(|e| match e {
            ClientError::Api { message, .. } => {
                CmdError::new("WORKSPACE_JOIN_FAILED", message)
            }
            other => other.into(),
        })?;

    let mut lines = Vec::new();
    let is_dry = v["dryRun"].as_bool().unwrap_or(true);
    if let Some(backup) = v["backup"].as_str() {
        lines.push(format!("backup: {backup}"));
    }
    let joined = v["joined"].as_array().cloned().unwrap_or_default();
    let skipped = v["skipped"].as_array().cloned().unwrap_or_default();

    if joined.is_empty() && skipped.is_empty() {
        return Ok(Output {
            text: "no duplicate active workspaces".into(),
            json: Some(v),
        });
    }

    if !joined.is_empty() {
        let rows: Vec<Vec<String>> = joined
            .iter()
            .map(|g| {
                let m = &g["moved"];
                let summary = format!(
                    "agents={} tasks={} flaws={} jobs={} leases={} sessions={} links={} schedules={} devices={}",
                    m["agents"].as_u64().unwrap_or(0),
                    m["tasks"].as_u64().unwrap_or(0),
                    m["flaws"].as_u64().unwrap_or(0),
                    m["jobs"].as_u64().unwrap_or(0),
                    m["leases"].as_u64().unwrap_or(0),
                    m["sessions"].as_u64().unwrap_or(0),
                    m["links"].as_u64().unwrap_or(0),
                    m["schedules"].as_u64().unwrap_or(0),
                    m["deviceRefs"].as_u64().unwrap_or(0),
                );
                let removed = g["removed"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                vec![
                    super::s(&g["folder"]),
                    super::s(&g["kept"]),
                    super::s(&g["keptReason"]),
                    removed,
                    summary,
                ]
            })
            .collect();
        let verb = if is_dry { "would join" } else { "joined" };
        lines.push(format!(
            "{verb} {} folder(s)\n{}",
            joined.len(),
            table(&["FOLDER", "KEPT", "WHY", "REMOVED", "MOVED"], &rows)
        ));
    }

    if !skipped.is_empty() {
        let rows: Vec<Vec<String>> = skipped
            .iter()
            .map(|g| {
                let ids = g["workspaces"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                let why = g["reasons"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("; ")
                    })
                    .unwrap_or_default();
                vec![super::s(&g["folder"]), ids, why]
            })
            .collect();
        lines.push(format!(
            "left alone {} folder(s)\n{}",
            skipped.len(),
            table(&["FOLDER", "WORKSPACES", "REASON"], &rows)
        ));
    }

    Ok(Output {
        text: lines.join("\n"),
        json: Some(v),
    })
}
