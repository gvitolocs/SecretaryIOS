//! Nothing that a run said reaches the night's output (LA-C085).
//!
//! Every free-text field of every fixture record holds `CANARY` (and a few more distinctive
//! phrases below). The nightly reads states, counts, ids, timestamps, lane names, exit codes and a
//! guideline hash — nothing else — so none of those words may appear anywhere it writes, on stdout
//! or on stderr.

mod support;

use support::*;

fn assert_clean(where_: &str, text: &str) {
    for needle in LEAK {
        assert!(
            !has(text, needle),
            "{where_} carries {needle:?}, which is something a run said and not metadata:\n{text}"
        );
    }
}

#[test]
fn no_word_a_run_wrote_survives_into_the_report() {
    let w = world("corpus");
    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    assert_clean("stdout", &run.stdout);
    assert_clean("stderr", &run.stderr);
    assert_clean("the report", &report(&w));
    for f in list(&w.out) {
        assert_clean(&f, &read(&w.out.join(&f)));
    }
}

#[test]
fn the_small_corpus_leaks_nothing_either() {
    let v = world("corpus-versioned");
    let run = nightly(&v, &["--date", DATE]);
    assert_clean("stdout", &run.stdout);
    assert_clean("stderr", &run.stderr);
    for f in list(&v.out) {
        assert_clean(&f, &read(&v.out.join(&f)));
    }
}

#[test]
fn the_lane_only_corpus_and_its_package_leak_nothing() {
    let v = world(LANE_ONLY_CORPUS);
    let run = nightly(&v, &["--date", DATE]);
    assert_clean("stdout", &run.stdout);
    assert_clean("stderr", &run.stderr);
    for f in list(&v.out) {
        assert_clean(&f, &read(&v.out.join(&f)));
    }
    assert!(
        !package(&v).is_empty(),
        "the lane-only night wrote no package to leak from"
    );
}

#[test]
fn evidence_rows_hold_numbers_ids_and_names_and_no_paths() {
    let w = world("corpus");
    nightly(&w, &["--date", DATE]);
    for slug in PROPOSAL_SLUGS {
        let csv = read(
            &w.out
                .join("proposals")
                .join(slug)
                .join("evidence/metrics.csv"),
        );
        for l in csv.lines().skip(1) {
            assert!(!has(l, "/"), "{slug} put a path in an evidence row: {l}");
            assert!(
                !has(l, "CANARY"),
                "{slug} put a sentence in an evidence row: {l}"
            );
        }
    }
}

#[test]
fn the_output_never_names_the_machine_it_ran_on() {
    let w = world("corpus");
    nightly(&w, &["--date", DATE]);
    let home = std::env::var("HOME").unwrap_or_default();
    for f in list(&w.out) {
        let text = read(&w.out.join(&f));
        if f.starts_with("proposals/") {
            assert!(!has(&text, "out/"), "{f} names its own directory");
            assert!(
                !text
                    .lines()
                    .any(|l| l.trim_start().starts_with('/') && l.contains('/')),
                "{f} holds an absolute path of its own:\n{text}"
            );
        }
        if !home.is_empty() {
            assert!(
                !has(&text, &format!("{home}/Projects")),
                "{f} leaked a checkout path from a record"
            );
        }
    }
}

#[test]
fn a_proposal_never_proposes_to_change_a_file_itself() {
    let w = world("corpus");
    nightly(&w, &["--date", DATE]);
    for slug in PROPOSAL_SLUGS {
        for f in proposal_files(&w, slug) {
            let text = read(&w.out.join("proposals").join(slug).join(&f));
            for never in [
                "I changed",
                "I have changed",
                "applied",
                "installed",
                "systemctl",
                "git apply",
                "sed -i",
                "cargo fix",
            ] {
                assert!(
                    !has(&text, never),
                    "{slug}/{f} says {never:?}: the nightly may propose, never do"
                );
            }
        }
    }
}
