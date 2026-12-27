//! Dynamic plugins (LT-C007), the gateway's half: the installed-plugin store,
//! the `/v1/plugins*` routes the apps manage it with, and the two proxies a
//! plugin pane lives behind — a sandboxed UI and an API relay.
//!
//! Three sources, kept in `$SECRETARY_DATA_DIR/plugins.json` (0600, written the
//! `devices.rs` way: an exclusive lock, a temp file, a rename):
//!
//! | `sourceKind`   | what it is                               | UI                      | API                                         |
//! |----------------|------------------------------------------|-------------------------|---------------------------------------------|
//! | `lucina`       | a service on Lucina's machine             | proxied from Lucina     | `{lucina}/api/secretary/plugins/{id}/api/…`  |
//! | `manifest_url` | a public `https://` manifest, read once   | the HTML kept inline    | its own `apiBase`, fetched here              |
//! | `bundle`       | self-contained HTML the owner handed over | the HTML kept inline    | none (`400`)                                |
//!
//! Who may touch it: the owner's own apps. `auth::require_device` in front
//! (device token or web session, CSRF on writes, rate limit), then
//! [`owner_gate`] on every route, which also refuses a service token and a test
//! device. Nothing that is not the owner can install, list or call a plugin.
//!
//! A plugin that can play media is a *screen* (TC-C048, the gateway's half of
//! "Play on TV"). Its manifest declares `"capabilities": ["play-media"]` and a
//! `"plays"` list; both are read at install, bounded to a short list of short
//! lower-case words and kept on the record. `GET /v1/screens` lists the enabled
//! ones and `POST /v1/screens/{id}/play` relays a cast request to that plugin's
//! `play` API path through the same relay as `/v1/plugins/{id}/api/…`, so every
//! guard of that relay applies unchanged. Both routes are the owner's alone,
//! under the same gate as the rest of `/v1/plugins`.
//!
//! The sandbox. A UI answer is built here from an upstream's status, body and
//! content type only — never its other headers, so nobody's `Set-Cookie` rides
//! along — and carries [`SANDBOX_CSP`]. That policy also replaces the gateway's
//! own `frame-ancestors 'none'`, which `app()` sets `if_not_present`, so the app
//! can frame the pane at all. `connect-src 'none'` is the reason a page gets
//! [`bridge`]: sandboxed it has no origin and cannot reach `/v1/*` itself, so its
//! relative `api/…` calls are handed to whoever holds the session — the iOS
//! script handler, or the framing page.
//!
//! Nothing from outside is trusted further than [`public_https`]: `https://`, no
//! name that resolves to a local or private address, no automatic redirect.
//! Inside Lucina's machine the rule is the opposite one — loopback only — and it
//! lives in `lucina-server`'s `plugins.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as PathExtract, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{from_fn, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::Identity;
use crate::devices::{lock_file, now_rfc3339, save_json_atomic};
use crate::error::{ApiError, JsonBody};
use crate::links::{owner_only, private_ip, text_field};
use crate::AppState;

const PLUGINS_FILE: &str = "plugins.json";
const PLUGINS_LOCK: &str = "plugins.lock";

/// A manifest read from a plugin.
pub const MAX_MANIFEST: usize = 256 * 1024;
/// The HTML of a plugin page.
pub const MAX_HTML: usize = 1024 * 1024;
/// A body relayed to a plugin API.
pub const MAX_BODY: usize = 2 * 1024 * 1024;
/// `GET /v1/plugins` asks Lucina what it has; the answer is optional.
const CATALOG_TIMEOUT: Duration = Duration::from_secs(3);
/// A plugin call, either way.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// A manifest or a page from the internet.
const EXTERNAL_TIMEOUT: Duration = Duration::from_secs(20);

/// The policy of every plugin UI: an opaque origin, nothing loaded, nothing
/// reached, no form leaving, framable only by this app.
pub const SANDBOX_CSP: &str = "sandbox allow-scripts allow-forms; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'none'; form-action 'none'; frame-ancestors 'self'; base-uri 'none'";

/// The policy of an answer from the API relay. A plugin's bytes travel over the
/// gateway's own origin here, so the answer is inert: no script, no document, no
/// framing and nothing the browser is free to guess a type for.
pub const API_CSP: &str = "sandbox; default-src 'none'; frame-ancestors 'none'";

// ------------------------------------------------------------------ screens

/// The one capability that makes a plugin a screen (TC-C048).
const CAP_PLAY_MEDIA: &str = "play-media";
/// How many words a `capabilities`/`plays` list may hold. A short list.
const MAX_WORDS: usize = 16;
/// How long one such word may be. A short word.
const MAX_WORD: usize = 32;
/// The `item` id and the `album` name of a play request.
const MAX_PLAY_FIELD: usize = 512;
/// The largest start position (`positionMs`) we relay: a hundred years, in ms.
const MAX_POSITION_MS: i64 = 100 * 366 * 24 * 60 * 60 * 1000;
/// The play request body: a handful of short fields, never a large one.
const MAX_PLAY_BODY: usize = 16 * 1024;
/// The relay's own code for a plugin that does not answer ([`unreachable`]) — the only
/// failure of the relay that means the screen is out of reach.
const PLUGIN_UNAVAILABLE: &str = "plugin_unavailable";
/// What a `502 screen_unreachable` says: the contract's own sentence, never a reason
/// from inside the gateway.
const SCREEN_QUIET: &str = "the screen is not answering";
/// What a refusal of an id that is not an installed, enabled screen says.
const NOT_A_SCREEN: &str = "no screen with that id plays media";

/// The `error` codes of the two screens routes, each named once here. The first five are the
/// refusals these handlers make themselves; the last two are what the machinery behind them
/// answers with — no API to relay to, no way to Lucina — and reach a play request because it goes
/// through `/v1/plugins/{id}/api…`. Each keeps the status and words it had there, only in this
/// route's shape ([`screens_refusal`]), so the apps switch on one closed set: the unit test
/// `the_screens_routes_answer_with_codes_from_one_closed_list` holds every answer of these routes
/// to it. `internal` comes from `error.rs` and is named there, and is what a plugin store this
/// server cannot read is answered with: the gateway's own failure, and one it says so.
///
/// What is *not* on this list is a failure of the relay that happened before a request reached the
/// screen — an address that cannot carry the fixed `play` path, a record gone between the two
/// reads, a stored apiBase the guard turns down. `not_found`, `bad_request`, `busy` and
/// `unsupported` are what the contract lets *the screen* answer with, so a screen that was never
/// asked is never reported as having said them ([`never_reached_the_screen`]): the app hears the
/// contract's `502 screen_unreachable`. Nor is it an answer of anything but the screen standing
/// at that address — the layer behind it in its own codes, or any HTTP server's page and
/// redirect: what is not one of the contract's rows is the same unreachable screen
/// ([`is_screens_answer`]). Nor is it the refusals the device gate makes before a
/// handler runs (`unauthorized`, `csrf`, `rate_limited`): those are what every `/v1/plugins` route
/// answers with, nested, and this route cannot answer them in its own shape because they are not
/// this route's to make. `owner_only` is: both handlers call [`owner_gate`] themselves, so they
/// answer it flat like every other refusal of theirs.
const ERR_BAD_REQUEST: &str = "bad_request";
/// An id that is not an installed, enabled screen. The screen's own `404 not_found` says the
/// *item* is not there: they share a status, and `message` is free text, so this code is the
/// only thing that tells them apart.
const ERR_NOT_A_SCREEN: &str = "not_a_screen";
const ERR_UNSUPPORTED: &str = "unsupported";
const ERR_SCREEN_UNREACHABLE: &str = "screen_unreachable";
/// The device behind an owner-only route is not the owner's own app. Named here because these two
/// routes make the refusal themselves, and so owe it their own shape.
const ERR_OWNER_ONLY: &str = "owner_only";
const ERR_PLUGIN_API_MISSING: &str = "plugin_api_missing";
const ERR_LUCINA_NOT_CONFIGURED: &str = "lucina_not_configured";

// ------------------------------------------------------------------ the store

/// One installed plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon: Option<String>,
    /// What this plugin says it can do, e.g. `["play-media"]`. Read from the
    /// manifest at install, bounded (see [`word_list`]); an older record
    /// installed before TC-C048 has none until it learns them (see
    /// [`PluginStore::learn_capabilities`]).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Which media kinds this plugin plays, e.g. `["video", "photo"]`. Bounded
    /// like [`Self::capabilities`]; a `play` request's `kind` must be one of these.
    #[serde(default)]
    pub plays: Vec<String>,
    /// Where its page lives at the source: `/ui/` unless it says otherwise.
    #[serde(default = "default_ui_path")]
    pub ui_path: String,
    /// Where its API lives at the source: `/api` unless it says otherwise.
    #[serde(default = "default_api_prefix")]
    pub api_prefix: String,
    /// `lucina` | `manifest_url` | `bundle`.
    pub source_kind: String,
    #[serde(default)]
    pub source_url: Option<String>,
    /// The page kept for `manifest_url` and `bundle`; served with the bridge.
    #[serde(default)]
    pub inline_html: Option<String>,
    /// The plugin's own API origin (`manifest_url`), guarded at install.
    #[serde(default)]
    pub api_base: Option<String>,
    pub enabled: bool,
    pub installed_at: String,
}

fn default_ui_path() -> String {
    "/ui/".into()
}

fn default_api_prefix() -> String {
    "/api".into()
}

impl InstalledPlugin {
    /// What the apps see: everything but the page itself.
    pub fn summary(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "version": self.version,
            "description": self.description,
            "icon": self.icon,
            "capabilities": self.capabilities,
            "plays": self.plays,
            "uiPath": self.ui_path,
            "apiPrefix": self.api_prefix,
            "sourceKind": self.source_kind,
            "sourceUrl": self.source_url,
            "apiBase": self.api_base,
            "enabled": self.enabled,
            "installedAt": self.installed_at,
            "hasInlineUi": self.inline_html.is_some(),
        })
    }

    /// The relay a page of this plugin is told to call.
    fn api_relay(&self) -> String {
        format!("/v1/plugins/{}/api/", self.id)
    }

    /// Whether its UI and API go through Lucina.
    fn via_lucina(&self) -> bool {
        self.source_kind == "lucina"
    }
}

/// `plugins.json`, and the way to Lucina.
pub struct PluginStore {
    dir: PathBuf,
    guard: Mutex<()>,
    /// `None` without `SECRETARY_LUCINA_TOKEN_FILE`: a `lucina` plugin cannot be
    /// installed or used then, anything can.
    lucina: Option<Lucina>,
    http: reqwest::Client,
}

struct Lucina {
    base: String,
    auth: String,
}

