//! `tasks`: Giuseppe's tasks, synced with his Todoist by secretary-server
//! (`/v1/tasks/*`, service token).
//!
//! - `list` (today with the overdue ones, upcoming, inbox, or a search) only
//!   reads.
//! - `add` (Todoist quick add: dates and recurrence in it/en/da, `#Project`,
//!   `@label`, `p1`), `complete` and `reschedule` change only the owner's
//!   own task list and run at once (Todoist gets them within a minute).
//! - `delete` goes through the confirmation flow: it runs only after the
//!   owner's explicit yes (and stays undoable in the app for a while).
//!
//! Configuration: `LUCINA_SECRETARY_SERVER_URL` and
//! `LUCINA_SECRETARY_SERVICE_TOKEN_FILE` (shared with `calendar`).

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use super::calendar::server_of;
use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolEnv, ToolError, ToolResult};

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum Action {
    List,
    Add,
    Complete,
    Reschedule,
    Delete,
}

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum View {
    Today,
    Upcoming,
    Inbox,
    Search,
}

#[derive(Deserialize, JsonSchema)]
struct Args {
    action: Action,
    /// list: today (default: overdue + today), upcoming (7 days), inbox, or search (with `query`).
    view: Option<View>,
    /// list search: words of the title. complete/reschedule/delete: words of the title instead of `id`.
    query: Option<String>,
    /// add: the task in Todoist quick add style, e.g. "15 min shadowing every day", "chiamare Marco domani alle 9 #Lavoro p1".
    text: Option<String>,
    /// complete/reschedule/delete: the task id from list.
    id: Option<String>,
    /// reschedule: YYYY-MM-DD or a phrase (today, tomorrow, next week, domani, i morgen). Without `id`/`query`: every overdue task.
    date: Option<String>,
}

impl Action {
    fn as_str(self) -> &'static str {
        match self {
            Action::List => "list",
            Action::Add => "add",
            Action::Complete => "complete",
            Action::Reschedule => "reschedule",
            Action::Delete => "delete",
        }
    }
}

pub struct TasksTool;

fn server(ctx: &Ctx) -> Result<(String, String), ToolError> {
    server_of(&ctx.env).ok_or_else(|| {
        ToolError::diag(
            "NOT_CONFIGURED",
            "tasks are not configured (LUCINA_SECRETARY_SERVER_URL and LUCINA_SECRETARY_SERVICE_TOKEN_FILE)",
        )
        .with_context(json!({"tool": "tasks"}))
        .with_expected("secretary-server's URL and a readable service token file starting with `svc_`")
        .with_hint("Tasks are off on this host: tell the owner and answer without his task list. Do not retry this call.")
    })
}

async fn send(op: &str, req: reqwest::RequestBuilder) -> Result<Value, ToolError> {
    let resp = req.send().await.map_err(|e| {
        ToolError::diag(
            "UPSTREAM_UNAVAILABLE",
            format!("secretary-server unreachable: {}", e.without_url()),
        )
        .with_context(json!({"tool": "tasks", "op": op}))
        .with_hint("The Secretary server is down or too slow: tell the owner, and retry once later instead of looping.")
    })?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        return Ok(body);
    }
    // engine answers {ok:false, code, error}; the gateway {error:{code,message}}
    let message = body["error"]["message"]
        .as_str()
        .or_else(|| body["error"].as_str())
        .unwrap_or_default();
    let code = super::http_status_code(status.as_u16());
    let mut err = ToolError::diag(
        code,
        if message.is_empty() {
            format!("secretary-server answered {}", status.as_u16())
        } else {
            message.to_owned()
        },
    )
    .with_context(json!({"tool": "tasks", "op": op, "status": status.as_u16()}));
    err = match code {
        "AUTH_REQUIRED" => err.with_hint("Lucina's Secretary service token is refused: tell the owner to fix the Secretary login; do not retry."),
        "NOT_FOUND" => err.with_hint("Call tasks(action=\"list\") to read the task ids, then use one of those."),
        "PRECONDITION_FAILED" => err.with_hint("Call tasks(action=\"list\") for the task's current state: it may be done, gone, or not the owner's to change."),
        "RATE_LIMITED" => err.with_hint("The Secretary server is throttling: wait before the next tasks call; do not loop."),
        "UPSTREAM_UNAVAILABLE" => err.with_hint("Todoist or Secretary server failed to answer: tell the owner, and retry once later."),
        _ => err.with_hint("Tell the owner what Secretary server refused; check tasks(action=\"list\") once before doing anything else."),
    };
    Err(err)
}

