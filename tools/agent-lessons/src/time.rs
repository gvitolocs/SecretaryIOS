//! The clock of the nightly (LA-C085) — which it never reads.
//!
//! Every number here comes out of a record: `created` and `updated` of a lane status, `createdAt`
//! and `endedAt` of a job, `utc` of an id row. `agent-lessons` never asks the host what time it is
//! and never reads an environment value, so a second run over the same input writes the same bytes.
//! The day the report carries is the newest day in the corpus, or the day `--date` says.

/// Seconds before or after 1970-01-01T00:00:00Z.
pub type Secs = i64;

pub const SECS_PER_DAY: i64 = 86_400;
pub const SECS_PER_HOUR: i64 = 3_600;
pub const SECS_PER_MIN: i64 = 60;

/// Days from 1970-01-01 to `y-m-d`, for any year including the ones before the epoch
/// (Howard Hinnant's `days_from_civil`, which is valid over the whole range).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let shifted = if m <= 2 { y - 1 } else { y };
    let era_base = if shifted >= 0 { shifted } else { shifted - 399 };
    let era = era_base / 400;
    let yoe = shifted - era * 400; // [0, 399]
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// The inverse of [`days_from_civil`]: the civil date `z` days after 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let shifted = z + 719_468;
    let era_base = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    };
    let era = era_base / 146_097;
    let doe = shifted - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

fn leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap(y) => 29,
        2 => 28,
        _ => 0,
    }
}

fn digits(text: &str, at: usize, len: usize) -> Option<i64> {
    let slice = text.get(at..at + len)?;
    if !slice.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    slice.parse().ok()
}

/// An RFC 3339 timestamp as whole seconds: `2026-12-01T03:10:00Z`, with an optional fraction and
/// with `+01:00` as well as `Z`. A date alone is accepted at midnight. Anything else is `None`:
/// the nightly says "not recorded" rather than guessing a time.
pub fn parse_utc(text: &str) -> Option<Secs> {
    let text = text.trim();
    let (y, m, d) = parse_date(text.get(..10)?)?;
    let rest = &text[10..];
    if rest.is_empty() {
        return Some(days_from_civil(y, m, d) * SECS_PER_DAY);
    }
    if !matches!(rest.as_bytes()[0], b'T' | b't' | b' ') {
        return None;
    }
    let time = &rest[1..];
    if time.len() < 8 {
        return None;
    }
    let hh = digits(time, 0, 2)?;
    if &time[2..3] != ":" {
        return None;
    }
    let mm = digits(time, 3, 2)?;
    if &time[5..6] != ":" {
        return None;
    }
    let ss = digits(time, 6, 2)?;
    let mut at = 8;
    if time.get(at..at + 1) == Some(".") {
        let mut n = 1;
        while time
            .get(at + n..at + n + 1)
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()))
        {
            n += 1;
        }
        if n == 1 {
            return None;
        }
        at += n;
    }
    // The zone is never assumed. A writer that left it out is a record the nightly does not
    // read a time from, not a timestamp it silently moves by a few hours.
    let offset = match time.get(at..) {
        Some("Z") | Some("z") => 0,
        Some(rest) => {
            let sign = rest.as_bytes().first().copied()?;
            let sign = match sign {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let oh = digits(rest, 1, 2)?;
            let separator = rest.get(3..4)?;
            let (om, tail) = if separator == ":" {
                (digits(rest, 4, 2)?, rest.get(6..).unwrap_or(""))
            } else {
                (digits(rest, 3, 2)?, rest.get(5..).unwrap_or(""))
            };
            if !tail.is_empty() && !tail.starts_with(':') {
                return None;
            }
            sign * (oh * SECS_PER_HOUR + om * SECS_PER_MIN)
        }
        None => return None,
    };
    if m > 12 || d < 1 || d > days_in_month(y, m) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    Some(
        days_from_civil(y, m, d) * SECS_PER_DAY + hh * SECS_PER_HOUR + mm * SECS_PER_MIN + ss
            - offset,
    )
}

