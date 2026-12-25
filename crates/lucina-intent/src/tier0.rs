//! `src/lucina-intent.js`: tier 0 (deterministic, no LLM), the direct
//! plans, `shouldUseFullPlan` and the misrouted-tool-intent guard.

use serde_json::{json, Value};

use crate::grocery::parse_grocery_intent;
use crate::heuristics::*;
use crate::re;

pub const INTENTS: &[&str] = &[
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
    "study_focus_reminders",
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
    "computer_task",
    "browser",
    "email.list",
    "email.read",
    "email.send",
    "agent_task",
    "agent_message",
    "flaw_report",
    "parcel_track",
    "lucina_log_inspect",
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
    "discord_admin",
    "unknown",
];

/// Where a classification came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Tier0,
    Tier1,
    Fallback,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Classification {
    pub intent: String,
    pub confidence: f64,
    pub source: Source,
    pub needs_memory: bool,
    pub needs_tools: bool,
    pub reply_mode: String,
    pub scope: String,
}

impl Classification {
    fn t0(
        intent: &str,
        confidence: f64,
        needs_memory: bool,
        needs_tools: bool,
        reply_mode: &str,
    ) -> Self {
        Self {
            intent: intent.into(),
            confidence,
            source: Source::Tier0,
            needs_memory,
            needs_tools,
            reply_mode: reply_mode.into(),
            scope: "all".into(),
        }
    }

    pub fn tier0(&self) -> bool {
        self.source == Source::Tier0
    }

    /// `safeFallbackDecision` of the intent router (tier 1 failed).
    pub fn fallback() -> Self {
        Self {
            intent: "unknown".into(),
            confidence: 0.0,
            source: Source::Fallback,
            needs_memory: false,
            needs_tools: false,
            reply_mode: "chat".into(),
            scope: "all".into(),
        }
    }

    /// A tier-1 classifier answer that was not JSON.
    pub fn unparsed() -> Self {
        Self {
            intent: "unknown".into(),
            confidence: 0.0,
            source: Source::Tier1,
            needs_memory: true,
            needs_tools: false,
            reply_mode: "full_plan".into(),
            scope: "all".into(),
        }
    }
}

pub fn default_reply_mode(intent: &str) -> &'static str {
    match intent {
        "social_greeting"
        | "agent_status_check"
        | "explicit_memory_recall"
        | "temporal_query"
        | "continue_current_topic"
        | "new_topic"
        | "flaw_report"
        | "parcel_track"
        | "chat" => "chat",
        "list_reminders"
        | "oracle_monitor"
        | "model_status"
        | "revive_qwen"
        | "poko_news_scout_retry"
        | "lucina_log_inspect"
        | "study_focus_reminders"
        | "social_post"
        | "calendar_event"
        | "spreadsheet_update"
        | "agent_task"
        | "agent_message"
        | "browser"
        | "email.list"
        | "email.read"
        | "email.send" => "direct",
        _ => "full_plan",
    }
}

/// `normalizeConfidence`.
pub fn normalize_confidence(v: &Value) -> f64 {
    if let Some(n) = v.as_f64() {
        return n.clamp(0.0, 1.0);
    }
    let text = match v {
        Value::String(s) => s.to_lowercase(),
        Value::Null => String::new(),
        other => other.to_string().to_lowercase(),
    };
    match text.as_str() {
        "high" => 0.92,
        "medium" => 0.78,
        "low" => 0.45,
        t => match t.trim().parse::<f64>() {
            Ok(n) if n.is_finite() => {
                if n > 1.0 {
                    (n / 100.0).min(1.0)
                } else {
                    n.clamp(0.0, 1.0)
                }
            }
            _ => 0.5,
        },
    }
}

