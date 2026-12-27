//! The Rust Lucina server.
//!
//! - `/api/secretary/*`: identical to Lucina `docs/secretary-api.md` (Node
//!   main plus the shopping v2 and device bridge sections), same bearer token.
//! - `/health`: unauthenticated liveness and shadow-mode report.
//!
//! Shadow mode (the default): the reminder scheduler, Telegram and Discord
//! are off; reminder writes are forwarded to the Node Lucina; Honcho is read
//! only. See `README` in the crate docs of [`config`].

pub mod about;
pub mod act;
pub mod agenda;
pub mod agentd;
pub mod alarm_line;
pub mod api;
pub mod au;
pub mod bitvavo;
pub mod bot_hospital;
pub mod bridges;
pub mod busy_wait;
pub mod callers;
pub mod capabilities;
pub mod card_state;
pub mod chat;
pub mod computer;
pub mod computer_files;
pub mod computer_view;
pub mod config;
pub mod context;
pub mod cua_wire;
pub mod deals;
pub mod decide;
pub mod delegation;
pub mod delivery_monitor;
pub mod desk;
pub mod device;
pub mod discord;
pub mod evaluate;
pub mod facts;
pub mod fake;
pub mod flaws;
pub mod geocode;
pub mod grocery_turn;
pub mod jev_drift;
pub mod jev_route;
pub mod jev_samples;
pub mod jev_yesno;
pub mod jobs;
pub mod juno;
pub mod lan;
pub mod mail;
pub mod model_try;
pub mod notebooks;
pub mod ops;
pub mod otp;
pub mod owner_secrets;
pub mod parcels;
pub mod parity;
pub mod places;
pub mod planner;
pub mod plugins;
pub mod prompter;
pub mod prompts;
pub mod reach;
pub mod reminder_delivery;
pub mod rich;
pub mod secret_keep;
pub mod secret_requests;
pub mod secrets;
pub mod selftest;
pub mod share;
pub mod shopping_mcp_gate;
pub mod surface;
pub mod telegram;
pub mod upstream;
pub mod vault_sync;
pub mod video;
pub mod voice;
pub mod voice_learn;
/// The glue around them (measure, lift, dBFS numbers), also secretary-server's own file.
#[path = "../../secretary-server/src/voice_level.rs"]
pub mod voice_level;
/// The level rules of a recording, the very file secretary-server ships and Verus checks (one source of truth,
/// `crates/secretary-server/src/voice_rules.rs`); lucina-server uses only the level part.
#[path = "../../secretary-server/src/voice_rules.rs"]
// The same allows as secretary-server's own `pub mod voice_rules`: the proofs read plain `if` chains and guarded divisions.
#[allow(
    dead_code,
    clippy::manual_clamp,
    clippy::implicit_saturating_sub,
    clippy::len_zero,
    clippy::manual_checked_ops
)]
pub mod voice_rules;
pub mod voice_thread;
pub mod whatsapp;
pub mod whatsapp_media;

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use lucina_grocery::{Catalog, GroceryRepo};
use lucina_llm::{ChatModel, DeepSeek, UsageTotals};
use lucina_memory::Memory;
use lucina_store::device::DeviceStore;
use lucina_store::recent::RecentChat;
use lucina_store::{JobStore, ReminderStore, TimelineStore};
use lucina_tools::pending::{PendingStore, DEFAULT_TTL};
use lucina_tools::reminder_writer::{LocalWriter, NodeForwarder, ReminderWriter};
use lucina_tools::{Registry, ToolEnv};
use serde_json::Value;

pub use config::{Config, ModelProvider, PlannerMode, WriterKind};

pub type SharedChat = futures_util::future::Shared<
    futures_util::future::BoxFuture<'static, Result<Value, api::ApiError>>,
>;

/// Reports whether the DeepSeek key is available (never the key).
pub type KeyProbe = Box<dyn Fn() -> bool + Send + Sync>;

