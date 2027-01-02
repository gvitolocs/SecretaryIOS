//! End-to-end tests for TC-C107 (AGENT-22): one workspace per folder, rollback on refused
//! create, concurrent create deduplication, and `workspace join-duplicates`.
//!
//! Uses only the mock provider, a scratch state dir, and temp dirs under `tempfile::tempdir()`.
//! Never reads the real store or `~/Projects`.

mod common;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use common::{Daemon, LAGENT};
use lucina_agentd::manager::{CreateRequest, Manager, ManagerError, Options};
use lucina_agentd::provider::{
    EventSink, Provider, ProviderError, ProviderInfo, Session, SessionConfig,
};
use lucina_agentd::store::Store;
use lucina_agents::types::{Capabilities, PersistenceHandle};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

struct Env {
    root: tempfile::TempDir,
    d: Daemon,
}

impl Env {
    fn start_with_env(extra: &[(&str, String)]) -> Env {
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(root.path().join("proj")).unwrap();
        std::fs::create_dir_all(root.path().join("wt")).unwrap();
        let mut env = vec![
            ("WT_ROOT", root.path().join("wt").display().to_string()),
            (
                "WT_PROJECTS",
                root.path().join("proj").display().to_string(),
            ),
            ("LUCINA_AGENTD_METADATA_PROVIDER", "off".into()),
        ];
        env.extend(extra.iter().cloned());
        let d = Daemon::start_with_env(&env);
        Env { root, d }
    }

    fn start() -> Env {
        Self::start_with_env(&[])
    }

    fn lagent(&self, args: &[&str]) -> common::Run {
        common::run(
            Command::new(LAGENT)
                .args(args)
                .env("LUCINA_AGENTD_SOCKET", self.d.socket())
                .env_remove("LUCINA_WORKSPACE_ID")
                .env_remove("LUCINA_AGENT_ID"),
        )
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.push("--json");
        let r = self.lagent(&a);
        assert_eq!(r.code, 0, "lagent {args:?} failed: {}", r.stderr);
        serde_json::from_str(&r.stdout)
            .unwrap_or_else(|e| panic!("lagent {args:?}: {e}: {}", r.stdout))
    }

