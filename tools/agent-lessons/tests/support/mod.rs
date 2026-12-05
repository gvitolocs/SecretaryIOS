//! Shared harness for the nightly's integration tests (LA-C085).
//!
//! Every test copies `tests/fixtures/corpus*` into its own directory under the system temp dir
//! and runs the built binary on that copy, for two reasons: the fixtures in the repository must
//! stay untouched (one test chmods files to 000), and the tool must be provable about where it
//! writes — which can only be seen when `--out` is somewhere the test can list afterwards.
//!
//! `expected.rs`-style literals live here as named constants so a metric is asserted in one place.

#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The day the big corpus reports for: the newest timestamp any record in it carries.
pub const DATE: &str = "2026-12-01";
/// `DATE - WINDOW_DAYS + 1`.
pub const WINDOW_FROM: &str = "2026-11-18";
pub const WINDOW_DAYS: &str = "14";

pub fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// One test's world: `root/lane`, `root/state`, `root/out`, `root/repo`.
pub struct World {
    pub root: PathBuf,
    pub lane: PathBuf,
    pub state: PathBuf,
    pub out: PathBuf,
    pub repo: PathBuf,
}

impl World {
    /// Everything except `--out`, which is the one place a change is allowed.
    pub fn read_only_parts(&self) -> Vec<PathBuf> {
        vec![self.lane.clone(), self.state.clone(), self.repo.clone()]
    }
}

/// Copies `tests/fixtures/<corpus>/` into a fresh temp directory.
pub fn world(corpus: &str) -> World {
    let src = fixtures().join(corpus);
    assert!(src.is_dir(), "no fixture corpus at {}", src.display());
    let root = temp_slot(corpus);
    let lane = root.join("lane");
    let state = root.join("state");
    let out = root.join("out");
    let repo = root.join("repo");
    copy_dir(&src.join("lane"), &lane);
    copy_dir(&src.join("state"), &state);
    fs::create_dir_all(&out).expect("out dir");
    let repo_src = fixtures().join("repo");
    if repo_src.is_dir() {
        copy_dir(&repo_src, &repo);
    } else {
        fs::create_dir_all(&repo).expect("repo dir");
    }
    World {
        root,
        lane,
        state,
        out,
        repo,
    }
}

/// A unique directory under the temp dir for one test's world.
fn temp_slot(tag: &str) -> PathBuf {
    let n = SLOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "agent-lessons-{}-{}-{}-{}",
        tag,
        std::process::id(),
        n,
        std::time::UNIX_EPOCH
            .elapsed()
            .map(|d| d.subsec_micros())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&root).expect("temp world");
    root
}

static SLOT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What one run of the nightly gave: exit code, stdout, stderr.
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
}

/// Runs the nightly on a world with the default flags, plus whatever the test adds.
pub fn nightly(w: &World, extra: &[&str]) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-lessons"));
    cmd.arg("--lane-dir")
        .arg(&w.lane)
        .arg("--state-dir")
        .arg(&w.state)
        .arg("--out")
        .arg(&w.out);
    for a in extra {
        cmd.arg(a);
    }
    exec(&mut cmd)
}

/// Runs the nightly with no arguments at all (it takes its own defaults).
pub fn bare(args: &[&str]) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-lessons"));
    for a in args {
        cmd.arg(a);
    }
    exec(&mut cmd)
}

fn exec(cmd: &mut Command) -> Run {
    // The tool must not need anything from the environment; give it none but PATH.
    cmd.env_clear();
    cmd.env("PATH", "/usr/bin:/bin");
    match cmd.output() {
        Ok(out) => Run {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        Err(e) => panic!("could not run the nightly: {e}"),
    }
}

pub fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

pub fn report(w: &World) -> String {
    let path = w.out.join(format!("report-{DATE}.md"));
    assert!(
        path.is_file(),
        "no report at {}; out holds {:?}",
        path.display(),
        list(&w.out)
    );
    read(&path)
}

/// Every file under `root`, as paths relative to it, sorted.
pub fn list(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    walk(root, &mut |p, rel| {
        if p.is_file() {
            out.push(rel);
        }
    });
    out.sort();
    out
}

/// Every path (files and directories) under `root`, relative, sorted — what a change elsewhere
/// would show up as.
pub fn paths(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    walk(root, &mut |_p, rel| out.push(rel));
    out.sort();
    out
}

/// `path,bytes,mtime` for everything under `root`.
pub fn manifest(root: &Path) -> Vec<(String, u64, String)> {
    let mut out = Vec::new();
    walk(root, &mut |p, rel| {
        if !p.is_file() {
            return;
        }
        let md = fs::metadata(p).expect("metadata");
        let when = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos().to_string())
            .unwrap_or_else(|| "-".into());
        out.push((rel, md.len(), when));
    });
    out.sort();
    out
}

