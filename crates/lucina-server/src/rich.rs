//! Rich replies, Lucina message format v1 (`LUCINA_RICH_REPLIES=true`; Node
//! `src/lucina-rich-reply.js`, contract `docs/lucina-message-format.md`).
//!
//! The planner's reply is the draft. A short conversational draft is split
//! into bubbles without a model call; a long or structured one is restyled by
//! DeepSeek in JSON output mode under the v1 schema, with one retry on invalid
//! JSON, and the deterministic splitter as the fallback. The old
//! "💡 Posso anche" footer becomes buttons; a pending calendar confirmation
//! gets Sì / No / Modifica. Formatting never fails a turn.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use lucina_intent::hints::{extract_capability_hints, output_language};
use lucina_llm::{ChatModel, ChatRequest, Message};
use lucina_store::rich::{self, RichMessage};
use serde_json::{json, Value};

/// Conversational style for every Lucina prompt (only with rich replies on).
pub const STYLE_RULES: &str = "How you talk (every channel): like a person texting, warm and conversational, first person. Answer first in one or two short sentences; give details only when asked, and offer them instead of dumping them. No headings in chat. At most 3-5 bullets; if there is more, summarize the rest. Emojis are signposts, not decoration: ✅ done, ⚠️ problem, 📅 dates, 🛒 shopping, 💪 training, 📝 notes. One or two per message at most. Always answer in English, or in Danish when the owner's latest message is in Danish; never in Italian, even when he writes Italian. Earlier turns, the device and his location do not change it.";

/// The Secretary app's extra system text when the app renders bubbles and widgets.
pub const SECRETARY_EXTRA_SYSTEM_RICH: &str = "This conversation comes from the Secretary app (web and iPhone), which shows your reply as short chat bubbles plus widgets and buttons. Reply in English, or in Danish when the message is in Danish; never in Italian. Lead with the answer in 1-2 short sentences. Inline markdown (bold, italic, links) is fine; no headings and no tables. A short list is fine when the content is a list. If you need a password, key or token from Giuseppe, never ask him to write it in chat: ask him to say \"salva un segreto NOME\" (\"save a secret NAME\"), which opens a card where he pastes it.";

const DANISH_WORDS: [&str; 10] = [
    "jeg", "ikke", "og", "skal", "kan", "har", "det", "til", "hvad", "tak",
];

/// What the composer reads of a draft. A longer one goes out whole, as plain text.
const COMPOSER_DRAFT_CHARS: usize = 6000;

/// `it`, `en` or `da`.
pub fn guess_language(reply: &str, user: &str) -> &'static str {
    let lower = reply.to_lowercase();
    let italian_accents = lower.chars().any(|c| "àèéìòù".contains(c));
    if !italian_accents {
        let hits = lower.chars().filter(|c| "æøå".contains(*c)).count()
            + lower
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| DANISH_WORDS.contains(w))
                .count();
        if hits >= 2 {
            return "da";
        }
    }
    output_language(reply, user)
}

/// The turn left an action waiting for the owner's yes or no.
pub fn is_pending_confirmation(action: &str, action_result: &str) -> bool {
    (action == "calendar_confirm" || action == "meshy")
        && action_result
            .to_lowercase()
            .contains("awaiting confirmation")
}

/// Sì / No / Modifica (yes and no send the words the yes/no flow understands).
pub fn confirm_actions(lang: &str) -> Vec<Value> {
    let (yes, no, edit) = match lang {
        "da" => (("Ja", "ja"), ("Nej", "nej"), ("Ret det", "Ret det:")),
        _ => (("Yes", "yes"), ("No", "no"), ("Change it", "Change it:")),
    };
    vec![
        json!({"id": "confirm-yes", "label": yes.0, "emoji": "✅", "kind": "confirm", "payload": {"answer": "yes", "text": yes.1}}),
        json!({"id": "confirm-no", "label": no.0, "emoji": "✖️", "kind": "confirm", "payload": {"answer": "no", "text": no.1}}),
        json!({"id": "confirm-edit", "label": edit.0, "emoji": "✏️", "kind": "confirm", "payload": {"answer": "edit", "text": edit.1}}),
    ]
}

/// Capability hints as buttons; anything that starts work or posts publicly
/// only prefills the composer.
pub fn hint_actions(ids: &[&str], lang: &str) -> Vec<Value> {
    let en = lang != "it";
    ids.iter()
        .filter_map(|id| {
            let (emoji, it, en_l, prefill) = match *id {
                "reminder" => ("⏰", ("Promemoria", "Ricordami alle 21:30 di "), ("Reminder", "Remind me at 21:30 to "), true),
                "list-reminders" => ("📋", ("I miei promemoria", "Quali promemoria ho?"), ("My reminders", "What reminders do I have?"), false),
                "sheet" => ("⚖️", ("Registra nel foglio", "Registra "), ("Log to the sheet", "Log "), true),
                "graph" => ("📈", ("Grafico", "Fammi un grafico di "), ("Chart", "Make a chart of "), true),
                "image" => ("🎨", ("Immagine", "Genera un'immagine di "), ("Image", "Generate an image of "), true),
                "harness" => ("🛠️", ("Task di codice", "Con Harness: "), ("Code task", "With Harness: "), true),
                "poko" => ("📰", ("News di Poko", "Fai postare a Poko le news su "), ("Poko news", "Have Poko post the news about "), true),
                "menu" => ("💡", ("Cosa sai fare?", "Cosa sai fare?"), ("What can you do?", "What can you do?"), false),
                _ => return None,
            };
            let (label, text) = if en { en_l } else { it };
            let payload = if prefill {
                json!({"text": text, "prefill": true})
            } else {
                json!({"text": text})
            };
            Some(json!({"id": format!("hint-{id}"), "label": label, "emoji": emoji, "kind": "reply", "payload": payload}))
        })
        .collect()
}

fn details(lang: &str) -> (&'static str, &'static str) {
    match lang {
        "en" => ("Details", "Give me the details"),
        "da" => ("Detaljer", "Giv mig detaljerne"),
        _ => ("Dettagli", "Dammi i dettagli"),
    }
}

