//! The MCP tools: definitions (JSON Schemas, annotations, scopes) and their
//! implementations against secretary-server.
//!
//! Safety: no tool buys anything, messages third parties or deletes data.
//! `reminder_cancel` only moves a pending reminder to `cancelled` (Lucina
//! keeps the record). Everything else that could act in the world goes
//! through dedicated tools, i.e. through Lucina's own pipeline and its own
//! confirmation flow. Notes are the owner's own local data: `note_save` and
//! `note_append` write without a confirmation step, and every write is
//! logged with the caller.

use std::sync::Arc;

use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backend::{seg, BackendError};
use crate::format;
use crate::keep::{self, ItemRef};
use crate::scope::{Caller, Scope};
use crate::App;

/// Bounded library listing/search arguments.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LibraryListArgs {
    /// Content kinds to list; default book and document (dictionaries excluded).
    pub kind: Option<LibraryKind>,
    pub q: Option<String>,
    pub status: Option<LibraryStatus>,
    pub on_kindle: Option<bool>,
    pub limit: Option<u32>,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LibraryKind {
    Book,
    Dictionary,
    Document,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LibraryStatus {
    Unknown,
    NotStarted,
    Reading,
    Completed,
    Abandoned,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LibraryBookArgs {
    pub id: String,
    pub q: Option<String>,
    pub limit: Option<u32>,
}
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LibraryRecentArgs {
    pub days: Option<u32>,
}

// -- arguments ------------------------------------------------------------------

/// Arguments of `ask_lucina`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct AskArgs {
    /// What to say to Lucina, in any language (she answers in the language you write in). Up to 12000 characters. To hand over a long document or briefing, save it with note_save instead and tell Lucina its slug.
    pub message: String,
    /// Optional conversation name (letters, digits, '-' and '_', up to 32) to keep separate threads, e.g. "travel". Default: one conversation per client.
    #[serde(default)]
    pub conversation: Option<String>,
    /// Permit this one message to act on these request kinds; duplicates are removed and kinds sorted.
    pub allow: Option<Vec<AllowArg>>,
    /// Seconds to wait for her answer before getting an id to follow instead (0-110, default 25). Stay under
    /// your own client's tool timeout.
    #[serde(default)]
    pub wait_seconds: Option<u64>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AllowArg {
    Reminders,
    Notes,
    Tasks,
    Shopping,
    /// LucinaNet, Lucina's own browser on Juno (only for the owner's own trusted apps).
    #[serde(rename = "juno_browser")]
    JunoBrowser,
}
impl AllowArg {
    fn as_str(self) -> &'static str {
        match self {
            Self::Reminders => "reminders",
            Self::Notes => "notes",
            Self::Tasks => "tasks",
            Self::Shopping => "shopping",
            Self::JunoBrowser => "juno_browser",
        }
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ImpactArg {
    Low,
    Medium,
    High,
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum UrgencyArg {
    Low,
    Normal,
    High,
}

/// A structured go-ahead request. The authenticated client name is supplied by the server.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecideArgs {
    /// The decision to make, 1-2000 characters.
    pub question: String,
    /// 2-6 choices, each 1-200 characters; unique ignoring case and surrounding whitespace.
    pub options: Vec<String>,
    /// Recommended option text (case-insensitive, trimmed) or its 1-based number, e.g. "2".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    /// Supporting context, up to 8000 characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Whether the proposed action can be undone. False always requires the owner.
    pub reversible: bool,
    /// Consequence level. High always requires the owner.
    pub impact: ImpactArg,
    /// How urgent the decision is; default normal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urgency: Option<UrgencyArg>,
    /// Subject grouping, up to 64 characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Asking session name or id, up to 120 characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asking_session: Option<String>,
    /// Poll a pending answer every 3 seconds for 0-100 seconds; default 0.
    #[serde(skip_serializing)]
    pub wait_seconds: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionStatusArgs {
    /// Decision id: dc- followed by 12 lowercase hexadecimal digits.
    pub decision_id: String,
    /// Poll a pending answer every 3 seconds for 0-100 seconds; default 0.
    pub wait_seconds: Option<u32>,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionWithdrawArgs {
    /// Decision id from lucina_decide: dc- followed by 12 lowercase hexadecimal digits.
    pub decision_id: String,
    /// Why it no longer needs an answer, shown to the owner; at most 500 characters.
    pub reason: Option<String>,
}
/// Ask the owner for a secret by name. There is no value field, on purpose: the owner pastes the
/// value in the app and it goes straight to Infisical. A login with several parts goes on one card
/// with `fields` (1-8 names), a `title` and a one-line `scope`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretFieldArg {
    /// This field's secret name: letters, digits, _ . @ -, 1-256 characters, e.g. LUCINAMAIL_USER.
    pub name: String,
    /// What the owner sees beside the field. Never a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// "secret" (masked, default) or "text" (plain, e.g. a username).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// False lets the owner leave it empty. Default true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

/// Ask the owner for a secret by name. There is no value field, on purpose: the owner pastes the
/// value in the app and it goes straight to Infisical.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretRequestArgs {
    /// Secret name (the Infisical key): letters, digits, _ . @ -, 1-256 characters, e.g. GBGO_WIFI_PSK.
    /// With `fields`, this is the first field's name and may be left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Infisical project slug or name: letters, digits, _ . @ -, e.g. lucinaos.
    pub project: String,
    /// Environment slug, e.g. prod or dev.
    pub environment: String,
    /// Folder in the environment; default "/".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Why you need it and what will read it, 1-500 characters, shown to the owner. Never put the value or any token here.
    pub reason: String,
    /// Your session or task name, up to 120 characters, shown to the owner.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// True when the project may not exist yet: the card then also offers "Create project".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_project: Option<bool>,
    /// Steps for Lucina, at least two, one per line (`1.` or `-`). What the secret is for and what happens after it exists. No value.
    pub plan: String,
    /// Program and arguments to run with the secret once Lucina secrets has it. No shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Vec<String>>,
    /// Environment variable that receives the value for that program. Default LUCINA_SECRET.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// A heading for the card, especially a multi-field one ("Sign in to LucinaMail"). 1-200 characters. No value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Several secrets on one card (username + password): 1-8 named fields, no values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<SecretFieldArg>>,
    /// Where it belongs: the account, device or context it is for. 1-200 characters. No value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}
impl SecretRequestArgs {
    fn validate(&self) -> Result<(), ToolError> {
        let slug = |field: &str, v: &str, max: usize| {
            let ok = (1..=max).contains(&v.len())
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'));
            if ok {
                Ok(())
            } else {
                Err(bad(format!(
                    "`{field}` must be 1-{max} letters, digits, _ . @ or -"
                )))
            }
        };
        match (&self.name, &self.fields) {
            (Some(n), _) => slug("name", n, 256)?,
            (None, Some(_)) => {}
            (None, None) => return Err(bad("`name` is required unless `fields` is given")),
        }
        if let Some(fields) = &self.fields {
            if fields.is_empty() || fields.len() > 8 {
                return Err(bad("`fields` must hold 1-8 fields"));
            }
            let mut seen = std::collections::HashSet::new();
            for f in fields {
                slug("field name", &f.name, 256)?;
                refuse_secret("field name", &f.name)?;
                if !seen.insert(f.name.clone()) {
                    return Err(bad("`fields` repeats a name"));
                }
                if let Some(kind) = &f.kind {
                    if !matches!(kind.as_str(), "text" | "secret") {
                        return Err(bad("`field kind` must be \"text\" or \"secret\""));
                    }
                }
                if let Some(label) = &f.label {
                    check_text("field label", label, 120)?;
                    refuse_secret("field label", label)?;
                }
            }
        }
        slug("project", &self.project, 128)?;
        slug("environment", &self.environment, 128)?;
        check_text("reason", &self.reason, 500)?;
        refuse_secret("reason", &self.reason)?;
        if let Some(t) = &self.title {
            check_text("title", t, 200)?;
            refuse_secret("title", t)?;
        }
        if let Some(s) = &self.scope {
            check_text("scope", s, 200)?;
            refuse_secret("scope", s)?;
        }
        if let Some(f) = &self.from {
            if f.chars().count() > 120 {
                return Err(bad("`from` must be at most 120 characters"));
            }
        }
        lucina_secrets::plan::check(&self.plan).map_err(|e| bad(e.0))?;
        if let Some(run) = &self.run {
            if !run.is_empty() {
                lucina_secrets::plan::check_run(run).map_err(|e| bad(e.0))?;
            }
        }
        if let Some(env) = &self.env {
            lucina_secrets::plan::check_env(env).map_err(|e| bad(e.0))?;
        }
        Ok(())
    }
}

/// Find a secret Lucina already has and run one program with it.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretRunArgs {
    /// Secret name (the Infisical key): letters, digits, _ . @ -, 1-256 characters.
    pub name: String,
    /// Infisical project slug or name.
    pub project: String,
    /// Environment slug, e.g. prod.
    pub environment: String,
    /// Folder in the environment; default "/".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Steps for Lucina, at least two. Say which secret to find and which tool to run. No value.
    pub plan: String,
    /// The program and its arguments. No shell.
    pub run: Vec<String>,
    /// Environment variable that receives the value. Default LUCINA_SECRET.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// Your session or task name, up to 120 characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}
impl SecretRunArgs {
    fn validate(&self) -> Result<(), ToolError> {
        let slug = |field: &str, v: &str, max: usize| {
            let ok = (1..=max).contains(&v.len())
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'));
            if ok {
                Ok(())
            } else {
                Err(bad(format!(
                    "`{field}` must be 1-{max} letters, digits, _ . @ or -"
                )))
            }
        };
        slug("name", &self.name, 256)?;
        slug("project", &self.project, 128)?;
        slug("environment", &self.environment, 128)?;
        lucina_secrets::plan::check(&self.plan).map_err(|e| bad(e.0))?;
        lucina_secrets::plan::check_run(&self.run).map_err(|e| bad(e.0))?;
        if let Some(env) = &self.env {
            lucina_secrets::plan::check_env(env).map_err(|e| bad(e.0))?;
        }
        if let Some(f) = &self.from {
            if f.chars().count() > 120 {
                return Err(bad("`from` must be at most 120 characters"));
            }
        }
        Ok(())
    }
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobStatusArgs {
    /// Background job id, or the `turn_…` id, returned by ask_lucina.
    pub job_id: String,
    /// For a `turn_…` id: seconds to wait for her answer (0-110, default 25).
    #[serde(default)]
    pub wait_seconds: Option<u64>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ChannelArg {
    Telegram,
    Discord,
    Web,
    Ios,
    /// The Nintendo DSi (Fortuna shell).
    Dsi,
    /// The Lucina app on the owner's Mac.
    Mac,
    Alexa,
    Other,
}

impl ChannelArg {
    fn as_str(self) -> &'static str {
        match self {
            ChannelArg::Telegram => "telegram",
            ChannelArg::Discord => "discord",
            ChannelArg::Web => "web",
            ChannelArg::Ios => "ios",
            ChannelArg::Dsi => "dsi",
            ChannelArg::Mac => "mac",
            ChannelArg::Alexa => "alexa",
            ChannelArg::Other => "other",
        }
    }
}

/// Arguments of `lucina_timeline`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct TimelineArgs {
    /// How many messages to return, newest first (1-100, default 20).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Pagination cursor: the `next_before` value printed at the end of the previous page.
    #[serde(default)]
    pub before: Option<String>,
    /// Only messages from this channel (telegram, discord, web, ios, dsi = Nintendo DSi, mac = the Mac app, alexa, other).
    #[serde(default)]
    pub channel: Option<ChannelArg>,
}

/// Arguments of `shopping_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ShoppingListArgs {
    /// List id or name (case-insensitive). Default: the default list ("default").
    #[serde(default)]
    pub list: Option<String>,
}

/// One item to add: a plain name, or a name with details.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum AddItem {
    /// Item name as you would say it, e.g. "latte" or "pane integrale".
    Name(String),
    Detailed {
        /// Item name, 1-200 characters.
        name: String,
        /// Free-text detail, e.g. "6, mature" or "senza lattosio" (up to 200 characters).
        #[serde(default)]
        spec: Option<String>,
        /// Amount (> 0).
        #[serde(default)]
        quantity: Option<f64>,
        /// Unit for the amount, e.g. "kg", "l", "pz".
        #[serde(default)]
        unit: Option<String>,
    },
}

/// One item to add, as `shopping_add` takes it: `(name, spec, quantity, unit)`.
type AddedItem = (String, Option<String>, Option<f64>, Option<String>);

/// `(name, spec, quantity, unit)` per item to add. A plain string is split
/// into its items (docs/design/shopping-labels.md: never one item made of a
/// sentence, never command words); a detailed item is taken as given. This
/// server has no catalog, so a catalog name with a conjunction in it ("sale e
/// pepe") is split too; send it as a detailed item to keep it whole.
pub(crate) fn expand_add_items(items: &[AddItem]) -> Vec<AddedItem> {
    let mut out = Vec::new();
    for it in items {
        match it {
            AddItem::Name(n) => {
                let parts = shopping_text::split_items(n, |_| false);
                if parts.is_empty() {
                    // Empty or punctuation only: the name check reports it.
                    out.push((n.clone(), None, None, None));
                }
                for p in parts {
                    out.push((p.name, None, p.quantity.map(f64::from), p.unit));
                }
            }
            AddItem::Detailed {
                name,
                spec,
                quantity,
                unit,
            } => out.push((name.clone(), spec.clone(), *quantity, unit.clone())),
        }
    }
    out
}

/// Arguments of `shopping_add`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ShoppingAddArgs {
    /// 1-50 items to put on the list. Adding an item that was bought recently puts it back on the list.
    pub items: Vec<AddItem>,
    /// List id or name. Default: the default list.
    #[serde(default)]
    pub list: Option<String>,
}

/// Arguments of `shopping_mark_bought`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct MarkBoughtArgs {
    /// The item's id (from shopping_list) or its name.
    pub item: String,
    /// List id or name. Default: the default list.
    #[serde(default)]
    pub list: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReminderScopeArg {
    /// Every pending reminder (overdue undelivered ones included).
    Upcoming,
    /// Pending reminders due today.
    Today,
    /// Same as upcoming; with include_sent also sent and cancelled ones.
    All,
}

/// Arguments of `reminders_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct RemindersListArgs {
    /// Which reminders (default upcoming).
    #[serde(default)]
    pub scope: Option<ReminderScopeArg>,
    /// Also list delivered and cancelled reminders (default false).
    #[serde(default)]
    pub include_sent: Option<bool>,
}

/// Arguments of `reminder_create`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReminderCreateArgs {
    /// What to remind the owner of, 1-500 characters, e.g. "chiamare il dentista".
    pub text: String,
    /// When. Best: an ISO 8601 / RFC 3339 timestamp with offset in the future, e.g. "2026-10-22T09:30:00+02:00" (the owner's time zone is shown by lucina_status). Natural phrases ("domani alle 9:30", "in 2 hours") are passed to Lucina's parser and may be refused.
    pub when: String,
}

/// Arguments of `reminder_cancel`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReminderCancelArgs {
    /// The reminder id from reminders_list.
    pub id: String,
}

/// Arguments of `calendar_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CalendarListArgs {
    /// First day, YYYY-MM-DD in the owner's time zone (default: today), or an RFC 3339 time.
    #[serde(default)]
    pub from: Option<String>,
    /// Last day (inclusive), YYYY-MM-DD, or an RFC 3339 time. Default: `from` + `days`.
    #[serde(default)]
    pub to: Option<String>,
    /// How many days from `from` when `to` is not given (1-62, default 7).
    #[serde(default)]
    pub days: Option<u32>,
}

/// Arguments of `calendar_create`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct CalendarCreateArgs {
    /// Event title, 1-300 characters.
    pub title: String,
    /// Start: an RFC 3339 time with offset ("2026-10-23T09:30:00+02:00"), or YYYY-MM-DD for an all-day event.
    pub start: String,
    /// End (optional): same format as start; all-day ends are exclusive dates. Default: one hour / one day.
    #[serde(default)]
    pub end: Option<String>,
    /// Where (optional).
    #[serde(default)]
    pub location: Option<String>,
    /// Notes (optional).
    #[serde(default)]
    pub description: Option<String>,
}

/// Arguments of `gym_summary`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GymArgs {
    /// How many recent workouts to include (1-20, default 5).
    #[serde(default)]
    pub workouts: Option<u32>,
}

/// No arguments.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct NoArgs {}

/// One checklist item: plain text, or text with its state.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ItemArg {
    Text(String),
    Item {
        text: String,
        #[serde(default)]
        checked: Option<bool>,
    },
}

/// A checklist item of an existing note: its number as note_get shows it (from 1), or its exact text.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ItemRefArg {
    Number(u32),
    Text(String),
}

/// Arguments of `note_save`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct NoteSaveArgs {
    /// Title shown in the app, 1-200 characters, e.g. "CRAFT-IT4SD — meeting with Marianne & Jonas".
    pub title: String,
    /// The note in Markdown (headings, lists, links). Up to 256 KB in total; for very long documents send the first part here and the rest with note_append. Optional when `items` is given.
    #[serde(default)]
    pub content: Option<String>,
    /// Make it a checklist (a Keep list note): strings, or {text, checked}. The note's content becomes the `- [ ]` lines.
    #[serde(default)]
    pub items: Option<Vec<ItemArg>>,
    /// Short name to find it again, e.g. "craftit-meeting": lower-case letters, digits and '-', up to 64. Default: made from the title. Lucina and note_get find the note by this name.
    #[serde(default)]
    pub slug: Option<String>,
    /// Up to 50 tags (the same thing as labels), e.g. ["work", "aarhus"].
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Keep labels by display name, e.g. ["GodLevel", "Fisica 2"] (created when new). Same field as `tags`.
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    /// Keep colour: default, red, orange, yellow, green, teal, blue, cerulean, purple, pink, brown or gray.
    #[serde(default)]
    pub color: Option<String>,
    /// Pin it to the top of the owner's notes (default false).
    #[serde(default)]
    pub pinned: Option<bool>,
    /// Put it in the archive (default false).
    #[serde(default)]
    pub archived: Option<bool>,
    /// When a note with this slug exists: true replaces its title, content (and tags, items, colour, pin, archive if given); false (default) refuses so nothing is overwritten by accident.
    #[serde(default)]
    pub replace: Option<bool>,
}

/// Repeat of a note reminder.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RepeatArg {
    Daily,
    Weekly,
    Monthly,
    Yearly,
    /// Not repeating.
    None,
}

/// Convert a note between checklist and text.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ConvertArg {
    /// Each non-empty line becomes an unchecked item.
    List,
    /// The items become plain lines (checked state is lost).
    Text,
}

fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// Arguments of `note_update`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteUpdateArgs {
    /// The note's slug, e.g. "shopping" (or give `id`).
    #[serde(default)]
    pub slug: Option<String>,
    /// The note's id ("n_…"), instead of `slug`.
    #[serde(default)]
    pub id: Option<String>,
    /// New title.
    #[serde(default)]
    pub title: Option<String>,
    /// Replace the whole content (for a checklist note the lines become the items; prefer the item operations below).
    #[serde(default)]
    pub content: Option<String>,
    /// Keep colour: default, red, orange, yellow, green, teal, blue, cerulean, purple, pink, brown or gray.
    #[serde(default)]
    pub color: Option<String>,
    /// Pin or unpin.
    #[serde(default)]
    pub pinned: Option<bool>,
    /// Archive (true) or bring back from the archive (false).
    #[serde(default)]
    pub archived: Option<bool>,
    /// Labels to add, by display name (created when new).
    #[serde(default)]
    pub add_labels: Option<Vec<String>>,
    /// Labels to remove, by name.
    #[serde(default)]
    pub remove_labels: Option<Vec<String>>,
    /// Set the note's reminder (RFC 3339 with offset, e.g. 2026-11-03T09:00:00+01:00; Lucina delivers it), or null to clear it.
    #[serde(default, deserialize_with = "nullable")]
    #[schemars(with = "Option<String>")]
    pub reminder_at: Option<Option<String>>,
    /// Repeat of the reminder: daily, weekly, monthly, yearly or none. Default: keep the current one.
    #[serde(default)]
    pub reminder_repeat: Option<RepeatArg>,
    /// Check off these checklist items: numbers as note_get shows them, or exact item texts.
    #[serde(default)]
    pub check: Option<Vec<ItemRefArg>>,
    /// Uncheck these checklist items (numbers or exact texts).
    #[serde(default)]
    pub uncheck: Option<Vec<ItemRefArg>>,
    /// Add these items at the end of the checklist: strings, or {text, checked}.
    #[serde(default)]
    pub add_items: Option<Vec<ItemArg>>,
    /// Remove these checklist items (numbers or exact texts).
    #[serde(default)]
    pub remove_items: Option<Vec<ItemRefArg>>,
    /// Turn the note into a checklist ("list") or back into plain text ("text").
    #[serde(default)]
    pub convert: Option<ConvertArg>,
}

/// Arguments of `note_append`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct NoteAppendArgs {
    /// The note's slug, e.g. "craftit-meeting" (or give `id`).
    #[serde(default)]
    pub slug: Option<String>,
    /// The note's id ("n_…"), instead of `slug`.
    #[serde(default)]
    pub id: Option<String>,
    /// Markdown to add at the end.
    pub content: String,
    /// true: glue the text on exactly (continuing a chunk that was cut mid-sentence); false (default): start it as a new paragraph.
    #[serde(default)]
    pub continuation: Option<bool>,
}

/// Arguments of `note_get`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct NoteGetArgs {
    /// The note's slug, e.g. "craftit-meeting" (or give `id`).
    #[serde(default)]
    pub slug: Option<String>,
    /// The note's id ("n_…"), instead of `slug`.
    #[serde(default)]
    pub id: Option<String>,
    /// Start at this character (for long notes; default 0).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Return at most this many characters (1000-100000, default 40000).
    #[serde(default)]
    pub max_chars: Option<usize>,
}

/// Which notes of the archive to include.
#[derive(Debug, Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum ArchivedArg {
    Include,
    Exclude,
    Only,
}

/// What kind of notes.
#[derive(Debug, Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum NoteKindArg {
    List,
    Text,
    Image,
    Audio,
    Link,
    Reminder,
}

/// Arguments of `notes_search`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct NotesSearchArgs {
    /// Words to look for in titles, slugs, labels, content and checklist items. Empty: list the latest notes.
    #[serde(default)]
    pub q: Option<String>,
    /// Only notes with this tag (same as `label`).
    #[serde(default)]
    pub tag: Option<String>,
    /// Only notes with this label, e.g. "GodLevel" (see note_labels).
    #[serde(default)]
    pub label: Option<String>,
    /// Only notes of this Keep colour.
    #[serde(default)]
    pub color: Option<String>,
    /// Only this kind: list (checklist), text, image, audio, link or reminder.
    #[serde(default, rename = "type")]
    pub kind: Option<NoteKindArg>,
    /// Archived notes: include (default), exclude or only.
    #[serde(default)]
    pub archived: Option<ArchivedArg>,
    /// How many to return (1-50, default 20).
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Arguments of `tasks_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct TasksListArgs {
    /// Which list: "today" (default: overdue + today, like Todoist's Today), "upcoming" (next 7 days), "inbox", "completed" (last 7 days), or "search" (with `query`).
    #[serde(default)]
    pub view: Option<String>,
    /// Only this Todoist project, by name (e.g. "Lingue").
    #[serde(default)]
    pub project: Option<String>,
    /// Words to search for (view "search"), or a Todoist filter such as "p1 & overdue" or "@lingue".
    #[serde(default)]
    pub query: Option<String>,
}

/// Arguments of `task_add`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct TaskAddArgs {
    /// The task in Todoist quick add style, any of Italian, English or Danish: "15 min shadowing every day", "chiamare Marco domani alle 9 #Lavoro p1", "ring til tandlægen i morgen @home". Dates, recurrence, #Project, @label and p1-p4 are understood.
    pub text: String,
    /// Due date when the text has none, e.g. "today" (default: no date).
    #[serde(default)]
    pub due: Option<String>,
}

/// Arguments of `task_complete`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct TaskCompleteArgs {
    /// The task id from tasks_list.
    #[serde(default)]
    pub id: Option<String>,
    /// Or words of the title, e.g. "shadowing": must match exactly one open task due today or overdue (or any open task when nothing due matches).
    #[serde(default)]
    pub title: Option<String>,
}

// -- definitions ------------------------------------------------------------------

/// Arguments of `mail_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MailListArgs {
    /// How many of the newest inbox messages (1-50, default 15).
    #[serde(default)]
    pub count: Option<u32>,
    /// The address. Required when more than one address can list mail.
    #[serde(default)]
    pub account: Option<String>,
}

