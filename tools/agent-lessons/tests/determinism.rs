//! The same night twice, byte for byte (LA-C085).
//!
//! The nightly must not read a clock or the environment, must not sort by anything that moves, and
//! must not write where it was told to write into its own report. All of that shows up as: two runs
//! over one corpus give the same bytes.

mod support;

use support::*;

#[test]
fn a_second_run_over_the_same_input_writes_the_same_bytes() {
    let w = world("corpus");
    nightly(&w, &["--date", DATE]);
    let first = contents(&w.out);
    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    let second = contents(&w.out);
    assert!(!first.is_empty(), "the first run wrote nothing");
    assert_eq!(
        first.len(),
        second.len(),
        "the second run wrote a different set of files: {:?} vs {:?}",
        list(&w.out),
        first.iter().map(|(f, _)| f.clone()).collect::<Vec<_>>()
    );
    for ((a, x), (b, y)) in first.iter().zip(second.iter()) {
        assert_eq!(a, b);
        assert!(
            x == y,
            "{a} differs between the first run and the second:\n--- first ---\n{t}\n--- second ---\n{s}",
            t = String::from_utf8_lossy(x),
            s = String::from_utf8_lossy(y)
        );
    }
}

#[test]
fn the_out_directory_is_never_written_into_the_report() {
    // Same input, two different --out: identical bytes means the out path is not in them.
    let w = world("corpus");
    let a = w.root.join("out-a");
    let b = w.root.join("out-b");
    for out in [&a, &b] {
        let run = bare(&[
            "--lane-dir",
            w.lane.to_str().unwrap(),
            "--state-dir",
            w.state.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--date",
            DATE,
        ]);
        assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    }
    assert_eq!(
        contents(&a),
        contents(&b),
        "the output depends on where it was written"
    );
    assert!(
        !has(&read(&a.join(format!("report-{DATE}.md"))), "out-a"),
        "the report names its own out directory"
    );
}

#[test]
fn the_environment_changes_nothing_about_the_night() {
    let w = world("corpus");
    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    let plain = contents(&w.out);
    for (key, value) in [
        ("TZ", "Asia/Tokyo"),
        ("LC_ALL", "da_DK.UTF-8"),
        ("LUCINA_AGENT_LESSONS_OUT", "/nonexistent/elsewhere"),
        ("LANG", "C"),
    ] {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_agent-lessons"));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env(key, value)
            .arg("--lane-dir")
            .arg(&w.lane)
            .arg("--state-dir")
            .arg(&w.state)
            .arg("--out")
            .arg(&w.out)
            .arg("--date")
            .arg(DATE);
        let out = cmd.output().expect("run");
        assert_eq!(out.status.code(), Some(1), "{key} changed the exit code");
    }
    assert_eq!(
        plain,
        contents(&w.out),
        "an environment value reached the output"
    );
}

#[test]
fn a_small_corpus_is_deterministic_too() {
    let v = world("corpus-versioned");
    nightly(&v, &["--date", DATE]);
    let first = contents(&v.out);
    nightly(&v, &["--date", DATE]);
    assert_eq!(first, contents(&v.out));
}

#[test]
fn a_run_without_a_date_still_picks_the_same_one_as_a_run_with_it() {
    // The report date comes from the records, not from the clock it never reads.
    let w = world("corpus");
    nightly(&w, &[]);
    let inferred = contents(&w.out);
    assert_eq!(
        inferred.len(),
        list(&w.out).len(),
        "the dateless run wrote a strange set"
    );
    assert!(
        w.out.join(format!("report-{DATE}.md")).is_file(),
        "the newest record is {DATE} and the report is not named for it: {:?}",
        list(&w.out)
    );
    let text = report(&w);
    nightly(&w, &["--date", DATE]);
    assert_eq!(
        inferred,
        contents(&w.out),
        "passing --date changed what the night said"
    );
    assert!(has(&text, DATE));
}