/// The composer's system prompt (same rules as Node's `buildComposerSystemPrompt`).
pub fn composer_system_prompt(lang: &str) -> String {
    let (label, text) = details(lang);
    [
        "You turn a draft reply by Lucina (Giuseppe's personal assistant) into a chat message for the Secretary app.".to_owned(),
        "Return ONLY one json object in \"Lucina message format v1\":".into(),
        "{\"bubbles\":[\"…\"],\"blocks\":[…],\"actions\":[…]}".into(),
        "Rules:".into(),
        "- Keep every fact, number, name and caveat of the draft. Never add facts, promises or claims that are not in the draft. You may drop filler and repetition.".into(),
        format!("- bubbles: 1 to 3 short chunks, ideally under 160 characters and never over 280, written like texting: warm, first person, in the draft's language ({lang}). Lead with the answer. Inline markdown only (**bold**, *italic*, [label](https://…)). No headings, no bullet lists, no tables inside bubbles."),
        "- Bubbles carry the gist and the tone; the details live in blocks. Never repeat block content in the bubbles.".into(),
        "- Emojis are signposts, not decoration (✅ ⚠️ 📅 🛒 💪 📝 💡): at most one per bubble.".into(),
        "- Everything structured goes into blocks instead of text walls. Block types (use \"type\"):".into(),
        "  {\"type\":\"checklist\",\"title\":\"…\",\"items\":[{\"text\":\"…\",\"done\":true}]}  — things done / to do, present / missing".into(),
        "  {\"type\":\"card\",\"emoji\":\"📅\",\"title\":\"…\",\"subtitle\":\"…\",\"body\":\"…\",\"tone\":\"info|success|warning\"}  — one topic; warning for limits and problems".into(),
        "  {\"type\":\"stat\",\"items\":[{\"label\":\"…\",\"value\":\"…\",\"delta\":\"…\"}]}  — 1-4 numbers in a row".into(),
        "  {\"type\":\"list\",\"title\":\"…\",\"items\":[{\"emoji\":\"…\",\"text\":\"…\",\"meta\":\"…\"}]}  — at most 5 items".into(),
        "  {\"type\":\"table\",\"title\":\"…\",\"columns\":[\"…\"],\"rows\":[[\"…\"]]}  — at most 4 columns and 6 rows".into(),
        "  {\"type\":\"steps\",\"title\":\"…\",\"items\":[\"…\"]}  — numbered steps".into(),
        "  {\"type\":\"quote\",\"text\":\"…\",\"cite\":\"…\"}".into(),
        "  {\"type\":\"link_preview\",\"url\":\"https://…\",\"title\":\"…\"}".into(),
        "  {\"type\":\"place\",\"title\":\"…\",\"address\":\"…\",\"when\":\"<RFC 3339 if it's an appointment>\",\"kind\":\"event|place\"}  — an appointment with a location, an address, a shop or restaurant mentioned in the draft (only places the draft names; never invent an address; at most 3)".into(),
        "- Use 0-4 blocks; none when the draft is a simple answer. Group related lines into one block. A \"present vs missing\" inventory is best as a checklist (done = present).".into(),
        "- actions: 0-3 buttons {\"id\":\"…\",\"label\":\"…\",\"emoji\":\"…\",\"kind\":\"reply\",\"payload\":{\"text\":\"…\"}}. kind \"reply\" sends payload.text as Giuseppe's next message; add \"prefill\":true to payload to put it in his composer instead of sending (use it for anything that would start real work). kind \"route\" opens an app page: payload {\"path\":\"/notes/<slug>\"} and the like (/notes, /shopping, /links, /gym, /weight).".into(),
        format!("- If you left details out of the bubbles and blocks, add {{\"id\":\"details\",\"label\":\"{label}\",\"emoji\":\"🔎\",\"kind\":\"reply\",\"payload\":{{\"text\":\"{text}\"}}}}. Offer at most one natural follow-up question as a reply button."),
        "- Do not repeat buttons listed under \"Buttons the app already shows\".".into(),
    ]
    .join("\n")
}

fn composer_user_prompt(draft: &str, user_text: &str, lang: &str, preset: &[Value]) -> String {
    let mut parts = vec![
        format!(
            "Giuseppe wrote:\n{}",
            user_text.chars().take(2000).collect::<String>()
        ),
        format!(
            "Lucina's draft reply ({lang}):\n{}",
            draft.chars().take(COMPOSER_DRAFT_CHARS).collect::<String>()
        ),
    ];
    if !preset.is_empty() {
        let labels: Vec<&str> = preset.iter().filter_map(|a| a["label"].as_str()).collect();
        parts.push(format!(
            "Buttons the app already shows: {}",
            labels.join(", ")
        ));
    }
    parts.push("Return the json object now.".into());
    parts.join("\n\n")
}

/// The first `{…}` object in a reply (fenced or not).
fn parse_json_object(content: &str) -> Result<Value, String> {
    let text = content.trim();
    let inner = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .and_then(|t| t.rsplit_once("```").map(|(a, _)| a))
        .unwrap_or(text);
    let (start, end) = (inner.find('{'), inner.rfind('}'));
    match (start, end) {
        (Some(s), Some(e)) if e > s => {
            serde_json::from_str(&inner[s..=e]).map_err(|e| e.to_string())
        }
        _ => Err("no JSON object in the reply".into()),
    }
}

/// The shortest wall a compose request is started under at all (review N9): below it the request
/// is only ever abandoned, and what the journal says is "rich compose timed out" — the outcome this
/// piece exists to replace with a recorded skip. A model answers a composer prompt in seconds, so
/// two of them is not a promise anyone keeps by starting anyway.
pub const MIN_ANSWERABLE_WALL: Duration = Duration::from_secs(2);

/// What a turn's agent loop says about the composer, in the one place its rules are written
/// (TC-C037 §2.10, reviews F4, F5): the turn is over budget when its loop stopped at its own
/// deadline, and the ceiling of every compose attempt is what that loop had left of it. `spent`
/// is measured from the start of the turn, so a share or a media loop with a longer deadline of
/// its own is bounded by *that* budget and never by an ordinary turn's.
pub fn turn_budget(
    spent: Duration,
    loop_budget: Duration,
    stopped_at_deadline: bool,
) -> (bool, Duration) {
    (
        stopped_at_deadline || spent > loop_budget,
        loop_budget.saturating_sub(spent),
    )
}

/// The wall one compose attempt really gets (review M3): the turn's remaining *and* the configured
/// timeout, since the request is cut by whichever is smaller. `spent` is what the attempts before it
/// took — zero for the ladder's first look at the draft, which is why the ladder and the attempt
/// cannot disagree about whether the floor is met.
fn attempt_wall(turn_left: Option<Duration>, timeout: Duration, spent: Duration) -> Duration {
    match turn_left {
        None => timeout,
        Some(left) => left.saturating_sub(spent).min(timeout),
    }
}

/// Which bound is the one too small to start under (review M3): an operator who sets
/// `LUCINA_RICH_COMPOSE_TIMEOUT_MS` under [`MIN_ANSWERABLE_WALL`] turns rich replies off on every
/// bounded turn, and the journal must not tell him it was his turn that had no time.
fn wall_below_floor(c: &Composer) -> Option<&'static str> {
    (attempt_wall(c.turn_left, c.timeout, Duration::ZERO) < MIN_ANSWERABLE_WALL).then(|| {
        if c.turn_left.is_some_and(|left| left < MIN_ANSWERABLE_WALL) {
            "the turn has no time left to compose in"
        } else {
            "the configured compose timeout is under the shortest answerable wall"
        }
    })
}

/// What the composer may spend. `timeout` is one attempt's wall; `turn_left` is what the turn
/// this reply belongs to has left of its own budget, so the composer is bounded by the turn and
/// not by a wall (§2.10, review F4); `one_attempt_over` is the draft length at or above which a
/// draft is the long answer whose second attempt the owner waits too long for, and below which it
/// keeps the retry.
pub struct Composer {
    pub timeout: Duration,
    pub turn_left: Option<Duration>,
    pub one_attempt_over: usize,
}

