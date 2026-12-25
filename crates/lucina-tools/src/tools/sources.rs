//! `resolve_source`: from a name or a truncated link to the thing it names.
//!
//! A share that quotes a repository, an organisation, a model or a paper but
//! gives only a name or a cut-off prefix (the subject turn's
//! `github.com/Symbolia-Assur...`) has nothing to look the source up with.
//! `web_search` reads a general web index and `web_extract` needs a whole URL;
//! neither turns a *prefix* into the thing it names. This tool does: it searches
//! the repository host's public API and site, the model hub's public API and the
//! two paper registries for a name/prefix, then reads the resolved repository's
//! README, licence, latest release or a file, returning provenance for every hit.
//! A miss is a `[SOURCE_NOT_FOUND]` diagnostic whose hint names the next rung
//! (open the site with the `browser` tool), never a dead end.
//!
//! Read-only and public: no side effect, no confirmation, no token. Only what
//! the caller is *looking up* (the name or prefix) is ever sent — never a note,
//! a screenshot, or anything else the owner shared. Every outbound request goes
//! to a host on the closed [`ALLOWED_HOSTS`] list and nowhere else; a redirect
//! that would leave that list is refused. The same address checks the share
//! downloader and `web_extract` apply (`public_ip`, DNS pinned, `no_proxy`), the
//! body is capped, and one call is bounded by [`CALL_TIMEOUT`] (20 s, below the
//! agent loop's 30 s per-tool cap, so a turn can still make a few of them).
//!
//! The endpoint is named by this module's closed list, never by the caller
//! (the rule `tools/browser.rs` states): the `host` argument only *selects*
//! among the listed hosts, and any value that is not one of them is refused.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use base64::Engine as _;
use chrono::{SecondsFormat, Utc};
use reqwest::Url;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::tools::web::{html_text, public_ip};
use crate::{schema_for, Ctx, SideEffect, Tool, ToolError, ToolResult};

/// The only hosts this tool will ever contact: the repository host's public API
/// and site, the model hub's public API, and the two paper registries. This
/// single list is the closed allow-list: an initial request and every
/// hand-followed redirect must name a host from it, or the request is refused
/// before any connection is made.
pub const ALLOWED_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "huggingface.co",
    "api.crossref.org",
    "arxiv.org",
    "export.arxiv.org",
];

/// One call's hard limit: below the agent loop's `PER_TOOL_TIMEOUT` (30 s) so a
/// turn can still make three of them.
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// Bytes read from any one response before it is refused (the same cap as the
/// share downloader and `web_extract`).
const MAX_BODY: usize = 3 * 1024 * 1024;
/// Hand-followed redirects, each re-checked against [`ALLOWED_HOSTS`].
const MAX_REDIRECTS: usize = 5;
/// Candidates returned per lookup.
const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 10;
/// Characters of README/file text kept before head/tail truncation.
const BODY_CHARS: usize = 12_000;

/// The production base URLs (the [`ALLOWED_HOSTS`] entries over `https`); tests
/// override them with a local mock, exactly like `WebSearchTool { base }`.
const GITHUB_API: &str = "https://api.github.com";
const GITHUB_SITE: &str = "https://github.com";
const HF_API: &str = "https://huggingface.co";
const CROSSREF_API: &str = "https://api.crossref.org";
const ARXIV_SITE: &str = "https://arxiv.org";

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum What {
    /// A code repository (GitHub `owner/name` or its name).
    Repo,
    /// An organisation or user, by name or truncated prefix.
    Org,
    /// A user account, by name or truncated prefix.
    User,
    /// A model on the hub (Hugging Face).
    Model,
    /// A paper, by DOI (Crossref) or arXiv identifier.
    Paper,
}

impl What {
    fn as_str(self) -> &'static str {
        match self {
            What::Repo => "repo",
            What::Org => "org",
            What::User => "user",
            What::Model => "model",
            What::Paper => "paper",
        }
    }
}

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Read {
    /// The repository's README, with its licence and results sections hoisted.
    Readme,
    /// The detected licence (SPDX id and name), never a guess.
    License,
    /// One file, given by `path`.
    File,
    /// The latest release (tag, date, asset names).
    Release,
}

impl Read {
    fn as_str(self) -> &'static str {
        match self {
            Read::Readme => "readme",
            Read::License => "license",
            Read::File => "file",
            Read::Release => "release",
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct ResolveArgs {
    /// What kind of source the name or prefix is: repo, org, user, model or paper.
    what: What,
    /// The name or (possibly truncated) prefix to look up. For `read` on a repo,
    /// the `owner/name` to read. Nothing else the owner shared is sent anywhere.
    #[schemars(length(min = 1, max = 300))]
    query: String,
    /// Only for a repository `read`: which part to fetch.
    read: Option<Read>,
    /// Only for `read: "file"`: the path inside the repository.
    path: Option<String>,
    /// Restrict the lookup to one host; must be one of the closed allow-list
    /// (`api.github.com`, `github.com`, `huggingface.co`, `api.crossref.org`,
    /// `arxiv.org`). Never introduces a host the tool would not already use.
    host: Option<String>,
    /// How many candidates to return (default 5, at most 10).
    limit: Option<u8>,
}

/// A source backend with its own injectable base URLs. One trait, several
/// backends: `resolve_source` picks one by `what`, and tests point its bases at
/// a local mock (the seam §3-b asks for).
#[async_trait::async_trait]
trait Provider: Send + Sync {
    /// Resolve a name or prefix into candidates, each with provenance.
    async fn resolve(&self, what: What, query: &str, limit: usize) -> Result<Value, ToolError>;
    /// Read one artifact of a resolved repository; an error off the repo host.
    async fn read(&self, query: &str, read: Read, path: Option<&str>) -> Result<Value, ToolError>;
}

pub struct ResolveSourceTool {
    /// GitHub REST API base (`api.github.com`).
    pub github_api: String,
    /// GitHub site base, for provenance links only (never fetched).
    pub github_site: String,
    /// Hugging Face hub base (`huggingface.co`).
    pub hf_api: String,
    /// Crossref REST API base (`api.crossref.org`).
    pub crossref_api: String,
    /// arXiv base (`arxiv.org`).
    pub arxiv_site: String,
    /// Tests only: point the fetch at the tool's own loopback base URLs.
    pub allow_loopback: bool,
}

impl Default for ResolveSourceTool {
    fn default() -> Self {
        Self {
            github_api: GITHUB_API.to_owned(),
            github_site: GITHUB_SITE.to_owned(),
            hf_api: HF_API.to_owned(),
            crossref_api: CROSSREF_API.to_owned(),
            arxiv_site: ARXIV_SITE.to_owned(),
            allow_loopback: false,
        }
    }
}

impl ResolveSourceTool {
    fn provider(&self, what: What) -> Box<dyn Provider + '_> {
        match what {
            What::Repo | What::Org | What::User => Box::new(GitHub {
                api: &self.github_api,
                loopback: self.allow_loopback,
            }),
            What::Model => Box::new(HuggingFace {
                api: &self.hf_api,
                loopback: self.allow_loopback,
            }),
            What::Paper => Box::new(Paper {
                crossref: &self.crossref_api,
                arxiv: &self.arxiv_site,
                loopback: self.allow_loopback,
            }),
        }
    }
}

#[async_trait::async_trait]
impl Tool for ResolveSourceTool {
    fn name(&self) -> &'static str {
        "resolve_source"
    }

