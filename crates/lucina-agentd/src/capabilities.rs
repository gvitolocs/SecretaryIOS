//! What the daemon can do right now: `GET /capabilities`.
//!
//! The answer names every provider the owner might expect — the ones agentd registered and the
//! ones whose binary is missing — each with its availability, its breaker and its models; the
//! lanes and chains from the lane config; the hosts runs may land on; the create caps in force;
//! and the browser research tool. The pieces that are pure decisions (availability from an
//! installed binary, a tripped breaker and a concurrency count) live here so they are tested
//! without a daemon; [`crate::manager::Manager::capabilities`] gathers the live data and feeds
//! [`build`].

use serde_json::{json, Value};

/// The provider named as the default, and the order that settles a tie of `auto`: what it picks is
/// decided by what is left right now ([`crate::router`]).
pub const DEFAULT_PROVIDER: &str = "qoder";
pub const AUTO_ORDER: [&str; 4] = ["qoder", "antigravity", "opencode", "claude"];
/// The aliases `auto` and `qwen` resolve to, as the answer spells them.
pub const ALIASES: [(&str, &str); 2] = [
    (
        "auto",
        "the free agent with quota to spare, else claude haiku",
    ),
    ("qwen", "lucinacode"),
];

/// A provider the owner might expect, whether or not its binary is installed.
#[derive(Debug, Clone)]
pub struct KnownProvider {
    pub id: &'static str,
    pub label: &'static str,
    /// Whether agentd can talk MCP to it (`false` for `zcode` and `pi`).
    pub mcp_supported: bool,
    /// The concurrency the host allows for it (`None`: no per-provider cap).
    pub max_concurrent: Option<usize>,
}

/// The providers a fresh install is expected to know about, in the order the answer lists them.
pub const KNOWN: &[KnownProvider] = &[
    KnownProvider {
        id: "qoder",
        label: "Qoder",
        mcp_supported: true,
        max_concurrent: None,
    },
    KnownProvider {
        id: "lucinacode",
        label: "Lucina Code (Qwen)",
        mcp_supported: true,
        max_concurrent: None,
    },
    KnownProvider {
        id: "codex",
        label: "Codex",
        mcp_supported: true,
        max_concurrent: None,
    },
    KnownProvider {
        id: "claude",
        label: "Claude Code",
        mcp_supported: true,
        max_concurrent: None,
    },
    KnownProvider {
        id: "opencode",
        label: "OpenCode",
        mcp_supported: true,
        max_concurrent: None,
    },
    KnownProvider {
        id: "cursor",
        label: "Cursor",
        mcp_supported: true,
        max_concurrent: None,
    },
    KnownProvider {
        id: "copilot",
        label: "Copilot",
        mcp_supported: true,
        max_concurrent: None,
    },
    KnownProvider {
        id: "mistral",
        label: "Mistral",
        mcp_supported: true,
        max_concurrent: None,
    },
    KnownProvider {
        id: "vibe",
        label: "Vibe",
        mcp_supported: true,
        max_concurrent: None,
    },
    KnownProvider {
        id: "zcode",
        label: "ZCode",
        mcp_supported: false,
        max_concurrent: None,
    },
    KnownProvider {
        id: "pi",
        label: "Pi",
        mcp_supported: false,
        max_concurrent: None,
    },
    KnownProvider {
        id: "control",
        label: "Lucina Control",
        mcp_supported: true,
        max_concurrent: None,
    },
];

/// One provider's tripped breaker, as the answer spells it.
#[derive(Debug, Clone)]
pub struct TripCap {
    pub reason: String,
    pub detail: String,
    pub since: String,
    pub until: Option<String>,
}

/// One provider as the answer spells it.
#[derive(Debug, Clone)]
pub struct ProviderCap {
    pub id: String,
    pub label: String,
    /// Whether the binary is installed (agentd registered a provider for it).
    pub installed: bool,
    pub executable_path: Option<String>,
    pub mcp_supported: bool,
    pub active_agents: usize,
    pub max_concurrent: Option<usize>,
    pub trip: Option<TripCap>,
    /// `Some(online)`: a remote host's reachability decides availability instead of a binary.
    pub remote_online: Option<bool>,
    pub models: Vec<String>,
}

/// A lane as the answer spells it.
#[derive(Debug, Clone)]
pub struct LaneCap {
    pub name: String,
    pub kind: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub exclusive: bool,
    pub max_concurrent: Option<usize>,
    pub status: String,
    pub cooldown_until: Option<String>,
    pub cooldown_reason: Option<String>,
}

/// A host as the answer spells it.
#[derive(Debug, Clone)]
pub struct HostCap {
    pub name: String,
    pub role: String,
    pub status: String,
    pub online: bool,
    pub runs: usize,
    pub max_runs: usize,
    pub tools: Vec<String>,
}

