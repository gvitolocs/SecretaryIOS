//! End-to-end through the iOS chat path: a fake car-translator project, a
//! `cursor_task` job, real agentd create/decode, worktree isolation, and the
//! result delivered back to the iOS timeline. No live user data.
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

fn git_init(dir: &Path) {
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
            .current_dir(dir)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
}

#[tokio::test]
async fn ios_chat_car_translator_job_runs_in_a_worktree_and_returns_to_the_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("agentd.sock");
    let projects = dir.path().join("Projects");
    let workspace = projects.join("car-translator");
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::write(
        workspace.join("README.md"),
        "# Car Translator\n\nA fake project used only by this isolated test.\n",
    )
    .unwrap();
    std::fs::write(
        workspace.join("src/lib.rs"),
        "pub fn translate(phrase: &str) -> String { phrase.to_string() }\n",
    )
    .unwrap();
    git_init(&workspace);

    let mut options = Options::default();
    options.workspaces.projects_root = projects.clone();
    options.workspaces.wt_root = projects.join(".worktrees");
    if options.workspaces.wt.is_none() {
        let wt = dir.path().join("wt");
        std::fs::write(
            &wt,
            r#"#!/bin/sh
set -eu
dest="$WT_ROOT/car-translator/$2"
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
            {"kind": "plan", "content": r#"{"action":"cursor_task","prompt":"lucina mock write result.txt=car-translator-ready"}"#},
            {"kind": "reply", "content": "The car translator check finished."}
        ]})),
        |cfg| {
            cfg.act.provider = mock::MOCK_ID.into();
            cfg.act.model = mock::DEFAULT_MODEL.into();
            cfg.act.mode = None;
        },
    )
    .await;
    let data = h
        .chat("On the car translator project, add a stub that translates dashboard warnings")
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
    assert!(data["reply"].as_str().unwrap().contains("queued"), "{data}");
    let runs = manager.snapshots(true);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].labels["from"], "lucina");
    assert_eq!(runs[0].labels["act"], "true");
    assert_eq!(runs[0].labels["lucina.system"], "true");
    assert_eq!(runs[0].labels["lucina.browser"], "true");
    assert!(runs[0].workspace_id.is_some());
    let cwd = Path::new(&runs[0].cwd);
    assert!(cwd.starts_with(projects.join(".worktrees/car-translator")));
    assert!(!workspace.join("result.txt").exists());
    assert_eq!(
        std::fs::read_to_string(cwd.join("result.txt")).unwrap(),
        "car-translator-ready"
    );
    assert_eq!(
        job.result.as_deref(),
        Some("The car translator check finished.")
    );
    assert!(h.timeline_lines().iter().any(|i| i["channel"] == "ios"
        && i["text"] == "The car translator check finished."
        && i["meta"]["jobId"] == id));
    server.abort();
    manager.shutdown().await;
}
