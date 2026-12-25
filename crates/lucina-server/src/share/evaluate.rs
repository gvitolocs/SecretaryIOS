//! What a shared file *names*: the primary sources it points at, and whether the
//! owner's note asks her to judge one. Pure text — no network, no tool, no model
//! call. The extractor (`super::extract`) runs [`candidate_sources`] over a part's
//! text once it has read it, and [`named_in_source`] folds the result into that
//! text as a `[named in the source] …` line; the share turn (`super::mod`) tells
//! her a pointer is not the source, and [`is_evaluation_request`] flags the note
//! that turns a share into an evaluation.
//!
//! Piece P3 of TC-C037 (study §4.3). The rung ladder below is only the names of
//! the steps: the ledger that records which were tried is the evaluation record
//! (`Rung` is the shared type the later pieces build on).

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

/// One rung of the ladder from a pointer to a verdict (design §3-b … §3-f). A
/// share that ends on "can't confirm" while a rung is untried is the defect the
/// pieces after this one close; the rung is a name first, a ledger later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rung {
    /// Read the share (a).
    ReadShare,
    /// Resolve the source the attachment names (b).
    Resolve,
    /// Read the resolved source: README, licence, measured results (c).
    ReadSource,
    /// Check the shared claim against what the source actually says (d).
    CheckClaim,
    /// Feasibility against the house facts (e).
    Feasibility,
    /// A verdict with reasons, and the next step (f).
    Verdict,
}

impl Rung {
    /// The rung's name, for the progress line and the verdict.
    pub fn label(self) -> &'static str {
        match self {
            Rung::ReadShare => "read the share",
            Rung::Resolve => "resolve the source",
            Rung::ReadSource => "read the source",
            Rung::CheckClaim => "check the claim",
            Rung::Feasibility => "feasibility here",
            Rung::Verdict => "verdict and next step",
        }
    }
}

/// The shape of a named source: what the lookup (`resolve_source`) is asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// A host on its own, with no path worth naming.
    Host,
    /// An account or organisation (`github.com/<owner>`).
    Org,
    /// A repository or package (`owner/name`).
    Repo,
    /// A model on a hub (`org/name`).
    Model,
    /// A paper: an arXiv id or a DOI.
    Paper,
}

/// One thing the extracted text points at, before it has been resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub kind: SourceKind,
    /// The host it sits on (`github.com`, `huggingface.co`, …); none for a bare id.
    pub host: Option<String>,
    /// What it points at: an owner, an `owner/repo`, a model id or a paper id.
    pub name: String,
    /// The name was cut short in the file, so it is a prefix to search, not a dead end.
    pub truncated: bool,
}

impl Candidate {
    /// One line naming it, for the turn.
    pub fn label(&self) -> String {
        let mut s = match (self.host.as_deref(), self.name.is_empty()) {
            (Some(host), false) => format!("{host}/{}", self.name),
            (Some(host), true) => host.to_owned(),
            (None, false) => self.name.clone(),
            (None, true) => String::new(),
        };
        if self.truncated {
            s.push('…');
            s.push_str(" (cut short — a prefix to search)");
        }
        s
    }
}

/// Hosts whose path names a source directly, so a hit is worth chasing even with
/// an unknown public suffix.
const KNOWN_HOSTS: &[&str] = &[
    "github.com",
    "gitlab.com",
    "bitbucket.org",
    "huggingface.co",
    "arxiv.org",
    "doi.org",
    "openreview.net",
    "pypi.org",
    "crates.io",
    "npmjs.com",
];

/// Public suffixes accepted as a bare host, so a file name (`engine.rs`,
/// `mode.env`, `lucina-rs.service`) is not mistaken for a source.
const PUBLIC_SUFFIXES: &[&str] = &[
    "com", "org", "net", "io", "co", "dev", "app", "ai", "edu", "gov", "sh", "me", "xyz", "page",
    "link", "cloud", "tools", "run", "studio", "one", "gg", "fm", "so", "chat",
];

/// How many candidates one part is allowed to name (the turn reads a short list).
const MAX_CANDIDATES: usize = 16;
/// Longest name kept; a path past this is a page, not a source.
const MAX_NAME: usize = 120;

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    // Every pattern is a literal in this file and covered by the tests.
    cell.get_or_init(|| Regex::new(pattern).expect("static regex"))
}

