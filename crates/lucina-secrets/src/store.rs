//! [`SecretStore`]: the one way tools get a secret.
//!
//! `resolve(ref, tool)`: policy (the granted folders, the hard deny, the deny
//! terms) -> TTL cache -> Infisical -> minimum length -> register with the
//! redactor -> audit -> a [`SecretValue`] for the outbound call. The policy and
//! the project ids live behind one lock, because an owner or JEV grant can open
//! a folder of a project the config never named. Every path is audited, never
//! with the value.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};
use std::time::Instant;

use serde::Serialize;

use crate::audit::{AuditEntry, AuditLog};
use crate::cache::TtlCache;
use crate::config::SecretsConfig;
use crate::infisical::{Credentials, InfisicalClient, SecretMeta};
use crate::policy::{hard_denied, Policy, Scope, ScopeGrant};
use crate::{redactor, SecretError, SecretRef, SecretValue};

struct Cached {
    value: SecretValue,
}

impl zeroize::Zeroize for Cached {
    fn zeroize(&mut self) {
        self.value.zeroize();
    }
}

/// What may be read, and which Infisical project each alias names: changed as
/// one, so a grant never outlives the id it needs.
struct StorePolicy {
    policy: Policy,
    project_ids: BTreeMap<String, String>,
}

/// One line of `secrets_status` (no value).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretStatus {
    pub name: String,
    #[serde(rename = "ref")]
    pub reference: String,
    /// Present in the folder with a value.
    pub set: bool,
    /// Tool settings that use it (`weather.api_key`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub used_by: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    /// Last change in Infisical (rotation).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_rotated: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_by: Option<String>,
    /// Lucina may not resolve it (policy), with the reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

pub struct SecretStore {
    cfg: SecretsConfig,
    state: RwLock<StorePolicy>,
    client: InfisicalClient,
    cache: Mutex<TtlCache<SecretRef, Cached>>,
    audit: AuditLog,
}

impl std::fmt::Debug for SecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A poisoned lock says so instead of taking the panic on the way to a log line.
        let scopes = self
            .state
            .read()
            .map(|g| g.policy.all_scopes().map(Scope::label).collect::<Vec<_>>())
            .unwrap_or_else(|_| vec!["[locked]".to_owned()]);
        f.debug_struct("SecretStore")
            .field("scopes", &scopes)
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// The wall clock, for what a grant still covers.
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// A folder without its trailing slash, as the policy and the request want it.
fn without_trailing_slash(mut grant: ScopeGrant) -> ScopeGrant {
    grant.scope.path = grant.scope.path.trim_end_matches('/').to_owned();
    grant
}

/// A grant only counts when it names a folder and the approval it came from.
fn check_grant(grant: &ScopeGrant) -> Result<(), SecretError> {
    if !grant.scope.path.starts_with('/') {
        return Err(SecretError::Config(format!(
            "grant path \"{}\" must start with /",
            grant.scope.path
        )));
    }
    if grant.approval_id.trim().is_empty() {
        return Err(SecretError::Config(
            "a grant needs the approval id it came from".into(),
        ));
    }
    Ok(())
}

/// The audit line of a whole-folder read: no name is ever learned here.
fn folder_ref(scope: &Scope) -> SecretRef {
    SecretRef {
        project: scope.project.clone(),
        environment: scope.environment.clone(),
        path: if scope.path.is_empty() {
            "/".into()
        } else {
            scope.path.clone()
        },
        key: "*".into(),
    }
}

/// Every (folder, Infisical project) worth asking about: the configured scopes
/// and the grants open now, each once. Owned, so no lock is held across a call.
fn scope_targets(state: &StorePolicy, now: u64) -> Vec<(Scope, String)> {
    let mut out: Vec<(Scope, String)> = Vec::new();
    let scopes = state.policy.all_scopes().chain(
        state
            .policy
            .grants
            .iter()
            .filter(|g| g.is_active_at(now))
            .map(|g| &g.scope),
    );
    for s in scopes {
        if let Some(id) = state.project_ids.get(&s.project) {
            if !out.iter().any(|(seen, _)| seen == s) {
                out.push((s.clone(), id.clone()));
            }
        }
    }
    out
}

impl SecretStore {
    /// Credentials from the systemd credentials directory.
    pub fn from_config(cfg: SecretsConfig) -> Result<Self, SecretError> {
        let dir = cfg.credentials_dir().ok_or_else(|| {
            SecretError::Config(
                "no credentials directory (CREDENTIALS_DIRECTORY unset and infisical.credentials_dir missing)".into(),
            )
        })?;
        let creds = Credentials::from_dir(
            &dir,
            &cfg.infisical.client_id_credential,
            &cfg.infisical.client_secret_credential,
        )?;
        Self::with_credentials(cfg, creds)
    }

