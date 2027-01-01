//! Tests for the owner's approve-all permission switch and single-notification behavior.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use common::{daemon_command, Daemon, Guard, LAGENT};
use lucina_agentd::approvals_bridge::{Bridge, BridgeConfig};
use lucina_agentd::lane::LaneConfig;
use lucina_agentd::manager::{CreateRequest, ExternalRequest, Manager, ManagerError, Options};
use lucina_agentd::mock::MockProvider;
use lucina_agentd::notify::Notifier;
use lucina_agentd::provider::Provider;
use lucina_agentd::store::Store;
use lucina_agents::permission::{PermissionKind, PermissionRequest};
use lucina_agents::permission_gate::{Origin, Status, Verdict};
use lucina_agents::{AgentStatus, PermissionResponse, StreamEvent};
use lucina_approvals::testing::{GrantSpec, Mock, SERVICE_TOKEN};
use serde_json::{json, Value};
use tokio::task::JoinHandle;

fn http_unix(
    socket: &Path,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, Value) {
    let mut s = UnixStream::connect(socket).expect("connect unix");
    send_http(&mut s, method, path, headers, body)
}

fn http_tcp(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, Value) {
    let mut s = TcpStream::connect(addr).expect("connect tcp");
    send_http(&mut s, method, path, headers, body)
}

fn send_http<S: Read + Write>(
    stream: &mut S,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, Value) {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if method == "POST" {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    req.push_str("\r\n");
    req.push_str(&body);
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (head, rest) = raw.split_once("\r\n\r\n").expect("http response");
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    let text = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        rest.split_once("\r\n")
            .map(|(_, r)| r.rsplit_once("\r\n0\r\n").map(|(b, _)| b).unwrap_or(r))
            .unwrap_or("")
            .to_string()
    } else {
        rest.to_string()
    };
    (
        status,
        serde_json::from_str(text.trim()).unwrap_or(Value::Null),
    )
}

#[test]
fn approve_all_is_off_by_default_and_survives_restart() {
    let mut d = Daemon::start();

    let status = d.json(&["permit", "auto", "status"]);
    assert_eq!(status["enabled"], false);
    assert_eq!(
        d.lagent(&["permit", "auto", "status"]).stdout.trim(),
        "approve-all: off"
    );

    let on = d.json(&["permit", "auto", "on"]);
    assert_eq!(on["enabled"], true);
    assert_eq!(on["approved"], 0);
    assert!(on["updatedAt"].is_string());
    assert!(d.state().join("approve-all.json").is_file());
    assert_eq!(
        d.lagent(&["permit", "auto", "status"]).stdout.trim(),
        "approve-all: on"
    );

    // Persists across daemon restart without losing state.
    d.restart();
    let after_restart = d.json(&["permit", "auto", "status"]);
    assert_eq!(after_restart["enabled"], true);
    assert!(after_restart["updatedAt"].is_string());

    let off = d.json(&["permit", "auto", "off"]);
    assert_eq!(off["enabled"], false);
    assert_eq!(
        d.lagent(&["permit", "auto", "status"]).stdout.trim(),
        "approve-all: off"
    );

    d.restart();
    assert_eq!(d.json(&["permit", "auto", "status"])["enabled"], false);
}

