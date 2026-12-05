//! The one page a day the coordinator is meant to read (LA-C087): the package, its ranking, and
//! the mechanical check every item carries.
//!
//! A night of runs raises a stream of proposal packages. The coordinator asked for one short page
//! instead: at most five items, ranked by what they would save, each one paragraph saying the
//! numbers it measured, the change it asks for, and the check that would tell a human the change
//! worked. These tests are about that page — and about the page existing at all when the night had
//! nothing to say.

mod support;

use support::*;

/// The most a package may hold.
const MAX: usize = 5;

/// A night that crossed a line: the big fixture, ten thresholds fired.
fn crossed() -> (World, String) {
    let w = world("corpus");
    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    let text = package(&w);
    (w, text)
}

/// What the page says before its first item.
fn preamble(text: &str) -> String {
    let cut = text
        .find("\n1. ")
        .unwrap_or_else(|| panic!("the package has no first item:\n{text}"));
    text[..cut].to_string()
}

#[test]
fn the_nightly_writes_a_package_next_to_the_report() {
    let w = world("corpus");
    let run = nightly(&w, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    assert!(
        w.out.join(format!("package-{DATE}.md")).is_file(),
        "the run wrote no package: {:?}",
        list(&w.out)
    );
    assert!(!package(&w).is_empty(), "the package is an empty file");
}

#[test]
fn the_package_states_at_the_top_that_nothing_was_applied() {
    let (_w, text) = crossed();
    let head = preamble(&text);
    assert!(
        has(&head, "Nothing here was applied"),
        "the page does not open by saying it changed nothing:\n{head}"
    );
    assert!(
        has(&head, "coordinator"),
        "the page never says whose decision a rule is:\n{head}"
    );
    // And the ranking rule is on the page, not only in the order of the items.
    assert!(
        has(&head, "ranked") && has(&head, "would save"),
        "the page does not state how it ranked its items:\n{head}"
    );
}

#[test]
fn a_package_holds_five_items_at_most_and_names_the_rest() {
    let (w, text) = crossed();
    let items = package_items(&text);
    let fired: Vec<&str> = FIRED.to_vec();
    assert!(
        fired.len() > MAX,
        "the fixture night no longer crosses more lines than a package may hold"
    );
    assert_eq!(
        items.len(),
        MAX,
        "a night that fired {} thresholds wrote {} items, not {}",
        fired.len(),
        items.len(),
        MAX
    );
    let head = preamble(&text);
    assert!(
        has(&head, "Five") || has(&head, "5"),
        "the page does not say how much it left out:\n{head}"
    );
    // What the page left out is still a package on disk, still named in the report.
    let codes: Vec<String> = items.iter().map(|i| item_code(i)).collect();
    let r = report(&w);
    for code in FIRED.iter().filter(|c| !codes.iter().any(|i| i == *c)) {
        let row = line(&r, code);
        assert!(has(row, "fired"), "{code} did not fire: {row}");
        let slug = row
            .split("proposals/")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .unwrap_or_else(|| panic!("{code} names no package: {row}"))
            .trim_end_matches([',', '.']);
        assert!(
            !has(&text, slug),
            "{code} was left out of the ranking and its slug is in the page anyway"
        );
        assert!(
            proposal_files(&w, slug).contains(&"proposal.md".to_string()),
            "the page dropped {code} and the nightly deleted its package"
        );
    }
}

#[test]
fn the_items_are_the_ones_that_save_the_most_in_that_order() {
    let (_w, text) = crossed();
    let codes: Vec<String> = package_items(&text).iter().map(|i| item_code(i)).collect();
    // The fixture night saves, per finding: 4 attempts stopped on quota (T9), then three each — 3
    // unanswered runs (T5), 3 refusal events (T7), 3 unusable records (T8), 3 numbers not measured
    // (T12) — before the pairs (T1, T2, T4) and the single (T10). Ties break on the threshold code.
    // T11 is not among them: it measures nothing and never fires (LA-C087).
    assert_eq!(
        codes,
        vec!["T9", "T5", "T7", "T8", "T12"],
        "the package is not ranked by what a change would save"
    );
}

#[test]
fn the_saving_an_item_states_falls_down_the_page() {
    let (_w, text) = crossed();
    let items = package_items(&text);
    let mut savings = Vec::new();
    for item in &items {
        let words: Vec<&str> = item.split_whitespace().collect();
        let at = words
            .iter()
            .position(|w| *w == "save")
            .unwrap_or_else(|| panic!("an item states no saving: {item}"));
        let n: usize = words
            .get(at + 1)
            .unwrap_or_else(|| panic!("no number after the saving in {item}"))
            .parse()
            .unwrap_or_else(|_| panic!("the saving is not a number in {item}"));
        savings.push(n);
    }
    let mut sorted = savings.clone();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    assert_eq!(
        savings, sorted,
        "the items do not fall in the order their own numbers say: {savings:?}"
    );
    assert!(
        savings.iter().all(|n| *n > 0),
        "an item that saves nothing is on the page: {savings:?}"
    );
}

#[test]
fn every_item_is_one_paragraph_with_numbers_a_proposal_a_check_and_a_path() {
    let (w, text) = crossed();
    let items = package_items(&text);
    assert!(!items.is_empty(), "the package has no items");
    for item in &items {
        assert!(
            !item.contains("\n\n"),
            "an item is more than one paragraph:\n{item}"
        );
        assert!(
            has(item, "Measured"),
            "an item states no measured numbers: {item}"
        );
        assert!(
            item.chars().any(|c| c.is_ascii_digit()),
            "an item carries no number: {item}"
        );
        assert!(
            has(item, "Asks"),
            "an item does not say what is proposed: {item}"
        );
        assert!(has(item, "Check:"), "an item carries no check: {item}");
        let slug = item
            .split("proposals/")
            .nth(1)
            .unwrap_or_else(|| panic!("an item names no proposal directory: {item}"))
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_string();
        assert!(
            has(&slug, "-") && !slug.contains(' ') && !slug.contains(".."),
            "not a proposal directory: {item}"
        );
        assert!(
            proposal_files(&w, &slug).contains(&"proposal.md".to_string()),
            "the item points at proposals/{slug}, which the run did not write"
        );
    }
}

#[test]
fn an_items_check_is_a_metric_and_a_comparison_and_not_a_sentence() {
    let (_w, text) = crossed();
    for item in package_items(&text) {
        let check = item_check(&item);
        assert!(
            !check.is_empty(),
            "an item carries nothing to check: {item}"
        );
        assert!(
            has(&check, "<") || has(&check, "="),
            "the check is not a comparison a later night can evaluate: {check:?}"
        );
        assert!(
            has(&check, "M") || has(&check, "Not recorded"),
            "the check names no metric line: {check:?}"
        );
        assert!(
            !check.ends_with('.') && check.matches(' ').count() <= 12,
            "the check is a sentence, not a predicate: {check:?}"
        );
        assert!(
            !has(&check, "ask"),
            "the check asks a human instead of reading a number: {check:?}"
        );
    }
}

#[test]
fn a_night_that_crossed_nothing_writes_a_package_that_says_so() {
    let w = world("corpus");
    let run = bare(&[
        "--lane-dir",
        w.root.join("nowhere-lane").to_str().unwrap(),
        "--state-dir",
        w.root.join("nowhere-state").to_str().unwrap(),
        "--out",
        w.out.to_str().unwrap(),
        "--date",
        DATE,
    ]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let text = package(&w);
    assert!(
        has(&text, "nothing crossed a threshold"),
        "a quiet night wrote a package that does not say it was quiet:\n{text}"
    );
    assert!(
        package_items(&text).is_empty(),
        "a quiet night put items on the page:\n{text}"
    );
    assert!(
        has(&text, "Nothing here was applied"),
        "the quiet page forgets what it is:\n{text}"
    );
}

#[test]
fn the_guideline_finding_is_on_no_page_and_in_no_nights_packages() {
    // T11 keeps its code and its line in the report; it is never an item, because the records this
    // job reads hold no agent version (LA-C087).
    let (_w, text) = crossed();
    let ranked: Vec<String> = package_items(&text).iter().map(|i| item_code(i)).collect();
    assert!(
        !ranked.iter().any(|c| c == "T11"),
        "the page ranked a finding that measures nothing: {ranked:?}"
    );
    let v = world(LANE_ONLY_CORPUS);
    let run = nightly(&v, &["--date", DATE]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    let codes: Vec<String> = package_items(&package(&v))
        .iter()
        .map(|i| item_code(i))
        .collect();
    assert_eq!(
        codes,
        vec!["T12"],
        "a night of lane runs alone was ranked on anything: {codes:?}"
    );
    assert!(
        !proposals(&v).contains(&"the-guideline-version-is-not-recorded".to_string()),
        "the guideline package was written anyway: {:?}",
        proposals(&v)
    );
}

#[test]
fn the_package_is_the_same_bytes_when_the_night_is_rerun() {
    let w = world("corpus");
    nightly(&w, &["--date", DATE]);
    let first = read(&w.out.join(format!("package-{DATE}.md")));
    nightly(&w, &["--date", DATE]);
    assert_eq!(
        first,
        read(&w.out.join(format!("package-{DATE}.md"))),
        "a rerun of one night wrote a different page"
    );
}

#[test]
fn the_package_is_a_page_and_not_a_change() {
    let (_w, text) = crossed();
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
        // The page must never read as a change that happened. The one sentence about applying
        // anything is the disclaimer that nothing was applied, tested above.
        "I applied",
        "we applied",
        "has been applied",
        "is applied",
        "installed",
        "enabled",
        "patch",
    ] {
        assert!(
            !has(&text, forbidden),
            "the package names {forbidden:?}, which it may never do:\n{text}"
        );
    }
    for line in text.lines() {
        assert!(
            !(line.trim_start().starts_with('/') && line.contains("/home/")),
            "the package holds an absolute path: {line}"
        );
    }
    assert!(
        has(&text, &format!("report-{DATE}.md")),
        "the page never points at the report it is taken from"
    );
}
