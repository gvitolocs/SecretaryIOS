//! The output: one line per hit, and the exit code the caller acts on.
//!
//! A hit line is `rule path:line`. Nothing else is printed for a hit — the matched
//! text is not in a [`Hit`] and is never added here.

use std::io::Write;

use crate::rules::Hit;

/// Everything the check adds up to this.
pub const EXIT_CLEAN: i32 = 0;
/// A rule fired: the change must not reach GitHub as it is.
pub const EXIT_HIT: i32 = 1;
/// The check itself failed (no git, a bad rev, an unwritable state file), so it
/// says nothing about the change.
pub const EXIT_ERROR: i32 = 2;

/// The lines to print, in a stable order (path, line, rule) and with duplicates
/// merged, so a rerun on the same commit reads the same.
pub fn lines(hits: &[Hit]) -> Vec<String> {
    let mut sorted: Vec<Hit> = hits.to_vec();
    sorted.sort_by(|a, b| (&a.path, a.line, a.rule).cmp(&(&b.path, b.line, b.rule)));
    sorted.dedup();
    sorted.iter().map(Hit::to_line).collect()
}

/// The code a set of hits stands for: the check either found something or it did not.
pub fn code(hits: &[Hit]) -> i32 {
    if hits.is_empty() {
        EXIT_CLEAN
    } else {
        EXIT_HIT
    }
}

/// The report on stdout, and the exit code it stands for.
pub fn report(hits: &[Hit]) -> i32 {
    let out = std::io::stdout();
    let mut w = out.lock();
    for l in lines(hits) {
        // A closed pipe (the caller piped to `head`) is not a failure of the check.
        if writeln!(w, "{l}").is_err() {
            break;
        }
    }
    let _ = w.flush();
    code(hits)
}

/// The complaint, on stderr, and the code that says the check did not run.
pub fn failure(context: &str, e: &anyhow::Error) -> i32 {
    // Only the chain of what went wrong: an error may name a path, never a secret.
    let mut msg = format!("{context}: {e}");
    for cause in e.chain().skip(1) {
        msg.push_str(&format!(": {cause}"));
    }
    eprintln!("session-data-guard: {msg}");
    EXIT_ERROR
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Rule;

    fn hit(rule: Rule, path: &str, line: u32) -> Hit {
        Hit {
            rule,
            path: path.into(),
            line,
        }
    }

    #[test]
    fn lines_are_ordered_and_deduplicated() {
        let hits = vec![
            hit(Rule::SecretRef, "tools/b.sh", 9),
            hit(Rule::KeepSecretName, "tools/a.sh", 3),
            hit(Rule::SecretRef, "tools/b.sh", 9),
            hit(Rule::ApprovalId, "tools/a.sh", 12),
        ];
        assert_eq!(
            lines(&hits),
            vec![
                "keep_secret_name tools/a.sh:3",
                "approval_id tools/a.sh:12",
                "secret_ref tools/b.sh:9"
            ]
        );
    }

    #[test]
    fn a_hit_exits_one_and_none_exits_zero() {
        assert_eq!(code(&[]), EXIT_CLEAN);
        assert_eq!(code(&[hit(Rule::EmailInTools, "tools/x.sh", 1)]), EXIT_HIT);
    }

    #[test]
    fn a_line_names_the_rule_the_file_and_the_number_only() {
        let l = &lines(&[hit(Rule::ApprovalId, "tools/a.sh", 12)])[0];
        assert_eq!(l, "approval_id tools/a.sh:12");
    }
}
