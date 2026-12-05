//! git, and the one thing a single line cannot say: is it in a `#[cfg(test)]` module?
//!
//! `diff` reads `git diff --unified=0` and keeps the added lines with their new-file
//! line numbers. `tree` asks `git grep` for the lines that could match anything and
//! re-checks them here, so the rules in [`crate::rules`] stay the only judge. Both
//! hand the line to [`crate::rules::scan_with`] with `in_cfg_test` from
//! [`cfg_test_flags`] — which needs the whole file, and so is fetched only for the
//! `.rs` files that actually carry an `apr_` id outside test material.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::rules::{scan_with, Ctx, Hit};

/// What a scan reads: a line, in a file, at a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    pub path: String,
    pub line: u32,
    pub text: String,
}

/// How far back the first tick of `watch` looks in a branch it has not seen before.
pub const FIRST_SCAN_COMMITS: usize = 200;

/// Git's empty tree, the base a root commit added everything on top of.
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// A git repository to scan.
#[derive(Debug, Clone)]
pub struct Repo {
    dir: PathBuf,
}

impl Repo {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new("git");
        // `core.quotePath=false`: a non-ASCII path comes back as itself, so a
        // `+++ b/<path>` line and a `git show` argument say the same thing.
        c.arg("-c")
            .arg("core.quotePath=false")
            .arg("-C")
            .arg(&self.dir)
            .args(args);
        c
    }

    /// `git -C <dir> <args>`; an error names the command and git's complaint, and
    /// nothing else.
    fn git(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = self
            .cmd(args)
            .output()
            .with_context(|| format!("running git {}", args[0]))?;
        if !out.status.success() {
            bail!(
                "git {} failed: {}",
                args.join(" "),
                clip(&String::from_utf8_lossy(&out.stderr))
            );
        }
        Ok(out.stdout)
    }

    /// Like [`Repo::git`], where exit 1 is "nothing matched" and not a failure.
    fn git_looking(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = self
            .cmd(args)
            .output()
            .with_context(|| format!("running git {}", args[0]))?;
        match out.status.code() {
            Some(0) | Some(1) => Ok(out.stdout),
            _ => bail!(
                "git {} failed: {}",
                args.join(" "),
                clip(&String::from_utf8_lossy(&out.stderr))
            ),
        }
    }

    /// The added lines between two commits, numbered in `head`.
    pub fn diff_added(&self, base: &str, head: &str) -> Result<Vec<Added>> {
        let out = self.git(&["diff", "--no-color", "--unified=0", base, head])?;
        Ok(parse_diff(&String::from_utf8_lossy(&out)))
    }

    /// A file's content at a rev (empty when git has nothing to say about it).
    pub fn show(&self, rev: &str, path: &str) -> Result<String> {
        let out = self.git_looking(&["cat-file", "-p", &format!("{rev}:{path}")])?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Every line at a rev that could match a rule: one grep for the three token
    /// rules, one for the `@` of an address, and that last one under `tools/` only.
    pub fn tree_candidates(&self, rev: &str) -> Result<Vec<Added>> {
        let mut lines = self.grep(rev, "(KEEP_|secret://|apr_)", &[])?;
        lines.extend(self.grep(rev, "@", &["--", "tools/"])?);
        Ok(lines)
    }

    fn grep(&self, rev: &str, pattern: &str, paths: &[&str]) -> Result<Vec<Added>> {
        let mut args = vec!["grep", "-n", "-I", "--no-color", "-E", pattern, rev];
        args.extend(paths);
        let out = self.git_looking(&args)?;
        Ok(parse_grep(&String::from_utf8_lossy(&out), rev))
    }

    /// `git fetch --prune origin`.
    pub fn fetch_prune(&self) -> Result<()> {
        self.git(&["fetch", "--prune", "origin"]).map(|_| ())
    }

    /// Is this object in the repository? A state file written before a history was
    /// rewritten names commits that are simply not here.
    pub fn git_has_object(&self, spec: &str) -> bool {
        self.cmd(&["cat-file", "-e", spec])
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// Every remote branch and tag as `(ref, commit)`.
    pub fn ls_remote(&self) -> Result<Vec<(String, String)>> {
        let out = self.git(&["ls-remote", "--heads", "--tags", "origin"])?;
        let mut refs = Vec::new();
        for l in String::from_utf8_lossy(&out).lines() {
            let Some((sha, r)) = l.split_once('\t') else {
                continue;
            };
            // An annotated tag is listed twice: `refs/tags/x^{}` is the tag object,
            // the plain name the commit it points at.
            if r.is_empty() || r.ends_with("^{}") {
                continue;
            }
            if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            refs.push((r.to_owned(), sha.to_owned()));
        }
        Ok(refs)
    }

    /// The commits of a ref that the state has not covered yet.
    ///
    /// `others` are the tips already accounted for on other refs, so the first look
    /// at a branch scans what makes it its own work rather than the whole
    /// repository; with nothing known at all, the first tick takes the last
    /// [`FIRST_SCAN_COMMITS`] commits.
    pub fn new_commits(
        &self,
        head: &str,
        previous: Option<&str>,
        others: &[String],
    ) -> Result<Vec<String>> {
        let mut args: Vec<String> = vec!["rev-list".into()];
        match previous {
            Some(from) => args.push(format!("{from}..{head}")),
            None if others.is_empty() => {
                args.push(head.into());
                args.push("-n".into());
                args.push(FIRST_SCAN_COMMITS.to_string());
            }
            None => {
                args.push(head.into());
                for o in others {
                    args.push(format!("^{o}"));
                }
            }
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.git_looking(&refs)?;
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .map(str::to_owned)
            .collect())
    }

    /// The rules over the lines one commit added on top of its first parent. A
    /// merge brings in lines the merged ref was scanned for, so it adds none.
    pub fn commit_hits(&self, commit: &str) -> Result<Vec<Hit>> {
        let parents = self.git(&["rev-list", "--parents", "-n", "1", commit])?;
        let parents = String::from_utf8_lossy(&parents);
        let count = parents.split_whitespace().count();
        if count > 2 {
            // A merge brings in lines the merged ref was scanned for, so it adds none.
            return Ok(Vec::new());
        }
        // A root commit has no parent to diff against, so its base is the empty tree.
        let parent;
        let base = if count == 1 {
            EMPTY_TREE
        } else {
            parent = format!("{commit}^");
            &parent
        };
        let added = self.diff_added(base, commit)?;
        Ok(self.scan(commit, &added))
    }

    /// The rules over every line of `rev`.
    pub fn tree_hits(&self, rev: &str) -> Result<Vec<Hit>> {
        let added = self.tree_candidates(rev)?;
        Ok(self.scan(rev, &added))
    }

    /// Lines that came from `rev`, with each file's `#[cfg(test)]` map fetched once.
    pub fn scan(&self, rev: &str, lines: &[Added]) -> Vec<Hit> {
        let mut hits = Vec::new();
        let mut cfg: HashMap<String, Vec<bool>> = HashMap::new();
        for a in lines {
            let mut ctx = Ctx::default();
            if needs_cfg_map(&a.path, &a.text) {
                let flags = cfg.entry(a.path.clone()).or_insert_with(|| {
                    cfg_test_flags(&self.show(rev, &a.path).unwrap_or_default())
                });
                ctx.in_cfg_test = flags
                    .get(a.line.saturating_sub(1) as usize)
                    .copied()
                    .unwrap_or(false);
            }
            hits.extend(
                scan_with(&a.path, &a.text, &ctx)
                    .into_iter()
                    .map(|h| h.on(a.line)),
            );
        }
        hits
    }
}

/// A `.rs` line outside test material can be voided by the `#[cfg(test)]` module it
/// sits in, which is the only thing the line itself cannot say. Reading the whole
/// file is worth it for a line that carries one of the three markers.
fn needs_cfg_map(path: &str, text: &str) -> bool {
    path.ends_with(".rs")
        && !crate::rules::is_test_path(path)
        && (text.contains("apr_") || text.contains("KEEP_") || text.contains("secret://"))
}

/// `git grep -n -E <pattern> <rev>`: one `rev:path:line:content` per match. The line
/// number is the first run of digits a colon bounds on both sides, so a path that
/// holds a colon is not read as one.
fn parse_grep(out: &str, rev: &str) -> Vec<Added> {
    let mut lines = Vec::new();
    let prefix = format!("{rev}:");
    for l in out.lines() {
        let rest = l.strip_prefix(prefix.as_str()).unwrap_or(l);
        let Some((path, number, text)) = split_record(rest) else {
            continue;
        };
        let Ok(line) = number.parse::<u32>() else {
            continue;
        };
        lines.push(Added {
            path: path.to_owned(),
            line,
            text: text.to_owned(),
        });
    }
    lines
}

fn split_record(rest: &str) -> Option<(&str, &str, &str)> {
    let mut at = 0usize;
    while let Some(i) = rest[at..].find(':') {
        let colon = at + i;
        let digits = rest[colon + 1..]
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len() - colon - 1);
        if digits > 0 && rest.as_bytes().get(colon + 1 + digits) == Some(&b':') {
            return Some((
                &rest[..colon],
                &rest[colon + 1..colon + 1 + digits],
                &rest[colon + 2 + digits..],
            ));
        }
        at = colon + 1;
    }
    None
}