    fn description(&self) -> &'static str {
        "Looks up what a name or a truncated prefix refers to and reads it: org/user/repo on the repository host (GitHub), model on the hub (Hugging Face), or a paper by DOI (Crossref) or arXiv id. Pass `what` and the `query` (the name or the visible part of a cut-off link — a truncated link is a prefix to search, never a dead end). For a repo, `read` returns `readme` (with its licence and results hoisted), `license` (SPDX, never a guess), `release` (latest) or `file` (with `path`). Every hit carries its URL and the host it came from. Not-found is a `[SOURCE_NOT_FOUND]` that names the next step: open the site with the browser tool. Public, unauthenticated, read-only."
    }

    fn parameters(&self) -> Value {
        schema_for::<ResolveArgs>()
    }

    fn side_effect(&self) -> SideEffect {
        SideEffect::None
    }

    /// 20 s: under `PER_TOOL_TIMEOUT`, so the loop still has room for retries.
    fn time_limit(&self, _args: &Value) -> Duration {
        CALL_TIMEOUT
    }

    /// The `what`/`read` being asked for, never the query: a summary is read by
    /// more than the turn that asked for it.
    fn summarize(&self, args: &Value) -> String {
        let what = args.get("what").and_then(Value::as_str).unwrap_or("?");
        match args.get("read").and_then(Value::as_str) {
            Some(read) => format!("resolve_source {what} read {read}"),
            None => format!("resolve_source {what}"),
        }
    }

    async fn call(&self, args: Value, _ctx: &Ctx) -> ToolResult {
        let a: ResolveArgs = super::args_for("resolve_source", args)?;
        let query = a.query.trim();
        if query.is_empty() {
            return Err(ToolError::diag("INVALID_ARG_VALUE", "query is empty")
                .with_expected(
                    "a non-empty `query`: a name or the visible part of a truncated link",
                )
                .with_hint("Call resolve_source again with the name or prefix to look up."));
        }
        // The caller may narrow to one host but never reach a new one: reject
        // anything off the closed list before any lookup.
        if let Some(host) = a.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
            if !host_allowed(host, self.allow_loopback) {
                return Err(disallowed_host(host));
            }
        }
        let limit = a
            .limit
            .map(u8::into)
            .unwrap_or(DEFAULT_LIMIT)
            .clamp(1, MAX_LIMIT);
        let provider = self.provider(a.what);
        tokio::time::timeout(CALL_TIMEOUT, async {
            match a.read {
                Some(read) => provider.read(query, read, a.path.as_deref()).await,
                None => {
                    let mut v = provider.resolve(a.what, query, limit).await?;
                    v["what"] = json!(a.what.as_str());
                    Ok(v)
                }
            }
        })
        .await
        .map_err(|_| {
            ToolError::diag("SOURCE_TIMEOUT", "the source lookup did not finish within 20 s")
                .with_hint("The public host is slow or unreachable right now: resolve it with the browser tool instead of retrying here.")
        })?
    }
}

// ---------------------------------------------------------------------------
// The fetch: closed host list + the existing downloader's address discipline.
// ---------------------------------------------------------------------------

/// A response kept for the caller to map: 404 and friends are returned, not
/// raised, so a missing licence can become `[SOURCE_NO_LICENSE]` while a missing
/// search result becomes `[SOURCE_NOT_FOUND]`.
#[derive(Debug)]
struct Resp {
    status: u16,
    body: Vec<u8>,
}

/// True for a host on the closed list, or (tests only) the tool's own loopback
/// base URLs. Everything else — including a redirect target — is refused.
fn host_allowed(host: &str, allow_loopback: bool) -> bool {
    if ALLOWED_HOSTS.iter().any(|h| h.eq_ignore_ascii_case(host)) {
        return true;
    }
    allow_loopback
        && host
            .parse::<IpAddr>()
            .map_or(host.eq_ignore_ascii_case("localhost"), |ip| {
                ip.is_loopback()
            })
}

fn disallowed_host(host: &str) -> ToolError {
    ToolError::diag(
        "INVALID_ARG_VALUE",
        format!("host `{host}` is not a source this tool can reach"),
    )
    .with_context(json!({"tool": "resolve_source", "allowed": ALLOWED_HOSTS}))
    .with_expected(format!("one of: {}", ALLOWED_HOSTS.join(", ")))
    .with_hint("Omit `host` (the tool picks the right one for `what`) or name a host from `expected`; resolve_source only reaches public source APIs.")
}

/// GET one URL from the closed list only: http/https without userinfo, host on
/// [`ALLOWED_HOSTS`], every resolved address public, DNS pinned, `no_proxy`,
/// redirects followed by hand and re-checked, [`MAX_BODY`] cap. `allow_loopback`
/// admits the tool's own test base URLs and nothing else off the list.
async fn fetch(url: &str, allow_loopback: bool) -> Result<Resp, ToolError> {
    tokio::time::timeout(CALL_TIMEOUT, fetch_inner(url, allow_loopback))
        .await
        .map_err(|_| ToolError::diag("SOURCE_TIMEOUT", "the source host did not answer in 20 s"))?
}

fn refused(why: &str) -> ToolError {
    ToolError::diag("SOURCE_REFUSED", why.to_owned())
        .with_context(json!({"tool": "resolve_source", "allowed": ALLOWED_HOSTS}))
}

