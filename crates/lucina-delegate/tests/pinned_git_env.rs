//! Finding 8, proven as finding 12 requires: every `git` command of a pinned clone starts
//! from an **emptied environment plus a fixed minimal set**, so nothing the owner's process
//! carries reaches the clone.
//!
//! The oracle has to mutate the *process* environment, and that cannot safely share the
//! multi-threaded `#[cfg(test)]` unit-test process with the sibling tests that also spawn
//! `git` (they read the same process env between their own `env_clear` calls). So it lives in
//! its own integration binary, which owns the process environment for the duration of the one
//! test below.
//!
//! A release build has no reachable `file://` clone path, so `prepare_pinned_local` (and this
//! oracle) exists only under `debug_assertions` — exactly the seam decision TC-C043 keeps. And a
//! debug build has no *standing* one: the test opens it with `LUCINA_ALLOW_LOCAL_PIN=1` and asserts
//! the refusal first, while the name is unset (finding 11).
#![cfg(all(target_os = "linux", debug_assertions))]

use std::path::Path;
use std::process::Command;

use lucina_delegate::config::DelegateConfig;
use lucina_delegate::sandbox::{prepare_pinned_local, CloneBudget};

/// Runs `git` for test *setup*, before the environment is poisoned, so plain inheritance is
/// fine here and the source repository is built the way any developer would build it.
fn git(args: &[&str], cwd: &Path) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git on PATH");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The poisoned names, removed again whether the assertions pass or panic.
const POISON: [&str; 4] = [
    "GIT_DIR",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG_GLOBAL",
    "GIT_TRACE2_EVENT",
];

#[tokio::test]
async fn a_pinned_clone_never_inherits_the_process_git_environment() {
    let t = tempfile::tempdir().unwrap();
    let projects = t.path().join("Projects");
    let src = projects.join("demo");
    std::fs::create_dir_all(&src).unwrap();
    git(&["init", "-q", "-b", "main"], &src);
    git(
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "one",
        ],
        &src,
    );
    let sha = git(&["rev-parse", "HEAD"], &src);
    let root = t.path().join("sandboxes");
    std::fs::create_dir_all(&root).unwrap();

    // Poison the environment a leaked variable would ride in on:
    //  * `GIT_DIR` and `GIT_ALTERNATE_OBJECT_DIRECTORIES` point at paths that are not a repo
    //    or an object store — either one, if git saw it, breaks the clone steps;
    //  * `GIT_CONFIG_GLOBAL` stands in for the owner's real global config reaching `git`;
    //  * `GIT_TRACE2_EVENT` is a sink that leaves a file wherever git runs with it set.
    let bogus = t.path().join("not-a-repo.git");
    let poison_cfg = t.path().join("poison-gitconfig");
    std::fs::write(&poison_cfg, "[include]\npath = /nonexistent/leakme\n").unwrap();
    let trace = t.path().join("trace.json");
    std::env::set_var("GIT_DIR", &bogus);
    std::env::set_var("GIT_ALTERNATE_OBJECT_DIRECTORIES", &bogus);
    std::env::set_var("GIT_CONFIG_GLOBAL", &poison_cfg);
    std::env::set_var("GIT_TRACE2_EVENT", &trace);

    let cfg = DelegateConfig {
        sandbox_root: root.clone(),
        allowed_repo_roots: vec![projects.clone()],
        ..DelegateConfig::default()
    };
    let url = format!("file://{}", src.display());
    // Finding 11: first, before the gate is opened, the seam is **closed** — a debug build has no
    // standing `file://` entry point, so this call is refused and refuses without reading or
    // creating anything. It is refused even with a hostile environment in place, because the gate is
    // checked ahead of every `git` step.
    std::env::remove_var("LUCINA_ALLOW_LOCAL_PIN");
    let closed = prepare_pinned_local(&cfg, "cafe0040", &url, &sha, CloneBudget::default()).await;
    let e = closed.expect_err("a debug build may not copy a local repository unasked");
    assert!(
        e.contains("LUCINA_ALLOW_LOCAL_PIN"),
        "the refusal names the gate: {e}"
    );
    assert!(
        !root.join("cafe0040").exists(),
        "the refusal still built a tree: {e}"
    );
    // This binary owns its process environment, so it opens the gate for the oracle below and the
    // clone proceeds.
    std::env::set_var("LUCINA_ALLOW_LOCAL_PIN", "1");
    let result = prepare_pinned_local(&cfg, "cafe0040", &url, &sha, CloneBudget::default()).await;

    // Clean the process before asserting, so a panic does not leave the poisoned names set.
    for k in POISON {
        std::env::remove_var(k);
    }

    // The clone succeeds and records the right commit: git never saw the bogus GIT_DIR or the
    // broken alternate object store, so the environment really was emptied.
    let ws = result.expect("a poisoned parent environment must not break the hardened clone");
    assert_eq!(
        ws.sha.as_deref(),
        Some(sha.as_str()),
        "wrong commit recorded"
    );
    // And the trace sink was never written: git inherited none of it.
    assert!(
        !trace.exists(),
        "git inherited GIT_TRACE2_EVENT — the pinned clone leaked the process environment"
    );
    assert!(
        root.join("cafe0040").exists(),
        "the completed clone keeps its tree"
    );
}
