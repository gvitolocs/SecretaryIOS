//! The nightly's only reader (LA-C085).
//!
//! It opens three kinds of record and nothing else:
//!
//! 1. `<lane run root>/<run id>/status.json` — one per lane run;
//! 2. `<agentd state dir>/work/jobs.json` — agentd's run store, one JSON array;
//! 3. `<agentd state dir>/ids/ids.jsonl` — the id store, one JSON object per line.
//!
//! It never opens a run's `spec.md`, `run.out`, `run.err`, `transcript`, `events.jsonl`, `tools/`
//! or `hooks/`, never a diff and never a repository file: `tests/no_leak.rs` proves it by making
//! those files unreadable and demanding the same report byte for byte, and by hiding a canary in
//! every free-text field of the records it does read and showing it in no output.
//!
//! Within a record it looks at the keys below and no other. Every value is taken through [`look`],
//! which refuses a key path that `READ` does not list and a segment that `FORBIDDEN` names, so the
//! allowlist is load-bearing and not a comment. `tests/source_gate.rs` refuses the build if a
//! content-bearing key is ever read here.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::json::{self, Value};
use crate::model::{Ledger, Problem, Run, Source};
use crate::time::{self, Secs};

/// The three records, named the way `READ` names them.
const STATUS: &str = "status.json";
const JOBS: &str = "jobs.json";
const IDS: &str = "ids.jsonl";

/// Every key path the nightly reads, and what it takes from it. Mirrored by
/// `docs/design/agent-lessons.md`, which says why each one is metadata. A trailing note in
/// parentheses says what the path is used for; the key is what comes before it.
pub const READ: &[&str] = &[
    // lane status.json
    "status.json:id",
    "status.json:state",
    "status.json:lead",
    "status.json:run",
    "status.json:change",
    "status.json:final_lane",
    "status.json:model",
    "status.json:created",
    "status.json:updated",
    "status.json:queued_at",
    "status.json:queue_position",
    "status.json:runner_lost",
    "status.json:attempts",
    "status.json:attempts[].lane",
    "status.json:attempts[].outcome",
    "status.json:verify",
    "status.json:verify.exit_code",
    "status.json:verify.ran",
    "status.json:verify.timed_out",
    "status.json:diffgate",
    "status.json:diffgate.exit_code",
    "status.json:diffgate.refused",
    "status.json:diffgate.report.refusals (count)",
    "status.json:diffgate.report.waived (count)",
    "status.json:dirty_files (count)",
    "status.json:dirty_baseline.paths (count)",
    "status.json:cooldowns (count)",
    "status.json:accepted.at",
    "status.json:dismissed.at",
    "status.json:status_errors",
    "status.json:guidelines_hash",
    "status.json:guidelinesHash",
    // agentd work/jobs.json
    "jobs.json:id",
    "jobs.json:lead",
    "jobs.json:runId",
    "jobs.json:change",
    "jobs.json:state",
    "jobs.json:laneState",
    "jobs.json:lane",
    "jobs.json:finalLane",
    "jobs.json:queuePosition",
    "jobs.json:createdAt",
    "jobs.json:endedAt",
    "jobs.json:verifyExit",
    "jobs.json:dirtyFiles",
    "jobs.json:empty",
    "jobs.json:attempts",
    "jobs.json:attempts[].lane",
    "jobs.json:attempts[].outcome",
    "jobs.json:runnerLost",
    "jobs.json:laneLost",
    "jobs.json:statusErrors",
    "jobs.json:direct",
    "jobs.json:guidelinesHash",
    // agentd ids/ids.jsonl — the ledger line of a run is a state transition, and only that
    "ids.jsonl:id",
    "ids.jsonl:kind",
    "ids.jsonl:state",
    "ids.jsonl:utc",
];

