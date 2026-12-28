//! The JSON-action planner (Node `routeLucinaPlan` without the tier-0 regex
//! classifier): tier-1 intent JSON (`classifyLucinaIntentWithModel`), then a
//! direct plan, a chat reply (`generateReply`) or the full `planResponse`
//! JSON plan. Prompts are verbatim (see `prompts.rs`).

use std::sync::Arc;

use chrono::Utc;
use lucina_llm::{ChatModel, ChatRequest, LlmError, Message};
use lucina_store::recent::clip_memory_for_reply;
use serde_json::{json, Value};

use crate::prompts::{
    looks_like_complex_request, looks_like_reminder_request, looks_like_travel_info,
    looks_like_vulnerable_support, Prompts,
};

pub const INTENT_CONFIDENCE_MIN: f64 = 0.72;

const INTENTS: &[&str] = &[
    "chat",
    "social_greeting",
    "agent_status_check",
    "explicit_memory_recall",
    "temporal_query",
    "continue_current_topic",
    "new_topic",
    "list_reminders",
    "schedule_reminder",
    "calendar_event",
    "generate_image",
    "graph_task",
    "spreadsheet_update",
    "web_crawl",
    "oracle_monitor",
    "model_status",
    "revive_qwen",
    "poko_news_scout_retry",
    "social_post",
    "cursor_task",
    "browser",
    "email.list",
    "email.read",
    "email.send",
    "discord_admin",
    "grocery.purchase",
    "grocery.consume",
    "grocery.finished",
    "grocery.shopping_list.add",
    "grocery.shopping_list.remove",
    "grocery.shopping_list.query",
    "grocery.offer.search",
    "grocery.expense.query",
    "grocery.pantries.query",
    "grocery.price.query",
    "grocery.analytics.query",
    "unknown",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Classification {
    pub intent: String,
    pub confidence: f64,
    pub needs_tools: bool,
    pub reply_mode: String,
    pub scope: String,
}

fn default_reply_mode(intent: &str) -> &'static str {
    match intent {
        "list_reminders"
        | "model_status"
        | "revive_qwen"
        | "oracle_monitor"
        | "poko_news_scout_retry"
        | "spreadsheet_update"
        | "social_post" => "direct",
        "chat"
        | "social_greeting"
        | "agent_status_check"
        | "temporal_query"
        | "continue_current_topic"
        | "new_topic"
        | "explicit_memory_recall" => "chat",
        _ => "full_plan",
    }
}

/// `extractJsonObject`: fenced or bare, first `{` to last `}`.
pub fn extract_json_object(content: &str) -> Option<Value> {
    let text = content.trim();
    let candidate = match text.find("```") {
        Some(start) => {
            let rest = &text[start + 3..];
            let rest = rest
                .strip_prefix("json")
                .or_else(|| rest.strip_prefix("JSON"))
                .unwrap_or(rest);
            rest.find("```")
                .map(|end| rest[..end].trim())
                .unwrap_or(text)
        }
        None => text,
    };
    let (s, e) = (candidate.find('{')?, candidate.rfind('}')?);
    if e <= s {
        return None;
    }
    serde_json::from_str(&candidate[s..=e]).ok()
}

/// `parsePlanModelOutput`: JSON, or salvage the `"text"` of broken JSON.
pub fn parse_plan_output(content: &str) -> Option<Value> {
    if let Some(v) = extract_json_object(content) {
        return Some(v);
    }
    let re = regex::Regex::new(r#""text"\s*:\s*"((?:[^"\\]|\\.)*)"#).ok()?;
    let cap = re
        .captures(content)?
        .get(1)?
        .as_str()
        .trim_end_matches('\\');
    let decoded: String =
        serde_json::from_str(&format!("\"{cap}\"")).unwrap_or_else(|_| cap.to_owned());
    (!decoded.trim().is_empty()).then(|| json!({"action": "reply", "text": decoded.trim()}))
}

tokio::task_local! {
    /// Fixed system text for every model call of the current chat turn (her live game: state, identity and
    /// priority rule). Lives in the system part, so no context trimming (casual shortcut, budgets) can drop it.
    pub static TURN_SYSTEM: String;
    /// Swipe to reply: the earlier message the owner is answering
    /// (`chat::reply::block`). Every user part of the turn's model calls
    /// carries it right before the message (`Prompts::user_block`,
    /// `Prompts::plan_user`), so the casual memory clip never drops it.
    pub static TURN_REPLY: String;
    /// The reply-language line for the turn (`resolve_reply_language`): the language of the owner's
    /// latest message, never of earlier turns or the device. Read by `Prompts::language_rule`.
    pub static TURN_LANG: String;
}

/// The turn's reply-language line ("" outside a turn).
pub fn turn_lang() -> String {
    TURN_LANG
        .try_with(|l| l.trim().to_owned())
        .unwrap_or_default()
}

/// The ack of a page read or web search that runs on her computer, in the turn's language.
pub fn web_read_ack() -> &'static str {
    let line = turn_lang();
    if line.starts_with("Reply language: Danish") {
        "Okay, jeg åbner det i browseren på min computer og vender tilbage."
    } else {
        "Ok, I'm opening it in my computer's browser and will report back."
    }
}

/// What she says when the plan failed twice: no tool-less guess, a short honest line in the turn's
/// language (English outside a turn).
pub fn plan_failed_text() -> &'static str {
    let line = turn_lang();
    if line.starts_with("Reply language: Danish") {
        "Undskyld, jeg fik viklet mig ind i, hvordan jeg skulle håndtere den besked. Kan du sende den igen?"
    } else {
        "Sorry, I got tangled up working out how to handle that message. Could you send it again?"
    }
}

/// The owner's one plain sentence for a model call the provider refused, by the class of the error and
/// in the turn's language (`lang` is [`turn_lang`], so Italian never wins). `None` when the failure is
/// not the provider refusing: a `Decode` error (her own answer was unusable), a status outside the known
/// classes. The caller then keeps its own words. The provider's body, request id and status text stay
/// out of what the owner reads: only the class is spoken. A turn that can ask what holds the graphics
/// card uses [`model_refusal_text_with`] instead, so the gateway's busy answer is not said as an
/// unreachable model.
pub fn model_refusal_text(err: &LlmError, lang: &str) -> Option<&'static str> {
    let (en, da) = match err {
        LlmError::Status { status: 402, .. } => (
            "My model account is out of credit, so I can't answer right now.",
            "Min modelkonto er løbet tør for kredit, så jeg kan ikke svare lige nu.",
        ),
        LlmError::Status {
            status: 401 | 403, ..
        } => (
            "My model sign-in was refused, so I can't answer right now.",
            "Mit model-login blev afvist, så jeg kan ikke svare lige nu.",
        ),
        LlmError::Status { status: 429, .. } => (
            "My model is over its limit right now. Try again in a little while.",
            "Min model har nået sin grænse lige nu. Prøv igen om lidt.",
        ),
        LlmError::Status { status, .. } if (500u16..=599).contains(status) => (
            "I can't reach my model right now. Try again in a little while.",
            "Jeg kan ikke nå min model lige nu. Prøv igen om lidt.",
        ),
        LlmError::Timeout | LlmError::Transport(_) => (
            "I can't reach my model right now. Try again in a little while.",
            "Jeg kan ikke nå min model lige nu. Prøv igen om lidt.",
        ),
        LlmError::NoModel => (
            "No free model is set up here, so I can't answer: qodercli is not available (LUCINA_QODER_BIN, LUCINA_QODER_FALLBACK) and no Mistral key is set (MISTRAL_KEY_FILE).",
            "Der er ingen gratis model sat op her, så jeg kan ikke svare: qodercli er ikke tilgængelig (LUCINA_QODER_BIN, LUCINA_QODER_FALLBACK) og der er ingen Mistral-nøgle (MISTRAL_KEY_FILE).",
        ),
        LlmError::NoKey => (
            "I have no model key set up, so I can't answer.",
            "Jeg har ingen modelnøgle sat op, så jeg kan ikke svare.",
        ),
        // `NoLocalModel` is a notebook's own failure and never answers a turn: the notebook route says it
        // in the crate's words (TC-C038, finding 1).
        LlmError::Decode(_) | LlmError::Status { .. } | LlmError::NoLocalModel => return None,
    };
    Some(if lang.starts_with("Reply language: Danish") {
        da
    } else {
        en
    })
}

