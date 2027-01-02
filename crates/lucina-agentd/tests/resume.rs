//! Integration tests for `lagent resume` and `POST /agents/resume` (TC-C105).
//! Uses only the mock providers and a temp daemon from `tests/common`.

mod common;

use std::time::{Duration, Instant};

use common::Daemon;
use serde_json::{json, Value};

const ROUTING: &str = r#"
[routing]
[[routing.agents]]
name = "free"
provider = "mock"
model = "e2e-fast-stream"
tier = "free"
[[routing.agents]]
name = "backup"
provider = "mock-alt"
model = "e2e-fast-stream"
tier = "free"
"#;

const EMPTY_CHAINS: &str = r#"
[lanes.mock-a]
kind = "mock"
model = "e2e-fast-stream"
[lanes.mock-b]
kind = "mock-alt"
model = "e2e-fast-stream"
[categories]
deep-lucina = ["mock-a", "mock-b"]
"#;

struct Env {
    d: Daemon,
    _cfg: tempfile::TempDir,
    work: tempfile::TempDir,
}

impl Env {
    fn start(extra_env: &[(&str, String)]) -> Env {
        let cfg = tempfile::tempdir().unwrap();
        let routing = cfg.path().join("config.toml");
        let chains = cfg.path().join("chains.toml");
        std::fs::write(&routing, ROUTING).unwrap();
        std::fs::write(&chains, EMPTY_CHAINS).unwrap();
        let mut env = vec![
            ("LUCINA_AGENTD_CONFIG", routing.display().to_string()),
            ("LANE_CONFIG", chains.display().to_string()),
            ("LUCINA_AGENTD_MAX_CREATES_PER_MINUTE", "30".into()),
        ];
        env.extend_from_slice(extra_env);
        let d = Daemon::start_with_env(&env);
        let work = tempfile::tempdir().unwrap();
        let init = common::run(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(work.path()),
        );
        assert_eq!(init.code, 0, "{}", init.stderr);
        Env {
            d,
            _cfg: cfg,
            work,
        }
    }

    fn cwd(&self) -> String {
        self.work.path().display().to_string()
    }

    fn all_agents(&self) -> Vec<Value> {
        let out = common::run(std::process::Command::new("curl").args([
            "-s",
            "--unix-socket",
            &self.d.socket().display().to_string(),
            "http://x/agents?archived=true",
        ]));
        let v: Value = serde_json::from_str(&out.stdout).expect("agents json");
        v["agents"].as_array().cloned().expect("agents array")
    }

    fn post_resume(&self, body: &Value) -> (u16, Value) {
        let out = common::run(std::process::Command::new("curl").args([
            "-s",
            "-w",
            "\n%{http_code}",
            "--unix-socket",
            &self.d.socket().display().to_string(),
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            &body.to_string(),
            "http://x/agents/resume",
        ]));
        let mut parts = out.stdout.rsplitn(2, '\n');
        let code: u16 = parts.next().unwrap().trim().parse().unwrap();
        let body: Value = serde_json::from_str(parts.next().unwrap()).expect("json response");
        (code, body)
    }

