//! The four rules, as one pure function over one line.
//!
//! Everything here is decided by the line's text and the path it came from, so a
//! test can call [`scan`] with a string and nothing else. The rules, written out:
//!
//! | rule | hits | does not hit |
//! |---|---|---|
//! | [`Rule::KeepSecretName`] | a word starting `KEEP_` with `PASSWORD`, `PSW`, `PIN`, `TOKEN`, `SECRET` or `KEY` as one of its `_`-separated segments | the Google Keep notes code (`KEEP_COLORS`, `KEEP_ROTATED`, `KEEP_BACKUP_DIR`, `KEEP_KEYWORDS` …), a name whose keyword is only part of a word, a keyword reached through a longer identifier (`LUCINA_SECRET_KEEP_QWEN_KEY_FILE`), test material ([`is_test_material`]) and a name printed to document it ([`is_doc_prose`]) |
//! | [`Rule::SecretRef`] | `secret://` with a reference after it | a format placeholder ([`is_placeholder_ref`]), a reference in one of the repository's own service projects ([`is_foreign_ref`], [`APP_PROJECTS`]), and test material |
//! | [`Rule::ApprovalId`] | `apr_` + 20 or more of `[A-Za-z0-9_-]`, as its own word | the same id in test material — a path containing `test` or `fixture`, or inside a `#[cfg(test)]` module of a `.rs` file (what [`crate::git`] works out) |
//! | [`Rule::EmailInTools`] | an e-mail address in a file under `tools/` | an address on a domain IANA reserves for documentation, see [`is_doc_domain`] |
//!
//! Test material and documentation are exempt from the first three rules because this
//! repository *defines* these formats: its tests assert on `secret://personal/prod#…` and
//! its design docs print a `KEEP_…_TOKEN` to explain the import. Neither exemption is a
//! list of files, and none of them reaches an address under `tools/` — the owner's e-mail
//! in a helper script has no reading where it documents anything.

use std::fmt;

/// The six words that make a Keep name a secret rather than a note label.
pub const KEEP_KEYWORDS: [&str; 6] = ["PASSWORD", "PSW", "PIN", "TOKEN", "SECRET", "KEY"];

/// The reference scheme the secret broker uses.
pub const SECRET_SCHEME: &str = "secret://";

/// Shortest `apr_` suffix that is an id and not a prefix in prose.
pub const APPROVAL_ID_MIN: usize = 20;

/// The rule a [`Hit`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    KeepSecretName,
    SecretRef,
    ApprovalId,
    EmailInTools,
}

impl Rule {
    /// The name in the output line and in the timeline entry.
    pub fn as_str(&self) -> &'static str {
        match self {
            Rule::KeepSecretName => "keep_secret_name",
            Rule::SecretRef => "secret_ref",
            Rule::ApprovalId => "approval_id",
            Rule::EmailInTools => "email_in_tools",
        }
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One rule that fired on one line. It carries no text from the line: a check
/// against a public repository must not leak what it found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub rule: Rule,
    pub path: String,
    /// 1-based, or 0 when the caller has not said where the line came from —
    /// which is all [`scan`] itself can know.
    pub line: u32,
}

impl Hit {
    /// This hit at a known line number.
    pub fn on(mut self, line: u32) -> Self {
        self.line = line;
        self
    }

    /// `keep_secret_name tools/helper.sh:41` — the whole output line.
    pub fn to_line(&self) -> String {
        format!("{} {}:{}", self.rule, self.path, self.line)
    }
}

/// What the line itself cannot say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ctx {
    /// The line sits inside a `#[cfg(test)]` module.
    pub in_cfg_test: bool,
}

/// The rules over one added line, at an unknown position in its file.
///
/// The [`Hit`]s come back with `line` 0; a caller that knows the number sets it
/// with [`Hit::on`]. For a `.rs` line that lives in a `#[cfg(test)]` module use
/// [`scan_with`] — this one cannot know, and so is strict.
pub fn scan(path: &str, added_line: &str) -> Vec<Hit> {
    scan_with(path, added_line, &Ctx::default())
}