/// Who held the graphics card when the local model was told it is busy (LA-C066, TURN-15). The gateway
/// only says that the card is taken; which of the two stories the owner hears is a fact about this
/// machine at that moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardHolder {
    /// Lucina's own picture model: a vision server on the lease, alive or on its way out.
    PictureModel,
    /// Anything else on this machine.
    AnotherJob,
}

impl CardHolder {
    /// Read at the moment of the failure, from the share that owns the vision server. Never waits for
    /// the server and never takes a use of it (see [`crate::share::vision::picture_holds_card`]).
    pub fn read(st: &crate::AppState) -> Self {
        if crate::share::vision::picture_holds_card(st) {
            CardHolder::PictureModel
        } else {
            CardHolder::AnotherJob
        }
    }
}

/// The busy answer, said by who holds the card (LA-C066, TURN-15). Her own picture reader is one story
/// — the card is back when its server is gone — and any other job on the machine is another. Neither
/// repeats a word of what the gateway wrote, and both end with the same few minutes.
const BUSY_PICTURE_EN: &str = "My picture reader is still using the graphics card, so I can't answer yet. Try again in a few minutes.";
const BUSY_PICTURE_DA: &str = "Min billedlæser bruger stadig grafikkortet, så jeg kan ikke svare endnu. Prøv igen om nogle minutter.";
const BUSY_OTHER_EN: &str = "Another job is using the graphics card my model needs, so I can't answer yet. Try again in a few minutes.";
const BUSY_OTHER_DA: &str = "Et andet job bruger grafikkortet, som min model har brug for, så jeg kan ikke svare endnu. Prøv igen om nogle minutter.";

/// The busy answer in the turn's language (`lang` is [`turn_lang`], so Italian never wins).
pub fn gpu_busy_text(card: CardHolder, lang: &str) -> &'static str {
    let (en, da) = match card {
        CardHolder::PictureModel => (BUSY_PICTURE_EN, BUSY_PICTURE_DA),
        CardHolder::AnotherJob => (BUSY_OTHER_EN, BUSY_OTHER_DA),
    };
    if lang.starts_with("Reply language: Danish") {
        da
    } else {
        en
    }
}

/// As [`model_refusal_text`], for the gateway's busy answer (a 503 whose body says the GPU is busy):
/// `card` says who holds the card, so the owner hears that instead of the 5xx class sentence, which
/// hides the cause. Every other error keeps today's words.
pub fn model_refusal_text_with(
    err: &LlmError,
    lang: &str,
    card: CardHolder,
) -> Option<&'static str> {
    if crate::busy_wait::gpu_is_busy(err) {
        return Some(gpu_busy_text(card, lang));
    }
    model_refusal_text(err, lang)
}

/// As [`model_refusal_or`], with the busy answer said by [`model_refusal_text_with`].
pub fn model_refusal_or_with(
    err: &LlmError,
    other: &'static str,
    card: CardHolder,
) -> &'static str {
    model_refusal_text_with(err, &turn_lang(), card).unwrap_or(other)
}

/// As [`model_error_text`], with the busy answer said by [`model_refusal_text_with`].
pub fn model_error_text_with(err: &LlmError, lang: &str, card: CardHolder) -> &'static str {
    match model_refusal_text_with(err, lang, card) {
        Some(text) => text,
        None => model_failure_text(lang),
    }
}

/// What the owner hears when a model call of the turn failed: [`model_refusal_text`] for a provider that
/// refused, `other` (today's words) for everything else. Reads the turn's language. A turn with an
/// AppState in hand uses [`model_refusal_or_with`] instead, which names the card for a busy answer.
pub fn model_refusal_or(err: &LlmError, other: &'static str) -> &'static str {
    model_refusal_text(err, &turn_lang()).unwrap_or(other)
}

/// What the owner reads when a model call failed and the failure is not one of the known classes: an
/// unusable answer (`Decode`), a status nobody named. One plain sentence in the turn's language and
/// never a word of what the provider wrote, which goes to the log instead. It does not ask him to send
/// the message again: the model is the part that is broken.
pub fn model_failure_text(lang: &str) -> &'static str {
    if lang.starts_with("Reply language: Danish") {
        "Mit modelkald gik ikke, så jeg kan ikke svare lige nu."
    } else {
        "My model call did not go through, so I can't answer right now."
    }
}

/// A failed model call said wholly and safely: the class sentence when the provider refused, otherwise
/// [`model_failure_text`]. Nothing here ever carries the provider's body, so nothing here may be shown
/// to the owner without it. `lang` is [`turn_lang`], or the line a caller captured before it left the
/// turn (a spawned job runs outside the turn's task and reads empty). A turn with an AppState in hand
/// uses [`model_error_text_with`] instead, which names the card for a busy answer.
pub fn model_error_text(err: &LlmError, lang: &str) -> &'static str {
    match model_refusal_text(err, lang) {
        Some(text) => text,
        None => model_failure_text(lang),
    }
}

/// Which language the reply uses: the one `lucina-intent` chooser — the owner's own text first; with no
/// text of its own (a bare link, a photo, a file) the language of his recent messages, newest first; then
/// English. An Italian message is answered in English. Never the device locale or his location.
/// `recent_owner` is newest first.
pub fn resolve_reply_language<S: AsRef<str>>(
    owner_text: &str,
    recent_owner: &[S],
) -> lucina_intent::lang::ReplyLang {
    lucina_intent::lang::ReplyLang::pick(
        owner_text,
        recent_owner,
        lucina_intent::lang::ReplyLang::En,
    )
}

/// The language of the owner's own CONTENT (a shared note or link) for reading and
/// summarising: English, Italian or Danish — the input language, which may well be
/// Italian. This is NOT a reply language ([`resolve_reply_language`] answers only in
/// English or Danish); it drives extraction prompts, not what Lucina writes back.
pub fn resolve_content_language<S: AsRef<str>>(
    owner_text: &str,
    recent_owner: &[S],
) -> lucina_intent::lang::Lang {
    use lucina_intent::lang::{detect, Lang};
    detect(owner_text)
        .or_else(|| recent_owner.iter().find_map(|t| detect(t.as_ref())))
        .unwrap_or(Lang::En)
}

/// The owner's recent plain messages in chat_id, newest first (share wrappers are skipped: they hold
/// English instructions and extracted content, not his words).
pub fn recent_owner_texts(recent: &lucina_store::recent::RecentChat, chat_id: &str) -> Vec<String> {
    recent
        .turns(chat_id)
        .into_iter()
        .rev()
        .filter(|t| t.role == "user" && !t.text.contains("<Shared content>"))
        .take(6)
        .map(|t| t.text)
        .collect()
}

