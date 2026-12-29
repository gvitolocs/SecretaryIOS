//! When a parcel is "near" the owner, and how often it is checked. Pure: no IO, no clock reads.

use chrono::{DateTime, NaiveDate};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

/// A parcel's stage, as the scraper names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Pending,
    Registered,
    Accepted,
    InTransit,
    OutForDelivery,
    Delivered,
    Customs,
    FailedAttempt,
    ReadyForPickup,
    Returned,
    Exception,
    Unknown,
}

impl Stage {
    pub fn parse(s: &str) -> Stage {
        match s.trim() {
            "pending" => Stage::Pending,
            "registered" => Stage::Registered,
            "accepted" => Stage::Accepted,
            "in_transit" => Stage::InTransit,
            "out_for_delivery" => Stage::OutForDelivery,
            "delivered" => Stage::Delivered,
            "customs" => Stage::Customs,
            "failed_attempt" => Stage::FailedAttempt,
            "ready_for_pickup" => Stage::ReadyForPickup,
            "returned" => Stage::Returned,
            "exception" => Stage::Exception,
            _ => Stage::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Pending => "pending",
            Stage::Registered => "registered",
            Stage::Accepted => "accepted",
            Stage::InTransit => "in_transit",
            Stage::OutForDelivery => "out_for_delivery",
            Stage::Delivered => "delivered",
            Stage::Customs => "customs",
            Stage::FailedAttempt => "failed_attempt",
            Stage::ReadyForPickup => "ready_for_pickup",
            Stage::Returned => "returned",
            Stage::Exception => "exception",
            Stage::Unknown => "unknown",
        }
    }

    /// Delivered or on its way back: nothing more to follow.
    pub fn is_final(self) -> bool {
        matches!(self, Stage::Delivered | Stage::Returned)
    }
}

/// One scan in a parcel's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub time: Option<String>,
    pub description: String,
    pub location: Option<String>,
    pub stage: Stage,
}

/// What the carrier last said about a parcel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub carrier: String,
    pub stage: Stage,
    pub text: Option<String>,
    pub last_update: Option<String>,
    pub expected_delivery: Option<String>,
    /// The location of the newest event.
    pub location: Option<String>,
    pub destination_country: Option<String>,
    /// The scans, newest first, at most [`MAX_EVENTS`]. Lists saved before events were kept load empty.
    #[serde(default)]
    pub events: Vec<Event>,
}

/// The longest history kept per parcel.
pub const MAX_EVENTS: usize = 50;

/// The longest silence from the carrier that still earns an hourly look (days). Past this the parcel
/// is not "near" whatever its stage says: it drops back to the daily digest until the carrier speaks, or
/// names today as its delivery day. A hand-off that stopped reporting used to stay hourly for the whole
/// retention window (45 days).
pub const NEAR_STALE_DAYS: i64 = 7;

/// Where the owner lives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Home {
    pub city: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cadence {
    Hourly,
    Daily,
    Stopped,
}

/// The date of an `expected_delivery`: an RFC 3339 instant is read in `tz`, anything else by its
/// leading `YYYY-MM-DD`.
pub fn expected_date(s: &str, tz: Tz) -> Option<NaiveDate> {
    let s = s.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.with_timezone(&tz).date_naive());
    }
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

