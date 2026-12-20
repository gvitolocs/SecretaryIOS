//! Who is calling the daemon, for permission answers and external requests.
//!
//! Every connection records the peer's pid (`SO_PEERCRED` on the unix socket). A
//! caller is an [`Origin::Agent`] when it descends from a provider process agentd
//! launched: one of its ancestors, its process group or its session is a provider's
//! pid (providers run as their own group leaders). An agent can't answer its own
//! permission request with `lagent permit allow`, whatever header it sends.
//!
//! This is best-effort while agents run as the owner's uid: a process that
//! double-forks out of its session escapes the check. The fix is the separate agents
//! uid (design, Security requirement 6), which can't open the 0600 socket at all.
//!
//! Otherwise the `X-Lucina-Origin` header names the origin: `device:<id>` (set by
//! secretary-server for the owner's devices), `mcp[:<token id>]`, `service:<name>` (a
//! service secretary-server vouches for: it may only create external permission
//! requests, see [`requester`]), or nothing / `local` for `lagent` on the host.
//! Loopback TCP callers are [`Origin::Unknown`]: they can read, never answer.

use std::collections::HashSet;

use axum::extract::connect_info::Connected;
use axum::http::HeaderMap;
use axum::serve::IncomingStream;
use lucina_agents::external::valid_device_id;
use lucina_agents::permission_gate::Origin;
use tokio::net::{TcpListener, UnixListener};

pub const ORIGIN_HEADER: &str = "x-lucina-origin";
/// What an MCP caller says about its delegation depth (`0` or `1`), forwarded by
/// secretary-server. The owner's own clients are at 0.
pub const DEPTH_HEADER: &str = "x-lucina-delegation-depth";

#[derive(Debug, Clone, Copy, Default)]
pub struct Peer {
    pub pid: Option<i32>,
    pub unix: bool,
}

impl Connected<IncomingStream<'_, UnixListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, UnixListener>) -> Self {
        let pid = stream
            .io()
            .peer_cred()
            .ok()
            .and_then(|c| c.pid())
            .filter(|p| *p > 0);
        Peer { pid, unix: true }
    }
}

impl Connected<IncomingStream<'_, TcpListener>> for Peer {
    fn connect_info(_: IncomingStream<'_, TcpListener>) -> Self {
        Peer {
            pid: None,
            unix: false,
        }
    }
}

/// `(ppid, pgrp, session)` from `/proc/<pid>/stat`.
fn stat_ids(pid: i32) -> Option<(i32, i32, i32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut f = stat[stat.rfind(')')? + 2..].split(' ');
    let _state = f.next()?;
    let ppid = f.next()?.parse().ok()?;
    let pgrp = f.next()?.parse().ok()?;
    let session = f.next()?.parse().ok()?;
    Some((ppid, pgrp, session))
}

/// Whether `pid` runs under one of `providers` (ancestor, process group or session).
pub fn descends_from(pid: i32, providers: &HashSet<u32>) -> bool {
    provider_of(pid, providers).is_some()
}

/// The provider (or terminal) process `pid` runs under (the nearest one: the process
/// itself, then its group or session, then its ancestors').
pub fn provider_of(pid: i32, providers: &HashSet<u32>) -> Option<u32> {
    if providers.is_empty() {
        return None;
    }
    let hit = |p: i32| (p > 0 && providers.contains(&(p as u32))).then_some(p as u32);
    let mut current = pid;
    for _ in 0..64 {
        if let Some(p) = hit(current) {
            return Some(p);
        }
        let (ppid, pgrp, session) = stat_ids(current)?;
        if let Some(p) = hit(pgrp).or_else(|| hit(session)) {
            return Some(p);
        }
        if ppid <= 1 {
            return None;
        }
        current = ppid;
    }
    None
}

