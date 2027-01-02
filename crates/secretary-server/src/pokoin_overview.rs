//! Pokoin operations overview (`GET /v1/pokoin/overview[?fresh=1]`):
//! one aggregate endpoint for the Pokoin Secretary dashboard (web `/pokoin`
//! and iOS `PokoinView`), so clients never join multiple backends themselves.
//!
//! Sources, fetched concurrently, each with its own deadline; a failing one is
//! reported in `sources.<name>` (`{ok, at, error}`) and never fails the response:
//! - `pokoin_api`: `GET {api_url}/api/ops/pokoin-overview` (Bearer token) —
//!   price dump & auto-pricer SLOs, 24h/7d visitors/searches/UI errors,
//!   marketplace listings/sellers/orders, Postgres pool & connection health;
//! - `api_ready`: `GET {api_url}/readyz` — live edge readiness and latency;
//! - `cm_fleet`: `GET {cm_hub_url}/v1/fleet/status` (Bearer token) +
//!   `GET {cm_hub_url}/healthz` — Cardmarket scraper queue tiers, active
//!   workers, Turnstile challenge states with direct `voxl` URLs, and hub host
//!   memory/load pressure;
//! - `hosts`: Secretary's in-process `system_health` sentinel + Lucina's
//!   catalog (`/catalog/status` and `/catalog`) filtered for Pokoin hosts and
//!   services (`pi-home`, `nespc`, `p2`, `gcp-free-1`, `oracle-amd-2`, plus any
//!   host hosting a `pokoin` catalog component).
//!
//! Cached in-process for [`CACHE_FOR`] (30 s); `?fresh=1` bypasses the cache.
//! Callers arriving during a fetch wait and share it; a response where every
//! source failed is never cached. Every free-text field passes through
//! [`crate::system_overview::redact`].

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration as StdDuration, Instant};

use axum::extract::State;
use axum::routing::get;
use axum::{Extension, Json, Router};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::Identity;
use crate::error::QueryArgs;
use crate::system_overview::{redact, state_of};
use crate::AppState;

pub const CACHE_FOR: StdDuration = StdDuration::from_secs(30);
pub const POKOIN_API_TIMEOUT: StdDuration = StdDuration::from_secs(10);
pub const API_READY_TIMEOUT: StdDuration = StdDuration::from_secs(5);
pub const CM_HUB_TIMEOUT: StdDuration = StdDuration::from_secs(8);
pub const CATALOG_TIMEOUT: StdDuration = StdDuration::from_secs(12);

pub const DEFAULT_POKOIN_API_URL: &str = "https://api.pokoin.com";
pub const DEFAULT_POKOIN_CM_HUB_URL: &str = "https://relay.pokoin.com";

/// Preferred display order for Pokoin infrastructure hosts.
pub const POKOIN_HOST_ORDER: [&str; 6] = [
    "pi-home",
    "nespc",
    "p2",
    "gcp-free-1",
    "oracle-amd-2",
    "nezopt",
];

/// Configuration for the Pokoin ops dashboard sources.
/// Tokens never appear in `Debug` output.
#[derive(Clone)]
pub struct PokoinConfig {
    pub api_url: String,
    pub api_token: Option<String>,
    pub cm_hub_url: String,
    pub cm_hub_token: Option<String>,
}

impl Default for PokoinConfig {
    fn default() -> Self {
        Self {
            api_url: DEFAULT_POKOIN_API_URL.to_owned(),
            api_token: None,
            cm_hub_url: DEFAULT_POKOIN_CM_HUB_URL.to_owned(),
            cm_hub_token: None,
        }
    }
}

impl std::fmt::Debug for PokoinConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PokoinConfig")
            .field("api_url", &self.api_url)
            .field("api_token", &self.api_token.as_ref().map(|_| "<set>"))
            .field("cm_hub_url", &self.cm_hub_url)
            .field("cm_hub_token", &self.cm_hub_token.as_ref().map(|_| "<set>"))
            .finish()
    }
}

/// The last response and when it was built.
pub type Cache = tokio::sync::Mutex<Option<(Instant, Value)>>;

pub fn routes() -> Router<AppState> {
    Router::new().route("/v1/pokoin/overview", get(get_overview))
}

fn rfc(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn source_obj(ok: bool, at: Option<DateTime<Utc>>, error: Option<String>) -> Value {
    json!({
        "ok": ok,
        "at": at.map(rfc),
        "error": error.map(|e| redact(&e)),
    })
}

fn severity_rank(s: &str) -> u8 {
    match s {
        "crit" | "down" => 2,
        "warn" | "degraded" => 1,
        _ => 0,
    }
}

fn sanitize_string_field(v: Option<&Value>) -> Value {
    match v.and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => Value::String(redact(s.trim())),
        _ => Value::Null,
    }
}

fn normalize_sev(raw: &str) -> &'static str {
    match raw {
        "crit" | "down" | "broken" | "error" => "crit",
        "warn" | "degraded" => "warn",
        "ok" => "ok",
        _ => "unknown",
    }
}

