//! End-to-end tests for `lagent left` and `GET /left` (TC-C104).
//!
//! Uses only a scratch repository, temp `WT_PROJECTS`/`WT_ROOT`, the mock provider,
//! and `tests/common::Daemon`. Never touches the real `~/Projects` or real agents.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::Daemon;
use serde_json::Value;

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write_file(dir: &Path, rel: &str, content: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

fn make_worktree(repo: &Path, wt_root: &Path, repo_name: &str, branch: &str) -> PathBuf {
    let wt = wt_root.join(repo_name).join(branch);
    std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
    git_ok(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            &wt.display().to_string(),
            "main",
        ],
    );
    wt
}

fn run_mock(
    d: &Daemon,
    cwd: &Path,
    title: &str,
    model: Option<&str>,
    prompt: &str,
    label_session: Option<&str>,
) -> String {
    let cwd_s = cwd.display().to_string();
    let mut args = vec![
        "run",
        "--provider",
        "mock",
        "--cwd",
        &cwd_s,
        "--title",
        title,
    ];
    if let Some(m) = model {
        args.push("--model");
        args.push(m);
    }
    let sess_kv;
    if let Some(s) = label_session {
        sess_kv = format!("lucina.session={s}");
        args.push("--label");
        args.push(&sess_kv);
    }
    args.push(prompt);
    args.push("--json");
    let r = common::run(
        Command::new(common::LAGENT)
            .args(&args)
            .env("LUCINA_AGENTD_SOCKET", d.socket())
            .env_remove("LUCINA_WORKSPACE_ID")
            .env_remove("LUCINA_AGENT_ID")
            .env_remove("LAGENT_SESSION")
            .env_remove("CLAUDE_CODE_HOST_SESSION_ID")
            .env_remove("CLAUDE_CODE_SESSION_ID"),
    );
    let out: Value = serde_json::from_str(&r.stdout)
        .unwrap_or_else(|e| panic!("lagent run {title}: {e}\nstdout={}\nstderr={}", r.stdout, r.stderr));
    out["agentId"]
        .as_str()
        .unwrap_or_else(|| panic!("no agentId in {out}"))
        .to_string()
}

fn find_row<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("row {name:?} missing in {report}"))
}

