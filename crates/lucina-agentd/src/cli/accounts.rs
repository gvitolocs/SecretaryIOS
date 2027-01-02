//! `lagent accounts`: inspect, refresh, add, switch, remove, and list profile directories
//! for Antigravity Google accounts.

use std::io::{BufRead, Write};

use chrono::{DateTime, FixedOffset, Local, Utc};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use super::{table, CmdError, Output};
use crate::client::Client;

#[derive(Args, Debug)]
pub struct AccountsArgs {
    #[command(subcommand)]
    pub command: Option<AccountsCommand>,
}

#[derive(Subcommand, Debug)]
pub enum AccountsCommand {
    /// Refresh usage for every signed-in Antigravity account now
    Refresh,
    /// Sign in a new (or existing) Google account; reads the code from stdin, never an argument
    Add {
        /// Optional display label for the account
        #[arg(long)]
        label: Option<String>,
        /// Re-authenticate an existing account id
        #[arg(long)]
        account_id: Option<String>,
    },
    /// Print `<id> <profile directory name>` for signed-in, non-held accounts (for `lane`)
    Dirs,
    /// Mark an account as the preferred one when no account is named
    Switch {
        /// Account id
        account_id: String,
    },
    /// Remove an isolated account and its profile directory
    Remove {
        /// Account id
        account_id: String,
    },
}

/// Formats a future time `target` relative to `now` as `"in 3 d 22 h"`, `"in 4 h 12 m"`, or `"in 5 m"`.
pub fn format_relative_in(target: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = target.signed_duration_since(now).num_seconds();
    if secs <= 0 {
        return "now".into();
    }
    let total_mins = secs / 60;
    let total_hours = secs / 3600;
    let days = total_hours / 24;
    let hours = total_hours % 24;
    let mins = total_mins % 60;
    if days > 0 {
        format!("in {days} d {hours} h")
    } else if hours > 0 {
        format!("in {hours} h {mins} m")
    } else {
        format!("in {} m", mins.max(1))
    }
}

/// Formats an RFC 3339 timestamp in the host timezone `offset`, alongside its relative countdown.
pub fn format_renewal_cell(
    reset_time: Option<&str>,
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> String {
    let Some(raw) = reset_time.map(str::trim).filter(|s| !s.is_empty()) else {
        return "-".into();
    };
    let Ok(dt) = DateTime::parse_from_rfc3339(raw) else {
        return raw.to_string();
    };
    let utc = dt.with_timezone(&Utc);
    let local = utc.with_timezone(&offset);
    let rel = format_relative_in(utc, now);
    format!("{} ({rel})", local.format("%Y-%m-%d %H:%M"))
}

fn find_bucket<'a>(acc: &'a Value, id: &str) -> Option<&'a Value> {
    acc["usage"]["groups"]
        .as_array()?
        .iter()
        .filter_map(|g| g["buckets"].as_array())
        .flatten()
        .find(|b| b["id"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(id)))
}

/// Renders one bucket's remaining percentage (or `disabled` / `-`).
pub fn format_bucket_left(bucket: Option<&Value>) -> String {
    let Some(b) = bucket else {
        return "-".into();
    };
    if b["disabled"].as_bool().unwrap_or(false) {
        return "disabled".into();
    }
    match b["remainingFraction"].as_f64() {
        Some(f) => format!("{}%", (f.clamp(0.0, 1.0) * 100.0).round() as i64),
        None => "-".into(),
    }
}

fn account_state_cell(acc: &Value, now: DateTime<Utc>, offset: FixedOffset) -> String {
    if !acc["signedIn"].as_bool().unwrap_or(false) {
        return "signed out".into();
    }
    let mut parts = Vec::new();
    if let Some(held) = acc.get("held").filter(|h| h.is_object()) {
        let until = held["until"].as_str();
        let rel = format_renewal_cell(until, now, offset);
        parts.push(format!("held until {rel}"));
    } else {
        let mut base = "free".to_string();
        if acc["preferred"].as_bool().unwrap_or(false) {
            base.push_str(" (preferred)");
        }
        parts.push(base);
    }
    if acc["isHostProfile"].as_bool().unwrap_or(false) {
        parts.push("host".into());
    }
    if acc["usage"]["stale"].as_bool().unwrap_or(false) {
        parts.push("stale".into());
    }
    parts.join(", ")
}

