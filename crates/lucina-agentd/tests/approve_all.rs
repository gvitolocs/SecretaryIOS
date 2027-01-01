//! Tests for the owner's approve-all permission switch and single-notification behavior.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{daemon_command, Daemon, Guard, LAGENT};
use serde_json::{json, Value};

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
