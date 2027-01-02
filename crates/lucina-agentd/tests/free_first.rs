//! Free agents first (`src/router.rs`, `src/manager/routing.rs`, VS-C150), on a real daemon with the mock
//! providers standing in: `free` costs nothing, `paid` is the subscription. The failure of 2027-01-02: a
//! free agent had all its quota and the work went to the subscription, and a run that hit its limit had
//! nobody to take it over because the chain held one lane.

mod common;

use common::Daemon;
use serde_json::Value;

const ROUTING: &str = r#"
[routing]
[[routing.agents]]
name = "free"
provider = "mock"
model = "e2e-fast-stream"
tier = "free"
lane = "free-lane"
[[routing.agents]]
name = "paid"
provider = "mock-alt"
model = "e2e-fast-stream"
tier = "subscription"
"#;

/// The owner's chain as it stood that day: one lane, which no agent here stands for. The detector is his
/// `claude-usage-limit`, applied to the mock kinds.
const CHAINS: &str = r#"
[lanes.qoder]
kind = "command"
[lanes.mock-a]
kind = "mock"
[lanes.mock-b]
kind = "mock-alt"
[categories]
deep-lucina = ["qoder"]
[[detectors]]
name = "claude-usage-limit"
kinds = ["mock", "mock-alt"]
outcome = "quota"
pattern = '(?i)you.ve hit your (session |weekly |monthly |usage |daily )?limit|usage limit'
"#;

struct Env {
    d: Daemon,
    cfg: tempfile::TempDir,
    work: tempfile::TempDir,
}

impl Env {
    fn start() -> Env {
        let cfg = tempfile::tempdir().unwrap();
        let (routing, chains) = (
            cfg.path().join("config.toml"),
            cfg.path().join("chains.toml"),
        );
        std::fs::write(&routing, ROUTING).unwrap();
        std::fs::write(&chains, CHAINS).unwrap();
        let d = Daemon::start_with_env(&[
            ("LUCINA_AGENTD_CONFIG", routing.display().to_string()),
            ("LANE_CONFIG", chains.display().to_string()),
            ("LUCINA_AGENTD_WATCH_TICK_MS", "200".to_string()),
            (
                "LANE_STATE_DIR",
                cfg.path().join("lane-state").display().to_string(),
            ),
        ]);
        // A repository, as in `handoff.rs`: the mock reads what it is to do at the start of the prompt.
        let work = tempfile::tempdir().unwrap();
        let init = common::run(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(work.path()),
        );
        assert_eq!(init.code, 0, "{}", init.stderr);
        Env { d, cfg, work }
    }

    /// What the owner writes into the settings file while the service runs.
    fn pause(&self, providers: &str) {
        let text = ROUTING.replace(
            "[routing]\n",
            &format!("[routing]\npaused = [{providers}]\n"),
        );
        std::fs::write(self.cfg.path().join("config.toml"), text).unwrap();
    }

    fn cwd(&self) -> String {
        self.work.path().display().to_string()
    }

    /// `lagent run` with `extra` arguments.
    fn run(&self, extra: &[&str], task: &str) -> common::Run {
        let cwd = self.cwd();
        let mut args = vec!["run", "--json", "--cwd", &cwd];
        args.extend(extra);
        args.push(task);
        self.d.lagent(&args)
    }

    fn provider(&self, extra: &[&str]) -> String {
        let r = self.run(extra, "hello");
        assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
        let v: Value = serde_json::from_str(&r.stdout).unwrap();
        v["provider"].as_str().unwrap().to_string()
    }

    fn get(&self, path: &str) -> Value {
        let out = common::run(std::process::Command::new("curl").args([
            "-s",
            "--unix-socket",
            &self.d.socket().display().to_string(),
            &format!("http://x{path}"),
        ]));
        serde_json::from_str(&out.stdout).expect("json")
    }

    fn agents(&self) -> Vec<Value> {
        self.get("/agents")["agents"].as_array().unwrap().clone()
    }
}

#[test]
fn work_without_a_provider_goes_to_the_free_agent_and_easy_work_does_not() {
    let e = Env::start();
    assert_eq!(e.provider(&[]), "mock", "nothing named: the free one");
    assert_eq!(e.provider(&["--kind", "plan"]), "mock");
    assert_eq!(e.provider(&["--kind", "easy"]), "mock-alt");
    let first = e
        .agents()
        .into_iter()
        .find(|a| a["labels"]["lucina.kind"] == "build")
        .expect("the run says what kind it is");
    assert_eq!(first["labels"]["lucina.routing"], "auto");
    assert_eq!(first["labels"]["lucina.routing-reason"], "free");
    let odd = e.run(&["--kind", "soon"], "hello");
    assert_ne!(odd.code, 0);
    assert!(
        odd.stderr.contains("easy, build, plan, background"),
        "{}",
        odd.stderr
    );
}

