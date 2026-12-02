//! The command line (LA-C085): what it takes, what it answers, and what it refuses.

mod support;

use support::*;

#[test]
fn help_is_an_answer_and_not_an_error() {
    for flag in ["--help", "-h"] {
        let run = bare(&[flag]);
        assert_eq!(run.code, 0, "{flag} exited {code}", code = run.code);
        assert!(
            has(&run.stdout, "usage:"),
            "{flag} printed no usage: {:?}",
            run.stdout
        );
        assert!(
            has(&run.stdout, "--out"),
            "{flag} does not document where output goes"
        );
    }
}

#[test]
fn a_bad_argument_is_refused_with_the_usage_line() {
    let w = world("corpus");
    for args in [
        vec!["--date", "last tuesday"],
        vec!["--date", "2026-13-01"],
        vec!["--window-days", "0"],
        vec!["--window-days", "400"],
        vec!["--window-days", "six"],
        vec!["--nope", "x"],
        vec!["--lane-dir"],
        vec!["surprise"],
    ] {
        let mut full = vec!["--lane-dir", w.lane.to_str().unwrap()];
        full.extend(args.iter().copied());
        let run = bare(&full);
        assert_eq!(run.code, 2, "{args:?} was not refused: {}", run.stdout);
        assert!(
            has(&run.stderr, "usage:"),
            "{args:?} gave no usage: {}",
            run.stderr
        );
    }
}

#[test]
fn both_flag_shapes_work() {
    let w = world("corpus");
    let a = nightly(&w, &["--date", DATE]);
    assert_eq!(a.code, 1, "stderr: {}", a.stderr);
    let b = bare(&[
        "--lane-dir",
        w.lane.to_str().unwrap(),
        "--state-dir",
        w.state.to_str().unwrap(),
        "--out",
        w.out.to_str().unwrap(),
        "--date=2026-12-01",
        "--window-days=7",
    ]);
    assert_eq!(b.code, 1, "stderr: {}", b.stderr);
    assert!(
        has(
            &read(&w.out.join(format!("report-{DATE}.md"))),
            "2026-11-25"
        ),
        "the = form did not take the window"
    );
}

#[test]
fn an_out_dir_that_does_not_exist_is_made_and_nothing_outside_it_touched() {
    let w = world("corpus");
    let deep = w.root.join("brand-new").join("deeper");
    let run = bare(&[
        "--lane-dir",
        w.lane.to_str().unwrap(),
        "--state-dir",
        w.state.to_str().unwrap(),
        "--out",
        deep.to_str().unwrap(),
        "--date",
        DATE,
    ]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    assert!(
        deep.join(format!("report-{DATE}.md")).is_file(),
        "no report under a fresh --out"
    );
}

#[test]
fn an_out_dir_that_cannot_be_written_is_said_so_in_words() {
    let w = world("corpus");
    let blocked = w.root.join("locked");
    std::fs::create_dir_all(&blocked).unwrap();
    std::fs::set_permissions(
        &blocked,
        std::os::unix::fs::PermissionsExt::from_mode(0o500),
    )
    .unwrap();
    let run = bare(&[
        "--lane-dir",
        w.lane.to_str().unwrap(),
        "--state-dir",
        w.state.to_str().unwrap(),
        "--out",
        blocked.join("nested").to_str().unwrap(),
        "--date",
        DATE,
    ]);
    std::fs::set_permissions(
        &blocked,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(run.code, 2, "an unwritable --out was not reported as one");
    assert!(
        has(&run.stderr, "cannot write"),
        "it said something else: {:?}",
        run.stderr
    );
    assert!(
        !has(&run.stdout, "# Lucina"),
        "it wrote a report to stdout instead"
    );
}

#[test]
fn the_date_decides_which_night_a_run_belongs_to() {
    // The same corpus, a month earlier: nothing is in the window but the records still read.
    let w = world("corpus");
    let run = nightly(&w, &["--date", "2026-11-01"]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let text = read(&w.out.join("report-2026-11-01.md"));
    assert!(
        has(&text, "0 runs in the window"),
        "an old night has runs in it?"
    );
    assert!(has(&text, "2026-10-19"), "the window line is wrong");
}

#[test]
fn it_needs_no_arguments_to_tell_you_what_it_would_read() {
    let run = bare(&["--help"]);
    assert!(
        has(&run.stdout, "/home/nez/scratch/offload/lane"),
        "no default lane dir"
    );
    assert!(has(&run.stdout, "lucina-agentd"), "no default state dir");
    assert!(
        has(&run.stdout, "/home/nez/scratch/agent-lessons"),
        "no default out dir"
    );
}

#[test]
fn a_missing_input_directory_is_a_quiet_empty_not_a_crash() {
    let w = world("corpus");
    let run = bare(&[
        "--lane-dir",
        w.root.join("nothing").to_str().unwrap(),
        "--state-dir",
        w.root.join("nothing-either").to_str().unwrap(),
        "--out",
        w.out.to_str().unwrap(),
        "--date",
        DATE,
    ]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(w.out.join(format!("report-{DATE}.md")).is_file());
}
