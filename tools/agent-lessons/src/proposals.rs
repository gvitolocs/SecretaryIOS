//! When the nightly raises a proposal, and what it says (LA-C085).
//!
//! A finding is raised when it crosses one of the thresholds below, and every threshold is printed
//! in the report with the number it measured — so the owner sees the ones that did not fire as well,
//! and can tell a quiet night from a blind one. The thresholds are the ones in
//! `docs/design/agent-lessons.md`; they are chosen to be wrong loudly rather than right quietly:
//! each needs a handful of runs before it speaks at all, and none of them fires on a single run.
//!
//! What a proposal is: text, with the numbers that back it, the alternative, and the risk. What it
//! is never: a change. It carries no diff, touches no rule, gate, config or line of code, and nothing
//! here applies it. A human reads it, and the owner's core rules change only through the
//! coordinator.

use crate::metrics::{dur, pct};
use crate::model::{Metrics, Proposal, Threshold};

/// The smallest corpus that may raise anything. Below it every percentage is one run wide, and a
/// nightly that proposes on one run teaches the owner to ignore it.
pub const MIN_RUNS: usize = 5;

/// A threshold, with the number it measures and the line it has to cross.
struct Rule {
    code: &'static str,
    what: &'static str,
    limit: &'static str,
    slug: &'static str,
    measure: fn(&Metrics) -> String,
    crosses: fn(&Metrics) -> bool,
    /// What a change would save, and in what: the number the daily package is ranked by (LA-C087).
    /// It is a count the night measured, never an estimate of hours.
    saving: fn(&Metrics) -> (usize, &'static str),
    /// The mechanical check: a comparison over the report's own metric lines that a later night
    /// evaluates by reading two numbers, with no sentence to interpret.
    check: &'static str,
}

/// The most items the daily package holds (LA-C087): the coordinator asked for one short page.
pub const PACKAGE_MAX: usize = 5;

/// What the package is ranked by, in the words the page itself prints.
pub const RANKING: &str = "by the runs, attempts or records a change would save in this window, \
                          most first, the threshold code breaking a tie";

fn code_order(code: &str) -> usize {
    code.trim_start_matches('T').parse().unwrap_or(usize::MAX)
}

/// The package's items: the findings that crossed a line, ranked by what they would save. The rule
/// is the numbers themselves — the runs, attempts or records one change would take away in this
/// window, biggest first, the threshold code breaking a tie — and never an estimate of hours.
pub fn package(m: &Metrics, fired: &[Threshold]) -> Vec<PackageItem> {
    let mut items: Vec<PackageItem> = fired
        .iter()
        .filter(|t| t.fired)
        .filter_map(|t| {
            let r = RULES.iter().find(|r| r.code == t.code)?;
            let v = &VOICES.iter().find(|(slug, _)| *slug == t.slug)?.1;
            let (saving, unit) = (r.saving)(m);
            Some(PackageItem {
                code: t.code,
                title: v.title.to_string(),
                measured: t.value.clone(),
                limit: t.limit.clone(),
                saving,
                unit: unit.to_string(),
                ask: v.ask.to_string(),
                check: r.check.to_string(),
                slug: t.slug.to_string(),
            })
        })
        .collect();
    items.sort_by(|a, b| {
        b.saving
            .cmp(&a.saving)
            .then_with(|| code_order(a.code).cmp(&code_order(b.code)))
    });
    items.truncate(PACKAGE_MAX);
    items
}

/// The one item of the daily package: a finding, the numbers it measured, the change it asks for,
/// the check that would tell a human it worked, and where its full package is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageItem {
    pub code: &'static str,
    pub title: String,
    pub measured: String,
    pub limit: String,
    pub saving: usize,
    pub unit: String,
    pub ask: String,
    pub check: String,
    pub slug: String,
}

/// A count said the way the report says it: `1 run`, `2 runs`.
fn count(n: usize, word: &str) -> String {
    if n == 1 {
        format!("{n} {word}")
    } else {
        format!("{n} {word}s")
    }
}

