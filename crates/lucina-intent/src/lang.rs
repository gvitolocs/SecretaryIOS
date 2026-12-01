//! A small deterministic language detector for the owner's messages (English,
//! Italian, Danish). It scores function words, so one foreign word inside a
//! sentence ("You know what time is the meeting therese è teresa") does not
//! flip the result. No model call: the reply and plan prompts use it to pin
//! "Reply language: ..." to the latest message instead of the language of
//! earlier turns.
//!
//! Owner rule (2026-11-02): everything addressed to him is in English, or in
//! Danish when he writes Danish, never Italian. Italian is still detected (the
//! input must be understood), but [`Lang::reply`] maps it to English, so
//! [`language_line`] never pins Italian.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    It,
    Da,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::It => "it",
            Lang::Da => "da",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::It => "Italian",
            Lang::Da => "Danish",
        }
    }

    /// The language Lucina answers a message in this language with: Danish for
    /// Danish, English for English and for Italian (never Italian).
    pub fn reply(self) -> ReplyLang {
        ReplyLang::from_detected(self)
    }
}

/// The language Lucina answers the owner in: English, or Danish when he writes
/// Danish. There is deliberately no Italian variant — the owner is never
/// answered in Italian (owner rule 2026-11-02), so a template that takes this
/// type cannot write an Italian output arm. This is the one reply-language type
/// every surface uses; [`Lang`] stays the detector of the *input/content*
/// language (which may be Italian), and [`ReplyLang::from_detected`] /
/// [`Lang::reply`] are the only bridges from content to reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyLang {
    En,
    Da,
}

impl ReplyLang {
    /// The two reply languages, for exhaustive checks and tests.
    pub const ALL: [ReplyLang; 2] = [ReplyLang::En, ReplyLang::Da];

    pub fn code(self) -> &'static str {
        match self {
            ReplyLang::En => "en",
            ReplyLang::Da => "da",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ReplyLang::En => "English",
            ReplyLang::Da => "Danish",
        }
    }

    pub fn is_danish(self) -> bool {
        matches!(self, ReplyLang::Da)
    }

    /// A language tag read as a reply language: Danish only for `da`, English
    /// for everything else — so a config or setting that says `it` (or anything
    /// unknown, or empty) reads as English, never as Italian.
    pub fn from_code(tag: &str) -> ReplyLang {
        if tag.trim().eq_ignore_ascii_case("da") {
            ReplyLang::Da
        } else {
            ReplyLang::En
        }
    }

    /// The reply language for a detected input/content language: Danish stays
    /// Danish, English and Italian are answered in English.
    pub fn from_detected(l: Lang) -> ReplyLang {
        match l {
            Lang::Da => ReplyLang::Da,
            Lang::En | Lang::It => ReplyLang::En,
        }
    }

    /// The one reply-language chooser. Danish if the owner's own message is
    /// Danish, English otherwise (an English, Italian or unclear message). With
    /// no clear signal in the message, the newest of his recent messages that
    /// has a clear language decides — Danish only when that one is Danish. If
    /// none of them does, `fallback`: English everywhere the reply follows a
    /// message (the chat, notification and Telegram paths); a proactive composer
    /// may pass its own already-normalised [`ReplyLang`] (never Italian). Never
    /// the device locale or his location. `recent` is newest first.
    pub fn pick<S: AsRef<str>>(owner_text: &str, recent: &[S], fallback: ReplyLang) -> ReplyLang {
        detect(owner_text)
            .or_else(|| recent.iter().find_map(|t| detect(t.as_ref())))
            .map(ReplyLang::from_detected)
            .unwrap_or(fallback)
    }

    /// The prompt line that pins this reply language. By construction it is
    /// never Italian.
    pub fn language_line(self) -> String {
        format!(
            "Reply language: {n} — the owner's latest message is in {n}; earlier turns in other languages do not change this.",
            n = self.name()
        )
    }
}

/// The standing language rule for every prompt that produces text for the owner.
pub const OWNER_LANGUAGE_RULE: &str = "Language: everything you write to the owner (replies, plans, questions, cards, buttons, notifications, spoken text) is in English, or in Danish when he writes Danish. Never Italian, even when his message is in Italian. Italian input is still understood; Italian content (his notes, books, other people's messages) stays as it is.";