impl PluginStore {
    pub fn new(data_dir: &Path, lucina_url: &str, lucina_token: Option<&str>) -> Self {
        // No automatic redirect: an outside address is checked here by hand, in
        // `public_https`, and a client that follows a hop on its own is not.
        let http = reqwest::Client::builder()
            .user_agent(concat!("secretary-server/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self {
            dir: data_dir.to_path_buf(),
            guard: Mutex::new(()),
            lucina: lucina_token.map(|t| Lucina {
                base: lucina_url.trim_end_matches('/').to_owned(),
                auth: format!("Bearer {t}"),
            }),
            http,
        }
    }

    fn all(&self) -> Result<Vec<InstalledPlugin>, ApiError> {
        let list = match std::fs::read(self.dir.join(PLUGINS_FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                tracing::error!(error = %e, "plugins.json is unreadable");
                ApiError::internal("the plugin store is corrupt")
            })?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                tracing::error!(error = %e, "plugins.json cannot be read");
                return Err(ApiError::internal("the plugin store is unavailable"));
            }
        };
        // Two entries for one id would answer a UI route from either of them.
        if list
            .iter()
            .map(|p: &InstalledPlugin| p.id.clone())
            .collect::<BTreeSet<String>>()
            .len()
            != list.len()
        {
            return Err(ApiError::internal("the plugin store has duplicate ids"));
        }
        Ok(list)
    }

    /// Read-modify-write under this process's lock and the data dir's flock, the
    /// way `devices.rs` does it.
    fn mutate<T>(&self, f: impl FnOnce(&mut Vec<InstalledPlugin>) -> T) -> Result<T, ApiError> {
        let _guard = self.guard.lock().unwrap_or_else(|p| p.into_inner());
        let _flock = lock_file(&self.dir, PLUGINS_LOCK).map_err(|e| {
            tracing::error!(error = %e, "the plugin store cannot be locked");
            ApiError::internal("the plugin store is unavailable")
        })?;
        let mut list = self.all()?;
        let out = f(&mut list);
        list.sort_by(|a, b| a.id.cmp(&b.id));
        save_json_atomic(&self.dir, PLUGINS_FILE, &list).map_err(|e| {
            tracing::error!(error = %e, "plugins.json cannot be written");
            ApiError::internal("the plugin store could not be saved")
        })?;
        Ok(out)
    }

    pub fn list(&self) -> Result<Vec<InstalledPlugin>, ApiError> {
        self.all()
    }

    pub fn get(&self, id: &str) -> Result<Option<InstalledPlugin>, ApiError> {
        Ok(self.all()?.into_iter().find(|p| p.id == id))
    }

    /// Add or replace: installing the same plugin again updates it in place.
    pub fn put(&self, plugin: InstalledPlugin) -> Result<InstalledPlugin, ApiError> {
        self.mutate(|list| {
            match list.iter().position(|p| p.id == plugin.id) {
                Some(i) => list[i] = plugin.clone(),
                None => list.push(plugin.clone()),
            }
            plugin
        })
    }

    pub fn remove(&self, id: &str) -> Result<bool, ApiError> {
        self.mutate(|list| {
            let before = list.len();
            list.retain(|p| p.id != id);
            list.len() != before
        })
    }

    /// Teach a record the words the catalogue names for it: `capabilities` and `plays` each gain
    /// every word their entry has that the record does not hold yet, through the same locked,
    /// atomic write every other change uses. Used when `GET /v1/screens` finds an installed record
    /// behind its plugin — one that predates TC-C048, one that knows its capabilities but not its
    /// kinds, or one whose manifest learned `play-media` in an update — so the screen appears
    /// without a re-install. Nothing is taken away and no other field is touched: a record keeps
    /// every word it held, `enabled` stays as the owner left it, and so does its stored address.
    pub fn learn_capabilities(
        &self,
        id: &str,
        capabilities: &[String],
        plays: &[String],
    ) -> Result<(), ApiError> {
        self.mutate(|list| {
            if let Some(p) = list.iter_mut().find(|p| p.id == id) {
                add_words(&mut p.capabilities, capabilities);
                add_words(&mut p.plays, plays);
            }
        })?;
        Ok(())
    }

    fn lucina(&self) -> Result<&Lucina, ApiError> {
        self.lucina.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                ERR_LUCINA_NOT_CONFIGURED,
                "SECRETARY_LUCINA_TOKEN_FILE is not set on the server",
            )
        })
    }

    /// A call, with this server's own token when the address is Lucina's and
    /// with nothing at all when it is somebody else's.
    fn call(
        &self,
        method: &Method,
        url: &str,
        lucina: bool,
    ) -> Result<reqwest::RequestBuilder, ApiError> {
        let mut req = self.http.request(method.clone(), url);
        if lucina {
            req = req.header(header::AUTHORIZATION, &self.lucina()?.auth);
        }
        Ok(req)
    }

    /// A plugin's own address on Lucina: `prefix` is where that plugin lives
    /// (`/api/secretary/plugins/{id}/api`), `rest` is pushed under it. A `rest` that would
    /// leave that prefix, or a prefix that does not survive parsing, is a 404 and nothing
    /// is fetched.
    fn lucina_inside(&self, prefix: &str, rest: &str) -> Result<reqwest::Url, ApiError> {
        upstream_url(&self.lucina()?.base, prefix, rest).ok_or_else(ApiError::not_found)
    }

    /// A `GET` of a plugin's page through Lucina.
    async fn lucina_get(
        &self,
        prefix: &str,
        rest: &str,
        accept: &str,
    ) -> Result<reqwest::Response, ApiError> {
        let url = self.lucina_inside(prefix, rest)?;
        self.call(&Method::GET, url.as_str(), true)?
            .header(header::ACCEPT, accept)
            .timeout(CALL_TIMEOUT)
            .send()
            .await
            .map_err(|e| unreachable(&e))
    }

    /// What Lucina has on its own machine. No answer is an empty catalog, not an
    /// error: the installed plugins are still there.
    async fn catalog(&self) -> Vec<Value> {
        if self.lucina.is_none() {
            return Vec::new();
        }
        let got = tokio::time::timeout(
            CATALOG_TIMEOUT,
            self.lucina_get("/api/secretary/plugins", "", "application/json"),
        )
        .await;
        let list = match got {
            Ok(Ok(resp)) if resp.status().is_success() => resp.json::<Value>().await.ok(),
            _ => None,
        };
        list.and_then(|v| v.get("plugins").and_then(Value::as_array).cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| {
                let id = p.get("id").and_then(Value::as_str)?;
                Some(json!({
                    "id": id,
                    "name": p.get("name").and_then(Value::as_str).unwrap_or(id),
                    "version": p.get("version").and_then(Value::as_str),
                    "description": p.get("description").and_then(Value::as_str),
                    "icon": p.get("icon").and_then(Value::as_str),
                    "capabilities": word_list(p.get("capabilities")),
                    "plays": word_list(p.get("plays")),
                    "sourceKind": "lucina",
                    "online": p.get("online").and_then(Value::as_bool).unwrap_or(false),
                }))
            })
            .collect()
    }
}

fn unreachable(e: &reqwest::Error) -> ApiError {
    tracing::debug!(
        timeout = e.is_timeout(),
        "plugins: the plugin is not answering"
    );
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        PLUGIN_UNAVAILABLE,
        "the plugin's service is not answering",
    )
}

// ------------------------------------------------------------------ guards

/// A plugin id is one safe path segment: `[a-z0-9][a-z0-9-]{0,63}`. It ends up in
/// URLs and inside a page we hand the browser, so it is never anything looser.
pub fn valid_plugin_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        _ => return false,
    }
    id.len() <= 64 && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn bad(field: &str, why: &str) -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "bad_request",
        format!("{field}: {why}"),
    )
}

fn too_large(field: &str, limit: usize) -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
        format!("{field} is over {limit} bytes"),
    )
}

/// A plugin that was installed without an API to relay.
fn no_api() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        ERR_PLUGIN_API_MISSING,
        "this plugin offers no API",
    )
}

/// The part after `…/ui` or `…/api`: plain segments, so a pane cannot walk out of
/// its own prefix. The rules of `notebooks::upstream_path`.
pub fn safe_rest(rest: &str) -> Option<String> {
    let r = rest.trim_matches('/');
    if r.is_empty() {
        return Some(String::new());
    }
    let ok = r.len() <= 512 && r.split('/').all(safe_segment);
    ok.then(|| r.to_owned())
}

/// One segment of a path we are about to put on the wire: letters, digits and
/// `-._~:@`, nothing else. No percent, because this is the *decoded* form and a `%` left
/// in it means somebody encoded twice and something else will decode once more; no
/// backslash, which some servers read as a separator; no dot segment, which every URL
/// parser resolves. A byte outside this set is a 404 and nothing is fetched.
fn safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~:@".contains(&b))
}

/// Whether `path` is `prefix` or lies below it, on a segment boundary (`/api` is not
/// `/apiary`). Both sides are compared without their slashes, so a stored prefix that
/// ends with one still matches.
fn path_under(path: &str, prefix: &str) -> bool {
    fn cut(p: &str) -> &str {
        p.trim_matches('/')
    }
    let (path, prefix) = (cut(path), cut(prefix));
    prefix.is_empty()
        || path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|r| r.starts_with('/'))
}

/// An upstream address: `base`, then `prefix` as its path, then `rest` pushed under it —
/// segment by segment with `path_segments_mut`, never by formatting a string, so a segment
/// cannot start a new authority, a query or a fragment.
///
/// The result is then checked on its final form: the origin is still `base`'s and the path
/// is still under `prefix`. Both are required, because a plugin record is read from a file
/// that can have been edited, and because a prefix that did not survive parsing would be a
/// different plugin's path. `None` is a 404 with nothing fetched.
fn upstream_url(base: &str, prefix: &str, rest: &str) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(base.trim()).ok()?;
    let origin = url.origin();
    let head: Vec<&str> = prefix.split('/').filter(|s| !s.is_empty()).collect();
    let tail: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    if !head.iter().all(|s| safe_segment(s)) || !tail.iter().all(|s| safe_segment(s)) {
        return None;
    }
    // A directory prefix keeps its trailing slash: a static server answers `/ui/` and `/ui`
    // as two different things, and the pane asked for the one it was given.
    let keep_slash = prefix.ends_with('/') && tail.is_empty();
    {
        let mut segs = url.path_segments_mut().ok()?;
        segs.clear().extend(head);
        segs.extend(tail);
    }
    if keep_slash && !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    (url.origin() == origin && path_under(url.path(), prefix)).then_some(url)
}

/// A sub-path a manifest names for its UI or its API: short and path-safe, else
/// the default. It is joined onto an address we then fetch, so `..` never gets in.
fn sub_path(raw: Option<&str>, default: &str, trailing_slash: bool) -> String {
    let clean = raw
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(default)
        .trim_matches('/');
    let safe = !clean.is_empty()
        && clean.len() <= 96
        && clean.split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        });
    if !safe {
        return default.to_owned();
    }
    let mut out = format!("/{clean}");
    if trailing_slash {
        out.push('/');
    }
    out
}

/// An address a plugin may live at: not this machine, not a private, link-local,
/// carrier-grade or reserved one. `links::private_ip` is the house list; the rest
/// is what `IpAddr::is_global` would say, and it is unstable here.
fn public_address(ip: IpAddr) -> bool {
    if private_ip(ip) {
        return false;
    }
    match ip {
        // 0.0.0.0/8, 224.0.0.0/4 and up are not routable either.
        IpAddr::V4(v4) => (1..=223).contains(&v4.octets()[0]),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => public_address(IpAddr::V4(v4)),
            // 2000::/3 is the only global block.
            None => (v6.segments()[0] & 0xe000) == 0x2000,
        },
    }
}

/// `https://` to a public host, or the error saying why not. A name is resolved
/// and every answer checked; the request that follows resolves again, which is as
/// close to pinning as a client without its own resolver gets.
async fn public_https(raw: &str, field: &str) -> Result<reqwest::Url, ApiError> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| bad(field, "not a valid URL"))?;
    if url.scheme() != "https" {
        return Err(bad(field, "must be an https:// address"));
    }
    let name = url
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    if name.is_empty() {
        return Err(bad(field, "has no host"));
    }
    if name == "localhost"
        || name.ends_with(".localhost")
        || name.ends_with(".local")
        || name.ends_with(".internal")
    {
        return Err(bad(
            field,
            "local and private addresses are not allowed here",
        ));
    }
    if let Ok(ip) = name.parse::<IpAddr>() {
        if !public_address(ip) {
            return Err(bad(
                field,
                "local and private addresses are not allowed here",
            ));
        }
        return Ok(url);
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<_> = tokio::net::lookup_host((name.as_str(), port))
        .await
        .map_err(|_| bad(field, "the host does not resolve"))?
        .collect();
    if addrs.is_empty() {
        return Err(bad(field, "the host does not resolve"));
    }
    if addrs.iter().any(|a| !public_address(a.ip())) {
        return Err(bad(
            field,
            "the host resolves to a local or private address",
        ));
    }
    Ok(url)
}

/// A response body, refused once it is longer than `limit`.
async fn capped(resp: reqwest::Response, limit: usize, what: &str) -> Result<Vec<u8>, ApiError> {
    if resp.content_length().is_some_and(|n| n > limit as u64) {
        return Err(too_large(what, limit));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| source_error(&e.to_string()))?;
    if bytes.len() > limit {
        return Err(too_large(what, limit));
    }
    Ok(bytes.to_vec())
}

fn source_error(why: &str) -> ApiError {
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "plugin_source",
        format!("the plugin could not be read: {why}"),
    )
}

/// A manifest as JSON, from Lucina (a path under its base) or from the internet
/// (an absolute, already guarded URL).
async fn get_json(
    url: &reqwest::Url,
    store: &PluginStore,
    lucina: bool,
) -> Result<Value, ApiError> {
    let resp = if lucina {
        store
            .call(&Method::GET, url.as_str(), true)?
            .header(header::ACCEPT, "application/json")
            .timeout(CALL_TIMEOUT)
            .send()
            .await
            .map_err(|e| unreachable(&e))?
    } else {
        store
            .call(&Method::GET, url.as_str(), false)?
            .timeout(EXTERNAL_TIMEOUT)
            .send()
            .await
            .map_err(|e| unreachable(&e))?
    };
    let status = resp.status();
    if !status.is_success() {
        return Err(source_error(&format!(
            "the manifest answered {}",
            status.as_u16()
        )));
    }
    let bytes = capped(resp, MAX_MANIFEST, "the manifest").await?;
    serde_json::from_slice(&bytes)
        .map_err(|e| source_error(&format!("the manifest is not JSON: {e}")))
}

// ------------------------------------------------------------------ the bridge

/// Where the relay path is spliced into [`BRIDGE_JS`].
const API_BASE_SLOT: &str = "__API_BASE__";

/// The fetch bridge of a plugin page. Sandboxed, it has no origin and
/// `connect-src 'none'`, so it can reach nothing itself: a relative `api/…` call
/// is handed to the app, which makes it with the session and gives the answer
/// back. Anything asked for by absolute URL is left to the real `fetch`, which
/// the policy stops anyway — the plugin gains nothing it could not already ask
/// for by name.
pub const BRIDGE_JS: &str = r#"<script>(function(){"use strict";
var API_BASE=__API_BASE__;
var native=typeof window.fetch==="function"?window.fetch.bind(window):null;
var pending={},seq=0;
function apiPath(u){
  if(u&&typeof u==="object"&&typeof u.url==="string"){u=u.url;}
  if(typeof u!=="string"){return null;}
  var s=u.trim();
  if(!s||/^[a-zA-Z][a-zA-Z0-9+.\-]*:/.test(s)||s.indexOf("//")===0){return null;}
  s=s.replace(/^\.?\//,"");
  if(s.indexOf("api/")!==0||s.indexOf("../")!==-1){return null;}
  return API_BASE+s.slice(4);
}
function bodyOf(init){return init&&typeof init.body==="string"?init.body:null;}
function typeOf(init){
  var h=init&&init.headers;
  if(!h){return "";}
  if(typeof h.get==="function"){return h.get("content-type")||"";}
  return String(h["Content-Type"]||h["content-type"]||"");
}
function settle(id,r){
  var p=pending[id];
  if(p){delete pending[id];p(r);}
}
window.__secretaryPluginReply=function(id,status,okFlag,bodyText,contentType){
  settle(String(id),{status:Number(status)||200,ok:okFlag!==false,text:bodyText==null?"":String(bodyText),type:contentType||""});
};
window.addEventListener("message",function(e){
  var d=e&&e.data;
  if(d&&d.__secretaryPluginResponse){
    settle(String(d.id),{status:Number(d.status)||200,ok:d.ok!==false,text:d.body==null?"":String(d.body),type:d.contentType||""});
  }
});
function toResponse(r){
  var st=r.status>=200&&r.status<600&&r.status!==204&&r.status!==205?r.status:200;
  var h=r.type?{"Content-Type":r.type}:undefined;
  try{return new Response(r.text,{status:st,headers:h});}
  catch(err){return new Response("",{status:st});}
}
function ask(target,init){
  var id="p"+(++seq);
  var msg={id:id,method:(init&&init.method)||"GET",path:target,body:bodyOf(init),contentType:typeOf(init)};
  return new Promise(function(resolve,reject){
    pending[id]=function(r){
      if(!r.ok){reject(new Error("plugin api "+r.status));return;}
      resolve(toResponse(r));
    };
    try{
      if(window.webkit&&window.webkit.messageHandlers&&window.webkit.messageHandlers.secretaryPlugin){
        window.webkit.messageHandlers.secretaryPlugin.postMessage(msg);
      }else if(window.parent&&window.parent!==window){
        var out={__secretaryPluginFetch:true};
        for(var k in msg){out[k]=msg[k];}
        window.parent.postMessage(out,"*");
      }else{
        delete pending[id];
        if(native){native(target,init).then(resolve,reject);}
        else{reject(new TypeError("this plugin page is not inside the app"));}
      }
    }catch(err){delete pending[id];reject(err);}
  });
}
window.fetch=function(input,init){
  var t=apiPath(input);
  if(t===null){return native?native(input,init):Promise.reject(new TypeError("fetch is not available"));}
  return ask(t,init);
};
})();</script>"#;

