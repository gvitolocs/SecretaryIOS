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
    /// The free models of TC-C038: the turn's model with the default provider, and the backup behind a
    /// paid primary. `None` when a test injected its own model, or when nothing free is configured.
    pub free: Option<Arc<lucina_llm::FreeChain>>,
    /// The model a plain turn answers under, in the words its one line uses: the paid primary's name, or
    /// the Qoder lane a turn JEV did not judge hard runs on.
    pub turn_model: String,
    /// What `hard` sends a turn to when this state's chain has a Qoder leg, or `None` when it has none —
    /// under any provider, since the CLI picks its lane from the tier and not from the owner's setting
    /// (TC-C038, finding 2). Only a state that runs its turns on the chain says this name in its line
    /// (`turn_lane`); a paid primary keeps its own, with the chain waiting behind it.
    pub turn_hard_model: Option<String>,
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

    /// The tier JEV gave this turn, written on the turn's own cell and said once (TC-C038): the Qoder leg
    /// of the free chain reads it from the turn, so `hard` runs on the hard lane under a longer deadline and
    /// anything else on the plain one. `why` is what decided it (`jev_route::tier_of`), and the line names
    /// the model that now answers.
    ///
    /// The cell belongs to the turn, so a call outside one — the read-only `/jev/route` replay, a test —
    /// has nothing to write and the tier is reported without being applied to any turn in flight
    /// (TC-C038 review, finding 3).
    pub fn set_turn_tier(&self, tier: lucina_llm::Tier, why: &str, confidence: Option<f64>) {
        if let Some(t) = lucina_llm::turn_tier() {
            t.set(tier);
        }
        crate::jev_route::log_turn_tier(tier, why, confidence, &self.turn_lane(tier));
    }

    /// The name the turn's line says for this tier, asked of the client that answers (TC-C038, finding N12):
    /// the Qoder lane file is re-read on every call, so the names computed at start-up can be a lane the turn
    /// no longer runs. Only a turn that really runs on the free chain asks — a named paid primary answers
    /// under its own name, with the chain behind it — and a state with no chain of its own, or no Qoder leg,
    /// keeps the start-up name.
    pub fn turn_lane(&self, tier: lucina_llm::Tier) -> String {
        if self.fallback.is_none() {
            if let Some(q) = self.free.as_ref().and_then(|f| f.qoder()) {
                return q.model_name(tier);
            }
        }
        match tier {
            // The hard lane is a lane of the chain, so only a state that runs its turns on the chain names
            // it: a paid primary answers its own turns at every tier, and its budget growing for the call
            // the chain behind it may make (TC-C038, finding 2) must not put a free lane in its line.
            lucina_llm::Tier::Hard if self.fallback.is_none() => self
                .turn_hard_model
                .as_deref()
                .unwrap_or(&self.turn_model)
                .to_owned(),
            _ => self.turn_model.clone(),
        }
    }

    /// The budget of the turn in flight (TC-C038 review, finding 4): a turn JEV judged hard gets the Qoder
    /// hard deadline as well, because the two belong together — a 180 s CLI call inside a 90 s turn is
    /// cancelled by the turn, so the extra time `hard` was supposed to buy never happens. One setting
    /// decides it (`LUCINA_QODER_HARD_TIMEOUT_SECS`), and it bounds the turn rather than the reverse; a
    /// state with no hard lane (a named paid primary, no CLI) never grows.
    ///
    /// Outside a turn, and for a turn nobody judged, it is `LUCINA_TURN_DEADLINE_MS`.
    pub fn turn_deadline(&self) -> std::time::Duration {
        let plain = self.cfg.turn_deadline;
        match (self.turn_hard_model.as_deref(), lucina_llm::turn_tier()) {
            (Some(_), Some(t)) if t.get() == lucina_llm::Tier::Hard => {
                plain.max(self.cfg.qoder.hard_timeout)
            }
            _ => plain,
        }
    }
}

/// What the config decides about who answers a turn: the paid primary when the owner named one, its usage
/// totals, the probe for whether its key is present, and the config of the HTTP model that really talks —
/// `None` when the free chain answers, which has no URL of its own.
type TurnPrimary<'a> = (
    Option<Arc<dyn ChatModel>>,
    Option<Arc<UsageTotals>>,
    KeyProbe,
    Option<&'a lucina_llm::DeepSeekConfig>,
);

/// The chain's legs behind the Qoder CLI: every free HTTP provider that has a key, each under its own
/// wait for a busy local gateway. The provider the owner named as the primary is left out, so a turn
/// never asks the same model twice, and DeepSeek never joins the chain at all (TC-C038).
fn free_legs(
    cfg: &Config,
    mistral: &Option<Arc<DeepSeek>>,
    raffy: &Option<Arc<DeepSeek>>,
) -> Vec<(&'static str, Arc<dyn ChatModel>)> {
    let bound = busy_wait::bound_for(cfg.model_busy_wait, cfg.turn_deadline);
    let leg = |name: &'static str, conf: &lucina_llm::DeepSeekConfig, m: &Arc<DeepSeek>| {
        let waited = Arc::new(busy_wait::BusyWaitModel::new(
            m.clone() as Arc<dyn ChatModel>,
            lucina_llm::host_is_loopback(&conf.base_url),
            bound,
        ));
        (name, waited as Arc<dyn ChatModel>)
    };
    let mut legs = Vec::new();
    if cfg.model_provider != ModelProvider::Mistral {
        if let Some(m) = mistral {
            legs.push(leg("mistral", &cfg.mistral, m));
        }
    }
    if let Some(m) = raffy {
        legs.push(leg("raffy", &cfg.raffy, m));
    }
    legs
}

