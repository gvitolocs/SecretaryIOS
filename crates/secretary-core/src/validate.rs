//! Input validation for everything the app sends before it reaches Lucina.
//!
//! The rules are deliberately small and strict: ids are opaque tokens from a
//! safe alphabet (so they can never smuggle a path segment), free text is
//! length-bounded and free of control characters, timestamps are RFC 3339,
//! dates are `YYYY-MM-DD`.

use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;

use crate::error::{Error, Result};

// Limits mirror Lucina's (docs/secretary-api.md in Lucina), so the app gets
// a 400 from us instead of a round trip.

/// Max characters of a chat message: Lucina's 12 000 plus room for the
/// `[via Lucina MCP, from <caller>] ` prefix Lucina MCP puts in front (Lucina
/// counts the text after it).
pub const MAX_MESSAGE_CHARS: usize = 12_100;
/// Max characters of reminder text / natural-language reminder input.
pub const MAX_TEXT_CHARS: usize = 500;
/// Max characters of a shopping `rawName` / `product`.
pub const MAX_SHOPPING_NAME_CHARS: usize = 200;
/// Max characters of an item object's name in one language.
pub const MAX_ITEM_NAME_CHARS: usize = 100;
/// Max characters of an item object's icon (one emoji, ZWJ sequences included).
pub const MAX_ICON_CHARS: usize = 16;
/// Languages of item object names and of `?lang=`.
pub const SHOPPING_LANGS: &[&str] = &["it", "en", "da"];
/// The alarms a monitor posts: `POST /v1/monitor/alarm` (secretary-server) and the line it asks
/// Lucina for (`POST /monitor/line`).
pub const ALARM_KINDS: &[&str] = &["fault", "over", "reminder", "test"];
/// Max characters of a monitor alarm's key ([`monitor_key_ok`]).
pub const MAX_MONITOR_KEY_CHARS: usize = 120;
/// Max length of a chat `sessionId` (`[A-Za-z0-9_-]`).
pub const MAX_SESSION_ID_LEN: usize = 64;
/// Max length of any id (job, reminder, shopping item, session, client message).
pub const MAX_ID_LEN: usize = 128;
/// Max length of a mail folder name.
pub const MAX_FOLDER_CHARS: usize = 64;
/// Max length of a mail message id, Graph ids being long opaque strings.
pub const MAX_MAIL_ID_CHARS: usize = 512;
/// Max length of a mail protocol or provider preset.
pub const MAX_PROTOCOL_CHARS: usize = 32;
/// Max length of the mail address of an account being registered.
pub const MAX_EMAIL_CHARS: usize = 200;
/// Max length of an app password or JMAP bearer token.
pub const MAX_SECRET_CHARS: usize = 4096;

fn invalid(field: &'static str, message: impl Into<String>) -> Error {
    Error::Invalid {
        field,
        message: message.into(),
    }
}

/// An opaque id: 1..=128 bytes of `[A-Za-z0-9_.:-]`, not `.` or `..`.
pub fn id(field: &'static str, s: &str) -> Result<()> {
    if s.is_empty() || s.len() > MAX_ID_LEN {
        return Err(invalid(
            field,
            format!("must be 1..={MAX_ID_LEN} characters"),
        ));
    }
    if s == "." || s == ".." {
        return Err(invalid(field, "must not be a dot segment"));
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    {
        return Err(invalid(field, "may only contain A-Z a-z 0-9 _ - . :"));
    }
    Ok(())
}

/// A monitor alarm's key: 1..=`MAX_MONITOR_KEY_CHARS` of `[a-z0-9._:-]`, and not a dot segment.
/// The one definition of the rule: `POST /v1/monitor/alarm` checks it, [`crate::client::Call::monitor_line`]
/// sends it under it and lucina-server's line write accepts it under it, so a key the route takes is
/// always a key its line can be written under.
pub fn monitor_key_ok(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= MAX_MONITOR_KEY_CHARS
        && s != "."
        && s != ".."
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b':' | b'-')
        })
}

