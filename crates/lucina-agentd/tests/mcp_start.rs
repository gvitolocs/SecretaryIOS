//! What an MCP caller — the owner's ChatGPT, through secretary-server — may start on the
//! daemon: a task, a run/change/finding id and a work job narrowed to the free qoder lane in
//! a managed worktree. Never at delegation depth 1 (an agent delegating through the owner's
//! MCP), and never the owner-only routes: resume, adopt, merge, deploy, id state, import.

mod common;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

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
        repo_and_worktree(self.root.path(), name)
    }

    fn post(&self, path: &str, origin: &str, depth: Option<&str>, body: &Value) -> (u16, Value) {
        let mut h: Vec<(&str, String)> = vec![("X-Lucina-Origin", origin.to_string())];
        if let Some(d) = depth {
            h.push(("X-Lucina-Delegation-Depth", d.to_string()));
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

/// A repo at `root/proj/<name>` with one commit, and a managed worktree of it under
/// `root/wt/<name>/tm` (the only cwd the worktree guard lets an agent start in).
/// Returns the main checkout and the worktree.
fn repo_and_worktree(root: &Path, name: &str) -> (PathBuf, PathBuf) {
    let main = root.join("proj").join(name);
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
    let wt = root.join("wt").join(name).join("tm");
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

/// `POST /agents` as the owner.
fn create(d: &Daemon, body: &Value) -> (u16, Value) {
    http(
        d.socket().as_path(),
        "POST",
        "/agents",
        &[("X-Lucina-Origin", "local".into())],
        Some(body),
    )
}

/// The agents the daemon holds, as `GET /agents` answers.
fn agents(d: &Daemon) -> Vec<Value> {
    let (status, out) = http(
        d.socket().as_path(),
        "GET",
        "/agents",
        &[("X-Lucina-Origin", "local".into())],
        None,
    );
    assert_eq!(status, 200, "{out}");
    out["agents"].as_array().cloned().unwrap_or_default()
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

#[test]
fn the_capabilities_endpoint_answers() {
    let e = Env::start();
    let (status, body) = http(
        e.d.socket().as_path(),
        "GET",
        "/capabilities",
        &[("X-Lucina-Origin", "local".into())],
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["defaultProvider"], "qoder", "{body}");
    // None of them is installed here, so the order is the configured one; the local model is not in it.
    assert_eq!(
        body["autoOrder"],
        json!(["qoder", "antigravity", "opencode", "claude"]),
        "{body}"
    );
    assert_eq!(body["aliases"]["qwen"], "lucinacode", "{body}");
    let providers = body["providers"].as_array().expect("providers array");
    assert!(
        providers.iter().any(|p| p["id"] == "qoder"),
        "qoder is named even when its binary is missing: {body}"
    );
    assert!(body["limits"]["maxAgentsPerCaller"].is_number(), "{body}");
    assert!(body["browser"]["engine"].is_string(), "{body}");
}

#[test]
fn projects_init_scaffolds_and_registers_a_project() {
    let e = Env::start();
    let body = json!({
        "name": "My Test Project",
        "group": "Work",
        "description": "A scaffolded project.",
        "createWorkspace": false,
    });
    let (status, out) = e.post("/projects/init", "local", None, &body);
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["created"], true, "{out}");
    let repo = PathBuf::from(out["repoPath"].as_str().expect("repoPath"));
    assert!(repo.is_dir(), "{out}");
    let readme = std::fs::read_to_string(repo.join("README.md")).expect("README.md");
    assert!(readme.starts_with("# My Test Project"), "{readme}");
    assert!(repo.join(".gitignore").is_file(), "{out}");
    assert!(repo.join(".git").exists(), "{out}");
    assert_eq!(out["workspace"], Value::Null, "{out}");

    // The same name again is a conflict, not a second scaffold.
    let (status, out) = e.post("/projects/init", "local", None, &body);
    assert_eq!(status, 409, "{out}");
    assert_eq!(
        out["error"]["code"].as_str(),
        Some("PROJECT_EXISTS"),
        "{out}"
    );

    // A group outside the whitelist is refused.
    let bad = json!({"name": "Other", "group": "Nope", "createWorkspace": false});
    let (status, out) = e.post("/projects/init", "local", None, &bad);
    assert_eq!(status, 400, "{out}");
    assert_eq!(
        out["error"]["code"].as_str(),
        Some("INVALID_GROUP"),
        "{out}"
    );

    // An MCP caller delegated by an agent (depth 1) may not bootstrap.
    let (status, out) = e.post("/projects/init", "mcp:test", Some("1"), &body);
    assert_eq!(status, 403, "{out}");
    assert_eq!(
        out["error"]["code"].as_str(),
        Some("DELEGATION_DEPTH"),
        "{out}"
    );
}

#[test]
fn a_missing_workspace_is_refused_before_a_slot_is_taken() {
    let e = Env::start();
    let ghost = e.root.path().join("ghost-workspace");
    let body = json!({"provider": "mock", "cwd": ghost.display().to_string(), "prompt": "hi"});
    let (status, out) = e.post("/agents", "local", None, &body);
    assert_eq!(status, 400, "{out}");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("WORKSPACE_MISSING"),
        "{out}"
    );
}

#[test]
fn mcp_caller_auto_provider_resolves_through_prepare_create() {
    let e = Env::start();
    let (_, wt) = e.repo("AutoProvider");

    // LA-C158: an MCP caller's `auto` is resolved in `prepare_create`, before `supervise`
    // looks the provider up. The test daemon runs `--no-real-providers` with only the dev
    // mocks, so no agent the router knows is registered: the create must answer 503
    // PROVIDER_TRIPPED from the resolver — never the old 400 UNKNOWN_PROVIDER naming the
    // alias itself, which is what `supervise` answered when it saw `auto` first.
    for provider in ["auto", ""] {
        let body = json!({
            "provider": provider,
            "cwd": wt.display().to_string(),
            "prompt": "hi",
            "queue": true,
        });
        let (status, out) = e.post("/agents", "mcp:chatgpt", None, &body);
        assert_eq!(status, 503, "provider {provider:?}: {out}");
        assert_eq!(
            out["error"]["code"].as_str(),
            Some("PROVIDER_TRIPPED"),
            "provider {provider:?}: {out}"
        );
        let message = out["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("every agent is out") && message.contains("qoder: not installed"),
            "provider {provider:?}: {out}"
        );
        assert!(
            !message.contains("Unknown agent provider"),
            "provider {provider:?}: {out}"
        );
    }

    // The `qwen` alias is normalized to `lucinacode` before `supervise` too, so the refusal
    // names the resolved provider, not the alias.
    let body = json!({
        "provider": "qwen",
        "cwd": wt.display().to_string(),
        "prompt": "hi",
        "queue": true,
    });
    let (status, out) = e.post("/agents", "mcp:chatgpt", None, &body);
    assert_eq!(status, 400, "{out}");
    assert_eq!(
        out["error"]["code"].as_str(),
        Some("UNKNOWN_PROVIDER"),
        "{out}"
    );
    let message = out["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("lucinacode"),
        "the alias resolved before supervise: {out}"
    );
    assert!(!message.contains("qwen"), "{out}");
}

#[test]
fn work_logs_for_an_unknown_job_is_not_found() {
    let e = Env::start();
    let (status, out) = http(
        e.d.socket().as_path(),
        "GET",
        "/work/no-such-job/logs",
        &[("X-Lucina-Origin", "local".into())],
        None,
    );
    assert_eq!(status, 404, "{out}");
}

#[test]
fn a_caller_past_its_cap_queues_in_order() {
    let root = tempfile::tempdir().unwrap();
    let (_, wt) = repo_and_worktree(root.path(), "Queue");

    // Two agents per caller: the first two take the slots, the rest queue, bounded FIFO.
    let env = vec![
        ("WT_ROOT", root.path().join("wt").display().to_string()),
        (
            "WT_PROJECTS",
            root.path().join("proj").display().to_string(),
        ),
        ("LUCINA_AGENTD_MAX_AGENTS_PER_CALLER", "2".to_string()),
        ("LUCINA_AGENTD_MAX_QUEUED_PER_CALLER", "10".to_string()),
    ];
    let d = Daemon::start_with_env(&env);
    let cwd = wt.display().to_string();
    let mut live = 0;
    let mut queued = 0;
    for i in 0..5 {
        // A prompt, so the mock runs a long turn: only a running agent holds a slot, and a
        // create that settled at once would leave nothing to queue behind.
        let body = json!({
            "provider": "mock",
            "cwd": cwd,
            "prompt": "five minutes of stream",
            "queue": true,
        });
        let (status, out) = create(&d, &body);
        assert_eq!(status, 200, "{body}: {out}");
        if out["labels"]["lucina.queued"].as_str() == Some("true") {
            queued += 1;
            assert_eq!(
                out["labels"]["lucina.queue-position"].as_str(),
                Some(queued.to_string().as_str()),
                "queue position for agent {i}: {out}"
            );
        } else {
            live += 1;
        }
    }
    assert_eq!(live, 2, "the first two take the per-caller slots");
    assert_eq!(queued, 3, "the rest queue, bounded FIFO");
}

#[test]
fn a_twenty_task_batch_queues_and_drains_to_idle() {
    let root = tempfile::tempdir().unwrap();
    let (_, wt) = repo_and_worktree(root.path(), "Batch");

    // Twenty tasks against two run slots, in a queue with room for thirty: none is refused,
    // none is dropped, and the queue empties by itself.
    let env = vec![
        ("WT_ROOT", root.path().join("wt").display().to_string()),
        (
            "WT_PROJECTS",
            root.path().join("proj").display().to_string(),
        ),
        ("LUCINA_AGENTD_MAX_AGENTS_PER_CALLER", "2".to_string()),
        ("LUCINA_AGENTD_MAX_QUEUED_PER_CALLER", "30".to_string()),
    ];
    let d = Daemon::start_with_env(&env);
    let cwd = wt.display().to_string();
    let mut ids = Vec::new();
    let mut queued = 0;
    for i in 0..20 {
        // A quarter-second turn: the two running tasks still hold both slots while the rest of
        // the batch is posted, and the whole queue empties in a few seconds.
        let body = json!({
            "provider": "mock",
            "cwd": cwd,
            "prompt": format!(
                "delay synthetic user message by 250ms, then lucina mock write t{i}.txt=done"
            ),
            "queue": true,
        });
        let (status, out) = create(&d, &body);
        assert_eq!(status, 200, "task {i} was refused: {out}");
        let id = out["id"].as_str().unwrap_or_default().to_owned();
        assert!(!id.is_empty(), "task {i} came back without an id: {out}");
        if out["labels"]["lucina.queued"].as_str() == Some("true") {
            queued += 1;
            assert!(
                out["labels"]["lucina.queue-position"].as_str().is_some(),
                "a queued task knows its place: {out}"
            );
        }
        ids.push(id);
    }
    assert!(
        queued >= 2,
        "a batch of twenty over two slots queues, got {queued}"
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let list = agents(&d);
        let waiting = list
            .iter()
            .filter(|a| a["labels"]["lucina.queued"].as_str() == Some("true"))
            .count();
        let settled = ids
            .iter()
            .filter(|id| {
                list.iter().any(|a| {
                    a["id"].as_str() == Some(id.as_str())
                        && matches!(a["status"].as_str(), Some("idle") | Some("closed"))
                })
            })
            .count();
        if settled == ids.len() && waiting == 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the queue stalled: {settled} of {} settled, {waiting} still waiting",
            ids.len()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}