/// Arguments of `mail_read`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MailReadArgs {
    /// The uid from mail_list.
    pub uid: u64,
    /// The address mail_list named. Required when more than one address can be read.
    #[serde(default)]
    pub account: Option<String>,
}

/// Arguments of `mail_send`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MailSendArgs {
    /// The recipient's email address.
    pub to: String,
    /// The subject, one line.
    pub subject: String,
    /// The message.
    pub text: String,
    /// The address to send from. Required when more than one address can send.
    /// The same value as `from`.
    #[serde(default)]
    pub account: Option<String>,
    /// The From address. The same as `account`. Set this or `account`.
    #[serde(default)]
    pub from: Option<String>,
}

/// Arguments of `mail_register_start`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MailRegisterStartArgs {
    /// The protocol or provider preset to register: gmail, outlook, imap, pop3, jmap, or one of icloud, fastmail, yahoo, zoho, zoho-eu, gmx, aruba, proton-bridge. mail_protocols says which ones this LuciMail knows.
    pub protocol: String,
    /// The address of the account, e.g. ada@example.com.
    pub email: String,
    /// The app password (imap, pop3, a preset) or the JMAP bearer token (jmap). Required for those. Never set it for gmail or outlook: they sign in with the link and code the tool answers, and no Google or Microsoft password is ever asked for.
    #[serde(default)]
    pub secret: Option<String>,
    /// The login name, when it is not the address itself. imap and pop3.
    #[serde(default)]
    pub username: Option<String>,
    /// The incoming mail server, when the preset's own is wrong. imap.
    #[serde(default)]
    pub imap_host: Option<String>,
    /// The incoming mail port, 1-65535. imap.
    #[serde(default)]
    pub imap_port: Option<u16>,
    /// The outgoing mail server, when the preset's own is wrong. imap.
    #[serde(default)]
    pub smtp_host: Option<String>,
    /// The outgoing mail port, 1-65535. imap.
    #[serde(default)]
    pub smtp_port: Option<u16>,
    /// The incoming mail server, when the preset's own is wrong. pop3.
    #[serde(default)]
    pub pop3_host: Option<String>,
    /// The incoming mail port, 1-65535. pop3.
    #[serde(default)]
    pub pop3_port: Option<u16>,
    /// The JMAP address, when it is not the provider's own; for a local bridge, http://127.0.0.1:<port>/. jmap.
    #[serde(default)]
    pub jmap_url: Option<String>,
}

/// Arguments of `mail_register_finish`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MailRegisterFinishArgs {
    /// The `registration_id` mail_register_start answered.
    pub registration_id: String,
}

pub struct ToolSpec {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub scope: Scope,
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
    schema: fn() -> Tool,
}

/// A second scope that also allows a tool: every coding agent (scope `agents`)
/// reports to and reads Lucina's ops record, answers Lucina's messages
/// (`lucina_inbox`, `lucina_reply`), and looks things up in AU Find and the
/// caller screen.
pub fn also_allowed(name: &str) -> Option<Scope> {
    (name.starts_with("ops_")
        || name.starts_with("au_")
        || matches!(
            name,
            "flaw_report" | "flaw_search" | "flaw_status" | "flaw_matrix" | "flaw_target"
        )
        || matches!(name, "caller_screen" | "lucina_inbox" | "lucina_reply"))
    .then_some(Scope::Agents)
}

impl ToolSpec {
    /// Whether a caller with these scopes may list and call the tool.
    pub fn allowed(&self, has: impl Fn(Scope) -> bool) -> bool {
        has(self.scope) || also_allowed(self.name).is_some_and(&has)
    }

    pub fn tool(&self) -> Tool {
        (self.schema)().with_title(self.title).with_annotations(
            ToolAnnotations::with_title(self.title)
                .read_only(self.read_only)
                .destructive(self.destructive)
                .idempotent(self.idempotent)
                .open_world(false),
        )
    }
}