/// A key that holds what an agent said or did, not what the records say about it. Reading one
/// would turn a report about use into a copy of the use. `tests/source_gate.rs` fails the build if
/// any of these is read.
pub const FORBIDDEN: &[&str] = &[
    "note",
    "result_excerpt",
    "title",
    "reason",
    "snippet",
    "why",
    "side",
    "spec",
    "specPath",
    "spec_path",
    "where",
    "result",
    "raw",
    "file",
    "changed",
    "verdict",
    "workspace",
    "repo",
    "branch",
    "by",
    "agent",
    "session",
    "session_id",
    "dir",
    "verify_cmd",
    "cmd",
    "ran_cmd",
    "owner",
    "email",
    "writer",
    "annotation",
    "transcript",
    "prompt",
    "message",
    "diff",
    "patch",
];

/// Everything the three records said, turned into runs.
#[derive(Debug, Clone, Default)]
pub struct Corpus {
    /// One entry per lane run id, with the agentd row merged into it.
    pub runs: Vec<Run>,
    /// What the id store said about each id, by id.
    pub ledger: BTreeMap<String, Ledger>,
    /// Records that could not be used, and why, in tokens.
    pub problems: Vec<Problem>,
    pub lane_runs_read: usize,
    pub jobs_read: usize,
    pub id_rows_read: usize,
    pub id_rows_unreadable: usize,
    /// Lines of the id store that held nothing: a store with holes in it is a fact about the store.
    pub id_rows_blank: usize,
    /// Rows of the id store whose kind is a run, as opposed to a change or a finding.
    pub id_rows_run: usize,
    /// Field values the two stores did not agree about for one run. Reported, never resolved.
    pub conflicts: usize,
}

/// Is this key path on the allowlist for this record?
fn in_read(file: &str, path: &str) -> bool {
    READ.iter().any(|entry| match entry.split_once(':') {
        Some((f, keys)) => f == file && keys.split(' ').next().unwrap_or_default() == path,
        None => false,
    })
}

/// Walk an object path, refusing any segment that holds content rather than metadata.
fn walk<'a>(record: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = record;
    for segment in path.split('.') {
        if FORBIDDEN.contains(&segment) {
            return None;
        }
        cur = cur.get(segment)?;
    }
    Some(cur)
}

/// One value out of one record, along one key path `READ` lists. Anything else is `None`, so a
/// later mistake in this file cannot reach a field it was never given leave to read.
fn look<'a>(file: &str, record: &'a Value, path: &str) -> Option<&'a Value> {
    if in_read(file, path) {
        walk(record, path)
    } else {
        None
    }
}

/// The elements of an array a record holds. `READ` writes an array's fields as `attempts[].lane`,
/// so an array is listed by that name or by the path itself.
fn items<'a>(file: &str, record: &'a Value, path: &str) -> Vec<&'a Value> {
    let listed = READ.iter().any(|entry| match entry.split_once(':') {
        Some((f, keys)) => {
            if f != file {
                return false;
            }
            let key = keys.split(' ').next().unwrap_or_default();
            key == path || key.starts_with(&format!("{path}[]"))
        }
        None => false,
    });
    if !listed {
        return Vec::new();
    }
    match walk(record, path) {
        Some(Value::Arr(rows)) => rows.iter().collect(),
        _ => Vec::new(),
    }
}

/// One field of one element of an array, the path written the way `READ` writes it.
fn field_of<'a>(file: &str, element: &'a Value, path: &str) -> Option<&'a Value> {
    if !in_read(file, path) {
        return None;
    }
    let tail = match path.split_once("[]") {
        Some((_, rest)) => rest.trim_start_matches('.'),
        None => path,
    };
    walk(element, tail)
}

fn word(file: &str, record: &Value, path: &str) -> Option<String> {
    look(file, record, path)
        .and_then(Value::text)
        .map(str::to_string)
}

fn number(file: &str, record: &Value, path: &str) -> Option<i64> {
    look(file, record, path).and_then(Value::as_i64)
}

fn flag(file: &str, record: &Value, path: &str) -> bool {
    look(file, record, path).map(Value::flag).unwrap_or(false)
}

fn when(file: &str, record: &Value, path: &str) -> Option<Secs> {
    word(file, record, path)
        .as_deref()
        .and_then(time::parse_utc)
}

