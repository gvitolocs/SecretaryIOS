//! Where the server gets its settings: flags, then the environment, then a
//! default that works on a fresh machine.
//!
//! Secrets never come through the environment or a flag — a client secret in
//! `env` is visible in `/proc`, and in a flag it lands in the journal. Both the
//! admin identity and the backup's machine identity are named by a **file**,
//! read once at startup and never logged.
//!
//! The environment is read through a [`Lookup`] so the tests can hand in a map
//! instead of rearranging the process environment (which they would race).

use std::path::{Path, PathBuf};

/// Reads one setting by name. `None`: not set, or set to nothing.
pub type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The real environment.
pub fn from_process(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// A test's settings.
pub fn from_map<'a>(
    map: &'a std::collections::BTreeMap<String, String>,
) -> impl Fn(&str) -> Option<String> + 'a {
    move |key| map.get(key).filter(|v| !v.trim().is_empty()).cloned()
}

#[derive(Debug, thiserror::Error)]
#[error("lucinasecrets config: {0}")]
pub struct ConfigError(pub String);

impl ConfigError {
    fn bad(e: impl Into<String>) -> Self {
        ConfigError(e.into())
    }
}

/// Which Infisical API the backup vault speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupApi {
    V4,
    V3,
}

impl BackupApi {
    pub fn as_str(self) -> &'static str {
        match self {
            BackupApi::V4 => "v4",
            BackupApi::V3 => "v3",
        }
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        match text.trim().to_lowercase().trim_start_matches('v') {
            "4" | "" => Ok(BackupApi::V4),
            "3" => Ok(BackupApi::V3),
            other => Err(ConfigError::bad(format!(
                "LUCINA_SECRETS_BACKUP_API is \"{other}\": use v4 or v3"
            ))),
        }
    }
}

/// The second Infisical every write is copied to.
#[derive(Debug, Clone)]
pub struct BackupConfig {
    pub url: String,
    pub api: BackupApi,
    pub client_id_file: PathBuf,
    pub client_secret_file: PathBuf,
}

impl BackupConfig {
    /// Set when `LUCINA_SECRETS_BACKUP_URL` names a vault. The credential
    /// files must be named too: a backup nothing can log into is not a backup.
    pub fn from_env(get: Lookup) -> Result<Option<Self>, ConfigError> {
        let Some(url) = get("LUCINA_SECRETS_BACKUP_URL") else {
            if get("LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE").is_some() {
                return Err(ConfigError::bad(
                    "LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE is set but LUCINA_SECRETS_BACKUP_URL is not",
                ));
            }
            return Ok(None);
        };
        let Some(client_id_file) = get("LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE") else {
            return Err(ConfigError::bad(
                "LUCINA_SECRETS_BACKUP_URL is set but LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE is not",
            ));
        };
        let Some(client_secret_file) = get("LUCINA_SECRETS_BACKUP_CLIENT_SECRET_FILE") else {
            return Err(ConfigError::bad(
                "LUCINA_SECRETS_BACKUP_URL is set but LUCINA_SECRETS_BACKUP_CLIENT_SECRET_FILE is not",
            ));
        };
        let cfg = Self {
            url,
            api: match get("LUCINA_SECRETS_BACKUP_API") {
                Some(text) => BackupApi::parse(&text)?,
                None => BackupApi::V4,
            },
            client_id_file: PathBuf::from(client_id_file),
            client_secret_file: PathBuf::from(client_secret_file),
        };
        cfg.check()?;
        Ok(Some(cfg))
    }

    /// https, or http to a loopback (which is how the tests reach a mock).
    pub fn check(&self) -> Result<(), ConfigError> {
        if !(self.url.starts_with("https://") || is_loopback(&self.url)) {
            return Err(ConfigError::bad(format!(
                "the backup url {} must be https (http only for localhost)",
                self.url
            )));
        }
        Ok(())
    }

    /// Without a trailing slash, so paths concatenate cleanly.
    pub fn base_url(&self) -> String {
        self.url.trim_end_matches('/').to_string()
    }
}

/// The identity seeded before serving, so Lucina's client crate has a login.
#[derive(Debug, Clone)]
pub struct AdminSeed {
    pub name: String,
    pub client_id_file: PathBuf,
    pub client_secret_file: PathBuf,
    pub owner: bool,
}

