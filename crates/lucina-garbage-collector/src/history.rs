//! The audit trail: one JSON line per run, appended, never rewritten.
//!
//! A sweep that runs from a timer at 03:30 has to answer "what did it take on the 14th?" months
//! later, and a report that says nothing is the worst kind of wrong when a rebuild is missing. So a
//! run writes what it found, what it reclaimed and what failed, and keeps going when a line cannot
//! be written — an unwritable log is not a reason to skip a sweep the disk needs.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The log's file name inside the state directory.
pub const HISTORY_FILE: &str = "history.jsonl";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    /// RFC 3339, UTC.
    pub run_at: String,
    /// The disk-pressure tier the thresholds came from.
    pub tier: String,
    pub use_pct: u64,
    pub aggressive: bool,
    /// False for a dry run, which is recorded too: the scan is the thing an owner compares against.
    pub applied: bool,
    pub items: usize,
    pub bytes_reclaimed: u64,
    pub bytes_by_category: std::collections::BTreeMap<String, u64>,
    pub errors: Vec<String>,
}

impl RunRecord {
    pub fn now() -> String {
        Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    }

    pub fn run_time(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&self.run_at)
            .map(|d| d.with_timezone(&Utc))
            .ok()
    }
}

pub fn history_path(state_dir: &Path) -> PathBuf {
    state_dir.join(HISTORY_FILE)
}

/// Appends one line. Creates the state directory on first use.
pub fn append_record(state_dir: &Path, record: &RunRecord) -> Result<PathBuf> {
    let path = history_path(state_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let line = serde_json::to_string(record).context("serialising the run record")?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    // One line per run, and the line is flushed whole: a run killed mid-write must not leave a
    // record that cannot be parsed.
    writeln!(file, "{line}").with_context(|| format!("appending to {}", path.display()))?;
    file.flush().ok();
    Ok(path)
}

/// The most recent parseable record, or `None` when there is no log yet. A truncated final line is
/// skipped rather than treated as a failure.
pub fn last_record(state_dir: &Path) -> Result<Option<RunRecord>> {
    let text = match fs::read_to_string(history_path(state_dir)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e).with_context(|| format!("reading {}", history_path(state_dir).display()))
        }
    };
    for line in text.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<RunRecord>(line) {
            Ok(record) => return Ok(Some(record)),
            Err(_) => continue,
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(bytes: u64, applied: bool) -> RunRecord {
        RunRecord {
            run_at: RunRecord::now(),
            tier: "high".to_string(),
            use_pct: 84,
            aggressive: false,
            applied,
            items: 3,
            bytes_reclaimed: bytes,
            bytes_by_category: std::collections::BTreeMap::from([("tmpfs".to_string(), bytes)]),
            errors: vec![],
        }
    }

    #[test]
    fn append_then_read_last_round_trips() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        assert_eq!(last_record(&state).expect("no log yet"), None);

        let first = record(1_000, false);
        append_record(&state, &first).expect("first append");
        assert_eq!(last_record(&state).expect("read"), Some(first.clone()));

        let second = record(2_000, true);
        append_record(&state, &second).expect("second append");
        assert_eq!(last_record(&state).expect("read"), Some(second));

        let text = fs::read_to_string(history_path(&state)).expect("read raw");
        assert_eq!(
            text.lines().count(),
            2,
            "append-only, one line each: {text}"
        );
        assert!(serde_json::from_str::<RunRecord>(text.lines().next().expect("line")).is_ok());
    }

    #[test]
    fn a_trailing_partial_line_does_not_hide_the_last_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        let good = record(7, true);
        append_record(&state, &good).expect("append");
        fs::OpenOptions::new()
            .append(true)
            .open(history_path(&state))
            .expect("open")
            .write_all(b"{\"run_at\": ")
            .expect("junk");
        assert_eq!(last_record(&state).expect("read"), Some(good));
    }

    #[test]
    fn a_run_time_parses_back() {
        let r = record(1, false);
        assert!(r.run_time().is_some(), "run_at {}", r.run_at);
    }
}
