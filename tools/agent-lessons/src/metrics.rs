//! The numbers of the nightly (LA-C085).
//!
//! Every M-number the brief names, computed from the records and from nothing else. A number the
//! data cannot give — a turn count, a duration for a run that never wrote a timestamp, a guideline
//! version no record carries — is left `None` and printed as `not recorded`. The module never
//! receives a clock, a random source or an environment value, so the same corpus gives the same
//! numbers every time it is read.

use crate::input::Corpus;
use crate::model::Metrics;

/// The day a report with no records at all falls back to.
pub const NO_DATA: &str = "no data";

/// Compute the numbers for `date` (`YYYY-MM-DD`) over `window_days` days ending there. With no
/// date given, the newest timestamp in the corpus is the day: the nightly describes what it read,
/// not what the host thinks the time is.
pub fn compute(_corpus: &Corpus, _date: Option<&str>, _window_days: i64) -> Metrics {
    // stub: the green commit fills this in.
    Metrics {
        date: NO_DATA.into(),
        window_from: NO_DATA.into(),
        window_days: _window_days,
        ..Default::default()
    }
}

/// The median of a sorted-enough list of whole seconds, rounded to the second.
pub fn median(_values: &[i64]) -> Option<i64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_median_of_whole_numbers_needs_a_grammar_of_its_own() {
        // The green commit makes these hold; they are here so it cannot get them wrong quietly.
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[10]), Some(10));
        assert_eq!(median(&[10, 20]), Some(15));
        assert_eq!(median(&[30, 10, 20]), Some(20));
        assert_eq!(median(&[5, 5, 100]), Some(5));
    }
}
