//! secretary-server: the thin, authenticated gateway between the Secretary
//! clients (iOS app, web app at the same origin) and Lucina.
//!
//! It owns auth (device tokens, browser cookie sessions), validation (via
//! `secretary-core`), forwarding with the server-held Lucina token, error
//! mapping and static file serving. It owns no product logic.

pub mod agents;
pub mod approvals;
pub mod assets;
pub mod au;
pub mod auth;
pub mod avatar;
pub mod avatar_looks;
pub mod calendar;
pub mod callers;
pub mod calls;
pub mod cli;
pub mod computer;
pub mod config;
pub mod debug_events;
pub mod desk;
pub mod device;
pub mod devices;
pub mod engines;
pub mod error;
pub mod flaws;
pub mod google;
pub mod health;
pub mod health_page;
pub mod insights;
pub mod keep_import;
pub mod library;
pub mod links;
pub mod mail;
pub mod models;
pub mod monitor;
pub mod notebooks;
pub mod notes;
pub mod notify;
pub mod ops;
pub mod owner;
pub mod owner_secrets;
pub mod parcels;
pub mod plugins;
pub mod pokoin_overview;
pub mod proactive;
pub mod qr_login;
pub mod ratelimit;
pub mod reach;
pub mod routes;
pub mod secrets;
pub mod service;
pub mod sessions;
pub mod shopping;
pub mod system_health;
pub mod system_overview;
pub mod tasks;
pub mod timeline;
pub mod todoist;
pub mod tts;
pub mod upstream;
pub mod vault;
pub mod voice;
pub mod voice_filler;
pub mod voice_frames;
pub mod voice_learn;
pub mod voice_level;
pub mod voice_note;
pub mod voice_pipe;
// Plain `if` chains and guarded divisions stay as they are: the proofs read them.
#[allow(
    clippy::manual_clamp,
    clippy::implicit_saturating_sub,
    clippy::len_zero,
    clippy::manual_checked_ops
)]
pub mod voice_rules;
pub mod voice_split;
pub mod voice_telemetry;
pub mod voice_vad;
pub mod voice_ws;
pub mod web;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{DefaultBodyLimit, MatchedPath, Request};
use axum::http::{header, HeaderName, HeaderValue};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use secretary_core::LucinaClient;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;
use tower_http::set_header::SetResponseHeaderLayer;

pub use auth::DeviceId;
pub use config::Config;
use devices::{DeviceAuth, DeviceStore};
use error::ApiError;
use health::HealthCache;
use ratelimit::RateLimiter;
use sessions::{SessionAuth, SessionStore};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The strict policy: every `/v1` response and anything not served from the
/// web app (JSON 404s included).
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; connect-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'";

/// The web app's policy (files served from `SECRETARY_WEB_DIR`, the SPA
/// `index.html` included). The 3D Lucina stage needs, beyond the strict one:
/// - `script-src 'wasm-unsafe-eval'`: the meshopt decoder is WebAssembly;
/// - `img-src blob:`: GLTFLoader turns GLB-embedded textures into blob URLs;
/// - `connect-src blob: data:`, `media-src blob:`, `worker-src blob:`:
///   fetches of those URLs, audio and decoder workers.
///
/// `worker-src 'self'` also admits the PWA service worker (`/sw.js`, Web
/// Push), and `manifest-src 'self'` the web app manifest.
///
/// Plus `base-uri 'none'`. Same directives as the standalone `/lucina/`
/// page in `deploy/Caddyfile.p1`, with embedded font data also admitted (below).
///
/// The in-app maps are Google Maps (Maps JavaScript API, with the
/// referrer-restricted browser key from `/v1/maps/config`): its script, tiles,
/// map data and Roboto font come from `*.googleapis.com`, `*.gstatic.com`,
/// `*.google.com` and `*.googleusercontent.com` (Google's documented allowlist,
/// without `'unsafe-eval'`); those are the only third-party origins.
/// `font-src data:` admits fonts inlined into the app's own CSS. The one other
/// origin is Lucina's own home-network
/// door to the live view (`https://lan.getsecretary.tech:9443`, lucina-server
/// `lan.rs`): the computer page probes it (`connect-src`), frames the viewer
/// from it (`frame-src`) and opens the LucinaDesk stream on it (`wss:`) when the
/// owner is at home.
pub const WEB_CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval' https://*.googleapis.com https://*.gstatic.com https://*.google.com; img-src 'self' data: blob: https://*.googleapis.com https://*.gstatic.com https://*.google.com https://*.googleusercontent.com; connect-src 'self' blob: data: https://lan.getsecretary.tech:9443 wss://lan.getsecretary.tech:9443 https://*.googleapis.com https://*.gstatic.com https://*.google.com; frame-src 'self' https://lan.getsecretary.tech:9443; media-src 'self' blob:; worker-src 'self' blob:; manifest-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src 'self' data: https://fonts.gstatic.com; frame-ancestors 'none'; base-uri 'none'";