/// `Reply language: X ...` for the turn, resolved from the owner's text and recent messages.
/// The line describes his message in its own (input) language: an Italian message keeps the
/// stronger reminder (answered in English, never in Italian) instead of being mislabelled English.
pub fn reply_language_line(
    recent: &lucina_store::recent::RecentChat,
    chat_id: &str,
    owner_text: &str,
) -> String {
    let content = resolve_content_language(owner_text, &recent_owner_texts(recent, chat_id));
    lucina_intent::lang::language_line(content)
}

/// Last thing the planner reads, after the game block: the answer is one JSON object.
pub const PLAN_JSON_REMINDER: &str = "Output format: reply with exactly one JSON object for the owner's latest message (the schema above) and no text outside it. Put prose only inside the \"text\" field.";

/// Re-ask text when a reply came back as tool-call markup.
pub const NO_TOOL_MARKUP_RULE: &str = "You have no tools in this reply. Answer in plain text only; never write tool calls, function-call tags or other markup.";

/// What the owner sees when the model keeps answering in tool-call markup.
pub const TOOL_MARKUP_FAILURE: &str =
    "I couldn't put that into words just now. Please send it once more.";

/// Sent after a plan answer that was not JSON.
pub const PLAN_REPAIR_PROMPT: &str = "Your previous output was not a valid JSON object. Return only the JSON object for this turn, using the schema above, for the owner's latest message only. No text outside the JSON.";

/// The current turn's reply block ("" outside a turn or with no `replyTo`).
pub fn turn_reply() -> String {
    TURN_REPLY
        .try_with(|r| r.trim().to_owned())
        .unwrap_or_default()
}

/// `system` plus the turn's fixed system text (none for the intent classifier, or outside a chat turn).
pub fn with_turn_system(system: String, purpose: &str) -> String {
    if purpose == "intent" {
        return system;
    }
    match TURN_SYSTEM.try_with(|g| g.trim().to_owned()) {
        Ok(g) if !g.is_empty() => format!("{system}\n\n{g}"),
        _ => system,
    }
}

pub struct Planner {
    pub model: Arc<dyn ChatModel>,
    pub prompts: Prompts,
}

pub struct TurnInput<'a> {
    pub user_text: &'a str,
    pub memory: &'a str,
    pub user_label: &'a str,
    pub platform: &'a str,
    /// The device the owner is talking through (`crate::device::jev_device_of_turn`): Jev's state
    /// carries it as a fact. Empty: not known, nothing is added.
    pub device: &'a str,
}

impl Planner {
    fn request(
        system: String,
        user: String,
        temperature: f32,
        purpose: &'static str,
    ) -> ChatRequest {
        ChatRequest {
            messages: vec![
                Message::system(with_turn_system(system, purpose)),
                Message::user(user),
            ],
            temperature: Some(temperature),
            purpose,
            ..ChatRequest::default()
        }
    }

    async fn complete(
        &self,
        system: String,
        user: String,
        temperature: f32,
        purpose: &'static str,
    ) -> Result<String, LlmError> {
        let r = self
            .model
            .complete(Self::request(system, user, temperature, purpose))
            .await?;
        Ok(r.message.text().to_owned())
    }

    /// [`complete`](Self::complete) for text the owner reads or hears as it is: in a streamed voice turn
    /// (`crate::voice`) the model's deltas go to the turn's sink as they arrive.
    async fn complete_reply(
        &self,
        system: String,
        user: String,
        temperature: f32,
        purpose: &'static str,
    ) -> Result<String, LlmError> {
        if !crate::voice::streaming() {
            return self.complete(system, user, temperature, purpose).await;
        }
        let r = self
            .model
            .complete_streaming(
                Self::request(system, user, temperature, purpose),
                &mut |d| crate::voice::delta(d),
            )
            .await?;
        Ok(r.message.text().to_owned())
    }

    /// `generateReply`.
    pub async fn generate_reply(
        &self,
        t: &TurnInput<'_>,
        extra_system: &str,
        knowledge: &str,
        purpose: &'static str,
    ) -> Result<String, LlmError> {
        let system = self.prompts.reply_system(
            t.platform,
            t.user_text,
            t.memory,
            extra_system,
            knowledge,
            Utc::now(),
        );
        let user = Prompts::user_block(t.user_label, t.memory, t.user_text);
        let mut text = self
            .complete_reply(system.clone(), user.clone(), 0.6, purpose)
            .await?;
        if lucina_llm::has_tool_markup(&text) {
            // The model wrote tool-call markup as its answer (this path has no tools): ask once more for plain
            // text, then admit the failure rather than show the markup to the owner. The retry is not
            // streamed: in a voice turn its text goes out in the `reply` event, as a replacement.
            tracing::warn!(purpose, "reply contained tool-call markup; re-asking once");
            text = self
                .complete(
                    format!("{system} {NO_TOOL_MARKUP_RULE}"),
                    user,
                    0.6,
                    purpose,
                )
                .await?;
            if lucina_llm::has_tool_markup(&text) {
                return Ok(TOOL_MARKUP_FAILURE.into());
            }
        }
        Ok(if text.trim().is_empty() {
            "I could not generate a reply.".into()
        } else {
            text
        })
    }

    /// `generateSkillReply`.
    pub async fn generate_skill_reply(
        &self,
        t: &TurnInput<'_>,
        skill_name: &str,
        skill_result: &str,
        instruction: &str,
    ) -> Result<String, LlmError> {
        let (user, extra, knowledge) =
            self.prompts
                .skill_reply_parts(t.user_text, skill_name, skill_result, instruction);
        let inner = TurnInput {
            user_text: &user,
            ..*t
        };
        self.generate_reply(&inner, &extra, &knowledge, "heavy-reply")
            .await
    }

    /// Tier 1 intent classifier: the model's JSON (`None` when it was not
    /// JSON). `t.memory` is the recent-turn context (Node passes the
    /// classifier only that).
    pub async fn classify_json(&self, t: &TurnInput<'_>) -> Result<Option<Value>, LlmError> {
        let content = self
            .complete(
                self.prompts.intent_system(),
                Prompts::intent_user(t.platform, t.user_label, t.memory, t.user_text),
                0.0,
                "intent",
            )
            .await?;
        let text = content.trim();
        // Node `extractJsonObject`: first `{` to last `}`.
        let parsed = match (text.find('{'), text.rfind('}')) {
            (Some(a), Some(b)) if b > a => serde_json::from_str::<Value>(&text[a..=b]).ok(),
            _ => None,
        };
        if parsed.is_none() {
            tracing::warn!("intent classifier output was not JSON");
        }
        Ok(parsed)
    }

