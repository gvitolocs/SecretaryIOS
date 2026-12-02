//! The numbers of the nightly (LA-C085).
//!
//! Every M-number the brief names, computed from the records and from nothing else. A number the
//! data cannot give — a turn count, a duration for a run that never wrote a timestamp, the guideline
//! version of a run, which is written on records this job does not read — is left `None` and printed
//! as `not recorded`. The module never receives a clock, a random source or an environment value, so
//! the same corpus gives the same numbers every time it is read.

use std::collections::BTreeMap;

use crate::input::Corpus;
use crate::model::{Metrics, Run, RunRow, Slice};
use crate::time::{self, Secs};

/// The day a report with no records at all falls back to.
pub const NO_DATA: &str = "no data";

/// The lane or lead a run has no record of.
pub const NOTHING: &str = "(none)";

/// What M15 reads, today and until something feeds it agent records: `agents.db`'s `guidelines_hash`
/// is written on the agent record agentd starts, and a row of `work/jobs.json` — a lane run — never
/// carries one (LA-C087).
pub const GUIDELINE_NOT_MEASURED: &str = "not measured: agent records are not read by this job";

/// The same thing in the words the not-recorded list uses.
pub const GUIDELINE_NOT_RECORDED: &str = "guideline: not measured, because agent records are not \
                                          read by this job";

/// The median of a list of whole seconds, rounded to the second: the middle value, or the mean of
/// the two middles. `None` for an empty list, which is a number the records do not hold.
pub fn median(values: &[i64]) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        // The mean of the two middle values, rounded half up.
        Some((sorted[mid - 1] + sorted[mid] + 1) / 2)
    }
}

/// `x of y` as a whole percent, rounded half up: five runs in seventeen is 29%, not 29.41176%.
pub fn pct(part: usize, whole: usize) -> Option<String> {
    if whole == 0 {
        return None;
    }
    Some(format!("{}%", (part * 100 + whole / 2) / whole))
}

/// A span of seconds as the report prints it, or `not recorded` when no two timestamps bound it.
pub fn dur(secs: Option<i64>) -> String {
    match secs {
        Some(s) => time::span(s),
        None => crate::model::NOT_RECORDED.to_string(),
    }
}

/// Which day a timestamp falls on, as a whole number: two days apart are two apart, whatever the
/// calendar calls them.
fn day_index(secs: Secs) -> i64 {
    secs.div_euclid(time::SECS_PER_DAY)
}

fn midnight(date: &str) -> Option<i64> {
    time::parse_utc(&format!("{date}T00:00:00Z")).map(day_index)
}

/// The newest timestamp any record carried: the day the report speaks for when no `--date` was
/// given. The nightly never asks the host, so this is the only way it can learn the date.
fn newest(corpus: &Corpus) -> Option<Secs> {
    let mut best: Option<Secs> = None;
    let mut note = |at: Option<Secs>| {
        if let Some(t) = at {
            best = Some(best.map_or(t, |b| b.max(t)));
        }
    };
    for run in &corpus.runs {
        note(run.created);
        note(run.updated);
        note(run.ended);
        note(run.started_at);
        note(run.accepted_at);
        note(run.dismissed_at);
    }
    for entry in corpus.ledger.values() {
        note(entry.started_at);
        note(entry.accepted_at);
        note(entry.dismissed_at);
    }
    best
}

/// The state a run is reported under: the token `lucina-agents` uses, `unknown` for a state no
/// record of this schema is allowed to say, and `no state` for a record that said nothing.
pub fn outcome(run: &Run) -> String {
    match run.state.as_deref() {
        Some(state) => state.to_string(),
        None if run.unknown_state => "unknown".to_string(),
        None => "no state".to_string(),
    }
}

