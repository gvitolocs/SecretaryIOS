//! Batch archive/unarchive (`POST /agents/archive`, `POST /agents/unarchive`), `lagent archive`,
//! `lagent unarchive`, `lagent ls --ended|--archived` filters, missing-worktree warnings, 200-agent
//! speed, and `lagent mcp` shelf tools against a stand-in daemon with and without the new routes.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use common::Daemon;
use lucina_agentd::client::Client;
use lucina_agentd::manager::{Caller, Manager, ShelfRequest};
use lucina_agentd::mock::MockProvider;
use lucina_agentd::store::Store;
use lucina_agents::types::AgentConfig;
use lucina_agents::{AgentRecord, AgentStatus};
use serde_json::{json, Value};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-b", "main"]);
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "-m", "initial"]);
}

fn add_worktree(repo: &Path, wt: &Path, branch: &str) {
    git(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            branch,
            &wt.display().to_string(),
            "main",
        ],
    );
}

fn lagent_clean(d: &Daemon, args: &[&str]) -> common::Run {
    common::run(
        Command::new(common::LAGENT)
            .args(args)
            .env("LUCINA_AGENTD_SOCKET", d.socket())
            .env_remove("LUCINA_WORKSPACE_ID")
            .env_remove("LUCINA_AGENT_ID"),
    )
}

fn lagent_json(d: &Daemon, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    let r = lagent_clean(d, &a);
    assert_eq!(r.code, 0, "lagent {args:?} failed: {}", r.stderr);
    serde_json::from_str(&r.stdout).unwrap_or_else(|e| panic!("lagent {args:?}: {e}: {}", r.stdout))
}

fn make_agent(
    d: &Daemon,
    cwd: &Path,
    title: &str,
    labels: &[(&str, &str)],
    extra: &[&str],
) -> Value {
    let mut args = vec![
        "run",
        "--provider",
        "mock/e2e-fast-stream",
        "--cwd",
        cwd.to_str().unwrap(),
        "--title",
        title,
    ];
    for (k, v) in labels {
        args.push("--label");
        args.push(Box::leak(format!("{k}={v}").into_boxed_str()));
    }
    args.extend_from_slice(extra);
    args.push("task");
    lagent_json(d, &args)
}

#[test]
fn filters_single_compat_ls_and_dry_run() {
    let d = Daemon::start();
    let root = d.dir.path();
    let repo_a = root.join(".worktrees").join("RepoAlpha").join("wt1");
    let repo_b = root.join(".worktrees").join("RepoBeta").join("wt2");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();

    let a1 = make_agent(
        &d,
        &repo_a,
        "TC-R101 alpha one",
        &[("lead", "TC"), ("run", "TC-R101")],
        &[],
    );
    let a2 = make_agent(
        &d,
        &repo_a,
        "TC-R102 alpha two",
        &[("lead", "TC"), ("run", "TC-R102")],
        &[],
    );
    let b1 = make_agent(
        &d,
        &repo_b,
        "LA-R201 beta one",
        &[("lead", "LA"), ("run", "LA-R201")],
        &[],
    );
    let id_a1 = a1["agentId"].as_str().unwrap().to_string();
    let id_a2 = a2["agentId"].as_str().unwrap().to_string();
    let id_b1 = b1["agentId"].as_str().unwrap().to_string();

    // `lagent ls --ended --lead TC --repo RepoAlpha`
    let ls_ended = lagent_json(
        &d,
        &["ls", "--ended", "--lead", "TC", "--repo", "RepoAlpha"],
    );
    let ids: Vec<&str> = ls_ended
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["id"].as_str())
        .collect();
    assert_eq!(ids.len(), 2, "{ls_ended}");
    assert!(ids.contains(&id_a1.as_str()) && ids.contains(&id_a2.as_str()));

    // Dry-run archives nothing.
    let dry = lagent_json(&d, &["archive", "--lead", "TC", "--ended", "--dry-run"]);
    assert_eq!(dry["dryRun"], true);
    assert_eq!(dry["done"].as_array().unwrap().len(), 2);
    assert_eq!(lagent_json(&d, &["ls"]).as_array().unwrap().len(), 3);

    // Single-id archive keeps existing output shape.
    let one = lagent_json(&d, &["archive", &id_b1]);
    assert_eq!(one["agentId"], id_b1);
    assert_eq!(one["status"], "archived");
    assert!(one["archivedAt"].is_string());

    // `lagent ls --archived` shows only archived agents.
    let ls_arch = lagent_json(&d, &["ls", "--archived"]);
    let arch_ids: Vec<&str> = ls_arch
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["id"].as_str())
        .collect();
    assert_eq!(arch_ids, vec![id_b1.as_str()]);

    // Single-id unarchive keeps existing output shape when directory exists.
    let unone = lagent_json(&d, &["unarchive", &id_b1]);
    assert_eq!(
        unone,
        json!({"agentId": id_b1, "status": "closed"}),
        "{unone}"
    );

    // Archive by run id + filter.
    let by_run = lagent_json(&d, &["archive", "TC-R101", "TC-R102"]);
    assert_eq!(by_run["done"].as_array().unwrap().len(), 2, "{by_run}");
    assert_eq!(lagent_json(&d, &["ls"]).as_array().unwrap().len(), 1);
    assert_eq!(
        lagent_json(&d, &["ls", "--archived", "--lead", "TC"])
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Unarchive with repo filter.
    let un_tc = lagent_json(&d, &["unarchive", "--lead", "TC", "--repo", "RepoAlpha"]);
    assert_eq!(un_tc["done"].as_array().unwrap().len(), 2, "{un_tc}");
    assert_eq!(lagent_json(&d, &["ls"]).as_array().unwrap().len(), 3);

    // Invalid --older-than explains what to do next.
    let bad = lagent_clean(&d, &["ls", "--older-than", "nope", "--json"]);
    assert_eq!(bad.code, 1);
    assert!(bad.stderr.contains("2d"), "{}", bad.stderr);
}

