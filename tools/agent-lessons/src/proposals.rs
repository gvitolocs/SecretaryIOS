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

use crate::model::{Metrics, Proposal, Threshold};

/// The smallest corpus that may raise anything. Below it every percentage is one run wide, and a
/// nightly that proposes on one run teaches the owner to ignore it.
pub const MIN_RUNS: usize = 5;

/// The thresholds, in the order the report prints them. `limit` is what the number had to reach.
pub fn thresholds(_m: &Metrics) -> Vec<Threshold> {
    // stub: the green commit fills this in.
    Vec::new()
}

/// The proposals the numbers crossed, ready to write.
pub fn raise(_m: &Metrics, _thresholds: &[Threshold]) -> Vec<Proposal> {
    // stub: the green commit fills this in.
    Vec::new()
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
            assert!(t.code.len() <= 4, "a threshold code longer than T99: {}", t.code);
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
        assert_eq!(slugs.len(), unique.len(), "two thresholds write one directory");
    }

    #[test]
    fn a_small_corpus_raises_nothing() {
        let m = Metrics {
            date: "2026-12-01".into(),
            runs: MIN_RUNS - 1,
            ..Default::default()
        };
        let list = thresholds(&m);
        assert!(list.iter().all(|t| !t.fired), "a corpus of {} raised: {:?}", MIN_RUNS - 1, list.iter().filter(|t| t.fired).map(|t| t.code).collect::<Vec<_>>());
    }
}
