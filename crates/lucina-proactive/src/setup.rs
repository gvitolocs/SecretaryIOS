//! Wiring: config + secrets → an [`Engine`] with real sources and channels.

use std::sync::Arc;

use anyhow::Result;
use lucina_llm::{ChatModel, DeepSeekConfig};

use crate::channels::{self, BotApi, Channels, Telegram};
use crate::compose::{Composer, LlmComposer, LlmJudge, TemplateComposer, PERSONA_DEFAULT};
use crate::config::{Config, ModelProvider, Secrets};
use crate::engine::{Deps, Engine};
use crate::secretary::{HttpSecretary, NoSecretary, SecretaryApi};
use crate::sources::calendar::CalendarSource;
use crate::sources::health::HealthSource;
use crate::sources::notes::NotesSource;
use crate::sources::reminders::ReminderSource;
use crate::sources::threads::{Judge, ThreadSource};
use crate::sources::{
    node_paths, DeviceFeed, FileDevice, FilePresence, FileReminders, FileTimeline, HealthProbe,
    HonchoMemory, HttpProbe, MemoryFeed, PresenceFeed, ReminderFeed, Source, TimelineFeed,
};
use crate::store::Store;

/// The parts a run can swap (the replay swaps feeds and the probe).
pub struct Parts {
    pub api: Arc<dyn SecretaryApi>,
    pub reminders: Arc<dyn ReminderFeed>,
    pub timeline: Arc<dyn TimelineFeed>,
    pub presence: Arc<dyn PresenceFeed>,
    pub device: Arc<dyn DeviceFeed>,
    pub probe: Arc<dyn HealthProbe>,
    pub memory: Option<Arc<dyn MemoryFeed>>,
    pub model: Option<Arc<dyn ChatModel>>,
    pub telegram: Option<Arc<dyn Telegram>>,
}

/// A DeepSeek-dialect client that answers only when its key is present (Mistral, the tailnet
/// llama-server, and DeepSeek itself all use this type; the free legs are dropped when keyless).
fn keyed(cfg: &DeepSeekConfig) -> Result<Option<Arc<dyn ChatModel>>> {
    let m = lucina_llm::DeepSeek::new(cfg.clone())?;
    Ok(m.has_key().then(|| Arc::new(m) as Arc<dyn ChatModel>))
}