/// One task, compact for the model.
fn compact(t: &Value) -> Value {
    let mut o = json!({"id": t["id"], "content": t["content"], "project": t["project_name"]});
    if let Some(d) = t.get("due").filter(|d| d.is_object()) {
        o["due"] = d["date"].clone();
        if let Some(time) = d["time"].as_str() {
            o["time"] = json!(time);
        }
        if d["is_recurring"].as_bool() == Some(true) {
            o["repeats"] = d["string"].clone();
        }
        if d["overdue"].as_bool() == Some(true) {
            o["overdue_days"] = json!(-d["rel_days"].as_i64().unwrap_or(0));
        }
    }
    if let Some(p) = t["priority"].as_u64().filter(|p| *p < 4) {
        o["priority"] = json!(format!("p{p}"));
    }
    if t["labels"].as_array().is_some_and(|l| !l.is_empty()) {
        o["labels"] = t["labels"].clone();
    }
    o
}

fn all_tasks(view: &Value) -> Vec<&Value> {
    fn walk<'a>(t: &'a Value, out: &mut Vec<&'a Value>) {
        out.push(t);
        for c in t["children"].as_array().into_iter().flatten() {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    for g in view["list"]["groups"].as_array().into_iter().flatten() {
        for t in g["tasks"].as_array().into_iter().flatten() {
            walk(t, &mut out);
        }
    }
    out
}

fn fold(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'á' => 'a',
            'è' | 'é' => 'e',
            'ì' | 'í' => 'i',
            'ò' | 'ó' => 'o',
            'ù' | 'ú' => 'u',
            c => c,
        })
        .collect()
}

