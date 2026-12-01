//! The one shared guideline text every agent agentd starts sees on its first turn (LA-C082).
//!
//! The seam is `Manager::start_turn`: the block goes ahead of the fork seed and the prompt,
//! read from the repo's trunk and never from the working tree or the agent's own branch
//! (design: `docs/design/agents.md`).
//!
//! In process with the mock provider: `echoes_user_message` puts the exact string agentd
//! handed the provider into the timeline, so that row is what these tests read.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use lucina_agentd::lane::LaneConfig;
use lucina_agentd::manager::{ActiveTurnBehavior, CreateRequest, Manager};
use lucina_agentd::mock::MockProvider;
use lucina_agentd::provider::Provider;
use lucina_agentd::store::Store;
use lucina_agents::{AgentStatus, TimelineItem};
use sha2::{Digest, Sha256};

const FILE: &str = "docs/agent-guidelines.md";
const OPEN: &str = "<guidelines>\n";
const CLOSE: &str = "\n</guidelines>\n\n";
const CAP: usize = 4096;

/// A temp git repo whose `main` carries (or does not carry) the guidelines file.
struct Rig {
    dir: tempfile::TempDir,
    repo: PathBuf,
}

impl Rig {
    fn new(text: Option<&str>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        git(
            dir.path(),
            &["init", "-q", "-b", "main", &root.display().to_string()],
        );
        git(&root, &["config", "user.email", "t@t"]);
        git(&root, &["config", "user.name", "t"]);
        std::fs::write(root.join("a.txt"), "1\n").unwrap();
        commit(&root, "init");
        if let Some(t) = text {
            std::fs::create_dir_all(root.join("docs")).unwrap();
            std::fs::write(root.join(FILE), t).unwrap();
            commit(&root, "guidelines");
        }
        Rig { dir, repo: root }
    }

