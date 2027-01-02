//! End-to-end tests for `lagent left` and `GET /left` (TC-C104).
//!
//! Uses only scratch repositories, temp `WT_PROJECTS`/`WT_ROOT`, the mock provider,
//! and `tests/common::Daemon`. Never touches the real `~/Projects` or real agents.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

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
    let out: Value = serde_json::from_str(&r.stdout).unwrap_or_else(|e| {
        panic!(
            "lagent run {title}: {e}\nstdout={}\nstderr={}",
            r.stdout, r.stderr
        )
    });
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
    git_ok(
        &projects,
        &["init", "-q", "-b", "main", &repo.display().to_string()],
    );
    git_ok(&repo, &["config", "user.email", "t@t"]);
    git_ok(&repo, &["config", "user.name", "t"]);
    write_file(&repo, "README.md", "hello\n");
    git_ok(&repo, &["add", "-A"]);
    git_ok(&repo, &["commit", "-q", "-m", "initial commit"]);

    // Five worktrees, one in each state:
    let wt_cut_dirty = make_worktree(&repo, &wt_root, "Demo", "tc-cut-dirty");
    write_file(&wt_cut_dirty, "wip.txt", "uncommitted\n");

    let wt_cut_clean = make_worktree(&repo, &wt_root, "Demo", "tc-cut-clean");

    let wt_done_ahead = make_worktree(&repo, &wt_root, "Demo", "tc-done-ahead");
    write_file(&wt_done_ahead, "feature.txt", "done\n");
    git_ok(&wt_done_ahead, &["add", "-A"]);
    git_ok(
        &wt_done_ahead,
        &[
            "commit",
            "-q",
            "-m",
            "add feature\n\nLead: TC\nChange: TC-C104",
        ],
    );

    let wt_rest = make_worktree(&repo, &wt_root, "Demo", "pf-rest-dirty");
    write_file(&wt_rest, "draft.txt", "draft\n");

    let wt_merged = make_worktree(&repo, &wt_root, "Demo", "tc-merged-clean");

    // Non-git dir and broken .git dir: omitted without --all, counted in last line, listed with --all.
    let wt_nogit = wt_root.join("Demo").join("tc-nogit");
    std::fs::create_dir_all(&wt_nogit).unwrap();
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
        ("LUCINA_AGENTD_MAX_AGENTS_HOST", "20".into()),
        ("LUCINA_AGENTD_MAX_AGENTS_PER_CALLER", "20".into()),
        ("LUCINA_AGENTD_MAX_CREATES_PER_MINUTE", "20".into()),
    ]);

    let ag_quota = run_mock(
        &d,
        &wt_cut_dirty,
        "TC-R101 quota run",
        None,
        "emit synthetic quota failure",
        Some("sess-tc"),
    );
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

    // 1. Default `lagent left --wait --json`: hides merged+clean, no-git, and broken; counts them.
    let r1 = d.json(&["left", "--wait"]);
    assert_eq!(r1["mergedCleanCount"].as_u64(), Some(1), "{r1}");
    assert_eq!(r1["noGitCount"].as_u64(), Some(1), "{r1}");
    assert_eq!(r1["brokenCount"].as_u64(), Some(1), "{r1}");
    let names: Vec<&str> = r1["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names[0], "tc-cut-dirty", "order: {names:?}");
    assert_eq!(names[1], "tc-cut-clean", "order: {names:?}");
    assert_eq!(names[2], "tc-done-ahead", "order: {names:?}");
    assert!(names.contains(&"pf-rest-dirty"), "rest present: {names:?}");
    assert!(!names.contains(&"tc-broken"), "broken hidden without --all");
    assert!(!names.contains(&"tc-nogit"), "no-git hidden without --all");
    assert!(
        !names.contains(&"tc-merged-clean"),
        "merged hidden without --all"
    );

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
    assert!(row_done["next"]
        .as_str()
        .unwrap()
        .starts_with("lagent merge "));

    let row_rest = find_row(&r1, "pf-rest-dirty");
    assert_eq!(row_rest["agentEnd"], "none");
    assert_eq!(row_rest["uncommitted"], 1);
    assert!(row_rest["next"]
        .as_str()
        .unwrap()
        .starts_with("review: lagent workspace diff "));

    // Text table mode prints the combined hidden count line.
    let txt = d.lagent(&["left", "--wait"]);
    assert_eq!(txt.code, 0, "stderr: {}", txt.stderr);
    assert!(
        txt.stdout
            .contains("1 merged and clean, 1 without .git, 1 broken hidden"),
        "stdout:\n{}",
        txt.stdout
    );

    // 2. `--all` includes tc-merged-clean, tc-nogit, and tc-broken.
    let r_all = d.json(&["left", "--all", "--wait"]);
    assert_eq!(r_all["mergedCleanCount"].as_u64(), Some(0));
    assert_eq!(r_all["noGitCount"].as_u64(), Some(0));
    assert_eq!(r_all["brokenCount"].as_u64(), Some(0));
    assert_eq!(
        find_row(&r_all, "tc-merged-clean")["next"],
        "nothing: merged"
    );
    assert_eq!(find_row(&r_all, "tc-merged-clean")["rank"], 4);
    assert_eq!(find_row(&r_all, "tc-broken")["gitError"], "git: no answer");
    assert_eq!(find_row(&r_all, "tc-nogit")["gitError"], "git: no answer");

    // 3. Second call hits cache for all 5 healthy worktrees.
    let r2 = d.json(&["left", "--all", "--wait"]);
    assert_eq!(r2["cacheHits"].as_u64(), Some(5), "warm cache: {r2}");
    assert_eq!(
        r2["cacheMisses"].as_u64(),
        Some(2),
        "only nogit+broken miss: {r2}"
    );

    // 4. Cache notices new uncommitted file and new commit.
    write_file(&wt_done_ahead, "extra.txt", "more\n");
    let r3 = d.json(&["left", "--all", "--wait"]);
    assert_eq!(find_row(&r3, "tc-done-ahead")["uncommitted"], 1);
    assert!(find_row(&r3, "tc-done-ahead")["next"]
        .as_str()
        .unwrap()
        .starts_with("review: lagent workspace diff "));
    git_ok(&wt_done_ahead, &["add", "-A"]);
    git_ok(
        &wt_done_ahead,
        &["commit", "-q", "-m", "second commit\n\nLead: TC"],
    );
    let r4 = d.json(&["left", "--all", "--wait"]);
    assert_eq!(find_row(&r4, "tc-done-ahead")["ahead"], 2);
    assert_eq!(find_row(&r4, "tc-done-ahead")["uncommitted"], 0);
    assert_eq!(
        r4["cacheMisses"].as_u64(),
        Some(3),
        "changed wt + nogit + broken: {r4}"
    );

    // 5. `--lead TC` excludes pf-rest-dirty.
    let r_lead = d.json(&["left", "--lead", "TC", "--wait"]);
    let lead_names: Vec<&str> = r_lead["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert!(lead_names.contains(&"tc-cut-dirty"));
    assert!(lead_names.contains(&"tc-done-ahead"));
    assert!(!lead_names.contains(&"pf-rest-dirty"));

    // 6. `--repo` filter.
    let r_other = d.json(&["left", "--repo", "DoesNotExist", "--wait"]);
    assert_eq!(r_other["rows"].as_array().unwrap().len(), 0);

    // 7. `--mine` reads LAGENT_SESSION like `task start`.
    let mine_out = common::run(
        Command::new(common::LAGENT)
            .args(["left", "--mine", "--wait", "--json"])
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

/// Tests round-2 speed guarantees using a fake `git` wrapper:
/// - slow worktree returns `reading` when never read, and returns stale reading with `readAgeSecs`
///   within the 1.5 s budget once cached;
/// - overlapping calls trigger at most one background reading at a time per worktree;
/// - `--repo` and `--lead` filter before asking git (nothing else is queried);
/// - `left-cache.json` survives restart and a corrupt file resets to empty.
#[test]
fn left_budget_stale_age_filter_before_git_single_flight_and_persistence() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let projects = root.join("Projects");
    let wt_root = projects.join(".worktrees");
    let repo_a = projects.join("Lucina").join("Alpha");
    let repo_b = projects.join("Lucina").join("Beta");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();

    for r in [&repo_a, &repo_b] {
        git_ok(
            &projects,
            &["init", "-q", "-b", "main", &r.display().to_string()],
        );
        git_ok(r, &["config", "user.email", "t@t"]);
        git_ok(r, &["config", "user.name", "t"]);
        write_file(r, "a.txt", "1\n");
        git_ok(r, &["add", "-A"]);
        git_ok(r, &["commit", "-q", "-m", "init"]);
    }

    let wt_slow = make_worktree(&repo_a, &wt_root, "Alpha", "tc-slow");
    write_file(&wt_slow, "dirty.txt", "wip\n");
    let wt_other_lead = make_worktree(&repo_a, &wt_root, "Alpha", "pf-other");
    write_file(&wt_other_lead, "other.txt", "wip\n");
    let wt_other_repo = make_worktree(&repo_b, &wt_root, "Beta", "tc-beta");
    write_file(&wt_other_repo, "beta.txt", "wip\n");

    let bin_dir = root.join("fake-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let log_file = root.join("git-calls.log");
    let inflight_file = root.join("slow-inflight.txt");
    let max_inflight_file = root.join("slow-max-inflight.txt");
    let slow_flag = root.join("slow-enabled");
    let real_git = std::env::var("GIT_BIN").unwrap_or_else(|_| "/usr/bin/git".into());

    // Wrapper logs every git `-C <dir>` call and slows down `tc-slow` when `slow-enabled` exists.
    let script = format!(
        r#"#!/usr/bin/env python3
import fcntl, os, sys, time
args = sys.argv[1:]
cwd = ""
for i, a in enumerate(args):
    if a == "-C" and i + 1 < len(args):
        cwd = args[i + 1]
        break
with open({log_file:?}, "a") as lf:
    lf.write(f"{{cwd}}|{{' '.join(args)}}\n")
if cwd.endswith("/tc-slow") and os.path.exists({slow_flag:?}) and "status" in args:
    lock_p = {inflight_file:?} + ".lock"
    def update(delta):
        with open(lock_p, "a+") as lk:
            fcntl.flock(lk, fcntl.LOCK_EX)
            cur = 0
            if os.path.exists({inflight_file:?}):
                cur = int(open({inflight_file:?}).read().strip() or "0")
            cur += delta
            open({inflight_file:?}, "w").write(str(cur))
            mx = 0
            if os.path.exists({max_inflight_file:?}):
                mx = int(open({max_inflight_file:?}).read().strip() or "0")
            if cur > mx:
                open({max_inflight_file:?}, "w").write(str(cur))
    update(1)
    try:
        time.sleep(2.1)
    finally:
        update(-1)
os.execv({real_git:?}, [{real_git:?}] + args)
"#,
        log_file = log_file.display().to_string(),
        slow_flag = slow_flag.display().to_string(),
        inflight_file = inflight_file.display().to_string(),
        max_inflight_file = max_inflight_file.display().to_string(),
        real_git = real_git,
    );
    common::write_exec(&bin_dir.join("git"), &script);

    let fake_path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let d_env = [
        ("WT_PROJECTS", projects.display().to_string()),
        ("WT_ROOT", wt_root.display().to_string()),
        ("PATH", fake_path.clone()),
    ];
    let mut d = Daemon::start_with_env(&d_env);

    // Let initial background refresh settle while slow mode is off so cache is populated once
    // or wait for it first.
    let _ = d.json(&["left", "--wait"]);

    // 1. Filter before asking git: clear log, run `--repo Alpha --lead TC`, assert neither
    //    `pf-other` nor `tc-beta` had git called on them.
    std::fs::write(&log_file, "").unwrap();
    let r_filt = d.json(&["left", "--repo", "Alpha", "--lead", "TC", "--wait"]);
    let filt_names: Vec<&str> = r_filt["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(filt_names, vec!["tc-slow"]);
    let log_text = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !log_text.contains("pf-other"),
        "filter must not ask git for pf-other:\n{log_text}"
    );
    assert!(
        !log_text.contains("tc-beta"),
        "filter must not ask git for tc-beta:\n{log_text}"
    );

    // 2. Restart daemon with a corrupt cache file -> must start cleanly with empty cache.
    assert_eq!(
        d.guard.terminate(Duration::from_secs(5)),
        Some(0),
        "clean exit on SIGTERM"
    );
    let cache_file = d.state().join("left-cache.json");
    std::fs::write(&cache_file, "{corrupt json").unwrap();
    // Enable slow mode BEFORE restarting so tc-slow has never been read yet!
    std::fs::write(&slow_flag, "1").unwrap();
    std::fs::write(&max_inflight_file, "0").unwrap();
    d.guard = common::spawn_daemon_env(d.dir.path(), &d_env);

    // 3. Two overlapping calls without --wait on never-read slow worktree both return within
    //    the 1.5 s budget with `reading` (JSON + table) and trigger only ONE git read.
    let sock_a = d.socket();
    let sock_b = d.socket();
    let t0 = Instant::now();
    let h_json = std::thread::spawn(move || {
        common::run(
            Command::new(common::LAGENT)
                .args(["left", "--repo", "Alpha", "--lead", "TC", "--json"])
                .env("LUCINA_AGENTD_SOCKET", sock_a),
        )
    });
    let h_txt = std::thread::spawn(move || {
        common::run(
            Command::new(common::LAGENT)
                .args(["left", "--repo", "Alpha", "--lead", "TC"])
                .env("LUCINA_AGENTD_SOCKET", sock_b),
        )
    });
    let r_cold_json_run = h_json.join().unwrap();
    let r_cold_txt = h_txt.join().unwrap();
    let took = t0.elapsed();
    assert_eq!(
        r_cold_json_run.code, 0,
        "stderr: {}",
        r_cold_json_run.stderr
    );
    assert_eq!(r_cold_txt.code, 0, "stderr: {}", r_cold_txt.stderr);
    assert!(
        took < Duration::from_millis(2400),
        "budget exceeded: {took:?}"
    );
    assert!(
        r_cold_txt.stdout.contains("reading"),
        "expected 'reading' in table:\n{}",
        r_cold_txt.stdout
    );
    let r_cold: Value = serde_json::from_str(&r_cold_json_run.stdout).unwrap();
    let slow_row = find_row(&r_cold, "tc-slow");
    assert_eq!(slow_row["reading"], true, "{slow_row}");
    assert!(slow_row["uncommitted"].is_null(), "{slow_row}");

    // Wait for the single background read to complete and confirm max concurrency was 1.
    let _r_waited = d.json(&["left", "--repo", "Alpha", "--lead", "TC", "--wait"]);
    let max_inflight: u64 = std::fs::read_to_string(&max_inflight_file)
        .unwrap_or_else(|_| "0".into())
        .trim()
        .parse()
        .unwrap_or(0);
    assert_eq!(
        max_inflight, 1,
        "expected single-flight read on tc-slow, got {max_inflight}"
    );

    // 4. Now tc-slow has a cached reading (`uncommitted: 1`). Write a second file; a non-waiting
    //    call hits the 1.5 s budget and returns the OLD reading (`1`) with `readAgeSecs`!
    write_file(&wt_slow, "dirty2.txt", "more wip\n");
    let t1 = Instant::now();
    let r_stale = d.json(&["left", "--repo", "Alpha", "--lead", "TC"]);
    let took_stale = t1.elapsed();
    assert!(
        took_stale < Duration::from_millis(2400),
        "stale budget exceeded: {took_stale:?}"
    );
    let stale_row = find_row(&r_stale, "tc-slow");
    assert_eq!(
        stale_row["uncommitted"], 1,
        "stale old reading expected: {stale_row}"
    );
    assert!(
        stale_row["readAgeSecs"].is_u64(),
        "readAgeSecs expected: {stale_row}"
    );
    assert_eq!(stale_row["reading"], true, "{stale_row}");

    // Wait for the background refresh to finish so the new reading (`2`) is stored & saved.
    let r_fresh = d.json(&["left", "--repo", "Alpha", "--lead", "TC", "--wait"]);
    assert_eq!(find_row(&r_fresh, "tc-slow")["uncommitted"], 2);
    assert!(find_row(&r_fresh, "tc-slow")["readAgeSecs"].is_null());

    // 5. Cache file survives a restart (turn off slow mode after confirming stale cache exists).
    //    Wait for any throttled save to flush by verifying file exists (background refresher saves on finish).
    let deadline = Instant::now() + Duration::from_secs(14);
    let mut raw_saved = String::new();
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&cache_file) {
            if text.contains("tc-slow") && text.contains("\"uncommitted\":2") {
                raw_saved = text;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    assert!(
        raw_saved.contains("tc-slow") && raw_saved.contains("\"uncommitted\":2"),
        "expected left-cache.json with tc-slow uncommitted=2, got: {raw_saved}"
    );

    // Restart with the saved cache file and slow mode still enabled: must serve cached `2` with age!
    assert_eq!(
        d.guard.terminate(Duration::from_secs(5)),
        Some(0),
        "clean exit on SIGTERM"
    );
    d.guard = common::spawn_daemon_env(d.dir.path(), &d_env);
    let sock_c = d.socket();
    let sock_d = d.socket();
    let t2 = Instant::now();
    let h_after_txt = std::thread::spawn(move || {
        common::run(
            Command::new(common::LAGENT)
                .args(["left", "--repo", "Alpha", "--lead", "TC"])
                .env("LUCINA_AGENTD_SOCKET", sock_c),
        )
    });
    let h_after_json = std::thread::spawn(move || {
        common::run(
            Command::new(common::LAGENT)
                .args(["left", "--repo", "Alpha", "--lead", "TC", "--json"])
                .env("LUCINA_AGENTD_SOCKET", sock_d),
        )
    });
    let r_after = h_after_txt.join().unwrap();
    let r_after_json_run = h_after_json.join().unwrap();
    assert!(t2.elapsed() < Duration::from_millis(2400));
    assert_eq!(r_after.code, 0, "stderr: {}", r_after.stderr);
    assert_eq!(
        r_after_json_run.code, 0,
        "stderr: {}",
        r_after_json_run.stderr
    );
    assert!(
        r_after.stdout.contains("2 files,"),
        "expected cached '2 files, ... ago' after restart:\n{}",
        r_after.stdout
    );
    let r_after_json: Value = serde_json::from_str(&r_after_json_run.stdout).unwrap();
    let after_row = find_row(&r_after_json, "tc-slow");
    assert_eq!(after_row["uncommitted"], 2, "{after_row}");
    assert!(after_row["readAgeSecs"].is_u64(), "{after_row}");
}

#[test]
fn left_and_resume_after_restart_respect_last_turn_outcome_and_newest_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let projects = root.join("Projects");
    let wt_root = projects.join(".worktrees");
    let repo = projects.join("Lucina").join("Demo");
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(
        &projects,
        &["init", "-q", "-b", "main", &repo.display().to_string()],
    );
    git_ok(&repo, &["config", "user.email", "t@t"]);
    git_ok(&repo, &["config", "user.name", "t"]);
    write_file(&repo, "README.md", "hello\n");
    git_ok(&repo, &["add", "-A"]);
    git_ok(&repo, &["commit", "-q", "-m", "initial commit"]);

    let wt_done = make_worktree(&repo, &wt_root, "Demo", "tc-done-after-restart");
    write_file(&wt_done, "a.txt", "ahead\n");
    git_ok(&wt_done, &["add", "-A"]);
    git_ok(&wt_done, &["commit", "-q", "-m", "work\n\nLead: TC"]);

    let wt_err = make_worktree(&repo, &wt_root, "Demo", "tc-err-after-restart");
    let wt_newest = make_worktree(&repo, &wt_root, "Demo", "tc-newest-wins");
    write_file(&wt_newest, "wip.txt", "uncommitted\n");

    let mut d = Daemon::start_with_env(&[
        ("WT_PROJECTS", projects.display().to_string()),
        ("WT_ROOT", wt_root.display().to_string()),
        ("LUCINA_AGENTD_MAX_AGENTS_HOST", "20".into()),
        ("LUCINA_AGENTD_MAX_AGENTS_PER_CALLER", "20".into()),
        ("LUCINA_AGENTD_MAX_CREATES_PER_MINUTE", "20".into()),
    ]);

    // 1. Completed normally before restart -> must stay `done`, NOT `stopped`!
    let _ag_done = run_mock(
        &d,
        &wt_done,
        "TC-R201 completed before restart",
        Some("e2e-fast-stream"),
        "say hi",
        None,
    );

    // 2. Errored before restart -> must remain cut off (`quota` / `resume`).
    let ag_err = run_mock(
        &d,
        &wt_err,
        "TC-R202 quota before restart",
        None,
        "emit synthetic quota failure",
        None,
    );
    let _ = d.lagent(&["providers", "clear", "mock"]);

    // 3. Older agent ended in error (NOT archived), newer agent finished normally (AND archived!).
    let ag_old_err = run_mock(
        &d,
        &wt_newest,
        "TC-R203 older error",
        None,
        "emit synthetic turn failure",
        None,
    );
    std::thread::sleep(Duration::from_millis(20));
    let ag_new_done = run_mock(
        &d,
        &wt_newest,
        "TC-R204 newer done",
        Some("e2e-fast-stream"),
        "say hi",
        None,
    );
    // Archive the newer agent (and wait a moment, then confirm older unarchived error loses).
    let _ = d.lagent(&["archive", &ag_new_done]);

    // Restart the daemon cleanly with the same env.
    assert_eq!(
        d.guard.terminate(Duration::from_secs(5)),
        Some(0),
        "clean exit on SIGTERM"
    );
    d.guard = common::spawn_daemon_env(
        d.dir.path(),
        &[
            ("WT_PROJECTS", projects.display().to_string()),
            ("WT_ROOT", wt_root.display().to_string()),
            ("LUCINA_AGENTD_MAX_AGENTS_HOST", "20".into()),
            ("LUCINA_AGENTD_MAX_AGENTS_PER_CALLER", "20".into()),
            ("LUCINA_AGENTD_MAX_CREATES_PER_MINUTE", "20".into()),
        ],
    );

    let report = d.json(&["left", "--wait"]);
    let row_done = find_row(&report, "tc-done-after-restart");
    assert_eq!(row_done["agentEnd"], "done", "{row_done}");
    assert!(
        !row_done["next"]
            .as_str()
            .unwrap()
            .starts_with("lagent resume"),
        "{row_done}"
    );

    let row_err = find_row(&report, "tc-err-after-restart");
    assert_eq!(row_err["agentEnd"], "quota", "{row_err}");
    assert_eq!(row_err["next"], format!("lagent resume {ag_err}"));

    let row_newest = find_row(&report, "tc-newest-wins");
    assert_eq!(
        row_newest["agent"]["id"], ag_new_done,
        "older={ag_old_err} row={row_newest}"
    );
    assert_eq!(row_newest["agentEnd"], "done", "{row_newest}");
    assert!(
        row_newest["next"]
            .as_str()
            .unwrap()
            .starts_with("review: lagent workspace diff "),
        "{row_newest}"
    );

    // `lagent resume --lead TC --dry-run` must NOT pick up the completed agent!
    let res_dry = d.json(&["resume", "--lead", "TC", "--dry-run"]);
    let picked: Vec<&str> = res_dry["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["agentId"].as_str().unwrap())
        .collect();
    assert!(!picked.contains(&_ag_done.as_str()), "picked={picked:?}");
    assert!(!picked.contains(&ag_new_done.as_str()), "picked={picked:?}");
    assert!(picked.contains(&ag_err.as_str()), "picked={picked:?}");
}

#[test]
fn left_lead_filter_uses_precedence_and_head_commit_only() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let projects = root.join("Projects");
    let wt_root = projects.join(".worktrees");
    let repo = projects.join("Lucina").join("Demo");
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(
        &projects,
        &["init", "-q", "-b", "main", &repo.display().to_string()],
    );
    git_ok(&repo, &["config", "user.email", "t@t"]);
    git_ok(&repo, &["config", "user.name", "t"]);
    write_file(&repo, "README.md", "hello\n");
    git_ok(&repo, &["add", "-A"]);
    git_ok(&repo, &["commit", "-q", "-m", "initial commit"]);

    // A: no agent run id, no dir/branch prefix; older commit has Lead: TC, head has Lead: VS.
    let wt_a = make_worktree(&repo, &wt_root, "Demo", "feature-alpha");
    write_file(&wt_a, "1.txt", "1\n");
    git_ok(&wt_a, &["add", "-A"]);
    git_ok(&wt_a, &["commit", "-q", "-m", "old\n\nLead: TC"]);
    write_file(&wt_a, "2.txt", "2\n");
    git_ok(&wt_a, &["add", "-A"]);
    git_ok(&wt_a, &["commit", "-q", "-m", "head\n\nLead: VS"]);

    // B: no agent run id, no dir/branch prefix; older commit has Lead: TC, head has NO Lead:.
    let wt_b = make_worktree(&repo, &wt_root, "Demo", "feature-beta");
    write_file(&wt_b, "1.txt", "1\n");
    git_ok(&wt_b, &["add", "-A"]);
    git_ok(&wt_b, &["commit", "-q", "-m", "old\n\nLead: TC"]);
    write_file(&wt_b, "2.txt", "2\n");
    git_ok(&wt_b, &["add", "-A"]);
    git_ok(&wt_b, &["commit", "-q", "-m", "head without trailer"]);

    // C: dir/branch prefix is `vs-`, head commit has Lead: TC -> VS wins!
    let wt_c = make_worktree(&repo, &wt_root, "Demo", "vs-gamma");
    write_file(&wt_c, "1.txt", "1\n");
    git_ok(&wt_c, &["add", "-A"]);
    git_ok(&wt_c, &["commit", "-q", "-m", "head\n\nLead: TC"]);

    // D: agent run id is `VS-R301`, dir/branch prefix is `tc-` -> VS wins!
    let wt_d = make_worktree(&repo, &wt_root, "Demo", "tc-delta");
    write_file(&wt_d, "wip.txt", "wip\n");

    let d = Daemon::start_with_env(&[
        ("WT_PROJECTS", projects.display().to_string()),
        ("WT_ROOT", wt_root.display().to_string()),
        ("LUCINA_AGENTD_MAX_AGENTS_HOST", "20".into()),
        ("LUCINA_AGENTD_MAX_AGENTS_PER_CALLER", "20".into()),
        ("LUCINA_AGENTD_MAX_CREATES_PER_MINUTE", "20".into()),
    ]);
    let _ag_d = run_mock(
        &d,
        &wt_d,
        "VS-R301 override dir prefix",
        Some("e2e-fast-stream"),
        "say hi",
        None,
    );

    // Populate cache first with --wait.
    let _ = d.json(&["left", "--wait"]);

    let tc_names: Vec<String> = d.json(&["left", "--lead", "TC", "--wait"])["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        tc_names.is_empty(),
        "none of A/B/C/D should belong to TC, got {tc_names:?}"
    );

    let vs_names: Vec<String> = d.json(&["left", "--lead", "VS", "--wait"])["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect();
    for expected in ["feature-alpha", "vs-gamma", "tc-delta"] {
        assert!(
            vs_names.iter().any(|n| n == expected),
            "expected {expected} in VS rows: {vs_names:?}"
        );
    }
    assert!(
        !vs_names.iter().any(|n| n == "feature-beta"),
        "feature-beta has no lead and must not match VS: {vs_names:?}"
    );
}
