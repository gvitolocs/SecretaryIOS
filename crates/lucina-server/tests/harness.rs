//! The project (`cursor_task`), spreadsheet (`spreadsheet_update_task`) and Bot Hospital repair jobs
//! run through Lucina Agents now: the DeepSeek Harness (dsh-remote) is retired, so agentd is what
//! they start, in the workspace, with the planner's prompt sanitized first. The stand-in daemon below
//! is the agentd they talk to; the live daemon, model and services are never touched.
//!
//! The retired dsh-remote transport keeps its own cases at the bottom of the file: nothing routes to
//! it, and it is still what `run_harness` does when a caller reaches for it.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use common::{harness, script};
use lucina_server::act;
use lucina_server::bot_hospital::{Live, Notifier};
use lucina_server::jobs::{self, DshConfig};
use lucina_server::planner::TurnInput;
use serde_json::{json, Value};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// What the stand-in daemon answers: an agent that took the run, and one that already finished with
/// its final message. Every request is recorded, so a case reads what it was asked for.
struct Agentd {
    seen: Arc<Mutex<Vec<Value>>>,
    socket: PathBuf,
    workspace: PathBuf,
}

impl Agentd {
    /// Point this process at the stand-in: the socket the runs go to and the workspace they work in.
    fn use_now(&self) {
        std::env::set_var("LUCINA_AGENTD_SOCKET", &self.socket);
        std::env::set_var("LUCINA_WORK_WORKSPACE", &self.workspace);
    }

    fn started(&self) -> Vec<Value> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["method"] == "POST" && r["path"] == "/agents")
            .map(|r| {
                // A permissive JSON stub previously accepted launches agentd rejected with 422.
                let body = r["body"].clone();
                let req: lucina_agentd::manager::CreateRequest =
                    serde_json::from_value(body.clone()).expect("valid POST /agents request");
                assert_eq!(req.labels["from"], "lucina");
                assert_eq!(req.labels["act"], "true");
                body
            })
            .collect()
    }
}

fn agentd() -> &'static Agentd {
    static ONCE: OnceLock<Agentd> = OnceLock::new();
    ONCE.get_or_init(|| {
        // Leaked: the socket lives as long as the process, shared by every case of this binary.
        let dir = Box::leak(Box::new(tempfile::tempdir().unwrap()));
        let socket = dir.path().join("agentd.sock");
        let workspace = dir.path().join("workspace");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn({
            let seen = seen.clone();
            move || {
                for conn in listener.incoming() {
                    let Ok(mut conn) = conn else { continue };
                    let seen = seen.clone();
                    std::thread::spawn(move || {
                        let mut rd = BufReader::new(conn.try_clone().unwrap());
                        let mut line = String::new();
                        if rd.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut words = line.split_whitespace();
                        let method = words.next().unwrap_or("").to_owned();
                        let path = words.next().unwrap_or("").to_owned();
                        let mut len = 0usize;
                        loop {
                            let mut h = String::new();
                            if rd.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                                break;
                            }
                            if h.to_ascii_lowercase().starts_with("content-length:") {
                                len = h
                                    .split_once(':')
                                    .map(|(_, v)| v.trim())
                                    .unwrap_or("")
                                    .parse()
                                    .unwrap_or(0);
                            }
                        }
                        let mut raw = vec![0u8; len];
                        if len > 0 {
                            rd.read_exact(&mut raw).ok();
                        }
                        let body = String::from_utf8_lossy(&raw).to_string();
                        seen.lock().unwrap().push(json!({
                            "method": method,
                            "path": path,
                            "body": serde_json::from_str::<Value>(&body).unwrap_or(Value::Null),
                        }));
                        let tail = path.split('?').next().unwrap_or("");
                        let out = match (method.as_str(), tail) {
                            ("POST", "/agents") => json!({"id": "ag-1", "status": "running"}),
                            (_, p) if p.ends_with("/wait") => {
                                json!({"status": "idle", "lastMessage": "the logs look fine"})
                            }
                            _ => json!({"id": "ag-1", "status": "idle"}),
                        };
                        let text = out.to_string();
                        let _ = conn.write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                                text.len()
                            )
                            .as_bytes(),
                        );
                    });
                }
            }
        });
        Agentd {
            seen,
            socket,
            workspace,
        }
    })
}

/// A state with no model behind it: the cases that never reach a planner call.
fn state(
    tweak: impl FnOnce(&mut lucina_server::Config),
) -> (tempfile::TempDir, lucina_server::AppState) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = lucina_server::Config::for_data_dir(dir.path());
    tweak(&mut cfg);
    (dir, lucina_server::AppState::build(cfg, None).unwrap())
}

fn turn<'a>(text: &'a str) -> TurnInput<'a> {
    TurnInput {
        user_text: text,
        memory: "",
        user_label: "giuseppe",
        platform: "web",
        device: "",
    }
}

