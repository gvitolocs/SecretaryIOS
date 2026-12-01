//! The owner-written config of `secret_deliver`: the fixed list of targets, his daily devices and the per-caller
//! card setting. Read from `LUCINA_SECRET_DELIVER_CONFIG` (default `<data_dir>/secret-deliver.toml`) when the
//! server starts. No tool or route writes it; a caller never names anything outside it.

use std::path::{Path, PathBuf};

use lucina_secrets::SecretRef;
use serde::Deserialize;

/// How a pinned device proves itself right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proof {
    /// The Mac receiver's `hello` through SSH with the pinned host key.
    Receiver,
    /// `tailscale ping -c 1`: a WireGuard node-key proof.
    Ping,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    /// Tailscale STABLE node ID (`ID` in `tailscale status --json`), never a name or an address.
    pub node_id: String,
    pub proof: Proof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub id: String,
    pub label: String,
    pub kind: String,
    /// The device that receives it (a `Proof::Receiver` device).
    pub device: String,
    /// The EXACT refs it may receive.
    pub allowed: Vec<SecretRef>,
    /// Why an agent cannot read it back from there.
    pub sealed_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ssh {
    pub binary: PathBuf,
    pub user: String,
    pub deliver_key: PathBuf,
    pub known_hosts: PathBuf,
    pub connect_timeout_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverConfig {
    pub tailscale: PathBuf,
    pub ssh: Ssh,
    pub devices: Vec<Device>,
    pub targets: Vec<Target>,
    /// Whether a request through the authenticated MCP with capability `secrets` needs a card.
    pub mcp_secrets_needs_card: bool,
}

impl DeliverConfig {
    pub fn target(&self, id: &str) -> Option<&Target> {
        self.targets.iter().find(|t| t.id == id)
    }
    pub fn device(&self, name: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.name == name)
    }
}

pub fn config_path(get: &impl Fn(&str) -> Option<String>, data_dir: &Path) -> PathBuf {
    let _ = (get, data_dir);
    PathBuf::new()
}

/// Parse and check. `Err` names the field; the server then runs with `secret_deliver` off.
pub fn parse(text: &str) -> Result<DeliverConfig, String> {
    let _ = text;
    Err("not written".into())
}

#[cfg(test)]
pub(crate) const EXAMPLE: &str = r#"
tailscale = "/usr/bin/tailscale"

[ssh]
binary = "/usr/bin/ssh"
user = "giuseppe"
deliver_key = "/home/nez/.config/lucina/deliver_ed25519"
known_hosts = "/home/nez/.config/lucina/deliver_known_hosts"

[cards]
"mcp+secrets" = false

[[device]]
name = "mac"
node_id = "nMpNyhesGB21CNTRL"
proof = "receiver"

[[device]]
name = "iphone"
node_id = "n2Jo8XKcGa11CNTRL"
proof = "ping"

[[device]]
name = "juno"
node_id = "nVnaJjNDrh11CNTRL"
proof = "ping"

[[target]]
id = "vpn-vodafone-salerno-l2tp"
label = "Vodafone Salerno L2TP VPN on your Mac"
kind = "macos_vpn_shared_secret"
device = "mac"
allowed_refs = ["secret://personal/prod#VODAFONE_SALERNO_L2TP_PSK"]
sealed_reason = "stored in the macOS System keychain, where no agent can read it"

