//! The numbers the night says (LA-C085): every metric the brief names, computed from the
//! fixture corpus and printed in the report.
//!
//! This is the red file: it describes what the nightly must be able to say about a night of runs.

mod support;

use support::*;

fn nightly_report() -> String {
    let w = world("corpus");
    let run = nightly(&w, &["--date", DATE]);
    // The fixture corpus crosses stated thresholds, so the night exits 1 (see tests/proposals.rs);
    // the report is written either way.
    assert_eq!(run.code, 1, "stderr was: {}", run.stderr);
    report(&w)
}

#[test]
fn the_report_speaks_for_the_day_the_newest_record_belongs_to() {
    // No --date: the newest timestamp in any record is la-r110-lambda's, on 2026-12-01.
    let w = world("corpus");
    let run = nightly(&w, &[]);
    assert_eq!(run.code, 1, "stderr was: {}", run.stderr);
    let text = read(&w.out.join(format!("report-{DATE}.md")));
    assert!(has(&text, DATE), "the report does not speak for {DATE}");
    assert!(
        has(&text, WINDOW_FROM),
        "the report does not say where its window starts ({WINDOW_FROM})"
    );
}

#[test]
fn m1_says_exactly_what_was_read() {
    let r = nightly_report();
    line_says(
        &r,
        "M1",
        &[
            "17 runs in the window",
            "11 lane-only",
            "4 in both",
            "2 agentd-only",
            "16 lane records",
            "6 agentd rows",
            "39 id rows",
            "1 unreadable",
            "2 blank",
            "1 outside the window",
            "2 records unusable",
        ],
    );
}

#[test]
fn m2_maps_every_state_to_the_one_the_code_knows() {
    let r = nightly_report();
    let l = line(&r, "M2");
    for (state, count) in OUTCOMES {
        let want = format!("{state} {count}");
        assert!(l.contains(&want), "M2 says {l:?}, not {want:?}");
    }
}

#[test]
fn m3_counts_retries_that_nobody_recorded_as_a_number() {
    let r = nightly_report();
    line_says(
        &r,
        "M3",
        &[
            "21 attempts",
            "5 runs needed more than one",
            "29%",
            "3 was the most",
            "cooldowns on 2 runs",
        ],
    );
}

#[test]
fn m4_and_m5_count_the_runs_that_produced_nothing_and_the_ones_that_landed() {
    let r = nightly_report();
    line_says(&r, "M4", &["2 of 17"]);
    line_says(&r, "M5", &["10 of 17", "59%"]);
}

#[test]
fn m6_counts_the_refusals_without_repeating_what_was_refused() {
    let r = nightly_report();
    line_says(
        &r,
        "M6",
        &["2 runs refused", "3 refusal events", "1 waiver"],
    );
}

#[test]
fn m7_sees_a_workspace_left_dirty_and_one_inherited_dirty() {
    let r = nightly_report();
    line_says(
        &r,
        "M7",
        &[
            "2 runs left the workspace dirty",
            "7 files",
            "1 run started dirty",
        ],
    );
}

#[test]
fn m8_names_the_runs_that_said_done_and_were_never_answered() {
    let r = nightly_report();
    line_says(
        &r,
        "M8",
        &["3 of the 4", "never accepted or dismissed", "11 days"],
    );
}

#[test]
fn m9_separates_quota_from_failure() {
    let r = nightly_report();
    line_says(
        &r,
        "M9",
        &["1 all_exhausted", "1 dirty_after_quota", "4 attempts"],
    );
}

#[test]
fn m10_gives_the_verify_failure_rate() {
    let r = nightly_report();
    line_says(
        &r,
        "M10",
        &["ran on 10", "failed on 2", "20%", "timed out on 1"],
    );
}

#[test]
fn m11_measures_the_time_from_start_to_an_answer_from_timestamps() {
    let r = nightly_report();
    line_says(
        &r,
        "M11",
        &["measured on 5", "median 2d 19h", "longest 3d 03h"],
    );
}

#[test]
fn m12_measures_how_long_a_run_took_and_says_when_it_cannot() {
    let r = nightly_report();
    line_says(
        &r,
        "M12",
        &["measured on 15", "median 4h 00m", "longest 14h 00m"],
    );
    // Two runs have no bounds at all: the unknown state and the one still running.
    assert!(
        has(&r, "not recorded"),
        "nothing in the report says not recorded"
    );
}

#[test]
fn m13_cuts_the_same_numbers_by_lane() {
    let r = nightly_report();
    let l = line(&r, "M13");
    for want in [
        "qwen-3-coder 6",
        "deepseek-v3 2",
        "gb-4 3",
        "claude-sonnet 2",
        "mistral-large 1",
        "(none) 3",
    ] {
        assert!(l.contains(want), "M13 says {l:?}, not {want:?}");
    }
    // The one lane where every run needed a second attempt is worth naming.
    assert!(
        l.contains("deepseek-v3 2") && has(&r, "every run retried"),
        "the report does not single out a lane whose runs all needed more than one attempt"
    );
}