pub struct Inner {
    pub share: crate::share::ShareRuntime,
    pub cfg: Config,
    /// Whether the model that answers turns runs on this machine (decided from the one wired into `model`).
    pub model_is_local: bool,
    pub timeline: Arc<TimelineStore>,
    /// Self-test and diagnostic turns (crate::selftest), never the owner's timeline.
    pub selftest_timeline: Arc<TimelineStore>,
    pub reminders: Arc<ReminderStore>,
    pub writer: Arc<dyn ReminderWriter>,
    pub jobs: Arc<JobStore>,
    pub device: DeviceStore,
    pub memory: Arc<Memory>,
    pub model: Arc<dyn ChatModel>,
    /// The providers `POST /api/secretary/models/try` can name.
    pub named_models: Arc<model_try::NamedModels>,
    pub usage: Option<Arc<UsageTotals>>,
    /// LS-C036: usage totals of the Qoder CLI free-model backup; `None` when unavailable.
    pub qoder_usage: Option<Arc<UsageTotals>>,
    /// TC-C039: that same backup client, so a picture read by Qoder is counted with the text calls and
    /// guarded by the one credit latch instead of a second client that keeps its own books.
    pub qoder: Option<Arc<lucina_llm::QoderFree>>,
    /// LS-C036: the fallback wrapper (present only when qoder is available and no test override was passed).
    pub fallback: Option<Arc<lucina_llm::FallbackModel>>,
    pub deepseek_has_key: KeyProbe,
    pub grocery: Option<Arc<GroceryRepo>>,
    /// The grocery deals engine (`crate::deals`); `None` without home coordinates.
    pub deals: Option<Arc<lucina_deals::DealsEngine>>,
    /// Coordinates for place blocks (`LUCINA_MAPS_GEOCODE_URL`); `None`: off.
    pub geocoder: Option<Arc<geocode::Geocoder>>,
    pub tool_env: Arc<ToolEnv>,
    pub registry: Arc<Registry>,
    /// The registry for Lucina MCP turns: no owner-only tools (secrets).
    pub mcp_registry: Arc<Registry>,
    /// What a trusted MCP turn is held to: everything but the owner-only tools. A trusted turn of a
    /// caller that is not one of the owner's own apps is a consultation and gets [`Self::mcp_registry`]
    /// instead, so in practice this is the set below without the Agents pair.
    pub trusted_mcp_registry: Arc<Registry>,
    /// A trusted turn of one of the owner's own apps (`LUCINA_MCP_OWNER_CLIENTS`) that is not a
    /// consultation: [`Self::trusted_mcp_registry`] plus his Lucina Agents tools, and nothing else
    /// of the owner-only set.
    pub owner_relay_mcp_registry: Arc<Registry>,
    /// Infisical secrets (`LUCINA_SECRETS_CONFIG`), for tools only.
    pub secrets: Option<Arc<lucina_secrets::SecretStore>>,
    /// Meshy 3D (`LUCINA_MESHY=true`) and its one-tool registry.
    pub meshy: Option<Arc<lucina_meshy::MeshyService>>,
    pub meshy_registry: Option<Arc<Registry>>,
    /// Delegation to Claude, Grok and ChatGPT (`LUCINA_DELEGATE`).
    pub delegator: Option<Arc<lucina_delegate::Delegator>>,
    pub pending: Arc<PendingStore>,
    pub recent: Arc<RecentChat>,
    pub planner: planner::Planner,
    /// secretary-server for the notes, calendar and outfit bridges.
    pub secretary: bridges::Secretary,
    pub bridge_state: bridges::BridgeState,
    pub client_messages: Mutex<HashMap<String, (Instant, SharedChat)>>,
    /// Values the owner put in chat, waiting for "Save as secret" (memory only).
    pub held_secrets: owner_secrets::HeldSecrets,
    /// The owner's queue of secret requests: one card at a time.
    pub secret_requests: Arc<secret_requests::SecretRequests>,
    /// Lucina's own moves of a secret to Infisical, through the local model.
    pub secret_keep: Arc<secret_keep::Keeper>,
    /// The owner's own Add secret cards (`secret_tile`), his queue and a self-test one.
    pub secret_cards: Arc<secret_requests::OwnerCards>,
    /// What she knows about him (crate::about).
    pub about: Arc<about::AboutYou>,
    pub briefings: tokio::sync::Mutex<HashMap<String, api::Briefing>>,
    pub streams: AtomicUsize,
    pub started: Instant,
    pub scheduler_health: Arc<Mutex<lucina_store::scheduler::SchedulerHealth>>,
    /// The Telegram poller (`/health` → `telegram`).
    pub telegram_health: lucina_telegram::poller::SharedHealth,
    /// Node's `recent-telegram-chat.json`, written only while the Telegram bot runs here.
    pub telegram_recent: Arc<RecentChat>,
    /// The Discord message session (`/health` → `discord`).
    pub discord_health: lucina_discord::session::SharedHealth,
    pub hospital_health: Arc<Mutex<bot_hospital::HospitalHealth>>,
    /// Delivery-path alerts (`delivery_monitor`).
    pub monitor: Arc<delivery_monitor::Monitor>,
    /// Background loops checked by `/health`.
    pub supervisor: Arc<delivery_monitor::Supervisor>,
    /// The ops record (`LUCINA_OPS_VAULT_DIR`, crate::ops); `None`: off.
    pub ops: Option<Arc<lucina_ops::Ops>>,
    /// The flaw tracker (crate::flaws); `None`: `LUCINA_FLAWS=off`.
    pub flaws: Option<Arc<lucina_flaws::Flaws>>,
    /// The WhatsApp responder (crate::whatsapp): the allowlist, the seen state and the errors owed to the
    /// owner live here for the whole server, which is why the webhook needs no background loop.
    pub whatsapp: Arc<whatsapp::WhatsAppResponder>,
    /// The Obsidian ingest (`LUCINA_VAULT_INGEST=on`, crate::ops); `None`: off.
    pub ingest: Option<Arc<lucina_vault_ingest::Ingest>>,
    /// The Jev client of the voice fast path when the config sets one (tests); `None`: the shared client.
    pub voice_jev: Option<Arc<lucina_jev::Jev>>,
    /// The `juno_*` tools' bridge to the owner's laptop (crate::juno).
    pub juno: Arc<juno::JunoBridge>,
    /// Voice Learn (`voice_learn`): the vocabulary file, re-read when it changes.
    pub vocab: Arc<lucina_vocab::Watched>,
    /// Serialises the read-modify-write of the vocabulary file.
    pub vocab_write: Mutex<()>,
}

#[derive(Clone)]
pub struct AppState(pub Arc<Inner>);

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl Inner {
    /// The timeline a turn of `session` writes: the owner's, or for a self-test its own
    /// (crate::selftest).
    pub fn timeline_for(&self, session: &str) -> Arc<TimelineStore> {
        if selftest::is_session(session) {
            self.selftest_timeline.clone()
        } else {
            self.timeline.clone()
        }
    }
}