async fn fetch_inner(url: &str, allow_loopback: bool) -> Result<Resp, ToolError> {
    let mut url = Url::parse(url)
        .map_err(|e| ToolError::diag("INVALID_ARG_VALUE", format!("invalid URL: {e}")))?;
    for redirects in 0..=MAX_REDIRECTS {
        if !["http", "https"].contains(&url.scheme())
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(refused(
                "only public http/https source APIs without userinfo",
            ));
        }
        let host = url
            .host_str()
            .ok_or_else(|| refused("URL has no host"))?
            .trim_matches(['[', ']'])
            .to_owned();
        // The closed list, checked on every hop so a redirect cannot escape it.
        if !host_allowed(&host, allow_loopback) {
            return Err(refused(&format!(
                "a request would leave the allowed source hosts (`{host}` is not one of them)"
            )));
        }
        let port = url
            .port_or_known_default()
            .ok_or_else(|| refused("URL has no port"))?;
        let addresses: Vec<SocketAddr> = match host.parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, port)],
            Err(_) => tokio::net::lookup_host((host.as_str(), port))
                .await
                .map_err(|e| {
                    ToolError::diag("UPSTREAM_UNAVAILABLE", format!("host lookup failed: {e}"))
                })?
                .collect(),
        };
        if addresses.is_empty() {
            return Err(refused("host has no addresses"));
        }
        for address in &addresses {
            let allowed = public_ip(address.ip()) || (allow_loopback && address.ip().is_loopback());
            if !allowed {
                return Err(refused(
                    "the source host resolves to a private or special-use address",
                ));
            }
        }
        // Pin the checked answer and disable environment proxies, so resolution
        // cannot change between validation and connection. Follow no redirect:
        // the loop above does, re-checking the host list each hop.
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&host, &addresses)
            .timeout(CALL_TIMEOUT)
            .user_agent(concat!(
                "lucina-rs/",
                env!("CARGO_PKG_VERSION"),
                " (resolve_source)"
            ))
            .build()
            .map_err(|e| ToolError::diag("UPSTREAM_UNAVAILABLE", format!("client: {e}")))?;
        let mut response = http.get(url.clone()).send().await.map_err(|e| {
            ToolError::diag(
                "UPSTREAM_UNAVAILABLE",
                format!("the source host could not be reached: {}", e.without_url()),
            )
        })?;
        let status = response.status().as_u16();
        if response.status().is_redirection() {
            if redirects == MAX_REDIRECTS {
                return Err(ToolError::diag(
                    "UPSTREAM_UNAVAILABLE",
                    "too many redirects",
                ));
            }
            let target = response
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or_else(|| {
                    ToolError::diag("UPSTREAM_UNAVAILABLE", "redirect missing location")
                })?
                .to_str()
                .map_err(|_| ToolError::diag("UPSTREAM_UNAVAILABLE", "bad redirect location"))?;
            url = url
                .join(target)
                .map_err(|_| ToolError::diag("UPSTREAM_UNAVAILABLE", "bad redirect location"))?;
            continue;
        }
        if status == 403 || status == 429 {
            return Err(rate_limited(status));
        }
        if status >= 500 {
            return Err(ToolError::diag(
                "UPSTREAM_UNAVAILABLE",
                format!("the source host is unavailable (HTTP {status})"),
            ));
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| {
            ToolError::diag(
                "UPSTREAM_UNAVAILABLE",
                format!("reading the response failed: {}", e.without_url()),
            )
        })? {
            if data.len() + chunk.len() > MAX_BODY {
                return Err(ToolError::diag(
                    "UPSTREAM_UNAVAILABLE",
                    "the source response exceeds the 3 MB cap",
                ));
            }
            data.extend_from_slice(&chunk);
        }
        return Ok(Resp { status, body: data });
    }
    Err(ToolError::diag(
        "UPSTREAM_UNAVAILABLE",
        "too many redirects",
    ))
}

fn rate_limited(status: u16) -> ToolError {
    ToolError::diag(
        "SOURCE_RATE_LIMIT",
        format!("the source host rate-limited this lookup (HTTP {status})"),
    )
    .with_context(json!({"tool": "resolve_source"}))
    .with_expected("the public API's unauthenticated rate limit, not yet exhausted")
    .with_hint("Do not retry now (a second call hits the same limit): tell the owner the public API is rate-limited and resolve the source with the browser tool, which uses the rendered page.")
}

/// GET and parse a JSON body, refusing a non-JSON answer; a 4xx (a 403/429 was
/// already returned as `[SOURCE_RATE_LIMIT]` by `fetch`) is reported as its
/// status with a null body, left for the caller to name.
async fn get_json(url: &str, allow_loopback: bool) -> Result<(u16, Value), ToolError> {
    let resp = fetch(url, allow_loopback).await?;
    if resp.status >= 400 {
        return Ok((resp.status, Value::Null));
    }
    let v = serde_json::from_slice(&resp.body).map_err(|e| {
        ToolError::diag(
            "UPSTREAM_UNAVAILABLE",
            format!("the source host returned something that is not JSON: {e}"),
        )
    })?;
    Ok((resp.status, v))
}

/// GET a text/HTML body (arXiv abstract pages).
async fn get_text(url: &str, allow_loopback: bool) -> Result<(u16, String), ToolError> {
    let resp = fetch(url, allow_loopback).await?;
    if resp.status >= 400 {
        return Ok((resp.status, String::new()));
    }
    Ok((
        resp.status,
        String::from_utf8_lossy(&resp.body).into_owned(),
    ))
}

/// `[SOURCE_NOT_FOUND]`: the miss is not a dead end, the hint names the rung.
fn not_found(what: &str, query: &str) -> ToolError {
    ToolError::diag(
        "SOURCE_NOT_FOUND",
        format!("no {what} found for `{query}` on the public source hosts"),
    )
    .with_context(json!({"tool": "resolve_source", "what": what}))
    .with_expected(format!(
        "a {what} whose name or handle begins with the prefix `{query}`"
    ))
    .with_hint("A truncated link is a prefix, not a dead end: try the other `what` (org vs repo vs model), or open the site with the browser tool and search there, then web_extract the page.")
}

/// Build `{base}{path}` and percent-encode the query pairs (never a raw concat).
fn build_url(base: &str, path: &str, query: &[(&str, String)]) -> String {
    let Ok(mut url) = Url::parse(&format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )) else {
        return String::new();
    };
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in query {
            pairs.append_pair(*k, v.as_str());
        }
    }
    url.to_string()
}

fn fetched_at() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// A repository `owner/name`: only the characters GitHub itself uses, and exactly
/// one separating slash — anything else (traversal, a query, a new host) is
/// refused so a returned field can never steer the next request.
fn split_repo(query: &str) -> Result<(String, String), ToolError> {
    let (owner, repo) = query
        .split_once('/')
        .ok_or_else(|| invalid_query("a repository read needs `owner/name`"))?;
    if !safe_label(owner) || !safe_label(repo) {
        return Err(invalid_query(
            "`owner/name` may use only letters, digits, `.`, `_`, `-`",
        ));
    }
    Ok((owner.to_owned(), repo.to_owned()))
}

