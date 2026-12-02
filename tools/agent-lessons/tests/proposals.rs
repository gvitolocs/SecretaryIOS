//! What the night proposes (LA-C085): the thresholds, the packages they raise, and the
//! promise that a proposal is text and nothing more.

mod support;

use support::*;

fn raised() -> (World, String) {
    let w = world("corpus");
    let _run = nightly(&w, &["--date", DATE]);
    let text = report(&w);
    (w, text)
}

#[test]
fn a_night_that_crossed_a_line_exits_loudly() {
    let w = world("corpus");
    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(
        run.code, 1,
        "proposals were raised and the exit code said otherwise: {}",
        run.stderr
    );
    assert!(
        has(&run.stdout, "proposal") || has(&run.stdout, "Proposal"),
        "the run says nothing about what it raised: {:?}",
        run.stdout
    );
}

#[test]
fn every_fired_threshold_has_its_line_and_a_package() {
    let (w, r) = raised();
    for code in FIRED {
        let l = line(&r, code);
        assert!(has(l, "fired"), "{code} did not fire: {l}");
    }
    for code in QUIET {
        let l = line(&r, code);
        assert!(
            !has(l, "FIRED"),
            "{code} was quiet and the report says otherwise: {l}"
        );
        assert!(has(l, "quiet"), "{code} is not marked quiet: {l}");
    }
    let got = proposals(&w);
    assert_eq!(
        got,
        PROPOSAL_SLUGS.to_vec(),
        "the packages written are not the ones the thresholds fire into"
    );
}

#[test]
fn a_proposal_is_a_package_of_three_files() {
    let (w, _) = raised();
    for slug in PROPOSAL_SLUGS {
        let files = proposal_files(&w, slug);
        for want in ["proposal.md", "check.md", "evidence/metrics.csv"] {
            assert!(
                files.iter().any(|f| f == want),
                "{slug} holds {files:?}, which is missing {want:?}"
            );
        }
    }
}

#[test]
fn a_proposal_says_what_alternative_and_risk_in_that_order() {
    let (w, _) = raised();
    for slug in PROPOSAL_SLUGS {
        let text = read(&w.out.join("proposals").join(slug).join("proposal.md"));
        for heading in [
            "What is proposed",
            "Measured numbers",
            "The alternative",
            "The risk",
            "How this reaches a human",
        ] {
            assert!(
                has(&text, heading),
                "{slug}/proposal.md has no {heading:?} section:\n{text}"
            );
        }
        // Numbers, not adjectives: every package repeats a measured value.
        assert!(
            has(&text, "M") && has(&text, "runs"),
            "{slug}/proposal.md carries no metric reference"
        );
        // It reaches the coordinator as a package, and the owner's rules are the coordinator's.
        assert!(
            has(&text, "coordinator"),
            "{slug}/proposal.md never says how it reaches a human"
        );
    }
}

#[test]
fn a_proposal_is_text_and_never_a_change() {
    let (w, _) = raised();
    for slug in PROPOSAL_SLUGS {
        let dir = w.out.join("proposals").join(slug);
        for f in proposal_files(&w, slug) {
            let text = read(&dir.join(&f));
            for forbidden in [
                "```diff",
                "+++ ",
                "--- a/",
                "AGENTS.md",
                "docs/agent-guidelines.md",
                "deploy/",
                ".service",
                ".timer",
                "systemctl",
                "crates/",
            ] {
                assert!(
                    !has(&text, forbidden),
                    "{slug}/{f} names {forbidden:?}, which a proposal must never do:\n{text}"
                );
            }
            assert!(!has(&f, ".patch"), "{slug} wrote a patch file");
        }
        assert!(
            !has(slug, "patch"),
            "a proposal slug cannot be about applying anything: {slug}"
        );
    }
    // Nothing in the whole output tree is a diff, a script or a unit.
    for f in list(&w.out) {
        for forbidden in [".diff", ".patch", ".sh", ".service", ".timer", ".py"] {
            assert!(!f.ends_with(forbidden), "the nightly wrote {f}");
        }
    }
}

#[test]
fn evidence_is_metric_rows_and_never_a_sentence_from_a_run() {
    let (w, _) = raised();
    for slug in PROPOSAL_SLUGS {
        let text = read(
            &w.out
                .join("proposals")
                .join(slug)
                .join("evidence/metrics.csv"),
        );
        assert!(
            text.starts_with("metric,"),
            "{slug}/evidence/metrics.csv does not start with a metric header:\n{text}"
        );
        for line in text.lines().skip(1) {
            let fields = line.split(',').count();
            assert!(
                fields >= 3,
                "{slug}: an evidence row is not metric,scope,count -> {line:?}"
            );
            assert!(
                !has(line, "CANARY"),
                "{slug} put a run's own words into its evidence"
            );
        }
        assert!(
            text.lines().count() >= 2,
            "{slug} raised a proposal with no evidence"
        );
    }
}

#[test]
fn a_check_file_tells_the_owner_how_to_see_it_worked() {
    let (w, _) = raised();
    for slug in PROPOSAL_SLUGS {
        let text = read(&w.out.join("proposals").join(slug).join("check.md"));
        assert!(
            has(&text, "agent-lessons"),
            "{slug}/check.md does not say what to re-run"
        );
        assert!(
            has(&text, "not") && (has(&text, "apply") || has(&text, "changed")),
            "{slug}/check.md never says what must not happen: {text}"
        );
    }
}