impl AppState {
    /// Wire everything from the config. `model: None` uses the configured provider, which answers her
    /// turns through the free models unless the owner names one that costs (TC-C038).
    pub fn build(cfg: Config, model: Option<Arc<dyn ChatModel>>) -> anyhow::Result<Self> {
        // The paid DeepSeek client is built only for a config that names it (TC-C038, finding 1): no turn,
        // no notebook, no health poll and no `POST /models/try` builds one otherwise — a try reaches the
        // provider only through this same state (`model_try`). `raffy` names the tailnet llama-server, which
        // is free and a leg of the chain, so it buys no paid client either (TC-C038, finding N2).
        let names_paid = cfg.model_provider == ModelProvider::DeepSeek;
        let deepseek: Option<Arc<DeepSeek>> = names_paid
            .then(|| DeepSeek::new(cfg.deepseek.clone()).map(Arc::new))
            .transpose()?;
        let mistral = Some(Arc::new(DeepSeek::new(cfg.mistral.clone())?)).filter(|m| m.has_key());
        if cfg.model_provider == ModelProvider::Mistral && mistral.is_none() {
            // Not DeepSeek: the owner named Mistral, and a turn does not reach for a paid provider he
            // did not name just because the one he named has no key.
            tracing::error!(
                "LUCINA_MODEL_PROVIDER=mistral but Mistral has no key: the free models answer"
            );
        }
        let raffy = Some(Arc::new(DeepSeek::new(cfg.raffy.clone())?)).filter(|m| m.has_key());
        if raffy.is_none() {
            tracing::info!("raffy: no key");
        }
        if cfg.model_provider == ModelProvider::Raffy {
            tracing::info!(
                "LUCINA_MODEL_PROVIDER=raffy: the tailnet llama-server is a leg of the free chain, and no paid client is built"
            );
        }
        let has_test_override = model.is_some();
        // LS-C036: the Qoder CLI free model, first of them today (TC-C038). A test config keeps the CLI off,
        // so its chain has no leg of its own and a test never spawns the real binary.
        let qoder: Option<Arc<lucina_llm::QoderFree>> = if cfg.qoder.is_available() {
            let q = Arc::new(lucina_llm::QoderFree::new(cfg.qoder.clone()));
            tracing::info!(model = %cfg.qoder.active_model_name(), "qoder free model: available");
            Some(q)
        } else {
            None
        };
        let qoder_usage: Option<Arc<UsageTotals>> = qoder.as_ref().map(|q| q.usage.clone());
        // The free models in the order a turn asks them (TC-C038): Qoder, then Mistral, then the tailnet
        // model, each only when it is configured. The provider named as the primary is not a leg of the
        // chain, so a turn never asks one model twice; a paid provider is never a leg at all.
        let free = Arc::new(lucina_llm::FreeChain::new(
            qoder.clone(),
            free_legs(&cfg, &mistral, &raffy),
        ));
        // The model the owner named that costs, which answers her turns as the primary of a fallback and
        // not otherwise: `mistral` is the report agent already, and `raffy` names a free model on his own
        // tailnet, which answers as a leg of the chain. Neither buys a paid answer (TC-C038, finding N2).
        let paid = match cfg.model_provider {
            ModelProvider::DeepSeek => deepseek.clone(),
            ModelProvider::Mistral => mistral.clone(),
            ModelProvider::Qoder | ModelProvider::Raffy => None,
        };
        // `answering` is the config of the HTTP model that really answers a turn, so the loopback label
        // and the health route name the one that talks; `None` when the free chain answers.
        let (primary, usage, has_key, answering): TurnPrimary<'_> =
            match (model, cfg.model_provider, paid) {
                // A test's own model answers alone: no chain behind it, and the loopback label still comes
                // from the config it was built with, which is what the GPU lease of that test expects.
                (Some(m), _, _) => (Some(m), None, Box::new(|| true), Some(cfg.active_model())),
                (None, ModelProvider::Mistral, Some(m)) => {
                    let usage = m.usage.clone();
                    let probe = m.clone();
                    (
                        Some(m),
                        Some(usage),
                        Box::new(move || probe.has_key()),
                        Some(&cfg.mistral),
                    )
                }
                (None, _, Some(m)) => {
                    let usage = m.usage.clone();
                    let probe = m.clone();
                    (
                        Some(m),
                        Some(usage),
                        Box::new(move || probe.has_key()),
                        Some(&cfg.deepseek),
                    )
                }
                // The chain answers: nothing costs, so the DeepSeek entry of the health route says what that
                // provider holds (a key it is never asked to use) and keeps no usage of its own. Asked of the
                // config, because this state has no paid client to ask (TC-C038, finding 1).
                (None, _, None) => {
                    let cfg = cfg.deepseek.clone();
                    (None, None, Box::new(move || cfg.key_present()), None)
                }
            };
        let model_is_local = answering.is_some_and(|a| lucina_llm::host_is_loopback(&a.base_url));
        // The model is a sink: every prompt and reply goes through the redactor.
        let primary: Option<Arc<dyn ChatModel>> =
            primary.map(|m| Arc::new(secrets::RedactingModel(m)) as Arc<dyn ChatModel>);
        // A local model that answers 503 "GPU is busy" is asked again for a bounded time, never past the
        // turn (a remote model, other errors and a stream that has begun are left alone). The chain's own
        // legs wait inside themselves, so one busy leg does not send the whole chain around again.
        let primary: Option<Arc<dyn ChatModel>> = primary.map(|m| {
            Arc::new(busy_wait::BusyWaitModel::new(
                m,
                model_is_local,
                busy_wait::bound_for(cfg.model_busy_wait, cfg.turn_deadline),
            )) as Arc<dyn ChatModel>
        });
        // The free chain stands behind a named paid primary (LS-C036); with the default provider it *is*
        // the turn's model. Either way it is redacted here, once, so nothing unasked can reach a provider.
        let chain: Arc<dyn ChatModel> = Arc::new(secrets::RedactingModel(free.clone()));
        let (model, fallback): (Arc<dyn ChatModel>, Option<Arc<lucina_llm::FallbackModel>>) =
            match (primary, has_test_override || free.is_empty()) {
                (Some(p), false) => {
                    let fb = Arc::new(
                        // The day after a payment error is kept in the data directory, so restarting the
                        // server — which is how the owner's settings land — does not spend a paid request on
                        // a key already seen to be empty (TC-C038, finding 8).
                        lucina_llm::FallbackModel::new(
                            p,
                            chain,
                            cfg.active_model().model.clone(),
                            free.first_name().to_string(),
                        )
                        .with_payment_state(cfg.data_dir.join("model-payment-hold")),
                    );
                    let model: Arc<dyn ChatModel> = fb.clone();
                    (model, Some(fb))
                }
                (Some(p), true) => (p, None),
                (None, _) => (chain, None),
            };
        // What a turn answers under, and what a tier JEV called hard would change it to: the names the
        // turn's one line says. A paid primary has no lanes to choose between, so `hard` names nothing.
        // The chain answers this state when nothing the owner named costs: then the leg a turn asks first
        // is the model its turns run on, which is what the line below has to say (TC-C038, finding 4).
        let chain_answers = !has_test_override && answering.is_none();
        let turn_model = if has_test_override {
            "injected".to_string()
        } else if let Some(a) = answering {
            a.model.clone()
        } else {
            free.qoder()
                .map(|q| q.model_name(lucina_llm::Tier::Standard))
                .unwrap_or_else(|| free.first_name().to_string())
        };
        // A state whose chain has a Qoder leg answers a hard turn on the CLI's hard lane whichever provider
        // the owner named: `resolve_model` and the CLI's own timeout look at the tier and not at the
        // provider (TC-C038, finding 2), so a budget that grew only under `qoder` cancelled, at its old
        // length, the very call the lane was chosen to make.
        let turn_hard_model = (!has_test_override)
            .then(|| free.qoder())
            .flatten()
            .map(|q| q.model_name(lucina_llm::Tier::Hard));
        let behind: Vec<&'static str> = if has_test_override {
            Vec::new()
        } else if chain_answers {
            // Only the legs behind the one that answers: naming the first leg twice, or naming a model the
            // turn does not ask at all, is what sent an operator to the wrong account (TC-C038, finding 4).
            free.behind()
        } else {
            free.names()
        };
        // One line at start, and nothing more about providers until a turn says otherwise (TC-C038). The
        // hard lane is named only where a hard turn really changes the model: a paid primary answers its own
        // turns at every tier, the chain standing behind it for a failure (`turn_lane`, finding N12).
        tracing::info!(
            provider = cfg.model_provider.label(),
            first = %turn_model,
            behind = ?behind,
            hard = if chain_answers {
                turn_hard_model.as_deref().unwrap_or("")
            } else {
                ""
            },
            local = model_is_local,
            "turn model: which provider answers first, and which stand behind it"
        );
        let named_models = model_try::NamedModels {
            deepseek: deepseek.map(|d| Arc::new(secrets::RedactingModel(d)) as Arc<dyn ChatModel>),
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
            free: (!has_test_override).then(|| free.clone()),
            turn_model,
            turn_hard_model,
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

    /// A DeepSeek pointed at a fake that answers, keyed so nothing can excuse a call to it.
    async fn paid_fake() -> fake::Fake {
        let script: fake::Script = serde_json::from_value(serde_json::json!({
            "default": {"content": "the paid provider answered"}
        }))
        .unwrap();
        fake::spawn("127.0.0.1:0".parse().unwrap(), script, None)
            .await
            .unwrap()
    }

    fn keyed(cfg: &mut Config, srv: &fake::Fake) {
        cfg.deepseek = lucina_llm::DeepSeekConfig {
            base_url: srv.base_url.clone(),
            key: lucina_llm::KeySource::Inline("fake-key".into()),
            max_retries: 0,
            ..Default::default()
        };
    }

    /// The owner's own local gateway, standing in for `LUCINA_NOTEBOOKS_QWEN_*`: it answers with words of
    /// its own, so the route that reached it is visible in the answer.
    async fn local_fake() -> fake::Fake {
        let script: fake::Script = serde_json::from_value(serde_json::json!({
            "default": {"content": "the local gateway answered"}
        }))
        .unwrap();
        fake::spawn("127.0.0.1:0".parse().unwrap(), script, None)
            .await
            .unwrap()
    }

    fn local_client(srv: &fake::Fake) -> Arc<dyn lucina_llm::ChatModel> {
        Arc::new(
            lucina_llm::DeepSeek::new(lucina_llm::DeepSeekConfig {
                base_url: srv.base_url.clone(),
                model: "local-lane".into(),
                key: lucina_llm::KeySource::Inline("local-test-key".into()),
                max_retries: 0,
                ..Default::default()
            })
            .unwrap(),
        )
    }

    /// The CLI, standing in for the free model: answers every call with `{"result": "ok", …}`.
    fn free_cli(dir: &std::path::Path) -> std::path::PathBuf {
        let bin = dir.join("qodercli");
        crate::fake::write_exec(
            &bin,
            "#!/bin/sh\ncat >/dev/null; echo '{\"result\":\"ok\",\"is_error\":false,\"total_credits\":0}'\n",
        );
        bin
    }

    /// A `qodercli` that answers with the lane it was handed under `-m`, so a test can see which one ran.
    /// `slow` holds it long enough for two turns to be in flight at once.
    fn laned_cli(dir: &std::path::Path, slow: bool) -> std::path::PathBuf {
        let bin = dir.join("qodercli");
        crate::fake::write_exec(
            &bin,
            &format!(
                concat!(
                    "#!/bin/sh\n",
                    "cat >/dev/null\n",
                    "model=unknown\n",
                    "while [ $# -gt 0 ]; do\n",
                    "    [ \"$1\" = \"-m\" ] && model=\"$2\"\n",
                    "    shift\n",
                    "done\n",
                    "{}\n",
                    "printf '{{\"result\":\"%s\",\"is_error\":false,\"total_credits\":0}}' \"$model\"\n"
                ),
                if slow { "sleep 0.4" } else { "" }
            ),
        );
        bin
    }

    /// TC-C038: a DeepSeek that is configured, keyed and reachable is still never asked under the
    /// default provider. Nothing else free is set up here, so the turn is told plainly that no model
    /// answered, and the paid server sees no request at all.
    #[tokio::test]
    async fn a_keyed_paid_provider_is_not_asked_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let srv = paid_fake().await;
        let mut cfg = Config::for_data_dir(dir.path());
        keyed(&mut cfg, &srv);
        let st = AppState::build(cfg, None).unwrap();
        assert_eq!(st.cfg.model_provider, ModelProvider::Qoder);
        assert!(
            st.fallback.is_none(),
            "no paid primary, so nothing to fall back from"
        );
        assert_eq!(st.turn_model, "none", "no free model is configured");
        let e = st
            .model
            .complete(lucina_llm::ChatRequest::default())
            .await
            .unwrap_err();
        assert!(
            srv.requests().is_empty(),
            "the paid provider answered this turn: {e}"
        );
        assert!(
            matches!(e, lucina_llm::LlmError::NoModel),
            "the turn meets the plain phrase, not a paid answer: {e}"
        );
    }

