//! Read only, and write only there (LA-C085).
//!
//! Two claims, both provable on a copy of the corpus: nothing that is not `--out` changes, and
//! nothing the tool is not allowed to read is needed to produce the report.

mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use support::*;

/// Every file under the lane root and the agentd state root that is *not* a record the nightly is
/// given: a run's own text, which the design note forbids.
fn forbidden_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for f in list(root) {
        let base = f.rsplit('/').next().unwrap_or(&f).to_string();
        if base != "status.json" && base != "jobs.json" && base != "ids.jsonl" {
            out.push(root.join(&f));
        }
    }
    out
}

/// One read-only part of a world: its root and what it held before the night ran.
type Snapshot = (std::path::PathBuf, Vec<(String, u64, String)>);

#[test]
fn nothing_outside_the_out_directory_changes() {
    let w = world("corpus");
    let before: Vec<Snapshot> = w
        .read_only_parts()
        .iter()
        .map(|p| (p.clone(), manifest(p)))
        .collect();
    for (root, m) in &before {
        assert!(!m.is_empty(), "nothing was copied under {}", root.display());
    }
    let paths_before: Vec<Vec<String>> = w.read_only_parts().iter().map(|p| paths(p)).collect();

    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    assert!(
        !list(&w.out).is_empty(),
        "the nightly wrote no output at all"
    );

    for ((root, m), paths_root) in before.iter().zip(paths_before.iter()) {
        assert_eq!(
            &manifest(root),
            m,
            "something changed under {}: the entry list is {:?} and was {:?}",
            root.display(),
            manifest(root),
            m
        );
        assert_eq!(
            &paths(root),
            paths_root,
            "a path appeared or vanished under {}",
            root.display()
        );
    }
}

#[test]
fn the_repository_of_the_owner_is_untouched_and_still_there() {
    let w = world("corpus");
    let before = contents(&w.repo);
    let names = list(&w.repo);
    assert!(
        names.iter().any(|f| f == "AGENTS.md"),
        "the decoy checkout is missing its rules: {names:?}"
    );
    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    assert_eq!(
        contents(&w.repo),
        before,
        "the nightly changed the owner's files"
    );
    assert_eq!(
        list(&w.repo),
        names,
        "the nightly added to or removed from a checkout"
    );
}

#[test]
fn every_written_path_is_under_the_out_directory() {
    let w = world("corpus");
    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);

    // Everything new in the whole temp world, and nothing else.
    let all = paths(&w.root);
    let out = "out".to_string();
    let outside: Vec<&String> = all
        .iter()
        .filter(|p| !p.starts_with("lane") && !p.starts_with("state") && !p.starts_with("repo"))
        .collect();
    assert!(!outside.is_empty(), "no output was written anywhere");
    for p in &outside {
        assert!(
            **p == out || p.starts_with("out/"),
            "the nightly wrote {p}, which is not under --out"
        );
    }
    // And the out tree holds only what a report, a package page and a proposal are made of.
    for f in list(&w.out) {
        let allowed = f == format!("report-{DATE}.md")
            || f == format!("package-{DATE}.md")
            || f.starts_with("proposals/");
        assert!(allowed, "unexpected output file {f:?}");
        if f.starts_with("proposals/") {
            let tail = f.trim_start_matches("proposals/");
            let rest = tail.split_once('/').map(|(_, r)| r).unwrap_or("");
            assert!(
                rest == "proposal.md" || rest == "check.md" || rest == "evidence/metrics.csv",
                "a proposal holds something other than its three files: {f}"
            );
        }
    }
    assert!(
        w.out.join(format!("package-{DATE}.md")).is_file(),
        "the daily package was written somewhere other than the root of --out: {:?}",
        list(&w.out)
    );
}

#[test]
fn a_report_needs_nothing_but_the_three_record_files() {
    // Make every other file unreadable. If the nightly opened one, the second run would say
    // something different — and it must not even notice.
    let w = world("corpus");
    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    let baseline = contents(&w.out);
    assert!(!baseline.is_empty());

    let out2 = w.root.join("out2");
    let sealed: Vec<std::path::PathBuf> = forbidden_files(&w.lane)
        .into_iter()
        .chain(forbidden_files(&w.state))
        .collect();
    assert!(
        sealed
            .iter()
            .any(|p| p.to_string_lossy().ends_with("spec.md")),
        "the corpus lost the spec.md it is meant to protect"
    );
    for p in &sealed {
        fs::set_permissions(p, PermissionsExt::from_mode(0o000))
            .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    }
    let again = bare(&[
        "--lane-dir",
        w.lane.to_str().unwrap(),
        "--state-dir",
        w.state.to_str().unwrap(),
        "--out",
        out2.to_str().unwrap(),
        "--date",
        DATE,
    ]);
    for p in &sealed {
        let _ = fs::set_permissions(p, PermissionsExt::from_mode(0o644));
    }
    assert_eq!(
        again.code, run.code,
        "a run's own files became unreadable and the night changed its mind: {}",
        again.stderr
    );
    assert_eq!(
        contents(&out2),
        baseline,
        "the nightly noticed that spec.md, run.out and run.err were unreadable — it read them"
    );
}

#[test]
fn it_does_not_need_a_readable_lane_root_to_say_so() {
    // A run directory that cannot be opened at all is a record it could not read, not a crash.
    let w = world("corpus");
    fs::set_permissions(
        w.lane.join("la-r100-alpha"),
        PermissionsExt::from_mode(0o000),
    )
    .unwrap();
    let run = nightly(&w, &["--date", DATE]);
    let _ = fs::set_permissions(
        w.lane.join("la-r100-alpha"),
        PermissionsExt::from_mode(0o755),
    );
    assert_eq!(
        run.code, 1,
        "an unreadable run dir must not be fatal: {}",
        run.stderr
    );
    let r = report(&w);
    assert!(
        has(&r, "la-r100-alpha"),
        "the unreadable run is not listed among the records it could not read"
    );
}
