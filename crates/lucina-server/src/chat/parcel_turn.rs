//! "Track this 3UW1S8IAAKA23", "dov'è il mio pacco?": the owner gives a tracking number, or asks
//! which parcels are being followed. Lucina detects the carrier herself ([`lucina_parcels`]), no
//! model call. A turn Jev routed to `parcel_track` gets here. The owner's own turns only; a
//! self-test session looks parcels up but writes nothing.

use chrono::Utc;
use lucina_parcels::{policy::has_word, text, Added, ParcelState, Service, Stage, TrackError};
use lucina_store::timeline::Meta;

use super::{Finish, Turn};

pub const ACTION: &str = "parcel_track";
/// A Jev route below this goes on to the normal turn.
const ROUTE_MIN: f64 = 0.6;
/// A listing refreshes at most this many parcels, and only ones last checked this long ago.
const LIST_REFRESH_MAX: usize = 5;
const LIST_REFRESH_MINUTES: i64 = 30;
const SELFTEST_NOTE: &str = " (self-test: not saved)";
/// A label word this short can still name a parcel ("bag", "shoes"); shorter is an article or a prefix.
const MIN_LABEL_WORD_CHARS: usize = 3;
/// Words too ordinary to point at one parcel, whatever a label happens to contain.
const LABEL_STOPWORDS: &[&str] = &[
    "the", "and", "for", "per", "del", "con", "my", "this", "that",
];
/// A change asked of the tracked set, in the words that name only that change.
const STOP_WORDS: &[&str] = &[
    "stop", "cancel", "remove", "untrack", "mute", "pause", "forget", "delete",
];

/// What the deterministic parcel turn made of the turn.
///
/// A `Finish` is passed by value through every route of the turn already, so boxing it for this one arm
/// would only add a `*` where the outcome is read.
#[allow(clippy::large_enum_variant)]
pub(super) enum Outcome {
    /// The turn is answered here, in full.
    Handled(Finish),
    /// The turn is about one parcel of the tracked set — a status, or a change to it — and this path only
    /// ever adds a number or lists them all: the real tool loop acts on it.
    NeedsToolLoop,
    /// Not this path's turn at all: it never routed here, it is not the owner's own, the route was unsure,
    /// or the tracker and its scraper are not answering. The planner answers it as before.
    NotHandled,
}

pub(super) async fn try_turn(t: &Turn<'_>, routed_intent: &str, confidence: f64) -> Outcome {
    let Some(svc) = t.st.tool_env.parcels.clone() else {
        return Outcome::NotHandled;
    };
    if t.guarded
        || t.mcp.is_some()
        || !t.surface.is_owner()
        || routed_intent != ACTION
        || confidence < ROUTE_MIN
    {
        return Outcome::NotHandled;
    }
    let selftest = crate::selftest::is_session(&t.session);
    // The scraper down: the normal turn answers. A tracker that cannot be reached is not a reason to
    // start a tool loop whose tools would call the same dead one.
    let Ok(detection) = svc.scraper.detect(&t.message).await else {
        return Outcome::NotHandled;
    };
    let (reply, marker) = match detection.found() {
        Some(number) => {
            let added = svc
                .add(
                    number,
                    detection.sure_carrier(),
                    None,
                    Utc::now(),
                    !selftest,
                )
                .await;
            let mut reply = add_reply(&svc, &added);
            if selftest {
                reply.push_str(SELFTEST_NOTE);
            }
            (reply, format!("[parcel {}]", added.parcel.id))
        }
        None => {
            // No new tracking number. A turn that names one of the parcels he already follows is
            // about THAT parcel — its status, or a change to it (stop, remove, mute) — and this turn
            // only ever adds a number or lists them all, so a per-parcel ask belongs to the tool loop,
            // which acts on live ground truth (`crate::context::parcels_block`, the `parcel` tool)
            // instead of a reply that only describes. A turn that names none of them, and asks for no
            // change, is the plain "which am I tracking?" and stays here. A self-test session stays here
            // too: it looks parcels up and never reaches the loop that changes one.
            let tracked = svc.store.list();
            if !selftest && needs_tool_loop(&tracked, &t.message) {
                tracing::info!("parcel turn left for the tool loop");
                return Outcome::NeedsToolLoop;
            }
            (
                list_reply(&svc, !selftest).await,
                "[parcels listed]".to_owned(),
            )
        }
    };
    tracing::info!(selftest, "parcel turn");
    Outcome::Handled(Finish::reply(reply, ACTION).with(marker, Some(Meta::kind("parcel_turn"))))
}