impl AdminSeed {
    fn from_env(get: Lookup) -> Result<Option<Self>, ConfigError> {
        let id = get("LUCINA_SECRETS_ADMIN_CLIENT_ID_FILE");
        let secret = get("LUCINA_SECRETS_ADMIN_CLIENT_SECRET_FILE");
        if id.is_none() && secret.is_none() {
            return Ok(None);
        }
        let (Some(client_id_file), Some(client_secret_file)) = (id, secret) else {
            return Err(ConfigError::bad(
                "seeding an admin needs both LUCINA_SECRETS_ADMIN_CLIENT_ID_FILE and LUCINA_SECRETS_ADMIN_CLIENT_SECRET_FILE",
            ));
        };
        Ok(Some(Self {
            name: get("LUCINA_SECRETS_ADMIN_NAME").unwrap_or_else(|| "lucina-server".into()),
            client_id_file: PathBuf::from(client_id_file),
            client_secret_file: PathBuf::from(client_secret_file),
            owner: match get("LUCINA_SECRETS_ADMIN_ROLE") {
                Some(role) => crate::model::Role::parse(&role) == Some(crate::model::Role::Owner),
                None => true,
            },
        }))
    }

    /// The two files, read. A caller that seeds nothing else can start with
    /// these alone.
    pub fn credentials(&self) -> Result<(String, String), ConfigError> {
        Ok((
            read_file(&self.client_id_file, "LUCINA_SECRETS_ADMIN_CLIENT_ID_FILE")?,
            read_file(
                &self.client_secret_file,
                "LUCINA_SECRETS_ADMIN_CLIENT_SECRET_FILE",
            )?,
        ))
    }
}

/// Everything the server needs to start.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// `host:port` to bind.
    pub listen: String,
    pub data_dir: PathBuf,
    /// Where the 32-byte master key lives; defaults inside `data_dir`.
    pub master_key_file: PathBuf,
    /// Create the key file when it is missing.
    pub auto_init_key: bool,
    pub admin: Option<AdminSeed>,
    pub backup: Option<BackupConfig>,
    /// Access token lifetime, and the outer limit renewals cannot pass.
    pub token_ttl_secs: u64,
    pub token_max_ttl_secs: u64,
    /// How often the retry loop looks at the backlog.
    pub sync_poll_secs: u64,
}

/// Flags shared by every subcommand.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct Args {
    /// Address to listen on, "host:port".
    #[arg(long, value_name = "ADDR")]
    pub listen: Option<String>,
    /// Vault directory (created 0700).
    #[arg(long, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,
    /// File holding the master key (created 0600 with --auto-init-key).
    #[arg(long, value_name = "FILE")]
    pub master_key_file: Option<PathBuf>,
    /// Generate the master key when the file does not exist.
    #[arg(long)]
    pub auto_init_key: bool,
}

impl ServerConfig {
    pub fn load(args: &Args) -> Result<Self, ConfigError> {
        Self::load_with(args, &from_process)
    }

    pub fn load_with(args: &Args, get: Lookup) -> Result<Self, ConfigError> {
        let data_dir = args
            .data_dir
            .clone()
            .or_else(|| get("LUCINA_SECRETS_DATA_DIR").map(PathBuf::from))
            .unwrap_or_else(default_data_dir);
        let master_key_file = args
            .master_key_file
            .clone()
            .or_else(|| get("LUCINA_SECRETS_MASTER_KEY_FILE").map(PathBuf::from))
            .unwrap_or_else(|| data_dir.join(crate::crypto::DEFAULT_KEY_FILE));
        Ok(Self {
            listen: args
                .listen
                .clone()
                .or_else(|| get("LUCINA_SECRETS_LISTEN"))
                .unwrap_or_else(|| "127.0.0.1:8088".into()),
            data_dir,
            master_key_file,
            auto_init_key: args.auto_init_key
                || matches!(
                    get("LUCINA_SECRETS_AUTO_INIT").map(|v| v.trim().to_lowercase()),
                    Some(v) if v == "1" || v == "true" || v == "yes"
                ),
            admin: AdminSeed::from_env(get)?,
            backup: BackupConfig::from_env(get)?,
            token_ttl_secs: number(get, "LUCINA_SECRETS_TOKEN_TTL_SECS", 3600)?,
            token_max_ttl_secs: number(get, "LUCINA_SECRETS_TOKEN_MAX_TTL_SECS", 86_400)?,
            sync_poll_secs: number(get, "LUCINA_SECRETS_SYNC_POLL_SECS", 30)?,
        })
    }

