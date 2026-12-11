//! What the vault holds. These shapes are the encrypted on-disk format, so
//! every field is `Serialize + Deserialize` and dated in RFC 3339 (UTC).
//!
//! A secret value is never here in the clear: [`Secret::value`] is a sealed
//! string from [`crate::crypto::MasterKey::seal_value`], bound to the row it
//! sits in.

use serde::{Deserialize, Serialize};

/// Vault file format this build writes.
pub const VAULT_FORMAT: u32 = 1;

/// The two permissions a LucinaSecrets identity can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Reads and writes, and drives the backup sync.
    Owner,
    /// Reads only: what Lucina's own machine identity is.
    Reader,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Reader => "reader",
        }
    }

    /// `owner`/`admin` write, `reader`/`read` only read.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_lowercase().as_str() {
            "owner" | "admin" => Some(Role::Owner),
            "reader" | "read" => Some(Role::Reader),
            _ => None,
        }
    }
}

/// A Universal Auth machine identity. Only the SHA-256 of the client secret
/// is kept, so a stolen vault file cannot log in anywhere.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    pub id: String,
    pub name: String,
    pub client_id: String,
    pub client_secret_hash: String,
    pub role: Role,
    pub created_at: String,
}

/// One environment of a project (`dev`, `staging`, `prod`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    pub slug: String,
    pub name: String,
}

/// The environments a new project gets.
pub fn default_environments() -> Vec<Environment> {
    ["dev", "staging", "prod"]
        .iter()
        .map(|s| Environment {
            slug: (*s).to_string(),
            name: (*s).to_string(),
        })
        .collect()
}

/// A project: what Infisical calls a workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub environments: Vec<Environment>,
    /// The same project's id on the backup Infisical, once known.
    pub backup_project_id: Option<String>,
    pub created_at: String,
}

/// A folder inside one project and environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: String,
    pub project_id: String,
    pub environment: String,
    pub path: String,
}

/// One secret: the sealed value, its name, where it lives and its history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Secret {
    pub id: String,
    pub project_id: String,
    pub environment: String,
    pub path: String,
    pub key: String,
    /// Sealed with the row's own aad. Never the value.
    pub value: String,
    #[serde(default)]
    pub comment: String,
    /// Bumped on every update, like Infisical's.
    pub version: u64,
    pub created_at: String,
    pub updated_at: String,
}

/// One issued access token. Only its digest is kept.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub token_hash: String,
    pub identity_id: String,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    /// No renewal past this, however many times the token is renewed.
    pub max_until_ms: u64,
}

/// Everything in `vault.enc`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultState {
    pub format: u32,
    #[serde(default)]
    pub identities: Vec<Identity>,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub folders: Vec<Folder>,
    #[serde(default)]
    pub secrets: Vec<Secret>,
    #[serde(default)]
    pub sessions: Vec<Session>,
}

impl Default for VaultState {
    fn default() -> Self {
        Self {
            format: VAULT_FORMAT,
            identities: Vec::new(),
            projects: Vec::new(),
            folders: Vec::new(),
            secrets: Vec::new(),
            sessions: Vec::new(),
        }
    }
}

/// What a queued replication job does on the backup Infisical.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationKind {
    CreateProject,
    CreateEnvironment,
    CreateFolder,
    UpsertSecret,
    DeleteSecret,
    /// A secret that changed name (Infisical's PATCH `newSecretName`).
    RenameSecret,
}

/// One committed local change that still has to reach the backup vault.
/// The secret value travels sealed, and is opened only for the call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mutation {
    pub id: String,
    pub kind: MutationKind,
    pub project_id: String,
    /// The backup project this belongs to, when it is a secret's or folder's.
    pub backup_project_id: Option<String>,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub key: String,
    /// For a rename: the name it moves to.
    #[serde(default)]
    pub new_key: Option<String>,
    /// For a move: the folder it moves to.
    #[serde(default)]
    pub new_path: Option<String>,
    /// Sealed value, for upserts.
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    /// `project/slug` on the backup, for CreateProject.
    #[serde(default)]
    pub name: Option<String>,
    pub attempts: u32,
    /// Unix millis before which the worker leaves this alone.
    pub next_try_ms: u64,
    pub enqueued_at: String,
    /// Why it is still here (status only, never a value).
    #[serde(default)]
    pub last_error: Option<String>,
}