/// A list the nightly takes the length of, and never the contents of: which file was dirty, which
/// rule refused and why are the run's own words.
fn count_of(file: &str, record: &Value, path: &str) -> usize {
    match look(file, record, path) {
        Some(v @ Value::Arr(_)) => v.count(),
        Some(v) => v.as_i64().map_or(0, |n| n.max(0) as usize),
        None => 0,
    }
}

/// The state tokens `lucina-agents` knows, in both spellings: the word `lane` writes into a
/// `status.json` and the token agentd keeps in its own row. A word outside this list is an unknown
/// state — counted, never dropped, never guessed at.
fn known_state(word: &str) -> Option<&'static str> {
    Some(match word {
        "prepared" => "starting",
        "queued" => "queued",
        "running" => "running",
        "reported_done" => "done",
        "verified" => "verified",
        "verify_failed" => "verify_failed",
        "failed" => "failed",
        "all_exhausted" => "exhausted",
        "dirty_after_quota" => "dirty_after_quota",
        "ended_dirty" => "ended_dirty",
        "ended_empty" => "ended_empty",
        "ended_with_jobs_queued" => "ended_jobs_queued",
        "lost" => "lost",
        "stopped" => "stopped",
        "starting" => "starting",
        "done" => "done",
        "exhausted" => "exhausted",
        "ended_jobs_queued" => "ended_jobs_queued",
        _ => return None,
    })
}

/// What one attempt's outcome token means. A word outside this list is `other`: a count, never a
/// sentence.
fn outcome_of(word: &str) -> &'static str {
    match word {
        "ok" => "ok",
        "failed" => "failed",
        "quota" => "quota",
        "unavailable" => "unavailable",
        _ => "other",
    }
}

/// Count the attempts one record holds into the run: `lane` writes one entry per go and agentd
/// keeps its own copy, so the same numbers come out of either shape.
fn count_attempts(file: &str, record: &Value, run: &mut Run) {
    for attempt in items(file, record, "attempts") {
        run.attempts += 1;
        match field_of(file, attempt, "attempts[].outcome")
            .and_then(Value::as_str)
            .map(outcome_of)
        {
            Some("ok") => run.attempts_ok += 1,
            Some("failed") => run.attempts_failed += 1,
            Some("quota") => run.attempts_quota += 1,
            Some("unavailable") => run.attempts_unavailable += 1,
            _ => run.attempts_other += 1,
        }
    }
}

/// The guideline version a run saw, in either spelling. No live record carries one.
fn guideline_version(file: &str, record: &Value) -> Option<String> {
    word(file, record, "guidelines_hash").or_else(|| word(file, record, "guidelinesHash"))
}

/// A run directory's `status.json`, read.
fn lane_run(dir: &str, v: &Value) -> Run {
    let mut run = Run {
        lane_run_id: word(STATUS, v, "id").unwrap_or_else(|| dir.to_string()),
        source: Some(Source::Lane),
        ..Default::default()
    };
    run.raw_state = word(STATUS, v, "state");
    run.state = run
        .raw_state
        .as_deref()
        .and_then(known_state)
        .map(str::to_string);
    run.unknown_state = run.raw_state.is_some() && run.state.is_none();
    run.lead = word(STATUS, v, "lead");
    run.run_id = word(STATUS, v, "run");
    run.change = word(STATUS, v, "change");
    run.lane = word(STATUS, v, "final_lane");
    run.model = word(STATUS, v, "model");
    run.created = when(STATUS, v, "created").or_else(|| when(STATUS, v, "queued_at"));
    run.updated = when(STATUS, v, "updated");
    run.queue_position = look(STATUS, v, "queue_position").and_then(Value::as_u64);
    run.runner_lost = flag(STATUS, v, "runner_lost");
    count_attempts(STATUS, v, &mut run);
    run.cooldowns = items(STATUS, v, "cooldowns").len();
    if look(STATUS, v, "verify").is_some() {
        run.verify_ran = flag(STATUS, v, "verify.ran");
        run.verify_exit = number(STATUS, v, "verify.exit_code");
        run.verify_timed_out = flag(STATUS, v, "verify.timed_out");
    }
    if look(STATUS, v, "diffgate").is_some() {
        run.diffgate_ran = true;
        run.diffgate_refused = flag(STATUS, v, "diffgate.refused");
        run.refusal_events = count_of(STATUS, v, "diffgate.report.refusals");
        run.waivers = count_of(STATUS, v, "diffgate.report.waived");
    }
    run.dirty_files = count_of(STATUS, v, "dirty_files");
    run.dirty_baseline = count_of(STATUS, v, "dirty_baseline.paths");
    run.status_errors = number(STATUS, v, "status_errors").unwrap_or(0).max(0) as usize;
    run.accepted_at = when(STATUS, v, "accepted.at");
    run.dismissed_at = when(STATUS, v, "dismissed.at");
    run.empty = matches!(run.state.as_deref(), Some("ended_empty"));
    run.guideline = guideline_version(STATUS, v);
    run
}

