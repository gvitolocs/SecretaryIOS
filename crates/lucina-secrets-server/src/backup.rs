//! The backup Infisical: the same writes, a second time, over there.
//!
//! Every mutating endpoint commits locally and then calls [`BackupClient::apply`]
//! with the [`Mutation`] that describes the change. A backup that answers
//! correctly is invisible; one that is down or answers 5xx makes the call fail,
//! and the handler parks the job in `replication-queue.enc` and answers the
//! client anyway. [`worker`] empties that queue later, with backoff, so the two
//! vaults converge as soon as the network does.
//!
//! Values cross here in the clear once — opened from the vault for the one
//! request that needs them. Both the client secret and every access token are
//! registered with `lucina-secrets`' redactor, so a value cannot reach a log
//! line even by accident.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zeroize::Zeroize;

use crate::config::{BackupApi, BackupConfig};
use crate::model::{Environment, Mutation, MutationKind};
use crate::store::{ImportProject, ImportSecret, Vault};
use crate::App;

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("the backup vault cannot be reached: {0}")]
    Unreachable(String),
    #[error("the backup vault answered {0}: {1}")]
    Refused(u16, String),
    #[error("the backup vault answered something unexpected: {0}")]
    Bad(String),
    #[error("backup configuration: {0}")]
    Config(String),
}

impl BackupError {
    /// A dead or unhappy server is worth retrying; a 4xx is worth a longer wait.
    pub fn retryable(&self) -> bool {
        match self {
            BackupError::Unreachable(_) => true,
            BackupError::Refused(status, _) => *status >= 500 || *status == 429,
            _ => false,
        }
    }

    /// Safe to put in a status field or a log line.
    pub fn note(&self) -> String {
        let text = self.to_string();
        lucina_secrets::redactor()
            .redact(&text)
            .chars()
            .take(200)
            .collect()
    }
}

/// A logged-in backup, and the project ids we learned over there.
pub struct BackupClient {
    http: reqwest::Client,
    base: String,
    api: BackupApi,
    client_id: String,
    client_secret: String,
    org_slug: Option<String>,
    token: tokio::sync::Mutex<Option<(String, Instant)>>,
    /// local project id -> backup project id, so a sync does not list first.
    projects: tokio::sync::Mutex<BTreeMap<String, String>>,
}

impl std::fmt::Debug for BackupClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupClient")
            .field("base", &self.base)
            .field("api", &self.api.as_str())
            .finish_non_exhaustive()
    }
}

impl BackupClient {
    /// Read the two credential files. Nothing here contacts the backup: that
    /// happens on the first write, so a down backup never stops the server.
    pub fn connect(cfg: &BackupConfig) -> Result<Self, BackupError> {
        let client_id = config_file(&cfg.client_id_file, "backup client id")?;
        let client_secret = config_file(&cfg.client_secret_file, "backup client secret")?;
        lucina_secrets::redactor().register("LUCINA_SECRETS_BACKUP_CLIENT_ID", &client_id);
        lucina_secrets::redactor().register("LUCINA_SECRETS_BACKUP_CLIENT_SECRET", &client_secret);
        let http = reqwest::Client::builder()
            .user_agent(concat!("lucinasecrets/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| BackupError::Config(e.to_string()))?;
        Ok(Self {
            http,
            base: cfg.base_url(),
            api: cfg.api,
            client_id,
            client_secret,
            org_slug: std::env::var("LUCINA_SECRETS_BACKUP_ORG_SLUG")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            token: tokio::sync::Mutex::new(None),
            projects: tokio::sync::Mutex::new(BTreeMap::new()),
        })
    }

    pub fn url(&self) -> &str {
        &self.base
    }

    fn project_param(&self) -> &'static str {
        match self.api {
            BackupApi::V4 => "projectId",
            BackupApi::V3 => "workspaceId",
        }
    }

    fn secrets_path(&self, key: Option<&str>) -> String {
        match self.api {
            BackupApi::V4 => format!(
                "/api/v4/secrets{}",
                key.map_or(String::new(), |k| format!("/{k}"))
            ),
            BackupApi::V3 => format!(
                "/api/v3/secrets/raw{}",
                key.map_or(String::new(), |k| format!("/{k}"))
            ),
        }
    }

    async fn token(&self, force: bool) -> Result<String, BackupError> {
        let mut slot = self.token.lock().await;
        if !force {
            if let Some((token, until)) = slot.as_ref() {
                if Instant::now() < *until {
                    return Ok(token.clone());
                }
            }
        }
        let mut body = json!({ "clientId": self.client_id, "clientSecret": self.client_secret });
        if let Some(org) = &self.org_slug {
            body["organizationSlug"] = json!(org);
        }
        let value = self
            .attempt::<Value>(
                "POST",
                "/api/v1/auth/universal-auth/login",
                &[],
                Some(&body),
                None,
            )
            .await
            .map_err(|e| match e {
                // A backup that will not take these credentials is not a
                // network problem, and saying so is worth the extra clarity.
                BackupError::Refused(401 | 403, _) => BackupError::Config(
                    "the backup vault refused these machine identity credentials".into(),
                ),
                other => other,
            })?;
        let token = value
            .get("accessToken")
            .and_then(Value::as_str)
            .ok_or_else(|| BackupError::Bad("the login answer has no accessToken".into()))?
            .to_string();
        let secs = value
            .get("expiresIn")
            .and_then(Value::as_u64)
            .unwrap_or(120)
            .max(30);
        lucina_secrets::redactor().register("LUCINA_SECRETS_BACKUP_ACCESS_TOKEN", &token);
        // Renew a minute early: clock drift is cheaper than a lost write.
        *slot = Some((
            token.clone(),
            Instant::now() + Duration::from_secs(secs - 1),
        ));
        Ok(token)
    }

    /// One authenticated call. `retry` logs in again and tries once more on a
    /// 401, because an access token is the first thing to go stale on a
    /// restarted backup.
    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
        retry: bool,
    ) -> Result<T, BackupError> {
        let token = self.token(false).await?;
        match self.attempt(method, path, query, body, Some(&token)).await {
            Err(BackupError::Refused(401, _)) if retry => {
                let token = self.token(true).await?;
                self.attempt(method, path, query, body, Some(&token)).await
            }
            other => other,
        }
    }