// Words that are shared between the languages (a, i, in, me, no, on, for, at,
// come, per, de, e) are left out on purpose.
const EN: &[&str] = &[
    "the",
    "you",
    "your",
    "what",
    "when",
    "where",
    "which",
    "who",
    "why",
    "how",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "have",
    "has",
    "had",
    "do",
    "does",
    "did",
    "don",
    "doesn",
    "didn",
    "can",
    "could",
    "will",
    "would",
    "should",
    "shall",
    "may",
    "might",
    "my",
    "mine",
    "we",
    "they",
    "he",
    "she",
    "it",
    "this",
    "that",
    "these",
    "those",
    "there",
    "here",
    "with",
    "from",
    "about",
    "into",
    "of",
    "to",
    "and",
    "or",
    "but",
    "not",
    "if",
    "then",
    "so",
    "please",
    "thanks",
    "thank",
    "yes",
    "know",
    "tell",
    "show",
    "give",
    "send",
    "check",
    "time",
    "meeting",
    "today",
    "tomorrow",
    "tonight",
    "yesterday",
    "now",
    "just",
    "also",
    "all",
    "any",
    "some",
    "more",
    "me",
    "its",
    "what's",
    "whats",
    "let",
    "make",
    "need",
    "want",
    "get",
    "go",
    "see",
    "look",
    "call",
    "open",
    "close",
    "tonight",
    "morning",
    "afternoon",
    "evening",
    "again",
    "already",
    "still",
    "very",
    "much",
    "many",
    "than",
    "because",
    "after",
    "before",
    "an",
    "am",
    "i'm",
    "im",
    "ive",
    "i've",
];

const IT: &[&str] = &[
    "il",
    "lo",
    "la",
    "le",
    "gli",
    "un",
    "uno",
    "una",
    "di",
    "del",
    "dello",
    "della",
    "dei",
    "degli",
    "delle",
    "dell",
    "da",
    "dal",
    "dalla",
    "nel",
    "nella",
    "nei",
    "nelle",
    "nell",
    "sul",
    "sulla",
    "al",
    "alla",
    "ai",
    "alle",
    "all",
    "che",
    "chi",
    "cosa",
    "come",
    "perché",
    "perche",
    "quando",
    "dove",
    "quale",
    "quali",
    "quanto",
    "quanti",
    "non",
    "è",
    "sono",
    "sei",
    "siamo",
    "siete",
    "ho",
    "hai",
    "ha",
    "abbiamo",
    "hanno",
    "ero",
    "era",
    "sarà",
    "sarebbe",
    "mi",
    "ti",
    "ci",
    "vi",
    "si",
    "io",
    "tu",
    "lui",
    "lei",
    "noi",
    "voi",
    "loro",
    "mio",
    "mia",
    "miei",
    "tuo",
    "tua",
    "suo",
    "sua",
    "questo",
    "questa",
    "questi",
    "queste",
    "quello",
    "quella",
    "per",
    "con",
    "su",
    "tra",
    "fra",
    "ma",
    "anche",
    "ancora",
    "già",
    "più",
    "molto",
    "poco",
    "tutto",
    "tutti",
    "niente",
    "nulla",
    "sì",
    "ciao",
    "grazie",
    "prego",
    "scusa",
    "scusami",
    "buongiorno",
    "buonasera",
    "oggi",
    "domani",
    "ieri",
    "stasera",
    "adesso",
    "ora",
    "subito",
    "stai",
    "sta",
    "stanno",
    "parlando",
    "parli",
    "dimmi",
    "fammi",
    "fai",
    "fare",
    "puoi",
    "puoi",
    "potresti",
    "vorrei",
    "voglio",
    "devo",
    "dobbiamo",
    "cancella",
    "annulla",
    "elimina",
    "aggiungi",
    "metti",
    "ricordami",
    "avvisami",
    "riunione",
    "appuntamento",
    "calendario",
    "spesa",
    "comprare",
    "compra",
    "comprami",
    "uova",
    "pane",
    "latte",
    "limoni",
    "dentista",
    "chiamare",
    "promemoria",
    "foto",
    "tre",
    "hanno",
    "comune",
    "integrale",
    "lista",
    "mangiare",
    "andare",
    "vado",
    "faccio",
];

