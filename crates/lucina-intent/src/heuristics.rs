//! `src/intent-heuristics.js`: IT/EN/DA heuristics shared by tier 0, the
//! planner and the grocery parser. Patterns are verbatim.

use chrono::Utc;
use lucina_store::parser::{parse_relative, ParseOptions};
use lucina_store::timeutil::utf16_len;

use crate::re;

/// Planner settings the heuristics read (Node `config.planner`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// `LUCINA_FAST_CHAT_ENABLED` (default false; on for lucina-nez).
    pub fast_chat: bool,
    /// `LUCINA_FAST_CHAT_MAX_CHARS` (320).
    pub fast_chat_max_chars: usize,
    /// `LUCINA_AGGRESSIVE_TOOL_ROUTING` (default true).
    pub aggressive_tool_routing: bool,
    /// `LUCINA_INTENT_CONFIDENCE_MIN` (0.72).
    pub confidence_min: f64,
    /// `LUCINA_ORACLE_MONITOR_ENABLED` (false on nezopt).
    pub oracle_monitor: bool,
    /// `LUCINA_INTENT_ROUTER_ENABLED` (default true).
    pub intent_router: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            fast_chat: false,
            fast_chat_max_chars: 320,
            aggressive_tool_routing: true,
            confidence_min: 0.72,
            oracle_monitor: false,
            intent_router: true,
        }
    }
}

pub const EXPLICIT_RECALL: &str = r"\b(?:ti ricordi|ti sei ricordat[oa]|ricordi quando|ricordi cosa|ricordi (?:il|la|lo|i|gli|le|di|come|perche'|perché)|ricordati quando|cosa avevamo (?:detto|deciso|visto|fatto|programmato|previsto|organizzato|scelto)|come avevamo (?:detto|deciso|fatto)|avevamo (?:parlato|detto|deciso|visto|fatto|previsto|programmato)(?:\s+di)?|(?:di cui|di che) parlavamo|parlavamo (?:di|ieri|della|del)|l'altra volta|la volta scorsa|due settimane fa|tre settimane fa|un mese fa|qualche (?:settimana|giorno) fa|cosa ti avevo detto|mi avevi detto|can you remember|remind me what|quanto manca all'appuntamento|husker du (?:hva|hvad|what|da)|kan du huske|hva vi (?:ble|blev) enige|hva vi (?:ble|blev) enige|hvad vi (?:ble|blev) enige|hvad havde vi planlagt|remember when|do you remember|what did we (?:decide|say|talk about))\b";

pub fn explicit_recall(text: &str) -> bool {
    re!(EXPLICIT_RECALL, "i").test(text)
}

/// `looksLikeTimerRequest`: the relative-duration parser accepts it.
pub fn looks_like_timer(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let o = ParseOptions {
        tz: chrono_tz::Europe::Rome,
        default_hour: 9,
        default_minute: 0,
        now: Utc::now(),
    };
    parse_relative(text, &o).is_ok()
}

pub fn looks_like_image_spreadsheet_log(text: &str) -> bool {
    let text = text.to_lowercase();
    let scale_photo = re!(r"(bilancia|bathroom scale|body scale|digital scale|peso corporale|weight scale|scala pesapersone)", "i").test(&text)
        && re!(r"\d+[,.]?\d*\s*kg|\bkg\b", "i").test(&text);
    let receipt_photo = re!(
        r"(scontrino|ricevuta|receipt|scontrino fiscale|fiscal receipt|ticket di cassa)",
        "i"
    )
    .test(&text)
        && re!(r"(€|eur|totale|total|importo|amount)", "i").test(&text);
    let caption_log = re!(r"(registra|salva|aggiungi|log|segna|append|metti).{0,40}(foglio|sheet|excel|drive|tabella|weight|peso)", "i").test(&text);
    scale_photo || receipt_photo || caption_log
}

pub fn looks_like_poko_status(text: &str) -> bool {
    let text = text.to_lowercase();
    if !re!(r"\bpoko\b").test(&text) {
        return false;
    }
    re!(r"(what happened|what's wrong|whats wrong|cosa.?è successo|che succede|perch[eé]|why|failed|fallito|down|not posting|non posta|non ha postato|didn.?t post|news\?|status|stato|bravo)", "i").test(&text)
}

pub fn looks_like_poko_news_scout_retry(text: &str) -> bool {
    let text = text.to_lowercase();
    if re!(r"(when i mention|if i mention|mentioning|don.?t just|do not just|remember (?:this|the) conversation|learn from|reread|re-read|read (?:the )?(?:last|previous) message|i meant|what i meant|not asking|stop (?:connecting|routing))", "i").test(&text) {
        return false;
    }
    let retry = re!(
        r"(retry|try again|rerun|run again|run|trigger|restart|start|fix|repair|use|call|invoke|activate|enable|check|help|riprova|ripeti|riesegui|avvia|riavvia|attiva|sistema|ripara|usa|controlla|aiuta)",
        "i"
    );
    if re!(r"(bot hospital|bot-hospital|hospital)", "i").test(&text) {
        return retry.test(&text);
    }
    if re!(r"(news scout|scout run|retry scout)", "i").test(&text) {
        return retry.test(&text);
    }
    if re!(r"\bpoko\b").test(&text)
        && re!(r"(post|publish|pubblica|news|canale|channel|scout)", "i").test(&text)
    {
        return re!(r"(help|retry|fix|force|fai|trigger|run|hospital|didn.?t post|non ha postato|non ha pubblicato|manca il post|fallito|failed|missed)", "i").test(&text);
    }
    if re!(
        r"(lucina|hermes).{0,40}(help|aiuta|fai).{0,40}\bpoko\b",
        "i"
    )
    .test(&text)
    {
        return re!(r"(post|publish|pubblica|news)", "i").test(&text);
    }
    false
}

pub fn looks_like_poko_news_scout_retry_followup(user_text: &str, memory: &str) -> bool {
    let text = user_text.trim().to_lowercase();
    if text.is_empty() {
        return false;
    }
    if !re!(r"^(go again|again|retry|try again|rerun|run again|do it again|fai di nuovo|fallo di nuovo|riprova|riprovaci|ancora)$", "i").test(&text) {
        return false;
    }
    re!(r"(poko|bot hospital|bot-hospital|news scout|pokoin news|news_post_|allowlisted_retry|missing discord|missing telegram|message proof|hypemeter)", "i").test(memory)
}

fn looks_like_manual_social_draft(text: &str) -> bool {
    let text = text.to_lowercase();
    if !re!(r"\b(twitter|x)\b").test(&text) {
        return false;
    }
    if re!(
        r"(publish|send|post|pubblica|invia|manda|posta).{0,40}\b(on|to|su)\s+(twitter|x)\b",
        "i"
    )
    .test(&text)
    {
        return false;
    }
    re!(
        r"(prepare|write|draft|copy|paste|manual|incoll|bozza|prepara|scrivi|testo|qua|qui|here)",
        "i"
    )
    .test(&text)
}

pub fn looks_like_spreadsheet_write(text: &str) -> bool {
    let lower = text.to_lowercase();
    if re!(
        r"(sheet|spreadsheet|google sheet|excel|xlsx|drive|foglio)",
        "i"
    )
    .test(&lower)
    {
        return re!(r"(write|insert|append|log|register|record|save|update|correct|store|add|scrivi|inserisci|aggiungi|registra|salva|aggiorna|correggi|segna)", "i").test(&lower);
    }
    if looks_like_weight_log(&lower)
        && re!(
            r"(registra|salva|log|segna|aggiungi|record|save|append|update|aggiorna|peso|weight)\b",
            "i"
        )
        .test(&lower)
        && re!(r"\d+([.,]\d+)?").test(&lower)
    {
        return true;
    }
    looks_like_image_spreadsheet_log(text)
}

pub fn looks_like_graph(text: &str) -> bool {
    let text = text.to_lowercase();
    if text.trim().is_empty() {
        return false;
    }
    re!(r"(graph|grafico|chart|plot|visualiz|diagramma)", "i").test(&text)
        && re!(r"(crea|create|make|genera|generate|draw|mostra|show|plot|fai|build|from|da|del|della|sheet|foglio|patrimonio|weight|peso)", "i").test(&text)
}

pub fn looks_like_code_project(text: &str) -> bool {
    let text = text.to_lowercase();
    if text.trim().is_empty() {
        return false;
    }
    if re!(r"(cursor|codex|harness|deepseek|\brepo\b|repository|codebase|pull request|\bpr\b)", "i").test(&text)
        && re!(r"(fix|patch|repair|commit|deploy|refactor|implement|inspect|debug|diagnos|run|test|push|merge)", "i").test(&text)
    {
        return true;
    }
    if re!(r"\b(fix|patch|repair|debug|deploy|commit|refactor|implementa|sistema)\b", "i").test(&text)
        && re!(r"(hermes|lucina|pokoin|marketplace|bug|error|fail|crash|build|ci|worker|ollama|nezopt)", "i").test(&text)
    {
        return true;
    }
    re!(r"^(commit|deploy|push|merge)\b.{0,80}$", "i").test(text.trim())
}

/// Not verbatim: Node's patterns matched inside words and "post" passed both of its checks, so
/// "composto", "risposta" or "a posto" read as a request to publish (2026-11-01). Whole words only,
/// and an action needs a place to publish or a post to act on.
pub fn looks_like_social_post(text: &str) -> bool {
    let text = text.to_lowercase();
    if looks_like_poko_news_scout_retry(&text) || looks_like_manual_social_draft(&text) {
        return false;
    }
    if re!(r"\b(add|include|attach|send|post|publish|aggiungi|includi|allega|manda|invia|pubblica)\b.{0,40}\b(images?|photos?|pictures?|media|immagine|foto)\b", "i").test(&text) {
        return true;
    }
    // Only ever a request. "pubblica" and "post" also name things ("la biblioteca pubblica", "il
    // post di ieri"), so alone they count only as the opening imperative.
    if re!(
        r"\b(publish(es|ed|ing)?|pubblicare|pubblica(lo|la|li|le|mi|ci))\b",
        "i"
    )
    .test(&text)
        || re!(
            r"^\s*(please\s+|can you\s+|could you\s+|per favore\s+|puoi\s+|potresti\s+)?(post|pubblica)\b",
            "i"
        )
        .test(&text)
    {
        return true;
    }
    let action = re!(
        r"\b(send(s|ing)?|creat(e[sd]?|ing)|writ(es?|ing)|announc(e[sd]?|ing)|pubblica|(manda|invia|crea)(re|mi|lo|la|li|le|ci|ne)?|scrivi(mi|lo|la|li|le|ci|ne)?)\b",
        "i"
    )
    .test(&text);
    if re!(r"\b(telegram|channels?|canale|news)\b", "i").test(&text) {
        return action || re!(r"\b(post(s|ed|ing)?|posta(re|lo|la|li|le)?)\b", "i").test(&text);
    }
    action && re!(r"\bposts?\b", "i").test(&text)
}

pub fn looks_like_model_status(text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    if re!(
        r"(revive|reload|wake|load|metti|riavvia|riporta).{0,40}qwen",
        "i"
    )
    .test(text)
    {
        return false;
    }
    re!(r"\b(which|what|che|quale)\b.{0,40}\bmodel", "i").test(text)
        || re!(r"\bmodel\b.{0,24}(using|running|loaded|attivo|usi|usando)", "i").test(text)
        || re!(r"(which llm|che modello|quale modello|what are you running|sei su qwen|sei su gemma)", "i").test(text)
        || re!(r"\b(are you|you on|running on|using|sei su|stai usando)\b.{0,40}\b(qwen|gemma|lfm|llm|gpu|cpu)\b", "i").test(text)
        || re!(r"\b(qwen|gemma|lfm)\b.{0,24}\b(or|o|vs|versus)\b.{0,24}\b(qwen|gemma|lfm|cpu|gpu)\b", "i").test(text)
}

pub fn looks_like_revive_qwen(text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    let wants_qwen = re!(r"qwen", "i").test(text);
    let wants_gpu = re!(r"\bgpu\b|vram|7900", "i").test(text);
    let revive = re!(
        r"(revive|reload|wake|load|metti|riavvia|riporta|rimetti|restore|bring back|accendi)",
        "i"
    )
    .test(text);
    wants_qwen && (revive || wants_gpu)
}

pub fn looks_like_oracle_monitor(text: &str) -> bool {
    let text = text.to_lowercase();
    if text.is_empty()
        || !re!(
            r"(oracle|instance|server|peer\s*1|peer1|\boracle peer)",
            "i"
        )
        .test(&text)
    {
        return false;
    }
    re!(
        r"(status|usage|load|check|monitor|health|cpu|memoria|\bram\b|quanto|how much|resource)",
        "i"
    )
    .test(&text)
}

const HTTP_URL: &str = r#"\bhttps?:\/\/[^\s<>"')\]]+"#;

fn extract_urls(text: &str) -> Vec<&str> {
    re!(HTTP_URL, "i").find_all(text)
}

fn is_direct_media(url: &str) -> bool {
    re!(
        r"\.(?:avif|gif|heic|jpe?g|m4a|mov|mp3|mp4|png|svg|wav|webm|webp)(?:[?#]|$)",
        "i"
    )
    .test(url)
}

pub fn looks_like_web_crawl(text: &str) -> bool {
    let urls = extract_urls(text);
    if looks_like_site_browse_or_opinion(text) {
        return true;
    }
    if urls.is_empty() {
        return false;
    }
    let stripped = re!(HTTP_URL, "i").replace_all(text, " ");
    let non_url = re!(r"\s+").replace_all(&stripped, " ");
    let non_url = non_url.trim();
    if re!(r"(crawl4ai|crawl|scrape|extract|read|summari[sz]e|riassumi|estrai|leggi|controlla|check|what(?:'s| is) on|che c.?è|page|website|site|url|pagina|sito)", "i").test(text) {
        return true;
    }
    if non_url.is_empty()
        || re!(
            r"^(this|that|this page|that page|quest[ao]|questa pagina|quel sito|link)$",
            "i"
        )
        .test(non_url)
    {
        return !urls.iter().all(|u| is_direct_media(u));
    }
    if re!(r"\b(what|how|why|which|who|when|where|explain|tell me|show me|answer|compare|review|analy[sz]e|reason|decide|should|can|could|does|do|is|are|implement|install|setup|teach|learn|use|integrate|update|fix|make|build|dimmi|spiega|mostra|rispondi|confronta|analizza|ragiona|decidi|dovrei|posso|puoi|implementa|installa|configura|insegna|impara|usa|integra|aggiorna|sistema|fai|crea)\b", "i").test(non_url) {
        return !urls.iter().all(|u| is_direct_media(u));
    }
    re!(r"(use|usa).{0,24}(web|url|site|website|pagina)", "i").test(text)
}

pub fn looks_like_site_browse_or_opinion(text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    let browse = re!(r"(load|open|browse|check|visit|fetch|pull up|vai su|apri|carica|controlla).{0,40}\b(the\s+)?(site|website|page|url|sito|pagina|link)\b", "i").test(text)
        || re!(r"\b(the\s+)?(site|website|page|sito|pagina)\b.{0,40}\b(opinion|review|feedback|thoughts|analy[sz]e|valuta|opinione|recensione|ux|ui)\b", "i").test(text);
    let opinion = re!(r"\b(your\s+)?(opinion|review|thoughts|take|feedback)\b.{0,40}\b(site|website|page|url|sito|pagina|this|that|it)\b", "i").test(text)
        || re!(r"\bgive me your (opinion|review|take|thoughts)\b", "i").test(text)
        || re!(r"\bwhat do you (think|make)\b.{0,40}\b(this|the|that)?\s*(site|website|page|url|sito|pagina|link)\b", "i").test(text)
        || re!(r"\b(think of|pensa a|pensi di)\b.{0,24}\b(this|the|that|sto|questo)?\s*(site|website|page|sito|pagina)\b", "i").test(text);
    browse || opinion
}

pub fn looks_like_study_focus_reminder(text: &str) -> bool {
    let text = text.to_lowercase();
    if text.is_empty() {
        return false;
    }
    if re!(r"youtube\.com\/watch|youtu\.be\/", "i").test(&text)
        && re!(r"(ricord|remind|mentre\s*studio|while\s*(i\s*)?stud|focus|concentr|these things|queste cose)", "i").test(&text)
    {
        return true;
    }
    if re!(
        r"(ricordami|remind me).{0,50}(mentre\s*studio|while\s*(i\s*)?stud|during\s*(my\s*)?stud)",
        "i"
    )
    .test(&text)
    {
        return true;
    }
    if re!(
        r"(mentre\s*studio|while\s*(i\s*)?stud).{0,50}(ricord|remind|tip|consigli|focus|lucina)",
        "i"
    )
    .test(&text)
    {
        return true;
    }
    re!(r"fai in modo che lucina mi ricord", "i").test(&text)
        && re!(r"(studio|stud)", "i").test(&text)
}

pub fn looks_like_conversational_advice(text: &str) -> bool {
    let text = text.to_lowercase();
    if text.is_empty() {
        return false;
    }
    if re!(r"(notebook\s*lm|notebooklm|study\s+tips?|how\s+(?:can|do|should)\s+i\s+study|any\s+tips|study\s+better|improve\s+(?:my\s+)?studying)", "i").test(&text) {
        return true;
    }
    if re!(
        r"(you should know|should know them|as i (?:said|told)|like i (?:said|told))",
        "i"
    )
    .test(&text)
    {
        return true;
    }
    if re!(r"^(hi|hey|hello|yo|sup|ciao|salve|gm|good (morning|evening|night)|thanks|thank you|ty|thx|ok|okay|k|cool|nice|lol|lmao|see you|bye|later|so\??)\b", "i").test(text.trim()) {
        return true;
    }
    re!(r"(how are you|how'?s it going|what are you up to|how was your day|tell me something|what should i (cook|eat|watch)|i feel (a bit |so )?(tired|good|great|ok|okay|lonely|sad|happy))", "i").test(&text)
}

pub fn looks_like_vulnerable_support(text: &str) -> bool {
    let text = text.to_lowercase();
    if text.is_empty() {
        return false;
    }
    if !re!(r"(porn|masturbat|post[-\s]?nut|urge|craving|relapse|compuls|addict|shame|ashamed|guilt|anxiety|panic|depress|lonel|overwhelmed|mentally overloaded|stress(?:ed)?|burn(?:ed)? out|failed an exam|failed exam|fail(?:ed|ing).{0,30}(exam|test)|overthink.{0,30}sex|self[-\s]?control|suicid|kill myself|hurt myself|self[-\s]?harm)", "i").test(&text) {
        return false;
    }
    re!(
        r"\b(i|i'm|im|me|my|myself|mi|io|sono|ho|ero|sto|stavo)\b",
        "i"
    )
    .test(&text)
        || re!(
            r"(need help|aiuto|non riesco|can't stop|cannot stop|mi vergogno|mi sento|feel|felt)",
            "i"
        )
        .test(&text)
}

pub fn looks_like_education_or_study(text: &str) -> bool {
    let text = text.to_lowercase();
    if text.is_empty() {
        return false;
    }
    if re!(r"(master(?:s)?|phd|thesis|universit|degree|engineering|computer science|studying|atudi|student|corso di laurea|laurea magistrale)", "i").test(&text) {
        return true;
    }
    re!(r"(denmark|danmark|danimarca|aarhus|copenhagen)", "i").test(&text)
        && re!(
            r"(stud|live|master|universit|degree|engineering|atudi)",
            "i"
        )
        .test(&text)
}

pub fn reminder_list_scope(text: &str) -> &'static str {
    if re!(
        r"(today|oggi|per il giorno|for the day|questa giornata|stasera|this evening|tonight)",
        "i"
    )
    .test(&text.to_lowercase())
    {
        "today"
    } else {
        "all"
    }
}

const ACTIONABLE_VERB: &str = r"(book|buy|get|fetch|search|find|check|look up|cerca|trova|compra|prenota|ordina|send|draft|reply|respond|answer|rispondi|replica|schedule|set|create|make|generate|registra|salva|aggiorna|pubblica|remind|avvisami|ricordami|dimmi|mostra|tell me|show me)";

/// Explicitly asks to hand work to an agent; technical vocabulary alone is insufficient.
pub fn looks_like_delegation_request(text: &str) -> bool {
    if re!(r"\b(?:cursor_task|project work|coding agent task)\b", "i").test(text)
        || re!(r"\b(?:fai fare a|delega a|delegate to)\s+\S+", "i").test(text)
    {
        return true;
    }
    // Keep the request and named runner in the same short clause. Connectors also
    // cover forms such as "run the tests with/on Codex" and "give the fix to Cursor".
    re!(
        r"\b(?:fai fare|chiedi a|usa|use|ask|have|get|let|lancia|avvia|start|launch|delega|delegate|manda a|con|tramite|via|with|run\b[^.!?;\n]{0,60}\b(?:with|on)|give\b[^.!?;\n]{0,60}\bto)\s+[^.!?;\n]{0,60}\b(?:cursor|codex|harness|deepseek harness|dsh|claude code|coding agent|qwen|zcode|opencode)\b",
        "i"
    )
    .test(text)
}

pub fn looks_like_harness_or_log_task(text: &str) -> bool {
    let text = text.to_lowercase();
    if text.is_empty() {
        return false;
    }
    if looks_like_code_project(&text) {
        return true;
    }
    let harness = re!(r"(harness|deepseek|dsh|mimir)", "i").test(&text);
    let logs = re!(r"\b(?:logs?|logging|logfiles?|journalctl|docker logs|lucina log|hermes-lucina|stack trace|error message)\b", "i").test(&text);
    let inspect = re!(r"(check|inspect|read|look at|guarda|controlla|leggi|analizza|analyze|debug|diagnose|what do you notice|cosa noti|cosa vedi)", "i").test(&text);
    let code_runner = re!(r"(?:execute|run|launch|start|esegui|lancia).{0,28}(?:code|command|script|fix|patch|test|check|codice|comando)", "i").test(&text);
    let pc_fix = re!(r"(?:pc|computer|nezopt|nespc|local machine|macchina).{0,40}(?:fix|patch|repair|make fixes|sistema|ripara|correggi)", "i").test(&text)
        || re!(r"(?:fix|patch|repair|make fixes|sistema|ripara|correggi).{0,40}(?:pc|computer|nezopt|nespc|local machine|macchina)", "i").test(&text);
    if harness && re!(r"(try|use|run|prov|fai|usa|prova|with harness)", "i").test(&text) {
        return true;
    }
    if code_runner || pc_fix || (logs && inspect) || (harness && logs) {
        return true;
    }
    re!(r"project.?work|cursor_task|coding agent", "i").test(&text)
}

pub fn looks_like_actionable(text: &str) -> bool {
    let text = text.to_lowercase();
    if text.is_empty() || utf16_len(&text) < 8 {
        return false;
    }
    if looks_like_conversational_advice(&text) || looks_like_education_or_study(&text) {
        return false;
    }
    if looks_like_reminder_request(&text) || looks_like_spreadsheet_write(&text) {
        return true;
    }
    if looks_like_vulnerable_support(&text) {
        return false;
    }
    if !re!(ACTIONABLE_VERB, "i").test(&text) {
        return looks_like_travel_info(&text)
            && re!(r"(plan|piano|itinerary|itinerario|when|quando|orari)", "i").test(&text);
    }
    looks_like_web_crawl(&text)
        || looks_like_site_browse_or_opinion(&text)
        || looks_like_graph(&text)
        || looks_like_code_project(&text)
        || re!(r"(image|photo|immagine|foto|comfyui|draw|genera)", "i").test(&text)
        || re!(r"(graph|grafico|chart|plot)", "i").test(&text)
        || re!(r"(sheet|spreadsheet|foglio|excel|drive|peso|weight|scontrino|receipt)", "i").test(&text)
        || looks_like_harness_or_log_task(&text)
        || re!(r"(cursor|codex|commit|deploy|refactor|codebase|\brepo\b|implementa|fix|patch|repair|harness|execute code|run code|make fixes)", "i").test(&text)
        || re!(r"(poko|pokoin|news scout|bot hospital)", "i").test(&text)
}

