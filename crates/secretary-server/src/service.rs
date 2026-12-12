//! The service token: how Lucina (a server, not a device) reads
//! `/v1/insights/summary` and changes her outfit (`/v1/avatar*`).
//!
//! - One token, `svc_` + base64url(32 random bytes), in the file named by
//!   `SECRETARY_SERVICE_TOKEN_FILE`; only its SHA-256 is kept in memory and it
//!   is compared in constant time.
//! - It is accepted on the insights route (where device tokens and cookies
//!   are refused) and on the avatar routes (next to device auth, see
//!   [`crate::avatar`]). Device routes refuse it (their parser only accepts
//!   `sec_` tokens).
//!
//! A monitoring service's token (`mon_`, in the file named by
//! `SECRETARY_MONITOR_TOKEN_FILE`) is the same code with another prefix: it is
//! accepted on `POST /v1/monitor/alarm` and nowhere else, and the `svc_` token is
//! refused there (see [`crate::monitor`]).

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::{bail, Context};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::error::ApiError;
use crate::AppState;

pub const SERVICE_PREFIX: &str = "svc_";
/// A monitoring service's own prefix ([`crate::monitor`]).
pub const MONITOR_PREFIX: &str = "mon_";
/// `svc_` / `mon_` + at least 32 characters.
pub const MIN_LEN: usize = 36;
/// Rate-limit bucket shared by every service-token request.
pub const RATE_KEY: &str = "service";
/// Rate-limit bucket of the monitor route: its own, so a monitor cannot spend the
/// service token's calls and the service token cannot spend the monitor's.
pub const MONITOR_RATE_KEY: &str = "monitor";
/// Calls a minute of the monitor token ([`require_monitor`]).
pub const MONITOR_PER_MINUTE: u32 = 10;

#[derive(Clone)]
pub struct ServiceToken {
    hash: [u8; 32],
}

impl std::fmt::Debug for ServiceToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServiceToken(<set>)")
    }
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

impl ServiceToken {
    pub fn from_secret(token: &str) -> anyhow::Result<Self> {
        Self::from_prefixed(token, SERVICE_PREFIX)
    }

    /// A token of any kind. The prefix is the kind, so a `svc_` token never passes as
    /// a `mon_` one and the other way round; the digest is of the whole token.
    pub fn from_prefixed(token: &str, prefix: &str) -> anyhow::Result<Self> {
        let token = token.trim();
        if !token.starts_with(prefix) || token.len() < MIN_LEN {
            bail!("a {prefix} token must start with {prefix} and be at least {MIN_LEN} characters");
        }
        Ok(Self {
            hash: digest(token),
        })
    }

    /// Read `SECRETARY_SERVICE_TOKEN_FILE`. Never includes the content in errors.
    pub fn read_file(path: &str) -> anyhow::Result<Self> {
        Self::read_file_named(path, "SECRETARY_SERVICE_TOKEN_FILE", SERVICE_PREFIX)
    }

    /// Read `SECRETARY_MONITOR_TOKEN_FILE`. Never includes the content in errors.
    pub fn read_monitor_file(path: &str) -> anyhow::Result<Self> {
        Self::read_file_named(path, "SECRETARY_MONITOR_TOKEN_FILE", MONITOR_PREFIX)
    }

    fn read_file_named(path: &str, var: &str, prefix: &str) -> anyhow::Result<Self> {
        let meta = std::fs::metadata(path).with_context(|| format!("{var} {path}"))?;
        if meta.permissions().mode() & 0o077 != 0 {
            tracing::warn!(path, "token file is readable by group/others; chmod 600 it");
        }
        let raw = std::fs::read_to_string(path).with_context(|| format!("reading {var} {path}"))?;
        if raw.trim().is_empty() {
            bail!("{var} {path} is empty");
        }
        Self::from_prefixed(&raw, prefix).with_context(|| format!("{var} {path}"))
    }

    pub fn matches(&self, token: &str) -> bool {
        bool::from(digest(token).ct_eq(&self.hash))
    }
}

/// A fresh token of `prefix`.
pub fn generate_with(prefix: &str) -> anyhow::Result<String> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(format!("{prefix}{}", URL_SAFE_NO_PAD.encode(buf)))
}

/// A fresh service token.
pub fn generate() -> anyhow::Result<String> {
    generate_with(SERVICE_PREFIX)
}

/// Write a fresh token of `prefix` to `path` (mode 0600). Refuses to replace an
/// existing file unless `force`.
pub fn write_new_with(path: &Path, prefix: &str, force: bool) -> anyhow::Result<()> {
    let token = generate_with(prefix)?;
    if path.exists() && !force {
        bail!("{} exists; pass --force to replace it", path.display());
    }
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let result = (|| -> anyhow::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        writeln!(f, "{token}")?;
        f.sync_all()?;
        std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
        if let Some(d) = dir {
            if let Ok(d) = std::fs::File::open(d) {
                let _ = d.sync_all();
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Write a fresh service token to `path` (mode 0600).
pub fn write_new(path: &Path, force: bool) -> anyhow::Result<()> {
    write_new_with(path, SERVICE_PREFIX, force)
}

fn bearer_of<'a>(headers: &'a HeaderMap, prefix: &str) -> Option<&'a str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .split_once(' ')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim())
        .filter(|t| t.starts_with(prefix))
}

pub(crate) fn service_bearer(headers: &HeaderMap) -> Option<&str> {
    bearer_of(headers, SERVICE_PREFIX)
}

/// The monitor token of a request, if it carries one. A `svc_` token is not one:
/// the monitor route refuses it and no other route takes this.
pub(crate) fn monitor_bearer(headers: &HeaderMap) -> Option<&str> {
    bearer_of(headers, MONITOR_PREFIX)
}

/// Middleware for the service-only routes.
pub async fn require_service(
    State(st): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let Some(expected) = &st.service_token else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "service_token_not_configured",
            "SECRETARY_SERVICE_TOKEN_FILE is not set on the server",
        ));
    };
    match service_bearer(req.headers()) {
        Some(token) if expected.matches(token) => {}
        Some(_) => return Err(ApiError::unauthorized("unknown service token")),
        None => return Err(ApiError::unauthorized("this route needs a service token")),
    }
    if let Err(wait) = st.limiter.check(RATE_KEY) {
        return Err(ApiError::rate_limited(wait));
    }
    Ok(next.run(req).await)
}

