//! agent-lessons — the nightly learner of Lucina Agents (LA-C085).
//!
//! Every night it reads how the agents were used and writes three things: a report of the numbers,
//! for each number that crossed a stated threshold a proposal package a human can read, and one
//! short daily page — `package-<date>.md` — holding at most five of them, ranked by what they would
//! save (LA-C087). It reports and proposes only. It never changes a rule, a gate, a config or a line
//! of code, and it never applies a proposal.
//!
//! It reads three records and nothing else — `status.json` of each lane run directory, agentd's run
//! store `work/jobs.json`, and the id store `ids/ids.jsonl` — and within them only metadata: states,
//! timestamps, counts, ids, lane names, exit codes and a guideline version when a record carries one
//! (`src/input.rs` lists every key, and refuses the rest). It never reads a message, a prompt, a
//! transcript or a diff. It writes only under `--out`.
//!
//! ```sh
//! agent-lessons [OPTIONS]
//!   --lane-dir DIR     lane run directories, each with a status.json
//!                      (default /home/nez/scratch/offload/lane)
//!   --state-dir DIR    agentd's state directory: work/jobs.json and ids/ids.jsonl
//!                      (default /home/nez/.local/share/lucina-agentd)
//!   --out DIR          where the report and the proposals go (default /home/nez/scratch/agent-lessons)
//!   --date YYYY-MM-DD  the day to report for (default: the newest timestamp in the records)
//!   --window-days N    how many days back to look, 1..=365 (default 14)
//!   -h, --help         this text
//! ```
//!
//! Exit codes: `0` a report was written and nothing crossed a threshold, `1` a report was written
//! and proposals were raised, `2` the arguments were wrong or nothing could be written.
//!
//! The clock is never read and the environment is never read: the day the report speaks for comes
//! from the records or from `--date`, so two runs over the same input write the same bytes.

mod input;
mod json;
mod metrics;
mod model;
mod output;
mod proposals;
mod report;
mod time;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: agent-lessons [--lane-dir DIR] [--state-dir DIR] [--out DIR] [--date YYYY-MM-DD] [--window-days N]";

/// What the job is, in the lines `--help` prints after the usage.
const SUMMARY: &str = "the nightly learner of Lucina Agents: it reads how the agents were used and writes a
report of the numbers, a proposal for each crossed threshold, and one short page a day ranking the
findings that would save the most. It reports and proposes only:
it changes no rule, no gate, no config and no line of code, and it applies nothing.
It reads metadata only: never a message, a prompt, a transcript or a diff.
It writes only under --out.

What it reads, and where it writes, unless the flags say otherwise:
  --lane-dir   the lane run directories, each with a status.json  (/home/nez/scratch/offload/lane)
  --state-dir  agentd's state: work/jobs.json and ids/ids.jsonl  (/home/nez/.local/share/lucina-agentd)
  --out        the report, the package page and the proposals  (/home/nez/scratch/agent-lessons)
  --date       the day to report for, else the newest timestamp in the records
  --window-days  how many days back to look, 1..=365  (14)";

const DEFAULT_LANE_DIR: &str = "/home/nez/scratch/offload/lane";
const DEFAULT_STATE_DIR: &str = "/home/nez/.local/share/lucina-agentd";
const DEFAULT_OUT: &str = "/home/nez/scratch/agent-lessons";
const DEFAULT_WINDOW_DAYS: i64 = 14;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Args {
    lane_dir: PathBuf,
    state_dir: PathBuf,
    out: PathBuf,
    date: Option<String>,
    window_days: i64,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            lane_dir: PathBuf::from(DEFAULT_LANE_DIR),
            state_dir: PathBuf::from(DEFAULT_STATE_DIR),
            out: PathBuf::from(DEFAULT_OUT),
            date: None,
            window_days: DEFAULT_WINDOW_DAYS,
        }
    }
}

/// What the command line asked for.
#[derive(Debug)]
enum Command {
    Run(Args),
    Help,
}

