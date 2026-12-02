//! The decisions of `secret_deliver`, as pure functions: observations in, an answer out. No I/O, no clock, no
//! secret. Each one is meant for a Verus kernel in the shape of `verification/verus/secret_source_path.rs`
//! (readable-kind check, approval check, presence decision, resolve-by-name, target precondition).

use lucina_secrets::SecretRef;

/// The only target kinds. Each one is sealed: an agent cannot read the value back from where it lands.
pub const SEALED_KINDS: &[&str] = &["macos_vpn_shared_secret", "macos_vpn_shared_secret_canary"];

/// Is this a kind the config may list? `clipboard`, `file`, `env_file` and anything else is readable: refused.
pub fn kind_allowed(kind: &str) -> bool {
    SEALED_KINDS.contains(&kind)
}

/// Does this delivery need the owner's one-use card? Only a caller that came through the authenticated MCP and
/// carries `secrets` may skip it, and only when the config says so (`mcp_secrets_needs_card == false`).
pub fn card_needed(
    caller_kind: &str,
    capabilities: &[String],
    mcp_secrets_needs_card: bool,
) -> bool {
    let skips = caller_kind == "mcp"
        && capabilities.iter().any(|c| c == "secrets")
        && !mcp_secrets_needs_card;
    !skips
}

/// What became of the card, as far as the server could tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardState {
    /// No card was asked for.
    None,
    /// Approved by the owner for exactly this request, verified and spent now.
    Approved,
    /// Approved, but the grant was for another action or payload (another request or target).
    WrongRequest,
    /// Approved, but the grant had run out.
    Expired,
    /// The grant was already used.
    Replayed,
    Denied,
    /// Asked, no answer yet.
    Waiting,
    /// The approval service could not be reached or answered badly.
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    Go,
    /// Not yet: the card is open.
    Wait,
    Stop(&'static str),
}

/// May the delivery go ahead as far as approval goes? Fails closed: a card is needed and anything but a verified,
/// fresh, unspent grant for this very request stops it.
pub fn approval_decision(needs_card: bool, card: CardState) -> Approval {
    match card {
        CardState::Approved => Approval::Go,
        CardState::None if needs_card => Approval::Stop("a card is needed"),
        CardState::None => Approval::Go,
        CardState::Waiting => Approval::Wait,
        CardState::WrongRequest => Approval::Stop("the approval was for another request"),
        CardState::Expired => Approval::Stop("the card expired"),
        CardState::Replayed => Approval::Stop("that card was already used"),
        CardState::Denied => Approval::Stop("Giuseppe said no"),
        CardState::Unavailable => Approval::Stop("the approval service is unreachable"),
    }
}

/// One pinned device, as observed this moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceObs {
    pub name: String,
    pub online: bool,
    /// The proof (receiver hello, or a WireGuard pong) succeeded just now. Not tried counts as false.
    pub proven: bool,
}

/// At least one daily device is online AND proved itself right now. Returns the first such device's name.
pub fn presence_decision(devices: &[DeviceObs]) -> Result<String, &'static str> {
    devices
        .iter()
        .find(|d| d.online && d.proven)
        .map(|d| d.name.clone())
        .ok_or("none of your devices is online and proving itself right now")
}

/// What the Mac receiver says about the console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Console {
    Unlocked,
    Locked,
    NoUser,
}