    fn http(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
        let mut s = UnixStream::connect(self.d.socket()).unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        let raw = String::from_utf8_lossy(&raw).to_string();
        let (head, rest) = raw.split_once("\r\n\r\n").unwrap();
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
            serde_json::from_str(text.trim()).unwrap_or(Value::String(text)),
        )
    }

    fn active_workspaces(&self) -> Vec<Value> {
        self.http("GET", "/workspaces?background=true", None).1["workspaces"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn db(&self) -> Connection {
        Connection::open(self.d.state().join("agents.db")).unwrap()
    }

    fn restart(&mut self) {
        let extra = vec![
            ("WT_ROOT", self.root.path().join("wt").display().to_string()),
            (
                "WT_PROJECTS",
                self.root.path().join("proj").display().to_string(),
            ),
            ("LUCINA_AGENTD_METADATA_PROVIDER", "off".into()),
        ];
        assert_eq!(
            self.d.guard.terminate(Duration::from_secs(5)),
            Some(0),
            "clean exit on SIGTERM"
        );
        self.d.guard = common::spawn_daemon_env(self.d.dir.path(), &extra);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn snapshot_dir(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            if path.is_dir() {
                walk(base, &path, out);
            } else if path.is_file() {
                out.insert(
                    path.strip_prefix(base).unwrap().to_path_buf(),
                    std::fs::read(&path).unwrap(),
                );
            }
        }
    }
    walk(root, root, &mut out);
    out
}

#[test]
fn second_run_reuses_follows_links_and_ignores_archived() {
    let e = Env::start();
    let dir = e.root.path().join("plain-folder");
    std::fs::create_dir_all(&dir).unwrap();
    let link = e.root.path().join("plain-link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();

    let first = e.json(&[
        "run",
        "--provider",
        "mock/e2e-fast-stream",
        "--cwd",
        &dir.display().to_string(),
        "first",
    ]);
    assert_eq!(first["status"], "completed");
    let ws1 = e.active_workspaces();
    assert_eq!(ws1.len(), 1, "{ws1:?}");
    let id1 = ws1[0]["workspaceId"].as_str().unwrap().to_string();

    // Second run in the same folder reuses the workspace.
    let second = e.json(&[
        "run",
        "--provider",
        "mock/e2e-fast-stream",
        "--cwd",
        &dir.display().to_string(),
        "second",
    ]);
    assert_eq!(second["status"], "completed");
    let ws2 = e.active_workspaces();
    assert_eq!(ws2.len(), 1, "{ws2:?}");
    assert_eq!(ws2[0]["workspaceId"], id1);

    // Third run through a symlink to the same folder also reuses it.
    let third = e.json(&[
        "run",
        "--provider",
        "mock/e2e-fast-stream",
        "--cwd",
        &link.display().to_string(),
        "third",
    ]);
    assert_eq!(third["status"], "completed");
    let ws3 = e.active_workspaces();
    assert_eq!(ws3.len(), 1, "{ws3:?}");
    assert_eq!(ws3[0]["workspaceId"], id1);

    // Archive it: a new run must register a fresh workspace, not silently unarchive the old one.
    let arch = e.http(
        "POST",
        &format!("/workspaces/{id1}/archive"),
        Some(&json!({})),
    );
    assert_eq!(arch.0, 200, "{arch:?}");
    assert!(e.active_workspaces().is_empty());

    let fourth = e.json(&[
        "run",
        "--provider",
        "mock/e2e-fast-stream",
        "--cwd",
        &dir.display().to_string(),
        "fourth",
    ]);
    assert_eq!(fourth["status"], "completed");
    let ws4 = e.active_workspaces();
    assert_eq!(ws4.len(), 1, "{ws4:?}");
    let id2 = ws4[0]["workspaceId"].as_str().unwrap();
    assert_ne!(id2, id1);
    let old = e.http("GET", &format!("/workspaces/{id1}"), None).1;
    assert!(
        old["archivedAt"].is_string(),
        "archived workspace must stay archived: {old}"
    );
}

#[test]
fn refusal_leaves_no_entry_and_preserves_existing() {
    // 1. AGENT_LIMIT on a fresh folder leaves 0 entries (`MAX_AGENTS_HOST=0` disables the cap,
    // so cap creates per minute to 1, consume it on `allowed`, then hit AGENT_LIMIT on `limited`).
    let e_limit = Env::start_with_env(&[("LUCINA_AGENTD_MAX_CREATES_PER_MINUTE", "1".into())]);
    let allowed = e_limit.root.path().join("allowed");
    let dir = e_limit.root.path().join("limited");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let ok = e_limit.json(&[
        "run",
        "--provider",
        "mock/e2e-fast-stream",
        "--cwd",
        &allowed.display().to_string(),
        "uses cap",
    ]);
    assert_eq!(ok["status"], "completed");
    let r = e_limit.lagent(&[
        "run",
        "--provider",
        "mock/e2e-fast-stream",
        "--cwd",
        &dir.display().to_string(),
        "blocked",
        "--json",
    ]);
    assert_eq!(r.code, 1, "stdout={} stderr={}", r.stdout, r.stderr);
    assert!(
        r.stderr.contains("AGENT_LIMIT") || r.stdout.contains("AGENT_LIMIT"),
        "stdout={} stderr={}",
        r.stdout,
        r.stderr
    );
    let limited_canon = std::fs::canonicalize(&dir).unwrap().display().to_string();
    let limited_ws: Vec<_> = e_limit
        .active_workspaces()
        .into_iter()
        .filter(|w| w["cwd"].as_str() == Some(limited_canon.as_str()))
        .collect();
    assert!(
        limited_ws.is_empty(),
        "refused create must leave no workspace: {limited_ws:?}"
    );

    // 2. Unknown provider on a fresh folder leaves 0 entries; existing workspace stays intact.
    let e = Env::start();
    let fresh = e.root.path().join("fresh-refused");
    std::fs::create_dir_all(&fresh).unwrap();
    let r = e.lagent(&[
        "run",
        "--provider",
        "no-such-provider/model",
        "--cwd",
        &fresh.display().to_string(),
        "nope",
        "--json",
    ]);
    assert_eq!(r.code, 1);
    assert!(e.active_workspaces().is_empty());

    // 3. Worktree guard refusal on a protected main checkout leaves 0 entries.
    let repo = e.root.path().join("proj/Protected");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README"), "hi\n").unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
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
    let r = e.lagent(&[
        "run",
        "--provider",
        "mock/e2e-fast-stream",
        "--cwd",
        &repo.display().to_string(),
        "edit",
        "--json",
    ]);
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("WORKSPACE_GUARD"), "{}", r.stderr);
    assert!(e.active_workspaces().is_empty());

    // 4. Pre-existing workspace survives a refused create.
    let existing_dir = e.root.path().join("existing");
    std::fs::create_dir_all(&existing_dir).unwrap();
    let made = e.http(
        "POST",
        "/workspaces",
        Some(&json!({"isolation": "local", "path": existing_dir.display().to_string()})),
    );
    assert_eq!(made.0, 200);
    let existing_id = made.1["workspace"]["workspaceId"]
        .as_str()
        .unwrap()
        .to_string();
    let r = e.lagent(&[
        "run",
        "--provider",
        "no-such-provider/model",
        "--cwd",
        &existing_dir.display().to_string(),
        "nope",
        "--json",
    ]);
    assert_eq!(r.code, 1);
    let ws = e.active_workspaces();
    assert_eq!(ws.len(), 1);
    assert_eq!(ws[0]["workspaceId"], existing_id);
}

#[test]
fn two_creates_at_once_register_one() {
    let e = Env::start();
    let dir = e.root.path().join("race-dir");
    std::fs::create_dir_all(&dir).unwrap();
    let cwd = dir.display().to_string();
    let sock = e.d.socket();
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for i in 0..2 {
        let sock = sock.clone();
        let cwd = cwd.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let body = json!({
                "provider": "mock/e2e-fast-stream",
                "cwd": cwd,
                "prompt": format!("race {i}")
            })
            .to_string();
            let req = format!(
                "POST /agents HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            barrier.wait();
            let mut s = UnixStream::connect(&sock).unwrap();
            s.write_all(req.as_bytes()).unwrap();
            let mut raw = Vec::new();
            s.read_to_end(&mut raw).unwrap();
            let raw = String::from_utf8_lossy(&raw).to_string();
            let (head, rest) = raw.split_once("\r\n\r\n").unwrap();
            let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
            let v: Value = serde_json::from_str(rest.trim()).unwrap();
            (status, v)
        }));
    }
    let mut ids = Vec::new();
    for h in handles {
        let (status, v) = h.join().unwrap();
        assert_eq!(status, 200, "{v}");
        ids.push(v["workspaceId"].as_str().unwrap().to_string());
    }
    assert_eq!(ids[0], ids[1], "both creates must share one workspace");
    let ws = e.active_workspaces();
    assert_eq!(ws.len(), 1, "{ws:?}");
}

