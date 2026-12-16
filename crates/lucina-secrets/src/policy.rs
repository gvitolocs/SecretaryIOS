//! What Lucina may resolve: the folders she is granted, no login/sudo/root
//! passwords.
//!
//! - **Scope**: the ref's project alias, environment and folder must be one of
//!   the configured ones (`[scope]` plus `[[scopes]]`), or of the owner/JEV
//!   grants opened at runtime ([`ScopeGrant`], [`Policy::in_scope_at`])
//!   (Infisical enforces the same with a read-only machine identity on those
//!   folders; this is the client-side copy). A grant with no approval id of its
//!   own, a revoked one and an expired one count for nothing.
//! - **Hard deny** ([`HARD_DENY`], not configurable): any name or path that
//!   looks like a login, sudo or root password. Lucina never gets, stores or
//!   uses those, even if someone puts one in a folder she may read: no scope,
//!   grant or allow name lifts it.
//! - **Deny terms** ([`DEFAULT_DENY`], configurable): personal passwords and
//!   PINs in general. A service password a tool really needs can be allowed
//!   by exact name (`policy.allow_names`), never one that hits the hard list.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::{SecretError, SecretRef};

/// Substrings (of the lowercased name and path) that are always refused.
pub const HARD_DENY: &[&str] = &[
    "sudo",
    "root",
    "login",
    "logon",
    "passwd",
    "shadow",
    "unix",
    "sshpass",
    "ssh_pass",
    "user_password",
    "account_password",
    "os_password",
    "system_password",
    "admin_password",
    "nez_password",
    "giuseppe_password",
    "loginpassword",
    "sudopassword",
];

/// Name tokens refused unless allowed by exact name (configurable).
pub const DEFAULT_DENY: &[&str] = &[
    "password",
    "passwords",
    "pwd",
    "passphrase",
    "pin",
    "pincode",
    "passcode",
    "adgangskode",
    "kodeord",
    "parola",
];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Scope {
    pub project: String,
    pub environment: String,
    pub path: String,
}

/// Who opened a granted folder: the owner's yes, or a JEV decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantSource {
    Owner,
    Jev,
}

/// A folder granted outside the config, by the owner or by JEV. It counts only
/// while it names the approval it came from and has not expired.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScopeGrant {
    pub scope: Scope,
    pub source: GrantSource,
    pub approval_id: String,
    pub expires_at_unix: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Policy {
    /// The primary folder (`[scope]`).
    pub scope: Scope,
    /// The folders configured beside it (`[[scopes]]`).
    pub extra_scopes: Vec<Scope>,
    /// The owner/JEV grants opened at runtime.
    pub grants: Vec<ScopeGrant>,
    pub deny: Vec<String>,
    pub allow_names: Vec<String>,
    pub min_value_len: usize,
}

/// Lowercased tokens of a name (`GitHubToken` -> `git`, `hub`, `token`;
/// `SUDO_PASS` -> `sudo`, `pass`).
pub fn tokens(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Why a name/path is hard-denied, if it is.
pub fn hard_denied(key: &str, path: &str) -> Option<&'static str> {
    let hay = format!("{}|{}", key.to_lowercase(), path.to_lowercase());
    let squashed: String = hay.chars().filter(|c| c.is_alphanumeric()).collect();
    HARD_DENY
        .iter()
        .find(|t| hay.contains(*t) || squashed.contains(&t.replace('_', "")))
        .copied()
}

impl Scope {
    /// The ref's project, environment and folder are this scope's.
    pub fn matches(&self, r: &SecretRef) -> bool {
        r.project == self.project && r.environment == self.environment && r.in_folder(&self.path)
    }

    /// What to show the owner: `lucina/prod/lucina`, the root folder as
    /// `lucina/prod/`.
    pub fn label(&self) -> String {
        let folder = self.path.trim_end_matches('/');
        if folder.is_empty() {
            return format!("{}/{}/", self.project, self.environment);
        }
        let sep = if folder.starts_with('/') { "" } else { "/" };
        format!("{}/{}{sep}{folder}", self.project, self.environment)
    }
}

impl ScopeGrant {
    pub fn new(
        scope: Scope,
        source: GrantSource,
        approval_id: impl Into<String>,
        expires_at_unix: Option<u64>,
    ) -> Self {
        Self {
            scope,
            source,
            approval_id: approval_id.into(),
            expires_at_unix,
        }
    }

    /// Fail closed: no approval id, or the moment the grant is due, it is
    /// worth nothing.
    pub fn is_active_at(&self, now_unix: u64) -> bool {
        !self.approval_id.trim().is_empty()
            && self
                .expires_at_unix
                .is_none_or(|expires| now_unix < expires)
    }
}