impl AppState {
    /// Wire everything from the config. `model: None` uses the configured provider (DeepSeek by default).
    pub fn build(cfg: Config, model: Option<Arc<dyn ChatModel>>) -> anyhow::Result<Self> {
        let deepseek = Arc::new(DeepSeek::new(cfg.deepseek.clone())?);
        let mistral = Some(Arc::new(DeepSeek::new(cfg.mistral.clone())?)).filter(|m| m.has_key());
        if cfg.model_provider == ModelProvider::Mistral && mistral.is_none() {
            tracing::error!(
                "LUCINA_MODEL_PROVIDER=mistral but Mistral has no key: DeepSeek answers"
            );
        }
        let raffy = Some(Arc::new(DeepSeek::new(cfg.raffy.clone())?)).filter(|m| m.has_key());
        if raffy.is_none() {
            tracing::info!("raffy: no key");
        }
        if cfg.model_provider == ModelProvider::Raffy {
            tracing::error!(
                "LUCINA_MODEL_PROVIDER=raffy does not answer turns: the tailnet llama-server is reached by name, DeepSeek answers"
            );
        }
        // `answering` is the config of the model that really answers (a mistral setting without a key
        // leaves DeepSeek answering): whether that one is local is decided from its base URL.
        let has_test_override = model.is_some();
        // LS-C036: construct the Qoder CLI free-model backup when available.
        let qoder: Option<Arc<lucina_llm::QoderFree>> = if cfg.qoder.is_available() {
            let q = Arc::new(lucina_llm::QoderFree::new(cfg.qoder.clone()));
            tracing::info!(model = %cfg.qoder.active_model_name(), "qoder free fallback: available");
            Some(q)
        } else {
            None
        };
        let qoder_usage: Option<Arc<UsageTotals>> = qoder.as_ref().map(|q| q.usage.clone());
        let (model, usage, has_key, answering): (
            Arc<dyn ChatModel>,
            Option<Arc<UsageTotals>>,
            KeyProbe,
            &lucina_llm::DeepSeekConfig,
        ) = match (
            model,
            mistral
                .clone()
                .filter(|_| cfg.model_provider == ModelProvider::Mistral),
        ) {
            (Some(m), _) => (m, None, Box::new(|| true), cfg.active_model()),
            (None, Some(m)) => {
                let usage = m.usage.clone();
                let probe = m.clone();
                (
                    m,
                    Some(usage),
                    Box::new(move || probe.has_key()),
                    &cfg.mistral,
                )
            }
            (None, None) => {
                let usage = deepseek.usage.clone();
                let probe = deepseek.clone();
                (
                    deepseek.clone(),
                    Some(usage),
                    Box::new(move || probe.has_key()),
                    &cfg.deepseek,
                )
            }
        };
        let model_is_local = lucina_llm::host_is_loopback(&answering.base_url);
        // The model is a sink: every prompt and reply goes through the redactor.
        let model: Arc<dyn ChatModel> = Arc::new(secrets::RedactingModel(model));
        // A local model that answers 503 "GPU is busy" is asked again for a bounded time, never past the turn
        // (a remote model, other errors and a stream that has begun are left alone).
        let model: Arc<dyn ChatModel> = Arc::new(busy_wait::BusyWaitModel::new(
            model,
            model_is_local,
            busy_wait::bound_for(cfg.model_busy_wait, cfg.turn_deadline),
        ));
        // LS-C036: wrap in FallbackModel when qoder is available and no test override was passed.
        // The backup's RedactingModel ensures no secret can reach qodercli.
        let fallback: Option<Arc<lucina_llm::FallbackModel>> =
            match qoder.as_ref().filter(|_| !has_test_override) {
                Some(q) => {
                    let backup: Arc<dyn ChatModel> =
                        Arc::new(secrets::RedactingModel(q.clone() as Arc<dyn ChatModel>));
                    let fb = Arc::new(lucina_llm::FallbackModel::new(
                        model.clone(),
                        backup,
                        cfg.active_model().model.clone(),
                        "qoder-free".into(),
                    ));
                    Some(fb)
                }
                None => None,
            };
        let model: Arc<dyn ChatModel> = if let Some(ref fb) = fallback {
            fb.clone() as Arc<dyn ChatModel>
        } else {
            model
        };
        let named_models = model_try::NamedModels {
            deepseek: Arc::new(secrets::RedactingModel(deepseek)),
            mistral: mistral.map(|m| Arc::new(secrets::RedactingModel(m)) as Arc<dyn ChatModel>),
            raffy: raffy.map(|m| Arc::new(secrets::RedactingModel(m)) as Arc<dyn ChatModel>),
            qoder: qoder.as_ref().map(|q| {
                Arc::new(secrets::RedactingModel(q.clone() as Arc<dyn ChatModel>))
                    as Arc<dyn ChatModel>
            }),
        };
        let known = secrets::register_bootstrap(&cfg);
        tracing::info!(
            known,
            "redactor: bootstrap credentials registered (digests only)"
        );
        let secret_store = secrets::open_store(&cfg);
        let timeline = Arc::new(TimelineStore::new(
            &cfg.timeline_path,
            cfg.timeline_max_bytes,
            cfg.timeline_enabled,
        ));
        let selftest_timeline = Arc::new(TimelineStore::new(
            cfg.timeline_path.with_file_name(selftest::TIMELINE_FILE),
            cfg.timeline_max_bytes,
            cfg.timeline_enabled,
        ));
        let reminders = Arc::new(ReminderStore::new(
            &cfg.reminders_path,
            cfg.reminder_max_stored,
        ));
        let writer: Arc<dyn ReminderWriter> = match cfg.reminders_writer {
            WriterKind::Local => Arc::new(LocalWriter(reminders.clone())),
            WriterKind::Node => Arc::new(NodeForwarder::new(&cfg.node_url, cfg.node_token.clone())),
        };
        let grocery = match connect_grocery(&cfg)? {
            Some(repo) => {
                // New custom shopping items are named in it/en/da by one model call
                // (DeepSeek; LUCINA_SHOPPING_TRANSLATE=off turns it off).
                let namer_model = model.clone();
                let namer: lucina_grocery::Namer = Arc::new(move |system: String, user: String| {
                    let m = namer_model.clone();
                    Box::pin(async move {
                        m.complete(lucina_llm::ChatRequest {
                            messages: vec![
                                lucina_llm::Message::system(system),
                                lucina_llm::Message::user(user),
                            ],
                            temperature: Some(0.1),
                            purpose: "shopping-item-names",
                            ..lucina_llm::ChatRequest::default()
                        })
                        .await
                        .map_err(|e| tracing::warn!(error = %e, "shopping item naming failed"))
                        .ok()
                        .map(|r| r.message.text().to_owned())
                    })
                });
                Some(Arc::new(repo.with_namer(namer)))
            }
            None => None,
        };
        let memory = Arc::new(Memory::new(cfg.memory_mode, cfg.honcho.clone())?);
        let ops = ops::open(&cfg.ops, cfg.time_zone, cfg.memory_mode, &cfg.honcho);
        let ingest = ops::open_ingest(&cfg.ops, cfg.time_zone, ops.as_ref());
        let mut env = ToolEnv::new(&cfg.data_dir, cfg.time_zone);
        let juno = Arc::new(juno::JunoBridge::new());
        if cfg.juno_tools {
            env.juno = Some(juno.clone());
        }
        env.ops = ops.clone();
        let flaws = flaws::open(&cfg.flaws);
        env.flaws = flaws.clone();
        env.parcels = parcels::open(&cfg.parcels, cfg.time_zone);
        // Messages to Claude, Grok and Lucina Agents (crate::reach); the sink is set below.
        env.reach = reach::build(&cfg.data_dir, ops.clone());
        env.reminders = Some(reminders.clone());
        env.reminder_writer = Some(writer.clone());
        env.reminders_enabled = cfg.reminders_enabled;
        env.reminder_default_hour = cfg.reminder_default_hour;
        env.reminder_default_minute = cfg.reminder_default_minute;
        env.owner_chat_id = cfg.owner_chat_id.clone();
        env.owner_peer_id = cfg.owner_peer_id.clone();
        env.persona = cfg.persona.clone();
        env.grocery = grocery.clone();
        env.grocery_user_id = cfg.grocery_user_id.clone();
        env.endpoints = cfg.endpoints.clone();
        env.default_location = cfg.default_location.clone();
        env.nominatim_email = cfg.nominatim_email.clone();
        env.presence_dir = cfg.presence_dir.clone();
        env.presence_max_age = cfg.presence_max_age;
        env.secretary_url = cfg.secretary_url.clone();
        env.secretary_service_token_file = cfg.secretary_service_token_file.clone();
        env.secrets = secret_store.clone();
        env.au_url = cfg.au_enabled.then(|| cfg.au_url.clone());
        env.callers_public_url = cfg
            .callers_public_url
            .clone()
            .filter(|_| cfg.callers_enabled);
        env.callers = cfg.callers_enabled.then(|| {
            Arc::new(lucina_tools::tools::callers::CallerStore::in_data_dir(
                &cfg.data_dir,
            ))
        });
        // Instagram / Pixiv plugin services (loopback; gateway secrets are read per call).
        {
            let (c, p) = (&cfg.plugins, &mut env.plugins);
            if let Some(v) = &c.instagram_url {
                p.instagram.url = v.clone();
            }
            if let Some(v) = &c.instagram_secret_file {
                p.instagram.secret_file = v.clone();
            }
            if let Some(v) = &c.pixiv_url {
                p.pixiv.url = v.clone();
            }
            if let Some(v) = &c.pixiv_secret_file {
                p.pixiv.secret_file = v.clone();
            }
            if let Some(v) = &c.public_url {
                p.public_url = v.trim_end_matches('/').to_owned();
                // Plain-text image lines (Telegram) link to the apps' public API.
                lucina_store::rich::set_public_base(v);
            }
        }
        // Voice memos (lucina-memo on this host): on when its service token is readable.
        let memo_token = std::env::var("LUCINA_MEMO_SERVICE_TOKEN_FILE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| std::path::Path::new(&h).join(".config/lucina-memo/service.token"))
            })
            .filter(|p| p.is_file());
        if let Some(token) = memo_token {
            env.memo_url = Some(
                std::env::var("LUCINA_MEMO_URL").unwrap_or_else(|_| "http://127.0.0.1:8795".into()),
            );
            env.memo_token_file = Some(token);
        }
        // Crash reports (lucina-diagnostics on this host): on when its service token is readable.
        let diagnostics_token = std::env::var("LUCINA_DIAGNOSTICS_SERVICE_TOKEN_FILE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var("HOME").ok().map(|h| {
                    std::path::Path::new(&h).join(".config/lucina-diagnostics/service.token")
                })
            })
            .filter(|p| p.is_file());
        if let Some(token) = diagnostics_token {
            env.diagnostics_url = Some(
                std::env::var("LUCINA_DIAGNOSTICS_URL")
                    .unwrap_or_else(|_| "http://127.0.0.1:8794".into()),
            );
            env.diagnostics_token_file = Some(token);
        }
        // Lucina's own Google Drive: only with a grant (`lucina google-auth drive`).
        if cfg.drive_enabled {
            match lucina_tools::google::Drive::open(
                env.http.clone(),
                lucina_tools::google::GoogleEndpoints::default(),
                &cfg.google_client_file,
                &cfg.drive_token_file,
            ) {
                Ok(d) => {
                    tracing::info!(account = d.account(), "Google Drive connected");
                    env.drive = Some(Arc::new(d));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "LUCINA_DRIVE is on but Drive is not usable: tool skipped")
                }
            }
        }
        // Owner approvals: on when secretary-server, the service token and the pinned grant key are all there.
        let approvals = match lucina_approvals::Approvals::new(cfg.approvals.clone()) {
            Ok(a) => {
                tracing::info!("owner approvals: ready (secrets guard for MCP, root_exec)");
                Some(Arc::new(a))
            }
            Err(e) => {
                tracing::info!(reason = %e, "owner approvals: off");
                None
            }
        };
        env.approvals = approvals.clone();
        let env_http = env.http.clone();
        let jobs = Arc::new(
            JobStore::new(&cfg.jobs_path).with_node_file(Some(cfg.node_jobs_path.clone())),
        );
        let meshy = cfg.meshy.enabled.then(|| {
            // The key: a secret reference (`meshy.api_key` in secrets.toml) when the
            // secrets skill has one, else MESHY_API_KEY_FILE.
            let key: Arc<dyn lucina_meshy::key::KeySource> = match secret_store
                .as_ref()
                .and_then(|s| s.reference("meshy.api_key").map(|r| (s.clone(), r)))
            {
                Some((store, reference)) => {
                    Arc::new(lucina_meshy::key::SecretRefKey::new(store, reference))
                }
                None => Arc::new(lucina_meshy::key::FileKey::new(cfg.meshy.key_file.clone())),
            };
            Arc::new(lucina_meshy::MeshyService::new(
                cfg.meshy.clone(),
                key,
                jobs.clone(),
                timeline.clone(),
            ))
        });
        // The judge and summaries use the redacting model: nothing secret
        // reaches DeepSeek either.
        let delegator = delegation::build(
            &cfg,
            model.clone(),
            env_http.clone(),
            secret_store.clone(),
            timeline.clone(),
            selftest_timeline.clone(),
            named_models.mistral.clone(),
        );
        env.delegator = delegator.clone();
        // LS-C030: the WhatsApp responder and the Telegram health are built here —
        // before the tool environment is frozen and before any registry — so the
        // owner's `whatsapp` / `telegram` tools can be attached to `env`, registered
        // in the owner registry, and gated out of every MCP registry like the other
        // owner-only tools.
        let telegram_health: lucina_telegram::poller::SharedHealth = Default::default();
        // Built once, before `AppState` exists: the responder needs no loop, only
        // state that outlives one webhook — hence the notifier holding the parts it
        // uses instead of the whole state.
        let whatsapp = Arc::new(whatsapp::WhatsAppResponder::live(
            &cfg.whatsapp,
            &cfg.act,
            flaws.clone(),
            Arc::new(whatsapp::ServerOwnerNotifier {
                timeline: timeline.clone(),
                secretary: bridges::Secretary {
                    http: env_http.clone(),
                    url: cfg.secretary_url.clone(),
                    token_file: cfg.secretary_service_token_file.clone(),
                },
                app_notify: cfg.app_notify,
            }),
        ));
        if cfg.whatsapp.enabled {
            env.whatsapp = Some(Arc::new(whatsapp::ServerWhatsAppBridge::new(
                whatsapp.clone(),
                timeline.clone(),
            )));
        }
        if let Some(token) = cfg.telegram_token.clone() {
            let owner_chat_id = cfg
                .telegram
                .operator_chat_id
                .clone()
                .or_else(|| cfg.owner_chat_id.clone());
            env.telegram = Some(Arc::new(telegram::tool_bridge::ServerTelegramBridge::new(
                lucina_telegram::BotApi::new(token),
                owner_chat_id,
                cfg.telegram.allowed_chat_ids.len(),
                telegram_health.clone(),
                timeline.clone(),
                cfg.telegram.enabled,
            )));
        }
        let mut registry = Registry::builtin(&cfg.tools);
        if !cfg.au_enabled {
            registry = registry.without(lucina_tools::tools::au::NAMES);
        }
        if !cfg.callers_enabled {
            registry = registry.without(lucina_tools::tools::callers::NAMES);
        }
        if delegator.is_none() {
            registry = registry.without(lucina_tools::tools::delegate::DELEGATION_TOOLS);
        }
        if env.reach.is_none() {
            registry = registry.without(lucina_tools::tools::reach::REACH_TOOLS);
        }
        if env.drive.is_some() && cfg.tools.allows("drive") {
            registry
                .register(Arc::new(lucina_tools::tools::drive::DriveTool))
                .expect("drive tool registers");
        }
        // Web search (SearXNG) and page reading in her tool loop (Hermes web tools port).
        if cfg.tools.allows("web_search") {
            let base = std::env::var("LUCINA_SEARXNG_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:8080".to_owned());
            registry
                .register(Arc::new(lucina_tools::tools::web::WebSearchTool { base }))
                .expect("web_search registers");
        }
        if cfg.tools.allows("web_extract") {
            registry
                .register(Arc::new(lucina_tools::tools::web::WebExtractTool {
                    allow_loopback: false,
                }))
                .expect("web_extract registers");
        }
        if cfg.tools.allows("resolve_source") {
            registry
                .register(Arc::new(
                    lucina_tools::tools::sources::ResolveSourceTool::default(),
                ))
                .expect("resolve_source registers");
        }
        // The house facts sheet (§3-e): machines, runtimes, gateways, GPU budget,
        // boundaries — read-only, and the owner's own house (F6: `NO_MCP_TOOLS`).
        // The file is host config the owner writes himself, and the installer seeds
        // nothing (N1, N6). The constructor is handed `cfg.data_dir` — the same directory
        // the refresh and every other state file of this server resolve against — and it
        // applies `LUCINA_HOUSE_FACTS_DIR` itself, through the one function, so the sheet
        // the agent reads is the sheet the refresh writes (N8). (P13: that resolution is
        // inside the constructor, because a caller that could set `dir` directly was the bug.)
        if cfg.tools.allows("house_facts") {
            registry
                .register(Arc::new(
                    lucina_tools::tools::house::HouseFactsTool::for_data_dir(&cfg.data_dir),
                ))
                .expect("house_facts registers");
        }
        // Lucina's own computers (LUCINA_COMPUTER_USE_ENABLED=true, crate lucina_computer_use).
        // The Jev engine there words its typing and answers with her text model.
        lucina_computer_use::jev_drive::set_text_model(model.clone());
        if std::env::var("LUCINA_COMPUTER_USE_ENABLED").as_deref() == Ok("true")
            && cfg.tools.allows("computer")
        {
            registry
                .register(Arc::new(lucina_tools::tools::computer::ComputerTool))
                .expect("computer tool registers");
            // Lucinet on her PC (tetris), driven straight over its own socket.
            registry
                .register(Arc::new(lucina_tools::tools::browser::BrowserTool))
                .expect("browser tool registers");
        }
        // The ops record: owner channels and MCP turns alike (every agent reports).
        if env.ops.is_some() && cfg.tools.allows("ops") {
            registry
                .register(Arc::new(lucina_tools::tools::ops::OpsTool))
                .expect("ops tool registers");
        }
        // The flaw tracker: owner's turns only (OWNER_ONLY_TOOLS), since a report can start an agent.
        if env.flaws.is_some() && cfg.tools.allows("flaw") {
            registry
                .register(Arc::new(lucina_tools::tools::flaw::FlawTool))
                .expect("flaw tool registers");
        }
        // Parcel tracking: owner's turns only (OWNER_ONLY_TOOLS).
        if env.parcels.is_some() && cfg.tools.allows("parcel") {
            registry
                .register(Arc::new(lucina_tools::tools::parcels::ParcelTool))
                .expect("parcel tool registers");
        }
        // Root commands after the owner's approval of the exact commands (crate lucina_approvals).
        if approvals.is_some() && cfg.tools.allows("root_exec") {
            registry
                .register(Arc::new(lucina_tools::tools::root_exec::RootExecTool))
                .expect("root_exec tool registers");
        }
        let meshy_registry = meshy.as_ref().map(|svc| {
            let tool = Arc::new(lucina_tools::tools::meshy::MeshyTool::new(svc.clone()));
            if cfg.tools.allows("meshy") {
                registry
                    .register(tool.clone())
                    .expect("meshy tool registers");
            }
            let mut only = Registry::new();
            only.register(tool).expect("meshy tool registers");
            Arc::new(only)
        });
        // LS-C030: the owner's messaging tools, registered before the MCP
        // registries are built so OWNER_ONLY_TOOLS / NO_MCP_TOOLS exclude them.
        if env.whatsapp.is_some() && cfg.tools.allows("whatsapp") {
            registry
                .register(Arc::new(lucina_tools::tools::whatsapp::WhatsAppTool))
                .expect("whatsapp tool registers");
        }
        if env.telegram.is_some() && cfg.tools.allows("telegram") {
            registry
                .register(Arc::new(lucina_tools::tools::telegram::TelegramTool))
                .expect("telegram tool registers");
        }
        // MCP turns: no owner-only tools and no delegation, ever.
        let mcp_registry = Arc::new(registry.without(lucina_tools::NO_MCP_TOOLS));
        let trusted_mcp_registry = Arc::new(registry.without(lucina_tools::OWNER_ONLY_TOOLS));
        // A trusted turn of one of the owner's own apps is his own voice, so it also gets his Lucina
        // Agents pair: the same exclusions minus those two names. Agents keep both registries above.
        let owner_relay_mcp_registry =
            Arc::new(registry.without(&lucina_tools::trusted_mcp_owner_only()));
        // "Enter the secret for this": Lucina's own way to ask, by name. Owner turns only, so added
        // after the MCP registries (agents have secretary-mcp's `secret_request`).
        let secret_requests = Arc::new(secret_requests::SecretRequests::new(
            &cfg.data_dir,
            timeline.clone(),
            bridges::Secretary {
                http: env_http.clone(),
                url: cfg.secretary_url.clone(),
                token_file: cfg.secretary_service_token_file.clone(),
            },
        ));
        let about = Arc::new(about::AboutYou::new(&cfg.data_dir, cfg.about.clone()));
        let secret_cards = Arc::new(secret_requests::OwnerCards {
            owner: secret_requests.clone(),
            selftest: Arc::new(secret_requests::SecretRequests::new(
                &cfg.data_dir.join("selftest-secret-cards"),
                selftest_timeline.clone(),
                bridges::Secretary {
                    http: env_http.clone(),
                    url: None,
                    token_file: None,
                },
            )),
            default_project: cfg.secret_keep.default_project.clone(),
            default_environment: cfg.secret_keep.default_environment.clone(),
        });
        let secret_keep = Arc::new(secret_keep::Keeper::new(
            &cfg.data_dir,
            cfg.secret_keep.clone(),
            timeline.clone(),
            bridges::Secretary {
                http: env_http.clone(),
                url: cfg.secretary_url.clone(),
                token_file: cfg.secretary_service_token_file.clone(),
            },
        ));
        if cfg.tools.allows("secret_request") {
            registry
                .register(Arc::new(
                    lucina_tools::tools::secret_request::SecretRequestTool {
                        asker: secret_requests.clone(),
                    },
                ))
                .expect("secret_request registers");
        }
        if cfg.about.enabled && cfg.tools.allows("about_me") {
            registry
                .register(Arc::new(lucina_tools::tools::about_me::AboutMeTool {
                    memory: about.clone(),
                }))
                .expect("about_me registers");
        }
        if cfg.tools.allows("secret_tile") {
            registry
                .register(Arc::new(lucina_tools::tools::secret_tile::SecretCardTool {
                    opener: secret_cards.clone(),
                }))
                .expect("secret_tile registers");
        }
        if cfg.secret_keep.enabled && cfg.tools.allows("secret_keep") {
            registry
                .register(Arc::new(lucina_tools::tools::secret_keep::SecretKeepTool {
                    keeper: secret_keep.clone(),
                }))
                .expect("secret_keep registers");
            registry
                .register(Arc::new(lucina_tools::tools::secret_keep::SecretScanTool {
                    keeper: secret_keep.clone(),
                }))
                .expect("secret_scan registers");
            registry
                .register(Arc::new(
                    lucina_tools::tools::secret_keep::SecretProjectTool {
                        keeper: secret_keep.clone(),
                    },
                ))
                .expect("secret_project registers");
        }
        // Juno, the owner's laptop (LUCINA_JUNO_TOOLS): owner turns only, so added after the MCP registries.
        if cfg.juno_tools {
            for tool in lucina_tools::tools::juno::all() {
                if cfg.tools.allows(tool.name()) {
                    registry.register(tool).expect("juno tools register");
                }
            }
        }
        // The owner's shared files: owner turns only, so added after the MCP registries.
        let share = crate::share::ShareRuntime::new(&cfg.share);
        // A picture copy a killed run left in the data directory goes now, not at the next picture read:
        // `Drop` never ran for the run that made it, and these are the owner's picture bytes (finding 9).
        crate::share::vision::sweep_picture_copies(&cfg.data_dir);
        for tool in crate::share::tools::all(share.memory.clone()) {
            registry.register(tool).expect("attachment tools register");
        }
        let registry = Arc::new(registry);
        let prompts = prompts::Prompts::load(&cfg);
        let deals = deals::engine(&cfg, grocery.clone());
        let geocoder = cfg
            .maps_geocode
            .clone()
            .map(|c| Arc::new(geocode::Geocoder::new(c)));
        let inner = Inner {
            model_is_local,
            geocoder,
            share,
            timeline,
            selftest_timeline,
            reminders,
            writer,
            jobs,
            meshy,
            meshy_registry,
            device: DeviceStore::new(
                &cfg.data_dir,
                cfg.device_retention_days,
                cfg.device_command_ttl_ms,
                cfg.device_reachable_minutes,
            ),
            memory,
            planner: planner::Planner {
                model: model.clone(),
                prompts,
            },
            model,
            named_models: Arc::new(named_models),
            usage,
            qoder_usage,
            qoder,
            fallback,
            deepseek_has_key: has_key,
            grocery,
            deals,
            tool_env: Arc::new(env),
            registry,
            mcp_registry,
            trusted_mcp_registry,
            owner_relay_mcp_registry,
            secrets: secret_store,
            delegator,
            pending: Arc::new(PendingStore::file(
                cfg.data_dir.join("lucina-rs/pending-actions.json"),
                DEFAULT_TTL,
            )),
            recent: {
                let recent = RecentChat::new(Some(cfg.data_dir.join("lucina-rs/recent-chat.json")));
                if let Some(seed) = &cfg.recent_seed_path {
                    let n = recent.seed_from(seed, "secretary_");
                    if n > 0 {
                        tracing::info!(sessions = n, "recent turns seeded from the Node buffer");
                    }
                }
                Arc::new(recent)
            },
            secretary: bridges::Secretary {
                http: env_http.clone(),
                url: cfg.secretary_url.clone(),
                token_file: cfg.secretary_service_token_file.clone(),
            },
            bridge_state: bridges::BridgeState::default(),
            client_messages: Mutex::new(HashMap::new()),
            held_secrets: owner_secrets::HeldSecrets::default(),
            secret_requests,
            secret_cards,
            about,
            secret_keep,
            briefings: tokio::sync::Mutex::new(HashMap::new()),
            streams: AtomicUsize::new(0),
            started: Instant::now(),
            monitor: Arc::new(delivery_monitor::Monitor::new(
                cfg.delivery_alert_after,
                cfg.data_dir.join("lucina-rs").join("delivery-monitor.json"),
            )),
            supervisor: Arc::default(),
            ops,
            flaws,
            whatsapp,
            ingest,
            juno,
            voice_jev: cfg
                .voice_jev
                .clone()
                .map(|c| Arc::new(lucina_jev::Jev::new(c))),
            vocab: Arc::new(lucina_vocab::Watched::new(cfg.vocab_path.clone())),
            vocab_write: Mutex::new(()),
            hospital_health: Arc::new(Mutex::new(bot_hospital::HospitalHealth {
                enabled: cfg.hospital.enabled && cfg.hospital.daily_audit_enabled,
                ..Default::default()
            })),
            scheduler_health: Arc::new(Mutex::new(lucina_store::scheduler::SchedulerHealth {
                enabled: cfg.scheduler && cfg.reminders_writer == WriterKind::Local,
                ..Default::default()
            })),
            telegram_health,
            telegram_recent: Arc::new(RecentChat::new(Some(cfg.telegram.recent_path.clone()))),
            discord_health: Arc::new(Mutex::new(lucina_discord::session::SessionHealth {
                state: "off".into(),
                ..Default::default()
            })),
            cfg,
        };
        if let Some(r) = &inner.tool_env.reach {
            r.set_sink(Arc::new(reach::ServerSink {
                timeline: inner.timeline.clone(),
                selftest_timeline: inner.selftest_timeline.clone(),
                recent: inner.recent.clone(),
            }));
        }
        let app = Self(Arc::new(inner));
        // Risky Juno calls file decisions with the server.
        app.juno.attach(Arc::downgrade(&app.0));
        Ok(app)
    }

    /// Replace the deals engine (tests: fixtures and a fixed clock). Only
    /// before the state is shared. Juno holds a `Weak` to the state from construction on, which
    /// `Arc::get_mut` refuses (every deals test failed since 4 Nov 2026): the state is taken out
    /// whole and Juno attached again.
    pub fn with_deals(self, engine: Option<Arc<lucina_deals::DealsEngine>>) -> Self {
        let Ok(mut inner) = Arc::try_unwrap(self.0) else {
            panic!("with_deals before the state is shared");
        };
        inner.deals = engine;
        let app = Self(Arc::new(inner));
        app.juno.attach(Arc::downgrade(&app.0));
        app
    }

    /// `LUCINA_TELEGRAM_ENABLED=true` and a Lucina bot token.
    pub fn telegram_active(&self) -> bool {
        self.cfg.telegram.enabled && self.cfg.telegram_token.is_some()
    }

    /// `LUCINA_DISCORD_ENABLED=true` and a Lucina Discord bot token.
    pub fn discord_active(&self) -> bool {
        self.cfg.discord.enabled && self.cfg.discord_token.is_some()
    }

    /// The Discord message session (`LUCINA_DISCORD_ENABLED=true`); `None`
    /// when off. It closes the session and releases its lease when
    /// `shutdown` turns true: await the handle before exiting.
    pub fn spawn_discord(
        &self,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if !self.cfg.discord.enabled {
            return None;
        }
        let Some(token) = self.cfg.discord_token.clone() else {
            tracing::warn!("LUCINA_DISCORD_ENABLED=true but no Lucina Discord token (DISCORD_BOT_TOKEN_LUCINA or LUCINA_DISCORD_TOKEN_FILE): Discord stays off");
            return None;
        };
        match discord::spawn(self, token, shutdown) {
            Ok(handle) => Some(handle),
            Err(e) => {
                tracing::error!(error = %e, "discord message session not started");
                None
            }
        }
    }

    /// The Telegram bot's poller (`LUCINA_TELEGRAM_ENABLED=true`); `None`
    /// when off. It releases its lease when `shutdown` turns true: await
    /// the handle before exiting.
    pub fn spawn_telegram(
        &self,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if !self.cfg.telegram.enabled {
            return None;
        }
        let Some(token) = self.cfg.telegram_token.clone() else {
            tracing::warn!("LUCINA_TELEGRAM_ENABLED=true but no Lucina bot token (TELEGRAM_BOT_TOKEN_LUCINA or LUCINA_TELEGRAM_TOKEN_FILE): Telegram stays off");
            return None;
        };
        match telegram::spawn(self, lucina_telegram::BotApi::new(token), shutdown) {
            Ok(handle) => Some(handle),
            Err(e) => {
                tracing::error!(error = %e, "telegram poller not started");
                None
            }
        }
    }

    /// Background tasks: the grocery deal watch when `GROCERY_OFFER_WATCH_ENABLED=true`,
    /// the reminder scheduler only when `LUCINA_SCHEDULER=true`.
    pub fn spawn_background(&self) {
        // Notebooks: open the store and resume unfinished ingest, insights and podcasts.
        crate::notebooks::start(self);
        // A shopping drive that reaches the checkout asks the owner (decision + app notification).
        let st = self.clone();
        lucina_computer_use::jev_drive::set_handover_sink(Arc::new(move |h| {
            let st = st.clone();
            tokio::spawn(async move { crate::computer::hand_over(&st, h).await });
        }));
        // Learn every value in Lucina's Infisical folder, so the redactor
        // masks a secret even before a tool first uses it.
        if let Some(store) = self.secrets.clone() {
            if store.config().redaction.preload {
                tokio::spawn(async move {
                    match store.preload_redaction().await {
                        Ok(n) => tracing::info!(
                            secrets = n,
                            "redactor: Infisical folder preloaded (digests only)"
                        ),
                        Err(e) => tracing::warn!(error = %e, "redactor: Infisical preload failed"),
                    }
                });
            }
        }
        // Caller screening: tellows' Scorelist refresh and the rejected-calls digest.
        if let Some(h) = callers::spawn(self) {
            self.supervisor.watch("callers", h);
        }
        // The grocery deal watch has its own switch (GROCERY_OFFER_WATCH_ENABLED).
        if let Some(h) = deals::spawn_watch(self) {
            self.supervisor.watch("deal watch", h);
        }
        if let Some(h) = bot_hospital::spawn(
            self,
            Arc::new(bot_hospital::Hospital {
                cfg: self.cfg.hospital.clone(),
                http: reqwest::Client::new(),
                health: self.hospital_health.clone(),
            }),
        ) {
            self.supervisor.watch("bot hospital", h);
        }
        self.supervisor
            .watch("delivery monitor", delivery_monitor::spawn(self));
        if let Some(h) = ops::spawn(self) {
            self.supervisor.watch("ops record", h);
        }
        if let Some(h) = ops::spawn_ingest(self) {
            self.supervisor.watch("vault ingest", h);
        }
        if let Some(h) = flaws::spawn(self) {
            self.supervisor.watch("flaw tracker", h);
        }
        if let Some(h) = parcels::spawn(self) {
            self.supervisor.watch("parcel tracker", h);
        }
        if let Some(h) = about::spawn(self) {
            self.supervisor.watch("about you", h);
        }
        // The WhatsApp responder has no loop: Waydroid posts each notification it hears to
        // `POST /api/secretary/whatsapp/webhook` (crate::whatsapp::route).
        if let Some(h) = secret_keep::spawn(self) {
            self.supervisor.watch("secret keep", h);
        }
        if self.cfg.scheduler {
            if self.cfg.reminders_writer == WriterKind::Node {
                tracing::warn!("LUCINA_SCHEDULER=true ignored: reminders.json is owned by the Node Lucina (LUCINA_REMINDERS_WRITER=node)");
                return;
            }
            let timeline = lucina_store::scheduler::TimelineSink {
                timeline: self.timeline.clone(),
                owner_chat_id: self.cfg.owner_chat_id.clone().unwrap_or_default(),
                owner_peer_id: self.cfg.owner_peer_id.clone(),
            };
            let sink: Arc<dyn lucina_store::scheduler::ReminderSink> =
                if let Some(token) = &self.cfg.telegram_token {
                    Arc::new(reminder_delivery::TelegramReminderSink {
                        bot: lucina_telegram::BotApi::new(token.clone()),
                        runtime: tokio::runtime::Handle::current(),
                        recent: self.recent.clone(),
                        // With the bot here, deliveries join the chat's turns (Node's buffer).
                        telegram_recent: self
                            .telegram_active()
                            .then(|| (self.telegram_recent.clone(), self.telegram_health.clone())),
                        timeline,
                        secretary: self.secretary.clone(),
                        app_notify: self.cfg.app_notify,
                    })
                } else {
                    tracing::warn!(
                    "reminder scheduler has no Lucina Telegram token; using timeline-only delivery"
                );
                    Arc::new(timeline)
                };
            let handle = lucina_store::scheduler::spawn(
                self.reminders.clone(),
                sink,
                self.cfg.persona.clone(),
                self.cfg.scheduler_poll,
                self.cfg.scheduler_initial_delay,
                self.scheduler_health.clone(),
            );
            self.supervisor.watch("reminder scheduler", handle);
        }
    }
}