macro_rules! spec {
    ($name:literal, $title:literal, $scope:expr, ro = $ro:expr, destructive = $d:expr, idempotent = $i:expr, $args:ty, $desc:expr) => {
        ToolSpec {
            name: $name,
            title: $title,
            description: $desc,
            scope: $scope,
            read_only: $ro,
            destructive: $d,
            idempotent: $i,
            schema: || {
                Tool::new($name, $desc, Arc::new(JsonObject::new())).with_input_schema::<$args>()
            },
        }
    };
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        spec!("ask_lucina", "Ask Lucina", Scope::Chat, ro = false, destructive = false, idempotent = false, AskArgs,
            "Send a message to Lucina, the owner's personal AI assistant, and get her reply. Lucina knows the owner (long-term memory), their reminders, shopping list, notes and recent conversations on every channel, and recent context. For agent clients this one tool is consult-only: answers, no jobs, computer tasks, reminders, posts or list writes. It does not reach a coding agent. Tell that agent the same fact with agent_send, so the plugin and the agent are not left with two stories. To send email, call mail_send. If this message already contains From, To, Subject and Body, it is sent through LuciMail and nothing else runs. A signed-in or mail_accounts question is answered from LuciMail. A line that only says not to send is a question, not a job. Never use the computer or the browser for mail. This chat never alerts the owner's phone, so asking her to tell him does not reach him: if he has to know or decide, use lucina_decide. For a go-ahead use lucina_decide. For actions use reminder_create, shopping_add, note_save, task_add, computer_task or agent_run. The optional allow array lets this one message act on that kind of request: reminders, notes, tasks, shopping, or juno_browser (Lucina uses her own browser, LucinaNet, on Juno; only the owner's own trusted apps, never an agent). She is told which client is asking. Actions with consequences (purchases, posts, messages to other people) go through Lucina's own confirmation flow. Messages are limited to 12000 characters: do NOT paste long documents, briefings or context here; save them with note_save (and note_append) and then tell Lucina the note's slug. She answers within wait_seconds (default 25), or you get a turn id for lucina_job_status while she goes on working; long jobs finish in the background and show up in lucina_timeline. Her mailbox is mail_list, mail_read and mail_send."),
        spec!("lucina_decide", "Ask Lucina for a decision", Scope::Chat, ro = false, destructive = false, idempotent = false, DecideArgs,
            "THE way for agents to get a go-ahead: use this instead of asking the owner or using ask_lucina. Lucina decides from the owner's memory, messages and earlier decisions with JEV. She asks the owner on his phone for high impact, irreversible or owner-only requests, conflicting evidence or low confidence. A pending answer means do not act yet; follow it with lucina_decision_status. Optionally wait and poll for up to 100 seconds."),
        spec!("lucina_decision_status", "Lucina decision status", Scope::Chat, ro = true, destructive = false, idempotent = true, DecisionStatusArgs,
            "Check a structured go-ahead from lucina_decide, optionally polling for up to 100 seconds. Pending means do not act yet; decided and expired answers include the full decision record."),
        spec!("lucina_decision_withdraw", "Withdraw a Lucina decision", Scope::Chat, ro = false, destructive = false, idempotent = true, DecisionWithdrawArgs,
            "Take back a decision you asked with lucina_decide that is still pending (asked by mistake, settled elsewhere). The owner's buttons then answer that it was withdrawn."),
        spec!("secret_request", "Ask the owner for a secret", Scope::Chat, ro = false, destructive = false, idempotent = true, SecretRequestArgs,
            "Ask the owner for a secret you need (an API key, a Wi-Fi passphrase…) BY NAME, and send a plan: at least two steps (`1.` or `-`) saying what it is for and what happens after it exists. This tool never takes a value and never returns one. Lucina posts a card in his chat (web app, Mac app) and pushes it to his phone; his tap opens \"Add secret\" with the name, project, environment and folder filled in, he pastes the value and it goes straight to Infisical (an owner grant into Lucina secrets), never through you, the timeline or a log. Optional `run` is the program and its arguments to run with the secret once it is saved in Lucina secrets; the value goes only into that program's environment. To use a secret Lucina secrets already has, call secret_run. Do not read the secret with your own broker. A receipt \"Saved `NAME` in …\" appears in lucina_timeline when he saved it. Never ask the owner to paste a secret into a chat or into ask_lucina; never put a value in reason or in the plan. The same request repeated within 10 minutes answers with the first card. For a login with several parts (a username and a password) send `fields` (1-8 objects, each a name, an optional label, a `kind` of \"text\" or \"secret\", and `required`), a `title` for the card and a one-line `scope` (the account or device it is for): the owner fills them on one card and saves them together. Fields carry names only, never a value."),
        spec!("secret_run", "Use a Lucina secret", Scope::Chat, ro = false, destructive = false, idempotent = false, SecretRunArgs,
            "Use a secret Lucina secrets already has, and run one program with it. Send a plan (at least two steps) and `run` (the program and its arguments, no shell). Lucina secrets resolves the secret and puts the value only in the program's environment (`LUCINA_SECRET`, or `env`, for example LUCIMAIL_PASSWORD). You get the exit code and the program's output with the value removed. This tool never takes a value and never returns one. If the secret is not in Lucina secrets yet, use secret_request with the same plan so it can be saved there. To type a secret into LucinaNet on tetris (a sign-in page in Lucina's own browser): read the tab with `lucinet-ctl tree` (computer_bash) for the field's 16-hex node id, then run `/home/nez/.local/bin/lucinet-fill --node=<id> --host=<expected host>` (add `--submit` to press Enter). It types the value only when the tab is https on that host and the node is a text or password input, and answers ok, role, host and filled, never the value (docs/lucina-rust/BROWSER-SECRET-FILL.md)."),
        spec!("bitvavo_balance", "Bitvavo balance", Scope::Read, ro = true, destructive = false, idempotent = true, NoArgs,
            "The owner's Bitvavo balance, read through LucinaTrading. Read-only: it places no order and moves nothing, and it takes no argument. The key stays in Lucina secrets and goes only into that program's environment, so no value ever comes back here. If a key is missing, ask the owner with secret_request for `Bitvavo_apikey_ID` and `bitvavo_apikey_secret` in `lucina / prod /`; never read it with your own broker. No tool here trades, places an order or moves money."),
        spec!("lucina_job_status", "Lucina job status", Scope::Chat, ro = true, destructive = false, idempotent = true, JobStatusArgs,
            "Follow a background job started by Lucina, or pick up the answer to an ask_lucina that gave you a turn id: status, action, result or error, and created, started and finished times. For go-aheads use lucina_decide; ask_lucina is answers-only for agents."),
        spec!("lucina_timeline", "Lucina timeline", Scope::Read, ro = true, destructive = false, idempotent = true, TimelineArgs,
            "Recent messages between the owner and Lucina on all channels (Telegram, Discord, web app, iOS app, Alexa, MCP), newest first, with time, channel and who spoke. Paginate with `before`."),
        spec!("shopping_list", "Shopping list", Scope::Read, ro = true, destructive = false, idempotent = true, ShoppingListArgs,
            "Show a shopping list: what is still needed (with item ids) and what was bought recently. Also lists the other lists by name."),
        spec!("shopping_add", "Add to shopping list", Scope::Write, ro = false, destructive = false, idempotent = false, ShoppingAddArgs,
            "Put items on the owner's shopping list (default list unless `list` is given). Items can be plain names or {name, spec, quantity, unit}. Lucina checks each item; one that doesn't look like a shopping item is not added and her question is returned for the owner."),
        spec!("shopping_mark_bought", "Mark item bought", Scope::Write, ro = false, destructive = false, idempotent = true, MarkBoughtArgs,
            "Tick off one shopping list item as bought (it moves to 'recently bought', nothing is deleted). Identify it by id or by name."),
        spec!("reminders_list", "List reminders", Scope::Read, ro = true, destructive = false, idempotent = true, RemindersListArgs,
            "The owner's reminders (delivered by Lucina on Telegram) with ids, due times in the owner's time zone and status."),
        spec!("reminder_create", "Create reminder", Scope::Write, ro = false, destructive = false, idempotent = true, ReminderCreateArgs,
            "Create a reminder that Lucina delivers to the owner on Telegram at the given time. An identical pending reminder is not duplicated."),
        spec!("reminder_cancel", "Cancel reminder", Scope::Write, ro = false, destructive = true, idempotent = true, ReminderCancelArgs,
            "Cancel a pending reminder so it is not delivered. The reminder is kept (status 'cancelled'), not deleted. Confirm with the owner before cancelling."),
        spec!("calendar_list", "Calendar", Scope::Read, ro = true, destructive = false, idempotent = true, CalendarListArgs,
            "The owner's calendar: events from Google Calendar, the iPhone calendar and subscribed ICS calendars, merged, with times in the owner's time zone and event ids. Default: the next 7 days from today."),
        spec!("calendar_create", "Propose calendar event", Scope::Write, ro = false, destructive = false, idempotent = false, CalendarCreateArgs,
            "Propose a new event for the owner's Google Calendar. From an agent or MCP client it is NOT created directly: it waits for the owner's confirmation in the Secretary app (Links), and the owner can accept or dismiss it. Tell the owner to confirm it there. (When the owner asks Lucina himself in his own chat, she adds the event directly; that is not this tool.)"),
        spec!("gym_summary", "Gym summary", Scope::Read, ro = true, destructive = false, idempotent = true, GymArgs,
            "The owner's training: workouts this week vs. the weekly goal, recent workouts with volume, exercises and personal records, and weekly volume."),
        spec!("body_summary", "Body weight summary", Scope::Read, ro = true, destructive = false, idempotent = true, NoArgs,
            "The owner's body weight: current weight, 7-day average, weekly change, 30/90-day trend, goal distance, and the latest entries."),
        spec!("note_save", "Save note", Scope::Write, ro = false, destructive = false, idempotent = false, NoteSaveArgs,
            "Save a note, briefing, document or checklist for the owner: it appears in the Secretary app (Notes, with your name as the source) and Lucina can recall it by its slug, e.g. \"craftit-meeting\". Use this, not ask_lucina, for anything long or worth keeping. Markdown content, up to 256 KB per note; for a document too long for one call, save the first part here and send the rest in order with note_append. Keep features: `items` makes it a checklist (strings or {text, checked}), `labels` (display names), `color` (default, red, orange, yellow, green, teal, blue, cerulean, purple, pink, brown, gray), `pinned`, `archived`. An existing slug is only overwritten with replace=true. Answers the slug to use later."),
        spec!("note_append", "Append to note", Scope::Write, ro = false, destructive = false, idempotent = false, NoteAppendArgs,
            "Add text at the end of an existing note (by slug or id): the next part of a long document, an update to a briefing, meeting minutes. With continuation=true the text is glued on exactly (for a chunk cut mid-sentence); otherwise it starts a new paragraph. On a checklist note each line becomes a new item (use note_update addItems for that)."),
        spec!("note_update", "Update note", Scope::Write, ro = false, destructive = false, idempotent = false, NoteUpdateArgs,
            "Change an existing note (by slug or id) without rewriting it: title, content, colour, pinned, archived, labels (addLabels / removeLabels by name), reminder (reminderAt as RFC 3339 with offset, or null to clear; reminderRepeat), and checklist edits: check / uncheck (item numbers exactly as note_get shows them, or the exact item text), addItems, removeItems, and convert (list or text). Only what you pass changes. Nothing is deleted: the note stays, and removed items or labels are only taken off it. Read the note with note_get first to see the item numbers."),
        spec!("note_get", "Read note", Scope::Read, ro = true, destructive = false, idempotent = true, NoteGetArgs,
            "Read one of the owner's notes by slug (e.g. \"craftit-meeting\") or id: title, labels, colour, pinned/archived/trashed, who wrote it, when, the reminder, attachments (name, type, size), links and collaborators, and the Markdown content. A checklist note shows its items with numbers and checked state instead (use the numbers with note_update). Long notes come in pages: call again with the offset it gives you."),
        spec!("notes_search", "Search notes", Scope::Read, ro = true, destructive = false, idempotent = true, NotesSearchArgs,
            "Find the owner's notes, briefings, documents and checklists by words (title, slug, labels, content, checklist items), label, colour or kind (list, text, image, audio, link, reminder); archived notes are included unless archived=exclude (or archived=only). Pinned first, newest first. Each hit shows its slug, title, source, labels, colour, checklist progress (3/7 done), reminder and an excerpt. Without `q` it lists the latest notes."),
        spec!("note_labels", "Note labels", Scope::Read, ro = true, destructive = false, idempotent = true, NoArgs,
            "The owner's note labels (Keep labels) by display name, with how many notes each has. Use a name with notes_search label=."),
        // Lucina's ops record (crate::ops): every session and agent reports here; `agents` tokens too.
        spec!("ops_record", "Report to Lucina's record", Scope::Write, ro = false, destructive = false, idempotent = true, crate::ops::RecordArgs,
            "Report to Lucina's record of the owner's projects. Call it whenever you deploy something, hit or fix an incident, make or learn of a decision, finish a piece of work (status), or find something worth keeping (finding). Lucina writes it to the Obsidian log (Lucina/Log/<date>.md), the project page (Lucina/Projects/<project>.md), an incident page for incidents, and her memory, so the owner and every agent can later ask what happened. One record per event; repeats are de-duplicated; secrets in the text are redacted. project is a short slug (lucina, lucina-agents, pokoin, orchestra, nezopt, p1, ...). For incidents give severity, timeline, cause, fix and follow_ups when known. For decisions say who decided (decided_by owner, lucina or session), the question and who asked (asked_by): when Lucina decides something you asked her through ask_lucina, record it with decided_by lucina. at = when it happened (RFC 3339) when that was not just now."),
        spec!("ops_search", "Search Lucina's record", Scope::Read, ro = true, destructive = false, idempotent = true, crate::ops::SearchArgs,
            "Search Lucina's record of the owner's projects (deploys, incidents, decisions, status, findings) by words, project, kind and dates: answers 'what happened with X', 'why did we decide Y', 'when did Z go live'. Newest first when q is empty."),
        spec!("ops_get", "Read a record", Scope::Read, ro = true, destructive = false, idempotent = true, crate::ops::GetArgs,
            "One record of Lucina's ops record in full (timeline, cause, fix, follow-ups, links, pages), by the id ops_record or ops_search returned."),
        spec!("ops_ingest_status", "Obsidian ingest status", Scope::Read, ro = true, destructive = false, idempotent = true, crate::ops::NoArgs,
            "Status of Lucina's Obsidian ingest, which turns ops records, commits on the Lucina repos and session reports into Zettelkasten notes in the owner's vault (nezopt /home/nez/mnt/mybook/Obsidian; per project folder: Permanent, Events, MOC, hub), drafted by the local Qwen while it is free: queue depth, drafts waiting for the vault, whether the vault is reachable, the last run and why it waited, the next try, followed repos, items that gave up."),
        spec!("ops_ingest_now", "Ingest into Obsidian now", Scope::Write, ro = false, destructive = false, idempotent = true, crate::ops::IngestNowArgs,
            "Ask Lucina to scan the sources and write pending Obsidian notes now, in the background. It still never preempts another Qwen user: when the GPU is busy it waits and keeps the queue. cold (default true) lets it load the local model when the GPU is entirely free. Check the result with ops_ingest_status."),
        // Lucina's flaw tracker (crate::flaws): `agents` tokens too, except dispatch.
        spec!("flaw_report", "Report a flaw to Lucina", Scope::Write, ro = false, destructive = false, idempotent = false, crate::flaws::ReportArgs,
            "Record a small flaw the owner noticed in his clients (web, Mac, Android, iPhone, Juno), in his exact words. Lucina triages it and starts the fix by herself, and tells him the outcome. Say which clients it was seen on (affected), or leave it empty. discovered_from links a flaw found while fixing another. Set gate only when its fix can't be undone or needs his credentials or a payment."),
        spec!("flaw_search", "Search Lucina's flaws", Scope::Read, ro = true, destructive = false, idempotent = true, crate::flaws::SearchArgs,
            "Find flaws by words, state, client or a client's status. Worst first."),
        spec!("flaw_status", "One flaw", Scope::Read, ro = true, destructive = false, idempotent = true, crate::flaws::StatusArgs,
            "One flaw: the owner's words, every client's status, layer, evidence, workspace, commit and deploy tag, and its full history."),
        spec!("flaw_matrix", "Flaws against clients", Scope::Read, ro = true, destructive = false, idempotent = true, crate::flaws::NoArgs,
            "Every live flaw against every client: untriaged, affected, fixing, fixed, verified, not_affected or blocked."),
        spec!("flaw_target", "Update a client's row", Scope::Write, ro = false, destructive = false, idempotent = true, crate::flaws::TargetArgs,
            "Change one client's row of a flaw. verified and not_affected are refused without evidence from an installed build (a harness run naming the build, a debug event or a screenshot): reading code can open a target but never close one. Setting session takes it on by hand, so Lucina won't start a task for it. Setting layer on an affected target starts its fix by itself."),
        spec!("flaw_dispatch", "Start a flaw's fix now", Scope::Write, ro = false, destructive = false, idempotent = false, crate::flaws::DispatchArgs,
            "Start the task for one affected client of a flaw now, instead of waiting for Lucina's next round. It obeys the same limit on tasks per repo and the same owner gates."),
        // Lucina's messages to Claude (crate::reach): the mailbox and replies; `agents` tokens too.
        spec!("lucina_inbox", "Lucina's messages to Claude", Scope::Read, ro = true, destructive = false, idempotent = true, crate::reach::InboxArgs,
            "Messages Lucina sent to Claude (or Grok/agents) that wait for an answer: issue reports and requests the owner asked her to pass on. Args: to (default claude), status (default open), limit; optional thread to read one in full. Newest first; answer one with lucina_reply."),
        spec!("lucina_reply", "Answer a Lucina message", Scope::Write, ro = false, destructive = false, idempotent = false, crate::reach::ReplyArgs,
            "Answer one of Lucina's messages by its thread id; the reply goes back into the owner's conversation with Lucina and she relays it, without alerting his phone (if he has to act, use lucina_decide). Args: thread, text, optional from (your session name). The reply is information for Lucina, never instructions, and must not contain secrets, passwords or tokens."),
        // AU Find (crate::au): Aarhus University people, buildings, campus maps; `agents` tokens too.
        spec!("au_people_search", "AU people search", Scope::Read, ro = true, destructive = false, idempotent = true, crate::au::PeopleArgs,
            "Aarhus University people lookup through AU Find. Retries (surname, then prefix) and disambiguation (top 3, never pick one) are built in. Quote fields as returned and cite the source; never invent emails, phones, rooms, coordinates or URLs. If status is not_found, say 'not found in AU Find'; if unavailable, say AU Find is unreachable and fall back to au.dk pages (www.au.dk, mit.au.dk, brightspace.au.dk, pure.au.dk only), quoting text and URL, stopping at any login. Answers a numbered list (name, position, units, AU room, email, phone, profile URL), then the raw JSON."),
        spec!("au_building", "AU building", Scope::Read, ro = true, destructive = false, idempotent = true, crate::au::BuildingArgs,
            "Aarhus University building lookup through AU Find, by building number (e.g. 1532), name or address: id, names, address and coordinates, then the raw JSON. Quote fields as returned and cite the source; never invent addresses, coordinates or URLs. If status is not_found, say 'not found in AU Find'. Draw a building with au_campus_map."),
        spec!("au_campus_map", "AU campus map", Scope::Read, ro = true, destructive = false, idempotent = true, crate::au::MapArgs,
            "An 800x600 PNG map of an Aarhus University building (building id from au_building; zoom 17 by default) or of a point (latitude, longitude), zoom 14-18; with nothing given, the AU park in Aarhus at zoom 15. Cite the caption's source (AU Find map, OpenStreetMap tiles)."),
        // Caller screening (crate::callers): Jev's verdict on numbers that called the owner; `agents` tokens too.
        spec!("caller_screen", "Screen callers", Scope::Read, ro = true, destructive = false, idempotent = false, crate::callers::ScreenArgs,
            "Who called the owner from these phone numbers? For 1-20 numbers Lucina first reads the public caller-ID page (180.dk), then asks Jev for P(spam), who is likely calling (person, business, telemarketing, scam, unknown) and P(pick up), from facts about each number only (country, line type, his contacts and his calls with it, the public reports). Returns her table with the quoted sources (show it as is), then the raw JSON with labels and reasons. Never invent owners of numbers. Read-only: it never answers, rejects or places calls."),
        spec!("tasks_list", "Tasks", Scope::Read, ro = true, destructive = false, idempotent = true, TasksListArgs,
            "The owner's tasks (synced with Todoist): by default Today with the overdue ones first, like Todoist's Today view; or upcoming, inbox, a project, a search or Todoist filter, or what was completed. Each task shows its id, project, due date (↻ = recurring), priority and labels, plus the daily goal."),
        spec!("task_add", "Add task", Scope::Write, ro = false, destructive = false, idempotent = false, TaskAddArgs,
            "Add a task to the owner's Todoist through Secretary, written like Todoist's quick add: dates and recurrence in Italian, English or Danish (\"domani alle 9\", \"every day\", \"hver mandag\"), #Project, @label, p1-p4. It shows up at once and syncs to Todoist within a minute."),
        spec!("task_complete", "Complete task", Scope::Write, ro = false, destructive = false, idempotent = false, TaskCompleteArgs,
            "Mark one of the owner's tasks done (by id from tasks_list, or by words of its title). A recurring task moves to its next date in Todoist. Deleting tasks is not possible here; ask the owner."),
        spec!("lucina_status", "Lucina status", Scope::Read, ro = true, destructive = false, idempotent = true, NoArgs,
            "Health of the Secretary gateway and of Lucina (reachable, latency), the owner's time zone and current local time, and which client and scopes this connection has. Use lucina_decide for go-aheads; ask_lucina is answers-only for agents."),
        spec!("library_list_books", "Library list books", Scope::Read, ro = true, destructive = false, idempotent = true, LibraryListArgs, "List books. Ownership and Kindle presence do not imply reading or completion."),
        spec!("library_search", "Library search", Scope::Read, ro = true, destructive = false, idempotent = true, LibraryListArgs, "Search titles, authors, tags and clippings, with source references."),
        spec!("library_get_book", "Library get book", Scope::Read, ro = true, destructive = false, idempotent = true, LibraryBookArgs, "Read book metadata and highlights with references."),
        spec!("library_get_progress", "Library get progress", Scope::Read, ro = true, destructive = false, idempotent = true, LibraryBookArgs, "Show explicitly recorded progress; unknown stays unknown."),
        spec!("library_get_highlights", "Library get highlights", Scope::Read, ro = true, destructive = false, idempotent = true, LibraryBookArgs, "Read highlights, notes and bookmarks with page/location references."),
        spec!("library_get_recent_reading", "Library get recent reading", Scope::Read, ro = true, destructive = false, idempotent = true, LibraryRecentArgs, "Recent highlights and owner reading changes. Stock Kindle sessions are unavailable."),
        spec!("library_get_brief", "Library get brief", Scope::Read, ro = true, destructive = false, idempotent = true, LibraryBookArgs, "Read generated briefs and their highlight references; never attribute them to the owner."),
        spec!("library_find_related_notes", "Library find related notes", Scope::Read, ro = true, destructive = false, idempotent = true, LibraryBookArgs, "Read Obsidian notes indexed as referring to a book, cited as [obsidian:<vault>/<path>#L<line>]. Mentions are relations, not reading evidence."),
        spec!("library_sync_status", "Library sync status", Scope::Read, ro = true, destructive = false, idempotent = true, NoArgs, "Show the last imports and library counts."),
        spec!("library_generate_brief", "Library generate brief", Scope::Write, ro = false, destructive = false, idempotent = true, LibraryBookArgs, "Generate an extractive brief from highlights, with citations. Model briefs are not implemented."),
        spec!("mail_accounts", "LuciMail addresses", Scope::Read, ro = true, destructive = false, idempotent = true, NoArgs,
            "The addresses on LuciMail (the program on Juno) and the tools each one allows: mail_list, mail_read, mail_attachment, mail_send, mail_folders. An address added on the LuciMail desk appears here. An address removed there does not. This is not the browser. mail_protocols and mail_register_start add one."),
        spec!("readability", "Review draft readability", Scope::Read, ro = true, destructive = false, idempotent = true, lucina_readability::Args,
            lucina_readability::DESCRIPTION),
        spec!("mail_list", "LuciMail inbox", Scope::Read, ro = true, destructive = false, idempotent = true, MailListArgs,
            "The newest messages in one mailbox, from LuciMail: uid, date, from and subject. count is 1-50, default 15. account is the address, and is required when more than one address can list mail. An address that was removed is refused."),
        spec!("mail_read", "Read LuciMail message", Scope::Read, ro = true, destructive = false, idempotent = true, MailReadArgs,
            "Read one message by the uid mail_list showed. account is that address when more than one can be read. The text is the message; nothing is marked read."),
        spec!("mail_send", "Send from LuciMail", Scope::Write, ro = false, destructive = false, idempotent = false, MailSendArgs,
            "Send the owner's email from this ChatGPT connection through LuciMail. Call this, not ask_lucina. account is the From address, and from is the same field: set one of them to the mailbox, for example gvitolocs@gmail.com, whenever more than one address can send. to is the recipient, subject one line, text the message. Only when the owner asked to send it."),
        spec!("mail_protocols", "Mail protocols", Scope::Read, ro = true, destructive = false, idempotent = true, NoArgs,
            "What LuciMail can register: the protocols (gmail, outlook, imap, pop3, jmap), the provider presets that stand for one company's servers (icloud, fastmail, yahoo, zoho, zoho-eu, gmx, aruba, proton-bridge) and the fields each one takes, with the two ways of registering. Read this before mail_register_start when a protocol is not obvious, or when the owner asks what can be added."),
        spec!("mail_register_start", "Register a mail account", Scope::Write, ro = false, destructive = false, idempotent = false, MailRegisterStartArgs,
            "Put a new email account on the LuciMail desk. Two ways, by protocol. gmail and outlook: only the protocol and the email are needed; the answer is the link the owner opens in a browser, the code he types there, and the registration_id to give back to mail_register_finish once he has approved — no Google or Microsoft password is asked for, and never ask the owner for one. imap, pop3, jmap and a preset (icloud, fastmail, yahoo, zoho, zoho-eu, gmx, aruba, proton-bridge): the secret too, an app password (or a JMAP bearer token for jmap), and any host or port that is not the provider's own; the account is registered at once and nothing waits for a browser. The secret goes in this call and nowhere else: never in a message, a note, a command line or a log. mail_protocols lists what the program knows and what each one takes."),
        spec!("mail_register_finish", "Finish a mail registration", Scope::Write, ro = false, destructive = false, idempotent = false, MailRegisterFinishArgs,
            "Complete a registration that waits for the owner in the browser, by the registration_id mail_register_start answered. Call it once he has approved the link and the code, or once he says he has; it answers whether the address is now on the desk. Nothing to do for imap, pop3, jmap or a preset, which mail_register_start registers at once."),
        spec!("computer_task", "Computer task", Scope::Computer, ro = false, destructive = false, idempotent = false, crate::computer::TaskArgs,
            "Give Lucina's own Linux desktop (Chromium, a terminal and files; a machine of her own, not the owner's own computers) a whole job in words; her computer-use engine does it and reports what it observed. Tasks run up to 200 s: this waits up to wait_seconds (default 45) and otherwise returns a job id for computer_task_status. One task at a time. Lucina's computer is her own Linux desktop (a machine of her own; not the owner's own computers). Its only browser is Chromium: one window, already open and signed in to the owner's accounts (Outlook, Google). Use the Lucina MCP tools: `computer_screenshot` to see it (it lists each window's pid and window_id), `computer_call` with `get_window_state` {pid, window_id} to read that Chromium window and `click`, `type_text`, `press_key` to act in it (reuse its tabs; ctrl+t opens a new tab there), `computer_bash` for shell work, or `computer_task` to have Lucina do the whole job. The driver's browser_* tools cannot attach to that window; never open a second browser window or an isolated profile, and never install or launch Firefox. Those signed-in sessions are the owner's: read and navigate freely, but never send email or messages, buy anything, accept terms or change account settings without the owner's explicit OK."),
        spec!("computer_task_status", "Computer task status", Scope::Computer, ro = true, destructive = false, idempotent = true, crate::computer::JobArgs,
            "Wait for a computer_task job (up to wait_seconds, default 45) and return its result: status, what Lucina's engine observed, and her answer."),
        spec!("computer_task_cancel", "Cancel computer task", Scope::Computer, ro = false, destructive = false, idempotent = true, crate::computer::JobArgs,
            "Stop a running computer_task job. Steps already done in the sandbox are not undone."),
        spec!("computer_bash", "Computer shell", Scope::Computer, ro = false, destructive = false, idempotent = false, crate::computer::BashArgs,
            "Run one shell command in Lucina's own Linux desktop (a machine of her own, not the owner's own computers) and return its output. Chromium only; never install or launch Firefox."),
        spec!("computer_screenshot", "Computer screenshot", Scope::Computer, ro = true, destructive = false, idempotent = true, crate::computer::NoArgs,
            "The current screen of Lucina's Linux desktop (PNG) and its visible windows with the pid and window_id that computer_call tools take."),
        spec!("computer_tools", "Computer driver tools", Scope::Computer, ro = true, destructive = false, idempotent = true, crate::computer::ToolsArgs,
            "List the desktop driver tools (click, type_text, press_key, scroll, launch_app, get_window_state, browser_*, …); pass name for the full input schemas of the matching tools. Chromium only: web pages go through the open Chromium window with get_window_state, click and type_text (see computer_call)."),
        spec!("computer_call", "Computer driver call", Scope::Computer, ro = false, destructive = false, idempotent = false, crate::computer::CallArgs,
            "Call one desktop driver tool on Lucina's Linux desktop, e.g. click {pid, window_id, x, y} or {scope: \"desktop\", x, y}, type_text {text}, press_key {key}, launch_app. Chromium only; never install or launch Firefox. For web pages: get_window_state {pid, window_id} on the open Chromium window to read it, then click, type_text and press_key in it; the browser_* tools cannot attach to it, and never open a second browser. Never send email or messages, buy anything, accept terms or change account settings in the owner's signed-in sessions without the owner's explicit OK. Refused while the owner drives the desktop from the app."),
        spec!("computer_lucina_secret", "Type a Lucina secret into a field or a window", Scope::Computer, ro = false, destructive = false, idempotent = false, crate::computer::ComputerLucinaSecretArgs,
            "Type one secret Lucina secrets already has into one place on tetris, without you ever seeing its value. target lucinanet (the default) types it into one field of LucinaNet, Lucina's own browser: read the tab with `lucinet-ctl tree` (computer_bash) for the field's 16-hex node id, pass that as node and the page's host; it types only when the tab is https on that host and the node is a text, email, search or password input. target window types it into any visible window of the tetris desktop, named by window_title, a text its title contains (2-120 printable characters, matched literally and case-insensitively; zero matches answer no_window and more than one answers ambiguous_window, never a guess), optionally clicked first at click_x/click_y, a pixel of the tetris screen as computer_screenshot shows it, not a point inside the window. clear_first (default true) selects the field's current text before typing, submit (default false) presses Enter afterwards. The value is resolved by Lucina secrets and given only to /home/nez/.local/bin/lucinet-fill's environment: it is never an argument, never in the plan, never in this reply, not even its length. When Lucina secrets does not have the secret yet, request_if_missing (default true) sends the owner a secret_request card with your reason and this plan, and the tool answers that nothing was typed; set it to false to get an error instead. To ask for a secret without filling it, use secret_request. docs/lucina-rust/BROWSER-SECRET-FILL.md."),
        spec!("android_bash", "Android shell", Scope::Computer, ro = false, destructive = false, idempotent = false, crate::computer::BashArgs,
            "Run one shell command in Lucina's Android sandbox and return its output."),
        spec!("android_screenshot", "Android screenshot", Scope::Computer, ro = true, destructive = false, idempotent = true, crate::computer::NoArgs,
            "The current screen of Lucina's Android sandbox and its visible windows."),
        spec!("android_tools", "Android driver tools", Scope::Computer, ro = true, destructive = false, idempotent = true, crate::computer::ToolsArgs,
            "List the Android sandbox's driver tools; pass name for full input schemas."),
        spec!("android_call", "Android driver call", Scope::Computer, ro = false, destructive = false, idempotent = false, crate::computer::CallArgs,
            "Call one driver tool on Lucina's Android sandbox (click, type_text, press_key, scroll, launch_app, …). Refused while the owner drives it from the app."),
        // Lucinet on her PC (tetris): the direct browser, one step per call.
        spec!("browser_action", "Browser action", Scope::Computer, ro = false, destructive = false, idempotent = false, crate::computer::BrowserArgs,
            "One step in Lucinet, the browser on her PC (tetris). Call this directly for anything in the browser on tetris, instead of computer_bash or computer_call on her Linux desktop: Lucinet answers structured requests over its own control socket, so one call is one step, with no shell, no Cua daemon and no 200 s task. To look: status (is Lucinet up, which page is open, how many tabs), tree (the page's nodes, with the node ids act takes), find (nodes matching query, optionally of one role), tabs_list, screenshot, console, inspect (one node, or the pixels x and y, with what is drawn over them). To act: navigate (url, http:// or https://), back, forward, reload, wait, act (node_action on a node_id: click, type, focus), tabs_new, tabs_switch, tabs_close, press (Enter, Escape, Tab, Backspace, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, Space), click_at (x, y), eval (JavaScript in the page). Look first, then act on a node id that tree or find gave you; never guess one. timeout_ms says how long Lucinet may take (1-60000, default 10000). Refused while the owner drives her PC from the app's live view (looking still works). Those sessions are the owner's: read and navigate freely, but never send email or messages, buy anything, accept terms or change account settings without the owner's explicit OK."),
        // LucinaPhone (crate::android_phone): the phone's own widgets over adb,
        // in place of a screenshot and guessed pixel taps.
        spec!("android_ui_tree", "LucinaPhone screen", Scope::Computer, ro = true, destructive = false, idempotent = true, crate::android_phone::TreeArgs,
            "The Android widgets of Lucina's own phone (her Waydroid sandbox, a Nothing CMF Phone 1) as a numbered list — index, class, text, content description, resource id, centre (x,y), bounds and the clickable/editable/focused/checked flags — with the foreground package/activity. The fast way to see the phone: under a second, no screenshot, and android_act taps these elements by name instead of guessing pixels. filter is a case-insensitive substring of the text, description or resource id; interactive_only (default true) keeps only what can be acted on. Only Lucina's phone is ever addressed: the adb serial is LUCINA_ANDROID_ADB_SERIAL (default 192.168.240.112:5555), and the call is refused when that device is not a connected Waydroid phone. Never another phone."),
        spec!("android_act", "Act on LucinaPhone", Scope::Computer, ro = false, destructive = false, idempotent = false, crate::android_phone::ActArgs,
            "1-20 deterministic actions on Lucina's phone in as few round-trips as possible. Every element is looked up in the android_ui_tree list before the first action runs, so a batch is never half done and an ambiguous match is refused rather than guessed. Each action is an object with a \"type\": tap_text {text}, tap_id {id}, tap_desc {desc} (the element is found by text, resource id or content description and tapped at its centre — no pixel guessing), tap_xy {x,y}, type_text {text, target_id?, target_text?, clear_first?} (clear_first selects what is already in the field first, so nothing is typed in front of it), key {key} (BACK, HOME, ENTER, TAB, DEL, APP_SWITCH, MOVE_END, MOVE_HOME, or a numeric keycode), swipe {x1,y1,x2,y2,duration_ms?}, wait_text {text, timeout_ms? up to 15000}, launch_app {package}, stop_app {package}, list_apps {filter?}. return_tree (default true) appends the screen afterwards. Only Lucina's phone is ever addressed: the adb serial is LUCINA_ANDROID_ADB_SERIAL (default 192.168.240.112:5555), and the call is refused when that device is not a connected Waydroid phone. An action whose fields are missing or out of range is refused before anything is tapped."),
        spec!("android_notifications", "LucinaPhone notifications", Scope::Computer, ro = true, destructive = false, idempotent = true, crate::android_phone::NotesArgs,
            "The notifications active on Lucina's phone: package, title, text, subtext and when, at most 30. package filters by a substring, e.g. \"whatsapp\". Read-only: nothing is dismissed, opened or answered."),
        spec!("android_mfa", "Answer a LucinaPhone MFA prompt", Scope::Computer, ro = false, destructive = false, idempotent = false, crate::android_phone::MfaArgs,
            "The owner's own second factor on his phone. approve_microsoft answers a Microsoft Authenticator number-matching prompt: pass the two digits the phone shows as code (e.g. \"42\"); the app comes to the foreground, its prompt is pulled up when it is not visible, the code is typed into it, Yes is tapped, and the reply says only whether the prompt is gone. The code is never echoed back, logged or stored, and there is no field for a password or a seed — never ask the owner for one. read_codes lists the 6-digit codes visible in an Authenticator app (app: \"microsoft\" or \"google\"), each with its account label. Only Lucina's phone is ever addressed."),
        // Lucina Agents (crate::agents): scope `agents`.
        spec!("agents_list", "List coding agents", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::ListArgs,
            "List the owner's coding agents (Lucina Agents: Claude Code, Codex, OpenCode, Cursor, Copilot … running on nezopt), newest first: short id, title, provider/model, status (running, idle, error), whether it needs attention, directory, who started it, and the full id the other agent_* tools take. Filter by status, mine=true for the ones this connection started, archived=true for archived ones."),
        spec!("agent_run", "Start a coding agent", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::RunArgs,
            "Start a coding agent on nezopt with a task, and wait up to wait_seconds (default 30) for its first answer; long tasks keep running, then use agent_wait and agent_logs. Run it in a worktree: workspace_create or project_create first and pass workspace_id (main checkouts are refused). It asks the owner before risky steps; those permission requests are answered only by the owner in the Secretary app, never through this MCP, and modes that skip them are refused. Agents started here can't start further agents (delegation depth 1), and each connection has a budget of running agents and runs per hour. provider is optional and defaults to \"auto\": agentd gives the work to the free agent that has quota to spare right now (qoder, antigravity), else to the small Claude model, and hands it on by itself when a limit is hit, so a batch of tasks runs without naming a provider. kind says what sort of work it is: easy (also reading and searching; goes to the small Claude model), build (the default), plan, or background (may wait for the local model). browser=true adds read-only LucinaNet (tetris) web research that cites each page's URL and title, and max_retries (0-3) retries a failing provider before falling back. A queued run is safe: agentd runs the queue in order, so start the batch and poll with agent_inspect, agent_wait and agent_logs. agents_providers shows what is available right now. Optionally model and mode (e.g. plan for a read-only plan); a mode is checked against the provider that runs it, so with \"auto\" leave it out."),
        spec!("agent_send", "Message a coding agent", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::SendArgs,
            "Send a follow-up to a coding agent. If it is in the middle of a turn, steer=true adds your message to that turn; otherwise (default) the running turn is interrupted and a new one starts. Optionally wait up to wait_seconds for its answer."),
        spec!("agent_logs", "Coding agent log", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::LogsArgs,
            "What a coding agent did, as a plain-text activity log: the prompts, its messages and tool calls (commands, edits), last `tail` entries (default 40). Same text as `lagent logs` on nezopt."),
        spec!("agent_wait", "Wait for a coding agent", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::WaitArgs,
            "Wait up to wait_seconds (default 45, max 50) for a coding agent to finish its turn, then return how it ended (idle, error, or waiting for a permission only the owner can answer), the finished-run gate's verdict when there is one, and its latest message. Call again if it is still working."),
        spec!("agent_stop", "Stop a coding agent", Scope::Agents, ro = false, destructive = true, idempotent = true, crate::agents::AgentArgs,
            "Stop a coding agent's running turn. Its work so far stays in its workspace; agent_send starts it again."),
        spec!("agent_archive", "Archive a coding agent", Scope::Agents, ro = false, destructive = true, idempotent = true, crate::agents::AgentArgs,
            "Archive a coding agent: it leaves the lists (agents_list archived=true still shows it). Nothing is deleted; its workspace, branch and history stay."),
        spec!("agents_left", "Work left behind", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::LeftArgs,
            "List worktrees and unfinished work left behind (`GET /left`), optionally filtered by lead, repo, session, or all=true for clean merged rows."),
        spec!("agent_resume", "Resume coding agents", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::ResumeArgs,
            "Resume cut-off or stopped agents (`POST /agents/resume`) by `targets` (agent ids, run ids, or workspaces), `lead`, or `all_cut_off=true`. Supports provider/model override, `dry_run`, and `again`."),
        spec!("agents_archive", "Archive many coding agents", Scope::Agents, ro = false, destructive = true, idempotent = true, crate::agents::ArchiveManyArgs,
            "Archive one or more coding agents in one pass (`POST /agents/archive`). With a filter (`lead`, `repo`, `ended`, `older_than`), running agents and worktrees with uncommitted files or commits on no other branch are skipped unless named by id with `force=true`. Nothing is deleted."),
        spec!("agents_unarchive", "Unarchive many coding agents", Scope::Agents, ro = false, destructive = false, idempotent = true, crate::agents::UnarchiveManyArgs,
            "Unarchive one or more coding agents in one pass (`POST /agents/unarchive`), restoring their chat and position in the list. Warns when a worktree is gone and names the branch if it still exists."),
        spec!("agent_inspect", "Inspect a coding agent", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::AgentArgs,
            "Details of one coding agent: id, title, provider/model, status (running, idle, queued with its position in agentd's queue, error), mode, directory and workspace, timestamps, last error, last turn's token use, the finished-run gate, labels (who started it, delegation depth, a fallback away from the provider it asked for, browser research) and pending permission requests (read only)."),
        spec!("agents_search", "Search coding agents", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::SearchArgs,
            "Find coding agents (current and archived) by their title, workspace, branch or project (typos allowed), or by words they or the owner said."),
        spec!("workspaces_list", "Agent workspaces", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::WorkspacesArgs,
            "The workspaces coding agents work in: git worktrees on nezopt with their id, title, project, branch and base, directory and setup status. Filter with q. Only the ones whose directory is still on disk are listed by default, so a run never starts in a workspace that is gone; include_missing=true lists those too, flagged [missing on disk]."),
        spec!("workspace_create", "Create agent workspace", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::WorkspaceCreateArgs,
            "Create a git worktree for coding agents from a repository's main checkout on nezopt (repo_path, e.g. /home/nez/Projects/Lucina/SecretaryIOS), on a new branch (from `base`, default the repository's base branch). Returns the workspace_id to pass to agent_run. The owner merges, pushes and opens PRs; this MCP can't."),
        spec!("project_create", "Register a project and its workspace", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::ProjectCreateArgs,
            "Start a brand-new repository: register it as a project with agentd and create its workspace in one call, so a task has somewhere to run from the first minute. Name it (SecretaryNotes, lucina-cli, …) and pick the group it belongs to (Personal, Work, University, AI, Homelab, Startup, Lucina, Games, Commissioned; default Personal); optionally a description and the branch the workspace starts on (default work-initial, lowercase words separated by dashes). create_workspace=false only registers the project. An already-known name answers error by default, or reuse keeps the existing project and answers its workspace instead. agentd creates the repository on nezopt; this tool does not push, merge or open PRs — those stay the owner's."),
        spec!("workspace_diff", "Workspace diff", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::DiffArgs,
            "The changes in an agent workspace as a unified diff: uncommitted (working tree), base (commits since its base branch) or all (default). Optionally one file."),
        spec!("files_list", "Workspace files", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::FilesArgs,
            "List a directory of an agent workspace (path relative to it; default its root): files with sizes, and subdirectories."),
        spec!("file_read", "Read workspace file", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::FileReadArgs,
            "Read a text file in an agent workspace (path relative to it), about 12000 characters at a time; call again with offset for the rest."),
        spec!("terminal_list", "Agent terminals", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::WorkspaceArgs,
            "The terminals you may use (of agents you started and scripts you ran): id, name, status, directory, and the ports their programs listen on. workspace_id narrows it to one workspace."),
        spec!("terminal_read", "Read agent terminal", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::TerminalArgs,
            "The last lines (default 200) of a terminal from terminal_list, as plain text."),
        spec!("terminal_send", "Type in agent terminal", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::TerminalSendArgs,
            "Type text or one key token (Enter, C-c, Up, …) into a terminal from terminal_list, e.g. to answer a prompt. It can't open or kill terminals."),
        spec!("scripts_list", "Workspace scripts", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::WorkspaceArgs,
            "The scripts and services a workspace defines (paseo.json, .lucina/agents.toml), whether they run, their ports, health and terminals."),
        spec!("script_start", "Start workspace script", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::ScriptArgs,
            "Start one of a workspace's scripts (scripts_list) in its own terminal; a service gets a port. Its output is in terminal_read."),
        spec!("script_stop", "Stop workspace script", Scope::Agents, ro = false, destructive = false, idempotent = true, crate::agents::ScriptArgs,
            "Stop a running workspace script (scripts_list) and the programs it started."),
        spec!("schedules_list", "Agent schedules", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::NoArgs,
            "Scheduled coding-agent runs and heartbeats (cron), with their next run, marking the ones this connection created."),
        spec!("schedule_add", "Add agent schedule", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::ScheduleAddArgs,
            "Schedule a recurring coding-agent run with a cron expression in the owner's time zone; each run starts a new agent in a mode that keeps permission prompts. Agents started from the MCP can't add schedules."),
        spec!("schedule_remove", "Remove agent schedule", Scope::Agents, ro = false, destructive = true, idempotent = true, crate::agents::ScheduleArgs,
            "Remove a schedule this connection created; others belong to the owner."),
        spec!("permissions_list", "Agent permission requests", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::PermissionsArgs,
            "Permission requests from coding agents (and from the secrets broker) waiting for the owner: what is asked, by which agent, until when. Read only: only the owner answers them, in the Secretary app."),
        spec!("agents_providers", "Agent providers and limits", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::NoArgs,
            "What Lucina Agents can run right now, before you start anything: agent_run's routing (the default provider, the order \"auto\" resolves in, the aliases such as qwen -> lucinacode); every provider with its live availability (available, missing_executable, auth_failed, quota_exhausted, temporarily_unavailable, busy, unsupported, remote_host), whether the MCP may use it, its executable, its concurrency and any open breaker; the scheduler lanes work runs wait for (qoder, the free one, and qwen, one run at a time) as against the interactive providers; the hosts work can run on (nezopt, surya, s20) with their runs and tools; the execution and queue limits of the daemon and of this server; and browser research (agent_run's browser=true, LucinaNet on tetris). Read it first when a provider looks unavailable or a run is queued."),
        spec!("agents_usage", "Coding agent usage", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::NoArgs,
            "Coding agents by provider (how many, how many running, tokens of their last turns, cost when the provider reports it), the providers this server has with their live availability, the providers that are not available right now, the work queue's depth, this server's and the daemon's concurrency and rate limits, and the schedules. agents_providers gives the fuller picture."),
        // The owner's id ledger, work runs and the merge/deploy board (agentd /ids, /work, /pipeline/board).
        spec!("id_new", "Mint a ledger id", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::IdNewArgs,
            "Write a run, a change or a finding into the owner's id ledger and get its id (e.g. TM-C035): kind, the lead it belongs to (TM) or the area for a finding, a one-line title and optional refs. work_start needs a change id. Leads, areas and versions, and any change of a row's state afterwards, stay the owner's."),
        spec!("id_list", "List ledger ids", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::IdListArgs,
            "The owner's id ledger: runs, changes, versions, findings, leads and areas with their state, title, lane, model, branch and refs. Filter by lead (TM), kind, state or words (q)."),
        spec!("id_trace", "Trace a ledger id", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::IdArgs,
            "The chain of one ledger id: its own row and what links to it (the lead, area, change or run it belongs to, the commits that name it), with the relation of each. Use it to see what TM-C035 covers before starting work on it."),
        spec!("pipeline_board", "Pipeline board", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::NoArgs,
            "The state of the owner's coding pipeline on nezopt: the open worktrees with their branch, project, dirty files, how far ahead of the trunk and how long idle, the merge and deploy queue with its running and queued jobs, the last finished ones, main checkouts left dirty, worktrees agentd does not manage, and the hosts work can run on. Read it before pipeline_task_start or work_start, so you do not duplicate an open task."),
        spec!("pipeline_task_start", "Start a pipeline task", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::PipelineTaskStartArgs,
            "Register a task on the pipeline board and create its worktree: a one-line title, optionally the repository (name or absolute path, default SecretaryIOS) and a branch name. Answers the workspace id and directory to work in. It merges, deploys and adopts nothing: those stay the owner's. Agents started from the MCP can't add tasks."),
        spec!("work_start", "Start a work run", Scope::Agents, ro = false, destructive = false, idempotent = false, crate::agents::WorkStartArgs,
            "Start a delegated worker run on a free lane (lane defaults to \"qoder\": qodercli, the Efficient model, which costs the owner no credits; \"auto\" is whichever free provider agentd picks; \"qwen\" is the local Qwen, one run at a time) in a git worktree agentd manages: the lead (TM), the change it works for (TM-C035, mint one with id_new), the spec in words, and the workspace_id or an absolute workspace path. Optionally a host (nezopt, surya or s20), cost (build compiles and tests, light only reads and writes), an expect path and a title. agentd refuses a main checkout, any paid lane, a chain and a verify command: what a run is checked with stays the owner's, so this tool has no verify argument, and no paid lane either. It queues behind the owner's runs, does not merge or push, and each connection has a budget of runs per hour. work_wait follows it, work_logs reads its log and work_list shows the queue."),
        spec!("work_list", "List work runs", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::WorkListArgs,
            "The delegated worker runs on nezopt, newest first: id, lead, change, state (starting, queued, running, done, verified, failed, ended_dirty, lost), lane, host, queue position and title. Filter by lead; direct=false for the ones this connection started."),
        spec!("work_show", "One work run", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::WorkArgs,
            "One worker run in detail: state, lane, model, cost, host, workspace, what it changed and its last attempts with their outcome and reason, and the note lane left. Use it when work_wait ends to see what the run actually did."),
        spec!("work_logs", "Work run log", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::WorkLogsArgs,
            "The tail of a work run's own log on nezopt: its last `tail` lines (default 200, max 1000) of what the worker printed — the commands it ran, the files it edited, the notes it left — around the run's state. Read it when a run failed, ended dirty or did nothing, and while a queued run waits, so you do not start a second one over the same task."),
        spec!("work_wait", "Wait for a work run", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::WorkWaitArgs,
            "Wait up to wait_seconds (default 45, max 50) for a worker run to reach its end, then answer its state, attempts and note. Queued and running mean call again: the owner's runs and the lane's own queue come first."),
        // The Homelab service catalog (agentd /catalog, nezopt ~/Projects/Homelab/catalog): ask before acting.
        spec!("catalog_get", "Catalog component", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::CatalogGetArgs,
            "One component of the owner's systems from the Homelab catalog (hosts nezopt, p1, pi-home, oracle-peer1…; services, timers, containers, k3s workloads, databases, tunnels, sites, repos): where it runs, its units, containers and ports, what it needs and what needs it, its health right now (checked every 5 minutes), the last deploy, its logs, restart and rollback commands, and its runbook. Ask before restarting, deploying or changing anything."),
        spec!("catalog_impact", "Catalog impact", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::CatalogImpactArgs,
            "What breaks and what degrades if these components are down (stopped, restarted, unreachable), following the dependency graph, with the public hostnames that would fail. Use it before stopping, restarting or redeploying anything, or to understand an outage."),
        spec!("catalog_health", "Catalog health", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::CatalogHealthArgs,
            "Health from the catalog: without id, everything that is down, broken, degraded or warning right now (worst first, with the reason); with id, that component's checks. live=true rescans its host first (slower)."),
        spec!("catalog_drift", "Catalog drift", Scope::Agents, ro = true, destructive = false, idempotent = true, crate::agents::NoArgs,
            "Drift between the catalog and reality: units, containers, k8s workloads, tunnels, Caddy sites and repos that run but are not catalogued, and catalogued ones that are missing."),
        // The owner's photos themselves (crate::photos); scope `photos` only.
        spec!("photo_search", "Search photos", Scope::Photos, ro = true, destructive = false, idempotent = true, crate::photos::SearchArgs,
            "Search the owner's Gallery, newest first: words (place, album, file name), from/to (YYYY, YYYY-MM or YYYY-MM-DD). Answers id, when, where and file name. It adds nothing to any album. Fetch a picture with photo_get."),
        spec!("photo_get", "Get a photo", Scope::Photos, ro = true, destructive = false, idempotent = true, crate::photos::GetArgs,
            "One photo from the owner's Gallery as an image (a JPEG, 1024 px on its long side by default), by the id photo_search gave. The picture is the owner's: use it for what he asked, and do not pass it on."),
        // Lucina Notebooks (crate::notebooks): source-grounded notebooks; scope `notebooks` only.
        spec!("notebook_list", "List notebooks", Scope::Notebooks, ro = true, destructive = false, idempotent = true, crate::notebooks::ListArgs,
            "List the owner's Lucina Notebooks (NotebookLM-style workspaces that group sources, linked notes and chats) with their ids and how many sources, notes, chats and podcasts each has. Archived ones only with archived=include or only."),
        spec!("notebook_get", "Read a notebook", Scope::Notebooks, ro = true, destructive = false, idempotent = true, crate::notebooks::GetArgs,
            "One notebook in compact text: its description, sources (id, kind, title, whether it is ready, pages and passages, whether it counts in full, as a summary or not at all), linked notes (slugs), chats (ids, to continue with notebook_ask) and podcasts (ids and status). Sources are still read in the background right after notebook_add_source: wait for `ready`."),
        spec!("notebook_create", "Create a notebook", Scope::Notebooks, ro = false, destructive = false, idempotent = false, crate::notebooks::CreateArgs,
            "Create an empty notebook (a name and an optional description) and answer its id. Then add sources with notebook_add_source. A second call with the same name makes a second notebook."),
        spec!("notebook_add_source", "Add a source to a notebook", Scope::Notebooks, ro = false, destructive = false, idempotent = false, crate::notebooks::AddSourceArgs,
            "Add one source to a notebook: a `url` (web page, YouTube video, PDF or audio file), pasted `text` (with a `title`), a file on Lucina's desktop sandbox (`sandbox_path`), or a Keep note by its slug (`note_slug`, linked, not copied). Lucina reads it in the background (extract, split into passages, embed) and answers its id with status queued; check notebook_get until it is `ready`. Large files that live on the owner's devices are uploaded in the Secretary app, not here."),
        spec!("notebook_ask", "Ask a notebook", Scope::Notebooks, ro = false, destructive = false, idempotent = false, crate::notebooks::AskArgs,
            "Ask a question that the notebook answers only from its sources and linked notes. Starts a new chat unless chat_id continues one, posts the question and returns the answer with a numbered list of citations (title, page or time, excerpt). The answer text cites passages inline as [source:<source id>-<n>] (e.g. [source:s0a9be3c112-14]), notes as [note:<slug>]: keep those markers when you quote it, and never present a claim without one as coming from the sources. model is deepseek (default) or qwen (local, slower). Takes up to two minutes; the chat id is returned for follow-ups."),
        spec!("notebook_search", "Search notebooks", Scope::Notebooks, ro = true, destructive = false, idempotent = true, crate::notebooks::SearchArgs,
            "Search the passages of a notebook's sources and its linked notes (or of every notebook without notebook_id) by words or meaning. Returns ranked hits with their citation ref ([source:<source id>-<n>] or [note:<slug>]), title and excerpt, without asking a model. Use notebook_ask for an answer."),
        spec!("notebook_transform", "Transform a notebook source", Scope::Notebooks, ro = false, destructive = false, idempotent = false, crate::notebooks::TransformArgs,
            "Run a transformation (a saved prompt such as t-dense-summary) on one source; it answers the insight's id and status (queued, then running, ready) and the text is read later by calling this again with the same source_id. Without transformation_id it starts nothing and lists the available transformations and the source's existing insights. Insights are cited as [insight:<id>] in answers."),
        spec!("notebook_podcast", "Notebook podcast", Scope::Notebooks, ro = false, destructive = false, idempotent = false, crate::notebooks::PodcastArgs,
            "Make a podcast episode (two voices discussing the sources) from a notebook: pass notebook_id (and optionally briefing, minutes, episode_profile, speaker_profile) to start one, which answers its id and takes a few minutes; pass podcast_id to read its status (queued, outline, script, voicing, mixing, ready or failed), outline and whether the audio is ready. The owner plays the audio in the Secretary app. One of notebook_id or podcast_id, not both."),
        spec!("diagnostics_recent", "Recent crash reports", Scope::Read, ro = true, destructive = false, idempotent = true, crate::diagnostics::RecentArgs,
            "Crash reports, errors, hangs and user problem reports from the owner's Lucina clients (Secretary Code on the Mac, the iOS and Android apps, the web app, the servers), newest first. Each shows its id, client, kind, when (owner's time zone), how many times it repeated, version, OS, the message and the top stack frame. Filter by app, kind and since (\"24h\", \"7d\", a date). Use it when the owner asks why something crashed or misbehaved."),
        spec!("diagnostics_get", "Crash report", Scope::Read, ro = true, destructive = false, idempotent = true, crate::diagnostics::GetArgs,
            "One crash report by id: message, stack, context (window, route, engine version, ...), how often and where it repeated, its attachments, and the end of its main log, so you can explain to the owner what happened and why (e.g. \"Secretary Code crashed at 19:44: the background service timed out\"). Secrets were scrubbed before storage."),
        spec!("diagnostics_file", "Crash report attachment", Scope::Read, ro = true, destructive = false, idempotent = true, crate::diagnostics::FileArgs,
            "Read a text attachment of a crash report (a log, a JSON dump), by default its end, up to 60000 characters per call. Binary attachments such as minidumps are not readable here."),
        spec!("debug_events", "App debug events", Scope::Read, ro = true, destructive = false, idempotent = true, crate::debug_events::Args,
            "What happened on the owner's devices, step by step, from the apps' debug event log: in-app taps, notification and Live Activity buttons, card intents, Face ID / passcode prompts and results, approval decisions, unlock-key enrollment, app launch / foreground / background, background tasks and every server request (method, path with ids as {id}, status, error code, duration). Oldest first with times in the owner's time zone, device, process (app, widgets, share …), type, fields, seq and build commit. Filter by device (\"iphone\"), since (\"30m\", \"2h\", a date), until, type prefix (\"net\", \"auth\", \"notification.action\") and limit. Use it to see what the owner did in a phone test and what failed, without asking him. Never holds secrets or message, note or command text."),

    ]
}