/// Ask the model for v1 JSON (JSON output mode), one attempt plus at most one retry, each bounded by
/// what the turn has left. An attempt whose answer came back but cannot be used — not valid, or its
/// widgets would cut the draft's text — is corrected once whatever the draft's length. An attempt that
/// ended on its own timeout is not retried once the draft is at or above [`Composer::one_attempt_over`]:
/// a long answer must not pay a second wall for a richer version the owner waits too long for (review F4,
/// TC-C045 fix 10).
pub async fn compose_with_model(
    model: &Arc<dyn ChatModel>,
    draft: &str,
    user_text: &str,
    lang: &str,
    preset: &[Value],
    c: &Composer,
    attempts: usize,
) -> Option<RichMessage> {
    // Length decides only whether a timed-out attempt is retried; the correction of an answer that
    // came back unusable is worth one ask at any length.
    let long = draft.chars().count() >= c.one_attempt_over;
    let mut messages = vec![
        Message::system(composer_system_prompt(lang)),
        Message::user(composer_user_prompt(draft, user_text, lang, preset)),
    ];
    // The composer's wall is the turn's clock (TC-C064): under a paused runtime the attempts it bounds
    // and the time it measures move together.
    let began = tokio::time::Instant::now();
    for attempt in 1..=attempts.max(1) {
        // The turn's remaining time caps the attempt: a composer that starts when the turn has
        // nothing left does not run at all (review F4).
        let wall = attempt_wall(c.turn_left, c.timeout, began.elapsed());
        if wall < MIN_ANSWERABLE_WALL {
            tracing::info!(
                attempt,
                wall_ms = wall.as_millis(),
                why = wall_below_floor(c).unwrap_or("the attempts before it took the turn's time"),
                "rich compose skipped: no wall an attempt can meet"
            );
            return None;
        }
        let request = ChatRequest {
            messages: messages.clone(),
            temperature: Some(0.3),
            purpose: "rich-reply",
            json_object: true,
            ..ChatRequest::default()
        };
        let content = match tokio::time::timeout(wall, model.complete(request)).await {
            Ok(Ok(r)) => r.message.text().to_owned(),
            Ok(Err(e)) => {
                tracing::warn!(attempt, error = %e, "rich compose failed");
                return None;
            }
            Err(_) => {
                // The attempt bought nothing back but its own wall. A short draft keeps its retry;
                // a long one stops here, because the wait it just paid is what one_attempt_over exists
                // to bound (review F4). Either way the turn's remaining time caps any attempt below.
                tracing::warn!(
                    attempt,
                    wall_ms = wall.as_millis(),
                    "rich compose timed out"
                );
                if long {
                    return None;
                }
                continue;
            }
        };
        let problem = match parse_json_object(&content) {
            Ok(mut parsed) => {
                if let Value::Object(m) = &mut parsed {
                    m.insert("lang".into(), json!(lang));
                }
                match rich::normalize(&parsed) {
                    Ok((message, dropped)) => {
                        if !dropped.is_empty() {
                            tracing::warn!(dropped = ?dropped, "rich compose dropped parts");
                        }
                        // The format's limits would cut the draft's text: this answer cannot be used,
                        // but it came back, so it is worth one correction, not a silent drop.
                        if rich::loses_text(&parsed, &message) {
                            tracing::warn!("rich compose over the format's limits");
                            "the answer is over the format's limits and would cut the draft's text \
                             into ellipses; keep every card short enough to print in full"
                                .to_owned()
                        } else {
                            return Some(message);
                        }
                    }
                    Err(errors) => errors.join("; "),
                }
            }
            Err(e) => e,
        };
        tracing::warn!(attempt, problem = %problem, "rich compose invalid");
        messages.push(Message::assistant(
            content.chars().take(4000).collect::<String>(),
        ));
        messages.push(Message::user(format!(
            "That was not a usable Lucina message format v1 json object ({problem}). Return only the corrected json object, keeping every word of the draft."
        )));
    }
    None
}

/// What [`compose`] needs about the turn.
pub struct Draft<'a> {
    pub text: &'a str,
    pub user_text: &'a str,
    pub action: &'a str,
    pub action_result: &'a str,
    /// `false`: deterministic formatting only (job results).
    pub use_model: bool,
    /// The turn already ran past its own budget (`agent::Stop::Deadline`): the
    /// composer waits for nothing, so it is skipped, never timed out
    /// (TC-C037 §2.10).
    pub over_budget: bool,
}

/// Everything formatting a settled reply needs, decided before any model is asked: the draft with its
/// capability hints and confirmation tails taken out, its language, and the buttons the app already
/// shows. [`compose`] and [`deliver`] both start here, so the reply that waits for the composer and the
/// one that does not cannot drift apart (TC-C068 §1).
struct Prepared<'a> {
    body: String,
    lang: &'static str,
    preset: Vec<Value>,
    user_text: &'a str,
    action: &'a str,
    over_budget: bool,
    use_model: bool,
}

impl Prepared<'_> {
    /// Why the composer is not asked at all, or `None` when it may be.
    fn skip(&self, c: &Composer) -> Option<&'static str> {
        if self.over_budget {
            Some("the turn is over its own budget")
        } else if !self.use_model {
            Some("the wording is fixed")
        } else {
            wall_below_floor(c)
        }
    }

    /// Recorded at `info`: the service journal runs `RUST_LOG=info`, and a skip the journal cannot
    /// print is indistinguishable from a draft that was never composed (review F8).
    fn told_skipping(&self, why: &str) {
        tracing::info!(
            over_budget = self.over_budget,
            use_model = self.use_model,
            action = self.action,
            why,
            "rich compose skipped"
        );
    }

    /// One attempt plus at most one retry, whatever the draft's length: an answer that came back
    /// unusable is worth one correction, and the turn's remaining time still caps every attempt. Only a
    /// timed-out attempt on a draft at or above `one_attempt_over` stops at one, decided inside the loop
    /// where the reason for the last attempt is known (review F4, TC-C045 fix 10).
    async fn asked(&self, model: &Arc<dyn ChatModel>, c: &Composer) -> Option<RichMessage> {
        compose_with_model(
            model,
            &self.body,
            self.user_text,
            self.lang,
            &self.preset,
            c,
            2,
        )
        .await
    }

    /// The same ask as a future nobody has started yet, holding its own copy of the draft: the reply
    /// goes out first, and this is driven after it (TC-C068 §1). The resolved answer is dressed with
    /// the same `prepare` language and preset actions (e.g. confirmation Yes/No and hint buttons) as
    /// the in-time path.
    fn owed(&self, model: &Arc<dyn ChatModel>, c: Composer) -> Late {
        let model = model.clone();
        let body = self.body.clone();
        let user_text = self.user_text.to_owned();
        let lang = self.lang.to_owned();
        let preset = self.preset.clone();
        Box::pin(async move {
            compose_with_model(&model, &body, &user_text, &lang, &preset, &c, 2)
                .await
                .map(|m| dress(m, &lang, preset))
        })
    }

    /// The reply as v1: the draft's language and the app's own buttons, on an answer the model made as
    /// well as on the deterministic split.
    fn dressed(&self, m: RichMessage) -> RichMessage {
        dress(m, self.lang, self.preset.clone())
    }

    /// The reply as v1: the composed answer when there is one, the deterministic split otherwise, then
    /// the draft's language and the app's own buttons. `None`: v1 would cut the draft's text.
    fn finished(&self, composed: Option<RichMessage>) -> Option<RichMessage> {
        match composed {
            Some(m) => Some(self.dressed(m)),
            None => {
                let m = rich::from_plain_text(&self.body, self.lang, 3, Vec::new());
                if rich::loses_draft(&self.body, &m) {
                    return None;
                }
                Some(self.dressed(m))
            }
        }
    }
}

/// Apply the prepared language and preset buttons (confirmations, capability hints) to a v1 message.
fn dress(mut m: RichMessage, lang: &str, preset: Vec<Value>) -> RichMessage {
    if m.lang.is_none() {
        m.lang = Some(lang.to_owned());
    }
    m.actions = rich::merge_actions(preset, std::mem::take(&mut m.actions));
    m
}