    /// TC-C038, findings 2 and 4: a hard turn gets time the turn actually has. The turn's budget and the CLI's
    /// hard deadline move together, an ordinary turn keeps its own, and a state with no hard lane never grows.
    #[tokio::test]
    async fn a_hard_turn_gets_the_time_it_is_promised() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::for_data_dir(dir.path());
        cfg.qoder.enabled = true;
        cfg.qoder.bin = free_cli(dir.path());
        cfg.qoder.cwd = dir.path().to_path_buf();
        let st = AppState::build(cfg.clone(), None).unwrap();
        // The two numbers the doc states, from one lookup each: the turn is the shorter of the pair, which
        // is exactly why the turn has to be the one to move.
        assert_eq!(st.cfg.turn_deadline, std::time::Duration::from_secs(90));
        assert_eq!(
            st.cfg.qoder.hard_timeout,
            std::time::Duration::from_secs(180)
        );
        assert_eq!(st.turn_hard_model.as_deref(), Some("efficient"));

        assert_eq!(
            st.turn_deadline(),
            std::time::Duration::from_secs(90),
            "outside a turn there is no tier to price"
        );
        let judged = |tier: lucina_llm::Tier| {
            let t = lucina_llm::TurnTier::new();
            t.set(tier);
            t
        };
        assert_eq!(
            lucina_llm::with_turn_tier(judged(lucina_llm::Tier::Standard), async {
                st.turn_deadline()
            })
            .await,
            std::time::Duration::from_secs(90),
            "a turn nobody judged hard buys no time"
        );
        let hard = lucina_llm::with_turn_tier(judged(lucina_llm::Tier::Hard), async {
            st.turn_deadline()
        })
        .await;
        assert!(
            hard >= st.cfg.qoder.hard_timeout,
            "the turn cancels the deadline it was raised for: {hard:?}"
        );

