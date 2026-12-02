//! The page the nightly writes (LA-C085).
//!
//! Markdown, in a fixed order, with no time of its own: the only date in it is the day the corpus
//! speaks for. The same records give the same bytes, which is what lets the owner keep the reports
//! and diff one night against the next.
//!
//! A number the records cannot give is printed as `not recorded`. A count of runs is given as
//! `x of y` wherever a rate appears, never as a percentage alone.

use crate::input::READ;
use crate::metrics::{dur, pct, share, NO_DATA};
use crate::model::{Metrics, Proposal, RunRow, Threshold, NOT_RECORDED};
use crate::proposals::{PackageItem, RANKING};
use crate::time;

/// What the page is built from: the numbers, the thresholds, the proposals, and the three paths the
/// records were read from — printed so a report says what it looked at.
pub struct Page<'a> {
    pub m: &'a Metrics,
    pub thresholds: &'a [Threshold],
    pub proposals: &'a [Proposal],
    /// The items of the daily package, in the order the package ranks them.
    pub items: &'a [PackageItem],
    pub lane_dir: &'a str,
    pub state_dir: &'a str,
    /// Proposal directories under `--out` that this run did not raise: left from an older night.
    pub stale: &'a [String],
}

/// One `- **<label>** …` line.
fn metric(label: &str, body: String) -> String {
    format!("- **{label}** {body}")
}

/// A median the corpus may not have been able to give: `no data` when nothing was measured at all,
/// `not recorded` when the count is known to exist but its timestamps do not.
fn lag(measured: usize, value: Option<i64>) -> String {
    if measured == 0 {
        NO_DATA.to_string()
    } else {
        dur(value)
    }
}

fn one(count: usize, word: &str) -> String {
    if count == 1 {
        format!("{count} {word}")
    } else {
        format!("{count} {word}s")
    }
}

/// M1: what was read, and how much of it could be used.
fn m1(m: &Metrics) -> String {
    metric(
        "M1",
        format!(
            "{} runs in the window {}..{}: {} lane-only, {} in both stores, {} agentd-only. Read {} \
             lane records, {} agentd rows, {} id rows ({} unreadable, {} blank). {} outside the \
             window. {} records unusable. {} fields the two stores disagreed about. {} ids in the \
             ledger, {} rows the ledger rules refused.",
            m.runs,
            m.window_from,
            m.date,
            m.lane_only,
            m.both,
            m.agentd_only,
            m.lane_runs_read,
            m.jobs_read,
            m.id_rows_read,
            m.id_rows_unreadable,
            m.id_rows_blank,
            m.runs_outside_window,
            m.problems.len(),
            one(m.conflicts, "field"),
            m.ledger_ids,
            one(m.annotations, "row"),
        ),
    )
}