/// The agent a provider process runs for: the `LUCINA_AGENT_ID` agentd put in its
/// environment at launch (`/proc/<pid>/environ` is the launch environment, which the
/// agent's own commands can't change).
pub fn agent_of(provider_pid: u32) -> Option<String> {
    let env = std::fs::read(format!("/proc/{provider_pid}/environ")).ok()?;
    env.split(|b| *b == 0)
        .find_map(|kv| kv.strip_prefix(b"LUCINA_AGENT_ID="))
        .map(|v| String::from_utf8_lossy(v).to_string())
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 64
                && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// The origin of a request (see the module docs).
pub fn origin(peer: &Peer, headers: &HeaderMap, providers: &HashSet<u32>) -> Origin {
    if !peer.unix {
        return Origin::Unknown;
    }
    let Some(pid) = peer.pid else {
        return Origin::Unknown;
    };
    if descends_from(pid, providers) {
        return Origin::Agent;
    }
    let header = headers
        .get(ORIGIN_HEADER)
        .map(|v| v.to_str().unwrap_or("?"));
    match header {
        None | Some("local") => Origin::Local,
        Some("mcp") => Origin::Mcp,
        Some(h) if h.starts_with("mcp:") => Origin::Mcp,
        Some(h) if h.strip_prefix("device:").is_some_and(valid_device_id) => Origin::OwnerDevice,
        // Lucina's own chat and jobs talk to the daemon as this service. Other
        // `service:*` names stay Unknown: the Infisical broker may only ask.
        Some("service:lucina") => Origin::Service,
        Some(_) => Origin::Unknown,
    }
}

/// Whether an MCP caller may start something. It says its delegation depth in
/// [`DEPTH_HEADER`]; only depth 0 (the owner's own ChatGPT, no agent in between) may.
/// A missing header counts as 0 — secretary-server always forwards one for MCP, and a
/// caller that claims nothing but is MCP is the owner's direct client. Anything else,
/// including an unreadable value, is refused: fail closed.
pub fn mcp_may_start(headers: &HeaderMap) -> bool {
    match headers.get(DEPTH_HEADER).and_then(|v| v.to_str().ok()) {
        None => true,
        Some(v) => v.trim() == "0",
    }
}

/// The owner device calling (`device:<id>`), when the origin is [`Origin::OwnerDevice`].
pub fn device(origin: Origin, headers: &HeaderMap) -> Option<String> {
    if origin != Origin::OwnerDevice {
        return None;
    }
    let h = headers.get(ORIGIN_HEADER)?.to_str().ok()?;
    h.strip_prefix("device:")
        .filter(|d| valid_device_id(d))
        .map(str::to_string)
}

/// A service secretary-server vouches for (`service:<name>`, the Infisical broker).
fn service(headers: &HeaderMap) -> bool {
    headers
        .get(ORIGIN_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("service:"))
        .is_some_and(|n| {
            (1..=40).contains(&n.len())
                && n.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// The origin for creating an external permission request: a `service:<name>` caller
/// counts as [`Origin::Local`] here and nowhere else (it can ask the owner, never
/// answer).
pub fn requester(peer: &Peer, headers: &HeaderMap, providers: &HashSet<u32>) -> Origin {
    match origin(peer, headers, providers) {
        Origin::Unknown if peer.unix && peer.pid.is_some() && service(headers) => Origin::Local,
        o => o,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        let me = Peer {
            pid: Some(std::process::id() as i32),
            unix: true,
        };
        let none = HashSet::new();
        let mut h = HeaderMap::new();
        assert_eq!(origin(&me, &h, &none), Origin::Local);
        h.insert(ORIGIN_HEADER, "mcp:hermes".parse().unwrap());
        assert_eq!(origin(&me, &h, &none), Origin::Mcp);
        h.insert(ORIGIN_HEADER, "device:dev_1".parse().unwrap());
        assert_eq!(origin(&me, &h, &none), Origin::OwnerDevice);
        assert_eq!(device(Origin::OwnerDevice, &h).as_deref(), Some("dev_1"));
        assert_eq!(device(Origin::Mcp, &h), None);
        h.insert(ORIGIN_HEADER, "device:".parse().unwrap());
        assert_eq!(origin(&me, &h, &none), Origin::Unknown);
        h.insert(ORIGIN_HEADER, "device:a/b".parse().unwrap());
        assert_eq!(origin(&me, &h, &none), Origin::Unknown);
        // A service may ask (requester), never answer (origin).
        h.insert(ORIGIN_HEADER, "service:lucina".parse().unwrap());
        assert_eq!(origin(&me, &h, &none), Origin::Service);
        h.insert(ORIGIN_HEADER, "service:infisical-broker".parse().unwrap());
        assert_eq!(origin(&me, &h, &none), Origin::Unknown);
        assert_eq!(requester(&me, &h, &none), Origin::Local);
        assert_eq!(
            requester(
                &Peer {
                    pid: None,
                    unix: false
                },
                &h,
                &none
            ),
            Origin::Unknown
        );
        h.insert(ORIGIN_HEADER, "service:Bad Name".parse().unwrap());
        assert_eq!(requester(&me, &h, &none), Origin::Unknown);
        h.insert(ORIGIN_HEADER, "device:dev_1".parse().unwrap());
        assert_eq!(
            origin(
                &Peer {
                    pid: None,
                    unix: false
                },
                &HeaderMap::new(),
                &none
            ),
            Origin::Unknown
        );
        // This test process runs under its own parent: as a "provider", it is an agent.
        let parent = stat_ids(std::process::id() as i32).unwrap().0 as u32;
        let providers: HashSet<u32> = [parent].into();
        assert_eq!(origin(&me, &h, &providers), Origin::Agent);
    }

    #[test]
    fn only_a_depth_0_mcp_caller_may_start() {
        let mut h = HeaderMap::new();
        assert!(mcp_may_start(&h));
        h.insert(DEPTH_HEADER, "0".parse().unwrap());
        assert!(mcp_may_start(&h));
        h.insert(DEPTH_HEADER, "1".parse().unwrap());
        assert!(!mcp_may_start(&h));
        h.insert(DEPTH_HEADER, "zero".parse().unwrap());
        assert!(!mcp_may_start(&h));
    }
}