#[test]
fn m14_cuts_the_same_numbers_by_lead() {
    let r = nightly_report();
    let l = line(&r, "M14");
    for want in ["LA 10", "CO 4", "LB 2", "direct:nez 1"] {
        assert!(l.contains(want), "M14 says {l:?}, not {want:?}");
    }
}

#[test]
fn m15_is_not_measured_because_the_version_is_on_a_record_this_job_never_reads() {
    let r = nightly_report();
    let l = line(&r, "M15");
    // The version lives on the agent records agentd starts. A work job is a lane run and carries
    // none, so the coverage has no denominator here: the line says it is not measured and why.
    line_says(&r, "M15", &[GUIDELINE_NOT_MEASURED, "by design"]);
    for never in [
        "0 of 6",
        "0 of 17",
        "0 of 330",
        "of the runs the daemon started",
    ] {
        assert!(
            !has(l, never),
            "M15 measured the version against rows that cannot carry it ({never:?}): {l}"
        );
    }

    // A record that does carry a version is named as a field read, not as coverage: the small
    // corpus has three of them and still says the number is not measured.
    let v = world("corpus-versioned");
    let run = nightly(&v, &["--date", DATE]);
    assert_eq!(run.code, 0, "stderr was: {}", run.stderr);
    let text = read(&v.out.join(format!("report-{DATE}.md")));
    line_says(
        &text,
        "M15",
        &[GUIDELINE_NOT_MEASURED, "1a2b3c4d5e6f", "9f8e7d6c5b4a"],
    );
    assert!(
        !has(line(&text, "M15"), "3 of 3"),
        "M15 called the versions it happened to read a measured coverage: {}",
        line(&text, "M15")
    );
}

#[test]
fn a_night_of_lane_runs_alone_says_the_same_thing_about_the_version() {
    // Nothing about the corpus changes the answer: no run record holds an agent's version.
    let v = world(LANE_ONLY_CORPUS);
    let run = nightly(&v, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr was: {}", run.stderr);
    let text = read(&v.out.join(format!("report-{DATE}.md")));
    line_says(&text, "M15", &[GUIDELINE_NOT_MEASURED, "agent record"]);
    line_says(
        &text,
        "M1",
        &[&format!("{LANE_ONLY_RUNS} runs in the window")],
    );
    assert_eq!(
        proposals(&v),
        vec!["numbers-the-records-do-not-hold".to_string()],
        "a lane-only night raised more than the numbers it cannot measure: {:?}",
        proposals(&v)
    );
}

#[test]
fn the_lanes_own_bookkeeping_is_not_counted_as_a_run_that_could_not_be_read() {
    // `_locks`, `_probe` and their like are `lane`'s own folders among the run directories. A real
    // run directory with no status.json is still named, and neither of these is a record at all.
    let r = nightly_report();
    for dir in ["_locks", "_probe"] {
        assert!(
            !has(&r, dir),
            "the report counted the bookkeeping directory {dir:?} as a record it could not read"
        );
    }
    line_says(&r, "M1", &["2 records unusable", "16 lane records"]);
    let unreadable: Vec<&str> = r.lines().filter(|l| l.starts_with("- lane/")).collect();
    assert!(
        unreadable
            .iter()
            .any(|l| has(l, "la-r116-rho") && has(l, "no status.json")),
        "a run directory with no status.json went unremarked: {unreadable:?}"
    );
    assert!(
        unreadable.iter().any(|l| has(l, "la-r117-sigma")),
        "a status.json that is not JSON went unremarked: {unreadable:?}"
    );
    for l in &unreadable {
        assert!(
            !l.contains('_'),
            "a bookkeeping directory was listed among the unusable records: {l}"
        );
    }
}

#[test]
fn the_report_points_at_the_one_page_the_coordinator_reads() {
    let r = nightly_report();
    assert!(
        has(&r, &format!("package-{DATE}.md")),
        "the report never names the daily package"
    );
}

#[test]
fn a_number_the_records_do_not_hold_is_printed_and_not_invented() {
    let r = nightly_report();
    let l = line(&r, "Not recorded");
    for want in ["turn", "exit code", "guideline"] {
        assert!(
            l.contains(want),
            "the not-recorded line omits {want:?}: {l}"
        );
    }
    assert!(has(&r, "not recorded"));
}

#[test]
fn every_run_in_the_window_is_listed_with_its_own_numbers() {
    let r = nightly_report();
    for id in [
        "la-r100-alpha",
        "la-r105-zeta",
        "la-r109-kappa",
        "la-r110-lambda",
        "la-r115-pi",
        "la-r118-omicron",
        "la-r119-direct",
    ] {
        assert!(has(&r, id), "the report never lists {id}");
    }
    // A run outside the window is not part of the night's numbers.
    assert!(!has(&r, "la-r090-old"), "la-r090-old is outside the window");
}

#[test]
fn the_report_says_what_it_is_and_what_it_will_never_do() {
    let r = nightly_report();
    assert!(has(&r, DATE));
    assert!(has(&r, "reports and proposes only"));
    assert!(has(&r, "never a message, a prompt, a transcript or a diff"));
    assert!(has(&r, "M1") && has(&r, "M15"));
    // What it read, and from where, so the coordinator can check the reading.
    assert!(has(&r, "metadata fields read"));
}
