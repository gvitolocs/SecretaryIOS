//! Exercise the real chat and agentd routers, including the POST /agents decoder.
//! Only the planner and model are scripted. This test owns its process's socket and workspace.
mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use common::{harness, script};
use lucina_agentd::{
    api,
    manager::{Manager, Options},
    mock,
    peer::Peer,
    store::Store,
};
use serde_json::json;

#[tokio::test]
async fn ios_project_job_runs_once_and_returns_to_the_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("agentd.sock");
    // The deployed workspace is a protected main checkout. A plain temp directory
    // misses the second failure (WORKSPACE_GUARD) after fixing the launch JSON.
    let projects = dir.path().join("Projects");
    let workspace = projects.join("example");
    std::fs::create_dir_all(&workspace).unwrap();
    for args in [
        &["init", "-q", "-b", "master"][..],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "initial",
            "--allow-empty",
        ],
    ] {
        assert!(Command::new("git")
            .current_dir(&workspace)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let mut options = Options::default();
    options.workspaces.projects_root = projects.clone();
    options.workspaces.wt_root = projects.join(".worktrees");
    // CI machines without the host's wt utility still use a real Git worktree.
    if options.workspaces.wt.is_none() {
        let wt = dir.path().join("wt");
        std::fs::write(
            &wt,
            r#"#!/bin/sh
set -eu
dest="$WT_ROOT/example/$2"
git worktree add -q -b "$2" "$dest" "$3"
echo "$dest"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&wt, std::fs::Permissions::from_mode(0o700)).unwrap();
        options.workspaces.wt = Some(wt);
    }
    std::env::set_var("LUCINA_AGENTD_SOCKET", &socket);
    std::env::set_var("LUCINA_WORK_WORKSPACE", &workspace);
    let manager = Manager::open_with(
        Store::open(&dir.path().join("state")).unwrap(),
        vec![Arc::new(mock::MockProvider)],
        Default::default(),
        options,
    )
    .unwrap();
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let router = api::router(manager.clone()).into_make_service_with_connect_info::<Peer>();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let h = harness(
        script(json!({"rules": [
            {"kind": "intent", "content": r#"{"intent":"unknown","confidence":0.2,"reply_mode":"full_plan"}"#},
            {"kind": "plan", "content": r#"{"action":"cursor_task","prompt":"lucina mock write result.txt=checked"}"#},
            {"kind": "reply", "content": "The check finished."}
        ]})),
        |cfg| {
            cfg.act.provider = mock::MOCK_ID.into();
            cfg.act.model = mock::DEFAULT_MODEL.into();
            cfg.act.mode = None;
        },
    )
    .await;
    let data = h
        .chat("Check the project on nezopt and save the result")
        .await;
    let id = data["job"]["id"].as_str().expect("queued project job");
    let job = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let job = h.state.jobs.find(id).unwrap().unwrap();
            if matches!(job.status.as_str(), "done" | "error") {
                break job;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("job did not settle");
    assert_eq!(job.status, "done", "{:?}", job.error);
    assert_eq!(data["job"]["status"], "queued");
    assert!(data["reply"].as_str().unwrap().contains("queued"), "{data}");
    let runs = manager.snapshots(true);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].labels["from"], "lucina");
    assert_eq!(runs[0].labels["act"], "true");
    assert_eq!(runs[0].labels["lucina.system"], "true");
    assert_eq!(runs[0].labels["lucina.browser"], "true");
    assert!(runs[0].workspace_id.is_some());
    let cwd = Path::new(&runs[0].cwd);
    assert!(cwd.starts_with(projects.join(".worktrees/example")));
    assert!(!workspace.join("result.txt").exists());
    assert_eq!(
        std::fs::read_to_string(cwd.join("result.txt")).unwrap(),
        "checked"
    );
    assert!(h
        .fake
        .requests()
        .iter()
        .any(|r| r.to_string().contains("Wrote result.txt")));
    assert_eq!(job.result.as_deref(), Some("The check finished."));
    assert!(h.timeline_lines().iter().any(|i| i["channel"] == "ios"
        && i["text"] == "The check finished."
        && i["meta"]["jobId"] == id));
    server.abort();
    manager.shutdown().await;
}
