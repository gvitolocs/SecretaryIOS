//! Installs on a leased device through the manager: a fake executor stands in for the Mac
//! (`ios-install executor`), fake `deploy-guard` and `lucina-rs decide` record what they
//! were asked. Main installs take only origin/main's tip and are recorded; test builds need
//! the caller's lease and the owner's own approval; grants follow the lease.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use lucina_agentd::devices::{
    Config as DevConfig, DevError, DeviceSpec, GrantDone, GrantRequest, InstallRequest,
};
use lucina_agentd::lane::LaneConfig;
use lucina_agentd::manager::{LeaseRequest, Manager, Options, ReleaseRequest};
use lucina_agentd::store::Store;

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn commit(dir: &Path, file: &str, msg: &str) -> String {
    std::fs::write(dir.join(file), msg).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// The same helper the unit tests use, compiled from one file rather than copied.
#[path = "../src/testutil.rs"]
mod testutil;

fn script(path: &Path, body: &str) {
    testutil::write_exec(path, &format!("#!/bin/sh\n{body}\n"));
}

fn lease(m: &Manager, holder: &str) {
    m.lease_device(
        "iphone",
        LeaseRequest {
            holder: holder.into(),
            purpose: Some("owner test".into()),
            minutes: Some(30),
            workspace_id: None,
        },
    )
    .unwrap();
}

fn release(m: &Manager, holder: &str) {
    m.release_device(
        "iphone",
        ReleaseRequest {
            holder: holder.into(),
            force: false,
            reason: None,
        },
    )
    .unwrap();
}

fn install(holder: &str) -> InstallRequest {
    InstallRequest {
        holder: holder.into(),
        ..InstallRequest::default()
    }
}

fn refused(r: Result<serde_json::Value, DevError>, expect: &str) {
    match r {
        Err(DevError::Refused(why)) => {
            assert!(why.join("; ").contains(expect), "{why:?} lacks {expect:?}")
        }
        other => panic!("expected a refusal with {expect:?}, got {other:?}"),
    }
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

#[tokio::test]
async fn installs_follow_main_the_lease_and_the_owners_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let origin = root.join("origin.git");
    let repo = root.join("SecretaryIOS");
    Command::new("git")
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&origin)
        .status()
        .unwrap();
    Command::new("git")
        .args(["clone", "-q"])
        .arg(&origin)
        .arg(&repo)
        .status()
        .unwrap();
    git(&repo, &["config", "user.email", "t@t"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["checkout", "-q", "-b", "main"]);
    let a = commit(&repo, "a", "first");
    git(&repo, &["push", "-q", "origin", "main"]);

    // Fakes: the executor prints its result, deploy-guard and decide log what they were asked.
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let calls = root.join("calls");
    script(
        &bin.join("executor"),
        &format!(
            "echo \"$@\" >> {0}/executor\nif [ -f {0}/fail ]; then echo 'IOS_INSTALL_RESULT {{\"ok\":false,\"error\":\"devicectl failed\"}}'; exit 3; fi\necho 'IOS_INSTALL_RESULT {{\"ok\":true,\"appex\":\"SecretaryPhotoUpload.appex,SecretaryWidgets.appex\"}}'",
            root.display()
        ),
    );
    script(
        &bin.join("deploy-guard"),
        &format!("echo \"$@\" >> {}\nexit 0", calls.display()),
    );
    let decisions = root.join("decisions");
    std::fs::create_dir_all(&decisions).unwrap();
    script(
        &bin.join("lucina-rs"),
        &format!(
            "cat {}/$3.json || {{ echo 'Error: no such decision' >&2; exit 1; }}",
            decisions.display()
        ),
    );
    // deploy-guard's record of what the phone runs: `a` is live, so a main install of `a` or of
    // anything merged on top of it may go ahead.
    let guard = root.join("guard");
    std::fs::create_dir_all(&guard).unwrap();
    std::fs::write(
        guard.join("ios.commit"),
        format!("runtime ios\ncommit {a}\n"),
    )
    .unwrap();

    let options = Options {
        devices: DevConfig {
            dir: root.join("state/devices"),
            devices: vec![DeviceSpec {
                name: "iphone".into(),
                label: "iPhone".into(),
                hosts: vec!["local".into()],
                executor: bin.join("executor").display().to_string(),
                repo: repo.clone(),
                runtime: "ios".into(),
                apps: Vec::new(),
            }],
            deploy_guard: bin.join("deploy-guard").display().to_string(),
            decide: bin.join("lucina-rs").display().to_string(),
            deploy_guard_ledger: guard,
            install_timeout: Duration::from_secs(60),
        },
        ..Options::default()
    };
    let m = Manager::open_with(
        Store::open(&root.join("state")).unwrap(),
        Vec::new(),
        LaneConfig::default(),
        options,
    )
    .unwrap();
    let d = m.devices();

    // A main install of the tip: checked and recorded by deploy-guard, its own lease given back.
    let v = d.install(&m, "iphone", &install("local_s1")).await.unwrap();
    assert_eq!(v["commit"], a.as_str());
    assert_eq!(v["appex"][0], "SecretaryPhotoUpload.appex");
    let log = std::fs::read_to_string(&calls).unwrap();
    assert!(log.contains("check --runtime ios --no-lock-check"), "{log}");
    assert!(
        log.contains(&format!("record --runtime ios --commit {a}")),
        "{log}"
    );
    assert!(
        m.pipeline().lease("iphone").is_none(),
        "the install's own lease is released"
    );
    assert_eq!(d.installed("iphone").unwrap().kind.as_str(), "main");

    // Someone else's lease refuses it; an older main commit is refused too.
    lease(&m, "local_s2");
    refused(
        d.install(&m, "iphone", &install("local_s1")).await,
        "leased to local_s2",
    );
    let b = commit(&repo, "b", "second");
    git(&repo, &["push", "-q", "origin", "main"]);
    let old = InstallRequest {
        commit: Some(a.clone()),
        ..install("local_s2")
    };
    refused(d.install(&m, "iphone", &old).await, "not origin/main's tip");

    // A test build of a branch: lease + the owner's own go naming the commit.
    git(&repo, &["checkout", "-q", "-b", "ig-gallery-paging"]);
    let c = commit(&repo, "c", "branch work");
    git(&repo, &["push", "-q", "origin", "ig-gallery-paging"]);
    let test = |approval: Option<&str>| InstallRequest {
        test: true,
        commit: Some(c.clone()),
        approval: approval.map(String::from),
        ..install("local_s2")
    };
    refused(
        d.install(&m, "iphone", &test(None)).await,
        "needs --approval",
    );
    let decision = |id: &str, by: &str, q: &str| {
        let j = serde_json::json!({"status": "decided", "decision": "go", "decided_by": by, "decided_at": now_iso(), "question": q});
        std::fs::write(decisions.join(format!("{id}.json")), j.to_string()).unwrap();
    };
    decision(
        "dc-00000000000a",
        "lucina",
        &format!("Install {}?", &c[..8]),
    );
    refused(
        d.install(&m, "iphone", &test(Some("dc-00000000000a")))
            .await,
        "decided by lucina",
    );
    decision("dc-00000000000b", "owner", "Install the branch?");
    refused(
        d.install(&m, "iphone", &test(Some("dc-00000000000b")))
            .await,
        "does not name",
    );
    decision(
        "dc-00000000000c",
        "owner",
        &format!("Install test build {} on the iPhone?", &c[..8]),
    );
    let records_before = std::fs::read_to_string(&calls)
        .unwrap()
        .matches("record")
        .count();
    let v = d
        .install(&m, "iphone", &test(Some("dc-00000000000c")))
        .await
        .unwrap();
    assert_eq!(v["kind"], "test");
    assert_eq!(
        std::fs::read_to_string(&calls)
            .unwrap()
            .matches("record")
            .count(),
        records_before,
        "a test build never reaches the ledger"
    );
    assert_eq!(
        d.installed("iphone").unwrap().approval.as_deref(),
        Some("dc-00000000000c")
    );
    assert!(
        m.pipeline().lease("iphone").is_some(),
        "the caller's own lease stays"
    );
    // Not the lease holder: refused even with the approval.
    let other = InstallRequest {
        holder: "local_s1".into(),
        ..test(Some("dc-00000000000c"))
    };
    refused(d.install(&m, "iphone", &other).await, "leased to local_s2");

    // A test-run grant follows the lease and is used once.
    let g = d
        .grant(
            &m,
            "iphone",
            &GrantRequest {
                holder: "local_s2".into(),
                commit: b.clone(),
                ..GrantRequest::default()
            },
        )
        .await
        .unwrap();
    let id = g["grant"]["id"].as_str().unwrap().to_string();
    assert_eq!(g["requireCleanTip"], true);
    d.grant_check(&m, "iphone", &id).unwrap();
    release(&m, "local_s2");
    assert!(
        matches!(d.grant_check(&m, "iphone", &id), Err(DevError::Refused(w)) if w[0].contains("no longer holds"))
    );
    lease(&m, "local_s2");
    d.grant_done(
        "iphone",
        &id,
        &GrantDone {
            exit: 0,
            command: "xcodebuild test".into(),
            ..GrantDone::default()
        },
    )
    .unwrap();
    assert!(d.grant_check(&m, "iphone", &id).is_err(), "used once");
    assert_eq!(d.installed("iphone").unwrap().kind.as_str(), "test-run");

    // An executor failure is reported and nothing is recorded.
    release(&m, "local_s2");
    std::fs::write(root.join("fail"), "").unwrap();
    refused(
        d.install(&m, "iphone", &install("local_s1")).await,
        "devicectl failed",
    );
    assert_eq!(d.installed("iphone").unwrap().kind.as_str(), "test-run");
    assert!(
        m.pipeline().lease("iphone").is_none(),
        "the failed install's lease is released"
    );
    let hist = d.history_tail("iphone", 50).unwrap();
    assert!(hist["history"].as_array().unwrap().len() >= 4);
}

/// A repository of its own, cloned so it has an `origin` with a `main`.
fn clone_repo(root: &Path, name: &str) -> std::path::PathBuf {
    let origin = root.join(format!("{name}.git"));
    let repo = root.join(name);
    Command::new("git")
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&origin)
        .status()
        .unwrap();
    Command::new("git")
        .args(["clone", "-q"])
        .arg(&origin)
        .arg(&repo)
        .status()
        .unwrap();
    git(&repo, &["config", "user.email", "t@t"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["checkout", "-q", "-b", "main"]);
    repo
}

/// A refusal of any kind carrying `expect`.
fn denied(r: Result<serde_json::Value, DevError>, expect: &str) {
    let msg = match r {
        Err(DevError::Refused(why)) => why.join("; "),
        Err(other) => other.to_string(),
        Ok(v) => panic!("expected a refusal with {expect:?}, got {v}"),
    };
    assert!(msg.contains(expect), "{msg} lacks {expect:?}");
}

/// The device's second app: CardRailsIOS. Test builds and test runs only, from its own
/// repository, never through deploy-guard and never as the build the phone runs.
#[tokio::test]
async fn a_listed_second_app_installs_tests_from_its_own_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let secretary = clone_repo(root, "SecretaryIOS");
    let cardrails = clone_repo(root, "CardRailsIOS");
    let main = commit(&secretary, "a", "secretary main");
    git(&secretary, &["push", "-q", "origin", "main"]);
    git(&secretary, &["checkout", "-q", "-b", "ig-gallery-paging"]);
    let sec_branch = commit(&secretary, "b", "secretary branch work");
    git(&secretary, &["push", "-q", "origin", "ig-gallery-paging"]);
    let cr_tip = commit(&cardrails, "k", "card rails main");
    git(&cardrails, &["push", "-q", "origin", "main"]);
    git(&cardrails, &["checkout", "-q", "-b", "cards-export"]);
    let cr_branch = commit(&cardrails, "l", "card rails work");
    git(&cardrails, &["push", "-q", "origin", "cards-export"]);

    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let calls = root.join("calls");
    std::fs::create_dir_all(&calls).unwrap();
    let exec_log = calls.join("executor");
    let guard_log = calls.join("deploy-guard");
    let decide_log = calls.join("decide");
    let log_args = |f: &std::path::Path| format!("echo \"$@\" >> {}", f.display());
    script(
        &bin.join("executor"),
        &format!(
            "{}\necho 'IOS_INSTALL_RESULT {{\"ok\":true,\"appex\":\"CardRails.appex\"}}'",
            log_args(&exec_log)
        ),
    );
    script(
        &bin.join("deploy-guard"),
        &format!("{}\nexit 0", log_args(&guard_log)),
    );
    let decisions = root.join("decisions");
    std::fs::create_dir_all(&decisions).unwrap();
    script(
        &bin.join("lucina-rs"),
        &format!(
            "{}\ncat {}/$3.json || {{ echo 'Error: no such decision' >&2; exit 1; }}",
            log_args(&decide_log),
            decisions.display()
        ),
    );
    // The phone runs `main`: the only main install this test asks for is that tip.
    let guard = root.join("guard");
    std::fs::create_dir_all(&guard).unwrap();
    std::fs::write(
        guard.join("ios.commit"),
        format!("runtime ios\ncommit {main}\n"),
    )
    .unwrap();

    let options = Options {
        devices: DevConfig {
            dir: root.join("state/devices"),
            devices: vec![DeviceSpec {
                name: "iphone".into(),
                label: "iPhone".into(),
                hosts: vec!["local".into()],
                executor: bin.join("executor").display().to_string(),
                repo: secretary.clone(),
                runtime: "ios".into(),
                apps: vec![lucina_agentd::devices::AppSpec {
                    name: "CardRailsIOS".into(),
                    label: "Card Rails".into(),
                    repo: cardrails.clone(),
                }],
            }],
            deploy_guard: bin.join("deploy-guard").display().to_string(),
            decide: bin.join("lucina-rs").display().to_string(),
            deploy_guard_ledger: guard.clone(),
            install_timeout: Duration::from_secs(60),
        },
        ..Options::default()
    };
    let m = Manager::open_with(
        Store::open(&root.join("state")).unwrap(),
        Vec::new(),
        LaneConfig::default(),
        options,
    )
    .unwrap();
    let d = m.devices();
    let read = |f: &Path| std::fs::read_to_string(f).unwrap_or_default();

    // The owner's go, each naming one app and one commit, for the same session.
    let decision = |id: &str, q: String| {
        let j = serde_json::json!({"status": "decided", "decision": "go", "decided_by": "owner", "decided_at": now_iso(), "question": q});
        std::fs::write(decisions.join(format!("{id}.json")), j.to_string()).unwrap();
    };
    decision(
        "dc-000000000001",
        format!(
            "Run the CardRailsIOS tests of {} as local_s1?",
            &cr_branch[..8]
        ),
    );
    decision(
        "dc-000000000002",
        format!(
            "Install the SecretaryIOS test build {} as local_s1?",
            &sec_branch[..8]
        ),
    );
    decision(
        "dc-000000000003",
        format!(
            "Run the CardRailsIOS tests of {} as local_s1?",
            &cr_tip[..8]
        ),
    );

    // A main install of the device's own app: no --app for the executor, deploy-guard asked.
    let v = d.install(&m, "iphone", &install("local_s1")).await.unwrap();
    assert_eq!(v["commit"], main.as_str());
    assert!(!read(&exec_log).contains("--app"), "{}", read(&exec_log));
    assert!(read(&guard_log).contains("check --runtime ios"));
    assert_eq!(d.installed("iphone").unwrap().kind.as_str(), "main");

    lease(&m, "local_s1");
    // A CardRailsIOS test build: its own checkout, the executor told which app, and the
    // deploy ledger left alone.
    let guards = read(&guard_log);
    let cr_test = InstallRequest {
        app: Some("CardRailsIOS".into()),
        test: true,
        commit: Some(cr_branch.clone()),
        approval: Some("dc-000000000001".into()),
        ..install("local_s1")
    };
    let v = d.install(&m, "iphone", &cr_test).await.unwrap();
    assert_eq!(v["kind"], "test");
    assert_eq!(v["commit"], cr_branch.as_str());
    let called = read(&exec_log);
    let last = called.lines().last().unwrap_or_default();
    assert!(last.contains("--app CardRailsIOS"), "{last}");
    assert_eq!(
        read(&guard_log),
        guards,
        "deploy-guard is never asked for another app"
    );
    assert!(
        root.join("state/devices/iphone-CardRailsIOS-ledger")
            .exists(),
        "the app gets its own checkout"
    );
    assert_eq!(
        d.installed("iphone").unwrap().commit,
        main,
        "the phone still runs the secretary build"
    );
    let hist = d.history_tail("iphone", 50).unwrap();
    assert_eq!(hist["apps"]["CardRailsIOS"]["commit"], cr_branch.as_str());
    assert_eq!(
        hist["history"].as_array().unwrap().last().unwrap()["app"],
        "CardRailsIOS"
    );

    // A CardRailsIOS test run, and its report: history for that app only.
    let g = d
        .grant(
            &m,
            "iphone",
            &GrantRequest {
                holder: "local_s1".into(),
                app: Some("CardRailsIOS".into()),
                commit: cr_tip.clone(),
                approval: Some("dc-000000000003".into()),
                ..GrantRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(g["grant"]["app"], "CardRailsIOS");
    assert_eq!(
        g["requireCleanTip"], false,
        "a card rails run is always approved"
    );
    let id = g["grant"]["id"].as_str().unwrap().to_string();
    d.grant_done(
        "iphone",
        &id,
        &GrantDone {
            exit: 0,
            command: "xcodebuild test -only-testing:CardRailsTests".into(),
            ..GrantDone::default()
        },
    )
    .unwrap();
    assert_eq!(
        d.installed("iphone").unwrap().kind.as_str(),
        "main",
        "a test run of another app does not replace what the phone runs"
    );
    let hist = d.history_tail("iphone", 50).unwrap();
    assert_eq!(hist["apps"]["CardRailsIOS"]["kind"], "test-run");
    assert_eq!(
        hist["history"].as_array().unwrap().last().unwrap()["event"],
        "test-run"
    );

    // One app's go is not the other's, both ways round.
    denied(
        d.install(
            &m,
            "iphone",
            &InstallRequest {
                test: true,
                commit: Some(sec_branch.clone()),
                approval: Some("dc-000000000001".into()),
                ..install("local_s1")
            },
        )
        .await,
        "names CardRailsIOS, not SecretaryIOS",
    );
    denied(
        d.install(
            &m,
            "iphone",
            &InstallRequest {
                app: Some("CardRailsIOS".into()),
                test: true,
                commit: Some(cr_branch.clone()),
                approval: Some("dc-000000000002".into()),
                ..install("local_s1")
            },
        )
        .await,
        "does not name CardRailsIOS",
    );
    // A commit of the other app's repository is unknown here, both ways round.
    denied(
        d.install(
            &m,
            "iphone",
            &InstallRequest {
                app: Some("CardRailsIOS".into()),
                test: true,
                commit: Some(sec_branch.clone()),
                approval: Some("dc-000000000001".into()),
                ..install("local_s1")
            },
        )
        .await,
        "unknown revision",
    );
    denied(
        d.install(
            &m,
            "iphone",
            &InstallRequest {
                test: true,
                commit: Some(cr_branch.clone()),
                approval: Some("dc-000000000002".into()),
                ..install("local_s1")
            },
        )
        .await,
        "unknown revision",
    );

    // A main install of the second app never even reaches the executor.
    denied(
        d.install(
            &m,
            "iphone",
            &InstallRequest {
                app: Some("CardRailsIOS".into()),
                ..install("local_s1")
            },
        )
        .await,
        "a main install is SecretaryIOS",
    );

    // An app the device does not list: refused, and nothing is asked of the Mac or of Lucina.
    let (exec, guards, decided) = (read(&exec_log), read(&guard_log), read(&decide_log));
    denied(
        d.install(
            &m,
            "iphone",
            &InstallRequest {
                app: Some("cardrailsios".into()),
                test: true,
                commit: Some(cr_branch.clone()),
                approval: Some("dc-000000000001".into()),
                ..install("local_s1")
            },
        )
        .await,
        "cardrailsios is not an app iphone takes",
    );
    denied(
        d.grant(
            &m,
            "iphone",
            &GrantRequest {
                holder: "local_s1".into(),
                app: Some("WristWatchIOS".into()),
                commit: cr_branch.clone(),
                approval: Some("dc-000000000001".into()),
                ..GrantRequest::default()
            },
        )
        .await,
        "WristWatchIOS is not an app iphone takes",
    );
    assert_eq!(read(&exec_log), exec, "no executor call");
    assert_eq!(read(&guard_log), guards, "no deploy-guard call");
    assert_eq!(read(&decide_log), decided, "no decision call");
}

/// A `state.json` written before the device knew a second app still loads: what it installed is
/// the device's own app, and its grant too.
#[tokio::test]
async fn an_old_state_file_loads_as_the_devices_own_app() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join("state/devices");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("state.json"),
        r#"{"iphone":{"installed":{"kind":"test","commit":"fd3a9fec00000000000000000000000000000000","holder":"local_s9","workspaceId":null,"at":"2026-11-01T12:00:00Z","approval":"dc-000000000009","appex":[],"note":"before the second app"},"grants":[{"id":"gr_old","device":"iphone","holder":"local_s9","workspaceId":null,"kind":"test-run","commit":"3ab79969d49c198d227b55242a5cc218843232a9","createdAtMs":0,"expiresAtMs":4070900000000,"state":"issued","approval":null,"dryRun":true}]}}"#,
    )
    .unwrap();
    let options = Options {
        devices: DevConfig {
            dir,
            devices: vec![DeviceSpec {
                name: "iphone".into(),
                label: "iPhone".into(),
                hosts: vec!["local".into()],
                executor: "ios-install".into(),
                repo: root.join("SecretaryIOS"),
                runtime: "ios".into(),
                apps: vec![lucina_agentd::devices::AppSpec {
                    name: "CardRailsIOS".into(),
                    label: "Card Rails".into(),
                    repo: root.join("CardRailsIOS"),
                }],
            }],
            deploy_guard: "deploy-guard".into(),
            decide: "lucina-rs".into(),
            deploy_guard_ledger: root.join("guard"),
            install_timeout: Duration::from_secs(60),
        },
        ..Options::default()
    };
    let m = Manager::open_with(
        Store::open(&root.join("state")).unwrap(),
        Vec::new(),
        LaneConfig::default(),
        options,
    )
    .unwrap();
    let d = m.devices();
    assert_eq!(d.installed("iphone").unwrap().kind.as_str(), "test");
    let g = d.grant_check(&m, "iphone", "gr_old").unwrap();
    assert_eq!(g["grant"]["app"], "SecretaryIOS");
    let hist = d.history_tail("iphone", 20).unwrap();
    assert_eq!(
        hist["apps"],
        serde_json::json!({}),
        "no other app has been installed yet"
    );
}