/// The bytes of every file under `root`, keyed by relative path.
pub fn contents(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    walk(root, &mut |p, rel| {
        if p.is_file() {
            out.push((rel, fs::read(p).unwrap_or_default()));
        }
    });
    out.sort();
    out
}

fn walk(root: &Path, visit: &mut dyn FnMut(&Path, String)) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = name;
        let is_dir = path.is_dir();
        visit(&path, rel.clone());
        if is_dir {
            let base = path.clone();
            walk_inner(&base, &rel, visit);
        }
    }
}

fn walk_inner(dir: &Path, prefix: &str, visit: &mut dyn FnMut(&Path, String)) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let rel = format!("{}/{}", prefix, entry.file_name().to_string_lossy());
        let is_dir = path.is_dir();
        visit(&path, rel.clone());
        if is_dir {
            walk_inner(&path, &rel, visit);
        }
    }
}

pub fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("copy target");
    for entry in fs::read_dir(from).unwrap_or_else(|e| panic!("{}: {e}", from.display())) {
        let entry = entry.expect("entry");
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_dir(&src, &dst);
        } else {
            fs::copy(&src, &dst).expect("copy");
            let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o644));
        }
    }
}

/// The report line a metric owns: the one starting `- **<code>**`.
pub fn line<'a>(report: &'a str, code: &str) -> &'a str {
    let want = format!("- **{code}**");
    for l in report.lines() {
        if l.starts_with(&want) {
            return l.trim_end();
        }
    }
    panic!("the report has no {code} line; it reads:\n{report}");
}

/// True when a metric line says all of these.
pub fn line_says(report: &str, code: &str, needles: &[&str]) {
    let l = line(report, code);
    for n in needles {
        assert!(
            l.contains(n),
            "{code} line says {l:?}, not what was asked: {n:?}"
        );
    }
}

pub fn has(hay: &str, needle: &str) -> bool {
    hay.contains(needle)
}