#[test]
fn join_duplicates_dry_run_apply_moves_everything_and_backs_up() {
    let mut e = Env::start();
    let dir = e.root.path().join("dup-dir");
    std::fs::create_dir_all(&dir).unwrap();
    let child_dir = e.root.path().join("child-dir");
    std::fs::create_dir_all(&child_dir).unwrap();

    // Create 3 duplicate active local workspaces on `dir`, plus one child workspace.
    let make = |p: &Path| {
        let r = e.http(
            "POST",
            "/workspaces",
            Some(&json!({"isolation": "local", "path": p.display().to_string()})),
        );
        assert_eq!(r.0, 200, "{r:?}");
        r.1["workspace"]["workspaceId"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let w1 = make(&dir);
    std::thread::sleep(Duration::from_millis(20));
    let w2 = make(&dir);
    std::thread::sleep(Duration::from_millis(20));
    let w3 = make(&dir);
    let child = make(&child_dir);

    // Give w2 an agent (runs cleanly), wait until idle.
    let agent = e.http(
        "POST",
        "/agents",
        Some(&json!({
            "provider": "mock/e2e-fast-stream",
            "cwd": dir.display().to_string(),
            "workspaceId": w2,
            "prompt": "stay on w2"
        })),
    );
    assert_eq!(agent.0, 200, "{agent:?}");
    let agent_id = agent.1["id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let s = e.http("GET", &format!("/agents/{agent_id}"), None).1["status"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if s == "idle" {
            break;
        }
        assert!(Instant::now() < deadline, "agent never went idle: {s}");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Give w3 an agent too (so we verify agent moves from w3 -> w2 without changing state).
    let agent3 = e.http(
        "POST",
        "/agents",
        Some(&json!({
            "provider": "mock/e2e-fast-stream",
            "cwd": dir.display().to_string(),
            "workspaceId": w3,
            "prompt": "move from w3"
        })),
    );
    assert_eq!(agent3.0, 200, "{agent3:?}");
    let agent3_id = agent3.1["id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let s = e.http("GET", &format!("/agents/{agent3_id}"), None).1["status"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if s == "idle" {
            break;
        }
        assert!(Instant::now() < deadline, "agent3 never went idle: {s}");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Link child -> w3 via PATCH.
    let patched = e.http(
        "PATCH",
        &format!("/workspaces/{child}"),
        Some(&json!({"parentWorkspaceId": w3})),
    );
    assert_eq!(patched.0, 200, "{patched:?}");

    // Seed a pipeline task (with flaw), job, device lease and claude session on w3 in SQLite,
    // then restart daemon so Manager loads them cleanly.
    {
        let db = e.db();
        let task = json!({
            "workspaceId": w3,
            "title": "Fix bug",
            "repo": dir.display().to_string(),
            "branch": "main",
            "trunk": "main",
            "via": "start",
            "createdAt": "2026-12-01T00:00:00.000Z",
            "flaw": "fl-123",
            "flawTarget": "web"
        });
        db.execute(
            "INSERT OR REPLACE INTO pipeline_tasks (id, record) VALUES (?1, ?2)",
            params![w3, task.to_string()],
        )
        .unwrap();
        let job = json!({
            "jobId": "job-1",
            "seq": 1,
            "kind": "merge",
            "state": "succeeded",
            "workspaceId": w3,
            "repo": dir.display().to_string(),
            "keep": false,
            "priority": false,
            "spec": {
                "jobId": "job-1",
                "kind": "merge",
                "repo": dir.display().to_string(),
                "trunk": "main",
                "workRoot": e.root.path().join("wt").display().to_string(),
                "targetDir": e.root.path().join("target").display().to_string()
            },
            "createdAt": "2026-12-01T00:00:00.000Z"
        });
        db.execute(
            "INSERT OR REPLACE INTO pipeline_jobs (id, seq, state, record) VALUES (?1, ?2, ?3, ?4)",
            params!["job-1", 1, "succeeded", job.to_string()],
        )
        .unwrap();
        let lease = json!({
            "device": "iphone",
            "holder": "local_test",
            "purpose": "test",
            "acquiredAt": "2026-12-01T00:00:00.000Z",
            "expiresAt": "2027-12-01T00:00:00.000Z",
            "workspaceId": w3
        });
        db.execute(
            "INSERT OR REPLACE INTO device_leases (device, record) VALUES (?1, ?2)",
            params!["iphone", lease.to_string()],
        )
        .unwrap();
        let session = json!({
            "sessionId": "local_sess1",
            "agentId": agent_id,
            "host": "nezopt",
            "workspaces": [w2, w3],
            "lastSeenMs": 1000
        });
        db.execute(
            "INSERT OR REPLACE INTO claude_sessions (id, record) VALUES (?1, ?2)",
            params!["local_sess1", session.to_string()],
        )
        .unwrap();
    }
    e.restart();
    let status_before = e.http("GET", &format!("/agents/{agent_id}"), None).1["status"]
        .as_str()
        .unwrap()
        .to_string();
    let status3_before = e.http("GET", &format!("/agents/{agent3_id}"), None).1["status"]
        .as_str()
        .unwrap()
        .to_string();

    // Default (no flag) is dry run and creates no backup.
    let dry_default = e.json(&["workspace", "join-duplicates"]);
    assert_eq!(dry_default["dryRun"], true, "{dry_default}");
    assert!(dry_default["backup"].is_null());
    assert_eq!(dry_default["joined"].as_array().unwrap().len(), 1);
    assert_eq!(dry_default["joined"][0]["kept"], w2);
    assert_eq!(e.active_workspaces().len(), 4);

    // Explicit --dry-run also changes nothing and writes no backup file.
    let dry_flag = e.json(&["workspace", "join-duplicates", "--dry-run"]);
    assert_eq!(dry_flag["dryRun"], true);
    assert!(dry_flag["backup"].is_null());
    assert_eq!(e.active_workspaces().len(), 4);
    let backups_before: Vec<_> = std::fs::read_dir(e.d.state())
        .unwrap()
        .flatten()
        .filter(|x| {
            x.file_name().to_string_lossy().contains(".bak")
                || x.file_name().to_string_lossy().contains("join-duplicates")
        })
        .collect();
    assert!(backups_before.is_empty(), "{backups_before:?}");

    // Apply!
    let applied = e.json(&["workspace", "join-duplicates", "--apply"]);
    assert_eq!(applied["dryRun"], false, "{applied}");
    let backup_path = PathBuf::from(applied["backup"].as_str().expect("backup path"));
    assert!(
        backup_path.is_file(),
        "backup must exist: {}",
        backup_path.display()
    );
    assert_eq!(
        backup_path.parent(),
        Some(e.d.state().as_path()),
        "backup must sit beside agents.db"
    );
    let j = &applied["joined"][0];
    assert_eq!(j["kept"], w2);
    assert_eq!(j["keptReason"], "owns agent");
    assert_eq!(j["moved"]["agents"], 1);
    assert_eq!(j["moved"]["tasks"], 1);
    assert_eq!(j["moved"]["flaws"], 1);
    assert_eq!(j["moved"]["jobs"], 1);
    assert_eq!(j["moved"]["leases"], 1);
    assert_eq!(j["moved"]["sessions"], 1);
    assert_eq!(j["moved"]["links"], 1);

    // Only w2 and child remain; w1 and w3 were deleted (not archived).
    let remaining: Vec<String> = e
        .active_workspaces()
        .iter()
        .map(|w| w["workspaceId"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(remaining.len(), 2, "{remaining:?}");
    assert!(remaining.contains(&w2) && remaining.contains(&child));
    assert_eq!(e.http("GET", &format!("/workspaces/{w1}"), None).0, 404);
    assert_eq!(e.http("GET", &format!("/workspaces/{w3}"), None).0, 404);

    // Agents kept their exact state; agent3 moved to w2.
    let a2_after = e.http("GET", &format!("/agents/{agent_id}"), None).1;
    let a3_after = e.http("GET", &format!("/agents/{agent3_id}"), None).1;
    assert_eq!(a2_after["workspaceId"], w2);
    assert_eq!(a2_after["status"], status_before);
    assert_eq!(a3_after["workspaceId"], w2);
    assert_eq!(a3_after["status"], status3_before);

    // Child link moved to w2.
    assert_eq!(
        e.http("GET", &format!("/workspaces/{child}"), None).1["parentWorkspaceId"],
        w2
    );

    // Task (with flaw), job, lease and session all point to w2 now.
    let db = e.db();
    let task_json: String = db
        .query_row(
            "SELECT record FROM pipeline_tasks WHERE id = ?1",
            params![w2],
            |r| r.get(0),
        )
        .unwrap();
    let task_val: Value = serde_json::from_str(&task_json).unwrap();
    assert_eq!(task_val["workspaceId"], w2);
    assert_eq!(task_val["flaw"], "fl-123");
    assert_eq!(task_val["flawTarget"], "web");
    let old_task_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM pipeline_tasks WHERE id = ?1",
            params![w3],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old_task_count, 0);

    let job_json: String = db
        .query_row(
            "SELECT record FROM pipeline_jobs WHERE id = 'job-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&job_json).unwrap()["workspaceId"],
        w2
    );

    let lease_json: String = db
        .query_row(
            "SELECT record FROM device_leases WHERE device = 'iphone'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&lease_json).unwrap()["workspaceId"],
        w2
    );

    let sess_json: String = db
        .query_row(
            "SELECT record FROM claude_sessions WHERE id = 'local_sess1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let sess_ws = serde_json::from_str::<Value>(&sess_json).unwrap()["workspaces"]
        .as_array()
        .cloned()
        .unwrap();
    assert_eq!(sess_ws, vec![json!(w2)]);

    // Second apply is a no-op with no new backup.
    let again = e.json(&["workspace", "join-duplicates", "--apply"]);
    assert_eq!(again["joined"].as_array().unwrap().len(), 0);
    assert!(again["backup"].is_null());
}

#[test]
fn join_duplicates_skips_entries_that_differ_in_title_or_branch() {
    let mut e = Env::start();
    let dir_t = e.root.path().join("diff-title");
    let dir_b = e.root.path().join("diff-branch");
    std::fs::create_dir_all(&dir_t).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let make = |p: &Path, title: Option<&str>| {
        let mut body = json!({"isolation": "local", "path": p.display().to_string()});
        if let Some(t) = title {
            body["title"] = json!(t);
        }
        let r = e.http("POST", "/workspaces", Some(&body));
        assert_eq!(r.0, 200, "{r:?}");
        r.1["workspace"]["workspaceId"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let _t1 = make(&dir_t, Some("Auth work"));
    let _t2 = make(&dir_t, Some("Billing work"));
    let _b1 = make(&dir_b, None);
    let b2 = make(&dir_b, None);

    // Mutate b2's branch directly in SQLite and restart.
    {
        let db = e.db();
        let raw: String = db
            .query_row(
                "SELECT record FROM workspaces WHERE id = ?1",
                params![b2],
                |r| r.get(0),
            )
            .unwrap();
        let mut v: Value = serde_json::from_str(&raw).unwrap();
        v["branch"] = json!("other-branch");
        db.execute(
            "UPDATE workspaces SET record = ?1 WHERE id = ?2",
            params![v.to_string(), b2],
        )
        .unwrap();
    }
    e.restart();

    let res = e.http(
        "POST",
        "/workspaces/join-duplicates",
        Some(&json!({"apply": true})),
    );
    assert_eq!(res.0, 200, "{res:?}");
    let body = res.1;
    assert_eq!(body["joined"].as_array().unwrap().len(), 0, "{body}");
    assert_eq!(body["skipped"].as_array().unwrap().len(), 2, "{body}");
    assert!(body["backup"].is_null());
    assert_eq!(e.active_workspaces().len(), 4);
}

#[test]
fn join_duplicates_leaves_dirty_worktree_byte_for_byte_same() {
    let mut e = Env::start();
    let repo = e.root.path().join("proj/Repo");
    let wt = e.root.path().join("wt/Repo/feat-dirty");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("tracked.txt"), "original\n").unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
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
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/dirty",
            &wt.display().to_string(),
        ],
    );
    std::fs::write(wt.join("tracked.txt"), "uncommitted edit\x00\n").unwrap();
    std::fs::write(wt.join("untracked.bin"), [0u8, 1, 2, 255, 42]).unwrap();

    let head = git(&wt, &["rev-parse", "HEAD"]);
    let before_files = snapshot_dir(&wt);
    let before_status = git(&wt, &["status", "--porcelain"]);
    let before_branch = git(&wt, &["branch", "--show-current"]);

    // Insert two identical owned Worktree workspace rows pointing at `wt`.
    {
        let db = e.db();
        let proj = json!({
            "projectId": "prj_dirty",
            "rootPath": repo.display().to_string(),
            "kind": "git",
            "displayName": "Repo",
            "createdAt": "2026-12-01T00:00:00.000Z",
            "updatedAt": "2026-12-01T00:00:00.000Z"
        });
        db.execute(
            "INSERT INTO projects (id, record) VALUES (?1, ?2)",
            params!["prj_dirty", proj.to_string()],
        )
        .unwrap();
        for (id, at) in [
            ("wks_dirty_1", "2026-12-01T00:00:00.000Z"),
            ("wks_dirty_2", "2026-12-01T00:05:00.000Z"),
        ] {
            let rec = json!({
                "workspaceId": id,
                "projectId": "prj_dirty",
                "cwd": wt.display().to_string(),
                "kind": "worktree",
                "displayName": "feat/dirty",
                "branch": "feat/dirty",
                "baseRef": "refs/heads/main",
                "baseSha": head,
                "mainRepoRoot": repo.display().to_string(),
                "ownedWorktree": true,
                "createdAt": at,
                "updatedAt": at,
                "background": false
            });
            db.execute(
                "INSERT INTO workspaces (id, record) VALUES (?1, ?2)",
                params![id, rec.to_string()],
            )
            .unwrap();
        }
    }
    e.restart();

    let applied = e.json(&["workspace", "join-duplicates", "--apply"]);
    assert_eq!(applied["dryRun"], false, "{applied}");
    assert_eq!(applied["joined"].as_array().unwrap().len(), 1, "{applied}");
    assert_eq!(applied["joined"][0]["kept"], "wks_dirty_1");
    assert_eq!(applied["joined"][0]["removed"], json!(["wks_dirty_2"]));

    // Worktree files, branch, HEAD, and git status must be byte for byte identical.
    assert!(wt.is_dir());
    assert_eq!(snapshot_dir(&wt), before_files);
    assert_eq!(git(&wt, &["status", "--porcelain"]), before_status);
    assert_eq!(git(&wt, &["branch", "--show-current"]), before_branch);
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);
}

struct FailingProvider;

#[async_trait::async_trait]
impl Provider for FailingProvider {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "fail".into(),
            label: "Failing".into(),
            default_mode_id: None,
            modes: Vec::new(),
            models: Vec::new(),
            capabilities: Capabilities::default(),
            echoes_user_message: false,
        }
    }

    async fn create_session(
        &self,
        _config: SessionConfig,
        _events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        Err(ProviderError::new("PROVIDER_DOWN"))
    }

    async fn resume_session(
        &self,
        _handle: &PersistenceHandle,
        _config: SessionConfig,
        _events: EventSink,
    ) -> Result<Arc<dyn Session>, ProviderError> {
        Err(ProviderError::new("PROVIDER_DOWN"))
    }
}

