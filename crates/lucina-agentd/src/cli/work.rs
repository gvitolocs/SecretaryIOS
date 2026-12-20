//! `lagent work …`: delegated worker runs that go through `lane` ([`crate::manager::work`]).
//! Starting one needs the owner's socket; listing and waiting do not change anything.

use std::io::Read;
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use lucina_agents::work::{CostClass, Priority, WorkState};
use serde_json::{json, Value};

use super::{pipe, s, table, CmdError, Output};
use crate::client::{Client, ClientError};

/// How long one wait request holds on before `lagent work wait` asks again.
const WAIT_CHUNK_SECS: u64 = 300;

#[derive(Subcommand, Debug)]
pub enum WorkCommand {
    /// Start a worker run through `lane`; it belongs to a lead
    Start(Box<StartArgs>),
    /// Every lead's runs, newest work first
    Ls(LsArgs),
    /// One run with every field
    Show {
        /// The work id (`wk-…`)
        id: String,
    },
    /// Wait for a run to end; the exit code says how it ended: 0 done or verified, 1 failed,
    /// 3 all lanes exhausted, 4 dirty after quota, 5 still going at the timeout, 6 ended with
    /// jobs queued, 7 ended dirty, 8 ended empty, 9 lost, 10 stopped (`lane stop`), 11 suspended
    /// (it lost its host: `lagent work resume`)
    Wait(WaitArgs),
    /// Take up a run that lost its host: on the host again when it is back, or on nezopt
    Resume {
        /// The work id
        id: String,
        /// Rerun the brief on nezopt through lane, from whatever the host had committed
        #[arg(long)]
        here: bool,
        /// With --here: rerun even though the host says its Qoder is still running
        #[arg(long, requires = "here")]
        force: bool,
    },
}

#[derive(Args, Debug)]
pub struct StartArgs {
    /// The lead code of the chat that owns the run (two capital letters, registered with `lagent id lead add`)
    #[arg(long)]
    pub lead: String,
    /// The change the run works for (`LA-C004`; `lagent id new change`); it belongs to the lead
    #[arg(long)]
    pub change: Option<String>,
    /// A short name for the run; it ends up in the run's lane id (`la-r023-ids-writer`)
    #[arg(long)]
    pub name: Option<String>,
    /// The chat that starts the run (default: $LAGENT_SESSION, $CLAUDE_CODE_HOST_SESSION_ID, $CLAUDE_CODE_SESSION_ID; may be absent)
    #[arg(long)]
    pub session: Option<String>,
    /// Who runs first when the host is busy: owner, high, normal or backlog
    #[arg(long, default_value = "normal")]
    pub priority: String,
    /// light: the worker reads, reviews or measures and never builds (its cargo calls are refused
    /// by lane and it needs --expect); build: it compiles or tests. The default is light, the same
    /// as a plain `lane run`: a worker that builds passes --cost build.
    #[arg(long, default_value = "light")]
    pub cost: String,
    /// The lane to run (one of --lane and --chain)
    #[arg(long, conflicts_with = "chain")]
    pub lane: Option<String>,
    /// The lane category to run through (one of --lane and --chain)
    #[arg(long)]
    pub chain: Option<String>,
    /// The directory the worker runs in
    #[arg(long)]
    pub workspace: String,
    /// A command that checks the result (run by lane after the worker ends)
    #[arg(long)]
    pub verify: Option<String>,
    /// A file, relative to the workspace, that the run must produce
    #[arg(long)]
    pub expect: Option<String>,
    /// A short name for the run
    #[arg(long)]
    pub title: Option<String>,
    /// The spec file (default: read the spec from stdin)
    #[arg(long)]
    pub spec: Option<String>,
    /// Run it on this host of the host table (only with --lane qoder); a host that is offline
    /// or full leaves the run on nezopt, and the note says so
    #[arg(long)]
    pub host: Option<String>,
    /// The run's timeout on the host, in seconds (default: the host's)
    #[arg(long)]
    pub timeout: Option<u64>,
}