#[test]
fn only_the_local_socket_may_change_approve_all_and_mcp_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Grab an ephemeral loopback port, release it, then pass it to `--listen`.
    let tcp_addr = {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        l.local_addr().unwrap()
    };
    let socket = dir.path().join("agentd.sock");
    let mut cmd = daemon_command(dir.path(), &[]);
    cmd.args(["--listen", &tcp_addr.to_string()]);
    let child = cmd.spawn().expect("spawn lucina-agentd");
    let _guard = Guard { child: Some(child) };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(Instant::now() < deadline, "daemon did not bind unix socket");
        std::thread::sleep(Duration::from_millis(20));
    }

    let enable = json!({"enabled": true});

    // Foreign origins over the unix socket are all refused.
    for origin in [
        "mcp",
        "mcp:caller-1",
        "device:dev_1",
        "service:lucina",
        "service:broker",
        "something-else",
    ] {
        let (status, body) = http_unix(
            &socket,
            "POST",
            "/permissions/auto",
            &[("X-Lucina-Origin", origin)],
            Some(&enable),
        );
        assert_eq!(status, 403, "{origin}: {body}");
        assert_eq!(body["error"]["code"], "PERMISSION_FORBIDDEN");
    }

    // Loopback TCP is also refused (only the local unix socket may change it).
    let (status, body) = http_tcp(tcp_addr, "POST", "/permissions/auto", &[], Some(&enable));
    assert_eq!(status, 403, "tcp: {body}");
    assert_eq!(body["error"]["code"], "PERMISSION_FORBIDDEN");

    // A process running under a registered provider process is refused even on the unix socket.
    let child = Command::new("sh")
        .args([
            "-c",
            &format!("sleep 1; exec {LAGENT} permit auto on --json"),
        ])
        .env("LUCINA_AGENTD_SOCKET", &socket)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = child.id();
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let ticks: u64 = stat[stat.rfind(')').unwrap() + 2..]
        .split(' ')
        .nth(19)
        .unwrap()
        .parse()
        .unwrap();
    let procs = dir.path().join("state").join("procs");
    std::fs::create_dir_all(&procs).unwrap();
    std::fs::write(
        procs.join(format!("{pid}.json")),
        json!({"pid": pid, "start_ticks": ticks, "program": "fake-provider"}).to_string(),
    )
    .unwrap();
    let out = child.wait_with_output().unwrap();
    let _ = std::fs::remove_file(procs.join(format!("{pid}.json")));
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("PERMISSION_FORBIDDEN"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // An agent's own MCP server (`lagent mcp`) exposes no tool to toggle approve-all
    // and rejects unknown tool calls.
    let mut mcp = Command::new(LAGENT)
        .arg("mcp")
        .env("LUCINA_AGENTD_SOCKET", &socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn lagent mcp");
    {
        let mut stdin = mcp.stdin.take().unwrap();
        let reqs = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "permit_auto", "arguments": {"enabled": true}}}),
        ];
        for r in reqs {
            writeln!(stdin, "{r}").unwrap();
        }
        stdin.flush().unwrap();
    }
    let stdout = mcp.stdout.take().unwrap();
    let responses: Vec<Value> = BufReader::new(stdout)
        .lines()
        .filter_map(|l| l.ok())
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(&l).expect("jsonrpc response"))
        .collect();
    let _ = mcp.wait();

    let tools_resp = responses
        .iter()
        .find(|r| r["id"] == 2)
        .expect("tools/list response");
    let tools = tools_resp["result"]["tools"]
        .as_array()
        .expect("tools array");
    for t in tools {
        let name = t["name"].as_str().unwrap_or("");
        assert!(
            !name.contains("permit") && !name.contains("approve"),
            "MCP must not expose a permission/approve-all tool: {name}"
        );
    }
    let call_resp = responses
        .iter()
        .find(|r| r["id"] == 3)
        .expect("tools/call response");
    assert!(
        call_resp["error"].is_object() || call_resp["result"]["isError"] == true,
        "calling a fabricated permit tool must fail: {call_resp}"
    );

    // Switch is still off after all unauthorized attempts.
    let (status, body) = http_unix(&socket, "GET", "/permissions/auto", &[], None);
    assert_eq!(status, 200);
    assert_eq!(body["enabled"], false);
}

struct NotifySpy {
    url: String,
    pushes: Arc<Mutex<Vec<Value>>>,
    _task: JoinHandle<()>,
}

impl NotifySpy {
    async fn start() -> Self {
        let pushes: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route(
                "/v1/notify",
                post(
                    |State(log): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                        log.lock().unwrap().push(body);
                        Json(json!({"ok": true}))
                    },
                ),
            )
            .with_state(pushes.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        NotifySpy {
            url: format!("http://{addr}"),
            pushes,
            _task: task,
        }
    }

    fn received(&self) -> Vec<Value> {
        self.pushes.lock().unwrap().clone()
    }
}

struct InProcessRig {
    dir: tempfile::TempDir,
    notify: NotifySpy,
    approvals: Mock,
    manager: Manager,
    _bridge_handle: Option<JoinHandle<()>>,
}