#[test]
fn naming_the_subscription_while_a_free_agent_is_open_is_refused() {
    let e = Env::start();
    let r = e.run(&["--provider", "mock-alt"], "hello");
    assert_ne!(r.code, 0);
    let said = format!("{}{}", r.stdout, r.stderr);
    assert!(said.contains("free can take this now"), "{said}");
    assert!(e.agents().is_empty(), "nothing was started");
    // The two ways past it, and the free one by name, which needs none.
    let (alt, free) = ("mock-alt/e2e-fast-stream", "mock/e2e-fast-stream");
    assert_eq!(e.provider(&["--provider", alt, "--pin"]), "mock-alt");
    assert_eq!(
        e.provider(&["--provider", alt, "--kind", "easy"]),
        "mock-alt"
    );
    assert_eq!(e.provider(&["--provider", free]), "mock");
}

#[test]
fn a_run_that_hits_its_limit_goes_on_and_the_next_one_starts_elsewhere() {
    let e = Env::start();
    std::fs::write(e.work.path().join("partial.txt"), "half done\n").unwrap();
    let r = e.run(&[], "emit synthetic quota failure while fixing the parser");
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    let agents = e.agents();
    let old = agents.iter().find(|a| a["provider"] == "mock").unwrap();
    let new = agents
        .iter()
        .find(|a| a["provider"] == "mock-alt")
        .unwrap_or_else(|| panic!("nobody took it over: {old:#}"));
    assert_eq!(new["labels"]["lucina.continued-from"], old["id"]);
    assert_eq!(
        new["labels"]["lucina.kind"], "build",
        "it is still the same work"
    );
    assert_eq!(
        std::fs::read_to_string(e.work.path().join("partial.txt")).unwrap(),
        "half done\n"
    );

    // Now the free one is known to be out: new work does not try it, says why, and may be named.
    let v = e.get(&format!("/routing?kind=build&cwd={}", e.cwd()));
    assert_eq!(v["pick"], "paid", "{v}");
    let free = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "free")
        .unwrap();
    assert_eq!(free["open"], false);
    assert!(
        free["why"].as_str().unwrap().starts_with("out of quota"),
        "{v}"
    );
    assert_eq!(e.provider(&["--title", "next"]), "mock-alt");
    let next = e
        .agents()
        .into_iter()
        .find(|a| a["title"] == "next")
        .unwrap();
    assert_eq!(next["labels"]["lucina.fallback-from"], "mock");
    assert_eq!(
        e.provider(&["--provider", "mock-alt/e2e-fast-stream"]),
        "mock-alt"
    );
    let table = e.d.lagent(&["route", "--cwd", &e.cwd()]);
    assert_eq!(table.code, 0);
    assert!(table.stdout.contains("out of quota"), "{}", table.stdout);
}

/// The refusal of 2027-01-02: the plan behind the provider cannot be used. The run goes on with another
/// agent, and the provider is out for the next one instead of failing every run sent to it.
#[test]
fn a_subscription_that_cannot_be_used_is_out_and_its_run_goes_on() {
    let e = Env::start();
    let r = e.run(
        &["--kind", "easy"],
        "emit synthetic subscription failure while reading the log",
    );
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    let agents = e.agents();
    let old = agents.iter().find(|a| a["provider"] == "mock-alt").unwrap();
    let new = agents
        .iter()
        .find(|a| a["provider"] == "mock")
        .unwrap_or_else(|| panic!("nobody took it over: {old:#}"));
    assert_eq!(new["labels"]["lucina.continued-from"], old["id"]);
    let v = e.get(&format!("/routing?kind=easy&cwd={}", e.cwd()));
    assert_eq!(v["pick"], "free", "{v}");
    let paid = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "paid")
        .unwrap();
    assert!(
        paid["why"]
            .as_str()
            .unwrap()
            .contains("plan ended or payment due"),
        "{v}"
    );
    assert_eq!(e.provider(&["--kind", "easy"]), "mock");
}