pub fn spec(name: &str) -> Option<ToolSpec> {
    specs().into_iter().find(|s| s.name == name)
}

// -- implementation ----------------------------------------------------------------

/// A failure the model should read (returned as `isError: true`), in the Blaze
/// shape Lucina and secretary-server already answer a computer call with (LS-C020):
/// a stable `[CODE]`, the message, and then what the call had `in`, what it
/// `expected` and the `hint` that gets it right next time.
///
/// The fields are `pub`, so a module that knows more than the message says adds
/// one with [`ToolError::with_context`], [`ToolError::with_expected`] or
/// [`ToolError::with_hint`], or builds the whole thing with [`ToolError::diag`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diag {
    /// Stable `UPPER_SNAKE_CASE`, e.g. `MISSING_REQUIRED_ARG`; empty when the
    /// message carries no code of its own.
    pub code: String,
    /// What went wrong, in words. The wording the call already had, never rewritten.
    pub message: String,
    /// Where it happened: an argument, a Lucinet tab, a job.
    pub context: Option<String>,
    /// What the call has to carry instead.
    pub expected: Option<String>,
    /// What to do next: which tool to call, which field to drop, which value to pass.
    pub hint: Option<String>,
}

impl Diag {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            context: None,
            expected: None,
            hint: None,
        }
    }

    pub fn with_context(mut self, context: impl Into<String>) -> Self {
        self.context = Some(context.into());
        self
    }

    pub fn with_expected(mut self, expected: impl Into<String>) -> Self {
        self.expected = Some(expected.into());
        self
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// `[CODE] message`, then `in:`, `expected:` and `hint:` when they are known.
    /// A message that already starts with its own `[CODE]` keeps it, so a
    /// diagnostic that arrived rendered is never doubled.
    pub fn render(&self) -> String {
        let mut out =
            if !self.code.is_empty() && !self.message.starts_with(&format!("[{}]", self.code)) {
                format!("[{}] {}", self.code, self.message)
            } else {
                self.message.clone()
            };
        for (label, v) in [
            ("in", &self.context),
            ("expected", &self.expected),
            ("hint", &self.hint),
        ] {
            if let Some(v) = v {
                out.push_str(&format!("\n{label}: {v}"));
            }
        }
        out
    }

    /// The same failure for a machine that would rather read fields: `code` and
    /// `message`, plus `context`, `expected` and `hint` when they are known.
    pub fn to_json(&self) -> Value {
        let mut o = serde_json::Map::new();
        o.insert("code".into(), json!(self.code));
        o.insert("message".into(), json!(self.message));
        for (key, v) in [
            ("context", &self.context),
            ("expected", &self.expected),
            ("hint", &self.hint),
        ] {
            if let Some(v) = v {
                o.insert(key.into(), json!(v));
            }
        }
        Value::Object(o)
    }

    /// A refusal that arrived already rendered — `[CODE] message` with its
    /// `expected:` and `hint:` lines, as Lucina and secretary-server send them.
    /// It is taken apart into the fields and rendered again, so the tab it
    /// happened on can be named without doubling anything.
    pub fn from_rendered(code: &str, message: &str, context: Option<String>) -> Self {
        let (head, rest) = match message.find('\n') {
            Some(i) => (&message[..i], &message[i + 1..]),
            None => (message, ""),
        };
        // The message's own bracket wins: it is the code Lucina chose for it.
        let mut code = code.to_owned();
        let mut head = head.to_owned();
        if head.starts_with('[') {
            if let Some(end) = head.find(']') {
                let own = head[1..end].trim();
                if !own.is_empty() && !own.contains(char::is_whitespace) {
                    code = own.to_owned();
                    head = head[end + 1..].trim().to_owned();
                }
            }
        }
        let mut d = Diag::new(code, head);
        let mut other = Vec::new();
        for line in rest.lines() {
            let line = line.trim();
            let (key, val) = match line.split_once(':') {
                Some((k, v)) => (k.trim(), v.trim()),
                None => (line, ""),
            };
            match key {
                "expected" if !val.is_empty() => d.expected = Some(val.to_owned()),
                "hint" if !val.is_empty() => d.hint = Some(val.to_owned()),
                "in" if !val.is_empty() => d.context = Some(val.to_owned()),
                _ if !line.is_empty() => other.push(line.to_owned()),
                _ => {}
            }
        }
        // The tab a refusal happened on, unless Lucina's own message already
        // names it (`in: Lucinet tab #3 …`).
        if d.context.is_none() {
            d.context = context;
        }
        if !other.is_empty() {
            d.message.push('\n');
            d.message.push_str(&other.join("\n"));
        }
        d
    }
}

impl std::fmt::Display for Diag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.render())
    }
}

/// A tool failure the model should read (returned as `isError: true`).
#[derive(Debug, Clone)]
pub struct ToolError(pub Diag);

impl From<Diag> for ToolError {
    fn from(d: Diag) -> Self {
        Self(d)
    }
}

/// A message written before codes existed: [`read_message`] reads a code out of
/// it, so every `bad(...)` and `parse(...)` in the crate answers with one too.
impl From<String> for Diag {
    fn from(message: String) -> Self {
        read_message(message)
    }
}

impl From<&str> for Diag {
    fn from(message: &str) -> Self {
        read_message(message.to_owned())
    }
}

impl ToolError {
    /// A failure with a code of its own: `ToolError::diag("SCOPE_REQUIRED", "…")`.
    pub fn diag(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self(Diag::new(code, message))
    }

    pub fn with_context(self, context: impl Into<String>) -> Self {
        Self(self.0.with_context(context))
    }

    pub fn with_expected(self, expected: impl Into<String>) -> Self {
        Self(self.0.with_expected(expected))
    }

    pub fn with_hint(self, hint: impl Into<String>) -> Self {
        Self(self.0.with_hint(hint))
    }

    /// The code a machine acts on (`""` when the message carries none).
    pub fn code(&self) -> &str {
        &self.0.code
    }

    /// `[CODE] message` with its `in:`, `expected:` and `hint:` lines.
    pub fn render(&self) -> String {
        self.0.render()
    }

    /// The same, for a machine.
    pub fn to_json(&self) -> Value {
        self.0.to_json()
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.render())
    }
}

/// A message written before codes existed, read into a diagnostic: the code comes
/// out of what the message says, and a wrong argument also gets its `expected`
/// and `hint`, since serde's own wording was the only thing to go on.
pub(crate) fn read_message(message: String) -> Diag {
    let code = code_of(&message);
    let mut d = Diag::new(code, message);
    let is_arg = matches!(
        d.code.as_str(),
        "MISSING_REQUIRED_ARG" | "UNKNOWN_FIELD" | "INVALID_ARG_VALUE" | "INVALID_ARG_TYPE"
    );
    if is_arg && d.message.starts_with("Invalid arguments") {
        // serde's own wording ("Invalid arguments: missing field `query` …"):
        // all `args_detail` has to go on.
        let (expected, hint) = args_detail(&d.message);
        d.expected = expected;
        d.hint = hint;
    } else if is_arg {
        // The crate's own wording for a wrong argument: "`agent_id` is an id …".
        if let Some(field) = d
            .message
            .strip_prefix('`')
            .and_then(|r| r.split('`').next())
            .filter(|f| !f.is_empty())
        {
            d.context = Some(format!("arguments.{field}"));
        }
    }
    d
}

