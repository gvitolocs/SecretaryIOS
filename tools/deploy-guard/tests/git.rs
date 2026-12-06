//! Today's incident replayed on real git repos: a live build that is not an
//! ancestor of the deploy is refused; the fixed procedure passes. The origin
//! tests use a bare origin and a second clone (another chat) that pushes to it.

use std::path::{Path, PathBuf};
use std::process::Command;

struct Repo {
    dir: PathBuf,
    ledger: PathBuf,
    lock: PathBuf,
}

fn sh(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl Repo {
    fn new(name: &str) -> Repo {
        let root =
            std::env::temp_dir().join(format!("deploy-guard-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        sh(&dir, &["init", "-q", "-b", "main"]);
        sh(&dir, &["config", "user.email", "t@example.test"]);
        sh(&dir, &["config", "user.name", "t"]);
        let r = Repo {
            dir,
            ledger: root.join("ledger"),
            lock: root.join("lock"),
        };
        r.commit("base");
        r
    }

    fn commit(&self, file: &str) -> String {
        std::fs::write(self.dir.join(file), file).unwrap();
        sh(&self.dir, &["add", file]);
        sh(&self.dir, &["commit", "-q", "-m", file]);
        sh(&self.dir, &["rev-parse", "HEAD"])
    }

    fn guard(&self, args: &[&str]) -> (i32, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_deploy-guard"))
            .args(args)
            .args([
                "--repo",
                self.dir.to_str().unwrap(),
                "--lock",
                self.lock.to_str().unwrap(),
            ])
            .env("DEPLOY_GUARD_LEDGER", &self.ledger)
            .env("DEPLOY_GUARD_OPS", "off")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    fn take_lock(&self) {
        std::fs::create_dir_all(&self.lock).unwrap();
    }

    /// A bare `origin` next to the repo with main pushed, and a second clone of it ("other chat").
    fn with_origin(name: &str) -> (Repo, PathBuf) {
        let r = Repo::new(name);
        let root = r.dir.parent().unwrap().to_path_buf();
        let origin = root.join("origin.git");
        let other = root.join("other");
        sh(
            &root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        sh(
            &r.dir,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        sh(&r.dir, &["push", "-q", "-u", "origin", "main"]);
        sh(
            &root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        sh(&other, &["config", "user.email", "o@example.test"]);
        sh(&other, &["config", "user.name", "o"]);
        (r, other)
    }
}

fn commit_in(dir: &Path, file: &str) -> String {
    std::fs::write(dir.join(file), file).unwrap();
    sh(dir, &["add", file]);
    sh(dir, &["commit", "-q", "-m", file]);
    sh(dir, &["rev-parse", "HEAD"])
}

/// An annotated deploy tag with an explicit (old) stamp, so a real `record` tag sorts after it.
fn deploy_tag(dir: &Path, stamp: &str, commit: &str) -> String {
    let tag = format!("deploy/web/{stamp}-{}", &commit[..8]);
    sh(dir, &["tag", "-a", &tag, commit, "-m", "web deployed"]);
    tag
}

#[test]
fn todays_calls_regression_is_refused_and_the_fix_passes() {
    let r = Repo::new("calls");
    r.take_lock();
    // 24 Oct: production = a commit with calls (here a side branch, as if built from the dirty checkout).
    sh(&r.dir, &["checkout", "-q", "-b", "wip/calls"]);
    let calls = r.commit("calls.rs");
    sh(&r.dir, &["checkout", "-q", "main"]);
    let (rc, out) = r.guard(&[
        "record",
        "--runtime",
        "secretary-server",
        "--commit",
        &calls,
        "--bootstrap",
        "--target",
        "wip/calls",
    ]);
    assert_eq!(rc, 0, "{out}");
    // 25 Oct: Lucina Ink merges into a main without calls and deploys it.
    let ink = r.commit("ink.rs");
    let (rc, out) = r.guard(&["check", "--runtime", "secretary-server", "--target", "main"]);
    assert_eq!(rc, 1, "must refuse: {out}");
    assert!(out.contains("not an ancestor"), "{out}");
    // The fix: calls onto main first, then the build from main's tip passes.
    sh(&r.dir, &["merge", "-q", "--no-edit", "wip/calls"]);
    let (rc, out) = r.guard(&["check", "--runtime", "secretary-server", "--target", "main"]);
    assert_eq!(rc, 0, "{out}");
    let (rc, out) = r.guard(&[
        "record",
        "--runtime",
        "secretary-server",
        "--target",
        "main",
    ]);
    assert_eq!(rc, 0, "{out}");
    let _ = ink;
}

#[test]
fn dirty_tree_branch_build_and_missing_lock_are_refused() {
    let r = Repo::new("rules");
    let base = sh(&r.dir, &["rev-parse", "HEAD"]);
    let (rc, out) = r.guard(&[
        "record",
        "--runtime",
        "web",
        "--commit",
        &base,
        "--bootstrap",
    ]);
    assert_eq!(rc, 0, "{out}");
    // No lock.
    let (rc, out) = r.guard(&["check", "--runtime", "web"]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("lucina-merge.lock") || out.contains("not held"),
        "{out}"
    );
    r.take_lock();
    // Uncommitted live work in the checkout.
    std::fs::write(r.dir.join("Desk.tsx"), "x").unwrap();
    let (rc, out) = r.guard(&["check", "--runtime", "web"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("uncommitted or untracked"), "{out}");
    std::fs::remove_file(r.dir.join("Desk.tsx")).unwrap();
    // A feature branch not merged into main.
    sh(&r.dir, &["checkout", "-q", "-b", "feature"]);
    r.commit("feature.rs");
    let (rc, out) = r.guard(&["check", "--runtime", "web"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("is not on main"), "{out}");
    // Merged: allowed.
    sh(&r.dir, &["checkout", "-q", "main"]);
    sh(&r.dir, &["merge", "-q", "--no-edit", "feature"]);
    let (rc, out) = r.guard(&["check", "--runtime", "web"]);
    assert_eq!(rc, 0, "{out}");
}

#[test]
fn no_ledger_entry_asks_for_a_bootstrap_record() {
    let r = Repo::new("ledger");
    r.take_lock();
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-rs", "--target", "main"]);
    assert_eq!(rc, 3, "{out}");
    assert!(out.contains("--bootstrap"), "{out}");
}

#[test]
fn a_retired_line_target_is_refused() {
    let r = Repo::new("lines");
    r.take_lock();
    for line in ["lucina-rs", "server-live", "web-live"] {
        let (rc, out) = r.guard(&["check", "--runtime", "web", "--target", line]);
        assert_eq!(rc, 1, "{out}");
        assert!(out.contains("deploys from main"), "{out}");
    }
}

#[test]
fn record_tags_the_deploy_and_plan_reports_changes() {
    let r = Repo::new("tags");
    r.take_lock();
    std::fs::create_dir_all(r.dir.join("deploy")).unwrap();
    std::fs::create_dir_all(r.dir.join("web")).unwrap();
    std::fs::write(
        r.dir.join("deploy/targets.tsv"),
        "web\tp1\tweb\nios\tiphone\tios\n",
    )
    .unwrap();
    std::fs::write(r.dir.join("web/a.ts"), "1").unwrap();
    sh(&r.dir, &["add", "."]);
    sh(&r.dir, &["commit", "-q", "-m", "targets"]);
    let base = sh(&r.dir, &["rev-parse", "HEAD"]);
    let (rc, out) = r.guard(&[
        "record",
        "--runtime",
        "web",
        "--commit",
        &base,
        "--bootstrap",
    ]);
    assert_eq!(rc, 0, "{out}");
    let tags = sh(&r.dir, &["tag", "--list", "deploy/web/*"]);
    assert!(tags.ends_with(&format!("-{}", &base[..8])), "{tags}");
    let (_, out) = r.guard(&["plan"]);
    assert!(out.contains("up to date"), "{out}");
    assert!(out.contains("no ledger entry"), "{out}");
    std::fs::write(r.dir.join("web/a.ts"), "2").unwrap();
    sh(&r.dir, &["commit", "-q", "-am", "web change"]);
    r.commit("other.rs");
    let (_, out) = r.guard(&["plan", "--runtime", "web"]);
    assert!(out.contains("1 commit(s) to deploy"), "{out}");
}

#[test]
fn main_tip_is_allowed() {
    let (r, _other) = Repo::with_origin("tip");
    r.take_lock();
    let base = sh(&r.dir, &["rev-parse", "HEAD"]);
    deploy_tag(&r.dir, "20200101T0000Z", &base);
    sh(&r.dir, &["push", "-q", "origin", "--tags"]);
    r.commit("new.rs");
    sh(&r.dir, &["push", "-q", "origin", "main"]);
    let (rc, out) = r.guard(&["check", "--runtime", "web"]);
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("deploy-guard: OK web"), "{out}");
    assert!(!out.contains("no origin remote"), "{out}");
}

#[test]
fn a_branch_build_is_refused() {
    let (r, _other) = Repo::with_origin("branch");
    r.take_lock();
    let base = sh(&r.dir, &["rev-parse", "HEAD"]);
    deploy_tag(&r.dir, "20200101T0000Z", &base);
    sh(&r.dir, &["push", "-q", "origin", "--tags"]);
    sh(&r.dir, &["checkout", "-q", "-b", "feature"]);
    r.commit("feature.rs");
    let (rc, out) = r.guard(&["check", "--runtime", "web"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("is not on main"), "{out}");
    assert!(out.contains("--allow-not-main"), "{out}");
    let (rc, out) = r.guard(&["check", "--runtime", "web", "--allow-not-main=hotfix test"]);
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("allow-not-main (reason: hotfix test"), "{out}");
    let (rc, out) = r.guard(&["check", "--runtime", "web", "--allow-not-main="]);
    assert_eq!(rc, 2, "{out}");
}

#[test]
fn a_stale_main_is_refused() {
    let (r, other) = Repo::with_origin("stale");
    r.take_lock();
    let base = sh(&r.dir, &["rev-parse", "HEAD"]);
    deploy_tag(&r.dir, "20200101T0000Z", &base);
    sh(&r.dir, &["push", "-q", "origin", "--tags"]);
    // The other chat lands a commit on origin/main; this checkout's main is now stale.
    commit_in(&other, "other-chat-change.rs");
    sh(&other, &["push", "-q", "origin", "main"]);
    let (rc, out) = r.guard(&["check", "--runtime", "web"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("is not main's tip"), "{out}");
    assert!(out.contains("main has 1 newer commit(s)"), "{out}");
    assert!(out.contains("other-chat-change.rs"), "{out}");
    // Merged onto the fresh origin/main: allowed.
    sh(&r.dir, &["pull", "-q", "--ff-only", "origin", "main"]);
    let (rc, out) = r.guard(&["check", "--runtime", "web"]);
    assert_eq!(rc, 0, "{out}");
}

#[test]
fn a_missing_live_commit_is_refused() {
    let (r, other) = Repo::with_origin("missing");
    r.take_lock();
    // The other chat deploys a branch build and pushes only its tag; nothing is in this ledger.
    sh(&other, &["checkout", "-q", "-b", "hotfix"]);
    let hotfix = commit_in(&other, "live-hotfix.rs");
    let tag = deploy_tag(&other, "20200101T0000Z", &hotfix);
    sh(
        &other,
        &["push", "-q", "origin", &format!("refs/tags/{tag}")],
    );
    assert!(sh(&r.dir, &["tag", "--list"]).is_empty());
    // This deploy is origin/main's tip but lacks the live hotfix.
    r.commit("main-change.rs");
    sh(&r.dir, &["push", "-q", "origin", "main"]);
    let (rc, out) = r.guard(&["check", "--runtime", "web"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains(&tag), "{out}");
    assert!(out.contains("would drop 1 live commit(s)"), "{out}");
    assert!(out.contains("live-hotfix.rs"), "{out}");
    assert!(!out.contains("is not main's tip"), "{out}");
}

#[test]
fn an_explicit_rollback_is_allowed() {
    let (r, _other) = Repo::with_origin("rollback");
    r.take_lock();
    let a = r.commit("a.rs");
    let tag_a = deploy_tag(&r.dir, "20200101T0000Z", &a);
    let b = r.commit("b.rs");
    deploy_tag(&r.dir, "20200102T0000Z", &b);
    sh(&r.dir, &["tag", "v1", &a]);
    sh(&r.dir, &["push", "-q", "origin", "main", "--tags"]);
    sh(&r.dir, &["checkout", "-q", "--detach", &tag_a]);
    let rollback = ["--rollback-to", tag_a.as_str(), "--reason", "B broke login"];
    let (rc, out) = r.guard(&[&["check", "--runtime", "web"][..], &rollback].concat());
    assert_eq!(rc, 0, "{out}");
    assert!(
        out.contains(&format!("ROLLBACK to {tag_a} (reason: B broke login)")),
        "{out}"
    );
    let (rc, out) = r.guard(&["check", "--runtime", "web"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("would drop 1 live commit(s)"), "{out}");
    let (rc, out) = r.guard(&[
        "check",
        "--runtime",
        "web",
        "--rollback-to",
        "v1",
        "--reason",
        "x",
    ]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("not a deploy/web/ tag"), "{out}");
    let (rc, out) = r.guard(&["check", "--runtime", "web", "--rollback-to", &tag_a]);
    assert_eq!(rc, 2, "{out}");
    let (rc, out) = r.guard(&["check", "--runtime", "web", "--reason", "x"]);
    assert_eq!(rc, 2, "{out}");
    let (rc, out) = r.guard(
        &[
            &["check", "--runtime", "web", "--commit", &b][..],
            &rollback,
        ]
        .concat(),
    );
    assert_eq!(rc, 2, "{out}");
    // The record tags the rollback, so the newest deploy tag is what is live again.
    let (rc, out) = r.guard(&[&["record", "--runtime", "web"][..], &rollback].concat());
    assert_eq!(rc, 0, "{out}");
    let newest = sh(
        &r.dir,
        &[
            "for-each-ref",
            "--sort=-refname",
            "--count=1",
            "--format=%(refname:short)",
            "refs/tags/deploy/web/",
        ],
    );
    assert_ne!(newest, tag_a);
    assert_eq!(
        sh(&r.dir, &["rev-parse", &format!("{newest}^{{commit}}")]),
        a
    );
    let history = std::fs::read_to_string(r.ledger.join("history.jsonl")).unwrap();
    assert!(
        history.contains(&format!(
            "\"override\":\"rollback-to {tag_a}: B broke login\""
        )),
        "{history}"
    );
}

/// LA-C075: a repo whose targets file has a surya row (`state` column) next to a nezopt one.
fn repo_with_surya_row(name: &str, state: &str) -> Repo {
    let r = Repo::new(name);
    r.take_lock();
    std::fs::create_dir_all(r.dir.join("deploy")).unwrap();
    std::fs::create_dir_all(r.dir.join("crates/x")).unwrap();
    std::fs::write(
        r.dir.join("deploy/targets.tsv"),
        format!(
            "lucina-diagnostics\tnezopt\tcrates/x\nlucina-diagnostics-surya\tsurya\tcrates/x\t{state}\n"
        ),
    )
    .unwrap();
    std::fs::write(r.dir.join("crates/x/a.rs"), "1").unwrap();
    sh(&r.dir, &["add", "."]);
    sh(&r.dir, &["commit", "-q", "-m", "targets"]);
    r
}

#[test]
fn a_disabled_surya_row_refuses_check_and_record_and_writes_nothing() {
    let r = repo_with_surya_row("surya-off", "disabled");
    let head = sh(&r.dir, &["rev-parse", "HEAD"]);
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-surya"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("disabled"), "{out}");
    let (rc, out) = r.guard(&[
        "record",
        "--runtime",
        "lucina-diagnostics-surya",
        "--commit",
        &head,
        "--bootstrap",
    ]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("disabled"), "{out}");
    assert!(!r.ledger.join("lucina-diagnostics-surya.commit").exists());
    assert_eq!(sh(&r.dir, &["tag", "--list", "deploy/*"]), "");
}

#[test]
fn a_surya_runtime_without_an_enabled_row_is_refused() {
    let r = Repo::new("surya-norow");
    r.take_lock();
    let (rc, out) = r.guard(&["check", "--runtime", "secretary-maps-surya"]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("REFUSED") && out.contains("secretary-maps-surya"),
        "{out}"
    );
    std::fs::create_dir_all(r.dir.join("deploy")).unwrap();
    std::fs::write(r.dir.join("deploy/targets.tsv"), "web\tp1\tweb\n").unwrap();
    sh(&r.dir, &["add", "."]);
    sh(&r.dir, &["commit", "-q", "-m", "targets"]);
    let (rc, out) = r.guard(&["check", "--runtime", "secretary-maps-surya"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("no enabled row"), "{out}");
}

#[test]
fn an_enabled_surya_row_is_checked_exactly_like_a_nezopt_one() {
    let r = repo_with_surya_row("surya-on", "enabled");
    let head = sh(&r.dir, &["rev-parse", "HEAD"]);
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-surya"]);
    assert_eq!(rc, 3, "no ledger yet: {out}");
    let (rc, out) = r.guard(&[
        "record",
        "--runtime",
        "lucina-diagnostics-surya",
        "--commit",
        &head,
        "--bootstrap",
    ]);
    assert_eq!(rc, 0, "{out}");
    let tags = sh(
        &r.dir,
        &["tag", "--list", "deploy/lucina-diagnostics-surya/*"],
    );
    assert!(tags.ends_with(&format!("-{}", &head[..8])), "{tags}");
    // The nezopt runtime of the same binary has its own ledger and is untouched.
    assert!(!r.ledger.join("lucina-diagnostics.commit").exists());
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-surya"]);
    assert_eq!(rc, 0, "{out}");
    // Same refusals: a dirty tree, a missing lock, a build that is not main's tip.
    std::fs::write(r.dir.join("crates/x/a.rs"), "dirty").unwrap();
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-surya"]);
    assert_eq!(rc, 1, "{out}");
    sh(&r.dir, &["checkout", "-q", "--", "crates/x/a.rs"]);
    std::fs::remove_dir_all(&r.lock).unwrap();
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-surya"]);
    assert_eq!(rc, 1, "{out}");
    r.take_lock();
    sh(&r.dir, &["switch", "-q", "-c", "side"]);
    r.commit("side.rs");
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-surya"]);
    assert_eq!(rc, 1, "{out}");
}

#[test]
fn plan_shows_the_disabled_surya_row_and_its_drift() {
    let r = repo_with_surya_row("surya-plan", "disabled");
    let (_, out) = r.guard(&["plan", "--runtime", "lucina-diagnostics-surya"]);
    assert!(out.contains("surya"), "{out}");
    assert!(out.contains("DISABLED"), "{out}");
    assert!(out.contains("no ledger entry"), "{out}");
    let (_, out) = r.guard(&["plan", "--runtime", "lucina-diagnostics"]);
    assert!(!out.contains("DISABLED"), "{out}");
}

// --- TM-C001: tetris, the second gated aarch64 offload host.

/// A test's temp tree, removed when it goes out of scope even on a panicking test.
struct TempTree(PathBuf);

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A repo whose targets file has a tetris row (`state` column) next to the nezopt row of the same
/// binary, plus a surya row: the guard must read them the same way. Returns the repo and the
/// guard that deletes its temp tree.
fn repo_with_tetris_row(name: &str, state: &str) -> (Repo, TempTree) {
    let r = Repo::new(name);
    let root = TempTree(r.dir.parent().unwrap().to_path_buf());
    std::fs::create_dir_all(r.dir.join("deploy")).unwrap();
    std::fs::create_dir_all(r.dir.join("crates/x")).unwrap();
    std::fs::write(
        r.dir.join("deploy/targets.tsv"),
        format!(
            "lucina-diagnostics\tnezopt\tcrates/x\nlucina-diagnostics-tetris\ttetris\tcrates/x\t{state}\nlucina-diagnostics-surya\tsurya\tcrates/x\tenabled\n"
        ),
    )
    .unwrap();
    std::fs::write(r.dir.join("crates/x/a.rs"), "1").unwrap();
    sh(&r.dir, &["add", "."]);
    sh(&r.dir, &["commit", "-q", "-m", "targets"]);
    (r, root)
}

#[test]
fn a_disabled_tetris_row_refuses_check_and_record_and_writes_nothing() {
    let (r, _tmp) = repo_with_tetris_row("tetris-off", "disabled");
    r.take_lock();
    let head = sh(&r.dir, &["rev-parse", "HEAD"]);
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-tetris"]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("tetris deploys nothing until its row is switched to enabled"),
        "{out}"
    );
    let (rc, out) = r.guard(&[
        "record",
        "--runtime",
        "lucina-diagnostics-tetris",
        "--commit",
        &head,
        "--bootstrap",
    ]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("tetris deploys nothing until its row is switched to enabled"),
        "{out}"
    );
    assert!(!r.ledger.join("lucina-diagnostics-tetris.commit").exists());
    assert_eq!(sh(&r.dir, &["tag", "--list", "deploy/*"]), "");
    // The enabled surya row of the same checkout is untouched by the gate: it is checked.
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-surya"]);
    assert_eq!(rc, 3, "no ledger yet: {out}");
}

#[test]
fn a_disabled_tetris_row_is_refused_before_the_lock_and_the_tree() {
    let (r, _tmp) = repo_with_tetris_row("tetris-off-gate-first", "disabled");
    // No lock taken, and a dirty tree: the refusal is the row, not the missing lock.
    std::fs::write(r.dir.join("crates/x/a.rs"), "dirty").unwrap();
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-tetris"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("tetris deploys nothing"), "{out}");
    assert!(!out.contains("not held"), "{out}");
    assert!(!out.contains("uncommitted or untracked"), "{out}");
    let (rc, out) = r.guard(&["record", "--runtime", "lucina-diagnostics-tetris"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("tetris deploys nothing"), "{out}");
    assert!(!r.ledger.join("lucina-diagnostics-tetris.commit").exists());
    assert_eq!(sh(&r.dir, &["tag", "--list", "deploy/*"]), "");
}

#[test]
fn a_tetris_runtime_without_an_enabled_row_is_refused() {
    let (r, _tmp) = repo_with_tetris_row("tetris-norow", "disabled");
    r.take_lock();
    let (rc, out) = r.guard(&["check", "--runtime", "secretary-maps-tetris"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("no enabled row"), "{out}");
    // A targets file that does not read gates every tetris runtime, as it does surya.
    std::fs::write(
        r.dir.join("deploy/targets.tsv"),
        "a-tetris\ttetris\tcrates/x\n",
    )
    .unwrap();
    sh(
        &r.dir,
        &["commit", "-q", "-am", "a tetris row with no state"],
    );
    let (rc, out) = r.guard(&["check", "--runtime", "a-tetris"]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("is a tetris runtime and deploy/targets.tsv does not read"),
        "{out}"
    );
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics"]);
    assert_eq!(rc, 3, "a nezopt runtime is not gated: {out}");
}

#[test]
fn an_enabled_tetris_row_is_checked_exactly_like_a_nezopt_one() {
    let (r, _tmp) = repo_with_tetris_row("tetris-on", "enabled");
    r.take_lock();
    let head = sh(&r.dir, &["rev-parse", "HEAD"]);
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-tetris"]);
    assert_eq!(rc, 3, "no ledger yet: {out}");
    let (rc, out) = r.guard(&[
        "record",
        "--runtime",
        "lucina-diagnostics-tetris",
        "--commit",
        &head,
        "--bootstrap",
    ]);
    assert_eq!(rc, 0, "{out}");
    let tags = sh(
        &r.dir,
        &["tag", "--list", "deploy/lucina-diagnostics-tetris/*"],
    );
    assert!(tags.ends_with(&format!("-{}", &head[..8])), "{tags}");
    // The nezopt runtime of the same binary has its own ledger and is untouched.
    assert!(!r.ledger.join("lucina-diagnostics.commit").exists());
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-tetris"]);
    assert_eq!(rc, 0, "{out}");
    // Same refusals: a dirty tree, a missing lock, a build that is not main's tip.
    std::fs::write(r.dir.join("crates/x/a.rs"), "dirty").unwrap();
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-tetris"]);
    assert_eq!(rc, 1, "{out}");
    sh(&r.dir, &["checkout", "-q", "--", "crates/x/a.rs"]);
    std::fs::remove_dir_all(&r.lock).unwrap();
    let (rc, out) = r.guard(&["check", "--runtime", "lucina-diagnostics-tetris"]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("not held"), "{out}");
}

#[test]
fn plan_marks_a_disabled_tetris_row_and_not_an_enabled_one() {
    let (r, _tmp) = repo_with_tetris_row("tetris-plan", "disabled");
    let (_, out) = r.guard(&["plan", "--runtime", "lucina-diagnostics-tetris"]);
    assert!(out.contains("tetris"), "{out}");
    assert!(out.contains("[DISABLED: nothing deploys here]"), "{out}");
    assert!(out.contains("no ledger entry"), "{out}");
    let (_, out) = r.guard(&["plan", "--runtime", "lucina-diagnostics"]);
    assert!(!out.contains("DISABLED"), "{out}");
    // Switched to enabled in the file: the same row plans its drift with no marker.
    std::fs::write(
        r.dir.join("deploy/targets.tsv"),
        "lucina-diagnostics\tnezopt\tcrates/x\nlucina-diagnostics-tetris\ttetris\tcrates/x\tenabled\n",
    )
    .unwrap();
    let (_, out) = r.guard(&["plan", "--runtime", "lucina-diagnostics-tetris"]);
    assert!(!out.contains("DISABLED"), "{out}");
    assert!(out.contains("no ledger entry"), "{out}");
    assert!(out.contains("tetris"), "{out}");
}