/// `YYYY-MM-DD` as a real calendar date: the month and the day have to exist.
pub fn parse_date(text: &str) -> Option<(i64, i64, i64)> {
    let y = digits(text, 0, 4)?;
    let m = digits(text, 5, 2)?;
    let d = digits(text, 8, 2)?;
    if text.len() != 10 || &text[4..5] != "-" || &text[7..8] != "-" {
        return None;
    }
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return None;
    }
    Some((y, m, d))
}

/// The day a timestamp falls on, as `YYYY-MM-DD`.
pub fn day_of(secs: Secs) -> String {
    let (y, m, d) = civil_from_days(secs.div_euclid(SECS_PER_DAY));
    format!("{y:04}-{m:02}-{d:02}")
}

/// A timestamp as `YYYY-MM-DD HH:MM` in UTC, what every time the report prints looks like.
pub fn stamp(secs: Secs) -> String {
    let days = secs.div_euclid(SECS_PER_DAY);
    let rest = secs.rem_euclid(SECS_PER_DAY);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rest / SECS_PER_HOUR,
        (rest % SECS_PER_HOUR) / SECS_PER_MIN
    )
}

/// Seconds from `from` to `to`. `None` when either is missing, and `None` when the record claims
/// time went backwards: a duration built on a clock skew would be a number the data does not give.
pub fn elapsed(from: Option<Secs>, to: Option<Secs>) -> Option<i64> {
    let (from, to) = (from?, to?);
    (to >= from).then_some(to - from)
}

/// A span of seconds the way a person reads it: `3d 04h`, `2h 18m`, `46m`, `12s`.
pub fn span(secs: i64) -> String {
    let sign = if secs < 0 { "-" } else { "" };
    let s = secs.abs();
    let d = s / SECS_PER_DAY;
    let h = (s % SECS_PER_DAY) / SECS_PER_HOUR;
    let m = (s % SECS_PER_HOUR) / SECS_PER_MIN;
    let out = match (d, h, m) {
        (0, 0, 0) => format!("{}s", s % SECS_PER_MIN),
        (0, 0, _) => format!("{m}m"),
        (0, _, _) => format!("{h}h {m:02}m"),
        _ => format!("{d}d {h:02}h"),
    };
    format!("{sign}{out}")
}