/// Pull the sources named in arbitrary extracted text out of it: hosts and
/// owner/name-ish prefixes, model ids and paper ids. Order follows first
/// appearance; nothing here reaches the network.
pub fn candidate_sources(text: &str) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    // A URL or a bare host/path: the scheme and `www.` are optional, so a link
    // cut off in a screenshot (`github.com/Symbolia-Assur...`) is still seen.
    static URL: OnceLock<Regex> = OnceLock::new();
    let url = re(
        &URL,
        r#"(?xi)
           (?:https?://)?(?:www\.)?
           (?P<host>[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)*\.[a-z]{2,})
           (?P<path>/[^\s<>"'\)\]\},;]*)?
        "#,
    );
    for caps in url.captures_iter(text) {
        let Some(m) = caps.name("host") else { continue };
        let host = m.as_str().to_ascii_lowercase();
        let known = KNOWN_HOSTS
            .iter()
            .any(|k| host == *k || host.ends_with(&format!(".{k}")));
        let public = PUBLIC_SUFFIXES
            .iter()
            .any(|tld| host.ends_with(&format!(".{tld}")));
        let path = caps.name("path").map(|p| p.as_str()).unwrap_or("");
        // Keep a known source host, or any host with a path, or a bare host on a
        // public suffix; drop a file name (`engine.rs`) that matched by shape.
        if !known && !public {
            continue;
        }
        push(&mut out, &mut seen, Some(host), path);
    }

    // A bare arXiv id (`arXiv:2301.12345`, `arxiv hep-th/9901001`).
    static ARXIV: OnceLock<Regex> = OnceLock::new();
    let arxiv = re(
        &ARXIV,
        r"(?xi)
           \barxiv[\s:/]+
           (?P<id>\d{4}\.\d{4,5}(?:v\d+)?
                  |[a-z][a-z-]*(?:\.[A-Z]{2})?/\d{7}(?:v\d+)?)
        ",
    );
    for caps in arxiv.captures_iter(text) {
        if let Some(id) = caps.name("id") {
            push_named(
                &mut out,
                &mut seen,
                None,
                SourceKind::Paper,
                id.as_str(),
                false,
            );
        }
    }

    // A bare DOI (`10.1234/zenodo.5678`); the URL host rule never matches `10.`.
    static DOI: OnceLock<Regex> = OnceLock::new();
    let doi = re(&DOI, r#"(?x) \b10\.\d{4,9}/[^\s<>"'\)\]\},;]+"#);
    for m in doi.find_iter(text) {
        push_named(
            &mut out,
            &mut seen,
            None,
            SourceKind::Paper,
            m.as_str(),
            false,
        );
    }

    out.truncate(MAX_CANDIDATES);
    out
}

/// The `[named in the source] …` line for a part's text, or `None` when it names
/// nothing. It leads with a newline so the extractor can append it directly.
pub fn named_in_source(text: &str) -> Option<String> {
    let candidates = candidate_sources(text);
    if candidates.is_empty() {
        return None;
    }
    let list = candidates
        .iter()
        .map(Candidate::label)
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("\n[named in the source] {list}"))
}

/// Whether the owner's own note asks her to judge a source, not merely react to a
/// picture. English and Danish shapes; deliberately narrow, so a bare "what time
/// is it" or a shopping list is not an evaluation.
pub fn is_evaluation_request(note: &str) -> bool {
    static EVAL: OnceLock<Regex> = OnceLock::new();
    let re_ = re(
        &EVAL,
        r"(?xi)
           \bcan\s+we\s+(?:implement|build|use|run|adopt|try|do)\b
         | \bcould\s+we\b
         | \bis\s+this\s+(?:real|true|possible|feasible|accurate)\b
         | \bdoes\s+this\s+work\s+(?:on|for|with|in)\b
         | \bkan\s+vi\s+(?:implementere|bruge|køre|bygge|gøre|tage)\b
         | \bkunne\s+vi\b
         | \ber\s+(?:det|dette)\s+(?:muligt|realistisk|sandt)\b
         | \bvirker\s+det\s+(?:på|med|for|i)\b
        ",
    );
    re_.is_match(note)
}

/// Classify one host/path pair and append the candidate it names, if any.
fn push(
    out: &mut Vec<Candidate>,
    seen: &mut HashSet<(String, String)>,
    host: Option<String>,
    path: &str,
) {
    let raw = path.trim_start_matches('/');
    let truncated = raw.ends_with("...") || raw.ends_with("..") || raw.ends_with('…');
    let name = raw.trim_end_matches(['.', '…', '/']);
    let segments: Vec<&str> = name
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let key = host.as_deref().unwrap_or("").to_ascii_lowercase();
    let (kind, named) = classify(&key, &segments);
    push_named(out, seen, host, kind, &named, truncated);
}

/// Append one candidate, deduplicated on (host, name) and clipped to a sane size.
fn push_named(
    out: &mut Vec<Candidate>,
    seen: &mut HashSet<(String, String)>,
    host: Option<String>,
    kind: SourceKind,
    name: &str,
    truncated: bool,
) {
    let name: String = name.chars().take(MAX_NAME).collect();
    let id = (
        host.as_deref().unwrap_or("").to_ascii_lowercase(),
        name.to_ascii_lowercase(),
    );
    if name.is_empty() && !matches!(kind, SourceKind::Host) {
        return;
    }
    if !seen.insert(id) {
        return;
    }
    out.push(Candidate {
        kind,
        host,
        name,
        truncated,
    });
}

/// What a host's path segments name: an org, a repo, a model or a paper.
fn classify(host: &str, segments: &[&str]) -> (SourceKind, String) {
    let on = |hosts: &[&str]| {
        hosts
            .iter()
            .any(|h| host == *h || host.ends_with(&format!(".{h}")))
    };
    if on(&["github.com", "gitlab.com", "bitbucket.org"]) {
        return match segments.len() {
            0 => (SourceKind::Host, String::new()),
            1 => (SourceKind::Org, segments[0].to_owned()),
            _ => (SourceKind::Repo, format!("{}/{}", segments[0], segments[1])),
        };
    }
    if on(&["huggingface.co"]) {
        let s = without(segments, &["models", "datasets", "spaces", "organizations"]);
        return match s.len() {
            0 => (SourceKind::Host, String::new()),
            1 => (SourceKind::Org, s[0].to_owned()),
            _ => (SourceKind::Model, format!("{}/{}", s[0], s[1])),
        };
    }
    if on(&["arxiv.org"]) {
        let s = without(segments, &["abs", "pdf"]);
        let id = s.join("/").trim_end_matches(".pdf").to_owned();
        return (SourceKind::Paper, id);
    }
    if on(&["doi.org", "openreview.net"]) {
        return (SourceKind::Paper, segments.join("/"));
    }
    if on(&["pypi.org"]) {
        let s = without(segments, &["project"]);
        return (SourceKind::Repo, s.join("/"));
    }
    if on(&["crates.io"]) {
        let s = without(segments, &["crates"]);
        return (
            SourceKind::Repo,
            s.first().copied().unwrap_or("").to_owned(),
        );
    }
    if on(&["npmjs.com"]) {
        let s = without(segments, &["package"]);
        return (
            SourceKind::Repo,
            s.first().copied().unwrap_or("").to_owned(),
        );
    }
    // Any other host: the first one or two path segments are the owner/name prefix.
    match segments.len() {
        0 => (SourceKind::Host, String::new()),
        1 => (SourceKind::Org, segments[0].to_owned()),
        _ => (SourceKind::Repo, format!("{}/{}", segments[0], segments[1])),
    }
}

/// Drop a leading path segment when it is one of the hub's fixed prefixes.
fn without<'a>(segments: &'a [&'a str], prefixes: &[&str]) -> &'a [&'a str] {
    if segments.first().is_some_and(|s| prefixes.contains(s)) {
        &segments[1..]
    } else {
        segments
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(c: &[Candidate]) -> Vec<(SourceKind, Option<&str>, &str)> {
        c.iter()
            .map(|x| (x.kind, x.host.as_deref(), x.name.as_str()))
            .collect()
    }

    #[test]
    fn a_truncated_github_link_is_a_prefix_not_a_dead_end() {
        // The subject turn (§2.2): a screenshot whose link is cut as
        // `github.com/Symbolia-Assur...` still names a source.
        let text = "KV-cache is O(1) at 27 MB on a 35B model, weights under MIT-NC.\n\
                    github.com/Symbolia-Assur...\n\
                    27 MB / token · 35B params";
        let c = candidate_sources(text);
        assert!(
            matches!(&c[..], [one]
                if one.host.as_deref() == Some("github.com")
                    && one.kind == SourceKind::Org
                    && one.name == "Symbolia-Assur"
                    && one.truncated),
            "got {c:?}"
        );
        assert!(named_in_source(text)
            .unwrap()
            .contains("named in the source"));
    }

    #[test]
    fn the_subject_turn_ocr_names_the_repo_and_the_licence() {
        // A longer stand-in for the 744 OCR chars: the claim, the handle and the
        // cut link all come from one screenshot; only the link is a source.
        let text = "@researcher\nKV-cache is O(1) at 27 MB on a 35B model, trained \
                    with PyTorch. Weights MIT-NC.\nread it: github.com/Symbolia-Assur...\n\
                    and the paper arXiv:2405.01234";
        let c = candidate_sources(text);
        let listed = kinds(&c);
        assert!(
            listed.contains(&(SourceKind::Org, Some("github.com"), "Symbolia-Assur")),
            "missing the truncated repo prefix: {listed:?}"
        );
        assert!(
            listed.contains(&(SourceKind::Paper, None, "2405.01234")),
            "missing the arXiv id: {listed:?}"
        );
        // "MIT-NC" and "35B" are not hosts.
        assert!(
            !listed.iter().any(|(_, host, _)| *host == Some("mit")),
            "a licence word is not a source: {listed:?}"
        );
    }

    #[test]
    fn a_full_github_repo_path_is_a_repo() {
        let c = candidate_sources("see https://github.com/ggerganov/llama.cpp for more");
        assert_eq!(
            kinds(&c),
            vec![(SourceKind::Repo, Some("github.com"), "ggerganov/llama.cpp")]
        );
    }

    #[test]
    fn model_hub_and_doi_are_named() {
        let c = candidate_sources(
            "on the hub at huggingface.co/meta-llama/Llama-3.1-8B, and doi 10.5281/zenodo.9999",
        );
        let listed = kinds(&c);
        assert!(
            listed.contains(&(
                SourceKind::Model,
                Some("huggingface.co"),
                "meta-llama/Llama-3.1-8B"
            )),
            "model id: {listed:?}"
        );
        assert!(
            listed.contains(&(SourceKind::Paper, None, "10.5281/zenodo.9999")),
            "doi: {listed:?}"
        );
    }

    #[test]
    fn file_names_are_not_sources() {
        let c = candidate_sources(
            "the fix is in crates/lucina-server/src/share/extract.rs and mode.env; \
             see deploy/lucina-rs.service too",
        );
        assert!(c.is_empty(), "a code path must not read as a source: {c:?}");
    }

    #[test]
    fn a_bare_public_host_is_a_host() {
        let c = candidate_sources("more at example.com soon");
        assert_eq!(kinds(&c), vec![(SourceKind::Host, Some("example.com"), "")]);
    }

    #[test]
    fn nothing_is_named_in_plain_prose() {
        assert!(candidate_sources("milk, eggs, and bread from the shop").is_empty());
        assert!(named_in_source("a plain note with no links").is_none());
    }

    #[test]
    fn candidates_are_deduplicated_and_capped() {
        let c = candidate_sources(
            "github.com/a/b, then github.com/a/b again, and https://github.com/a/b",
        );
        assert_eq!(c.len(), 1, "the same repo counts once: {c:?}");

        let many = (0..40)
            .map(|i| format!("https://github.com/o{i}/r "))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(candidate_sources(&many).len() <= MAX_CANDIDATES);
    }

    #[test]
    fn evaluation_requests_are_recognised() {
        for note in [
            "Can we implement this in lucina",
            "Could we run it here?",
            "Is this real?",
            "Does this work on a 24 GB card",
            "Kan vi bruge det her?",
            "Kunne vi køre det lokalt",
            "Er det muligt?",
            "Virker det på min maskine",
        ] {
            assert!(is_evaluation_request(note), "should match: {note:?}");
        }
    }

    #[test]
    fn other_notes_are_not_evaluation_requests() {
        for note in [
            "what time is it",
            "milk, eggs and bread",
            "add tiles to the shopping list",
            "look at this receipt",
            "save it as a note",
            "how much is the total",
            "remind me to call at 08:00",
        ] {
            assert!(!is_evaluation_request(note), "should not match: {note:?}");
        }
    }

    #[test]
    fn every_rung_is_named() {
        for r in [
            Rung::ReadShare,
            Rung::Resolve,
            Rung::ReadSource,
            Rung::CheckClaim,
            Rung::Feasibility,
            Rung::Verdict,
        ] {
            assert!(!r.label().is_empty());
        }
    }
}
