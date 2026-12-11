//! The vault: the state in memory, both files sealed on disk.
//!
//! Every mutating call commits locally and hands back the [`Mutation`] that
//! describes it, so the caller can write it through to the backup Infisical
//! straight after. Nothing in here knows about the network: a change the
//! backup refused comes back to [`Vault::enqueue`] and waits in
//! `replication-queue.enc` for [`crate::backup`]'s retry loop.
//!
//! State is written under the lock — private temp file, fsync, rename — so a
//! reader never sees half a vault, and a crash leaves the previous one.
//!
//! A value is sealed under the row it belongs to (`project|environment|path|
//! key`), so the project id has to be resolved before sealing: a secret
//! written by slug and read by id is the same secret.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use chrono::{SecondsFormat, Utc};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::crypto::{self, MasterKey};
use crate::model::*;

/// The sealed vault.
pub const VAULT_FILE: &str = "vault.enc";
/// The sealed write-through backlog.
pub const QUEUE_FILE: &str = "replication-queue.enc";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Crypto(#[from] crypto::CryptoError),
    #[error("the vault file is not readable")]
    Json,
    #[error("no {0}")]
    NotFound(String),
    #[error("{0} already exists")]
    Exists(String),
    #[error("{0}")]
    Bad(String),
}

impl StoreError {
    /// The HTTP status this answer deserves.
    pub fn status(&self) -> u16 {
        match self {
            StoreError::NotFound(_) => 404,
            StoreError::Exists(_) => 409,
            StoreError::Bad(_) => 400,
            _ => 500,
        }
    }
}

/// `now`, as Infisical prints it.
pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// `now` in unix milliseconds: session lifetimes survive a restart.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

fn new_id() -> String {
    Uuid::new_v4().simple().to_string()
}

/// One secret as it arrived from the backup vault: still in the clear, because
/// the local project id it will be sealed under is only known while merging.
#[derive(Debug, Clone)]
pub struct ImportSecret {
    pub environment: String,
    pub path: String,
    pub key: String,
    pub value: String,
    pub comment: String,
}

/// One project from the backup vault.
#[derive(Debug, Clone)]
pub struct ImportProject {
    /// Its id over there, which is how a local project finds it again.
    pub backup_project_id: String,
    pub name: String,
    pub slug: String,
    pub environments: Vec<Environment>,
    pub folders: Vec<(String, String)>,
    pub secrets: Vec<ImportSecret>,
}

/// Everything the backup said, ready to merge.
#[derive(Debug, Clone, Default)]
pub struct ImportBatch {
    pub projects: Vec<ImportProject>,
}

/// What an import changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCounts {
    pub projects: usize,
    pub folders: usize,
    pub secrets: usize,
    pub updated: usize,
}