#[derive(Args, Debug)]
pub struct LsArgs {
    /// Only this lead's runs
    #[arg(long)]
    pub lead: Option<String>,
    /// Leave out the runs that were started with `lane` directly
    #[arg(long)]
    pub no_direct: bool,
    /// Include runs that ended more than a day ago
    #[arg(long)]
    pub old: bool,
}

#[derive(Args, Debug)]
pub struct WaitArgs {
    /// The work id (`wk-…`)
    pub id: String,
    /// Give up after this many seconds (exit code 5 while the run is still going)
    #[arg(long, default_value_t = 10800)]
    pub timeout: u64,
}

/// The session: the first of the session variables that is set.
fn session_from_env() -> Option<String> {
    [
        "LAGENT_SESSION",
        "CLAUDE_CODE_HOST_SESSION_ID",
        "CLAUDE_CODE_SESSION_ID",
    ]
    .into_iter()
    .filter_map(|k| std::env::var(k).ok())
    .map(|v| v.trim().to_string())
    .find(|v| !v.is_empty())
}

fn invalid(message: impl Into<String>) -> CmdError {
    CmdError {
        code: "INVALID_OPTIONS".into(),
        message: message.into(),
        details: None,
    }
}

fn api(e: ClientError) -> CmdError {
    e.into()
}

/// `<lead>: N running, N queued, N ended, N empty`, then `, N lost` when N > 0.
pub(super) fn lead_header(l: &Value) -> String {
    let n = |k: &str| l[k].as_u64().unwrap_or(0);
    let lost = match n("lost") {
        0 => String::new(),
        c => format!(", {c} lost"),
    };
    format!(
        "{}: {} running, {} queued, {} ended, {} empty{lost}",
        s(&l["lead"]),
        n("running"),
        n("queued"),
        n("ended"),
        n("empty")
    )
}

/// One line per configured host (LA-C088): `host s20: online (probed 12s ago), 1/2 runs`.
pub(super) fn host_line(h: &Value) -> String {
    let probe = match (h["online"].as_bool(), h["probedAt"].as_str()) {
        (Some(on), Some(at)) => format!(
            "{} (probed {} ago)",
            if on { "online" } else { "offline" },
            age(at)
        ),
        _ => "not probed yet".to_string(),
    };
    format!(
        "host {}: {probe}, {}/{} runs",
        s(&h["name"]),
        h["runs"].as_u64().unwrap_or(0),
        h["maxRuns"].as_u64().unwrap_or(0)
    )
}

/// The host lines of a `GET /work` answer; none without a host table.
fn host_lines(v: &Value) -> Vec<String> {
    v["hosts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(host_line)
        .collect()
}

/// Where a run is: its host, or the coordinator (`LUCINA_AGENTD_COORDINATOR`, else nezopt).
fn where_of(j: &Value) -> String {
    j["host"]
        .as_str()
        .filter(|h| !h.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            std::env::var("LUCINA_AGENTD_COORDINATOR")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "nezopt".into())
        })
}

/// An unfinished job whose runner is gone.
fn runner_lost(j: &Value) -> bool {
    j["runnerLost"] == true
        && j["state"]
            .as_str()
            .is_some_and(|s| matches!(s, "starting" | "queued" | "running"))
}

