//! The status page of every Lucina service: `GET /health` and `GET /status`
//! (the same HTML document) and `GET /v1/health/services` (that report as
//! JSON). All three are public, like `GET /v1/health`.
//!
//! Nothing is fetched to build it. Its three sources are already in this
//! process: the gateway's own version and uptime, the TTL-cached Lucina probe
//! ([`crate::health::HealthCache::status`]) and the sentinel snapshots
//! ([`crate::system_health::HealthStore::check_states`]). A reload costs one
//! string build, and at most one Lucina probe per `SECRETARY_HEALTH_TTL`
//! however many pages are open; the other services see nothing at all.
//!
//! Light by construction: one self-contained HTML document of a few KiB with
//! a single inline `<style>`, no script, no external stylesheet, font, image
//! or frame, no framework, and its own
//! [`CSP`] (`default-src 'none'`, inline style only, no framing). It follows
//! the browser's light or dark scheme and reloads itself every
//! [`REFRESH_SECS`].
//!
//! Safe to read for anyone, because it only ever says: a state
//! (`ok`/`warn`/`crit`/`stale`/`down`), a short name, a host label, a latency,
//! an `ok / total` count and when a host last reported. A check's `detail`
//! (the sentinel's free text, which quotes paths, addresses and service
//! output) never leaves [`crate::system_health`]; [`label`] drops a name that
//! looks like a path or an address, [`crate::system_overview::redact`] masks
//! what looks like a credential, and everything is HTML-escaped.
//!
//! The status code is `200` whatever the state, with the verdict in the body
//! (`overall`: `ok` | `degraded` | `down`). A page that answers 503 renders as
//! a browser error at exactly the moment someone wants to read it.

use std::fmt::Write as _;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{header, HeaderName, HeaderValue};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::health::LucinaStatus;
use crate::system_health::{Group, HostChecks, State3};
use crate::AppState;

/// `<meta http-equiv="refresh">`: the page re-reads itself.
pub const REFRESH_SECS: u32 = 30;
/// The page's own policy. Nothing outside itself, and inline style is the one
/// concession (the document has no stylesheet to load).
pub const CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'";
/// A check name is a unit, timer or container name: anything longer, or that
/// looks like a path or an address, is not shown. The caps below are what keeps
/// the page under a few KiB whatever the sentinel found.
pub const MAX_LABEL: usize = 32;
/// Hosts on the page (the sentinels store at most
/// [`crate::system_health::MAX_HOSTS`]).
pub const MAX_HOSTS_SHOWN: usize = 8;
/// Checks that are not `ok`, named, per host; the rest is only counted.
pub const MAX_PROBLEMS_SHOWN: usize = 6;

/// What one row is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Ok,
    Warn,
    Crit,
    Down,
    Stale,
}

impl Status {
    /// The word on the pill.
    fn word(self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::Warn => "DEGRADED",
            Status::Crit | Status::Down => "DOWN",
            Status::Stale => "STALE",
        }
    }

    /// Its colour: `crit` and `down` are both red.
    fn css(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Crit | Status::Down => "crit",
            Status::Stale => "stale",
        }
    }

    /// Worst highest: sorting by descending rank puts the trouble on top.
    fn rank(self) -> u8 {
        match self {
            Status::Ok => 0,
            Status::Stale => 1,
            Status::Warn => 2,
            Status::Crit => 3,
            Status::Down => 4,
        }
    }

    fn worse(self, other: Status) -> Status {
        if self.rank() >= other.rank() {
            self
        } else {
            other
        }
    }
}

/// The verdict of the whole page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Overall {
    Ok,
    Degraded,
    Down,
}

impl Overall {
    fn word(self) -> &'static str {
        match self {
            Overall::Ok => "OK",
            Overall::Degraded => "DEGRADED",
            Overall::Down => "DOWN",
        }
    }

    fn css(self) -> &'static str {
        match self {
            Overall::Ok => "ok",
            Overall::Degraded => "warn",
            Overall::Down => "crit",
        }
    }

    /// One more row's state. A host that stopped reporting says nothing about
    /// the service, so it never raises more than `degraded`.
    fn raise(self, s: Status) -> Overall {
        match s {
            Status::Crit | Status::Down => Overall::Down,
            Status::Warn | Status::Stale => {
                if self == Overall::Down {
                    self
                } else {
                    Overall::Degraded
                }
            }
            Status::Ok => self,
        }
    }
}

