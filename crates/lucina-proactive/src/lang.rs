//! The owner's reply language and the few fixed strings of an outreach: button
//! labels and template fallbacks.
//!
//! Owner rule (2026-11-02): everything addressed to him is English, or Danish
//! when he writes Danish, never Italian. The language is chosen by the one
//! chooser [`ReplyLang::pick`] in `lucina-intent` (there is no second detector
//! here); an Italian message is answered in English, and every fixed string in
//! this file is typed by [`ReplyLang`], which has no Italian variant, so an
//! Italian output arm cannot be written.

pub use lucina_intent::lang::ReplyLang;

use crate::model::Action;

/// The three feedback buttons on every outreach.
pub fn feedback_actions(lang: ReplyLang) -> Vec<Action> {
    let labels = match lang {
        ReplyLang::Da => ["Nyttigt", "Ikke nu", "Stop med det"],
        ReplyLang::En => ["Useful", "Not now", "Stop these"],
    };
    ["useful", "not_now", "stop"]
        .into_iter()
        .zip(labels)
        .map(|(id, label)| Action {
            id: id.into(),
            label: label.into(),
            route: None,
            feedback: true,
        })
        .collect()
}

/// A content button that opens a note in the app.
pub fn open_note_action(lang: ReplyLang, slug: &str) -> Action {
    Action {
        id: "open_note".into(),
        label: match lang {
            ReplyLang::Da => "Åbn noten",
            ReplyLang::En => "Open the note",
        }
        .into(),
        route: Some(format!("/notes/{slug}")),
        feedback: false,
    }
}

pub fn open_calendar_action(lang: ReplyLang) -> Action {
    Action {
        id: "open_calendar".into(),
        label: match lang {
            ReplyLang::Da => "Kalender",
            ReplyLang::En => "Calendar",
        }
        .into(),
        route: Some("/calendar".into()),
        feedback: false,
    }
}

pub fn telegram_button(lang: ReplyLang) -> &'static str {
    match lang {
        ReplyLang::Da => "Åbn i Secretary",
        ReplyLang::En => "Open in Secretary",
    }
}

pub fn pulse_title(lang: ReplyLang) -> &'static str {
    match lang {
        ReplyLang::Da => "Dagens puls",
        ReplyLang::En => "Daily Pulse",
    }
}

pub fn pulse_headers(lang: ReplyLang) -> [&'static str; 3] {
    match lang {
        ReplyLang::Da => ["I dag", "Klaret", "Hold øje med"],
        ReplyLang::En => ["Today", "Done", "Keep an eye on"],
    }
}

pub fn notify_title(lang: ReplyLang) -> &'static str {
    match lang {
        ReplyLang::Da => "Lucina skriver",
        ReplyLang::En => "Lucina reached out",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_italian_message_is_answered_in_english_and_danish_in_danish() {
        let none: [&'static str; 0] = [];
        // Italian is understood by the one chooser, never answered in Italian.
        assert_eq!(
            ReplyLang::pick("Di cosa stai parlando?", &none, ReplyLang::En),
            ReplyLang::En
        );
        assert_eq!(
            ReplyLang::pick("hvad har jeg i kalenderen i morgen", &none, ReplyLang::En),
            ReplyLang::Da
        );
        assert_eq!(
            ReplyLang::pick(
                "can you check if the site is still down?",
                &none,
                ReplyLang::En
            ),
            ReplyLang::En
        );
        assert_eq!(feedback_actions(ReplyLang::En)[0].label, "Useful");
        assert_eq!(feedback_actions(ReplyLang::Da)[2].label, "Stop med det");
        assert!(feedback_actions(ReplyLang::En).iter().all(|a| a.feedback));
        assert_eq!(notify_title(ReplyLang::En), "Lucina reached out");
        assert_eq!(pulse_headers(ReplyLang::En)[0], "Today");
        assert_eq!(telegram_button(ReplyLang::En), "Open in Secretary");
    }

    #[test]
    fn the_fallback_follows_his_last_messages_then_the_settings() {
        // No message of its own: his recent messages decide, then the caller's
        // fallback (a ReplyLang, so it can never be Italian).
        assert_eq!(
            ReplyLang::pick("", &["Di cosa stai parlando?"], ReplyLang::En),
            ReplyLang::En
        );
        assert_eq!(
            ReplyLang::pick("", &["hvad har jeg i morgen"], ReplyLang::En),
            ReplyLang::Da
        );
        assert_eq!(ReplyLang::pick("", &none2(), ReplyLang::Da), ReplyLang::Da);
        // A config that says "it" reads as English.
        assert_eq!(ReplyLang::from_code("it"), ReplyLang::En);
    }

    fn none2() -> [&'static str; 0] {
        []
    }
}