/// `(id, content)` of tasks whose title has every word of `q`.
fn matches(view: &Value, q: &str) -> Vec<(String, String)> {
    let words: Vec<String> = fold(q).split_whitespace().map(str::to_owned).collect();
    let mut out: Vec<(String, String)> = all_tasks(view)
        .into_iter()
        .filter(|t| {
            let c = fold(t["content"].as_str().unwrap_or(""));
            !words.is_empty() && words.iter().all(|w| c.contains(w.as_str()))
        })
        .map(|t| {
            (
                t["id"].as_str().unwrap_or_default().to_owned(),
                t["content"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

impl TasksTool {
    async fn state(
        base: &str,
        token: &str,
        ctx: &Ctx,
        view: &str,
        query: Option<&str>,
    ) -> Result<Value, ToolError> {
        let mut q = vec![
            ("view", view.to_owned()),
            ("timezone", ctx.env.time_zone.name().to_owned()),
        ];
        if let Some(x) = query {
            q.push(("query", x.to_owned()));
        }
        let v = send(
            view,
            ctx.env
                .http
                .get(format!("{base}/v1/tasks/state"))
                .bearer_auth(token)
                .query(&q),
        )
        .await?;
        Ok(v["view"].clone())
    }

    async fn command(
        base: &str,
        token: &str,
        ctx: &Ctx,
        command: Value,
    ) -> Result<Value, ToolError> {
        let body = json!({
            "op_id": format!("lucina-{}", uuid::Uuid::new_v4()),
            "timezone": ctx.env.time_zone.name(),
            "command": command,
        });
        send(
            command["type"].as_str().unwrap_or("command"),
            ctx.env
                .http
                .post(format!("{base}/v1/tasks/command"))
                .bearer_auth(token)
                .json(&body),
        )
        .await
    }

    /// The task an action is about: `id`, or one title match among today's
    /// and overdue tasks (then all open tasks).
    async fn target(
        base: &str,
        token: &str,
        ctx: &Ctx,
        a: &Args,
        action: &str,
    ) -> Result<(String, String), ToolError> {
        if let Some(id) = a.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if id.len() > 128 || id.chars().any(|c| c.is_control() || c == '/') {
                return Err(ToolError::diag(
                    "INVALID_ARG_VALUE",
                    "id must be a task id from list",
                )
                .with_context(json!({"tool": "tasks", "action": action, "argument": "id"}))
                .with_received(json!({"id": id.chars().take(120).collect::<String>()}))
                .with_expected("the exact `id` string tasks(action=\"list\") prints (digits, no spaces or slashes)")
                .with_hint("Call tasks(action=\"list\") first and copy a task's `id` into this call."));
            }
            return Ok((id.to_owned(), String::new()));
        }
        let q = a
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ToolError::diag(
                    "MISSING_REQUIRED_ARG",
                    format!("tasks {action} needs the task to act on: id or query"),
                )
                .with_context(json!({"tool": "tasks", "action": action}))
                .with_expected("field `id`: a task id from tasks(action=\"list\"), or field `query`: words of its title")
                .with_hint("Call tasks(action=\"list\") and pass the task's `id`, or a few words of its title as `query`.")
            })?;
        let today = Self::state(base, token, ctx, "today", None).await?;
        let mut hits = matches(&today, q);
        if hits.is_empty() {
            let found = Self::state(base, token, ctx, "search", Some(q)).await?;
            hits = matches(&found, q);
        }
        match hits.len() {
            0 => Err(ToolError::diag(
                "NOT_FOUND",
                format!("no open task matches \"{q}\""),
            )
            .with_context(json!({"tool": "tasks", "action": action, "query": q}))
            .with_expected("a task that is still open: a title match, or an id from tasks(action=\"list\")")
            .with_hint(format!("Call tasks(action=\"list\", view=\"upcoming\"), or tasks(action=\"list\", view=\"search\", query=\"{q}\"), and use the id it shows; the task may already be done."))),
            1 => Ok(hits.remove(0)),
            _ => Err(ToolError::diag(
                "AMBIGUOUS_MATCH",
                format!(
                    "several tasks match \"{q}\": {}; ask which one, or use its id",
                    hits.iter()
                        .take(6)
                        .map(|(id, c)| format!("\"{c}\" ({id})"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
            .with_context(json!({"tool": "tasks", "action": action, "query": q}))
            .with_expected("one task: pass its `id` instead of `query`")
            .with_hint(format!("Ask Giuseppe which of those he means, then call tasks(action=\"{action}\", id=\"…\") with that id."))),
        }
    }
}

#[async_trait::async_trait]
impl Tool for TasksTool {
    fn name(&self) -> &'static str {
        "tasks"
    }
    fn description(&self) -> &'static str {
        "Giuseppe's to-do list, synced with his Todoist (his daily routines like \"15 min shadowing\", \"10 min anki\", plus one-off tasks). \
         list: today (overdue first), upcoming, inbox, or search with query. \
         add: one task in Todoist quick add style (dates and repeats in Italian, English or Danish, #Project, @label, p1-p4). \
         complete: mark done by id or by words of the title (\"fatto lo shadowing\" → query \"shadowing\"); a repeating task moves to its next date. \
         reschedule: move a task (id/query) to `date`, or with neither every overdue task. \
         delete: only after Giuseppe's explicit yes."
    }
    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::Local
    }
    /// `list` only reads his tasks; add, complete, reschedule and delete each answer with the doing
    /// of it (`added`, `completed`, `rescheduled`, `deleted` — every failure raises). The sweep of
    /// everything overdue answers with its words instead of a flag, and moved them all.
    fn outcome(&self, _: &Value, output: &Value) -> CallOutcome {
        let done = |k: &str| output[k].as_bool() == Some(true);
        let swept = output["rescheduled"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty());
        if done("added") || done("completed") || done("rescheduled") || swept || done("deleted") {
            CallOutcome::Changed
        } else {
            CallOutcome::Nothing
        }
    }
    fn needs_confirmation(&self, args: &Value) -> bool {
        args.get("action").and_then(Value::as_str) == Some("delete")
    }
    fn summarize(&self, args: &Value) -> String {
        let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("");
        match s("action") {
            "delete" => format!(
                "tasks: delete {}",
                if s("id").is_empty() {
                    s("query")
                } else {
                    s("id")
                }
            ),
            "add" => format!("tasks: add \"{}\"", s("text")),
            other => format!("tasks {other}"),
        }
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: Args = super::args_for("tasks", args)?;
        let action = a.action.as_str();
        let (base, token) = server(ctx)?;
        match a.action {
            Action::List => {
                let view = match a.view.unwrap_or(View::Today) {
                    View::Today => "today",
                    View::Upcoming => "upcoming",
                    View::Inbox => "inbox",
                    View::Search => "search",
                };
                let q = a.query.as_deref().map(str::trim).filter(|s| !s.is_empty());
                if view == "search" && q.is_none() {
                    return Err(ToolError::diag(
                        "MISSING_REQUIRED_ARG",
                        "tasks list with view=\"search\" is missing required argument(s): query",
                    )
                    .with_context(json!({"tool": "tasks", "action": "list", "view": "search"}))
                    .with_expected("field `query`: words of the task title, e.g. \"shadowing\"")
                    .with_hint("Call tasks(action=\"list\", view=\"search\", query=\"…\"), or tasks(action=\"list\") to see today's tasks."));
                }
                let v = Self::state(&base, &token, ctx, view, q).await?;
                let mut groups = Vec::new();
                for g in v["list"]["groups"].as_array().into_iter().flatten() {
                    let tasks: Vec<Value> = g["tasks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(60)
                        .map(compact)
                        .collect();
                    if tasks.is_empty() && view != "today" {
                        continue;
                    }
                    let name = match g["kind"].as_str() {
                        Some("overdue") => "overdue".to_owned(),
                        Some("date") => g["date"].as_str().unwrap_or("").to_owned(),
                        _ => g["title"]
                            .as_str()
                            .filter(|t| !t.is_empty())
                            .unwrap_or("tasks")
                            .to_owned(),
                    };
                    groups.push(json!({"group": name, "tasks": tasks}));
                }
                let mut out = json!({
                    "today": v["today"], "view": view, "groups": groups,
                    "daily_goal": v["goal"]["daily_goal"], "completed_today": v["goal"]["completed_today"],
                });
                match v["sync"]["status"].as_str() {
                    Some("disconnected") => {
                        out["note"] = json!(
                        "Todoist is not connected; Giuseppe can connect it in Secretary → Links."
                    )
                    }
                    Some("reconnect") => {
                        out["note"] = json!(
                        "Todoist needs reconnecting in Secretary → Links; changes wait until then."
                    )
                    }
                    _ => {}
                }
                Ok(out)
            }
            Action::Add => {
                let raw = a.text.as_deref().map(str::trim).unwrap_or_default();
                if raw.is_empty() {
                    return Err(ToolError::diag(
                        "MISSING_REQUIRED_ARG",
                        "tasks add is missing required argument(s): text",
                    )
                    .with_context(json!({"tool": "tasks", "action": "add"}))
                    .with_expected("field `text`: the task in Todoist quick-add style, e.g. \"chiamare Marco domani alle 9 #Lavoro p1\"")
                    .with_hint("Call tasks(action=\"add\", text=\"…\") with what he must do."));
                }
                if raw.chars().count() > 800 {
                    return Err(ToolError::diag(
                        "INVALID_ARG_VALUE",
                        format!(
                            "tasks add: text is too long ({} characters)",
                            raw.chars().count()
                        ),
                    )
                    .with_context(json!({"tool": "tasks", "action": "add"}))
                    .with_expected("`text`: at most 800 characters")
                    .with_hint(
                        "Shorten it to one task, or split it into two tasks(action=\"add\") calls.",
                    ));
                }
                let text = raw;
                let r = Self::command(
                    &base,
                    &token,
                    ctx,
                    json!({"type": "quick_add", "text": text}),
                )
                .await?;
                let p = &r["parsed"];
                Ok(json!({
                    "added": true, "id": r["task_id"], "content": p["content"],
                    "due": p["due_date"], "due_text": p["due_string"], "repeats": p["is_recurring"],
                    "project": p["project"], "labels": p["labels"], "priority": p["priority"],
                }))
            }
            Action::Complete => {
                let (id, content) = Self::target(&base, &token, ctx, &a, action).await?;
                Self::command(
                    &base,
                    &token,
                    ctx,
                    json!({"type": "complete", "task_id": id}),
                )
                .await?;
                Ok(json!({"completed": true, "id": id, "content": content}))
            }
            Action::Reschedule => {
                let date = a
                    .date
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("today")
                    .to_owned();
                let has_target = a.id.as_deref().is_some_and(|s| !s.trim().is_empty())
                    || a.query.as_deref().is_some_and(|s| !s.trim().is_empty());
                if !has_target {
                    let r = Self::command(
                        &base,
                        &token,
                        ctx,
                        json!({"type": "reschedule_overdue", "date": date}),
                    )
                    .await?;
                    return Ok(
                        json!({"rescheduled": "all overdue", "date": date, "overdue_left": r["view"]["counts"]["overdue"]}),
                    );
                }
                let (id, content) = Self::target(&base, &token, ctx, &a, action).await?;
                Self::command(
                    &base,
                    &token,
                    ctx,
                    json!({"type": "reschedule", "task_id": id, "date": date}),
                )
                .await?;
                Ok(json!({"rescheduled": true, "id": id, "content": content, "date": date}))
            }
            Action::Delete => {
                let (id, content) = Self::target(&base, &token, ctx, &a, action).await?;
                Self::command(&base, &token, ctx, json!({"type": "delete", "task_id": id})).await?;
                Ok(
                    json!({"deleted": true, "id": id, "content": content, "undo": "Giuseppe can undo it in the app for a few seconds."}),
                )
            }
        }
    }
}

/// One context line with today's tasks for the chat prompt (and the daily
/// briefing), or `None` when tasks are not configured or do not answer in 3 s.
pub async fn today_context(env: &ToolEnv, now: DateTime<Utc>) -> Option<String> {
    let _ = now;
    let (base, token) = server_of(env)?;
    let req = env
        .http
        .get(format!("{base}/v1/tasks/signals"))
        .bearer_auth(&token)
        .query(&[("timezone", env.time_zone.name())]);
    let s = tokio::time::timeout(std::time::Duration::from_secs(3), send("signals", req))
        .await
        .ok()?
        .ok()?;
    let names = |k: &str| -> Vec<String> {
        s[k].as_array()
            .into_iter()
            .flatten()
            .take(10)
            .map(|t| {
                let c = t["content"].as_str().unwrap_or("?");
                match (t["time"].as_str(), t["days_overdue"].as_i64()) {
                    (_, Some(d)) if d > 0 => format!("{c} ({d}d late)"),
                    (Some(time), _) => format!("{time} {c}"),
                    _ => c.to_owned(),
                }
            })
            .collect()
    };
    let today = names("today_tasks");
    let overdue = names("overdue");
    let mut line = format!(
        "Giuseppe's tasks today ({}): {} done of goal {}",
        s["today"].as_str().unwrap_or(""),
        s["completed_today"].as_u64().unwrap_or(0),
        s["daily_goal"].as_u64().unwrap_or(0)
    );
    if today.is_empty() && overdue.is_empty() {
        line.push_str("; nothing left for today.");
        return Some(line);
    }
    if !today.is_empty() {
        line.push_str(&format!("; to do: {}", today.join("; ")));
    }
    if !overdue.is_empty() {
        line.push_str(&format!("; overdue: {}", overdue.join("; ")));
    }
    if let Some(m) = s["load_minutes"].as_u64().filter(|m| *m > 0) {
        line.push_str(&format!("; about {m} min of work"));
    }
    line.push('.');
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    async fn env(server: &MockServer, dir: &std::path::Path) -> Arc<ToolEnv> {
        let tok = dir.join("svc.token");
        std::fs::write(&tok, "svc_testtoken\n").unwrap();
        let mut e = ToolEnv::new(dir, chrono_tz::Europe::Copenhagen);
        e.secretary_url = Some(server.uri());
        e.secretary_service_token_file = Some(tok);
        Arc::new(e)
    }

    fn view() -> Value {
        json!({"view": {"today": "2026-10-22", "goal": {"daily_goal": 5, "completed_today": 1},
            "counts": {"overdue": 0}, "sync": {"status": "ok"},
            "list": {"kind": "today", "groups": [
                {"key": "overdue", "kind": "overdue", "title": "Overdue", "tasks": [
                    {"id": "a2", "content": "10 min anki/memrise", "project_name": "Lingue", "priority": 2,
                     "labels": ["lingue"], "due": {"date": "2026-10-20", "string": "every day", "is_recurring": true, "rel_days": -2, "overdue": true}}]},
                {"key": "2026-10-22", "kind": "date", "date": "2026-10-22", "title": "", "tasks": [
                    {"id": "a1", "content": "15 min shadowing", "project_name": "Lingue", "priority": 4,
                     "due": {"date": "2026-10-22", "time": "09:00", "string": "every day", "is_recurring": true, "rel_days": 0, "overdue": false}},
                    {"id": "a3", "content": "20min speaking", "project_name": "Lingue", "priority": 4, "labels": []}]}]}}})
    }

    #[tokio::test]
    async fn list_complete_by_words_add_and_reschedule() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/tasks/state"))
            .and(header("authorization", "Bearer svc_testtoken"))
            .and(query_param("timezone", "Europe/Copenhagen"))
            .respond_with(ResponseTemplate::new(200).set_body_json(view()))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/tasks/command"))
            .respond_with(|req: &Request| {
                let b: Value = serde_json::from_slice(&req.body).unwrap();
                assert!(b["op_id"].as_str().unwrap().starts_with("lucina-"));
                let parsed = json!({"content": "chiamare Marco", "due_string": "domani alle 9", "due_date": "2026-10-23T09:00", "is_recurring": false, "labels": []});
                ResponseTemplate::new(200).set_body_json(json!({"ok": true, "task_id": "tmp-1", "parsed": parsed, "command": b["command"]}))
            })
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let e = env(&server, dir.path()).await;
        let ctx = Ctx::new(e, "telegram", "s");
        let l = TasksTool
            .call(json!({"action": "list"}), &ctx)
            .await
            .unwrap();
        assert_eq!(l["groups"][0]["group"], "overdue");
        assert_eq!(l["groups"][0]["tasks"][0]["overdue_days"], 2);
        assert_eq!(l["groups"][0]["tasks"][0]["priority"], "p2");
        assert_eq!(l["groups"][1]["tasks"][0]["repeats"], "every day");
        assert_eq!(l["groups"][1]["tasks"][0]["time"], "09:00");
        assert_eq!(l["completed_today"], 1);

        // "fatto lo shadowing"
        let c = TasksTool
            .call(json!({"action": "complete", "query": "shadowing"}), &ctx)
            .await
            .unwrap();
        assert_eq!(c["id"], "a1");
        let a = TasksTool
            .call(
                json!({"action": "add", "text": "chiamare Marco domani alle 9"}),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(a["due"], "2026-10-23T09:00");
        // ambiguous words list the candidates
        let err = TasksTool
            .call(json!({"action": "complete", "query": "min"}), &ctx)
            .await
            .unwrap_err();
        assert!(err.0.contains("several tasks match"), "{}", err.0);
        let r = TasksTool
            .call(json!({"action": "reschedule"}), &ctx)
            .await
            .unwrap();
        assert_eq!(r["rescheduled"], "all overdue");

        let posts: Vec<Value> = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() == "POST")
            .map(|r| serde_json::from_slice::<Value>(&r.body).unwrap()["command"].clone())
            .collect();
        assert_eq!(posts[0], json!({"type": "complete", "task_id": "a1"}));
        assert_eq!(
            posts[1],
            json!({"type": "quick_add", "text": "chiamare Marco domani alle 9"})
        );
        assert_eq!(
            posts[2],
            json!({"type": "reschedule_overdue", "date": "today"})
        );
    }

    #[tokio::test]
    async fn delete_needs_confirmation_and_context_line() {
        assert!(TasksTool.needs_confirmation(&json!({"action": "delete", "query": "x"})));
        for a in ["list", "add", "complete", "reschedule"] {
            assert!(!TasksTool.needs_confirmation(&json!({"action": a})), "{a}");
        }
        assert_eq!(
            TasksTool.summarize(&json!({"action": "delete", "query": "speaking"})),
            "tasks: delete speaking"
        );
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/tasks/signals"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "today": "2026-10-22", "completed_today": 1, "daily_goal": 5, "load_minutes": 25,
                "today_tasks": [{"content": "15 min shadowing", "time": "09:00", "days_overdue": 0}],
                "overdue": [{"content": "10 min anki/memrise", "days_overdue": 2}]})))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let e = env(&server, dir.path()).await;
        let line = today_context(&e, Utc::now()).await.unwrap();
        assert_eq!(line, "Giuseppe's tasks today (2026-10-22): 1 done of goal 5; to do: 09:00 15 min shadowing; overdue: 10 min anki/memrise (2d late); about 25 min of work.");
        let none = Ctx::new(
            Arc::new(ToolEnv::new(dir.path(), chrono_tz::UTC)),
            "web",
            "s",
        );
        assert!(TasksTool
            .call(json!({"action": "list"}), &none)
            .await
            .unwrap_err()
            .0
            .contains("not configured"));
    }

    #[tokio::test]
    async fn misuse_names_the_argument_and_the_call_that_recovers() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/tasks/state"))
            .respond_with(ResponseTemplate::new(200).set_body_json(view()))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/tasks/command"))
            .respond_with(ResponseTemplate::new(404).set_body_json(
                json!({"ok": false, "code": "task_not_found", "error": "no such task"}),
            ))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let e = env(&server, dir.path()).await;
        let c = Ctx::new(e, "telegram", "s");

        let err = TasksTool
            .call(json!({"action": "complete"}), &c)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "MISSING_REQUIRED_ARG", "{err}");
        assert!(
            err.0.contains("needs the task to act on: id or query"),
            "{err}"
        );
        assert!(
            err.0
                .contains("expected: field `id`: a task id from tasks(action=\"list\")"),
            "{err}"
        );
        assert!(
            err.0
                .contains("hint: Call tasks(action=\"list\") and pass the task's `id`"),
            "{err}"
        );

        let err = TasksTool
            .call(json!({"action": "complete", "id": "a/b"}), &c)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "INVALID_ARG_VALUE", "{err}");
        assert!(
            err.0
                .contains("expected: the exact `id` string tasks(action=\"list\") prints"),
            "{err}"
        );
        assert!(
            err.0.contains("hint: Call tasks(action=\"list\") first"),
            "{err}"
        );

        let err = TasksTool
            .call(json!({"action": "complete", "query": "zzz"}), &c)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "NOT_FOUND", "{err}");
        assert!(err.0.contains("no open task matches \"zzz\""), "{err}");
        assert!(
            err.0
                .contains("hint: Call tasks(action=\"list\", view=\"upcoming\")"),
            "{err}"
        );

        // Two tasks match: the model is told to ask, or to use an id.
        let err = TasksTool
            .call(json!({"action": "complete", "query": "min"}), &c)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "AMBIGUOUS_MATCH", "{err}");
        assert!(err.0.contains("expected: one task: pass its `id`"), "{err}");
        assert!(
            err.0.contains("hint: Ask Giuseppe which of those he means"),
            "{err}"
        );

        // The server's own 404 keeps its code and still points at the list.
        let err = TasksTool
            .call(json!({"action": "complete", "id": "999"}), &c)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "NOT_FOUND", "{err}");
        assert!(
            err.0.contains("no such task"),
            "the server's words stay: {err}"
        );
        assert!(
            err.0
                .contains("hint: Call tasks(action=\"list\") to read the task ids"),
            "{err}"
        );

        let err = TasksTool
            .call(json!({"action": "day_r18"}), &c)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "UNKNOWN_ACTION", "{err}");
    }
}