    /// `routeLucinaPlan` with the classification the turn already made
    /// (`precomputedClassification`): full plan, chat reply (with capability
    /// hints on non-casual replies), a direct plan, or the full plan.
    pub async fn route_classified(
        &self,
        t: &TurnInput<'_>,
        c: &lucina_intent::tier0::Classification,
        s: &lucina_intent::heuristics::Settings,
        capability_hints: bool,
    ) -> Result<Value, LlmError> {
        use lucina_intent::heuristics::{looks_like_complex, looks_like_vulnerable_support};
        use lucina_intent::tier0::{direct_plan, is_misrouted, should_use_full_plan};
        if !s.intent_router || should_use_full_plan(c, t.user_text, s) {
            return self.plan_response(t).await;
        }
        if c.reply_mode == "chat" || c.intent == "chat" {
            let casual =
                !looks_like_complex(t.user_text, s) && !looks_like_vulnerable_support(t.user_text);
            let knowledge = if casual {
                String::new()
            } else {
                self.prompts.operator_brief.clone()
            };
            let memory = clip_memory_for_reply(t.memory, if casual { 1600 } else { 4000 });
            let extra = if casual {
                "Reply like a normal Telegram chat. One or two short sentences. No capability menus."
            } else {
                ""
            };
            let inner = TurnInput {
                memory: &memory,
                ..*t
            };
            let raw = self
                .generate_reply(&inner, extra, &knowledge, "reply")
                .await?;
            let text = if casual {
                raw.trim().to_owned()
            } else {
                lucina_intent::hints::append_capability_hints(&raw, t.user_text, capability_hints)
            };
            return Ok(json!({"action": "reply", "text": text}));
        }
        if let Some(p) = direct_plan(c, t.user_text, t.memory, s) {
            if !is_misrouted(c, t.user_text, t.memory) {
                return Ok(p);
            }
            tracing::warn!(intent = %c.intent, "lucina tier0 tool intent ignored for chat message");
        }
        self.plan_response(t).await
    }

