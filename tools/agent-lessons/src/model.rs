//! What the nightly is allowed to know (LA-C085).
//!
//! Every field of every type in here is metadata: a state token, a count, an identifier, a
//! timestamp, an exit code, a lane name. There is deliberately no field that could hold a message,
//! a prompt, a transcript line, a diff, a file path from a workspace or a note — the types have no
//! place to put one, which is what keeps `src/input.rs` honest: it can only build these.
//!
//! `docs/design/agent-lessons.md` lists the same fields against the JSON keys they come from.

use crate::time::Secs;

/// Which store told us about a run. A run can be in one, the other, or both: `lane` keeps its own
/// `status.json` per run directory, agentd keeps its own copy of the fields it read in
/// `work/jobs.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Only a `status.json` under the lane run root.
    Lane,
    /// Only a row of agentd's `work/jobs.json`.
    Agentd,
    /// Both, joined on the lane run id.
    Both,
}

/// One run, as far as the records describe it. Absent is not zero: a count that no record carried
/// is `None`, and the report says "not recorded" instead of inventing it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Run {
    /// The lane's run id (`la-r193-nightly-job`), the key that joins the two stores.
    pub lane_run_id: String,
    /// The id the ledger issued for the run (`LA-R193`), the key into the id store.
    pub run_id: Option<String>,
    /// The change the run works for (`LA-C085`).
    pub change: Option<String>,
    /// The lead that owns it (`LA`, `CO`, …) — or `direct:<owner>` for a run nobody claimed.
    pub lead: Option<String>,
    pub source: Option<Source>,
    /// The state as one of the tokens `lucina-agents` knows. `None` when no record said.
    pub state: Option<String>,
    /// The state string the record carried, before it was matched: what an unknown state looked like.
    pub raw_state: Option<String>,
    /// A state no record of this run's schema is allowed to say. Counted, never dropped.
    pub unknown_state: bool,
    /// The lane that ran it (`final_lane`, falling back to the last attempt's lane).
    pub lane: Option<String>,
    pub model: Option<String>,

    // Retries: `lane` records one entry per attempt, and no retry count anywhere.
    pub attempts: usize,
    pub attempts_ok: usize,
    pub attempts_quota: usize,
    pub attempts_unavailable: usize,
    pub attempts_failed: usize,
    pub attempts_other: usize,
    /// `cooldowns` entries: lanes that were put away and retried elsewhere.
    pub cooldowns: usize,

    // The verify step the run ended with.
    pub verify_ran: bool,
    pub verify_exit: Option<i64>,
    pub verify_timed_out: bool,

    // The diff gate. `refused` is its own flag; the two counts are how many refusals and waivers
    // the report held. Which rule refused is a rule name, not content.
    pub diffgate_ran: bool,
    pub diffgate_refused: bool,
    pub refusal_events: usize,
    pub waivers: usize,

    // The workspace at the end.
    pub dirty_files: usize,
    /// `dirty_baseline.paths`: what was already dirty when the run started.
    pub dirty_baseline: usize,

    /// A run that reported done and left nothing behind (no commit, no expected file).
    pub empty: bool,
    pub runner_lost: bool,
    pub lane_lost: bool,
    /// Consecutive `lane status` answers agentd could not read.
    pub status_errors: usize,
    pub queue_position: Option<u64>,

    // Times, all of them read out of a record.
    pub created: Option<Secs>,
    pub updated: Option<Secs>,
    pub ended: Option<Secs>,
    pub started_at: Option<Secs>,
    pub accepted_at: Option<Secs>,
    pub dismissed_at: Option<Secs>,

    /// The guideline version the run carried, if any record carried one. Nothing does today:
    /// see the design note, "What it cannot say".
    pub guideline: Option<String>,
}

impl Run {
    /// A run the nightly has numbers for: a state was reached, or an attempt was made, or the
    /// record said it was empty. A `running` run counts — its retries are already visible.
    pub fn terminal(&self) -> bool {
        !matches!(
            self.state.as_deref(),
            Some("starting") | Some("queued") | Some("running") | None
        )
    }

    /// The time the run began: the ledger's own `started` row when there is one, since that is the
    /// moment the run was issued, and `created` when there is not.
    pub fn begun(&self) -> Option<Secs> {
        self.started_at.or(self.created)
    }

    /// The time the run finished. Only a run that ended has one: a `running` run's `updated` is the
    /// last thing `lane` wrote about it and not a closing time, and an accepted time belongs to `M11`.
    pub fn closed(&self) -> Option<Secs> {
        if !self.terminal() {
            return None;
        }
        self.ended.or(self.updated)
    }

    /// How long the run took, when two of its own timestamps bound it.
    pub fn duration(&self) -> Option<i64> {
        crate::time::elapsed(self.begun(), self.closed())
    }

    /// From the ledger row that opened the run to the row that settled it.
    pub fn settle_lag(&self) -> Option<i64> {
        crate::time::elapsed(self.started_at, self.accepted_at.or(self.dismissed_at))
    }

