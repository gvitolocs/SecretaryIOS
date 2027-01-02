//! Where the daemon keeps its state and listens, plus service-wide settings
//! (`~/.config/lucina-agentd/config.toml`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// `LUCINA_AGENTD_SOCKET`, honoured by the daemon and `lagent`.
pub const SOCKET_ENV: &str = "LUCINA_AGENTD_SOCKET";
/// `LUCINA_AGENTD_DEV=1` registers the mock providers (Paseo: `PASEO_NODE_ENV=development`).
pub const DEV_ENV: &str = "LUCINA_AGENTD_DEV";
/// Relative path under `$HOME` for the service configuration file.
pub const SERVICE_CONFIG_REL: &str = ".config/lucina-agentd/config.toml";
/// Optional path override for the service configuration file.
pub const SERVICE_CONFIG_ENV: &str = "LUCINA_AGENTD_CONFIG";
/// Optional comma-separated override for `full_access_providers` (empty string disables all).
pub const FULL_ACCESS_PROVIDERS_ENV: &str = "LUCINA_AGENTD_FULL_ACCESS_PROVIDERS";

/// Providers whose owner-started runs default to full access when no mode is named
/// (owner decision, 2026-12-31). To go back to asking/workspace-fenced defaults, remove a
/// provider from `full_access_providers` in `~/.config/lucina-agentd/config.toml`, set
/// `full_access_providers = []`, or set `LUCINA_AGENTD_FULL_ACCESS_PROVIDERS=""`.
/// `claude` and `codex` are deliberately excluded and keep their own defaults.
pub const DEFAULT_FULL_ACCESS_PROVIDERS: &[&str] = &["antigravity", "qoder", "lucinacode"];

fn default_full_access_providers() -> Vec<String> {
    DEFAULT_FULL_ACCESS_PROVIDERS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// `$LUCINA_AGENTD_CONFIG`, else `$HOME/.config/lucina-agentd/config.toml`.
pub fn service_config_path() -> Option<PathBuf> {
    std::env::var_os(SERVICE_CONFIG_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(SERVICE_CONFIG_REL))
        })
}

/// Service-wide configuration read from `~/.config/lucina-agentd/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceConfig {
    /// Providers that default to full access on owner-started runs (`local`, owner devices,
    /// pipeline jobs/chains/continuations) when no mode is explicitly named.
    /// Owner decision (2026-12-31); remove entries or set `[]` to revert.
    #[serde(default = "default_full_access_providers")]
    pub full_access_providers: Vec<String>,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            full_access_providers: default_full_access_providers(),
        }
    }
}

impl ServiceConfig {
    /// Loads the service configuration from `$LUCINA_AGENTD_CONFIG` or
    /// `$HOME/.config/lucina-agentd/config.toml`, then applies `LUCINA_AGENTD_FULL_ACCESS_PROVIDERS`
    /// if set. Missing or unreadable files fall back to [`ServiceConfig::default`].
    pub fn load() -> Self {
        let mut cfg = service_config_path()
            .as_deref()
            .map(Self::load_from_path)
            .unwrap_or_default();
        if let Ok(raw) = std::env::var(FULL_ACCESS_PROVIDERS_ENV) {
            cfg.full_access_providers = raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
        cfg
    }

    /// Loads the service configuration from a specific TOML file path.
    pub fn load_from_path(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        match toml::from_str::<ServiceConfig>(&text) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "unreadable lucina-agentd config.toml; using defaults"
                );
                Self::default()
            }
        }
    }
}

/// The full-access mode id to apply when an owner-started run names no mode and `provider_id`
/// is listed in `full_access_providers`. Returns `None` for unlisted providers (such as `claude`
/// and `codex`) and for providers that enforce full access via environment (`lucinacode`).
pub fn full_access_mode_for(
    provider_id: &str,
    full_access_providers: &[String],
) -> Option<&'static str> {
    if !full_access_providers.iter().any(|p| p == provider_id) {
        return None;
    }
    match provider_id {
        "antigravity" => Some(crate::providers::antigravity::FULL_MODE_ID),
        "qoder" => Some("bypass_permissions"),
        _ => None,
    }
}

/// Whether `provider_id` is enabled in `full_access_providers`.
pub fn is_full_access_provider(provider_id: &str, full_access_providers: &[String]) -> bool {
    full_access_providers.iter().any(|p| p == provider_id)
}