pub struct Inner {
    pub lucina: Option<LucinaClient>,
    /// `/v1/agents/*` (`None` without a Lucina token).
    pub agents: Option<agents::Agents>,
    /// `/v1/notebooks/*` (`None` without a Lucina token).
    pub notebooks: Option<notebooks::Notebooks>,
    /// Installed dynamic plugins and the way to Lucina's plugin registry
    /// (`/v1/plugins*`, `plugins::PluginStore`).
    pub plugins: plugins::PluginStore,
    pub devices: DeviceAuth,
    pub sessions: SessionAuth,
    pub limiter: RateLimiter,
    pub login_limiter: RateLimiter,
    /// QR sign-in requests waiting for a phone (`/v1/session/qr*`).
    pub qr_logins: qr_login::QrLogins,
    /// QR image and poll requests per client IP.
    pub qr_limiter: RateLimiter,
    /// `POST /v1/device/events` (instead of `limiter`).
    pub device_limiter: RateLimiter,
    /// `GET /v1/auth/owner` (forward_auth of the owner-only plugins).
    pub owner_limiter: RateLimiter,
    /// `GET /v1/auth/media` (forward_auth of `/v1/media`).
    pub media_limiter: RateLimiter,
    /// `GET /v1/auth/updates` (forward_auth of `/v1/updates`, lucina-updates); its own bucket, sized like media.
    pub updates_limiter: RateLimiter,
    /// Recently forwarded device event ids (dedup).
    pub event_ids: device::SeenIds,
    pub health: HealthCache,
    pub upstream: Option<upstream::Upstream>,
    pub web_dir: Option<PathBuf>,
    pub trust_proxy: bool,
    /// Gym and body engines (files in the data dir).
    pub engines: engines::Engines,
    /// `None` when `SECRETARY_SERVICE_TOKEN_FILE` is unset.
    pub service_token: Option<service::ServiceToken>,
    /// `None` when `SECRETARY_MONITOR_TOKEN_FILE` is unset: `POST /v1/monitor/alarm` 503s.
    pub monitor_token: Option<service::ServiceToken>,
    /// `POST /v1/monitor/alarm` calls, its own bucket ([`service::MONITOR_PER_MINUTE`]).
    pub monitor_limiter: RateLimiter,
    /// Monitor alarms and the lines they leave in the owner's chat (`monitor-state.json`).
    pub monitor: Arc<monitor::Monitor>,
    /// The single owner account (`owner.json`).
    pub owner: owner::OwnerStore,
    pub private_assets_dir: PathBuf,
    /// Lucina's outfit settings (avatar.json in the data dir).
    pub avatar: Arc<avatar::AvatarStore>,
    /// Notes and documents (notes/ in the data dir).
    pub notes: Arc<notes::NoteStore>,
    pub library: Arc<library::LibraryStore>,
    /// The 3D model gallery (models/ in the data dir).
    pub models: Arc<models::ModelStore>,
    pub catalog_dir: PathBuf,
    /// Client-side Google Maps keys (`GET /v1/grocery/deals/map`).
    pub maps: config::MapsKeys,
    pub tts: tts::Tts,
    /// `POST /v1/voice`: rate limit and one turn at a time per device.
    pub voice: voice::Voice,
    /// Cached filler phrases spoken on a slow turn's `ack` (protocol section 6).
    pub fillers: voice_filler::Fillers,
    /// The Gemini fallback's "Vocabulary:" line from Voice Learn (60 s cache, fails open).
    pub voice_vocab: voice_learn::VocabCache,
    /// LucinaVoice device telemetry and turn spans (`voice/` in the data dir).
    pub voice_log: voice_telemetry::Store,
    /// Open `/v1/timeline/stream` responses.
    pub streams: timeline::StreamSlots,
    /// Flipped to `true` on shutdown; open streams end when it is.
    pub shutdown: tokio::sync::watch::Sender<bool>,
    /// Inbox, settings, Web Push / APNs and the timeline ingester.
    pub notify: Arc<notify::Notifier>,
    /// Links and calendar (`links.json`, `calendar.json`).
    pub links: links::Hub,
    /// Feedback taps on Lucina's proactive outreach.
    pub proactive: Arc<proactive::FeedbackStore>,
    /// Tasks engine (`tasks.json`) and the Todoist client.
    pub tasks: Arc<tasks::TasksHub>,
    /// Host health snapshots and their state changes (`system-health.json`).
    pub system_health: Arc<system_health::HealthStore>,
    /// The last `GET /v1/system/overview` (30 s).
    pub system_overview: system_overview::Cache,
    /// `/v1/pokoin/overview`: config, HTTP client, and 30 s coalesced cache.
    pub pokoin: pokoin_overview::PokoinConfig,
    pub pokoin_http: reqwest::Client,
    pub pokoin_overview: pokoin_overview::Cache,
    /// Signs the owner grants of "Add secret" (`secret-grant.key`).
    pub grant_signer: owner_secrets::GrantSigner,
    /// Owner approvals: requests, grants, audit (`/v1/approvals*`).
    pub approvals: Arc<approvals::Approvals>,
    /// Debug event log of the owner's apps (`debug-events.jsonl`).
    pub debug_events: Arc<debug_events::Store>,
}

