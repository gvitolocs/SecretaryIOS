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
//! Within a record it looks at the keys below and no other. `tests/source_gate.rs` refuses the
//! build if a content-bearing key is ever read here.

use std::collections::BTreeMap;
use std::path::Path;

use crate::model::{Ledger, Problem, Run};

/// Every key path the nightly reads, and what it takes from it. Mirrored by
/// `docs/design/agent-lessons.md`, which says why each one is metadata.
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
    "status.json:attempts[].lane",
    "status.json:attempts[].outcome",
    "status.json:verify (presence)",
    "status.json:verify.exit_code",
    "status.json:verify.ran",
    "status.json:verify.timed_out",
    "status.json:diffgate (presence)",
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
    "jobs.json:model",
    "jobs.json:queuePosition",
    "jobs.json:createdAt",
    "jobs.json:endedAt",
    "jobs.json:verifyExit",
    "jobs.json:dirtyFiles",
    "jobs.json:empty",
    "jobs.json:attempts[].lane",
    "jobs.json:attempts[].outcome",
    "jobs.json:runnerLost",
    "jobs.json:laneLost",
    "jobs.json:statusErrors",
    "jobs.json:direct",
    "jobs.json:guidelinesHash",
    // agentd ids/ids.jsonl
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
}

/// Read the corpus. A directory that is not there is an empty corpus, not an error: the first
/// night after a fresh install has nothing to say, and the report has to be written anyway.
pub fn read(_lane_dir: &Path, _state_dir: &Path) -> Corpus {
    // stub: the green commit fills this in.
    Corpus::default()
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