/// `BRIDGE_JS` for one plugin, spliced in right before `</head>`, or in front of
/// a document that has no head.
pub fn bridge(html: &str, api_base: &str) -> String {
    let quoted = serde_json::to_string(api_base).unwrap_or_else(|_| "\"/\"".into());
    let script = BRIDGE_JS.replace(API_BASE_SLOT, &quoted);
    // `to_ascii_lowercase` maps ASCII bytes one to one, so an index found in the
    // lowered copy is a boundary of the original string.
    match html.to_ascii_lowercase().find("</head>") {
        Some(i) => format!("{}{script}{}", &html[..i], &html[i..]),
        None => format!("{script}{html}"),
    }
}

/// A UI answer: the sandbox, the type and the body, built here — so whatever
/// headers the upstream sent, including its cookies, stay with it.
fn sandboxed(status: StatusCode, content_type: &str, body: Vec<u8>) -> Response {
    (
        status,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_str(content_type)
                    .unwrap_or_else(|_| HeaderValue::from_static("text/plain")),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(SANDBOX_CSP),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        body,
    )
        .into_response()
}

/// A page we hold inline, bridged and sandboxed.
fn inline_ui(plugin: &InstalledPlugin, html: &str) -> Response {
    sandboxed(
        StatusCode::OK,
        "text/html; charset=utf-8",
        bridge(html, &plugin.api_relay()).into_bytes(),
    )
}

// ------------------------------------------------------------------ install

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct InstallRequest {
    lucina_id: Option<String>,
    source_url: Option<String>,
    bundle: Option<Bundle>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bundle {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    html: String,
}

/// `id`, `name`, `version`, as a manifest or a bundle must give them.
fn manifest_fields(m: &Value) -> Result<(String, String, String), ApiError> {
    let one = |key: &str, max: usize| -> Result<String, ApiError> {
        let v = m
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| bad(key, "the manifest must give it"))?;
        text_field(key, v, max)
    };
    Ok((one("id", 64)?, one("name", 120)?, one("version", 40)?))
}

fn optional_text(m: &Value, key: &str, max: usize) -> Option<String> {
    m.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty() && v.chars().count() <= max && !v.chars().any(char::is_control))
        .map(str::to_owned)
}

/// One capability or play word: lower-case letters, digits and a dash, at most
/// [`MAX_WORD`] of them. Anything else — upper case, a space, an underscore, a
/// name too long, a non-string — is not a word and is dropped by [`word_list`].
fn is_word(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_WORD
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A manifest's `capabilities` or `plays`: an array, read to a bounded, deduped
/// list of words. A value that is not an array is no list at all; an element that
/// is not a word (wrong type, odd characters, too long) is dropped, and so is any
/// word past [`MAX_WORDS`]. Nothing here is ever rejected outright — a manifest
/// that overstates its capabilities simply stores fewer of them.
fn word_list(v: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = v.and_then(Value::as_array) {
        for item in arr {
            if out.len() >= MAX_WORDS {
                break;
            }
            if let Some(s) = item.as_str() {
                let s = s.trim();
                if is_word(s) && !out.iter().any(|w| w == s) {
                    out.push(s.to_owned());
                }
            }
        }
    }
    out
}

/// Add the words `learned` names that `held` does not, in the learned order, bounded by
/// [`MAX_WORDS`] like every list the store may hold. Words are only ever added: a record keeps
/// every word it already holds, so learning what a plugin's manifest says now cannot take a
/// capability away from a screen the owner is already using.
fn add_words(held: &mut Vec<String>, learned: &[String]) {
    for w in learned {
        if held.len() >= MAX_WORDS {
            break;
        }
        if !held.iter().any(|h| h == w) {
            held.push(w.clone());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn plugin(
    id: String,
    name: String,
    version: String,
    m: &Value,
    source_kind: &str,
    source_url: Option<String>,
    inline_html: Option<String>,
    api_base: Option<String>,
) -> InstalledPlugin {
    InstalledPlugin {
        description: optional_text(m, "description", 500).unwrap_or_default(),
        icon: optional_text(m, "icon", 512),
        capabilities: word_list(m.get("capabilities")),
        plays: word_list(m.get("plays")),
        ui_path: sub_path(m.get("ui").and_then(Value::as_str), "/ui/", true),
        api_prefix: sub_path(m.get("api").and_then(Value::as_str), "/api", false),
        id,
        name,
        version,
        source_kind: source_kind.to_owned(),
        source_url,
        inline_html,
        api_base,
        enabled: true,
        installed_at: now_rfc3339(),
    }
}

/// The local id an install asks for: `lucinaId`, or a `lucina://` `sourceUrl`.
fn lucina_id(req: &InstallRequest) -> Result<Option<String>, ApiError> {
    let given = req
        .lucina_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let as_url = req
        .source_url
        .as_deref()
        .map(str::trim)
        .and_then(|s| {
            s.strip_prefix("lucina://")
                .or_else(|| s.strip_prefix("LUCINA://"))
        })
        .map(|s| s.trim_start_matches('/').trim_end_matches('/'));
    match (given, as_url) {
        (Some(_), Some(_)) => Err(bad(
            "install",
            "lucinaId and a lucina:// sourceUrl name the same thing",
        )),
        (Some(id), None) | (None, Some(id)) => {
            if !valid_plugin_id(id) {
                return Err(bad("lucinaId", "letters, digits and dashes only"));
            }
            Ok(Some(id.to_owned()))
        }
        (None, None) => Ok(None),
    }
}

/// The install body, in its three shapes, → the plugin to store.
async fn build(store: &PluginStore, req: InstallRequest) -> Result<InstalledPlugin, ApiError> {
    let given = usize::from(req.lucina_id.is_some())
        + usize::from(req.source_url.is_some())
        + usize::from(req.bundle.is_some());
    if given != 1 {
        return Err(bad(
            "install",
            "give exactly one of lucinaId, sourceUrl or bundle",
        ));
    }

    // (a) a service on Lucina's machine.
    if let Some(id) = lucina_id(&req)? {
        let manifest =
            store.lucina_inside(&format!("/api/secretary/plugins/{id}"), "plugin.json")?;
        let m = get_json(&manifest, store, true).await?;
        let (mid, name, version) = manifest_fields(&m)?;
        if mid != id {
            tracing::warn!(id, manifest = %mid, "a plugin manifest names another id");
        }
        let source_url = Some(format!("lucina://{id}"));
        return Ok(plugin(
            id, name, version, &m, "lucina", source_url, None, None,
        ));
    }

    // (c) a self-contained bundle.
    if let Some(b) = req.bundle {
        let id = b.id.trim().to_owned();
        if !valid_plugin_id(&id) {
            return Err(bad("bundle.id", "letters, digits and dashes only"));
        }
        if b.html.len() > MAX_HTML {
            return Err(too_large("bundle.html", MAX_HTML));
        }
        let m = json!({ "description": b.description, "icon": b.icon });
        return Ok(plugin(
            id,
            text_field("bundle.name", &b.name, 120)?,
            text_field("bundle.version", &b.version, 40)?,
            &m,
            "bundle",
            None,
            Some(b.html),
            None,
        ));
    }

    // (b) a public HTTPS manifest.
    let url = public_https(req.source_url.as_deref().unwrap_or_default(), "sourceUrl").await?;
    let m = get_json(&url, store, false).await?;
    let (id, name, version) = manifest_fields(&m)?;
    if !valid_plugin_id(&id) {
        return Err(bad("id", "the manifest id is not a plugin id"));
    }
    // Its page: `uiUrl`, else `index.html` beside the manifest.
    let page = match m.get("uiUrl").and_then(Value::as_str).map(str::trim) {
        Some(v) if !v.is_empty() => url
            .join(v)
            .map_err(|_| bad("uiUrl", "not a URL the manifest can be read with"))?,
        _ => {
            let mut dir = url.clone();
            let stem = dir.path().rsplit_once('/').map_or("/", |(p, _)| p);
            dir.set_path(&format!("{stem}index.html"));
            dir
        }
    };
    if page.origin() != url.origin() {
        public_https(page.as_str(), "uiUrl").await?;
    }
    let fetched = store
        .call(&Method::GET, page.as_str(), false)?
        .timeout(EXTERNAL_TIMEOUT)
        .send()
        .await;
    // An API-only plugin has a manifest and calls and no page of its own.
    let inline_html = match fetched {
        Ok(r) if r.status().is_success() => Some(
            String::from_utf8(capped(r, MAX_HTML, "the plugin page").await?)
                .map_err(|_| source_error("the plugin page is not text"))?,
        ),
        Ok(r) => {
            tracing::debug!(
                status = r.status().as_u16(),
                "plugins: no page at the manifest"
            );
            None
        }
        Err(e) => {
            tracing::debug!(error = %e, "plugins: no page at the manifest");
            None
        }
    };
    let api_base = match m.get("apiBase").and_then(Value::as_str).map(str::trim) {
        Some(v) if !v.is_empty() => {
            let u = url
                .join(v)
                .map_err(|_| bad("apiBase", "not a URL the manifest can be read with"))?;
            public_https(u.as_str(), "apiBase").await?;
            Some(u.to_string())
        }
        _ => None,
    };
    Ok(plugin(
        id,
        name,
        version,
        &m,
        "manifest_url",
        Some(url.to_string()),
        inline_html,
        api_base,
    ))
}

// ------------------------------------------------------------------ handlers

/// The owner's own apps, and nobody else.
fn owner_gate(st: &AppState, ident: &Identity) -> Result<(), ApiError> {
    owner_only(ident)?;
    if st.devices.is_test(&ident.device_id) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            ERR_OWNER_ONLY,
            "only the owner's own apps manage plugins",
        ));
    }
    Ok(())
}

/// A `/v1/plugins` route naming a record that is not installed, or switched off. Not one of the
/// screens routes' codes: there an id that is no screen is [`ERR_NOT_A_SCREEN`], and a record that
/// went away between the two reads is the screen that did not answer.
const ERR_PLUGIN_NOT_FOUND: &str = "plugin_not_found";

fn plugin_missing(id: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        ERR_PLUGIN_NOT_FOUND,
        format!("no plugin is installed with the id {id}"),
    )
}

fn no_ui() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "plugin_ui_missing",
        "this plugin has no page",
    )
}

fn enabled(st: &AppState, id: &str) -> Result<InstalledPlugin, ApiError> {
    if !valid_plugin_id(id) {
        return Err(plugin_missing(id));
    }
    st.plugins
        .get(id)?
        .filter(|p| p.enabled)
        .ok_or_else(|| plugin_missing(id))
}

// ------------------------------------------------------------------ screens

/// A screen is a plugin whose capabilities name `play-media`. The listing filters on
/// this and the play route gates on it: one rule, so a listed screen is never refused
/// for not being a screen.
fn is_screen(capabilities: &[String]) -> bool {
    capabilities.iter().any(|c| c == CAP_PLAY_MEDIA)
}

/// A screen's entry in `GET /v1/screens`, or `None` if this plugin is not one: its record must
/// declare `play-media`. The two lists are the record's own ([`screen_words`]), which is exactly
/// what the play route reads; `online` is supplied by the caller (the catalogue's `online` for a
/// Lucina-hosted plugin, else `true`).
fn screen_json(p: &InstalledPlugin, online: bool) -> Option<Value> {
    let (caps, plays) = screen_words(p);
    is_screen(&caps).then(|| {
        json!({
            "id": p.id,
            "name": p.name,
            "icon": p.icon,
            "plays": plays,
            "online": online,
        })
    })
}

/// What an installed record can learn from the catalogue: for a Lucina-hosted plugin, the entry's
/// own bounded `capabilities` and `plays`. A record that knows it is a screen but not what it plays
/// learns its kinds, and a record from before the plugin could play anything learns the word that
/// makes it a screen — a field that is empty is not the point, a word the record lacks is.
/// `None` means there is nothing to learn and so nothing to write: the record already holds every
/// word the catalogue names, it is not a Lucina plugin, the catalogue names nothing, or a field has
/// no place left to put one — [`add_words`] stops at [`MAX_WORDS`], so for such a record every
/// lesson is one it cannot take. A record that would not change is never rewritten, and a listing
/// that can teach nothing leaves the store alone.
fn learn_from(p: &InstalledPlugin, catalog: Option<&Value>) -> Option<(Vec<String>, Vec<String>)> {
    if !p.via_lucina() {
        return None;
    }
    let e = catalog?;
    let caps = word_list(e.get("capabilities"));
    let plays = word_list(e.get("plays"));
    let adds = |held: &[String], learned: &[String]| {
        held.len() < MAX_WORDS && learned.iter().any(|w| !held.contains(w))
    };
    (adds(&p.capabilities, &caps) || adds(&p.plays, &plays)).then_some((caps, plays))
}

/// The words a plugin is a screen by and plays: what its own record holds. `GET /v1/screens`
/// advertises these and `POST /v1/screens/{id}/play` gates on them, read the same way from the
/// same stored record, so a listing cannot advertise a screen the gate refuses or a kind the gate
/// rejects. The catalogue's words join them only through [`PluginStore::learn_capabilities`],
/// which `screens_list` runs before it builds the list.
fn screen_words(p: &InstalledPlugin) -> (Vec<String>, Vec<String>) {
    (p.capabilities.clone(), p.plays.clone())
}

