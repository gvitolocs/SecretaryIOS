//! Who is calling: a bearer access token, and what it may do.
//!
//! A token is minted by the login endpoint and kept in the vault only as a
//! SHA-256 digest, so after the login response is written this is the last
//! place the clear token exists — and it dies with the request.
//!
//! Two extractors come out of it: [`Authed`] for anything that reads,
//! [`Owner`] for anything that writes. Deciding that here is what lets the
//! handlers stay short.

use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::header;
use axum::http::request::Parts;
use axum::http::StatusCode;

use crate::api::ApiError;
use crate::model::Identity;
use crate::App;

/// A caller that presented a valid access token.
pub struct Authed {
    pub identity: Identity,
    token: String,
}

impl std::fmt::Debug for Authed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authed")
            .field("identity", &self.identity.name)
            .field("role", &self.identity.role.as_str())
            .finish_non_exhaustive()
    }
}

impl Authed {
    pub fn is_owner(&self) -> bool {
        self.identity.role == crate::model::Role::Owner
    }

    /// The presented token, for `POST /api/v1/auth/token/renew`.
    pub fn token(&self) -> &str {
        &self.token
    }
}

/// The `Bearer` token on a request, or `None`.
fn bearer(parts: &Parts) -> Option<&str> {
    parts
        .headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()
        .map(str::trim)
        .and_then(|v| {
            v.get(7..)
                .filter(|_| v[..7].eq_ignore_ascii_case("bearer "))
        })
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

impl FromRequestParts<Arc<App>> for Authed {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<App>,
    ) -> Result<Self, Self::Rejection> {
        let Some(token) = bearer(parts) else {
            return Err(ApiError::unauthorized(
                "an access token is required: log in through /api/v1/auth/universal-auth/login",
            ));
        };
        let (_, identity) = state.vault.session_for(token).ok_or_else(|| {
            ApiError::unauthorized("the access token is not valid or has expired")
        })?;
        Ok(Self {
            identity,
            token: token.to_string(),
        })
    }
}

/// A caller allowed to change the vault.
pub struct Owner(pub Authed);

impl std::ops::Deref for Owner {
    type Target = Authed;
    fn deref(&self) -> &Authed {
        &self.0
    }
}

impl FromRequestParts<Arc<App>> for Owner {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<App>,
    ) -> Result<Self, Self::Rejection> {
        let authed = Authed::from_request_parts(parts, state).await?;
        if !authed.is_owner() {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "this identity only reads",
            ));
        }
        Ok(Self(authed))
    }
}

/// A rejected login: the same answer whatever was wrong, so a response cannot
/// be used to find out which client ids exist.
pub fn login_failed() -> ApiError {
    ApiError::unauthorized("clientId or clientSecret is not valid")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{from_map, Args, ServerConfig};
    use crate::model::Role;
    use axum::body::Body;
    use axum::http::Request;
    use std::collections::BTreeMap;
    use tower::ServiceExt;

    /// A server with one identity of `role` and a live token for it.
    fn app_with(role: Role, ttl: u64) -> (Arc<App>, String) {
        let dir = tempfile::tempdir().unwrap().keep();
        let map: BTreeMap<String, String> = BTreeMap::new();
        let cfg = ServerConfig::load_with(
            &Args {
                data_dir: Some(dir),
                auto_init_key: true,
                ..Default::default()
            },
            &from_map(&map),
        )
        .unwrap();
        let app = App::start(cfg).unwrap();
        let (identity, _) = app
            .vault
            .seed_identity("caller", "client-caller", "caller-secret-value", role)
            .unwrap();
        let token = app
            .vault
            .issue_token(&identity.id, ttl, app.cfg.token_max_ttl_secs)
            .unwrap();
        (app, token)
    }

    async fn get(app: &Arc<App>, uri: &str, auth: Option<&str>) -> axum::response::Response {
        let mut req = Request::builder().uri(uri);
        if let Some(token) = auth {
            req = req.header(header::AUTHORIZATION, token);
        }
        app.router()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_missing_or_malformed_header_is_an_unauthorized_401() {
        let (app, token) = app_with(Role::Owner, 600);
        let anonymous = get(&app, "/api/v1/workspace", None).await;
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(anonymous.headers()[header::WWW_AUTHENTICATE], "Bearer");

        for header_value in [
            "Basic dGM6eQ==",
            "Bearer",
            "Bearer   ",
            "Bearer never-issued",
            "bearer wrong-length",
        ] {
            let resp = get(&app, "/api/v1/workspace", Some(header_value)).await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{header_value}");
        }
        // the same token, right form: through
        assert_eq!(
            get(&app, "/api/v1/workspace", Some(&format!("Bearer {token}")))
                .await
                .status(),
            StatusCode::OK
        );
        // and lower-case is just as good
        assert_eq!(
            get(&app, "/api/v1/workspace", Some(&format!("bearer {token}")))
                .await
                .status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_reader_reads_and_is_refused_a_write() {
        let (app, token) = app_with(Role::Reader, 600);
        let auth = format!("Bearer {token}");
        let read = get(&app, "/api/v1/workspace", Some(&auth)).await;
        assert_eq!(read.status(), StatusCode::OK);

        let write = app
            .router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/workspace")
                    .header(header::AUTHORIZATION, &auth)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"name":"Tetris"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(write.status(), StatusCode::FORBIDDEN);
        // the project it tried to make was not made
        assert_eq!(app.vault.project_count(), 0);
    }

    #[tokio::test]
    async fn a_token_stops_working_at_its_expiry() {
        let (app, token) = app_with(Role::Owner, 1);
        let auth = format!("Bearer {token}");
        assert_eq!(
            get(&app, "/api/v1/workspace", Some(&auth)).await.status(),
            StatusCode::OK
        );
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert_eq!(
            get(&app, "/api/v1/workspace", Some(&auth)).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn an_authed_caller_prints_who_but_never_their_secret() {
        let (app, token) = app_with(Role::Owner, 60);
        let (session, identity) = app.vault.session_for(&token).unwrap();
        let authed = Authed {
            identity: identity.clone(),
            token: token.clone(),
        };
        let text = format!("{authed:?}");
        assert!(text.contains("caller"), "{text}");
        assert!(!text.contains(&token), "{text}");
        assert!(!text.contains("caller-secret-value"), "{text}");
        assert_eq!(authed.identity.id, identity.id);
        assert_eq!(authed.token(), &token);
        assert!(authed.is_owner());
        assert!(session.expires_at_ms > crate::store::now_ms());
    }
}