/// [`scan`] with what the file around the line says. One hit per rule per line,
/// however many times the rule matches in it.
pub fn scan_with(path: &str, added_line: &str, ctx: &Ctx) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut push = |rule: Rule| {
        hits.push(Hit {
            rule,
            path: path.to_owned(),
            line: 0,
        })
    };
    let test = is_test_material(path, ctx);
    if !test && !is_doc_prose(path, added_line) && keep_secret_name(added_line) {
        push(Rule::KeepSecretName);
    }
    if !test && secret_refs(added_line).iter().any(|r| is_foreign_ref(r)) {
        push(Rule::SecretRef);
    }
    if !test && approval_id(added_line) {
        push(Rule::ApprovalId);
    }
    if is_tools_path(path) && email(added_line) {
        push(Rule::EmailInTools);
    }
    hits
}

/// Test material, which says what the repository would accept, not what it holds.
///
/// The written void [`Rule::KeepSecretName`], [`Rule::SecretRef`] and [`Rule::ApprovalId`]
/// share. It is not a list of files: it is the two ways this repository marks a line as
/// test material — a path naming `test` or `fixture`, and the `#[cfg(test)]` module
/// [`crate::git`] resolves the line's position in.
pub fn is_test_material(path: &str, ctx: &Ctx) -> bool {
    ctx.in_cfg_test || is_test_path(path)
}

/// Documentation of the formats rather than use of them: a Markdown file, or a Rust
/// doc-comment line. `docs/design/secret-keep.md` has to print a name to explain the
/// Keep import, and `crates/lucina-secrets/src/source_path.rs:240` has to name a prefix
/// to explain the sanitiser. An ordinary `//` comment is not this: a helper script's
/// comment is where the leak actually was.
pub fn is_doc_prose(path: &str, line: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.ends_with(".md") || name.ends_with(".markdown") {
        return true;
    }
    let t = line.trim_start();
    t.starts_with("///") || t.starts_with("//!")
}

/// The projects this repository configures its own services with.
///
/// The written allow rule for [`Rule::SecretRef`], taken from what main held on
/// 2026-12-05: of 140 references, 80 name `lucina`, 4 `apis`, 2 `lucinaos` and one each
/// `agents` and `pokoin`. Those are the application's own vaults, which this repository
/// has always configured in the open. `personal` — the owner's project, the one that
/// leaked — is not in this list and never will be, and a project name that is new here is
/// a hit to be read rather than a silence to be trusted. A reference is exempt only by its
/// own project, so a line naming `lucina` and `personal` together still reports.
pub fn is_foreign_ref(r: &str) -> bool {
    !is_placeholder_ref(r) && !is_app_project(r)
}

/// Is this reference in one of [`APP_PROJECTS`]?
pub fn is_app_project(r: &str) -> bool {
    project_slot(r).is_some_and(|p| APP_PROJECTS.contains(&p))
}

/// The service projects named in [`is_foreign_ref`].
pub const APP_PROJECTS: [&str; 5] = ["lucina", "lucinaos", "apis", "agents", "pokoin"];

/// A reference's project: its first segment, before any `/` or `#`.
fn project_slot(r: &str) -> Option<&str> {
    let end = r.find(['/', '#']).unwrap_or(r.len());
    (!r[..end].is_empty()).then(|| &r[..end])
}

// --- rule 1: keep_secret_name ------------------------------------------------

/// A Keep secret name: a word starting `KEEP_` whose rest holds one of [`KEEP_KEYWORDS`]
/// as a whole segment.
///
/// The name starts a word — `LUCINA_SECRET_KEEP_QWEN_KEY_FILE` is a configuration
/// variable that happens to contain `KEEP_`, not a secret name — and runs to the last
/// of `[A-Z0-9_]`. The keyword is then looked for segment by segment, so
/// `KEEP_DB_PASSWORD` is a name and `KEEP_KEYWORDS` is not: a stored secret is written
/// `…_KEY`, `…_TOKEN`, never a word that merely starts with one.
pub fn keep_secret_name(line: &str) -> bool {
    let b = line.as_bytes();
    let mut from = 0;
    while let Some(i) = find(b, b"KEEP_", from) {
        from = i + 5;
        if i > 0 && is_ident(b[i - 1]) {
            continue;
        }
        let mut end = from;
        while end < b.len() && is_keep_char(b[end]) {
            end += 1;
        }
        // Safe: `end` only stops after an ASCII byte, so it is a char boundary.
        let rest = &line[from..end];
        if rest.split('_').any(|part| KEEP_KEYWORDS.contains(&part)) {
            return true;
        }
    }
    false
}

fn is_keep_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'
}

// --- rule 2: secret_ref ------------------------------------------------------

/// A `secret://` reference that is not a placeholder.
pub fn secret_ref(line: &str) -> bool {
    secret_refs(line).iter().any(|r| !is_placeholder_ref(r))
}

