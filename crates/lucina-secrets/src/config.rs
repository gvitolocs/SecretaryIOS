//! `secrets.toml` (`LUCINA_SECRETS_CONFIG`). No values in it, ever: only
//! where Infisical is (one url, or several in failover order), which folders
//! Lucina may read, the policy, and which secret each tool uses (by
//! reference).
//!
//! ```toml
//! [infisical]
//! url = "https://secrets.pokoin.com"
//! # urls = ["http://127.0.0.1:8088", "https://secrets.pokoin.com"]   # failover order
//! api = "v4"                       # "v3" for older servers
//! # organization_slug = "pokoin"
//! # credentials_dir: default $CREDENTIALS_DIRECTORY (systemd)
//! client_id_credential = "lucina-infisical-client-id"
//! client_secret_credential = "lucina-infisical-client-secret"
//!
//! [projects]                       # alias in refs -> Infisical project id
//! lucina = "00000000-0000-0000-0000-000000000000"
//! pokoin = "11111111-1111-1111-1111-111111111111"
//!
//! [scope]                          # the first folder Lucina may read
//! project = "lucina"
//! environment = "prod"
//! path = "/lucina"
//!
//! # [[scopes]]                     # more folders, configured up front
//! # project = "pokoin"
//! # environment = "prod"
//! # path = "/app"
//!
//! # [[grants]]                     # a folder the owner or JEV approved, with
//! #                                # the approval it came from and an expiry
//! # project = "pokoin"
//! # environment = "prod"
//! # path = "/reports"
//! # source = "jev"                 # "owner" | "jev"
//! # approval_id = "jev-1"
//! # expires_at = "2026-12-31T23:00:00Z"
//!
//! [cache]
//! ttl_secs = 600
//!
//! [policy]
//! min_value_len = 8
//! # deny = ["password", "pin", ...]   # replaces the default deny terms
//! extra_deny = []
//! allow_names = []
//!
//! [audit]
//! path = "/home/nez/.local/state/lucina-rs/secrets-audit.jsonl"
//!
//! [redaction]
//! preload = true                   # learn every value in the folders at start
//!
//! [refs]                           # tool settings -> secret refs
//! "weather.api_key" = "secret://lucina/prod/lucina#OPEN_METEO_API_KEY"
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::policy::{GrantSource, Policy, Scope, ScopeGrant};
use crate::{SecretError, SecretRef};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ApiVersion {
    #[default]
    V4,
    V3,
}