fn counts(rows: impl Iterator<Item = String>) -> Vec<(String, usize)> {
    let mut map: BTreeMap<String, usize> = BTreeMap::new();
    for row in rows {
        *map.entry(row).or_insert(0) += 1;
    }
    let mut out: Vec<(String, usize)> = map.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// The same numbers cut by one field of the records: which lane ran the work, or which lead owned
/// it. A slice is printed whether or not it looks bad — the owner has to be able to see the quiet
/// lanes too, or a table of complaints is all there is.
fn slice(name: String, group: &[&Run]) -> Slice {
    let of = |pred: fn(&Run) -> bool| group.iter().filter(|r| pred(r)).count();
    let durations: Vec<i64> = group.iter().filter_map(|r| r.duration()).collect();
    let settles: Vec<i64> = group.iter().filter_map(|r| r.settle_lag()).collect();
    let outcomes = counts(group.iter().map(|r| outcome(r)));
    Slice {
        name,
        runs: group.len(),
        verify_failed: of(|r| r.verify_ran && r.verify_exit.is_some_and(|e| e != 0)),
        exhausted: of(|r| {
            matches!(
                r.state.as_deref(),
                Some("exhausted") | Some("dirty_after_quota")
            )
        }),
        empty: of(|r| r.empty),
        refused: of(|r| r.diffgate_refused),
        dirty: of(|r| r.dirty_files > 0),
        unanswered: of(Run::unanswered),
        multi_attempt: of(|r| r.attempts > 1),
        duration_median: median(&durations),
        settle_median: median(&settles),
        worst: outcomes.first().cloned(),
    }
}

/// Compute the numbers for `date` (`YYYY-MM-DD`) over `window_days` days ending there. With no
/// date given, the newest timestamp in the corpus is the day: the nightly describes what it read,
/// not what the host thinks the time is.
pub fn compute(corpus: &Corpus, date: Option<&str>, window_days: i64) -> Metrics {
    let newest = newest(corpus);
    let given = date
        .filter(|d| time::parse_date(d).is_some())
        .map(str::to_string);
    let day = given
        .or_else(|| newest.map(time::day_of))
        .unwrap_or_else(|| NO_DATA.to_string());
    let window_from =
        time::days_before(&day, window_days - 1).unwrap_or_else(|| NO_DATA.to_string());

    let mut in_window: Vec<&Run> = Vec::new();
    let mut outside = 0usize;
    for run in &corpus.runs {
        match run.begun().or(run.updated).or(run.ended) {
            Some(at) => {
                let at = time::day_of(at);
                if at >= window_from && at <= day {
                    in_window.push(run);
                } else {
                    outside += 1;
                }
            }
            // A record with no time in it cannot be placed outside the night it was read from.
            None => in_window.push(run),
        }
    }

    let runs = in_window.len();
    let of = |pred: fn(&Run) -> bool| in_window.iter().filter(|r| pred(r)).count();
    let sum = |pred: fn(&Run) -> usize| in_window.iter().map(|r| pred(r)).sum::<usize>();

    let outcomes = counts(in_window.iter().map(|r| outcome(r)));

    let durations: Vec<i64> = in_window.iter().filter_map(|r| r.duration()).collect();
    let settles: Vec<i64> = in_window.iter().filter_map(|r| r.settle_lag()).collect();

    let done: Vec<&&Run> = in_window.iter().filter(|r| r.unanswered()).collect();
    let unanswered_days = done
        .iter()
        .filter_map(|r| {
            let closed = r.closed().or(r.begun())?;
            midnight(&day).map(|now| now - day_index(closed))
        })
        .max();

    let mut by_lane: BTreeMap<String, Vec<&Run>> = BTreeMap::new();
    let mut by_lead: BTreeMap<String, Vec<&Run>> = BTreeMap::new();
    for run in &in_window {
        by_lane
            .entry(run.lane.clone().unwrap_or_else(|| NOTHING.to_string()))
            .or_default()
            .push(run);
        by_lead
            .entry(run.lead.clone().unwrap_or_else(|| NOTHING.to_string()))
            .or_default()
            .push(run);
    }
    let slices = |map: BTreeMap<String, Vec<&Run>>| {
        let mut out: Vec<Slice> = map
            .into_iter()
            .map(|(name, group)| slice(name, &group))
            .collect();
        out.sort_by(|a, b| b.runs.cmp(&a.runs).then_with(|| a.name.cmp(&b.name)));
        out
    };

    // A record that carries a version is named, and it is not a coverage: the version an agent
    // worked from is written on the agent records, which this job reads no part of (LA-C087).
    let mut versions: BTreeMap<String, usize> = BTreeMap::new();
    for run in &in_window {
        if let Some(hash) = &run.guideline {
            *versions.entry(hash.clone()).or_insert(0) += 1;
        }
    }

    let annotations: usize = corpus.ledger.values().map(|l| l.annotations).sum();

    let run_rows: Vec<RunRow> = in_window
        .iter()
        .map(|r| RunRow {
            id: r.lane_run_id.clone(),
            lead: r.lead.clone().unwrap_or_else(|| NOTHING.to_string()),
            lane: r.lane.clone().unwrap_or_else(|| NOTHING.to_string()),
            outcome: outcome(r),
            attempts: r.attempts,
            verify_ran: r.verify_ran,
            verify_exit: r.verify_exit,
            dirty_files: r.dirty_files,
            answer: if r.accepted_at.is_some() {
                "accepted"
            } else if r.dismissed_at.is_some() {
                "dismissed"
            } else {
                "open"
            }
            .to_string(),
            duration: r.duration(),
        })
        .collect();

    let mut not_recorded = vec![
        "turn counts: no record says how many turns a run took, only how many attempts",
        "exit code: not recorded for a verify step that never ran",
    ];
    not_recorded.push(GUIDELINE_NOT_RECORDED);

    Metrics {
        date: day,
        window_from,
        window_days,
        lane_runs_read: corpus.lane_runs_read,
        jobs_read: corpus.jobs_read,
        id_rows_read: corpus.id_rows_read,
        id_rows_unreadable: corpus.id_rows_unreadable,
        id_rows_blank: corpus.id_rows_blank,
        id_rows_run: corpus.id_rows_run,
        ledger_ids: corpus.ledger.len(),
        annotations,
        lane_only: of(|r| r.source == Some(crate::model::Source::Lane)),
        both: of(|r| r.source == Some(crate::model::Source::Both)),
        agentd_only: of(|r| r.source == Some(crate::model::Source::Agentd)),
        conflicts: corpus.conflicts,
        runs,
        runs_outside_window: outside,
        problems: corpus.problems.clone(),
        outcomes,
        multi_attempt: of(|r| r.attempts > 1),
        max_attempts: in_window.iter().map(|r| r.attempts).max().unwrap_or(0),
        attempts_total: sum(|r| r.attempts),
        cooldown_runs: of(|r| r.cooldowns > 0),
        empty_runs: of(|r| r.empty),
        single_attempt: of(|r| r.attempts == 1),
        gate_runs: of(|r| r.diffgate_ran),
        refused_runs: of(|r| r.diffgate_refused),
        refusal_events: sum(|r| r.refusal_events),
        waivers: sum(|r| r.waivers),
        dirty_runs: of(|r| r.dirty_files > 0),
        dirty_files_total: sum(|r| r.dirty_files),
        started_dirty: of(|r| r.dirty_baseline > 0),
        done_total: of(|r| r.state.as_deref() == Some("done")),
        unanswered: done.len(),
        unanswered_ids: done.iter().map(|r| r.lane_run_id.clone()).collect(),
        unanswered_days_max: unanswered_days,
        answered: of(|r| r.accepted_at.is_some() || r.dismissed_at.is_some()),
        exhausted: of(|r| r.state.as_deref() == Some("exhausted")),
        dirty_after_quota: of(|r| r.state.as_deref() == Some("dirty_after_quota")),
        quota_attempts: sum(|r| r.attempts_quota + r.attempts_unavailable),
        no_lane_left: of(|r| {
            r.attempts > 0 && r.attempts_quota + r.attempts_unavailable == r.attempts
        }),
        status_error_runs: of(|r| r.status_errors > 0),
        verify_ran: of(|r| r.verify_ran),
        verify_failed: of(|r| r.verify_ran && r.verify_exit.is_some_and(|e| e != 0)),
        verify_timeouts: of(|r| r.verify_timed_out),
        settle_measured: settles.len(),
        settle_median: median(&settles),
        settle_max: settles.iter().max().copied(),
        duration_measured: durations.len(),
        duration_median: median(&durations),
        duration_max: durations.iter().max().copied(),
        unmeasured: runs - durations.len(),
        per_lane: slices(by_lane),
        per_lead: slices(by_lead),
        run_rows,
        newest,
        guideline_versions: versions.into_iter().collect(),
        guideline_known: of(|r| r.guideline.is_some()),
        not_recorded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_median_of_whole_numbers_needs_a_grammar_of_its_own() {
        // The green commit makes these hold; they are here so it cannot get them wrong quietly.
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[10]), Some(10));
        assert_eq!(median(&[10, 20]), Some(15));
        assert_eq!(median(&[30, 10, 20]), Some(20));
        assert_eq!(median(&[5, 5, 100]), Some(5));
    }

    #[test]
    fn a_rate_is_said_as_a_whole_percent_and_never_divided_by_zero() {
        assert_eq!(pct(5, 17).as_deref(), Some("29%"));
        assert_eq!(pct(10, 17).as_deref(), Some("59%"));
        assert_eq!(pct(2, 10).as_deref(), Some("20%"));
        assert_eq!(pct(0, 4), Some("0%".to_string()));
        assert_eq!(pct(1, 4), Some("25%".to_string()));
        assert_eq!(pct(3, 3), Some("100%".to_string()));
        assert_eq!(pct(1, 0), None);
    }

    #[test]
    fn an_unknown_state_is_its_own_outcome_and_no_state_is_another() {
        let mut run = Run {
            lane_run_id: "la-r1-x".into(),
            raw_state: Some("paused_by_hand".into()),
            unknown_state: true,
            ..Default::default()
        };
        assert_eq!(outcome(&run), "unknown");
        run.unknown_state = false;
        assert_eq!(outcome(&run), "no state");
        run.state = Some("verify_failed".into());
        assert_eq!(outcome(&run), "verify_failed");
    }

    #[test]
    fn a_version_on_a_run_record_is_a_field_read_and_never_a_measured_coverage() {
        // A work job is a lane run, and `lane` rows are lane runs: the version an agent worked from
        // is on the agent records this job does not read, so M15 has no denominator at all (LA-C087).
        let corpus = Corpus {
            runs: vec![
                Run {
                    lane_run_id: "la-r1-a".into(),
                    ..Default::default()
                },
                Run {
                    lane_run_id: "la-r2-b".into(),
                    guideline: Some("1a2b3c4d5e6f".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let m = compute(&corpus, Some("2026-12-01"), 14);
        assert_eq!(m.guideline_versions, vec![("1a2b3c4d5e6f".into(), 1)]);
        assert_eq!(
            m.guideline_known, 1,
            "the record that carried one was not counted"
        );
        assert!(
            m.not_recorded
                .iter()
                .any(|n| n.contains("guideline") && n.contains("agent record")),
            "a number this job cannot measure was not listed as such: {:?}",
            m.not_recorded
        );
        // And a night with no version on any record says the very same thing.
        let bare = compute(
            &Corpus {
                runs: vec![Run {
                    lane_run_id: "la-r3-c".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            Some("2026-12-01"),
            14,
        );
        assert!(bare.guideline_versions.is_empty() && bare.guideline_known == 0);
        assert!(
            bare.not_recorded
                .iter()
                .any(|n| n.contains("guideline") && n.contains("agent record")),
            "the empty night guessed at a coverage: {:?}",
            bare.not_recorded
        );
    }

    #[test]
    fn a_corpus_with_nothing_in_it_says_nothing_and_does_not_panic() {
        let m = compute(&Corpus::default(), None, 14);
        assert_eq!(m.date, NO_DATA);
        assert_eq!(m.window_from, NO_DATA);
        assert_eq!(m.runs, 0);
        assert_eq!(m.outcomes.len(), 0);
        assert_eq!(m.duration_median, None);
        assert_eq!(m.per_lane.len(), 0);
        assert_eq!(m.max_attempts, 0);
        assert_eq!(pct(1, m.runs), None, "a rate out of no runs");
    }

    #[test]
    fn the_window_is_the_days_ending_on_the_night_speaking_for() {
        assert_eq!(
            compute(&Corpus::default(), Some("2026-12-01"), 14).window_from,
            "2026-11-18"
        );
        assert_eq!(
            compute(&Corpus::default(), Some("2026-12-01"), 7).window_from,
            "2026-11-25"
        );
        assert_eq!(
            compute(&Corpus::default(), Some("2026-12-01"), 1).window_from,
            "2026-12-01"
        );
        // A date that is not one is not taken: the report falls back to what it read.
        assert_eq!(compute(&Corpus::default(), Some("soon"), 3).date, NO_DATA);
    }
}