/// The free models in order: Qoder CLI, then Mistral, then the tailnet llama-server — each only when
/// it is usable, and Mistral left out when it is the named paid primary instead of a backup leg.
fn free_chain(secrets: &Secrets) -> Result<Arc<lucina_llm::FreeChain>> {
    let qoder = secrets
        .qoder
        .is_available()
        .then(|| Arc::new(lucina_llm::QoderFree::new(secrets.qoder.clone())));
    let mut legs: Vec<(&'static str, Arc<dyn ChatModel>)> = Vec::new();
    if secrets.model_provider != ModelProvider::Mistral {
        if let Some(m) = keyed(&secrets.mistral)? {
            legs.push(("mistral", m));
        }
    }
    if let Some(r) = keyed(&secrets.raffy)? {
        legs.push(("raffy", r));
    }
    Ok(Arc::new(lucina_llm::FreeChain::new(qoder, legs)))
}

/// What [`build_model`] settled on, kept as the concrete type so the wiring is testable without a
/// network round-trip.
enum Chosen {
    /// The free chain answers (no paid provider named, or the named one has no key).
    Free(Arc<lucina_llm::FreeChain>),
    /// A named paid primary with the free chain behind it and the shared payment-hold file.
    Fallback(Arc<lucina_llm::FallbackModel>),
    /// A named paid primary with nothing free to fall back to.
    Paid(Arc<dyn ChatModel>),
}

/// The model a proactive message is written with. The free chain answers unless a paid provider is
/// named; when one is named and has a key it becomes the primary of a [`lucina_llm::FallbackModel`]
/// over that same chain, sharing lucina-rs's payment-hold file so a `402` costs one request per day
/// instead of one per tick. `None` only when nothing is configured to answer at all.
fn choose_model(cfg: &Config, secrets: &Secrets) -> Result<Option<Chosen>> {
    if !(cfg.compose.llm || cfg.compose.judge) {
        return Ok(None);
    }
    let free = free_chain(secrets)?;
    let has_free = !free.names().is_empty();
    let paid: Option<(Arc<dyn ChatModel>, &'static str)> = match secrets.model_provider {
        ModelProvider::Free => None,
        ModelProvider::DeepSeek => keyed(&secrets.deepseek)?.map(|m| (m, "deepseek")),
        ModelProvider::Mistral => keyed(&secrets.mistral)?.map(|m| (m, "mistral")),
    };
    let (primary, primary_name) = match paid {
        Some(p) => p,
        None => return Ok(has_free.then(|| Chosen::Free(free))),
    };
    // A paid primary with nothing free behind it is used bare; its own retry logic still applies,
    // there is just no fallback to route to.
    if !has_free {
        return Ok(Some(Chosen::Paid(primary)));
    }
    Ok(Some(Chosen::Fallback(Arc::new(
        lucina_llm::FallbackModel::new(
            primary,
            free.clone(),
            primary_name.to_owned(),
            free.first_name().to_owned(),
        )
        .with_payment_state(cfg.paths.node_data_dir.join("model-payment-hold")),
    ))))
}

fn build_model(cfg: &Config, secrets: &Secrets) -> Result<Option<Arc<dyn ChatModel>>> {
    Ok(match choose_model(cfg, secrets)? {
        Some(Chosen::Free(c)) => Some(c),
        Some(Chosen::Fallback(f)) => Some(f),
        Some(Chosen::Paid(p)) => Some(p),
        None => None,
    })
}

/// The model name a request may carry: `compose.model` is written for DeepSeek, so it goes only while
/// DeepSeek really is the primary that answers. Under the free chain, or with a paid Mistral primary,
/// the named model belongs to another provider and every leg answers with its own.
fn compose_model(cfg: &Config, secrets: &Secrets) -> Option<String> {
    let deepseek_answers =
        matches!(secrets.model_provider, ModelProvider::DeepSeek) && secrets.deepseek.key_present();
    deepseek_answers
        .then(|| cfg.compose.model.clone())
        .flatten()
}

/// One line for `lucina-proactive check`: what answers a message, without making a request.
pub fn model_check(cfg: &Config, secrets: &Secrets) -> String {
    match choose_model(cfg, secrets) {
        Ok(Some(Chosen::Free(c))) => format!("free chain: {}", c.names().join(", ")),
        Ok(Some(Chosen::Fallback(f))) => {
            format!("{f:?} (the free chain stands behind the paid primary)")
        }
        Ok(Some(Chosen::Paid(_))) => format!(
            "{} only (no free model configured to fall back to)",
            secrets.model_provider.label()
        ),
        Ok(None) => "no model configured: templates".to_owned(),
        Err(e) => format!("model failed to build: {e}"),
    }
}

pub fn live_parts(cfg: &Config, secrets: &Secrets) -> Result<Parts> {
    let (reminders, timeline, presence, device) = node_paths(&cfg.paths.node_data_dir);
    let api: Arc<dyn SecretaryApi> = match (&secrets.server_url, &secrets.service_token_file) {
        (Some(url), Some(tok)) => Arc::new(HttpSecretary::new(url, tok.clone())?),
        _ => Arc::new(NoSecretary),
    };
    let memory: Option<Arc<dyn MemoryFeed>> = match &secrets.honcho {
        Some(h) => lucina_memory::Memory::new(lucina_memory::MemoryMode::ReadOnly, h.clone())
            .ok()
            .map(|memory| Arc::new(HonchoMemory { memory }) as Arc<dyn MemoryFeed>),
        None => None,
    };
    let model = build_model(cfg, secrets)?;
    let telegram: Option<Arc<dyn Telegram>> = match &secrets.telegram_token {
        Some(t) => Some(Arc::new(BotApi::new(t.clone())?)),
        None => None,
    };
    Ok(Parts {
        api,
        reminders: Arc::new(FileReminders::new(reminders)),
        timeline: Arc::new(FileTimeline::new(timeline)),
        presence: Arc::new(FilePresence::new(presence)),
        device: Arc::new(FileDevice::new(device)),
        probe: Arc::new(HttpProbe::new()?),
        memory,
        model,
        telegram,
    })
}

pub fn persona(cfg: &Config) -> String {
    cfg.compose
        .persona_path
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_else(|| PERSONA_DEFAULT.to_owned())
}

pub fn engine(cfg: Arc<Config>, secrets: &Secrets, store: Arc<dyn Store>, p: Parts) -> Engine {
    let model_name = compose_model(&cfg, secrets);
    let composer: Arc<dyn Composer> = match (&p.model, cfg.compose.llm) {
        (Some(m), true) => Arc::new(LlmComposer {
            model: m.clone(),
            model_name: model_name.clone(),
            persona: persona(&cfg),
            max_chars: cfg.compose.max_chars,
            tz: cfg.tz(),
        }),
        _ => Arc::new(TemplateComposer),
    };
    let judge: Option<Arc<dyn Judge>> = match (&p.model, cfg.compose.judge) {
        (Some(m), true) => Some(Arc::new(LlmJudge {
            model: m.clone(),
            model_name,
            language: cfg.language.clone(),
        })),
        _ => None,
    };
    let mut sources: Vec<Arc<dyn Source>> = Vec::new();
    let sc = &cfg.sources;
    if sc.calendar.enabled {
        sources.push(Arc::new(CalendarSource {
            cfg: cfg.clone(),
            api: p.api.clone(),
            memory: p.memory.clone(),
            timeline: p.timeline.clone(),
        }));
    }
    if sc.reminders.enabled {
        sources.push(Arc::new(ReminderSource {
            cfg: cfg.clone(),
            feed: p.reminders.clone(),
            api: p.api.clone(),
        }));
    }
    if sc.notes.enabled {
        sources.push(Arc::new(NotesSource {
            cfg: cfg.clone(),
            api: p.api.clone(),
        }));
    }
    if sc.timeline.enabled {
        sources.push(Arc::new(ThreadSource {
            cfg: cfg.clone(),
            timeline: p.timeline.clone(),
            judge,
        }));
    }
    if cfg.health.enabled {
        sources.push(Arc::new(HealthSource {
            cfg: cfg.clone(),
            probe: p.probe.clone(),
            env_urls: secrets.env_urls.clone(),
        }));
    }
    let channels = Channels {
        cfg: cfg.channels.clone(),
        api: p.api.clone(),
        sink: channels::sink_from(&cfg.channels),
        telegram: p.telegram.clone(),
        chat_id: secrets.owner_chat_id.clone(),
    };
    Engine::new(Deps {
        cfg,
        store,
        api: p.api,
        sources,
        composer,
        channels,
        presence: p.presence,
        device: p.device,
        timeline: p.timeline,
        reminders: p.reminders,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ModelProvider, Paths};
    use lucina_llm::{KeySource, QoderConfig};

    /// A config-only DeepSeek: an inline key (no file read), nothing else set.
    fn inline(key: &str) -> DeepSeekConfig {
        DeepSeekConfig {
            key: KeySource::Inline(key.to_owned()),
            ..Default::default()
        }
    }

    fn cfg() -> Config {
        Config {
            paths: Paths {
                // A hold file is only read here, never the real data dir.
                node_data_dir: std::env::temp_dir().join("lucina-proactive-wiring-test"),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn secrets(
        model_provider: ModelProvider,
        deepseek: DeepSeekConfig,
        mistral: DeepSeekConfig,
        raffy: DeepSeekConfig,
    ) -> Secrets {
        Secrets {
            model_provider,
            deepseek,
            mistral,
            raffy,
            // The CLI would make this box-dependent; the other legs carry the test.
            qoder: QoderConfig {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn the_free_chain_holds_mistral_then_raffy_in_order() {
        let s = secrets(
            ModelProvider::Free,
            DeepSeekConfig::default(),
            inline("m"),
            inline("r"),
        );
        let chain = free_chain(&s).unwrap();
        assert_eq!(chain.names(), vec!["mistral", "raffy"]);
        assert_eq!(chain.first_name(), "mistral");
    }

    #[test]
    fn a_paid_mistral_is_a_primary_not_also_a_free_leg() {
        // Behind a Mistral primary the chain must not name Mistral twice.
        let s = secrets(
            ModelProvider::Mistral,
            DeepSeekConfig::default(),
            inline("m"),
            DeepSeekConfig::default(),
        );
        assert!(
            free_chain(&s).unwrap().names().is_empty(),
            "the named paid model is not a leg of its own fallback"
        );
    }

    #[test]
    fn a_named_paid_provider_becomes_a_fallback_over_the_chain() {
        let s = secrets(
            ModelProvider::DeepSeek,
            inline("d"),
            inline("m"),
            DeepSeekConfig::default(),
        );
        assert!(
            matches!(choose_model(&cfg(), &s).unwrap(), Some(Chosen::Fallback(_))),
            "deepseek first, the free chain behind it, the shared payment hold"
        );
        assert!(build_model(&cfg(), &s).unwrap().is_some());
    }

    #[test]
    fn a_keyed_deepseek_answers_free_unless_the_owner_asks() {
        // The whole point: an available paid key must not be spent when no provider is named.
        let s = secrets(
            ModelProvider::Free,
            inline("d"),
            inline("m"),
            DeepSeekConfig::default(),
        );
        assert!(matches!(
            choose_model(&cfg(), &s).unwrap(),
            Some(Chosen::Free(_))
        ));
    }

    #[test]
    fn a_paid_primary_with_nothing_free_behind_it_is_bare() {
        let s = secrets(
            ModelProvider::DeepSeek,
            inline("d"),
            DeepSeekConfig::default(),
            DeepSeekConfig::default(),
        );
        assert!(matches!(
            choose_model(&cfg(), &s).unwrap(),
            Some(Chosen::Paid(_))
        ));
    }

    #[test]
    fn nothing_configured_leaves_the_templates() {
        let s = secrets(
            ModelProvider::DeepSeek,
            DeepSeekConfig::default(),
            DeepSeekConfig::default(),
            DeepSeekConfig::default(),
        );
        assert!(choose_model(&cfg(), &s).unwrap().is_none());
    }

    #[test]
    fn no_model_is_built_when_neither_writes_nor_judges() {
        let mut c = cfg();
        c.compose.llm = false;
        c.compose.judge = false;
        let s = secrets(
            ModelProvider::DeepSeek,
            inline("d"),
            inline("m"),
            inline("r"),
        );
        assert!(choose_model(&c, &s).unwrap().is_none());
    }

    // A name written for DeepSeek belongs to no other provider's request.
    #[test]
    fn the_compose_model_name_only_goes_to_the_deepseek_primary() {
        let mut c = cfg();
        c.compose.model = Some("deepseek-reasoner".into());
        let named = |provider: ModelProvider, with_key: bool| {
            let mut s = secrets(
                provider,
                DeepSeekConfig::default(),
                inline("m"),
                inline("r"),
            );
            if with_key {
                s.deepseek = inline("d");
            }
            compose_model(&c, &s)
        };
        assert_eq!(
            named(ModelProvider::DeepSeek, true).as_deref(),
            Some("deepseek-reasoner")
        );
        assert_eq!(named(ModelProvider::Mistral, true), None);
        assert_eq!(named(ModelProvider::Free, true), None);
        // Named without a key: the free chain answers, and it never sees the name either.
        assert_eq!(named(ModelProvider::DeepSeek, false), None);
    }
}