fn state3(s: State3) -> Status {
    match s {
        State3::Ok => Status::Ok,
        State3::Warn => Status::Warn,
        State3::Crit => Status::Crit,
    }
}

fn group_label(g: Group) -> &'static str {
    match g {
        Group::Lucina => "Lucina",
        Group::Pokoin => "Pokoin",
        Group::CardRails => "CardRails",
        Group::Ai => "AI",
        Group::Homelab => "Homelab",
        Group::Other => "Other",
    }
}

/// The probe's fixed reasons, and nothing else: an error code from Lucina is
/// reduced to "unreachable" rather than repeated.
fn reason(code: Option<&str>) -> &'static str {
    match code {
        Some("not_configured") => "not configured",
        Some("lucina_timeout") => "timeout",
        Some("lucina_error") => "bad answer",
        _ => "unreachable",
    }
}

/// `10.0.0.5` and `fe80::1` are addresses, not names.
fn looks_like_address(s: &str) -> bool {
    let octets: Vec<&str> = s.split('.').collect();
    let v4 = octets.len() == 4
        && octets
            .iter()
            .all(|o| !o.is_empty() && o.len() <= 3 && o.chars().all(|c| c.is_ascii_digit()));
    let v6 = s.contains(':')
        && s.chars()
            .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'));
    v4 || v6
}

/// A name as it may be shown to a stranger: redacted, capped, and replaced by
/// `alt` when it is a path, an address or something with credentials in it.
fn label(raw: &str, alt: &str) -> String {
    let cleaned = crate::system_overview::redact(raw);
    let t = cleaned.trim();
    let is_name = !t.is_empty()
        && !t.starts_with('/')
        && !t.starts_with('\\')
        && !t.contains("./")
        && !t.contains(":\\")
        && !t.contains("://")
        && !t.contains('@')
        && !looks_like_address(t);
    if !is_name {
        return alt.to_owned();
    }
    match t.char_indices().nth(MAX_LABEL) {
        Some((end, _)) => format!("{}…", &t[..end]),
        None => t.to_owned(),
    }
}

/// The five HTML escapes; control characters go (a stored name cannot have
/// them, but the page does not rely on that).
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ServiceRow {
    pub name: String,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    /// Why it is not ok, in one fixed word.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProblemRow {
    pub name: String,
    pub group: &'static str,
    pub status: Status,
}

#[derive(Debug, Clone, Serialize)]
pub struct HostRow {
    pub host: String,
    pub status: Status,
    pub stale: bool,
    pub updated_at: DateTime<Utc>,
    pub checks_ok: usize,
    pub checks_total: usize,
    /// The checks that are not `ok`, worst first, at most [`MAX_PROBLEMS_SHOWN`].
    pub problems: Vec<ProblemRow>,
    /// Problems this host has beyond those shown.
    pub problems_hidden: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub overall: Overall,
    pub generated_at: DateTime<Utc>,
    pub services: Vec<ServiceRow>,
    pub hosts: Vec<HostRow>,
    /// Summed over every host, shown or not.
    pub checks_ok: usize,
    pub checks_total: usize,
    pub hosts_hidden: usize,
}

/// When this process started (`/health`'s "up …").
fn started() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Everything the server already knows about itself and its neighbours.
pub async fn report(st: &AppState) -> Report {
    let lucina = st.health.status(st.lucina.as_ref()).await;
    let now = Utc::now();
    let hosts = st.system_health.check_states(now);
    build(&lucina, hosts, now, started().elapsed())
}