#[tokio::test]
async fn provider_create_session_refusal_rolls_back_new_workspace() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("state")).unwrap();
    let providers: Vec<Arc<dyn Provider>> = vec![Arc::new(FailingProvider)];
    let mut opts = Options::default();
    opts.workspaces.projects_root = root.path().join("proj");
    opts.workspaces.wt_root = root.path().join("wt");
    opts.pipeline = lucina_agentd::pipeline::Config::from_env(&root.path().join("pipeline"));
    opts.devices.dir = root.path().join("devices");
    opts.work.dir = root.path().join("work");
    let mgr = Manager::open_with(store, providers, Default::default(), opts).unwrap();

    // Fresh folder: create_session fails -> newly registered workspace must be rolled back.
    let fresh = root.path().join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    let err = mgr
        .create(CreateRequest {
            provider: "fail".into(),
            cwd: fresh.display().to_string(),
            prompt: Some("hi".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ManagerError::Provider(_)), "{err:?}");
    assert!(
        mgr.workspaces().list(true).is_empty(),
        "new workspace must be rolled back: {:?}",
        mgr.workspaces().list(true)
    );

    // Pre-existing folder workspace: create_session fails -> existing workspace stays intact.
    let kept = root.path().join("kept");
    std::fs::create_dir_all(&kept).unwrap();
    let (existing, _) = mgr
        .create_workspace(lucina_agentd::workspaces::CreateWorkspace {
            isolation: "local".into(),
            path: Some(kept.display().to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let err = mgr
        .create(CreateRequest {
            provider: "fail".into(),
            cwd: kept.display().to_string(),
            prompt: Some("hi".into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ManagerError::Provider(_)), "{err:?}");
    assert_eq!(mgr.workspaces().list(true).len(), 1);
    assert_eq!(
        mgr.workspaces().list(true)[0].workspace_id,
        existing.workspace_id
    );
}

fn http_with_origin(
    socket: &Path,
    method: &str,
    path: &str,
    origin: Option<&str>,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut s = UnixStream::connect(socket).unwrap();
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let origin_hdr = origin
        .map(|o| format!("X-Lucina-Origin: {o}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{origin_hdr}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let raw = String::from_utf8_lossy(&raw).to_string();
    let (head, rest) = raw.split_once("\r\n\r\n").unwrap();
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
        serde_json::from_str(text.trim()).unwrap_or(Value::String(text)),
    )
}

/// Issue an HTTP request as `agent_id` (`Origin::Agent`), registering a live helper process
/// in `state/procs/<pid>.json` with `LUCINA_AGENT_ID` set.
fn http_as_agent(
    e: &Env,
    agent_id: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let body_str = body.map(|b| b.to_string()).unwrap_or_default();
    let script = r#"
import os, socket, sys, time
time.sleep(0.35)
sock_path, method, path, body = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sock_path)
req = f"{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {len(body.encode())}\r\n\r\n{body}"
s.sendall(req.encode())
chunks = []
while True:
    data = s.recv(65536)
    if not data:
        break
    chunks.append(data)
sys.stdout.buffer.write(b"".join(chunks))
"#;
    let child = Command::new("python3")
        .args([
            "-c",
            script,
            &e.d.socket().display().to_string(),
            method,
            path,
            &body_str,
        ])
        .env("LUCINA_AGENT_ID", agent_id)
        .stdin(Stdio::null())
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
    let procs = e.d.state().join("procs");
    std::fs::create_dir_all(&procs).unwrap();
    let proc_file = procs.join(format!("{pid}.json"));
    std::fs::write(
        &proc_file,
        json!({"pid": pid, "start_ticks": ticks, "program": "fake-provider"}).to_string(),
    )
    .unwrap();
    let out = child.wait_with_output().unwrap();
    let _ = std::fs::remove_file(&proc_file);
    assert!(
        out.status.success(),
        "python3 helper failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8_lossy(&out.stdout).to_string();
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
        serde_json::from_str(text.trim()).unwrap_or(Value::String(text)),
    )
}

fn wait_idle(e: &Env, agent_id: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let s = e.http("GET", &format!("/agents/{agent_id}"), None).1["status"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if s == "idle" {
            return;
        }
        assert!(Instant::now() < deadline, "agent {agent_id} stayed {s}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn first_user_message_id(e: &Env, agent_id: &str) -> String {
    let tl = e
        .http(
            "GET",
            &format!("/agents/{agent_id}/timeline?limit=20"),
            None,
        )
        .1;
    tl["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|r| {
            let item = &r["item"];
            (item["type"] == "user_message")
                .then(|| item["messageId"].as_str().map(str::to_string))
                .flatten()
        })
        .expect("user message id")
}

#[test]
fn assigned_workspace_grants_no_rights_in_rewind_fork_swap_files_terminals_or_mcp() {
    let e = Env::start();
    let dir = e.root.path().join("guarded-dir");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("secret.txt"), "top-secret\n").unwrap();

    // Agent 1: created via MCP tokAssigned WITHOUT workspaceId -> daemon assigns workspace.
    let (st, assigned_snap) = http_with_origin(
        &e.d.socket(),
        "POST",
        "/agents",
        Some("mcp:tokAssigned"),
        Some(&json!({
            "provider": "mock/e2e-fast-stream",
            "cwd": dir.display().to_string(),
            "prompt": "lucina mock write a.txt=one"
        })),
    );
    assert_eq!(st, 200, "{assigned_snap}");
    assert_eq!(assigned_snap["workspaceAssigned"], true, "{assigned_snap}");
    let assigned_id = assigned_snap["id"].as_str().unwrap().to_string();
    let wid = assigned_snap["workspaceId"].as_str().unwrap().to_string();
    wait_idle(&e, &assigned_id);

    // 1. Rewind files as non-owner MCP token: MUST be 403 REWIND_FORBIDDEN.
    let msg_id = first_user_message_id(&e, &assigned_id);
    let (st, v) = http_with_origin(
        &e.d.socket(),
        "POST",
        &format!("/agents/{assigned_id}/rewind"),
        Some("mcp:tokAssigned"),
        Some(&json!({"messageId": msg_id, "mode": "files"})),
    );
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (403, Some("REWIND_FORBIDDEN")),
        "assigned workspace must not permit non-owner files rewind: {v}"
    );

    // 2. Fork of an assigned-workspace agent keeps workspaceAssigned=true and stays refused.
    let (st, fork_v) = http_with_origin(
        &e.d.socket(),
        "POST",
        &format!("/agents/{assigned_id}/fork"),
        Some("mcp:tokAssigned"),
        Some(&json!({"prompt": "lucina mock write f.txt=one"})),
    );
    assert_eq!(st, 200, "{fork_v}");
    assert_eq!(
        fork_v["agent"]["workspaceAssigned"], true,
        "fork must not launder assigned workspace into given: {fork_v}"
    );
    let fork_id = fork_v["agent"]["id"].as_str().unwrap().to_string();
    wait_idle(&e, &fork_id);
    let fork_msg = first_user_message_id(&e, &fork_id);
    let (st, v) = http_with_origin(
        &e.d.socket(),
        "POST",
        &format!("/agents/{fork_id}/rewind"),
        Some("mcp:tokAssigned"),
        Some(&json!({"messageId": fork_msg, "mode": "files"})),
    );
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (403, Some("REWIND_FORBIDDEN")),
        "fork of assigned-workspace agent must not permit files rewind: {v}"
    );

    // 3. Swap of an assigned-workspace agent keeps workspaceAssigned=true.
    let (st, swap_v) = e.http(
        "POST",
        &format!("/agents/{assigned_id}/swap"),
        Some(&json!({"provider": "mock/e2e-fast-stream"})),
    );
    assert_eq!(st, 200, "{swap_v}");
    assert_eq!(
        swap_v["agent"]["workspaceAssigned"], true,
        "swap must not launder assigned workspace into given: {swap_v}"
    );

    // 4. Workspace file read by Origin::Agent with assigned workspace: MUST be 403 OWNER_ONLY.
    let (st, v) = http_as_agent(
        &e,
        &assigned_id,
        "GET",
        &format!("/workspaces/{wid}/files"),
        None,
    );
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (403, Some("OWNER_ONLY")),
        "assigned workspace must not grant file list access: {v}"
    );
    let (st, v) = http_as_agent(
        &e,
        &assigned_id,
        "GET",
        &format!("/workspaces/{wid}/file?path=secret.txt"),
        None,
    );
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (403, Some("OWNER_ONLY")),
        "assigned workspace must not grant file read access: {v}"
    );

    // 5. Terminals & scripts by Origin::Agent with assigned workspace: MUST be 403 TERMINAL_FORBIDDEN.
    let (st, v) = http_as_agent(
        &e,
        &assigned_id,
        "POST",
        "/terminals",
        Some(&json!({"workspaceId": wid})),
    );
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (403, Some("TERMINAL_FORBIDDEN")),
        "assigned workspace must not allow opening terminals: {v}"
    );
    let (st, v) = http_as_agent(
        &e,
        &assigned_id,
        "GET",
        &format!("/workspaces/{wid}/scripts"),
        None,
    );
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (403, Some("TERMINAL_FORBIDDEN")),
        "assigned workspace must not allow listing scripts: {v}"
    );

    // 6. Scripts by Principal::Mcp whose only agent has an assigned workspace: MUST be 403.
    let (st, v) = http_with_origin(
        &e.d.socket(),
        "GET",
        &format!("/workspaces/{wid}/scripts"),
        Some("mcp:tokAssigned"),
        None,
    );
    assert_eq!(
        (st, v["error"]["code"].as_str()),
        (403, Some("TERMINAL_FORBIDDEN")),
        "mcp token with only assigned workspace must not access scripts: {v}"
    );

    // 7. Subagent spawned by parent with assigned workspace (empty cwd, no workspaceId): stays assigned.
    let (st, child_v) = http_as_agent(
        &e,
        &assigned_id,
        "POST",
        "/agents",
        Some(&json!({"provider": "mock/e2e-fast-stream", "cwd": "", "prompt": "child"})),
    );
    assert_eq!(st, 200, "{child_v}");
    assert_eq!(child_v["workspaceId"], wid);
    assert_eq!(
        child_v["workspaceAssigned"], true,
        "subagent must not launder parent's assigned workspace into given: {child_v}"
    );

    // 8. A second bare POST /agents on the same auto-created folder STILL gets workspaceAssigned=true.
    let (st, second_bare) = http_with_origin(
        &e.d.socket(),
        "POST",
        "/agents",
        Some("mcp:tokAssigned"),
        Some(&json!({
            "provider": "mock/e2e-fast-stream",
            "cwd": dir.display().to_string(),
            "prompt": "second bare"
        })),
    );
    assert_eq!(st, 200, "{second_bare}");
    assert_eq!(second_bare["workspaceId"], wid);
    assert_eq!(
        second_bare["workspaceAssigned"], true,
        "second bare create must not launder auto-created workspace into given: {second_bare}"
    );

    // Contrast: agent 2 with EXPLICITLY GIVEN workspaceId DOES get those rights.
    let (st, given_snap) = http_with_origin(
        &e.d.socket(),
        "POST",
        "/agents",
        Some("mcp:tokGiven"),
        Some(&json!({
            "provider": "mock/e2e-fast-stream",
            "cwd": dir.display().to_string(),
            "workspaceId": wid,
            "prompt": "lucina mock write g.txt=one"
        })),
    );
    assert_eq!(st, 200, "{given_snap}");
    assert!(
        given_snap.get("workspaceAssigned").is_none(),
        "explicit workspaceId must not be marked assigned: {given_snap}"
    );
    let given_id = given_snap["id"].as_str().unwrap().to_string();
    wait_idle(&e, &given_id);

    let gmsg = first_user_message_id(&e, &given_id);
    assert_eq!(
        http_with_origin(
            &e.d.socket(),
            "POST",
            &format!("/agents/{given_id}/rewind"),
            Some("mcp:tokGiven"),
            Some(&json!({"messageId": gmsg, "mode": "files"})),
        )
        .0,
        200
    );
    assert_eq!(
        http_as_agent(
            &e,
            &given_id,
            "GET",
            &format!("/workspaces/{wid}/files"),
            None
        )
        .0,
        200
    );
    assert_eq!(
        http_as_agent(
            &e,
            &given_id,
            "GET",
            &format!("/workspaces/{wid}/scripts"),
            None
        )
        .0,
        200
    );
    assert_eq!(
        http_with_origin(
            &e.d.socket(),
            "GET",
            &format!("/workspaces/{wid}/scripts"),
            Some("mcp:tokGiven"),
            None,
        )
        .0,
        200
    );
}