/// The draft as the composer may read it, or `None` when there is nothing to format: empty, code, or
/// longer than the composer is ever shown.
fn prepare<'a>(d: &Draft<'a>) -> Option<Prepared<'a>> {
    let source = d.text.trim();
    if source.is_empty() {
        return None;
    }
    let (body, ids, hint_lang) = extract_capability_hints(source);
    let mut body = if body.trim().is_empty() {
        source.to_owned()
    } else {
        body
    };
    let lang = guess_language(&body, d.user_text);
    // Code, and anything the composer could not read to the end, stays whole: v1 clips a card at
    // 600 characters, and the clipped text is what the timeline and the recent turns would keep.
    if body.contains("```") || body.chars().count() > COMPOSER_DRAFT_CHARS {
        return None;
    }
    let mut preset = Vec::new();
    if is_pending_confirmation(d.action, d.action_result) {
        preset.extend(confirm_actions(lang));
        for tail in [
            "Rispondi sì o no.",
            "Reply yes or no.",
            "Svar ja eller nej.",
        ] {
            if let Some(stripped) = body.trim_end().strip_suffix(tail) {
                if !stripped.trim().is_empty() {
                    body = stripped.trim_end().to_owned();
                }
            }
        }
    }
    // Never Italian buttons, even for a hint block a model wrote in Italian.
    preset.extend(hint_actions(
        &ids,
        hint_lang.filter(|l| *l != "it").unwrap_or(lang),
    ));
    let preset: Vec<Value> = preset
        .iter()
        .enumerate()
        .filter_map(|(i, a)| rich::normalize_action(a, i))
        .collect();
    Some(Prepared {
        body,
        lang,
        preset,
        user_text: d.user_text,
        action: d.action,
        over_budget: d.over_budget,
        use_model: d.use_model,
    })
}

/// Turn a finished reply into a v1 message. `None`: send it as plain text (empty, or v1 would cut it).
pub async fn compose(model: &Arc<dyn ChatModel>, d: Draft<'_>, c: Composer) -> Option<RichMessage> {
    let p = prepare(&d)?;
    let mut message = None;
    if let Some(why) = p.skip(&c) {
        p.told_skipping(why);
    } else if !rich::is_conversational(&p.body) {
        message = p.asked(model, &c).await;
    }
    p.finished(message)
}

/// The composer's answer, not started yet: what [`deliver`] hands back when the reply would not wait
/// for it. The caller drives it once the reply is on the timeline, and there it is the *same* item the
/// reply already took that is rewritten, never a second one.
pub type Late = Pin<Box<dyn Future<Output = Option<RichMessage>> + Send + 'static>>;

/// What [`deliver`] settled on for one reply.
pub enum Delivery {
    /// The composer answered inside the fast window: the rich reply goes out exactly as it did before.
    Rich(RichMessage),
    /// The plain bubbles the fallback already makes are what he is answered with now, and `late` still
    /// owes the composed answer.
    Late { plain: RichMessage, late: Late },
    /// Nothing more is coming: no compose was started (skipped, fixed wording, over budget, a draft v1
    /// cannot hold), or the composer ended on its own wall. `None`: send it as plain text.
    Plain(Option<RichMessage>),
}