fn safe_label(s: &str) -> bool {
    !s.is_empty()
        && !s.contains("..")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// A Hugging Face model id (`name` or `namespace/name`).
fn safe_model_id(query: &str) -> bool {
    query.split('/').count() <= 2 && query.split('/').all(safe_label)
}

/// A file path inside a repository: safe characters, no traversal.
fn safe_path(path: &str) -> Result<String, ToolError> {
    let ok = !path.starts_with('/')
        && !path.ends_with('/')
        && path.split('/').all(|seg| {
            !seg.is_empty()
                && seg != ".."
                && seg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        });
    if !ok {
        return Err(invalid_query(
            "`path` is a file inside the repo, using letters, digits, `.`, `_`, `-`, `/`",
        ));
    }
    Ok(path.to_owned())
}

fn invalid_query(why: &str) -> ToolError {
    ToolError::diag(
        "INVALID_ARG_VALUE",
        format!("invalid `query`/`path`: {why}"),
    )
    .with_context(json!({"tool": "resolve_source"}))
    .with_expected(why.to_owned())
    .with_hint(
        "Pass resolve_source a plain name or owner/id it can look up on the public source hosts.",
    )
}

/// Decode a GitHub `content` field: base64, possibly wrapped with newlines.
fn decode_b64(content: &str) -> Option<String> {
    let packed: String = content.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&packed)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Split a README into `(heading, body-under-it)` blocks at `#` headings.
fn sections(body: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            let title = trimmed.trim_start_matches('#').trim().to_owned();
            out.push((title, String::new()));
        } else if let Some((_, text)) = out.last_mut() {
            text.push_str(line);
            text.push('\n');
        }
    }
    out
}

fn heading_matches(title: &str, needles: &[&str]) -> bool {
    let t = title.to_ascii_lowercase();
    needles.iter().any(|n| t.contains(n))
}

/// A short single-line excerpt of the first source line naming hardware.
fn hardware_line(body: &str) -> Option<String> {
    const NEEDLES: &[&str] = &[
        "gib", " mib", " vram", " a100", " h100", " 4090", " 3090", " rtx", " gb/s", " nvidia",
        " memory",
    ];
    for line in body.lines() {
        let l = line.to_ascii_lowercase();
        if NEEDLES.iter().any(|n| l.contains(n)) {
            let clean: String = line.trim().chars().take(200).collect();
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

/// Head+tail truncation of a body: first 80% and last 20% of `limit` chars.
fn head_tail(body: &str, limit: usize) -> (String, bool) {
    let chars = body.chars().count();
    if chars <= limit {
        return (body.to_owned(), false);
    }
    let head_n = limit * 80 / 100;
    let tail_n = limit - head_n;
    let head: String = body.chars().take(head_n).collect();
    let tail: String = body.chars().skip(chars - tail_n).collect();
    (
        format!(
            "{head}\n\n[… {} characters omitted …]\n\n{tail}",
            chars - limit
        ),
        true,
    )
}

/// The README view (§3-c): even when the body is too long, keep the licence and
/// the results section and report `truncated: true`.
fn readme_view(body: &str) -> Value {
    let secs = sections(body);
    let clip = |c: &str| -> String { c.trim().chars().take(2000).collect() };
    let licence = secs
        .iter()
        .find(|(t, _)| heading_matches(t, &["licen"]))
        .map(|(t, c)| json!({"heading": t, "text": clip(c)}));
    let results = secs
        .iter()
        .find(|(t, _)| {
            heading_matches(
                t,
                &[
                    "result",
                    "benchmark",
                    "hardware",
                    "memory",
                    "speed",
                    "throughput",
                ],
            )
        })
        .map(|(t, c)| json!({"heading": t, "text": clip(c)}));
    let (text, truncated) = head_tail(body.trim(), BODY_CHARS);
    json!({
        "text": text,
        "chars": body.chars().count(),
        "truncated": truncated,
        "licence": licence,
        "results": results,
        "hardware": hardware_line(body),
        "sections": secs.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>(),
    })
}

// ---------------------------------------------------------------------------
// Backends.
// ---------------------------------------------------------------------------

struct GitHub<'a> {
    api: &'a str,
    loopback: bool,
}

#[async_trait::async_trait]
impl Provider for GitHub<'_> {
    async fn resolve(&self, what: What, query: &str, limit: usize) -> Result<Value, ToolError> {
        let per = limit.to_string();
        match what {
            What::Repo => {
                let url = build_url(
                    self.api,
                    "/search/repositories",
                    &[("q", query.to_owned()), ("per_page", per)],
                );
                let (_, v) = get_json(&url, self.loopback).await?;
                let hits: Vec<Value> = v["items"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(repo_hit)
                    .take(limit)
                    .collect();
                if hits.is_empty() {
                    return Err(not_found("repository", query));
                }
                Ok(json!({"source": "github", "hits": hits}))
            }
            What::Org | What::User => {
                let url = build_url(
                    self.api,
                    "/search/users",
                    &[("q", query.to_owned()), ("per_page", per)],
                );
                let (_, v) = get_json(&url, self.loopback).await?;
                let items = v["items"].as_array().cloned().unwrap_or_default();
                let mut hits: Vec<Value> = items
                    .iter()
                    .filter_map(|it| {
                        let login = it["login"].as_str()?;
                        Some(json!({
                            "kind": if it["type"].as_str() == Some("Organization") { "org" } else { "user" },
                            "login": login,
                            "url": it["html_url"],
                            "source_host": host_of(self.api),
                            "fetched_at": fetched_at(),
                        }))
                    })
                    .take(limit)
                    .collect();
                if hits.is_empty() {
                    return Err(not_found(what.as_str(), query));
                }
                // Enrich the top match with its newest repository (§3-b); a
                // failure there is best-effort and never loses the match.
                if let (Some(top), Some(first)) = (items.first(), hits.first_mut()) {
                    let login = top["login"].as_str().unwrap_or_default();
                    let is_org = top["type"].as_str() == Some("Organization");
                    if let Some(repo) = self.newest_repo(login, is_org).await {
                        first["newest_repo"] = repo;
                    }
                }
                Ok(json!({"source": "github", "hits": hits}))
            }
            What::Model | What::Paper => Err(invalid_query(
                "`what` model/paper resolve on the hub and the paper registries, not the repository host",
            )),
        }
    }

    async fn read(&self, query: &str, read: Read, path: Option<&str>) -> Result<Value, ToolError> {
        let (owner, repo) = split_repo(query)?;
        let base = format!(
            "{}/repos/{}/{}",
            self.api.trim_end_matches('/'),
            owner,
            repo
        );
        let now = fetched_at();
        let source_host = host_of(self.api);
        match read {
            Read::Readme => {
                let (status, v) = get_json(&format!("{base}/readme"), self.loopback).await?;
                if status != 200 {
                    return Err(read_missing(read, query));
                }
                let content = v["content"]
                    .as_str()
                    .and_then(decode_b64)
                    .unwrap_or_default();
                Ok(json!({
                    "source": "github",
                    "read": "readme",
                    "repo": format!("{owner}/{repo}"),
                    "path": v["path"],
                    "url": v["html_url"],
                    "source_host": source_host,
                    "fetched_at": now,
                    "readme": readme_view(&content),
                }))
            }
            Read::License => {
                let (status, v) = get_json(&format!("{base}/license"), self.loopback).await?;
                if status != 200 {
                    return Err(ToolError::diag(
                        "SOURCE_NO_LICENSE",
                        format!("the repository {owner}/{repo} publishes no licence file"),
                    )
                    .with_context(json!({"tool": "resolve_source", "repo": format!("{owner}/{repo}")}))
                    .with_expected("a LICENSE file (GitHub reports one at /repos/{owner}/{repo}/license)")
                    .with_hint("Say there is no declared licence — never guess one. Check the README's licence section and the repository page with the browser tool before you answer on terms."));
                }
                let lic = &v["license"];
                Ok(json!({
                    "source": "github",
                    "read": "license",
                    "repo": format!("{owner}/{repo}"),
                    "spdx_id": lic["spdx_id"],
                    "name": lic["name"],
                    "path": v["path"],
                    "url": v["url"],
                    "source_host": source_host,
                    "fetched_at": now,
                }))
            }
            Read::Release => {
                let (status, v) =
                    get_json(&format!("{base}/releases/latest"), self.loopback).await?;
                if status != 200 {
                    return Err(read_missing(read, query));
                }
                let assets = v["assets"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x["name"].as_str().map(str::to_owned))
                            .take(20)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                Ok(json!({
                    "source": "github",
                    "read": "release",
                    "repo": format!("{owner}/{repo}"),
                    "tag": v["tag_name"],
                    "name": v["name"],
                    "published_at": v["published_at"],
                    "assets": assets,
                    "notes": v["body"].as_str().map(|b| b.chars().take(1500).collect::<String>()),
                    "url": v["html_url"],
                    "source_host": source_host,
                    "fetched_at": now,
                }))
            }
            Read::File => {
                let path = path.ok_or_else(|| {
                    invalid_query(
                        "`read: \"file\"` also needs `path`: the file inside the repository",
                    )
                })?;
                let path = safe_path(path)?;
                let (status, v) =
                    get_json(&format!("{base}/contents/{path}"), self.loopback).await?;
                if status != 200 || v["content"].as_str().is_none() {
                    return Err(read_missing(read, query));
                }
                let text = decode_b64(v["content"].as_str().unwrap_or("")).unwrap_or_default();
                let (body, truncated) = head_tail(&text, BODY_CHARS);
                Ok(json!({
                    "source": "github",
                    "read": "file",
                    "repo": format!("{owner}/{repo}"),
                    "path": v["path"],
                    "size": v["size"],
                    "download_url": v["download_url"],
                    "text": body,
                    "truncated": truncated,
                    "source_host": source_host,
                    "fetched_at": now,
                }))
            }
        }
    }
}

impl GitHub<'_> {
    /// The newest repository of an org/user (GitHub sorts created-descending).
    async fn newest_repo(&self, login: &str, is_org: bool) -> Option<Value> {
        if !safe_label(login) {
            return None;
        }
        let seg = if is_org { "orgs" } else { "users" };
        let url = build_url(
            self.api,
            &format!("/{seg}/{login}/repos"),
            &[("sort", "created".to_owned()), ("per_page", "1".to_owned())],
        );
        let (_, v) = get_json(&url, self.loopback).await.ok()?;
        let r0 = v.as_array()?.first()?;
        let full = r0["full_name"].as_str().filter(|s| split_repo(s).is_ok())?;
        Some(json!({
            "full_name": full,
            "url": r0["html_url"],
            "description": r0["description"],
            "stars": r0["stargazers_count"],
            "created_at": r0["created_at"],
            "pushed_at": r0["pushed_at"],
            "license": r0["license"]["spdx_id"],
            "read": ["readme", "license", "release", "file"],
        }))
    }
}

fn repo_hit(it: &Value) -> Option<Value> {
    Some(json!({
        "kind": "repo",
        "name": it["full_name"].as_str()?,
        "url": it["html_url"],
        "description": it["description"],
        "stars": it["stargazers_count"],
        "language": it["language"],
        "license": it["license"]["spdx_id"],
        "pushed_at": it["pushed_at"],
        "read": ["readme", "license", "release", "file"],
        "source_host": "api.github.com",
        "fetched_at": fetched_at(),
    }))
}

fn read_missing(read: Read, query: &str) -> ToolError {
    ToolError::diag(
        "SOURCE_NOT_FOUND",
        format!(
            "the repository {query} has no {} to read",
            read.as_str()
        ),
    )
    .with_context(json!({"tool": "resolve_source", "read": read.as_str()}))
    .with_expected(format!("a `{}` on `{query}`", read.as_str()))
    .with_hint("Check the repository page with the browser tool; do not claim a file the source host does not return.")
}

struct HuggingFace<'a> {
    api: &'a str,
    loopback: bool,
}