/// Every reference after a `secret://` in the line, cut where a reference cannot
/// continue: whitespace, a quote, a bracket, a comma, a semicolon, an escape or the
/// `|` of an alternation. The empty one is the scheme named on its own, which is not
/// a reference — and neither is the `secret://` inside a regex that writes the format.
pub fn secret_refs(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = find(line.as_bytes(), SECRET_SCHEME.as_bytes(), from) {
        let at = i + SECRET_SCHEME.len();
        let r = cut(line, at);
        from = at + r.len();
        out.push(r);
    }
    out
}

fn is_ref_end(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\'' | '`' | '(' | ')' | '[' | ']' | ',' | ';' | '\\' | '|'
        )
}

/// `line[at..]` up to the first character a reference cannot contain.
fn cut(line: &str, at: usize) -> &str {
    for (rel, c) in line[at..].char_indices() {
        if is_ref_end(c) {
            return &line[at..at + rel];
        }
    }
    &line[at..]
}

/// The written allow rule for [`Rule::SecretRef`].
///
/// A reference is a placeholder, and never a hit, when
/// 1. nothing follows the scheme: `"secret://"` in a sentence, or a `secret://`
///    cut short by a quote or a bracket (a regex for the format, as in
///    `crates/lucina-delegate/src/policy.rs:212`);
/// 2. it carries a marker no real name can hold: `<` or `>` (an angle-bracket
///    slot, `secret://<project>/<env>/<path>#<KEY>`), `{` or `}` (a format string,
///    `format!("secret://{}/{}#{}")`), or `…` / `...` (an elision);
/// 3. its name slot — after the last `#`, else the last `/` segment — is exactly
///    one of [`GENERIC_NAMES`]. A stored secret is never named `NAME`, and the
///    compound names that are real (`API_KEY`, `X_KEY`) stay hits.
///
/// This is only about the shape of the reference. What is a *hit* is decided in
/// [`crate::rules::scan_with`], where a placeholder, test material and a reference in
/// one of [`APP_PROJECTS`] are each held back.
pub fn is_placeholder_ref(r: &str) -> bool {
    if r.is_empty() {
        return true;
    }
    if r.contains(['<', '>', '{', '}', '…']) || r.contains("...") {
        return true;
    }
    GENERIC_NAMES.contains(&name_slot(r))
}

/// The generic words of condition 3 in [`is_placeholder_ref`].
pub const GENERIC_NAMES: [&str; 8] = [
    "NAME", "KEY", "TOKEN", "SECRET", "PASSWORD", "PSW", "PIN", "EXAMPLE",
];

/// The secret-name slot of a reference: after the last `#`, else the last path segment.
pub fn name_slot(r: &str) -> &str {
    match r.rfind('#') {
        Some(i) => &r[i + 1..],
        None => r.rsplit('/').next().unwrap_or(r),
    }
}

// --- rule 3: approval_id -----------------------------------------------------

/// `apr_` + at least [`APPROVAL_ID_MIN`] of `[A-Za-z0-9_-]`, starting a word.
pub fn approval_id(line: &str) -> bool {
    let b = line.as_bytes();
    let mut from = 0;
    while let Some(i) = find(b, b"apr_", from) {
        from = i + 4;
        if i > 0 && is_ident(b[i - 1]) {
            continue;
        }
        let mut end = from;
        while end < b.len() && is_approval_char(b[end]) {
            end += 1;
        }
        if end - from >= APPROVAL_ID_MIN {
            return true;
        }
    }
    false
}

fn is_approval_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// A path that holds test material: `test` or `fixture` anywhere in it.
pub fn is_test_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.contains("test") || p.contains("fixture")
}

// --- rule 4: email_in_tools --------------------------------------------------

/// A file under `tools/`.
pub fn is_tools_path(path: &str) -> bool {
    let p = path.strip_prefix("./").unwrap_or(path);
    p == "tools" || p.starts_with("tools/")
}

/// An e-mail address whose domain could be real.
pub fn email(line: &str) -> bool {
    email_domains(line).iter().any(|d| !is_doc_domain(d))
}

