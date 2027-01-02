//! `agents_left`, `agent_resume`, `agents_archive`, `agents_unarchive` against stand-in HTTP servers:
//! one implementing the four routes, and one returning 404 (an older daemon).

mod common;

use std::sync::{Arc, Mutex};

use axum::extract::{Query, Request};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use common::*;
use serde_json::{json, Value};

#[derive(Default, Clone)]
struct Seen {
    requests: Vec<(String, String, Value)>,
}

async fn stand_in_with_routes() -> (String, Arc<Mutex<Seen>>) {
    let seen = Arc::new(Mutex::new(Seen::default()));

    let s1 = seen.clone();
    let s2 = seen.clone();
    let s3 = seen.clone();
    let s4 = seen.clone();

    let app = Router::new()
        .route(
            "/v1/agents/left",
            get(
                move |Query(q): Query<std::collections::HashMap<String, String>>, req: Request| {
                    let s = s1.clone();
                    let uri = req.uri().to_string();
                    async move {
                        s.lock()
                            .unwrap()
                            .requests
                            .push(("GET".into(), uri, json!(q)));
                        Json(json!({
                            "rows": [{
                                "repo": "SecretaryIOS",
                                "name": "tc-agent-archive",
                                "path": "/work-trees/SecretaryIOS/tc-agent-archive",
                                "workspaceId": "wks_1",
                                "branch": "tc-agent-archive",
                                "head": "abc1234",
                                "headAgeSecs": 120,
                                "headAge": "2m",
                                "uncommitted": 1,
                                "ahead": 2,
                                "trunk": "main",
                                "merged": false,
                                "leads": ["TC"],
                                "agent": {
                                    "id": "agt-1",
                                    "title": "TC-R443 archive",
                                    "runId": "TC-R443",
                                    "provider": "mock"
                                },
                                "agentEnd": "stopped",
                                "next": "resume"
                            }],
                            "mergedCleanCount": 0,
                            "totalCount": 1,
                            "elapsedMs": 7
                        }))
                    }
                },
            ),
        )
        .route(
            "/v1/agents/resume",
            post(move |Json(body): Json<Value>| {
                let s = s2.clone();
                async move {
                    s.lock().unwrap().requests.push((
                        "POST".into(),
                        "/v1/agents/resume".into(),
                        body,
                    ));
                    Json(json!({
                        "dryRun": true,
                        "items": [{
                            "target": "TC-R443",
                            "label": "TC-R443",
                            "agentId": "agt-1",
                            "newAgentId": "agt-2",
                            "status": "resumed",
                            "provider": "qoder",
                            "model": "efficient",
                            "mode": "default",
                            "archivedOld": false,
                            "unarchived": true
                        }],
                        "started": ["agt-2"],
                        "queued": [],
                        "skipped": []
                    }))
                }
            }),
        )
        .route(
            "/v1/agents/archive",
            post(move |Json(body): Json<Value>| {
                let s = s3.clone();
                async move {
                    s.lock().unwrap().requests.push((
                        "POST".into(),
                        "/v1/agents/archive".into(),
                        body,
                    ));
                    Json(json!({
                        "action": "archive",
                        "dryRun": false,
                        "matched": 2,
                        "done": [{
                            "agentId": "agt-1",
                            "shortId": "agt-1",
                            "title": "Done task",
                            "status": "archived",
                            "archivedAt": "2027-01-02T10:00:00Z"
                        }],
                        "skipped": [{
                            "agentId": "agt-2",
                            "shortId": "agt-2",
                            "title": "Dirty task",
                            "status": "idle",
                            "reason": "uncommitted files in worktree"
                        }],
                        "notFound": []
                    }))
                }
            }),
        )
        .route(
            "/v1/agents/unarchive",
            post(move |Json(body): Json<Value>| {
                let s = s4.clone();
                async move {
                    s.lock().unwrap().requests.push((
                        "POST".into(),
                        "/v1/agents/unarchive".into(),
                        body,
                    ));
                    Json(json!({
                        "action": "unarchive",
                        "dryRun": false,
                        "matched": 1,
                        "done": [{
                            "agentId": "agt-1",
                            "shortId": "agt-1",
                            "title": "Gone wt",
                            "status": "closed",
                            "worktreeMissing": true,
                            "branch": "tc-gone",
                            "branchExists": true,
                            "warning": "worktree is gone (/work-trees/SecretaryIOS/gone); branch tc-gone still exists"
                        }],
                        "skipped": [],
                        "notFound": []
                    }))
                }
            }),
        );

    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, seen)
}