[[target]]
id = "canary-vpn"
label = "Canary item (test)"
kind = "macos_vpn_shared_secret_canary"
device = "mac"
allowed_refs = ["secret://personal/prod#CANARY_PSK"]
sealed_reason = "a test item in the System keychain"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn with(from: &str, to: &str) -> String {
        assert!(EXAMPLE.contains(from), "{from}");
        EXAMPLE.replacen(from, to, 1)
    }

    #[test]
    fn the_example_loads() {
        let c = parse(EXAMPLE).unwrap();
        assert_eq!(c.devices.len(), 3);
        assert_eq!(c.targets.len(), 2);
        assert!(!c.mcp_secrets_needs_card);
        assert_eq!(c.device("mac").unwrap().node_id, "nMpNyhesGB21CNTRL");
        assert_eq!(c.target("canary-vpn").unwrap().allowed[0].key, "CANARY_PSK");
        assert_eq!(c.ssh.connect_timeout_secs, 8);
    }

    #[test]
    fn a_readable_target_kind_cannot_be_listed() {
        for kind in ["clipboard", "file", "env_file", "macos_clipboard", "anything"] {
            let err = parse(&with("kind = \"macos_vpn_shared_secret\"", &format!("kind = \"{kind}\""))).unwrap_err();
            assert!(err.contains("kind"), "{kind}: {err}");
        }
    }

    #[test]
    fn a_target_without_allowed_refs_is_refused() {
        let err = parse(&with("allowed_refs = [\"secret://personal/prod#VODAFONE_SALERNO_L2TP_PSK\"]", "allowed_refs = []")).unwrap_err();
        assert!(err.contains("allowed_refs"), "{err}");
        let err = parse(&with("allowed_refs = [\"secret://personal/prod#VODAFONE_SALERNO_L2TP_PSK\"]", "")).unwrap_err();
        assert!(err.contains("allowed_refs"), "{err}");
    }

    #[test]
    fn a_ref_that_is_not_a_ref_is_refused() {
        assert!(parse(&with("secret://personal/prod#VODAFONE_SALERNO_L2TP_PSK", "personal/prod/VODAFONE")).is_err());
    }

    #[test]
    fn an_unknown_device_is_refused() {
        let err = parse(&with("device = \"mac\"\nallowed_refs = [\"secret://personal/prod#VODAFONE", "device = \"ipad\"\nallowed_refs = [\"secret://personal/prod#VODAFONE")).unwrap_err();
        assert!(err.contains("device"), "{err}");
    }

    #[test]
    fn a_target_on_a_device_that_cannot_receive_is_refused() {
        let err = parse(&with("device = \"mac\"\nallowed_refs = [\"secret://personal/prod#VODAFONE", "device = \"iphone\"\nallowed_refs = [\"secret://personal/prod#VODAFONE")).unwrap_err();
        assert!(err.contains("receiver"), "{err}");
    }

    #[test]
    fn a_target_must_say_why_it_is_sealed() {
        assert!(parse(&with("sealed_reason = \"stored in the macOS System keychain, where no agent can read it\"", "sealed_reason = \" \"")).is_err());
    }

    #[test]
    fn devices_are_pinned_by_node_id_only() {
        assert!(parse(&with("nMpNyhesGB21CNTRL", "100.64.0.7")).is_err());
        assert!(parse(&with("nMpNyhesGB21CNTRL", "giuseppe-mac")).is_err());
        assert!(parse(&with("nMpNyhesGB21CNTRL", "n2Jo8XKcGa11CNTRL")).is_err(), "one node twice");
    }

    #[test]
    fn only_mcp_with_secrets_may_skip_the_card() {
        assert!(parse(&with("\"mcp+secrets\" = false", "\"chat\" = false")).is_err());
        assert!(parse(&with("\"mcp+secrets\" = false", "\"telegram\" = false\n\"mcp+secrets\" = false")).is_err());
        // no setting at all: a card for everyone
        assert!(parse(&with("[cards]\n\"mcp+secrets\" = false\n", "")).unwrap().mcp_secrets_needs_card);
        assert!(parse(&with("\"mcp+secrets\" = false", "\"mcp+secrets\" = true")).unwrap().mcp_secrets_needs_card);
    }

    #[test]
    fn a_duplicate_target_id_and_unknown_fields_are_refused() {
        assert!(parse(&with("id = \"canary-vpn\"", "id = \"vpn-vodafone-salerno-l2tp\"")).is_err());
        assert!(parse(&with("sealed_reason = \"a test item", "readable = true\nsealed_reason = \"a test item")).is_err());
    }

    #[test]
    fn the_config_path_comes_from_the_env_or_the_data_dir() {
        let none = |_: &str| None;
        assert_eq!(config_path(&none, Path::new("/d")), PathBuf::from("/d/secret-deliver.toml"));
        let set = |k: &str| (k == "LUCINA_SECRET_DELIVER_CONFIG").then(|| " /x/y.toml ".to_owned());
        assert_eq!(config_path(&set, Path::new("/d")), PathBuf::from("/x/y.toml"));
    }
}