/// The reply as soon as its text exists, and as rich as the composer can make it within `fast`, which
/// is what he waits for — while the composer's own wall still bounds the attempt it asked for
/// (TC-C068 §1). An answer that comes in time is the whole reply, as today; one that does not leaves the
/// plain bubbles delivered and the rich version owed.
pub async fn deliver(
    model: &Arc<dyn ChatModel>,
    d: Draft<'_>,
    c: Composer,
    fast: Duration,
) -> Delivery {
    let Some(p) = prepare(&d) else {
        return Delivery::Plain(None);
    };
    if let Some(why) = p.skip(&c) {
        p.told_skipping(why);
        return Delivery::Plain(p.finished(None));
    }
    if rich::is_conversational(&p.body) {
        return Delivery::Plain(p.finished(None));
    }
    let mut late = p.owed(model, c);
    // Borrowed, never consumed: an answer that is still coming when the window closes is taken back out
    // of the timeout whole and driven on by whoever holds the reply it belongs to.
    let within = tokio::time::timeout(fast, late.as_mut()).await;
    match within {
        // `owed` already dressed the answer with the same `prepare(&d)` lang and preset actions.
        Ok(Some(m)) => Delivery::Rich(m),
        // The composer's own wall, its floor or a failed call ended it: the fallback is the reply, and
        // `compose_with_model` already wrote which of the three it was.
        Ok(None) => Delivery::Plain(p.finished(None)),
        // The window closed on an answer that is still coming.
        Err(_elapsed) => match p.finished(None) {
            Some(plain) => Delivery::Late { plain, late },
            None => Delivery::Plain(None),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucina_llm::{LlmError, ScriptedModel};

    fn model(s: ScriptedModel) -> Arc<dyn ChatModel> {
        Arc::new(s)
    }

    const WALL: &str = "**Inventario fattuale — cosa supporto ORA**\n\n**Canali**\n- Telegram (chat + foto con vision) e Discord.\n- Nessun altro canale push confermato.\n\n**Memoria**\n- Honcho, workspace `hermes-peer1`.\n\n**Limiti**\n- Nessuna email.\n\nSe vuoi, il prossimo passo è decidere *quale* buco colmare.\n\n—\n💡 Posso anche:\n• Promemoria Telegram — es. «avvisami alle 21:30 di …»";

    #[tokio::test]
    async fn short_replies_never_call_the_model() {
        let s = ScriptedModel::new();
        let m = model(s);
        let r = compose(
            &m,
            Draft {
                text: "Fatto ✅ Ti ricordo la spesa domani alle 9.",
                user_text: "",
                action: "reply",
                action_result: "",
                use_model: true,
                over_budget: false,
            },
            composer(Duration::from_secs(5)),
        )
        .await
        .unwrap();
        assert_eq!(
            r.bubbles,
            vec!["Fatto ✅ Ti ricordo la spesa domani alle 9."]
        );
    }

    #[tokio::test]
    async fn invalid_json_gets_one_retry_in_json_mode() {
        let s = Arc::new(ScriptedModel::new());
        s.push_text("not json");
        s.push_text(r#"{"bubbles":["Ecco l'inventario ✅"],"blocks":[{"type":"checklist","items":[{"text":"Notifiche app","done":true},{"text":"Morning brief"}]}]}"#);
        let m: Arc<dyn ChatModel> = s.clone();
        let r = compose(
            &m,
            Draft {
                text: WALL,
                user_text: "inventario",
                action: "reply",
                action_result: "",
                use_model: true,
                over_budget: false,
            },
            // The draft is the ordinary short one, which under the shipped rule keeps the retry.
            composer(Duration::from_secs(5)),
        )
        .await
        .unwrap();
        let reqs = s.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert!(reqs.iter().all(|r| r.json_object));
        assert_eq!(
            reqs[1].messages.len(),
            4,
            "the retry carries the bad answer and the error"
        );
        assert!(reqs[0].messages[0].text().contains("json object"));
        assert_eq!(r.bubbles, vec!["Ecco l'inventario ✅"]);
        assert_eq!(r.blocks[0]["type"], "checklist");
        // The hint footer became a (prefill) button, not text.
        assert_eq!(r.actions[0]["id"], "hint-reminder");
        assert_eq!(r.actions[0]["payload"]["prefill"], true);
    }

    #[tokio::test]
    async fn failures_fall_back_to_bubbles_and_widgets() {
        let s = ScriptedModel::new();
        s.push(Err(LlmError::Timeout));
        let m = model(s);
        let r = compose(
            &m,
            Draft {
                text: WALL,
                user_text: "inventario",
                action: "reply",
                action_result: "",
                use_model: true,
                over_budget: false,
            },
            composer(Duration::from_secs(5)),
        )
        .await
        .unwrap();
        assert!(r.bubbles.len() <= 3, "{:?}", r.bubbles);
        assert!(!r.blocks.is_empty());
        assert!(!r.plain_text(false).contains("Posso anche"));
        let s2 = ScriptedModel::new();
        s2.push_text(r#"{"bubbles": []}"#);
        s2.push_text("{}");
        let r2 = compose(
            &model(s2),
            Draft {
                text: WALL,
                user_text: "inventario",
                action: "reply",
                action_result: "",
                use_model: true,
                over_budget: false,
            },
            composer(Duration::from_secs(5)),
        )
        .await
        .unwrap();
        assert_eq!(r2, r);
    }

    #[tokio::test]
    async fn a_pending_confirmation_gets_confirm_buttons() {
        let m = model(ScriptedModel::new());
        let r = compose(&m, Draft {
            text: "Confermi? Aggiungo «Dentista» domani alle 9:30 su Google Calendar. Rispondi sì o no.",
            user_text: "aggiungi dentista domani alle 9:30",
            action: "calendar_confirm",
            action_result: "[calendar event awaiting confirmation]",
            use_model: true,
            over_budget: false,
        }, composer(Duration::from_secs(5))).await.unwrap();
        assert_eq!(
            r.bubbles,
            vec!["Confermi? Aggiungo «Dentista» domani alle 9:30 su Google Calendar."]
        );
        let labels: Vec<&str> = r
            .actions
            .iter()
            .map(|a| a["label"].as_str().unwrap())
            .collect();
        assert_eq!(labels, ["Yes", "No", "Change it"]);
        assert_eq!(
            r.actions[0]["payload"],
            json!({"answer": "yes", "text": "yes"})
        );
        assert!(r
            .plain_text(true)
            .ends_with("↪︎ reply: «yes» · «no» · «Change it …»"));
    }

    fn draft(text: &str) -> Draft<'_> {
        Draft {
            text,
            user_text: "domanda",
            action: "reply",
            action_result: "",
            use_model: true,
            over_budget: false,
        }
    }

    #[tokio::test]
    async fn code_and_very_long_drafts_stay_whole_without_a_model_call() {
        let code = format!("Ecco:\n```rust\n{}\n```", "let x = 1;\n".repeat(200));
        let long = "Una frase qualsiasi che si ripete. ".repeat(300);
        for text in [code.as_str(), long.as_str()] {
            let s = ScriptedModel::new();
            let m = model(s);
            assert!(compose(&m, draft(text), composer(Duration::from_secs(5)))
                .await
                .is_none());
        }
    }

    #[tokio::test]
    async fn a_composed_card_over_the_limit_is_not_clipped() {
        let text = "Una frase qualsiasi che si ripete. ".repeat(60);
        let body = "x".repeat(900);
        let s = ScriptedModel::new();
        s.push_text(&format!(
            r#"{{"bubbles": ["Ecco"], "blocks": [{{"type": "card", "title": "T", "body": "{body}"}}]}}"#
        ));
        let r = compose(&model(s), draft(&text), composer(Duration::from_secs(5))).await;
        assert!(r.is_none(), "{r:?}");
    }

    #[tokio::test]
    async fn a_composed_message_within_the_limits_is_kept() {
        let text = "Una frase qualsiasi che si ripete. ".repeat(40);
        let s = ScriptedModel::new();
        s.push_text(
            r#"{"bubbles": ["Ecco"], "blocks": [{"type": "card", "title": "T", "body": "corto"}]}"#,
        );
        let r = compose(&model(s), draft(&text), composer(Duration::from_secs(5)))
            .await
            .unwrap();
        assert_eq!(r.bubbles, ["Ecco"]);
        assert_eq!(r.blocks.len(), 1);
    }

    #[test]
    fn the_composer_knows_place_blocks() {
        let p = composer_system_prompt("it");
        assert!(p.contains(r#"{"type":"place","title":"…","address":"…","when":"<RFC 3339 if it's an appointment>","kind":"event|place"}"#), "{p}");
        assert!(p.contains("never invent an address; at most 3"));
    }

    #[test]
    fn languages() {
        assert_eq!(
            guess_language("Skal jeg tilføje det til kalenderen?", ""),
            "da"
        );
        assert_eq!(guess_language("Shall I add it to your calendar?", ""), "en");
        // Owner rule (2026-11-02): Italian is understood but never answered; the fallback is English.
        assert_eq!(guess_language("Lo aggiungo?", "aggiungi dentista"), "en");
        assert_eq!(guess_language("", ""), "en");
    }

    use std::sync::Mutex;
    use tracing::field::{Field, Visit};
    use tracing::{Event, Metadata, Subscriber};

    /// Every `lucina_server::rich` line written while it runs: level, message, then the event's
    /// fields — which bound the composer blamed is in a field, not in the message (review M3).
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<String>>>);

    impl Capture {
        fn messages(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }

        fn lines_about(&self, what: &str) -> Vec<String> {
            self.messages()
                .into_iter()
                .filter(|m| m.contains(what))
                .collect()
        }
    }

    #[derive(Default)]
    struct Push {
        level: &'static str,
        message: String,
        fields: Vec<String>,
    }

    impl Push {
        fn finish(self, out: &Arc<Mutex<Vec<String>>>) {
            let line = if self.fields.is_empty() {
                self.message
            } else {
                format!("{} {}", self.message, self.fields.join(" "))
            };
            out.lock().unwrap().push(format!("{} {}", self.level, line));
        }
    }

    impl Visit for Push {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.message = format!("{value:?}");
            } else {
                self.fields.push(format!("{}={value:?}", field.name()));
            }
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "message" {
                self.message = value.to_owned();
            } else {
                self.fields.push(format!("{}={value:?}", field.name()));
            }
        }
    }

    impl Subscriber for Capture {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
        fn event(&self, event: &Event<'_>) {
            // Any lucina-server event on this thread (the composer's own lines).
            if !event.metadata().target().starts_with("lucina_server") {
                return;
            }
            let mut push = Push {
                level: event.metadata().level().as_str(),
                ..Default::default()
            };
            event.record(&mut push);
            push.finish(&self.0);
        }
    }

    /// A draft the composer must not re-ask a model about.
    fn draft_final(over_budget: bool, use_model: bool) -> Draft<'static> {
        Draft {
            text: WALL,
            user_text: "inventario",
            action: "reply",
            action_result: "",
            use_model,
            over_budget,
        }
    }

    /// The shipped defaults, with only the timeout under test.
    fn composer(timeout: Duration) -> Composer {
        Composer {
            timeout,
            turn_left: None,
            one_attempt_over: 1500,
        }
    }

    /// The shipped defaults with the timeout *and* the turn under test: what the turn has left is the
    /// budget everything before a cut runs inside, so a test names it instead of leaving it open.
    fn composer_within(turn_left: Duration, timeout: Duration) -> Composer {
        Composer {
            timeout,
            turn_left: Some(turn_left),
            one_attempt_over: 1500,
        }
    }

    #[tokio::test]
    async fn an_over_budget_turn_skips_the_composer_instead_of_timing_it_out() {
        let s = Arc::new(ScriptedModel::new());
        // Even with an answer ready the model is not asked: the composer is
        // skipped before the wait, so it can never reach the timeout branch.
        s.push_text(r#"{"bubbles":["ricco"]}"#);
        let m: Arc<dyn ChatModel> = s.clone();
        let capture = Capture::default();
        let guard = tracing::subscriber::set_default(capture.clone());
        let r = compose(
            &m,
            draft_final(true, true),
            composer(Duration::from_secs(5)),
        )
        .await;
        drop(guard);
        assert!(r.is_some(), "a deterministic message still goes out");
        assert_eq!(
            s.request_count(),
            0,
            "the over-budget turn never asks the model"
        );
        let msgs = capture.messages();
        assert!(
            msgs.iter().any(|m| m.contains("rich compose skipped")),
            "the skip is recorded: {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| m.contains("rich compose timed out")),
            "a skip is never a timeout: {msgs:?}"
        );
    }

    #[tokio::test]
    async fn every_skip_is_recorded_where_the_journal_prints() {
        // The service runs `RUST_LOG=info` (deploy/lucina-rs.service), so a skip written at
        // debug never reaches the journal §2.11 was read from: both skip reasons — an
        // over-budget turn and a draft whose wording is fixed — have to show up at info
        // (review F8).
        for (over_budget, use_model) in [(true, true), (false, false)] {
            let s = Arc::new(ScriptedModel::new());
            s.push_text(r#"{"bubbles":["ricco"]}"#);
            let m: Arc<dyn ChatModel> = s.clone();
            let capture = Capture::default();
            let guard = tracing::subscriber::set_default(capture.clone());
            let r = compose(
                &m,
                draft_final(over_budget, use_model),
                composer(Duration::from_secs(5)),
            )
            .await;
            drop(guard);
            assert!(r.is_some(), "the plain message still goes out");
            assert_eq!(s.request_count(), 0, "skipped, not run");
            let msgs = capture.messages();
            assert!(
                msgs.iter()
                    .any(|m| m.starts_with("INFO rich compose skipped")),
                "over_budget={over_budget} use_model={use_model}: {msgs:?}"
            );
            assert!(
                !msgs.iter().any(|m| m.contains("rich compose timed out")),
                "{msgs:?}"
            );
        }
    }

    /// Never answers: a compose attempt that outlasts whatever it is bounded by.
    struct SlowModel;

    #[async_trait::async_trait]
    impl ChatModel for SlowModel {
        async fn complete(&self, _: ChatRequest) -> Result<lucina_llm::ChatResponse, LlmError> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Err(LlmError::Timeout)
        }
    }

    /// `SlowModel` with a tally, so a timeout test can say how many attempts the composer made.
    #[derive(Default)]
    struct SlowCounter(std::sync::atomic::AtomicUsize);

    impl SlowCounter {
        fn count(&self) -> usize {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl ChatModel for SlowCounter {
        async fn complete(&self, _: ChatRequest) -> Result<lucina_llm::ChatResponse, LlmError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(30)).await;
            Err(LlmError::Timeout)
        }
    }

    #[tokio::test]
    async fn the_composer_fits_inside_the_turn_it_is_formatting() {
        // §2.10's real cost: the turn had its answer, then spent 2 × 25 s on a richer version
        // that failed. Bounded by the turn, the composer spends what the turn has left and
        // does not start a second attempt after that is gone (review F4).
        let m: Arc<dyn ChatModel> = Arc::new(SlowModel);
        let began = std::time::Instant::now();
        let r = compose(
            &m,
            draft_final(false, true),
            Composer {
                timeout: Duration::from_secs(10),
                turn_left: Some(Duration::from_millis(300)),
                one_attempt_over: 1500,
            },
        )
        .await;
        let took = began.elapsed();
        assert!(r.is_some(), "the draft still goes out as plain bubbles");
        assert!(
            took < Duration::from_secs(2),
            "the composer spent {took:?} on a turn with 300ms left"
        );
    }

    #[tokio::test]
    async fn an_unusable_answer_is_retried_whatever_the_drafts_length() {
        // The rule this branch had backwards, set right (TC-C045 fix 10): an attempt that came back
        // with an answer that cannot be used is corrected once for a draft of any length. Only a
        // draft that ended on its own timeout is bounded by length, which
        // `a_long_draft_that_times_out_gets_one_attempt` covers. Both drafts are structured (a
        // heading and a list), so neither is the short sentence the composer skips on its own.
        let head = "# Inventario\n";
        let short = format!("{head}{}", "- voce di prova\n".repeat(18));
        let long = format!("{head}{}", "- voce di prova\n".repeat(160));
        assert!(short.chars().count() < 1500 && long.chars().count() >= 1500);
        for text in [short.as_str(), long.as_str()] {
            let s = Arc::new(ScriptedModel::new());
            // Not a v1 object either time: the answer comes back but cannot be used, so it is retried.
            s.push_text("testo");
            s.push_text("testo");
            let m: Arc<dyn ChatModel> = s.clone();
            let _ = compose(&m, draft(text), composer(Duration::from_secs(5))).await;
            assert_eq!(
                s.request_count(),
                2,
                "a {}-char draft with an unusable answer got {} request(s), not the guaranteed one retry",
                text.chars().count(),
                s.request_count()
            );
        }
    }

    #[tokio::test]
    async fn a_long_draft_that_times_out_gets_one_attempt_but_a_short_one_retries() {
        // The half of the rule length still decides (TC-C045 fix 10): an attempt that bought back
        // nothing but its own wall is not retried once the draft is at or above `one_attempt_over` —
        // the wait it just paid is what the setting exists to bound — while a short draft keeps its
        // retry. `SlowCounter` never answers inside its wall, so every attempt is cut by that wall
        // (2 s) and nothing else decides the count: the turn's remaining time, 60 s here against the
        // 4 s the two attempts can spend, only ever bounds the attempt from above, so no work before a
        // cut has to fit in milliseconds and a busy host cannot reach the skip at
        // `wall < MIN_ANSWERABLE_WALL` (review 10's second pass: the merge gate runs these while builds run).
        let head = "# Inventario\n";
        let short = format!("{head}{}", "- voce di prova\n".repeat(18));
        let long = format!("{head}{}", "- voce di prova\n".repeat(160));
        assert!(short.chars().count() < 1500 && long.chars().count() >= 1500);
        for (text, want) in [(short.as_str(), 2usize), (long.as_str(), 1)] {
            let s = Arc::new(SlowCounter::default());
            let m: Arc<dyn ChatModel> = s.clone();
            let _ = compose(
                &m,
                draft(text),
                composer_within(Duration::from_secs(60), Duration::from_secs(2)),
            )
            .await;
            assert_eq!(
                s.count(),
                want,
                "a {}-char draft that timed out got {} attempt(s)",
                text.chars().count(),
                s.count()
            );
        }
    }

    #[test]
    fn a_loop_that_stopped_at_its_deadline_is_over_budget_and_has_nothing_left() {
        // The rule every agent loop goes through (chat.rs `loop_clock`), tested at its own
        // numbers because the loops themselves need a whole server (review F6).
        let (over, left) = turn_budget(Duration::from_secs(91), Duration::from_secs(90), true);
        assert!(over, "a loop cut at its deadline is over budget");
        assert_eq!(left, Duration::ZERO, "and it has nothing left to spend");
        let (over, left) = turn_budget(Duration::from_secs(20), Duration::from_secs(90), false);
        assert!(!over, "a loop that answered is not");
        assert_eq!(left, Duration::from_secs(70));
        // A loop that finished inside its deadline still gets the skip when it overshot it.
        let (over, _) = turn_budget(Duration::from_secs(95), Duration::from_secs(90), false);
        assert!(over);
    }

    #[test]
    fn a_share_loop_is_bounded_by_its_own_budget_not_the_ordinary_turns() {
        // §2.10's turn: 210 s of a 480 s share budget, `Stop::Answered`. The composer's ceiling is
        // the share's own remainder, never an ordinary turn's 90 s (review F5).
        let (over, left) = turn_budget(Duration::from_secs(210), Duration::from_secs(480), false);
        assert!(!over);
        assert_eq!(left, Duration::from_secs(270));
    }

    #[tokio::test]
    async fn a_turn_with_no_time_left_skips_the_composer_and_says_so() {
        // Where the fact lands: a draft that the composer would otherwise re-ask for is skipped
        // when the turn handed it nothing, and the plain message still goes out (review F6).
        let s = Arc::new(ScriptedModel::new());
        s.push_text(r#"{"bubbles":["ricco"]}"#);
        let m: Arc<dyn ChatModel> = s.clone();
        let capture = Capture::default();
        let guard = tracing::subscriber::set_default(capture.clone());
        let r = compose(
            &m,
            draft(WALL),
            Composer {
                timeout: Duration::from_secs(5),
                turn_left: Some(Duration::ZERO),
                one_attempt_over: 1500,
            },
        )
        .await;
        drop(guard);
        assert!(r.is_some(), "the draft still goes out as plain bubbles");
        assert_eq!(s.request_count(), 0, "no time left means no model call");
        let msgs = capture.messages();
        assert!(
            msgs.iter()
                .any(|m| m.starts_with("INFO rich compose skipped")),
            "the skip is in the journal: {msgs:?}"
        );
    }

    #[tokio::test]
    async fn a_turn_with_seconds_left_is_skipped_before_a_doomed_request() {
        // Review N9: a `turn_left` of one second is not zero, so the ladder let the request start
        // with a 1 s wall. A model answers a compose prompt in seconds: that request was only ever
        // going to be abandoned, and what the journal got was "rich compose timed out" — the thing
        // this piece exists to replace. A wall under the floor is a recorded skip instead.
        let s = Arc::new(ScriptedModel::new());
        s.push_text(r#"{"bubbles":["ricco"]}"#);
        let m: Arc<dyn ChatModel> = s.clone();
        let capture = Capture::default();
        let guard = tracing::subscriber::set_default(capture.clone());
        let r = compose(
            &m,
            draft(WALL),
            Composer {
                timeout: Duration::from_secs(5),
                turn_left: Some(Duration::from_secs(1)),
                one_attempt_over: 1500,
            },
        )
        .await;
        drop(guard);
        assert!(r.is_some(), "the draft still goes out as plain bubbles");
        assert_eq!(s.request_count(), 0, "a 1s wall cannot be met");
        let msgs = capture.messages();
        assert!(
            msgs.iter()
                .any(|m| m.starts_with("INFO rich compose skipped")),
            "the skip is in the journal: {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| m.contains("rich compose timed out")),
            "a request that cannot answer is not started to fail: {msgs:?}"
        );
    }

    #[tokio::test]
    async fn the_floor_holds_for_an_attempt_asked_directly_too() {
        // The same floor inside `compose_with_model`, where a call site that bounds itself by the
        // turn still arrives (review N9).
        let s = Arc::new(ScriptedModel::new());
        s.push_text(r#"{"bubbles":["ricco"]}"#);
        let m: Arc<dyn ChatModel> = s.clone();
        let capture = Capture::default();
        let guard = tracing::subscriber::set_default(capture.clone());
        let c = Composer {
            timeout: Duration::from_secs(5),
            turn_left: Some(Duration::from_millis(900)),
            one_attempt_over: 1500,
        };
        let r = compose_with_model(&m, WALL, "inventario", "en", &[], &c, 2).await;
        drop(guard);
        assert!(r.is_none(), "nothing was asked, so nothing was composed");
        assert_eq!(s.request_count(), 0, "900ms cannot answer a compose call");
        let msgs = capture.messages();
        assert!(
            msgs.iter()
                .any(|m| m.starts_with("INFO rich compose skipped")),
            "the skip is recorded, not a timeout: {msgs:?}"
        );
        assert!(
            !msgs.iter().any(|m| m.contains("rich compose timed out")),
            "{msgs:?}"
        );
    }

    #[tokio::test]
    async fn a_compose_timeout_under_the_floor_is_skipped_and_blames_the_setting() {
        // Review M3, with the reviewer's input: an operator who thinks 25 s is too generous sets
        // `LUCINA_RICH_COMPOSE_TIMEOUT_MS=1500` (config.rs allows 1000). Rich replies are off on
        // every bounded turn, and before this fix the ladder — which read only the turn — let each
        // one fall through to the attempt's gate, which printed "no turn time left for it" on a
        // turn that had 60 s. The floor is now read where both numbers meet, and the journal says
        // which bound bit.
        let s = Arc::new(ScriptedModel::new());
        s.push_text(r#"{"bubbles":["ricco"]}"#);
        let m: Arc<dyn ChatModel> = s.clone();
        let capture = Capture::default();
        let guard = tracing::subscriber::set_default(capture.clone());
        let r = compose(
            &m,
            draft(WALL),
            Composer {
                timeout: Duration::from_millis(1500),
                turn_left: Some(Duration::from_secs(60)),
                one_attempt_over: 1500,
            },
        )
        .await;
        drop(guard);
        assert!(r.is_some(), "the draft still goes out as plain bubbles");
        assert_eq!(s.request_count(), 0, "a 1500ms wall cannot be met");
        let lines = capture.lines_about("rich compose skipped");
        assert_eq!(lines.len(), 1, "the skip is in the journal: {lines:?}");
        assert!(
            lines[0].starts_with("INFO rich compose skipped"),
            "recorded where the journal prints: {lines:?}"
        );
        assert!(
            lines[0].contains("configured compose timeout"),
            "the setting is what bit: {lines:?}"
        );
        assert!(
            !lines[0].contains("the turn has no time left"),
            "the turn had 60 s: {lines:?}"
        );
        assert!(
            !capture
                .messages()
                .iter()
                .any(|m| m.contains("rich compose timed out")),
            "{:?}",
            capture.messages()
        );
    }

    /// Asked and never answered: the composer of the 25 s the owner waited for in TC-C068's measurement.
    struct Never;

    #[async_trait::async_trait]
    impl ChatModel for Never {
        async fn complete(&self, _: ChatRequest) -> Result<lucina_llm::ChatResponse, LlmError> {
            std::future::pending().await
        }
    }

    /// Answers, but not before `after` — a composer that is slow rather than stuck.
    struct Slowly {
        after: Duration,
        answer: &'static str,
    }

    #[async_trait::async_trait]
    impl ChatModel for Slowly {
        async fn complete(&self, _: ChatRequest) -> Result<lucina_llm::ChatResponse, LlmError> {
            tokio::time::sleep(self.after).await;
            Ok(lucina_llm::ChatResponse {
                message: Message::assistant(self.answer),
                finish_reason: Some("stop".into()),
                usage: None,
                model: "slowly".into(),
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_composer_that_never_answers_holds_the_reply_for_the_window_only() {
        // TC-C068 §1's whole point: 25 s of composer was 23 s of nobody answering. He is answered after
        // the short window with the plain bubbles the fallback already makes, and the wait for the model
        // goes on behind the reply instead of in front of it.
        let m: Arc<dyn ChatModel> = Arc::new(Never);
        let began = tokio::time::Instant::now();
        let d = deliver(
            &m,
            draft_final(false, true),
            composer(Duration::from_secs(30)),
            Duration::from_secs(2),
        )
        .await;
        assert_eq!(
            began.elapsed(),
            Duration::from_secs(2),
            "the window is what he waits for, not the composer's 30 s wall"
        );
        let Delivery::Late { plain, late } = d else {
            panic!(
                "a composer that never answers leaves the plain bubbles and still owes its answer"
            )
        };
        let left = compose(
            &m,
            draft_final(true, true),
            composer(Duration::from_secs(5)),
        )
        .await
        .expect("the same draft is a message when the composer is skipped");
        assert_eq!(plain.bubbles, left.bubbles, "the fallback's bubbles");
        assert_eq!(plain.actions, left.actions, "and its buttons");
        assert_eq!(plain.lang, left.lang);
        // Nothing is left running behind a reply nobody waits for: the owed future is dropped here, and
        // `Never` never answers it, which is exactly the case the caller's edit ignores.
        drop(late);
    }

    #[tokio::test(start_paused = true)]
    async fn a_composer_that_answers_in_time_gives_the_rich_reply_as_today() {
        let s = ScriptedModel::new();
        s.push_text(
            r#"{"bubbles":["ricco"],"blocks":[{"type":"card","title":"T","body":"corto"}]}"#,
        );
        let m = model(s);
        let d = deliver(
            &m,
            draft(WALL),
            composer(Duration::from_secs(30)),
            Duration::from_secs(2),
        )
        .await;
        let Delivery::Rich(r) = d else {
            panic!("an answer inside the window is the reply, not a promise")
        };
        assert_eq!(r.bubbles, ["ricco"]);
        assert_eq!(r.blocks.len(), 1);
        // The same draft through the door that always waits: nothing about the rich reply changed.
        let s = ScriptedModel::new();
        s.push_text(
            r#"{"bubbles":["ricco"],"blocks":[{"type":"card","title":"T","body":"corto"}]}"#,
        );
        let same = compose(&model(s), draft(WALL), composer(Duration::from_secs(30)))
            .await
            .expect("composed");
        assert_eq!(same.bubbles, r.bubbles);
        assert_eq!(same.blocks, r.blocks);
        assert_eq!(same.actions, r.actions);
        assert_eq!(same.lang, r.lang);
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_answer_is_still_owed_and_ends_on_its_own_wall() {
        // The window closed on an attempt that was only slow, so the answer must still arrive: dropping it
        // with the wait would leave the owner with the plain bubbles forever (TC-C068 §1).
        let m: Arc<dyn ChatModel> = Arc::new(Slowly {
            after: Duration::from_secs(3),
            answer: r#"{"bubbles":["ricco"]}"#,
        });
        let began = tokio::time::Instant::now();
        let d = deliver(
            &m,
            draft(WALL),
            composer(Duration::from_secs(10)),
            Duration::from_secs(2),
        )
        .await;
        let Delivery::Late { plain, mut late } = d else {
            panic!("a composer that answers after the window owes its answer")
        };
        assert_eq!(began.elapsed(), Duration::from_secs(2));
        assert_ne!(plain.bubbles, ["ricco"], "what went out was the fallback");
        let rich = late
            .as_mut()
            .await
            .expect("the attempt was left unpolled, never cancelled");
        assert_eq!(rich.bubbles, ["ricco"]);
        assert_eq!(
            began.elapsed(),
            Duration::from_secs(3),
            "driven on, it kept the wall it started under"
        );
        // The late answer must be dressed identically to the in-time answer (same preset actions and lang).
        let fast: Arc<dyn ChatModel> = Arc::new(Slowly {
            after: Duration::from_secs(0),
            answer: r#"{"bubbles":["ricco"]}"#,
        });
        let in_time = compose(&fast, draft(WALL), composer(Duration::from_secs(10)))
            .await
            .expect("in-time compose");
        assert_eq!(rich.actions, in_time.actions);
        assert_eq!(rich.lang, in_time.lang);
        assert!(
            rich.actions
                .iter()
                .any(|a| a["id"].as_str() == Some("hint-reminder")),
            "late rewrite lost preset hint action: {:?}",
            rich.actions
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_answer_keeps_the_waiting_confirmation_actions() {
        let m: Arc<dyn ChatModel> = Arc::new(Slowly {
            after: Duration::from_secs(3),
            answer: r#"{"bubbles":["Add dentist on Monday at 10:00?"]}"#,
        });
        let waiting = Draft {
            text: "**Pending calendar event**\n- Title: Dentist appointment\n- When: Monday at 10:00–11:00\n- Location: Aarhus Dental Clinic\n\nReply yes or no.",
            user_text: "add dentist Monday at 10",
            action: "calendar_confirm",
            action_result: "awaiting confirmation",
            use_model: true,
            over_budget: false,
        };
        let d = deliver(
            &m,
            waiting,
            composer(Duration::from_secs(10)),
            Duration::from_secs(2),
        )
        .await;
        let Delivery::Late { plain, mut late } = d else {
            panic!("expected late delivery for slow composer")
        };
        fn ids(actions: &[Value]) -> Vec<&str> {
            actions.iter().filter_map(|a| a["id"].as_str()).collect()
        }
        assert_eq!(
            ids(&plain.actions),
            vec!["confirm-yes", "confirm-no", "confirm-edit"],
            "plain delivery carries confirmation buttons"
        );
        let rich = late.as_mut().await.expect("late composed answer");
        assert_eq!(rich.bubbles, ["Add dentist on Monday at 10:00?"]);
        assert_eq!(
            ids(&rich.actions),
            vec!["confirm-yes", "confirm-no", "confirm-edit"],
            "late rewrite must keep the Yes/No confirmation actions: {:?}",
            rich.actions
        );
    }

    #[test]
    fn the_floor_names_whichever_bound_is_too_small() {
        // The one place both numbers are read, at the three inputs where they disagree (review M3).
        let c = |timeout: u64, turn: Option<u64>| Composer {
            timeout: Duration::from_millis(timeout),
            turn_left: turn.map(Duration::from_secs),
            one_attempt_over: 1500,
        };
        let why = |timeout, turn| {
            wall_below_floor(&c(timeout, turn))
                .unwrap_or("started")
                .to_owned()
        };
        assert_eq!(
            why(1500, Some(60)).as_str(),
            "the configured compose timeout is under the shortest answerable wall",
            "a turn with time and a setting without it"
        );
        assert_eq!(
            why(25000, Some(1)).as_str(),
            "the turn has no time left to compose in",
            "a generous setting cannot promise a wall the turn will not fund"
        );
        assert_eq!(why(25000, Some(60)), "started");
        assert_eq!(why(25000, None), "started");
        // An unbounded turn is capped by the setting alone, and the attempt's wall is the smaller.
        assert_eq!(
            attempt_wall(None, Duration::from_millis(1500), Duration::ZERO),
            Duration::from_millis(1500)
        );
        assert_eq!(
            attempt_wall(
                Some(Duration::from_secs(9)),
                Duration::from_secs(25),
                Duration::from_secs(8)
            ),
            Duration::from_secs(1),
            "what the earlier attempts spent is gone"
        );
    }
}