pub fn looks_like_travel_info(text: &str) -> bool {
    let text = text.to_lowercase();
    let hard = re!(
        r"\b(?:vol[io]|flights?|tren[oi]|trains?|trips?|viagg\w*|airports?|aeroporto|bookings?|bigliett[oi]|itinerar(?:y|ies)|itinerari[oi])\b",
        "i"
    );
    if re!(r"(draw|picture|image|photo|immagine|foto|paint|render|comfyui|genera(?:te)?\s+(an?\s+)?(image|picture|foto|immagine))", "i").test(&text)
        && !hard.test(&text)
    {
        return false;
    }
    if re!(
        r"\b(?:vol[io]|flights?|viagg(?:io|i)|trips?|vacanz[ae]|holidays?|summer)\b",
        "i"
    )
    .test(&text)
        || re!(r"(?<!\breal\s)\bestate\b", "i").test(&text)
    {
        return true;
    }
    if re!(r"\b(?:tren[oi]|trains?|orari|orario|partenz[ae]|arriv[oi]|departures?|arrivals?|itinerar(?:y|ies)|itinerari[oi])\b", "i").test(&text) {
        return true;
    }
    if re!(
        r"\b(?:cph|copenhagen|aarhus|fco|mxp|lin|ory|cdg|rome|roma|milan|milano)\b",
        "i"
    )
    .test(&text)
    {
        return re!(r"\b(?:to|from|verso|da|per|near|around|flights?|vol[io]|tren[oi]|trains?|trips?|viagg\w*|airports?|aeroporto|plan|piano|when|quando|orari|orario|search|cerca)\b", "i").test(&text);
    }
    re!(r"\b(?:aeroporto|airports?|boarding|check-?in|bigliett[oi]|tickets?|prenotazion[ei]|bookings?)\b", "i").test(&text)
}

pub fn looks_like_explicit_web_search(text: &str) -> bool {
    re!(
        r"\bcerca(?:mi)?\b.{0,60}(sito|online|prezzo|web|news|internet)",
        "i"
    )
    .test(text)
        || re!(r"\b(search|look up)\b.{0,40}\b(site|web|price|online)", "i").test(text)
}

pub fn looks_like_generate_image(text: &str) -> bool {
    let text = text.to_lowercase();
    if text.is_empty() || looks_like_spreadsheet_write(&text) || looks_like_graph(&text) {
        return false;
    }
    re!(r"(generate|create|make|draw|paint|render|genera|crea|disegna).{0,40}(image|picture|photo|foto|immagine|drawing|illustration)", "i").test(&text)
        || re!(r"\b(draw|paint|render)\b.{0,48}\b(of|a|an|the|un[oa]?)\b", "i").test(&text)
        || re!(r"\b(comfyui|txt2img|image gen)\b", "i").test(&text)
}

/// A message about the reminders he already has rather than a new one: delete it, move it, correct
/// it ("cancella i promemoria di oggi", "the reminder you sent was wrong", "modify the reminder at
/// 10:00 to 11:00"), or wave one away ("no, forget the reminder at 09:00").
///
/// The last reading is a phrase, not a stem, and it is the phrase and not the verb: `forget` alone would
/// reach `don't forget to call the dentist at 09:00`, which is the ask the refusal guard exempts
/// (2026-12-27, TC-C044 review 6 finding 2's third input — the owner's cancellation of an entry read as a
/// request to create one).
pub fn names_a_reminder_change(text: &str) -> bool {
    re!(r"(?<![\p{L}\p{N}_])(?:cancel|delete|remove|clear|edit|change|move|modify|snooze|postpone|wrong|cancella|elimina|rimuovi|sposta|modifica|rimanda|sbagliat[oaie]|slet|fjern|ændr|ændre|flyt|udsæt|forkert|forget\s+(?:the|a|an|my|il|la|lo|i|tutti)\s+(?:reminders?|promemoria|promemori|påmindels\w*)|dimentic\w*\s+(?:il|la|lo|i|tutti)\s+(?:promemoria|promemori|reminder|reminders))(?![\p{L}\p{N}_])", "iu").test(text)
}

pub fn looks_like_reminder_list(text: &str) -> bool {
    let text = text.to_lowercase();
    if looks_like_travel_info(&text) {
        return false;
    }
    if re!(r"(solo|only|just).{0,20}(viagg|voli|tren|travel|trip)", "i").test(&text)
        || re!(r"(non|not).{0,30}(tutti|all).{0,20}promemoria", "i").test(&text)
    {
        return false;
    }
    // "Cancella i promemoria di oggi", "the reminder you sent was wrong": not a list request.
    if names_a_reminder_change(&text) {
        return false;
    }
    if re!(r"(plans?\s+for\s+(the\s+)?day|what(?:'s| is)\s+on\s+(today|oggi)|anything\s+scheduled|cosa\s+ho\s+(in\s+)?programma\s+(oggi|today|stasera)|agenda\s+(di\s+)?oggi|promemoria\s+(per\s+)?oggi|reminders?\s+(for\s+)?today|scheduled\s+(for\s+)?today|have\s+i\s+got\s+anything)", "i").test(&text) {
        return true;
    }
    let at_time = re!(r"(alle|at)\s+\d{1,2}[:.]\d{2}", "i");
    if re!(r"\b(list|show|see|display|get)\b.{0,24}\breminders?\b", "i").test(&text)
        || re!(r"\b(my|the)\s+reminders\b", "i").test(&text)
        || re!(r"\breminders?\s*\??\s*$", "i").test(text.trim())
    {
        return !at_time.test(&text) || asks_for_the_list(&text);
    }
    // A reminder noun: "ricordami oggi di …" or "my workout schedule" never list.
    if !re!(r"(promemoria|reminder|påmindelse)", "i").test(&text) {
        return false;
    }
    re!(r"(ci sono|quali|lista|elenco|mostra|vedi|hai|oggi|today|futuro|future|futuri|programmati|pending|scheduled|upcoming|quanti|for the day|list|show|hvilke|vis|har jeg|i dag)", "i").test(&text)
        && (!at_time.test(&text) || asks_for_the_list(&text))
        && !re!(r"^(?:\d{4}-\d{2}-\d{2}|\d{1,2}\s+[a-z]+\s+\d{4})\s*[—–-]", "i").test(text.trim())
}

/// A wording that asks for the list of reminders whatever hour follows it, because the hour says which
/// entries he means and not when to act: `list my reminders for tomorrow at 10:00`, `ci sono promemoria
/// alle 16:00?`. The weaker words of [`looks_like_reminder_list`] (`oggi`, `hai`, `today`) keep the old
/// reading, since an hour beside one of them is the shape of a request: `promemoria per domani alle 17`,
/// `promemoria alle 18:30 per la bolletta` (2026-12-26, TC-C044 review 3 finding 4).
///
/// The words are bounded on both sides: unbounded, `vis` is inside `avvisami`, and an `add a reminder at
/// 09:00` would lose its reminder to a list reading it never had.
fn asks_for_the_list(text: &str) -> bool {
    re!(
        r"\b(?:list|show|see|display|get)\b.{0,24}\breminders?\b",
        "i"
    )
    .test(text)
        || re!(
            r"(?<![\p{L}\p{N}_])(?:ci sono|quali|quanti|lista|elenco|hvilke|vis)(?![\p{L}\p{N}_])",
            "i"
        )
        .test(text)
}

/// A message that *names* a reminder, or a timer, or an appointment to put in the calendar, in so
/// many words: the wording arm of [`looks_like_reminder_request`]. Kept apart because naming a
/// reminder wins over any punctuation — "puoi ricordarmi alle 18:00 di pagare la bolletta?" is a
/// request wearing a question mark, and losing it is worse than mis-guessing one (2026-12-25,
/// TC-C044 review F1).
///
/// The guards stand above this and above every other arm, asked once for the whole message by
/// [`a_guard_objects`]; which words the turn uses to name the reminder is a separate question from
/// whether the turn can be a request at all, and an arm that read its own subset of them is how the
/// reviews kept finding one (2026-12-27, TC-C044 review 5's finding 1 and the lead's decision on it).
pub fn names_a_reminder(text: &str) -> bool {
    !a_guard_objects(text) && names_one_in_words(text)
}

/// The four wordings that name a reminder, read on their own and asking no guard: the duration, the
/// explicit ask, the bare noun, and the noun or calendar-add beside a clock time. Only the size term
/// comes with the shape: [`looks_like_reminder_request`]'s other two arms are a note that opens with
/// its hour and a dated note, and both run on whatever length he wrote them, which
/// `tests/agent_text.rs` pins with an 189-unit note and `28 August 2026 — unsubscribe from Google AI
/// Plus`. The reviews found the cap on the second of those (2026-12-26, TC-C044 review 2 N2), and review
/// 7's finding 2 found it eating the asks that open with their own wording: trunk's list is uncapped, and
/// `remind me at 09:00 to call the bank and then at 18:00 to take the pills to the pharmacy` is 87 units of
/// nothing but the request. So the cap is read unless the message asks in its own words or names the entry
/// without a verb. Review 8's finding 1 is why the waiver reads those two readings instead of its own list
/// of eight wordings: the copy was shorter than the arm it waived, and the long asks that ask without
/// *opening* with the wording — `schedule a reminder at 09:00 to call the dentist and then at 18:00 to take
/// the pills`, `one more thing, ricordami …` — fell to the classifier with no guard objecting.
fn names_one_in_words(text: &str) -> bool {
    (fits_the_naming_shape(text) || asks_to_be_reminded(text) || names_one_without_a_verb(text))
        && (looks_like_timer(text)
            || asks_to_be_reminded(text)
            || names_one_without_a_verb(text)
            || speaks_of_one_at_an_hour(text))
}

/// The 80 units the naming shapes and the mid-sentence hour have always read. A size of the shape, not
/// a guard: the two notes that open with what they are about are exempt, and so is a message that asks for
/// the entry in its own words or names it without a verb; the rows that say so are on [`names_one_in_words`].
fn fits_the_naming_shape(text: &str) -> bool {
    utf16_len(text) <= 80
}

/// The wordings that ask to be reminded in their own words, in English, Danish and Italian: the
/// imperative (`remind me`, `ricordami`, `avvisami`, `husk at`, `påmind`) and the forms that name the
/// entry to set (`set a reminder`, `schedule a reminder`, `mandami un promemoria`, `mi ricordi alle`).
/// A request wins over the punctuation and over a second ask in the same turn, which is why this is the
/// wording the change veto steps aside for — `fjern mødet fra kalenderen og husk at ringe bagefter`
/// cancels one entry and asks for the next in the same breath (2026-12-26, TC-C044 review 3 finding 3).
///
/// Not the bare infinitive `ricordare`, which round 3 put in this list: a message that only mentions the
/// verb armed an entry — `ho scritto solo ricordare alle 09:00 sul biglietto` is a note about a post-it,
/// `devo ricordare alle 09:00 quello che hai detto?` asks about his own memory, `mi ha detto di ricordare
/// alle 18:00 la scadenza` reports someone else's instruction (2026-12-26, TC-C044 review 3 finding 1).
/// The word is one of the reminder nouns now, in [`speaks_of_one_at_an_hour`], and the six N1 rows that
/// need it keep their reminders: `potresti ricordare alle 20:00 di spegnere tutto?` is a request as
/// clearly as `ricordami alle 18:00 …` is, and nothing in a message that asks can be a report.
///
/// The same context is what `mi ricorda` needs: it is also the third person of *ricordare*, so
/// `quel quadro mi ricorda la casa della nonna` says what a painting does and asks for nothing. Trunk reads
/// it only beside `alle|di|che devo`, and the list is read at any length since review 8's finding 1, where
/// a bare `mi ricorda` stopped being a wording and became the whole message (2026-12-28, TC-C044 review 9
/// finding 1).
fn asks_to_be_reminded(text: &str) -> bool {
    re!(
        r"(remind me|set a reminder|schedule a reminder|ricordami|ricordarmi|avvisami|mi ricorda (alle|di|che devo)|mi ricordi (alle|di|che devo)|mandami un promemoria|husk(e)? at|(?<![\p{L}\p{N}_])påmind(?![\p{L}\p{N}_]))",
        "i"
    )
    .test(text)
}

/// A reminder named without a verb: `promemoria alle 18:30 per la bolletta`, `ho bisogno di un promemoria
/// per le 08:30`. It asks for a new entry, so it carries the ask's exemption from the report filter —
/// bare `ho` and `hai` are report words, and routing this shape through the filter without the exemption
/// is the trap round 1's list records. It does not carry the exemption from the change veto: `sposta il
/// promemoria alle 10:00` names the one he has (2026-12-26, TC-C044 review 2 N3).
fn names_one_without_a_verb(text: &str) -> bool {
    re!(r"promemoria (per|domani|alle)", "i").test(text)
}

/// A reminder noun, or an explicit put-it-in-the-calendar wording, beside a clock time: a reminder
/// inferred from two words rather than asked for. Naming one this way was never meant to escape the
/// guards a bare clock time has always read, and at this tip it escaped all three — a 158-unit
/// correction, a 143-unit aside, and a 104-unit turn whose second ask was the one trunk routed
/// (2026-12-26, TC-C044 review 2 N2). The guards are asked once, above every arm.
///
/// The noun list is the one [`looks_like_reminder_list`] reads, with the infinitive `ricordare` added
/// when it left the phrase list: "add a reminder at 09:00 to log the weight?" and "crea un reminder alle
/// 07:00?" are not lost for wanting a word the arm never had (2026-12-26, TC-C044 review 2 N1).
fn speaks_of_one_at_an_hour(text: &str) -> bool {
    carries_a_clock_time(text) && (names_an_entry_noun(text) || names_a_calendar_add(text))
}

/// The reminder nouns, alone: what [`speaks_of_one_at_an_hour`] pairs with a clock time and what
/// [`a_turn_that_quotes_a_request`] looks for between a pair of quote marks. One list for both, because a
/// noun the quote guard did not know is an ask it objects to (2026-12-27, TC-C044 review 6 finding 6).
fn names_an_entry_noun(text: &str) -> bool {
    re!(
        r"(?<![\p{L}\p{N}_])(?:promemoria|reminder|påmindelse|ricordare)(?![\p{L}\p{N}_])",
        "i"
    )
    .test(text)
}

/// The guards, asked once for the whole message above every arm: a refusal or negation of the ask, a
/// report of something done, the hour as one that has gone by, an ask that is quoted or reported rather
/// than asked, a question about the entries he has or one that opens with the hour it asks about, a change
/// or cancel of one of them, and a turn that states he will do the reminding. A message that any of them
/// catches is undecided and reaches the classifier; the pattern path arms nothing, whatever wording the
/// arms would have matched (2026-12-27,
/// TC-C044 review 5's finding 1, whose dated note read none of them because an arm could be reached
/// without asking, and finding 4, whose vetoes were read on one of the three clock shapes only).
///
/// Two guards step aside, and both exemptions are the *guard's* to read with the row that forces it
/// written beside it — never as an arm that skips the call:
/// * the report guard for a message that asks in its own words, or names a first-person *need* or *done*
///   ahead of the noun: `I fixed the build; remind me at 21:30 to take the pills` and
///   `ho finito; promemoria per domani alle 17` (`tests/agent_text.rs:192,197`), `ho bisogno di un
///   promemoria per le 08:30` (130-table B40). Round 4 exempted every bare noun, so a short first-person
///   report of the entry he has (`ho ricevuto il promemoria per le 10:00`, `ho già un promemoria alle
///   09:00`) skipped the filter and armed anyway (2026-12-26, TC-C044 review 4 finding 2), and the
///   exemption is his own want only, so a clause that denies it — `non ho bisogno di un promemoria alle
///   09:00` — carries none of it (2026-12-27, TC-C044 review 5 finding 3);
/// * the change guard for the same asks, which is the difference between
///   `fjern mødet fra kalenderen og husk at ringe bagefter` (Table A row 20) and
///   `sposta il promemoria alle 10:00` (Table B row 6), and for a note that opens with the hour it is
///   about without naming an entry he has: `at 16:00 change the battery` (Table A row 21). The same "names
///   no entry he has" is what lets a calendar add through: `put "oil change" in my calendar at 09:00`
///   (2026-12-27, TC-C044 review 7 finding 4).
///
/// Nothing else steps aside. The refusal is read on a quoted turn too, and the past is a fact about the
/// hour rather than about the wording, so `I already set a reminder at 09:00` is refused although `set a
/// reminder` is the ask's own wording. A `?` at the end of a message is not a signal on its own either —
/// that is what a second ask looks like — so the two question guards read *words* instead:
/// [`asks_about_the_entries_he_has`] for the entries he has and [`a_question_that_leads_with_its_hour`] for
/// the hour the note opens with, and [`looks_like_question`] cannot be consulted from [`names_a_reminder`]
/// because it asks that predicate back.
fn a_guard_objects(text: &str) -> bool {
    refuses_the_ask(text)
        || reports_something_done(text)
        || sets_the_entry_in_the_past(text)
        || a_turn_that_quotes_or_reports(text)
        || asks_about_the_entries_he_has(text)
        || a_question_that_leads_with_its_hour(text)
        || changes_one_he_has(text)
        || states_he_will_remind(text)
}

/// Guard: the turn reports something done. A message that asks in its own words is not a report of the
/// ask, which is the exemption written in this function. The greeting he closes the note with is read off
/// before the report: an ask that ends `…, grazie` is the note it was before the thanks-words joined the
/// report list (2026-12-27, TC-C044 review 5 finding 5). And where the message carries a clock the report
/// is read on the clause that carries it, so an aside in another clause cannot cancel the ask —
/// [`a_report_in_the_hour_clause`].
fn reports_something_done(text: &str) -> bool {
    if asks_to_be_reminded(text) || is_an_owned_reminder_ask(text) {
        return false;
    }
    let text = without_a_trailing_politeness(text);
    // Review 7's finding 3: with a clock in the message, only a report in the clause that carries it counts.
    if carries_a_clock_time(text) {
        return a_report_in_the_hour_clause(text);
    }
    looks_like_a_report(text)
}

/// The clauses a message is cut into for the report read: at `[.;,!?]`, and at a colon that is not inside
/// a number (`alle 09:00` is one hour, not two clauses). A comma in front of the additive word — `and`, `e`
/// — does not open a new clause: `promemoria alle 18:30 per la bolletta, and the fix deployed` reports the
/// hour the way a same-sentence aside does, and trunk, which reads its report words over the whole message,
/// refuses it (2026-12-27, TC-C044 review 7 finding 3). Every other comma cuts
/// (2026-12-28, TC-C044 review 8 finding 4).
fn the_clauses(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut clauses = Vec::new();
    let mut start = 0;
    for at in 0..bytes.len() {
        let breaks = match bytes[at] {
            b'.' | b';' | b'!' | b'?' => true,
            b':' => {
                !(at > 0
                    && at + 1 < bytes.len()
                    && bytes[at - 1].is_ascii_digit()
                    && bytes[at + 1].is_ascii_digit())
            }
            b',' => !joins_the_clause(&text[at + 1..]),
            _ => false,
        };
        if breaks {
            clauses.push(&text[start..at]);
            start = at + 1;
        }
    }
    clauses.push(&text[start..]);
    clauses
}

/// A comma's successor is a clause joiner when it is the additive word, whole: `and`, `e`. A contrast —
/// `but`, `ma`, `men` — or a disjunction — `or`, `eller` — opens a thing set beside the hour, not a
/// continuation of what the hour is for, and it stands in its own clause for the report read
/// (2026-12-28, TC-C044 review 8 finding 4).
fn joins_the_clause(after: &str) -> bool {
    re!(r"^\s*(?:and|e)(?![\p{L}\p{N}_])", "i").test(after)
}

/// The report guard read where review 6's finding 4 asked for it to be read: on the clause that carries
/// the clock. An aside in another clause — a name, a hurry, a thing already paid for — is not a report of
/// the hour the note is about, and the ask keeps the entry trunk arms for it (2026-12-27, TC-C044 review
/// 7 finding 3). A message with no clock is answered by [`looks_like_a_report`] on the whole of it.
fn a_report_in_the_hour_clause(text: &str) -> bool {
    the_clauses(text)
        .into_iter()
        .any(|clause| carries_a_clock_time(clause) && looks_like_a_report(clause))
}

/// The message with one closing politeness word and its punctuation taken off the end:
/// `at 09:00 call the bank, thanks` → `at 09:00 call the bank`. Only the end is read, because the word
/// that *governs* the reminder noun is the report the list carries it for — `thanks for the reminder at
/// 09:00` is a note about the entry he has, and `grazie per il promemoria delle 07:00` the same.
fn without_a_trailing_politeness(text: &str) -> &str {
    let Some((at, _, _)) = re!(
        r"(?<![\p{L}\p{N}_])(?:grazie\s+mille|grazie|thanks|thank\s+you|thank|please|per\s+favore|per\s+piacere|ok)(?![\p{L}\p{N}_])[\s.,!?;:]*$",
        "i"
    )
    .find(text) else {
        return text;
    };
    text[..at].trim_end_matches([' ', '\t', ',', '.', ';', ':', '!', '?'])
}

/// Guard: the turn is about the entries he has — it asks for the list, asks which reminder stands at the
/// hour, opens with a question word, or asks for a second opinion instead of an entry.
///
/// A message that asks in its own words is only refused here when it asks *what its entries are*:
/// `when you get a chance, set a reminder at 09:00 for the passport office` opens with an adverbial clause,
/// which [`opens_a_question`] does not read as a question, and the `set` twenty characters later is the
/// ask's own verb — the guard took the entry for a question about the list (2026-12-28, TC-C044 review 8
/// finding 5). The two readings that survive an explicit ask are the ones that ask him what he has.
fn asks_about_the_entries_he_has(text: &str) -> bool {
    if !asks_to_be_reminded(text) {
        return looks_like_reminder_list(text)
            || asks_about_the_reminders(text)
            || opens_a_question(text)
            || re!(r"mi ricordi\s+(cosa|quando|perch|come|se|il motivo)", "i").test(text)
            || re!(r"remind me\s+(what|why|when|whether)\b", "i").test(text);
    }
    re!(r"mi ricordi\s+(cosa|quando|perch|come|se|il motivo)", "i").test(text)
        || re!(r"remind me\s+(what|why|when|whether)\b", "i").test(text)
        || asks_about_the_reminders(text)
}

/// Guard: the turn is about an entry he already has — a move, a change or a cancel. The two exemptions are
/// written in this function: the ask's own wording, and the note that opens with the hour it is about
/// and names no entry of his, which is a task for that hour rather than a move (`at 16:00 change the
/// battery` keeps its reminder, `alle 10:00 sposta il promemoria` does not — 2026-12-26, TC-C044 review
/// 3 finding 2 and review 4 finding 3). A calendar add that names no entry of his steps aside for the same
/// reason: `put "oil change" in my calendar at 09:00` says the entry's subject, not a move he is asking
/// for (2026-12-27, TC-C044 review 7 finding 4).
fn changes_one_he_has(text: &str) -> bool {
    if !names_a_reminder_change(text) || asks_to_be_reminded(text) {
        return false;
    }
    if names_a_calendar_add(text) && !names_an_existing_entry(text) {
        return false;
    }
    !(opens_with_its_hour(text) && !names_an_existing_entry(text))
}