#[test]
fn join_duplicates_preserves_workspace_assigned_mark_and_legacy_records_parse_as_given() {
    // Legacy JSON record with workspaceId and missing workspaceAssigned parses as given.
    let legacy: lucina_agents::AgentRecord = serde_json::from_value(json!({
        "id": "leg-1",
        "provider": "mock",
        "cwd": "/work-trees/legacy",
        "workspaceId": "wks_legacy",
        "createdAt": "2026-01-01T00:00:00.000Z",
        "updatedAt": "2026-01-01T00:00:00.000Z",
        "lastStatus": "closed",
        "epoch": "e1"
    }))
    .unwrap();
    assert!(!legacy.workspace_assigned);
    assert_eq!(legacy.given_workspace_id(), Some("wks_legacy"));

    let e = Env::start();
    let dir = e.root.path().join("mark-dup");
    std::fs::create_dir_all(&dir).unwrap();

    // Agent 1 created on a fresh folder without workspaceId -> auto-creates w1, marked assigned=true.
    let (st, assigned_a) = e.http(
        "POST",
        "/agents",
        Some(&json!({
            "provider": "mock/e2e-fast-stream",
            "cwd": dir.display().to_string(),
            "prompt": "assigned"
        })),
    );
    assert_eq!(st, 200, "{assigned_a}");
    let w1 = assigned_a["workspaceId"].as_str().unwrap().to_string();
    assert_eq!(assigned_a["workspaceAssigned"], true);
    let assigned_id = assigned_a["id"].as_str().unwrap().to_string();

    // Explicitly create a second workspace w2 and an agent with explicit workspaceId=w2 (given).
    std::thread::sleep(Duration::from_millis(20));
    let r = e.http(
        "POST",
        "/workspaces",
        Some(&json!({"isolation": "local", "path": dir.display().to_string()})),
    );
    assert_eq!(r.0, 200, "{r:?}");
    let w2 = r.1["workspace"]["workspaceId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(w1, w2);

    let (st, given_a) = e.http(
        "POST",
        "/agents",
        Some(&json!({
            "provider": "mock/e2e-fast-stream",
            "cwd": dir.display().to_string(),
            "workspaceId": w2,
            "prompt": "given"
        })),
    );
    assert_eq!(st, 200, "{given_a}");
    assert!(
        given_a.get("workspaceAssigned").is_none(),
        "explicit workspaceId must not be marked assigned: {given_a}"
    );
    let given_id = given_a["id"].as_str().unwrap().to_string();
    wait_idle(&e, &given_id);
    wait_idle(&e, &assigned_id);

    // Join duplicates: w1 is kept (oldest owning agent), given_a moves from w2 -> w1.
    let applied = e.json(&["workspace", "join-duplicates", "--apply"]);
    assert_eq!(applied["joined"][0]["kept"], w1, "{applied}");

    let g_after = e.http("GET", &format!("/agents/{given_id}"), None).1;
    let a_after = e.http("GET", &format!("/agents/{assigned_id}"), None).1;
    assert_eq!(g_after["workspaceId"], w1);
    assert!(
        g_after.get("workspaceAssigned").is_none(),
        "given agent must stay given: {g_after}"
    );
    assert_eq!(a_after["workspaceId"], w1);
    assert_eq!(
        a_after["workspaceAssigned"], true,
        "assigned agent must stay assigned after join: {a_after}"
    );
}