/// A main install is judged against deploy-guard's record of what the phone runs. No record is not
/// "nothing is live, so anything goes": the daemon cannot say, and does not install on a guess. A
/// record the tip does not contain is a rollback, refused as what it is (P1-8).
#[tokio::test]
async fn a_main_install_needs_deploy_guards_record_of_the_live_build() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let secretary = clone_repo(root, "SecretaryIOS");
    commit(&secretary, "a", "secretary main");
    git(&secretary, &["push", "-q", "origin", "main"]);

    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    script(
        &bin.join("executor"),
        "echo 'IOS_INSTALL_RESULT {\"ok\":true,\"appex\":\"Secretary.appex\"}'",
    );
    script(&bin.join("deploy-guard"), "exit 0");
    let guard = root.join("guard");
    std::fs::create_dir_all(&guard).unwrap();
    let options = Options {
        devices: DevConfig {
            dir: root.join("state/devices"),
            devices: vec![DeviceSpec {
                name: "iphone".into(),
                label: "iPhone".into(),
                hosts: vec!["local".into()],
                executor: bin.join("executor").display().to_string(),
                repo: secretary.clone(),
                runtime: "ios".into(),
                apps: Vec::new(),
            }],
            deploy_guard: bin.join("deploy-guard").display().to_string(),
            decide: "lucina-rs".into(),
            deploy_guard_ledger: guard.clone(),
            install_timeout: Duration::from_secs(60),
        },
        ..Options::default()
    };
    let m = Manager::open_with(
        Store::open(&root.join("state")).unwrap(),
        Vec::new(),
        LaneConfig::default(),
        options,
    )
    .unwrap();
    let d = m.devices();
    let ask = || install("local_s1");

    // Nothing recorded: the refusal names the file it could not read, and no lease was taken.
    denied(
        d.install(&m, "iphone", &ask()).await,
        "ios.commit cannot be read",
    );
    assert!(d.installed("iphone").is_none(), "nothing was installed");
    assert!(
        m.pipeline().lease("iphone").is_none(),
        "a refusal before the lease leaves none"
    );

    // A record the checkout cannot resolve is said too, not passed over as "nothing is live".
    std::fs::write(
        guard.join("ios.commit"),
        "commit 0000000000000000000000000000000000000000\n",
    )
    .unwrap();
    denied(d.install(&m, "iphone", &ask()).await, "cannot resolve it");
    // A record that names no commit at all says so.
    std::fs::write(guard.join("ios.commit"), "runtime ios\n").unwrap();
    denied(
        d.install(&m, "iphone", &ask()).await,
        "names no live commit",
    );

    // What the phone runs, in a build main does not contain: the tip would roll the device back.
    git(&secretary, &["checkout", "-q", "-b", "phone-build"]);
    let live = commit(&secretary, "b", "what the phone runs");
    git(&secretary, &["checkout", "-q", "main"]);
    std::fs::write(
        guard.join("ios.commit"),
        format!("runtime ios\ncommit {live}\n"),
    )
    .unwrap();
    denied(
        d.install(&m, "iphone", &ask()).await,
        "does not contain the live build",
    );
    // A test build is judged without the record: it goes beside what the phone runs, never over it.
    // The very same commit is what a main install was just refused for.
    lease(&m, "local_s2");
    let test = InstallRequest {
        test: true,
        commit: Some(live.clone()),
        ..install("local_s2")
    };
    denied(d.install(&m, "iphone", &test).await, "needs --approval");
    release(&m, "local_s2");

    // The same commit on main: the very next request goes, and gives its own lease back.
    git(&secretary, &["merge", "-q", "phone-build"]);
    git(&secretary, &["push", "-q", "origin", "main"]);
    let v = d.install(&m, "iphone", &ask()).await.unwrap();
    assert_eq!(v["commit"], live.as_str());
    assert!(v.get("leaseStillHeld").is_none(), "{v}");
    assert_eq!(d.installed("iphone").unwrap().kind.as_str(), "main");
    assert!(
        m.pipeline().lease("iphone").is_none(),
        "the install's own lease is given back"
    );
    // The record is what the last main install said: a rollback after this one is refused again by
    // the same read, so an unrecorded install is the only thing that can hide the live build.
    assert_eq!(
        std::fs::read_to_string(guard.join("ios.commit")).unwrap(),
        format!("runtime ios\ncommit {live}\n")
    );
}