const RULES: &[Rule] = &[
    Rule {
        code: "T1",
        what: "runs that end with the workspace left dirty",
        limit: "2 runs",
        slug: "runs-end-with-a-dirty-workspace",
        measure: |m| count(m.dirty_runs, "run"),
        crosses: |m| m.dirty_runs >= 2,
        saving: |m| (m.dirty_runs, "run"),
        check: "M7 dirty runs < 2",
    },
    Rule {
        code: "T2",
        what: "the share of runs whose verify step fails",
        limit: "15%",
        slug: "verify-fails-on-a-fifth-of-the-runs",
        measure: |m| {
            format!(
                "{} of {} ({})",
                m.verify_failed,
                m.verify_ran,
                pct(m.verify_failed, m.verify_ran).unwrap_or_else(|| "no runs".into())
            )
        },
        crosses: |m| {
            m.verify_ran >= 5 && m.verify_failed * 100 + m.verify_ran / 2 >= 15 * m.verify_ran
        },
        saving: |m| (m.verify_failed, "run"),
        check: "M10 failed < 15% of runs verified",
    },
    Rule {
        code: "T3",
        what: "the share of runs that needed more than one attempt",
        limit: "40%",
        slug: "most-runs-need-more-than-one-go",
        measure: |m| {
            format!(
                "{} of {} ({})",
                m.multi_attempt,
                m.runs,
                pct(m.multi_attempt, m.runs).unwrap_or_else(|| "no runs".into())
            )
        },
        crosses: |m| m.multi_attempt * 100 + m.runs / 2 >= 40 * m.runs,
        saving: |m| (m.attempts_total - m.runs, "attempt"),
        check: "M3 more than one < 40% of runs",
    },
    Rule {
        code: "T4",
        what: "runs that reported done and left nothing behind",
        limit: "2 runs",
        slug: "runs-come-back-empty",
        measure: |m| count(m.empty_runs, "run"),
        crosses: |m| m.empty_runs >= 2,
        saving: |m| (m.empty_runs, "run"),
        check: "M4 empty runs < 2",
    },
    Rule {
        code: "T5",
        what: "runs that said done and were never answered",
        limit: "2 runs",
        slug: "nobody-answers-the-runs-that-say-done",
        measure: |m| count(m.unanswered, "run"),
        crosses: |m| m.unanswered >= 2,
        saving: |m| (m.unanswered, "run"),
        check: "M8 never answered < 2 runs",
    },
    Rule {
        code: "T6",
        what: "the median time from a run starting to an answer on it",
        limit: "3 days",
        slug: "an-answer-takes-days",
        measure: |m| dur(m.settle_median),
        crosses: |m| m.settle_median.is_some_and(|s| s >= 3 * 86_400),
        saving: |m| (m.settle_measured, "run"),
        check: "M11 median settle < 3 days",
    },
    Rule {
        code: "T7",
        what: "runs the diff gate refused",
        limit: "2 runs",
        slug: "the-diff-gate-refuses-repeatedly",
        measure: |m| {
            format!(
                "{}, {}",
                count(m.refused_runs, "run"),
                count(m.refusal_events, "event")
            )
        },
        crosses: |m| m.refused_runs >= 2,
        saving: |m| (m.refusal_events, "event"),
        check: "M6 refused runs < 2",
    },
    Rule {
        code: "T8",
        what: "records the nightly could not read",
        limit: "1 record",
        slug: "records-cannot-be-read",
        measure: |m| {
            format!(
                "{}, {} unreadable in the id store",
                count(m.problems.len(), "unusable record"),
                m.id_rows_unreadable
            )
        },
        crosses: |m| !m.problems.is_empty() || m.id_rows_unreadable > 0,
        saving: |m| (m.problems.len() + m.id_rows_unreadable, "record"),
        check: "M1 unusable = 0 and id unreadable = 0",
    },
    Rule {
        code: "T9",
        what: "attempts that stopped on quota or an unreachable lane",
        limit: "2 attempts",
        slug: "quota-stops-runs-before-they-finish",
        measure: |m| count(m.quota_attempts, "attempt"),
        crosses: |m| m.quota_attempts >= 2,
        saving: |m| (m.quota_attempts, "attempt"),
        check: "M9 attempts stopped on quota < 2",
    },
    Rule {
        code: "T10",
        what: "runs that ended with no lane left to try",
        limit: "1 run",
        slug: "a-lane-ran-out-of-quota",
        measure: |m| count(m.no_lane_left, "run"),
        crosses: |m| m.no_lane_left >= 1,
        saving: |m| (m.no_lane_left, "run"),
        check: "M9 no lane left = 0",
    },
    Rule {
        code: "T11",
        what: "the agent records carry the guideline version the agent worked from",
        // A row of `work/jobs.json` is a lane run, and a lane run carries no version by design: the
        // field belongs to the agent records this job does not read. The threshold stays, so the day
        // those records are read it can be measured — and it crosses nothing until then (LA-C087).
        limit: "every agent record of the night",
        slug: "the-guideline-version-is-not-recorded",
        measure: |_| "nothing, since no agent record is read by this job".to_string(),
        crosses: |_| false,
        saving: |_| (0, "run"),
        check: "M15 measured = agent records read",
    },
    Rule {
        code: "T12",
        what: "numbers a night of runs cannot be measured by",
        limit: "none",
        slug: "numbers-the-records-do-not-hold",
        measure: |m| format!("{} left unmeasured", count(m.not_recorded.len(), "number")),
        crosses: |m| !m.not_recorded.is_empty(),
        saving: |m| (m.not_recorded.len(), "number"),
        check: "M3 turns = recorded and M10 exit = recorded",
    },
];