const DA: &[&str] = &[
    "jeg",
    "du",
    "han",
    "hun",
    "vi",
    "i",
    "de",
    "det",
    "den",
    "en",
    "et",
    "er",
    "var",
    "har",
    "havde",
    "skal",
    "vil",
    "kan",
    "må",
    "ikke",
    "og",
    "eller",
    "men",
    "som",
    "hvad",
    "hvem",
    "hvor",
    "hvornår",
    "hvorfor",
    "hvordan",
    "hvilken",
    "hvilket",
    "min",
    "mit",
    "mine",
    "din",
    "dit",
    "dine",
    "vores",
    "til",
    "fra",
    "med",
    "på",
    "af",
    "om",
    "ud",
    "ind",
    "der",
    "her",
    "denne",
    "dette",
    "disse",
    "meget",
    "mere",
    "alle",
    "noget",
    "ingen",
    "også",
    "stadig",
    "nu",
    "lige",
    "bare",
    "tak",
    "hej",
    "godmorgen",
    "godnat",
    "ja",
    "nej",
    "kalenderen",
    "kalender",
    "morgen",
    "dag",
    "aften",
    "ugen",
    "mødet",
    "møde",
    "indkøb",
    "husk",
    "minde",
    "sig",
    "mig",
    "dig",
    "os",
    "kan",
    "gør",
    "gøre",
    "fortæl",
    "vis",
    "send",
    "slet",
    "tilføj",
];

fn tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    // Links and attachment markers are not the owner's words.
    text.split_whitespace()
        .filter(|w| !(w.contains("://") || w.starts_with("www.") || w.starts_with('📎')))
        .flat_map(|w| w.split(|c: char| !(c.is_alphabetic() || c == '\'')))
        .filter(|w| !w.is_empty())
        .flat_map(|w| {
            // Italian elision ("dell'ora", "l'altro"): score both halves; English
            // contractions keep the whole word ("what's").
            let lower = w.to_lowercase();
            let mut out = vec![lower.trim_matches('\'').to_owned()];
            if let Some((a, _)) = lower.split_once('\'') {
                out.push(a.to_owned());
            }
            out
        })
}

fn score(words: &[String], list: &[&str]) -> usize {
    words.iter().filter(|w| list.contains(&w.as_str())).count()
}

/// The language of `text`, or `None` when there is no clear winner (no
/// function words, or a tie). Letters that exist in one language only add to
/// its score (`æ ø å` Danish; `à ì ò ù` Italian).
pub fn detect(text: &str) -> Option<Lang> {
    let words: Vec<String> = tokens(text).collect();
    let en = score(&words, EN) as i32 * 2;
    let mut it = score(&words, IT) as i32 * 2;
    let mut da = score(&words, DA) as i32 * 2;
    for c in text.chars().flat_map(char::to_lowercase) {
        match c {
            'æ' | 'ø' | 'å' => da += 1,
            'à' | 'ì' | 'ò' | 'ù' => it += 1,
            _ => {}
        }
    }
    let mut ranked = [(Lang::En, en), (Lang::It, it), (Lang::Da, da)];
    ranked.sort_by_key(|(_, s)| std::cmp::Reverse(*s));
    let [(best, top), (_, second), _] = ranked;
    (top > 0 && top > second).then_some(best)
}

/// The prompt line that pins the reply language. An Italian message is
/// answered in English (see [`Lang::reply`]).
pub fn language_line(l: Lang) -> String {
    let r = l.reply();
    if r.name() == l.name() {
        format!(
            "Reply language: {n} — the owner's latest message is in {n}; earlier turns in other languages do not change this.",
            n = r.name()
        )
    } else {
        format!(
            "Reply language: {r} — the owner's latest message is in {m}, but he is answered in {r} only, never in {m}; earlier turns in other languages do not change this.",
            r = r.name(),
            m = l.name()
        )
    }
}