    fn wait_status(&self, id: &str, want: &str, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let v = self.d.json(&["inspect", id]);
            if v["Status"].as_str() == Some(want) {
                return v;
            }
            assert!(
                Instant::now() < deadline,
                "agent {id} did not reach status {want}; last={v}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn create_bg(&self, provider: &str, title: &str, prompt: &str, label: Option<&str>) -> String {
        let mut body = json!({
            "provider": provider,
            "model": "e2e-fast-stream",
            "cwd": self.cwd(),
            "title": title,
            "prompt": prompt,
        });
        if let Some(kv) = label {
            let (k, v) = kv.split_once('=').unwrap();
            body["labels"] = json!({ k: v });
        }
        let out = common::run(std::process::Command::new("curl").args([
            "-s",
            "--unix-socket",
            &self.d.socket().display().to_string(),
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            &body.to_string(),
            "http://x/agents",
        ]));
        let v: Value = serde_json::from_str(&out.stdout).expect("create json");
        v["id"]
            .as_str()
            .unwrap_or_else(|| panic!("id in {v}"))
            .to_string()
    }
}

#[test]
fn same_session_goes_on_and_unarchives() {
    let e = Env::start(&[]);
    let id = e.create_bg("mock", "TC-R101: fix parser", "emit synthetic turn failure", None);
    e.wait_status(&id, "error", Duration::from_secs(10));

    // Archive it first: archived agents must count and be unarchived.
    e.d.lagent(&["archive", &id]);
    let archived = e.all_agents();
    assert!(archived
        .iter()
        .find(|a| a["id"] == id)
        .unwrap()["archivedAt"]
        .is_string());

    // Dry run must NOT unarchive or start anything.
    let dry = e.d.json(&["resume", "TC-R101", "--dry-run"]);
    assert_eq!(dry["dryRun"], true);
    assert_eq!(dry["items"][0]["status"], "continued");
    assert!(e.all_agents()
        .iter()
        .find(|a| a["id"] == id)
        .unwrap()["archivedAt"]
        .is_string());

    // Real resume by run id continues the same session and unarchives it.
    let res = e.d.json(&["resume", "TC-R101"]);
    assert_eq!(res["items"].as_array().unwrap().len(), 1, "{res}");
    assert_eq!(res["items"][0]["status"], "continued", "{res}");
    assert_eq!(res["items"][0]["mode"], "same_session", "{res}");
    assert_eq!(res["items"][0]["agentId"], id, "{res}");
    assert_eq!(res["items"][0]["unarchived"], true, "{res}");
    assert_eq!(res["started"][0], id, "{res}");
    assert_eq!(e.all_agents().len(), 1, "no second agent should be created");
    assert!(e.all_agents()[0]["archivedAt"].is_null(), "should be unarchived");

    let logs = e.d.lagent(&["logs", &id]).stdout;
    assert!(logs.contains("not by a mistake of yours"), "{logs}");
    assert!(logs.contains("git status"), "{logs}");
    assert!(logs.contains("git diff"), "{logs}");
    assert!(logs.contains("git log"), "{logs}");
}

#[test]
fn refusal_hands_over_via_router_and_archives_old() {
    let e = Env::start(&[]);
    let old_id = e.create_bg(
        "mock",
        "TC-R435: resume handover",
        "emit synthetic auth failure",
        Some("reach=rt-123"),
    );
    e.wait_status(&old_id, "error", Duration::from_secs(10));

    let out = e.d.lagent(&["resume", "TC-R435"]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(
        out.stdout.contains("TC-R435  resumed on mock-alt/"),
        "expected formatted line, got: {}",
        out.stdout
    );

    let all = e.all_agents();
    assert_eq!(all.len(), 2, "{all:#?}");
    let old = all.iter().find(|a| a["id"] == old_id).unwrap();
    let new = all.iter().find(|a| a["id"] != old_id).unwrap();
    let new_id = new["id"].as_str().unwrap();

    assert!(old["archivedAt"].is_string(), "old agent must be archived");
    assert_eq!(old["labels"]["lucina.continued-on"], new_id);
    assert_eq!(old["labels"]["lucina.continued-provider"], "mock-alt");

    assert_eq!(new["provider"], "mock-alt");
    assert_eq!(new["title"], "TC-R435: resume handover");
    assert_eq!(new["labels"]["lucina.continued-from"], old_id);
    assert_eq!(new["labels"]["reach"], "rt-123");

    let logs = e.d.lagent(&["logs", new_id]).stdout;
    assert!(logs.contains("not by a mistake of yours"), "{logs}");
    assert!(logs.contains("<original-task>"), "{logs}");
    assert!(logs.contains("emit synthetic auth failure"), "{logs}");
}

#[test]
fn batch_resume_queues_and_drains() {
    let e = Env::start(&[
        ("LUCINA_AGENTD_MAX_AGENTS_PER_CALLER", "1".into()),
        ("LUCINA_AGENTD_MAX_AGENTS_HOST", "2".into()),
    ]);
    let mut old_ids = Vec::new();
    for n in 1..=3 {
        let id = e.create_bg(
            "mock",
            &format!("TC-R50{n}: task {n}"),
            "emit synthetic quota failure",
            None,
        );
        e.wait_status(&id, "error", Duration::from_secs(10));
        old_ids.push(id);
    }
    // One auth failure trips `mock`'s breaker (under a different lead so --lead TC skips it).
    let trip_id = e.create_bg("mock", "VS-R999: trip", "emit synthetic auth failure", None);
    e.wait_status(&trip_id, "error", Duration::from_secs(10));

    let res = e.d.json(&["resume", "--lead", "TC"]);
    let started = res["started"].as_array().unwrap();
    let queued = res["queued"].as_array().unwrap();
    assert_eq!(started.len(), 1, "limit=1 should start 1: {res}");
    assert_eq!(queued.len(), 2, "limit=1 should queue 2: {res}");

    let mut new_ids: Vec<String> = Vec::new();
    new_ids.extend(started.iter().map(|v| v.as_str().unwrap().to_string()));
    new_ids.extend(queued.iter().map(|v| v.as_str().unwrap().to_string()));

    // Wait for the queue to drain and every resumed agent to finish its 2s turn.
    for nid in &new_ids {
        let v = e.wait_status(nid, "idle", Duration::from_secs(20));
        assert!(
            v["Labels"].is_null() || v["Labels"]["lucina.queued"].is_null(),
            "queued label should clear once started: {v}"
        );
    }
    for oid in &old_ids {
        let old = e
            .all_agents()
            .into_iter()
            .find(|a| a["id"] == *oid)
            .unwrap();
        assert!(old["archivedAt"].is_string(), "old agent {oid} should be archived");
    }
}

#[test]
fn second_concurrent_call_starts_nothing() {
    let e = Env::start(&[]);
    let old_id = e.create_bg(
        "mock",
        "TC-R600: concurrent",
        "emit synthetic auth failure",
        None,
    );
    e.wait_status(&old_id, "error", Duration::from_secs(10));

    let sock1 = e.d.socket();
    let sock2 = e.d.socket();
    let body = json!({ "targets": [old_id] }).to_string();
    let b1 = body.clone();
    let b2 = body;

    let t1 = std::thread::spawn(move || {
        common::run(std::process::Command::new("curl").args([
            "-s",
            "--unix-socket",
            &sock1.display().to_string(),
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            &b1,
            "http://x/agents/resume",
        ]))
        .stdout
    });
    let t2 = std::thread::spawn(move || {
        common::run(std::process::Command::new("curl").args([
            "-s",
            "--unix-socket",
            &sock2.display().to_string(),
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            &b2,
            "http://x/agents/resume",
        ]))
        .stdout
    });

    let r1: Value = serde_json::from_str(&t1.join().unwrap()).unwrap();
    let r2: Value = serde_json::from_str(&t2.join().unwrap()).unwrap();
    let total_started =
        r1["started"].as_array().unwrap().len() + r2["started"].as_array().unwrap().len();
    assert_eq!(total_started, 1, "r1={r1}\nr2={r2}");
    assert_eq!(
        e.all_agents().len(),
        2,
        "only one replacement agent should exist"
    );
}

#[test]
fn running_and_completed_agents_are_left_alone() {
    let e = Env::start(&[]);
    let running_id = e.create_bg(
        "mock",
        "TC-R700: still working",
        "five-minute background task",
        None,
    );
    e.wait_status(&running_id, "running", Duration::from_secs(10));

    let res = e.d.json(&["resume", "TC-R700"]);
    assert_eq!(res["items"][0]["status"], "running", "{res}");
    assert!(res["started"].as_array().unwrap().is_empty(), "{res}");
    assert_eq!(
        e.d.json(&["inspect", &running_id])["Status"],
        "running",
        "running agent must remain untouched"
    );

    // Complete an agent normally; it must be left alone unless named with --again.
    let done_id = e.create_bg(
        "mock",
        "TC-R701: finished",
        "lucina mock write ok.txt=done",
        None,
    );
    e.wait_status(&done_id, "idle", Duration::from_secs(10));

    let res_done = e.d.json(&["resume", "TC-R701"]);
    assert_eq!(res_done["items"][0]["status"], "completed", "{res_done}");
    assert!(res_done["started"].as_array().unwrap().is_empty(), "{res_done}");

    let res_again = e.d.json(&["resume", "TC-R701", "--again"]);
    assert_eq!(res_again["items"][0]["status"], "continued", "{res_again}");
    assert_eq!(res_again["started"][0], done_id, "{res_again}");

    let _ = e.d.lagent(&["stop", &running_id]);
}

#[test]
fn disallowed_model_is_refused_with_allowed_names() {
    let e = Env::start(&[]);
    for body in [
        json!({ "allCutOff": true, "provider": "antigravity", "model": "gemini-neon" }),
        json!({ "allCutOff": true, "provider": "claude", "model": "claude-opus-5-6" }),
        json!({ "allCutOff": true, "provider": "opencode", "model": "opencode/deepseek-v4.1" }),
        json!({ "allCutOff": true, "provider": "codex", "model": "gpt-6.1-sol" }),
    ] {
        let (code, resp) = e.post_resume(&body);
        assert_eq!(code, 400, "{body} -> {code} {resp}");
        let msg = resp["error"]["message"].as_str().unwrap_or("");
        assert!(msg.contains("qoder"), "{msg}");
        assert!(msg.contains("gemini-helium"), "{msg}");
        assert!(msg.contains("gemini-4-hydrogen"), "{msg}");
        assert!(msg.contains("claude-haiku-5-5"), "{msg}");
        assert!(msg.contains("opencode"), "{msg}");
        assert!(msg.contains("-free"), "{msg}");
    }
}