/// The domains of the address-shaped strings in the line. Only the domain comes
/// back: the check must not carry an address out in its own output.
pub fn email_domains(line: &str) -> Vec<String> {
    let cs: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] != '@' {
            i += 1;
            continue;
        }
        let mut start = i;
        while start > 0 && is_local_char(cs[start - 1]) {
            start -= 1;
        }
        let mut end = i + 1;
        while end < cs.len() && is_domain_char(cs[end]) {
            end += 1;
        }
        let domain: String = cs[i + 1..end].iter().collect();
        if start < i && is_real_domain(&domain) {
            out.push(domain);
        }
        i = end.max(i + 1);
    }
    out
}

fn is_local_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-')
}

fn is_domain_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '.' || c == '-'
}

/// A domain that can hold a real mailbox: two labels at least, none empty or
/// hyphen-bounded, and a final label of two or more letters.
fn is_real_domain(d: &str) -> bool {
    let mut last = "";
    let mut n = 0usize;
    for l in d.split('.') {
        if l.is_empty()
            || l.starts_with('-')
            || l.ends_with('-')
            || !l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
        last = l;
        n += 1;
    }
    n >= 2 && last.len() >= 2 && last.bytes().all(|b| b.is_ascii_alphabetic())
}

/// The written allow rule for [`Rule::EmailInTools`]: the domains IANA reserves
/// for documentation, which cannot receive mail — `example.com`, `example.net`,
/// `example.org`, `example.edu`, and anything under `.test`, `.invalid`,
/// `.example` or `.localhost`. The repository's own helper scripts use them for a
/// mock owner address (`tools/icons/ui-preview.mjs:17`); a real address hits.
pub fn is_doc_domain(d: &str) -> bool {
    let dom = d.to_ascii_lowercase();
    if matches!(
        dom.as_str(),
        "example.com" | "example.net" | "example.org" | "example.edu"
    ) {
        return true;
    }
    matches!(
        dom.rsplit('.').next().unwrap_or(""),
        "test" | "invalid" | "example" | "localhost"
    )
}

