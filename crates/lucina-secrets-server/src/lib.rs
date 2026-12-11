//! LucinaSecrets: Lucina's own encrypted secrets vault, speaking Infisical's
//! API.
//!
//! It runs beside her ([`lucina_secrets`](../lucina_secrets/index.html) reads
//! it with no change on that side) and holds the secrets the model must never
//! see. The rules it exists to keep:
//!
//! - **Encrypted at rest.** Identities, projects and secret values live in one
//!   `vault.enc`, sealed with AES-256-GCM under a master key that is itself a
//!   `0600` file ([`crypto`]). A copy of the directory is worth nothing without
//!   that key — and a secret value is sealed again on its own, bound to the
//!   row it sits in, so a copied row cannot speak for another.
//! - **A value only travels to a caller that proved itself.** An access token
//!   is minted by a Universal Auth login and stored as a digest; client
//!   secrets are stored as digests ([`auth`]). Nothing in a response, a log
//!   line or an error message carries a secret it did not just open for the one
//!   request that asked ([`api`]).
//! - **Write-through, with a memory.** Every change commits locally first, and
//!   the same call hands back the job that copies it to the backup Infisical
//!   ([`backup`]). A backup that is down does not lose the change: the job
//!   waits, sealed, in `replication-queue.enc` and is retried with backoff
//!   until it lands.
//! - **Least privilege on both sides.** A `reader` identity reads; only an
//!   `owner` writes, seeds identities, flushes the queue or imports.
//!
//! ```ignore
//! use lucina_secrets_server::{config::{Args, ServerConfig}, App};
//!
//! let app = App::start(ServerConfig::load(&Args::default())?)?;
//! let listener = TcpListener::bind(&app.cfg.listen).await?;
//! axum::serve(listener, app.router()).await?;
//! ```

pub mod api;
pub mod auth;
pub mod backup;
pub mod config;
pub mod crypto;
pub mod html;
pub mod model;
pub mod store;

use std::path::PathBuf;
use std::sync::Arc;

use zeroize::Zeroize;

pub use api::router;
pub use backup::BackupClient;
pub use config::ServerConfig;
pub use store::Vault;

use crate::config::ConfigError;
use crate::model::Role;

/// What the server holds: the vault, its settings, the backup it writes
/// through to (if any) and when it came up. Share it in an `Arc`; the router
/// and the retry loop both want one.
pub struct App {
    pub vault: Arc<Vault>,
    pub cfg: ServerConfig,
    /// `None` when no backup vault is configured: then nothing is replicated
    /// and nothing is queued.
    pub backup: Option<Arc<BackupClient>>,
    pub started_at_ms: u64,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("listen", &self.cfg.listen)
            .field("vault", &self.vault)
            .field("backup", &self.backup.as_ref().map(|b| b.url()))
            .finish_non_exhaustive()
    }
}