/// The live vault. Share it in an `Arc`: every method takes `&self`.
pub struct Vault {
    dir: PathBuf,
    key: MasterKey,
    state: Mutex<VaultState>,
    queue: Mutex<Queue>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.lock_state();
        f.debug_struct("Vault")
            .field("dir", &self.dir)
            .field("projects", &state.projects.len())
            .field("secrets", &state.secrets.len())
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl Vault {
    /// Read `vault.enc` and `replication-queue.enc` from `dir`, or start empty.
    /// A file that will not open is an error and never a blank slate: silently
    /// beginning again with an empty vault would lose everything.
    pub fn open(dir: PathBuf, key: MasterKey) -> Result<Self, StoreError> {
        crypto::ensure_private_dir(&dir)?;
        let state = match std::fs::read(dir.join(VAULT_FILE)) {
            Ok(blob) => serde_json::from_slice(&crypto::open(&key, VAULT_FILE, &blob)?)
                .map_err(|_| StoreError::Json)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => VaultState::default(),
            Err(e) => return Err(StoreError::Crypto(e.into())),
        };
        let queue = match std::fs::read(dir.join(QUEUE_FILE)) {
            Ok(blob) => serde_json::from_slice(&crypto::open(&key, QUEUE_FILE, &blob)?)
                .map_err(|_| StoreError::Json)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Queue::default(),
            Err(e) => return Err(StoreError::Crypto(e.into())),
        };
        let vault = Self {
            dir,
            key,
            state: Mutex::new(state),
            queue: Mutex::new(queue),
        };
        let state = vault.lock_state();
        vault.persist(&*state, VAULT_FILE)?;
        drop(state);
        let queue = vault.lock_queue();
        vault.persist(&*queue, QUEUE_FILE)?;
        drop(queue);
        Ok(vault)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn key(&self) -> &MasterKey {
        &self.key
    }

    fn lock_state(&self) -> MutexGuard<'_, VaultState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn persist<T: serde::Serialize>(&self, what: &T, file: &str) -> Result<(), StoreError> {
        let mut plain = serde_json::to_vec(what).map_err(|_| StoreError::Json)?;
        let blob = crypto::seal(&self.key, file, &plain)?;
        plain.zeroize();
        crypto::write_private(&self.dir.join(file), &blob)?;
        Ok(())
    }

    /// Apply `f` to the state and write it back, all under the lock. `f` must
    /// not reach for the state again: the mutex is not reentrant.
    fn change<T>(
        &self,
        f: impl FnOnce(&Vault, &mut VaultState) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut state = self.lock_state();
        let out = f(self, &mut state)?;
        self.persist(&*state, VAULT_FILE)?;
        Ok(out)
    }

    fn change_queue<T>(
        &self,
        f: impl FnOnce(&mut Queue) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut queue = self.lock_queue();
        let out = f(&mut queue)?;
        self.persist(&*queue, QUEUE_FILE)?;
        Ok(out)
    }

    // ---- identities and access tokens ------------------------------------

    /// Add a machine identity, or rotate the secret of one already there.
    /// The second value says whether anything changed.
    pub fn seed_identity(
        &self,
        name: &str,
        client_id: &str,
        client_secret: &str,
        role: Role,
    ) -> Result<(Identity, bool), StoreError> {
        let name = name.trim();
        let client_id = client_id.trim();
        if name.is_empty() || client_id.is_empty() {
            return Err(StoreError::Bad(
                "an identity needs a name and a client id".into(),
            ));
        }
        if client_secret.is_empty() {
            return Err(StoreError::Bad("an identity needs a client secret".into()));
        }
        let hash = crypto::digest(client_secret);
        let name = name.to_string();
        let client_id = client_id.to_string();
        self.change(|_, s| {
            if let Some(existing) = s.identities.iter_mut().find(|i| i.client_id == client_id) {
                if existing.client_secret_hash == hash {
                    return Ok((existing.clone(), false));
                }
                existing.client_secret_hash = hash;
                existing.role = role;
                return Ok((existing.clone(), true));
            }
            let identity = Identity {
                id: new_id(),
                name,
                client_id,
                client_secret_hash: hash,
                role,
                created_at: now_rfc3339(),
            };
            s.identities.push(identity.clone());
            Ok((identity, true))
        })
    }

    /// The identity these credentials belong to, comparing digests in
    /// constant time. `None` says no without saying which half was wrong.
    pub fn check_login(&self, client_id: &str, client_secret: &str) -> Option<Identity> {
        let want = crypto::digest(client_secret);
        let client_id = client_id.trim();
        self.lock_state()
            .identities
            .iter()
            .find(|i| {
                crypto::ct_eq(&i.client_id, client_id)
                    && crypto::ct_eq(&i.client_secret_hash, &want)
            })
            .cloned()
    }

    pub fn identities(&self) -> Vec<Identity> {
        self.lock_state().identities.clone()
    }

    pub fn identity_count(&self) -> usize {
        self.lock_state().identities.len()
    }

    /// Mint an access token. The token itself is handed back once; the vault
    /// keeps only its digest.
    pub fn issue_token(
        &self,
        identity_id: &str,
        ttl_secs: u64,
        max_ttl_secs: u64,
    ) -> Result<String, StoreError> {
        let token = crypto::token_hex(32);
        let hash = crypto::digest(&token);
        let identity_id = identity_id.to_string();
        let max_secs = if max_ttl_secs == 0 {
            ttl_secs
        } else {
            max_ttl_secs
        };
        self.change(|_, s| {
            if !s.identities.iter().any(|i| i.id == identity_id) {
                return Err(StoreError::NotFound("identity".into()));
            }
            let now = now_ms();
            s.sessions.retain(|x| x.expires_at_ms > now);
            // A token is never minted longer-lived than its own maximum.
            let ttl = ttl_secs.min(max_secs).max(1);
            s.sessions.push(Session {
                token_hash: hash.clone(),
                identity_id: identity_id.clone(),
                issued_at_ms: now,
                expires_at_ms: millis_after(now, ttl),
                max_until_ms: millis_after(now, max_secs),
            });
            Ok(())
        })?;
        Ok(token)
    }

    /// Whose token this is, while it is valid.
    pub fn session_for(&self, token: &str) -> Option<(Session, Identity)> {
        let hash = crypto::digest(token);
        let now = now_ms();
        let state = self.lock_state();
        let session = state
            .sessions
            .iter()
            .find(|s| crypto::ct_eq(&s.token_hash, &hash) && s.expires_at_ms > now)?
            .clone();
        let identity = state
            .identities
            .iter()
            .find(|i| i.id == session.identity_id)?
            .clone();
        Some((session, identity))
    }

    /// A fresh token inside the same maximum lifetime; the old one dies here.
    pub fn renew_token(
        &self,
        token: &str,
        ttl_secs: u64,
    ) -> Result<(String, Identity, u64), StoreError> {
        let (session, identity) = self
            .session_for(token)
            .ok_or_else(|| StoreError::Bad("the access token is not valid".into()))?;
        let now = now_ms();
        if now >= session.max_until_ms {
            return Err(StoreError::Bad(
                "this token has reached its maximum lifetime: log in again".into(),
            ));
        }
        let left_secs = session
            .max_until_ms
            .saturating_sub(now)
            .div_ceil(1000)
            .max(1);
        let ttl = ttl_secs.min(left_secs).max(1);
        let fresh = crypto::token_hex(32);
        let hash = crypto::digest(&fresh);
        let spent = session.token_hash.clone();
        let identity_id = identity.id.clone();
        self.change(|_, s| {
            s.sessions.retain(|x| x.token_hash != spent);
            let now = now_ms();
            s.sessions.retain(|x| x.expires_at_ms > now);
            s.sessions.push(Session {
                token_hash: hash,
                identity_id,
                issued_at_ms: now,
                expires_at_ms: millis_after(now, ttl).min(session.max_until_ms),
                max_until_ms: session.max_until_ms,
            });
            Ok(())
        })?;
        Ok((fresh, identity, ttl))
    }

    /// Sign an identity out everywhere (its secret just rotated).
    pub fn drop_tokens_for(&self, identity_id: &str) {
        let identity_id = identity_id.to_string();
        let _ = self.change(|_, s| {
            s.sessions.retain(|x| x.identity_id != identity_id);
            Ok(())
        });
    }

    // ---- projects and environments ---------------------------------------

    pub fn projects(&self) -> Vec<Project> {
        self.lock_state().projects.clone()
    }

    /// By id or by slug, whichever matches.
    pub fn project(&self, id_or_slug: &str) -> Option<Project> {
        let want = id_or_slug.trim().to_string();
        self.lock_state()
            .projects
            .iter()
            .find(|p| p.id == want || p.slug == want)
            .cloned()
    }

    pub fn project_count(&self) -> usize {
        self.lock_state().projects.len()
    }

    pub fn create_project(
        &self,
        name: &str,
        slug: Option<&str>,
    ) -> Result<(Project, Mutation), StoreError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(StoreError::Bad("projectName is required".into()));
        }
        let given = slug.map(str::trim).filter(|s| !s.is_empty());
        if let Some(raw) = given {
            // A slug the caller chose is used as it stands, so it has to be one
            // the API would accept; only a missing one is invented from the
            // name.
            if !valid_slug(raw) {
                return Err(StoreError::Bad(format!("\"{raw}\" is not a usable slug")));
            }
        }
        let slug = match given {
            Some(raw) => raw.to_string(),
            None => slug_from_name_of(name),
        };
        if !valid_slug(&slug) {
            return Err(StoreError::Bad(format!(
                "\"{slug}\" is not a usable project name"
            )));
        }
        let name = name.to_string();
        self.change(|v, s| {
            if s.projects.iter().any(|p| p.slug == slug) {
                return Err(StoreError::Exists(format!("project \"{slug}\"")));
            }
            let project = Project {
                id: new_id(),
                name,
                slug: slug.clone(),
                environments: default_environments(),
                backup_project_id: None,
                created_at: now_rfc3339(),
            };
            s.projects.push(project.clone());
            let job = v.job(MutationKind::CreateProject, &project.id, None, |m| {
                m.name = Some(slug.clone());
            });
            Ok((project, job))
        })
    }

    /// Where this project lives on the backup Infisical, once it is there.
    pub fn set_backup_project_id(
        &self,
        project_id: &str,
        backup_id: &str,
    ) -> Result<(), StoreError> {
        let project_id = project_id.to_string();
        let backup_id = backup_id.to_string();
        self.change(|_, s| {
            let project =
                find_mut(s, &project_id).ok_or_else(|| StoreError::NotFound("project".into()))?;
            project.backup_project_id = Some(backup_id);
            Ok(())
        })
    }

    pub fn add_environment(
        &self,
        project_id: &str,
        slug: &str,
        name: Option<&str>,
    ) -> Result<(Environment, Mutation), StoreError> {
        let Some(project) = self.project(project_id) else {
            return Err(StoreError::NotFound(format!("project {project_id}")));
        };
        let slug = slug.trim().to_lowercase();
        if !valid_environment(&slug) {
            return Err(StoreError::Bad(format!(
                "\"{slug}\" is not a usable environment name"
            )));
        }
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(&slug)
            .to_string();
        let backup = project.backup_project_id.clone();
        let id = project.id.clone();
        self.change(|v, s| {
            let project = find_mut(s, &id).ok_or_else(|| StoreError::NotFound("project".into()))?;
            if project.environments.iter().any(|e| e.slug == slug) {
                return Err(StoreError::Exists(format!("environment \"{slug}\"")));
            }
            let env = Environment {
                slug: slug.clone(),
                name: name.clone(),
            };
            project.environments.push(env.clone());
            let job = v.job(
                MutationKind::CreateEnvironment,
                &project.id,
                backup.as_deref(),
                |m| {
                    m.environment = slug.clone();
                    m.comment = Some(name.clone());
                },
            );
            Ok((env, job))
        })
    }

    // ---- folders ---------------------------------------------------------

    /// The folders one step under `path` in one project and environment.
    pub fn folders(&self, project_id: &str, environment: &str, path: &str) -> Vec<Folder> {
        let Some(project) = self.project(project_id) else {
            return Vec::new();
        };
        let want = normalize_path(path);
        self.lock_state()
            .folders
            .iter()
            .filter(|f| {
                f.project_id == project.id
                    && f.environment == environment
                    && parent_of(&f.path) == want
            })
            .cloned()
            .collect()
    }

    pub fn create_folder(
        &self,
        project_id: &str,
        environment: &str,
        path: &str,
    ) -> Result<(Folder, Mutation), StoreError> {
        let Some(project) = self.project(project_id) else {
            return Err(StoreError::NotFound(format!("project {project_id}")));
        };
        if !project.environments.iter().any(|e| e.slug == environment) {
            return Err(StoreError::Bad(format!(
                "the project has no environment \"{environment}\""
            )));
        }
        let path = normalize_path(path);
        if path == "/" {
            return Err(StoreError::Bad("a folder needs a name".into()));
        }
        let (id, backup) = (project.id.clone(), project.backup_project_id.clone());
        let environment = environment.to_string();
        self.change(|v, s| {
            if s.folders
                .iter()
                .any(|f| f.project_id == id && f.environment == environment && f.path == path)
            {
                return Err(StoreError::Exists(format!("folder \"{path}\"")));
            }
            let folder = Folder {
                id: new_id(),
                project_id: id.clone(),
                environment: environment.clone(),
                path: path.clone(),
            };
            s.folders.push(folder.clone());
            let job = v.job(MutationKind::CreateFolder, &id, backup.as_deref(), |m| {
                m.environment = environment.clone();
                m.path = path.clone();
            });
            Ok((folder, job))
        })
    }

    // ---- secrets ---------------------------------------------------------

    /// The aad a value is sealed under: its own row, and nothing else.
    pub fn value_aad(project_id: &str, environment: &str, path: &str, key: &str) -> String {
        format!("{project_id}|{environment}|{path}|{key}")
    }

    pub fn seal_value(
        &self,
        project_id: &str,
        environment: &str,
        path: &str,
        key: &str,
        value: &str,
    ) -> Result<String, StoreError> {
        Ok(self
            .key
            .seal_value(&Self::value_aad(project_id, environment, path, key), value)?)
    }

    /// The value of a secret, for a caller that asked to see it.
    pub fn open_value(&self, secret: &Secret) -> Result<String, StoreError> {
        Ok(self.key.open_value(
            &Self::value_aad(
                &secret.project_id,
                &secret.environment,
                &secret.path,
                &secret.key,
            ),
            &secret.value,
        )?)
    }

    pub fn secret(
        &self,
        project_id: &str,
        environment: &str,
        path: &str,
        key: &str,
    ) -> Option<Secret> {
        let project = self.project(project_id)?;
        let want = normalize_path(path);
        self.lock_state()
            .secrets
            .iter()
            .find(|s| {
                s.project_id == project.id
                    && s.environment == environment
                    && s.path == want
                    && s.key == key
            })
            .cloned()
    }

    /// The secrets in `path`, or below it when `recursive`. No path: all of them.
    pub fn list_secrets(
        &self,
        project_id: &str,
        environment: &str,
        path: Option<&str>,
        recursive: bool,
    ) -> Vec<Secret> {
        let state = self.lock_state();
        let want = project_id.trim();
        let Some(project) = state
            .projects
            .iter()
            .find(|p| p.id == want || p.slug == want)
        else {
            return Vec::new();
        };
        let scope = path.map(normalize_path);
        state
            .secrets
            .iter()
            .filter(|s| {
                s.project_id == project.id
                    && s.environment == environment
                    && match &scope {
                        // The root is its own case: every path already starts
                        // with "/", so "{root}/" would match nothing.
                        None => true,
                        Some(want) => {
                            &s.path == want
                                || (recursive
                                    && (want == "/" || s.path.starts_with(&format!("{want}/"))))
                        }
                    }
            })
            .cloned()
            .collect()
    }

    pub fn secret_count(&self) -> usize {
        self.lock_state().secrets.len()
    }

    /// Create a secret, or replace its value and bump its version.
    pub fn put_secret(
        &self,
        project_id: &str,
        environment: &str,
        path: &str,
        key: &str,
        value: &str,
        comment: Option<&str>,
    ) -> Result<(Secret, Mutation), StoreError> {
        if !valid_secret_key(key) {
            return Err(StoreError::Bad(format!("\"{key}\" is not a secret name")));
        }
        if value.is_empty() {
            return Err(StoreError::Bad("secretValue is required".into()));
        }
        let project = self
            .project(project_id)
            .ok_or_else(|| StoreError::NotFound(format!("project {project_id}")))?;
        if !project.environments.iter().any(|e| e.slug == environment) {
            return Err(StoreError::Bad(format!(
                "the project has no environment \"{environment}\""
            )));
        }
        let (id, backup) = (project.id.clone(), project.backup_project_id.clone());
        let path = normalize_path(path);
        let environment = environment.to_string();
        let key = key.to_string();
        let comment = comment.map(str::to_string);
        let sealed = self.seal_value(&id, &environment, &path, &key, value)?;
        self.change(|v, s| {
            let now = now_rfc3339();
            let here = s.secrets.iter().position(|x| {
                x.project_id == id && x.environment == environment && x.path == path && x.key == key
            });
            let record = match here {
                Some(i) => {
                    let mut old = s.secrets[i].clone();
                    old.value = sealed.clone();
                    old.version += 1;
                    old.updated_at = now;
                    if let Some(c) = &comment {
                        old.comment = c.clone();
                    }
                    s.secrets[i] = old.clone();
                    old
                }
                None => {
                    let record = Secret {
                        id: new_id(),
                        project_id: id.clone(),
                        environment: environment.clone(),
                        path: path.clone(),
                        key: key.clone(),
                        value: sealed.clone(),
                        comment: comment.clone().unwrap_or_default(),
                        version: 1,
                        created_at: now.clone(),
                        updated_at: now,
                    };
                    s.secrets.push(record.clone());
                    record
                }
            };
            let job = v.job(MutationKind::UpsertSecret, &id, backup.as_deref(), |m| {
                m.environment = record.environment.clone();
                m.path = record.path.clone();
                m.key = record.key.clone();
                m.value = Some(record.value.clone());
                m.comment = Some(record.comment.clone());
            });
            Ok((record, job))
        })
    }

    /// Rename, move or revalue a secret. The value is resealed for the row it
    /// ends up in, and one job carries the whole move to the backup.
    #[allow(clippy::too_many_arguments)]
    pub fn patch_secret(
        &self,
        project_id: &str,
        environment: &str,
        path: &str,
        key: &str,
        new_key: Option<&str>,
        new_path: Option<&str>,
        value: Option<&str>,
        comment: Option<&str>,
    ) -> Result<(Secret, Mutation), StoreError> {
        let project = self
            .project(project_id)
            .ok_or_else(|| StoreError::NotFound(format!("project {project_id}")))?;
        if !project.environments.iter().any(|e| e.slug == environment) {
            return Err(StoreError::Bad(format!(
                "the project has no environment \"{environment}\""
            )));
        }
        let from_path = normalize_path(path);
        let to_path = new_path
            .map(normalize_path)
            .unwrap_or_else(|| from_path.clone());
        let to_key = new_key
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .unwrap_or(key)
            .to_string();
        if new_key.is_some() && !valid_secret_key(&to_key) {
            return Err(StoreError::Bad(format!(
                "\"{to_key}\" is not a secret name"
            )));
        }
        let moved = to_key != key || to_path != from_path;
        let (id, backup) = (project.id.clone(), project.backup_project_id.clone());
        let environment = environment.to_string();
        let key = key.to_string();
        let comment = comment.map(str::to_string);
        // A new value is sealed for the row it lands on; the old one is
        // resealed here so a move does not strand it under the old aad.
        let sealed = match value {
            Some("") => return Err(StoreError::Bad("newValue cannot be empty".into())),
            Some(v) => Some(self.seal_value(&id, &environment, &to_path, &to_key, v)?),
            None => None,
        };
        let kind = if moved {
            MutationKind::RenameSecret
        } else {
            MutationKind::UpsertSecret
        };
        self.change(|v, s| {
            let here = s
                .secrets
                .iter()
                .position(|x| {
                    x.project_id == id
                        && x.environment == environment
                        && x.path == from_path
                        && x.key == key
                })
                .ok_or_else(|| StoreError::NotFound(format!("secret {key}")))?;
            if moved
                && s.secrets.iter().any(|x| {
                    x.project_id == id
                        && x.environment == environment
                        && x.path == to_path
                        && x.key == to_key
                })
            {
                return Err(StoreError::Exists(format!("secret {to_key}")));
            }
            let old = s.secrets[here].clone();
            let sealed_value = match (&sealed, moved) {
                (Some(new), _) => new.clone(),
                (None, true) => {
                    let mut plain = v.key.open_value(
                        &Vault::value_aad(&id, &environment, &from_path, &key),
                        &old.value,
                    )?;
                    let re = v.key.seal_value(
                        &Vault::value_aad(&id, &environment, &to_path, &to_key),
                        &plain,
                    )?;
                    plain.zeroize();
                    re
                }
                (None, false) => old.value.clone(),
            };
            let record = Secret {
                id: old.id.clone(),
                project_id: id.clone(),
                environment: environment.clone(),
                path: to_path.clone(),
                key: to_key.clone(),
                comment: comment.clone().unwrap_or(old.comment.clone()),
                version: old.version + 1,
                value: sealed_value,
                created_at: old.created_at.clone(),
                updated_at: now_rfc3339(),
            };
            s.secrets[here] = record.clone();
            let job = v.job(kind, &id, backup.as_deref(), |m| {
                m.environment = record.environment.clone();
                // A rename has to say where the secret sits over there today,
                // which is the row it is leaving, not the one it arrived at.
                m.path = if moved {
                    from_path.clone()
                } else {
                    record.path.clone()
                };
                m.key = if moved {
                    key.clone()
                } else {
                    record.key.clone()
                };
                m.new_key = moved.then(|| to_key.clone());
                m.new_path = moved.then(|| to_path.clone());
                m.value = Some(record.value.clone());
                m.comment = Some(record.comment.clone());
            });
            Ok((record, job))
        })
    }

    pub fn delete_secret(
        &self,
        project_id: &str,
        environment: &str,
        path: &str,
        key: &str,
    ) -> Result<(Secret, Mutation), StoreError> {
        let project = self
            .project(project_id)
            .ok_or_else(|| StoreError::NotFound(format!("project {project_id}")))?;
        let (id, backup) = (project.id.clone(), project.backup_project_id.clone());
        let path = normalize_path(path);
        self.change(|v, s| {
            let here = s
                .secrets
                .iter()
                .position(|x| {
                    x.project_id == id
                        && x.environment == environment
                        && x.path == path
                        && x.key == key
                })
                .ok_or_else(|| StoreError::NotFound(format!("secret {key}")))?;
            let record = s.secrets.remove(here);
            let job = v.job(MutationKind::DeleteSecret, &id, backup.as_deref(), |m| {
                m.environment = record.environment.clone();
                m.path = record.path.clone();
                m.key = record.key.clone();
            });
            Ok((record, job))
        })
    }

    // ---- the write-through backlog ---------------------------------------

    /// The jobs still waiting, in order.
    pub fn pending(&self) -> Vec<Mutation> {
        self.lock_queue().items.clone()
    }

    pub fn pending_count(&self) -> usize {
        self.lock_queue().items.len()
    }

    /// Park a change the backup refused, with the reason for the status page.
    /// `attempts` decides how long it waits before the worker tries again.
    pub fn enqueue(&self, mut job: Mutation, error: &str) -> Result<(), StoreError> {
        job.attempts = job.attempts.saturating_add(1);
        job.last_error = Some(cut(error, 200));
        job.next_try_ms = now_ms().saturating_add(backoff_ms(job.attempts));
        self.change_queue(|q| {
            if !q.items.iter().any(|x| x.id == job.id) {
                q.items.push(job.clone());
            }
            q.last_error = job.last_error.clone();
            Ok(())
        })
    }

    /// Take everything waiting (a manual flush does not wait for backoff).
    pub fn take_all(&self) -> Result<Vec<Mutation>, StoreError> {
        self.change_queue(|q| Ok(std::mem::take(&mut q.items)))
    }

    /// Take what is due, up to `max`, so the worker does not hammer a backup
    /// that is down. Taking a job out first means a crash between an attempt
    /// and its result cannot apply it twice.
    pub fn take_due(&self, max: usize) -> Result<Vec<Mutation>, StoreError> {
        let now = now_ms();
        self.change_queue(|q| {
            let due: Vec<Mutation> = q
                .items
                .iter()
                .filter(|m| m.next_try_ms <= now)
                .take(max)
                .cloned()
                .collect();
            let ids: Vec<String> = due.iter().map(|m| m.id.clone()).collect();
            q.items.retain(|m| !ids.contains(&m.id));
            Ok(due)
        })
    }

    /// One job landed: that is a sync.
    pub fn note_replicated(&self) -> Result<(), StoreError> {
        self.change_queue(|q| {
            q.last_synced_at = Some(now_rfc3339());
            if q.items.is_empty() {
                q.last_error = None;
            }
            Ok(())
        })
    }

    /// Empty the backlog (an import made the backup the truth).
    pub fn clear_queue(&self) -> Result<usize, StoreError> {
        self.change_queue(|q| {
            let n = q.items.len();
            q.items.clear();
            q.last_error = None;
            Ok(n)
        })
    }

    pub fn queue_summary(&self) -> (Option<String>, Option<String>, usize) {
        let q = self.lock_queue();
        (
            q.last_synced_at.clone(),
            q.last_error.clone(),
            q.items.len(),
        )
    }

    /// Fold a backup import into the vault in one write.
    pub fn merge_import(&self, mut batch: ImportBatch) -> Result<ImportCounts, StoreError> {
        self.change(|v, s| {
            let mut counts = ImportCounts::default();
            for project in &mut batch.projects {
                let here = s
                    .projects
                    .iter()
                    .position(|p| {
                        p.backup_project_id.as_deref() == Some(project.backup_project_id.as_str())
                            || p.slug == project.slug
                    })
                    .map(|i| s.projects[i].id.clone());
                let id = match here {
                    Some(id) => id,
                    None => {
                        let id = new_id();
                        s.projects.push(Project {
                            id: id.clone(),
                            name: project.name.clone(),
                            slug: project.slug.clone(),
                            environments: project.environments.clone(),
                            backup_project_id: Some(project.backup_project_id.clone()),
                            created_at: now_rfc3339(),
                        });
                        counts.projects += 1;
                        id
                    }
                };
                // Each block below borrows the state once and lets go again: a
                // `&mut Project` held across a `s.folders.push` would not
                // compile, and would be a needless rope on the same struct.
                {
                    let local = find_mut(s, &id).expect("the project is here");
                    for env in &project.environments {
                        if !local.environments.iter().any(|e| e.slug == env.slug) {
                            local.environments.push(env.clone());
                        }
                    }
                    local.backup_project_id = Some(project.backup_project_id.clone());
                }

                for (environment, path) in &project.folders {
                    let seen = s.folders.iter().any(|f| {
                        f.project_id == id && &f.environment == environment && &f.path == path
                    });
                    if !seen {
                        s.folders.push(Folder {
                            id: new_id(),
                            project_id: id.clone(),
                            environment: environment.clone(),
                            path: path.clone(),
                        });
                        counts.folders += 1;
                    }
                }

                let mut environments: Vec<String> = s
                    .projects
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| p.environments.iter().map(|e| e.slug.clone()).collect())
                    .unwrap_or_default();

                for secret in &mut project.secrets {
                    if !environments.iter().any(|e| e == &secret.environment) {
                        if let Some(local) = find_mut(s, &id) {
                            local.environments.push(Environment {
                                slug: secret.environment.clone(),
                                name: secret.environment.clone(),
                            });
                        }
                        environments.push(secret.environment.clone());
                    }
                    let path = normalize_path(&secret.path);
                    let at = s.secrets.iter().position(|x| {
                        x.project_id == id
                            && x.environment == secret.environment
                            && x.path == path
                            && x.key == secret.key
                    });
                    // A fresh nonce seals the same value differently every
                    // time, so "did this change?" is only answerable on the
                    // plaintext: an import that finds the value it already has
                    // must not bump a version.
                    let unchanged = match at {
                        Some(i) => v
                            .open_value(&s.secrets[i])
                            .is_ok_and(|plain| plain == secret.value),
                        None => false,
                    };
                    if unchanged {
                        secret.value.zeroize();
                        continue;
                    }
                    let sealed =
                        v.seal_value(&id, &secret.environment, &path, &secret.key, &secret.value)?;
                    secret.value.zeroize();
                    match at {
                        Some(i) => {
                            let row = &mut s.secrets[i];
                            row.value = sealed;
                            row.version += 1;
                            row.updated_at = now_rfc3339();
                            counts.updated += 1;
                        }
                        None => {
                            s.secrets.push(Secret {
                                id: new_id(),
                                project_id: id.clone(),
                                environment: secret.environment.clone(),
                                path,
                                key: secret.key.clone(),
                                value: sealed,
                                comment: secret.comment.clone(),
                                version: 1,
                                created_at: now_rfc3339(),
                                updated_at: now_rfc3339(),
                            });
                            counts.secrets += 1;
                        }
                    }
                }
            }
            Ok(counts)
        })
    }

    /// A job describing one committed change, so the caller can write it
    /// through. `fill` adds what the kind needs; it never reads the state,
    /// because a job is decided from what the caller already holds.
    fn job(
        &self,
        kind: MutationKind,
        project_id: &str,
        backup_project_id: Option<&str>,
        fill: impl FnOnce(&mut Mutation),
    ) -> Mutation {
        let mut m = Mutation {
            id: new_id(),
            kind,
            project_id: project_id.to_string(),
            backup_project_id: backup_project_id.map(str::to_string),
            environment: String::new(),
            path: String::new(),
            key: String::new(),
            new_key: None,
            new_path: None,
            value: None,
            comment: None,
            name: None,
            attempts: 0,
            next_try_ms: 0,
            enqueued_at: now_rfc3339(),
            last_error: None,
        };
        fill(&mut m);
        m
    }
}