/// agentd's row for one run, merged onto what `lane` said. Where both speak the lane record wins:
/// it is the one that watched the run. A field only agentd has — an ended time, a dirty count for a
/// run whose status never arrived — comes from the row, and a disagreement between them is counted
/// rather than settled.
fn merge_jobs(row: &Value, lane: Option<&Value>, run: &mut Run, conflicts: &mut usize) {
    let state = word(JOBS, row, "state")
        .as_deref()
        .and_then(known_state)
        .or_else(|| {
            word(JOBS, row, "laneState")
                .as_deref()
                .and_then(known_state)
        });
    if let (Some(job), Some(mine)) = (state, run.state.as_deref()) {
        if job != mine {
            *conflicts += 1;
        }
    }
    if run.state.is_none() {
        run.state = state.map(str::to_string);
        run.raw_state = word(JOBS, row, "state").or_else(|| word(JOBS, row, "laneState"));
        run.unknown_state = run.raw_state.is_some() && run.state.is_none();
    }
    if run.run_id.is_none() {
        run.run_id = word(JOBS, row, "runId");
    }
    if run.lead.is_none() {
        run.lead = word(JOBS, row, "lead");
    }
    if run.change.is_none() {
        run.change = word(JOBS, row, "change");
    }
    if run.lane.is_none() {
        run.lane = word(JOBS, row, "finalLane").or_else(|| word(JOBS, row, "lane"));
    }
    if run.created.is_none() {
        run.created = when(JOBS, row, "createdAt");
    }
    if run.updated.is_none() {
        run.updated = when(JOBS, row, "endedAt");
    }
    run.ended = run.ended.or_else(|| when(JOBS, row, "endedAt"));
    if run.queue_position.is_none() {
        run.queue_position = look(JOBS, row, "queuePosition").and_then(Value::as_u64);
    }
    if run.guideline.is_none() {
        run.guideline = guideline_version(JOBS, row);
    }
    run.runner_lost |= flag(JOBS, row, "runnerLost");
    run.lane_lost |= flag(JOBS, row, "laneLost");
    if run.status_errors == 0 {
        run.status_errors = number(JOBS, row, "statusErrors").unwrap_or(0).max(0) as usize;
    }
    if flag(JOBS, row, "empty") {
        run.empty = true;
    }
    if let Some(exit) = number(JOBS, row, "verifyExit") {
        run.verify_ran = true;
        if run.verify_exit.is_none() {
            run.verify_exit = Some(exit);
        }
    }
    let attempts = items(JOBS, row, "attempts").len();
    if run.attempts > 0 && attempts > 0 && run.attempts != attempts {
        *conflicts += 1;
    }
    if run.attempts == 0 {
        let mut from_row = Run::default();
        count_attempts(JOBS, row, &mut from_row);
        run.attempts = from_row.attempts;
        run.attempts_ok = from_row.attempts_ok;
        run.attempts_failed = from_row.attempts_failed;
        run.attempts_quota = from_row.attempts_quota;
        run.attempts_unavailable = from_row.attempts_unavailable;
        run.attempts_other = from_row.attempts_other;
    }
    if let Some(job) = number(JOBS, row, "dirtyFiles").map(|n| n.max(0) as usize) {
        let lane_spoke = lane.is_some_and(|l| look(STATUS, l, "dirty_files").is_some());
        if lane_spoke {
            if run.dirty_files != job {
                *conflicts += 1;
            }
        } else {
            run.dirty_files = job;
        }
    }
}