#[async_trait::async_trait]
impl Provider for HuggingFace<'_> {
    async fn resolve(&self, _what: What, query: &str, limit: usize) -> Result<Value, ToolError> {
        let url = build_url(
            self.api,
            "/api/models",
            &[("search", query.to_owned()), ("limit", limit.to_string())],
        );
        let (status, v) = get_json(&url, self.loopback).await?;
        if status >= 400 {
            return Err(not_found("model", query));
        }
        let ids: Vec<String> = v
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|m| {
                m["id"]
                    .as_str()
                    .or_else(|| m["modelId"].as_str())
                    .map(str::to_owned)
            })
            .take(limit)
            .collect();
        if ids.is_empty() {
            return Err(not_found("model", query));
        }
        let mut hits = Vec::new();
        for id in ids {
            hits.push(self.detail(&id).await.unwrap_or_else(|| json!({"id": id})));
        }
        Ok(json!({"source": "huggingface", "hits": hits}))
    }

    async fn read(
        &self,
        _query: &str,
        _read: Read,
        _path: Option<&str>,
    ) -> Result<Value, ToolError> {
        // The hub search already returns licence and files with GGUF detection;
        // `read` (README, licence file, release) is a repository verb.
        Err(invalid_query(
            "`read` is only for a repository; a model resolves with what: \"model\"",
        ))
    }
}

impl HuggingFace<'_> {
    /// `GET /api/models/{id}?blobs=true`: licence + file list + whether a GGUF
    /// exists (the fact that decides llama.cpp feasibility).
    async fn detail(&self, id: &str) -> Option<Value> {
        if !safe_model_id(id) {
            return None;
        }
        let url = build_url(
            self.api,
            &format!("/api/models/{id}"),
            &[("blobs", "true".to_owned())],
        );
        let (status, v) = get_json(&url, self.loopback).await.ok()?;
        if status != 200 {
            return None;
        }
        let files: Vec<String> = v["siblings"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| s["rfilename"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let has_gguf = files
            .iter()
            .any(|f| f.to_ascii_lowercase().ends_with(".gguf"))
            || v["tags"]
                .as_array()
                .is_some_and(|t| t.iter().any(|x| x.as_str() == Some("gguf")));
        Some(json!({
            "kind": "model",
            "id": v["id"].as_str().unwrap_or(id),
            "url": format!("https://huggingface.co/{id}"),
            "license": v["cardData"]["license"],
            "tags": v["tags"],
            "downloads": v["downloads"],
            "likes": v["likes"],
            "files": files,
            "has_gguf": has_gguf,
            "source_host": host_of(self.api),
            "fetched_at": fetched_at(),
        }))
    }
}

struct Paper<'a> {
    crossref: &'a str,
    arxiv: &'a str,
    loopback: bool,
}