/// Why the server could not come up. Never carries a secret value.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Crypto(#[from] crypto::CryptoError),
    #[error(transparent)]
    Store(#[from] store::StoreError),
    #[error(transparent)]
    Backup(#[from] backup::BackupError),
}

impl App {
    /// Open (or create) the vault, connect to the backup and seed the admin
    /// identity. This is all of startup apart from binding the socket.
    pub fn start(cfg: ServerConfig) -> Result<Arc<Self>, ServerError> {
        cfg.validate()?;
        crypto::ensure_private_dir(&cfg.data_dir)?;
        let key = crypto::load_master_key(&cfg.master_key_file, cfg.auto_init_key)?;
        let vault = Arc::new(Vault::open(cfg.data_dir.clone(), key)?);
        let backup = match cfg.backup.as_ref() {
            Some(b) => Some(Arc::new(BackupClient::connect(b)?)),
            None => None,
        };
        let app = Arc::new(Self {
            vault,
            cfg,
            backup,
            started_at_ms: store::now_ms(),
        });
        app.seed_admin()?;
        Ok(app)
    }

    /// The identity named by `LUCINA_SECRETS_ADMIN_*`, added or rotated. A
    /// server with none is reachable but empty: nothing can log in to it.
    fn seed_admin(&self) -> Result<(), ServerError> {
        let Some(seed) = self.cfg.admin.clone() else {
            tracing::warn!("no admin identity is configured: nothing can log in");
            return Ok(());
        };
        let (client_id, mut client_secret) = seed.credentials().map_err(ServerError::Config)?;
        let role = if seed.owner {
            Role::Owner
        } else {
            Role::Reader
        };
        let (identity, created) =
            self.vault
                .seed_identity(&seed.name, &client_id, &client_secret, role)?;
        client_secret.zeroize();
        // A name and a role are ours to print; the secret is not.
        tracing::info!(identity = %identity.name, role = role.as_str(), created, "admin identity ready");
        Ok(())
    }

    pub fn router(self: &Arc<Self>) -> axum::Router {
        router(self.clone())
    }

    /// Where the vault lives, for `sync-status` to report.
    pub fn vault_file(&self) -> PathBuf {
        self.cfg.data_dir.join(store::VAULT_FILE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    /// A server with no backup and no admin: the plainest thing that serves.
    pub(crate) fn test_app() -> Arc<App> {
        let dir = tempfile::tempdir().unwrap().keep();
        let map: BTreeMap<String, String> = BTreeMap::new();
        let cfg = ServerConfig::load_with(
            &config::Args {
                data_dir: Some(dir),
                auto_init_key: true,
                ..Default::default()
            },
            &config::from_map(&map),
        )
        .unwrap();
        App::start(cfg).unwrap()
    }

    #[test]
    fn an_app_opens_a_private_vault_and_builds_a_router() {
        let app = test_app();
        assert_eq!(app.vault.project_count(), 0);
        assert!(app.backup.is_none());
        assert!(app.vault_file().exists());
        let mode = app.vault_file().metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the vault file is ours alone");
        let _ = app.router();
        assert!(app.started_at_ms > 0);
    }

    #[tokio::test]
    async fn an_admin_identity_is_seeded_from_two_files() {
        let dir = tempfile::tempdir().unwrap().keep();
        let id = dir.join("client_id");
        let secret = dir.join("client_secret");
        std::fs::write(&id, "client-lucina\n").unwrap();
        std::fs::write(&secret, "admin-secret-value\n").unwrap();
        let mut map = BTreeMap::new();
        map.insert(
            "LUCINA_SECRETS_ADMIN_CLIENT_ID_FILE".into(),
            id.display().to_string(),
        );
        map.insert(
            "LUCINA_SECRETS_ADMIN_CLIENT_SECRET_FILE".into(),
            secret.display().to_string(),
        );
        let cfg = ServerConfig::load_with(
            &config::Args {
                data_dir: Some(dir.clone()),
                auto_init_key: true,
                ..Default::default()
            },
            &config::from_map(&map),
        )
        .unwrap();
        let app = App::start(cfg.clone()).unwrap();
        assert_eq!(app.vault.identity_count(), 1);
        assert!(app
            .vault
            .check_login("client-lucina", "admin-secret-value")
            .is_some());
        assert!(app
            .vault
            .check_login("client-lucina", "admin-secret-valu")
            .is_none());
        // starting again with the same files changes nothing
        let again = App::start(cfg).unwrap();
        assert_eq!(again.vault.identity_count(), 1);
        // and the key it made on the first start is the one it reads back
        assert!(dir.join(crate::crypto::DEFAULT_KEY_FILE).exists());
    }

    #[test]
    fn a_missing_key_file_without_auto_init_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let map: BTreeMap<String, String> = BTreeMap::new();
        let cfg = ServerConfig::load_with(
            &config::Args {
                data_dir: Some(dir.path().join("vault")),
                ..Default::default()
            },
            &config::from_map(&map),
        )
        .unwrap();
        let e = App::start(cfg).unwrap_err();
        assert!(matches!(e, ServerError::Crypto(_)), "{e}");
        assert!(e.to_string().contains("--auto-init-key"), "{e}");
    }

    #[test]
    fn the_debug_line_names_no_secrets() {
        let app = test_app();
        let text = format!("{app:?}");
        assert!(text.contains("127.0.0.1:8088"), "{text}");
        assert!(text.contains("[redacted]"), "{text}");
        assert!(!text.contains("hunter"), "{text}");
    }
}