impl InProcessRig {
    async fn start(run_bridge: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let notify = NotifySpy::start().await;
        let approvals = Mock::start().await;
        let pubkey = dir.path().join("approval-grant.pub");
        approvals.write_pubkey_json(&pubkey);
        let used = dir.path().join("used.jsonl");
        let providers: Vec<Arc<dyn Provider>> = vec![Arc::new(MockProvider)];
        let options = Options {
            notifier: Notifier::new(&notify.url, SERVICE_TOKEN),
            ..Options::default()
        };
        let manager = Manager::open_with(
            Store::open(&dir.path().join("state")).unwrap(),
            providers,
            LaneConfig::default(),
            options,
        )
        .unwrap();
        let bridge_handle = if run_bridge {
            let mut cfg = BridgeConfig::new(&approvals.url, SERVICE_TOKEN, pubkey, used);
            cfg.retry_base = Duration::from_millis(40);
            cfg.retry_max = Duration::from_millis(160);
            cfg.wait_secs = 1;
            let bridge = Bridge::new(manager.clone(), cfg).unwrap();
            Some(bridge.spawn())
        } else {
            None
        };
        InProcessRig {
            dir,
            notify,
            approvals,
            manager,
            _bridge_handle: bridge_handle,
        }
    }

    fn cwd(&self) -> String {
        self.dir.path().display().to_string()
    }
}

async fn wait_until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..600 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test]
async fn approve_all_on_allows_tool_once_with_no_push_and_no_owner_approval() {
    let rig = InProcessRig::start(true).await;
    let (state, approved) = rig
        .manager
        .set_approve_all(true, Origin::Local)
        .await
        .unwrap();
    assert!(state.enabled);
    assert_eq!(approved, 0);

    let snap = rig
        .manager
        .create(CreateRequest {
            provider: "mock".into(),
            cwd: rig.cwd(),
            title: Some("Tool auto-approve".into()),
            prompt: Some("lucina mock mcp permission demo/run_cmd".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let agent_id = snap.id.clone();

    wait_until("agent finishes without waiting for permission", || {
        rig.manager
            .snapshot(&agent_id)
            .is_ok_and(|s| s.status == AgentStatus::Idle)
    })
    .await;

    // Allow any background tasks a moment to make sure nothing spurious arrives.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Never pending; recorded as allowed once by policy, with no owner approval id.
    assert!(rig.manager.permissions(false).is_empty());
    let all = rig.manager.permissions(true);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].status, Status::Allowed);
    assert_eq!(all[0].name.as_deref(), Some("mcp__demo__run_cmd"));
    assert_eq!(all[0].approval_id, None);
    let res = all[0].resolution.as_ref().expect("resolution");
    assert_eq!(res.behavior, Verdict::Allow);
    assert_eq!(res.by, "policy");

    // Trying to answer it again is refused (allowed once).
    let again = rig
        .manager
        .respond_permission(
            &agent_id,
            &all[0].id,
            PermissionResponse::Allow {
                selected_action_id: None,
                updated_input: None,
                updated_permissions: None,
            },
            Origin::Local,
        )
        .await;
    assert!(
        matches!(
            again,
            Err(ManagerError::PermissionNotFound(_)) | Err(ManagerError::AlreadyAnswered(_))
        ),
        "{again:?}"
    );

    // No push notification and no owner approval (and therefore no live activity).
    assert!(
        rig.notify.received().is_empty(),
        "no push should be sent while approve-all is on: {:?}",
        rig.notify.received()
    );
    assert!(
        rig.approvals.created().is_empty(),
        "no owner approval should be filed while approve-all is on: {:?}",
        rig.approvals.created()
    );
}

fn lagent_json(socket: &Path, args: &[&str]) -> Value {
    let mut cmd = Command::new(LAGENT);
    cmd.args(args)
        .arg("--json")
        .env("LUCINA_AGENTD_SOCKET", socket)
        .env_remove("LUCINA_WORKSPACE_ID")
        .env_remove("LUCINA_AGENT_ID")
        .stdin(Stdio::null());
    let out = cmd.output().expect("run lagent");
    assert_eq!(
        out.status.code(),
        Some(0),
        "lagent {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse lagent json")
}

#[test]
fn approve_all_logs_one_info_line_with_agent_provider_tool_and_description() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("agentd.sock");
    let mut cmd = daemon_command(dir.path(), &[]);
    cmd.env("RUST_LOG", "info").env("NO_COLOR", "1");
    let child = cmd.spawn().expect("spawn lucina-agentd");
    let _guard = Guard { child: Some(child) };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(Instant::now() < deadline, "daemon did not bind unix socket");
        std::thread::sleep(Duration::from_millis(20));
    }

    let cwd = dir.path().display().to_string();
    assert_eq!(
        lagent_json(&socket, &["permit", "auto", "on"])["enabled"],
        true
    );
    let run = lagent_json(
        &socket,
        &[
            "run",
            "--provider",
            "mock/e2e-fast-stream",
            "--cwd",
            &cwd,
            "lucina mock mcp permission demo/run_cmd",
        ],
    );
    assert_eq!(run["status"], "completed", "{run}");
    let agent_id = run["agentId"].as_str().unwrap();

    let log = std::fs::read_to_string(dir.path().join("agentd.log")).expect("read agentd.log");
    let matching: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("permission auto-approved"))
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "expected exactly one info line for auto-approved permission, got:\n{log}"
    );
    let line = matching[0];
    assert!(line.contains("INFO"), "{line}");
    assert!(line.contains(agent_id), "{line}");
    assert!(line.contains("provider=mock"), "{line}");
    assert!(line.contains("tool=mcp__demo__run_cmd"), "{line}");
    assert!(line.contains("description="), "{line}");
}