/// `git diff --unified=0`: the `+` lines of each hunk, numbered in the new file.
pub fn parse_diff(out: &str) -> Vec<Added> {
    let mut lines = Vec::new();
    let mut path = String::new();
    let mut n: u64 = 0;
    for l in out.lines() {
        if let Some(h) = l.strip_prefix("@@") {
            n = hunk_new_start(h).unwrap_or(0);
            continue;
        }
        if let Some(p) = l.strip_prefix("+++ ") {
            // `+++ /dev/null` is a deletion: no new side, so no added line.
            path = p.strip_prefix("b/").unwrap_or("").to_owned();
            continue;
        }
        if l.starts_with("--- ")
            || l.starts_with("diff ")
            || l.starts_with("index ")
            || l.starts_with('\\')
        {
            continue;
        }
        if let Some(t) = l.strip_prefix('+') {
            if !path.is_empty() {
                lines.push(Added {
                    path: path.clone(),
                    line: n.max(1) as u32,
                    text: t.to_owned(),
                });
            }
            n += 1;
        } else if l.starts_with(' ') {
            n += 1;
        }
    }
    lines
}

/// The new-file start of a `@@ -a,b +c,d @@` header, in both the `+c,d` and the
/// single-line `+c` form. Only the range before the closing `@@` is read, so a
/// function signature in the context text cannot be mistaken for it.
fn hunk_new_start(h: &str) -> Option<u64> {
    let body = h.split("@@").next().unwrap_or(h);
    let after = &body[body.rfind(" +")? + 2..];
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// For each line of a Rust file (index 0 is line 1): inside a `#[cfg(test)]` module?
///
/// A brace walk that is blind to comments, strings, raw strings, char literals and
/// lifetimes, so the module's own text cannot end it early. An attribute counts only
/// when it starts its line and the walk is not inside something.
pub fn cfg_test_flags(src: &str) -> Vec<bool> {
    let mut flags = vec![false; src.split('\n').count()];
    let mut stack: Vec<(usize, bool)> = Vec::new();
    let mut pending_at: Option<usize> = None;
    let mut state = State::Normal;
    for (idx, line) in src.split('\n').enumerate() {
        let lineno = idx + 1;
        if state == State::Normal && line.trim_start().starts_with("#[cfg(test)]") {
            pending_at = Some(lineno);
        }
        let cs: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < cs.len() {
            match state {
                State::Normal => match cs[i] {
                    '/' if cs.get(i + 1) == Some(&'/') => break,
                    '/' if cs.get(i + 1) == Some(&'*') => {
                        state = State::Block(1);
                        i += 2;
                    }
                    '"' => {
                        state = State::String;
                        i += 1;
                    }
                    '\'' => i = char_literal(&cs, i).map_or(i + 1, |end| end + 1),
                    'r' if raw_ahead(&cs, i) => match raw_start(&cs, i) {
                        Some((hashes, after)) => {
                            state = State::Raw(hashes);
                            i = after;
                        }
                        None => i += 1,
                    },
                    '{' => {
                        // The attribute line belongs to the module too: a line that is
                        // nothing but `#[cfg(test)]` is test material as well.
                        let was_test = pending_at.is_some();
                        let start = pending_at.take().unwrap_or(lineno);
                        stack.push((start, was_test));
                        i += 1;
                    }
                    '}' => {
                        if let Some((open, was_test)) = stack.pop() {
                            if was_test {
                                for f in &mut flags[(open - 1)..lineno] {
                                    *f = true;
                                }
                            }
                        }
                        i += 1;
                    }
                    _ => i += 1,
                },
                State::Block(depth) => {
                    if cs[i] == '*' && cs.get(i + 1) == Some(&'/') {
                        i += 2;
                        state = if depth == 1 {
                            State::Normal
                        } else {
                            State::Block(depth - 1)
                        };
                    } else if cs[i] == '/' && cs.get(i + 1) == Some(&'*') {
                        i += 2;
                        state = State::Block(depth + 1);
                    } else {
                        i += 1;
                    }
                }
                State::String => {
                    if cs[i] == '\\' {
                        i += 2;
                    } else {
                        i += 1;
                        if cs.get(i - 1) == Some(&'"') {
                            state = State::Normal;
                        }
                    }
                }
                State::Raw(hashes) => {
                    // It ends at a `"` followed by exactly this many `#`.
                    if cs[i] == '"' && (0..hashes).all(|k| cs.get(i + 1 + k) == Some(&'#')) {
                        i += 1 + hashes;
                        state = State::Normal;
                    } else {
                        i += 1;
                    }
                }
            }
        }
    }
    flags
}

/// A char literal at `at`: its closing quote, or `None` when it is a lifetime. A
/// literal is `'x'`, `'\n'`, `'\u{1f600}'`: a quote within twelve characters.
fn char_literal(cs: &[char], at: usize) -> Option<usize> {
    (at + 2 < cs.len()).then_some(())?;
    (at + 2..=(at + 12).min(cs.len() - 1)).find(|&j| cs[j] == '\'')
}

/// Is the `r` the start of a raw string rather than a letter of a word?
fn raw_ahead(cs: &[char], at: usize) -> bool {
    matches!(cs.get(at + 1), Some('"') | Some('#')) && (at == 0 || !is_ident_char(cs[at - 1]))
}

/// A raw string at `at`: how many `#`, and the index after the opening quote.
fn raw_start(cs: &[char], at: usize) -> Option<(usize, usize)> {
    let mut i = at + 1;
    let mut hashes = 0;
    while cs.get(i) == Some(&'#') {
        hashes += 1;
        i += 1;
    }
    (cs.get(i) == Some(&'"')).then_some((hashes, i + 1))
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Normal,
    /// A block comment, with its nesting depth.
    Block(usize),
    String,
    /// A raw string with this many `#`.
    Raw(usize),
}

fn clip(s: &str) -> String {
    let s = s.trim();
    let mut out: String = s.chars().take(400).collect();
    if s.chars().count() > 400 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_added_keeps_new_line_numbers() {
        let d = "diff --git a/x.sh b/x.sh\n--- /dev/null\n+++ b/x.sh\n@@ -0,0 +1,3 @@\n+one\n+two\n+three\n";
        let a = parse_diff(d);
        let seen: Vec<(&str, u32)> = a.iter().map(|x| (x.path.as_str(), x.line)).collect();
        assert_eq!(seen, vec![("x.sh", 1), ("x.sh", 2), ("x.sh", 3)]);
    }

    #[test]
    fn diff_added_counts_across_hunks_and_skips_a_deletion() {
        let d = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1,2 @@\n+x\n+y\n@@ -9,0 +20 @@\n+z\ndiff --git a/gone b/gone\n--- a/gone\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-p\n-q\n";
        let a = parse_diff(d);
        let seen: Vec<(&str, u32)> = a.iter().map(|x| (x.path.as_str(), x.line)).collect();
        assert_eq!(seen, vec![("a.rs", 1), ("a.rs", 2), ("a.rs", 20)]);
    }

    #[test]
    fn hunk_start_parses_both_forms() {
        assert_eq!(hunk_new_start(" -1,3 +4,5 @@ fn x()"), Some(4));
        assert_eq!(hunk_new_start(" -9,0 +20 @@"), Some(20));
    }

    #[test]
    fn grep_record_splits_on_the_line_number() {
        assert_eq!(
            split_record("src/a.rs:12:let x = 1;"),
            Some(("src/a.rs", "12", "let x = 1;"))
        );
        assert_eq!(
            split_record("a:b/c.rs:7:@ me.io"),
            Some(("a:b/c.rs", "7", "@ me.io"))
        );
        assert_eq!(split_record("nocolon"), None);
    }

    #[test]
    fn cfg_flags_reach_the_module_and_no_further() {
        let src = "use std::fmt;\n\npub fn real() -> u32 { 1 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { assert!(x(\"apr_AbCdEfGhIjKlMnOpQrStUv\")); }\n}\n\nfn after() {}\n";
        let f = cfg_test_flags(src);
        assert!(f[4] && f[5] && f[6] && f[7], "the module is flagged");
        assert!(!f[2] && !f[9], "and nothing around it");
    }

    #[test]
    fn cfg_flags_ignore_braces_in_strings_comments_and_raw_strings() {
        let src = "#[cfg(test)]\nmod tests {\n    let s = \"a } brace in a string\";\n    let r = r#\"} and \" a quote\"#;\n    // } in a comment\n    let c = '}';\n    let g = |_: &'a str| {};\n    /* } a block\n         comment } */\n}\nfn after() {}\n";
        let f = cfg_test_flags(src);
        assert!(f.iter().take(10).all(|&x| x), "the module runs to line 10");
        assert!(!f[10], "and no further");
    }

    #[test]
    fn cfg_flags_leave_a_file_without_the_attribute_alone() {
        assert!(cfg_test_flags("fn a() {}\nfn b() {}\n").iter().all(|&x| !x));
    }

    #[test]
    fn cfg_flags_do_not_read_the_attribute_inside_a_comment() {
        let src = "//! example:\n//! #[cfg(test)]\n//! mod t {\nfn a() {}\nfn b() {}\n}\n";
        assert!(cfg_test_flags(src).iter().all(|&x| !x));
    }

    #[test]
    fn needs_cfg_map_only_for_the_case_that_can_be_voided() {
        let id = "apr_AbCdEfGhIjKlMnOpQrStUv";
        assert!(needs_cfg_map("crates/x/src/approvals.rs", id));
        assert!(
            !needs_cfg_map("crates/x/tests/api.rs", id),
            "a test path is already void"
        );
        assert!(!needs_cfg_map("crates/x/src/lib.rs", "no id here"));
        assert!(
            !needs_cfg_map("tools/run.sh", id),
            "only .rs files have modules"
        );
    }
}