/// The report from its parts (pure, so the rules below are testable).
pub fn build(
    lucina: &LucinaStatus,
    hosts: Vec<HostChecks>,
    now: DateTime<Utc>,
    uptime: Duration,
) -> Report {
    let services = vec![
        ServiceRow {
            name: "secretary-server".into(),
            status: Status::Ok,
            version: Some(crate::VERSION),
            uptime_seconds: Some(uptime.as_secs()),
            ..Default::default()
        },
        ServiceRow {
            name: "lucina-rs".into(),
            status: if lucina.reachable {
                Status::Ok
            } else {
                Status::Down
            },
            latency_ms: if lucina.reachable {
                lucina.latency_ms
            } else {
                None
            },
            note: if lucina.reachable {
                None
            } else {
                Some(reason(lucina.error.as_deref()))
            },
            ..Default::default()
        },
    ];
    let mut rows: Vec<HostRow> = hosts.iter().map(host_row).collect();
    // Known hosts first (`system_overview`'s order), the rest by name: the
    // store's order is already alphabetical and the sort is stable.
    rows.sort_by_key(|r| {
        crate::system_overview::HOST_ORDER
            .iter()
            .position(|h| *h == r.host)
            .unwrap_or(crate::system_overview::HOST_ORDER.len())
    });
    let checks_ok = rows.iter().map(|r| r.checks_ok).sum();
    let checks_total = rows.iter().map(|r| r.checks_total).sum();
    // The verdict covers every host, including the ones the page has no room for.
    let mut overall = Overall::Ok;
    for s in &services {
        overall = overall.raise(s.status);
    }
    for r in &rows {
        overall = overall.raise(r.status);
    }
    let hosts_hidden = rows.len().saturating_sub(MAX_HOSTS_SHOWN);
    rows.truncate(MAX_HOSTS_SHOWN);
    Report {
        overall,
        generated_at: now,
        services,
        hosts: rows,
        checks_ok,
        checks_total,
        hosts_hidden,
    }
}

fn host_row(h: &HostChecks) -> HostRow {
    let mut ok = 0usize;
    let mut worst = Status::Ok;
    let mut problems: Vec<ProblemRow> = Vec::new();
    for c in &h.checks {
        let st = state3(c.state);
        if st == Status::Ok {
            ok += 1;
            continue;
        }
        worst = worst.worse(st);
        problems.push(ProblemRow {
            name: label(&c.name, "unnamed"),
            group: group_label(c.group),
            status: st,
        });
    }
    problems.sort_by(|a, b| {
        b.status
            .rank()
            .cmp(&a.status.rank())
            .then_with(|| a.name.cmp(&b.name))
    });
    let hidden = problems.len().saturating_sub(MAX_PROBLEMS_SHOWN);
    problems.truncate(MAX_PROBLEMS_SHOWN);
    let status = if h.stale {
        Status::Stale
    } else {
        worst.worse(state3(h.overall))
    };
    HostRow {
        host: label(&h.host, "unnamed host"),
        status,
        stale: h.stale,
        updated_at: h.received_at,
        checks_ok: ok,
        checks_total: h.checks.len(),
        problems,
        problems_hidden: hidden,
    }
}

/// `4d 6h`, `6h 12m`, `12m 03s`.
fn human_uptime(secs: u64) -> String {
    let (d, rest) = (secs / 86_400, secs % 86_400);
    let (h, m, s) = (rest / 3600, (rest % 3600) / 60, rest % 60);
    if d > 0 {
        format!("{d}d {h:02}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m}m {s:02}s")
    }
}

/// A clock time, with the date when it is not today.
fn clock(t: DateTime<Utc>, today: DateTime<Utc>) -> String {
    if t.date_naive() == today.date_naive() {
        t.format("%H:%M").to_string()
    } else {
        t.format("%m-%d %H:%M").to_string()
    }
}