/// Owner, 2027-01-02: "pause claude use until i restore it". Nothing of a paused provider runs, however it
/// is asked for, and taking the name out of the file brings it back without a restart.
#[test]
fn a_paused_provider_runs_nothing_until_it_is_taken_out_again() {
    let e = Env::start();
    let alt = "mock-alt/e2e-fast-stream";
    let before = e.run(&["--provider", alt, "--kind", "easy"], "hello");
    assert_eq!(before.code, 0, "{}{}", before.stdout, before.stderr);
    let v: Value = serde_json::from_str(&before.stdout).unwrap();
    let old = v["agentId"].as_str().unwrap().to_string();

    e.pause("\"mock-alt\"");
    assert_eq!(e.provider(&["--kind", "easy"]), "mock", "easy work too");
    let count = e.agents().len();
    for extra in [
        &["--provider", alt, "--kind", "easy"][..],
        &["--provider", alt, "--pin"][..],
    ] {
        let r = e.run(extra, "hello");
        assert_ne!(r.code, 0, "{extra:?}");
        let said = format!("{}{}", r.stdout, r.stderr);
        assert!(said.contains("paused by the owner"), "{said}");
    }
    assert_eq!(e.agents().len(), count, "nothing was made");
    let more = e.d.lagent(&["send", &old, "go on"]);
    assert_ne!(more.code, 0, "no further turn either: {}", more.stdout);
    assert!(
        format!("{}{}", more.stdout, more.stderr).contains("paused by the owner"),
        "{}",
        more.stderr
    );
    // With the free one out as well, a run that stopped has nobody, and is not sent to the paused one.
    let stopped = e.run(&[], "emit synthetic quota failure while fixing the parser");
    let stopped: Value = serde_json::from_str(&stopped.stdout).unwrap();
    assert_eq!(stopped["status"], "error", "{stopped}");
    assert_eq!(stopped["provider"], "mock", "{stopped}");
    assert!(e
        .agents()
        .iter()
        .all(|a| { a["provider"] != "mock-alt" || a["id"].as_str() == Some(old.as_str()) }));

    e.pause("");
    assert_eq!(
        e.provider(&["--provider", alt, "--kind", "easy"]),
        "mock-alt"
    );
}

/// The watch runs in the service itself, not only when a test calls its inside. On 2027-01-02 it held its
/// own guard against itself and never made one pass.
#[test]
fn the_service_follows_an_outage_by_itself() {
    let e = Env::start();
    assert_eq!(e.get("/providers/watch")["outages"], serde_json::json!([]));
    e.run(&[], "emit synthetic quota failure while fixing the parser");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let v = e.get("/providers/watch");
        if v["outages"].as_array().is_some_and(|o| !o.is_empty()) {
            assert!(v.to_string().contains("\"mock\""), "{v}");
            return;
        }
        assert!(std::time::Instant::now() < until, "no outage seen: {v}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A hold somebody set with `lane cooldown set` counts here at once, and ends when it is taken away.
#[test]
fn a_lane_on_hold_gets_no_work() {
    let e = Env::start();
    let dir = e.cfg.path().join("lane-state/_cooldown");
    std::fs::create_dir_all(&dir).unwrap();
    let hold = dir.join("free-lane.json");
    std::fs::write(
        &hold,
        r#"{"until":null,"manual":true,"reason":"set by hand","set_at":"2027-01-02T11:05:22Z"}"#,
    )
    .unwrap();
    assert_eq!(e.provider(&[]), "mock-alt");
    let v = e.get(&format!("/routing?cwd={}", e.cwd()));
    assert!(v.to_string().contains("on hold in lane"), "{v}");
    std::fs::remove_file(&hold).unwrap();
    // The scan of the folder is kept for five seconds.
    std::thread::sleep(std::time::Duration::from_millis(5500));
    assert_eq!(e.provider(&[]), "mock");
}

/// A barred repository never reaches a cloud agent: not by itself and not when one is named, wherever the
/// copy lies.
#[test]
fn a_barred_repository_refuses_a_cloud_agent_named_by_hand() {
    let e = Env::start();
    let dir = e.work.path().join("review/Lucinet");
    std::fs::create_dir_all(&dir).unwrap();
    let cwd = dir.display().to_string();
    for extra in [&["--provider", "mock/e2e-fast-stream"][..], &[][..]] {
        let mut args = vec!["run", "--json", "--cwd", &cwd];
        args.extend(extra);
        args.push("hello");
        let r = e.d.lagent(&args);
        assert_ne!(r.code, 0, "{extra:?}: {}", r.stdout);
    }
    let named = e.d.lagent(&[
        "run",
        "--json",
        "--cwd",
        &cwd,
        "--provider",
        "mock/e2e-fast-stream",
        "hello",
    ]);
    let said = format!("{}{}", named.stdout, named.stderr);
    assert!(said.contains("barred from cloud agents"), "{said}");
    assert!(e.agents().is_empty(), "nothing was started");
}