/// Renders the `lagent accounts` table in the host's timezone `offset` at clock `now`.
pub fn render_accounts_table(v: &Value, now: DateTime<Utc>, offset: FixedOffset) -> String {
    let accounts = v["accounts"].as_array().cloned().unwrap_or_default();
    let rows: Vec<Vec<String>> = accounts
        .iter()
        .map(|acc| {
            let label = acc["label"]
                .as_str()
                .or_else(|| acc["id"].as_str())
                .unwrap_or("-")
                .to_string();
            let wk = find_bucket(acc, "gemini-weekly");
            let fh = find_bucket(acc, "gemini-5h");
            let week_left = format_bucket_left(wk);
            let week_renews =
                format_renewal_cell(wk.and_then(|b| b["resetTime"].as_str()), now, offset);
            let five_h_left = format_bucket_left(fh);
            let five_h_renews =
                format_renewal_cell(fh.and_then(|b| b["resetTime"].as_str()), now, offset);
            let running_count = acc["running"]["count"]
                .as_u64()
                .or_else(|| acc["running"].as_u64())
                .unwrap_or(0);
            let running = if running_count == 0 {
                "0".into()
            } else {
                let titles: Vec<&str> = acc["running"]["agents"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|a| a["title"].as_str().or_else(|| a["id"].as_str()))
                    .take(2)
                    .collect();
                if titles.is_empty() {
                    running_count.to_string()
                } else {
                    format!("{running_count} ({})", titles.join(", "))
                }
            };
            let state = account_state_cell(acc, now, offset);
            vec![
                label,
                week_left,
                week_renews,
                five_h_left,
                five_h_renews,
                running,
                state,
            ]
        })
        .collect();
    let mut text = table(
        &[
            "LABEL",
            "WEEK LEFT",
            "WEEK RENEWS",
            "5H LEFT",
            "5H RENEWS",
            "RUNNING",
            "STATE",
        ],
        &rows,
    );
    if let Some(summary) = v.get("summary").filter(|s| s.is_object()) {
        let free = summary["freeNow"].as_u64().unwrap_or(0);
        let total = summary["total"].as_u64().unwrap_or(accounts.len() as u64);
        let mut line = format!("\n{free} of {total} accounts free");
        if let Some(earliest) = summary["earliestRenewal"].as_str() {
            line.push_str(&format!(
                "; earliest renewal {}",
                format_renewal_cell(Some(earliest), now, offset)
            ));
        }
        text.push_str(&line);
    }
    text
}

/// Formats `lagent accounts dirs`: `<id> <profile directory name>` for signed-in, non-held accounts.
pub fn format_account_dirs(v: &Value) -> (String, Value) {
    let mut lines = Vec::new();
    let mut json_items = Vec::new();
    for acc in v["accounts"].as_array().into_iter().flatten() {
        let signed_in = acc["signedIn"].as_bool().unwrap_or(false);
        let held = acc.get("held").is_some_and(|h| h.is_object());
        if !signed_in || held {
            continue;
        }
        let Some(id) = acc["id"].as_str() else {
            continue;
        };
        let Some(dir) = acc["appDataDir"].as_str() else {
            continue;
        };
        lines.push(format!("{id} {dir}"));
        json_items.push(json!({"id": id, "appDataDir": dir}));
    }
    (lines.join("\n"), Value::Array(json_items))
}

pub async fn accounts(client: &Client, args: &AccountsArgs) -> Result<Output, CmdError> {
    let now = Utc::now();
    let offset = *Local::now().offset();
    match &args.command {
        None => {
            let v = client.get("/providers/antigravity/accounts").await?;
            Ok(Output {
                text: render_accounts_table(&v, now, offset),
                json: Some(v),
            })
        }
        Some(AccountsCommand::Refresh) => {
            let v = client
                .post("/providers/antigravity/accounts/refresh", &json!({}))
                .await?;
            Ok(Output {
                text: render_accounts_table(&v, now, offset),
                json: Some(v),
            })
        }
        Some(AccountsCommand::Dirs) => {
            let v = client.get("/providers/antigravity/accounts").await?;
            let (text, items) = format_account_dirs(&v);
            Ok(Output {
                text,
                json: Some(items),
            })
        }
        Some(AccountsCommand::Add { label, account_id }) => {
            let started = client
                .post(
                    "/providers/antigravity/accounts/login",
                    &json!({ "label": label, "accountId": account_id }),
                )
                .await?;
            let login_id = started["loginId"]
                .as_str()
                .ok_or_else(|| CmdError::new("BAD_RESPONSE", "login response missing loginId"))?;
            let auth_url = started["authUrl"].as_str().unwrap_or_default();
            let instructions = started["instructions"].as_str().unwrap_or_default();
            let mut err = std::io::stderr();
            let _ = writeln!(err, "{instructions}\n\n{auth_url}\n");
            let _ = write!(err, "Authorization code or callback URL: ");
            let _ = err.flush();
            let mut code = String::new();
            std::io::stdin()
                .lock()
                .read_line(&mut code)
                .map_err(|e| CmdError::new("STDIN_READ_FAILED", e.to_string()))?;
            let code = code.trim();
            if code.is_empty() {
                return Err(CmdError::new(
                    "EMPTY_CODE",
                    "No authorization code or callback URL was provided on stdin",
                ));
            }
            let done = client
                .post(
                    &format!("/providers/antigravity/accounts/login/{login_id}/complete"),
                    &json!({ "code": code }),
                )
                .await?;
            let acc = &done["account"];
            let id = acc["id"].as_str().unwrap_or("-");
            let lbl = acc["label"].as_str().unwrap_or(id);
            let email = acc["email"].as_str().unwrap_or("-");
            Ok(Output {
                text: format!("Signed in Antigravity account {lbl} ({id}, {email})"),
                json: Some(done),
            })
        }
        Some(AccountsCommand::Switch { account_id }) => {
            let v = client
                .post(
                    "/providers/antigravity/accounts/switch",
                    &json!({ "accountId": account_id }),
                )
                .await?;
            Ok(Output {
                text: format!("Preferred Antigravity account set to {account_id}"),
                json: Some(v),
            })
        }
        Some(AccountsCommand::Remove { account_id }) => {
            let v = client
                .request(
                    "DELETE",
                    &format!("/providers/antigravity/accounts/{account_id}"),
                    None,
                )
                .await?;
            Ok(Output {
                text: format!("Removed Antigravity account {account_id}"),
                json: Some(v),
            })
        }
    }
}