/// [`language_line`] for the language of `text` (`None` when it is not clear:
/// the generic rule applies).
pub fn reply_language_line(text: &str) -> Option<String> {
    detect(text).map(language_line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_owner_texts() {
        assert_eq!(
            detect("You know what time is the meeting therese è teresa"),
            Some(Lang::En)
        );
        assert_eq!(detect("Explode outlook in your sandbox"), Some(Lang::En));
        assert_eq!(detect("Cancella"), Some(Lang::It));
        assert_eq!(detect("Di cosa stai parlando?"), Some(Lang::It));
        assert_eq!(detect("hvad har jeg i kalenderen i morgen"), Some(Lang::Da));
    }

    #[test]
    fn more_cases() {
        assert_eq!(
            detect("Ho fatto la lavanderia, poi vado alla posta per il pacco"),
            Some(Lang::It)
        );
        assert_eq!(detect("what's on my calendar tomorrow?"), Some(Lang::En));
        assert_eq!(
            detect("Hvor er mødet i dag, og hvem kommer?"),
            Some(Lang::Da)
        );
        assert_eq!(detect("Cosa c'è sull'agenda di domani"), Some(Lang::It));
    }

    #[test]
    fn the_selftest_texts_that_came_back_in_danish_are_italian() {
        for t in [
            "[selftest] Comprare: latte, uova, pane integrale, 2 limoni",
            "[selftest] promemoria: chiamare il dentista domani alle 10",
            "[selftest] tre foto: cosa hanno in comune?",
        ] {
            assert_eq!(detect(t), Some(Lang::It), "{t}");
        }
    }

    #[test]
    fn links_are_not_words() {
        assert_eq!(
            detect("https://en.wikipedia.org/wiki/The_Little_Mermaid_(statue)"),
            None
        );
        assert_eq!(
            detect("cosa dice questo https://en.wikipedia.org/the/of/and"),
            Some(Lang::It)
        );
    }

    #[test]
    fn unclear_is_none() {
        assert_eq!(detect(""), None);
        assert_eq!(detect("ok"), None);
        assert_eq!(detect("📎 voice-20261028.aac"), None);
        assert_eq!(detect("12:30"), None);
    }

    #[test]
    fn an_italian_message_is_answered_in_english() {
        let l = reply_language_line("Di cosa stai parlando?").unwrap();
        assert!(l.starts_with("Reply language: English"), "{l}");
        assert!(l.contains("never in Italian"), "{l}");
        assert!(!l.contains("Reply language: Italian"));
        assert_eq!(Lang::It.reply(), ReplyLang::En);
        // Detection is unchanged: Italian input is still recognised.
        assert_eq!(detect("Di cosa stai parlando?"), Some(Lang::It));
        let da = reply_language_line("hvad har jeg i kalenderen i morgen").unwrap();
        assert!(da.starts_with("Reply language: Danish"), "{da}");
        let en = reply_language_line("what's on my calendar tomorrow?").unwrap();
        assert!(en.starts_with("Reply language: English"), "{en}");
        for l in [Lang::En, Lang::It, Lang::Da] {
            assert!(!language_line(l).starts_with("Reply language: Italian"));
        }
    }

    #[test]
    fn prompt_line() {
        let l = reply_language_line("Explode outlook in your sandbox").unwrap();
        assert!(l.starts_with("Reply language: English"));
        assert!(l.contains("earlier turns in other languages do not change this"));
        assert!(reply_language_line("12:30").is_none());
    }

    #[test]
    fn the_reply_language_type_has_no_italian_variant() {
        assert_eq!(ReplyLang::ALL, [ReplyLang::En, ReplyLang::Da]);
        // A language tag read as a reply language: only Danish wins, so a config
        // or setting that says "it" (or anything else) reads as English.
        assert_eq!(ReplyLang::from_code("it"), ReplyLang::En);
        assert_eq!(ReplyLang::from_code("en"), ReplyLang::En);
        assert_eq!(ReplyLang::from_code("da"), ReplyLang::Da);
        assert_eq!(ReplyLang::from_code("it-IT"), ReplyLang::En);
        assert_eq!(ReplyLang::from_code(""), ReplyLang::En);
        // No code produces an Italian reply, and the codes are only en/da.
        for tag in ["it", "IT", "it-IT", "en", "da", "de", "", " "] {
            assert!(!ReplyLang::from_code(tag)
                .language_line()
                .contains("Italian"));
        }
        for l in ReplyLang::ALL {
            assert!(matches!(l.code(), "en" | "da"), "{}", l.code());
            assert!(!l.name().contains("Italian"));
        }
    }

    #[test]
    fn one_chooser_answers_english_or_danish_from_the_message() {
        let none: [&str; 0] = [];
        // An Italian message gets an English reply.
        assert_eq!(
            ReplyLang::pick("Di cosa stai parlando?", &none, ReplyLang::En),
            ReplyLang::En
        );
        assert_eq!(
            ReplyLang::pick("Cancella la riunione di domani", &none, ReplyLang::En),
            ReplyLang::En
        );
        // A Danish message gets a Danish reply.
        assert_eq!(
            ReplyLang::pick("hvad har jeg i kalenderen i morgen", &none, ReplyLang::En),
            ReplyLang::Da
        );
        // An English message stays English.
        assert_eq!(
            ReplyLang::pick("what's on my calendar tomorrow?", &none, ReplyLang::En),
            ReplyLang::En
        );
        // No signal in the message: the recent messages decide, then English.
        assert_eq!(
            ReplyLang::pick("📎 photo.jpg", &["hvad har jeg i morgen"], ReplyLang::En),
            ReplyLang::Da
        );
        assert_eq!(
            ReplyLang::pick("📎 photo.jpg", &["Cancella la riunione"], ReplyLang::En),
            ReplyLang::En
        );
        assert_eq!(ReplyLang::pick("", &none, ReplyLang::En), ReplyLang::En);
        // With no message and no recent signal the caller's fallback wins, but a
        // clear message always beats it, and only Danish can pick Danish.
        assert_eq!(ReplyLang::pick("", &none, ReplyLang::Da), ReplyLang::Da);
        assert_eq!(
            ReplyLang::pick("hvad har jeg i morgen", &none, ReplyLang::En),
            ReplyLang::Da
        );
        assert_eq!(
            ReplyLang::pick("what's on tomorrow?", &none, ReplyLang::Da),
            ReplyLang::En
        );
        // An Italian fallback cannot survive: there is no Italian to return.
        assert_eq!(ReplyLang::from_code("it"), ReplyLang::En);
        // Every reply the chooser can produce is English or Danish, never Italian.
        assert!(matches!(
            ReplyLang::pick("Di cosa stai parlando?", &none, ReplyLang::En),
            ReplyLang::En | ReplyLang::Da
        ));
    }

    #[test]
    fn an_italian_grocery_name_stays_italian_inside_an_english_reply() {
        let none: [&'static str; 0] = [];
        // The item name is CONTENT: it is detected and kept as Italian.
        let content = "Latte integrale, uova, 2 limoni";
        assert_eq!(detect(content), Some(Lang::It), "content stays Italian");
        // The reply language for an Italian message (e.g. "buy …") is English.
        assert_eq!(
            ReplyLang::pick(
                "compra latte integrale, uova, 2 limoni",
                &none,
                ReplyLang::En
            ),
            ReplyLang::En
        );
        // The bridge keeps content Italian recognised while answering in English.
        assert_eq!(Lang::It.reply(), ReplyLang::En);
        // A template that takes ReplyLang cannot pin Italian: its line is English.
        assert!(!ReplyLang::pick("compra le uova", &none, ReplyLang::En)
            .language_line()
            .contains("Italian"));
    }

    #[test]
    fn no_italian_output_arm_in_the_reply_templates() {
        // Requirement: a new user-facing Italian arm in a migrated reply template
        // must fail this test. The type has no Italian variant (see
        // the_reply_language_type_has_no_italian_variant); on top of that we scan
        // the reply-template files we have migrated for an Italian output arm or
        // the Italian reply literals we removed. Italian *input* samples and the
        // stopword cue lists (content detection) are not matched here.
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("repo root");
        // Reply templates we migrated off Italian, each with the Italian output
        // arm (`"it" =>`) and the Italian reply literals it no longer produces.
        // Italian *input* samples and the shared stopword/cue lists (content
        // detection, not reply language) are deliberately not matched.
        let migrated: &[(&str, &[&str])] = &[
            (
                "crates/lucina-intent/src/computer_route.rs",
                &[
                    "\"it\" =>",
                    "(\"it\",",
                    "Ok, apro ",
                    "Ok, cerco questi numeri",
                    "un'occhiata — solo lettura",
                ],
            ),
            ("crates/lucina-proactive/src/lang.rs", &["\"it\" =>"]),
            (
                "crates/lucina-server/src/chat/callers_turn.rs",
                &[
                    "\"it\" =>",
                    "(\"it\",",
                    "Cerca online",
                    "Usa il tuo browser",
                    "Ecco cosa ne pensa Jev",
                    "consentito: non lo rifiuter",
                ],
            ),
            (
                "crates/lucina-server/src/telegram/mod.rs",
                &[
                    "Sono {persona}",
                    "troppo lungo",
                    "trascriverlo adesso",
                    "analizzarla adesso",
                    "gestire il documento",
                ],
            ),
            ("crates/lucina-server/src/chat.rs", &["Apri nel Drive"]),
            ("crates/lucina-memo/src/notify.rs", &["Memo pronto"]),
            (
                "crates/lucina-memo/src/meetings/publish.rs",
                &["Riunione pronta"],
            ),
            // The rest of the reply surfaces (run LA-R177, second reader): every
            // one of them answers in English or Danish, whatever the input.
            (
                "crates/lucina-intent/src/notes.rs",
                &[
                    "\"it\" =>",
                    "Fatto: ho salvato la nota",
                    "Le tue note",
                    "Cosa devo salvare",
                ],
            ),
            ("crates/lucina-intent/src/calendar.rs", &["\"it\" =>"]),
            (
                "crates/lucina-intent/src/calendar_event.rs",
                &["\"it\" =>", "(\"it\","],
            ),
            (
                "crates/lucina-server/src/agenda.rs",
                &[
                    "\"it\" =>",
                    "(\"it\",",
                    "=> \"Naviga\"",
                    "\"{n} mere\"",
                    "tutto il giorno",
                ],
            ),
            (
                "crates/lucina-intent/src/tasks.rs",
                &[
                    "\"it\" =>",
                    "Fatto: ho spostato",
                    "Aggiunta: ",
                    "Bravo! Segnato",
                    "Oggi hai ",
                ],
            ),
            (
                "crates/lucina-intent/src/game.rs",
                &["\"it\" =>", "Pokémon Rosso", "sto giocando"],
            ),
            (
                "crates/lucina-intent/src/outfit.rs",
                &["\"it\" =>", "ho messo ", "Come sto?"],
            ),
            (
                "crates/lucina-server/src/grocery_turn.rs",
                &["\"it\" =>", "Ho aggiunto ", "Lista della spesa"],
            ),
            (
                "crates/lucina-delegate/src/card.rs",
                &[
                    "\"it\" =>",
                    "(\"it\",",
                    "Ho chiesto a",
                    "risposta pronta",
                    "Perché:",
                ],
            ),
            ("crates/lucina-delegate/src/judge.rs", &["\"it\" =>"]),
            (
                "crates/lucina-delegate/src/engine.rs",
                &["\"it\" =>", "== \"it\"", "(\"it\","],
            ),
            (
                "crates/lucina-delegate/src/policy.rs",
                &["\"it\" =>", "(\"it\","],
            ),
            (
                "crates/lucina-server/src/owner_secrets.rs",
                &["\"it\" =>", "(\"it\","],
            ),
            ("crates/lucina-server/src/bridges.rs", &["\"it\" =>"]),
            (
                "crates/lucina-server/src/jev_yesno.rs",
                &[
                    "\"it\" =>",
                    "(\"it\",",
                    "Sì",
                    "quasi sicuro",
                    "Non ne sono sicura",
                    "Su una questione",
                ],
            ),
        ];
        for (rel, needles) in migrated {
            let text = std::fs::read_to_string(repo.join(rel))
                .unwrap_or_else(|e| panic!("reading {rel}: {e}"));
            for needle in *needles {
                assert!(
                    !text.contains(needle),
                    "{rel} still carries an Italian reply arm/literal {needle:?}"
                );
            }
        }
    }
}