/// A run only agentd ever heard of: `lane` wrote no status for it.
fn agentd_run(id: &str, row: &Value) -> Run {
    let mut run = Run {
        lane_run_id: id.to_string(),
        source: Some(Source::Agentd),
        ..Default::default()
    };
    merge_jobs(row, None, &mut run, &mut 0usize);
    run.source = Some(Source::Agentd);
    run
}

/// The id store, one JSON object per line. `note` rows are counted and never read: an annotation is
/// a line the rules of its kind did not allow, and what it says is not the nightly's business.
fn read_ledger(text: &str) -> (BTreeMap<String, Ledger>, usize, usize, usize, usize) {
    let (rows, blank) = json::lines(text);
    let mut ledger: BTreeMap<String, Ledger> = BTreeMap::new();
    let mut unreadable = 0usize;
    let mut run_rows = 0usize;
    let mut parsed = 0usize;
    for row in rows {
        let Ok(value) = row else {
            unreadable += 1;
            continue;
        };
        let Some(id) = word(IDS, &value, "id") else {
            unreadable += 1;
            continue;
        };
        parsed += 1;
        let kind = word(IDS, &value, "kind").unwrap_or_default();
        let state = word(IDS, &value, "state").unwrap_or_default();
        let utc = when(IDS, &value, "utc");
        if kind == "run" {
            run_rows += 1;
        }
        let entry = ledger.entry(id.clone()).or_insert_with(|| Ledger {
            id,
            kind: kind.clone(),
            ..Default::default()
        });
        entry.rows += 1;
        entry.latest = state.clone();
        if state == "note" {
            entry.annotations += 1;
        }
        if let Some(at) = utc {
            if state == "started" {
                entry.started_at = Some(entry.started_at.map_or(at, |have| have.min(at)));
            } else if state == "accepted" {
                entry.accepted_at = Some(entry.accepted_at.map_or(at, |have| have.max(at)));
            } else if state == "dismissed" {
                entry.dismissed_at = Some(entry.dismissed_at.map_or(at, |have| have.max(at)));
            }
        }
    }
    (ledger, parsed, unreadable, blank, run_rows)
}

/// The directories under `root`, sorted, by name. A root that is not there, or that cannot be
/// opened, has none: an empty night is a report, not a crash.
fn subdirs(root: &Path) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    names.push(name.to_string());
                }
            }
        }
    }
    names.sort();
    names
}

/// Read one record file. A file that is not there is `None` quietly; one that is there and cannot
/// be opened is a problem the report has to name.
fn read_file(path: &Path, record: &str, problems: &mut Vec<Problem>) -> Option<String> {
    match fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(_) => {
            problems.push(Problem {
                record: record.to_string(),
                what: "unreadable",
            });
            None
        }
    }
}

/// Lane's own folders among the run directories. Everything under the lane root whose name starts
/// with `_` is bookkeeping — `_alerts`, `_cooldown`, `_fence`, `_guard`, `_host`, `_locks`,
/// `_prio`, `_probe`, `_scopes`, `_slots` — and never a run, so its lack of a `status.json` is not
/// a record the nightly could not read.
fn bookkeeping(name: &str) -> bool {
    name.starts_with('_')
}