/// A stale record the listing teaches: the `(id, capabilities, plays)` the caller writes back once.
type ScreenWrite = (String, Vec<String>, Vec<String>);

/// `GET /v1/screens`, the pure part: which installed plugins are screens and what a stale
/// record should be taught. The first output is the screens list; the second is the
/// `(id, capabilities, plays)` the caller writes back once. One pass, one catalogue, no
/// request per screen.
fn screens_from(
    installed: &[InstalledPlugin],
    catalog: &[Value],
) -> (Vec<Value>, Vec<ScreenWrite>) {
    let by_id: BTreeMap<&str, &Value> = catalog
        .iter()
        .filter_map(|c| c.get("id").and_then(Value::as_str).map(|i| (i, c)))
        .collect();
    let mut screens = Vec::new();
    let mut writes = Vec::new();
    for p in installed {
        let entry = by_id.get(p.id.as_str()).copied();
        // A stale record is taught from the catalogue and listed once the store holds the
        // lesson, which is why `screens_list` writes before it answers.
        if let Some((caps, plays)) = learn_from(p, entry) {
            writes.push((p.id.clone(), caps, plays));
        }
        if !p.enabled {
            continue;
        }
        // A Lucina screen is online only when the catalogue says so; a plugin we hold
        // ourselves (a manifest source) is installed and enabled, so it is there.
        let online = if p.via_lucina() {
            entry
                .and_then(|e| e.get("online").and_then(Value::as_bool))
                .unwrap_or(false)
        } else {
            true
        };
        if let Some(s) = screen_json(p, online) {
            screens.push(s);
        }
    }
    (screens, writes)
}

/// The one log line a play request gets: the screen's id, the kind, the status.
/// Never the `item` id and never the body — this function has no way to see either.
///
/// The name is a plugin id or `-`: a path segment arrives percent-decoded and a message
/// written by `fmt` is written out as it stands, so anything looser here could add an
/// entry to the log, put terminal escapes in it, or make a line of any length.
fn play_log(id: &str, kind: &str, status: StatusCode) -> String {
    let screen = if valid_plugin_id(id) { id } else { "-" };
    format!(
        "screens: play screen={screen} kind={kind} status={}",
        status.as_u16()
    )
}

/// A play request refused here: the contract's flat answer, and the one log line that
/// goes with it. `screen` is a stored plugin's own id, or `-` for a request that never
/// named one.
fn refuse_play(
    screen: &str,
    kind: &str,
    status: StatusCode,
    error: &str,
    message: &str,
) -> Response {
    let resp = screen_answer(status, error, message);
    tracing::info!("{}", play_log(screen, kind, status));
    resp
}

/// How much of a reason is written down. What stands at a stored address may answer megabytes; a log
/// entry is not where they go.
const MAX_REASON: usize = 200;

/// One reason, on one line: cut to [`MAX_REASON`] characters, and every control character turned
/// into a space — above all the line break, which would let an answer write an entry of the
/// gateway's own log. Only a code, a message or an answer's bytes reach here, and no header value.
fn short_reason(raw: &str) -> String {
    let cut: String = raw.chars().take(MAX_REASON).collect();
    let flat: String = cut
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if raw.chars().count() > MAX_REASON {
        format!("{flat}…")
    } else {
        flat
    }
}

/// Which failure a `502 screen_unreachable` was, from the code the relay answered with: the stored
/// address cannot carry the fixed `play` path, the record went away between the two reads, or the
/// address is one this server will not call.
fn failure_site(code: &str) -> &'static str {
    match code {
        "not_found" => "path",
        ERR_PLUGIN_NOT_FOUND => "record",
        ERR_BAD_REQUEST => "guard",
        _ => "relay",
    }
}

/// The reason behind one of this route's `502 screen_unreachable`s, on the level the deployed server
/// emits. The app gets [`SCREEN_QUIET`] and nothing else, so this line is the only place the cause is
/// said: `cli.rs` defaults its filter to `secretary_server=info`, which `debug` never reaches. One
/// line, the screen's own id, and nothing caller-made.
fn log_unreachable(screen: &str, site: &str, why: &str) {
    let name = if valid_plugin_id(screen) { screen } else { "-" };
    tracing::warn!(
        "screens: play screen={} site={} reason={}",
        name,
        site,
        short_reason(why)
    );
}

/// A `POST /v1/screens/{id}/play` body, validated against the contract's table. The
/// fields are what the table allows and nothing else (`deny_unknown_fields`); the
/// closed sets and the bounds are checked here, and only the fields the owner
/// actually sent come back out, so a plugin is handed exactly the contract's keys.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PlayRequest {
    kind: String,
    item: String,
    scope: String,
    #[serde(default)]
    album: Option<String>,
    #[serde(default)]
    position_ms: Option<i64>,
}

/// Validate a play body → the canonical JSON to relay, or the reason it was refused.
/// Types and the two closed sets come from serde and the checks below; a wrong type,
/// an unknown field, a too-long name or a negative/fractional position is a refusal,
/// not a relay.
fn parse_play(body: &[u8]) -> Result<Value, String> {
    let req: PlayRequest =
        serde_json::from_slice(body).map_err(|_| "the body is not the play table".to_owned())?;
    if req.kind != "video" && req.kind != "photo" {
        return Err("kind must be video or photo".into());
    }
    if req.scope != "films" && req.scope != "gallery" {
        return Err("scope must be films or gallery".into());
    }
    let item = bounded_text("item", &req.item, MAX_PLAY_FIELD)?;
    let mut out = serde_json::Map::new();
    out.insert("kind".into(), json!(req.kind));
    out.insert("item".into(), json!(item));
    out.insert("scope".into(), json!(req.scope));
    // `album` and `positionMs` are absent unless sent; an empty album is the same as
    // none, so it is dropped rather than relayed.
    if let Some(album) = &req.album {
        if !album.trim().is_empty() {
            out.insert(
                "album".into(),
                json!(bounded_text("album", album, MAX_PLAY_FIELD)?),
            );
        }
    }
    if let Some(pos) = req.position_ms {
        if !(0..=MAX_POSITION_MS).contains(&pos) {
            return Err("positionMs is out of range".into());
        }
        out.insert("positionMs".into(), json!(pos));
    }
    Ok(Value::Object(out))
}

/// A play field as text: not empty, within `max` characters, and no control
/// characters — the same shape `text_field` holds, phrased for the refusal.
fn bounded_text(field: &str, v: &str, max: usize) -> Result<String, String> {
    let t = v.trim();
    if t.is_empty() || t.chars().count() > max {
        return Err(format!("{field}: 1-{max} characters"));
    }
    if t.chars().any(char::is_control) {
        return Err(format!("{field}: no control characters"));
    }
    Ok(t.to_owned())
}

/// A play refusal, in the same shape a screen answers a bad request: `{ok:false,
/// error, message}`, so the apps parse a refusal and the plugin's own error alike.
fn screen_answer(status: StatusCode, error: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"ok": false, "error": error, "message": message})),
    )
        .into_response()
}

/// A failure of the store, the record or the relay behind these two routes, and the owner gate in
/// front of them, answered in the one shape every refusal of them has: the status and words it came
/// with, and its code as the flat `error` string. `error.rs`'s nested `{"error":{"code":…}}` is what
/// the gateway's other routes answer with; on these two the apps parse one shape and only one, so a
/// relay that refuses, and a device that is not the owner's, are both readable by a client written
/// to the contract.
fn screens_refusal(e: &ApiError) -> Response {
    screen_answer(e.status, &e.code, &e.message)
}

/// `GET /v1/screens`: the installed, enabled plugins that declare `play-media`. A Lucina-hosted
/// record the catalogue can teach — one that predates TC-C048, one that knows its capabilities but
/// not its kinds, or one whose plugin gained `play-media` in an update — learns those words here,
/// from the same catalogue this call already fetches, and is written back once — before the list is
/// built, because the list advertises the records and the play route reads them too.
async fn screens_list(
    State(st): State<AppState>,
    Extension(ident): Extension<Identity>,
) -> Result<Response, ApiError> {
    if let Err(e) = owner_gate(&st, &ident) {
        return Ok(screens_refusal(&e));
    }
    let installed = match st.plugins.list() {
        Ok(installed) => installed,
        Err(e) => return Ok(screens_refusal(&e)),
    };
    let catalog = st.plugins.catalog().await;
    for (id, caps, plays) in screens_from(&installed, &catalog).1 {
        // A record that already holds every word the catalogue names needs no rewrite, and one that
        // has gained words is not rewritten again on the next listing. A store that cannot be
        // written is not the listing's failure: this is logged once and the next listing tries
        // again.
        if let Err(e) = st.plugins.learn_capabilities(&id, &caps, &plays) {
            tracing::error!(
                screen = %id,
                error = %e.message,
                "a screen's capabilities could not be written back"
            );
        }
    }
    // Read again, and list from what the store holds rather than from what the catalogue could
    // teach: a record this call failed to write is not advertised as a screen, because the play
    // route would refuse it. The answer stays a list of screens either way.
    let installed = match st.plugins.list() {
        Ok(installed) => installed,
        Err(e) => return Ok(screens_refusal(&e)),
    };
    let (screens, _) = screens_from(&installed, &catalog);
    Ok(Json(json!({"ok": true, "screens": screens})).into_response())
}

/// A failure of the play relay that was never a request to the screen, judged by the code
/// [`api`] returns it with. `api()` answers these three before it sends anything, and every other
/// failure of the machinery keeps its own story (400 `plugin_api_missing`, 503
/// `lucina_not_configured`, 500 `internal`):
///
/// - 404 `not_found` — a stored address cannot carry the fixed `play` path: a `lucina` base that is
///   no URL, a `manifest_url` apiBase whose path needs a percent-escape, an odd `apiPrefix`;
/// - 404 `plugin_not_found` — the record went away, or was switched off, between the two reads;
/// - 400 `bad_request` — a stored apiBase the [`public_https`] guard turns down.
///
/// None of them may leave this route as a code the contract gives to the screen — `not_found`
/// among them, which an app reads as "that item is not here" and would report for every item,
/// forever, about a TV that was never asked. They are the contract's screen that does not answer.
/// What arrives as an `Ok` is not exempt from that rule: an `Ok` means only that something at the
/// address answered, and [`is_screens_answer`] holds the answer to the same test.
fn never_reached_the_screen(e: &ApiError) -> bool {
    matches!(
        e.code.as_str(),
        "not_found" | ERR_PLUGIN_NOT_FOUND | ERR_BAD_REQUEST
    )
}

/// The refusals a screen may answer `POST /api/play` with, each with the status the contract pairs it
/// with (`PLAY-ON-TV-CONTRACT.md:39-42`).
const SCREEN_REFUSALS: &[(u16, &str)] = &[
    (400, ERR_BAD_REQUEST),
    (404, "not_found"),
    (409, "busy"),
    (415, ERR_UNSUPPORTED),
];
/// The two states a screen's `200` may name (`PLAY-ON-TV-CONTRACT.md:37`).
const SCREEN_STATES: &[&str] = &["playing", "opening"];

/// Is this one of the contract's answers? Status and body have to agree on a row together: `200` with
/// `ok: true` and a state the contract names, or one of [`SCREEN_REFUSALS`] with `ok: false` and that
/// row's own code. Everything else is somebody else standing at the stored address — Lucina's own
/// `503 plugin_unavailable` and `404 plugin_not_found`, which `lucina-server` answers for a plugin
/// that is down or gone; a redirect; a page; no body; a `200` that never says its state. None of them
/// is a code an app written to the contract was promised, so none of them leaves this route as one.
/// The body arrives buffered, and no longer than [`MAX_PLAY_BODY`].
fn is_screens_answer(status: StatusCode, body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let Some(fields) = value.as_object() else {
        return false;
    };
    let ok = fields.get("ok").and_then(Value::as_bool);
    if status == StatusCode::OK {
        return ok == Some(true)
            && fields
                .get("state")
                .and_then(Value::as_str)
                .is_some_and(|s| SCREEN_STATES.contains(&s));
    }
    let code = fields.get("error").and_then(Value::as_str);
    ok == Some(false)
        && SCREEN_REFUSALS
            .iter()
            .any(|(s, c)| *s == status.as_u16() && code == Some(*c))
}