fn default_id_cred() -> String {
    "lucina-infisical-client-id".into()
}
fn default_secret_cred() -> String {
    "lucina-infisical-client-secret".into()
}
fn default_timeout() -> u64 {
    10
}
fn default_ttl() -> u64 {
    600
}
fn default_min_len() -> usize {
    8
}
fn default_keep() -> usize {
    crate::audit::DEFAULT_KEEP
}
fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InfisicalConfig {
    /// The server Lucina starts with. Optional: `urls` alone is fine, and
    /// every deployed config has this one alone.
    #[serde(default)]
    pub url: Option<String>,
    /// Additional servers, tried in order when one is unreachable. `url`
    /// still leads when both are given ([`InfisicalConfig::effective_urls`]).
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub api: ApiVersion,
    #[serde(default)]
    pub organization_slug: Option<String>,
    /// Where the systemd credentials are (default `$CREDENTIALS_DIRECTORY`).
    #[serde(default)]
    pub credentials_dir: Option<PathBuf>,
    #[serde(default = "default_id_cred")]
    pub client_id_credential: String,
    #[serde(default = "default_secret_cred")]
    pub client_secret_credential: String,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

impl InfisicalConfig {
    /// Every server to try, in order: `url` first when set, then `urls`,
    /// trimmed and deduplicated. Empty when neither names a server, which
    /// config validation refuses.
    pub fn effective_urls(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(1 + self.urls.len());
        for u in self.url.iter().chain(self.urls.iter()) {
            let u = u.trim();
            if u.is_empty() {
                continue;
            }
            // `https://a` and `https://a/` are the same server: trying both
            // would spend a round trip on a repeat.
            let same = u.trim_end_matches('/');
            if !out
                .iter()
                .any(|seen: &String| seen.trim_end_matches('/') == same)
            {
                out.push(u.to_owned());
            }
        }
        out
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeConfig {
    pub project: String,
    pub environment: String,
    pub path: String,
}

impl ScopeConfig {
    /// The folder as the policy holds it: no trailing slash.
    pub(crate) fn to_scope(&self) -> Scope {
        Scope {
            project: self.project.clone(),
            environment: self.environment.clone(),
            path: self.path.trim_end_matches('/').to_owned(),
        }
    }
}

/// One `[[grants]]` entry: a folder the owner or JEV approved, named by the
/// approval it came from. `expires_at` is optional (RFC 3339); without it the
/// grant stays open until it is revoked.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantConfig {
    pub project: String,
    pub environment: String,
    pub path: String,
    pub source: GrantSource,
    pub approval_id: String,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheConfig {
    #[serde(default = "default_ttl")]
    pub ttl_secs: u64,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            ttl_secs: default_ttl(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfig {
    #[serde(default)]
    pub deny: Option<Vec<String>>,
    #[serde(default)]
    pub extra_deny: Vec<String>,
    #[serde(default)]
    pub allow_names: Vec<String>,
    #[serde(default = "default_min_len")]
    pub min_value_len: usize,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            deny: None,
            extra_deny: Vec::new(),
            allow_names: Vec::new(),
            min_value_len: default_min_len(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditConfig {
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default = "default_keep")]
    pub keep: usize,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            path: None,
            keep: default_keep(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedactionConfig {
    #[serde(default = "yes")]
    pub preload: bool,
}

impl Default for RedactionConfig {
    fn default() -> Self {
        Self { preload: true }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretsConfig {
    pub infisical: InfisicalConfig,
    /// The primary folder. Optional on its own: `[scope]` and `[[scopes]]`
    /// together are the folders Lucina may read, and at least one is required.
    #[serde(default)]
    pub scope: Option<ScopeConfig>,
    /// Folders configured beside `[scope]`.
    #[serde(default)]
    pub scopes: Vec<ScopeConfig>,
    /// Folders opened by an owner or JEV approval, written here or at runtime.
    #[serde(default)]
    pub grants: Vec<GrantConfig>,
    #[serde(default)]
    pub projects: BTreeMap<String, String>,
    #[serde(default)]
    pub cache: CacheConfig,
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default)]
    pub audit: AuditConfig,
    #[serde(default)]
    pub redaction: RedactionConfig,
    #[serde(default)]
    pub refs: BTreeMap<String, String>,
    /// What each secret is for, by exact name (`[purposes]`, `NAME = "site / account / why"`).
    /// Words only, never a value. Wins over a purpose recorded from a card.
    #[serde(default)]
    pub purposes: BTreeMap<String, String>,
    /// Where purposes recorded from `secret_request` cards are kept. Default: beside the audit log.
    #[serde(default)]
    pub purposes_file: Option<PathBuf>,
}

impl SecretsConfig {
    /// `purposes_file`, else `secret-purposes.json` beside the audit log.
    pub fn purposes_path(&self) -> Option<PathBuf> {
        self.purposes_file.clone().or_else(|| {
            self.audit
                .path
                .as_ref()
                .and_then(|p| p.parent())
                .map(|d| d.join("secret-purposes.json"))
        })
    }

    pub fn from_toml(text: &str) -> Result<Self, SecretError> {
        let cfg: Self = toml::from_str(text).map_err(|e| SecretError::Config(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: &Path) -> Result<Self, SecretError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| SecretError::Config(format!("{}: {}", path.display(), e.kind())))?;
        Self::from_toml(&text)
    }

    /// Every folder the config opens: `[scope]` first, then `[[scopes]]`.
    pub fn all_scopes(&self) -> Vec<&ScopeConfig> {
        self.scope.iter().chain(self.scopes.iter()).collect()
    }

    /// The folders Lucina may read, as one line for a log or the owner.
    pub fn scope_summary(&self) -> String {
        self.all_scopes()
            .into_iter()
            .map(|s| s.to_scope().label())
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn validate(&self) -> Result<(), SecretError> {
        let urls = self.infisical.effective_urls();
        if urls.is_empty() {
            return Err(SecretError::Config(
                "infisical.url or infisical.urls must name at least one server".into(),
            ));
        }
        for url in &urls {
            let local = url.starts_with("http://127.0.0.1")
                || url.starts_with("http://localhost")
                || url.starts_with("http://[::1]");
            if !url.starts_with("https://") && !local {
                return Err(SecretError::Config(format!(
                    "infisical url {url} must be https (http only for localhost)"
                )));
            }
        }
        let scopes = self.all_scopes();
        if scopes.is_empty() {
            return Err(SecretError::Config(
                "at least one [scope] or [[scopes]] entry is required".into(),
            ));
        }
        for s in scopes {
            if !s.path.starts_with('/') {
                return Err(SecretError::Config(format!(
                    "scope \"{}\" path must start with /",
                    s.project
                )));
            }
            if !self.projects.contains_key(&s.project) {
                return Err(SecretError::Config(format!(
                    "scope.project \"{}\" has no entry in [projects]",
                    s.project
                )));
            }
        }
        for g in &self.grants {
            if !g.path.starts_with('/') {
                return Err(SecretError::Config(format!(
                    "grant \"{}\" path must start with /",
                    g.project
                )));
            }
            if !self.projects.contains_key(&g.project) {
                return Err(SecretError::Config(format!(
                    "grant.project \"{}\" has no entry in [projects]",
                    g.project
                )));
            }
            if g.approval_id.trim().is_empty() {
                return Err(SecretError::Config(format!(
                    "grant on \"{}/{}{}\" needs the approval_id it came from",
                    g.project, g.environment, g.path
                )));
            }
            if let Some(ts) = &g.expires_at {
                let dt = chrono::DateTime::parse_from_rfc3339(ts).map_err(|_| {
                    SecretError::Config(format!("grant.expires_at {ts:?} is not RFC 3339"))
                })?;
                if dt.timestamp() < 0 {
                    return Err(SecretError::Config(
                        "grant.expires_at is before 1970 (it would never have opened)".into(),
                    ));
                }
            }
        }
        let policy = self.policy();
        for (setting, r) in &self.refs {
            let parsed = SecretRef::parse(r)?;
            policy
                .check(&parsed)
                .map_err(|e| SecretError::Config(format!("refs.\"{setting}\": {e}")))?;
        }
        Ok(())
    }

    /// `expires_at` as a unix second. A stamp that does not parse, or lands
    /// before 1970, is `0`: the grant is dead rather than open forever.
    fn grant_expiry(expires_at: Option<&str>) -> Option<u64> {
        expires_at.map(|ts| {
            chrono::DateTime::parse_from_rfc3339(ts)
                .ok()
                .filter(|d| d.timestamp() >= 0)
                .map_or(0, |d| d.timestamp() as u64)
        })
    }

    pub fn policy(&self) -> Policy {
        let mut scopes = self.all_scopes().into_iter().map(ScopeConfig::to_scope);
        // `validate` insists on at least one; a config that never got there
        // matches no project and so opens nothing.
        let primary = scopes.next().unwrap_or_else(|| Scope {
            project: String::new(),
            environment: String::new(),
            path: "/".into(),
        });
        let mut p = Policy::with_scopes(primary, scopes.collect());
        for g in &self.grants {
            p.add_grant(ScopeGrant::new(
                Scope {
                    project: g.project.clone(),
                    environment: g.environment.clone(),
                    path: g.path.trim_end_matches('/').to_owned(),
                },
                g.source,
                g.approval_id.clone(),
                Self::grant_expiry(g.expires_at.as_deref()),
            ));
        }
        if let Some(d) = &self.policy.deny {
            p.deny = d.iter().map(|s| s.to_lowercase()).collect();
        }
        p.deny
            .extend(self.policy.extra_deny.iter().map(|s| s.to_lowercase()));
        p.allow_names = self.policy.allow_names.clone();
        p.min_value_len = self
            .policy
            .min_value_len
            .max(crate::redact::MIN_PATTERN_LEN);
        p
    }

    pub fn ttl(&self) -> Duration {
        Duration::from_secs(self.cache.ttl_secs.clamp(1, 3600))
    }

    /// The ref configured for a tool setting (`weather.api_key`).
    pub fn reference(&self, setting: &str) -> Option<SecretRef> {
        self.refs
            .get(setting)
            .and_then(|r| SecretRef::parse(r).ok())
    }

    pub fn credentials_dir(&self) -> Option<PathBuf> {
        self.infisical
            .credentials_dir
            .clone()
            .or_else(|| std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = r#"
[infisical]
url = "https://secrets.pokoin.com"

[projects]
lucina = "p-123"

[scope]
project = "lucina"
environment = "prod"
path = "/lucina"

[refs]
"weather.api_key" = "secret://lucina/prod/lucina#OPEN_METEO_API_KEY"
"#;

    #[test]
    fn parses_with_defaults() {
        let c = SecretsConfig::from_toml(OK).unwrap();
        assert_eq!(c.infisical.api, ApiVersion::V4);
        assert_eq!(c.ttl(), Duration::from_secs(600));
        assert_eq!(
            c.infisical.client_id_credential,
            "lucina-infisical-client-id"
        );
        assert_eq!(
            c.reference("weather.api_key").unwrap().key,
            "OPEN_METEO_API_KEY"
        );
        assert!(c.redaction.preload);
        assert_eq!(c.policy().min_value_len, 8);
    }

    fn infisical(toml: &str) -> InfisicalConfig {
        toml::from_str(toml).unwrap()
    }

    #[test]
    fn effective_urls_leads_with_url_and_deduplicates() {
        assert_eq!(
            infisical(r#"url = "https://a.example""#).effective_urls(),
            vec!["https://a.example".to_string()]
        );

        assert_eq!(
            infisical(r#"urls = ["http://127.0.0.1:8088", "https://secrets.pokoin.com"]"#)
                .effective_urls(),
            vec![
                "http://127.0.0.1:8088".to_string(),
                "https://secrets.pokoin.com".to_string()
            ]
        );

        // url first, then urls; a trailing slash and blank entries are noise.
        assert_eq!(
            infisical(
                r#"url = " https://primary.example "
                   urls = ["https://backup.example", "https://primary.example/", ""]"#
            )
            .effective_urls(),
            vec![
                "https://primary.example".to_string(),
                "https://backup.example".to_string()
            ]
        );

        assert!(infisical("urls = []").effective_urls().is_empty());
        assert!(infisical(r#"url = "   ""#).effective_urls().is_empty());
    }

    #[test]
    fn a_full_config_needs_one_usable_url() {
        let urls_only = OK.replace(
            r#"url = "https://secrets.pokoin.com""#,
            r#"urls = ["http://127.0.0.1:8088", "https://secrets.pokoin.com"]"#,
        );
        assert!(SecretsConfig::from_toml(&urls_only).is_ok());
        let bad_second =
            urls_only.replace("https://secrets.pokoin.com", "http://secrets.pokoin.com");
        assert!(SecretsConfig::from_toml(&bad_second).is_err());
        let none = OK.replace(r#"url = "https://secrets.pokoin.com""#, "urls = []");
        assert!(SecretsConfig::from_toml(&none).is_err());
    }

    #[test]
    fn the_deploy_example_parses() {
        let text = include_str!("../../../deploy/lucina-secrets/secrets.example.toml");
        let c = SecretsConfig::from_toml(text).unwrap();
        assert_eq!(c.scope.as_ref().unwrap().path, "/lucina");
        assert!(c.redaction.preload);
        let with_ref = text.replace("# \"weather.api_key\"", "\"weather.api_key\"");
        assert!(SecretsConfig::from_toml(&with_ref)
            .unwrap()
            .reference("weather.api_key")
            .is_some());
    }

    /// A config over both projects; `body` names the folders and the refs, in
    /// TOML order: `[scope]`, `[[scopes]]`, `[[grants]]`, `[refs]`.
    fn scoped(body: &str) -> Result<SecretsConfig, SecretError> {
        SecretsConfig::from_toml(&format!(
            r#"
[infisical]
url = "https://secrets.pokoin.com"

[projects]
lucina = "p-123"
pokoin = "p-456"
{body}
"#
        ))
    }

    const ONE: &str = r#"[scope]
project = "lucina"
environment = "prod"
path = "/lucina""#;

    /// `ONE` plus one `[[scopes]]` or `[[grants]]` entry of these fields.
    fn more(kind: &str, fields: &[&str]) -> String {
        let mut text = format!("{ONE}\n\n[[{kind}]]\n");
        for f in fields {
            text.push_str(f);
            text.push('\n');
        }
        text
    }

    #[test]
    fn a_single_scope_reads_exactly_as_before() {
        let c = scoped(ONE).unwrap();
        assert_eq!(c.all_scopes().len(), 1);
        assert_eq!(c.scope_summary(), "lucina/prod/lucina");
        let p = c.policy();
        assert_eq!(p.scope.project, "lucina");
        assert_eq!(p.scope.path, "/lucina");
        assert!(p.extra_scopes.is_empty());
        assert!(p.grants.is_empty());
    }

    #[test]
    fn a_primary_scope_and_more_scopes() {
        let c = scoped(
            r#"[scope]
project = "lucina"
environment = "prod"
path = "/lucina"

[[scopes]]
project = "pokoin"
environment = "prod"
path = "/app/"
"#,
        )
        .unwrap();
        assert_eq!(c.scope_summary(), "lucina/prod/lucina, pokoin/prod/app");
        let p = c.policy();
        assert_eq!(p.scope.project, "lucina");
        assert_eq!(
            p.extra_scopes,
            vec![Scope {
                project: "pokoin".into(),
                environment: "prod".into(),
                path: "/app".into(),
            }]
        );
        assert!(p
            .check(&SecretRef::parse("secret://pokoin/prod/app/deep#POKO_TOKEN").unwrap())
            .is_ok());
        assert!(p
            .check(&SecretRef::parse("secret://pokoin/prod/application#POKO_TOKEN").unwrap())
            .is_err());
    }

    #[test]
    fn scopes_alone_are_enough() {
        let c = scoped(
            r#"[[scopes]]
project = "pokoin"
environment = "prod"
path = "/app"

[[scopes]]
project = "lucina"
environment = "prod"
path = "/lucina"
"#,
        )
        .unwrap();
        assert!(c.scope.is_none());
        assert_eq!(c.scope_summary(), "pokoin/prod/app, lucina/prod/lucina");
        let p = c.policy();
        assert_eq!(p.scope.project, "pokoin");
        assert_eq!(p.extra_scopes.len(), 1);
    }

    #[test]
    fn owner_and_jev_grants_are_parsed_into_the_policy() {
        let c = scoped(
            r#"[scope]
project = "lucina"
environment = "prod"
path = "/lucina"

[[grants]]
project = "pokoin"
environment = "prod"
path = "/reports"
source = "owner"
approval_id = "owner-9"

[[grants]]
project = "pokoin"
environment = "prod"
path = "/exports"
source = "jev"
approval_id = "jev-3"
expires_at = "2099-01-01T00:00:00Z"
"#,
        )
        .unwrap();
        assert_eq!(c.grants.len(), 2);
        assert_eq!(c.grants[0].source, GrantSource::Owner);
        assert_eq!(c.grants[1].source, GrantSource::Jev);
        let p = c.policy();
        assert_eq!(p.grants.len(), 2);
        assert_eq!(p.grants[0].approval_id, "owner-9");
        assert_eq!(p.grants[0].expires_at_unix, None);
        assert!(p.grants[1].expires_at_unix.unwrap() > 4_000_000_000);
        assert!(p
            .check(&SecretRef::parse("secret://pokoin/prod/reports#REPORT_KEY").unwrap())
            .is_ok());
        assert!(p
            .check(&SecretRef::parse("secret://pokoin/prod/exports#EXPORT_KEY").unwrap())
            .is_ok());
        // a folder no scope and no grant opened
        assert!(p
            .check(&SecretRef::parse("secret://pokoin/prod/other#OTHER_KEY").unwrap())
            .is_err());
    }

    /// A ref may live in a folder only a grant opened; without the grant the
    /// same config is refused at load time.
    #[test]
    fn a_ref_may_live_in_a_granted_folder() {
        let body = r#"[scope]
project = "lucina"
environment = "prod"
path = "/lucina"

[refs]
"poko.token" = "secret://pokoin/prod/app#POKO_TOKEN"
"#;
        assert!(scoped(body).is_err(), "no scope and no grant opened pokoin");
        let granted = scoped(&body.replace(
            "[refs]",
            r#"[[grants]]
project = "pokoin"
environment = "prod"
path = "/app"
source = "owner"
approval_id = "owner-1"

[refs]"#,
        ))
        .unwrap();
        assert_eq!(
            granted.reference("poko.token").unwrap().key,
            "POKO_TOKEN",
            "the grant makes the ref legal"
        );
    }

    #[test]
    fn refuses_a_config_without_any_scope() {
        let e = scoped("").unwrap_err();
        assert!(e.to_string().contains("at least one [scope]"), "{e}");
    }

    #[test]
    fn refuses_an_unknown_project_in_scopes_and_grants() {
        let in_scope = scoped(&more(
            "scopes",
            &[
                "project = \"vesta\"",
                "environment = \"prod\"",
                "path = \"/ops\"",
            ],
        ));
        assert!(in_scope.is_err(), "vesta has no entry in [projects]");
        let in_grant = scoped(&more(
            "grants",
            &[
                "project = \"vesta\"",
                "environment = \"prod\"",
                "path = \"/ops\"",
                "source = \"jev\"",
                "approval_id = \"jev-1\"",
            ],
        ));
        assert!(in_grant.is_err(), "the same project as a grant");
    }

    #[test]
    fn refuses_a_bad_path_approval_or_expiry() {
        let scope = more(
            "scopes",
            &[
                "project = \"pokoin\"",
                "environment = \"prod\"",
                "path = \"app\"",
            ],
        );
        assert!(scoped(&scope).is_err(), "a scope path starts with /");
        let grant = more(
            "grants",
            &[
                "project = \"pokoin\"",
                "environment = \"prod\"",
                "path = \"app\"",
                "source = \"owner\"",
                "approval_id = \"owner-1\"",
            ],
        );
        assert!(scoped(&grant).is_err(), "a grant path starts with /");
        for tail in [
            "source = \"owner\"\napproval_id = \"\"",
            "source = \"owner\"\napproval_id = \"   \"",
            "source = \"owner\"\napproval_id = \"owner-1\"\nexpires_at = \"tomorrow\"",
            "source = \"owner\"\napproval_id = \"owner-1\"\nexpires_at = \"1969-07-20T20:17:00Z\"",
            "source = \"boss\"\napproval_id = \"owner-1\"",
            "approval_id = \"owner-1\"",
        ] {
            let mut bad = more(
                "grants",
                &[
                    "project = \"pokoin\"",
                    "environment = \"prod\"",
                    "path = \"/app\"",
                ],
            );
            bad.push_str(tail);
            bad.push('\n');
            assert!(scoped(&bad).is_err(), "{tail}");
        }
    }

    #[test]
    fn refuses_bad_configs() {
        let http = OK.replace("https://secrets.pokoin.com", "http://secrets.pokoin.com");
        assert!(SecretsConfig::from_toml(&http).is_err());
        let out = OK.replace("lucina/prod/lucina#OPEN", "lucina/prod/other#OPEN");
        assert!(SecretsConfig::from_toml(&out).is_err());
        let sudo = OK.replace("OPEN_METEO_API_KEY", "SUDO_PASSWORD");
        assert!(SecretsConfig::from_toml(&sudo).is_err());
        let value = format!("{OK}\nclient_secret = \"x\"\n");
        assert!(SecretsConfig::from_toml(&value).is_err());
    }
}