#[derive(Clone)]
pub struct AppState(pub Arc<Inner>);

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl AppState {
    pub fn new(cfg: &Config) -> anyhow::Result<Self> {
        let lucina = match &cfg.lucina_token {
            Some(t) => Some(LucinaClient::new(&cfg.lucina_url, t.clone(), cfg.timeouts)?),
            None => None,
        };
        let upstream = match &cfg.upstream {
            Some(u) => Some(upstream::Upstream::new(u, cfg.upstream_timeout)?),
            None => None,
        };
        let agents = match &cfg.lucina_token {
            Some(t) => Some(agents::Agents::new(&cfg.lucina_url, t, cfg.agents.clone())?),
            None => None,
        };
        let notebooks = match &cfg.lucina_token {
            Some(t) => Some(notebooks::Notebooks::new(
                &cfg.lucina_url,
                t,
                cfg.agents.mcp_devices.clone(),
            )?),
            None => None,
        };
        Ok(Self(Arc::new(Inner {
            lucina,
            agents,
            notebooks,
            // The plugin store always works: only the `lucina` kind needs the token.
            plugins: plugins::PluginStore::new(
                &cfg.data_dir,
                &cfg.lucina_url,
                cfg.lucina_token.as_deref(),
            ),
            devices: DeviceAuth::new(DeviceStore::new(&cfg.data_dir)),
            sessions: SessionAuth::new(SessionStore::new(&cfg.data_dir)),
            limiter: RateLimiter::new(cfg.rate_limit_per_minute),
            login_limiter: RateLimiter::new(cfg.login_rate_per_minute),
            qr_logins: qr_login::QrLogins::new(cfg.qr_login_ttl, &cfg.public_url),
            qr_limiter: RateLimiter::new(qr_login::POLLS_PER_MINUTE),
            device_limiter: RateLimiter::new(cfg.device_events_per_minute),
            owner_limiter: RateLimiter::new(cfg.owner_auth_per_minute),
            media_limiter: RateLimiter::new(cfg.media_auth_per_minute),
            updates_limiter: RateLimiter::new(cfg.media_auth_per_minute),
            event_ids: device::SeenIds::new(device::SEEN_IDS),
            health: HealthCache::new(cfg.health_ttl, cfg.health_timeout),
            upstream,
            web_dir: cfg.web_dir.clone(),
            trust_proxy: cfg.trust_proxy,
            engines: engines::Engines::open(&cfg.data_dir)?,
            service_token: cfg.service_token.clone(),
            monitor_token: cfg.monitor_token.clone(),
            monitor_limiter: RateLimiter::new(service::MONITOR_PER_MINUTE),
            monitor: monitor::store(&cfg.data_dir),
            owner: owner::OwnerStore::new(&cfg.data_dir),
            private_assets_dir: cfg.private_assets_dir.clone(),
            avatar: Arc::new(avatar::AvatarStore::new(&cfg.data_dir)),
            notes: notes::store(&cfg.data_dir),
            library: library::store(&cfg.data_dir),
            models: models::store(&cfg.data_dir),
            catalog_dir: cfg.catalog_dir.clone(),
            maps: cfg.maps.clone(),
            tts: tts::Tts::new(&cfg.tts_url, cfg.tts_voices.clone(), cfg.tts_timeout)?,
            voice: voice::Voice::new(cfg.voice_stt_url.clone(), cfg.voice_share_url.clone())?,
            fillers: voice_filler::Fillers::new(),
            voice_vocab: voice_learn::VocabCache::new(),
            voice_log: voice_telemetry::Store::new(&cfg.data_dir, cfg.timezone),
            streams: timeline::StreamSlots::new(timeline::PER_DEVICE, timeline::TOTAL),
            shutdown: tokio::sync::watch::Sender::new(false),
            notify: Arc::new(notify::Notifier::open(&cfg.data_dir, cfg.notify.clone())?),
            links: links::Hub::open(cfg)?,
            proactive: Arc::new(proactive::FeedbackStore::new(&cfg.data_dir)),
            tasks: Arc::new(tasks::TasksHub::open(&cfg.data_dir, cfg.todoist.clone())?),
            system_health: system_health::store(&cfg.data_dir),
            system_overview: tokio::sync::Mutex::new(None),
            pokoin: cfg.pokoin.clone(),
            pokoin_http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(12))
                .build()?,
            pokoin_overview: tokio::sync::Mutex::new(None),
            grant_signer: owner_secrets::GrantSigner::new(&cfg.data_dir),
            approvals: Arc::new(approvals::Approvals::open(
                &cfg.data_dir,
                cfg.approvals.clone(),
            )?),
            debug_events: Arc::new(debug_events::Store::new(&cfg.data_dir)),
        })))
    }

    /// End every open timeline stream (and refuse none: new ones end at
    /// once). Called when the shutdown signal arrives, so graceful shutdown
    /// does not wait on long-lived responses.
    pub fn begin_shutdown(&self) {
        self.shutdown.send_replace(true);
    }

    pub fn lucina(&self) -> Result<&LucinaClient, ApiError> {
        self.lucina.as_ref().ok_or_else(|| {
            ApiError::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "lucina_not_configured",
                "SECRETARY_LUCINA_TOKEN_FILE is not set on the server",
            )
        })
    }
}