#[derive(Debug, Clone)]
pub struct ReadySnapshot {
    pub ok: bool,
    pub ready: bool,
    pub latency_ms: u64,
    pub routes: Option<u64>,
    pub checks: Value,
}

#[derive(Debug, Clone)]
pub struct FleetSnapshot {
    pub status: Value,
    pub healthz: Option<Value>,
}

/// Pure merge of all fetched Pokoin sources into the canonical `/v1/pokoin/overview` JSON.
pub fn build(
    pokoin_api: &Result<Value, String>,
    api_ready: &Result<ReadySnapshot, String>,
    cm_fleet: &Result<FleetSnapshot, String>,
    sentinel: &Value,
    catalog_status: &Result<Value, String>,
    catalog_tree: &Result<Value, String>,
    now: DateTime<Utc>,
) -> Value {
    let mut attention: Vec<Value> = Vec::new();
    let mut worst: u8 = 0;

    let mut push_attention = |key: String,
                              severity: &'static str,
                              category: &'static str,
                              title: String,
                              summary: String,
                              action_url: Option<String>,
                              action_label: Option<&'static str>| {
        worst = worst.max(severity_rank(severity));
        attention.push(json!({
            "key": key,
            "severity": severity,
            "category": category,
            "title": redact(&title),
            "summary": redact(&summary),
            "action_url": action_url.map(|u| redact(&u)),
            "action_label": action_label,
        }));
    };

    // 1. Pokoin API ops overview (dumps, users, marketplace, database)
    let (release, dumps, users, marketplace, database) = match pokoin_api {
        Ok(v) => {
            let rel = v
                .get("release")
                .and_then(Value::as_str)
                .map(redact)
                .unwrap_or_else(|| "unknown".to_owned());
            let dumps_vec: Vec<Value> = v
                .get("dumps")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|d| {
                            let st = normalize_sev(
                                d.get("status").and_then(Value::as_str).unwrap_or("unknown"),
                            );
                            json!({
                                "id": d.get("id").and_then(Value::as_str).unwrap_or(""),
                                "label": redact(d.get("label").and_then(Value::as_str).unwrap_or("Dump")),
                                "status": st,
                                "rows_total": d.get("rows_total").and_then(Value::as_i64).unwrap_or(0),
                                "rows_24h": d.get("rows_24h").and_then(Value::as_i64),
                                "games_count": d.get("games_count").and_then(Value::as_i64),
                                "latest_at": d.get("latest_at").cloned().unwrap_or(Value::Null),
                                "age_secs": d.get("age_secs").and_then(Value::as_i64),
                                "sla_secs": d.get("sla_secs").and_then(Value::as_i64).unwrap_or(86_400),
                                "detail": sanitize_string_field(d.get("detail")),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            if let Some(items) = v.get("attention").and_then(Value::as_array) {
                for item in items {
                    let id = item.get("id").and_then(Value::as_str).unwrap_or("pokoin");
                    let sev = normalize_sev(
                        item.get("severity")
                            .and_then(Value::as_str)
                            .unwrap_or("warn"),
                    );
                    let title = item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("Pokoin signal");
                    let summary = item.get("summary").and_then(Value::as_str).unwrap_or("");
                    let cat = if id.starts_with("dump:") {
                        "dumps"
                    } else {
                        "users"
                    };
                    push_attention(
                        format!("pokoin:{id}"),
                        if sev == "crit" { "crit" } else { "warn" },
                        cat,
                        title.to_owned(),
                        summary.to_owned(),
                        None,
                        None,
                    );
                }
            }

            let users_val = v.get("users").cloned().unwrap_or_else(|| json!({}));
            let mkt_val = v.get("marketplace").cloned().unwrap_or_else(|| json!({}));
            let db_val = v.get("database").cloned().unwrap_or_else(|| json!({}));
            (rel, dumps_vec, users_val, mkt_val, db_val)
        }
        Err(_) => (
            "unknown".to_owned(),
            Vec::new(),
            json!({}),
            json!({}),
            json!({}),
        ),
    };

    // 2. Live API edge readiness (`/readyz`)
    let api_edge = match api_ready {
        Ok(r) => {
            if !r.ok || !r.ready {
                push_attention(
                    "edge:api_ready".to_owned(),
                    "crit",
                    "servers",
                    "Pokoin API not ready".to_owned(),
                    format!("GET /readyz returned ok={} ready={}", r.ok, r.ready),
                    None,
                    None,
                );
            } else if let Some(checks) = r.checks.as_object() {
                for (name, check) in checks {
                    let ok = check.get("ok").and_then(Value::as_bool).unwrap_or(true);
                    let role = check.get("role").and_then(Value::as_str).unwrap_or("");
                    if !ok {
                        let sev = if role == "required" { "crit" } else { "warn" };
                        push_attention(
                            format!("edge:check:{name}"),
                            sev,
                            "servers",
                            format!("API dependency {name} unhealthy"),
                            format!("Check {name} (role={role}) reported ok=false"),
                            None,
                            None,
                        );
                    }
                }
            }
            json!({
                "ok": r.ok,
                "ready": r.ready,
                "latency_ms": r.latency_ms,
                "routes": r.routes,
                "release": release,
                "checks": r.checks,
            })
        }
        Err(err) => {
            push_attention(
                "edge:api_unreachable".to_owned(),
                "crit",
                "servers",
                "Pokoin API unreachable".to_owned(),
                err.clone(),
                None,
                None,
            );
            json!({
                "ok": false,
                "ready": false,
                "latency_ms": Value::Null,
                "routes": Value::Null,
                "release": release,
                "checks": {},
            })
        }
    };

    // 3. Cardmarket Fleet Hub
    let fleet = match cm_fleet {
        Ok(f) => {
            let st = &f.status;
            let active_workers = st
                .get("active_workers")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let daily_due = st
                .pointer("/queue/daily/due")
                .and_then(Value::as_u64)
                .unwrap_or(0);

            let workers: Vec<Value> = st
                .get("workers")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .map(|w| {
                            let id = w
                                .get("worker_id")
                                .and_then(Value::as_str)
                                .unwrap_or("worker");
                            let state = w
                                .get("state")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown");
                            let voxl = w
                                .get("voxl_url")
                                .and_then(Value::as_str)
                                .filter(|s| !s.trim().is_empty())
                                .map(|s| redact(s.trim()));
                            let reason = w
                                .get("last_reason")
                                .and_then(Value::as_str)
                                .unwrap_or("");

                            if state == "challenge_waiting" {
                                push_attention(
                                    format!("fleet:challenge:{id}"),
                                    "warn",
                                    "fleet",
                                    format!("CM worker {id} waiting for Turnstile"),
                                    if reason.is_empty() {
                                        "Human verification needed to resume scraping".to_owned()
                                    } else {
                                        reason.to_owned()
                                    },
                                    voxl.clone(),
                                    voxl.as_ref().map(|_| "Open voxl"),
                                );
                            } else if state == "rate_limited" {
                                push_attention(
                                    format!("fleet:ratelimit:{id}"),
                                    "warn",
                                    "fleet",
                                    format!("CM worker {id} rate-limited"),
                                    if reason.is_empty() {
                                        "Cooling down after Cloudflare 1015 / block".to_owned()
                                    } else {
                                        reason.to_owned()
                                    },
                                    voxl.clone(),
                                    voxl.as_ref().map(|_| "Open voxl"),
                                );
                            }

                            json!({
                                "worker_id": redact(id),
                                "state": redact(state),
                                "public_ip": sanitize_string_field(w.get("public_ip")),
                                "tailscale_ip": sanitize_string_field(w.get("tailscale_ip")),
                                "voxl_url": voxl,
                                "pages_today": w.get("pages_today").and_then(Value::as_u64).unwrap_or(0),
                                "offers_written_today": w.get("offers_written_today").and_then(Value::as_u64).unwrap_or(0),
                                "challenges_today": w.get("challenges_today").and_then(Value::as_u64).unwrap_or(0),
                                "errors_today": w.get("errors_today").and_then(Value::as_u64).unwrap_or(0),
                                "last_seen": w.get("last_seen").cloned().unwrap_or(Value::Null),
                                "last_challenge_at": w.get("last_challenge_at").cloned().unwrap_or(Value::Null),
                                "last_reason": sanitize_string_field(w.get("last_reason")),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            if active_workers == 0 && daily_due > 0 && workers.is_empty() {
                push_attention(
                    "fleet:no_workers".to_owned(),
                    "warn",
                    "fleet",
                    "No Cardmarket workers active".to_owned(),
                    format!("{daily_due} daily tasks due with 0 active workers"),
                    None,
                    None,
                );
            }

            let hz = f.healthz.as_ref();
            json!({
                "ok": true,
                "started_at": st.get("started_at").cloned().unwrap_or(Value::Null),
                "active_workers": active_workers,
                "active_leases": st.get("active_leases").and_then(Value::as_u64).unwrap_or(0),
                "total_completed": st.get("total_completed").and_then(Value::as_u64).unwrap_or(0),
                "total_urgent_completed": st.get("total_urgent_completed").and_then(Value::as_u64).unwrap_or(0),
                "total_released": st.get("total_released").and_then(Value::as_u64).unwrap_or(0),
                "siblings_auto_satisfied": st.get("siblings_auto_satisfied").and_then(Value::as_u64).unwrap_or(0),
                "total_upserted": st.get("total_upserted").and_then(Value::as_u64).unwrap_or(0),
                "queue": st.get("queue").cloned().unwrap_or_else(|| json!({})),
                "workers": workers,
                "host_avail_mem_mb": hz.and_then(|h| h.get("host_avail_mem_mb")).and_then(Value::as_u64),
                "host_load_ratio": hz.and_then(|h| h.get("host_load_ratio")).and_then(Value::as_f64),
                "host_pressure": hz.and_then(|h| sanitize_string_field(h.get("host_pressure")).as_str().map(str::to_owned)),
                "live_probe_active": hz.and_then(|h| h.get("live_probe_active")).and_then(Value::as_bool).unwrap_or(false),
            })
        }
        Err(_) => json!({
            "ok": false,
            "active_workers": 0,
            "workers": [],
            "queue": {},
        }),
    };

    // 4. Hosts & Pokoin catalog services (filtered from sentinel + catalog)
    let (hosts, services) = extract_pokoin_hosts_and_services(
        sentinel,
        catalog_status.as_ref().ok(),
        catalog_tree.as_ref().ok(),
        now,
    );
    for h in &hosts {
        let id = h.get("id").and_then(Value::as_str).unwrap_or("host");
        let st = h.get("state").and_then(Value::as_str).unwrap_or("unknown");
        if st == "crit" || st == "warn" {
            let sev = if st == "crit" { "crit" } else { "warn" };
            let reason = h
                .get("findings")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("Host degraded");
            push_attention(
                format!("host:{id}"),
                sev,
                "servers",
                format!("Host {id} {st}"),
                reason.to_owned(),
                None,
                None,
            );
        }
    }
    for svc in &services {
        let id = svc.get("id").and_then(Value::as_str).unwrap_or("service");
        let name = svc.get("name").and_then(Value::as_str).unwrap_or(id);
        let st = svc
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if st == "crit" {
            push_attention(
                format!("service:{id}"),
                "crit",
                "servers",
                format!("Service {name} down"),
                svc.get("host")
                    .and_then(Value::as_str)
                    .map(|h| format!("On {h}"))
                    .unwrap_or_else(|| "Reported down by catalog".to_owned()),
                None,
                None,
            );
        }
    }

    // Sort attention: crit before warn, then stable by key.
    attention.sort_by(|a, b| {
        let sa = severity_rank(a.get("severity").and_then(Value::as_str).unwrap_or(""));
        let sb = severity_rank(b.get("severity").and_then(Value::as_str).unwrap_or(""));
        sb.cmp(&sa).then_with(|| {
            a.get("key")
                .and_then(Value::as_str)
                .cmp(&b.get("key").and_then(Value::as_str))
        })
    });

    let overall = match worst {
        2 => "crit",
        1 => "warn",
        _ => "ok",
    };

    let hosts_source_ok = !hosts.is_empty() || catalog_status.is_ok() || catalog_tree.is_ok();
    let hosts_err = if hosts_source_ok {
        None
    } else {
        catalog_status
            .as_ref()
            .err()
            .or_else(|| catalog_tree.as_ref().err())
            .cloned()
            .or_else(|| Some("no host snapshots yet".to_owned()))
    };

    let sources = json!({
        "pokoin_api": source_obj(
            pokoin_api.is_ok(),
            pokoin_api.is_ok().then_some(now),
            pokoin_api.as_ref().err().cloned(),
        ),
        "api_ready": source_obj(
            api_ready.is_ok(),
            api_ready.is_ok().then_some(now),
            api_ready.as_ref().err().cloned(),
        ),
        "cm_fleet": source_obj(
            cm_fleet.is_ok(),
            cm_fleet.is_ok().then_some(now),
            cm_fleet.as_ref().err().cloned(),
        ),
        "hosts": source_obj(
            hosts_source_ok,
            hosts_source_ok.then_some(now),
            hosts_err,
        ),
    });

    json!({
        "generated_at": rfc(now),
        "overall": overall,
        "attention_count": attention.len(),
        "sources": sources,
        "attention": attention,
        "api": api_edge,
        "dumps": dumps,
        "fleet": fleet,
        "users": users,
        "marketplace": marketplace,
        "database": database,
        "hosts": hosts,
        "services": services,
    })
}

fn is_pokoin_name(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("pokoin")
        || lower.contains("poko")
        || lower.contains("cardtrader")
        || lower.contains("cardmarket")
        || lower.contains("cm-fleet")
        || lower.contains("cm-dump")
}

/// The first check of a host's report that is not ok, the worst first.
fn first_failed_check(host: &Value) -> Option<String> {
    let checks = host.pointer("/snapshot/checks")?.as_array()?;
    let text = |c: &Value, key: &str| c.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    ["crit", "warn"].iter().find_map(|state| {
        let check = checks.iter().find(|c| text(c, "state") == *state)?;
        let (name, detail) = (text(check, "name"), text(check, "detail"));
        Some(redact(&if detail.is_empty() {
            format!("{name}: {state}")
        } else {
            format!("{name}: {detail}")
        }))
    })
}

fn extract_pokoin_hosts_and_services(
    sentinel: &Value,
    catalog_status: Option<&Value>,
    catalog_tree: Option<&Value>,
    now: DateTime<Utc>,
) -> (Vec<Value>, Vec<Value>) {
    let mut pokoin_services: Vec<Value> = Vec::new();
    let mut host_ids: BTreeSet<String> =
        POKOIN_HOST_ORDER.iter().map(|s| (*s).to_owned()).collect();

    if let Some(tree) = catalog_tree {
        if let Some(groups) = tree.get("groups").and_then(Value::as_array) {
            for g in groups {
                let g_name = g.get("name").and_then(Value::as_str).unwrap_or("");
                let g_match = is_pokoin_name(g_name);
                if let Some(projects) = g.get("projects").and_then(Value::as_array) {
                    for p in projects {
                        let p_id = p.get("id").and_then(Value::as_str).unwrap_or("");
                        let p_match = g_match || is_pokoin_name(p_id);
                        if let Some(comps) = p.get("components").and_then(Value::as_array) {
                            for c in comps {
                                let cid = c.get("id").and_then(Value::as_str).unwrap_or("");
                                let cname = c.get("name").and_then(Value::as_str).unwrap_or(cid);
                                let kind = c.get("kind").and_then(Value::as_str).unwrap_or("");
                                if kind == "repo" || kind == "host" {
                                    continue;
                                }
                                if !(p_match || is_pokoin_name(cid) || is_pokoin_name(cname)) {
                                    continue;
                                }
                                let host = c.get("host").and_then(Value::as_str);
                                if let Some(h) = host {
                                    if !h.is_empty() {
                                        host_ids.insert(h.to_owned());
                                    }
                                }
                                let eff = c
                                    .pointer("/status/effective")
                                    .and_then(Value::as_str)
                                    .unwrap_or("unknown");
                                pokoin_services.push(json!({
                                    "id": redact(cid),
                                    "name": redact(cname),
                                    "kind": redact(kind),
                                    "host": host.map(redact),
                                    "state": state_of(eff),
                                    "project": redact(p_id),
                                }));
                            }
                        }
                    }
                }
            }
        }
    }

    // Index sentinel hosts and catalog hosts by id.
    let mut sentinel_by_id: HashMap<String, &Value> = HashMap::new();
    if let Some(arr) = sentinel.get("hosts").and_then(Value::as_array) {
        for h in arr {
            if let Some(id) = h.get("host").and_then(Value::as_str) {
                sentinel_by_id.insert(id.to_owned(), h);
            }
        }
    }
    let cat_hosts = catalog_status
        .and_then(|s| s.get("hosts"))
        .or_else(|| catalog_tree.and_then(|t| t.get("hosts")))
        .and_then(Value::as_object);

    // Build ordered host list — include only hosts we actually have data for.
    let mut ordered: Vec<String> = POKOIN_HOST_ORDER
        .iter()
        .map(|s| (*s).to_owned())
        .filter(|id| {
            sentinel_by_id.contains_key(id) || cat_hosts.is_some_and(|m| m.contains_key(id))
        })
        .collect();
    for id in &host_ids {
        if !ordered.contains(id)
            && (sentinel_by_id.contains_key(id) || cat_hosts.is_some_and(|m| m.contains_key(id)))
        {
            ordered.push(id.clone());
        }
    }

    let hosts: Vec<Value> = ordered
        .into_iter()
        .map(|id| {
            let report = sentinel_by_id.get(&id).copied();
            // A report the store calls stale says how the host was, not how it is.
            let sen = report.filter(|s| s.get("stale").and_then(Value::as_bool) != Some(true));
            let report_age_secs = report
                .and_then(|s| s.get("received_at"))
                .and_then(Value::as_str)
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| (now - at.with_timezone(&Utc)).num_seconds().max(0));
            let cat = cat_hosts.and_then(|m| m.get(&id));
            let reachable = cat
                .and_then(|c| c.get("reachable"))
                .and_then(Value::as_bool)
                .or_else(|| sen.map(|_| true))
                .unwrap_or(false);
            let load = cat
                .and_then(|c| c.get("load"))
                .cloned()
                .or_else(|| {
                    sen.and_then(|s| s.pointer("/snapshot/metrics/load"))
                        .cloned()
                })
                .unwrap_or(Value::Null);
            let cpus = cat
                .and_then(|c| c.get("cpus"))
                .and_then(Value::as_u64)
                .or_else(|| {
                    sen.and_then(|s| s.pointer("/snapshot/cpus"))
                        .and_then(Value::as_u64)
                });
            let mem_used_pct = cat
                .and_then(|c| c.get("mem_used_pct"))
                .and_then(Value::as_f64)
                .or_else(|| {
                    sen.and_then(|s| s.pointer("/snapshot/metrics/mem_used_pct"))
                        .and_then(Value::as_f64)
                });
            let tctl = cat
                .and_then(|c| c.get("tctl"))
                .and_then(Value::as_f64)
                .or_else(|| {
                    sen.and_then(|s| s.pointer("/snapshot/metrics/cpu_temp_c"))
                        .and_then(Value::as_f64)
                });
            let uptime = cat
                .and_then(|c| c.get("uptime"))
                .and_then(Value::as_str)
                .map(redact);
            let disks = cat
                .and_then(|c| c.get("disks"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            let mut findings: Vec<String> = Vec::new();
            // Nothing current is known about a host that only an old report names.
            let unknown = cat.is_none() && sen.is_none();
            let mut st = match (unknown, reachable) {
                (true, _) => "unknown",
                (false, true) => "ok",
                (false, false) => "crit",
            };
            if !reachable && !unknown {
                findings.push("Host unreachable".to_owned());
            }
            if let Some(mem) = mem_used_pct {
                if mem >= 95.0 {
                    st = "crit";
                    findings.push(format!("Memory at {mem:.0}%"));
                } else if mem >= 88.0 && st == "ok" {
                    st = "warn";
                    findings.push(format!("Memory at {mem:.0}%"));
                }
            }
            if let Some(sen_state) = sen
                .and_then(|s| s.pointer("/snapshot/overall"))
                .and_then(Value::as_str)
            {
                let mapped = state_of(sen_state);
                if severity_rank(mapped) > severity_rank(st) {
                    st = mapped;
                    findings.extend(sen.and_then(first_failed_check));
                }
            }
            for d in &disks {
                if let Some(pct) = d.get("used_pct").and_then(Value::as_f64) {
                    let mount = d.get("mount").and_then(Value::as_str).unwrap_or("/");
                    if pct >= 92.0 {
                        st = "crit";
                        findings.push(format!("Disk {mount} at {pct:.0}%"));
                    } else if pct >= 85.0 && st == "ok" {
                        st = "warn";
                        findings.push(format!("Disk {mount} at {pct:.0}%"));
                    }
                }
            }

            let role = match id.as_str() {
                "pi-home" => "Primary API & CDN",
                "nespc" => "Postgres, k3s Overflow & CM Hub",
                "p2" => "Monitoring & Poko News",
                "gcp-free-1" => "CM Scraper VM (GCP)",
                "oracle-amd-2" => "CM Scraper VM (Oracle)",
                "nezopt" => "Build, Storage & Local AI",
                _ => "Pokoin Host",
            };

            json!({
                "id": id,
                "role": role,
                "state": st,
                "reachable": reachable,
                "cpus": cpus,
                "load": load,
                "mem_used_pct": mem_used_pct,
                "tctl": tctl,
                "uptime": uptime,
                "disks": disks,
                "findings": findings,
                "report_age_secs": report_age_secs,
            })
        })
        .collect();

    pokoin_services.sort_by(|a, b| {
        let sa = severity_rank(a.get("state").and_then(Value::as_str).unwrap_or(""));
        let sb = severity_rank(b.get("state").and_then(Value::as_str).unwrap_or(""));
        sb.cmp(&sa).then_with(|| {
            a.get("name")
                .and_then(Value::as_str)
                .cmp(&b.get("name").and_then(Value::as_str))
        })
    });

    (hosts, pokoin_services)
}

/// Every source failed (such a response is never cached).
pub fn all_failed(v: &Value) -> bool {
    v["sources"]
        .as_object()
        .is_some_and(|m| m.values().all(|s| s["ok"] == false))
}

// -- fetching --------------------------------------------------------------------------

async fn fetch_pokoin_api(
    client: &reqwest::Client,
    cfg: &PokoinConfig,
    fresh: bool,
) -> Result<Value, String> {
    let token = cfg
        .api_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "SECRETARY_POKOIN_API_TOKEN_FILE not configured".to_owned())?;
    let base = cfg.api_url.trim_end_matches('/');
    let url = if fresh {
        format!("{base}/api/ops/pokoin-overview?fresh=1")
    } else {
        format!("{base}/api/ops/pokoin-overview")
    };
    let resp = client
        .get(&url)
        .bearer_auth(token)
        .timeout(POKOIN_API_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("Pokoin API unreachable: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("Pokoin API answered HTTP {}", status.as_u16()));
    }
    resp.json::<Value>()
        .await
        .map_err(|e| format!("Pokoin API invalid JSON: {e}"))
}

async fn fetch_api_ready(
    client: &reqwest::Client,
    cfg: &PokoinConfig,
) -> Result<ReadySnapshot, String> {
    let url = format!("{}/readyz", cfg.api_url.trim_end_matches('/'));
    let started = Instant::now();
    let resp = client
        .get(&url)
        .timeout(API_READY_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("API /readyz unreachable: {e}"))?;
    let latency_ms = started.elapsed().as_millis() as u64;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("API /readyz invalid JSON (HTTP {}): {e}", status.as_u16()))?;
    Ok(ReadySnapshot {
        ok: status.is_success() && body.get("ok").and_then(Value::as_bool).unwrap_or(false),
        ready: body.get("ready").and_then(Value::as_bool).unwrap_or(false),
        latency_ms,
        routes: body.get("routes").and_then(Value::as_u64),
        checks: body.get("checks").cloned().unwrap_or_else(|| json!({})),
    })
}

async fn fetch_cm_fleet(
    client: &reqwest::Client,
    cfg: &PokoinConfig,
) -> Result<FleetSnapshot, String> {
    let token = cfg
        .cm_hub_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "SECRETARY_POKOIN_CM_HUB_TOKEN_FILE not configured".to_owned())?;
    let base = cfg.cm_hub_url.trim_end_matches('/');
    let status_fut = async {
        let resp = client
            .get(format!("{base}/v1/fleet/status"))
            .bearer_auth(token)
            .timeout(CM_HUB_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("CM Hub unreachable: {e}"))?;
        let code = resp.status();
        if !code.is_success() {
            return Err(format!("CM Hub answered HTTP {}", code.as_u16()));
        }
        resp.json::<Value>()
            .await
            .map_err(|e| format!("CM Hub invalid JSON: {e}"))
    };
    let healthz_fut = async {
        let resp = client
            .get(format!("{base}/healthz"))
            .timeout(StdDuration::from_secs(4))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<Value>().await.ok()
    };
    let (status_res, healthz) = tokio::join!(status_fut, healthz_fut);
    Ok(FleetSnapshot {
        status: status_res?,
        healthz,
    })
}

async fn fetch_catalog(st: &AppState, path: &str, origin: &str) -> Result<Value, String> {
    let agents = st.agents.as_ref().ok_or("Lucina is not configured")?;
    let v = agents.get_json(path, origin, CATALOG_TIMEOUT).await?;
    if !v.is_object() {
        return Err("agentd sent no catalog object".into());
    }
    Ok(v)
}

pub async fn fetch(st: &AppState, device_id: &str, fresh: bool, now: DateTime<Utc>) -> Value {
    let origin = format!("device:{device_id}");
    let sentinel = st.system_health.view(now);
    let (pokoin_api, api_ready, cm_fleet, cat_status, cat_tree) = tokio::join!(
        fetch_pokoin_api(&st.pokoin_http, &st.pokoin, fresh),
        fetch_api_ready(&st.pokoin_http, &st.pokoin),
        fetch_cm_fleet(&st.pokoin_http, &st.pokoin),
        fetch_catalog(st, "/catalog/status", &origin),
        fetch_catalog(st, "/catalog", &origin),
    );
    build(
        &pokoin_api,
        &api_ready,
        &cm_fleet,
        &sentinel,
        &cat_status,
        &cat_tree,
        now,
    )
}

#[derive(Deserialize, Default)]
struct OverviewQuery {
    fresh: Option<String>,
}

async fn get_overview(
    State(st): State<AppState>,
    Extension(ident): Extension<Identity>,
    QueryArgs(q): QueryArgs<OverviewQuery>,
) -> Json<Value> {
    let asked = Instant::now();
    let fresh = matches!(q.fresh.as_deref(), Some("1" | "true"));
    let mut cache = st.pokoin_overview.lock().await;
    if let Some((at, v)) = cache.as_ref() {
        if *at >= asked || (!fresh && at.elapsed() < CACHE_FOR) {
            return Json(v.clone());
        }
    }
    let v = fetch(&st, &ident.device_id, fresh, Utc::now()).await;
    if !all_failed(&v) {
        *cache = Some((Instant::now(), v.clone()));
    }
    Json(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-30T18:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn healthy_sources_produce_ok_overview_and_redact_secrets() {
        let api = Ok(json!({
            "release": "abc1234",
            "dumps": [{
                "id": "cardtrader_facet_prices",
                "label": "CardTrader Facet Prices",
                "status": "ok",
                "rows_total": 2_500_000,
                "games_count": 16,
                "latest_at": "2026-12-30T04:34:00Z",
                "age_secs": 3600,
                "sla_secs": 108_000
            }],
            "attention": [],
            "users": {"sessions_24h": 42, "searches_24h": 120, "ui_errors_24h": 2},
            "marketplace": {"active_listings": 14_715, "active_sellers": 6},
            "database": {"pg_active_connections": 2, "pg_max_connections": 200}
        }));
        let ready = Ok(ReadySnapshot {
            ok: true,
            ready: true,
            latency_ms: 48,
            routes: Some(171),
            checks: json!({"postgres": {"ok": true, "role": "required"}}),
        });
        let fleet = Ok(FleetSnapshot {
            status: json!({
                "active_workers": 2,
                "total_completed": 500,
                "queue": {"daily": {"total": 1123, "due": 400, "leased": 3}},
                "workers": [{
                    "worker_id": "nespc",
                    "state": "active",
                    "public_ip": "1.2.3.4",
                    "voxl_url": "https://getsecretary.tech/v1/voxl/nespc/",
                    "pages_today": 250,
                    "offers_written_today": 4000,
                    "challenges_today": 0,
                    "errors_today": 0,
                    "last_reason": "Bearer supersecretvalue"
                }]
            }),
            healthz: Some(json!({"host_avail_mem_mb": 9800, "host_load_ratio": 0.25})),
        });
        let cat_status = Ok(json!({
            "hosts": {
                "pi-home": {"reachable": true, "cpus": 4, "load": [0.3, 0.2, 0.1], "mem_used_pct": 42.0},
                "nespc": {"reachable": true, "cpus": 12, "load": [0.8, 0.7, 0.6], "mem_used_pct": 51.0}
            }
        }));
        let v = build(
            &api,
            &ready,
            &fleet,
            &json!({"hosts": []}),
            &cat_status,
            &Ok(json!({"groups": []})),
            now(),
        );
        assert_eq!(v["overall"], "ok");
        assert_eq!(v["attention_count"], 0);
        assert_eq!(v["api"]["latency_ms"], 48);
        assert_eq!(v["hosts"].as_array().unwrap().len(), 2);
        assert_eq!(v["hosts"][0]["id"], "pi-home");
        assert!(!v.to_string().contains("supersecretvalue"));
        assert!(!all_failed(&v));
    }

    #[test]
    fn challenge_worker_and_stale_dump_surface_attention_with_voxl_action() {
        let api = Ok(json!({
            "release": "abc1234",
            "dumps": [{
                "id": "cardmarket_offer_minimums",
                "label": "Cardmarket Offer Minimums",
                "status": "warn",
                "rows_total": 2_100_000,
                "age_secs": 95_000,
                "sla_secs": 86_400
            }],
            "attention": [{
                "id": "dump:cardmarket_offer_minimums",
                "severity": "warn",
                "title": "Cardmarket Offer Minimums stale",
                "summary": "Last update 26.4h ago (SLO 24h)"
            }],
            "users": {},
            "marketplace": {},
            "database": {}
        }));
        let ready = Ok(ReadySnapshot {
            ok: true,
            ready: true,
            latency_ms: 55,
            routes: Some(171),
            checks: json!({}),
        });
        let fleet = Ok(FleetSnapshot {
            status: json!({
                "active_workers": 0,
                "queue": {"daily": {"total": 1123, "due": 1123, "leased": 0}},
                "workers": [{
                    "worker_id": "nespc",
                    "state": "challenge_waiting",
                    "voxl_url": "https://getsecretary.tech/v1/voxl/nespc/",
                    "last_reason": "Just a moment..."
                }]
            }),
            healthz: None,
        });
        let v = build(
            &api,
            &ready,
            &fleet,
            &json!({"hosts": []}),
            &Err("off".into()),
            &Err("off".into()),
            now(),
        );
        assert_eq!(v["overall"], "warn");
        assert_eq!(v["attention_count"], 2);
        let challenge = v["attention"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["key"] == "fleet:challenge:nespc")
            .unwrap();
        assert_eq!(
            challenge["action_url"],
            "https://getsecretary.tech/v1/voxl/nespc/"
        );
        assert_eq!(challenge["action_label"], "Open voxl");
    }

    fn hosts_with(report: Value, catalog: Value) -> Value {
        let down = || Err("off".to_owned());
        build(
            &down(),
            &Err("off".to_owned()),
            &Err("off".to_owned()),
            &json!({"hosts": [report], "events": []}),
            &Ok(json!({"hosts": catalog})),
            &down(),
            now(),
        )
    }

    fn report(minutes_ago: i64, stale: bool) -> Value {
        json!({
            "host": "nespc",
            "received_at": rfc(now() - chrono::Duration::minutes(minutes_ago)),
            "stale": stale,
            "snapshot": {
                "overall": "crit",
                "metrics": {"load": [1.0, 1.0, 1.0], "mem_used_pct": 97.0, "cpu_temp_c": 50.0},
                "checks": [
                    {"name": "disk", "state": "warn", "detail": "86%"},
                    {"name": "unit x", "state": "crit", "detail": "failed"},
                ],
            },
        })
    }

    fn host_attention(v: &Value) -> Vec<String> {
        v["attention"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["key"].as_str().unwrap().starts_with("host:"))
            .map(|a| a["summary"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn an_old_report_says_nothing_about_a_host_today() {
        let healthy = json!({"nespc": {"reachable": true, "mem_used_pct": 40.0}});
        let v = hosts_with(report(30 * 60, true), healthy);
        assert_eq!(v["hosts"][0]["state"], "ok");
        assert_eq!(v["hosts"][0]["report_age_secs"], 30 * 3600);
        assert!(host_attention(&v).is_empty());

        let v = hosts_with(report(30 * 60, true), json!({}));
        assert_eq!(v["hosts"][0]["state"], "unknown");
        assert_eq!(v["hosts"][0]["mem_used_pct"], Value::Null);
        assert!(host_attention(&v).is_empty());
    }

    #[test]
    fn a_current_report_names_what_failed() {
        let healthy = json!({"nespc": {"reachable": true, "mem_used_pct": 40.0}});
        let v = hosts_with(report(5, false), healthy);
        assert_eq!(v["hosts"][0]["state"], "crit");
        assert_eq!(host_attention(&v), ["unit x: failed"]);
        assert_eq!(v["hosts"][0]["report_age_secs"], 300);
    }

    #[test]
    fn all_failed_detects_total_outage() {
        let v = build(
            &Err("down".into()),
            &Err("down".into()),
            &Err("down".into()),
            &json!({}),
            &Err("down".into()),
            &Err("down".into()),
            now(),
        );
        assert!(all_failed(&v));
        assert_eq!(v["overall"], "crit");
    }
}