        // A named paid primary, with the chain standing behind it: the primary answers, so the line says the
        // primary's name at every tier (`turn_lane`, finding N12) — and the turn still grows for a hard tier,
        // because the leg that can be reached after a primary failure is the CLI with its 180 s call
        // (TC-C038, finding 2).
        let mut cfg = cfg.clone();
        cfg.model_provider = ModelProvider::DeepSeek;
        let srv = paid_fake().await;
        keyed(&mut cfg, &srv);
        let paid_name = cfg.deepseek.model.clone();
        let st = AppState::build(cfg.clone(), None).unwrap();
        assert_eq!(st.turn_hard_model.as_deref(), Some("efficient"));
        assert_eq!(st.turn_lane(lucina_llm::Tier::Hard), paid_name);
        assert!(
            lucina_llm::with_turn_tier(judged(lucina_llm::Tier::Hard), async {
                st.turn_deadline()
            })
            .await
                >= st.cfg.qoder.hard_timeout,
            "the chain behind a paid primary is cut off by the turn it falls back inside"
        );

        // The same under `raffy`, the provider this round made meaningful: the tailnet model is a leg of the
        // chain, the CLI is its first leg, and a hard turn runs there for 180 s.
        let mut cfg = cfg.clone();
        cfg.model_provider = ModelProvider::Raffy;
        let r = local_fake().await;
        cfg.raffy = lucina_llm::DeepSeekConfig {
            base_url: r.base_url.clone(),
            key: lucina_llm::KeySource::Inline("fake-key".into()),
            max_retries: 0,
            ..Default::default()
        };
        let st = AppState::build(cfg, None).unwrap();
        assert_eq!(st.turn_hard_model.as_deref(), Some("efficient"));
        assert!(
            lucina_llm::with_turn_tier(judged(lucina_llm::Tier::Hard), async {
                st.turn_deadline()
            })
            .await
                >= st.cfg.qoder.hard_timeout,
            "a hard turn under `raffy` is cancelled at the plain deadline it was widened past"
        );