const NO_AGENTD: &str =
    "Lucina Agents (agentd) isn't running, so I can't start an agent for that right now.";

/// The project task, the spreadsheet task and the Bot Hospital repair are Lucina Agents runs in the
/// workspace on the planner's sanitized prompt — and without the daemon (or with jobs off) they are
/// blocked and start nothing. The Bot Hospital's live notifier (`Live::harness`) is the repair route
/// the audit calls, so it is covered here too. One case: it moves the process-wide
/// `LUCINA_AGENTD_SOCKET` and `LUCINA_WORK_WORKSPACE`, so no other case of this binary runs beside it.
#[tokio::test]
async fn the_workspace_jobs_go_through_lucina_agents() {
    let d = agentd();
    d.use_now();
    let h = harness(script(json!({"default": {"content": "Done."}})), |_| {}).await;
    let st = &h.state;

    let (reply, raw) = act::project(
        st,
        &turn("check the build logs"),
        "check the build\u{200B} logs",
        "job-1",
    )
    .await
    .unwrap();
    assert_eq!(raw, "the logs look fine", "the agent's own final message");
    assert_eq!(reply, "Done.", "the planner worded it for the owner");
    let started = d.started();
    assert_eq!(started.len(), 1, "exactly one agent: {started:?}");
    assert_eq!(
        started[0]["prompt"], "check the build logs",
        "the zero-width character was stripped, not passed on"
    );
    assert_eq!(started[0]["cwd"], d.workspace.display().to_string());
    assert_eq!(started[0]["provider"], "opencode");

    let (_, raw) = act::spreadsheet(
        st,
        &turn("log my weight"),
        "patrimony",
        "append the row",
        "log my weight",
        "",
        "job-2",
    )
    .await
    .unwrap();
    assert_eq!(raw, "the logs look fine");
    let started = d.started();
    assert_eq!(started.len(), 2);
    let prompt = started[1]["prompt"].as_str().unwrap_or_default();
    assert!(prompt.contains("drive:patrimony.xlsx"), "{prompt}");
    assert!(
        prompt.contains("Verification: PASS"),
        "the spreadsheet rule is kept: {prompt}"
    );
    assert_eq!(started[1]["cwd"], d.workspace.display().to_string());

    assert_eq!(
        act::bot_hospital_repair(st, "repair Poko\u{200B}").await,
        Some(Ok("the logs look fine".to_owned())),
        "the repair is the agent's answer, worded by nobody"
    );
    assert_eq!(
        jobs::blocker(&json!({"action": "cursor_task"}), &st.cfg.dsh),
        None
    );
    assert_eq!(
        jobs::blocker(&json!({"action": "spreadsheet_update_task"}), &st.cfg.dsh),
        None
    );
    assert_eq!(
        jobs::label("cursor_task"),
        "Lucina Agents task",
        "what the owner is told it is"
    );

    // No daemon: blocked, and nothing starts.
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("LUCINA_WORK_WORKSPACE", dir.path().join("work"));
    std::env::set_var("LUCINA_AGENTD_SOCKET", dir.path().join("no-agentd.sock"));
    let (_dir, st) = state(|_| {});
    assert!(!lucina_server::agentd::socket_path().exists());
    assert_eq!(
        jobs::blocker(&json!({"action": "cursor_task"}), &st.cfg.dsh).unwrap(),
        NO_AGENTD
    );
    assert_eq!(
        jobs::blocker(&json!({"action": "spreadsheet_update_task"}), &st.cfg.dsh).unwrap(),
        NO_AGENTD
    );
    assert_eq!(
        act::bot_hospital_repair(&st, "repair Poko").await,
        None,
        "no daemon: the hospital has nothing to run the repair with"
    );
    let e = act::project(
        &st,
        &turn("check the build logs"),
        "check the build logs",
        "job-1",
    )
    .await
    .unwrap_err();
    assert!(e.contains("not reachable"), "{e}");

    // An empty prompt and smuggled hidden characters are refused before anything is started.
    let e = act::project(&st, &turn("do it"), "   ", "job-2")
        .await
        .unwrap_err();
    assert!(e.contains("empty"), "{e}");
    let e = act::project(&st, &turn("fix it"), "fix\u{202E} it", "job-3")
        .await
        .unwrap_err();
    assert!(e.contains("hidden Unicode"), "{e}");
    let e = act::spreadsheet(
        &st,
        &turn("log my weight"),
        "patrimony",
        "append the row\u{202E}",
        "log my weight",
        "",
        "job-4",
    )
    .await
    .unwrap_err();
    assert!(e.contains("hidden Unicode"), "{e}");
    assert_eq!(
        d.started().len(),
        3,
        "only the project, spreadsheet and repair runs above were started"
    );

    // The workspace: `LUCINA_WORK_WORKSPACE` wins, an empty one falls back to the configured one.
    assert_eq!(act::workspace(&st), dir.path().join("work"));
    std::env::set_var("LUCINA_WORK_WORKSPACE", "");
    let (_dir, cfgd) = state(|c| {
        c.dsh.workspace = "/configured/workspace".into();
    });
    assert_eq!(
        act::workspace(&cfgd),
        PathBuf::from("/configured/workspace")
    );

    // `LUCINA_JOBS=false` (shadow mode): the jobs are off, whatever the daemon says. The stand-in
    // daemon is live again here, so the flag alone is what blocks both actions and the repair.
    d.use_now();
    let (_dir, off) = state(|c| {
        c.jobs_enabled = false;
        c.dsh.enabled = false;
    });
    let b = jobs::blocker(&json!({"action": "cursor_task"}), &off.cfg.dsh).unwrap();
    assert!(b.starts_with("Project work is off on this runtime"), "{b}");
    assert!(b.ends_with("so I cannot run that action yet."), "{b}");
    assert_eq!(
        jobs::blocker(&json!({"action": "spreadsheet_update_task"}), &off.cfg.dsh).unwrap(),
        b
    );
    assert_eq!(act::bot_hospital_repair(&off, "repair Poko").await, None);
    let started_off = d.started().len();

    // The Bot Hospital's own notifier: `Live::harness` is the route the audit calls, and with jobs
    // on it starts the repair agent like `bot_hospital_repair` does.
    let (_dir, on) = state(|c| {
        c.jobs_enabled = true;
        c.dsh.enabled = true;
    });
    let live = Live {
        st: on,
        alert_chat_id: None,
    };
    assert_eq!(
        live.harness("repair Poko\u{200B}").await,
        Some(Ok("the logs look fine".to_owned())),
        "the live notifier's repair is the agent's own answer"
    );
    assert_eq!(
        d.started().len(),
        started_off + 1,
        "one agent for the repair"
    );

    // A device job has private scratch space even when the data directory lives in Git.
    let (_, raw) = act::job(
        &h.state,
        &turn("check my device"),
        &json!({"channel":"ios","task":"check my device"}),
        "device-job",
    )
    .await
    .unwrap();
    assert_eq!(raw, "the logs look fine");
    let started = d.started();
    assert_eq!(started.len(), started_off + 2);
    let cwd = std::path::Path::new(started.last().unwrap()["cwd"].as_str().unwrap());
    assert!(!cwd.starts_with(&h.state.cfg.data_dir));
    assert!(!cwd.exists(), "device scratch is cleaned up after the job");
}

