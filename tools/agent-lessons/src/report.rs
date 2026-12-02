//! The page the nightly writes (LA-C085).
//!
//! Markdown, in a fixed order, with no time of its own: the only date in it is the day the corpus
//! speaks for. The same records give the same bytes, which is what lets the owner keep the reports
//! and diff one night against the next.
//!
//! A number the records cannot give is printed as `not recorded`. A count of runs is given as
//! `x of y` wherever a rate appears, never as a percentage alone.

use crate::model::{Metrics, Proposal, Threshold};

/// What the page is built from: the numbers, the thresholds, the proposals, and the three paths the
/// records were read from — printed so a report says what it looked at.
pub struct Page<'a> {
    pub m: &'a Metrics,
    pub thresholds: &'a [Threshold],
    pub proposals: &'a [Proposal],
    pub lane_dir: &'a str,
    pub state_dir: &'a str,
    /// Proposal directories under `--out` that this run did not raise: left from an older night.
    pub stale: &'a [String],
}

/// The dated report.
pub fn render(_page: &Page) -> String {
    // stub: the green commit fills this in.
    "# Lucina Agents: nightly lessons\n".to_string()
}

/// A proposal's `proposal.md`.
pub fn proposal_md(_p: &Proposal, _m: &Metrics) -> String {
    String::new()
}

/// A proposal's `evidence/metrics.csv`: metric rows, never a sentence and never message text.
pub fn evidence_csv(_p: &Proposal, _m: &Metrics) -> String {
    String::new()
}

/// A proposal's `check.md`: how the owner would know the proposal worked.
pub fn check_md(_p: &Proposal, _m: &Metrics) -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page<'a>(m: &'a Metrics, t: &'a [Threshold], p: &'a [Proposal], stale: &'a [String]) -> Page<'a> {
        Page {
            m,
            thresholds: t,
            proposals: p,
            lane_dir: "/lane",
            state_dir: "/state",
            stale,
        }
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
            "M1", "M2", "M3", "M4", "M5", "M6", "M7", "M8", "M9", "M10", "M11", "M12", "M13", "M14",
            "M15",
        ] {
            assert!(text.contains(label), "the report has no {label} line");
        }
        assert!(text.contains("2026-12-01"), "the report is not dated");
        assert!(text.contains("not recorded"), "the report never says what it cannot say");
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
        for forbidden in ["AGENTS.md", "docs/agent-guidelines.md", "deploy/", ".timer", "crates/"] {
            assert!(
                !text.contains(forbidden),
                "the proposal names a protected path: {forbidden}"
            );
        }
        let evidence = evidence_csv(&p, &m);
        assert!(evidence.starts_with("metric,"), "not a csv header: {evidence}");
        assert!(evidence.contains("M10"), "the evidence has no metric row");
        let check = check_md(&p, &m);
        assert!(check.contains("how the owner would know") || check.contains("How the owner knows"));
        assert!(check.contains("agent-lessons"));
    }
}