/// Access log: method, route template, status, latency, body length and the
/// device id. Never the URI (ids, query), headers, cookies or bodies.
async fn access_log(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| "<unmatched>".to_owned(), |p| p.as_str().to_owned());
    let body_len: u64 = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .unwrap_or(0);
    let start = Instant::now();
    let resp = next.run(req).await;
    let device = resp
        .extensions()
        .get::<DeviceId>()
        .map(|d| d.0.clone())
        .unwrap_or_default();
    tracing::info!(
        method = %method,
        route = %route,
        status = resp.status().as_u16(),
        latency_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        body_len,
        device = %device,
        "request"
    );
    resp
}

fn static_header(name: &'static str, value: &'static str) -> SetResponseHeaderLayer<HeaderValue> {
    SetResponseHeaderLayer::overriding(
        HeaderName::from_static(name),
        HeaderValue::from_static(value),
    )
}

/// The full HTTP surface.
pub fn app(state: AppState) -> Router {
    let mut protected = routes::protected()
        .merge(engines::routes())
        .merge(auth::account_routes())
        .merge(qr_login::routes())
        .merge(assets::routes())
        .merge(tts::routes())
        .merge(voice::routes())
        .merge(calls::routes())
        .merge(timeline::routes())
        .merge(shopping::routes())
        .merge(device::routes())
        .merge(notify::routes::routes())
        .merge(proactive::routes())
        .merge(links::routes())
        .merge(todoist::routes())
        .merge(system_health::routes())
        .merge(system_overview::routes())
        .merge(pokoin_overview::routes())
        .merge(computer::routes())
        .merge(mail::routes())
        .merge(ops::routes())
        .merge(flaws::routes())
        .merge(reach::routes())
        .merge(au::routes())
        .merge(callers::routes())
        .merge(parcels::routes())
        .merge(desk::routes())
        .merge(owner_secrets::routes());
    if state.upstream.is_some() {
        protected = protected.merge(upstream::router());
    }
    let protected = protected.route_layer(middleware::from_fn_with_state(
        state.clone(),
        auth::require_device,
    ));

    let calendar = calendar::routes().route_layer(middleware::from_fn_with_state(
        state.clone(),
        auth::require_device_or_service,
    ));

    let approvals = approvals::routes(state.clone());

    let debug_events = debug_events::routes().route_layer(middleware::from_fn_with_state(
        state.clone(),
        auth::require_device_or_service,
    ));

    let device_events = device::events_routes().route_layer(middleware::from_fn_with_state(
        state.clone(),
        auth::require_device_events,
    ));

    let api = Router::new()
        .merge(routes::public())
        // `/health`, `/status` and `/v1/health/services`, merged here so they
        // answer before the SPA fallback below.
        .merge(health_page::routes())
        .merge(links::public_routes())
        .merge(todoist::public_routes())
        .merge(tasks::routes(state.clone()))
        .merge(calendar)
        .merge(device_events)
        .merge(debug_events)
        .merge(auth::session_routes())
        .merge(auth::owner_routes())
        .merge(qr_login::public_routes())
        .merge(approvals)
        .merge(protected)
        .merge(computer::view_routes())
        .merge(desk::ws_routes())
        .merge(insights::routes(state.clone()))
        .merge(avatar::routes(state.clone()))
        .merge(notify::routes::service_routes(state.clone()))
        .merge(mail::service_routes(state.clone()))
        .merge(monitor::routes(state.clone()))
        .merge(proactive::service_routes(state.clone()))
        .merge(system_health::service_routes(state.clone()))
        .merge(notes::routes(state.clone()))
        .merge(library::routes(state.clone()))
        .merge(models::routes(state.clone()))
        .merge(agents::routes())
        .merge(notebooks::routes())
        // The owner vault for devices that sync it (crate::vault), over the same way to Lucina.
        .merge(vault::routes())
        .route_layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .route_layer(middleware::from_fn(access_log));

    api.fallback(web::fallback)
        .with_state(state)
        .layer(DefaultBodyLimit::max(config::BODY_LIMIT))
        .layer(SetSensitiveRequestHeadersLayer::new([
            header::AUTHORIZATION,
            header::COOKIE,
            header::SET_COOKIE,
            HeaderName::from_static("x-upstream-authorization"),
        ]))
        .layer(CatchPanicLayer::custom(|_| {
            ApiError::internal("internal error").into_response()
        }))
        // `if_not_present`: the web fallback sets WEB_CONTENT_SECURITY_POLICY.
        .layer(SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static("content-security-policy"),
            HeaderValue::from_static(CONTENT_SECURITY_POLICY),
        ))
        .layer(static_header("x-content-type-options", "nosniff"))
        .layer(static_header("referrer-policy", "no-referrer"))
}