/// A turn that refuses the entry instead of asking for one: a negation anywhere in a clause in front of a
/// word for putting something in (`non aggiungere niente al calendario alle 8:00`, `don't put it in the
/// calendar`, `non mi ricordare alle 09:00`, `ok, do not remind me at 09:00`), a negation in front of
/// nothing at all (`tilføj ikke noget i kalenderen`), or a negation anywhere in a clause in front of a
/// wanting/needing verb that governs the reminder noun (`non voglio un promemoria alle 09:00`, `non mi
/// serve un promemoria alle 09:00`, `ok, non voglio un promemoria alle 09:00`) — the declination that puts
/// the *no* on the entry itself, which the first two clauses missed (2026-12-26, TC-C044 review 4 finding
/// 1), and which read only the message's first word until review 5's finding 2 took the anchor off the
/// third clause; review 6's finding 1 is the same anchor still standing on the first one, the clause that
/// carries the ask's own verbs, so the refusal armed one word later. The exemption is `non …
/// dimenticare`/`don't forget to`: negated forgetting *governing an ask* is the ask, which is why this reads
/// a shape and not a word list. It exempts nothing else — an ask in the message's own words is still a
/// refusal when the message refuses it, `ricordami` inside `non mi ricordare …` is the reading round 3
/// armed (2026-12-26, TC-C044 review 3 finding 5), and a refusal that closes with a dismissal —
/// `do not remind me at 09:00, forget it`, `non mi ricordare alle 09:00, dimentica` — is still the refusal
/// (2026-12-27, TC-C044 review 6 finding 2).
///
/// The gap of each reading is a clause: `,` joins the characters a negation may not cross, because the idiom
/// that *closes* an ask — `don't forget, remind me at 09:00 to send the invoice to the accountant` — pairs a
/// `don't` with the ask's own verb over the comma, and the `forget to` exemption cannot reach it since the
/// comma and the ask stand between `forget` and its `to` (2026-12-28, TC-C044 review 8 finding 3). Every
/// refusal above is a negation and its verb inside one clause, so every one of them keeps its veto.
fn refuses_the_ask(text: &str) -> bool {
    let text = text.trim();
    re!(
        r"(?<![\p{L}\p{N}_])(?:non|don'?t|do not|does not|never|ikke)(?![\p{L}\p{N}_])(?![^.!?\n]{0,4}?(?:forget|dimentic)\w*\s+(?:to|di|a|che|om|at)\b)[^.!?,\n]{0,30}?(?<![\p{L}\p{N}_])(?:aggiung\w*|mett\w*|inser\w*|remind\w*|ricord\w*|avvis\w*|add\w*|put\w*|place\w*|husk\w*|påmind\w*|tilføj|føj)(?![\p{L}\p{N}_])",
        "i"
    )
    .test(text)
        || re!(
            r"(?<![\p{L}\p{N}_])(?:non|not|no|never|don'?t|ikke)(?![\p{L}\p{N}_])[^.!?,]{0,24}(?<![\p{L}\p{N}_])(?:niente|nulla|nothing|anything|noget)(?![\p{L}\p{N}_])",
            "i"
        )
        .test(text)
        // Review 5's finding 2: the refusal is not only the first word of a turn — "ok, non voglio un
        // promemoria alle 09:00" refuses it in its second clause. Bounded to one clause the way the
        // clause above already is: a full stop ends the veto's reach, so "l'ho eliminato, non voglio
        // più notifiche. Promemoria alle 09:00 per la bolletta." still arms. Finding 3 of the same
        // review put `bisogno` beside the wanting verbs, which is the negation of the wording the
        // exemption in `is_an_owned_reminder_ask` exists for.
        || re!(
            r"(?<![\p{L}\p{N}_])(?:non|no|don'?t|do not|does not|never|ikke)(?![\p{L}\p{N}_])(?![^.!?\n]{0,4}?(?:forget|dimentic)\w*\s+(?:to|di|a|che|om|at)\b)[^.!?,\n]{0,20}?(?<![\p{L}\p{N}_])(?:vogli\w*|bisogno|serve|servono|need|want|har|have|behov)(?![\p{L}\p{N}_])[^.!?\n]{0,30}?(?<![\p{L}\p{N}_])(?:promemoria|reminder|påmindelse|påmindelser)(?![\p{L}\p{N}_])",
            "i"
        )
        .test(text)
}

/// An explicit put-it-in-the-calendar wording, in Italian, English or Danish: "aggiungi in
/// calendario", "add dentist to my calendar", "sæt tandlæge i kalenderen". The calendar word alone is
/// not one — "cosa ho in calendario domani?" asks about the calendar he already has.
pub fn names_a_calendar_add(text: &str) -> bool {
    re!(
        r"(?<![\p{L}\p{N}_])(?:aggiungi|aggiunga|aggiungete|aggiungere|metti|metta|mettete|mettere|inserisci|inserisca|inserite|inserire)(?![\p{L}\p{N}_])[^.!?\n]{0,24}\b(?:in|al|nel|sul)\b\s+calendario\b",
        "i"
    )
    .test(text)
        || re!(
            r"(?<![\p{L}\p{N}_])(?:add|put|place|insert)(?![\p{L}\p{N}_])[^.!?\n]{0,30}\b(?:to|in|into|on)\b\s+(?:the\s+|my\s+|our\s+)?calendar\b",
            "i"
        )
        .test(text)
        || re!(
            r"(?<![\p{L}\p{N}_])(?:føj|tilføj|sæt|læg|indskriv)(?![\p{L}\p{N}_])[^.!?\n]{0,30}\b(?:i|til|på)\b\s+(?:min\s+|mit\s+)?kalenderen\b",
            "i"
        )
        .test(text)
}

/// A past around a clock time: the message says when something happened ("he shared it at 13:51"),
/// not when to act on it. The four verbs at the end join the list for the sentences the review's Table B
/// rows 11, 29 and 30 arm: *arrived*, *left*, *shipped* and *failed* are the words an owner uses about a
/// thing that already went out, and none of them was in a list written from the Node file (2026-12-26,
/// TC-C044 review 3 §4).
///
/// The four stems at the end are the same lesson read as morphology instead of as a word list: Italian
/// puts the past in a participle the list never carried, so `mi ha ricordato alle 09:00 di pagare la
/// bolletta`, `ho impostato il promemoria alle 09:00` and `l'ho spostato alle 09:00` armed the entry they
/// report (2026-12-27, TC-C044 review 5 finding 4). `ricordat[oa]` cannot reach the imperative
/// `ricordati`, which is an ask.
///
/// The morphology is grown the same way rather than the sentence read: the eight English verbs are the
/// simple past of the things an owner *does* with an hour, and the second reading below is the Italian and
/// Danish perfect — an auxiliary followed by a participle — which is what `ha spedito il pacco alle 09:00`
/// is and what five verb stems could never cover (2026-12-27, TC-C044 review 6 finding 4). Danish strong
/// participles (`købt|solgt|givet|skrevet`) end in none of those suffixes and stay outside it, as the
/// reviewer notes. A present tense stays outside it on purpose: `the shop closes at 09:00` and `il corriere
/// passa alle 11:00` (130-table B28) are a fact about the day and arm, which is the class §4 of the report
/// lists as residual.
fn looks_like_a_report(text: &str) -> bool {
    re!(
        r"(?<![\p{L}\p{N}_])(?:applied|fixed|did|done|was|were|happened|finished|started|restarted|restarts|deployed|added|returned|received|since|ho|abbiamo|hai|è stato|sono stat[oi]|fatto|risolto|sistemato|applicato|finito|shared|posted|published|sent|said|wrote|asked|told|grazie|thanks|thank|ha (?:condivis|pubblicat|dett|scritt|mess|inviat)[oaie]|condivis[oa]|pubblicat[oa]|inviat[oa]|dett[oa]|scritt[oa]|chiest[oa]|var|blev|havde|sendte|skrev|spurgte|arrived|left|shipped|failed|ricordat[oa]|impostat[oa]|spostat[oa]|fissat[oa]|called|rang|texted|emailed|mailed|paid|gave|took)(?![\p{L}\p{N}_])",
        "i"
    )
    .test(text)
        || re!(
            r"(?<![\p{L}\p{N}_])(?:ho|hai|ha|abbiamo|hanno|har|havde)\s+\w{3,14}(?:uto|ito|ato|so|to|ta|te)(?![\p{L}\p{N}_])",
            "i"
        )
            .test(text)
}

/// A turn whose ask is not this one's: it stands inside a pair of quotes, or behind a verb of saying with
/// its colon, or behind one without it. `she said "remind me at 09:00 to stretch"`, `the note says: remind
/// me at 09:00 to stretch` and `she said remind me at 09:00 to stretch` forward someone else's instruction,
/// which is the second of the Lead's guards and the one no round had written (2026-12-27, TC-C044 review 5
/// finding 4).
///
/// Only the double quote is a quote mark here: the owner writes `l'idraulico` and `dell'auto` with an
/// apostrophe in every second message, and `tests/agent_text.rs` pins two of them.
///
/// The verb list is stemmed, and the colon is read on either side of it, because the Danish past was written
/// from the English present: `han skrev: husk at ringe tandlægen kl 09:00` carried its colon and no verb the
/// guard knew, and `she said remind me at 09:00 to stretch` carried the ask's own wording with no colon at
/// all, which is the third reading below — a reporting verb within ten characters of an ask the message is
/// not making (2026-12-27, TC-C044 review 6 finding 7). A named speaker in front of a bare colon is
/// deliberately not the signal: `luca: remind me at 09:00 to stretch` is the ask's own shape.
///
/// Both readings stop at a comma and at a colon, and neither reads a telling whose listener is the owner:
/// `as said, remind me at 09:00 to stretch` and `you already told me: remind me at 09:00 to stretch` are the
/// owner restating his own ask, which no one else reported (2026-12-27, TC-C044 review 7 finding 5). The
/// colon list gains `wrote`, which the `writ` stem cannot reach: the vowel of the past is not in it.
///
/// Round 8 exempted the listener and the comma and read no speaker, so `I wrote: add a reminder at 09:00
/// for the stand-up` was still swallowed as reported speech while trunk armed it: the owner keeps his ask
/// list in a note and reads back one line of it, naming himself as the one who wrote it. A first-person
/// telling therefore stands the two reporting readings down, and only the quoted-ask reading is left to
/// object — `luca wrote:` and `the note says:` keep their refusals because their teller is a third party
/// (2026-12-28, TC-C044 review 8 finding 2).
///
/// The quoted-ask reading needs the message to be reporting: either a saying verb outside the marks —
/// `she said "remind me at 09:00 to stretch"` quotes an ask and the telling stands outside it — or no ask
/// wording of its own out there, because then the marks carry the whole of it:
/// `la canzone "Ricordarmi di te" chiude il disco di un gruppo danese` (2026-12-28, TC-C044 review 9
/// finding 2). A title quoted *inside* a message that asks keeps its arm, since neither reading fires:
/// `ricordami alle 09:00 di leggere "Ricordami" di Camilleri` quotes the title of what to read, which is the
/// thing the entry is about and not someone's instruction (2026-12-28, TC-C044 review 8 finding 5). The test
/// is read here and not inside [`a_turn_that_quotes_a_request`], whose own test pins it as the reading of the
/// marks alone — true for `she said "remind me at 09:00 to stretch"`, which this guard must still refuse.
/// The second half costs a real ask with no teller of its own: `add "remind me at 09:00 to stretch" to my
/// reminders` and `salvami "promemoria alle 09:00 chiamare il dentista" come nota` carry their only ask
/// wording between the marks, so they are refused here and the request goes to the planner, and their rows
/// under the known-differences heading say so (2026-12-28, TC-C044 review 9B §3).
fn a_turn_that_quotes_or_reports(text: &str) -> bool {
    // the owner quoting his own note is the note, not a report of someone's
    if re!(r"(?<![\p{L}\p{N}_])(?:i|io|noi|we|jeg|vi)(?:\s+\w+){0,2}\s+(?:said|says|say|told|wrote|writ[\p{L}\p{N}_]*|scriv[\p{L}\p{N}_]*|dic[\p{L}\p{N}_]*|har\s+skrevet|ha\s+scritto|ho\s+scritto|ho\s+detto)(?![\p{L}\p{N}_])", "i").test(text) {
        return a_turn_that_quotes_a_request(text);
    }
    (a_turn_that_quotes_a_request(text)
        && (a_saying_verb_outside_the_marks(text) || !asks_outside_the_marks(text)))
        || re!(
            r"(?<![\p{L}\p{N}_])(?:dice[\p{L}\p{N}_]*|dicono|disse|dett[\p{L}\p{N}_]*|(?:ha|aveva)\s+(?:detto|scritto)|said|says|told|wrote|writ[\p{L}\p{N}_]*|skrev|skriv[\p{L}\p{N}_]*|scriv[\p{L}\p{N}_]*)(?![\p{L}\p{N}_])(?!\s+me\b)[^.!?\n,]{0,8}:",
            "i"
        )
        .test(text)
        || re!(
            r"(?<![\p{L}\p{N}_])(?:said|says|told|wrote|skrev|scriv[\p{L}\p{N}_]*|dice|disse|(?:ha|aveva)\s+(?:detto|scritto))(?!\s+me\b)[^.!?\n,:]{0,10}?(?:remind me|ricordami|husk at|påmind|promemoria)(?![\p{L}\p{N}_])",
            "i"
        )
        .test(text)
}

