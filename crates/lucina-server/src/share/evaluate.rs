//! What a shared file *names*: the primary sources it points at, and whether the
//! owner's note asks her to judge one. Pure text — no network, no tool, no model
//! call.
//!
//! The share turn (`super::share_message`, and `super::turn_message` for a file read
//! outside a share job) runs [`named_in_source`] over the text she was given and puts the
//! one `[named in the source] …` line in *the system text of that turn* (`super::named_sources_note`):
//! a shared file can write into his message and into nothing else. The part text keeps only
//! what was read, so nothing derived from it is stored, indexed or summarised.
//! [`candidate_sources`] is the same list as data, for the pieces that want it as data.
//!
//! Piece P3 of TC-C037 (study §4.3). The rung ladder below is the names of the steps
//! and their order; the ledger that records which were tried is the evaluation record,
//! which the pieces after this one build.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// One rung of the ladder from a pointer to a verdict (design §3-b … §3-f). A
/// share that ends on "can't confirm" while a rung is untried is the defect the
/// pieces after this one close; the rung is a name first, a ledger later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[allow(dead_code)] // P4 wires the ladder; the names and the order are shared from here.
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

#[allow(dead_code)] // P4 wires the ladder; the names and the order are shared from here.
impl Rung {
    /// The ladder in the order it is climbed: what has been tried is a prefix of this.
    pub const ALL: [Rung; 6] = [
        Rung::ReadShare,
        Rung::Resolve,
        Rung::ReadSource,
        Rung::CheckClaim,
        Rung::Feasibility,
        Rung::Verdict,
    ];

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

    /// The next rung to try, or `None` after the last one.
    pub fn next(self) -> Option<Rung> {
        Rung::ALL.iter().skip_while(|r| **r != self).nth(1).copied()
    }
}

/// The shape of a named source: what a later lookup would be asked about (§3-b's
/// `what`). `User` is a person's own page and `Host` is everything the text cannot see the
/// shape of: text alone cannot tell a person from an organisation, or a shop page from a
/// repository, so the certain words are reserved for the hosts whose path convention says
/// which is which.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    /// A host, with its path when the file gave one and nothing says what the path is.
    Host,
    /// An account or organisation (`github.com/<owner>`).
    Org,
    /// A person (`<host>/u/<name>`, `<host>/users/<name>`).
    User,
    /// A repository or package (`owner/name`).
    Repo,
    /// A model on a hub (`org/name`).
    Model,
    /// A paper: an arXiv id or a DOI.
    Paper,
}

impl SourceKind {
    /// The kind as the line shows it, and as a lookup is asked about it.
    pub fn word(self) -> &'static str {
        match self {
            SourceKind::Host => "site",
            SourceKind::Org => "org",
            SourceKind::User => "user",
            SourceKind::Repo => "repo",
            SourceKind::Model => "model",
            SourceKind::Paper => "paper",
        }
    }
}

/// One thing the extracted text points at, before it has been resolved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub kind: SourceKind,
    /// The host it sits on (`github.com`, `huggingface.co`, …); none for a bare id.
    pub host: Option<String>,
    /// What it points at: an owner, an `owner/repo`, a model id or a paper id.
    pub name: String,
    /// The same pointer as it stood in the file, before normalisation (design §3-d's
    /// "what was shared vs what the source says").
    pub as_shared: String,
    /// The name was cut short in the file, so it is a prefix to search, not a dead end.
    pub truncated: bool,
    /// There is an address to follow: a scheme, a path, or it is an id on its own.
    /// A bare host that is neither was only *mentioned* by the file.
    pub linked: bool,
}

impl Candidate {
    /// One line naming it, for the turn: the kind, the pointer, and — when the file
    /// did not give the whole thing — what that means rather than a silent guess.
    pub fn label(&self) -> String {
        let mut s = String::from(self.kind.word());
        s.push(' ');
        match (self.host.as_deref(), self.name.is_empty()) {
            (Some(host), false) => {
                s.push_str(host);
                s.push('/');
                s.push_str(&self.name);
            }
            (Some(host), true) => s.push_str(host),
            (None, false) => s.push_str(&self.name),
            (None, true) => {}
        }
        if self.truncated {
            s.push_str("… (cut short — a prefix to search)");
        } else if !self.linked && self.kind == SourceKind::Host {
            s.push_str(" (mentioned, not a link)");
        }
        s
    }

    /// The pointer with no kind word and no comment on it: how the line prints the address,
    /// and how the owner's own address is recognised in it.
    pub fn pointer(&self) -> String {
        match (self.host.as_deref(), self.name.is_empty()) {
            (Some(host), false) => format!("{host}/{}", self.name.trim_end_matches('/')),
            (Some(host), true) => host.to_owned(),
            (None, false) => self.name.clone(),
            (None, true) => String::new(),
        }
        .to_ascii_lowercase()
    }
}

/// Hosts whose path names a source directly, so a hit is worth chasing on its own and
/// a bare mention of one is still a source.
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

/// The suffixes a host without a scheme may end in: the second lock in
/// [`candidate_sources`]. What keeps `build.sh`, `libssl.so`, `Lucina.app`,
/// `transformers==2.0.dev` and `notes.one` out is first that none of them carries a scheme
/// or a path, so the file only mentioned it, and that a host written without a scheme may not
/// begin inside a path or after an `=` — `Lucina.app/Contents/MacOS` and `2.0.dev/docs` are a
/// bundled binary and a version, however they are dressed. What keeps `docs.example.sh/README`
/// out is this list, because a bare `name.tld/path` is the shape of a file in a repository as
/// often as of a site, and `.sh` is a script. An address the owner wrote out with a scheme is
/// believed whatever its suffix, so a suffix missing here costs a mention, never a link.
/// A two-letter code is listed only where the house actually reads that country's press.
const PUBLIC_SUFFIXES: &[&str] = &[
    "com", "net", "org", "edu", "gov", "de", "dk", "se", "no", "nl", "pl", "ch", "at", "cz", "it",
    "fr", "es", "pt", "ie", "fi", "hu", "eu", "uk", "jp", "kr", "ru", "tr", "us", "ca", "mx", "br",
    "in", "za", "au", "nz", "io", "co", "app", "dev", "ai", "me", "page", "link", "cloud", "tools",
    "run", "chat", "one", "fm", "gg", "xyz", "so",
];

/// How many candidates one share is allowed to name (the turn reads a short list).
const MAX_CANDIDATES: usize = 16;
/// Longest name kept; a path past this is a page, not a source.
const MAX_NAME: usize = 120;
/// Longest host kept: one absurd dotted token from bad OCR cannot fill the line.
const MAX_HOST: usize = 253;
/// Longest the whole `[named in the source]` line is allowed to be.
const MAX_LINE: usize = 1_000;

/// The room a caller gives the line when it has no room of its own to spare: the line's own cap,
/// which is what bounds it either way.
pub(crate) const LINE_ROOM: usize = MAX_LINE;

/// An optional scheme and `www.`, a host of letters and digits ending in a lettered suffix
/// (case-insensitive folding lets a non-ASCII letter in at the head, so the scan keeps only
/// an ASCII host), a port that is not taken for the end of the host, then a path that stops
/// at whitespace, at sentence punctuation and at a query or fragment (`?#=&%` are never
/// part of a name).
const URL_PATTERN: &str = concat!(
    r"(?i)(?P<scheme>https?://)?(?:www\.)?",
    r"(?P<host>[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)*\.[a-z]{2,})",
    r"(?::\d{1,5})?",
    r#"(?P<path>/[^\s<>"'\)\]\},;?#=&%]*)?"#,
);

/// `arXiv:2301.12345`, `arxiv hep-th/9901001`.
const ARXIV_PATTERN: &str =
    r"(?i)\barxiv[\s:/]+(?P<id>\d{4}\.\d{4,5}(?:v\d+)?|[a-z][a-z-]*(?:\.[A-Z]{2})?/\d{7}(?:v\d+)?)";

/// A bare modern arXiv id — `YYMM.` with a real month, so a date (`2024.01.15`) or a
/// DOI path segment (`j.cell.2024.0123`) is not read as one.
const ARXIV_BARE_PATTERN: &str = r"\b(?P<id>\d{2}(?:0[1-9]|1[0-2])\.\d{4,5}(?:v\d+)?)\b";

/// A bare DOI (`10.1234/zenodo.5678`); the URL host rule never matches `10.`. Its tail stops
/// where the URL rule's does — a query, a fragment, markup and sentence punctuation are not
/// part of the identifier — and what is left of a match after the class is trimmed here.
const DOI_PATTERN: &str = r#"\b10\.\d{4,9}/[^\s<>"'\)\]\},;?#=&%]+"#;

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    // Every pattern is a literal in this file and covered by the tests.
    cell.get_or_init(|| Regex::new(pattern).expect("static regex"))
}

fn public_suffixes() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| PUBLIC_SUFFIXES.iter().copied().collect())
}

/// `sub.github.com` is GitHub; `notgithub.com` is not. Bytes and no allocation: this runs
/// once per match of a scan over a whole page, and a byte compare has no character
/// boundary to land in the middle of.
fn is_on(host: &str, names: &[&str]) -> bool {
    let host = host.as_bytes();
    names.iter().any(|n| {
        let n = n.as_bytes();
        host == n
            || (host.len() > n.len() + 1
                && host.ends_with(n)
                && host[host.len() - n.len() - 1] == b'.')
    })
}

/// The host's last label is a suffix the house accepts for a site it wrote as a path, with
/// no scheme to say it is one.
fn ends_in_public_suffix(host: &str) -> bool {
    host.rsplit('.')
        .next()
        .is_some_and(|last| public_suffixes().contains(last))
}

/// The character a host sits against decides whether it is a host. A letter, a digit,
/// a `-` or an `@` against it means this is the tail of a longer word: the domain half
/// of an e-mail address, or a lookalike the ASCII host class cut short (`ɡithub.com`
/// → `ithub.com`). A name guessed out of a fragment is not certain, so it is not named.
fn stands_alone(text: &str, at: usize) -> bool {
    match text.get(..at).and_then(|before| before.chars().next_back()) {
        None => true,
        Some(c) => {
            !(c.is_ascii_alphanumeric()
                || matches!(c, '-' | '@')
                || (c.is_alphabetic() && !c.is_ascii()))
        }
    }
}

/// Whether the words standing in front of a dotted number make it an identifier: a word that names
/// one (`paper`, `arXiv`, `doi`, the hub's own `abs`) at the end of them, with at most two small
/// connecting words between it and the number (`the paper is 2405.03762`). The walk stops at the
/// first word that is neither, because that word is what the file says the number *is* — a stock
/// number, an order, a reference — and an ordinary "paper" two sentences back says nothing of it.
/// The cost, as the third review says to expect it: a bibliography whose header reads `arXiv` and
/// whose entries are bare ids names none of them, because a heading is not a label on the line
/// below it. A window of characters would have the same hole one line wider.
fn id_is_a_paper(before: &str) -> bool {
    const GATE: &[&str] = &["arxiv", "preprint", "paper", "doi", "abs", "http", "https"];
    const LINK: &[&str] = &[
        "is",
        "are",
        "at",
        "id",
        "no",
        "n",
        "the",
        "a",
        "this",
        "that",
        "of",
        "to",
        "as",
        "in",
        "for",
        "see",
        "be",
        "its",
        "it",
        "url",
        "link",
        "identifier",
    ];
    let mut links = 0;
    for word in before.split(|c: char| !c.is_ascii_alphanumeric()).rev() {
        if word.is_empty() {
            continue;
        }
        let word = word.to_ascii_lowercase();
        if GATE.contains(&word.as_str()) {
            return true;
        }
        if links >= 2 || !LINK.contains(&word.as_str()) {
            return false;
        }
        links += 1;
    }
    false
}