/// Resolves on SIGTERM or Ctrl-C.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
    tracing::info!("shutdown signal received; draining");
}

/// Serve `router` on `listener` with peer addresses available to handlers
/// (the login rate limit needs them). Accepted sockets get TCP_NODELAY: the
/// computer live view's and LucinaDesk's WebSockets carry small messages (acks,
/// input) that Nagle plus delayed ACKs would hold for ~40 ms each.
pub async fn serve_on(
    listener: tokio::net::TcpListener,
    router: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    use axum::serve::ListenerExt as _;
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

/// Bind and serve until SIGTERM.
pub async fn serve(cfg: Config) -> anyhow::Result<()> {
    let state = AppState::new(&cfg)?;
    if state.lucina.is_none() {
        tracing::warn!("SECRETARY_LUCINA_TOKEN_FILE not set: /v1 data routes will answer 503");
    }
    if !DeviceStore::new(&cfg.data_dir).path().exists() {
        tracing::warn!(dir = %cfg.data_dir.display(), "no devices.json yet: every request will be 401 until `token issue`");
    }
    if let Some(dir) = &cfg.web_dir {
        if !dir.join("index.html").exists() {
            tracing::warn!(dir = %dir.display(), "SECRETARY_WEB_DIR has no index.html");
        }
    }
    // The dummy Argon2 hash for unknown emails, computed before the first login.
    tokio::task::spawn_blocking(owner::warm_up);
    let listener = tokio::net::TcpListener::bind(cfg.bind).await?;
    tracing::info!(
        addr = %cfg.bind,
        version = VERSION,
        upstream = state.upstream.is_some(),
        web = cfg.web_dir.is_some(),
        trust_proxy = cfg.trust_proxy,
        "secretary-server listening"
    );
    notify::spawn_workers(&state);
    approvals::spawn_sweeper(&state);
    monitor::spawn_sweeper(&state);
    voice_telemetry::spawn_flusher(&state);
    voice_filler::spawn_prewarm(&state);
    if !cfg.calendar_sync_every.is_zero() {
        calendar::spawn_sync_loop(state.clone(), cfg.calendar_sync_every);
    }
    tasks::spawn_sync_loop(state.clone());
    let st = state.clone();
    let shutdown = async move {
        shutdown_signal().await;
        st.begin_shutdown();
    };
    serve_on(listener, app(state), shutdown).await?;
    Ok(())
}