#[async_trait::async_trait]
impl Provider for Paper<'_> {
    async fn resolve(&self, _what: What, query: &str, _limit: usize) -> Result<Value, ToolError> {
        if let Some(doi) = query
            .strip_prefix("doi:")
            .or_else(|| is_doi(query).then_some(query))
        {
            return self.crossref(doi.trim()).await;
        }
        let id = query.strip_prefix("arxiv:").unwrap_or(query).trim();
        if is_arxiv_id(id) {
            return self.arxiv(id).await;
        }
        Err(ToolError::diag(
            "INVALID_ARG_VALUE",
            format!("`{query}` is neither a DOI nor an arXiv id"),
        )
        .with_context(json!({"tool": "resolve_source", "what": "paper"}))
        .with_expected("a DOI like 10.5061/... or an arXiv id like 2310.12345")
        .with_hint("resolve_source reads a paper by its DOI (Crossref) or arXiv id; for a free-text paper search use web_search, then read the found link."))
    }

    async fn read(
        &self,
        _query: &str,
        _read: Read,
        _path: Option<&str>,
    ) -> Result<Value, ToolError> {
        Err(invalid_query(
            "`read` is only for a repository; a paper resolves with what: \"paper\"",
        ))
    }
}

impl Paper<'_> {
    async fn crossref(&self, doi: &str) -> Result<Value, ToolError> {
        if !safe_doi(doi) {
            return Err(invalid_query("a DOI like 10.5061/suffix"));
        }
        let url = format!("{}/works/{doi}", self.crossref.trim_end_matches('/'));
        let (status, v) = get_json(&url, self.loopback).await?;
        if status != 200 {
            return Err(not_found("paper", doi));
        }
        let m = &v["message"];
        if m.is_null() {
            return Err(not_found("paper", doi));
        }
        Ok(json!({
            "source": "crossref",
            "kind": "paper",
            "doi": m["DOI"],
            "title": m["title"].as_array().and_then(|a| a.first()),
            "authors": m["author"].as_array().map(|a| a.iter().filter_map(|x| {
                let g = x["given"].as_str().unwrap_or("");
                let f = x["family"].as_str().unwrap_or("");
                let n = format!("{g} {f}").trim().to_owned();
                (!n.is_empty()).then_some(n)
            }).collect::<Vec<_>>()),
            "publisher": m["publisher"],
            "licence": m["license"].as_array().map(|a| a.iter().filter_map(|x| x["URL"].as_str().or_else(|| x["name"].as_str()).map(str::to_owned)).collect::<Vec<_>>()),
            "published": m["published"]["date-parts"],
            "url": m["URL"],
            "source_host": host_of(self.crossref),
            "fetched_at": fetched_at(),
        }))
    }

    async fn arxiv(&self, id: &str) -> Result<Value, ToolError> {
        let url = format!("{}/abs/{}", self.arxiv.trim_end_matches('/'), id);
        let (status, html) = get_text(&url, self.loopback).await?;
        if status != 200 || html.is_empty() {
            return Err(not_found("paper", id));
        }
        let (title, body) = html_text(&html);
        let abstract_text =
            extract_between(&body, "Abstract:", &["Comments:", "Subjects:", "Cite"]);
        Ok(json!({
            "source": "arxiv",
            "kind": "paper",
            "id": id,
            "url": url,
            "title": title.trim().to_owned(),
            "abstract": abstract_text.map(|s| s.chars().take(4000).collect::<String>()),
            "source_host": host_of(self.arxiv),
            "fetched_at": fetched_at(),
        }))
    }
}

/// Cut `hay` from after `from` to the first of `stops`.
fn extract_between(hay: &str, from: &str, stops: &[&str]) -> Option<String> {
    let start = hay.find(from)? + from.len();
    let rest = &hay[start..];
    let end = stops
        .iter()
        .filter_map(|s| rest.find(s))
        .min()
        .unwrap_or(rest.len());
    Some(rest[..end].trim().to_owned())
}

fn is_doi(q: &str) -> bool {
    let Some(rest) = q.strip_prefix("10.") else {
        return false;
    };
    let Some((reg, suffix)) = rest.split_once('/') else {
        return false;
    };
    !reg.is_empty()
        && reg.len() <= 9
        && reg.chars().all(|c| c.is_ascii_digit())
        && !suffix.is_empty()
}

/// A DOI safe to place straight in a path segment: the `10.registrant/suffix`
/// shape, nothing that could traverse or steer the request.
fn safe_doi(doi: &str) -> bool {
    is_doi(doi)
        && !doi.contains("..")
        && doi
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '-' | '_' | ';'))
}

fn is_arxiv_id(q: &str) -> bool {
    let core = strip_arxiv_version(q);
    let bytes = core.as_bytes();
    // New style: NNNN.NNNN(N). The fixed slicing is safe only for ASCII.
    if bytes.len() >= 9 && bytes.len() <= 10 && bytes[4] == b'.' && core.is_ascii() {
        return core[..4].bytes().all(|c| c.is_ascii_digit())
            && core[5..].bytes().all(|c| c.is_ascii_digit());
    }
    // Old style: category/NNNNNNN.
    if let Some((cat, num)) = core.split_once('/') {
        return num.len() == 7
            && num.bytes().all(|c| c.is_ascii_digit())
            && !cat.is_empty()
            && cat
                .bytes()
                .all(|c| c.is_ascii_alphabetic() || c == b'-' || c == b'.');
    }
    false
}

fn strip_arxiv_version(q: &str) -> &str {
    if let Some(pos) = q.rfind('v') {
        let tail = &q[pos + 1..];
        if pos > 0 && !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return &q[..pos];
        }
    }
    q
}