/// `POST /v1/screens/{id}/play`: validate the body against the table, refuse here
/// anything that is not a screen or not a kind it plays, and otherwise relay it to
/// the plugin's `play` API path through the `/v1/plugins/{id}/api/…` relay, so every
/// guard of that relay applies. One of the contract's five answers passes through with its status and
/// its words; anything else that answers at that address, and every failure of getting there, is the
/// contract's `502 screen_unreachable` with its sentence ([`is_screens_answer`],
/// [`never_reached_the_screen`]), whose reason goes to the log ([`log_unreachable`]).
async fn screen_play(
    State(st): State<AppState>,
    Extension(ident): Extension<Identity>,
    PathExtract(id): PathExtract<String>,
    body: Body,
) -> Result<Response, ApiError> {
    if let Err(e) = owner_gate(&st, &ident) {
        return Ok(screens_refusal(&e));
    }
    // The segment arrives here percent-decoded, so it is held to the shape a plugin id
    // has before anything else is done: read, looked up, or written to the log. An odd
    // one is no screen's id and is named `screen=-`.
    if !valid_plugin_id(&id) {
        return Ok(refuse_play(
            "-",
            "-",
            StatusCode::NOT_FOUND,
            ERR_NOT_A_SCREEN,
            NOT_A_SCREEN,
        ));
    }
    let bytes = match axum::body::to_bytes(body, MAX_PLAY_BODY).await {
        Ok(b) => b,
        Err(_) => {
            return Ok(refuse_play(
                &id,
                "-",
                StatusCode::BAD_REQUEST,
                ERR_BAD_REQUEST,
                "the play request is too large",
            ))
        }
    };
    let canonical = match parse_play(&bytes) {
        Ok(v) => v,
        Err(why) => {
            return Ok(refuse_play(
                &id,
                "-",
                StatusCode::BAD_REQUEST,
                ERR_BAD_REQUEST,
                &why,
            ))
        }
    };
    let kind = canonical["kind"].as_str().unwrap_or_default().to_owned();

    // Is this id a screen, and does it play this kind? Both are refused here, before anything is
    // relayed, on the words of the stored record — the same ones `GET /v1/screens` advertised,
    // because it lists that record and nothing else. The id in the log line is the record's own.
    let stored = match st.plugins.get(&id) {
        Ok(stored) => stored,
        Err(e) => return Ok(screens_refusal(&e)),
    };
    let record = stored.as_ref().filter(|p| p.enabled);
    let screen = record.map_or("-", |p| p.id.as_str());
    let Some(plugin) = record else {
        return Ok(refuse_play(
            screen,
            &kind,
            StatusCode::NOT_FOUND,
            ERR_NOT_A_SCREEN,
            NOT_A_SCREEN,
        ));
    };
    let (capabilities, plays) = screen_words(plugin);
    if !is_screen(&capabilities) {
        return Ok(refuse_play(
            screen,
            &kind,
            StatusCode::NOT_FOUND,
            ERR_NOT_A_SCREEN,
            NOT_A_SCREEN,
        ));
    }
    if !plays.iter().any(|k| k == &kind) {
        return Ok(refuse_play(
            screen,
            &kind,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ERR_UNSUPPORTED,
            "this screen does not play that kind",
        ));
    }

    // Relay: the plugin's `play` path, with only its own content type and accept and
    // none of the caller's headers. The plugin's status, body and type come back as is.
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
    let relayed = api(
        st,
        ident,
        Method::POST,
        Uri::from_static("/"),
        headers,
        plugin.id.clone(),
        "play".to_owned(),
        Body::from(canonical.to_string()),
    )
    .await;
    let resp = match relayed {
        // An `Ok` off the relay means only that something at the stored address answered. What this
        // route passes on is an answer a *screen* can give — one row of the contract, status and body
        // together — and anything else is the contract's screen that did not answer.
        Ok(r) => {
            let (parts, body) = r.into_parts();
            match axum::body::to_bytes(body, MAX_PLAY_BODY).await {
                Ok(bytes) if is_screens_answer(parts.status, &bytes) => {
                    Response::from_parts(parts, Body::from(bytes))
                }
                Ok(bytes) => {
                    log_unreachable(
                        screen,
                        "answer",
                        &format!(
                            "status {} body {}",
                            parts.status.as_u16(),
                            String::from_utf8_lossy(&bytes)
                        ),
                    );
                    screen_answer(
                        StatusCode::BAD_GATEWAY,
                        ERR_SCREEN_UNREACHABLE,
                        SCREEN_QUIET,
                    )
                }
                Err(_) => {
                    log_unreachable(
                        screen,
                        "big",
                        &format!(
                            "status {} body past {MAX_PLAY_BODY} bytes",
                            parts.status.as_u16()
                        ),
                    );
                    screen_answer(
                        StatusCode::BAD_GATEWAY,
                        ERR_SCREEN_UNREACHABLE,
                        SCREEN_QUIET,
                    )
                }
            }
        }
        // Only a screen that does not answer is the contract's unreachable screen, and
        // it says the contract's sentence, never a reason from inside the gateway.
        Err(e) if e.code == PLUGIN_UNAVAILABLE => screen_answer(
            StatusCode::BAD_GATEWAY,
            ERR_SCREEN_UNREACHABLE,
            SCREEN_QUIET,
        ),
        // A failure of the gateway, not an answer of the screen: the same story for the app — this
        // screen did not answer — and the reason goes to the log, where the owner reads it. Never the
        // code the relay used, which is one of the screen's own.
        Err(e) if never_reached_the_screen(&e) => {
            log_unreachable(
                screen,
                failure_site(&e.code),
                &format!("{} {}", e.code, e.message),
            );
            screen_answer(
                StatusCode::BAD_GATEWAY,
                ERR_SCREEN_UNREACHABLE,
                SCREEN_QUIET,
            )
        }
        // Any other refusal was an answer of `/v1/plugins/{id}/api…` before this route existed
        // and stays one — its status, its code, its message — but told in this route's shape, so
        // the apps read one body here and not two.
        Err(e) => {
            tracing::info!("{}", play_log(screen, &kind, e.status));
            return Ok(screens_refusal(&e));
        }
    };
    tracing::info!("{}", play_log(screen, &kind, resp.status()));
    Ok(resp)
}

/// `GET /v1/plugins`: what is installed, and what Lucina offers next door.
async fn list(
    State(st): State<AppState>,
    Extension(ident): Extension<Identity>,
) -> Result<Json<Value>, ApiError> {
    owner_gate(&st, &ident)?;
    let installed = st.plugins.list()?;
    let ids = installed
        .iter()
        .map(|p| p.id.clone())
        .collect::<BTreeSet<_>>();
    let plugins: Vec<Value> = installed.iter().map(InstalledPlugin::summary).collect();
    let catalog: Vec<Value> = st
        .plugins
        .catalog()
        .await
        .into_iter()
        .map(|mut c| {
            if let Some(id) = c.get("id").and_then(Value::as_str) {
                c["installed"] = json!(ids.contains(id));
            }
            c
        })
        .collect();
    Ok(Json(
        json!({"ok": true, "plugins": plugins, "catalog": catalog}),
    ))
}

async fn install(
    State(st): State<AppState>,
    Extension(ident): Extension<Identity>,
    JsonBody(req): JsonBody<InstallRequest>,
) -> Result<Json<Value>, ApiError> {
    owner_gate(&st, &ident)?;
    let plugin = st.plugins.put(build(&st.plugins, req).await?)?;
    Ok(Json(json!({"ok": true, "plugin": plugin.summary()})))
}

async fn uninstall(
    State(st): State<AppState>,
    Extension(ident): Extension<Identity>,
    PathExtract(id): PathExtract<String>,
) -> Result<Json<Value>, ApiError> {
    owner_gate(&st, &ident)?;
    if !st.plugins.remove(&id)? {
        return Err(plugin_missing(&id));
    }
    Ok(Json(json!({"ok": true, "removed": true})))
}

/// `GET /v1/plugins/{id}/ui[/{*rest}]`: the pane, sandboxed.
async fn ui(st: AppState, ident: Identity, id: String, rest: String) -> Result<Response, ApiError> {
    owner_gate(&st, &ident)?;
    let plugin = enabled(&st, &id)?;
    let rest = safe_rest(&rest).ok_or_else(ApiError::not_found)?;
    if !plugin.via_lucina() {
        if !rest.is_empty() {
            // A bundle is one file and carries its own CSS and JS; the page of a
            // manifest plugin was fetched for the same reason.
            return Err(ApiError::not_found());
        }
        return match &plugin.inline_html {
            Some(html) => Ok(inline_ui(&plugin, html)),
            None => Err(no_ui()),
        };
    }
    let prefix = format!("/api/secretary/plugins/{}{}", plugin.id, plugin.ui_path);
    let resp = st
        .plugins
        .lucina_get(&prefix, &rest, "text/html,*/*")
        .await?;
    let status = resp.status();
    let ctype = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let body = capped(resp, 4 * MAX_HTML, "the plugin page").await?;
    if !status.is_success() {
        // The plugin's own error, behind the sandbox and typed as text so the
        // pane cannot run whatever it happens to be.
        return Ok(sandboxed(
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            "text/plain; charset=utf-8",
            body,
        ));
    }
    if ctype.starts_with("text/html") {
        let html = String::from_utf8_lossy(&body).into_owned();
        return Ok(inline_ui(&plugin, &html));
    }
    Ok(sandboxed(
        StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK),
        &ctype,
        body,
    ))
}

async fn ui_root(
    State(st): State<AppState>,
    Extension(ident): Extension<Identity>,
    PathExtract(id): PathExtract<String>,
) -> Result<Response, ApiError> {
    ui(st, ident, id, String::new()).await
}

async fn ui_rest(
    State(st): State<AppState>,
    Extension(ident): Extension<Identity>,
    PathExtract((id, rest)): PathExtract<(String, String)>,
) -> Result<Response, ApiError> {
    ui(st, ident, id, rest).await
}