/// `word` occurs in `haystack` as a whole word, ignoring case: nothing alphanumeric on either side, so
/// "red" is not found inside "ordered".
pub fn has_word(haystack: &str, word: &str) -> bool {
    let (hay, word) = (haystack.to_lowercase(), word.trim().to_lowercase());
    if word.is_empty() {
        return false;
    }
    hay.match_indices(&word).any(|(i, m)| {
        let before = hay[..i].chars().next_back();
        let after = hay[i + m.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// The parcel is close enough to the owner to be worth an hourly look.
pub fn near_destination(s: &Status, today: NaiveDate, tz: Tz, home: &Home) -> bool {
    if matches!(s.stage, Stage::Delivered | Stage::Returned) {
        return false;
    }
    // A promise for today outranks the carrier's silence: the day he is waiting for the parcel is the
    // day it is worth following every hour, whatever its stage said days ago.
    if s.expected_delivery
        .as_deref()
        .and_then(|e| expected_date(e, tz))
        == Some(today)
    {
        return true;
    }
    // A carrier that stopped reporting is not "near" whatever its stage says: silence past
    // [`NEAR_STALE_DAYS`] days drops the parcel back to the daily digest, so a stuck hand-off is not
    // polled hourly for weeks.
    if last_update_stale(s, today, tz) {
        return false;
    }
    match s.stage {
        Stage::OutForDelivery | Stage::ReadyForPickup | Stage::FailedAttempt => true,
        Stage::InTransit => match (home.city.as_deref(), s.location.as_deref()) {
            (Some(city), Some(loc)) => has_word(loc, city),
            _ => false,
        },
        _ => false,
    }
}

/// The carrier has said nothing about the parcel for more than [`NEAR_STALE_DAYS`] days. No parseable
/// `last_update` is not stale (freshness unknown: keep following it closely).
fn last_update_stale(s: &Status, today: NaiveDate, tz: Tz) -> bool {
    s.last_update
        .as_deref()
        .and_then(|u| expected_date(u, tz))
        .is_some_and(|d| (today - d).num_days() > NEAR_STALE_DAYS)
}

pub fn cadence(status: Option<&Status>, today: NaiveDate, tz: Tz, home: &Home) -> Cadence {
    match status {
        Some(s) if s.stage.is_final() => Cadence::Stopped,
        Some(s) if near_destination(s, today, tz, home) => Cadence::Hourly,
        _ => Cadence::Daily,
    }
}

/// Stage, text or last update differ (no old status: changed).
pub fn changed(old: Option<&Status>, new: &Status) -> bool {
    old.is_none_or(|o| {
        o.stage != new.stage || o.text != new.text || o.last_update != new.last_update
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::Europe::Copenhagen;

    fn status_at(stage: Stage, last_update: &str) -> Status {
        Status {
            carrier: "postnord".into(),
            stage,
            text: Some("at the pickup point".into()),
            last_update: Some(last_update.into()),
            expected_delivery: None,
            location: None,
            destination_country: None,
            events: Vec::new(),
        }
    }

    fn cadence_at(s: &Status, today: NaiveDate) -> Cadence {
        cadence(Some(s), today, Copenhagen, &Home::default())
    }

    // A parcel the carrier reported on days ago is no longer worth an hourly look: it drops to the
    // daily digest. The ORLEN hand-off to Vinted stuck on Hourly (2026-12-10, seen 2026-12-28).
    #[test]
    fn a_ready_for_pickup_parcel_de_escalates_once_its_word_is_stale() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        let fresh = status_at(Stage::ReadyForPickup, "2026-12-25T09:00:00Z");
        assert_eq!(cadence_at(&fresh, today), Cadence::Hourly);

        let stale = status_at(Stage::ReadyForPickup, "2026-12-10T18:00:00Z");
        assert!(!near_destination(
            &stale,
            today,
            Copenhagen,
            &Home::default()
        ));
        assert_eq!(cadence_at(&stale, today), Cadence::Daily);

        let on_the_bound = status_at(Stage::ReadyForPickup, "2026-12-21T09:00:00Z");
        assert_eq!(cadence_at(&on_the_bound, today), Cadence::Hourly);
    }

    // The day the carrier promised is the one that matters: silence from the feed does not get to
    // de-escalate the parcel that is due today. The same silence with no promise for today does.
    #[test]
    fn the_promised_day_outranks_the_carriers_silence() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        let quiet = Status {
            expected_delivery: Some("2026-12-28".into()),
            ..status_at(Stage::ReadyForPickup, "2026-12-01T09:00:00Z")
        };
        assert!(near_destination(
            &quiet,
            today,
            Copenhagen,
            &Home::default()
        ));
        assert_eq!(cadence_at(&quiet, today), Cadence::Hourly);

        let promised_later = Status {
            expected_delivery: Some("2026-12-30".into()),
            ..quiet
        };
        assert_eq!(cadence_at(&promised_later, today), Cadence::Daily);
    }

    // A parcel still moving that went quiet (or carries no parseable time) is followed as before:
    // only a silence past the window takes the hourly look away.
    #[test]
    fn no_parseable_last_update_is_not_stale() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        let none = status_at(Stage::OutForDelivery, "");
        assert!(near_destination(&none, today, Copenhagen, &Home::default()));
        let mut s = status_at(Stage::ReadyForPickup, "sometime");
        s.last_update = None;
        assert!(near_destination(&s, today, Copenhagen, &Home::default()));
    }
}
