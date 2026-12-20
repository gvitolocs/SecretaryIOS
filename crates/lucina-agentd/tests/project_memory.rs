//! A new agent is given its project's Lucinavira memory on the first turn only.
//!
//! The seam is `Manager::start_turn`: `<lucinavira>…</lucinavira>` goes after
//! the guidelines and before a fork's history. The store is the checkout's
//! `.lucinavira`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lucina_agentd::lane::LaneConfig;
use lucina_agentd::manager::{ActiveTurnBehavior, CreateRequest, Manager};
use lucina_agentd::mock::MockProvider;
use lucina_agentd::project_memory::NewDecision;
use lucina_agentd::provider::Provider;
use lucina_agentd::store::Store;
use lucina_agents::{AgentStatus, TimelineItem};

const OPEN: &str = "<lucinavira>\n";

struct Rig {
    dir: tempfile::TempDir,
    repo: PathBuf,
}

impl Rig {
    fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        Rig { dir, repo }
    }

    fn cwd(&self) -> String {
        self.repo.display().to_string()
    }

    fn manager(&self) -> Manager {
        Manager::open(
            Store::open(&self.dir.path().join("state")).unwrap(),
            vec![Arc::new(MockProvider) as Arc<dyn Provider>],
            LaneConfig::default(),
        )
        .unwrap()
    }
}

fn seed(repo: &std::path::Path) {
    let dir = repo.join(".lucinavira");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("roadmap.yaml"),
        "current_phase:\n  name: Persistence\n  status: in_progress\n  next_action: Load the project memory\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("decisions.jsonl"),
        concat!(
            "{\"id\":\"D000001\",\"ts\":\"2026-01-01T00:00:00Z\",\"decision\":\"Keep the public API on the Pi.\",\"do_not_revert\":true,\"outcome\":null,\"file_path\":\"docs/API.md\"}\n",
            "{\"id\":\"D000002\",\"ts\":\"2026-02-01T00:00:00Z\",\"decision\":\"Drop this approach.\",\"do_not_revert\":false,\"outcome\":null}\n",
            "{\"id\":\"D000002\",\"ts\":\"2026-02-02T00:00:00Z\",\"_amendment_to_id\":\"D000002\",\"outcome\":\"reverted\"}\n",
        ),
    )
    .unwrap();
}

async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..1000 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for: {what}");
}

async fn start(m: &Manager, cwd: &str, prompt: &str) -> String {
    let snap = m
        .create(CreateRequest {
            provider: "mock/e2e-fast-stream".into(),
            cwd: cwd.into(),
            prompt: Some(prompt.into()),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let id = snap.id;
    until("the provider got the prompt", || !users(m, &id).is_empty()).await;
    id
}

fn users(m: &Manager, id: &str) -> Vec<String> {
    m.timeline(id, 0, 0)
        .unwrap()
        .1
        .into_iter()
        .filter_map(|r| match r.item {
            TimelineItem::UserMessage { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn the_first_turn_carries_the_project_memory_exactly_once() {
    let rig = Rig::new();
    seed(&rig.repo);
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests").await;
    let sent = &users(&m, &id)[0];
    assert!(sent.starts_with(OPEN), "{sent}");
    assert!(sent.contains("Phase: Persistence (in_progress)"), "{sent}");
    assert!(sent.contains("[D000001] locked"), "{sent}");
    assert!(sent.contains("Keep the public API on the Pi."), "{sent}");
    assert!(!sent.contains("Drop this approach"), "{sent}");
    assert!(sent.ends_with("fix the tests"), "{sent}");
    assert_eq!(sent.matches("<lucinavira>").count(), 1, "{sent}");
    assert!(!sent.to_ascii_lowercase().contains("codevira"), "{sent}");
    let hash = m.snapshot(&id).unwrap().project_memory_hash.clone();
    assert!(hash.as_deref().is_some_and(|h| h.len() == 12), "{hash:?}");

    until("idle", || {
        m.snapshot(&id).unwrap().status == AgentStatus::Idle
    })
    .await;
    m.send(&id, "second task", ActiveTurnBehavior::Interrupt)
        .await
        .unwrap();
    until("the second prompt", || users(&m, &id).len() == 2).await;
    assert_eq!(users(&m, &id)[1], "second task");
}

#[tokio::test]
async fn a_project_with_no_memory_starts_without_the_block() {
    let rig = Rig::new();
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests").await;
    assert_eq!(users(&m, &id)[0], "fix the tests");
    assert!(m.snapshot(&id).unwrap().project_memory_hash.is_none());
}

#[tokio::test]
async fn remembering_on_the_project_is_what_the_next_agent_reads() {
    let rig = Rig::new();
    let m = rig.manager();
    let project = m.workspaces().create_project(&rig.cwd()).await.unwrap();
    let recorded = m
        .remember_project(
            &project.project_id,
            NewDecision {
                decision: "New agents load the project memory.".into(),
                context: Some("Otherwise they start blank.".into()),
                file_path: Some("docs/agents.md".into()),
                do_not_revert: true,
                tags: vec!["agents".into()],
            },
        )
        .unwrap();
    assert!(recorded.id.starts_with('D'), "{}", recorded.id);
    let (root, found) = m.project_memory_of(&project.project_id).unwrap();
    let lucina_agentd::project_memory::Found::Text(text) = found else {
        panic!("expected a brief");
    };
    assert!(
        text.contains("New agents load the project memory."),
        "{text}"
    );
    assert_eq!(root, rig.repo);

    let id = start(&m, &rig.cwd(), "continue").await;
    let sent = &users(&m, &id)[0];
    assert!(sent.contains("[D000001] locked"), "{sent}");
    assert!(
        sent.contains("New agents load the project memory."),
        "{sent}"
    );
    assert!(sent.ends_with("continue"), "{sent}");
}