/// [`monitor_key_ok`] as a validation error naming `field`.
pub fn monitor_key(field: &'static str, s: &str) -> Result<()> {
    if monitor_key_ok(s) {
        Ok(())
    } else {
        Err(invalid(
            field,
            format!(
                "must be 1..={MAX_MONITOR_KEY_CHARS} characters of a-z 0-9 . _ : - and not a dot segment"
            ),
        ))
    }
}

/// A chat session id: 1..=64 bytes of `[A-Za-z0-9_-]` (Lucina's rule).
pub fn session_id(field: &'static str, s: &str) -> Result<()> {
    if s.is_empty()
        || s.len() > MAX_SESSION_ID_LEN
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(invalid(
            field,
            format!("must be 1..={MAX_SESSION_ID_LEN} characters of A-Z a-z 0-9 _ -"),
        ));
    }
    Ok(())
}

/// A mail folder name: the mailbox words, nothing LuciMail could read as more
/// than a name. Lucina's `/mail/*` routes apply the same rule.
///
/// Letters are Unicode ones, since a mailbox is named in the language of the
/// mail program: an Outlook account writes junk mail as `Uønsket mail`, and a
/// rule that knew only ASCII would refuse the folder the phone was just given.
pub fn folder(field: &'static str, s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.chars().count() <= MAX_FOLDER_CHARS
        && !s.starts_with(['-', '.'])
        && !s.ends_with('/')
        && !s.contains("..")
        && !s.chars().any(char::is_control)
        && s.chars().all(|c| {
            c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ' ' | '[' | ']' | '&')
        });
    if ok {
        Ok(())
    } else {
        Err(invalid(
            field,
            format!("must be 1..={MAX_FOLDER_CHARS} characters of a folder name"),
        ))
    }
}

/// A mail message id: the uid an IMAP mailbox printed, or the opaque Microsoft
/// Graph id (`AAMkADJk…`) an Outlook or university one printed. One word, so
/// LuciMail can only be handed an id, never a second argument.
pub fn mail_id(field: &'static str, s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.chars().count() <= MAX_MAIL_ID_CHARS
        && !s.chars().any(|c| c.is_whitespace() || c.is_control());
    if ok {
        Ok(())
    } else {
        Err(invalid(
            field,
            format!("must be 1..={MAX_MAIL_ID_CHARS} characters of a message id"),
        ))
    }
}

/// A mail protocol or provider preset: one lowercase word `lucimail` can match,
/// of `[a-z0-9-]`, never starting or ending with a dash. Lucina's
/// `/mail/register/*` routes apply the same rule.
pub fn mail_protocol(field: &'static str, s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= MAX_PROTOCOL_CHARS
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(invalid(
            field,
            format!("must be 1..={MAX_PROTOCOL_CHARS} characters of a lowercase protocol name"),
        ))
    }
}

/// A mail address: one mailbox at one domain, no display name and no second
/// address. Lucina's own check is the same and a step stricter.
pub fn email(field: &'static str, s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= MAX_EMAIL_CHARS
        && s.matches('@').count() == 1
        && !s
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | ','))
        && s.split_once('@').is_some_and(|(_, host)| {
            !host.is_empty() && host.contains('.') && !host.starts_with('.') && !host.ends_with('.')
        });
    if ok {
        Ok(())
    } else {
        Err(invalid(
            field,
            format!("must be one mail address of at most {MAX_EMAIL_CHARS} characters"),
        ))
    }
}

/// The id of a registration that waits for the owner in the browser: the
/// alphabet of a session id, since it names one waiting run of the program.
pub fn registration_id(field: &'static str, s: &str) -> Result<()> {
    session_id(field, s)
}

/// The secret of a mail account: an app password or a JMAP bearer token. It
/// travels in a request body and nowhere else — not in a path, a query, an
/// argument or a log line — and is never quoted back in an error.
pub fn secret(field: &'static str, s: &str) -> Result<()> {
    if s.is_empty() {
        return Err(invalid(field, "must not be empty"));
    }
    if s.len() > MAX_SECRET_CHARS {
        return Err(invalid(
            field,
            format!("must be at most {MAX_SECRET_CHARS} characters"),
        ));
    }
    if s.chars().any(char::is_control) {
        return Err(invalid(field, "must not contain control characters"));
    }
    Ok(())
}