/// Middleware for `POST /v1/monitor/alarm`: the monitor token alone, in its own
/// bucket ([`MONITOR_PER_MINUTE`] calls a minute, `Retry-After` on 429). Without
/// `SECRETARY_MONITOR_TOKEN_FILE` the route answers 503 and the monitor's retries
/// cost nothing here.
pub async fn require_monitor(
    State(st): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let Some(expected) = &st.monitor_token else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "monitor_token_not_configured",
            "SECRETARY_MONITOR_TOKEN_FILE is not set on the server",
        ));
    };
    match monitor_bearer(req.headers()) {
        Some(token) if expected.matches(token) => {}
        Some(_) => return Err(ApiError::unauthorized("unknown monitor token")),
        None => return Err(ApiError::unauthorized("this route needs a monitor token")),
    }
    if let Err(wait) = st.monitor_limiter.check(MONITOR_RATE_KEY) {
        return Err(ApiError::rate_limited(wait));
    }
    Ok(next.run(req).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn token_format_hashing_and_file_io() {
        let t = generate().unwrap();
        assert!(t.starts_with(SERVICE_PREFIX) && t.len() == 4 + 43);
        let s = ServiceToken::from_secret(&format!("  {t}\n")).unwrap();
        assert!(s.matches(&t));
        assert!(!s.matches(&generate().unwrap()));
        assert!(!format!("{s:?}").contains(&t[4..]));
        assert!(ServiceToken::from_secret("svc_short").is_err());
        assert!(ServiceToken::from_secret(&t.replacen("svc_", "sec_", 1)).is_err());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.token");
        write_new(&path, false).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(ServiceToken::read_file(path.to_str().unwrap())
            .unwrap()
            .matches(first.trim()));
        assert!(write_new(&path, false).is_err());
        write_new(&path, true).unwrap();
        assert_ne!(std::fs::read_to_string(&path).unwrap(), first);
        std::fs::write(&path, "\n").unwrap();
        assert!(ServiceToken::read_file(path.to_str().unwrap()).is_err());
    }

    #[test]
    fn a_monitor_token_is_the_same_code_with_another_prefix() {
        let t = generate_with(MONITOR_PREFIX).unwrap();
        assert!(t.starts_with(MONITOR_PREFIX) && t.len() == 4 + 43);
        let m = ServiceToken::from_prefixed(&format!("  {t}\n"), MONITOR_PREFIX).unwrap();
        assert!(m.matches(&t));
        assert!(
            !m.matches(&generate().unwrap()),
            "a service token is not a monitor token"
        );
        assert!(!format!("{m:?}").contains(&t[4..]));
        assert!(ServiceToken::from_prefixed(&t, SERVICE_PREFIX).is_err());
        assert!(ServiceToken::from_secret(&t).is_err());
        assert!(ServiceToken::from_prefixed("mon_short", MONITOR_PREFIX).is_err());
        assert!(ServiceToken::from_prefixed(
            &t.replacen(MONITOR_PREFIX, "svc_", 1),
            MONITOR_PREFIX
        )
        .is_err());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monitor.token");
        write_new_with(&path, MONITOR_PREFIX, false).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(ServiceToken::read_monitor_file(path.to_str().unwrap())
            .unwrap()
            .matches(first.trim()));
        assert!(write_new_with(&path, MONITOR_PREFIX, false).is_err());
        // Each reader takes only its own kind: a `svc_` file is no monitor token and the other way round.
        let svc = dir.path().join("service.token");
        write_new(&svc, false).unwrap();
        assert!(ServiceToken::read_monitor_file(svc.to_str().unwrap()).is_err());
        assert!(ServiceToken::read_file(path.to_str().unwrap()).is_err());
        std::fs::write(&path, "\n").unwrap();
        assert!(ServiceToken::read_monitor_file(path.to_str().unwrap()).is_err());
    }

    #[test]
    fn each_bearer_takes_only_its_own_prefix() {
        let headers = |token: &str| {
            let mut h = HeaderMap::new();
            h.insert(
                header::AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
            );
            h
        };
        let svc = generate().unwrap();
        let mon = generate_with(MONITOR_PREFIX).unwrap();
        assert!(service_bearer(&headers(&svc)).is_some());
        assert!(service_bearer(&headers(&mon)).is_none());
        assert!(monitor_bearer(&headers(&mon)).is_some());
        assert!(monitor_bearer(&headers(&svc)).is_none());
        assert!(monitor_bearer(&headers(&format!("sec_{mon}"))).is_none());
        // A device token and no header at all are neither.
        assert!(service_bearer(&headers(&format!("sec_{mon}"))).is_none());
        assert!(monitor_bearer(&HeaderMap::new()).is_none());
        assert!(service_bearer(&HeaderMap::new()).is_none());
    }
}