    pub fn with_credentials(cfg: SecretsConfig, creds: Credentials) -> Result<Self, SecretError> {
        let policy = cfg.policy();
        for scope in policy.all_scopes() {
            if !cfg.projects.contains_key(&scope.project) {
                return Err(SecretError::Config(format!(
                    "scope project \"{}\" has no id",
                    scope.project
                )));
            }
        }
        for grant in &policy.grants {
            if !cfg.projects.contains_key(&grant.scope.project) {
                return Err(SecretError::Config(format!(
                    "grant project \"{}\" has no id",
                    grant.scope.project
                )));
            }
        }
        let client = InfisicalClient::new(&cfg.infisical, creds)?;
        let audit = AuditLog::new(cfg.audit.path.clone(), cfg.audit.keep);
        Ok(Self {
            cache: Mutex::new(TtlCache::new(cfg.ttl())),
            state: RwLock::new(StorePolicy {
                policy,
                project_ids: cfg.projects.clone(),
            }),
            client,
            audit,
            cfg,
        })
    }

    pub fn config(&self) -> &SecretsConfig {
        &self.cfg
    }

    /// The folders the config opened (`[scope]` and `[[scopes]]`), in order.
    pub fn scopes(&self) -> Vec<Scope> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .policy
            .all_scopes()
            .cloned()
            .collect()
    }

    /// The owner/JEV grants open now.
    pub fn grants(&self) -> Vec<ScopeGrant> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .policy
            .grants
            .clone()
    }

    /// Opens one folder of a project the config already names.
    pub fn grant_scope(&self, grant: ScopeGrant) -> Result<(), SecretError> {
        check_grant(&grant)?;
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !guard.project_ids.contains_key(&grant.scope.project) {
            return Err(SecretError::Config(format!(
                "project \"{}\" has no id: grant_project_scope names one",
                grant.scope.project
            )));
        }
        guard.policy.add_grant(without_trailing_slash(grant));
        Ok(())
    }

    /// Opens one folder of a project nothing named yet, with its Infisical id.
    pub fn grant_project_scope(
        &self,
        grant: ScopeGrant,
        project_id: impl Into<String>,
    ) -> Result<(), SecretError> {
        check_grant(&grant)?;
        let project_id = project_id.into();
        if project_id.trim().is_empty() {
            return Err(SecretError::Config(
                "a granted project needs its Infisical id".into(),
            ));
        }
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard
            .project_ids
            .insert(grant.scope.project.clone(), project_id);
        guard.policy.add_grant(without_trailing_slash(grant));
        Ok(())
    }

    /// Closes every folder one approval opened, and drops what they cached.
    pub fn revoke_grant(&self, approval_id: &str) -> bool {
        let removed = self
            .state
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .policy
            .revoke_grant(approval_id);
        if removed {
            self.forget_cached();
        }
        removed
    }

    /// Every (folder, Infisical project) worth asking about: the configured
    /// scopes and the grants that are open now, each once.
    fn scope_targets(&self) -> Vec<(Scope, String)> {
        scope_targets(
            &self.state.read().unwrap_or_else(|e| e.into_inner()),
            now_unix(),
        )
    }

    pub fn audit_path(&self) -> Option<PathBuf> {
        self.audit.path().map(PathBuf::from)
    }

    fn audit(&self, r: &SecretRef, tool: &str, res: Result<bool, &SecretError>) {
        let (ok, cached, error) = match res {
            Ok(cached) => (true, cached, None),
            Err(e) => (false, false, Some(e.code().to_owned())),
        };
        self.audit.record(AuditEntry {
            ts: now_rfc3339(),
            reference: r.to_string(),
            name: r.key.clone(),
            tool: tool.to_owned(),
            ok,
            cached,
            error,
        });
        tracing::info!(secret = %r.key, %tool, ok, cached, "secret resolved");
    }

    /// The ref configured for a tool setting, if any.
    pub fn reference(&self, setting: &str) -> Option<SecretRef> {
        self.cfg.reference(setting)
    }

    /// Resolve the secret behind a tool setting (`weather.api_key`).
    /// `Ok(None)`: no ref configured for it.
    pub async fn resolve_setting(
        &self,
        setting: &str,
        tool: &str,
    ) -> Result<Option<SecretValue>, SecretError> {
        match self.reference(setting) {
            Some(r) => self.resolve(&r, tool).await.map(Some),
            None => Ok(None),
        }
    }

    /// The value behind `r` for `tool`'s outbound call.
    pub async fn resolve(&self, r: &SecretRef, tool: &str) -> Result<SecretValue, SecretError> {
        let res = self.resolve_inner(r).await;
        match &res {
            Ok((_, cached)) => self.audit(r, tool, Ok(*cached)),
            Err(e) => {
                self.audit(r, tool, Err(e));
                tracing::warn!(secret = %r.key, %tool, error = %e, "secret not resolved");
            }
        }
        res.map(|(v, _)| v)
    }

    async fn resolve_inner(&self, r: &SecretRef) -> Result<(SecretValue, bool), SecretError> {
        let (project_id, min_value_len) = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard.policy.check(r)?;
            let project_id = guard.project_ids.get(&r.project).cloned().ok_or_else(|| {
                SecretError::Config(format!("project \"{}\" has no id", r.project))
            })?;
            (project_id, guard.policy.min_value_len)
        };
        {
            let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            c.purge_expired(now);
            if let Some(hit) = c.get(r, now) {
                return Ok((hit.value.duplicate(), true));
            }
        }
        let fetched = self
            .client
            .get_secret(&project_id, &r.environment, &r.path, &r.key)
            .await?;
        // Learn it before anything else can echo it.
        // Fail closed: a value the redactor cannot handle safely is never used.
        if let Err(why) = redactor().try_register(&r.key, fetched.value.expose_secret()) {
            // Still learn its bracket-free encodings, in case it is echoed.
            redactor().register(&r.key, fetched.value.expose_secret());
            return Err(SecretError::Unredactable(r.to_string(), why.to_string()));
        }
        if fetched.value.len() < min_value_len {
            return Err(SecretError::TooShort(r.to_string(), min_value_len));
        }
        let out = fetched.value.duplicate();
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).insert(
            r.clone(),
            Cached {
                value: fetched.value,
            },
            Instant::now(),
        );
        Ok((out, false))
    }

    /// Drop every cached value (zeroized), e.g. after a rotation.
    pub fn forget_cached(&self) {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Learn every value in the folders Lucina may read (redactor only;
    /// nothing cached, nothing returned). Audited as `redactor-preload`.
    pub async fn preload_redaction(&self) -> Result<usize, SecretError> {
        let mut total = 0;
        for (scope, project_id) in self.scope_targets() {
            let res = self
                .client
                .for_each_value(&project_id, &scope.environment, &scope.path, |k, v| {
                    redactor().register(k, v);
                })
                .await;
            self.audit(
                &folder_ref(&scope),
                "redactor-preload",
                res.as_ref().map(|_| false),
            );
            total += res?;
        }
        Ok(total)
    }

    /// Names in the folders Lucina may read, set or missing, rotation and last
    /// use. Refs configured for tools but missing in Infisical show as not set.
    pub async fn status(&self) -> Result<Vec<SecretStatus>, SecretError> {
        let mut out: Vec<SecretStatus> = Vec::new();
        for (scope, project_id) in self.scope_targets() {
            let listed: Vec<SecretMeta> = self
                .client
                .list(&project_id, &scope.environment, &scope.path)
                .await?;
            let folder = if scope.path.is_empty() {
                "/".to_owned()
            } else {
                scope.path.clone()
            };
            for m in &listed {
                let r = SecretRef {
                    project: scope.project.clone(),
                    environment: scope.environment.clone(),
                    path: m.path.clone().unwrap_or_else(|| folder.clone()),
                    key: m.key.clone(),
                };
                if out.iter().any(|s| s.reference == r.to_string()) {
                    continue;
                }
                let users = self.used_by(&r);
                out.push(self.status_line(&r, true, m.version, m.updated_at.clone(), users));
            }
        }
        // Refs configured for tools but not in Infisical: missing.
        for (setting, raw) in &self.cfg.refs {
            let Ok(r) = SecretRef::parse(raw) else {
                continue;
            };
            if out.iter().any(|s| s.reference == r.to_string()) {
                continue;
            }
            out.push(self.status_line(&r, false, None, None, vec![setting.clone()]));
        }
        out.sort_by(|a, b| a.reference.cmp(&b.reference));
        Ok(out)
    }

    /// The tool settings that name exactly this ref.
    fn used_by(&self, r: &SecretRef) -> Vec<String> {
        self.cfg
            .refs
            .iter()
            .filter(|(_, raw)| {
                SecretRef::parse(raw).is_ok_and(|p| {
                    p.project == r.project
                        && p.environment == r.environment
                        && p.key == r.key
                        && p.path == r.path
                })
            })
            .map(|(setting, _)| setting.clone())
            .collect()
    }

    /// Why the policy refuses this ref, in the words for an owner.
    fn refusal(&self, r: &SecretRef) -> Option<String> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .policy
            .check(r)
            .err()
            .map(|e| match e {
                SecretError::Denied(_, why) => why,
                other => other.to_string(),
            })
    }

    fn status_line(
        &self,
        r: &SecretRef,
        set: bool,
        version: Option<u64>,
        last_rotated: Option<String>,
        used_by: Vec<String>,
    ) -> SecretStatus {
        let last = self.audit.last_use(&r.key);
        let refused = self.refusal(r);
        let refused = refused.or_else(|| {
            hard_denied(&r.key, &r.path)
                .map(|t| format!("looks like a login, sudo or root password (\"{t}\")"))
        });
        SecretStatus {
            name: r.key.clone(),
            reference: r.to_string(),
            set,
            used_by,
            version,
            last_rotated,
            last_used: last.as_ref().map(|e| e.ts.clone()),
            last_used_by: last.map(|e| e.tool),
            refused,
        }
    }

    /// The audit log, newest first.
    pub fn audit_entries(
        &self,
        limit: usize,
        name: Option<&str>,
        tool: Option<&str>,
    ) -> Vec<AuditEntry> {
        self.audit.entries(limit.clamp(1, 200), name, tool)
    }
}