const STYLE: &str = r#":root{color-scheme:light dark;--bg:#f5f6f8;--card:#fff;--fg:#15181d;--dim:#697280;--line:#e3e6ea;--ok:#0d7a55;--okbg:#e3f4ec;--warn:#8a5a06;--warnbg:#fbeed3;--crit:#b0281f;--critbg:#fbe7e5;--stale:#5c6470;--stalebg:#e9ebef}
@media(prefers-color-scheme:dark){:root{--bg:#0f1115;--card:#16191e;--fg:#e7e9ed;--dim:#98a1ad;--line:#272b32;--ok:#4dc495;--okbg:#12281f;--warn:#dda23a;--warnbg:#2a2113;--crit:#ee6a5f;--critbg:#2c1614;--stale:#98a1ad;--stalebg:#1d2127}}
body{margin:0;padding:1.5rem 1rem;background:var(--bg);color:var(--fg);font:15px/1.5 ui-sans-serif,system-ui,-apple-system,Segoe UI,Roboto,sans-serif}
main{max-width:44rem;margin:0 auto}
h1{margin:0 0 .3rem;font-size:1.4rem;display:flex;align-items:center;gap:.6rem}
h2{margin:1.4rem 0 .4rem;font-size:.72rem;letter-spacing:.08em;text-transform:uppercase;color:var(--dim)}
p{margin:0;color:var(--dim);font-size:.85rem}
.card{margin-top:.5rem;background:var(--card);border:1px solid var(--line);border-radius:.7rem}
ul{margin:0;padding:0;list-style:none}
li{display:flex;flex-wrap:wrap;align-items:center;gap:.5rem;padding:.55rem .9rem;border-top:1px solid var(--line)}
li:first-child{border-top:0}
.n{font-weight:600}
.grow{flex:1}
.t{color:var(--dim);font-size:.8rem}
.pill{font-size:.66rem;font-weight:700;letter-spacing:.06em;padding:.25rem .5rem;border-radius:.85rem}
.ok{color:var(--ok);background:var(--okbg)}
.warn{color:var(--warn);background:var(--warnbg)}
.crit{color:var(--crit);background:var(--critbg)}
.stale{color:var(--stale);background:var(--stalebg)}
ul ul{width:100%}
ul ul li{padding:.1rem 0 .1rem 1rem;border-top:0;font-size:.85rem;color:var(--dim)}
a{color:inherit}
footer{margin-top:1.3rem}"#;

/// The whole document: one inline `<style>`, no script, nothing fetched.
pub fn document(r: &Report) -> String {
    let mut s = String::with_capacity(4096);
    let _ = write!(
        s,
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
         <meta http-equiv=\"refresh\" content=\"{REFRESH_SECS}\">\n\
         <title>Lucina · status</title>\n<style>\n{STYLE}\n</style>\n</head>\n\
         <body>\n<main>\n",
    );
    let _ = write!(
        s,
        "<h1>Lucina <span class=\"pill {}\">{}</span></h1>\n\
         <p>{}/{} checks on {} host{} · as of {}</p>\n",
        r.overall.css(),
        r.overall.word(),
        r.checks_ok,
        r.checks_total,
        r.hosts.len(),
        if r.hosts.len() == 1 { "" } else { "s" },
        r.generated_at.format("%Y-%m-%d %H:%M UTC"),
    );

    let _ = s.write_str("<h2>Services</h2>\n<div class=\"card\">\n<ul>\n");
    for row in &r.services {
        let _ = write!(
            s,
            "<li><span class=\"n\">{}</span><span class=\"grow\"></span>",
            esc(&row.name)
        );
        if let (Some(v), Some(up)) = (row.version, row.uptime_seconds) {
            let _ = write!(
                s,
                "<span class=\"t\">{ver} · up {up}</span>",
                ver = esc(v),
                up = human_uptime(up)
            );
        }
        if let Some(ms) = row.latency_ms {
            let _ = write!(s, "<span class=\"t\">{ms} ms</span>");
        }
        if let Some(note) = row.note {
            let _ = write!(s, "<span class=\"t\">{}</span>", esc(note));
        }
        let _ = write!(
            s,
            "<span class=\"pill {}\">{}</span></li>\n",
            row.status.css(),
            row.status.word()
        );
    }
    let _ = s.write_str("</ul>\n</div>\n");

    let _ = s.write_str("<h2>Hosts</h2>\n<div class=\"card\">\n<ul>\n");
    if r.hosts.is_empty() {
        let _ = s.write_str("<li><span class=\"t\">no sentinel has reported yet</span></li>\n");
    }
    for h in &r.hosts {
        let _ = write!(
            s,
            "<li><span class=\"n\">{}</span><span class=\"grow\"></span><span class=\"t\">",
            esc(&h.host)
        );
        if h.stale {
            let _ = write!(
                s,
                "last seen {}, {} of {} checks",
                clock(h.updated_at, r.generated_at),
                h.checks_ok,
                h.checks_total
            );
        } else {
            let _ = write!(
                s,
                "{}/{} checks · {}",
                h.checks_ok,
                h.checks_total,
                clock(h.updated_at, r.generated_at)
            );
        }
        let _ = write!(
            s,
            "</span><span class=\"pill {}\">{}</span>",
            h.status.css(),
            h.status.word()
        );
        if !h.problems.is_empty() {
            let _ = s.write_str("<ul>");
            for p in &h.problems {
                let _ = write!(
                    s,
                    "<li><span class=\"n\">{}</span><span class=\"grow\"></span><span class=\"t\">{}</span>\
                     <span class=\"pill {}\">{}</span></li>",
                    esc(&p.name),
                    esc(p.group),
                    p.status.css(),
                    p.status.word()
                );
            }
            if h.problems_hidden > 0 {
                let _ = write!(
                    s,
                    "<li><span class=\"t\">…and {} more</span></li>",
                    h.problems_hidden
                );
            }
            let _ = s.write_str("</ul>");
        }
        let _ = s.write_str("</li>\n");
    }
    let _ = s.write_str("</ul>\n</div>\n");
    if r.hosts_hidden > 0 {
        let _ = write!(
            s,
            "<p>+{} host{} not shown</p>\n",
            r.hosts_hidden,
            if r.hosts_hidden == 1 { "" } else { "s" }
        );
    }
    let _ = write!(
        s,
        "<footer><p><a href=\"/health\">Refresh</a> · \
         <a href=\"/v1/health/services\">JSON</a> · every {} s</p></footer>\n\
         </main>\n</body>\n</html>\n",
        REFRESH_SECS
    );
    s
}

async fn show_page(State(st): State<AppState>) -> Response {
    page_response(&document(&report(&st).await))
}

async fn show_services(State(st): State<AppState>) -> Response {
    services_response(&report(&st).await)
}

fn page_response(html: &str) -> Response {
    let mut resp = Html(html.to_owned()).into_response();
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(CSP),
    );
    resp
}

fn services_response(r: &Report) -> Response {
    let mut resp = Json(r).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// The public status routes. They are merged into the API router, before the
/// SPA fallback, so `/health` and `/status` answer as the page and never as
/// the React app.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/health", get(show_page))
        .route("/status", get(show_page))
        .route("/v1/health/services", get(show_services))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::system_health::{Check, CheckBrief, Disk, Kind, Metrics, Snapshot};
    use axum::body::{to_bytes, Body};
    use axum::http::{HeaderMap, Request};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    fn probe_ok() -> LucinaStatus {
        LucinaStatus {
            reachable: true,
            latency_ms: Some(18),
            error: None,
            api_version: Some(3),
        }
    }

    fn probe_down() -> LucinaStatus {
        LucinaStatus {
            reachable: false,
            latency_ms: None,
            error: Some("lucina_unreachable".into()),
            api_version: None,
        }
    }

    fn brief(name: &str, state: State3) -> CheckBrief {
        CheckBrief {
            name: name.into(),
            group: Group::Lucina,
            state,
        }
    }

    fn host(name: &str, overall: State3, checks: Vec<CheckBrief>) -> HostChecks {
        HostChecks {
            host: name.into(),
            received_at: Utc::now(),
            overall,
            stale: false,
            checks,
        }
    }

    /// What the page must do with a name that is markup and a name that is a
    /// path.
    fn sample(lucina: LucinaStatus) -> Report {
        build(
            &lucina,
            vec![
                host(
                    "nezopt",
                    State3::Warn,
                    vec![
                        brief("lucina-rs", State3::Ok),
                        brief("lucina-agentd", State3::Ok),
                        brief("<img src=x onerror=\"alert(1)\">", State3::Warn),
                        brief("/srv/lucina/.env", State3::Crit),
                    ],
                ),
                host("p1", State3::Ok, vec![brief("secretary-mcp", State3::Ok)]),
            ],
            Utc::now(),
            Duration::from_secs(9 * 3600 + 7 * 60),
        )
    }

    /// The same shape with ordinary names only, so the structural assertions
    /// below are not confused by markup that happens to be a check's name.
    /// One host of each state, so all three words appear.
    fn plain(lucina: LucinaStatus) -> Report {
        build(
            &lucina,
            vec![
                host(
                    "nezopt",
                    State3::Crit,
                    vec![
                        brief("lucina-rs", State3::Ok),
                        brief("cardrails-sync", State3::Warn),
                        brief("deadman", State3::Crit),
                    ],
                ),
                host(
                    "p1",
                    State3::Warn,
                    vec![brief("secretary-mcp", State3::Warn)],
                ),
                host(
                    "surya",
                    State3::Ok,
                    vec![brief("lucina-agentd", State3::Ok)],
                ),
            ],
            Utc::now(),
            Duration::from_secs(9 * 3600 + 7 * 60),
        )
    }

    #[test]
    fn the_document_is_small_and_fetches_nothing() {
        let html = document(&plain(probe_ok()));
        assert!(html.len() < 16 * 1024, "{} bytes", html.len());
        for banned in [
            "<script",
            "src=",
            "http://",
            "https://",
            "<link",
            "@import",
            "@font-face",
            "url(",
        ] {
            assert!(!html.contains(banned), "the page contains {banned:?}");
        }
        assert!(html.contains("<!doctype html>"));
        assert!(html.contains("secretary-server"));
        assert!(html.contains("lucina-rs"));
        assert!(html.contains("nezopt") && html.contains("p1"));
        assert!(html.contains("18 ms"));
        assert!(html.contains("9h 07m"));
        assert!(html.contains("prefers-color-scheme:dark"));
        assert!(html.contains("content=\"30\""));
        assert!(html.contains("<a href=\"/health\">Refresh</a>"));
        assert!(html.contains(">OK<"));
        assert!(html.contains(">DEGRADED<"));
        assert!(html.contains(">DOWN<"));
    }

    #[test]
    fn names_that_are_markup_are_text() {
        let html = document(&sample(probe_ok()));
        assert!(
            html.contains("&lt;img src=x onerror=&quot;alert(1)&quot;&gt;"),
            "{html}"
        );
        assert!(!html.contains("<img"));
        assert!(!html.contains("alert(1)\""));
        // The path name is not shown at all, and neither is anything else of it.
        assert!(!html.contains("/srv/lucina"));
        assert!(html.contains(">unnamed<"));
    }

    #[test]
    fn a_name_is_a_name_or_nothing() {
        assert_eq!(label("lucina-rs.service", "x"), "lucina-rs.service");
        assert_eq!(label("  ", "x"), "x");
        assert_eq!(label("/srv/lucina/.env", "x"), "x");
        assert_eq!(label("./run.sh", "x"), "x");
        assert_eq!(label("C:\\lucina\\svc.exe", "x"), "x");
        assert_eq!(label("10.0.0.5", "x"), "x");
        assert_eq!(label("fe80::1", "x"), "x");
        assert_eq!(label("https://db.example/v1", "x"), "x");
        assert_eq!(label("lucina@db", "x"), "x");
        assert_eq!(
            label(
                "unit-0123.service-0123.timer-0123.container-0123.forward",
                "x"
            )
            .chars()
            .count(),
            MAX_LABEL + 1
        );
        // A credential inside an otherwise good name is masked, not shown.
        assert!(!label("unit:token=sekret-value", "x").contains("sekret"));
    }

    #[test]
    fn escaping() {
        assert_eq!(
            esc("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
        assert_eq!(esc("a\u{7}b"), "ab");
    }

    #[test]
    fn uptimes_read_short() {
        assert_eq!(human_uptime(0), "0m 00s");
        assert_eq!(human_uptime(59), "0m 59s");
        assert_eq!(human_uptime(3_660), "1h 01m");
        assert_eq!(human_uptime(90 * 3_600), "3d 18h");
    }

    #[test]
    fn overall_is_the_worst_row() {
        let now = Utc::now();
        let up = Duration::from_secs(60);
        let ok = host("nezopt", State3::Ok, vec![brief("lucina-rs", State3::Ok)]);
        assert_eq!(
            build(&probe_ok(), vec![ok.clone()], now, up).overall,
            Overall::Ok
        );
        let warn = host(
            "nezopt",
            State3::Warn,
            vec![brief("cardrails", State3::Warn)],
        );
        assert_eq!(
            build(&probe_ok(), vec![warn], now, up).overall,
            Overall::Degraded
        );
        let crit = host(
            "nezopt",
            State3::Crit,
            vec![brief("cardrails", State3::Crit)],
        );
        assert_eq!(
            build(&probe_ok(), vec![crit], now, up).overall,
            Overall::Down
        );
        assert_eq!(
            build(&probe_down(), vec![ok], now, up).overall,
            Overall::Down
        );
        let quiet = HostChecks {
            stale: true,
            ..host(
                "surya",
                State3::Crit,
                vec![brief("lucina-rs", State3::Crit)],
            )
        };
        // A host that stopped reporting says nothing: degraded, never down.
        let r = build(&probe_ok(), vec![quiet], now, up);
        assert_eq!(r.overall, Overall::Degraded);
        assert_eq!(r.hosts[0].status, Status::Stale);
        let html = document(&r);
        assert!(html.contains(">STALE<"));
        assert!(html.contains("last seen"));
    }

    #[test]
    fn a_page_never_grows_with_the_problems() {
        let many: Vec<CheckBrief> = (0..40)
            .map(|i| brief(&format!("unit-{i:02}"), State3::Crit))
            .collect();
        let hosts = (0..10)
            .map(|i| host(&format!("z{i}"), State3::Crit, many.clone()))
            .collect();
        let r = build(&probe_ok(), hosts, Utc::now(), Duration::from_secs(1));
        assert_eq!(r.hosts.len(), MAX_HOSTS_SHOWN);
        assert_eq!(r.hosts_hidden, 10 - MAX_HOSTS_SHOWN);
        assert_eq!(r.checks_total, 10 * 40, "counts cover the hidden hosts");
        assert_eq!(r.hosts[0].problems.len(), MAX_PROBLEMS_SHOWN);
        assert_eq!(r.hosts[0].problems_hidden, 40 - MAX_PROBLEMS_SHOWN);
        let html = document(&r);
        assert!(html.len() < 16 * 1024, "{} bytes", html.len());
        assert!(html.contains(&format!("…and {} more", 40 - MAX_PROBLEMS_SHOWN)));
        assert!(html.contains("+2 hosts not shown"));
    }

    #[test]
    fn the_probe_reasons_are_a_fixed_set() {
        for (code, word) in [
            (Some("not_configured"), "not configured"),
            (Some("lucina_timeout"), "timeout"),
            (Some("lucina_error"), "bad answer"),
            (Some("invalid_token"), "unreachable"),
            (None, "unreachable"),
        ] {
            let l = LucinaStatus {
                reachable: false,
                latency_ms: None,
                error: code.map(str::to_owned),
                api_version: None,
            };
            let r = build(&l, vec![], Utc::now(), Duration::from_secs(1));
            assert_eq!(r.services[1].note, Some(word));
            assert_eq!(r.overall, Overall::Down);
            assert!(document(&r).contains(word));
        }
    }

    // ---- over HTTP -------------------------------------------------------

    fn sentinels() -> Vec<Snapshot> {
        let at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let unit = |name: &str, state: State3, detail: &str| Check {
            id: format!("unit:{name}"),
            kind: Kind::Unit,
            name: name.into(),
            group: Group::Lucina,
            state,
            detail: detail.into(),
            since: at.clone(),
            restarts_1h: 0,
        };
        vec![
            Snapshot {
                host: "nezopt".into(),
                at: at.clone(),
                overall: State3::Warn,
                metrics: Metrics {
                    disks: vec![Disk {
                        mount: "/srv/lucina".into(),
                        used_pct: 59.4,
                        free_gb: 736.0,
                    }],
                    cpu_temp_c: Some(71.5),
                    load: [1.2, 1.4, 1.6],
                    mem_used_pct: 62.0,
                    swap_used_pct: None,
                },
                checks: vec![
                    unit("lucina-rs", State3::Ok, "active"),
                    unit(
                        "cardrails-sync",
                        State3::Warn,
                        "failed 3 times: token=sekret-value at 10.0.0.5",
                    ),
                    unit(
                        "deadman",
                        State3::Crit,
                        "/home/lucina/.ssh/id_ed25519 unreadable",
                    ),
                ],
            },
            // A host that calls itself an address is not named by it.
            Snapshot {
                host: "10.0.0.9".into(),
                at: at.clone(),
                overall: State3::Ok,
                metrics: Metrics {
                    disks: vec![],
                    cpu_temp_c: None,
                    load: [0.0, 0.0, 0.0],
                    mem_used_pct: 1.0,
                    swap_used_pct: None,
                },
                checks: vec![unit("pokoin-node", State3::Ok, "active")],
            },
        ]
    }

    /// A server holding those snapshots with no Lucina token: nothing a test
    /// asks for can reach another service.
    fn seeded() -> (AppState, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::new("http://127.0.0.1:9", None);
        cfg.data_dir = dir.path().join("state");
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        let st = AppState::new(&cfg).expect("state");
        for snap in sentinels() {
            let at = DateTime::parse_from_rfc3339(&snap.at)
                .unwrap()
                .with_timezone(&Utc);
            st.system_health
                .ingest(snap, at, Utc::now())
                .expect("stored");
        }
        (st, dir)
    }

    async fn ask(st: &AppState, uri: &str) -> (u16, HeaderMap, String) {
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let resp = crate::app(st.clone()).oneshot(req).await.unwrap();
        let (status, headers) = (resp.status().as_u16(), resp.headers().clone());
        let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn health_answers_as_a_page_to_anyone() {
        let (st, _dir) = seeded();
        let (status, headers, html) = ask(&st, "/health").await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-type"], "text/html; charset=utf-8");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(headers["content-security-policy"], CSP);
        assert!(html.len() < 16 * 1024, "{} bytes", html.len());
        assert!(html.contains("secretary-server") && html.contains("lucina-rs"));
        assert!(html.contains("nezopt") && html.contains("cardrails-sync"));
        // What the sentinel wrote stays in `system-health.json`.
        for leak in [
            "sekret-value",
            "10.0.0.5",
            "10.0.0.9",
            "/home/lucina",
            "/srv/lucina",
            "id_ed25519",
            "active",
            "59.4",
            "71.5",
        ] {
            assert!(!html.contains(leak), "the page shows {leak:?}");
        }
        // Not a name.
        assert!(html.contains("unnamed host"));
    }

    #[tokio::test]
    async fn status_is_the_same_page() {
        let (st, _dir) = seeded();
        let (status, headers, html) = ask(&st, "/status").await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-type"], "text/html; charset=utf-8");
        assert!(html.contains("<!doctype html>") && html.contains("Lucina"));
    }

    #[tokio::test]
    async fn services_answer_as_json() {
        let (st, _dir) = seeded();
        let (status, headers, body) = ask(&st, "/v1/health/services").await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(headers["cache-control"], "no-store");
        let v: Value = serde_json::from_str(&body).expect("json");
        for key in ["overall", "generated_at", "services", "hosts"] {
            assert!(v.get(key).is_some(), "no {key}");
        }
        let names: Vec<&str> = v["services"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["secretary-server", "lucina-rs"]);
        // No Lucina token here, so the probe says so and never claims a reason
        // that came from Lucina.
        assert_eq!(v["services"][1]["status"], "down");
        assert_eq!(v["services"][1]["note"], "not configured");
        assert_eq!(v["overall"], "down");
        assert_eq!(v["hosts"][0]["host"], "nezopt");
        assert_eq!(v["hosts"][0]["checks_ok"], 1);
        assert_eq!(v["hosts"][0]["checks_total"], 3);
        assert_eq!(v["hosts"][0]["problems"][0]["status"], "crit");
        assert_eq!(v["hosts"][1]["host"], "unnamed host");
        assert!(!body.contains("sekret-value") && !body.contains("/home/lucina"));
    }

    /// Lucina answering the probe, so the row is the real thing.
    async fn mock_lucina() -> String {
        let app = Router::new().route(
            "/api/secretary/health",
            get(|| async { Json(json!({ "ok": true, "data": { "apiVersion": 3 } })) }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        base
    }

    #[tokio::test]
    async fn a_live_lucina_shows_as_ok_with_a_latency() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::new(mock_lucina().await, Some("probe-token".into()));
        cfg.data_dir = dir.path().join("state");
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        let st = AppState::new(&cfg).expect("state");
        let (status, _, html) = ask(&st, "/health").await;
        assert_eq!(status, 200);
        assert!(html.contains(" ms"), "{html}");
        assert!(!html.contains("unreachable"));
        let (_, _, body) = ask(&st, "/v1/health/services").await;
        let v: Value = serde_json::from_str(&body).expect("json");
        assert_eq!(v["overall"], "ok", "{v}");
        assert_eq!(v["services"][1]["status"], "ok");
        assert!(v["services"][1]["latency_ms"].is_number(), "{v}");
    }
}
