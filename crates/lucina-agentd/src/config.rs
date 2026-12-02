//! Where the daemon keeps its state and listens.

use std::path::PathBuf;

/// `LUCINA_AGENTD_SOCKET`, honoured by the daemon and `lagent`.
pub const SOCKET_ENV: &str = "LUCINA_AGENTD_SOCKET";
/// `LUCINA_AGENTD_DEV=1` registers the mock providers (Paseo: `PASEO_NODE_ENV=development`).
pub const DEV_ENV: &str = "LUCINA_AGENTD_DEV";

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

/// `$HOME`. Without one the daemon and `lagent` stop here, saying what to pass instead, rather
/// than keep their socket and state in a directory every user can write to.
fn home() -> PathBuf {
    home_from(std::env::var_os("HOME")).unwrap_or_else(|e| {
        panic!("{e}: set HOME, or pass --state-dir and --socket (or LUCINA_AGENTD_SOCKET)")
    })
}

/// `$LUCINA_AGENTD_SOCKET`, else `$XDG_RUNTIME_DIR/lucina-agentd/agentd.sock`, else
/// `~/.local/state/lucina-agentd/agentd.sock`.
pub fn default_socket() -> PathBuf {
    if let Some(p) = std::env::var_os(SOCKET_ENV) {
        return PathBuf::from(p);
    }
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join("lucina-agentd").join("agentd.sock"),
        None => home().join(".local/state/lucina-agentd/agentd.sock"),
    }
}

/// `<home>/.local/share/lucina-agentd`: refused without a home.
pub fn default_state_dir_from(home: Option<std::ffi::OsString>) -> Result<PathBuf, String> {
    Ok(home_from(home).expect("HOME").join(".local/share/lucina-agentd"))
}

/// `~/.local/share/lucina-agentd`.
pub fn default_state_dir() -> PathBuf {
    home().join(".local/share/lucina-agentd")
}

pub fn dev_enabled() -> bool {
    std::env::var(DEV_ENV).map(|v| v == "1" || v == "true").unwrap_or(false)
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
    }

    #[test]
    fn a_home_that_is_not_set_is_refused_not_put_in_tmp() {
        assert_eq!(home_from(Some("/home/x".into())), Ok(PathBuf::from("/home/x")));
        for bad in [None, Some(""), Some("rel/dir")] {
            let e = home_from(bad.map(Into::into)).unwrap_err();
            assert!(e.contains("HOME"), "{bad:?}: {e}");
        }
    }
}