/// The grocery repository (`GROCERY_DATABASE_URL`), connected lazily; `None` without one.
pub fn connect_grocery(cfg: &Config) -> anyhow::Result<Option<GroceryRepo>> {
    let Some(url) = &cfg.grocery_database_url else {
        return Ok(None);
    };
    let catalog = Catalog::from_paths(Catalog::default_paths(
        cfg.shopping_catalog_path.clone(),
        &cfg.data_dir,
    ));
    Ok(Some(GroceryRepo::connect_lazy(url, catalog)?))
}

/// The full router.
pub fn app(state: AppState) -> axum::Router {
    api::router(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// LS-C030: with both bridges live, the owner registry gets `whatsapp` and `telegram`,
    /// and every MCP registry excludes them (OWNER_ONLY_TOOLS / NO_MCP_TOOLS).
    #[tokio::test]
    async fn messaging_tools_are_owner_only_in_every_mcp_registry() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::for_data_dir(dir.path());
        cfg.tools = lucina_tools::ToolSelection::All;
        cfg.whatsapp.enabled = true;
        cfg.telegram.enabled = true;
        cfg.telegram_token = Some("123:TEST".into());
        let st = AppState::build(cfg, None).unwrap();

        for name in ["whatsapp", "telegram"] {
            assert!(st.registry.get(name).is_some(), "{name} is an owner tool");
            assert!(
                st.mcp_registry.get(name).is_none(),
                "{name} leaks into mcp_registry"
            );
            assert!(
                st.trusted_mcp_registry.get(name).is_none(),
                "{name} leaks into trusted_mcp_registry"
            );
            assert!(
                st.owner_relay_mcp_registry.get(name).is_none(),
                "{name} leaks into owner_relay_mcp_registry"
            );
        }

        // TC-C041: `resolve_source` is guarded differently, on purpose, and this is the
        // assert that fails if either half of the decision moves. It is out of
        // `mcp_registry`, the surface a foreign MCP caller reaches. It is *in*
        // `trusted_mcp_registry` and `owner_relay_mcp_registry`: those two are Lucina's
        // own processes, and the tool's value is a link resolving to a licence fact for
        // the pieces that run there. `NO_MCP_TOOLS` (`lucina-tools/src/lib.rs`) is the
        // list, and the line above `mcp_registry` in `AppState::build` is the only place
        // it is applied — so a change to `OWNER_ONLY_TOOLS` cannot quietly widen the
        // guarded surface, and a change to this registration cannot quietly narrow it.
        assert!(
            st.registry.get("resolve_source").is_some(),
            "resolve_source is an owner tool"
        );
        assert!(
            st.mcp_registry.get("resolve_source").is_none(),
            "resolve_source leaks into mcp_registry"
        );
        assert!(
            st.trusted_mcp_registry.get("resolve_source").is_some(),
            "resolve_source is held by trusted_mcp_registry on purpose"
        );
        assert!(
            st.owner_relay_mcp_registry.get("resolve_source").is_some(),
            "resolve_source is held by owner_relay_mcp_registry on purpose"
        );
    }

    /// Without a live bridge the tools are not registered at all, owner registry included.
    #[tokio::test]
    async fn messaging_tools_stay_out_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::for_data_dir(dir.path());
        cfg.tools = lucina_tools::ToolSelection::All;
        cfg.whatsapp.enabled = false;
        cfg.telegram_token = None;
        let st = AppState::build(cfg, None).unwrap();
        for name in ["whatsapp", "telegram"] {
            assert!(
                st.registry.get(name).is_none(),
                "{name} registered while off"
            );
        }
    }
}