/// Where a host written without a scheme may begin. A character that is not a path separator or
/// an assignment means the text introduced it: a space, a quote, a bracket, the start of a line.
/// A `/` means the match sits *inside* a path already, so what follows is one of its segments —
/// except behind `//`, which is how an address is written with its protocol left out
/// (`<img src="//cdn.acme.com/e.png">`). An `=` means the value of something.
fn begins_an_address(text: &str, at: usize) -> bool {
    // Bytes, and only ever read at a match start: an ASCII `/` or `=` cannot be the tail of a
    // multi-byte character, whose continuation bytes are 0x80-0xBF.
    let bytes = text.as_bytes();
    let Some(&before) = at.checked_sub(1).and_then(|i| bytes.get(i)) else {
        return true;
    };
    match before {
        b'=' => false,
        b'/' => matches!(at.checked_sub(2).and_then(|i| bytes.get(i)), Some(b'/')),
        _ => true,
    }
}

/// Pull the sources named in arbitrary extracted text out of it: hosts and
/// owner/name-ish prefixes, model ids and paper ids. Order follows first appearance;
/// nothing here reaches the network.
#[allow(dead_code)] // P4 asks for the list itself; the note goes through [`scan`].
pub fn candidate_sources(text: &str) -> Vec<Candidate> {
    scan(text).candidates
}

/// What a scan of one text came to: the list, and how much of the text the list does not
/// hold. Each rule stops work at `MAX_CANDIDATES`, so a long page can name more sources than
/// the list has places — and a line that cannot say so presents its sixteen names as
/// everything the content named.
struct Scan {
    candidates: Vec<Candidate>,
    /// Distinct sources past the last one the list holds.
    left_out: usize,
    /// A rule gave up at its cap, so the count of what is missing is itself a floor.
    open_ended: bool,
}

fn scan(text: &str) -> Scan {
    // Positions first, sorted last: the rule that found a candidate must not decide
    // whether the text's own first-named source survives the cap, nor which of the shapes
    // one source stands in is the one she is shown.
    let mut found: Vec<(usize, Candidate)> = Vec::new();
    let mut stopped = false;

    static URL: OnceLock<Regex> = OnceLock::new();
    let url = re(&URL, URL_PATTERN);
    let mut hits = 0;
    for caps in url.captures_iter(text) {
        if hits >= MAX_CANDIDATES {
            stopped = true;
            break;
        }
        let Some(all) = caps.get(0) else { continue };
        let at = all.start();
        if !stands_alone(text, at) {
            continue;
        }
        let host = caps
            .name("host")
            .map(|h| h.as_str().to_ascii_lowercase())
            .unwrap_or_default();
        // `(?i)` folds a literal class with Unicode simple case folding, so a letter
        // outside ASCII that folds into `a-z` (`ſ`, `Ｋ`, `ı`) can stand at the head of a
        // match and `to_ascii_lowercase` leaves it as it is. Such a host is a lookalike of
        // a real one — it is never named, and nothing downstream slices its bytes.
        if !host.is_ascii() {
            continue;
        }
        let scheme = caps.name("scheme").is_some();
        // A host the file wrote as a bare path counts only when that path is its own beginning:
        // the match may not start inside a path (`/Applications/Secretary.app/Contents`,
        // `TZID=/mozilla.org/20050126_1/Europe`) or on the right of an assignment
        // (`transformers==2.0.dev/docs`), because those are a file, a configuration value or the
        // value of a parameter, and a path of one of those is not a site.
        if !scheme && !begins_an_address(text, at) {
            continue;
        }
        let path = caps.name("path").map(|p| p.as_str()).unwrap_or("");
        let linked = scheme || !path.is_empty();
        // A host on the known list names a source even bare, and then it is a mention. Any
        // other needs an address with it. A scheme is an address on its own: the owner wrote
        // one out, and the host counts whatever its suffix (`https://research.google/brain`).
        // A bare path needs a suffix from `PUBLIC_SUFFIXES`, because `docs.example.sh/README`
        // and `notes.one/specs` are file paths as often as sites.
        let counts =
            is_on(&host, KNOWN_HOSTS) || scheme || (linked && ends_in_public_suffix(&host));
        if !counts {
            continue;
        }
        // Whether the line can print this address whole: a host longer than `MAX_HOST` is shortened
        // (an absurd dotted token from bad OCR), and an address that stops at a percent went on past
        // what it carried (`/x/%C3%A9`). Both are a prefix of what the text said, and the marker says
        // so. What merely *follows* a whole address is the file's text — `github.com🎉`, an
        // ideographic space — and a name the class stopped inside is marked by the segment loop,
        // which sees the characters that were left out. A query, a fragment, a port and an ASCII
        // delimiter end a pointer by its own rule and mark nothing (finding 8).
        let cut = host.chars().count() > MAX_HOST || text.as_bytes().get(all.end()) == Some(&b'%');
        let host: String = host.chars().take(MAX_HOST).collect();
        if push(&mut found, at, host, path, linked, all.as_str(), cut) {
            hits += 1;
        }
    }

    // A bare arXiv id (`arXiv:2301.12345`, `arxiv hep-th/9901001`).
    static ARXIV: OnceLock<Regex> = OnceLock::new();
    let arxiv = re(&ARXIV, ARXIV_PATTERN);
    let mut hits = 0;
    for caps in arxiv.captures_iter(text) {
        if hits >= MAX_CANDIDATES {
            stopped = true;
            break;
        }
        let (Some(id), Some(all)) = (caps.name("id"), caps.get(0)) else {
            continue;
        };
        if push_named(
            &mut found,
            all.start(),
            None,
            SourceKind::Paper,
            id.as_str(),
            false,
            true,
            all.as_str(),
        ) {
            hits += 1;
        }
    }

    // The same id with no word in front of it, which is what a screenshot of a paper or a
    // listing shows. It fires only where the file says what the number is, and says it *of this
    // number*: an invoice reference (`Ref. 0512.2024`) and a part number (`Part 1011.2024 rev B`)
    // are dotted numbers of the same shape, and one ordinary "paper" earlier in a long part
    // (`our paper catalogue — SKUs 2403.1987, 2205.0001`) is a sentence about the catalogue, not a
    // licence for every quantity in it.
    static ARXIV_BARE: OnceLock<Regex> = OnceLock::new();
    let bare = re(&ARXIV_BARE, ARXIV_BARE_PATTERN);
    let mut hits = 0;
    for m in bare.find_iter(text) {
        if hits >= MAX_CANDIDATES {
            stopped = true;
            break;
        }
        // Not the tail of a longer dotted token, and not the year of a date.
        let before = m.start().checked_sub(1).map(|i| text.as_bytes()[i]);
        if matches!(before, Some(b'0'..=b'9' | b'.' | b'/' | b'-'))
            || text[m.end()..].starts_with('.')
        {
            continue;
        }
        if !id_is_a_paper(&text[..m.start()]) {
            continue;
        }
        if push_named(
            &mut found,
            m.start(),
            None,
            SourceKind::Paper,
            m.as_str(),
            false,
            true,
            m.as_str(),
        ) {
            hits += 1;
        }
    }

    // A bare DOI carries its own shape: `10.` and a slash, which no invoice number has.
    static DOI: OnceLock<Regex> = OnceLock::new();
    let doi = re(&DOI, DOI_PATTERN);
    let mut hits = 0;
    for m in doi.find_iter(text) {
        if hits >= MAX_CANDIDATES {
            stopped = true;
            break;
        }
        // A sentence ends where it says so, and a query is not part of an identifier.
        let id = m
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', '!', '"', '\'']);
        if push_named(
            &mut found,
            m.start(),
            None,
            SourceKind::Paper,
            id,
            false,
            true,
            id,
        ) {
            hits += 1;
        }
    }

    found.sort_by_key(|(pos, _)| *pos);
    // One source appears once (decision (a)), on the key of the thing it names rather than
    // the string that spelled it out.
    let mut seen: HashSet<(String, String)> = HashSet::new();
    found.retain(|(_, c)| seen.insert(dedup_key(c)));
    let left_out = found.len().saturating_sub(MAX_CANDIDATES);
    found.truncate(MAX_CANDIDATES);
    Scan {
        candidates: found.into_iter().map(|(_, c)| c).collect(),
        // Counted after the dedup that made one source one entry: what the list was not
        // given, not a spelling it declined to repeat.
        left_out,
        open_ended: stopped,
    }
}

/// The line the renderer writes, once per share, in the system text of that turn
/// (`super::named_sources_note`). A part whose own text carries a line looking like it is
/// neutralised where the message is built (`super::share_message`), so a file cannot put its own
/// list where the system's stands.
pub(crate) const MARKER: &str = "[named in the source] ";

/// The `[named in the source]` line for a stretch of text, or `None` when it names nothing.
/// Bounded four ways — the number of names, each name, the whole line, and the room the
/// caller has left for it — so one part cannot fill the turn with pointers. What the bounds
/// hid is counted on the line instead of vanishing: a short list that reads as the whole of
/// what a page named is the one thing this line must not be. The addresses in `own` are the
/// owner's own, which the content does not name about.
pub fn named_in_source(text: &str, own: &[String], room: usize) -> Option<String> {
    let cap = MAX_LINE.min(room);
    let mine: Vec<[String; 2]> = own.iter().map(|u| own_shapes(u)).collect();
    let scan = scan(text);
    let items: Vec<String> = scan
        .candidates
        .iter()
        .filter(|c| !names_own_address(&c.pointer(), &mine))
        .map(|c| c.label())
        .collect();
    if items.is_empty() {
        return None;
    }
    // What the text names that she is not given, whether the line's room or the list's cap
    // hid it. A scan that gave up at its cap cannot count the rest, so its number is a floor.
    // `shown` and not `listed`: the pre-check of the owner's own text matches `list` as a substring of
    // its status markers, and these words are the server's, not the shared content's (round 7, finding 4).
    let tail = |hidden: usize| -> String {
        match (hidden, scan.open_ended) {
            (0, false) => String::new(),
            (0, true) => format!(" (no more than {MAX_CANDIDATES} names shown)"),
            (n, false) => format!(" (+{n} more)"),
            (n, true) => format!(" (+{n} more, and no more than {MAX_CANDIDATES} shown)"),
        }
    };
    // Its room is taken before the first name, not left to overflow the cap afterwards.
    let reserve = tail(items.len() + scan.left_out).chars().count();
    let mut line = String::from(MARKER);
    let mut kept = 0;
    for item in &items {
        let add = item.chars().count() + usize::from(kept > 0) * 2;
        if line.chars().count() + add + reserve > cap {
            break;
        }
        if kept > 0 {
            line.push_str(", ");
        }
        line.push_str(item);
        kept += 1;
    }
    if kept == 0 {
        // No name fits the room she has left: say nothing rather than a bare marker.
        return None;
    }
    line.push_str(&tail(items.len() - kept + scan.left_out));
    Some(line)
}