// ------------------------------------------------- the retired dsh-remote transport

struct Dsh;

impl Respond for Dsh {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        let tool = body["params"]["name"].as_str().unwrap_or("");
        let text = |v: Value| json!({"jsonrpc": "2.0", "id": body["id"], "result": {"content": [{"type": "text", "text": v.to_string()}]}});
        match tool {
            // Routing the prompt takes longer than one RPC.
            "dsh_prompt" => ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(1500))
                .set_body_json(text(json!({"status": "running"}))),
            _ => ResponseTemplate::new(200).set_body_json(text(
                json!({"status": "completed", "output": "done: logs look fine"}),
            )),
        }
    }
}

fn cfg(url: String) -> DshConfig {
    let mut c = DshConfig::from_lookup(
        &|k: &str| (k == "DSH_REMOTE_TOKEN").then(|| "t".to_owned()),
        true,
        "test",
    );
    c.url = url;
    c.rpc_timeout = Duration::from_millis(300);
    c.poll = Duration::from_millis(50);
    c.timeout = Duration::from_secs(5);
    c
}

#[tokio::test]
async fn a_slow_prompt_is_followed_by_its_request_id() {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::method("POST"))
        .respond_with(Dsh)
        .mount(&server)
        .await;
    let out = jobs::run_harness(
        &reqwest::Client::new(),
        &cfg(server.uri()),
        "check the logs",
    )
    .await;
    assert_eq!(out.unwrap(), "done: logs look fine");
}

#[tokio::test]
async fn a_refused_connection_says_so() {
    let err = jobs::run_harness(
        &reqwest::Client::new(),
        &cfg("http://127.0.0.1:9".into()),
        "x",
    )
    .await
    .unwrap_err();
    assert!(err.contains("connection refused"), "{err}");
}

/// The retired transport keeps its own guard: a prompt with nothing in it never reaches dsh-remote.
#[tokio::test]
async fn an_empty_prompt_is_refused_before_the_rpc() {
    let err = jobs::run_harness(
        &reqwest::Client::new(),
        &cfg("http://127.0.0.1:9".into()),
        "  ",
    )
    .await
    .unwrap_err();
    assert!(err.contains("empty"), "{err}");
}