    /// A run the daemon started. `lane` writes no guideline version and never will, so only these
    /// are asked whether they carry one (M15, LA-C087).
    pub fn daemon(&self) -> bool {
        matches!(self.source, Some(Source::Agentd) | Some(Source::Both))
    }

    /// `reported_done` that nobody answered: a run that says it is finished, with no `accepted` and
    /// no `dismissed` row behind it.
    pub fn unanswered(&self) -> bool {
        matches!(self.state.as_deref(), Some("done"))
            && self.accepted_at.is_none()
            && self.dismissed_at.is_none()
    }
}

/// Everything the id store says about one id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ledger {
    pub id: String,
    pub kind: String,
    pub rows: usize,
    /// The state of the last row written for it.
    pub latest: String,
    pub started_at: Option<Secs>,
    pub accepted_at: Option<Secs>,
    pub dismissed_at: Option<Secs>,
    /// Rows the ledger rules did not allow, kept verbatim by the store: counted, never read.
    pub annotations: usize,
}

/// A record the nightly could not use. Says which file and what was wrong, in tokens only: never
/// what the file said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// Which record, named by its own directory or file name (`lane/la-r114-broken`,
    /// `state/work/jobs.json`), never by a full path.
    pub record: String,
    /// One of: `no status.json`, `unreadable`, `not json`, `not an object`, `blank`, `bad line`.
    pub what: &'static str,
}

/// The counts the report and the thresholds are read from. One field per number the brief names.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metrics {
    /// `YYYY-MM-DD`, the day the report speaks for.
    pub date: String,
    /// First day of the window, `date - window_days + 1`.
    pub window_from: String,
    pub window_days: i64,

    // M1 — the corpus.
    pub lane_runs_read: usize,
    pub jobs_read: usize,
    pub id_rows_read: usize,
    pub id_rows_unreadable: usize,
    pub id_rows_blank: usize,
    pub id_rows_run: usize,
    pub ledger_ids: usize,
    pub annotations: usize,
    /// Runs whose record came from one store only, and runs whose record both stores gave.
    pub lane_only: usize,
    pub both: usize,
    pub agentd_only: usize,
    /// Fields the two stores disagreed about, for one run. A number, not a judgement.
    pub conflicts: usize,
    pub runs: usize,
    pub runs_outside_window: usize,
    pub problems: Vec<Problem>,

    // M2 — how the runs ended.
    pub outcomes: Vec<(String, usize)>,

    // M3 — retries.
    pub multi_attempt: usize,
    pub max_attempts: usize,
    pub attempts_total: usize,
    pub cooldown_runs: usize,

    // M4 and M5 — the runs that produced nothing, and the ones that needed one go.
    pub empty_runs: usize,
    pub single_attempt: usize,

    // M6 — refusals.
    pub gate_runs: usize,
    pub refused_runs: usize,
    pub refusal_events: usize,
    pub waivers: usize,

    // M7 — the workspace left dirty.
    pub dirty_runs: usize,
    pub dirty_files_total: usize,
    pub started_dirty: usize,

    // M8 — the runs nobody answered.
    pub done_total: usize,
    pub unanswered: usize,
    pub unanswered_ids: Vec<String>,
    pub unanswered_days_max: Option<i64>,
    pub answered: usize,

    // M9 — quota, and the machinery that could not be reached.
    pub exhausted: usize,
    pub dirty_after_quota: usize,
    pub quota_attempts: usize,
    pub no_lane_left: usize,
    pub status_error_runs: usize,

    // M10 — verify.
    pub verify_ran: usize,
    pub verify_failed: usize,
    pub verify_timeouts: usize,

    // M11 and M12 — the two lags, when timestamps allow them.
    pub settle_measured: usize,
    pub settle_median: Option<i64>,
    pub settle_max: Option<i64>,
    pub duration_measured: usize,
    pub duration_median: Option<i64>,
    pub duration_max: Option<i64>,
    /// Runs that hold no two timestamps to bound them: printed as not recorded, never guessed.
    pub unmeasured: usize,

    // M13 and M14 — the same numbers per lane and per lead.
    pub per_lane: Vec<Slice>,
    pub per_lead: Vec<Slice>,
    /// M-rows of one run each, in the order the report prints them: every run in the window.
    pub run_rows: Vec<RunRow>,

    /// The newest timestamp any record carried: where the day the report speaks for came from.
    pub newest: Option<Secs>,
    // M15 — guideline versions, counted over the runs the daemon started. `lane` writes no version
    // field, so a lane-only run is not a run whose version is missing: its denominator is 0.
    pub guideline_versions: Vec<(String, usize)>,
    pub guideline_known: usize,
    /// The runs in the window that agentd's store knows: the only ones a version is written on.
    pub daemon_runs: usize,

    /// The M-numbers the data cannot give today. Printed as such, and one of the proposals.
    pub not_recorded: Vec<&'static str>,
}