/// The target's own precondition for a Mac target.
pub fn console_decision(c: Console) -> Result<(), &'static str> {
    match c {
        Console::Unlocked => Ok(()),
        Console::Locked => Err("your Mac is locked"),
        Console::NoUser => Err("nobody is logged in on your Mac"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// Not one of the target's allowed refs.
    NotAllowed,
    /// More than one allowed ref has that key: name the project.
    Ambiguous,
}

/// Which allowed ref does the request name? `name` is a key (`VODAFONE_SALERNO_L2TP_PSK`) or a whole ref. A
/// project, environment or path narrows it. Nothing outside `allowed` is ever returned, and nothing is listed.
pub fn resolve_ref(
    allowed: &[SecretRef],
    name: &str,
    project: Option<&str>,
    environment: Option<&str>,
    path: Option<&str>,
) -> Result<SecretRef, ResolveError> {
    let folder = path.map(|p| format!("/{}", p.trim_matches('/')));
    let whole = name.trim().starts_with(SecretRef::SCHEME);
    let mut found = allowed.iter().filter(|r| {
        let named = if whole {
            r.to_string() == name.trim()
        } else {
            r.key == name
        };
        named
            && project.is_none_or(|p| r.project == p)
            && environment.is_none_or(|e| r.environment == e)
            && folder.as_deref().is_none_or(|f| r.path == f)
    });
    match (found.next(), found.next()) {
        (None, _) => Err(ResolveError::NotAllowed),
        (Some(r), None) => Ok(r.clone()),
        (Some(_), Some(_)) => Err(ResolveError::Ambiguous),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> SecretRef {
        SecretRef::parse(s).unwrap()
    }

    fn caps(c: &[&str]) -> Vec<String> {
        c.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_sealed_kinds_are_allowed() {
        for k in SEALED_KINDS {
            assert!(kind_allowed(k));
        }
        for k in [
            "clipboard",
            "file",
            "env_file",
            "macos_clipboard",
            "",
            "MACOS_VPN_SHARED_SECRET",
            "macos_vpn_shared_secret ",
        ] {
            assert!(!kind_allowed(k), "{k:?}");
        }
    }

    #[test]
    fn a_card_is_skipped_only_for_mcp_with_secrets_when_the_config_says_so() {
        assert!(!card_needed("mcp", &caps(&["secrets"]), false));
        assert!(card_needed("mcp", &caps(&["secrets"]), true));
        assert!(card_needed("mcp", &caps(&["notes"]), false));
        assert!(card_needed("mcp", &[], false));
        for kind in ["chat", "telegram", "web", "MCP", "", "mcp+secrets"] {
            assert!(card_needed(kind, &caps(&["secrets"]), false), "{kind}");
        }
        assert!(card_needed("mcp", &caps(&["Secrets"]), false));
        assert!(card_needed("mcp", &caps(&["secrets_read"]), false));
    }

    #[test]
    fn approval_fails_closed() {
        assert_eq!(approval_decision(false, CardState::None), Approval::Go);
        assert_eq!(approval_decision(true, CardState::Approved), Approval::Go);
        assert_eq!(
            approval_decision(true, CardState::None),
            Approval::Stop("a card is needed")
        );
        assert_eq!(approval_decision(true, CardState::Waiting), Approval::Wait);
        for c in [
            CardState::WrongRequest,
            CardState::Expired,
            CardState::Replayed,
            CardState::Denied,
            CardState::Unavailable,
        ] {
            assert!(
                matches!(approval_decision(true, c), Approval::Stop(_)),
                "{c:?}"
            );
        }
        // No card needed: whatever the card state says, the decision does not depend on it, but a
        // card that was asked and denied still stops.
        assert!(matches!(
            approval_decision(false, CardState::Denied),
            Approval::Stop(_)
        ));
    }

    fn dev(name: &str, online: bool, proven: bool) -> DeviceObs {
        DeviceObs {
            name: name.into(),
            online,
            proven,
        }
    }

    #[test]
    fn presence_needs_one_online_and_proven_device() {
        assert!(presence_decision(&[]).is_err());
        assert!(presence_decision(&[
            dev("mac", false, false),
            dev("iphone", false, false),
            dev("juno", false, false)
        ])
        .is_err());
        assert_eq!(
            presence_decision(&[
                dev("mac", false, false),
                dev("iphone", true, true),
                dev("juno", false, false)
            ]),
            Ok("iphone".to_owned())
        );
        // online but the proof failed: does not count
        assert!(presence_decision(&[dev("mac", true, false), dev("iphone", true, false)]).is_err());
        // proven but not online (a stale proof) does not count
        assert!(presence_decision(&[dev("mac", false, true)]).is_err());
        assert_eq!(
            presence_decision(&[dev("mac", true, true), dev("iphone", true, true)]),
            Ok("mac".to_owned())
        );
    }

    #[test]
    fn console_must_be_unlocked() {
        assert_eq!(console_decision(Console::Unlocked), Ok(()));
        assert_eq!(console_decision(Console::Locked), Err("your Mac is locked"));
        assert_eq!(
            console_decision(Console::NoUser),
            Err("nobody is logged in on your Mac")
        );
    }

    #[test]
    fn resolve_by_name() {
        let psk = r("secret://personal/prod#VODAFONE_SALERNO_L2TP_PSK");
        let other = r("secret://personal/prod#OTHER");
        let allowed = [psk.clone(), other.clone()];
        assert_eq!(
            resolve_ref(&allowed, "VODAFONE_SALERNO_L2TP_PSK", None, None, None),
            Ok(psk.clone())
        );
        assert_eq!(
            resolve_ref(&allowed, "secret://personal/prod#OTHER", None, None, None),
            Ok(other)
        );
        // not in the target's refs
        assert_eq!(
            resolve_ref(&allowed, "GITHUB_TOKEN", None, None, None),
            Err(ResolveError::NotAllowed)
        );
        assert_eq!(
            resolve_ref(
                &allowed,
                "secret://personal/prod#GITHUB_TOKEN",
                None,
                None,
                None
            ),
            Err(ResolveError::NotAllowed)
        );
        // a project the ref isn't in
        assert_eq!(
            resolve_ref(&allowed, "OTHER", Some("work"), None, None),
            Err(ResolveError::NotAllowed)
        );
        assert_eq!(
            resolve_ref(&allowed, "OTHER", Some("personal"), Some("prod"), Some("/")),
            Ok(r("secret://personal/prod#OTHER"))
        );
        // case matters, a prefix is not a name
        assert_eq!(
            resolve_ref(&allowed, "other", None, None, None),
            Err(ResolveError::NotAllowed)
        );
        assert_eq!(
            resolve_ref(&allowed, "OTH", None, None, None),
            Err(ResolveError::NotAllowed)
        );
        assert_eq!(
            resolve_ref(&[], "OTHER", None, None, None),
            Err(ResolveError::NotAllowed)
        );
    }

    #[test]
    fn two_refs_with_one_key_are_ambiguous_until_the_project_is_named() {
        let a = r("secret://personal/prod#PSK");
        let b = r("secret://work/prod#PSK");
        let allowed = [a.clone(), b.clone()];
        assert_eq!(
            resolve_ref(&allowed, "PSK", None, None, None),
            Err(ResolveError::Ambiguous)
        );
        assert_eq!(
            resolve_ref(&allowed, "PSK", Some("work"), None, None),
            Ok(b)
        );
        assert_eq!(
            resolve_ref(&allowed, "PSK", Some("personal"), None, None),
            Ok(a)
        );
        assert_eq!(
            resolve_ref(&allowed, "PSK", Some("nope"), None, None),
            Err(ResolveError::NotAllowed)
        );
    }
}
