//! The owner-written config of `secret_deliver`: the fixed list of targets, his daily devices and the per-caller
//! card setting. Read from `LUCINA_SECRET_DELIVER_CONFIG` (default `<data_dir>/secret-deliver.toml`) when the
//! server starts. No tool or route writes it; a caller never names anything outside it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lucina_secrets::SecretRef;
use serde::Deserialize;

use super::decide;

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
    /// The Mac receiver's id: ssh's `HostKeyAlias`, so the pinned `known_hosts` line is keyed by it, not by the
    /// tailnet IP of the moment.
    pub receiver_id: String,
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
    /// `[mcp] assertion_public_key`: secretary-server's key for delivery assertions. Without it no request can be
    /// verified as an authenticated MCP one, so every caller needs a card (or is refused when it claims to be MCP).
    pub assertion_key: Option<[u8; 32]>,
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
    get("LUCINA_SECRET_DELIVER_CONFIG")
        .map(|p| PathBuf::from(p.trim()))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| data_dir.join("secret-deliver.toml"))
}

/// Read the file. `Ok(None)`: there is none, so the feature is off.
pub fn load(path: &Path) -> Result<Option<DeliverConfig>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {}", path.display(), e.kind())),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    tailscale: Option<PathBuf>,
    ssh: RawSsh,
    #[serde(default)]
    cards: BTreeMap<String, bool>,
    mcp: Option<RawMcp>,
    #[serde(default)]
    device: Vec<RawDevice>,
    #[serde(default)]
    target: Vec<RawTarget>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcp {
    assertion_public_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSsh {
    binary: Option<PathBuf>,
    user: String,
    deliver_key: PathBuf,
    known_hosts: PathBuf,
    receiver_id: String,
    connect_timeout_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDevice {
    name: String,
    node_id: String,
    proof: Proof,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTarget {
    id: String,
    label: String,
    kind: String,
    device: String,
    #[serde(default)]
    allowed_refs: Vec<String>,
    #[serde(default)]
    sealed_reason: String,
}

/// `n` + letters and digits + `CNTRL`: the stable node ID, not a name or an address.
fn node_id_ok(s: &str) -> bool {
    s.len() >= 10
        && s.len() <= 64
        && s.starts_with('n')
        && s.ends_with("CNTRL")
        && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn id_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Parse and check. `Err` names the field; the server then runs with `secret_deliver` off.
pub fn parse(text: &str) -> Result<DeliverConfig, String> {
    let raw: RawFile =
        toml::from_str(text).map_err(|e| format!("secret-deliver config: {}", e.message()))?;
    let mut mcp_secrets_needs_card = true;
    for (who, needs) in &raw.cards {
        if who != "mcp+secrets" {
            return Err(format!("cards: only \"mcp+secrets\" can be set, not {who:?}: everyone else always needs a card"));
        }
        mcp_secrets_needs_card = *needs;
    }
    let mut devices: Vec<Device> = Vec::new();
    for d in raw.device {
        if !id_ok(&d.name) {
            return Err(format!(
                "device {:?}: name must be lowercase letters, digits and -",
                d.name
            ));
        }
        if !node_id_ok(&d.node_id) {
            return Err(format!("device {}: node_id must be the Tailscale stable node ID (n…CNTRL), never a name or an address", d.name));
        }
        if devices
            .iter()
            .any(|x| x.name == d.name || x.node_id == d.node_id)
        {
            return Err(format!("device {}: listed twice", d.name));
        }
        devices.push(Device {
            name: d.name,
            node_id: d.node_id,
            proof: d.proof,
        });
    }
    if devices.is_empty() {
        return Err("device: at least one daily device is needed for the presence gate".into());
    }
    let mut targets: Vec<Target> = Vec::new();
    for t in raw.target {
        if !id_ok(&t.id) {
            return Err(format!(
                "target {:?}: id must be lowercase letters, digits and -",
                t.id
            ));
        }
        if targets.iter().any(|x| x.id == t.id) {
            return Err(format!("target {}: listed twice", t.id));
        }
        if !decide::kind_allowed(&t.kind) {
            return Err(format!("target {}: kind {:?} is refused: only kinds an agent cannot read back are allowed ({})", t.id, t.kind, decide::SEALED_KINDS.join(", ")));
        }
        if t.label.trim().is_empty() {
            return Err(format!("target {}: label is empty", t.id));
        }
        if t.sealed_reason.trim().is_empty() {
            return Err(format!(
                "target {}: sealed_reason is empty: say why an agent cannot read it back",
                t.id
            ));
        }
        match devices.iter().find(|d| d.name == t.device) {
            None => {
                return Err(format!(
                    "target {}: device {:?} is not listed",
                    t.id, t.device
                ))
            }
            Some(d) if d.proof != Proof::Receiver => {
                return Err(format!(
                "target {}: device {} has no receiver (its proof is a ping), so it cannot receive",
                t.id, d.name
            ))
            }
            Some(_) => {}
        }
        if t.allowed_refs.is_empty() {
            return Err(format!("target {}: allowed_refs is empty", t.id));
        }
        let mut allowed = Vec::new();
        for r in &t.allowed_refs {
            let parsed = SecretRef::parse(r).map_err(|_| format!("target {}: allowed_refs has a bad ref (expected secret://<project>/<env>/<path>#<KEY>)", t.id))?;
            if !allowed.contains(&parsed) {
                allowed.push(parsed);
            }
        }
        targets.push(Target {
            id: t.id,
            label: t.label.trim().to_owned(),
            kind: t.kind,
            device: t.device,
            allowed,
            sealed_reason: t.sealed_reason.trim().to_owned(),
        });
    }
    let assertion_key = raw
        .mcp
        .map(|m| {
            lucina_assertion::public_key_from_base64(&m.assertion_public_key)
                .map_err(|e| format!("mcp: {e}"))
        })
        .transpose()?;
    let ssh = raw.ssh;
    if ssh.user.trim().is_empty() || ssh.user.contains(|c: char| c.is_whitespace() || c == '@') {
        return Err("ssh: user is empty or has a space or @".into());
    }
    if !id_ok(&ssh.receiver_id) {
        return Err(
            "ssh: receiver_id (the known_hosts alias) must be lowercase letters, digits and -"
                .into(),
        );
    }
    Ok(DeliverConfig {
        tailscale: raw
            .tailscale
            .unwrap_or_else(|| PathBuf::from("/usr/bin/tailscale")),
        ssh: Ssh {
            binary: ssh.binary.unwrap_or_else(|| PathBuf::from("/usr/bin/ssh")),
            user: ssh.user,
            deliver_key: ssh.deliver_key,
            known_hosts: ssh.known_hosts,
            receiver_id: ssh.receiver_id,
            connect_timeout_secs: ssh.connect_timeout_secs.unwrap_or(8).clamp(1, 30),
        },
        devices,
        targets,
        mcp_secrets_needs_card,
        assertion_key,
    })
}

#[cfg(test)]
pub(crate) const EXAMPLE: &str = r#"
tailscale = "/usr/bin/tailscale"

[ssh]
binary = "/usr/bin/ssh"
user = "giuseppe"
deliver_key = "/home/nez/.config/lucina/deliver_ed25519"
known_hosts = "/home/nez/.config/lucina/deliver_known_hosts"
receiver_id = "mac-receiver"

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
    fn the_shipped_example_loads_and_sets_only_mcp_secrets_free() {
        let c = parse(include_str!(
            "../../../../deploy/lucina-rs/secret-deliver.example.toml"
        ))
        .unwrap();
        assert!(!c.mcp_secrets_needs_card);
        assert_eq!(
            c.devices
                .iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>(),
            ["mac", "iphone", "juno"]
        );
    }

    #[test]
    fn the_assertion_key_is_read_and_must_be_32_bytes_of_base64() {
        let key = "6kpsY+KcUgq+9VB7Ey7F+ZVHdq6+vnuSQh7qaRRG0iw=";
        let with = |k: &str| {
            with(
                "[cards]",
                &format!("[mcp]\nassertion_public_key = \"{k}\"\n\n[cards]"),
            )
        };
        let c = parse(&with(key)).unwrap();
        assert_eq!(c.assertion_key.map(|k| k[0]), Some(0xea));
        assert!(parse(EXAMPLE).unwrap().assertion_key.is_none());
        for bad in ["", "AAAA", "not base64!"] {
            assert!(parse(&with(bad)).is_err(), "{bad:?}");
        }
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
        for kind in [
            "clipboard",
            "file",
            "env_file",
            "macos_clipboard",
            "anything",
        ] {
            let err = parse(&with(
                "kind = \"macos_vpn_shared_secret\"",
                &format!("kind = \"{kind}\""),
            ))
            .unwrap_err();
            assert!(err.contains("kind"), "{kind}: {err}");
        }
    }

    #[test]
    fn a_target_without_allowed_refs_is_refused() {
        let err = parse(&with(
            "allowed_refs = [\"secret://personal/prod#VODAFONE_SALERNO_L2TP_PSK\"]",
            "allowed_refs = []",
        ))
        .unwrap_err();
        assert!(err.contains("allowed_refs"), "{err}");
        let err = parse(&with(
            "allowed_refs = [\"secret://personal/prod#VODAFONE_SALERNO_L2TP_PSK\"]",
            "",
        ))
        .unwrap_err();
        assert!(err.contains("allowed_refs"), "{err}");
    }

    #[test]
    fn a_ref_that_is_not_a_ref_is_refused() {
        assert!(parse(&with(
            "secret://personal/prod#VODAFONE_SALERNO_L2TP_PSK",
            "personal/prod/VODAFONE"
        ))
        .is_err());
    }

    #[test]
    fn an_unknown_device_is_refused() {
        let err = parse(&with(
            "device = \"mac\"\nallowed_refs = [\"secret://personal/prod#VODAFONE",
            "device = \"ipad\"\nallowed_refs = [\"secret://personal/prod#VODAFONE",
        ))
        .unwrap_err();
        assert!(err.contains("device"), "{err}");
    }

    #[test]
    fn a_target_on_a_device_that_cannot_receive_is_refused() {
        let err = parse(&with(
            "device = \"mac\"\nallowed_refs = [\"secret://personal/prod#VODAFONE",
            "device = \"iphone\"\nallowed_refs = [\"secret://personal/prod#VODAFONE",
        ))
        .unwrap_err();
        assert!(err.contains("receiver"), "{err}");
    }

    #[test]
    fn a_target_must_say_why_it_is_sealed() {
        assert!(parse(&with(
            "sealed_reason = \"stored in the macOS System keychain, where no agent can read it\"",
            "sealed_reason = \" \""
        ))
        .is_err());
    }

    #[test]
    fn devices_are_pinned_by_node_id_only() {
        assert!(parse(&with("nMpNyhesGB21CNTRL", "100.64.0.7")).is_err());
        assert!(parse(&with("nMpNyhesGB21CNTRL", "giuseppe-mac")).is_err());
        assert!(
            parse(&with("nMpNyhesGB21CNTRL", "n2Jo8XKcGa11CNTRL")).is_err(),
            "one node twice"
        );
    }

    #[test]
    fn only_mcp_with_secrets_may_skip_the_card() {
        assert!(parse(&with("\"mcp+secrets\" = false", "\"chat\" = false")).is_err());
        assert!(parse(&with(
            "\"mcp+secrets\" = false",
            "\"telegram\" = false\n\"mcp+secrets\" = false"
        ))
        .is_err());
        // no setting at all: a card for everyone
        assert!(
            parse(&with("[cards]\n\"mcp+secrets\" = false\n", ""))
                .unwrap()
                .mcp_secrets_needs_card
        );
        assert!(
            parse(&with("\"mcp+secrets\" = false", "\"mcp+secrets\" = true"))
                .unwrap()
                .mcp_secrets_needs_card
        );
    }

    #[test]
    fn a_duplicate_target_id_and_unknown_fields_are_refused() {
        assert!(parse(&with(
            "id = \"canary-vpn\"",
            "id = \"vpn-vodafone-salerno-l2tp\""
        ))
        .is_err());
        assert!(parse(&with(
            "sealed_reason = \"a test item",
            "readable = true\nsealed_reason = \"a test item"
        ))
        .is_err());
    }

    #[test]
    fn the_config_path_comes_from_the_env_or_the_data_dir() {
        let none = |_: &str| None;
        assert_eq!(
            config_path(&none, Path::new("/d")),
            PathBuf::from("/d/secret-deliver.toml")
        );
        let set = |k: &str| (k == "LUCINA_SECRET_DELIVER_CONFIG").then(|| " /x/y.toml ".to_owned());
        assert_eq!(
            config_path(&set, Path::new("/d")),
            PathBuf::from("/x/y.toml")
        );
    }
}

#[cfg(test)]
mod receiver_id_tests {
    use super::*;

    #[test]
    fn the_receiver_id_is_required_and_is_a_plain_alias() {
        assert_eq!(parse(EXAMPLE).unwrap().ssh.receiver_id, "mac-receiver");
        assert!(parse(&EXAMPLE.replacen("receiver_id = \"mac-receiver\"\n", "", 1)).is_err());
        for bad in ["", "100.64.0.7", "Mac Receiver", "mac@x"] {
            let text = EXAMPLE.replacen("\"mac-receiver\"", &format!("{bad:?}"), 1);
            assert!(parse(&text).is_err(), "{bad:?}");
        }
    }
}