/// Read the corpus. A directory that is not there is an empty corpus, not an error: the first
/// night after a fresh install has nothing to say, and the report has to be written anyway.
pub fn read(lane_dir: &Path, state_dir: &Path) -> Corpus {
    let mut corpus = Corpus::default();
    let mut runs: BTreeMap<String, Run> = BTreeMap::new();

    // agentd's store first, so a lane record can be weighed against the row for the same run.
    let mut jobs: BTreeMap<String, Value> = BTreeMap::new();
    let jobs_path = state_dir.join("work").join(JOBS);
    if let Some(text) = read_file(&jobs_path, "state/work/jobs.json", &mut corpus.problems) {
        match json::parse(&text) {
            Ok(Value::Arr(rows)) => {
                for row in rows {
                    if let Value::Obj(_) = row {
                        if let Some(id) = word(JOBS, &row, "id") {
                            corpus.jobs_read += 1;
                            jobs.insert(id, row);
                        }
                    }
                }
            }
            Ok(_) => corpus.problems.push(Problem {
                record: "state/work/jobs.json".into(),
                what: "not an object",
            }),
            Err(_) => corpus.problems.push(Problem {
                record: "state/work/jobs.json".into(),
                what: "not json",
            }),
        }
    }

    // the lane run directories, each with its own status
    for dir in subdirs(lane_dir) {
        if bookkeeping(&dir) {
            continue;
        }
        let record = format!("lane/{dir}");
        let path = lane_dir.join(&dir).join(STATUS);
        let Some(text) = read_file(&path, &record, &mut corpus.problems) else {
            if !corpus.problems.iter().any(|p| p.record == record) {
                corpus.problems.push(Problem {
                    record,
                    what: "no status.json",
                });
            }
            continue;
        };
        let value = match json::parse(&text) {
            Ok(v) => v,
            Err(_) => {
                corpus.problems.push(Problem {
                    record,
                    what: "not json",
                });
                continue;
            }
        };
        if !matches!(value, Value::Obj(_)) {
            corpus.problems.push(Problem {
                record,
                what: "not an object",
            });
            continue;
        }
        corpus.lane_runs_read += 1;
        let mut run = lane_run(&dir, &value);
        let id = run.lane_run_id.clone();
        if let Some(row) = jobs.remove(&id) {
            run.source = Some(Source::Both);
            merge_jobs(&row, Some(&value), &mut run, &mut corpus.conflicts);
        }
        runs.insert(id, run);
    }

    // what only agentd ever saw
    for (id, row) in &jobs {
        if !runs.contains_key(id) {
            runs.insert(id.clone(), agentd_run(id, row));
        }
    }

    // the id store, then its answer attached to every run it knows
    let ids_path = state_dir.join("ids").join(IDS);
    if let Some(text) = read_file(&ids_path, "state/ids/ids.jsonl", &mut corpus.problems) {
        let (ledger, read, unreadable, blank, run_rows) = read_ledger(&text);
        corpus.ledger = ledger;
        corpus.id_rows_read = read;
        corpus.id_rows_unreadable = unreadable;
        corpus.id_rows_blank = blank;
        corpus.id_rows_run = run_rows;
    }
    for run in runs.values_mut() {
        let Some(id) = run.run_id.clone() else {
            continue;
        };
        let Some(entry) = corpus.ledger.get(&id) else {
            continue;
        };
        run.started_at = entry.started_at;
        run.accepted_at = run.accepted_at.or(entry.accepted_at);
        run.dismissed_at = run.dismissed_at.or(entry.dismissed_at);
    }

    corpus.runs = runs.values().cloned().collect();
    corpus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_own_bookkeeping_is_not_a_run() {
        for name in [
            "_alerts",
            "_cooldown",
            "_fence",
            "_guard",
            "_host",
            "_locks",
            "_prio",
            "_probe",
            "_scopes",
            "_slots",
        ] {
            assert!(bookkeeping(name), "{name} was counted as a run");
        }
        for name in ["la-r116-rho", "la-r196-nightly", "corpus", "r196"] {
            assert!(!bookkeeping(name), "{name} is a run directory");
        }
        assert!(
            bookkeeping("_"),
            "even a bare underscore is lane's, not a run"
        );
    }

    #[test]
    fn the_keys_it_reads_are_the_keys_the_design_note_lists() {
        // Every readable path is `<file>:<key path>`; nothing reads a whole file blindly.
        for path in READ {
            assert!(path.contains(':'), "not a key path: {path}");
            let (file, key) = path.split_once(':').expect("a file and a key");
            assert!(
                matches!(file, "status.json" | "jobs.json" | "ids.jsonl"),
                "reads an unexpected file: {file}"
            );
            assert!(!key.is_empty(), "{path} names no key");
            assert!(!key.contains('/'), "{path} is a path, not a key");
        }
    }

    #[test]
    fn no_key_it_reads_holds_content() {
        for path in READ {
            let key = path.split_once(':').expect("a file and a key").1;
            let bare = key
                .replace("[]", ":")
                .split(':')
                .next()
                .unwrap_or_default()
                .to_string();
            for forbidden in FORBIDDEN {
                assert!(
                    bare != *forbidden,
                    "{path} reads the content field {forbidden}"
                );
            }
        }
    }

    fn obj(fields: &[(&str, Value)]) -> Value {
        Value::Obj(
            fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        )
    }

    #[test]
    fn a_key_that_is_not_on_the_allowlist_is_not_read() {
        let record = obj(&[
            ("state", Value::Str("verified".into())),
            ("note", Value::Str("CANARY".into())),
            ("secret_count", Value::Int(7)),
        ]);
        assert_eq!(
            look(STATUS, &record, "state").and_then(Value::text),
            Some("verified")
        );
        assert!(
            look(STATUS, &record, "note").is_none(),
            "a content key read because it was asked for"
        );
        assert!(
            look(STATUS, &record, "secret_count").is_none(),
            "a key outside READ was followed"
        );
        assert!(look(STATUS, &record, "report.note").is_none());
    }

    #[test]
    fn an_array_is_counted_and_its_elements_are_read_by_allowed_key_only() {
        let record = obj(&[(
            "attempts",
            Value::Arr(vec![obj(&[
                ("lane", Value::Str("gb-4".into())),
                ("outcome", Value::Str("ok".into())),
                ("reason", Value::Str("CANARY".into())),
                ("duration_s", Value::Int(60)),
            ])]),
        )]);
        let attempts = items(STATUS, &record, "attempts");
        assert_eq!(attempts.len(), 1);
        assert_eq!(
            field_of(STATUS, attempts[0], "attempts[].lane").and_then(Value::text),
            Some("gb-4")
        );
        assert!(field_of(STATUS, attempts[0], "attempts[].reason").is_none());
        assert!(field_of(STATUS, attempts[0], "attempts[].duration_s").is_none());
        // An array `READ` does not list at all is not even counted.
        let other = obj(&[("secrets", Value::Arr(vec![Value::Int(1)]))]);
        assert_eq!(items(STATUS, &other, "secrets").len(), 0);
    }

    #[test]
    fn a_state_word_is_either_one_the_code_knows_or_an_unknown() {
        assert_eq!(known_state("reported_done"), Some("done"));
        assert_eq!(known_state("all_exhausted"), Some("exhausted"));
        assert_eq!(known_state("verified"), Some("verified"));
        assert_eq!(known_state("exhausted"), Some("exhausted"));
        assert_eq!(known_state("paused_by_hand"), None);
        assert_eq!(known_state(""), None);
        assert_eq!(outcome_of("crashed"), "other");
        assert_eq!(outcome_of("quota"), "quota");
    }

    #[test]
    fn a_lane_status_gives_states_counts_and_times() {
        let v = obj(&[
            ("id", Value::Str("la-r900-test".into())),
            ("state", Value::Str("reported_done".into())),
            ("lead", Value::Str("LA".into())),
            ("run", Value::Str("LA-R900".into())),
            ("final_lane", Value::Str("gb-4".into())),
            ("created", Value::Str("2026-12-01T09:00:00Z".into())),
            ("updated", Value::Str("2026-12-01T13:00:00Z".into())),
            (
                "attempts",
                Value::Arr(vec![
                    obj(&[("outcome", Value::Str("ok".into()))]),
                    obj(&[("outcome", Value::Str("nonsense".into()))]),
                ]),
            ),
            ("dirty_files", Value::Arr(vec![Value::Str("CANARY".into())])),
            ("cooldowns", Value::Arr(vec![])),
            ("note", Value::Str("CANARY".into())),
        ]);
        let run = lane_run("la-r900-test", &v);
        assert_eq!(run.state.as_deref(), Some("done"));
        assert!(!run.unknown_state);
        assert_eq!(run.lane_run_id, "la-r900-test");
        assert_eq!(run.lane.as_deref(), Some("gb-4"));
        assert_eq!(run.attempts, 2);
        assert_eq!(run.attempts_ok, 1);
        assert_eq!(run.attempts_other, 1);
        assert_eq!(
            run.dirty_files, 1,
            "only the count is taken from a list of paths"
        );
        assert_eq!(run.cooldowns, 0);
        assert_eq!(run.duration(), Some(4 * 3600));
        assert!(!run.empty, "a run that reported done wrote something");
    }

    #[test]
    fn a_state_no_record_allows_is_counted_and_not_dropped() {
        let v = obj(&[("state", Value::Str("paused_by_hand".into()))]);
        let run = lane_run("la-r901-x", &v);
        assert_eq!(run.state, None);
        assert_eq!(run.raw_state.as_deref(), Some("paused_by_hand"));
        assert!(run.unknown_state);
    }

    #[test]
    fn the_row_fills_what_the_lane_record_lacks_and_says_when_they_differ() {
        let lane = obj(&[
            ("state", Value::Str("all_exhausted".into())),
            ("dirty_files", Value::Arr(vec![])),
            (
                "attempts",
                Value::Arr(vec![obj(&[("outcome", Value::Str("quota".into()))])]),
            ),
        ]);
        let mut run = lane_run("la-r902-y", &lane);
        let row = obj(&[
            ("state", Value::Str("exhausted".into())),
            ("dirtyFiles", Value::Int(3)),
            ("endedAt", Value::Str("2026-12-01T18:00:00Z".into())),
            ("runId", Value::Str("LA-R902".into())),
            (
                "attempts",
                Value::Arr(vec![obj(&[("outcome", Value::Str("quota".into()))])]),
            ),
        ]);
        let mut conflicts = 0usize;
        merge_jobs(&row, Some(&lane), &mut run, &mut conflicts);
        assert_eq!(
            conflicts, 1,
            "a dirty count of 3 against an empty list is one story"
        );
        assert_eq!(
            run.dirty_files, 0,
            "the lane record, which watched the run, wins"
        );
        assert_eq!(run.ended, Some(1_796_148_000));
        assert_eq!(run.run_id.as_deref(), Some("LA-R902"));
        assert_eq!(run.state.as_deref(), Some("exhausted"));
    }

    #[test]
    fn a_ledger_gives_times_and_counts_annotations_without_reading_them() {
        let text = "{\"id\":\"LA-R1\",\"kind\":\"run\",\"state\":\"started\",\"utc\":\"2026-12-01T00:00:00Z\"}\n\
                    {\"id\":\"LA-R1\",\"kind\":\"run\",\"state\":\"accepted\",\"utc\":\"2026-12-02T06:00:00Z\"}\n\
                    {\"id\":\"LA-R1\",\"kind\":\"run\",\"state\":\"note\",\"utc\":\"2026-12-02T07:00:00Z\",\"annotation\":{\"raw\":\"CANARY\"}}\n\
                    {\"id\":\"LA-C1\",\"kind\":\"change\",\"state\":\"merged\",\"utc\":\"2026-12-02T08:00:00Z\"}\n\
                    \n\
                    not json at all: CANARY\n";
        let (ledger, read, unreadable, blank, run_rows) = read_ledger(text);
        assert_eq!(read, 4);
        assert_eq!(unreadable, 1);
        assert_eq!(blank, 1);
        assert_eq!(run_rows, 3);
        let one = ledger.get("LA-R1").expect("the run is there");
        assert_eq!(one.rows, 3);
        assert_eq!(one.latest, "note");
        assert_eq!(one.annotations, 1);
        assert_eq!(one.accepted_at, Some(1_796_191_200));
        assert!(one.started_at.is_some());
        assert_eq!(ledger.get("LA-C1").expect("the change").kind, "change");
    }
}