/// `replication-queue.enc`: the write-through backlog and what it last did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Queue {
    #[serde(default)]
    pub items: Vec<Mutation>,
    pub last_synced_at: Option<String>,
    pub last_error: Option<String>,
}

/// `/` for none, `/a/b` otherwise: no trailing slash, no doubled slash.
pub fn normalize_path(raw: &str) -> String {
    let parts: Vec<&str> = raw
        .split('/')
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.is_empty() {
        return "/".to_string();
    }
    format!("/{}", parts.join("/"))
}

/// The folder a secret sits in, as Infisical reports it.
pub fn is_root_path(path: &str) -> bool {
    normalize_path(path) == "/"
}

/// A slug: lowercase letters, digits, dashes and dots.
pub fn valid_slug(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
}

/// A secret name: what Infisical accepts as `secretKey`.
pub fn valid_secret_key(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 256
        && !text
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '#' | '?' | '%'))
}

/// An environment name.
pub fn valid_environment(text: &str) -> bool {
    valid_slug(text)
}

/// Seconds from now to unix millis.
pub fn millis_after(now_ms: u64, secs: u64) -> u64 {
    now_ms.saturating_add(secs.saturating_mul(1000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_are_parsed_and_printed() {
        assert_eq!(Role::parse("Owner"), Some(Role::Owner));
        assert_eq!(Role::parse("  admin "), Some(Role::Owner));
        assert_eq!(Role::parse("reader"), Some(Role::Reader));
        assert_eq!(Role::parse("READ"), Some(Role::Reader));
        assert_eq!(Role::parse("root"), None);
        assert_eq!(Role::Owner.as_str(), "owner");
        assert_eq!(Role::Reader.as_str(), "reader");
    }

    #[test]
    fn paths_are_normalized() {
        assert_eq!(normalize_path(""), "/");
        assert_eq!(normalize_path("/"), "/");
        assert_eq!(normalize_path("lucina"), "/lucina");
        assert_eq!(normalize_path("/lucina/"), "/lucina");
        assert_eq!(normalize_path("//lucina///github//"), "/lucina/github");
        assert_eq!(normalize_path("/a/./b"), "/a/b");
        assert!(is_root_path(""));
        assert!(is_root_path("/"));
        assert!(!is_root_path("/lucina"));
    }

    #[test]
    fn names_and_slugs_are_checked() {
        assert!(valid_slug("lucina"));
        assert!(valid_slug("my-project.2"));
        assert!(!valid_slug(""));
        assert!(!valid_slug("Lucina"));
        assert!(!valid_slug("has space"));
        assert!(valid_secret_key("OPEN_METEO_API_KEY"));
        assert!(valid_secret_key("lowercase-name"));
        assert!(!valid_secret_key(""));
        assert!(!valid_secret_key("two words"));
        assert!(!valid_secret_key("a/b"));
        assert!(!valid_secret_key("hash#tag"));
        assert!(valid_environment("prod"));
        assert!(!valid_environment("PROD"));
    }

    #[test]
    fn a_new_project_starts_with_three_environments() {
        let envs = default_environments();
        let slugs: Vec<&str> = envs.iter().map(|e| e.slug.as_str()).collect();
        assert_eq!(slugs, vec!["dev", "staging", "prod"]);
    }

    #[test]
    fn millis_after_saturates() {
        assert_eq!(millis_after(1000, 2), 3000);
        assert_eq!(millis_after(u64::MAX, 1), u64::MAX);
    }

    #[test]
    fn the_state_round_trips_through_json() {
        let mut s = VaultState::default();
        s.projects.push(Project {
            id: "p1".into(),
            name: "Lucina".into(),
            slug: "lucina".into(),
            environments: default_environments(),
            backup_project_id: None,
            created_at: "2026-12-09T00:00:00Z".into(),
        });
        let json = serde_json::to_string(&s).unwrap();
        let back: VaultState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.projects.len(), 1);
        assert_eq!(back.projects[0].environments.len(), 3);
        // an older file without the newer fields still opens
        let old: VaultState = serde_json::from_str(r#"{"format":1,"projects":[]}"#).unwrap();
        assert!(old.identities.is_empty());
    }
}