#[tokio::test]
async fn approve_all_never_touches_ext_external_agents_questions_or_plans() {
    let rig = InProcessRig::start(true).await;
    rig.manager
        .set_approve_all(true, Origin::Local)
        .await
        .unwrap();

    // 1. External request (`ext_...`) stays pending and goes through the signed owner approval path.
    let ext = rig
        .manager
        .request_external(
            ExternalRequest {
                kind: "external".into(),
                source: "secret-broker".into(),
                title: "Reveal secret".into(),
                description: Some("needs biometric approval".into()),
                details: json!({"name": "APP_TOKEN"}).as_object().cloned(),
                expires_in_sec: Some(120),
            },
            Origin::Local,
        )
        .unwrap();
    assert!(ext.id.starts_with("ext_"));
    assert_eq!(ext.status, Status::Pending);
    let ext_ids = rig.approvals.wait_created(1).await;
    wait_until("ext approval attached", || {
        rig.manager
            .permission_view(None, &ext.id)
            .is_some_and(|v| v.approval_id.as_deref() == Some(ext_ids[0].as_str()))
    })
    .await;
    // An invalid grant on the signed owner approval path is still refused even with approve-all on.
    rig.approvals.approve_with(
        &ext_ids[0],
        &GrantSpec {
            wrong_key: true,
            ..GrantSpec::default()
        },
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        rig.manager.permission_view(None, &ext.id).unwrap().status,
        Status::Pending
    );

    // 2. Question (`PermissionKind::Question`) stays pending and is not auto-approved or filed as approval.
    let q = rig
        .manager
        .create(CreateRequest {
            provider: "mock".into(),
            cwd: rig.cwd(),
            prompt: Some("emit synthetic questions".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    wait_until("question is pending", || {
        rig.manager
            .permissions(false)
            .iter()
            .any(|p| p.agent_id.as_deref() == Some(q.id.as_str()))
    })
    .await;

    // 3. Plan (`PermissionKind::Plan`) stays pending and goes through the owner approval path.
    let plan = rig
        .manager
        .create(CreateRequest {
            provider: "mock".into(),
            cwd: rig.cwd(),
            prompt: Some("emit synthetic plan approval".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    wait_until("plan is pending", || {
        rig.manager
            .permissions(false)
            .iter()
            .any(|p| p.agent_id.as_deref() == Some(plan.id.as_str()))
    })
    .await;
    let plan_ids = rig.approvals.wait_created(2).await;
    assert_eq!(plan_ids.len(), 2);

    // 4. External agent (outside this agentd: `secretary-code`, `external: true`) asking for a Tool
    // stays pending and goes through the owner approval path.
    let ext_agent = rig
        .manager
        .create(CreateRequest {
            provider: "secretary-code".into(),
            cwd: rig.cwd(),
            external: true,
            host: Some("mac".into()),
            owner_device_id: Some("dev_1".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let remote_tool = PermissionRequest {
        id: "remote-tool-1".into(),
        provider: "secretary-code".into(),
        name: "Bash".into(),
        kind: PermissionKind::Tool,
        title: Some("Run shell".into()),
        description: Some("ls".into()),
        input: json!({"command": "ls"}).as_object().cloned(),
        detail: None,
        suggestions: None,
        actions: None,
        metadata: None,
    };
    rig.manager
        .post_events(
            &ext_agent.id,
            Some("dev_1"),
            vec![
                StreamEvent::TurnStarted {
                    provider: "secretary-code".into(),
                    turn_id: Some("t1".into()),
                },
                StreamEvent::PermissionRequested {
                    provider: "secretary-code".into(),
                    request: Box::new(remote_tool),
                },
            ],
        )
        .await
        .unwrap();
    wait_until("external agent tool request stays pending", || {
        rig.manager
            .permission_view(Some(&ext_agent.id), "remote-tool-1")
            .is_some_and(|v| v.status == Status::Pending)
    })
    .await;
    let all_approvals = rig.approvals.wait_created(3).await;
    assert_eq!(all_approvals.len(), 3);

    // Signed owner approval still resolves the plan request cleanly as `owner_device`.
    let plan_perm = rig
        .manager
        .permissions(false)
        .into_iter()
        .find(|p| p.agent_id.as_deref() == Some(plan.id.as_str()))
        .expect("plan permission");
    wait_until("plan approval attached", || {
        rig.manager
            .permission_view(Some(&plan.id), &plan_perm.id)
            .is_some_and(|v| v.approval_id.is_some())
    })
    .await;
    let plan_approval_id = rig
        .manager
        .permission_view(Some(&plan.id), &plan_perm.id)
        .unwrap()
        .approval_id
        .unwrap();
    rig.approvals.approve(&plan_approval_id);
    wait_until("plan allowed by owner device", || {
        rig.manager
            .permission_view(Some(&plan.id), &plan_perm.id)
            .is_some_and(|v| v.status == Status::Allowed)
    })
    .await;
    assert_eq!(
        rig.manager
            .permission_view(Some(&plan.id), &plan_perm.id)
            .unwrap()
            .resolution
            .unwrap()
            .by,
        "owner_device"
    );
}

#[tokio::test]
async fn switching_approve_all_on_allows_pending_tools_and_withdraws_their_approvals() {
    let rig = InProcessRig::start(true).await;

    // 1. Pending local agent tool request, filed as an owner approval while switch is off.
    let tool_agent = rig
        .manager
        .create(CreateRequest {
            provider: "mock".into(),
            cwd: rig.cwd(),
            title: Some("Waiting tool".into()),
            prompt: Some("lucina mock mcp permission demo/run_cmd".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    wait_until("tool request pending with approval", || {
        rig.manager.permissions(false).iter().any(|p| {
            p.agent_id.as_deref() == Some(tool_agent.id.as_str()) && p.approval_id.is_some()
        })
    })
    .await;
    let tool_perm = rig
        .manager
        .permissions(false)
        .into_iter()
        .find(|p| p.agent_id.as_deref() == Some(tool_agent.id.as_str()))
        .unwrap();
    let tool_approval_id = tool_perm.approval_id.clone().unwrap();

    // 2. Pending ext_ request with its own owner approval.
    let ext = rig
        .manager
        .request_external(
            ExternalRequest {
                kind: "external".into(),
                source: "secret-broker".into(),
                title: "Reveal key".into(),
                description: None,
                details: json!({"name": "KEY"}).as_object().cloned(),
                expires_in_sec: Some(120),
            },
            Origin::Local,
        )
        .unwrap();
    wait_until("ext approval attached", || {
        rig.manager
            .permission_view(None, &ext.id)
            .is_some_and(|v| v.approval_id.is_some())
    })
    .await;
    let ext_approval_id = rig
        .manager
        .permission_view(None, &ext.id)
        .unwrap()
        .approval_id
        .unwrap();

    // 3. Pending question (must remain pending).
    let q_agent = rig
        .manager
        .create(CreateRequest {
            provider: "mock".into(),
            cwd: rig.cwd(),
            prompt: Some("emit synthetic questions".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    wait_until("question pending", || {
        rig.manager
            .permissions(false)
            .iter()
            .any(|p| p.agent_id.as_deref() == Some(q_agent.id.as_str()))
    })
    .await;

    // 4. Pending plan approval (must remain pending and its approval must not be withdrawn).
    let plan_agent = rig
        .manager
        .create(CreateRequest {
            provider: "mock".into(),
            cwd: rig.cwd(),
            prompt: Some("emit synthetic plan approval".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    wait_until("plan pending with approval", || {
        rig.manager.permissions(false).iter().any(|p| {
            p.agent_id.as_deref() == Some(plan_agent.id.as_str()) && p.approval_id.is_some()
        })
    })
    .await;
    let plan_perm = rig
        .manager
        .permissions(false)
        .into_iter()
        .find(|p| p.agent_id.as_deref() == Some(plan_agent.id.as_str()))
        .unwrap();
    let plan_approval_id = plan_perm.approval_id.clone().unwrap();

    // Switching approve-all ON clears the pending local agent tool request and withdraws its approval.
    let (state, approved) = rig
        .manager
        .set_approve_all(true, Origin::Local)
        .await
        .unwrap();
    assert!(state.enabled);
    assert_eq!(approved, 1);

    wait_until("tool agent finishes", || {
        rig.manager
            .snapshot(&tool_agent.id)
            .is_ok_and(|s| s.status == AgentStatus::Idle)
    })
    .await;
    let tool_after = rig
        .manager
        .permission_view(Some(&tool_agent.id), &tool_perm.id)
        .unwrap();
    assert_eq!(tool_after.status, Status::Allowed);
    assert_eq!(tool_after.resolution.unwrap().by, "policy");

    // The tool's owner approval is withdrawn; the ext_ and plan approvals stay open.
    wait_until("tool approval withdrawn", || {
        rig.approvals.withdrawn().contains(&tool_approval_id)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(rig.approvals.withdrawn(), vec![tool_approval_id.clone()]);
    assert_eq!(rig.approvals.status_of(&tool_approval_id), "expired");
    assert_eq!(rig.approvals.status_of(&ext_approval_id), "pending");
    assert_eq!(rig.approvals.status_of(&plan_approval_id), "pending");

    // Non-tool requests remain pending.
    assert_eq!(
        rig.manager.permission_view(None, &ext.id).unwrap().status,
        Status::Pending
    );
    assert_eq!(
        rig.manager
            .permission_view(Some(&plan_agent.id), &plan_perm.id)
            .unwrap()
            .status,
        Status::Pending
    );
    assert!(rig
        .manager
        .permissions(false)
        .iter()
        .any(|p| p.agent_id.as_deref() == Some(q_agent.id.as_str())));
}

#[tokio::test]
async fn switch_off_bridge_filing_suppresses_duplicate_agent_push() {
    let rig = InProcessRig::start(true).await;
    assert!(!rig.manager.approve_all());

    // Agent tool request: bridge files an owner approval, so no separate agent push is sent.
    let agent = rig
        .manager
        .create(CreateRequest {
            provider: "mock".into(),
            cwd: rig.cwd(),
            title: Some("Single notification".into()),
            prompt: Some("lucina mock mcp permission demo/run_cmd".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    wait_until("agent approval attached", || {
        rig.manager
            .permissions(false)
            .iter()
            .any(|p| p.agent_id.as_deref() == Some(agent.id.as_str()) && p.approval_id.is_some())
    })
    .await;

    // External request: bridge files an owner approval, so no separate agent push is sent.
    let ext = rig
        .manager
        .request_external(
            ExternalRequest {
                kind: "external".into(),
                source: "secret-broker".into(),
                title: "Reveal secret".into(),
                description: None,
                details: json!({"name": "TOKEN"}).as_object().cloned(),
                expires_in_sec: Some(120),
            },
            Origin::Local,
        )
        .unwrap();
    wait_until("ext approval attached", || {
        rig.manager
            .permission_view(None, &ext.id)
            .is_some_and(|v| v.approval_id.is_some())
    })
    .await;

    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(rig.approvals.created().len(), 2);
    assert!(
        rig.notify.received().is_empty(),
        "expected no duplicate category=agent pushes when bridge filed approvals: {:?}",
        rig.notify.received()
    );
}

#[tokio::test]
async fn switch_off_bridge_off_sends_agent_push_as_today() {
    let rig = InProcessRig::start(false).await;
    assert!(!rig.manager.approve_all());

    let agent = rig
        .manager
        .create(CreateRequest {
            provider: "mock".into(),
            cwd: rig.cwd(),
            title: Some("Bridge off".into()),
            prompt: Some("lucina mock mcp permission demo/run_cmd".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    wait_until("agent request pending", || {
        rig.manager
            .permissions(false)
            .iter()
            .any(|p| p.agent_id.as_deref() == Some(agent.id.as_str()))
    })
    .await;

    let _ext = rig
        .manager
        .request_external(
            ExternalRequest {
                kind: "external".into(),
                source: "secret-broker".into(),
                title: "Reveal secret".into(),
                description: None,
                details: json!({"name": "TOKEN"}).as_object().cloned(),
                expires_in_sec: Some(120),
            },
            Origin::Local,
        )
        .unwrap();

    wait_until("two agent pushes delivered", || {
        rig.notify.received().len() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let pushes = rig.notify.received();
    assert_eq!(pushes.len(), 2, "{pushes:?}");
    assert!(pushes.iter().all(|p| p["category"] == "agent"));
    assert!(pushes
        .iter()
        .any(|p| p["data"]["kind"] == "agent" && p["data"]["reason"] == "permission"));
    assert!(pushes
        .iter()
        .any(|p| p["data"]["kind"] == "external" && p["data"]["reason"] == "permission"));
    assert!(rig.approvals.created().is_empty());
}

#[tokio::test]
async fn switch_off_bridge_failure_falls_back_to_agent_push_once() {
    let rig = InProcessRig::start(true).await;
    assert!(!rig.manager.approve_all());

    // Non-retryable refusal (400): fallback agent push goes once.
    rig.approvals.fail_create_with(400);
    let agent = rig
        .manager
        .create(CreateRequest {
            provider: "mock".into(),
            cwd: rig.cwd(),
            title: Some("Bridge refused".into()),
            prompt: Some("lucina mock mcp permission demo/run_cmd".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    wait_until("fallback push for refused agent request", || {
        rig.notify
            .received()
            .iter()
            .any(|p| p["data"]["agentId"] == agent.id.as_str())
    })
    .await;

    // Retryable server failure (500): fallback agent push goes once even across retries.
    rig.approvals.fail_create_with(500);
    let ext = rig
        .manager
        .request_external(
            ExternalRequest {
                kind: "external".into(),
                source: "secret-broker".into(),
                title: "Server down".into(),
                description: None,
                details: json!({"name": "TOKEN"}).as_object().cloned(),
                expires_in_sec: Some(120),
            },
            Origin::Local,
        )
        .unwrap();
    wait_until("fallback push for retryable failure", || {
        rig.notify
            .received()
            .iter()
            .any(|p| p["data"]["permissionId"] == ext.id.as_str())
    })
    .await;
    // Wait past several retry intervals to verify no duplicate fallback pushes are sent.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let pushes = rig.notify.received();
    assert_eq!(
        pushes.len(),
        2,
        "expected exactly one fallback push per failed request: {pushes:?}"
    );
    assert!(rig.approvals.created().is_empty());
}

#[tokio::test]
async fn switch_off_question_sends_agent_push_even_with_bridge_on() {
    let rig = InProcessRig::start(true).await;
    assert!(!rig.manager.approve_all());

    let q = rig
        .manager
        .create(CreateRequest {
            provider: "mock".into(),
            cwd: rig.cwd(),
            prompt: Some("emit synthetic questions".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    wait_until("question push delivered", || {
        rig.notify
            .received()
            .iter()
            .any(|p| p["data"]["agentId"] == q.id.as_str())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.notify.received().len(), 1);
    assert!(rig.approvals.created().is_empty());
}