#[test]
fn the_report_lists_what_it_raised() {
    let (_w, r) = raised();
    for slug in PROPOSAL_SLUGS {
        assert!(
            has(&r, slug),
            "the report does not list the proposal {slug}"
        );
    }
    assert!(has(&r, "stale"), "the report never mentions stale packages");
}

#[test]
fn t11_measures_nothing_real_and_raises_no_proposal() {
    // A work job is a lane run: the 330 rows of a real night carry no version and never will, so
    // the coverage cannot be read from them. T11 stays in the report and fires on no night.
    let (w, r) = raised();
    let l = line(&r, "T11");
    assert!(
        has(l, "quiet"),
        "T11 fired on records that cannot carry a version: {l}"
    );
    assert!(
        has(l, "agent record"),
        "T11 never says which records it waits for: {l}"
    );
    assert!(
        !proposals(&w).contains(&"the-guideline-version-is-not-recorded".to_string()),
        "the guideline package was written from rows that hold no version: {:?}",
        proposals(&w)
    );
    assert!(
        !has(&r, "the-guideline-version-is-not-recorded"),
        "the report still points at a guideline package the night never raised"
    );
}

#[test]
fn a_night_that_read_a_version_raises_no_guideline_proposal_either() {
    // The fixture rows that spell the field both ways are read and named, and are still not the
    // agent records the metric would need.
    let v = world("corpus-versioned");
    let run = nightly(&v, &["--date", DATE]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        proposals(&v).is_empty(),
        "a night under the floor raised packages: {:?}",
        proposals(&v)
    );
    let (_w, r) = raised();
    assert!(
        has(line(&r, "M15"), GUIDELINE_NOT_MEASURED),
        "the metric line no longer admits it is not measured: {}",
        line(&r, "M15")
    );
}

#[test]
fn a_night_of_lane_runs_alone_raises_no_guideline_proposal() {
    // Every run of this night is a lane run, and the version lives on agent records: nothing here
    // is missing, nothing here is measured (LA-C087).
    let v = world(LANE_ONLY_CORPUS);
    let run = nightly(&v, &["--date", DATE]);
    let text = read(&v.out.join(format!("report-{DATE}.md")));
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    let l = line(&text, "T11");
    assert!(
        has(l, "quiet") && has(l, "agent record"),
        "a night of lane runs was judged on a version it cannot hold: {l}"
    );
    assert_eq!(
        proposals(&v),
        vec!["numbers-the-records-do-not-hold".to_string()],
        "a lane-only night wrote packages beyond the one it crossed"
    );
}

#[test]
fn a_corpus_too_small_to_say_anything_raises_nothing() {
    let v = world("corpus-versioned");
    let run = nightly(&v, &["--date", DATE]);
    assert_eq!(run.code, 0, "a small night must be quiet: {}", run.stderr);
    assert!(
        proposals(&v).is_empty(),
        "four runs raised proposals: {:?}",
        proposals(&v)
    );
    let text = read(&v.out.join(format!("report-{DATE}.md")));
    assert!(
        has(&text, "nothing crossed"),
        "the report hides that it raised nothing"
    );
}

#[test]
fn an_empty_input_still_writes_a_report() {
    let v = world("corpus");
    let run = bare(&[
        "--lane-dir",
        v.root.join("nowhere-lane").to_str().unwrap(),
        "--state-dir",
        v.root.join("nowhere-state").to_str().unwrap(),
        "--out",
        v.out.to_str().unwrap(),
        "--date",
        DATE,
    ]);
    assert_eq!(
        run.code, 0,
        "an empty corpus must not be an error: {}",
        run.stderr
    );
    let text = read(&v.out.join(format!("report-{DATE}.md")));
    assert!(
        has(&text, "no data"),
        "the report invents numbers for an empty corpus"
    );
    assert!(has(&text, "0 runs in the window"));
    assert!(
        proposals(&v).is_empty(),
        "an empty corpus raised a proposal"
    );
}

#[test]
fn a_second_run_leaves_no_stale_package_behind_when_nothing_changed() {
    let w = world("corpus");
    nightly(&w, &["--date", DATE]);
    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(run.code, 1, "the rerun lost its findings: {}", run.stderr);
    let r = report(&w);
    assert!(
        !has(&r, "stale: an-answer-takes-days") && has(&r, "stale"),
        "the rerun called its own packages stale: {r}"
    );
}

#[test]
fn a_package_that_no_longer_fires_is_named_stale_and_kept() {
    // A second night, same out dir, nothing to raise: the old packages stay, and the report says
    // it did not write them.
    let v = world("corpus-versioned");
    nightly(&v, &["--date", DATE]);
    assert!(proposals(&v).is_empty());
    let w = world("corpus");
    nightly(&w, &["--date", DATE]);
    let before = proposals(&w);
    assert!(!before.is_empty());
    // Empty the lane records under it: now nothing fires, and the packages are stale.
    let run = bare(&[
        "--lane-dir",
        v.lane.join("empty").to_str().unwrap(),
        "--state-dir",
        v.state.to_str().unwrap(),
        "--out",
        w.out.to_str().unwrap(),
        "--date",
        DATE,
    ]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let r = report(&w);
    assert!(has(&r, "stale"), "the report never mentions stale");
    assert!(
        has(&r, before[0].as_str()),
        "a stale package was dropped from the report's list"
    );
    for slug in &before {
        assert!(
            proposal_files(&w, slug).contains(&"proposal.md".to_string()),
            "the nightly deleted {slug} instead of leaving it"
        );
    }
}