fn m2(m: &Metrics) -> String {
    let states = if m.outcomes.is_empty() {
        NO_DATA.to_string()
    } else {
        m.outcomes
            .iter()
            .map(|(s, n)| format!("{s} {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    metric("M2", format!("how the {} runs ended: {}", m.runs, states))
}

fn m3(m: &Metrics) -> String {
    metric(
        "M3",
        format!(
            "{} attempts over {} runs; {} runs needed more than one ({}); {} was the most on a \
             single run; cooldowns on {} runs. Retries are counted from attempt entries: no record \
             holds a retry number.",
            m.attempts_total,
            m.runs,
            m.multi_attempt,
            pct(m.multi_attempt, m.runs).unwrap_or_else(|| NO_DATA.into()),
            m.max_attempts,
            m.cooldown_runs,
        ),
    )
}

fn m4(m: &Metrics) -> String {
    metric(
        "M4",
        format!(
            "{} of {} runs came back with nothing in them ({})",
            m.empty_runs,
            m.runs,
            pct(m.empty_runs, m.runs).unwrap_or_else(|| NO_DATA.into())
        ),
    )
}

fn m5(m: &Metrics) -> String {
    metric(
        "M5",
        format!(
            "{} of {} runs landed in a single attempt ({})",
            m.single_attempt,
            m.runs,
            pct(m.single_attempt, m.runs).unwrap_or_else(|| NO_DATA.into())
        ),
    )
}

fn m6(m: &Metrics) -> String {
    metric(
        "M6",
        format!(
            "the gate ran on {} of {} runs; {} runs refused, {} refusal events, {}. Which rule \
             refused is not said here: a rule name is metadata, what it refused is not.",
            m.gate_runs,
            m.runs,
            m.refused_runs,
            m.refusal_events,
            one(m.waivers, "waiver"),
        ),
    )
}

fn m7(m: &Metrics) -> String {
    metric(
        "M7",
        format!(
            "{} runs left the workspace dirty, {} files between them; {} started dirty and \
             inherited it rather than making it.",
            m.dirty_runs,
            m.dirty_files_total,
            one(m.started_dirty, "run"),
        ),
    )
}

fn m8(m: &Metrics) -> String {
    let waited = match m.unanswered_days_max {
        Some(d) => format!("the oldest has waited {} days", d),
        None => "none waited long enough to measure".to_string(),
    };
    metric(
        "M8",
        format!(
            "{} of the {} runs that said done were never accepted or dismissed; {}; {} runs were \
             answered, and the ones left are: {}",
            m.unanswered,
            m.done_total,
            waited,
            m.answered,
            if m.unanswered_ids.is_empty() {
                "none".to_string()
            } else {
                m.unanswered_ids.join(", ")
            },
        ),
    )
}

fn m9(m: &Metrics) -> String {
    metric(
        "M9",
        format!(
            "{} all_exhausted, {} dirty_after_quota, {} attempts that stopped on quota or an \
             unreachable lane; {} had no lane left to try; {} runs had status agentd could not \
             read.",
            m.exhausted,
            m.dirty_after_quota,
            m.quota_attempts,
            one(m.no_lane_left, "run"),
            m.status_error_runs,
        ),
    )
}

fn m10(m: &Metrics) -> String {
    metric(
        "M10",
        format!(
            "verify ran on {} of {} runs, failed on {} ({}), timed out on {}.",
            m.verify_ran,
            m.runs,
            m.verify_failed,
            pct(m.verify_failed, m.verify_ran).unwrap_or_else(|| NO_DATA.into()),
            m.verify_timeouts,
        ),
    )
}

fn m11(m: &Metrics) -> String {
    metric(
        "M11",
        format!(
            "the time from a run starting to an answer on it: measured on {} of {} runs, median \
             {}, longest {}.",
            m.settle_measured,
            m.runs,
            lag(m.settle_measured, m.settle_median),
            lag(m.settle_measured, m.settle_max),
        ),
    )
}

fn m12(m: &Metrics) -> String {
    metric(
        "M12",
        format!(
            "how long a run took: measured on {} of {} runs, median {}, longest {}; {} not recorded \
             because no two of its own timestamps bound it.",
            m.duration_measured,
            m.runs,
            lag(m.duration_measured, m.duration_median),
            lag(m.duration_measured, m.duration_max),
            m.unmeasured,
        ),
    )
}

/// A per-lane or per-lead list. Only the first one keeps its zeros: a table of `0 0 0 0` says the
/// slice ran nothing worth naming, and the runs column already said how big the slice was.
fn slice_list(
    rows: &[crate::model::Slice],
    pick: fn(&crate::model::Slice) -> usize,
    counts: bool,
) -> String {
    if rows.is_empty() {
        return NO_DATA.to_string();
    }
    let parts: Vec<String> = rows
        .iter()
        .filter(|s| counts || pick(s) > 0)
        .map(|s| format!("{} {}", s.name, pick(s)))
        .collect();
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join(", ")
    }
}

fn medians(rows: &[crate::model::Slice], get: fn(&crate::model::Slice) -> Option<i64>) -> String {
    let mut out: Vec<String> = rows
        .iter()
        .filter(|s| s.runs >= 2)
        .filter_map(|s| {
            let v = get(s)?;
            Some(format!("{} {}", s.name, time::span(v)))
        })
        .collect();
    if out.is_empty() {
        NO_DATA.to_string()
    } else {
        out.sort();
        out.join(", ")
    }
}

/// The lanes whose runs all needed more than one go — the one pattern a per-lane table hides when
/// the lane has only two runs in it.
fn all_retried(rows: &[crate::model::Slice]) -> Vec<String> {
    rows.iter()
        .filter(|s| s.runs >= 2 && s.multi_attempt == s.runs)
        .map(|s| s.name.clone())
        .collect()
}

fn m13(m: &Metrics) -> String {
    let retried = all_retried(&m.per_lane);
    let retried = if retried.is_empty() {
        "no lane where every run retried".to_string()
    } else {
        format!("lanes where every run retried: {}", retried.join(", "))
    };
    metric(
        "M13",
        format!(
            "per lane — runs: {}; verify failures: {}; quota endings: {}; empty: {}; refusals: {}; \
             dirty: {}; unanswered: {}. Longest wait for an answer, per lane: {}. {}",
            slice_list(&m.per_lane, |s| s.runs, true),
            slice_list(&m.per_lane, |s| s.verify_failed, false),
            slice_list(&m.per_lane, |s| s.exhausted, false),
            slice_list(&m.per_lane, |s| s.empty, false),
            slice_list(&m.per_lane, |s| s.refused, false),
            slice_list(&m.per_lane, |s| s.dirty, false),
            slice_list(&m.per_lane, |s| s.unanswered, false),
            medians(&m.per_lane, |s| s.settle_median),
            retried,
        ),
    )
}

fn m14(m: &Metrics) -> String {
    metric(
        "M14",
        format!(
            "per lead — runs: {}; verify failures: {}; quota endings: {}; empty: {}; refusals: {}; \
             dirty: {}; unanswered: {}; multi-attempt: {}. Median time a run took, per lead: {}.",
            slice_list(&m.per_lead, |s| s.runs, true),
            slice_list(&m.per_lead, |s| s.verify_failed, false),
            slice_list(&m.per_lead, |s| s.exhausted, false),
            slice_list(&m.per_lead, |s| s.empty, false),
            slice_list(&m.per_lead, |s| s.refused, false),
            slice_list(&m.per_lead, |s| s.dirty, false),
            slice_list(&m.per_lead, |s| s.unanswered, false),
            slice_list(&m.per_lead, |s| s.multi_attempt, false),
            medians(&m.per_lead, |s| s.duration_median),
        ),
    )
}

fn m15(m: &Metrics) -> String {
    // Counted over the runs agentd started: `lane` writes no version field and never will, so a lane
    // run is not a run whose version went missing (LA-C087).
    let lane_runs = m.runs - m.daemon_runs;
    let by_design =
        format!("the other {lane_runs} are lane runs, which carry no version by design");
    if m.guideline_versions.is_empty() {
        let no_daemon_run = if m.daemon_runs == 0 {
            " No daemon run was in the night, so the field is not missing: there is nothing to read."
        } else {
            ""
        };
        return metric(
            "M15",
            format!(
                "which guideline version a run saw: {NOT_RECORDED} — {} of the runs the daemon \
                 started; {by_design}.{no_daemon_run}",
                share(m.guideline_known, m.daemon_runs),
            ),
        );
    }
    let versions = m
        .guideline_versions
        .iter()
        .map(|(h, n)| format!("{h} {n}"))
        .collect::<Vec<_>>()
        .join(", ");
    metric(
        "M15",
        format!(
            "which guideline version a run saw: {} of the runs the daemon started; versions read: \
             {}. Lane runs carry no version by design; {} of this night were lane runs.",
            share(m.guideline_known, m.daemon_runs),
            versions,
            lane_runs
        ),
    )
}

fn thresholds_block(rows: &[Threshold]) -> String {
    if rows.is_empty() {
        return "The nightly states no thresholds, which would be a bug rather than a quiet night."
            .to_string();
    }
    rows.iter()
        .map(|t| {
            let state = if t.fired { "fired" } else { "quiet" };
            let wrote = if t.fired {
                format!(" → proposals/{}", t.slug)
            } else {
                String::new()
            };
            format!(
                "- **{}** {}: {} — the night measured {}, the line it has to cross is {}{}",
                t.code, state, t.what, t.value, t.limit, wrote
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn run_row(r: &RunRow) -> String {
    let verify = if !r.verify_ran {
        "not run".to_string()
    } else {
        match r.verify_exit {
            Some(e) => e.to_string(),
            None => NOT_RECORDED.to_string(),
        }
    };
    format!(
        "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
        r.id,
        r.lead,
        r.lane,
        r.outcome,
        r.attempts,
        verify,
        r.dirty_files,
        r.answer,
        dur(r.duration),
    )
}

/// The dated report.
pub fn render(page: &Page) -> String {
    let m = page.m;
    let mut out = String::new();
    out.push_str("# Lucina Agents: the nightly lessons\n\n");
    out.push_str(&format!(
        "The night this speaks for: {}. The window it read: {}..{} ({} days).\n\n",
        m.date, m.window_from, m.date, m.window_days
    ));
    out.push_str(
        "This job reports and proposes only: it never changes a rule, a gate, a config or a line \
         of code, and it never applies a proposal. It reads metadata — states, timestamps, counts, \
         ids, lane names, exit codes, a guideline hash — and never a message, a prompt, a \
         transcript or a diff. A number the records do not hold is printed as `not recorded` \
         rather than guessed.\n\n",
    );

    out.push_str("## What it read\n\n");
    out.push_str(&format!("- lane run records under: {}\n", page.lane_dir));
    out.push_str(&format!(
        "- agentd run store: {} ({} rows)\n",
        page.state_dir, m.jobs_read
    ));
    out.push_str(&format!(
        "- id store: {} ({} rows read, {} of them a run)\n",
        page.state_dir, m.id_rows_read, m.id_rows_run
    ));
    out.push_str(&format!(
        "- the newest timestamp any record carried: {}\n",
        match m.newest {
            Some(t) => time::stamp(t),
            None => NOT_RECORDED.to_string(),
        }
    ));
    out.push_str(&format!(
        "- {} runs fell in the window, {} records could not be used\n\n",
        m.runs,
        m.problems.len()
    ));
    if !m.problems.is_empty() {
        out.push_str("Which records could not be read, and what was wrong with them:\n\n");
        for p in &m.problems {
            out.push_str(&format!("- {}: {}\n", p.record, p.what));
        }
        out.push('\n');
    }
    out.push_str("The metadata fields read, in full, as `record:key.path`:\n\n");
    for entry in READ {
        out.push_str(&format!("- {entry}\n"));
    }
    out.push('\n');

    out.push_str("## The numbers of the night\n\n");
    for line in [
        m1(m),
        m2(m),
        m3(m),
        m4(m),
        m5(m),
        m6(m),
        m7(m),
        m8(m),
        m9(m),
        m10(m),
        m11(m),
        m12(m),
        m13(m),
        m14(m),
        m15(m),
    ] {
        out.push_str(&line);
        out.push('\n');
    }
    out.push('\n');

    out.push_str("## What it cannot say\n\n");
    out.push_str(&metric(
        "Not recorded",
        if m.not_recorded.is_empty() {
            "every number the brief asks for had a record behind it.".to_string()
        } else {
            m.not_recorded.join("; ")
        },
    ));
    out.push_str("\n\n");

    out.push_str("## The thresholds, fired and quiet alike\n\n");
    out.push_str(&thresholds_block(page.thresholds));
    out.push_str("\n\n");

    let fired = page.thresholds.iter().filter(|t| t.fired).count();
    let items = page.items.len();
    let ranking = RANKING;
    out.push_str("## The daily package\n\n");
    out.push_str(&format!(
        "The one page the coordinator reads is `package-{}.md`, written beside this report: {} \
         item{}, ranked {ranking}. Each item is one paragraph — the numbers, the change it asks \
         for, the mechanical check that would show it worked, and the path of its package. The \
         full text of all {fired} {} that crossed a line, ranked or not, is under `proposals/` \
         and listed below.\n\n",
        m.date,
        items,
        if items == 1 { "" } else { "s" },
        if fired == 1 { "finding" } else { "findings" },
    ));

    out.push_str("## The runs of the night\n\n");
    out.push_str(
        "| run | lead | lane | ended | attempts | verify exit | dirty files | answer | took |\n",
    );
    out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
    if m.run_rows.is_empty() {
        out.push_str(&format!("| {} | | | | | | | | |\n", NO_DATA));
    }
    for r in &m.run_rows {
        out.push_str(&run_row(r));
        out.push('\n');
    }
    out.push('\n');

    out.push_str("## What the night proposed\n\n");
    if page.proposals.is_empty() {
        out.push_str(
            "Nothing crossed a line tonight: nothing crossed, and the numbers above are the whole \
             of what the records said.\n\n",
        );
    } else {
        for p in page.proposals {
            out.push_str(&format!(
                "- proposals/{} — {}. It is text: no change is in it, and none was made.\n",
                p.slug, p.title
            ));
        }
        out.push('\n');
    }
    let stale = if page.stale.is_empty() {
        "none".to_string()
    } else {
        page.stale.join(", ")
    };
    out.push_str(&format!(
        "A proposal directory this night did not write is stale, and stays where it is: the nightly \
         never deletes a page a human may not have read yet. Stale from an earlier night: {}.\n\n",
        stale
    ));
    out.push_str(
        "Nothing was written outside the output directory this run was given, and no repository \
         path was opened for writing. The owner's core rules change through the coordinator, and \
         this job has neither read nor written one.\n",
    );
    out
}

/// What the daily package says, and what the report says about it.
fn package_lines(items: &[PackageItem], fired: usize, date: &str) -> String {
    let ranking = RANKING;
    let mut out = String::new();
    out.push_str(
        "**Nothing here was applied.** This job reports and proposes only: it changed no rule, no \
         gate, no config and no line of code, and it applies nothing it proposed. The owner's core \
         rules change through the coordinator, and only in a change of the coordinator's own; this \
         page is evidence for such a change, never the change itself.\n\n",
    );
    if items.is_empty() {
        out.push_str(&format!(
            "Nothing is on this page: nothing crossed a threshold in the night of {date}. The \
             numbers are in `report-{date}.md`, which prints all twelve thresholds fired and quiet \
             alike.\n"
        ));
        return out;
    }
    let dropped = fired.saturating_sub(items.len());
    let shown = if items.len() == 1 {
        "one".to_string()
    } else {
        items.len().to_string()
    };
    out.push_str(&format!(
        "The night: {date}. {fired} {}, and the {shown} that would save the most {} below, ranked \
         {ranking}.{} A finding that is not on this page is still a full package under \
         `proposals/`, and the whole set is listed in `report-{date}.md`.\n\n",
        if fired == 1 {
            "finding crossed a line"
        } else {
            "findings crossed a line"
        },
        if items.len() == 1 { "is" } else { "are" },
        if dropped == 0 {
            String::new()
        } else {
            format!(
                " {dropped} stayed out of the ranking, each with its own numbers and its check."
            )
        },
    ));
    out.push_str(
        "An item is one paragraph: `Measured` is the number the threshold line read, `Would save` is \
         what a change would take away in this window, `Asks` is the change in a line, `Check` is a \
         predicate over the metric lines of a later report — read by number, with no sentence to \
         interpret — and `Package` is the directory holding the full proposal, its evidence rows and \
         its risks.\n\n",
    );
    for (i, it) in items.iter().enumerate() {
        out.push_str(&format!(
            "{}. **{} — {}.** Measured: {}, against the line \"{}\". Would save {}. Asks: {} Check: \
             {}. Package: proposals/{}/\n\n",
            i + 1,
            it.code,
            it.title,
            it.measured,
            it.limit,
            one(it.saving, &it.unit),
            it.ask,
            it.check,
            it.slug,
        ));
    }
    out.push_str(&format!(
        "The whole night is in `report-{date}.md`, and nothing outside the output directory this run \
         was given was written by it.\n"
    ));
    out
}

/// The daily package: `package-<date>.md`.
pub fn package_md(m: &Metrics, items: &[PackageItem], fired: usize) -> String {
    let mut out = String::new();
    out.push_str("# Lucina Agents: the daily package\n\n");
    out.push_str(&package_lines(items, fired, &m.date));
    out
}

/// A proposal's `proposal.md`.
pub fn proposal_md(p: &Proposal, m: &Metrics) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Proposal: {}\n\n", p.title));
    out.push_str(&format!(
        "Raised by the nightly for {} from {} runs read in the window {}..{}. Threshold {}.\n\n",
        m.date,
        m.runs,
        m.window_from,
        m.date,
        p.codes.join("+")
    ));
    out.push_str(
        "This is a page of text. It reports and proposes only: no rule, gate, config or line of \
         code was touched, and nothing here was done to the repository.\n\n",
    );
    out.push_str("## What is proposed\n\n");
    for line in &p.what {
        out.push_str(&format!("- {}\n", line));
    }
    out.push_str("\n## Measured numbers\n\n");
    for line in &p.measured {
        out.push_str(&format!("- {}\n", line));
    }
    out.push_str("\n## The alternative\n\n");
    for line in &p.alternative {
        out.push_str(&format!("- {}\n", line));
    }
    out.push_str("\n## The risk\n\n");
    for line in &p.risk {
        out.push_str(&format!("- {}\n", line));
    }
    out.push_str("\n## How this reaches a human\n\n");
    out.push_str(
        "- The package is read by the coordinator, who is the only way the owner's core rules \
         change. A coordinator who agrees turns it into a change of its own; one who does not files \
         it away, and the next night writes the same page again if the number still crosses.\n",
    );
    out.push_str(&format!(
        "- The numbers are repeated from the report of {}, and the rows behind them are in \
         evidence/metrics.csv. Neither holds anything a run said.\n",
        m.date
    ));
    out.push_str(
        "- Nothing here is checked out, edited or run: the nightly has no power to do any \
                  of it, which is why the coordinator reads it rather than reviews a change.\n",
    );
    out
}

/// A proposal's `evidence/metrics.csv`: metric rows, never a sentence and never message text.
pub fn evidence_csv(p: &Proposal, _m: &Metrics) -> String {
    let mut out = String::from("metric,scope,count\n");
    for row in &p.evidence {
        out.push_str(row);
        out.push('\n');
    }
    out
}

/// A proposal's `check.md`: how the owner would know the proposal worked.
pub fn check_md(p: &Proposal, m: &Metrics) -> String {
    let mut out = String::new();
    out.push_str("# How the owner knows this worked\n\n");
    out.push_str(&format!(
        "Re-run the nightly the way the timer does — `agent-lessons --date <the day>` — and read \
         the metric this package is about. The report of {} measured {} runs; the next nights say \
         what the same numbers became.\n\n",
        m.date, m.runs
    ));
    for line in &p.check {
        out.push_str(&format!("- {}\n", line));
    }
    out.push_str("\n## What must not happen\n\n");
    out.push_str(
        "- The nightly applies nothing and changes nothing: it reads records and writes pages. If \
         a rule, a gate or a config differs from last week, the coordinator changed it, not this \
         job, and this package is not evidence that anyone did.\n",
    );
    out.push_str(
        "- A package that is not stale is a package nobody read: leaving it under the proposals \
         directory is the whole of what happens to it here.\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page<'a>(
        m: &'a Metrics,
        t: &'a [Threshold],
        p: &'a [Proposal],
        stale: &'a [String],
    ) -> Page<'a> {
        Page {
            m,
            thresholds: t,
            proposals: p,
            items: &[],
            lane_dir: "/lane",
            state_dir: "/state",
            stale,
        }
    }

    fn item(code: &'static str, saving: usize, unit: &str) -> PackageItem {
        PackageItem {
            code,
            title: format!("{code} says it crossed a line"),
            measured: format!("{saving} of 6"),
            limit: "2".into(),
            saving,
            unit: unit.into(),
            ask: format!("do the one thing {code} asks for."),
            check: format!("M7 {code} < {saving}"),
            slug: format!("{code}-slug"),
        }
    }

    #[test]
    fn the_package_page_says_what_it_is_and_ranks_what_it_holds() {
        let m = Metrics {
            date: "2026-12-01".into(),
            runs: 17,
            ..Default::default()
        };
        let items = vec![item("T11", 6, "run"), item("T9", 4, "attempt")];
        let text = package_md(&m, &items, 2);
        // What it is: a page of text, applied by nobody, decided by the coordinator.
        for want in [
            "Nothing here was applied",
            "coordinator",
            "ranked",
            "would save",
            "report-2026-12-01.md",
        ] {
            assert!(
                text.contains(want),
                "the package page omits {want:?}:\n{text}"
            );
        }
        // One paragraph per item, with its four parts and its path.
        for (n, it) in items.iter().enumerate() {
            let head = format!("{}. **{} — ", n + 1, it.code);
            assert!(text.contains(&head), "no item {n}: {text}");
            for part in [
                "Measured:",
                "Would save",
                "Asks:",
                "Check:",
                &format!("Package: proposals/{}/", it.slug),
            ] {
                assert!(text.contains(part), "an item lacks {part:?}:\n{text}");
            }
        }
        let at = |c: &str| text.find(&format!("**{c} —")).expect("an item");
        assert!(at("T11") < at("T9"), "the page is not in its own order");
        assert!(
            text.contains("6 runs"),
            "the saving is not counted out: {text}"
        );
        // And it is a page, not a change.
        for never in ["```diff", "+++", "AGENTS.md", "systemctl", "/home/"] {
            assert!(
                !text.contains(never),
                "the package holds {never:?}:\n{text}"
            );
        }
    }

    #[test]
    fn a_page_of_one_finding_reads_as_one_finding() {
        // A quiet-but-not-silent night: one line crossed, one item, and the page says "one".
        let m = Metrics {
            date: "2026-12-01".into(),
            runs: 7,
            ..Default::default()
        };
        let items = [item("T10", 1, "run")];
        let text = package_md(&m, &items, 1);
        for want in [
            "1 finding crossed a line",
            "the one that would save the most is below",
            "Would save 1 run.",
        ] {
            assert!(
                text.contains(want),
                "a page of one finding never says it holds one ({want:?}):\n{text}"
            );
        }
        for never in ["1 findings", "1 items", "stayed out of the ranking"] {
            assert!(!text.contains(never), "the page says {never:?}:\n{text}");
        }
        // And the report counts the night the same way the page does.
        let fired = [Threshold {
            code: "T10",
            what: "runs that ended with no lane left to try",
            value: "1 run".into(),
            limit: "1 run".into(),
            fired: true,
            slug: "a-lane-ran-out-of-quota",
        }];
        let none: Vec<Proposal> = Vec::new();
        let stale: Vec<String> = Vec::new();
        let report = render(&Page {
            m: &m,
            thresholds: &fired,
            proposals: &none,
            items: &items,
            lane_dir: "/lane",
            state_dir: "/state",
            stale: &stale,
        });
        assert!(
            report.contains("1 item, ranked"),
            "the report calls a single item plural:\n{report}"
        );
        assert!(
            report.contains("all 1 finding that crossed a line"),
            "the report counts one crossed line as several:\n{report}"
        );
    }

    #[test]
    fn the_report_points_at_the_package_page_written_with_it() {
        let m = Metrics {
            date: "2026-12-01".into(),
            runs: 17,
            ..Default::default()
        };
        let none: Vec<Threshold> = Vec::new();
        let no: Vec<Proposal> = Vec::new();
        let stale: Vec<String> = Vec::new();
        let text = render(&page(&m, &none, &no, &stale));
        assert!(
            text.contains("package-2026-12-01.md"),
            "the long page never names the short one: {text}"
        );
        assert!(
            text.contains("## The daily package"),
            "the report has no section for the package: {text}"
        );
        assert!(
            text.contains("ranked"),
            "the report does not say the package is ranked: {text}"
        );
    }

    #[test]
    fn a_quiet_night_pages_says_there_was_nothing_to_page() {
        let m = Metrics {
            date: "2026-12-01".into(),
            runs: 17,
            ..Default::default()
        };
        let text = package_md(&m, &[], 0);
        assert!(
            text.contains("nothing crossed a threshold"),
            "a quiet page does not say so: {text}"
        );
        assert!(
            !text.contains("\n1. "),
            "a quiet page put an item on itself: {text}"
        );
        assert!(
            text.contains("Nothing here was applied"),
            "a quiet page forgets what it is: {text}"
        );
    }

    #[test]
    fn the_page_names_every_number_it_owes_the_brief() {
        let m = Metrics {
            date: "2026-12-01".into(),
            window_from: "2026-11-18".into(),
            window_days: 14,
            ..Default::default()
        };
        let empty: Vec<Threshold> = Vec::new();
        let none: Vec<Proposal> = Vec::new();
        let stale: Vec<String> = Vec::new();
        let text = render(&page(&m, &empty, &none, &stale));
        for label in [
            "M1", "M2", "M3", "M4", "M5", "M6", "M7", "M8", "M9", "M10", "M11", "M12", "M13",
            "M14", "M15",
        ] {
            assert!(text.contains(label), "the report has no {label} line");
        }
        assert!(text.contains("2026-12-01"), "the report is not dated");
        assert!(
            text.contains("not recorded"),
            "the report never says what it cannot say"
        );
        assert!(
            text.contains("reports and proposes only"),
            "the page does not say what the job is allowed to do"
        );
    }

    #[test]
    fn a_proposal_page_has_the_four_parts_and_no_change_in_it() {
        let m = Metrics {
            date: "2026-12-01".into(),
            ..Default::default()
        };
        let p = Proposal {
            slug: "verify-failure-rate".into(),
            title: "the verify step fails on a third of the runs".into(),
            codes: vec!["T2"],
            what: vec!["one sentence".into()],
            measured: vec!["verify_failed: 4 of 12".into()],
            alternative: vec!["another sentence".into()],
            risk: vec!["what could go wrong".into()],
            evidence: vec!["M10,,-,4".into()],
            check: vec!["how to tell it worked".into()],
        };
        let text = proposal_md(&p, &m);
        for part in [
            "What is proposed",
            "Measured numbers",
            "The alternative",
            "The risk",
            "How this reaches a human",
        ] {
            assert!(text.contains(part), "the proposal has no {part}: {text}");
        }
        assert!(!text.contains("```diff"), "a proposal carries a diff");
        assert!(!text.contains("++ "), "a proposal carries a patch line");
        for forbidden in [
            "AGENTS.md",
            "docs/agent-guidelines.md",
            "deploy/",
            ".timer",
            "crates/",
        ] {
            assert!(
                !text.contains(forbidden),
                "the proposal names a protected path: {forbidden}"
            );
        }
        let evidence = evidence_csv(&p, &m);
        assert!(
            evidence.starts_with("metric,"),
            "not a csv header: {evidence}"
        );
        assert!(evidence.contains("M10"), "the evidence has no metric row");
        let check = check_md(&p, &m);
        assert!(
            check.contains("how the owner would know") || check.contains("How the owner knows")
        );
        assert!(check.contains("agent-lessons"));
    }

    #[test]
    fn every_metric_line_is_one_line_and_says_the_window_it_covers() {
        let m = Metrics {
            date: "2026-12-01".into(),
            window_from: "2026-11-18".into(),
            window_days: 14,
            runs: 17,
            ..Default::default()
        };
        let text = render(&page(&m, &[], &[], &[]));
        for code in ["M1", "M2", "M13", "M15"] {
            let hits: Vec<&str> = text
                .lines()
                .filter(|l| l.starts_with(&format!("- **{code}**")))
                .collect();
            assert_eq!(hits.len(), 1, "{code} is not printed on exactly one line");
            assert!(!hits[0].contains('\n'));
        }
        assert!(text.contains("2026-11-18..2026-12-01"));
        assert!(text.contains("- **Not recorded**"));
        assert!(text.contains("| run |"));
    }

    #[test]
    fn a_quiet_night_and_an_empty_one_say_so_in_words() {
        let m = Metrics {
            date: "2026-12-01".into(),
            ..Default::default()
        };
        let text = render(&page(&m, &[], &[], &[]));
        assert!(text.contains("nothing crossed"));
        let empty = Metrics {
            date: NO_DATA.into(),
            window_from: NO_DATA.into(),
            ..Default::default()
        };
        let text = render(&page(&empty, &[], &[], &[]));
        assert!(text.contains("0 runs in the window"));
        assert!(text.contains(NO_DATA));
    }

    #[test]
    fn a_threshold_line_says_fired_or_quiet_and_where_it_writes() {
        let m = Metrics {
            date: "2026-12-01".into(),
            ..Default::default()
        };
        let rows = vec![
            Threshold {
                code: "T1",
                what: "runs that end dirty",
                value: "2 runs".into(),
                limit: "2 runs".into(),
                fired: true,
                slug: "runs-end-with-a-dirty-workspace",
            },
            Threshold {
                code: "T3",
                what: "the retry share",
                value: "5 of 17 (29%)".into(),
                limit: "40%".into(),
                fired: false,
                slug: "most-runs-need-more-than-one-go",
            },
        ];
        let text = render(&page(&m, &rows, &[], &[]));
        assert!(text.contains("- **T1** fired"));
        assert!(text.contains("proposals/runs-end-with-a-dirty-workspace"));
        assert!(text.contains("- **T3** quiet"));
        assert!(!text.contains("proposals/most-runs-need-more-than-one-go"));
        assert!(text.contains("stale"));
    }
}