    /// Tier 1 intent classifier. A parse failure is `unknown`/`full_plan`.
    pub async fn classify(&self, t: &TurnInput<'_>) -> Result<Classification, LlmError> {
        let content = self
            .complete(
                self.prompts.intent_system(),
                Prompts::intent_user(t.platform, t.user_label, t.memory, t.user_text),
                0.0,
                "intent",
            )
            .await?;
        let Some(v) = extract_json_object(&content) else {
            tracing::warn!("intent classifier output was not JSON");
            return Ok(Classification {
                intent: "unknown".into(),
                confidence: 0.0,
                needs_tools: false,
                reply_mode: "full_plan".into(),
                scope: "all".into(),
            });
        };
        let mut intent = v["intent"]
            .as_str()
            .filter(|i| INTENTS.contains(i))
            .unwrap_or("unknown")
            .to_owned();
        if intent == "oracle_monitor" && !self.prompts.oracle_monitor_enabled {
            intent = "chat".into();
        }
        if intent == "list_reminders" && looks_like_travel_info(t.user_text) {
            intent = "chat".into();
        }
        let reply_mode = v["reply_mode"]
            .as_str()
            .filter(|m| ["direct", "chat", "after_tool", "full_plan"].contains(m))
            .map(str::to_owned)
            .unwrap_or_else(|| default_reply_mode(&intent).into());
        let confidence = v["confidence"]
            .as_f64()
            .or_else(|| v["confidence"].as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        Ok(Classification {
            intent,
            confidence,
            needs_tools: v["needs_tools"].as_bool().unwrap_or(false),
            reply_mode,
            scope: if v["scope"] == "today" {
                "today".into()
            } else {
                "all".into()
            },
        })
    }

    pub fn should_use_full_plan(c: &Classification, user_text: &str) -> bool {
        c.confidence < INTENT_CONFIDENCE_MIN
            || c.intent == "unknown"
            || c.reply_mode == "full_plan"
            || c.reply_mode == "after_tool"
            || (c.needs_tools && c.reply_mode != "direct")
            || ((c.intent == "chat" || c.reply_mode == "chat")
                && looks_like_complex_request(user_text, "")
                && !looks_like_vulnerable_support(user_text)
                && actionable(user_text))
    }

    /// One plan call (JSON mode): the text and the finish reason.
    async fn plan_call(
        &self,
        messages: Vec<Message>,
    ) -> Result<(String, Option<String>), LlmError> {
        let r = self
            .model
            .complete(ChatRequest {
                messages,
                temperature: Some(0.2),
                purpose: "plan",
                json_object: true,
                ..ChatRequest::default()
            })
            .await?;
        Ok((r.message.text().to_owned(), r.finish_reason))
    }

    /// `planResponse` (Lucina): the JSON plan plus Node's post-processing. The request asks for JSON
    /// mode; a reply that still is not JSON gets one repair retry before the caller falls back.
    pub async fn plan_response(&self, t: &TurnInput<'_>) -> Result<Value, LlmError> {
        // A spoken turn that needs the JSON plan has nothing to say for seconds (docs/lucinavoice-protocol.md
        // section 6): the caller hears "One moment…" once (the sink ignores it after the first words).
        crate::voice::ack(crate::voice::ack_text());
        let system = format!(
            "{}\n\n{PLAN_JSON_REMINDER}",
            with_turn_system(
                self.prompts.plan_system_for(t.user_text, Utc::now()),
                "plan"
            )
        );
        let user = Prompts::plan_user(t.platform, t.user_label, t.memory, t.user_text);
        let mut messages = vec![Message::system(system), Message::user(user)];
        let (mut content, finish) = self.plan_call(messages.clone()).await?;
        let mut parsed = parse_plan_output(&content);
        if parsed.is_none() {
            tracing::warn!(
                chars = content.chars().count(),
                finish = ?finish,
                head = %content.chars().take(80).collect::<String>().replace('\n', " "),
                "plan output was not JSON; retrying once"
            );
            if !content.trim().is_empty() {
                messages.push(Message::assistant(content.clone()));
            }
            messages.push(Message::user(PLAN_REPAIR_PROMPT));
            let (again, _) = self.plan_call(messages).await?;
            parsed = parse_plan_output(&again);
            if parsed.is_none() {
                // Both answers, raw (capped), so a failing turn can be debugged from the journal.
                tracing::warn!(
                    first = %content.chars().take(2000).collect::<String>(),
                    retry = %again.chars().take(2000).collect::<String>(),
                    "plan output was not JSON twice"
                );
            }
            content = again;
        }
        let parsed = parsed
            .ok_or_else(|| LlmError::Decode("No JSON object found in model response".into()))?;
        let action = parsed["action"].as_str().unwrap_or("reply").to_owned();
        let s = |k: &str| parsed[k].as_str().unwrap_or("").trim().to_owned();
        if looks_like_reminder_request(t.user_text)
            && (action == "reply" || action == "cursor_task")
        {
            let due = if s("dueDate").is_empty() {
                t.user_text.trim().to_owned()
            } else {
                s("dueDate")
            };
            return Ok(
                json!({"action": "schedule_reminder", "text": s("text"), "dueDate": due, "ack": "I will schedule that reminder now."}),
            );
        }
        Ok(match action.as_str() {
            "schedule_reminder" => {
                json!({"action": "schedule_reminder", "text": s("text"), "dueDate": s("dueDate"), "ack": if s("ack").is_empty() { "I will schedule that reminder now.".into() } else { s("ack") }})
            }
            "calendar_event" => {
                json!({"action": "calendar_event", "title": s("title"), "start": s("start"), "end": s("end"), "location": s("location")})
            }
            "social_post_task" => json!({"action": "poko_news_scout_retry", "ack": s("ack")}),
            "oracle_monitor_task" if !self.prompts.oracle_monitor_enabled => json!({
                "action": "reply",
                "text": format!("Su {} il monitor SSH Oracle è disabilitato. Per Poko/Bot Hospital uso peer1.", self.prompts.host_label),
            }),
            "generate_image"
            | "web_crawl_task"
            | "cursor_task"
            | "graph_task"
            | "spreadsheet_update_task"
            | "poko_news_scout_retry"
            | "oracle_monitor_task"
            | "model_status_task"
            | "revive_qwen_task"
            | "discord_admin_task"
            | "delegate_task"
            | "computer_task"
            | "game_hint"
            | "game_start"
            | "game_pause" => parsed.clone(),
            _ => {
                let text = if s("text").is_empty() {
                    content.trim().to_owned()
                } else {
                    s("text")
                };
                if lucina_llm::has_tool_markup(&text) {
                    // The caller falls back to a plain reply, which guards against the markup too.
                    return Err(LlmError::Decode("tool-call markup in the plan text".into()));
                }
                json!({"action": "reply", "text": text})
            }
        })
    }

    /// `buildDirectPlan` for the intents the classifier can settle alone.
    fn direct_plan(c: &Classification) -> Option<Value> {
        Some(match c.intent.as_str() {
            "list_reminders" => json!({"action": "list_reminders", "scope": c.scope}),
            "schedule_reminder" => {
                json!({"action": "schedule_reminder", "text": "", "dueDate": "", "ack": "I will schedule that reminder now."})
            }
            "calendar_event" => json!({"action": "calendar_event"}),
            "model_status" => {
                json!({"action": "model_status_task", "ack": "Checking which model is loaded now."})
            }
            "revive_qwen" => {
                json!({"action": "revive_qwen_task", "ack": "Bringing Qwen 3.8 back onto the GPU now."})
            }
            "poko_news_scout_retry" | "social_post" => {
                json!({"action": "poko_news_scout_retry", "ack": "Starting the Bot Hospital on Poko (peer1) and retrying the news scout now."})
            }
            "spreadsheet_update" => {
                json!({"action": "spreadsheet_update_task", "ack": "Checking the Google Sheet and trying to update it now."})
            }
            "cursor_task" => {
                json!({"action": "cursor_task", "ack": "Starting Harness with local Qwen on nezopt for this task now."})
            }
            _ => return None,
        })
    }

    /// Route a turn: `(plan, classification)`.
    pub async fn route(
        &self,
        t: &TurnInput<'_>,
        extra_system: &str,
    ) -> Result<(Value, Classification), LlmError> {
        let c = self.classify(t).await?;
        tracing::info!(intent = %c.intent, confidence = c.confidence, reply_mode = %c.reply_mode, "lucina intent classified");
        if c.intent.starts_with("grocery.") {
            // Grocery turns run the shopping tool (Node: the deterministic grocery pipeline).
            return Ok((json!({"action": "grocery"}), c));
        }
        if Self::should_use_full_plan(&c, t.user_text) {
            return Ok((self.plan_response(t).await?, c));
        }
        if c.reply_mode == "chat" || c.intent == "chat" {
            let casual = !looks_like_complex_request(t.user_text, t.memory)
                && !looks_like_vulnerable_support(t.user_text);
            let knowledge = if casual {
                String::new()
            } else {
                self.prompts.operator_brief.clone()
            };
            let memory = clip_memory_for_reply(t.memory, if casual { 1600 } else { 4000 });
            let extra = if casual {
                format!("Reply like a normal Telegram chat. One or two short sentences. No capability menus. {extra_system}")
            } else {
                extra_system.to_owned()
            };
            let inner = TurnInput {
                memory: &memory,
                ..*t
            };
            let text = self
                .generate_reply(&inner, extra.trim(), &knowledge, "reply")
                .await?;
            return Ok((json!({"action": "reply", "text": text.trim()}), c));
        }
        if let Some(p) = Self::direct_plan(&c) {
            return Ok((p, c));
        }
        Ok((self.plan_response(t).await?, c))
    }
}

/// Simplified `looksLikeActionableLucinaRequest`.
fn actionable(text: &str) -> bool {
    regex::Regex::new(r"(?i)^(please |per favore )?(crea|create|genera|generate|fai|make|aggiorna|update|scrivi|write|controlla|check|apri|open|esegui|run|installa|install|pubblica|publish|manda|send|imposta|set|metti|aggiungi|add)\b")
        .map(|r| r.is_match(text.trim()))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_extraction() {
        assert_eq!(
            extract_json_object("```json\n{\"action\":\"reply\",\"text\":\"ciao\"}\n```").unwrap()
                ["text"],
            "ciao"
        );
        assert_eq!(
            extract_json_object("Sure: {\"a\": {\"b\": 1}} ok").unwrap()["a"]["b"],
            1
        );
        assert!(extract_json_object("no json").is_none());
        assert_eq!(
            parse_plan_output("{\"action\":\"reply\",\"text\":\"Ciao, come st").unwrap()["text"],
            "Ciao, come st"
        );
    }

    // ---- the sentence for a model that refuses (LA-C060)

    /// A body as the provider wrote it on 2026-11-26: none of it may reach the owner.
    const BODY: &str = r#"{"error":{"message":"Insufficient Balance (request_id: 8a1b2c)","type":"insufficient_balance_error"}}"#;

    #[test]
    fn every_refusal_class_has_its_sentence_in_both_languages() {
        use lucina_intent::lang::{language_line, Lang};
        let (en, da, it) = (
            language_line(Lang::En),
            language_line(Lang::Da),
            // An Italian message is answered in English.
            language_line(Lang::It),
        );
        let status = |code: u16| LlmError::Status {
            status: code,
            body: BODY.into(),
        };
        let cases = [
            (
                status(402),
                "My model account is out of credit, so I can't answer right now.",
                "Min modelkonto er løbet tør for kredit, så jeg kan ikke svare lige nu.",
            ),
            (
                status(401),
                "My model sign-in was refused, so I can't answer right now.",
                "Mit model-login blev afvist, så jeg kan ikke svare lige nu.",
            ),
            (
                status(403),
                "My model sign-in was refused, so I can't answer right now.",
                "Mit model-login blev afvist, så jeg kan ikke svare lige nu.",
            ),
            (
                status(429),
                "My model is over its limit right now. Try again in a little while.",
                "Min model har nået sin grænse lige nu. Prøv igen om lidt.",
            ),
            (
                status(503),
                "I can't reach my model right now. Try again in a little while.",
                "Jeg kan ikke nå min model lige nu. Prøv igen om lidt.",
            ),
            (
                status(500),
                "I can't reach my model right now. Try again in a little while.",
                "Jeg kan ikke nå min model lige nu. Prøv igen om lidt.",
            ),
            (
                LlmError::Timeout,
                "I can't reach my model right now. Try again in a little while.",
                "Jeg kan ikke nå min model lige nu. Prøv igen om lidt.",
            ),
            (
                LlmError::Transport(BODY.into()),
                "I can't reach my model right now. Try again in a little while.",
                "Jeg kan ikke nå min model lige nu. Prøv igen om lidt.",
            ),
            (
                LlmError::NoKey,
                "I have no model key set up, so I can't answer.",
                "Jeg har ingen modelnøgle sat op, så jeg kan ikke svare.",
            ),
        ];
        for (err, english, danish) in cases {
            assert_eq!(model_refusal_text(&err, &en), Some(english), "{err}");
            assert_eq!(model_refusal_text(&err, &da), Some(danish), "{err}");
            assert_eq!(model_refusal_text(&err, &it), Some(english), "{err}");
            // No provider body, request id, key name or status text in what the owner reads.
            for line in [english, danish] {
                for leak in [
                    "Insufficient",
                    "request_id",
                    "8a1b2c",
                    "error",
                    "402",
                    "sk-",
                ] {
                    assert!(!line.contains(leak), "{line} carries {leak}");
                }
                assert!(!line.contains(BODY), "{line} carries the body");
            }
        }
        // No turn language pinned (outside a turn) is English, like `plan_failed_text`.
        assert_eq!(
            model_refusal_text(&status(402), ""),
            Some("My model account is out of credit, so I can't answer right now.")
        );
    }

    #[tokio::test]
    async fn a_failure_that_is_not_the_provider_refusing_keeps_todays_words() {
        use lucina_intent::lang::{language_line, Lang};
        let da = language_line(Lang::Da);
        // Her own answer was unusable, and a status of no known class: the caller's own words.
        for err in [
            LlmError::Decode("No JSON object found in model response".into()),
            LlmError::Status {
                status: 400,
                body: BODY.into(),
            },
            LlmError::Status {
                status: 404,
                body: BODY.into(),
            },
        ] {
            assert_eq!(model_refusal_text(&err, &da), None, "{err}");
        }
        // `model_refusal_or` reads the turn language and falls back to the line it is given.
        let own_words = TURN_LANG
            .scope(da.clone(), async {
                model_refusal_or(&LlmError::Decode("no json".into()), "today's words")
            })
            .await;
        let refused = TURN_LANG
            .scope(da, async {
                model_refusal_or(
                    &LlmError::Status {
                        status: 402,
                        body: BODY.into(),
                    },
                    "today's words",
                )
            })
            .await;
        assert_eq!(own_words, "today's words");
        assert_eq!(
            refused,
            "Min modelkonto er løbet tør for kredit, så jeg kan ikke svare lige nu."
        );
    }

    /// A failure of no known class has a sentence of its own too: the share and the job paths have
    /// nothing else to say, and "the provider's own words" is never an option.
    #[test]
    fn a_model_failure_of_no_known_class_is_said_plainly_too() {
        use lucina_intent::lang::{language_line, Lang};
        let en = language_line(Lang::En);
        let da = language_line(Lang::Da);
        let unknown = |status: u16| LlmError::Status {
            status,
            body: BODY.into(),
        };
        let plain_en = "My model call did not go through, so I can't answer right now.";
        let plain_da = "Mit modelkald gik ikke, så jeg kan ikke svare lige nu.";
        for err in [
            unknown(400),
            unknown(404),
            unknown(422),
            LlmError::Decode("No JSON object found in model response".into()),
        ] {
            assert_eq!(model_refusal_text(&err, &en), None, "{err}");
            assert_eq!(model_error_text(&err, &en), plain_en, "{err}");
            assert_eq!(model_error_text(&err, &da), plain_da, "{err}");
            for leak in [
                "Insufficient",
                "Balance",
                "request_id",
                "8a1b2c",
                "sk-",
                "error",
            ] {
                assert!(!model_error_text(&err, &en).contains(leak), "{err}: {leak}");
                assert!(!model_error_text(&err, &da).contains(leak), "{err}: {leak}");
            }
        }
        // A known class keeps its own sentence: the plain one never replaces it.
        assert_eq!(
            model_error_text(&unknown(402), &da),
            "Min modelkonto er løbet tør for kredit, så jeg kan ikke svare lige nu."
        );
        // Italian is not a reply language, and neither is the empty line outside a turn.
        assert_eq!(model_failure_text(&language_line(Lang::It)), plain_en);
        assert_eq!(model_failure_text(""), plain_en);
    }

    // ---- the JSON plan: JSON mode, one repair retry, language and the game block

    use lucina_llm::ScriptedModel;

    fn planner(model: &Arc<ScriptedModel>) -> Planner {
        Planner {
            model: model.clone(),
            prompts: Prompts::minimal("Lucina"),
        }
    }

    fn turn<'a>(text: &'a str, memory: &'a str) -> TurnInput<'a> {
        TurnInput {
            user_text: text,
            memory,
            user_label: "Giuseppe",
            platform: "secretary",
            device: "",
        }
    }

    /// The 10:59 and 11:00 turns of 2026-10-28, with her old Italian turns in the context and the game block
    /// that every owner turn carried in the system part.
    const MEMORY: &str = "Recent chat turns (most recent last; stamps show when each turn happened):\n[28/10 10:58 Europe/Copenhagen] user: Ho fatto la lavanderia, poi vado alla posta per il pacco\n[28/10 10:58 Europe/Copenhagen] assistant: Va bene, ti preparo il giro delle commissioni.";

    #[tokio::test]
    async fn the_plan_request_is_json_mode_and_ends_with_the_format_reminder() {
        let model = Arc::new(ScriptedModel::new());
        model.push_text(r#"{"action":"reply","text":"At 12:00."}"#);
        let game = crate::bridges::game_block(
            &json!({"running": false, "actions": 17274, "events": ["a", "b"]}),
            "MODE: Dialog\nLOCATION: CHAMPIONS_ROOM",
            false,
        );
        let plan = TURN_SYSTEM
            .scope(game, async {
                planner(&model)
                    .plan_response(&turn(
                        "You know what time is the meeting therese è teresa",
                        MEMORY,
                    ))
                    .await
            })
            .await
            .unwrap();
        assert_eq!(plan["text"], "At 12:00.");
        let reqs = model.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].json_object, "JSON mode");
        assert_eq!(reqs[0].purpose, "plan");
        let system = reqs[0].messages[0].text();
        assert!(
            system.ends_with(PLAN_JSON_REMINDER),
            "the last words are the format"
        );
        assert!(system.contains("Reply language: English"));
        assert!(
            system.contains("CHAMPIONS_ROOM"),
            "the paused game stays as information"
        );
        assert!(!system.contains("This Pokémon Red run is YOU: your own playing self"));
        assert!(system.contains("Never flatly deny what you said earlier"));
        // Size of what a failing turn sent: the verbatim system prompt is most of it.
        let user = reqs[0].messages[1].text();
        eprintln!(
            "plan prompt chars: system={} user={}",
            system.chars().count(),
            user.chars().count()
        );
        assert!(user.contains("Message:\nYou know what time is the meeting therese è teresa"));
    }