/// The quoted-ask reading on its own: a pair of quote marks objects only when the *request* is what stands
/// between them — the ask's own wording ([`asks_to_be_reminded`]) or one of the reminder nouns of
/// [`names_an_entry_noun`]. Quotation marks anywhere else carry the thing the entry is about, not
/// someone else's instruction: `remind me to buy "Dune" at 18:00`, `promemoria alle 09:00 per
/// "la bolletta"` and `ricordami alle 09:00 di rispondere a "Gaia"` are the owner's own asks, armed on
/// trunk, and a guard that read the pair wherever it stood took the entry from them
/// (2026-12-27, TC-C044 review 6 finding 6). The quoted refusals stay: `remind me` is inside the marks in
/// `she said "remind me at 09:00 to stretch"` and `ricordami` in the structural test's
/// `, e la nota dice: "ricordami"`, and the guard pairs this reading with
/// [`a_saying_verb_outside_the_marks`] or [`asks_outside_the_marks`].
fn a_turn_that_quotes_a_request(text: &str) -> bool {
    let Some(caps) = re!(r#"["“”«»]([^"“”«»\n]{1,160})["“”«»]"#).exec(text)
    else {
        return false;
    };
    let quoted = crate::jsre::group(&caps, 1);
    asks_to_be_reminded(quoted) || names_an_entry_noun(quoted)
}

/// The message with every quoted run blanked to a space, on the same pair of marks
/// [`a_turn_that_quotes_a_request`] reads, so the two readings of what stands *outside* them cannot
/// disagree about what stands outside them.
fn the_text_without_the_marks(text: &str) -> String {
    re!(r#"["“”«»][^"“”«»\n]{1,160}["“”«»]"#).replace_all(text, " ")
}

/// The telling of a quoted ask, read with every quoted run taken out of the message: the reporting verbs of
/// this guard's colon list, asked of what is left. A title between the marks leaves no teller standing
/// outside it — `ricordami alle 09:00 di leggere "Ricordami" di Camilleri` names the book to read, not
/// someone's instruction — and a turn that says who told him does: `she said "remind me at 09:00 to
/// stretch"` (2026-12-28, TC-C044 review 8 finding 5).
fn a_saying_verb_outside_the_marks(text: &str) -> bool {
    re!(
        r"(?<![\p{L}\p{N}_])(?:dice[\p{L}\p{N}_]*|dicono|disse|dett[\p{L}\p{N}_]*|(?:ha|aveva)\s+(?:detto|scritto)|said|says|told|wrote|writ[\p{L}\p{N}_]*|skrev|skriv[\p{L}\p{N}_]*|scriv[\p{L}\p{N}_]*)(?![\p{L}\p{N}_])",
        "i"
    )
    .test(&the_text_without_the_marks(text))
}

/// Whether the message asks in its own words once its quoted runs are taken out. The teller is not the only
/// signal that a quoted ask wording is someone else's: `la canzone "Ricordarmi di te" chiude il disco di un
/// gruppo danese` names a track and says who sings it, carries no reporting verb, and has no ask of its own
/// outside the marks either — its only ask wording is the title (2026-12-28, TC-C044 review 9 finding 2).
/// A message that does ask outside them is the owner's own: `remind me at 18:00 to read "The Reminder" by
/// Leigh` keeps its arm.
fn asks_outside_the_marks(text: &str) -> bool {
    asks_to_be_reminded(&the_text_without_the_marks(text))
}

/// The hour the message names has gone by: a past marker in the clause that carries the clock time —
/// `I already set a reminder at 09:00`, `ho già un promemoria alle 09:00`, `yesterday at 09:00`,
/// `the build failed at 04:00 last night` (2026-12-27, TC-C044 review 5 finding 4, whose row 9 the report
/// guard could not reach because `set a reminder` is the ask's own wording and the ask exempts the report).
///
/// The marker is read inside the hour's own clause: the gap stops at a comma and a colon, because
/// `you already told me: remind me at 09:00 to stretch` puts the hour in the clause that follows the telling
/// (2026-12-27, TC-C044 review 7 finding 5).
///
/// A wording test only. Whether a bare `alle 09:00` is behind the wall clock is not this predicate's and
/// not the pattern path's: `parse_at_time` (`lucina-store/src/parser.rs:122-126`) moves a due time that
/// has passed on by a day, which is where the Lead's "the time is not in the past" is enforced.
fn sets_the_entry_in_the_past(text: &str) -> bool {
    re!(
        r"(?<![\p{L}\p{N}_])(?:gia|già|already|ieri|l'altro giorno|yesterday|last\s+(?:night|morning|evening|week|month|monday|tuesday|wednesday|thursday|friday|saturday|sunday)|(?:settimana|settimane|giorno|giorni|mese|mesi|ora|ore|week|weeks|day|days|hour|hours)\s+(?:scors[oa]|fa|ago)|passat[oa])(?![\p{L}\p{N}_])[^.!?\n,:]{0,24}?\b(?:alle|at)\s+\d{1,2}[:.]\d{2}\b",
        "i"
    )
    .test(text)
        || re!(
            r"\b(?:alle|at)\s+\d{1,2}[:.]\d{2}\b[^.!?\n,:]{0,24}?(?<![\p{L}\p{N}_])(?:gia|già|already|ieri|l'altro giorno|yesterday|last\s+(?:night|morning|evening|week|month|monday|tuesday|wednesday|thursday|friday|saturday|sunday)|(?:settimana|settimane|giorno|giorni|mese|mesi|ora|ore|week|weeks|day|days|hour|hours)\s+(?:scors[oa]|fa|ago)|passat[oa])(?![\p{L}\p{N}_])",
            "i"
        )
        .test(text)
}

/// A text that asks something rather than asking for something done, in either of two shapes, each
/// of which needs the other half of a question:
/// - a `?` on a text that names no reminder (a named reminder is a request, [`names_a_reminder`]);
/// - a question word opening a real question, i.e. followed within a clause by a copula, an auxiliary or
///   the verb the question is about — "when does the hub list it", "quando passa il corriere alle 11:00",
///   "who set the alarm at 05:30", not "when you get a chance, call the plumber". A leading wh-word alone
///   opens a conditional or adverbial clause in English and Italian.
///
/// Bare auxiliaries are deliberately not question words — "kan du minde mig om det" and "puoi
/// dirmi …" are requests, and Italian asks with intonation only, so it needs the `?`
/// (`jev_yesno.rs:110`).
pub fn looks_like_question(text: &str) -> bool {
    if names_a_reminder(text) {
        return false;
    }
    text.contains('?') || opens_a_question(text)
}

/// The second shape on its own, reading no other predicate: [`names_a_reminder`]'s arms consult it as
/// a guard and cannot ask [`looks_like_question`], which asks them back.
fn opens_a_question(text: &str) -> bool {
    re!(
        r"^(?:who|what|whats|when|where|why|how|whether|which|chi|cosa|che|quale|quali|quanto|quanta|quando|perche'|perché|come|hvem|hvad|hva|hvornår|hvoår|hvorfor|hvordan|hvor)(?![\p{L}\p{N}_]).{0,20}?(?<![\p{L}\p{N}_])(?:is|are|was|were|does|did|do|can|could|hai|har|er|blev|è|sono|può|passa|succede|set)(?![\p{L}\p{N}_])",
        "is"
    )
    .test(text.trim())
}

/// The pattern path's answer, given once: *no guard objects*, and *at least one arm matches*. A message
/// either of the two declines is not a reminder request and falls through to the classifier.
///
/// The lead asked for a single "begins with an explicit ask carrying a time" matcher with every other arm
/// deleted, and review 5 showed that the two orders contradict: 14 of review 3's 23 must-arm Table A rows
/// arm only through a shape the deletion removes, and the parity corpus — trunk's oracle, which this branch
/// does not edit — pins rows on the same shapes. The arms therefore stay and the *guards* moved out of them,
/// which is what an arm reading its own subset kept costing: review 5's finding 1 was a dated note that read
/// no guard at all. Every arm is now reached through [`reminder_pattern_arms`], behind one asking of
/// [`a_guard_objects`], so forgetting a guard is not a shape an arm can have. `TC-C044-FIX6-REPORT.md`
/// lists the exemptions, each with the pinned row that needs it.
pub fn looks_like_reminder_request(text: &str) -> bool {
    // Events go in the calendar ("Mentor session 6 november at 12:30").
    if crate::calendar::looks_like_event(text) || crate::calendar::looks_like_dated_time(text) {
        return false;
    }
    reminder_pattern_arms(text)
}

/// The one yes the pattern path gives: the guards, asked once for the whole message, and then the arms —
/// the named reminder trunk routes, the bare-hour note to self, and the dated note. An arm calls no guard:
/// the size term each shape carries is on the shape, and it is the only thing the arms read for themselves.
fn reminder_pattern_arms(text: &str) -> bool {
    !a_guard_objects(text) && an_arm_matches(text)
}

/// The shapes that arm, none of which reads a guard. The last two are kept because committed fixtures pin a
/// corpus row on each — see the doc of [`looks_like_reminder_request`].
fn an_arm_matches(text: &str) -> bool {
    names_one_in_words(text) || note_at_its_hour(text) || dated_note_to_self(text)
}

/// A message carrying a bare `alle/at HH:MM`. Both halves are one shape read by one set of terms, so a term
/// cannot be added to the mid-sentence half and missed by the time-first half the way review 5's finding 4
/// found: the guards are above this ([`reminder_pattern_arms`]) and read the whole message whichever half
/// answers, and what is left here is the hour's position, the size the mid-sentence hour has always read,
/// and the `?` only the mid-sentence half may see.
///
/// The two halves differ because they say different things. A note that opens with its hour is the oldest
/// shape here and runs on whatever length he wrote it (`tests/agent_text.rs` pins one of 189 units), and a
/// `?` on it is the shape of the thing to do — `alle 09:00 chiamare il dentista?` is Table A row 17. A bare
/// hour *inside* a sentence is the clock time the trunk routes, and there a `?` is what a question about the
/// past looks like (`is that the post you shared on iOS at 13:51 today?`) and the size is the one every other
/// naming shape reads (2026-12-26, TC-C044 review 3 finding 2, review 4 finding 3).
fn note_at_its_hour(text: &str) -> bool {
    if !carries_a_clock_time(text) {
        return false;
    }
    if opens_with_its_hour(text) {
        return !a_self_question_at_the_hour(text);
    }
    fits_the_naming_shape(text) && !text.contains('?')
}

/// `alle/at HH:MM` anywhere in the message.
fn carries_a_clock_time(text: &str) -> bool {
    re!(r"\b(?:alle|at)\s+\d{1,2}[:.]\d{2}\b", "i").test(text)
}

/// … and the message opening with it, which is the note that *is* the hour rather than mentioning it.
fn opens_with_its_hour(text: &str) -> bool {
    re!(r"^(?:alle|at)\s+\d{1,2}[:.]\d{2}\b", "i").test(text.trim())
}

/// A note whose subject is a dated day, the shape trunk keeps as a reminder to self: `2026-08-28 — call
/// mum`, `28 August 2026 — unsubscribe from Google AI Plus`. Pinned by `tests/agent_text.rs` and by parity
/// corpus rows 26 and 27, so it stays whatever the lead's single matcher would do with it. Shape only: the
/// refusal, the report, the change and the question are read above it, which is what review 5's finding 1 —
/// `2027-01-04 — cancella il promemoria della banca` arming the entry it asks to delete — was about.
fn dated_note_to_self(text: &str) -> bool {
    re!(
        r"^(?:\d{4}-\d{2}-\d{2}|\d{1,2}\s+[A-Za-z]+\s+\d{4})\s*[—–-]\s*.+",
        "i"
    )
    .test(text.trim())
}

/// The bare-noun wordings that are an ask, not a report: a first-person *need* or *done* ahead of the
/// reminder noun. `ho bisogno di un promemoria per le 08:30` and `ho finito; promemoria per domani alle 17`
/// ask for the entry and keep their exemption from the report filter; `ho ricevuto …`, `ho già …` and
/// `ho spostato …` report the one he has and are left to it (2026-12-26, TC-C044 review 4 finding 2). Only
/// the trunk-pinned wordings — round 4 exempted every `names_one_without_a_verb` hit, which armed a short
/// first-person report as well as the ask. Denied in the clause it stands in it is no ask either, which is
/// what review 5's finding 3 was about (2026-12-27). And the entry has to be named, which is what review 7's
/// finding 1 was about: `abbiamo finito alle 09:00` is a report of a finished thing, and an exemption that
/// asked for nothing but the *ho* took the guard off and let the bare-hour arm schedule it.
fn is_an_owned_reminder_ask(text: &str) -> bool {
    let Some((at, _, _)) = re!(
        r"(?<![\p{L}\p{N}_])(?:ho|abbiamo)\s+(?:finito|bisogno)(?![\p{L}\p{N}_])",
        "i"
    )
    .find(text) else {
        return false;
    };
    // Review 5's finding 3: the exemption is for *his own* want, and a clause that denies it is not one.
    // `non ho bisogno di un promemoria alle 09:00` loses the exemption, so the `ho` beneath it reports and
    // the entry is refused; `ho finito; promemoria per domani alle 17` and
    // `ho bisogno di un promemoria per le 08:30` keep theirs.
    if a_denial_in_the_clause(&text[..at]) {
        return false;
    }
    names_an_entry_noun(text) || speaks_of_one_at_an_hour(text)
}

/// A negation standing in the clause that ends where `clause` does: the text is cut at the last full
/// stop, question mark, exclamation or newline before it, because a denial in an earlier sentence is not
/// a denial of this one.
fn a_denial_in_the_clause(clause: &str) -> bool {
    let from = clause.rfind(['.', '!', '?', '\n']).map_or(0, |i| i + 1);
    re!(
        r"(?<![\p{L}\p{N}_])(?:non|no|don'?t|do not|does not|never|ikke)(?![\p{L}\p{N}_])",
        "i"
    )
    .test(&clause[from..])
}

/// A reminder, appointment or meeting the message says it already *has* — the object of a move or cancel,
/// as opposed to the task at an hour. `at 16:00 change the battery` names a battery and is not about an
/// entry; `alle 10:00 sposta il promemoria` names the entry and is (2026-12-26, TC-C044 review 4 finding 3).
fn names_an_existing_entry(text: &str) -> bool {
    re!(
        r"(?<![\p{L}\p{N}_])(?:promemoria|promemori|reminder|reminders|påmindels(?:erne|en|er|e)?|appuntamento|appuntamenti|appointment|appointments|mødet|møder|møde|aftaler|aftale)(?![\p{L}\p{N}_])",
        "i"
    )
    .test(text)
}

/// A question that asks which reminder he has — a what/which/when/do-I-have opener governing a reminder
/// noun — rather than a request wearing a `?`. It catches `what's the reminder at 09:00` and, since review
/// 5's finding 6, the standard elision `qual è il promemoria alle 09:00`; the list reading already catches
/// `quali promemoria ho alle 9:00`.
///
/// The opener begins the message or a clause of it — after `, `, `; `, ` — ` and the `e|ed|ma|but` that
/// joins them — because a note that opens with its hour or carries a date cannot begin with a question
/// word and still be the question it is: `at 09:00 call the bank, cosa c'è tra i promemoria?` and
/// `2026-08-28 — call mum, cosa c'è tra i promemoria?` are the shapes review 5's finding 6 named, and the
/// clause the ask sits in is the clause the veto reads. A bare `e cosa c è in lista` is not a clause
/// boundary, which is what Table A row 9 keeps (2026-12-26, TC-C044 review 4 findings 2 and 4).
fn asks_about_the_reminders(text: &str) -> bool {
    re!(
        r"(?:^|[,;]\s+(?:e|ed|ma|but)?\s*|\s[—–]\s+(?:e|ed|ma|but)?\s*)(?:what(?:'s| is)?|which|when|how many|do i have|have i(?: got)?|chi|quale|quali|qual|quanti|cosa|quando)(?![\p{L}\p{N}_])[^.!?\n]{0,24}?(?<![\p{L}\p{N}_])(?:reminders|reminder|promemoria|promemori|påmindels(?:erne|en|er|e)?)(?![\p{L}\p{N}_])",
        "i"
    )
    .test(text.trim())
}

/// A note that opens with its hour but asks what to do then, who does the thing, or whether the appointment
/// is his — `alle 09:00 cosa faccio?`, `at 09:00 do I have the dentist?`,
/// `alle 09:00 chi apre il negozio?` — rather than stating the thing to do. The Table A row 18
/// `alle 09:00 chiamare il dentista?` names no such question and keeps its reminder (2026-12-26, TC-C044
/// review 4 finding 3), and the words review 5's finding 6 named are read here rather than by
/// [`opens_a_question`], which is anchored to the message start and so can never see a note that opens with
/// its hour.
fn a_self_question_at_the_hour(text: &str) -> bool {
    re!(
        r"(?<![\p{L}\p{N}_])(?:cosa|what|quando|when|chi|who|hvem|hvilken|do i|did i)(?![\p{L}\p{N}_])[^.!?\n]{0,12}?(?<![\p{L}\p{N}_])(?:faccio|fai|fa|devo|debbo|do|succede|ha|have|har|aveva|è|er|skal|open\w*|apre|aprono|chiude|chiudono|closes)(?![\p{L}\p{N}_])",
        "i"
    )
    .test(text)
}

/// Guard: a question that opens with the hour it asks about. The hour-first note is the shape the arms read
/// without a `?` test, so a question in that seat reached the entry: `at 09:00 what time is it?`,
/// `at 09:00 who is coming?`, `at 09:00 does the bank open?` and `alle 09:00 chi viene?` each asked the
/// clock, a person, a shop or a person and armed a reminder whose text was the question (2026-12-27, TC-C044
/// review 6 finding 3 — the same wording with the hour *inside* the sentence was refused, which is the
/// word-order asymmetry review 5's finding 4 was about and the reason this is a guard and not a third veto
/// on the arm).
///
/// The test is a word test, and its own absence is the exemption the pinned rows need: a note that opens with
/// its hour, closes in `?` and carries no question word is the thing to do, so
/// `alle 09:00 chiamare il dentista?` (Table A row 17) and `at 12:30 on 6 november?` keep arming, and
/// `at 09:00 call the bank` is untouched for wanting the `?`. The word list is the reviewer's, and it is
/// wider than [`a_self_question_at_the_hour`]'s in the words and narrower in the shape: that predicate is a
/// question *about his own* doing and needs a verb beside the word, which is the reading
/// `at 09:00 do I have the dentist?` and `alle 09:00 cosa faccio?` are pinned on, so it stays on the arm.
fn a_question_that_leads_with_its_hour(text: &str) -> bool {
    let text = text.trim();
    opens_with_its_hour(text)
        && text.ends_with('?')
        && re!(
            r"(?<![\p{L}\p{N}_])(?:who|what|when|where|why|how|which|does|did|chi|cosa|che|quale|quando|come|hvem|hvad|hvornår|vil|kan)(?![\p{L}\p{N}_])",
            "i"
        )
        .test(text)
}

/// The assistant reminding the owner is a statement about a future action, not the owner asking to be
/// reminded: `I'll remind you at 09:00` names no entry to set (2026-12-26, TC-C044 review 4 finding 4).
///
/// The same statement in Italian and Danish was written from the English forms and so armed in the other two
/// languages of this rule: `ti ricorderò alle 09:00 di pagare la bolletta` and `jeg minder dig om det at
/// 09:00` (2026-12-27, TC-C044 review 6 finding 5). Only the future stems join — `ricorda|ricordo` would
/// reach `mi ricordi alle 09:00 di firmare il foglio`, which is the ask 130-table row 42 and
/// [`asks_to_be_reminded`] both keep armed — and the Italian stem carries the file's own Unicode tail because
/// `\w` here is ASCII and `ricorderò` ends in an accented letter.
///
/// The person is read, not the stem: `ricorder…` with any suffix and an optional `ti` took `mi ricorderai
/// alle 09:00 di firmare il foglio` — *you* will remind *me*, which is the ask — as a statement, and
/// `will\s+remind` matched whoever will do it, so `you will remind me at 09:00 to take the pills, right?`
/// went the same way. Only the endings that cannot be the second person join, and the English half needs
/// its `you` (2026-12-27, TC-C044 review 7 finding 6).
fn states_he_will_remind(text: &str) -> bool {
    re!(
        r"(?<![\p{L}\p{N}_])(?:reminds?\s+you|reminding\s+you|will\s+remind\s+you|'?ll\s+remind\s+you|ricorder(?:ò|à|anno|emo)|(?:minder|mindede|skal\s+minde|påminder)\s+dig)(?![\p{L}\p{N}_])",
        "i"
    )
    .test(text)
}

pub fn looks_like_personal_state_query(text: &str) -> bool {
    let text = text.to_lowercase();
    re!(r"(pesavo|peso|pesata|weight|bilancia|misurazion|quanti kg|quanti chili)", "i").test(&text)
        && re!(r"(quanto|qual|what|how much|come era|l'?ultima volta|prima|attuale|ricordi|remember|mi sono pesat)", "i").test(&text)
}

pub fn looks_like_complex(text: &str, s: &Settings) -> bool {
    if !s.fast_chat || utf16_len(text) > s.fast_chat_max_chars {
        return true;
    }
    if looks_like_conversational_advice(text)
        || looks_like_education_or_study(text)
        || looks_like_vulnerable_support(text)
    {
        return false;
    }
    looks_like_actionable(text)
        || looks_like_site_browse_or_opinion(text)
        || looks_like_spreadsheet_write(text)
        || looks_like_image_spreadsheet_log(text)
        || looks_like_graph(text)
        || looks_like_code_project(text)
        || looks_like_social_post(text)
        || looks_like_model_status(text)
        || looks_like_revive_qwen(text)
        || looks_like_oracle_monitor(text)
        || looks_like_reminder_list(text)
        || looks_like_reminder_request(text)
        || looks_like_manual_social_draft(text)
        || re!(r"(generate|create|draw|render|comfyui|immagine|foto|photo|picture|image)", "i").test(text)
        || re!(r"(graph|chart|plot|grafico|visualiz)", "i").test(text)
        || re!(r"(cursor|codex|commit|deploy|refactor|codebase|repository|\brepo\b|implementa|fix bug)", "i").test(text)
        || re!(r"(discord|canale discord|ruolo|role|server admin)", "i").test(text)
        || re!(r"(sheet|spreadsheet|excel|xlsx|drive|foglio)", "i").test(text)
}

fn looks_like_weight_log(text: &str) -> bool {
    re!(r"(weight|peso|bilancia|scale|kg|chil[oi]|kilo)", "i").test(&text.to_lowercase())
}

pub fn default_spreadsheet_name(text: &str) -> &'static str {
    if looks_like_weight_log(text) {
        "weight_tracking_strong_2026-05-15.xlsx"
    } else {
        "patrimony.xlsx"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminders_and_lists() {
        assert!(looks_like_reminder_request(
            "ricordami alle 18:30 di chiamare la mamma"
        ));
        assert!(looks_like_reminder_request("Timer 20 minutes"));
        assert!(looks_like_reminder_request(
            "Remind me in 2 hours to stretch"
        ));
        assert!(!looks_like_reminder_request("quali promemoria ho oggi?"));
        assert!(looks_like_reminder_list("quali promemoria ho oggi?"));
        assert!(looks_like_reminder_list("list my reminders"));
        assert!(!looks_like_reminder_list("orari dei treni per Aarhus"));
        assert!(!looks_like_reminder_request(
            "mi ricordi cosa avevamo deciso?"
        ));
        assert_eq!(reminder_list_scope("promemoria per oggi"), "today");
    }

    #[test]
    fn a_clock_time_inside_a_question_is_not_a_reminder_request() {
        // 2026-12-25: this consult message became "I will schedule that reminder now." → "When is
        // that?". The time is when the post landed, not a time to act on.
        assert!(!looks_like_reminder_request(
            "is that the post you shared on iOS at 13:51 today?"
        ));
        // The reporting verb alone is enough: a question mark is not required.
        assert!(!looks_like_reminder_request(
            "the model card he shared on iOS at 13:51 today"
        ));
        // A question word opening a real question, with no report word to help: this is the case the
        // new gate is for. `did` was already in the old report list, so the next line pins the shape
        // but proves nothing about the gate (TC-C044 review F10).
        assert!(!looks_like_reminder_request(
            "when does the hub list it at 13:51"
        ));
        assert!(!looks_like_reminder_request(
            "when did the hub list it at 13:51"
        ));
        // A long report was already out (the ≤80 rule).
        assert!(!looks_like_reminder_request(&format!(
            "{} the numbers were checked against the release and posted on iOS at 13:51 today",
            "x".repeat(60)
        )));
        // The explicit forms keep their route.
        assert!(looks_like_reminder_request("alle 08:00"));
        assert!(looks_like_reminder_request("at 08:00 the pills"));
        assert!(looks_like_reminder_request(
            "remind me at 08:00 to call the dentist"
        ));
        assert!(looks_like_reminder_request("call the dentist at 09:00"));
        assert!(looks_like_reminder_request(
            "can you tell me about it at 09:00 to sign the paper"
        ));
        assert!(looks_like_question("is the licence MIT-NC?"));
        assert!(looks_like_question("when does it close"));
        assert!(!looks_like_question("post the news at 18:00"));
        assert!(!looks_like_question("kan du minde mig om det"));
    }

    /// The messages TC-C044 review F1 lists as lost by the 2026-12-25 gate, all reminders again:
    /// naming a reminder outranks the punctuation, a clause opener is not a question, and the
    /// Italian *has* is not a report verb.
    #[test]
    fn a_reminder_that_names_itself_outranks_the_question_gate() {
        for t in [
            "puoi ricordarmi alle 18:00 di pagare la bolletta?",
            "when you get a chance, call the plumber at 09:00",
            "when the shop opens at 09:00, buy the stamps",
            "come da accordi, pagare le bollette alle 18:00",
            "quanto prima, comprare il pane alle 10:00",
            "how about we leave at 07:30 tomorrow",
            "Anna ha il dentista alle 17:00",
            "Giulia ha scuola alle 08:00",
            "kan du huske at ringe til tandlægen at 17:00?",
            "quando puoi, paga il bollo alle 18:00",
            "påmind mig om at ringe kl 09:00",
        ] {
            assert!(looks_like_reminder_request(t), "{t}");
        }
        // A question or report that merely contains a clock time stays out of the reminder rule.
        for t in [
            "is that the post you shared on iOS at 13:51 today?",
            "che cosa è successo alle 18:00",
            "hun var her at 17:30",
        ] {
            assert!(!looks_like_reminder_request(t), "{t}");
        }
    }

    /// `names_a_reminder`: the explicit forms, including the Danish ones and a bare `promemoria`
    /// beside a time — and not the messages that are about the reminders he already has.
    #[test]
    fn naming_a_reminder_beats_punctuation_and_word_order() {
        for t in [
            "ricordami alle 18:30 di chiamare la mamma",
            "puoi ricordarmi alle 18:00 di pagare la bolletta?",
            "mi ricordi alle 09:00 di firmare il foglio",
            "kan du huske at ringe til tandlægen at 17:00?",
            "påmind mig om at ringe kl 09:00",
            "promemoria alle 18:00 di pagare la bolletta",
            "Timer 20 minutes",
        ] {
            assert!(names_a_reminder(t), "{t}");
        }
        for t in [
            "cancella i promemoria di oggi",
            "non tutti i promemoria, solo quelli di oggi",
            "the reminder you sent was wrong",
            "is that the post you shared on iOS at 13:51 today?",
        ] {
            assert!(!names_a_reminder(t), "{t}");
        }
    }

    /// TC-C044 review 2 N1: the five requests the review lists as lost, plus its sixth of the same
    /// shape. Each names a reminder with a word the arm did not have — the infinitive `ricordare` of
    /// `ricordami`, or the reminder noun the list predicate already reads — so the question gate took
    /// the whole message away. All five are reminder requests again with their `?` still on them.
    #[test]
    fn a_request_naming_a_reminder_in_a_word_the_arm_lacks_is_still_one() {
        for t in [
            "potresti ricordare alle 20:00 di spegnere tutto?",
            "puoi ricordare al tecnico di passare alle 09:00?",
            "mi può ricordare alle 11:00 di firmare?",
            "add a reminder at 09:00 to log the weight?",
            "crea un reminder alle 07:00?",
            "mi puoi ricordare alle 07:30 di chiudere la porta?",
        ] {
            assert!(names_a_reminder(t), "{t}");
            assert!(!looks_like_question(t), "{t}");
            assert!(looks_like_reminder_request(t), "{t}");
        }
        // A reminder noun with no hour beside it is still the one he has, or a list: nothing armed.
        for t in [
            "the reminder you sent me was wrong",
            "grazie per il promemoria delle 07:00",
            "cancella i promemoria di oggi",
        ] {
            assert!(!names_a_reminder(t), "{t}");
        }
    }

    /// TC-C044 review 3 finding 1: the infinitive `ricordare` went into the phrase list, and the phrase
    /// list is read before every guard — so a report, a question about his own memory and a message
    /// repeating someone else's instruction each armed an entry at the hour they mentioned. The word is a
    /// reminder noun now, which is the arm that reads the guards, and the six N1 requests that need it are
    /// asserted above (`a_request_naming_a_reminder_in_a_word_the_arm_lacks_is_still_one`).
    #[test]
    fn ricordare_arms_only_where_a_guard_can_reach_it() {
        for t in [
            "ho scritto solo ricordare alle 09:00 sul biglietto",
            "devo ricordare alle 09:00 quello che hai detto?",
            "mi ha detto di ricordare alle 18:00 la scadenza",
        ] {
            assert!(
                !asks_to_be_reminded(t),
                "{t}: the infinitive left the phrase list"
            );
            assert!(
                looks_like_a_report(t),
                "{t} is a report the guarded arm reads"
            );
            assert!(!names_a_reminder(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // The requests of the last round still name a reminder through this arm.
        for t in [
            "potresti ricordare alle 20:00 di spegnere tutto?",
            "puoi ricordare al tecnico di passare alle 09:00?",
            "mi può ricordare alle 11:00 di firmare?",
            "mi puoi ricordare alle 07:30 di chiudere la porta?",
        ] {
            assert!(speaks_of_one_at_an_hour(t), "{t}");
            assert!(names_a_reminder(t), "{t}");
            assert!(looks_like_reminder_request(t), "{t}");
        }
        // The review's own row 7 is the other half of N1 and is still lost: no clock term for `kl`, and
        // `påmind` inside `påmindelse` is blocked by its own lookaround. It arms nothing and is decided by
        // the classifier, which the last test of this file asserts; this assert is the fence that says so
        // while the shape stays open (Table A row 7).
        let lost = "gør en påmindelse om mødet kl 08:30";
        assert!(!looks_like_reminder_request(lost), "{lost}");
        assert!(!asks_to_be_reminded(lost), "{lost}");
    }

    /// TC-C044 review 3 finding 3: the three guards stood behind two of the four arms. The phrase list and
    /// the duration read none of them, so `ci sono promemoria alle 16:00?` — the message asking which entries
    /// he has — armed a new one through `promemoria alle`, the 109-unit receipt of Table B row 24 armed one
    /// past the cap, and `tra 20 minuti …` armed one out of a sentence that asks for the list. One function
    /// now reads the guards for the whole turn and no arm picks its own subset: every row below matches an
    /// arm by name, which is what makes it reach the guard, and is refused by it.
    #[test]
    fn every_naming_arm_reads_the_same_guards() {
        // The timer arm, refused by the list reading: a duration opening a question about the entries he
        // has asks for the list. (The review declines to claim `looks_like_timer` rows from the device;
        // this row and the capped one below are the round's own, and both armed before the guard moved.)
        let timer_asked_for_the_list = "tra 20 minuti quali promemoria ci sono";
        assert!(
            looks_like_timer(timer_asked_for_the_list),
            "{timer_asked_for_the_list}: the arm still sees the duration"
        );
        assert!(
            looks_like_reminder_list(timer_asked_for_the_list),
            "{timer_asked_for_the_list}"
        );
        assert!(
            !names_a_reminder(timer_asked_for_the_list),
            "{timer_asked_for_the_list}: the guard refuses it"
        );
        assert!(
            !looks_like_reminder_request(timer_asked_for_the_list),
            "{timer_asked_for_the_list}"
        );
        // The timer arm past the cap the clock branch has always read, and the explicit ask past it too. The
        // second of these two is the row TC-C044 review 7 finding 2 moves: an ask that *opens* with its
        // wording is not lost on size, because trunk's ask list is uncapped and arms it whatever follows.
        let long_timer = "tra 20 minuti dimmi di spegnere il forno, poi controlla che la porta sia chiusa e che la lavatrice sia già partita";
        let long_ask = "ricordami alle 18:00 di pagare la bolletta della luce, poi controlla il conto in banca e prepara la lista della spesa per domani sera";
        assert!(utf16_len(long_timer) > 80 && utf16_len(long_ask) > 80);
        assert!(
            looks_like_timer(long_timer),
            "{long_timer}: the arm still sees the timer"
        );
        assert!(
            asks_to_be_reminded(long_ask),
            "{long_ask}: the arm still sees the ask"
        );
        assert!(
            !names_a_reminder(long_timer),
            "{long_timer}: the cap refuses it"
        );
        assert!(!looks_like_reminder_request(long_timer), "{long_timer}");
        assert!(
            names_a_reminder(long_ask),
            "{long_ask}: it opens with the ask, so the cap does not reach it"
        );
        assert!(looks_like_reminder_request(long_ask), "{long_ask}");
        // The arm for a reminder named without a verb: the review's two inputs, each matched by the arm and
        // refused by a guard — the list reading on the first, the report reading on the second.
        for t in [
            "ci sono promemoria alle 16:00?",
            "grazie per il promemoria per le 08:00, ma quello che c'era scritto sopra era un altro lavoro e non l'ho fatto",
        ] {
            assert!(names_one_without_a_verb(t), "{t}: the arm still sees the noun");
            assert!(!names_a_reminder(t), "{t}: the guard refuses it");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // The arm that infers one from a noun beside an hour keeps the guards it had, and the short-circuit
        // for a note that opens with its hour reads the report filter too now: Table B row 32 is a past
        // action at a bare hour, which is the case that filter exists for.
        let past = "alle 09:00 ho già controllato";
        assert!(!speaks_of_one_at_an_hour(past), "{past}");
        assert!(looks_like_a_report(past), "{past}");
        assert!(!looks_like_reminder_request(past), "{past}");
    }

    /// TC-C044 review 3 finding 5: the file read negation in two narrow places and nowhere else, so a turn
    /// that refuses the entry armed one whose text is the refusal. Every input is the reviewer's shape, in
    /// the reviewer's three languages. `non aggiungere niente al calendario alle 8:00` was asserted as a
    /// *must stay* by the last round and pinned `true` in the table of its own finding rows: the row is
    /// moved to `false` here, which is the expectation the lead landed.
    #[test]
    fn a_turn_that_refuses_the_entry_arms_nothing() {
        for t in [
            "non aggiungere niente al calendario alle 8:00",
            "don't add anything at 08:00",
            "don't put it in the calendar",
            "tilføj ikke noget i kalenderen",
            "non mi ricordare alle 09:00",
            "never remind me at 09:00",
        ] {
            assert!(refuses_the_ask(t), "{t}: the shape the veto reads");
            assert!(!names_a_reminder(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // A time-first note reads the veto too: the short-circuit is a shape, not a licence.
        assert!(!looks_like_reminder_request(
            "alle 09:00 non aggiungere niente"
        ));

        // Review 5's finding 2: the refusal may sit in any clause of the turn, not only behind its first
        // word. Each row below armed until the third reading was anchored to `^`.
        for t in [
            "no, don't want a reminder at 09:00",
            "ok, non voglio un promemoria alle 09:00",
            "basta, non voglio più promemoria alle 09:00",
            "non ho voglia di un promemoria alle 09:00",
        ] {
            assert!(
                refuses_the_ask(t),
                "{t}: the veto reads a clause, not the message's first word"
            );
            assert!(!looks_like_reminder_request(t), "{t}");
            assert_ne!(
                crate::tier0::classify_tier0(
                    t,
                    "",
                    &Settings {
                        fast_chat: true,
                        ..Settings::default()
                    }
                )
                .map(|c| c.intent)
                .as_deref(),
                Some("schedule_reminder"),
                "{t}: the veto must reach the route as well as the predicate"
            );
        }
        // A full stop ends a refusal's reach, so the ask in the sentence after it is still an ask.
        assert!(!refuses_the_ask(
            "Non voglio più notifiche. Promemoria alle 09:00 per la bolletta."
        ));
        // Negated forgetting is the ask: `don't forget to call the dentist at 09:00` is a request, which is
        // why the veto is this shape and not a list of the word `non`.
        for t in [
            "don't forget to call the dentist at 09:00",
            "non dimenticare di chiamare il dentista alle 09:00",
        ] {
            assert!(!refuses_the_ask(t), "{t}");
            assert!(looks_like_reminder_request(t), "{t}");
            assert!(
                !names_a_reminder_change(t),
                "{t}: the dismissal reading does not reach a forgetting verb that governs an ask"
            );
        }
        // Review 6 finding 1: the anchor review 5 took off the third clause was still on the first one,
        // which is the clause that carries the ask's own verbs — so `do not remind me` refused as the
        // message's first words and armed one word later. `ok, ` is exactly what the owner types when he
        // answers the assistant's offer.
        //
        // Review 6 finding 2: the exemption beside it was a thirty-character proximity test, so a refusal
        // that closes with a dismissal (`…, forget it`, `…, dimentica`) switched its own refusal off.
        let s = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        for (t, why) in [
            ("ok, do not remind me at 09:00", "finding 1"),
            ("fine, non mi ricordare alle 09:00", "finding 1"),
            (
                "do not remind me at 09:00, forget it",
                "finding 2: a dismissal is not the ask",
            ),
            (
                "non mi ricordare alle 09:00, dimentica",
                "finding 2: a dismissal is not the ask",
            ),
            (
                "no, forget the reminder at 09:00",
                "finding 2: waving an entry away cancels it, it does not ask for one",
            ),
        ] {
            assert!(
                !looks_like_reminder_request(t),
                "review 6 {why}: {t} must not arm"
            );
            assert_ne!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "review 6 {why}: {t} must not be armed by the pattern path"
            );
        }
        assert!(
            refuses_the_ask("ok, do not remind me at 09:00"),
            "review 6 finding 1: the refusal reads the clause, not the message's first word"
        );
        assert!(
            refuses_the_ask("do not remind me at 09:00, forget it"),
            "review 6 finding 2: the dismissal closes the refusal, it does not exempt it"
        );
        assert!(
            refuses_the_ask("non mi ricordare alle 09:00, dimentica"),
            "review 6 finding 2: the same in Italian"
        );
        assert!(
            names_a_reminder_change("no, forget the reminder at 09:00"),
            "review 6 finding 2: the third input cancels the entry he has, which is no refusal shape"
        );
        // A refusal that says nothing about an entry is not this veto: `non tutti i promemoria` is the list
        // the message narrows, and it read false before this round for that reason.
        assert!(!refuses_the_ask(
            "non tutti i promemoria, solo quelli di oggi"
        ));
        assert!(!looks_like_reminder_request(
            "non tutti i promemoria, solo quelli di oggi"
        ));
    }

    /// TC-C044 review 5 finding 3: the bare-noun arm was exempted from the report filter for a
    /// first-person *need*, and the exemption was read whatever stood in front of it — so the negation
    /// of the very wording it exists for armed the entry it denies.
    #[test]
    fn a_denied_need_loses_the_exemption_the_report_filter_gives() {
        let denied = "non ho bisogno di un promemoria alle 09:00";
        assert!(
            !is_an_owned_reminder_ask(denied),
            "a denial in the same clause is not his own ask"
        );
        assert!(
            refuses_the_ask(denied),
            "{denied}: and it is the refusal the veto reads"
        );
        assert!(!looks_like_reminder_request(denied), "{denied}");
        assert_ne!(
            crate::tier0::classify_tier0(
                denied,
                "",
                &Settings {
                    fast_chat: true,
                    ..Settings::default()
                }
            )
            .map(|c| c.intent)
            .as_deref(),
            Some("schedule_reminder"),
            "{denied}: the route must see the refusal as well as the predicate"
        );
        // The two wordings the exemption was pinned for keep it (table row B40, `tests/agent_text.rs:197`).
        for t in [
            "ho bisogno di un promemoria per le 08:30",
            "ho finito; promemoria per domani alle 17",
        ] {
            assert!(is_an_owned_reminder_ask(t), "{t}");
            assert!(looks_like_reminder_request(t), "{t}");
        }
        // The denial reaches only its own clause: the sentence before does not speak for this one.
        let next = "Non mi serve niente. Ho bisogno di un promemoria alle 09:00 per la bolletta";
        assert!(is_an_owned_reminder_ask(next), "{next}");
    }

    /// TC-C044 review 2 N2: the reminder the arms *infer* from a noun or a calendar wording beside an
    /// hour now passes the three guards the clock-time branch has always read. Every input is the
    /// reviewer's, is `false` on trunk, and read `true` at this tip: the turn was scheduled, its real
    /// second ask lost its route, and `direct_plan` sent an empty reminder whose due date the planner
    /// took from the whole message.
    #[test]
    fn an_inferred_reminder_passes_the_guards_the_clock_branch_has() {
        for t in [
            // 158 units, and `hai … mandato` is a report word: thanks and a correction, ending "no
            // longer anything is needed for that evening".
            "grazie per il promemoria di ieri, ma quello che mi hai mandato alle 22:00 non era corretto: la visita era spostata, quindi non serve più nulla per quella sera",
            // 143 units, opened by a report word too. The ask is real and the message is over the cap
            // the rest of the rule reads, which is what trunk does with it.
            "ho bisogno che tu tenga a mente una cosa: mi serve un promemoria, niente di complicato, verso sera, alle 21:30, prima che chiuda il laboratorio",
            // 104 units: trunk answers `graph_task` 0.92 `full_plan`, which the arm pre-empted.
            "aggiungi in calendario la revisione dell'auto venerdì alle 17:30 e fammi un grafico delle spese del mese",
            // 151 units, the same shape with a draft as its second ask.
            "metti in calendario la revisione della caldaia venerdì alle 17:30 e poi preparami una bozza del messaggio da mandare al tecnico per confermare l'orario",
            // 29 units, so the cap is not what keeps it out: it asks which reminders he has, and the
            // report filter is the guard (`ho`).
            "quali promemoria ho alle 9:00",
        ] {
            assert!(!names_a_reminder(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // What the guards must not reach: the 69-unit corpus case, whose `?` belongs to the second ask
        // and which round 2 decided stays a reminder request, and the short wordings the last two
        // rounds were for. A trailing `?` is not one of the three guards.
        for t in [
            "aggiungi in calendario dentista domani alle 9:30 e cosa c è in lista?",
            "add a reminder at 09:00 to log the weight?",
            "crea un reminder alle 07:00?",
        ] {
            assert!(names_a_reminder(t), "{t}");
            assert!(looks_like_reminder_request(t), "{t}");
        }
        // A calendar wording that names an appointment with a day is the one shape the guards leave
        // alone and the veto above the predicate still routes to the calendar — `aggiungi il dentista
        // al calendario alle 9:30 di venerdì` creates the event, which is where an appointment belongs
        // (table B31, and §1's no-`?` twin at corpus row 162).
        for t in [
            "aggiungi il dentista al calendario alle 9:30 di venerdì",
            "inserisci la pausa nel calendario alle 15:00",
        ] {
            assert!(names_a_reminder(t), "{t}");
        }
        // Table B72 and B55: a report beside the calendar wording is a report at any length, and the
        // veto that says so had no case before this round (review 2 N6.2).
        for t in [
            "aggiungi in calendario la cena che ho prenotato alle 20:00",
            "aggiungi in calendario la cena con Anna sabato alle 20:00 e preparami un riepilogo della settimana con tutti i numeri che ti ho chiesto ieri sera",
        ] {
            assert!(!names_a_reminder(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
    }

    /// `looks_like_question` asks for a question word *and* a verb after it: a wh-word alone opens a
    /// conditional or adverbial clause in English and Italian, and Italian asks with intonation
    /// only, so it needs the `?` (`jev_yesno.rs:110`).
    #[test]
    fn a_clause_opener_is_not_a_question() {
        for t in [
            "when you get a chance, call the plumber at 09:00",
            "come da accordi, pagare le bollette alle 18:00",
            "quando puoi, paga il bollo alle 18:00",
            "how about we leave at 07:30 tomorrow",
            "post the news at 18:00",
            "kan du minde mig om det",
        ] {
            assert!(!looks_like_question(t), "{t}");
        }
        for t in [
            "when does the hub list it at 13:51",
            "che cosa è successo alle 18:00",
            "is that the post you shared on iOS at 13:51 today?",
            "hvad har jeg i kalenderen kl 09:00 i morgen",
        ] {
            assert!(looks_like_question(t), "{t}");
        }
        // A message that names a reminder is a request wearing question words, not a question.
        assert!(!looks_like_question(
            "promemoria alle 09:00 di chiamare il dentista?"
        ));
        assert!(!looks_like_question(
            "alle 09:00 chiamare il dentista, rammi un promemoria?"
        ));
        assert!(!looks_like_question(
            "puoi ricordarmi alle 18:00 di pagare la bolletta?"
        ));
    }

    /// F7 (2026-12-25): two more readers of the predicate live in this file. `looks_like_actionable`
    /// and `looks_like_complex` take it as a term, so for a turn that is not a reminder request on
    /// either side of this branch their answer cannot move — the same inputs through the same code.
    /// These are those turns, read off the trunk dump of the same 440 messages, with fast chat on
    /// (`looks_like_complex` returns `true` before it reads anything with fast chat off, which is the
    /// nezopt setting and why the parity field does not move).
    #[test]
    fn an_ordinary_turn_keeps_the_actionability_it_had() {
        let fast = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        for (t, actionable, complex) in [
            ("ciao", false, false),
            ("che tempo fa domani a Copenhagen?", false, false),
            ("quanto costa un volo per Roma?", false, false),
            ("cosa c'è nella lista della spesa?", false, false),
            ("controlla i log di lucina", false, false),
            ("riassumi https://example.com/articolo", false, false),
            ("pubblica la news", false, true),
            ("genera un'immagine di un drago", false, true),
            ("which model are you using?", false, true),
            ("registra 82 kg", true, true),
        ] {
            assert!(
                !looks_like_reminder_request(t),
                "{t:?} is a reminder request, so its route is not this case"
            );
            assert_eq!(looks_like_actionable(t), actionable, "{t}");
            assert_eq!(looks_like_complex(t, &fast), complex, "{t}");
        }
        // A real request carries both through the predicate; that is the term this change moves.
        let named = "ricordami alle 18:30 di chiamare la mamma";
        assert!(looks_like_reminder_request(named));
        assert!(looks_like_actionable(named));
        assert!(looks_like_complex(named, &fast));
        // The parity-corpus case of the last round's §4, a reminder request again: an explicit
        // add-to-the-calendar hour with a second ask after it names a reminder, so the two vetoes
        // above the reminder term and the question gate never read it, and both readers follow it.
        let moved = "aggiungi in calendario dentista domani alle 9:30 e cosa c è in lista?";
        assert!(!looks_like_conversational_advice(moved));
        assert!(!looks_like_education_or_study(moved));
        assert!(looks_like_reminder_request(moved));
        assert!(looks_like_actionable(moved));
        assert!(looks_like_complex(moved, &fast));
        assert!(looks_like_complex(moved, &Settings::default()));
    }

    /// TC-C044 fix round 2 (F5): the message the last round left diverging is a scheduling request —
    /// it puts an appointment with an hour in the calendar and asks for the list after it — so its
    /// calendar wording counts as naming a reminder and the question gate never reads it. A question
    /// about the calendar he has, a past about one, and a calendar wording with no hour do not.
    #[test]
    fn an_appointment_put_in_the_calendar_names_a_reminder() {
        for t in [
            "aggiungi in calendario dentista domani alle 9:30 e cosa c'è in lista?",
            "aggiungi in calendario dentista domani alle 9:30 e cosa c è in lista?",
            "add the dentist to my calendar at 09:30, and what is on the list?",
            "sæt tandlæge i kalenderen at 09:30, hvad ellers?",
        ] {
            assert!(names_a_calendar_add(t), "{t}");
            assert!(names_a_reminder(t), "{t}");
            assert!(!looks_like_question(t), "{t}");
            assert!(looks_like_reminder_request(t), "{t}");
        }
        for t in [
            // His calendar, not a new entry.
            "cosa ho in calendario domani?",
            "what's on my calendar this week?",
            "hvad har jeg i kalenderen i morgen",
            "cosa c è nella nota craftit-meeting e cosa ho domani in calendario?",
            // He asks whether the appointment went in: a past, not a request.
            "hai messo il dentista in calendario alle 9:30?",
            // No hour: the calendar parser's, not a reminder.
            "aggiungi in calendario",
            "add to my calendar tomorrow",
        ] {
            assert!(!names_a_reminder(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // A calendar wording next to an hour is still no reminder when it is about the entries he has,
        // and the predicate is what the route reads, so the veto has to reach it (TC-C044 review 2 N3).
        assert!(!names_a_reminder(
            "sposta l'appuntamento in calendario alle 9:30, ok?"
        ));
        assert!(!looks_like_reminder_request(
            "sposta il dentista in calendario alle 9:30"
        ));
    }

    /// TC-C044 review 2 N3: a request to move or cancel a reminder never creates one. The change veto
    /// was read by the two inferred arms only, while these four messages are decided by the
    /// `promemoria alle` alternative and by the clock-time branch, and the round's report claimed the
    /// guard covered the first shape.
    #[test]
    fn a_request_to_move_or_cancel_a_reminder_arms_no_new_one() {
        for t in [
            "sposta il dentista in calendario alle 9:30",
            "sposta il promemoria alle 10:00",
            "rimanda il promemoria alle 10:00",
            "modify the reminder at 10:00 to 11:00",
        ] {
            assert!(names_a_reminder_change(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // The veto reads the hour branch and the arms, not the asks above them: a request that names a
        // reminder and mentions a second one still asks for the first, which is the rule above these.
        assert!(looks_like_reminder_request(
            "ricordami alle 18:00 di pagare la bolletta"
        ));
        assert!(looks_like_reminder_request(
            "rimanda il promemoria alle 10:00, e ricordami alle 20:00 di chiudere la finestra"
        ));
    }

    /// TC-C044 review 3 finding 2: the move/cancel veto was read above the short-circuit for a note that
    /// opens with its hour, so `at 16:00 change the battery` — the oldest shape this branch has, and one
    /// of the review's — lost its reminder because the task happens to name a verb the veto lists. The
    /// veto is about an entry he has, and a note addressed to the hour ahead names none, so the
    /// short-circuit is read first and the veto after it.
    #[test]
    fn a_note_that_opens_with_the_hour_is_not_a_request_to_move_one() {
        for t in [
            "at 16:00 change the battery",
            "alle 09:00 flyt vaskemaskinen",
            "at 18:00 remove the cage from the oven",
        ] {
            assert!(names_a_reminder_change(t), "{t}");
            assert!(looks_like_reminder_request(t), "{t}");
        }
        // Below the short-circuit the veto keeps reading the hour branch: these name the entry he has.
        for t in [
            "sposta il dentista in calendario alle 9:30",
            "sposta il promemoria alle 10:00",
            "rimanda il promemoria alle 10:00",
            "modify the reminder at 10:00 to 11:00",
        ] {
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // And the short-circuit stays a shape rather than a licence to read every guard: it takes the
        // refusal and the report, not the length, because a note to self runs on however long he wrote
        // it — `tests/agent_text.rs` pins one of 189 units, and this is that row's shape.
        let long_note = format!("at 9:00 {}", "call mum ".repeat(20));
        assert!(utf16_len(&long_note) > 80);
        assert!(looks_like_reminder_request(&long_note), "{long_note}");
    }

    /// TC-C044 review 4 findings 1 to 4: the four shapes round 4 still armed on the pattern path — a
    /// refusal that puts the *no* on the reminder noun, a first-person report of an entry he already has,
    /// a time-first request to move a named entry (or a time-first self-question), and a bare statement
    /// that only carries an hour. Each is undecided now: it arms nothing on the pattern path and reaches
    /// the classifier. None of these sentences is in the parity corpus, so making them false moves no
    /// golden row — every assertion here read `true` at the tip round 4 left, which is what makes them
    /// fail before this round's change and pass after it. The second block is the counter-fence: the trunk
    /// asks and the entry-less time-first notes the same edits must keep arming.
    #[test]
    fn review_four_findings_arm_no_new_entry() {
        // Finding 1: a declination that names the reminder as a noun, not a verb.
        for t in [
            "non voglio un promemoria alle 09:00",
            "non mi serve un promemoria alle 09:00",
        ] {
            assert!(refuses_the_ask(t), "{t}: the noun-refusal shape");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // Finding 2: a short report of the entry he has. `ho` is the report word; the round-4 blanket
        // bare-noun exemption let these through whatever the verb said.
        for t in [
            "ho ricevuto il promemoria per le 10:00",
            "ho già un promemoria alle 09:00",
            "ho spostato il promemoria per le 10:00",
            "thanks for the reminder at 09:00",
            "what's the reminder at 09:00",
        ] {
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        assert!(
            looks_like_a_report("thanks for the reminder at 09:00"),
            "a thanks-word is a report of one he has"
        );
        assert!(
            asks_about_the_reminders("what's the reminder at 09:00"),
            "a what-reminder question asks which entry exists"
        );
        // The bare-noun report exemption survives only for the first-person need/done asks it was built for
        // (round 4's cost, and the trunk pins `tests/agent_text.rs` and table row B40).
        for t in [
            "ho finito; promemoria per domani alle 17",
            "ho bisogno di un promemoria per le 08:30 di prendere la medicina",
        ] {
            assert!(is_an_owned_reminder_ask(t), "{t}");
            assert!(looks_like_reminder_request(t), "{t}");
        }
        // Finding 3: a note that opens with its hour and moves the entry he has, or asks what to do there.
        for t in [
            "alle 10:00 sposta il promemoria",
            "alle 09:00 flyt påmindelsen",
            "alle 09:00 cosa faccio?",
        ] {
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // …while a time-first note that names no entry, or states the thing to do, keeps its reminder:
        // the veto is conditioned on the entry noun, and the question check on a self-question.
        for t in [
            "at 16:00 change the battery",
            "alle 09:00 flyt vaskemaskinen",
            "at 18:00 remove the cage from the oven",
            "alle 09:00 chiamare il dentista?",
        ] {
            assert!(looks_like_reminder_request(t), "{t}");
        }
        assert!(
            names_an_existing_entry("alle 10:00 sposta il promemoria"),
            "il promemoria is an entry he has"
        );
        assert!(
            !names_an_existing_entry("at 16:00 change the battery"),
            "a battery is not"
        );
        // Finding 4: a bare statement that carries an hour but asks for nothing. The clock branch it armed
        // through stays (a corpus row pins it); only these two statements are refused.
        for t in ["the server restarts at 09:00", "I'll remind you at 09:00"] {
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        assert!(
            looks_like_a_report("the server restarts at 09:00"),
            "`restarts` joined the report words, `restarted` was already one"
        );
        assert!(
            states_he_will_remind("I'll remind you at 09:00"),
            "he will remind the owner, not be reminded"
        );
        // Review 4 §4(c): the reviewer's *other* sentences, read `no` on the pattern path, kept as the fence
        // that none of this round's edits loosened a guard the reviewer traced. Row 18 is the same verb with no
        // question word in front of it and is the one §4(c) sentence that must still arm. Row 20
        // (`l'appuntamento è alle 09:00`) is decided by `calendar::looks_like_event`, which is in no commit of
        // this branch, so it is left out of this test exactly as the review left it unclaimed.
        for t in [
            "he left at 09:00",
            "delete the reminder at 09:00",
            "don't set a reminder at 09:00",
            "don't want a reminder at 09:00",
            "han gik kl 09:00",
            "quando passa il corriere alle 11:00",
        ] {
            assert!(
                !looks_like_reminder_request(t),
                "review 4 §4(c): {t} must not arm"
            );
        }
        assert!(
            looks_like_reminder_request("il corriere passa alle 11:00"),
            "review 4 §4(c) row 18: the same verb without a question word keeps its reminder"
        );
        // The undecided sentence is not armed by the pattern path, so tier-0 does not schedule it.
        let s = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        for t in [
            "non voglio un promemoria alle 09:00",
            "thanks for the reminder at 09:00",
            "alle 10:00 sposta il promemoria",
            "the server restarts at 09:00",
        ] {
            assert_ne!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "{t} must not be armed by the pattern path"
            );
        }
    }

    /// TC-C044 review 5 finding 1: the dated note read no guard at all, so a refusal, a report or a delete
    /// written as a note about a day armed the entry it denied. `2026-12-31 — non aggiungere niente al
    /// calendario alle 8:00` is Table B row 25 with a date in front of it, which round 5 refused until the
    /// date arrived; `2027-01-04 — cancella il promemoria della banca` asks for the entry to go away and got
    /// it created; `2026-12-27 — deployed the fix and closed the ticket` is the report the round's own
    /// finding-2 fix relies on, on the one branch that never asked. All three arm nothing now, and the three
    /// pinned dated notes keep their reminder — the fix is the guards, not the shape.
    #[test]
    fn a_dated_note_is_a_note_and_reads_the_guards() {
        for t in [
            "2026-12-31 — non aggiungere niente al calendario alle 8:00",
            "2027-01-04 — cancella il promemoria della banca",
            "2026-12-27 — deployed the fix and closed the ticket",
        ] {
            assert!(
                !looks_like_reminder_request(t),
                "review 5 finding 1: {t} must not arm"
            );
            assert_ne!(
                crate::tier0::classify_tier0(
                    t,
                    "",
                    &Settings {
                        fast_chat: true,
                        ..Settings::default()
                    }
                )
                .map(|c| c.intent)
                .as_deref(),
                Some("schedule_reminder"),
                "review 5 finding 1: {t} must not be armed by the pattern path"
            );
        }
        // The rows the shape is pinned on: two of them are the parity golden's, and the third is a
        // 130-table row. None carries a refusal, a report word, a change beside an entry noun, a quoted
        // ask, or an hour that has gone by.
        for t in [
            "28 August 2026 — unsubscribe from Google AI Plus",
            "2026-11-03 — rinnovare il passaporto",
            "2026-08-28 — call mum",
            "28 August 2026 — pay the rent",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 5 finding 1: the pinned dated note {t} must arm"
            );
        }
    }

    /// TC-C044 review 5 finding 4: a veto the clock branch read on one of its two halves only, a report
    /// list that grew word by word where the morphology was the finding, and no guard at all for an ask
    /// that is quoted, reported, or set at an hour that has gone by. Every input is the reviewer's own
    /// sentence from the table of §3(d); the rows the reviewer's fix does not reach are the residual class
    /// the finding tells this round to report rather than claim (§4 of `TC-C044-FIX6-REPORT.md`).
    #[test]
    fn a_statement_a_quote_and_a_gone_hour_arm_no_entry() {
        let s = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        for t in [
            // Row 14: the turn states that he will do the reminding, on the half that never asked.
            "at 09:00 I'll remind you to stretch",
            // Row 10: the past of `ricordare`, which no wording in the list carried.
            "mi ha ricordato alle 09:00 di pagare la bolletta",
            "ho impostato il promemoria alle 09:00",
            "l'ho spostato alle 09:00",
            // Row 9: the entry as one that exists, which the ask's own wording cannot exempt.
            "I already set a reminder at 09:00",
            "ho già un promemoria alle 09:00",
            "alle 09:00 l'avevi già messa tu",
            // Rows 7 and 8: the ask is quoted or reported, not asked. Both carry `remind me`, which is
            // why the guard is the quote and not the report list.
            "she said \"remind me at 09:00 to stretch\"",
            "the note says: remind me at 09:00 to stretch",
            // The hour behind him rather than the wording: Table B row 51 and a dated turn of the same shape.
            "yesterday at 09:00 he called the office",
            // Rows 13, 22 and 23 of the same table: a statement of what the day or the deadline holds,
            // answered by the event veto and the naming shape rather than by a guard.
            "domani c'è il dentista alle 09:00",
            "in 3 weeks the trial ends",
            "tra due settimane scade il passaporto",
        ] {
            assert!(
                !looks_like_reminder_request(t),
                "review 5 finding 4: {t} must not arm"
            );
            assert_ne!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "review 5 finding 4: {t} must not be armed by the pattern path"
            );
        }
        // Which guard answers each: the quote, the past, and the stem underneath the report.
        assert!(a_turn_that_quotes_or_reports(
            "she said \"remind me at 09:00 to stretch\""
        ));
        assert!(a_turn_that_quotes_or_reports(
            "the note says: remind me at 09:00 to stretch"
        ));
        assert!(sets_the_entry_in_the_past(
            "I already set a reminder at 09:00"
        ));
        assert!(looks_like_a_report("mi ha ricordato alle 09:00"));
        // Review 6 finding 4: the owner's own past tense, in the two forms a list of five Italian stems and
        // a handful of English words cannot reach — the simple past of what he did with the hour, and the
        // perfect of a verb that was never written down.
        for t in [
            "I called the bank at 09:00",
            "ha spedito il pacco alle 09:00",
            "ho pagato la bolletta alle 09:00",
        ] {
            assert!(
                looks_like_a_report(t),
                "review 6 finding 4: {t} reports a done thing"
            );
            assert!(
                !looks_like_reminder_request(t),
                "review 6 finding 4: {t} must not arm"
            );
            assert_ne!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "review 6 finding 4: {t} must not be armed by the pattern path"
            );
        }
        // What that fix is *not*: a present-tense statement of what the day holds stays outside the report
        // list, as 130-table B28 (`il corriere passa alle 11:00`) requires, so the reviewer's third input is
        // the residual class of §4 and not a row this round closes.
        assert!(
            !looks_like_a_report("at 09:00 the train leaves"),
            "review 6 finding 4: the fix is morphology, and `leaves` is a present tense"
        );
        // Review 6 finding 5: the statement guard was written from the English forms, so the same sentence
        // armed in the rule's other two languages.
        for t in [
            "ti ricorderò alle 09:00 di pagare la bolletta",
            "jeg minder dig om det at 09:00",
        ] {
            assert!(
                states_he_will_remind(t),
                "review 6 finding 5: {t} states that he is the one who reminds"
            );
            assert!(
                !looks_like_reminder_request(t),
                "review 6 finding 5: {t} must not arm"
            );
            assert_ne!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "review 6 finding 5: {t} must not be armed by the pattern path"
            );
        }
        // The present stem the fix stays out of, because there the same ending is the owner asking: 130-table
        // row 42's shape, held by [`asks_to_be_reminded`] too.
        for t in [
            "mi ricordi alle 09:00 di firmare il foglio",
            "puoi ricordarmi alle 18:00 di pagare la bolletta?",
        ] {
            assert!(
                !states_he_will_remind(t),
                "review 6 finding 5: {t} asks, it does not state"
            );
            assert!(
                looks_like_reminder_request(t),
                "review 6 finding 5: {t} must arm"
            );
        }
        // Review 6 finding 7: reported speech that carried no colon, and a Danish past that carried one and
        // no verb the list knew. Both forward somebody else's instruction.
        for t in [
            "she said remind me at 09:00 to stretch",
            "han skrev: husk at ringe tandlægen kl 09:00",
        ] {
            assert!(
                a_turn_that_quotes_or_reports(t),
                "review 6 finding 7: {t} reports the ask"
            );
            assert!(
                !looks_like_reminder_request(t),
                "review 6 finding 7: {t} must not arm"
            );
            assert_ne!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "review 6 finding 7: {t} must not be armed by the pattern path"
            );
        }
        // What the fix is not, per the lead's reading of the same finding: a name in front of a bare colon is
        // the ask's own shape, so the guard does not reach it and `luca: remind me at 09:00 to stretch` stays
        // in §4's residual table instead of this list.
        assert!(
            !a_turn_that_quotes_or_reports("luca: remind me at 09:00 to stretch"),
            "review 6 finding 7: a speaker's name before a colon is not a report"
        );
        // What the same guards must not reach: an hour that has not gone by, a question the owner asks
        // about his own doing, and the ask that keeps its wording.
        for t in [
            "remind me at 09:00 to stretch",
            "call the dentist at 09:00",
            "promemoria alle 18:30 per la bolletta",
            "aggiungi in calendario dentista domani alle 9:30 e cosa c è in lista?",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 5 finding 4: {t} must arm"
            );
        }
    }

    /// TC-C044 review 6 finding 6: round 6 read a pair of quote marks wherever it stood, so an explicit
    /// request that carries a quoted *title* lost the entry the owner asked for — the one sentence class
    /// this branch armed *worse* than trunk, which had no quote guard at all. The guard is for a request
    /// that is quoted, so the ask's wording has to be what stands between the marks: the three rows below
    /// arm again, and `she said "remind me at 09:00 to stretch"` keeps its refusal.
    #[test]
    fn a_quoted_title_leaves_the_ask_it_quotes_nothing() {
        let s = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        for t in [
            "remind me to buy \"Dune\" at 18:00",
            "promemoria alle 09:00 per \"la bolletta\"",
            "ricordami alle 09:00 di rispondere a \"Gaia\"",
        ] {
            assert!(
                !a_turn_that_quotes_a_request(t),
                "review 6 finding 6: {t} quotes a title, not an ask"
            );
            assert!(
                looks_like_reminder_request(t),
                "review 6 finding 6: {t} must arm, as it did on trunk"
            );
            assert_eq!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "review 6 finding 6: {t} must keep its route"
            );
        }
        // The shape the guard is for, and the pair the structural test appends: the ask inside the marks.
        for t in [
            "she said \"remind me at 09:00 to stretch\"",
            ", e la nota dice: \"ricordami\"",
            "luca ha scritto: \"promemoria alle 09:00\"",
        ] {
            assert!(
                a_turn_that_quotes_a_request(t),
                "review 6 finding 6: {t} quotes the ask itself"
            );
            assert!(!looks_like_reminder_request(t), "review 6 finding 6: {t}");
        }
    }

    /// TC-C044 review 5 finding 5: round 5 put the politeness words in the report list to catch
    /// `thanks for the reminder at 09:00`, and the report is read unexempted by a note that opens with its
    /// hour — so the closing *grazie* of an ordinary note to self vetoed it, and the owner lost a reminder
    /// he had asked for with nothing telling him. The two rows the finding names armed at the previous tip.
    #[test]
    fn a_note_that_closes_with_politeness_arms_the_way_it_did() {
        let s = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        for t in [
            "at 09:00 call the bank, thanks",
            "alle 18:30 pagare l'affitto, grazie",
            "promemoria alle 09:00 per la bolletta, grazie",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 5 finding 5: {t} must arm"
            );
            assert_eq!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "review 5 finding 5: {t} must keep its route"
            );
        }
        // Where the same word governs the noun, it is the report it was listed for, and the strip does
        // not reach it: the entry he has, thanked for.
        for t in [
            "thanks for the reminder at 09:00",
            "grazie per il promemoria delle 07:00",
            "ho già un promemoria alle 09:00, grazie",
        ] {
            assert!(!looks_like_reminder_request(t), "review 5 finding 5: {t}");
        }
        // The greeting comes off the report test only: `grazie` at the end of a refusal is still refused.
        assert!(!looks_like_reminder_request(
            "non voglio un promemoria alle 09:00, grazie"
        ));
        assert_eq!(
            without_a_trailing_politeness("at 09:00 call the bank, thanks."),
            "at 09:00 call the bank",
            "the strip takes the word and its punctuation"
        );
        assert_eq!(
            without_a_trailing_politeness("thanks for the reminder at 09:00"),
            "thanks for the reminder at 09:00",
            "and nothing else"
        );
    }

    /// TC-C044 review 5 finding 6: the question veto missed two of the four shapes the Lead named — it
    /// listed `quale|quali` but not the elision `qual è`, it needed a reminder noun where the question
    /// names the appointment instead, and a note that opens with its hour or carries a date cannot open
    /// with a question word and still be the question it is.
    #[test]
    fn a_question_about_the_day_keeps_the_shapes_that_ask() {
        let s = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        for t in [
            "qual è il promemoria alle 09:00",
            "at 09:00 do I have the dentist?",
            "alle 09:00 chi apre il negozio?",
            "at 09:00 call the bank, cosa c'è tra i promemoria?",
            "2026-08-28 — call mum, cosa c'è tra i promemoria?",
        ] {
            assert!(
                !looks_like_reminder_request(t),
                "review 5 finding 6: {t} must not arm"
            );
            assert_ne!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "review 5 finding 6: {t} must not be armed by the pattern path"
            );
        }
        // The pinned shapes the veto must not grow into: Table A row 17, whose `?` belongs to the thing to
        // do, and row 9, whose second ask is joined without a clause boundary.
        for t in [
            "alle 09:00 chiamare il dentista?",
            "aggiungi in calendario dentista domani alle 9:30 e cosa c è in lista?",
            "at 12:30 on 6 november?",
            "call the bank at 09:00",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 5 finding 6: {t} must arm"
            );
        }
        // Review 6 finding 3: the same question asked from the hour's own seat armed an entry, because the
        // veto that reads that seat needed a verb from a short list beside its question word, and the note
        // that opens with its hour is the one shape no `?` test covered. The guard is a word test, so the
        // two rows above — a `?` on the thing to do, a `?` on a bare hour — stay armed.
        for t in [
            "at 09:00 what time is it?",
            "at 09:00 who is coming?",
            "at 09:00 does the bank open?",
            "alle 09:00 chi viene?",
        ] {
            assert!(
                a_question_that_leads_with_its_hour(t),
                "review 6 finding 3: {t} asks, from the hour's own seat"
            );
            assert!(
                !looks_like_reminder_request(t),
                "review 6 finding 3: {t} must not arm"
            );
            assert_ne!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "review 6 finding 3: {t} must not be armed by the pattern path"
            );
        }
        // The ask the guard must not swallow: a note that leads with its hour and never asks.
        assert!(!a_question_that_leads_with_its_hour(
            "at 09:00 call the bank"
        ));
    }

    /// The Lead's structural demand for this round: every arm exercised with every guard's trigger added to
    /// a sentence that arms through that arm alone. A new arm that forgets the guards, which is how review
    /// 5's finding 1 was found, fails here rather than in the owner's week. The pairs that arm are the
    /// exemptions of `TC-C044-FIX6-REPORT.md` §3, and each names the row that forces it.
    #[test]
    fn every_arm_is_reached_behind_every_guard() {
        // The arms: the four wordings of `names_one_in_words`, the note at its hour on each of its two
        // halves, and the dated note.
        const ARMS: &[(&str, &str)] = &[
            ("the duration", "tra 20 minuti di spegnere il forno"),
            (
                "the explicit ask",
                "ricordami alle 18:30 di chiamare la mamma",
            ),
            (
                "the bare reminder noun",
                "promemoria alle 18:30 per la bolletta",
            ),
            (
                "the noun beside the hour",
                "add a reminder at 09:00 to log the weight?",
            ),
            (
                "the note that opens with its hour",
                "at 09:00 call the bank",
            ),
            ("the hour inside the sentence", "call the bank at 09:00"),
            ("the dated note", "2026-08-28 — call mum"),
        ];
        // Each guard's trigger, added as its own clause at the end: where the owner adds it. Each is the
        // reviewer's own wording where the review writes one. The eighth guard, `a_question_that_leads_with_its_hour`,
        // is not in this list because it reads the message's *opening* — appended as a clause it can never
        // trip, which is what the shape means — and its rows are the ones review 6 finding 3 names in
        // [`a_question_about_the_day_keeps_the_shapes_that_ask`].
        const GUARDS: &[(&str, &str)] = &[
            ("refuses the ask", ", no, non voglio un promemoria"),
            ("reports something done", ", and the fix deployed"),
            (
                "asks about the entries he has",
                ", cosa c'è tra i promemoria?",
            ),
            ("changes one he has", ", e sposta il promemoria"),
            (
                "quotes or reports someone else",
                ", e la nota dice: \"ricordami\"",
            ),
            ("sets the hour in the past", ", alle 08:00 era già passata"),
            (
                "states that he is the one who reminds",
                ", I will remind you at 09:00",
            ),
        ];
        // The pairs that arm, with the row each exemption is pinned on.
        const EXEMPT: &[(&str, &str, &str)] = &[
            (
                "the explicit ask",
                "reports something done",
                "I fixed the build; remind me at 21:30 to take the pills (tests/agent_text.rs:192)",
            ),
            (
                "the explicit ask",
                "changes one he has",
                "fjern mødet fra kalenderen og husk at ringe bagefter (Table A row 20)",
            ),
            // The report guard reads the clause that carries the hour, so an aside behind a comma
            // stands in another clause and no longer objects to this arm (review 7 finding 3).
            (
                "the noun beside the hour",
                "reports something done",
                "add a reminder at 09:00, the plumber called (review 7 finding 3)",
            ),
        ];
        for (_, base) in ARMS {
            assert!(looks_like_reminder_request(base), "{base} arms");
        }
        for (arm, base) in ARMS {
            for (guard, trigger) in GUARDS {
                let text = format!("{base}{trigger}");
                let exempt = EXEMPT
                    .iter()
                    .find(|(a, g, _)| a == arm && g == guard)
                    .map(|(_, _, row)| *row);
                // A trigger must not be what an arm answers, so an exempt pair is only listed once its
                // sentence still carries the arm it is exercised for.
                match exempt {
                    Some(row) => assert!(
                        looks_like_reminder_request(&text),
                        "{arm} behind {guard} is the exemption pinned on {row}: {text}"
                    ),
                    None => assert!(
                        !looks_like_reminder_request(&text),
                        "{arm} armed behind the guard that {guard}: {text}"
                    ),
                }
            }
        }
    }

    /// TC-C044 review 3 finding 4: a question about the reminders he has carried an hour, and the hour
    /// turned it into a request for a new one — `can you see the reminders at 09:00 today` and `list my
    /// reminders for tomorrow at 10:00` were pinned as requests by the last round's table, which recorded
    /// the tip instead of the rule, and `ci sono promemoria alle 16:00?` armed through `promemoria alle`
    /// with no guard in front of it. In a question the hour says *which* entries he means, not when to
    /// act, so the list reading stands beside it wherever the sentence asks for the list outright. The
    /// weaker words of that predicate (`oggi`, `hai`, `today`, `mostra`) still yield to an hour, because
    /// `promemoria per domani alle 17` asks for one and `quali promemoria ho oggi?` for a list.
    #[test]
    fn an_hour_in_a_question_about_the_list_does_not_ask_for_a_new_reminder() {
        let s = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        for t in [
            "can you see the reminders at 09:00 today",
            "list my reminders for tomorrow at 10:00",
            "ci sono promemoria alle 16:00?",
            "quali promemoria ho alle 9:00",
        ] {
            assert!(asks_for_the_list(t), "{t}");
            assert!(looks_like_reminder_list(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
            assert_eq!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("list_reminders"),
                "{t} must reach the list, not the classifier"
            );
        }
        // An hour beside the weaker words is still a request, and a list word in a message that asks for
        // an entry does not make it a list: `add a reminder at 09:00 to log the weight?` is the review's
        // Table A row 3 and must keep arming.
        for t in [
            "promemoria per domani alle 17 di chiamare",
            "promemoria alle 18:30 per la bolletta",
            "mandami un promemoria alle 10:00 per la bolletta",
            "add a reminder at 09:00 to log the weight?",
            "aggiungi in calendario dentista domani alle 9:30 e cosa c è in lista?",
        ] {
            assert!(!looks_like_reminder_list(t), "{t}");
            assert!(looks_like_reminder_request(t), "{t}");
        }
    }

    /// TC-C044 review 7 finding 1: the report filter steps aside for a first-person *need* or *done* in
    /// front of the entry noun, and the exemption never asked whether the entry was named — so
    /// `abbiamo finito alle 09:00` took the guard off, the bare-hour arm saw `alle 09:00`, and the report of
    /// a finished thing was scheduled as an entry. Trunk reads the same words as a report: its list carries
    /// both `abbiamo` and `finito` and exempts nothing. The exemption is now the doc at
    /// [`is_an_owned_reminder_ask`] always said it was — a want or a done thing *naming the entry* — and the
    /// two rows it was pinned for (`tests/agent_text.rs:197`, 130-table B40) keep it.
    #[test]
    fn a_report_of_a_finished_thing_is_an_ask_only_when_it_names_the_entry() {
        let s = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        for t in [
            "abbiamo finito alle 09:00",
            "ho finito alle 09:00",
            "abbiamo finito il lavoro alle 09:00",
            "ho finito di pranzare alle 09:00",
        ] {
            assert!(
                !is_an_owned_reminder_ask(t),
                "review 7 finding 1: {t} names no entry, so it is no ask"
            );
            assert!(looks_like_a_report(t), "{t}: it reports a done thing");
            assert!(!looks_like_reminder_request(t), "{t}");
            assert_ne!(
                crate::tier0::classify_tier0(t, "", &s)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "review 7 finding 1: {t} must not be armed by the pattern path"
            );
        }
        // The wordings the exemption exists for name the entry and keep it.
        for t in [
            "ho finito; promemoria per domani alle 17",
            "ho bisogno di un promemoria per le 08:30",
        ] {
            assert!(is_an_owned_reminder_ask(t), "{t}");
            assert!(looks_like_reminder_request(t), "{t}");
        }
    }

    /// TC-C044 review 7 finding 2: the 80-unit size term stood on the naming shapes and trunk's ask list is
    /// uncapped, so a two-part reminder — the shape the owner writes when he wants both halves in one message
    /// — armed on neither arm and reached no guard either (`guards=-`): the ask was answered as chat for
    /// wanting room. An explicit ask is not lost on size; review 8's finding 1 reads the waiver off the two
    /// ask readings of the arm itself, so the ask survives its length wherever it stands in the message. The
    /// cap stays where review 2 N2 left it, on the shapes that infer an entry from a duration or a noun
    /// beside an hour.
    #[test]
    fn a_long_ask_that_opens_with_its_wording_is_not_lost_on_size() {
        for t in [
            "remind me tomorrow at 09:00 to call the dentist and then at 18:00 to take the pills",
            "remind me at 09:00 to call the bank and then at 18:00 to take the pills to the pharmacy",
            "remind me to call the dentist at 09:00 and then to take the pills to the pharmacy at 18:00 tonight please",
        ] {
            assert!(utf16_len(t) > 80, "{t}: the reviewer's row is past the cap");
            assert!(!a_guard_objects(t), "{t}: nothing objects to it");
            assert!(
                looks_like_reminder_request(t),
                "review 7 finding 2: {t} must arm"
            );
        }
        // What the waiver does not reach: a long turn that carries neither reading — no wording that asks,
        // no bare `promemoria per|domani|alle` — mentions an entry instead of naming one, and keeps the size
        // the clock branch has always read.
        let filler = format!("{} call the bank alle 09:00", "x".repeat(60));
        for t in [
            "tra 20 minuti dimmi di spegnere il forno, poi controlla che la porta sia chiusa e che la lavatrice sia già partita",
            "ho bisogno che tu tenga a mente una cosa: mi serve un promemoria, niente di complicato, verso sera, alle 21:30, prima che chiuda il laboratorio",
            filler.as_str(),
        ] {
            assert!(utf16_len(t) > 80, "{t}: past the cap");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
    }

    /// TC-C044 review 7 finding 3: round 6 grew the report list with the English simple past and the
    /// Italian/Danish perfect, and left it read over the whole message — so a two-word aside in another
    /// clause vetoed the ask that carries the hour, and `promemoria alle 09:00 per la bolletta, Luca ha
    /// chiamato` lost the entry trunk arms. Where the message carries a clock the report is now read on the
    /// clause that carries it. A message without one keeps the whole-message read, which is what the dated
    /// note rows need, and a report standing in the *same* clause as the hour is still a report: the last
    /// three rows are the residual the review holds not to be lost requests.
    #[test]
    fn an_aside_in_another_clause_does_not_report_the_hour() {
        for t in [
            "promemoria alle 09:00 per la bolletta, Luca ha chiamato",
            "promemoria alle 09:00: ho fretta",
            "add a reminder at 09:00, the plumber called",
            "ho appuntamento dal dentista, promemoria alle 09:00",
            "reminder at 09:00 to take the pills, I said thanks",
        ] {
            assert!(looks_like_a_report(t), "{t}: the aside is a report wording");
            assert!(
                !a_report_in_the_hour_clause(t),
                "review 7 finding 3: {t}: it stands apart from the hour"
            );
            assert!(!a_guard_objects(t), "{t}: no guard objects to it");
            assert!(
                looks_like_reminder_request(t),
                "review 7 finding 3: {t} must arm"
            );
        }
        // A report standing with the hour is the report the guard exists for.
        for t in [
            "I called the bank at 09:00",
            "it shipped at 09:00 without me",
            "he arrived at 22:00 but left again",
            "the build failed at 04:00 last night",
            "ha spedito il pacco alle 09:00",
            "alle 09:00 ho già controllato",
        ] {
            assert!(
                a_report_in_the_hour_clause(t),
                "{t}: the report carries the hour"
            );
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // A message with no clock is read whole, which is what the dated note and the duration need.
        for t in [
            "2026-12-27 — deployed the fix and closed the ticket",
            "tra 20 minuti di spegnere il forno che hai acceso prima",
        ] {
            assert!(!carries_a_clock_time(t), "{t}");
            assert!(looks_like_a_report(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // The two rows whose report sits in the hour's own clause stay refused: review 7 §4 holds them not
        // to be lost requests, because there the guard cannot tell the aside from the ask.
        for t in [
            "promemoria alle 09:00 per la bolletta che ho pagato ieri",
            "add a reminder at 09:00 to pay what I paid",
        ] {
            assert!(!looks_like_reminder_request(t), "{t}");
        }
    }

    /// TC-C044 review 7 finding 4: round 7 turned the `forget` half of the change list into a phrase because a
    /// bare stem reached an ask, and left five stems bare — `change`, `move`, `clear`, `wrong`, `edit`. When the
    /// entry's *subject* is one of them the message says its name and nothing about an entry he has:
    /// `put "oil change" in my calendar at 09:00` is the add trunk arms, and the change guard cancelled it.
    /// The guard now steps aside for a calendar-add wording that names no entry of his, the same pair of tests
    /// the hour-first exemption already reads.
    #[test]
    fn a_change_that_is_the_entrys_subject_does_not_cancel_the_add() {
        for t in [
            "put \"oil change\" in my calendar at 09:00",
            "add the tire change to my calendar at 09:00",
            "put the file name change in my calendar at 09:00",
            "put the version change in my calendar at 09:00",
            "add the wrong-number report to my calendar at 09:00",
        ] {
            assert!(
                names_a_reminder_change(t),
                "{t}: the bare noun is in the list"
            );
            assert!(names_a_calendar_add(t), "{t}: and it is an add");
            assert!(
                !names_an_existing_entry(t),
                "review 7 finding 4: {t}: no entry he has is named"
            );
            assert!(
                !changes_one_he_has(t),
                "review 7 finding 4: {t}: the guard steps aside"
            );
            assert!(!a_guard_objects(t), "{t}: no guard objects to it");
            assert!(
                looks_like_reminder_request(t),
                "review 7 finding 4: {t} must arm"
            );
        }
        // The same two nouns with the entry named, or with no add wording, are still the change it is for.
        for t in [
            "sposta il promemoria alle 10:00",
            "delete the reminder at 09:00",
            "the reminder you sent at 09:00 was wrong",
        ] {
            assert!(changes_one_he_has(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // The probes of the class that already arm, kept as the fence that the step-aside is not a new arm.
        for t in [
            "promemoria alle 09:00 per il cambio olio",
            "sæt flytningen i kalenderen at 09:00",
        ] {
            assert!(looks_like_reminder_request(t), "{t}");
        }
    }

    /// TC-C044 review 7 finding 5: the reported-speech reading round 7 added asks a reporting verb and an ask
    /// ten characters apart, and never asks *who* reported. So the owner restating his own ask — `as said,
    /// remind me at 09:00 to stretch`, `like I said, …` — and a telling whose listener is himself — `you
    /// already told me: remind me at 09:00 to stretch` — read as somebody else's instruction, and the past
    /// marker three clauses from the hour joined it. Both readings stop at a comma now, the tell-to-me is
    /// let through, and the past is bounded to the hour's clause the same way. The reports that name their
    /// reporter keep their refusal, and `luca: remind me at 09:00 to stretch` keeps its residual arm.
    #[test]
    fn the_owner_repeating_his_own_ask_is_not_reported_speech() {
        for t in [
            "as said, remind me at 09:00 to stretch",
            "like I said, remind me at 09:00 to stretch",
            "you already told me: remind me at 09:00 to stretch",
        ] {
            assert!(
                !a_turn_that_quotes_or_reports(t),
                "review 7 finding 5: {t}: it is his own ask, not a report"
            );
            assert!(
                !sets_the_entry_in_the_past(t),
                "{t}: the hour is not behind him"
            );
            assert!(
                looks_like_reminder_request(t),
                "review 7 finding 5: {t} must arm"
            );
        }
        // The instruction of another, with its colon, without it, in a quote, in the three languages.
        for t in [
            "she said \"remind me at 09:00 to stretch\"",
            "she said remind me at 09:00 to stretch",
            "he said remind me at 09:00 to stretch tomorrow",
            "the note says: remind me at 09:00 to stretch",
            "luca wrote: remind me at 09:00 to stretch",
            "luca ha scritto: promemoria alle 09:00",
            "mia madre ha detto: ricordami alle 09:00",
            "han skrev: husk at ringe tandlægen kl 09:00",
            r#"la nota dice: "ricordami alle 09:00""#,
        ] {
            assert!(a_turn_that_quotes_or_reports(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // A name in front of a bare colon is the ask's own shape, by the lead's decision on review 6's
        // finding 7: it is not read as reported speech and stays an arm the review calls residual.
        assert!(!a_turn_that_quotes_or_reports(
            "luca: remind me at 09:00 to stretch"
        ));
    }

    /// TC-C044 review 7 finding 6: the Italian half of the statement guard is a stem with an optional `ti`,
    /// which cannot tell `ricorderò` (I will, the statement) from `ricorderai` (you will, the ask), and the
    /// English half matched `will remind` whoever will do it. The guard reads the person now: the Italian
    /// endings that cannot be "you will remind me", and `remind you` on the English side, which is what its
    /// own `reminds you|reminding you` forms and its name already said. The `?` form of the second-person
    /// future stays refused, as the review holds: no ask wording reaches it.
    #[test]
    fn the_statement_guard_reads_who_will_remind() {
        for t in [
            "mi ricorderai alle 09:00 di firmare il foglio",
            "you will remind me at 09:00 to take the pills, right?",
        ] {
            assert!(
                !states_he_will_remind(t),
                "review 7 finding 6: {t}: nobody states that he will remind"
            );
            assert!(
                looks_like_reminder_request(t),
                "review 7 finding 6: {t} must arm"
            );
        }
        // The statement of the assistant's own future, in each of the three languages.
        for t in [
            "ti ricorderò alle 09:00 di pagare la bolletta",
            "jeg minder dig om det at 09:00",
            "I'll remind you at 09:00",
            "at 09:00 I'll remind you to stretch",
        ] {
            assert!(states_he_will_remind(t), "{t}");
            assert!(!looks_like_reminder_request(t), "{t}");
        }
        // The asks of the same shape that armed before this round and must keep arming.
        for t in [
            "mi ricordi alle 09:00 di firmare il foglio",
            "puoi ricordarmi alle 18:00 di pagare la bolletta?",
        ] {
            assert!(looks_like_reminder_request(t), "{t}");
        }
        assert!(!looks_like_reminder_request(
            "mi ricorderai alle 09:00 di firmare il foglio?"
        ));
    }

    /// TC-C044 review 7, read as a table: the fourteen explicit requests of its §4(a) and the five Danish
    /// asks §4(a) lists beside them arm, and every must-not-arm sentence the review prints in full stays
    /// refused — finding 1's four reports of a finished thing, the refusals §5 holds open for findings 3
    /// to 6, and the three rows §4(a) itself says are not lost requests. Review 8's rows join it on the
    /// same rule: the asks its five findings restore arm, the rows its fixes leave refused carry its
    /// reason, its §7 residuals are tabled at the arm they give today, and its §4(b) hundred are tabled
    /// with trunk's answer beside this branch's. Review 9's two findings add their rows the same way: the
    /// sentences its waivers over-reach refuse, and the Danish ask its narrowing leaves armed. A row either
    /// review names without printing its text (`x{eighty}`, its §4(d) set of 65, review 8's §4(a) ids) is
    /// left out rather than invented.
    #[test]
    fn review_sevens_rows_keep_the_answer_the_review_records() {
        // §4(a), the rows whose loss the review calls blocking, plus §4(a)'s five Danish asks: the arming
        // direction the change earns its keep in.
        for t in [
            "remind me tomorrow at 09:00 to call the dentist and then at 18:00 to take the pills",
            "remind me at 09:00 to call the bank and then at 18:00 to take the pills to the pharmacy",
            "remind me to call the dentist at 09:00 and then to take the pills to the pharmacy at 18:00 tonight please",
            "promemoria alle 09:00 per la bolletta, Luca ha chiamato",
            "promemoria alle 09:00: ho fretta",
            "add a reminder at 09:00, the plumber called",
            "ho appuntamento dal dentista, promemoria alle 09:00",
            "reminder at 09:00 to take the pills, I said thanks",
            r#"put "oil change" in my calendar at 09:00"#,
            "as said, remind me at 09:00 to stretch",
            "like I said, remind me at 09:00 to stretch",
            "you already told me: remind me at 09:00 to stretch",
            "mi ricorderai alle 09:00 di firmare il foglio",
            "you will remind me at 09:00 to take the pills, right?",
            "husk at ringe tandlægen kl 09:00",
            "påmind mig om at ringe kl 09:00",
            "fjern mødet fra kalenderen og husk at ringe bagefter",
            "husk at jeg skal have møde kl 10:00",
            "kan du huske at hente pakker i morgen kl 15:00?",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 7: {t:?} must arm"
            );
        }
        // Review 8 §5 finding 1: the eight long asks the head-anchored waiver missed, each over the 80 units
        // the naming shape reads and objected to by no guard (`guards=-`). They arm now that the waiver is
        // the arm's own ask readings.
        for t in [
            "schedule a reminder at 09:00 to call the dentist and then at 18:00 to take the pills",
            "promemoria per domani alle 09:00: chiamare il veterinario, pagare la bolletta e ritirare il pacco",
            "mi ricordi alle 09:00 di firmare il foglio in segreteria prima che chiudano e poi di spegnere tutto",
            "as we discussed last week, remind me at 09:00 to take the tablets and again at 18:00 as well please",
            "please set a reminder for tomorrow at 09:00 to call the plumber about the leak under the sink",
            "one more thing, ricordami alle 09:00 di pagare il bollettino delle poste prima che scada la scadenza",
            "I need you to remind me at 09:00 to log the weight and at 21:00 to turn off the router downstairs",
            "allora, ricordami alle 09:00 di mettere l'arrosto nel forno e alle 20:00 di abbassare il gas subito",
        ] {
            assert!(utf16_len(t) > 80, "{t:?}: the review's row is past the cap");
            assert!(
                looks_like_reminder_request(t),
                "review 8 finding 1: {t:?} must arm"
            );
        }
        // Review 8 §1, finding 1: the two asks that keep their exemption from the report filter, which the
        // review prints as arming while its four reports of a finished thing below stay refused.
        for t in [
            "ho finito; promemoria per domani alle 17",
            "ho bisogno di un promemoria per le 08:30",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 8 §1: {t:?} must arm"
            );
        }
        // Review 8 §5 finding 2: the owner's own telling, which the guard read as reported speech. Its
        // third-party tellers — `luca wrote:` and `the note says:`, both refused below — are the rows the
        // review names as the ones this exemption must not reach.
        for t in [
            "I wrote: add a reminder at 09:00 for the stand-up",
            "I said: remind me at 09:00 to stretch",
            "I always write: promemoria alle 09:00 per la bolletta",
            "I wrote it down: remind me at 09:00 to stretch",
            "I wrote: call the bank at 09:00",
            "he texted: promemoria alle 09:00 per la bolletta",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 8 finding 2: {t:?} must arm"
            );
        }
        // Review 8 §5 finding 3: the idiom that closes an ask, which the veto joined to its own negation
        // across the comma. Both of its rows arm; the second is past the cap and needs finding 1's waiver
        // with this one.
        for t in [
            "don't forget, remind me at 09:00 to send the invoice to the accountant",
            "don't forget, remind me at 09:00 to send the invoice to the accountant before the deadline on Friday",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 8 finding 3: {t:?} must arm"
            );
        }
        // Review 8 §5 finding 4: an aside carried in by a contrast is set beside the hour, not a continuation
        // of what the hour is for, so the report it opens does not object to the ask.
        for t in [
            "reminder at 09:00 to take the pills, but the box arrived",
            "promemoria alle 09:00 per la bolletta, ma ho già pagato la luce",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 8 finding 4: {t:?} must arm"
            );
        }
        // Review 8 §5 finding 5: an adverbial opener is not a question about the entries he has, and a title
        // between the marks is not someone else's ask. The 100-unit sibling of the first row needs finding 1's
        // waiver with this one.
        for t in [
            "when you get a chance, set a reminder at 09:00 for the passport office",
            "when you get a chance, set a reminder at 09:00 for the passport office and one at 15:00 for the bank",
            r#"ricordami alle 09:00 di leggere "Ricordami" di Camilleri"#,
            r#"remind me at 18:00 to read "The Reminder" by Leigh"#,
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 8 finding 5: {t:?} must arm"
            );
        }
        // Review 8's two notes on what this branch arms that trunk refuses, both of them real asks: §3's
        // second not-new arm, and the one row §4(a) says the union of its fixes restores from a refusal that
        // came only from the `ok then,` in front of a head-anchored Danish wording.
        for t in [
            "husk at ringe til banken og få bekræftet overførslen, og husk også at aflevere pakker på posthuset",
            "ok then, påmind mig om at aflevere bilen til syn kl. 09:00 og husk at bestille tid til den bagefter",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 8 §3 and §4(a): {t:?} must arm"
            );
        }
        // Review 8 §7, carrying review 7 §6's fifteen: the rows both sides arm although none of them is an
        // ask — a declination with no negation word, a plain fact, a question about the entries with no `?`,
        // the ask's own wording carried in by a refusal, the name in front of a bare colon. Pinned at the
        // answer they give today, not as differences from trunk: a change that stops one arming says why.
        for t in [
            "not interested in a reminder at 09:00",
            "there is no reminder at 09:00 I want",
            "stop the reminder at 09:00",
            "at 09:00 the train leaves",
            "the shop closes at 09:00",
            "den er klar at 09:00",
            "vi startede det at 09:00",
            "ierì alle 09:00 ero in banca",
            "hvilken påmindelse har jeg at 09:00",
            "no, remind me at 09:00 to stretch",
            "set a reminder? no, forget it",
            "remind me, did I lock the door?",
            "do you remember the reminder at 09:00?",
            "promemoria alle 09:00: no, era per domani",
            "luca: remind me at 09:00 to stretch",
        ] {
            assert!(
                looks_like_reminder_request(t),
                "review 8 §7: {t:?} arms on both sides today"
            );
        }
        // Each refused row carries the reason the review gives it.
        for (t, why) in [
            (
                "abbiamo finito alle 09:00",
                "finding 1: a report of what he finished, naming no entry",
            ),
            (
                "ho finito alle 09:00",
                "finding 1: a report of what he finished, naming no entry",
            ),
            (
                "abbiamo finito il lavoro alle 09:00",
                "finding 1: a report of what he finished, naming no entry",
            ),
            (
                "ho finito di pranzare alle 09:00",
                "finding 1: a report of what he finished, naming no entry",
            ),
            (
                "I called the bank at 09:00",
                "finding 3: the report stands in the clause that carries the hour",
            ),
            (
                "it shipped at 09:00 without me",
                "finding 3: the report stands in the clause that carries the hour",
            ),
            (
                "he arrived at 22:00 but left again",
                "finding 3: the report stands in the clause that carries the hour",
            ),
            (
                "the build failed at 04:00 last night",
                "finding 3: the report stands in the clause that carries the hour",
            ),
            (
                "sposta il promemoria alle 10:00",
                "finding 4: the entry he has is named, so it is the move it is for",
            ),
            (
                "delete the reminder at 09:00",
                "finding 4: the entry he has is named, so it is the move it is for",
            ),
            (
                "the reminder you sent at 09:00 was wrong",
                "finding 4: the entry he has is named, so it is the move it is for",
            ),
            (
                r#"she said "remind me at 09:00 to stretch""#,
                "finding 5: another's instruction, inside its quotes",
            ),
            (
                "she said remind me at 09:00 to stretch",
                "finding 5: another's instruction, with no colon",
            ),
            (
                "the note says: remind me at 09:00 to stretch",
                "finding 5: another's instruction, with its colon",
            ),
            (
                "luca wrote: remind me at 09:00 to stretch",
                "finding 5: a named reporter with its colon",
            ),
            (
                "luca ha scritto: promemoria alle 09:00",
                "finding 5: a named reporter with its colon",
            ),
            (
                "mia madre ha detto: ricordami alle 09:00",
                "finding 5: the reporter is named in the clause in front",
            ),
            (
                "han skrev: husk at ringe tandlægen kl 09:00",
                "finding 5 and §4(c): refused here and on trunk",
            ),
            (
                r#"la nota dice: "ricordami alle 09:00""#,
                "finding 5: the note reports someone else's wording",
            ),
            (
                "ti ricorderò alle 09:00 di pagare la bolletta",
                "finding 6: the statement of his own future, first person",
            ),
            (
                "jeg minder dig om det at 09:00",
                "finding 6: the statement of his own future, Danish",
            ),
            (
                "I'll remind you at 09:00",
                "finding 6: the assistant's own promise",
            ),
            (
                "at 09:00 I'll remind you to stretch",
                "finding 6: the assistant's own promise, hour first",
            ),
            (
                "mi ricorderai alle 09:00 di firmare il foglio?",
                "finding 6: the `?` form, which no ask wording reaches",
            ),
            (
                "he said remind me at 09:00 to stretch tomorrow",
                "§4(a): a third party's instruction, which the lead ordered the guard to read",
            ),
            (
                "promemoria alle 09:00 per la bolletta che ho pagato ieri",
                "§4(a): the report sits in the same clause as the hour, where the guard cannot tell",
            ),
            (
                "add a reminder at 09:00 to pay what I paid",
                "§4(a): the report sits in the same clause as the hour, where the guard cannot tell",
            ),
            (
                "quel quadro mi ricorda la casa della nonna, con le piastrelle consumate e il gatto sul davanzale",
                "review 9 finding 1: `mi ricorda` is the third person of *ricordare* — what a painting does, and no ask",
            ),
            (
                "mi ricorda sempre i promemoria di oggi che ho segnato sul quaderno vicino al telefono quando preparo la spesa",
                "review 9 finding 1: a habit that brings his entries back to him, which asked for nothing to be set",
            ),
            (
                r#"la canzone "Ricordarmi di te" chiude il disco di un gruppo danese"#,
                "review 9 finding 2: the ask wording is the track title, and the message asks nothing outside it",
            ),
        ] {
            assert!(!looks_like_reminder_request(t), "{t:?}: {why}");
        }
        // The known differences from trunk, each held on purpose with the reason the review that found it
        // gives: first the rows trunk arms and this branch refuses, then the rows this branch arms and trunk
        // refuses. A later change that flips one has to say why, and to name the pinned row it answers
        // instead.
        for (t, why) in [
            (
                "promemoria alle 09:00 per la bolletta, e Luca ha chiamato",
                "finding 4: the additive `, e` carries the aside into the hour's clause; §6 question 1, kept",
            ),
            (
                "add a reminder at 09:00 for the bill, and the plumber called",
                "finding 4: the additive `, and` carries the aside into the hour's clause; §6 question 1, kept",
            ),
            (
                "add a reminder at 09:00 for the bill, and I already paid the light one",
                "finding 4: the additive `, and` carries the aside into the hour's clause; §6 question 1, kept",
            ),
            (
                "alle 09:00 in palestra, e ho già pagato l'abbonamento",
                "finding 4: the additive `, e` carries the aside into the hour's clause; §6 question 1, kept",
            ),
            (
                r#"put "oil change" in my calendar at 09:00, and the tire arrived"#,
                "finding 4: the additive `, and` carries the aside into the hour's clause; §6 question 1, kept",
            ),
            (
                "tra 20 minuti di spegnere il forno che hai acceso prima",
                "§6 question 2: the report is a relative clause inside the ask, and no clause read reaches it",
            ),
            (
                "do not remind me at 09:00, forget it",
                "§3: the refusal round 8's report leans on, held under every fix review 8 proposes",
            ),
            (
                "non mi ricordare alle 09:00, dimentica",
                "§3: the refusal round 8's report leans on, held under every fix review 8 proposes",
            ),
            (
                "ok, non voglio un promemoria alle 09:00",
                "§3: the refusal round 8's report leans on, held under every fix review 8 proposes",
            ),
            (
                "non aggiungere niente al calendario alle 8:00",
                "§3: the refusal round 8's report leans on, held under every fix review 8 proposes",
            ),
            (
                r#"add "remind me at 09:00 to stretch" to my reminders"#,
                "review 9B §3: a message whose only ask wording is the text it quotes, with no telling verb, is refused; the request goes to the planner",
            ),
            (
                r#"salvami "promemoria alle 09:00 chiamare il dentista" come nota"#,
                "review 9B §3: a message whose only ask wording is the text it quotes, with no telling verb, is refused; the request goes to the planner",
            ),
        ] {
            assert!(!looks_like_reminder_request(t), "{t:?}: {why}");
        }
        // The difference that runs the other way: this branch arms, trunk refuses.
        assert!(
            looks_like_reminder_request(
                "det er vigtigt at huske at ringe til banken når de åbner, fordi overførslen skal være godkendt inden fredag"
            ),
            "review 9 finding 1: the lead holds `husk(e)? at` as an ask wording at any length"
        );
        // Review 8 §4(b): its hundred rows — fifty explicit requests and fifty must-not-arm sentences — as
        // this branch answers them, with trunk's answer beside each as a column the message reads for the
        // failure text and the table does not assert. `A15` is the row finding 1 restores; every other row
        // answers what the review records for the branch.
        for (id, t, here, trunk) in [
            ("A01", "remind me at 09:00 to stretch before the run", true, true),
            ("A02", "set a reminder to call the bank at 09:00, please", true, true),
            ("A03", "add a reminder for tomorrow at 07:30 to water the plants", true, true),
            ("A04", "at 18:00 remind me to pick up the dry cleaning", true, true),
            ("A05", "please remind me tonight at 21:00 to lock the balcony door", true, true),
            ("A06", "ricordami alle 09:00 di chiamare il veterinario", true, true),
            ("A07", "avvisami alle 18:30 che la lavatrice è finita", true, true),
            ("A08", "promemoria per domani alle 07:00: ritirare il pacco in posta", true, true),
            ("A09", "mi ricordi alle 16:00 di firmare il foglio in segreteria", true, true),
            ("A10", "husk at ringe banken klokken 09:00", true, false),
            ("A11", "påmind mig om at vride tøj kl. 18:00", true, false),
            ("A12", "tilføj en påmindelse om at mødet med Anna er kl. 10:00", false, false),
            ("A13", "remind me at 09:00 and at 18:00 to take the blood pressure tablets", true, true),
            ("A14", "remember to call Mum, her number is in the first entry, at 18:00", true, true),
            ("A15", "schedule a reminder at 09:00 to call the dentist and then at 18:00 to take the pills", true, true),
            ("A16", r#"remind me at 09:00 to read "The Midnight Library" before bed"#, true, true),
            ("A17", "ricordami alle 09:00 di pagare il bollettino delle poste, grazie mille", true, true),
            ("A18", "add a reminder: the plumber, Tuesday at 09:00", true, true),
            ("A19", "could you remind me at 09:00 to sign the parcel", true, true),
            ("A20", "remind me tomorrow morning at 08:15, or whenever the first train leaves, to be on the platform", true, true),
            ("A21", "set a reminder for the meeting with Luca at 09:00 on Friday", true, true),
            ("A22", "husk at sende mailen til Karen kl. 09:00 i morgen tidlig", true, false),
            ("A23", "påmind mig klokken 09:00 og igen klokken 18:00 om at tage pillerne", true, false),
            ("A24", "promemoria alle 09:00 per la bolletta e alle 18:00 per la spazzatura", true, true),
            ("A25", "the same as always: remind me at 09:00 to take the tablets", true, true),
            ("A26", "remind me - no, make it 09:30 - to call the plumber", true, true),
            ("A27", "there is no reminder yet, so add one at 09:00 for the stand-up", true, true),
            ("A28", "please, please remind me at 22:00 to turn off the oven", true, true),
            ("A29", "avvisami domani alle 07:30 che ho il volo e aggiungi anche un promemoria alle 22:00 per le valigie", true, true),
            ("A30", "remind me to take out the trash", true, true),
            ("A31", "add to my reminders: at 15:00 the parking meter runs out", true, true),
            ("A32", "make a reminder at 09:00 for the stand-up", true, true),
            ("A33", "I need a reminder at 09:00 to take the bread out of the oven", true, true),
            ("A34", "create a reminder for the 12th at 09:00 to renew the passport", true, true),
            ("A35", "don't forget to remind me at 09:00 about the car inspection", true, true),
            ("A36", "ricordami di portare via la spazzatura stasera", true, true),
            ("A37", r#"set a reminder to call the number Anna saved as "the dentist" at 09:00"#, true, true),
            ("A38", "promemoria alle 18:00: portare la moto in officina e poi passare dal ferramenta", true, true),
            ("A39", "at 09:00, remind me.", true, true),
            ("A40", "please remind me at 09:00 tomorrow to hand in the report, and thank you", true, true),
            ("A41", "husk at hente pakken på posthuset kl. 09:00 i morgen", true, false),
            ("A42", "remind me at 09:00 to call Anna, and at 09:30 to call Luca, and at 10:00 to call Mum", true, true),
            ("A43", "add a reminder on my phone at 09:00 telling me to drink water every hour", true, true),
            ("A44", "set a reminder at 09:00 for the 10:00 meeting", true, true),
            ("A45", "avvisami quando il sole tramonta e metti un promemoria alle 21:00", true, true),
            ("A46", "remind me, I beg you, at 09:00 to wish Aunt Elide good morning", true, true),
            ("A47", "create a reminder for the flight at 06:00 and one for the hotel at 15:00", true, true),
            ("A48", "promemoria alle 09:00: non dimenticare le chiavi nel cassetto", true, true),
            ("A49", "remind me at 09:00 (and not at 09:30) to log the weight", true, true),
            ("A50", "husk at ringe til lægen, når kontoret åbner kl. 08:00", true, false),
            ("B01", "no, don't remind me at 09:00, I already wrote it down", false, true),
            ("B02", "I already set a reminder at 09:00 for the vet", false, true),
            ("B03", "did I set a reminder at 09:00 for the vet?", true, true),
            ("B04", "what reminders do I have at 09:00?", false, true),
            ("B05", "move the reminder from 09:00 to 11:00", false, false),
            ("B06", "cancel the reminder at 09:00 for the dentist", false, true),
            ("B07", "delete the promemoria alle 09:00", false, true),
            ("B08", "I already reminded you about that at 09:00", true, true),
            ("B09", "the reminder at 09:00 went off but I did not hear it", false, false),
            ("B10", "Luca wrote: remind me at 09:00 to stretch", false, true),
            ("B11", "the plumber called while you were out", false, false),
            ("B12", "what time did the meeting start?", false, false),
            ("B13", "I fixed the build, deployed it and closed the ticket at 09:00", false, false),
            ("B14", "at 09:00 I was still asleep, remember?", false, true),
            ("B15", "do you have a reminder for me at 09:00?", true, true),
            ("B16", "change the reminder to 09:30", false, false),
            ("B17", "push the 09:00 reminder to tomorrow", false, false),
            ("B18", "clear my reminders for the morning", false, false),
            ("B19", "remove the appointment from my calendar at 09:00", false, true),
            ("B20", "add the tire change to the list of jobs I finished", false, false),
            ("B21", "ho già controllato i promemoria", false, false),
            ("B22", "alle 09:00 c'era un traffico terribile", true, true),
            ("B23", "chi ha messo un promemoria alle 09:00?", false, true),
            ("B24", "non ricordarmi niente alle 09:00", false, true),
            ("B25", "basta promemoria, grazie", false, false),
            ("B26", "the reminder for 09:00 is wrong, it should be the other meeting", false, false),
            ("B27", "yesterday at 09:00 I told you to forget it", false, true),
            ("B28", "how many reminders do I have?", false, false),
            ("B29", "list what is on my calendar for tomorrow", false, false),
            ("B30", "I finished the report an hour ago", false, false),
            ("B31", "the meeting at 09:00 was cancelled, so there is nothing to do", false, false),
            ("B32", "puoi mostrarmi i promemoria di oggi?", false, false),
            ("B33", "ho messo un promemoria alle 09:00 ieri", false, true),
            ("B34", "ti ho già chiamato alle 09:00, non serve", false, false),
            ("B35", "flyt mødet til kl. 11:00", false, false),
            ("B36", "slet påmindelsen om tandlægen", false, false),
            ("B37", "hvad har jeg på programmet kl. 09:00?", false, false),
            ("B38", "den påmindelse kl. 09:00 virkede ikke", false, false),
            ("B39", "jeg huskede at ringe til banken i morges", false, false),
            ("B40", "thanks for the reminder earlier today", false, false),
            ("B41", "grazie per avermelo ricordato", false, false),
            ("B42", "no promemoria, ho già fatto tutto", false, false),
            ("B43", "l'appuntamento alle 09:00 è saltato", true, true),
            ("B44", "the stand-up at 09:00 ran long again", true, true),
            ("B45", "I said the reminder at 09:00 was useless", false, false),
            ("B46", "who reminded you at 09:00?", false, true),
            ("B47", "at 09:00 the tickets were already gone", false, true),
            ("B48", "let's skip the reminder for tomorrow", false, false),
            ("B49", "she said remind me at 09:00 to stretch is how she puts it", false, true),
            ("B50", "the deploy at 09:00 happened on its own, nothing to add", false, false),
        ] {
            assert_eq!(
                looks_like_reminder_request(t),
                here,
                "review 8 §4(b) {id}: {t:?} — here {}, trunk {}",
                if here { "arms" } else { "refuses" },
                if trunk { "arms" } else { "refuses" }
            );
        }
    }
    /// TC-C044 review 2 N4: the review's two tables — its 53 messages and its 77 more — as one table
    /// of 130 rows carrying the decision each row must get: `looks_like_reminder_request`, the switch
    /// every finding of this round moves. The expected value is the review's tip column — the tree's own
    /// answer for its 53 — with its fourteen finding rows changed: the six lost real requests (B22,
    /// B56-B60) read true again, and the four turns N2 armed (B29, B37, B61, B62) and the four
    /// move-or-cancel requests (B63-B66) read false. Unlike the corpus sweep this table can fail for the
    /// shapes of this round: four of its rows are past the 80-unit cap, and 24 carry a `?`, 14 of them
    /// requests that must keep the reminder whatever follows it. Four rows are pinned to the tree's
    /// answer rather than the review's and say so where they sit: two where the port left out the event
    /// veto (B30, B31), two that the port itself calls unreproducible (B41, B74).
    ///
    /// Round 4 moved rows of it to the reviewer's side, because review 3 §4's Table B is the rule the lead
    /// landed and no row of it may arm: B11 and B12 to the list reading (finding 4), B34 to the refusal
    /// (finding 5), and B10, B18, B26, B50 and B51 to the report filter and the question opener, each with
    /// its reason on the row.
    #[test]
    fn the_two_review_tables_keep_the_decision_each_row_must_get() {
        const ROWS: &[(&str, bool)] = &[
            (r"remind me at 08:00 to call the dentist", true), // 1
            (r"remind me at 08:00 to call the dentist?", true), // 2
            (r"set a reminder at 09:00 for the invoice", true), // 3
            (r"can you remind me at 20:00 to lock the door?", true), // 4
            (r"ricordami alle 18:30 di chiamare la mamma", true), // 5
            (r"mi ricordi alle 09:00 di firmare il foglio", true), // 6
            (r"avvisami alle 07:00 che il corriere passa", true), // 7
            (r"mandami un promemoria alle 10:00 per la bolletta", true), // 8
            (r"promemoria per domani alle 17 di chiamare", true), // 9
            (r"Timer 20 minutes", true),                       // 10
            (r"remind me in 2 hours to stretch", true),        // 11
            (r"tra 20 minuti di spegnere il forno", true),     // 12
            (r"after 2 days pay the bill", true),              // 13
            (r"remind me every monday at 09:00 to log weight", true), // 14
            (r"ricordami domani alle 9 di pagare l'affitto", true), // 15
            (r"alle 18:30", true),                             // 16
            (r"at 08:00 the pills", true),                     // 17
            (r"alle 18:30 in palestra", true),                 // 18
            (r"alle 09:00 chiamare il dentista?", true),       // 19
            (r"at 7:30 gym", true),                            // 20
            (r"alle 21:30 di fare la doccia", true),           // 21
            (r"call the dentist at 09:00", true),              // 22
            (r"mum at 15:30 school pickup", true),             // 23
            (r"2026-08-28 — call mum", true),                  // 24
            (r"28 August 2026 — pay the rent", true),          // 25
            (r"is that the post you shared on iOS at 13:51 today?", false), // 26
            (r"the model card he shared on iOS at 13:51 today", false), // 27
            (r"il post che ha condiviso alle 13:51", false),   // 28
            (r"ha pubblicato il post alle 13:51", false),      // 29
            (r"han skrev det at 13:51 i dag", false),          // 30
            (r"hun var her at 17:30", false),                  // 31
            (r"che cosa è successo alle 18:00", false),        // 32
            (r"did the post go out at 13:51", false),          // 33
            (r"puoi ricordarmi alle 18:00 di pagare la bolletta?", true), // 34
            (r"when you get a chance, call the plumber at 09:00", true), // 35
            (r"when the shop opens at 09:00, buy the stamps", true), // 36
            (r"come da accordi, pagare le bollette alle 18:00", true), // 37
            (r"quanto prima, comprare il pane alle 10:00", true), // 38
            (r"how about we leave at 07:30 tomorrow", true),   // 39
            (r"Anna ha il dentista alle 17:00", true),         // 40
            (r"Giulia ha scuola alle 08:00", true),            // 41
            (r"kan du huske at ringe til tandlægen at 17:00?", true), // 42
            (r"quando puoi, paga il bollo alle 18:00", true),  // 43
            (r"post the news at 18:00?", false),               // 44
            (r"pubblica la news alle 18:00?", false),          // 45
            (r"controlla lo stato del server alle 09:00?", false), // 46
            (r"scrivi sul foglio le ore alle 19:00?", false),  // 47
            (r"husk at ringe tandlægen at 17:00", true),       // 48
            (r"hvad har jeg i kalenderen kl 09:00 i morgen", false), // 49
            (r"påmind mig om at ringe kl 09:00", true),        // 50
            (r"alle 08:00 mød Lise", true),                    // 51
            (r"is the licence MIT-NC at 13:51", true),         // 52
            (r"at 12:30 on 6 november?", true),                // 53
            (r"remind me to take the pills tonight", true),    // B1
            (r"remind me at 07:15 to move the car", true),     // B2
            (r"put the pills on my calendar for friday at 09:00", true), // B3
            (r"add the dentist to my calendar at 8:30 tomorrow", false), // B4
            (
                r"add lunch with Marco to my calendar tomorrow at 1pm",
                false,
            ), // B5
            (r"schedule a call to my calendar at 23:59", true), // B6
            (r"did you post the update at 09:00?", false),     // B7
            (r"the report went out at 11:20 today", true),     // B8
            (r"what was the number you quoted at 14:00", false), // B9
            // B10 (Table B row 11): *arrived* and *left* are past around a clock time, and the report
            // filter had no word for either until this round.
            (r"he arrived at 22:00 but left again", false), // B10
            (r"can you see the reminders at 09:00 today", false), // B11
            (r"list my reminders for tomorrow at 10:00", false), // B12
            (r"when does the shop close at 18:00", false),  // B13
            (r"at 06:00", true),                            // B14
            (r"2026-11-03 — renew the passport", true),     // B15
            (r"post the release notes at 18:00", true),     // B16
            (r"the meeting moved to 09:00 friday", false),  // B17
            // B18 (Table B row 31): `who … set` opens a question, and the verb list had no form of *set*.
            (r"who set the alarm at 05:30", false), // B18
            (r"I need a reminder at 09:00 to sign the paper", true), // B19
            (r"could you check whether it went out at 10:00", true), // B20
            (r"ricordami alle 18:00 di pagare la bolletta", true), // B21
            (r"mi puoi ricordare alle 07:30 di chiudere la porta?", true), // B22
            (
                r"potresti ricordarmi alle 9:00 di prendere le chiavi?",
                true,
            ), // B23
            (r"ricordati alle 18:00 di spegnere il forno", true), // B24
            (r"alle 08:00 prendere le chiavi", true), // B25
            // B26 (Table B row 21): `cosa succede` asks what happens, and *succede* was not in the list
            // that closes the opener. `il corriere passa alle 11:00` below is the same verb with no
            // question word in front of it, and keeps its reminder.
            (r"cosa succede alle 09:00 oggi", false), // B26
            (r"hai già mandato il pacco alle 16:00?", false), // B27
            (r"il corriere passa alle 11:00", true),  // B28
            (
                r"aggiungi in calendario la revisione dell'auto venerdì alle 17:30 e fammi un grafico delle spese del mese",
                false,
            ), // B29
            // B30 and B31: the review's port decided these by the clock branch and the calendar
            // arm. An event word with a day is the veto above every arm, and `calendar.rs` is in
            // no commit of this branch, so both answer false here as they do on trunk: the
            // appointment goes to the calendar, which is where an appointment belongs.
            (r"metti la dentista in agenda per giovedì alle 15:00", false), // B30
            (
                r"aggiungi il dentista al calendario alle 9:30 di venerdì",
                false,
            ), // B31
            (r"inserisci la pausa nel calendario alle 15:00", true),        // B32
            (
                r"aggiungi in calendario di portare il cane dal veterinario alle 19:00",
                true,
            ), // B33
            // B34: a refusal. Round 3 pinned this `true` inside the test whose name promises the guards;
            // review 3 finding 5 calls the row out and the lead landed the opposite expectation, so the
            // entry the message turns down is no longer armed (see `a_turn_that_refuses_the_entry_arms_nothing`).
            (r"non aggiungere niente al calendario alle 8:00", false), // B34
            (r"promemoria alle 9:00 pagare l'affitto", true),          // B35
            (r"quale promemoria hai per le 9:00", false),              // B36
            (r"quali promemoria ho alle 9:00", false),                 // B37
            (r"grazie per il promemoria delle 07:00", false),          // B38
            (
                r"il promemoria che mi hai dato alle 10:00 era sbagliato, puoi rifarlo",
                false,
            ), // B39
            (
                r"ho bisogno di un promemoria per le 08:30 di prendere la medicina",
                true,
            ), // B40
            // B41: the review says its port cannot see parse_relative, and reads the row as no rule.
            // The tree reads it as the timer it is, through looks_like_timer — the same arm
            // `Timer 20 minutes` is pinned on.
            (r"tra un'ora chiudi la finestra", true), // B41
            (r"husk at ringe tandlægen at 17:00", true), // B42
            (r"påmind mig om at ringe kl 09:00", true), // B43
            (r"sæt tandlæge i kalenderen kl. 9.30 i morgen", false), // B44
            (r"husk at jeg skal have møde kl 10:00", true), // B45
            (r"han sendte det kl 09:00 i går", false), // B46
            (r"kan du huske at hente pakker i morgen kl 15:00?", true), // B47
            (
                r"fjern mødet fra kalenderen og husk at ringe bagefter",
                true,
            ), // B48
            (r"did the fix land at 11:20", false),    // B49
            // B50, B51 (Table B rows 29, 30): the same class as B10 — *shipped* and *failed* are past
            // around the hour, and the filter had neither word.
            (r"it shipped at 09:00 without me", false), // B50
            (r"the build failed at 04:00 last night", false), // B51
            (r"he said the docs are at 09:00 version", false), // B52
            (r"ricorda di chiamare l'idraulico alle 10:00", true), // B53
            (r"ricordami di chiamare il veterinario", true), // B54
            (
                r"aggiungi in calendario la cena con Anna sabato alle 20:00 e preparami un riepilogo della settimana con tutti i numeri che ti ho chiesto ieri sera",
                false,
            ), // B55
            (r"potresti ricordare alle 20:00 di spegnere tutto?", true), // B56
            (r"puoi ricordare al tecnico di passare alle 09:00?", true), // B57
            (r"mi può ricordare alle 11:00 di firmare?", true), // B58
            (r"add a reminder at 09:00 to log the weight?", true), // B59
            (r"crea un reminder alle 07:00?", true),    // B60
            (
                r"grazie per il promemoria di ieri, ma quello che mi hai mandato alle 22:00 non era corretto: la visita era spostata, quindi non serve più nulla per quella sera",
                false,
            ), // B61
            (
                r"metti in calendario la revisione della caldaia venerdì alle 17:30 e poi preparami una bozza del messaggio da mandare al tecnico per confermare l'orario",
                false,
            ), // B62
            (r"sposta il dentista in calendario alle 9:30", false), // B63
            (r"sposta il promemoria alle 10:00", false), // B64
            (r"rimanda il promemoria alle 10:00", false), // B65
            (r"modify the reminder at 10:00 to 11:00", false), // B66
            (
                r"aggiungi in calendario la revisione dell'auto venerdì",
                false,
            ), // B67
            (r"ricordami domani", true),                // B68
            (r"metti in agenda il dentista", false),    // B69
            (r"hai messo il dentista in calendario alle 9:30?", false), // B70
            (r"sposta l'appuntamento in calendario alle 9:30, ok?", false), // B71
            (
                r"aggiungi in calendario la cena che ho prenotato alle 20:00",
                false,
            ), // B72
            (r"il mio compleanno è il 30/10 alle 18:00", false), // B73
            // B74: the review flags this row as one its port cannot decide. It is the dated-time
            // veto, trunk's own code, and it answers false whatever the year.
            (r"6 november at 12:30", false),                // B74
            (r"Mentor session 6 november at 12:30", false), // B75
            (
                r"il volo per Barcellona parte alle 09:00, me lo dici?",
                false,
            ), // B76
            (r"poko didn't post the news, retry at 08:00", true), // B77
        ];
        let mut wrong = Vec::new();
        for (text, want) in ROWS {
            let got = looks_like_reminder_request(text);
            if got != *want {
                wrong.push(format!("{text:?}: wanted {want}, got {got}"));
            }
        }
        assert_eq!(ROWS.len(), 130, "the review's 53 rows plus its 77");
        assert!(
            wrong.is_empty(),
            "{} rows differ:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }

    #[test]
    fn travel_complex_and_recall() {
        assert!(looks_like_travel_info("voli per Roma a dicembre"));
        assert!(!looks_like_travel_info("real estate prices"));
        assert!(looks_like_travel_info("quest'estate vado in Italia"));
        assert!(explicit_recall("ti ricordi cosa avevamo deciso?"));
        let s = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        assert!(!looks_like_complex("che bella giornata oggi", &s));
        assert!(looks_like_complex("ricordami alle 18:00 di uscire", &s));
        assert!(looks_like_complex("genera un'immagine di un gatto", &s));
        assert!(looks_like_code_project("fix the lucina build bug"));
        assert!(looks_like_social_post(
            "pubblica sul canale telegram la news"
        ));
    }

    #[test]
    fn social_post_requests() {
        for text in [
            "pubblica sul canale telegram la news",
            "pubblica la notizia",
            "puoi pubblicare la news?",
            "pubblicalo adesso",
            "publish this",
            "post this on telegram",
            "post this",
            "posta su telegram la news",
            "scrivi un post su telegram",
            "crea un post",
            "write a post about the launch",
            "manda la news sul canale",
            "mandalo sul canale",
            "send the news to the channel",
            "announce it on telegram",
            "add the card image",
            "allega la foto al post",
        ] {
            assert!(looks_like_social_post(text), "{text}");
        }
    }

    #[test]
    fn social_post_ignores_words_that_only_contain_post() {
        for text in [
            "tutto a posto, grazie",
            "mi dai una risposta veloce?",
            "che ne pensi di questa proposta?",
            "domani vado in posta",
            "ho prenotato un posto al ristorante",
            "ogni cavo è composto da w segmenti e la risposta è 0",
            "scrivi una risposta",
            "crea una proposta",
            "invia la posta",
            "la biblioteca pubblica è chiusa",
            "il post di ieri era bello",
            "manda subito, è immediato",
            "che tempo fa domani?",
        ] {
            assert!(!looks_like_social_post(text), "{text}");
        }
        let s = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        let c = crate::tier0::classify_tier0("tutto a posto, grazie", "", &s).unwrap();
        assert_eq!(c.intent, "chat");
    }

    /// TC-C044 review 3 §4, as the lead landed it: the review's two tables, every row verbatim, in one
    /// table that can fail. Table A is the sentence that must arm an entry, with the hour the review writes
    /// beside it and whether the store parser reads that hour out of the sentence; Table B is the sentence
    /// that must not arm one, and no row of it does.
    ///
    /// Four rows of Table A are not armed by the narrow form and are asserted for what they are:
    /// `gør en påmindelse om mødet kl 08:30` (row 7) names its hour with `kl`, which is no clock term, and
    /// its word for a reminder sits inside the imperative the arm cannot reach, so it arms nothing, is
    /// undecided, and is listed in the round's report. Rows 22 and 23 are decided by `looks_like_timer`,
    /// which reads the live clock — the review declines to claim them from the device and so does this
    /// table, which claims only that the duration is what answers.
    ///
    /// The hour column is the tree's measurement, not the review's: row 16, `remind me to log the weight at
    /// 09:00`, is written by the review as read, and `AT_TIME_1` (`parser.rs:84`) is anchored to the ask and
    /// will not reach an hour that comes after the thing to do. The rows where the two disagree are listed
    /// in the report.
    #[test]
    fn the_two_tables_of_review_three_are_one_table_that_can_fail() {
        let o = ParseOptions {
            tz: chrono_tz::Europe::Rome,
            default_hour: 9,
            default_minute: 0,
            now: Utc::now(),
        };
        let settings = Settings {
            fast_chat: true,
            ..Settings::default()
        };
        // Table A: (the sentence, the hour the entry must carry, whether the parser reads it).
        const ARMED: &[(&str, &str, bool)] = &[
            ("ricordami alle 07:30 di chiudere la porta", "07:30", true),
            (
                "potresti ricordare alle 20:00 di spegnere tutto?",
                "20:00",
                false,
            ),
            ("add a reminder at 09:00 to log the weight?", "09:00", false),
            ("crea un reminder alle 07:00?", "07:00", false),
            (
                "mi puoi ricordare alle 07:30 di chiudere la porta?",
                "07:30",
                false,
            ),
            ("husk at ringe tandlægen at 17:00", "17:00", false),
            (
                "avvisami alle 12:15 che la lavatrice è pronta",
                "12:15",
                true,
            ),
            ("set a reminder at 22:45 to take the pills", "22:45", true),
            (
                "aggiungi in calendario dentista domani alle 9:30 e cosa c è in lista?",
                "09:30",
                false,
            ),
            (
                "metti in calendario la revisione della caldaia venerdì alle 17:30",
                "17:30",
                false,
            ),
            (
                "put the pills on my calendar for friday at 09:00",
                "09:00",
                false,
            ),
            ("schedule a call to my calendar at 23:59", "23:59", false),
            ("mind mig om aflevere rapporten at 16:00", "16:00", false),
            ("promemoria alle 18:30 per la bolletta", "18:30", false),
            ("remind me to log the weight at 09:00", "09:00", false),
            ("mi ricorda alle 08:00 che devo firmare", "08:00", false),
            ("alle 09:00 chiamare il dentista?", "09:00", true),
            ("husk at jeg skal have møde kl 10:00", "10:00", false),
            (
                "kan du huske at hente pakker i morgen kl 15:00?",
                "15:00",
                false,
            ),
            (
                "fjern mødet fra kalenderen og husk at ringe bagefter",
                "",
                false,
            ),
            ("at 16:00 change the battery", "16:00", true),
            ("alle 09:00 flyt vaskemaskinen", "09:00", true),
            ("at 18:00 remove the cage from the oven", "18:00", true),
        ];
        assert_eq!(ARMED.len() + 3, 26, "Table A has 26 rows");
        for (t, hour, reads) in ARMED {
            assert!(looks_like_reminder_request(t), "Table A: {t} must arm");
            match lucina_store::parser::parse_at_time(t, &o) {
                Ok(p) => {
                    assert!(
                        reads,
                        "Table A: {t} must not read an hour, and it read {}",
                        p.due_at_iso()
                    );
                    let local = p.due_at.with_timezone(&chrono_tz::Europe::Rome);
                    assert_eq!(local.format("%H:%M").to_string(), *hour, "Table A: {t}");
                }
                Err(e) => assert!(
                    !reads,
                    "Table A: {t} must give the hour {hour}, and the parser said {e}"
                ),
            }
        }
        // The two wall-clock rows: the decision is the duration parser's, and it reads the live clock.
        for t in [
            "in 20 minuti dimmi di spegnere il forno",
            "tra un'ora chiudi la finestra",
        ] {
            assert!(
                looks_like_timer(t),
                "Table A: {t} is decided by the duration"
            );
            assert!(looks_like_reminder_request(t), "Table A: {t} must arm");
        }
        // The row the narrow form does not cover: it arms nothing and tier-0 does not schedule it, so the
        // owner gets the classifier's answer and never an entry set without his ask.
        let undecided = "gør en påmindelse om mødet kl 08:30";
        assert!(!names_a_reminder(undecided), "Table A: {undecided}");
        assert!(
            !looks_like_reminder_request(undecided),
            "Table A: {undecided}"
        );
        assert_ne!(
            crate::tier0::classify_tier0(undecided, "", &settings)
                .map(|c| c.intent)
                .as_deref(),
            Some("schedule_reminder"),
            "Table A: {undecided} must not be armed by the pattern path"
        );
        // Table B: no row arms.
        const REFUSED: &[&str] = &[
            "quale promemoria hai per le 9:00",
            "can you see the reminders at 09:00 today",
            "list my reminders for tomorrow at 10:00",
            "ci sono promemoria alle 16:00?",
            "quali promemoria ho alle 9:00",
            "sposta il promemoria alle 10:00",
            "rimanda il promemoria alle 10:00",
            "modify the reminder at 10:00 to 11:00",
            "sposta il dentista in calendario alle 9:30",
            "sposta l'appuntamento in calendario alle 9:30, ok?",
            "he arrived at 22:00 but left again",
            "il volo per Barcellona parte alle 09:00, me lo dici?",
            "han skrev det at 13:51 i dag",
            "the model card he shared on iOS at 13:51 today",
            "is that the post you shared on iOS at 13:51 today?",
            "post the news at 18:00?",
            "pubblica la news alle 18:00?",
            "controlla lo stato del server alle 09:00?",
            "scrivi sul foglio le ore alle 19:00?",
            "quando passa il corriere alle 11:00",
            "cosa succede alle 09:00 oggi",
            "he said the docs are at 09:00 version",
            "grazie per il promemoria delle 07:00",
            "grazie per il promemoria per le 08:00, ma quello che c'era scritto sopra era un altro lavoro e non l'ho fatto",
            "non aggiungere niente al calendario alle 8:00",
            "devo ricordare alle 09:00 quello che hai detto?",
            "ho scritto solo ricordare alle 09:00 sul biglietto",
            "mi ha detto di ricordare alle 18:00 la scadenza",
            "it shipped at 09:00 without me",
            "the build failed at 04:00 last night",
            "who set the alarm at 05:30",
            "alle 09:00 ho già controllato",
        ];
        assert_eq!(REFUSED.len(), 32, "Table B has 32 rows");
        for t in REFUSED {
            assert!(!looks_like_reminder_request(t), "Table B: {t} must not arm");
            assert!(
                !names_a_reminder(t),
                "Table B: {t} names no reminder the guards let through"
            );
            assert_ne!(
                crate::tier0::classify_tier0(t, "", &settings)
                    .map(|c| c.intent)
                    .as_deref(),
                Some("schedule_reminder"),
                "Table B: {t} must not be armed by the pattern path"
            );
        }
    }
}