    /// Fail early on a nonsense configuration rather than at the first call.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.listen.parse::<std::net::SocketAddr>().map_err(|e| {
            ConfigError::bad(format!(
                "the listen address {} is not usable: {e}",
                self.listen
            ))
        })?;
        if self.token_ttl_secs == 0
            || self.token_max_ttl_secs == 0
            || self.token_ttl_secs > self.token_max_ttl_secs
        {
            return Err(ConfigError::bad(
                "LUCINA_SECRETS_TOKEN_TTL_SECS must be at least one second and no more than the maximum",
            ));
        }
        if self.sync_poll_secs == 0 {
            return Err(ConfigError::bad(
                "LUCINA_SECRETS_SYNC_POLL_SECS must be at least one second",
            ));
        }
        if let Some(seed) = &self.admin {
            seed.credentials()?;
        }
        if let Some(backup) = &self.backup {
            backup.check()?;
            read_file(
                &backup.client_id_file,
                "LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE",
            )?;
            read_file(
                &backup.client_secret_file,
                "LUCINA_SECRETS_BACKUP_CLIENT_SECRET_FILE",
            )?;
        }
        Ok(())
    }
}

/// `$XDG_DATA_HOME` (or `~/.local/share`) plus the service name.
fn default_data_dir() -> PathBuf {
    match from_process("XDG_DATA_HOME") {
        Some(xdg) => Path::new(&xdg).join("lucina-secrets"),
        None => match from_process("HOME") {
            Some(home) => Path::new(&home).join(".local/share/lucina-secrets"),
            None => PathBuf::from("lucina-secrets-data"),
        },
    }
}

fn number(get: Lookup, key: &str, fallback: u64) -> Result<u64, ConfigError> {
    match get(key) {
        Some(text) => text.trim().parse::<u64>().map_err(|_| {
            ConfigError::bad(format!("{key} is \"{text}\": it wants a number of seconds"))
        }),
        None => Ok(fallback),
    }
}

/// A credential file: one line, trimmed. The value goes back to the caller to
/// hash or send; it is never logged, and an empty file is an error.
pub fn read_file(path: &Path, what: &str) -> Result<String, ConfigError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| ConfigError::bad(format!("{what} ({}): {e}", path.display())))?;
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(ConfigError::bad(format!(
            "{what} ({}) is empty",
            path.display()
        )));
    }
    Ok(text)
}