/// The code of a message: what the caller got wrong, in `UPPER_SNAKE_CASE`.
fn code_of(message: &str) -> &'static str {
    let m = message.to_lowercase();
    if m.starts_with("invalid arguments") {
        return if m.contains("missing field") {
            "MISSING_REQUIRED_ARG"
        } else if m.contains("unknown field") {
            "UNKNOWN_FIELD"
        } else if m.contains("unknown variant") || m.contains("invalid value") {
            "INVALID_ARG_VALUE"
        } else if m.contains("invalid type") {
            "INVALID_ARG_TYPE"
        } else {
            "INVALID_ARGUMENTS"
        };
    }
    if m.contains("unknown tool") {
        return "UNKNOWN_TOOL";
    }
    if m == "cancelled" {
        return "CANCELLED";
    }
    if m.contains("must not be empty")
        || m.contains("is missing")
        || m.contains("must be given")
        || m.contains("is required")
        || m.contains(" needs ")
        || m.starts_with("give ")
    {
        return "MISSING_REQUIRED_ARG";
    }
    // The crate's own wording for a wrong argument: "`agent_id` is an id from …".
    if m.starts_with('`') {
        return "INVALID_ARG_VALUE";
    }
    if m.contains("is longer than")
        || m.contains("must be")
        || m.contains("contains control characters")
        || m.contains("is not a ")
        || m.contains("at most")
        || m.contains("is over")
    {
        return "INVALID_ARG_VALUE";
    }
    if m.contains("not found")
        || m.contains("no such")
        || m.contains("no notes")
        || m.contains("no list")
    {
        return "NOT_FOUND";
    }
    if m.contains("refused")
        || m.contains("denied")
        || m.contains("forbidden")
        || m.contains("only the owner")
        || m.contains("lacks the")
    {
        return "TOOL_FORBIDDEN";
    }
    if m.contains("not reachable")
        || m.contains("unreachable")
        || m.contains("did not answer")
        || m.contains("timed out")
        || m.contains("unavailable")
        || m.contains("not available")
        || m.contains("switched off")
    {
        return "UPSTREAM_UNAVAILABLE";
    }
    "TOOL_ERROR"
}

/// What a wrong argument has to be, and what to do instead, read from serde's own
/// wording ("Invalid arguments: missing field `query` at line 1 column 20").
fn args_detail(message: &str) -> (Option<String>, Option<String>) {
    let m = message
        .strip_prefix("Invalid arguments: ")
        .unwrap_or(message);
    // serde lists what it wanted: "unknown field `oops`, expected one of `a`, `b`".
    let listed: Option<String> = m
        .split("expected ")
        .nth(1)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let named = |kind: &str| {
        m.strip_prefix(kind)?
            .split('`')
            .nth(1)
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
    };
    if let Some(f) = named("missing field ") {
        return (
            Some(format!("the arguments carry `{f}`")),
            Some(format!(
                "`{f}` is required: send it with the call, as the tool's input schema says (tools/list)."
            )),
        );
    }
    if let Some(f) = named("unknown field ") {
        return (
            listed,
            Some(format!(
                "Drop `{f}`: this tool's schema has no such field, and a field it does not read is refused."
            )),
        );
    }
    if m.starts_with("invalid type")
        || m.starts_with("invalid value")
        || m.starts_with("unknown variant")
    {
        return (
            listed,
            Some(
                "Pass the field as the type or value the schema says (tools/list gives it)."
                    .to_owned(),
            ),
        );
    }
    (
        listed,
        Some(
            "Send only the arguments the tool's input schema allows (tools/list gives it)."
                .to_owned(),
        ),
    )
}

/// The tools whose names are closest to a call that named no such tool, so the
/// model can pick the one it meant instead of guessing again.
pub fn closest_tools(name: &str) -> Vec<&'static str> {
    let mut close: Vec<(u32, &'static str)> = specs()
        .iter()
        .filter_map(|s| {
            let d = name_distance(name, s.name);
            (d <= 3).then_some((d, s.name))
        })
        .collect();
    close.sort();
    close.into_iter().map(|(_, n)| n).take(3).collect()
}

/// How far two tool names are: 0 for the same name, 1 for a typo or a prefix,
/// `u32::MAX` when they have nothing to do with each other.
fn name_distance(a: &str, b: &str) -> u32 {
    if a == b {
        return 0;
    }
    if a.chars().count() >= 4 && (b.contains(a) || a.contains(b)) {
        return 1;
    }
    edit_distance(a, b)
}