/// Whether a pointer is the address the owner shared himself rather than something the page points
/// at. The comparison is between the addresses, not the spellings of them: the line prints at most
/// two path segments and stops at a character it cannot read, so his own address comes back shorter
/// than it was written — `…/wiki` out of `/wiki/Secretariat_(horse)`, `…/openclaw/openclaw` out of
/// `…/openclaw/openclaw/blob/main/README.md` — and it is still the page he is reading, not a source
/// the page names. A pointer the page makes elsewhere on the same host is a different address and
/// stays.
fn names_own_address(pointer: &str, own: &[[String; 2]]) -> bool {
    own.iter().any(|[full, host]| {
        pointer == host.as_str()
            // The prefix test runs on the address he shared, never on its host alone: a root
            // address *is* its host, and read that way the test asks "is this pointer on his
            // host" and takes every article a front page points at along with it.
            || (full != host && (runs_into(pointer, full) || runs_into(full, pointer)))
    })
}

/// Whether one address runs on into the other along a path segment: the same place written with a
/// page more, or with one less.
fn runs_into(shorter: &str, longer: &str) -> bool {
    longer.starts_with(shorter) && matches!(longer.as_bytes().get(shorter.len()), Some(b'/') | None)
}

/// The two shapes in which a candidate is the address the owner shared rather than something
/// the page names: the pointer as the line prints it, and the bare host of that address, in that
/// order — only the whole address is compared segment by segment ([`names_own_address`]), because
/// the host alone is where the page's own pointers to elsewhere on it begin.
fn own_shapes(url: &str) -> [String; 2] {
    let s = url.trim().to_ascii_lowercase();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(&s);
    let s = s.strip_prefix("www.").unwrap_or(s);
    // A query and a fragment are never part of a pointer, so they do not tell one either.
    let s = s.split(['?', '#']).next().unwrap_or("");
    let full = s.trim_end_matches('/');
    [
        full.to_owned(),
        full.split('/').next().unwrap_or("").to_owned(),
    ]
}

/// Whether the owner's own note asks her to judge a source, not merely react to a
/// picture. English and Danish shapes; deliberately narrow, so a bare "what time
/// is it" or a shopping list is not an evaluation.
#[allow(dead_code)] // P4 wires this into the turn; §4.3 forbids touching share_turn.rs.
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

/// Classify one host/path pair and append the candidate it names, if any. Returns
/// whether one was added, which is how the caller bounds the work. `cut` says the address did not
/// fit what the line prints, which is added to what the name class itself could not carry.
fn push(
    found: &mut Vec<(usize, Candidate)>,
    pos: usize,
    host: String,
    path: &str,
    linked: bool,
    as_shared: &str,
    cut: bool,
) -> bool {
    let raw = path.trim_start_matches('/');
    // An ellipsis anywhere in it means the name was cut: `…Assur…. See the paper` ends
    // in punctuation, which a test on the last characters alone would miss.
    let mut truncated = cut || raw.contains("..") || raw.contains('…');
    let name = raw.trim_end_matches(['.', '…', '/']);
    let mut segments: Vec<&str> = Vec::new();
    for s in name.split('/').map(str::trim) {
        if s.is_empty() {
            continue;
        }
        // A segment that is not a name ends the pointer, so nothing past it is kept. That is a
        // silent cut only when the segment holds a character the line could not write at all:
        // `/acme/app:1.0` and `/@scope/pkg` stop at an ASCII delimiter of the address itself, which
        // is where a pointer ends by its own rule, while `/tilbud/mælk-2024` had a page the line
        // cannot spell and the name she is shown does not say so.
        if !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            if !s.is_ascii() {
                truncated = true;
                // Review 5 G2: when it is the *first* segment the line cannot spell, the address still
                // named a page, and the run the scan did capture is as far as the line can write it —
                // kept, with `truncated` saying the rest is missing. Keeping nothing prints a bare
                // host with an ellipsis glued to it, which is the page lost rather than shortened.
                // The run is ASCII by how it was found, so the slice is at a boundary.
                if segments.is_empty() {
                    let head = &s[..s
                        .find(|c: char| {
                            !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                        })
                        .unwrap_or(s.len())]
                        .trim_end_matches(['.', '-', '_']);
                    if !head.is_empty() {
                        segments.push(head);
                    }
                }
            }
            break;
        }
        segments.push(s);
    }
    let (kind, named) = classify(&host, &segments);
    push_named(
        found,
        pos,
        Some(host),
        kind,
        &named,
        truncated,
        linked,
        as_shared,
    )
}

/// What a name may carry into the line: a letter or a digit of any script, and the punctuation an
/// address, an owner or an identifier is written with. Everything else — the escape of a terminal
/// capture, a direction override, a line separator a file wrote instead of a newline — is not part
/// of anybody's name, and this line is the one the reader is told the renderer wrote.
fn a_name_may_hold(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '/' | '~' | ':' | '@')
}

/// Append one candidate, clipped to a sane size. Whether it duplicates one already found is
/// decided after the positions are sorted, so the text's first spelling is the one kept.
// One argument per field of the candidate plus where it was found; folding them into a built
// Candidate would rewrite every call site of a helper this round only reads.
#[allow(clippy::too_many_arguments)]
fn push_named(
    found: &mut Vec<(usize, Candidate)>,
    pos: usize,
    host: Option<String>,
    kind: SourceKind,
    name: &str,
    truncated: bool,
    linked: bool,
    as_shared: &str,
) -> bool {
    let full = name.trim();
    // Every name comes through here, so this is where the promise is kept: a name ends at the
    // first character the line cannot hold, and one that ended there is a prefix, not the name.
    let (kept, stopped_short) = match full.find(|c: char| !a_name_may_hold(c)) {
        Some(at) => (&full[..at], true),
        None => (full, false),
    };
    let name: String = kept.chars().take(MAX_NAME).collect();
    if name.is_empty() && !matches!(kind, SourceKind::Host) {
        return false;
    }
    found.push((
        pos,
        Candidate {
            kind,
            host,
            name,
            // A name clipped to `MAX_NAME` is a plausible one she cannot find: say so.
            truncated: truncated || stopped_short || full.chars().count() > MAX_NAME,
            linked,
            // The text as it stood is what a later piece compares against, so it is bounded
            // like every other field: the name's length plus the address around it.
            as_shared: as_shared.chars().take(MAX_NAME + 40).collect(),
        },
    ));
    true
}

/// The key one candidate shares with every other spelling of the source it names: the host
/// and the name for a thing that sits on one, the identifier alone for a paper, since the
/// file's two ways of writing one — the id itself and the hub's address for it — name one
/// thing and one of sixteen places is not owed to both.
fn dedup_key(c: &Candidate) -> (String, String) {
    match c.kind {
        SourceKind::Paper => (String::new(), paper_key(&c.name)),
        _ => (
            c.host.as_deref().unwrap_or("").to_ascii_lowercase(),
            c.name.to_ascii_lowercase(),
        ),
    }
}

/// The key a paper is one source under: lower case, without the hub's own path word in
/// front of the id and without the version that follows it — `arxiv.org/abs/2405.01234`,
/// `2405.01234v1` and `10.1016/j.cell.2024.0123` each name one thing, however the file
/// dressed it.
fn paper_key(name: &str) -> String {
    let mut s = name.to_ascii_lowercase();
    for hub in ["abs/", "pdf/", "doi/"] {
        if let Some(rest) = s.strip_prefix(hub) {
            s = rest.to_owned();
            break;
        }
    }
    // A version is part of what she is shown, not part of the work it identifies.
    if let Some(at) = s.rfind('v') {
        let tail = &s[at + 1..];
        if at > 0 && !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            s.truncate(at);
        }
    }
    s
}

/// What a host's path segments name: a person, an organisation, a repository, a model or a
/// paper. Text alone cannot see what a page *is* — `/watch` is a video, `/search` a search
/// page, `/indkoeb` a shop — so a shape is claimed only where the host's own path convention
/// makes it certain, and every other host keeps the name with the neutral word in front of
/// it. The name is what she searches for; the word is a claim about what the file said.
fn classify(host: &str, segments: &[&str]) -> (SourceKind, String) {
    if is_on(host, &["github.com", "gitlab.com", "bitbucket.org"]) {
        if let Some(name) = profile(segments) {
            return (SourceKind::User, name.to_owned());
        }
        if segments.first().is_some_and(|s| GIT_PAGES.contains(s)) {
            return (SourceKind::Host, segments.join("/"));
        }
        return match segments.len() {
            0 => (SourceKind::Host, String::new()),
            1 => (SourceKind::Org, segments[0].to_owned()),
            // A clone URL carries the working copy's own suffix on the name: `lucina.git` is the
            // repository `lucina`, and a pointer she is told to go and read must not end in a
            // suffix the source does not have.
            _ => (
                SourceKind::Repo,
                format!("{}/{}", segments[0], without_clone_suffix(segments[1])),
            ),
        };
    }
    if is_on(host, &["huggingface.co"]) {
        // Under the hub's own word the page is not a model, and the neutral word is the
        // honest one; `meta-llama/Llama-3.1-8B` with no prefix is one by its convention.
        let not_a_model = segments
            .first()
            .is_some_and(|s| *s == "datasets" || *s == "spaces");
        let s = without(segments, &["models", "datasets", "spaces", "organizations"]);
        return match s.len() {
            0 => (SourceKind::Host, String::new()),
            _ if not_a_model => (SourceKind::Host, s.join("/")),
            1 => (SourceKind::Org, s[0].to_owned()),
            _ => (SourceKind::Model, format!("{}/{}", s[0], s[1])),
        };
    }
    if is_on(host, &["arxiv.org"]) {
        // The hub's own word for a work (`/abs/…`, `/pdf/…`), or the shape of an identifier in the
        // path. Anything else is a page of the site: `/about`, `/list/cs.CL/recent` is a listing,
        // and a listing is not a work she is told to go and read. A bare `arxiv.org` with no path
        // at all is the site named, not a paper without one.
        let hub_word = segments.first().is_some_and(|s| *s == "abs" || *s == "pdf");
        let s = without(segments, &["abs", "pdf"]);
        let id = s.join("/").trim_end_matches(".pdf").to_owned();
        return if hub_word || is_arxiv_id(&id) {
            (SourceKind::Paper, id)
        } else {
            (SourceKind::Host, segments.join("/"))
        };
    }
    if is_on(host, &["doi.org", "openreview.net"]) {
        // An identifier in the path is a paper; `/forum` and a listing are a page on the
        // site, and the query that would carry the id is not part of a name.
        let id = segments.first().is_some_and(|s| s.starts_with("10."));
        let name = segments.join("/");
        return if id {
            (SourceKind::Paper, name)
        } else {
            (SourceKind::Host, name)
        };
    }
    // The three package hosts name a work by their path convention and nothing else: with no path
    // segment to hold a name, the bare host is the site it is (`hosted on crates.io`), the same
    // reading `github.com` gets. A candidate with no name and a kind that is not `Host` is dropped,
    // so a bare known host would otherwise vanish for no reason.
    if is_on(host, &["pypi.org"]) {
        let s = without(segments, &["project"]);
        return match s.len() {
            0 => (SourceKind::Host, String::new()),
            _ => (SourceKind::Repo, s.join("/")),
        };
    }
    if is_on(host, &["crates.io"]) {
        let s = without(segments, &["crates"]);
        return match s.first() {
            Some(name) => (SourceKind::Repo, (*name).to_owned()),
            None => (SourceKind::Host, String::new()),
        };
    }
    if is_on(host, &["npmjs.com"]) {
        let s = without(segments, &["package"]);
        return match s.first() {
            Some(name) => (SourceKind::Repo, (*name).to_owned()),
            None => (SourceKind::Host, String::new()),
        };
    }
    // Any other host: the name is its first one or two path segments, and nothing in the
    // text says what they are — `youtube.com/watch` is a video, `registry.npmjs.org/left-pad`
    // a package, `docs.acme.com/users/manual` a manual, `netto.dk/indkoeb` a shop.
    let name = match segments.len() {
        0 => String::new(),
        1 => segments[0].to_owned(),
        _ => format!("{}/{}", segments[0], segments[1]),
    };
    (SourceKind::Host, name)
}