#[test]
fn archive_filter_protects_running_dirty_and_unmerged() {
    let wt_env = tempfile::tempdir().unwrap();
    let wt_root = wt_env.path().join("wt");
    let proj_root = wt_env.path().join("proj");
    std::fs::create_dir_all(&wt_root).unwrap();
    std::fs::create_dir_all(&proj_root).unwrap();
    let d = Daemon::start_with_env(&[
        ("WT_ROOT", wt_root.display().to_string()),
        ("WT_PROJECTS", proj_root.display().to_string()),
        (
            "LUCINA_AGENTD_METADATA_PROVIDER",
            "mock/e2e-fast-stream".into(),
        ),
    ]);
    let repo = proj_root.join("Repo");
    init_repo(&repo);

    // 1. Clean merged worktree (safe).
    let wt_clean = wt_root.join("Repo").join("clean");
    add_worktree(&repo, &wt_clean, "tc-clean");
    let a_clean = make_agent(&d, &wt_clean, "TC-R301 clean", &[("lead", "TC")], &[]);
    let id_clean = a_clean["agentId"].as_str().unwrap().to_string();

    // 2. Dirty worktree with uncommitted file (protected).
    let wt_dirty = wt_root.join("Repo").join("dirty");
    add_worktree(&repo, &wt_dirty, "tc-dirty");
    std::fs::write(wt_dirty.join("WIP.txt"), "uncommitted\n").unwrap();
    let a_dirty = make_agent(&d, &wt_dirty, "TC-R302 dirty", &[("lead", "TC")], &[]);
    let id_dirty = a_dirty["agentId"].as_str().unwrap().to_string();

    // 3. Worktree with commit on no other branch (protected).
    let wt_ahead = wt_root.join("Repo").join("ahead");
    add_worktree(&repo, &wt_ahead, "tc-ahead");
    std::fs::write(wt_ahead.join("feat.txt"), "committed\n").unwrap();
    git(&wt_ahead, &["add", "feat.txt"]);
    git(&wt_ahead, &["commit", "-m", "unique commit"]);
    let a_ahead = make_agent(&d, &wt_ahead, "TC-R303 ahead", &[("lead", "TC")], &[]);
    let id_ahead = a_ahead["agentId"].as_str().unwrap().to_string();

    // 4. Running agent on clean dir (protected).
    let wt_run = wt_root.join("Repo").join("running");
    add_worktree(&repo, &wt_run, "tc-running");
    let a_run = lagent_json(
        &d,
        &[
            "run",
            "--provider",
            "mock/ten-second-stream",
            "--cwd",
            wt_run.to_str().unwrap(),
            "--title",
            "TC-R304 running",
            "--label",
            "lead=TC",
            "--no-wait",
            "long task",
        ],
    );
    let id_run = a_run["agentId"].as_str().unwrap().to_string();

    // Filter with --force STILL never takes running, dirty, or unmerged!
    let report = lagent_json(&d, &["archive", "--lead", "TC", "--force"]);
    let done_ids: Vec<&str> = report["done"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["agentId"].as_str())
        .collect();
    assert_eq!(done_ids, vec![id_clean.as_str()], "{report}");

    let skipped = report["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 3, "{report}");
    let reason_of = |id: &str| -> String {
        skipped.iter().find(|s| s["agentId"] == id).unwrap()["reason"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert!(
        reason_of(&id_dirty).contains("uncommitted"),
        "{}",
        reason_of(&id_dirty)
    );
    assert!(
        reason_of(&id_ahead).contains("no other branch"),
        "{}",
        reason_of(&id_ahead)
    );
    assert!(
        reason_of(&id_run).contains("running"),
        "{}",
        reason_of(&id_run)
    );

    // Explicit id + --force overrides the protection.
    let forced = lagent_json(&d, &["archive", &id_dirty, &id_ahead, "--force"]);
    assert_eq!(forced["done"].as_array().unwrap().len(), 2, "{forced}");

    // Nothing removed from disk!
    assert!(wt_clean.is_dir());
    assert!(wt_dirty.join("WIP.txt").exists());
    assert!(wt_ahead.join("feat.txt").exists());

    // Stop/force archive running agent to clean up cleanly.
    let _ = lagent_json(&d, &["archive", &id_run, "--force"]);
}

#[test]
fn unarchive_missing_worktree_warns_and_preserves_order() {
    let wt_env = tempfile::tempdir().unwrap();
    let wt_root = wt_env.path().join("wt");
    let proj_root = wt_env.path().join("proj");
    std::fs::create_dir_all(&wt_root).unwrap();
    std::fs::create_dir_all(&proj_root).unwrap();
    let d = Daemon::start_with_env(&[
        ("WT_ROOT", wt_root.display().to_string()),
        ("WT_PROJECTS", proj_root.display().to_string()),
        (
            "LUCINA_AGENTD_METADATA_PROVIDER",
            "mock/e2e-fast-stream".into(),
        ),
    ]);
    let root = d.dir.path();
    let repo = proj_root.join("Repo");
    init_repo(&repo);

    // Register project & create workspace via CLI so main_repo_root & branch are recorded.
    let proj = lagent_json(&d, &["project", "create", repo.to_str().unwrap()]);
    let _ = proj;
    let ws = lagent_json(
        &d,
        &[
            "workspace",
            "create",
            "--path",
            repo.to_str().unwrap(),
            "--isolation",
            "worktree",
            "--new-branch",
            "tc-missing-wt",
        ],
    );
    let ws_id = ws["workspaceId"].as_str().unwrap().to_string();
    let wt_cwd = Path::new(ws["cwd"].as_str().unwrap()).to_path_buf();

    let first = lagent_json(
        &d,
        &[
            "run",
            "--provider",
            "mock/e2e-fast-stream",
            "--workspace",
            &ws_id,
            "--title",
            "First chat",
            "first",
        ],
    );
    let second = lagent_json(
        &d,
        &[
            "run",
            "--provider",
            "mock/e2e-fast-stream",
            "--cwd",
            root.to_str().unwrap(),
            "--title",
            "Second chat",
            "second",
        ],
    );
    let id_first = first["agentId"].as_str().unwrap().to_string();
    let id_second = second["agentId"].as_str().unwrap().to_string();
    let created_before = lagent_json(&d, &["inspect", &id_first])["CreatedAt"]
        .as_str()
        .unwrap()
        .to_string();

    lagent_json(&d, &["archive", &id_first]);
    // Remove worktree directory, keeping the branch in `repo`.
    git(
        &repo,
        &["worktree", "remove", "--force", wt_cwd.to_str().unwrap()],
    );
    assert!(!wt_cwd.exists());

    let un = lagent_json(&d, &["unarchive", &id_first]);
    assert_eq!(un["agentId"], id_first);
    assert_eq!(un["worktreeMissing"], true, "{un}");
    assert_eq!(un["branch"], "tc-missing-wt", "{un}");
    assert_eq!(un["branchExists"], true, "{un}");
    assert!(
        un["warning"]
            .as_str()
            .unwrap()
            .contains("branch tc-missing-wt still exists"),
        "{un}"
    );

    // Chat keeps its original createdAt (and therefore its place in the list).
    let created_after = lagent_json(&d, &["inspect", &id_first])["CreatedAt"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(created_before, created_after);
    let ls = lagent_json(&d, &["ls"]);
    let order: Vec<&str> = ls
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["id"].as_str())
        .collect();
    assert_eq!(order, vec![id_second.as_str(), id_first.as_str()]);
}

#[tokio::test]
async fn archive_200_agents_under_one_second() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let cwd = dir.path().display().to_string();
    for i in 0..200 {
        let mut labels = BTreeMap::new();
        labels.insert("lead".to_string(), "TC".to_string());
        let rec = AgentRecord {
            id: format!("agt-perf-{i:04}"),
            provider: lucina_agentd::mock::MOCK_ID.to_string(),
            cwd: cwd.clone(),
            workspace_id: None,
            workspace_assigned: false,
            created_at: format!("2026-12-20T00:{:02}:{:02}.000Z", i / 60, i % 60),
            updated_at: "2026-12-20T00:00:00.000Z".to_string(),
            last_activity_at: Some("2026-12-20T00:00:00.000Z".to_string()),
            last_user_message_at: None,
            title: Some(format!("TC-R{:03} task {i}", i + 1)),
            labels,
            last_status: AgentStatus::Closed,
            last_mode_id: None,
            config: AgentConfig::default(),
            runtime_info: None,
            persistence: None,
            last_error: None,
            last_usage: None,
            requires_attention: false,
            attention_reason: None,
            attention_timestamp: None,
            internal: false,
            archived_at: None,
            idempotency_key: None,
            epoch: "ep-1".to_string(),
            gate: None,
            gate_request: None,
            external: false,
            owner_device_id: None,
            host: None,
            seed_context: None,
            guidelines_hash: None,
            project_memory_hash: None,
        };
        store.save(&rec).unwrap();
    }

    let manager = Manager::open(
        store,
        vec![Arc::new(MockProvider)],
        lucina_agentd::lane::LaneConfig::default(),
    )
    .unwrap();

    let t0 = Instant::now();
    let report = manager
        .archive_many(
            &Caller::Owner("local".into()),
            ShelfRequest {
                lead: Some("TC".into()),
                ended: true,
                older_than: Some("2d".into()),
                ..ShelfRequest::default()
            },
        )
        .await
        .unwrap();
    let elapsed = t0.elapsed();
    eprintln!(
        "archive_200_agents: done={} skipped={} elapsed_ms={}",
        report.done.len(),
        report.skipped.len(),
        elapsed.as_millis()
    );
    assert_eq!(report.done.len(), 200);
    assert!(report.skipped.is_empty());
    assert!(
        elapsed.as_millis() < 1000,
        "archiving 200 agents took {} ms (> 1000 ms)",
        elapsed.as_millis()
    );

    // Persisted to SQLite.
    let reloaded = Store::open(dir.path()).unwrap().load_all().unwrap();
    assert_eq!(reloaded.len(), 200);
    assert!(reloaded.iter().all(|r| r.archived_at.is_some()));
}

type SeenReqs = Arc<Mutex<Vec<(String, String)>>>;

fn stand_in_unix(dir: &Path, status: u16, body: Value) -> (std::path::PathBuf, SeenReqs) {
    use std::io::{Read, Write};
    let socket = dir.join("standin.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let rec = seen.clone();
    let text = body.to_string();
    let reason = if status == 404 { "Not Found" } else { "OK" };
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end;
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    header_end = None;
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos);
                    break;
                }
            }
            let Some(pos) = header_end else { continue };
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let line = head.lines().next().unwrap_or_default().to_string();
            let cl: usize = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse().ok())
                        .flatten()
                })
                .unwrap_or(0);
            let mut body_bytes = buf[pos + 4..].to_vec();
            while body_bytes.len() < cl {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                body_bytes.extend_from_slice(&chunk[..n]);
            }
            rec.lock()
                .unwrap()
                .push((line, String::from_utf8_lossy(&body_bytes).to_string()));
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                text.len(),
                text
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    (socket, seen)
}