/// The thresholds, in the order the report prints them. `limit` is what the number had to reach.
pub fn thresholds(m: &Metrics) -> Vec<Threshold> {
    // Nothing is worth a proposal until there are enough runs for a rate to mean anything.
    let enough = m.runs >= MIN_RUNS;
    RULES
        .iter()
        .map(|r| Threshold {
            code: r.code,
            what: r.what,
            value: (r.measure)(m),
            limit: r.limit.to_string(),
            fired: enough && (r.crosses)(m),
            slug: r.slug,
        })
        .collect()
}

/// The words of one proposal: what to consider, the alternative, the risk, how to check it. The
/// nightly suggests; it is a human who decides, and the coordinator who changes a rule.
struct Voice {
    title: &'static str,
    /// The change in one line, for the daily package: `what` is the same ask in the paragraphs a
    /// human reads.
    ask: &'static str,
    what: &'static [&'static str],
    alternative: &'static [&'static str],
    risk: &'static [&'static str],
    check: &'static [&'static str],
}

const VOICES: &[(&str, Voice)] = &[
    (
        "runs-end-with-a-dirty-workspace",
        Voice {
            title: "runs end with the workspace left dirty",
            ask: "have a run write the files it leaves modified before it ends, so the next run does not inherit them by surprise.",
            what: &[
                "Ask the coordinator to have a run report the files it leaves modified before it ends, so a dirty workspace is a named state rather than a surprise the next run inherits.",
                "Nothing here changes a gate or a rule: the ask is that the lane write one more field, which is a change the owner decides through the coordinator.",
            ],
            alternative: &[
                "Leave it: a dirty workspace is caught by the next run that touches the same files, and the cost of naming it is one more field in every record.",
            ],
            risk: &[
                "A run that reports its own dirt under-reports it, so the number could look better than the workspaces are.",
                "If the field is written at the wrong moment it counts files the run never touched.",
            ],
            check: &[
                "Runs of agent-lessons on the next seven nights and read the M7 line: the count of dirty runs should fall, and the count of files with it.",
                "It has not worked if dirty runs stay at the same number while the report gains rows: that means the field is written and nothing is done about it.",
            ],
        },
    ),
    (
        "verify-fails-on-a-fifth-of-the-runs",
        Voice {
            title: "the verify step fails on a fifth of the runs",
            ask: "look at which runs fail verify and whether the step or the machine is what fails, starting with the timed-out ones.",
            what: &[
                "Ask the coordinator to look at which runs fail verify and whether the step is failing on the work or on the machine: the report says how often, not why.",
                "One candidate is the timeout: a verify step that runs out of time is counted as a failure of the run, and it may be a failure of the allowance.",
            ],
            alternative: &[
                "Take the rate as ordinary: a night of runs that mostly verify is what the record says, and a fifth is the price of running the step at all.",
            ],
            risk: &[
                "Raising the timeout would hide the runs that genuinely do not finish their checks.",
                "Reading the rate as a verdict on the lanes would blame a lane for a step the coordinator set.",
            ],
            check: &[
                "Read the M10 line of agent-lessons over the next week: the rate has to fall, and the timeout count with it, or the number is measuring a different problem.",
                "The nightly applies nothing: if the report changes while no run record did, someone edited the page rather than the store.",
            ],
        },
    ),
    (
        "most-runs-need-more-than-one-go",
        Voice {
            title: "most runs need more than one attempt",
            ask: "set the first lane from what the lanes answer, not from the order they happen to be tried in.",
            what: &["Ask whether the lanes a run starts on are the ones likely to answer it."],
            alternative: &["Leave the retries: they are cheap, and the record shows the run landed in the end."],
            risk: &["Choosing a first lane from one night of runs reads noise as a pattern."],
            check: &["The M3 line of agent-lessons on the following nights: fewer runs needing a second go."],
        },
    ),
    (
        "runs-come-back-empty",
        Voice {
            title: "runs come back with nothing in them",
            ask: "count a run that ends with nothing in it as a state worth naming, and let a spec require one file it must leave behind.",
            what: &[
                "Ask the coordinator to treat a run that ends with no commit and no expected file as a state worth counting: it costs a lane's whole allowance and produces nothing to read.",
                "A second ask: the spec could name one file the run must leave behind, so an empty ending is visible at once instead of at the report.",
            ],
            alternative: &[
                "Accept them: a run that finds the work already done ends empty honestly, and forcing a file out of it would write noise.",
            ],
            risk: &[
                "A run that must leave a file will leave a poor one to satisfy the rule.",
                "Counting emptiness as failure would discourage the runs that correctly decide there is nothing to do.",
            ],
            check: &[
                "The M4 line of agent-lessons over the next week: empty runs should be rarer than one in ten.",
                "If they stay while verify failures rise, the number moved into a different metric and nothing was fixed.",
            ],
        },
    ),
    (
        "nobody-answers-the-runs-that-say-done",
        Voice {
            title: "runs that say done are never answered",
            ask: "get a short answer, accepted or dismissed, on every run that reports itself done.",
            what: &[
                "Ask the coordinator for a short answer on every run that reports done: accepted or dismissed, either is an answer, and the record shows that a third of the runs get none.",
                "The oldest wait in the corpus is eleven days; a rule about how long a done run may sit unanswered is the owner's to set, not this job's.",
            ],
            alternative: &[
                "Let them sit: an unanswered run costs nothing but the row, and the owner reads what matters when he reads.",
            ],
            risk: &[
                "A deadline pushes dismissals: runs would be closed to keep the number clean, which is worse than silence.",
            ],
            check: &[
                "Read M8 and M11 of agent-lessons on the following nights: the unanswered count should fall and the median settle lag with it.",
                "If unanswered falls while dismissed rows jump, the answers arrived without reading anything.",
            ],
        },
    ),
    (
        "an-answer-takes-days",
        Voice {
            title: "an answer on a run takes days",
            ask: "say how long a run may hold its lane record while it waits for an answer, and close it when that time is up.",
            what: &["Ask whether a run that waits for an answer should hold its lane record or release it."],
            alternative: &["Leave the lag: an answer comes when the owner reads, and no tool should press for it."],
            risk: &["A nag would train the owner to dismiss without reading."],
            check: &["The M11 line of agent-lessons: a median that stays under the limit."],
        },
    ),
    (
        "the-diff-gate-refuses-repeatedly",
        Voice {
            title: "the diff gate refuses the same work repeatedly",
            ask: "read which rules refused, and decide whether one of them refuses work the owner actually wants.",
            what: &[
                "Ask the coordinator to read which rules refused: the report counts the refusals and the waivers, and it never repeats what was refused.",
                "The question for a human is whether one rule is refusing work the owner actually wants, which no number can decide.",
            ],
            alternative: &[
                "Take the refusals as the gate doing its job: a gate that rarely refuses is a gate nobody relies on.",
            ],
            risk: &[
                "Loosening a rule to lower a count would make the count meaningless and the gate weaker.",
                "This job cannot see the diff, so a proposal about which rule refuses is a guess about a thing it never read.",
            ],
            check: &[
                "M6 of agent-lessons on the following nights: refusals steady or falling while waivers stay rare.",
                "If the waiver count rises instead, the gate is being talked around rather than the work improving.",
            ],
        },
    ),
    (
        "records-cannot-be-read",
        Voice {
            title: "records the nightly could not read",
            ask: "find the writer of the record that came back as no JSON at all, and have that writer fixed.",
            what: &[
                "Ask for the broken records to be repaired or removed: a store with unreadable rows in it makes every count in the report smaller than the night was.",
                "One ask is cheap: the writer of the row that was not JSON at all could be found and fixed, which the coordinator can do as a change of its own.",
            ],
            alternative: &[
                "Leave them: the report already says how many rows were lost, and a lost row is visible every night it stays lost.",
            ],
            risk: &[
                "Repairing a record by hand makes it agree with a report rather than with the run.",
            ],
            check: &[
                "M1 of agent-lessons the next night: the unusable and unreadable counts should be zero.",
                "It has not worked if the counts stay and the report grows longer: the reading got louder instead of the store getting better.",
            ],
        },
    ),
    (
        "quota-stops-runs-before-they-finish",
        Voice {
            title: "quota stops runs before they finish",
            ask: "weigh the order the lanes are tried in against the allowance each one carries, and change the order if the cheap lanes are tried last.",
            what: &[
                "Ask the coordinator to weigh the order lanes are tried in against the allowance each carries: the record shows attempts that ended on quota or an unreachable lane before any work failed.",
                "A cheaper ask: a run that ends on quota could be requeued rather than closed, which is a decision about the queue and not about a lane.",
            ],
            alternative: &[
                "Accept the cost: quota is the reason a lane is cheap, and a run that waits for an allowance is a run that will finish.",
            ],
            risk: &[
                "Requeueing on quota could spend the whole night on one run and starve the rest.",
                "Moving work toward the lanes with the most allowance concentrates every run on one provider.",
            ],
            check: &[
                "M9 of agent-lessons: quota attempts falling while the verified count holds up.",
                "If quota attempts fall because fewer runs were started, nothing improved.",
            ],
        },
    ),
    (
        "a-lane-ran-out-of-quota",
        Voice {
            title: "a lane ran out with nothing left to try",
            ask: "keep one lane held in reserve, or requeue a run that ends with nowhere left to go.",
            what: &[
                "Ask whether the chain of lanes a run tries should hold one lane it has not exhausted: a run that ends having tried everywhere has nowhere to go but a report.",
                "A reserve lane, a longer chain, or a requeue at a set hour are all the coordinator's to choose; this job only says the night had a run that ended that way.",
            ],
            alternative: &[
                "Leave it: a run that exhausts every lane is telling the owner the whole set is out, and that is worth knowing.",
            ],
            risk: &[
                "A reserved lane held back for the end is a lane not used by the run that needed it first.",
                "An automatic requeue could keep a doomed run alive through every night's window.",
            ],
            check: &[
                "M9 of agent-lessons: the count of runs that end with no lane left should be zero on a normal night.",
                "Watch the window too: the number can fall because the exhausted runs aged out of the fourteen days rather than because they stopped happening.",
            ],
        },
    ),
    (
        "the-guideline-version-is-not-recorded",
        Voice {
            title: "the guideline version an agent worked from is on records this job does not read",
            ask: "give the nightly a way to the agent records the daemon writes, so a run can be joined to the version its agent worked from.",
            what: &[
                "Ask for a reader, not a writer: the version is written already, as `guidelines_hash` on the agent record agentd starts, and this job opens only the run records — a row of `work/jobs.json` is a lane run, which carries none.",
                "Until some change makes those records readable here, M15 says not measured and T11 crosses nothing: the nightly will not propose against a denominator it cannot see.",
            ],
            alternative: &[
                "Leave the question to another job: reading SQLite from the nightly would need a dependency and a fourth store, which its brief forbids.",
            ],
            risk: &[
                "A version joined from an agent record is only as good as the join: an agent row reused across runs would attach one version to runs that worked from different ones.",
            ],
            check: &[
                "M15 of agent-lessons once agent records are read: a share with a denominator, where the line now says not measured.",
                "It has not worked if the share rises while the same version appears on runs that started on different days.",
            ],
        },
    ),
    (
        "numbers-the-records-do-not-hold",
        Voice {
            title: "some of the numbers a night would be judged by are not in the records",
            ask: "add the two fields the missing numbers need: turns taken in a run, and the exit code of a verify step that ran.",
            what: &[
                "Ask for the fields that would make the missing numbers possible: how many turns a run took is nowhere, and a verify step that never ran leaves no exit code.",
                "This is a proposal about the store, not about the runs: the report prints what is missing instead of guessing it, and the guess would be worth nothing anyway.",
            ],
            alternative: &[
                "Derive instead of record: the nightly could estimate a turn count from how long a run took, which is a number nobody should decide on.",
            ],
            risk: &[
                "Every field added to a record is a field the writer has to get right; a wrong one is worse than an absent one, because it is read.",
            ],
            check: &[
                "The not-recorded list of agent-lessons on the following nights: shorter, or the same with new names in it.",
                "It has not worked if a number appears without a field in any record that could have given it.",
            ],
        },
    ),
];