/// Must this turn go to the tool loop? Either it names one of the parcels being followed, or it asks a
/// change of the tracked set; with nothing active to point at or stop, it is the plain listing.
pub(super) fn needs_tool_loop(parcels: &[lucina_parcels::Parcel], message: &str) -> bool {
    references_tracked_parcel(parcels, message) || asks_to_stop_tracking(parcels, message)
}

/// Does the message name one of the parcels being followed — by its id, its tracking number, or a word
/// of the owner's own label for it? Compared against the live list (ground truth of what is tracked),
/// never a fixed word list: a per-parcel ask points at something real in the list, a general "where are
/// my parcels" points at nothing in particular.
///
/// A label word counts as a whole word only, and only when it says something: "red" names "Red shoes" in
/// "where is my red shoe?", it does not name a parcel in "where are my ordered parcels".
pub(super) fn references_tracked_parcel(parcels: &[lucina_parcels::Parcel], message: &str) -> bool {
    let hay = message.to_lowercase();
    parcels
        .iter()
        .filter(|p| p.state == ParcelState::Active)
        .any(|p| {
            let number = p.number.to_lowercase();
            let by_id = !p.id.is_empty() && hay.contains(&p.id.to_lowercase());
            let by_number = !number.is_empty() && hay.contains(&number);
            let by_label = p
                .label
                .iter()
                .flat_map(|l| l.split(|c: char| !c.is_alphanumeric()))
                .any(|w| {
                    w.chars().count() >= MIN_LABEL_WORD_CHARS
                        && !LABEL_STOPWORDS.contains(&w.to_lowercase().as_str())
                        && has_word(message, w)
                });
            by_id || by_number || by_label
        })
}

/// A change asked of the tracked set without spelling a name: "stop tracking my parcel", "mute that
/// shipping". Only with something active to change, and only once the scraper found no new number in the
/// message — that is what leaves a stop as the one thing such a sentence can ask for here.
fn asks_to_stop_tracking(parcels: &[lucina_parcels::Parcel], message: &str) -> bool {
    parcels.iter().any(|p| p.state == ParcelState::Active)
        && STOP_WORDS.iter().any(|w| has_word(message, w))
}

fn add_reply(svc: &Service, added: &Added) -> String {
    let name = text::name(&added.parcel);
    match &added.lookup {
        Ok(s) if s.stage.is_final() => {
            let what = if s.stage == Stage::Returned { "is being returned to the sender" } else { "has been delivered" };
            format!("{name} {what}: {}. Nothing more to follow.", text::status_line(s, svc.cfg.tz))
        }
        Ok(s) if !added.created => format!("I'm already tracking {name}: {}.", text::status_line(s, svc.cfg.tz)),
        Ok(s) => format!(
            "Tracking {name}: {}. I'll check it every day and send one morning update, and every hour once it's close to you.",
            text::status_line(s, svc.cfg.tz)
        ),
        Err(TrackError::InputRequired(field)) => {
            format!("Saved {name}, but the carrier needs the {field} before it will show this parcel. I can't follow it until then.")
        }
        Err(TrackError::NotFound) => format!("Saved {name}; the carrier has no record of it yet, I'll keep checking."),
        Err(TrackError::Invalid) => format!("The carrier doesn't accept {} as a tracking number, so I didn't save it.", added.parcel.number),
        Err(TrackError::Unavailable(_)) => format!("Saved {name}; I couldn't reach the carrier just now, I'll keep checking."),
    }
}