/// `ANY /v1/plugins/{id}/api[/{*rest}]`: the plugin's own call, made by the
/// gateway with the plugin's credentials and none of the caller's.
#[allow(clippy::too_many_arguments)]
async fn api(
    st: AppState,
    ident: Identity,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    id: String,
    rest: String,
    body: Body,
) -> Result<Response, ApiError> {
    owner_gate(&st, &ident)?;
    let plugin = enabled(&st, &id)?;
    let rest = safe_rest(&rest).ok_or_else(ApiError::not_found)?;
    let sends_body = !matches!(method, Method::GET | Method::HEAD);
    let bytes = if sends_body {
        axum::body::to_bytes(body, MAX_BODY)
            .await
            .map_err(|_| too_large("the request body", MAX_BODY))?
    } else {
        axum::body::Bytes::new()
    };
    let url = if plugin.via_lucina() {
        let prefix = format!("/api/secretary/plugins/{}{}", plugin.id, plugin.api_prefix);
        st.plugins.lucina_inside(&prefix, &rest)?
    } else if plugin.source_kind == "manifest_url" {
        let base = plugin.api_base.as_deref().ok_or_else(no_api)?;
        let parsed = reqwest::Url::parse(base)
            .map_err(|_| ApiError::internal("the plugin's apiBase is unreadable"))?;
        // The rest is pushed onto apiBase's own path, never joined to it: `join`
        // reads a leading slash as root-relative and leaves the prefix behind.
        let joined = upstream_url(base, parsed.path(), &rest).ok_or_else(ApiError::not_found)?;
        // Guarded at install; guarded again, because the file on disk can be
        // edited and because DNS is not what it was twenty minutes ago.
        public_https(joined.as_str(), "apiBase").await?;
        joined
    } else {
        return Err(no_api());
    };
    // The query follows only once the path is settled, and never a fragment: that
    // would end the path where it sits rather than travel with it.
    let mut url = url.to_string();
    if let Some(q) = uri.query().filter(|q| !q.is_empty()) {
        if q.contains('#') {
            return Err(ApiError::not_found());
        }
        url.push('?');
        url.push_str(q);
    }

    let mut req = st
        .plugins
        .call(&method, &url, plugin.via_lucina())?
        .timeout(CALL_TIMEOUT);
    if let Some(v) = headers.get(header::CONTENT_TYPE) {
        req = req.header(header::CONTENT_TYPE, v);
    }
    if let Some(v) = headers.get(header::ACCEPT) {
        req = req.header(header::ACCEPT, v);
    }
    if sends_body {
        req = req.body(bytes);
    }
    let up = req.send().await.map_err(|e| unreachable(&e))?;
    let status = StatusCode::from_u16(up.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let ctype = up
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_owned();
    let body = up.bytes().await.map_err(|e| unreachable(&e))?;
    // Its status, its body, its type. No other header: a plugin answer carries no
    // cookie and says nothing about the session or this server.
    let mut resp = (status, Body::from(body.to_vec())).into_response();
    if let Ok(v) = HeaderValue::from_str(&ctype) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

async fn api_root(
    State(st): State<AppState>,
    Extension(ident): Extension<Identity>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    PathExtract(id): PathExtract<String>,
    body: Body,
) -> Result<Response, ApiError> {
    api(st, ident, method, uri, headers, id, String::new(), body).await
}

async fn api_rest(
    State(st): State<AppState>,
    Extension(ident): Extension<Identity>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    PathExtract((id, rest)): PathExtract<(String, String)>,
    body: Body,
) -> Result<Response, ApiError> {
    api(st, ident, method, uri, headers, id, rest, body).await
}

/// An answer made inert: [API_CSP] over any policy it came with, and `nosniff` so the
/// browser keeps the content type it was given. Set on the way out, so it holds for a
/// refusal of ours and a plugin's own error as much as for its body.
fn make_answer_inert(resp: &mut Response) {
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(API_CSP),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
}

/// The relay's answer, whatever it carries: the plugin's bytes cannot be read as a
/// page of this app.
async fn inert_relay_answer(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    make_answer_inert(&mut resp);
    resp
}

/// Device-authenticated (`auth::require_device`: token or session, CSRF on
/// writes, rate limit) plugin routes, owner-only besides.
pub fn routes() -> Router<AppState> {
    let api = Router::new()
        .route("/v1/plugins/{id}/api", any(api_root))
        .route("/v1/plugins/{id}/api/", any(api_root))
        .route("/v1/plugins/{id}/api/{*rest}", any(api_rest))
        // A play request is relayed through the same code, so its answer is the
        // plugin's bytes and carries the same inert treatment.
        .route(
            "/v1/screens/{id}/play",
            post(screen_play).layer(DefaultBodyLimit::max(MAX_PLAY_BODY)),
        )
        // Every answer this relay gives, including a refusal of our own: a plugin's
        // bytes must not be a document on the gateway's origin.
        .route_layer(from_fn(inert_relay_answer));

    Router::new()
        .route("/v1/plugins", get(list))
        .route(
            "/v1/plugins/install",
            post(install).layer(DefaultBodyLimit::max(MAX_HTML + 64 * 1024)),
        )
        .route("/v1/plugins/{id}", delete(uninstall))
        .route("/v1/plugins/{id}/ui", get(ui_root))
        .route("/v1/plugins/{id}/ui/", get(ui_root))
        .route("/v1/plugins/{id}/ui/{*rest}", get(ui_rest))
        .route("/v1/screens", get(screens_list))
        .merge(api)
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn store(dir: &Path, token: Option<&str>) -> PluginStore {
        PluginStore::new(dir, "http://127.0.0.1:1", token)
    }

    fn installed(id: &str, kind: &str, html: Option<&str>) -> InstalledPlugin {
        plugin(
            id.into(),
            "Demo".into(),
            "1".into(),
            &json!({}),
            kind,
            None,
            html.map(str::to_owned),
            None,
        )
    }

    #[test]
    fn ids_are_one_safe_segment() {
        for id in ["a", "9x", "lucina-trading", &"a".repeat(64)] {
            assert!(valid_plugin_id(id), "{id}");
        }
        for id in [
            "",
            "-a",
            "A",
            "a_b",
            "a.b",
            "a/b",
            "../bad",
            "a b",
            "%2e",
            &"a".repeat(65),
        ] {
            assert!(!valid_plugin_id(id), "{id}");
        }
    }

    #[test]
    fn a_plugin_path_stays_inside_the_plugin() {
        assert_eq!(safe_rest("").as_deref(), Some(""));
        assert_eq!(safe_rest("/").as_deref(), Some(""));
        assert_eq!(safe_rest("chunk/1.js").as_deref(), Some("chunk/1.js"));
        assert_eq!(safe_rest("a/b/").as_deref(), Some("a/b"));
        for rest in ["../etc", "a/./b", "a//b", "a b", "a$b", &"a".repeat(600)] {
            assert_eq!(safe_rest(rest), None, "{rest}");
        }
    }

    #[test]
    fn manifest_sub_paths_default_and_are_safe() {
        assert_eq!(sub_path(None, "/ui/", true), "/ui/");
        assert_eq!(sub_path(Some("ui"), "/ui/", true), "/ui/");
        assert_eq!(sub_path(Some("/app/"), "/ui/", true), "/app/");
        assert_eq!(sub_path(Some("/api/v2/"), "/api", false), "/api/v2");
        assert_eq!(sub_path(Some(""), "/ui/", true), "/ui/");
        assert_eq!(sub_path(Some("../x"), "/api", false), "/api");
        assert_eq!(sub_path(Some("a b"), "/api", false), "/api");
    }

    #[test]
    fn only_public_addresses_are_sources() {
        for ip in [
            "127.0.0.1",
            "10.0.0.9",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!public_address(ip.parse().unwrap()), "{ip} is not a source");
        }
        for ip in [
            "93.184.216.34",
            "8.8.8.8",
            "1.1.1.1",
            "2001:4860:4860::8888",
            "2606:4700::1",
        ] {
            assert!(public_address(ip.parse().unwrap()), "{ip} is");
        }
    }

    #[tokio::test]
    async fn https_to_a_public_host_or_nothing() {
        for url in [
            "http://example.com/plugin.json",
            "https://127.0.0.1/plugin.json",
            "https://[::1]/x",
            "https://192.168.0.7/x",
            "https://169.254.169.254/latest/meta-data",
            "https://localhost/x",
            "https://thing.internal/x",
            "https://not-here.invalid/x",
            "ftp://example.com/x",
            "example.com/x",
            "https:///x",
        ] {
            let e = public_https(url, "sourceUrl").await;
            assert!(e.is_err(), "{url} must be refused");
            assert_eq!(e.unwrap_err().status, StatusCode::BAD_REQUEST, "{url}");
        }
        assert!(public_https("https://8.8.8.8/plugin.json", "sourceUrl")
            .await
            .is_ok());
    }

    #[test]
    fn the_bridge_lands_before_the_body() {
        let html = "<!doctype html><html><head><title>T</title></head><body>b</body></html>";
        let out = bridge(html, "/v1/plugins/x/api/");
        assert!(out.find("<script>").unwrap() < out.find("</head>").unwrap());
        assert!(out.contains("var API_BASE=\"/v1/plugins/x/api/\";"));
        assert!(out.ends_with("<body>b</body></html>"));
        assert!(bridge("<p>hi</p>", "/a").starts_with("<script>"));
        assert!(
            bridge("<HEAD></HEAD><p>x</p>", "/a")
                .find("</HEAD>")
                .unwrap()
                > 200
        );
        // The path is JSON-quoted, so nothing in it can end the JS string.
        assert!(bridge("<head></head>", "/v1/plugins/a\"x/api/").contains("\\\"x"));
    }

    #[test]
    fn the_manifest_must_name_the_basics() {
        for m in [
            json!({}),
            json!({"name": "n", "version": "1"}),
            json!({"id": "i", "version": "1"}),
            json!({"id": "i", "name": 1, "version": "1"}),
            json!({"id": "i", "name": "  ", "version": "1"}),
        ] {
            assert!(manifest_fields(&m).is_err(), "{m}");
        }
        let m = json!({"id":"p1","name":"P","version":"1.0","description":"d","icon":"x.png"});
        let (id, name, version) = manifest_fields(&m).unwrap();
        assert_eq!(
            (id.as_str(), name.as_str(), version.as_str()),
            ("p1", "P", "1.0")
        );
        let p = plugin(id, name, version, &m, "manifest_url", None, None, None);
        assert_eq!(p.description, "d");
        assert_eq!(p.icon.as_deref(), Some("x.png"));
        assert_eq!(
            (p.ui_path.as_str(), p.api_prefix.as_str()),
            ("/ui/", "/api")
        );
        assert_eq!(p.api_relay(), "/v1/plugins/p1/api/");
        assert_eq!(p.summary()["hasInlineUi"], json!(false));
        assert!(!p.via_lucina());
    }

    #[test]
    fn install_wants_exactly_one_source() {
        let none = InstallRequest {
            lucina_id: None,
            source_url: None,
            bundle: None,
        };
        assert_eq!(lucina_id(&none).unwrap(), None);
        let both = InstallRequest {
            lucina_id: Some("a".into()),
            source_url: Some("lucina://b".into()),
            bundle: None,
        };
        assert!(lucina_id(&both).is_err());
        for (src, want) in [
            ("lucina://lucina-trading", Some("lucina-trading")),
            ("lucina://lucina-trading/", Some("lucina-trading")),
            ("https://x.example/plugin.json", None),
        ] {
            let req = InstallRequest {
                lucina_id: None,
                source_url: Some(src.into()),
                bundle: None,
            };
            assert_eq!(lucina_id(&req).unwrap().as_deref(), want, "{src}");
        }
        for src in ["lucina://../etc", "lucina://a b", "lucina://A"] {
            let req = InstallRequest {
                lucina_id: None,
                source_url: Some(src.into()),
                bundle: None,
            };
            assert!(lucina_id(&req).is_err(), "{src}");
        }
    }

    #[tokio::test]
    async fn the_store_is_one_file_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), Some("t"));
        assert!(store.list().unwrap().is_empty(), "no file is no plugins");
        let p = installed("demo", "bundle", Some("<head></head>"));
        store.put(p.clone()).unwrap();
        store.put(p.clone()).unwrap();
        assert_eq!(store.list().unwrap().len(), 1, "a reinstall replaces it");
        let mode = std::fs::metadata(dir.path().join(PLUGINS_FILE))
            .unwrap()
            .permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
        assert!(store.remove("demo").unwrap());
        assert!(!store.remove("demo").unwrap());
        assert_eq!(store.get("demo").unwrap(), None);
    }

    #[tokio::test]
    async fn lucina_offline_is_an_empty_catalog() {
        let dir = tempfile::tempdir().unwrap();
        assert!(store(dir.path(), Some("t")).catalog().await.is_empty());
        let store = store(dir.path(), None);
        assert!(store.catalog().await.is_empty(), "no token is no catalog");
        assert_eq!(
            store.lucina().err().map(|e| e.code),
            Some("lucina_not_configured".to_owned())
        );
    }

    #[tokio::test]
    async fn a_bundle_install_needs_no_network() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), None);
        let p = build(
            &store,
            InstallRequest {
                lucina_id: None,
                source_url: None,
                bundle: Some(Bundle {
                    id: " notes ".into(),
                    name: "Notes".into(),
                    version: "1".into(),
                    description: None,
                    icon: None,
                    html: "<html><head></head><body><p>hi</p></body></html>".into(),
                }),
            },
        )
        .await
        .unwrap();
        assert_eq!(p.id, "notes");
        assert_eq!(p.source_kind, "bundle");
        let resp = inline_ui(&p, p.inline_html.as_deref().unwrap());
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap()
                .to_str()
                .unwrap(),
            SANDBOX_CSP
        );
        assert_eq!(
            resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert!(resp.headers().get(header::SET_COOKIE).is_none());
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
    }

    #[tokio::test]
    async fn an_oversized_bundle_is_refused_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), None);
        let e = build(
            &store,
            InstallRequest {
                lucina_id: None,
                source_url: None,
                bundle: Some(Bundle {
                    id: "big".into(),
                    name: "Big".into(),
                    version: "1".into(),
                    description: None,
                    icon: None,
                    html: "x".repeat(MAX_HTML + 1),
                }),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(e.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(store.list().unwrap().is_empty(), "nothing was written");
    }

    #[tokio::test]
    async fn a_local_install_needs_lucina() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), None);
        let e = build(
            &store,
            InstallRequest {
                lucina_id: Some("lucina-trading".into()),
                source_url: None,
                bundle: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(e.code, "lucina_not_configured");
    }

    #[test]
    fn a_plugin_segment_is_letters_digits_and_a_little_more() {
        for rest in [
            "a-b",
            "a_b",
            "a.b",
            "a~b",
            "a:b",
            "a@b",
            "1.js",
            "chunk/1.js",
        ] {
            assert_eq!(safe_rest(rest).as_deref(), Some(rest), "{rest}");
        }
        // A percent is the sign of a second encoding; a backslash some servers read
        // as a separator; a fragment ends the path where it stands.
        for rest in [
            "a%2fb",
            "%2e%2e/x",
            "%252e%252e",
            "a\\b",
            "a#b",
            "a?b",
            "aéb",
            "a\u{1}b",
            "a\nb",
            ".",
            "..",
            "a/../b",
        ] {
            assert_eq!(safe_rest(rest), None, "{rest}");
        }
    }

    #[test]
    fn an_upstream_url_is_pushed_segment_by_segment() {
        let base = "http://127.0.0.1:18768";
        let prefix = "/api/secretary/plugins/p1/ui/";
        let u = upstream_url(base, prefix, "chunk/1.js").unwrap();
        assert_eq!(
            u.as_str(),
            "http://127.0.0.1:18768/api/secretary/plugins/p1/ui/chunk/1.js"
        );
        // A directory prefix keeps its slash; an empty rest is that directory.
        assert_eq!(
            upstream_url(base, prefix, "").unwrap().path(),
            "/api/secretary/plugins/p1/ui/"
        );
        assert_eq!(
            upstream_url(base, "/api/secretary/plugins/p1/api", "x")
                .unwrap()
                .path(),
            "/api/secretary/plugins/p1/api/x"
        );
        // The base's own path is replaced, never appended to, and the authority stays.
        let u = upstream_url("https://plug.example/v1/api/", "/v1/api/", "orders/2").unwrap();
        assert_eq!(u.as_str(), "https://plug.example/v1/api/orders/2");
    }

    #[test]
    fn an_upstream_url_never_leaves_its_own_prefix() {
        let base = "http://127.0.0.1:18768";
        let prefix = "/api/secretary/plugins/p1/api";
        for rest in [
            "..",
            "../..",
            "./x",
            "%2e%2e/x",
            "%252e%252e/x",
            "a\\b",
            "a#b",
            "a%2fb",
            " ",
            "/../../etc",
        ] {
            assert_eq!(
                upstream_url(base, prefix, rest),
                None,
                "{rest} reaches nowhere"
            );
        }
        // A prefix that is not a path we can put on the wire is a 404 too.
        assert_eq!(upstream_url(base, "/a b", "x"), None);
        assert_eq!(upstream_url(base, "/a%2fb", "x"), None);
        // An authority in the rest is a segment, not a host.
        let u = upstream_url(base, prefix, "evil.com/x").unwrap();
        assert_eq!(u.host_str().unwrap(), "127.0.0.1");
        assert_eq!(u.path(), "/api/secretary/plugins/p1/api/evil.com/x");
        // And a base with no path of its own still answers.
        assert_eq!(
            upstream_url("http://127.0.0.1:18768", "", "a/b")
                .unwrap()
                .path(),
            "/a/b"
        );
    }

    #[test]
    fn a_relay_answer_is_inert_whatever_it_carries() {
        for ctype in [
            Some("application/json"),
            Some("text/html; charset=utf-8"),
            Some("text/plain"),
            None,
        ] {
            let built = match ctype {
                Some(ct) => (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, ct)],
                    "<script>alert(1)</script>",
                )
                    .into_response(),
                None => (StatusCode::NOT_FOUND, "nope").into_response(),
            };
            let mut resp = built;
            // A policy already on it is replaced, not kept beside the new one.
            resp.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'self'"),
            );
            make_answer_inert(&mut resp);
            assert_eq!(
                resp.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(),
                API_CSP,
                "{ctype:?}"
            );
            assert_eq!(
                resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
                "nosniff",
                "{ctype:?}"
            );
        }
        assert!(SANDBOX_CSP.contains("form-action 'none'"));
        assert!(!API_CSP.contains("allow-scripts"));
    }

    // -- screens (TC-C048) -----------------------------------------------------

    /// A plugin built straight from capability words, for the pure screens tests.
    fn screen_plugin(
        id: &str,
        kind: &str,
        enabled: bool,
        caps: &[&str],
        plays: &[&str],
    ) -> InstalledPlugin {
        let m = json!({"capabilities": caps, "plays": plays});
        let mut p = plugin(
            id.into(),
            "Screen".into(),
            "1".into(),
            &m,
            kind,
            None,
            None,
            None,
        );
        p.enabled = enabled;
        p
    }

    #[test]
    fn a_manifests_capabilities_are_bounded_and_stored() {
        let m = json!({
            "id": "tv", "name": "TV", "version": "1",
            "capabilities": ["play-media", "Play Media", 5, "ok_x", "play-media", &"c".repeat(40), "cast"],
            "plays": ["video", "photo", "VIDEO", true, "video"],
        });
        let p = plugin(
            "tv".into(),
            "TV".into(),
            "1".into(),
            &m,
            "lucina",
            None,
            None,
            None,
        );
        // A word only if lower-case letters, digits and a dash; dups and the rest dropped.
        assert_eq!(p.capabilities, ["play-media", "cast"]);
        assert_eq!(p.plays, ["video", "photo"]);
        let s = p.summary();
        assert_eq!(s["capabilities"], json!(["play-media", "cast"]));
        assert_eq!(s["plays"], json!(["video", "photo"]));
    }

    #[test]
    fn a_wrong_typed_or_huge_field_is_no_list() {
        // Not an array at all, or an array past the length bound.
        assert!(word_list(Some(&json!({"a": 1}))).is_empty());
        assert!(word_list(Some(&json!("play-media"))).is_empty());
        assert!(word_list(None).is_empty());
        let many: Vec<String> = (0..MAX_WORDS + 10).map(|i| format!("c{i}")).collect();
        assert_eq!(word_list(Some(&json!(many))).len(), MAX_WORDS);
    }

    #[test]
    fn screens_are_the_enabled_play_media_plugins() {
        let tv = screen_plugin("tv", "lucina", true, &["play-media"], &["video", "photo"]);
        let note = screen_plugin("note", "bundle", true, &["cast"], &[]);
        let off = screen_plugin("off", "lucina", false, &["play-media"], &["video"]);
        let web = screen_plugin("web", "manifest_url", true, &["play-media"], &["photo"]);
        let catalog = vec![
            json!({"id": "tv", "online": true}),
            json!({"id": "off", "online": true}),
        ];
        let (screens, writes) = screens_from(&[tv, note, off, web], &catalog);
        let ids: Vec<&str> = screens.iter().map(|s| s["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["tv", "web"], "only enabled play-media plugins");
        assert!(writes.is_empty(), "these records already know their caps");
        // A Lucina screen is online as the catalogue says; one we hold is present.
        assert_eq!(screens[0]["online"], json!(true));
        assert_eq!(screens[0]["plays"], json!(["video", "photo"]));
        assert_eq!(screens[1]["online"], json!(true));
        assert_eq!(screens[1]["id"], "web");
    }

    #[test]
    fn a_lucina_screen_offline_is_listed_as_offline() {
        let tv = screen_plugin("tv", "lucina", true, &["play-media"], &["video"]);
        let (screens, _) = screens_from(&[tv], &[]);
        assert_eq!(screens.len(), 1, "installed and play-media is a screen");
        assert_eq!(
            screens[0]["online"],
            json!(false),
            "no catalogue entry, no online"
        );
    }

    #[tokio::test]
    async fn an_old_record_learns_its_capabilities_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), Some("t"));
        // A record installed before the fields existed: no capabilities, no plays.
        let old = plugin(
            "tv".into(),
            "TV".into(),
            "1".into(),
            &json!({}),
            "lucina",
            Some("lucina://tv".into()),
            None,
            None,
        );
        assert!(old.capabilities.is_empty() && old.plays.is_empty());
        store.put(old).unwrap();

        // Without the catalogue, it is not a screen and there is nothing to learn.
        let (screens, writes) = screens_from(&store.list().unwrap(), &[]);
        assert!(screens.is_empty() && writes.is_empty());

        // The catalogue names them: a write is due, and the record is listed as a screen only
        // once the store holds what was written — which is the order `screens_list` keeps.
        let cat = vec![
            json!({"id": "tv", "online": true, "capabilities": ["play-media"], "plays": ["video", "photo"]}),
        ];
        let (screens, writes) = screens_from(&store.list().unwrap(), &cat);
        assert!(
            screens.is_empty(),
            "nothing is advertised before the store was taught: {screens:?}"
        );
        assert_eq!(
            writes,
            vec![(
                "tv".to_owned(),
                vec!["play-media".to_owned()],
                vec!["video".to_owned(), "photo".to_owned()]
            )]
        );

        // The write goes through the store's own atomic write and touches nothing else.
        for (id, caps, plays) in &writes {
            store.learn_capabilities(id, caps, plays).unwrap();
        }
        let (screens, _) = screens_from(&store.list().unwrap(), &cat);
        assert_eq!(
            screens.len(),
            1,
            "listed now that the record holds its caps"
        );
        assert_eq!(screens[0]["plays"], json!(["video", "photo"]));
        let after = store.get("tv").unwrap().unwrap();
        assert_eq!(after.capabilities, ["play-media"]);
        assert_eq!(after.plays, ["video", "photo"]);
        assert_eq!(after.name, "TV", "nothing else in the record changed");
        assert!(after.via_lucina());

        // Learned once: the next listing has nothing left to write.
        let (screens, writes) = screens_from(&store.list().unwrap(), &cat);
        assert!(writes.is_empty(), "not written a second time");
        assert_eq!(screens.len(), 1);
    }

    #[tokio::test]
    async fn learn_adds_the_words_the_record_lacks_and_drops_none_it_holds() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), Some("t"));
        store
            .put(screen_plugin("tv", "lucina", true, &["cast"], &["photo"]))
            .unwrap();
        // A record that already knows things is not left alone because it knows things: the words
        // the catalogue names and it lacks are added, and every word it held stays in front.
        store
            .learn_capabilities("tv", &["play-media".into()], &["video".into()])
            .unwrap();
        let p = store.get("tv").unwrap().unwrap();
        assert_eq!(p.capabilities, ["cast", "play-media"]);
        assert_eq!(p.plays, ["photo", "video"]);
        // And a word it already holds is not written twice.
        store
            .learn_capabilities("tv", &["play-media".into()], &["video".into()])
            .unwrap();
        let p = store.get("tv").unwrap().unwrap();
        assert_eq!(p.capabilities, ["cast", "play-media"]);
        assert_eq!(p.plays, ["photo", "video"]);
    }

    /// F3: an update to a plugin's manifest reaches a record that already holds words of its own,
    /// without a re-install and without a loss: the learned words are added to the held ones,
    /// `enabled` stays as the owner left it, and the stored address is not touched.
    #[tokio::test]
    async fn a_record_learns_a_new_word_without_losing_what_it_holds() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), Some("t"));
        let mut off = screen_plugin("tv", "lucina", false, &["cast"], &["photo"]);
        off.source_url = Some("lucina://tv".into());
        off.api_base = Some("https://screen.example/api/".into());
        store.put(off).unwrap();

        // The v2 manifest, and the record is still switched off: a write is due, and the screen is
        // not advertised either way.
        let cat = vec![json!({
            "id": "tv", "online": true,
            "capabilities": ["play-media", "cast"], "plays": ["video", "photo"],
        })];
        let (screens, writes) = screens_from(&store.list().unwrap(), &cat);
        assert!(
            screens.is_empty(),
            "a disabled plugin is no screen: {screens:?}"
        );
        assert_eq!(
            writes,
            vec![(
                "tv".to_owned(),
                vec!["play-media".to_owned(), "cast".to_owned()],
                vec!["video".to_owned(), "photo".to_owned()]
            )],
            "the catalogue names a word the record does not hold"
        );
        for (id, caps, plays) in &writes {
            store.learn_capabilities(id, caps, plays).unwrap();
        }
        let after = store.get("tv").unwrap().unwrap();
        assert_eq!(after.capabilities, ["cast", "play-media"]);
        assert_eq!(after.plays, ["photo", "video"], "no held word was dropped");
        assert!(!after.enabled, "learning does not switch a record on");
        assert_eq!(after.source_url.as_deref(), Some("lucina://tv"));
        assert_eq!(
            after.api_base.as_deref(),
            Some("https://screen.example/api/"),
            "the stored address is nobody else's to change"
        );
        assert_eq!(after.name, "Screen", "nothing else in the record changed");

        // Learned once: the next listing has nothing left to write and says the same thing.
        let (screens, writes) = screens_from(&store.list().unwrap(), &cat);
        assert!(writes.is_empty(), "not written a second time: {writes:?}");
        assert!(screens.is_empty(), "and still not listed while it is off");
    }

    /// How many times the store was written since it was last asked. `save_json_atomic` makes a new
    /// file and renames it into place, so a write — of the same bytes or not — is a new inode.
    fn write_stamp(dir: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(dir.join(PLUGINS_FILE)).unwrap().ino()
    }

    /// N2: the learn rule converges, counted on disk rather than in the queue it hands the caller.
    /// A record that holds every word `add_words` could place is a record that would not change, and
    /// `GET /v1/screens` is a polled route: a write due forever is an fsync and a rename per poll,
    /// per record, and a screen that never arrives.
    #[test]
    fn a_record_that_cannot_take_a_word_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), Some("t"));
        // The reviewer's record: a `lucina` plugin whose `capabilities` holds all 16 places, and a
        // catalogue entry that names a word among them and `play-media` besides. Such a manifest is
        // what an install of 24 capabilities stores, on both sides of the wire.
        let held: Vec<String> = (0..MAX_WORDS).map(|i| format!("w{i}")).collect();
        let mut full = screen_plugin("tv", "lucina", true, &[], &["video", "photo"]);
        full.capabilities = held.clone();
        store.put(full).unwrap();
        let mut learned: Vec<String> = vec!["play-media".to_owned()];
        learned.extend((0..MAX_WORDS - 1).map(|i| format!("w{i}")));
        let cat = vec![json!({
            "id": "tv", "online": true,
            "capabilities": learned, "plays": ["video", "photo"],
        })];

        // Three listings, each with the write-back `screens_list` runs before it answers: not one of
        // them touches the store, because not one of them could change the record.
        let mut stamp = write_stamp(dir.path());
        for round in 0..3 {
            let (screens, writes) = screens_from(&store.list().unwrap(), &cat);
            assert!(
                screens.is_empty(),
                "the full record is no screen, round {round}: {screens:?}"
            );
            for (id, caps, plays) in &writes {
                store.learn_capabilities(id, caps, plays).unwrap();
            }
            let now = write_stamp(dir.path());
            assert_eq!(
                now, stamp,
                "round {round} wrote a record that cannot take a word"
            );
            stamp = now;
        }
        assert_eq!(
            store.get("tv").unwrap().unwrap().capabilities,
            held,
            "and the words it holds are as they were"
        );

        // The same counting on a record that can learn: one listing writes, the next does not.
        store
            .put(screen_plugin("tv2", "lucina", true, &["cast"], &["photo"]))
            .unwrap();
        let cat2 = vec![json!({
            "id": "tv2", "online": true,
            "capabilities": ["play-media", "cast"], "plays": ["video", "photo"],
        })];
        stamp = write_stamp(dir.path());
        for round in 0..2 {
            let (screens, writes) = screens_from(&store.list().unwrap(), &cat2);
            for (id, caps, plays) in &writes {
                store.learn_capabilities(id, caps, plays).unwrap();
            }
            let now = write_stamp(dir.path());
            assert_eq!(
                now != stamp,
                round == 0,
                "round {round}: a lesson due twice over"
            );
            stamp = now;
            // The listing a record is taught from is not the listing that shows it: `screens_list`
            // writes, reads again, and answers from what the store holds.
            assert_eq!(
                screens.iter().any(|s| s["id"] == "tv2"),
                round == 1,
                "round {round}: {screens:?}"
            );
        }
    }

    #[test]
    fn the_play_body_is_validated_against_the_table() {
        // The two ordinary shapes.
        let min = parse_play(br#"{"kind":"video","item":"abc","scope":"films"}"#).unwrap();
        assert_eq!(min["kind"], "video");
        assert_eq!(min["item"], "abc");
        assert_eq!(min["scope"], "films");
        assert!(min.get("album").is_none() && min.get("positionMs").is_none());

        let full = parse_play(
            br#"{"kind":"photo","item":"x","scope":"gallery","album":"Trip","positionMs":1234}"#,
        )
        .unwrap();
        assert_eq!(full["album"], "Trip");
        assert_eq!(full["positionMs"], 1234);

        // An empty album is the same as none; a zero position is kept.
        let al = parse_play(
            br#"{"kind":"video","item":"a","scope":"films","album":"  ","positionMs":0}"#,
        )
        .unwrap();
        assert!(al.get("album").is_none());
        assert_eq!(al["positionMs"], 0);

        // Each kind of bad body is refused, not relayed.
        let long = "i".repeat(MAX_PLAY_FIELD + 1);
        let bad = vec![
            "{}".to_owned(),                                         // missing everything
            r#"{"kind":"audio","item":"a","scope":"films"}"#.into(), // kind not in the set
            r#"{"kind":"video","item":"a","scope":"music"}"#.into(), // scope not in the set
            r#"{"kind":"video","scope":"films"}"#.into(),            // item missing
            r#"{"item":"a","scope":"films"}"#.into(),                // kind missing
            r#"{"kind":"video","item":"a"}"#.into(),                 // scope missing
            r#"{"kind":"video","item":"a","scope":"films","extra":1}"#.into(), // unknown field
            r#"{"kind":"video","item":5,"scope":"films"}"#.into(),   // item wrong type
            r#"{"kind":"video","item":"a","scope":null}"#.into(),    // scope wrong type
            r#"{"kind":"video","item":"a","scope":"films","positionMs":1.5}"#.into(), // not an integer
            r#"{"kind":"video","item":"a","scope":"films","positionMs":-1}"#.into(),  // negative
            r#"{"kind":"video","item":"   ","scope":"films"}"#.into(),                // blank item
            format!(r#"{{"kind":"video","item":"{long}","scope":"films"}}"#), // oversized item
            r#"{"kind":["video"],"item":"a","scope":"films"}"#.into(),        // kind wrong type
            "not json".into(),                                                // not JSON at all
        ];
        for b in &bad {
            assert!(parse_play(b.as_bytes()).is_err(), "refused: {b}");
        }
    }

    #[test]
    fn the_play_log_names_the_screen_kind_and_status_only() {
        let line = play_log("lucina-tv", "video", StatusCode::OK);
        assert!(line.contains("screen=lucina-tv"), "{line}");
        assert!(line.contains("kind=video"), "{line}");
        assert!(line.contains("status=200"), "{line}");
        // The item id and the body are never in the line: play_log cannot see them.
        let item = "ITEM-SECRET-9999";
        assert!(!line.contains(item), "{line}");
        assert!(!line.contains("positionMs"), "{line}");
        assert!(!line.contains("album"), "{line}");
    }

    /// Review F1: a path segment is decoded before a handler sees it, so the name in this
    /// line is a plugin id or nothing. Anything else cannot forge a second entry, put a
    /// terminal escape in the log, or make an unbounded line.
    #[test]
    fn the_play_log_names_a_plugin_id_or_nothing_at_all() {
        for raw in [
            "tv\n2026-12-26T09:00:00.000000Z  INFO secretary_server:owner shell opened",
            "tv\u{1b}[2J",
            "a/../admin",
            "tv/tv",
            "",
            "-tv",
            "TV",
            &"t".repeat(65),
        ] {
            let line = play_log(raw, "video", StatusCode::OK);
            assert!(line.contains("screen=-"), "{raw:?} was named: {line}");
            assert_eq!(line.lines().count(), 1, "{raw:?}: {line}");
            assert!(
                !line.contains('\n') && !line.contains('\u{1b}'),
                "{raw:?}: {line}"
            );
            assert!(line.len() < 120, "an unbounded line: {}", line.len());
        }
        // A plugin id is named as it is, and so is the same string a record holds.
        for id in ["tv", "lucina-tv", "0", &"t".repeat(64)] {
            assert!(
                play_log(id, "-", StatusCode::NOT_FOUND).contains(&format!("screen={id} ")),
                "{id}"
            );
        }
    }

    /// N2: the codes these two routes answer with are a closed set named in one place, and
    /// [`screens_refusal`] hands a failure of the store or of the record in the contract's flat
    /// body — never `error.rs`'s nested one, which a client of this route cannot parse. F1: the
    /// failures of the relay that happened before a request reached the screen are not on that set,
    /// because the codes they carry are the screen's to give. F2: `owner_only` is on it, because
    /// both handlers call the gate themselves and so owe it this route's shape.
    #[tokio::test]
    async fn the_screens_routes_answer_with_codes_from_one_closed_list() {
        // The set as the apps see it: the handlers' refusals, the machinery's own answers that are
        // not one of the screen's codes, and the `internal` of `error.rs`.
        const SCREEN_ERROR_CODES: &[&str] = &[
            ERR_BAD_REQUEST,
            ERR_NOT_A_SCREEN,
            ERR_UNSUPPORTED,
            ERR_SCREEN_UNREACHABLE,
            ERR_OWNER_ONLY,
            ERR_PLUGIN_API_MISSING,
            ERR_LUCINA_NOT_CONFIGURED,
            "internal",
        ];
        // Named once each, and shaped like a code a client may switch on.
        let mut sorted: Vec<&str> = SCREEN_ERROR_CODES.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            SCREEN_ERROR_CODES.len(),
            "a code is named twice"
        );
        for c in SCREEN_ERROR_CODES {
            assert!(!c.is_empty(), "an empty code");
            assert!(
                c.chars().all(|ch| ch.is_ascii_lowercase() || ch == '_'),
                "{c} is not a code the apps may switch on"
            );
        }

        // Every code a refusal of these routes can carry is on the list: the five the handlers
        // make, and the two the machinery behind them answers with that this route passes on.
        let dir = tempfile::tempdir().unwrap();
        let unconfigured = store(dir.path(), None).lucina().err().unwrap();
        // F2: the gate these handlers call themselves, as they answer it.
        let gate = ApiError::new(
            StatusCode::FORBIDDEN,
            ERR_OWNER_ONLY,
            "only the owner's own apps manage plugins",
        );
        for e in [
            no_api(),
            unconfigured.clone(),
            gate.clone(),
            ApiError::internal("the plugin store is corrupt"),
        ] {
            assert!(
                SCREEN_ERROR_CODES.contains(&e.code.as_str()),
                "{} answers these routes and is not on the list",
                e.code
            );
        }

        // The relay's own "did not answer" is never a code of this route: it is the contract's
        // 502 with its own name. And no code of the gate or of another route is claimed here.
        assert_ne!(PLUGIN_UNAVAILABLE, ERR_SCREEN_UNREACHABLE);
        assert!(
            !SCREEN_ERROR_CODES.contains(&PLUGIN_UNAVAILABLE),
            "the relay's code was kept instead of the contract's"
        );
        for other in ["lucina_error", "rate_limited", "csrf", "unauthorized"] {
            assert!(
                !SCREEN_ERROR_CODES.contains(&other),
                "{other} is not these routes' answer to make a code of"
            );
        }
        // N1/F1: `not_found` and `plugin_not_found` are the two codes `api()` answers with before it
        // sends, and `404 not_found` is what the contract gives to a screen whose item is missing.
        // A gateway that never asked the screen may not say it, so neither is an answer here.
        for never in ["not_found", ERR_PLUGIN_NOT_FOUND] {
            assert!(
                !SCREEN_ERROR_CODES.contains(&never),
                "{never} reached the app as a screens-route code"
            );
        }

        // One shape, whatever the failure behind it: `{ok:false, error, message}` with `error` a
        // string from the list, and the status kept.
        for e in [
            no_api(),
            unconfigured.clone(),
            gate,
            ApiError::internal("the plugin store is corrupt"),
        ] {
            let (status, code) = (e.status, e.code.clone());
            let resp = screens_refusal(&e);
            assert_eq!(resp.status(), status, "{code}: the status was not kept");
            assert_eq!(
                resp.headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                Some("application/json"),
                "{code}"
            );
            let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let mut keys: Vec<&str> = body
                .as_object()
                .unwrap_or_else(|| panic!("{code}: not an object: {body}"))
                .keys()
                .map(String::as_str)
                .collect();
            keys.sort_unstable();
            assert_eq!(keys, ["error", "message", "ok"], "{code}: {body}");
            assert_eq!(body["ok"], json!(false), "{code}: {body}");
            assert!(
                body["error"].is_string(),
                "{code}: the error came out as an object: {body}"
            );
            assert_eq!(body["error"], json!(code), "{body}");
            assert!(body["message"].is_string(), "{code}: {body}");
            assert!(
                SCREEN_ERROR_CODES.contains(&code.as_str()),
                "{code} left the list on the way out"
            );
        }
    }

    /// F1: the three failures `api()` makes before a request leaves this server are the contract's
    /// screen that did not answer, and never one of the codes the contract gives to a screen. Every
    /// other answer of that machinery keeps its own status and words.
    #[test]
    fn a_relay_failure_that_never_reached_the_screen_is_not_a_screens_answer() {
        // The reviewer's three: an address that cannot carry `play`, a record that went away
        // between the two reads, a stored apiBase the guard turns down.
        let never = [
            ApiError::not_found(),
            plugin_missing("tv"),
            bad(
                "apiBase",
                "local and private addresses are not allowed here",
            ),
        ];
        for e in &never {
            assert!(
                never_reached_the_screen(e),
                "{} could be answered to the app as the screen's own",
                e.code
            );
        }
        // What the route does pass on: the machinery's own codes, none of which the contract gives
        // to a screen, and the store's.
        let dir = tempfile::tempdir().unwrap();
        for e in [
            no_api(),
            store(dir.path(), None).lucina().err().unwrap(),
            ApiError::internal("the plugin store is corrupt"),
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                PLUGIN_UNAVAILABLE,
                "the plugin's service is not answering",
            ),
        ] {
            assert!(
                !never_reached_the_screen(&e),
                "{} is this route's own answer to make",
                e.code
            );
        }
        // And the two codes the contract gives a screen for saying *"busy"*, or *"not that kind"*
        // — which nothing behind this route produces — are left exactly as they are, because they
        // can only have come from the screen itself, as an answer rather than a failure.
        for word in ["busy", "unsupported"] {
            let e = ApiError::new(StatusCode::NOT_FOUND, word, "the screen's words");
            assert!(
                !never_reached_the_screen(&e),
                "{word} is nobody's to answer but the screen's"
            );
        }
    }

    /// N1, the table: exactly the contract's answers are a screen's answer, and nothing else. Every
    /// row of `PLAY-ON-TV-CONTRACT.md:37-42` passes, status and body together; what the layer behind a
    /// screen answers, and what any HTTP server answers, does not.
    #[test]
    fn only_the_contract_s_answers_are_a_screens_answer() {
        let row = |status: u16, body: &str| {
            is_screens_answer(StatusCode::from_u16(status).unwrap(), body.as_bytes())
        };

        // The five, as the contract writes them.
        for (status, body) in [
            (200, r#"{"ok": true, "state": "playing", "item": "m1"}"#),
            (200, r#"{"ok": true, "state": "opening", "item": "m1"}"#),
            (
                400,
                r#"{"ok": false, "error": "bad_request", "message": "not the table"}"#,
            ),
            (
                404,
                r#"{"ok": false, "error": "not_found", "message": "no item"}"#,
            ),
            (
                409,
                r#"{"ok": false, "error": "busy", "message": "playing something else"}"#,
            ),
            (
                415,
                r#"{"ok": false, "error": "unsupported", "message": "not this file"}"#,
            ),
        ] {
            assert!(
                row(status, body),
                "the contract's own answer was refused: {status} {body}"
            );
        }

        // Everything else. The first six are what `lucina-server` and this server's own machinery
        // answer with, verbatim; the rest are the ordinary shapes of whatever else stands at a stored
        // address. None of them is a word the apps were promised.
        for (status, body) in [
            (
                503,
                r#"{"ok": false, "error": "plugin_unavailable", "message": "the plugin service is not answering"}"#,
            ),
            (
                404,
                r#"{"ok": false, "error": "plugin_not_found", "message": "no such plugin"}"#,
            ),
            (
                400,
                r#"{"ok": false, "error": "plugin_path_unsafe", "message": "no"}"#,
            ),
            (
                400,
                r#"{"ok": false, "error": "plugin_api_missing", "message": "no"}"#,
            ),
            (
                503,
                r#"{"ok": false, "error": "lucina_not_configured", "message": "no"}"#,
            ),
            (
                403,
                r#"{"ok": false, "error": "owner_only", "message": "no"}"#,
            ),
            // A code of the contract at the wrong status, and a status of it with the wrong code.
            (
                404,
                r#"{"ok": false, "error": "busy", "message": "a 404 wearing a 409"}"#,
            ),
            (
                409,
                r#"{"ok": false, "error": "not_found", "message": "a 409 wearing a 404"}"#,
            ),
            (
                400,
                r#"{"ok": true, "error": "bad_request", "message": "refused and ok"}"#,
            ),
            (
                502,
                r#"{"ok": false, "error": "screen_unreachable", "message": "already this route's"}"#,
            ),
            (
                500,
                r#"{"ok": false, "error": "internal", "message": "a gateway failure"}"#,
            ),
            // A 200 that is not the contract's 200.
            (200, r#"{"ok": true, "item": "m1"}"#),
            (200, r#"{"ok": true, "state": "buffering"}"#),
            (200, r#"{"ok": true, "state": 1}"#),
            (200, r#"{"ok": true, "state": "PLAYING"}"#),
            (200, r#"{"state": "playing"}"#),
            (200, r#"{"ok": "true", "state": "playing"}"#),
            (200, r#"{"ok": false, "state": "playing"}"#),
            // Not the contract's flat object at all.
            (200, ""),
            (200, "[]"),
            (200, "null"),
            (200, r#"{"ok": true, "answer": {"state": "playing"}}"#),
            (200, r#"{"error": {"code": "not_found"}}"#),
            (200, "{\"ok\": true, \"state\": \"playing\""),
            (502, "<!doctype html><html><body>502</body></html>"),
            (404, "no such thing"),
            // A redirect carrying the answer's own body: the contract has no row for it, and the
            // relay follows none.
            (302, r#"{"ok": true, "state": "playing", "item": "m1"}"#),
            (204, ""),
        ] {
            assert!(
                !row(status, body),
                "not a screen's answer, and it would have reached the app: {status} {body}"
            );
        }
    }

    /// Review F2: the words a listing advertises are the words the record will hold after
    /// the write-back it queues — and the play gate reads the record, so the two cannot
    /// disagree about what a screen plays.
    #[tokio::test]
    async fn a_listed_screen_promises_only_what_its_record_holds() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), Some("t"));
        // v1 of the manifest said one kind; v2 in the catalogue names two.
        store
            .put(screen_plugin("tv", "lucina", true, &[], &["photo"]))
            .unwrap();
        let cat = vec![json!({
            "id": "tv", "online": true,
            "capabilities": ["play-media"], "plays": ["video", "photo"],
        })];
        let (screens, writes) = screens_from(&store.list().unwrap(), &cat);
        assert!(
            screens.is_empty(),
            "the catalogue alone does not make it a screen: the play route reads the record"
        );
        assert_eq!(
            writes.len(),
            1,
            "the record's missing capabilities are due a write"
        );
        for (id, caps, plays) in &writes {
            store.learn_capabilities(id, caps, plays).unwrap();
        }
        // Listed now, and by the record's own words: what the write taught it — the capabilities it
        // had none of, and the kind the catalogue named and it did not hold (F3 adds, never drops).
        let (screens, _) = screens_from(&store.list().unwrap(), &cat);
        assert_eq!(screens.len(), 1, "listed once the store holds the lesson");
        assert_eq!(
            screens[0]["plays"],
            json!(["photo", "video"]),
            "the list promises exactly what the record now holds"
        );
        let after = store.get("tv").unwrap().unwrap();
        assert_eq!(after.capabilities, ["play-media"]);
        assert_eq!(after.plays, ["photo", "video"], "the held kind came first");
        let (again, writes) = screens_from(&store.list().unwrap(), &cat);
        assert_eq!(again[0]["plays"], screens[0]["plays"], "the same answer");
        assert!(writes.is_empty(), "nothing left to write");
    }

    /// A control character in a play field is refused, not relayed as two lines to a screen.
    #[test]
    fn a_play_field_holds_no_control_characters() {
        for b in [
            r#"{"kind":"video","item":"a\nb","scope":"films"}"#,
            r#"{"kind":"video","item":"a\u0007b","scope":"films"}"#,
            r#"{"kind":"video","item":"a\u0000","scope":"films"}"#,
            r#"{"kind":"video","item":"a","scope":"films","album":"x\ty"}"#,
            r#"{"kind":"photo","item":"a","scope":"gallery","album":"x\u001bb"}"#,
        ] {
            let why = parse_play(b.as_bytes()).err().unwrap_or_default();
            assert!(why.contains("control"), "not refused for this: {b} → {why}");
        }
        // Ordinary text, and an id that needs no trimming, come out as they were given.
        let ok = parse_play(br#"{"kind":"video","item":"mid 1","scope":"films"}"#).unwrap();
        assert_eq!(ok["item"], "mid 1");
    }
}