#[test]
fn left_end_to_end_order_filters_cache_and_broken_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let projects = root.join("Projects");
    let wt_root = projects.join(".worktrees");
    let repo = projects.join("Lucina").join("Demo");
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(&projects, &["init", "-q", "-b", "main", &repo.display().to_string()]);
    git_ok(&repo, &["config", "user.email", "t@t"]);
    git_ok(&repo, &["config", "user.name", "t"]);
    write_file(&repo, "README.md", "hello\n");
    git_ok(&repo, &["add", "-A"]);
    git_ok(&repo, &["commit", "-q", "-m", "initial commit"]);

    // Five worktrees, one in each state:
    // 1. cut off (quota) with uncommitted work -> rank 0
    let wt_cut_dirty = make_worktree(&repo, &wt_root, "Demo", "tc-cut-dirty");
    write_file(&wt_cut_dirty, "wip.txt", "uncommitted\n");

    // 2. cut off (refused / auth) clean -> rank 1
    let wt_cut_clean = make_worktree(&repo, &wt_root, "Demo", "tc-cut-clean");

    // 3. finished (done) and not merged (1 commit ahead, clean) -> rank 2
    let wt_done_ahead = make_worktree(&repo, &wt_root, "Demo", "tc-done-ahead");
    write_file(&wt_done_ahead, "feature.txt", "done\n");
    git_ok(&wt_done_ahead, &["add", "-A"]);
    git_ok(
        &wt_done_ahead,
        &["commit", "-q", "-m", "add feature\n\nLead: TC\nChange: TC-C104"],
    );

    // 4. the rest (no agent, dirty) under another lead -> rank 3
    let wt_rest = make_worktree(&repo, &wt_root, "Demo", "pf-rest-dirty");
    write_file(&wt_rest, "draft.txt", "draft\n");

    // 5. merged and clean (done, 0 ahead, 0 dirty) -> rank 4, hidden without --all
    let wt_merged = make_worktree(&repo, &wt_root, "Demo", "tc-merged-clean");

    // Also add a broken worktree whose .git points to a nonexistent path.
    let wt_broken = wt_root.join("Demo").join("tc-broken");
    std::fs::create_dir_all(&wt_broken).unwrap();
    std::fs::write(
        wt_broken.join(".git"),
        "gitdir: /nonexistent/path/to/gitdir\n",
    )
    .unwrap();

    let d = Daemon::start_with_env(&[
        ("WT_PROJECTS", projects.display().to_string()),
        ("WT_ROOT", wt_root.display().to_string()),
        // Avoid tripping the breaker permanently; clear it explicitly below as well.
        ("LUCINA_AGENTD_MAX_AGENTS_HOST", "20".into()),
        ("LUCINA_AGENTD_MAX_AGENTS_PER_CALLER", "20".into()),
        ("LUCINA_AGENTD_MAX_CREATES_PER_MINUTE", "20".into()),
    ]);

    // Create mock agents in the worktrees.
    let ag_quota = run_mock(
        &d,
        &wt_cut_dirty,
        "TC-R101 quota run",
        None,
        "emit synthetic quota failure",
        Some("sess-tc"),
    );
    // Clear the breaker so the next mock agent can start.
    let _ = d.lagent(&["providers", "clear", "mock"]);

    let ag_refused = run_mock(
        &d,
        &wt_cut_clean,
        "TC-R102 auth run",
        None,
        "emit synthetic auth failure",
        None,
    );
    let _ = d.lagent(&["providers", "clear", "mock"]);

    let ag_done = run_mock(
        &d,
        &wt_done_ahead,
        "TC-R103 finished feature",
        Some("e2e-fast-stream"),
        "say hi",
        None,
    );

    let _ag_merged = run_mock(
        &d,
        &wt_merged,
        "TC-R104 already merged",
        Some("e2e-fast-stream"),
        "say hi",
        None,
    );

    // 1. Default `lagent left --json` (cold cache)
    let r1 = d.json(&["left"]);
    assert_eq!(r1["mergedCleanCount"].as_u64(), Some(1), "merged & clean hidden: {r1}");
    let names: Vec<&str> = r1["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    // Order: rank 0 (cut_dirty), rank 1 (cut_clean), rank 2 (done_ahead), then rank 3 (rest + broken).
    assert_eq!(names[0], "tc-cut-dirty", "order: {names:?}");
    assert_eq!(names[1], "tc-cut-clean", "order: {names:?}");
    assert_eq!(names[2], "tc-done-ahead", "order: {names:?}");
    assert!(names.contains(&"pf-rest-dirty"), "rest present: {names:?}");
    assert!(names.contains(&"tc-broken"), "broken never left out: {names:?}");
    assert!(!names.contains(&"tc-merged-clean"), "merged hidden without --all: {names:?}");

    let row_cut_dirty = find_row(&r1, "tc-cut-dirty");
    assert_eq!(row_cut_dirty["agentEnd"], "quota");
    assert_eq!(row_cut_dirty["agent"]["runId"], "TC-R101");
    assert_eq!(row_cut_dirty["uncommitted"], 1);
    assert_eq!(row_cut_dirty["next"], format!("lagent resume {ag_quota}"));

    let row_cut_clean = find_row(&r1, "tc-cut-clean");
    assert_eq!(row_cut_clean["agentEnd"], "refused");
    assert_eq!(row_cut_clean["agent"]["runId"], "TC-R102");
    assert_eq!(row_cut_clean["uncommitted"], 0);
    assert_eq!(row_cut_clean["next"], format!("lagent resume {ag_refused}"));

    let row_done = find_row(&r1, "tc-done-ahead");
    assert_eq!(row_done["agentEnd"], "done");
    assert_eq!(row_done["agent"]["id"], ag_done);
    assert_eq!(row_done["ahead"], 1);
    assert_eq!(row_done["uncommitted"], 0);
    assert!(
        row_done["next"].as_str().unwrap().starts_with("lagent merge "),
        "done+clean+ahead next: {}",
        row_done["next"]
    );

    let row_rest = find_row(&r1, "pf-rest-dirty");
    assert_eq!(row_rest["agentEnd"], "none");
    assert_eq!(row_rest["uncommitted"], 1);
    assert!(
        row_rest["next"].as_str().unwrap().starts_with("review: lagent workspace diff "),
        "rest next: {}",
        row_rest["next"]
    );

    let row_broken = find_row(&r1, "tc-broken");
    assert_eq!(row_broken["gitError"], "git: no answer");
    assert!(row_broken["uncommitted"].is_null());

    // Text table mode includes the hidden count line and git: no answer.
    let txt = d.lagent(&["left"]);
    assert_eq!(txt.code, 0, "stderr: {}", txt.stderr);
    assert!(txt.stdout.contains("git: no answer"), "stdout:\n{}", txt.stdout);
    assert!(
        txt.stdout.contains("1 merged and clean hidden"),
        "stdout:\n{}",
        txt.stdout
    );

    // 2. `--all` includes tc-merged-clean as `nothing: merged`.
    let r_all = d.json(&["left", "--all"]);
    assert_eq!(r_all["mergedCleanCount"].as_u64(), Some(0));
    let row_merged = find_row(&r_all, "tc-merged-clean");
    assert_eq!(row_merged["next"], "nothing: merged");
    assert_eq!(row_merged["rank"], 4);

    // 3. Second call hits the cache for the 5 healthy worktrees.
    let r2 = d.json(&["left", "--all"]);
    assert_eq!(r2["cacheHits"].as_u64(), Some(5), "warm cache: {r2}");
    assert_eq!(r2["cacheMisses"].as_u64(), Some(1), "only broken misses: {r2}");

    // 4. Cache notices a new uncommitted file (still a hit for commit facts) and a new commit (miss).
    write_file(&wt_done_ahead, "extra.txt", "more\n");
    let r3 = d.json(&["left", "--all"]);
    assert_eq!(find_row(&r3, "tc-done-ahead")["uncommitted"], 1);
    assert!(
        find_row(&r3, "tc-done-ahead")["next"]
            .as_str()
            .unwrap()
            .starts_with("review: lagent workspace diff "),
        "dirty done asks for review"
    );
    git_ok(&wt_done_ahead, &["add", "-A"]);
    git_ok(
        &wt_done_ahead,
        &["commit", "-q", "-m", "second commit\n\nLead: TC"],
    );
    let r4 = d.json(&["left", "--all"]);
    assert_eq!(find_row(&r4, "tc-done-ahead")["ahead"], 2);
    assert_eq!(find_row(&r4, "tc-done-ahead")["uncommitted"], 0);
    assert_eq!(r4["cacheMisses"].as_u64(), Some(2), "changed worktree + broken miss: {r4}");

    // 5. `--lead TC` excludes pf-rest-dirty.
    let r_lead = d.json(&["left", "--lead", "TC"]);
    let lead_names: Vec<&str> = r_lead["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert!(lead_names.contains(&"tc-cut-dirty"));
    assert!(lead_names.contains(&"tc-done-ahead"));
    assert!(!lead_names.contains(&"pf-rest-dirty"), "filtered by lead: {lead_names:?}");

    // 6. `--repo` filter.
    let r_other = d.json(&["left", "--repo", "DoesNotExist"]);
    assert_eq!(r_other["rows"].as_array().unwrap().len(), 0);

    // 7. `--mine` reads LAGENT_SESSION just like `task start`.
    let mine_out = common::run(
        Command::new(common::LAGENT)
            .args(["left", "--mine", "--json"])
            .env("LUCINA_AGENTD_SOCKET", d.socket())
            .env("LAGENT_SESSION", "sess-tc")
            .env_remove("LUCINA_WORKSPACE_ID")
            .env_remove("LUCINA_AGENT_ID")
            .env_remove("CLAUDE_CODE_HOST_SESSION_ID")
            .env_remove("CLAUDE_CODE_SESSION_ID"),
    );
    assert_eq!(mine_out.code, 0, "stderr: {}", mine_out.stderr);
    let r_mine: Value = serde_json::from_str(&mine_out.stdout).unwrap();
    let mine_names: Vec<&str> = r_mine["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(mine_names, vec!["tc-cut-dirty"]);
}