async fn list_reply(svc: &Service, refresh: bool) -> String {
    let now = Utc::now();
    let active = |svc: &Service| -> Vec<_> {
        svc.store
            .list()
            .into_iter()
            .filter(|p| p.state == ParcelState::Active)
            .collect()
    };
    if refresh {
        let stale = chrono::Duration::minutes(LIST_REFRESH_MINUTES);
        for p in active(svc)
            .iter()
            .filter(|p| p.last_checked.is_none_or(|c| now - c > stale))
            .take(LIST_REFRESH_MAX)
        {
            let _ = svc.refresh(p, now).await;
        }
    }
    let parcels = active(svc);
    if parcels.is_empty() {
        return "I'm not tracking any parcel. Send me a tracking number and I'll follow it."
            .to_owned();
    }
    let lines: Vec<String> = parcels
        .iter()
        .map(|p| match (&p.status, &p.last_error) {
            (Some(s), _) => format!("• {}: {}", text::name(p), text::status_line(s, svc.cfg.tz)),
            (None, Some(e)) => format!("• {}: {e}", text::name(p)),
            (None, None) => format!("• {}: no status yet", text::name(p)),
        })
        .collect();
    format!(
        "I'm tracking {} parcel{}:\n{}",
        parcels.len(),
        if parcels.len() == 1 { "" } else { "s" },
        lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucina_parcels::{Parcel, ParcelState};

    fn parcel(id: &str, number: &str, label: Option<&str>, state: ParcelState) -> Parcel {
        Parcel {
            id: id.into(),
            number: number.into(),
            carrier: None,
            label: label.map(str::to_owned),
            added_at: Utc::now(),
            state,
            status: None,
            last_checked: None,
            last_change: None,
            last_error: None,
            final_sent: false,
        }
    }

    #[test]
    fn a_number_or_label_names_the_parcel_it_points_at() {
        let tracked = [
            parcel(
                "pc-1",
                "3UW1S8IAAKA23",
                Some("Red shoes"),
                ParcelState::Active,
            ),
            parcel("pc-2", "JJ000000000DK", None, ParcelState::Active),
        ];
        // A specific parcel is named (a change or a per-parcel ask): this turn is not a listing.
        assert!(references_tracked_parcel(
            &tracked,
            "stop updating me on the red shoes"
        ));
        assert!(references_tracked_parcel(
            &tracked,
            "where is 3uw1s8iaaka23?"
        ));
        assert!(references_tracked_parcel(&tracked, "remove pc-2"));
    }

    #[test]
    fn a_plain_listing_names_no_particular_parcel() {
        let tracked = [parcel(
            "pc-1",
            "3UW1S8IAAKA23",
            Some("Red shoes"),
            ParcelState::Active,
        )];
        // "which am I tracking?" points at the whole set, not one entry: it stays the fast listing.
        assert!(!references_tracked_parcel(
            &tracked,
            "which parcels are you tracking?"
        ));
        assert!(!references_tracked_parcel(
            &tracked,
            "any news on my packages?"
        ));
    }

    #[test]
    fn a_stopped_parcel_is_not_referenced() {
        let tracked = [parcel(
            "pc-1",
            "3UW1S8IAAKA23",
            Some("Red shoes"),
            ParcelState::Stopped,
        )];
        // Only what is live now can be pointed at; a stopped number does not make a per-parcel ask.
        assert!(!references_tracked_parcel(
            &tracked,
            "the red shoes 3UW1S8IAAKA23"
        ));
    }

    // A label word is matched whole: a parcel labelled "Red shoes" is not named by an "ordered" that
    // merely holds those three letters, or the listing fast path would be gone for that owner.
    #[test]
    fn an_ordinary_word_inside_another_word_names_no_parcel() {
        let tracked = [parcel(
            "pc-1",
            "3UW1S8IAAKA23",
            Some("Red shoes"),
            ParcelState::Active,
        )];
        assert!(!needs_tool_loop(&tracked, "where are my ordered parcels?"));
        assert!(!needs_tool_loop(
            &tracked,
            "the delivered ones, where are they?"
        ));
        assert!(needs_tool_loop(&tracked, "where is my red shoe?"));
    }

    // A change asked of the tracked set needs the loop even when it spells no name — and a stopped
    // parcel leaves nothing to change, so the listing stays.
    #[test]
    fn a_stop_asked_of_the_tracked_set_leaves_for_the_loop() {
        let tracked = [parcel(
            "pc-1",
            "3UW1S8IAAKA23",
            Some("Red shoes"),
            ParcelState::Active,
        )];
        assert!(needs_tool_loop(&tracked, "stop tracking that parcel"));
        assert!(needs_tool_loop(
            &tracked,
            "stop updating me on that shipping"
        ));
        assert!(
            !references_tracked_parcel(&tracked, "stop tracking that parcel"),
            "no label word, no number: the stop itself is what routes it"
        );
        let stopped = [parcel(
            "pc-1",
            "3UW1S8IAAKA23",
            Some("Red shoes"),
            ParcelState::Stopped,
        )];
        assert!(!needs_tool_loop(&stopped, "stop tracking that parcel"));
        assert!(!needs_tool_loop(&[], "stop tracking that parcel"));
    }
}