/// The day `days` before `date` (`YYYY-MM-DD`), which is how the report names the window it read.
pub fn days_before(date: &str, days: i64) -> Option<String> {
    let (y, m, d) = parse_date(date)?;
    let secs = days_from_civil(y, m, d) * SECS_PER_DAY - days * SECS_PER_DAY;
    Some(day_of(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_timestamps_land_on_known_seconds() {
        assert_eq!(parse_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_utc("2000-02-29T12:00:00Z"), Some(951_825_600));
        assert_eq!(parse_utc("2026-12-01T00:00:00Z"), Some(1_796_083_200));
        assert_eq!(
            parse_utc("2026-12-01T03:10:00Z"),
            Some(1_796_083_200 + 3 * SECS_PER_HOUR + 10 * SECS_PER_MIN)
        );
        // A day, an hour and a minute the same in +01:00 as in Zulu.
        assert_eq!(
            parse_utc("2026-12-01T04:10:00+01:00"),
            parse_utc("2026-12-01T03:10:00Z")
        );
        assert_eq!(
            parse_utc("2026-12-01T02:10:00-01:00"),
            parse_utc("2026-12-01T03:10:00Z")
        );
        // A fraction and a lower-case t and z are both what a writer may produce.
        assert_eq!(
            parse_utc("2026-12-01t03:10:00.250z"),
            parse_utc("2026-12-01T03:10:00Z")
        );
        assert_eq!(parse_utc("2026-12-01"), Some(1_796_083_200));
        assert_eq!(
            parse_utc(" 2026-12-01T03:10:00Z "),
            Some(1_796_083_200 + 11_400)
        );
        // A leap day that is not one, in a year that is not a leap year.
        assert_eq!(parse_utc("2025-02-29T00:00:00Z"), None);
        assert!(parse_utc("2024-02-29T00:00:00Z").is_some());
        // A time before noon UTC is still the same day.
        assert_eq!(day_of(1_796_083_200 - 1), "2026-11-30");
    }

    #[test]
    fn a_timestamp_that_is_not_one_reads_as_none() {
        for bad in [
            "",
            " ",
            "2026-13-01T00:00:00Z",
            "2026-12-32T00:00:00Z",
            "2026-12-01T24:00:00Z",
            "2026-12-01T23:60:00Z",
            "2026-12-01T23:00:61Z",
            "2026-12-01 3:10:00Z",
            "yesterday",
            "2026-12-01T03:10",
            "2026-12-01T03:10:00",
            "2026-12-01T03:10:00Q",
            "2026-12-01T03:10:00+1",
            "2026-12-01T03:10:00.Z",
            "0000-00-00T00:00:00Z",
            "2026-1-01T00:00:00Z",
            "26-12-01T00:00:00Z",
        ] {
            assert_eq!(parse_utc(bad), None, "read as a timestamp: {bad:?}");
        }
        // A bare Zulu time with no offset is not RFC 3339; the writers here always say Z.
        assert!(parse_utc("2026-12-01T03:10:00Z").is_some());
    }

    #[test]
    fn dates_that_do_not_exist_are_refused() {
        assert_eq!(parse_date("2026-12-01"), Some((2026, 12, 1)));
        assert_eq!(parse_date("2026-02-30"), None);
        assert_eq!(parse_date("2026-00-10"), None);
        assert_eq!(parse_date("2026-12-0"), None);
        assert_eq!(parse_date("2026/12/01"), None);
    }

    #[test]
    fn the_epoch_and_a_far_date_round_trip() {
        assert_eq!(day_of(0), "1970-01-01");
        assert_eq!(day_of(-1), "1969-12-31");
        assert_eq!(stamp(0), "1970-01-01 00:00 UTC");
        assert_eq!(stamp(1_796_083_200 + 11_400), "2026-12-01 03:10 UTC");
        // 2000 and 2100 are not the same about a leap year, and the round trip says so.
        let new_millennium = parse_utc("2000-03-01T00:00:00Z").expect("reads");
        assert_eq!(day_of(new_millennium), "2000-03-01");
        let not_leap = parse_utc("2100-03-01T00:00:00Z").expect("reads");
        assert_eq!(day_of(not_leap - SECS_PER_DAY), "2100-02-28");
    }

    #[test]
    fn elapsed_never_invents_a_negative_duration() {
        assert_eq!(elapsed(Some(100), Some(180)), Some(80));
        assert_eq!(elapsed(Some(180), Some(100)), None);
        assert_eq!(elapsed(Some(100), Some(100)), Some(0));
        assert_eq!(elapsed(None, Some(100)), None);
        assert_eq!(elapsed(Some(100), None), None);
    }

    #[test]
    fn a_span_reads_like_a_person_says_it() {
        assert_eq!(span(0), "0s");
        assert_eq!(span(59), "59s");
        assert_eq!(span(60), "1m");
        assert_eq!(span(2_760), "46m");
        assert_eq!(span(3_600), "1h 00m");
        assert_eq!(span(8_280), "2h 18m");
        assert_eq!(span(288_000), "3d 08h");
        assert_eq!(span(-8_280), "-2h 18m");
    }

    #[test]
    fn a_window_is_counted_in_whole_days() {
        assert_eq!(days_before("2026-12-01", 13).as_deref(), Some("2026-11-18"));
        assert_eq!(days_before("2026-01-01", 1).as_deref(), Some("2025-12-31"));
        assert_eq!(days_before("2024-03-01", 1).as_deref(), Some("2024-02-29"));
        assert_eq!(days_before("2026-12-01", 0).as_deref(), Some("2026-12-01"));
        assert_eq!(days_before("not a date", 1), None);
    }
}