fn voice(slug: &str) -> Option<&'static Voice> {
    VOICES.iter().find(|(s, _)| *s == slug).map(|(_, v)| v)
}

/// The rows one metric contributes per lane, for the lanes that have any of it.
fn lane_rows(
    rows: &mut Vec<String>,
    metric: &str,
    src: &[crate::model::Slice],
    pick: fn(&crate::model::Slice) -> usize,
) {
    for s in src {
        let v = pick(s);
        if v > 0 {
            rows.push(format!("{metric},{},{}", s.name, v));
        }
    }
}

/// The rows backing one threshold: `<metric>,<scope>,<count>`, never a sentence and never a path.
fn evidence_for(code: &str, m: &Metrics) -> Vec<String> {
    let mut rows = Vec::new();
    match code {
        "T1" => {
            rows.push(format!("M7,-,{}", m.dirty_runs));
            rows.push(format!("M7,files,{}", m.dirty_files_total));
            rows.push(format!("M7,started_dirty,{}", m.started_dirty));
            lane_rows(&mut rows, "M7", &m.per_lane, |s| s.dirty);
        }
        "T2" => {
            rows.push(format!("M10,-,{}", m.verify_failed));
            rows.push(format!("M10,ran,{}", m.verify_ran));
            rows.push(format!("M10,timeout,{}", m.verify_timeouts));
            lane_rows(&mut rows, "M10", &m.per_lane, |s| s.verify_failed);
        }
        "T3" => {
            rows.push(format!("M3,-,{}", m.multi_attempt));
            rows.push(format!("M3,attempts,{}", m.attempts_total));
            rows.push(format!("M3,most,{}", m.max_attempts));
            lane_rows(&mut rows, "M3", &m.per_lane, |s| s.multi_attempt);
        }
        "T4" => {
            rows.push(format!("M4,-,{}", m.empty_runs));
            rows.push(format!("M4,runs,{}", m.runs));
            rows.push(format!("M9,status_errors,{}", m.status_error_runs));
            lane_rows(&mut rows, "M4", &m.per_lane, |s| s.empty);
        }
        "T5" => {
            rows.push(format!("M8,-,{}", m.unanswered));
            rows.push(format!("M8,done,{}", m.done_total));
            rows.push(format!("M8,answered,{}", m.answered));
            rows.push(format!(
                "M8,oldest_days,{}",
                m.unanswered_days_max.unwrap_or(0)
            ));
            for id in &m.unanswered_ids {
                rows.push(format!("M8,{id},1"));
            }
        }
        "T6" => {
            rows.push(format!("M11,-,{}", m.settle_measured));
            rows.push(format!("M11,median,{}", m.settle_median.unwrap_or(0)));
            rows.push(format!("M11,longest,{}", m.settle_max.unwrap_or(0)));
        }
        "T7" => {
            rows.push(format!("M6,-,{}", m.refused_runs));
            rows.push(format!("M6,events,{}", m.refusal_events));
            rows.push(format!("M6,waivers,{}", m.waivers));
            rows.push(format!("M6,gate_ran,{}", m.gate_runs));
        }
        "T8" => {
            rows.push(format!("M1,unusable,{}", m.problems.len()));
            rows.push(format!("M1,id_rows_unreadable,{}", m.id_rows_unreadable));
            rows.push(format!("M1,id_rows_blank,{}", m.id_rows_blank));
            for p in &m.problems {
                let name = p.record.rsplit('/').next().unwrap_or(&p.record);
                rows.push(format!("M1,{name},{}", p.what.replace(' ', "_")));
            }
        }
        "T9" => {
            rows.push(format!("M9,attempts,{}", m.quota_attempts));
            rows.push(format!("M9,exhausted,{}", m.exhausted));
            rows.push(format!("M9,dirty_after_quota,{}", m.dirty_after_quota));
            lane_rows(&mut rows, "M9", &m.per_lane, |s| s.exhausted);
        }
        "T10" => {
            rows.push(format!("M9,no_lane_left,{}", m.no_lane_left));
            rows.push(format!("M9,exhausted,{}", m.exhausted));
            rows.push(format!("M9,status_errors,{}", m.status_error_runs));
        }
        "T11" => {
            // Dormant until agent records are read: the rows say what was and was not readable.
            rows.push("M15,agent_records_read,0".to_string());
            rows.push(format!(
                "M15,versions_on_records_read,{}",
                m.guideline_known
            ));
            for (hash, n) in &m.guideline_versions {
                rows.push(format!("M15,{hash},{n}"));
            }
        }
        "T12" => {
            rows.push(format!("M12,not_recorded,{}", m.unmeasured));
            rows.push(format!("M15,not_measured,{}", m.runs));
            rows.push(format!("M1,conflicts,{}", m.conflicts));
            rows.push(format!("M1,annotations,{}", m.annotations));
            rows.push(format!("M9,attempts_quota,{}", m.quota_attempts));
        }
        other => rows.push(format!("M0,{other},1")),
    }
    rows
}