/// A first path segment that is a page of a git host's own, not somebody's account. Not
/// exhaustive: an unlisted page only prints the certain word where it should not. `repos` is the
/// root of the API's own paths (`api.github.com/repos/acme/lucina`), which is not a repository
/// called `repos`, and `git` the host's version-control namespace.
const GIT_PAGES: &[&str] = &[
    "about",
    "collections",
    "discussions",
    "enterprise",
    "events",
    "features",
    "git",
    "issues",
    "join",
    "login",
    "marketplace",
    "orgs",
    "packages",
    "pricing",
    "projects",
    "pull",
    "repos",
    "search",
    "settings",
    "sponsors",
    "team",
    "topics",
    "trending",
];

/// The repository's own name, without the suffix a clone URL carries on it.
fn without_clone_suffix(name: &str) -> String {
    name.strip_suffix(".git").unwrap_or(name).to_owned()
}

/// The hub's two identifier shapes (`2405.01234`, `hep-th/9901001`) — the two [`ARXIV_PATTERN`]
/// admits behind its name, so an arXiv path that is neither is a page of the site rather than a
/// work written in a spelling the word rule would not have taken either.
fn is_arxiv_id(id: &str) -> bool {
    static ARXIV_ID: OnceLock<Regex> = OnceLock::new();
    re(
        &ARXIV_ID,
        r"^(?:\d{4}\.\d{4,5}(?:v\d+)?|[a-z][a-z-]*(?:\.[A-Z]{2})?/\d{7}(?:v\d+)?)$",
    )
    .is_match(id)
}