/// Hand-rolled arguments, the way the other standalone crates in `tools/` do it: the nightly has no
/// dependency to lose and no feature to turn off.
fn parse(raw: impl Iterator<Item = String>) -> Result<Command, String> {
    let mut args = Args::default();
    let mut it = raw;
    while let Some(flag) = it.next() {
        if flag == "--help" || flag == "-h" {
            return Ok(Command::Help);
        }
        if !flag.starts_with("--") {
            return Err(format!("not a flag: {flag}\n{USAGE}"));
        }
        // Both `--out DIR` and `--out=DIR`.
        let (name, inline) = match flag.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (flag.as_str(), None),
        };
        let mut value = || -> Result<String, String> {
            match &inline {
                Some(v) => Ok(v.clone()),
                None => it
                    .next()
                    .ok_or_else(|| format!("{name} needs a value\n{USAGE}")),
            }
        };
        match name {
            "--lane-dir" => args.lane_dir = PathBuf::from(value()?),
            "--state-dir" => args.state_dir = PathBuf::from(value()?),
            "--out" => args.out = PathBuf::from(value()?),
            "--date" => {
                let given = value()?;
                if time::parse_date(&given).is_none() {
                    return Err(format!("--date wants YYYY-MM-DD, got {given:?}\n{USAGE}"));
                }
                args.date = Some(given);
            }
            "--window-days" => {
                let given = value()?;
                let n = given
                    .parse::<i64>()
                    .map_err(|_| format!("--window-days wants a number, got {given:?}\n{USAGE}"))?;
                if !(1..=365).contains(&n) {
                    return Err(format!("--window-days is 1..=365, got {n}\n{USAGE}"));
                }
                args.window_days = n;
            }
            other => return Err(format!("unknown flag {other}\n{USAGE}")),
        }
    }
    Ok(Command::Run(args))
}

/// What a run did, for the summary line and the exit code.
struct Done {
    report: String,
    package: String,
    items: usize,
    proposals: Vec<String>,
    stale: Vec<String>,
}

/// The name the daily package is written under (LA-C087).
fn package_name(date: &str) -> String {
    format!("package-{date}.md")
}