    fn cwd(&self) -> String {
        self.repo.display().to_string()
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    /// A daemon over this state: `open` again for the restarted one.
    fn manager(&self) -> Manager {
        Manager::open(
            Store::open(&self.state()).unwrap(),
            providers(),
            LaneConfig::default(),
        )
        .unwrap()
    }
}

fn providers() -> Vec<Arc<dyn Provider>> {
    vec![Arc::new(MockProvider)]
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(
        dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            message,
        ],
    );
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

/// An agent whose first prompt is `prompt` (with `seed` as a fork's history); its id.
async fn start(m: &Manager, cwd: &str, prompt: &str, seed: Option<&str>) -> String {
    let snap = m
        .create(CreateRequest {
            provider: "mock/e2e-fast-stream".into(),
            cwd: cwd.into(),
            prompt: Some(prompt.into()),
            seed_context: seed.map(str::to_string),
            ..CreateRequest::default()
        })
        .await
        .unwrap();
    let id = snap.id;
    until("the provider got the prompt", || !users(m, &id).is_empty()).await;
    id
}

/// What the provider was handed, one entry per turn.
fn users(m: &Manager, id: &str) -> Vec<String> {
    rows(m, id)
        .iter()
        .filter_map(|r| match &r.item {
            TimelineItem::UserMessage { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn notes(m: &Manager, id: &str) -> Vec<String> {
    rows(m, id)
        .iter()
        .filter_map(|r| match &r.item {
            TimelineItem::Notification { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn rows(m: &Manager, id: &str) -> Vec<lucina_agents::TimelineRow> {
    m.timeline(id, 0, 0).unwrap().1
}

/// The text of the single block `sent` starts with, `None` when it carries none.
fn block(sent: &str) -> Option<String> {
    let rest = sent.strip_prefix(OPEN)?;
    let end = rest.find(CLOSE)?;
    (rest[..end].matches("<guidelines>").count() == 0).then(|| rest[..end].to_string())
}

fn sha12(text: &str) -> String {
    let hex: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    hex.chars().take(12).collect()
}

// -- which turn carries the block ---------------------------------------------------

#[tokio::test]
async fn the_first_turn_carries_the_guidelines_exactly_once() {
    let rig = Rig::new(Some("Be concise.\n"));
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests", None).await;
    let sent = &users(&m, &id)[0];
    assert_eq!(sent, &format!("{OPEN}Be concise.{CLOSE}fix the tests"));
    assert_eq!(
        sent.matches("<guidelines>").count(),
        1,
        "one block, not two: {sent}"
    );
}

#[tokio::test]
async fn a_second_turn_does_not_carry_them() {
    let rig = Rig::new(Some("Be concise.\n"));
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "first task", None).await;
    until("idle", || {
        m.snapshot(&id).unwrap().status == AgentStatus::Idle
    })
    .await;
    m.send(&id, "second task", ActiveTurnBehavior::Interrupt)
        .await
        .unwrap();
    until("the second prompt", || users(&m, &id).len() == 2).await;
    let u = users(&m, &id);
    assert_eq!(u[0], format!("{OPEN}Be concise.{CLOSE}first task"));
    assert_eq!(
        u[1], "second task",
        "a later turn of the same session carries no block"
    );
}

#[tokio::test]
async fn a_resumed_agent_does_not_carry_them() {
    let rig = Rig::new(Some("Be concise.\n"));
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "first task", None).await;
    assert!(
        users(&m, &id)[0].starts_with(OPEN),
        "the first turn carries them"
    );
    until("idle", || {
        m.snapshot(&id).unwrap().status == AgentStatus::Idle
    })
    .await;
    drop(m);
    // Another daemon on the same state: the agent is loaded from the store and its
    // provider session resumed, so its next prompt is not a session's first turn.
    let m = rig.manager();
    assert!(m.snapshot(&id).is_ok(), "the agent is loaded again");
    m.send(&id, "after the restart", ActiveTurnBehavior::Interrupt)
        .await
        .unwrap();
    until("the resumed prompt", || users(&m, &id).len() == 2).await;
    let u = users(&m, &id);
    assert_eq!(
        u[1], "after the restart",
        "a resumed session carries no block"
    );
}

#[tokio::test]
async fn a_fork_carries_guidelines_then_seed_then_prompt() {
    let rig = Rig::new(Some("Be concise.\n"));
    let m = rig.manager();
    let seed = "## Earlier chat\nuser: hi there\nassistant: here is where we are";
    let id = start(&m, &rig.cwd(), "continue the work", Some(seed)).await;
    assert_eq!(
        users(&m, &id)[0],
        format!("{OPEN}Be concise.{CLOSE}{seed}\n\ncontinue the work")
    );
}

// -- where the text comes from ------------------------------------------------------

#[tokio::test]
async fn a_missing_file_injects_nothing() {
    let rig = Rig::new(None);
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests", None).await;
    assert_eq!(users(&m, &id)[0], "fix the tests");
    assert!(
        notes(&m, &id).iter().all(|n| !n.contains("guidelines")),
        "{:?}",
        notes(&m, &id)
    );
}

#[tokio::test]
async fn no_repo_injects_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let m = Manager::open(
        Store::open(&dir.path().join("state")).unwrap(),
        providers(),
        LaneConfig::default(),
    )
    .unwrap();
    let id = start(&m, &work.display().to_string(), "fix the tests", None).await;
    assert_eq!(users(&m, &id)[0], "fix the tests");
    assert!(
        notes(&m, &id).iter().all(|n| !n.contains("guidelines")),
        "{:?}",
        notes(&m, &id)
    );
}

/// The trunk wins: neither a working-tree edit nor a commit on the branch the agent works on
/// changes what it is told, so a run cannot loosen its own rules.
#[tokio::test]
async fn a_working_tree_edit_of_the_file_is_ignored() {
    let rig = Rig::new(Some("TRUNK RULES\n"));
    std::fs::write(rig.repo.join(FILE), "LOOSENED BY THE RUN\n").unwrap();
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests", None).await;
    assert_eq!(
        users(&m, &id)[0],
        format!("{OPEN}TRUNK RULES{CLOSE}fix the tests"),
        "a dirty edit is not read"
    );
    drop(m);

    // The same loosening, committed on the branch the agent works on: still the trunk's text.
    git(&rig.repo, &["checkout", "-q", "-b", "work"]);
    commit(&rig.repo, "the run loosens its own rules");
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests", None).await;
    assert_eq!(
        users(&m, &id)[0],
        format!("{OPEN}TRUNK RULES{CLOSE}fix the tests"),
        "the agent's branch is not read"
    );
}

// -- the cap -----------------------------------------------------------------------

#[tokio::test]
async fn a_file_past_the_cap_is_not_injected_and_the_note_says_so() {
    let rig = Rig::new(Some(&"x".repeat(CAP + 1)));
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests", None).await;
    assert_eq!(
        users(&m, &id)[0],
        "fix the tests",
        "an oversized file is never injected"
    );
    let want = format!("guidelines not injected: {} bytes, cap {CAP}", CAP + 1);
    until("the note", || notes(&m, &id).iter().any(|n| n == &want)).await;
}

#[tokio::test]
async fn a_file_of_exactly_the_cap_is_injected() {
    let text = "x".repeat(CAP);
    let rig = Rig::new(Some(&text));
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests", None).await;
    assert_eq!(
        users(&m, &id)[0],
        format!("{OPEN}{text}{CLOSE}fix the tests")
    );
}

#[tokio::test]
async fn an_empty_file_injects_nothing() {
    let rig = Rig::new(Some("\n"));
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests", None).await;
    assert_eq!(users(&m, &id)[0], "fix the tests");
    assert!(
        notes(&m, &id).iter().all(|n| !n.contains("guidelines")),
        "{:?}",
        notes(&m, &id)
    );
}

// -- the version on the record -----------------------------------------------------

#[tokio::test]
async fn the_hash_of_the_injected_text_is_on_the_agent_record() {
    let rig = Rig::new(Some("Be concise.\n"));
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests", None).await;
    let text = block(&users(&m, &id)[0]).expect("the turn carried a block");
    let want = sha12(&text);

    let snap = serde_json::to_value(m.snapshot(&id).unwrap()).unwrap();
    assert_eq!(
        snap["guidelinesHash"], want,
        "the agent JSON names the version, twelve hex characters"
    );

    let db = rusqlite::Connection::open(rig.state().join("agents.db")).unwrap();
    let column: Option<String> = db
        .query_row(
            "SELECT guidelines_hash FROM agents WHERE id = ?1",
            rusqlite::params![id],
            |r| r.get(0),
        )
        .expect("the nullable column on the agents table");
    assert_eq!(
        column.as_deref(),
        Some(want.as_str()),
        "and the agents database keeps it"
    );
}

#[tokio::test]
async fn a_turn_without_a_block_leaves_the_hash_unset() {
    let rig = Rig::new(None);
    let m = rig.manager();
    let id = start(&m, &rig.cwd(), "fix the tests", None).await;
    let snap = serde_json::to_value(m.snapshot(&id).unwrap()).unwrap();
    assert!(snap["guidelinesHash"].is_null(), "{snap}");
    let db = rusqlite::Connection::open(rig.state().join("agents.db")).unwrap();
    let column: Option<String> = db
        .query_row(
            "SELECT guidelines_hash FROM agents WHERE id = ?1",
            rusqlite::params![id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(column, None, "nothing injected, nothing recorded");
}