/// The proposal directories the run wrote.
pub fn proposals(w: &World) -> Vec<String> {
    let dir = w.out.join("proposals");
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            if e.path().is_dir() {
                out.push(e.file_name().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

/// The files of one proposal package.
pub fn proposal_files(w: &World, slug: &str) -> Vec<String> {
    list(&w.out.join("proposals").join(slug))
}

/// The one page the coordinator is meant to read: `package-<date>.md`.
pub fn package(w: &World) -> String {
    let path = w.out.join(format!("package-{DATE}.md"));
    assert!(
        path.is_file(),
        "no package at {}; out holds {:?}",
        path.display(),
        list(&w.out)
    );
    read(&path)
}

/// The numbered items of a package, each one paragraph.
pub fn package_items(text: &str) -> Vec<String> {
    text.split("\n\n")
        .filter(|block| {
            let head = block.lines().next().unwrap_or_default();
            match head.split_once(". ") {
                Some((num, rest)) => {
                    !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) && !rest.is_empty()
                }
                None => false,
            }
        })
        .map(|block| block.trim().to_string())
        .collect()
}

/// The threshold code an item leads with (`**T11 — …**`).
pub fn item_code(item: &str) -> String {
    let from = item.find('T').unwrap_or(0);
    item[from..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// The part of an item after `Check:`, which must be a mechanical predicate.
pub fn item_check(item: &str) -> String {
    match item.split_once("Check:") {
        Some((_, rest)) => rest
            .split_once(" Package:")
            .map(|(c, _)| c)
            .unwrap_or(rest)
            .trim()
            .trim_end_matches('.')
            .to_string(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// The numbers the fixtures say. Each one is a fact about the JSON under
// tests/fixtures, listed here so a test reads as a sentence.
// ---------------------------------------------------------------------------

/// How many run records were read from each store, and how they joined.
pub const LANE_RUNS_READ: &str = "16";
pub const JOBS_READ: &str = "6";
pub const BOTH_STORES: &str = "4";
pub const LANE_ONLY: &str = "11";
pub const AGENTD_ONLY: &str = "2";
pub const RUNS_IN_WINDOW: &str = "17";
pub const RUNS_OUTSIDE: &str = "1";
pub const ID_ROWS: &str = "39";
pub const ID_ROWS_UNREADABLE: &str = "1";
pub const PROBLEM_RECORDS: &str = "2";

/// M2: the states the 17 runs ended in.
pub const OUTCOMES: &[(&str, &str)] = &[
    ("verified", "3"),
    ("done", "4"),
    ("verify_failed", "2"),
    ("ended_empty", "1"),
    ("ended_dirty", "1"),
    ("exhausted", "1"),
    ("dirty_after_quota", "1"),
    ("failed", "1"),
    ("lost", "1"),
    ("running", "1"),
    ("unknown", "1"),
];

/// M3, M4, M5.
pub const ATTEMPTS_TOTAL: &str = "21";
pub const MULTI_ATTEMPT: &str = "5";
pub const MAX_ATTEMPTS: &str = "3";
pub const COOLDOWN_RUNS: &str = "2";
pub const EMPTY_RUNS: &str = "2";
pub const SINGLE_ATTEMPT: &str = "10";

/// M6, M7.
pub const REFUSED_RUNS: &str = "2";
pub const REFUSAL_EVENTS: &str = "3";
pub const WAIVERS: &str = "1";
pub const DIRTY_RUNS: &str = "2";

/// M8, M9, M10.
pub const UNANSWERED: &str = "3";
pub const ANSWERED: &str = "4";
pub const UNANSWERED_DAYS: &str = "11";
pub const EXHAUSTED: &str = "1";
pub const DIRTY_AFTER_QUOTA: &str = "1";
pub const QUOTA_ATTEMPTS: &str = "4";
pub const VERIFY_RAN: &str = "10";
pub const VERIFY_FAILED: &str = "2";
pub const VERIFY_RATE: &str = "20%";
pub const VERIFY_TIMEOUTS: &str = "1";

/// M11, M12.
pub const SETTLE_MEASURED: &str = "5";
pub const SETTLE_MEDIAN: &str = "2d 19h";
pub const SETTLE_MAX: &str = "3d 03h";
pub const DURATION_MEASURED: &str = "15";
pub const DURATION_MEDIAN: &str = "4h 00m";
pub const DURATION_MAX: &str = "14h 00m";

/// M15: the guideline version is written on the agent records this job does not read, so the
/// coverage is not measured at all (LA-C087). The exact words the report and the threshold line say.
pub const GUIDELINE_NOT_MEASURED: &str = "not measured: agent records are not read by this job";

/// The night of `corpus-lane-only`: six lane runs and no agentd row at all.
pub const LANE_ONLY_CORPUS: &str = "corpus-lane-only";
pub const LANE_ONLY_RUNS: &str = "6";

/// Which thresholds fired, which did not, and the packages that came of it. Each fired threshold
/// writes its own directory; the three quiet ones are the retry rate (29%, limit 40%), the answer
/// lag (median 2d 19h, limit 3d) and the guideline version, which measures nothing until some
/// records this job does not read are read (T11).
pub const FIRED: &[&str] = &["T1", "T2", "T4", "T5", "T7", "T8", "T9", "T10", "T12"];
pub const QUIET: &[&str] = &["T3", "T6", "T11"];
pub const PROPOSAL_SLUGS: &[&str] = &[
    "a-lane-ran-out-of-quota",
    "nobody-answers-the-runs-that-say-done",
    "numbers-the-records-do-not-hold",
    "quota-stops-runs-before-they-finish",
    "records-cannot-be-read",
    "runs-come-back-empty",
    "runs-end-with-a-dirty-workspace",
    "the-diff-gate-refuses-repeatedly",
    "verify-fails-on-a-fifth-of-the-runs",
];

/// Every word `note`, `result_excerpt`, `reason`, `title`, `spec.md` and friends hold in the
/// fixtures. None of them may reach an output.
pub const LEAK: &[&str] = &[
    "CANARY",
    "worktrees",
    "noreply@lane.invalid",
    "the note agentd was shown",
    "a refused line",
    "spec title",
];