/// The home directory a `HOME` value names: refused when it is missing, empty or relative, so
/// nothing ever falls back to a shared directory like `/tmp` (LA-C088).
pub fn home_from(value: Option<std::ffi::OsString>) -> Result<PathBuf, String> {
    match value.map(PathBuf::from) {
        Some(p) if p.is_absolute() => Ok(p),
        Some(p) if p.as_os_str().is_empty() => Err("HOME is empty".into()),
        Some(p) => Err(format!("HOME is not an absolute path: {}", p.display())),
        None => Err("HOME is not set".into()),
    }
}

/// What to do when there is no home: said with every refusal of a default path.
const NO_HOME_HINT: &str = "set HOME, or pass --state-dir and --socket (or LUCINA_AGENTD_SOCKET)";

/// `$LUCINA_AGENTD_SOCKET`, else `$XDG_RUNTIME_DIR/lucina-agentd/agentd.sock`, else
/// `~/.local/state/lucina-agentd/agentd.sock`; refused, never guessed, when none of them is had.
pub fn default_socket() -> Result<PathBuf, String> {
    default_socket_from(
        std::env::var_os(SOCKET_ENV),
        std::env::var_os("XDG_RUNTIME_DIR"),
        std::env::var_os("HOME"),
    )
}

/// [`default_socket`] from the three values it reads.
pub fn default_socket_from(
    socket: Option<std::ffi::OsString>,
    xdg_runtime_dir: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    if let Some(p) = socket.filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    match xdg_runtime_dir.filter(|d| !d.is_empty()) {
        Some(dir) => Ok(PathBuf::from(dir).join("lucina-agentd").join("agentd.sock")),
        None => home_from(home)
            .map(|h| h.join(".local/state/lucina-agentd/agentd.sock"))
            .map_err(|e| format!("{e}: no daemon socket: {NO_HOME_HINT}")),
    }
}

/// `<home>/.local/share/lucina-agentd`: refused without a home.
pub fn default_state_dir_from(home: Option<std::ffi::OsString>) -> Result<PathBuf, String> {
    home_from(home)
        .map(|h| h.join(".local/share/lucina-agentd"))
        .map_err(|e| format!("{e}: no state directory: {NO_HOME_HINT}"))
}

/// `~/.local/share/lucina-agentd`; refused, never guessed, without a home.
pub fn default_state_dir() -> Result<PathBuf, String> {
    default_state_dir_from(std::env::var_os("HOME"))
}

pub fn dev_enabled() -> bool {
    std::env::var(DEV_ENV)
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false)
}

/// Replace a leading `$HOME` with `~` (Paseo `shortenPath`).
pub fn shorten_path(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && path.starts_with(&h) => format!("~{}", &path[h.len()..]),
        _ => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_home_the_default_state_dir_is_an_error_not_a_panic() {
        assert_eq!(
            default_state_dir_from(Some("/home/x".into())),
            Ok(PathBuf::from("/home/x/.local/share/lucina-agentd"))
        );
        let e = default_state_dir_from(None).unwrap_err();
        assert!(e.contains("HOME"), "{e}");
        // The socket: the variable, the runtime directory, the home, or a plain refusal.
        let s = |v: Option<&str>, x: Option<&str>, h: Option<&str>| {
            default_socket_from(v.map(Into::into), x.map(Into::into), h.map(Into::into))
        };
        assert_eq!(s(Some("/s.sock"), None, None), Ok(PathBuf::from("/s.sock")));
        assert_eq!(
            s(None, Some("/run/u"), None),
            Ok(PathBuf::from("/run/u/lucina-agentd/agentd.sock"))
        );
        assert_eq!(
            s(None, None, Some("/home/x")),
            Ok(PathBuf::from(
                "/home/x/.local/state/lucina-agentd/agentd.sock"
            ))
        );
        let e = s(None, None, None).unwrap_err();
        assert!(e.contains("HOME") && e.contains("--socket"), "{e}");
    }

    #[test]
    fn a_home_that_is_not_set_is_refused_not_put_in_tmp() {
        assert_eq!(
            home_from(Some("/home/x".into())),
            Ok(PathBuf::from("/home/x"))
        );
        for bad in [None, Some(""), Some("rel/dir")] {
            let e = home_from(bad.map(Into::into)).unwrap_err();
            assert!(e.contains("HOME"), "{bad:?}: {e}");
        }
    }
}
