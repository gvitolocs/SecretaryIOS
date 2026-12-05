//! `watch` over a real repository and a real `origin`, with a fake decisions API on
//! loopback: what a tick reports, where it says so, and that it says it once.

mod support;

use serde_json::Value;
use session_data_guard::watch::{run, Config, State};
use std::path::{Path, PathBuf};
use support::{FakeApi, Fixture};

/// A leak of the shape that happened: a helper script with the owner's address, a
/// secret reference, a Keep name and an approval id. Built from pieces so that this
/// file — in this public repository — is not itself a hit of the rule it tests.
fn leak() -> String {
    let keep = concat!("KEEP_DEMO_", "PASSWORD");
    let url = format!("{}{}", concat!("secret://", "personal/prod#"), keep);
    let mail = "demo.user@sample-acme.com";
    let apr = concat!("apr_", "0123456789abcdefABCDEF00");
    format!("#!/bin/sh\nOWNER={mail}\nREF={url}\nAPPROVAL={apr}\n")
}

/// Only a secret reference: a hit, but not one of the two escalating rules.
fn reference_only() -> String {
    format!(
        "REF={}{}\n",
        concat!("secret://", "personal/prod#"),
        "SOME_TOKEN"
    )
}

fn config(f: &Fixture, api: Option<&FakeApi>) -> (Config, PathBuf, PathBuf) {
    let state = f.root.path().join("state.json");
    let timeline = f.root.path().join("timeline.jsonl");
    let cfg = Config {
        repo: f.path().to_path_buf(),
        state: state.clone(),
        timeline_file: Some(timeline.clone()),
        decisions_url: api.map(|a| a.url.clone()),
        token_file: None,
        token: Some("a-token-that-is-not-one".into()),
    };
    (cfg, state, timeline)
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn item(path: &Path) -> Value {
    let ls = lines(path);
    assert_eq!(ls.len(), 1, "one timeline line, saw {ls:?}");
    serde_json::from_str(&ls[0]).expect("the timeline entry is JSON")
}

#[test]
fn a_leak_on_the_remote_is_reported_once_and_never_again() {
    let f = Fixture::new();
    f.on_branch("leaky");
    let commit = f.commit("tools/deploy-helper.sh", &leak());
    let (cfg, state, timeline) = config(&f, None);

    assert_eq!(run(&cfg).expect("the first tick runs"), 1);
    assert_eq!(lines(&timeline).len(), 1);
    let s = State::load(&state).expect("the state reads back");
    assert_eq!(
        s.reported.get("refs/heads/leaky"),
        Some(&vec![commit.clone()])
    );
    assert_eq!(s.heads.get("refs/heads/leaky"), Some(&commit));

    // The next tick, with nothing new: silence, and no second line.
    assert_eq!(run(&cfg).expect("the second tick runs"), 0);
    assert_eq!(lines(&timeline).len(), 1, "a report is not repeated");

    // Work on top of it is a new commit, and gets its own report.
    f.commit("tools/second.sh", &reference_only());
    assert_eq!(run(&cfg).expect("the third tick runs"), 1);
    assert_eq!(lines(&timeline).len(), 2);
    let s = State::load(&state).unwrap();
    assert_eq!(
        s.reported["refs/heads/leaky"].len(),
        2,
        "both commits are remembered"
    );
}

#[test]
fn the_timeline_entry_is_quiet_and_names_the_branch_commit_and_rule() {
    let f = Fixture::new();
    f.on_branch("leaky");
    let commit = f.commit("tools/deploy-helper.sh", &leak());
    let (cfg, _, timeline) = config(&f, None);
    assert_eq!(run(&cfg).unwrap(), 1);

    let v = item(&timeline);
    // `meta.via` non-empty is what secretary-server's classify reads as "a machine
    // wrote this", which is the whole mechanism for not pushing to the phone.
    assert_eq!(v["meta"]["via"], "session-data-guard");
    assert_eq!(v["meta"]["kind"], "watch");
    assert_eq!(v["channel"], "other");
    assert_eq!(v["role"], "lucina");
    let text = v["text"].as_str().unwrap();
    assert!(text.contains("leaky"), "{text}");
    assert!(text.contains(&commit[..12]), "{text}");
    assert!(text.contains("keep_secret_name"), "{text}");
    assert!(text.contains("approval_id"), "{text}");
    assert!(v["id"].as_str().is_some_and(|s| s.len() == 26), "{v}");
    // Quiet in the other sense too: no path, no matched text.
    for secret in [
        "DEMO_PASSWORD",
        "personal/prod",
        "demo.user@sample-acme.com",
        "tools/deploy-helper.sh",
    ] {
        assert!(
            !text.contains(secret),
            "the entry quotes {secret:?}: {text}"
        );
    }
}

#[test]
fn a_keep_name_raises_exactly_one_decision_card() {
    let f = Fixture::new();
    let api = FakeApi::start();
    f.on_branch("leaky");
    f.commit("tools/deploy-helper.sh", &leak());
    let (cfg, _, timeline) = config(&f, Some(&api));

    assert_eq!(run(&cfg).unwrap(), 1);
    let bodies = api.bodies();
    assert_eq!(bodies.len(), 1, "one card, not one per line");
    let body: Value = serde_json::from_str(&bodies[0]).expect("the card is JSON");
    assert_eq!(body["topic"], "session-data-guard");
    assert!(body["question"].as_str().unwrap().contains("leaky"));
    assert_eq!(body["impact"], "high");
    assert_eq!(body["reversible"], false);
    for secret in ["DEMO_PASSWORD", "personal/prod", "0123456789abcdefABCDEF00"] {
        assert!(!bodies[0].contains(secret), "the card quotes {secret:?}");
    }

    // A second tick says nothing again, card included.
    assert_eq!(run(&cfg).unwrap(), 0);
    assert_eq!(api.bodies().len(), 1);
    assert_eq!(lines(&timeline).len(), 1);
}

#[test]
fn a_rule_that_does_not_escalate_sends_no_card() {
    let f = Fixture::new();
    let api = FakeApi::start();
    f.on_branch("ref-only");
    f.commit("tools/note.sh", &reference_only());
    let (cfg, _, timeline) = config(&f, Some(&api));

    assert_eq!(run(&cfg).unwrap(), 1, "the reference is still a hit");
    assert_eq!(api.bodies().len(), 0, "secret_ref tells, it does not ask");
    assert!(item(&timeline)["text"]
        .as_str()
        .unwrap()
        .contains("secret_ref"));
}

#[test]
fn a_branch_that_is_not_leaked_is_not_reported() {
    let f = Fixture::new();
    f.on_branch("tidy");
    f.commit(
        "crates/session-data-guard/src/lib2.rs",
        "pub fn helper() -> u8 { 7 }\n",
    );
    let (cfg, _, timeline) = config(&f, None);

    assert_eq!(run(&cfg).unwrap(), 0);
    assert!(lines(&timeline).is_empty());
    let s = State::load(&f.root.path().join("state.json")).unwrap();
    assert_eq!(
        s.heads.get("refs/heads/tidy").map(String::as_str),
        Some(f.head().as_str())
    );
}

#[test]
fn a_deleted_branch_leaves_the_state() {
    let f = Fixture::new();
    f.on_branch("leaky");
    let commit = f.commit("tools/deploy-helper.sh", &leak());
    let (cfg, state, _) = config(&f, None);
    assert_eq!(run(&cfg).unwrap(), 1);
    assert!(State::load(&state)
        .unwrap()
        .heads
        .contains_key("refs/heads/leaky"));

    f.delete_branch("leaky");
    assert_eq!(run(&cfg).unwrap(), 0, "nothing new to say");
    let s = State::load(&state).unwrap();
    assert!(
        !s.heads.contains_key("refs/heads/leaky"),
        "the pruned ref is gone: {:?}",
        s.heads
    );
    assert!(!s.reported.contains_key("refs/heads/leaky"));
    // And a branch that comes back under the same name is scanned again: the record
    // of it went with the ref, and the leak is on GitHub once more.
    f.push_back("refs/heads/leaky", &commit);
    assert_eq!(
        run(&cfg).unwrap(),
        1,
        "the same commit is a new finding on a new branch"
    );
}

#[test]
fn a_state_file_written_by_another_format_is_refused_not_ignored() {
    let f = Fixture::new();
    let (cfg, state, _) = config(&f, None);
    std::fs::write(&state, br#"{"version":99,"heads":{},"reported":{}}"#).unwrap();
    let err = run(&cfg).expect_err("a foreign state file stops the tick");
    assert!(err.to_string().contains("version"), "{err}");
    // The error is a code 2 from the binary, not a pass.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_session-data-guard"))
        .args(["watch", "--repo"])
        .arg(f.path())
        .arg("--state")
        .arg(&state)
        .env(
            "SESSION_DATA_GUARD_TIMELINE_FILE",
            f.root.path().join("timeline.jsonl"),
        )
        .output()
        .expect("the binary runs");
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_commit_reachable_from_two_refs_is_reported_once() {
    let f = Fixture::new();
    f.on_branch("leaky");
    f.commit("tools/deploy-helper.sh", &leak());
    support::git(f.path(), &["tag", "v0.9-leak"]);
    support::git(f.path(), &["push", "origin", "v0.9-leak"]);
    let (cfg, state, timeline) = config(&f, None);

    assert_eq!(
        run(&cfg).unwrap(),
        1,
        "the branch and the tag hold the same commit"
    );
    assert_eq!(lines(&timeline).len(), 1);
    let s = State::load(&state).unwrap();
    assert!(
        s.reported.contains_key("refs/heads/leaky"),
        "{:?}",
        s.reported
    );
    assert!(
        !s.reported.contains_key("refs/tags/v0.9-leak"),
        "no second report: {:?}",
        s.reported
    );
}

#[test]
fn a_commit_only_on_a_tag_is_reported_under_the_tag() {
    let f = Fixture::new();
    f.commit_local("tools/deploy-helper.sh", &leak());
    support::git(f.path(), &["tag", "v1-leak"]);
    support::git(f.path(), &["push", "origin", "v1-leak"]);
    let (cfg, state, timeline) = config(&f, None);

    assert_eq!(run(&cfg).unwrap(), 1);
    let text = item(&timeline)["text"].as_str().unwrap().to_owned();
    assert!(text.contains("v1-leak"), "the tag names itself: {text}");
    assert!(State::load(&state)
        .unwrap()
        .reported
        .contains_key("refs/tags/v1-leak"));
}

#[test]
fn the_state_file_survives_a_rerun_and_keeps_its_version() {
    let f = Fixture::new();
    let (cfg, state, _) = config(&f, None);
    assert_eq!(run(&cfg).unwrap(), 0);
    let raw: Value = serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    assert_eq!(raw["version"], Value::from(State::VERSION));
    assert!(PathBuf::from(&state).exists());
    assert_eq!(run(&cfg).unwrap(), 0);
}