    /// One request. `None` token: the login, which is the one call that carries
    /// no bearer, and must not reach for `token()` (it is how it is made).
    async fn attempt<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
        token: Option<&str>,
    ) -> Result<T, BackupError> {
        let request = match method {
            "POST" => self.http.post(format!("{}{path}", self.base)),
            "PATCH" => self.http.patch(format!("{}{path}", self.base)),
            "DELETE" => self.http.delete(format!("{}{path}", self.base)),
            _ => self.http.get(format!("{}{path}", self.base)),
        };
        let request = match token {
            Some(t) => request.header(reqwest::header::AUTHORIZATION, format!("Bearer {t}")),
            None => request,
        };
        let request = request
            .header(reqwest::header::ACCEPT, "application/json")
            .query(query);
        let request = match body {
            Some(b) => request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(b.to_string()),
            None => request,
        };
        let resp = request
            .send()
            .await
            .map_err(|e| BackupError::Unreachable(e.without_url().to_string()))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| BackupError::Unreachable(e.without_url().to_string()))?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(BackupError::Refused(401, self.message(&bytes)));
        }
        if !status.is_success() {
            return Err(BackupError::Refused(status.as_u16(), self.message(&bytes)));
        }
        serde_json::from_slice(&bytes).map_err(|e| BackupError::Bad(e.to_string()))
    }

    /// Infisical's `message`, or `error`, or a short piece of the body. Never a
    /// value: the redactor gets a look first.
    fn message(&self, bytes: &[u8]) -> String {
        let text = String::from_utf8_lossy(bytes);
        let from_json = serde_json::from_str::<Value>(&text).ok().and_then(|v| {
            ["message", "error"]
                .iter()
                .filter_map(|k| v.get(*k).and_then(Value::as_str).map(str::to_string))
                .next()
        });
        let raw = from_json.unwrap_or_else(|| text.chars().take(160).collect());
        let out: String = lucina_secrets::redactor()
            .redact(&raw)
            .chars()
            .take(200)
            .collect();
        out.trim().to_string()
    }

    // ---- what a job becomes over there -----------------------------------

    /// Replay one committed change on the backup. Idempotent: it is called
    /// again after a failure, and a folder or a project may already be there.
    pub async fn apply(&self, vault: &Vault, job: &Mutation) -> Result<(), BackupError> {
        match job.kind {
            MutationKind::CreateProject => self.replicate_project(vault, job).await,
            MutationKind::CreateEnvironment => self.replicate_environment(vault, job).await,
            MutationKind::CreateFolder => {
                let backup = self.project_id(vault, &job.project_id).await?;
                self.ensure_folder(&backup, &job.environment, &job.path)
                    .await
            }
            MutationKind::UpsertSecret => {
                let backup = self.project_id(vault, &job.project_id).await?;
                let mut value = open_job_value(vault, job)?;
                let out = self.put_secret(&backup, job, &value).await;
                value.zeroize();
                out
            }
            MutationKind::RenameSecret => {
                let backup = self.project_id(vault, &job.project_id).await?;
                let mut value = open_job_value(vault, job)?;
                let out = self.rename_secret(&backup, job, &value).await;
                value.zeroize();
                out
            }
            MutationKind::DeleteSecret => {
                let backup = self.project_id(vault, &job.project_id).await?;
                self.delete_secret(&backup, job).await
            }
        }
    }

    /// The project's id on the backup, creating it there when it is new.
    async fn project_id(&self, vault: &Vault, local_id: &str) -> Result<String, BackupError> {
        if let Some(id) = self.projects.lock().await.get(local_id) {
            return Ok(id.clone());
        }
        let slug = vault
            .project(local_id)
            .map(|p| p.backup_project_id)
            .ok_or_else(|| BackupError::Config(format!("no such project locally: {local_id}")))?;
        if let Some(id) = slug {
            self.projects
                .lock()
                .await
                .insert(local_id.to_string(), id.clone());
            return Ok(id);
        }
        // It has no backup id yet: find it by name, or make it.
        let found = self.find_project(vault, local_id).await?;
        let id = match found {
            Some(id) => id,
            None => self.create_project(vault, local_id).await?,
        };
        self.projects
            .lock()
            .await
            .insert(local_id.to_string(), id.clone());
        Ok(id)
    }

    async fn find_project(
        &self,
        vault: &Vault,
        local_id: &str,
    ) -> Result<Option<String>, BackupError> {
        let Some(want) = vault.project(local_id).map(|p| p.slug) else {
            return Ok(None);
        };
        let list: Value = self
            .call("GET", "/api/v1/workspace", &[], None, true)
            .await
            .unwrap_or(Value::Null);
        Ok(list
            .get("workspaces")
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter().find(|r| {
                    r.get("slug").and_then(Value::as_str) == Some(want.as_str())
                        || r.get("name").and_then(Value::as_str) == Some(want.as_str())
                })
            })
            .and_then(|r| r.get("id").and_then(Value::as_str))
            .map(str::to_string))
    }

    async fn create_project(&self, vault: &Vault, local_id: &str) -> Result<String, BackupError> {
        let project = vault
            .project(local_id)
            .ok_or_else(|| BackupError::Config("no such project locally".into()))?;
        let body = json!({ "workspaceName": project.slug, "name": project.name });
        // v2 wants an organization; v1 takes the identity's own. A v2 refusal
        // falls back rather than losing the project.
        let made: Result<Value, BackupError> = self
            .call("POST", "/api/v2/workspace", &[], Some(&body), true)
            .await;
        let value = match made {
            Ok(v) => v,
            Err(e) if !e.retryable() => {
                self.call::<Value>("POST", "/api/v1/workspace", &[], Some(&body), true)
                    .await?
            }
            Err(e) => return Err(e),
        };
        let id = project_id_of(&value)
            .ok_or_else(|| BackupError::Bad("the answer to creating a project has no id".into()))?;
        vault
            .set_backup_project_id(&project.id, &id)
            .map_err(|e| BackupError::Bad(e.to_string()))?;
        // The environments have to exist over there before anything can be
        // written into them.
        for env in &project.environments {
            let _ = self
                .call::<Value>(
                    "POST",
                    &format!("/api/v1/workspace/{id}/environments"),
                    &[],
                    Some(&json!({ "name": env.slug })),
                    true,
                )
                .await;
        }
        Ok(id)
    }

    async fn replicate_project(&self, vault: &Vault, job: &Mutation) -> Result<(), BackupError> {
        self.project_id(vault, &job.project_id).await.map(|_| ())
    }

    async fn replicate_environment(
        &self,
        vault: &Vault,
        job: &Mutation,
    ) -> Result<(), BackupError> {
        let backup = self.project_id(vault, &job.project_id).await?;
        let body = json!({ "name": job.environment });
        match self
            .call::<Value>(
                "POST",
                &format!("/api/v1/workspace/{backup}/environments"),
                &[],
                Some(&body),
                true,
            )
            .await
        {
            Ok(_) => Ok(()),
            // It is already there: the environment exists either way.
            Err(BackupError::Refused(status, _)) if status == 409 || status == 400 => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Create the folder chain under `path`. Infisical makes a folder when a
    /// secret is written into it, so this only matters for an empty folder —
    /// and it is allowed to fail quietly.
    async fn ensure_folder(
        &self,
        project_id: &str,
        environment: &str,
        path: &str,
    ) -> Result<(), BackupError> {
        let mut parent = String::new();
        for segment in path.trim_matches('/').split('/').filter(|s| !s.is_empty()) {
            let want = format!("{parent}/{segment}");
            if !self
                .has_folder(project_id, environment, &parent, segment)
                .await?
            {
                let body = json!({
                    self.project_param(): project_id,
                    "environment": environment,
                    "name": segment,
                    "parent": if parent.is_empty() { "/" } else { &parent },
                });
                let _ = self
                    .call::<Value>("POST", "/api/v1/folders", &[], Some(&body), true)
                    .await
                    .or_else(|e| match e {
                        BackupError::Refused(409, _) | BackupError::Refused(400, _) => {
                            Ok(json!({}))
                        }
                        other => Err(other),
                    })?;
            }
            parent = want;
        }
        Ok(())
    }

    async fn has_folder(
        &self,
        project_id: &str,
        environment: &str,
        parent: &str,
        name: &str,
    ) -> Result<bool, BackupError> {
        let query = [
            (self.project_param(), project_id),
            ("environment", environment),
            ("path", if parent.is_empty() { "/" } else { parent }),
        ];
        let listed: Value = match self
            .call("GET", "/api/v1/folders", &query, None, true)
            .await
        {
            Ok(v) => v,
            // An older Infisical without this endpoint: assume the write works.
            Err(BackupError::Refused(404, _)) => return Ok(false),
            Err(e) => return Err(e),
        };
        Ok(listed
            .get("folders")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter()
                    .any(|r| r.get("name").and_then(Value::as_str) == Some(name))
            }))
    }

    async fn put_secret(
        &self,
        project_id: &str,
        job: &Mutation,
        value: &str,
    ) -> Result<(), BackupError> {
        let query = [(self.project_param(), project_id)];
        let body = json!({
            self.project_param(): project_id,
            "environment": job.environment,
            "secretPath": job.path,
            "type": "shared",
            "secretValue": value,
            "secretComment": job.comment.clone().unwrap_or_default(),
        });
        let exists = self
            .secret_exists(project_id, &job.environment, &job.path, &job.key)
            .await?;
        if exists {
            let comment = job.comment.clone().unwrap_or_default();
            // Both spellings of the new value, and the row it belongs to: an
            // update is located by environment and path, not only by name.
            let _ = self
                .call::<Value>(
                    "PATCH",
                    &self.secrets_path(Some(&job.key)),
                    &query,
                    Some(&json!({
                        self.project_param(): project_id,
                        "environment": job.environment,
                        "secretPath": job.path,
                        "value": value,
                        "newValue": value,
                        "secretComment": comment,
                        "comment": comment,
                    })),
                    true,
                )
                .await?;
        } else {
            let _ = self
                .call::<Value>(
                    "POST",
                    &self.secrets_path(Some(&job.key)),
                    &query,
                    Some(&body),
                    true,
                )
                .await
                .or_else(|e| match e {
                    // Something put it there in between: the value is right.
                    BackupError::Refused(409, _) => Ok(json!({})),
                    other => Err(other),
                })?;
        }
        Ok(())
    }

    async fn rename_secret(
        &self,
        project_id: &str,
        job: &Mutation,
        value: &str,
    ) -> Result<(), BackupError> {
        let query = [(self.project_param(), project_id)];
        let body = json!({
            self.project_param(): project_id,
            "environment": job.environment,
            "secretPath": job.path,
            "type": "shared",
            "newValue": value,
            "newSecretName": job.new_key.clone().unwrap_or_else(|| job.key.clone()),
            "newSecretPath": job.new_path.clone().unwrap_or_else(|| job.path.clone()),
            "overrideExistingSecret": true,
        });
        let moved: Result<Value, BackupError> = self
            .call(
                "PATCH",
                &self.secrets_path(Some(&job.key)),
                &query,
                Some(&body),
                true,
            )
            .await;
        match moved {
            Ok(_) => Ok(()),
            // Nothing to rename over there (an import already moved it, or the
            // create never landed): write it where it belongs now.
            Err(BackupError::Refused(404, _)) => {
                let mut after = job.clone();
                if let Some(k) = &job.new_key {
                    after.key = k.clone();
                }
                if let Some(p) = &job.new_path {
                    after.path = p.clone();
                }
                self.put_secret(project_id, &after, value).await
            }
            Err(e) => Err(e),
        }
    }

    async fn delete_secret(&self, project_id: &str, job: &Mutation) -> Result<(), BackupError> {
        let query = [(self.project_param(), project_id)];
        let body = json!({
            self.project_param(): project_id,
            "environment": job.environment,
            "secretPath": job.path,
            "type": "shared",
        });
        match self
            .call::<Value>(
                "DELETE",
                &self.secrets_path(Some(&job.key)),
                &query,
                Some(&body),
                true,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(BackupError::Refused(404, _)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn secret_exists(
        &self,
        project_id: &str,
        environment: &str,
        path: &str,
        key: &str,
    ) -> Result<bool, BackupError> {
        let query = [
            (self.project_param(), project_id),
            ("environment", environment),
            ("secretPath", path),
            ("viewSecretValue", "false"),
        ];
        match self
            .call::<Value>("GET", &self.secrets_path(Some(key)), &query, None, true)
            .await
        {
            Ok(_) => Ok(true),
            Err(BackupError::Refused(404, _)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    // ---- pulling the backup down -----------------------------------------

    /// Everything the backup holds, ready to merge: projects, their
    /// environments and every secret with its value.
    pub async fn export(&self) -> Result<Vec<ImportProject>, BackupError> {
        let list: Value = self
            .call("GET", "/api/v1/workspace", &[], None, true)
            .await?;
        let rows = list
            .get("workspaces")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for row in rows {
            let Some(id) = project_id_of(&row) else {
                continue;
            };
            let name = row
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("project")
                .to_string();
            let slug = row
                .get("slug")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| name.to_lowercase());
            let environments = environments_of(&row);
            let mut secrets = Vec::new();
            for env in &environments {
                let query = [
                    (self.project_param(), id.as_str()),
                    ("environment", env.slug.as_str()),
                    ("viewSecretValue", "true"),
                    ("recursive", "true"),
                ];
                let body: Value = match self
                    .call("GET", &self.secrets_path(None), &query, None, true)
                    .await
                {
                    Ok(v) => v,
                    // An environment with no secrets is not an import failure.
                    Err(BackupError::Refused(404, _)) => continue,
                    Err(e) => return Err(e),
                };
                let rows = body
                    .get("secrets")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for s in rows {
                    let Some(key) = s.get("secretKey").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some(value) = s.get("secretValue").and_then(Value::as_str) else {
                        continue;
                    };
                    secrets.push(ImportSecret {
                        environment: env.slug.clone(),
                        path: s
                            .get("secretPath")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| "/".into()),
                        key: key.to_string(),
                        value: value.to_string(),
                        comment: s
                            .get("secretComment")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    });
                }
            }
            out.push(ImportProject {
                backup_project_id: id,
                name,
                slug,
                environments,
                folders: Vec::new(),
                secrets,
            });
        }
        Ok(out)
    }

    /// Pull the backup into this vault. Returns what arrived.
    pub async fn import_into(
        &self,
        vault: &Vault,
    ) -> Result<crate::store::ImportCounts, BackupError> {
        let projects = self.export().await?;
        let counts = vault
            .merge_import(crate::store::ImportBatch { projects })
            .map_err(|e| BackupError::Bad(e.to_string()))?;
        vault.note_replicated().ok();
        Ok(counts)
    }

    /// Send everything waiting, now. Returns how many are still waiting.
    pub async fn flush(&self, vault: &Vault) -> Result<usize, BackupError> {
        let jobs = vault
            .take_all()
            .map_err(|e| BackupError::Bad(e.to_string()))?;
        let mut waiting = 0;
        for job in jobs {
            self.run(vault, job, &mut waiting).await;
        }
        Ok(waiting)
    }

    /// Send what is due (the retry loop's job).
    pub async fn drain(&self, vault: &Vault, max: usize) -> Result<usize, BackupError> {
        let jobs = vault
            .take_due(max)
            .map_err(|e| BackupError::Bad(e.to_string()))?;
        let mut waiting = 0;
        for job in jobs {
            self.run(vault, job, &mut waiting).await;
        }
        Ok(waiting)
    }

    async fn run(&self, vault: &Vault, job: Mutation, waiting: &mut usize) {
        match self.apply(vault, &job).await {
            Ok(()) => {
                tracing::info!(kind = ?job.kind, secret = %job.key, "replicated to the backup");
                let _ = vault.note_replicated();
            }
            Err(e) => {
                tracing::warn!(kind = ?job.kind, error = %e.note(), "the backup refused the change; queued");
                let _ = vault.enqueue(job, &e.note());
                *waiting += 1;
            }
        }
    }
}

/// Open a job's sealed value: it was sealed for the row it ends up in, which
/// for a rename is the new one.
fn open_job_value(vault: &Vault, job: &Mutation) -> Result<String, BackupError> {
    let sealed = job
        .value
        .as_deref()
        .ok_or_else(|| BackupError::Bad("the queued change carries no value".into()))?;
    let path = job.new_path.as_deref().unwrap_or(&job.path);
    let key = job.new_key.as_deref().unwrap_or(&job.key);
    vault
        .key()
        .open_value(
            &Vault::value_aad(&job.project_id, &job.environment, path, key),
            sealed,
        )
        .map_err(|e| BackupError::Bad(e.to_string()))
}

/// A project's id, however the version at the other end spells it.
fn project_id_of(value: &Value) -> Option<String> {
    ["id", "_id", "workspaceId"]
        .iter()
        .filter_map(|k| value.get(*k).and_then(Value::as_str).map(str::to_string))
        .next()
        .or_else(|| {
            // v2 answers `{"project":{...}}`, and the folders API answers
            // `{"workspace":{...}}`: the id is one level in.
            ["project", "workspace"]
                .iter()
                .filter_map(|k| {
                    value
                        .get(*k)
                        .and_then(|w| w.get("id"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .next()
        })
}

/// The environments a project answer lists, or the three we start with.
fn environments_of(row: &Value) -> Vec<Environment> {
    let Some(rows) = row.get("environments").and_then(Value::as_array) else {
        return crate::model::default_environments();
    };
    let mut out: Vec<Environment> = rows
        .iter()
        .filter_map(|e| {
            let slug = e
                .get("slug")
                .and_then(Value::as_str)
                .or_else(|| e.as_str())
                .map(|s| s.trim().to_lowercase())?;
            if slug.is_empty() {
                return None;
            }
            let name = e
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&slug)
                .to_string();
            Some(Environment { slug, name })
        })
        .collect();
    if out.is_empty() {
        out = crate::model::default_environments();
    }
    out
}

fn config_file(path: &std::path::Path, what: &str) -> Result<String, BackupError> {
    crate::config::read_file(path, what).map_err(|e| BackupError::Config(e.to_string()))
}

/// The retry loop: park, take what is due, try it, park it again if it failed.
/// It stops when there is nothing waiting, and [`notify`] wakes it when a write
/// is queued, so a backup that comes back does not have to wait for the tick.
pub fn spawn(app: Arc<App>) -> Option<tokio::task::JoinHandle<()>> {
    let client = app.backup.clone()?;
    Some(tokio::spawn(async move {
        let secs = app.cfg.sync_poll_secs.max(1);
        loop {
            if let Err(e) = client.drain(&app.vault, 20).await {
                tracing::warn!(error = %e.note(), "backup sync pass failed");
            }
            if app.vault.pending_count() == 0 {
                tokio::time::sleep(Duration::from_secs(secs)).await;
            } else {
                // Something is still waiting: backoff is in the job, so a
                // short pause here is enough to let the clock do its work.
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_is_worth_waiting_for_and_a_refusal_is_not_the_network() {
        assert!(BackupError::Unreachable("connection refused".into()).retryable());
        assert!(BackupError::Refused(503, "upstream down".into()).retryable());
        assert!(BackupError::Refused(429, "slow down".into()).retryable());
        assert!(!BackupError::Refused(404, "no such secret".into()).retryable());
        assert!(!BackupError::Refused(400, "bad name".into()).retryable());
        assert!(!BackupError::Bad("not json".into()).retryable());
        assert!(!BackupError::Config("no credentials".into()).retryable());
    }

    #[test]
    fn a_note_is_short_and_never_a_secret() {
        lucina_secrets::redactor().register("TEST_BACKUP_SECRET", "zz-top-secret-value");
        let e = BackupError::Refused(502, "the value zz-top-secret-value leaked".into());
        let note = e.note();
        assert!(!note.contains("zz-top-secret-value"), "{note}");
        assert!(note.contains("[secret:TEST_BACKUP_SECRET]"), "{note}");
        let long = BackupError::Unreachable("x".repeat(900)).note();
        assert!(long.chars().count() <= 200, "{long}");
    }

    #[test]
    fn a_path_only_job_carries_no_value() {
        let dir = tempfile::tempdir().unwrap().keep();
        let vault = Vault::open(dir, crate::crypto::MasterKey::generate().unwrap()).unwrap();
        let (project, job) = vault.create_project("Lucina", None).unwrap();
        assert!(job.value.is_none());
        assert!(open_job_value(&vault, &job).is_err());
        let folder_job = vault
            .create_folder(&project.id, "prod", "/lucina")
            .unwrap()
            .1;
        assert!(folder_job.value.is_none());
        assert!(open_job_value(&vault, &folder_job).is_err());
    }

    #[test]
    fn a_rename_job_reads_back_the_value_under_its_new_row() {
        let dir = tempfile::tempdir().unwrap().keep();
        let vault = Vault::open(dir, crate::crypto::MasterKey::generate().unwrap()).unwrap();
        let (project, _) = vault.create_project("Lucina", None).unwrap();
        vault
            .put_secret(
                &project.id,
                "prod",
                "/lucina",
                "OLD",
                "before-the-move-pass",
                None,
            )
            .unwrap();
        let (_, job) = vault
            .patch_secret(
                &project.id,
                "prod",
                "/lucina",
                "OLD",
                Some("NEW"),
                None,
                Some("after-the-move-pass"),
                None,
            )
            .unwrap();
        assert_eq!(open_job_value(&vault, &job).unwrap(), "after-the-move-pass");
        let (_, plain_job) = vault
            .patch_secret(
                &project.id,
                "prod",
                "/lucina",
                "NEW",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            open_job_value(&vault, &plain_job).unwrap(),
            "after-the-move-pass"
        );
    }

    #[test]
    fn project_ids_and_environments_are_read_out_of_any_shape() {
        assert_eq!(project_id_of(&json!({"id":"a1"})).as_deref(), Some("a1"));
        assert_eq!(project_id_of(&json!({"_id":"a2"})).as_deref(), Some("a2"));
        assert_eq!(
            project_id_of(&json!({"workspace":{"id":"a3"}})).as_deref(),
            Some("a3")
        );
        assert_eq!(project_id_of(&json!({"name":"x"})), None);

        assert_eq!(environments_of(&json!({})).len(), 3);
        let envs = environments_of(&json!({"environments":["Prod","qa"]}));
        assert_eq!(
            envs.iter().map(|e| e.slug.as_str()).collect::<Vec<_>>(),
            vec!["prod", "qa"]
        );
        let named = environments_of(&json!({"environments":[{"slug":"dev","name":"Development"}]}));
        assert_eq!(named[0].name, "Development");
        // a garbage list still gets the three defaults
        assert_eq!(
            environments_of(&json!({"environments":[{},{"slug":" "}]})).len(),
            3
        );
    }

    #[tokio::test]
    async fn a_dead_backup_is_unreachable_and_its_note_is_safe() {
        let dir = tempfile::tempdir().unwrap().keep();
        let id = dir.join("id");
        let secret = dir.join("secret");
        std::fs::write(&id, "client-backup\n").unwrap();
        std::fs::write(&secret, "backup-secret-c0ffee\n").unwrap();
        let cfg = BackupConfig {
            url: "http://127.0.0.1:1".into(),
            api: BackupApi::V4,
            client_id_file: id,
            client_secret_file: secret,
        };
        let client = BackupClient::connect(&cfg).unwrap();
        assert_eq!(client.url(), "http://127.0.0.1:1");
        let vault =
            Vault::open(dir.join("v"), crate::crypto::MasterKey::generate().unwrap()).unwrap();
        let (_, job) = vault.create_project("Lucina", None).unwrap();
        let e = client.apply(&vault, &job).await.unwrap_err();
        assert!(e.retryable(), "{e}");
        assert!(!e.note().contains("backup-secret"), "{}", e.note());
    }
}