/// The proposals the numbers crossed, ready to write: one package per fired threshold.
pub fn raise(m: &Metrics, fired: &[Threshold]) -> Vec<Proposal> {
    fired
        .iter()
        .filter(|t| t.fired)
        .filter_map(|t| {
            let v = voice(t.slug)?;
            let measured = vec![
                format!(
                    "{}: {} — the limit the night crossed is {}",
                    t.code, t.value, t.limit
                ),
                format!(
                    "M1: {} runs in the window, read from {} lane records and {} agentd rows",
                    m.runs, m.lane_runs_read, m.jobs_read
                ),
            ];
            Some(Proposal {
                slug: t.slug.to_string(),
                title: v.title.to_string(),
                codes: vec![t.code],
                what: v.what.iter().map(|s| (*s).to_string()).collect(),
                measured,
                alternative: v.alternative.iter().map(|s| (*s).to_string()).collect(),
                risk: v.risk.iter().map(|s| (*s).to_string()).collect(),
                evidence: evidence_for(t.code, m),
                check: v.check.iter().map(|s| (*s).to_string()).collect(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_threshold_names_the_proposal_it_can_raise() {
        let m = Metrics {
            date: "2026-12-01".into(),
            window_from: "2026-11-18".into(),
            window_days: 14,
            runs: 20,
            ..Default::default()
        };
        let list = thresholds(&m);
        assert!(!list.is_empty(), "the nightly states no thresholds at all");
        for t in &list {
            assert!(
                t.code.len() <= 4,
                "a threshold code longer than T99: {}",
                t.code
            );
            assert!(!t.what.is_empty(), "{} says nothing", t.code);
            assert!(!t.limit.is_empty(), "{} states no limit", t.code);
            assert!(!t.slug.is_empty(), "{} has no proposal directory", t.code);
            assert_eq!(
                t.slug,
                crate::output::slug(t.slug),
                "{} writes a name that is not a slug",
                t.code
            );
        }
        let slugs: Vec<&str> = list.iter().filter(|t| t.fired).map(|t| t.slug).collect();
        let unique: std::collections::BTreeSet<&str> = slugs.iter().copied().collect();
        assert_eq!(
            slugs.len(),
            unique.len(),
            "two thresholds write one directory"
        );
    }

    #[test]
    fn the_package_holds_the_findings_that_save_the_most() {
        let m = Metrics {
            date: "2026-12-01".into(),
            runs: 17,
            dirty_runs: 2,
            empty_runs: 2,
            verify_ran: 10,
            verify_failed: 2,
            refusal_events: 3,
            refused_runs: 2,
            problems: vec![
                crate::model::Problem {
                    record: "lane/la-r116-rho".into(),
                    what: "no status.json",
                },
                crate::model::Problem {
                    record: "lane/la-r117-sigma".into(),
                    what: "not json",
                },
            ],
            id_rows_unreadable: 1,
            unanswered: 3,
            quota_attempts: 4,
            no_lane_left: 1,
            guideline_known: 0,
            not_recorded: vec!["turn counts", "exit code", "guideline"],
            ..Default::default()
        };
        let fired = thresholds(&m);
        let codes: Vec<&str> = fired.iter().filter(|t| t.fired).map(|t| t.code).collect();
        assert_eq!(
            codes,
            vec!["T1", "T2", "T4", "T5", "T7", "T8", "T9", "T10", "T12"],
            "the fixture night no longer crosses nine lines"
        );
        let items = package(&m, &fired);
        let picked: Vec<&str> = items.iter().map(|i| i.code).collect();
        assert_eq!(
            picked,
            vec!["T9", "T5", "T7", "T8", "T12"],
            "the package is not the five biggest savings, in order"
        );
        assert_eq!(items.len(), PACKAGE_MAX);
        let savings: Vec<usize> = items.iter().map(|i| i.saving).collect();
        assert_eq!(savings, vec![4, 3, 3, 3, 3], "the savings are not counted");
        for i in 1..items.len() {
            assert!(
                items[i - 1].saving >= items[i].saving,
                "an item outranks the one above it"
            );
        }
        // The items name packages that exist: every one of them fired.
        for it in &items {
            assert!(
                codes.contains(&it.code),
                "{} is on the page without having fired",
                it.code
            );
            let row = fired.iter().find(|t| t.code == it.code).expect("a code");
            assert_eq!(it.measured, row.value, "{} repeats no number", it.code);
            assert_eq!(it.slug, row.slug, "{} names the wrong package", it.code);
            assert_eq!(it.limit, row.limit, "{} names another line", it.code);
            assert!(!it.ask.is_empty(), "{} asks nothing", it.code);
        }
        // The dropped ones keep their package: the page caps, the run does not.
        assert_eq!(
            raise(&m, &fired).len(),
            codes.len(),
            "the page's cap shrank the proposals the night wrote"
        );
    }

    #[test]
    fn t11_stays_a_threshold_and_crosses_nothing() {
        // A row of work/jobs.json is a lane run: no number of them can carry an agent's version, so
        // T11 fires on no night — big, small, with versions on the records or without (LA-C087).
        for runs in [5, 17, 1082] {
            for known in [0, 4] {
                let m = Metrics {
                    date: "2026-12-01".into(),
                    runs,
                    guideline_known: known,
                    guideline_versions: if known > 0 {
                        vec![("1a2b3c4d5e6f".into(), known)]
                    } else {
                        Vec::new()
                    },
                    ..Default::default()
                };
                let t = thresholds(&m)
                    .into_iter()
                    .find(|t| t.code == "T11")
                    .expect("T11 is still stated");
                assert!(
                    !t.fired,
                    "T11 fired over {runs} lane rows and {known} versions"
                );
                assert!(
                    t.value.contains("agent record"),
                    "T11 does not say what it waits for: {}",
                    t.value
                );
                assert!(
                    package(&m, &[t]).is_empty(),
                    "a finding that never fired was put on the page"
                );
            }
        }
    }

    #[test]
    fn a_night_with_nothing_fired_has_an_empty_package() {
        let m = Metrics {
            date: "2026-12-01".into(),
            runs: 17,
            ..Default::default()
        };
        let fired = thresholds(&m);
        assert!(
            package(&m, &fired).is_empty(),
            "a quiet night put items on the page"
        );
    }

    #[test]
    fn every_rule_names_a_saving_and_a_check_that_reads_as_a_predicate() {
        for r in RULES {
            assert!(
                !r.check.is_empty() && (r.check.contains('<') || r.check.contains('=')),
                "{} carries no comparison to read: {:?}",
                r.code,
                r.check
            );
            assert!(
                !r.check.contains(',') && r.check.matches(' ').count() <= 10,
                "{} checks a sentence, not a number: {:?}",
                r.code,
                r.check
            );
            assert!(
                r.check.contains('M') || r.check.contains("Not recorded"),
                "{} names no metric line: {:?}",
                r.code,
                r.check
            );
            let (n, unit) = (r.saving)(&Metrics::default());
            assert!(!unit.is_empty(), "{} saves an unnamed thing", r.code);
            assert_eq!(n, 0, "a night with no records at all saves {} {unit}s", n);
        }
        for (_, v) in VOICES {
            assert!(!v.ask.is_empty(), "{} asks nothing", v.title);
            assert!(
                !v.ask.contains("save"),
                "an ask states a saving the ranking already states: {:?}",
                v.ask
            );
            assert!(
                !v.ask.ends_with(". Check"),
                "an ask runs into the check: {:?}",
                v.ask
            );
        }
    }

    #[test]
    fn a_small_corpus_raises_nothing() {
        let m = Metrics {
            date: "2026-12-01".into(),
            runs: MIN_RUNS - 1,
            ..Default::default()
        };
        let list = thresholds(&m);
        assert!(
            list.iter().all(|t| !t.fired),
            "a corpus of {} raised: {:?}",
            MIN_RUNS - 1,
            list.iter()
                .filter(|t| t.fired)
                .map(|t| t.code)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_fired_threshold_writes_a_package_that_says_something() {
        let m = Metrics {
            date: "2026-12-01".into(),
            runs: 17,
            dirty_runs: 2,
            verify_ran: 10,
            verify_failed: 2,
            unanswered: 3,
            problems: vec![crate::model::Problem {
                record: "lane/la-r116-rho".into(),
                what: "no status.json",
            }],
            quota_attempts: 4,
            no_lane_left: 1,
            ..Default::default()
        };
        let fired = thresholds(&m);
        let raised = raise(&m, &fired);
        assert!(!raised.is_empty(), "a crossing night raised nothing");
        for p in &raised {
            assert!(!p.title.is_empty(), "{} has no title", p.slug);
            assert!(!p.what.is_empty(), "{} says what nobody knows", p.slug);
            assert!(!p.measured.is_empty(), "{} carries no numbers", p.slug);
            assert!(!p.alternative.is_empty(), "{} has no alternative", p.slug);
            assert!(!p.risk.is_empty(), "{} hides its risk", p.slug);
            assert!(p.evidence.len() >= 2, "{} has no evidence", p.slug);
            assert!(!p.check.is_empty(), "{} cannot be checked", p.slug);
            for row in &p.evidence {
                assert_eq!(row.matches(',').count(), 2, "not metric,scope,count: {row}");
                assert!(!row.contains('/'), "an evidence row holds a path: {row}");
            }
        }
    }

    #[test]
    fn a_rate_at_the_line_is_fired_and_one_below_is_not() {
        let at = Metrics {
            runs: 20,
            verify_ran: 20,
            verify_failed: 3,
            ..Default::default()
        };
        assert!(
            thresholds(&at).iter().any(|t| t.code == "T2" && t.fired),
            "15% of 20 is not a crossing"
        );
        let under = Metrics {
            runs: 20,
            verify_ran: 20,
            verify_failed: 2,
            ..Default::default()
        };
        assert!(
            !thresholds(&under).iter().any(|t| t.code == "T2" && t.fired),
            "10% of 20 fired"
        );
        let retry = Metrics {
            runs: 17,
            multi_attempt: 5,
            ..Default::default()
        };
        assert!(
            !thresholds(&retry).iter().any(|t| t.code == "T3" && t.fired),
            "29% crossed a 40% line"
        );
        let heavy = Metrics {
            runs: 10,
            multi_attempt: 4,
            ..Default::default()
        };
        assert!(
            thresholds(&heavy).iter().any(|t| t.code == "T3" && t.fired),
            "40% did not cross"
        );
    }

    #[test]
    fn the_last_line_a_night_could_cross_still_counts_one_run() {
        let m = Metrics {
            runs: 9,
            no_lane_left: 1,
            ..Default::default()
        };
        let t = &thresholds(&m);
        assert!(
            t.iter().any(|x| x.code == "T10" && x.fired),
            "one run with no lane left went unremarked"
        );
    }
}