/// A path that is a person's own page, on a host whose `/u/…` and `/users/…` are accounts.
/// Text alone cannot tell an organisation from a person, so no other shape reads as one and
/// no other host is asked.
fn profile<'a>(segments: &'a [&'a str]) -> Option<&'a str> {
    match segments {
        [p, name, ..] if (*p == "u" || *p == "users") && !name.is_empty() => Some(*name),
        _ => None,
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

    /// The line as a caller with nothing of the owner's in it and the whole of its own room
    /// to spend would get it: what the findings below are about.
    fn line_for(text: &str) -> Option<String> {
        named_in_source(text, &[], MAX_LINE)
    }

    /// What she is shown, one label per source, in the order the line prints them.
    fn labels(text: &str) -> Vec<String> {
        candidate_sources(text).iter().map(|c| c.label()).collect()
    }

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
        assert!(line_for(text).unwrap().contains("named in the source"));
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

    /// Review finding 3: every one of these is a shape OCR really produces.
    #[test]
    fn a_file_or_library_name_never_names_a_source() {
        for text in [
            "run build.sh then deploy.sh",
            "error while loading shared libraries: libssl.so: cannot open shared object file",
            "libc.so.6: version GLIBC_2.34 not found",
            "reopen Lucina.app and try again",
            "attach the vector logo.ai to the letter",
            "the page notes.one is down again",
            "pip install transformers==2.0.dev",
            "docs.example.sh/README is stale",
        ] {
            let c = candidate_sources(text);
            assert!(c.is_empty(), "not a source: {text:?} → {c:?}");
        }
    }

    /// Review 3 N1: only an address is a site. A file path, a configuration value and the value of
    /// a parameter are the same shape as `host.tld/path` and are not one, and the second round's
    /// restored suffix list made them read as sites. What an address the owner wrote out (with a
    /// scheme) or a protocol-relative one (`//cdn.acme.com/e.png`) still counts.
    #[test]
    fn a_path_or_a_value_is_never_named_as_a_site() {
        for text in [
            // A screenshot of a crash report, and of a terminal with the binary's own path.
            "2 lucina 0x10a2b3c40 + 0x1234 /Applications/Secretary.app/Contents/MacOS/secretary",
            "./Lucina.app/Contents/MacOS/lucina",
            // The legacy Mozilla timezone id an .ics property line carries verbatim.
            "DTSTART;TZID=/mozilla.org/20050126_1/Europe/Rome",
            // A version, with a path-shaped tail.
            "pip install transformers==2.0.dev",
            "transformers==2.0.dev/docs",
        ] {
            assert!(candidate_sources(text).is_empty(), "not a site: {text:?}");
            assert!(line_for(text).is_none(), "a line for {text:?}");
        }
        // An address is still an address, however it was introduced or written.
        assert_eq!(
            labels("base_url=http://api.acme.io/v1"),
            ["site api.acme.io/v1"],
            "the owner wrote the scheme out"
        );
        assert_eq!(
            labels("<img src=\"//cdn.acme.com/e.png\">"),
            ["site cdn.acme.com/e.png"],
            "a protocol-relative address begins at its own slashes"
        );
    }

    /// Review 3/4: a bare host only counts when the list knows it, and then
    /// it is a mention, not a link she is told to chase.
    #[test]
    fn a_bare_host_is_a_mention_and_only_known_hosts_may_be_bare() {
        assert!(
            candidate_sources("more at example.com soon").is_empty(),
            "an unknown bare host is not a source"
        );
        let c = candidate_sources("more at https://example.com/about soon");
        assert_eq!(
            kinds(&c),
            vec![(SourceKind::Host, Some("example.com"), "about")],
            "with an address the same host counts, and a word for a shape the text never said"
        );
        assert!(c[0].linked);
        let c = candidate_sources("it is on github.com, that is all");
        assert_eq!(kinds(&c), vec![(SourceKind::Host, Some("github.com"), "")]);
        assert!(!c[0].linked);
        assert!(
            c[0].label().contains("mentioned, not a link"),
            "a bare host must not read as an instruction: {}",
            c[0].label()
        );
        assert!(
            !candidate_sources("github.com/ggerganov/llama.cpp")[0]
                .label()
                .contains("mentioned"),
            "a link is not a mention"
        );
    }

    /// Review 2 finding 6: the first word of a label is a claim about what the file pointed
    /// at, and the rows the second review traced are a shop page, a video, a share button, a
    /// forum page, a dataset and a package. Text cannot see those shapes, so they get the
    /// neutral word around the same name; the hosts whose own path convention does say keep
    /// theirs, and `/u/…` is a person only where that is what it means.
    #[test]
    fn a_kind_word_is_only_claimed_where_the_text_supports_it() {
        for (text, label) in [
            ("https://www.netto.dk/indkoeb", "site netto.dk/indkoeb"),
            (
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "site youtube.com/watch",
            ),
            (
                "https://drive.google.com/file/d/1xV/view",
                "site drive.google.com/file/d",
            ),
            (
                "https://twitter.com/intent/tweet?text=hello",
                "site twitter.com/intent/tweet",
            ),
            (
                "https://openreview.net/forum?id=HyXj8bBFur",
                "site openreview.net/forum",
            ),
            (
                "https://huggingface.co/datasets/openai/Fictional",
                "site huggingface.co/openai/Fictional",
            ),
            (
                "https://registry.npmjs.org/left-pad",
                "site registry.npmjs.org/left-pad",
            ),
            (
                "https://docs.acme.com/users/manual",
                "site docs.acme.com/users/manual",
            ),
            (
                "https://github.com/search?q=llama+kv",
                "site github.com/search",
            ),
        ] {
            assert_eq!(
                line_for(text).unwrap_or_default(),
                format!("[named in the source] {label}"),
                "the label claims a shape the text does not give: {text:?}"
            );
        }
        for (text, label) in [
            (
                "https://github.com/ggerganov/llama.cpp",
                "repo github.com/ggerganov/llama.cpp",
            ),
            ("https://github.com/u/torvalds", "user github.com/torvalds"),
            ("https://gitlab.com/users/gopher", "user gitlab.com/gopher"),
            (
                "https://huggingface.co/meta-llama/Llama-3.1-8B",
                "model huggingface.co/meta-llama/Llama-3.1-8B",
            ),
            ("https://crates.io/crates/serde", "repo crates.io/serde"),
            (
                "https://pypi.org/project/requests/",
                "repo pypi.org/requests",
            ),
            (
                "https://www.npmjs.com/package/left-pad",
                "repo npmjs.com/left-pad",
            ),
        ] {
            assert_eq!(
                line_for(text).unwrap_or_default(),
                format!("[named in the source] {label}"),
                "a host whose own path says what it is lost the certain word: {text:?}"
            );
        }
    }

    /// Review 3 N4: the hub's own word for a work, or the shape of an identifier, is what makes an
    /// arXiv path a paper. `/about` is a page and `/list/cs.CL/recent` a listing, and a listing is
    /// not a work she is told to go and read.
    #[test]
    fn arxiv_names_a_work_only_where_a_work_lives() {
        for (text, label) in [
            ("https://arxiv.org/about", "site arxiv.org/about"),
            (
                "https://arxiv.org/list/cs.CL/recent",
                "site arxiv.org/list/cs.CL/recent",
            ),
            (
                "https://arxiv.org/abs/2405.01234",
                "paper arxiv.org/2405.01234",
            ),
            (
                "https://arxiv.org/pdf/2405.01234v1.pdf",
                "paper arxiv.org/2405.01234v1",
            ),
            // The id in the path is the shape the hub itself serves a work at.
            ("https://arxiv.org/2405.01234", "paper arxiv.org/2405.01234"),
        ] {
            assert_eq!(
                line_for(text).unwrap_or_default(),
                format!("[named in the source] {label}"),
                "a kind word the path does not carry: {text:?}"
            );
        }
    }

    /// Review 3 N8: a host the list knows names a source bare, and bare it is the *site* — the same
    /// reading `github.com` has always had. Dropping a known host that carries no path loses it
    /// entirely, because a candidate with no name and a word that is not `site` is not printed.
    #[test]
    fn a_known_host_without_a_path_names_the_site() {
        for (text, host) in [
            ("published on arxiv.org", "arxiv.org"),
            ("hosted on crates.io", "crates.io"),
            ("uploaded to pypi.org", "pypi.org"),
            ("the package is on npmjs.com", "npmjs.com"),
            ("more at huggingface.co soon", "huggingface.co"),
        ] {
            let c = candidate_sources(text);
            assert_eq!(c.len(), 1, "the bare known host named nothing: {text:?}");
            assert_eq!(c[0].kind, SourceKind::Host, "{c:?}");
            assert!(c[0].name.is_empty(), "a path out of nothing: {c:?}");
            assert_eq!(c[0].host.as_deref(), Some(host), "{c:?}");
            assert!(
                c[0].label().contains("mentioned, not a link"),
                "a mention read as a link: {}",
                c[0].label()
            );
        }
        // With a path the same hosts keep the word their own convention gives.
        assert_eq!(
            labels("https://crates.io/crates/serde"),
            ["repo crates.io/serde"]
        );
        assert_eq!(
            labels("https://www.npmjs.com/package/left-pad"),
            ["repo npmjs.com/left-pad"]
        );
    }

    /// Review 3 N9: the git hosts' own path words, and the suffix a clone URL puts on a name.
    #[test]
    fn a_git_host_knows_the_rest_of_its_own_paths() {
        assert_eq!(
            labels("curl -s https://api.github.com/repos/acme/lucina"),
            ["site api.github.com/repos/acme/lucina"],
            "the root of the API is not a repository named repos"
        );
        assert_eq!(
            labels("git clone https://github.com/acme/lucina.git"),
            ["repo github.com/acme/lucina"],
            "the working copy's own suffix is not part of the repository"
        );
        assert_eq!(
            labels("origin = https://gitlab.com/acme/lucina.git"),
            ["repo gitlab.com/acme/lucina"]
        );
        assert_eq!(
            labels("git log at https://github.com/git/tools"),
            ["site github.com/git/tools"],
            "the host's own version-control namespace is a page"
        );
        // Another host keeps its segments as it had them: a directory called `repos` is a name,
        // and the clone suffix on a thing that is not a git host's repository stays part of it.
        assert_eq!(
            labels("https://acme.com/repos/tool"),
            ["site acme.com/repos/tool"]
        );
        assert_eq!(
            labels("https://acme.com/tool.git"),
            ["site acme.com/tool.git"]
        );
    }

    /// Review 3 N7: a pointer the line cannot print whole says so, however it was cut — a host
    /// shortened to `MAX_HOST`, and an address whose page holds a character the line could not write
    /// (`/mælk`, `the%20manual`). What a pointer stops at by its own convention does not mark it: a
    /// query and a fragment are no part of a name (finding 8), and an ASCII delimiter (`:1.0`,
    /// `@scope`, `+`) ends a segment rather than cutting one — the second review's §5 rows 21 and 22
    /// and this one's row 17 pin those without a marker.
    #[test]
    fn a_name_the_line_cannot_print_whole_says_so() {
        let long_host = format!("https://{}.com/x", "a".repeat(300));
        for text in [
            "https://www.netto.dk/tilbud/mælk-2024",
            "https://acme.com/mælk",
            long_host.as_str(),
            "https://acme.com/docs/the%20manual",
        ] {
            let label = labels(text).pop().unwrap_or_default();
            assert!(
                label.contains("(cut short"),
                "a silent cut, so a whole name reads as this one: {text:?} → {label}"
            );
        }
        for text in [
            "https://www.netto.dk/indkoeb",
            "https://acme.com/docs/manual",
            "openreview.net/forum?id=HyXj8bBFur",
            "https://acme.com/redirect?url=%2Fx",
            "docker run registry.gitlab.com/acme/app:1.0",
            "https://acme.com/a/b+c/d",
        ] {
            let label = labels(text).pop().unwrap_or_default();
            assert!(
                !label.contains("(cut short"),
                "a name that is what the text said, marked as one that is not: {text:?} → {label}"
            );
        }
    }

    /// Review 2 finding 3: a paper page, a DOI footer and a citation line are the ordinary
    /// shapes of an ordinary share, and the work behind them is one source — decision (a)
    /// forbids naming it twice, and a second copy costs a slot of the sixteen.
    #[test]
    fn one_paper_is_named_once_however_the_file_writes_it() {
        for (text, label) in [
            (
                "arXiv:2405.01234v1 [cs.CL] 12 May 2024\nhttps://arxiv.org/abs/2405.01234",
                "paper 2405.01234v1",
            ),
            (
                "https://doi.org/10.1016/j.cell.2024.0123",
                "paper doi.org/10.1016/j.cell.2024.0123",
            ),
            (
                "read the paper 2405.01234, then https://arxiv.org/pdf/2405.01234v1.pdf",
                "paper 2405.01234",
            ),
            (
                "10.1145/3292500.3330701 and https://doi.org/10.1145/3292500.3330701",
                "paper 10.1145/3292500.3330701",
            ),
        ] {
            assert_eq!(
                line_for(text).unwrap_or_default(),
                format!("[named in the source] {label}"),
                "one paper listed twice: {text:?}"
            );
        }
        // Two papers the file wrote in two shapes each are still two, not one.
        assert_eq!(
            candidate_sources("arXiv:1706.03762 https://arxiv.org/abs/2405.01234").len(),
            2
        );
    }

    /// Review 4 F2: an address that came whole out of the file is printed whole. What stands right
    /// after it is the file's own text — an emoji against a bare host, a space in another script —
    /// and not a sign that the line ran out of the address. The percent is the exception that earned
    /// the test: the class stops inside `/x/%C3%A9`, and that address did go on past what it carried.
    #[test]
    fn a_whole_address_is_not_printed_as_a_cut_one() {
        for (text, want) in [
            (
                "it's on github.com🎉 go look",
                "site github.com (mentioned, not a link)",
            ),
            (
                "see https://acme.com/store\u{3000}next",
                "site acme.com/store",
            ),
            (
                "see https://acme.com/store\u{a0}next",
                "site acme.com/store",
            ),
            ("see https://acme.com/store\nnext", "site acme.com/store"),
            (
                "see https://acme.com/docs/the%20manual",
                "site acme.com/docs/the… (cut short — a prefix to search)",
            ),
        ] {
            assert_eq!(
                labels(text).join(", "),
                want,
                "what follows the address is not a cut: {text:?}"
            );
        }
    }

    /// Review 5 G2: a first path segment the line cannot spell whole still leaves the page on the
    /// line — its leading run of printable characters is kept and the name is marked a prefix,
    /// rather than the segment and everything past it vanishing. These are review 4's §6 rows 38, 39
    /// and 41, whose outputs F2's neighbour rule was supposed to produce and never did, because the
    /// name died in the segment loop instead. A segment the address ends by on its own terms (an
    /// ASCII `@`, `+`, `:`) still keeps the path and prints no marker, and a later segment cut is
    /// still the earlier shape: only the first one is rescued.
    #[test]
    fn an_address_keeps_its_path_whatever_script_its_first_segment_is_in() {
        for (text, want) in [
            (
                "詳しくは https://acme.com/x。あとで確認",
                "site acme.com/x… (cut short — a prefix to search)",
            ),
            (
                "consultez «https://acme.com/boutique» pour la suite",
                "site acme.com/boutique… (cut short — a prefix to search)",
            ),
            (
                "مرحبا https://acme.com/store—متجر",
                "site acme.com/store… (cut short — a prefix to search)",
            ),
            (
                "https://acme.com/mælk",
                "site acme.com/m… (cut short — a prefix to search)",
            ),
        ] {
            assert_eq!(
                labels(text).join(", "),
                want,
                "the page a non-ASCII first segment names went from the line: {text:?}"
            );
        }
        // What the fix must not reach: a refused segment of nothing but ASCII ends the pointer by the
        // address's own rule and prints no marker, and a cut second segment still costs everything
        // past it — only the first one is rescued.
        for (text, want) in [
            ("https://acme.com/@scope/pkg", "site acme.com"),
            (
                "Tilbud på www.netto.dk/tilbud/mælk-2024 gælder til søndag",
                "site netto.dk/tilbud… (cut short — a prefix to search)",
            ),
        ] {
            assert_eq!(
                labels(text).join(", "),
                want,
                "an ASCII cut or a later segment moved with it: {text:?}"
            );
        }
    }

    /// Review 2 finding 13: every field of a candidate is bounded — including `as_shared`,
    /// which nothing renders today and P4 writes into the job file.
    #[test]
    fn every_field_of_a_candidate_is_bounded() {
        let huge = format!(
            "https://{}com/{}",
            "segment.".repeat(200),
            "q".repeat(20_000)
        );
        let c = candidate_sources(&huge);
        assert_eq!(c.len(), 1, "{c:?}");
        for x in &c {
            let host = x.host.clone().unwrap_or_default();
            assert!(
                host.chars().count() <= MAX_HOST,
                "a {}-char host",
                host.chars().count()
            );
            assert!(
                x.name.chars().count() <= MAX_NAME,
                "a {}-char name",
                x.name.chars().count()
            );
            assert!(
                x.as_shared.chars().count() <= MAX_NAME + 40,
                "a {}-char as_shared",
                x.as_shared.chars().count()
            );
            let back: Candidate = serde_json::from_str(&serde_json::to_string(x).unwrap()).unwrap();
            assert_eq!(back, *x);
        }
        // A wall of them cannot break out of the line, with the fields kept whole.
        let many = (0..40)
            .map(|i| format!("https://h{i}.com/{}", "q".repeat(2000)))
            .collect::<Vec<_>>()
            .join(" ");
        let line = line_for(&many).unwrap();
        assert!(
            line.chars().count() <= MAX_LINE,
            "{} chars",
            line.chars().count()
        );
        assert_eq!(line.matches("[named in the source]").count(), 1, "{line}");
    }

    #[test]
    fn nothing_is_named_in_plain_prose() {
        assert!(candidate_sources("milk, eggs, and bread from the shop").is_empty());
        assert!(line_for("a plain note with no links").is_none());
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

    /// Review finding 11: the cap bounds the work, not only the output. A page of 20 000
    /// hosts stops at the list's length, and the names it keeps are the ones it met first.
    #[test]
    fn a_page_of_hosts_stops_at_the_list_and_keeps_the_earliest() {
        let huge = (0..20_000)
            .map(|i| format!("see https://host{i}.com/r "))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(huge.len() > 400_000, "the reviewed shape: a long page");
        let c = candidate_sources(&huge);
        assert_eq!(c.len(), MAX_CANDIDATES, "{c:?}");
        assert_eq!(c[0].host.as_deref(), Some("host0.com"), "{c:?}");
        assert_eq!(
            c[MAX_CANDIDATES - 1].host.as_deref(),
            Some("host15.com"),
            "the list is the head of the text, not its tail"
        );
        // And a source the text led with survives a wall of hosts behind it.
        let tail = format!("10.5281/zenodo.1234 then {}", huge);
        let c = candidate_sources(&tail);
        assert_eq!(c.len(), MAX_CANDIDATES, "{c:?}");
        assert_eq!(
            (c[0].kind, c[0].name.as_str()),
            (SourceKind::Paper, "10.5281/zenodo.1234"),
            "the doi the text led with is still first: {:?}",
            &c[..2]
        );
    }

    /// Review finding 4: the domain half of an address is not something the file
    /// points at, however many rules would otherwise match it.
    #[test]
    fn an_email_address_names_no_source() {
        for text in [
            "reply to clara.meyer@meyers-bureau.co please",
            "mail me at persona@gmail.com and cc dev@crates.io",
            "mailto:someone@github.com/whatever",
            "the owner is maintainer@pypi.org",
        ] {
            let c = candidate_sources(text);
            assert!(
                c.is_empty(),
                "an e-mail domain is not a source: {text:?} → {c:?}"
            );
        }
    }

    /// Review finding 7: the list follows the text, so a page of mirrors cannot bury
    /// the paper the text led with.
    #[test]
    fn the_list_follows_first_appearance() {
        let mut text = String::from("arXiv:2405.01234 — mirrors at ");
        for i in 0..17 {
            text.push_str(&format!("h{i}.com/r, "));
        }
        let c = candidate_sources(&text);
        assert_eq!(c.len(), MAX_CANDIDATES, "{c:?}");
        assert_eq!(
            (c[0].kind, c[0].host.as_deref(), c[0].name.as_str()),
            (SourceKind::Paper, None, "2405.01234"),
            "the paper comes first: {c:?}"
        );
        assert_eq!(
            (c[1].kind, c[1].host.as_deref()),
            (SourceKind::Host, Some("h0.com")),
            "then the mirrors in order: {c:?}"
        );
    }

    /// Review finding 8: a lookalike, a query, a fragment, a port.
    #[test]
    fn a_lookalike_or_query_host_is_not_named_as_certain() {
        // U+0067 SCRIPT G: the ASCII tail of a lookalike host is not a host.
        assert!(
            candidate_sources("read ɡithub.com/foo").is_empty(),
            "a lookalike's tail is not a source"
        );
        assert!(
            candidate_sources("загрузи github.com/foo сейчас").is_empty()
                || candidate_sources("загрузи github.com/foo сейчас")[0].name == "foo",
            "a host against a Cyrillic letter is a guess"
        );
        let c = candidate_sources("https://github.com/search?q=llama+kv");
        assert_eq!(c[0].name, "search", "a query is not a name: {c:?}");
        assert!(!c[0].name.contains('?'), "{c:?}");
        let c = candidate_sources("https://example.com/#/repo/foo");
        assert_eq!(
            c[0].kind,
            SourceKind::Host,
            "a fragment is not a path: {c:?}"
        );
        assert!(!c[0].name.contains('#'), "{c:?}");
        let c = candidate_sources("https://gitlab.example.com:443/org/repo");
        assert_eq!(
            c[0].name, "org/repo",
            "a port is not the end of a host: {c:?}"
        );
        // A README badge reaches the list as a site's path now that `.io` counts again
        // (finding 5); what it must never reach it as is somebody's repository (finding 6).
        let c = candidate_sources("img.shields.io/badge/license-MIT-green");
        assert_eq!(
            c.iter().map(|x| x.kind).collect::<Vec<_>>(),
            vec![SourceKind::Host],
            "a README badge is not a repository: {c:?}"
        );
        assert_eq!(c[0].label(), "site img.shields.io/badge/license-MIT-green");
    }

    /// Review finding 8: the country suffixes this house reads, with an address.
    #[test]
    fn the_country_suffixes_the_house_reads_need_an_address() {
        for text in [
            "https://dr.dk/nyheder/seneste",
            "pol.dk/politik",
            "https://some-site.eu/about",
            "https://www.npr.org/2026/12/25/the-story",
        ] {
            let c = candidate_sources(text);
            assert!(!c.is_empty(), "the owner's press names nothing: {text:?}");
        }
        assert!(
            candidate_sources("read pol.dk today").is_empty(),
            "a bare two-letter host is not a source"
        );
    }

    /// Review 2 finding 5: an address the owner wrote out names a source whatever its
    /// suffix, and the suffix list is left to decide the bare shapes. The file names and
    /// version strings of the first review stay out of the list.
    #[test]
    fn an_address_names_a_source_whatever_its_suffix() {
        for text in [
            "https://acme.io/pricing",
            "https://linear.app/teamX/issue-12",
            "https://acme.dev/docs/install",
            "https://notion.so/acme/specs",
            "join discord.gg/lucina",
            "pull from registry.k8s.io/etcd:3.5.12",
            "https://registry.k8s.io/etcd",
            // A suffix no list in this file holds: the scheme is what says it is an address.
            "https://research.google/brain",
        ] {
            let c = candidate_sources(text);
            assert!(
                !c.is_empty(),
                "the owner's address names nothing: {text:?} → {c:?}"
            );
        }
        for text in [
            "run build.sh then deploy.sh",
            "docs.example.sh/README is stale",
            "the page notes.one is down again",
            "reopen Lucina.app and try again",
            "pip install transformers==2.0.dev",
            "more at example.com soon",
            "read pol.dk today",
        ] {
            assert!(candidate_sources(text).is_empty(), "not a source: {text:?}");
        }
    }

    /// Review 2 finding 8: an identifier ends where it says so. The DOI rule had a wider tail
    /// than the URL rule's path, so it carried a query and a sentence's stop into the name.
    #[test]
    fn an_identifier_stops_where_the_identifier_does() {
        for (text, want) in [
            (
                "doi 10.1234/zenodo.5678?redirect=true",
                "paper 10.1234/zenodo.5678",
            ),
            ("See 10.1234/abc.", "paper 10.1234/abc"),
            (
                "https://doi.org/10.1016/j.cell.2024.0123?ref=x",
                "paper doi.org/10.1016/j.cell.2024.0123",
            ),
        ] {
            assert_eq!(
                labels(text).join(", "),
                want,
                "the tail is not part of the identifier: {text:?}"
            );
        }
    }

    /// Review 4 F3: every name reaches the trusted line through one filter. A DOI's tail is the
    /// widest class in the file, so a terminal capture of a coloured reference, or a page with an
    /// invisible direction mark inside an identifier, copied that character into the one line the
    /// reader is told is the system's list.
    #[test]
    fn no_control_or_format_mark_reaches_the_line() {
        let dangerous = |c: char| {
            c.is_control()
                || matches!(
                    c,
                    '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{feff}'
                )
        };
        for text in [
            "doi:10.1234/\u{1b}[0mcell",
            "10.1234/\u{202E}x",
            "doi:10.1234/zenodo.\u{200b}5678",
            "doi:10.1234/a\u{0}b",
            "doi:10.1234/ok\u{2066}more\u{2069}",
        ] {
            let line = line_for(text).expect("a doi names a paper");
            assert!(
                !line.chars().any(dangerous),
                "the file's own mark stands in the trusted line: {text:?} → {line:?}"
            );
            assert!(
                line.contains("(cut short"),
                "the name stopped where the file's characters stopped, and says nothing: {line}"
            );
        }
        // The finding's two inputs, as the line prints them now.
        for text in ["doi:10.1234/\u{1b}[0mcell", "10.1234/\u{202E}x"] {
            assert_eq!(
                labels(text).join(", "),
                "paper 10.1234/… (cut short — a prefix to search)",
                "the name is what the line can hold: {text:?}"
            );
        }
    }

    /// Review 2 finding 10: `0512.2024` and `1011.2024` are an invoice reference and a part
    /// number, and a bare arXiv id is only an id where the file says what the number is.
    #[test]
    fn a_dotted_number_is_an_id_only_next_to_a_word_that_says_so() {
        for text in [
            "Pago con transferencia — Ref. 0512.2024 — Total 1.234,56 €",
            "Part 1011.2024 rev B",
            "Reference 0612.2024 for the order of 0712.2024",
        ] {
            assert!(candidate_sources(text).is_empty(), "not a paper: {text:?}");
        }
        // Where the file does say so, the id is still caught with nothing else about.
        assert_eq!(labels("the preprint is 2405.01234"), ["paper 2405.01234"]);
        assert_eq!(labels("arxiv 2405.01234v2"), ["paper 2405.01234v2"]);
        assert_eq!(labels("the paper is 2405.01234"), ["paper 2405.01234"]);
        assert_eq!(labels("Paper: 1706.03762"), ["paper 1706.03762"]);
        // Review 3 N6: the word is read of the number, not of the part. One ordinary "paper" in a
        // long text licenses nothing that follows it — the word standing in front of each of these
        // says what the number is, and it is not an identifier.
        for text in [
            "printed from our paper catalogue — SKUs 2403.1987, 2205.0001, 2401.0002",
            "the paper for the office lists 2403.1987 as item nine",
            "a paper here, and much further down in the same part 2403.1987 is a stock number",
        ] {
            assert!(
                candidate_sources(text).is_empty(),
                "not an id of its own: {text:?}"
            );
        }
        // A word two lines back is still too far: the number stands on its own line.
        assert!(
            candidate_sources("arXiv preprints\n\n2403.1987").is_empty(),
            "a header is not a label"
        );
    }

    /// Review 2 finding 7: the address the owner shared himself is the thing she is reading, not
    /// a source the page points at — and the exclusion takes that address and nothing else.
    #[test]
    fn the_address_the_owner_shared_is_not_one_of_his_sources() {
        let page = "### 1. shared page — link\n\
                    Data: {\"url\":\"https://acme.com/blog/post\",\"host\":\"acme.com\"}\n\
                    Text:\nThe post is about the cache, at acme.com/blog/post\n";
        let own = ["https://acme.com/blog/post".to_owned()];
        assert!(
            line_for(page).is_some(),
            "the shape the finding describes is not reproducible"
        );
        assert_eq!(
            named_in_source(page, &own, MAX_LINE),
            None,
            "his own address is named back at him"
        );
        let more = format!("{page} and https://github.com/ggerganov/llama.cpp\n");
        let line =
            named_in_source(&more, &own, MAX_LINE).expect("the pointer the page makes stays");
        assert!(
            line.contains("repo github.com/ggerganov/llama.cpp"),
            "{line}"
        );
        assert!(
            !line.contains("acme.com"),
            "his own address is still there: {line}"
        );
    }

    /// Review 3 N3 (finding 7's remainder): the owner's own address is held out of the list as the
    /// source it is, not as the string the page happened to write. The line prints a shallower
    /// shape of it than the address he sent, because it keeps two path segments and stops at a
    /// character it cannot read.
    #[test]
    fn his_own_address_is_not_listed_in_the_shape_the_line_prints() {
        let deep = "https://github.com/openclaw/openclaw/blob/main/README.md".to_owned();
        let page = "Star us at github.com/openclaw/openclaw";
        assert!(
            line_for(page).is_some(),
            "the shape the finding describes is not reproducible"
        );
        assert_eq!(
            named_in_source(page, &[deep], MAX_LINE),
            None,
            "the repository he linked is named back at him as one the page points at"
        );

        // His own article, printed by the line as the index that holds it.
        let article = "https://en.wikipedia.org/wiki/Secretariat_(horse)".to_owned();
        let same = "en.wikipedia.org/wiki/Secretariat_(horse)";
        let c = candidate_sources(same);
        assert_eq!(c[0].pointer(), "en.wikipedia.org/wiki", "{c:?}");
        assert_eq!(
            named_in_source(same, &[article], MAX_LINE),
            None,
            "his own page is listed as a source the page points at"
        );

        // Elsewhere on the same host is another address, and stays on the line.
        let blog = "https://acme.com/blog/post".to_owned();
        assert_eq!(
            named_in_source("see acme.com/pricing", &[blog], MAX_LINE).as_deref(),
            Some("[named in the source] site acme.com/pricing"),
            "a pointer the page makes elsewhere was taken with his own"
        );
    }

    /// Review 4 F1: a share whose address is a site root — a front page, a shop home, a profile, the
    /// commonest link there is — still names what the page points at. The host alone is not the page
    /// he is reading, so the segment-by-segment comparison needs a path on his side to run against;
    /// his own address, printed whole, is the one pointer that stays out.
    #[test]
    fn a_shared_site_root_keeps_the_pointers_the_page_makes_on_it() {
        let page = "Nyheder: dr.dk/nyheder/politik/udspil — Kultur: dr.dk/kultur/anmeldelse";
        let root = ["https://www.dr.dk".to_owned()];
        assert_eq!(
            named_in_source(page, &[], MAX_LINE).as_deref(),
            named_in_source(page, &root, MAX_LINE).as_deref(),
            "a root share switched the list off for its own host"
        );
        assert_eq!(
            named_in_source(page, &root, MAX_LINE).as_deref(),
            Some("[named in the source] site dr.dk/nyheder/politik, site dr.dk/kultur/anmeldelse"),
            "the articles a front page points at are the sources of a front page"
        );
        // The address he shared, in the shape the line prints it, is still not one of them.
        assert_eq!(
            named_in_source("kilden er https://dr.dk, set i dag", &root, MAX_LINE),
            None,
            "his own address came back as something the page points at"
        );
        // With a path on his side the comparison runs, and his own article is eaten while the
        // page's other pointer stays (the third review's rows).
        let deep = ["https://www.dr.dk/nyheder/politik/udspil".to_owned()];
        assert_eq!(
            named_in_source(page, &deep, MAX_LINE).as_deref(),
            Some("[named in the source] site dr.dk/kultur/anmeldelse"),
            "the page's own article is named back at him, or the other one went with it"
        );
    }

    /// The second review's §5, end to end: the forty-eight inputs it traced by hand, with the
    /// output the findings say is right. `&[]` is no line and zero characters; `&["…"]` is a row
    /// whose point is that the list could not hold the page (checked on the line, not the labels).
    #[test]
    fn the_reviewed_inputs_come_out_as_the_second_review_worked_out() {
        let twenty_links = "![build](https://img.shields.io/badge/license-MIT-green) \
             [docs](https://docs.example.com/getting-started) \
             [tweet](https://twitter.com/intent/tweet?text=hello) \
             [chat](https://discord.gg/lucina) \
             [paper](https://arxiv.org/abs/2405.01234) \
             [blog](https://openai.com/index/gpt-4) \
             [issue](https://linear.app/teamX/issue-12) \
             [notion](https://notion.so/acme/specs) \
             [shop](https://www.netto.dk/indkoeb) \
             [license](https://opensource.org/licenses/Apache-2.0) \
             [repo](https://github.com/openclaw/openclaw) \
             [pkg](https://www.npmjs.com/package/left-pad) \
             [crate](https://crates.io/crates/serde) \
             [py](https://pypi.org/project/requests/) \
             [hub](https://huggingface.co/datasets/openai/Fictional) \
             [doi](https://doi.org/10.1016/j.cell.2024.0123) \
             [k8s](https://registry.k8s.io/etcd) \
             [acme](https://acme.io/pricing) \
             [youtu](https://youtu.be/dQw4w9WgXcQ) \
             [install](https://acme.dev/docs/install)";
        let wall = (0..4_000)
            .map(|i| format!("a{i}.sh lib-{i}.so notes{i}.one "))
            .collect::<String>();

        for (n, (input, want)) in [
            (
                "KV-cache is O(1) at 27 MB on a 35B model.\ngithub.com/Symbolia-Assur…\n27 MB / token",
                &["org github.com/Symbolia-Assur… (cut short — a prefix to search)"][..],
            ),
            (
                "weights at [github.com/foo…]",
                &["org github.com/foo… (cut short — a prefix to search)"][..],
            ),
            (
                "mirror at github.com/Symbolia-Assur...)",
                &["org github.com/Symbolia-Assur… (cut short — a prefix to search)"][..],
            ),
            (
                "https://github.com/ggerganov/llama.…",
                &["repo github.com/ggerganov/llama… (cut short — a prefix to search)"][..],
            ),
            // 5: cut by the frame with no ellipsis. No extractor can see that, so the name is
            // printed plain and the framing sentence is what tells her to search it.
            (
                "the README ends: github.com/ggerganov/llama",
                &["repo github.com/ggerganov/llama"][..],
            ),
            ("read https://github.com/acme/app", &["repo github.com/acme/app"][..]),
            ("https://www.youtube.com/watch?v=dQw4w9WgXcQ", &["site youtube.com/watch"][..]),
            ("https://example.com/#/repo/foo", &["site example.com"][..]),
            (
                "https://gitlab.example.com:443/org/repo",
                &["site gitlab.example.com/org/repo"][..],
            ),
            ("https://github.com/search?q=llama+kv", &["site github.com/search"][..]),
            ("run build.sh then deploy.sh", &[]),
            (
                "error while loading shared libraries: libssl.so: cannot open shared object file",
                &[],
            ),
            ("libc.so.6: version GLIBC_2.34 not found", &[]),
            ("reopen Lucina.app and try again", &[]),
            ("pip install transformers==2.0.dev", &[]),
            ("docs.example.sh/README is stale", &[]),
            (
                "npm error 404 'left-pad' - GET https://registry.npmjs.org/left-pad",
                &["site registry.npmjs.org/left-pad"][..],
            ),
            ("pull from registry.k8s.io/etcd:3.5.12", &["site registry.k8s.io"][..]),
            ("https://linear.app/teamX/issue-12", &["site linear.app/teamX/issue-12"][..]),
            ("https://notion.so/acme/specs", &["site notion.so/acme/specs"][..]),
            ("join discord.gg/lucina", &["site discord.gg/lucina"][..]),
            ("https://acme.io/pricing", &["site acme.io/pricing"][..]),
            // 23: written out with a scheme, so it is an address and counts (finding 5's rule).
            ("https://openclaw.ai", &["site openclaw.ai"][..]),
            ("reply to clara.meyer@meyers-bureau.co please", &[]),
            ("mail me at persona@gmail.com and cc dev@crates.io", &[]),
            ("mailto:someone@github.com/whatever", &[]),
            (
                "From: Anna Berg <anna.berg@berg-consult.dk>\nBerg Consult — berg-consult.dk\n+45 12 34 56 78",
                &[],
            ),
            ("-- Berg Consult · info@berg-consult.dk · web: berg-consult.dk", &[]),
            (
                "Attention Is All You Need\nnijuan@google.com\nCode: github.com/tensorflow/tensorflow\nPaper: 1706.03762",
                &["repo github.com/tensorflow/tensorflow", "paper 1706.03762"][..],
            ),
            (
                "arXiv:2405.01234v1 [cs.CL] 12 May 2024\nhttps://arxiv.org/abs/2405.01234",
                &["paper 2405.01234v1"][..],
            ),
            (
                "https://doi.org/10.1016/j.cell.2024.0123",
                &["paper doi.org/10.1016/j.cell.2024.0123"][..],
            ),
            (
                "[1] Vaswani et al., arXiv:1706.03762\n[2] doi 10.1145/3292500.3330701",
                &["paper 1706.03762", "paper 10.1145/3292500.3330701"][..],
            ),
            ("openreview.net/forum?id=HyXj8bBFur", &["site openreview.net/forum"][..]),
            (
                "Fattura n. 2026/118\nP.IVA 12345678901\nwww.acme.it/prodotto/x.html\nTotale 1.234,56 €",
                &["site acme.it/prodotto/x.html"][..],
            ),
            (
                "Netto\n24-12-2026 14:32\nwww.netto.dk/indkoeb\nTotal 245,60 kr\nCVR 12345678",
                &["site netto.dk/indkoeb"][..],
            ),
            ("Pago con transferencia — Ref. 0512.2024 — Total 1.234,56 €", &[]),
            (
                "Kan vi bruge det her? Ligger på github.com/lucina/app",
                &["repo github.com/lucina/app"][..],
            ),
            ("Hvad tænker du overhovedet om det her? De siger, at det bliver godt.", &[]),
            (
                "https://huggingface.co/datasets/openai/Fictional",
                &["site huggingface.co/openai/Fictional"][..],
            ),
            ("https://crates.io/crates/serde", &["repo crates.io/serde"][..]),
            ("https://pypi.org/project/requests/", &["repo pypi.org/requests"][..]),
            (twenty_links, &["…"][..]),
            ("read ɡithub.com/foo", &[]),
            ("read ſgithub.com/x", &[]),
            ("https://gıthub.com/foo", &[]),
            ("https://münchen.de/artikel", &[]),
            ("github.com@evil.com/x", &["site github.com (mentioned, not a link)"][..]),
            (wall.as_str(), &[]),
        ]
        .iter()
        .enumerate()
        {
            let got = labels(input);
            if want.first() == Some(&"…") {
                assert_eq!(got.len(), MAX_CANDIDATES, "row {}: {got:?}", n + 1);
                let line = line_for(input).expect("a page of links names a list");
                assert!(
                    line.contains(&format!("(no more than {MAX_CANDIDATES} names shown)")),
                    "row {}: {} names read as the whole page: {line}",
                    n + 1,
                    got.len()
                );
                assert!(line.chars().count() <= MAX_LINE, "row {}: the line is bounded", n + 1);
                continue;
            }
            let shown: Vec<&str> = got.iter().map(String::as_str).collect();
            assert_eq!(shown, want.to_vec(), "row {} of §5: {input:?}", n + 1);
            if want.is_empty() {
                assert!(line_for(input).is_none(), "row {}: a line for nothing", n + 1);
            }
        }
    }

    /// The third review's inputs (§5's new rows and N1–N9), as the code reads them now: what each
    /// finding asks to change, and the rows that were right last round and had to stay right.
    #[test]
    fn the_reviewed_inputs_come_out_as_the_third_review_worked_out() {
        let long_host = format!("https://{}.com/x", "a".repeat(300));
        let cut = "… (cut short — a prefix to search)";
        for (n, (input, want)) in [
            // N1: a filesystem path, a configuration value, the value of a parameter.
            (
                "2 lucina 0x10a2b3c40 + 0x1234 /Applications/Secretary.app/Contents/MacOS/secretary",
                &[][..],
            ),
            ("DTSTART;TZID=/mozilla.org/20050126_1/Europe/Rome", &[][..]),
            ("./Lucina.app/Contents/MacOS/lucina", &[][..]),
            ("pip install transformers==2.0.dev", &[][..]),
            ("transformers==2.0.dev/docs", &[][..]),
            ("C:\\Users\\jon\\Documents\\app.config\\logs.txt", &[][..]),
            ("proxy_pass http://10.0.0.5:8080/;", &[][..]),
            // …and an address is still one, however it was introduced.
            ("base_url=http://api.acme.io/v1", &["site api.acme.io/v1"][..]),
            (
                "<a href=\"https://acme.com/pricing\">buy</a>",
                &["site acme.com/pricing"][..],
            ),
            ("<img src=\"//cdn.acme.com/e.png\">", &["site cdn.acme.com/e.png"][..]),
            // N9: the API's own root, and the suffix a clone URL carries.
            (
                "curl -s https://api.github.com/repos/acme/lucina",
                &["site api.github.com/repos/acme/lucina"][..],
            ),
            (
                "git clone https://github.com/acme/lucina.git",
                &["repo github.com/acme/lucina"][..],
            ),
            ("origin git@github.com:acme/lucina.git (fetch)", &[][..]),
            (
                "docker run registry.gitlab.com/acme/app:1.0",
                &["org registry.gitlab.com/acme"][..],
            ),
            (
                "npm error 404 '@scope/pkg' - GET https://registry.npmjs.org/@scope/pkg",
                &["site registry.npmjs.org"][..],
            ),
            ("https://www.youtube.com/watch?v=dQw4w9WgXcQ", &["site youtube.com/watch"][..]),
            // N4: a page of the hub is not a work.
            ("https://arxiv.org/about", &["site arxiv.org/about"][..]),
            (
                "https://arxiv.org/list/cs.CL/recent",
                &["site arxiv.org/list/cs.CL/recent"][..],
            ),
            // N6: one ordinary word does not license every number after it.
            (
                "printed from our paper catalogue — SKUs 2403.1987, 2205.0001, 2401.0002",
                &[][..],
            ),
            // N7: a name the line could not print whole.
            (
                "https://www.netto.dk/tilbud/mælk-2024",
                &["site netto.dk/tilbud… (cut short — a prefix to search)"][..],
            ),
            // What was right last round and stays right.
            ("Netto\n24-12-2026 14:32\nwww.netto.dk/indkoeb\nTotal 245,60 kr\nCVR 12345678", &[
                "site netto.dk/indkoeb"
            ][..]),
            ("https://openclaw.ai", &["site openclaw.ai"][..]),
            (
                "![build](https://img.shields.io/badge/license-MIT-green)",
                &["site img.shields.io/badge/license-MIT-green"][..],
            ),
            (
                "KV-cache is O(1) at 27 MB on a 35B model.\ngithub.com/Symbolia-Assur…\n27 MB / token",
                &["org github.com/Symbolia-Assur… (cut short — a prefix to search)"][..],
            ),
            ("read ɡithub.com/foo", &[][..]),
            ("🎉 github.com/acme/x", &["repo github.com/acme/x"][..]),
            ("\u{202E}https://acme.com/x", &["site acme.com/x"][..]),
            ("github.com/\\u{202E}y", &["site github.com"][..]),
            ("10.1016/j.cell.2024.0123?ref=menu", &["paper 10.1016/j.cell.2024.0123"][..]),
            (
                "Leggi tutto su repubblica.it/articolo/123",
                &["site repubblica.it/articolo/123"][..],
            ),
            // N8: a known host names a source bare, and bare it is the site.
            (
                "it is on github.com, that is all",
                &["site github.com (mentioned, not a link)"][..],
            ),
            (
                "published on arxiv.org",
                &["site arxiv.org (mentioned, not a link)"][..],
            ),
            (
                "hosted on crates.io",
                &["site crates.io (mentioned, not a link)"][..],
            ),
        ]
        .iter()
        .enumerate()
        {
            let got = labels(input);
            let shown: Vec<&str> = got.iter().map(String::as_str).collect();
            assert_eq!(
                shown,
                want.to_vec(),
                "row {} of the third §5: {input:?}",
                n + 1
            );
            if want.is_empty() {
                assert!(line_for(input).is_none(), "row {}: a line for nothing", n + 1);
            }
        }
        // The one input whose host is a 300-character token is named with the marker on it, and the
        // host itself is shorter than the text's.
        let label = labels(&long_host).pop().unwrap_or_default();
        assert!(
            label.ends_with(cut),
            "a host cut to MAX_HOST, unmarked: {label}"
        );
        assert!(
            label.chars().count() < 300 + 20,
            "the host was not shortened: {} chars",
            label.chars().count()
        );

        // N3: the owner's own address is not a source the page points at, whatever shape either of
        // them is written in.
        let page = "Star us at github.com/openclaw/openclaw, or read \
                    https://en.wikipedia.org/wiki/Secretariat_(horse)";
        let own = [
            "https://github.com/openclaw/openclaw/blob/main/README.md".to_owned(),
            "https://en.wikipedia.org/wiki/Secretariat_(horse)".to_owned(),
        ];
        assert_eq!(
            named_in_source(page, &own, MAX_LINE),
            None,
            "his own page, framed as something the page points at"
        );
        // Somewhere else on the same host is still a source of its own.
        assert_eq!(
            named_in_source(
                "buy at acme.com/pricing; this page is https://acme.com/blog/post",
                &["https://acme.com/blog/post".to_owned()],
                MAX_LINE
            )
            .as_deref(),
            Some("[named in the source] site acme.com/pricing"),
            "the skip took the host and not the address"
        );
    }

    /// Review finding 9: a cut name stays a cut name when the ellipsis is followed by
    /// punctuation, and a clipped name is marked too.
    #[test]
    fn an_ellipsis_before_punctuation_still_marks_a_cut_name() {
        for text in [
            "github.com/Symbolia-Assur…. See the paper",
            "weights at [github.com/foo…]",
            "mirror at github.com/Symbolia-Assur...)",
        ] {
            let c = candidate_sources(text);
            assert!(
                c.iter().any(|x| x.truncated),
                "a cut name must be marked as cut: {text:?} → {c:?}"
            );
        }
        let line = line_for("github.com/Symbolia-Assur…. See the paper").unwrap();
        assert!(
            line.contains("cut short — a prefix to search"),
            "the rule's annotation is missing: {line}"
        );
    }

    #[test]
    fn a_clipped_name_is_marked_cut_short() {
        let long = format!("github.com/ggerganov/{}", "a-long-release-name-".repeat(12));
        let c = candidate_sources(&long);
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(
            c[0].truncated,
            "a name clipped to MAX_NAME is not the name the file gave: {:?}",
            c[0].name
        );
        assert!(c[0].name.chars().count() <= MAX_NAME);
    }

    /// Review finding 10: the line she is given is bounded, however much the file names.
    #[test]
    fn the_named_line_is_bounded() {
        let dotted = format!("https://{}com/readme", "segment.".repeat(200));
        let c = candidate_sources(&dotted);
        assert_eq!(c.len(), 1, "{c:?}");
        let host = c[0].host.clone().unwrap_or_default();
        assert!(
            host.chars().count() <= MAX_HOST,
            "one long dotted token gave a {}-char host",
            host.chars().count()
        );
        let line = line_for(&dotted).expect("a host is named");
        assert!(
            line.chars().count() <= MAX_LINE,
            "the line is {} chars",
            line.chars().count()
        );

        let many = (0..40)
            .map(|i| format!("https://github.com/o{i}/r"))
            .collect::<Vec<_>>()
            .join(" ");
        let line = line_for(&many).unwrap();
        assert!(
            line.chars().count() <= MAX_LINE,
            "40 hosts give {} chars",
            line.chars().count()
        );
        assert_eq!(line.matches("[named in the source]").count(), 1, "{line}");
    }

    /// Review finding 12: the report's bare arXiv id, which the word rule did not give.
    #[test]
    fn a_bare_arxiv_id_names_a_paper() {
        let c = candidate_sources("the paper is 2405.01234, 27 MB of cache");
        assert!(
            kinds(&c).contains(&(SourceKind::Paper, None, "2405.01234")),
            "a bare id names the paper: {c:?}"
        );
        assert_eq!(candidate_sources("the paper is 2405.01234v2").len(), 1);
        // The shapes that look like one: a date, a DOI path segment, a version, a measure.
        for text in [
            "due 2024.01.15",
            "see j.cell.2024.0123 for the methods",
            "built on python 3.11.4",
            "temperature 41.75 and 12.3456 degrees",
        ] {
            assert!(candidate_sources(text).is_empty(), "not an id: {text:?}");
        }
    }

    /// Review finding 12 and §4: the label is what reaches her, so it says what kind
    /// of thing it is and keeps the text as it was shared.
    #[test]
    fn the_label_prints_the_kind_and_the_candidate_keeps_the_shared_text() {
        let c = candidate_sources("https://github.com/ggerganov/llama.cpp");
        assert_eq!(c[0].label(), "repo github.com/ggerganov/llama.cpp");
        assert_eq!(
            c[0].as_shared, "https://github.com/ggerganov/llama.cpp",
            "P5 needs what was shared, not only the normalised name"
        );
        let c = candidate_sources("weights at github.com/Symbolia-Assur…");
        assert_eq!(
            c[0].label(),
            "org github.com/Symbolia-Assur… (cut short — a prefix to search)"
        );
        let c = candidate_sources("read arXiv:2405.01234 today");
        assert_eq!(c[0].label(), "paper 2405.01234");
        let c = candidate_sources("it is on github.com, that is all");
        assert_eq!(c[0].label(), "site github.com (mentioned, not a link)");
    }

    /// §4 (P4): the candidates are data at the turn boundary, so they survive the job file.
    #[test]
    fn a_candidate_survives_json() {
        let c = candidate_sources("https://github.com/ggerganov/llama.cpp")[0].clone();
        let back: Candidate = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        assert_eq!(
            serde_json::to_string(&SourceKind::Repo).unwrap(),
            "\"repo\""
        );
    }

    /// §4 (P2): a person's page is a kind of its own, not an organisation.
    #[test]
    fn a_profile_path_names_a_user() {
        for text in [
            "https://github.com/u/torvalds",
            "https://gitlab.com/users/gopher",
        ] {
            let c = candidate_sources(text);
            assert_eq!(c[0].kind, SourceKind::User, "{text:?} → {c:?}");
        }
    }

    /// Review 2 finding 1: no text makes the extractor panic. The host class is folded
    /// case-insensitively, so a letter outside ASCII that folds into `a-z` stands at the
    /// head of a match, and every rule then slices, trims and labels around it. These are
    /// the shapes a screenshot, an OCR line or a pasted page can hold — the assertion is
    /// only that the call returns.
    #[test]
    fn no_text_makes_the_extractor_panic() {
        for text in [
            "",
            " ",
            ".",
            "/",
            "..",
            "…",
            // Letters outside ASCII sitting against a dot or a slash.
            "read ſgithub.com/x",
            "read Ｋgithub.com/x",
            "https://gıthub.com/foo",
            "https://münchen.de/artikel",
            "read ɡithub.com/foo",
            "загрузи github.com/foo сейчас",
            "https://例子.测试/路径",
            "https://xn--e1afmkfd.xn--p1ai/тест",
            // Combining marks, joined and zero-width.
            "a͠b͏c͍.͓c͔o͕m͖/͗x",
            "github\u{200d}.com/foo",
            "github\u{feff}.com/foo",
            "x\u{0301}.co\u{0301}m/y\u{0301}",
            // Right-to-left, alone and against a host.
            "\u{200f}github.com/foo\u{200f}",
            "\u{202a}https://example.com/\u{202c}קרא\u{202c}",
            "مرحبا.com/x",
            // Emoji and pictographs against the class.
            "🔗 github.com/foo 🚀",
            "🇩🇰.com/🇩🇰",
            "https://.com/",
            "https://com./",
            // Tokens past every cap.
            &format!("https://{}com/{}", "segment.".repeat(200), "q".repeat(5000)),
            &format!("{}github.com/x", "ō".repeat(4000)),
            &format!("doi 10.{}/{}", "9".repeat(4000), "z".repeat(4000)),
            &format!("arXiv:{}", "1".repeat(4000)),
            "10../..//..",
            "10.0/0",
            "0000.0000v99999999999999999999",
            "\n\t\u{0}\u{1b}[0mhttps://a.com/x\u{0}",
        ] {
            let c = candidate_sources(text);
            assert!(c.len() <= MAX_CANDIDATES, "{text:?} → {c:?}");
            for x in &c {
                let _ = x.label();
                let _ = serde_json::to_string(x);
            }
            let _ = line_for(text);
        }
    }

    /// Review 2 finding 1: a letter that folds into the ASCII class is a lookalike, so the
    /// host it heads is not named at all — not as a guess, and not as a certain source.
    #[test]
    fn a_host_that_folds_out_of_ascii_is_not_named() {
        for text in [
            "read ſgithub.com/x",
            "read Ｋgithub.com/x",
            "https://gıthub.com/foo",
            "read ﬆhub.com/foo",
        ] {
            assert!(candidate_sources(text).is_empty(), "not a host: {text:?}");
            assert!(line_for(text).is_none(), "no line for {text:?}");
        }
        // The ordinary accents an owner's page does carry are untouched.
        assert_eq!(
            candidate_sources("Netto www.netto.dk/indkoeb")
                .first()
                .map(|c| c.host.as_deref()),
            Some(Some("netto.dk")),
            "a Danish host with a Danish word around it is still named"
        );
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
        for r in Rung::ALL {
            assert!(!r.label().is_empty());
        }
        assert_eq!(Rung::ALL.len(), 6);
    }

    /// §4 (P4's ledger): the ladder has an order and a next step.
    #[test]
    fn the_rung_ladder_is_ordered_and_steppable() {
        assert_eq!(Rung::ALL[0], Rung::ReadShare);
        assert_eq!(Rung::ALL[1], Rung::Resolve);
        let mut walked = vec![Rung::ReadShare];
        let mut current = Rung::ReadShare;
        while let Some(n) = current.next() {
            walked.push(n);
            current = n;
        }
        assert_eq!(walked, Rung::ALL.to_vec(), "the ladder is walked in order");
        assert_eq!(Rung::Verdict.next(), None, "the last rung has no next");
    }
}