fn find_mut<'a>(s: &'a mut VaultState, id: &str) -> Option<&'a mut Project> {
    s.projects.iter_mut().find(|p| p.id == id || p.slug == id)
}

/// `"/a/b"` -> `"/a"`; `"/a"` and `"/"` -> `"/"`.
pub fn parent_of(path: &str) -> String {
    let path = normalize_path(path);
    match path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => path[..i].to_string(),
    }
}

/// A project slug out of a display name, the way Infisical does it.
pub fn slug_from_name_of(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(64).collect();
    if out.is_empty() {
        return "project".to_string();
    }
    out
}

/// A reason short enough for a status field, and never a value.
pub fn cut(text: &str, max: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= max {
        return t.to_string();
    }
    let mut out: String = t.chars().take(max).collect();
    out.push('…');
    out
}

/// How long a job that failed `attempts` times is left alone.
fn backoff_ms(attempts: u32) -> u64 {
    match attempts {
        0 | 1 => 1_000,
        2 => 5_000,
        3 => 15_000,
        4 => 60_000,
        5 => 180_000,
        _ => 600_000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fresh() -> Vault {
        let dir = tempfile::tempdir().unwrap().keep();
        Vault::open(dir, crypto::MasterKey::generate().unwrap()).unwrap()
    }

    fn project(v: &Vault) -> Project {
        v.create_project("Lucina", None).unwrap().0
    }

    #[test]
    fn a_new_vault_is_empty_and_private() {
        let v = fresh();
        assert_eq!(v.project_count(), 0);
        assert_eq!(v.secret_count(), 0);
        assert_eq!(v.pending_count(), 0);
        assert_eq!(
            std::fs::metadata(v.dir()).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for file in [VAULT_FILE, QUEUE_FILE] {
            let path = v.dir().join(file);
            assert!(path.exists(), "{file}");
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn projects_start_with_three_environments() {
        let v = fresh();
        let p = project(&v);
        assert_eq!(p.slug, "lucina");
        assert_eq!(v.project(&p.id).unwrap().slug, "lucina");
        assert_eq!(v.project("lucina").unwrap().id, p.id);
        assert!(v.create_project("Lucina again", Some("lucina")).is_err());
        assert!(v.create_project("   ", None).is_err());
        assert!(v.create_project("Real", Some("Bad Slug")).is_err());

        let (env, job) = v.add_environment(&p.id, "qa", Some("QA")).unwrap();
        assert_eq!(env.slug, "qa");
        assert_eq!(job.kind, MutationKind::CreateEnvironment);
        assert!(v.add_environment(&p.id, "qa", None).is_err());
        assert!(v.add_environment(&p.id, "QA!", None).is_err());
        assert!(v.add_environment("nowhere", "qa", None).is_err());
        assert_eq!(v.project(&p.id).unwrap().environments.len(), 4);
    }

    #[test]
    fn a_value_is_sealed_on_disk_and_opens_here() {
        let v = fresh();
        let p = project(&v);
        let (s, job) = v
            .put_secret(
                &p.id,
                "prod",
                "/lucina",
                "API_KEY",
                "hunter2-app-password",
                None,
            )
            .unwrap();
        assert_eq!(s.version, 1);
        assert!(!s.value.contains("hunter2"));
        assert_eq!(job.kind, MutationKind::UpsertSecret);
        assert!(job.backup_project_id.is_none());
        let on_disk = std::fs::read(v.dir().join(VAULT_FILE)).unwrap();
        assert!(
            !on_disk.windows(7).any(|w| w == b"hunter2"),
            "the file holds the value in the clear"
        );
        assert_eq!(v.open_value(&s).unwrap(), "hunter2-app-password");

        let (again, _) = v
            .put_secret(
                "lucina",
                "prod",
                "/lucina",
                "API_KEY",
                "third-eye-pass",
                Some("rotated"),
            )
            .unwrap();
        assert_eq!(again.version, 2);
        assert_eq!(again.id, s.id, "a slug names the same secret");
        assert_eq!(v.open_value(&again).unwrap(), "third-eye-pass");
        assert_eq!(again.comment, "rotated");
        assert_eq!(v.secret_count(), 1);
    }

    #[test]
    fn names_environments_and_values_are_checked() {
        let v = fresh();
        let p = project(&v);
        assert!(v
            .put_secret(&p.id, "quarter", "/", "KEY", "x", None)
            .is_err());
        assert!(v
            .put_secret(&p.id, "prod", "/", "two words", "x", None)
            .is_err());
        assert!(v.put_secret(&p.id, "prod", "/", "KEY", "", None).is_err());
        assert!(v
            .put_secret("nowhere", "prod", "/", "KEY", "x", None)
            .is_err());
        assert!(v
            .patch_secret(&p.id, "prod", "/", "KEY", None, None, Some(""), None)
            .is_err());
    }

    #[test]
    fn folders_nest_one_level_at_a_time() {
        let v = fresh();
        let p = project(&v);
        let (root, job) = v.create_folder(&p.id, "prod", "lucina").unwrap();
        assert_eq!(root.path, "/lucina");
        assert_eq!(job.kind, MutationKind::CreateFolder);
        assert!(job.backup_project_id.is_none(), "no backup project yet");
        let (child, _) = v.create_folder(&p.id, "prod", "/lucina/github/").unwrap();
        assert_eq!(child.path, "/lucina/github");
        v.create_folder(&p.id, "dev", "/lucina").unwrap();
        assert_eq!(v.folders(&p.id, "prod", "/").len(), 1);
        assert_eq!(v.folders(&p.id, "prod", "/lucina").len(), 1);
        assert_eq!(v.folders("lucina", "dev", "/lucina").len(), 0);
        assert!(v.create_folder(&p.id, "prod", "/lucina").is_err());
        assert!(v.create_folder(&p.id, "prod", "/").is_err());
        assert!(v.create_folder(&p.id, "quarter", "/x").is_err());
        assert_eq!(parent_of("/lucina/github"), "/lucina");
        assert_eq!(parent_of("/lucina"), "/");
        assert_eq!(parent_of("/"), "/");
    }

    #[test]
    fn listing_scopes_by_path_and_recurses() {
        let v = fresh();
        let p = project(&v);
        for (path, key) in [
            ("/", "TOP"),
            ("/lucina", "MID"),
            ("/lucina/github", "GH"),
            ("/lucina/github/deep", "DEEP"),
        ] {
            v.put_secret(&p.id, "prod", path, key, "example-vault-pass", None)
                .unwrap();
        }
        assert_eq!(v.list_secrets(&p.id, "prod", Some("/"), false).len(), 1);
        assert_eq!(v.list_secrets(&p.id, "prod", Some("/"), true).len(), 4);
        assert_eq!(
            v.list_secrets(&p.id, "prod", Some("/lucina"), true).len(),
            3
        );
        assert_eq!(
            v.list_secrets("lucina", "prod", Some("/lucina/github"), false)
                .len(),
            1
        );
        assert_eq!(v.list_secrets(&p.id, "prod", None, false).len(), 4);
        assert_eq!(v.list_secrets(&p.id, "dev", None, true).len(), 0);
        assert!(v.list_secrets("nowhere", "prod", None, true).is_empty());
    }

    #[test]
    fn a_rename_moves_the_value_and_reseals_it() {
        let v = fresh();
        let p = project(&v);
        v.put_secret(
            &p.id,
            "prod",
            "/lucina",
            "OLD_KEY",
            "old-name-password",
            None,
        )
        .unwrap();
        let (renamed, job) = v
            .patch_secret(
                &p.id,
                "prod",
                "/lucina",
                "OLD_KEY",
                Some("NEW_KEY"),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(renamed.key, "NEW_KEY");
        assert_eq!(renamed.version, 2);
        assert_eq!(v.open_value(&renamed).unwrap(), "old-name-password");
        assert_eq!(job.kind, MutationKind::RenameSecret);
        assert_eq!(job.key, "OLD_KEY");
        assert_eq!(job.new_key.as_deref(), Some("NEW_KEY"));
        assert!(v.secret(&p.id, "prod", "/lucina", "OLD_KEY").is_none());
        assert!(v
            .key()
            .open_value(
                &Vault::value_aad(&p.id, "prod", "/lucina", "OLD_KEY"),
                &renamed.value
            )
            .is_err());
        assert!(v
            .patch_secret(
                &p.id,
                "prod",
                "/lucina",
                "OLD_KEY",
                Some("X"),
                None,
                None,
                None
            )
            .is_err());
    }

    #[test]
    fn a_patch_can_move_and_revalue_at_once() {
        let v = fresh();
        let p = project(&v);
        v.put_secret(
            &p.id,
            "prod",
            "/lucina",
            "API_KEY",
            "first-value-pass",
            None,
        )
        .unwrap();
        let (s, job) = v
            .patch_secret(
                &p.id,
                "prod",
                "/lucina",
                "API_KEY",
                None,
                Some("/lucina/moved"),
                Some("second-value-pass"),
                Some("moved over"),
            )
            .unwrap();
        assert_eq!(s.path, "/lucina/moved");
        assert_eq!(s.comment, "moved over");
        assert_eq!(v.open_value(&s).unwrap(), "second-value-pass");
        assert_eq!(job.kind, MutationKind::RenameSecret);
        assert_eq!(job.path, "/lucina");
        assert_eq!(job.new_path.as_deref(), Some("/lucina/moved"));
        assert_eq!(job.key, "API_KEY");
        assert!(v
            .patch_secret(
                &p.id,
                "prod",
                "/lucina",
                "GONE",
                None,
                None,
                Some("x"),
                None
            )
            .is_err());
    }

    #[test]
    fn a_secret_can_be_deleted_once() {
        let v = fresh();
        let p = project(&v);
        v.put_secret(&p.id, "prod", "/", "BYE", "example-vault-pass", None)
            .unwrap();
        let (gone, job) = v.delete_secret(&p.id, "prod", "/", "BYE").unwrap();
        assert_eq!(gone.key, "BYE");
        assert_eq!(job.kind, MutationKind::DeleteSecret);
        assert!(v.delete_secret(&p.id, "prod", "/", "BYE").is_err());
        assert_eq!(v.secret_count(), 0);
    }

    #[test]
    fn identities_secrets_and_tokens() {
        let v = fresh();
        let (id, created) = v
            .seed_identity(
                "lucina",
                "client-lucina",
                "example-vault-pass",
                Role::Reader,
            )
            .unwrap();
        assert!(created);
        assert_eq!(v.identity_count(), 1);
        assert!(v.identities()[0].client_secret_hash.len() == 64);
        assert!(!v.identities()[0].client_secret_hash.contains("example"));
        let (_, created) = v
            .seed_identity(
                "lucina",
                "client-lucina",
                "example-vault-pass",
                Role::Reader,
            )
            .unwrap();
        assert!(!created, "the same credentials seed once");
        assert_eq!(v.identity_count(), 1);
        let (_, created) = v
            .seed_identity("lucina", "client-lucina", "another-vault-pass", Role::Owner)
            .unwrap();
        assert!(created, "a new secret rotates");
        assert_eq!(v.identity_count(), 1);
        assert_eq!(v.identities()[0].role, Role::Owner);
        assert!(v.seed_identity("", "c", "s", Role::Reader).is_err());
        assert!(v.seed_identity("n", "c2", "", Role::Reader).is_err());

        assert!(v
            .check_login("client-lucina", "example-vault-pass")
            .is_none());
        assert!(v
            .check_login("client-lucina", "another-vault-pass")
            .is_some());
        assert!(v
            .check_login("client-lucina ", "another-vault-pass")
            .is_some());
        assert!(v
            .check_login("client-lucina-x", "another-vault-pass")
            .is_none());
        assert!(v
            .check_login("client-lucina", "another-vault-pass-x")
            .is_none());

        let token = v.issue_token(&id.id, 3600, 7200).unwrap();
        assert_eq!(token.len(), 64);
        let (session, identity) = v.session_for(&token).unwrap();
        assert_eq!(identity.id, id.id);
        assert!(session.expires_at_ms > now_ms());
        assert!(v.session_for("never-issued").is_none());
        assert!(v.issue_token("no-such-identity", 60, 120).is_err());

        let (renewed, identity, ttl) = v.renew_token(&token, 3600).unwrap();
        assert_eq!(ttl, 3600);
        assert_eq!(identity.role, Role::Owner);
        assert!(v.session_for(&token).is_none(), "the old token is spent");
        assert!(v.session_for(&renewed).is_some());
        assert!(v.renew_token(&token, 60).is_err());
        v.drop_tokens_for(&id.id);
        assert!(v.session_for(&renewed).is_none());
    }

    #[test]
    fn a_token_never_outlives_its_max_ttl() {
        let v = fresh();
        let (id, _) = v
            .seed_identity("owner", "client-owner", "example-vault-pass", Role::Owner)
            .unwrap();
        // asked for an hour, allowed a minute
        let token = v.issue_token(&id.id, 3600, 60).unwrap();
        let (session, _) = v.session_for(&token).unwrap();
        assert_eq!(session.expires_at_ms, session.max_until_ms);
        assert!(session.expires_at_ms - now_ms() <= 60_000);
        let (renewed, _, ttl) = v.renew_token(&token, 3600).unwrap();
        assert!(ttl <= 60, "a renewal stops at the maximum");
        let (session, _) = v.session_for(&renewed).unwrap();
        assert_eq!(session.max_until_ms, session.expires_at_ms);
    }

    #[test]
    fn a_token_dies_at_its_expiry() {
        let v = fresh();
        let (id, _) = v
            .seed_identity("owner", "client-owner", "example-vault-pass", Role::Owner)
            .unwrap();
        let token = v.issue_token(&id.id, 1, 1).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert!(v.session_for(&token).is_none());
        assert!(v.renew_token(&token, 60).is_err());
    }

    #[test]
    fn the_queue_waits_then_drains() {
        let v = fresh();
        let mut p = project(&v);
        let (_, job) = v
            .put_secret(&p.id, "prod", "/", "KEY", "example-vault-pass", None)
            .unwrap();
        assert!(job.backup_project_id.is_none());
        assert!(v.take_due(10).unwrap().is_empty());

        v.set_backup_project_id(&p.id, "bk-1").unwrap();
        p = v.project(&p.id).unwrap();
        let (_, job) = v
            .put_secret(&p.id, "prod", "/", "KEY", "another-value-pass", None)
            .unwrap();
        assert_eq!(job.backup_project_id.as_deref(), Some("bk-1"));
        assert_eq!(job.environment, "prod");
        assert_eq!(job.path, "/");

        v.enqueue(job, "the backup answered HTTP 503").unwrap();
        assert_eq!(v.pending_count(), 1);
        let (synced, last_error, pending) = v.queue_summary();
        assert!(synced.is_none());
        assert_eq!(last_error.as_deref(), Some("the backup answered HTTP 503"));
        assert_eq!(pending, 1);
        assert_eq!(v.pending()[0].attempts, 1);
        assert!(v.take_due(10).unwrap().is_empty(), "backoff holds it back");

        // the same job twice is one job
        let clone = v.pending()[0].clone();
        v.enqueue(clone, "still down").unwrap();
        assert_eq!(v.pending_count(), 1);

        let all = v.take_all().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(v.pending_count(), 0);
        v.enqueue(all[0].clone(), "again").unwrap();
        assert_eq!(v.pending()[0].attempts, 2, "the count keeps rising");
        v.note_replicated().unwrap();
        let (synced, last_error, pending) = v.queue_summary();
        assert!(synced.is_some());
        assert_eq!(pending, 1);
        assert_eq!(v.clear_queue().unwrap(), 1);
        assert_eq!(v.pending_count(), 0);
        assert!(v.queue_summary().1.is_none(), "the last error is gone");
        assert!(last_error.is_some());
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert!(backoff_ms(1) < backoff_ms(2));
        assert!(backoff_ms(3) < backoff_ms(4));
        assert_eq!(backoff_ms(9), backoff_ms(50));
        assert_eq!(backoff_ms(50), 600_000);
    }

    #[test]
    fn the_vault_survives_a_restart_and_refuses_another_key() {
        let dir = tempfile::tempdir().unwrap().keep();
        let bytes = [3u8; crypto::KEY_BYTES];
        {
            let v =
                Vault::open(dir.clone(), crypto::MasterKey::from_bytes(&bytes).unwrap()).unwrap();
            let p = project(&v);
            let (_, job) = v
                .put_secret(
                    &p.id,
                    "prod",
                    "/lucina",
                    "API_KEY",
                    "persisted-value-pass",
                    None,
                )
                .unwrap();
            v.enqueue(job, "queued before the restart").unwrap();
        }
        let v = Vault::open(dir.clone(), crypto::MasterKey::from_bytes(&bytes).unwrap()).unwrap();
        let p = v.project("lucina").unwrap();
        let s = v.secret(&p.id, "prod", "/lucina", "API_KEY").unwrap();
        assert_eq!(v.open_value(&s).unwrap(), "persisted-value-pass");
        assert_eq!(v.pending_count(), 1, "the queue survived too");

        assert!(Vault::open(dir, crypto::MasterKey::generate().unwrap()).is_err());
    }

    #[test]
    fn an_import_merges_without_duplicates() {
        let v = fresh();
        let p = project(&v);
        v.put_secret(&p.id, "prod", "/", "KEEP", "local-value-pass", None)
            .unwrap();
        let batch = ImportBatch {
            projects: vec![ImportProject {
                backup_project_id: "bk-1".into(),
                name: "Lucina".into(),
                slug: "lucina".into(),
                environments: vec![Environment {
                    slug: "prod".into(),
                    name: "prod".into(),
                }],
                folders: vec![("prod".into(), "/from-backup".into())],
                secrets: vec![
                    ImportSecret {
                        environment: "prod".into(),
                        path: "/from-backup".into(),
                        key: "FROM_BACKUP".into(),
                        value: "backup-value-pass".into(),
                        comment: String::new(),
                    },
                    ImportSecret {
                        environment: "quarter".into(),
                        path: "/".into(),
                        key: "NEW_ENV".into(),
                        value: "other-env-pass".into(),
                        comment: String::new(),
                    },
                ],
            }],
        };
        let counts = v.merge_import(batch.clone()).unwrap();
        assert_eq!(counts.projects, 0, "lucina was already here");
        assert_eq!(counts.secrets, 2);
        assert_eq!(counts.folders, 1);
        assert_eq!(
            v.project(&p.id).unwrap().backup_project_id.as_deref(),
            Some("bk-1")
        );
        assert!(v.secret(&p.id, "prod", "/", "KEEP").is_some());
        let moved = v
            .secret(&p.id, "prod", "/from-backup", "FROM_BACKUP")
            .unwrap();
        assert_eq!(v.open_value(&moved).unwrap(), "backup-value-pass");
        assert!(v
            .project(&p.id)
            .unwrap()
            .environments
            .iter()
            .any(|e| e.slug == "quarter"));

        let again = v.merge_import(batch).unwrap();
        assert_eq!(
            again,
            ImportCounts::default(),
            "nothing new the second time"
        );

        // a project that is only on the backup arrives whole
        let other = ImportBatch {
            projects: vec![ImportProject {
                backup_project_id: "bk-2".into(),
                name: "Tetris".into(),
                slug: "tetris".into(),
                environments: default_environments(),
                folders: Vec::new(),
                secrets: Vec::new(),
            }],
        };
        let counts = v.merge_import(other).unwrap();
        assert_eq!(counts.projects, 1);
        assert_eq!(v.project_count(), 2);
        assert_eq!(v.project("tetris").unwrap().environments.len(), 3);
    }

    #[test]
    fn an_import_updates_a_changed_value() {
        let v = fresh();
        let p = project(&v);
        let batch = ImportBatch {
            projects: vec![ImportProject {
                backup_project_id: "bk-1".into(),
                name: "Lucina".into(),
                slug: "lucina".into(),
                environments: default_environments(),
                folders: Vec::new(),
                secrets: vec![ImportSecret {
                    environment: "prod".into(),
                    path: "/".into(),
                    key: "API_KEY".into(),
                    value: "first-from-backup".into(),
                    comment: "one".into(),
                }],
            }],
        };
        assert_eq!(v.merge_import(batch.clone()).unwrap().secrets, 1);
        let before = v.secret(&p.id, "prod", "/", "API_KEY").unwrap();
        let mut second = batch;
        second.projects[0].secrets[0].value = "second-from-backup".into();
        let counts = v.merge_import(second).unwrap();
        assert_eq!(counts.updated, 1);
        assert_eq!(counts.secrets, 0);
        let after = v.secret(&p.id, "prod", "/", "API_KEY").unwrap();
        assert_eq!(after.id, before.id, "the same row, newer version");
        assert_eq!(after.version, before.version + 1);
        assert_eq!(v.open_value(&after).unwrap(), "second-from-backup");
    }

    #[test]
    fn slugs_cuts_and_paths() {
        assert_eq!(slug_from_name_of("Lucina"), "lucina");
        assert_eq!(slug_from_name_of("Tetris Box 2"), "tetris-box-2");
        assert_eq!(slug_from_name_of("!!!"), "project");
        assert_eq!(slug_from_name_of("  spaced  "), "spaced");
        assert_eq!(cut("short", 10), "short");
        assert_eq!(cut("   padded   ", 10), "padded");
        assert_eq!(cut("abcdefghij", 4), "abcd…");
    }
}