/// A short age, `5m`, `3h`, `2d`, for an RFC 3339 time.
fn age(iso: &str) -> String {
    let Ok(then) = chrono::DateTime::parse_from_rfc3339(iso) else {
        return String::new();
    };
    let secs = (chrono::Utc::now() - then.with_timezone(&chrono::Utc))
        .num_seconds()
        .max(0);
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// A finished job that agentd started, whose `empty` could not be decided.
fn emptiness_unknown(j: &Value) -> bool {
    // A suspended run has not ended: it is resumable (LA-C088).
    let finished = j["state"]
        .as_str()
        .is_some_and(|s| !matches!(s, "starting" | "queued" | "running" | "suspended"));
    finished && j["empty"].is_null() && j["direct"] != true
}

fn job_row(j: &Value) -> Vec<String> {
    let lane = [&j["finalLane"], &j["lane"], &j["chain"]]
        .into_iter()
        .find_map(|v| v.as_str().filter(|x| !x.is_empty()))
        .unwrap_or_default();
    let workspace = text(&j["workspace"])
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string();
    vec![
        s(&j["id"]),
        if runner_lost(j) {
            format!("{}(lost)", s(&j["state"]))
        } else {
            s(&j["state"])
        },
        s(&j["priority"]),
        s(&j["cost"]),
        lane.to_string(),
        j["queuePosition"]
            .as_u64()
            .map(|q| q.to_string())
            .unwrap_or_default(),
        age(text(&j["createdAt"])),
        if j["empty"] == true {
            "empty".to_string()
        } else if emptiness_unknown(j) {
            "?".to_string()
        } else {
            String::new()
        },
        workspace,
        text(&j["note"]).chars().take(60).collect(),
    ]
}

/// An id as listed; a job without one (a run `lane` has no ids for) shows `-`.
fn ident(v: &Value) -> String {
    v.as_str()
        .filter(|x| !x.is_empty())
        .unwrap_or("-")
        .to_string()
}

fn list_text(leads: &[Value]) -> String {
    if leads.is_empty() {
        return "No work jobs.".into();
    }
    leads
        .iter()
        .map(|l| {
            let rows: Vec<Vec<String>> = l["jobs"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .map(|j| {
                    // The run and the change come first; the rest is the old row.
                    let mut row = vec![ident(&j["runId"]), ident(&j["change"]), where_of(j)];
                    row.extend(job_row(j));
                    row
                })
                .collect();
            let t = table(
                &[
                    "RUN",
                    "CHANGE",
                    "WHERE",
                    "ID",
                    "STATE",
                    "PRI",
                    "COST",
                    "LANE",
                    "QUEUE",
                    "AGE",
                    "EMPTY",
                    "WORKSPACE",
                    "NOTE",
                ],
                &rows,
            );
            format!("{}\n{t}", lead_header(l))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Every field of a job, one per line.
fn show_text(job: &Value) -> String {
    let Some(map) = job.as_object() else {
        return s(job);
    };
    let width = map.keys().map(|k| k.len()).max().unwrap_or(0);
    let lost =
        runner_lost(job).then(|| "runner lost: yes (resume or dismiss it with lane)".to_string());
    map.iter()
        .map(|(k, v)| {
            let shown = if k == "empty" && emptiness_unknown(job) {
                "unknown (no git heads and no expected file)".to_string()
            } else if v.is_null() {
                "-".to_string()
            } else {
                s(v)
            };
            format!("{k:<width$}  {shown}")
        })
        .chain(lost)
        .collect::<Vec<_>>()
        .join("\n")
}

fn show_output(job: Value) -> Output {
    Output {
        text: show_text(&job),
        json: Some(job),
    }
}

fn query_value(v: &str) -> String {
    v.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn read_spec(path: &Option<String>) -> Result<String, CmdError> {
    let spec = match path {
        Some(p) => {
            std::fs::read_to_string(p).map_err(|e| invalid(format!("cannot read {p}: {e}")))?
        }
        None => {
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .map_err(|e| invalid(format!("cannot read the spec from stdin: {e}")))?;
            buf
        }
    };
    if spec.trim().is_empty() {
        return Err(invalid("the spec is empty"));
    }
    Ok(spec)
}

/// The longest `lagent work wait --timeout`: 7 days.
const WAIT_MAX_SECS: u64 = 604_800;

fn capped_timeout(secs: u64) -> u64 {
    secs.min(WAIT_MAX_SECS)
}

/// The exit code of `lagent work start`: 1 when `lane run` failed and the job is `failed`.
fn start_exit_code(state: &str) -> i32 {
    i32::from(state == "failed")
}

/// Prints a final output ourselves when the exit code is not 0 (`render` only knows 0 and 1).
fn print_and_exit(out: &Output, json: bool, code: i32) -> ! {
    match (&out.json, json) {
        (Some(v), true) => println!("{}", serde_json::to_string_pretty(v).unwrap_or_default()),
        _ => println!("{}", out.text),
    }
    std::process::exit(code)
}

pub async fn work(client: &Client, cmd: &WorkCommand, json: bool) -> Result<Output, CmdError> {
    match cmd {
        WorkCommand::Start(a) => {
            let session = a
                .session
                .clone()
                .filter(|v| !v.trim().is_empty())
                .or_else(session_from_env);
            if a.lane.is_none() && a.chain.is_none() {
                return Err(invalid("give --lane <name> or --chain <name>"));
            }
            let priority: Priority = a.priority.parse().map_err(invalid)?;
            let cost: CostClass = a.cost.parse().map_err(invalid)?;
            let spec = read_spec(&a.spec)?;
            let workspace = std::path::absolute(&a.workspace)
                .map_err(|e| invalid(format!("bad --workspace {}: {e}", a.workspace)))?
                .display()
                .to_string();
            let body = json!({
                "lead": a.lead, "change": a.change.as_deref().unwrap_or_default(), "name": a.name,
                "session": session,
                "priority": priority, "cost": cost, "lane": a.lane, "chain": a.chain,
                "workspace": pipe::host_path(&workspace), "verify": a.verify, "expect": a.expect,
                "title": a.title, "spec": spec, "host": a.host, "timeoutSecs": a.timeout,
            });
            let job = client.post("/work", &body).await.map_err(api)?;
            let code = start_exit_code(job["state"].as_str().unwrap_or_default());
            let text = format!("{} {}", s(&job["id"]), s(&job["state"]));
            let out = Output {
                text,
                json: Some(job),
            };
            match code {
                0 => Ok(out),
                code => print_and_exit(&out, json, code),
            }
        }
        WorkCommand::Ls(a) => {
            let mut q = vec![format!("direct={}", !a.no_direct), format!("old={}", a.old)];
            if let Some(l) = &a.lead {
                q.push(format!("lead={}", query_value(l)));
            }
            let v = client
                .get(&format!("/work?{}", q.join("&")))
                .await
                .map_err(api)?;
            let (problems, code) = ls_problems(&v);
            for p in &problems {
                eprintln!("{p}");
            }
            let leads = v["leads"].as_array().cloned().unwrap_or_default();
            let mut text = host_lines(&v);
            text.push(list_text(&leads));
            let out = Output {
                text: text.join("\n\n"),
                json: Some(v),
            };
            match code {
                0 => Ok(out),
                code => print_and_exit(&out, json, code),
            }
        }
        WorkCommand::Show { id } => Ok(show_output(
            client.get(&format!("/work/{id}")).await.map_err(api)?,
        )),
        WorkCommand::Resume { id, here, force } => Ok(show_output(
            client
                .post(
                    &format!("/work/{id}/resume"),
                    &json!({"here": here, "force": force}),
                )
                .await
                .map_err(api)?,
        )),
        WorkCommand::Wait(a) => {
            let deadline = Instant::now() + Duration::from_secs(capped_timeout(a.timeout));
            let job = loop {
                let left = deadline.saturating_duration_since(Instant::now()).as_secs();
                let job = client
                    .post(
                        &format!("/work/{}/wait", a.id),
                        &json!({"timeoutSecs": left.min(WAIT_CHUNK_SECS)}),
                    )
                    .await
                    .map_err(api)?;
                let state: WorkState =
                    serde_json::from_value(job["state"].clone()).unwrap_or(WorkState::Running);
                if state.is_terminal() || left == 0 {
                    break job;
                }
            };
            let state: WorkState =
                serde_json::from_value(job["state"].clone()).unwrap_or(WorkState::Running);
            let out = show_output(job);
            match state.wait_exit_code() {
                0 => Ok(out),
                code => print_and_exit(&out, json, code),
            }
        }
    }
}

/// What is wrong with a listing, as stderr lines, and the exit code of `lagent work ls`:
/// 2 when the daemon sent a warning or a listed job's `lane status` could not be read.
fn ls_problems(v: &Value) -> (Vec<String>, i32) {
    let mut lines = Vec::new();
    if let Some(w) = v["warning"].as_str() {
        lines.push(format!("warning: {w}"));
    }
    let unreadable = v["jobs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|j| j["statusErrors"].as_u64().unwrap_or(0) > 0)
        .count();
    if unreadable > 0 {
        lines.push(format!(
            "{unreadable} job(s) whose lane status could not be read"
        ));
    }
    let code = if lines.is_empty() { 0 } else { 2 };
    (lines, code)
}

/// The `WORK` part of `lagent board`: one header line per lead, and the daemon's warning when
/// it has one. Empty when the daemon has no work route.
pub async fn board_section(client: &Client) -> Option<String> {
    let v = client.get("/work").await.ok()?;
    let leads = v["leads"].as_array()?;
    let mut lines: Vec<String> = host_lines(&v);
    lines.extend(leads.iter().map(lead_header));
    if let Some(w) = v["warning"].as_str() {
        lines.push(format!("warning: {w}"));
    }
    Some(format!(
        "WORK\n{}",
        if lines.is_empty() {
            "none".to_string()
        } else {
            lines.join("\n")
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_huge_timeout_is_capped() {
        assert_eq!(capped_timeout(10), 10);
        assert_eq!(capped_timeout(604_800), 604_800);
        assert_eq!(capped_timeout(u64::MAX), 604_800);
        // Adding the capped value to the clock does not overflow.
        let _ = Instant::now() + Duration::from_secs(capped_timeout(u64::MAX));
    }

    #[test]
    fn a_failed_start_exits_1() {
        assert_eq!(start_exit_code("failed"), 1);
        assert_eq!(start_exit_code("starting"), 0);
        assert_eq!(start_exit_code(""), 0);
    }

    /// A run `lane` stopped is printed by its own word and `lagent work wait` exits 10 for it.
    #[test]
    fn a_stopped_run_prints_and_waits_with_exit_10() {
        assert_eq!(WorkState::Stopped.as_str(), "stopped");
        assert_eq!(WorkState::Stopped.wait_exit_code(), 10);
        // The board and `--json` carry the state under that same word.
        assert_eq!(
            serde_json::to_value(WorkState::Stopped).unwrap(),
            json!("stopped")
        );
        let row = job_row(&json!({
            "id": "wk-1", "state": WorkState::Stopped.as_str(), "priority": "normal", "cost": "build",
            "lane": "qoder", "finalLane": null, "chain": null, "queuePosition": null,
            "createdAt": "2026-12-01T12:00:00Z", "empty": null, "workspace": "/w", "note": null
        }));
        assert_eq!(row[1], "stopped");
        assert!(show_text(&json!({"state": WorkState::Stopped.as_str()})).contains("stopped"));
    }

    #[test]
    fn header_line() {
        let l = json!({"lead": "chat-1", "running": 2, "queued": 1, "ended": 5, "empty": 0});
        assert_eq!(
            lead_header(&l),
            "chat-1: 2 running, 1 queued, 5 ended, 0 empty"
        );
    }

    #[test]
    fn row_picks_the_lane_and_cuts_the_note() {
        let j = json!({
            "id": "wk-1", "state": "running", "priority": "normal", "cost": "build", "lane": "qoder", "chain": null,
            "finalLane": null, "queuePosition": 2, "createdAt": "2020-01-01T00:00:00Z", "empty": null,
            "workspace": "/home/nez/x/repo/", "note": "n".repeat(100)
        });
        let r = job_row(&j);
        assert_eq!(r[4], "qoder");
        assert_eq!(r[5], "2");
        assert_eq!(r[7], "");
        assert_eq!(job_row(&json!({"empty": true}))[7], "empty");
        // A finished job whose emptiness is unknown shows `?`; a running or direct one stays blank.
        assert_eq!(
            job_row(&json!({"state": "verified", "empty": null}))[7],
            "?"
        );
        assert_eq!(
            job_row(&json!({"state": "verified", "empty": false}))[7],
            ""
        );
        assert_eq!(
            job_row(&json!({"state": "verified", "empty": null, "direct": true}))[7],
            ""
        );
        let shown = show_text(&json!({"state": "done", "empty": null}));
        assert!(
            shown.contains("unknown (no git heads and no expected file)"),
            "{shown}"
        );
        assert_eq!(r[8], "repo");
        assert_eq!(r[9].len(), 60);
        assert!(r[6].ends_with('d'));
        let c = json!({"chain": "deep", "finalLane": "zen"});
        assert_eq!(job_row(&c)[4], "zen");
        assert_eq!(job_row(&json!({"chain": "deep"}))[4], "deep");
    }

    #[test]
    fn a_warning_or_an_unreadable_status_exits_2() {
        let clean = json!({"leads": [], "jobs": [{"statusErrors": 0}], "warning": null});
        assert_eq!(ls_problems(&clean), (vec![], 0));
        let warned =
            json!({"jobs": [], "warning": "1 of 3 lane rows could not be read: line 2: x"});
        let (lines, code) = ls_problems(&warned);
        assert_eq!(code, 2);
        assert_eq!(
            lines,
            ["warning: 1 of 3 lane rows could not be read: line 2: x"]
        );
        let stuck =
            json!({"jobs": [{"statusErrors": 3}, {"statusErrors": 1}, {}], "warning": null});
        let (lines, code) = ls_problems(&stuck);
        assert_eq!(code, 2);
        assert_eq!(lines, ["2 job(s) whose lane status could not be read"]);
    }

    #[test]
    fn query_values_are_escaped() {
        assert_eq!(query_value("a b&c"), "a%20b%26c");
        assert_eq!(query_value("direct:x-1"), "direct%3Ax-1");
    }

    #[test]
    fn show_lists_every_field() {
        let t = show_text(&json!({"id": "wk-1", "note": null, "dirtyFiles": 3}));
        assert!(t.contains("id") && t.contains("wk-1"));
        assert!(t.lines().any(|l| l.starts_with("note") && l.ends_with('-')));
        assert_eq!(t.lines().count(), 3);
    }

    #[test]
    fn a_lost_runner_shows_in_the_state_the_header_and_show() {
        let lost = json!({"id": "wk-1", "state": "queued", "runnerLost": true});
        assert_eq!(job_row(&lost)[1], "queued(lost)");
        assert_eq!(
            job_row(&json!({"state": "running", "runnerLost": true}))[1],
            "running(lost)"
        );
        assert_eq!(
            job_row(&json!({"state": "starting", "runnerLost": true}))[1],
            "starting(lost)"
        );
        assert_eq!(
            job_row(&json!({"state": "queued", "runnerLost": false}))[1],
            "queued"
        );
        // A finished job is not marked.
        assert_eq!(
            job_row(&json!({"state": "failed", "runnerLost": true}))[1],
            "failed"
        );
        assert!(show_text(&lost)
            .lines()
            .any(|l| l == "runner lost: yes (resume or dismiss it with lane)"));
        assert!(
            !show_text(&json!({"id": "wk-1", "state": "queued", "runnerLost": false}))
                .contains("runner lost")
        );
        let head = |lost: u64| {
            lead_header(
                &json!({"lead": "a", "running": 1, "queued": 2, "ended": 3, "empty": 4, "lost": lost}),
            )
        };
        assert_eq!(head(0), "a: 1 running, 2 queued, 3 ended, 4 empty");
        assert_eq!(head(2), "a: 1 running, 2 queued, 3 ended, 4 empty, 2 lost");
    }

    #[test]
    fn show_has_a_scope_line() {
        let t = show_text(&json!({"id": "wk-1", "scope": "lucina-work-wk-1"}));
        assert!(t
            .lines()
            .any(|l| l.starts_with("scope") && l.ends_with("lucina-work-wk-1")));
        let t = show_text(&json!({"id": "wk-1", "scope": null}));
        assert!(t
            .lines()
            .any(|l| l.starts_with("scope") && l.ends_with('-')));
    }

    #[test]
    fn a_lost_runner_shows_in_the_state_the_header_and_show_ids() {
        let queued = json!({"id": "x", "state": "queued", "runnerLost": true});
        assert_eq!(job_row(&queued)[1], "queued(lost)");
        let running = json!({"state": "running", "runnerLost": true});
        assert_eq!(job_row(&running)[1], "running(lost)");
        // A finished run, or one whose runner is fine, shows its plain state.
        assert_eq!(
            job_row(&json!({"state": "failed", "runnerLost": true}))[1],
            "failed"
        );
        assert_eq!(
            job_row(&json!({"state": "queued", "runnerLost": false}))[1],
            "queued"
        );
        let l = json!({"lead": "PK", "running": 1, "queued": 1, "ended": 0, "empty": 0, "lost": 2});
        assert_eq!(
            lead_header(&l),
            "PK: 1 running, 1 queued, 0 ended, 0 empty, 2 lost"
        );
        let shown = show_text(&queued);
        assert!(
            shown.ends_with("runner lost: yes (resume or dismiss it with lane)"),
            "{shown}"
        );
        assert!(!show_text(&json!({"state": "queued"})).contains("runner lost"));
    }

    #[test]
    fn the_list_has_the_run_and_the_change_first() {
        let leads = vec![json!({
            "lead": "LA", "running": 0, "queued": 1, "ended": 0, "empty": 0,
            "jobs": [
                {"id": "la-r001-x", "runId": "LA-R001", "change": "LA-C001", "state": "queued", "runnerLost": true},
                {"id": "zz-direct", "state": "running"}
            ]
        })];
        let t = list_text(&leads);
        let mut lines = t.lines();
        assert_eq!(
            lines.next(),
            Some("LA: 0 running, 1 queued, 0 ended, 0 empty")
        );
        let head = lines.next().unwrap();
        assert!(head.starts_with("RUN"), "{head}");
        assert!(head.contains("CHANGE") && head.contains("ID"), "{head}");
        let first = lines.next().unwrap();
        assert!(first.starts_with("LA-R001"), "{first}");
        assert!(
            first.contains("LA-C001") && first.contains("queued(lost)"),
            "{first}"
        );
        let second = lines.next().unwrap();
        assert!(second.starts_with("-"), "{second}");
    }

    #[test]
    fn a_host_line_says_the_probe_and_the_runs() {
        let at = chrono::Utc::now().to_rfc3339();
        let on = json!({"name": "s20", "online": true, "probedAt": at, "runs": 1, "maxRuns": 2});
        assert!(
            host_line(&on).starts_with("host s20: online (probed "),
            "{}",
            host_line(&on)
        );
        assert!(
            host_line(&on).ends_with("ago), 1/2 runs"),
            "{}",
            host_line(&on)
        );
        let off =
            json!({"name": "surya", "online": false, "probedAt": at, "runs": 0, "maxRuns": 2});
        assert!(host_line(&off).starts_with("host surya: offline (probed "));
        let never =
            json!({"name": "s20", "online": null, "probedAt": null, "runs": 0, "maxRuns": 2});
        assert_eq!(host_line(&never), "host s20: not probed yet, 0/2 runs");
        // No host table: no lines, and `lagent work ls` reads as it always did.
        assert!(host_lines(&json!({"leads": []})).is_empty());
    }

    #[test]
    fn the_list_says_where_each_run_is() {
        let leads = vec![json!({
            "lead": "LA", "running": 1, "queued": 0, "ended": 1, "empty": 0,
            "jobs": [
                {"id": "la-r001-x", "runId": "LA-R001", "change": "LA-C001", "state": "running", "host": "s20"},
                {"id": "la-r002-y", "runId": "LA-R002", "change": "LA-C001", "state": "suspended", "host": "s20", "empty": null},
                {"id": "la-r003-z", "runId": "LA-R003", "change": "LA-C001", "state": "done", "host": null}
            ]
        })];
        let t = list_text(&leads);
        let lines: Vec<&str> = t.lines().collect();
        assert!(lines[1].contains("WHERE"), "{t}");
        assert!(lines[2].contains(" s20 "), "{t}");
        assert!(
            lines[3].contains("suspended") && !lines[3].contains('?'),
            "{t}"
        );
        assert!(lines[4].contains(" nezopt "), "{t}");
        assert_eq!(WorkState::Suspended.wait_exit_code(), 11);
    }
}