// --- shared ------------------------------------------------------------------

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from + needle.len() > hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_name_hits_a_secret_and_misses_a_note_label() {
        assert!(keep_secret_name(
            "export REF=secret://personal/prod#KEEP_GOOGLE_PASSWORD"
        ));
        assert!(keep_secret_name("name: KEEP_FLAREON_LIST_API_TOKEN"));
        assert!(keep_secret_name("key = KEEP_A_PIN, //"));
        assert!(!keep_secret_name(
            "const KEEP_COLORS = [\"default\", \"red\"];"
        ));
        assert!(!keep_secret_name("const KEEP_ROTATED = true;"));
        assert!(!keep_secret_name("KEEP_BACKUP_DIR / KEEP_UNIT_DIRS"));
        assert!(!keep_secret_name(
            "lucina-secrets: the KEEP_ prefix and its notes"
        ));
    }

    #[test]
    fn keep_name_needs_a_whole_word() {
        assert!(!keep_secret_name("LUCINA_SECRET_KEEP_QWEN_KEY_FILE=~/k"));
        assert!(!keep_secret_name("SECRET_KEEP_PLACE = 3"));
        assert!(keep_secret_name("KEEP_TELEGRAM_BOT_TOKEN"));
    }

    /// The six words are segments, not substrings: `KEEP_KEYWORDS` is the name of the
    /// list itself, and `KEYWORDS` is not `KEY`.
    #[test]
    fn keep_name_needs_the_keyword_as_a_whole_segment() {
        assert!(!keep_secret_name(
            "pub const KEEP_KEYWORDS: [&str; 6] = [];"
        ));
        assert!(!keep_secret_name("let KEEP_KEYS_ONLY = 2;"));
        assert!(
            keep_secret_name("const KEEP_PRIVATE_KEY_PEM = 1;"),
            "a segment of its own"
        );
        assert!(keep_secret_name("KEEP_PIN"));
    }

    #[test]
    fn secret_ref_hits_a_real_ref_and_misses_the_placeholders() {
        assert!(secret_ref(
            "run --ref secret://personal/prod#KEEP_A_PASSWORD"
        ));
        assert!(secret_ref(
            "let r = \"secret://lucina/prod#AU_UNI_PASSWORD\";"
        ));
        assert!(secret_ref("secret://lucina/prod/lucina#OPENAI_API_KEY"));
        assert!(!secret_ref("secret://<project>/<env>/<path>#<KEY>"));
        assert!(!secret_ref("format!(\"secret://{}/{}#{}\")"));
        assert!(!secret_ref("the refs look like secret://… here"));
        assert!(!secret_ref("drop secret:// ... trailing"));
        assert!(!secret_ref("the scheme `secret://` is not a ref"));
        assert!(!secret_ref("Regex::new(r#\"(?i)secret://[^\\s]+\"#)"));
    }

    #[test]
    fn placeholder_allow_rule_is_written_on_the_name_slot() {
        assert!(is_placeholder_ref("lucina/prod#NAME"));
        assert!(is_placeholder_ref("lucina/prod#EXAMPLE"));
        assert!(
            !is_placeholder_ref("lucina/prod#API_KEY"),
            "a compound name is real"
        );
        assert!(!is_placeholder_ref("lucina/prod#X_KEY"));
        assert!(!is_placeholder_ref("personal/prod#KEEP_GOOGLE_PASSWORD"));
        assert_eq!(name_slot("a/b#C"), "C");
        assert_eq!(name_slot("a/b/C"), "C");
    }

    #[test]
    fn secret_ref_cuts_where_a_reference_cannot_continue() {
        assert_eq!(secret_refs("f(\"secret://p/pr#K\");"), vec!["p/pr#K"]);
        assert_eq!(secret_refs("a secret://) and"), vec![""]);
        assert_eq!(secret_refs("x secret://p#K, y"), vec!["p#K"]);
        // The alternation of a regex that writes the format is not part of a name.
        assert_eq!(secret_refs("\"(secret://|apr_)\""), vec![""]);
    }

    /// The guard carries the patterns it looks for, in its own source. The scheme is
    /// written as pieces so that this file is not a hit of the rule it tests either.
    #[test]
    fn the_guard_does_not_report_the_patterns_it_searches_for() {
        let grep = format!(
            "let mut lines = self.grep(rev, \"(KEEP_|{}|apr_)\", &[])?;",
            concat!("secret:", "//")
        );
        assert_eq!(
            scan("crates/session-data-guard/src/git.rs", &grep),
            Vec::new(),
            "{grep}"
        );
        let words =
            "pub const KEEP_KEYWORDS: [&str; 6] = [\"PASSWORD\", \"PSW\", \"PIN\", \"TOKEN\", \"SECRET\", \"KEY\"];";
        assert_eq!(
            scan("crates/session-data-guard/src/rules.rs", words),
            Vec::new(),
            "{words}"
        );
    }

    #[test]
    fn approval_id_needs_twenty_chars() {
        assert!(
            approval_id("id = apr_AbCdEfGhIjKlMnOpQrStUv"),
            "24 after the prefix"
        );
        assert!(
            approval_id("id = apr_abcdefghijklmnopqrst"),
            "exactly 20 is an id"
        );
        assert!(!approval_id("id = apr_abcdefghijklmnopqrs"), "19 is not");
        assert!(
            !approval_id("the apr_ prefix plus twenty chars"),
            "no run of id chars"
        );
        assert!(
            !approval_id("mapr_AbCdEfGhIjKlMnOpQrStUv"),
            "the prefix starts a word"
        );
        assert!(!approval_id("apr_short"), "and the suffix has to be long");
    }

    #[test]
    fn approval_id_is_void_in_test_material() {
        let id = "let a = apr_AbCdEfGhIjKlMnOpQrStUv;";
        assert_eq!(
            scan("crates/secretary-server/src/approvals.rs", id).len(),
            1
        );
        assert!(scan("crates/secretary-server/tests/notifications.rs", id).is_empty());
        assert!(scan("tools/fixtures/id.sh", id).is_empty());
        let in_test = Ctx { in_cfg_test: true };
        assert!(scan_with("crates/secretary-server/src/notify/live.rs", id, &in_test).is_empty());
    }

    #[test]
    fn email_only_counts_under_tools_and_not_on_doc_domains() {
        let at = "OWNER=giuseppe.vitolo@gmail.com";
        assert!(email(at));
        assert_eq!(scan("tools/helper.sh", at).len(), 1);
        assert!(scan("crates/lucina-server/src/mail.rs", at).is_empty());
        assert!(!email("owner@example.test"));
        assert!(!email("noreply@lane.invalid"));
        assert!(!email("t@example.com"));
        assert!(!email("no address here"));
        assert!(
            !email("git@2026-12-05"),
            "a name with no dotted domain is not an address"
        );
    }

    #[test]
    fn a_line_reports_each_rule_once() {
        let line = "apr_AbCdEfGhIjKlMnOpQrStUv secret://p/pr#KEEP_A_TOKEN me@acme.com";
        let hits = scan("tools/x.sh", line);
        let rules: Vec<Rule> = hits.iter().map(|h| h.rule).collect();
        assert_eq!(
            rules,
            vec![
                Rule::KeepSecretName,
                Rule::SecretRef,
                Rule::ApprovalId,
                Rule::EmailInTools
            ]
        );
        assert_eq!(
            hits.iter().filter(|h| h.rule == Rule::SecretRef).count(),
            1,
            "once per line"
        );
    }

    #[test]
    fn hit_line_names_rule_path_and_line_only() {
        let h = scan("tools/x.sh", "REF=secret://personal/prod#AU_UNI_PASSWORD")
            .into_iter()
            .next()
            .unwrap()
            .on(41);
        assert_eq!(h.to_line(), "secret_ref tools/x.sh:41");
    }

    #[test]
    fn scan_never_carries_the_matched_text() {
        let secret = "secret://personal/prod#KEEP_BANK_PIN";
        for h in scan("tools/run.sh", secret) {
            assert!(!h.path.contains("KEEP_BANK_PIN"));
            assert!(!h.to_line().contains("personal"));
            assert!(!h.to_line().contains(secret));
        }
    }

    #[test]
    fn a_keep_name_printed_to_document_it_is_an_example() {
        let code = "const PREFIX: &str = \"KEEP_GOOGLE_PASSWORD\";";
        assert_eq!(
            scan("crates/lucina-secrets/src/source_path.rs", code).len(),
            1
        );
        // The same words as a doc-comment line, and in a Markdown file: the two places
        // in main today that name a prefix in order to explain it.
        assert!(scan(
            "crates/lucina-secrets/src/source_path.rs",
            "/// or prefix (`KEEP_GOOGLE_PASSWORD`, `my-google-password`)."
        )
        .is_empty());
        assert!(scan(
            "crates/lucina-secrets/src/lib.rs",
            "//! see KEEP_GOOGLE_PASSWORD"
        )
        .is_empty());
        assert!(scan(
            "docs/design/secret-keep.md",
            "lucina-rs secret-keep save --name KEEP_TELEGRAM_BOT_TOKEN"
        )
        .is_empty());
        // An ordinary comment is not documentation: that is where a helper script hides.
        assert_eq!(
            scan(
                "tools/helper.sh",
                "# use KEEP_TELEGRAM_BOT_TOKEN for the bot"
            )
            .len(),
            1
        );
        assert!(!is_doc_prose(
            "tools/helper.sh",
            "# use KEEP_TELEGRAM_BOT_TOKEN"
        ));
    }

    #[test]
    fn secret_ref_voids_the_service_projects_and_keeps_the_owners() {
        assert!(is_app_project("lucina/prod#K") && is_app_project("apis/dev/keep#K"));
        assert!(!is_app_project("personal/prod#K"));
        assert!(is_foreign_ref("personal/prod#K"));
        assert!(!is_foreign_ref("lucina/prod#K"));
        // A project name that is new here is a hit to read, not a silence to trust.
        assert!(is_foreign_ref("brandnew/prod#K"));
        let script = "deploy/lucina-rs/with-mistral-key.sh";
        assert!(scan(script, "REF=secret://lucina/prod#Mistral_api_key_lucina").is_empty());
        assert_eq!(
            scan(script, "REF=secret://personal/prod#Mistral_api_key_lucina").len(),
            1
        );
        // One app ref on the line does not excuse the other.
        let both = "a secret://lucina/prod#X_TOKEN and secret://personal/prod#Y_TOKEN";
        assert_eq!(
            scan("tools/run.sh", both)
                .iter()
                .filter(|h| h.rule == Rule::SecretRef)
                .count(),
            1
        );
    }

    #[test]
    fn test_material_voids_the_three_token_rules() {
        let line = "KEEP_DEMO_PASSWORD secret://personal/prod#X apr_AbCdEfGhIjKlMnOpQrStUv";
        assert_eq!(scan("crates/lucina-server/src/real.rs", line).len(), 3);
        assert!(scan("crates/lucina-server/tests/secret_keep.rs", line).is_empty());
        assert!(scan_with(
            "crates/lucina-server/src/real.rs",
            line,
            &Ctx { in_cfg_test: true }
        )
        .is_empty());
    }

    #[test]
    fn documentation_never_voids_the_address_rule() {
        assert_eq!(
            scan("tools/README.md", "OWNER=demo.user@sample-acme.com").len(),
            1
        );
    }
}