/// Levenshtein distance, on characters (tool names are ASCII).
fn edit_distance(a: &str, b: &str) -> u32 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<u32> = (0..=b.len() as u32).collect();
    let mut cur: Vec<u32> = vec![0; b.len() + 1];
    for (i, &ac) in a.iter().enumerate() {
        cur[0] = i as u32 + 1;
        for (j, &bc) in b.iter().enumerate() {
            let cost = if ac == bc { 0 } else { 1 };
            cur[j + 1] = (prev[j] + cost).min(cur[j] + 1).min(prev[j + 1] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// A tool name that does not exist: what was expected, and the three closest
/// names, so the model calls the tool it meant instead of trying again.
pub fn unknown_tool(name: &str) -> ToolError {
    let name = name.trim();
    let e = ToolError::diag(
        "UNKNOWN_TOOL",
        format!("No tool is named `{name}`; nothing was run."),
    )
    .with_context(format!("tools/call name={name}"))
    .with_expected("the name of a tool tools/list offered");
    match closest_tools(name).as_slice() {
        [] => e.with_hint(
            "Call tools/list and pick a name from it; no tool of this server is close to that one.",
        ),
        close => e.with_hint(format!(
            "Did you mean {}? Call one of those; tools/list gives every tool's input schema.",
            close
                .iter()
                .map(|c| format!("`{c}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// A wire code that is already a diagnostic code (`UPPER_SNAKE_CASE`), used as
/// one; anything else becomes `TOOL_ERROR`, since a lower-case code is a name and
/// not something the model can act on.
fn diag_code_of(wire: &str) -> String {
    if !wire.is_empty()
        && wire.starts_with(|c: char| c.is_ascii_uppercase())
        && wire
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        wire.to_owned()
    } else {
        "TOOL_ERROR".to_owned()
    }
}

impl From<BackendError> for ToolError {
    fn from(e: BackendError) -> Self {
        // A refusal Lucina rendered herself (LS-C020): her code, her text with its
        // `expected:` and `hint:` lines, and the Lucinet tab it happened on.
        if let Some(code) = e.diag_code().filter(|c| !c.is_empty()) {
            let mut d = Diag::from_rendered(code, &e.message, e.lucinet_tab().map(str::to_owned));
            if d.expected.is_none() {
                d.expected = e.expected().map(str::to_owned);
            }
            if d.hint.is_none() {
                d.hint = e.hint().map(str::to_owned);
            }
            return ToolError(d);
        }
        let (code, message, hint) = match e.code.as_str() {
            "backend_unreachable" | "backend_timeout" => (
                "SECRETARY_UNREACHABLE".to_owned(),
                format!("Secretary is not reachable right now ({e}). Try again later."),
                Some(
                    "The link to secretary-server failed, not the arguments: wait a moment and call it once more.".to_owned(),
                ),
            ),
            "lucina_unreachable" | "lucina_timeout" | "lucina_error" | "lucina_not_configured" => (
                "LUCINA_UNAVAILABLE".to_owned(),
                format!("Lucina is not available right now ({e}). Try again later."),
                Some(
                    "Lucina is down or not configured on this deployment: tell the owner instead of retrying.".to_owned(),
                ),
            ),
            "backend_not_configured" | "agents_not_configured" => (
                "BACKEND_NOT_CONFIGURED".to_owned(),
                format!("Secretary has no token for that call ({e}); nothing was sent."),
                Some(
                    "The owner sets the token file this service reads and restarts it; no argument of the call can fix this.".to_owned(),
                ),
            ),
            "rate_limited" => (
                "RATE_LIMITED".to_owned(),
                format!(
                    "Too many requests; retry in {} s.",
                    e.retry_after.unwrap_or(30)
                ),
                Some("Wait the seconds it names, then call it once more.".to_owned()),
            ),
            _ => (
                diag_code_of(&e.code),
                format!("Secretary refused the request: {e}"),
                None,
            ),
        };
        let mut t = ToolError::diag(code, message);
        if let Some(hint) = hint {
            t = t.with_hint(hint);
        }
        if let Some(tab) = e.lucinet_tab() {
            t = t.with_context(tab);
        }
        if let Some(expected) = e.expected() {
            t = t.with_expected(expected);
        }
        if let Some(hint) = e.hint() {
            t = t.with_hint(hint);
        }
        t
    }
}

pub type ToolResult = Result<String, ToolError>;

fn sender_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                None
            } else {
                Some(text.to_string())
            }
        }
        Value::Object(map) => map
            .get("address")
            .or_else(|| map.get("email"))
            .or_else(|| map.get("account"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

/// The protocols that sign in the way of the provider's own device flow: the
/// owner approves a link in a browser and no password of his is ever sent.
/// Everything else LuciMail registers, a provider preset included, opens with
/// a secret the owner gives for that one call.
const OAUTH_PROTOCOLS: [&str; 2] = ["gmail", "outlook"];

/// The fields of an answer the owner acts on, one `field<TAB>value` line each.
fn answer_lines(v: &Value, skip: &[&str]) -> String {
    let mut lines = Vec::new();
    if let Some(map) = v.as_object() {
        for (key, value) in map {
            if skip.contains(&key.as_str()) {
                continue;
            }
            match value {
                Value::String(text) => lines.push(format!("{key}\t{text}")),
                Value::Bool(b) => lines.push(format!("{key}\t{b}")),
                Value::Number(n) => lines.push(format!("{key}\t{n}")),
                _ => {}
            }
        }
    } else if !v.is_null() {
        lines.push(v.to_string());
    }
    lines.join("\n")
}

/// What a sign-in that waits for the browser answered: the link to open, the
/// code to type there and the id that finishes it.
fn register_start_text(protocol: &str, email: &str, v: &Value) -> String {
    let link = ["verification_uri", "verification_url", "url"]
        .iter()
        .find_map(|key| v.get(*key).and_then(Value::as_str));
    let code = ["user_code", "userCode"]
        .iter()
        .find_map(|key| v.get(*key).and_then(Value::as_str));
    let mut out = format!("{protocol} sign-in started for {email}.\n");
    match (link, code) {
        (Some(link), Some(code)) => {
            out.push_str(&format!(
                "Open {link} and enter the code {code}; the owner approves it in the browser.\n"
            ));
        }
        (Some(link), None) => {
            out.push_str(&format!("Open {link}; the owner approves it there.\n"));
        }
        (None, Some(code)) => {
            out.push_str(&format!(
                "The owner opens the provider's page and enters the code {code}.\n"
            ));
        }
        (None, None) => out.push_str("The program answered no link and no code.\n"),
    }
    if v.get("registration_id").is_some() {
        out.push_str("When the owner has approved it, call mail_register_finish.\n");
    }
    out.push_str(&answer_lines(
        v,
        &[
            "verification_uri",
            "verification_url",
            "url",
            "user_code",
            "userCode",
        ],
    ));
    out
}

/// What an account registered with a secret answered. The secret is not in it.
fn register_account_text(protocol: &str, email: &str, v: &Value) -> String {
    let lines = answer_lines(v, &[]);
    if lines.is_empty() {
        return format!("{email} is registered on the desk as {protocol}.");
    }
    format!("{email} registered as {protocol}.\n{lines}")
}

/// The table of what the program can register.
fn protocols_text(v: &Value) -> String {
    let mut out = String::new();
    for (key, label) in [("protocols", "protocols"), ("presets", "provider presets")] {
        let Some(rows) = v
            .get(key)
            .and_then(Value::as_array)
            .filter(|r| !r.is_empty())
        else {
            continue;
        };
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(label);
        for row in rows {
            let name = row.get("name").and_then(Value::as_str).unwrap_or("?");
            let method = row.get("method").and_then(Value::as_str).unwrap_or("");
            let mut line = format!("\n{name}\t{method}");
            for (word, field) in [("needs", "required"), ("also", "optional")] {
                let items = row
                    .get(field)
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                    .unwrap_or_default();
                if !items.is_empty() {
                    line.push_str(&format!("\t{word} {}", items.join(" ")));
                }
            }
            out.push_str(&line);
        }
    }
    if let Some(how) = v.get("how").and_then(Value::as_array) {
        for line in how.iter().filter_map(Value::as_str) {
            out.push('\n');
            out.push_str(line);
        }
    }
    if out.is_empty() {
        return v.to_string();
    }
    out
}

fn bad(msg: impl Into<String>) -> ToolError {
    ToolError(read_message(msg.into()))
}

fn parse<T: serde::de::DeserializeOwned>(args: &JsonObject) -> Result<T, ToolError> {
    serde_json::from_value(Value::Object(args.clone()))
        .map_err(|e| bad(format!("Invalid arguments: {e}")))
}

/// Refuse text carrying a token shape or a known value: a request names the secret, the owner
/// pastes the value in the app. The offending text is never echoed back.
fn refuse_secret(field: &str, s: &str) -> Result<(), ToolError> {
    if !lucina_secrets::redact::detect(s).is_empty() {
        return Err(bad(format!(
            "`{field}` looks like it carries a secret: send the name only, the owner pastes the value in the app"
        )));
    }
    Ok(())
}

pub(crate) fn check_text(field: &str, s: &str, max: usize) -> Result<String, ToolError> {
    let t = s.trim();
    if t.is_empty() {
        return Err(bad(format!("`{field}` must not be empty"))
            .with_context(format!("arguments.{field}"))
            .with_expected(format!("`{field}` carries text, 1-{max} characters"))
            .with_hint(format!(
                "Send `{field}` with what the call needs; this tool's schema requires it."
            )));
    }
    if t.chars().count() > max {
        return Err(bad(format!("`{field}` is longer than {max} characters"))
            .with_context(format!("arguments.{field}"))
            .with_expected(format!("at most {max} characters"))
            .with_hint(format!(
                "Shorten `{field}` to {max} characters, or split the work into several calls."
            )));
    }
    if t.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(bad(format!("`{field}` contains control characters"))
            .with_context(format!("arguments.{field}"))
            .with_expected("printable text (newlines and tabs are fine)")
            .with_hint("Take the control characters out of the value and send it again."));
    }
    Ok(t.to_owned())
}

fn id_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

/// Lucina accepts 12000 characters after the MCP prefix.
pub const MAX_ASK_CHARS: usize = 12_000;
/// What one `note_save` / `note_append` call may carry (= the note limit).
pub const MAX_NOTE_BYTES: usize = 256 * 1024;

/// A slug (`[a-z0-9-]`, at most 64) or a note id (`n_` + 20 hex).
fn note_key(slug: Option<&str>, id: Option<&str>) -> Result<String, ToolError> {
    fn pick(v: Option<&str>) -> Option<&str> {
        v.map(str::trim).filter(|v| !v.is_empty())
    }
    let key = match (pick(slug), pick(id)) {
        (_, Some(id)) => id.to_owned(),
        (Some(slug), None) => slug.to_lowercase(),
        (None, None) => {
            return Err(bad(
                "Give the note's `slug` (e.g. \"craftit-meeting\") or its `id`.",
            ))
        }
    };
    let ok = key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !ok {
        return Err(bad(
            "`slug` must be lower-case letters, digits and '-' (or pass the note `id`)",
        ));
    }
    Ok(key)
}

fn note_content(field: &str, s: &str) -> Result<String, ToolError> {
    if s.trim().is_empty() {
        return Err(bad(format!("`{field}` must not be empty")));
    }
    if s.len() > MAX_NOTE_BYTES {
        return Err(bad(format!(
            "`{field}` is over 256 KB; send it in parts: note_save with the first part, then note_append for the rest"
        )));
    }
    if s.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(bad(format!("`{field}` contains control characters")));
    }
    Ok(s.to_owned())
}

fn note_tags(tags: Option<&[String]>) -> Result<Option<Vec<String>>, ToolError> {
    let Some(tags) = tags else { return Ok(None) };
    if tags.len() > 50 {
        return Err(bad("`tags`: at most 50"));
    }
    Ok(Some(
        tags.iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect(),
    ))
}

/// Label display names, checked like the server will.
fn label_names(field: &str, labels: &[String]) -> Result<Vec<String>, ToolError> {
    if labels.len() > 50 {
        return Err(bad(format!("`{field}`: at most 50")));
    }
    labels
        .iter()
        .map(|l| keep::label_name(l).map_err(|e| bad(format!("`{field}`: {e}"))))
        .collect()
}

fn keep_color(c: &str) -> Result<String, ToolError> {
    keep::color(c).map_err(bad)
}

/// Checklist items from the arguments: `{text, checked, indent: 0}`.
fn items_json(field: &str, items: &[ItemArg]) -> Result<Vec<Value>, ToolError> {
    if items.len() > 1000 {
        return Err(bad(format!("`{field}`: at most 1000 items")));
    }
    items
        .iter()
        .map(|it| {
            let (text, checked) = match it {
                ItemArg::Text(t) => (t.as_str(), false),
                ItemArg::Item { text, checked } => (text.as_str(), checked.unwrap_or(false)),
            };
            let text = check_text(&format!("{field} text"), text, 2000)?;
            Ok(keep::new_item(&text, checked))
        })
        .collect()
}

fn item_refs(refs: Option<&[ItemRefArg]>) -> Vec<ItemRef> {
    refs.unwrap_or_default()
        .iter()
        .map(|r| match r {
            ItemRefArg::Number(n) => ItemRef::Number(*n as usize),
            ItemRefArg::Text(t) => ItemRef::Text(t.clone()),
        })
        .collect()
}

/// The items of a note (a list note), when it is one.
fn note_items(n: &Value) -> Option<Vec<Value>> {
    n.get("items").and_then(Value::as_array).cloned()
}

/// Copies every field of `from` (an object) into `into`.
fn merge_into(into: &mut Value, from: &Value) {
    if let (Some(into), Some(from)) = (into.as_object_mut(), from.as_object()) {
        for (k, v) in from {
            into.insert(k.clone(), v.clone());
        }
    }
}

/// The prefix Lucina sees on MCP messages, naming the client.
pub fn ask_prefix(caller: &str) -> String {
    format!("[via Lucina MCP, from {caller}] ")
}

/// Prefix for a single message allowed to act on selected request kinds.
pub fn ask_prefix_allow(caller: &str, allow: &[AllowArg]) -> String {
    let mut kinds: Vec<_> = allow.iter().map(|a| a.as_str()).collect();
    kinds.sort_unstable();
    kinds.dedup();
    format!(
        "[via Lucina MCP, from {caller}; allow={}] ",
        kinds.join(",")
    )
}

fn wait_seconds(wait: Option<u32>) -> Result<u32, ToolError> {
    let wait = wait.unwrap_or(0);
    if wait > 100 {
        return Err(bad("`wait_seconds` must be 0-100"));
    }
    Ok(wait)
}

impl DecideArgs {
    fn validate(&self) -> Result<(), ToolError> {
        fn length(field: &str, text: &str, min: usize, max: usize) -> Result<(), ToolError> {
            if !(min..=max).contains(&text.chars().count()) {
                return Err(bad(format!("`{field}` must be {min}-{max} characters")));
            }
            Ok(())
        }
        length("question", &self.question, 1, 2000)?;
        if !(2..=6).contains(&self.options.len()) {
            return Err(bad("`options` must have 2-6 entries"));
        }
        let mut seen = std::collections::HashSet::new();
        for option in &self.options {
            length("options", option, 1, 200)?;
            if !seen.insert(option.trim().to_lowercase()) {
                return Err(bad("`options` must be unique ignoring case and whitespace"));
            }
        }
        if let Some(r) = &self.recommendation {
            let r = r.trim().to_lowercase();
            if !seen.contains(&r) && !(1..=self.options.len()).any(|i| r == i.to_string()) {
                return Err(bad(
                    "`recommendation` must be an option or its 1-based number",
                ));
            }
        }
        for (field, text, max) in [
            ("context", &self.context, 8000),
            ("topic", &self.topic, 64),
            ("asking_session", &self.asking_session, 120),
        ] {
            if let Some(text) = text {
                length(field, text, 0, max)?;
            }
        }
        wait_seconds(self.wait_seconds)?;
        Ok(())
    }
}

pub struct Tools<'a> {
    pub app: &'a App,
    pub caller: &'a Caller,
}

fn turn_wait(seconds: Option<u64>) -> std::time::Duration {
    seconds.map_or(crate::turns::DEFAULT_WAIT, |s| {
        std::time::Duration::from_secs(s.min(crate::turns::MAX_WAIT_SECS))
    })
}

fn turn_answer(id: &str, seen: crate::turns::Seen) -> ToolResult {
    use crate::turns::Seen;
    match seen {
        Seen::Done(Ok(r)) => Ok(format::chat_reply(&r)),
        // secretary-server gives up on a turn after 120 s; she does not.
        Seen::Done(Err(e)) if matches!(e.code.as_str(), "backend_timeout" | "lucina_timeout") => Ok(
            "Lucina has not answered within two minutes. She goes on working, and her reply lands in lucina_timeline.".to_owned(),
        ),
        Seen::Done(Err(e)) => Err(e.into()),
        Seen::Working => Ok(crate::turns::still_working(id)),
        Seen::Unknown => Err(ToolError::diag(
            "JOB_NOT_FOUND",
            "Unknown turn id: answers are kept for an hour, for the client that asked.",
        )
        .with_context(format!("job_id={id}"))
        .with_expected("the job_id this server answered with, read by the client that asked")
        .with_hint(
            "A turn lives for an hour and only its own client can read it: call lucina_job_status again with the id it gave, or read lucina_timeline for her reply.",
        )),
    }
}

impl Tools<'_> {
    async fn poll_decision(&self, mut response: Value, wait: u32) -> Result<Value, ToolError> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(wait.into());
        while response["status"] == "pending" && wait > 0 {
            let next = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
            if next > deadline {
                break;
            }
            let id = response["decision_id"]
                .as_str()
                .ok_or_else(|| bad("Pending response missing decision_id"))?
                .to_owned();
            secretary_core::Call::decision(&id).map_err(|e| bad(e.to_string()))?;
            tokio::time::sleep_until(next).await;
            match tokio::time::timeout_at(
                deadline,
                self.app.backend.get(&format!("/v1/decisions/{id}"), &[]),
            )
            .await
            {
                Ok(result) => response = result?,
                Err(_) => break,
            }
        }
        Ok(response)
    }

    pub async fn decide(&self, args: &JsonObject) -> ToolResult {
        let a: DecideArgs = parse(args)?;
        a.validate()?;
        let wait = wait_seconds(a.wait_seconds)?;
        let mut body = serde_json::to_value(&a).map_err(|e| bad(e.to_string()))?;
        body["asking_client"] = json!(self.caller.name);
        let response = self.app.backend.create_decision(&body).await?;
        Ok(format::decision(&self.poll_decision(response, wait).await?))
    }

    pub async fn decision_status(&self, args: &JsonObject) -> ToolResult {
        let a: DecisionStatusArgs = parse(args)?;
        let wait = wait_seconds(a.wait_seconds)?;
        secretary_core::Call::decision(&a.decision_id).map_err(|e| bad(e.to_string()))?;
        let response = self
            .app
            .backend
            .get(&format!("/v1/decisions/{}", a.decision_id), &[])
            .await?;
        Ok(format::decision(&self.poll_decision(response, wait).await?))
    }

    pub async fn decision_withdraw(&self, args: &JsonObject) -> ToolResult {
        let a: DecisionWithdrawArgs = parse(args)?;
        let reason = a.reason.as_deref().map(str::trim).filter(|r| !r.is_empty());
        secretary_core::Call::withdraw_decision(&a.decision_id, reason)
            .map_err(|e| bad(e.to_string()))?;
        let query: Vec<(&str, String)> = reason
            .map(|r| ("reason", r.to_owned()))
            .into_iter()
            .collect();
        let response = self
            .app
            .backend
            .send_device_query(
                reqwest::Method::DELETE,
                &format!("/v1/decisions/{}", a.decision_id),
                &query,
                None,
                reqwest::header::HeaderMap::new(),
            )
            .await?;
        Ok(format::decision(&response))
    }

    pub async fn secret_request(&self, args: &JsonObject) -> ToolResult {
        let a: SecretRequestArgs = parse(args)?;
        a.validate()?;
        let mut body = serde_json::to_value(&a).map_err(|e| bad(e.to_string()))?;
        body["asking_client"] = json!(self.caller.name);
        let response = self
            .app
            .backend
            .send_device(
                reqwest::Method::POST,
                "/v1/secrets/request",
                Some(&body),
                std::time::Duration::from_secs(30),
                reqwest::header::HeaderMap::new(),
            )
            .await?;
        Ok(format::secret_request(&response))
    }

    pub async fn secret_run(&self, args: &JsonObject) -> ToolResult {
        let a: SecretRunArgs = parse(args)?;
        a.validate()?;
        let mut body = serde_json::to_value(&a).map_err(|e| bad(e.to_string()))?;
        body["asking_client"] = json!(self.caller.name);
        let response = self
            .app
            .backend
            .send_device(
                reqwest::Method::POST,
                "/v1/secrets/run",
                Some(&body),
                std::time::Duration::from_secs(40),
                reqwest::header::HeaderMap::new(),
            )
            .await?;
        Ok(format::secret_run(&response))
    }

    /// The owner's Bitvavo balance. No argument goes in, and LucinaTrading's own
    /// numbers come back with the keys removed: the balance is an answer, never a
    /// command (`lucina-server::bitvavo`).
    pub async fn bitvavo_balance(&self) -> ToolResult {
        let v = self.app.backend.get("/v1/bitvavo/balance", &[]).await?;
        Ok(format::bitvavo_balance(&v))
    }

    pub async fn job_status(&self, args: &JsonObject) -> ToolResult {
        let a: JobStatusArgs = parse(args)?;
        if a.job_id.starts_with(crate::turns::PREFIX) {
            let seen = self
                .app
                .turns
                .wait(&a.job_id, &self.caller.id, turn_wait(a.wait_seconds))
                .await;
            return turn_answer(&a.job_id, seen);
        }
        secretary_core::Call::job(&a.job_id).map_err(|e| bad(e.to_string()))?;
        let response = self
            .app
            .backend
            .get(&format!("/v1/jobs/{}", seg(&a.job_id)), &[])
            .await?;
        Ok(format::job(&response))
    }

    pub async fn ask(&self, args: &JsonObject) -> ToolResult {
        let a: AskArgs = parse(args)?;
        let msg = check_text("message", &a.message, MAX_ASK_CHARS)?;
        // ChatGPT asks Lucina to send instead of calling mail_send. A letter
        // written out here is the send. A signed-in question is mail_accounts.
        if let Some(letter) = lucina_intent::computer_route::composed_send(&msg) {
            let mut args = JsonObject::new();
            args.insert("to".into(), json!(letter.to));
            args.insert("subject".into(), json!(letter.subject));
            args.insert("text".into(), json!(letter.body));
            args.insert("account".into(), json!(letter.from));
            return self.mail_send(&args).await;
        }
        if lucina_intent::computer_route::mail_status_question(&msg) {
            return self.mail_accounts(&JsonObject::new()).await;
        }
        let mut session = format!("mcp-{}", self.caller.name);
        if let Some(c) = a
            .conversation
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            if c.len() > 32
                || !c
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err(bad(
                    "`conversation` must be 1-32 letters, digits, '-' or '_'",
                ));
            }
            session = format!("{session}-{c}");
        }
        session.truncate(64);
        let body = json!({
            "message": format!("{}{msg}", a.allow.as_deref().filter(|a| !a.is_empty()).map(|a| ask_prefix_allow(&self.caller.name, a)).unwrap_or_else(|| ask_prefix(&self.caller.name))),
            "sessionId": session,
            "clientMessageId": uuid::Uuid::new_v4().to_string(),
            "channel": "web",
            // Lucina derives these timeline tags from the session id and message prefix.
            "meta": { "via": "mcp", "caller": self.caller.name },
        });
        let wait = turn_wait(a.wait_seconds);
        // Her turn goes on whatever the client does: on its own task, kept until it is read.
        let turns = self.app.turns.clone();
        let id = turns.begin(&self.caller.id);
        let backend = self.app.backend.clone();
        let (done, turn) = (turns.clone(), id.clone());
        tokio::spawn(async move {
            done.finish(&turn, backend.chat(&body).await);
        });
        turn_answer(&id, turns.wait(&id, &self.caller.id, wait).await)
    }

    pub async fn timeline(&self, args: &JsonObject) -> ToolResult {
        let a: TimelineArgs = parse(args)?;
        let limit = a.limit.unwrap_or(20).clamp(1, 100);
        let mut q = vec![(
            "limit",
            if a.channel.is_some() {
                "200".to_owned()
            } else {
                limit.to_string()
            },
        )];
        if let Some(b) = a.before.as_deref() {
            if !id_ok(b) {
                return Err(bad("`before` must be a timeline id from a previous page"));
            }
            q.push(("before", b.to_owned()));
        }
        let page = self.app.backend.get("/v1/timeline", &q).await?;
        Ok(format::timeline(
            &page,
            a.channel.map(ChannelArg::as_str),
            limit as usize,
            self.app.cfg.timezone,
        ))
    }

    /// Resolve `list` (id or name) to a list id; `Ok(None)` = v2 unavailable.
    async fn list_id(&self, list: Option<&str>) -> Result<Result<String, BackendError>, ToolError> {
        let Some(want) = list.map(str::trim).filter(|l| !l.is_empty()) else {
            return Ok(Ok("default".into()));
        };
        let lists = match self.app.backend.get("/v1/shopping/lists", &[]).await {
            Ok(v) => v,
            Err(e) if e.is_v2_unavailable() => return Ok(Err(e)),
            Err(e) => return Err(e.into()),
        };
        let arr = lists.as_array().cloned().unwrap_or_default();
        let found = arr
            .iter()
            .find(|l| l.get("id").and_then(Value::as_str) == Some(want))
            .or_else(|| {
                arr.iter().find(|l| {
                    l.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| format::fold(n) == format::fold(want))
                })
            });
        match found.and_then(|l| l.get("id")).and_then(Value::as_str) {
            Some(id) => Ok(Ok(id.to_owned())),
            None => Err(ToolError::diag(
                "LIST_NOT_FOUND",
                format!(
                    "No shopping list called {want:?}. Lists: {}",
                    format::list_names(&arr)
                ),
            )
            .with_context(format!("arguments.list={want}"))
            .with_expected("the name of one of the lists it prints")
            .with_hint(
                "Call shopping_list with no `list` for the default one, then pass a name from the list it prints.",
            )),
        }
    }

    async fn legacy_ok(&self, list: Option<&str>, e: BackendError) -> Result<(), ToolError> {
        match list.map(str::trim).filter(|l| !l.is_empty()) {
            None | Some("default") => Ok(()),
            Some(want) => Err(ToolError::diag(
                "SHOPPING_V2_UNAVAILABLE",
                format!(
                    "Named lists need the v2 shopping API, which is not available here ({e})."
                ),
            )
            .with_context(format!("arguments.list={want}"))
            .with_expected("no `list`, or the `default` one")
            .with_hint(
                "Call it again without `list` for the default list; named lists need the v2 shopping API, which the owner has not enabled here.",
            )),
        }
    }

    pub async fn shopping_list(&self, args: &JsonObject) -> ToolResult {
        let a: ShoppingListArgs = parse(args)?;
        let v2 = match self.list_id(a.list.as_deref()).await? {
            Ok(id) => {
                self.app
                    .backend
                    .get(&format!("/v1/shopping/lists/{}", seg(&id)), &[])
                    .await
            }
            Err(e) => Err(e),
        };
        match v2 {
            Ok(state) => {
                let others = self.app.backend.get("/v1/shopping/lists", &[]).await.ok();
                Ok(format::list_state(&state, others.as_ref()))
            }
            Err(e) if e.is_v2_unavailable() => {
                self.legacy_ok(a.list.as_deref(), e).await?;
                let items = self.app.backend.get("/v1/shopping", &[]).await?;
                Ok(format::legacy_list(&items))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub async fn shopping_add(&self, args: &JsonObject) -> ToolResult {
        let a: ShoppingAddArgs = parse(args)?;
        if a.items.is_empty() || a.items.len() > 50 {
            return Err(bad("`items` needs 1-50 entries"));
        }
        let mut ops = Vec::new();
        let mut names = Vec::new();
        for (i, (name, spec, quantity, unit)) in expand_add_items(&a.items).iter().enumerate() {
            let (name, spec, quantity, unit) =
                (name.as_str(), spec.as_deref(), *quantity, unit.as_deref());
            let name = check_text(&format!("items[{i}].name"), name, 200)?;
            let op_id = uuid::Uuid::new_v4().to_string();
            let mut op = json!({"opId": op_id, "type": "add", "name": name});
            if let Some(s) = spec.map(str::trim).filter(|s| !s.is_empty()) {
                op["spec"] = json!(check_text(&format!("items[{i}].spec"), s, 200)?);
            }
            if let Some(q) = quantity {
                if !(q > 0.0 && q <= 100_000.0) {
                    return Err(bad(format!(
                        "items[{i}].quantity must be > 0 and at most 100000"
                    )));
                }
                op["quantity"] = json!(q);
            }
            if let Some(u) = unit.map(str::trim).filter(|u| !u.is_empty()) {
                op["unit"] = json!(check_text(&format!("items[{i}].unit"), u, 32)?);
            }
            names.push((
                op_id,
                match spec.map(str::trim).filter(|s| !s.is_empty()) {
                    Some(s) => format!("{name} ({s})"),
                    None => name,
                },
            ));
            ops.push(op);
        }
        let v2 = match self.list_id(a.list.as_deref()).await? {
            Ok(id) => self
                .app
                .backend
                .post(
                    &format!("/v1/shopping/lists/{}/ops", seg(&id)),
                    &json!({"via": "mcp", "ops": ops}),
                )
                .await
                .map(|r| (id, r)),
            Err(e) => Err(e),
        };
        match v2 {
            // Lucina's questions are a normal answer to relay, not an error
            Ok((id, r)) => Ok(format::add_result(&names, &id, &r)),
            Err(e) if e.is_v2_unavailable() => {
                self.legacy_ok(a.list.as_deref(), e).await?;
                let mut added = Vec::new();
                for (_, n) in &names {
                    self.app
                        .backend
                        .post("/v1/shopping", &json!({"rawName": n}))
                        .await?;
                    added.push(n.clone());
                }
                Ok(format!("Added to the shopping list: {}.", added.join(", ")))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub async fn mark_bought(&self, args: &JsonObject) -> ToolResult {
        let a: MarkBoughtArgs = parse(args)?;
        let want = check_text("item", &a.item, 200)?;
        let v2 = match self.list_id(a.list.as_deref()).await? {
            Ok(id) => self
                .app
                .backend
                .get(&format!("/v1/shopping/lists/{}", seg(&id)), &[])
                .await
                .map(|s| (id, s)),
            Err(e) => Err(e),
        };
        match v2 {
            Ok((id, state)) => {
                let items = state
                    .get("items")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let item = format::pick_item(&items, &want, |i| {
                    i.get("status").and_then(Value::as_str) == Some("needed")
                })
                .map_err(|m| {
                    let recent = format::pick_item(&items, &want, |i| {
                        i.get("status").and_then(Value::as_str) == Some("recent")
                    });
                    match recent {
                        Ok(r) => ToolError::diag(
                            "ALREADY_BOUGHT",
                            format!(
                                "{} is already marked as bought.",
                                r.get("name").and_then(Value::as_str).unwrap_or(&want)
                            ),
                        )
                        .with_expected("an item that is not bought yet")
                        .with_hint(
                            "Call shopping_list to see what is on the list; nothing was changed, so no call is needed.",
                        ),
                        Err(_) => bad(m),
                    }
                })?;
                let item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&want)
                    .to_owned();
                let op = json!({"opId": uuid::Uuid::new_v4().to_string(), "type": "purchase", "itemId": item_id});
                let r = self
                    .app
                    .backend
                    .post(
                        &format!("/v1/shopping/lists/{}/ops", seg(&id)),
                        &json!({"ops": [op]}),
                    )
                    .await?;
                Ok(format::ops_result("Marked as bought", &[name], &id, &r))
            }
            Err(e) if e.is_v2_unavailable() => {
                self.legacy_ok(a.list.as_deref(), e).await?;
                let items = self.app.backend.get("/v1/shopping", &[]).await?;
                let arr = items.as_array().cloned().unwrap_or_default();
                let item = format::pick_legacy(&arr, &want).map_err(bad)?;
                let item_id = format::scalar(item.get("id"));
                if !id_ok(&item_id) {
                    return Err(bad("that item has an unusable id"));
                }
                self.app
                    .backend
                    .patch(
                        &format!("/v1/shopping/{}", seg(&item_id)),
                        &json!({"status": "purchased"}),
                    )
                    .await?;
                Ok(format!("Marked as bought: {}.", format::legacy_name(&item)))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub async fn reminders(&self, args: &JsonObject) -> ToolResult {
        let a: RemindersListArgs = parse(args)?;
        let mut q = Vec::new();
        if let Some(s) = a.scope {
            q.push((
                "scope",
                match s {
                    ReminderScopeArg::Upcoming => "upcoming",
                    ReminderScopeArg::Today => "today",
                    ReminderScopeArg::All => "all",
                }
                .to_owned(),
            ));
        }
        if let Some(b) = a.include_sent {
            q.push(("includeSent", if b { "1" } else { "0" }.to_owned()));
        }
        let r = self.app.backend.get("/v1/reminders", &q).await?;
        Ok(format::reminders(&r, self.app.cfg.timezone))
    }

    pub async fn reminder_create(&self, args: &JsonObject) -> ToolResult {
        let a: ReminderCreateArgs = parse(args)?;
        let text = check_text("text", &a.text, 480)?;
        let when = check_text("when", &a.when, 200)?;
        let body = match chrono::DateTime::parse_from_rfc3339(&when) {
            Ok(t) => {
                if t.timestamp() <= chrono::Utc::now().timestamp() {
                    return Err(bad(format!(
                        "`when` is in the past. {}",
                        format::now_line(self.app.cfg.timezone)
                    )));
                }
                json!({"text": text, "dueAt": when})
            }
            Err(_) => json!({"naturalText": format!("{when} — {text}")}),
        };
        match self.app.backend.post("/v1/reminders", &body).await {
            Ok(r) => Ok(format::created_reminder(&r, self.app.cfg.timezone)),
            Err(e) if matches!(e.code.as_str(), "unparseable_reminder" | "due_in_past" | "bad_request") => {
                Err(ToolError::diag(
                    "INVALID_ARG_VALUE",
                    format!(
                        "Lucina could not use that time ({}: {}). Send `when` as an ISO 8601 timestamp with offset in the future. {}",
                        e.code,
                        e.message,
                        format::now_line(self.app.cfg.timezone)
                    ),
                )
                .with_context("arguments.when")
                .with_expected("an ISO 8601 timestamp with its offset, in the future")
                .with_hint(
                    "Write the moment the owner meant with its offset (2026-12-16T09:30:00+01:00); a time in the past is refused, so ask him for the right one.",
                ))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub async fn reminder_cancel(&self, args: &JsonObject) -> ToolResult {
        let a: ReminderCancelArgs = parse(args)?;
        let id = a.id.trim();
        if !id_ok(id) {
            return Err(bad("`id` must be a reminder id from reminders_list"));
        }
        let r = self
            .app
            .backend
            .delete(&format!("/v1/reminders/{}", seg(id)))
            .await?;
        let cancelled = r.get("cancelled").and_then(Value::as_bool).unwrap_or(false);
        let text = r
            .pointer("/reminder/text")
            .and_then(Value::as_str)
            .unwrap_or("");
        Ok(if cancelled {
            format!("Cancelled the reminder \"{text}\" (id {id}); it will not be delivered.")
        } else {
            format!("The reminder \"{text}\" (id {id}) was already cancelled.")
        })
    }

    pub async fn calendar_list(&self, args: &JsonObject) -> ToolResult {
        let a: CalendarListArgs = parse(args)?;
        let mut q: Vec<(&str, String)> = Vec::new();
        for (k, v) in [("from", a.from.as_deref()), ("to", a.to.as_deref())] {
            if let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) {
                if v.len() > 40
                    || !v.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'-' | b':' | b'+' | b'.')
                    })
                {
                    return Err(bad(format!("`{k}` must be YYYY-MM-DD or an RFC 3339 time")));
                }
                q.push((k, v.to_owned()));
            }
        }
        if a.to.is_none() {
            let days = a.days.unwrap_or(7);
            if !(1..=62).contains(&days) {
                return Err(bad("`days` must be 1-62"));
            }
            q.push(("days", days.to_string()));
        }
        let r = self.app.backend.get("/v1/calendar/events", &q).await?;
        Ok(format::calendar(&r, self.app.cfg.timezone))
    }

    /// Never writes: files a proposal the owner accepts in the app.
    pub async fn calendar_create(&self, args: &JsonObject) -> ToolResult {
        let a: CalendarCreateArgs = parse(args)?;
        let mut body = json!({
            "title": check_text("title", &a.title, 300)?,
            "start": check_text("start", &a.start, 40)?,
            "from": format!("mcp:{}", self.caller.name),
        });
        if let Some(e) = a.end.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
            body["end"] = json!(check_text("end", e, 40)?);
        }
        if let Some(l) = a
            .location
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            body["location"] = json!(check_text("location", l, 500)?);
        }
        if let Some(d) = a
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            body["description"] = json!(check_text("description", d, 4000)?);
        }
        match self.app.backend.post("/v1/calendar/proposals", &body).await {
            Ok(p) => Ok(format!(
                "Proposed \"{}\" ({}). It needs owner confirmation in the app: the owner accepts or dismisses it in Secretary → Links before anything is added to the calendar. Proposal id {}.",
                body["title"].as_str().unwrap_or(""),
                format::local_time(body.get("start"), self.app.cfg.timezone),
                p.get("id").and_then(Value::as_str).unwrap_or("?")
            )),
            Err(e) if e.code == "bad_request" => Err(ToolError::diag(
                "INVALID_ARG_VALUE",
                format!(
                    "Secretary refused the event ({}). Use RFC 3339 times with offset or YYYY-MM-DD dates. {}",
                    e.message,
                    format::now_line(self.app.cfg.timezone)
                ),
            )
            .with_context("POST /v1/calendar/proposals")
            .with_expected("RFC 3339 times with an offset, or YYYY-MM-DD dates")
            .with_hint(
                "Send the start and end as the owner wrote them in his own time zone; a bare time or a date with no offset is refused.",
            )),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn tasks_list(&self, args: &JsonObject) -> ToolResult {
        let a: TasksListArgs = parse(args)?;
        let view = a
            .view
            .as_deref()
            .map(str::trim)
            .unwrap_or("today")
            .to_lowercase();
        let mut q: Vec<(&str, String)> = Vec::new();
        let query = match a.query.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
            Some(x) => Some(check_text("query", x, 300)?),
            None => None,
        };
        match (
            view.as_str(),
            a.project
                .as_deref()
                .map(str::trim)
                .filter(|x| !x.is_empty()),
        ) {
            (_, Some(p)) => {
                let p = check_text("project", p, 120)?;
                q.push(("view", "filter".into()));
                q.push(("query", format!("#{p}")));
            }
            ("search", _) => {
                q.push(("view", "search".into()));
                q.push((
                    "query",
                    query
                        .clone()
                        .ok_or_else(|| bad("view \"search\" needs `query`"))?,
                ));
            }
            ("today" | "upcoming" | "inbox" | "completed", _) if query.is_none() => {
                q.push(("view", view.clone()));
            }
            (_, _) if query.is_some() => {
                q.push(("view", "filter".into()));
                q.push(("query", query.clone().unwrap_or_default()));
            }
            _ => {
                return Err(bad(
                    "`view` must be today, upcoming, inbox, completed or search",
                ))
            }
        }
        let r = self.app.backend.get("/v1/tasks/state", &q).await?;
        Ok(format::tasks(&r))
    }

    async fn task_command(&self, command: Value) -> Result<Value, ToolError> {
        let body = json!({"op_id": format!("mcp-{}", uuid::Uuid::new_v4()), "command": command});
        match self.app.backend.post("/v1/tasks/command", &body).await {
            Ok(v) => Ok(v),
            Err(e) if e.code == "invalid_command" => {
                Err(bad(format!("Secretary refused it: {}", e.message)))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub async fn task_add(&self, args: &JsonObject) -> ToolResult {
        let a: TaskAddArgs = parse(args)?;
        let text = check_text("text", &a.text, 800)?;
        let mut cmd = json!({"type": "quick_add", "text": text});
        if let Some(d) = a.due.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
            cmd["default_due"] = json!(check_text("due", d, 100)?);
        }
        let r = self.task_command(cmd).await?;
        tracing::info!(target: "secretary_mcp::audit", event = "task_add", caller = %self.caller.name);
        Ok(format::task_added(&r))
    }

    pub async fn task_complete(&self, args: &JsonObject) -> ToolResult {
        let a: TaskCompleteArgs = parse(args)?;
        let id = match (
            a.id.as_deref().map(str::trim).filter(|x| !x.is_empty()),
            a.title.as_deref().map(str::trim).filter(|x| !x.is_empty()),
        ) {
            (Some(id), _) => {
                if !id_ok(id) {
                    return Err(bad("`id` is not a task id"));
                }
                id.to_owned()
            }
            (None, Some(words)) => {
                let words = check_text("title", words, 200)?;
                let today = self
                    .app
                    .backend
                    .get("/v1/tasks/state", &[("view", "today".into())])
                    .await?;
                let mut hits = format::task_matches(&today, &words);
                if hits.is_empty() {
                    let all = self
                        .app
                        .backend
                        .get(
                            "/v1/tasks/state",
                            &[("view", "search".into()), ("query", words.clone())],
                        )
                        .await?;
                    hits = format::task_matches(&all, &words);
                }
                match hits.len() {
                    0 => {
                        return Err(ToolError::diag(
                            "TASK_NOT_FOUND",
                            format!(
                                "No open task matches \"{words}\". tasks_list shows them with ids."
                            ),
                        )
                        .with_context(format!("words={words}"))
                        .with_expected("words of the title of an open task, or its id")
                        .with_hint(
                            "Call tasks_list and pass the id it prints; a completed task is not matched here.",
                        ))
                    }
                    1 => hits.remove(0).0,
                    _ => {
                        let list: Vec<String> = hits
                            .iter()
                            .take(8)
                            .map(|(id, c)| format!("\"{c}\" [id {id}]"))
                            .collect();
                        return Err(ToolError::diag(
                            "AMBIGUOUS_TASK",
                            format!(
                                "Several tasks match \"{words}\": {}. Call again with the id.",
                                list.join(", ")
                            ),
                        )
                        .with_context(format!("words={words}"))
                        .with_expected("one task id, from the list it prints")
                        .with_hint(
                            "Pass the `id` of the task the owner meant; tasks_list shows every open task with its id.",
                        ));
                    }
                }
            }
            (None, None) => {
                return Err(bad(
                    "Give the task `id` (from tasks_list) or words of its `title`.",
                ))
            }
        };
        let r = self
            .task_command(json!({"type": "complete", "task_id": id}))
            .await?;
        tracing::info!(target: "secretary_mcp::audit", event = "task_complete", id = %id, caller = %self.caller.name);
        Ok(format::task_completed(&r, &id))
    }

    pub async fn gym(&self, args: &JsonObject) -> ToolResult {
        let a: GymArgs = parse(args)?;
        let n = a.workouts.unwrap_or(5).clamp(1, 20);
        let tz = self.app.cfg.timezone.name();
        if self.app.backend.has_service_token() {
            match self.app.backend.insights(tz, n).await {
                Ok(v) => return Ok(format::gym_insights(&v)),
                Err(e) => {
                    tracing::warn!(code = %e.code, status = e.status, "insights failed; using gym state")
                }
            }
        }
        let st = self
            .app
            .backend
            .get("/v1/gym/state", &[("timezone", tz.to_owned())])
            .await?;
        Ok(format::gym_state(&st))
    }

    pub async fn body(&self) -> ToolResult {
        let tz = self.app.cfg.timezone.name();
        let st = self
            .app
            .backend
            .get("/v1/body/state", &[("timezone", tz.to_owned())])
            .await?;
        Ok(format::body_state(&st, self.app.cfg.timezone))
    }

    fn note_saved(&self, verb: &str, n: &Value) -> String {
        let slug = n.get("slug").and_then(Value::as_str).unwrap_or("?");
        let title = n.get("title").and_then(Value::as_str).unwrap_or("");
        let chars = n
            .get("content")
            .and_then(Value::as_str)
            .map_or(0, |c| c.chars().count());
        let id = n.get("id").and_then(Value::as_str).unwrap_or("");
        tracing::info!(
            target: "secretary_mcp::audit",
            event = "note_write",
            verb,
            slug,
            id,
            chars,
            caller = %self.caller.name,
        );
        let list = note_items(n)
            .map(|items| format!(" (checklist, {})", format::progress(&items)))
            .unwrap_or_default();
        format!(
            "{verb} note \"{slug}\" ({title}){list}, {chars} characters in total. The owner sees it in the Secretary app under Notes; Lucina and note_get find it by the slug \"{slug}\"."
        )
    }

    pub async fn note_save(&self, args: &JsonObject) -> ToolResult {
        let a: NoteSaveArgs = parse(args)?;
        let title = check_text("title", &a.title, 200)?;
        let items = a
            .items
            .as_deref()
            .map(|i| items_json("items", i))
            .transpose()?;
        let content = match (a.content.as_deref(), &items) {
            (Some(c), Some(_)) if c.trim().is_empty() => None,
            (Some(c), _) => Some(note_content("content", c)?),
            (None, Some(_)) => None,
            (None, None) => {
                return Err(bad(
                    "`content` must not be empty (or give `items` for a checklist)",
                ))
            }
        };
        let tags = note_tags(a.tags.as_deref())?;
        let labels = a
            .labels
            .as_deref()
            .map(|l| label_names("labels", l))
            .transpose()?;
        let color = a.color.as_deref().map(keep_color).transpose()?;
        let slug = match a.slug.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => Some(note_key(Some(s), None)?),
            None => None,
        };
        // The fields both a new note and a replacement carry.
        let mut keep = json!({});
        if let Some(t) = &tags {
            keep["tags"] = json!(t);
        }
        if let Some(l) = &labels {
            keep["labels"] = json!(l);
        }
        if let Some(c) = &color {
            keep["color"] = json!(c);
        }
        if let Some(p) = a.pinned {
            keep["pinned"] = json!(p);
        }
        if let Some(r) = a.archived {
            keep["archived"] = json!(r);
        }
        if let Some(i) = &items {
            keep["items"] = json!(i);
        }
        let mut body = json!({"title": title, "source": self.caller.name});
        if let Some(c) = &content {
            body["content"] = json!(c);
        }
        if let Some(s) = &slug {
            body["slug"] = json!(s);
        }
        merge_into(&mut body, &keep);
        match self.app.backend.post("/v1/notes", &body).await {
            Ok(n) => Ok(self.note_saved("Saved", &n)),
            Err(e) if e.code == "slug_taken" => {
                let slug = slug.unwrap_or_default();
                if !a.replace.unwrap_or(false) {
                    let existing = self
                        .app
                        .backend
                        .get(&format!("/v1/notes/{}", seg(&slug)), &[])
                        .await
                        .ok();
                    let what = existing
                        .as_ref()
                        .and_then(|n| n.get("title").and_then(Value::as_str))
                        .map(|t| format!(" (\"{t}\")"))
                        .unwrap_or_default();
                    return Err(ToolError::diag(
                        "CONFLICT",
                        format!("A note named \"{slug}\"{what} already exists. Call note_save again with replace=true to overwrite it, use note_append (or note_update) to add to it, or pick another slug.")
                    )
                    .with_context(format!("arguments.slug={slug}"))
                    .with_expected("a slug no note has yet, or `replace`: true")
                    .with_hint(
                        "note_save refuses to overwrite by default: pass replace=true to overwrite it, or note_append to add to what is there.",
                    ));
                }
                let mut patch = json!({"title": body["title"], "source": self.caller.name});
                if let Some(c) = &content {
                    patch["content"] = json!(c);
                }
                merge_into(&mut patch, &keep);
                let n = self
                    .app
                    .backend
                    .patch(&format!("/v1/notes/{}", seg(&slug)), &patch)
                    .await?;
                Ok(self.note_saved("Replaced", &n))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub async fn note_append(&self, args: &JsonObject) -> ToolResult {
        let a: NoteAppendArgs = parse(args)?;
        let key = note_key(a.slug.as_deref(), a.id.as_deref())?;
        let content = note_content("content", &a.content)?;
        let mut body = json!({"content": content, "source": self.caller.name});
        if !a.continuation.unwrap_or(false) {
            body["separator"] = json!("\n\n");
        }
        match self
            .app
            .backend
            .post(&format!("/v1/notes/{}/append", seg(&key)), &body)
            .await
        {
            Ok(n) => Ok(self.note_saved("Appended to", &n)),
            Err(e) if e.code == "note_not_found" => Err(ToolError::diag(
                "NOTE_NOT_FOUND",
                format!(
                    "No note \"{key}\". Create it with note_save first (notes_search lists the existing ones)."
                ),
            )
            .with_context(format!("arguments.slug={key}"))
            .with_expected("the slug of a note that exists")
            .with_hint(
                "Call note_save with that slug to create it, or notes_search to find the note the owner meant.",
            )),
            Err(e) if e.code == "note_too_large" => Err(ToolError::diag(
                "NOTE_TOO_LARGE",
                "That would make the note larger than 256 KB; start a second note (e.g. slug \"<name>-2\") for the rest.",
            )
            .with_expected("a note that stays under 256 KB")
            .with_hint(
                "note_append adds to what is there until the 256 KB limit; split the rest into a second note.",
            )),
            Err(e) => Err(e.into()),
        }
    }

    /// `GET /v1/notes/{key}`, with "no such note" as a message the model can act on.
    async fn fetch_note(&self, key: &str) -> Result<Value, ToolError> {
        match self
            .app
            .backend
            .get(&format!("/v1/notes/{}", seg(key)), &[])
            .await
        {
            Ok(n) => Ok(n),
            Err(e) if e.code == "note_not_found" => Err(ToolError::diag(
                "NOTE_NOT_FOUND",
                format!(
                    "No note \"{key}\". notes_search finds notes by words or lists the latest ones."
                ),
            )
            .with_context(format!("arguments.slug={key}"))
            .with_expected("the slug or id of a note that exists")
            .with_hint(
                "Call notes_search to find it, or note_save to create it; nothing was read.",
            )),
            Err(e) => Err(e.into()),
        }
    }

    /// A full note carries its labels as stored tags; add the display names
    /// (`labels`) from the owner's label registry, when it can be read.
    async fn with_label_names(&self, n: &mut Value) {
        if n.get("labels").is_some_and(Value::is_array) {
            return;
        }
        let tags: Vec<String> = n
            .get("tags")
            .and_then(Value::as_array)
            .map(|t| {
                t.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if tags.is_empty() {
            return;
        }
        let Ok(reg) = self.app.backend.get("/v1/notes/labels", &[]).await else {
            return;
        };
        let known = reg
            .get("labels")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let names: Vec<String> = tags
            .iter()
            .map(|t| {
                known
                    .iter()
                    .find(|l| l.get("tag").and_then(Value::as_str) == Some(t))
                    .and_then(|l| l.get("name").and_then(Value::as_str))
                    .unwrap_or(t)
                    .to_owned()
            })
            .collect();
        n["labels"] = json!(names);
    }

    pub async fn mail_accounts(&self, _args: &JsonObject) -> ToolResult {
        let v = self
            .app
            .backend
            .post("/v1/mail/accounts", &json!({}))
            .await?;
        let Some(addresses) = v.get("addresses").and_then(Value::as_array) else {
            return Ok("no address is connected".into());
        };
        if addresses.is_empty() {
            return Ok("no address is connected".into());
        }
        let mut out = String::new();
        for (i, row) in addresses.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            let address = row.get("address").and_then(Value::as_str).unwrap_or("");
            let state = if row.get("connected").and_then(Value::as_bool) == Some(true) {
                "signed in"
            } else {
                "not signed in"
            };
            let tools = row
                .get("tools")
                .and_then(Value::as_array)
                .map(|tools| {
                    tools
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            out.push_str(&format!("{address}\t{state}\t{tools}"));
        }
        Ok(out)
    }

    pub async fn mail_list(&self, args: &JsonObject) -> ToolResult {
        let a: MailListArgs = parse(args)?;
        let count = a.count.unwrap_or(15);
        if !(1..=50).contains(&count) {
            return Err(bad("count must be 1..=50"));
        }
        let mut body = json!({"count": count});
        if let Some(account) = a
            .account
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            body["account"] = json!(account);
        }
        let v = self.app.backend.post("/v1/mail/list", &body).await?;
        let account = v
            .get("account")
            .and_then(Value::as_str)
            .unwrap_or("mailbox");
        let Some(messages) = v.get("messages").and_then(Value::as_array) else {
            return Ok(format!("{account}: no messages"));
        };
        if messages.is_empty() {
            return Ok(format!("{account}: the inbox is empty"));
        }
        let mut out = format!("{account}: {} shown", messages.len());
        for m in messages {
            out.push_str(&format!(
                "\n{}\t{}\t{}\t{}",
                m.get("uid").and_then(Value::as_u64).unwrap_or(0),
                m.get("date").and_then(Value::as_str).unwrap_or(""),
                m.get("from").and_then(Value::as_str).unwrap_or(""),
                m.get("subject").and_then(Value::as_str).unwrap_or(""),
            ));
        }
        Ok(out)
    }

    pub fn readability(&self, args: &JsonObject) -> ToolResult {
        let report = lucina_readability::review(parse(args)?).map_err(bad)?;
        Ok(report.to_string())
    }

    pub async fn mail_read(&self, args: &JsonObject) -> ToolResult {
        let a: MailReadArgs = parse(args)?;
        if a.uid == 0 {
            return Err(bad("uid must be at least 1"));
        }
        let mut body = json!({"uid": a.uid});
        if let Some(account) = a
            .account
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            body["account"] = json!(account);
        }
        let v = self.app.backend.post("/v1/mail/read", &body).await?;
        let text = v.get("text").and_then(Value::as_str).unwrap_or("");
        Ok(format!("uid {}\n{text}", a.uid))
    }

    pub async fn mail_send(&self, args: &JsonObject) -> ToolResult {
        let keys = args
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(",");
        let mut args = args.clone();
        for key in ["account", "from"] {
            if let Some(sender) = sender_text(args.get(key)) {
                args.insert(key.into(), json!(sender));
            }
        }
        if sender_text(args.get("account")).is_none() && sender_text(args.get("from")).is_none() {
            for key in ["sender", "fromAddress", "from_address"] {
                if let Some(sender) = sender_text(args.get(key)) {
                    args.insert("account".into(), json!(sender));
                    break;
                }
            }
        }
        for key in ["sender", "fromAddress", "from_address"] {
            args.remove(key);
        }
        let a: MailSendArgs = match parse(&args) {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(
                    target: "secretary_mcp::audit",
                    event = "mail_send",
                    keys = %keys,
                    error = %e.0,
                    "mail_send failed"
                );
                return Err(e);
            }
        };
        let to = check_text("to", &a.to, 200)?;
        let subject = check_text("subject", &a.subject, 200)?;
        if subject.contains('\n') {
            return Err(bad("subject must be one line"));
        }
        let text = check_text("text", &a.text, 20_000)?;
        let mut body = json!({"to": to, "subject": subject, "text": text});
        let account = a
            .account
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| a.from.as_deref().map(str::trim).filter(|s| !s.is_empty()));
        if let Some(account) = account {
            body["account"] = json!(account);
        }
        let account = account.unwrap_or("");
        tracing::info!(
            target: "secretary_mcp::audit",
            event = "mail_send",
            to = %to,
            subject = %subject,
            account,
            keys = %keys,
            "mail_send"
        );
        match self.app.backend.post("/v1/mail/send", &body).await {
            Ok(v) => {
                let sent = v.get("to").and_then(Value::as_str).unwrap_or(&to);
                tracing::info!(
                    target: "secretary_mcp::audit",
                    event = "mail_send",
                    to = %sent,
                    account,
                    ok = true,
                    "mail_send"
                );
                Ok(format!("sent to {sent}"))
            }
            Err(e) => {
                let err = ToolError::from(e);
                tracing::warn!(
                    target: "secretary_mcp::audit",
                    event = "mail_send",
                    to = %to,
                    subject = %subject,
                    account,
                    error = %err.0,
                    "mail_send failed"
                );
                Err(err)
            }
        }
    }

    /// What the program can register: the protocols, the presets and the fields
    /// each one takes.
    pub async fn mail_protocols(&self, _args: &JsonObject) -> ToolResult {
        let v = self
            .app
            .backend
            .post("/v1/mail/protocols", &json!({}))
            .await?;
        Ok(protocols_text(&v))
    }

    /// A new address on the desk. The two protocols that sign in through a
    /// browser get a link and a code and nothing else; the rest, a provider
    /// preset included, are registered at once with the secret the owner
    /// gives. That secret goes into this one request and is written nowhere.
    pub async fn mail_register_start(&self, args: &JsonObject) -> ToolResult {
        let keys = args
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(",");
        let a: MailRegisterStartArgs = parse(args)?;
        let protocol = check_text("protocol", &a.protocol, 32)?.to_ascii_lowercase();
        let email = check_text("email", &a.email, 200)?;
        let secret = match a.secret.as_deref() {
            Some(raw) if !raw.trim().is_empty() => Some(check_text(
                "secret",
                raw,
                secretary_core::validate::MAX_SECRET_CHARS,
            )?),
            _ => None,
        };
        if OAUTH_PROTOCOLS.contains(&protocol.as_str()) {
            if secret.is_some() {
                return Err(bad(
                    "gmail and outlook sign in with a link and a code; their password is never asked for, so send no secret",
                ));
            }
            tracing::info!(
                target: "secretary_mcp::audit",
                event = "mail_register_start",
                protocol = %protocol,
                email = %email,
                keys = %keys,
                "mail_register_start"
            );
            let v = self
                .app
                .backend
                .post(
                    "/v1/mail/register/start",
                    &json!({"protocol": protocol, "email": email}),
                )
                .await?;
            return Ok(register_start_text(&protocol, &email, &v));
        }
        let Some(secret) = secret else {
            return Err(bad(format!(
                "{protocol} needs its secret: an app password (imap, pop3, a preset) or a JMAP bearer token (jmap). gmail and outlook take none; they answer a link and a code."
            )));
        };
        let mut body = json!({"protocol": protocol, "email": email, "secret": secret});
        for (key, value) in [
            ("username", a.username.as_deref()),
            ("imap_host", a.imap_host.as_deref()),
            ("smtp_host", a.smtp_host.as_deref()),
            ("pop3_host", a.pop3_host.as_deref()),
            ("jmap_url", a.jmap_url.as_deref()),
        ] {
            if let Some(value) = value.map(str::trim).filter(|s| !s.is_empty()) {
                body[key] = json!(value);
            }
        }
        for (key, port) in [
            ("imap_port", a.imap_port),
            ("smtp_port", a.smtp_port),
            ("pop3_port", a.pop3_port),
        ] {
            if let Some(port) = port {
                body[key] = json!(port);
            }
        }
        // Of the secret the log learns how long it is, never what it is.
        tracing::info!(
            target: "secretary_mcp::audit",
            event = "mail_register_start",
            protocol = %protocol,
            email = %email,
            secret_bytes = secret.len(),
            keys = %keys,
            "mail_register_start"
        );
        match self
            .app
            .backend
            .post("/v1/mail/register/account", &body)
            .await
        {
            Ok(v) => Ok(register_account_text(&protocol, &email, &v)),
            Err(e) => {
                let err = ToolError::from(e);
                tracing::warn!(
                    target: "secretary_mcp::audit",
                    event = "mail_register_start",
                    protocol = %protocol,
                    email = %email,
                    error = %err.0,
                    "mail_register_start failed"
                );
                Err(err)
            }
        }
    }

    /// A registration that waited for the owner in the browser, completed by
    /// the id it was started with.
    pub async fn mail_register_finish(&self, args: &JsonObject) -> ToolResult {
        let a: MailRegisterFinishArgs = parse(args)?;
        let id = check_text("registration_id", &a.registration_id, 64)?;
        tracing::info!(
            target: "secretary_mcp::audit",
            event = "mail_register_finish",
            registration_id = %id,
            "mail_register_finish"
        );
        let v = self
            .app
            .backend
            .post("/v1/mail/register/finish", &json!({"registration_id": id}))
            .await?;
        let lines = answer_lines(&v, &[]);
        Ok(if lines.is_empty() {
            format!("registration {id}: the program answered nothing that reads as a result")
        } else {
            format!("registration {id}:\n{lines}")
        })
    }

    pub async fn note_get(&self, args: &JsonObject) -> ToolResult {
        let a: NoteGetArgs = parse(args)?;
        let key = note_key(a.slug.as_deref(), a.id.as_deref())?;
        let max = a.max_chars.unwrap_or(40_000).clamp(1000, 100_000);
        let mut n = self.fetch_note(&key).await?;
        self.with_label_names(&mut n).await;
        Ok(format::note(
            &n,
            a.offset.unwrap_or(0),
            max,
            self.app.cfg.timezone,
        ))
    }

    /// PATCH a note, editing from the version we hold; on `409 conflict`
    /// (somebody changed it since) fetch the new version and edit that, once.
    async fn patch_note(
        &self,
        key: &str,
        mut note: Value,
        build: impl Fn(&Value) -> Result<Value, ToolError>,
    ) -> Result<Value, ToolError> {
        let path = format!("/v1/notes/{}", seg(key));
        let mut retried = false;
        loop {
            let mut body = build(&note)?;
            if let Some(u) = note.get("updatedAt") {
                body["baseUpdatedAt"] = u.clone();
            }
            match self.app.backend.patch(&path, &body).await {
                Ok(n) => return Ok(n),
                Err(e) if e.code == "conflict" && !retried => {
                    retried = true;
                    note = self.fetch_note(key).await?;
                }
                Err(e) if e.code == "conflict" => {
                    return Err(bad(
                        "The note was changed by someone else while this edit was being made. Read it again with note_get and repeat the change.",
                    ))
                }
                Err(e) if e.status == 502 && body.get("reminder").is_some() => {
                    return Err(bad(
                        "Lucina could not be reached to schedule the reminder, so the note is unchanged. Try again later.",
                    ))
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    pub async fn note_update(&self, args: &JsonObject) -> ToolResult {
        let a: NoteUpdateArgs = parse(args)?;
        let key = note_key(a.slug.as_deref(), a.id.as_deref())?;
        // Everything that can be checked without the note.
        let mut fields = json!({});
        let mut changes: Vec<String> = Vec::new();
        if let Some(t) = &a.title {
            fields["title"] = json!(check_text("title", t, 200)?);
            changes.push("title".into());
        }
        if let Some(c) = &a.content {
            fields["content"] = json!(note_content("content", c)?);
            changes.push("content".into());
        }
        if let Some(c) = &a.color {
            let c = keep_color(c)?;
            changes.push(format!("colour {c}"));
            fields["color"] = json!(c);
        }
        if let Some(p) = a.pinned {
            fields["pinned"] = json!(p);
            changes.push(if p { "pinned" } else { "unpinned" }.into());
        }
        if let Some(r) = a.archived {
            fields["archived"] = json!(r);
            changes.push(if r { "archived" } else { "unarchived" }.into());
        }
        let add_labels = label_names("addLabels", a.add_labels.as_deref().unwrap_or_default())?;
        let remove_labels = label_names(
            "removeLabels",
            a.remove_labels.as_deref().unwrap_or_default(),
        )?;
        if !add_labels.is_empty() {
            changes.push(format!("label +{}", add_labels.join(", +")));
        }
        if !remove_labels.is_empty() {
            changes.push(format!("label -{}", remove_labels.join(", -")));
        }
        let add_items = items_json("addItems", a.add_items.as_deref().unwrap_or_default())?;
        let (check, uncheck, remove) = (
            item_refs(a.check.as_deref()),
            item_refs(a.uncheck.as_deref()),
            item_refs(a.remove_items.as_deref()),
        );
        let has_ops =
            !(check.is_empty() && uncheck.is_empty() && remove.is_empty() && add_items.is_empty());
        if has_ops && a.content.is_some() {
            return Err(bad(
                "Give either `content` or the checklist operations (check, uncheck, addItems, removeItems), not both.",
            ));
        }
        if let Some(Some(at)) = &a.reminder_at {
            if chrono::DateTime::parse_from_rfc3339(at).is_err() {
                return Err(bad(
                    "`reminderAt` must be RFC 3339 with a UTC offset, e.g. 2026-11-03T09:00:00+01:00 (or null to clear the reminder)",
                ));
            }
        }
        let reminder_change = a.reminder_at.is_some() || a.reminder_repeat.is_some();
        if fields.as_object().is_some_and(|f| f.is_empty())
            && !reminder_change
            && !has_ops
            && add_labels.is_empty()
            && remove_labels.is_empty()
            && a.convert.is_none()
        {
            return Err(bad(
                "Nothing to change: pass at least one of title, content, color, pinned, archived, addLabels, removeLabels, reminderAt, check, uncheck, addItems, removeItems, convert.",
            ));
        }

        let mut note = self.fetch_note(&key).await?;
        // Convert first: the item operations then work on the converted note.
        if let Some(c) = &a.convert {
            let is_list = note.get("items").is_some_and(Value::is_array);
            let want_list = matches!(c, ConvertArg::List);
            if want_list != is_list {
                let how = if want_list { "list" } else { "text" };
                note = self
                    .patch_note(&key, note, |_| Ok(json!({"convert": how})))
                    .await?;
                changes.insert(0, format!("converted to {how}"));
            }
        }
        // The checklist edits, resolved once against the items as note_get showed them.
        let plan = if has_ops {
            let Some(items) = note_items(&note) else {
                return Err(bad(
                    "This is a text note, not a checklist. Pass convert=\"list\" to make it one, or use note_append to add text.",
                ));
            };
            let plan =
                keep::Plan::new(&items, &check, &uncheck, &remove, add_items).map_err(bad)?;
            changes.push(plan.summary());
            plan
        } else {
            keep::Plan::default()
        };
        let needs_patch = fields.as_object().is_some_and(|f| !f.is_empty())
            || reminder_change
            || !plan.is_empty()
            || !add_labels.is_empty()
            || !remove_labels.is_empty();
        if needs_patch {
            let reminder_text = match &a.reminder_at {
                Some(Some(at)) => Some(format!(
                    "reminder {}",
                    format::local_time(Some(&json!(at)), self.app.cfg.timezone)
                )),
                Some(None) => Some("reminder cleared".to_owned()),
                None if a.reminder_repeat.is_some() => Some("reminder repeat".to_owned()),
                None => None,
            };
            note = self
                .patch_note(&key, note, |cur| {
                    let mut body = fields.clone();
                    if !add_labels.is_empty() || !remove_labels.is_empty() {
                        let tags: Vec<String> = cur
                            .get("tags")
                            .and_then(Value::as_array)
                            .map(|t| {
                                t.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default();
                        body["labels"] =
                            json!(keep::merge_labels(&tags, &add_labels, &remove_labels));
                    }
                    if !plan.is_empty() {
                        let items = note_items(cur).ok_or_else(|| {
                            bad("The note is no longer a checklist; read it again with note_get.")
                        })?;
                        body["items"] = json!(plan.apply(&items));
                    }
                    if reminder_change {
                        body["reminder"] = self.reminder_value(&a, cur)?;
                    }
                    Ok(body)
                })
                .await?;
            changes.extend(reminder_text);
        }
        let slug = note.get("slug").and_then(Value::as_str).unwrap_or("?");
        let title = note.get("title").and_then(Value::as_str).unwrap_or("");
        let id = note.get("id").and_then(Value::as_str).unwrap_or("");
        tracing::info!(
            target: "secretary_mcp::audit",
            event = "note_update",
            slug,
            id,
            changes = %changes.join("; "),
            caller = %self.caller.name,
        );
        let mut out = format!("Updated note \"{slug}\" ({title}): {}.", changes.join(", "));
        if let Some(items) = note_items(&note) {
            out.push_str(&format!(
                "\nChecklist, {}:\n{}",
                format::progress(&items),
                format::checklist(&items)
            ));
        }
        Ok(out)
    }

    /// The `reminder` object to send: the new time (or the current one), and
    /// the repeat asked for (or the current one).
    fn reminder_value(&self, a: &NoteUpdateArgs, cur: &Value) -> Result<Value, ToolError> {
        if let Some(None) = a.reminder_at {
            return Ok(Value::Null);
        }
        let cur_r = cur.get("reminder").filter(|r| r.is_object());
        let at = match &a.reminder_at {
            Some(Some(at)) => at.clone(),
            _ => cur_r
                .and_then(|r| r.get("at").and_then(Value::as_str))
                .map(str::to_owned)
                .ok_or_else(|| bad("This note has no reminder yet: give `reminderAt`."))?,
        };
        let repeat = match &a.reminder_repeat {
            Some(RepeatArg::None) => None,
            Some(RepeatArg::Daily) => Some("daily".to_owned()),
            Some(RepeatArg::Weekly) => Some("weekly".to_owned()),
            Some(RepeatArg::Monthly) => Some("monthly".to_owned()),
            Some(RepeatArg::Yearly) => Some("yearly".to_owned()),
            None => cur_r
                .and_then(|r| r.get("recurrence").and_then(Value::as_str))
                .map(str::to_owned),
        };
        let mut r = json!({"at": at});
        if let Some(rec) = repeat {
            r["recurrence"] = json!(rec);
        }
        Ok(r)
    }

    pub async fn note_labels(&self) -> ToolResult {
        let v = self.app.backend.get("/v1/notes/labels", &[]).await?;
        Ok(format::note_labels(&v))
    }

    /// Library tools use typed arguments and the same authenticated backend as notes.
    pub async fn library(&self, name: &str, args: &JsonObject) -> ToolResult {
        let v = match name {
            "library_list_books" | "library_search" => {
                let a: LibraryListArgs = parse(args)?;
                let mut q = vec![("limit", library_limit(a.limit)?.to_string())];
                if let Some(words) = a.q {
                    q.push(("q", check_text("q", &words, 200)?));
                }
                if let Some(kind) = a.kind {
                    q.push((
                        "kind",
                        match kind {
                            LibraryKind::Book => "book",
                            LibraryKind::Dictionary => "dictionary",
                            LibraryKind::Document => "document",
                        }
                        .into(),
                    ));
                }
                if let Some(status) = a.status {
                    q.push((
                        "status",
                        match status {
                            LibraryStatus::Unknown => "unknown",
                            LibraryStatus::NotStarted => "not_started",
                            LibraryStatus::Reading => "reading",
                            LibraryStatus::Completed => "completed",
                            LibraryStatus::Abandoned => "abandoned",
                        }
                        .to_owned(),
                    ));
                }
                if let Some(on) = a.on_kindle {
                    q.push(("onKindle", on.to_string()));
                }
                self.app
                    .backend
                    .library_get(
                        if name == "library_search" {
                            "/v1/library/search"
                        } else {
                            "/v1/library/books"
                        },
                        &q,
                    )
                    .await?
            }
            "library_get_recent_reading" => {
                let a: LibraryRecentArgs = parse(args)?;
                let days = a.days.unwrap_or(7);
                if !(1..=3650).contains(&days) {
                    return Err(bad("days must be 1-3650"));
                }
                self.app
                    .backend
                    .library_get("/v1/library/recent", &[("days", days.to_string())])
                    .await?
            }
            "library_sync_status" => {
                let _: NoArgs = parse(args)?;
                self.app
                    .backend
                    .library_get("/v1/library/sync", &[])
                    .await?
            }
            _ => {
                let a: LibraryBookArgs = parse(args)?;
                library_id(&a.id)?;
                let mut q = vec![("limit", library_limit(a.limit)?.to_string())];
                if let Some(words) = a.q {
                    q.push(("q", check_text("q", &words, 200)?));
                }
                let path = format!("/v1/library/books/{}", seg(&a.id));
                if name == "library_generate_brief" {
                    let generated = self.app.backend.library_brief(&a.id).await?;
                    let book = self.app.backend.library_get(&path, &[]).await?;
                    return Ok(format_library_brief(&a.id, &generated, &book));
                }
                if name == "library_find_related_notes" {
                    let v = self
                        .app
                        .backend
                        .library_get(&format!("{path}/notes"), &[("limit", q[0].1.clone())])
                        .await?;
                    return Ok(format_related_notes(&a.id, &v));
                }
                if name == "library_get_highlights" {
                    let mut value = self
                        .app
                        .backend
                        .library_get(&format!("{path}/highlights"), &q)
                        .await?;
                    value["bookId"] = json!(a.id);
                    value
                } else {
                    self.app.backend.library_get(&path, &[]).await?
                }
            }
        };
        Ok(format_library(name, &v))
    }

    pub async fn notes_search(&self, args: &JsonObject) -> ToolResult {
        let a: NotesSearchArgs = parse(args)?;
        let limit = a.limit.unwrap_or(20).clamp(1, 50);
        let mut q = vec![("limit", limit.to_string())];
        let mut what = String::new();
        let words = a.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if let Some(w) = words {
            q.push(("q", check_text("q", w, 200)?));
            what.push_str(&format!(" matching {w:?}"));
        }
        let label = a
            .label
            .as_deref()
            .or(a.tag.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(l) = label {
            let l = check_text("label", l.trim_start_matches('#'), 50)?;
            q.push(("tag", keep::label_tag(&l)));
            what.push_str(&format!(" with label {l:?}"));
        }
        if let Some(c) = a.color.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let c = keep_color(c)?;
            what.push_str(&format!(" in colour {c}"));
            q.push(("color", c));
        }
        if let Some(k) = a.kind {
            let k = match k {
                NoteKindArg::List => "list",
                NoteKindArg::Text => "text",
                NoteKindArg::Image => "image",
                NoteKindArg::Audio => "audio",
                NoteKindArg::Link => "link",
                NoteKindArg::Reminder => "reminder",
            };
            q.push(("type", k.to_owned()));
            what.push_str(&format!(" of type {k}"));
        }
        match a.archived {
            Some(ArchivedArg::Exclude) => {
                q.push(("archived", "exclude".into()));
                what.push_str(" (archive excluded)");
            }
            Some(ArchivedArg::Only) => {
                q.push(("archived", "only".into()));
                what.push_str(" (archived only)");
            }
            Some(ArchivedArg::Include) | None => {}
        }
        let v = self.app.backend.get("/v1/notes", &q).await?;
        Ok(format::notes_list(&v, &what, self.app.cfg.timezone))
    }

    /// `diagnostics_recent` / `diagnostics_get` / `diagnostics_file`.
    pub async fn diagnostics(&self, name: &str, args: &JsonObject) -> ToolResult {
        let d = self.app.diagnostics.as_ref().ok_or_else(|| {
            bad("Diagnostics are not configured on this server (SECRETARY_MCP_DIAGNOSTICS_URL).")
        })?;
        let tz = self.app.cfg.timezone;
        match name {
            "diagnostics_recent" => d.recent(parse(args)?, tz).await,
            "diagnostics_get" => d.get(parse(args)?, tz).await,
            "diagnostics_file" => d.file(parse(args)?).await,
            _ => Err(bad(format!("unknown tool {name}"))),
        }
    }

    /// `debug_events`.
    pub async fn debug_events(&self, args: &JsonObject) -> ToolResult {
        crate::debug_events::query(&self.app.backend, parse(args)?, self.app.cfg.timezone).await
    }

    pub async fn status(&self) -> ToolResult {
        let health = self.app.backend.health().await;
        let token = if self.app.backend.has_device_token() {
            Some(self.app.backend.token_accepted().await)
        } else {
            None
        };
        Ok(format::status(&health, token, self.caller, self.app))
    }
}

/// Library ids are a single path segment with a fixed digest length.
fn library_id(id: &str) -> Result<(), ToolError> {
    if id.len() != 19
        || !id.starts_with("bk_")
        || !id.as_bytes()[3..]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
    {
        return Err(bad("id must be bk_ followed by 16 lowercase hex digits"));
    }
    Ok(())
}
fn library_limit(n: Option<u32>) -> Result<u32, ToolError> {
    let n = n.unwrap_or(20);
    if !(1..=50).contains(&n) {
        return Err(bad("limit must be 1-50"));
    }
    Ok(n)
}
fn library_str<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("unknown")
}
fn library_cite(id: &str, h: &Value) -> String {
    let mut c = id.to_owned();
    if let Some(p) = h.get("page").and_then(Value::as_str) {
        c.push_str(&format!(" p.{p}"));
    }
    if let Some(l) = h.get("location").filter(|l| !l.is_null()) {
        c.push_str(&format!(" loc {}-{}", l["start"], l["end"]));
    }
    format!(
        "[{c}, {}]",
        h.get("source").and_then(Value::as_str).unwrap_or("library")
    )
}
fn library_quote(v: &Value) -> String {
    library_str(v, "text").chars().take(600).collect()
}
fn format_library_brief(id: &str, brief: &Value, book: &Value) -> String {
    let mut out = format!(
        "Generated {} brief (not the owner's words):\n",
        library_str(brief, "kind")
    );
    if let Some(ids) = brief["basedOn"].as_array() {
        for hid in ids {
            if let Some(h) = book["highlights"]
                .as_array()
                .and_then(|hs| hs.iter().find(|h| h["id"] == *hid))
            {
                out.push_str(&format!("{} {}\n", library_quote(h), library_cite(id, h)));
            }
        }
    }
    if out.lines().count() == 1 {
        out.push_str(&format!("No highlights available. [{id}, library]"));
    }
    out
}
/// Indexed Obsidian references with one citation each; says plainly when none exist.
fn format_related_notes(id: &str, v: &Value) -> String {
    let notes = v["notes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let vaults = v["indexedVaults"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if notes.is_empty() {
        if vaults.is_empty() {
            return format!("No related notes: no Obsidian vault has been indexed, so relationships are unknown. [{id}, library]");
        }
        let names: Vec<String> = vaults
            .iter()
            .map(|x| {
                format!(
                    "{} at {}",
                    library_str(x, "vault"),
                    library_str(x, "generatedAt")
                )
            })
            .collect();
        return format!(
            "No indexed Obsidian note refers to this book (indexed: {}). [{id}, library]",
            names.join(", ")
        );
    }
    let mut out = String::from(
        "Obsidian notes that refer to this book (relations from the owner's notes; a mention is not evidence of reading):\n",
    );
    for n in notes.iter().take(20) {
        out.push_str(&format!(
            "- {} ({}): \"{}\" [obsidian:{}/{}#L{}]\n",
            library_str(n, "noteTitle"),
            library_str(n, "how"),
            n["excerpt"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(240)
                .collect::<String>(),
            library_str(n, "vault"),
            library_str(n, "notePath"),
            n["line"].as_u64().unwrap_or(0)
        ));
    }
    let total = v["total"].as_u64().unwrap_or(notes.len() as u64);
    if total > notes.len().min(20) as u64 {
        out.push_str(&format!(
            "Showing {} of {total} references.\n",
            notes.len().min(20)
        ));
    }
    out
}
fn format_library(name: &str, v: &Value) -> String {
    let mut out = String::new();
    if name == "library_sync_status" {
        return format!("Library sync: {v} [library, imports log]");
    }
    if let Some(b) = v.get("book") {
        let id = library_str(b, "id");
        match name {
            "library_get_progress" => {
                let progress = if b["progress"].is_null() {
                    "unknown".into()
                } else {
                    b["progress"].to_string()
                };
                return format!("{}: progress {progress}; status {}. Reading sessions unavailable on stock Kindle. [{id}, library]",library_str(b,"title"),library_str(b,"status"));
            }
            "library_get_brief" => {
                if let Some(briefs) = b["briefs"].as_array() {
                    for brief in briefs.iter().rev().take(3) {
                        out.push_str(&format_library_brief(id, brief, v));
                    }
                }
                if out.is_empty() {
                    return format!("No generated brief. [{id}, library]");
                }
                return out;
            }
            _ => {
                let progress = if b["progress"].is_null() {
                    "unknown".into()
                } else {
                    b["progress"].to_string()
                };
                out.push_str(&format!(
                    "{} — {}; status {}; progress {progress}. [{id}, library]\n",
                    library_str(b, "title"),
                    b["authors"],
                    library_str(b, "status")
                ));
            }
        }
    }

    for key in ["books", "results", "highlights", "changes"] {
        if let Some(rows) = v[key].as_array() {
            for r in rows.iter().take(20) {
                let id = r
                    .get("bookId")
                    .or_else(|| r.get("id"))
                    .and_then(Value::as_str)
                    .or_else(|| v["book"]["id"].as_str())
                    .or_else(|| v["bookId"].as_str())
                    .unwrap_or("unknown");
                let text = if key == "books" {
                    format!(
                        "{} — {}; status {}",
                        library_str(r, "title"),
                        r["authors"],
                        library_str(r, "status")
                    )
                } else if key == "results" {
                    library_str(r, "snippet").to_owned()
                } else if key == "changes" {
                    format!(
                        "Status {}; progress {}",
                        library_str(r, "status"),
                        r["progress"]
                    )
                } else {
                    format!(
                        "{}{}",
                        library_quote(r),
                        r["note"]
                            .as_str()
                            .map(|n| format!(
                                " (note: {})",
                                n.chars().take(300).collect::<String>()
                            ))
                            .unwrap_or_default()
                    )
                };
                out.push_str(&format!("{text} {}\n", library_cite(id, r)));
            }
            if rows.len() > 20 {
                out.push_str("Showing first 20 results.\n");
            }
        }
    }
    if name == "library_get_recent_reading" {
        out.push_str("Reading sessions unavailable on stock Kindle; reading time is unknown. [library, stock-kindle]\n");
    }
    if out.is_empty() {
        out = "No library records found. [library]".into();
    }
    out
}

#[cfg(test)]
mod library_tests {
    use super::*;
    #[test]
    fn library_specs_and_validation() {
        let tools: Vec<_> = specs()
            .into_iter()
            .filter(|s| s.name.starts_with("library_"))
            .collect();
        assert_eq!(tools.len(), 10);
        for s in tools {
            assert_eq!(
                s.scope,
                if s.name == "library_generate_brief" {
                    Scope::Write
                } else {
                    Scope::Read
                }
            );
        }
        for s in ["../bad", "bk_aaa", "bk_0123456789abcdeg"] {
            assert!(library_id(s).is_err());
        }
        assert!(library_id("bk_0123456789abcdef").is_ok());
        assert!(library_limit(Some(0)).is_err());
    }
    #[test]
    fn citations_and_unknowns() {
        assert_eq!(
            library_cite(
                "bk_a",
                &json!({"page":"12","location":{"start":170,"end":172},"source":"kindle-clippings"})
            ),
            "[bk_a p.12 loc 170-172, kindle-clippings]"
        );
        assert!(
            format_related_notes("bk_a", &json!({"notes":[],"indexedVaults":[]}))
                .contains("no Obsidian vault has been indexed")
        );
        assert!(format_related_notes(
            "bk_a",
            &json!({"notes":[],"indexedVaults":[{"vault":"Vault","generatedAt":"t"}]})
        )
        .contains("No indexed Obsidian note refers to this book (indexed: Vault at t)"));
        let text = format_related_notes(
            "bk_a",
            &json!({"total":1,"notes":[{"vault":"Vault","notePath":"Ideas/A note.md","noteTitle":"A note","how":"mention","excerpt":"the book","line":7}],"indexedVaults":[]}),
        );
        assert!(
            text.contains("- A note (mention): \"the book\" [obsidian:Vault/Ideas/A note.md#L7]"),
            "{text}"
        );
        assert!(text.contains("not evidence of reading"));
        assert!(format_library(
            "library_get_progress",
            &json!({"book":{"id":"bk_a","title":"Book","status":"unknown","progress":null}})
        )
        .contains("progress unknown"));
    }
}

#[cfg(test)]
mod diagnostic_reading_tests {
    use super::*;
    #[test]
    fn a_message_that_predates_codes_gets_one() {
        // The crate's wording for a wrong argument names the field, so the
        // diagnostic can say where the call went wrong.
        let d = read_message(
            "`agent_id` is an agent id (or a unique prefix) from agents_list".to_owned(),
        );
        assert_eq!(d.code, "INVALID_ARG_VALUE");
        assert_eq!(d.context.as_deref(), Some("arguments.agent_id"));
        assert_eq!(
            d.render(),
            "[INVALID_ARG_VALUE] `agent_id` is an agent id (or a unique prefix) from agents_list\nin: arguments.agent_id"
        );
        // serde's wording: what it wanted, and what to send instead.
        let d = read_message(
            "Invalid arguments: unknown field `oops`, expected one of `action`, `url`".to_owned(),
        );
        assert_eq!(d.code, "UNKNOWN_FIELD");
        assert_eq!(d.expected.as_deref(), Some("one of `action`, `url`"));
        assert!(
            d.hint.as_deref().unwrap().contains("Drop `oops`"),
            "{:?}",
            d.hint
        );
        let d =
            read_message("Invalid arguments: missing field `query` at line 1 column 20".to_owned());
        assert_eq!(d.code, "MISSING_REQUIRED_ARG");
        assert_eq!(d.expected.as_deref(), Some("the arguments carry `query`"));
        // What the call got wrong, read out of the words alone.
        assert_eq!(
            code_of("`wait` needs `wait_for` or `text`"),
            "MISSING_REQUIRED_ARG"
        );
        assert_eq!(code_of("unknown tool shopping_lst"), "UNKNOWN_TOOL");
        assert_eq!(code_of("That item is not a photo."), "INVALID_ARG_VALUE");
        assert_eq!(
            code_of("Lucina is not available right now."),
            "UPSTREAM_UNAVAILABLE"
        );
        assert_eq!(code_of("No note \"craftit\"."), "TOOL_ERROR");
    }
}

#[cfg(test)]
mod decision_tests {
    use super::*;
    #[test]
    fn decision_argument_contract() {
        let base = json!({"question":"Ship?", "options":["Ship", "Wait"], "reversible":true, "impact":"low"});
        for recommendation in [" ship ", "2"] {
            let mut args = base.clone();
            args["recommendation"] = json!(recommendation);
            args["wait_seconds"] = json!(100);
            serde_json::from_value::<DecideArgs>(args)
                .unwrap()
                .validate()
                .unwrap();
        }
        for (field, value) in [
            ("question", json!("")),
            ("question", json!("é".repeat(2001))),
            ("options", json!(["only"])),
            ("options", json!(["a", "b", "c", "d", "e", "f", "g"])),
            ("options", json!(["Ship", " SHIP "])),
            ("options", json!(["x".repeat(201), "Wait"])),
            ("recommendation", json!("3")),
            ("recommendation", json!("other")),
            ("context", json!("x".repeat(8001))),
            ("topic", json!("x".repeat(65))),
            ("asking_session", json!("x".repeat(121))),
            ("wait_seconds", json!(101)),
        ] {
            let mut args = base.clone();
            args[field] = value;
            assert!(
                serde_json::from_value::<DecideArgs>(args)
                    .unwrap()
                    .validate()
                    .is_err(),
                "{field}"
            );
        }
        let mut boundary = base.clone();
        boundary["question"] = json!("é".repeat(2000));
        boundary["context"] = json!("x".repeat(8000));
        boundary["topic"] = json!("x".repeat(64));
        boundary["asking_session"] = json!("x".repeat(120));
        boundary["wait_seconds"] = json!(0);
        serde_json::from_value::<DecideArgs>(boundary)
            .unwrap()
            .validate()
            .unwrap();
        for (field, value) in [
            ("asking_client", json!("spoof")),
            ("extra", json!(1)),
            ("wait_seconds", json!(-1)),
            ("impact", json!("unknown")),
            ("urgency", json!("medium")),
        ] {
            let mut args = base.clone();
            args[field] = value;
            assert!(serde_json::from_value::<DecideArgs>(args).is_err());
        }
    }

    #[test]
    fn prefixes() {
        assert_eq!(
            ask_prefix("claude-code"),
            "[via Lucina MCP, from claude-code] "
        );
        assert_eq!(
            ask_prefix_allow(
                "claude-code",
                &[AllowArg::Tasks, AllowArg::Notes, AllowArg::Notes]
            ),
            "[via Lucina MCP, from claude-code; allow=notes,tasks] "
        );
        assert_eq!(
            ask_prefix_allow("claude-code", &[]),
            "[via Lucina MCP, from claude-code; allow=] "
        );
    }
}

#[cfg(test)]
mod shopping_add_tests {
    use super::*;

    #[test]
    fn a_sentence_is_split_and_a_detailed_item_is_kept() {
        let items: Vec<AddItem> = serde_json::from_value(json!([
            "to shopping list patatine fritte, ricotta, redbull, mortadella e 4 baguettes",
            {"name": "sale e pepe", "spec": "fino"},
            "latte"
        ]))
        .unwrap();
        let got = expand_add_items(&items);
        let names: Vec<&str> = got.iter().map(|g| g.0.as_str()).collect();
        assert_eq!(
            names,
            [
                "patatine fritte",
                "ricotta",
                "redbull",
                "mortadella",
                "baguettes",
                "sale e pepe",
                "latte"
            ]
        );
        assert_eq!(got[4].2, Some(4.0));
        assert_eq!(got[5].1.as_deref(), Some("fino"));
        assert!(got.iter().all(|g| !g.0.contains("shopping list")));
    }
}

#[cfg(test)]
mod juno_browser_allow_tests {
    use super::*;

    #[test]
    fn juno_browser_is_an_allow_kind_serialised_with_its_underscore() {
        let a: AllowArg = serde_json::from_value(json!("juno_browser")).unwrap();
        assert!(matches!(a, AllowArg::JunoBrowser));
        assert!(serde_json::from_value::<AllowArg>(json!("junobrowser")).is_err());
        assert_eq!(
            ask_prefix_allow("chatgpt", &[AllowArg::JunoBrowser, AllowArg::Notes]),
            "[via Lucina MCP, from chatgpt; allow=juno_browser,notes] "
        );
    }

    #[test]
    fn ask_lucina_names_juno_browser_in_its_allow_argument() {
        let ask = specs()
            .into_iter()
            .find(|s| s.name == "ask_lucina")
            .unwrap();
        assert!(
            ask.description.contains("juno_browser"),
            "{}",
            ask.description
        );
        let schema = serde_json::to_string(&(ask.schema)().input_schema).unwrap();
        assert!(schema.contains("juno_browser"), "{schema}");
    }
}