/// A shopping language: `it`, `en` or `da`.
pub fn lang(field: &'static str, s: &str) -> Result<()> {
    if SHOPPING_LANGS.contains(&s) {
        Ok(())
    } else {
        Err(invalid(
            field,
            format!("must be one of {}", SHOPPING_LANGS.join(", ")),
        ))
    }
}

/// An item icon: empty (clears it) or one short emoji (no letters, digits or spaces).
pub fn icon(field: &'static str, s: &str) -> Result<()> {
    if s.is_empty() {
        return Ok(());
    }
    if s.chars().count() > MAX_ICON_CHARS
        || s.chars()
            .any(|c| c.is_alphanumeric() || c.is_whitespace() || c.is_control())
    {
        return Err(invalid(field, "must be one emoji"));
    }
    Ok(())
}

/// A timeline item id a chat message replies to (`replyTo`): the same
/// alphabet and length as [`session_id`], `[A-Za-z0-9_-]{1,64}`.
pub fn timeline_ref(field: &'static str, s: &str) -> Result<()> {
    session_id(field, s)
}

/// Conversation key: lowercase kind, optionally a 1..=64 character token.
pub fn conversation(s: &str) -> Result<()> {
    let (kind, token) = s.split_once(':').map_or((s, None), |(k, t)| (k, Some(t)));
    if kind.is_empty() || !kind.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(invalid("conversation", "must have a lowercase kind"));
    }
    if let Some(token) = token {
        session_id("conversation", token)?;
    }
    Ok(())
}

/// Optional id: absent is fine, present must pass [`id`].
pub fn opt_id(field: &'static str, s: Option<&str>) -> Result<()> {
    s.map_or(Ok(()), |s| id(field, s))
}

/// Free text: not blank, at most `max` characters, no control characters
/// other than newline and tab.
pub fn text(field: &'static str, s: &str, max: usize) -> Result<()> {
    if s.trim().is_empty() {
        return Err(invalid(field, "must not be empty"));
    }
    if s.chars().count() > max {
        return Err(invalid(field, format!("must be at most {max} characters")));
    }
    if s.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(invalid(field, "must not contain control characters"));
    }
    Ok(())
}

/// An RFC 3339 timestamp with offset, e.g. `2026-10-22T09:00:00+02:00`.
pub fn timestamp(field: &'static str, s: &str) -> Result<()> {
    time::OffsetDateTime::parse(s, &Rfc3339)
        .map(|_| ())
        .map_err(|_| invalid(field, "must be an RFC 3339 timestamp with offset"))
}

/// A calendar date `YYYY-MM-DD`.
pub fn date(field: &'static str, s: &str) -> Result<()> {
    time::Date::parse(s, format_description!("[year]-[month]-[day]"))
        .map(|_| ())
        .map_err(|_| invalid(field, "must be a date YYYY-MM-DD"))
}