        // A state with no Qoder leg grows on nobody's account: it has no hard lane to be widened for.
        let st = AppState::build(Config::for_data_dir(dir.path()), None).unwrap();
        assert_eq!(st.turn_hard_model, None);
        assert_eq!(
            lucina_llm::with_turn_tier(judged(lucina_llm::Tier::Hard), async {
                st.turn_deadline()
            })
            .await,
            st.cfg.turn_deadline
        );
    }

    /// TC-C038: a default configuration with a paid key present holds no paid client and puts
    /// no request on the paid host — not a turn, not a notebook ask, not the health route's key line.
    #[tokio::test]
    async fn the_default_config_never_reaches_the_paid_host() {
        let dir = tempfile::tempdir().unwrap();
        let srv = paid_fake().await;
        let mut cfg = Config::for_data_dir(dir.path());
        keyed(&mut cfg, &srv);
        cfg.qoder.enabled = true;
        cfg.qoder.bin = free_cli(dir.path());
        cfg.qoder.cwd = dir.path().to_path_buf();
        let st = AppState::build(cfg, None).unwrap();

        // The client itself is not built, so no path can borrow it: not a turn, not the notebooks pipeline,
        // and not the route that names a provider in its body (TC-C038, finding N1).
        assert!(
            st.named_models.deepseek.is_none(),
            "a default state holds a paid client"
        );
        // `/health` still says what that provider holds, asked of the config.
        assert!(
            (st.deepseek_has_key)(),
            "the paid key is here, so the health route says so"
        );

        // The model a turn runs on, and the one a notebook is handed when the owner named a route off this
        // machine: both are the free CLI, and neither is the paid host (finding 1).
        for m in [
            st.model.clone(),
            crate::notebooks::primary_client(&st, Some("turn"), None),
        ] {
            let r = m
                .complete(lucina_llm::ChatRequest::default())
                .await
                .unwrap();
            assert_eq!(r.message.text(), "ok", "the free CLI did not answer");
            assert_eq!(r.model, "efficient");
        }
        // With nothing set a notebook is not handed the turn's model at all: its route is this machine, and a
        // machine with no gateway says so rather than leaving (TC-C038, finding 1).
        let e = crate::notebooks::primary_client(&st, None, None)
            .complete(lucina_llm::ChatRequest::default())
            .await
            .unwrap_err();
        assert!(
            matches!(e, lucina_llm::LlmError::NoLocalModel),
            "a notebook without a gateway reached something anyway: {e}"
        );

        // The pipeline itself, not only the client under it: a notebook ask that names no model is
        // `Model::parse(None)`, which used to mean the paid DeepSeek (finding 1). Asked through the
        // real `Clients` with the gateway under it, it answers from there and the paid host hears nothing.
        let gateway = local_fake().await;
        let nb = lucina_notebooks::llm::Clients {
            primary: crate::notebooks::primary_client(&st, None, Some(local_client(&gateway))),
            qwen: None,
        };
        let ask = lucina_notebooks::llm::Ask {
            model: lucina_notebooks::llm::Model::parse(None).unwrap(),
            turns: vec![lucina_notebooks::llm::Turn::user("what is in here?")],
            ..Default::default()
        };
        let (text, _) = lucina_notebooks::llm::Llm::complete(&nb, ask, None)
            .await
            .unwrap();
        assert_eq!(
            text, "the local gateway answered",
            "a notebook ask left the machine"
        );
        // And the route whose whole purpose is naming a provider: a body word is not the owner's setting, so
        // a try cannot build the paid client it would need (TC-C038, finding N1).
        let e = crate::model_try::handle(
            &st,
            &serde_json::json!({"provider": "deepseek", "prompt": "what does the paid one say?"}),
        )
        .await
        .unwrap_err();
        assert_eq!(
            e.status.as_u16(),
            403,
            "a default state tried the paid provider: {e:?}"
        );
        assert!(
            srv.requests().is_empty(),
            "a path in the default configuration reached the paid host"
        );
    }

    /// TC-C038, finding 1: the property is about where the owner's documents go, not about what an answer
    /// costs. With nothing set a notebook stays on this machine; only his own setting sends it out; and a
    /// machine with no gateway says so instead of reaching the turn's model, the free chain or the paid host.
    ///
    /// This is round 3's `a_notebook_ask_can_be_kept_on_the_local_gateway`, which asserted the last clause
    /// backwards ("the turn's model answers anyway") and is changed to the property here.
    #[tokio::test]
    async fn a_notebook_ask_needs_the_owner_s_setting_to_leave_the_machine() {
        assert!(crate::notebooks::keeps_documents_local(None));
        assert!(crate::notebooks::keeps_documents_local(Some("local")));
        assert!(crate::notebooks::keeps_documents_local(Some(" QWEN ")));
        assert!(
            !crate::notebooks::keeps_documents_local(Some("turn")),
            "a setting that names a route off the machine stopped naming one"
        );
        assert!(!crate::notebooks::keeps_documents_local(Some("deepseek")));

        let dir = tempfile::tempdir().unwrap();
        let local = local_fake().await;
        let paid = paid_fake().await;
        let mut cfg = Config::for_data_dir(dir.path());
        keyed(&mut cfg, &paid);
        cfg.qoder.enabled = true;
        cfg.qoder.bin = free_cli(dir.path());
        cfg.qoder.cwd = dir.path().to_path_buf();
        let st = AppState::build(cfg, None).unwrap();
        let here = local_client(&local);

        // Nothing set, gateway under it: the machine answers, and the turn's model is not asked.
        let r = crate::notebooks::primary_client(&st, None, Some(here.clone()))
            .complete(lucina_llm::ChatRequest::default())
            .await
            .unwrap();
        assert_eq!(
            r.message.text(),
            "the local gateway answered",
            "a notebook left the machine by default"
        );
        assert!(
            paid.requests().is_empty(),
            "a notebook ask reached the paid host"
        );

        // The owner named the route: her turns' model answers, which here is the free CLI.
        let r = crate::notebooks::primary_client(&st, Some("turn"), Some(here))
            .complete(lucina_llm::ChatRequest::default())
            .await
            .unwrap();
        assert_eq!(
            r.model, "efficient",
            "a named cloud word did not reach the turn's model"
        );

        // No gateway under a setting that keeps the notebook here: the call fails with the sentence, and no
        // cloud route answers for want of the local one.
        let e = crate::notebooks::primary_client(&st, None, None)
            .complete(lucina_llm::ChatRequest::default())
            .await
            .unwrap_err();
        assert!(
            matches!(e, lucina_llm::LlmError::NoLocalModel),
            "a notebook found another route by itself: {e}"
        );

        // The word the apps on a phone send as their default. It means the default, and the default is this
        // machine: the notebook's own route answers it, and the paid host hears nothing of it (TC-C038,
        // round 6, finding 1).
        assert_eq!(
            lucina_notebooks::llm::Model::parse(Some("deepseek")),
            lucina_notebooks::llm::Model::parse(None),
            "the apps' default word stopped meaning the default"
        );
        let nb = lucina_notebooks::llm::Clients {
            primary: crate::notebooks::primary_client(&st, None, Some(local_client(&local))),
            qwen: None,
        };
        let (text, _) = lucina_notebooks::llm::Llm::complete(
            &nb,
            lucina_notebooks::llm::Ask {
                model: lucina_notebooks::llm::Model::parse(Some("deepseek")).unwrap(),
                turns: vec![lucina_notebooks::llm::Turn::user("what is in here?")],
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            text, "the local gateway answered",
            "the apps' default word did not answer on this machine"
        );
        assert!(
            paid.requests().is_empty(),
            "a notebook ask reached the paid host"
        );
    }

    /// TC-C038, finding N2: `LUCINA_MODEL_PROVIDER=raffy` names the tailnet llama-server, which is free.
    /// It must not buy the paid client, and it must not put one in front of a turn.
    #[tokio::test]
    async fn the_tailnet_setting_builds_no_paid_client() {
        let dir = tempfile::tempdir().unwrap();
        let srv = paid_fake().await;
        let mut cfg = Config::for_data_dir(dir.path());
        keyed(&mut cfg, &srv);
        cfg.model_provider = ModelProvider::Raffy;
        let st = AppState::build(cfg, None).unwrap();
        assert!(
            st.named_models.deepseek.is_none(),
            "a setting that names the tailnet model built the paid client"
        );
        assert!(
            st.fallback.is_none(),
            "the tailnet setting put a paid primary in front of the turn"
        );
        let e = st
            .model
            .complete(lucina_llm::ChatRequest::default())
            .await
            .unwrap_err();
        assert!(
            matches!(e, lucina_llm::LlmError::NoModel),
            "no free model is set up here, and that is what the turn is told: {e}"
        );
        assert!(
            srv.requests().is_empty(),
            "the tailnet setting paid for a turn"
        );
        let e = crate::model_try::handle(
            &st,
            &serde_json::json!({"provider": "deepseek", "prompt": "x"}),
        )
        .await
        .unwrap_err();
        assert_eq!(
            e.status.as_u16(),
            403,
            "a try reached the paid provider: {e:?}"
        );
    }

    /// TC-C038: with the CLI there, it answers the turn and the paid provider — keyed, reachable,
    /// scripted to answer — is never contacted. The tier of the turn goes to the CLI, which is where
    /// `hard` would choose another lane.
    #[tokio::test]
    async fn the_free_cli_answers_and_the_paid_provider_is_not_asked() {
        let dir = tempfile::tempdir().unwrap();
        let srv = paid_fake().await;
        let mut cfg = Config::for_data_dir(dir.path());
        keyed(&mut cfg, &srv);
        cfg.qoder.enabled = true;
        cfg.qoder.bin = free_cli(dir.path());
        cfg.qoder.cwd = dir.path().to_path_buf();
        let st = AppState::build(cfg, None).unwrap();
        assert_eq!(st.turn_model, "efficient");
        assert_eq!(st.turn_hard_model.as_deref(), Some("efficient"));
        let r = st
            .model
            .complete(lucina_llm::ChatRequest::default())
            .await
            .unwrap();
        assert_eq!(r.message.text(), "ok");
        assert_eq!(r.model, "efficient");
        assert!(srv.requests().is_empty(), "the paid provider was asked");
    }

    /// TC-C038: naming a paid provider puts it first, with the free chain behind it, and the tier of a
    /// turn has no lanes to choose between there: the paid model answers under its own name, and the tier
    /// stays on the turn that was judged for it.
    #[tokio::test]
    async fn a_named_paid_provider_answers_with_the_free_chain_behind_it() {
        let dir = tempfile::tempdir().unwrap();
        let srv = paid_fake().await;
        let mut cfg = Config::for_data_dir(dir.path());
        keyed(&mut cfg, &srv);
        cfg.model_provider = ModelProvider::DeepSeek;
        cfg.qoder.enabled = true;
        cfg.qoder.bin = free_cli(dir.path());
        cfg.qoder.cwd = dir.path().to_path_buf();
        let paid_name = cfg.deepseek.model.clone();
        let st = AppState::build(cfg, None).unwrap();
        assert!(
            st.fallback.is_some(),
            "the paid primary has the chain behind it"
        );
        assert_eq!(st.turn_model, paid_name);
        // The CLI stands behind the primary and a hard turn that reaches it runs the hard lane, so the
        // turn's budget grows for its 180 s call (TC-C038, finding 2). Growing the budget does not put a
        // free lane in the name this state's turns are reported under (finding N12), which is what the two
        // lines below are the test of.
        assert_eq!(st.turn_hard_model.as_deref(), Some("efficient"));
        assert_eq!(st.turn_lane(lucina_llm::Tier::Hard), paid_name);
        let r = st
            .model
            .complete(lucina_llm::ChatRequest::default())
            .await
            .unwrap();
        assert_eq!(r.message.text(), "the paid provider answered");
        let turn = lucina_llm::TurnTier::new();
        let r = lucina_llm::with_turn_tier(turn.clone(), async {
            st.set_turn_tier(lucina_llm::Tier::Hard, "jev_hard", Some(0.9));
            st.model.complete(lucina_llm::ChatRequest::default()).await
        })
        .await
        .unwrap();
        assert_eq!(r.message.text(), "the paid provider answered");
        assert_eq!(
            turn.get(),
            lucina_llm::Tier::Hard,
            "the turn keeps the tier it was judged"
        );
    }

    /// TC-C038, finding 3: the tier is the turn's own cell, never the shared model's. A judgement made
    /// outside a turn — the read-only `/jev/route` replay — lands nowhere, and the next turn starts plain.
    #[tokio::test]
    async fn a_tier_judged_outside_a_turn_lands_nowhere() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::for_data_dir(dir.path());
        cfg.qoder.enabled = true;
        cfg.qoder.bin = laned_cli(dir.path(), false);
        cfg.qoder.cwd = dir.path().to_path_buf();
        cfg.qoder.hard_model = "the-hard-lane".into();
        // The tier's lane is one the owner said is free (TC-C038, finding N4): an unlisted name is refused,
        // and what these tests are about is the tier, not the list.
        cfg.qoder.free_models = vec!["the-hard-lane".into()];
        let st = AppState::build(cfg.clone(), None).unwrap();
        assert!(
            lucina_llm::turn_tier().is_none(),
            "a server state is not a turn"
        );

        st.set_turn_tier(lucina_llm::Tier::Hard, "replay", Some(0.95));
        let turn = lucina_llm::TurnTier::new();
        let r = lucina_llm::with_turn_tier(
            turn.clone(),
            st.model.complete(lucina_llm::ChatRequest::default()),
        )
        .await
        .unwrap();
        assert_eq!(
            r.model, "efficient",
            "a replay's tier outlived the replay into the next turn"
        );

        // The same write inside a turn reaches that turn's own call: the classifier runs after the turn
        // started, which is why this is a cell and not a value carried in.
        let r = lucina_llm::with_turn_tier(turn.clone(), async {
            st.set_turn_tier(lucina_llm::Tier::Hard, "jev_hard", Some(0.95));
            st.model.complete(lucina_llm::ChatRequest::default()).await
        })
        .await
        .unwrap();
        assert_eq!(r.model, "the-hard-lane");
        assert_eq!(turn.get(), lucina_llm::Tier::Hard);

        // And it ends with the turn: a call made outside one has no tier to read, so the lane this turn
        // ran on cannot be the next one's starting point.
        assert!(
            lucina_llm::turn_tier().is_none(),
            "the turn's tier outlived the turn"
        );
    }

    /// TC-C038, finding 3: two turns in flight at once, judged differently. Each one's model call runs on
    /// the lane its own verdict chose, and neither leaves a lane behind for the next.
    #[tokio::test]
    async fn two_turns_in_flight_keep_their_own_lane() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::for_data_dir(dir.path());
        cfg.qoder.enabled = true;
        cfg.qoder.bin = laned_cli(dir.path(), true);
        cfg.qoder.cwd = dir.path().to_path_buf();
        cfg.qoder.hard_model = "the-hard-lane".into();
        cfg.qoder.free_models = vec!["the-hard-lane".into()];
        let st = AppState::build(cfg, None).unwrap();
        assert_eq!(st.turn_hard_model.as_deref(), Some("the-hard-lane"));

        let hard = lucina_llm::TurnTier::new();
        let plain = lucina_llm::TurnTier::new();
        let (a, b) = tokio::join!(
            lucina_llm::with_turn_tier(hard.clone(), async {
                st.set_turn_tier(lucina_llm::Tier::Hard, "jev_hard", Some(0.9));
                st.model.complete(lucina_llm::ChatRequest::default()).await
            }),
            lucina_llm::with_turn_tier(plain.clone(), async {
                st.set_turn_tier(lucina_llm::Tier::Standard, "not_hard", Some(0.9));
                st.model.complete(lucina_llm::ChatRequest::default()).await
            }),
        );
        assert_eq!(a.unwrap().model, "the-hard-lane");
        assert_eq!(
            b.unwrap().model,
            "efficient",
            "the turn judged plain ran on the turn judged hard"
        );
        assert_eq!(hard.get(), lucina_llm::Tier::Hard);
        assert_eq!(plain.get(), lucina_llm::Tier::Standard);
    }

    /// TC-C038: a state with no chain — a test's own model — has no lanes to choose between: the tier is
    /// still the turn's, and the call answers the same either way.
    #[tokio::test]
    async fn a_test_model_has_no_lanes_to_choose() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::for_data_dir(dir.path());
        cfg.qoder.enabled = true;
        cfg.qoder.bin = free_cli(dir.path());
        cfg.qoder.cwd = dir.path().to_path_buf();
        let scripted = Arc::new(lucina_llm::ScriptedModel::new());
        scripted.push_text("scripted answer");
        let st = AppState::build(cfg, Some(scripted)).unwrap();
        assert!(st.free.is_none(), "the test's model runs alone");
        let turn = lucina_llm::TurnTier::new();
        let r = lucina_llm::with_turn_tier(turn.clone(), async {
            st.set_turn_tier(lucina_llm::Tier::Hard, "jev_hard", Some(0.95));
            st.model.complete(lucina_llm::ChatRequest::default()).await
        })
        .await
        .unwrap();
        assert_eq!(r.message.text(), "scripted answer");
        assert_eq!(turn.get(), lucina_llm::Tier::Hard);
    }

    /// The lines logged inside `run`, captured on this thread only so a parallel test cannot fill the buffer.
    fn logged(run: impl FnOnce()) -> String {
        use std::io::Write;
        use std::sync::Mutex;

        #[derive(Clone)]
        struct W(Arc<Mutex<Vec<u8>>>);
        impl Write for W {
            fn write(&mut self, d: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(d);
                Ok(d.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buf = Arc::new(Mutex::new(Vec::new()));
        let w = W(buf.clone());
        let sub = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || w.clone())
            .finish();
        tracing::subscriber::with_default(sub, run);
        let taken = buf.lock().unwrap().clone();
        String::from_utf8_lossy(&taken).into_owned()
    }

    /// TC-C038, finding N12: the owner switches his lane by writing the lane file while the server runs, and
    /// the turn's line has to follow it. `/health` asks the client live, so a name kept from start-up is the
    /// one thing that can disagree with the call the turn makes.
    #[tokio::test]
    async fn the_turn_line_names_the_lane_of_the_call_it_describes() {
        let dir = tempfile::tempdir().unwrap();
        let lane_file = dir.path().join("model");
        std::fs::write(&lane_file, "first-lane\n").unwrap();
        let mut cfg = Config::for_data_dir(dir.path());
        cfg.qoder.enabled = true;
        cfg.qoder.bin = laned_cli(dir.path(), false);
        cfg.qoder.cwd = dir.path().to_path_buf();
        cfg.qoder.model_file = Some(lane_file.clone());
        cfg.qoder.free_models = vec!["first-lane".into(), "second-lane".into()];
        let st = AppState::build(cfg, None).unwrap();
        assert_eq!(st.turn_model, "first-lane", "the start-up snapshot");
        assert_eq!(st.turn_lane(lucina_llm::Tier::Standard), "first-lane");

        std::fs::write(&lane_file, "second-lane\n").unwrap();
        let text = logged(|| st.set_turn_tier(lucina_llm::Tier::Standard, "not_hard", Some(0.9)));
        let line = text
            .lines()
            .find(|l| l.contains(r#"event="tier""#))
            .unwrap_or_else(|| panic!("no tier line: {text}"));
        assert!(line.contains("second-lane"), "{line}");
        assert!(
            !line.contains("first-lane"),
            "the line names an old lane: {line}"
        );
        // The call the line describes agrees with it, which is the whole point of asking the client.
        let r = st
            .model
            .complete(lucina_llm::ChatRequest::default())
            .await
            .unwrap();
        assert_eq!(r.model, "second-lane", "{line}");

        // A named paid primary keeps its own name: the chain behind it does not answer the turn, so the line
        // must not start naming one of the lanes under it.
        let dir2 = tempfile::tempdir().unwrap();
        let srv = paid_fake().await;
        let mut named = Config::for_data_dir(dir2.path());
        keyed(&mut named, &srv);
        named.model_provider = ModelProvider::DeepSeek;
        named.qoder.enabled = true;
        named.qoder.bin = laned_cli(dir2.path(), false);
        named.qoder.cwd = dir2.path().to_path_buf();
        let paid_name = named.deepseek.model.clone();
        let st2 = AppState::build(named, None).unwrap();
        assert_eq!(st2.turn_model, paid_name);
        for tier in [lucina_llm::Tier::Standard, lucina_llm::Tier::Hard] {
            assert_eq!(st2.turn_lane(tier), paid_name, "{tier:?} named a free lane");
        }
    }

    /// TC-C038, finding 4: the start-up line names the model a turn really asks. Under `raffy` the tailnet
    /// model is a leg of the chain and the CLI is the leg it asks first: a line naming the tailnet model, or
    /// naming the answering leg again as its own backup, points an operator at a call that was never made.
    #[tokio::test]
    async fn the_start_up_line_names_the_model_a_turn_asks() {
        let dir = tempfile::tempdir().unwrap();
        let tailnet = local_fake().await;
        let mut cfg = Config::for_data_dir(dir.path());
        cfg.model_provider = ModelProvider::Raffy;
        cfg.qoder.enabled = true;
        cfg.qoder.bin = free_cli(dir.path());
        cfg.qoder.cwd = dir.path().to_path_buf();
        cfg.raffy = lucina_llm::DeepSeekConfig {
            base_url: tailnet.base_url.clone(),
            model: "qwen3-4b-on-the-tailnet".into(),
            key: lucina_llm::KeySource::Inline("fake-key".into()),
            max_retries: 0,
            ..Default::default()
        };
        let tailnet_model = cfg.raffy.model.clone();
        let mut built: Option<AppState> = None;
        let text = logged(|| {
            built = Some(AppState::build(cfg.clone(), None).unwrap());
        });
        let st = built.unwrap();
        let line = text
            .lines()
            .find(|l| l.contains("turn model: which provider answers first"))
            .unwrap_or_else(|| panic!("no start-up line: {text}"));
        // The leg that answers, named once, with only what stands behind it in the backup list.
        assert!(line.contains("first=efficient"), "{line}");
        assert!(
            !line.contains(&tailnet_model),
            "{line} names a leg a turn does not ask"
        );
        let behind = behind_of(line);
        assert!(
            !behind.contains("qoder-free"),
            "the line lists the answering leg as its own backup: {line}"
        );
        assert!(
            behind.contains("raffy"),
            "the tailnet leg is off the line: {line}"
        );
        // And the line agrees with the call: the CLI answers, and the tailnet model is never asked.
        let r = st
            .model
            .complete(lucina_llm::ChatRequest::default())
            .await
            .unwrap();
        assert_eq!(r.message.text(), "ok");
        assert!(
            tailnet.requests().is_empty(),
            "the tailnet model answered the turn the line says the CLI answers"
        );

        // A named paid primary: its own turns answer under its own name, so the line says it and names no
        // hard lane — the chain, CLI first, stands behind it for a failure, which is what it lists.
        let mut cfg = Config::for_data_dir(dir.path());
        cfg.model_provider = ModelProvider::DeepSeek;
        cfg.qoder.enabled = true;
        cfg.qoder.bin = free_cli(dir.path());
        cfg.qoder.cwd = dir.path().to_path_buf();
        let srv = paid_fake().await;
        keyed(&mut cfg, &srv);
        let paid_name = cfg.deepseek.model.clone();
        let mut built: Option<AppState> = None;
        let text = logged(|| {
            built = Some(AppState::build(cfg.clone(), None).unwrap());
        });
        let st = built.unwrap();
        let line = text
            .lines()
            .find(|l| l.contains("turn model: which provider answers first"))
            .unwrap_or_else(|| panic!("no start-up line: {text}"));
        assert!(line.contains(&format!("first={paid_name}")), "{line}");
        assert!(
            !line.contains("efficient"),
            "the line names a free lane this state's turns do not switch to: {line}"
        );
        assert!(
            behind_of(line).contains("qoder-free"),
            "the chain behind the paid primary is off the line: {line}"
        );
        assert_eq!(st.turn_lane(lucina_llm::Tier::Hard), paid_name);
    }

    /// What the start-up line lists as standing behind the model that answers.
    fn behind_of(line: &str) -> &str {
        line.split("behind=").nth(1).unwrap_or_default()
    }
}
