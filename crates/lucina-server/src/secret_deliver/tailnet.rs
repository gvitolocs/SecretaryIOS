//! What `tailscale` says about the owner's devices. The presence decision itself is pure
//! ([`super::decide::presence_decision`]); this file only observes: `tailscale status --json` for who is online and
//! at which address, `tailscale ping -c 1` for the WireGuard node-key proof. Fixed argv, no secret, empty environment.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

/// A peer as `tailscale status --json` lists it (`.Peer[]`), by its STABLE node ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub id: String,
    pub online: bool,
    /// The first IPv4 of `TailscaleIPs`.
    pub ip: Option<String>,
}

#[async_trait::async_trait]
pub trait Tailnet: Send + Sync {
    /// Every peer, or why the tailnet cannot be read.
    async fn peers(&self) -> Result<Vec<Peer>, String>;
    /// `tailscale ping -c 1 --timeout 3s <ip>` exits 0 and prints a `pong from` line.
    async fn ping(&self, ip: &str) -> bool;
}

/// `.Peer` is an object keyed by node key in Tailscale's output; an array is read the same way.
pub fn parse_status(json: &str) -> Result<Vec<Peer>, String> {
    let v: Value =
        serde_json::from_str(json).map_err(|_| "tailscale status is not JSON".to_owned())?;
    let root = v.as_object().ok_or("tailscale status is not an object")?;
    let items: Vec<&Value> = match root.get("Peer") {
        Some(Value::Object(m)) => m.values().collect(),
        Some(Value::Array(a)) => a.iter().collect(),
        _ => Vec::new(),
    };
    Ok(items
        .into_iter()
        .filter_map(|p| {
            let id = p["ID"].as_str()?.to_owned();
            let ip = p["TailscaleIPs"]
                .as_array()
                .and_then(|ips| {
                    ips.iter()
                        .filter_map(Value::as_str)
                        .find(|s| s.parse::<Ipv4Addr>().is_ok())
                })
                .map(str::to_owned);
            Some(Peer {
                id,
                online: p["Online"].as_bool() == Some(true),
                ip,
            })
        })
        .collect())
}

/// The ping proof: exit 0 and a line with `pong from`.
pub fn pong(exit_ok: bool, stdout: &str) -> bool {
    exit_ok && stdout.lines().any(|l| l.contains("pong from"))
}

pub struct TailscaleCli {
    pub binary: PathBuf,
}

const STATUS_WAIT: Duration = Duration::from_secs(10);
const PING_WAIT: Duration = Duration::from_secs(8);

/// Run it with an empty environment and no stdin; `None` when it cannot start or is too slow.
async fn run(binary: &PathBuf, args: &[&str], wait: Duration) -> Option<(bool, String)> {
    let mut cmd = tokio::process::Command::new(binary);
    cmd.args(args)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(wait, cmd.output()).await.ok()?.ok()?;
    Some((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

#[async_trait::async_trait]
impl Tailnet for TailscaleCli {
    async fn peers(&self) -> Result<Vec<Peer>, String> {
        match run(&self.binary, &["status", "--json"], STATUS_WAIT).await {
            Some((true, out)) => parse_status(&out),
            _ => Err("tailscale did not answer".into()),
        }
    }
    async fn ping(&self, ip: &str) -> bool {
        if ip.parse::<Ipv4Addr>().is_err() {
            return false;
        }
        match run(
            &self.binary,
            &["ping", "-c", "1", "--timeout", "3s", ip],
            PING_WAIT,
        )
        .await
        {
            Some((ok, out)) => pong(ok, &out),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = r#"{
      "Version": "1.80.0",
      "Self": {"ID": "nSelfNezopt11CNTRL", "Online": true, "TailscaleIPs": ["100.64.0.1"]},
      "Peer": {
        "nodekey:aaa": {"ID": "nMpNyhesGB21CNTRL", "HostName": "mac", "Online": true, "TailscaleIPs": ["fd7a:115c:a1e0::1", "100.64.0.7"]},
        "nodekey:bbb": {"ID": "n2Jo8XKcGa11CNTRL", "Online": false, "TailscaleIPs": ["100.64.0.8"]},
        "nodekey:ccc": {"ID": "nVnaJjNDrh11CNTRL", "Online": true, "TailscaleIPs": ["fd7a:115c:a1e0::3"]},
        "nodekey:ddd": {"HostName": "no id", "Online": true}
      }
    }"#;

    #[test]
    fn peers_are_read_by_stable_id_with_the_first_ipv4() {
        let mut peers = parse_status(STATUS).unwrap();
        peers.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(
            peers,
            vec![
                Peer {
                    id: "n2Jo8XKcGa11CNTRL".into(),
                    online: false,
                    ip: Some("100.64.0.8".into())
                },
                Peer {
                    id: "nMpNyhesGB21CNTRL".into(),
                    online: true,
                    ip: Some("100.64.0.7".into())
                },
                Peer {
                    id: "nVnaJjNDrh11CNTRL".into(),
                    online: true,
                    ip: None
                },
            ]
        );
    }

    #[test]
    fn an_array_of_peers_and_a_missing_online_flag() {
        let p = parse_status(
            r#"{"Peer": [{"ID": "nAAAAAAAAAA11CNTRL", "TailscaleIPs": ["100.1.2.3"]}]}"#,
        )
        .unwrap();
        assert_eq!(
            p,
            vec![Peer {
                id: "nAAAAAAAAAA11CNTRL".into(),
                online: false,
                ip: Some("100.1.2.3".into())
            }]
        );
        assert_eq!(parse_status(r#"{"Self": {}}"#).unwrap(), vec![]);
        assert!(parse_status("not json").is_err());
        assert!(parse_status("[]").is_err());
    }

    #[test]
    fn a_pong_needs_exit_zero_and_the_pong_line() {
        assert!(pong(
            true,
            "pong from mac (100.64.0.7) via DERP(fra) in 31ms\n"
        ));
        assert!(!pong(
            false,
            "pong from mac (100.64.0.7) via 1.2.3.4:41641 in 4ms\n"
        ));
        assert!(!pong(true, "no reply\n"));
        assert!(!pong(true, ""));
    }
}