/// A boolean query flag: `0|1|true|false`, normalised to `0|1`.
pub fn flag(field: &'static str, s: &str) -> Result<&'static str> {
    match s {
        "0" | "false" => Ok("0"),
        "1" | "true" => Ok("1"),
        _ => Err(invalid(field, "must be 0 or 1")),
    }
}

/// Max page size of `GET /timeline`.
pub const MAX_TIMELINE_LIMIT: u32 = 200;

/// Longest `q` and page size of `GET /ops/search` (Lucina's ops record).
pub const MAX_OPS_QUERY_CHARS: usize = 500;
pub const MAX_OPS_SEARCH_LIMIT: u32 = 50;

/// Radius range of `GET /grocery/deals/map?radiusM=` (meters),
/// also enforced by the server route.
pub const DEALS_RADIUS_MIN: u32 = 500;
pub const DEALS_RADIUS_MAX: u32 = 15_000;

/// Client surfaces a chat message may come from. `voice` is the LucinaVoice speaker's shared
/// thread: only secretary-server's own voice pipeline sends it (`POST /v1/chat` refuses it from clients).
pub use crate::channel::CHAT_CHANNELS;

/// A decimal integer in `min..=max` (no sign, no leading `+`).
pub fn bounded_int(field: &'static str, s: &str, min: u32, max: u32) -> Result<u32> {
    let n = if !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse::<u32>().ok()
    } else {
        None
    };
    match n {
        Some(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(invalid(field, format!("must be an integer {min}..={max}"))),
    }
}

/// A chat channel: one of [`CHAT_CHANNELS`].
pub fn chat_channel(field: &'static str, s: &str) -> Result<()> {
    if CHAT_CHANNELS.contains(&s) {
        Ok(())
    } else {
        Err(invalid(
            field,
            format!("must be one of {}", CHAT_CHANNELS.join(", ")),
        ))
    }
}

// -- shopping v2 ----------------------------------------------------------

/// Max ops in one `POST /shopping/lists/{id}/ops` batch.
pub const MAX_OPS_PER_BATCH: usize = 200;
/// Max characters of a list name.
pub const MAX_LIST_NAME_CHARS: usize = 80;
/// Max characters of an item `spec` ("6, mature").
pub const MAX_SPEC_CHARS: usize = 200;
/// Max characters of a quantity `unit`.
pub const MAX_UNIT_CHARS: usize = 32;
/// Max quantity.
pub const MAX_QUANTITY: f64 = 100_000.0;
/// Max `reorder` position.
pub const MAX_POSITION: u32 = 100_000;
/// List themes.
pub const LIST_THEMES: &[&str] = &[
    "home", "grocery", "work", "holiday", "garden", "hardware", "baby", "other",
];

/// A UUID in canonical hyphenated form (`8-4-4-4-12` hex).
pub fn uuid(field: &'static str, s: &str) -> Result<()> {
    if s.len() == 36 && uuid::Uuid::try_parse(s).is_ok() {
        Ok(())
    } else {
        Err(invalid(field, "must be a UUID (8-4-4-4-12 hex)"))
    }
}

/// Optional text that may be empty (clearing a value), else like [`text`].
pub fn clearable_text(field: &'static str, s: Option<&str>, max: usize) -> Result<()> {
    match s {
        None | Some("") => Ok(()),
        Some(s) if s.trim().is_empty() => Ok(()),
        Some(s) => text(field, s, max),
    }
}

/// A list theme: one of [`LIST_THEMES`].
pub fn list_theme(field: &'static str, s: &str) -> Result<()> {
    if LIST_THEMES.contains(&s) {
        Ok(())
    } else {
        Err(invalid(
            field,
            format!("must be one of {}", LIST_THEMES.join(", ")),
        ))
    }
}

/// A quantity: finite, `> 0`, at most [`MAX_QUANTITY`].
pub fn quantity(field: &'static str, n: &serde_json::Number) -> Result<()> {
    match n.as_f64() {
        Some(q) if q.is_finite() && q > 0.0 && q <= MAX_QUANTITY => Ok(()),
        _ => Err(invalid(
            field,
            format!("must be a number > 0 and <= {MAX_QUANTITY}"),
        )),
    }
}

// -- device bridge --------------------------------------------------------

/// Max events in one `POST /device/events` batch.
pub const MAX_DEVICE_EVENTS: usize = 500;
/// Max serialized size of one event's `data`.
pub const MAX_EVENT_DATA_BYTES: usize = 8 * 1024;
/// Max items in each `device/state` list.
pub const MAX_STATE_ITEMS: usize = 500;
/// Max serialized size of one `device/state` item (and of `focus`).
pub const MAX_STATE_ITEM_BYTES: usize = 8 * 1024;
/// Max characters of a command `error` / `deviceObjectId`.
pub const MAX_COMMAND_TEXT_CHARS: usize = 500;
pub const DEVICE_EVENT_TYPES: &[&str] = &[
    "web_visit",
    "location_visit",
    "health_summary",
    "workout",
    "focus_change",
    "screen_threshold",
    "calendar_change",
    "reminder_change",
    "alarm_fired",
    "app_open",
];
pub const DEVICE_SOURCES: &[&str] = &["ios", "mac", "safari-ext", "chrome-ext"];

/// One of `allowed`.
pub fn one_of(field: &'static str, s: &str, allowed: &[&str]) -> Result<()> {
    if allowed.contains(&s) {
        Ok(())
    } else {
        Err(invalid(
            field,
            format!("must be one of {}", allowed.join(", ")),
        ))
    }
}

/// Epoch milliseconds (a positive integer) or an RFC 3339 timestamp.
pub fn event_ts(field: &'static str, ts: &crate::models::Scalar) -> Result<()> {
    match ts {
        crate::models::Scalar::Number(n) if n.as_u64().is_some_and(|v| v > 0) => Ok(()),
        crate::models::Scalar::Text(s) if timestamp(field, s).is_ok() => Ok(()),
        _ => Err(invalid(
            field,
            "must be epoch milliseconds or an RFC 3339 timestamp",
        )),
    }
}

/// `v` serializes to at most `max` bytes of JSON.
pub fn json_size(field: &'static str, v: &Value, max: usize) -> Result<()> {
    let len = serde_json::to_vec(v).map_or(usize::MAX, |b| b.len());
    if len > max {
        return Err(invalid(
            field,
            format!("must be at most {max} bytes of JSON"),
        ));
    }
    Ok(())
}

/// A JSON object (shopping bodies are passed through, but must be objects).
pub fn object(field: &'static str, v: &Value) -> Result<()> {
    match v {
        Value::Object(_) => Ok(()),
        _ => Err(invalid(field, "must be a JSON object")),
    }
}

/// `POST /shopping` body: object with string `rawName` (required) and
/// optional string `product`, each 1..=200 characters. Other fields pass.
pub fn shopping_item(v: &Value) -> Result<()> {
    object("body", v)?;
    match v.get("rawName") {
        Some(Value::String(s)) => text("rawName", s, MAX_SHOPPING_NAME_CHARS)?,
        _ => return Err(invalid("rawName", "is required and must be a string")),
    }
    match v.get("product") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => text("product", s, MAX_SHOPPING_NAME_CHARS)?,
        Some(_) => return Err(invalid("product", "must be a string")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids() {
        assert!(id("id", "r_1-a.b:c").is_ok());
        for bad in ["", ".", "..", "a/b", "a b", "a%2Fb", &"x".repeat(129)] {
            assert!(id("id", bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn a_monitor_key_is_one_rule_at_both_ends() {
        assert!(monitor_key_ok("nas-disk"));
        assert!(monitor_key("key", "nas-disk").is_ok());
        assert!(monitor_key_ok(&"k".repeat(MAX_MONITOR_KEY_CHARS)));
        // A dot segment: what `id` refuses and the line write could not take, so the route refuses it too.
        let long = "k".repeat(MAX_MONITOR_KEY_CHARS + 1);
        for bad in [
            "",
            ".",
            "..",
            "NAS Disk",
            "nas/disk",
            "a b",
            "nas_disk!",
            long.as_str(),
        ] {
            assert!(!monitor_key_ok(bad), "{bad:?} should be rejected");
            assert!(
                monitor_key("key", bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn a_folder_name_may_be_written_in_any_language() {
        for good in [
            "INBOX",
            "[Gmail]/Sent Mail",
            "Uønsket mail",
            "Konti & studierabatter",
            "&Ouré/Post sendt [2]",
        ] {
            assert!(folder("folder", good).is_ok(), "{good:?}");
        }
        for bad in [
            "",
            "junk; reboot",
            "-rf",
            "../x",
            "inbox`id`",
            "inbox$HOME",
            "tail/",
            "a\nread ada",
            &"a".repeat(MAX_FOLDER_CHARS + 1),
        ] {
            assert!(folder("folder", bad).is_err(), "{bad:?}");
        }
        assert!(folder("folder", &"æ".repeat(MAX_FOLDER_CHARS)).is_ok());
    }

    #[test]
    fn mail_ids_are_one_word() {
        assert!(mail_id("id", "43620").is_ok());
        assert!(mail_id("id", "AAMkADJkZDQyLWM0MzQtNDM1Yy0hMDAwLTY3NTlmNmM0MzQy=").is_ok());
        assert!(mail_id("id", &"x".repeat(MAX_MAIL_ID_CHARS)).is_ok());
        for bad in [
            "",
            "two words",
            "7\nread ada",
            &"x".repeat(MAX_MAIL_ID_CHARS + 1),
        ] {
            assert!(mail_id("id", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_registration_names_a_protocol_an_address_and_a_secret() {
        for good in [
            "gmail",
            "outlook",
            "imap",
            "pop3",
            "jmap",
            "proton-bridge",
            "fastmail",
        ] {
            assert!(mail_protocol("protocol", good).is_ok(), "{good:?}");
        }
        for bad in [
            "",
            "Gmail",
            "gmail ",
            "gmail; id",
            "-imap",
            "imap-",
            "im ap",
            &"x".repeat(MAX_PROTOCOL_CHARS + 1),
        ] {
            assert!(mail_protocol("protocol", bad).is_err(), "{bad:?}");
        }
        assert!(email("email", "ada@example.com").is_ok());
        for bad in [
            "",
            "ada",
            "ada@example",
            "ada@exa mple.com",
            "a@b@c.com",
            "Ada <ada@example.com>",
            &format!("{}@example.com", "x".repeat(MAX_EMAIL_CHARS)),
        ] {
            assert!(email("email", bad).is_err(), "{bad:?}");
        }
        assert!(registration_id("registration_id", "reg_1-A").is_ok());
        for bad in ["", "reg 1", "reg/../1", &"x".repeat(MAX_SESSION_ID_LEN + 1)] {
            assert!(registration_id("registration_id", bad).is_err(), "{bad:?}");
        }
        assert!(secret("secret", "example-mailbox-pass").is_ok());
        assert!(secret("secret", "").is_err());
        assert!(secret("secret", "a\nb").is_err());
        assert!(secret("secret", &"x".repeat(MAX_SECRET_CHARS)).is_ok());
        assert!(secret("secret", &"x".repeat(MAX_SECRET_CHARS + 1)).is_err());
    }

    #[test]
    fn texts() {
        assert!(text("t", "buy milk\nand eggs", 100).is_ok());
        assert!(text("t", "   ", 100).is_err());
        assert!(text("t", "a\u{0}b", 100).is_err());
        assert!(text("t", &"é".repeat(5), 5).is_ok());
        assert!(text("t", &"é".repeat(6), 5).is_err());
    }

    #[test]
    fn times_and_flags() {
        assert!(timestamp("dueAt", "2026-10-22T09:00:00+02:00").is_ok());
        assert!(timestamp("dueAt", "2026-10-22 09:00").is_err());
        assert!(date("date", "2026-02-28").is_ok());
        assert!(date("date", "2026-02-30").is_err());
        assert_eq!(flag("f", "true").unwrap(), "1");
        assert!(flag("f", "yes").is_err());
        assert!(object("body", &json!({"name": "milk"})).is_ok());
        assert!(object("body", &json!(["milk"])).is_err());
        assert!(shopping_item(&json!({"rawName": "latte", "product": "milk"})).is_ok());
        assert!(shopping_item(&json!({"name": "milk"})).is_err());
        assert!(shopping_item(&json!({"rawName": "x", "product": 3})).is_err());
        assert!(session_id("sessionId", "iphone_1-a").is_ok());
        assert!(session_id("sessionId", "a.b").is_err());
        assert_eq!(bounded_int("limit", "50", 1, 200).unwrap(), 50);
        for bad in ["0", "201", "-1", "+5", "abc", "", "1e2", "99999999999"] {
            assert!(bounded_int("limit", bad, 1, 200).is_err(), "{bad:?}");
        }
        assert!(chat_channel("channel", "ios").is_ok());
        assert!(chat_channel("channel", "voice").is_ok());
        assert!(chat_channel("channel", "dsi").is_ok());
        assert!(chat_channel("channel", "mac").is_ok());
        assert!(chat_channel("channel", "telegram").is_err());
    }
}