/// One run as the report's per-run line prints it: the same fields `Run` holds, kept in the
/// metrics because the report is built from metrics and nothing else.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunRow {
    pub id: String,
    pub lead: String,
    pub lane: String,
    pub outcome: String,
    pub attempts: usize,
    pub verify_ran: bool,
    pub verify_exit: Option<i64>,
    pub dirty_files: usize,
    /// `accepted`, `dismissed`, or `open` for a run nobody answered.
    pub answer: String,
    pub duration: Option<i64>,
}

/// The same numbers cut one way: by lane name, or by lead.
#[derive(Debug, Clone, PartialEq)]
pub struct Slice {
    pub name: String,
    pub runs: usize,
    pub verify_failed: usize,
    pub exhausted: usize,
    pub empty: usize,
    pub refused: usize,
    pub dirty: usize,
    pub unanswered: usize,
    pub multi_attempt: usize,
    pub duration_median: Option<i64>,
    pub settle_median: Option<i64>,
    /// The worst outcome share of the slice, and which outcome it was.
    pub worst: Option<(String, usize)>,
}

/// A finding the report raises, with the threshold that let it through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Threshold {
    pub code: &'static str,
    pub what: &'static str,
    /// What the corpus measured, as the report prints it.
    pub value: String,
    /// What it had to reach to be raised.
    pub limit: String,
    pub fired: bool,
    /// The `proposals/<slug>` directory it writes, when it fires.
    pub slug: &'static str,
}

/// A proposal: text for a human, and the rows that back it. It carries no change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub slug: String,
    pub title: String,
    /// The threshold codes that fired into this one proposal.
    pub codes: Vec<&'static str>,
    /// `what` — one change a human could decide on.
    pub what: Vec<String>,
    /// `measured` — the numbers, each one repeated from the report.
    pub measured: Vec<String>,
    /// `alternative` — the other thing that could be done.
    pub alternative: Vec<String>,
    /// `risk` — what could go wrong if it is taken.
    pub risk: Vec<String>,
    /// `evidence/metrics.csv` rows: `<metric>,<lane or lead or ->,<count>` — never a sentence.
    pub evidence: Vec<String>,
    /// `check.md` — how the owner would know the proposal worked.
    pub check: Vec<String>,
}

/// What a number that the data cannot give is printed as.
pub const NOT_RECORDED: &str = "not recorded";

#[cfg(test)]
mod tests {
    use super::*;

    fn run(state: Option<&str>) -> Run {
        Run {
            lane_run_id: "la-r193-x".into(),
            state: state.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn only_the_daemon_is_asked_for_a_guideline_version() {
        for source in [Some(Source::Agentd), Some(Source::Both)] {
            assert!(
                Run {
                    source,
                    ..Default::default()
                }
                .daemon(),
                "a run {source:?} is one the daemon started"
            );
        }
        assert!(
            !Run {
                source: Some(Source::Lane),
                ..Default::default()
            }
            .daemon(),
            "a lane run carries no version by design, so it is not asked for one"
        );
        assert!(
            !Run {
                source: None,
                ..Default::default()
            }
            .daemon(),
            "a run with no store behind it is not a daemon run"
        );
    }

    #[test]
    fn a_run_that_has_not_ended_is_not_terminal() {
        for open in ["starting", "queued", "running"] {
            assert!(!run(Some(open)).terminal(), "{open} is open");
        }
        assert!(
            !run(None).terminal(),
            "a state nobody wrote is not an ending"
        );
        for closed in ["done", "verified", "verify_failed", "lost", "ended_empty"] {
            assert!(run(Some(closed)).terminal(), "{closed} is closed");
        }
    }

    #[test]
    fn a_reported_done_without_an_answer_is_unanswered() {
        let mut done = run(Some("done"));
        assert!(done.unanswered());
        done.accepted_at = Some(1_764_500_000);
        assert!(!done.unanswered(), "accepted is an answer");
        let mut dismissed = run(Some("done"));
        dismissed.dismissed_at = Some(1_764_500_000);
        assert!(!dismissed.unanswered(), "dismissed is an answer too");
        let verified = run(Some("verified"));
        assert!(!verified.unanswered(), "a verified run needs no answer");
    }

    #[test]
    fn times_come_from_whichever_record_has_them() {
        let mut r = run(Some("verified"));
        assert_eq!(r.duration(), None);
        r.created = Some(100);
        r.updated = Some(180);
        assert_eq!(r.duration(), Some(80));
        r.ended = Some(280);
        assert_eq!(
            r.duration(),
            Some(180),
            "an ended time wins over an updated one"
        );
        r.started_at = Some(50);
        r.accepted_at = Some(650);
        assert_eq!(r.settle_lag(), Some(600));
        assert_eq!(
            r.begun(),
            Some(50),
            "the ledger row is earlier than the created field"
        );
        assert_eq!(r.duration(), Some(230), "…and so it bounds the run");
    }
}