async fn stand_in_old_daemon() -> String {
    let app = Router::new().fallback(|| async {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "NOT_FOUND", "message": "no such route"}})),
        )
            .into_response()
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

#[tokio::test]
async fn shelf_tools_call_new_routes_with_expected_shapes() {
    let (url, seen) = stand_in_with_routes().await;
    let h = start_with(|cfg, _| {
        cfg.backend_url = url;
        cfg.agents_token = Some("svc_test_agents_token".into());
    })
    .await;
    let caller = h.issue("hermes", "read,agents");

    let names = h.tool_names(&caller).await;
    for tool in [
        "agents_left",
        "agent_resume",
        "agents_archive",
        "agents_unarchive",
    ] {
        assert!(names.iter().any(|n| n == tool), "missing tool {tool}");
    }

    let (err, text) = h
        .call(
            &caller,
            "agents_left",
            json!({"lead": "TC", "repo": "SecretaryIOS", "all": true}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("SecretaryIOS/tc-agent-archive"), "{text}");
    assert!(text.contains("1 uncommitted"), "{text}");
    assert!(text.contains("+2"), "{text}");
    assert!(text.contains("lead=TC"), "{text}");

    let (err, text) = h
        .call(
            &caller,
            "agent_resume",
            json!({"targets": ["TC-R443"], "lead": "TC", "dry_run": true, "provider": "qoder"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(
        text.contains("TC-R443") && text.contains("resumed"),
        "{text}"
    );

    let (err, text) = h
        .call(
            &caller,
            "agents_archive",
            json!({"targets": ["agt-1", "agt-2"], "lead": "TC", "ended": true, "older_than": "2d"}),
        )
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("Archived 1 agent(s), skipped 1"), "{text}");
    assert!(text.contains("uncommitted files in worktree"), "{text}");

    let (err, text) = h
        .call(&caller, "agents_unarchive", json!({"targets": ["agt-1"]}))
        .await;
    assert!(!err, "{text}");
    assert!(text.contains("branch tc-gone still exists"), "{text}");

    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs.requests.len(), 4);
    assert_eq!(reqs.requests[0].0, "GET");
    assert!(
        reqs.requests[0].1.starts_with("/v1/agents/left?"),
        "{}",
        reqs.requests[0].1
    );
    assert_eq!(reqs.requests[0].2["lead"], "TC");
    assert_eq!(reqs.requests[0].2["repo"], "SecretaryIOS");
    assert_eq!(reqs.requests[0].2["all"], "true");

    assert_eq!(reqs.requests[1].1, "/v1/agents/resume");
    assert_eq!(reqs.requests[1].2["targets"], json!(["TC-R443"]));
    assert_eq!(reqs.requests[1].2["dryRun"], true);
    assert_eq!(reqs.requests[1].2["provider"], "qoder");

    assert_eq!(reqs.requests[2].1, "/v1/agents/archive");
    assert_eq!(reqs.requests[2].2["targets"], json!(["agt-1", "agt-2"]));
    assert_eq!(reqs.requests[2].2["ended"], true);
    assert_eq!(reqs.requests[2].2["olderThan"], "2d");

    assert_eq!(reqs.requests[3].1, "/v1/agents/unarchive");
    assert_eq!(reqs.requests[3].2["targets"], json!(["agt-1"]));
}

#[tokio::test]
async fn shelf_tools_report_older_daemon_on_404() {
    let url = stand_in_old_daemon().await;
    let h = start_with(|cfg, _| {
        cfg.backend_url = url;
        cfg.agents_token = Some("svc_test_agents_token".into());
    })
    .await;
    let caller = h.issue("hermes", "read,agents");

    for (name, args) in [
        ("agents_left", json!({})),
        ("agent_resume", json!({"targets": ["TC-R443"]})),
        ("agents_archive", json!({"targets": ["agt-1"]})),
        ("agents_unarchive", json!({"targets": ["agt-1"]})),
    ] {
        let (err, text) = h.call(&caller, name, args).await;
        assert!(err, "{name} should fail on 404");
        assert!(
            text.contains("this daemon is older than the tool"),
            "{name}: {text}"
        );
    }
}