/// The caps in force, and how many agents are live now.
#[derive(Debug, Clone)]
pub struct Limits {
    pub max_agents_per_caller: usize,
    pub max_queued_per_caller: usize,
    pub max_agents_host: usize,
    pub max_creates_per_minute: usize,
    pub qwen_max_concurrent: usize,
    pub qoder_max_concurrent: usize,
    pub active_agents: usize,
    pub queued_agents: usize,
    pub lane_light_slots: usize,
    pub lane_build_slots: usize,
}

/// Whether a tripped breaker's reason maps to an availability status.
pub fn breaker_availability(trip: &TripCap) -> &'static str {
    let detail = trip.detail.to_ascii_lowercase();
    if trip.reason.eq_ignore_ascii_case("quota") {
        "quota_exhausted"
    } else if trip.reason.eq_ignore_ascii_case("auth")
        || trip.reason.eq_ignore_ascii_case("authentication")
        || detail.contains("auth")
        || detail.contains("login")
        || detail.contains("logged in")
        || detail.contains("unauthori")
        || detail.contains("key")
        || detail.contains("token")
        || detail.contains("credential")
    {
        "auth_failed"
    } else {
        "temporarily_unavailable"
    }
}

/// The availability status of a provider, from what is installed, its breaker, whether it talks
/// MCP, and how many agents it runs against its cap. A remote host's reachability decides instead
/// of a binary.
pub fn availability_status(p: &ProviderCap) -> (&'static str, Option<String>) {
    if let Some(online) = p.remote_online {
        return if online {
            ("remote_host", None)
        } else {
            (
                "temporarily_unavailable",
                Some("the host did not answer".into()),
            )
        };
    }
    if !p.installed {
        return (
            "missing_executable",
            Some("the executable is not installed".into()),
        );
    }
    if let Some(t) = &p.trip {
        let status = breaker_availability(t);
        return (
            status,
            Some(if t.detail.is_empty() {
                t.reason.clone()
            } else {
                t.detail.clone()
            }),
        );
    }
    if !p.mcp_supported {
        return ("unsupported", Some("the provider does not talk MCP".into()));
    }
    if let Some(max) = p.max_concurrent {
        if max > 0 && p.active_agents >= max {
            return ("busy", Some(format!("runs {}/{}", p.active_agents, max)));
        }
    }
    ("available", None)
}

/// The breaker as the answer spells it.
pub fn breaker_state(trip: Option<&TripCap>) -> Value {
    match trip {
        None => json!({"state": "closed"}),
        Some(t) => {
            let mut v =
                json!({"state": "open", "reason": t.reason, "detail": t.detail, "since": t.since});
            if let Some(u) = &t.until {
                v["until"] = json!(u);
            }
            v
        }
    }
}

fn provider_json(p: &ProviderCap) -> Value {
    let (status, reason) = availability_status(p);
    let mut v = json!({
        "id": p.id,
        "label": p.label,
        "availabilityStatus": status,
        "mcpSupported": p.mcp_supported,
        "activeAgents": p.active_agents,
        "models": p.models,
        "breaker": breaker_state(p.trip.as_ref()),
    });
    v["reason"] = match &reason {
        Some(r) => json!(r),
        None => Value::Null,
    };
    v["executablePath"] = match &p.executable_path {
        Some(e) => json!(e),
        None => Value::Null,
    };
    v["maxConcurrent"] = match p.max_concurrent {
        Some(m) => json!(m),
        None => Value::Null,
    };
    v
}