    #[tokio::test]
    async fn a_prose_answer_gets_one_repair_retry() {
        let model = Arc::new(ScriptedModel::new());
        model.push_text("Alle 12:00 hai Therese zoom, non Teresa.");
        model.push_text(r#"{"action":"reply","text":"Therese zoom is at 12:00."}"#);
        let plan = planner(&model)
            .plan_response(&turn(
                "You know what time is the meeting therese è teresa",
                MEMORY,
            ))
            .await
            .unwrap();
        assert_eq!(plan["action"], "reply");
        assert_eq!(plan["text"], "Therese zoom is at 12:00.");
        let reqs = model.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 2);
        assert!(reqs.iter().all(|r| r.json_object));
        let retry = &reqs[1].messages;
        assert_eq!(
            retry.len(),
            4,
            "system, user, her previous output, the repair request"
        );
        assert_eq!(retry[2].text(), "Alle 12:00 hai Therese zoom, non Teresa.");
        assert!(retry[3]
            .text()
            .contains("Return only the JSON object for this turn"));
    }

    #[tokio::test]
    async fn two_non_json_answers_fail_so_the_caller_can_fall_back() {
        let model = Arc::new(ScriptedModel::new());
        model.push_text("prose");
        model.push_text("more prose");
        let err = planner(&model)
            .plan_response(&turn("Cancella", ""))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("No JSON object found"));
        assert_eq!(model.request_count(), 2, "exactly one retry");
    }

    #[tokio::test]
    async fn the_fallback_reply_answers_the_latest_message_in_its_language() {
        let model = Arc::new(ScriptedModel::new());
        model.push_text("It is at 12:00.");
        let t = turn("You know what time is the meeting therese è teresa", MEMORY);
        let text = planner(&model)
            .generate_reply(&t, crate::prompts::PLAN_FALLBACK_RULE, "", "reply")
            .await
            .unwrap();
        assert_eq!(text, "It is at 12:00.");
        let reqs = model.requests.lock().unwrap().clone();
        let system = reqs[0].messages[0].text();
        assert!(system.contains("Answer ONLY the owner's latest message"));
        assert!(system.contains("never answer an older topic"));
        assert!(system.contains("Reply language: English"));
        assert!(!reqs[0].json_object);
    }

    #[test]
    fn the_reply_language_is_the_owner_s_own_text_then_his_recent_messages_then_english() {
        use lucina_intent::lang::ReplyLang;
        let none: [&str; 0] = [];
        // His own text wins, whatever came before.
        assert_eq!(
            resolve_reply_language(
                "You know what time is the meeting therese è teresa",
                &["Di cosa stai parlando?"]
            ),
            ReplyLang::En
        );
        assert_eq!(
            resolve_reply_language("Explode outlook in your sandbox", &["Cancella"]),
            ReplyLang::En
        );
        // An Italian message is answered in English, never Italian.
        assert_eq!(
            resolve_reply_language("Di cosa stai parlando?", &["hello there my friend"]),
            ReplyLang::En
        );
        // A Danish message is answered in Danish.
        assert_eq!(
            resolve_reply_language("hvad har jeg i kalenderen i morgen", &none),
            ReplyLang::Da
        );
        // No text of its own (a bare link, a photo, a file): his recent messages, newest first, then English.
        let recent = [
            "ok",
            "Ho fatto la lavanderia, poi vado alla posta per il pacco",
            "hello there my friend",
        ];
        assert_eq!(resolve_reply_language("", &recent), ReplyLang::En);
        assert_eq!(
            resolve_reply_language("📎 The Little Mermaid (statue)", &recent[..1]),
            ReplyLang::En
        );
        assert_eq!(resolve_reply_language("", &none), ReplyLang::En);
        // The exact texts that came back in Danish on 2026-10-26/27: Italian input,
        // answered in English — never Danish, never Italian.
        for t in [
            "[selftest] Comprare: latte, uova, pane integrale, 2 limoni",
            "[selftest] promemoria: chiamare il dentista domani alle 10",
            "[selftest] tre foto: cosa hanno in comune?",
        ] {
            assert_eq!(resolve_reply_language(t, &none), ReplyLang::En, "{t}");
        }
        assert_eq!(
            resolve_reply_language(
                "https://en.wikipedia.org/wiki/The_Little_Mermaid_(statue)",
                &none
            ),
            ReplyLang::En
        );
    }

    #[test]
    fn recent_owner_texts_skip_share_wrappers_and_assistant_turns() {
        let recent = lucina_store::recent::RecentChat::new(None);
        let now = Utc::now();
        recent.append("s", "user", "Ho fatto la lavanderia", now);
        recent.append("s", "assistant", "Hello there, how are you my friend", now);
        recent.append(
            "s",
            "user",
            "Owner's question or note: \"\"\n\n<Shared content>the and of</Shared content>",
            now,
        );
        let texts = recent_owner_texts(&recent, "s");
        assert_eq!(texts, vec!["Ho fatto la lavanderia".to_owned()]);
        // Detected as Italian, answered in English.
        assert!(reply_language_line(&recent, "s", "").contains("Reply language: English"));
    }

    #[test]
    fn an_italian_message_keeps_the_never_italian_reminder() {
        let recent = lucina_store::recent::RecentChat::new(None);
        let line = reply_language_line(&recent, "s", "Cosa hai fatto oggi in agenda?");
        // The reply is English, but the line does not pretend his message was English:
        // it names Italian and says never to answer in it (owner rule 2026-11-30).
        assert!(line.contains("Reply language: English"), "{line}");
        assert!(line.contains("never in Italian"), "{line}");
        assert!(!line.contains("message is in English"), "{line}");
        // His Danish is named as it is.
        let da = reply_language_line(&recent, "s", "hvad har jeg i kalenderen i morgen");
        assert!(da.contains("Reply language: Danish"), "{da}");
        assert!(!da.contains("Italian"), "{da}");
    }

    #[tokio::test]
    async fn tool_markup_is_never_returned_as_a_reply() {
        let markup = "<\u{ff5c}DSML\u{ff5c}function_calls><\u{ff5c}DSML\u{ff5c}invoke name=\"drive\"></\u{ff5c}DSML\u{ff5c}invoke></\u{ff5c}DSML\u{ff5c}function_calls>";
        // Once, then plain text: the retry answers.
        let model = Arc::new(ScriptedModel::new());
        model.push_text(markup);
        model.push_text("Alle 12:00.");
        let t = turn("A che ora è la riunione?", "");
        let text = planner(&model)
            .generate_reply(&t, "", "", "reply")
            .await
            .unwrap();
        assert_eq!(text, "Alle 12:00.");
        let reqs = model.requests.lock().unwrap().clone();
        assert!(reqs[1].messages[0].text().contains(NO_TOOL_MARKUP_RULE));
        // Twice: the honest one-line failure.
        let model = Arc::new(ScriptedModel::new());
        model.push_text(markup);
        model.push_text(markup);
        let text = planner(&model)
            .generate_reply(&t, "", "", "reply")
            .await
            .unwrap();
        assert_eq!(text, TOOL_MARKUP_FAILURE);
        // A plan whose text is markup is an error, so the caller falls back.
        let model = Arc::new(ScriptedModel::new());
        model.push_text(&format!(
            "{{\"action\":\"reply\",\"text\":{}}}",
            serde_json::to_string(markup).unwrap()
        ));
        assert!(planner(&model).plan_response(&t).await.is_err());
    }

    // ---- the gateway's busy answer (LA-C066, TURN-15)

    /// The four sentences the busy answer is allowed to be.
    const PICTURE_EN: &str = "My picture reader is still using the graphics card, so I can't answer yet. Try again in a few minutes.";
    const PICTURE_DA: &str = "Min billedlæser bruger stadig grafikkortet, så jeg kan ikke svare endnu. Prøv igen om nogle minutter.";
    const OTHER_EN: &str = "Another job is using the graphics card my model needs, so I can't answer yet. Try again in a few minutes.";
    const OTHER_DA: &str = "Et andet job bruger grafikkortet, som min model har brug for, så jeg kan ikke svare endnu. Prøv igen om nogle minutter.";

    /// A 503 as this gateway writes it, in any of its own phrasings.
    fn busy(body: &str) -> LlmError {
        LlmError::Status {
            status: 503,
            body: body.into(),
        }
    }

    /// The busy answer is said by who holds the card, in the turn's language (Italian gets English), and
    /// never with a word of what the gateway wrote.
    #[test]
    fn the_busy_answer_names_who_holds_the_card() {
        use lucina_intent::lang::{language_line, Lang};
        let (en, da, it) = (
            language_line(Lang::En),
            language_line(Lang::Da),
            language_line(Lang::It),
        );
        let reach_en = "I can't reach my model right now. Try again in a little while.";
        let cases = [
            (CardHolder::PictureModel, PICTURE_EN, PICTURE_DA),
            (CardHolder::AnotherJob, OTHER_EN, OTHER_DA),
        ];
        for body in [
            "GPU is busy",
            "The GPU is busy, try again later",
            r#"{"error":{"message":"GPU is busy"}}"#,
        ] {
            let err = busy(body);
            for (card, english, danish) in cases {
                assert_eq!(
                    model_refusal_text_with(&err, &en, card),
                    Some(english),
                    "{body} / {card:?}"
                );
                assert_eq!(
                    model_refusal_text_with(&err, &da, card),
                    Some(danish),
                    "{body} / {card:?}"
                );
                // An Italian message is answered in English, as every other class.
                assert_eq!(
                    model_refusal_text_with(&err, &it, card),
                    Some(english),
                    "{body} / {card:?}"
                );
                assert_eq!(
                    model_refusal_text_with(&err, "", card),
                    Some(english),
                    "outside a turn: English"
                );
                // The paths that speak a whole failure say the same sentence.
                assert_eq!(model_error_text_with(&err, &en, card), english);
                assert_eq!(model_error_text_with(&err, &da, card), danish);
                // It is not the 5xx class sentence, which hid the cause.
                assert_ne!(english, reach_en);
                // Nothing of the gateway's body, and one plain line of two sentences.
                for line in [english, danish] {
                    assert!(!line.contains("GPU"), "{line}");
                    assert!(!line.contains(body), "{line} carries the body");
                    assert!(!line.contains('\n') && line.ends_with('.'), "{line}");
                }
            }
        }
    }

    /// Only that answer is the busy one: another status with the same words, the same status with other
    /// words and every other failure keep today's sentence, with either holder.
    #[test]
    fn every_other_failure_keeps_todays_words() {
        use lucina_intent::lang::{language_line, Lang};
        let (en, da) = (language_line(Lang::En), language_line(Lang::Da));
        let reach_en = "I can't reach my model right now. Try again in a little while.";
        let reach_da = "Jeg kan ikke nå min model lige nu. Prøv igen om lidt.";
        let plain_en = "My model call did not go through, so I can't answer right now.";
        let status = |code: u16, body: &str| LlmError::Status {
            status: code,
            body: body.into(),
        };
        for card in [CardHolder::PictureModel, CardHolder::AnotherJob] {
            // A plain 503 (the account's own words, no card named) is the reach sentence as before.
            assert_eq!(
                model_refusal_text_with(&status(503, BODY), &en, card),
                Some(reach_en)
            );
            assert_eq!(
                model_refusal_text_with(&status(503, BODY), &da, card),
                Some(reach_da)
            );
            assert_eq!(
                model_error_text_with(&status(500, "GPU is busy"), &en, card),
                reach_en,
                "only the gateway's 503 is its busy answer"
            );
            // Words close to the busy body, and another status carrying it.
            assert_eq!(
                model_refusal_text_with(
                    &status(503, "gpu busy: the vision lease is held"),
                    &en,
                    card
                ),
                Some(reach_en)
            );
            assert_eq!(
                model_refusal_text_with(&status(429, "GPU is busy"), &en, card),
                Some("My model is over its limit right now. Try again in a little while.")
            );
            // A class of its own, untouched by the card.
            assert_eq!(
                model_refusal_text_with(&status(402, "GPU is busy"), &en, card),
                Some("My model account is out of credit, so I can't answer right now.")
            );
            // Not the provider refusing at all: the caller's own words, and the plain sentence.
            assert_eq!(
                model_refusal_text_with(&LlmError::Decode("no json".into()), &en, card),
                None
            );
            assert_eq!(
                model_error_text_with(&status(422, BODY), &en, card),
                plain_en
            );
            assert_eq!(
                model_error_text_with(&LlmError::NoKey, &en, card),
                "I have no model key set up, so I can't answer."
            );
            // Nothing free is configured: the owner is sent to the free remedy, and no paid provider's
            // variables are named at him (TC-C038 review, finding 7).
            for line in [
                model_error_text_with(&LlmError::NoModel, &en, card),
                model_error_text_with(&LlmError::NoModel, &da, card),
            ] {
                assert!(line.contains("qodercli"), "{line}");
                assert!(line.contains("MISTRAL_KEY_FILE"), "{line}");
                assert!(!line.contains("DEEPSEEK"), "{line}");
                assert!(!line.contains("key set up"), "{line}");
            }
            // Nothing free is configured: the sentence names the two switches that decide it, and never
            // diagnoses which one of them the owner got wrong (TC-C038, finding N15).
            assert_eq!(
                model_error_text_with(&LlmError::NoModel, &en, card),
                "No free model is set up here, so I can't answer: qodercli is not available (LUCINA_QODER_BIN, LUCINA_QODER_FALLBACK) and no Mistral key is set (MISTRAL_KEY_FILE)."
            );
            assert_eq!(
                model_error_text_with(&LlmError::NoModel, &da, card),
                "Der er ingen gratis model sat op her, så jeg kan ikke svare: qodercli er ikke tilgængelig (LUCINA_QODER_BIN, LUCINA_QODER_FALLBACK) og der er ingen Mistral-nøgle (MISTRAL_KEY_FILE)."
            );
            for line in [
                model_error_text_with(&LlmError::NoModel, &en, card),
                model_error_text_with(&LlmError::NoModel, &da, card),
            ] {
                assert!(!line.contains("not installed"), "{line}");
                assert!(!line.contains("installeret"), "{line}");
            }
            assert_eq!(
                model_error_text_with(&LlmError::Timeout, &da, card),
                reach_da
            );
        }
        // The two holders are the whole difference of the busy answer: nothing else reads the card.
        assert_ne!(
            model_error_text_with(&busy("GPU is busy"), &en, CardHolder::PictureModel),
            model_error_text_with(&busy("GPU is busy"), &en, CardHolder::AnotherJob)
        );
    }

    /// The plan path takes its fallback line for a failure that is not a refusal, and reads the turn's
    /// language for one that is.
    #[tokio::test]
    async fn the_busy_answer_is_said_in_the_turn_language_by_the_or_helper() {
        use lucina_intent::lang::{language_line, Lang};
        let da = language_line(Lang::Da);
        let refused = TURN_LANG
            .scope(da.clone(), async {
                model_refusal_or_with(
                    &busy("GPU is busy"),
                    "today's words",
                    CardHolder::PictureModel,
                )
            })
            .await;
        assert_eq!(refused, PICTURE_DA);
        let own_words = TURN_LANG
            .scope(da, async {
                model_refusal_or_with(
                    &LlmError::Decode("no json".into()),
                    "today's words",
                    CardHolder::AnotherJob,
                )
            })
            .await;
        assert_eq!(own_words, "today's words");
    }

    /// The holder is read from the machine, never guessed by the caller that has no state to ask.
    #[test]
    fn the_card_holder_is_a_fact_about_the_machine() {
        let dir = tempfile::tempdir().unwrap();
        let st = crate::AppState::build(crate::Config::for_data_dir(dir.path()), None).unwrap();
        // Nothing of hers is on the card in a state that never started a vision server.
        assert_eq!(CardHolder::read(&st), CardHolder::AnotherJob);
    }
}