fn is_loopback(url: &str) -> bool {
    url.starts_with("http://127.0.0.1")
        || url.starts_with("http://localhost")
        || url.starts_with("http://[::1]")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn lookup(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    fn load(pairs: &[(&str, &str)]) -> Result<ServerConfig, ConfigError> {
        let map = lookup(pairs);
        let get = from_map(&map);
        ServerConfig::load_with(&Args::default(), &get)
    }

    #[test]
    fn a_flag_beats_the_environment_and_both_beat_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let map = lookup(&[
            ("LUCINA_SECRETS_LISTEN", "127.0.0.1:9999"),
            ("LUCINA_SECRETS_DATA_DIR", &dir.path().display().to_string()),
        ]);
        let from_env = ServerConfig::load_with(&Args::default(), &from_map(&map)).unwrap();
        assert_eq!(from_env.listen, "127.0.0.1:9999");
        assert_eq!(from_env.data_dir, dir.path());
        assert_eq!(
            from_env.master_key_file,
            dir.path().join(crate::crypto::DEFAULT_KEY_FILE)
        );

        let from_flag = ServerConfig::load_with(
            &Args {
                listen: Some("0.0.0.0:1234".into()),
                ..Default::default()
            },
            &from_map(&map),
        )
        .unwrap();
        assert_eq!(from_flag.listen, "0.0.0.0:1234");

        let empty = lookup(&[("LUCINA_SECRETS_LISTEN", "   ")]);
        let plain = ServerConfig::load_with(&Args::default(), &from_map(&empty)).unwrap();
        assert_eq!(plain.listen, "127.0.0.1:8088");
        assert_eq!(plain.token_ttl_secs, 3600);
        assert_eq!(plain.token_max_ttl_secs, 86_400);
        assert_eq!(plain.sync_poll_secs, 30);
        assert!(plain.admin.is_none() && plain.backup.is_none());
    }

    #[test]
    fn auto_init_comes_from_the_flag_or_the_environment() {
        for (value, want) in [("1", true), ("true", true), ("YES", true), ("off", false)] {
            let got = load(&[("LUCINA_SECRETS_AUTO_INIT", value)]).unwrap();
            assert_eq!(got.auto_init_key, want, "{value}");
        }
        assert!(!load(&[]).unwrap().auto_init_key);
    }

    #[test]
    fn a_listen_address_and_a_token_lifetime_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("master.key");
        std::fs::write(&key, [7u8; crate::crypto::KEY_BYTES]).unwrap();
        let bad_addr = load(&[("LUCINA_SECRETS_LISTEN", "nonsense")]).unwrap();
        assert!(bad_addr.validate().is_err());
        assert!(load(&[("LUCINA_SECRETS_TOKEN_TTL_SECS", "not-a-number")]).is_err());
        assert!(load(&[("LUCINA_SECRETS_TOKEN_TTL_SECS", "0")])
            .unwrap()
            .validate()
            .is_err());
        // a token cannot outlive its own maximum
        assert!(load(&[
            ("LUCINA_SECRETS_TOKEN_TTL_SECS", "7200"),
            ("LUCINA_SECRETS_TOKEN_MAX_TTL_SECS", "3600"),
        ])
        .unwrap()
        .validate()
        .is_err());
        let ok = load(&[
            ("LUCINA_SECRETS_LISTEN", "127.0.0.1:8088"),
            ("LUCINA_SECRETS_DATA_DIR", &dir.path().display().to_string()),
        ])
        .unwrap();
        assert!(ok.validate().is_ok());
        assert!(load(&[("LUCINA_SECRETS_SYNC_POLL_SECS", "0")])
            .unwrap()
            .validate()
            .is_err());
    }

    #[test]
    fn a_backup_url_and_its_credential_files_are_checked_together() {
        let dir = tempfile::tempdir().unwrap();
        let id = dir.path().join("id");
        let secret = dir.path().join("secret");
        std::fs::write(&id, "client-backup\n").unwrap();
        std::fs::write(&secret, "backup-secret-value\n").unwrap();
        let d = |v: &Path| v.display().to_string();

        // a url with no identity to log in with is not a backup
        let half = load(&[("LUCINA_SECRETS_BACKUP_URL", "https://secrets.example")]).err();
        assert!(half.is_some(), "{half:?}");
        // nor an identity with no url
        assert!(load(&[("LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE", &d(&id))]).is_err());

        let cfg = load(&[
            ("LUCINA_SECRETS_BACKUP_URL", "https://secrets.example/"),
            ("LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE", &d(&id)),
            ("LUCINA_SECRETS_BACKUP_CLIENT_SECRET_FILE", &d(&secret)),
        ])
        .unwrap();
        let backup = cfg.backup.clone().unwrap();
        assert_eq!(backup.api, BackupApi::V4);
        assert_eq!(backup.base_url(), "https://secrets.example");
        assert!(cfg.validate().is_ok());

        // named but missing on disk: validate says so before serving
        let absent = load(&[
            ("LUCINA_SECRETS_BACKUP_URL", "https://secrets.example"),
            (
                "LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE",
                &d(&dir.path().join("nope")),
            ),
            ("LUCINA_SECRETS_BACKUP_CLIENT_SECRET_FILE", &d(&secret)),
        ])
        .unwrap();
        assert!(absent.validate().is_err());
        // an empty file is as good as none
        let blank = dir.path().join("blank");
        std::fs::write(&blank, "  \n").unwrap();
        let blank_cfg = load(&[
            ("LUCINA_SECRETS_BACKUP_URL", "https://secrets.example"),
            ("LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE", &d(&blank)),
            ("LUCINA_SECRETS_BACKUP_CLIENT_SECRET_FILE", &d(&secret)),
        ])
        .unwrap();
        assert!(blank_cfg.validate().is_err());
    }

    #[test]
    fn a_backup_url_is_https_or_loopback() {
        let backup = |url: &str| BackupConfig {
            url: url.into(),
            api: BackupApi::V3,
            client_id_file: PathBuf::from("id"),
            client_secret_file: PathBuf::from("secret"),
        };
        assert!(backup("https://secrets.example").check().is_ok());
        assert!(backup("http://127.0.0.1:8088").check().is_ok());
        assert!(backup("http://localhost:8088").check().is_ok());
        assert!(backup("http://[::1]:8088").check().is_ok());
        assert!(backup("http://tetris.example:8088").check().is_err());
        assert!(backup("secrets.example").check().is_err());
        assert!(load(&[
            ("LUCINA_SECRETS_BACKUP_URL", "http://tetris.example:8088"),
            ("LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE", "id"),
            ("LUCINA_SECRETS_BACKUP_CLIENT_SECRET_FILE", "secret"),
        ])
        .is_err());
    }

    #[test]
    fn the_backup_api_is_v4_until_told_otherwise() {
        assert_eq!(BackupApi::parse("v4").unwrap(), BackupApi::V4);
        assert_eq!(BackupApi::parse("4").unwrap(), BackupApi::V4);
        assert_eq!(BackupApi::parse("3").unwrap(), BackupApi::V3);
        assert_eq!(BackupApi::parse(" V3 ").unwrap(), BackupApi::V3);
        assert!(BackupApi::parse("v2").is_err());
        assert_eq!(BackupApi::V3.as_str(), "v3");
        let cfg = load(&[
            ("LUCINA_SECRETS_BACKUP_URL", "http://127.0.0.1:1"),
            ("LUCINA_SECRETS_BACKUP_API", "v3"),
            ("LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE", "id"),
            ("LUCINA_SECRETS_BACKUP_CLIENT_SECRET_FILE", "secret"),
        ])
        .unwrap();
        assert_eq!(cfg.backup.unwrap().api, BackupApi::V3);
        assert!(load(&[
            ("LUCINA_SECRETS_BACKUP_URL", "http://127.0.0.1:1"),
            ("LUCINA_SECRETS_BACKUP_API", "v9"),
            ("LUCINA_SECRETS_BACKUP_CLIENT_ID_FILE", "id"),
            ("LUCINA_SECRETS_BACKUP_CLIENT_SECRET_FILE", "secret"),
        ])
        .is_err());
    }

    #[test]
    fn a_credential_file_is_one_trimmed_line() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("client_id");
        std::fs::write(&good, "  client-lucina\n").unwrap();
        assert_eq!(read_file(&good, "id").unwrap(), "client-lucina");
        let empty = dir.path().join("empty");
        std::fs::write(&empty, "   \n").unwrap();
        assert!(read_file(&empty, "id").is_err());
        assert!(read_file(&dir.path().join("missing"), "id").is_err());
    }

    #[test]
    fn the_admin_identity_is_seeded_as_owner_unless_said() {
        let dir = tempfile::tempdir().unwrap();
        let id = dir.path().join("id");
        let secret = dir.path().join("secret");
        std::fs::write(&id, "client-lucina\n").unwrap();
        std::fs::write(&secret, "admin-secret-value\n").unwrap();
        let base = vec![
            (
                "LUCINA_SECRETS_ADMIN_CLIENT_ID_FILE".to_string(),
                id.display().to_string(),
            ),
            (
                "LUCINA_SECRETS_ADMIN_CLIENT_SECRET_FILE".to_string(),
                secret.display().to_string(),
            ),
        ];
        let admin = load_owned(&base).unwrap().admin.clone().unwrap();
        assert!(admin.owner);
        assert_eq!(admin.name, "lucina-server");
        assert_eq!(
            admin.credentials().unwrap(),
            ("client-lucina".into(), "admin-secret-value".into())
        );

        let mut with_role = base.clone();
        with_role.push((
            "LUCINA_SECRETS_ADMIN_ROLE".to_string(),
            "reader".to_string(),
        ));
        with_role.push((
            "LUCINA_SECRETS_ADMIN_NAME".to_string(),
            "tetris-box".to_string(),
        ));
        let reader = load_owned(&with_role).unwrap().admin.unwrap();
        assert!(!reader.owner);
        assert_eq!(reader.name, "tetris-box");

        // one file without the other is a mistake worth reporting
        assert!(load_owned(&base[..1]).is_err());
        assert!(load_owned(&base[1..]).is_err());
        assert!(load(&[]).unwrap().admin.is_none());
    }

    fn load_owned(pairs: &[(String, String)]) -> Result<ServerConfig, ConfigError> {
        let map: BTreeMap<String, String> = pairs.iter().cloned().collect();
        let get = from_map(&map);
        ServerConfig::load_with(&Args::default(), &get)
    }
}