#[tokio::test]
async fn lagent_mcp_shelf_tools_with_and_without_routes() {
    let dir = tempfile::tempdir().unwrap();
    let (sock_ok, seen_ok) = stand_in_unix(
        dir.path(),
        200,
        json!({
            "rows": [{"repo": "SecretaryIOS", "name": "wt", "branch": "tc-x", "uncommitted": 1, "ahead": 2, "leads": ["TC"], "next": "resume"}],
            "totalCount": 1,
            "mergedCleanCount": 0,
            "dryRun": false,
            "items": [{"target": "TC-R443", "label": "TC-R443", "status": "resumed", "newAgentId": "agt-2"}],
            "started": ["agt-2"],
            "queued": [],
            "action": "archive",
            "done": [{"shortId": "agt-1", "title": "done", "status": "archived"}],
            "skipped": [],
            "notFound": []
        }),
    );
    let client = Client::new(&sock_ok);
    for (i, (name, args)) in [
        ("agents_left", json!({"lead": "TC", "all": true})),
        (
            "agent_resume",
            json!({"targets": ["TC-R443"], "dryRun": true}),
        ),
        (
            "agents_archive",
            json!({"targets": ["agt-1"], "lead": "TC", "ended": true, "olderThan": "2d"}),
        ),
        ("agents_unarchive", json!({"targets": ["agt-1"]})),
    ]
    .into_iter()
    .enumerate()
    {
        let reply = lucina_agentd::mcp::handle(
            &client,
            None,
            json!({"jsonrpc": "2.0", "id": i + 1, "method": "tools/call", "params": {"name": name, "arguments": args}}),
        )
        .await
        .unwrap();
        assert_eq!(reply["result"]["isError"], false, "{name}: {reply}");
    }
    let reqs = seen_ok.lock().unwrap().clone();
    assert_eq!(reqs.len(), 4);
    assert!(
        reqs[0].0.starts_with("GET /left?lead=TC&all=true "),
        "{}",
        reqs[0].0
    );
    assert!(
        reqs[1].0.starts_with("POST /agents/resume "),
        "{}",
        reqs[1].0
    );
    assert_eq!(
        serde_json::from_str::<Value>(&reqs[1].1).unwrap()["targets"],
        json!(["TC-R443"])
    );
    assert!(
        reqs[2].0.starts_with("POST /agents/archive "),
        "{}",
        reqs[2].0
    );
    assert!(
        reqs[3].0.starts_with("POST /agents/unarchive "),
        "{}",
        reqs[3].0
    );

    // Older daemon returning 404 for all four routes.
    let dir_old = tempfile::tempdir().unwrap();
    let (sock_404, _) = stand_in_unix(
        dir_old.path(),
        404,
        json!({"error": {"code": "NOT_FOUND", "message": "not found"}}),
    );
    let old_client = Client::new(&sock_404);
    for (i, (name, args)) in [
        ("agents_left", json!({})),
        ("agent_resume", json!({"targets": ["TC-R443"]})),
        ("agents_archive", json!({"targets": ["agt-1"]})),
        ("agents_unarchive", json!({"targets": ["agt-1"]})),
    ]
    .into_iter()
    .enumerate()
    {
        let reply = lucina_agentd::mcp::handle(
            &old_client,
            None,
            json!({"jsonrpc": "2.0", "id": i + 10, "method": "tools/call", "params": {"name": name, "arguments": args}}),
        )
        .await
        .unwrap();
        assert_eq!(reply["result"]["isError"], true, "{name}: {reply}");
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("this daemon is older than the tool"),
            "{name}: {reply}"
        );
    }
}