/// Tier-1 JSON answer to a classification (`classifyLucinaIntentWithModel`
/// after parsing). `travel_text` is the message plus the memory given to
/// the classifier (Node checks both for travel words).
pub fn from_model_json(v: &Value, user_text: &str, memory: &str, s: &Settings) -> Classification {
    let mut intent = v["intent"]
        .as_str()
        .filter(|i| INTENTS.contains(i))
        .unwrap_or("unknown")
        .to_owned();
    if !s.oracle_monitor && intent == "oracle_monitor" {
        intent = "chat".into();
    }
    if intent == "list_reminders"
        && looks_like_travel_info(
            &[user_text, memory]
                .iter()
                .filter(|x| !x.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join("\n"),
        )
    {
        intent = "chat".into();
    }
    let reply_mode = v["reply_mode"]
        .as_str()
        .filter(|m| ["direct", "chat", "after_tool", "full_plan"].contains(m))
        .map(str::to_owned)
        .unwrap_or_else(|| default_reply_mode(&intent).into());
    Classification {
        confidence: normalize_confidence(&v["confidence"]),
        source: Source::Tier1,
        needs_memory: truthy(&v["needs_memory"]),
        needs_tools: truthy(&v["needs_tools"]),
        reply_mode,
        scope: if v["scope"] == "today" {
            "today"
        } else {
            "all"
        }
        .into(),
        intent,
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Null => false,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

const PURE_GREETING: &str = r"^(?:ciao|buongiorno|buonasera|buonanotte|hey+|hi+|hello+|hej+|ehi|salve|yo|halla|godmorgen|godaften)[\s,!.?🌀-🫿☀-➿]*(?:lucina|flar?e|hermes|pokoin)?[\s,!.?🌀-🫿☀-➿]*$";
const HOW_ARE_YOU: &str = r"^(?:(?:ciao|salve|buongiorno|buonasera|hey+|hi+|hello+|ehi)[\s,!.!]*)?(?:come va|come stai|come butta|come te la passi|tutto bene|tutto ok|tutto OK|how are you|how'?s it going|what'?s up|wass?up)[\s,!.?]*$";
const STATUS_PING: &str = r"^(?:(?:ciao|buongiorno|salve|hey+|hi+|hej)[\s,!.!]*)?(?:ci sei|sei attiv[oa]|sei vivo|sei sveglio|sei online|er du der|er du vågen|ping|pong|test|funzioni|funziona|stai funzionando|rispondi se ci sei|are you (?:there|alive|awake|up)|you (?:alive|up)|status check)[\s?.!]*$";
const TEMPORAL_QUERY: &str = r"\b(?:a che ora|che ora (?:era|erano|e'|è|e)|che giorno (?:e'|è|e|era)|quanto manca|quanti giorni|che data|quando (?:scade|parte|arriva)|scadenza|mi sembra di avere|il mio appuntamento|l'appuntamento|still (?:upcoming|ahead|relevant)|already (?:done|happened|past)|is it past)";
const CONTINUATION: &str = r"^(?:(?:ciao|hey|ok)[\s,!.!]*)?(?:e (?:poi|per|adesso|ora|quindi|invece|allora|quello)|quindi|proseguiamo|continuiamo|continua (?:da|dove|con|a )|vamos|andiamo avanti|ok e |e allora|e adesso|e per la|e per il|s[iì][\s,!.!]*però)";

/// `looksLikeDirectLogInspectRequest` (`src/lucina-log-inspect.js`).
pub fn looks_like_direct_log_inspect(text: &str) -> bool {
    if crate::notes::looks_like_store_note(text) || !looks_like_harness_or_log_task(text) {
        return false;
    }
    if re!(r"\b(fix|patch|repair|refactor|implement|commit|deploy|bug|codebase|\brepo\b|codex|cursor)\b", "i").test(text) {
        return false;
    }
    if re!(r"(harness|deepseek|dsh|mimir)", "i").test(text)
        && re!(r"(use|try|run|with|dig|prov)", "i").test(text)
    {
        return false;
    }
    re!(
        r"\b(?:logs?|logging|logfiles?|journalctl|docker logs|lucina log|hermes-lucina)\b",
        "i"
    )
    .test(text)
        || (re!(r"(stack trace|error message)", "i").test(text)
            && re!(r"(lucina|hermes|ollama|docker)", "i").test(text))
}

/// `classifyLucinaIntentTier0(userText, memoryContext)`.
pub fn classify_tier0(text: &str, memory: &str, s: &Settings) -> Option<Classification> {
    use Classification as C;
    let len = lucina_store::timeutil::utf16_len(text);
    // The owner's mail on her own computer ("Explore Outlook in your sandbox", "has Giuseppe
    // sent an email …"): first, so no shortcut or earlier turn (a voice note about errands)
    // can take it. Each message is its own intent; `memory` is not consulted.
    if let Some(action) = crate::computer_route::email_action(text) {
        return Some(C::t0(action, 0.97, false, true, "direct"));
    }
    if crate::computer_route::wants_browser(text) {
        return Some(C::t0("browser", 0.97, false, true, "direct"));
    }
    if crate::computer_route::wants_computer(text) {
        return Some(C::t0("computer_task", 0.97, false, true, "direct"));
    }
    // A message for Claude, Grok or Lucina Agents ("tell Claude that…", "use Lucina agents"):
    // its own route (`crate::reach`), ahead of every rule a link or a plugin word could trigger.
    if crate::reach::is_request(text) {
        return Some(C::t0("agent_message", 0.97, true, true, "direct"));
    }
    // "flaw: the card stays active": into the tracker (`crate::flaw`); a plain report is Jev's to route.
    if crate::flaw::is_report(text) {
        return Some(C::t0("flaw_report", 0.97, false, true, "chat"));
    }
    if !looks_like_reminder_request(text) && explicit_recall(text) {
        return Some(C::t0("explicit_memory_recall", 0.9, true, false, "chat"));
    }
    if let Some(g) = parse_grocery_intent(text) {
        return Some(C::t0(g.intent, 0.97, true, true, "direct"));
    }
    if looks_like_generate_image(text) {
        return Some(C::t0("generate_image", 0.95, false, true, "full_plan"));
    }
    if looks_like_direct_log_inspect(text) {
        return Some(C::t0("lucina_log_inspect", 1.0, true, true, "direct"));
    }
    if looks_like_personal_state_query(text) {
        return Some(C::t0("explicit_memory_recall", 0.9, true, false, "chat"));
    }
    if looks_like_travel_info(text) {
        if looks_like_delegation_request(text) {
            return Some(C::t0("cursor_task", 0.92, true, true, "direct"));
        }
        return Some(C::t0("chat", 1.0, true, false, "chat"));
    }
    if looks_like_reminder_list(text) {
        let mut c = C::t0("list_reminders", 1.0, false, false, "direct");
        c.scope = reminder_list_scope(text).into();
        return Some(c);
    }
    if looks_like_poko_status(text)
        || looks_like_poko_news_scout_retry(text)
        || looks_like_poko_news_scout_retry_followup(text, memory)
    {
        return Some(C::t0("poko_news_scout_retry", 1.0, false, true, "direct"));
    }
    if looks_like_explicit_web_search(text) {
        return Some(C::t0("web_crawl", 0.9, true, true, "full_plan"));
    }
    if looks_like_web_crawl(text) {
        return Some(C::t0("web_crawl", 0.92, true, true, "full_plan"));
    }
    if looks_like_site_browse_or_opinion(text) {
        return Some(C::t0("web_crawl", 0.9, true, true, "full_plan"));
    }
    if looks_like_study_focus_reminder(text) {
        return Some(C::t0("study_focus_reminders", 1.0, false, true, "direct"));
    }
    let trimmed = text.trim();
    if re!(STATUS_PING, "i").test(trimmed) {
        return Some(C::t0("agent_status_check", 0.95, false, false, "chat"));
    }
    if re!(PURE_GREETING, "iu").test(trimmed) || re!(HOW_ARE_YOU, "i").test(trimmed) {
        return Some(C::t0("social_greeting", 0.95, false, false, "chat"));
    }
    if len < 200 && re!(TEMPORAL_QUERY, "i").test(text) {
        return Some(C::t0("temporal_query", 0.8, true, false, "chat"));
    }
    if len < 120 && re!(CONTINUATION, "i").test(text) {
        return Some(C::t0("continue_current_topic", 0.8, true, false, "chat"));
    }
    // An appointment, meeting or session with a day ("Mentor session 6 november at 12:30") is
    // an event for the calendar, ahead of the reminder rule (which takes any "at 12:30").
    if crate::calendar::looks_like_event(text) || crate::calendar::looks_like_dated_time(text) {
        return Some(C::t0("calendar_event", 0.95, false, true, "direct"));
    }
    if looks_like_reminder_request(text) {
        return Some(C::t0("schedule_reminder", 1.0, false, true, "direct"));
    }
    // A question starts nothing: the direct side-effect arms below name a post, a spreadsheet write
    // or a coding run from words alone and run at confidence 1.0, so a message that asks about the
    // world would change it ("post the news at 18:00?", 2026-12-25, TC-C044 review F3). The reminder
    // arm above is the one rule that reads a time as a target and may keep running.
    let asks = looks_like_question(text);
    if looks_like_conversational_advice(text) || looks_like_education_or_study(text) {
        return Some(C::t0("chat", 1.0, true, false, "chat"));
    }
    if !asks && looks_like_revive_qwen(text) {
        return Some(C::t0("revive_qwen", 1.0, false, true, "direct"));
    }
    // `model_status` answers a question ("which model are you using?") with a read, so the gate
    // does not belong on it: it is `direct` but starts nothing.
    if looks_like_model_status(text) {
        return Some(C::t0("model_status", 1.0, false, true, "direct"));
    }
    if !asks && s.oracle_monitor && looks_like_oracle_monitor(text) {
        return Some(C::t0("oracle_monitor", 1.0, false, true, "direct"));
    }
    if !asks && looks_like_spreadsheet_write(text) {
        return Some(C::t0("spreadsheet_update", 1.0, true, true, "direct"));
    }
    if looks_like_graph(text) {
        return Some(C::t0("graph_task", 0.92, true, true, "full_plan"));
    }
    if !asks
        && (re!(
            r"^\s*(?:puoi\s+|potresti\s+)?controlla\b.{0,50}(deploy|running|servizio|server|tunnel|stato)",
            "i"
        )
        .test(text)
            || looks_like_delegation_request(text))
    {
        return Some(C::t0("cursor_task", 0.9, true, true, "direct"));
    }
    if !asks && looks_like_social_post(text) {
        return Some(C::t0("social_post", 1.0, false, true, "direct"));
    }
    if looks_like_vulnerable_support(text) {
        return Some(C::t0("chat", 1.0, true, false, "chat"));
    }
    if looks_like_actionable(text) {
        if looks_like_delegation_request(text)
            && re!(r"(cursor|codex|commit|deploy|refactor|codebase|\brepo\b|implementa|fix|harness|\blog\b|logs|diagnos|debug)", "i").test(text) {
            return Some(C::t0("cursor_task", 0.88, true, true, "full_plan"));
        }
        if re!(r"(graph|grafico|chart|plot)", "i").test(text) {
            return Some(C::t0("graph_task", 0.88, true, true, "full_plan"));
        }
        if re!(r"(generate|create|draw|immagine|foto|image|comfyui)", "i").test(text) {
            return Some(C::t0("generate_image", 0.88, false, true, "full_plan"));
        }
    }
    if s.fast_chat && !looks_like_complex(text, s) {
        return Some(C::t0("chat", 0.95, true, false, "chat"));
    }
    None
}

/// `isMisroutedTier0ToolIntent`.
pub fn is_misrouted(c: &Classification, text: &str, memory: &str) -> bool {
    match c.intent.as_str() {
        "oracle_monitor" => !looks_like_oracle_monitor(text),
        "model_status" => !looks_like_model_status(text),
        "revive_qwen" => !looks_like_revive_qwen(text),
        "spreadsheet_update" => !looks_like_spreadsheet_write(text),
        "computer_task" => !crate::computer_route::wants_computer(text),
        "browser" => !crate::computer_route::wants_browser(text),
        "email.list" | "email.read" | "email.send" => {
            crate::computer_route::email_action(text) != Some(c.intent.as_str())
        }
        "social_post" => !looks_like_social_post(text),
        "poko_news_scout_retry" => {
            !(looks_like_poko_news_scout_retry(text)
                || looks_like_poko_news_scout_retry_followup(text, memory))
        }
        _ => false,
    }
}

/// `shouldUseFullPlan`.
pub fn should_use_full_plan(c: &Classification, text: &str, s: &Settings) -> bool {
    if c.intent == "lucina_log_inspect" && c.tier0() {
        return false;
    }
    if c.intent == "cursor_task" && c.tier0() && c.confidence >= 0.85 {
        return false;
    }
    if c.confidence < s.confidence_min
        || c.intent == "unknown"
        || c.reply_mode == "full_plan"
        || c.reply_mode == "after_tool"
        || (c.needs_tools && c.reply_mode != "direct")
    {
        return true;
    }
    s.aggressive_tool_routing
        && !text.is_empty()
        && looks_like_actionable(text)
        && (c.intent == "chat" || c.reply_mode == "chat")
}

/// `buildDirectPlan`.
pub fn direct_plan(c: &Classification, text: &str, memory: &str, s: &Settings) -> Option<Value> {
    Some(match c.intent.as_str() {
        "list_reminders" => {
            let scope = if c.scope.is_empty() {
                reminder_list_scope(text).to_owned()
            } else {
                c.scope.clone()
            };
            json!({"action": "list_reminders", "scope": scope})
        }
        "poko_news_scout_retry" => {
            json!({"action": "poko_news_scout_retry", "ack": "Starting the Bot Hospital on Poko (peer1) and retrying the news scout now."})
        }
        "model_status" => {
            json!({"action": "model_status_task", "ack": "Checking which model is loaded now."})
        }
        "revive_qwen" => {
            json!({"action": "revive_qwen_task", "ack": "Bringing Qwen 3.8 back onto the GPU now."})
        }
        "oracle_monitor" => {
            if !s.oracle_monitor {
                return None;
            }
            json!({"action": "oracle_monitor_task", "ack": "Checking CPU and memory on the configured Oracle instances now."})
        }
        "spreadsheet_update" => {
            let prompt = [
                "Update the appropriate Google Drive spreadsheet according to this user request and any relevant memory rules.",
                "Before writing, inspect Drive spreadsheet candidates and choose the workbook/sheet that best matches the request domain, filenames, sheet names, and headers.",
                "Actually write the data, upload the workbook back to Drive, and verify the result before reporting success.",
                &format!("Request/context:\n{}", text.trim()),
            ]
            .join("\n\n");
            let both = [text, memory]
                .iter()
                .filter(|x| !x.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            json!({
                "action": "spreadsheet_update_task",
                "prompt": prompt,
                "spreadsheetName": default_spreadsheet_name(&both),
                "ack": "Checking the Google Sheet and trying to update it now.",
            })
        }
        "social_post" => {
            json!({"action": "poko_news_scout_retry", "ack": "Asking Poko on the Oracle server to publish to the Pokoin News channel now."})
        }
        "schedule_reminder" => {
            json!({"action": "schedule_reminder", "text": "", "dueDate": "", "ack": "I will schedule that reminder now."})
        }
        // The calendar bridge creates it when it can parse it; otherwise the planner fills it in.
        "calendar_event" => json!({"action": "calendar_event"}),
        "lucina_log_inspect" => {
            json!({"action": "lucina_log_inspect", "prompt": text.trim(), "ack": "Reading Lucina's logs (docker + journalctl) now."})
        }
        "cursor_task" => {
            let prompt = [
                "DeepSeek Harness task for Hermes/Lucina on nezopt using local Qwen 3.8 27B.",
                "Do NOT use Codevira MCP. Do NOT ask what to do next — execute immediately.",
                "For log/diagnostic requests: run ONLY shell inspection:",
                "  docker logs hermes-lucina-nez --tail 200",
                "  journalctl -u docker -n 100 --no-pager",
                "Then summarize concrete findings (errors, lines, root cause). No filler.",
                &format!("User request:\n{}", text.trim()),
            ]
            .join("\n\n");
            json!({"action": "cursor_task", "prompt": prompt, "ack": "Starting Harness with local Qwen on nezopt for this task now."})
        }
        "computer_task" | "browser" | "email.list" | "email.read" | "email.send" => {
            return crate::computer_route::plan(text)
        }
        "study_focus_reminders" => {
            json!({"action": "study_focus_reminders", "ack": "Scheduling the study reminders (focus/dopamine) for today's session."})
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s() -> Settings {
        Settings {
            fast_chat: true,
            ..Settings::default()
        }
    }

    fn intent(t: &str) -> Option<String> {
        classify_tier0(t, "", &s()).map(|c| c.intent)
    }

    /// The same with `fast_chat` off, which is the nezopt setting (`config.rs:545`) and the one the
    /// review's table was measured under.
    fn routed(t: &str) -> Option<String> {
        classify_tier0(t, "", &Settings::default()).map(|c| c.intent)
    }

    #[test]
    fn events_go_to_the_calendar_and_reminders_stay_reminders() {
        // 2026-10-30: this reply to her question about his Mentor meeting became a reminder.
        for t in [
            "Mentor session 6 november at 12:30",
            "6 november at 12:30",
            "lezione di reti giovedì alle 10",
            "colloquio con Anna il 3 dicembre alle 15",
        ] {
            assert_eq!(intent(t).as_deref(), Some("calendar_event"), "{t}");
        }
        for t in [
            "ricordami domani alle 9 di pagare",
            "remind me on 6 november at 12:30 about the mentor session",
            "alle 21:30 di fare la doccia",
            "timer 20 minuti",
        ] {
            assert_eq!(intent(t).as_deref(), Some("schedule_reminder"), "{t}");
        }
        let c = classify_tier0("Mentor session 6 november at 12:30", "", &s()).unwrap();
        assert_eq!(
            direct_plan(&c, "Mentor session 6 november at 12:30", "", &s()),
            Some(json!({"action": "calendar_event"}))
        );
    }

    #[test]
    fn tier0_like_node() {
        assert_eq!(intent("ciao").as_deref(), Some("social_greeting"));
        assert_eq!(intent("Ciao Lucina!").as_deref(), Some("social_greeting"));
        assert_eq!(intent("come stai?").as_deref(), Some("social_greeting"));
        assert_eq!(intent("ci sei?").as_deref(), Some("agent_status_check"));
        assert_eq!(
            intent("ricordami alle 18:30 di chiamare la mamma").as_deref(),
            Some("schedule_reminder")
        );
        assert_eq!(
            intent("Timer 20 minutes").as_deref(),
            Some("schedule_reminder")
        );
        assert_eq!(
            intent("quali promemoria ho oggi?").as_deref(),
            Some("list_reminders")
        );
        assert_eq!(
            intent("aggiungi il latte alla lista della spesa").as_deref(),
            Some("grocery.shopping_list.add")
        );
        assert_eq!(
            intent("cosa c'è nella lista della spesa?").as_deref(),
            Some("grocery.shopping_list.query")
        );
        assert_eq!(
            intent("ti ricordi cosa avevamo deciso?").as_deref(),
            Some("explicit_memory_recall")
        );
        assert_eq!(intent("che bella giornata").as_deref(), Some("chat"));
        assert_eq!(
            intent("pubblica la news sul canale telegram").as_deref(),
            Some("social_post")
        );
        assert_eq!(
            intent("genera un'immagine di un drago").as_deref(),
            Some("generate_image")
        );
        assert_eq!(
            intent("controlla i log di lucina").as_deref(),
            Some("lucina_log_inspect")
        );
        assert_eq!(
            classify_tier0("che bella giornata", "", &Settings::default()),
            None,
            "without fast chat the model decides"
        );
    }

    /// The `schedule_reminder` arm of `classify_tier0` and its plan, either side of the 2026-12-25
    /// fix: the explicit forms are untouched, a clock time inside a question reaches no plan at all.
    #[test]
    fn the_reminder_rule_keeps_its_explicit_forms_and_loses_its_questions() {
        for t in [
            "alle 18:30 dentista",
            "at 9:00 call mum",
            "ricordami alle 17 di chiamare il dentista",
        ] {
            let c = classify_tier0(t, "", &s()).expect("routed");
            assert_eq!(c.intent, "schedule_reminder", "{t}");
            assert_eq!(
                (c.confidence, c.needs_tools, c.reply_mode.as_str()),
                (1.0, true, "direct"),
                "{t}"
            );
            assert_eq!(
                direct_plan(&c, t, "", &s()),
                Some(json!({
                    "action": "schedule_reminder",
                    "text": "",
                    "dueDate": "",
                    "ack": "I will schedule that reminder now."
                })),
                "{t}"
            );
        }
        for t in [
            "is that the post you shared on iOS at 13:51 today?",
            "the model card he shared on iOS at 13:51 today",
        ] {
            assert_ne!(intent(t).as_deref(), Some("schedule_reminder"), "{t}");
        }
    }

    /// The whole 53-message table of the TC-C044 review (§3), pinned row by row as it must read after
    /// this fix round: every message that was a reminder request on trunk and really is one still is,
    /// and only a real question or report that merely contains a clock time has stopped being one.
    /// Columns: message, `looks_like_reminder_request` (`T`/`F`), the intent `classify_tier0` returns
    /// (`-` = no rule: a tier-1 model call with `LUCINA_FAST_CHAT_ENABLED` off, the nezopt setting,
    /// `chat` 0.95 with it on). A `#` line is a band comment, not a case. Rows 52 and 53 are the
    /// review's residuals; row 50 is a Danish reminder trunk lost and this round recovers.
    #[test]
    fn the_review_table_keeps_every_reminder_it_held() {
        const TABLE: &str = r#"
# 1-15: the explicit and relative forms section 4.9 must not break.
remind me at 08:00 to call the dentist|T|schedule_reminder
remind me at 08:00 to call the dentist?|T|schedule_reminder
set a reminder at 09:00 for the invoice|T|schedule_reminder
can you remind me at 20:00 to lock the door?|T|schedule_reminder
ricordami alle 18:30 di chiamare la mamma|T|schedule_reminder
mi ricordi alle 09:00 di firmare il foglio|T|schedule_reminder
avvisami alle 07:00 che il corriere passa|T|schedule_reminder
mandami un promemoria alle 10:00 per la bolletta|T|schedule_reminder
promemoria per domani alle 17 di chiamare|T|schedule_reminder
Timer 20 minutes|T|schedule_reminder
remind me in 2 hours to stretch|T|schedule_reminder
tra 20 minuti di spegnere il forno|T|schedule_reminder
after 2 days pay the bill|T|schedule_reminder
remind me every monday at 09:00 to log weight|T|schedule_reminder
ricordami domani alle 9 di pagare l'affitto|T|schedule_reminder
# 16-25: bare and leading times, notes to self, the date-dash form.
alle 18:30|T|schedule_reminder
at 08:00 the pills|T|schedule_reminder
alle 18:30 in palestra|T|schedule_reminder
alle 09:00 chiamare il dentista?|T|schedule_reminder
at 7:30 gym|T|schedule_reminder
alle 21:30 di fare la doccia|T|schedule_reminder
call the dentist at 09:00|T|schedule_reminder
mum at 15:30 school pickup|T|schedule_reminder
2026-08-28 — call mum|T|schedule_reminder
28 August 2026 — pay the rent|T|schedule_reminder
# 26-33: reports and questions that merely contain a clock time — the change's whole point.
is that the post you shared on iOS at 13:51 today?|F|-
the model card he shared on iOS at 13:51 today|F|-
il post che ha condiviso alle 13:51|F|-
ha pubblicato il post alle 13:51|F|-
han skrev det at 13:51 i dag|F|-
hun var her at 17:30|F|-
che cosa è successo alle 18:00|F|-
did the post go out at 13:51|F|-
# 34-43: the real reminders this branch lost (review F1) — all reminders again.
puoi ricordarmi alle 18:00 di pagare la bolletta?|T|schedule_reminder
when you get a chance, call the plumber at 09:00|T|schedule_reminder
when the shop opens at 09:00, buy the stamps|T|schedule_reminder
come da accordi, pagare le bollette alle 18:00|T|schedule_reminder
quanto prima, comprare il pane alle 10:00|T|schedule_reminder
how about we leave at 07:30 tomorrow|T|schedule_reminder
Anna ha il dentista alle 17:00|T|schedule_reminder
Giulia ha scuola alle 08:00|T|schedule_reminder
kan du huske at ringe til tandlægen at 17:00?|T|schedule_reminder
quando puoi, paga il bollo alle 18:00|T|schedule_reminder
# 44-47: the escalations (review F3) — a question starts no direct side effect, and it is no
# reminder either, so the turn reaches no plan at all.
post the news at 18:00?|F|-
pubblica la news alle 18:00?|F|-
controlla lo stato del server alle 09:00?|F|-
scrivi sul foglio le ore alle 19:00?|F|-
# 48-53: Danish, and the two forms the review lists as still wrong.
husk at ringe tandlægen at 17:00|T|schedule_reminder
hvad har jeg i kalenderen kl 09:00 i morgen|F|-
påmind mig om at ringe kl 09:00|T|schedule_reminder
alle 08:00 mød Lise|T|schedule_reminder
is the licence MIT-NC at 13:51|T|schedule_reminder
at 12:30 on 6 november?|T|schedule_reminder
"#;
        let s = Settings::default();
        let mut rows = 0;
        for line in TABLE.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if line.starts_with('#') {
                continue;
            }
            rows += 1;
            let parts: Vec<&str> = line.split('|').map(str::trim).collect();
            assert_eq!(
                parts.len(),
                3,
                "row {rows} is not message|RR|intent: {line}"
            );
            let (text, want_rr, want_intent) = (parts[0], parts[1] == "T", parts[2]);
            assert_eq!(
                looks_like_reminder_request(text),
                want_rr,
                "row {rows}: {text:?}"
            );
            assert_eq!(
                classify_tier0(text, "", &s)
                    .map(|c| c.intent)
                    .unwrap_or_else(|| "-".to_owned())
                    .as_str(),
                want_intent,
                "row {rows}: {text:?}"
            );
        }
        assert_eq!(rows, 53);
    }

    /// One test per row of the review's F3 table (2026-12-25): a message that asks starts no
    /// `direct` side-effect rule, and the same words without the `?` still do what they did — so what
    /// pins the row is the question, not the regex.
    #[test]
    fn a_question_about_the_news_starts_no_post() {
        assert_eq!(routed("post the news at 18:00?"), None);
        assert_eq!(routed("pubblica la news alle 18:00?"), None);
        assert_eq!(routed("pubblica la news?"), None);
        // The request forms are untouched.
        assert_eq!(routed("post the news").as_deref(), Some("social_post"));
        assert_eq!(routed("pubblica la news").as_deref(), Some("social_post"));
    }

    #[test]
    fn a_question_about_the_server_starts_no_harness_run() {
        assert_eq!(routed("controlla lo stato del server alle 09:00?"), None);
        // With fast chat on the same words are plain chat, never the coding run.
        assert_eq!(
            intent("controlla lo stato del server alle 09:00?").as_deref(),
            Some("chat")
        );
        assert_eq!(
            routed("controlla lo stato del server").as_deref(),
            Some("cursor_task")
        );
    }

    #[test]
    fn a_question_about_the_sheet_starts_no_drive_write() {
        assert_eq!(routed("scrivi sul foglio le ore alle 19:00?"), None);
        assert_eq!(
            routed("scrivi sul foglio le ore").as_deref(),
            Some("spreadsheet_update")
        );
    }

    #[test]
    fn a_question_about_the_model_still_answers_from_the_rule() {
        // The gate is only for rules that start something. `model_status` is `direct` but reads, so
        // asking it a question keeps its cheap answer instead of costing a model call.
        assert_eq!(
            routed("which model are you using at 09:00?").as_deref(),
            Some("model_status")
        );
    }

    /// F7 (2026-12-25): a turn that is not a reminder request keeps the route it had on trunk. These
    /// are the non-reminder rows of the trunk dump of this branch's own corpus — the same messages,
    /// the same `Settings::default()`, the same clock — read before this fix round and re-read after
    /// it. The question gate is for the rules that start something, so the reading rules, the grocery
    /// pipeline, the calendar and the greetings are all here.
    #[test]
    fn an_ordinary_turn_keeps_the_route_it_had() {
        const ORDINARY: &str = r#"
ciao|social_greeting
ok procedi|chat
e poi?|continue_current_topic
I feel so tired|chat
quanto costa un volo per Roma?|chat
what's in the note trip-plan|chat
a che ora è il volo?|chat
quali promemoria ho oggi?|list_reminders
cosa ho in programma oggi|list_reminders
ti ricordi quando abbiamo preso il pane?|explicit_memory_recall
aggiungi il latte alla lista della spesa|grocery.shopping_list.add
cosa c'è nella lista della spesa?|grocery.shopping_list.query
hvad står på min indkøbsliste|grocery.shopping_list.query
aggiungi in calendario dentista domani alle 9:30|calendar_event
which model are you using?|model_status
riporta Qwen sulla GPU|revive_qwen
pubblica la news sul canale telegram|social_post
use harness to fix the CI|cursor_task
registra 82 kg|spreadsheet_update
controlla i log di lucina|lucina_log_inspect
genera un'immagine di un drago|generate_image
fammi un grafico del patrimonio|graph_task
riassumi https://example.com/articolo|web_crawl
can you send an email to Marco?|email.send
"#;
        let s = Settings::default();
        let rows = ORDINARY
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .count();
        for line in ORDINARY.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let (text, want) = line.split_once('|').unwrap_or((line, ""));
            assert!(
                !looks_like_reminder_request(text),
                "{text:?} is a reminder request"
            );
            assert_eq!(
                classify_tier0(text, "", &s)
                    .map(|c| c.intent)
                    .unwrap_or_else(|| "-".to_owned()),
                want,
                "{text:?}"
            );
        }
        assert_eq!(rows, 24);
    }

    #[test]
    fn plans_and_full_plan_rules() {
        let c = classify_tier0("quali promemoria ho oggi?", "", &s()).unwrap();
        assert_eq!(
            direct_plan(&c, "quali promemoria ho oggi?", "", &s()).unwrap(),
            json!({"action": "list_reminders", "scope": "today"})
        );
        assert!(!should_use_full_plan(&c, "quali promemoria ho oggi?", &s()));
        let r = classify_tier0("ricordami domani alle 9 di pagare", "", &s()).unwrap();
        assert!(!should_use_full_plan(
            &r,
            "ricordami domani alle 9 di pagare",
            &s()
        ));
        let img = classify_tier0("genera un'immagine di un drago", "", &s()).unwrap();
        assert!(should_use_full_plan(
            &img,
            "genera un'immagine di un drago",
            &s()
        ));
        assert_eq!(normalize_confidence(&json!("high")), 0.92);
        assert_eq!(normalize_confidence(&json!("85")), 0.85);
        assert_eq!(normalize_confidence(&json!(85)), 1.0);
    }

    /// The owner's recent turn before "Explode outlook …" (10:58, a voice note about errands).
    const ERRANDS: &str = "[10:58] Giuseppe (voice note): prima la lavanderia, poi il pacco alla posta, poi la spesa e a casa per Teresa.\n[10:58] Lucina: Ok, ho capito il giro delle commissioni.";
    const MCP_CHECK: &str = "Quick check only: has Giuseppe already SENT an email this morning (28 Oct 2026) from givi@au.dk to Marianne/Arkaitz about CRAFT self-assessment / \"Ecosystem self assessment-tool for replication\"? If you can see Outlook Sent or notes, say yes/no. If you cannot check, say cannot check. One short answer.";

    #[test]
    fn explore_outlook_goes_to_the_computer_after_a_voice_note_about_errands() {
        let text = "Explode outlook in your sandbox";
        for settings in [s(), Settings::default()] {
            let c = classify_tier0(text, ERRANDS, &settings).expect("routed");
            assert_eq!(c.intent, "computer_task");
            assert!(c.tier0());
            assert!(
                !should_use_full_plan(&c, text, &settings),
                "a direct plan, no planner LLM"
            );
            assert!(!is_misrouted(&c, text, ERRANDS));
            let p = direct_plan(&c, text, ERRANDS, &settings).expect("plan");
            assert_eq!(p["action"], "computer_task");
            let task = p["task"].as_str().unwrap();
            assert!(
                task.starts_with("Explore Outlook in your sandbox"),
                "{task}"
            );
            assert!(task.contains("givi@au.dk"));
            assert!(task.contains(
                "Read only: do not send, reply, forward, delete, move, archive or change anything."
            ));
            assert_eq!(
                p["ack"],
                "Ok, I'm opening Outlook on my computer and having a look — read-only."
            );
        }
    }

    #[test]
    fn the_mcp_sent_mail_check_is_email_read() {
        let c = classify_tier0(MCP_CHECK, "", &s()).expect("routed");
        assert_eq!(c.intent, "email.read");
        assert!(!should_use_full_plan(&c, MCP_CHECK, &s()));
        let p = direct_plan(&c, MCP_CHECK, "", &s()).unwrap();
        assert_eq!(p["action"], "email.read");
        assert_eq!(p["tool"], "mail_read");
    }

    #[test]
    fn the_computer_route_leaves_reminders_and_errands_alone() {
        assert_eq!(
            intent("ricordami alle 18:30 di controllare Outlook").as_deref(),
            Some("schedule_reminder")
        );
        assert_ne!(
            intent("vado alla posta a ritirare il pacco").as_deref(),
            Some("computer_task")
        );
        let c = classify_tier0("Explode outlook in your sandbox", "", &s()).unwrap();
        assert!(is_misrouted(
            &Classification { ..c.clone() },
            "che bella giornata",
            ""
        ));
    }
}