/// The wall clock, for the expiry of a grant. A clock before 1970 is 0.
fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Policy {
    pub fn new(scope: Scope) -> Self {
        Self {
            scope,
            extra_scopes: Vec::new(),
            grants: Vec::new(),
            deny: DEFAULT_DENY.iter().map(|s| (*s).to_owned()).collect(),
            allow_names: Vec::new(),
            min_value_len: 8,
        }
    }

    pub fn with_scopes(primary: Scope, extra_scopes: Vec<Scope>) -> Self {
        let mut p = Self::new(primary);
        for s in extra_scopes {
            p.add_scope(s);
        }
        p
    }

    pub fn add_scope(&mut self, scope: Scope) {
        if !self.all_scopes().any(|s| s == &scope) {
            self.extra_scopes.push(scope);
        }
    }

    /// The same approval on the same folder renews the grant instead of
    /// leaving the old expiry in the list.
    pub fn add_grant(&mut self, grant: ScopeGrant) {
        for g in &mut self.grants {
            if g.approval_id == grant.approval_id && g.scope == grant.scope {
                *g = grant;
                return;
            }
        }
        self.grants.push(grant);
    }

    /// Closes every folder that approval opened. `true` when it found one.
    pub fn revoke_grant(&mut self, approval_id: &str) -> bool {
        let before = self.grants.len();
        self.grants.retain(|g| g.approval_id != approval_id);
        self.grants.len() != before
    }

    pub fn all_scopes(&self) -> impl Iterator<Item = &Scope> {
        std::iter::once(&self.scope).chain(self.extra_scopes.iter())
    }

    /// In a configured folder, or in one an active grant opened.
    pub fn in_scope_at(&self, r: &SecretRef, now_unix: u64) -> bool {
        self.all_scopes().any(|s| s.matches(r))
            || self
                .grants
                .iter()
                .any(|g| g.is_active_at(now_unix) && g.scope.matches(r))
    }

    /// Scope (with grants), then the hard list, then the deny terms. The hard
    /// list wins over every scope, every grant and every allow name.
    pub fn check_at(&self, r: &SecretRef, now_unix: u64) -> Result<(), SecretError> {
        if !self.in_scope_at(r, now_unix) {
            return Err(SecretError::OutOfScope(r.to_string()));
        }
        if let Some(t) = hard_denied(&r.key, &r.path) {
            return Err(SecretError::Denied(
                r.to_string(),
                format!(
                    "looks like a login, sudo or root password (\"{t}\"); Lucina never uses those"
                ),
            ));
        }
        if self.allow_names.iter().any(|a| a == &r.key) {
            return Ok(());
        }
        let toks = tokens(&r.key);
        let lower = r.key.to_lowercase();
        if let Some(t) = self
            .deny
            .iter()
            .find(|t| toks.iter().any(|k| k == *t) || (t.len() >= 6 && lower.contains(t.as_str())))
        {
            return Err(SecretError::Denied(
                r.to_string(),
                format!("names a personal password or PIN (\"{t}\"); allow it by exact name in policy.allow_names if a tool needs it"),
            ));
        }
        Ok(())
    }

    pub fn check(&self, r: &SecretRef) -> Result<(), SecretError> {
        self.check_at(r, current_unix_secs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p() -> Policy {
        Policy::new(Scope {
            project: "lucina".into(),
            environment: "prod".into(),
            path: "/lucina".into(),
        })
    }

    fn r(s: &str) -> SecretRef {
        SecretRef::parse(s).unwrap()
    }

    #[test]
    fn scope_is_one_folder() {
        let p = p();
        assert!(p
            .check(&r("secret://lucina/prod/lucina#TODOIST_TOKEN"))
            .is_ok());
        assert!(p
            .check(&r("secret://lucina/prod/lucina/github#GITHUB_TOKEN"))
            .is_ok());
        for out in [
            "secret://lucina/dev/lucina#TODOIST_TOKEN",
            "secret://pokoin/prod/lucina#TODOIST_TOKEN",
            "secret://lucina/prod/#TODOIST_TOKEN",
            "secret://lucina/prod/owner#GMAIL_TOKEN",
            "secret://lucina/prod/lucinax#T_KEY",
        ] {
            assert!(
                matches!(p.check(&r(out)), Err(SecretError::OutOfScope(_))),
                "{out}"
            );
        }
    }

    #[test]
    fn login_sudo_root_passwords_are_always_refused() {
        let mut p = p();
        p.allow_names = vec!["SUDO_PASSWORD".into(), "ROOT_PW".into()];
        for name in [
            "SUDO_PASSWORD",
            "sudoPass",
            "ROOT_PW",
            "NEZ_LOGIN",
            "LoginPassword",
            "UNIX_PASSWORD",
            "nez-passwd",
            "NEZ_PASSWORD",
            "OS_PASSWORD",
            "ssh_pass_nezopt",
        ] {
            let res = p.check(&r(&format!("secret://lucina/prod/lucina#{name}")));
            assert!(
                matches!(res, Err(SecretError::Denied(..))),
                "{name}: {res:?}"
            );
        }
        // in the path too
        let res = p.check(&r("secret://lucina/prod/lucina/sudo#VALUE_X"));
        assert!(matches!(res, Err(SecretError::Denied(..))));
    }

    #[test]
    fn deny_terms_are_configurable() {
        let mut p = p();
        let smtp = r("secret://lucina/prod/lucina#SMTP_PASSWORD");
        assert!(matches!(p.check(&smtp), Err(SecretError::Denied(..))));
        assert!(p.check(&r("secret://lucina/prod/lucina#BANK_PIN")).is_err());
        assert!(p
            .check(&r("secret://lucina/prod/lucina#PINECONE_API_KEY"))
            .is_ok());
        p.allow_names = vec!["SMTP_PASSWORD".into()];
        assert!(p.check(&smtp).is_ok());
        p.deny.push("gmail".into());
        assert!(p
            .check(&r("secret://lucina/prod/lucina#GMAIL_APP_TOKEN"))
            .is_err());
    }

    #[test]
    fn tokenizer() {
        assert_eq!(tokens("GitHubToken"), vec!["git", "hub", "token"]);
        assert_eq!(tokens("SUDO_PASS"), vec!["sudo", "pass"]);
        assert_eq!(tokens("api-key2"), vec!["api", "key2"]);
    }

    fn s(project: &str, environment: &str, path: &str) -> Scope {
        Scope {
            project: project.into(),
            environment: environment.into(),
            path: path.into(),
        }
    }

    #[test]
    fn scope_labels() {
        assert_eq!(s("lucina", "prod", "/lucina").label(), "lucina/prod/lucina");
        assert_eq!(
            s("lucina", "prod", "/lucina/").label(),
            "lucina/prod/lucina"
        );
        assert_eq!(s("lucina", "prod", "").label(), "lucina/prod/");
        assert_eq!(s("lucina", "prod", "/").label(), "lucina/prod/");
        // the same folder, however the config spelled it
        assert_eq!(s("pokoin", "prod", "app").label(), "pokoin/prod/app");
    }

    #[test]
    fn extra_scopes_open_their_own_folders_only() {
        let pol = Policy::with_scopes(
            s("lucina", "prod", "/lucina"),
            vec![s("pokoin", "prod", "/app"), s("cardrails", "dev", "/card")],
        );
        assert_eq!(pol.all_scopes().count(), 3);
        for ok in [
            "secret://lucina/prod/lucina/github#GITHUB_TOKEN",
            "secret://pokoin/prod/app#POKO_TOKEN",
            "secret://cardrails/dev/card#CARD_TOKEN",
        ] {
            assert!(pol.check(&r(ok)).is_ok(), "{ok}");
        }
        // siblings that only look like the folder, and the wrong project,
        // environment or parent folder, stay out.
        for out in [
            "secret://pokoin/prod/application#POKO_TOKEN",
            "secret://pokoin/prod#POKO_TOKEN",
            "secret://pokoin/dev/app#POKO_TOKEN",
            "secret://cardrails/dev/cards#CARD_TOKEN",
            "secret://cardrails/prod/card#CARD_TOKEN",
            "secret://vesta/dev/card#CARD_TOKEN",
            "secret://lucina/prod/lucinax#POKO_TOKEN",
            "secret://lucina/prod#POKO_TOKEN",
        ] {
            assert!(
                matches!(pol.check(&r(out)), Err(SecretError::OutOfScope(_))),
                "{out}"
            );
        }
    }

    #[test]
    fn add_scope_never_lists_a_folder_twice() {
        let mut pol = Policy::new(s("lucina", "prod", "/lucina"));
        pol.add_scope(s("pokoin", "prod", "/app"));
        pol.add_scope(s("pokoin", "prod", "/app"));
        pol.add_scope(s("lucina", "prod", "/lucina"));
        assert_eq!(pol.extra_scopes.len(), 1);
        assert_eq!(pol.all_scopes().count(), 2);
    }

    #[test]
    fn owner_and_jev_grants_open_their_folder_until_they_expire() {
        let now = 1_700_000_000;
        let mut pol = Policy::new(s("lucina", "prod", "/lucina"));
        pol.add_grant(ScopeGrant::new(
            s("pokoin", "prod", "/app"),
            GrantSource::Owner,
            "owner-1",
            Some(now + 60),
        ));
        pol.add_grant(ScopeGrant::new(
            s("vesta", "prod", "/ops"),
            GrantSource::Jev,
            "jev-1",
            None,
        ));
        let app = r("secret://pokoin/prod/app#POKO_TOKEN");
        let ops = r("secret://vesta/prod/ops#VESTA_TOKEN");
        assert!(pol.check_at(&app, now).is_ok());
        assert!(pol.check_at(&ops, now).is_ok());
        // the same approval on the same folder renews it instead of doubling it
        pol.add_grant(ScopeGrant::new(
            s("pokoin", "prod", "/app"),
            GrantSource::Owner,
            "owner-1",
            Some(now + 120),
        ));
        assert_eq!(pol.grants.len(), 2);
        assert!(pol.check_at(&app, now + 90).is_ok());
        assert!(matches!(
            pol.check_at(&app, now + 120),
            Err(SecretError::OutOfScope(_))
        ));
        // an expired grant closes its own folder only; the one without an
        // expiry stays open
        assert!(pol.check_at(&ops, now + 100_000).is_ok());
        assert!(pol.revoke_grant("owner-1"));
        assert!(!pol.revoke_grant("owner-1"));
        assert!(matches!(
            pol.check_at(&app, now),
            Err(SecretError::OutOfScope(_))
        ));
        assert!(pol.check_at(&ops, now).is_ok());
    }

    #[test]
    fn unattributed_and_expired_grants_are_no_grant_at_all() {
        let now = 1_700_000_000;
        for (id, expires) in [
            ("", Some(now + 600)),
            ("   ", Some(now + 600)),
            ("owner-2", Some(now)),
            ("owner-3", Some(now - 1)),
            ("", None),
        ] {
            let mut pol = Policy::new(s("lucina", "prod", "/lucina"));
            pol.add_grant(ScopeGrant::new(
                s("pokoin", "prod", "/app"),
                GrantSource::Owner,
                id,
                expires,
            ));
            let r_ = r("secret://pokoin/prod/app#POKO_TOKEN");
            assert!(!pol.in_scope_at(&r_, now), "{id:?} {expires:?}");
            let res = pol.check_at(&r_, now);
            assert!(
                matches!(res, Err(SecretError::OutOfScope(_))),
                "{id:?} {expires:?}: {res:?}"
            );
        }
    }

    #[test]
    fn hard_deny_beats_every_scope_grant_and_allow_name() {
        let now = 1_700_000_000;
        let mut pol = Policy::with_scopes(
            s("lucina", "prod", "/lucina"),
            vec![s("pokoin", "prod", "/app"), s("vesta", "prod", "/")],
        );
        pol.add_grant(ScopeGrant::new(
            s("cardrails", "prod", "/car"),
            GrantSource::Jev,
            "jev-9",
            Some(now + 600),
        ));
        pol.allow_names = vec![
            "SUDO_PASSWORD".into(),
            "ROOT_TOKEN".into(),
            "NEZ_LOGIN".into(),
        ];
        for raw in [
            "secret://lucina/prod/lucina#SUDO_PASSWORD",
            "secret://pokoin/prod/app#SUDO_PASSWORD",
            "secret://cardrails/prod/car#ROOT_TOKEN",
            "secret://vesta/prod/ops#NEZ_LOGIN",
            "secret://lucina/prod/lucina/sudo#DEPLOY_KEY",
            "secret://cardrails/prod/car/login#DEPLOY_KEY",
        ] {
            let err = pol
                .check_at(&r(raw), now)
                .expect_err("a hard term is refused wherever it sits");
            assert_eq!(err.code(), "denied", "{raw}");
            assert!(
                err.to_string().contains("login, sudo or root"),
                "{raw}: {err}"
            );
        }
    }

    #[test]
    fn out_of_scope_names_the_reference() {
        let pol = Policy::new(s("lucina", "prod", "/lucina"));
        let err = pol
            .check(&r("secret://pokoin/prod/app#POKO_TOKEN"))
            .unwrap_err();
        assert_eq!(err.code(), "out_of_scope");
        assert_eq!(
            err.to_string(),
            "secret out of scope: secret://pokoin/prod/app#POKO_TOKEN"
        );
    }
}
