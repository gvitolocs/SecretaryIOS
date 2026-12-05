//! The command line, over a throwaway repository: the exit codes the gate and the
//! timer read, and the one promise the output makes — a line names the rule, the file
//! and the number, and never the text that matched.
//!
//! The samples below are built with `concat!` on purpose. Written as one string, a
//! secret name or a `secret://` ref in this file would be a hit of the very check
//! under test, and this branch would fail its own CI job.

mod support;

use session_data_guard::git::Repo;
use std::path::Path;
use std::process::Command;
use support::Fixture;

fn guard() -> Command {
    Command::new(env!("CARGO_BIN_EXE_session-data-guard"))
}

fn run(repo: &Path, args: &[&str]) -> (i32, String, String) {
    let out = guard()
        .args(args)
        .arg("--repo")
        .arg(repo)
        .output()
        .expect("the binary runs");
    (
        out.status.code().expect("an exit code"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Every rule at once, in a helper script of the shape that leaked.
fn leak_file() -> String {
    let keep = concat!("KEEP_DEMO_", "PASSWORD");
    let url = format!("{}{}", concat!("secret://", "personal/prod#"), keep);
    let mail = "demo.user@sample-acme.com";
    let apr = concat!("apr_", "0123456789abcdefABCDEF00");
    format!("#!/bin/sh\nOWNER={mail}\nREF={url}\nAPPROVAL={apr}\n")
}

#[test]
fn a_leaking_commit_exits_one_and_names_every_rule() {
    let f = Fixture::new();
    let base = f.head();
    let head = f.commit("tools/deploy-helper.sh", &leak_file());

    let (code, out, err) = run(f.path(), &["diff", &base, &head]);
    assert_eq!(code, 1, "a hit is exit 1; stderr says {err}");
    assert!(
        out.contains("email_in_tools tools/deploy-helper.sh:2"),
        "{out}"
    );
    assert!(out.contains("secret_ref tools/deploy-helper.sh:3"), "{out}");
    assert!(
        out.contains("keep_secret_name tools/deploy-helper.sh:3"),
        "{out}"
    );
    assert!(
        out.contains("approval_id tools/deploy-helper.sh:4"),
        "{out}"
    );
}

#[test]
fn the_output_never_carries_the_matched_text() {
    let f = Fixture::new();
    let base = f.head();
    let body = leak_file();
    let head = f.commit("tools/deploy-helper.sh", &body);

    let (code, out, err) = run(f.path(), &["diff", &base, &head]);
    assert_eq!(code, 1);
    for secret in [
        "demo.user@sample-acme.com",
        "personal/prod",
        "DEMO_PASSWORD",
        "0123456789abcdefABCDEF00",
        "#!/bin/sh",
    ] {
        assert!(!out.contains(secret), "stdout quoted {secret:?}: {out}");
        assert!(!err.contains(secret), "stderr quoted {secret:?}");
    }
    // And it still says where to look.
    assert_eq!(out.lines().count(), 4, "{out}");
}

#[test]
fn a_benign_commit_exits_zero_and_says_nothing() {
    let f = Fixture::new();
    let base = f.head();
    let head = f.commit(
        "crates/session-data-guard/src/notes.rs",
        "// the Google Keep code uses KEEP_COLORS and KEEP_BACKUP_DIR, not secret names\npub const KEEP_COLORS: usize = 8;\n",
    );

    let (code, out, err) = run(f.path(), &["diff", &base, &head]);
    assert_eq!(code, 0, "stdout {out} stderr {err}");
    assert!(out.trim().is_empty(), "a clean diff prints nothing: {out}");
}

#[test]
fn a_range_git_cannot_resolve_is_an_error_not_a_pass() {
    let f = Fixture::new();
    let head = f.head();
    let (code, out, err) = run(
        f.path(),
        &["diff", "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef", &head],
    );
    assert_eq!(
        code, 2,
        "an unrunnable check must not look like a pass; stdout {out}"
    );
    assert!(err.contains("session-data-guard:"), "{err}");
}

#[test]
fn tree_scans_every_tracked_line_and_reports_the_file_it_found() {
    let f = Fixture::new();
    f.commit("tools/old-helper.sh", &leak_file());

    let rev = f.head();
    let (code, out, _) = run(f.path(), &["tree", &rev]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("tools/old-helper.sh"), "{out}");
    // `tree` sees the seed commit too; nothing of it hits.
    assert!(!out.contains("README.md"), "{out}");
}

#[test]
fn tree_on_a_clean_repository_is_clean() {
    let f = Fixture::new();
    let rev = f.head();
    let (code, out, err) = run(f.path(), &["tree", &rev]);
    assert_eq!(code, 0, "stdout {out} stderr {err}");
    assert!(out.trim().is_empty(), "a clean tree prints nothing: {out}");
}

/// A commit with no parent has no `<sha>^`, and the empty tree is what it added.
#[test]
fn a_root_commit_is_scanned_and_not_skipped() {
    let f = Fixture::new();
    std::fs::create_dir_all(f.path().join("tools")).expect("the directory");
    std::fs::write(f.path().join("tools/from-the-start.sh"), leak_file()).expect("the file");
    support::git(f.path(), &["add", "--", "tools/from-the-start.sh"]);
    support::git(f.path(), &["commit", "--amend", "--no-edit"]);

    let root = support::git(f.path(), &["rev-list", "--max-parents=0", "HEAD"]);
    let root = root.trim();
    let hits = Repo::new(f.path())
        .commit_hits(root)
        .expect("the first commit reads");
    let mut rules: Vec<&str> = hits.iter().map(|h| h.rule.as_str()).collect();
    rules.sort_unstable();
    assert_eq!(
        rules,
        [
            "approval_id",
            "email_in_tools",
            "keep_secret_name",
            "secret_ref"
        ],
        "{rules:?}"
    );
}

/// What the `#[cfg(test)]` walk is for: secretary-server keeps ids of that shape in
/// the test module of the very file the rule would otherwise stop.
#[test]
fn an_approval_id_in_a_cfg_test_module_is_not_a_hit_but_one_outside_it_is() {
    let id = concat!("apr_", "0123456789abcdefABCDEF00");
    let inside = format!(
        "//! the approvals store\n\npub fn prefix() -> &'static str {{ \"apr\" }}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn an_id_of_the_shape() {{\n        assert_eq!(super::looks_like({id}), true);\n    }}\n}}\n"
    );
    let outside = "//! the approvals store\n\npub const LAST_APPROVED: &str = \"apr_X\";\n"
        .to_owned()
        + &format!("pub fn record() -> &'static str {{ {id} }}\n");

    for (path, src, want) in [
        ("crates/secretary-server/src/approvals.rs", &inside, 0),
        ("crates/secretary-server/src/notify/live.rs", &outside, 1),
    ] {
        let f = Fixture::new();
        let base = f.head();
        let head = f.commit(path, src);
        let (code, out, err) = run(f.path(), &["diff", &base, &head]);
        assert_eq!(code, want, "{path}: stdout {out} stderr {err}");
    }
}