/// The host a base URL points at, for provenance.
fn host_of(base: &str) -> String {
    Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| base.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolEnv;
    use std::sync::Arc;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn ctx() -> Ctx {
        let dir = tempfile::tempdir().unwrap();
        Ctx::new(
            Arc::new(ToolEnv::new(dir.path(), chrono_tz::Europe::Copenhagen)),
            "web",
            "test",
        )
    }

    /// A tool pointed at loopback mock servers (never the live APIs).
    fn tool(base: &str) -> ResolveSourceTool {
        ResolveSourceTool {
            github_api: base.to_owned(),
            github_site: base.to_owned(),
            hf_api: base.to_owned(),
            crossref_api: base.to_owned(),
            arxiv_site: base.to_owned(),
            allow_loopback: true,
        }
    }

    #[test]
    fn closed_host_list_is_the_only_gate() {
        for h in [
            "api.github.com",
            "github.com",
            "huggingface.co",
            "api.crossref.org",
            "arxiv.org",
        ] {
            assert!(host_allowed(h, false), "{h} must be allowed");
        }
        for h in [
            "169.254.169.254",
            "localhost",
            "127.0.0.1",
            "metadata.google.internal",
            "evil.example",
            "10.0.0.5",
        ] {
            assert!(!host_allowed(h, false), "{h} must be refused");
        }
        // Tests may reach their own loopback base, and nothing else off the list.
        assert!(host_allowed("127.0.0.1", true));
        assert!(!host_allowed("169.254.169.254", true));
        assert!(!host_allowed("evil.example", true));
    }

    #[tokio::test]
    async fn truncated_prefix_returns_the_org() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/users"))
            .and(query_param("q", "Symbolia-Assur"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [
                    {"login": "Symbolia-Assure", "type": "Organization", "html_url": "https://github.com/Symbolia-Assure"}
                ]
            })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/orgs/Symbolia-Assure/repos"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"full_name": "Symbolia-Assure/kv-oop", "html_url": "https://github.com/Symbolia-Assure/kv-oop", "stargazers_count": 3, "created_at": "2026-12-23T00:00:00Z", "pushed_at": "2026-12-24T00:00:00Z", "license": {"spdx_id": "MIT-NC"}}
            ])))
            .mount(&srv)
            .await;
        let out = tool(&srv.uri())
            .call(json!({"what": "org", "query": "Symbolia-Assur"}), &ctx())
            .await
            .unwrap();
        let hit = &out["hits"][0];
        assert_eq!(hit["login"], "Symbolia-Assure");
        assert_eq!(hit["kind"], "org");
        assert_eq!(hit["url"], "https://github.com/Symbolia-Assure");
        // Provenance per hit: the host and the time it was fetched.
        assert_eq!(hit["source_host"], "127.0.0.1");
        assert!(hit["fetched_at"].is_string());
        // And the newest repo §3-b resolves for an org.
        assert_eq!(hit["newest_repo"]["full_name"], "Symbolia-Assure/kv-oop");
        assert_eq!(hit["newest_repo"]["license"], "MIT-NC");
    }

    #[tokio::test]
    async fn repo_search_returns_provenance_hits() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/repositories"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [
                    {"full_name": "acme/thing", "html_url": "https://github.com/acme/thing", "description": "d", "stargazers_count": 7, "language": "Rust", "license": {"spdx_id": "MIT"}, "pushed_at": "2026-12-24T00:00:00Z"}
                ]
            })))
            .mount(&srv)
            .await;
        let out = tool(&srv.uri())
            .call(json!({"what": "repo", "query": "acme/thing"}), &ctx())
            .await
            .unwrap();
        let hit = &out["hits"][0];
        assert_eq!(hit["name"], "acme/thing");
        assert_eq!(hit["stars"], 7);
        assert_eq!(hit["license"], "MIT");
        assert_eq!(hit["read"][0], "readme");
    }

    #[tokio::test]
    async fn a_miss_names_the_next_rung() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/users"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(&srv)
            .await;
        let e = tool(&srv.uri())
            .call(json!({"what": "org", "query": "zzzz-nope"}), &ctx())
            .await
            .unwrap_err();
        assert_eq!(e.code(), "SOURCE_NOT_FOUND");
        assert!(e.0.contains("expected:"), "{e}");
        assert!(e.hint().unwrap().contains("browser"), "{e}");
    }

    #[tokio::test]
    async fn a_403_is_rate_limited_once_and_never_retried() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/repositories"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&srv)
            .await;
        let e = tool(&srv.uri())
            .call(json!({"what": "repo", "query": "x"}), &ctx())
            .await
            .unwrap_err();
        assert_eq!(e.code(), "SOURCE_RATE_LIMIT");
        assert!(e.0.contains("hint:"), "{e}");
        // "does not retry past one attempt": exactly one request hit the host.
        assert_eq!(srv.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn private_hosts_are_refused_before_connecting() {
        // Every one of these is refused by the host list / address checks before
        // any connection, so none reaches a private or special-use target.
        for url in [
            "http://127.0.0.1:8080/search/users",
            "http://10.0.0.1/search/users",
            "http://169.254.169.254/latest/meta-data",
            "http://localhost:80/x",
            "https://[::1]/x",
            "http://user:pass@api.github.com/repos/o/r",
            "ftp://api.github.com/x",
        ] {
            let e = fetch(url, false).await.unwrap_err();
            assert_eq!(e.code(), "SOURCE_REFUSED", "{url} -> {e}");
        }
    }

    #[tokio::test]
    async fn a_redirect_off_the_list_is_refused() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/redirect-meta"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "http://169.254.169.254/latest/meta-data/"),
            )
            .mount(&srv)
            .await;
        let e = fetch(&format!("{}/redirect-meta", srv.uri()), true)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "SOURCE_REFUSED");
        assert!(e.0.contains("leave the allowed source hosts"), "{e}");
    }

    #[tokio::test]
    async fn a_redirect_to_an_allowed_host_is_followed() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/hop"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/landed", srv.uri())),
            )
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/landed"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(&srv)
            .await;
        let resp = fetch(&format!("{}/hop", srv.uri()), true).await.unwrap();
        assert_eq!(resp.status, 200);
        let v: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["items"], json!([]));
    }

    #[tokio::test]
    async fn readme_hoists_licence_and_results_and_reports_truncation() {
        let srv = MockServer::start().await;
        let body = format!(
            "# Tool\n\nintro\n\n{}\n\n## License\n\nMIT-NC only.\n\n## Results\n\nKV-cache is O(1) at 27 MB on a 35B model. Hardware: one A100 (80 GiB).\n",
            "filler ".repeat(20_000)
        );
        let b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, body.as_bytes());
        Mock::given(method("GET"))
            .and(path("/repos/o/r/readme"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": "README.md", "path": "README.md", "encoding": "base64", "content": b64
            })))
            .mount(&srv)
            .await;
        let out = tool(&srv.uri())
            .call(
                json!({"what": "repo", "query": "o/r", "read": "readme"}),
                &ctx(),
            )
            .await
            .unwrap();
        let r = &out["readme"];
        assert_eq!(r["truncated"], true);
        assert_eq!(r["licence"]["heading"], "License");
        assert!(r["licence"]["text"].as_str().unwrap().contains("MIT-NC"));
        assert_eq!(r["results"]["heading"], "Results");
        assert!(r["results"]["text"].as_str().unwrap().contains("27 MB"));
        assert!(r["hardware"].as_str().unwrap().contains("GiB"));
    }

    #[tokio::test]
    async fn missing_license_is_never_a_guess() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repos/o/r/license"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})))
            .mount(&srv)
            .await;
        let e = tool(&srv.uri())
            .call(
                json!({"what": "repo", "query": "o/r", "read": "license"}),
                &ctx(),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "SOURCE_NO_LICENSE");
        assert!(e.0.contains("never guess"), "{e}");
    }

    #[tokio::test]
    async fn license_reads_spdx_from_the_api() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repos/o/r/license"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "path": "LICENSE", "license": {"spdx_id": "MIT-NC", "name": "MIT Non-Commercial"}
            })))
            .mount(&srv)
            .await;
        let out = tool(&srv.uri())
            .call(
                json!({"what": "repo", "query": "o/r", "read": "license"}),
                &ctx(),
            )
            .await
            .unwrap();
        assert_eq!(out["spdx_id"], "MIT-NC");
        assert_eq!(out["name"], "MIT Non-Commercial");
    }

    #[tokio::test]
    async fn model_lookup_reports_license_files_and_gguf() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/models"))
            .and(query_param("search", "qwen2-7b"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"id": "Qwen/Qwen2-7B"}, {"id": "TheBloke/Qwen2-7B-GGUF"}
            ])))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/models/Qwen/Qwen2-7B"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "Qwen/Qwen2-7B", "cardData": {"license": "apache-2.0"},
                "siblings": [{"rfilename": "model-00001-of-00004.safetensors"}], "tags": ["region:us"]
            })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/models/TheBloke/Qwen2-7B-GGUF"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "TheBloke/Qwen2-7B-GGUF", "cardData": {"license": "other"},
                "siblings": [{"rfilename": "qwen2-7b.Q4_K_M.gguf"}], "tags": ["gguf"]
            })))
            .mount(&srv)
            .await;
        let out = tool(&srv.uri())
            .call(json!({"what": "model", "query": "qwen2-7b"}), &ctx())
            .await
            .unwrap();
        assert_eq!(out["hits"][0]["license"], "apache-2.0");
        assert_eq!(out["hits"][0]["has_gguf"], false);
        assert_eq!(out["hits"][1]["has_gguf"], true);
    }

    #[tokio::test]
    async fn paper_by_doi_and_by_arxiv_id() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/works/10.5061/dryad.abc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "ok",
                "message": {"DOI": "10.5061/dryad.abc", "title": ["A Paper"], "author": [{"given": "A", "family": "B"}], "publisher": "X", "URL": "https://doi.org/10.5061/dryad.abc"}
            })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/abs/2310.12345"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                "<html><head><title>[2310.12345] KV Notes</title></head><body><blockquote>Abstract: We measure O(1) KV. Comments: 8 pages.</blockquote></body></html>",
                "text/html",
            ))
            .mount(&srv)
            .await;
        let t = tool(&srv.uri());
        let doi = t
            .call(
                json!({"what": "paper", "query": "10.5061/dryad.abc"}),
                &ctx(),
            )
            .await
            .unwrap();
        assert_eq!(doi["title"], "A Paper");
        assert_eq!(doi["doi"], "10.5061/dryad.abc");
        let ax = t
            .call(json!({"what": "paper", "query": "2310.12345"}), &ctx())
            .await
            .unwrap();
        assert_eq!(ax["kind"], "paper");
        assert!(ax["abstract"].as_str().unwrap().contains("O(1) KV"));
    }

    #[tokio::test]
    async fn host_argument_cannot_reach_a_new_host() {
        let srv = MockServer::start().await;
        let e = tool(&srv.uri())
            .call(
                json!({"what": "org", "query": "x", "host": "evil.example"}),
                &ctx(),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE");
        assert!(e.0.contains("api.github.com"), "{e}");
    }

    #[test]
    fn summarize_never_echoes_the_query() {
        let t = ResolveSourceTool::default();
        let s =
            t.summarize(&json!({"what": "repo", "query": "gh-token-secret", "read": "license"}));
        assert_eq!(s, "resolve_source repo read license");
        assert!(!s.contains("gh-token-secret"));
        let s = t.summarize(&json!({"what": "model", "query": "SecretModel"}));
        assert_eq!(s, "resolve_source model");
        assert!(!s.contains("SecretModel"));
    }

    #[test]
    fn time_limit_is_twenty_seconds() {
        let t = ResolveSourceTool::default();
        assert_eq!(
            t.time_limit(&json!({"what": "org"})),
            Duration::from_secs(20)
        );
        assert_eq!(t.side_effect(), SideEffect::None);
        assert!(!t.needs_confirmation(&json!({"what": "org", "query": "x"})));
    }

    #[test]
    fn schema_lists_every_what_and_read_and_requires_query() {
        let schema = ResolveSourceTool::default().parameters();
        let s = schema.to_string();
        for w in ["repo", "org", "user", "model", "paper"] {
            assert!(s.contains(&format!("\"{w}\"")), "{w} missing");
        }
        for r in ["readme", "license", "file", "release"] {
            assert!(s.contains(&format!("\"{r}\"")), "{r} missing");
        }
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(!validator.is_valid(&json!({"what": "repo"})));
        assert!(validator.is_valid(&json!({"what": "repo", "query": "o/r"})));
    }

    #[tokio::test]
    async fn rejects_path_traversal_and_new_hosts_in_query() {
        let srv = MockServer::start().await;
        let t = tool(&srv.uri());
        for bad in [
            "../../etc/passwd",
            "o/r?x=1",
            "o/r#frag",
            "o r",
            "https://evil.example/o",
        ] {
            let e = t
                .call(
                    json!({"what": "repo", "query": bad, "read": "license"}),
                    &ctx(),
                )
                .await
                .unwrap_err();
            assert_eq!(e.code(), "INVALID_ARG_VALUE", "{bad} -> {e}");
        }
    }

    #[tokio::test]
    async fn empty_query_is_refused_without_a_request() {
        let srv = MockServer::start().await;
        let e = tool(&srv.uri())
            .call(json!({"what": "org", "query": "   "}), &ctx())
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE");
        assert!(srv.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn doi_and_arxiv_shape_detection() {
        assert!(is_doi("10.5061/dryad.abc"));
        assert!(!is_doi("2310.12345"));
        assert!(!is_doi("10./x"));
        assert!(safe_doi("10.5061/dryad.abc"));
        assert!(!safe_doi("10.5061/../../etc/passwd"));
        assert!(is_arxiv_id("2310.12345"));
        assert!(is_arxiv_id("2310.12345v2"));
        assert!(is_arxiv_id("cs/0101001"));
        assert!(!is_arxiv_id("10.5061/dryad.abc"));
        assert!(!is_arxiv_id("hello world"));
    }
}
