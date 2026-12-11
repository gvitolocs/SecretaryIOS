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

use std::collections::BTreeSet;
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

    fn lucina(&self) -> Result<&Lucina, ApiError> {
        self.lucina.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "lucina_not_configured",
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
        "plugin_unavailable",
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
        "plugin_api_missing",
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
            "owner_only",
            "only the owner's own apps manage plugins",
        ));
    }
    Ok(())
}

fn plugin_missing(id: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "plugin_not_found",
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
}