/// The whole `GET /capabilities` answer.
pub fn build(
    providers: &[ProviderCap],
    lanes: &[LaneCap],
    chains: &Value,
    hosts: &[HostCap],
    limits: &Limits,
    browser_available: bool,
) -> Value {
    let mut aliases = serde_json::Map::new();
    for &(k, v) in ALIASES.iter() {
        aliases.insert(k.to_string(), Value::String(v.to_string()));
    }
    json!({
        "defaultProvider": DEFAULT_PROVIDER,
        "autoOrder": AUTO_ORDER,
        "aliases": Value::Object(aliases),
        "providers": providers.iter().map(provider_json).collect::<Vec<_>>(),
        "lanes": lanes.iter().map(|l| json!({
            "name": l.name,
            "kind": l.kind,
            "model": l.model,
            "provider": l.provider,
            "exclusive": l.exclusive,
            "maxConcurrent": l.max_concurrent,
            "status": l.status,
            "cooldownUntil": l.cooldown_until,
            "cooldownReason": l.cooldown_reason,
        })).collect::<Vec<_>>(),
        "chains": chains,
        "hosts": hosts.iter().map(|h| json!({
            "name": h.name,
            "role": h.role,
            "status": h.status,
            "online": h.online,
            "runs": h.runs,
            "maxRuns": h.max_runs,
            "tools": h.tools,
        })).collect::<Vec<_>>(),
        "limits": json!({
            "maxAgentsPerCaller": limits.max_agents_per_caller,
            "maxQueuedPerCaller": limits.max_queued_per_caller,
            "maxAgentsHost": limits.max_agents_host,
            "maxCreatesPerMinute": limits.max_creates_per_minute,
            "qwenMaxConcurrent": limits.qwen_max_concurrent,
            "qoderMaxConcurrent": limits.qoder_max_concurrent,
            "activeAgents": limits.active_agents,
            "queuedAgents": limits.queued_agents,
            "laneLightSlots": limits.lane_light_slots,
            "laneBuildSlots": limits.lane_build_slots,
        }),
        "browser": {
            "available": browser_available,
            "engine": "LucinaNet (tetris)",
            "howToEnable": "Set browser=true in agent_run to attach the lucina-browser MCP tool backed by LucinaNet on tetris.",
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(
        installed: bool,
        trip: Option<TripCap>,
        mcp: bool,
        active: usize,
        max: Option<usize>,
    ) -> ProviderCap {
        ProviderCap {
            id: "qoder".into(),
            label: "Qoder".into(),
            installed,
            executable_path: installed.then(|| "/usr/bin/qodercli".to_string()),
            mcp_supported: mcp,
            active_agents: active,
            max_concurrent: max,
            trip,
            remote_online: None,
            models: vec!["efficient".into()],
        }
    }

    #[test]
    fn a_missing_binary_is_missing_executable() {
        let p = cap(false, None, true, 0, None);
        assert_eq!(availability_status(&p).0, "missing_executable");
    }

    #[test]
    fn a_tripped_breaker_maps_its_reason() {
        let quota = TripCap {
            reason: "quota".into(),
            detail: "weekly limit".into(),
            since: "s".into(),
            until: None,
        };
        assert_eq!(breaker_availability(&quota), "quota_exhausted");
        let auth = TripCap {
            reason: "failed".into(),
            detail: "not logged in".into(),
            since: "s".into(),
            until: None,
        };
        assert_eq!(breaker_availability(&auth), "auth_failed");
        // The breaker's own reason string, spelled out (LA-C156, N5): an empty detail must not
        // hide it.
        let authn = TripCap {
            reason: "authentication".into(),
            detail: String::new(),
            since: "s".into(),
            until: None,
        };
        assert_eq!(breaker_availability(&authn), "auth_failed");
        let other = TripCap {
            reason: "server".into(),
            detail: "503".into(),
            since: "s".into(),
            until: None,
        };
        assert_eq!(breaker_availability(&other), "temporarily_unavailable");
        let p = cap(true, Some(quota), true, 0, None);
        assert_eq!(availability_status(&p).0, "quota_exhausted");
    }

    #[test]
    fn a_provider_that_does_not_talk_mcp_is_unsupported_when_healthy() {
        let p = cap(true, None, false, 0, None);
        assert_eq!(availability_status(&p).0, "unsupported");
    }

    #[test]
    fn at_the_concurrency_cap_it_is_busy() {
        let p = cap(true, None, true, 1, Some(1));
        assert_eq!(availability_status(&p).0, "busy");
        let under = cap(true, None, true, 0, Some(8));
        assert_eq!(availability_status(&under).0, "available");
    }

    #[test]
    fn a_remote_host_is_available_or_unavailable_by_reachability() {
        let mut p = cap(true, None, true, 0, None);
        p.remote_online = Some(true);
        assert_eq!(availability_status(&p).0, "remote_host");
        p.remote_online = Some(false);
        assert_eq!(availability_status(&p).0, "temporarily_unavailable");
    }

    #[test]
    fn the_breaker_spells_open_and_closed() {
        assert_eq!(breaker_state(None), json!({"state": "closed"}));
        let t = TripCap {
            reason: "quota".into(),
            detail: "d".into(),
            since: "2026-01-01T00:00:00Z".into(),
            until: Some("2026-01-02T00:00:00Z".into()),
        };
        let v = breaker_state(Some(&t));
        assert_eq!(v["state"], "open");
        assert_eq!(v["until"], "2026-01-02T00:00:00Z");
    }

    #[test]
    fn the_answer_names_the_defaults_and_the_browser() {
        let v = build(
            &[],
            &[],
            &json!({}),
            &[],
            &Limits {
                max_agents_per_caller: 8,
                max_queued_per_caller: 64,
                max_agents_host: 16,
                max_creates_per_minute: 60,
                qwen_max_concurrent: 1,
                qoder_max_concurrent: 8,
                active_agents: 0,
                queued_agents: 0,
                lane_light_slots: 0,
                lane_build_slots: 0,
            },
            true,
        );
        assert_eq!(v["defaultProvider"], "qoder");
        assert_eq!(v["autoOrder"], json!(AUTO_ORDER));
        assert!(
            !AUTO_ORDER.contains(&"lucinacode"),
            "nothing waits for the local model"
        );
        assert_eq!(v["aliases"]["qwen"], "lucinacode");
        assert_eq!(v["browser"]["available"], true);
        assert_eq!(v["limits"]["maxAgentsPerCaller"], 8);
    }
}