/// A count with its noun, so the summary line never says `1 items`.
fn said(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn run(args: &Args) -> Result<Done, String> {
    let corpus = input::read(&args.lane_dir, &args.state_dir);
    let m = metrics::compute(&corpus, args.date.as_deref(), args.window_days);
    let fired = proposals::thresholds(&m);
    let raised = proposals::raise(&m, &fired);
    let items = proposals::package(&m, &fired);
    let crossed = fired.iter().filter(|t| t.fired).count();

    let out = output::Out::new(&args.out);
    out.prepare()?;

    let page = report::render(&report::Page {
        m: &m,
        thresholds: &fired,
        proposals: &raised,
        items: &items,
        lane_dir: &args.lane_dir.to_string_lossy(),
        state_dir: &args.state_dir.to_string_lossy(),
        stale: &[],
    });
    let report_rel = format!("report-{}.md", m.date);
    out.write(&report_rel, &page)?;
    let package_rel = package_name(&m.date);
    out.write(&package_rel, &report::package_md(&m, &items, crossed))?;

    let mut names = Vec::new();
    for p in &raised {
        let dir = format!("proposals/{}", output::slug(&p.slug));
        out.write(&format!("{dir}/proposal.md"), &report::proposal_md(p, &m))?;
        out.write(
            &format!("{dir}/evidence/metrics.csv"),
            &report::evidence_csv(p, &m),
        )?;
        out.write(&format!("{dir}/check.md"), &report::check_md(p, &m))?;
        names.push(dir);
    }

    // Proposal directories left from an earlier night, said so in the report. The nightly never
    // deletes: a proposal the owner has not read yet stays on the disk it was written to.
    let stale: Vec<String> = out
        .dirs("proposals")
        .into_iter()
        .filter(|dir| !names.iter().any(|n| n.ends_with(&format!("/{dir}"))))
        .collect();
    if !stale.is_empty() {
        let again = report::render(&report::Page {
            m: &m,
            thresholds: &fired,
            proposals: &raised,
            items: &items,
            lane_dir: &args.lane_dir.to_string_lossy(),
            state_dir: &args.state_dir.to_string_lossy(),
            stale: &stale,
        });
        out.write(&report_rel, &again)?;
    }

    Ok(Done {
        report: report_rel,
        package: package_rel,
        items: items.len(),
        proposals: names,
        stale,
    })
}

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(Command::Run(a)) => a,
        Ok(Command::Help) => {
            println!("{USAGE}");
            for line in SUMMARY.lines() {
                println!("{line}");
            }
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("agent-lessons: {e}");
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(done) => {
            println!(
                "agent-lessons: {} and {} ({}) in {}, raised {}{}",
                done.report,
                done.package,
                said(done.items, "item", "items"),
                args.out.display(),
                said(done.proposals.len(), "proposal", "proposals"),
                if done.stale.is_empty() {
                    String::new()
                } else {
                    format!(
                        ", {} left from an earlier night",
                        said(
                            done.stale.len(),
                            "proposal directory",
                            "proposal directories"
                        )
                    )
                }
            );
            if done.proposals.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(e) => {
            eprintln!("agent-lessons: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(argv: &[&str]) -> Result<Command, String> {
        parse(argv.iter().map(|s| (*s).to_string()))
    }

    fn args(argv: &[&str]) -> Args {
        match parsed(argv).expect("the arguments parse") {
            Command::Run(a) => a,
            Command::Help => panic!("help answered where flags were given"),
        }
    }

    #[test]
    fn the_package_is_named_for_the_night_it_pages() {
        assert_eq!(package_name("2026-12-01"), "package-2026-12-01.md");
        // And the design note names the same page, so the tool and its document agree.
        let note = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/design/agent-lessons.md"
        ))
        .expect("the design note this tool is documented in");
        assert!(
            note.contains("package-<date>.md"),
            "the note never names the page the nightly writes"
        );
    }

    #[test]
    fn the_defaults_are_the_paths_the_host_actually_has() {
        let a = args(&[]);
        assert_eq!(a.lane_dir, PathBuf::from("/home/nez/scratch/offload/lane"));
        assert_eq!(
            a.state_dir,
            PathBuf::from("/home/nez/.local/share/lucina-agentd")
        );
        assert_eq!(a.out, PathBuf::from("/home/nez/scratch/agent-lessons"));
        assert_eq!(a.date, None);
        assert_eq!(a.window_days, 14);
    }

    #[test]
    fn every_flag_comes_in_both_shapes() {
        let a = args(&[
            "--lane-dir",
            "/l",
            "--state-dir=/s",
            "--out",
            "/o",
            "--date=2026-12-01",
            "--window-days",
            "3",
        ]);
        assert_eq!(a.lane_dir, PathBuf::from("/l"));
        assert_eq!(a.state_dir, PathBuf::from("/s"));
        assert_eq!(a.out, PathBuf::from("/o"));
        assert_eq!(a.date.as_deref(), Some("2026-12-01"));
        assert_eq!(a.window_days, 3);
    }

    #[test]
    fn wrong_arguments_are_refused_with_the_usage() {
        for argv in [
            vec!["--out"],
            vec!["--nope", "x"],
            vec!["positional"],
            vec!["--date", "yesterday"],
            vec!["--date", "2026-13-01"],
            vec!["--window-days", "0"],
            vec!["--window-days", "400"],
            vec!["--window-days", "many"],
            // `--date` swallows the next word as its value, so a date that is not one is caught.
            vec!["--out", "--date", "2026-12-01"],
        ] {
            let err = parsed(&argv).expect_err("accepted a bad argument");
            assert!(err.contains("usage:"), "{argv:?}: {err}");
        }
    }

    #[test]
    fn help_answers_without_an_error() {
        for argv in [vec!["--help"], vec!["-h"]] {
            assert!(
                matches!(parsed(&argv), Ok(Command::Help)),
                "{argv:?} did not answer with help"
            );
        }
        assert!(SUMMARY.contains("reports and proposes only"));
    }
}
