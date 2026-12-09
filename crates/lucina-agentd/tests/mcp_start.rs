//! What an MCP caller — the owner's ChatGPT, through secretary-server — may start on the
//! daemon: a task, a run/change/finding id and a work job narrowed to the free qoder lane in
//! a managed worktree. Never at delegation depth 1 (an agent delegating through the owner's
//! MCP), and never the owner-only routes: resume, adopt, merge, deploy, id state, import.

mod common;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::Daemon;
use serde_json::{json, Value};

struct Env {
    root: tempfile::TempDir,
    d: Daemon,
}

impl Env {
    fn start() -> Env {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("proj")).unwrap();
        std::fs::create_dir_all(root.path().join("wt")).unwrap();
        let env = vec![
            ("WT_ROOT", root.path().join("wt").display().to_string()),
            (
                "WT_PROJECTS",
                root.path().join("proj").display().to_string(),
            ),
        ];
        Env {
            root,
            d: Daemon::start_with_env(&env),
        }
    }

    /// A repo at `root/proj/<name>` with one commit, and a worktree of it under
    /// `root/wt/<name>/tm`. Returns the two paths.
    fn repo(&self, name: &str) -> (PathBuf, PathBuf) {
        let main = self.root.path().join("proj").join(name);
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        std::fs::write(main.join("README"), "hi\n").unwrap();
        git(&main, &["add", "."]);
        git(
            &main,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        let wt = self.root.path().join("wt").join(name).join("tm");
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "tm",
                &wt.display().to_string(),
            ],
        );
        (main, wt)
    }

    fn post(&self, path: &str, origin: &str, depth: Option<&str>, body: &Value) -> (u16, Value) {
        let mut h: Vec<(&str, String)> = vec![("X-Lucina-Origin".into(), origin.to_string())];
        if let Some(d) = depth {
            h.push(("X-Lucina-Delegation-Depth".into(), d.to_string()));
        }
        http(self.d.socket().as_path(), "POST", path, &h, Some(body))
    }

    /// The owner registers the lead `LA` and the area `AR`, so an MCP row can point at them.
    fn ledger(&self) {
        for body in [
            json!({"kind": "lead", "code": "LA", "title": "Lead A"}),
            json!({"kind": "area", "code": "AR", "lead": "LA", "title": "Area R"}),
        ] {
            let (status, out) = self.post("/ids", "local", None, &body);
            assert_eq!(status, 200, "{body}: {out}");
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn http(
    socket: &Path,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: Option<&Value>,
) -> (u16, Value) {
    let mut s = UnixStream::connect(socket).expect("connect");
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if method != "GET" {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    req.push_str(&format!("\r\n{body}"));
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (head, rest) = raw.split_once("\r\n\r\n").expect("response");
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    (
        status,
        serde_json::from_str(rest.trim()).unwrap_or(Value::Null),
    )
}

/// A work start with the shape an MCP caller is allowed to send.
fn work_body(workspace: &Path) -> Value {
    json!({
        "lead": "LA",
        "change": "LA-C900",
        "lane": "qoder",
        "workspace": workspace.display().to_string(),
        "spec": "Do the thing.",
        "cost": "build",
    })
}

#[test]
fn mcp_starts_work_only_in_a_managed_worktree() {
    let e = Env::start();
    let (main, wt) = e.repo("SecretaryWork");

    // A main checkout is refused outright, however the rest of the request looks.
    let (status, body) = e.post("/work", "mcp:test", None, &work_body(&main));
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("worktree"),
        "{body}"
    );

    // So is a paid lane, a chain and a verify command.
    for (what, patch) in [
        ("lane", json!({"lane": "claude", "model": "opus"})),
        ("chain", json!({"chain": "review"})),
        ("verify", json!({"verify": "cargo test"})),
    ] {
        let mut b = work_body(&wt);
        for (k, v) in patch.as_object().unwrap() {
            b[k] = v.clone();
        }
        let (status, body) = e.post("/work", "mcp:test", None, &b);
        assert_eq!(status, 403, "{what}: {body}");
    }

    // The shape that passes the MCP check is not refused *as an MCP caller*: whatever comes
    // next is the ordinary work validation (the lane binary, the ids, the spec), not a gate.
    let (status, body) = e.post("/work", "mcp:test", None, &work_body(&wt));
    assert_ne!(status, 403, "{body}");

    // The owner sends the same body without the MCP narrowing and is not blocked by it.
    let (owner, _) = e.post("/work", "local", None, &work_body(&main));
    assert_ne!(owner, 403);
}

#[test]
fn mcp_issues_only_a_run_a_change_or_a_finding() {
    let e = Env::start();
    e.ledger();
    for kind in ["change", "finding"] {
        let body = json!({"kind": kind, "lead": "LA", "area": "AR", "title": format!("a {kind}")});
        let (status, row) = e.post("/ids", "mcp:test", None, &body);
        assert_eq!(status, 200, "{kind}: {row}");
    }
    // A run declared by hand names who stands behind it; the caller origin is enough.
    let (status, row) = e.post(
        "/ids",
        "mcp:test",
        None,
        &json!({"kind": "run", "lead": "LA", "title": "a run", "agent": "mcp:test"}),
    );
    assert_eq!(status, 200, "{row}");
    assert_eq!(row["by"].as_str(), Some("mcp:test"), "{row}");

    for kind in ["lead", "area", "version"] {
        let body = json!({"kind": kind, "code": "XX", "lead": "LA", "title": format!("a {kind}")});
        let (status, row) = e.post("/ids", "mcp:test", None, &body);
        assert_eq!(status, 403, "{kind}: {row}");
        assert_eq!(
            row["error"]["code"].as_str(),
            Some("OWNER_ONLY"),
            "{kind}: {row}"
        );
    }
}

#[test]
fn a_delegated_mcp_caller_starts_nothing() {
    let e = Env::start();
    e.ledger();
    let (_, wt) = e.repo("SecretaryWork");
    for (path, body) in [
        ("/work", work_body(&wt)),
        (
            "/ids",
            json!({"kind": "change", "lead": "LA", "title": "t"}),
        ),
        (
            "/pipeline/tasks",
            json!({"title": "t", "repo": e.root.path().join("proj/Repo").display().to_string()}),
        ),
    ] {
        let (status, out) = e.post(path, "mcp:test", Some("1"), &body);
        assert_eq!(status, 403, "{path}: {out}");
        assert_eq!(
            out["error"]["code"].as_str(),
            Some("DELEGATION_DEPTH"),
            "{path}: {out}"
        );
    }
    // An unreadable depth is refused too, not read as 0; a stated 0 is the same as none.
    let (status, out) = e.post(
        "/ids",
        "mcp:test",
        Some("one"),
        &json!({"kind": "change", "lead": "LA", "title": "t"}),
    );
    assert_eq!(status, 403, "{out}");
    let (status, out) = e.post(
        "/ids",
        "mcp:test",
        Some("0"),
        &json!({"kind": "change", "lead": "LA", "title": "u"}),
    );
    assert_eq!(status, 200, "{out}");
}

#[test]
fn the_owner_only_routes_stay_owner_only() {
    let e = Env::start();
    for (path, body) in [
        ("/work/r001/resume", json!({})),
        ("/ids/LA-C001/state", json!({"state": "done"})),
        ("/ids/import", json!({"tsv": ""})),
        (
            "/pipeline/tasks/adopt",
            json!({"path": "/nonexistent", "title": "t", "owner": "LA", "session": "s"}),
        ),
        ("/pipeline/merge", json!({"workspace": "/nonexistent"})),
        ("/pipeline/deploy", json!({"runtime": "x"})),
    ] {
        let (status, out) = e.post(path, "mcp:test", Some("0"), &body);
        assert_eq!(status, 403, "{path}: {out}");
        assert_eq!(
            out["error"]["code"].as_str(),
            Some("OWNER_ONLY"),
            "{path}: {out}"
        );
    }
}
